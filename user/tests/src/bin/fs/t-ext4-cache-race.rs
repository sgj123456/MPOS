//! t-ext4-cache-race - a filesystem copy must not fault on the caller's pages
//! while it holds the cache lock.
//!
//! `read(2)` hands the caller's buffer to the filesystem as a raw slice. The
//! ext4 read then copies the block out **under its cache lock**, and
//! `buffer_ok` only checked that the mapping *permits* the access - a lazy
//! page is still absent, so the store faults. The fault path
//! (`claim_object_page`) takes the scheduler's task-table lock, and a
//! `with_table` closure on another core that enters ext4 takes the cache lock:
//! cache → table against table → cache, a machine-wide deadlock. Measured on a
//! four-core one-test boot: eight threads creating, writing, reading, renaming
//! and removing files on a mounted ext4 fixture hung the guest 2 of 3 runs
//! (serial stopped at `abba: mounted`); `docs/notes/` §3.124 records the
//! gdbstub reading of both sides.
//!
//! The fix is at the syscall boundary: `uaccess::fault_in` touches one byte per
//! page (writing the same byte back for a kernel write, so a private page's
//! copy-on-write break happens too) before the filesystem runs, outside every
//! lock. `read`/`write`, `pread`/`pwrite` and `readv`/`writev` do it; the same
//! stress with it completed three of three runs.
//!
//! # The program
//!
//! The shared ext4 fixture (`/dev-sda-fs.img`, laid by `xtask`) is copied onto
//! `/dev/sda` and mounted. Eight threads then round-trip their own files, and
//! the **read** goes through `std::fs::read`: its `Vec` is sized with
//! `with_capacity` and never zeroed, so its pages are not resident - exactly
//! the caller whose copy faults under the cache.
//!
//! One-core lanes serialise the two sides away, so this is a regression claim
//! there and a race only under `MPOS_CPUS=4`, the machine the deadlock was
//! measured on; the hang itself is the failure signal.

use mpos_user_tests::{Report, host_run, lay_ext4_fixture};
use rustix::mount::{MountFlags, UnmountFlags, mount, unmount};

/// The fixture in this boot's payload, the device it is copied to, and this
/// program's own mount point (the fixture's other users in the same lane have
/// theirs).
const SRC: &str = "/dev-sda-fs.img";
const DISK: &str = "/dev/sda";
const MNT: &str = "/mnt/ext4cache";
/// Threads placing and reading files at once.
const THREADS: usize = 8;
/// Round trips per thread.
const FILES: usize = 48;
/// Bytes per file: sixteen 4 KiB blocks.
const BODY: usize = 64 * 1024;

fn main() {
    if host_run() {
        println!("t-ext4-cache-race: host run, no /dev/sda and no mount");
        return;
    }
    let mut r = Report::new();

    let laid = lay_ext4_fixture(SRC, DISK);
    r.check(
        &format!("the ext4 fixture is laid on {DISK} ({laid:?})"),
        laid.is_ok_and(|bytes| bytes > 0),
    );
    std::fs::create_dir_all(MNT).ok();
    let _ = unmount(MNT, UnmountFlags::empty());
    let mounted = mount(DISK, MNT, "ext4", MountFlags::empty(), None).is_ok();
    r.check("mount -t ext4 /dev/sda succeeds", mounted);
    if !mounted {
        r.finish();
    }

    let mut threads = Vec::new();
    for t in 0..THREADS {
        threads.push(std::thread::spawn(move || {
            let dir = format!("{MNT}/thread{t}");
            std::fs::create_dir_all(&dir).map_err(|e| e.to_string())?;
            let mut done = 0usize;
            for i in 0..FILES {
                let path = format!("{dir}/file{i}");
                let mut body = vec![(t * 31 + i) as u8; BODY];
                body[0] = i as u8;
                std::fs::write(&path, &body).map_err(|e| format!("write {path}: {e}"))?;
                // **A fresh, never-touched mapping**: every round's buffer has
                // absent page-table entries, so the ext4 copy-out stores into
                // pages that are not resident every time - the shape that
                // faults under the cache lock. (A heap `Vec` reuses pages the
                // allocator has already touched, which is why the first draft
                // could go a whole run without faulting.)
                let map = unsafe {
                    libc::mmap(
                        std::ptr::null_mut(),
                        BODY,
                        libc::PROT_READ | libc::PROT_WRITE,
                        libc::MAP_PRIVATE | libc::MAP_ANONYMOUS,
                        -1,
                        0,
                    )
                };
                if map == libc::MAP_FAILED {
                    return Err(format!(
                        "mmap for {path}: {}",
                        std::io::Error::last_os_error()
                    ));
                }
                use std::os::fd::AsRawFd;
                let file = std::fs::File::open(&path).map_err(|e| format!("open {path}: {e}"))?;
                let n = unsafe { libc::read(file.as_raw_fd(), map, BODY) };
                drop(file);
                let same = n as usize == BODY
                    && unsafe { core::slice::from_raw_parts(map as *const u8, BODY) == &body[..] };
                unsafe {
                    libc::munmap(map, BODY);
                }
                if !same {
                    return Err(format!("{path} read back {n} bytes of its own"));
                }
                let renamed = format!("{dir}/moved{i}");
                std::fs::rename(&path, &renamed).map_err(|e| format!("rename {path}: {e}"))?;
                std::fs::remove_file(&renamed).map_err(|e| format!("remove {renamed}: {e}"))?;
                done += 1;
            }
            Ok::<usize, String>(done)
        }));
    }

    let mut done = 0usize;
    let mut first_error: Option<String> = None;
    for (t, thread) in threads.into_iter().enumerate() {
        match thread.join() {
            Ok(Ok(n)) => done += n,
            Ok(Err(e)) => first_error = first_error.or(Some(format!("thread {t}: {e}"))),
            Err(_) => first_error = first_error.or(Some(format!("thread {t} panicked"))),
        }
    }
    r.check(
        &format!(
            "every parallel ext4 round trip survived ({} of {})",
            done,
            THREADS * FILES
        ),
        first_error.is_none() && done == THREADS * FILES,
    );
    if let Some(e) = first_error {
        println!("  first failure: {e}");
    }

    let _ = unmount(MNT, UnmountFlags::empty());
    r.finish();
}
