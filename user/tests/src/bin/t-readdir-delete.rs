//! t-readdir-delete - a directory read that unlinks what it is handed must
//! still be handed **every** name it started with.
//!
//! This is the shape every recursive delete is built on: `rm -rf` (busybox),
//! `std::fs::remove_dir_all`, `find -delete` all read one record, unlink it,
//! then ask the same descriptor for the next record. The position those
//! readers resume from is the record's own `d_off`, not a count of what came
//! before it, and Linux's ext4 fills it with the record's **byte offset** in
//! the directory's block stream - so removing an entry the caller has already
//! passed leaves every later entry's position untouched, which is why the
//! deletion does not move the stream.
//!
//! This kernel used to hand back the record's *ordinal*, and re-read the whole
//! listing on every call: the entry that moved into the freed ordinal was the
//! one skipped. Measured in the guest (`docs/notes/` §3.36, item 349): 10 files
//! deleted fine, **3000** files in one directory left `f100`, `f1000`, … behind
//! and answered `rm: can't remove '…': Directory not empty`. The same defect is
//! what killed `rustup`'s unpacker - its cleanup of a partial toolchain walks
//! and deletes exactly this way, so a worker thread panicked and the survivor
//! printed `error: failed to extract package: IO receiver for '…' disconnected`
//! (`docs/notes/` §3.36).
//!
//! The walk below is deliberately raw - `libc::syscall(SYS_getdents64, …)` and
//! a 512-byte buffer - because the claims are about the *stream*: the buffer is
//! small enough that a listing spans many calls (which is the precondition for
//! the bug: one call's worth of names fits in any buffer), and the test removes
//! each name as it is reported, exactly as the real callers do. `remove_dir_all`
//! then pins the standard library's own reader, which is the caller `rustup`
//! uses.

use std::collections::HashSet;
use std::path::Path;

use mpos_user_tests::Report;
use rustix::fd::{AsFd, AsRawFd};
use rustix::fs::{Mode, OFlags, open};

/// The `getdents64` record's field offsets, taken from the machine's own
/// `libc::dirent64` and pinned to the numbers `linux/dirent.h` fixes.
const OFF_INO: usize = core::mem::offset_of!(libc::dirent64, d_ino);
const OFF_OFF: usize = core::mem::offset_of!(libc::dirent64, d_off);
const OFF_RECLEN: usize = core::mem::offset_of!(libc::dirent64, d_reclen);
const OFF_TYPE: usize = core::mem::offset_of!(libc::dirent64, d_type);
const OFF_NAME: usize = core::mem::offset_of!(libc::dirent64, d_name);

const _: () = assert!(OFF_INO == 0);
const _: () = assert!(OFF_OFF == 8);
const _: () = assert!(OFF_RECLEN == 16);
const _: () = assert!(OFF_TYPE == 18);
const _: () = assert!(OFF_NAME == 19);

/// The same door as `t-getdents64`'s: the record's shape is half the claim, so
/// the parsed fields are read at their own offsets rather than from a wrapper
/// that already hid them.
fn getdents64(fd: rustix::fd::BorrowedFd<'_>, buf: &mut [u8]) -> isize {
    let r = unsafe {
        libc::syscall(
            libc::SYS_getdents64,
            fd.as_raw_fd() as libc::c_long,
            buf.as_mut_ptr() as *mut libc::c_void,
            buf.len() as libc::c_long,
        )
    };
    r as isize
}

