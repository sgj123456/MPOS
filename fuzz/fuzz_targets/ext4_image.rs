#![no_main]

//! Mounting, and then reading through, a disk image nobody formatted.
//!
//! ext2's on-disk structures are the largest untrusted-input surface the
//! kernel has after the network: the superblock decides the block size and the
//! group layout, an inode decides whether its data is a block map or an
//! extent tree, and every block number in both is trusted once the mount
//! succeeded. This target gets a mount to the furthest point the bytes allow
//! and then asks the resulting filesystem for inodes, names and bytes it never
//! saw coming - which is the same sequence a boot follows on a disk an
//! attacker did control.

#[path = "support.rs"]
mod support;

use libfuzzer_sys::fuzz_target;
use mpos::vfs::ext4::Ext4Fs;
use mpos::vfs::xattr::XattrOps;

use support::MemDev;

/// Names to ask a directory for. The point is not that they exist: a hashed
/// directory tree computes an index from the name before it touches the disk,
/// so a name that is not a plausible filename still walks that code.
const NAMES: [&str; 12] = [
    "",
    ".",
    "..",
    "/",
    "\0",
    "\u{1}",
    "\u{7f}",
    "é",
    "a name longer than any ext2 directory entry can hold by a wide margin",
    "\u{10ffff}",
    " ",
    "x",
];

/// Offsets to read at, including two a sane file would not be asked for.
const OFFSETS: [u64; 5] = [0, 1, 511, 4096, 1 << 20];

fuzz_target!(|data: &[u8]| {
    // The journal's parsers read bytes the kernel trusts as soon as a volume
    // with `has_journal` mounts: a journal superblock, descriptor tags, commit
    // blocks and revoke tables. They run before the mount because a journal is
    // a separate surface - one whose own magic and block types decide what each
    // block is (docs/notes/03-filesystem.md §3.58).
    {
        use mpos_ext4::journal;
        let mut uuid = [0u8; 16];
        for (i, b) in uuid.iter_mut().enumerate() {
            *b = data.get(i).copied().unwrap_or(0);
        }
        for block in data.chunks(1024).take(8) {
            let _ = journal::Super::parse(block);
            let _ = journal::kind(block);
            let _ = journal::commit(block);
            let _ = journal::descriptor(block, &uuid);
            let _ = journal::revoke(block, data.first().is_some_and(|b| b % 2 == 0));
        }
    }
    let disk = MemDev::from_bytes(data);
    let Ok(fs) = Ext4Fs::mount(MemDev::as_dev(disk)) else {
        return;
    };

    // The root, always: this is what the boot does first.
    read_inodes(&fs, &[2], &[]);

    // Then inode numbers straight out of the image. `inode_of` does not check
    // the number against `s_inodes_count`, so this walks the same path a
    // directory entry with a corrupt inode number would.
    let mut inodes = [0u32; 4];
    for (i, slot) in inodes.iter_mut().enumerate() {
        *slot = support::u32_at(data, i * 4) % 8192;
    }
    read_inodes(
        &fs,
        &inodes,
        &[support::text(data.get(4..).unwrap_or_default(), 60)],
    );
});

fn read_inodes(fs: &Ext4Fs, inodes: &[u32], asked: &[String]) {
    let mut buf = [0u8; 512];
    for &ino in inodes {
        let inode = fs.inode_of(ino);
        let meta = inode.metadata();
        assert_eq!(meta.ino, ino as u64, "inode {ino} answered as another");
        let _ = inode.mode();
        let _ = inode.readlink();
        // A listing reaches the inline-directory body walk when the record
        // says inline, so the new parser has the same door as the block walk.
        let _ = inode.read_dir();
        for offset in OFFSETS {
            if let Ok(n) = inode.read_at(offset, &mut buf) {
                assert!(n <= buf.len(), "read_at returned {n} of {}", buf.len());
            }
        }
        // The two xattr readers: the inode's extra area and, when
        // `i_file_acl` names a live block, the external block whose header,
        // checksum and entry hashes are all the image's bytes.
        if let Some(store) = inode.xattr_store() {
            let _ = store.list(None);
            for name in ["user.x", "user.a", "user.a-longer-name"] {
                let _ = store.get(name, None);
                let _ = store.get(name, Some(&mut buf));
            }
        }
        for name in NAMES
            .iter()
            .map(|n| n.to_string())
            .chain(asked.iter().cloned())
        {
            if let Ok(child) = inode.lookup(&name) {
                let _ = child.metadata();
            }
        }
    }
}
