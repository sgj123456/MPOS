//! t-connect-ready - a socket still connecting is neither readable nor writable,
//! and a non-blocking `send` on it is `EAGAIN` rather than `EPIPE`.
//!
//! Pinned here, per socket(7)/connect(2)/send(2): a non-blocking `connect` that
//! answers `EINPROGRESS` leaves a socket **in SYN-SENT**, and Linux reports that
//! state as ready for nothing - `poll(POLLIN | POLLOUT)` answers 0 - while a
//! `send` on it answers `EAGAIN` (nothing was copied yet, exactly as a full send
//! buffer does). `EPOLLIN` there is the failure this exists to name: a waiter is
//! told "there is something to read", a `read` then answers `EAGAIN`, and the
//! caller that believes the readiness spends its turn on a socket that is not
//! ready. `EPIPE` is the second failure: it names a *finished* connection
//! (Linux raises `SIGPIPE` for it), so reporting it for one that has not
//! finished says the peer is gone when nothing was ever sent.
//!
//! Why it exists: a guest `rustup toolchain install` failed with
//! `client error (Connect) … tls handshake eof` while `curl` to the same URL in
//! the same boot answered 200, and a packet capture showed the TLS connection
//! established at the TCP level with **no ClientHello ever sent**
//! (`docs/notes/` §8.0.19). The client was `reqwest`/`aws-lc-rs` on `tokio`, an
//! epoll-driven runtime: it registered writability on a connecting socket, got
//! `EPOLLIN` instead, and never wrote. The two claims below are that report in
//! its smallest form, and the loopback half is the other direction - a
//! connection that *does* complete must publish `EPOLLOUT`, or the same caller
//! waits forever for a connection that is up.
//!
//! # The peer that never answers
//!
//! `198.51.100.1` is TEST-NET-2 (RFC 5737): reserved for documentation, routed
//! nowhere. A SYN sent there gets no `SYN+ACK` and no reset, so the socket stays
//! in SYN-SENT for the whole claim - the state the defect is in. Measured on a
//! current host (Linux 7.3.4): `connect` answers `EINPROGRESS`,
//! `poll(POLLIN|POLLOUT, 700)` answers 0 with `revents = 0`, `write` answers
//! `EAGAIN`, and an `epoll_wait` on the same registration answers 0.
//!
//! # Why the epoll door is spelled per machine
//!
//! The same clause `t-epoll` carries: arm64 has no `epoll_wait` number, only
//! `epoll_pwait` with a null mask, so the wait is written per `target_arch`
//! through `libc::syscall`. Everything else rides `rustix` - the sockets, the
//! `poll`, the `write` - because a claim about *which* errno comes back wants a
//! named call and a checked shape.
//!
//! Run as `MPOS_ON_HOST=1 ./target/x86_64-unknown-linux-gnu/debug/t-connect-ready`
//! it is a reference against the host's own kernel.

use mpos_user_tests::Report;
use rustix::event::epoll::{CreateFlags, EventFlags as EpollFlags};
use rustix::event::{PollFd, PollFlags};
use rustix::fd::AsRawFd;
use rustix::io::{Errno, write};
use rustix::net::{
    AddressFamily, SocketAddrV4, SocketFlags, SocketType, bind, connect, listen, socket,
};
use std::net::Ipv4Addr;
use std::sync::atomic::{AtomicI32, AtomicU32, Ordering};

/// The peer that never answers, and the port every claim uses.
const BLACKHOLE: Ipv4Addr = Ipv4Addr::new(198, 51, 100, 1);
const PORT: u16 = 443;

/// Set by the handler: `SIGPIPE` must not be raised by a send that never copied.
static SIGPIPE_RAN: AtomicI32 = AtomicI32::new(0);

extern "C" fn on_sigpipe(_sig: i32) {
    SIGPIPE_RAN.fetch_add(1, Ordering::SeqCst);
}

/// Install [`on_sigpipe`] for `SIGPIPE`, so a send that wrongly reports a break
/// is caught by its signal as well as by its errno. The cast is a function's
/// address, which is the field's ABI shape rather than a number pretending to
/// be one (the same `allow` `t-poll-signal` carries).
fn install_sigpipe_handler() {
    let mut action: libc::sigaction = unsafe { core::mem::zeroed() };
    #[allow(function_casts_as_integer)]
    {
        action.sa_sigaction = on_sigpipe as usize;
    }
    action.sa_flags = 0;
    unsafe {
        libc::sigemptyset(&mut action.sa_mask);
        libc::sigaction(libc::SIGPIPE, &action, core::ptr::null_mut());
    }
}

