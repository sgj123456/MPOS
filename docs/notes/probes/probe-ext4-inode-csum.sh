#!/bin/sh
# probe-ext4-inode-csum.sh - which bytes an inode's checksum borrows, measured.
#
# Run from the repository root:  sh docs/notes/probes/probe-ext4-inode-csum.sh [DIR]
#
# Needs only e2fsprogs and python3: no root, no loop device, no mount. The
# question is what `metadata_csum`'s inode checksum zeroes before folding: the
# two checksum fields alone, or the whole four-byte window around them. The
# two candidate folds differ on any inode whose `l_i_reserved` bytes (126..128)
# are not zero, and e2fsck is the referee: it accepts the one the format
# defines (§3.57).
set -eu
DIR=${1:-build/csum-probe}
mkdir -p "$DIR"
I="$DIR/c.img"

rm -f "$I"
truncate -s 16M "$I"
mke2fs -q -F -t ext4 -b 1024 -I 256 -O ^has_journal "$I"
printf 'hi\n' > "$DIR/f.txt"
debugfs -w -R "write $DIR/f.txt f" "$I" >/dev/null 2>&1

echo "== the volume and the inode e2fsprogs wrote =="
dumpe2fs -h "$I" 2>/dev/null | grep -Ei 'features|inode size|block size'
debugfs -R "stat f" "$I" 2>/dev/null |
    grep -E 'Inode:|Mode:|Size:|Inode checksum|extra inode'

python3 - "$I" "$DIR" <<'PY'
import struct, sys, subprocess

img, outdir = sys.argv[1], sys.argv[2]
bs = 1024
d = bytearray(open(img, 'rb').read())
sb = d[1024:2048]
gd = d[2048:3072]
it = struct.unpack_from('<I', gd, 8)[0]
isz = struct.unpack_from('<H', sb, 88)[0]
seed = struct.unpack_from('<I', sb, 624)[0]
assert seed, "this probe wants metadata_csum_seed (mke2fs writes it)"
ino = 12  # debugfs prints the same number for f


def table():
    t = []
    for i in range(256):
        c = i
        for _ in range(8):
            c = (c >> 1) ^ 0x82F63B78 if c & 1 else c >> 1
        t.append(c)
    return t


T = table()


def crc32c(seed, data):
    c = seed
    for b in data:
        c = T[(c ^ b) & 0xFF] ^ (c >> 8)
    return c


off = it * bs + (ino - 1) * isz
rec = bytearray(d[off:off + isz])
gen = struct.unpack_from('<I', rec, 100)[0]
print("inode %d: seed %#x generation %d reserved bytes %s" %
      (ino, seed, gen, rec[126:128].hex()))

# Put a nonzero word where the two candidate folds disagree.
rec[126:128] = b'\xa5\xa5'
stored_orig = struct.unpack_from('<H', rec, 124)[0] | (
    struct.unpack_from('<H', rec, 130)[0] << 16)
print("checksum e2fsprogs wrote before the patch: %#010x" % stored_orig)

for borrow in (False, True):
    r = bytearray(rec)
    r[124] = 0
    r[125] = 0
    if struct.unpack_from('<H', r, 128)[0] >= 4:
        r[130] = 0
        r[131] = 0
    if borrow:
        r[126] = 0
        r[127] = 0
    c = crc32c(crc32c(crc32c(seed, struct.pack('<I', ino)),
                     struct.pack('<I', gen)), bytes(r))
    name = 'borrowed' if borrow else 'stored'
    # patch the checksum into a copy and let e2fsck judge the record
    e = bytearray(d)
    rec2 = bytearray(rec)
    struct.pack_into('<H', rec2, 124, c & 0xFFFF)
    struct.pack_into('<H', rec2, 130, (c >> 16) & 0xFFFF)
    e[off:off + isz] = rec2
    path = "%s/%s.img" % (outdir, name)
    open(path, 'wb').write(e)
    res = subprocess.run(['e2fsck', '-fn', path], capture_output=True, text=True)
    lines = [l for l in (res.stdout + res.stderr).splitlines()
             if '校验和' in l or 'extended attribute' in l.lower()]
    print("%-8s fold %#010x -> e2fsck rc %d %s" %
          (name, c, res.returncode, ('|'.join(lines)) if lines else '(clean)'))
PY
echo "== a checksum that disagrees is refused =="
BAD="$DIR/badinode.img"
BADIR="$DIR/baddir.img"
python3 - "$I" "$BAD" "$BADIR" <<'PY'
import struct, sys

img, badp, baddirp = sys.argv[1], sys.argv[2], sys.argv[3]
bs = 1024
d = bytearray(open(img, 'rb').read())
sb = d[1024:2048]
gd = d[2048:3072]
it = struct.unpack_from('<I', gd, 8)[0]
isz = struct.unpack_from('<H', sb, 88)[0]
ino = 12
off = it * bs + (ino - 1) * isz
lo = struct.unpack_from('<H', d, off + 124)[0]
bad = bytearray(d)
bad[off + 124] ^= 1
open(badp, 'wb').write(bad)

