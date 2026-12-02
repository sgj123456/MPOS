#!/bin/sh
# probe-ext4-journal.sh - the jbd2 journal's on-disk start, measured.
#
# Run from the repository root:  sh docs/notes/probes/probe-ext4-journal.sh [DIR]
#
# Needs only e2fsprogs (mke2fs, dumpe2fs, debugfs, e2fsck) and python3: no
# root, no loop device, no mount. The instrument is e2fsprogs' own writer plus
# a read-only byte decode, plus transactions this probe *manufactures* itself and
# lets e2fsck replay (the referee): a mounted Linux would be the only other way to
# get a real transaction, and this sandbox has none (§3.56, §3.58).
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
print("max_transaction %d max_trans_data %d" % (be(72), be(76)))
print("checksum_type %d checksum %#x" % (d[80], be(84)))
PY

echo
echo "== the same journal when the fs carries metadata_csum =="
debugfs -R "dump <8> $DIR/j2.bin" "$J2" 2>/dev/null
python3 - "$DIR/j2.bin" <<'PY'
import struct
d = open(__import__('sys').argv[1], 'rb').read()
be = lambda o: struct.unpack_from('>I', d, o)[0]
print("feature_compat %#x incompat %#x ro_compat %#x" % (be(36), be(40), be(44)))
print("checksum_type %d checksum %#x (mke2fs leaves both 0: journal_checksum is off)" % (d[80], be(84)))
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
echo
echo "== a transaction this probe manufactures, and the replay that consumes it =="
echo "   (e2fsprogs' own writer does not make one: journal_write only ever writes a"
echo "    commit block, so the descriptor/data/escape bodies below are ours - and"
echo "    e2fsck -fy is the referee that accepts or rejects them)"
T="$DIR/trans.img"
mkimg "$T" -O ^metadata_csum
echo "old-content" > "$DIR/old.txt"
echo "new-content-here" > "$DIR/new.txt"
debugfs -w -R "write $DIR/old.txt g" "$T" >/dev/null 2>&1
# `blocks <8>` prints every journal block when the file is contiguous, so take
# only the first word: the earlier `sed s/-.*//` left "1638516386..." behind.
JSTART=$(debugfs -R "blocks <8>" "$T" 2>/dev/null | awk '{print $1}' | tr -d ' ')
GBLOCK=$(debugfs -R "blocks g" "$T" 2>/dev/null | sed 's/ .*//' | head -1)
echo "journal starts at physical block $JSTART; the file's data block is $GBLOCK"
python3 - "$T" "$DIR" "$JSTART" "$GBLOCK" <<'PYJ'
import struct, sys
img, d, jstart, gblock = sys.argv[1], sys.argv[2], int(sys.argv[3]), int(sys.argv[4])
MAGIC = 0xC03B3998
be32 = lambda x: struct.pack('>I', x)
hdr = lambda typ, seq: be32(MAGIC) + be32(typ) + be32(seq)
raw = bytearray(open(img, 'rb').read())
uuid = bytes(raw[1024 + 104:1024 + 120])
new = open(d + '/new.txt', 'rb').read()

def put(blk, logical, body):
    off = (jstart + logical) * 1024
    blk[off:off + 1024] = body[:1024]

def jsb(blk, start, seq, incompat):
    off = jstart * 1024
    struct.pack_into('>I', blk, off + 24, seq)       # s_sequence
    struct.pack_into('>I', blk, off + 28, start)     # s_start
    struct.pack_into('>I', blk, off + 40, incompat)  # s_feature_incompat
    inc = struct.unpack_from('<I', blk, 1024 + 96)[0]
    struct.pack_into('<I', blk, 1024 + 96, inc | 4)  # INCOMPAT_RECOVER

def tag(blocknr, flags):
    # journal_block_tag_t: t_blocknr, t_checksum, t_flags, 8 bytes big-endian.
    # The checksum word sits *before* the flags word: the first probe of this
    # section put flags second and logdump read every later tag as garbage.
    return be32(blocknr) + struct.pack('>HH', 0, flags)

def desc(seq, entries):
    body = bytearray(1024)
    body[0:12] = hdr(1, seq)
    p = 12
    for (blocknr, flags, with_uuid) in entries:
        body[p:p + 8] = tag(blocknr, flags)
        p += 8
        if with_uuid:
            body[p:p + 16] = uuid
            p += 16
    return body

