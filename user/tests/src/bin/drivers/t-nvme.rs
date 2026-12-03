//! t-nvme - the machine's NVM namespace, written and read through the NVMe
//! driver (`src/drivers/nvme.rs`), on the first machine.
//!
//! The third storage class this kernel drives, and the only one a real board
//! has. Like AHCI, its whole body is a volatile register file reached through a
//! memory BAR - the controller's doorbells, the submission and completion rings
//! the controller reads by *physical* address, and a phase bit that is the only
//! thing saying a command finished. So no host test can reach the path a boot
//! takes, and this program is the pin, as `t-ahci` is the SATA one.
//!
//! What it checks is what a wrong driver cannot fake. The namespace is *named*
//! (`/dev/nvme0n1`, the characters of block major 259 - not `sda`, not `vda`),
//! its reported capacity is the capacity the reads can reach, and a sector
//! written with a pattern reads back with that pattern - which cannot happen by
//! accident if a command's SLBA, its block count or its PRP address were put
//! together wrong. Every write goes through the one-page bounce buffer the
//! driver submits by physical address, so the round trip also pins the PRP.
//!
//! # Which machines can run it
//!
//! The first machine's gate attaches an NVMe controller *with* a namespace
//! (`xtask/src/qemu.rs`'s `Boot::Esp` arm), laid fresh beside the ESP before
//! every sweep (`disk::reset_nvme_image`). The second machine's gate has an
//! NVMe controller only so a PCIe function's extended configuration space can
//! be asked about (`t-pci`); it has no drive, so there is no namespace and this
//! program is in that machine's `gaps` rather than its sweep. An installed disk
//! (`cargo xtask run`) has no controller at all - the absence path the boot
//! prints (`nvme: no controller on the bus`) and the reason a hosted run
//! forgives the open, `t-fbdev`'s rule.
//!
//! The doors are `t-ahci`'s: `rustix::fs::openat`, `pread`/`pwrite` from
//! `rustix::io`, and `/proc/partitions` through plain `std::fs`.

use std::fs;

use mpos_user_tests::{Report, host_run};
use rustix::fs::{CWD, Mode, OFlags, openat};
use rustix::io::{pread, pwrite};

/// The namespace's size, in bytes (`xtask/src/disk.rs`'s `NVME_TEST_BYTES`).
///
/// Written down here on purpose, as `t-ahci` writes down the SATA one: a
/// capacity that is *reported* and one that is *reachable* are two claims, and
/// checking both is what makes a wrong `NSZE` decode or a wrong LBA shift show.
const NVME_BYTES: u64 = 16 * 1024 * 1024;
const NVME_SECTORS: u64 = NVME_BYTES / 512;

/// The wide request's width. Four blocks of the namespace's 4 KiB LBA, i.e.
/// more than one command's worth of the driver's own bound, so the chunking
/// loop in `read_at`/`write_at` is exercised rather than one transfer alone.
const PATTERN_BYTES: usize = 16 * 1024;

/// A function of the byte's index, not a repeated block: a table that reported
/// "done" after the first command would still read back a full buffer, so the
/// pattern has to be able to say *where* each byte came from.
fn fingerprint(index: usize) -> u8 {
    (index as u32)
        .wrapping_mul(0x9E37_79B9)
        .wrapping_add(index as u32 / 7) as u8
}

/// Whether `hay` contains `needle`.
fn contains(hay: &[u8], needle: &[u8]) -> bool {
    hay.windows(needle.len()).any(|window| window == needle)
}

fn main() {
    println!("t-nvme");
    let mut r = Report::new();

    // --- the namespace has a name, and it is its own ---
    let disk = match openat(CWD, "/dev/nvme0n1", OFlags::RDWR, Mode::empty()) {
        Err(e) => {
            // Under a payload sweep the node missing is a failed check: the
            // first machine's gate attaches the controller with a drive
            // unconditionally. Only a hosted run forgives it - the host has no
            // NVMe controller, and an installed disk has none either.
            r.check(&format!("/dev/nvme0n1 opens ({e:?})"), host_run());
            r.finish();
        }
        Ok(disk) => {
            r.check("/dev/nvme0n1 opens", true);
            disk
        }
    };

    // `/proc/partitions` is where a partitioner reads the numbers before it
    // touches a sector. Major 259 and minor 0 are Linux's facts for the first
    // namespace of the first controller, and the size column counts KiB.
    let listing = fs::read("/proc/partitions");
    r.check("/proc/partitions opens", listing.is_ok());
    let listing = listing.unwrap_or_default();
    r.check(
        "and names the NVMe namespace",
        contains(&listing, b"nvme0n1"),
    );
    r.check(
        "under major 259, which is how userland tells it from sda and vda",
        contains(&listing, b" 259    0 "),
    );
    r.check(
        "and gives its size, in the column a partitioner reads",
        contains(&listing, b" 16384 nvme0n1"),
    );

    // --- the capacity IDENTIFY reported is the capacity that is readable ---
    //
    // The first sector is block 0 of LBA 0; the last is `NSZE - 1`. A decode
    // that shifted the count by the wrong LBA shift reads one of them wrong.
    let mut sector = [0u8; 512];
    r.check(
        "the first sector reads",
        pread(&disk, &mut sector, 0) == Ok(512),
    );
    r.check(
        "and is zero, because the test image is made of zeros",
        sector.iter().all(|&byte| byte == 0),
    );
    r.check(
        "the last sector IDENTIFY promised is there",
        pread(&disk, &mut sector, (NVME_SECTORS - 1) * 512) == Ok(512),
    );
    // A driver that reported a capacity the namespace cannot reach would answer
    // here instead of stopping; the block layer bounds the request first, which
    // is the empty read the SATA pin expects of the same door.
    r.check(
        "and one past the end is an empty read rather than a lie",
        pread(&disk, &mut sector, NVME_SECTORS * 512) == Ok(0),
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
    // The neighbour proves the SLBA in dword 2 was the one asked for rather
    // than one block either side of it.
    r.check(
        "while the sector beside it is left alone",
        pread(&disk, &mut read_back, (target_sector - 1) * 512) == Ok(512),
    );
    r.check("and is still zero", read_back.iter().all(|&byte| byte == 0));

    // --- a request wider than one command is several, not a panic ---
    //
    // The driver's `max_transfer` is one LBA (4 KiB), so the block layer hands
    // it this in chunks. Sector 4000 is far enough in that the write and the
    // read below both fit; the pattern at `wide - 512` then has half a block of
    // untouched bytes in front of it, which is the second neighbour check.
    let pattern: Vec<u8> = (0..PATTERN_BYTES).map(fingerprint).collect();
    let wide = 4000u64 * 512;
    r.check(
        "a 16 KiB write is accepted",
        pwrite(&disk, &pattern, wide) == Ok(PATTERN_BYTES),
    );
    let mut back = vec![0u8; PATTERN_BYTES];
    r.check(
        "and a 16 KiB read returns all of it",
        pread(&disk, &mut back, wide) == Ok(PATTERN_BYTES),
    );
    r.check(
        "with every chunk coming from the block it was written to",
        back == pattern,
    );
    // A chunking loop that forgot to advance the LBA would read the first block
    // over and over; the fingerprint catches that where a uniform pattern would
    // not.
    let mut before = [0u8; 512];
    r.check(
        "the block before the request reads",
        pread(&disk, &mut before, wide - 512) == Ok(512),
    );
    r.check(
        "and was not written by it",
        before.iter().all(|&byte| byte == 0),
    );

    drop(disk);
    r.finish();
}
