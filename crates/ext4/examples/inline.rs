//! Read an ext4 inline body without mounting the image, and show the
//! `system.data` tail rule on a synthetic inode record.
//!
//! Run with no arguments for the self-contained demonstration:
//!
//! ```text
//! cargo run -p mpos-ext4 --example inline
//! ```
//!
//! or point it at an `mke2fs -O inline_data` image and an inode number:
//!
//! ```text
//! cargo run -p mpos-ext4 --example inline -- build/inline-probe/i.img 12
//! ```
//!
//! The crate is a format reader/writer, so this example is deliberately thin
//! glue over its public pieces: [`Super::parse`] locates the inode table,
//! [`InodeData`] reads one record, and [`inline_data`] reassembles the 60-byte
//! `i_block` head with the `system.data` tail. Nothing here mounts a filesystem
//! or touches a device beyond one `read`.

use std::env;
use std::fs;

use mpos_ext4::inode::{self, INLINE_BODY_LEN, INLINE_BODY_OFFSET, InodeData, NodeKind};
use mpos_ext4::superblock::{GROUP_DESC_BYTES, SUPERBLOCK_AT, SUPERBLOCK_BYTES, Super};
use mpos_ext4::xattr::{Attributes, inline_tail_capacity};

/// `i_flags` bit 15, ext4's `EXT4_INLINE_DATA_FL`: the inode's body is stored
/// inside the inode record instead of in data blocks.
const INLINE_DATA_FL: u32 = 0x1000_0000;

/// [`SUPERBLOCK_AT`] as a slice index (the crate keeps it `u64` for disk math).
const SB_AT: usize = SUPERBLOCK_AT as usize;

fn le32(b: &[u8], at: usize) -> u32 {
    u32::from_le_bytes([b[at], b[at + 1], b[at + 2], b[at + 3]])
}

fn main() {
    let args: Vec<String> = env::args().skip(1).collect();
    match args.as_slice() {
        [] => synthetic(),
        [path] => match fs::read(path) {
            Ok(bytes) => print_super(&bytes, path),
            Err(e) => fail(format!("cannot read {path}: {e}")),
        },
        [path, ino] => {
            let ino: u32 = match ino.parse() {
                Ok(n) if n > 0 => n,
                _ => fail("the inode number must be a positive integer".to_string()),
            };
            match fs::read(path) {
                Ok(bytes) => match read_inode(&bytes, ino) {
                    Ok(record) => show_inline(ino, &record),
                    Err(e) => fail(format!("{path}: {e}")),
                },
                Err(e) => fail(format!("cannot read {path}: {e}")),
            }
        }
        _ => fail("usage: inline [<image> [<inode>]]".to_string()),
    }
}

fn fail(message: String) -> ! {
    eprintln!("{message}");
    std::process::exit(1);
}

fn kind_name(kind: NodeKind) -> &'static str {
    match kind {
        NodeKind::File => "file",
        NodeKind::Dir => "directory",
        NodeKind::Symlink => "symlink",
        NodeKind::Other => "other",
    }
}

/// Print what the superblock says about the inline facility, so a reader can
/// tell an image that *can* carry an inline body from one that cannot.
fn print_super(bytes: &[u8], path: &str) {
    let sb = match Super::parse(&bytes[SB_AT..SB_AT + SUPERBLOCK_BYTES]) {
        Ok(sb) => sb,
        Err(e) => fail(format!("{path}: superblock: {e}")),
    };
    println!("{path}");
    println!("  block size {} bytes", sb.block_size());
    println!(
        "  inodes {} in {} group(s) of {}",
        sb.inodes_count,
        groups(&sb),
        sb.inodes_per_group
    );
    println!(
        "  inline_data feature: {}",
        if sb.has_inline_data { "yes" } else { "no" }
    );
    if !sb.has_inline_data {
        println!("  (an image without inline_data cannot hold a body in the inode)");
    }
}

fn groups(sb: &Super) -> u64 {
    u64::from(sb.inodes_count).div_ceil(u64::from(sb.inodes_per_group.max(1)))
}

/// The one inode record the caller asked for, read straight out of the image:
/// superblock block size, group descriptor, inode table, then `index` records
/// into it. This is the glue the crate deliberately does not ship, because a
/// driver already owns it over its block device.
fn read_inode(bytes: &[u8], ino: u32) -> Result<Vec<u8>, String> {
    if bytes.len() < SB_AT + SUPERBLOCK_BYTES {
        return Err("image too small to hold a superblock".into());
    }
    let sb = Super::parse(&bytes[SB_AT..SB_AT + SUPERBLOCK_BYTES])
        .map_err(|e| format!("superblock: {e}"))?;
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
    // The group descriptor table follows the superblock: block 2 on a 1 KiB
    // volume, block 1 otherwise (`first_data_block` is 1 for 1 KiB and 0 for
    // larger, so `first_data_block + 1` is the table's first block either way).
    let gdt = (sb.first_data_block as usize + 1) * block + group as usize * desc_size;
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
    Ok(bytes[at..at + inode_size].to_vec())
}

