# mpos-ext4

The ext4 on-disk format as `no_std` Rust: superblock and group descriptors,
inode records, extent trees, directory entries, the directory hash and the
metadata checksums.

Everything here is a **format** — bytes on a device and the rules that give
them meaning. Nothing reads a file, allocates a block or knows what a task is,
so the crate is useful to anything that has bytes and wants to know what ext4
says about them: a driver, an image checker, a fuzz target.

```rust
use mpos_ext4::{inode::InodeData, superblock::Super};

let mut bytes = [0u8; 1024];
bytes[56..58].copy_from_slice(&0xEF53u16.to_le_bytes()); // the magic
bytes[32..36].copy_from_slice(&8192u32.to_le_bytes());  // blocks per group
bytes[40..44].copy_from_slice(&2048u32.to_le_bytes());  // inodes per group
let sb = Super::parse(&bytes).expect("a minimal superblock");
assert_eq!(sb.block_size(), 1024);
```

## What is here

| Module | What it does |
|---|---|
| [`superblock`] | Decode and validate the superblock; its feature negotiation and group descriptors |
| [`inode`] | One inode record: parse, store, and classify it from `i_mode` |
| [`extent`] | The extent tree a modern inode maps its blocks with |
| [`dirent`] | The linked list of entries inside a directory block |
| [`hash`] | The half-MD4 hash ext4 names a directory leaf with |
| [`csum`] | crc32c and the seed the metadata checksums fold from |
| [`util`] | Little-endian word access at an offset |

What is *not* here is the driver — the block cache, the allocator, directory
index maintenance, the VFS glue. Those need a device, a lock and a scheduler,
and none of that is a format.

## Examples

Thin glue over the public pieces, to show the crate is usable by a tool that
has an image and no kernel. Both need the host target, because an example is a
`std` program while the crate is `no_std`:

```sh
# read an inode's inline body without mounting
cargo run -p mpos-ext4 --target x86_64-unknown-linux-gnu --example inline -- <image> <ino>

# list a directory of an image without mounting
cargo run -p mpos-ext4 --target x86_64-unknown-linux-gnu --example ls -- <image> [<path>]

# summarise an image like dumpe2fs: features, geometry, per-group free counts
cargo run -p mpos-ext4 --target x86_64-unknown-linux-gnu --example info -- <image>
```

`ls` follows an extent tree to its data blocks and walks each block's dirents;
it needs no htree walk, because an index's bytes hide in fake dirents (inode 0)
that `dirent::dir_walk` skips. `docs/notes/probes/probe-ext4-ls.sh` builds
images and prints `debugfs`'s own listing beside the example's. `info` prints
the superblock's decoded feature set and a per-group table (free counts, flags,
whether the group carries a metadata backup), using the same
`Super::group_desc_loc`/`Super::is_backup_group` the driver does; `probe-ext4-info.sh`
checks it group-for-group against `dumpe2fs` on plain, `sparse_super2` and
`meta_bg` images.

## The clock is a parameter

An inode carries timestamps, so something has to write fields from a clock.
A library that owned one would have to guess which, and a `static` in a
`no_std` crate is a decision its dependents cannot override. So the clock is
[`inode::Clock`] — a function pointer the caller supplies — and
[`inode::no_clock`] is what a caller that does not care passes.

## Licence

MIT OR Apache-2.0.
