#!/bin/sh
# probe-ext4-xattr.sh - the on-disk layouts ext4 gives an xattr, measured.
#
# Section A: a 256-byte inode keeps two small attributes in its extra area.
# Section B: a value too large for the area gets its own block, with a header,
#            a block checksum on a metadata_csum volume and a per-entry hash.
# Section C: a 128-byte inode has no extra area; every attribute is in a block.
# Section D: the reference tools referee the images above: e2fsck -fn must find
#            nothing to fix.
# Section E (optional, $2): an image the kernel driver wrote - e2fsck and
#            debugfs decide whether our bytes are the format or a dialect.
# Section F: a value no block holds: libext2fs puts it in a hidden inode of
#            its own (parent i_blocks accounting, the value's CRC in the
#            inode's atime, the entry's hash over that CRC); e2fsck accepts
#            it once the parent is charged, and debugfs reads one the driver
#            wrote.
# Section G: shared storage: one xattr block or one hidden inode named by two
#            inodes, its reference count 2 - manufactured from a library-made
#            image, and e2fsck accepts both shapes.
# Section H: h_blocks is a count of one - libext2fs answers EXT2_ET_EA_NO_SPACE
#            when a set outgrows its block, and e2fsck rejects h_blocks = 2, so
#            "multi-block xattr" is not a format (and ENOSPC is Linux's answer).
# Section I: the crash window: storage written but unnamed (e2fsck's repair
#            loses space) versus a name for storage that is not there (its
#            repair loses the attribute) - the shape the store's order rules out.
# Section J: a 4 KiB-block volume (log_block_size = 2): the superblock still
#            starts at byte 1024 inside block 0, and every position - inode
#            table, journal blocks, an external xattr block - moves with the
#            block size. e2fsck -fn refs the image; handing the same image to
#            MPOS_EXT4_XATTR_OUT exercises the driver's writer at this size.
# Section K: the other block sizes and features whose numbers move with them:
#            2 KiB blocks; 4 KiB blocks with inline_data (the body is still
#            the record's 60 bytes, so no block size appears in that path);
#            4 KiB blocks with bigalloc (the descriptor counts 64 KiB
#            clusters, statfs answers blocks).
#
# Every number in docs/notes/03-filesystem.md §3.52/§3.52b/§3.52c/§3.52d/§3.52e/§3.53
# comes from this script. It needs only e2fsprogs (mke2fs, debugfs, e2fsck) -
# no root, no loop device, no mount: files and attributes are written through
# debugfs, which edits the image file directly.
set -eu
DIR=${1:-build/xattr-probe}
REFEREE=${2:-}
mkdir -p "$DIR"
P=$DIR/v.bin
python3 - "$P" <<'PY'
import sys
open(sys.argv[1], 'wb').write(bytes([0x7e]) * 300)
PY
printf 'hi\n' >"$DIR/f.txt"

# The image decoder: superblock -> group descriptor -> inode table -> record.
cat >"$DIR/decode.py" <<'PY'
import struct, sys
IMG, INO, OFF, LEN = sys.argv[1], int(sys.argv[2]), int(sys.argv[3]), int(sys.argv[4])
img = open(IMG, 'rb').read()
sb = img[1024:2048]
u16 = lambda o: struct.unpack_from('<H', sb, o)[0]
u32 = lambda o: struct.unpack_from('<I', sb, o)[0]
bs = 1024 << u32(24)
gd = img[(u32(20) + 1) * bs:(u32(20) + 1) * bs + (u16(254) or 32)]
it = struct.unpack_from('<I', gd, 8)[0]
isz = u16(88)
rec = img[it * bs + (INO - 1) * isz:it * bs + (INO - 1) * isz + isz]
print(f'sb: block_size={bs} inode_size={isz} csum_seed={u32(624):#010x} '
      f'metadata_csum={bool(u32(100) & (1 << 10))}')
print(f'inode {INO}: file_acl={struct.unpack_from("<I", rec, 104)[0]} '
      f'checksum_lo={struct.unpack_from("<H", rec, 124)[0]:#06x}')
print(rec[OFF:OFF + LEN].hex())
PY

mkimg() { # mkimg <image> <size> <inode-size> <extra -O features>
    truncate -s "$2" "$1"
    mke2fs -q -t ext4 -b 1024 -I "$3" -O "$4" "$1" 2>/dev/null
    debugfs -w -R "write $DIR/f.txt f" "$1" >/dev/null 2>&1
}
decode() { python3 "$DIR/decode.py" "$1" 12 "$2" "$3"; }

echo '=== A: two attributes in a 256-byte inode (metadata_csum off)'
A=$DIR/a.img
mkimg "$A" 8M 256 '^has_journal,^metadata_csum'
debugfs -w -R 'ea_set f user.hello hello' "$A" >/dev/null 2>&1
debugfs -w -R 'ea_set f user.second longervalue' "$A" >/dev/null 2>&1
debugfs -R 'ea_list f' "$A" 2>&1 | tail -3
HEX=$(decode "$A" 0 256 | tail -1)
python3 - "$HEX" <<'PY'
import struct, sys
rec = bytes.fromhex(sys.argv[1])
u16 = lambda o: struct.unpack_from('<H', rec, o)[0]
u32 = lambda o: struct.unpack_from('<I', rec, o)[0]
print(f'  i_extra_isize={u16(128)} magic={u32(160):#010x} IFIRST=164')
at = 164
while rec[at]:
    nl, ni, vo, vs = rec[at], rec[at + 1], u16(at + 2), u32(at + 8)
    name = rec[at + 16:at + 16 + nl]
    print(f'  entry@{at}: name_len={nl} name_index={ni} value_offs={vo:#x} '
          f'value_size={vs} name={name!r} '
          f'value@{164 + vo}={rec[164 + vo:164 + vo + vs]!r} '
          f'(entry+offs={rec[at + vo:at + vo + vs]!r} - the wrong base)')
    at += 16 + ((nl + 3) & ~3)
PY

echo
echo '=== B: a value too large for the area -> one external block (metadata_csum on)'
B=$DIR/b.img
mkimg "$B" 16M 256 '^has_journal'
debugfs -w -R "ea_set -f $P f user.big" "$B" >/dev/null 2>&1
debugfs -R 'ea_list f' "$B" 2>&1 | tail -2
decode "$B" 0 4 | sed -n '2p'
ACL=$(python3 "$DIR/decode.py" "$B" 12 0 4 | sed -n '2p' | sed 's/.*file_acl=\([0-9]*\).*/\1/')
python3 - "$B" "$ACL" <<'PY'
import struct, sys
img, acl = open(sys.argv[1], 'rb').read(), int(sys.argv[2])
sb = img[1024:2048]
u16 = lambda b, o: struct.unpack_from('<H', b, o)[0]
u32 = lambda b, o: struct.unpack_from('<I', b, o)[0]
bs = 1024 << u32(sb, 24)
blk = img[acl * bs:(acl + 1) * bs]
print(f'  block {acl} (block_size={bs}): magic={u32(blk, 0):#010x} '
      f'refcount={u32(blk, 4)} blocks={u32(blk, 8)} h_hash={u32(blk, 12):#x} '
      f'stored_checksum={u32(blk, 16):#010x}')
def crc32c(seed, data):
    tbl = []
    for i in range(256):
        c = i
        for _ in range(8):
            c = (c >> 1) ^ 0x82F63B78 if c & 1 else c >> 1
        tbl.append(c)
    crc = seed
    for b in data:
        crc = (crc >> 8) ^ tbl[(crc ^ b) & 0xff]
    return crc
def rotl(h, n):
    return ((h << n) | (h >> (32 - n))) & 0xffffffff
seed = u32(sb, 624)
if not seed:
    seed = crc32c(0xffffffff, sb[104:120]) ^ 0xffffffff  # crc32c_of(uuid)
want = crc32c(crc32c(seed, struct.pack('<Q', acl)), blk[:16] + b'\0\0\0\0' + blk[20:])
print(f'  checksum recomputed (seed={seed:#010x}, block_nr as u64) = {want:#010x}'
      f'  -> {"MATCH" if want == u32(blk, 16) else "MISMATCH"}')
at = 32
h_hash = 0
while blk[at]:
    nl, ni, vo, vs, eh = blk[at], blk[at + 1], u16(blk, at + 2), u32(blk, at + 8), u32(blk, at + 12)
    name, value = blk[at + 16:at + 16 + nl], blk[vo:vo + vs]
    h = 0
    for c in name:
        h = rotl(h, 5) ^ c
    pad = value + b'\0' * (-len(value) % 4)
    for i in range(0, len(pad), 4):
        h = rotl(h, 16) ^ struct.unpack_from('<I', pad, i)[0]
    h_hash = rotl(h_hash, 16) ^ eh
    print(f'  entry@{at}: name={name!r} value_offs={vo:#x} (block-base, '
          f'value@{vo}={value[:4]!r}... value_size={vs}) '
          f'e_hash stored={eh:#010x} computed={h:#010x} -> '
          f'{"MATCH" if h == eh else "MISMATCH"}')
    at += 16 + ((nl + 3) & ~3)
