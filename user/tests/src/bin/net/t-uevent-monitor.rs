//! t-uevent-monitor - the socket libudev's monitor opens, one step at a time.
//!
//! weston on this machine printed `udev: failed to bind the udev monitor` and
//! then could not create an input device at all, which is what weston calls
//! `udev_monitor_enable_receiving` failing. That call is a short sequence and a
//! caller cannot tell which step refused it, so this test performs the same
//! sequence with the same arguments and reports each step's own answer:
//! `socket(AF_NETLINK, SOCK_RAW|SOCK_CLOEXEC, NETLINK_KOBJECT_UEVENT)`,
//! `setsockopt(SO_PASSCRED)`, `bind` with `nl_groups = 1`, and `getsockname`
//! read back - which is what libudev reads to learn its own port id.
//!
//! Passing it means the guest can open the monitor at all. It is the first
//! claim of a monitor, not the whole of one: delivery is `t-uevent`'s subject.

use libc::{AF_NETLINK, SOCK_CLOEXEC, SOCK_RAW, SOL_SOCKET, c_int, c_void, sockaddr, socklen_t};
use mpos_user_tests::Report;

/// `NETLINK_KOBJECT_UEVENT`.
const NETLINK_KOBJECT_UEVENT: c_int = 15;
/// The BPF program libudev attaches when a monitor asks for one subsystem -
/// `struct sock_filter`/`struct sock_fprog` from `linux/filter.h`.
const SO_ATTACH_FILTER: c_int = 26;

#[repr(C)]
struct SockFilter {
    code: u16,
    jt: u8,
    jf: u8,
    k: u32,
}

#[repr(C)]
struct SockFprog {
    len: u16,
    filter: *const SockFilter,
}

/// `SO_PASSCRED` - libudev asks for it so a message carries the sender's
/// credentials.
const SO_PASSCRED: c_int = 16;

#[repr(C)]
struct SockaddrNl {
    nl_family: u16,
    nl_pad: u16,
    nl_pid: u32,
    nl_groups: u32,
}

fn main() {
    println!("t-uevent-monitor");
    let mut r = Report::new();

    let fd = unsafe { libc::socket(AF_NETLINK, SOCK_RAW | SOCK_CLOEXEC, NETLINK_KOBJECT_UEVENT) };
    let opened = fd >= 0;
    let errno = if opened { 0 } else { errno_now() };
    println!("  socket(AF_NETLINK, SOCK_RAW, KOBJECT_UEVENT) = {fd} errno={errno}");
    r.check("a kobject netlink socket opens with SOCK_RAW", opened);

    // libudev asks for `SOCK_RAW|SOCK_CLOEXEC|SOCK_NONBLOCK` and then raises its
    // receive buffer, so the two calls a caller can get wrong are exercised too:
    // a `socket` that refused the non-blocking flag, or a `setsockopt` that
    // refused the buffer, is what would make `udev_monitor_enable_receiving`
    // fail with a message about binding.
    let nonblock = unsafe {
        libc::socket(
            AF_NETLINK,
            SOCK_RAW | SOCK_CLOEXEC | 0o4000, // SOCK_NONBLOCK
            NETLINK_KOBJECT_UEVENT,
        )
    };
    let e = if nonblock >= 0 { 0 } else { errno_now() };
    println!("  socket(..., SOCK_RAW|SOCK_CLOEXEC|SOCK_NONBLOCK) = {nonblock} errno={e}");
    r.check(
        "the non-blocking flag is accepted on a kobject socket",
        nonblock >= 0,
    );
    if nonblock >= 0 {
        let big: c_int = 128 * 1024 * 1024;
        let rc = unsafe {
            libc::setsockopt(
                nonblock,
                SOL_SOCKET,
                libc::SO_RCVBUF,
                &big as *const c_int as *const c_void,
                4,
            )
        };
        let e = if rc == 0 { 0 } else { errno_now() };
        println!("  setsockopt(SO_RCVBUF, 128 MiB) = {rc} errno={e}");
        // A kernel may clamp and still answer 0; either is a served call, so the
        // claim is only that it is not refused - which is all libudev needs.
        r.check("the receive buffer request is not refused", rc == 0);
        unsafe { libc::close(nonblock) };
    }

    if opened {
        let one: c_int = 1;
        let rc = unsafe {
            libc::setsockopt(
                fd,
                SOL_SOCKET,
                SO_PASSCRED,
                &one as *const c_int as *const c_void,
                4,
            )
        };
        let e = if rc == 0 { 0 } else { errno_now() };
        println!("  setsockopt(SO_PASSCRED) = {rc} errno={e}");
        r.check("the monitor may ask for the sender's credentials", rc == 0);

        let addr = SockaddrNl {
            nl_family: AF_NETLINK as u16,
            nl_pad: 0,
            nl_pid: 0,
            nl_groups: 1,
        };
        let rc = unsafe {
            libc::bind(
                fd,
                &addr as *const SockaddrNl as *const sockaddr,
                core::mem::size_of::<SockaddrNl>() as socklen_t,
            )
        };
        let e = if rc == 0 { 0 } else { errno_now() };
        println!("  bind(nl_pid=0, nl_groups=1) = {rc} errno={e}");
        r.check("the monitor binds to the kernel event group", rc == 0);

        // libudev attaches the monitor's subsystem filter as a kernel BPF
        // program before it binds; a refusal reads as "failed to bind the udev
        // monitor" and costs a compositor every input device (`docs/notes/`
        // §3.123). One instruction: return "accept everything".
        let prog = [SockFilter {
            code: 0x06,
            jt: 0,
            jf: 0,
            k: 0xffff_ffff,
        }];
        let fprog = SockFprog {
            len: 1,
            filter: prog.as_ptr(),
        };
        let rc = unsafe {
            libc::setsockopt(
                fd,
                libc::SOL_SOCKET,
                SO_ATTACH_FILTER,
                &fprog as *const SockFprog as *const libc::c_void,
                core::mem::size_of::<SockFprog>() as socklen_t,
            )
        };
        let e = if rc == 0 { 0 } else { errno_now() };
        println!("  setsockopt(SO_ATTACH_FILTER) = {rc} errno={e}");
        r.check("the monitor may attach its subsystem filter", rc == 0);

        let mut got = SockaddrNl {
            nl_family: 0,
            nl_pad: 0,
            nl_pid: 0,
            nl_groups: 0,
        };
        let mut len = core::mem::size_of::<SockaddrNl>() as socklen_t;
        let rc = unsafe {
            libc::getsockname(fd, &mut got as *mut SockaddrNl as *mut sockaddr, &mut len)
        };
        let e = if rc == 0 { 0 } else { errno_now() };
        println!(
            "  getsockname() = {rc} errno={e} len={len} family={} pid={} groups={}",
            got.nl_family, got.nl_pid, got.nl_groups
        );
        r.check(
            "the port id libudev reads back is a real one",
            rc == 0 && got.nl_pid != 0,
        );
        r.check(
            "the group mask it reads back is the one it joined",
            got.nl_groups & 1 == 1,
        );

        unsafe { libc::close(fd) };
    }

    r.finish();
}

fn errno_now() -> i32 {
    std::io::Error::last_os_error().raw_os_error().unwrap_or(0)
}
