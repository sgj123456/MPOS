#!/bin/sh
# probe-ext4-xattr.sh - the two on-disk layouts ext4 gives an xattr, measured.
#
# Section A: a 256-byte inode keeps two small attributes in its extra area.
# Section B: a value too large for the area gets its own block, with a header,
#            a block checksum on a metadata_csum volume and a per-entry hash.
# Section C: the reference tools referee both: e2fsck -fn must find nothing to
#            fix, and the 128-byte-inode image must keep the same block format.
# Section D (optional, $2): an image the kernel driver wrote - e2fsck and
#            debugfs decide whether our bytes are the format or a dialect.
#
# Every number in docs/notes/03-filesystem.md §3.52/§3.52b comes from this
# script. It needs only e2fsprogs (mke2fs, debugfs, e2fsck) - no root, no loop
# device, no mount: files and attributes are written through debugfs, which
# edits the image file directly.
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
    debugfs -R "ea_get -f $DIR/back.bin xbig user.big" "$REFEREE" >/dev/null 2>&1
    python3 - "$DIR/back.bin" <<'PY'
import sys
d = open(sys.argv[1], 'rb').read()
print(f'  ea_get xbig user.big: {len(d)} bytes, set={sorted(set(d))}')
PY
fi