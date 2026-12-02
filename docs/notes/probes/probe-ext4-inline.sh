#!/bin/sh
# Measure ext4 `inline_data` as e2fsprogs stores it (§3.59, item 384).
#
# Needs only mke2fs/e2fsck/debugfs and python3: no root, no loop device, no
# mount. The driver that serves these bodies is `crates/ext4`'s `inline_*`
# helpers and the ext4 read paths; this script is the instrument behind the
# numbers those helpers are pinned on.
#
# What it prints:
#   A. a small regular file's bytes: the first 60 in `i_block`, the tail in a
#      `system.data` entry (sizes 3/30/70/100/120, then 150 which is not inline)
#   B. a small directory: a be32 parent inode number then its dirents, and no
#      `.`/`..` on disk
#   C. e2fsck -fn calling the image clean
#
# Usage: probe-ext4-inline.sh [workdir]
set -eu
DIR=${1:-build/inline-probe}
mkdir -p "$DIR"
IMG=$DIR/i.img

truncate -s 16M "$IMG"
mke2fs -q -F -t ext4 -b 1024 -I 256 \
    -O inline_data,^has_journal,^metadata_csum "$IMG"

echo "== image =="
dumpe2fs -h "$IMG" 2>/dev/null | grep -E "Filesystem features|Block size|Inode size"

python3 - "$DIR" <<'PY'
import os, sys
d = sys.argv[1]
for name, size, ch in (
    ("f", 1, b"inl"),
    ("v30", 30, b"B"),
    ("v70", 70, b"K"),
    ("v100", 100, b"C"),
    ("v120", 120, b"A"),
    ("v150", 150, b"Z"),
):
    open(os.path.join(d, name + ".bin"), "wb").write(ch * size)
PY

for n in f v30 v70 v100 v120 v150; do
    debugfs -w -R "write $DIR/$n.bin $n" "$IMG" >/dev/null 2>&1
done
debugfs -w -R "mkdir d" "$IMG" >/dev/null 2>&1
debugfs -w -R "write $DIR/v30.bin d/a" "$IMG" >/dev/null 2>&1
debugfs -w -R "write $DIR/f.bin d/b" "$IMG" >/dev/null 2>&1

# The inode number a name lives at (debugfs stat prints it in lower case).
ino() {
    debugfs -R "stat $1" "$IMG" 2>/dev/null |
        sed -n 's/^Inode: \([0-9][0-9]*\).*/\1/p' | head -1
}

# Decode one inode: size/flags/i_blocks, the 60-byte i_block body, and the
# inode's xattr entries (the `system.data` marker says where a tail lives).
decode() {
    python3 - "$IMG" "$2" "$3" <<'PY'
import struct, sys
img, ino, label = sys.argv[1], int(sys.argv[2]), sys.argv[3]
raw = open(img, "rb").read()
sb = raw[1024:2048]
bs = 1024 << struct.unpack_from("<I", sb, 24)[0]
isz = struct.unpack_from("<H", sb, 88)[0]
gd = raw[(struct.unpack_from("<I", sb, 20)[0] + 1) * bs:
         (struct.unpack_from("<I", sb, 20)[0] + 2) * bs]
it = struct.unpack_from("<I", gd, 8)[0]
rec = raw[it * bs + (ino - 1) * isz: it * bs + ino * isz]
size = struct.unpack_from("<I", rec, 4)[0] | (struct.unpack_from("<I", rec, 108)[0] << 32)
flags = struct.unpack_from("<I", rec, 32)[0]
blocks = struct.unpack_from("<I", rec, 28)[0]
print("-- %s: inode %d size %d flags %#x i_blocks %d"
      % (label, ino, size, flags, blocks))
print("   i_block as bytes: %r" % bytes(rec[40:100]))
extra = struct.unpack_from("<H", rec, 128)[0]
if extra and 128 + extra <= len(rec):
    ifirst = 128 + extra
    ebase = ifirst + 4  # IFIRST: the first entry, the value base (§3.52)
    at = ebase
    while at + 16 <= len(rec):
        nl = rec[at]
        if nl == 0:
            break
        ni = rec[at + 1]
        vo, vb = struct.unpack_from("<H", rec, at + 2)[0], struct.unpack_from("<I", rec, at + 4)[0]
        vs = struct.unpack_from("<I", rec, at + 8)[0]
        name = bytes(rec[at + 16:at + 16 + nl])
        print("   entry name_len %d name_index %d value_offs %#x inum %d size %d name %r"
              % (nl, ni, vo, vb, vs, name))
        if vb == 0 and vs:
            v = ebase + vo
            print("   tail %d bytes at IFIRST+%#x = %d..%d: %r"
                  % (vs, vo, v, v + vs, bytes(rec[v:v + vs])))
        at += 16 + ((nl + 3) & ~3)
    # A directory's body: the parent word then its dirents.
    if rec[40:100] and (struct.unpack_from("<H", rec, 0)[0] & 0o170000) == 0o040000:
        parent = struct.unpack_from("<I", rec, 40)[0]
        print("   directory parent inode %d, body from byte 44:" % parent)
        p = 44
        end = 40 + size
        while p + 8 <= end:
            eino, rec_len = struct.unpack_from("<I", rec, p)[0], struct.unpack_from("<H", rec, p + 4)[0]
            if rec_len < 8 or p + rec_len > end:
                break
            nl, ft = rec[p + 6], rec[p + 7]
            if eino:
                print("     ino %d rec_len %d ftype %d name %r"
                      % (eino, rec_len, ft, bytes(rec[p + 8:p + 8 + nl])))
            p += rec_len
PY
}

