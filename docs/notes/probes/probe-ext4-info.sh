#!/bin/sh
# The `info` example is the crate's "inspect an image without mounting it"
# summary: superblock words, decoded features, and a per-group table. This
# probe builds three images whose layouts differ on purpose and checks the
# example against e2fsprogs:
#
#   * plain      - no sparse bit, so every group carries a copy;
#   * sparse2    - `sparse_super2` (with `sparse_super` beside it): copies only
#                  at group 0 and the two the superblock names;
#   * metabg     - `meta_bg` with 37 groups: the descriptor table is scattered.
#
# For each it compares (a) the group count, (b) the total free blocks against
# `dumpe2fs -h`, and (c) the `Backup groups:` list against a raw magic scan of
# the image (a superblock copy carries 0xEF53 at its group's start +56).
set -eu
DIR=${1:-build/info-probe}
mkdir -p "$DIR"
BIN=${INFO_BIN:-$PWD/target/x86_64-unknown-linux-gnu/debug/examples/info}

build() { # name size mke2fs-args...
    name=$1
    size=$2
    shift 2
    img=$DIR/$name.img
    rm -f "$img"
    truncate -s "$size" "$img"
    mke2fs -q -F -t ext4 "$@" "$img"
    echo "$img"
}

PLAIN=$(build plain 32M -b 1024 -I 256 -O ^has_journal,^sparse_super,^resize_inode)
SPARSE2=$(build sparse2 64M -b 1024 -I 256 -O sparse_super2,^has_journal)
METABG=$(build metabg 300000K -b 1024 -I 256 -O ^resize_inode,meta_bg,^has_journal,^metadata_csum -N 6000)

for img in "$PLAIN" "$SPARSE2" "$METABG"; do
    "$BIN" "$img" > "$img.info"
    python3 - "$img" "$img.info" <<'PY'
import struct, subprocess, sys
img, infofile = sys.argv[1], sys.argv[2]
lines = open(infofile).read().splitlines()
num = lambda key: next(int(l.split(':', 1)[1]) for l in lines if l.startswith(key + ':'))
groups_hdr = num('Group count')
backup = []
for l in lines:
    if l.startswith('Backup groups:'):
        txt = l.split(':', 1)[1].strip()
        backup = [int(x) for x in txt.split(',')] if txt else []
rows = [l.split() for l in lines if l[:1] == ' ' and l.strip() and l.split()[0].isdigit() and len(l.split()) >= 7]
info_free = sum(int(r[3]) for r in rows)

b = open(img, 'rb').read()
sb = b[1024:2048]
le = lambda o: struct.unpack('<I', sb[o:o + 4])[0]
fdl, bpg, bc = le(20), le(32), le(4)
ng = (bc - fdl + bpg - 1) // bpg
magic = [g for g in range(ng)
         if struct.unpack('<H', b[(fdl + g * bpg) * 1024 + 56:(fdl + g * bpg) * 1024 + 58])[0] == 0xEF53]
dumpe = subprocess.run(['dumpe2fs', '-h', img], capture_output=True, text=True).stdout
fs_free = None
for l in dumpe.splitlines():
    if 'Free blocks' in l:
        fs_free = int(l.split(':')[1].strip())

ok = True
if len(rows) != ng:
    print(f"  FAIL: {len(rows)} group rows, expected {ng}"); ok = False
if groups_hdr != ng:
    print(f"  FAIL: header group count {groups_hdr}, expected {ng}"); ok = False
if fs_free is not None and info_free != fs_free:
    print(f"  FAIL: free blocks {info_free}, dumpe2fs says {fs_free}"); ok = False
if backup != magic:
    print(f"  FAIL: backup groups {backup}, magic scan {magic}"); ok = False
print(f"  groups={ng} free_blocks={info_free} backup={backup} -> {'ok' if ok else 'FAIL'}")
sys.exit(0 if ok else 1)
PY
    echo "  ($img)"
done
echo "info: all three images agree with e2fsprogs"
