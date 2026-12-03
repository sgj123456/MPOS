//! t-usb - the USB keyboard is an evdev keyboard.
//!
//! The PS/2 keyboard's pin (`t-evdev`) asks the same questions of a node the
//! bus published; this asks them of a node a *controller* published, because a
//! board with no i8042 has its only keyboard behind xHCI. What is claimed is
//! the userspace-visible result, not the driver's internals: a node exists,
//! calls itself the USB HID keyboard, reports the USB bus type, carries the
//! `EV_KEY` set libinput reads, and answers `EVIOCGABS` with `EINVAL` like every
//! keyboard - which is what tells a reader this is a keyboard and not a pointer.
//!
//! # Which machines can run it
//!
//! Only a machine whose bus carries an xHCI controller with a keyboard on it.
//! The gate's x86 machine attaches `qemu-xhci` + `usb-kbd` for exactly this
//! (`xtask/src/qemu.rs`), so the default sweep runs it there; on a machine with
//! no such controller the program says so and makes no claim, which is the
//! second machine's shape (its `gaps` names it).
//!
//! A keypress cannot be claimed here: a sweep presses nothing, and the report
//! path is pinned by the host tests over the boot report's decode
//! (`crates/usb/src/lib.rs`). The end-to-end press is measured with QEMU's
//! monitor `sendkey` in the one-off experiment §15.51 records.

use std::ffi::c_void;
use std::os::fd::AsRawFd;

use mpos_user_tests::{Report, host_run};
use rustix::fs::{CWD, Mode, OFlags, openat};

/// `EVIOCGNAME(len)` - the device's own name.
const fn eviocgname(len: usize) -> u32 {
    (2 << 30) | ((len as u32) << 16) | (0x45 << 8) | 0x06
}
/// `EVIOCGID` - `struct input_id`.
const EVIOCGID: u32 = 0x8008_4502;
/// `EVIOCGBIT(0, len)` - the event-type bitmap.
const fn eviocgbit0(len: usize) -> u32 {
    (2 << 30) | ((len as u32) << 16) | (0x45 << 8) | 0x20
}
/// `EVIOCGBIT(EV_KEY, len)` - the key bitmap.
const fn eviocgbit_key(len: usize) -> u32 {
    (2 << 30) | ((len as u32) << 16) | (0x45 << 8) | (0x20 + 1)
}
/// `EVIOCGABS(axis)` - a keyboard has none, so this must answer `EINVAL`.
const EVIOCGABS_X: u32 = 0x8018_4540;

const BUS_USB: u16 = 0x03;
const EINVAL: i32 = 22;

fn ioctl(fd: i32, request: u32, arg: *mut u8) -> i64 {
    // SAFETY: the caller passes a buffer the named request fills.
    unsafe {
        libc::syscall(
            libc::SYS_ioctl,
            fd,
            request as libc::c_ulong,
            arg as *mut c_void,
        )
    }
}

/// The name an event node reports, or `None` when it does not open.
fn name_of(index: usize) -> Option<Vec<u8>> {
    let path = format!("/dev/input/event{index}");
    let node = openat(CWD, path.as_str(), OFlags::RDONLY, Mode::empty()).ok()?;
    let mut name = [0u8; 128];
    let rc = ioctl(node.as_raw_fd(), eviocgname(name.len()), name.as_mut_ptr());
    if rc < 0 {
        return None;
    }
    Some(name.to_vec())
}

fn main() {
    let mut r = Report::new();

    let mut found = None;
    for index in 0..8usize {
        let Some(name) = name_of(index) else { continue };
        let end = name
            .iter()
            .position(|byte| *byte == 0)
            .unwrap_or(name.len());
        if name[..end].starts_with(b"USB HID keyboard") {
            found = Some(index);
            break;
        }
    }

    let Some(index) = found else {
        // A machine with no USB controller at all is a skip with its reason;
        // a machine that carries one and published nothing is a failure.
        r.check(
            "a machine with no USB keyboard forgives the absent node",
            host_run(),
        );
        r.finish();
    };

    let path = format!("/dev/input/event{index}");
    let node = match openat(CWD, path.as_str(), OFlags::RDONLY, Mode::empty()) {
        Ok(fd) => fd,
        Err(e) => {
            r.check(&format!("the USB keyboard node reopens ({e:?})"), false);
            r.finish();
        }
    };
    r.check(
        &format!("a USB HID keyboard is published (event{index})"),
        true,
    );

    let mut id = [0u8; 8];
    let rc = ioctl(node.as_raw_fd(), EVIOCGID, id.as_mut_ptr());
    r.check("EVIOCGID answers", rc == 0);
    let bus = u16::from_le_bytes([id[0], id[1]]);
    r.check("the node reports the USB bus type", bus == BUS_USB);

    let mut types = [0u8; 8];
    let rc = ioctl(
        node.as_raw_fd(),
        eviocgbit0(types.len()),
        types.as_mut_ptr(),
    );
    r.check("EVIOCGBIT(0) answers", rc >= 0);
    r.check(
        "the node carries EV_KEY",
        !types.is_empty() && types[0] & 0b10 != 0,
    );

    let mut keys = [0u8; 96];
    let rc = ioctl(
        node.as_raw_fd(),
        eviocgbit_key(keys.len()),
        keys.as_mut_ptr(),
    );
    r.check("EVIOCGBIT(EV_KEY) answers", rc >= 0);
    r.check(
        "the key set is not empty",
        keys.iter().any(|byte| *byte != 0),
    );

    let mut abs = [0u8; 24];
    let rc = ioctl(node.as_raw_fd(), EVIOCGABS_X, abs.as_mut_ptr());
    r.check(
        "EVIOCGABS on a keyboard axis is EINVAL",
        rc == -1 && std::io::Error::last_os_error().raw_os_error() == Some(EINVAL),
    );

    r.finish();
}
