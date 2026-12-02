//! `cargo run -p mpos-ext4 --example info -- <image>`
//!
//! The README promises a tool that *inspects* an image without mounting it;
//! `ls` shows one directory and `inline` one inode. This is the summary view:
//! the superblock's own words, the decoded feature set, and a per-group table
//! (first/last block, the descriptor's free counts and flags, and whether the
//! group carries a metadata backup). It is the shape `dumpe2fs` prints, and
//! `docs/notes/probes/probe-ext4-info.sh` checks the two agree group-for-group.
//!
//! Every number comes from the crate's own accessors - `Super::parse`,
//! `Super::group_desc_loc` and `Super::is_backup_group` - so the example also
//! demonstrates that an image reader outside the kernel needs nothing this
//! crate does not expose.

use mpos_ext4::superblock::{self, Super};
use std::env;
use std::fs;
use std::process;

const SB_AT: usize = 1024;
const SB_BYTES: usize = 1024;

fn le16(bytes: &[u8], at: usize) -> u16 {
    u16::from_le_bytes([bytes[at], bytes[at + 1]])
}

fn le32(bytes: &[u8], at: usize) -> u32 {
    u32::from_le_bytes([bytes[at], bytes[at + 1], bytes[at + 2], bytes[at + 3]])
}

/// The feature words as e2fsprogs names them, one name per set bit.
fn feature_names(incompat: u32, ro_compat: u32, compat: u32) -> String {
    let incompat_names: &[(u32, &str)] = &[
        (superblock::INCOMPAT_FILETYPE, "filetype"),
        (superblock::INCOMPAT_RECOVER, "needs_recovery"),
        (superblock::INCOMPAT_META_BG, "meta_bg"),
        (superblock::INCOMPAT_EXTENTS, "extent"),
        (superblock::INCOMPAT_64BIT, "64bit"),
        (superblock::INCOMPAT_FLEX_BG, "flex_bg"),
        (superblock::INCOMPAT_CSUM_SEED, "metadata_csum_seed"),
        (superblock::INCOMPAT_LARGEDIR, "large_dir"),
        (superblock::INCOMPAT_EA_INODE, "ea_inode"),
        (superblock::INCOMPAT_INLINE_DATA, "inline_data"),
    ];
    let ro_names: &[(u32, &str)] = &[
        (superblock::ROCOMPAT_SPARSE_SUPER, "sparse_super"),
        ((1 << 1), "large_file"),
        ((1 << 2), "dir_index"),
        ((1 << 3), "huge_file"),
        (superblock::ROCOMPAT_GDT_CSUM, "uninit_bg"),
        ((1 << 5), "dir_nlink"),
        ((1 << 6), "extra_isize"),
        (superblock::ROCOMPAT_BIGALLOC, "bigalloc"),
        (superblock::ROCOMPAT_METADATA_CSUM, "metadata_csum"),
        (superblock::ROCOMPAT_ORPHAN_PRESENT, "orphan_file"),
    ];
    let compat_names: &[(u32, &str)] = &[
        (superblock::COMPAT_DIR_PREALLOC, "dir_prealloc"),
        (superblock::COMPAT_HAS_JOURNAL, "has_journal"),
        (superblock::COMPAT_EXTENDED_ATTR, "ext_attr"),
        (superblock::COMPAT_RESIZE_INODE, "resize_inode"),
        (superblock::COMPAT_DIR_INDEX, "dir_index"),
        (superblock::COMPAT_SPARSE_SUPER2, "sparse_super2"),
        (superblock::COMPAT_ORPHAN_FILE, "orphan_file"),
    ];
    let mut out = Vec::new();
    for (bit, name) in incompat_names {
        if incompat & bit != 0 {
            out.push(*name);
        }
    }
    for (bit, name) in ro_names {
        if ro_compat & bit != 0 {
            out.push(*name);
        }
    }
    for (bit, name) in compat_names {
        if compat & bit != 0 {
            out.push(*name);
        }
    }
    out.join(" ")
}

