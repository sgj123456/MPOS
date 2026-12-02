#!/bin/sh
# Measure a `sparse_super2` volume: which groups carry a superblock and
# descriptor copy, and the two groups the superblock itself names.
#
# With `sparse_super` the backups sit in group 0, 1 and the powers of 3, 5 and
# 7. With `sparse_super2` they sit only in group 0 and the two groups in
# `s_backup_bgs` (superblock bytes 0x24C and 0x250) - and `mke2fs` sets both
# bits, so a reader that only tests `sparse_super` invents six backup groups on
# an eight-group image and leaves the real copies out of their bitmaps.
#
# Prints the features, the named groups, a raw magic scan (a superblock copy's
# first bytes carry 0xEF53 at +56), a clean e2fsck, and a writable copy for the
# pin `a_sparse_super2_volume_lays_its_backups_where_the_superblock_names_them`.
set -eu
DIR=${1:-build/sparse-super2-probe}
mkdir -p "$DIR"
IMG=$DIR/a.img
rm -f "$IMG"
truncate -s 64M "$IMG"
mke2fs -q -F -t ext4 -b 1024 -I 256 -O sparse_super2,^has_journal "$IMG"

echo "features: $(dumpe2fs -h "$IMG" 2>/dev/null | sed -n 's/^Filesystem features: *//p')"
echo "raw layout (group, start block, magic at +56):"
python3 - "$IMG" <<'PY'
import struct, sys
b = open(sys.argv[1], 'rb').read()
sb = b[1024:2048]
le = lambda o: struct.unpack('<I', sb[o:o + 4])[0]
fdl, bpg, bc = le(20), le(32), le(4)
ng = (bc - fdl + bpg - 1) // bpg
print("  s_backup_bgs = %d, %d" % (le(0x24C), le(0x250)))
for g in range(ng):
    off = (fdl + g * bpg) * 1024
    magic = struct.unpack('<H', b[off + 56:off + 58])[0]
    print("  group %d start %d magic %s" % (g, fdl + g * bpg,
          "0xEF53 (a copy)" if magic == 0xEF53 else "0x%04X" % magic))
PY

e2fsck -fn "$IMG" >/dev/null 2>&1 && echo "e2fsck -fn: clean"
cp "$IMG" "$DIR/w.img"
echo "MPOS_EXT4_SP2_IMG=$DIR/w.img"