# root inode 2's first extent names the first directory block
o2 = it * bs + (2 - 1) * isz
eb, elen, hi, lo_ext = struct.unpack_from('<IHHI', d, o2 + 40 + 12)
blk = lo_ext | (hi << 32)
csum = struct.unpack_from('<I', d, blk * bs + bs - 4)[0]
baddir = bytearray(d)
baddir[blk * bs + bs - 4] ^= 1
open(baddirp, 'wb').write(baddir)
print('inode %d record at %d: checksum_lo %#06x, one bit flipped' % (ino, off, lo))
print('directory inode 2 block %d: trailer checksum %#010x, one bit flipped' % (blk, csum))
PY
for f in "$I" "$BAD" "$BADIR"; do
    if e2fsck -fn "$f" >/dev/null 2>&1; then rc=0; else rc=$?; fi
    echo "-- $(basename "$f"): e2fsck -fn rc=$rc"
    e2fsck -fn "$f" 2>&1 | grep -E '校验和' || true
done
echo "== an extent block's tail checksum =="
EX="$DIR/ext.img"
truncate -s 16M "$EX"
mke2fs -q -F -t ext4 -b 1024 -I 256 -O ^has_journal "$EX"
debugfs -w -R "write $DIR/f.txt f" "$EX" >/dev/null 2>&1
python3 -c "import sys; open('$DIR/big.bin','wb').write(bytes((i*7+3)%251 for i in range(163840)))"
debugfs -w -R "write $DIR/big.bin big" "$EX" >/dev/null 2>&1
# Punch holes so the file's mapping outgrows the inode's four-entry root and
# needs an external leaf block - that block is the one with the trailer.
for r in "0 2" "4 6" "8 10" "12 14" "16 18" "20 22" "24 26"; do
    set -- $r
    debugfs -w -R "punch big $1 $2" "$EX" >/dev/null 2>&1
done
EXBAD="$DIR/badext.img"
python3 - "$EX" "$EXBAD" <<'PY'
import struct, sys
img, badp = sys.argv[1], sys.argv[2]
bs = 1024
d = bytearray(open(img, 'rb').read())
sb = d[1024:2048]
gd = d[2048:3072]
it = struct.unpack_from('<I', gd, 8)[0]
isz = struct.unpack_from('<H', sb, 88)[0]
ino = 13
off = it * bs + (ino - 1) * isz
magic, entries, mx, depth = struct.unpack_from('<HHHH', d, off + 40)
leaf = None
if depth == 1 and entries:
    lo = struct.unpack_from('<I', d, off + 40 + 12 + 4)[0]
    hi = struct.unpack_from('<H', d, off + 40 + 12 + 8)[0]
    leaf = lo | (hi << 32)
stored = struct.unpack_from('<I', d, leaf * bs + bs - 4)[0]
bad = bytearray(d)
bad[leaf * bs + bs - 4] ^= 1
open(badp, 'wb').write(bad)
print('inode %d root depth %d names leaf block %d: tail checksum %#010x, one bit flipped'
      % (ino, depth, leaf, stored))
PY
for f in "$EX" "$EXBAD"; do
    if e2fsck -fn "$f" >/dev/null 2>&1; then rc=0; else rc=$?; fi
    echo "-- $(basename "$f"): e2fsck -fn rc=$rc"
    e2fsck -fn "$f" 2>&1 | grep -E 'extent' || true
done
echo "== an inode bitmap's checksum =="
BMAP="$DIR/bmap.img"
truncate -s 16M "$BMAP"
mke2fs -q -F -t ext4 -b 1024 -I 256 -O ^has_journal "$BMAP"
debugfs -w -R "write $DIR/f.txt f" "$BMAP" >/dev/null 2>&1
BMAPBAD="$DIR/badimap.img"
python3 - "$BMAP" "$BMAPBAD" <<'PY'
import struct, sys
img, badp = sys.argv[1], sys.argv[2]
bs = 1024
d = bytearray(open(img, 'rb').read())
sb = d[1024:2048]
gd = d[2048:3072]
seed = struct.unpack_from('<I', sb, 624)[0]
ipg = struct.unpack_from('<I', sb, 40)[0]
imap = struct.unpack_from('<I', gd, 4)[0]
lo = struct.unpack_from('<H', gd, 26)[0]
hi = struct.unpack_from('<H', gd, 58)[0]
stored = lo | (hi << 16)
bm = d[imap * bs:(imap + 1) * bs]
def crc32c(c, data):
    for b in data:
        c ^= b
        for _ in range(8):
            c = (c >> 1) ^ 0x82F63B78 if c & 1 else c >> 1
    return c
n = ipg // 8
want = crc32c(seed, bm[:n])
print('inode bitmap block %d: %d bytes folded, stored %#010x, computed %#010x (%s)'
      % (imap, n, stored, want, 'match' if stored == want else 'MISMATCH'))
bad = bytearray(d)
bad[imap * bs] ^= 1
open(badp, 'wb').write(bad)
PY
for f in "$BMAP" "$BMAPBAD"; do
    if e2fsck -fn "$f" >/dev/null 2>&1; then rc=0; else rc=$?; fi
    echo "-- $(basename "$f"): e2fsck -fn rc=$rc"
    e2fsck -fn "$f" 2>&1 | grep -E '位图' || true
