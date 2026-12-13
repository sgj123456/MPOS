//! t-drm-events - the card's queued completion events have a ceiling, and a
//! commit that would pass it is refused before it moves a pixel.
//!
//! A `PAGE_FLIP_EVENT` commit queues a 32-byte `drm_event_vblank` on the card
//! fd until a reader drains it. The queue is kernel heap, so a client that
//! commits with the flag and never reads would otherwise grow it for as long
//! as it can commit. `DEFAULT_MAX_PENDING = 64` slots - queued events plus the
//! slots a commit holds between its request and its completion - bounds it;
//! the next request answers `ENOMEM`, Linux's failure mode for an event it
//! could not allocate, and nothing has moved.
//!
//! The program drains the card's queue first, makes 64 empty atomic commits
//! with `PAGE_FLIP_EVENT`, requires the 65th to be `ENOMEM`, then reads one
//! event and requires the 65th to be accepted - the slot is a live count, not
//! a latch. It drains what it queued before it exits, so later programs in the
//! lane start with an empty queue.

use mpos_user_tests::Report;

const NR_MODE_ATOMIC: u32 = 0xbc;
const PAGE_FLIP_EVENT: u32 = 0x1;
const EVENT_BYTES: usize = 32;
const MAX_EVENTS: usize = 64;

#[repr(C)]
#[derive(Default)]
struct ModeAtomic {
    flags: u32,
    count_objs: u32,
    objs_ptr: u64,
    count_props_ptr: u64,
    props_ptr: u64,
    prop_values_ptr: u64,
    reserved: u64,
    user_data: u64,
}

const _: () = assert!(core::mem::size_of::<ModeAtomic>() == 56);

const fn ioc_d(nr: u32, size: u32) -> u64 {
    ((3u64) << 30) | ((size as u64) << 16) | ((b'd' as u64) << 8) | (nr as u64)
}

fn last_errno() -> i32 {
    std::io::Error::last_os_error().raw_os_error().unwrap_or(0)
}

fn ioctl(fd: i32, request: u64, arg: *mut ModeAtomic) -> isize {
    let rc = unsafe { libc::syscall(libc::SYS_ioctl, fd as libc::c_long, request, arg) };
    if rc < 0 {
        -last_errno() as isize
    } else {
        rc as isize
    }
}

/// One empty atomic commit that asks for a completion event. Linux serves an
/// empty commit (measured on 7.2.11 with vkms), so this needs no framebuffer;
/// what it exercises is the event queue, not the pixel path.
fn commit_with_event(fd: i32, user_data: u64) -> Result<(), i32> {
    let mut arg = ModeAtomic {
        flags: PAGE_FLIP_EVENT,
        user_data,
        ..ModeAtomic::default()
    };
    let rc = ioctl(
        fd,
        ioc_d(NR_MODE_ATOMIC, core::mem::size_of::<ModeAtomic>() as u32),
        &mut arg,
    );
    if rc == 0 { Ok(()) } else { Err(-rc as i32) }
}

fn read_event(fd: i32) -> Result<usize, i32> {
    let mut bytes = [0u8; EVENT_BYTES];
    let rc = unsafe { libc::read(fd, bytes.as_mut_ptr() as *mut libc::c_void, EVENT_BYTES) };
    if rc < 0 {
        Err(last_errno())
    } else {
        Ok(rc as usize)
    }
}

/// Read until the card has no event left, bounded so a broken queue cannot
/// hold the program's budget.
fn drain(fd: i32) -> Option<usize> {
    let mut drained = 0;
    for _ in 0..(MAX_EVENTS * 4) {
        match read_event(fd) {
            Ok(0) => return Some(drained),
            Ok(n) if n == EVENT_BYTES => drained += 1,
            Ok(_) => return None,
            Err(_) => return None,
        }
    }
    None
}

fn main() {
    println!("t-drm-events");
    let mut r = Report::new();

    let fd = unsafe {
        libc::open(
            c"/dev/dri/card0".as_ptr() as *const libc::c_char,
            libc::O_RDWR,
        )
    };
    if fd < 0 {
        r.check(&format!("the card opens (errno {})", last_errno()), false);
        r.finish();
    }

    let start = drain(fd);
    r.check("the card's event queue drains to empty", start.is_some());

    let mut made = 0usize;
    for index in 0..MAX_EVENTS {
        match commit_with_event(fd, index as u64) {
            Ok(()) => made += 1,
            Err(_) => break,
        }
    }
    r.check(
        &format!("{MAX_EVENTS} event-bearing commits are accepted (made {made})"),
        made == MAX_EVENTS,
    );
    let refused = commit_with_event(fd, u64::MAX);
    r.check(
        &format!("the next is refused with ENOMEM ({refused:?})"),
        refused == Err(libc::ENOMEM),
    );
    let freed = read_event(fd);
    let retry = commit_with_event(fd, u64::MAX - 1);
    r.check(
        "one read frees a slot for the next commit",
        freed == Ok(EVENT_BYTES) && retry.is_ok(),
    );
    r.check("draining the queue empties it", drain(fd).is_some());

    let _ = unsafe { libc::close(fd) };
    r.finish();
}
