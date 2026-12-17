# Roadmap history moved out of `docs/ROADMAP.md`

Two blocks that were the roadmap's record rather than its plan, archived so
`docs/ROADMAP.md` reads as a **functional report**: what the kernel is, what is
next, and nothing else. `docs/notes/` stays the authority for why a decision was
made; this file is the item-by-item narrative the roadmap used to carry inline.

- **The item log** - 139 `**item NNN**` blocks, newest first as they were
  appended: each records what changed, how it was measured and what its gate
  read. The roadmap keeps the *conclusion* of each on its checklist row, with
  the `§N.M` pointer this log also names.
- **The `Remaining ABI support` measurements** - the paragraphs that were cut
  from the section's conclusion sentences: the probes, the counterfactuals and
  the load. Every cited `docs/notes/` section still carries them.

The numbering is kept, so an old `item NNN` or `§N.M` pointer still names its
exact place.

**item 373** (2026-11-28). **ext4 keeps `user.*` attributes in the inode.** The
`Inode` trait used to hand the syscall layer a `&Vault`, an in-memory store that
a disk filesystem cannot lend: an ext4 attribute lives in the inode's extra
area and every edit must rewrite the record and its inode checksum together.
Measured first (`docs/notes/probes/probe-ext4-xattr.sh`, §3.52): a 256-byte
inode's `i_extra_isize=32`, area magic `0xea020000`, a 16-byte entry
`name_len=4/name_index=1/value_offs=0x54/value_size=5`, value packed near the
tail. `Inode::xattr_store()` now returns an enum over the memory store and a
disk-backed `XattrOps` (one interface, so the syscall layer's generic rules are
unchanged); `crates/ext4::xattr` walks and re-packs the measured format and
`Ext4Xattrs` writes it back in one block update with the checksum recomputed.
Pins: five format tests, one driver test that sets/get/lists/removes and
remounts (a memory-only store fails the remount), and a `t-xattr` fixture at
`/` — ramfs on one machine, ext4 on the other — where the pre-fix ext4 answers
`EOPNOTSUPP`. Gate `build/gate-xattr4.log` exit 0: stage 1 1427/0, x86_64
362/0 (kunit 50/0), aarch64 356/0 (kunit 49/0), clippy/depgraph/fmt clean.
Named: an attribute too large for the extra area was `ENOSPC` until item
374 wrote the external block; the journal/deep-htree/crypto gaps stand.
(§3.52, §3.52a, §3.52b)


**item 374** (2026-11-28). **An ext4 attribute too big for the inode moves to
a block of its own.** Item 373's store answered `ENOSPC` for a value that did
not fit the 32-byte extra area; ext4's other home for it is a block named by
`i_file_acl`. Measured first with `docs/notes/probes/probe-ext4-xattr.sh`
(now `mke2fs` + `debugfs -w -R "write"/"ea_set"` only, no root or loop
device): the block header is magic `0xea020000`, refcount 1, blocks 1, a
32-byte `h_checksum` at 16; entries start at 32; values pack backwards from
the block's end and their `e_value_offs` is relative to **block offset 0**
(measured `0x2d4` for a 300-byte value at 724), while in an inode the same
field is relative to **IFIRST** - the probe caught the old reader/writer using
the entry's own start, which decoded a real `debugfs`-written inode wrongly
from its second attribute onward. The block checksum seeds on the block
number as a **64-bit** LE value (measured seed `0x730e2250`, block 1173 ->
`0x6d3e2ee6`), and `e2fsck` rejects an external block whose entries carry a
zero `e_hash` (a `debugfs`-built control carries `0x41204141` and `0x62`) -
the formula, recovered from `libext2fs.so`'s `ext2fs_ext_attr_hash_entry`, is
`rol5` over the name bytes then `rol16 ^ word` over the value's LE u32 words,
with `h_hash = rol16(h_hash) ^ e_hash` only while every entry has a hash.
`crates/ext4::xattr` now writes and reads the block, `i_file_acl` is carried
in `InodeData` (low half@104, high@118) and counted in `i_blocks`, and a
128-byte inode - no extra area at all, and only a low inode checksum - keeps
every attribute in one block. Pins: the measured two-entry inode record (old
base reads the second value empty), an external-block round trip carrying both
measured `e_hash` values, a rebuild of the measured block checksum, a store
too large for one block refused, an entry naming an inode block not decoded,
a driver test that moves a 300-byte value to a block then frees it when the
attributes shrink and remounts, two env-gated tests against real `mke2fs`
images (our reader on a `debugfs` block, our writer refereed by `e2fsck -fn`
and `debugfs ea_get`), and `t-xattr`'s `/`-rooted 300-byte claim plus a
60000-byte `ENOSPC` on an ext4 root (`statfs` magic) that the in-memory root
still keeps. Gate `build/gate-xattr6.log` exit 0: stage 1 1435/0, x86_64 `pass=362 fail=0`
(kunit 50/0), aarch64 `pass=356 fail=0` (kunit 49/0, ended on `=== END`),
clippy within ratchet, depgraph unmoved, both fmt workspaces clean, fuzz 23
targets (the aarch64 arm needs `TMPDIR` in the tree - its sweep medium's
`snapshot=on` overlay otherwise lands on the sandbox's read-only `/var/tmp`).
Named: a set that does not fit **one** block answers `ENOSPC` (measured:
`h_blocks > 1` is not a format, §3.52e), `EA_INODE` (hidden-inode values; item
375) and shared blocks (`h_refcount > 1`; read and released by count in item
376) were the other gaps, and the two block updates are unjournaled - a crash
can only leave storage nothing names, measured in item 378 (§3.53) - the
journal/deep-htree/crypto gaps stand. (§3.52b)


**item 375** (2026-11-28). **An ext4 attribute larger than a block lives in
an inode of its own.** Item 374 named `EA_INODE` as a gap: a value no single
xattr block holds was `ENOSPC`, and ext4's answer is a hidden inode named by
the entry's `e_value_inum`. Measured first with a libext2fs program (the
probe script compiles it; `debugfs ea_set` truncates a large value to one
block, so the reference library is the only instrument): on a
`mke2fs -O ea_inode` image a 60000-byte `user.huge` becomes a parent entry with
`e_value_inum=13` and `e_value_size=60000`, the hidden inode carries mode
`0100600`, flags `0x280000` (`EA_INODE|EXTENTS`), links 1, `i_version`@36=1,
`i_ctime`@12=0, and the value's CRC-32C in `i_atime`@8; the entry's `e_hash`
is `rol16(name hash) ^ that CRC` (recovered from
`ext2fs_ext_attr_hash_entry3`, measured `rol16(0x0035d885) ^ 0xb57c01ad =
0x6df90198`). The only `e2fsck -fn` complaint about the library's image was
the parent's `i_blocks` (2 where 120 was required - 2 own sectors plus the
hidden inode's 118), and recomputing the parent's checksum over that fix made
`e2fsck -fn` clean. `crates/ext4` now has `csum::ea_inode_hash`, an `Attr`
that is inline bytes or an inode reference, inum entries in both stores, and
`entry_hash_for_inode`; the driver allocates the hidden inode (extent root
initialized as `new_inode` does), writes the value, stamps the attribute
words in one record edit, verifies the CRC on read, reuses a matching inum
entry, charges and decays the parent's `i_blocks` inside the same edit that
sets `i_file_acl`, and keeps answering `ENOSPC` when the volume does not
advertise the feature (the guest root image does not). Pins: the two measured
hash vectors, the measured inum entry as a reference, an inode-backed record
round trip and a mixed block; a driver test that moves a 2000-byte value into
a hidden inode, joins a 300-byte one in a block, remounts, shrinks the value
back (freeing the inode and its sectors), then frees the block; two env-gated
tests against real images (our reader on the library's, our writer refereed by
`e2fsck -fn` and `debugfs ea_get`). Gate `build/gate-xattr8.log` exit 0: stage 1 1441/0, x86_64 `pass=362 fail=0`
(kunit 50/0), aarch64 `pass=356 fail=0` (kunit 49/0), clippy within ratchet,
depgraph unmoved, both fmt workspaces clean, fuzz 23 targets.
Named: shared EA inodes (`h_refcount > 1`) and journaling of the three
updates (a crash leaves storage nothing names, never a name for unwritten
storage - measured, item 378, §3.53);
`h_blocks > 1` is not a format to implement (§3.52e); the deep-htree/crypto
gaps stand. (§3.52c)


**item 376** (2026-11-28). **An inode's xattr storage goes back with it, and
shared storage goes back by its count.** Two holes found in code review after
item 375: `free_inode` freed only an inode's data blocks, so deleting a file
that named an external xattr block or a hidden attribute inode leaked them;
and `store_xattrs` freed the old block and the old EA inodes outright, so on a
Linux-made image where such storage is shared (`h_refcount > 1`, EA-inode
count > 1) a set/remove/delete freed storage another inode still names.
Measured first (no root, no loop): the EA inode's count is two words -
`i_ctime`@12 high and `i_version`@36 low - recovered from
`ext2fs_get_ea_inode_ref`@0x1e350; a fresh hidden inode is count 1; an xattr
block's is `h_refcount`@4. Two shared images were manufactured (free one
copy's inode/blocks/counts, retarget the other's entry, set the kept count to
2) and `e2fsck -fn` accepts both: a block named by two inodes at refcount 2,
and a hidden inode named by two entries at count 2, with each parent still
charged the shared block's sectors in its own `i_blocks`. `crates/ext4` gained
`inode_ref`/`set_inode_ref`/`block_refcount`/`set_block_refcount`; the driver
gained `release_ea_inode` (count > 1 decrements in one record edit with the
checksum, count == 1 frees), `release_xattr_block` (count > 1 decrements and
re-checksums the block, count == 1 frees) and `xattr_storage_of` (the inums an
inode names through its record and its block, deduped); `free_inode` captures
that storage before zeroing the record, then releases it after the zeroed
record is written and before the bitmap bit is cleared (a crash leaks, never
leaves a dangling name); `store_xattrs` rewrites the old block in place only
when its count is 1, else allocates a fresh one and releases the old after the
commit, and releases old hidden inodes by count. Read paths ignore counts (a
shared reference already reads). Pins: the crate count vectors (fresh 1, the
split `0x1_0000_0002`, the block word); a driver test that deletes a file
holding a block and a hidden inode and sees the block, the inode, its two data
blocks and three inodes returned through the free counts; two env-gated tests
on the manufactured shared images (remove one reference -> the other still
reads and the count drops, the last -> storage freed; a store on a shared file
allocates fresh and the other file is unaffected); the writer env test now
unlinks a block-carrying file before flushing, so e2fsprogs checks the
bitmaps, counts and descriptor. Counterfactuals: freeing a count-2 inode
unconditionally fails the shared test `left: 0, right: 1`; removing the
release loop from `free_inode` leaves the delete test at `(109, 18)` against
`(110, 18)`. Probe script section G manufactures both shared shapes. Gate
`build/gate-xattr9.log`
exit 0: stage 1 1445/0 (56.1 s), x86_64 `pass=362 fail=0` (kunit 50/0),
aarch64 `pass=356 fail=0` (kunit 49/0), clippy within ratchet, depgraph
unmoved, both fmt workspaces clean, the fuzz workspace builds.
Named: sharing is released, not created - no de-duplicating on write;
journaling (a crash between the releases leaks storage, never a dangling
pointer - the window is measured in item 378, §3.53), the deep-htree/crypto gaps stand; `h_blocks > 1` is not a format
(§3.52e). (§3.52d)


**item 377** (2026-11-28). **`h_blocks` is a count of one: escaping a block is
`ENOSPC`, and that is Linux's own answer.** Items 374-376 each named
"`h_blocks > 1`" as a gap, as if a set spanning several xattr blocks were a
format still to write. Measured first (probe section H, e2fsprogs only, no
root/loop): on a `-b 1024 -I 256 -O ^has_journal,^metadata_csum` image,
libext2fs' `ext2fs_xattr_set` accepts three 300-byte attributes (block 4386,
header `h_blocks` 1, `e2fsck -fn` clean) and refuses the fourth with
`EXT2_ET_EA_NO_SPACE` (errcode 2133571491) - it never grows a second block
(its other answer, with `ea_inode`, is the hidden inode of item 375). A copy
whose header was patched to `h_blocks = 2` is rejected by `e2fsck -fn`
(`扩展属性块 4386 的 h_blocks > 1。清除？否`, rc 4): the only valid value is
one. So the honest answer for a set that does not fit one block is `ENOSPC`,
which this kernel already gives; the "gap" named a format Linux does not
have, not work left, and nothing in the writer changed. Pin: the driver test
`a_set_no_single_block_holds_is_refused_rather_than_chained` - three 300-byte
attributes fill the block (header `h_blocks == 1`), the fourth set is
`ENOSPC`, the stored set still reads but the refused name is `ENODATA`, the
list is unchanged, and no second block appears; the crate's external-block
round trip already asserts the written `h_blocks` is one, and `t-xattr`'s
ext4-root branch pins the honest `ENOSPC` for 60000 bytes. Gate
`build/gate-xattr10.log` exit 0: stage 1 1446/0 (51.8 s), x86_64 `pass=362
fail=0` (kunit 50/0), aarch64 `pass=356 fail=0` (kunit 49/0), clippy within
ratchet, depgraph unmoved, both fmt workspaces clean.
Named: nothing new; `EA_INODE` sharing/deduplication, the journal, deep htree
and the crypto gaps stand (§3.52e).


**item 378** (2026-11-28). **The crash window between ext4's metadata updates is measured, and the journal's prerequisites are written down.** The disk store is not journaled: a block or hidden-inode write, one inode-record edit naming it, then the release of old storage. Probe section I manufactures the two states a crash can leave and hands each to `e2fsck -fn`. Storage allocated but unnamed - a crash before the record edit - is `rc=4` with `块位图的差异： -1173` (block shape) or, on the hidden-inode shape, `扩展属性含有一个无效的大小值 (60000)` and `普通文件系统 inode 13 被设置了 EA_INODE 标志`; e2fsck's repair clears the unreferenced bits and unattached inode, so space is lost and no attribute is. A name for storage that is not there - the reversed order the store never issues - is `rc=12` (`损坏的扩展属性块 1300`, `读取扩展属性块 1300 时出错`), a shape whose repair loses the attribute. With the parent charged the hidden-inode image is clean, reproducing item 375's order. So the store's order turns a data-losing crash into a space-leaking one, but a crash still leaves an `e2fsck`-visible filesystem - there is no mount-time replay. The journal milestone's prerequisites are named in `docs/ARCHITECTURE.md` §3 and `docs/notes/03-filesystem.md` §3.53: transaction boundaries around the block/hidden-inode arms, a journal format with commit and replay (redo + revoke), replay before a writable mount (the `RECOVER` read-only refusal stays), a barrier between data writes and the commit record (`crates/blk` has `flush()`; the ext4 dirty-block cache needs the ordering contract), and crash injection in the gate (the probe manufactures the states by hand today). Atomic rename and orphan-file processing belong to the same layer. Gate `build/gate-xattr11.log` exit 0: stage 1 1446/0, x86_64 `pass=362 fail=0` (kunit 50/0), aarch64 `pass=356 fail=0` (kunit 49/0), clippy within ratchet, the depgraph ratchet test ok, both fmt workspaces clean, fuzz 23 targets. Named: the journal itself, crash injection, atomic rename, orphan processing; the deep-htree/crypto feature bits stand.

**item 379** (2026-11-28). **An ext4 metadata update's durable order is a commit point, and a crash at any write leaves the old value or the new one.** Item 378 measured the states a crash can leave given the store's order, but that order was the order of the *cache edits*: the dirty-block write-back pass hands the device its claims in cache-slot scan order, not edit order, so the record could reach the medium before the block it names. Measured with a `BlockDev` wrapper that applies the first N writes and drops the rest, then remounting the frozen image: before this item a `setxattr` issued **0** device writes at the call (both edits stayed in the cache until a later pass), and crashing that later batch at its fourth of five writes left the attribute unreadable (`NoData`) - the record landed, its block did not. `Core::barrier` is now `flush_all()` plus `BlockDev::flush()` (a device that answers `false` to the flush has no cache concept, and the synchronous writes' program order is the guarantee), and `store_xattrs` says it after new storage and before the record names it, between the block write and the record edit, and after the record edit and before the old storage is released. With it the same set issues five device writes (external-block shape) or eight (hidden-inode shape) at the call and a crash sweep at **every** write point - both the external-block and the hidden-inode shapes - reads the old value or the new, never an unreadable attribute, and the mount always succeeds. The cost is measured: five or eight immediate writes per call where the deferred path issued none, and the flush is the cache's whole dirty set - a barrier narrowed to the operation's own blocks is named for when the journal's transaction boundary exists. Pins: `a_crash_never_leaves_a_record_naming_storage_that_did_not_land` (both shapes, every write point), which fails with `crash after 4 of 5 writes left the attribute unreadable: NoData` when the barrier is emptied. Gate `build/gate-xattr12.log` exit 0: stage 1 `1447/0` (55.4 s), x86_64 `pass=362 fail=0` (kunit 50/0), aarch64 `pass=356 fail=0` (kunit 49/0), clippy every arm recorded (mpos none 0/0, aarch64 11/11, --lib 342/342, user-tests 270/270, xtask 3/3, boot 1/1), the depgraph ratchet test ok, both fmt workspaces rustfmt's own shape, fuzz 23 targets (11 corpus, 12 smoke). Named: the journal itself (format, commit record, replay - the three points become one commit record), crash injection in the gate beyond this test, atomic rename, orphan-file processing, a narrower barrier, and the deep-htree/crypto feature bits.

**item 380** (2026-11-28). **`fsync` includes the device's write cache.** Item 379 found the block cache's write-back pass ordered by cache slot, not by edit, and gave the store a barrier: `flush_all()` then `BlockDev::flush()`. The doors that *publish* a durability promise had not moved with it - `Ext4Ino::sync` (`fsync`/`fdatasync`) and `Ext4Fs::sync` (`sync`/`syncfs`) still called `flush_all()` alone. On a device with a write-back cache that returned success while the device held every byte, and a power loss took the file's data **and** the directory entry naming it. Measured with a caching device that buffers `write_at` and applies it only on `flush()`: create a file, write 3000 bytes, `fsync`, abandon the mount; before the change the remount answered `the name is on the medium: NoEntry`, after it the name is there and the bytes read back exactly, with the device's flush counter at 1. Both doors now say `Core::barrier`. Pin: `fsync_makes_the_write_back_reach_the_medium` in the driver tests (counterfactual: the pre-380 door). Gate `build/gate-xattr13.log` exit 0: stage 1 `1448/0` (51.1 s), x86_64 `pass=362 fail=0` (kunit 50/0), aarch64 `pass=356 fail=0` (kunit 49/0), clippy every arm at its recorded count, the depgraph ratchet test ok, both fmt workspaces rustfmt's own shape, fuzz 23 targets (11 corpus, 12 smoke). Named: this is the door's promise, not the crash *classes* - inter-update ordering is item 379's, a device that answers `false` to flush has no cache to promise, and the journal (one commit record in place of a set's three barriers), atomic rename, orphan-file processing, deep htree/largedir and the crypto/bigalloc feature bits stand.


**item 381** (2026-11-28). **The jbd2 journal's start is measured.** Item 378 recorded what a crash between the store's two metadata updates leaves, item 379 gave the store a barrier, and item 380 made `fsync`/`syncfs` cross the device cache; all three name the journal as what replaces a set's several commit points with one. Before it can be designed, its start was measured with e2fsprogs alone (`docs/notes/probes/probe-ext4-journal.sh`; no root, no loop, no mount): the journal is **inode 8**, an ordinary extent-mapped file (`Mode: 0600`, `Flags: 0x80000`, `Size: 4194304`, `Blockcount: 8192`, `EXTENTS: (0-4095):16385-20480`), and its block 0 is a **jbd2 superblock in big-endian words** - magic `0xc03b3998`, blocktype 4, blocksize 1024, maxlen 4096, `first` 1 (logging starts at block 1), `sequence` 1, `start` 0, `errno` 0, compat/incompat/ro_compat all 0, the filesystem's uuid, `nr_users` 1, `checksum_type` 0/`checksum` 0. mke2fs leaves journal checksums **off** even on a `metadata_csum` filesystem. The superblock's `INCOMPAT_RECOVER` bit is measured as a promise of replay: e2fsck's read-only check prints `警告：跳过日志恢复流程，因为正在进行只读的文件系统检查。`, while `e2fsck -fy` prints `...: 正在恢复日志`, clears `RECOVER` and bumps the journal `sequence` 1 -> 2 with `start` still 0. The driver's existing `RECOVER` -> read-only answer is exactly e2fsck's read-only rule; a writable mount needs the replay first. `mke2fs` 1.47 also enables `orphan_file` by default and writes its inode number at **sb+640** (`s_orphan_file_inum`, measured 12, matching `dumpe2fs`'s `Orphan file inode: 12`); `ORPHAN_PRESENT` is read-only here for the same journal reason. Pin: the probe script (no kernel behaviour yet). Gate `build/gate-xattr14.log` exit 0: stage 1 1448/0 (38.7 s), x86_64 pass=362 fail=0 (kunit 50/0), aarch64 pass=356 fail=0 (kunit 49/0), clippy every arm at its recorded count, the depgraph ratchet test ok, both fmt workspaces rustfmt's own shape, fuzz 23 targets (11 corpus, 12 smoke). Named, not approximated: the **transaction format is not measured** - `debugfs` writes bypass the journal and this sandbox cannot mount Linux, so a journal writer/replay/orphan cleanup is blocked on that instrument, not on effort; the journal itself, atomic rename, orphan processing, deep htree/largedir and the crypto/bigalloc bits stand.


**item 382** (2026-11-28). **The inode checksum borrows only its checksum fields.** Item 381's review found `csum::inode_csum` zeroing four bytes before folding - the two-byte `i_checksum_lo` *and* the reserved word behind it - where ext4 borrows only the checksum fields and folds `l_i_reserved` as stored. The two folds agree only while the reserved word is zero, which it is on every image `mke2fs` or Linux writes, so the crate's own round trips could not see it. Measured with e2fsprogs alone (`docs/notes/probes/probe-ext4-inode-csum.sh`, no root/loop/mount): on a `metadata_csum` image whose inode 12 checksum is `0x865dcd21`, replacing the reserved word with `a5a5` makes the as-stored fold `0x0d4ba4b3` the one `e2fsck -fn` accepts (clean), while the borrowed fold is `0x865dcd21` and e2fsck answers `Inode 12 通过检验，但其校验和与 inode 不符。修复？否`. The consequence is a write-side defect - every metadata write to an inode with a nonzero reserved word wrote a checksum the reference tools reject - and the reader does not catch it because **the ext4 reader does not verify inode checksums at all** (named). `inode_csum` now borrows only 124..126 and 130..132. Pins: a measured unit vector (including the value the four-byte fold would answer), the updated fold-chain test, and a driver env test that sets an attribute on that image and asserts in-process that the stored checksum is the as-stored fold and not the borrowed one; splicing HEAD's fold back in fails it (`left: (34043, 13339), right: (60777, 48909)`) and makes `e2fsck -fn` report the mismatch. Gate `build/gate-xattr16.log` exit 0: stage 1 1450/0 (37.6 s), x86_64 `pass=362 fail=0` (kunit 50/0, exit 33), aarch64 `pass=356 fail=0` (kunit 49/0, lanes ended on `=== END`), clippy every arm at its recorded count, the depgraph ratchet test ok, both fmt workspaces rustfmt's own shape, fuzz 23 targets (11 corpus, 12 smoke) - second run, after the first had `t-clock-getres`' fixed 1 ms band between two clock reads red on the x86_64 arm under six-lane load (`1438656 ns apart`; that arm alone was green - §6.97's fixed-band class, left as its own item). Named: inode-checksum verification on read; journal format/commit/replay, atomic rename, orphan cleanup, deep htree/largedir, crypto/bigalloc stand.

**item 383** (2026-11-28). **A journal transaction can be manufactured, and
replayed.** Item 381 measured the journal's start but named the transaction -
descriptor/data/commit - as unmeasured, because `debugfs journal_write` writes
only a commit block and this sandbox has no Linux to mount. This item built the
transactions by hand and let e2fsprogs judge (`docs/notes/probes/probe-ext4-journal.sh`,
e2fsprogs alone): a journal superblock set to `s_start=1`, a narrow descriptor
whose 8-byte tags are `t_blocknr` be32 + `t_checksum` be16 + `t_flags` be16
(flags before checksum is the mistake `logdump` exposed as `FS block 4289027157`),
the uuid after a tag unless `SAME_UUID`, `LAST_TAG` closing the descriptor, data
blocks in tag order, and the commit block. `e2fsck -fy` replays it
(`正在恢复日志`): the target block becomes the logged bytes, `RECOVER` clears,
and the journal superblock ends `sequence 1 -> 3, start 0`. Two tags in one
descriptor, two sequential transactions, and `ESCAPE` (a data block whose first
word must be the journal magic; zero at rest, written on replay) were measured
the same way. Revoke (type 5) was measured by `logdump`: 8-byte records on a
64-bit filesystem (`high`, `low`), placed before the transaction's commit - read
as 4-byte records the tool prints `Revoke FS block 10127532886327` - though
`e2fsck -fy` did not terminate on a hand-built revoke table, so its replay effect
is named rather than measured. A journal superblock claiming `64BIT` is rejected
outright (`日志超级块已损坏。`), so 64-bit tags and journal checksums are named
too. The replay trigger is `s_start != 0` (a read-only check skips replay with
`警告：跳过日志恢复流程…`, so a read-only mount sees the checkpoint state). No
kernel code changed: the replay reader's format is now measured, the writer would
emit the same shapes in reverse, and a `has_journal` volume stays read-only until
that code lands. Gate `build/gate-xattr18.log` exit 0: stage 1 1450/0 (35.7 s), x86_64 `pass=362 fail=0` (kunit 50/0), aarch64 `pass=356 fail=0` (kunit 49/0), clippy within ratchet, depgraph unmoved, both fmt workspaces clean, fuzz 23 targets. Named: the journal itself,
orphan cleanup and atomic rename; 64-bit journal tags/checksums; revoke replay;
the sequence-advance rule; deep htree/largedir; crypto/bigalloc.


**item 471** (2026-12-17). **A wait's temporary signal mask was ignored, and foot never closed after exit.** On mpos, `weston` -> `weston-terminal` -> `foot`, typing `exit` + Enter left foot blocked in `epoll_pwait` while the host closed it: its child `sh` was a zombie, `/proc/<foot>/status` showed SIGCHLD in both `SigPnd` and `SigBlk`, and foot's `epoll_pwait` had passed a temporary sigmask that `handle_epoll_pwait` ignored (the same for `ppoll`, `pselect6`, `epoll_pwait2`, and `rt_sigsuspend` restored the old mask before the syscall gate could deliver). Measured on host Linux with `probe_pwait_mask.c`/`probe_pselect6_mask.c`: the handler runs before the call returns (`handler ran sig=10 usr1_blocked=1`), the call returns `-1`/`EINTR`, and the original mask is back afterwards (`usr1_blocked_after=1`). Fix: per-task `saved_blocked`/`temporary_blocked`, scheduler doors `set_temporary_blocked`/`delivery_blocked`/`restore_temporary_blocked`, a shared `wait_sigmask` + `with_wait_mask` in the syscall layer, `build_frame_at` saving the saved original mask in the handler frame and `set_current_blocked` clearing the temporary flag; the syscall gate restores after `deliver_signal`. Pins: `t-epoll`'s two epoll_pwait mask claims on both host and guest (guest: `setup true, call -1, errno 4, ran false->true`); exact foot repro closes foot. Gate `build/gate-pwait-mask.log`: host 1798/0, x86_64 `PASS 390 programs, 6 lanes, kunit 528/0` in 84 s, `cargo xtask clippy` within the ratchet, both kernel targets build, both fmt workspaces clean. §12.12.


**item 470** (2026-12-17). **A pty writer consumed its wake list and froze a single tty.** A blocking master write larger than the slave's input queue hung after the first wake: `Tty::wake_input_writers` took `input_waiters` instead of cloning it, so `write_slave_backpressure` re-parked after writing the first partial chunk with no id left to wake. The same take pattern on `Tty.waiters` could likewise drop a `poll`/`epoll` subscriber that re-parked in its loop. Measured with `docs/notes/probes/probe_pty_bigwrite.c` (100 000 bytes on a raw slave draining 256 bytes/2 ms): pre-fix `died of signal 14` (`Alarm clock`, rc 142); post-fix `n=100000 errno=0`, `child status=0`, rc 0. Design fix: `WaitList` (`src/vfs/tty.rs`, shared by `Tty` and `Pty`) exposes those subscribe/unsubscribe/snapshot/wake operations and no take; a wake copies the ids under the producer's lock and removes none, and each waiter leaves via its own `unsubscribe` when its wait returns. Pin: host `vfs::tty::tests::a_wait_lists_wake_does_not_consume_its_subscribers`, guest `t-pty` blocking 64 KiB write claim (65536/65536). Gate `build/gate-tty-wake.log`: host 1798/0, x86_64 `PASS 390 programs, 6 lanes, kunit 528/0` in 100 s, `cargo xtask clippy` within the ratchet, both kernel targets build, both fmt workspaces clean. §8.0.62.


**item 469** (2026-12-17). **Lock classes are enforced at acquisition.** The VMA/task-table deadlock (item 468, §5.8) was an acquisition order bug, not a missing cache: `src/sync/mod.rs` had listed lock classes as a review rule, and the review missed one reverse edge. Ranked locks now check the order themselves: `mpos_spin::enter_class(class)` records the highest class held on the core (`CLASS_MAX[core]`) and returns a `ClassGuard` that restores it on drop; taking a lower class while a higher one is held panics `lock order violation: class {class} acquired while class {prev} is held` before spinning. `Locked::new_in_class`/`RefLock::new_in_class` keep the guard through the lock guard (re-entrant path included), `new` is class 0 unranked. Classes live in `src/sync/mod.rs`: scheduler 10, task table 20, address space (VMA table) 25, inode/cache 30, device queue 40, frame allocator 50, console 60. `table_lock_take` enters the task-table class around `TABLE_OWNER`, and `Mm::vmas` uses `RefLock::new_in_class(CLASS_ADDRESS_SPACE)`: table -> vmas stays allowed, vmas -> table refuses. The machine build and the leaf's own test enable the check; host library test binaries share `core_token` across threads, so `CLASS_CHECK` is off there. Pin: `mpos-spin`'s `a_ranked_lock_refuses_a_lower_class_while_a_higher_one_is_held` (20 -> 25 nests, 25 -> 20 panics, drops restore the core's mark). Limit named: only ranked locks are checked; future cross-subsystem locks take a class. Gate `build/gate-lock-class.log`: host 1797/0, x86_64 `PASS 390 programs, 6 lanes, kunit 528/0` in 104 s, clippy within the ratchet, both kernel targets build, both fmt workspaces clean. §5.9.


**item 468** (2026-12-17). **A VMA merge asked the mount table under the VMA lock.** Running alacritty in weston-terminal on the weston DRM desktop froze the guest: the serial wire stopped and all four vCPUs spun in kernel locks. Read live through QEMU's gdbstub: CPU0 was in `table_hold::<..., procfs::current_fs_context>` waiting on `TABLE_OWNER` (value 3); CPU1/3 were in `table_hold::<(), child_signal::charge_cpu>` waiting on the same word; CPU2 was in `<Mm>::mapped_pages` waiting on the `Mm::vmas` `Reentrant` (owner 1, depth 1). The cycle: CPU0 held `vmas` through `VmaTable::insert` -> `merge_at` -> `Vma::abuts` -> `VmaKind::same_object` -> `FilePages::same_as` -> `FilePages::identity` -> `vfs::mount::dev_of_inode` -> `caller_table` -> `sched::current_fs_context` -> the task table lock; CPU2 held the task table in `procfs::snapshot_of` (a `/proc/<pid>/stat`/`status` snapshot inside `with_table`) and called `Mm::mapped_pages()`, taking `vmas`. Table -> vmas is the ordinary order (page faults take the table in `claim_object_page` and call `mm.vma_at`; procfs counts `mapped_pages`), so that one reverse edge in `identity` was fatal: timer ticks on the other cores then joined the table wait in `charge_cpu` with interrupts masked. The fix captures the device number when a mapping object is built instead of looking it up from `identity`: `FilePages` stores `dev: u64` supplied by the caller or resolved once in `new`, `MappedInode::new` resolves `None` once (memfd/`/dev/zero`), `InodeSource` caches the device at construction and passes it through `page_object`, and the private-file `mmap` branch passes the descriptor's device (`File::dev`/label/mount fallback) into `FilePages::new` as the frame-backed branch already did for `MappedInode`. After: the reproducer (alacritty printing 4000 lines then a `ps`, a continuous 3000-line loop >45 s, 60 lines typed into an interactive alacritty over QMP, and 20 sequential `alacritty -e /bin/true` launches) completes with the shell responsive. Pin: host `vfs::tests::a_mapped_inodes_identity_uses_the_device_captured_at_creation` asserts `identity` answers the cached device with the inode number (host-built twin of machine-only `FilePages`). Gate `build/gate-vma-lock.log`: host 1796/0, x86_64 `PASS 390 programs, 6 lanes, kunit 528/0` in 79 s, clippy within the ratchet, both kernel targets build, both fmt workspaces clean. §5.8.


**item 467** (2026-12-17). **A pty's peer through its master: TIOCGPTPEER.** Running alacritty in weston-terminal on the weston desktop ended before a window with `Error: Os { code: 25, kind: Uncategorized, message: "Not a tty" }`; a headless-weston reproducer (weston DRM + `weston-terminal --shell=...` logging its transcript) showed a real pty slave (`tty` = `/dev/pts/7`, `stty -a` works) and strace pinned `ioctl(25, TIOCGPTPEER, 0x80102) = -1 ENOTTY` (`O_RDWR|O_NOCTTY|O_CLOEXEC`). Rustix's pty setup uses `TIOCGPTPEER` (`0x5441`, `_IO('T', 0x41)`) instead of `TIOCGPTN` + `open("/dev/pts/N")`; mpos had no arm for it. The host table measured with `docs/notes/probes/probe_ptpeer.c` (Linux 7.2.14): locked master `O_RDWR` → `EIO`, locked `O_PATH` → fd with `F_GETFL=0x200000`, unlocked `O_RDONLY`/`O_WRONLY` → `F_GETFL=0`/`1`, `O_RDWR|O_NOCTTY|O_CLOEXEC` → `F_GETFL=0x80002` and `FD_CLOEXEC=1`, slave name chmod 000 still opens (permissions are not consulted through the pair), `/proc/self/fd/N` → `/dev/pts/N`, a slave fd → `EIO`, a pipe/regular file → `ENOTTY`, a closed fd → `EBADF`. The fix is the `0x5441` arm in `src/syscall/linux/fs/ioctl.rs`: it takes the master's pair, checks the lock unless `O_PATH`, builds the same `PtySlave` node devpts serves, installs a `File` with access mode, status/born flags, `FD_CLOEXEC`, `sync_nonblocking` and the `/dev/pts/N` label/device by the same rules a path open uses (`vfs::pty::Pty::locked` made `pub(crate)`). After: alacritty `-e /bin/true` in weston-terminal returns 0 with no error; new guest+host test `user/tests/src/bin/drivers/t-ptpeer.rs` passes all 14 claims on both (locked/O_PATH, flags, `FD_CLOEXEC`, `TCGETS`, `/proc/self/fd` name, typed bytes, chmod 000, slave EIO, pipe ENOTTY, closed EBADF). Named: mpos's `SPENT_AT_OPEN` strips `O_CLOEXEC` from `F_GETFL` where this Linux reports it back - a pre-existing F_GETFL divergence the peer descriptor inherits. Gate `build/gate-ptpeer.log`: host 1795/0, x86_64 `PASS 390 programs, 6 lanes, kunit 528/0` in 116 s, clippy within the ratchet, both kernel targets build, both fmt workspaces clean. §12.11.


**item 466** (2026-12-17). **A compiler startup re-read its driver every time.** `strace -wc cargo r` on hello-world put 55 % (24 calls, 1.54 s) in `futex` and 40 % (20 calls, 1.11 s) in `poll`; a time-stamped trace showed the polls were cargo's two pipe reads of four `rustc` probe children (0.20 s each, `wait4` right after) and the futex waits were cargo's completion condition while the compiler ran (0.425 + 0.499 + 0.499 + 0.149 = 1.57 s; the two 0.499 s waits returned `ETIMEDOUT` at deadlines exactly 500 ms out, not a missed wake). The primitives themselves are fast (two-thread probe: futex wake-to-waiter p50 15 us / p99 19, pipe-`poll` wake p50 17 us / p99 59, `getpid` 0.72 us, unmatched `FUTEX_WAKE` 0.67 us). What was slow: `rustc --version` cost 0.21 s on every invocation and `/proc/diskstats` showed each read 73 080 sectors (37.4 MB) from `vda2` — the hot part of the 296 MiB `librustc_driver.so`; a clean `cargo r` read 362-382 MB and took 2.84 s. The ext4 block cache was 512 sets x 4 ways x 4 KiB = 8 MiB, sized for a directory scan and smaller than the toolchain's working set (39 MiB driver + 45 MiB cargo binary), so each process evicted what the next read. `CACHE_SETS` is 16384 now (same four ways, lazy slot buffers: 256 MiB at most, ~5 MiB empty metadata), and the two aliasing tests size their counting device from `CACHE_SETS`. After, same four-core KVM guest: cold `rustc --version` 0.21 s / 37.4 MB as before, cached 0.05 s / 0 sectors (measured at 128 MiB where the 39 MiB driver already fits); `cargo clean; cargo r` 2.84 s / 362 MB → 1.66 s / 92 MB cold and 1.28 s / 12 MB on the next run (user time stays 1.0-1.1 s). Pin: host `vfs::ext4::cache::tests::a_compiler_sized_working_set_is_not_reread` demands a 10240-block (40 MiB) working set twice and requires the second pass to add no device reads; with `CACHE_SETS` restored to 512 it fails. Named: it is still a fixed-capacity block cache rather than a reclaimable page cache, a working set over 256 MiB evicts by LRU, and the first cold pass still reads from the device. Gate `build/gate-cache256.log`: host 1795/0, x86_64 `PASS 389 programs, 6 lanes, kunit 528/0` in 98 s, clippy within the ratchet, both kernel targets build, both fmt workspaces clean. §10.19.


**item 465** (2026-12-17). **A terminal run's shutdown died of SIGSEGV in the host's Mesa, not in the guest.** In a host fish shell `cargo xtask run --mode terminal` stopped at shutdown and the shell reported the job terminated with SIGSEGV; the guest had reached `mpos: reboot`, so its `reboot(2)` → `isa-debug-exit` status (33) was never read. The signal was QEMU's at `qemu_cleanup`: `egl_cleanup` in the host's `libgallium` (the 2026-10-14 `coredumpctl` reading already recorded beside `machine.toml` and in `9930b04a`, which made the gate force the 2D card for the same crash). A terminal boot has no window, yet `machine_args` attached the configured `virtio-gpu-gl-pci`; because QEMU refuses a GL card beside `-display none`, `wiring` handed it `-display egl-headless,gl=on`, so a boot that drew nothing created a host GL context, asked for a render node, and exited through Mesa's GL teardown. The fix makes `qemu::card_for` answer the card a boot actually attaches: `Console::Run(Terminal)` and `Console::File` get `virtio-gpu-pci` whatever `qemu.gpu` names and `windowless_display` is `none`; `mirror`/`gui` keep the configured GL card and its `,gl=on` context. Measured on this host (TCG, no `/dev/dri`, so the GL arm's crash reading is the recorded one): the 2D card's `poweroff -f` reaches `mpos: reboot` and returns exit **33** (349.5 s TCG boot), QEMU refuses `virtio-gpu-gl-pci` beside `-display none` verbatim, and the new `xtask::qemu::a_boot_that_renders_nowhere_never_attaches_the_gl_card` pins both headless consoles on the 2D card with no `egl-headless` while `mirror`/`gui` keep the GL card and `sdl,gl=on`; `the_gpu_is_the_machines_choice_and_nothing_elses` and `an_interactive_run_opens_a_window_for_the_framebuffer` assert the same rule. `cargo test -p mpos-xtask` 187/0, fmt clean; no kernel code changed so the kernel gate was not rerun here (the host has no `/dev/kvm`). Named: a windowed GL boot still exits through the host Mesa teardown (the launcher cannot answer that), and `--mode mirror`/`gui` still require a render node. §7.4i.


**item 464** (2026-12-17). **A 4 KiB-block volume journals block 0, and the parser refused it.** A guest hard-killed mid-write came back with its root read-only (`touch` → EROFS) and the line `ext4: journal replay failed (the journal is not a log this driver can replay); mounted read-only`. The mount's own words, printed on the crashed image, cleared the suspects: `must_read_only` false, `needs_recovery` false, `has_meta_bg` false, `metadata_csum_ok` **true** (the volume carries no `metadata_csum`; stored csum `0x0`) — the mode came from `replay_journal`, not from the checksum branch. The journal's superblock named a transaction (`s_start` 1, `s_sequence` 182991) whose descriptor was whole but whose first **tag named FS block 0**, and `descriptor_tags` refused exactly that (`if blocknr == 0 { return None }`). On this volume `dumpe2fs -h` says `Block size: 4096`, `First block: 0`, so block 0 *is* the superblock's home (`s_first_data_block` 0) and every transaction touching the free counters journals it: the kernel wrote descriptors its own replay refused, while `debugfs -R "logdump -a"` read the same descriptor as six tags plus a commit and `e2fsck` replayed past it. The rule was a torn-array heuristic — a zeroed tag array looks like block 0 — that cannot tell the legal case from the torn one, and on a 4 KiB-block volume the legal case is the common one. The rule is gone and the check that can tell them apart stays: a zeroed array carries no uuid, and the uuid test refuses it (at the first tag and at a zeroed tail behind a whole one — the shape the user's torn-descriptor pin builds). After, the same crash replays: no `journal replay failed` line, root `rw`, `touch` answers `WRITE-OK`, 7051 of the churn loop's files are back and the uncommitted tail is lost, and `e2fsck -fn` adds no new error. Pins: `mpos-ext4` `a_descriptor_may_name_block_zero` and `a_zeroed_tag_array_is_refused`, and `vfs::ext4::tests::a_log_that_names_block_zero_is_replayed` (a committed transaction naming block 0 mounts read-write and the block lands). Named: the image carries a *pre-existing* `/usr/bin` (inode 27) directory defect — block 3, offset 56, a dirent with `rec_len` 0 and a `pkg…` tail in it — dated to image assembly, in a directory this round never wrote, inherited across the incremental image updates the way §3.130's inode 9523 was; it aborts `e2fsck -fn` before the directories this round wrote, and a from-scratch install is blocked by the mirror no longer serving `libxml2`. Gate `build/gate-block0.log`. §3.131.


**item 463** (2026-12-17). **A cached page was planned as a fetch.** `cargo clean; cargo r` on a hello-world crate read 3.0-3.2 s in the guest against 0.09 s on the host, with `strace -wc` putting 96 % into `futex`+`poll` — `cargo` waiting for `rustc`, whose own cost was 1.38 s for the file and **0.28-0.31 s for `rustc --version`**, i.e. what its 310 MiB `librustc_driver.so` costs to fault in. The instrument is `docs/notes/probes/probe_read_shape.rs` (the same static binary on both machines): a private mapping of an ext4 file faults at 13.4 us/page (1 MiB), 18.6-20.0 (8 MiB) and 20.3 (64 MiB) against the host's 0.2, while tmpfs — the same kernel with a page source that has no device — is 2.1; and a warm 4 KiB `read()` is 13.1 us where 64 KiB reads of the same warm file are 3.6 us/page. The device was not the cost: `/proc/diskstats` moves nothing across a warm 4 KiB pass (+0 sectors over 256 reads, +2584 on the cold one). The cause is `read_at`'s demand run: `contiguous_run` walks up to sixteen extents (`bmap_lookup` per block) before anything asks whether the block is already resident, so a page-at-a-time reader paid the plan on every page for bytes the cache held — some 8-10 us of the 13; a 64 KiB reader amortises the same plan over sixteen pages, which is why that shape looked healthy. `Mount::block_resident` now answers first, a resident block is read as one block with no plan, and the run still fires for a block that has to be fetched. After: warm 4 KiB read 13.1 → 5.1 us, faulted page 13.4 → 4.0 us cache-warm and 9.9 cold, `rustc --version` 0.31 → 0.26 s, `--emit=metadata` 0.61 → 0.56 s, `-C debuginfo=2` 1.38 → 1.26 s, `cargo build` 3.0-3.2 → 2.3 s. Named: the remaining 5.1 us against tmpfs's 2.7 is the per-call inode-record read-and-checksum plus the extent lookup plus the copy (the driver's metadata work, not this rule); the cold path still takes one 4 KiB device request per page except where a run covers sixteen; the LAPIC timer's mode writes were implemented and measured neutral (KVM answers LAPIC MMIO in the kernel, unlike §10.16's HPET) and reverted rather than landed unmeasured; and the gap to the host is still ~20x, most of what is left being the guest's ~2 GB/s memory rate against the host's 6.5. Pin: host `a_resident_block_is_copied_not_planned` counts demand-run plans (`RUN_PLANS`, beside `note_run_begin`) instead of a clock — three whole-block reads of a block the mount's own write left resident add none, and the test fails with the rule removed. Gate `build/gate-readplan.log`. §10.18.


**item 462** (2026-12-16). **What a descriptor that is not a file says it is.** `cargo r` in the guest printed `failed to connect to jobserver ...: file descriptor 3 ... is not a pipe` and then built anyway, which is why it read as noise: cargo's jobserver client fstats the fds `CARGO_MAKEFLAGS` names and requires `S_ISFIFO`, and this kernel answered `S_IFREG|0644` for a pipe — measured in the guest through raw `syscall` (`pipe`, `socketpair`, `/dev/null`, an ordinary file) against the host (`docs/notes/probes/probe_desc_mode.c`: `0o010600`, `0o140777`, `0o020666`, `0o0100644`). The cause is the anonymous families' own metadata: `vfs::pipe::pair_ends` minted both ends of a pipe with `kind: NodeKind::File` on the claim that Linux answers `File` there and `S_IFIFO` only for a FIFO opened through a name, and `DuplexEnd::metadata` did the same for a `socketpair` half "because the vocabulary has no better word" — measured, `pipefs`'s inode *is* `S_IFIFO|0600` and any socket descriptor is `S_IFSOCK|0777` (a bound *name* is the umask's `0o140755`, the one row the old `Socket` default matched). The pair is `NodeKind::Fifo` with a per-end mode of `0o600` and a FIFO's ends carry `0` so their name's word stands, `DuplexEnd` is `NodeKind::Socket` with `mode()` `0o777`, and nothing new is policed: `reported_mode` passes a nonzero `mode()` through without claiming `keeps_modes`, so a pipe's reads and writes stay its handler's business. After: pipe `0o010600`, socketpair `0o140777`, `/dev/null` and the ordinary file unchanged. Beyond the warning, every `S_ISFIFO`/`S_ISSOCK` reader was misled — a build script's `rustc` shares no jobserver tokens, `test -p`/`find -type p` and the `tar`/`zstd` stdin checks read a pipe as a file, and `ps`/`lsof` typed descriptors wrong. Pins: host `vfs::pipe` tests `a_pipe_is_a_fifo_with_the_missing_permissions` and `a_socketpair_end_is_a_socket`, and `t-fstat`'s six new claims (a pipe is `S_IFIFO` and `0600`, a socketpair end is `S_IFSOCK` and `0777`, each with its own success claim), with the probe as the instrument. Named divergence: a *named* FIFO's descriptor still reports the kind default `0o010644` rather than its name's word (`Channel` has no mode to hand its ends); `stat` of the name is unaffected. Gate `build/gate-desc-mode2.log`: `cargo xtask test --arch x86_64` `PASS 389 programs, 6 lanes, kunit 528/0` in 56 s, `cargo xtask clippy` within the ratchet, both kernel targets build, both fmt workspaces clean (this round's first sweep read 90 s and the rerun 56 s — the host carrying this round's own guests). §12.10.


**item 461** (2026-12-16). **A sub-tick wait was handed to the tick by a boundary the clock only guessed.** A 1 ms `nanosleep` came back in 1.0-3.2 ms, and `t-sleep-subtick` could not see it — its claim is each half's *minimum*, which was 1.04 ms. The probe (`docs/notes/probes/probe_sleep_overshoot.rs`, 100 calls per duration, four-core KVM) separated the two candidates: the `min` column was 21-50 us late for every request, i.e. the one-shot's ns-to-counts conversion plus the wake path, and *better* than the host Linux's own 50-60 us timer slack (measured 750 us → 805 us, 1.5 ms → 1.556 ms), while the buckets put 86 of 100 two-millisecond calls at 3.6-4.0 ms — one whole period late, the tick. The cause is `Table::arm_next_wake`'s boundary: it armed the one-shot only for a deadline before `now / ns_per_tick + 1`, the next multiple of the period *in the clock's timeline*, but the tick's phase is not the clock's zero — `OFFSET_NS` pins the HPET clock to the tick counter at a mid-period hand-over — so the modelled boundary sat a fixed offset from the real one and waits in that gap were handed to a PIT that had never been armed for them. The clock already publishes the counter at each tick (§10.16's anchor), so `hal::Clock::next_tick_ns()` now answers the real boundary (anchor + period; `(ticks + 1) * period` without an HPET, whose arithmetic is exact) with the division kept as the fallback for a port that cannot name it, which leaves the second machine's EL1 virtual-timer boundary untouched. After: `min`/`avg` 1037/1068 us at 1 ms, 2021/2066 at 2 ms, 3036/3073 at 3 ms, 8050/8109 at 8 ms, 98-100 % of samples in the +0..200 us bucket. Named, not fixed: `nanosleep` still truncates to whole milliseconds (`abi::nanosleep_ms` and its host pin), so 1.5 ms sleeps 1.0 ms where Linux sleeps 1.556 ms — a duration divergence, its own round. Gate `build/gate-subtick2.log`: `cargo xtask test --arch x86_64` `PASS 389 programs, 6 lanes, kunit 528/0` in 60 s, `cargo xtask clippy` within the ratchet, both kernel targets build, both fmt workspaces clean (this round's first sweep read 88 s and the rerun 60 s — the host was carrying this round's own guests). §10.17.


**item 460** (2026-12-16). **A system call paid two traps for the time and one for its own core id.** The guest's `cargo --version` took 1.60 s, and `strace -c` put 753 calls against 1.01 s — a fixed cost per call. Measured under KVM on four cores with userspace `rdtsc`: `getpid` 361 283 cycles (95 µs) against 968 natively, `mmap`+`munmap` 1 084 996, `clock_gettime` 414 365, and a flat distribution (min 271 320 over 20 000 calls). Sampling the PC through QEMU's gdb stub (100 samples) put 81 % in `hpet::read64` and 16 % in `__cpuid_count` — the counter is two memory-mapped loads and `CPUID` is always emulated, so both are traps: 11.5 µs per counter read, asked five times per call (the span instrument's two, the itimer's, the flush settlement's, each wait's deadline), and `core_index()` was `cpuid(1)` asked by every scheduler-table borrow. The PIT handler now samples the counter once a period and publishes it with the TSC of the same instant under a seqlock, readings between ticks interpolating the TSC delta scaled by the ratio the last two anchors measured and clamped below one tick — the HPET stays the referee (the TSC alone was refused: its drift does not announce itself), and a fixed cache window was refused as a clock that steps. The core's slot comes from `STR` (each core loads its own TSS, so the descriptor index is the slot) with `cpuid` only before a TSS is loaded, and the APIC id is cached per slot; the first version read the descriptor index as one entry apart and put core 1 on core 2's TSS — a TSS takes two GDT entries (selectors 40/56/72/88) — which killed the four-core boot mid-line at the handoff, and the distance is halved and range-checked now. After: `getpid` 3 101 cycles, `mmap`+`munmap` 14 826, `clock_gettime` 3 065 (native 1 118), `cargo --version` 0.12 s; the clock's rate cross-checked against `rdtsc` (263 600 ns per 10^6 cycles, 10.02 ms over a 10 ms window), 200 000 readings with zero backwards steps and a 2 ns minimum step, 100 ms `nanosleep` at 100.5 ms. Named: the sub-tick wake's own 1.0-3.2 ms jitter (unchanged, `t-sleep-subtick`'s), and the second machine untouched (its clock is `mrs`). Gate `build/gate-cargo-latency2.log`: `cargo xtask test --arch x86_64` `PASS 389 programs, 6 lanes, kunit 528/0` in 61 s, `cargo xtask clippy` within the ratchet, both kernel targets build, both fmt workspaces clean (the sweep's first run hit a lane's 90 s quiet bound in `blk-drain.a_flush_beside_a_read_keeps_the_ring_clean`; the rerun was green). §10.16.


**item 459** (2026-12-16). **Every metadata edit is one operation: the exchange doors, the inode-record setters and `truncate`.** The user's `rm -rf .rustup/` answered `can't stat …: Data consistency error` (EUCLEAN) again on an image items 450/451 had fixed. The repro (boot, churn, hard poweroff, boot, `rm -rf`) answered 21 EUCLEAN lines and `e2fsck -fn` named the damage: `目录 inode 9523，块 #1，偏移量 248：目录已损坏` - a corrupted directory block, not §3.33's links-0 dirent; its walk shows the valid entry stream with eleven 12-byte regions carrying the previous version's bytes, a block that is a mix of two versions. An audit of every metadata-edit door found three groups outside the operation: `exchange_children`/`exchange_with` (their four-byte entry rewrites), `set_owner`/`set_mode`/`set_flags`/`set_times`/`touch_atime` (a copy that preserves modes and times calls them on every file), and `truncate` (record, bitmap, group descriptor and data blocks). Edits made outside an operation ride the cache's dirty set and a write-back pass writes them with no commit point behind them; a hard poweroff in that window leaves a torn block. All three groups now take `begin_operation`/`end_operation`, the same promise §3.127 gives the other doors, with `truncate`'s large edits staying inside the map's prefix split. Pin `a_crash_in_an_exchange_leaves_the_two_names_together` sweeps every write point of one exchange: both names survive and the pair is wholly as it was or wholly swapped (the host fixture's write-back pass journals the same edits, so the pin is a coherence regression; the installed image is the discriminator). Installed-image evidence: on the user's damaged image the fixed kernel's churn (create + chmod + utime, 200 iterations) under a hard poweroff added no new error - only the pre-existing inode 9523 remained - and the second boot's `rm -rf` answered zero EUCLEAN (the scratch logs were pruned by the gate). A fully clean end-to-end boot is a named divergence this session could not complete: a fresh rootfs install fails because the Alpine repository no longer serves `libxml2`, and the repaired base-Alpine image's serial getty is disabled by the failed install's skipped console-config step. Gate `build/gate-ext4-130.log` exit 0: host 1779/0, x86_64 `PASS 389 programs, 6 lanes, kunit 528/0`, aarch64 `PASS 388 programs, 6 lanes, kunit 504/0`; host `vfs::ext4` 217/0, full host suite 1025/0, `cargo xtask clippy` within the ratchet, depgraph 8/8, both fmt workspaces clean. §3.130.


**item 458** (2026-12-15). **A block flush takes the mailbox claim and never leaves a two-descriptor chain for the drain.** A four-core installed-image boot panicked in `virtio-drivers`' `queue.rs:459` (`assertion left == right failed`, `left: 2 right: 3`). `BlockDev::flush` called the crate's synchronous `VirtIOBlk::flush()` without the mailbox claim; its request is `[req][resp]` (2 descriptors), and beside a parked read/write it could get `WrongToken` and leave that chain in the used ring, which the next submitter's `drain_abandoned` recycled as a 3-descriptor read/write chain. Both drivers' `flush` now claim the mailbox through a shared `claim()` helper, drain abandoned entries before the synchronous flush, and finish the claim after; the boot/no-line path stays synchronous under the device lock. Pin `blk-drain.a_flush_beside_a_read_keeps_the_ring_clean`: 64 flushes beside a looping reader, every flush true and every read matching control (`64 flushes beside 17850 parked reads`, x86_64 one-lane kunit 88/0, `build/test-flush-x86.log`; aarch64 `64 flushes beside 1811 parked reads`, kunit 84/0, `build/test-flush-a64.log`). Full gate `build/gate-flush-final.log` exit 0: host `1778/0`, x86_64 `PASS 389 programs, 6 lanes, kunit 528/0`, aarch64 `PASS 388 programs, 6 lanes, kunit 504/0`. §17, last entry.


**item 457** (2026-12-15). **A panic's raw report is ordered after the line queued just before it.** On the same installed-image boot as item 456, the panic report was unreadable: bytes of `KERNEL PANIC: panicked at src/drivers/virtio/blk.rs:293:17:`, `virtio-blk completion lost between the flag and the ring`, `  noticed on core 2` and the immediately preceding `mpos: blk completion never reached the ring: me=3 token=0` interleaved character by character. `print_line` returns once the line fits the transmit ring; the panic handler then streamed its report through the polled raw writer while the ring's queued line was still draining into the same UART data register. `console::note_panicking` now claims one `PANIC_CORE` (a second panicking core halts), sets `PANICKING`, waits for the new `RING_SUBMITS` gate to reach zero, and calls the new `hal::serial_tx_drain()` (`tx_ring::drain`) to move all accepted bytes to the UART in order and disarm the transmit interrupt without waking waiters; `write_bytes`/`vc_output` drop lines once panicking, every ring submit goes through the guarded gate, `print_args`' panic branch streams only on the owning core, and x86_64's raw `serial::write_bytes` takes a leaf `SpinLock` like aarch64's polled writer. Existing `smp` wire pins stay green; `build/run-after-mailbox.log` reaches `mpos login:` with no interleaved report. §17, last entry.


**item 456** (2026-12-15). **One block mailbox claim across cores.** A four-core `cargo xtask run --mode terminal` boot panicked at `src/drivers/virtio/blk.rs:293` with `mpos: blk completion never reached the ring: me=3 token=0` and `virtio-blk completion lost between the flag and the ring`. The PCI and MMIO block mailboxes kept `BUSY`/`WAITER`/`HOLDER`/`HOLDER_GEN` as separate atomics guarded only by `sync::irq::with` (a per-core mask): `finish_request` cleared `BUSY` before the rest, and two waiters could both enter the dead-holder reset and both win the reset-then-swap race, submitting two chains into one used ring so the first token pinned the FIFO head; `holder_exited` could also pair a new holder with the old generation. The shared `BlkMailbox` (`src/drivers/virtio/mod.rs`) now puts holder, queue, completion flag and waiter transitions under one cross-core `Locked` section, packs the holder tenant (slot 8 bits + generation 56) into one lock-free `AtomicU64` for the interrupt path, wakes only outside the lock, makes wait registration idempotent, and clears the waiter on a polled completion instead of waking under the device lock. Pins: `mmio-mailbox.a_dead_holders_claim_is_taken_by_exactly_one_racer` (two AP racers, one winner) and `a_waiting_claimant_is_registered_once`; gate `build/gate-final-mailbox-console3.log` exit 0: host `1778/0`, x86_64 `PASS 389 programs, 6 lanes, kunit 522/0`, aarch64 `PASS 388 programs, 6 lanes, kunit 498/0`; installed-image `build/run-after-mailbox.log` reaches `mpos login:` with no block panic. §17.


**item 455** (2026-12-15). **The x86_64 application processor's timer hands a handled signal over at the trap.** Four-core x86_64 sweeps failed `t-iret` (`count exhaustion after 400000000 of 400000000 iteration(s)`) and `t-signal-trap-door` (`the interrupted rip is inside the loop it was running`, `0x0`): a user loop spinning on an application processor did not see a pending signal until its next syscall. The AP timer vector was an `x86-interrupt` handler (`apic_timer`): that ABI keeps the interrupted GPRs behind a prologue Rust cannot address, so it never called `deliver_at_trap` - unlike the boot core's PIT `timer_stub` and aarch64's `irq`, whose tick hands a handled signal over at the trap before preempting. The vector now uses a hand-written `apic_timer_stub` building the same fifteen-register `TrapRegs` block as `timer_stub`; `rust_apic_timer` charges the AP tick (not the PIT core's sub-tick one-shot), EOIs the LAPIC, delivers a pending signal at the trap before `preempt_at`, and the stub reloads the debug registers before `iretq`. Pins: `t-signal-trap-door` and `t-iret` pin their subject thread to an application processor when the lane has one (one-core lanes print the skip); counterfactual removing `deliver_at_trap` from `rust_apic_timer` reddens exactly `t-signal-trap-door` (`the interrupted rip is inside the loop it was running (0x0 in 0x43f740..0x43f940)`, `build/counter-ap-trap.log`). Full four-core sweeps are green on both arms: x86_64 `PASS 389 programs, 6 lanes, kunit 510/0` (`build/exp-4c-x86-ap-trap-fix.log`), aarch64 `PASS 388 programs, 6 lanes, kunit 486/0` (`build/exp-4c-a64-ap-trap-fix.log`). Default gate `build/gate-final-ap-trap.log`: host `1778/0`, x86_64 `PASS 389 programs, 6 lanes, kunit 510/0`, aarch64 `PASS 388 programs, 6 lanes, kunit 486/0`. §17, last entry.

**item 454** (2026-12-15). **The timer armed flags are published under the task-table lock, after the record they announce.** Two post-fix four-core aarch64 sweeps (`build/exp-4c-a64-fix.log`, `build/exp-4c-a64-fix2.log`) each lost one otherwise-green claim to timers never firing: `t-sfd-timer-record` (`the expiry is readable through the signalfd`, no record in 3000 ms) and `t-timer-cpuclock` (`the record goes to the named thread`, 0 records on tid 131), both passing alone. Root: `timer_arm` stored `POSIX_TIMERS_ARMED = true` before taking the table lock, and `itimer_swap` did the same for `ITIMER_ARMED`; the scan on core 0 (`check_posix_timers`/`check_itimers`) runs under the same table lock and writes the flag back to what it saw. A scan interleaved between the early store and the timer's insertion saw no armed timer, stored `false`, and left every POSIX/real timer invisible to the boot core's scan for the rest of the boot. Both doors now store the flag inside the `with_table` closure after recording the deadline (disarms stay silent), so a scan that wins the lock first sees the timer, and one that runs before the arm leaves `false` before the arm's own store lands. Pin `sched.timer_flags_are_published_under_the_table` opens the window with a selftest gate: a task on another core arms a 1,000,000-tick timer, the boot core scans and stores `false`, the gate lifts, and the flag must be true; counterfactual restoring the pre-lock store fails `a scan cleared POSIX_TIMERS_ARMED after the timer was armed` (`build/counter-timer-flag.log`, kunit 84 passed / 1 failed). Two further full four-core aarch64 sweeps are green (`build/exp-4c-a64-timer-fix.log`, `build/exp-4c-a64-timer-fix2.log`: `PASS 388 programs, 6 lanes, kunit 486/0`). Default gate `build/gate-final-timers2.log`: host `1778/0`, x86_64 `PASS 389 programs, 6 lanes, kunit 510/0`, aarch64 `PASS 388 programs, 6 lanes, kunit 486/0` (the first invocation of the same tree lost x86_64's `t-iret` alone to the recorded `count exhaustion after 400000000 of 400000000 iteration(s)` CPU-time-signal flake, `build/gate-final-timers.log`). §17, last entry.

**item 453** (2026-12-15). **A cross-core child's CPU folds into its parent's child totals — pinned.** §17's online-set runs of 2026-12-12 left one open lead (`t-times` read 0 from `getrusage(RUSAGE_CHILDREN)`, `times()`'s `tms_cutime` and `/proc/self/stat` for a CPU-burning child the parent had waited): the `reap` fold branch appeared never to run for a child that exited on another core, and the next probe (recording reap calls per core) was never executed. The shipped tree passes the shape: `t-times` now forks a second child that pins itself to the highest online core with `sched_setaffinity`, burns until its own `tms_utime` grows, exits and is waited; the parent's child CPU must grow across it (`before 4000 us, after 28000 us` on the four-core x86_64 lane). A one-core lane prints the skip rather than claiming a crossing it cannot make. Measured `MPOS_CPUS=4 MPOS_TEST_LANES=1 cargo xtask test --arch x86_64 t-times`: `PASS 1 programs, 1 lanes, kunit 84/0`; the default both-arm gate `build/gate-sched-retire.log` (which includes this edit) is `PASS 389 x86_64 / 388 aarch64 programs`. §17.

**item 452** (2026-12-15). **A reaped slot is retired from every scheduler queue before it goes back to the allocator.** A full four-core aarch64 sweep (`MPOS_CPUS=4 MPOS_TEST_LANES=6 cargo xtask test --arch aarch64`) panicked lane 4 right after `t-signal-park`'s child was killed: `KERNEL PANIC: panicked at src/sched/runtime/task.rs:2490:32: there is no task 9`, with the stack through `vectors::irq -> virtio::mmio::complete_irq -> sched::runtime::task::wake -> Table::task`. `complete_irq` had loaded a mailbox `waiter` slot whose task had begun a block transfer, and `wake` found an uninterruptible `sleeping` entry for `TaskId(9)` while `tasks[9]` was `None`. A task marked `exited` by `end_group_siblings` while it was still running on another core could go on to run its park/requeue closure after the group's retire and put itself back into the ready or sleep heap; the reaper then freed the slot without taking the id out of those queues, so the next completion interrupt woke a task that no longer existed. The fix retires an exited outgoing task in `Table::hand_over` after its prepare closure, retires the id in `Table::reap` before clearing the slot, makes `wake` read `home_core` through `tasks.get` so a stale sleeper is a miss rather than a panic, and gates `complete_irq`'s wake on `!holder_gone()` so a dead tenant's recorded generation is not woken. Pin `sched.a_reaped_slot_leaves_no_sleep_entry` (the selftest door builds exited+slept+reap, asserts the slot is gone and `wake` misses); counterfactual removing the reap retire reddens exactly it (`reap freed a slot that still had a sleep entry queued`, `build/counter-reap-retire.log`). Default gate `build/gate-sched-retire.log` exit 0: host `1778/0`, x86_64 `PASS 389 programs, 6 lanes, kunit 504/0`, aarch64 `PASS 388 programs, 6 lanes, kunit 480/0`. Two post-fix four-core aarch64 sweeps no longer panic (81 failures in the pre-fix run became one claim each): the remaining single failures were `t-sfd-timer-record` and `t-timer-cpuclock`, each passing alone on the same four-core machine; they are recorded as a separate four-core timer finding rather than folded into this fix. §17, last entry.

**item 451** (2026-12-15). **The installed `64BIT` journal is written wide, a freed extent inode keeps a parsable header, and an operation flushes prior dirty cache.** The installed image's journal superblock declares `journal_incompat_revoke journal_64bit` (`s_feature_incompat` 0x3), and `journal_transaction` refused wide tags: every operation fell back to direct writes and the torn-`rmdir` promise was not in force on the very image item 450 enabled the journal for. `descriptor_block_tags(sequence, uuid, entries, wide, block)` now lays 12-byte tags (`low be32`, `checksum be16`, `flags be16`, `high be32`) when the superblock's `wide_tags()` says so, with the bound `(block_size - 28) / 12` and `journal_capacity` following the width; narrow still refuses a block above 32 bits. Pins: crate `a_wide_descriptor_the_writer_lays_out_reads_back` (block numbers `0x1_0000_0102`/`0x2_0000_0003`, full capacity, narrow refusal); host `a_wide_tag_journal_takes_a_transaction_instead_of_writing_directly` (sequence +1, `s_start = 0`, descriptor read back wide names block 90) and `a_crash_in_an_rmdir_on_a_wide_tag_journal_is_one_transaction`; counterfactual `build/counter/wide-journal-counter.log` (`a wide-tag journal takes the transaction` false; `name=false inode=true` after one write). The crash probe then found `free_inode` zeroing `i_block` under `EXTENTS_FL`, so e2fsck's `check_inode_block_sanity` counted 13 freed records in inode-table block 1613 insane and `e2fsck -fy` deleted the live inodes 9153-9155 beside them; freeing now writes the empty extent header (`EXTENT_MAGIC`, zero entries, `eh_max = 4`, depth 0) Linux's `ext4_free_inode` writes; pin `a_freed_inode_keeps_a_parsable_extent_tree`, counterfactual `build/counter/freed-header-counter.log` (`4 unparsable freed trees of 4`). Finally `begin_operation` now flushes prior dirty cache under the gate before opening its map, so a later create cannot fold a `write_at`'s cached inode record into its transaction while the block bitmap bit stays in memory; pin `a_power_loss_keeps_a_written_files_blocks_marked_in_the_bitmap`, counterfactual `build/counter/powerloss-counter.log` (`inode 13 names block 14 whose bitmap bit is clear after the power loss`). End-to-end installed-image probe `build/rm3-run.log`: hard poweroff mid-`mkdir`/`rmdir` churn leaves `e2fsck -fn` exit 0, boot 2 replays, removes the crashed tree and writes/cats a file, and `e2fsck -fn` is exit 0 again (`RESULT: PASS`). Host `vfs::ext4` 216/0; gate `build/gate-ext4-129.log` exit 0: host `1779/0`, x86_64 `PASS 389 programs, 6 lanes, kunit 498/0`, aarch64 `PASS 388 programs, 6 lanes, kunit 474/0` (`MPOS_TEST_QUIET=180`), `cargo xtask clippy` within the ratchet, depgraph unmoved, both fmt workspaces clean. §3.128, §3.129. Named: a no-journal volume keeps cached write-back and a file write remains a non-operation dirty edit committed when the next operation opens; checksummed journals stay refused.


**item 450** (2026-12-14). **A hard poweroff no longer tears an `rmdir`: the journal is on and its commit point is ordered.** `rm -rf .rustup/` on an installed image failed with `can't stat …: Data consistency error` (EUCLEAN, 117 — `VfsError::Unclean`) and OpenRC could not create `/var/log/wtmp`. debugfs on the extracted root named three dirents under `.rustup/tmp/m8nlkrdzer3dopje_dir/rust-docs/share/doc/rust/html/` (`alloc`, `book/second-edition`, `clippy`) pointing at inodes 1898, 9149 and 9162 — all directories with `Links: 0`, §3.33/§3.34's torn-`rmdir` shape again. Root cause was a build decision: §3.85–§3.88's one-transaction promise was gated on `has_journal`, and every installed/sweep root was built `-O ^has_journal,^metadata_csum`, so `begin_operation`/`end_operation` were no-ops and a hard poweroff (the harness exits QEMU without unmounting) split one `rmdir` across write-back batches. The medium could honour a barrier: an 8 GiB image puts a 64 MiB narrow-tag journal in inode 8 (4 KiB blocks, 16384 log blocks) and virtio-blk implements `flush`. The fix turns `has_journal` on by default (`rootfs.toml`, `xtask/src/config.rs`, `lay_ext4`, sweep medium); makes the commit point durable only after descriptor+data+commit are flushed, with home blocks and the clean-head checkpoint each behind their own flush; serialises operations and non-operation edits on a park-based re-entrant `JournalGate` keyed by owner; keeps operation edits in a bounded per-core map outside the cache dirty set with an owner read overlay and post-commit way invalidation, checkpointing a committed prefix at 4 MiB and splitting by log capacity into several committed transactions; skips the 64 MiB log read at mount when `s_start == 0`; clears a stale `INCOMPAT_RECOVER` on a clean log and sets writable only after successful replay; writes journal blocks direct to the device and reads its head direct; bounds a descriptor at `(block_size - 28) / 8` tags; stores a magic-word data block escaped; and refuses a `wide_tags`/`64BIT` journal for writing rather than laying down tags its reader would misparse. Pins: `an_operation_holds_its_blocks_out_of_the_write_back_set`, `a_nested_operation_commits_once`, `an_operation_split_by_its_memory_bound_keeps_both_halves`, `a_wide_tag_journal_is_written_directly_not_misparsed`, `a_stale_recovery_flag_is_cleared_when_the_log_is_clean`, `an_escaped_log_block_hides_the_magic_and_replay_puts_it_back` (corrected to read the data block at `s_first + 1`, not the descriptor at `s_first`), and `a_crash_in_an_rmdir_leaves_the_name_and_the_inode_together` with its write count derived from a clean run. Counterfactual: with the operation and journal off the name outlives the freed inode. A release-only defect surfaced on the guest and is fixed too: the owner's read overlay copied the map's bytes inside a `debug_assert!`, which a release build strips, so the aarch64 root saw a zeroed group descriptor and could not create `/mnt/share` (`NoSpace`); the copy is now unconditional with a committed-bytes fall-through, and the guest's root-file pins (`t-xattr`, `t-mknod`) are the discriminator host debug tests cannot give. Host `vfs::ext4` 213/0. Gate `build/gate-journal-green.log` exit 0: host 1775/0, x86_64 `PASS 389 programs, 6 lanes, kunit 492/0`, aarch64 `PASS 388 programs, 6 lanes, kunit 474/0` (`MPOS_TEST_QUIET=180` - this machine's `t-mmap-count` ran 84 s against a 76 s baseline and tripped the default 90 s quiet timer on six lanes), `cargo xtask clippy` within the ratchet, both fmt workspaces clean. §3.127. Named: a no-journal volume deliberately keeps the old write-back behaviour and a pre-fix image needs a rebuild or host `e2fsck`; a `64BIT` journal replays but is written directly and checksummed journals stay refused; the writer has no wraparound path; a volume whose checksum cannot be recomputed stays read-only.


**item 449** (2026-12-02). **The backup rule is one method on `Super`, demonstrated by an `info` example that reads an image.** Which groups carry a metadata copy is a fact of the *format* (the sparse bits and `s_backup_bgs`), but the rule lived in the allocator (`Core::is_backup_group`, item 448). It moved to `superblock::Super::is_backup_group(group)`, and `Core::is_backup_group` delegates - one question answered one way. A second caller needed it: `crates/ext4/examples/info.rs` (`cargo run -p mpos-ext4 --example info -- <image>`), which prints the superblock's decoded feature set, geometry, writability, backup-group list and a `dumpe2fs`-shaped per-group table (first/last block, free blocks/inodes with 64-byte-descriptor high halves, backup?, `bg_flags`), reading descriptors through `Super::group_desc_loc`. Pin `superblock::tests::a_backup_group_is_named_by_the_sparse_rule_the_superblock_carries` (no bit -> every group; `sparse_super` -> 0/1 + powers of 3,5,7; `sparse_super2` -> only 0 and its two named groups). Probe `probe-ext4-info.sh` builds a plain, a `sparse_super2` and a `meta_bg` image and asserts the example's group count, total free blocks vs `dumpe2fs -h`, and backup list vs a raw magic scan - all three agree (`groups=4/8/37`, backups `{0,1,2,3}`/`{0,1,7}`/`{0,1,3,5,7,9,25,27}`). Verified: crate suite 115/0, driver host suite 931/0, `cargo xtask clippy` within ratchet, both fmt clean. Kernel sweep not run (host-tested driver/crate; request was to verify outside the kernel). §3.121. Named: the example decodes `Group` itself (no crate parser yet) and prints `bg_flags` as hex.


**item 448** (2026-12-02). **A `sparse_super2` volume mounts and writes through the two backup groups its superblock names.** The bit was refused (missing from `COMPAT_SUPPORTED`, so `Super::parse` answered "does not know about"). It is a **compat** bit (`0x200`, bit 9), not ro_compat, and `mke2fs` sets it *with* `sparse_super`: measured on a 64 MiB, eight-group 1 KiB image, `compat=0x238`, `s_backup_bgs` (bytes `0x24C`/`0x250`) = **1, 7**, and a raw magic scan finds superblock copies only at groups **0, 1, 7** - so a reader testing only `sparse_super` would mark six phantom backups (3,5,6,7…) and miss the real ones. `Super` gained `has_sparse_super2` and `backup_bgs: [u32; 2]`; `Core::is_backup_group(g)` (`src/vfs/ext4/alloc.rs`, called by `init_block_group`) now gives `sparse_super2` priority over the powers-of-3/5/7 rule. Pin `a_sparse_super2_volume_lays_its_backups_where_the_superblock_names_them` (`MPOS_EXT4_SP2_IMG`): asserts the predicate yields exactly `{0,1,7}`, then writes ~8.4 MiB so the allocation spills out of group 1 into group 2 (which the sparse rule would have called a backup), reads it back and flushes; `e2fsck -fn` on the written copy is rc 0 (`12/16384 files`, `13097/65536 blocks`). Probe `probe-ext4-sparse-super2.sh` prints the features, named groups, raw magic scan and a clean fsck. Verified: crate suite 114/0, driver host suite 931/0. Kernel sweep not run (host-tested driver code; request was to verify outside the kernel). §3.120. Named: a volume whose `s_backup_bgs` names a group past the last, or an image mixing both sparse rules, is not exercised.


**item 447** (2026-12-02). **A small inline directory edits its own record instead of converting to a block.** Item 442 converted an inline directory on *every* mutation (`inline_dir_to_extents`), which cost a data block for a directory that still fit its inode. e2fsprogs keeps one inline too: the probe's `d` holds `a` and `b` in 60 bytes (`Flags 0x10000000`, `Blockcount 0`, `Size 60`), the body being the four-byte parent word then the dirents (no `.`/`..` on disk). `dir_add`, `dir_remove`, `rewrite_entry` and `set_dir_parent` gained inline branches that carve slack out of an existing entry (or an emptied one), append while the body stays within `i_block`'s 60 bytes, and convert only when the name does not fit; `dir_lookup` gained the inline branch it lacked (the block `lookup` had one, but `unlink` asked `Core::dir_lookup`, so an inline unlink answered `NoEntry`). Pin `an_inline_directory_keeps_its_entries_in_place` (`MPOS_EXT4_INLINE_DIR_IMG`, a private copy): a create that fits leaves `d` inline (`flags 0x10000000`, `i_blocks 0`, `size <= 60`) and lists `a`/`b`/`newf`; an unlink zeroes `a`'s slot and leaves it inline, `b`/`newf` present; after `flush_all` the written copy is `e2fsck -fn` rc 0 with the zeroed entry. Probe `probe-ext4-inline.sh` section F makes the copy. Verified: crate suite 114/0, driver host suite 930/0, `cargo xtask clippy` within ratchet, both fmt clean; kernel sweep not run (host-tested driver code; request was to verify outside the kernel). §3.119. Named: a name too large for the 60-byte body still converts (no `system.data` tail for a directory); the converted directory then takes the ordinary htree/block path.


**item 446** (2026-12-02). **A `meta_bg` volume's descriptor table is read through its meta block groups.** `meta_bg` (incompat bit 4) was on `INCOMPAT_REFUSED`, so such a volume was refused outright. Its table is not one run after the superblock: with 64-byte descriptors on a 1 KiB block (16 per block) a meta group is 16 groups, each placed at the first block of that meta group's first group. Measured on a 300000-block, 37-group image (`mke2fs -O ^resize_inode,meta_bg`; `dumpe2fs` names each group's governing descriptor): groups 0..15 sit at block **2**, 16..31 at **131073**, 32..36 at **262145** - so the contiguous formula reads group 27's descriptor at block 3, a bitmap. `Super::group_desc_loc(group) -> (block, offset)` is that arithmetic in one place and the driver's descriptor reader, its checksum verifier, its descriptor write-back, and `examples/ls.rs` all call it; `Super` gained `has_meta_bg`/`first_meta_bg` (byte 260), removed the bit from `INCOMPAT_REFUSED` (added to `INCOMPAT_SUPPORTED`), and makes such a volume `must_read_only` (writing would need the format's scattered **backup** copies - `dumpe2fs` lists them at 122881/139265/253953/262145/270337 - and `init_block_group`'s backup marking assumes the old contiguous table). Pins: crate `superblock::tests::a_meta_bg_table_puts_a_descriptor_in_its_meta_groups_first_block` (0/31 in block 2, 32/33 in `first_data_block + 32*blocks_per_group`, a plain volume still contiguous); driver `a_meta_bg_table_is_read_through_its_meta_groups` (`MPOS_EXT4_METABG_IMG`; `f04399` is inode 4411, group 27, found through block 131073, asserted **not** the contiguous block 3; the mount is read-only). Probe `probe-ext4-metabg.sh`: `e2fsck -fn` clean, `examples/ls.rs` lists `/` as 4404 lines matching `debugfs -R "ls -l /"`. Verified: crate suite **114/0**, driver host suite **929/0** (no regression from `group()` now taking the descriptor location from `group_desc_loc`). Kernel sweep not run (host-tested driver code; request was to verify outside the kernel). Named: writing a `meta_bg` volume (scattered backups); a volume with `s_first_meta_bg > 0` mixing old and moved tables (handled by `group_desc_loc`, but `mke2fs` writes 0 so no image exercises it). §3.118.


**item 445** (2026-12-02). **The format crate is shown usable without a kernel: an `ls` over an image.** The README promised a "tool that inspects an image without mounting it" as a caller but nothing demonstrated it. `crates/ext4/examples/ls.rs` lists a directory of an image with no block device: `Super::parse` → group descriptor (`inode_table`, high word when `desc_size > 0x28`) → `InodeData::parse`, data blocks from the extent tree (`ext_root`/`ext_entries`/`ext_depth`/`ext_index`/`ext_leaf`, skipping unwritten runs) or the twelve direct pointers and one indirect block, then `dirent::dir_walk` on every data block (inline directories via `inline_dir_body`). It needs no htree walk: an index's node bytes hide in fake dirents (inode 0) that `dir_walk` skips, so walking every data block enumerates the leaves. Verified against `debugfs -R "ls -l"`: `/` (`.`, `..`, `lost+found`, `d`, `one.txt`) and `/d` (`.`, `..`, `alpha.txt`, `beta.txt`, `link` as `l`) match entry-for-entry by inode; a 300-file directory rebuilt by `e2fsck -fD` into a two-level htree (`Flags: 0x81000`, `Size: 16384`, sixteen data blocks) is listed as **302 entries** by both; both images `e2fsck -fn` clean. Probe `probe-ext4-ls.sh` prints e2fsprogs' listing beside the example's. README gained an Examples section. Named: `..` is taken from the on-disk entry, not climbed (absolute walks from inode 2); a sparse leaf would print at its physical position (a directory is never sparse today); the block-map arm is only constructible, since every `mke2fs` directory is extent-mapped. §3.117.


**item 444** (2026-12-02). **The journal's own feature bits are named by e2fsprogs, and a 64-bit-tag transaction replays.** §3.58 had read the journal's `64BIT` as `0x8` and the checksum features as `0x2`/`0x4`, so the crate's `INCOMPAT_*` constants were two bits off and a journal declaring `0x10` (`journal_checksum_v3`) was **accepted and then misparsed**. Measured against `dumpe2fs -h` (bit -> name): `0x01` revoke, `0x02` **journal_64bit**, `0x04` async_commit, `0x08` checksum_v2, `0x10` checksum_v3, `0x20` fast_commit. The corrected constants plus `UNMEASURED_INCOMPAT = async|checksum_v2|checksum_v3|fast_commit` let `Super::parse` refuse every checksum family while accepting `64BIT`; `Super::wide_tags()` reads it, and `descriptor_tags(block, uuid, wide)` parses the **12-byte wide tag** (`t_blocknr` be32, `t_checksum` be16, `t_flags` be16, `t_blocknr_high` be32) that `plan` selects from the journal superblock's own feature word (revoke record width still the filesystem's, per §3.58). The wide tag was measured by crafting one on a `has_journal` image and letting `e2fsck -fy` replay it (`正在恢复日志`, logged block replaced). Pins: `the_journal_feature_bits_carry_the_measured_names`, `a_64bit_journal_is_accepted_and_checksum_journals_are_refused`, `a_widened_tag_reads_a_block_above_the_thirty_two_bit_line` (narrow read drops the high word), `a_wide_tag_journal_transaction_is_planned`, and the driver `a_committed_64bit_journal_is_replayed_when_the_volume_mounts` (mounts writable, reads `wide-tags!!`). Counterfactual: reading the 12-byte descriptor narrow shifts every tag 4 bytes, so the commit is not found and a crashed 64BIT volume would stay read-only. Probe `probe-ext4-journal.sh` §V prints the bit-name table and replays the craft. Named/refused: journal checksums (`v2`/`v3`, async, fast commit) and any nonzero `s_checksum_type` - this `e2fsprogs` will not enable journal checksums to measure against. Verified: crate suite 113/0, driver host test 1/1; kernel sweep not run (host-tested driver code; request was to verify outside the kernel). §3.116.


**item 443** (2026-12-02). **An inline body's tail is written, so the record's own room is used.** Item 442 named its ceiling - a body past 60 bytes converted to blocks even though `system.data` leaves 68 more bytes in a 256-byte record, because nothing wrote that tail. Now `xattr::Attributes` carries `system_data: Option<Vec<u8>>` (captured by `from_record`, emitted by `store_into` as the SYSTEM-index `data` entry, refused by `store_into_block`), `xattr::inline_tail_capacity` measures the room (68 bytes / a 128-byte body on a fresh record; 40 with an 8-byte `user.note`), and `Core::{inline_capacity,set_inline_tail}` let `write_at`/`truncate` keep a body inline up to the measured capacity before converting. `store_xattrs` threads the tail through so a `setxattr` neither drops nor block-stores it. Pins: four new `xattr::write_tests` (68 fits, 69 refused, user value shrinks the room, a block refuses a system tail); the driver `an_inline_body_is_written_in_place_and_converted_when_it_grows` grows `v30` 30->100 and asserts it stays inline (`flags 0x10000000`, `i_blocks 0`, tail 40) then 200 and asserts conversion; `an_inline_body_stays_inline_on_a_checksummed_volume` (`MPOS_EXT4_INLINE_CSUM_IMG`) writes 100 inline on a `metadata_csum` volume and reads it back after a remount. Both written copies `e2fsck -fn` rc 0. Example `crates/ext4/examples/inline.rs` reads an inode's body out of an image without mounting and demonstrates the synthetic split. Counterfactual: with `set_inline_tail` reduced to clearing, the 100-byte write converts (`flags 0x80000`). Verified: host suite 927/0, crate suite 110/0, integration 2/2, `cargo xtask clippy` exit 0, both fmt clean; kernel sweep not run (host-tested driver code; request was to verify outside the kernel). §3.115. Named: a 128-byte inode has no xattr area so its body still converts past 60; an inline directory still converts on first mutation; no path shrinks a `user.*` set to make room for a growing body.


**item 442** (2026-12-02). **An inline body is written in place, and grows into blocks.** §3.59 read the `inline_data` layout and stopped at the write side, so such volumes mounted read-only. Now a body that fits `i_block`'s 60 bytes is patched there and the inode rewritten; a body past 60 (or a file whose tail sits in `system.data`) is read whole, its mapping reset to extents, written through the ordinary block loop, and its tail dropped by the xattr store rebuilding the in-inode area from `user.*` entries (a SYSTEM-index `system.data` is not among them). An inline directory converts first: the destination page is built by `dir_init` and each stored dirent re-inserted, with the mapping reset and the flag cleared before `bmap_ensure` (an inline inode's first 60 bytes are data, and the block path would read them as a pointer table - the first cut answered `Corrupt` for exactly that). The volume no longer forces read-only; a superblock checksum that cannot be trusted or a log that could not replay still does. Pin `an_inline_body_is_written_in_place_and_converted_when_it_grows` (`MPOS_EXT4_INLINE_RW_IMG`): in-place overwrite, 70->200 growth, a truncate past the record and one that drops a tail (40 bytes), a create inside the inline `d` (conversion), a root create, flush, remount; the written copy is `e2fsck -fn` rc 0 (`22/4096 files`, `1305/16384 blocks`). Counterfactual: with the inline branch disabled the first overwrite answers `Corrupt`. Probe `probe-ext4-inline.sh` section D prints the writable copy. Named: growth uses a block rather than the 120-byte inline room (no `system.data` writer), a directory whose dirents would not fit one block is refused, and the `metadata_csum` image is not pinned. Gate `build/gate-inline-write.log`: exit 0, 143 lines - stage 1 1582 tests, 0 failed on the host; x86_64 PASS 363 programs over 2 lanes (kunit 53/0); aarch64 PASS 361 programs over 2 lanes (kunit 52/0).


**item 441** (2026-12-02). **A wrapped transaction on a bigalloc volume is replayed.** §3.107's named "journal wraparound on a large-cluster volume" is closed as a coverage pin: the ring is per log **block**, the cluster unit enters only the home-block allocation, so no driver change was needed, but the combination was unmeasured. On a 32 MiB, 1 KiB-block, 16 KiB-cluster image (`mke2fs -b 1024 -C 16384 -O bigalloc,^metadata_csum`) the journal is inode 8's 4096 blocks at fs blocks 624..4719; a crafted transaction with its descriptor on the last log block (4095), data on log 1 and commit on log 2 replays under `e2fsck -fy`, `f` reads the new body, and the image is `e2fsck -fn` clean. Pin `a_wrapped_transaction_on_a_bigalloc_volume_is_replayed` (`MPOS_EXT4_WRAP_BA_IMG`): the log replays before the mount is handed out, `s_start` checkpoints 0, then a 20 000-byte driver write charges `i_blocks` **64** sectors (two clusters) and `e2fsck -fn` on the written copy is rc 0. Counterfactual (linear walk): the file still reads `OLD-CONTENT-WRAP`. Probe section U crafts the image. Named: a `metadata_csum` journal on a bigalloc volume (the checksummed-journal feature is still refused), and a wrap where the log's free range is under one cluster of home blocks. Gate `build/gate-jba.log`: exit 0, 145 lines - stage 1 1581 tests, 0 failed on the host; x86_64 PASS 363 programs over 2 lanes (kunit 53/0); aarch64 PASS 361 programs over 2 lanes (kunit 52/0).


**item 440** (2026-12-02). **A virgin flex leader is not a state a valid volume can have.** §3.111's remaining named gap is closed as impossible, not implemented: a flex leader's own inode table sits inside its range, so `_BLOCK_UNINIT` there contradicts blocks in use and `e2fsck` refuses the constructed image (`组 8 块已被使用，但组被标记为 BLOCK_UNINIT`); `mke2fs` always initializes leaders. The driver's `init_block_group` had the same blind spot as the backup group - it marked every member's metadata in the leader's range but counted only the leader's own 514 in `own`, so a constructed virgin leader's free count would fall 4080 -> 482. The flex loop now counts the other members' blocks in `own`, so the delta is zero. Pin `a_virgin_flex_leader_is_laid_down_without_stealing_its_members_copies` (`MPOS_EXT4_FLEX_UNINIT_IMG`) is an **arithmetic pin on a refused state** (probe prints the e2fsck refusal beside it), asserting flag clears, count stays 4080, 4112 bits marked; counterfactual 482. Gate `build/gate-fl.log` exit 0 at two lanes: stage 1 **1580 tests, 0 failed**; x86_64 `pass=363 fail=0` (kunit 53/0); aarch64 `pass=361 fail=0` (kunit 52/0).


**item 439** (2026-12-02). **A virgin backup group is laid down without stealing its count.** §3.104's named list left this open: a backup group's superblock copy sits in its range, but `flex_bg` packs every group's bitmaps and inode table into group 0, so `own` counted zero blocks for group 1 while the backup branch marked 257 (sb 1 + descriptor copy 1 + reserved GDT 255). The delta `used - own` therefore stole those 257 blocks a second time (descriptor free 7935 -> 7678) and e2fsck reported the count disagreeing with the map. Fix: the backup branch's blocks join `own`. `Core::mount`'s bitmap-versus-descriptor count and checksum checks now skip a group still marked `_BLOCK_UNINIT`, whose map is zeros by definition while the descriptor already netted the metadata out. Pin `a_virgin_backup_group_is_laid_down_without_stealing_its_free_count` (`MPOS_EXT4_BACKUP_UNINIT_IMG`): fills group 0's 5865 blocks, spills one block into the virgin backup group, asserts flags clear, bitmap exactly the 257 metadata bits + the block taken, count 7935 -> **7934**, remount. Counterfactual: not counting the copy reads **7677**. `e2fsck -fn` rc 0 on the written copy; probe builds the image. Named: virgin flex leader, 64-bit counters / reserved GDT 0 unexercised, and the mount skip trusts `_BLOCK_UNINIT` as e2fsprogs does. Gate `build/gate-bbk.log` exit 0 at two lanes: stage 1 **1579 tests, 0 failed**; x86_64 `pass=363 fail=0` (kunit 53/0); aarch64 `pass=361 fail=0` (kunit 52/0).


**item 438** (2026-12-02). **The 256 MiB cluster works; the group shape is the tool's choice, not the format's.** §3.108 widened the cluster-ratio guard to ext4's 256 MiB ceiling but named a 256 MiB cluster as unexercised ("e2fsprogs cannot populate a volume at that ratio here"). That was too small an image: on 8 GiB, `mke2fs -b 1024 -C 268435456` forms the volume cleanly. Two guards had written the tool's usual answer into the format: (a) the parser demanded exactly eight units per KiB, but at that ceiling `mke2fs` steps the group down in whole eights (measured 8184 clusters per group with 2 145 386 496 blocks per group), so the check now accepts any whole number of units, 8..8*block_size, and still refuses a non-multiple or an over-large group; (b) `refresh_group_csums` folded the whole bitmap block while the map is `ceil(units/8)` live bytes (1023 at 8184 units), which e2fsck flagged (`组 0 块位图与校验和不符`), now folded at the live length. Pin `a_bigalloc_image_at_any_cluster_ratio_writes_and_reads` on the 8 GiB image: 30 000 bytes is one cluster, `i_blocks` 524 288 sectors, `bfree` falls 262 144 blocks (7 077 888 -> 6 815 744), `e2fsck -fn` rc 0; probe builds it beside the other ratios. Counterfactual: the old group guard refused the mount. Named: the step-down is measured only at the ceiling; no flex/inode-table exercise there. Gate `build/gate-c256.log` exit 0 at two lanes: stage 1 **1578 tests, 0 failed**; x86_64 `pass=363 fail=0` (kunit 53/0); aarch64 `pass=361 fail=0` (kunit 52/0).


**item 437** (2026-12-01). **A full one-level index root grows a second level.** §3.104 split a full node into its parent and left the root's own growth named: a one-level root with `count == limit` answered `NoSpace`. Now the root's entries become two interior nodes (limit 126, the minimum-hash rule of §3.104) and the root is rewritten as a two-entry root one level higher, with `indirect_levels` and both nodes' `dx_tail` restamped. Two defects found on the real `create` path: the split mutated the root page and never wrote it (measured: 60 581 loop passes and 121 163 allocations for one name - the "allocator zeroed the descriptors" this started from was simply the volume fully allocated), and the root's entry-area clear also zeroed its limit/count words (probe then rejected a persisted root). Pin `a_full_one_level_root_grows_a_second_level` (`MPOS_EXT4_ROOTFULL_IMG`): a 369-long-name root-directory fixture (`htree_dump` levels 0, count 123, limit 123) plus 380 creates - written image `e2fsck -fn` rc 0, `htree_dump` levels 1 count 4 limit 123; probe section builds it. Counterfactual: growth refused -> `create 0: NoSpace`. Named: the further growth (root with 123 node slots, ~270 000 names) is not reachable here; a third level is not in the format. Gate `build/gate-rootfull.log` exit 0 at two lanes: stage 1 **1577 tests, 0 failed**; x86_64 `pass=363 fail=0` (kunit 53/0); aarch64 `pass=361 fail=0` (kunit 52/0).


**item 436** (2026-12-01). **The bigalloc cluster ratio is the format's bound, not a measurement's shadow.** §3.107's named list left "cluster ratios outside the measured set" open, and the parser had written the gap into code: `s_log_cluster_size > log_block_size + 8` (a cluster over 256 *blocks*) answered `ext4 carries a cluster size its block size cannot form`. Measured with e2fsprogs: 512 KiB, 1 MiB and 8 MiB clusters all form; 256 MiB gets past validation and fails only allocating `/lost+found`; 1 GiB is `无效的簇大小`. The word is a power of two and ext4's ceiling is 256 MiB, so the bound is now `log_cluster_size > 18`, keeping the "a cluster smaller than a block is not a cluster" refusal. No allocator change was needed - the mask (§3.107) and `block_units` (§3.89) are already in the cluster unit. Pins: `a_bigalloc_image_at_any_cluster_ratio_writes_and_reads` (`MPOS_EXT4_BIGALLOC_RATIO_IMG`) on images at ratios 2, 32, 128, 512, 1024 and 8192 - `i_blocks = ceil(30/ratio)*ratio*2` sectors, `bfree` falls `ceil(30/ratio)*ratio` blocks, `e2fsck -fn` rc 0 on every written copy; probe section builds the six images. Counterfactual: the old guard refuses the 512-ratio image at mount. Named: a 256 MiB cluster is not exercised (e2fsprogs cannot populate one here). Gate `build/gate-ratios.log`: stage 1 1576 host tests, 0 failed; x86_64 PASS 363/0 (kunit 53/0); aarch64 PASS 361/0 (kunit 52/0); exit 0.


**item 435** (2026-12-01). **The second machine's debug registers: `u_hwdebug_state` over `PTRACE_GETREGSET`, an arm watchpoint, and the emulator that cannot raise it.** §8.0.18 closed x86_64's `POKEUSER` debug area and left aarch64 a named gap - its port had a no-op `DebugAccess`, no regset arm, and `t-hwbreakpoint` unbuilt there. Linux arm64's shape is a `struct user_hwdebug_state` (`dbg_info` slot count, sixteen `{addr, ctrl}` pairs) over `PTRACE_GETREGSET`/`SETREGSET` with `NT_ARM_HW_BREAK` (0x402) / `NT_ARM_HW_WATCH` (0x403). This item: `hal::DebugRegs` carries the arm slots beside x86_64's words; the aarch64 loader programs `DBGBVR/DBGBCR` and `DBGWVR/DBGWCR` and sets `MDSCR_EL1.MDE` (bit **15** - bit 0 is `SS`, and arming that instead armed single-step and left the watchpoints dead, measured); `PTRACE_GETREGSET/SETREGSET` gained the regset (slot count, the four slots, `EINVAL` for an unaligned watched address, short iovec `EINVAL`); `FaultKind::HwBreakpoint` maps to `SIGTRAP`/`TRAP_HWBKPT` (4) with `si_addr` the watched address; `el0_sync` gained `EC 0x30/0x31` (breakpoint) and `0x34/0x35` (watchpoint) arms, parking a tracer or signalling otherwise; and `sync_debug_regs()` loads the slots from `Contexts::resume` and the top of `el0_sync`, the same shape x86_64's trap return has. **Measured:** QEMU's TCG does **not** raise an aarch64 debug-register watchpoint (slot loaded, store ran through), so `t-hwbreakpoint`'s aarch64 half asserts the ABI round-trip (GET after SET; `EINVAL` before this item) and prints the machine's limitation, while the row is pinned by the host test `a_hardware_watchpoint_names_the_watched_address` - the `#AC`-under-TCG shape. `t-hwbreakpoint` leaves the second machine's `gaps`. Gate `build/gate-a64hw.log`: stage 1 1575 host tests, 0 failed; x86_64 PASS 363/0 (kunit 53/0); aarch64 PASS 361/0 (kunit 52/0); 141-line log, exit 0.


**item 434** (2026-12-01). **The second machine's ESR classes reach their own signals: `BRK` is `SIGTRAP`, an undefined instruction `SIGILL`, and a data abort still reaches the handler at the trap.** Item 284 opened the wall (`ESR`→`FaultKind`) and item 283 gave the first machine's traps a register-preserving entry, but the second machine's EL0 sync door still answered the *generic* refusal for two classes that have their own Linux rows: `EC 0x00` (an undefined instruction, `udf`) and `EC 0x0e` (an illegal execution state) were not named at all, so they fell to the classifier's `FaultKind::Other` and a program with a bad encoding died of `SIGSEGV`/`SI_KERNEL` where Linux arm64 answers `SIGILL`/`ILL_ILLOPC`; and the `BRK` arm existed but the payload table in `src/sched/signal.rs` was **x86_64's** (`SI_KERNEL`, no address), so an arm `brk #0` reported a code and an address that belong to `int3`. `el0_sync` now has an `EC_UNKNOWN_INSN`/`EC_ILLEGAL_STATE` arm sending `FaultKind::InvalidOpcode` at `frame.pc`, and `fault_record` takes the machine's row: `Breakpoint` is `(TRAP_BRKPT, pc)` on aarch64 and `(SI_KERNEL, 0)` on x86_64, `InvalidOpcode` is `(ILL_ILLOPC, pc)` against `(ILL_ILLOPN, pc)`. The arm rows are Linux arm64's own calls (`force_sig_fault(SIGTRAP, TRAP_BRKPT, regs->pc)` in `arch/arm64/kernel/traps.c`, `ILL_ILLOPC` in `do_undefinstr`); no arm64 Linux image exists in this environment to re-measure them, which the notes record rather than paper over. Pins: `t-trap-signal` (aarch64: `brk`→`SIGTRAP`, `udf`→`SIGILL`, a null store still `SIGSEGV`), `t-trap-at-trap` (aarch64: eight children per class, handler runs once at the `brk`/`udf` itself, `si_code` 1, `si_addr` == saved `pc`, the handler's 4-byte step resumes the next instruction), `t-fault-at-trap` (aarch64: eight children, an `EC_DATA_ABORT_EL0` delivered at the trap, `si_addr` the page, `mprotect` makes the store retry with x20's word intact); all three removed from `tests.toml`'s `[aarch64] gaps`. Gate `build/gate-a64traps.log`: stage 1 1574/0; x86_64 PASS 363/0 (kunit 53/0); aarch64 PASS 360/0 (kunit 52/0).

**item 433** (2026-11-29). **The exec image is demand-paged.** `map_image` still read and placed every page of every `PT_LOAD` segment inside `execve` after item 272 bounded the reading; a 296 MB image therefore still failed at `ENOMEM`, just from `map_image` rather than a `Vec`. Linux's `load_elf_binary` shape lands instead: one file-backed VMA per segment (`ELF_PAGESTART(p_vaddr)` to `ELF_PAGEALIGN(p_vaddr + p_filesz)`) over the executable's own inode, one anonymous VMA for the `.bss` tail, each page faulting in on first touch through the same private page source a `MAP_PRIVATE` file `mmap` uses; `interpreter_source` hands the loader a source over the interpreter's inode, so ld-musl is no longer read whole at every dynamic `execve` (twice, for a script); `padzero`'s one partial page and a static image's relocation targets are the only pages placed eagerly, because the kernel writes into them before the program's first instruction, and the old `phys_for_virt` miss that silently skipped a relocation is now a real placement. `Source::page_object` is the seam (`vfs` answers it with `filepages::FilePages`, moved out of `sched` so the loader asks the source and `mm` never names an inode); four layouts refuse the description and keep the eager fill - no file behind the source (in-memory spawns, a script resolved into a buffer), an unaligned bias, `p_offset` incongruent with `p_vaddr` modulo the page size, and two segments sharing a page - pinned by the boot case `sched.lazy_layout_rules`. Pins: `t-exec-lazy` (both machines: the executable's `r-x` mapping reports `Anonymous: 0` in `smaps`, fresh `.bss` grows `minflt` by the span it faults in, the first `.bss` byte is zero, `MADV_DONTNEED` over the program's own code page answers `0` and calling through it re-reads the file); `t-maps-identity`'s image lines come from real file-backed mappings and keep the same offset/dev/inode triple; `t-rsssplit`/`t-vmstatus` bounds allow the reader's own paging (measured on Linux 7.3.6: `RssFile` moves megabytes in one window) while still reddening a count that treats an untouched mapping as resident. A failed page read no longer refuses the `execve` with `ENOEXEC`: the program starts and the touch takes `SIGSEGV` (its Linux `SIGBUS`/`BUS_OBJERR` kind is a named gap), as is `MAP_SHARED` of a plain file (still eager - no writeback) and `ETXTBSY`. Both machines run it as of 2026-12-01. The second machine first wedged a lane because its parked MMIO claim wait could sleep for the machine's life: measured 2026-11-30 with a heartbeat build, a lazy image there sends every test's first instruction into a file-backed fault on the ext4 sweep medium and the faulting task sat in one `u64::MAX` park (`park` 4, `parks` frozen across 178 beats and 853 s) while the machine idled and the clock moved - a block-path defect demand paging merely made routine, not an argument against the optimisation. The fix (`fix(block)`: the claim wait is bounded by the clock and re-registers before every sleep, and the used-ring look no longer spins inside one critical section) makes progress on a fault, so the capability word was deleted and `t-exec-lazy` runs on both arms. Record: `docs/notes/05-memory-management.md`, `docs/notes/07-device-drivers.md` §7 R.9, `docs/uapi/05-work-list.md` item 433. Gate `build/gate-exec-lazy7.log` (two lanes, `MPOS_TEST_LANES=2`): `GATE_EXIT=0`;
stage 1 1573 host tests, 0 failed (108.94 s); x86_64 `pass=363 fail=0` (`mpos-kunit 53 passed, 0 failed`); aarch64 `pass=357 fail=0` (`mpos-kunit 52 passed, 0 failed`); clippy every arm within the ratchet, depgraph unmoved, both workspaces rustfmt's own shape, fuzz 23 targets (11 corpus, 12 smoke).

**item 432** (2026-11-30). **A `bigalloc` volume's virgin group is laid down in clusters.** §3.103 implemented `_BLOCK_UNINIT` in the bitmap's unit - blocks - and named the case its unit was wrong for; `alloc_block` skipped such a group rather than write bits meaning something else. A real volume has them: `mke2fs -b 1024 -C 16384 -O bigalloc,^flex_bg,^has_journal` on 1 GiB leaves groups 2/6 `flags 0x7`, descriptor free **8063 = 8192 - 129** (bitmap block + inode bitmap in the first cluster, 2048 itable blocks across 128 more; backups 1/3/5/7 are `0x5` with 8047, group 0 `0x4` with 8044), so the unit is exactly the one the allocator already counts. `init_block_group` now builds the mask in clusters (`ratio = blocks_per_cluster`, bit = `(block - first)/ratio - g*clusters_per_group`, padding past `ceil(count/ratio)`), with no count delta because the descriptor was already net of those clusters; `alloc_block` no longer skips a bigalloc group. Fixture (probe section T, `MPOS_EXT4_BIGALLOC_UNINIT_IMG`): filled to leave 7 clusters in group 1 and group 2 virgin, `e2fsck -fn` rc 0. Pin `a_bigalloc_volume_lays_a_virgin_groups_bitmap_down_in_clusters`: group 1's 7 clusters consumed, next write must come from group 2's range, clear the flag, descriptor 8062; bitmap 130 bits set, `e2fsck -fn` rc 0 (`14/65536 files, 275312/1048576 blocks`). Counterfactual (old `continue` reinstated): first allocation from group 3 (`395536`). `docs/notes/` §3.107. Named: a virgin flex leader (leaders are initialised by `mke2fs`); a virgin backup group (never produced); cluster ratios outside 8/16/256; a journal on a 1 KiB/16 KiB bigalloc volume. Gate `build/gate-xattr73.log` exit 0 at two lanes: stage 1 **1572 tests, 0 failed (124.02 s)**, x86_64 `pass=362 fail=0` (kunit 52/0), aarch64 `pass=356 fail=0` (kunit 51/0), clippy every arm recorded (0/0, 11/11, 342/342, 270/270, 3/3, 1/1), depgraph ratchet tests ok, both workspaces are rustfmt's own shape, fuzz 23 targets (11 corpus, 12 smoke).

**item 431** (2026-11-30). **A directory index's tail is checked before it names a leaf.** `dx_probe` read every index page with `read_bytes` and compared only its limit words, so a page whose `dx_tail` disagreed with its entries was walked as a tree - the fold itself had been named unmeasured by items 426 and 430 (a brute force had answered `0x9b47b97a` against a stored `0xc7b18c2a`). The brute force was wrong: the fold is `crc32c` seeded with `s_checksum_seed` (byte 624), then the directory's inode and generation, then exactly the header and the **used** entries (`entries_at + count*8`, a spare slot is not folded), then `dt_reserved`, then a zero word. Measured on probe §3.101's one-level image (root `0xfe9daa2f`, node limit 126) and §3.105's two-level image (root `0x71e5590d` plus all three interior nodes): `probe-ext4-htree.sh` §3.106 prints `index tails: 4 checked, 0 disagree`, and the driver's own `stamp_dx_tail` pages verify too. New `Core::dx_tail_ok(page, entries_at, dir_ino, dir_gen)` is a no-op without `metadata_csum`, checks tail and entries fit, and compares the stored word; it runs in `dx_root`/`dx_probe` (root and every node) and in `dx_collect_leaves` (a listing), with `dir_ino` threaded through the five walk doors (`dx_probe`, `dx_root`, `dx_leaf_for_name`, `dx_leaf_blocks`, `dx_collect_leaves`). Pin `a_directory_index_whose_tail_disagrees_is_refused` (`MPOS_EXT4_HTREE_CSUM_BAD_IMG`, a clean copy of §3.101's image): the clean index resolves `f0042`, one flipped bit of the root's stored tail makes the same lookup `Err(VfsError::Unclean)` - not `NoEntry`, not a walk. Counterfactual (`dx_tail_ok` forced true): `a checksummed index with a wrong tail is not walked`. `docs/notes/` §3.106. Named: a `^metadata_csum` one-level image has no tail to check; the leaf fold remains its own rule; a damaged index is refused rather than repaired; the one-to-two growth, crypto family, cluster sizes beyond 8/16/256, large-cluster journal wrap and syscall-level rename stay named. Gate `build/gate-xattr72.log` exit 0 at two lanes: stage 1 **1571 tests, 0 failed (122.05 s)**, x86_64 `pass=362 fail=0` (kunit 52/0), aarch64 `pass=356 fail=0` (kunit 51/0), clippy every arm recorded (0/0, 11/11, 342/342, 270/270, 3/3, 1/1), depgraph ratchet tests ok, both workspaces are rustfmt's own shape, fuzz 23 targets (11 corpus, 12 smoke).

**item 430** (2026-11-30). **A two-level index on a `metadata_csum` volume.** Item 429 measured the second index level only on a `^metadata_csum` image and item 426 the one-level index only where `metadata_csum` is on; the combination was named and is the one that actually ships (Alpine formats with `metadata_csum`). It is unreachable from names alone: the checksummed limits are 123/126, so 9 000 names produce `count 2` (already §3.101's image) and 127 node children need ~270 000 names. The image was wrapped by hand (`docs/notes/probes/probe-ext4-htree.sh` §3.105): the last contiguous extent extended by one block (`len 37 -> 38`; an entry instead draws `extent 的尾部超出了允许的值` and a truncation under `e2fsck -fy`), a fresh interior node at logical 180 holding the old root's two entries, the root left at `count 1`, `largedir` set (without it e2fsck answers `根结点无效`), and every touched checksum restamped - superblock (`crc32c(!0, sb[..1020])`), descriptor, block bitmap, extent block and inode - seeded from `le32(sb + 624)` (`docs/notes/` §3.105). The driver needed no change: §3.104's frame walk and §3.101's tail-aware limits and `stamp_dx_tail` already carry it, which is the claim the item had to make measurable. Pins: `a_two_level_index_on_a_metadata_csum_volume_is_walked` (`MPOS_EXT4_HTREE_CSUM2_IMG`: levels 2, root count 1, spine limit 126, both halves resolve, 9002 entries); `a_split_toward_a_two_level_metadata_csum_index_stamps_its_tails` (`_RW_IMG`, 8 000 creates `zz00000..zz0007999`: spine grows, root stays `count 1`, ascending minima, `read_dir` 17 002, remount; written image `e2fsck -fn` rc 0 (`17013/32768 files, 19181/131072 blocks`), `htree_dump` still two levels); and `a_metadata_csum_index_is_walked_to_its_leaves` restores the §3.101 walk pin **item 426's commit lost** - `76cd1d6` dropped the test while §3.101 kept describing it (the commit was silently rewriting tests; `git log -S` found it). Counterfactual (`csum_tail` forced to 0): `left: 124 right: 123` - a driver that does not read the tail refuses every real checksummed index. Also corrected the stale seed-offset comment at `crates/ext4/src/superblock.rs:252` (the field is at byte 624, not 264). Gate `build/gate-xattr71.log` (the committed tree) exit 0 at two lanes: stage 1 **1570 tests, 0 failed (129.59 s)**, x86_64 `pass=362 fail=0` (kunit 52/0), aarch64 `pass=356 fail=0` (kunit 51/0), clippy within ratchet, depgraph unmoved, both workspaces are rustfmt's own shape, fuzz 23 targets (11 corpus, 12 smoke). Named: the one-to-two-level growth (still ~270 000 names); the `dx_tail` fold itself (unmeasured until item 431, §3.106); `largedir` on a one-level image (no claim either way).


**item 429** (2026-11-30). **A full index node one level below the root splits into its parent.** `dir_add_indexed` could split a full leaf into its parent, but on a two-level (`largedir`) tree the parent is a node whose own parent is the frame that names nodes - and the code carried one `Option<DxFrame>` where the walk needs every frame. The tell was a probe fallback reading a leaf as a node (`limit 12390` from dirent bytes). Two format facts were measured first (`docs/notes/` §3.104): an index entry's hash is the **minimum** of the subtree it names (node 177's entry for node 176 is `0xbbcc38d0` = `dx_hash` of `f03980`, the first name of leaf 128), so a split must not rewrite the entry that named the old half, and the new sibling is keyed by the first hash that moved. `DxPath` now carries `frames: Vec<DxFrame>`; `dir_add_indexed` lifts a full parent's split into the frame above it and answers `NoSpace` only when the root itself is full; `dx_split_node` inserts the new node's minimum; `dx_split_leaf` keys the new leaf by the first moved hash (plus one when equal hashes straddle). Pin `a_full_node_below_the_root_splits_into_its_parent` (`MPOS_EXT4_HTREE2_RW_IMG`, fresh copy of probe section S's image): 8 000 creates grow node 177 `2 -> 5` entries with ascending hashes equal to each child's first-name hash, children records 127/64/64/65/94, root still `count 1` two levels deep, `read_dir` 17 002, remount reads, directory `182272 -> 366592` bytes and `e2fsck -fn` rc 0 (`19147/131072 blocks`). Counterfactual (lift replaced by `NoSpace`): `a create zz00786: NoSpace`. Named: the lift into the root and the one-to-two-level growth (both fire only when the spine fills - 127 node children, ~270 000 names - so no pin; a full root answers `NoSpace`); a third level (not in the format); the `dx_tail` fold (item 426, still unmeasured); a two-level index on a `metadata_csum` volume. Gate `build/gate-xattr69b.log` exit 0 at two lanes: stage 1 1567/0 (105.92 s), x86_64 362/0 (kunit 52/0), aarch64 356/0 (kunit 51/0), clippy within ratchet, depgraph unmoved, both fmt workspaces clean, fuzz 23 targets (11 corpus, 12 smoke). The first run (`build/gate-xattr69.log`) red only on `t-thread-join timeout=120s` in the x86_64 arm (the multi-lane stall of §3.63/§3.74); `build/gate-xattr69-x86.log` alone is 362/0.


**item 428** (2026-11-30). **A block bitmap the tool left uninitialized is laid down before its first block is handed out.** `mke2fs` with lazy initialization leaves most groups' block bitmaps virgin (`bg_flags & BG_BLOCK_UNINIT`, bit 1) and records every block free; the bitmap on disk reads as zero bytes, so `alloc_block`'s scan took the first clear bit - the group's own bitmap block - and zeroed the very structure that says which blocks are used. Measured layouts (`docs/notes/` §3.103): a local-metadata group needs 514 bits (bitmap + inode bitmap + 512 inode-table blocks) and its descriptor already excludes them (`free 7678` of 8192); a backup group (0, 1, powers of 3/5/7 with `sparse_super`, every group without it) needs 772 (superblock + `ceil(groups*desc_size/bs)` + `s_reserved_gdt_blocks` 256 + 514) and its descriptor counts those 258 as free; the last group adds a padding bit (`free 7677`); a `flex_bg` member needs none (the leader hosts its metadata, `free 8192`). Fix: `Super` reads `s_reserved_gdt_blocks`, `s_log_groups_per_flex` and the `sparse_super`/`flex_bg` bits; `Core::init_block_group(g)` marks the group's own metadata, the flex members whose metadata falls in its range and a backup's superblock/descriptor reserve, sets padding past the volume's last block, writes the bitmap, clears the flag and re-checksums the descriptor, moving the counts only by what the descriptor had not excluded; `alloc_block` calls it before scanning, and skips `bigalloc` groups (bitmap unit is a cluster). Pin `a_write_that_crosses_into_an_uninitialized_group_lays_its_bitmap_down` (`MPOS_EXT4_BLOCK_UNINIT_IMG`, probe section R): writes one block past the initialized groups, asserts the flag is clear, the file's last block is `first + group*blocks_per_group + 514`, the count moved by one not 515, the bitmap's 64 bytes are `0xff` with the crossing bit next and a remount reads the fill; written image `e2fsck -fn` rc 0 (`24614/131072 blocks`). Counterfactual (call negated): `left: 2 right: 0` at "no longer virgin", and e2fsck's block-bitmap difference warning on the copy. Named: a *virgin flex leader* (real images initialize every leader, so only the member walk is measured); descriptors written by other tools whose count this rule does not reproduce. The `bigalloc` unit this rule could not lay down landed as item 432 (§3.107).
Gate `build/gate-xattr68b.log`: exit 0 (two lanes), stage 1 **1565 tests, 0 failed** (106.33 s), x86_64 **pass=362 fail=0** (kunit 52/0), aarch64 **pass=356 fail=0** (kunit 51/0) (the first run was red on the documented `sched.alternating` lane reading; re-run green).


**item 427** (2026-11-30). **The first inode from a virgin group lays the group down.** `mke2fs` leaves most groups' inode tables/bitmaps uninitialized (`bg_flags & BG_INODE_UNINIT`) and records the whole group free; the first allocation from such a group is what turns its descriptor into an ordinary one. This driver took the bit and left the flag set, so a directory entry named an inode the descriptor still called virgin - found by item 426's 6000-name split test, where `e2fsck -fn` answered `rc 4`: `位于 /d (12) 的项 "zz-meta-1462" 引用了组 5 中的 inode 10476，但该组被设置了 _INODE_UNINIT 标志。` plus `含有已删除或未使用的 inode ... 清除？否`. `Group` gained the `bg_flags` word and `init_inode_group` zeroes the inode bitmap's `inodes_per_group.div_ceil(8)` bytes with its padding set to `0xff`, zeroes the inode table when `BG_INODE_ZEROED` is absent, clears `BG_INODE_UNINIT`, sets `BG_INODE_ZEROED` and re-stamps the descriptor's checksums; `alloc_inode` calls it before scanning a virgin group. Pin `a_write_that_crosses_into_an_uninitialized_inode_group_lays_it_down` (`MPOS_EXT4_UNINIT_IMG`, probe `probe-ext4-htree.sh`'s metadata_csum section, eager copy): fills the groups before the first virgin one, takes one more inode, asserts the flag is clear, the count is `inodes_per_group - 1`, the first bitmap bit is set and every padding bit past `inodes_per_group` is 1, then remounts. Counterfactual (call negated): `left: 1 right: 0` at "no longer virgin", and `e2fsck -fn` rc 4 on that copy. `docs/notes/` §3.102. Gate `build/gate-xattr67.log`: exit 0 (two lanes), stage 1 **1564 tests, 0 failed** (119.67 s), x86_64 **pass=362 fail=0** (kunit 52/0), aarch64 **pass=356 fail=0** (kunit 51/0). Named: block-uninit groups (`BG_BLOCK_UNINIT`, bit 1) are not laid down, so a block allocation from one remains a gap.


**item 426** (2026-11-30). **An indexed directory on a `metadata_csum` volume.** The index's limit words are about the block's tail, and `metadata_csum` spends eight of those bytes on the index's own checksum: a real checksummed index prints root **123** and node **126**, while the driver carried item 417's `^metadata_csum` 124/127 - so `dx_probe` refused every real index, every lookup fell back to the linear walk, and the linear walk applies the *leaf* fold to every block (an index block's `dx_tail` is a different fold, unmeasured: brute force gave `0x9b47b97a` against the stored `0xc7b18c2a`), which answers `Unclean`. Fixed by `csum_tail`/tail-aware limits (`csum_tail(has_metadata_csum)` = 8/0, `dx_root_limit(..., tail)`, `dx_node_limit(..., tail)`, `dx_split_node` writes it) and by reading indexed directories **through** the index: `dir_lookup` hashes the name and reads the one leaf the index names; `dir_entries_positioned` lists the root's `.`/`..` then the leaves in index order, cookies `logical * block_size + at`. Pin `a_name_added_to_a_metadata_csum_index_lands_in_its_leaf` (`MPOS_EXT4_HTREE_CSUM_IMG`/`_RW_IMG`): creates and re-reads 15003 entries after leaf splits, flush + remount, `e2fsck -fn` rc 0 on the written copy and `htree_dump` still one level with the root count grown. Counterfactuals: `csum_tail` = 0 -> `create: Unclean`; indexed lookup disabled -> `create: Unclean`. `docs/notes/` §3.101. Gate `build/gate-xattr67.log`: exit 0 (two lanes), stage 1 **1564 tests, 0 failed** (119.67 s), x86_64 **pass=362 fail=0** (kunit 52/0), aarch64 **pass=356 fail=0** (kunit 51/0). Named: the dx-tail fold is unmeasured, so index blocks are never checksum-verified; block-uninit groups, two-level splits and one-to-two growth stay named - the split landed as item 429, the growth stays named there.


**item 425** (2026-11-30). **A directory index two levels deep is walked.** `HTREE_MAX_LEVELS = 2` and the limit words landed as item 417, but no image had ever been two levels deep (e2fsck builds one-level indexes itself; two levels need ~124 x 127 x ~50 entries). Probe `probe-ext4-htree.sh` section **S** wraps the 9 000-name one-level image: the root's node entry moves into a new interior node, the root names that node, one logical block is added to the extent tree, `largedir` (0x4000) is set, and the bitmap bit is `(block - s_first_data_block) % blocks_per_group` (the off-by-one that first drew `块位图的差异： +17934 -17935`). e2fsck accepts it: `-fn` rc 0, `htree_dump` `Indirect levels: 2`, root count 1 naming logical 177, node children 175/176, `Size: 182272`, `Blockcount: 360`. Pins (`MPOS_EXT4_HTREE2_IMG`/`_RW_IMG`): `a_directory_index_two_levels_deep_is_walked` (both hashes pass through `DxPath.node`, the frame limit reads 127, names resolve) and `a_name_added_to_a_two_level_index_is_written_into_its_leaf` (create lands in the named leaf; after `flush_all` `e2fsck -fn` rc 0, `htree_dump` still two levels, `debugfs ls` lists the name). `docs/notes/` §3.100. Gate `build/gate-xattr66.log`: exit 0 (two lanes) - stage 1 **1563 tests, 0 failed** (117.28 s), x86_64 **pass=362 fail=0** (kunit 52/0), aarch64 **pass=356 fail=0** (kunit 51/0), clippy every arm within the ratchet (0/0, 11/11, 342/342, 270/270, 3/3, 1/1), depgraph unmoved, both workspaces are rustfmt's own shape, fuzz 23 targets (11 corpus, 12 smoke).. Named: a split at two levels and the one-to-two growth are not implemented (a full root node answers `NoSpace`); the third level is not in the format - the split landed as item 429, the growth stays named there too.


**item 424** (2026-11-30). **A write may move a file's size past 4 GiB.** A regular file's size is `i_size` plus `i_size_high`@108; both were parsed all along and `truncate` growing already wrote the high word, but the write path refused an offset past `u32::MAX` **bytes** with `FileTooBig` - a ceiling inherited from a one-word size and not the format's (the extent tree's logical index is 32 bits of *blocks*: 4 TiB at 1 KiB blocks). Measured against the old guard: `left: Err(FileTooBig) right: Ok(4096)`; the guard now refuses `end > (u32::MAX + 1) * block_size` (plus overflow) and leaves a block map's lower ceiling to `bmap_ensure`. Instrument probe `probe-ext4-xattr.sh` section Q: 64 MiB of 1 KiB blocks, one-block file, `set_inode_field f size 5368709120`, e2fsck rc 0 (`Size: 5368709120`, `Blockcount: 2`). Pin `a_file_larger_than_four_gibibytes_is_read_and_written_sparsely` (`MPOS_EXT4_BIG_IMG`): reads the 5 GiB size, a hole at 3 GiB as zeros, writes 4096 bytes at 5 GiB + 1024 (size moves and reads back), the skipped gap is zeros, `truncate(6 GiB)` moves the high word without a block, remount keeps size and bytes, `e2fsck -fn` rc 0 on the driver-written image (`Size: 6442450944`, `Blockcount: 10`). `docs/notes/` §3.99. Gate `build/gate-xattr65.log`: exit 0 (two lanes) - stage 1 **1561 tests, 0 failed** (121.01 s), x86_64 **pass=362 fail=0** (kunit 52/0), aarch64 **pass=356 fail=0** (kunit 51/0), clippy every arm within the ratchet (0/0, 11/11, 342/342, 270/270, 3/3, 1/1), depgraph unmoved, both workspaces are rustfmt's own shape, fuzz 23 targets (11 corpus, 12 smoke).. Named: the extent ceiling at 4 TiB is not reachable with a fixture this size; a block map's lower ceiling stays `bmap_ensure`'s answer; deep htree level 2 closed as item 425, §3.100.


**item 423** (2026-11-30). **A rename between two filesystems refuses with `EXDEV`.** §3.97's entry move rests on `same_filesystem`, whose "no" cannot tell *two different filesystems* from *an implementation that has not answered* - both kept the syscall layer's copy path, so a rename between two known mounts copied where Linux answers `EXDEV` (measured with the guard disabled: `FAIL: a rename between two filesystems answers EXDEV (Ok(()))`). New door `Inode::different_filesystem(other) -> Option<bool>`: `Some(true/false)` only when both sides are known instances of the volume, `None` (unknown) keeps the copy. `RamDir` answers by `Arc::ptr_eq(Usage)` (two tmpfs mounts differ), `Ext4Ino` by `Arc::ptr_eq(Core)`, each names the other kind; the syscall asks both directions before the kind arms. Pins: `t-rename` mounts a tmpfs and claims EXDEV + source intact + new name absent + an in-mount rename still moves; counterfactual is the first claim (`Ok(())` with the guard disabled). Host: `two_mounts_are_two_filesystems` and `a_ramfs_directory_is_a_different_filesystem`. `docs/notes/` §3.98. Gate `build/gate-xattr64.log`: `build/gate-xattr64.log`: exit 0 (two lanes, `MPOS_TEST_LANES=2`) - stage 1 `1560 tests, 0 failed` (123.71 s), x86_64 `pass=362 fail=0` (kunit `52 passed, 0 failed`), aarch64 `pass=356 fail=0` (kunit `51 passed, 0 failed`), clippy every arm recorded (0/0, 11/11, 342/342, 270/270, 3/3, 1/1), the depgraph ratchet test ok, both workspaces rustfmt's own shape, fuzz 23 targets (11 corpus, 12 smoke).. Named: a filesystem that has not implemented the door still copies; `EXCHANGE` crosses the same guard.


**item 422** (2026-11-30). **A same-filesystem rename moves the entry, not the body.** `rename(2)` of a regular file or symlink was the syscall layer's copy path - create, copy the bytes, unlink - while a directory's rename has been one transaction since §3.82. The copy gives the new name a **new inode**: every other hard link keeps pointing at the body left behind, the mode and owner are re-applied by hand, extended attributes are lost, and a crash between copy and unlink leaves two bodies. Measured on the guest with `same_filesystem` forced to answer no: `t-rename` prints `FAIL: and keeps its inode number (before 1506, after 1507)` and `FAIL: and both names still reach one body (nlink 1)`; with the entry move both are `ok:`. Door `Inode::rename_child` (default `Unsupported`, so a filesystem that cannot keeps the copy) + `Inode::same_filesystem`; `Ext4Ino` moves the dirent in `begin_operation`/`end_operation`, removes a replaced non-directory's name and decrements its link count in the same transaction; `RamDir` moves its map entry; the syscall also returns 0 for two names of one inode (Linux's `vfs_rename` short-circuit). Pins: host `a_same_filesystem_rename_moves_the_entry_not_the_body` (inode number, body and `user.k` survive; counterfactual `left: Err(Unsupported) right: Ok(())`) and `t-rename`'s four new claims. `docs/notes/` §3.97. Gate `build/gate-xattr63.log`: `build/gate-xattr63.log`: exit 0 (two lanes, `MPOS_TEST_LANES=2`) - stage 1 `1558 tests, 0 failed` (100.98 s), x86_64 `pass=362 fail=0` (kunit `52 passed, 0 failed`), aarch64 `pass=356 fail=0` (kunit `51 passed, 0 failed`), clippy every arm recorded (0/0, 11/11, 342/342, 270/270, 3/3, 1/1), the depgraph ratchet test ok, both workspaces rustfmt's own shape, fuzz 23 targets (11 corpus, 12 smoke).. Named: a filesystem that has not implemented `different_filesystem` still copies. (The cross-filesystem `EXDEV` itself landed as item 423, §3.98.)


**item 421** (2026-11-30). **A `huge_file` inode counts its `i_blocks` in filesystem blocks.** On an inode with `i_flags & 0x40000`, `i_blocks` is counted in filesystem blocks instead of 512-byte sectors - the same quantity in a different unit, and the mistake that makes `stat` report a 4 KiB file eight times its size. `block_units(flags)` has carried the unit since the xattr accounting work, but no image had ever made such an inode reach the write path. Measured with probe `probe-ext4-xattr.sh` section P (32 MiB, 4 KiB blocks, block-mapped): a one-block file prints `Blockcount: 8`, and with the flag e2fsck answers `Inode 12 的 i_blocks 为 8，应为 1`; `blocks 1` is clean. Pin `a_huge_file_inode_counts_its_blocks_in_filesystem_blocks` (`MPOS_EXT4_HUGE_IMG`) reads the 39-byte file, writes one more 4 KiB block, flushes, and reads inode 12 back: `i_blocks` 2, not 9 or 16; `e2fsck -fn` rc 0 on the driver-written image. Counterfactual: ignoring the flag in `block_units` makes the pin `left: 9 right: 2`. `docs/notes/` §3.96. Gate `build/gate-xattr62.log`: exit 0 (two lanes, `MPOS_TEST_LANES=2`) - stage 1 `1557 tests, 0 failed` (115.96 s), x86_64 `pass=362 fail=0` (kunit `52 passed, 0 failed`), aarch64 `pass=356 fail=0` (kunit `51 passed, 0 failed`), clippy every arm recorded (0/0, 11/11, 342/342, 270/270, 3/3, 1/1), the depgraph ratchet test ok, both workspaces rustfmt's own shape, fuzz 23 targets (11 corpus, 12 smoke). Named: a block map's lower file ceiling. (The multi-gigabyte/multi-GiB write ceiling closed as item 424, §3.99; cross-filesystem `EXDEV` as item 423, §3.98.)


**item 420** (2026-11-30). **A block map reaches the triple-indirect level.** `i_block[14]` is the fourth and last level of a block map; its first block is logical 65 804 (~64.3 MiB at 1 KiB). Both halves stopped at the double-indirect level and answered `FileTooBig`, a real limit rather than a shape. Measured with probe `probe-ext4-xattr.sh` section O (100 MiB, 1 KiB blocks, `-O ^extent,...`): a 70 000 000-byte file lands with `(TIND):71813, (DIND):71814, (IND):71815, (65804-66059):71816-72071`, `TOTAL: 68630`, `e2fsck -fn` rc 0. `block_map_lookup`/`block_map_ensure` now descend and allocate through `block[14]`; pin `a_block_map_reaches_the_triple_indirect_level` (`MPOS_EXT4_BMAP3_IMG`) reads all 70 000 000 bytes (asserting the triple range first), writes inside it, appends through its allocator, rereads 70 004 096; `e2fsck -fn` rc 0 on the driver-written image. Counterfactual: restoring the double-only bound fails the read at logical 65 804. `docs/notes/` §3.95. Gate `build/gate-xattr61.log`: exit 0 (with the lane count forced to two, `MPOS_TEST_LANES=2`) - stage 1 `1556 tests, 0 failed` (98.16 s), x86_64 `pass=362 fail=0` (kunit `52 passed, 0 failed`), aarch64 `pass=356 fail=0` (kunit `51 passed, 0 failed`), clippy every arm recorded (0/0, 11/11, 342/342, 270/270, 3/3, 1/1), the depgraph ratchet test ok, both workspaces rustfmt's own shape, fuzz 23 targets (11 corpus, 12 smoke). The first run (`build/gate-xattr60.log`) failed only on the kernel's own `sched.alternating` (`two tasks at the same priority did not take turns: [0, 1, 0, 1, 0, 0, 0, 1, 1, 1]`, 51/1) - the documented single-core host-contention reading (`docs/notes/12-abi-truthfulness.md` §12.4a); both the x86_64 arm alone at two lanes and this gate are green. Named: `huge_file` size semantics on a block map, syscall-level rename.


**item 419** (2026-11-30). **A block-mapped volume reads and writes through indirect blocks.** Without the `extents` feature every inode - directories included - is a block map: twelve direct pointers in `i_block`, then single-, double- and triple-indirect. The driver's `bmap_lookup`/`bmap_ensure` have chosen by the inode's extent bit since §3.89's shape, but no fixture had ever made that half run. Measured with probe `probe-ext4-xattr.sh` section N (64 MiB, 1 KiB blocks, `mke2fs -O ^extent,...`): inode `Flags: 0x0`, a 1 200 000-byte file lands as `(0-11):direct, (IND), (12-267), (DIND), (IND), (268-523), …`, `e2fsck -fn` rc 0. Pin `a_block_mapped_volume_reads_and_writes_through_indirect_blocks` (`MPOS_EXT4_BMAP_IMG`) reads all 1 200 000 bytes byte-exact, writes at offset 300 000 (double-indirect region), appends past the end (allocator's double-indirect path), rereads 1 204 096 matching; `e2fsck -fn` rc 0 on the driver-written image. Counterfactual: forcing the double-indirect branch of `block_map_lookup` to `None` fails the read at the first block past the single-indirect range. Also settles a stale claim: a `bigalloc` volume cannot be block-mapped (`mke2fs -O bigalloc,^extent` -> `无法在缺乏 extent 特性的情况下支持 bigalloc 特性`), so §3.93's named "block-map path on a bigalloc volume" had no volume shape behind it. `docs/notes/` §3.94. Gate `build/gate-xattr59.log`: exit 0 - stage 1 `1555 tests, 0 failed` (86.36 s), x86_64 `pass=362 fail=0` (kunit `52 passed, 0 failed`), aarch64 `pass=356 fail=0` (kunit `51 passed, 0 failed`), clippy every arm recorded (0/0, 11/11, 342/342, 270/270, 3/3, 1/1), the depgraph ratchet test ok, both workspaces rustfmt's own shape, fuzz 23 targets (11 corpus, 12 smoke). Named: a multi-gigabyte file (size high word) fixture, syscall-level rename.


**item 418** (2026-11-30). **A bigalloc volume's cluster unit at 2 KiB blocks and at 1 MiB clusters.** Items 414/416 measured the unit's derivation at the 1 KiB/16 KiB and 4 KiB/64 KiB corners; the ratio is `1 << (s_log_cluster_size - s_log_block_size)`, so the other two corners a caller meets are 2 KiB blocks with 16 KiB clusters (ratio 8) and 4 KiB blocks with 1 MiB clusters (ratio 256). Measured with probe `probe-ext4-xattr.sh` section M (`mke2fs -b 2048 -C 16384` and `-b 4096 -C 1048576`, both `-O bigalloc,^has_journal`): free blocks 64440/31488, `debugfs write` leaves `Blockcount: 32` (one 16 KiB unit) and `Blockcount: 2048` (one 1 MiB unit), `e2fsck -fn` rc 0 both. No code change: `blocks_per_cluster()` reads both words, `alloc_block` takes one bit and zeroes `ratio` blocks, `mapping::next_leaf_block` reuses `previous + 1`. Pins: `a_two_kilobyte_bigalloc_volume_writes_in_clusters` (`MPOS_EXT4_B2K_BIGALLOC_IMG`: 40000 bytes -> `i_blocks` 96 s (three clusters), start %8 == 0, bfree -24, unlink restores all three) and `a_large_cluster_bigalloc_volume_writes_in_clusters` (`MPOS_EXT4_B4K_1M_IMG`: 100000 bytes -> 2048 s (one cluster), start %256 == 0, bfree -256); both `e2fsck -fn` rc 0 after `flush_all`. Counterfactual: `if false && at + 1 < ratio` makes the 2 KiB pin `left: 704 right: 96`. `docs/notes/` §3.93. Gate `build/gate-xattr58.log` exit 0: stage 1 1554/0 (67.09 s), x86_64 pass=362 fail=0 (kunit 52/0), aarch64 pass=356 fail=0 (kunit 51/0), clippy within ratchet, depgraph unmoved, both fmt workspaces clean, fuzz 23 targets (11 corpus, 12 smoke). Named: cluster sizes outside 8/16/256, journal wraparound on a large-cluster volume, deep htree growth, journal 64-bit/checksummed, crypto family.


**item 417** (2026-11-30). **An indexed directory's limit is the word on disk, and an insert enters the tree.** `dx_root_limit`/`dx_node_limit` subtracted an "eight-byte tail" the format does not have: a real 1 KiB root records limit 124 and an intermediate block 127 (`debugfs htree_dump`), so every real index looked foreign, `dx_probe` answered `Err` and every insert took the linear fallback (readable, but the index went stale and the split path never ran). Measured with probe `probe-ext4-htree.sh` `=== R` (128 MiB, 1 KiB blocks, `-O dir_index,^has_journal,^metadata_csum,^orphan_file,^ea_inode`, nine thousand names via `debugfs`, then `e2fsck -fyD`): `Indirect levels: 1`, root count 2 limit 124, nodes limit 127, `e2fsck -fn` rc 0. Pins: `an_indexed_directory_is_probed_against_the_limit_the_format_records` (`MPOS_EXT4_HTREE_IMG`: `dx_probe` Ok, root limit 124, leaf mapped, a name resolves) and `a_name_added_to_an_indexed_directory_is_written_into_the_leaf_the_index_names` (`MPOS_EXT4_HTREE_RW_IMG`: before/after the create the hash probes to the same leaf and that leaf holds the new dirent; `e2fsck -fn` rc 0, `htree_dump` unchanged). Counterfactual: restoring the `- 8` makes the probe test panic `the index is walked, not treated as foreign` and the insert test `the index is walked: ()`. `HTREE_MAX_LEVELS` is 2 (a `largedir` bound) with the parse unit pin accepting 2 and refusing 3. `docs/notes/` §3.92. Gate `build/gate-xattr57.log` exit 0: stage 1 1552/0 (65.26 s), x86_64 pass=362 fail=0 (kunit 52/0), aarch64 pass=356 fail=0 (kunit 51/0), clippy within ratchet, depgraph unmoved, both fmt workspaces clean, fuzz 23 targets (11 corpus, 12 smoke). Named: no real depth-2 image (level two is unmeasured; a hand-crafted wrap was rejected by `e2fsck`), root growth from depth 1 to 2 is `VfsError::NoSpace` as Linux without `largedir`, `dx_split_node` limited to one intermediate level, block-map bigalloc path, 2 KiB bigalloc, other cluster sizes, journal 64-bit/checksummed, crypto family.


**item 416** (2026-11-30). **A 4 KiB `bigalloc` volume's writes are the same derivation, in clusters.** Item 414 gave the allocator the cluster unit and exercised it at 1 KiB (`-b 1024 -C 16384`); the 4 KiB-block bigalloc image was only read-measured (§3.77, from when the feature forced read-only). Measured on `mke2fs -q -F -t ext4 -b 4096 -C 65536 -O bigalloc,^has_journal`: block 4096, cluster 65536, blocks per group 524288, clusters per group 32768, `first_data_block` 0, free blocks 32528 (2033 clusters); `debugfs`'s `write f` leaves inode 12 `Blockcount: 128` (16 blocks x 8 sectors) and `EXTENTS: (0):224` (224 = 14 x 16, cluster-aligned); with the journal on, free blocks 28400 and journal inode 8; `e2fsck -fn` clean on both. The write path needed no code change - `blocks_per_cluster()`, the bitmap bit, `bump_free_units`, the intra-cluster reuse and the descriptor block position are all derived from the superblock's two size words - so the turn's product is the pins and the corrected records: `a_four_kilobyte_bigalloc_volume_writes_in_clusters` (formerly `..._mounts_read_only`) takes `MPOS_EXT4_B4K_BIGALLOC_IMG`, writes 70000 bytes (`i_blocks` 256, extent start divisible by 16, bfree -32), reads back, unlinks (+32), writes a 3000-byte external xattr (one cluster, -16), remounts and finds bfree 32512; `a_four_kilobyte_bigalloc_journaled_volume_writes_in_clusters` takes the new probe image `MPOS_EXT4_B4K_BIGALLOC_J_IMG` (journal on, bfree 28400) and pins that the same write commits transactions (log `s_start` 0, `s_sequence` 1 -> 4) while charging two clusters, and the attribute one more cluster, with the remount reading both. Counterfactuals: forcing `blocks_per_cluster()` to 1 makes the mount refuse (`ext2 blocks-per-group is not the standard eight per KiB`); keeping the ratio but disabling 4 KiB cluster reuse makes the write allocate a cluster per block (`left: 2560  right: 256`). `e2fsck -fn` rc 0 on both driver-written images. The stale record was fixed: `docs/ARCHITECTURE.md` §3.72 still claimed bigalloc mounts read-only (superseded by §3.89) and the matrix doc comment called the image read-only. Pins: the two env tests + probe `=== K`'s journaled image. `docs/notes/` §3.91. Gate `build/gate-xattr56.log` exit 0: stage 1 1550/0 (134.57 s), x86_64 pass=362 fail=0 (kunit 52/0), aarch64 pass=356 fail=0 (kunit 51/0), clippy within ratchet, depgraph unmoved, both fmt workspaces clean, fuzz 23 targets (11 corpus, 12 smoke). Named: the block-map path on bigalloc, 2 KiB bigalloc, cluster sizes other than 16 blocks, journal wraparound on a 4 KiB bigalloc volume, deep htree growth, the crypto family.


**item 415** (2026-11-29). **An unwritten run reads as zeros, and a write
initialises only the blocks it covers.** `fallocate`'s runs carry the unwritten
bit in `ee_len`; prose §3.90 in `docs/notes/03-filesystem.md` records the probe
image (`[1024,18977 unwritten, 1648]`, blocks filled `0xa5`, `e2fsck -fn` rc 0),
the fixture measurement (a one-byte write used to publish `0xa5` for every other
block of the run) and the fix (zero the block, then split the entry into the
still-unwritten head and tail with `ext_raw_len(len, true)`, merging into an
adjacent written run; full-leaf fallback writes written zeros). Pins:
`a_write_into_an_unwritten_extent_does_not_publish_its_old_bytes` and
`an_unwritten_run_on_an_image_is_initialised_by_the_write`
(`MPOS_EXT4_UNWRITTEN_IMG`), probe §Q. Named after it: the full-leaf fallback,
the 4 KiB `bigalloc` write path, deep htree growth, the crypto family.
**Gate** `build/gate-xattr55.log`: exit 0 - stage 1 1549/0 (54.88 s), x86_64
362/0 (kunit 52/0), aarch64 356/0 (kunit 51/0), clippy within the ratchet,
depgraph unmoved, fmt clean, fuzz 23; an earlier run of the same tree failed on
x86_64 alone with lane 5's `/init` dying in `ld-musl` (the documented
init-death family, `docs/notes/16-init-boot-race.md`) and the arm re-run green
362/0.


**item 414** (2026-11-29). **A `bigalloc` volume takes writes: the unit is
the cluster.** Item 397 read these volumes and refused writes because every
allocation path reserved blocks while the bitmap and the descriptor count
clusters. Measured with e2fsprogs (probe §P): on a 15-byte file `i_blocks` is 32
sectors - the whole 16 KiB unit - and the extent is `logical 0, len 1, start
624` (cluster-aligned); `debugfs write` cannot allocate a multi-block bigalloc
file, `fallocate f 1024 20000` can and gives `i_blocks 38016` with extents
`logical 0 len 1 start 624` and `logical 1024 len 18977 (unwritten) start 1648`.
The extents keep block units; only their start block is aligned, and `i_blocks`
charges clusters. `block_units` now costs the unit, `alloc_block` takes a
cluster bit and zeroes the unit, `free_block` takes a unit back once (every
block of it maps to the same bit), `bump_free_units` moves the descriptor by
clusters and the superblock by blocks, and `next_leaf_block` reuses `prev + 1`
inside an allocated cluster so a sequential write is one aligned run; the
cluster offset is measured from `s_first_data_block` (a 1 KiB volume reports 0
while the fixture keeps 1). The real-image referee found a second defect:
`bump_free`/`push_itable_high_water` derived the descriptor block from
`s_first_data_block + 1`, which on a bigalloc volume is the superblock's own
block; fixed to `s_sb_block + 1`. Pins: the fixture write (two clusters, blocks
17..20, `i_blocks 8`, one four-block extent, `bfree` 108, remount reads), the
real-image write (30000 bytes, `i_blocks 64`, report -32, `e2fsck -fn` rc 0),
and the counterfactual (cluster reuse off: `i_blocks 16` vs 8). Gate
`build/gate-xattr53.log` exit 0: stage 1 1547 tests/0 (144.76 s), x86_64 pass=362
(kunit 52/0), aarch64 pass=356 (kunit 51/0), clippy within ratchet, depgraph
unmoved, both fmt workspaces clean, fuzz 23 targets. Named: the block-map path
on bigalloc, unwritten extents/delayed allocation (never made), 4 KiB bigalloc
writes unexercised, and the standing journal-64bit/deep-htree/crypto gaps.

**item 413** (2026-11-29). **The journal is a ring, and a wrapped transaction
replays.** A crash on a real Linux volume can leave a committed transaction whose
descriptor sits on the last log block and whose data continues at block 1; this
driver's reader advanced linearly and stopped at `maxlen`, so it treated such a
log as empty and mounted the volume read-only. Measured with e2fsprogs on a 32
MiB image (journal inode 8, 4096 blocks at 16385, file data block 2360): with
`s_start = 4095`, descriptor on log block 4095, data on 1, commit on 2 and
`RECOVER` set, `e2fsck -fy` prints `正在恢复日志`, exits 0, and the file reads
`NEW-WRAP-CONTENT`. `journal::plan` now advances through a ring cursor
(`at + 1 >= maxlen -> first`) for every block kind, bounded by one turn of the
ring; the same four-block fixture log replays `wrapped-log` into `hello` and
checkpoints `s_start` 0 / `s_sequence` 3, and the driver-mounted probe image gives
`e2fsck -fn` rc 0. Pins: the crate plan vector, the fixture replay, the real-image
env pin, and the counterfactual (restoring the linear walk makes the fixture pin
fail at `a replayed journal means writes` - the wrapped transaction is missed and
the mount stays read-only). Gate `build/gate-xattr52.log` exit 0: stage 1
1547/0 (52.24 s), x86_64 `pass=362 fail=0` (kunit 52/0), aarch64 `pass=356 fail=0`
(kunit 51/0), clippy within ratchet, depgraph unmoved, both fmt workspaces clean,
fuzz 23 targets (11 corpus, 12 smoke). Named: the writer never wraps (each batch
starts at `first` and is checkpointed), a sequence that runs past `u32::MAX` is
not measured, and journal 64-bit tags/checksums, bigalloc writes, deep htree
growth and the crypto family remain.

**item 412** (2026-11-29). **An ext4 `symlink` is one journal transaction.**
The last name-making door outside the operation boundary wrote the link inode's
record (and, for a long target, one data block) and the directory entry that
names it as separate slots. Its torn states are the two §3.84 classes - a record
with no name (`独立的零长度 inode 13`, `独立的 inode 13。连接到 /lost+found？否`)
and a name whose record was not written (`含有已删除或未使用的 inode`). On the
20-block fixture log one `symlink` advances the sequence once and checkpoints;
with the operation removed the log stays at `before (1, 0)` (counterfactual).
Pins: the sequence advance with `readlink` after remount, and the
every-device-write crash sweep whose invariant is "the name is present iff inode
13 is an allocated record, and a present link reads its target". The crash sweep
passes either way and is recorded as a consistency pin. Gate
`build/gate-xattr51.log` exit 0: stage 1 1545/0 (52.47 s), x86_64 `pass=362 fail=0`
(kunit 52/0), aarch64 `pass=356 fail=0` (kunit 51/0), clippy within ratchet,
depgraph unmoved, both fmt workspaces clean, fuzz 23 targets (11 corpus, 12
smoke). Named: the syscall-level file rename is copy+link+unlink rather than one
filesystem operation; an operation the log cannot hold falls back to the ordinary
batch; journal wraparound/64-bit/checksummed journals, bigalloc writes, deep
htree growth and the crypto family remain.

**item 411** (2026-11-29). **An ext4 `O_TMPFILE` inode is one journal
transaction.** Items 407-410 made rename, link/unlink, create and rmdir one
transaction each; the unnamed-inode door still wrote the record, its bitmap bit
and the group/superblock counts as separate slots. Measured shape: a half-made
tmpfile is `独立的 inode 13` (a record the bitmaps do not know is taken) or the
`含有已删除或未使用的 inode` shape (a bitmap bit for a record nobody wrote) -
either way a checker cannot repair it to the caller's intent, so the allocation
must move together. On the 20-block fixture log one `create_tmpfile` advances the
sequence once and checkpoints; with the operation removed the call leaves the log
at `before (1, 0)` (counterfactual). Pins: the sequence advance and the record's
`links == 0` after remount, and the every-device-write crash sweep whose invariant
is "the record is allocated iff the inode bitmap's bit is set" (and an allocated
record keeps zero links). The crash sweep passes either way and is recorded as a
consistency pin. Gate `build/gate-xattr50.log` exit 0: stage 1 1543/0 (50.94 s), x86_64
`pass=362 fail=0` (kunit 52/0), aarch64 `pass=356 fail=0` (kunit 51/0), clippy
within ratchet, depgraph unmoved, both fmt workspaces clean, fuzz 23 targets
(11 corpus, 12 smoke). Named: the syscall-level file rename is copy+link+unlink
rather than one filesystem operation; the tmpfile inode is deliberately unnamed so
a crash leaves a recoverable `独立的 inode` (Linux leaves the same shape); an
operation the log cannot hold falls back to the ordinary batch; journal
wraparound/64-bit/checksummed journals, bigalloc writes, deep htree growth and the
crypto family remain.

**item 410** (2026-11-29). **An ext4 `rmdir` is one journal transaction.**
Item 409 made `create` one transaction; `rmdir` still took the parent's directory
block, the parent's link count, the child's record and the child's own directory
block and bitmaps apart one write-back batch at a time. Measured first with
`e2fsck -fn` as the checker on hand-built states: the name gone with the child
still allocated answers `未被连接的目录 inode 12（之前位于 /???）`,
`... (12) 中的 ".." 为 / (2)，应为 <NULL inode> (0)。`,
`Inode 12 的引用计数为 2，应为 1。`; the name alive naming a freed inode answers
`位于 / (2) 的项 "d" 含有已删除或未使用的 inode 12`,
`含有错误的文件类型（2，应为 0）。`, `Inode 2 的引用计数为 4，应为 3。` and the
bitmap/free-count differences. With the operation on, `rmdir` advances the
sequence once and checkpoints (`before (2,0)`, `after (3,0)`); without it the call
leaves the log at `before (2,0)`. The kind/emptiness validation stays before the
pair so a refusal leaves the directory untouched. Pins: the sequence advance with
the parent's count and the child's record checked across a remount, and the
every-device-write crash sweep whose invariant is "the name is present iff inode
13 is an allocated record" (and a surviving name still lists exactly `.` and
`..`). Counterfactual: with the operation removed the sequence assertion fails
`before (2, 0), after (2, 0)`; the crash sweep passes either way and is recorded as
a consistency pin. Gate `build/gate-xattr49.log` exit 0: stage 1 1541/0 (50.14 s),
x86_64 `pass=362 fail=0` (kunit 52/0), aarch64 `pass=356 fail=0` (kunit 51/0),
clippy within ratchet, depgraph unmoved, both fmt workspaces clean, fuzz 23
targets (11 corpus, 12 smoke). Named: `create_tmpfile` is not an operation yet;
the syscall-level file rename is copy+link+unlink rather than one filesystem
operation; an operation the log cannot hold falls back to the ordinary batch;
journal wraparound/64-bit/checksummed journals, bigalloc writes, deep htree
growth and the crypto family remain.

**item 409** (2026-11-29). **An ext4 `create` is one journal transaction.**
Item 407 wrapped a rename's four metadata edits and item 408 the two-place
link/unlink pair; a create still wrote the inode record, its bitmaps, the
parent's count and the name as separate slots for a later write-back pass.
Measured first with `e2fsck` as the checker on hand-built states: a directory
entry naming an inode whose record was never written answers exactly
`位于 / (2) 的项 "f" 含有已删除或未使用的 inode 12。清除？否` and
`含有错误的文件类型（1，应为 0）` (the shape the promise forbids), while an
allocated inode with a valid empty extent root and no name answers
`独立的零长度 inode 13`, `独立的 inode 13。连接到 /lost+found？否` and an
`Inode 位图的差异`. With the operation on, a create on the 20-block fixture log
advances the sequence **once** and checkpoints; without it the call leaves the
log at `before (1, 0)`, `after (1, 0)`. The whole mutation (new inode, parent
count, entry) is now one transaction; an error inside frees the fresh inode before
the transaction closes, so a failure leaves neither a name nor an allocation.
The operation is inert on a volume with no journal (measured in §3.37: a create
there still reaches the device 0 times until flush), so the existing deferral
contract and its two pins stay true. Pins: the sequence advance with remount
read-back, and the every-device-write crash sweep whose invariant is "the name is
present iff inode 13 is an allocated record" - the two checker shapes exactly.
Counterfactual: with the operation removed the sequence assertion fails
`before (1, 0), after (1, 0)`; the crash sweep passes either way and is recorded
as a consistency pin, not the discriminator. Gate `build/gate-xattr48.log` exit 0:
stage 1 1539/0 (52.59 s), x86_64 `pass=362 fail=0` (kunit 52/0), aarch64 `pass=356 fail=0`
(kunit 51/0), clippy within ratchet, depgraph unmoved, both fmt workspaces clean,
fuzz 23 targets (11 corpus, 12 smoke). Named: `rmdir`/`create_tmpfile` are not
operations yet; the syscall-level rename of a file is copy+link+unlink rather than
one filesystem operation; an operation the log cannot hold falls back to the
ordinary batch; journal wraparound/64-bit/checksummed journals, bigalloc writes,
deep htree growth and the crypto family remain.

**item 408** (2026-11-29). **A hard link and an unlink are each one journal transaction.** Item 407 wrapped a rename's four edits in one `Core` operation; this item wraps the other two two-place edits. Measured: with the operation off, `link` and `unlink` return having written **zero** journal transactions - the log stays `(sequence 2, start 0)` - and the later write-back pass commits the slots its scan order finds, so a name and its count can reach the medium in different transactions; with the operation on the sequence advances by exactly one before the call returns and checkpoints to `start = 0`. Crash sweeps assert invariants that a checker reads - a link's name is present iff the count is two; removing one of two names leaves count one iff the name is gone (never the `引用计数为 2，应为 1` shape); the last name's removal leaves the name or a released record, never a name for an inode the allocator handed back. The eight-block fixture log's five payload blocks cannot hold a last-name unlink (seven: directory block, parent record, child record, inode bitmap, block bitmap, group descriptor, superblock), so the pins use `roomy_journaled_volume`, a twenty-block log; an operation the log cannot hold still completes through the ordinary write-back path and is named as such. Pins: `a_hard_link_is_one_journal_transaction`, `an_unlink_is_one_journal_transaction`, `a_last_name_unlink_is_one_journal_transaction` (sequence + remount state) and the three `CrashingDev` sweeps. Counterfactual: with the operation calls removed the sequence assertions fail `before (2, 0), after (2, 0)`; the crash sweeps pass either way, so they are consistency pins rather than the discriminator. Gate `build/gate-xattr47.log` exit 0: stage 1 1537/0 (55.88 s), x86_64 pass=362 (kunit 52/0), aarch64 pass=356 (kunit 51/0), clippy within ratchet, depgraph unmoved, both fmt workspaces clean, fuzz 23 targets (11 corpus, 12 smoke). Named: `create`/`rmdir`/`create_tmpfile` are not operations yet, the syscall-level file rename is copy+link+unlink, an oversize operation falls back to the ordinary batch, journal wraparound, 64-bit/checksummed journals, bigalloc writes, deep htree growth, crypto family.

**item 407** (2026-11-29). **A rename is one journal transaction.** §3.80 measured the torn state a cross-directory rename leaves when a crash lands between its two directory-block writes; this item closes it for the rename. `Ext4Ino::rename_dir_into` now brackets its four metadata edits with `begin_operation`/`end_operation`: `update_block` records the blocks touched and defers the watermark flush while the operation is open, and the end claims exactly those blocks from the cache (`Cache::claim_dirty_blocks`, new) and writes them as one committed journal transaction; an operation the log cannot hold is refused (claims given back, `barrier()`), never chunked. The pins found three defects, all measured: `journal::plan` answered "unreplayable" for a legal log because it walked past the committed transaction into a stale commit block of the previous cycle (a mismatched sequence is now the log's end, crate vector `[sb(seq3,start1), descriptor(3,4417), data, commit(3), commit(2)]` -> one transaction, `next_sequence 4`); `dirent::rewrite_dirent_inode` wrote the new number at `at + 8`, the name's first byte, so e2fsck read the moved child's `..` as `"^V^@"` naming its old parent (`目录 inode 23 中的第二个项 "^V^@" (inode=21) 应为 ".."`) - fixed to the entry's first word and pinned; and `bg_used_dirs_count` (descriptor u16 at offset 16, inside its own checksum) never moved on directory create/free (`组 #0 的目录计数错误 (2, counted=5)`), now moved by `bump_used_dirs` from `new_inode`/`free_inode`. After the fixes a driver-renamed 32 MiB image is `e2fsck -fn` **rc 0** and the moved child's `..` reads 22. Pins: the crate vectors; `a_rename_is_one_journal_transaction` (one sequence for the whole operation, remount shows exactly the new name); `a_crash_in_a_rename_leaves_one_name_never_two` (every `CrashingDev` write); the writer env test renames a directory on a real image and the probe's `e2fsck` is the referee. Counterfactual: with the operation disabled the crash sweep puts both names back at write 8 of 12. Gate `build/gate-xattr46.log` exit 0: stage 1 1532/0 (50.97 s), x86_64 pass=362 (kunit 52/0), aarch64 pass=356 (kunit 51/0), clippy within ratchet, depgraph unmoved, both fmt workspaces clean, fuzz 23 targets (11 corpus, 12 smoke). Named: only `rename_dir_into` was an operation at this item (link/unlink followed in item 408; create/rmdir/file rename are still several batches), an oversize operation is refused not split, journal wrap/64-bit/checksums, bigalloc writes, deep htree growth, crypto family.

**item 406** (2026-11-29). **A damaged orphan block is not cleaned, and the volume mounts read-only.** The orphan file's per-block checksum (`docs/notes/` §3.70) is how a mount tells the writer's entries from a torn block; the §3.70 crafted volume with only its orphan block's stored checksum flipped makes `e2fsck -fy` rc 1 (`孤立文件 (inode 12) 块 0 含有错误的校验和。已终止孤立文件恢复。`) and makes this driver's mount refuse the cleanup and fall to the sticky read-only answer, leaving the block for e2fsck. The counterfactual is the seed: `orphan::inodes(.., None, ..)` trusts the magic and releases the entry, so the volume mounts writable - the silent trust this refuses. Pins: `MPOS_EXT4_ORPHAN_BAD_IMG` env test (read-only, inode's dtime still 0, entry nonzero) and probe `== a damaged orphan block ... ==`; `docs/notes/` §3.81. Gate `build/gate-xattr45.log` exit 0: stage 1 1528/0 (51.66 s), x86_64 pass=362 (kunit 52/0), aarch64 pass=356 (kunit 51/0), clippy within ratchet, depgraph unmoved, both fmt workspaces clean, fuzz 23 targets. Named: operation boundaries (§3.80; the rename is one operation since §3.82), 64-bit/checksummed journals, bigalloc writes, deep htree growth, crypto family.


**item 405** (2026-11-29). **The crash between a rename's two directory writes, measured.** A rename's promise is one name after a crash, never zero and never two; the store's send-off is still a write-back batch (`docs/notes/03-filesystem.md` §3.37, §3.54), and a flush between the two directory-block edits splits them. Two hand-built volumes measure what each order leaves: both names for one inode at `i_links_count = 1` (`e2fsck -fn` rc 4, `Inode 12 的引用计数为 1，应为 2。修复？否`), and no name at all for an inode that keeps one link (`独立的 inode 12。连接到 /lost+found？否`). The volume still mounts in both states. Pins: `MPOS_EXT4_TORN_BOTH_IMG`/`MPOS_EXT4_TORN_LOST_IMG` env tests list the two names / answer `NoEntry`, and the probe script's `== §M` builds both images and prints the verdicts. This is a design record, not a fix: one transaction per syscall operation needs a deferred send-off, the operation's own claim set, and a pre-flight refusal for operations that exceed the log's free range. `docs/notes/` §3.80. Gate `build/gate-xattr44.log` exit 0: stage 1 1527/0 (51.21 s), x86_64 pass=362 (kunit 52/0), aarch64 pass=356 (kunit 51/0), clippy within ratchet, depgraph unmoved, both fmt workspaces clean, fuzz 23 targets. Named: operation-scoped transactions, `renameat2`'s flag paths, journal used-range limits, 64-bit/checksummed journals, deep htree growth, crypto family.


**item 404** (2026-11-29). **The legacy `uninit_bg` descriptor fold, measured - and the promise the
allocator broke.** A clean `mke2fs -O uninit_bg,^metadata_csum` image could not be mounted: the
16-bit group-descriptor fold in `csum::gdt_csum16` folded the checksum field in as zeros where
e2fsprogs skips it (measured against libext2fs' `ext2fs_crc16`: `0x993e` vs `0x0ad0`, probe `=== the
16-bit fold` section; `docs/notes/` §3.79), and on a 64-byte descriptor the fold also covers the tail
from byte 32 (`0x262b` -> `0xc576`). With that fixed the mount accepted the volume and the first
write exposed the second defect: `push_itable_high_water` only ran when `has_64bit`, but
`bg_itable_unused` is a promise every `uninit_bg` layout makes, so inode 13 came out of a group whose
descriptor still promised 2036 virgin tail slots and e2fsck named the used inode in the virgin region.
The gate is now `has_64bit || has_gdt_csum || has_metadata_csum`; a mounted run leaves
`itable_unused` 2036 -> 2028 with `e2fsck -fn` clean. Pins: two crate vectors, a fixture helper
(`stamp_gdt_csums`), two fixture tests and two env tests (`MPOS_EXT4_GDT_IMG`, `MPOS_EXT4_GDT_BAD_IMG`).
Counterfactuals: the zero-fold answers `0xad0` (`left 2768 right 39230`), and the old 64-bit-only gate
leaves the descriptor count unmoved (`taking an inode moved the count`). Gate `build/gate-xattr43.log` exit 0: stage 1 1525/0
(51.26 s), x86_64 pass=362 fail=0 (kunit 52/0), aarch64 pass=356 fail=0 (kunit 51/0),
clippy within ratchet, depgraph unmoved, both fmt workspaces clean, fuzz 23 targets. Named: `uninit_bg` bitmap checksums are not a field of that layout; inline/bigalloc/dirty-
journal combinations, operation boundaries, deep htree growth, crypto family remain named gaps.

**item 403** (2026-11-29). **A dirty journal on a 4 KiB-block volume is replayed at mount.** Item
401 crossed the block size with a clean journal; the last journal-at-4-K row was "a dirty replay is
not exercised". The probe's `=== L` section now crafts one (`docs/notes/` §3.78): a 128 MiB
`-b 4096 -I 256 -O ^metadata_csum` image with a sixteen-byte file, a descriptor/data/commit
transaction at log blocks 1/2/3 of a journal whose superblock sits at physical block 23, `s_start = 1`
and `RECOVER` set. e2fsprogs replays it (`正在恢复日志`, rc 0); the driver's mount replays it too -
the file reads `REPLAYED-AT-4K!`, the journal checkpoints to `s_start 0 / s_sequence 3`, the volume is
writable, and `e2fsck -fn` on the mounted image is clean. Two craft lessons: `debugfs write` leaves an
image one byte short (a 4 KiB volume then reads 32767 blocks), and a fifteen-byte payload written
into a sixteen-byte slice silently shortens the image. Pin
`MPOS_EXT4_JOURNAL4K_IMG` (env test). Gate `build/gate-xattr42.log` exit 0: stage 1 1519/0
(49.74 s), x86_64 pass=362 fail=0 (kunit 52/0), aarch64 pass=356 fail=0 (kunit 51/0), clippy
within ratchet, depgraph unmoved, both fmt workspaces clean, fuzz 23 targets. Named: 64-bit/checksummed
journals, bigalloc writes, operation boundaries/atomic rename, deep htree growth, crypto family.

**item 402** (2026-11-29). **The other block sizes, and the features whose numbers move with
them.** Item 401 pinned one 4 KiB volume and named the combinations it left: 2 KiB parsed but not
exercised, and 4 KiB never crossed with `inline_data` or `bigalloc`. Measured with e2fsprogs alone
(probe `=== K`, `docs/notes/` §3.77): a `-b 2048` image (block size 2048, inode 256, `e2fsck -fn`
clean); a `-b 4096 -O inline_data` image whose 20-byte `small` keeps flags `0x10000000` and
`Size: 20` (the body is still the record's 60 bytes plus a `system.data` tail, so no block size
appears in that path); a `-b 4096 -C 65536 -O bigalloc` image (cluster 65536, clusters per group
32768 - eight units per KiB again - `Free blocks: 32528`, clean). Pins: three env tests
(`MPOS_EXT4_B2K_IMG`, `MPOS_EXT4_B4K_INLINE_IMG`, `MPOS_EXT4_B4K_BIGALLOC_IMG`) asserting the
superblock words, the read-only mounts, `statfs` in blocks and the bodies; the 4 KiB images are
also driven through the writer (`MPOS_EXT4_XATTR_OUT`) with `e2fsck -fn` clean. The counterfactual
disables the inline-record branch and the 4 KiB inline test panics `the inline body`, while the
two derivation counterfactuals are item 401's and item 397's. Gate `build/gate-xattr41.log` exit 0:
stage 1 1518/0 (49.84 s), x86_64 pass=362 fail=0 (kunit 52/0), aarch64 pass=356 fail=0 (kunit 51/0),
clippy within ratchet, depgraph unmoved, both fmt workspaces clean, fuzz 23 targets (11 corpus,
12 smoke). Named: fixtures stay 1 KiB; 4 KiB with a *dirty* journal replay is unexercised; 8 KiB is
refused and 64 KiB is rejected by e2fsprogs here; bigalloc writes, operation boundaries / atomic
rename, 64-bit or checksummed journals, deep htree growth, and the crypto family remain named gaps.


**item 401** (2026-11-29). **A block size is the superblock's word.** The
driver already derived every position from `1024 << s_log_block_size`, but
every test image in the sweep was 1 KiB, so one hardcoded `1024` anywhere
would have gone unnoticed. Measured: a 64M `mke2fs -b 4096 -I 256 -O
^has_journal,ea_inode` image has 4 KiB blocks with the superblock still at
**byte 1024 inside block 0**; `e2fsck -fn` clean. Pins: a crate test that
parses 4 KiB and 2 KiB superblocks (`block_size`, `blocks_per_cluster`,
`sb_block`, `sb_off`) and refuses a log word past 2 (the 4 KiB group shape is
32768 blocks per group), an env test under `MPOS_EXT4_B4K_IMG` (mount,
`block_size() == 4096`, file `f` reads `hi\n`), and the probe's new `=== J`
section that makes the image, prints its sizes and `log_block_size`, and runs
`e2fsck -fn`; the writer env test also ran on that image (`e2fsck -fn` clean,
`debugfs logdump` transaction 14 on a journal-on 4 KiB volume). Counterfactual:
hardcoding `Super::block_size()` to 1024 fails `left: 1024 right: 4096`, and
hardcoding `Core::block_size()` fails `the block size follows the superblock
left: 1024 right: 4096`. Gate `build/gate-xattr40.log` exit 0: stage 1 1515/0
(54.10 s), x86_64 `pass=362 fail=0` (kunit 52/0), aarch64 `pass=356 fail=0`
(kunit 51/0), clippy within ratchet, depgraph unmoved, both fmt workspaces
clean, fuzz 23 targets. Named: the 4 KiB image is an env image (the sweep's
fixtures stay 1 KiB), 2 KiB is parsed but not exercised, 8 KiB is refused and
64 KiB is rejected by e2fsprogs on this host, and the 4 KiB volume was not
exercised through inline_data, bigalloc or a dirty journal replay.

**item 400** (2026-11-29). **One hidden attribute inode is shared between
attributes.** Item 375 wrote one inode per oversized value; e2fsprogs accepts
a hidden inode named by two entries at count 2 (§3.52d measured the count
words and the per-parent `i_blocks` charge), and Linux's own writer keeps a
value-hash -> inode cache in memory to do exactly that. This mount now keeps
the same bounded cache (64 entries, `Core::ea_inodes`), learned from every
verified `read_ea_inode` and every `create_ea_inode`; a value about to be
created first asks it, and a candidate is used only when no entry in the call
already names it, it still holds exactly those bytes (the inode's size and
`i_atime` CRC are re-checked), and its count can be written. The entry then
names that inode and `borrow_ea_inode` moves the count to two; the old entry's
reference is given back after the commit when the inode was both borrowed and
still named. Pins: a fixture test (two files, one 2000-byte value - one inode,
count 2, equal `i_blocks`, remove one -> count 1 and the other reads whole,
remove the last -> freed; counterfactual `left: 16 right: 15` with the index
lookup disabled), the writer env test extended with `xs1`/`xs2` on a real
`mke2fs -O ea_inode` image (`e2fsck -fn` clean, both `ea_list` lines print
`user.same (2500)`, the probe's `=== E` shows the pair). Gate
`build/gate-xattr39.log` exit 0: stage 1 1513/0 (54.9 s), x86_64 `pass=362
fail=0` (kunit 52/0), aarch64 `pass=356 fail=0` (kunit 51/0), clippy within
ratchet, depgraph unmoved, both fmt workspaces clean, fuzz 23 targets.
Named: the index is per-mount and bounded, so a remount shares only after a
read/list seeded it, and a duplicate inside one call is not shared with
itself (§3.75); the standing gaps (operation boundaries/atomic rename,
64-bit/checksummed journals, deep htree, the crypto family, bigalloc writes)
remain.

**item 399** (2026-11-29). **A full extent root splits, and the tree grows to
depth 2.** Item 398 pinned reading a second level; this is the write side. A
tree deepens only through `ext_grow_root`, when the root's entries are moved
into a fresh block and the root becomes an index over two children - and a
real allocator hands out adjacent blocks that merge into one extent, so a real
write sequence does not reach the split. The pin crafts the precondition: a
file whose root (depth 1) holds four index entries (the most a 60-byte
`i_block` can) over four full 84-entry leaves; writing logical block `4*84`
splits the full leaf, then the full root, and the inode's root comes out depth
2 with two entries while the written block reads back. Counterfactual:
`depth + 1 > 1 -> FileTooBig` in `ext_grow_root` refuses that write. Gate `build/gate-xattr38.log` exit 0: stage 1 1512/0 (38.79 s), x86_64 `pass=362 fail=0` (kunit 52/0), aarch64 `pass=356 fail=0` (kunit 51/0), clippy within ratchet, depgraph unmoved, both fmt workspaces clean, fuzz 23 targets (11 corpus, 12 smoke). The first run (`build/gate-xattr37.log`) was red only on `t-thread-join timeout=120s` in the aarch64 arm - the six-lane stall recorded in §3.63; the full re-run is green. Named: the same growth was not exercised on a real image
(needs a hand-fragmented allocator and ~340 extents), trees past
`EXTENT_MAX_DEPTH` are refused, and the standing gaps (operation
boundaries/atomic rename, 64-bit/checksummed journals, deep htree, the crypto
family) remain; EA sharing landed in item 400 (§3.75).

**item 398** (2026-11-29). **A depth-2 extent tree is read.** A file written in
enough pieces gives its inode an index block above the leaves; the reader has
always followed `eh_depth`, but no image had ever measured the second level.
Measured on a 32M `mke2fs -b 1024` image holding a 2 MiB file with its odd
blocks punched out (1024 `debugfs punch` calls): the root is depth 2, one index
entry naming block 2666, `e2fsck -fn` clean, and the driver reads all 2 MiB
byte-for-byte. Nothing had to change: `extent_lookup` loops on the index at any
depth up to `EXTENT_MAX_DEPTH`, `extent_tree_ok` walks every node for the
checksummed case, and `ext_ensure_node` splits at any level. Pins: a fixture
whose root is patched to depth 2 over one index and two leaves (reads
`hello world`), the real image under `MPOS_EXT4_D2_IMG`, and the probe section
building and decoding it; the counterfactual `depth > 1 -> None` turns the
fixture read into eleven zeros. Gate `build/gate-xattr36.log` exit 0: stage 1 1511/0 (54.07 s), x86_64 `pass=362 fail=0` (kunit 52/0), aarch64 `pass=356 fail=0` (kunit 51/0, ended on `=== END`), clippy within ratchet, depgraph unmoved, both fmt workspaces clean, fuzz 23 targets (11 corpus, 12 smoke). Named: growing a tree
to depth 2 is unexercised (the fixture allocator hands out adjacent blocks that
merge into one extent), trees past `EXTENT_MAX_DEPTH` are refused, and the
standing gaps (operation boundaries/atomic rename, 64-bit/checksummed
journals, deep htree, the crypto family, EA sharing) remain.

**item 397** (2026-11-29). **A `bigalloc` volume mounts read-only, and its units are clusters.** The feature was refused since the first table because it redefines what a block bitmap bit is. Measured on a 32M `mke2fs -q -F -t ext4 -b 1024 -C 16384 -O bigalloc,^has_journal` image: cluster size 16384 (byte 28 = 4), blocks per group 131072, clusters per group 8192, block bitmap 1024 bytes = 8192 cluster bits, descriptor `free_blocks` 2008 **clusters**, superblock `free_blocks` 32128 **blocks**, `s_first_data_block` 0, `e2fsck -fn` clean. Two positions had been derived from `s_first_data_block` and are now derived from the block size: the superblock sits at byte 1024 (block 1 on 1 KiB filesystems, block 0 above), and the group descriptor table one block later; the group-shape rule is eight *units* per KiB (clusters here), not eight blocks. The mount accepts the feature, verifies the bitmap checksum over `clusters_per_group / 8` bytes and the count in valid clusters, scales `statfs` by the ratio, and answers every write with the read-only refusal the inline-data gate uses - the allocator here reserves blocks. Pins: the 128-block fixture converted to two-block clusters (read-only, seeded file bytes, `bfree == 112`) and the real image under `MPOS_EXT4_BIGALLOC_IMG` (`bfree == 32128`); the probe script builds and prints both unit families beside `e2fsck -fn: rc=0`. Counterfactual: forcing the ratio to 1 makes both mounts fail `ext4 block bitmap disagrees with the descriptor's free-block count`. Gate `build/gate-xattr35.log` exit 0: stage 1 1509/0 (58.59 s), x86_64 `pass=362 fail=0` (kunit 52/0), aarch64 `pass=356 fail=0` (kunit 51/0), clippy within ratchet, depgraph unmoved, both fmt workspaces clean, fuzz 23 targets. Named: bigalloc write support (cluster allocation and `i_blocks` in clusters), 4 KiB-block bigalloc and other cluster sizes, and the standing gaps (operation boundaries/atomic rename, 64-bit/checksummed journals, deep htree, crypto family, EA sharing).


**item 396** (2026-11-29). **The classic orphan list is released at mount.**
Item 395 released the orphan *file*; the older shape of the same job is one
superblock word and a chain through the inodes. `s_last_orphan` sits at
superblock byte 232 (right after `s_journal_dev`; a craft at 188 lands in
`s_hash_seed` and makes e2fsck report a corrupted orphan list), each inode on
the list keeps its mode and zero link count and stores the next orphan in
`i_dtime`, and zero ends the chain. Measured with e2fsprogs on a 16M
`mke2fs -b 1024 -I 256 -O ^has_journal,^metadata_csum,^orphan_file` image with
two crafted entries (13 -> 14 -> 0): `e2fsck -fy` exits 0, prints
`正在清除孤立的 inode 13 (...)` and `inode 14 (...)`, frees both (mode kept,
links/size/blocks zero, dtime set), clears the head word, and a following
`e2fsck -fn` exits 0; the same volume read-only exits 4 (`Inode 13 位于孤立的
inode 列表中。已忽略.` / `已删除 inode 14 的删除时间为零`), which is why the
referee is a `-fn` run after the mount. The mount now walks the chain after
the orphan file, bounded by a visited set and the inode count, refuses a chain
that loops, leaves the volume, names a live inode or a never-used one, frees
each through `free_inode` (xattr storage too), clears the head word
(recomputing the superblock checksum when `metadata_csum` is on) and barriers;
a failed cleanup is sticky read-only through `orphan_failed`. Pins: `Super`
gained `last_orphan`; a fixture test builds the two-inode chain in
`format_ext4` and checks the cleared word plus both freed inodes (a second
mount finds nothing); a real-image referee (`MPOS_EXT4_LAST_ORPHAN_IMG`, built
by the probe script) whose mounted copy `e2fsck -fn` calls clean; the probe
prints the `-fy` referee's two lines and the post-state. Counterfactual: skip
the cleanup and the fixture dies `s_last_orphan is cleared  left: 9, right: 0`.
Gate `build/gate-xattr34.log` exit 0: stage 1 1507/0 (37.88 s), x86_64 `pass=362 fail=0` (kunit 52/0), aarch64 `pass=356 fail=0` (kunit 51/0), clippy within ratchet, depgraph unmoved, both fmt workspaces clean, fuzz 23 targets; the first run (`build/gate-xattr33.log`) hit the documented `t-ns-pid` hang and the x86_64 arm alone was green (`build/gate-xattr33-x86.log`). Named: no per-inode
orphan flag check beyond links/mode, the head word is not cross-checked
against the orphan file's records, and operation boundaries/atomic rename,
64-bit/checksummed journals, bigalloc, deep htree, the crypto family, EA
sharing remain (§3.58, §3.70, §3.71).

**item 395** (2026-11-29). **The orphan file is a cleanup job, not a
refusal.** Items 392-394 taught the mount to verify metadata; the orphan file
is the record a crash leaves *about inodes* - unlinked while still open - and
`orphan_present` sat in the refused set, so a volume `e2fsck` repairs in a
second could not be mounted at all. Measured with e2fsprogs on a 16M
`mke2fs -O orphan_file` image (1K blocks, 256-byte inodes, metadata_csum, seed
`0x03ca0147`): inode 12 is a 32-block extent file; every block is 32-bit inode
numbers plus an eight-byte tail (`magic 0x0b10ca04`, a CRC-32C over the volume
seed, the orphan file's inode number, its generation, the block number as a
LE u64, then the 1016 entry bytes - all-zero block `0xe1105af6`, one-entry
block naming inode 13 `0x12124034`). `e2fsck -fy` on the crafted volume prints
`正在清除孤立的 inode 13 (...)`, zeroes the entry, frees the inode (mode kept,
links/size/blocks zero, deletion time set), clears `orphan_present`, and a
following `e2fsck -fn` exits 0. The mount now does the same after any journal
replay: reads each block through the extent tree, checks magic/CRC, frees each
named inode through `free_inode` (its xattr storage too), refuses an entry
naming a live inode, clears the entries with fresh tails, clears
`orphan_present` last and barriers; a cleanup that cannot finish is sticky
read-only (`orphan_failed`). Pins: measured crate vectors in
`crates/ext4/src/orphan.rs`, a fixture test (writable mount, inode freed, entry
and bit cleared), and a real-image referee whose mounted copy `e2fsck -fn`
calls clean (`MPOS_EXT4_ORPHAN_IMG`, built by the probe script). Counterfactual
(skip the cleanup): the fixture test dies `the entry is cleared  left: 10,
right: 0`. Gate `build/gate-xattr32.log` exit 0: stage 1 1505/0 (54.74 s), x86_64
`pass=362 fail=0` (kunit 52/0), aarch64 `pass=356 fail=0` (kunit 51/0), clippy
within ratchet, depgraph unmoved, both fmt workspaces clean, fuzz 23 targets.
Named: the classic `s_last_orphan` list is not processed; an inode still linked
is a refusal; the orphan file is not truncated; operation boundaries,
64-bit/checksummed journals, bigalloc, deep htree, crypto and EA sharing
remain (§3.70).

**item 394** (2026-11-29). **The superblock's own free totals are advisory.**
Item 393 made a group descriptor's free counts a verdict; the superblock's
`s_free_blocks_count` / `s_free_inodes_count` are the same question one level
up, and `e2fsprogs` treats them differently: on a metadata_csum image
(16M/1K blocks/256-byte inodes, seed `0xe79226e6`, totals 15082/4084) a total
patched one high - superblock checksum recomputed - prints
`可用 inode 计数错误 (4085, counted=4084)。` / `可用块计数错误 (15083,
counted=15082)。` and exits **0**, where a descriptor's count one high exits 4
(item 393). A hundred-off inode total also exits 0, so the words are derived
convenience, not a promise the format enforces. This driver already reads the
authority: `Ext4Fs::statfs` sums the descriptors the mount has just
cross-checked, and every allocation bumps a descriptor, so a wrong total
changes nothing - the item lands as a measured non-gap with a pin against
regression: a fixture test patches both totals and requires the same report
then a one-inode fall on create, and a real-image half mounts the clean and
both patched copies (`MPOS_EXT4_TOTAL_*`, built by the probe script) and
requires one report from all three. Counterfactual, measured by reporting the
superblock's words from `statfs`: the fixture test dies
`left: (113, 21) right: (112, 20)` (`src/vfs/ext4/mod.rs:8066`), the real-image
test `left: (15082, 4085) right: (15082, 4084)` (`:8100`).
Gate `build/gate-xattr31.log` exit 0: stage 1 1499/0 (54.1 s), x86_64 `pass=362
fail=0` (kunit 52/0), aarch64 `pass=356 fail=0` (kunit 51/0), clippy within
ratchet, depgraph unmoved, both fmt workspaces clean, fuzz 23 targets.
Named: the stored total is not repaired at mount; a volume with no checksum
feature still gets no mount-time cross-check (§3.68); the totals are otherwise
unconsumed; the journal, orphan file, operation boundaries, 64-bit journals,
bigalloc, deep htree and the crypto family remain the standing gaps (§3.69).

**item 393** (2026-11-29). **A descriptor's free counts are cross-checked
against the bitmaps they count.** §3.67 left it named: the mount verified the
two bitmap checksums but trusted the two free counts beside them. Measured on
a 16M metadata_csum image (seed `0xe79226e6`): group 0's free-inode count
`2036 -> 2037` with the descriptor checksum recomputed makes `e2fsck -fn`
answer rc 4 `组 #0 的可用 inode 计数错误 (2037, counted=2036)。`, and the
free-block count `7020 -> 7021` the block spelling of the same line, while
the clean image is rc 0. The walk now folds each bitmap's bits with
`bits_set` over the group's *valid* range (`min(blocks_per_group,
blocks_count - first)` for blocks, `min(inodes_per_group, inodes_count -
group*ipg)` for inodes) and refuses with `ext4 block bitmap disagrees with
the descriptor's free-block count` / the inode message - the same class as a
descriptor checksum that lies. The check is anchored on the bitmap's checksum
word being filled (a volume that asks to be trusted from its own bytes); a
zero half is the lazy/legacy exemption the checksum already has. The fixture
grew `stamp_bitmap_sums` so the pin has a checksummed volume to corrupt.
Pins: the gate test (a sound checksummed fixture mounts, one-high counts
refuse with their messages), the env referee
(`MPOS_EXT4_COUNT_OK_IMG` / `_BAD_INO_IMG` / `_BAD_BLK_IMG`; the probe script
builds and patches all three and prints the e2fsck verdicts), and the
`bits_set` unit test; counterfactual `a descriptor whose count disagrees must
not mount` / `a count that disagrees must not mount`. Gate `build/gate-xattr30.log` exit 0: stage 1 1497/0 (54.8 s), x86_64 `pass=362 fail=0` (kunit 52/0), aarch64 `pass=356 fail=0` (kunit 51/0), clippy within ratchet, depgraph unmoved, both fmt workspaces clean, fuzz 23 targets.
Named: a volume with no checksum feature gets no count cross-check (e2fsck
checks it offline), the superblock's own totals are not cross-checked, a last
group's out-of-range bits are ignored by construction, and bigalloc counts,
the orphan file, operation boundaries, 64-bit/checksummed journals, deep
htree and the crypto family remain (§3.68).


**item 392** (2026-11-29). **The inode bitmap's checksum is verified at
mount.** The descriptor walk already checked the descriptor's own checksum and
the block bitmap's half of the bitmap pair; the inode half was never read.
Measured on a 16M `mke2fs` image: group 0's inode bitmap is block 132,
`inodes_per_group` 2048 so the fold covers `2048/8 = 256` bytes and not the
whole block, and the stored halves are the descriptor's `@26`/`@58`; one
flipped bit makes `e2fsck -fn` answer rc 4 with `Inode 位图的差异： +1` and
`Inode 位图的差异：组 0 inode 位图与校验和不符。已忽略.` while the clean image
is rc 0. `Core::verify_group_descriptors` now folds the inode bitmap with the
same `inodes_per_group/8` length `refresh_group_csums` stamps (both
`metadata_csum` crc32c and `GDT_CSUM` crc16 spellings; a zero half means "not
written" and passes) and refuses the mount with `ext4 inode bitmap checksum
does not match`. Pins: a fixture gate test (wrong descriptor half -> that
message, sound fixture mounts), an env referee (`MPOS_EXT4_FS_OK_IMG` mounts,
`MPOS_EXT4_IMAP_BAD_IMG` is refused), with the counterfactual `an inode bitmap
that disagrees must not mount`. Gate `build/gate-xattr29.log` exit 0: stage 1 1494/0 (61.2 s), x86_64 `pass=362 fail=0` (kunit 52/0), aarch64 `pass=356 fail=0` (kunit 51/0), clippy within ratchet, depgraph unmoved, both fmt workspaces clean, fuzz 23 targets. Named: a bitmap's
popcount was cross-checked against the descriptor's free counts in item 393
(§3.68); the `GDT_CSUM` length is the writer's, not re-measured; the
orphan file's bitmaps have no reader; guest roots carry no `metadata_csum`;
§3.67.


**item 391** (2026-11-29). **An extent-tree block whose checksum disagrees is
refused, not read as a hole.** The inode residue (§3.64) covers the record that
carries the root; the blocks an index entry names carry a trailer of their own
and were read unverified. Measured first on a 16M `mke2fs` image whose file
outgrew the inode's four-entry root (`debugfs fallocate`/`punch`): inode 13's
depth-1 root names leaf block 1174, whose seven entries and stored word
`0x8d2b7e00` the fold reproduces with seed `0x2dd9f98e`; one flipped bit makes
`e2fsck -fn` answer rc 4 with `Inode 13 extent 块通过了检查，但其校验和与
extent 不符` while the clean image is rc 0. `csum::ext_checksum_matches` is the
fold; `Core::extent_tree_ok(ino, &data)` walks the external nodes (bounded at
4096) and `Ext4Ino::data()` answers `EUCLEAN` when one disagrees, so no door -
file, directory, xattr, or the journal's own replay - walks a damaged tree.
Pins: a crate fold test against the measured vector; a fixture gate test whose
inode 11 root is patched into the measured shape (sound reads `hello world`,
one-bit leaf word is `Unclean`); an env referee on the probe images
(`MPOS_EXT4_EXT_OK_IMG`/`_BAD_IMG`), with the counterfactual
`a tree whose block checksum disagrees must not be walked`. Gate `build/gate-xattr28.log` exit 0: stage 1 1492/0 (62.4 s), x86_64 `pass=362 fail=0` (kunit 52/0), aarch64 `pass=356 fail=0` (kunit 51/0), clippy within ratchet, depgraph unmoved, both fmt workspaces clean, fuzz 23 targets. Named: block/inode bitmaps still unverified (they are read at
allocation time, not through an inode's tree); the orphan file has no reader;
an inline directory has no trailer; the fold is re-run on every `data()` (a
cache-warm cost named, not budgeted); §3.66.


**item 390** (2026-11-29). **A directory page whose checksum disagrees is
refused, not walked.** §3.64 measured both metadata checksums and wired the
inode half; this wires the directory half. Measured first with
`docs/notes/probes/probe-ext4-inode-csum.sh`: one bit in a leaf directory
block's trailer checksum makes `e2fsck -fn` rc 4 with `目录 inode 2，块 #0：
目录通过了检查，但校验和错误。修复？否` while the untouched image is clean.
The readers could not check it because `dir_lookup`/`dir_entries`/
`dir_entries_positioned` walked pages from an `InodeData` alone, and the fold
needs the directory's inode number and generation. Now `Core::dir_page`
folds each page with `csum::dir_checksum_matches(page, seed, dir_ino, gen)` -
the stored word is the trailer's last four octets - and answers
`VfsError::Unclean`/`EUCLEAN` on a disagreement; the three readers take
`dir_ino` and their callers pass `self.ino` (or `dst.ino` in a cross-directory
rename). The fixture helper `stamp_inode_checksums` now also shortens the root
leaf's last entry to end at `block_size - 12` and writes its trailer, because a
fresh mount of a metadata_csum fixture verifies it. Pins: the crate page test
(stamped page accepted; a covered byte / another inode / another generation
disagree), the fixture test that flips only the stored word (entries still
parse; `read_dir` and `lookup` both `Unclean`) and the env test on the probe's
`baddir.img` (`MPOS_EXT4_CSUM_DIR_IMG`). Counterfactual: with the check
disabled both panic `a page whose checksum disagrees must not be walked`.
Gate `build/gate-xattr27.log` exit 0: stage 1 1489/0 (56.6 s), x86_64 `pass=362 fail=0` (kunit 52/0), aarch64 `pass=356 fail=0` (kunit 51/0), clippy within ratchet, depgraph unmoved, both fmt workspaces clean, fuzz 23 targets. Named: extent blocks, bitmaps and the orphan file
stay unverified; an inline directory's body has no block checksum (the inode
fold covers it); the guest roots do not carry metadata_csum. `docs/notes/`
§3.65.


**item 389** (2026-11-29). **An inode whose checksum disagrees is refused,
not described.** Item 382 fixed the *write* half of the inode checksum; this
closes the read half it named. Measured first with
`docs/notes/probes/probe-ext4-inode-csum.sh` (e2fsprogs only): on a 16 MiB
metadata_csum volume with one 6-byte file, `e2fsck -fn` is clean, but flipping
one bit of inode 12's `i_checksum_lo` (and of the first directory block's
trailer checksum) makes it rc 4 with `Inode 12 通过检验，但其校验和与 inode
不符。修复？否` (and `目录 inode 2，块 #0：目录通过了检查，但校验和错误。修复？
否`). The driver used to parse a record whose bytes no longer matched its
number, generation and seed as if the bytes were what the inode says. Now
`crates/ext4` has `csum::inode_checksum_matches` (the high half only when the
record is at least 130 bytes and `i_extra_isize >= 4`, so a 128-byte inode's
low half is the whole checksum), the driver's `Core::read_inode_checked`
answers `VfsError::Unclean`/`EUCLEAN` for a disagreement - §3.33's measured
errno for an inode `ext4_iget` refuses, deliberately not `EIO` - and
`Ext4Ino::data` plus `lookup`'s child checks go through it, while the writer
paths keep the unchecked read. The fixture helper `stamp_inode_checksums` was
needed because a volume given the feature after it was built now has to have
honest records. Pins: the crate test that stamps a record then changes a
covered byte / the inode number / the generation, and the env test
`an_inode_whose_checksum_disagrees_is_refused` (`MPOS_EXT4_CSUM_OK_IMG` /
`MPOS_EXT4_CSUM_BAD_IMG`, printed by the probe). Counterfactual: with the check
removed the env test panics `a record whose checksum disagrees must not be
served`. Gate `build/gate-xattr25.log` exit 0: stage 1 1486/0 (53.1 s), x86_64 `pass=362 fail=0` (kunit 52/0), aarch64 `pass=356 fail=0` (kunit 51/0), clippy within ratchet, depgraph unmoved, both fmt workspaces clean, fuzz 23 targets (11 corpus, 12 smoke). Named: directory-block, extent-block and
bitmap checksums are still unverified (the dir verdict above is measured but
not wired; the readers do not yet carry the directory's inode number), the
guest roots do not carry metadata_csum (so the door is inert on a normal boot),
and the journal's checksum feature stays refused (§3.60). `docs/notes/` §3.64.


**item 388** (2026-11-29). **A write-back batch larger than the log is
committed in chunks.** Item 387 named the gap: a batch whose claims exceeded the
journal's free range fell back to direct writes, so §3.53's crash window was
back for it. Measured on the fixture journal (eight 1 KiB log blocks, `s_first`
1, so five payload blocks per transaction): the small create+set batch is
already three transactions (`s_sequence 1 -> 4`), and a 6000-byte attribute -
a hidden inode with six data blocks, seven claims - is committed as `5 + 2` payload
blocks plus the parent's own transaction (`s_sequence 4 -> 8`, `s_start 0`).
`journal_claims` now reads the checkpointed superblock before each chunk and
`journal_transaction` commits exactly one transaction; `write_back` writes only
the uncovered tail direct. Pins: the chunked batch's sequence and read-back, a
`CrashingDev` sweep of the same set whose every remount yields old or new whole
(the hidden inode's size and CRC refuse partial data), and the pre-existing
journaled-write test relaxed from `sequence == 2` to `> 1`. Counterfactual: the
one-shot writer fails the chunk test `... committed in several chunks (before 2,
after 3)`. Gate `build/gate-xattr24.log` exit 0: stage 1 1484/0 (36.1 s), x86_64 `pass=362 fail=0` (kunit 52/0), aarch64 `pass=356 fail=0` (kunit 51/0), clippy within ratchet, depgraph unmoved, both fmt workspaces clean, fuzz 23 targets (11 corpus, 12 smoke). The first full run (`build/gate-xattr23.log`) was red only on `t-thread-join timeout=120s` (a 120 s stall in a six-lane sweep); the same arm re-run alone is green (`build/gate-xattr23-x86.log`: `pass=362 fail=0`) and this run is green. Named: a chunk boundary is not an operation
boundary (a crash between chunks leaves the earlier applied - the §3.53 class;
atomic rename and whole-operation transactions stay absent), the tail is direct,
journal checksums/64-bit refused, and the real-image split is unrefereed (>4 MB
of metadata on the 32 MiB test image). §3.63.

**item 387** (2026-11-28). **The driver's own write-back batch is one journal
transaction.** Item 386 could consume a journal somebody else wrote; the crash
window §3.53 measured was still this driver's, because its metadata edits reached
the device in cache-scan order. `flush_dirty`/`flush_blocking` now hand a claimed
batch to the writer: descriptor, the batch as the log's data blocks, commit,
then the journal superblock names the transaction (`s_start`, `s_sequence`), the
home blocks are written, and only then is the log checkpointed clean. The
journal inode's shape is cached at mount, because the batch's own claims can
include the inode-table block that carries the journal's record - re-reading it
inside the write path would park on a claim only the writer can release. Measured
on the fixture: a clean 8-block journal reads `s_sequence 1, s_start 0`; one
`setxattr` + `flush_all` leaves `s_start 0, s_sequence 2` (disabling the writer
leaves 1 - the log never opened). Measured on a real `mke2fs -O ea_inode` image
(journal + checksums on): the driver's writes leave `user.big (300)`,
`user.ea (2055)` byte-exact under `ea_get`, `logdump` says `Journal starts at
block 0, transaction 10`, and `e2fsck -fn` is clean. Pins: the fixture
`a_write_on_a_journaled_volume_goes_through_its_log`, the two crash sweeps
`a_crash_on_a_journaled_write_leaves_the_old_or_new_state` and
`a_crash_on_a_journaled_create_leaves_it_absent_or_complete`, and the env writer
refereed by `e2fsck -fn`. Gate `build/gate-xattr22.log` exit 0: stage 1 1479/0 (140.9 s), x86_64 `pass=362 fail=0` (kunit 50/0), aarch64 `pass=356 fail=0` (kunit 49/0, lanes ended on `=== END`), clippy every arm recorded, depgraph ratchet test ok, both fmt workspaces clean, fuzz 23 targets. Named: a batch larger than
the log's free range falls back to direct writes (the §3.53 window returns for
that batch; splitting is not written), the writer does not set `RECOVER` while
in flight, journal checksums/64-bit tags are refused, space is not reserved
ahead of a replay start, and orphan cleanup / atomic rename / deep htree /
crypto / inode-checksum verification remain.


**item 386** (2026-11-28). **A committed journal is replayed before the mount
hands the volume out, and a journaled volume then mounts writable.** Item 385
parsed the journal's blocks and named the replay pass; this item writes it.
`crates/ext4/src/journal.rs` gained `plan`/`apply`: a descriptor's tags name the
data blocks that follow in tag order, revoke tables are collected and swept
before any write lands, `ESCAPE` restores the jbd2 magic word, a commit whose
sequence matches closes a transaction, a truncated tail transaction is dropped
(shapes measured in §3.58, crash window §3.53), a sequence mismatch is refused,
and - measured defect - a log that claims a transaction but yields none is
refused rather than replayed as "nothing". The driver reads journal inode 8
through its extent tree (64 MiB cap), applies planned writes through
`update_block`, flushes the cache and the device, checkpoints `s_start = 0` /
`s_sequence = old + 2` (the `+2` is measured, its derivation is named),
clears the filesystem `RECOVER` bit, and recomputes the superblock checksum when
the volume carries one - in the same block update. `Super` grew
`needs_recovery` and `metadata_csum_ok`; `must_read_only` stopped counting
`has_journal`, so a clean or replayed journal volume mounts writable, while
`inline_data` and an untrusted checksum still stay read-only. A failed replay
sets a sticky `recovery_failed`, which `set_read_only` keeps across
`remount,rw` (only a fresh mount retries the log). Measured on
`build/replay/img.img` (mke2fs + one crafted committed transaction overwriting
`g`'s data block): before the mount `g` is `old-content`; after it `g` is the
logged bytes, `incompat` has dropped from `0x2c6` to `0x2c2`, the journal
superblock reads `s_start 0, s_sequence 3`, `logdump` prints `Journal starts at
block 0, transaction 3`, and `e2fsck -fn` is clean (rc 0). Pins: seven crate
plan/apply tests (incl. the dirty-log-no-transaction refusal), two fixture
driver tests (replayed / cannot-replay-stays-read-only), and the env test
`a_dirty_journal_image_is_replayed_at_mount`. **Gate** `build/gate-xattr21.log` exit 0: stage 1 1476/0 (80.0 s), x86_64 `pass=362 fail=0` (kunit 50/0), aarch64 `pass=356 fail=0` (kunit 49/0), clippy within ratchet, depgraph unmoved, both fmt workspaces clean, fuzz 23 targets (11 corpus, 12 smoke).
Named: the journal **writer** is absent, so this driver's own writes are still
unjournaled (§3.53's crash window stands); journal checksums and 64-bit tags
remain parsed-and-refused (§3.60); orphan cleanup, atomic rename, deep htree
growth, encryption/casefold/verity/bigalloc/compression, inode-checksum
verification on read and on-write EA de-duplication stand.

**item 385** (2026-11-28). **The journal's block formats are parsed; the replay
pass is named.** The journal has been the next gap since item 378 measured the
crash window between two metadata updates; item 383 measured what a transaction
is and let e2fsck replay a manufactured one. This item lands the format half of
the reader in `crates/ext4/src/journal.rs` (no device, no mount): a journal
superblock (`s_maxlen`/`s_first`/`s_sequence`/`s_start` and the feature word a
non-zero value refuses), a descriptor's 8-byte tags (`t_checksum` before
`t_flags`, the uuid unless `SAME_UUID`, stop at `LAST_TAG`, `ESCAPE` exposed for
the replay that restores the magic word), a commit block's transaction number,
a revoke table's 12-byte header and its 4/8-byte records (wide when the
filesystem has 64BIT, which is what `logdump` showed), and the filesystem
compat/incompat words (`has_journal`, `RECOVER`). Refused rather than guessed:
journal `64BIT` tags and checksum features, impossible journal bounds,
malformed revoke counts, a foreign volume's uuid. Pins: twelve measured unit
tests and the `ext4_image` fuzz target feeding these parsers arbitrary bytes
before the mount. Gate `build/gate-xattr20.log` exit 0: stage 1 1467/0 (62.05 s),
x86_64 `pass=362 fail=0` (kunit 50/0), aarch64 `pass=356 fail=0` (kunit 49/0),
clippy within ratchet, depgraph unmoved, both fmt workspaces clean, fuzz 23
targets (11 corpus, 12 smoke). Named: the replay pass itself (order, commit gating, revoke-before-apply,
escape restoration, checkpoint of `s_start`/`s_sequence` including the measured
`+2`), the writer, 64-bit/checksummed journals, the orphan file, atomic rename,
deep htree growth, encryption/casefold/verity/bigalloc/compression,
inode-checksum verification on read, on-write EA de-duplication. A journaled
volume still mounts read-only until the pass exists.

**item 384** (2026-11-28). **An inline-data volume mounts, read-only, and its
bodies are served from the inode record.** `inline_data` was a refused incompat
bit, so a volume carrying it did not mount at all. Measured first with
e2fsprogs (`debugfs` plus a raw decode; the shapes are `docs/notes/` §3.59): a
small regular file keeps the first 60 bytes in `i_block` and any tail in a
`system.data` entry (sizes 3/30/70/100/120 measured, 150 converts to extents),
and a small directory is a `be32` parent inode number then its dirents - with
**no `.`/`..` on disk**, so a reader must synthesize both. `crates/ext4` accepts
the bit and carries `has_inline_data`, serves an inline file from the record
(`inline_data`) and a directory body (`inline_dir_parent`/`inline_dir_body`,
`xattr::system_data` for the tail); the driver's `read_at` reads the record
instead of the block map, `lookup` answers `.`/`..`/real entries from the body,
and `read_dir_positioned` synthesizes the two dot entries (cookies 0 and 1, real
entries at `4 + byte offset`). The write that would grow a body past its room
converts the inode to extents, which this driver does not do - so the feature's
volumes mount **read-only** (`must_read_only` includes it) rather than approve a
rewrite that cannot happen. Pins: the three measured records as crate vectors
(3-byte file, 70-byte split, directory without dot entries), a driver test that
patches the fixture into an inline file + directory and reads/lists/looks up
through a read-only mount, and an env test against a real
`mke2fs -O inline_data` image (`f`=inl, `v70`/`v120` split across `i_block` and
`system.data`, the inline dir, the block-backed dir still walking). Gate
`build/gate-xattr19.log` exit 0: stage 1 1455/0 (50.2 s), x86_64 `pass=362
fail=0` (kunit 50/0), aarch64 `pass=356 fail=0` (kunit 49/0, ended on `=== END`),
clippy every arm at its recorded count, depgraph ratchet test ok, both fmt
workspaces clean, fuzz 23 targets (11 corpus, 12 smoke). Named: inline write paths (file/dir conversion,
freeing the `system.data` entry) are absent, so the volumes are read-only; an
inline-flagged symlink is unmeasured; an external-block or inum-backed
`system.data` is refused; the readdir cookies are this driver's
(0/1/4+offset), not Linux's `d_off` values; journal writer/replay, orphan
cleanup, atomic rename, deep htree growth, encryption/casefold/verity/bigalloc/
compression, inode-checksum verification on read and on-write EA de-duplication
still stand.


**item 372** (2026-11-28). **An ext4 device node keeps its number, in both encodings.** The ext4 half of `mknod` used to answer `EOPNOTSUPP`: `InodeData` carried no `i_rdev`, so a `/dev`-shaped tree could not live on the second machine's ext4 root. Measured against a real `mke2fs` image (`debugfs` plus the raw inode bytes, and `docs/notes/probes/probe_mknod_rdev.c` on Linux 7.2.11): ext4 puts the old eight-plus-eight pair in `i_block[0]` (`c 1 3` → `0x0103`, `b 8 1` → `0x0801`) and the full 32-bit `new_encode_dev` word in `i_block[1]` when either half is wider (`c 136 300` → `0x0010882c`, `c 4095 1048575` → `0xffffffff`). `InodeData` now carries `rdev`, decodes/stores both shapes, `create` accepts `CharDev`/`BlockDev` with a number, `rdev()` answers it, and `vfs_kind` separates `S_IFBLK` from `S_IFCHR` (both were `Other`). Pins: three format tests on the measured words, one driver test that creates four nodes and remounts, and a `t-mknod` section whose nodes live on `/` — ramfs on the first machine, ext4 on the second — so the pre-fix ext4 reddens while ramfs stays green. Gate `build/gate-rdev2.log` exit 0: stage 1 1420/0, x86_64 `pass=362 fail=0` (kunit 50/0), aarch64 `pass=356 fail=0` (kunit 49/0), clippy within ratchet, both fmt workspaces clean. Named: this is a *number*, not a driver — `open` of an unregistered device still answers `ENXIO` (§15.87); journal, deep htree, whiteout, and the refused feature bits remain; xattrs landed in item 373 (`docs/notes/` §3.51, §3.52a).


**item 371** (2026-11-28). **The contracts' syntax is the third-party
crate's; the crate is not - and the first answer here was wrong.** The first
`mpos-contracts` was `pre!(cond, "why")` calls. Two things were wrong with
that, and the second is the one worth keeping: the syntax should be the
familiar one (`#[debug_requires(x > 0, "why")]`, arguments and `ret` in scope,
`old()` for an argument's entry value - what `contracts` established), and
**the third-party crate would have worked**. The first answer said it could
not follow `debug_assertions`; that was argued from the feature list rather
than measured, which is the failure AGENTS.md §3.1 exists to prevent.
Measured, on a `no_std` binary with `panic = "abort"`: `debug_requires`,
`debug_ensures` and `old()` all work, a release build drops the check
(`inc(0) = 1`, no panic), a debug build stops with the file, the line, the
sentence and the expression. What it still cannot do is **answer instead of
stopping** - every arm ends in `panic!`, and here a panic aborts the machine,
where a bad `read(2)` length must be `EINVAL` to the program (AGENTS.md §3
rule 2). That is `Range`, which returns `Option`. The crate stays, with
`contracts`' syntax and that one addition, split into `mpos-contracts` (the
library) and `mpos-contracts-derive` (the attributes - Rust leaves no choice,
since an attribute macro needs a `proc-macro = true` crate and such a crate
cannot be linked into a target build). Applied at two trust boundaries:
`InodeData::parse` (`crates/ext4`) and `uaccess::buffer_ok` (the kernel's
first). Pins: the truncated record trips the precondition with a message naming
`INODE_PARSED`, and its converse passes;
`old_names_the_value_on_entry_not_after_the_body_ran` proves the snapshot is
taken at entry. Machine counterfactual: release `inc(0) = 1`, debug
`contract (precondition) broken at src/main.rs:3: x is positive [x > 0]`.
`docs/notes/12-abi-truthfulness.md` §12.9a.


**item 369** (2026-11-28). **The evidence library cited its instruments by
path into a gitignored directory - REPAIRED, gated.** `src/` cited 613 distinct
probe paths under the session scratch directories, and **430 of them existed
on no disk**: one of them was empty and 947 citations named it. A comment
reading "measured, see a session-scratch path" is not stale documentation, it
is a sentence shaped like evidence that a reader cannot tell from evidence. The
repair keeps the instruments rather than deleting the citations: the 167 probes
that still existed moved to `docs/notes/probes/` (in the repository, with a
README stating the rule), and every citation now names either a shipped probe
or the `§N.M` that already carries its number. `gates::dangling_citations`
makes it enforced, and draws one line deliberately - **build output is not a
dangling citation** (`build/serial.log`, `build/gate-*.log` and the images are
written again by a run), so only the session scratch directories are refused;
a first version that refused all of `build/` reported 941 findings of which
most were legitimate, which is the over-broad check that gets switched off.
Shell transcripts in fenced blocks are exempt, because rewriting a quoted
command would be forging the record. Three xtask tests pin the gate, including
the half that matters - that it is silent on kept probes, `§N.M` pointers and
code. `docs/notes/11-architectural-debt.md` §11.3.


**item 368** (2026-11-28). **The documentation library had no ceiling - it has
one now.** `docs/` is this project's evidence library and it only grows:
measured 2026-11-28 at 77,970 lines over 53 files, with `docs/notes/` moving
3,045 KiB -> 3,902 KiB across the last 400 commits (~2 KiB a commit). One file
was **19,585 lines** and another 13,421, with nothing in the toolchain that
would ever notice. `gates::doc_budget` holds a total (84,000 lines) and a
per-file share (21,000), set with a margin above where the tree measured so it
landed without an argument. Both numbers are checked because they fail
differently: a total that creeps is forty files each slightly longer, a file
that creeps is one section appended to forever. The red names the three honest
exits - cut a section that repeats itself, archive a superseded one to
`docs/notes/archive/` (outside the count), or split a file that outgrew its
phase. Three xtask tests pin it, including the half that keeps archiving worth
doing. `docs/notes/11-architectural-debt.md` §11.3.


**item 367** (2026-11-28). **The ext4 format is its own `no_std` crate -
DONE, pinned.** `src/vfs/ext4/` held 11,792 lines and most of it was a format
rather than a driver: of twelve modules, nine named no `crate::` path at all,
and six of those needed no `Core` - they merely parsed and wrote bytes. That is
the shape `crates/` exists for (downward-only, host-testable), and the cost of
not splitting it was that 47 tests ran inside the kernel's `#[cfg(test)]`
module where nothing but `cargo test -p mpos` reached them, and a fuzz target
had to go through a mount to feed a parser. `mpos-ext4` now holds the
superblock, inode record, extent tree, directory entry, hash, checksum and
byte-order helpers - 2,246 lines, `#![no_std]`, `#![deny(missing_docs)]`, with
the 47 tests, a doctest and a README. The driver keeps what needs a device: the
block cache, the allocator, index maintenance and the VFS glue. Two judgement
calls, both written down in `docs/notes/03-filesystem.md` §3.50: the wall clock
became a `Clock` function-pointer parameter (a `static` clock in a library is a
decision its dependents cannot override, and the old `#[cfg(target_os)]` pair
was the format crate knowing about the OS), and the crate's `NodeKind` is
*not* the VFS's (a `From` impl would claim a conversion that is not total; the
driver has a named `vfs_kind()` whose `Other` arm says what a volume can
produce). `super.rs` became `superblock.rs` because `super` is a keyword. The
split is invisible to the kernel behind re-exports, so the proof it lost
nothing is the count: 866 - 47 = 819.


**item 366** (2026-11-28). **A released inode left its record claiming its
blocks, so a filesystem check found duplicate blocks - FIXED, pinned.** The same
guest image failed `e2fsck -fn` with exit **12** and 26 inodes sharing blocks in
two groups; the legible pair was live `/root/hello` (1416) and a dead twin (1495)
both naming block 97638, which `icheck` and a `dd` of the block showed to be
hello's own valid directory content. The twin's record still read `Size 4096,
Links: 2, EXTENTS (0):97638, dtime 0`. `free_inode` freed the blocks and cleared
the bitmap bit and wrote **nothing**, so the record went on claiming blocks the
allocator was free to hand out again - and a check walks the inode *table*, not
the reachable tree. Linux's `ext4_free_inode` writes the record; measured on real
ext4 here (`freeino`, `debugfs stat` and a raw `dd` of the 128-byte
record before and after `unlink`, inode 4855994): `i_size`, `i_links_count`,
`i_blocks` and the extent tree go to zero, `i_dtime` is stamped, and mode, owner,
flags, `atime` and `mtime` are **kept** - not a memset, because a check names the
record by them. `free_inode` now writes that shape and `write_inode` re-runs
`inode_csum`; `i_dtime` also became an `InodeData` field rather than a word the
parser skipped, because `store` rewrites all 112 parsed bytes on every edit, so a
field the struct does not carry is one every write *erases* - which is why live
inodes answered `dtime 0` as well. Pin:
`a_released_inode_stops_claiming_its_blocks`, reading the raw on-disk words;
counterfactual, with the write removed, `i_size` is still 4096.
`docs/notes/03-filesystem.md` §3.49.


**item 365** (2026-11-28). **An open description did not hold its number, so a
write after a `rename` was `ESTALE` - FIXED, pinned.** `cargo r` in a fresh
`cargo new hello` failed with `failed to write file .../dep-graph.part.bin:
Stale file handle (os error 116)`. `ESTALE` has exactly one producer here
(`Ext4Ino::data()`'s incarnation gate) and `generation` moves in exactly one place
(`alloc_inode`), so the number had been freed and re-handed between the open and
the write. Linux forbids that: an inode whose last name went with `i_count > 0`
joins the orphan list and is freed when the last description closes - measured on
this host's real ext4, an unlinked file's number was not handed out through 5000
`create`s and its descriptor still read and wrote (`p.c`).
This driver had the machinery (`pin_number`/`mark_orphaned`/`drain_ready`) and
only the `mmap` half wired; `docs/uapi/05-work-list.md` item 185 admitted the
open-descriptor half was missing. Reachable through `rename`, which is a copy and
a delete here (`claim_name!` unlinks the destination and re-creates it), and
cargo's incremental writer does exactly that. A description is what `i_count`
counts, so the claim moved onto `File`: `File::new` calls `hold_number()`, a new
`Drop` calls `release_number()`, and `dup`/`fork` are correct for free because
they share the whole `Arc<File>`. `rmdir` now holds like `unlink`; `link` cancels
the wait (`unnote_orphaned`, Linux's `ext4_orphan_del` in `ext4_link`), without
which a re-linked number is freed under a live name - a case `mmap` could already
reach and `linkat(AT_EMPTY_PATH)` now can too. Three host pins, each measured red
on the unfixed code; two existing tests were corrected because they asserted that
a **bare** inode handle keeps reading after `unlink`, a host-test shape with no
Linux analogue. `docs/notes/03-filesystem.md` §3.48.


**item 364** (2026-11-27). **The second machine's user programs had quietly
become `ET_DYN`, so a gate reddened on two tests that were right - a build
flag the config said was the target's default was the toolchain's choice.**
The aarch64 arm went red on `t-aslr` (`a fixed-address image keeps its code
address - that is what fixed means`, and its heap anchor) and `t-stat-bounds`
(`and both are inside the user half of the address space`); the x86_64 arm with
the same source was green, and neither file had been touched. `e_type` off the
ELF headers named it: `x86_64: ET_DYN 0 / ET_EXEC 378`, `aarch64: ET_DYN 377 /
ET_EXEC 0` - the whole of the second machine's userland had become
position-independent, a shape this loader refuses before its first instruction.
`.cargo/config.toml`'s `[target.aarch64-unknown-linux-musl]` block carried only
`crt-static` and `linker=rust-lld`, under a comment saying
"`relocation-model=static`/`-no-pie` are left to the target default:
`aarch64-unknown-linux-musl` is non-PIE". That was true of the toolchain that
was measured and false of the one that arrived at 18:29 that evening (the same
update that moved x86_64's musl `libc.a` and reddened `t-rseq`, item 363); the
first machine's block spells `-no-pie` out, which is the only reason it was
unaffected. Both flags are written now, and after the fix `x86_64: ET_DYN 0 /
ET_EXEC 378`, `aarch64: ET_DYN 0 / ET_EXEC 377`; the aarch64 gate is
`pass=356 fail=0` (kunit 49) with no change to either test. The rule: where two
per-machine build blocks exist to say what the loader accepts, **both say it** -
a difference that is implied rather than written is one the next toolchain gets
to change. `docs/notes/appendix-status-board.md` §13.34.


**item 363** (2026-11-27). **`rseq_cs`'s 32-byte alignment was a rule this
kernel invented, and a linker coincidence hid it for months - FIXED, pinned.**
The gate went red on `t-rseq`'s two armed-span claims on x86_64 while aarch64
stayed green with the same source; the only delta was the nightly toolchain's
musl `libc.a` at `18:30:03`, which re-laid the link and moved the test's
descriptor to `0x46d350` (`% 32 == 16`). `src/sched/rseq.rs`'s `tick()` read the
armed descriptor only under `cs.is_multiple_of(CS_LEN)`, and an unaligned `cs`
fell through to the arm that *disarms* the span - so the kernel treated an armed
sequence as an unarmed one, which user space cannot detect, because it looks
exactly like "the span ran unbroken". Measured on Linux 7.3.6
(`build/probe/rq.c`, `rq2.c`): descriptors at offsets 0, 8, 16 and 24 of a
64-byte buffer are **all** rewound to the abort label, so Linux asks nothing of
the descriptor's alignment. (The registered *area*'s alignment, `rseq.rs:243`,
is Linux's and stays.) The alignment gate is deleted; the `read_user` guard
stays, and it is what refuses a bad pointer. The pin had to stop inheriting the
linker's choice - a probe whose subject is an *address* must choose the address
- so `t-rseq`'s `global_asm!` descriptor became an **argument**
(`rseq_arm_and_spin(area, cs)`) and the test arms a `#[repr(C, align(64))]`
buffer at offset 0 **and** 16, one claim each. Machine counterfactual, same
image, same binary, only the embedded kernel differs: before
(`e0626a4fa7bfe88478e348ce30a1f418`) the offset-16 claim is **FAIL** and the run
`FAILED`; after (`e4526a0f4152723343bbecae6720f5a2`) both offsets are `ok`. The
`SIGSEGV` at offset 0 is *not* the bug - it is §6.35's recorded divergence (one
tick defers, a second inside the span kills) and the test already asserted it.
`docs/notes/06-process-management.md` §6.35a.


**item 362** (2026-11-27). **Two pre-existing gate reds that were the
*instrument's* fault, not the kernel's - both closed.** Neither came from this
session's changes; both had been latent and the toolchain update is what made
them visible (proven by stashing every change and re-running: HEAD is red
identically). (a) `t-proc-auxv`'s `and a stack of exactly that size is accepted`
read `2048` from `AT_MINSIGSTKSZ`, installed exactly that, and answered `false`.
The **kernel accepts it** - the raw `syscall(SYS_sigaltstack, 2048)` returns `0`
and a binary search puts the floor at exactly `2048` (2047 refused) - but
**musl's `sigaltstack` wrapper** enforces `ss_size >= sysconf(_SC_MINSIGSTKSZ)`,
and that is `AT_MINSIGSTKSZ + 1024` (guest `3072`, host `4400`; the same static
binary on real Linux refuses too). The claim was measuring libc policy and
calling it the kernel's rule, which is the direction that *looks* like a kernel
refusing its own promise. It now calls the raw syscall, and the `cfg` that
limited it to x86_64 - whose comment guessed "a kernel inconsistency or the
`stack_t` musl passes" - is gone, because the real answer was the same on both
machines. Counterfactual: old binary `FAIL (2048 -> false)`, new binary
`ok (2048 -> true)`, same boot image. (b) `clippy::large_unopt_stack_frames`
(three findings) came from the 2026-11-25 nightly against a table recorded
2026-11-13. Two are wrong about this code - `Shared::new`/`Table::new` take a
`Table` by value but are only ever const-evaluated in the `TABLE` static's
initializer, so there is no frame; allowed at the site with that reason on the
line. The third was real: `t-fill-ramfs` held a `[u8; 1 MiB]` local in a test
whose subject *is* memory exhaustion, so it is a `vec![0u8; CHUNK]` now. The
baseline table was deliberately **not** lowered - a `2` there would record a
lint that can never legitimately fire, which is a ratchet that stopped
ratcheting. `docs/notes/06-process-management.md` §6.203, §6.204.


**item 361** (2026-11-27). **A descriptor table was closed at the reap, not
at the exit, so a zombie held a pipe open and `cargo new` never returned - FIXED,
pinned.** `cargo new hello` created its project and hung; the parent `cargo` sat in
`poll([{fd=4},{fd=6}], 2, -1)` with no deadline while the `rustfmt` child it had
spawned was already a zombie (`state=Z`). The zombie's `fd 1`/`fd 2` still pointed
at the two pipes cargo waited to see close, so `writers` never reached zero,
`poll_hup()` stayed false, and the wait had no reason to end. Linux closes a
process's descriptors in `do_exit` -> `exit_files`, **before** the task becomes a
zombie; this kernel did it in `Table::release_exited`, gated on
`Arc::strong_count(&task.fds) == 1` - the wrong question, because `Arc<FdTable>` is
cloned for *reading* too (`current_fds()`, `fds_of`, `pidfd_fd_table`), so a table
no task named could be over-counted forever; and `released` is set
unconditionally just above it, so one failed test leaked the table for the rest of
the boot. The heartbeat named the shape exactly: `gone slot 12 ... fds=3 strong=2
sharers=0` - two `Arc`s and not one task naming the table, the extra clone made
**before** `exit()` was entered. The gate now asks whether any **live** task still
names the table (`share_count == 0`, a pre-pass **counter** over running tasks with
the same `Arc::as_ptr`, skipping already-exited members so the last one out of a
`CLONE_FILES` group is the one that closes it - a `u64` bitmask would have been
the wrong shape, since `MAX_TASKS` is 256 and slots 0 and 64 would alias) and
refuses the kernel's table **by
name** rather than by count - Linux asks this of `files->count`, which only a
`task_struct` holds. Machine counterfactual on one installed image, two kernels
differing only in this gate: `t-exit-files`'s two claims (`a thread group's exit
closes the descriptors it held`, `a task killed inside a park still closes its
descriptors`) are **FAIL/FAIL -> ok/ok**, verdict `FAILED -> PASS`, and `cargo new
hello` returns. The pin is a `t-*` program because `Table` is
`target_os = "none"` only; it forks, and both children are deliberately unreaped
when their claim is made so "closed at exit" and "closed at reap" cannot be
confused. `docs/notes/03-filesystem.md` §3.47.


**item 360** (2026-11-27). **A saturated ring's occupancy cannot count
arrivals, so a fast transfer lost its edges - FIXED, pinned.** `rustup default
stable` with concurrent component downloads moved zero bytes a second while
`Ctrl+C` still interrupted the program at once. The wire and the concurrency were
ruled out first (`two.c`: 200 MiB per connection at 27 MB/s; `many.c`: 1.2 GB over
six connections at 66 MB/s; both `poll(2)`, both zero stalls, both against a
host-local server, because the mirror itself moved 0.15 -> 10.8 MB/s between
runs). The variable is the **wait door**: `poll(2)` 66 MB/s zero stalls,
level-triggered `epoll` 52 MB/s zero stalls, `epoll` + `EPOLLET` frozen ~3 s of
every 6 s - and `epoll_wait` woke on its own 500 ms timeout every time, with
`ioctl(FIONREAD)` answering a non-empty queue on **814** of those timeouts.
`read_arrival_number` used `recv_queue()` - the ring's **occupancy**, a level - so
with a 64 KiB ring refilled four-plus times per 4 ms `service()` poll, every
sample landed on the same saturated 65536 and no arrival was ever counted. It is
now `read_bytes + recv_queue()` (`Channel::Tcp`'s new `read_bytes`, bumped in
`tcp_recv` after `dequeue_stream`; `MSG_PEEK` moves neither): draining moves one
term up and the other down so the sum stands still, an arrival moves only the
occupancy so the sum only grows - monotonic, which `record_arrivals` needs because
it counts a change in either direction. The shift went `<<16` -> `<<4` (`tcp::State`
has eleven values). The write side stays a `can_send()` sample on purpose:
`EPOLLOUT`'s edge is a state transition and a missed one is harmless, while
`EPOLLIN`'s is fatal. Machine counterfactual: the same six-connection
`EPOLLET` probe reads `MISSED=814` with periodic stalls before and `MISSED=0` at a
steady 52 MB/s after. Pinned by three boot self-test cases on the extracted
`read_number` (`src/net/kunit.rs`): a drain+refill of a full ring *is* an arrival
though the occupancy is the same at both ends, a drain alone is not, and the
number never goes backwards. `t-epoll-socket-edge` was written, measured to pass
on the **unfixed** kernel under TCG, and deleted - the two shapes tried and why
neither could pin it are in `docs/notes/03-filesystem.md` §3.46. Gate: x86_64
`pass=361 fail=0` (kunit 50), aarch64 `pass=355 fail=0` (kunit 49).


**item 359** (2026-11-27). **An unreadable package database is unknown
contents, not a broken image - CLOSED.** `cargo xtask run --mode terminal`
refused the image with `stream did not contain valid UTF-8` reading
`lib/apk/db/installed`, while `cargo xtask rootfs` alone succeeded: the
incremental path reads the installed set to compute a difference, the plain
path never reads what it is about to replace. The database was genuinely corrupt
(machine code where `P:` records belong, from an earlier hand-run `e2fsck -fy`
that made a directory share a block), so the reader was right - but "I cannot
read the set" is not "the image is unusable". `installed_names_in` answers
`Result<Option<Vec<String>>>` so the two are different values, `build_rootfs`
upgrades to a full install on its own, `install_base` clears `lib/apk/db` first
(`--initdb` does not ignore a corrupt database), and `create_user` reads
`/etc/passwd` instead of chrooting. Measured on the image that failed:
`--force-full` installs 356 packages, exit 0, `e2fsck -fn` then reports zero
errors (before it, pass 2 aborted on `/usr/share/helix/runtime/themes`), and
`cargo xtask run --mode terminal` boots to `mpos login:`. 163 `mpos-xtask` tests
pass. `docs/notes/03-filesystem.md` §3.45.


**item 358** (2026-11-26). **`EPOLLET` is an arrival per direction - one count
faked edges on the other side - FIXED, pinned.** With item 357's fix the shell
stays responsive, but `hx`'s runtime still does not finish shutting down: a
`tokio-rt-worker` sat in `epoll_pwait` with its `parks` counter **frozen** while
its leader waited on a `futex` word nobody cleared - a self-pipe wake that was
never delivered. The edge was decided by comparing scans, and §8.0.19's earlier
fix made it one *count* for both directions, so a node that moved it for the read
side fabricated an edge on the write side and vice versa. Measured on Linux
7.3.6 (``, twelve programs): `EPOLLET` is **wake-driven** - an
`eventfd` reports every write while its counter is already non-zero (`a.c`), a
pipe every write onto a non-empty buffer (`c.c`), a semaphore eventfd
`EPOLLOUT` on every read 3->2->1->0 (`m.c`) - while the two directions have
*different* rules on one node: a pipe's write side fires only on
**full -> not-full** (`j.c`), a socket's sides are independent (`g.c`, `l.c`),
and a write is never the write side's edge (`d.c`, `k.c`).
`Inode::poll_generation() -> u64` is now `poll_arrivals() -> Option<Arrivals>`
with `Arrivals { read, write }` (`UNSEEN` so an already-ready `ADD` reports
once); each direction compares its own counter, and a node answering `None`
keeps the old comparison. Counts go where the node wakes its pollers: `eventfd`
(write/read), `pipe` (every write; a read only from `was_full`), and the socket's
single pair split into `read_arrival_number`/`write_arrival_number` so
`can_send` stops moving the read side. Found on the way and fixed: `EPOLL_CTL_DEL`
never called `poll_unsubscribe`, so a departed task stayed in the node's
`waiters` for ever - a wake storm, not a hang; it is reconciled now, because one
node watched through two descriptors would be deafened by a plain unsubscribe.
Pinned by five host tests in `src/vfs/epoll.rs`, one per measured row plus the
`DEL` half (whose claim is read off the *node's* waiter count, since the
instance's list was already right), with
**both** counterfactuals run: `eventfd` answering `None` fails exactly the two
eventfd tests, and folding the pipe's two counters into one fails exactly the
`k.c` claim - the one a single count cannot serve.
`docs/notes/03-filesystem.md` §3.44.

The gap §3.44 named is closed (§3.44a): a terminal's arrival rule was measured on
Linux 7.3.6 (`y.c`, after three harnesses whose own bugs had
produced plausible wrong tables), and `pty`/`tty` answer `poll_arrivals` now. The
rule is one table, and two of its rows are the opposite of a pipe's: a pty's
write side fires on **this end's own write** and on **the peer's read**, not on a
full → not-full dip, and the discipline's **echo** is the master's read-side
arrival but *not* the slave's write-side one - the terminal talking is not the
program talking. The slave's read side counts "readable content grew" (raw: each
byte; canonical: each completed line, even beside an unread one; an `EOF`, which
adds no byte anywhere), which is why it is a counter on `LineDiscipline` rather
than a length compared against a stored one. The four counters live in one
`TtyArrivals` block shared by the pair through `Arc`, because every one of them
moves on the *other* end's action. Two pins - one per end, one per direction -
with four counterfactuals (peer-read bump, echo guard, per-line vs per-byte,
the `EOF` bump), each failing exactly its own claim. `TO_MASTER_MAX` remains a
named divergence (mpos 64 KiB, host measured 20480, slave's capacity unstable).
**And the machine counterfactual, because a host pin cannot make this one**:
the installed image was booted twice, once with both `poll_arrivals` arms back
at `None`, and a probe on the serial console read one byte per wake so later
keystrokes landed on a still-non-empty queue. Pre-fix it woke **once** (`a`) and
never again - `b`, `c` and `q` were invisible, which is the editor freeze in
miniature; post-fix it woke **four** times, in order.


**item 357** (2026-11-26). **`hx` quits and the shell burns a core - `poll`
floored every wait at one tick - FIXED, pinned.** `apk add helix`, `hx`, `:q`:
the shell never comes back, `^C`/`^Z` only echo, and the machine stays busy. Four
earlier suspects were measured and dropped (the `exit`/`exit_group` path finishes
and writes its `Retired`; a worker's `Tgid` is its leader's; `epoll_wait`'s
`collect()` loses nothing) - the shell's last syscall is **271 = `ppoll`**. The
reading that found it is the heartbeat's `parks` counter: **~200 a second** on an
idle shell, each park lasting **4.02 ms of a 4 ms tick**, watching `fd=0` (a tty,
`no_waker=0` - it has a waker). `poll_wait` floored *every* wait at one tick, and
that floor belongs only to nodes that cannot announce their own readiness
(`timerfd`, `eventfd`, signalfd). It now asks
`Inode::ready_without_waker()` - the trait's own answer, `false` by default and
`true` for `timerfd` - and sleeps to its deadline or a real wake when every node
can push. Counterfactual on the machine, same image and probe: `parks`
`7664 -> 8902 -> 11376` before, `147 -> 147 -> 147` after, and with the shell
asleep again `hx` -> `:q` -> an `echo` prints and the prompt returns. Pinned by
`t-poll-idle` (both machines, default sweep): a `poll` on a pipe with nothing to
read must time out, wait its whole timeout, and take at most 50 involuntary
context switches where a ticking wait takes 250 - counted from
`/proc/<pid>/stat`'s `nivcsw`, so the claim is a count and not a clock.
`docs/notes/03-filesystem.md` §3.43, whose tail also records the three deploy
faults that had earlier readings coming from a kernel that was not the one just
built.


**item 356** (2026-11-26). **`hx` quits and the shell never comes back - the
thread group was counted by the wrong rule - FIXED, pinned.** `apk add helix`,
`hx`, `:q`: the editor closes, the shell never prints a prompt, `^C`/`^Z` only
echo. Read in a guest with the heartbeat kernel and the serial line driven as a
pty (after `hx` runs the terminal is raw, so input goes to a dead process and the
shell cannot be the instrument): the editor's leader is **gone**, one
`tokio-runtime-w` thread is alive, and `strace -f` shows `exit_group(0)` →
`+++ exited with 0 +++` beside `exit(0` → `<unfinished ...>` for ever. The group
therefore never died and `sh`'s child wait could not return. The kernel's half is
`/proc/<pid>/status`'s `Threads:`: it was filtered on `!task.exited`, so a leader
that left on the thread door was dropped from the group's census - exactly the
task whose slot the group's identity lives in. Linux's `nr_threads` counts
*members*: the host answers `Threads: 2` there, which is also how the first draft
of the claim (which said `1`) was corrected before anything was changed. Neither
of the two cheap words answers it - `!exited` drops the zombie leader, and
`released` drops it too - so the task now carries the fact itself
(`Task::left_group`, set at `exit`'s thread door and in `end_group_siblings`) and
`Threads` counts members. Pinned by `t-leader-exit` (both machines, default
sweep): a forked group whose leader leaves on `SYS_exit` under a live worker, five
claims read from `/proc` - the zombie leader, the worker's `Tgid` being the
leader's pid, `Threads` counting the zombie, the worker being nobody's child, and
the group's death being collectable at the leader. Two wrong turns are recorded
with it (a `released` filter, and freeing the exec-ended siblings' *slots*, which
panicked `t-exit-group` with `there is no task 7`). The machine counterfactual is
the report itself: on the fixed kernel `hx`, `:q!`, then `echo STILLBACK` is
echoed **and executed**. `docs/notes/03-filesystem.md` §3.42.


**item 355** (2026-11-26, corrected). **The stall after item 354 is the route, not
the guest - and the first reading of it was wrong.** `rustup` printed
`downloading 6 components` and appeared to stop; with `RUSTUP_LOG=debug` on the
heartbeat kernel it is measured *moving* (23 091 h2 `Data` frames, 430
`WindowUpdate`s the guest sent, every counter balanced, 266 heartbeats never
missed). Throughput, though, read 0.41 MB/s for 110 MB - and the first explanation
(a pipe/copy cost in this kernel) died under a reversal: the same two shapes in
the opposite order on the same image both reach **~10 MB/s**, host speed, and a
pipe measured with no network at all (`dd` into `cat`) does 256 MiB in 0.17-0.30 s.
The spread 0.15 -> 10.8 MB/s follows *when* the run happened, not the shape, so
the earlier "the guest moves 0.4 MB/s" was a measurement of the mirror's CDN edge
during those minutes - `AGENTS.md` §5's "a recorded measurement is about the
machine that made it", which is why this item is corrected rather than left
standing. What remains is the variance (a congested edge, or a path the guest
handles worse than a Linux host): the separating reading is per-minute
`/proc/net/dev` counters on a run that *is* slow, and it belongs to
`docs/notes/10-performance.md`, not here. `docs/notes/03-filesystem.md` §3.41's
tail.


**item 354** (2026-11-26). **A refused run flushed one span and waited on another,
and the guest stopped with the interrupts off - reproduced, diagnosed, fixed.**
Reported as `rustup default stable` freezing the machine; this time it was read
end to end. `ensure_run` chose its `NeedsFlush` arm with
`span_blocked_by_dirty(block, RUN_BLOCKS)` (sixteen sets) and then flushed
`flush_blocking(block, width)` (the run's own width), so a dirty way inside the
first and outside the second took the arm for a block the flush never touches;
the flush answered 0 and the fallback park's condition - `set_in_flight(block)`,
the head block's own set - was already true, so the loop re-derived the same two
answers with a critical section taken and dropped each turn. The tick starved:
the serial log stops dead while QEMU holds 99.7 % of a core, which is why this
never looked like a queue of parked tasks (`blk submits=65777 retires=65776`).
One door now answers the refusal with the run's own width (`Cache::run_refusal`,
`RunRefusal::{Flush, Wait}`), and both waits sleep on `span_in_flight(block,
width)`. Pinned by `cache::tests::a_run_waits_on_the_span_it_was_refused_for`
(its counterfactual - the sixteen-block window back in the door - reddens it),
and the machine counterfactual is the freeze itself: the same image and probe ran
25 minutes on the fixed kernel with `submits=962838 retires=962838` and every
claim balanced. The image also needed `e2fsck -fy` first (21 repairs, one
multiply-claimed block shared with an interrupted rustup unpack), and after the
freeze was gone rustup stalled at `downloading 6 components` with no host socket
and a live machine - a *different* stall, named as the next reading.
`docs/notes/03-filesystem.md` §3.41.


**item 353** (2026-11-26). **A claim's give-back released the claim and left every
waiter asleep - and an owner was recorded as a slot number, which a later tenant
inherits.** Reported as `rustup default stable` on the guest freezing the whole
machine with a probability. `Cache::forget_abandoned` answers "this holder is
gone" by clearing the flags, the owners and the ways the claims marked `loading`,
and handed back **nobody**: every other end of a claim (`end_fill`, `end_run`,
`end_write`, `end_flush`) drains `claim_waiters` and the claimed slots' own
lists, and a task parked on such a wait sleeps with `u64::MAX` as its deadline,
so the released claim's waiters never ran again. The liveness question it asked
was `sched::task_alive(slot)`, a bare slot index a reaped task's slot hands to
the next tenant - the class `AGENTS.md` §5 records and `docs/notes/` §6.90
settles: a dead owner under a reused slot read **alive** (the claim never given
back, every later reader of the block parked for ever) and a live claim could be
given away to a stranger. The record is now `ClaimOwner { slot, generation }`
(`sched::slot_tenant` answers the pair), a give-back accumulates the tasks it
released into `Cache::released`, and each of the five doors that can give a claim
back wakes them outside every borrow. `flush_all` also stops after a pass that
claims nothing instead of spinning around a slot another task's flush holds.
Pinned by `a_claim_given_back_hands_its_waiters_back` (its counterfactual, the
old give-back, prints `[TaskId(10)]` where the test wants `[TaskId(9),
TaskId(10)]`) and `a_claim_belongs_to_the_tenant_that_took_it_not_to_its_slot`
(a slot-only comparison answers *true* for the next tenant). The freeze itself is
not yet reproduced against a heartbeat build, and the end-to-end pin - a task
that dies holding a claim leaves the cache usable - is still owed
`docs/notes/03-filesystem.md` §3.40.


**item 352** (2026-11-26). **A flush a missing read asks for takes the sets that
blocked it, not the first 64 dirty slots the scan reaches.** `ensure_run`
answered "a set of this span is dirty" with `flush_dirty(64)`, and `take_dirty`
is an unordered scan, so one small miss could write back megabytes of unrelated
blocks. `take_dirty_blocking`/`flush_blocking` claim only the span's sets; a
zero answer parks on the flush claim instead of flushing around it. Pinned by
`vfs::ext4::cache::tests::a_blocking_flush_takes_only_the_sets_it_was_asked_about`;
the guest timing that would isolate the amplification is still owed
`docs/notes/03-filesystem.md` §3.39.


**item 351** (2026-11-25, re-landed 2026-11-26). **An ext4 write-back block
cache: a create is one device write instead of seven - 2.6-5x on the guest -
re-landed after the flush-claim hole was found and closed.** Six to seven device
writes per create were the cost (`query-blockstats`: ≈7 writes and 28.1 KiB per
empty file, 0.39 ms per write), and holding edited blocks in the cache (watermark
256) cut the guest's create 4000 from 11 s to 4-5 s, `rm -rf` 4000 from 6 s to
2 s, a 20 MB `dd` from 5 s to 1-2 s and untarring 2000 files from 9 s to 5 s.
The first landing (`66cb1a1`) was reverted (`5189d75`) after a power-loss probe
left `/etc/shadow` as NUL bytes and `e2fsck` named block 311982 as claimed by
both inode 379 and the bench's 20 MB file - a bitmap page in the cache that no
longer agreed with the device, so the allocator zeroed a block another inode
still owned. The hole was a **run opening a second way for a block whose only
copy was in flight to the device**; `begin_run` now skips that block (the
claim's bytes are authoritative and `cached_block` waits for the claim), pinned
by `vfs::ext4::cache::tests::a_run_does_not_place_a_block_a_flush_has_claimed`.
The corridor that produced the damage (durability probe, hard poweroff, reboot,
benchmark, hard poweroff) now comes through with `/etc/shadow` intact, inode 379
byte-identical to the pristine image and its block still in use. The measurement,
the corruption evidence and the guard are `docs/notes/03-filesystem.md` §3.38.


**item 349** (2026-11-25). **A directory read that deletes as it goes lost
every name it skipped, and that is why `rustup` could not unpack - FIXED,
pinned.** `rustup` answered `failed to extract package: IO receiver for
'…/rust-std-x86_64-unknown-linux-musl/…/libcore-….rmeta' disconnected`, and its
`toolchain uninstall` then answered `Directory not empty` on a directory that
looked empty to `ls`. The cause was the directory descriptor's position: both
`getdents64` and `getdents` stored an **ordinal index** into a listing that was
re-read on every call, so a caller that unlinks the entry it was just handed -
busybox `rm -rf`, Rust's `remove_dir_all`, `find -delete`, `rustup`'s unpacker -
shifted every later entry one place earlier and the next call resumed past the
entry that had moved into the skipped slot. Only directories with more entries
than one `getdents` buffer lost names; ten files were fine, 3000 files answered
`Directory not empty` and left `f100`, `f1000`, `f1001` behind. Linux's `d_off`
is a cookie that addresses the directory data (ext4's is the byte offset of the
next record), which is why an `rm -rf` works there. The file description now
carries a cookie from a new `Inode::read_dir_positioned` (trait default keeps
the ordinal, for the read-mostly namespaces); ext4 reports each record's block
offset and RamFs its child's inode number, which is monotonic and leaves a
survivor's cookie where it was when a neighbour is removed, so the sweep's
RamFs root serves it too; both doors write the next record's cookie as `d_off`
and the last record the measured `0x7fff_ffff`. Pinned by
`vfs::ext4::tests::read_dir_positioned_cookies_are_record_offsets_that_survive_a_deletion`,
`t-readdir-delete` (300 files through a 512-byte buffer, unlinking as it walks,
then 1200 through `remove_dir_all`; default sweep), and a guest rerun of the
3000-file `rm -rf` (RC 1 before, 0 after). 9p keeps the ordinal - reporting the
server's own `d_off` is the work that closes it. `docs/notes/03-filesystem.md`
§3.36.


**item 348** (2026-11-25). **A directory with more than 512 subdirectories
could not be renamed - FIXED, pinned.** `rustup` answered `Invalid argument` on
renaming its extracted `rust-docs/share/doc/rust/html` into the toolchain. The
rename's reach check (`subtree_contains`, the "not into its own subtree" rule)
walked the **source tree downward** and answered **true** - refuse - once it had
visited 512 directories, so a legal rename was refused by a bound unrelated to
the question. Linux walks **up** from the destination (`is_subdir`); the check
now does the same through `..` until the ancestor or the root, and the source's
size no longer enters. Pinned by `t-rename-big` (513 subdirectories, one past the
old bound; both machines, default sweep). `docs/notes/03-filesystem.md` §3.35.


**item 347** (2026-11-25). **Two writers of one directory block could land in
the wrong order and resurrect a dirent - FIXED, pinned.** `rm -rf .rustup/`
answered `Data consistency error` for four names; the image shows dirents whose
inodes have `Links: 0`, one of them a regular file where a toolchain directory
had been - a name over a freed and **reused** inode. `update_block` edited the
cache page, copied it out, released the cache and wrote it; two tasks updating
the same block (a parallel `rustup` in one temp directory) finish their device
transfers in scheduling order, so the **older** copy could land last and put
back the name the newer writer removed. The cache's `loading` claim - the buffer
lock a second asker of a block already parks on - now covers the whole
read-modify-write: `begin_write`/`end_write` around the edit and the device
call, tracked per (slot, owner) so two different blocks can still be written at
once, and released on every path including a declined edit. A concurrent fill
or writer of that block waits instead of loading or copying stale bytes. Pinned
by `a_write_claim_locks_the_block_until_it_ends`; ext4 131 host tests green.
Existing damaged names still need `e2fsck` (it removed these four); what this
removes is their source. `docs/notes/03-filesystem.md` §3.34.


**item 346** (2026-11-24). **A dirent naming a deleted inode is `EUCLEAN` on
Linux, and this kernel answered `EIO` while `stat` hid the state - FIXED,
pinned.** The guest's `stat` reported `Links: 1` for `.rustup/tmp/…/bk/>&` and
`rm` answered `I/O error`. The image says the inode's `Links` is **0** and the
directory entry still names it - the state a killed writer leaves. Measured on
Linux first (a 32 MiB ext4 image with one inode's `links_count` set to 0 under
its entry): `ext4_iget` refuses the inode, so `newfstatat` **and** `unlinkat`
both answer `-EUCLEAN` ("Structure needs cleaning"), not `EIO`. Two defects
here: `Inode::nlink` answered `0` both for "untracked" and for a tracked zero,
and `nlink_of` folded it into the kind's convention (one name), so the damage
was invisible; and the refusal lived only at the bottom of `unlink`, as
`Corrupt` → `EIO`. `nlink` is `Option<u64>` now (`None` untracked, `Some(0)`
deleted) and `nlink_of` reports a tracked count as it stands - `fstat` of an
unlinked-but-open file reads 0 like Linux; ext4's `lookup` refuses a dirent
naming a zero-link inode with a new `VfsError::Unclean` → `EUCLEAN`, so every
path door refuses, as `ext4_iget` does. Pinned by
`a_dirent_naming_a_deleted_inode_is_refused_as_unclean` and the stat test's
`nlink_of(Some(0)) == 0`. The file still cannot be removed (Linux either); what
creates such trees is item 342. `docs/notes/03-filesystem.md` §3.33.


**item 345** (2026-11-24). **`strace pwd` printed one line, and the trace's three
stop-shape defects are fixed.** The guest's `strace` reported
`Stray PTRACE_EVENT_EXEC`, one raw-pointer `execve` and nothing else (the program
itself ran and exited 0). Measured on Linux first, then on the machine, three
independent defects: (1) `PTRACE_INTERRUPT` on an already-stopped tracee was
deferred to a syscall boundary, so `strace`'s `SIGCONT` could run the tracee into
`execve` before the tracer armed (a boot-to-boot race) - it now converts the
existing stop to `PTRACE_EVENT_STOP` at once; (2) a syscall-exit stop was
delivered even when that call's entry stop had never been reported (a lone exit;
`entering, ptrace_syscall_info.op == 2`) - the exit stop is now paired by
`Tracing::entry_reported`; (3) the exec event returned the task-table **slot**
for `PTRACE_GETEVENTMSG` and the in-flight `ENTRY` for
`PTRACE_GET_SYSCALL_INFO` where Linux answers the former tid and `NONE` -
`strace`'s recovery decoded the old argv and re-hid the log. Pinned by the new
`t-ptrace-exec` (both machines); the real `strace 7.2` in a one-shot guest went
from that one line to the full trace, four runs in a row. The legacy (no
`TRACEEXEC`) order is Linux's too now - entry, exit, then the plain `SIGTRAP`
(`exec_trap_after_exit`), pinned by the same program's second phase. **A fourth
defect came out of the same day's Python report**: `rt_sigaction`'s `oldact`
reported the action being *installed* instead of the one it replaced, so
readline's SIGWINCH handler - which saves the previous handler to chain to -
called itself for ever, and a live Python spun in ring 3. Fixed (read the
replaced action before installing; validate both buffers first) and pinned by
four claims in `t-rt-sigaction`, whose first and last redden on the pre-fix
kernel. `docs/notes/` §6.121.


**item 344** (2026-11-24). **`/proc/meminfo` was three keys, and the parser behind
`rustup`'s memory query requires eight - FIXED, pinned.** §8.0.21 left open
whether the memory-limit query falls back to `/proc/meminfo`; reading the crates
says what it would meet. `rustup` 1.29.1 `diskio::unpack_ram` asks
`effective_limits::memory_limit()`, `effective-limits` 0.5.5 calls
`sys_info::mem_info()`, and `sys-info` 0.9.0's `mem_info()` opens this file and
*requires* `MemTotal`, `MemFree`, `Buffers`, `Cached`, `MemAvailable` (or
`SReclaimable` + `Shmem`), `SwapTotal` and `SwapFree` - a missing key is its
`Error::Unknown` (the `sysinfo failure` string). This kernel printed three, so
the parse failed at `Buffers` after the open and the read had both succeeded.
Fixed: `meminfo_text` writes all eight keys in Linux's order, the memory this
machine does not have (buffer cache, swap) reads **zero** rather than a
plausible number, and the counters it does not keep are omitted rather than
zeroed. `MemAvailable` is `MemFree` because ext4's block cache is bounded and
not reclaimable. Pinned by a host unit test on the text and `t-meminfo` on both
machines (ungrouped); the host run also caught that real Linux omits the unit on
bare counters, so the `kB`-on-every-line claim is guest-only.
`docs/notes/` §8.0.22.


**item 343** (2026-11-24). **The `rm -rf` pair, measured: one explained, one
narrowed.** `rm -rf .rustup/` answered `can't stat '…/bk/': Bad address` and
`can't remove '…/clippy/LICENSE-MIT': I/O error`. Re-run as a probe on the image's
own copy: the `EFAULT` does **not** reproduce (absolute path, `fstatat` through the
parent's dirfd, with and without the trailing slash all answer `0`), and the
`EIO` **does** - through a path and through `unlinkat(dirfd)`. The file is healthy
(`nlink = 1`, `size = 1081`) and so is its directory (a fresh file created and
unlinked in it answers `0`), so the earlier "zero-link inode" reading is wrong for
this case: what `unlink` refuses is that inode's **blocks** (`free_blocks_of`),
and Linux's ext4 answers `EIO` for an inconsistent bitmap too - i.e. the honest
answer to a tree a killed install left half-written, which is the missing
journal/write-ordering of item 342 rather than a wrong refusal. The `EFAULT`'s
leading hypothesis (a failed `remove` leaving a record a later `readdir` frames
from changed bytes) is **measured and excluded**: the raw directory bytes are
byte-identical before and after the refusal (`bytes=80`, same hash, same three
records) and the file is untouched, so the refusal is clean. **And the traced run does not reproduce either**: `gtrace busybox rm -rf
/root/.rustup/tmp` on a fresh copy of the same image returns **0** (`calls=3890`,
tree gone), so both symptoms are **state-dependent**, not properties of this
kernel's `unlink`/`stat`: the same file that answered `EIO` in one boot was removed
cleanly in another. Item 343 therefore closes with one reading retracted (the
zero-link inode), one hypothesis excluded by measurement (a damaged record), and
both symptoms attributed to the tree our own killed writes left behind - the
remedy is item 342's metadata write-back and ordering, not the refusal paths.
`docs/notes/08-security-hardening.md` §8.0.20.


**item 342** (2026-11-24). **An ext4 write costs a millisecond, and that is the
acceptance's remaining gap - measured, not fixed.** The install completes but its
command does not return inside 2 300 s, so a probe wrote the same bytes to tmpfs
and to the ext4 root: 32 MB in 4 KiB writes costs **8 573 ms** on ext4 against
242 ms on tmpfs (host ~17 ms), 64 KiB writes **6 278 ms** against 26 ms, and 500
small files **1 195 ms** against 35 ms (host ~1 ms). So ext4 writes run at
3.7-5.1 MB/s and a small file costs 2.4 ms - the bytes dominate, not the request
count (widening 4 KiB to 64 KiB buys 1.4x), and tmpfs is fast in both shapes, so
it is the block layer and ext4's write path. The next change is named: make a
sequential *write* ask the device for a run, as `1002f7f` did for reads, with the
same table as its before/after - and measure the per-file cost's split before
designing anything. **That split is now measured** (`c.c`):
`mkdir` **1 917 µs**, `create` **1 324 µs**, `rmdir` 1 135 µs, `unlink` 875 µs,
`write(2 KiB)` 601 µs, `open+read+close` 274 µs, `stat` 55 µs (tmpfs 32-139 µs
throughout; host 1-8 µs), and `fsync` only 36 µs *after* 300 writes - i.e. every
metadata block reached the device synchronously, one call at a time. So the room
is in **metadata write-back** (cache the inode table / bitmap / group descriptor
and flush on a boundary), not in the data path: batching a write into a run can
address at most the 601 µs `write` line, and widening 4 KiB to 64 KiB already
moved the data path only 1.4x. **The write calls are now counted from the code**:
one `create` is six blocks - inode bitmap, group descriptor, superblock, the new
inode's table block, the directory's data block, the parent's table block - and
six of those at 0.5-1 ms *is* the measured 1 324 µs (`mkdir` adds the new
directory's block and inode, hence 1 917 µs; `stat`, with none, 55 µs). So the
change is a dirty-block cache flushed on a boundary, or a journal - a design
change whose crash semantics belong in `docs/notes/03-filesystem.md` before any
code moves (§3.32 records them: allocations may be deferred and recomputed at
mount, a referenced block may never be marked free, the link is written last).
**A painted-window reading** (`rust_timer` paints `sp-0x40..sp-0x600` with
`0x5a`, the `#PF` report counts the zeros at the fault): `zeros at rsp for 0xd0
bytes, first pattern at +0xffffffffffffffff`. So 208 bytes at the fault's `rsp`
were painted and then **zeroed by something** - one word short of 216 =
`[u64; 27]`, the size of `deliver_at_trap`'s register buffer, the only object of
that size on the timer path - and no pattern survives anywhere above because the
handler's own frames consumed the painted window. The next version paints deeper
and carries a **pass counter**, to tell a previous invocation's unfilled buffer
(innocent, its frame is above the fault's `rsp`) apart from a live writer.
**The delivery frame is now measured**: `deliver_at_trap`'s 216-byte register
buffer sits at `sp + 0x110 .. sp + 0x1d8`, the fault's `rsp` shares that `sp`'s low
twelve bits (same frame depth), and the 208 painted-then-zeroed bytes end 0x40
*below* the buffer - so the zeros are a local area at the frame's bottom, not the
buffer, and the fault is a stack-pointer shape inside `preempt_at`'s inlined body.
The next boot answers one comparison - is the faulting `rsp` in
`[regs-0x110, regs)` or in `[regs, end)` - and picks which of the two to fix.
**The create-count is pinned by an instrument, and the seventh write is gone**:
`a_create_costs_this_many_device_writes` mounts the host fixture on a counting
device. It first measured **seven**, one more than the walk of the code predicted;
the extra was the new inode's own record written twice - zeroed by `alloc_inode`
and then stamped as the child's header - so `new_inode` now makes that one edit
(`write_new_inode`) and the instrument measures **six** (2026-11-24). The
remaining six still reach the device one call at a time: the write-back cache is
the rest of item 342's claim. `docs/notes/10-performance.md` §10.7b.


**item 341** (2026-11-24). **The standard cgroup2 mount point was missing, and
that is what ended `rustup`'s install - FIXED, pinned, guest-verified.** A clean
`rustup toolchain install` ran 2 404 s, downloaded and unpacked components, and
then failed the same way three times: `error: can't determine memory limit:
sysinfo failure` (the `sysinfo` crate's I/O error). A bounded print in
`open`/`openat`/`newfstatat` names the reads: `/proc/self/cgroup` (fd 3) then
`/sys/fs/cgroup/cgroup.controllers` (stat), three times, and **`/proc/meminfo` is
never opened** - the crate decides cgroup v2 from `0::/` and requires that file.
This machine's sysfs had no `/sys/fs` at all, so the standard mount point did not
exist and the (already honest, controller-less) cgroup2 view was never mounted
where a program looks. Fixed: sysfs carries `/sys/fs` + `/sys/fs/cgroup` as
directories, the initramfs `init` mounts the view there, and `t-cgroupfs` pins
both halves at the standard path. Guest-measured: `cgroup.controllers` is **0
bytes**, `cgroup.procs` lists the machine's pids, `/proc/self/cgroup` reads
`0::/`. **The acceptance is met**: a 2 301 s clean install leaves a *complete* stable
toolchain inside the guest (`bin/{cargo,rustc,rustdoc,…}`, read back with
`debugfs`) and `rustc --version` answers `rc=0` in **4 s**. `sysinfo failure`
still logs three times (the query wants `memory.max`, which this machine honestly
does not have) and the install command does not return within 2 300 s - a
throughput question, not a correctness one. The resume contract of item 340 was
armed through two runs (~50 min) without firing, and the jump to zero did not
recur in either; it is left out of the tree rather than shipped unexercised.
`docs/notes/` §8.0.21.


**item 340** (2026-11-24). **A ring-0 page fault was delivered as a userspace
signal, and it hid itself - FIXED.** Chasing item 339's
`tokio-rt-worker … segfault at 0 ip 0`, the fault's error word decodes as `0x10`
- `P=0, W=0, U=0, I/D=1` - a **supervisor** instruction fetch at address zero,
i.e. a kernel jump to nothing. `rust_page_fault` decided "user fault" from the
faulting *address* (`addr < 1 << 47`) and from `rip < 1 << 47` instead of from
the ring the trap came from, so that ring-0 fault took the user tail: it reported
a user fault, queued `SIGSEGV`, and `deliver_at_trap` built a handler frame **out
of a kernel trap frame** - writing `RIP = 0` and a direct-map `RSP` into the
program's context (`mpos: badinput … at_trap=true ip=0x0 sp=0xffff800078362cf0`).
That is the "bad resume" item 339 recorded: a kernel bug arriving as a userspace
`SIGSEGV` two steps from its cause, with a kernel stack pointer in a register
file a program then restored. Fixed by gating the signal tail on
`cs & 3 == 3` - the test `trap_common` already makes - while the address-based
COW, demand and stack resolution stays, so the kernel's own writes into user
memory still resolve. Counterfactual, same image and same boot script: before,
`segfault at 0 ip 0 … error 10` + `PFDIAG` + `trap sig=11`; after,
`KERNEL PANIC: #PF at 0x0 (INSTRUCTION_FETCH) rip 0x0 cs 0x8 rsp …`. The
kernel-`#PF` report now prints the fault's register file, the stack depth read
back from `TSS.RSP0` (`gdt::kernel_stack_top()`) and 64 raw stack words.
**The jump to zero itself is still unexplained**: 784 bytes into a 32 KiB stack,
with the switch-resume contract (written, tried, not kept - it published
`base..top` per dispatch and did not fire) excluded. A second crash on
2026-11-25 sharpened it: `rsi = 27 = ABI_REG_COUNT`, `rax`/`rdx` bracketing a
27-word stack array and `rbp = 0` - the register shape of `capture_trap_regs`,
the object the earlier paint named (216 bytes) at the same frame depth. The
report now prints the last trap delivery's buffer range and says whether the
fault's `rsp` is **inside** it; the next crash answered `outside`. An interim
reading took `[rsp]=0` with `cs=8` for an `iretq` into ring 0 at RIP 0 with the
timer stub's saved `TrapRegs.rip` zeroed, and the registers restored with it
are a `capture_trap_regs` call's (a tick inside a signal delivery on behalf of a
user task). The stub keeps the interrupted RIP in a callee-saved register and
compares it after `rust_timer` (phase 1) and `rust_enter_user` (phase 2); the
next crash printed **neither** phase line, so the stub's frame is
untouched and the `iretq` reading is retired - the fault is a **`ret` to a
zero**, with `[rsp - 8]` the popped slot. The report's scanned "return
addresses" are stale words (one lands mid-instruction), so the x86_64 kernel now
builds with `force-frame-pointers` and the report walks `rbp`, printing each
frame's saved return address; a frame with a zero `ret` names the caller, and a
chain that ends at a zero `rbp` is the stack-pointer shape. The first chain
named **`deliver_at_trap`** (its return lands after `rust_timer`'s service-table
call) with `rbp` intact and `rsp = rbp - 0x218` - the function's **frame
bottom** - so the `ret` popped a never-written zero: the **saved `rsp`** is
wrong, not the `rip`, which is why the RIP probe stayed silent. The stub now
stashes the saved `rsp` too and prints `timer frame rsp changed in phase N`.
It printed nothing on the next crash either, and the walk's frame 0 was
`rust_timer`'s own tail-call epilogue (`pop rbp; jmp *0xe0`) with
`rbp - rsp = 0x210` again - the frame is intact, so the zero is the **call
target**: the linker now names `.got` (`__got_start`/`__got_end`) and the report
scans it for zero entries, printing each by address, so the next crash names the
corrupted slot or excludes the table. That scan came back **`0 zero entries of
1226`**: the GOT is excluded, and the registers (`r13` = `&TABLE`, `r12` =
`TABLE_DEPTH`'s address) place the fault inside `with_table`'s critical section.
The report now also dereferences those two words and prints the service table's
(data, vtable) and the vtable entries the timer path calls, for the same
name-it-or-exclude-it answer. Both tables came back clean (0 zero GOT entries,
no zero vtable entry, and the two data words are a borrow flag and a depth
counter - 0 is their normal value). What is left is the **return address a call
pushed** being 0, which a call cannot push: `capture_trap_regs` now reads its
own return-address slot before and after its stores and prints a change. That
stayed silent, so the same check now brackets `deliver_at_trap`'s own steps
(after the capture, after taking the pending signal, before and after building
the frame) and names the phase a change first appears at. Both stayed silent on
the next crash, whose shape moved one push deeper and whose frame walk landed in
the panic's own reporter; the registers still bracket `capture_trap_regs`' entry
after its `push rbp`, and its return-address slot reads **0 there** - a call
pushes a constant, so the guard also prints at the doorway when it is entered
with nothing to return to. An in-kernel DR0-DR3 watchpoint run then showed the
watched stack words are **born zero** (initialisation/soft-float spills), so the
slot is unwritten rather than scribbled. The only dynamic call in the scheduler
is `Task::body: Option<Box<dyn FnOnce()>>` - `body()` in `task_entry`, right
after its `with_table` - a `call_once` through **vtable + 0x18**; `task_entry`
now checks the fat pointer before the call and prints
`mpos: task body data … vtable … call_once …` when the vtable is not a
kernel-image address or the entry is zero; it stayed silent, so that fat pointer
is fine too. The arch `Gate::capture_trap_regs` is now `#[inline(always)]` - the
register copy lands in `deliver_at_trap` and the disassembly has no call or jump
to it, removing a return-address slot from the frame the crash is in. That is a
hardening of the shape, not a demonstrated fix. Still open: the audit of
`rseq::tick`'s `read_user` in interrupt context. The
`rm -rf` `I/O error` reading is **superseded** (item 346: Linux answers
`EUCLEAN`, and the tracked zero the `stat` called `Links: 1` was this kernel's
masking); the `stat` `Bad address` remains unexplained and named.
`docs/notes/08-security-hardening.md` §8.0.20.


**item 339** (2026-11-22). **A connecting socket reported itself readable, and a
send on it said `EPIPE` - FIXED, pinned.** A guest `rustup toolchain install`
failed `client error (Connect) … tls handshake eof` while `curl` to the same URL
in the same boot answered `200`; a packet capture shows the failing client's
connection established at the TCP level with **no ClientHello ever sent**. Two
predicates disagreed with Linux: `socket_ready`'s TCP arm said `read: can_recv()
|| closing || !may_recv()`, and smoltcp's `may_recv()` is false in SYN-SENT, so a
handshake in flight reported itself readable (`epoll_wait` answered `EPOLLIN` at
once); `tcp_send` said `EPIPE` whenever `!may_send()`, which is also false for
those states, so a send on a connecting socket named a break and raised
`SIGPIPE`. Measured on Linux 7.3.4 (`c2.c`): `poll` on a
SYN-SENT socket answers 0, `send` answers `EAGAIN` with no signal, and an
`epoll_wait` on a socket whose connection completes answers `EPOLLOUT`. Fixed by
`read: can_recv() || closing` and by threading the wait for `SynSent`/
`SynReceived`; the end-of-stream case the removed clause covered is the
`closing` set (a received FIN is CLOSE-WAIT). Pinned by the new `t-connect-ready`
(thirteen claims, both machines; its guest arm on the pre-change kernel is the
counterfactual). **Two more defects fell out of the same acceptance**: a
never-connected socket answered `EPOLLIN` (Linux answers `EPOLLOUT|EPOLLHUP`,
`0x14`) and `EPOLLET`'s edge was a scan difference rather than an arrival, so a
caller that drained a socket between scans was never told about the next
arrival; and an `EPOLL_CTL_ADD` made while another thread was parked never joined
that wait. All three fixed (`SocketInode::poll_hup`,
`Epoll`'s parked-waiter join, `Inode::poll_generation`/`Entry::et_gen` - the
last of which item 358 replaced with `poll_arrivals`/`Arrivals`, one counter per
direction), pinned by
`t-connect-ready`'s twenty-two claims. The acceptance now reaches the component
downloads and stops at a `tokio-rt-worker … segfault at 0 ip 0` - measured
2026-11-23 as a `rt_sigreturn` whose frame bytes carried `RIP = 0` and a
kernel-stack `RSP` (`mpos: badapply … at=src/syscall/linux/proc.rs:534`, the
frame measured good at build time), with a second, non-kernel variant where
rustup's own tokio worker `SIGKILL`s its stuck `rustc` proxy
(`mpos: kill9 sender=17 comm=tokio-rt-worker target=21 code=0`) - whose reading
is a **broken syscall-gate resume**: a guard at the door fired with
`rip=0x0 rsp=0xffff8000…` (a kernel stack as the program's stack), so the frame
was written without a user context - to chase next (`docs/notes/`
§8.0.19).
`docs/notes/08-security-hardening.md` §8.0.19.


**item 338** (2026-11-22, x86_64 half closed; aarch64 open). **The
debug-register ABI was absent - FIXED on x86_64, pinned; aarch64 still a named
gap.** No request reached `DR0`-`DR3`, `DR6` or `DR7`: `PTRACE_PEEKUSER`/
`POKEUSER` accepted only the register file, so a debugger could not arm a
hardware breakpoint or a data watchpoint (and item 333's one read-only
instrument was unavailable). Linux 7.3.4 measured the contract
(`dr2.c`, `dr3.c`): `u_debugreg` at 848, `sizeof(struct user)`
912, DR0-3/DR6/DR7 at 848/856/864/872/896/904, **DR4/DR5 (880/888) `EIO` on
write and 0 on read, at/past 912 `EIO`**, and a write watchpoint reporting
`SIGTRAP` with `si_code = 4` (`TRAP_HWBKPT`), `si_addr` = the storing
instruction's address, `rip` after the store. Now: per-task `DebugRegs` in the
trace state, loaded on every return to user code on both doors (three trap stubs
+ `rust_syscall`) behind a one-word "loaded for which slot" cache that `alloc_slot`
forgets (a slot is reusable), the `PEEKUSER`/`POKEUSER` area with Linux's
refusals, and a `#DB` arm that parks with a queued `SIGTRAP`/`TRAP_HWBKPT` record.
Pinned by the new `t-hwbreakpoint` (parent arms DR0/DR7, the child's store stops
it, `GETSIGINFO` names the address, disarm + resume without injecting the signal
lets the child exit having run the store once; DR4/DR5 and offset 912 refusals
are claims). Counterfactual: the same program on the pre-change kernel answers
`EIO` and fails. **The trap the fix found**: `TRAP_HWBKPT` is 4, which is also a
`CLD_*` code, so without `SignalInfo::fault` the record rendered `si_addr = 0`
while the kernel had queued the right address. **AArch64 remains a named gap**:
its shape is `u_hwdebug_state` over `PTRACE_GETREGSET`, which item 435 landed
(`docs/notes/08-security-hardening.md` §8.0.23); at that time that machine's
`gaps` list left `t-hwbreakpoint` out by name.
`docs/notes/08-security-hardening.md` §8.0.18.


**item 337** (2026-11-22). **A tracer's breakpoint was reported one instruction
early, and AArch64's `brk` was not a breakpoint at all - FIXED, pinned.** Item
333's tracer counted zero hits at an address its own crash dump proves executed.
Two defects, one per machine: x86_64 rewound the tracer's `rip` by one (a comment
claimed Linux's tracer did that; Linux 7.3.4 reports `addr + 1` and the debugger
subtracts), and AArch64 had no `ESR_EL1.EC` `0x3c` (`BRK`) arm, so a planted
`brk #0` fell into the EL0 fault classifier and killed the program with a
`SIGSEGV` read off the stale `FAR_EL1`. Fixed by deleting the rewind and adding
the arm (traced `BRK` = breakpoint stop, a program's own = `SIGTRAP`). Pinned by
the new `t-ptrace-poketext` (patch a live function, resume until the child calls
it, assert the stop's `ip` and that the restored instruction still runs); its
guest arms are the counterfactuals. With the fix the same tracer and the same
address now report hits at once - 24 in the first window after `SIGINT` - which
is the measurement item 333 continues from.
`docs/notes/08-security-hardening.md` §8.0.17.


**item 336** (2026-11-22). **`PTRACE_GETSIGINFO` answered a record nobody queued
- FIXED, pinned.** Found while chasing item 333: the in-guest tracer's byte dump
printed `addr=0x0` beside the kernel's own fault line `addr=0x3f033ff8`. The
door zero-filled the `siginfo_t` and wrote only `si_signo` plus a code guessed
from the stop's kind, while the record the tracee is about to be handed - the
fault's `si_code`/`si_addr`, a sender's `si_pid`/`si_uid`, a timer's handle - was
queued all along by `send_fault_signal`/`send_signal_info`. Fixed by peeking the
queued record (`sched::pending_record_of`, `RtQueue::first_of` for a real-time
signal) and rendering it through the one `SignalInfo::to_wire` that a handler's
frame and `sigtimedwait` already use; a stop whose reason is not a signal
(`event != 0`, or `SIGTRAP | 0x80` from `TRACESYSGOOD`) does not consult the
table. Measured: real Linux `signo 11 code 1 addr 0x500000000`; this kernel
before `signo 11 code 0 addr 0x0`; after, Linux's own answer. Pinned by
`t-ptrace-fault-stop`'s "and GETSIGINFO names the fault" (the fixture faults at
a non-zero address on purpose, so a zero-filled answer cannot pass).
`docs/notes/08-security-hardening.md` 8.0.16.


**item 335** (2026-11-22). **A private mapping of a frame-backed object was a
second name for it - FIXED, pinned.** Found by the aliasing probe item 333
proposed (two live anonymous mappings, fork copy-on-write both ways, eight
threads, and a `memfd` mapped shared twice and private once - all clean on
Linux and on the guest except the last). The private view wrote `0x66`, and
reading the object through the descriptor answered `0x66`; a shared write of
`0x77` then changed what the private view read. `mmap` recorded the range as
`VmaKind::Frames { shared: false }` - whose own doc promises "a write through
it is a private fault that never reaches the object" - but the fault path
mapped the object's frame with the VMA's permissions, so it was writable from
the start and no copy was ever made. Fixed by carrying the private bit in
`Claim::Frame`, copying in `adopt_claim` (`private_copy`, which also hands the
object's frame reference back) and the same in `populate_in`'s non-faulting
arm, so the two doors cannot drift. Measured counterfactual: the new
`t-mmap-memfd-private` FAILs "a private write does not reach the object
(object 0x66)" and "a shared write does not reach the private copy (private
0x77)" on the pre-fix kernel and PASSes on the fixed one and on real Linux.
**It is not item 333's cause**: with the fix installed the alacritty exit probe
still dies (`rc=139`, `[1e0079]` and `[1e004f]`).
`docs/notes/08-security-hardening.md` §8.0.15.


**item 334** (2026-11-21). **`PTRACE_SINGLESTEP` across a syscall ended the
machine: `MSR_FMASK` masked IF but not TF — FIXED, pinned.** `arch/src/arch/x86_64/syscall.rs:66`
wrote `MSR_FMASK (0xC000_0084)` as `(1u32 << 9)` (IF) only, so a single-stepped
`syscall` raised its `#DB` after the instruction had switched to kernel ring: the
trap arrived as a kernel-mode exception and the kernel answered `KERNEL PANIC:
debug (vector 1)` with `cs = 0x8`, `rflags 0x102` (TF set). Linux masks TF on
syscall entry for exactly this reason — the tracee's flags return through `R11`
and `sysret`, so the stop still arrives, in user ring. Now `(1 << 9) | (1 << 8)`.
No test exercised `PTRACE_SINGLESTEP` at all, which is how a request the kernel
advertises could ship a machine-killer; `t-single-step` pins it (a traced child
making real `getpid` calls under a walk: host 2729 stops, guest 2730, and the
pre-fix kernel prints one claim then panics). **The aarch64 half landed in the
same round**: its step is `SPSR_EL1.SS` *and* `MDSCR_EL1.SS`, armed on the EL0
return path rather than in `UserFrame::resume`, and its exception class is
`0x32`, not the `0x36` guessed first (the wrong number read the stale `FAR_EL1`
and killed the program one instruction at a time). The lane now walks too (19
stops, where x86_64 counts 2729 for the same child - the emulator raises a
guest-armed step only for blocks it translates while the step is armed, so the
pin's bar is per machine). `t-signal-trap-door` was reading aarch64's handler
register file at x86_64's offsets and now carries both layouts.
`docs/notes/08-security-hardening.md` §8.0.14.


**item 331** (2026-11-21). **A thread's recorded stack top was its parent's
— FIXED (bookkeeping).** `spawn_thread` (`src/sched/runtime/child_exit.rs`) wrote
`let stack_top = parent.stack_top;`, so a worker thread's faults were judged
against the group's main stack (`0x3f…`) instead of its own `mmap` stack
(`0x7e…`); `resolve_stack_growth` then always took its `addr >= stack_top` exit.
The answer (SIGSEGV for a fault below a fixed-size thread stack) was already
Linux's; the books now name the right map, which is what the next reading of the
reproducible `disk$0` crash needs (`docs/notes/08-security-hardening.md`
§8.0.11). No behaviour change to pin, stated there rather than pretended.


**item 333** (2026-11-21). **The `disk$0` crash is NOT settled: the same
binary exits 0 on real Linux — OPEN.** §8.0.12's "no kernel defect" rested on
each link of the chain being legal on its own; the guest image's own
`/usr/bin/alacritty` plus its library closure, run on this host under a headless
compositor (`host-run.sh`), exits **0** on the same `SIGINT`.
Reproduced without a human, and since then narrowed to three facts that each
rule a hypothesis out:

* **No signal is needed at all.** `alacritty -e /bin/true` on the image's own
  compositor — the child exits by itself, nothing is sent — still dies
  (`rc=139`, `[1e0079]`, `died of signal 11`). So the recursion needs no signal
  at all; `SIGINT` only made the moment repeatable. The protocol stream below
  corrects where in the app's life it happens: **window setup**, not teardown.
* **The drop chain is a cycle, not a deep structure.** With the kernel's stack
  ceiling lifted and `ulimit -s 262144`, the run descends the whole **256 MiB**
  and faults below it (2, 8 and 32 MiB died at their limits the same way).
* **Recycled memory is not the corruption.** A probe that fills 8 MiB with
  `0xaa`, unmaps, and maps again (four times, plus three after a forked child
  fills and exits) reads `first=0 dirty=0` every time: a fresh anonymous page is
  zero here as on Linux.
* **The guest never gets to its first frame.** `WAYLAND_DEBUG=1` on the app's
  own stderr, same binary, same `-e /bin/true`, real Linux under headless weston
  against the guest's own compositor: the two streams are not comparable line by
  line (weston 16 in the image advertises `wp_alpha_modifier_v1`,
  `wp_commit_timing_manager_v1` and `wp_fifo_manager_v1` on top of the host's 15,
  so they diverge at line 13, 125 `global` events against 105), but the landmark
  counts are: the guest creates the five cursor subsurfaces (`get_subsurface` 5,
  `set_sync` 5) and then **zero** `create_region`, **zero** `create_buffer`,
  **zero** `attach`, against the host's 5/6/6 after the same five. So the
  recursion starts between the cursor subsurfaces and the first buffer.
* **The dispatch is jumped into, and its first caller leaves no return
  address.** Dumped maps plus a resolved caller chain at the first hit
  (`GT_MAPS=1`; one `write(2)` per line, because per-word writes interleaved and
  split lines): `rsp+0 = 0x13`, `rsp+8 = ld-musl +0x4b88b` - which `objdump`
  shows inside `exp`, where no caller can return, so that word is stale and the
  first entry is a **jump**. Every deeper hit has `rsp+8 = alacritty +
  0x1e51a9` (after the `call *%rax` at `+0x1e51a7` in the same function) and
  `rsp+0 = 0x2`, the key; the first entry's argument is `0x13`. On real Linux
  the same function is entered **once** (key `0x11`) and returns. Instrument
  lesson: a breakpoint on a prologue's first byte is taken before the pushes, so
  the word above `rsp` is not the return address - resolve it against the maps
  before believing it names a caller.
* **The crash site, and how the recursion calls itself.** The crash ip's bracket
  is a file offset, not a vaddr: the text `PT_LOAD` sits `0x5000` in, so the
  faulting push is at vaddr `0x1e504f` and the function's prologue at
  `0x1e5048` (§8.0.13's correction; every earlier breakpoint, including the
  `0x1df331` one, was armed `0x5000` away). With `PTRACE_POKETEXT` repaired
  (item 337) the tracer counts its traps: the frames descend `0x48` each, every
  level's return address is offset `0x1e51a9` - the instruction after
  `call *%rax` inside the same function - and the pointer it calls is read out of
  the structure (`mov -0xb8(%r12),%rax; cmp $0x2,%rax; ...; call *%rax`). It is
  self-recursion through one call site, i.e. a cyclic callback chain.
* **The breakpoint cannot be the discriminator.** Arm it in the no-signal
  teardown on real Linux under the tracer (five runs): unarmed, 2 of 2 end in
  `munmap` … `exit_group` with zero `SIGSEGV` stops; armed at `0x1e5048`, 2 of 2
  take two `SIGSEGV` stops, never reach `exit_group`, and one faults at
  `rip=0x7`. Planting the trap changes Linux's own outcome; on the guest the same
  probe takes no hit in its window because tracing the teardown slows it past
  the window. The next reading must be read-only: a write watchpoint on the
  callback slot (`DR0`/`DR7`). Linux's own half of that ABI is now measured
  (`u_debugreg` at offset 848, DR4/DR5 refusing `EIO`, a write watchpoint
  reporting `SIGTRAP` with `si_code 4` and `si_addr` the instruction address),
  which makes **this kernel's missing debug-register ABI a named gap of its
  own** - `PTRACE_POKEUSER` refuses every offset past the register file - with
  aarch64's `u_hwdebug_state` shape as its second half; item 435 closed it (§8.0.23). The remaining gap is only the emulator:
  before the watchpoint reading can be taken.

The dying thread's final six returns are `poll`→1, `read`→23, `read`→−11
(`EAGAIN`), `poll`→−4 (`EINTR`), `rt_sigaction`→0, `rt_sigreturn`; the host's
same thread ends in a `munmap` storm then `exit_group(0)` and never executes
that destructor at all. Closed along the way: the "never blocks / 23 % of a
core" lead (0.6 % at 35 s of uptime; crash also at 30 s and 60 s, so not a
startup window), `CLOCK_MONOTONIC` monotonicity (`jumps=0`), the `LD_PRELOAD`
free detector (void: it reports "double free" on the host too), and the absent
vDSO (§6.136) which stays a named divergence rather than evidence. Next reading
proposed: a frame-aliasing check — one physical frame mapped at two addresses
(or into two tasks) is the shape that silently corrupts a Rust object graph, and
it is checkable as a kernel invariant plus a user-space probe.
`docs/notes/08-security-hardening.md` §8.0.13.


**item 332** (2026-11-21). **The reproducible `disk$0` crash is Linux's chain,
end to end — and the program's own `SIGSEGV` handler has no stack — CLOSED, no
kernel change.** Measured: the stack walks down one page per fault to
`RLIMIT_STACK` (`n=1`, extent exactly 8 MiB, no jump, no `mremap`), the 2049th
page is refused as Linux refuses it, `SIGSEGV` is delivered to the program's
handler (`handler=0x22e0f0`, `default=false`), `SIGINT` is delivered earlier
while the stack is shallow with `flags=0x14000004` (`SA_ONSTACK` clear), and the
handler then cannot run on the exhausted stack. The ad-hoc diagnostics that
produced this are removed; the shape is pinned by `t-signal-no-altstack`
(negative) beside `t-stack-overflow` (positive). `docs/notes/08-security-hardening.md`
§8.0.12.



---

 (`Ctrl-C` works): aarch64 since 2026-11-12, x86_64 since 2026-11-13,
where the PIT entry became a hand-written stub pushing a `TrapRegs` block because the
`x86-interrupt` ABI hides the general registers (`t-iret` measures both: 12 067 696 and 153 985 811
of 400 000 000 iterations, §2.13, items 261-262); what stays named is the narrower case - a delivery at
a trap while the task is traced falls back to the pending set, because a ptrace stop here is a
syscall-exit shape;  
`memfd_secret` is the one number left whose honest answer is `ENOSYS` — Linux's own answer without `CONFIG_SECRETMEM`, measured and pinned (`docs/notes/` §8.4, item 131) (the `rseq` registration, the `fanotify` notification class, the kernel keyring, the `io_uring` ring and `userfaultfd` are served); xattrs keep `user.*` on the memory filesystems and refuse the other namespaces by name (item 132, §3.15);  
the datagram lines are Linux's now - 65 507 for a datagram, and `EMSGSIZE` from the  
destination link's MTU where Linux's default would fragment it - while IP fragmentation  
itself stays a named gap behind a measured blocker (item 134, §4.6). A datagram socket's `SO_RCVBUF` now  
sizes its receive queue, as a stream's sizes its window (items 98 and 58's boundary,  
§4.3.3.1: the payload is what the queue is charged here where Linux charges each skb's  
truesize, the ring is capped at 64 KiB per socket, and the number still reads back its Linux  
figure). The namespace ladder has no rung left - all eight kinds of
`namespaces(7)` are served, cgroup's last (§6.25) - and `clone3`'s struct has no
unserved word left either: `CLONE_INTO_CGROUP` names a group now that the tree
exists to name (§6.26, item 105).

Measured whole on a current host first
(`probe_clone3_cgroup*.c`, Linux 7.2.11): the child and its own fork
read the target's path while the caller's line stays put; only a **group
directory** is a target (a file, a directory on another filesystem, a cgroup
attribute file and an fd that names nothing are `EBADF`, `O_PATH` is served); a
group removed after the descriptor was opened is `ENOENT`; `CLONE_THREAD` beside
the flag is `EOPNOTSUPP` into any group; an unprivileged caller is `EACCES`, and
the question is the **first common ancestor's** `cgroup.procs` - a world-writable
target under a root the caller may not write is still `EACCES`,
`CAP_DAC_OVERRIDE` answers it and `CAP_DAC_READ_SEARCH` alone does not;
`CLONE_NEWCGROUP` beside the flag roots the new namespace at the **child's own
group**; a target outside the caller's cgroup namespace is `ENOENT`; and
`clone(2)` accepts the bit and ignores it, as Linux does. Served by
`vfs::cgroupfs::clone_target` (the tree's answer: `EBADF`/`ENOENT`/`EACCES`),
`may_attach` (the common-ancestor DAC question), `proc::handle_clone3` (resolve
the fd, after every field rule - the measured order) and the spawn's `join_group`
inside the same critical section as the inheritance. The measurement also closed
a pre-existing divergence: the tree **reported** Linux's modes and policed
nothing, so `CgDir`/`CgFile` now keep them (a `0644` `cgroup.procs` is a gate,
as kernfs's is; procfs/sysfs stay reports, and the difference is recorded).
Pins: `t-cgroupfs` grows the tree half (12 claims, 26 → 38), `t-clone` the `clone(2)`
half, `t-clone3`'s `EBADF` claim is reworded to what it measured, and four host
tests hold the modes, the descriptor's three answers and the path questions in
`vfs::cgroupfs`. Named: the cgroup namespace's **mount** view is still the
machine's (the prior rung's divergence), and the tree has no delegation, so a
nested namespace owner is refused where Linux would let it through (§6.26).

Measured whole on a current host first (`docs/notes/probes/probe_pid_numbers.c`, Linux 7.2.11): `fork`
answers the child's number in the caller's namespace and `wait4(-1)` reports it; `clone3` likewise;
`waitid(P_PID, 6)` reports 6; and the two `SETTID` words are deliberately different - the
**parent's** word carries the child's number in the parent's namespace (4 for a `CLONE_NEWPID`
child whose own `number` is 1) while the **child's** own word carries its own namespace's number
(1). Served by one `pid_answer` helper for every door (they are one question, and a caller uses one
door's answer in another's call), `own_pid_number` for the child's word, and a `Retired::numbers`
chain on the exit record - the number has to be carried per namespace level, with the namespace's
identity, because by the time a `wait` reads a death the slot and its registration are gone.
Pins: the new `t-pid-numbers` (4 claims), and `t-kill-all` **loses the workaround** item 106's pin
needed - it names children by `fork`'s answer and waits by that number again, which is the second
half of the evidence. Named: `t-ns-pid`'s outside-parent claims are unchanged and still right; the
slot fallback in `pid_answer` survives only for records made before the chains were kept.

Measured whole on a current host first
(`docs/notes/probes/probe_tcp_rcvbuf.c`, Linux 7.2.11, a server that never reads): ask 2048 is inherited
as 4096 and absorbs 8192 bytes, 32768 as 65536 and absorbs 47104, 262144 as 524288 and absorbs
212886, and the answer is the same whether the option was set before or after `listen`. Served by
`tcp_rx_bytes` (half the stored figure), `add_tcp_sized`, `Listener::rx_bytes` through the pool,
`set_listener_rx` for a post-`listen` change, `settle_tcp` for a relocated socket, and an `accept`
that copies the stored number into the accepted socket. The pin is `t-sockbuf` grown to 18 claims
(two inheritances and three sized listeners pushed until they refuse; guest 18432/49152/147456,
host 8192/47104/286561). It also measured a send bug, and that fix ships with it: `tcp_send`
parked on a **partial** `send_slice` even under `MSG_DONTWAIT`, so a 4096-byte send against a
2048-byte window never returned; it now answers the count it queued, as Linux's `tcp_sendmsg`
does. Gate: x86_64 `pass=198 fail=0`; aarch64 `pass=197 fail=0`; `mpos-kunit` 32/0 on both. Named:
the datagram ring is still fixed (item 58), a connected stream's own `setsockopt` cannot resize
the live ring, the ring is capped at 128 KiB under §8.0's panicking allocator, and a stream's
`SO_SNDBUF` still does not size its send ring.

id` and `stat`'s field 4  
all name the group's parent — where this kernel's thread carried no link at all and all three  
read `0`. Three behaviours move with the link and all three were measured on a current host  
first: a thread's death notifies nobody; a dying task hands its children to an alive task of its  
group before init (a thread's child to the leader, a leader's to a live worker — the mirror  
needed its own probe); and `wait` walks every thread of the caller's group, so the leader  
collects a child its worker forked. Served by the clone-path link, `waitable`'s group-and-leader  
rule (and `child_alive_for` asking the same question), a leader gate on the death path's  
notify/wake/console, `alive_thread_of`'s reaper choice, and a reap-time CPU fold only for  
leaders. Pin: `t-tid-dir` 37 → 45 claims, four counterfactuals one per half. What it named — a  
non-leader's `exit_group(2)` announcing nothing to its parent — landed as item 67 below.

 Measured on a current host first  
(`docs/notes/probes/probe_exit_group_thread.c`, Linux 7.2.11, five scenarios): a worker's  
`exit_group(7)` reaps the leader with 7; a leader that `pthread_exit`s first is reaped only at  
the group's death and with the **last thread's** code (7 under `exit_group`, 5 under plain  
`exit`); a `clone(SIGUSR1)` group's death is invisible to a plain wait, collected by `__WCLONE`,  
and delivers the **leader's** byte (SIGUSR1, not SIGCHLD); and a thread's child is handed to a  
live task outside the dead group. Served by `exit`'s `group_dead` gate (the record names `tgid`,  
with the dying thread's code and uid and the leader's byte), `trace::group_has_live_task` with  
`is_child`/`child_alive_for` admitting a zombie leader, and `exit_group`'s reparent walk for a  
sibling's children. Pin: `t-exit-group` 4 → 22 claims, four counterfactuals one per rule.

er table, which is what would
make a number *mean* a device and not what it takes to keep one. Made here, such a node used to
report `st_rdev` `0:0` whatever number the caller named, was called a **character** device even
when asked for from `S_IFBLK`, and opened to read end-of-file and swallow writes — which is what
`/dev/null` does exactly, so a caller could not tell the device that is not there from the one that
is. Measured on a current host first (`docs/notes/probes/probe_mknod_rdev.c`, Linux 7.2.11, every row on a
tmpfs and again on an ext4): `makedev(136, 300)` reports `st_rdev` `0x0010882c` and decodes back to
`136:300` — the row the old packing would have read as `136:44`, another device's number, as every
pts above 255 is — `254:70000` reports `0x1110fe70` on a node `stat` calls a *block* device, only
the argument's low 32 bits are the number at all, `4095:1048575` fills the word whole, `statx`'s two
unencoded halves agree, and `0666` under `umask 027` leaves `0640` with the type field untouched.
The pair rides with the kind through `Inode::create` — one door rather than two, because a device
node made without one answers `stat` about a device nobody made — both `mknod` doors unpack the
argument with Linux's `new_decode_dev`, `struct stat` writes it through the inverse, and the node
that keeps it answers **`ENXIO`** from every file door: Linux's own word for a number no driver
owns, and here for all of them, since reaching a driver is still what this kernel's number does not
do. Pins: `t-mknod`'s five new claims (its `ok:` lines identical on the two machines, and every one
of them green on the host's Linux first) and `vfs::ramfs`'s two new unit tests.

Measured whole on a current host first
(`probe_msg_peek.c/probe_msg_peek2.c/probe_msg_peek3.c/probe_msg_peek4.c`, Linux 7.2.x): a datagram peek does not consume and a short
one leaves the message whole, `MSG_TRUNC` answers the datagram's own length, and a zero-length
non-peek receive *does* consume (a zero-length peek does not); a stream's `MSG_TRUNC` is a
different rule — it answers the count it would have copied and copies **nothing**, consuming what
it counted unless asked to peek — and a zero-length stream receive answers 0 (even when a signal
ends its wait) without taking a byte. `recvmsg` reports a cut datagram with `MSG_TRUNC` in
`msg_flags` whether or not the caller asked, says nothing for a stream, and still names the sender
on a peek. The fix keeps the copy's length apart from the message's (`RecvAnswer { copied, full,
endpoint }`), threads the two flags through `recv_common`, reads with smoltcp's `peek` and an
explicit dequeue, and copies datagrams by hand — which also replaces the `EMSGSIZE` a short
non-peek datagram used to draw with Linux's truncation. Pins: the new `t-msg-peek` (47 claims,
green on the host first, the two `MSG_TRUNC` readings among them) and a rewritten `t-sock-flags`
whose peek-refusal claim the served answer made false. Named: a **raw** socket's peek (the host
has no `CAP_NET_RAW`, so it stays the honest refusal), the other families' peeks, and `recvmsg`'s
zero-length data room, which predates this item. Gate: x86_64 `pass=190 fail=0`, aarch64
`pass=189 fail=0`, `mpos-kunit` 32/0 on both, both pins' `ok:` lines byte-identical; the
counterfactual (every peek refused again, one line) is `pass=188 fail=2`, exactly the two
pins. The pass also fixed `t-ns-net`'s handover fixture, which connected before the child's
listener announced itself - a race the new socket timing lost on aarch64.

Measured whole on a current host
first (`docs/notes/probes/probe_recvmsg_iov.c`, Linux 7.2.x): a datagram fills the chain in order and
stops where it ends, sets `MSG_TRUNC` in `msg_flags` without being asked, answers its own length
when the flag *is* asked for, and a zero-length chain consumes it; a stream has no message to cut
— `MSG_TRUNC` counts the bytes it would have copied, copies none and consumes them, a zero-length
chain answers 0 and takes nothing — and a fault on a segment costs a datagram its message but
leaves a stream's bytes queued. An iovec array longer than `UIO_MAXIOV` is `EMSGSIZE` on both
doors, where the send side answered `EINVAL`. Served by one `DataRoom` (the array read once, no
copy at all when the chain has a single non-empty segment) and by `RecvAnswer`'s third length —
`written`, 0 in the one shape whose count is not a copy. Pins: the new `t-recvmsg-iov` (56 claims,
green on the host first, `ok:` for `ok:` identical on both machines); the counterfactual (the
first-iovec rule restored, two lines) is `pass=190 fail=1` with 21 of those claims red, and every
single-segment, zero-length and `EMSGSIZE` claim still green. Gate: x86_64 `pass=191 fail=0`,
aarch64 `pass=190 fail=0`, `mpos-kunit` 32/0 on both. Named: a **raw** socket's zero-length
receive keeps its `EINVAL` and the **vsock** branch still reads its first segment — neither could
be measured on the host this contract came from.

 (`docs/notes/probes/probe_raw_recvmsg.c`, Linux 7.2.11):
a zero-length room answers 0 with `MSG_TRUNC` and consumes, no iovec at all answers 0 and
consumes, a 4-byte segment of a 36-byte packet answers 4 with `MSG_TRUNC` **unasked** and 36 when
the flag is asked, `MSG_PEEK` copies without taking through a full segment and a zero-length room
alike, a chain 4+`PROT_NONE` is `EFAULT` with the packet gone, 1025 segments is `EMSGSIZE` with
the packet still queued. The `IP_RECVTTL` record rides along even when the buffer cut the header
short, so the octet is read off the packet (`RecvAnswer::ttl`) rather than off the copy - and the
same measurement corrected two words this kernel had been writing: `cmsg_len` is the unpadded
`CMSG_LEN(4)` (20; 24 is the space it occupies, which is what `msg_controllen` reports) and
`cmsg_type` is `IP_TTL` (2), not the `IP_RECVTTL` (12) that asks for it, so `t-rawicmp`'s
control-data claim now reads the host's own answers. Pin: the new `t-raw-recvmsg` (50 claims,
green on the host first - the host run makes its own door as the probe does - and `ok:` for `ok:`
identical on both machines); its first guest run lost one echo beyond slirp and went red on a
packet that never came, so `queue_one` now drains, sends and confirms with a bounded peek, and the
claims it serves are named "an echo is queued" because that is what the helper promises. Gate:
x86_64 `pass=198 fail=0`, aarch64 `pass=197 fail=0`, `mpos-kunit` 32/0 on both; the
counterfactual (the two refusals restored) is the two programs this item touched going red and
nothing else. Named: the **vsock** branch still reads its chain's first segment only.

estored only the general
registers — so a handler that used an `xmm` register (all sixteen are caller-saved, so any
function may) resumed the interrupted code with the handler's values, a frame that named the
state and did not carry it. Measured whole on a current host first
(`probe_signal_fp.c/probe_signal_fp2.c`, Linux 7.2.11): the 512 bytes `fpstate` names are the
`fxsave` block verbatim (ten bytes differ from a live `fxsave`, all at 464, the `_fpx_sw_bytes`
XSAVE header this machine has no extended state for; clearing the whole 96-byte padding still
restores the legacy area), and a frame whose pointer the handler nulls is accepted and
**resets** the state — zeroed `xmm`, `mxcsr` `0x1f80` — rather than leaving the handler's
registers live. The image now sits at frame offset 440 (`SIGFRAME_BYTES` 440 → 952, 16-aligned),
`sigcontext.fpstate` at `mcontext + 184` points at it, `SignalDelivery` carries
`fpu: Option<[u8; FPU_BYTES]>` from the lazy record (`sched::trace_fpu`) and `SignalFrame::exit`
answers `SignalFrameExit`, with a null pointer given `FpuState::reset()`. Pin: `t-signal-frame`
17 → 24 claims on x86_64, the handler now clobbering every vector register after reading the
frame; the counterfactual (the kernel files reverted) is `pass=190 fail=1` with exactly five of
its claims red, the alignment claim passing vacuously on the null pointer beside the non-null
one. Gate: x86_64 `pass=191 fail=0`, aarch64 `pass=190 fail=0`, `mpos-kunit` 32/0 on both.

Measured whole on a current host first (`probe_unix_peek.c/probe_unix_peek2.c/probe_unix_peek3.c/probe_unix_peek4.c/probe_unix_peek5.c/probe_unix_peek6.c/probe_unix_peek7.c`,
Linux 7.2.x): a stream peek copies without taking and is repeatable; a stream's `MSG_TRUNC`
changes nothing (it copies and consumes as the plain read does); a datagram peek leaves the
front message and reports its own length under `MSG_TRUNC`, a zero-length peek does not consume
while a zero-length non-peek receive does, and `recvmsg` sets `MSG_TRUNC` in `msg_flags` unasked;
a peeked `SCM_RIGHTS` record installs its descriptors and stays queued, so the following read
installs a second set; and a zero-byte handover answers `EAGAIN` on `recv`/`recvfrom`. Served by
`PipeEnd::peek_once`/`peek_scm`, `UnixSock::peek_dgram`, and a `RecvDgram` carrying the whole
length. Pin: `t-unix-peek`, 63 claims green on a host first, plus two `vfs::pipe` host tests;
the counterfactual (the four refusals back) is `pass=191 fail=1` with 18 of its claims red by
name. Gate: x86_64 `pass=192 fail=0`, aarch64 `pass=191 fail=0`, `mpos-kunit` 32/0 on both.
Named: `NETLINK`/`AF_PACKET`/vsock peeks, vsock's first-segment `recvmsg`, and a zero-byte
stream handover being receivable through `recvmsg` here where Linux answers `EAGAIN`.

recvfrom`/`recvmsg` popped
the front answer whatever `MSG_PEEK` said and returned the copy whatever `MSG_TRUNC` said, the
uevent socket's `recvmsg` did the same, and every `AF_PACKET` door refused `MSG_PEEK` with
`EOPNOTSUPP`. Measured whole on a current host first (`docs/notes/probes/probe_netlink_peek.c` over a
`RTM_GETLINK` dump; `docs/notes/probes/probe_packet_peek.c` inside
`unshare(CLONE_NEWUSER|CLONE_NEWNET)` with `lo` up and one frame the socket sends itself): a
peek answers the front's length and leaves it, `MSG_TRUNC` makes the return the message's own
length (3020 through 8 bytes on netlink, 16 on one frame) while the copy stays short, a short
receive answers the room and consumes, `msg_flags` reports the cut unasked, and a zero-length
room answers 0 - consuming without the peek and leaving the message with it. Served by
`rtnl::peek` + `recv_blocking(handle, look)`, `link::Frames::peek` with
`PacketSock::try_peek`/`peek_blocking`, and `uevent::peek`, with each of the five doors reading
the flag word. Pin: `t-netlink`'s 14 new claims, `t-uevent`'s 5, `t-dhcp`'s 4 (external group,
both packet doors, green there at `pass=199 fail=0`) and one `mpos-link` unit test; the
counterfactual (every `MSG_TRUNC` return put back to the copy's length, the peeks kept) is
x86_64 `pass=190 fail=2` - `t-netlink` and `t-uevent` red at the two length claims by name.
Putting the netlink/uevent peek back makes the same tests park on a queue the old take had
already drained, so that arm was observed and stopped rather than counted. Gate: x86_64
`pass=192 fail=0`, aarch64 `pass=191 fail=0`, `mpos-kunit` 32/0 on both. Named: the **vsock** family, measured in the same pass
(`probe_vsock_recv.c` over `VMADDR_CID_LOCAL`, after `modprobe vsock_loopback`):
Linux serves its peek, ignores its `MSG_TRUNC` (4 of 10 answers 4 and consumes the four), uses
the whole iovec chain (4+4+2 answers 10) and answers 0 for a zero-length room without taking
anything - and serving the peek needs a look at the device seam, which the crate's private ring
does not offer, with no vsock peer on the sweep machine to pin it against.

 byte channel, so the
one type whose description is "message boundaries over a stream" carried a byte stream for
exactly the connections that had a name (a `socketpair` half already carried messages).
Measured whole on a current host first (`probe_unix_seqpacket.c/probe_unix_seqpacket2.c/probe_unix_seqpacket3.c`, Linux 7.2.11):
3 then 5 bytes read back as 3 then 5, a 4+4+2 `sendmsg` chain is one message of 10, a short read
discards the rest of that message, `MSG_TRUNC` returns the message's own length while `MSG_PEEK`
leaves it, a zero-length send is a message while `read(fd, buf, 0)` is a no-op,
`recvfrom`/`recvmsg` with a zero-length room consume, `SCM_RIGHTS` rides the message (a peek
installs its own set and the take a second, distinct one), and a path-name type mismatch is
`EPROTOTYPE` (an abstract name answers `ECONNREFUSED` from its type-keyed lookup). Served by a
`Pending` queue that holds either a stream end or an already-paired message socket,
`connect_messages`, the existing `recvq` machinery, `Dgram`'s own `fds`, and `read_at`'s
zero-length no-op. Pin: `t-unix-seqpacket`, 58 claims, green on a host first; `t-unix-dgram`'s
claim now says "listens" rather than "is served as a stream". Gate: x86_64 `pass=193 fail=0`,
aarch64 `pass=192 fail=0`, `mpos-kunit` 32/0 on both. Named at landing and served by item 79:
`sendto` naming a destination on an already-connected seqpacket socket answered `EISCONN` where
Linux sends to the peer.

ring one sentence. Both
message families answered `EISCONN` to any named send on a connected socket. Measured whole on a
current host first (`probe_unix_sendto_connected.c/probe_unix_sendto_connected2.c`,
`probe_unix_sendto_family_only.c`, `probe_unix_sendto_long_name.c`, Linux 7.2.11): a connected
**seqpacket** socket sends to its peer whatever the name says — the listener's own name, another
live socket, a dead path, a dead abstract name, a stream listener, a family-only `sockaddr_un`
and an `addrlen` of 110 or 128 all send, because Linux clears `msg_name` before the shared
datagram send looks at it (a bad pointer is still `EFAULT`, and >128 still `EINVAL`, from the
syscall layer's copy) — while a connected **datagram** socket resolves and validates the name
exactly as an unconnected one does: another live socket receives, a dead path is `ENOENT`, a dead
abstract name and a regular file are `ECONNREFUSED`, a stream listener is `EPROTOTYPE`, a
family-only address is `EINVAL`, and the pinned peer only decides a send with no name. A stream
pair keeps `EISCONN`. Served by `UnixSock::ignores_send_address` (connected seqpacket only), a
`copy_send_address` that performs the copy bounds/readability check without interpreting the
bytes, and `send_dgram`'s two branches. Pins: `t-unix-seqpacket` 58 -> 66 claims (the three
ignored destinations, the 129-byte `EINVAL` and the empty queue) and six new claims in
`t-unix-dgram` (its `EISCONN` divergence claim gone), both green on a host first. Gate:
x86_64 `pass=193 fail=0`; aarch64 `pass=192 fail=0`; `mpos-kunit` 32/0 on both. Counterfactual (the
old rule restored): `t-unix-dgram`'s first named-send claim is `EISCONN` and the blocking read
behind it parks, so that arm was stopped rather than counted. Named: an unconnected (or
listening) seqpacket socket's named send is `ENOTCONN` on Linux; the family's message doors are
not reached by one here, so its answer is unchanged.

socket without a
message queue, so a path naming a stream or sequenced-packet listener looked like a dead name.
Measured whole on a current host first (`probe_unix_dgram_wrongtype.c`, Linux 7.2.11):
a **path** naming a live socket of another type is `EPROTOTYPE` (91) for `sendto` and `connect`,
stream or seqpacket listener, connected sender or not; an **abstract** name of another type is
`ECONNREFUSED` (111) in every shape, because that table is keyed by the socket's type and the
lookup misses before any comparison. Served by `send_dgram`'s path branch (type compared after
the liveness upgrade) and `connect_to`'s datagram arm (`WrongType` instead of `Refused`). Pin:
`t-unix-dgram`, 49 -> 57 claims (two divergence claims become `EPROTOTYPE`, four new path/
abstract claims plus four setup claims), green on a host first. Gate: x86_64 `pass=193 fail=0`;
aarch64 `pass=192 fail=0`; `mpos-kunit` 32/0 on both. Counterfactual (old rule restored): x86_64
`pass=192 fail=1`, exactly the four path claims red with `ECONNREFUSED` (111) where the pin wants
`EPROTOTYPE` (91), abstract half green, sweep completes.

Measured whole on a current host first
(`probe_unix_seqpacket_unconnected.c/probe_unix_seqpacket_unconnected_msg.c`, Linux 7.2.11, unconnected and
bound+listening alike): `write`, `sendto` with no name, and `sendto` naming a live same-type
listener, a dead path, a regular file, a family-only address or a live abstract name all answer
`ENOTCONN` (107) - the name is not looked at, and a NULL pointer with a length is still "no
name"; `sendto` still refuses 129 bytes (`EINVAL`) and a bad pointer (`EFAULT`); `sendmsg`
imports the header, name bytes, iovec array and control buffer (`EFAULT`), without bounding
`msg_namelen` to 128 and without reading the iovec data, so a bad iovec base is `ENOTCONN`.
Served by `UnixSock::unconnected_seqpacket` and a branch in each message door. Pin:
`t-unix-seqpacket`, 69 -> 88 host-run claims, green on a host first. Gate: x86_64 `pass=193
fail=0`; aarch64 `pass=192 fail=0`; `mpos-kunit` 32/0 on both. Counterfactual (branch removed):
`pass=192 fail=1`, exactly the 17 message-door claims red with `ENOTSOCK` (88), `write` still
green, sweep completes.

ular file, every directory
below a mountpoint and every `/proc/<pid>` file reported the root filesystem while `statfs(2)` on
the same path reported the mount that serves it. Two doors, one file, two answers, and `df` read a
mount's free space as the root's. Measured whole on a current host first
(`docs/notes/probes/probe_fstatfs.c`, Linux 7.2.11): Linux asks the vfsmount the open took, so `/` and
`/etc/hostname` both answer the machine's ext4, `/proc` and `/proc/self/status` both answer procfs,
`/dev/shm` and a file written into it both answer tmpfs, and `fstatfs(fd)` equals `statfs(path)` in
every row. The door now keys on the device number the open recorded (`File::dev`, the record
`fstat`'s `st_dev` already answered from, which is why *that* field agreed between the two doors
while nothing else did), and `MountTable::point_of_dev` walks `mount_points` - the table
`serving_point` reads forward - taking the deepest record carrying it, so the reverse lookup is the
forward one's mirror rather than a second rule that can drift from it. Pin: `t-statfs`, 24 -> 26
claims green on the host first and byte-identical on both machines; counterfactual (the inode-based
body restored) is `pass=204 fail=1` with exactly those claims red and everything else green. The
first draft's `/tmp`-shaped claims were **dropped rather than kept**: the first machine mounts a
ramfs at `/tmp` over a ramfs root, so they were green with the fix reverted too - a claim answered
alike either way is not evidence, and what replaced them compares the mountpoint's descriptor with
the one for a file inside it, which catches the old answer on either machine.

ough `statfs(2)` had nothing to
compare, and `f_fsid` is the field Linux's own man page offers for exactly that. This kernel wrote
zeros. Measured whole on a current host first (`docs/notes/probes/probe_fsid.c`, Linux 7.2.11):
`sizeof(struct statfs)` 120, `f_fsid` at 56, every row non-zero, `fstatfs(fd) == statfs(path)`
throughout - and the values split two ways, which is the whole constraint: `/proc` answers `0x18`,
**exactly its own `st_dev`** through Linux's `new_encode_dev`, while `/`, `/sys` and `/tmp` answer
UUID hashes that differ per machine and per boot. So the item pins the structure (non-zero, shared
by every name one instance serves, different between two live mounts) and says plainly that it does
not pin a value. The landing gives the field one source rather than a second identity beside
`st_dev`: `abi::encode_fsid` spells `new_encode_dev` (checked against a C program first), and both
doors feed it the device number they already report - `File::dev` for `fstatfs`, `dev_of_path` for
`statfs` - so the field and `st_dev` cannot disagree about which filesystem answered. Pin:
`t-statfs`, 26 -> 36 claims, green on the host first and byte-identical on both machines; the new
ones read a caller-owned 120-byte buffer by offset because neither wrapper exposes the field.
Counterfactual (the field cleared again) reddened the `write_statfs` host unit test first, then
`pass=204 fail=1` with exactly the three non-zero/different claims red - the two *equality* claims
stay green against zeros by construction, and are kept for the half-fix they do catch, not claimed
as the discriminating ones.

Measured whole on a current host first  
(`docs/notes/probes/probe_sockbuf.c`, Linux 7.2.11): `setsockopt` stores **twice** the ask and  
`getsockopt` reports it (2304 -> 4608, 10000 -> 20000, 100000 -> 200000), each option has its  
own floor applied to the doubled figure (`SO_SNDBUF` 4608, `SO_RCVBUF` 2304 - asking 2048 for  
the receive side reads 4096, the doubling again above half the floor), the ceiling is the  
sysctl maximum applied to the *ask* (ten million reads back twice four mebibytes), and a  
negative ask is not an error but "as much as allowed" (`-1` answers 0 and reads 8388608). A  
fresh socket reports its family's own default - 212992 for both datagram options, 16384 and  
131072 for a stream. The governing half is measured too, with the dead-neighbour fill: 1400-  
byte datagrams stop after 2 at the floor, 4 at 9216, 9 at 20000 and 57 at 131072, while a  
5600-byte datagram is accepted into a socket reading 4608 - so the buffer bounds the queue and  
is not the datagram line. `net::sock_buffer_size` is the rule, `udp_send` asks it before the  
enqueue and `udp_room_for` asks it again (the park's predicate and the refusal must be one  
question), the datagram ring rose from 4 KiB to 16 KiB and from four packet slots to sixteen so  
that the buffer can be the smaller number, and the grace for an empty queue is Linux's. Pins:  
`t-sockbuf` (a new program, 12 claims, green on a host and on both machines) and `t-udpblock`'s  
fill, which now stops where the buffer's number says. Named at the time: `SO_RCVBUF` is a number  
and not a window (the receive ring is a fixed 16 KiB - a stream's became its window in item 98,  
a datagram's is still fixed), the datagram-too-big line was the ring's rather than 65507 at  
the time (closed since: item 134 makes it 65507 and the link's MTU the second line, while  
IP fragmentation stays a named gap), and a floor buffer admits three here against Linux's two (payload  
accounting against skb truesize).

current host first  
(`docs/notes/probes/probe_tty_notty.c`, six scenarios, each in a session of its own): a session leader's  
call gives up the **session's** terminal - its foreground group hears a `SIGCONT` and a `SIGHUP`  
(in that order, and again with the group already in front so no `TIOCSPGRP` could have sent the  
`SIGCONT`), the caller itself hears nothing when it is not in that group, the terminal keeps no  
foreground, `/dev/tty` is `ENXIO` for every task that still named it, a second call is `ENOTTY`,  
and the pair is **not** hung up (a `read` answers `EAGAIN`, a `write` lands) - while any other  
member's call is `0` too and clears only its own record, leaving the leader's `/dev/tty` opening  
and the terminal still naming the session's group. A descriptor that is not the held terminal is  
`ENOTTY`: the master end of the pair (a different terminal from the one `TIOCSCTTY` bound), a  
process with no controlling terminal, and a leader that never claimed one. The arm is `0x5422`,  
`sched::release_controlling_tty` does the writing (session-wide for the leader, caller-only  
otherwise), and `signal::SIGHUP` joins the vocabulary. Pin: `t-pty`'s fourth section, 18 claims  
(67 printed in the file, was 49); counterfactually six of them go red by name and the two  
refusal rows stay green.

 a session leader makes the tty its  
controlling terminal (`__proc_set_tty`) or by `TIOCSPGRP` from that session, and never by a read —  
while this kernel answered with the reader: `Tty::read` recorded the reading task's group as the  
terminal's foreground, so a program that read a tty it never claimed *became* its owner (the typed  
`SIGINT`/`SIGQUIT`/`SIGTSTP` and the resize `SIGWINCH` reached it, and `tcgetpgrp` named it), and  
a pair no session held answered `0` and accepted any group from anyone. Measured whole on a current  
host first (`docs/notes/probes/probe_tty_fg.c`, `probe_tty_fg2.c`, Linux 7.2.11, every scenario in a  
session of its own): a pair nobody holds answers `ENOTTY` on the *slave* and `0` on its *master*  
(Linux asks the controlling-terminal question of the slave end only, which is what lets a  
supervisor holding only the master learn whether it may do job control), `TIOCSPGRP` is `ENOTTY`  
there and from any process in another session, and from the owning session the refusals are ordered  
and distinguishable — `EFAULT` for a bad pointer, `EINVAL` for a negative number, `ESRCH` for one  
that names no process, `EPERM` for a group in another session, with the group it would not take  
left where it was. Reading is not claiming: a process in another session reads the slave and the  
answer does not move. Two shapes stay named rather than built, both measured: a background group  
that tries to change the terminal is `ENOTTY` when its group is orphaned and served when `SIGTTOU`  
is ignored (this kernel sends no terminal-generated `SIGTTOU`), and a background *read* of the  
terminal's own session is `SIGTTIN`'s business. `t-pty` gains 17 claims (54 in the file, was 37),  
all green on a current host first; the counterfactual puts back the two old halves and turns  
exactly nine of them red, including the reader's.

; with no timeout it waits for ever).  
It mattered because musl builds `pause()` as exactly that call on aarch64 - Linux has no `pause`  
number there - so a program idling in `pause()` returned immediately and spun. Found by item 54's  
fixture, whose parked child exited at once on the second machine while every `Rss` in its file  
read zero.

 a pointer the kernel cannot write to can  
see. Linux collects (or refuses) first, copies the rusage when it has an event to report, and writes  
the six-word `siginfo_t` last on every path — so a bad pointer costs the caller its `EFAULT`  
*after* the child is gone, a refusal still writes the record (six zeros, and nothing else: the pad  
at 12 and every byte from 28 on stay the caller's), and the record's own `EFAULT` outranks `EINVAL`  
and `ECHILD`. This door cleared 128 bytes up front and refused before the wait, which is exactly the  
two divergences the entry named — a zeroed record where Linux leaves the caller's bytes, and a child  
still uncollected. The handler is now a collector that touches no pointer plus two writers in  
Linux's order; the record is written word by word (a record whose tail is unmapped is still served,  
and one whose word straddles the boundary stops there with the words before it written), and the  
rusage goes through the page-by-page copy that is `copy_to_user`, so a straddling one leaves its  
head written. That door's `*status` was already in this order, and the `wait4` four-byte word it left  
named in `docs/uapi/` §5.2 was measured rather than assumed (`docs/uapi/` §5.1 item 53, landed  
2026-10-18): Linux's `put_user` there is **atomic** — a word that straddles the page end is `EFAULT`  
with not one byte written, where the record beside it is the range copy that leaves its head behind —  
so this door's whole-word check followed by one store was already the right shape and no kernel code  
moved. The fourteen shapes are claims in `t-wait4` now (33 new, 84 in the file), which is what keeps  
a later "just copy four bytes" from landing quietly.

 one born to report nothing or something else  
are two kinds, and `wait4`/`waitid` only answer about the kind the option word admits (`__WCLONE` the  
clone kind alone, `__WALL` both, neither the non-clone kind alone). This kernel accepted the bit and  
reported every child, so a clone child was a child Linux says the caller does not have. The byte now  
survives on the task (and on the retired record, for the wildcard wait), and `sched::ChildKind` rides  
in the one eligibility rule every scan asks, so the seven places that look for "my children" cannot  
disagree. `fork`/`vfork` are `clone(SIGCHLD)` and unchanged, which is why every existing wait answers  
as it did. The narrowing is `ECHILD` — not `WNOHANG`'s 0 and not a park — so the blocking shape is  
pinned too. One thing stays named in `docs/uapi/` §5.2 — `__WNOTHREAD` is still
accepted-and-ignored — and the byte's *delivery* half, item 50's other end, **landed 2026-10-18**
(`docs/uapi/` §5.1 item 59): a child's death now carries the signal its `clone` byte named rather
than a constant `SIGCHLD`. The pin also caught a bug beside it: both doors read `options` as a  
whole register, where Linux declares it an `int` — so a C caller's `__WCLONE` (bit 31, sign-extended)  
was `EINVAL`, and the word is narrowed to 32 bits now.

`'s child reports `SIGCHLD`, a  
`clone(SIGTERM)` child reports a `SIGTERM` with the child's pid, real uid and exit code, and a  
`clone(0)` child reports **nothing**, where this kernel raised `SIGCHLD` through every door. Measured  
whole on a current host first (`docs/notes/probes/probe_exitsig.c`, Linux 7.2.11, one scenario per  
disposition, the byte the only variable): the delivery predicate is not what either half of it  
suggests — `SIG_IGN` **drops** a non-`SIGCHLD` byte even when blocked (the one place "a blocked  
signal is never ignored" does not hold) while a blocked `SIGCHLD` is queued, and the set of exit  
signals Linux ignores by default is exactly `sig_kernel_ignore` (`{SIGCHLD, SIGURG, SIGWINCH}`), so  
a `clone(SIGURG)` death is dropped at `SIG_DFL` unblocked while a `clone(SIGTERM)` death at `SIG_DFL`  
unblocked **kills** the parent — and `SIGCONT` is *not* in it, which only its own probe can show (a  
`clone(SIGCONT)` child's death resumes a **stopped** parent; `probe_exitsig_cont.c`). Served by  
`sched::notify_parent_of_death` (the rule and the measurement) beside `signal::ignored_by_default`;  
pinned by the new program `t-clone-exit` (41 claims now — 29 here, plus item 63's twelve — green on  
a host first, byte-identical on both machines). The wake in the death path is unconditional and stays  
so — a parent parked in `wait4(__WCLONE)` for a `clone(0)` child is woken by nothing else. The  
residual this paragraph used to name is closed: **the record's own byte as a *report* landed  
2026-10-19** (`docs/uapi/` §5.1 item 63) — `/proc/<pid>/stat`'s field 38 carries the task's own  
byte, and `-1` for a thread.

Measured whole on a current host first (`docs/notes/probes/probe_inotify_access.c`, Linux 7.2.11),  
one `IN_ACCESS` per successful read-family or copy call that moved bytes — `read`/`pread`/a  
two-iovec `readv` (one, not per iovec)/`sendfile`/`copy_file_range`/file→pipe `splice` — with  
nothing for a read at EOF, a zero-length read, a failed read, a directory read, or an `mmap` page  
fault, and `IN_MODIFY` (no `IN_ACCESS`) for the pipe→file `splice`. The owner is the syscall layer  
(`syscall::linux::fs::file::notice_access`, one helper the three read doors and the three copy doors  
ask) over `vfs::inotify::emit_access`; pinned by `t-inotify`'s 22 new claims (24 → 46, byte-identical  
on both machines) beside the host unit test. The shape it named as still open — a write made by  
`copy_file_range`/`splice` invisible to `IN_MODIFY` — is closed by item 61 below.

 below the `File::write` chokepoint that  
reports, so a watcher on the destination heard nothing — and the `File::write` comment claiming every  
copy door reached it "so the event is said once" was false for two of them. Measured whole on a  
current host first (`docs/notes/probes/probe_inotify_modify.c`, Linux 7.2.11): one `IN_MODIFY` per call,  
however many pieces carried it — a two-iovec `writev`/`pwritev`/`pwritev2` reports one (not per  
iovec), a 10 KB `sendfile` (three chunks) one, a 10 KB `copy_file_range` one on the destination while  
its source reports none, and a pipe→file `splice` one. The fix is a `write_quiet` on `File`  
(`remove_privs` still runs, only the report is held) the vectored and copy doors write their call  
through, each saying the one event itself from the syscall layer's `notice_modify(fd)`, the mirror of  
`notice_access` (`handle_writev`, its body moved to `writev_inner`, plus `handle_sendfile`,  
`handle_copy_file_range`, `handle_splice` when the output is not a pipe). Pinned by `t-inotify`'s 21  
new claims (46 → 67, byte-identical on both machines) beside the host unit test. The module's other  
departures (`IN_UNMOUNT`, a watched directory's `IN_MOVE_SELF`, and - since item 267 - a watched  
regular file not surviving a rename) stay named in `docs/uapi/` §5.2.

o `numastat -p`, `numactl` and  
every reader that wants a total rather than a walk found no file. Measured whole on a current host  
first (`probe_numamaps*.c`, `probe_rollup.c`, Linux 7.2.11, one node), with two probes'  
worth of care about the fixture: **`/tmp` is tmpfs here**, so a "file" mapping made there is a shmem  
mapping whose folios are dirty from the moment the probe wrote them (a read-only mapping reported  
`dirty=4`), and **adjacent anonymous mappings merge**, so two shapes became one VMA and one of them  
looked absent — every shape is fenced by `PROT_NONE` pages now. `numa_maps` is one line per mapping  
in `maps`' order (the gate VMA excepted, and that is Linux's own: `[vsyscall]` is not a VMA of the  
address space): the **start alone, with no `-end`**, the policy — `default`, since `set_mempolicy`  
is not served — and then the name, which is `file=<path>` (a space `\\040`, a tab `\\011`), `heap`,  
`stack`, or nothing at all for a name that is not a path. A range with no resident page prints the  
policy and **no number at all**, not `N0=0`. `smaps_rollup` is one record for the whole address  
space: a header that is the **bounds** of the space — `<first start>-<last end> ---p 00000000  
00:00 0`, `[rollup]` in the same column 73 a `maps` line names its mapping — then twenty-two field  
lines, which is `smaps`' twenty-five less the three per-mapping sizes and the three per-mapping  
flags, plus `Pss_Anon`/`Pss_File`/`Pss_Shmem`. Its numbers are the sums of `smaps`' (`Rss` exactly,  
2096 and 2096; `Pss` not — 278 against 281, because each record's is rounded before it is added).  
Both renderers sit over the records `maps` already gathers and `resident_lines` is the one place  
the residency is counted, so the three files cannot disagree. Pins: `t-numamaps`, a new program, 20  
claims, and `t-smaps`' ten more (33 → 43) — all green on a current host first and byte-identical on  
both machines; the counterfactual (the two nodes unregistered) turns sixteen of them red by name.  
Named rather than approximated: `mapped=` and `mapmax=` are absent (no mapcount, the fact `Pss`  
already names), the `stack` word is absent (this kernel names the heap only), a read-only  
object-backed range says `dirty=N` where Linux says `mapped=N` (no dirty bit), and `Pss_Shmem` is  
zero (a `memfd`'s pages are an object's here). One divergence runs the other way and is worth its  
own sentence: **reading an anonymous page gathers nothing on Linux** — the read fault is satisfied  
with the shared zero page — where this kernel materialises a frame and reports it.

clone` byte's ladder. Linux stores the byte  
`clone` carried on the task, rewrites it to **`-1`** for a task created with `CLONE_THREAD` (a thread  
never notifies anyone of its death), and prints what it stored — so the field is a *signed* word  
carrying a number no signal byte can. Measured whole on a current host first  
(`docs/notes/probes/probe_exit_signal_field.c`, Linux 7.2.11), the byte the only variable: a `fork`'s child  
`17`, a raw `clone(0)` child `0`, a `clone(SIGTERM)` child `15`, a **thread** `-1` (the same answer  
its `task/<tid>` spelling and, on Linux, the tid's own `/proc/<tid>/stat` give), the *leader* of a  
threaded process its own `17`, and a **zombie** keeps the byte it died with. This kernel answered the  
constant `17` through every record, so a supervisor reading a `clone(0)` child's record or a thread's  
was told a `SIGCHLD` no death of theirs would ever deliver. The report is *derived* rather than read  
off the stored byte, because this kernel's threads deliberately store `SIGCHLD` (the one place a  
thread does leave a record is its group's `Retired`, and a default `wait` that named that slot must  
not read it as a "clone" child's) — so `vfs::procfs::exit_signal_field(byte, is_thread)` is the rule  
and `sched::TaskSnapshot` carries the byte: one field, one predicate, one rendering. The file is  
`stat` and not `status`: the two paragraphs that named this said "`/proc/<pid>/status`'s  
`exit_signal` line", and Linux's `status` has **no such line at all** (measured in the same run),  
which is corrected here and in `docs/uapi/`. Pin: `t-clone-exit`'s 12 new claims (29 → 41 — each  
record read from a **live** child, the leader's control, the thread's `-1`, and the zombie's  
state-and-byte pair) plus the host unit test  
`a_tasks_exit_signal_field_is_its_byte_or_minus_one_for_a_thread`, which needs no machine under it.  
The named shape this paragraph used to carry — a thread has no `/proc/<tid>` directory — is served  
now, by item 64 below.

*'s (`pid_exists` asked `snapshot(pid).pid ==  
pid`), so `/proc/<tid>` was `ENOENT` and a thread's record was reachable through  
`<pid>/task/<tid>/stat` alone. The question §5.2 said to settle first — which of the two names a  
*program* uses — is measured, on a current host under `strace` (`docs/notes/probes/probe_tid_dir.c`, Linux  
7.2.11): `ps -eLf` walks the group, with **306** opens of the *relative* name `task` beside not one  
absolute `/proc/<pid>/task/<tid>` path, while `gdb -p <tid>` opens **`/proc/<tid>/status`** outright —  
so the `task/` spelling is `procps`'s and the tid's own is a debugger's. Measured whole in the same  
probe, a live thread of a live group: the tid's directory carries the **process** file set — its names  
are the leader's exactly, 54 against 54 — where the `task/` spelling is the narrower *thread* set  
(47: `children` in, eight process-only names out), which is Linux's own  
`base_stuff`/`tid_base_stuff` split; `readdir /proc` still lists no tid; `stat`'s field 1 is the tid  
and field 38 `-1`, where the leader's record says the pid and its own byte; `status` is the pair  
(`Tgid` the group, `Pid`/`NSpid` the thread); and the *task's own* structures are what the tid's  
directory reads — a thread that `unshare(CLONE_FS)`s and `chdir`s reports its own `cwd` there while  
its leader keeps the group's, and one that `unshare(CLONE_FILES)`s lists its new descriptor under  
`/proc/<tid>/fd` alone, which is the half a leader-shaped answer gets wrong. A lookup also has to be  
Linux's gate rather than merely a wider one, so the measurement came with a clause: a task is  
unhooked from the namespace it was numbered in **at its exit** unless it leads its group  
(`__unhash_process`), so a dead thread is out of `/proc/<pid>/task` and its tid names nothing —  
`vfs::procfs::tid_has_a_directory`, one clause, asked at the two funnels that *name* a task  
(`process_dir` and `thread_ids`), because this kernel's table holds a dead thread's *slot* until the  
slot is reused. Pin: **`t-tid-dir`**, a new program, **26 claims**, green on a current host first  
(26 of 26, five identical runs) and byte-identical on both machines, plus `t-clone-exit`'s one more  
(41 → 42 — item 63's `-1` is now read through *both* spellings) and the host unit test  
`a_dead_threads_tid_names_nothing_and_a_zombie_leaders_does`. Gate: x86_64 `pass=188 fail=0 (188  
built)`, aarch64 `pass=187 fail=0`, `mpos-kunit 32 passed, 0 failed` on both. Counterfactual (the  
lookup back to `pid_exists`, the filter dropped): stage 1 untouched at 578, the sweep  
`pass=186 fail=2 (188 built)` with 18 red claims by name, and the one that stays green either way is  
the tid-names-nothing claim — it is the *live* readings that carry the item. One thing stays named in  
`docs/uapi/` §5.2: `children` is the *task's* child list on Linux and the process's here, measured —  
a child forked by a non-leader thread appears under that thread's `task/<tid>/children` alone.

d>/children` and `/proc/<tid>/children` are  
both `ENOENT` even for a task that has children, because the name is the thread set's alone — and it  
lists the children **that task** forked, where this kernel answered the process's through every tid's  
file. The same probe settled the link's other half, which no entry had measured: a child forked by a  
non-leader thread is named to its **group** — `status`'s `PPid`, `stat`'s field 4 and `getppid` all  
read the group's number (`docs/notes/probes/probe_children_owner.c`, Linux 7.2.11) — where this kernel named  
the forking thread's tid. `vfs::procfs::child_slots` is the rule (keyed on the link, leaders only, a  
corpse included until the reap), `children_of` writes Linux's own bytes (`<pid> ` per child, a  
zero-byte file for none) and asks the *task's* directory clause as its gate, which retired  
`pid_exists`, `sched::TaskSnapshot` carries the link beside a `ppid` that is now the parent's group,  
and `getppid` asks the new `sched::parent_group_of`. The fixture itself then found **two kernel  
defects**, both fixed here and both Linux's answer: `fork` from a non-leader thread answered  
`ENOMEM` (it asked the calling task's `space`, which a thread does not own — the group's is the  
leader's slot), and a reaped child lingered in the table until the next scheduler `reap()`, where  
Linux's `release_task` runs inside `do_wait`. Pin: `t-tid-dir`'s **11 new claims** (26 → 37),  
green on a current host first (37 of 37, three runs), plus the host unit test  
`a_children_file_lists_the_children_the_task_itself_forked` (the gate figures are §15.84's). One  
thing stayed named in `docs/uapi/` §5.2: a **thread's** own parent — this kernel's thread carried  
no link at all (`parent: None`, so its three doors read `0`), where Linux gives it its group's  
parent (`CLONE_THREAD` implies `CLONE_PARENT` — measured, a thread reads the group's parent  
through all three doors). It landed the next day as item 66 (§15.85), with the behaviours a link  
change moves: a thread's death notifies nobody, a task's exit hands its children to an alive task  
of its group, and `wait` walks every thread of the caller's group.

 creator had said about the node.  
Measured whole on a current host first, the word now follows each node's own *shape* — which turns  
out to be Linux's rule on both trees (`proc_create` with no mode means `S_IRUGO`; `DEVICE_ATTR_RO`  
against `DEVICE_ATTR_RW`): a proc directory `0555`, a file nothing can write `0444`, one that can  
`0644`, `/proc/<pid>/environ` `0400` where its neighbour `cmdline` is `0444`, `/proc/<pid>/ns`  
`0511`, the live `/proc/bus/pci/<bus>/<dev>.<func>` window `0644`, `/proc/cmdline`'s `st_size` its  
own line's length, `/sys` itself `0555` while every directory under it is `0755`, a read-only  
attribute `0444` and a writable one (`uevent`, the door `udevadm trigger` writes) `0644`. Three  
things stay named in `docs/uapi/` §5.2: the read-only nodes Linux makes writable, the fact that a  
word here is a *report* rather than a gate (procfs polices nothing), and the three names whose  
*kind* is a directory here where Linux answers a link. The same pass' measurement turned up a fourth  
divergence of its own, now named in §5.2: the no-follow resolution splits the last name off its  
parent, so the final component's mount crossing never happens and `lstat("/proc")` answers the  
directory the mount covers.

 — measured one namespace at a time  
(a user-namespace root is served `chroot` and `unshare(CLONE_NEWNS)` and refused those four). Two  
scopes the one word cannot express stay named in §5.2 with their measurements, and both landed on  
2026-10-18: `setns`'s and `AF_PACKET`'s ask the *object's* namespace (§5.1 item 42, the paragraph  
below), and `CAP_DAC_OVERRIDE` asks the *file's* filesystem's —
**whose DAC half landed the same day** (`docs/uapi/` §5.1 item 39): the permission model's override  
is now Linux's two capabilities (`CAP_DAC_OVERRIDE` for a read and a write on a non-directory  
whatever its bits are, `CAP_DAC_READ_SEARCH` for a read on its own, execute only where some execute  
bit exists) asked of the file's namespace through `Credentials::capable`, which is where the two  
passes meet. **And the *owner-shaped* calls landed on 2026-10-18** (`docs/uapi/` §5.1 item 40):  
`chmod`, `chown` and the `utimes` family ask `inode_owner_or_capable` — the node's own uid, or  
`CAP_FOWNER` — rather than "is the caller root"; `CAP_CHOWN` is what a `chown` naming *another*  
owner asks, and naming the ids the node already holds is still a `chown` rather than a no-op;  
`CAP_FSETID`, not the uid `0`, is what stands in for being in a file's group when a `chmod` would  
keep the set-group-id bit; and the timestamps call turned out to be **two** questions, since write  
permission buys the "both clocks to now" form (`EACCES` when it is refused) and nothing buys an  
explicit pair (`EPERM`). The same pass measured what a `chown` does to the two set-id bits and  
found this kernel's rule wrong in the other direction: they go for **every** caller, capability or  
not — even a `chown` that names nothing at all, and even root holding the whole set — with two  
exceptions, a set-group-id that carries no group execute (a locking mark, not an authority) and a  
directory. **And the same capability's third door landed with it** (`docs/uapi/` §5.1 item 41): a  
**write** to a file costs it the set-uid and set-group-id bits — a write, a `truncate`, an  
`ftruncate` and an `open`'s `O_TRUNC` alike — and `CAP_FSETID` is the only thing that spares them,  
which is the reason a set-uid program cannot be handed over by being edited in place. Measured,  
three things belong to the rule rather than to the caller: a write that writes *nothing* costs  
nothing, owning the file buys nothing (a caller writing another user's world-writable file loses the  
bits too), and a set-group-id that carries no group execute is a mandatory locking mark that no door  
takes — the clause a `chown` honours and a `chmod` does not. Two shapes stayed named in §5.2 that  
night: `fallocate`'s resize and a write through a mapping. **The first of them closed the next day,  
and turned out to be wider than a resize** (`docs/uapi/` §5.1 item 52): `fallocate` is a write even  
when it writes no byte. Linux's `vfs_fallocate` ends **every** successful path in `file_modified`,  
so the set-id bits go and the clocks move for a `KEEP_SIZE` allocation and for a range already  
inside the file exactly as for a grow — measured with the `mtime` pinned to a known second first,  
on ext4 and tmpfs agreeing — while an immutable file refuses the call with `EPERM` before anything  
is allocated and an append-only one is served, which is `may_modify`'s question and not  
`may_alter`'s. This door reached the inode's `truncate` directly and passed none of it. One shape  
stays named: a write through a mapping, which Linux does not strip either.

Measured whole on a current host  
first**, in nine sections (`docs/notes/probes/probe_mountpoint_doors.c`, Linux 7.2.9): the reading and  
altering doors *cross* the mount — `lstat`, `stat`, `statx` with and without  
`AT_SYMLINK_NOFOLLOW`, `newfstatat`, `open`, `faccessat2`, `chmod`, `utimensat` — because the  
crossing is not what `LOOKUP_NOFOLLOW` turns off (the flag is about links, and a mount is stepped  
into whatever the flag says); a plain bind covers the crossing up, since a non-recursive bind clones  
no submounts, which is why the crossing has to come from the walk's own state; the make-or-remove  
doors answer `EBUSY` for the name (`rmdir`, `unlinkat(AT_REMOVEDIR)`, `rename`) and `EEXIST` for a  
make (`mkdir`, `mknod`, `symlink`); and the questions ahead of that refusal are ordered — the type  
pair first (`rename(file, mounted dir)` is `EISDIR`, `rename(mounted dir, file)` `ENOTDIR`), then the  
permission half, then the mount point, which is what an unprivileged caller in a `0555` directory  
holding a mount point reads as `EACCES` for all of `rmdir`, `unlink` and `rename`. What landed is  
one mode on the walk (`resolve_walk`'s `LastLink::Follow`/`NoFollow`, which the no-follow resolver  
now *is*) plus one question at the refusal (`is_mount_point`, a fact about the node rather than the  
view, asked last in `may_remove` and on either end of `renameat2`); the old parent-and-lookup body  
stays as `resolve_entry`, which is exactly what the three doors whose question is a *name* want.  
`t-mountpoint` is the new pin, 37 claims on both machines — it mounts its own tmpfs, so it needs no  
fixture from the boot — and `t-proc-modes` now claims `/proc` and `/sys` through both doors (20  
claims, was 18). Two findings stay named rather than served: a `rename` between a bind's own view  
and the outer tree is `EXDEV` on Linux and is still served here, and a *file* mount point — the only  
case where `unlink`'s half of the refusal is reachable — cannot exist in this kernel at all, because  
every mount it can make lands on a directory.

Measured whole on a current host first**  
(`docs/notes/probes/probe_proc_self_links.c`), and two of its questions are the ones a table cannot guess.  
The target text is the reader's number **in the pid namespace the procfs instance belongs to** — a  
process whose `getpid()` is 1 inside a fresh pid namespace still reads the outer number from the  
machine's `/proc`, and reads `1` from a `/proc` it mounts itself inside it. And the `st_size` follows  
how the name was *made* rather than what it answers: 0 for the two live targets (registered empty)  
and 11 for `/proc/mounts`, the length of `self/mounts`. The node was already here — `ProcLink`,  
whose `0777` mode and live target are this measurement's answer — so the landing is a `registered`  
length, a `fixed_link` helper, the two names built from `link(|| ...)` through the number this tree  
names the reader by, and the deletion of `MirrorDir` with its last two callers; every name reached  
*through* a link (`/proc/self/status`, `/proc/self/fd/N`, `/dev/stdin`) reaches the node it reached  
before. `t-proc-modes` gains 15 claims (35 in the file, was 20), `DT_LNK` in the listing included,  
and all of them pass on a current host first. One residual stays named: this tree's `/proc` names a  
task by the *reader's* pid namespace throughout, where Linux keys an instance to the namespace it  
was mounted for — the same answer for the container case, and different for a task reading a `/proc`  
mounted outside its own namespace.

 and the status beside it, and a death the  
parent never asked to be signalled for leaves nothing readable (measured on a host first, all four  
dispositions). One semantics stays named there: an **ignored** child is reaped by Linux and kept as a  
zombie here. Three more this paragraph used to name are closed: a record now carries the child's CPU  
in **`si_utime`/`si_stime`** (`docs/uapi/` §5.1 item 33, landed 2026-10-17 — `USER_HZ` ticks, through  
the descriptor, a handler's frame and `sigtimedwait`, while `waitid` carries none, which is Linux's  
own answer), a signalled death is  
now **`CLD_DUMPED` with `WCOREDUMP`** when the signal's default action dumps core *and the child was  
dumpable* (`docs/uapi/` §5.1 item 32, landed 2026-10-17) — a bit that follows the signal rather than  
a file written, which is what the measurement corrected in this kernel's own comment about it — and  
**`wait4`/`waitid` fill their `struct rusage`** (`docs/uapi/` §5.1 item 34, landed 2026-10-17): the  
child's CPU for every event they *report* — a death, a stop and a resume alike, and not for the  
`WNOHANG` "nothing yet" zero — with Linux's own order on a bad pointer (`wait4` writes `*status`  
first, `waitid` copies the record first), and the last residual of that family named rather than  
approximated in `docs/uapi/` §5.2 (the `waitid` record is cleared up front, so a bad `rusage` leaves  
zeros where Linux leaves the caller's bytes).

s own poll rather than a TX completion  
interrupt, and what the two earlier shapes got wrong was the *condition* (the metadata ring alone,  
which is true while the enqueue still refuses on the payload ring — a park that returns at once, and  
so spins). Measured whole on a current host first: with the buffer full behind a neighbour that never  
answers ARP, three datagrams go in and the fourth blocking send sleeps 3072-3098 ms and then returns  
it, where the non-blocking one is `EAGAIN` at once. Three things stay named: Linux's `EMSGSIZE` line  
is the maximum UDP datagram (65507), not the send buffer, so a datagram wider than `SO_SNDBUF` is  
taken there and refused here — the buffer-size item below answered that line (the ring is 64 KiB  
now and the size answer is 65507, item 134); the park is **bounded** at three seconds (the window Linux's own neighbour resolution  
takes), because smoltcp keeps a datagram its egress could not dispatch where Linux's device drops the  
frame and releases the charge, so an unbounded park would be a hang; and the ring's wraparound, which  
the condition cannot see and which clears as the buffer drains. The MTU story that program also caught  
is a test-side lesson, not a gap: it lives with §10.4's measurement.

 (`minflt`/`cminflt`) (§6.130)
- [x] **`/proc/<pid>/stat`'s `flags` is the task-state bitmask** — field 9 printed a literal `0` for (§6.112, §6.131)
- [x] **`sched_rr_get_interval`'s blocked child is a machine claim** — §6.131's gate reddened on
- [x] **`read`/`write` ask about the descriptor before the buffer** — `read(-1, bad_pointer, 8)` has two (§6.133)
- [x] **`/proc/<pid>/wchan` is the wait a task is in now** — the file did not exist. `stat` field 35 (§6.134, §6.135, §6.136)
- **Item 273 — `execve` loads its image outside the table lock, and before it tears the old one
  down** (2026-11-14). `cargo xtask run` died after `MPOS_SWITCH_ROOT_OK`: item 272's page-by-page
  read happens inside `with_table`, and a page of a file on a block device **parks** the task
  (§10.5) while it holds the one lock the scheduler needs — a ramfs root never parks, which is why
  every test and initramfs boot was green. Building the space before the lock is also Linux's
  order for a failed `execve` (the caller keeps its image). Three boots with their last serial line
  are the counterfactual, the middle one naming the read and not the loader. Gate
  `build/gate-execorder2.log` exit 0: stage 1 1320, x86_64 `pass=314`, aarch64 `pass=313`, kunit
  35/0 per arm; the sweep before it reddened two aarch64 boot cases that bounded the console's own
  queued bytes at eight (`c4a6443`, §15.102). (§6.155, item 273).

 (`k.c`: canaries
  survive, a page-ending slot is written), then the four-byte store, then six `t-posix` claims -
  canaries for both calls and the page-ending slot - green on both arms and red in exactly those
  three with the old store back. `setsid` measured too and correct. Chromium now reaches its own
  `CHECK` instead of a corrupted stack; the missing dbus and the node-less
  `/proc/sys/fs/inotify/max_user_watches` are separate items. Gate `build/gate-resid2.log` exit 0:
  stage 1 1320, x86_64 `pass=314`, aarch64 `pass=313`, kunit 35/0 per arm (§6.156, item 274).

 (`16384`/`128`/`8192`, Linux's defaults) with no door to read
  or raise them. Measured Linux first (`r.c`: `0644` and `EACCES`-at-open, the
  three `EINVAL` shapes, `0` legal, and both ceilings biting), then the constants became
  `AtomicUsize`-backed policy read by the three enforcement sites, and `/proc/sys/fs` grew the
  directory with a shared `sysctl_count` parse. Pinned by 14 claims in `t-inotify-limits` (host 6,
  guest 14) with a four-red counterfactual; the ceilings are counted whole-system (Linux counts them
  per user, which is the same figure with one user) and the pin's claim says "at most two taken" for
  that reason. Gate `build/gate-inolimits2.log` exit 0: stage 1 1322, x86_64 `pass=315`, aarch64
  `pass=314`, kunit 35/0 per arm (§3.30, item 275).
- **Item 276 — the PI futex trio is served** (`FUTEX_LOCK_PI`/`UNLOCK_PI`/`TRYLOCK_PI` = 6/7/8): the word carries its owner's tid with `FUTEX_WAITERS`/`FUTEX_OWNER_DIED`, a contended trylock answers `EAGAIN`, a dead owner's word is handed on with `FUTEX_OWNER_DIED`, and — the reason it was built — musl's `pthread_mutexattr_setprotocol(PTHREAD_PRIO_INHERIT)` no longer answers `ENOSYS`, which was the number that made pulseaudio abort chromium. Linux's answers measured first (`probe.c`); pin `t-pi-futex` (22 claims, both arms) + three host unit tests; counterfactual refuses the arms again and reddens 17. Priority inheritance is *not* acted on (the ready queues are kernel-internal bands) and `WAIT_REQUEUE_PI`/`CMP_REQUEUE_PI` remain `ENOSYS` — both named. Gate `build/gate-pifutex.log` exit 0: stage 1 1325, x86_64 `pass=316`, aarch64 `pass=315`, kunit 35/0 per arm. (§6.157, item 276)
- **Item 277 — `/sys/devices/system/cpu` serves the four CPU lists** (`online`/`present`/`possible`/`offline`, all `0444`): crashpad read `online` and got `ENOENT`, so chromium's crash handler gave up before it could report anything; the shape is Linux's CPU list, and the values are the scheduler's online mask rendered on every read (`SysLiveFile`) — they were the literal `0` while the machine ran four cores. Pins: the host unit test that installs a four-core registry, reads, re-installs two cores and reads again + `t-sysfs-cpu` + `t-cpu-view`. No `cpuN` directories, no hotplug — named. (§3.31, item 277)
- **Item 278 — a trap report names the trap it took**: six IDT entries (`#DE`,`#UD`,`#NP`,`#SS`,`#GP`,`#AC`) share `user_fault_or_die`, which reported the general-protection literal for all of them — so chromium's `0f 0b` (`ud2` in musl's `a_crash`) was logged as a protection fault, and two readings of that log chased a fault the machine never raised. The seam now takes the vector (`report_user_trap(vector, ip, sp, error)`) and `src/kernel_services.rs::trap_name` turns it into a word; the words are this kernel's own because `dmesg` is unreadable here without `CAP_SYSLOG`, which is said rather than glossed. Pin: the `kernel_services` boot suite (three cases — `#UD` is not `#GP`, the seven dispatched vectors pairwise distinct, an uninstalled vector still named); counterfactual restores the one-word table and reds two of the three (`30 passed, 8 failed` against the harness's own `32/6` baseline). (§6.158, item 278)
- **Item 279 — a synchronous x86_64 exception ends the process with its vector's own signal**: that same six-vector door sent `SIGSEGV` for everything, and the `#BP` gate was DPL 0, so a ring-3 `int3` raised `#GP(0x1a)` (whose index names vector 3 as the one it could not deliver). Measured Linux's `WTERMSIG` first (`int3`→`SIGTRAP` 5, `ud2`→`SIGILL` 4, div0→`SIGFPE` 8, `#AC`→`SIGBUS` 7, `#GP`/`#PF`→`SIGSEGV` 11); the map is host-compiled in `src/sched/signal.rs::signal_for_trap` behind a new `Kernel::signal_for_trap` seam, the breakpoint gate is Ring 3, and `enable_user_sse()` sets `CR0.AM` (QEMU TCG does not emulate alignment checking, so that claim is accelerator-tolerant and the host unit test pins the row). Pins: the map's host test + `t-trap-signal` (six forked children, `hlt`/null-store controls, `MPOS_ON_HOST=1` PASS), in `[aarch64] gaps` because that machine's `ESR`→signal decoding is a named gap; counterfactual reddens five claims and leaves the controls green. Trap-time handler delivery, aarch64's classes, and `siginfo_t`'s `si_addr`/`si_code` are named gaps. Gate `build/gate-trapsignal-final.log` exit 0: stage 1 1327, x86_64 `pass=318`, aarch64 `pass=316`, kunit 38/0 per arm. (§6.159, item 279)
- **Item 280 — a fault's `siginfo_t` carries `si_addr` and its own `si_code`**: three writers (x86_64's frame, aarch64's frame, `sigtimedwait`) spelled the union themselves, and every fault record was `SI_USER` with a pid where Linux puts the fault address. Measured Linux 7.2.14's 128-byte wire first (`wire.c`, `faultcodes.c`: `SEGV_MAPERR 1`, `SEGV_ACCERR 2`, `ILL_ILLOPN 2`, `FPE_INTDIV 1`, `BUS_ADRALN 1`, `SI_KERNEL 0x80`, `si_addr` at +16). One pure `hal::SignalInfo::to_wire()` now renders every record on both machines; `SigInfo::fault` + the host-compiled `fault_record` map sit behind the new `Kernel::send_fault_signal` seam, and the x86_64 `#PF`/six-exception doors queue the record. `SEGV_MAPERR` and `CLD_EXITED` sharing code 1 is why the discriminator is the record's origin. Pins: three boot kunit wire-image cases (both machines) + two host unit tests; counterfactuals red both layers (2 host tests; `si_addr is 0x580000004d, not 0x10`), files restored byte-identically, guest field reading `H sig=11 code=1 addr=0x10`. Handler-at-trap delivery (2/16 reliable) and aarch64's ESR map stay named gaps. Gate `build/gate-siginfo.log` exit 0: stage 1 1329, x86_64 `pass=318`, aarch64 `pass=316`, kunit 41/0 per arm. (§6.160, item 280)
- **Item 281 — a handled `#PF` enters its handler at the trap**: `x86-interrupt` hid the GPRs on `page_fault`, so a queued `SIGSEGV` waited for a PIT tick and only 2/16 children ever saw their handler (`docs/notes/` §6.160's gap). The port's second hand-written stub (`page_fault_stub`) pushes a `TrapRegs` block, consumes the error code with `rep movsq`, and `rust_page_fault` calls `deliver_at_trap(frame)` at the fault; a `PROT_NONE` page repaired by the handler resumes the same instruction with every register intact. Measured Linux's 16/16 + `mprotect`/resume shape first (`rel.c/resume.c/resume8.c`); pin `t-fault-at-trap` (8 forked children, live `r12` across the fault, `MPOS_ON_HOST=1` PASS), in `[aarch64] gaps`; counterfactual removing only the trap-time door → `good=2 died=6` `FAILED`, restored byte-identically. The other six exception vectors' GPR-preserving stubs and aarch64's ESR→signal map stay named gaps. Gate `build/gate-pfdeliver.log` exit 0: stage 1 1329, x86_64 `pass=319`, aarch64 `pass=316`, kunit 41/0 per arm. (§6.161, item 281)
- **Item 282 — a page fault's `si_code` asks the mapping, not the page table**: §6.160 derived `SEGV_ACCERR` from `PageFaultErrorCode::PROTECTION_VIOLATION`, which is a page-table fact, so a `PROT_NONE` read answered `SEGV_MAPERR` where Linux answers `SEGV_ACCERR` — the branch a handler takes to decide whether there is anything to repair (measured on Linux 7.2.14 across four fault classes: `PROT_NONE` read, `PROT_READ` write, NX fetch and read-only file write are all 2; never-mapped and mid-hole are 1). `send_fault_signal` lost its `protection: bool` (the machine layer cannot answer the question) and the kernel now asks `sched::vma_prot_at(addr).is_some()`, gated on `sched::in_task()` because that lookup panics with no tenant and the boot's own EL0 check faults without one. Pin `t-fault-sicode` (nine claims, `MAP_SHARED` page so a forked handler's finding reaches the parent, `MPOS_ON_HOST=1` PASS), in `[aarch64] gaps`; counterfactual both ways — `mapped = false` and a kernel rebuilt from HEAD each redden exactly the two `SEGV_ACCERR` claims, and the HEAD run showed the old rule got `PROT_READ`-write wrong too (an untouched anon page has no leaf at all). Gate `build/gate-sicode-v3.log` exit 0: stage 1 1330, x86_64 `pass=320`, aarch64 `pass=316`, kunit 41/0 per arm. The same gate's first run also found `t-aslr` drawing two samples from 2048 pages and calling a 1/2048 coincidence a proof, now six samples (§6.163). (§6.162, item 282)
- **Item 283 — the seven process-visible exception vectors enter a handler at the trap**: `#DE`/`#BP`/`#UD`/`#NP`/`#SS`/`#GP`/`#AC` were `x86-interrupt` handlers, which hide the general registers, so a queued `SIGTRAP`/`SIGILL`/`SIGFPE` waited for a PIT tick — and `fault_repeats` usually killed the task first (`div0` died 8/8 with its handler never entered). Measured Linux 7.2.14 first: `int3` delivers `SIGTRAP` with the saved `rip` *after* the instruction and `si_addr` 0; `ud2`/`idiv 0` deliver `SIGILL`/`SIGFPE` with the saved `rip` *of* it and `si_addr` = that `rip`. One shared `trap_common` body with seven tag-pushing entry labels now builds a `TrapRegs` and calls `rust_trap`, which queues the vector's record and then hands over through item 281's `deliver_at_trap`; the ring-0 halves report through `rust_trap_kernel` (named from the new `Kernel::trap_name` seam) and `rust_breakpoint_kernel` (the boot's own `int3` kunit still counts and returns). **The gate caught a real mistake**: the stub shifted three words on the ring-0 path, assuming a same-ring trap pushes no `SS:RSP`; the boot's clock suite died with `#GP(0x280)` (`0x280` = the saved `rflags` `0x283` masked) until a probe printed the raw block and showed all five words are pushed at every privilege level — one frame shape, one shift, recorded in the section. Pins: `t-trap-at-trap` (8 forked children per vector, `si_code`/`si_addr`/saved-rip/resume, `MPOS_ON_HOST=1` PASS), in `[aarch64] gaps`; `t-trap-signal`'s 17 claims still green; counterfactual restores the pre-item file → `good=1/0/0 of 8` and `FAILED`. Gate `build/gate-trapstub2.log` exit 0: stage 1 1330, x86_64 `pass=321`, aarch64 `pass=316`, kunit 41/0 per arm. (§6.164, item 283)
- **Item 284 — a fault's *class*, not a vector: aarch64 signs its EL0 faults and delivers them at the trap**: the second machine's `el0_sync` resolved what it could and then died on everything left with `die_of_fatal_signal(11)` — one hardcoded `SIGSEGV`, no `siginfo_t` record, no handler entry — and the seam could not have helped, because `Kernel::send_fault_signal` took an **x86_64 vector number** whose whole policy was `vector == 14`, so a class aarch64 names from `ESR_EL1` fell to `fault_record`'s `_` arm. The fix is a vocabulary rather than a translation: `mpos_vm::FaultKind { Divide, Breakpoint, InvalidOpcode, Page, Alignment, Other }` lives in the leaf crate because both halves of the seam must name it (`sched::signal` is host-compiled; `arch` cannot be reached from a leaf) — the same reason `MapFlags` is there — so the machine answers the *class* and the kernel keeps the ABI table. `el0_sync`'s three dying arms now queue the record and hand it over through §2.13's `deliver_at_trap` door via a new `deliver_or_die`, so a `SIGSEGV` handler runs **at the trap** on that machine: `EC_DATA_ABORT_EL0`/`EC_INSTR_ABORT_EL0` → SIGSEGV with `SEGV_ACCERR`/`SEGV_MAPERR` from the same `vma_prot_at` question x86_64 asks, `si_addr = FAR_EL1`; `EC_SYS64`'s unhandled register → SIGILL/`ILL_ILLOPN` with `si_addr` the instruction rather than the stale `FAR_EL1` a copy would have invented; anything else → `Other`. Pin `t-fault-sicode` lost all 19 `#[cfg(target_arch = "x86_64")]` items and now runs on both machines — and its **host leg runs on Linux for both instruction sets** (`cargo build --release --target aarch64-unknown-linux-musl` needs no gcc, only `rust-lld`; then `qemu-aarch64`), so the four claims are Linux's answers on x86_64 *and* aarch64. Counterfactual: the pre-item aarch64 file restored → `Error: self-test failed on: aarch64` with `FAIL: … the handler ran (not a default death)` on all four classes, i.e. **no handler ran at all**, then restored byte-identically and green again. Gate `build/gate-item284.log` exit 0: stage 1 1330, x86_64 `pass=321`, aarch64 `pass=317` (one more than the previous green — the newly-open pin), kunit 41/0 per arm. `t-fault-at-trap`/`t-trap-at-trap` stay in `[aarch64] gaps` by design (their subjects are the first machine's vectors; what aarch64 gained is the delivery, not the entry), `fault_repeats` still absent there, and `signalfd`/`PTRACE_GETSIGINFO` still drop `si_addr` — named. (§6.165, item 284)

 (`z.c/w.c/v.c/mat.c/n.c` on Linux
  7.2.14 — two `MAP_SHARED` mappings of one page are **not** aliased, no extent to run past at
  offset a thousand pages, `smaps` says `Anonymous: 4 kB` privately and `0 kB` shared, `maps` prints
  `/dev/zero` privately and `/dev/zero (deleted)` shared), which is the arm `MAP_ANONYMOUS` already
  takes. So the fix is a **third `Inode` question** beside `mappable()` and `frame_backed()` —
  `maps_as_anonymous()`, defaulted false, carried on `CharDevice` (Linux asks the driver through
  `f_op->mmap`), forwarded by `DevNode`, answered `true` by `ZeroDev` — routing that node into
  `map_anon_named` privately and the unnamed `Memfd` object the shared-anonymous arm builds.
  Deliberately not a `VmaKind` variant (the memory *is* `Anon`; a variant would touch 24 match
  sites). The same measurements found **the door had no descriptor-access check at all**:
  `O_WRONLY` is now `EACCES` for every prot including `PROT_NONE`, and a write prot on a
  non-writable descriptor under `MAP_SHARED` is `EACCES` while the same request privately is
  served — in Linux's measured order, `EINVAL` → descriptor access → the node's answer. Pin
  `t-dev-zero-mmap` (17 claims, host 17/17 + guest 17/17), with `/dev/null` still `ENODEV` both ways
  as the half a "map every char device" fix would break; counterfactual stashes the kernel half and
  reddens **all fifteen** `/dev/zero` claims (every one errno 19, the `EACCES` rows included) while
  the `/dev/null` pair stays green. The first gate was red on a **pre-existing pin**: `t-fbdev`
  opened `/dev/fb0` `O_RDONLY` and mapped it writable, which the host's own card refuses as root
  (`RDONLY + SHARED|RW = EACCES`) — fixed to `O_RDWR`, what a compositor does. Gate
  `build/gate-devzero2.log` `GATE_EXIT=0`: stage 1 1331, x86_64 322, aarch64 318, kunit 41/0. (§5.7,
  item 285)

 (``): the handler words are `[0..6] = 37 0 -2 0 1 0`, so the
  handle is byte 16 and the count byte 20 while byte 12 is padding; the flat
  `signalfd_siginfo` puts them elsewhere (24/32/44/48/72) — and the payload is one
  field seen twice (`ssi_int -559038737` beside `ssi_ptr 0x77441122deadbeef`).
  **`si_overrun` is live and `timer_getoverrun` is not the same number**: a 20 ms
  timer left unread for 500 ms delivered a record reading 24 while the door answered
  **0** at four asks along the way and 24 only after the read — Linux's `it_overrun`
  against `it_overrun_last`. `setitimer`'s expiry is `SI_KERNEL` (128), not
  `SI_TIMER`; a one-shot's count is 0; one pending record per timer, ever. So
  `SigInfo` gained `tid`/`overrun`, `SignalInfo::to_wire` chose the union arm by the
  record's class, `vfs::signalfd`'s writer became one host-testable `write_record`,
  `PosixTimer` split into `overrun` (the record's) and `last_overrun` (the door's),
  and the expiry scan's bump reached **both** classes — its first version skipped
  real-time signals, which is exactly the class musl's `SIGEV_THREAD` helper arms
  its timer with. Pin `t-sfd-timer-record` (54 claims, both machines) plus three host tests
  (host lib 818); counterfactual stashes the kernel half and the guest reddens **9**
  claims while the pin's restored tree answers `=== PASS`. The **guest** found two
  further defects the host could not: the timer arm of `to_wire` never wrote the
  `sigval` at byte 24 (a handler got a zero payload the signalfd door carried), and
  `last_overrun` was reset by the next expiry rather than at delivery. Gate
  `build/gate-item286b.log`: stage 1 1336, x86_64 `pass=323`, aarch64 `pass=319`
  (each one more than the previous green), kunit 41/0 per arm, clippy ratchet
  unchanged; the aarch64 arm ran separately because this sandbox's `/var/tmp`
  turned read-only and QEMU hardcodes it as the snapshot overlay's directory. Named: a deleted timer's
  queued record is still kept (a pre-existing, separately pinned divergence),
  `CLOCK_THREAD_CPUTIME_ID` timers stay `EOPNOTSUPP` here (closed the next item,
  288: the `Thread` clock carries the slot and generation and latches the final
  reading, `§6.168`), and the counters are reported
  nowhere else. (§6.166, item 286)

 (`pending=1` before and after the delete); a take then answers `EAGAIN`; a *blocking*
  `sigtimedwait` parks its whole timeout and only then answers `EAGAIN`; that failed
  dequeue is what drops the bit; unblocking runs no handler and does not end the task;
  a `signalfd` read is `EAGAIN`; a later `kill` of the same number is delivered normally;
  and deleting an unfired timer touches nothing (`del.c/del2.c/del3.c/
  del4.c`, Linux 7.3.4, both signal classes). This kernel did worse than "keeps the
  record": the handler **ran** for a timer that no longer existed, a `signalfd` handed
  back a full record naming it, and a task blocked in a syscall **died** of the number —
  and the pinned claim called that a divergence by design, which is the shape §3 rule 2
  forbids. The fix is a marker **on the record** (`SigInfo::freed`, keyed by the timer's
  handle so a second timer's record on the same number is not marked by mistake) plus one
  `record_is_freed(task, sig)` predicate asked by all three doors that could hand the
  signal over; `RtQueue::holds_freed` answers the real-time half. The fatal door was the
  third one found, by the guest dying of signal 38 in the probe's own cleanup. Pin
  `t-timer-create`'s divergence claim became three claims of Linux's answer with no
  `host_run` branch (green on both arms) plus host lib 819; the counterfactual reddens
  exactly `so a take of that number answers EAGAIN, not a record (got Ok(14))` while the
  other two stay green. Gate `build/gate-item287-x86.log` exit 0: stage 1 1337, x86_64
  `pass=323`, aarch64 `pass=319`, kunit 41/0 per arm, clippy ratchet unchanged. Named: two timers on one signal each deleted with a record queued
  leave one marker (the model's limit, not measured against Linux), the stale bit's window
  duration is unpinned, and a `SIGEV_THREAD_ID` expiry's marker lands on the named
  thread's record. (§6.167, item 287)

 Measured on Linux 7.3.4 (`
  {t,t2,t3,t4,disarm}.c`): the clock counts the **creating thread's** CPU (a creator
  burning ~60 ms fired a 30 ms repeating timer once, and the process's own `RUSAGE_SELF`
  is irrelevant to it); it **stops** when that thread exits (300 ms of *main-thread* CPU
  produced 0 further expiries); and Linux **disarms** the timer rather than freezing a
  reading — after `pthread_join`, `timer_gettime` succeeds with value *and* interval 0,
  `timer_getoverrun` is 0, `timer_settime` answers **`ESRCH`**, and `timer_delete` still
  answers 0. So `TimerClock` gained a `Thread` arm carrying the creating thread's slot
  **and generation** (a recycled slot must not read a stranger's CPU — the §5 trap this
  repository has paid for with `setpriority` and pidfds), an optional latched final
  reading; the rule itself is the `abi` leaf's pure `thread_clock_reading(live,
  latched)`, host-testable because the decisive case needs a thread to die.
  `latch_thread_clocks` runs from `exit` before the task is marked gone and disarms the
  timers whose clock it was; `timer_arm` answers a `TimerArm` enum so `EINVAL` and
  `ESRCH` stay distinct. Pin `t-timer-cpuclock` grew eight claims and **lost its
  `host_run` branch entirely** (every one is Linux's answer on both arms); host leaf test
  pins the four reading cases, including the one that must not be spelled as a zero.
  Counterfactual reddens exactly the refusal (`code: 95`), the rest gated behind it.
  Named: Linux's own reading for a 60 s timer whose creator died is `0.000000000` where
  this kernel reads `9.728 s` (an arithmetic artefact of the frozen counter — the pin
  asserts the agreement, not the artefact), and a `SIGEV_THREAD_ID` expiry aimed at a
  thread other than the clock's is separated but not yet exercised. Gate: stage 1 1338,
  x86_64 `pass=323`, aarch64 `pass=319`, kunit 41/0 per arm, clippy ratchet unchanged
  (`build/gate-item288.log`, `build/gate-item288-arm3.log`). (§6.168, item 288)

 Measured on Linux 7.3.4 (`t.c`, three threads — target
  blocks the signal and owns a signalfd but burns no CPU, creator owns the clock and
  burns ~120 ms, main owns neither): `timer_create` accepts the pair; the expiry is
  driven by the **clock's** thread; all 28 records land on the **named** thread with
  **0** left on main (which also had a signalfd open, so a misrouted record would have
  been seen); and when the clock's thread exits the clock still **ends** — `gettime`
  0/0, `settime` `ESRCH` — though the target lives. The guest agrees row for row (91
  records rather than 28 — the same burn is 499 ms on the host and 1635 ms under TCG,
  so the count is the machine's and the claims are about routing and the end, never
  the count: the error §6.169 records for a drain length). **No kernel code moved** —
  `TimerNotify::Thread`'s routing arm was already Linux's shape; what landed is the
  measurement and five claims in `t-timer-cpuclock`, which is the whole of the item,
  and a gap closed by measurement should not be dressed as a behaviour change. Also
  measured, at the cost of two failed drafts: `sigevent`'s thread id is the union at
  byte **16**, not the `sigval` at 0, and aiming through the wrong word is `EINVAL`.
  Counterfactual routes a thread-targeted expiry to the group's **leader** and reddens
  exactly `FAIL: the record goes to the named thread (0 records on tid 12)`. Named: the
  mirror pair (target dies, clock lives) is derived rather than measured, the tid's pid
  namespace is not exercised, and a thread-targeted expiry's `si_overrun` was not
  asked. Gate `build/gate-item289.log` exit 0, **both arms in one run**: stage 1
  1338, x86_64 `pass=323`, aarch64 `pass=319`, kunit 41/0 per arm, clippy ratchet
  unchanged. (§6.170, item 289)

 Measured on
  Linux 7.3.4 (`t4.c`, one blocked signal read through a `signalfd`
  per door): `raise` -6, `kill(self)` 0, `tgkill(self)` -6, `tkill(self)` -6, `sigqueue` -1.
  One new door `send_signal_tkill` builds the record with `SI_TKILL`; `handle_tkill` and
  `handle_tgkill` call it and `kill` keeps `SI_USER`, with the permission, namespace and
  gone-leader rules untouched. `t-signalfd` pins the **pair** (`raise` → `SI_TKILL`, `kill`
  → `SI_USER`), because a kernel answering `SI_TKILL` for everything would pass one and fail
  the other; counterfactual reddens exactly `raise's record is SI_TKILL … got 0` with the
  control green. **The same probe corrected a false gap**: §6.166 gap 3 claimed
  `signalfd_siginfo.ssi_addr` "still is not written", but a record reaches a descriptor only
  for a blocked signal and a real CPU fault **kills even with its signal blocked**
  (SIGSEGV/SIGBUS/SIGFPE/SIGILL all `WIFSIGNALED`), so no fault record can arrive and every
  reachable class carries `ssi_addr` 0 across seven signal numbers — dropping `SigInfo::addr`
  is honest, and the gap list is corrected in place rather than quietly amended. Named:
  `pidfd_send_signal`/`rt_sigqueueinfo` keep the caller's code verbatim (unchanged), and only
  the self-directed doors were re-read. Gate `build/gate-item290.log` `GATE_EXIT=0`,
  both arms in one run: stage 1 1338, x86_64 `pass=323`, aarch64 `pass=319`, kunit
  41/0 per arm, clippy ratchet unchanged. (§6.171, item 290)

 (`keys.rs`'s `MAX_PAYLOAD`, `setgroups`' `NGROUPS_MAX`, `semop`'s `SEMOPM`, `msgrcv`'s
  queue budget); `UFFDIO_COPY` was not, and it was a wrong answer with a free allocation
  attached. Its bound was "any whole number of pages", so three things disagreed: the
  handler allocated `vec![0u8; len]` from the caller's word and copied `len` out of the
  caller's buffer, `fill_page` installs **one** frame, and the answer word was
  `copy = len`. A caller that registered a 16-page span, faulted its first page and asked
  for a 16-page copy got one page installed and `copy = 16384` reported — and the kernel
  allocated 64 KiB at a number one `UFFDIO_REGISTER` makes arbitrarily large. The bound is
  now `len == page` (a fault is one address; `UFFDIO_ZEROPAGE` takes the same `len`
  through the same check; `fill_page` writes one frame), with the handler still allocating
  but only after the bound refuses the bad argument. **Measured**: inherited from §6.33,
  which took the call as **real root** on Linux 7.2.11 and records
  `0 with copy = 4096 and the page really installed`, `len` of 0/1 `EINVAL` — and
  re-confirmed that this sandbox cannot reach the call either way (`EPERM` for uid 1000
  with `unprivileged_userfaultfd=0`, and for uid 0 inside `unshare -Ur`), so the notes say
  the shape is inherited and the counterfactual is the proof. Pin `t-userfaultfd` grew
  three claims beside the `copy == PAGE` assertion it already made — the gap that let this
  live was checking only the positive answer, never the bound — and the host `copy_len_ok`
  case gained `2*page`/`16*page`/larger-page pairs. Counterfactual reddens **three**
  claims with **three different** wrong answers (`EEXIST` for 2 pages, `ENOENT` for 4 and
  16), which says the old code reached three paths on one malformed argument. Named:
  §8.0.2 **stays open** (one instance of the shape, not the cause), the scan was not
  exhaustive (`vfs`/drivers read only where a syscall hands them a length), and
  `UFFDIO_ZEROPAGE` tightened with the shared check without its own multi-page
  measurement. Gate `build/gate-item291.log` `GATE_EXIT=0`, both arms in one run:
  stage 1 1338, x86_64 `pass=323`, aarch64 `pass=319`, kunit 41/0 per arm, clippy
  ratchet unchanged. (§6.172, item 291)

 (`MAX_PAYLOAD`,
  `NGROUPS_MAX`, `SEMOPM`, the msg-queue budget, `WAITV_MAX`, `collect_capacity`);
  what the walk found was in `vfs`. Two defects sharing one number, in opposite
  directions. (1) `symlink` read its target through `cstr_arg`, whose limit is
  `MAX_PATH` = 255 — the cap for one path **component**, right for the link's own name
  and wrong for the target, which is a whole path — so a link a real filesystem holds
  was refused by the call that makes it. (2) `Ext4Ino::readlink` allocated from
  `data.size`, a field **in the inode on disk**, on both branches — so a corrupt or
  hostile image named any length it liked, §8.0.2's catalogue exactly. Measured on
  Linux 7.3.4 (`t.c`): `symlink(4095)` succeeds and reads back
  4095, while 4096 and 4097 are `ENAMETOOLONG` — so the bound is `PATH_MAX - 1`, and
  the creation door refusing past it is what makes the same number safe to bound a
  read against. `mpos_abi::MAX_SYMLINK_TARGET_BYTES` is the leaf constant (both layers
  need it, neither may name the other), **both** `symlink` and `symlinkat` read the
  target through `cstr_limit(.., MAX_SYMLINK_TARGET_BYTES)` while keeping 255 for the
  link's name, and `readlink` refuses a longer on-disk `size` as `Invalid`. **A third
  defect surfaced through the gate and through only one arm**: the first version fixed
  `symlink` alone, the gate reddened only on aarch64 at the 4095 claim on a genuinely
  rebuilt, ungated path, and the missing half was `symlinkat` — same bug, untouched.
  glibc's `symlink()` goes through `symlinkat` and musl's issues `symlink` directly, so
  the x86_64 arm (glibc, wrong door unused) was green and the aarch64 one (musl, wrong
  door used) failed, and a hand probe in an initramfs could not see it either way. `t-readlink` grew four
  claims (4095 accepted and reading back 4095; 4096 and 4097 `ENAMETOOLONG`) — the
  **pair** is the claim, since a `PATH_MAX` version accepts 4096 and a `MAX_PATH`
  version refuses 4095. Counterfactual reddens **exactly one**: the 4095 acceptance,
  with both refusals green — the sharpest shape yet, because the bug was a bound too
  *tight*. Also lowered the `unused_imports` clippy baseline 4 → 3 for
  `mpos-user-tests`, which the ratchet demanded. Named: the **other paired doors were not audited**
  (`mknod`/`mknodat`, `chmod`/`fchmodat`, `utimes`/`utimensat` are the same shape, and
  the gate can only redden for the half a given arm's libc uses), the inventory is a
  hand walk and not a proof, other filesystems' `readlink` hold targets the kernel
  wrote (a reading, not a measurement), and the link's own name limit was not
  re-measured. Gate `build/gate-item292b.log` `GATE_EXIT=0`, both arms in one run
  after the `symlinkat` half: stage 1 1339, x86_64 `pass=323`, aarch64 `pass=319`,
  kunit 41/0 per arm, clippy ratchet unchanged. (§6.173, item 292)

 (`chmod`, `mknod`), and one had drifted. `handle_mknod`
  kept a 114-line duplicate with its own path resolution, and **only the `at` form
  emitted the `IN_CREATE` event** — so a daemon watching a directory heard about a node
  made by `mknodat` and nothing about the same node made by `mknod`. Measured on Linux
  7.3.4 (`t.c`): all four doors (`mknodat`, `mknod`, `symlinkat`,
  `symlink`) answer `mask=0x100` naming what was made — the event belongs to the
  *creation*, not the door; on this kernel `mknod` emitted nothing while both `symlink`
  doors were already fine, because item 292's fix and `symlinkat`'s went into one shared
  tail. The fix is a **deletion**: `nr::MKNOD` builds `mknodat`'s argument list, as the
  neighbouring arms do, and the duplicate body is gone — not "add the `emit_child` call",
  because two bodies for one rule is the shape and delegating is what makes a second
  drift unspellable. Pairs checked and fine: `readlink`/`readlinkat` share a tail;
  `chmod`/`fchmodat` are two bodies but identical; `access`/`faccessat` differ by design.
  Pin: `t-inotify` grew eight claims (four doors × made/heard) — and the pin found a
  second bug **in itself**, making its own `inotify_init1` when the host's
  `max_user_instances` was already spent by the earlier sections, so it now reuses the
  main queue. Counterfactual reddens **exactly** `FAIL: the watch hears mknod's entry as
  IN_CREATE`, the other three doors green — the sharpest shape a pair audit can have,
  because the claim is per door. A **third finding** came from the arm that would not
  compile: the pin spelled `SYS_mknod`/`SYS_symlink` unconditionally and aarch64 refused
  it (`E0425`) — arm64 has **no number for either**, which the kernel's own table states
  beside them (`nr_aarch64.rs`: "no arm64 number; unreachable on aarch64"), so the pair is
  claimed where both halves exist and the `at` forms alone where they do not. That
  complements §6.173's rule: a pair is not always a pair on every machine, and the pin
  must say which half it can see. Named: the walk covered the `fs` pairs and not
  `kill`/`tgkill`, `dup`/`dup3`, `poll`/`ppoll`, `select`/`pselect6` or
  `getrlimit`/`prlimit64` (distinct arguments, not the delegating shape); `chmod`'s two
  bodies still agree only by reading; and `IN_CREATE` is one event class of several.
  Gate `build/gate-item293b.log` `GATE_EXIT=0`, both arms in one run: stage 1 1339,
  x86_64 `pass=323`, aarch64 `pass=319`, kunit 41/0 per arm, clippy ratchet
  unchanged. (§6.174, item 293)

 Measured on Linux 7.3.4 (`t.c`):
  `dup3(a,200,O_CLOEXEC)` → `F_GETFD = 0x1`; without the flag → `0x0`; `dup2` → `0x0`;
  this kernel answered `0x0` for the first. The fix sets the descriptor's flag **after**
  `install_at` (the only order that works, since the install must clear it for `dup2`) —
  and the first attempt stored `O_CLOEXEC` (`0x80000`, the *open* flag) instead of
  `FD_CLOEXEC` (`1`, the *descriptor* flag), which made `F_GETFD` answer a number no
  Linux returns; the measurement caught it, which is why the pin asserts the **value** and
  not its truthiness. Verified beyond the bit: a probe dups onto 300 with the flag and
  301 without, `execve`s a child that reports both, and the child reads **300 → `EBADF`**,
  **301 → open**. `t-dup3` grew three claims (the flag really set; its complement, `dup3`
  with no flags leaves it clear; and that complement is what makes the claim about `dup3`
  rather than about "the table has a bit") — the program had checked `O_CLOEXEC` was a
  *legal argument* and never that it *took effect*, the same gap §6.172 found in
  `UFFDIO_COPY`'s pin. Counterfactual reddens exactly `FAIL: and the flag is really set
  (F_GETFD = 0x0)`, the complement green. Named: `kill`/`tgkill`, `poll`/`ppoll` and
  `getrlimit`/`prlimit64` are still unaudited, `dup2`'s own clearing is measured but not
  pinned, and `F_DUPFD_CLOEXEC` is a third spelling not looked at. Gate
  `build/gate-item294.log` `GATE_EXIT=0`, both arms in one run: stage 1 1339,
  x86_64 `pass=323`, aarch64 `pass=319`, kunit 41/0 per arm, clippy ratchet
  unchanged. (§6.175, item 294)

 (`t.c`), and on
  this kernel eleven did and **one did not print at all** because
  `eventfd(5, EFD_SEMAPHORE)` answered `EOPNOTSUPP` and the probe's guard skipped it. The
  refusal had been **pinned as a divergence** in `t-eventfd` with a `host_run` branch —
  the shape AGENTS.md §3 rule 2 forbids dressed as honesty, and it hid a real gap.
  Measured whole on Linux 7.3.4: a semaphore of 3 reads 1, 1, 1 then `EAGAIN`; a plain
  eventfd of 3 reads 3; a read with a 4-byte buffer is `EINVAL`; the mode composes with
  `NONBLOCK`; and a write past `0xfffffffffffffffe` is `EAGAIN`. **That last row
  corrected a second thing and is the more interesting find**: this kernel's `write_at`
  said "Saturating, as Linux's counter is" and a host test asserted two `u64::MAX` writes
  left `u64::MAX` "no wrap" — both wrong about Linux twice (the maximum is one below
  `u64::MAX`, and the overflow is *reported*), so **a comment and a test can agree with
  each other and both be wrong**, the test pinning the comment. `EventFd` gained the mode
  (`with_semaphore`/`is_semaphore`), `read_at` takes one and decrements, `write_at`
  refuses an overflow in both shapes, the door serves the flag, and `fdinfo`'s
  `eventfd-semaphore` word reports the mode. `t-eventfd`'s divergence claim became two
  claims of Linux's answer with **no `host_run` branch** (a semaphore of 3 reads
  `[1,1,1,EAGAIN]`; a plain eventfd of 3 reads the whole counter as the neighbour), the
  saturation host test was rewritten to the measured ceiling and a second host case added
  (host lib **820**). Counterfactual reddens exactly `FAIL: eventfd(3, EFD_SEMAPHORE) is
  served, got EOPNOTSUPP`, the neighbour green. Named: the sweep is one probe and not a
  suite (flags with no getter — `O_TRUNC`/`O_EXCL`/`O_NOFOLLOW` — need behavioural probes;
  `MFD_ALLOW_SEALING`'s "getter" is a refusal), the semaphore's **blocking** shape is
  untested, and `fdinfo`'s semaphore word has no pin. Gate `build/gate-item296.log`
  `GATE_EXIT=0`, both arms in one run: stage 1 1340, x86_64 `pass=323`, aarch64
  `pass=319`, kunit 41/0 per arm, clippy ratchet unchanged. (§6.176, item 296)

 (`O_TRUNC` empties;
  `O_EXCL|O_CREAT` is `EEXIST` and does not truncate; `O_NOFOLLOW` on a link is `ELOOP`;
  `O_TRUNC|O_RDONLY` truncates despite the mode; `O_TRUNC` on a directory is `EISDIR`;
  `O_EXCL` without `O_CREAT` is ignored; `O_NOFOLLOW` on a regular file is ordinary)
  all answer the same here first try, which is recorded because a sweep that only
  reports its wins is one nobody can trust. The second half did not: `O_PATH` was
  **recorded** (so `F_GETFL` reported the bit, with a comment saying so) and acted on
  **nowhere** — `read(O_PATH)` answered `Ok(5)` where Linux answers `EBADF`, so a
  descriptor whose whole purpose is "name this, do not open it" read the file. Measured
  whole on Linux 7.3.4 (`t.c/combos.c`): `read`/`write` `EBADF`;
  `fstat` works; `F_GETFL` carries the bit; `F_DUPFD` works; no `atime` movement;
  `O_PATH|O_NOFOLLOW` on a symlink is **served and is the *link***; `O_PATH` alone
  follows to the target; `O_DIRECTORY|O_NOFOLLOW` is **`ENOTDIR`**, the kind asked
  first. **Three defects**: enforcing `O_PATH` in `pre_read`/`pre_write`; then the pair
  — `O_NOFOLLOW`'s check was "a link is `ELOOP`" rather than "do not *traverse* one", so
  the one combination that exists to hand out a descriptor **on** a link was refused;
  then the order — the kind question comes before the link one. A trap inside the third
  fix: both flags are **machine-specific** (`O_DIRECTORY` is `0o20_0000` on x86_64 and
  `0o40000` on aarch64, `O_PATH`/`O_NOFOLLOW` moving with them), so they are named in
  `abi.rs` rather than spelled. New pin `t-open-path` (13 claims) in `t-fsflags`' shape
  — the four doors that answer *on* the descriptor, the `atime` non-effect, and the five
  `O_NOFOLLOW` combinations with their two neighbours. Counterfactual reddens **three**
  claims, each a distinct defect — the most informative red in this series. Two stale
  comments corrected with it: `xattr_inode_of_fd`'s "this kernel has no `O_PATH`" is now
  false, and the `EBADF` those `f*xattr` doors owe was **item 299** — the shared helper
  took the check, and the pin drives the four doors raw (`fremovexattr` joined it
  2026-12-12). Named after item 299: `O_NOCTTY` unswept (its effect is on the session),
  `O_PATH` as a **dirfd** not exercised (the flag's largest remaining use), and `O_SYNC`
  unobservable without a power cycle.
  Gate `build/gate-item297.log` `GATE_EXIT=0`, both arms in one run: stage 1 1340,
  x86_64 `pass=324`, aarch64 `pass=320` (each one more than 323/319 — the new pin is
  in both sweeps), kunit 41/0 per arm, clippy ratchet unchanged. (§6.177, item 297)

`linkat(dirfd, "file", AT_FDCWD, "/abs/dest")` answered **`EXDEV`**
  where Linux links the file, because `linkat`'s filesystem comparison resolved the
  source with `absolute()`, which uses the **calling directory** — the right base only
  for `AT_FDCWD` — so a dirfd-relative source was resolved to a path that does not exist
  elsewhere and the comparison said "different filesystems". The tell was that the same
  call with both sides on the dirfd worked: one side went through the dirfd and one
  through `absolute()`, two rules where there should be one. The fix resolves the source
  through its own base and asks the **node**'s filesystem, the same question the
  descriptor branch already asks. **Two of the three reported mismatches were the
  libc**: `fchmod(O_PATH_fd)` "returned 0" against Linux's `EBADF`, but musl's `fchmod()`
  falls back to `fchmodat(AT_FDCWD, "/proc/self/fd/N")` and **that path is served on
  Linux too** — the same musl binary on Linux answers `0, mode 0600` while the raw
  syscall in both kernels refuses `EBADF`. The probe had compared glibc on one side with
  musl on the other. **Rule added: when a probe's two machines run different libcs, a
  disagreement is a claim about the libc until a raw-door probe says otherwise** — and
  the new claims use raw syscalls for every row where a libc has a fallback. The one
  refusal that was real is `getdents64` over an `O_PATH` descriptor, now refused through
  one `File::is_path_only()` predicate that `pre_read`/`pre_write` already computed
  inline and that `handle_fchmod`/`handle_getdents64` now ask. `t-open-path` grew four
  claims (17 total), raw-doored with the reason at the site. Counterfactual reddens both
  refusals (`got rc=0`, `got rc=48`). Named: the sweep covered twelve doors and not
  `name_to_handle_at` or the xattr `*at` family; `AT_EMPTY_PATH` with an `O_PATH` fd is
  unmeasured; the `EXDEV` fallback only places a node *at* a mountpoint; and
  `fchmod`/`getdents64` are the refusals claimed, not the set. **The first attempt at
  both fixes regressed `t-link` and `t-fsflags` on both arms** — the `linkat` fix asked
  `fs_serving_inode_of`, which places a node only **at** a mountpoint root, so a file
  inside a mount answered `None` and every ordinary `link(2)` became `EXDEV`; the
  working fix composes the source's path from the dirfd's own path and keeps the path
  comparison primary. Recorded because a helper answering a narrower question than the
  caller assumes is a silent wrong answer, not a compile error. Gate
  `build/gate-item298b.log` `GATE_EXIT=0`, both arms in one run: stage 1 1340, x86_64
  `pass=324`, aarch64 `pass=320`, kunit 41/0 per arm, clippy ratchet unchanged.
  (§6.178, item 298)

 (`t.c`): nine refusals and
  two served. `fchown` → `EBADF` (this kernel **0, owner changed**); `fgetxattr`/
  `flistxattr` served; `fsetxattr` served and **wrote the attribute**; `fremovexattr`
  served and **removed it**; `ftruncate` → `EINVAL`; `fadvise64` → **0, advice "taken" on
  a file never opened**; `ioctl` → `ENOTTY`; `fstat`/`fchdir` served on both. **Why it
  mattered beyond the errno**: `fchown` and `fsetxattr` are *writes*, and an `O_PATH`
  descriptor exists so a caller may hold a **name** without holding the right to change
  the thing named — that is why `shm_open`-style and `/proc`-style doors use it — so the
  authority was the real half and the errno only the visible one. The two that refused
  "correctly" were right by accident: `ftruncate` judged its **length** before its
  descriptor, `ioctl` dispatched on the **request** first — the same shape as `linkat`'s
  source-base bug one item over, and the placement became the finding three times (one
  check for the four `f*xattr` doors, which already shared a helper; argument-order for
  `fchown`/`fadvise`/`ftruncate`; and the `ioctl` **entry point**, because a rule every
  one of a hundred doors must remember is a rule some door will forget). `t-open-path`
  grew eight more claims (25 total), all raw syscalls — musl's `fchown` routes through
  `/proc/self/fd` like its `fchmod`, so a wrapper claim would have measured the libc.
  Counterfactual reddens **seven** claims, each with its own wrong answer. Named: the
  read side (`readv`/`pread64`/`preadv`) is covered by construction not by a claim;
  `fcntl`'s `F_SETFL`/lock refusals were not re-read; `mmap` of an `O_PATH` fd unswept;
  and nothing pins the **authority** reading, only the errno. **The first gate run went
  red on x86_64**: the `ioctl` guard used `sched::current_fds()`, which panics on a
  `current` whose slot is momentarily empty, so the payload's own `sh` died of a `#GP`
  with `INIT_EXITED` before one program ran — fixed with a fallible `sched::running_fd`,
  the lesson being that a refusal which can end the machine is worse than the leniency it
  replaces. Gate `build/gate-item299b.log` `GATE_EXIT=0`, both arms in one run: stage 1
  1340, x86_64 `pass=324`, aarch64 `pass=320`, kunit 41/0 per arm, clippy ratchet
  unchanged. (§6.179, item 299)

 (`t.c`): the commands that **ask what
  the descriptor is** (`F_GETFD`, `F_GETFL`, `F_SETFD`, `F_DUPFD`, `F_DUPFD_CLOEXEC`) are
  **served**, and the six that **act on the file behind it** (`F_SETFL` and the whole lock
  family) are **`EBADF`** — the served ones describe the *description*, the refused ones
  need the *open file* it does not have. This kernel was backwards in one place and absent
  in the other: `F_SETFL` → **0** (stored a status word on a descriptor with no file),
  `F_SETLK` → **0**, `F_GETLK` → **0**, `F_OFD_SETLK` → `EAGAIN` (answered from the lock
  table's own contention). Two checks, and **where they sit** is the whole of it:
  `F_SETFL` refuses inside its own arm before the `O_NOATIME`-ownership edge is computed
  (§6.179's `ftruncate` order), and the six lock commands are **one arm**, so one guard
  covers all of them — before `record_lock`, so the door's answer stays the table's.
  `t-open-path` grew five claims (30 total): the four refusals **and** the `F_GETFD`
  neighbour, because a kernel refusing every `fcntl` on an `O_PATH` descriptor would pass
  the refusals alone. Counterfactual reddens **four**, each with its own wrong answer —
  and the `EAGAIN` on `F_OFD_SETLK` is the one worth keeping, being the lock table's
  answer from a door that should not have reached it. **Named, and the distinction is the
  point**: `F_GETOWN`/`F_SETOWN` (with `F_GETPIPE_SZ`, the lease pair) answer `EINVAL`
  where Linux answers `0` because they are **unimplemented**, not misrefused — Linux
  serves them on an ordinary descriptor too, and serving them needs `f_owner` state this
  kernel does not keep; a door that answers `EINVAL` for a command it never implemented
  is a different defect from one that serves a command whose precondition is missing.
  Also named: the ordinary-descriptor half of `fcntl` is read but not pinned, and
  `F_SETLEASE`'s `CAP_LEASE` authority is unswept. Gate `build/gate-item300.log`
  `GATE_EXIT=0`, both arms in one run: stage 1 1340, x86_64 `pass=324`, aarch64
  `pass=320`, kunit 41/0 per arm, clippy ratchet unchanged — green first try.
  (§6.180, item 300)

Measured whole on Linux 7.3.4 (eight probes
  under ``): twelve doors refuse `O_PATH` with `EBADF` — `mmap`,
  `readahead`, `sync_file_range`, `fsync`, `fdatasync`, `sendfile`, `copy_file_range`,
  `splice`, `flock`, `fallocate`, plus §6.179's `ftruncate`/`fadvise64` — while `fstat`
  and `fchdir` are served. **And the measurement that makes it authority rather than
  tidiness**: `open(path, O_PATH)` asks **no permission on the file** — as uid 1000,
  `/etc/shadow` (`0600`, owner `65534`) refuses `O_RDONLY` with `EACCES` and **serves
  `O_PATH`**, whose descriptor then refuses `read`/`mmap`/`fsync` and answers `fstat` with
  the real `1295` bytes (Linux's `build_open_flags` sets `acc_mode = 0`, `MAY_OPEN`
  alone; the parent's search bit still applies). So the descriptor is a capability to a
  **name** the caller may not open, and this kernel served six contents doors on it:
  `readahead`/`sync_file_range`/`fsync`/`fdatasync` → **0**; `copy_file_range` → **16
  bytes copied**; `splice` → **3 bytes moved then hung**; `flock` → **0 and it held the
  lock** (a second `flock` on the same file got `EAGAIN`); `mmap` → **an address**; and
  `fallocate(O_PATH|O_WRONLY)` → **0 with the file grown from 10 bytes to 4096**. The
  second inversion explains the first: `F_GETFL` reported the whole word plus access bits
  (`0x208001` for `O_PATH|O_WRONLY`) where Linux reports the **fold**
  (`flags &= O_DIRECTORY|O_NOFOLLOW|O_PATH`, `acc_mode = 0` — so
  `O_PATH|O_APPEND|O_NONBLOCK|O_SYNC|O_TRUNC|O_NOFOLLOW` answers `0x220000` and truncates
  nothing, `O_PATH|O_CREAT` on a missing name is `ENOENT`, `O_CLOEXEC` is a descriptor
  flag), and storing the access bits where `may_write` reads them made an `O_PATH|O_WRONLY`
  open *writable* — which is how `fallocate` reached the file. Four more refusals were
  orderings, each measured: `copy_file_range` is fds→mode→flags→kind→len, `splice` is
  flags→len→fds→mode→pipe-kind, `sendfile` is fds→mode→count→dir-kind (its comment's "the
  count is asked first" was true only of the directory question), `fallocate` is
  fd→`O_PATH`→range→mode→mode-word — and two mattered, because `len == 0` short-circuited
  `copy_file_range` to `0` and `splice` to `0` before the `O_PATH` check could run. The
  fix is one predicate in the two primitives (`check_readable` refuses `O_PATH` as well as
  `ACC_WRONLY`; `may_write` refuses it), the open's `want = 0` and folded word, and nine
  call sites placed where the table measured. `t-open-path` **30 → 47 claims**, all raw;
  counterfactual stashes the three kernel files, rebuilds kernel **and** loader, and
  reddens **ten** claims each with its own wrong answer (`size 5 -> 4096` among them).
  Gate `build/gate-item303b.log` `GATE_EXIT=0`, both arms in one run: stage 1 1340,
  x86_64 `pass=324`, aarch64 `pass=320`, kunit 42/0 per arm, clippy ratchet unchanged at
  `162/168/389/272/3/1` — the first run reddened on clippy alone (`unused_mut` 3 → 4 from
  this change's own `let mut want`), fixed by deleting the `mut`. **Named**:
  `linkat(fd, "", …, AT_EMPTY_PATH)` is served on Linux and absent here (a missing door,
  not a wrong answer; `apk` reaches it through `/proc/self/fd/N`); `syncfs` is `ENOSYS`
  rather than misrefused; `fcntl`'s ordinary-descriptor half still unpinned and
  `F_GETOWN`/`F_SETOWN`/`F_GETPIPE_SZ` still unimplemented; and the open-side permission
  rule is measured but not pinned, because claiming it needs a payload at a second uid.
  (§6.182, item 303)

 (`0600`, owner `65534`) does the same for uid 1000;
  a file in a `0000` directory refuses both, so the parent's search bit still applies —
  and the served descriptor answers `EBADF` from `read`/`mmap`/`fsync` while `fstat`
  reports the real `1295` bytes. The pin is four claims and a child: `t-open-path` writes
  `moon` at `0000` and `sun` at `0444`, forks, and the child drops to `nobody` **before**
  opening anything, reporting `rd=<answer> path=<answer>` over a pipe. The claim is the
  **contrast** — `moon` refuses `O_RDONLY` with `EACCES` *and serves `O_PATH`* while `sun`
  is served both ways — so "refuse everything" cannot satisfy it, and a fifth claim keeps
  the fixture honest (the owner still opens `moon` as `O_PATH`, so the refusal is about
  the id and not an unopenable file). 47 → **52** claims. One draft of the claim failed
  **on Linux**: `text.contains("secret path=ok:")` cannot match a line reading
  `secret rd=errno:13 path=ok:3`, so the report is parsed by field now — a claim that
  fails on the correct kernel is worth as little as one that passes on the wrong one
  (§6.102's lesson in its own shape). Counterfactual: `want = if path_only { 0 }` put
  back to always computing the mode, kernel **and** loader rebuilt, pin booted in the
  guest — **exactly one claim red**, `and serves O_PATH on the same file
  ("secret rd=errno:13 path=errno:13")`, with all three neighbours green: the red *is*
  the regression, it is the only claim that moved, and a claim that fires on the right
  line and leaves its neighbours alone is what separates a pin from a signal. Gate
  `build/gate-item304.log` `GATE_EXIT=0`, both arms in one run: stage 1 1340, x86_64
  `pass=324`, aarch64 `pass=320`, kunit 42/0 per arm, clippy ratchet unchanged at
  `162/168/389/272/3/1`. **Named**: the `0000`-directory case is measured but not claimed
  (the fixture would need a directory the payload then has to clean up as `nobody`), and
  item 303's other three gaps stand — `linkat(AT_EMPTY_PATH)` missing, `syncfs` `ENOSYS`,
  `fcntl`'s ordinary half unpinned. (§6.183, item 304)

 — measured, `syncfs(pipe)` is **served**
  because Linux asks the file's superblock and a pipe's file has one. *A gap list is
  a claim about the code; "unimplemented" and "not swept" are different sentences and
  the note had conflated them.* `linkat(fd, "", …, AT_EMPTY_PATH)` — the only call
  that gives a file with **no name at all** one — landed for both descriptor shapes,
  with the four refusals (non-empty name `ENOTDIR`, no flag `ENOENT`, unknown bit
  `EINVAL`, bad fd `EBADF`) and `AT_SYMLINK_FOLLOW` riding along; the man page's
  `CAP_DAC_READ_SEARCH` is *not* observed on a file the caller owns, so the door asks
  what Linux's `vfs_link` asks. **The EXDEV check cost a round and the lesson is item
  298's**: `fs_serving_inode_of` matched both plain nodes to `root_fs` through two
  separately-built `Arc`s and every link returned `EXDEV`, so the comparison uses the
  descriptor's recorded `File::label` — a node inside a mount cannot name its
  filesystem, a path can — with the inode question kept (and *accepting*) for a
  descriptor that has no path, which is the `O_TMPFILE`/`memfd` shape the door exists
  for. `F_GETOWN`/`F_SETOWN` keep the SIGIO recipient in `File::f_owner`, the
  **description's** rather than the process's (a `dup` shares, a second open does
  not), storing what `F_GETOWN` **reports** rather than the argument — a negative
  group target, `0` and `-1` all read back **0**, a positive pid reads itself, and a
  number naming nothing is `ESRCH` whichever sign it carried. `F_GETPIPE_SZ`/
  `F_SETPIPE_SZ` read and set a capacity that moved out of a `const` onto
  `PipeState` (both ends and every `dup` share one number, Linux's
  `pipe_inode_info->max_usage`): default `65536`, below a page rounds up to `4096`,
  `4097` → `8192`, a shrink honoured, past 1 MiB `EPERM`, a non-pipe `EBADF` not
  `EINVAL`. And item 304's own `0000`-directory gap closed — the parent makes the
  directory `0000` **before** the fork so the child never changes a mode it does not
  own, which is what the recorded cleanup objection had imagined as impossible.
  **23 claims across three programs**, raw where the wrapper cannot express the claim;
  counterfactual reverts the five arms, rebuilds **kernel and loader**, and reddens
  **`syncfs` 1 / `linkat` 5 / `fcntl` 12** — each its own wrong answer, which is what
  says these are five pins and not one. Gate `build/gate-item305.log` `GATE_EXIT=0`,
  both arms in one run: stage 1 1340, x86_64 `pass=324`, aarch64 `pass=320`, kunit
  42/0 per arm, clippy ratchet with the host `dead_code` baseline **336 → 340** and
  the measurement on the constant — and **`unreachable_patterns` + `non_snake_case`
  appeared on the first run**, the hazard `abi.rs`'s own doc comment warns about: the
  four new `fcntl` command names were **not imported**, so each arm's pattern was a
  fresh binding matching every value. **Named**: `F_SETPIPE_SZ`'s shrink *below what
  is already buffered* is unmeasured (the capacity is documented as a ceiling on what
  may be queued), and the `F_GETLEASE`/`F_SETLEASE` + `CAP_LEASE` family is still
  unswept. (§6.184, item 305)

TH` dirfd, and this kernel's `base_for` accepts any `Dir`
  description without asking how it was opened — so ten were served by
  construction. The two that were not are the finding: `renameat` and `linkat` with
  a **dirfd-relative** name answered `EISDIR`/`EXDEV` **identically for an ordinary
  descriptor**, while the absolute spelling worked — so neither was an `O_PATH` bug.
  The `linkat` cause came from instrumenting, not reading:
  `LINKDIAG source_path="…/src" =4 dest="/" =0` — the source composed from its
  dirfd, the destination from `absolute(parent_path)`, which uses the **calling
  directory**, so a bare new name (`"."`) composed to `/` and one link inside one
  filesystem was compared across two. **Item 298's bug one door over**; the fix
  composes the destination from `new_base`, and the `O_PATH` spelling then needs
  nothing of its own. **Why `t-link` missed it**: every claim there passes `CWD`
  with an **absolute** name, where both bases are the same string — the comparison
  was vacuously right, and a test that only exercises the spelling where the bug
  cannot appear tests the other spelling. `t-link` **+4**. A **third** finding is
  named as its own item: `renameat2` has no `NodeKind::Dir` arm and answers
  `EISDIR`, deliberately (a subtree's parent back-pointer would have to move) —
  item 307. Gate `build/gate-item306.log` `GATE_EXIT=0`: stage 1 1340, x86_64
  **328**, aarch64 **324** (both up four, the new claims staging on both machines),
  kunit 42/0 per arm, clippy unchanged at `162/168/393/272/3/1`. **Named**:
  `name_to_handle_at`/`open_by_handle_at` and the xattr `*at` family were not
  exercised with an `O_PATH` dirfd, and `fchmodat2` was not asked. (§6.185,
  item 306)

e's parent back-pointer"). **The premise is false**: this tree keeps
  no parent pointers — `..` is answered by a *search* (`MountTable::parent_of`,
  bounded, and a `..` it cannot resolve stays put) — so a directory's location
  follows from *which directory holds its name*, and moving the name moves the
  subtree. The sentence that closed this for months described a data structure this
  kernel does not have; what *is* true of it is a **disk**, where an ext4 directory
  stores its parent's inode number in its own first block. Measured on Linux 7.3.4
  (`rename_dir.c/rename_dir2.c`): a populated subtree moves
  whole with its mode and contents and the same inode; onto an existing **empty**
  directory it is served and the target's name reaches the source's inode; onto a
  **non-empty** one `ENOTEMPTY` with nothing moved; directory→file `ENOTDIR`;
  file→directory `EISDIR`; into its own subtree at any depth `EINVAL`; onto itself
  `0`. The fix splits where Linux splits — `Inode::rename_dir_into` for the
  filesystem's accounting (default `Unsupported`), the syscall arm for everything
  that does not need the nodes — and the two implementations differ because the
  filesystems do: **ramfs** is two `BTreeMap` edits and the subtree needs nothing
  (the concrete proof of the paragraph above), **ext4** is three writes in
  crash-window order (`dir_add`, then `..` rewritten in place by `set_dir_parent` —
  a four-byte edit, where a remove-and-insert would rewrite the block for one
  number — then `dir_remove`), so a failure between any two leaves **both** names
  rather than a subtree that does not close, which is Linux's own `ext4_rename`
  order. **The guest caught one thing the draft had wrong**: an existing empty
  target must be *replaced*, and neither `rename_dir_into` can do it (both answer
  `Exists` for a name that is there), so the replace is the caller's decision and
  the syscall arm asks `dir.rmdir` first, guarded by the emptiness check that
  already ran — the guest answered `EEXIST` before that line existed. `t-rename`
  **+17**, including the `..` reachability claim that a half-move would pass. First
  gate run reddened on **clippy alone** (`unused_mut` up one on three arms from the
  draft's `set_dir_parent`, fixed by deleting the `mut`); `build/gate-item307b.log`
  `GATE_EXIT=0`: stage 1 1340, x86_64 **324**, aarch64 **320**, kunit 42/0 per arm,
  clippy unchanged at `162/168/393/272/3/1`. **Named**: on ext4 the rename is not
  atomic (no journal transaction — a crash between the adds leaves both names);
  `RENAME_EXCHANGE`/`RENAME_WHITEOUT` remain `EINVAL`; a cross-mount rename is
  `EXDEV` and `move_mount(2)` is not implemented. (§6.186, item 307)

es exchange; onto a
  **missing** name it is `ENOENT` where a plain rename would create it; a **file and
  a directory** exchange and the subtree follows the name; two directories in **two
  parents** exchange; an exchanged directory keeps **the `..` it had**;
  `EXCHANGE|NOREPLACE` and `EXCHANGE|WHITEOUT` are `EINVAL`; a self-exchange is `0`.
  **The `..` row is the finding**: this looks like a rename and is not one — both
  names stay where they are and only the inode behind each changes, so no parent is
  rewritten and §6.186's whole problem does not arise. A first draft answered
  `EXDEV` for the cross-directory case ("the two parents would each have to learn
  what the other lost") and they do not, because nothing left either directory —
  **the same shape of error as §6.186's own, produced by the item that fixed it**.
  Two primitives, because one directory's swap and two directories' swap are
  different accounting: `exchange_children` and `exchange_with`, both defaulting to
  `Unsupported`. ramfs is four `BTreeMap` edits; ext4 is four-byte dirent edits
  ordered for the crash window (clear **both** to `0`, then point each at the other's
  original inode, so an interruption leaves a name pointing at nothing rather than
  two names for one node). **`RENAME_WHITEOUT` stays refused for a measured
  reason**: Linux implements it by leaving a **character device with `rdev 0`**, and
  no overlay mount here could read one (and `mknod` of a char device is `ENXIO`
  because no driver stands behind any number). `t-renameat2` **+17**, including the
  cross-directory directory exchange whose `..` claim a "swap inodes and reparent"
  implementation would fail. Gate `build/gate-item308.log` `GATE_EXIT=0`, both arms:
  stage 1 1340, x86_64 **324**, aarch64 **320**, kunit 42/0 per arm, clippy unchanged
  at `162/168/393/272/3/1` — green first try. **Named**: `RENAME_WHITEOUT` should
  carry `EOPNOTSUPP` rather than `EINVAL` (a small flag-gate change not made here);
  `EXCHANGE` across two filesystems answers `CrossDevice`/refuses a non-ramfs partner
  but is **not pinned** (two different mount types are not a default-sweep fixture);
  `move_mount(2)` is unimplemented. (§6.187, item 308)

 (`ENXIO` is what
  *opening* one answers — a different door), and the capability rule for exactly this
  node is already in the tree — `abi::mknod_needs_capability` carries
  `0o020000 => dev as u32 != 0, // S_IFCHR, except the whiteout's 0`, under a comment
  naming it an overlayfs whiteout. Somebody measured Linux's rule and wrote it down;
  **nothing was wired to it.** Third time in this family that a *sentence* rather than
  a reading closed an item (§6.184's `syncfs`, §6.186's parent pointer, this).
  Measured on Linux 7.3.4 (`wout2.c/wflags.c`): the node reads
  `mode 0000`, `S_ISCHR`, `rdev 0`; the move is an ordinary rename (a taken target
  replaced, a missing one created); a **directory** may be whited out and its tree
  travels; **`WHITEOUT|NOREPLACE` is legal** (`EEXIST` on a taken target) while
  `WHITEOUT|EXCHANGE` is `EINVAL` — and the pair rule **cost a round with the probe at
  fault**: a first draft refused `WHITEOUT|NOREPLACE` on the assumption the flags
  partition, and the probe that "confirmed" it reused one fixture directory so a
  leftover target made the answer look like `EINVAL`; **a probe that does not reset its
  state measures its own leftovers.** Which filesystems can answer is the man page's
  own rule and comes out opposite to Linux's list here: ramfs keeps `i_rdev` and can
  make the node, so a filesystem without support answers **`EOPNOTSUPP`** —
  (ext4 gained an `i_rdev` in item 372, so it is no longer one of them; the pin
  asserts either because ramfs and ext4 now both serve the node)
  and the pin asserts *either*, because the sweep's root is ramfs and aarch64's is
  ext4. `t-renameat2` **+13 (41 claims)** — and the pin **skipped its own claims
  twice**: six silently unrun because it wrote a name a previous step had left a
  whiteout node on (`write` on a char device is `ENXIO`), then sixteen more because
  the exchange section leaves `xa` a *directory* (`write` answers `EISDIR`); both are
  the gate's own "a suite that silently never ran leaves its cases out of the count",
  inside a test. Fixed by clearing every fixture **by kind**; stable at 41 across runs
  on both machines. Gate `build/gate-item309b.log` `GATE_EXIT=0`: stage 1 1340, x86_64
  **324**, aarch64 **320**, kunit 42/0 per arm, clippy unchanged at
  `162/168/393/272/3/1` — the first run reddened on **clippy alone**
  (`let_unit_value` ×2 from this change's own `let moved = …` binding a `()`), fixed by
  dropping the binding. **Named**: a whiteout is a zero-number character node,
  which every filesystem here can now store (ext4 gained `i_rdev` in item 372),
  but **nothing reads a whiteout yet** — no mount here is an overlay, so this
  writes a format whose reader does not
  exist ("we can write it" is not "we can use it"); and the door does not itself re-ask
  `CAP_MKNOD` (measured as matching, since `dev == 0` needs none, but by construction
  rather than by a check). (§6.188, item 309)

 (`uselib`, `_sysctl`,
  `query_module`, the `*_module` family, `nfsservctl`) but four calls real programs
  make: **`execveat` (322)**, `ioprio_get`/`ioprio_set`, `tee`, `vmsplice`. Every
  earlier item in this family started from a list somebody wrote; this one started
  from *the ABI's own table minus ours*. `execveat` went first because it is the one
  with **no fallback** — musl's `fexecve` is built from it, `posix_spawn`'s
  file-action path reaches it, and a caller execing an **already-verified descriptor**
  has no other way to say so. Measured on Linux 7.3.4
  (`exat.c`): a relative name plus a dirfd is served;
  `("", AT_EMPTY_PATH)` runs the descriptor's file; **`(-1, "", AT_EMPTY_PATH)` is
  `EBADF`** — the descriptor judged *before* the name, which is the ordering claim (a
  kernel answering `ENOENT` first would pass a naive test and get the refused case
  wrong); `("", 0)` is `ENOENT`; an unknown flag bit is `EINVAL`;
  `AT_SYMLINK_NOFOLLOW` is accepted. The implementation **shares its body** with
  `execve` rather than copying it: `execve` resolves and delegates to `exec_inode`,
  which takes the file, the name to report, and the two register slots the arrays
  arrive in — the only thing the doors differ about — because a copy would be two
  hundred lines of loader logic with one line different and the second copy is how
  two doors come to disagree about a shebang. `base_for` became `pub(crate)` so the
  `*at` door resolves against its dirfd with the same function every other `*at` call
  uses. `t-execveat`: **11 claims, every one a forked child** (a successful exec does
  not return) — the child reports a refusal through a pipe before `_exit`, so the
  parent reads an errno rather than decoding an exit status, and the marker the new
  image prints is the evidence a *different* image ran, which an exit code alone
  cannot give. A drafting defect: the first version called the helper **twice per
  claim** (once in the `format!`, once as the assertion), so each ran twice and the
  failure message could report the second run's reading — fixed by binding once, 22
  forks became 11. **The gate found two things, both of them it working**: the
  dispatch-versus-table check failed ("1 row(s) of disagreement … a served call
  without a row is the review finding that document exists to make") so
  `docs/uapi/01-syscall-table.md` gained its row and its counts moved 301 → 302; and
  clippy caught three `unnecessary_cast` of mine, fixed not baselined. Gate
  `build/gate-item310b.log` `GATE_EXIT=0`: stage 1 1340, x86_64 **325**, aarch64
  **321** (both up one), kunit 42/0 per arm, clippy unchanged at
  `162/168/393/272/3/1`. **Named**: `ioprio_get`/`ioprio_set`, `tee` and `vmsplice`
  are still `ENOSYS`; `AT_SYMLINK_NOFOLLOW` is measured as accepted but not pinned as
  a *difference*; and the census's tail is **not all dead** — `fspick` (433),
  `landlock_*` (444–446), `cachestat` (451), `setxattrat` (463) and the LSM family
  (459–461) are current calls this kernel does not serve. (§6.189, item 310)

 (`1 << 16` … `1 << 19` all served — the draft refused
  them, reasoning that a mask is a silent lie, but a caller with no fallback from
  `EINVAL` has nowhere to go); **the data is not validated against the class's
  range** (`BE/8` is stored); and **a group or user query answers the strongest
  member, where "strongest" is a max over the class and a *min over the data*** —
  `BE/7` beside `BE/1` answers `BE/1`, which a plain max fails. Plus the two that
  were right and are the security surface: `RT` wants `CAP_SYS_NICE` (measured with
  the host's empty `CapEff`) and the other three classes do not, and retargeting
  another user's task wants it where a same-uid child is served. The state is a
  `u16` on `Task` beside `nice`, kept honestly and **scheduling nothing** (one disk,
  no I/O scheduler — the shape `nice`'s weight has had since it landed). `t-ioprio`:
  **22 claims**, and the group fixture runs in a **session of its own** because a
  group query covers every member while the sweep runs this program as one of dozens
  in one lane's process group — asked in place, a first draft read another program's
  `BE/4` and was right about a membership the test did not mean to name. **Two
  pipe-based drafts of the parent/child sync were worse than the C probe's own
  150 ms sleep** (one reused a pipe in both directions so the child blocked on a
  closed end; the other announced with a byte and still lost the race); the sleep is
  what the measurement itself used. **The gate found two things**: the
  dispatch-versus-table check named the two missing rows (counts 302 → 304), and
  clippy caught an unnecessary cast plus the `DATA_MASK` constant the truncation
  change left unused. Gate `build/gate-item311b.log` `GATE_EXIT=0`: stage 1 1340,
  x86_64 **326**, aarch64 **322** (both +1), kunit 42/0 per arm, clippy unchanged at
  `162/168/393/272/3/1`. **Named**: the word schedules nothing; a foreign-uid
  `ioprio_get` is `ESRCH` (pinned with `4294967294`, not a normal account); and
  **`tee`/`vmsplice`** remain undeclared — item 310's census, still open. (§6.190,
  item 311)

 Measured on Linux 7.3.4
  (`tee1.c/tee2.c/tee3.c`): `tee(pipe, pipe, n)` copies `n`
  bytes and leaves the source **unchanged**; a writable-but-non-pipe side is
  `EINVAL`; an **unopenable** side is `EBADF`; a missing descriptor is `EBADF`; an
  unknown flag bit is `EINVAL` **even at `len == 0`**; a legitimate `len == 0`
  answers `0`; `SPLICE_F_MOVE` and `SPLICE_F_NONBLOCK` are served. **The order cost
  a round and is the finding**: a first draft asked the source's mode, then the
  flags, then both pipe questions, then the destination's mode — and answered
  `EINVAL` for `tee(pipe, O_RDONLY file)`, which should be `EBADF`. The mode is the
  *descriptor's* state and the pipe question is about the *node*; both mode
  questions come first, as `splice` beside it does. The four-combination table is
  the measurement (`tee(RDWR file, pipe)` `EINVAL`, `tee(WRONLY file, pipe)`
  `EBADF`, `tee(pipe, RDWR file)` `EINVAL`, `tee(pipe, RDONLY file)` `EBADF`). The
  transfer is a **peek then a write**, which is the contract itself: nothing is
  taken from the source and what arrives is what a read *would* have handed back —
  and **no new primitive was needed**, because `PipeEnd::peek_once` (added for
  `MSG_PEEK`) already answers a read's three shapes, so an empty source with a live
  writer parks the way a read would and `SPLICE_F_NONBLOCK` is how a caller asks
  for `EAGAIN`. `t-tee` **+17**, including the four-combination table and the claim
  that separates `tee` from `read`+`write`. **The gate caught two of my own
  defects**: the dispatch-versus-table check named the missing row (counts 304 →
  305), and clippy caught two **unreachable match arms** — `Ok(Some(0))` written
  after `Ok(Some(n))` in both results, the arm that *read* as the more explicit
  one. Gate `build/gate-item312b.log` `GATE_EXIT=0`: stage 1 1340, x86_64 **327**,
  aarch64 **323** (both +1), kunit 42/0 per arm, clippy unchanged at
  `162/168/393/272/3/1`. **Named**: `tee` copies through a 4 KiB scratch rather
  than sharing pipe buffers, so `SPLICE_F_MOVE` is accepted and ignored (the shape
  `splice`'s is); a **full destination is `EAGAIN`, not a park** — recorded because
  a caller sees it as a retry loop; and **`vmsplice` (278)** remains undeclared,
  the last of item 310's four and the only one needing `mm` work. (§6.191, item 312)

he
  iovecs' bytes, and a pipe's **read** end **drains into** them (returns 5, buffer
  holds the pipe's contents); several iovecs contribute in order; a regular file is
  `EBADF` on either side; `nr_segs == 0` is 0; more than `IOV_MAX` is `EINVAL`; an
  unknown flag bit is `EINVAL`; `SPLICE_F_GIFT` is **served**; a zero-length iovec
  is skipped; an unreadable base is `EFAULT`. **The drain row is the finding**: the
  man page describes the call as grafting pages *into* a pipe — one direction — so
  a probe that only wrote through a write end would have confirmed the man page and
  left the read side unimplemented; the probe that found it called `vmsplice` on
  the **read** end and got the pipe's contents in the buffer. **The man page
  describes the mechanism; the behaviour is the pipe end's.** `SPLICE_F_GIFT` is
  accepted and ignored — Linux grafts the caller's pages so a later `splice` skips
  the copy, and `GIFT` promises never to write them again, while this kernel's pipes
  hold **bytes** so both directions copy (the same shape `tee`'s `SPLICE_F_MOVE`
  takes); that is also why `EFAULT` is asked **before** the transfer. One accessor
  was needed rather than a second answer — `PipeEnd::role_is_write`, because a FIFO
  opened `O_RDWR` is `Role::Both` and a `Both` end is treated as the writing side,
  recorded as the approximation it is. `t-vmsplice` **+17**. **The gate found two
  things**: the dispatch-versus-table check named the missing row (counts 305 →
  306), and clippy caught an unnecessary `&mut` of a copied iovec array. Gate
  `build/gate-item313b.log` `GATE_EXIT=0`: stage 1 1340, x86_64 **328**, aarch64
  **324** (both +1), kunit 42/0 per arm, clippy unchanged at `162/168/393/272/3/1`.
  **Named**: **nothing is grafted** — both directions copy through a bounded
  scratch, so the zero-copy property is absent (a `vmsplice`+`splice` pipeline moves
  bytes twice here); a full destination or empty source answers `EAGAIN`, not a
  park; and `Role::Both` (FIFO `O_RDWR`) is treated as a write, unpinned.
  (§6.192, item 313)

 (`legacy.c/legacy2.c`): `eventfd(count)` honours the
  counter, comes back `F_GETFL O_RDWR` with `FD_CLOEXEC` clear, and **ignores its
  second argument entirely** (`0x7ffff` served, no effect) where `eventfd2(0, 0x99)`
  is `EINVAL`; `inotify_init()` comes back `F_GETFL` 0 with `FD_CLOEXEC` clear,
  where `inotify_init1(IN_CLOEXEC)` sets it. **The asymmetry is the item**: routing
  both spellings through one handler has exactly two outcomes and both are wrong —
  refuse the legacy caller's ignored second argument (`EINVAL` for a call Linux
  serves), or accept an unknown bit on the modern door (a descriptor whose `F_GETFL`
  disagrees with what was asked for, the §4.2 shape §6.176 closed). The modern door
  must validate; the legacy one must not look at the word at all. **Both numbers are
  x86_64-only** — the asm-generic table aarch64 uses never had the legacy spellings
  — so their aarch64 entries take pseudo-numbers (`64034`/`64035`, the file's own
  convention for 33 such calls) and the pin **states** that on aarch64 rather than
  printing nothing. **Two defects, both mine, both caught by the gate**: the aarch64
  arm first hardcoded x86_64's 290/294 (where aarch64 numbers them 19/26, so the
  *modern* doors looked broken — the claim was about the program, not the kernel,
  the same shape §6.185 warned about), and the number test still asserted
  `EVENTFD == 290` after that name was given the legacy value (the test doing its
  job on a rename; the same commit added this session's five new numbers to that
  list). `t-legacy-fds` **+14**, with the modern doors claimed on both machines as
  the reference point. Gate `build/gate-item314c.log` `GATE_EXIT=0`: stage 1 1340,
  x86_64 **329**, aarch64 **325** (both +1), kunit 42/0 per arm, clippy unchanged at
  `162/168/393/272/3/1`. **Named**: legacy `inotify_init` is unpinned on aarch64
  because it cannot be called there; and the census's other legacy numbers
  (`uselib`, `ustat`, `_sysctl`, `create_module`, the `*_module` family) are dead
  calls on modern Linux too, so `ENOSYS` is right and they stay undeclared.
  (§6.193, item 314)

`ENOSPC`, `pkey_free` of an unallocated key `EINVAL`,
  `PKEY_DISABLE_ACCESS`/`_WRITE` 1/2 with the pair served, `pkey_mprotect(key=-1)`
  taking `mprotect`'s own path. **The row that decides it: the protection is real**
  — memory mapped under a `PKEY_DISABLE_ACCESS` key faults a touching child with
  `SIGSEGV`. This kernel has **no PKU at all** — `CR4.PKE` never set, no PTE carries
  a protection-key field, no per-task `PKRU` — so serving these would hand a caller
  a zero for a boundary that is not there (`AGENTS.md` §3.2). Linux runs them only
  under `CONFIG_X86_INTEL_MEMORY_PROTECTION_KEYS`, so `ENOSYS` is what a libc
  already reads as "not available here", the shape `memfd_secret` has had since
  item 131. The row is now in the uapi gap table beside it, with the prerequisite
  written out (flags, `CR4.PKE`, per-task `PKRU`, page-table bits). **And a pin that
  was broken before this item touched it**: `t-enosys`'s hosted-run escape read
  `host_run() && r == -1` — "any refusal stands in" — but a current host *serves*
  `memfd_secret` (it answers fd 3), so the clause was always false and the host leg
  failed on two claims working as designed; fixed to `host_run()` alone. That had
  been in the file since `rseq` moved out, invisible because the host stage's report
  is easy to read past (the §6.183 shape: a gap whose stated reason had aged). The
  pin grows the three claims with per-machine numbers (x86_64 329/330/331,
  asm-generic 288/289/290). Two red runs before green, both clippy alone:
  `doc_lazy_continuation` 45 → 50 from a bulleted list inserted mid-sentence in the
  header, fixed by rewriting the paragraph rather than raising a ceiling. Gate
  `build/gate-item315d.log` `GATE_EXIT=0`: stage 1 1340, x86_64 **329**, aarch64
  **325**, kunit 42/0 per arm, clippy unchanged at `162/168/393/272/3/1`. **Named**:
  PKU itself is not implemented (the prerequisite list is its honest scope), and
  `pkey_mprotect`'s `EINVAL`-vs-`EFAULT` ordering for a bad address *and* a bad key
  is unpinned because without PKU there is nothing to pin it against.
  (§6.194, item 315)

 Measured on Linux 7.3.4
  (`tgsq.c/tgsq2.c/tgsq3.c/tgsq4.c/tgsq5.c`): `(tgid, tid)` naming
  one thread is served and the payload arrives on it; **a `tgid` from another group
  than the `tid` is `ESRCH`** — two live numbers can still be a malformed request;
  `tgid <= 0` or `tid <= 0` is `EINVAL` (malformed, not missing) where a positive
  number naming nothing is `ESRCH`; `sig == 0` is served and queues nothing;
  `sig > 64` / `NULL` record are `EINVAL` / `EFAULT`; and **`si_signo` in the record
  is not the sender's to choose** — the argument wins. **The pair agreeing is the
  claim the sibling has no analogue for.** Everything else is shared rather than
  restated (the `si_code`/authority rule, the record copy, `may_signal`) because a
  second copy of a signal rule is how two doors come to disagree; the difference is
  the last step, `send_signal_info` putting the copy on the **named thread's own**
  pending set. Two probe defects, both mine: the first probe **died of its own
  signal** (exit 138 — it queued `SIGUSR1` unblocked), and `-1` passed through a
  `usize` becomes `0xFFFFFFFF`, which the first pin run misread as a kernel
  divergence. **And an existing pin that had been failing on its host leg all
  along**: `t-rusage-switch` — `sched_yield` with nothing runnable is a no-op on
  Linux (measured: 200 yields leave `nvcsw` 2 → 2, `nivcsw` 0 → 0), so that claim
  needs the `host_run()` escape it never had; and the involuntary-switch bound of 10
  is **11** in a lane six TCG deep (the host preempts the guest's vCPU while it
  sleeps), so it moved to 25 **with both measurements written beside it** — a miss
  of one under contention is measuring the host, fifty is measuring the kernel.
  Gate `build/gate-item316b.log` `GATE_EXIT=0`: stage 1 1340, x86_64 **330**,
  aarch64 **326** (both +1), kunit 42/0 per arm, clippy unchanged at
  `162/168/393/272/3/1`. **Named**: a **sibling thread** is not pinned as a target
  (the pair's rule is proven with the caller's own numbers), and
  `RLIMIT_SIGPENDING`'s `EAGAIN` is shared with the sibling and not re-pinned.
  (§6.195, item 316)

 Measured on Linux 7.3.4
  (`aio.c/aio2.c/aio3.c/aio4.c`): `io_setup` writes a handle
  (`0`/`NULL` are `EINVAL`/`EFAULT`), `io_destroy` twice is `EINVAL`, a PREAD is
  served with the byte count in the event and `aio_data` returned **verbatim**, a
  bad context is `EINVAL` on every door, and `io_getevents` with too high a
  `min_nr` returns what **is** queued. **Three of those corrected a draft**: `struct
  iocb`'s offsets are not the header's field order (`aio_key`/`aio_rw_flags` share
  the word at 8, so opcode is at **16** and fildes at **20** — a draft read the
  opcode out of `aio_rw_flags` and made every request unknown); a first version
  **served `FSYNC`/`FDSYNC`/`NOOP`** because their names suggest work a synchronous
  kernel can do, and **Linux refuses all three** — a success for a refused call is
  the one thing §3.2 forbids, so the served set is `PREAD`/`PWRITE` as measured; and
  a bad descriptor was queued as an event carrying `-EBADF` where **Linux fails the
  submit**, which matters because an event means *the request ran*. The scope is
  the **synchronous subset** (§6.32's shape for `io_uring`): each `iocb` runs
  inside `io_submit`, a performance shape rather than an ABI one — the observed
  sequence is identical, only *when* the work happened differs. `t-aio` **+23**,
  including the opcode refusals and the **handle-gone** property (a second
  `io_destroy` is `EINVAL`, not a silent success — §6.90's class, which is why
  handles are never reused). **The gate caught three of my own defects**: an unused
  `AioContext::id`, three redundant casts in the pin, and — the one worth
  recording — **the `#[cfg(target_os = "none")]` gate on `io_uring` moved onto
  `aio`** when both declarations shared a prefix in a text replace, breaking the
  host build of the ring. Gate `build/gate-item317c.log` `GATE_EXIT=0`: stage 1
  1340, x86_64 **331**, aarch64 **327** (both +1), kunit 42/0 per arm, clippy
  unchanged at `162/168/393/272/3/1`. **Named**: `PREADV`/`PWRITEV` refused with
  `EINVAL` where Linux serves them given a real iovec (a gap *here*, not in Linux —
  use `io_uring`'s `READV`); `IOCB_FLAG_RESFD`/`IOPRIO` read past and ignored;
  `io_cancel` (210) still `ENOSYS`; and completions are never deferred, so
  `io_submit` may block where Linux's would not. (§6.196, item 317)

 Measured on Linux 7.3.4
  (`gd.c/gd2.c/gd3.c/gd4.c`): the same directory through both
  doors agrees on `d_ino`/`d_off`/`d_reclen` (every name short enough to round
  alike) but differs in layout — **18 bytes of header and no `d_type`** (name at 18)
  against 19 with a `d_type` (name at 19), so a reader using `struct dirent64` reads
  its name **one byte late**. A host unit test pins `reclen_of_legacy` beside
  `reclen_of` at the lengths where the rounding actually diverges (`reclen_of(5)`
  is 32, `reclen_of_legacy(5)` is 24) — a claim that the legacy record is *always*
  shorter is false. Everything else is **shared rather than restated** (`O_PATH`
  `EBADF`, the walk, the position, the short-buffer `EINVAL`): two copies of a
  directory walk is how two doors disagree about a position. **Two ordering
  defects**: the descriptor must be judged **before** the buffer — measured,
  `getdents(-1, NULL, 64)` is `EBADF`, not `EFAULT`, and the draft answered about
  the buffer; and the aarch64 arm of the pin **hardcoded x86_64's 217** where
  asm-generic numbers `getdents64` **61** — **the second time this session** (item
  314's pin records the first), caught by the aarch64 sweep. A third finding shaped
  the pin: the host's ext4 lists `.`/`..` and this kernel's ramfs does not (its
  `getdents64` is the same), so the claim is "every fixture name is listed and
  nothing invented is" — which entries a directory invents is the filesystem's
  answer, not a door's. `t-getdents` **+19**, including the layout, the position,
  all five refusals, and the twin's `d_type` as the contrast; it is **x86_64-only**
  and says so on aarch64. Gate `build/gate-item318c.log` `GATE_EXIT=0`: stage 1
  **1341** (up one, the new unit test), x86_64 **332**, aarch64 **328** (both +1),
  kunit 42/0 per arm, clippy unchanged at `162/168/393/272/3/1` — after two clippy
  rounds of my own (`int_plus_one`, and `dead_code` for `reclen_of_legacy`, allowed
  at the item **with its reason** because its only caller is machine-only). **Named**:
  `getdents` is x86_64-only (pseudo-number on aarch64, stated); `d_off` is the entry
  index rather than the filesystem's opaque cookie; and the `.`/`..` difference is
  the ramfs's existing shape, shared with its twin. (§6.197, item 318)

ther door does. **The answer shape is the first thing to measure, because
  it inverts the house convention**: a successful `kcmp` returns a pointer
  comparison — **`0` equal**, `1` the first lower, `2` the second lower, `3`
  equal-but-distinct — so `0` does **not** mean success and `1`/`2` both mean *not
  equal* with which one depending on address order and therefore **not being a
  contract**. The pin asserts equality or inequality and never a value; a first
  draft asserted `2` and failed on the host, where the order differs. Measured on
  Linux 7.3.4 (`kcmp.c/kcmp2.c/kcmp3.c`): `KCMP_FILE` — one fd
  `0`, `dup`'d fds `0`, two `open`s **not equal**; `KCMP_VM`/`FS`/`SIGHAND`/`IO` —
  self/self `0` and across `fork` **not equal** (`fork` copies, it does not share);
  `KCMP_FILES` self/self `0` while a descriptor inherited across `fork` is still the
  same open file; an unallocated descriptor `EBADF`, a type at `KCMP_TYPES` `EINVAL`,
  a pid naming nothing `ESRCH` — **including `0`**, which is not "the caller" here.
  **Two corrections the measurement made**: `KCMP_SYSVSEM` is **served** (a task's
  undo state is its group's, so self/self is `0` for any index — a draft refused it),
  and `KCMP_EPOLL_TFD` refuses on its **argument shape** (its `idx` is a `struct
  epoll_slot` pointer, so `NULL` is Linux's own `EFAULT` and a real one is `EINVAL`
  because this door does not import the struct). **The implementation reuses what
  the kernel has**: `Arc::as_ptr` on `File` is *exactly* the identity `KCMP_FILE`
  asks about (`dup` shares one, two `open`s do not), and the four group types ask
  the group's identity; two accessors were added (`fds_of`, `group_identity`)
  carrying the **identity** rather than a bool, because a bool would lose the
  distinction `KCMP_FILES` is asked for. `t-kcmp` **+21**. **The gate found five,
  all mine**: an unreachable `_` arm (the runtime guard is invisible to the
  compiler's exhaustiveness check) and **`KCMP_SYSVSEM` matched as a variable**
  because its `const` was missing — `non_snake_case` on a pattern that read as a
  normal catch-all, precisely the class the ratchet exists for. Gate
  `build/gate-item319b.log` `GATE_EXIT=0`: stage 1 **1341**, x86_64 **333**, aarch64
  **329**, kunit 42/0 per arm, clippy unchanged at `162/168/393/272/3/1`. **Named**:
  `KCMP_EPOLL_TFD` unserved (needs the epoll instance's target table);
  `KCMP_SYSVSEM` answers the group identity for every index (exact for every pair
  this kernel can make, an approximation in principle); and the `EPERM` path is not
  exercised by the pin. (§6.198, item 319)

 — measured on Linux 7.3.4
  (`cs.c/cs2.c/cs3.c`), **one does and four do not**:
  `nr_cache` **is** answerable (map the offset to a physical block via
  `extent_lookup`/`bmap_lookup`, ask `Cache::ready`); `nr_dirty`/`nr_writeback`
  have no accounting here because the block cache is **write-through**; and
  `nr_evicted`/`nr_recently_evicted` are **relative to the previous call on the
  same fd** (two back-to-back calls read `0`, a second descriptor to the same file
  also reads `0`), so they are a **per-descriptor delta this kernel keeps no
  record of** — that is the decisive field, since it cannot be derived, only
  accumulated. **Serving `nr_cache` and zeroing the rest is the tempting shape and
  it is the failure §3.2 names**: the zeros are not neutral — a memory-pressure
  daemon reads "nothing dirty, nothing evicted" and concludes the opposite of the
  truth, and a caller with a wrong shape has a fallback where a caller with a false
  *fact* does not. So it stays on the `ENOSYS` list beside `memfd_secret` and the
  `pkey_*` trio, with the prerequisite written out (an eviction and writeback
  accounting layer: residency per page, a dirty count, a writeback count, and a
  per-descriptor record of what was evicted since that descriptor last asked), and
  **pinned** in `t-enosys` (+1) rather than left as a doc sentence. Also measured
  and recorded: `off`/`len` need not be page-aligned, `NULL` range or stat is
  `EFAULT`, a bad descriptor `EBADF`, and **`flags` must be 0** — every nonzero
  word, *including the documented `CACHE_STAT_F_ALL`*, is `EINVAL`. Gate
  `build/gate-item320b.log` `GATE_EXIT=0`: stage 1 **1341**, x86_64 **333**,
  aarch64 **329**, kunit 42/0 per arm, clippy unchanged at `162/168/393/272/3/1`.
  **Named**: `nr_cache` is answerable and is not answered (the natural first step
  *if* the accounting layer is ever built); `CACHE_STAT_F_ALL` is not distinguished
  from any other nonzero word (Linux's own shape); and the `.cstat_size` argument
  a served implementation would have to honour is part of the prerequisite.
  (§6.199, item 320)
- **A live mapping keeps its inode number, so a lazily-read page survives `unlink`** (item 321,
  §6.200). The user's report: `apk upgrade` in the guest, `Ctrl+C` while `libcrypto3` was being
  replaced, and `apk` died with `error 14` — an instruction fetch from a page of
  `/usr/lib/libcrypto.so.3` that had **never been brought in**, with both its neighbours mapped.
  §6.72 had closed the descriptor half of §6.71a (a handle names an incarnation, a recycled number
  answers `ESTALE`); the mapping half was never closed, because a mapping also outlives its name and
  asks for its pages long after `mmap` returned. Three probes
  (`t.c/touch.c/norecycle.c`) pinned the two conditions exactly: the page must
  be **not yet resident** *and* the number **recycled** — either alone is fine. The fix is a pin the
  mapping holds: `Inode::hold_number`/`release_number` (defaulted to nothing, taken by `FilePages::new`
  and released in its `Drop`, so a `fork` shares one claim; renamed from `pin_mapping`/`unpin_mapping`
  in `cc8fe6f` when a descriptor became a holder too - item 365), and `Core` gained `pinned`/`orphaned`/
  `ready` — `unlink` at zero links marks a pinned number orphaned instead of freeing it, and
  `release_number` only queues it (`Drop` runs inside the task table's critical section, where parking
  is a stopped machine, §6.181); `drain_ready` frees the queue from task context only
  (`alloc_inode`, `unlink`). Pins: `a_mapping_keeps_its_number_out_of_the_allocator_until_it_goes`
  (counterfactual reddens exactly it, 831 of 832) plus the cost claim
  `an_unmapped_file_still_frees_its_number_at_unlink`, and the guest probe that failed before
  (`FAIL: untouched page faulted with signal 11`, `PROBE_RC=1`) now passes
  (`ok: untouched page still readable (0x5a)`, `PROBE_RC=0`). **Named**: an orphan's blocks are freed
  only when something next allocates or unlinks, so a mapping that lives to the end of the mount keeps
  them — Linux's orphan list behaves the same, minus its periodic `ext4_orphan_cleanup` at mount.
- **A page wholly past the end of a mapped file is `SIGBUS`, not zeros** (item 322, §6.201). Linux's
  rule, measured on 7.2.11 (`p.c/scope.c/g.c`) and per object kind: a page **wholly**
  past EOF of an ordinary file — private *or* shared, read *or* write — and of a `memfd` raises
  `SIGBUS` with `si_code` **`BUS_ADRERR`** (2); a byte **inside** the file's last partial page past its
  data reads zero with no fault; a **System V segment's** past-end page is zeros on read and `SIGSEGV`
  on write, so the rule is the file-backed objects' and not the fault path's. This kernel answered the
  first case with **zeros and no fault at all**: ext4's `read_at` returns `Ok(0)` at or past the size
  (`src/vfs/ext4/mod.rs:2064`) and `FilePages::frame_at`'s loop read that as the short read the tail is,
  so the zero frame was mapped. (A previous note and my own inventory called this "`SIGSEGV` where
  Linux has `SIGBUS`" — the measurement corrected that, and the difference is the point: zeros look
  like data.) An `Option<usize>` cannot say it, so both ends of the seam grew an answer: `MappedObject
  `::page_at` answers `PageFetch::{Frame,Absent,BeyondEnd}` (defaulted from `frame_at`, so every other
  object keeps today's shape) and `FilePages` overrides it, asking `metadata().size` **before** spending
  a frame; `FaultAnswer` gained `ObjectEnd` beside `Resolved`/`Refused`/`OutOfMemory`, carried out of
  `claim_object_page` by a `Claim` enum (that call runs outside the table borrow, §10.5) and turned into
  `FaultKind::ObjectEnd` — the one row no vector and no `ESR_EL1` class produces — which `signal_for_kind`
  maps to `SIGBUS` and `fault_record` to `BUS_ADRERR`. Both machines carry it to the tail they already
  had, changing only the kind. Pins in `t-mmap-file-lazy`: the forked child's status must be signal 7,
  a second child reports `si_code == 2`, and the positive control still reads a zero past the data in
  the last page without faulting. **Named**: a `memfd`'s page past its length is measured as `SIGBUS`
  too and is deliberately not moved yet (`Memfd::ensure_page` grows on any fault, so wiring it in would
  replace "grows when Linux would not" with "cannot grow at all"); an I/O error on a mapped page still
  ends as `SIGSEGV`, since Linux's `SIGBUS`/`BUS_OBJERR` needs its own `si_code` row.

 (`data()`'s gate refuses it), and a caller still holding the old
handle keeps its own `Arc` and still gets the refusal `a_recycled_inode_number_refuses_the_old_handle`
pins. Only the one number's keys are scanned (`range((ino, 0)..=(ino, u32::MAX))`), so the work does
not scale with the volume's inode count. Pin: `the_handle_cache_does_not_grow_without_a_bound`
(`<= 8` entries after twenty cycles, counterfactual `1 -> 21`). **Named**: the map still grows with
the number of *distinct* numbers asked for, up to the volume's inode count — a cache bounded by the
thing it caches, which is the intended shape.

 (`crates/vm/src/lib.rs`), the HAL's `try_map` answers it,
x86_64 maps `FrameAllocationFailed` to `NoFrame`, aarch64 gained a fallible walker
(`try_map_page`/`try_walk_to`/`try_next_table`, leaving the asserting path for the kernel's own plan),
and six doors were corrected: `mmap` `ENOMEM`, a fault `OutOfMemory` (→ §8.0.1's OOM kill rather than
the `SIGSEGV` a process used to take for a fault the machine caused), `populate_in` `OutOfMemory`,
`brk` `ENOMEM` for both, `execve`'s image and stack `ENOMEM` vs `ENOEXEC`. The kernel's own plan still
asserts — a kernel that cannot build its boot tables has nothing left to answer with. Pins:
`sched.taken_page_returns_claimed_frame` (§4ai's arm) and
`sched.a_missing_page_table_frame_ends_the_process`; the counterfactual is folding `NoFrame` back into
the old answer, which reddens exactly the second case with `…not reported as memory: Resolved`.
**Named**: the allocator's own failure path is untouched — Rust's default `handle_alloc_error` still
panics under `panic = "abort"` and there is no `#[alloc_error_handler]`, so a `Vec`/`BTreeMap` growth
that fails (the VMA table, bounded at `/proc/sys/vm/max_map_count`'s 65 530) still ends the machine.

 (`mm::allocation_failed_line`) and writes it with
`console::write_bytes`, then `hal::halt()`. **It deliberately does not end the process**: the handler
runs at whatever depth the failing allocation was made — inside a `with_table` borrow, a filesystem
borrow, an interrupt holding a lock a preempted task owns — and `schedule` refuses to switch inside a
live `&mut Table` by design (§6.181), so a kill here would turn one death into a second panic on an
already-borrowed table. The shape that does kill a process is §8.0.1's, reached from the fault path
where the context is known. Measured firing on a 1 GiB machine with 4 × 225 MiB held plus 20 000
mappings and 60 000 descriptors (`squeeze5.sh`): `heap: no frames left for order 9
(1245184 bytes requested)` → `mpos: heap exhausted: …` → `mpos: allocation failed: 1245184 bytes aligned
8 (the machine stops here; docs/notes/ 8.0.5)`, with no `KERNEL PANIC` where the third line used to be.
Pin: `the_alloc_error_handlers_line_names_the_request` (host, exact bytes). **Still open**: making
exhaustion survivable is fallible collections end to end — `try_reserve`-shaped growth on the paths a
process can steer, starting with the VMA table (`src/mm/vma.rs:775`, bounded at 65 530). This item is the
honesty half, not the fix.

 (`ENOMEM` at the syscall);
  each line's numeric prefix is laid out in a 96-byte stack buffer instead of a `format!` per line; the
  snapshot is `Arc<Vec<u8>>` (no second full copy); and `ProcFile` gained
  `large: Option<LargeGenerator>` so a body whose length the reading program decides can refuse. `maps`,
  `smaps`, `numa_maps`, `smaps_rollup` were wired to it and their old `Option<String>` constructors
  deleted. Pins: `a_body_the_machine_cannot_afford_is_refused_not_truncated`,
  `a_generated_file_carries_its_body_generators_refusal_to_the_reader` — removing the budget check and
  the `large` arm reddens exactly those two (834 pass / 2 fail). **Corrected the same round**: the
  arithmetic that pointed here (1245184 = 622592 × 2 = a `String` from 608 KiB ≈ 20 000 `maps` lines) does
  **not** identify the allocation — a probe making 20 000 adjacent `MAP_ANONYMOUS` calls reads a **626-byte**
  `maps`, because adjacent ranges merge, so §8.0.5's 1 245 184-byte request is still unnamed. The fallible
  body is real work on a real shape; the machine-level `ENOMEM` answer is not yet measured end to end.
  **Still open**: the heap is not survivable in general — the rest of §8.0.5's remainder stands.

245184`, §8.0.6) is now a refusal and 60 000 descriptors open
on a fragmented 1 GiB machine. What is *not* done is the shape: a flat `Vec` asks for
one contiguous block, so its largest ask grows with the table, where Linux's radix
tree asks for small nodes and never needs contiguity. The refactor's contract - every
method and the measured reason it has - is the checklist at the end of
`docs/notes/08-security-hardening.md` §8.0.6; a chunked table of 1024 slots per block
(8 KiB, order 1) is the shape to build, with a host test that opens and closes more
descriptors than one block holds and still reuses numbers lowest-first.

erve`d, and the release queue parks that. Pin:
`take_all_hands_descriptors_over_in_blocks` (`[1024, 1024, 455]` for 2500). Machine:
the probe now reads the 1.7 MB `maps` body eight times, holds 60 000 descriptors and
60 000 pipes, exits, and the machine is alive with no `allocation failed` line - the
end of the §8.0.6 thread that began at `allocation failed: 1245184`.