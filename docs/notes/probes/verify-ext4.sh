#!/bin/bash
# Make real ext4 images with the host's own mke2fs and read them back through
# the kernel's ext2/ext4 driver in host tests. Three shapes now: the default
# feature set (a journal this driver does not yet maintain, so it must mount
# read-only), the same checksums without a journal (which the driver must
# mount read-write and keep checksum-perfect - e2fsck referees), and a volume
# with neither, the plain read-write case.
set -eu
cd /home/mp/mpos
export HOME=/home/mp
export RUSTUP_HOME=/home/mp/.rustup
export CARGO_HOME=/home/mp/.cargo
export PATH=/home/mp/.cargo/bin:$PATH

probe=build/probe
mkdir -p "$probe"
img="$probe/ext4-real.img"

make_image() {
    local extra="$1" img="$2"
    rm -f "$img"
    mke2fs -q -t ext4 -F -b 1024 -I 256 $extra "$img" 4M >/dev/null
    local dir="$probe/seed"
    mkdir -p "$dir/sub"
    printf 'hello from mke2fs\n' > "$dir/hello.txt"
    printf 'deep enough\n' > "$dir/sub/deep.txt"
    debugfs -w -R "write $dir/hello.txt /hello.txt" "$img" >/dev/null
    debugfs -w -R "mkdir /sub" "$img" >/dev/null
    debugfs -w -R "write $dir/sub/deep.txt /sub/deep.txt" "$img" >/dev/null
    dumpe2fs -h "$img" 2>/dev/null | grep -E 'Filesystem features|Inode size|Block size' | sed 's/^/  /'
}

echo "== default ext4 features (journal present: readable, not ours to write) =="
make_image "" "$img"
MPOS_EXT4_IMG="$img" cargo test --lib --target x86_64-unknown-linux-gnu \
    an_image_the_host_mke2fs_made_mounts_and_reads 2>&1 | tail -4

echo "== checksums without a journal (the driver must write and keep them true) =="
make_image "-O ^has_journal" "$img"
MPOS_EXT4_IMG="$img" cargo test --lib --target x86_64-unknown-linux-gnu \
    an_image_the_host_mke2fs_made_mounts_and_reads 2>&1 | tail -4
MPOS_EXT4_IMG="$img" cargo test --lib --target x86_64-unknown-linux-gnu \
    writes_to_a_real_image_read_back_in_the_driver 2>&1 | tail -4
e2fsck -fn "$img" >/dev/null
echo "  e2fsck -fn: clean after the driver's writes"
grown="$(debugfs -R 'cat /grown' "$img" 2>/dev/null | tr -d '\0')"
for l in 0 1 2 3 4 5; do
    run="$(printf '%s' "$grown" | dd bs=1024 skip=$l count=1 2>/dev/null | head -c 16)"
    [ "${run:0:1}" = "$(printf \\$(printf '%03o' $((97 + l))))" ] || {
        echo "block $l does not read back in debugfs: '$run'"; exit 1; }
    [ "$run" = "$(printf "%0.s$(printf \\$(printf '%03o' $((97 + l))))" $(seq 16))" ] || {
        echo "block $l is not uniform in debugfs: '$run'"; exit 1; }
done
echo "  /grown: six blocks, uniform, as the kernel wrote them"
hello="$(debugfs -R 'cat /hello.txt' "$img" 2>/dev/null)"
[ "$hello" = "CHANGED BY THE KERNEL" ] || { echo "  /hello.txt: '$hello'"; exit 1; }
echo "  /hello.txt: the overwrite is there"

echo "== without metadata_csum (the plain read-write volume) =="
make_image "-O ^has_journal,^metadata_csum" "$img"
MPOS_EXT4_IMG="$img" cargo test --lib --target x86_64-unknown-linux-gnu \
    an_image_the_host_mke2fs_made_mounts_and_reads 2>&1 | tail -4
MPOS_EXT4_IMG="$img" cargo test --lib --target x86_64-unknown-linux-gnu \
    writes_to_a_real_image_read_back_in_the_driver 2>&1 | tail -4
e2fsck -fn "$img" >/dev/null
echo "  e2fsck -fn: clean after the driver's writes"