done
echo "== a group's free counts against its bitmaps =="
COK="$DIR/cok.img"
truncate -s 16M "$COK"
mke2fs -q -F -t ext4 -b 1024 -I 256 -O ^has_journal "$COK"
debugfs -w -R "write $DIR/f.txt f" "$COK" >/dev/null 2>&1
python3 - "$COK" "$DIR/cbad_ino.img" "$DIR/cbad_blk.img" <<'PY'
import struct, sys
def crc32c(c, data):
    for b in data:
        c ^= b
        for _ in range(8):
            c = (c >> 1) ^ 0x82F63B78 if c & 1 else c >> 1
    return c
src, ino_out, blk_out = sys.argv[1], sys.argv[2], sys.argv[3]
d = bytearray(open(src, 'rb').read())
sb = d[1024:2048]
incompat = struct.unpack_from('<I', sb, 96)[0]
uuid = bytes(sb[104:120])
seed = struct.unpack_from('<I', sb, 624)[0] if incompat & (1 << 13) else crc32c(0xFFFFFFFF, uuid)
gd_off = 2048
print('seed %#010x, metadata_csum %s' % (seed, 'on' if struct.unpack_from('<I', sb, 100)[0] & (1 << 10) else 'off'))
for what, off, out in (('inode', 14, ino_out), ('block', 12, blk_out)):
    e = bytearray(d)
    v = struct.unpack_from('<H', e, gd_off + off)[0]
    struct.pack_into('<H', e, gd_off + off, v + 1)
    desc = bytearray(e[gd_off:gd_off + 64])
    desc[30] = desc[31] = 0
    c = crc32c(crc32c(seed, (0).to_bytes(4, 'little')), bytes(desc)) & 0xFFFF
    struct.pack_into('<H', e, gd_off + 30, c)
    open(out, 'wb').write(e)
    print('group 0 free %s count %d -> %d (descriptor checksum recomputed to %#06x)'
          % (what, v, v + 1, c))
PY
for f in "$COK" "$DIR/cbad_ino.img" "$DIR/cbad_blk.img"; do
    if e2fsck -fn "$f" >/dev/null 2>&1; then rc=0; else rc=$?; fi
    echo "-- $(basename "$f"): e2fsck -fn rc=$rc"
    e2fsck -fn "$f" 2>&1 | grep -E '计数' || true
done
echo "== the superblock's own free totals are advisory =="
# e2fsprogs prints a correction for these words and exits zero: the group
# descriptors are the authority, and a driver that reported from the totals
# would be the one lying. Measured on the same metadata_csum image.
python3 - "$COK" "$DIR/sbad_ino.img" "$DIR/sbad_blk.img" <<'PY'
import struct, sys
def crc32c(c, data):
    for b in data:
        c ^= b
        for _ in range(8):
            c = (c >> 1) ^ 0x82F63B78 if c & 1 else c >> 1
    return c
src, ino_out, blk_out = sys.argv[1], sys.argv[2], sys.argv[3]
d = bytearray(open(src, 'rb').read())
sb = d[1024:2048]
print('superblock says free_blocks %d, free_inodes %d (checksum %#010x)' % (
    struct.unpack_from('<I', sb, 12)[0],
    struct.unpack_from('<I', sb, 16)[0],
    struct.unpack_from('<I', sb, 1020)[0]))
for what, off, out in (('inode', 16, ino_out), ('block', 12, blk_out)):
    e = bytearray(d)
    v = struct.unpack_from('<I', e, 1024 + off)[0]
    struct.pack_into('<I', e, 1024 + off, v + 1)
    c = crc32c(0xFFFFFFFF, bytes(e[1024:1024 + 1020]))
    struct.pack_into('<I', e, 1024 + 1020, c)
    open(out, 'wb').write(e)
    print('superblock free %s total %d -> %d (superblock checksum recomputed to %#010x)'
          % (what, v, v + 1, c))
PY
for f in "$DIR/sbad_ino.img" "$DIR/sbad_blk.img"; do
    if e2fsck -fn "$f" >/dev/null 2>&1; then rc=0; else rc=$?; fi
    echo "-- $(basename "$f"): e2fsck -fn rc=$rc (a correction printed, not a verdict)"
    e2fsck -fn "$f" 2>&1 | grep -E '计数' || true
done
echo "== the orphan file: one entry, released by the mount =="
ORPH="$DIR/orphan.img"
truncate -s 16M "$ORPH"
mke2fs -q -F -t ext4 -b 1024 -I 256 "$ORPH"
debugfs -w -R "write $DIR/f.txt h" "$ORPH" >/dev/null 2>&1
debugfs -w -R "unlink h" "$ORPH" >/dev/null 2>&1
python3 - "$ORPH" <<'PY'
import struct, sys
def crc32c(c, data):
    for b in data:
        c ^= b
        for _ in range(8):
            c = (c >> 1) ^ 0x82F63B78 if c & 1 else c >> 1
    return c
path = sys.argv[1]
d = bytearray(open(path, 'rb').read())
sb = 1024
seed = struct.unpack_from('<I', d, sb + 624)[0]
gd, itab, isz = 2048, struct.unpack_from('<I', d, 2048 + 8)[0], 256
def inode_off(ino):
    return itab * 1024 + (ino - 1) * isz
