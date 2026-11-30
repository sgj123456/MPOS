#!/bin/bash
# Probe for §3.92 (item 417): the directory index (htree) entry limit and a
# name inserted into a real indexed directory.
#
# What is measured, all with e2fsprogs and no root/loop device:
#   * a 1 KiB-block volume's htree root records limit 124 and an intermediate
#     index block records limit 127 (`debugfs htree_dump` prints both - the
#     numbers the driver's `dx_root_limit`/`dx_node_limit` must compare
#     against; being one low refused every real index and made every insert
#     fall back to the linear walk),
#   * `e2fsck -fyD` builds the index: a few thousand names leave
#     `Indirect levels: 0` (root -> leaves); nine thousand give
#     `Indirect levels: 1` (root -> two nodes -> leaves),
#   * the driver's insert into that tree leaves an image `e2fsck -fn` calls
#     clean and `htree_dump` still describes the same two-node root.
#
# The driver tests that read these images are
#   MPOS_EXT4_HTREE_IMG     -> an_indexed_directory_is_probed_against_the_limit_the_format_records
#   MPOS_EXT4_HTREE_RW_IMG  -> a_name_added_to_an_indexed_directory_is_written_into_the_leaf_the_index_names
#   MPOS_EXT4_HTREE2_IMG    -> a_directory_index_two_levels_deep_is_walked (section §S below)
#   MPOS_EXT4_HTREE2_RW_IMG -> a_name_added_to_a_two_level_index_is_written_into_its_leaf
set -u
DIR=${1:-build/xprobe-htree}
mkdir -p "$DIR"
IMG="$DIR/htree.img"
RW="$DIR/htree-rw.img"

if [ ! -f "$IMG" ]; then
    truncate -s 134217728 "$IMG"
    mke2fs -q -F -t ext4 -b 1024 -I 256 \
        -O dir_index,^has_journal,^metadata_csum,^orphan_file,^ea_inode "$IMG"
    debugfs -w -R "mkdir d" "$IMG" >/dev/null 2>&1
    CMDS="$DIR/writes.cmds"
    : > "$CMDS"
    echo "cd /d" >> "$CMDS"
    for i in $(seq 0 8999); do
        printf 'x' > "$DIR/f$i"
        printf 'write %s f%05d\n' "$DIR/f$i" "$i" >> "$CMDS"
    done
    debugfs -w -f "$CMDS" "$IMG" >/dev/null 2>&1
    rm -f "$DIR"/f[0-9]*
    # debugfs writes do not build an index; e2fsck's -D does the job Linux's
    # own directory optimizer does.
    e2fsck -fyD "$IMG" > "$DIR/mk.log" 2>&1
    echo "  built: $(e2fsck -fn "$IMG" >/dev/null 2>&1; echo rc=$?)"
fi

echo "== §R the directory index: its entry limit, and an insert into a real tree =="
BLOCK=$(dumpe2fs -h "$IMG" 2>/dev/null | awk -F: '/Block size/{gsub(/ /,"",$2);print $2}')
echo "  block size $BLOCK, inode size $(dumpe2fs -h "$IMG" 2>/dev/null | awk -F: '/Inode size/{gsub(/ /,"",$2);print $2}')"
echo "  names: $(debugfs -R 'ls -l /d' "$IMG" 2>/dev/null | grep -c '^-')"
debugfs -R "htree_dump d" "$IMG" 2>/dev/null | grep -E "Indirect levels|Number of entries \(limit\)|Entry #" | head -8 | sed 's/^/  /'
if e2fsck -fn "$IMG" > "$DIR/htree-fn.log" 2>&1; then rc=0; else rc=$?; fi
echo "  e2fsck -fn: rc=$rc"
cp "$IMG" "$RW"
echo "  driver pins:"
echo "    MPOS_EXT4_HTREE_IMG=$IMG"
echo "    MPOS_EXT4_HTREE_RW_IMG=$RW   (the insert test writes into this copy; recreate it per run)"
echo "  referee: after the insert test, e2fsck -fn on \$MPOS_EXT4_HTREE_RW_IMG must be rc 0 and"
echo "  htree_dump must still say 'Indirect levels: 1' with the same two root entries."

