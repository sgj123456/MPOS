#!/bin/sh
# probe-ext4-journal.sh - the jbd2 journal's on-disk start, measured.
#
# Run from the repository root:  sh docs/notes/probes/probe-ext4-journal.sh [DIR]
#
# Needs only e2fsprogs (mke2fs, dumpe2fs, debugfs, e2fsck) and python3: no
# root, no loop device, no mount. The instrument is e2fsprogs' own writer plus
# a read-only byte decode; anything that needs a *transaction* needs a mounted
# Linux, which this sandbox has no way to produce (§3.56).
set -eu
DIR=${1:-build/journal-probe}
mkdir -p "$DIR"
J="$DIR/j.img"
J2="$DIR/j2.img"

mkimg() {
    img=$1
    shift
    rm -f "$img"
    truncate -s 64M "$img"
    mke2fs -q -F -t ext4 -b 1024 -I 256 "$@" "$img"
}

mkimg "$J" -O has_journal,^metadata_csum
mkimg "$J2" -O has_journal

echo "== superblock fields e2fsprogs itself prints =="
dumpe2fs -h "$J" 2>/dev/null | grep -Ei 'Journal inode|Journal backup|Total journal size|Total journal blocks|Journal sequence|Journal start|Filesystem features'
dumpe2fs "$J" 2>/dev/null | grep -i 'orphan file inode'

echo
echo "== the journal is an ordinary file, inode 8 =="
debugfs -R "stat <8>" "$J" 2>/dev/null |
    grep -E 'Inode:|Mode:|Flags:|Size:|Links:|Blockcount:|EXTENTS|\(0-'

echo
echo "== block 0 of that file is the jbd2 superblock (big-endian fields) =="
debugfs -R "dump <8> $DIR/j.bin" "$J" 2>/dev/null
python3 - "$DIR/j.bin" <<'PY'
import struct
d = open(__import__('sys').argv[1], 'rb').read()
be = lambda o: struct.unpack_from('>I', d, o)[0]
assert be(0) == 0xC03B3998, "jbd2 magic"
print("magic %#010x" % be(0))
print("blocktype %d (4 = superblock v2)" % be(4))
print("sequence0 %d" % be(8))
print("blocksize %d" % be(12))
print("maxlen %d" % be(16))
print("first %d (block 0 holds this superblock; logging starts at block 1)" % be(20))
print("sequence %d" % be(24))
print("start %d (0 = nothing to replay)" % be(28))
print("errno %d" % be(32))
print("feature_compat %#x incompat %#x ro_compat %#x" % (be(36), be(40), be(44)))
print("uuid %s (the filesystem's uuid)" % d[48:64].hex())
print("nr_users %d dynsuper %d" % (be(64), be(68)))
print("checksum_type %d checksum %#x" % (d[72], be(76)))
PY

echo
echo "== the same journal when the fs carries metadata_csum =="
debugfs -R "dump <8> $DIR/j2.bin" "$J2" 2>/dev/null
python3 - "$DIR/j2.bin" <<'PY'
import struct
d = open(__import__('sys').argv[1], 'rb').read()
be = lambda o: struct.unpack_from('>I', d, o)[0]
print("feature_compat %#x incompat %#x ro_compat %#x" % (be(36), be(40), be(44)))
print("checksum_type %d checksum %#x (mke2fs leaves both 0: journal_checksum is off)" % (d[72], be(76)))
PY

echo
echo "== what RECOVER promises: e2fsck -n skips the replay, e2fsck -fy replays =="
cp "$J" "$DIR/rec.img"
python3 - "$DIR/rec.img" <<'PY'
import struct, sys
p = sys.argv[1]
d = bytearray(open(p, 'rb').read())
incompat = struct.unpack_from('<I', d, 1024 + 96)[0]
struct.pack_into('<I', d, 1024 + 96, incompat | (1 << 2))   # INCOMPAT_RECOVER
open(p, 'wb').write(d)
print("a copy with INCOMPAT_RECOVER (1<<2) set: incompat was %#x, now %#x" % (incompat, incompat | 4))
PY
echo "-- read-only check:"
e2fsck -fn "$DIR/rec.img" 2>&1 | grep -iE '日志|journal' || true
echo "-- read-write check:"
e2fsck -fy "$DIR/rec.img" 2>&1 | grep -iE '日志|journal|恢复' || true
python3 - "$DIR/rec.img" "$DIR/j.img" <<'PY'
import struct, sys, subprocess, tempfile, os
rec, orig = sys.argv[1], sys.argv[2]
d = open(rec, 'rb').read()
print("incompat after the replay: %#x (RECOVER set? %s)" % (
    struct.unpack_from('<I', d, 1024 + 96)[0],
    bool(struct.unpack_from('<I', d, 1024 + 96)[0] & 4)))
print("s_orphan_file_inum at sb+640: %d (dumpe2fs prints the same number)"
      % struct.unpack_from('<I', d, 1024 + 640)[0])
# Journal sequence is bumped by the replay; dump block 0 again through debugfs.
out = tempfile.mktemp()
subprocess.run(['debugfs', '-R', 'dump <8> %s' % out, rec], capture_output=True)
if os.path.exists(out):
    jb = open(out, 'rb').read()
    be = lambda o: struct.unpack_from('>I', jb, o)[0]
    print("journal superblock after replay: sequence %d start %d" % (be(24), be(28)))
    os.unlink(out)
PY

echo
echo "== the filesystem e2fsck now calls clean =="
e2fsck -fn "$DIR/rec.img" 2>&1 | tail -2