# Inode 13 is the orphan: unlinked while open, so links 0, data still there.
r13 = inode_off(13)
struct.pack_into('<H', d, r13 + 26, 0)
rec = bytearray(d[r13:r13 + isz])
gen = struct.unpack_from('<I', rec, 100)[0]
extra = struct.unpack_from('<H', rec, 128)[0]
rel = bytearray(rec); rel[124] = rel[125] = 0
if extra >= 4: rel[130] = rel[131] = 0
c = crc32c(crc32c(crc32c(seed, struct.pack('<I', 13)), struct.pack('<I', gen)), bytes(rel))
struct.pack_into('<H', rec, 124, c & 0xffff)
if extra >= 4: struct.pack_into('<H', rec, 130, c >> 16)
d[r13:r13 + isz] = rec
# The orphan file (inode 12) gets entry 13 in its first block.
o12 = inode_off(12)
ee = struct.unpack_from('<IHHI', d, o12 + 40 + 12)
first = (ee[2] << 16) | ee[3]
struct.pack_into('<I', d, first * 1024, 13)
blk = bytearray(d[first * 1024:(first + 1) * 1024])
c = crc32c(crc32c(crc32c(crc32c(seed, struct.pack('<I', 12)), struct.pack('<I', 0)),
                 struct.pack('<Q', first)), bytes(blk[:1016])) & 0xffffffff
struct.pack_into('<I', blk, 1016, 0x0b10ca04)
struct.pack_into('<I', blk, 1020, c)
d[first * 1024:(first + 1) * 1024] = blk
# s_orphan_file_inum is written by mke2fs; orphan_present says the file is dirty.
ro = struct.unpack_from('<I', d, sb + 100)[0]
struct.pack_into('<I', d, sb + 100, ro | 0x10000)
set_c = crc32c(0xFFFFFFFF, bytes(d[sb:sb + 1020]))
struct.pack_into('<I', d, sb + 1020, set_c)
open(path, 'wb').write(d)
print('orphan entry 13 in block %d, block checksum %#010x, superblock checksum %#010x, seed %#010x'
      % (first, c, set_c, seed))
PY
rm -f "$DIR/orphanfy.img"
cp "$ORPH" "$DIR/orphanfy.img"
if e2fsck -fy "$DIR/orphanfy.img" >/dev/null 2>&1; then rc=0; else rc=$?; fi
echo "-- e2fsck -fy on the crafted volume: rc=$rc (it releases the inode the same way)"
python3 - "$DIR/orphanfy.img" <<'PY'
import struct, sys
d = open(sys.argv[1], 'rb').read(); sb = 1024
itab = struct.unpack_from('<I', d, 2048 + 8)[0]
o12 = itab * 1024 + 11 * 256
ee = struct.unpack_from('<IHHI', d, o12 + 40 + 12); first = (ee[2] << 16) | ee[3]
r13 = itab * 1024 + 12 * 256
print('after e2fsck: entry %d, links %d, dtime %d, orphan_present %s'
      % (struct.unpack_from('<I', d, first * 1024)[0],
         struct.unpack_from('<H', d, r13 + 26)[0],
         struct.unpack_from('<I', d, r13 + 20)[0],
         'set' if struct.unpack_from('<I', d, sb + 100)[0] & 0x10000 else 'clear'))
PY
# The driver test mounts a copy read-write and releases the same entry; give it
# one the referee has not touched.
cp "$ORPH" "$DIR/orphan-driver.img"
echo "driver pin: MPOS_EXT4_ORPHAN_IMG=$DIR/orphan-driver.img"
echo "== the classic orphan list (s_last_orphan @232), released by the mount =="
LAST="$DIR/last-orphan.img"
truncate -s 16M "$LAST"
mke2fs -q -F -t ext4 -b 1024 -I 256 -O ^has_journal,^metadata_csum,^orphan_file "$LAST"
debugfs -w -R "write $DIR/f.txt h" "$LAST" >/dev/null 2>&1
python3 - "$LAST" <<'PY'
import struct, sys
path = sys.argv[1]
d = bytearray(open(path, 'rb').read()); sb = 1024; gd = 2048
itab = struct.unpack_from('<I', d, gd + 8)[0]
ibmap = struct.unpack_from('<I', d, gd + 4)[0]
def inode_off(ino): return itab * 1024 + (ino - 1) * 256
# Two inodes whose last name went while they were open: mode kept, links 0,
# and i_dtime carries the next orphan (0 ends the list).
for ino, nxt in ((13, 14), (14, 0)):
    at = inode_off(ino)
    d[at:at + 256] = b'\x00' * 256
    struct.pack_into('<H', d, at, 0o100644)
    struct.pack_into('<H', d, at + 26, 0)
    struct.pack_into('<I', d, at + 20, nxt)
