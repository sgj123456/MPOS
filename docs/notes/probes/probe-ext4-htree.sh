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

# ---- §3.105: a two-level index on a metadata_csum volume ------------------
#
# The §3.101 image's root still names leaves directly: one level, with two
# leaf parents. Wrapping that root in one more interior node makes the tree
# two levels deep, which is what `largedir` looks like - and on a
# `metadata_csum` volume every rewritten block has three tails to keep right
# (the leaf trailer, the index `dx_tail`, and the extent block's checksum).
# The format cannot be built from names alone at this size (a root fills only
# after 127 node children, which needs ~270 000 names), so the wrap is crafted:
# append one logical block to the directory's last extent, write the node,
# make the root name it, and restamp superblock/gdt/bitmap/inode/extent/dx
# checksums exactly as the crate's csum.rs does for each.
D2C="$DIR/d2c"
mkdir -p "$D2C"
MC2="$D2C/mc2.img"
cp "$CSUM" "$MC2"
python3 - "$MC2" <<'PY'
import struct, subprocess, sys

img = sys.argv[1]
def debugfs(command):
    out = subprocess.run(["debugfs", "-R", command, img], capture_output=True, text=True)
    return out.stdout.strip()

def crc32c(seed, data):
    crc = seed
    for b in data:
        crc ^= b
        for _ in range(8):
            crc = (crc >> 1) ^ 0x82F63B78 if crc & 1 else crc >> 1
    return crc & 0xFFFFFFFF

d = bytearray(open(img, "rb").read())
sb = 1024
bs = 1024 << struct.unpack_from("<I", d, sb + 24)[0]
first = struct.unpack_from("<I", d, sb + 20)[0]
bpg = struct.unpack_from("<I", d, sb + 32)[0]
dsize = struct.unpack_from("<H", d, sb + 254)[0] or 32
incompat = struct.unpack_from("<I", d, sb + 96)[0]
seed = struct.unpack_from("<I", d, sb + 624)[0]
gd0 = (first + 1) * bs
itab = struct.unpack_from("<I", d, gd0 + 8)[0]
inode_size = 256  # the §3.101 recipe writes 256-byte inodes
rec = itab * bs + 11 * inode_size
root = int(debugfs("bmap d 0")) * bs
free = int(debugfs("ffb 1").split()[-1])
g = (free - first) // bpg
gd = gd0 + g * dsize
bit = (free - first) % bpg
bb = struct.unpack_from("<I", d, gd)[0]

def stamp_dx(page, entries_at, limit, count):
    tail = entries_at + limit * 8
    s = crc32c(seed, struct.pack("<I", 12))
    s = crc32c(s, struct.pack("<I", struct.unpack_from("<I", d, rec + 100)[0]))
    s = crc32c(s, page[: entries_at + count * 8])
    s = crc32c(s, page[tail : tail + 4])
    s = crc32c(s, bytes(4))
    struct.pack_into("<I", page, tail + 4, s)