def datum(payload):
    body = bytearray(1024)
    body[0:len(payload)] = payload
    return body

def commit(seq):
    body = bytearray(1024)
    body[0:12] = hdr(2, seq)
    return body

# 1. one block, one descriptor: LAST_TAG 0x8, then the filesystem's uuid word.
b = bytearray(raw); jsb(b, 1, 1, 0)
put(b, 1, desc(1, [(gblock, 0x8, True)])); put(b, 2, datum(new)); put(b, 3, commit(1))
open(d + '/t1.img', 'wb').write(b)

# 2. two blocks in one descriptor: the second tag carries SAME_UUID 0x2, no uuid.
b = bytearray(raw); jsb(b, 1, 1, 0)
put(b, 1, desc(1, [(gblock, 0x0, True), (gblock + 1, 0x2 | 0x8, False)]))
put(b, 2, datum(new)); put(b, 3, datum(b'second-block\n')); put(b, 4, commit(1))
open(d + '/t2.img', 'wb').write(b)

# 3. a block whose first word must be the jbd2 magic: ESCAPE 0x1 restores it on replay.
b = bytearray(raw); jsb(b, 1, 1, 0)
payload = be32(0) + b'escaped-block'  # at rest an escaped block's first word is 0
put(b, 1, desc(1, [(gblock, 0x1 | 0x8, True)])); put(b, 2, datum(payload)); put(b, 3, commit(1))
open(d + '/t3.img', 'wb').write(b)

# 4. a superblock claiming incompat 0x8, which dumpe2fs names journal_checksum_v2
#    (see §V): offered with no real checksums it is corrupt, which is why the
#    crate refuses every checksum feature rather than replaying them blind.
b = bytearray(raw); jsb(b, 1, 1, 0x8)
put(b, 1, desc(1, [(gblock, 0x8, True)])); put(b, 2, datum(new)); put(b, 3, commit(1))
open(d + '/t4.img', 'wb').write(b)
print("wrote t1 (one block), t2 (two blocks, SAME_UUID), t3 (ESCAPE), t4 (0x8 = checksum_v2, no checksums)")
PYJ
for t in t1 t2 t3; do
    echo "-- $t, read by e2fsprogs' own journal walker:"
    debugfs -R "logdump -a" "$DIR/$t.img" 2>/dev/null |
        grep -E 'descriptor|logged at|commit block|transaction'
    cp "$DIR/$t.img" "$DIR/$t.try"
    echo "-- $t, replayed by e2fsck -fy:"
    e2fsck -fy "$DIR/$t.try" 2>&1 | grep -E '恢复日志|日志超级块|错误|警告' || true
    python3 - "$DIR/$t.try" "$JSTART" "$GBLOCK" <<'PYJ'
import struct, sys
img, jstart, gblock = sys.argv[1], int(sys.argv[2]), int(sys.argv[3])
d = open(img, 'rb').read()
print("   fs incompat %#x (RECOVER cleared?)" % struct.unpack_from('<I', d, 1024 + 96)[0])
print("   file block %d now: %r" % (gblock, d[gblock * 1024:gblock * 1024 + 20]))
print("   journal superblock: sequence %d start %d"
      % (struct.unpack_from('>I', d, jstart * 1024 + 24)[0],
         struct.unpack_from('>I', d, jstart * 1024 + 28)[0]))
PYJ
done
echo "-- t4 (incompat 0x8 = journal_checksum_v2, no checksums), offered to e2fsck: corrupt:"
e2fsck -fn "$DIR/t4.img" 2>&1 | grep -E '日志超级块' || true

echo
echo "== what a replay is made of =="
echo "   one descriptor -> its data blocks -> (optional revoke table) -> one"
echo "   commit; the descriptor's tags are 8 bytes for the journals mke2fs makes"
echo "   (t_blocknr, t_checksum, t_flags, the uuid after a tag unless SAME_UUID),"
echo "   and the journal superblock's s_start names the first block to replay."