fn show_inline(ino: u32, record: &[u8]) {
    let data = InodeData::parse(record);
    println!(
        "inode {ino}: {}, size {}, flags 0x{:08x}",
        kind_name(data.kind()),
        data.size,
        data.flags
    );
    if data.flags & INLINE_DATA_FL == 0 {
        println!(
            "  not inline: the body lives in data blocks ({} blocks)",
            data.blocks
        );
        return;
    }
    if data.kind() == NodeKind::Dir {
        println!("  inline directory: body is a be32 parent inode then its dirents");
        if let Some(body) = inode::inline_dir_body(record, data.size as usize) {
            println!("  {} body bytes", body.len());
        } else {
            println!("  (the directory body does not reassemble)");
        }
        return;
    }
    let size = data.size as usize;
    match inode::inline_data(record, size) {
        Some(body) => {
            let tail = mpos_ext4::xattr::system_data(record)
                .map(<[u8]>::len)
                .unwrap_or(0);
            let head = body.len() - tail;
            println!(
                "  inline: {} body bytes = {} head (i_block) + {} tail (system.data)",
                body.len(),
                head,
                tail
            );
            println!("  body: {}", escape(&body));
        }
        None => println!(
            "  inline flag set but the body does not reassemble (a corrupt record, or a directory)"
        ),
    }
}

/// The self-contained half: build the 256-byte inode record an `mke2fs
/// -O inline_data` volume uses, write a 100-byte body into it with the same
/// `store_into` the driver calls, and read it back with `inline_data`.
fn synthetic() {
    println!("A 100-byte inline body in a 256-byte inode record");
    // 128-byte base inode + 128 bytes of extra area. `i_extra_isize` at byte
    // 128 is 32 (little-endian), which claims the inode's own xattr area at
    // byte 160 - the measured layout (`docs/notes/` §3.114).
    let body: Vec<u8> = (0..100u32).map(|i| b'a' + (i % 26) as u8).collect();
    let tail_len = body.len() - INLINE_BODY_LEN;

    let mut record = vec![0u8; 256];
    record[128..130].copy_from_slice(&32u16.to_le_bytes());
    // First 60 bytes are the head, and they go straight into `i_block`.
    record[INLINE_BODY_OFFSET..INLINE_BODY_OFFSET + INLINE_BODY_LEN]
        .copy_from_slice(&body[..INLINE_BODY_LEN]);
    // The remaining 40 are the `system.data` tail the attributes writer packs
    // into the inode's own xattr area, just below the record's end.
    let attrs = Attributes {
        entries: Vec::new(),
        system_data: Some(body[INLINE_BODY_LEN..].to_vec()),
    };
    assert!(
        attrs.store_into(&mut record),
        "a 100-byte body fits a fresh 256-byte record"
    );

    println!("  body: 60 head bytes + {tail_len} tail bytes in `system.data`");
    println!(
        "  capacity of this record: {} body bytes (tail room {} bytes)",
        INLINE_BODY_LEN + inline_tail_capacity(&record),
        inline_tail_capacity(&record)
    );

    let round = inode::inline_data(&record, body.len()).expect("the body reassembles");
    println!(
        "  round-trip: {} bytes, {}",
        round.len(),
        if round == body {
            "identical"
        } else {
            "MISMATCH"
        }
    );

    // A user attribute takes room from the tail: the same record now holds a
    // `user.note` value, so the tail it can still hold shrinks by that slot.
    let mut with_user = record.clone();
    let mut attrs = Attributes::default();
    attrs.entries.push(mpos_ext4::xattr::Attr::new(
        "user.note".to_string(),
        b"12345678".to_vec(),
    ));
    attrs.system_data = Some(body[INLINE_BODY_LEN..].to_vec());
    if attrs.store_into(&mut with_user) {
        println!(
            "  with an 8-byte `user.note`: tail room {} bytes",
            inline_tail_capacity(&with_user)
        );
    } else {
        println!("  with an 8-byte `user.note`: the tail no longer fits");
    }
}

fn escape(bytes: &[u8]) -> String {
    let mut out = String::with_capacity(bytes.len() + 2);
    out.push('"');
    for &b in bytes {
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
