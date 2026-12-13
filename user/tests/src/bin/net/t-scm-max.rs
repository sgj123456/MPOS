//! t-scm-max - a socketpair's SCM_RIGHTS queue stops at its receive budget.
//!
//! `PipeState.scm` is one `VecDeque` per direction, and every `sendmsg` that
//! carried descriptors appended one entry. A *data-less* `sendmsg` spends no
//! pipe bytes at all, so a loop of them grew the queue with nothing to stop
//! it. Even a one-byte message repeated that way was bounded only by the
//! pipe's 64 KiB capacity, not by the receive memory Linux's `sk_rcvbuf`
//! charges. Linux holds 278 one-byte messages with one descriptor each in a
//! fresh socketpair's 212 992-byte `SO_RCVBUF` (measured,
//! `build/scmprobe/probe2.c`); this kernel now charges each queued handover
//! the same skb-sized cost and refuses the one past the budget with `EAGAIN`,
//! with a read returning room.
//!
//! The data-less shape is this kernel's recorded divergence - Linux accepts
//! the send and queues nothing, while this kernel delivers the handover - and
//! is exactly why its queue needed its own ceiling rather than inheriting the
//! byte buffer's.

use std::io::IoSlice;
use std::mem::MaybeUninit;

use mpos_user_tests::Report;
use rustix::fd::{AsFd, BorrowedFd, OwnedFd};
use rustix::fs::{Mode, OFlags, open};
use rustix::io::{Errno, IoSliceMut};
use rustix::net::{
    AddressFamily, RecvAncillaryBuffer, RecvAncillaryMessage, RecvFlags, RecvMsg,
    SendAncillaryBuffer, SendAncillaryMessage, SendFlags, SocketFlags, SocketType, recvmsg,
    sendmsg, socketpair,
};

/// The most sends either loop makes: comfortably past the budget, small enough
/// that a kernel with no ceiling still answers in one lane's time.
const LIMIT: usize = 1000;

fn pair() -> Option<(OwnedFd, OwnedFd)> {
    socketpair(
        AddressFamily::UNIX,
        SocketType::STREAM,
        SocketFlags::NONBLOCK,
        None,
    )
    .ok()
}

/// One `sendmsg` carrying `fds`, with `data` bytes of payload (zero is the
/// shape that spends no pipe buffer).
fn send_with_fds(fd: &OwnedFd, data: &[u8], fds: &[BorrowedFd<'_>]) -> Result<usize, Errno> {
    let mut space = [MaybeUninit::<u8>::uninit(); 64];
    let mut control = SendAncillaryBuffer::new(&mut space);
    if !control.push(SendAncillaryMessage::ScmRights(fds)) {
        return Err(Errno::INVAL);
    }
    sendmsg(fd, &[IoSlice::new(data)], &mut control, SendFlags::empty())
}

/// One non-blocking receive, answering how many descriptors arrived.
fn recv_with_fds(fd: &OwnedFd, data: &mut [u8]) -> (Result<RecvMsg, Errno>, usize) {
    let mut space = [MaybeUninit::<u8>::uninit(); 64];
    let mut control = RecvAncillaryBuffer::new(&mut space);
    let mut iovs = [IoSliceMut::new(data)];
    let received = recvmsg(fd, &mut iovs, &mut control, RecvFlags::DONTWAIT);
    let fds = control
        .drain()
        .map(|message| match message {
            RecvAncillaryMessage::ScmRights(fds) => fds.count(),
            _ => 0,
        })
        .sum();
    (received, fds)
}

/// Send with descriptors until the receive queue refuses, answering how many
/// were accepted. `Err` is whatever stopped the loop (the budget's `EAGAIN`
/// when the ceiling works).
fn fill(a: &OwnedFd, fd: BorrowedFd<'_>, data: &[u8]) -> (usize, Result<usize, Errno>) {
    let mut accepted = 0;
    loop {
        match send_with_fds(a, data, &[fd]) {
            Ok(_) => {
                accepted += 1;
                if accepted == LIMIT {
                    return (accepted, Ok(0));
                }
            }
            Err(e) => return (accepted, Err(e)),
        }
    }
}

fn main() {
    println!("t-scm-max");
    let mut r = Report::new();

    let Some((a, b)) = pair() else {
        r.check("a non-blocking stream socketpair opens", false);
        r.finish();
    };
    let devnull = match open(c"/dev/null", OFlags::RDONLY, Mode::empty()) {
        Ok(fd) => fd,
        Err(e) => {
            r.check(&format!("open /dev/null for the handover ({e})"), false);
            r.finish()
        }
    };
    let fd = devnull.as_fd();

    // A data-less send is accepted (this kernel delivers it; Linux drops it),
    // and the queue past the budget refuses with EAGAIN instead of growing.
    let (accepted, stopped) = fill(&a, fd, b"");
    r.check(
        &format!("data-less handovers stop at the receive budget (accepted {accepted}, stopped {stopped:?})"),
        matches!(stopped, Err(Errno::AGAIN)) && (200..400).contains(&accepted),
    );

    // The records that were accepted are all there, and taking one returns its
    // share of the budget: the next send fits again.
    let (received, fds) = recv_with_fds(&b, &mut []);
    r.check(
        &format!("a data-less handover is delivered with its descriptor (fds {fds})"),
        matches!(received, Ok(RecvMsg { bytes: 0, .. })) && fds == 1,
    );
    r.check(
        "a read returns one handover's room to the queue",
        send_with_fds(&a, b"", &[fd]).is_ok(),
    );

    // The same budget bounds ordinary one-byte handovers, which the byte
    // buffer alone would let grow to 64 KiB of messages.
    let Some((c, d)) = pair() else {
        r.check("a second stream socketpair opens", false);
        r.finish();
    };
    let (bytes_accepted, bytes_stopped) = fill(&c, fd, b"x");
    r.check(
        &format!(
            "one-byte handovers stop at the receive budget \
             (accepted {bytes_accepted}, stopped {bytes_stopped:?})"
        ),
        matches!(bytes_stopped, Err(Errno::AGAIN)) && (200..400).contains(&bytes_accepted),
    );
    let mut byte = [0u8; 1];
    let (received, fds) = recv_with_fds(&d, &mut byte);
    r.check(
        &format!("a one-byte handover arrives with its descriptor (fds {fds})"),
        matches!(received, Ok(RecvMsg { bytes: 1, .. })) && fds == 1 && byte[0] == b'x',
    );
    r.check(
        "and its read returns room to the queue",
        send_with_fds(&c, b"y", &[fd]).is_ok(),
    );

    r.finish()
}
