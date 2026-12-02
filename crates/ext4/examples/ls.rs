//! List a directory of an ext4 image without mounting it.
//!
//! ```text
//! cargo run -p mpos-ext4 --example ls -- build/ls-probe/i.img /
//! cargo run -p mpos-ext4 --example ls -- build/ls-probe/i.img /d
//! ```
//!
//! This is the crate's "third caller" from the README made concrete: a tool
//! that walks an image with no kernel and no mount. It is deliberately thin
//! glue over the public pieces - [`Super::parse`] locates the inode table,
//! [`InodeData`] reads a record, [`extent`] resolves an extent tree to data
//! blocks, and [`dirent::dir_walk`] reads each block's entries. The glue is
//! shown here rather than shipped in the crate because a driver already owns
//! it over its block device; what the crate promises is the formats.

use std::env;
use std::fs;

use mpos_ext4::dirent::dir_walk;
use mpos_ext4::extent::{ext_depth, ext_entries, ext_index, ext_leaf, ext_len, ext_ok, ext_root};
use mpos_ext4::inode::{INODE_EXTENTS_FL, InodeData, NodeKind};
use mpos_ext4::superblock::{GROUP_DESC_BYTES, SUPERBLOCK_AT, SUPERBLOCK_BYTES, Super};

/// `EXT4_INLINE_DATA_FL`: the inode's body lives inside the record.
const INLINE_DATA_FL: u32 = 0x1000_0000;
/// The root directory's inode number on an ext4 volume.
const ROOT_INO: u32 = 2;

/// One directory entry: inode, `d_type` byte, name bytes.
type Entry = (u32, u8, Vec<u8>);

const SB_AT: usize = SUPERBLOCK_AT as usize;

fn le32(b: &[u8], at: usize) -> u32 {
    u32::from_le_bytes([b[at], b[at + 1], b[at + 2], b[at + 3]])
}

fn main() {
    let args: Vec<String> = env::args().skip(1).collect();
    let (path, want) = match args.as_slice() {
        [path] => (path.clone(), "/".to_string()),
        [path, want] => (path.clone(), want.clone()),
        _ => fail("usage: ls <image> [<path>]".to_string()),
    };
    let bytes = match fs::read(&path) {
        Ok(b) => b,
        Err(e) => fail(format!("cannot read {path}: {e}")),
    };
    let sb = match Super::parse(&bytes[SB_AT..SB_AT + SUPERBLOCK_BYTES]) {
        Ok(sb) => sb,
        Err(e) => fail(format!("{path}: superblock: {e}")),
    };
    match list_path(&bytes, &sb, &want) {
        Ok((ino, entries)) => {
            println!("{path}:{want}  (inode {ino}, {} entries)", entries.len());
            for (ino, ftype, name) in entries {
                println!("{:>8}  {}  {}", ino, type_char(ftype), escape(&name));
            }
        }
        Err(e) => fail(format!("{path}: {want}: {e}")),
    }
}

fn fail(message: String) -> ! {
    eprintln!("{message}");
    std::process::exit(1);
}

fn type_char(ftype: u8) -> char {
    match ftype {
        1 => 'f',
        2 => 'd',
        3 => 'c',
        4 => 'b',
        5 => 'p',
        6 => 's',
        7 => 'l',
        _ => '?',
    }
}

/// Resolve `want` (absolute) to an inode, then read that directory's entries.
fn list_path(bytes: &[u8], sb: &Super, want: &str) -> Result<(u32, Vec<Entry>), String> {
    let mut ino = ROOT_INO;
    for part in want.split('/').filter(|p| !p.is_empty() && *p != ".") {
        if part == ".." {
            return Err("`..` resolution is not needed for an absolute walk".into());
        }
        let (record, data) = read_inode(bytes, sb, ino)?;
        let entries = dir_entries(bytes, sb, &record, &data)?;
        match entries
            .into_iter()
            .find(|(_, _, name)| name == part.as_bytes())
        {
            Some((child, _, _)) => ino = child,
            None => return Err(format!("no entry `{part}` in inode {ino}")),
        }
    }
    let (record, data) = read_inode(bytes, sb, ino)?;
    if data.kind() != NodeKind::Dir {
        return Err(format!(
            "inode {ino} is a {}, not a directory",
            kind_name(data.kind())
        ));
    }
    Ok((ino, dir_entries(bytes, sb, &record, &data)?))
}

fn kind_name(kind: NodeKind) -> &'static str {
    match kind {
        NodeKind::File => "file",
        NodeKind::Dir => "directory",
        NodeKind::Symlink => "symlink",
        NodeKind::Other => "other",
    }
}

