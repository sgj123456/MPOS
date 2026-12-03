//! t-fbcon - the firmware's screen is a text console, painted in place.
//!
//! `t-fbdev` asks whether `/dev/fb0` exists and lets a program read and write
//! pixels. This program asks the other half: on a board whose *only* display is
//! the one the firmware set up, does the kernel's console actually paint its
//! text into that block? A driver that publishes the node and never draws is a
//! framebuffer device, not a console - and the pixels are the only witness.
//!
//! What it checks, in order:
//!
//! 1. the screen's own identity says whose it is (`FBIOGET_FSCREENINFO`'s
//!    `id`), so the program can tell a firmware block from the card's scanout
//!    and say "not this machine" instead of failing on a picture it must not
//!    own;
//! 2. `FBIOGET_VSCREENINFO` sizes it, 32 bits per pixel;
//! 3. the first text row holds at least two colours - the paper and some ink -
//!    which is what "the console is drawing here" means. The boot log is
//!    replayed onto the console before userland starts, so a painted screen has
//!    text in row 0 by the time this runs; a screen nobody painted is one flat
//!    colour.
//!
//! # Which machines can run it
//!
//! Only a machine whose firmware left a linear framebuffer: the gate's x86
//! machine has a virtio-gpu card instead, so this program lives in the
//! `firmware-fb` group and runs on a boot driven with `-device VGA`
//! (`docs/notes/` §15.49). On the card's machine it finds a scanout named
//! `virtio-gpu` and says so - a skip with a reason, not a pass.
//!
//! The doors are `t-fbdev`'s: `rustix::fs::openat` and `rustix::io::pread`.

use mpos_user_tests::{Report, host_run};
use rustix::fs::{CWD, Mode, OFlags, openat};
use std::os::fd::AsRawFd;

use rustix::io::pread;

/// `FBIOGET_FSCREENINFO` - `struct fb_fix_screeninfo`, whose first sixteen
/// bytes are the driver's `id`.
const FBIOGET_FSCREENINFO: u32 = 0x4602;
/// `FBIOGET_VSCREENINFO` - `struct fb_var_screeninfo`.
const FBIOGET_VSCREENINFO: u32 = 0x4600;

fn ioctl(fd: i32, request: u32, arg: *mut u8) -> i64 {
    // SAFETY: the caller passes a buffer it owns, of the size the named request
    // writes (`fb_fix_screeninfo` is 80 bytes, `fb_var_screeninfo` 160).
    unsafe {
        libc::syscall(
            libc::SYS_ioctl,
            fd,
            request as libc::c_ulong,
            arg as *mut libc::c_void,
        )
    }
}

fn main() {
    let mut r = Report::new();

    let node = match openat(CWD, "/dev/fb0", OFlags::RDONLY, Mode::empty()) {
        Ok(fd) => fd,
        Err(e) => {
            r.check(
                "a machine with no screen forgives the absent node",
                host_run() || e == rustix::io::Errno::NOENT,
            );
            r.finish();
        }
    };

    let mut fix = [0u8; 80];
    let rc = ioctl(node.as_raw_fd(), FBIOGET_FSCREENINFO, fix.as_mut_ptr());
    r.check("FBIOGET_FSCREENINFO names the screen", rc == 0);
    let id = &fix[..16];
    let firmware = id.starts_with(b"efi-fb");
    if !firmware {
        // The card's scanout: a different machine's screen. Say which one was
        // found rather than painting an opinion over a picture this program did
        // not make.
        println!(
            "note: this machine's screen is {}, not the firmware's; nothing to check",
            String::from_utf8_lossy(id).trim_end_matches('\0')
        );
        r.finish();
    }

    let mut var = [0u8; 160];
    let rc = ioctl(node.as_raw_fd(), FBIOGET_VSCREENINFO, var.as_mut_ptr());
    r.check("FBIOGET_VSCREENINFO sizes the screen", rc == 0);
    let xres = u32::from_ne_bytes([var[0], var[1], var[2], var[3]]);
    let yres = u32::from_ne_bytes([var[4], var[5], var[6], var[7]]);
    let bpp = u32::from_ne_bytes([var[24], var[25], var[26], var[27]]);
    r.check("the screen is a real one", xres >= 320 && yres >= 200);
    r.check("the pixels are 32 bits each", bpp == 32);

    // One text row of pixels is 16 scanlines. Read the first one and count the
    // colours in it: the console's paper is one value everywhere, and every
    // glyph pixel is another. A painted screen therefore has more than one.
    let row_bytes = (xres as usize) * 4 * 16;
    let mut pixels = vec![0u8; row_bytes];
    let got = pread(&node, &mut pixels[..], 0).unwrap_or(0);
    r.check("the first text row can be read back", got == row_bytes);

    let mut counts: std::collections::HashMap<u32, usize> = std::collections::HashMap::new();
    for px in pixels.as_chunks::<4>().0 {
        *counts
            .entry(u32::from_ne_bytes([px[0], px[1], px[2], px[3]]))
            .or_default() += 1;
    }
    let ink = counts.len();
    let paper = counts.values().copied().max().unwrap_or(0);
    r.check(
        &format!("the console's text is in the block ({ink} colours in the first row)"),
        ink >= 2,
    );
    r.check(
        "and the paper still dominates it",
        paper > row_bytes / 4 / 2,
    );

    r.finish();
}