# ---------------------------------------------------------------------------
# §S - a directory index two levels deep (indirect_levels = 2, the format's
# `largedir` upper bound).
#
# The 9000-name image above is a one-level index: root -> nodes -> leaves. The
# driver has carried HTREE_MAX_LEVELS = 2 since item 417, but no real image had
# ever been two levels deep, so the walk and the split path were only ever
# measured against one level. e2fsck builds the one-level image itself; the
# two-level one has to be wrapped by hand: the root's single node entry moves
# one level down into a new interior node, the root keeps one entry that names
# it, and the `largedir` incompat bit (0x4000) is set. e2fsck then accepts the
# shape (rc 0) and htree_dump prints `Indirect levels: 2`.
# ---------------------------------------------------------------------------
echo
echo "== §S a directory index two levels deep (largedir) =="
D2="$DIR/htree2.img"
D2W="$DIR/htree2-rw.img"
cp "$IMG" "$D2"
python3 - "$D2" <<'PYCRAFT'
import struct, subprocess, sys
img = sys.argv[1]
def dbg(cmd, image=img):
    out = subprocess.run(['debugfs', '-R', cmd, image], capture_output=True, text=True).stdout
    return out.strip()
d = bytearray(open(img, 'rb').read())
sb = 1024
bs = 1024 << struct.unpack_from('<I', d, sb + 24)[0]
first = struct.unpack_from('<I', d, sb + 20)[0]
bpg = struct.unpack_from('<I', d, sb + 32)[0]
itab = struct.unpack_from('<I', d, (first + 1) * bs + 8)[0]
ino = 12
rec = itab * bs + (ino - 1) * 256
size, blocks = struct.unpack_from('<I', d, rec + 4)[0], struct.unpack_from('<I', d, rec + 28)[0]
root = int(dbg('bmap d 0'))
rb = root * bs
assert d[rb + 28] == 1, 'hashed index'
levels = d[rb + 30]
assert levels == 1, 'a one-level index to wrap'
count = struct.unpack_from('<H', d, rb + 34)[0]
block0 = struct.unpack_from('<I', d, rb + 36)[0]
children = [(0, block0)]
for i in range(1, count):
    h, b = struct.unpack_from('<II', d, rb + 40 + (i - 1) * 8)
    children.append((h, b))
# walk the extent tree to its last leaf
def tree(at):
    magic, n, mx, depth = struct.unpack_from('<HHHH', d, at)
    assert magic == 0xf30a
    if depth == 0:
        return [(at, struct.unpack_from('<H', d, at + 2)[0])]
    leaves = []
    for i in range(struct.unpack_from('<H', d, at + 2)[0]):
        q = at + 12 + i * 12
        lo, hi, _unused = struct.unpack_from('<IHH', d, q + 4)
        leaves += tree((lo | (hi << 32)) * bs)
    return leaves
