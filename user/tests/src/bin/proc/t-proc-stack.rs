//! `/proc/<pid>/stack` is the task's kernel-stack frames.
//!
//! Linux binds the file for every task a reader may inspect, `0400`, and prints
//! one `[<0>]` line per frame. This kernel keeps no kallsyms table, so each line
//! carries the frame address after `[<0>]` - Linux's own answer for a kernel
//! without symbols - and the frames are the words in the task's kernel stack
//! that fall inside the linker's text range (the same reading the aarch64 fault
//! report uses; a data word that points into code can appear as one frame,
//! which that report accepts too).
//!
//! The claims below are the file's *shape* and the two doors that decide who may
//! read it:
//!
//! * `/proc/self/stack` exists, is `0400`, and every line is `[<0>] 0x...`;
//! * it is not empty for a running process - the syscall path itself leaves
//!   return addresses on the task's kernel stack;
//! * a child blocked in a pipe read has a readable stack from its parent
//!   (same uid, `ptrace_may_access` allows it), and the child's own file is
//!   the same shape;
//! * a zombie's stack is gone (`ENOENT`), as is a reaped number's.

use mpos_user_tests::{Report, host_run};
use std::io::Read;
use std::os::unix::fs::PermissionsExt;

/// The state letter in `/proc/<pid>/stat` (field 3), or `None` when the file
/// cannot be read.
fn stat_state(pid: i32) -> Option<char> {
    let text = slurp(&format!("/proc/{pid}/stat"))?;
    let after = text.rsplit_once(')')?.1.trim_start();
    after.chars().next()
}

/// The whole content of `path`, or `None` when the open or read fails.
fn slurp(path: &str) -> Option<String> {
    let mut file = std::fs::File::open(path).ok()?;
    let mut text = String::new();
    file.read_to_string(&mut text).ok()?;
    Some(text)
}

/// Every non-empty line is one `[<0>] 0x...` frame.
fn shape_lines(text: &str) -> (usize, bool) {
    let mut count = 0;
    let mut ok = true;
    for line in text.lines() {
        if line.is_empty() {
            continue;
        }
        count += 1;
        let Some(rest) = line.strip_prefix("[<0>] 0x") else {
            ok = false;
            continue;
        };
        if rest.is_empty() || !rest.chars().all(|c| c.is_ascii_hexdigit()) {
            ok = false;
        }
    }
    (count, ok)
}

fn main() {
    let mut report = Report::new();
    // The host's own /proc/pid/stack prints symbols and has a different
    // permission model; this pin is the guest kernel's shape.
    if host_run() {
        report.finish();
    }
    let me = std::process::id();
    let path = format!("/proc/{me}/stack");
    let text = slurp(&path);
    report.check(
        &format!("/proc/self/stack exists and reads ({text:?})"),
        text.is_some(),
    );
    // Mode 0400: the file publishes kernel memory the process did not choose.
    let mode = std::fs::metadata(&path)
        .map(|m| m.permissions().mode() & 0o777)
        .unwrap_or(0);
    report.check(
        &format!("/proc/self/stack is 0400 (read {mode:#04o})"),
        mode == 0o400,
    );
    if let Some(text) = &text {
        let (count, shape) = shape_lines(text);
        report.check(
            &format!("every line is one [<0>] frame ({count} frame(s))"),
            count > 0 && shape,
        );
    }

    // A child parked on a pipe: the parent (same uid) may read its stack, and
    // the child's own stack is non-empty because its read is in flight.
    let mut fds = [0i32; 2];
    let piped = unsafe { libc::pipe(fds.as_mut_ptr()) } == 0;
    let child = if piped { unsafe { libc::fork() } } else { -1 };
    if child == 0 {
        // The child blocks in read(2) until the parent writes one byte.
        let mut byte = [0u8; 1];
        unsafe {
            libc::read(fds[0], byte.as_mut_ptr().cast(), 1);
            libc::_exit(0);
        }
    }
    if child > 0 {
        std::thread::sleep(std::time::Duration::from_millis(50));
        let child_text = slurp(&format!("/proc/{child}/stack"));
        let (count, shape) = child_text.as_deref().map(shape_lines).unwrap_or((0, false));
        report.check(
            &format!("a blocked child's stack reads through ptrace_may_access ({count} frame(s))"),
            count > 0 && shape,
        );
        unsafe {
            libc::write(fds[1], b"x".as_ptr().cast(), 1);
            let mut status = 0;
            libc::waitpid(child, &mut status, 0);
        }
    }
    if piped {
        unsafe {
            libc::close(fds[0]);
            libc::close(fds[1]);
        }
    }

    // A zombie has no stack of ours left to report; the read is ENOENT, not a
    // zero-filled file.
    let zombie = unsafe { libc::fork() };
    if zombie == 0 {
        unsafe { libc::_exit(0) };
    }
    if zombie > 0 {
        // Wait for the child to be a *zombie* the parent has not collected:
        // the file's answer for a live child is a stack, and for a reaped one
        // the directory is gone - only the unreaped death is the claim.
        let mut state = None;
        for _ in 0..100 {
            state = stat_state(zombie);
            if state == Some('Z') {
                break;
            }
            std::thread::sleep(std::time::Duration::from_millis(20));
        }
        let gone = slurp(&format!("/proc/{zombie}/stack")).is_none();
        report.check(
            &format!("a zombie's stack is gone (state {state:?}, ENOENT)"),
            state == Some('Z') && gone,
        );
        let mut status = 0;
        unsafe {
            libc::waitpid(zombie, &mut status, 0);
        }
    }

    report.finish();
}