print(f'  note: e2fsprogs leaves h_hash=0 at refcount 1 (rehash is for shared '
      f'blocks); the accumulation would be {h_hash:#010x}')
PY

echo
echo '=== C: a 128-byte inode has no extra area, so both attributes share a block'
I=$DIR/i128.img
mkimg "$I" 16M 128 '^has_journal'
debugfs -w -R 'ea_set f user.small ok' "$I" >/dev/null 2>&1
debugfs -w -R "ea_set -f $P f user.big" "$I" >/dev/null 2>&1
debugfs -R 'ea_list f' "$I" 2>&1 | tail -3
decode "$I" 0 4 | sed -n '1,2p'

echo
echo '=== D: the reference tools referee every image above'
for i in a b i128; do
    if e2fsck -fn "$DIR/$i.img" >/dev/null 2>&1; then
        echo "  e2fsck -fn $DIR/$i.img: clean"
    else
        echo "  e2fsck -fn $DIR/$i.img: FOUND ERRORS"
    fi
done

if [ -n "$REFEREE" ]; then
    echo
    echo "=== E: an image the kernel driver wrote ($REFEREE)"
    e2fsck -fn "$REFEREE" >/dev/null 2>&1 \
        && echo '  e2fsck -fn: clean' \
        || echo '  e2fsck -fn: FOUND ERRORS'
    debugfs -R 'ea_list xbig' "$REFEREE" 2>&1 | tail -2
    debugfs -R 'ea_list xsmall' "$REFEREE" 2>&1 | tail -2
    debugfs -R 'ea_list xea' "$REFEREE" 2>&1 | tail -2
    debugfs -R 'ea_list xs1' "$REFEREE" 2>&1 | tail -2
    debugfs -R 'ea_list xs2' "$REFEREE" 2>&1 | tail -2
    debugfs -R "ea_get -f $DIR/back.bin xbig user.big" "$REFEREE" >/dev/null 2>&1
    debugfs -R "ea_get -f $DIR/ea_back.bin xea user.ea" "$REFEREE" >/dev/null 2>&1
    python3 - "$DIR/back.bin" "$DIR/ea_back.bin" <<'PY'
import sys
d = open(sys.argv[1], 'rb').read()
print(f'  ea_get xbig user.big: {len(d)} bytes, set={sorted(set(d))}')
try:
    e = open(sys.argv[2], 'rb').read()
except FileNotFoundError:
    e = b''
if e:
    want = bytes(i % 251 for i in range(len(e)))
    print(f'  ea_get xea user.ea: {len(e)} bytes, pattern_ok={e == want}')
PY
fi

echo
echo '=== F: a value larger than a block lives in a hidden inode (libext2fs)'
EA=$DIR/ea.img
if [ -r /usr/include/ext2fs/ext2fs.h ]; then
    truncate -s 32M "$EA"
    mke2fs -q -t ext4 -b 1024 -I 256 -O ^has_journal,ea_inode "$EA" 2>/dev/null
    debugfs -w -R "write $DIR/f.txt f" "$EA" >/dev/null 2>&1
    # debugfs truncates a large `ea_set` to one block, so the reference
    # library is the only tool on this host that produces the hidden-inode
    # form: write the 60000-byte value through ext2fs_xattr_set.
    cat >"$DIR/setx.c" <<'C'
#include <ext2fs/ext2fs.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
int main(int argc, char **argv) {
    ext2_filsys fs;
    struct ext2_xattr_handle *h;
    if (argc < 4) return 2;
    unsigned long ino = strtoul(argv[2], NULL, 0);
    size_t len = strtoul(argv[3], NULL, 0);
    if (ext2fs_open(argv[1], EXT2_FLAG_RW | EXT2_FLAG_64BITS, 0, 0,
                    unix_io_manager, &fs)) return 1;
    if (ext2fs_read_bitmaps(fs)) return 1;
    if (ext2fs_xattrs_open(fs, ino, &h)) return 1;
    char *v = malloc(len ? len : 1);
    memset(v, 0x5a, len);
    if (ext2fs_xattr_set(h, "user.huge", v, len)) return 1;
    if (ext2fs_xattrs_write(h)) return 1;
    ext2fs_xattrs_close(&h);
    if (ext2fs_flush(fs)) return 1;
    ext2fs_close_free(&fs);
    return 0;
}
C
    gcc -O1 -o "$DIR/setx" "$DIR/setx.c" -I/usr/include -L/usr/lib -lext2fs -lcom_err
    "$DIR/setx" "$EA" 12 60000
    python3 - "$EA" "$DIR/ea-fixed.img" <<'PY'
import struct, sys
img, out = sys.argv[1], sys.argv[2]
def make_table():
    t = []
    for i in range(256):
        c = i
        for _ in range(8):
            c = (c >> 1) ^ 0x82F63B78 if c & 1 else c >> 1
        t.append(c)
    return t
T = make_table()
def crc32c(seed, data):
    c = seed
    for b in data:
        c = T[(c ^ b) & 0xFF] ^ (c >> 8)
    return c
d = bytearray(open(img, 'rb').read())
u16 = lambda b, o: struct.unpack_from('<H', b, o)[0]
u32 = lambda b, o: struct.unpack_from('<I', b, o)[0]
sb = d[1024:2048]
bs = 1024 << u32(sb, 24)
seed = u32(sb, 624) or (crc32c(0xFFFFFFFF, bytes(sb[104:120])) ^ 0xFFFFFFFF)
gd = d[(u32(sb, 20) + 1) * bs:][:u16(sb, 254) or 32]
it, isz = u32(gd, 8), u16(sb, 88)
rec = d[it * bs + 11 * isz:it * bs + 11 * isz + isz]
ifirst = 128 + u16(rec, 128)
print(f'  parent inode 12: file_acl={u32(rec, 104)} blocks={u32(rec, 28)} extra_isize={u16(rec, 128)}')
at = ifirst + 4
nl, ni = rec[at], rec[at + 1]
vo, inum = u16(rec, at + 2), u32(rec, at + 4)
vsize, eh = u32(rec, at + 8), u32(rec, at + 12)
name = bytes(rec[at + 16:at + 16 + nl]).decode()
print(f'  entry "{name}": name_len={nl} name_index={ni} value_offs={vo:#x} '
      f'value_inum={inum} value_size={vsize} e_hash={eh:#010x}')
h = d[it * bs + (inum - 1) * isz:it * bs + (inum - 1) * isz + isz]
print(f'  hidden inode {inum}: mode={u16(h, 0):#06o} flags={u32(h, 32):#08x} '
      f'size={u32(h, 4)} links={u16(h, 26)} blocks={u32(h, 28)} '
      f'atime={u32(h, 8):#010x} ctime={u32(h, 12)} version={u32(h, 36)}')
value = bytes([0x5a]) * vsize
ih = crc32c(seed, value)
hsh = 0
for b in name.encode():
    hsh = ((hsh << 5) | (hsh >> 27)) & 0xFFFFFFFF
    hsh ^= b
want = (((hsh << 16) | (hsh >> 16)) & 0xFFFFFFFF) ^ ih
print(f'  value crc = {ih:#010x} (the hidden inode atime), '
      f'entry hash = {want:#010x} (stored {eh:#010x})')
