//! t-maps-self - reading `/proc/<pid>/maps` never ends the machine.
//!
//! Measured, on the guest: a plain `grep ... /proc/613/maps` panicked the kernel
//! with "a task switch was asked for inside a `with_table` closure"
//! (`src/sched/runtime/task.rs`, `docs/notes/` §6.181). The reader formatted each
//! line from inside the address space's own lock, and one of those formatting
//! steps - `MappedObject::name_is_gone`, which asks a file mapping's filesystem
//! whether the link count is gone - reaches the block layer and **parks** on a
//! cache miss (`docs/notes/` §10.5). A program could therefore kill the kernel
//! by reading `maps`.
//!
//! The fix copies each VMA's fields out from under the lock (`sched::vma_copy`)
//! and asks the object its questions afterwards. This program is the action that
//! used to kill the machine: it maps a file, then reads its own `maps` twice.
//!
//! The claim is the survival plus the line: a file-backed private mapping must
//! appear by name, which only happens if the reader walked the table and asked
//! the object's identity - i.e. the whole path ran.

use mpos_user_tests::Report;

fn main() {
    let mut report = Report::new();

    let path = std::env::var("MPOS_TEST_DIR").unwrap_or_else(|_| "/tmp".into());
    let file = format!("{path}/t-maps-self-{}.bin", std::process::id());
    let made = std::fs::write(&file, vec![0x5a_u8; 3 * 4096]);
    report.check("a file is written to map", made.is_ok());

    let mapped = made.is_ok().then(|| {
        let f = std::fs::File::open(&file).expect("open");
        unsafe {
            let at = libc::mmap(
                std::ptr::null_mut(),
                3 * 4096,
                libc::PROT_READ,
                libc::MAP_PRIVATE,
                std::os::fd::AsRawFd::as_raw_fd(&f),
                0,
            );
            assert!(at != libc::MAP_FAILED);
            at
        }
    });

    // Reading pages makes the mapping resident, and reading `maps` asks the
    // object behind it the question that used to run under the lock.
    for round in 0..2 {
        let body = std::fs::read_to_string("/proc/self/maps");
        match body {
            Ok(text) => {
                report.check(
                    &format!("the machine survives reading its own maps (round {round})"),
                    !text.is_empty(),
                );
                report.check(
                    &format!("and the file mapping has a line naming it (round {round})"),
                    text.lines()
                        .any(|line| line.contains(&file) && line.contains(" /")),
                );
            }
            Err(error) => {
                report.check(
                    &format!("the machine survives reading its own maps (round {round})"),
                    false,
                );
                report.check(
                    &format!("and the file mapping has a line naming it (round {round})"),
                    error.kind() == std::io::ErrorKind::NotFound,
                );
            }
        }
    }

    if let Some(at) = mapped {
        unsafe {
            libc::munmap(at, 3 * 4096);
        }
    }
    std::fs::remove_file(&file).ok();

    report.finish();
}