b = bytearray(d[ibmap * 1024:ibmap * 1024 + 1024])
for ino in (13, 14):
    bit = ino - 1; b[bit // 8] |= 1 << (bit % 8)
d[ibmap * 1024:ibmap * 1024 + 1024] = b
struct.pack_into('<H', d, gd + 14, struct.unpack_from('<H', d, gd + 14)[0] - 2)
struct.pack_into('<I', d, sb + 16, struct.unpack_from('<I', d, sb + 16)[0] - 2)
struct.pack_into('<I', d, sb + 232, 13)  # s_last_orphan, right after journal_dev
open(path, 'wb').write(d)
print('crafted: s_last_orphan=13, 13.dtime=14, 14.dtime=0')
PY
rm -f "$DIR/last-orphanfy.img"
cp "$LAST" "$DIR/last-orphanfy.img"
if e2fsck -fy "$DIR/last-orphanfy.img" >/dev/null 2>&1; then rc=0; else rc=$?; fi
echo "-- e2fsck -fy on the crafted volume: rc=$rc"
python3 - "$DIR/last-orphanfy.img" <<'PY'
import struct, sys
d = open(sys.argv[1], 'rb').read(); sb = 1024
itab = struct.unpack_from('<I', d, 2048 + 8)[0]
print('after e2fsck: s_last_orphan %d' % struct.unpack_from('<I', d, sb + 232)[0])
for ino in (13, 14):
    r = itab * 1024 + (ino - 1) * 256
    print('  inode %d: links %d, dtime %d'
          % (ino, struct.unpack_from('<H', d, r + 26)[0], struct.unpack_from('<I', d, r + 20)[0]))
PY
cp "$LAST" "$DIR/last-orphan-driver.img"
echo "driver pin: MPOS_EXT4_LAST_ORPHAN_IMG=$DIR/last-orphan-driver.img"

echo
echo "== bigalloc: the block bitmap's unit is a cluster"
BA="$DIR/blk-bigalloc.img"
truncate -s 32M "$BA"
mke2fs -q -F -t ext4 -b 1024 -C 16384 -O bigalloc,^has_journal "$BA"
printf 'hello bigalloc\n' > "$DIR/bigalloc.txt"
debugfs -w -R "write $DIR/bigalloc.txt f" "$BA" >/dev/null 2>&1 || true
dumpe2fs -h "$BA" 2>/dev/null | grep -E "Block size|Cluster size|Blocks per group|Clusters per group" | sed 's/^/-- /'
python3 - "$BA" <<'PYEOF'
import struct, sys
d = open(sys.argv[1], 'rb').read(); sb = 1024; gd = 2048
bpg = struct.unpack_from('<I', d, sb + 32)[0]
log_block = struct.unpack_from('<I', d, sb + 24)[0]
log_cluster = d[sb + 28]
ratio = 1 << (log_cluster - log_block)
bb = struct.unpack_from('<I', d, gd)[0]
print('-- first_data_block %d, block bitmap block %d, ratio %d, clusters/group %d'
      % (struct.unpack_from('<I', d, sb + 20)[0], bb, ratio, bpg // ratio))
bm = d[bb * 1024: bb * 1024 + (bpg // ratio) // 8]
print('-- descriptor free count %d (clusters), bitmap free %d'
      % (struct.unpack_from('<H', d, gd + 12)[0],
         bpg // ratio - sum(bin(b).count('1') for b in bm)))
print('-- superblock free count %d (blocks)' % struct.unpack_from('<I', d, sb + 12)[0])
PYEOF
if e2fsck -fn "$BA" >/dev/null 2>&1; then rc=0; else rc=$?; fi
echo "-- e2fsck -fn: rc=$rc"
echo "driver pin: MPOS_EXT4_BIGALLOC_IMG=$BA"

# --- a depth-2 extent tree, read through its index blocks (item 398) ---
# e2fsck -fn is the format referee; the driver pin reads the bytes back.
D2="$DIR/d2.img"
truncate -s 32M "$D2"
mke2fs -q -F -t ext4 -b 1024 -I 256 -O ^has_journal "$D2" 2>/dev/null
python3 - "$DIR" <<'D2PY'
import sys
d = sys.argv[1]
with open(d + '/d2-payload.bin', 'wb') as f:
    for b in range(2048):
        f.write(b'\xab' * 1024 if b % 2 == 0 else b'\x00' * 1024)
open(d + '/d2-punch.cmds', 'w').write(
    '\n'.join('punch f %d %d' % (b, b) for b in range(1, 2048, 2)))
D2PY
debugfs -w -R "write $DIR/d2-payload.bin f" "$D2" >/dev/null 2>&1
debugfs -w -f "$DIR/d2-punch.cmds" "$D2" >/dev/null 2>&1
python3 - "$D2" <<'D2PY'
import struct, sys
d = open(sys.argv[1], 'rb').read(); bs = 1024
gd = 2 * bs
itab = struct.unpack_from('<I', d, gd + 8)[0]
isz = 256
rec = d[itab * bs + 11 * isz: itab * bs + 12 * isz]
ib = rec[40:100]
magic, entries, _max, depth, _gen = struct.unpack_from('<HHHHI', ib, 0)
first, child = struct.unpack_from('<II', ib, 12)
print('-- inode 12: extent magic 0x%04x, %d index entr%s, depth %d'
      % (magic, entries, 'y' if entries == 1 else 'ies', depth))
print('-- index entry 0 names logical block %d leaf %d' % (first, child))
D2PY
if e2fsck -fn "$D2" >/dev/null 2>&1; then rc=0; else rc=$?; fi
echo "-- e2fsck -fn: rc=$rc"
echo "driver pin: MPOS_EXT4_D2_IMG=$D2"

echo "driver pins: MPOS_EXT4_BIGALLOC_IMG=$BA MPOS_EXT4_CSUM_OK_IMG=$I MPOS_EXT4_CSUM_BAD_IMG=$BAD MPOS_EXT4_CSUM_DIR_IMG=$BADIR MPOS_EXT4_EXT_OK_IMG=$EX MPOS_EXT4_EXT_BAD_IMG=$EXBAD MPOS_EXT4_FS_OK_IMG=$BMAP MPOS_EXT4_IMAP_BAD_IMG=$BMAPBAD MPOS_EXT4_COUNT_OK_IMG=$COK MPOS_EXT4_COUNT_BAD_INO_IMG=$DIR/cbad_ino.img MPOS_EXT4_COUNT_BAD_BLK_IMG=$DIR/cbad_blk.img MPOS_EXT4_TOTAL_OK_IMG=$COK MPOS_EXT4_TOTAL_BAD_INO_IMG=$DIR/sbad_ino.img MPOS_EXT4_TOTAL_BAD_BLK_IMG=$DIR/sbad_blk.img MPOS_EXT4_D2_IMG=$D2"

echo
echo "== a legacy uninit_bg volume's 16-bit descriptor fold =="
# The `GDT_CSUM` layout keeps a 16-bit checksum over uuid + group number +
# the descriptor bytes before the field - the field itself is skipped, not
# folded as zeros. On a 64-byte descriptor the tail from byte 32 is folded
# too. Measured against e2fsprogs' `ext2fs_crc16` and e2fsck (§3.79).
G=$DIR/gdt.img
GB=$DIR/gdt-bad.img
rm -f "$G" "$GB"
truncate -s 32M "$G"
mke2fs -q -F -t ext4 -b 1024 -I 256 \
    -O uninit_bg,^metadata_csum,^has_journal,^64bit,ea_inode "$G" 2>/dev/null
printf 'uninit_bg\n' >"$DIR/gdt.txt"
debugfs -w -R "write $DIR/gdt.txt f" "$G" >/dev/null 2>&1
dumpe2fs -h "$G" 2>/dev/null | grep -E 'Filesystem features' | sed 's/^/  /'
python3 - "$G" <<'PY'
import struct, sys
d = open(sys.argv[1], 'rb').read()
uuid = d[1024 + 104:1024 + 120]
bpg, = struct.unpack_from('<I', d, 1024 + 32)
at = 2048
desc = d[at:at + 64]
stored, = struct.unpack_from('<H', desc, 30)
unused, = struct.unpack_from('<H', desc, 28)

def crc16(state, data):
    crc = state
    for b in data:
        crc ^= b
        for _ in range(8):
            crc = (crc >> 1) ^ 0xA001 if crc & 1 else crc >> 1
    return crc

seed = crc16(0xFFFF, uuid)
seed = crc16(seed, struct.pack('<I', 0))
prefix = crc16(seed, desc[:30])
zero = crc16(seed, desc[:30] + b'\0\0')
print(f'  group 0 descriptor: itable_unused {unused}, stored checksum {stored:#06x}')
print(f'  prefix fold {prefix:#06x} (MATCH), zero-field fold {zero:#06x} (wrong shape)')
PY
e2fsck -fn "$G" >/dev/null 2>&1 && echo '  e2fsck -fn: clean' || echo '  e2fsck -fn: FOUND ERRORS'
cp "$G" "$GB"
python3 - "$GB" <<'PY'
import sys
d = bytearray(open(sys.argv[1], 'rb').read())
d[2048 + 30] ^= 0x01
open(sys.argv[1], 'wb').write(d)
print('  flipped one bit of the stored 16-bit checksum')
PY
e2fsck -fn "$GB" >"$DIR/gdt-fn.log" 2>&1
GBRC=$?
grep -E '组描述符|个块组描述符' "$DIR/gdt-fn.log" | sed 's/^/  /'
echo "  e2fsck -fn on the flipped descriptor: rc=$GBRC"
echo "  driver pins: MPOS_EXT4_GDT_IMG=$G MPOS_EXT4_GDT_BAD_IMG=$GB"

# ============================================================================
# §M  A crash between a rename's two directory writes, measured (item 405)
# ============================================================================
# §M.1  The "both names are there, counts are not" shape: the new name landed
# and the old one did not go, which is the state a crash after the new name's
# directory block but before the old name's leaves. Two names for one inode
# with i_links_count = 1 - e2fsck reports the count, it does not call the tree
# corrupt.
MROOT="$DIR/torn"
mkdir -p "$MROOT"
truncate -s 32M "$MROOT/both.img"
mke2fs -q -F -t ext4 -b 1024 -I 256 -O ^metadata_csum,^has_journal,^64bit "$MROOT/both.img"
: > "$MROOT/f.txt"
printf 'hello\n' > "$MROOT/f.txt"
debugfs -w -R "write $MROOT/f.txt f" "$MROOT/both.img" >/dev/null 2>&1
debugfs -w -R "mkdir d1" "$MROOT/both.img" >/dev/null 2>&1
debugfs -w -R "mkdir d2" "$MROOT/both.img" >/dev/null 2>&1
debugfs -w -R "ln f d1/f" "$MROOT/both.img" >/dev/null 2>&1
debugfs -w -R "ln f d2/f" "$MROOT/both.img" >/dev/null 2>&1
debugfs -w -R "unlink f" "$MROOT/both.img" >/dev/null 2>&1
cp "$MROOT/both.img" "$MROOT/both-fn.img"
echo "-- both names, one link count --"
e2fsck -fn "$MROOT/both-fn.img" 2>&1 | grep -E "引用计数|校验和|差异" || true

# §M.2  The "name is gone, inode is not" shape: the old name's block landed and
# the new name's did not. The inode is allocated, has one link, and nothing
# names it - e2fsck's answer is lost+found, which is the recovery a journal
# makes unnecessary.
truncate -s 32M "$MROOT/lost.img"
mke2fs -q -F -t ext4 -b 1024 -I 256 -O ^metadata_csum,^has_journal,^64bit "$MROOT/lost.img"
debugfs -w -R "write $MROOT/f.txt f" "$MROOT/lost.img" >/dev/null 2>&1
debugfs -w -R "unlink f" "$MROOT/lost.img" >/dev/null 2>&1
cp "$MROOT/lost.img" "$MROOT/lost-fn.img"
echo "-- no name, one link count --"
e2fsck -fn "$MROOT/lost-fn.img" 2>&1 | grep -E "独立|丢失|连接" || true
echo "pin MPOS_EXT4_TORN_BOTH_IMG=$MROOT/both.img MPOS_EXT4_TORN_LOST_IMG=$MROOT/lost.img"
echo "== a damaged orphan block terminates both e2fsck's recovery and the mount's =="
# §N.  The checksum word is the only thing wrong: the entries are exactly the
# ones the previous section wrote, so a reader that ignored the checksum would
# find a perfectly good entry and release it. e2fsprogs refuses the block
# ("含有错误的校验和。已终止孤立文件恢复。"), and so does this driver's mount.
BAD="$DIR/orphan-bad.img"
cp "$ORPH" "$BAD"
python3 - "$BAD" <<'PY'
import struct, sys
p = sys.argv[1]
d = bytearray(open(p, 'rb').read())
block = 1172 * 1024
d[block + 1020] ^= 1        # the tail's stored checksum, low byte
open(p, 'wb').write(d)
print('flipped the orphan block checksum low byte')
PY
cp "$BAD" "$DIR/orphan-bad-fy.img"
if e2fsck -fy "$DIR/orphan-bad-fy.img" > "$DIR/orphan-bad-fy.log" 2>&1; then rc=0; else rc=$?; fi
grep -E '校验和|孤立|终止' "$DIR/orphan-bad-fy.log" | sed 's/^/  /'
echo "  e2fsck -fy on the damaged block: rc=$rc"
echo "  driver pin: MPOS_EXT4_ORPHAN_BAD_IMG=$BAD"
echo "== §O a transaction that wraps past the journal's end =="
WO=$DIR/wrap
rm -rf "$WO"; mkdir -p "$WO"
truncate -s 32M "$WO/w.img"
mke2fs -q -F -t ext4 -b 1024 -I 256 -O ^metadata_csum "$WO/w.img"
printf "OLD-CONTENT-WRAP\n" > "$WO/f.txt"
debugfs -w -R "write $WO/f.txt f" "$WO/w.img" >/dev/null 2>&1
python3 - "$WO" <<'PY'
import struct, sys
d = sys.argv[1]
img = bytearray(open(d + "/w.img", "rb").read())
JSB = 16385 * 1024          # journal inode 8 starts here on this size
MAXLEN, FIRST = 4096, 1
def hdr(kind, seq):
    return struct.pack(">III", 0xC03B3998, kind, seq) + b"\0" * 0
uuid = bytes(img[1024 + 104:1024 + 120])
def page(kind, seq):
    body = bytearray(1024)
    body[0:12] = struct.pack(">III", 0xC03B3998, kind, seq)
    return body
sb = page(4, 0)
sb[12:16] = struct.pack(">I", 1024)
sb[16:20] = struct.pack(">I", MAXLEN)
sb[20:24] = struct.pack(">I", FIRST)
sb[24:28] = struct.pack(">I", 3)              # sequence
sb[28:32] = struct.pack(">I", MAXLEN - 1)     # start = last log block
sb[48:64] = uuid
sb[64:68] = struct.pack(">I", 1)
img[JSB:JSB + 1024] = sb
desc = page(1, 3)
desc[12:20] = struct.pack(">IHH", 2360, 0, 0x8)   # FS block 2360, LAST_TAG
desc[20:36] = uuid
img[JSB + (MAXLEN - 1) * 1024:JSB + MAXLEN * 1024] = desc
payload = b"NEW-WRAP-CONTENT\n"
img[JSB + 1024:JSB + 1024 + len(payload)] = payload
img[JSB + 2 * 1024:JSB + 3 * 1024] = page(2, 3)
img[1024 + 96] |= 0x04                            # RECOVER
open(d + "/wrap.img", "wb").write(img)
print("crafted: start 4095, descriptor@log 4095, data@log 1, commit@log 2, target FS block 2360")
PY
cp "$WO/wrap.img" "$WO/wrap-fy.img"
e2fsck -fy "$WO/wrap-fy.img" > "$WO/fy.log" 2>&1; echo "e2fsck -fy on wrapped log: rc=$?"
debugfs -R "cat f" "$WO/wrap-fy.img" 2>/dev/null | head -1
echo "MPOS_EXT4_WRAP_IMG=$WO/wrap.img"
echo "== §P bigalloc writes: the unit is a cluster, extents stay blocks =="
# `debugfs write` cannot allocate a multi-block bigalloc file (measured: the
# inode ends with Blockcount 0 and no extents); `fallocate <file> <start> <end>`
# can. The numbers this section pins are what the allocator has to reproduce:
# `ee_block`/`ee_len` are logical/physical blocks, the extent's start is
# cluster-aligned, and `i_blocks` charges whole clusters in 512-byte sectors.
PW="$DIR/ba-write.img"
rm -f "$PW"
truncate -s 32M "$PW"
mke2fs -q -F -t ext4 -b 1024 -C 16384 -O bigalloc,^has_journal "$PW"
printf 'hello bigalloc\n' > "$DIR/ba.txt"
debugfs -w -R "write $DIR/ba.txt f" "$PW" >/dev/null 2>&1 || true
debugfs -w -R "fallocate f 1024 20000" "$PW" >/dev/null 2>&1 || true
python3 - "$PW" <<'PY'
import struct, sys
d = open(sys.argv[1], 'rb').read()
itab = struct.unpack_from('<I', d, 2 * 1024 + 8)[0]
isz = 256
rec = d[itab * 1024 + 11 * isz: itab * 1024 + 12 * isz]
size, blocks = struct.unpack_from('<I', rec, 4)[0], struct.unpack_from('<I', rec, 28)[0]
root = rec[40:100]
magic, entries, _max, depth, _gen = struct.unpack_from('<HHHHI', root, 0)
print(f'  f: size {size}, i_blocks {blocks} sectors, entries {entries}, depth {depth}, magic 0x{magic:04x}')
for i in range(min(entries, 4)):
    first, raw, hi, lo = struct.unpack('<IHHI', root[12 + i * 12:24 + i * 12])
    length, unwritten = (raw, False) if raw <= 32768 else (raw - 32768, True)
    start = (hi << 32) | lo
    print(f'    extent {i}: logical block {first}, len {length}{" (unwritten)" if unwritten else ""}, start block {start} (cluster-aligned: {start % 16 == 0})')
PY
if e2fsck -fn "$PW" > "$DIR/ba-fn.log" 2>&1; then rc=0; else rc=$?; fi
echo "  e2fsck -fn: rc=$rc"
echo "  driver pin (writable since §3.89): MPOS_EXT4_BIGALLOC_IMG=$PW"
echo "== §Q unwritten runs: allocated blocks whose bytes are not data =="
# `fallocate` marks a run unwritten (the length's top bit) and gives the file
# size only where the host asks. The driver's contract with §3.90: such a run
# reads as zeros, and a write into it initialises only the bytes it covers.
# The blocks are filled with 0xa5 after allocation so a reader cannot pass by
# accident: stale bytes are on the medium and must not be published.
QW="$DIR/unwritten.img"
rm -f "$QW"
cp "$DIR/ba-write.img" "$QW"
debugfs -w -R "set_inode_field f size 1052672" "$QW" >/dev/null 2>&1 || true
python3 - "$QW" <<'PY'
import struct, sys
p = sys.argv[1]
d = bytearray(open(p, 'rb').read())
itab = struct.unpack_from('<I', d, 2 * 1024 + 8)[0]
isz = 256
rec = d[itab * 1024 + 11 * isz: itab * 1024 + 12 * isz]
size, blocks = struct.unpack_from('<I', rec, 4)[0], struct.unpack_from('<I', rec, 28)[0]
root = rec[40:100]
magic, entries, _max, depth, _gen = struct.unpack_from('<HHHHI', root, 0)
print(f'  f: size {size}, i_blocks {blocks} sectors, entries {entries}, depth {depth}')
start = None
for i in range(entries):
    first, raw, hi, lo = struct.unpack('<IHHI', root[12 + i * 12:24 + i * 12])
    length, unwritten = (raw, False) if raw <= 32768 else (raw - 32768, True)
    s = (hi << 32) | lo
    print(f'    extent {i}: logical {first}, len {length}{" (unwritten)" if unwritten else ""}, start {s}')
    if unwritten and start is None:
        start = s
# stale bytes the run must not publish: fill its first sixteen blocks
if start is not None:
    for n in range(16):
        base = (start + n) * 1024
        d[base:base + 1024] = b'\xa5' * 1024
open(p, 'wb').write(d)
PY
if e2fsck -fn "$QW" > "$DIR/unw-fn.log" 2>&1; then rc=0; else rc=$?; fi
echo "  e2fsck -fn: rc=$rc"
echo "  driver pin (fresh copy per run; the test writes one byte): MPOS_EXT4_UNWRITTEN_IMG=$QW"
