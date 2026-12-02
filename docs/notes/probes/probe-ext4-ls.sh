#!/bin/sh
# Measure that `crates/ext4/examples/ls.rs` reads a real image's directories
# without mounting it (§3.117, item 445).
#
# Needs only mke2fs/e2fsck/debugfs: no root, no loop device, no mount. e2fsprogs
# is the referee: `debugfs -R "ls -l <dir>"` prints the same entries the example
# does, so a difference is the example reading the format wrongly.
#
# What it prints:
#   A. a small tree (`/` with a subdirectory, a file and a symlink) and both
#      listings side by side
#   B. a directory of 300 entries, then `e2fsck -fD` rebuilding it as a real
#      two-level htree (INDEX_FL set, index nodes in the data blocks) - the
#      example walks every data block and still enumerates the leaves, because
#      the index bytes hide in fake dirents `dir_walk` skips
#   C. `e2fsck -fn` calling both images clean
#
# Usage: probe-ext4-ls.sh [workdir]

set -eu
DIR=${1:-build/ls-probe}
mkdir -p "$DIR"
IMG=$DIR/i.img

truncate -s 16M "$IMG"
mke2fs -q -F -t ext4 -b 1024 -I 256 "$IMG"

printf 'hello world\n' > "$DIR/alpha.src"
printf 'second\n' > "$DIR/beta.src"
printf 'root file\n' > "$DIR/one.src"
debugfs -w -R "mkdir /d" "$IMG" >/dev/null 2>&1
debugfs -w -R "write $DIR/alpha.src /d/alpha.txt" "$IMG" >/dev/null 2>&1
debugfs -w -R "write $DIR/beta.src /d/beta.txt" "$IMG" >/dev/null 2>&1
debugfs -w -R "write $DIR/one.src /one.txt" "$IMG" >/dev/null 2>&1
debugfs -w -R "symlink /d/link alpha.txt" "$IMG" >/dev/null 2>&1

echo "== A. a small tree: e2fsprogs' listing vs the example's =="
echo "-- debugfs -R 'ls -l /'"
debugfs -R "ls -l /" "$IMG" 2>/dev/null | sed 's/^/    /'
echo "-- cargo run -p mpos-ext4 --example ls -- $IMG /"
cargo run -q -p mpos-ext4 --target x86_64-unknown-linux-gnu --example ls -- "$IMG" / | sed 's/^/    /'
echo "-- debugfs -R 'ls -l /d'"
debugfs -R "ls -l /d" "$IMG" 2>/dev/null | sed 's/^/    /'
echo "-- cargo run -p mpos-ext4 --example ls -- $IMG /d"
cargo run -q -p mpos-ext4 --target x86_64-unknown-linux-gnu --example ls -- "$IMG" /d | sed 's/^/    /'

echo
echo "== B. a real two-level htree, walked by the same example =="
debugfs -w -R "mkdir /big" "$IMG" >/dev/null 2>&1
mkdir -p "$DIR/src"
i=1
while [ "$i" -le 300 ]; do
    printf 'x' > "$DIR/src/f$i"
    debugfs -w -R "write $DIR/src/f$i /big/file_with_a_long_name_$i.txt" "$IMG" >/dev/null 2>&1
    i=$((i + 1))
done
DX=$DIR/dx.img
cp "$IMG" "$DX"
e2fsck -fD -y "$DX" >/dev/null 2>&1 || true
echo "-- the rebuilt directory's flags (INDEX_FL is 0x1000):"
debugfs -R "stat /big" "$DX" 2>/dev/null | grep -iE 'Flags|Size:' | sed 's/^/    /'
echo "-- debugfs entry count / example entry count (each 302 = 300 files + . + ..):"
printf '    debugfs: %s\n' "$(debugfs -R 'ls -l /big' "$DX" 2>/dev/null | wc -l)"
printf '    example: %s\n' "$(cargo run -q -p mpos-ext4 --target x86_64-unknown-linux-gnu --example ls -- "$DX" /big | wc -l)"

echo
echo "== C. both images are e2fsprogs-clean =="
e2fsck -fn "$IMG" 2>&1 | tail -2 | sed 's/^/    /' || true
e2fsck -fn "$DX" 2>&1 | tail -2 | sed 's/^/    /' || true