# == §U a wrapped transaction on a bigalloc volume (item 441) =============
# The journal is a per-*block* ring even when the filesystem allocates in
# clusters: the log blocks are ordinary blocks of inode 8, the home blocks a
# transaction writes are whole clusters. This crafts the same wrap §O did on a
# 1 KiB/16 KiB-cluster volume and lets e2fsck replay it.
BA=$DIR/ba-wrap
rm -rf "$BA" && mkdir -p "$BA"
truncate -s 32M "$BA/w.img"
mke2fs -q -F -t ext4 -b 1024 -C 16384 -I 256 -O bigalloc,^metadata_csum "$BA/w.img"
printf 'OLD-CONTENT-WRAP\n' > "$BA/f.txt"
debugfs -w -R "write $BA/f.txt f" "$BA/w.img" >/dev/null 2>&1
JS=$(debugfs -R "stat <8>" "$BA/w.img" 2>/dev/null | sed -n 's/.*(0-4095):\([0-9]*\)-.*/\1/p')
FB=$(debugfs -R "stat f" "$BA/w.img" 2>/dev/null | sed -n 's/.*(0):\([0-9]*\).*/\1/p')
MAXLEN=$(dumpe2fs -h "$BA/w.img" 2>/dev/null | sed -n 's/^Total journal blocks: *\([0-9]*\)/\1/p')
echo "  journal at fs block $JS, ${MAXLEN} log blocks, f at fs block $FB"
python3 - "$BA" "$JS" "$MAXLEN" "$FB" <<'PY'
import struct, sys
d, js, maxlen, fb = sys.argv[1], int(sys.argv[2]), int(sys.argv[3]), int(sys.argv[4])
img = bytearray(open(d + "/w.img", "rb").read())
JSB = js * 1024
uuid = bytes(img[1024 + 104:1024 + 120])
def page(kind, seq):
    b = bytearray(1024)
    b[0:12] = struct.pack(">III", 0xC03B3998, kind, seq)
    return b
sb = page(4, 0)
sb[12:16] = struct.pack(">I", 1024)
sb[16:20] = struct.pack(">I", maxlen)
sb[20:24] = struct.pack(">I", 1)
sb[24:28] = struct.pack(">I", 3)
sb[28:32] = struct.pack(">I", maxlen - 1)   # start = last log block
sb[48:64] = uuid
img[JSB:JSB + 1024] = sb
desc = page(1, 3)
desc[12:20] = struct.pack(">IHH", fb, 0, 0x8)
desc[20:36] = uuid
img[JSB + (maxlen - 1) * 1024:JSB + maxlen * 1024] = desc
payload = b"NEW-WRAP-CONTENT\n"
img[JSB + 1024:JSB + 1024 + len(payload)] = payload
img[JSB + 2 * 1024:JSB + 3 * 1024] = page(2, 3)
img[1024 + 96] |= 0x04
open(d + "/wrap.img", "wb").write(img)
print("  crafted: start %d, descriptor@log %d, data@log 1, commit@log 2, target fs block %d"
      % (maxlen - 1, maxlen - 1, fb))
PY
cp "$BA/wrap.img" "$BA/wrap-fy.img"
e2fsck -fy "$BA/wrap-fy.img" > "$BA/fy.log" 2>&1 || true
grep -E '恢复日志' "$BA/fy.log" | sed 's/^/  /' || true
debugfs -R "cat f" "$BA/wrap-fy.img" 2>/dev/null | head -1 | sed 's/^/  replayed: /'
echo "MPOS_EXT4_WRAP_BA_IMG=$BA/wrap.img"

# == §V the journal's feature bits and 64-bit tags, measured (item 444) ======
# e2fsprogs' own reader names each `s_feature_incompat` bit; that is the
# measurement behind the crate's constants (§3.116). bit 3 is CSumV2, NOT 64BIT
# (the earlier reading was two bits off), and a `64BIT` journal widens each tag
# from 8 to 12 bytes - `e2fsck -fy` replays one this probe builds.
echo
echo "== §V the journal's incompat bits, named by dumpe2fs =="
FEAT="$DIR/feat"
rm -rf "$FEAT" && mkdir -p "$FEAT"
truncate -s 16M "$FEAT/f.img"
mke2fs -q -F -t ext4 -b 1024 -I 256 "$FEAT/f.img"
FJS=$(debugfs -R "blocks <8>" "$FEAT/f.img" 2>/dev/null | awk '{print $1}' | tr -d ' ')
for bit in 1 2 4 8 16 32; do
    python3 - "$FEAT/f.img" "$FJS" "$bit" "$FEAT/b.img" <<'PY'
