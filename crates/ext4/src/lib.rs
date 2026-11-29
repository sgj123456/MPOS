#![no_std]
#![deny(missing_docs)]

//! The ext4 on-disk format: superblock, inode records, extent trees,
//! directories, hashes and checksums.
//!
//! Everything in this crate is a **format** - bytes on a device and the rules
//! that give them meaning. Nothing here reads a file, allocates a block or
//! knows what a task is; those belong to whoever owns a disk, and this crate is
//! what that owner uses to interpret one. That line is what makes the crate
//! useful twice: the kernel's ext4 driver is one caller, and a tool that
//! inspects an image without mounting it is another, and neither has to drag
//! the other in.
//!
//! # What is here and what is not
//!
//! Read a directory block with [`dirent`], decide which inode a name hashes to
//! with [`hash`], walk a file's extents with [`extent`], and check or stamp any
//! of it with [`csum`]. [`superblock`] decodes and validates the superblock and its
//! group descriptors; [`inode`] is one inode record, parsed and stored.
//!
//! What is *not* here is the driver: the block cache, the allocator, the
//! directory index maintenance and the VFS glue all live where the disk does.
//! They are the part that needs a device, a lock and a scheduler, and none of
//! that is a format.
//!
//! # The clock is a parameter
//!
//! An inode carries timestamps, so something here has to write fields from the
//! wall clock. A library that owned a clock would have to guess which one, and
//! a `static` in a `no_std` crate is a decision its dependents cannot override.
//! So the clock is [`Clock`], a function pointer the caller supplies, and the
//! [`no_clock`] function is what a caller that does not care passes.
//!
//! # Example
//!
//! ```
//! use mpos_ext4::{inode::InodeData, superblock::Super};
//!
//! // A superblock names the geometry every other reader is relative to.
//! let mut bytes = [0u8; 1024];
//! bytes[56..58].copy_from_slice(&0xEF53u16.to_le_bytes()); // the magic
//! bytes[24..28].copy_from_slice(&0u32.to_le_bytes());     // log block size
//! bytes[32..36].copy_from_slice(&8192u32.to_le_bytes());  // blocks per group
//! bytes[40..44].copy_from_slice(&2048u32.to_le_bytes());  // inodes per group
//! let sb = Super::parse(&bytes).expect("a minimal superblock");
//! assert_eq!(sb.block_size(), 1024);
//! assert_eq!(sb.inodes_per_group, 2048);
//!
//! // An inode record's size is where ext4 splits it, not where the struct can.
//! let ino = InodeData::parse(&[0u8; 128]);
//! assert_eq!(ino.size, 0);
//! ```

extern crate alloc;

pub mod csum;
pub mod dirent;
pub mod extent;
pub mod hash;
pub mod inode;
pub mod journal;
pub mod orphan;
pub mod superblock;
pub mod util;
pub mod xattr;

pub use inode::Clock;