fn main() {
    let Some(path) = env::args().nth(1) else {
        eprintln!("usage: info <image>");
        process::exit(2);
    };
    let bytes = fs::read(&path).unwrap_or_else(|e| {
        eprintln!("{path}: {e}");
        process::exit(1);
    });
    if bytes.len() < SB_AT + SB_BYTES {
        eprintln!("{path}: too short to hold a superblock");
        process::exit(1);
    }
    let sb = Super::parse(&bytes[SB_AT..SB_AT + SB_BYTES]).unwrap_or_else(|e| {
        eprintln!("{path}: not an ext4 this reader accepts ({e})");
        process::exit(1);
    });
    let incompat = le32(&bytes, SB_AT + 96);
    let ro_compat = le32(&bytes, SB_AT + 100);
    let compat = le32(&bytes, SB_AT + 92);

    let name_bytes = &bytes[SB_AT + 120..SB_AT + 136];
    let name_len = name_bytes.iter().position(|&b| b == 0).unwrap_or(16);
    let name = String::from_utf8_lossy(&name_bytes[..name_len]);
    let uuid = sb
        .uuid
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect::<String>();

    println!(
        "Filesystem volume name:   {}",
        if name.is_empty() { "<none>" } else { &name }
    );
    println!("Filesystem UUID:          {uuid}");
    println!(
        "Filesystem features:      {}",
        feature_names(incompat, ro_compat, compat)
    );
    println!(
        "Filesystem state:         {}",
        if sb.needs_recovery {
            "needs recovery"
        } else {
            "clean"
        }
    );
    println!("Blocks per group:         {}", sb.blocks_per_group);
    println!("Inodes per group:         {}", sb.inodes_per_group);
    println!("Block size:               {}", sb.block_size());
    println!("Inode size:               {}", sb.inode_size);
    println!("Block count:              {}", sb.blocks_count);
    println!("Inode count:              {}", sb.inodes_count);
    println!("First block:              {}", sb.first_data_block);
    println!("Group descriptor size:    {}", sb.desc_size);
    println!("Mount writable:           {}", !sb.must_read_only);

    let first = u64::from(sb.first_data_block);
    let bpg = u64::from(sb.blocks_per_group);
    let groups = sb.blocks_count.saturating_sub(first).div_ceil(bpg) as u32;
    let backups: Vec<u32> = (0..groups).filter(|g| sb.is_backup_group(*g)).collect();
    println!("Group count:             {groups}");
    println!(
        "Backup groups:            {}",
        backups
            .iter()
            .map(|g| g.to_string())
            .collect::<Vec<_>>()
            .join(",")
    );
    println!();
    println!("group  first     last      free_blocks  free_inodes  backup  flags");

    let desc_size = sb.desc_size as usize;
    for g in 0..groups {
        let (block, off) = sb.group_desc_loc(g);
        let at = block as usize * sb.block_size() + off;
        if at + desc_size > bytes.len() {
            break;
        }
        let d = &bytes[at..at + desc_size];
        // A 64-byte descriptor carries the high halves of the counts at
        // bytes 44 and 46; a 32-byte one has only the low u16s.
        let wide_blocks = if desc_size >= 46 {
            u32::from(le16(d, 44)) << 16
        } else {
            0
        };
        let wide_inodes = if desc_size >= 48 {
            u32::from(le16(d, 46)) << 16
        } else {
            0
        };
        let free_blocks = u32::from(le16(d, 12)) + wide_blocks;
        let free_inodes = u32::from(le16(d, 14)) + wide_inodes;
        let flags = le16(d, 18);
        let first_block = first + u64::from(g) * bpg;
        let last_block = (first_block + bpg - 1).min(sb.blocks_count.saturating_sub(1));
        println!(
            "{g:>5}  {first_block:>7}  {last_block:>7}  {free_blocks:>11}  {free_inodes:>11}  {:>6}  0x{flags:04x}",
            if sb.is_backup_group(g) { "yes" } else { "no" },
        );
    }
}
