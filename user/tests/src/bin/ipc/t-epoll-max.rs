//! t-epoll-max - `/proc/sys/fs/epoll/max_user_watches` is the machine-wide
//! ceiling every interest list is charged against, and reaching it is
//! `ENOSPC` - not the per-list `MAX_WATCHES` answer.
//!
//! Each epoll instance has its own 1024-entry list, but many instances can
//! watch the same descriptors: a loop that creates epoll fds and registers a
//! thousand descriptors in each is what the machine-wide number bounds, and
//! every entry is a kernel-heap `Arc` plus scalars. Linux names the knob
//! `fs.epoll.max_user_watches` and answers `ENOSPC` at it; this kernel keeps
//! Linux's name and default shape, with a fixed 65 536 because its allocator
//! stops the machine on pressure instead of the OOM killer reclaiming.
//!
//! The program lowers the ceiling to three, registers three eventfds, requires
//! the fourth `ADD` to be `ENOSPC`, and then deletes one entry and requires the
//! fourth to be accepted - the count is a live count, not a latch. The original
//! value is restored in every path.

use mpos_user_tests::Report;

/// `struct epoll_event`: x86_64 packs it to twelve bytes, aarch64 does not.
#[cfg(target_arch = "x86_64")]
#[repr(C, packed)]
#[derive(Clone, Copy)]
struct EpollEvent {
    events: u32,
    data: u64,
}

#[cfg(not(target_arch = "x86_64"))]
#[repr(C)]
#[derive(Clone, Copy)]
struct EpollEvent {
    events: u32,
    data: u64,
}

const EPOLL_CTL_ADD: i32 = 1;
const EPOLL_CTL_DEL: i32 = 2;
const EPOLLIN: u32 = 1;
const MAX_FILE: &str = "/proc/sys/fs/epoll/max_user_watches";

fn last_errno() -> i32 {
    std::io::Error::last_os_error().raw_os_error().unwrap_or(0)
}

fn read_max() -> Option<usize> {
    std::fs::read_to_string(MAX_FILE).ok()?.trim().parse().ok()
}

fn write_max(count: usize) -> bool {
    std::fs::write(MAX_FILE, format!("{count}\n")).is_ok()
}

fn epoll_create1() -> Result<i32, i32> {
    let rc = unsafe { libc::syscall(libc::SYS_epoll_create1, 0 as libc::c_long) };
    if rc < 0 {
        Err(last_errno())
    } else {
        Ok(rc as i32)
    }
}

fn eventfd() -> Result<i32, i32> {
    let rc = unsafe { libc::syscall(libc::SYS_eventfd2, 0 as libc::c_long, 0 as libc::c_long) };
    if rc < 0 {
        Err(last_errno())
    } else {
        Ok(rc as i32)
    }
}

fn add(epfd: i32, fd: i32, events: u32) -> Result<(), i32> {
    let event = EpollEvent {
        events,
        data: fd as u64,
    };
    let rc = unsafe {
        libc::syscall(
            libc::SYS_epoll_ctl,
            epfd as libc::c_long,
            EPOLL_CTL_ADD as libc::c_long,
            fd as libc::c_long,
            &event as *const EpollEvent as libc::c_long,
        )
    };
    if rc < 0 { Err(last_errno()) } else { Ok(()) }
}

fn del(epfd: i32, fd: i32) -> Result<(), i32> {
    let rc = unsafe {
        libc::syscall(
            libc::SYS_epoll_ctl,
            epfd as libc::c_long,
            EPOLL_CTL_DEL as libc::c_long,
            fd as libc::c_long,
            0 as libc::c_long,
        )
    };
    if rc < 0 { Err(last_errno()) } else { Ok(()) }
}

fn main() {
    println!("t-epoll-max");
    let mut r = Report::new();

    let original = read_max();
    r.check(
        "epoll max_user_watches reports a decimal ceiling",
        original.is_some_and(|count| count > 0),
    );
    let Some(original) = original else {
        r.finish();
    };

    // Three is above every watch this fresh boot has on its interest lists:
    // the machine's own services use no epoll, and a program that runs before
    // this one has had its descriptors closed (and its instances dropped).
    let lowered = write_max(3);
    r.check("epoll max_user_watches can be lowered", lowered);
    if !lowered {
        r.finish();
    }

    let epfd = epoll_create1();
    r.check("an epoll instance is made", epfd.is_ok());
    let Ok(epfd) = epfd else {
        let _ = write_max(original);
        r.finish();
    };
    let mut fds = [0i32; 4];
    let mut made = true;
    for slot in fds.iter_mut() {
        match eventfd() {
            Ok(fd) => *slot = fd,
            Err(_) => made = false,
        }
    }
    r.check("four eventfds are made", made);

    let mut added = [false; 3];
    for (index, fd) in fds.iter().take(3).enumerate() {
        added[index] = add(epfd, *fd, EPOLLIN).is_ok();
    }
    r.check(
        "three watches below the ceiling are accepted",
        added.iter().all(|ok| *ok),
    );
    let fourth = add(epfd, fds[3], EPOLLIN);
    r.check(
        &format!("the next ADD is refused with ENOSPC ({fourth:?})"),
        fourth == Err(libc::ENOSPC),
    );
    r.check(
        "a DEL releases its place for the next ADD",
        del(epfd, fds[0]).is_ok() && add(epfd, fds[3], EPOLLIN).is_ok(),
    );

    for fd in fds {
        let _ = unsafe { libc::close(fd) };
    }
    let _ = unsafe { libc::close(epfd) };
    let restored = write_max(original);
    r.check("the original max_user_watches is restored", restored);

    r.finish();
}