/// The *machine's* `struct epoll_event`: Linux packs it on x86_64 only.
#[cfg(target_arch = "x86_64")]
#[repr(C, packed(4))]
#[derive(Clone, Copy)]
struct Ev {
    events: u32,
    data: u64,
}
#[cfg(target_arch = "aarch64")]
#[repr(C)]
#[derive(Clone, Copy)]
struct Ev {
    events: u32,
    data: u64,
}

fn last_errno() -> i32 {
    std::io::Error::last_os_error().raw_os_error().unwrap_or(0)
}

fn fix(r: libc::c_long) -> isize {
    if r < 0 {
        -(last_errno() as isize)
    } else {
        r as isize
    }
}

fn epoll_create() -> i32 {
    let r = unsafe {
        libc::syscall(
            libc::SYS_epoll_create1,
            CreateFlags::CLOEXEC.bits() as libc::c_long,
        )
    };
    fix(r) as i32
}

fn epoll_add(epfd: i32, fd: i32, want: EpollFlags) -> isize {
    let ev = Ev {
        events: want.bits(),
        data: fd as u64,
    };
    let r = unsafe {
        libc::syscall(
            libc::SYS_epoll_ctl,
            epfd as libc::c_long,
            1 as libc::c_long, /* ADD */
            fd as libc::c_long,
            &ev as *const Ev as libc::c_long,
        )
    };
    fix(r)
}

/// `epoll_wait(epfd, events, maxevents, timeout)`; arm64 spells it
/// `epoll_pwait` with a null mask (its only number for the wait).
fn epoll_wait(epfd: i32, events: &mut [Ev], timeout_ms: i32) -> isize {
    #[cfg(target_arch = "x86_64")]
    let r = unsafe {
        libc::syscall(
            libc::SYS_epoll_wait,
            epfd as libc::c_long,
            events.as_mut_ptr() as libc::c_long,
            events.len() as libc::c_long,
            timeout_ms as libc::c_long,
        )
    };
    #[cfg(not(target_arch = "x86_64"))]
    let r = unsafe {
        libc::syscall(
            libc::SYS_epoll_pwait,
            epfd as libc::c_long,
            events.as_mut_ptr() as libc::c_long,
            events.len() as libc::c_long,
            timeout_ms as libc::c_long,
            0 as libc::c_long,
            0 as libc::c_long,
        )
    };
    fix(r)
}

/// A non-blocking TCP socket, connected (or left connecting) to `addr`.
fn connecting_socket(addr: Ipv4Addr, port: u16) -> (std::os::fd::OwnedFd, Result<(), Errno>) {
    let s = rustix::net::socket_with(
        AddressFamily::INET,
        SocketType::STREAM,
        SocketFlags::NONBLOCK | SocketFlags::CLOEXEC,
        None,
    )
    .expect("socket");
    let target = SocketAddrV4::new(addr, port);
    let answer = connect(&s, &target);
    (s, answer)
}