leaves = tree(rec + 40)
leaf, n = leaves[-1]
maxe = struct.unpack_from('<H', d, leaf + 4)[0]
assert n < maxe, 'room for one more extent'
free = int(dbg('ffb 1').split()[-1])
g = (free - first) // bpg
gd_size = 64
gd = (first + 1) * bs + g * gd_size
bit = (free - first) % bpg
bb = struct.unpack_from('<I', d, gd)[0]
d[bb * bs + bit // 8] |= 1 << (bit % 8)
struct.pack_into('<H', d, gd + 12, struct.unpack_from('<H', d, gd + 12)[0] - 1)
struct.pack_into('<I', d, sb + 12, struct.unpack_from('<I', d, sb + 12)[0] - 1)
# one more logical block, mapped to the free block
new_logical = size // bs
q = leaf + 12 + n * 12
struct.pack_into('<IHH', d, q, new_logical, 1, 0)
struct.pack_into('<II', d, q + 8, free, 0)
struct.pack_into('<H', d, leaf + 2, n + 1)
struct.pack_into('<I', d, rec + 4, size + bs)
struct.pack_into('<I', d, rec + 28, blocks + bs // 512)
# the new interior node: the root's old children become its entries
nb = free * bs
d[nb:nb + bs] = bytes(bs)
struct.pack_into('<IHH', d, nb, 0, bs, 0)          # the 8-byte fake dirent
struct.pack_into('<HH', d, nb + 8, 127, count)     # the node limit the format records
struct.pack_into('<I', d, nb + 12, block0)         # entry 0: the first child
for i in range(1, count):
    h, b = children[i]
    struct.pack_into('<II', d, nb + 16 + (i - 1) * 8, h, b)
# the root keeps one entry, naming the new node; the walk is now two deep
struct.pack_into('<B', d, rb + 30, 2)
struct.pack_into('<H', d, rb + 34, 1)
struct.pack_into('<I', d, rb + 36, new_logical)
d[rb + 40:rb + 56] = bytes(16)
# and the format needs the incompat bit it names for this shape
inc = struct.unpack_from('<I', d, sb + 96)[0]
struct.pack_into('<I', d, sb + 96, inc | 0x4000)
open(img, 'wb').write(d)
print('  wrapped: root entry 0 -> logical %d (block %d), children %s'
      % (new_logical, free, [b for _, b in children]))
PYCRAFT
if e2fsck -fn "$D2" > "$DIR/htree2-fn.log" 2>&1; then rc=0; else rc=$?; fi
echo "  e2fsck -fn: rc=$rc"
debugfs -R "htree_dump d" "$D2" 2>/dev/null | sed -n '1,12p' | sed 's/^/  /'
debugfs -R "stat <12>" "$D2" 2>/dev/null | grep -E "Size:|Blockcount"
cp "$D2" "$D2W"
echo "  driver pins:"
echo "    MPOS_EXT4_HTREE2_IMG=$D2"
echo "    MPOS_EXT4_HTREE2_RW_IMG=$D2W   (the insert test writes into this copy; recreate it per run)"
echo "  referee: after the insert test, e2fsck -fn on \$MPOS_EXT4_HTREE2_RW_IMG must be rc 0 and"
echo "  htree_dump must still say 'Indirect levels: 2' with the root naming one node."

# ---- §3.101/§3.102: an indexed directory on a metadata_csum volume, and a
# virgin inode group -----------------------------------------------------
#
# §3.101 measured that `metadata_csum` reserves 8 bytes at the end of every
# *index* block (`dx_tail`), so the root limit is 123 and a node's 126 - the
# shape the driver had never seen. §3.102 measured that `mke2fs` leaves most
# groups' inode tables/bitmaps uninitialized and the first allocation from one
# must lay them down. Both are one image recipe: 9000 names fill groups 0-4,
# so the next inode comes out of a virgin group.
DXC="$DIR/dxc"
mkdir -p "$DXC"
CSUM="$DXC/metacsum.img"
EAGER="$DXC/eager.img"
printf 'a\n' > "$DXC/name.txt"
for pair in "$CSUM" "$EAGER"; do
  truncate -s 128M "$pair"
  mke2fs -q -F -t ext4 -b 1024 -I 256 -O dir_index,^has_journal "$pair"
  debugfs -w -R "mkdir d" "$pair" >/dev/null 2>&1
  debugfs -w -R "write $DXC/name.txt a" "$pair" >/dev/null 2>&1
  : > "$DXC/cmds"
  echo "cd /d" >> "$DXC/cmds"
  for i in $(seq 0 8999); do
    printf 'write %s f%04d\n' "$DXC/name.txt" "$i" >> "$DXC/cmds"
  done
  debugfs -w -f "$DXC/cmds" "$pair" >/dev/null 2>&1
  e2fsck -fyD "$pair" >/dev/null 2>&1
  if e2fsck -fn "$pair" > "$DXC/fn.log" 2>&1; then rc=0; else rc=$?; fi
  echo "  $(basename "$pair"): e2fsck -fn rc=$rc"
  debugfs -R "htree_dump d" "$pair" 2>/dev/null | sed -n '1,8p' | sed 's/^/  /'
  dumpe2fs -h "$pair" 2>/dev/null | grep -E "Free blocks|Block size|Inode size|Checksum type|文件系统特性" | sed 's/^/  /'
done
CSUMW="$DXC/metacsum-rw.img"
EAGERW="$DXC/eager-rw.img"
cp "$CSUM" "$CSUMW"
cp "$EAGER" "$EAGERW"
echo "  driver pins:"
echo "    MPOS_EXT4_HTREE_CSUM_IMG=$CSUM"
echo "    MPOS_EXT4_HTREE_CSUM_RW_IMG=$CSUMW   (the create/split test writes this copy)"
echo "    MPOS_EXT4_UNINIT_IMG=$EAGERW         (the uninit-group test writes this copy)"
echo "  referee: after each test, e2fsck -fn on its copy must be rc 0."