/// The names one buffer reports, in record order. `None` when the records do
/// not stride the buffer - the failure half of the shape claim.
fn names_in(buf: &[u8]) -> Option<Vec<String>> {
    let mut names = Vec::new();
    let mut at = 0usize;
    while at < buf.len() {
        let reclen =
            unsafe { (buf[at + OFF_RECLEN..].as_ptr() as *const u16).read_unaligned() } as usize;
        if reclen == 0 || at + reclen > buf.len() {
            return None;
        }
        let name_at = at + OFF_NAME;
        let name_end = buf[name_at..at + reclen]
            .iter()
            .position(|b| *b == 0)
            .map(|n| name_at + n)
            .unwrap_or(at + reclen);
        let name = core::str::from_utf8(&buf[name_at..name_end]).ok()?;
        // `d_off` is the position the descriptor resumes from after this
        // record; it may not point inside the record being reported.
        let next = unsafe { (buf[at + OFF_OFF..].as_ptr() as *const u64).read_unaligned() };
        if next == 0 {
            return None;
        }
        names.push(name.to_string());
        at += reclen;
    }
    Some(names)
}

/// Create `n` empty files, `f000`…, in `dir`.
fn fill(dir: &Path, n: usize) -> std::io::Result<()> {
    std::fs::create_dir_all(dir)?;
    for i in 0..n {
        std::fs::File::create(dir.join(format!("f{i:04}")))?;
    }
    Ok(())
}

fn main() {
    let mut r = Report::new();
    let stamp = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_nanos())
        .unwrap_or(0);
    let root =
        std::env::temp_dir().join(format!("t-readdir-delete-{}-{stamp}", std::process::id()));

    // **The walk with a small buffer.** 300 names and 512 bytes: about a dozen
    // records per call, so the listing spans many calls and each unlink happens
    // between two of them.
    const COUNT: usize = 300;
    if let Err(e) = fill(&root, COUNT) {
        r.check(&format!("the test directory can be filled ({e})"), false);
        r.finish();
    }
    let fd = match open(&root, OFlags::RDONLY | OFlags::DIRECTORY, Mode::empty()) {
        Ok(fd) => fd,
        Err(e) => {
            r.check(
                &format!("the test directory opens for reading ({e})"),
                false,
            );
            r.finish();
        }
    };
    let mut buf = [0u8; 512];
    let mut seen: HashSet<String> = HashSet::new();
    let mut calls = 0usize;
    let mut broke = false;
    loop {
        let n = getdents64(fd.as_fd(), &mut buf);
        if n < 0 {
            broke = true;
            break;
        }
        if n == 0 {
            break;
        }
        calls += 1;
        let Some(names) = names_in(&buf[..n as usize]) else {
            broke = true;
            break;
        };
        // Unlink **every name this call reported**, before the next call -
        // exactly the caller the position has to serve. `.`/`..` name the
        // directory itself and are left alone.
        for name in &names {
            if name == "." || name == ".." {
                continue;
            }
            if std::fs::remove_file(root.join(name)).is_err() {
                broke = true;
            }
        }
        seen.extend(names);
        if broke {
            break;
        }
    }
    r.check(
        &format!("the walk takes several calls (buffer 512, {calls} calls)"),
        calls > 1,
    );
    // `.` and `..` are the filesystem's to keep: ext4 stores them in the
    // directory's first block, tmpfs synthesises neither. What every
    // filesystem owes is the names the caller created, each exactly once.
    let real = seen
        .iter()
        .filter(|name| *name != "." && *name != "..")
        .count();
    r.check(
        &format!("and it reports every name it started with, once ({real} of {COUNT})"),
        real == COUNT && !broke,
    );
    r.check(
        &format!(
            "so every file was unlinked and the directory can be removed ({} names seen)",
            seen.len()
        ),
        std::fs::remove_dir(&root).is_ok() && !root.exists(),
    );

    // **The standard library's reader**, which is the one `rustup` uses. A
    // 1200-file directory spans many `getdents64` calls at any buffer size;
    // `read_dir`/`remove_dir_all` unlink each entry as it iterates.
    let all = root.with_extension("all");
    let removed = fill(&all, 1200).and_then(|()| std::fs::remove_dir_all(&all));
    r.check(
        &format!("remove_dir_all empties a 1200-entry directory ({removed:?})"),
        removed.is_ok() && !all.exists(),
    );
    r.finish();
}
