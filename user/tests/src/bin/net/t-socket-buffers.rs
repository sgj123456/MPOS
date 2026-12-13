//! t-socket-buffers - the machine's socket rings are a budget, not a per-socket
//! ceiling.
//!
//! This kernel builds a socket's receive and send rings **when the socket is
//! made** - `socket(AF_INET, SOCK_STREAM)` is 64 KiB + 16 KiB, a datagram
//! socket up to 64 KiB + 64 KiB - where Linux sets the buffer *limits* and
//! charges memory as data arrives: measured on a current host, 4 096 idle TCP
//! sockets moved `/proc/net/sockstat`'s `alloc` by 4 096 and its `mem` by
//! zero (`docs/notes/probes/probe_tcp_sock_mem.c`). Per-socket caps
//! (`TCP_RX_MAX`, `UDP_RX_MAX`) bound one ring; what they cannot bound is the
//! **count**, and the descriptor ceiling (65 536 descriptions) times an 80 KiB
//! ring is ~5 GiB. A loop of `socket()` reached ~13 000 sockets on a 2 GiB
//! guest and stopped the machine there - no refusal, no report
//! (`docs/notes/` §8.0.55's saved reading).
//!
//! So the machine has one ring budget (`net::MACHINE_SOCKET_BYTES`, 256 MiB)
//! and the socket doors answer `ENOBUFS` when the next ring does not fit. The
//! claims:
//!
//! 1. a loop of stream sockets stops with `ENOBUFS`, far below the descriptor
//!    ceiling, and the count is the budget's (a few thousand, not a handful);
//! 2. closing them returns their rings: a new socket is served;
//! 3. the datagram family draws on the same budget, and its sockets return
//!    their rings on close too.
//!
//! The reading is a refusal that arrives **while the machine is still alive** -
//! the counterfactual is the same loop without the budget, which stops the
//! machine at ~13 000 (`build/counter/socket-growth-before.log`).

use mpos_user_tests::Report;
use rustix::io::Errno;
use rustix::net::{AddressFamily, SocketType, socket};

/// Raise the per-process descriptor limit: the default 1024 would stop the
/// loop at 1021 with `EMFILE` long before the ring budget is reached, which is
/// a different ceiling and not this test's question.
fn raise_descriptor_limit() -> bool {
    let limit = libc::rlimit {
        rlim_cur: 65_536,
        rlim_max: 65_536,
    };
    (unsafe { libc::setrlimit(libc::RLIMIT_NOFILE, &limit) }) == 0
}

/// Open sockets of `family`/`type` until the machine refuses one, and report
/// how many were served and with what.
fn fill(typ: SocketType) -> (Vec<rustix::fd::OwnedFd>, usize, Errno) {
    let mut held = Vec::new();
    for i in 0..100_000usize {
        match socket(AddressFamily::INET, typ, None) {
            Ok(fd) => held.push(fd),
            Err(e) => return (held, i, e),
        }
    }
    let len = held.len();
    (held, len, Errno::INVAL)
}

fn main() {
    let mut r = Report::new();
    r.check(
        "the descriptor ceiling can be raised to the machine's own file limit",
        raise_descriptor_limit(),
    );

    let (tcp, count, errno) = fill(SocketType::STREAM);
    r.check(
        &format!("a stream-socket loop stops at the machine's ring budget ({count}, {errno})"),
        errno == Errno::NOBUFS && count > 0,
    );
    // The budget is 256 MiB and these rings are 80 KiB, so the answer is in the
    // low thousands - not one descriptor ceiling (65 536) and not a handful.
    r.check(
        &format!("the refusal is the ring budget's, not the descriptor table's ({count})"),
        (512..=8192).contains(&count),
    );

    drop(tcp);
    let again = socket(AddressFamily::INET, SocketType::STREAM, None);
    r.check(
        "closing the sockets returns their rings to the budget",
        again.is_ok(),
    );
    drop(again);

    let (udp, count, errno) = fill(SocketType::DGRAM);
    r.check(
        &format!("the datagram family draws on the same budget ({count}, {errno})"),
        errno == Errno::NOBUFS && count > 0,
    );
    r.check(
        &format!("and its rings are the budget's too ({count})"),
        (256..=8192).contains(&count),
    );
    drop(udp);
    let after = socket(AddressFamily::INET, SocketType::DGRAM, None);
    r.check(
        "a datagram socket is served again after the family is drained",
        after.is_ok(),
    );

    r.finish();
}
