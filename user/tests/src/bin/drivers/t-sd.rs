//! t-sd - the machine's eMMC card, written and read through the SDHCI driver
//! (`src/drivers/sdhci.rs`), on the first machine.
//!
//! The fourth storage class this kernel drives. Like AHCI and NVMe its whole
//! body is a volatile register file behind a memory BAR, but where those move
//! data through DMA structures, this one moves it one word at a time through a
//! 32-bit *buffer port*: a command word, then 128 reads of the port per sector.
//! So no host test can reach the path a boot takes, and this program is the
//! pin, as `t-ahci` and `t-nvme` are the other two.
//!
//! What it checks is what a wrong driver cannot fake. The card is *named*
//! (`/dev/mmcblk0`, the characters of block major 179 - not `sda`, not `vda`,
//! not `nvme0n1`), its capacity came out of the extended CSD (the driver's
//! `CMD8` read, not a `CSD` capacity field it did not parse), and a sector
//! written with a pattern reads back with that pattern - which cannot happen by
//! accident if a command's argument, its block count or the buffer-port order
//! were put together wrong.
//!
//! # Which machines can run it
//!
//! The first machine's gate attaches an SDHCI controller with an eMMC card
//! (`xtask/src/qemu.rs`'s `Boot::Esp` arm), laid fresh beside the ESP before
//! every sweep (`disk::reset_sd_image`). The second machine's gate has no card,
//! so this program is in that machine's `gaps` rather than its sweep. An
//! installed image (`cargo xtask run`) has no controller at all - the absence
//! path the boot prints and the reason a hosted run forgives the open,
//! `t-fbdev`'s rule.
//!
//! The doors are `t-ahci`'s: `rustix::fs::openat`, `pread`/`pwrite` from
//! `rustix::io`, and `/proc/partitions` through plain `std::fs`.

use std::fs;

use mpos_user_tests::{Report, host_run};
use rustix::fs::{CWD, Mode, OFlags, openat};
use rustix::io::{pread, pwrite};

/// The card's size, in bytes (`xtask/src/disk.rs`'s `SD_TEST_BYTES`).
const SD_BYTES: u64 = 16 * 1024 * 1024;
const SD_SECTORS: u64 = SD_BYTES / 512;

/// The wide request's width: four sectors, so the driver's chunking loop is
/// exercised rather than one transfer alone.
const PATTERN_BYTES: usize = 2 * 1024;

/// A function of the byte's index, not a repeated block: a driver that read
/// the first sector over and over would still fill a buffer, so the pattern
/// has to be able to say *where* each byte came from.
fn fingerprint(index: usize) -> u8 {
    (index as u32)
        .wrapping_mul(0x9E37_79B9)
        .wrapping_add(index as u32 / 5) as u8
}

/// Whether `hay` contains `needle`.
fn contains(hay: &[u8], needle: &[u8]) -> bool {
    hay.windows(needle.len()).any(|window| window == needle)
}

fn main() {
    println!("t-sd");
    let mut r = Report::new();

    // --- the card has a name, and it is its own ---
    let disk = match openat(CWD, "/dev/mmcblk0", OFlags::RDWR, Mode::empty()) {
        Err(e) => {
            // Under a payload sweep the node missing is a failed check: the
            // first machine's gate attaches the card unconditionally. Only a
            // hosted run forgives it - the host has no SDHCI controller.
            r.check(&format!("/dev/mmcblk0 opens ({e:?})"), host_run());
            r.finish();
        }
        Ok(disk) => {
            r.check("/dev/mmcblk0 opens", true);
            disk
        }
    };

    // `/proc/partitions` is where a partitioner reads the numbers before it
    // touches a sector. Major 179 and minor 0 are Linux's facts for the first
    // MMC card, and the size column counts KiB.
    let listing = fs::read("/proc/partitions");
    r.check("/proc/partitions opens", listing.is_ok());
    let listing = listing.unwrap_or_default();
    r.check("and names the card", contains(&listing, b"mmcblk0"));
    r.check(
        "under major 179, which is how userland tells it from the disks",
        contains(&listing, b" 179    0 "),
    );
    r.check(
        "and gives its size, in the column a partitioner reads",
        contains(&listing, b" 16384 mmcblk0"),
    );

    // --- the capacity the extended CSD named is the capacity that is readable ---
    let mut sector = [0u8; 512];
    r.check(
        "the first sector reads",
        pread(&disk, &mut sector, 0) == Ok(512),
    );
    r.check(
        "and is zero, because the test card is made of zeros",
        sector.iter().all(|&byte| byte == 0),
    );
    r.check(
        "the last sector the extended CSD promised is there",
        pread(&disk, &mut sector, (SD_SECTORS - 1) * 512) == Ok(512),
    );
    r.check(
        "and one past the end is an empty read rather than a lie",
        pread(&disk, &mut sector, SD_SECTORS * 512) == Ok(0),
    );

    // --- a write lands where it was put, and only there ---
    let target_sector = 100u64;
    let mut written = [0u8; 512];
    for (index, byte) in written.iter_mut().enumerate() {
        *byte = (index as u8).wrapping_mul(11).wrapping_add(0x3c);
    }
    r.check(
        "a sector is written",
        pwrite(&disk, &written, target_sector * 512) == Ok(512),
    );
    let mut read_back = [0u8; 512];
    r.check(
        "and reads back",
        pread(&disk, &mut read_back, target_sector * 512) == Ok(512),
    );
    r.check(
        "with the bytes that were written to it",
        read_back == written,
    );
    // The neighbour proves the command argument was the sector asked for
    // rather than one either side of it.
    r.check(
        "while the sector beside it is left alone",
        pread(&disk, &mut read_back, (target_sector - 1) * 512) == Ok(512),
    );
    r.check("and is still zero", read_back.iter().all(|&byte| byte == 0));

    // --- a request wider than one sector is several blocks, not a panic ---
    let pattern: Vec<u8> = (0..PATTERN_BYTES).map(fingerprint).collect();
    let wide = 4000u64 * 512;
    r.check(
        "a 2 KiB write is accepted",
        pwrite(&disk, &pattern, wide) == Ok(PATTERN_BYTES),
    );
    let mut back = vec![0u8; PATTERN_BYTES];
    r.check(
        "and a 2 KiB read returns all of it",
        pread(&disk, &mut back, wide) == Ok(PATTERN_BYTES),
    );
    r.check(
        "with every block coming from where it was written",
        back == pattern,
    );
    let mut before = [0u8; 512];
    r.check(
        "the sector before the request reads",
        pread(&disk, &mut before, wide - 512) == Ok(512),
    );
    r.check(
        "and was not written by it",
        before.iter().all(|byte| *byte == 0),
    );

    drop(disk);
    r.finish();
}