import struct, sys
src, js, bit, dst = sys.argv[1], int(sys.argv[2]), int(sys.argv[3]), sys.argv[4]
d = bytearray(open(src, 'rb').read())
struct.pack_into('>I', d, js * 1024 + 40, bit)
open(dst, 'wb').write(d)
PY
    name=$(dumpe2fs -h "$FEAT/b.img" 2>/dev/null | sed -n 's/^Journal features: *//p')
    printf '  bit %#04x -> %s\n' "$bit" "$name"
done

echo
echo "== §V a 64-bit-tag journal, replayed by e2fsck -fy =="
J64="$DIR/j64"
rm -rf "$J64" && mkdir -p "$J64"
truncate -s 16M "$J64/w.img"
mke2fs -q -F -t ext4 -b 1024 -I 256 -O has_journal "$J64/w.img"
printf 'OLD-CONTENT-64\n' > "$J64/old.txt"
printf 'NEW64-CONTENT-OK\n' > "$J64/new.txt"
debugfs -w -R "write $J64/old.txt g" "$J64/w.img" >/dev/null 2>&1
JS6=$(debugfs -R "blocks <8>" "$J64/w.img" 2>/dev/null | awk '{print $1}' | tr -d ' ')
GB6=$(debugfs -R "blocks g" "$J64/w.img" 2>/dev/null | sed 's/ .*//' | head -1)
python3 - "$J64/w.img" "$JS6" "$GB6" <<'PY'
import struct, sys
img, jstart, gblock = sys.argv[1], int(sys.argv[2]), int(sys.argv[3])
MAGIC = 0xC03B3998
be32 = lambda x: struct.pack('>I', x)
raw = bytearray(open(img, 'rb').read())
uuid = bytes(raw[1024 + 104:1024 + 120])
new = open(img.rsplit('/', 1)[0] + '/new.txt', 'rb').read()
hdr = lambda typ, seq: be32(MAGIC) + be32(typ) + be32(seq)
def put(b, logical, body):
    off = (jstart + logical) * 1024
    block = body[:1024] + bytes(1024 - len(body[:1024]))  # pad, never resize
    b[off:off + 1024] = block
def jsb(b, start, seq, incompat):
    off = jstart * 1024
    struct.pack_into('>I', b, off + 24, seq)
    struct.pack_into('>I', b, off + 28, start)
    struct.pack_into('>I', b, off + 40, incompat)
    inc = struct.unpack_from('<I', b, 1024 + 96)[0]
    struct.pack_into('<I', b, 1024 + 96, inc | 4)   # INCOMPAT_RECOVER
def tag64(blocknr, flags, high=0):
    # 12 bytes: t_blocknr, t_checksum, t_flags, t_blocknr_high (all big-endian).
    return be32(blocknr) + struct.pack('>HH', 0, flags) + be32(high)
def desc64(seq, entries):
    body = bytearray(1024); body[0:12] = hdr(1, seq); p = 12
    for (bn, fl, u) in entries:
        body[p:p + 12] = tag64(bn, fl); p += 12
        if u:
            body[p:p + 16] = uuid; p += 16
    return body
b = bytearray(raw); jsb(b, 1, 1, 0x2)        # 0x2 = journal_64bit
put(b, 1, desc64(1, [(gblock, 0x8, True)]))  # LAST tag, then the uuid
put(b, 2, new); put(b, 3, hdr(2, 1))         # data, then commit
open(img, 'wb').write(b)
print("  crafted: incompat 0x2, 12-byte tags, log %d, target fs block %d" % (jstart, gblock))
PY
echo "  -- dumpe2fs names the feature:"
dumpe2fs -h "$J64/w.img" 2>/dev/null | sed -n 's/^Journal features: */    @ /p'
echo "  -- e2fsprogs logdump walks the wide tags:"
debugfs -R "logdump -a" "$J64/w.img" 2>/dev/null | grep -E 'FS block .* logged|Found expected sequence 1, type 2' | sed 's/^/    /' || true
cp "$J64/w.img" "$J64/fy.img"
# e2fsck exits 1 when it repairs the block count our crafted write disturbs;
# the replay itself is what the check reads, so a nonzero code is not a failure.
e2fsck -fy "$J64/fy.img" > "$J64/fy.log" 2>&1 || true
grep -E '恢复日志' "$J64/fy.log" | sed 's/^/    /' || true
debugfs -R "cat g" "$J64/fy.img" 2>/dev/null | head -1 | sed 's/^/    replayed content: /' || true
echo "MPOS_EXT4_J64_IMG=$J64/w.img"