# The parent's i_blocks has to include the hidden inode's data sectors.
left = u32(rec, 28)
sectors = left + 2 * ((vsize + bs - 1) // bs)
struct.pack_into('<I', rec, 28, sectors)
r = bytearray(rec)
r[124:126] = b'\0\0'
if u16(r, 128) >= 4:
    r[130:132] = b'\0\0'
c = crc32c(crc32c(crc32c(seed, struct.pack('<I', 12)), struct.pack('<I', u32(rec, 100))), bytes(r))
struct.pack_into('<H', rec, 124, c & 0xFFFF)
if u16(rec, 128) >= 4:
    struct.pack_into('<H', rec, 130, c >> 16)
d[it * bs + 11 * isz:it * bs + 11 * isz + isz] = rec
open(out, 'wb').write(d)
print(f'  parent i_blocks: {left} -> {sectors}, inode checksum recomputed')
PY
    echo '  e2fsck -fn on the libext2fs image (it leaves the parent uncharged):'
    e2fsck -fn "$EA" 2>&1 | grep -E 'i_blocks|校验和|错误' | head -3 || true
    if e2fsck -fn "$DIR/ea-fixed.img" >/dev/null 2>&1; then
        echo '  e2fsck -fn with the parent charged: clean'
    else
        echo '  e2fsck -fn with the parent charged: FOUND ERRORS'
    fi
else
    echo '  skipped: /usr/include/ext2fs/ext2fs.h is not installed'
fi
echo
echo '=== G: shared storage - one block or one hidden inode named by two inodes'
if [ -r /usr/include/ext2fs/ext2fs.h ]; then
    cat >"$DIR/setxa.c" <<'C'
#include <ext2fs/ext2fs.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
int main(int argc, char **argv) {
    ext2_filsys fs;
    struct ext2_xattr_handle *h;
    if (argc < 6) return 2;
    unsigned long ino = strtoul(argv[2], NULL, 0);
    size_t len = strtoul(argv[4], NULL, 0);
    unsigned char byte = (unsigned char)strtoul(argv[5], NULL, 0);
    if (ext2fs_open(argv[1], EXT2_FLAG_RW | EXT2_FLAG_64BITS, 0, 0,
                    unix_io_manager, &fs)) return 1;
    if (ext2fs_read_bitmaps(fs)) return 1;
    if (ext2fs_xattrs_open(fs, ino, &h)) return 1;
    char *v = malloc(len ? len : 1);
    memset(v, byte, len);
    if (ext2fs_xattr_set(h, argv[3], v, len)) return 1;
    if (ext2fs_xattrs_write(h)) return 1;
    ext2fs_xattrs_close(&h);
    if (ext2fs_flush(fs)) return 1;
    ext2fs_close_free(&fs);
    return 0;
}
C
    gcc -O1 -o "$DIR/setxa" "$DIR/setxa.c" -I/usr/include -L/usr/lib -lext2fs -lcom_err

    # Two images, because the two shared shapes live on different options:
    # a shared hidden inode needs `ea_inode`, a shared block does not.
    SE=$DIR/shared-ea.img
    truncate -s 32M "$SE"
    mke2fs -q -t ext4 -b 1024 -I 256 -O ^has_journal,^metadata_csum,ea_inode "$SE" 2>/dev/null
    debugfs -w -R "write $DIR/f.txt f" "$SE" >/dev/null 2>&1
    debugfs -w -R "write $DIR/f.txt g" "$SE" >/dev/null 2>&1
    "$DIR/setxa" "$SE" 12 user.huge 60000 0x5a
    "$DIR/setxa" "$SE" 13 user.huge 60000 0x5a
    SB=$DIR/shared-block.img
    truncate -s 16M "$SB"
    mke2fs -q -t ext4 -b 1024 -I 256 -O ^has_journal,^metadata_csum "$SB" 2>/dev/null
    debugfs -w -R "write $DIR/f.txt f" "$SB" >/dev/null 2>&1
    debugfs -w -R "write $DIR/f.txt g" "$SB" >/dev/null 2>&1
    "$DIR/setxa" "$SB" 12 user.small 300 0x3c
    "$DIR/setxa" "$SB" 13 user.small 300 0x3c

    python3 - "$SE" "$SB" <<'PY'
import struct, sys
def crc32c(seed, data):
    tbl = []
    for i in range(256):
        c = i
        for _ in range(8):
            c = (c >> 1) ^ 0x82F63B78 if c & 1 else c >> 1
        tbl.append(c)
    crc = seed
    for b in data:
        crc = (crc >> 8) ^ tbl[(crc ^ b) & 0xff]
    return crc
def u16(b, o): return struct.unpack_from('<H', b, o)[0]
def u32(b, o): return struct.unpack_from('<I', b, o)[0]
def load(path):
    img = bytearray(open(path, 'rb').read())
    sb = img[1024:2048]
    bs = 1024 << u32(sb, 24)
    first = u32(sb, 20)
    gd = (first + 1) * bs
    return img, bs, first, gd, u16(sb, 88), u32(sb, 624)
def rec(img, bs, gd, isz, ino):
    it = u32(img, gd + 8)
    o = it * bs + (ino - 1) * isz
    return img[o:o + isz], o
def free_block(img, bs, first, gd, block):
    bm = u32(img, gd)
    bit = block - first
    img[bm * bs + bit // 8] &= ~(1 << (bit % 8))
    struct.pack_into('<H', img, gd + 12, u16(img, gd + 12) + 1)
    struct.pack_into('<I', img, 1024 + 12, u32(img, 1024 + 12) + 1)
def free_inode_number(img, bs, gd, ino):
    index = ino - 1  # one group in these fixtures: bitmap bit 0 is inode 1
    ib = u32(img, gd + 4)
    img[ib * bs + index // 8] &= ~(1 << (index % 8))
    struct.pack_into('<H', img, gd + 14, u16(img, gd + 14) + 1)
    struct.pack_into('<I', img, 1024 + 16, u32(img, 1024 + 16) + 1)
def extents(r):
    if u16(r, 52) != 0:  # i_block[12..]: the extent root starts at 40
        pass
    magic = u16(r, 40)
    depth = u16(r, 46)
    if magic != 0xf30a or depth != 0:
        return None
    out = []
    for i in range(u16(r, 42)):
        at = 52 + 12 * i
        lo, length, hi = u32(r, at + 8), u16(r, at + 4), u16(r, at + 6)
        start = (hi << 32) | lo if hi else lo
        out.append((start, length & 0x7fff))
    return out
def rehash(img, sb, isz, ino, r, o, extra):
    gen = u32(r, 100)
    r = bytearray(r)
    if len(r) >= 130:
        r[124:126] = b'\0\0'
        r[130:132] = b'\0\0'
    c = crc32c(crc32c(crc32c(extra, struct.pack('<I', ino)), struct.pack('<I', gen)), bytes(r))
    struct.pack_into('<H', r, 124, c & 0xffff)
    if len(r) >= 130 and u16(r, 128) >= 4:
        struct.pack_into('<H', r, 130, c >> 16)
    img[o:o + isz] = r
def entry_inum(r, name):
    ifirst = 128 + u16(r, 128)
    at = ifirst + 4
    while r[at]:
        nl = r[at]
        if bytes(r[at + 16:at + 16 + nl]) == name:
            return at
        at += 16 + ((nl + 3) & ~3)
    return None

# --- the hidden inode named by f and g ---
se, sbs, sfirst, sgd, sisz, sseed = load(sys.argv[1])
rf, of = rec(se, sbs, sgd, sisz, 12)
rg, og = rec(se, sbs, sgd, sisz, 13)
at_f = entry_inum(rf, b'huge')
at_g = entry_inum(rg, b'huge')
ea_f, ea_g = u32(rf, at_f + 4), u32(rg, at_g + 4)
print(f'  hidden inodes libext2fs made: f->{ea_f}, g->{ea_g} (it does not share)')
hidden, oh = rec(se, sbs, sgd, sisz, ea_g)
blocks = extents(hidden)
if blocks is None or len(blocks) != 1:
    print('  skipped the shared-inode manufacture: extent root is not one leaf')
else:
    for start, length in blocks:
        for b in range(start, start + length):
            free_block(se, sbs, sfirst, sgd, b)
    free_inode_number(se, sbs, sgd, ea_g)
    se[oh:oh + sisz] = b'\0' * sisz
    struct.pack_into('<I', rg, at_g + 4, ea_f)     # g names f's inode
    struct.pack_into('<I', rf, 28, 120)            # both parents charged
    struct.pack_into('<I', rg, 28, 120)
    se[of:of + sisz] = rf
    se[og:og + sisz] = rg
    # The count is two words on the inode every entry now names: the high half
    # in i_ctime, the low half in osd1/i_version (ext2fs_get_ea_inode_ref).
    fh = u32(se, sgd + 8) * sbs + (ea_f - 1) * sisz
    struct.pack_into('<I', se, fh + 12, 0)         # ctime = 0 (high half)
    struct.pack_into('<I', se, fh + 36, 2)         # version = 2 (low half)
    se = bytes(se)
    open(sys.argv[1] + '.shared', 'wb').write(se)
    print(f'  manufactured: g -> inode {ea_f}, refcount 2 (ctime 0, version 2), '
          f'both i_blocks 120')

# --- the block named by f and g ---
sb2, bbs, bfirst, bgd, bisz, bseed = load(sys.argv[2])
rf2, of2 = rec(sb2, bbs, bgd, bisz, 12)
rg2, og2 = rec(sb2, bbs, bgd, bisz, 13)
blk_f = u32(rf2, 104)
blk_g = u32(rg2, 104)
print(f'  blocks libext2fs made: f->{blk_f}, g->{blk_g} (it does not share)')
struct.pack_into('<I', rg2, 104, blk_f)
sb2[og2:og2 + bisz] = rg2
struct.pack_into('<I', sb2, blk_f * bbs + 4, 2)     # h_refcount 2
free_block(sb2, bbs, bfirst, bgd, blk_g)
open(sys.argv[2] + '.shared', 'wb').write(sb2)
print(f'  manufactured: g -> block {blk_f}, refcount 2')
PY
    for i in "$SE" "$SB"; do
        if e2fsck -fn "$i.shared" >/dev/null 2>&1; then
            echo "  e2fsck -fn $i.shared: clean"
        else
            echo "  e2fsck -fn $i.shared: FOUND ERRORS"
        fi
    done
    echo '  the driver reads both files and releases by count (unit tests);'
    echo '  room for both shapes as written by libext2fs first:'
    for i in "$SE" "$SB"; do
        e2fsck -fn "$i" >/dev/null 2>&1 \
            && echo "  e2fsck -fn $i: clean" \
            || echo "  e2fsck -fn $i: FOUND ERRORS (the parent is uncharged)"
    done
else
    echo '  skipped: /usr/include/ext2fs/ext2fs.h is not installed'
fi

echo ''
echo '=== H: h_blocks is a count of one - no multi-block xattr is a format'
if [ -f /usr/include/ext2fs/ext2fs.h ]; then
    H=$DIR/hblocks.img
    mkimg "$H" 64M 256 '^has_journal,^metadata_csum'
    cat >"$DIR/setmany.c" <<'CEOF'
#include <ext2fs/ext2fs.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
int main(int argc, char **argv) {
    ext2_filsys fs;
    struct ext2_xattr_handle *h;
    errcode_t err;
    unsigned long ino = strtoul(argv[2], NULL, 0);
    size_t len = strtoul(argv[3], NULL, 0);
    err = ext2fs_open(argv[1], EXT2_FLAG_RW | EXT2_FLAG_64BITS, 0, 0,
                      unix_io_manager, &fs);
    if (err) { fprintf(stderr, "open: %s\n", error_message(err)); return 1; }
    err = ext2fs_read_bitmaps(fs);
    if (err) { fprintf(stderr, "bitmaps: %s\n", error_message(err)); return 1; }
    err = ext2fs_xattrs_open(fs, ino, &h);
    if (err) { fprintf(stderr, "xattrs_open: %s\n", error_message(err)); return 1; }
    char *v = malloc(len);
    memset(v, 0x5a, len);
    char name[64];
    for (int i = 0;; i++) {
        snprintf(name, sizeof name, "user.a%03d", i);
        err = ext2fs_xattr_set(h, name, v, len);
        if (err) {
            printf("  libext2fs set %d attributes of %zu bytes, then refused %s:"
                   " errcode %ld (EXT2_ET_EA_NO_SPACE)\n", i, len, name, (long)err);
            break;
        }
    }
    err = ext2fs_xattrs_write(h);
    if (err) { fprintf(stderr, "xattrs_write: %s\n", error_message(err)); return 1; }
    ext2fs_xattrs_close(&h);
    ext2fs_flush(fs);
    ext2fs_close_free(&fs);
    return 0;
}
CEOF
    cc -O1 -o "$DIR/setmany" "$DIR/setmany.c" -I/usr/include -L/usr/lib -lext2fs -lcom_err
    "$DIR/setmany" "$H" 12 300
    python3 - "$H" <<'PY'
import struct, sys
d = bytearray(open(sys.argv[1], 'rb').read())
bs = 1024
sb = d[1024:2048]
gd = d[2048:3072]
it = struct.unpack_from('<I', gd, 8)[0]
isz = struct.unpack_from('<H', sb, 88)[0]
rec = d[it * bs + 11 * isz: it * bs + 12 * isz]
acl = struct.unpack_from('<I', rec, 104)[0]
b = acl * bs
print(f'  file_acl = {acl}')
print(f'  header: magic 0x{struct.unpack_from("<I", d, b)[0]:08x}'
      f'  refcount {struct.unpack_from("<I", d, b + 4)[0]}'
      f'  h_blocks {struct.unpack_from("<I", d, b + 8)[0]}')
struct.pack_into('<I', d, b + 8, 2)
open(sys.argv[1] + '.two', 'wb').write(d)
print('  patched a copy to h_blocks = 2')
PY
    e2fsck -fn "$H" >/dev/null 2>&1 \
        && echo "  e2fsck -fn: clean" \
        || echo "  e2fsck -fn: FOUND ERRORS"
    e2fsck -fn "$H.two" >/dev/null 2>&1 \
        && echo "  e2fsck -fn on h_blocks = 2: accepted (wrong)" \
        || echo "  e2fsck -fn on h_blocks = 2: refuses it (h_blocks > 1 is not a format)"
else
    echo '  skipped: /usr/include/ext2fs/ext2fs.h is not installed'
fi

# === I: the crash window - what e2fsck makes of a half-done metadata write
#
# The driver writes a new xattr block, then makes the inode name it, and only
# then releases the old storage. A crash between the two leaves one of the two
# states this section manufactures by hand: storage allocated but unnamed (a
# leak), or a name the free-space bookkeeping disagrees with (a dangling
# pointer). Both are e2fsck-visible damage; only the second is what a reversed
# write order would leave, and the driver's order never produces it.
echo
echo "=== I: the crash window - what e2fsck makes of a half-done metadata write"
mkdir -p "$DIR/I"
IB=$DIR/I/blk.img
IE=$DIR/I/ea.img
truncate -s 16M "$IB"
mke2fs -q -F -t ext4 -b 1024 -I 256 -O ^has_journal,^metadata_csum "$IB"
debugfs -w -R "write $DIR/f.txt f" "$IB" >/dev/null 2>&1
python3 - "$P" <<'PY'
import sys
open(sys.argv[1], 'wb').write(bytes([0x3c]) * 300)
PY
debugfs -w -R "ea_set -f $P f user.small" "$IB" >/dev/null 2>&1
truncate -s 32M "$IE"
mke2fs -q -F -t ext4 -b 1024 -I 256 -O ^has_journal,^metadata_csum,ea_inode "$IE"
cat >"$DIR/I/setx.c" <<'C'
#include <ext2fs/ext2fs.h>
#include <stdlib.h>
#include <string.h>
int main(int argc, char **argv) {
    ext2_filsys fs;
    struct ext2_xattr_handle *h;
    size_t len = (size_t)atoi(argv[3]);
    char *v = malloc(len);
    memset(v, 0x5a, len);
    if (ext2fs_open(argv[1], EXT2_FLAG_RW | EXT2_FLAG_64BITS, 0, 0,
                    unix_io_manager, &fs)) return 1;
    if (ext2fs_read_bitmaps(fs)) return 2;
    if (ext2fs_xattrs_open(fs, (ext2_ino_t)atoi(argv[2]), &h)) return 3;
    if (ext2fs_xattrs_read(h)) return 4;
    if (ext2fs_xattr_set(h, "user.huge", v, len)) return 5;
    if (ext2fs_xattrs_write(h)) return 6;
    if (ext2fs_xattrs_close(&h)) return 7;
    if (ext2fs_flush(fs)) return 8;
    ext2fs_close_free(&fs);
    return 0;
}
C
if [ -f /usr/include/ext2fs/ext2fs.h ]; then
    gcc -O1 -o "$DIR/I/setx" "$DIR/I/setx.c" -I/usr/include -L/usr/lib -lext2fs -lcom_err 2>/dev/null
    printf 'hi\n' >"$DIR/I/g.txt"
    debugfs -w -R "write $DIR/I/g.txt g" "$IE" >/dev/null 2>&1
    "$DIR/I/setx" "$IE" 12 60000 || echo "  libext2fs could not write the hidden inode"
    python3 - "$IB" "$IE" <<'PY'
import struct, sys
bs, isz, sb, gd = 1024, 256, 1024, 2048
def load(p):
    d = bytearray(open(p, 'rb').read())
    it = struct.unpack_from('<I', d, gd + 8)[0]
    return d, it
def ioff(it, ino): return it * bs + (ino - 1) * isz
d, it = load(sys.argv[1])
p = ioff(it, 12)
acl = struct.unpack_from('<I', d, p + 104)[0]
print(f'  block shape: file_acl {acl}, i_blocks {struct.unpack_from("<I", d, p + 28)[0]}')
L = bytearray(d); struct.pack_into('<I', L, p + 104, 0); struct.pack_into('<I', L, p + 28, 2)
open(sys.argv[1] + '.leak', 'wb').write(L)
D = bytearray(d); struct.pack_into('<I', D, p + 104, 1300)
open(sys.argv[1] + '.dangle', 'wb').write(D)
print('  made .leak (block allocated, inode no longer names it) and .dangle (a name for a free block)')
e, it = load(sys.argv[2])
p = ioff(it, 12)
extra = struct.unpack_from('<H', e, p + 128)[0]
ifirst = 128 + extra
inum = struct.unpack_from('<I', e, p + ifirst + 4 + 4)[0]
struct.pack_into('<I', e, p + 28, 120)          # charge the parent (libext2fs does not)
open(sys.argv[2] + '.charged', 'wb').write(e)
print(f'  inode shape: entry names hidden inode {inum}; parent charged 120 -> .charged')
L = bytearray(e); struct.pack_into('<I', L, p + ifirst + 4 + 4, 0)
open(sys.argv[2] + '.leak', 'wb').write(L)
# dangling: free the hidden inode and its data blocks, keep the entry naming it
D = bytearray(e)
ib = struct.unpack_from('<I', D, gd + 4)[0]
idx = inum - 1
D[ib * bs + idx // 8] &= ~(1 << (idx % 8))
struct.pack_into('<H', D, gd + 14, struct.unpack_from('<H', D, gd + 14)[0] + 1)
struct.pack_into('<I', D, sb + 16, struct.unpack_from('<I', D, sb + 16)[0] + 1)
o = ioff(it, inum); r = D[o:o + isz]
root = 40
depth = r[root + 6]
if depth == 0:
    entries, = struct.unpack_from('<H', r, root + 2)
    for i in range(entries):
        at = root + 12 + 12 * i
        blk = struct.unpack_from('<I', r, at)[0]
        n, = struct.unpack_from('<H', r, at + 4)
        bm = struct.unpack_from('<I', D, gd)[0]
        first = 0
        for b in range(blk, blk + n):
            D[bm * bs + (b - first) // 8] &= ~(1 << ((b - first) % 8))
D[o:o + isz] = b'\0' * isz
open(sys.argv[2] + '.dangle', 'wb').write(D)
print('  made .leak (entry forgets the inode) and .dangle (entry names a freed inode with freed data)')
PY
    for f in "$IB.leak" "$IB.dangle" "$IE.charged" "$IE.leak" "$IE.dangle"; do
        echo "  $(basename "$f") e2fsck -fn:"
        e2fsck -fn "$f" 2>&1 | grep -vE '^e2fsck|^第.*遍|^$' | head -4 | sed 's/^/    /'
        e2fsck -fn "$f" >/dev/null 2>&1 && echo "    clean" || echo "    rc=$?"
    done
    echo "  e2fsck -fn on $DIR/I/ea.img itself (uncharged parent, library shape):"
    e2fsck -fn "$IE" 2>&1 | grep -vE '^e2fsck|^第.*遍|^$' | head -2 | sed 's/^/    /'
else
    echo '  skipped: /usr/include/ext2fs/ext2fs.h is not installed'
fi

echo
echo '=== J: a 4 KiB-block volume (log_block_size = 2)'
B4=$DIR/b4k.img
rm -f "$B4"
truncate -s 64M "$B4"
mke2fs -q -F -t ext4 -b 4096 -I 256 -O ^has_journal,ea_inode "$B4"
debugfs -w -R "write $DIR/f.txt f" "$B4" >/dev/null 2>&1
dumpe2fs -h "$B4" 2>/dev/null | grep -E 'Block size|Inode size' | sed 's/^/  /'
python3 - "$B4" <<'PY'
import struct, sys
d = open(sys.argv[1], 'rb').read()
log, = struct.unpack_from('<I', d[1024:], 24)
print(f'  superblock at byte 1024 (block 0); log_block_size {log} -> {1024 << log} bytes')
PY
e2fsck -fn "$B4" >/dev/null 2>&1 && echo '  e2fsck -fn: clean' || echo '  e2fsck -fn: FOUND ERRORS'
echo "  pin: MPOS_EXT4_B4K_IMG=$B4"
echo "  writer referee: MPOS_EXT4_XATTR_OUT=$B4, then run this script again with $B4 as \$2"

echo
echo '=== K: the other block sizes, and the features whose numbers move with them'
printf 'two-kilo blocks\n' >"$DIR/p2k.txt"
printf 'inline on four-kilo\n' >"$DIR/pinl.txt"
printf 'x' >"$DIR/pone.txt"
B2=$DIR/b2k.img
rm -f "$B2"
truncate -s 64M "$B2"
mke2fs -q -F -t ext4 -b 2048 -I 256 -O ^has_journal,ea_inode "$B2"
debugfs -w -R "write $DIR/p2k.txt f" "$B2" >/dev/null 2>&1
dumpe2fs -h "$B2" 2>/dev/null | grep -E 'Block size|Inode size' | sed 's/^/  2k /'
e2fsck -fn "$B2" >/dev/null 2>&1 && echo '  2k e2fsck -fn: clean' || echo '  2k e2fsck -fn: FOUND ERRORS'
BI=$DIR/b4k-inline.img
rm -f "$BI"
truncate -s 64M "$BI"
mke2fs -q -F -t ext4 -b 4096 -I 256 -O inline_data,^has_journal,^metadata_csum "$BI" 2>/dev/null
debugfs -w -R "write $DIR/pinl.txt small" "$BI" >/dev/null 2>&1
debugfs -w -R "write $DIR/pone.txt tiny" "$BI" >/dev/null 2>&1
debugfs -w -R "mkdir d" "$BI" >/dev/null 2>&1
debugfs -R "stat small" "$BI" 2>/dev/null | grep -E 'Flags:|Size:' | sed 's/^/  4k-inline small /'
e2fsck -fn "$BI" >/dev/null 2>&1 && echo '  4k-inline e2fsck -fn: clean' || echo '  4k-inline e2fsck -fn: FOUND ERRORS'
BB=$DIR/b4k-bigalloc.img
rm -f "$BB"
truncate -s 128M "$BB"
mke2fs -q -F -t ext4 -b 4096 -C 65536 -O bigalloc,^has_journal "$BB" 2>/dev/null
debugfs -w -R "write $DIR/p2k.txt f" "$BB" >/dev/null 2>&1
dumpe2fs -h "$BB" 2>/dev/null | grep -E 'Block size|Cluster size|Clusters per group|Free blocks' | sed 's/^/  4k-bigalloc /'
e2fsck -fn "$BB" >/dev/null 2>&1 && echo '  4k-bigalloc e2fsck -fn: clean' || echo '  4k-bigalloc e2fsck -fn: FOUND ERRORS'
# §3.91: the same 64 KiB allocation unit with the volume's own journal on -
# the two units meet here (the log's blocks are 4 KiB, a file's data is charged
# in 64 KiB clusters), so the write pins exercise the transaction and the
# cluster in one call. mke2fs writes the empty log; this script leaves it empty.
BJ=$DIR/b4k-bigalloc-j.img
rm -f "$BJ"
truncate -s 128M "$BJ"
mke2fs -q -F -t ext4 -b 4096 -C 65536 -O bigalloc "$BJ" 2>/dev/null
debugfs -w -R "write $DIR/p2k.txt f" "$BJ" >/dev/null 2>&1
dumpe2fs -h "$BJ" 2>/dev/null | grep -E 'Block size|Cluster size|Journal inode|Free blocks' | sed 's/^/  4k-bigalloc-j /'
e2fsck -fn "$BJ" >/dev/null 2>&1 && echo '  4k-bigalloc-j e2fsck -fn: clean' || echo '  4k-bigalloc-j e2fsck -fn: FOUND ERRORS'
debugfs -R "stat f" "$BJ" 2>/dev/null | grep -E 'Blockcount|EXTENTS' | sed 's/^/  4k-bigalloc-j f /'
echo "  pins: MPOS_EXT4_B2K_IMG=$B2"
echo "        MPOS_EXT4_B4K_INLINE_IMG=$BI"
echo "        MPOS_EXT4_B4K_BIGALLOC_IMG=$BB"
echo "        MPOS_EXT4_B4K_BIGALLOC_J_IMG=$BJ"
echo "  writer referee: MPOS_EXT4_XATTR_OUT=$B2 or $BI (both have a file f to write on)"

echo
echo '=== L: a dirty journal on a 4 KiB-block volume is replayed at mount'
LJ=$DIR/j4k.img
rm -f "$LJ"
truncate -s 134217728 "$LJ"
mke2fs -q -F -t ext4 -b 4096 -I 256 -O ^metadata_csum "$LJ" 2>/dev/null
printf 'OLD-CONTENT-4K!\n' >"$DIR/l4k.txt"
debugfs -w -R "write $DIR/l4k.txt f" "$LJ" >/dev/null 2>&1
truncate -s 134217728 "$LJ"
python3 - "$LJ" "$DIR/j4k-dirty.img" <<'PY'
import struct, sys
src, out = sys.argv[1], sys.argv[2]
D = bytearray(open(src, 'rb').read())
SB = 1024
bs = 1024 << struct.unpack_from('<I', D, SB + 24)[0]
gd = (SB // bs + 1) * bs
isz = struct.unpack_from('<H', D, SB + 88)[0]
itab = struct.unpack_from('<I', D, gd + 8)[0]

def extents(ino):
    o = itab * bs + (ino - 1) * isz
    r = D[o:o + isz]
    assert struct.unpack_from('<H', r, 40)[0] == 0xf30a, f'inode {ino} is not extent mapped'
    depth = r[46]
    n, = struct.unpack_from('<H', r, 42)
    out = []
    at = 40 + 12
    for _ in range(n):
        lblk, ln, hi, lo = struct.unpack_from('<IHHI', r, at)
        out.append((lblk, ln, (hi << 16) | lo))
        at += 12
    return depth, out

def phys(ino, logical):
    depth, ex = extents(ino)
    assert depth == 0, f'inode {ino} has depth {depth}'
    for lblk, ln, p in ex:
        if lblk <= logical < lblk + ln:
            return p + (logical - lblk)
    raise SystemExit(f'logical {logical} not mapped')

jfirst = phys(8, 0)
fblock = phys(13, 0)
uuid = bytes(D[SB + 104:SB + 120])
J = jfirst * bs
seq, = struct.unpack_from('>I', D, J + 24)
desc = bytearray(bs)
desc[0:12] = struct.pack('>III', 0xc03b3998, 1, seq)
desc[12:20] = struct.pack('>IHH', fblock, 0, 0x8)
desc[20:36] = uuid
data = bytearray(bs)
data[0:16] = b'REPLAYED-AT-4K!\n'
commit = bytearray(bs)
commit[0:12] = struct.pack('>III', 0xc03b3998, 2, seq)
D[J + 1 * bs:J + 2 * bs] = desc
D[J + 2 * bs:J + 3 * bs] = data
D[J + 3 * bs:J + 4 * bs] = commit
struct.pack_into('>I', D, J + 28, 1)
inc, = struct.unpack_from('<I', D, SB + 96)
struct.pack_into('<I', D, SB + 96, inc | 4)
open(out, 'wb').write(D)
print(f'  crafted one transaction: journal at FS block {jfirst}, '
      f'descriptor/data/commit at log blocks 1/2/3, target FS block {fblock}')
print(f'  s_start = 1, s_sequence = {seq}, RECOVER set')
PY
truncate -s 134217728 "$DIR/j4k-dirty.img"
cp "$DIR/j4k-dirty.img" "$DIR/j4k-referee.img"
e2fsck -fy "$DIR/j4k-referee.img" >"$DIR/L-fy.log" 2>&1
LRC=$?
grep -E '正在恢复日志' "$DIR/L-fy.log" | sed 's/^/  /'
echo "  e2fsck -fy on a copy: rc=$LRC"
debugfs -R "cat f" "$DIR/j4k-referee.img" 2>/dev/null | head -1 | sed 's/^/  replayed content: /'
echo "  pin: MPOS_EXT4_JOURNAL4K_IMG=$DIR/j4k-dirty.img"
echo "  mount referee: mount that pin, then e2fsck -fn on the same file must be clean"

# --- === M: bigalloc's cluster unit at other block/cluster sizes (item 418) --
# The unit is `1 << (s_log_cluster_size - s_log_block_size)`; a 2 KiB-block
# volume's 16 KiB cluster (ratio 8) and a 4 KiB-block volume's 1 MiB cluster
# (ratio 256) are the same derivation the 1 KiB pair (§3.89) and the 4 KiB pair
# (§3.91) take.  Both images carry no journal.
echo
echo "== M: bigalloc at other block/cluster sizes =="
printf 'two-kilo cluster body\n' > "$DIR/f2k.txt"
mkdir -p "$DIR/bigc"
truncate -s 134217728 "$DIR/bigc/b2k.img"
mke2fs -q -F -t ext4 -b 2048 -C 16384 -O bigalloc,^has_journal "$DIR/bigc/b2k.img"
debugfs -w -R "write $DIR/f2k.txt g" "$DIR/bigc/b2k.img" >/dev/null 2>&1
truncate -s 134217728 "$DIR/bigc/b4k256.img"
mke2fs -q -F -t ext4 -b 4096 -C 1048576 -O bigalloc,^has_journal "$DIR/bigc/b4k256.img"
debugfs -w -R "write $DIR/f2k.txt g" "$DIR/bigc/b4k256.img" >/dev/null 2>&1
for IMG in b2k b4k256; do
    echo "  $IMG:"
    dumpe2fs -h "$DIR/bigc/$IMG.img" 2>/dev/null | grep -E 'Block size|Cluster size|Free blocks' | sed 's/^/    /'
    debugfs -R "stat g" "$DIR/bigc/$IMG.img" 2>/dev/null | grep -E 'Blockcount|EXTENTS' | sed 's/^/    /'
    if e2fsck -fn "$DIR/bigc/$IMG.img" >"$DIR/M-$IMG.log" 2>&1; then echo "    e2fsck -fn: rc=0"; else echo "    e2fsck -fn: rc=$?"; fi
done
echo "  pins (the two env tests write into these images; rebuild them per run):"
echo "    MPOS_EXT4_B2K_BIGALLOC_IMG=$DIR/bigc/b2k.img    (ratio 8: 40000 bytes -> 3 clusters, 96 sectors)"
echo "    MPOS_EXT4_B4K_1M_IMG=$DIR/bigc/b4k256.img      (ratio 256: 100000 bytes -> 1 cluster, 2048 sectors)"

# --- === N: a block-mapped volume (item 419) ------------------------------
# Without the `extents` feature every inode is a block map: the fifteen words
# of i_block are direct, single-, double- and triple-indirect pointers, and a
# 1 200 000-byte file on 1 KiB blocks spills through (IND) and (DIND).  This is
# the shape the driver's `block_map_lookup`/`block_map_ensure` take; the pin
# reads it and appends through the double-indirect path.  (A `bigalloc` volume
# can never be block-mapped: mke2fs refuses `-O bigalloc,^extent`.)
echo
echo "== N: a block-mapped volume =="
mkdir -p "$DIR/bmap"
python3 - "$DIR/bmap/big.bin" <<'PY'
import sys
open(sys.argv[1], "wb").write(bytes((i * 7 + 3) & 0xff for i in range(1200000)))
PY
truncate -s 67108864 "$DIR/bmap/bm.img"
mke2fs -q -F -t ext4 -b 1024 \
    -O ^extent,^has_journal,^metadata_csum,^64bit,^flex_bg,^orphan_file,^ea_inode,^dir_index,^large_file \
    "$DIR/bmap/bm.img"
debugfs -w -R "write $DIR/bmap/big.bin big" "$DIR/bmap/bm.img" >/dev/null 2>&1
echo "  features:"
dumpe2fs -h "$DIR/bmap/bm.img" 2>/dev/null | grep -E 'Block size|Filesystem features' | sed 's/^/    /'
echo "  the file's block map:"
debugfs -R "stat big" "$DIR/bmap/bm.img" 2>/dev/null | sed -n '/^BLOCKS:/,/^TOTAL/p' | sed 's/^/    /'
if e2fsck -fn "$DIR/bmap/bm.img" >"$DIR/N-bmap.log" 2>&1; then echo "  e2fsck -fn: rc=0"; else echo "  e2fsck -fn: rc=$?"; fi
echo "  pin (the env test writes into this image; rebuild it per run):"
echo "    MPOS_EXT4_BMAP_IMG=$DIR/bmap/bm.img    (1 KiB blocks; 1200000-byte file; direct + (IND) + (DIND))"

# --- === O: a block map's triple-indirect level (item 420) -----------------
# A block map reaches its fourth level only past 12 + 256 + 65 536 blocks -
# logical 65 804 (~64.3 MiB at 1 KiB blocks).  A 70 000 000-byte file on a
# 1 KiB block-mapped image spills through (TIND), then (DIND) and (IND); the
# pin reads across all four levels and appends through the triple-indirect
# allocator.
echo
echo "== O: a block map's triple-indirect level =="
mkdir -p "$DIR/bmap3"
python3 - "$DIR/bmap3/big3.bin" <<'PY'
import sys
open(sys.argv[1], "wb").write(bytes((i * 11 + 5) & 0xff for i in range(70000000)))
PY
truncate -s 104857600 "$DIR/bmap3/bm3.img"
mke2fs -q -F -t ext4 -b 1024 \
    -O ^extent,^has_journal,^metadata_csum,^64bit,^flex_bg,^orphan_file,^ea_inode,^dir_index,^large_file \
    "$DIR/bmap3/bm3.img"
debugfs -w -R "write $DIR/bmap3/big3.bin big3" "$DIR/bmap3/bm3.img" >/dev/null 2>&1
echo "  the file's block map (the (TIND) word is i_block[14]):"
debugfs -R "stat big3" "$DIR/bmap3/bm3.img" 2>/dev/null | grep -oE '\(TIND\):[0-9]+, \(DIND\):[0-9]+, \(IND\):[0-9]+' | sed 's/^/    /'
debugfs -R "stat big3" "$DIR/bmap3/bm3.img" 2>/dev/null | grep -oE 'TOTAL: [0-9]+' | sed 's/^/    /'
debugfs -R "stat big3" "$DIR/bmap3/bm3.img" 2>/dev/null | grep -E "Size:|Blockcount" | sed 's/^/    /'
if e2fsck -fn "$DIR/bmap3/bm3.img" >"$DIR/O-bmap3.log" 2>&1; then echo "  e2fsck -fn: rc=0"; else echo "  e2fsck -fn: rc=$?"; fi
echo "  pin (the env test writes into this image; rebuild it per run):"
echo "    MPOS_EXT4_BMAP3_IMG=$DIR/bmap3/bm3.img    (1 KiB blocks; 70000000-byte file; (TIND) at logical 65804)"

# --- === P: a huge_file inode's i_blocks unit (item 421) -------------------
# With the `huge_file` inode flag set, i_blocks counts **filesystem blocks**,
# not 512-byte sectors.  Measured the e2fsprogs way: the flag on a one-block
# 4 KiB file makes e2fsck answer `i_blocks 为 8，应为 1`; setting `blocks 1`
# makes it clean.  The pin writes one more block through the block map and
# requires the record to say 2.
echo
echo "== P: a huge_file inode's i_blocks unit =="
mkdir -p "$DIR/huge"
printf 'huge file body, forty bytes of padding\n' > "$DIR/huge/h.txt"
truncate -s 33554432 "$DIR/huge/h.img"
mke2fs -q -F -t ext4 -b 4096 \
    -O ^extent,^has_journal,^metadata_csum,^64bit,^flex_bg,^orphan_file,^ea_inode,^dir_index,^large_file \
    "$DIR/huge/h.img"
debugfs -w -R "write $DIR/huge/h.txt h" "$DIR/huge/h.img" >/dev/null 2>&1
echo "  before the flag:"
debugfs -R "stat h" "$DIR/huge/h.img" 2>/dev/null | grep -E "Flags|Size:|Blockcount" | sed 's/^/    /'
debugfs -w -R "set_inode_field h flags 0x40000" "$DIR/huge/h.img" >/dev/null 2>&1
echo "  with the huge_file flag (sectors would be 8, filesystem blocks are 1):"
e2fsck -fn "$DIR/huge/h.img" 2>&1 | grep -E "i_blocks" | sed 's/^/    /'
debugfs -w -R "set_inode_field h blocks 1" "$DIR/huge/h.img" >/dev/null 2>&1
debugfs -R "stat h" "$DIR/huge/h.img" 2>/dev/null | grep -E "Flags|Blockcount" | sed 's/^/    /'
if e2fsck -fn "$DIR/huge/h.img" >"$DIR/P-huge.log" 2>&1; then echo "  e2fsck -fn: rc=0"; else echo "  e2fsck -fn: rc=$?"; fi
echo "  pin (the env test writes into this image; rebuild it per run):"
echo "    MPOS_EXT4_HUGE_IMG=$DIR/huge/h.img    (4 KiB blocks; one block; huge_file flag; i_blocks 1)"

# --- === Q: a size larger than 4 GiB is two on-disk words (item 424) --------
# ext2's `i_dir_acl` is a regular file's `i_size_high`; a size past 4 GiB is
# therefore in the record, and a *sparse* file can have one on a medium that
# cannot hold it.  The driver read both halves all along but refused an offset
# past `u32::MAX` bytes on the **write** side - measured: the write answered
# `FileTooBig`.  This section builds the image the pin uses: 64 MiB of 1 KiB
# blocks, a one-block file, then its size set to 5 GiB by debugfs (e2fsck
# accepts a size the medium cannot hold because the file is sparse).
echo
echo "== Q: a file larger than 4 GiB, sparsely =="
mkdir -p "$DIR/big"
printf 'hello big\n' > "$DIR/big/b.txt"
truncate -s 67108864 "$DIR/big/big.img"
mke2fs -q -F -t ext4 -b 1024 -O ^has_journal,^orphan_file,^metadata_csum "$DIR/big/big.img"
debugfs -w -R "write $DIR/big/b.txt f" "$DIR/big/big.img" >/dev/null 2>&1
debugfs -w -R "set_inode_field f size 5368709120" "$DIR/big/big.img" >/dev/null 2>&1
echo "  after set_inode_field f size 5368709120:"
debugfs -R "stat f" "$DIR/big/big.img" 2>/dev/null | grep -E "Size:|Blockcount" | sed 's/^/    /'
if e2fsck -fn "$DIR/big/big.img" >"$DIR/Q-big.log" 2>&1; then echo "  e2fsck -fn: rc=0"; else echo "  e2fsck -fn: rc=$?"; fi
echo "  pin (the env test writes into this image; rebuild it per run):"
echo "    MPOS_EXT4_BIG_IMG=$DIR/big/big.img    (1 KiB blocks; f is 5 GiB, one block of bytes)"

# A lazy-initialized block bitmap: mke2fs records every block of the group free
# and leaves the bitmap zero, so the first block the driver took from it was
# the group's own bitmap block (item 428).  The image below has groups 0/1
# initialized and 2+ virgin; a write larger than the free blocks before it
# crosses into the first virgin group.  The pin rebuilds its copy per run.
echo
echo "== R: a block bitmap mke2fs left uninitialized =="
mkdir -p "$DIR/bu"
truncate -s 134217728 "$DIR/bu/block-uninit.img"
mke2fs -q -F -t ext4 -b 1024 -I 256 \
    -O ^has_journal,^flex_bg,^orphan_file,^dir_index "$DIR/bu/block-uninit.img"
echo "  groups before the first virgin one (free, flags):"
python3 - "$DIR/bu/block-uninit.img" <<'PY'
import struct, sys
d = open(sys.argv[1], 'rb').read()
sb = 1024
bpg = struct.unpack_from('<I', d, sb + 32)[0]
ipg = struct.unpack_from('<I', d, sb + 40)[0]
isz = struct.unpack_from('<H', d, sb + 88)[0]
dsc = struct.unpack_from('<H', d, sb + 254)[0] or 32
print(f"    blocks/group {bpg}, inodes/group {ipg}, inode size {isz}")
for g in range(6):
    o = (sb + (4 if d[sb + 0] else 1) * 1024) * 0 + 2048 + g * dsc
    bb, ib, it, fb, fi, used, fl = struct.unpack_from('<IIIHHHH', d, o)
    print(f"    group {g}: free {fb}, block bitmap {bb}, flags 0x{fl:x}"
          + (" (BLOCK_UNINIT)" if fl & 2 else ""))
PY
if e2fsck -fn "$DIR/bu/block-uninit.img" >"$DIR/R-bu.log" 2>&1; then
    echo "  e2fsck -fn: rc=0"
else
    echo "  e2fsck -fn: rc=$?"
fi
echo "  pin (copy the image before a run; the pin writes the first virgin group):"
echo "    MPOS_EXT4_BLOCK_UNINIT_IMG=$DIR/bu/block-uninit.img"

# §3.107: a `bigalloc` volume's virgin groups. `mke2fs` leaves most groups of a
# 1 KiB-block / 16 KiB-cluster volume `_BLOCK_UNINIT` (flags 0x7) with the
# descriptor's free count already net of the clusters this group's bitmap, inode
# bitmap and inode table touch (129 here: 2 blocks in the first cluster and 2048
# inode-table blocks across 128 more). The driver must lay such a bitmap down in
# **clusters** - and the pin needs the allocation that would land in one, so the
# image is filled to exactly the end of group 1 and no further.
BBU="$DIR/bigalloc-uninit"
mkdir -p "$BBU"
NF="$BBU/nf.img"
truncate -s 1G "$NF"
mke2fs -q -F -t ext4 -b 1024 -C 16384 -O bigalloc,^flex_bg,^has_journal "$NF"
FILL="$BBU/fill.bin"
COUNT=$(python3 - "$NF" <<'PY'
import struct, sys
d = open(sys.argv[1], "rb").read()
gd = 2 * 1024
free = []
for g in range(2):
    o = gd + g * 64
    free.append(struct.unpack_from("<H", d, o + 12)[0])
print(free[0] + free[1] - 8)
PY
)
dd if=/dev/urandom of="$FILL" bs=16384 count="$COUNT" status=none
debugfs -w -R "write $FILL f" "$NF" >/dev/null 2>&1
python3 - "$NF" <<'PY'
import struct, sys
d = open(sys.argv[1], "rb").read()
gd = 2 * 1024
for g in range(4):
    o = gd + g * 64
    bb, ib, it, fb, fi = struct.unpack_from("<IIIHH", d, o)
    flags = struct.unpack_from("<H", d, o + 18)[0]
    print("  g%d bb=%d ib=%d it=%d free=%d flags=%#x" % (g, bb, ib, it, fb, flags))
PY
if e2fsck -fn "$NF" > "$BBU/fn.log" 2>&1; then rc=0; else rc=$?; fi
echo "  filled to group 1's end: e2fsck -fn rc=$rc"
tail -1 "$BBU/fn.log" | sed 's/^/  /'
cp "$NF" "$BBU/nf-pin.img"
echo "  pin (copy the image before a run; the pin fills the last clusters and"
echo "  then takes one cluster from the virgin group 2):"
echo "    MPOS_EXT4_BIGALLOC_UNINIT_IMG=$BBU/nf-pin.img"

# §3.108: the cluster ratio is the format's, not a measurement's shadow. The
# superblock guard once refused anything over 256 *blocks*; e2fsprogs forms
# clusters up to 256 MiB (1 GiB is "invalid cluster size"), so volumes at 512,
# 1024 and 8192 blocks per cluster are valid and the allocator's arithmetic is
# already in the cluster unit. Each image below is written by the driver's own
# pin (§3.108's `MPOS_EXT4_BIGALLOC_RATIO_IMG`), then read back by e2fsck.
BRAT="$DIR/bigalloc-ratios"
mkdir -p "$BRAT"
printf 'hello bigalloc\n' > "$BRAT/f.txt"
# 268 435 456 is the format's 256 MiB ceiling (§3.110): e2fsprogs forms it
# only on a volume large enough to hold the group, and the group steps down
# to 8184 clusters, so it needs its own 8 GiB image.
for C in 2048 32768 131072 524288 1048576 8388608 268435456; do
    case $C in
        2048|32768|131072|524288) SZ=32M ;;
        268435456) SZ=8G ;;
        *) SZ=512M ;;
    esac
    IMG="$BRAT/r$C.img"
    rm -f "$IMG"
    truncate -s "$SZ" "$IMG"
    mke2fs -q -F -t ext4 -b 1024 -C "$C" -O bigalloc,^has_journal "$IMG"
    debugfs -w -R "write $BRAT/f.txt f" "$IMG" >/dev/null 2>&1
    cp "$IMG" "$IMG.rw"
    if e2fsck -fn "$IMG" > "$BRAT/fn-$C.log" 2>&1; then rc=0; else rc=$?; fi
    echo "  ratio $C ($((C / 1024)) KiB cluster): e2fsck -fn rc=$rc"
    echo "    MPOS_EXT4_BIGALLOC_RATIO_IMG=$IMG.rw"
done

# ---- §3.111: a virgin backup group --------------------------------------
# A backup group's descriptor already excludes its superblock copy, the
# descriptor copy and the reserved GDT (measured: 257 blocks on this 32 MiB
# 1 KiB image, free 7935 of 8192). Marking it `_BLOCK_UNINIT` on an otherwise
# clean image makes the first allocation from it exercise the layout the
# driver used to charge twice.
BB=$PWD/build/xprobe-bbk
rm -rf "$BB" && mkdir -p "$BB"
truncate -s 32M "$BB/v.img"
mke2fs -q -F -t ext4 -b 1024 -I 256 -O ^has_journal,^orphan_file,dir_index "$BB/v.img"
python3 - "$BB/v.img" "$BB/vb.img" <<'PY'
import struct, sys
src, dst = sys.argv[1], sys.argv[2]
d = bytearray(open(src, "rb").read())
T = []
for i in range(256):
    c = i
    for _ in range(8):
        c = (c >> 1) ^ (0x82F63B78 if c & 1 else 0)
    T.append(c)
def crc(c, b):
    for x in b:
        c = (c >> 8) ^ T[(c ^ x) & 0xff]
    return c
sb = 1024
seed = struct.unpack_from("<I", d, sb + 624)[0]
bpg = struct.unpack_from("<I", d, sb + 32)[0]
ds = struct.unpack_from("<H", d, sb + 254)[0]
g, off = 1, 2 * 1024 + struct.unpack_from("<H", d, sb + 254)[0]
off = 2 * 1024 + g * ds
bb, ib, it = struct.unpack_from("<III", d, off)
d[bb * 1024:(bb + 1) * 1024] = b"\0" * 1024
struct.pack_into("<H", d, off + 18, struct.unpack_from("<H", d, off + 18)[0] | 0x2)
sum_ = crc(seed, bytes(d[bb * 1024:bb * 1024 + (bpg + 7) // 8]))
struct.pack_into("<H", d, off + 24, sum_ & 0xffff)
struct.pack_into("<H", d, off + 56, sum_ >> 16)
tmp = bytearray(d[off:off + ds]); tmp[30] = tmp[31] = 0
struct.pack_into("<H", d, off + 30, crc(crc(seed, struct.pack("<I", g)), bytes(tmp)) & 0xffff)
open(dst, "wb").write(d)
PY
echo "== a virgin backup group (item 439)"
debugfs -R "stat <2>" "$BB/vb.img" >/dev/null 2>&1
python3 - "$BB/vb.img" <<'PY'
import struct, sys
d = open(sys.argv[1], "rb").read(); sb = 1024
ds = struct.unpack_from("<H", d, sb + 254)[0]
for g in (0, 1, 2, 3):
    off = 2 * 1024 + g * ds
    print("  group %d: flags %#x free %d bb %d" % (
        g, struct.unpack_from("<H", d, off + 18)[0],
        struct.unpack_from("<H", d, off + 12)[0],
        struct.unpack_from("<I", d, off)[0]))
PY
e2fsck -fn "$BB/vb.img" >/dev/null 2>&1 && echo "  e2fsck -fn: clean"
echo "MPOS_EXT4_BACKUP_UNINIT_IMG=$BB/vb.img"

# ---- §3.112: a virgin flex leader ---------------------------------------
# With flex_bg, a flex's first group hosts every member's bitmap and inode
# table; its descriptor already excludes all of them (8 x 514 = 4112 blocks,
# free 4080 of 8192 on this `-G 8` image). Marking that leader `_BLOCK_UNINIT`
# on an otherwise clean image is the case the driver's `own` used to miss.
FL=$PWD/build/xprobe-fl
rm -rf "$FL" && mkdir -p "$FL"
truncate -s 256M "$FL/f.img"
mke2fs -q -F -t ext4 -b 1024 -I 256 -G 8 -O ^has_journal,^orphan_file,dir_index "$FL/f.img"
python3 - "$FL/f.img" "$FL/fv.img" <<'PY'
import struct, sys
d = bytearray(open(sys.argv[1], "rb").read())
T = []
for i in range(256):
    c = i
    for _ in range(8):
        c = (c >> 1) ^ (0x82F63B78 if c & 1 else 0)
    T.append(c)
def crc(c, b):
    for x in b:
        c = (c >> 8) ^ T[(c ^ x) & 0xff]
    return c
sb = 1024
seed = struct.unpack_from("<I", d, sb + 624)[0]
bpg = struct.unpack_from("<I", d, sb + 32)[0]
ds = struct.unpack_from("<H", d, sb + 254)[0]
# The second flex of a `-G 8` volume starts at group 8.
g, off = 8, 2 * 1024 + 8 * struct.unpack_from("<H", d, sb + 254)[0]
bb, ib, it = struct.unpack_from("<III", d, off)
d[bb * 1024:(bb + 1) * 1024] = b"\0" * 1024
struct.pack_into("<H", d, off + 18, struct.unpack_from("<H", d, off + 18)[0] | 0x2)
v = crc(seed, bytes(d[bb * 1024:bb * 1024 + (bpg + 7) // 8]))
struct.pack_into("<H", d, off + 24, v & 0xffff)
struct.pack_into("<H", d, off + 56, v >> 16)
tmp = bytearray(d[off:off + ds]); tmp[30] = tmp[31] = 0
struct.pack_into("<H", d, off + 30, crc(crc(seed, struct.pack("<I", g)), bytes(tmp)) & 0xffff)
open(sys.argv[2], "wb").write(d)
PY
echo "== a virgin flex leader (item 440)"
python3 - "$FL/fv.img" <<'PY'
import struct, sys
d = open(sys.argv[1], "rb").read(); sb = 1024
ds = struct.unpack_from("<H", d, sb + 254)[0]
for g in (8, 9):
    off = 2 * 1024 + g * ds
    print("  group %d: flags %#x free %d bb %d" % (
        g, struct.unpack_from("<H", d, off + 18)[0],
        struct.unpack_from("<H", d, off + 12)[0],
        struct.unpack_from("<I", d, off)[0]))
PY
# This image is deliberately **invalid**: a flex leader's own inode table sits
# in its range, so `_BLOCK_UNINIT` there contradicts the blocks it holds and
# e2fsck refuses it (`组 8 块已被使用，但组被标记为 BLOCK_UNINIT`) - a virgin
# flex leader is not a state a valid volume can have. The driver's `own`
# arithmetic is pinned against this constructed state, not against a contract.
e2fsck -fn "$FL/fv.img" 2>&1 | grep -E "BLOCK_UNINIT|错误|clean" | head -2
echo "MPOS_EXT4_FLEX_UNINIT_IMG=$FL/fv.img"