/// One inode record: superblock block size, group descriptor, inode table.
fn read_inode(bytes: &[u8], sb: &Super, ino: u32) -> Result<(Vec<u8>, InodeData), String> {
    if sb.inodes_per_group == 0 {
        return Err("superblock claims zero inodes per group".into());
    }
    if ino == 0 || ino > sb.inodes_count {
        return Err(format!("inode {ino} is outside 1..={}", sb.inodes_count));
    }
    let block = sb.block_size();
    let group = (ino - 1) / sb.inodes_per_group;
    let index = (ino - 1) % sb.inodes_per_group;
    let desc_size = if sb.desc_size == 0 {
        GROUP_DESC_BYTES
    } else {
        usize::from(sb.desc_size)
    };
    let (desc_block, desc_off) = sb.group_desc_loc(group);
    let gdt = desc_block as usize * block + desc_off;
    if gdt + desc_size > bytes.len() {
        return Err("group descriptor lies past the end of the image".into());
    }
    let desc = &bytes[gdt..gdt + desc_size];
    let mut table = le32(desc, 0x08) as u64;
    if desc_size > 0x28 {
        table |= (le32(desc, 0x28) as u64) << 32;
    }
    let inode_size = usize::from(sb.inode_size);
    if inode_size < 128 {
        return Err(format!(
            "inode size {inode_size} is below the 128-byte base"
        ));
    }
    let at = table as usize * block + index as usize * inode_size;
    if at + inode_size > bytes.len() {
        return Err("inode lies past the end of the image".into());
    }
    let record = bytes[at..at + inode_size].to_vec();
    let data = InodeData::parse(&record);
    Ok((record, data))
}

/// The entries of a directory inode, in on-disk order. An htree-indexed
/// directory needs no index walk for a read: the tree's nodes hide in the
/// slack of fake dirents (inode 0), which `dir_walk` skips, so walking every
/// data block enumerates the leaves.
fn dir_entries(
    bytes: &[u8],
    sb: &Super,
    record: &[u8],
    data: &InodeData,
) -> Result<Vec<Entry>, String> {
    let mut out = Vec::new();
    if data.flags & INLINE_DATA_FL != 0 {
        let body = mpos_ext4::inode::inline_dir_body(record, data.size as usize)
            .ok_or("an inline directory body that does not reassemble")?;
        dir_walk(body, |ino, ftype, name| {
            out.push((ino, ftype, name.to_vec()));
            true
        });
        return Ok(out);
    }
    for phys in data_blocks(bytes, sb, data)? {
        let at = phys as usize * sb.block_size();
        if at + sb.block_size() > bytes.len() {
            return Err(format!("data block {phys} lies past the end of the image"));
        }
        let page = &bytes[at..at + sb.block_size()];
        dir_walk(page, |ino, ftype, name| {
            out.push((ino, ftype, name.to_vec()));
            true
        });
    }
    Ok(out)
}

/// Resolve an inode's data blocks in logical order: the extent tree when the
/// inode is extent-mapped, the twelve direct pointers and one indirect block
/// otherwise. The index flag says nothing here - an htree's leaves are ordinary
/// data blocks.
fn data_blocks(bytes: &[u8], sb: &Super, data: &InodeData) -> Result<Vec<u64>, String> {
    let block = sb.block_size();
    if data.flags & INODE_EXTENTS_FL != 0 {
        let root = ext_root(data);
        let mut map = Vec::new();
        collect_extents(&root, ext_depth(&root), bytes, block, &mut map)?;
        map.sort_by_key(|&(logical, _)| logical);
        return Ok(map.into_iter().map(|(_, phys)| phys).collect());
    }
    // Block map: twelve direct pointers then one singly-indirect block.
    let mut out = Vec::new();
    for &b in &data.block[..12] {
        if b != 0 {
            out.push(u64::from(b));
        }
    }
    let indirect = data.block[12];
    if indirect != 0 {
        let at = indirect as usize * block;
        if at + block > bytes.len() {
            return Err(format!(
                "indirect block {indirect} lies past the end of the image"
            ));
        }
        for i in 0..block / 4 {
            let b = le32(&bytes[at..], i * 4);
            if b == 0 {
                break;
            }
            out.push(u64::from(b));
        }
    }
    Ok(out)
}

fn collect_extents(
    node: &[u8],
    depth: u16,
    bytes: &[u8],
    block: usize,
    out: &mut Vec<(u64, u64)>,
) -> Result<(), String> {
    if !ext_ok(node) {
        return Err("an extent node whose header magic is wrong".into());
    }
    let count = ext_entries(node);
    if depth == 0 {
        for i in 0..count {
            let (logical, raw_len, start) = ext_leaf(node, i);
            let (len, unwritten) = ext_len(raw_len);
            if unwritten {
                continue;
            }
            for k in 0..len {
                out.push((u64::from(logical) + k, start + k));
            }
        }
        return Ok(());
    }
    for i in 0..count {
        let (_, child) = ext_index(node, i);
        let at = child as usize * block;
        if at + block > bytes.len() {
            return Err(format!(
                "extent child {child} lies past the end of the image"
            ));
        }
        collect_extents(&bytes[at..at + block], depth - 1, bytes, block, out)?;
    }
    Ok(())
}

fn escape(name: &[u8]) -> String {
    let mut out = String::with_capacity(name.len() + 2);
    out.push('"');
    for &b in name {
        match b {
            b'\\' => out.push_str("\\\\"),
            b'"' => out.push_str("\\\""),
            0x20..=0x7e => out.push(b as char),
            _ => out.push_str(&format!("\\x{b:02x}")),
        }
    }
    out.push('"');
    out
}
