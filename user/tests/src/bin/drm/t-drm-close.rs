//! t-drm-close - a closed card description gives its GEM handles back.
//!
//! Linux's `drm_file_free` runs `drm_gem_release` for every object the closing
//! `struct drm_file` holds, and this card did not: a program that opened
//! `/dev/dri/card0`, made a resource and closed the descriptor left the handle
//! in the card's table for the rest of the boot. The card has 64 handle slots
//! (`MAX_HANDLES`) and a `RESOURCE_CREATE` allocates all of its pages up front,
//! so the leak is two faults in one - guest frames the machine never gets back,
//! and, once the slots are full, a card that answers `ENOSPC` to every later
//! create for as long as the machine lives.
//!
//! This program opens the card, creates one resource per round and closes it,
//! more rounds than the table has slots. Every round must be served: a card
//! that appends instead of releasing refuses at `MAX_HANDLES`, which is the
//! measurement - `made 64 of 96`, `last -28` - while the fixed kernel answers
//! every round with handle 1, because the one freed slot is also the first.
//!
//! A 3D card exercises the context half too (every resource create on a virgl
//! card makes the description's context implicitly), but its table is not
//! user-visible - that wiring is `drivers::drm::kunit`'s
//! `a_closed_description_leaves_no_context` on the test kernel.

use std::ffi::c_void;
use std::os::fd::AsRawFd;

use mpos_user_tests::{Report, host_run};
use rustix::fs::{CWD, Mode, OFlags, openat};

/// `DRM_IOCTL_BASE` is `'d'` (0x64), and the command number sits at bits 8..15
/// of the request word - `t-drm` explains why this kernel accepts this spelling
/// as well as the one a real libdrm builds.
const fn ioc_d(nr: u32, size: u32) -> u64 {
    (3u64 << 30) | ((size as u64) << 16) | ((b'd' as u64) << 8) | (nr as u64)
}

/// `DRM_COMMAND_BASE` is 0x40 and the family runs from 1.
const NR_RESOURCE_CREATE: u32 = 0x44;

/// The card's handle table is `MAX_HANDLES` (64) wide; a few more rounds than
/// that make "the closed slot came back" a claim about the table and not a
/// coincidence of small numbers.
const ROUNDS: usize = 96;

/// One resource's bytes. Small enough that 96 rounds are cheap, large enough
/// that the device path is the real one - the size is the caller's field and
/// the pages are allocated before the create is sent.
const SIZE: u32 = 64 * 1024;

fn u32_at(bytes: &[u8], off: usize) -> u32 {
    u32::from_ne_bytes(bytes[off..off + 4].try_into().unwrap())
}

fn put_u32(bytes: &mut [u8], off: usize, value: u32) {
    bytes[off..off + 4].copy_from_slice(&value.to_ne_bytes());
}

unsafe fn ioctl(fd: i32, request: u64, arg: *mut c_void) -> isize {
    unsafe { libc::syscall(libc::SYS_ioctl, fd as libc::c_long, request, arg) as isize }
}

/// `RESOURCE_CREATE`, answering the ioctl's result and the handle it wrote.
///
/// `struct drm_virtgpu_resource_create`: target@0, format@4, bind@8, width@12,
/// height@16, depth@20, array_size@24, last_level@28, nr_samples@32,
/// flags@36, bo_handle@40, res_handle@44, size@48, stride@52.
fn create_resource(fd: i32) -> (isize, u32) {
    let mut request = [0u8; 56];
    put_u32(&mut request, 0, 2); // the 2D target, which both cards serve
    put_u32(&mut request, 4, 1); // VIRTIO_GPU_FORMAT_B8G8R8A8_UNORM
    put_u32(&mut request, 8, 2); // bind: scanout
    put_u32(&mut request, 12, 64);
    put_u32(&mut request, 16, 64);
    put_u32(&mut request, 20, 1);
    put_u32(&mut request, 24, 1);
    put_u32(&mut request, 28, 1);
    put_u32(&mut request, 32, 1);
    put_u32(&mut request, 48, SIZE);
    let got = unsafe {
        ioctl(
            fd,
            ioc_d(NR_RESOURCE_CREATE, 56),
            request.as_mut_ptr() as *mut c_void,
        )
    };
    (got, u32_at(&request, 40))
}

fn main() {
    println!("t-drm-close");
    let mut r = Report::new();

    // A host's card is a different driver with different table rules; this
    // program's claim is this kernel's close path, so a hosted run says so and
    // makes no claim (t-virtgpu's rule for the same reason).
    if host_run() {
        println!(
            "note: not made on a host - the claim is this kernel's drm_gem_release on card close, \
             and a host card is a different device"
        );
        r.finish();
    }

    let mut made = 0usize;
    let mut last = 0isize;
    let mut handles = Vec::new();
    for _ in 0..ROUNDS {
        let card = match openat(CWD, "/dev/dri/card0", OFlags::RDWR, Mode::empty()) {
            Ok(card) => card,
            Err(error) => {
                last = -(error.raw_os_error() as isize);
                break;
            }
        };
        let (got, handle) = create_resource(card.as_raw_fd());
        if got != 0 || handle == 0 {
            // `syscall` answers -1 and leaves the reason in errno.
            last = -(std::io::Error::last_os_error().raw_os_error().unwrap_or(0) as isize);
            break;
        }
        made += 1;
        handles.push(handle);
        // `card` drops here: close(2), which is the hook under test.
    }

    r.check(
        &format!(
            "every closed description gives its handle back (made {made} of {ROUNDS}, last \
             {last})"
        ),
        made == ROUNDS,
    );
    r.check(
        &format!("the freed slot is the one the next create takes (handles {handles:?})"),
        made == ROUNDS && handles.iter().all(|&handle| handle == 1),
    );

    r.finish();
}
