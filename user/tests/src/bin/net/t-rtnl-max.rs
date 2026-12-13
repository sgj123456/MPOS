//! t-rtnl-max - a route-netlink session dies with its last descriptor, and a
//! dump flood stops at the receive queue's ceiling.
//!
//! Two user-steerable stores live in `src/net/rtnl.rs`: the session table
//! (`open` pushed a row per `socket(AF_NETLINK, …)` and nothing removed one)
//! and each session's answer queue (a `VecDeque` that grew with every unread
//! dump request). Linux frees both with the socket and its `sk_rcvbuf`:
//! closing the socket frees the port id at once - the same `nl_pid` binds
//! again - and a reader that outran its receive buffer gets `ENOBUFS`
//! (`build/rtnlprobe/probe2.c`/`probe3.c`: `SO_RCVBUF=212992`; after 250
//! unread dump requests the first `recv` answers `ENOBUFS`, and the dump's
//! remaining messages follow).
//!
//! The flood is `RTM_GETLINK` dumps and the socket is a fresh route socket,
//! so the program touches no interface: it asks only what the session table
//! owes a descriptor.

use mpos_user_tests::Report;
use rustix::fd::OwnedFd;
use rustix::io::Errno;
use rustix::net::netlink::SocketAddrNetlink;
use rustix::net::{AddressFamily, RecvFlags, SendFlags, SocketType};

/// The message types and flags, as `linux/rtnetlink.h` and `linux/netlink.h`
/// spell them. These are wire words, identical on both machines.
const RTM_GETLINK: u16 = 18;
const NLM_F_REQUEST: u16 = 1;
const NLM_F_DUMP: u16 = 0x300; // NLM_F_ROOT | NLM_F_MATCH

/// The port id the close/reopen claim binds. High enough that no process's
/// automatic id is likely to hold it, and fixed so the second bind asks for
/// exactly the number the first one held.
const PORT: u32 = 0x5254_0001;

/// The dumps one unread flood sends. Linux overflowed its default
/// `SO_RCVBUF` between 200 and 250 measured on the host; this kernel's budget
/// charges each answer's allocation, so the same burst spends it too. The
/// count is well past both ceilings: a queue with no ceiling at all would
/// hand the drain more than 212 992 payload bytes, which is what the third
/// claim measures.
const FLOOD: usize = 1500;

/// One `RTM_GETLINK` dump request: `nlmsghdr` plus the four-byte `rtgenmsg`
/// Linux's own probes send.
fn dump_request() -> [u8; 20] {
    let mut message = [0u8; 20];
    message[0..4].copy_from_slice(&(20u32).to_le_bytes());
    message[4..6].copy_from_slice(&RTM_GETLINK.to_le_bytes());
    message[6..8].copy_from_slice(&(NLM_F_REQUEST | NLM_F_DUMP).to_le_bytes());
    message[8..12].copy_from_slice(&7u32.to_le_bytes()); // nlmsg_seq
    message
}

/// A fresh route-netlink socket: protocol zero is `NETLINK_ROUTE`.
fn route_socket() -> Option<OwnedFd> {
    rustix::net::socket(AddressFamily::NETLINK, SocketType::RAW, None).ok()
}

fn bind_at(fd: &OwnedFd, pid: u32) -> Result<(), Errno> {
    rustix::net::bind(fd, &SocketAddrNetlink::new(pid, 0))
}

fn main() {
    println!("t-rtnl-max");
    let mut r = Report::new();

    // The port id a closed socket held is free again. A session table that
    // keeps dead rows answers `EADDRINUSE` for a socket nobody holds, which is
    // what the old kernel did and what no Linux does.
    let Some(first) = route_socket() else {
        r.check("a route-netlink socket opens", false);
        r.finish();
    };
    if let Err(e) = bind_at(&first, PORT) {
        r.check(
            &format!("a route socket binds an explicit port id ({e:?})"),
            false,
        );
        r.finish();
    }
    drop(first);
    let second = route_socket();
    let rebound = second.as_ref().is_some_and(|fd| bind_at(fd, PORT).is_ok());
    r.check("a closed route socket's port id binds again", rebound);
    let Some(fd) = second else {
        r.finish();
    };

    // A caller that never reads: every send is accepted (Linux's own answer),
    // and the queue stops at its budget instead of growing with the flood.
    let request = dump_request();
    let mut sent = 0usize;
    for _ in 0..FLOOD {
        match rustix::net::send(&fd, &request, SendFlags::empty()) {
            Ok(n) if n == request.len() => sent += 1,
            _ => break,
        }
    }
    r.check(
        &format!("all {FLOOD} unread dump requests are accepted (sent {sent})"),
        sent == FLOOD,
    );

    let mut buf = [0u8; 4096];
    let first_answer = rustix::net::recv(&fd, &mut buf[..], RecvFlags::DONTWAIT);
    r.check(
        &format!("an unread dump flood is stopped with ENOBUFS (is {first_answer:?})"),
        matches!(first_answer, Err(Errno::NOBUFS)),
    );

    let mut bytes = 0usize;
    let mut messages = 0usize;
    loop {
        match rustix::net::recv(&fd, &mut buf[..], RecvFlags::DONTWAIT) {
            Ok((n, _)) if n > 0 => {
                bytes += n;
                messages += 1;
            }
            _ => break,
        }
    }
    r.check(
        &format!(
            "the flood's queued answers stay inside the receive budget \
             (drained {bytes} bytes in {messages} messages)"
        ),
        bytes <= 212_992,
    );

    r.finish()
}