bitmap = bytearray(d[bb * bs : (bb + 1) * bs])
if bitmap[bit // 8] >> (bit % 8) & 1:
    sys.exit("the free block's bit is not clear")
bitmap[bit // 8] |= 1 << (bit % 8)
d[bb * bs : (bb + 1) * bs] = bitmap
struct.pack_into("<H", d, gd + 12, struct.unpack_from("<H", d, gd + 12)[0] - 1)
struct.pack_into("<I", d, sb + 12, struct.unpack_from("<I", d, sb + 12)[0] - 1)

size = struct.unpack_from("<I", d, rec + 4)[0]
blocks = struct.unpack_from("<I", d, rec + 28)[0]
gen = struct.unpack_from("<I", d, rec + 100)[0]
if d[root + 28] != 1 or d[root + 30] != 1:
    sys.exit("the root is not a one-level index")
count = struct.unpack_from("<H", d, root + 34)[0]
b0 = struct.unpack_from("<I", d, root + 36)[0]
children = [(0, b0)] + [
    struct.unpack_from("<II", d, root + 40 + (i - 1) * 8) for i in range(1, count)
]

def leaves(at):
    _, n, _, depth = struct.unpack_from("<HHHH", d, at)
    if depth == 0:
        return [(at, struct.unpack_from("<H", d, at + 2)[0])]
    out = []
    for i in range(n):
        q = at + 12 + i * 12
        lo, hi = struct.unpack_from("<II", d, q + 4)
        out += leaves((lo | (hi << 32)) * bs)
    return out

leaf, n = leaves(rec + 40)[-1]
q = leaf + 12 + (n - 1) * 12
lb = struct.unpack_from("<I", d, q)[0]
rawlen = struct.unpack_from("<H", d, q + 4)[0] & 0x7FFF
lo, hi = struct.unpack_from("<II", d, q + 8)
start = lo | (hi << 32)
if lb + rawlen != size // bs or start + rawlen != free:
    sys.exit("the last extent does not end where the free block starts")
struct.pack_into("<H", d, q + 4, rawlen + 1)  # one more block, still written
struct.pack_into("<I", d, rec + 4, size + bs)
struct.pack_into("<I", d, rec + 28, blocks + bs // 512)
newlog = size // bs

node = free * bs
d[node : node + bs] = bytes(bs)
struct.pack_into("<IHH", d, node, 0, bs, 0)
struct.pack_into("<HH", d, node + 8, 126, count)
struct.pack_into("<I", d, node + 12, b0)
for i in range(1, count):
    struct.pack_into("<II", d, node + 16 + (i - 1) * 8, children[i][0], children[i][1])
struct.pack_into("<B", d, root + 30, 2)  # two levels
struct.pack_into("<H", d, root + 34, 1)
struct.pack_into("<I", d, root + 36, newlog)
d[root + 40 : root + bs] = bytes(bs - 40)

page = bytearray(d[root : root + bs])
stamp_dx(page, 32, 123, 1)
d[root : root + bs] = page
page = bytearray(d[node : node + bs])
stamp_dx(page, 8, 126, count)
d[node : node + bs] = page

page = bytearray(d[rec : rec + 256])
page[124] = page[125] = page[130] = page[131] = 0
s = crc32c(seed, struct.pack("<I", 12))
s = crc32c(s, struct.pack("<I", gen))
c = crc32c(s, page)
struct.pack_into("<H", page, 124, c & 0xFFFF)
struct.pack_into("<H", page, 130, c >> 16)
d[rec : rec + 256] = page

s = crc32c(seed, struct.pack("<I", 12))
s = crc32c(s, struct.pack("<I", gen))
struct.pack_into("<I", d, leaf + bs - 4, crc32c(s, d[leaf : leaf + bs - 4]))

c = crc32c(seed, d[bb * bs : bb * bs + bpg // 8])
struct.pack_into("<H", d, gd + 24, c & 0xFFFF)
struct.pack_into("<H", d, gd + 56, c >> 16)
desc = bytearray(d[gd : gd + dsize])
desc[30] = desc[31] = 0
c = crc32c(crc32c(seed, struct.pack("<I", g)), desc)
struct.pack_into("<H", d, gd + 30, c & 0xFFFF)
struct.pack_into("<I", d, sb + 96, incompat | 0x4000)  # largedir: depth 2 is allowed
page = bytearray(d[sb : sb + 1024])
page[1020:1024] = bytes(4)
struct.pack_into("<I", d, sb + 1020, crc32c(0xFFFFFFFF, page[:1020]))
open(img, "wb").write(d)
print("  crafted: root logical 0 -> node logical %d (block %d), size %d" % (newlog, free, size + bs))
PY
if e2fsck -fn "$MC2" > "$D2C/fn.log" 2>&1; then rc=0; else rc=$?; fi
echo "  mc2: e2fsck -fn rc=$rc"
tail -2 "$D2C/fn.log" | sed 's/^/  /'
debugfs -R "htree_dump d" "$MC2" 2>/dev/null | sed -n '1,10p' | sed 's/^/  /'
MC2W="$D2C/mc2-rw.img"
cp "$MC2" "$MC2W"
echo "  driver pins:"
echo "    MPOS_EXT4_HTREE_CSUM2_IMG=$MC2"
echo "    MPOS_EXT4_HTREE_CSUM2_RW_IMG=$MC2W   (the two-level split test writes this copy)"

# §3.106: the index's own checksum fold, measured on e2fsprogs' blocks rather
# than assumed. An index page ends in an 8-byte `dx_tail` (four reserved bytes,
# then the checksum). The fold is `crc32c` seeded with `s_checksum_seed` (at
# byte 624 of the grown superblock), then the directory's inode number and
# generation, then exactly `entries_at + count*8` bytes of the page (the used
# entries - a spare slot beyond the last entry is not folded), then the tail's
# four reserved bytes, then one zero word. The answer is the last four bytes of
# the page. Every index block of §3.105's image must reproduce its stored word.
BAD="$D2C/metacsum-bad.img"
cp "$CSUM" "$BAD"
python3 - "$MC2" "$BAD" <<'PY'
import struct, sys, shutil

def crc32c(data, crc=0):
    poly = 0x82F63B78
    for b in data:
        crc ^= b
        for _ in range(8):
            crc = (crc >> 1) ^ (poly & -(crc & 1))
    return crc & 0xFFFFFFFF

def le32(d, o):
    return struct.unpack_from("<I", d, o)[0]

def le16(d, o):
    return struct.unpack_from("<H", d, o)[0]

img = sys.argv[1]
d = open(img, "rb").read()
bs = 1024
seed = le32(d, 1024 + 624)
itab = le32(d, 2048 + 8)
gen = le32(d, itab * bs + 11 * 256 + 100)
checked = 0
bad = 0

def fold(page, entries_at):
    count = le16(page, entries_at + 2)
    limit = le16(page, entries_at)
    tail = entries_at + limit * 8
    end = entries_at + count * 8
    s = crc32c(struct.pack("<I", 12), seed)
    s = crc32c(struct.pack("<I", gen), s)
    s = crc32c(page[:end], s)
    s = crc32c(page[tail : tail + 4], s)
    return crc32c(b"\0\0\0\0", s), tail

# The index names its children by *logical* block; the page lives at the
# physical block the directory's extent tree maps that logical block to.
rec = itab * bs + 11 * 256
depth = struct.unpack_from("<H", d, rec + 46)[0]
assert depth == 1, "the probe image's directory is one extent level"

def extents_of(leaf):
    """The data extents a depth-1 index leaf names: (block, len, start)."""
    hdr = leaf * bs
    assert struct.unpack_from("<H", d, hdr)[0] == 0xF30A
    out = []
    for i in range(struct.unpack_from("<H", d, hdr + 2)[0]):
        at = hdr + 12 + i * 12
        out.append((le32(d, at), struct.unpack_from("<H", d, at + 4)[0], le32(d, at + 8)))
    return out

extents = []
for i in range(struct.unpack_from("<H", d, rec + 42)[0]):
    at = rec + 52 + i * 12
    extents += extents_of(le32(d, at + 4))
extents.sort()

def phys(logical):
    for ee_block, ee_len, start in extents:
        if ee_block <= logical < ee_block + ee_len:
            return start + logical - ee_block
    raise SystemExit("logical %d is not in the extent tree" % logical)

def walk(logical, entries_at, level):
    global checked, bad
    block = phys(logical)
    page = d[block * bs : (block + 1) * bs]
    want, tail = fold(page, entries_at)
    stored = le32(page, tail + 4)
    checked += 1
    if want != stored:
        bad += 1
        print("  fold mismatch at index block %d: %#x != stored %#x" % (block, want, stored))
    count = le16(page, entries_at + 2)
    if level:
        # Entry 0's block field sits at entries_at + 4 for the root (the
        # count/limit alias occupies its hash slot) and at entries_at + 4 for
        # a node too; real entries start at index 1.
        walk(le32(page, entries_at + 4), 8, level - 1)
        for at in range(1, count):
            walk(le32(page, entries_at + at * 8 + 4), 8, level - 1)

walk(0, 32, 2 if le16(d, phys(0) * bs + 30) else 1)
print("  index tails: %d checked, %d disagree" % (checked, bad))
PY
echo "  a clean copy for the corruption pin (the test flips the cached root's"
echo "  stored dt_checksum itself, after proving the clean index walks):"
echo "    MPOS_EXT4_HTREE_CSUM_BAD_IMG=$BAD"

# ---- §3.109: a full one-level index root (root directory itself) --------
# The pin needs the root directory's own index *full*: 123 leaf entries, so
# count == limit and the next long name splits a leaf and then the root. A
# 1 KiB block holds three of the 250-byte names below, so 369 of them are
# exactly 123 leaves; `e2fsck -fyD` builds the one-level root (levels 0,
# count 123, limit 123) and the image is clean before the pin touches it.
RF=$PWD/build/xprobe-rfull
rm -rf "$RF" && mkdir -p "$RF"
truncate -s 128M "$RF/rf.img"
mke2fs -q -F -t ext4 -b 1024 -I 256 -O dir_index,^has_journal "$RF/rf.img"
python3 - "$RF/cmds" <<'PY'
import sys
n = "z" * 240
with open(sys.argv[1], "w") as f:
    for i in range(369):
        f.write("write /dev/null q%04d%s\n" % (i, n))
PY
debugfs -w -f "$RF/cmds" "$RF/rf.img" >/dev/null 2>&1
e2fsck -fyD "$RF/rf.img" >/dev/null 2>&1
echo "== a full one-level root (item 437)"
debugfs -R "htree_dump <2>" "$RF/rf.img" 2>/dev/null | sed -n '4,9p'
e2fsck -fn "$RF/rf.img" >/dev/null 2>&1 && echo "  e2fsck -fn: clean"
echo "MPOS_EXT4_ROOTFULL_IMG=$RF/rf.img"
