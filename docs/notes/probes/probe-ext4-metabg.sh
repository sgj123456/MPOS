#!/bin/sh
# Measure that a `meta_bg` volume's group descriptor table is read through its
# meta block groups, not as one run after the superblock (§3.118, item 446).
#
# Needs only mke2fs/e2fsck/debugfs: no root, no loop device, no mount. e2fsprogs
# is the referee: `dumpe2fs` prints where each group's descriptor actually sits,
# and `debugfs -R "ls"` reads the tree the driver must find through those
# scattered descriptors.
#
# Why the image is shaped this way: with 1 KiB blocks and 64-byte descriptors
# there are 16 descriptors per block, so a meta group is 16 groups. A volume
# with 37 groups therefore has its table in three places - block 2 (groups
# 0..15), block 131073 (groups 16..31) and block 262145 (groups 32..36) - and a
# contiguous table would put group 27's descriptor in block 3, a bitmap.
# `-N 6000` keeps the inode table small (160 inodes/group) so a few thousand
# files push a file's inode past group 16, into the second meta group.
#
# What it prints:
#   A. the feature list and where dumpe2fs says groups 0/16/27/32's descriptors
#      are (the scatter)
#   B. that `f04399`'s inode is past the first meta group
#   C. that `e2fsck -fn` calls the image clean, and the example lists `/`
#   D. `MPOS_EXT4_METABG_IMG=<image>` for the driver's host test
#
# Usage: probe-ext4-metabg.sh [workdir]

set -eu
DIR=${1:-build/metabg-probe}
SRC=$DIR/src
mkdir -p "$SRC"
IMG=$DIR/meta.img

i=0
while [ "$i" -lt 4400 ]; do
    printf 'f%05d\n' "$i" > "$SRC/f$(printf %05d "$i")"
    i=$((i + 1))
done

mke2fs -q -F -t ext4 -b 1024 -I 256 -N 6000 \
    -O ^resize_inode,meta_bg,^has_journal,^metadata_csum \
    -d "$SRC" "$IMG" 300000

echo "== A. features and where each group's governing descriptor sits =="
LC_ALL=C dumpe2fs -h "$IMG" 2>/dev/null | grep -E "Filesystem features|Block size|Blocks per group|Inodes per group|Group descriptor size" | sed 's/^/    /'
for g in 0 16 32; do
    where=$(LC_ALL=C dumpe2fs "$IMG" 2>/dev/null |
        awk -v g="Group $g:" '$0 ~ "^" g " " {p=1} p && /descriptor/ {print; exit}')
    echo "    $g -> $where"
done

echo "== B. a file whose inode lives in the second meta group =="
LC_ALL=C debugfs -R "stat f04399" "$IMG" 2>/dev/null |
    grep -E "Inode:|Size:" | sed 's/^/    /'

echo "== C. e2fsck and the example's own listing =="
e2fsck -fn "$IMG" >/dev/null 2>&1 && echo "    e2fsck -fn: clean"
echo "    debugfs -R 'ls -l /' lines: $(LC_ALL=C debugfs -R 'ls -l /' "$IMG" 2>/dev/null | grep -c '^')"
echo "    example ls / lines:        $(cargo run -q -p mpos-ext4 --example ls --target x86_64-unknown-linux-gnu -- "$IMG" / 2>/dev/null | grep -c '^')"

echo "== D. for the driver host test =="
echo "    MPOS_EXT4_METABG_IMG=$(cd "$(dirname "$IMG")" && pwd)/$(basename "$IMG")"
