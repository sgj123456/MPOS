#!/bin/bash
# Probe for §3.92 (item 417): the directory index (htree) entry limit and a
# name inserted into a real indexed directory.
#
# What is measured, all with e2fsprogs and no root/loop device:
#   * a 1 KiB-block volume's htree root records limit 124 and an intermediate
#     index block records limit 127 (`debugfs htree_dump` prints both - the
#     numbers the driver's `dx_root_limit`/`dx_node_limit` must compare
#     against; being one low refused every real index and made every insert
#     fall back to the linear walk),
#   * `e2fsck -fyD` builds the index: a few thousand names leave
#     `Indirect levels: 0` (root -> leaves); nine thousand give
#     `Indirect levels: 1` (root -> two nodes -> leaves),
#   * the driver's insert into that tree leaves an image `e2fsck -fn` calls
#     clean and `htree_dump` still describes the same two-node root.
#
# The driver tests that read these images are
#   MPOS_EXT4_HTREE_IMG     -> an_indexed_directory_is_probed_against_the_limit_the_format_records
#   MPOS_EXT4_HTREE_RW_IMG  -> a_name_added_to_an_indexed_directory_is_written_into_the_leaf_the_index_names
set -u
DIR=${1:-build/xprobe-htree}
mkdir -p "$DIR"
IMG="$DIR/htree.img"
RW="$DIR/htree-rw.img"

if [ ! -f "$IMG" ]; then
    truncate -s 134217728 "$IMG"
    mke2fs -q -F -t ext4 -b 1024 -I 256 \
        -O dir_index,^has_journal,^metadata_csum,^orphan_file,^ea_inode "$IMG"
    debugfs -w -R "mkdir d" "$IMG" >/dev/null 2>&1
    CMDS="$DIR/writes.cmds"
    : > "$CMDS"
    echo "cd /d" >> "$CMDS"
    for i in $(seq 0 8999); do
        printf 'x' > "$DIR/f$i"
        printf 'write %s f%05d\n' "$DIR/f$i" "$i" >> "$CMDS"
    done
    debugfs -w -f "$CMDS" "$IMG" >/dev/null 2>&1
    rm -f "$DIR"/f[0-9]*
    # debugfs writes do not build an index; e2fsck's -D does the job Linux's
    # own directory optimizer does.
    e2fsck -fyD "$IMG" > "$DIR/mk.log" 2>&1
    echo "  built: $(e2fsck -fn "$IMG" >/dev/null 2>&1; echo rc=$?)"
fi

echo "== §R the directory index: its entry limit, and an insert into a real tree =="
BLOCK=$(dumpe2fs -h "$IMG" 2>/dev/null | awk -F: '/Block size/{gsub(/ /,"",$2);print $2}')
echo "  block size $BLOCK, inode size $(dumpe2fs -h "$IMG" 2>/dev/null | awk -F: '/Inode size/{gsub(/ /,"",$2);print $2}')"
echo "  names: $(debugfs -R 'ls -l /d' "$IMG" 2>/dev/null | grep -c '^-')"
debugfs -R "htree_dump d" "$IMG" 2>/dev/null | grep -E "Indirect levels|Number of entries \(limit\)|Entry #" | head -8 | sed 's/^/  /'
if e2fsck -fn "$IMG" > "$DIR/htree-fn.log" 2>&1; then rc=0; else rc=$?; fi
echo "  e2fsck -fn: rc=$rc"
cp "$IMG" "$RW"
echo "  driver pins:"
echo "    MPOS_EXT4_HTREE_IMG=$IMG"
echo "    MPOS_EXT4_HTREE_RW_IMG=$RW   (the insert test writes into this copy; recreate it per run)"
echo "  referee: after the insert test, e2fsck -fn on \$MPOS_EXT4_HTREE_RW_IMG must be rc 0 and"
echo "  htree_dump must still say 'Indirect levels: 1' with the same two root entries."