fn main() {
    println!("t-connect-ready");
    let mut r = Report::new();

    install_sigpipe_handler();

    // --- 1. The socket the peer never answers is in SYN-SENT ------------------
    let (s, answer) = connecting_socket(BLACKHOLE, PORT);
    r.check(
        &format!(
            "a non-blocking connect to an address that never answers is in progress ({answer:?})"
        ),
        matches!(answer, Err(Errno::INPROGRESS)),
    );
    let s = s;
    let fd = s.as_raw_fd();

    // --- 2. poll: nothing is ready -------------------------------------------
    let mut polls = [PollFd::new(&s, PollFlags::IN | PollFlags::OUT)];
    let timeout = rustix::time::Timespec {
        tv_sec: 0,
        tv_nsec: 400_000_000,
    };
    let n = rustix::event::poll(&mut polls[..], Some(&timeout));
    let revents = polls[0].revents();
    r.check(
        &format!(
            "poll on a connecting socket reports nothing ready (n={n:?}, revents=0x{:x})",
            revents.bits()
        ),
        n == Ok(0) && revents.is_empty(),
    );

    // --- 3. send: EAGAIN, and no SIGPIPE -------------------------------------
    let send_answer = write(&s, b"\x16\x03\x01\x00\x05hi");
    r.check(
        &format!("a non-blocking send on a connecting socket is EAGAIN ({send_answer:?})"),
        send_answer == Err(Errno::AGAIN),
    );
    r.check(
        &format!(
            "and it raises no SIGPIPE (ran {})",
            SIGPIPE_RAN.load(Ordering::SeqCst)
        ),
        SIGPIPE_RAN.load(Ordering::SeqCst) == 0,
    );

    // --- 4. epoll: nothing is ready ------------------------------------------
    let epfd = epoll_create();
    r.check(
        &format!("epoll_create answers a descriptor ({epfd})"),
        epfd >= 0,
    );
    r.check(
        "epoll_ctl adds the connecting socket",
        epoll_add(epfd, fd, EpollFlags::IN | EpollFlags::OUT) == 0,
    );
    let mut events = [Ev { events: 0, data: 0 }; 8];
    let got = epoll_wait(epfd, &mut events, 400);
    r.check(
        &format!("epoll_wait on a connecting socket reports nothing (n={got})"),
        got == 0,
    );
    unsafe {
        libc::close(fd);
    }
    unsafe {
        libc::close(epfd);
    }

    // --- 5. A connection that completes publishes EPOLLOUT -------------------
    let listener = socket(AddressFamily::INET, SocketType::STREAM, None).expect("listener");
    let any = SocketAddrV4::new(Ipv4Addr::LOCALHOST, 0);
    bind(&listener, &any).expect("bind loopback");
    listen(&listener, 4).expect("listen");
    let bound = rustix::net::getsockname(&listener).expect("getsockname");
    let port = match SocketAddrV4::try_from(bound) {
        Ok(v4) => v4.port(),
        Err(_) => 0,
    };
    r.check(
        &format!("the loopback listener names its port ({port})"),
        port != 0,
    );
    let (client, answer) = connecting_socket(Ipv4Addr::LOCALHOST, port);
    r.check(
        &format!("a non-blocking connect to a listening loopback port is accepted ({answer:?})"),
        answer.is_ok() || matches!(answer, Err(Errno::INPROGRESS)),
    );
    let epfd = epoll_create();
    r.check(
        "epoll_ctl adds the loopback client",
        epoll_add(epfd, client.as_raw_fd(), EpollFlags::IN | EpollFlags::OUT) == 0,
    );
    let mut events = [Ev { events: 0, data: 0 }; 8];
    let got = epoll_wait(epfd, &mut events, 2000);
    let writable = got > 0 && (events[0].events & EpollFlags::OUT.bits()) != 0;
    r.check(
        &format!(
            "epoll_wait publishes EPOLLOUT once the connection is up (n={got}, events=0x{:x})",
            if got > 0 { events[0].events } else { 0 }
        ),
        writable,
    );
    let wrote = write(&client, b"hello");
    r.check(
        &format!("a send on the completed connection copies the bytes ({wrote:?})"),
        wrote == Ok(5),
    );
    let accepted = rustix::net::accept(&listener).expect("accept");
    let mut buf = [0u8; 16];
    let read = rustix::io::read(&accepted, &mut buf);
    r.check(
        &format!(
            "and the peer reads them back ({read:?}, {:?})",
            read.ok()
                .map(|n| String::from_utf8_lossy(&buf[..n]).to_string())
        ),
        read == Ok(5) && &buf[..5] == b"hello",
    );

    // --- 6. A socket that never connected is writable-and-hung-up ------------
    //
    // Linux's answer, measured on the host (`build/scratch/ep/ep7.c`, the
    // `fresh:` line): `EPOLLOUT|EPOLLHUP`, and **not** `EPOLLIN`. A client
    // registers its interest on the socket *before* it connects - that is the
    // shape `tokio` produces - so this answer is read by a caller that has not
    // asked for anything readable yet. This stack used to fold the socket's
    // `Closed` state into "readable", which is the defect §8.0.19 records.
    let fresh = rustix::net::socket_with(
        AddressFamily::INET,
        SocketType::STREAM,
        SocketFlags::NONBLOCK | SocketFlags::CLOEXEC,
        None,
    )
    .expect("fresh socket");
    let epfd = epoll_create();
    r.check(
        "epoll_ctl adds a socket that has not connected yet",
        epoll_add(epfd, fresh.as_raw_fd(), EpollFlags::IN | EpollFlags::OUT) == 0,
    );
    let mut events = [Ev { events: 0, data: 0 }; 8];
    let got = epoll_wait(epfd, &mut events, 400);
    let seen = if got > 0 { events[0].events } else { 0 };
    r.check(
        &format!("a socket that never connected reports hang-up and writability (0x{seen:x})"),
        got > 0 && seen & EpollFlags::OUT.bits() != 0 && seen & libc::EPOLLHUP as u32 != 0,
    );
    r.check(
        &format!("and it does not report itself readable (0x{seen:x})"),
        seen & EpollFlags::IN.bits() == 0,
    );
    unsafe {
        libc::close(epfd);
    }

    // --- 7. A waiter parked before the connect wakes with EPOLLOUT -----------
    //
    // The runtime this exists for parks one thread in `epoll_wait` and connects
    // from another. A registration made while the socket was `Closed` used to
    // leave the read bit latched as its last-seen edge state, so the transition
    // the waiter was actually waiting for was never reported: the reactor slept
    // and the ClientHello was never written, exactly the rustup symptom. The
    // claim is the cross-thread shape `build/scratch/ep/ep6.c` measured
    // (`waiter: n=1 events=0x4` on Linux, `0x1` before the fix).
    static SEEN: AtomicU32 = AtomicU32::new(0);
    static WAITS: AtomicI32 = AtomicI32::new(0);
    let listener = socket(AddressFamily::INET, SocketType::STREAM, None).expect("listener 2");
    bind(&listener, &any).expect("bind loopback 2");
    listen(&listener, 4).expect("listen 2");
    let port = match SocketAddrV4::try_from(rustix::net::getsockname(&listener).expect("name")) {
        Ok(v4) => v4.port(),
        Err(_) => 0,
    };
    let connector = rustix::net::socket_with(
        AddressFamily::INET,
        SocketType::STREAM,
        SocketFlags::NONBLOCK | SocketFlags::CLOEXEC,
        None,
    )
    .expect("connector");
    let epfd = epoll_create();
    r.check(
        "epoll_ctl adds the socket before anything connects",
        epoll_add(epfd, connector.as_raw_fd(), EpollFlags::OUT) == 0,
    );
    let waiter_fd = connector.as_raw_fd();
    let handle = std::thread::spawn(move || {
        let mut events = [Ev { events: 0, data: 0 }; 4];
        let n = epoll_wait(epfd, &mut events, 3000);
        WAITS.store(n as i32, Ordering::SeqCst);
        if n > 0 {
            SEEN.store(events[0].events, Ordering::SeqCst);
        }
    });
    std::thread::sleep(std::time::Duration::from_millis(300));
    let answer = connect(&connector, &SocketAddrV4::new(Ipv4Addr::LOCALHOST, port));
    handle.join().expect("waiter joins");
    let n = WAITS.load(Ordering::SeqCst);
    let seen = SEEN.load(Ordering::SeqCst);
    r.check(
        &format!("a waiter parked before the connect wakes when it completes (n={n}, 0x{seen:x})"),
        n > 0 && seen & EpollFlags::OUT.bits() != 0,
    );
    r.check(
        &format!("and the connect itself was in progress ({answer:?})"),
        answer.is_ok() || matches!(answer, Err(Errno::INPROGRESS)),
    );
    let _ = waiter_fd;
    unsafe {
        libc::close(epfd);
    }

    // --- 8. A descriptor added to an instance somebody is parked on ----------
    //
    // Linux's `ep_insert` makes a descriptor that *joins* an interest list the
    // parked waiters' business at once: the watch takes the epoll's callback,
    // and a file that is ready this instant wakes `ep->wq`. Without that, a
    // wait that began before the `ADD` never hears about the descriptor - the
    // shape that stalled a `tokio` download for its whole timeout with the
    // socket connected (`docs/notes/` §8.0.19). The claim adds an *unconnected*
    // socket because claim 6 already pins it as `EPOLLOUT|EPOLLHUP` on both
    // machines, so the wake is due immediately and needs no network.
    static SEEN2: AtomicU32 = AtomicU32::new(0);
    static WAITS2: AtomicI32 = AtomicI32::new(0);
    static ELAPSED_MS2: AtomicU32 = AtomicU32::new(0);
    let epfd2 = epoll_create();
    let handle = std::thread::spawn(move || {
        let mut events = [Ev { events: 0, data: 0 }; 4];
        let started = std::time::Instant::now();
        let n = epoll_wait(epfd2, &mut events, 2000);
        ELAPSED_MS2.store(started.elapsed().as_millis() as u32, Ordering::SeqCst);
        WAITS2.store(n as i32, Ordering::SeqCst);
        if n > 0 {
            SEEN2.store(events[0].events, Ordering::SeqCst);
        }
    });
    std::thread::sleep(std::time::Duration::from_millis(300));
    let parked = socket(AddressFamily::INET, SocketType::STREAM, None).expect("parked socket");
    r.check(
        "epoll_ctl adds a socket to an instance somebody is parked on",
        epoll_add(epfd2, parked.as_raw_fd(), EpollFlags::IN | EpollFlags::OUT) == 0,
    );
    handle.join().expect("parked waiter joins");
    let n2 = WAITS2.load(Ordering::SeqCst);
    let seen2 = SEEN2.load(Ordering::SeqCst);
    let ms2 = ELAPSED_MS2.load(Ordering::SeqCst);
    r.check(
        &format!("a waiter parked before the add wakes on it (n={n2}, 0x{seen2:x}, {ms2} ms)"),
        n2 > 0 && seen2 & EpollFlags::OUT.bits() != 0,
    );
    r.check(
        &format!("and it woke without waiting out its own clock ({ms2} ms)"),
        ms2 < 1500,
    );
    unsafe {
        libc::close(epfd2);
    }

    r.finish();
}
