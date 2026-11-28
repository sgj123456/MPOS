#!/bin/sh
# probe-ext4-xattr.sh - the on-disk layout ext4 gives one in-inode xattr.
#
# Build a small ext4 with a 256-byte inode and one `user.test=hello`, then
# print the inode's extra area and decode the first entry.  Every number in
# docs/notes/03-filesystem.md §3.52 comes from this script's output.
set -eu
DIR=${1:-build/xattr-probe}
IMG="$DIR/x.img"
mkdir -p "$DIR/mnt"
truncate -s 8M "$IMG"
mke2fs -q -t ext4 -b 1024 -I 256 -O ^has_journal,^metadata_csum "$IMG"
sudo mount -o loop "$IMG" "$DIR/mnt"
sudo touch "$DIR/mnt/f"
sudo setfattr -n user.test -v hello "$DIR/mnt/f"
sudo umount "$DIR/mnt"
python3 - "$IMG" <<'PY'
import struct, sys
img = open(sys.argv[1], 'rb').read()
sb = img[1024:2048]
u16 = lambda b, o: struct.unpack_from('<H', b, o)[0]
u32 = lambda b, o: struct.unpack_from('<I', b, o)[0]
bs = 1024 << u32(sb, 24)
gd = img[(u32(sb, 20) + 1) * bs:(u32(sb, 20) + 1) * bs + u16(sb, 254)]
it = u32(gd, 8)                      # group 0's inode table
isz = u16(sb, 88)
rec = img[it * bs + 11 * isz:it * bs + 12 * isz]  # inode 12 = /f
assert u16(rec, 0) == 0x81a4
extra = u16(rec, 128)
e = 128 + extra + 4                  # past h_magic
nl, ni = rec[e], rec[e + 1]
vo = u16(rec, e + 2)
vs = u32(rec, e + 8)
print(f'i_extra_isize={extra} h_magic=0x{u32(rec, 128 + extra):08x}')
print(f'entry: name_len={nl} name_index={ni} value_offs={vo:#x} value_size={vs}')
print(f'name={rec[e+16:e+16+nl]!r} value={rec[e+vo:e+vo+vs]!r}')
PY