echo
echo "== A. regular files: i_block first, then the system.data tail =="
for n in f v30 v70 v100 v120 v150; do
    decode "$IMG" "$(ino "$n")" "$n"
done

echo
echo "== B. a small directory: a parent word, then dirents, no dot entries =="
debugfs -R "ls -l d" "$IMG" 2>/dev/null | sed 's/^/   /'
decode "$IMG" "$(ino d)" d

echo
echo "== C. the reference fsck sees the image as clean =="
e2fsck -fn "$IMG" >"$DIR/fsck.log" 2>&1
echo "   e2fsck -fn: $(grep -cE '清|error|错误' "$DIR/fsck.log" || true) complaint line(s)"
tail -2 "$DIR/fsck.log" | sed 's/^/   /'

echo
echo "== what the numbers mean =="
echo "   60 bytes of i_block hold the head of an inline file; a tail lives in"
echo "   the inode's own xattr area as the value of the 'system.data' entry."
echo "   150 bytes does not fit that room, so ext4 converts the inode to extents:"
echo "   flags 0x80000 instead of 0x10000000, and the bytes are in blocks."
echo "   A directory's body is a be32 parent inode then its dirents, inside the"
echo "   i_size that counts those 4 bytes - '.' and '..' are not stored."

echo
echo "== D. the writable copy item 442 writes through =="
# The driver's own pin (docs/notes/03-filesystem.md §3.114) needs a copy it may
# write: an inline file it can overwrite in place, one whose tail it grows into
# blocks, and the inline directory it converts on the first create. The source
# image is `^metadata_csum` so no checksum has to be restamped by hand.
RW=$DIR/rw.img
cp "$IMG" "$RW"
echo "   source image: $IMG"
echo "   writable copy: $RW"
echo "   MPOS_EXT4_INLINE_RW_IMG=$RW"
echo "   e2fsck -fn on the copy:"
e2fsck -fn "$RW" >"$DIR/rw-fsck.log" 2>&1
tail -1 "$DIR/rw-fsck.log" | sed 's/^/     /'

echo
echo "== E. a checksummed volume: the tail writer restamps the inode itself =="
# The writable copy above is `^metadata_csum`, because a tail laid by hand once
# needed a checksum written by hand too. The driver's writer recomputes the
# inode checksum over the whole record (`edit_inode_xattrs`), so the same 100
# byte body must stay inline on a `metadata_csum` volume and still leave e2fsck
# clean. This is item 442's remaining named gap, pinned by
# `an_inline_body_stays_inline_on_a_checksummed_volume`.
RWC=$DIR/rwc.img
truncate -s 16M "$RWC"
mke2fs -q -F -t ext4 -b 1024 -I 256 \
    -O inline_data,metadata_csum,^has_journal "$RWC"
for n in f v30 v70; do
    debugfs -w -R "write $DIR/$n.bin $n" "$RWC" >/dev/null 2>&1
done
debugfs -w -R "mkdir d" "$RWC" >/dev/null 2>&1
debugfs -w -R "write $DIR/v30.bin d/a" "$RWC" >/dev/null 2>&1
echo "   features: $(dumpe2fs -h "$RWC" 2>/dev/null | sed -n 's/^Filesystem features: *//p')"
echo "   writable checksummed copy: $RWC"
echo "   MPOS_EXT4_INLINE_CSUM_IMG=$RWC"
echo "   e2fsck -fn on the copy:"
e2fsck -fn "$RWC" >"$DIR/rwc-fsck.log" 2>&1
tail -1 "$DIR/rwc-fsck.log" | sed 's/^/     /'

echo
echo "== F. a writable copy holding an inline directory with slack =="
# The directory `d` above holds `a` and `b` inside its own 60-byte record
# (`Size 60`, `Blockcount 0`, flags 0x10000000): e2fsprogs keeps a small
# directory inline too. This copy is for `an_inline_directory_keeps_its_entries
# _in_place`, which adds a name into the slack and removes one, both of which
# must leave `d` inline - item 447's claim.
RD=$DIR/rd.img
cp "$IMG" "$RD"
echo "   writable copy: $RD"
echo "   MPOS_EXT4_INLINE_DIR_IMG=$RD"
