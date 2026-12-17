//! Socket syscalls and the inode that carries a socket through the fd table.
//!
//! A socket is an anonymous channel, not a file: nothing on any filesystem
//! names it, and the descriptor table is the only thing that does. It still
//! has to ride the same `Arc<dyn Inode>` every descriptor names, which is
//! what [`SocketInode`] is for - a handle wrapped in the [`Inode`] interface,
//! answering metadata and readiness and nothing else. Every real operation
//! comes in through the syscalls below, which resolve the fd back to the
//! handle and call into the stack in `super`.
//!
//! The calling convention is Linux's, argument shape for argument shape:
//! `sockaddr_in` in host order for the family and network order for the port
//! and address, `socklen_t` in-out for anything that writes one back. The
//! family is `AF_INET` or nothing - musl's resolver works over UDP sockets,
//! apk talks plain HTTP over TCP, and every other family answers
//! `EAFNOSUPPORT`, which is exactly the answer musl's syslog treats as
//! "fall back to the console".
//!
//! Blocking follows the stack's one rule: no sleeping with the lock held. A
//! blocking `recv` or `connect` is a loop of *lock, poll, try, unlock, park*,
//! where the park is [`crate::sched::block_until_nanos`] over the socket's
//! own readiness: the task registers with the stack (see
//! [`park_until`]) and every stack poll wakes the registered list, so the
//! wait ends the moment the condition changes. A pending signal ends it the
//! same way - as `EINTR`, with the signal left for the gate to deliver.

use alloc::sync::Arc;
use alloc::vec::Vec;
use core::slice;

use smoltcp::socket::raw as raw_sock;
use smoltcp::socket::tcp;
use smoltcp::socket::udp;
use smoltcp::wire::{IpAddress, IpEndpoint, IpListenEndpoint, Ipv4Address};

use super::Channel;
use crate::err;
use crate::net::packet::PacketSock;
use crate::net::unix::UnixSock;
use crate::net::vsock::VsockSock;
use crate::vfs::pipe::DuplexEnd;
use crate::vfs::{Arrivals, Inode, Metadata, NodeKind, Ready, VfsError};

/// The running task's credentials, in the shape `uevent` sends are stamped
/// with, plus the pid a zero-`nl_pid` bind prefers.
///
/// They are read here and handed down as plain words rather than fetched
/// inside `uevent`: the scheduler's task table lives under this layer and not
/// under the event bus, and the bus that carries `/sys` announcements keeps
/// its host build free of a task table by never reaching up for one. Read
/// outside any socket lock, the way `net::unix::self_cred` does.
///
/// The pid is the number the **sender's own** namespace gives it - what
/// `getpid` answers for the sender - because that is what Linux stores in both
/// places this pair is used: `scm_set_cred`'s `pid_vnr(task_tgid(current))` for
/// the `ucred` pid, and `netlink_autobind`'s `task_tgid_vnr(current)` for the
/// port id a zero-`nl_pid` bind prefers. Measured: a sender inside a fresh pid
/// namespace reads its number *there* (`1`) in a peer's `ucred`, and the port
/// id its own bind is given is that same `1` (`docs/notes/probes/probe-nlpid.c`;
/// `docs/notes/` §6.3). The machine namespace numbers a task by its slot, so
/// only a sender that has unshared sees a difference.
fn task_identity() -> (crate::uevent::Cred, u32) {
    let (uid, gid) = crate::sched::current_real_owner();
    let pid = crate::sched::pid_number_of(crate::sched::current_tgid())
        .unwrap_or_else(crate::sched::current_pid_number);
    (crate::uevent::Cred { pid, uid, gid }, pid)
}

// --- the Linux constants the ABI spells by number ---
pub(crate) const AF_UNIX: u16 = 1;
pub(crate) const AF_INET: u16 = 2;
/// The IPv6 family number. Accepted at `socket()` so address-list walkers
/// behave as they do on Linux, with every operation answering ENOTUNREACH
/// further down.
pub(crate) const AF_INET6: u16 = 10;
pub(crate) const SOCK_STREAM: u16 = 1;
pub(crate) const SOCK_DGRAM: u16 = 2;
pub(crate) const SOCK_RAW: u16 = 3;
/// `SOCK_SEQPACKET`: message boundaries over a stream.
///
/// The type opens, and both shapes a caller can reach carry whole messages: a
/// *paired* one - a `socketpair` half - uses the machinery a `SOCK_DGRAM` pair
/// already has, and the ends of a *named* connection are minted as message
/// sockets too (`carries_messages` in `net::unix` picks the branch). The type
/// exists in the first place because udevd's control socket is created as
/// `socket(AF_LOCAL, SOCK_SEQPACKET|SOCK_NONBLOCK|SOCK_CLOEXEC)` and bound at
/// `/run/udev/control`, and a refusal at that call does not withhold a feature,
/// it stops the device manager from starting at all ("error initializing udev
/// control socket"), after which every device on the machine goes untagged and
/// no compositor sees a keyboard. What travels over the control connection is
/// one fixed-size `struct udev_ctrl_msg_wire` per `sendmsg`, and that is the
/// boundary the message pair keeps.
const SOCK_SEQPACKET: u16 = 5;
const SOCK_NONBLOCK: u32 = 0o4000;
const SOCK_CLOEXEC: u32 = 0o2000000;
const IPPROTO_ICMP: u32 = 1;
const IPPROTO_TCP: u32 = 6;
const IPPROTO_UDP: u32 = 17;
/// The wildcard protocol a raw socket may name: the packet carries its own IP
/// header and the kernel fills in what the header left out. Linux calls the
/// caller's half of that `IP_HDRINCL`, implies it from this protocol rather than
/// letting it be set (measured: a fresh socket reads back 1), and it is the door
/// `busybox udhcpc` opens first - measured on this machine (§4.5).
const IPPROTO_RAW: u32 = 255;

/// The identification field handed to a `IPPROTO_RAW` packet whose caller left it
/// zero. Linux assigns one (measured: two sends left with different ids), and it
/// matters that it is a counter rather than a constant - two live fragments of the
/// same (source, destination, protocol) quad with the same id are a reassembly
/// collision, which is the whole reason the field exists.
static RAW_IDENT: core::sync::atomic::AtomicU16 = core::sync::atomic::AtomicU16::new(1);

/// Packets per wildcard raw door before the oldest gives way. Two DHCP
/// transactions' worth of replies by any measure; the number exists so a
/// stopped reader cannot make the kernel eat memory on its behalf, the same
/// reason a packet socket's ring has one.
const RAW_ECHO_FRAMES: usize = 8;

/// The protocol a raw channel was opened with, or `None` for any other channel.
fn raw_protocol(handle: usize) -> Option<u8> {
    super::with(handle, |_, entry| match &entry.channel {
        Channel::Raw { protocol, .. } => Some(*protocol),
        _ => None,
    })
    .flatten()
}

/// One wildcard door's receive queue: complete IPv4 packets, oldest first,
/// bounded by `RAW_ECHO_FRAMES`. The type is `super::EchoQueue`, defined where
/// the channel that owns it is; this alias keeps the seam and the reader's
/// signatures short.
type EchoQueue = super::EchoQueue;

/// One wildcard door's queue, cloned out of the registry so a parked reader can
/// take from it without holding the stack lock. Only ever fetched for a door
/// bound to `IPPROTO_RAW`; every other channel answers `None`.
fn raw_echo_queue(handle: usize) -> Option<EchoQueue> {
    super::with(handle, |_, entry| match &entry.channel {
        Channel::Raw { echoed, .. } => Some(echoed.clone()),
        _ => None,
    })
    .flatten()
}

/// One wildcard door, as the NIC seam sees it: the queue the seam fills, and
/// the tasks parked on that queue.
///
/// The list lives **outside** the stack, which is the shape `packet.rs`'s tap
/// uses and is not a matter of taste here: the seam runs *inside*
/// `Stack::poll_once` - `NicDevice::receive` is called by it - and every way
/// in reaches that poll through `with`/`with_stack`, which is already holding
/// `NET`'s `RefCell` borrowed. A seam that reached for the registry through
/// the same lock would re-enter that borrow, and a re-entered `RefCell` is a
/// panic, not a `None` (§4.5). So the door carries a *clone* of the queue's
/// `Arc` and its own waiter list, and the two owners meet only through the
/// cells.
struct RawDoor {
    queue: EchoQueue,
    waiters: Vec<crate::sched::policy::TaskId>,
}

/// Every open wildcard door. Small, and emptied by the seam itself: a door
/// whose channel has been freed is the only holder of its queue left, so a
/// strong count of one is "the registry entry is gone" and the door goes.
static RAW_DOORS: crate::sync::spin::Locked<Vec<RawDoor>> =
    crate::sync::spin::Locked::new(Vec::new());

/// Put the channel `handle` names on the seam's door list, so arriving IPv4
/// packets reach its queue without the stack lock. Only a wildcard door has
/// one: every other raw channel is served by its smoltcp socket.
fn open_raw_door(handle: usize) {
    let Some(queue) = raw_echo_queue(handle) else {
        return;
    };
    RAW_DOORS.with_mut(|doors| {
        doors.push(RawDoor {
            queue,
            waiters: Vec::new(),
        });
    });
}

/// Take `id` out of, or put it back into, one door's parked-reader list - run
/// *before* the park is entered (so no frame can arrive between the last empty
/// check and the sleep without this task being in the list) and again when the
/// wait ends, however it ends. The door's own list is the shape `packet.rs`'s
/// tap uses: the stack-wide wake list is driven by the poll loop, and a door
/// whose queue the poll loop never fills would park forever behind wakes that
/// mean nothing to it (measured: the sweep hung 900 s on exactly that).
fn echo_park(handle: usize, id: crate::sched::policy::TaskId, register: bool) {
    // Found by the queue, not by the handle: the list is the only place the
    // seam can reach, and the queue's `Arc` is what both sides name.
    let Some(queue) = raw_echo_queue(handle) else {
        return;
    };
    RAW_DOORS.with_mut(|doors| {
        for door in doors.iter_mut() {
            if !Arc::ptr_eq(&door.queue, &queue) {
                continue;
            }
            if register {
                if !door.waiters.contains(&id) {
                    door.waiters.push(id);
                }
            } else {
                door.waiters.retain(|&w| w != id);
            }
        }
    });
}

/// Copy one delivered IPv4 packet into one door's queue, newest kept and
/// oldest lost past the bound. The queue holds the packet's own length, not a
/// fixed slot: what arrives is what the machine received (§4.5), and a caller
/// reading a short packet back as a full slot is a length this kernel made up.
/// Measured on the shape that caught it - QEMU's BOOTP reply is a 576-byte IP
/// packet, and a 512-byte slot dropped every one of them whole.
fn push_into(queue: &EchoQueue, packet: &[u8]) {
    crate::sync::irq::with(|cs| {
        let mut q = queue.borrow(cs).borrow_mut();
        q.push_back(packet.to_vec());
        while q.len() > RAW_ECHO_FRAMES {
            q.pop_front();
        }
    });
}

/// The NIC seam's copy of a frame's IP half into every open wildcard door,
/// and the wake for whoever is parked reading one.
///
/// Called before smoltcp decides whose business the frame is, exactly as the
/// packet tap is; unlike the tap this one answers only doors bound to
/// `IPPROTO_RAW`, because that is the shape of what they asked for - every
/// packet, header and all (`recvfrom` hands the complete IPv4 packet up on
/// this family, §4.5's rules). A wildcard door receives **every** delivered
/// IPv4 packet, ICMP included: Linux's raw socket bound to 255 is not
/// protocol-filtered at receive time, and a client that reads back its own
/// kind must be able to see it.
pub(crate) fn echo_to_raw_doors(frame: &[u8]) {
    // The header split, and the ethertype compared as the wire's own two bytes,
    // are `crate::link`'s - one spelling, host-tested and fuzzed below the
    // `net` gate. A second copy of the constant written with the other endian
    // detour made this door compare 0x0800 against 0x0008 and return on every
    // frame, which measured as "the seam runs and no door is ever filled"
    // (`docs/notes/` §4.5).
    let Some(eth) = crate::link::parse_ethernet(frame) else {
        return;
    };
    if eth.ethertype != crate::link::IPV4_ETHERTYPE {
        return;
    }
    let packet = eth.payload;
    // Version 4, IHL at least five, and the buffer fits the header it claims -
    // the same three rules `Ipv4Packet::new_checked` holds, run against the
    // borrowed slice directly (no copy: this runs on every arriving frame).
    let version_ok = packet.first().is_some_and(|b| b >> 4 == 4);
    let ihl_ok = packet.len() >= 20 && (packet[0] & 0x0f) as usize * 4 <= packet.len();
    if !(version_ok && ihl_ok) {
        return;
    }
    // One pass over the door list under *its* lock: fill each queue and
    // collect the tasks parked on it. Never the stack's lock - this is called
    // from `NicDevice::receive`, which is called from inside `poll_once`,
    // which every caller reaches already holding `NET` borrowed.
    let woke: alloc::vec::Vec<crate::sched::policy::TaskId> = RAW_DOORS.with_mut(|doors| {
        // A door whose channel is gone leaves with the next frame: the list is
        // then the only holder of its queue.
        doors.retain(|door| Arc::strong_count(&door.queue) > 1);
        let mut woke = alloc::vec::Vec::new();
        for door in doors.iter_mut() {
            push_into(&door.queue, packet);
            woke.extend(door.waiters.iter().copied());
        }
        woke
    });
    // A task parked in `recvfrom` on such a door hears about it now, not on
    // the next tick - the same wake the stack's own poll gives a
    // smoltcp-delivered socket. The *stack-wide* list is deliberately not
    // touched here: a caller that reached this door through `poll(2)`/`epoll`
    // is registered there, and it is woken when the poll that carried this
    // frame ends - which is the poll this call is running inside of.
    for id in woke {
        crate::sched::wake(id);
    }
}

const SOL_SOCKET: usize = 1;
const SO_TYPE: usize = 3;
const SO_ERROR: usize = 4;
// The option names `setsockopt`/`getsockopt` exchange, in the x86_64 numbering.
//
// Some of these are **known and not served**: an option listed here with no
// arm in the two doors falls to `_ => ENOPROTOOPT`, which is Linux's answer for
// an option a socket type does not have - and is the honest answer for one this
// kernel does not model. They are written down rather than deleted because the
// number is the fact (`SO_MARK` is 36 on every Linux; an arm added later must
// not guess), and because a reader comparing this table against a `<socket.h>`
// should see the gaps marked rather than have to infer them from an absent arm.
// That is AGENTS.md §3 rule 5's "a gap gets a name", applied to a table of
// numbers.
#[allow(dead_code)]
const SO_REUSEADDR: usize = 2;
const SO_SNDBUF: usize = 7;
const SO_RCVBUF: usize = 8;
const SO_KEEPALIVE: usize = 9;
#[allow(dead_code)]
const SO_OOBINLINE: usize = 10;
const SO_LINGER: usize = 13;
/// `struct timeval`-valued options: `SO_RCVTIMEO` and `SO_SNDTIMEO`.
const SO_RCVTIMEO: usize = 20;
const SO_SNDTIMEO: usize = 21;
#[allow(dead_code)]
const SO_RCVLOWAT: usize = 18;
#[allow(dead_code)]
const SO_SNDLOWAT: usize = 19;
const SO_ACCEPTCONN: usize = 30;
#[allow(dead_code)]
const SO_TIMESTAMP: usize = 29;
#[allow(dead_code)]
const SO_INCOMING_CPU: usize = 49;
#[allow(dead_code)]
const SO_BUSY_POLL: usize = 46;
const SO_PROTOCOL: usize = 38;
const SO_DOMAIN: usize = 39;
#[allow(dead_code)]
const SO_MARK: usize = 36;
#[allow(dead_code)]
const SO_PRIORITY: usize = 12;
#[allow(dead_code)]
const SO_BROADCAST: usize = 6;
#[allow(dead_code)]
const SO_DONTROUTE: usize = 5;
/// `SOL_NETLINK`, whose one option a device-event socket refuses to model.
#[allow(dead_code)]
const SOL_NETLINK: usize = 270;
const SOL_TCP: usize = 6;
const TCP_NODELAY: usize = 1;
/// The IP level's number, and its one option this kernel models: a socket
/// that asks for `IP_RECVTTL` is told, message by message, the hop count
/// the packet arrived with - `ping`'s `ttl=` comes from nowhere else.
const SOL_IP: usize = 0;
/// The *option* number `setsockopt`/`getsockopt` speak: asking for the hop
/// count is `IP_RECVTTL` (12). The record that answers is named by a
/// different word: Linux's `ip_cmsg_recv_ttl` writes `put_cmsg(msg, SOL_IP,
/// IP_TTL, ...)`, so the control message's `cmsg_type` is `IP_TTL` (2) -
/// measured on the host (`docs/notes/probes/probe_raw_recvmsg.c`: `level=0 type=2`),
/// and the same word `cmsg(3)`'s own example checks for.
const IP_RECVTTL: usize = 12;
const IP_TTL: usize = 2;

// --- AF_UNIX control messages and peer credentials (unix(7), socket(7)) ---
/// The two options `setsockopt`/`getsockopt` speak at `SOL_SOCKET` for a unix
/// socket: `SO_PASSCRED` makes every read carry the peer's credentials, and
/// `SO_PEERCRED` asks for them directly (get-only, 12-byte `ucred`).
const SO_PASSCRED: usize = 16;
const SO_PEERCRED: usize = 17;
/// The socket-filter pair (`socket(7)`): a BPF program a listener may attach to
/// narrow what the kernel hands it. `src/uevent.rs` accepts both and runs
/// neither - there is no BPF in this kernel - which is what keeps libudev's
/// monitor bindable (see the note at the accept site).
const SO_ATTACH_FILTER: usize = 26;
const SO_DETACH_FILTER: usize = 27;
/// `cmsg_type` values under `cmsg_level == SOL_SOCKET`.
const SCM_RIGHTS: i32 = 1;
const SCM_CREDENTIALS: i32 = 2;
/// `recvmsg` flags: ask for received descriptors to be `O_CLOEXEC`, and the
/// kernel's two signals about a delivery that did not fit - `MSG_CTRUNC` for
/// control data dropped for want of room, `MSG_TRUNC` for a datagram cut short
/// of the caller's buffer.
///
/// The value is `linux/socket.h`'s: `MSG_CMSG_CLOEXEC` is `0x40000000`. It used
/// to be `0x10000` here, which on Linux is `MSG_WAITFORONE` - the bit
/// `recvmmsg` reads for something else entirely, and the bit this file's own
/// `recvmmsg` already honours (below). A test that spelled the flag out of
/// *this* table rather than out of `linux/socket.h` passed either way, which is
/// how two meanings sat on one bit unnoticed; the std-side `t-unix-scm` spells
/// it from `libc` and caught it.
const MSG_CMSG_CLOEXEC: usize = 0x40000000;
const MSG_CTRUNC: i32 = 0x8;
const MSG_TRUNC: i32 = 0x20;
/// One `cmsghdr` on x86_64: a `size_t` length then two `int`s, padded to a
/// word - `CMSG_ALIGN(16)`, so the data always starts at offset 16.
const CMSG_HDRLEN: usize = 16;
/// `sizeof(struct ucred)` - `pid`, `uid`, `gid`.
const UCREN_LEN: usize = 12;

/// Round a control-buffer byte count up to the ABI's alignment, so the next
/// `cmsghdr` starts where musl's `CMSG_ALIGN` will look for it.
fn cmsg_align(n: usize) -> usize {
    (n + core::mem::size_of::<usize>() - 1) & !(core::mem::size_of::<usize>() - 1)
}
/// `CMSG_LEN(len)`: the value to store in a message's `cmsg_len`.
fn cmsg_len(len: usize) -> usize {
    CMSG_HDRLEN + len
}
/// `CMSG_SPACE(len)`: the room a message with `len` data bytes occupies.
fn cmsg_space(len: usize) -> usize {
    cmsg_align(CMSG_HDRLEN + len)
}

/// The keep-alive probe interval `SO_KEEPALIVE` arms smoltcp with when it is
/// turned on. Linux's default `TCP_KEEPINTVL` - the pace the socket holds to
/// once its idle timer has already fired - so a peer that vanishes is noticed
/// within a couple of these intervals rather than never.
const KEEPALIVE_INTERVAL_SECS: u64 = 75;

/// The length of a `sockaddr_in` on x86_64: family, port, address, padding.
const SOCKADDR_IN_LEN: usize = 16;
/// `struct sockaddr_nl` - family, pad, `nl_pid`, `nl_groups`. The slot a
/// netlink receive fills, and the width every guard on it must name.
const SOCKADDR_NL_LEN: usize = 12;

/// What an unnamed socket reports as its name: all zeros.
const UNSPECIFIED_ENDPOINT: IpEndpoint = IpEndpoint {
    addr: IpAddress::Ipv4(Ipv4Address::new(0, 0, 0, 0)),
    port: 0,
};

/// Where `msg_flags` sits in a 56-byte `struct msghdr` on x86_64.
const MSGHDR_SIZE: usize = 56;
const MSGHDR_FLAGS: usize = 48;
/// `msg_control` (a pointer) and `msg_controllen` (a `size_t` in-out) at
/// their offsets in the same layout.
const MSGHDR_CONTROL: usize = 32;
const MSGHDR_CONTROLLEN: usize = 40;
/// The room one `IP_RECVTTL` record occupies: `CMSG_SPACE(4)` - a 16-byte
/// `cmsghdr` (two `size_t`-aligned ints follow the length) plus the one `int`
/// of data, the total padded to word size. The header's own `cmsg_len` is the
/// *unpadded* `CMSG_LEN(4)` (20), which is what Linux writes and what musl's
/// `CMSG_NEXT` walks by; conflating the two words wrote 24 into both until the
/// host measurement caught it (`docs/notes/probes/probe_raw_recvmsg.c`: a 36-byte
/// packet through a 4-byte segment answered `controllen=24 cmsg_len=20`).
const CMSG_RECVTTL_LEN: usize = 24;

// ---------------------------------------------------------------------------
// The inode
// ---------------------------------------------------------------------------

/// A socket as the fd table sees it: a handle and a stub inode around it.
///
/// The handle is everything - reads, writes, options and teardown all go
/// through the syscalls here, and the registry in `super` resolves it to the
/// socket's buffers and state. The inode itself refuses I/O: a `read(2)` on
/// a socket is answered by the syscall layer before any inode method runs,
/// and anything that gets here directly finds `Unsupported`.
pub struct SocketInode {
    pub handle: usize,
}

/// The route-netlink session a descriptor names, if it names one - how the
/// send/receive paths route this family's traffic away from the IP stack.
fn rtnl_handle_of_fd(fd: i32) -> Option<usize> {
    let file = crate::sched::current_fds().clone_at(fd).ok()?;
    let handle = file.inode().socket_handle();
    crate::net::rtnl::exists(handle).then_some(handle)
}

/// The device-event socket behind `fd`, if it is one.
///
/// The uevent family has to be recognised *before* the IPv4 tail of the send
/// path: its address is a 12-byte `sockaddr_nl`, and a reader that expects a
/// `sockaddr_in` sees a short buffer and answers `EINVAL` - which is exactly how
/// `udev_monitor_send_device`'s handoff to a worker came to fail, with the
/// device manager killing every worker that would not take its message.
fn uevent_handle_of_fd(fd: i32) -> Option<usize> {
    let file = crate::sched::current_fds().clone_at(fd).ok()?;
    let handle = file.inode().socket_handle();
    crate::uevent::exists(handle).then_some(handle)
}

/// `recv(2)`'s "do not sleep" flag, as `linux/socket.h` spells it:
/// `MSG_DONTWAIT` is `0x40`. (`0x4000` is `MSG_NOSIGNAL`'s bit - a test that
/// sends that and waits for `EAGAIN` hangs, which is how this got
/// double-checked.)
const MSG_DONTWAIT: usize = 0x40;
/// `send(2)`'s "answer `EPIPE` without raising `SIGPIPE`" flag:
/// `MSG_NOSIGNAL` is `0x4000` on both machines. It suppresses the signal a
/// broken channel owes and nothing else - the send still fails with `EPIPE`
/// (measured, `docs/notes/probes/probe_sigpipe.c`, Linux 7.2.11).
const MSG_NOSIGNAL: usize = 0x4000;
/// `recv(2)`'s "look without taking" flag.
const MSG_PEEK: usize = 0x02;

/// The `AF_UNIX` stream pair's end behind `fd`, if it is one. `socketpair`
/// mints anonymous duplex pipes - a channel, not a protocol - and the message
/// calls on such a descriptor are its read and write wearing socket clothes:
/// no address to name, no control data to carry. The routing matters, because
/// a channel end is not an IP socket: answering every `send` on one with
/// `ENOTSOCK` is what broke sudo's backchannel between parent and monitor
/// process, which is a socketpair and nothing else.
fn channel_of_fd(fd: i32) -> Option<Arc<crate::vfs::File>> {
    let file = crate::sched::current_fds().clone_at(fd).ok()?;
    // A socketpair end *is* the channel; a connected unix socket *has*
    // one, and answers the message calls through it identically. An
    // unconnected unix fd falls through: `socket_handle` is zero for it,
    // so the calls below reach their own ENOTSOCK-style answer - the
    // `read`/`write` doors are where ENOTCONN speaks first.
    if file.inode().as_duplex().is_none() && file.inode().unix_end().is_none() {
        return None;
    }
    Some(file)
}

/// Run `f` over the duplex channel `file` speaks over - borrowed off a
/// socketpair's own inode, or cloned out of a connected unix socket's state -
/// and hand back whatever it produced. A `RefCell` borrow cannot outlive the
/// critical section it was taken in, so the channel is consumed by the closure
/// rather than returned by reference. `None` when the fd is no channel at all.
fn on_channel<T>(file: &Arc<crate::vfs::File>, f: impl FnOnce(&DuplexEnd) -> T) -> Option<T> {
    if let Some(d) = file.inode().as_duplex() {
        Some(f(d))
    } else {
        file.inode().unix_end().map(|d| f(&d))
    }
}

/// Park until a channel has something a read would act on - bytes, end of
/// stream, or a descriptor handover already due - answering `0` when it does
/// and `EINTR` when a catchable signal ends the wait. The same condition the
/// zero-length receive in `recvmsg` asks, kept in one place so a peek and a
/// read cannot wait on different events.
fn wait_channel(file: &Arc<crate::vfs::File>) -> isize {
    let ready =
        || file.inode().poll_ready().read || on_channel(file, |c| c.scm_due()).unwrap_or(false);
    // A channel end carries `SO_RCVTIMEO` (a socketpair's `DuplexEnd` and a
    // connected unix socket both do), and Linux's `AF_UNIX` receive honours it
    // - measured at 257 ms for a 0.2 s option on both a stream and a datagram
    // pair, `docs/notes/` §4.7.
    let deadline = channel_recv_deadline(file);
    while !ready() {
        if crate::sched::has_deliverable_signal() {
            return err::EINTR;
        }
        let woke = park_with_timeout(ready, deadline);
        if woke == err::EAGAIN {
            return err::EAGAIN;
        }
        if woke == err::EINTR {
            return err::EINTR;
        }
    }
    0
}

/// The `SO_RCVTIMEO` a channel end carries, as a deadline.
///
/// Both shapes a channel comes in keep the pair - a `socketpair`'s own inode
/// (its `DuplexEnd`) and a connected unix socket's copied-out one - so this
/// asks each and takes the first that answers.
fn channel_recv_deadline(file: &Arc<crate::vfs::File>) -> Option<u64> {
    if let Some(d) = file.inode().as_duplex() {
        return timeval_deadline(d.rcvtimeo());
    }
    file.inode()
        .unix_end()
        .and_then(|s| timeval_deadline(s.rcvtimeo()))
}

/// One `MSG_PEEK` on a channel end: copy the bytes a read would hand back and
/// leave them queued.
///
/// `MSG_TRUNC` is deliberately not a parameter. On this family it is ignored,
/// not the count-only rule a TCP stream follows: a 4-byte room over 10 queued
/// bytes with `MSG_TRUNC` copies the same four bytes, answers 4 and takes four,
/// which is exactly what the same receive without the flag does (measured on a
/// current host, `docs/notes/probes/probe_unix_peek3.c` and `probe_unix_peek5.c`; on
/// this kernel's TCP stream the same call copies nothing). A caller that passes
/// the flag therefore reaches the ordinary read path and gets the answer it
/// would have without it.
///
/// A queued descriptor handover with no bytes is not something this door can
/// report, and Linux does not treat it as readable either: a zero-byte
/// `sendmsg` that carried an fd leaves `recv`/`recvfrom` answering `EAGAIN`
/// until bytes arrive, while `recvmsg` with control room is the door that
/// receives it (measured, `docs/notes/probes/probe_unix_peek6.c`).
fn channel_peek(
    file: &Arc<crate::vfs::File>,
    out: &mut [u8],
    nonblock: bool,
) -> Result<usize, isize> {
    loop {
        match on_channel(file, |c| c.peek(out)).unwrap_or(Ok(None)) {
            Ok(Some(n)) => return Ok(n),
            Ok(None) => {
                if nonblock {
                    return Err(err::EAGAIN);
                }
                let ready = || file.inode().poll_ready().read;
                while !ready() {
                    if crate::sched::has_deliverable_signal() {
                        return Err(err::EINTR);
                    }
                    let woke = park_with_timeout(ready, channel_recv_deadline(file));
                    if woke != 0 {
                        return Err(woke);
                    }
                }
            }
            Err(e) => return Err(crate::uaccess::err_of(e)),
        }
    }
}

/// Walk a `sendmsg` control buffer and collect the open files its
/// `SCM_RIGHTS` entries name, resolved against the sender's own table. A
/// descriptor the sender does not hold is `EBADF`; entries other than
/// `SCM_RIGHTS` are ignored (the sender's own credentials, if it asserted
/// any, are checked at the kernel's discretion, not carried here).
unsafe fn collect_scm_rights(
    msghdr: usize,
    from_user: bool,
) -> Result<Vec<Arc<crate::vfs::File>>, isize> {
    unsafe {
        let control = ((msghdr + MSGHDR_CONTROL) as *const usize).read_unaligned();
        let clen = ((msghdr + MSGHDR_CONTROLLEN) as *const usize).read_unaligned();
        if control == 0 || clen < CMSG_HDRLEN {
            return Ok(Vec::new());
        }
        if !crate::uaccess::buffer_ok(control, clen, false, from_user) {
            return Err(err::EINVAL);
        }
        let base = control as *const u8;
        let mut out: Vec<Arc<crate::vfs::File>> = Vec::new();
        let mut off = 0usize;
        while off + CMSG_HDRLEN <= clen {
            let at = base.add(off);
            let cl = (at as *const usize).read_unaligned();
            if cl < CMSG_HDRLEN || off + cl > clen {
                break;
            }
            let level = (at.add(8) as *const i32).read_unaligned();
            let ctype = (at.add(12) as *const i32).read_unaligned();
            if level as usize == SOL_SOCKET && ctype == SCM_RIGHTS {
                let nfds = (cl - CMSG_HDRLEN) / core::mem::size_of::<i32>();
                for i in 0..nfds {
                    let fd = (at.add(CMSG_HDRLEN + i * 4) as *const i32).read_unaligned();
                    match crate::sched::current_fds().clone_at(fd) {
                        Ok(f) => out.push(f),
                        Err(_) => return Err(err::EBADF),
                    }
                }
            }
            off += cmsg_align(cl);
        }
        Ok(out)
    }
}

/// Map a stored `ucred` through the **reading task's** namespaces: the ids
/// through its user namespace, the `pid` through its pid namespace.
///
/// An id is stored once, in the machine's numbering, and every door that shows
/// one to a task shows it through the namespace that task reads its ids in -
/// the same rule `stat`'s `st_uid` follows (`syscall::linux::fs::file`'s
/// `observed_owner`). `SO_PEERCRED` and `SCM_CREDENTIALS` are the socket doors
/// to that rule: Linux stores the peer's or sender's ids as kernel ids and
/// renders them with `from_kuid_munged(current_user_ns(), ...)` at the *read*,
/// so a reader inside a namespace sees its own table's number - and
/// [`crate::userns::NO_MAP_ID`] for an id its table does not cover. Measured
/// with a reader that reads once before it unshares and again after: both
/// surfaces move `0 -> 7` while nothing about the peer changes
/// (`docs/notes/probes/probe-userns8.c`; `docs/notes/` §6.3).
///
/// The `pid` is a *pid* namespace's question, and Linux answers it the same
/// way: `SO_PEERCRED` fills it with `pid_vnr(u->peer_pid)` and the
/// `SCM_CREDENTIALS` message with the sender's number, both in the reader's
/// **active pid namespace** - the number the reader would name the peer by -
/// and `0` when the peer is not a member of that namespace (it sits in an
/// ancestor, which is `pid_vnr`'s own answer). Measured with a reader inside a
/// fresh pid namespace: a peer in the same namespace reads `1`, a peer in the
/// ancestor reads `0` (`docs/notes/probes/probe-ucredpid.c`; `docs/notes/` §6.3). A
/// task that never unshares reads the stored number back, because the machine's
/// namespace numbers a task by its own slot.
fn observed_cred(c: crate::net::unix::UCred) -> crate::net::unix::UCred {
    let ns = crate::sched::current_user_ns();
    crate::net::unix::UCred {
        // The number belongs to the namespace it was minted in: a reader
        // sharing that namespace reads it back - which is how it survives the
        // sender's death, the promise `mpos_cred::UCred` records - and one
        // outside reads `0`, which is `pid_vnr`'s answer for a task it cannot
        // see (`docs/notes/` §6.121, §6.3). `0` stays `0`: the kernel's own
        // "no pid".
        pid: if c.pid == 0 || c.pid_ns != crate::sched::current_pid_ns_id() {
            0
        } else {
            c.pid
        },
        uid: ns.uid_to_inner(c.uid),
        gid: ns.gid_to_inner(c.gid),
        pid_ns: c.pid_ns,
    }
}

/// Map a stored uevent `Cred` through the **reading task's** user namespace.
///
/// The netlink family renders its ids the way the unix family does
/// ([`observed_cred`]): stored once as kernel ids, mapped through the reader's
/// table at the read. Measured with a reader in a user namespace that maps the
/// stored uid to another id - a peer's ids and the **kernel's own zero ids**
/// both move to the reader's number (`docs/notes/probes/probe-nlcred.c`,
/// `docs/notes/probes/probe-nluevent.c`; `docs/notes/` §6.3). That is why a listener
/// that recognises kernel origin by `uid 0` is in the machine namespace,
/// exactly as on Linux: the zero is the *stored* id, and a reader whose table
/// does not cover it is told [`crate::userns::NO_MAP_ID`].
///
/// The `pid` is **not** the reader's to render. Linux computes it once, at
/// send, as the sender's number in the sender's own pid namespace
/// (`scm_set_cred`'s `pid_vnr`), so a reader in a different pid namespace reads
/// the sender's number and not its own - `task_identity` stores that number,
/// and this leaves it alone.
fn observed_event_cred(c: crate::uevent::Cred) -> crate::uevent::Cred {
    let ns = crate::sched::current_user_ns();
    crate::uevent::Cred {
        pid: c.pid,
        uid: ns.uid_to_inner(c.uid),
        gid: ns.gid_to_inner(c.gid),
    }
}

/// Build the `recvmsg` control chain for a unix/Socketpair read: an optional
/// `SCM_CREDENTIALS` (when the reader set `SO_PASSCRED`) then the queued
/// descriptors as `SCM_RIGHTS`, installing each into the reader's table.
/// Returns `(bytes_written, truncated)`; a descriptor that will not fit the
/// control buffer, or the `RLIMIT_NOFILE` ceiling, is dropped - which closes
/// it, Linux's rule for a handover never taken.
unsafe fn emit_unix_control(
    msghdr: usize,
    files: Vec<Arc<crate::vfs::File>>,
    want_cred: Option<crate::net::unix::UCred>,
    cloexec: bool,
    from_user: bool,
) -> (usize, bool) {
    unsafe {
        let control = ((msghdr + MSGHDR_CONTROL) as *const usize).read_unaligned();
        let capacity = ((msghdr + MSGHDR_CONTROLLEN) as *const usize).read_unaligned();
        let writable =
            control != 0 && crate::uaccess::buffer_ok(control, capacity, true, from_user);
        let mut used = 0usize;
        let mut trunc = false;

        if let Some(c) = want_cred.map(observed_cred) {
            let need = cmsg_space(UCREN_LEN);
            if writable && used + need <= capacity {
                let m = control as *mut u8;
                core::ptr::write_bytes(m.add(used), 0, need);
                let m = m.add(used);
                (m as *mut usize).write_unaligned(cmsg_len(UCREN_LEN));
                (m.add(8) as *mut i32).write_unaligned(SOL_SOCKET as i32);
                (m.add(12) as *mut i32).write_unaligned(SCM_CREDENTIALS);
                (m.add(16) as *mut i32).write_unaligned(c.pid as i32);
                (m.add(20) as *mut u32).write_unaligned(c.uid);
                (m.add(24) as *mut u32).write_unaligned(c.gid);
                used += need;
            } else {
                trunc = true;
            }
        }

        if !files.is_empty() {
            let mut installed: Vec<i32> = Vec::new();
            for f in files.into_iter() {
                let need = cmsg_space((installed.len() + 1) * core::mem::size_of::<i32>());
                if !writable || used + need > capacity {
                    trunc = true;
                    break;
                }
                match crate::sched::current_fds().install(f) {
                    Ok(fd) => installed.push(fd),
                    Err(_) => trunc = true,
                }
            }
            if !installed.is_empty() {
                let dlen = installed.len() * core::mem::size_of::<i32>();
                let m = (control as *mut u8).add(used);
                (m as *mut usize).write_unaligned(cmsg_len(dlen));
                (m.add(8) as *mut i32).write_unaligned(SOL_SOCKET as i32);
                (m.add(12) as *mut i32).write_unaligned(SCM_RIGHTS);
                let table = crate::sched::current_fds();
                for (i, fd) in installed.iter().enumerate() {
                    (m.add(CMSG_HDRLEN + i * 4) as *mut i32).write_unaligned(*fd);
                    if cloexec {
                        let _ = table.fd_flags_set(*fd, crate::vfs::file::FD_CLOEXEC);
                    }
                }
                used += cmsg_space(dlen);
            }
        }
        (used, trunc)
    }
}

/// Whether a call on `fd` must answer without parking: `MSG_DONTWAIT` on the
/// call, or `O_NONBLOCK` on the descriptor.
fn dontwait(fd: i32, flags: usize) -> bool {
    flags & MSG_DONTWAIT != 0 || fd_status(fd) & crate::vfs::file::O_NONBLOCK != 0
}

/// The next dump answer for a route-netlink session, honoring the caller's
/// wish not to wait: `MSG_DONTWAIT` on the call or `O_NONBLOCK` on the
/// description turns an empty queue into `EAGAIN` rather than a park.
///
/// The empty-queue case matters in its own right. musl's `getifaddrs` reads
/// with `MSG_DONTWAIT` and a queue that is never empty, so it never noticed
/// this kernel used to block; fastfetch's default-route probe filtered every
/// queued answer out on the `nlmsg_pid` field, reached the empty queue - and
/// waited forever on an answer that had already come and gone. Linux answers
/// that loop with `EAGAIN` and an error return; so does this now.
///
/// The blocking half is the interruptible one, so a catchable signal comes
/// back as `EINTR` (the error arm) rather than being slept through - a
/// netlink reader with an event loop is the ordinary caller of this family,
/// and `ip`'s own retry loop is one.
fn rtnl_answer(handle: usize, flags: usize, fd: i32, look: bool) -> Result<Option<Vec<u8>>, isize> {
    // A request whose answers did not fit the session's queue leaves one
    // `ENOBUFS` for its reader, ahead of whatever was queued before it -
    // Linux's own answer to a caller that sent more dumps than its
    // `SO_RCVBUF` could hold (measured: 250 unread requests, first `recv`
    // `ENOBUFS`). Asking before the readiness check also keeps a blocking
    // receive from parking on a report that is already there.
    if crate::net::rtnl::take_overflow(handle) {
        return Err(crate::err::ENOBUFS);
    }
    let dontwait = flags & MSG_DONTWAIT != 0 || fd_status(fd) & crate::vfs::file::O_NONBLOCK != 0;
    if dontwait && !crate::net::rtnl::ready(handle) {
        return Ok(None);
    }
    match crate::net::rtnl::recv_blocking(handle, look).map_err(crate::uaccess::err_of)? {
        Some(msg) => Ok(Some(msg)),
        // The park can wake on an overflow a sender recorded between the
        // check above and the park; the queue then holds no message for the
        // read, but the report is still owed to this caller.
        None if crate::net::rtnl::take_overflow(handle) => Err(crate::err::ENOBUFS),
        None => Ok(None),
    }
}

/// A route-netlink socket: a queue of answers to the dump requests its
/// caller has sent. The answers are built in [`crate::net::rtnl`] when the
/// request arrives; reading one pops it.
pub struct NlRouteInode {
    pub handle: usize,
}

impl Inode for NlRouteInode {
    /// A socket has no position: `lseek(2)` on one is `ESPIPE`.
    fn seekable(&self) -> bool {
        false
    }

    fn metadata(&self) -> Metadata {
        Metadata {
            ino: 0x7000_8000 + self.handle as u64,
            kind: NodeKind::CharDev,
            size: 0,
        }
    }

    fn socket_handle(&self) -> usize {
        self.handle
    }

    fn read_at(&self, _offset: u64, _buf: &mut [u8]) -> Result<usize, VfsError> {
        Err(VfsError::Unsupported)
    }

    fn write_at(&self, _offset: u64, _buf: &[u8]) -> Result<usize, VfsError> {
        Err(VfsError::Unsupported)
    }

    fn poll_ready(&self) -> Ready {
        Ready {
            read: crate::net::rtnl::ready(self.handle),
            write: true,
        }
    }
}

impl Inode for SocketInode {
    /// A socket has no position: `lseek(2)` on one is `ESPIPE`.
    fn seekable(&self) -> bool {
        false
    }

    fn metadata(&self) -> Metadata {
        Metadata {
            // A made-up inode number in a range nothing else claims: sockets
            // are anonymous, but `fstat` has to say something.
            ino: 0x7000_0000 + self.handle as u64,
            kind: NodeKind::CharDev,
            size: 0,
        }
    }

    fn socket_handle(&self) -> usize {
        self.handle
    }

    /// `FIONREAD`: the socket's own byte-queue answer, through the stack's
    /// per-type rule ([`super::fionread`]) - a stream's readable bytes, a
    /// datagram's first-message length, a listener's `EINVAL`. A handle the
    /// stack does not know (a uevent or netlink socket carried by this same
    /// inode type) leaves the question to the node kind, which is Linux's own
    /// `ENOTTY` for those.
    fn fionread(&self) -> Option<crate::vfs::VfsResult<usize>> {
        super::fionread(self.handle)
    }

    fn read_at(&self, _offset: u64, _buf: &mut [u8]) -> Result<usize, VfsError> {
        Err(VfsError::Unsupported)
    }

    fn write_at(&self, _offset: u64, _buf: &[u8]) -> Result<usize, VfsError> {
        Err(VfsError::Unsupported)
    }

    fn poll_ready(&self) -> Ready {
        super::socket_ready(self.handle)
    }

    /// A socket with no connection is hung up - Linux's `EPOLLHUP`, which it
    /// reports to every waiter that registered the descriptor whether or not
    /// the mask asked for it. The measured shape is in
    /// [`super::socket_hup`]: a never-connected socket is
    /// `EPOLLOUT|EPOLLHUP`, an ended one is readable and hung up.
    /// The socket's arrival counts, one per direction: the read side rises
    /// when data lands, the handshake completes or a FIN arrives, and the
    /// write side when the send window frees - each an edge an `EPOLLET`
    /// caller is owed (`super::socket_arrivals`).
    ///
    /// Two counts and not one, measured: a peer draining its send window must
    /// not report `EPOLLIN|EPOLLET` (the l.c probe) and data
    /// arriving must not report `EPOLLOUT|EPOLLET` (`g.c`); the single number
    /// this used to be folded `can_send` into the read count and did both
    /// (`docs/notes/` §3.44).
    fn poll_arrivals(&self) -> Option<Arrivals> {
        super::socket_arrivals(self.handle)
    }

    fn poll_hup(&self) -> bool {
        super::socket_hup(self.handle)
    }

    /// A wait on this socket ends when the stack next polls - the wait's
    /// own wakeup call, not the next clock tick. Registering is what lets
    /// `poll(2)`, `select(2)` and `epoll_wait` on a network socket return
    /// the instant data arrives, and what keeps an unclocked wait from
    /// sleeping forever: the background service task polls every tick, and
    /// every poll wakes the list.
    fn poll_subscribe(&self, id: crate::sched::policy::TaskId) {
        super::subscribe(id);
    }

    fn poll_unsubscribe(&self, id: crate::sched::policy::TaskId) {
        super::unsubscribe(id);
    }
}

/// Park the running task until `ready` holds on the socket being waited on,
/// or a deliverable signal ends the wait. Returns `EINTR` for the signal
/// case, zero otherwise.
///
/// The registration with the stack is what gives the park its wakeup source:
/// every poll wakes the registered list, and the readiness condition is
/// re-evaluated by the scheduler inside its own critical section immediately
/// before the sleep, so a poll that lands between the caller's last attempt
/// and the park is seen by that final look rather than lost. The condition
/// itself polls the stack (that is what [`super::socket_ready`] does), which
/// is also what keeps a spurious wake from spinning: a wake that finds the
/// condition still false simply sleeps again.
fn park_until(ready: impl Fn() -> bool) -> isize {
    let me = crate::sched::current();
    super::subscribe(me);
    let end = crate::sched::block_until_nanos(ready, u64::MAX);
    super::unsubscribe(me);
    match end {
        crate::sched::WaitEnd::Interrupted => err::EINTR,
        crate::sched::WaitEnd::Condition | crate::sched::WaitEnd::Deadline => 0,
    }
}

/// The absolute deadline a socket's `struct timeval` option asks for, or
/// `None` when it asks for no bound.
///
/// `{0, 0}` is Linux's "no timeout" rather than a zero-second one (measured,
/// `docs/notes/` §4.7: the door parks, it does not answer `EAGAIN` at once),
/// which is why the zero pair is the whole of the unbounded case. The value is
/// read once, at the call that blocks - a caller that changes the option
/// between two calls sees the change on the second, which is Linux's
/// per-*socket* not per-*call* rule (the same probe: a `{1, 0}` socket is still
/// `{1, 0}` after a successful receive, and its next empty one answers
/// `EAGAIN` at 1039 ms).
/// Read a `struct timeval` option off the caller, normalising it the way
/// `setsockopt` must: 16 bytes wide, `EDOM` reported through `None`'s sibling
/// (the caller maps a refusal), and the pair rounded up to whole milliseconds
/// with a carry.
///
/// Returns `None` both for a malformed argument and for a refused one; the two
/// callers in this file answer `EINVAL`/the error `normalise_timeval` names,
/// and keeping one door means the unix and socketpair families cannot drift
/// apart from the IP one on their width or their rounding.
fn read_timeval(_fd: i32, optval: usize, optlen: usize, from_user: bool) -> Option<(i32, i32)> {
    if optval == 0 || optlen < 16 || !crate::uaccess::buffer_ok(optval, 16, false, from_user) {
        return None;
    }
    let secs = unsafe { (optval as *const i64).read_unaligned() };
    let usecs = unsafe { ((optval + 8) as *const i64).read_unaligned() };
    crate::uevent::normalise_timeval(secs, usecs).ok()
}

fn timeval_deadline(opt: (i32, i32)) -> Option<u64> {
    let (secs, usecs) = opt;
    if secs == 0 && usecs == 0 {
        return None;
    }
    // The option is normalised on the way in (`crate::uevent::normalise_timeval`
    // rounds up to the whole millisecond), so the multiplication cannot lose a
    // fraction here that the caller could observe.
    let nanos = (secs as u64)
        .saturating_mul(1_000_000_000)
        .saturating_add((usecs as u64).saturating_mul(1_000));
    Some(crate::hal::since_boot_nanos().saturating_add(nanos))
}

/// Park until `ready`, honouring a socket timeout: `EINTR` for a signal,
/// `EAGAIN` when the bound ran out first, zero otherwise.
///
/// This is the door every blocking receive, send and accept goes through when
/// the socket carries `SO_RCVTIMEO`/`SO_SNDTIMEO`. `None` keeps the unbounded
/// park it had, so a socket without the option is charged nothing new.
fn park_with_timeout(ready: impl Fn() -> bool, deadline: Option<u64>) -> isize {
    match deadline {
        None => park_until(ready),
        Some(deadline) => {
            let me = crate::sched::current();
            super::subscribe(me);
            let end = crate::sched::block_until_nanos(ready, deadline);
            super::unsubscribe(me);
            match end {
                crate::sched::WaitEnd::Interrupted => err::EINTR,
                crate::sched::WaitEnd::Condition => 0,
                // Linux's answer for an expired socket timeout (measured,
                // `docs/notes/` §4.7): `EAGAIN`, not zero bytes and not
                // `ETIMEDOUT`.
                crate::sched::WaitEnd::Deadline => err::EAGAIN,
            }
        }
    }
}

/// The receive timeout of the socket behind `handle`, as a deadline.
fn recv_deadline(handle: usize) -> Option<u64> {
    let opt = super::with(handle, |_, entry| entry.opts.rcvtimeo).unwrap_or((0, 0));
    timeval_deadline(opt)
}

/// The send timeout of the socket behind `handle`, as a deadline.
fn send_deadline(handle: usize) -> Option<u64> {
    let opt = super::with(handle, |_, entry| entry.opts.sndtimeo).unwrap_or((0, 0));
    timeval_deadline(opt)
}

/// [`park_until`] with a clock on the wait: the same registration, the same
/// wakeup source, and a third ending - the deadline passing.
///
/// The three answers are the caller's, and the third one exists because an
/// unbounded park is a hang. `udp_send` is the caller: a datagram socket's
/// send buffer drains only when the stack's egress takes the datagram out of
/// it, and smoltcp *keeps* a datagram its egress could not dispatch - where
/// Linux's device drops the frame and releases the charge. So the state a
/// Linux sender waits its way out of (a neighbour resolving, measured at
/// 3072-3098 ms) is a state this kernel's egress may never leave at all, and
/// the wait for it has to be able to give an answer rather than sleep
/// forever. The answer is `EAGAIN`, which is what this kernel gave before it
/// could park at all: the bound's worst case is the old behaviour.
fn park_until_deadline(ready: impl Fn() -> bool, deadline: u64) -> isize {
    let me = crate::sched::current();
    super::subscribe(me);
    let end = crate::sched::block_until_nanos(ready, deadline);
    super::unsubscribe(me);
    match end {
        crate::sched::WaitEnd::Interrupted => err::EINTR,
        // The condition held: the caller retries and the send goes out.
        crate::sched::WaitEnd::Condition => 0,
        // The clock ran out with the condition still false: the egress is not
        // draining, and the honest answer is the one the caller would have
        // got from a non-blocking socket.
        crate::sched::WaitEnd::Deadline => err::EAGAIN,
    }
}

/// Wait for a device event on `handle`, honouring the socket's receive
/// timeout: zero when the caller should look at the queue, `EAGAIN` when the
/// timeout ran out first, `EINTR` on a signal.
///
/// Linux's contract, measured (`docs/notes/` §7.9t): `SO_RCVTIMEO` bounds a
/// blocking receive and its expiry is `EAGAIN` - not zero bytes, not
/// `ETIMEDOUT` - while `{0, 0}` means no bound. A socket with no timeout keeps
/// the unbounded park it had.
#[cfg(target_os = "none")]
fn wait_for_event(handle: usize) -> isize {
    match crate::uevent::receive_deadline(handle) {
        None => park_until(|| crate::uevent::ready(handle)),
        Some(deadline) => {
            let me = crate::sched::current();
            super::subscribe(me);
            let end = crate::sched::block_until_nanos(|| crate::uevent::ready(handle), deadline);
            super::unsubscribe(me);
            match end {
                crate::sched::WaitEnd::Interrupted => err::EINTR,
                crate::sched::WaitEnd::Condition => 0,
                crate::sched::WaitEnd::Deadline => err::EAGAIN,
            }
        }
    }
}

#[cfg(not(target_os = "none"))]
fn wait_for_event(_handle: usize) -> isize {
    0
}

/// Receive one device event, or one message a peer sent on the same socket.
///
/// Three things go back beyond the payload, and a real listener needs all
/// three to accept the message at all:
///
///   * `msg_name` - a `sockaddr_nl` carrying the address the *delivery* came
///     from: `nl_pid 0` on group 1 for a kernel event, which is how a netlink
///     peer is told "this came from the kernel", and the sender's own port id
///     for a message another process sent - which is what a worker compares
///     against the sender its manager told it to trust.
///   * `SCM_CREDENTIALS` - `uid 0, gid 0, pid 0` for a kernel event, with the
///     ids rendered through the **reader's** user namespace (the peer's or the
///     kernel's stored ids, mapped at the read; `observed_event_cred`).
///
// The arguments are the ABI's own: each one is a field of the struct this
// call copies in or out, and a bundling type would be a private dialect where
// the uapi has a flat list (AGENTS.md §3, "No private dialects"). `from_user`
// is the door's own third half - the machine half of "whose pointer is this" -
// and folding it into a wrapper would hide which pointers are the caller's.
#[allow(clippy::too_many_arguments)]
/// The `recv(2)`/`recvfrom(2)` door onto a device-event socket: the same queue
/// [`recvmsg_netlink`] serves, with the source reported in the `sockaddr_nl`
/// the caller left room for. A blocking call waits for an event rather than
/// spinning, for the reason that function's own header gives.
fn recvfrom_netlink(
    fd: i32,
    buf: usize,
    len: usize,
    name: usize,
    namelen: usize,
    handle: usize,
    flags: usize,
    from_user: bool,
) -> isize {
    if !dontwait(fd, flags) {
        let waited = wait_for_event(handle);
        if waited != 0 {
            return waited;
        }
    }
    let peek = flags & MSG_PEEK != 0;
    let Some(message) = (if peek {
        crate::uevent::peek(handle)
    } else {
        crate::uevent::recv(handle)
    }) else {
        return err::EAGAIN;
    };
    let event = &message.bytes;
    let n = event.len().min(len);
    unsafe {
        core::ptr::copy_nonoverlapping(event.as_ptr(), buf as *mut u8, n);
    }
    // The slots are reported after the take, in Linux's own order
    // (`report_netlink_name`): `EFAULT` with the event consumed, the length
    // word first, and never a store into a slot the caller cannot write -
    // which would be a ring-0 fault that stops the machine.
    if let Err(e) = report_netlink_name(name, namelen, from_user, message.from_pid, message.group) {
        return e;
    }
    (if flags & MSG_TRUNC as usize != 0 {
        event.len()
    } else {
        n
    }) as isize
}

// The arguments are the ABI's own: each one is a field of the struct this
// call copies in or out, and a bundling type would be a private dialect where
// the uapi has a flat list (AGENTS.md §3, "No private dialects").
#[allow(clippy::too_many_arguments)]
///     `nlplug-findfs` drops every message that arrives without credentials,
///     which makes this the difference between an initramfs that finds its
///     root and one that waits forever; libudev's monitor demands the record
///     too, and drops a message whose sender is not root. So a peer's message
///     carries the peer's real ids, and no message can claim an origin it did
///     not come from.
///   * `msg_flags`, carrying `MSG_TRUNC` when the copy was cut - whether or
///     not the caller asked for that report.
fn recvmsg_netlink(
    msghdr: usize,
    buf: usize,
    len: usize,
    name: usize,
    handle: usize,
    dontwait: bool,
    peek: bool,
    truncate: bool,
    from_user: bool,
) -> isize {
    // A blocking read on an empty queue *waits*: that is what a device listener
    // is - udevd's workers and `udevadm monitor` park here between events and
    // expect to sleep until one arrives. Answering `EAGAIN` anyway sends such a
    // caller round its own loop at full speed, consuming CPU the way a spinlock
    // lost does, and - because udevd's manager and its workers then never settle
    // on a quiet machine it can shut down - it is why a `killall udevd` hung.
    // Only `MSG_DONTWAIT` or `O_NONBLOCK` earns `EAGAIN`, as it does on Linux.
    if !dontwait {
        let waited = wait_for_event(handle);
        if waited != 0 {
            return waited;
        }
    }
    // A datagram is delivered whole or not at all; a caller with a shorter
    // buffer gets what fits, as Linux's datagram sockets do.
    //
    // The bytes are the kernel's legacy uevent block - `add@/devices/...\0`
    // then the `KEY=value\0` entries - with no `struct nlmsghdr` in front.
    // That is deliberate and measured: an attempt to wrap them in a header
    // here made `udevadm monitor` print no more than it did before, and it took
    // the initramfs's own listeners (which read the block directly, and are the
    // reason `/run/udev/data` holds anything at boot) from parsing it at all.
    // The bytes are the kernel's legacy uevent block (`add@/devices/...\0` then
    // the `KEY=value\0` entries) with no `struct nlmsghdr` in front, which is
    // what `nlplug-findfs` reads and what the initramfs depends on: wrapping
    // them in a header was tried, and while `udevd` and `udevadm monitor` went
    // on receiving the same bytes, the initramfs stopped finding its block
    // devices at all. A listener that wants a netlink frame is the open
    // question; the boot is not the place to answer it.
    let Some(message) = (if peek {
        crate::uevent::peek(handle)
    } else {
        crate::uevent::recv(handle)
    }) else {
        return err::EAGAIN;
    };
    let _ = message.seq;
    let event = &message.bytes;
    let n = event.len().min(len);
    unsafe {
        core::ptr::copy_nonoverlapping(event.as_ptr(), buf as *mut u8, n);
    }

    // The `msghdr` write-back below is caller memory too, and `read_msghdr`
    // only ever judged that struct **readable** - so an `msghdr` in a
    // read-only page is `EFAULT` here with the event already taken, which is
    // Linux's own answer for the shape (`probe_netlink_output_slots.c` B2/U3)
    // and the only thing that is not a ring-0 fault.
    if !crate::uaccess::buffer_ok(msghdr, MSGHDR_SIZE, true, from_user) {
        return err::EFAULT;
    }
    // The address the *delivery* says, not the sender's own bind: a kernel
    // event comes from `nl_pid 0` on group 1, a worker's handoff is a
    // unicast that reports the manager's port id and no group, and a
    // broadcast reports the group it went to. Linux fills `msg_name` the
    // same way, and libudev decides whether to trust a message by comparing
    // this port id against the one it was told to expect. `msghdr + 8` is
    // `msg_namelen`, the in-out word the length is written back into.
    if let Err(e) =
        report_netlink_name(name, msghdr + 8, from_user, message.from_pid, message.group)
    {
        return e;
    }

    // Control data, if the caller left room for it: who sent this, in the
    // `SCM_CREDENTIALS` shape every listener here reads. The kernel's own
    // messages carry the all-zero credentials a listener recognises them by,
    // and a peer's carry its real ids - so a message cannot claim an origin it
    // did not come from.
    const SOL_SOCKET: i32 = 1;
    const SCM_CREDENTIALS: i32 = 2;
    const CMSG_HDR: usize = 16;
    const CMSG_LEN: usize = CMSG_HDR + 12; // header + struct ucred
    /// `CMSG_SPACE(struct ucred)` - the padded width Linux reports in
    /// `msg_controllen` once the whole record fits.
    const CMSG_SPACE: usize = 32;
    let control = unsafe { ((msghdr + MSGHDR_CONTROL) as *const usize).read_unaligned() };
    let offered = unsafe { ((msghdr + MSGHDR_CONTROLLEN) as *const usize).read_unaligned() };
    // The record this door owes is `CMSG_LEN` bytes, and Linux's answer for a
    // room that cannot hold all of it is measured row by row from 0 to 34
    // (`docs/notes/probes/probe_netlink_control_room.c`):
    //
    //   * below the 16-byte header: **nothing is written**, `msg_controllen`
    //     reads 0, `MSG_CTRUNC` is set, and the event is delivered;
    //   * from 16 to 27: a record truncated to the room - `cmsg_len` is the
    //     count actually written, `msg_controllen` the same, `MSG_CTRUNC` set;
    //   * from 28: the whole record, `cmsg_len` 28, `msg_controllen`
    //     `min(offered, 32)`, no flag.
    //
    // What this kernel answered before is none of those: a room shorter than
    // the record was `EMSGSIZE` and the event was **lost**, which is no
    // answer Linux gives on this door at all. And the copy itself was
    // unguarded - a caller whose control pointer is unmapped or read-only is
    // delivered with `msg_controllen` 0 and no flag (measured, U1), never a
    // ring-0 fault that takes the machine with it.
    let room = offered.min(CMSG_LEN);
    let writable = control != 0 && crate::uaccess::buffer_ok(control, room, true, from_user);
    let (used, ctrunc) = if control == 0 {
        // No buffer at all with room offered: Linux sets `MSG_CTRUNC` and
        // writes nothing (measured, `msg_control NULL, room 64` -> `rc=133
        // flags=0x8 controllen=0`).
        (0usize, true)
    } else if !writable {
        // A buffer the kernel cannot write: the event is delivered,
        // `msg_controllen` reads 0 and **no** flag is set (measured, U1 and
        // the unix row beside it). Nothing is copied, which is the whole
        // point - the shape that used to fault in ring 0.
        (0usize, false)
    } else if room >= CMSG_HDR {
        let cred = observed_event_cred(message.cred);
        let mut record = [0u8; CMSG_LEN];
        record[0..8].copy_from_slice(&(room as u64).to_ne_bytes()); // cmsg_len
        record[8..12].copy_from_slice(&SOL_SOCKET.to_ne_bytes()); // cmsg_level
        record[12..16].copy_from_slice(&SCM_CREDENTIALS.to_ne_bytes()); // cmsg_type
        record[16..20].copy_from_slice(&(cred.pid as i32).to_ne_bytes());
        record[20..24].copy_from_slice(&cred.uid.to_ne_bytes());
        record[24..28].copy_from_slice(&cred.gid.to_ne_bytes());
        unsafe {
            core::ptr::copy_nonoverlapping(record.as_ptr(), control as *mut u8, room);
        }
        (offered.min(CMSG_SPACE), room < CMSG_LEN)
    } else {
        // Room for less than a header: nothing is written, the cut is
        // reported, and the event still arrives.
        (0usize, true)
    };
    unsafe {
        // The length says what the kernel actually used, so a caller that
        // trusted its own stale `msg_controllen` never walks a control
        // buffer the kernel did not fill.
        ((msghdr + MSGHDR_CONTROLLEN) as *mut usize).write_unaligned(used);
    }

    unsafe {
        // `MSG_TRUNC` is the report a short count cannot make: a block that
        // did not fit. A peek reports it too - the copy was still short even
        // though the event stays queued.
        let mut flags = if n < event.len() { MSG_TRUNC } else { 0 };
        if ctrunc {
            flags |= MSG_CTRUNC;
        }
        ((msghdr + MSGHDR_FLAGS) as *mut i32).write_volatile(flags);
    }
    (if truncate { event.len() } else { n }) as isize
}

// ---------------------------------------------------------------------------
// Shared helpers
// ---------------------------------------------------------------------------

/// The socket handle `fd` names, or the errno for why it does not: `EBADF`
/// for no descriptor, `ENOTSOCK` for one that names a file, pipe or tty.
fn socket_handle_of_fd(fd: i32) -> Result<usize, isize> {
    let file = crate::sched::current_fds()
        .clone_at(fd)
        .map_err(|_| err::EBADF)?;
    let handle = file.inode().socket_handle();
    if handle == 0 {
        return Err(err::ENOTSOCK);
    }
    Ok(handle)
}

/// The open flags of `fd`'s description - where `O_NONBLOCK` lives.
fn fd_status(fd: i32) -> u32 {
    crate::sched::current_fds()
        .clone_at(fd)
        .map(|file| file.status())
        .unwrap_or(0)
}

/// Parse a user `sockaddr_in`. Only `AF_INET` passes; everything else is
/// `EAFNOSUPPORT`, before any byte is trusted.
fn parse_sockaddr_in(ptr: usize, len: usize, from_user: bool) -> Result<IpEndpoint, isize> {
    if ptr == 0 || len < SOCKADDR_IN_LEN {
        return Err(err::EINVAL);
    }
    if !crate::uaccess::buffer_ok(ptr, SOCKADDR_IN_LEN, false, from_user) {
        return Err(err::EFAULT);
    }
    let raw = unsafe { slice::from_raw_parts(ptr as *const u8, SOCKADDR_IN_LEN) };
    let family = u16::from_ne_bytes([raw[0], raw[1]]);
    if family != AF_INET {
        return Err(err::EAFNOSUPPORT);
    }
    let port = u16::from_be_bytes([raw[2], raw[3]]);
    let addr = Ipv4Address::new(raw[4], raw[5], raw[6], raw[7]);
    Ok(IpEndpoint {
        addr: IpAddress::Ipv4(addr),
        port,
    })
}

/// `struct sockaddr_nl`: family, pad, `nl_pid`, `nl_groups` - the 12-byte
/// address a netlink call carries.
///
/// The refusals are Linux's, measured on the uevent family: a length short of
/// the struct is `EINVAL`, and so is a family that is not `AF_NETLINK` - which
/// is *not* what the IPv4 reader answers for a family it does not speak
/// (`EAFNOSUPPORT`), and the difference is visible from a caller that probes.
/// An unreadable pointer is still `EFAULT`.
fn parse_sockaddr_nl(ptr: usize, len: usize, from_user: bool) -> Result<(u32, u32), isize> {
    const SOCKADDR_NL_SIZE: usize = 12;
    if len < SOCKADDR_NL_SIZE {
        return Err(err::EINVAL);
    }
    if ptr == 0 || !crate::uaccess::buffer_ok(ptr, SOCKADDR_NL_SIZE, false, from_user) {
        return Err(err::EFAULT);
    }
    let family = unsafe { (ptr as *const u16).read_unaligned() };
    if family != crate::uevent::AF_NETLINK {
        return Err(err::EINVAL);
    }
    let pid = unsafe { ((ptr + 4) as *const u32).read_unaligned() };
    let groups = unsafe { ((ptr + 8) as *const u32).read_unaligned() };
    Ok((pid, groups))
}

/// Write a `sockaddr_nl` and the length that goes with it - `getsockname`'s
/// answer for a netlink socket, and the `msg_name` a receive fills in.
fn write_sockaddr_nl(ptr: usize, len_ptr: usize, pid: u32, groups: u32) {
    const SOCKADDR_NL_SIZE: usize = 12;
    unsafe {
        let at = |offset: usize| (ptr + offset) as *mut u8;
        (at(0) as *mut u16).write_unaligned(crate::uevent::AF_NETLINK);
        (at(2) as *mut u16).write_unaligned(0); // nl_pad
        (at(4) as *mut u32).write_unaligned(pid); // nl_pid
        (at(8) as *mut u32).write_unaligned(groups); // nl_groups
        if len_ptr != 0 {
            (len_ptr as *mut u32).write_unaligned(SOCKADDR_NL_SIZE as u32);
        }
    }
}

/// Write a `sockaddr_in` and the length that goes with it: the shape
/// `recvfrom`, `getsockname` and `getpeername` owe their callers.
fn write_sockaddr_in(ptr: usize, len_ptr: usize, endpoint: IpEndpoint) -> Result<(), isize> {
    if !crate::uaccess::buffer_ok(ptr, SOCKADDR_IN_LEN, true, true)
        || !crate::uaccess::buffer_ok(len_ptr, 4, true, true)
    {
        return Err(err::EFAULT);
    }
    let mut bytes = [0u8; SOCKADDR_IN_LEN];
    bytes[0..2].copy_from_slice(&AF_INET.to_ne_bytes());
    bytes[2..4].copy_from_slice(&endpoint.port.to_be_bytes());
    // The stack holds only IPv4 addresses today, so the pattern is total;
    // the fallback arm is there for the day smoltcp grows a v6 variant.
    #[allow(unreachable_patterns)]
    let octets = match endpoint.addr {
        IpAddress::Ipv4(v4) => v4.octets(),
        _ => [0, 0, 0, 0],
    };
    bytes[4..8].copy_from_slice(&octets);
    unsafe {
        core::ptr::copy_nonoverlapping(bytes.as_ptr(), ptr as *mut u8, SOCKADDR_IN_LEN);
        (len_ptr as *mut u32).write_volatile(SOCKADDR_IN_LEN as u32);
    }
    Ok(())
}

/// Report a netlink receive's source address into the caller's slots, in the
/// order Linux makes its two stores - and refuse the shapes it refuses.
///
/// Every reading below is `docs/notes/probes/probe_netlink_output_slots.c` on
/// a current host, over a queued `RTM_GETLINK` dump:
///
///   * A receive whose name slot cannot be written is `EFAULT` **and consumes
///     the message** (A1/A2/B1/B2: the front moves from `lo` to `eth0`). That
///     is why this runs *after* the take: refusing up front would keep an
///     answer a caller could never have read, and storing first would fault
///     in ring 0 and take the machine with it.
///   * The **length word is written first** (A1b: with an unmapped `src_addr`
///     the `*src_addrlen` still reads 12; A2b: with an unmapped `src_addrlen`
///     the name buffer is untouched). So a pair whose length slot is
///     unwritable never reaches the name copy at all.
///   * A caller that left no slot is not asking a question: a null `src_addr`
///     touches **neither** slot (A4/B7: the sentinel survives), while
///     `src_addr` set with a null `src_addrlen` is `EFAULT` (A3) - the broken
///     half-pair is the refusal, not the absent one.
///   * The name is copied over **the room the caller offered**, never the
///     whole struct: four bytes over four mapped bytes copies `10 00 00 00`
///     and answers (A5/B5), and zero offered copies nothing and answers even
///     over an unmapped pointer (A6/B3).
fn report_netlink_name(
    name: usize,
    len_ptr: usize,
    from_user: bool,
    pid: u32,
    groups: u32,
) -> Result<(), isize> {
    if name == 0 {
        return Ok(());
    }
    if len_ptr == 0 {
        return Err(err::EFAULT);
    }
    // The in-out length word is read and then written, so both directions
    // must hold - and it is judged before the name, which is what leaves an
    // unwritable length slot's name buffer untouched (A2b).
    if !crate::uaccess::buffer_ok(len_ptr, 4, false, from_user)
        || !crate::uaccess::buffer_ok(len_ptr, 4, true, from_user)
    {
        return Err(err::EFAULT);
    }
    let offered = unsafe { (len_ptr as *const u32).read_unaligned() } as usize;
    unsafe { (len_ptr as *mut u32).write_unaligned(SOCKADDR_NL_LEN as u32) };
    if offered == 0 {
        return Ok(());
    }
    let take = offered.min(SOCKADDR_NL_LEN);
    if !crate::uaccess::buffer_ok(name, take, true, from_user) {
        return Err(err::EFAULT);
    }
    let mut bytes = [0u8; SOCKADDR_NL_LEN];
    bytes[0..2].copy_from_slice(&crate::uevent::AF_NETLINK.to_ne_bytes());
    bytes[4..8].copy_from_slice(&pid.to_ne_bytes());
    bytes[8..12].copy_from_slice(&groups.to_ne_bytes());
    unsafe {
        core::ptr::copy_nonoverlapping(bytes.as_ptr(), name as *mut u8, take);
    }
    Ok(())
}

/// Validate the output slots a `recvfrom`-shaped call will fill, before any
/// packet is consumed: consuming a datagram and then failing to report where
/// it came from would lose information the caller cannot get back.
fn validate_source_slot(src: Option<(usize, usize)>) -> Result<(), isize> {
    let Some((addr_ptr, len_ptr)) = src else {
        return Ok(());
    };
    if addr_ptr == 0 || len_ptr == 0 {
        return Err(err::EFAULT);
    }
    if !crate::uaccess::buffer_ok(addr_ptr, SOCKADDR_IN_LEN, true, true)
        || !crate::uaccess::buffer_ok(len_ptr, 4, true, true)
    {
        return Err(err::EFAULT);
    }
    Ok(())
}

// ---------------------------------------------------------------------------
// socket(), close-time teardown
// ---------------------------------------------------------------------------

/// Is the running caller privileged over the **network namespace it stands
/// in** - Linux's `ns_capable(sock_net(sk)->user_ns, cap)`?
///
/// The question both of this file's raw doors ask, and not the caller's own
/// set: a caller inside a *bare* user namespace, holding the whole set *in it*,
/// is still refused, because the network namespace it is in is the machine's,
/// whose owner is the initial one - and the same caller is served the moment it
/// has made a network namespace of its own, because then the owner is the
/// namespace it stands in. Measured for both doors, in the same three positions
/// (`docs/notes/probes/probe_ns_owner.c` for `AF_PACKET`, `docs/notes/probes/probe_rawip_ns.c`
/// for `AF_INET`'s `SOCK_RAW`): served in the machine's namespaces, `EPERM` in a
/// bare user namespace, served again in one that made its own.
///
/// It lives here rather than in `sched` or `vfs::ns` because the *question* is
/// this family's - a socket's capability - while the two facts it is asked with
/// (whose the namespace is, and whether the caller is privileged over it) are
/// theirs.
fn net_ns_capable(cap: u32) -> bool {
    let owner = crate::vfs::ns::owner_of(
        crate::sched::current_net_ns().unwrap_or_else(crate::vfs::ns::machine_net_id),
    );
    crate::sched::ns_capable_of(&owner, cap)
}

/// `socket(domain, type, protocol)`.
///
/// The type word carries the flag bits Linux lets callers fold in: a DNS
/// resolver asks for `SOCK_NONBLOCK` right in the call, and the flag has to
/// land on the open description as `O_NONBLOCK` or it is lost.
pub(crate) fn handle_socket(args: [usize; 6], _from_user: bool) -> isize {
    let domain = args[0] as u16;

    // Netlink first: it is not a network socket, and a machine with no
    // network card still needs its device events.
    if domain == crate::uevent::AF_NETLINK {
        let typ = (args[1] as u32) & !(SOCK_NONBLOCK | SOCK_CLOEXEC);
        // SOCK_DGRAM is what the uevent listener opens; SOCK_RAW is what
        // busybox `ip` opens for its route dumps.
        if typ != SOCK_DGRAM as u32 && typ != SOCK_RAW as u32 {
            return err::ESOCKTNOSUPPORT;
        }
        // Two protocols exist here: the uevent channel the initramfs's device
        // discovery speaks, and the route half `ip` reads its interfaces
        // through. A caller asking for anything else gets the same answer
        // Linux gives for a protocol a family does not carry.
        match args[2] as u32 {
            crate::uevent::NETLINK_KOBJECT_UEVENT => {}
            crate::net::rtnl::NETLINK_ROUTE => {
                let handle = crate::net::rtnl::open();
                let fd = match crate::vfs::open_inode(Arc::new(NlRouteInode { handle })) {
                    Ok(fd) => fd,
                    Err(e) => return crate::uaccess::err_of(e),
                };
                if (args[1] as u32) & SOCK_NONBLOCK != 0
                    && let Ok(file) = crate::sched::current_fds().clone_at(fd)
                {
                    file.set_status(crate::vfs::file::O_NONBLOCK);
                }
                return fd as isize;
            }
            _ => return err::EPROTONOSUPPORT,
        }
        let handle = crate::uevent::open();
        let fd = match crate::vfs::open_inode(Arc::new(SocketInode { handle })) {
            Ok(fd) => fd,
            Err(e) => return crate::uaccess::err_of(e),
        };
        if (args[1] as u32) & SOCK_NONBLOCK != 0
            && let Ok(file) = crate::sched::current_fds().clone_at(fd)
        {
            file.set_status(crate::vfs::file::O_NONBLOCK);
        }
        return fd as isize;
    }

    // AF_UNIX: the path family, answered by `src/net/unix.rs`. The fd is a
    // `UnixSock` inode - not a network registry entry - because unix sockets
    // must work on a machine with no network card at all, the same reason
    // netlink took its own path through this function.
    if domain == AF_UNIX {
        let raw_type = args[1] as u32;
        let cloexec = raw_type & SOCK_CLOEXEC != 0;
        let nonblock = raw_type & SOCK_NONBLOCK != 0;
        let typ = raw_type & !(SOCK_NONBLOCK | SOCK_CLOEXEC);
        if args[2] != 0 {
            return err::EPROTONOSUPPORT;
        }
        // DGRAM is accepted as a real socket shape, and has to be: musl's
        // `if_nametoindex` opens one as the mere handle for its
        // `SIOCGIFINDEX` ioctl, so a refusal turns every device-name
        // lookup on this kernel into "can't find device". What the family
        // still lacks is the datagram *transfer* - the connectionless send
        // paths are the documented v1 gap.
        //
        // SEQPACKET is accepted for a stronger version of the same reason;
        // see the type's own note above.
        if typ != SOCK_STREAM as u32 && typ != SOCK_DGRAM as u32 && typ != SOCK_SEQPACKET as u32 {
            return err::EOPNOTSUPP;
        }
        let sock = crate::net::unix::alloc(typ as u16);
        let fd = match crate::vfs::open_inode(sock) {
            Ok(fd) => fd,
            Err(e) => return crate::uaccess::err_of(e),
        };
        if nonblock && let Ok(file) = crate::sched::current_fds().clone_at(fd) {
            file.set_status(crate::vfs::file::O_NONBLOCK);
            // The datagram doors park on the socket's own flag, so an
            // `O_NONBLOCK` named at creation has to reach it here - the
            // same sync `F_SETFL` and `FIONBIO` do later.
            if let Some(sock) = file.inode().as_any().downcast_ref::<UnixSock>() {
                sock.set_nonblocking(true);
            }
        }
        if cloexec {
            let _ = crate::sched::current_fds().fd_flags_set(fd, crate::vfs::file::FD_CLOEXEC);
        }
        return fd as isize;
    }

    // AF_VSOCK: the guest-to-host family, answered by `src/net/vsock.rs`
    // over the virtio socket device. It takes its own path for the same
    // reason AF_UNIX and netlink did: a machine with no network card still
    // runs the family, and a machine with no socket device answers the
    // family refusal - EAFNOSUPPORT - rather than ENETDOWN.
    if domain == crate::net::vsock::AF_VSOCK {
        let raw_type = args[1] as u32;
        let cloexec = raw_type & SOCK_CLOEXEC != 0;
        let nonblock = raw_type & SOCK_NONBLOCK != 0;
        let typ = raw_type & !(SOCK_NONBLOCK | SOCK_CLOEXEC);
        if args[2] != 0 {
            return err::EPROTONOSUPPORT;
        }
        if typ != SOCK_STREAM as u32 {
            // DGRAM and SEQPACKET over vsock answer the refusal the family
            // has no machinery for, the same spelling AF_UNIX uses.
            return err::EOPNOTSUPP;
        }
        let Some(sock) = crate::net::vsock::alloc(typ as u16) else {
            return err::EAFNOSUPPORT;
        };
        let fd = match crate::vfs::open_inode(sock) {
            Ok(fd) => fd,
            Err(e) => return crate::uaccess::err_of(e),
        };
        if nonblock && let Ok(file) = crate::sched::current_fds().clone_at(fd) {
            file.set_status(crate::vfs::file::O_NONBLOCK);
        }
        if cloexec {
            let _ = crate::sched::current_fds().fd_flags_set(fd, crate::vfs::file::FD_CLOEXEC);
        }
        return fd as isize;
    }

    // AF_PACKET: the link layer, answered by `src/net/packet.rs`. Its own
    // path for the same reason the other registry-free families took one:
    // this family works *before* the machine has an address - that is the
    // whole reason for it - and what it needs from the stack is the NIC,
    // not the IP layer's cooperation.
    if domain == crate::link::AF_PACKET {
        // Every packet socket needs `CAP_NET_RAW`, `SOCK_DGRAM` included:
        // measured on the host, an unprivileged caller is refused `EPERM` for
        // both types. It is asked before this family's own refusal of an
        // unsupported type, so a lowered caller hears `EPERM` for any type -
        // Linux's observable answer.
        //
        // Asked of the **network namespace's** owner, not the caller's own:
        // Linux's `ns_capable(sock_net(sk)->user_ns, CAP_NET_RAW)`, measured
        // (`docs/notes/probes/probe_ns_owner.c`) - a caller inside a *bare* user
        // namespace is refused, because the network namespace it is in is still
        // the machine's, while one that made a network namespace of its own is
        // served, because that one's owner is the caller.
        if !net_ns_capable(crate::cred::CAP_NET_RAW) {
            return err::EPERM;
        }
        let raw_type = args[1] as u32;
        let nonblock = raw_type & SOCK_NONBLOCK != 0;
        let cloexec = raw_type & SOCK_CLOEXEC != 0;
        let typ = raw_type & !(SOCK_NONBLOCK | SOCK_CLOEXEC);
        // The two shapes a packet socket comes in: `SOCK_DGRAM` (payload in,
        // header built by the kernel) and `SOCK_RAW` (frame in, frame out,
        // header on both). Any other type is `ESOCKTNOSUPPORT`, measured on the
        // host (94 for `SOCK_STREAM`/`SOCK_SEQPACKET`/`SOCK_RDM`), not the
        // `EOPNOTSUPP` this door used to give every non-`SOCK_DGRAM` type.
        if typ != SOCK_DGRAM as u32 && typ != SOCK_RAW as u32 {
            return err::ESOCKTNOSUPPORT;
        }
        let sock = crate::net::packet::open(args[2] as u16, typ == SOCK_RAW as u32);
        let fd = match crate::vfs::open_inode(sock) {
            Ok(fd) => fd,
            Err(e) => return crate::uaccess::err_of(e),
        };
        if nonblock && let Ok(file) = crate::sched::current_fds().clone_at(fd) {
            file.set_status(crate::vfs::file::O_NONBLOCK);
        }
        if cloexec {
            let _ = crate::sched::current_fds().fd_flags_set(fd, crate::vfs::file::FD_CLOEXEC);
        }
        return fd as isize;
    }

    if domain != AF_INET && domain != AF_INET6 {
        return err::EAFNOSUPPORT;
    }
    let raw_type = args[1] as u32;
    let nonblock = raw_type & SOCK_NONBLOCK != 0;
    let _ = raw_type & SOCK_CLOEXEC != 0;
    let typ = (raw_type & !(SOCK_NONBLOCK | SOCK_CLOEXEC)) as u16;
    let protocol = args[2] as u32;

    // A raw socket needs `CAP_NET_RAW`, and Linux asks for it *before* it looks
    // at the protocol: measured on the host (`docs/notes/probes/probe_rawip.c`, a
    // caller that has dropped to an unprivileged id), ICMP, TCP and a protocol
    // number nothing has are *all* `EPERM`. So the gate is not something a caller
    // can read off one refusal's errno.
    //
    // Asked of the **network namespace's** owner, the same question and the same
    // walk as `AF_PACKET`'s gate above - Linux's
    // `ns_capable(sock_net(sk)->user_ns, CAP_NET_RAW)` - where this door asked
    // the caller's own effective set until 2026-10-18. The two answers differ
    // exactly where the namespace does: measured in the same three positions for
    // this door (`docs/notes/probes/probe_rawip_ns.c`, Linux 7.2.9), the machine's root
    // is served, a caller inside a *bare* user namespace holding the whole set
    // *in it* is `EPERM`, and the same caller is served once it has made a
    // network namespace of its own.
    if typ == SOCK_RAW && !net_ns_capable(crate::cred::CAP_NET_RAW) {
        return err::EPERM;
    }

    let protocol_matches = match typ {
        SOCK_STREAM => protocol == 0 || protocol == IPPROTO_TCP,
        SOCK_DGRAM => protocol == 0 || protocol == IPPROTO_UDP,
        // Raw sockets: IPPROTO_ICMP (1) is what `ping` needs, and IPPROTO_RAW
        // (255) is what a DHCP client needs - a packet with the *caller's* own IP
        // header, which is how a client asks for an address before it has one.
        // Protocol 0 is allowed too: Linux defaults to the "raw" protocol for
        // the family, which for AF_INET is ICMP.
        SOCK_RAW => protocol == 0 || protocol == IPPROTO_ICMP || protocol == IPPROTO_RAW,
        _ => return err::ESOCKTNOSUPPORT,
    };
    if !protocol_matches {
        return err::EPROTONOSUPPORT;
    }

    let handle = match super::alloc_socket(domain, typ, protocol) {
        Ok(handle) => handle,
        Err(e) => return e,
    };
    // A wildcard door is put on the seam's list as soon as it exists, rather
    // than looked up per frame: the seam runs inside the stack's poll and
    // cannot walk the registry to find one (§4.5).
    if typ == SOCK_RAW && protocol == IPPROTO_RAW {
        open_raw_door(handle);
    }
    let fd = match crate::vfs::open_inode(Arc::new(SocketInode { handle })) {
        Ok(fd) => fd,
        Err(e) => return crate::uaccess::err_of(e),
    };
    if nonblock && let Ok(file) = crate::sched::current_fds().clone_at(fd) {
        file.set_status(crate::vfs::file::O_NONBLOCK);
    }
    fd as isize
}

/// The last close of a socket: tear the channel down.
///
/// Called with a description whose registry slot is being emptied. "Last" is
/// a strong-count question - a `dup`'d fd or a fork's copy holds another
/// reference to the same description, and the socket lives until the last
/// one of those is gone. This runs after the table entry is removed, so a
/// count of one means the reference in hand is the only one left.
pub(crate) fn close_last_socket(file: &Arc<crate::vfs::File>) {
    // A unix socket needs no close hook here: its registry slot is weak
    // and its drop is the retirement, so the last Arc away - this
    // table's, an epoll interest list's, whoever's - is the whole of its
    // death, whichever path let it go.
    //
    // A vsock socket retires by its own registry id: the device is told -
    // the connection reset, the listener's port unlistened - and the slot
    // goes empty.
    // A packet socket retires from the tap's list on its last close; the
    // queue itself goes with the Arc, and the weak registry entry is what
    // must stop receiving frames.
    if let Some(sock) = file.inode().as_any().downcast_ref::<PacketSock>() {
        if Arc::strong_count(file) == 1 {
            crate::net::packet::retire_for(sock);
        }
        return;
    }
    let vsock_id = file.inode().vsock_id();
    if vsock_id != 0 {
        if Arc::strong_count(file) == 1 {
            crate::net::vsock::release(vsock_id);
        }
        return;
    }
    let handle = file.inode().socket_handle();
    if handle == 0 || Arc::strong_count(file) != 1 {
        return;
    }
    super::free_entry(handle);
}

/// Batch form of [`close_last_socket`] for process exit: every description
/// of the dying process, possibly naming the same socket through several
/// fds. A socket goes only when the batch holds *all* of its references.
///
/// Registered with `sched::exit` by the boot sequence rather than called by name
/// from the teardown, so the scheduler stops naming this module (`NOTES.md`
/// §11.1.3). The exiting thread group is ignored: a socket belongs to the
/// descriptor table it is in, not to an identity.
pub fn close_sockets_at_exit(files: &[Arc<crate::vfs::File>], _owner: u32) {
    let mut closed: Vec<usize> = Vec::new();
    for file in files {
        // Unix sockets need no pass here at all: their registry slots are
        // weak and their drop retires them, so the batch's own drop -
        // `queue_release`, then the scheduler's drain - is what ends them,
        // in the same moment it ends the epoll instances holding
        // references to them. A count gate in this loop was the earlier
        // design, and an epoll entry watching its own listener (every
        // daemon's shape) made it read "someone still owns this" on the
        // day the owner died, leaving the listener answering connects for
        // ever.
        // Vsock sockets retire by their registry id, on the same
        // last-reference rule, with their own tag bit in the dedup list -
        // the other id space this loop walks.
        let vsock_id = file.inode().vsock_id();
        if vsock_id != 0 {
            const VSOCK_TAG: usize = 1 << 41;
            if closed.contains(&(vsock_id | VSOCK_TAG)) {
                continue;
            }
            let ptr = Arc::as_ptr(file) as *const ();
            let total = Arc::strong_count(file);
            let in_batch = files
                .iter()
                .filter(|other| Arc::as_ptr(other) as *const () == ptr)
                .count();
            if total == in_batch {
                closed.push(vsock_id | VSOCK_TAG);
                crate::net::vsock::release(vsock_id);
            }
            continue;
        }
        let handle = file.inode().socket_handle();
        if handle == 0 || closed.contains(&handle) {
            continue;
        }
        let ptr = Arc::as_ptr(file) as *const ();
        let total = Arc::strong_count(file);
        let in_batch = files
            .iter()
            .filter(|other| Arc::as_ptr(other) as *const () == ptr)
            .count();
        if total == in_batch {
            super::free_entry(handle);
            closed.push(handle);
        }
    }
}

// ---------------------------------------------------------------------------
// connect
// ---------------------------------------------------------------------------

/// `connect(fd, addr, addrlen)`.
///
/// A stream socket starts its handshake here and, unless the caller asked
/// for non-blocking, finishes it in a poll loop. A datagram socket just
/// pins its peer: every later `send` is aimed at it without further ado,
/// which is the whole of what UDP `connect` means.
pub(crate) fn handle_connect(args: [usize; 6], from_user: bool) -> isize {
    let fd = args[0] as i32;
    // A unix socket's connect is a path: resolve, hand the listener's
    // queue the handshake. The whole act is `unix::connect_path`.
    if let Ok(file) = crate::sched::current_fds().clone_at(fd) {
        if let Some(sock) = file.inode().as_any().downcast_ref::<UnixSock>() {
            let raw = match read_sockaddr_un(args[1], args[2], from_user) {
                Ok(raw) => raw,
                Err(e) => return e,
            };
            let nonblock = fd_status(fd) & crate::vfs::file::O_NONBLOCK != 0;
            return match crate::net::unix::sockaddr_un_addr(&raw) {
                Ok(crate::net::unix::UnixAddrParse::Name(crate::net::unix::UnixAddr::Path(
                    path,
                ))) => crate::net::unix::connect_path(sock, &path, nonblock),
                Ok(crate::net::unix::UnixAddrParse::Name(
                    crate::net::unix::UnixAddr::Abstract(name),
                )) => crate::net::unix::connect_named(sock, &name, nonblock),
                // Nothing to connect *to*: Linux refuses this one rather than
                // making a name up, which is the other half of `bind`'s
                // `addrlen == 2` (measured: EINVAL).
                Ok(crate::net::unix::UnixAddrParse::Autobind) => err::EINVAL,
                Err(e) => e,
            };
        }
        // A vsock socket's connect is a CID and a port: send the request,
        // then drive the handshake through the events the service task
        // routes, unless the caller asked not to wait.
        if let Some(sock) = file.inode().as_any().downcast_ref::<VsockSock>() {
            let (cid, port) =
                match crate::net::vsock::parse_sockaddr_vm(args[1], args[2], from_user) {
                    Ok(pair) => pair,
                    Err(e) => return e,
                };
            let nonblock = fd_status(fd) & crate::vfs::file::O_NONBLOCK != 0;
            return crate::net::vsock::connect(sock, cid, port, nonblock);
        }
    }
    let handle = match socket_handle_of_fd(fd) {
        Ok(handle) => handle,
        Err(e) => return e,
    };
    let endpoint = match parse_sockaddr_in(args[1], args[2], from_user) {
        Ok(endpoint) => endpoint,
        Err(e) => return e,
    };
    let nonblock = fd_status(fd) & crate::vfs::file::O_NONBLOCK != 0;

    // The IPv6 stub has no route to anywhere: connect fails exactly the way
    // it does on a Linux box with no IPv6 route, and the caller moves on to
    // the next address in its list.
    let v6 = super::with(handle, |_, entry| matches!(entry.channel, Channel::Inet6));
    if v6.unwrap_or(false) {
        return err::ENETUNREACH;
    }

    let typ = super::with(handle, |_, entry| entry.typ);
    match typ {
        Some(SOCK_STREAM) => connect_tcp(handle, endpoint, nonblock),
        Some(SOCK_DGRAM) => {
            let pinned = super::with(handle, |_, entry| {
                if let Channel::Udp { peer, .. } = &mut entry.channel {
                    *peer = Some(endpoint);
                }
            });
            match pinned {
                Some(()) => 0,
                None => err::EBADF,
            }
        }
        Some(_) => err::EINVAL,
        None => err::EBADF,
    }
}

/// Drive a TCP handshake to completion.
fn connect_tcp(handle: usize, endpoint: IpEndpoint, nonblock: bool) -> isize {
    // First step: with the lock held, kick off the handshake. Everything
    // after that needs the network to answer, and the network answers on
    // poll ticks - so the lock is dropped for every one of those.
    let started = super::with(handle, |stack, entry| {
        stack.poll_once();
        let Channel::Tcp {
            home,
            handle: sock_handle,
            local,
            ..
        } = &mut entry.channel
        else {
            return Err(err::ENOTSOCK);
        };
        // The destination decides which interface carries this socket - the
        // first address a connecting socket is given, and the same rule a
        // `bind` applies. Free here for the same reason: nothing has used the
        // socket yet.
        let want = super::home_of(endpoint.addr);
        if stack
            .settle_tcp(
                home,
                sock_handle,
                want,
                super::tcp_rx_bytes(entry.opts.rcvbuf),
            )
            .is_none()
        {
            return Err(err::ENOBUFS);
        }
        // The source port is settled before the socket is borrowed: drawing
        // an ephemeral port needs the whole stack, and the borrow of the
        // socket would be in the way.
        let port = match *local {
            Some(local) if local.port != 0 => local.port,
            _ => stack.ephemeral(),
        };
        let sock = stack
            .sockets_mut(*home)
            .get_mut::<tcp::Socket>(*sock_handle);
        match sock.state() {
            tcp::State::Established | tcp::State::SynReceived => return Err(err::EISCONN),
            tcp::State::Closed => {}
            _ => return Err(err::EALREADY),
        }
        // The smoltcp connect refuses port 0, so there is no "let it pick" -
        // the ephemeral allocation is ours to do, as it is on Linux.
        let local = IpListenEndpoint { addr: None, port };
        match stack.tcp_connect(*home, *sock_handle, endpoint, local) {
            Ok(()) => Ok(()),
            Err(tcp::ConnectError::InvalidState) => Err(err::EALREADY),
            Err(tcp::ConnectError::Unaddressable) => Err(err::EADDRNOTAVAIL),
        }
    });
    match started {
        Some(Ok(())) => {}
        Some(Err(e)) => return e,
        None => return err::EBADF,
    }
    if nonblock {
        // Started, not finished - the shape a non-blocking connect promises.
        return err::EINPROGRESS;
    }

    // The handshake loop. A reset closes the socket (state back to Closed);
    // thirty seconds of silence is what Linux answers ETIMEDOUT for. The wait
    // and its expiry check read one clock - `since_boot_nanos` - because the
    // tick counter's lag behind it is how a wait once spun against its own
    // deadline (§6.23).
    let deadline = crate::hal::since_boot_nanos().saturating_add(30 * crate::hal::ns_per_tick());
    loop {
        let step = super::with(handle, |stack, entry| {
            stack.poll_once();
            let Channel::Tcp {
                home,
                handle: sock_handle,
                connected,
                ..
            } = &mut entry.channel
            else {
                return Err(err::ENOTSOCK);
            };
            let sock = stack
                .sockets_mut(*home)
                .get_mut::<tcp::Socket>(*sock_handle);
            match sock.state() {
                tcp::State::Established | tcp::State::SynReceived => {
                    // The handshake completed: this socket is a connection
                    // now, and the record outlives it - see `Channel::Tcp`'s
                    // `connected`.
                    *connected = true;
                    Ok(true)
                }
                tcp::State::Closed => Err(err::ECONNREFUSED),
                _ => Ok(false),
            }
        });
        match step {
            Some(Ok(true)) => return 0,
            Some(Ok(false)) => {}
            Some(Err(e)) => return e,
            None => return err::EBADF,
        }
        if crate::sched::has_deliverable_signal() {
            return err::EINTR;
        }
        // Park until the handshake moves: the state leaves `SynSent` - either
        // the reply arrived, or the peer refused and the socket is `Closed`
        // again - or the thirty seconds run out, whichever comes first. The
        // wake comes from the stack's polls (the service task's each tick,
        // and every inline poll in between), and the condition re-checks with
        // one final poll inside the scheduler's critical section before it
        // sleeps, so the reply cannot slip past the park.
        let moved = || {
            super::with(handle, |stack, entry| {
                stack.poll_once();
                let Channel::Tcp {
                    home,
                    handle: sock_handle,
                    ..
                } = &entry.channel
                else {
                    return true;
                };
                let state = stack
                    .sockets_mut(*home)
                    .get_mut::<tcp::Socket>(*sock_handle)
                    .state();
                !matches!(state, tcp::State::SynSent)
            })
            .unwrap_or(true)
        };
        let me = crate::sched::current();
        super::subscribe(me);
        let end = crate::sched::block_until_nanos(moved, deadline);
        super::unsubscribe(me);
        match end {
            crate::sched::WaitEnd::Interrupted => return err::EINTR,
            crate::sched::WaitEnd::Deadline => return err::ETIMEDOUT,
            crate::sched::WaitEnd::Condition => {}
        }
    }
}

// ---------------------------------------------------------------------------
// send family
// ---------------------------------------------------------------------------

/// `sendto(fd, buf, len, flags, addr, addrlen)` - and `send` with a null
/// address, which is the same call with no per-call destination.
pub(crate) fn handle_sendto(args: [usize; 6], from_user: bool) -> isize {
    let fd = args[0] as i32;
    let (buf, len) = (args[1], args[2]);
    // A device-event socket's write side: udev's manager hands an event to one
    // worker by unicasting to that worker's port id, and publishes the
    // processed device to the group its listeners joined. The payload is opaque
    // - libudev defines it - and the address is the 12-byte `sockaddr_nl`, which
    // is why this has to come before the IPv4 tail (see `uevent_handle_of_fd`).
    if let Some(handle) = uevent_handle_of_fd(fd) {
        if !crate::uaccess::buffer_ok(buf, len, false, from_user) {
            return err::EFAULT;
        }
        let dest = if args[4] != 0 {
            match parse_sockaddr_nl(args[4], args[5], from_user) {
                Ok(pair) => Some(pair),
                Err(e) => return e,
            }
        } else {
            None
        };
        let data = unsafe { slice::from_raw_parts(buf as *const u8, len) };
        let (cred, _) = task_identity();
        return crate::uevent::send(handle, dest, data, cred);
    }
    // A route-netlink socket takes the payload whole: the netlink message
    // protocol lives in the data, and the destination sockaddr is the
    // kernel's own netlink address, not one to parse as an IP endpoint.
    if let Some(handle) = rtnl_handle_of_fd(fd) {
        if !crate::uaccess::buffer_ok(buf, len, false, from_user) {
            return err::EFAULT;
        }
        let data = unsafe { slice::from_raw_parts(buf as *const u8, len) };
        return crate::net::rtnl::send(handle, data);
    }
    // A packet socket's send: the destination is a `sockaddr_ll` - a MAC on
    // the link, not an endpoint in the stack. The two shapes differ here. A
    // `SOCK_DGRAM` send hands the kernel a payload and the header is the
    // kernel's to build, which is what `parse_sll_from_user` here makes the
    // caller name instead of writing. A `SOCK_RAW` send carries the caller's
    // own Ethernet header: the bytes go to the device untouched (the header's
    // destination names the frame, not `sll_addr` - measured), the only check
    // is that a header is there to send, and the `sockaddr_ll` is still
    // required because the frame alone cannot name the interface (`ENXIO`
    // without one, measured).
    if let Ok(file) = crate::sched::current_fds().clone_at(fd)
        && let Some(sock) = file.inode().as_any().downcast_ref::<PacketSock>()
    {
        if !crate::uaccess::buffer_ok(buf, len, false, from_user) {
            return err::EFAULT;
        }
        let data = unsafe { slice::from_raw_parts(buf as *const u8, len) };
        if sock.is_raw() {
            if args[4] == 0 {
                return err::ENXIO;
            }
            // Parsed for its shape only - a short or wrong-family address is
            // `EINVAL` - because the frame's own header, not this, names the
            // destination.
            if let Err(e) = crate::net::packet::parse_sll_from_user(args[4], args[5], from_user) {
                return e;
            }
            return match crate::net::packet::send_raw(data) {
                Ok(n) => n as isize,
                Err(e) => e,
            };
        }
        let dst = if args[4] != 0 {
            match crate::net::packet::parse_sll_from_user(args[4], args[5], from_user) {
                Ok(sll) => {
                    // The send side reads only the address: `sll_hatype` is
                    // the bind's business on Linux too. A six-byte address
                    // is the destination; none means the broadcast this
                    // client without one is asking for.
                    if sll.halen > 6 {
                        return err::EINVAL;
                    }
                    let mut mac = [0xffu8; 6];
                    if sll.halen == 6 {
                        mac.copy_from_slice(&sll.addr[..6]);
                    }
                    mac
                }
                Err(e) => return e,
            }
        } else {
            [0xffu8; 6]
        };
        return match crate::net::packet::send(sock, dst, data) {
            Ok(n) => n as isize,
            Err(e) => e,
        };
    }
    // A unix *datagram* send is the one send whose destination is a name,
    // so it cannot come through the channel doors - an unconnected
    // datagram socket has no channel, and `channel_of_fd` below would
    // report it as no socket at all. The name, when the caller gives one,
    // is a `sockaddr_un`; when it does not, the send is aimed at the peer
    // a previous `connect` pinned, and without either it is `ENOTCONN`.
    if let Ok(file) = crate::sched::current_fds().clone_at(fd)
        && let Some(sock) = file.inode().as_any().downcast_ref::<UnixSock>()
        && sock.carries_messages()
    {
        if !crate::uaccess::buffer_ok(buf, len, false, from_user) {
            return err::EFAULT;
        }
        let data = unsafe { slice::from_raw_parts(buf as *const u8, len) };
        let dest = if args[4] != 0 {
            if sock.ignores_send_address() {
                if let Err(e) = copy_send_address(args[4], args[5], from_user) {
                    return e;
                }
                None
            } else {
                let raw = match read_sockaddr_un(args[4], args[5], from_user) {
                    Ok(raw) => raw,
                    Err(e) => return e,
                };
                match crate::net::unix::sockaddr_un_addr(&raw) {
                    Ok(crate::net::unix::UnixAddrParse::Name(addr)) => Some(addr),
                    // `addrlen` of just the family: Linux's `unix_mkname` refuses
                    // anything at or below `offsetof(sun_path)`, so every door
                    // *except* `bind` answers `EINVAL` (measured for `connect`,
                    // `sendto`; `bind` autobinds).
                    Ok(crate::net::unix::UnixAddrParse::Autobind) => return err::EINVAL,
                    Err(e) => return e,
                }
            }
        } else {
            None
        };
        return crate::net::unix::send_dgram(sock, data, dest.as_ref(), Vec::new());
    }
    // A sequenced-packet socket with no peer is still a message socket, but
    // there is nowhere for the message to go. Linux drops the destination
    // before the shared send looks at it (measured: no name, a live name, a
    // dead name, a regular file and a family-only address all answer
    // `ENOTCONN`), while the syscall layer's own copy still runs first: a bad
    // pointer is `EFAULT` and an `addrlen` beyond `sockaddr_storage` is
    // `EINVAL`. The byte doors below are right for a *paired* socket; this
    // shape would otherwise fall through to `ENOTSOCK`.
    if let Ok(file) = crate::sched::current_fds().clone_at(fd)
        && let Some(sock) = file.inode().as_any().downcast_ref::<UnixSock>()
        && sock.unconnected_seqpacket()
    {
        // A NULL address is "no name", whatever the length says: Linux's
        // `__sys_sendto` skips the copy entirely when the pointer is NULL
        // (measured: NULL with `addrlen` 16 is `ENOTCONN`, not `EFAULT`).
        if args[4] != 0
            && let Err(e) = copy_send_address(args[4], args[5], from_user)
        {
            return e;
        }
        return err::ENOTCONN;
    }
    // A connected pair's end: the send *is* a write. There is no destination
    // to parse and no control data this kernel carries, so the whole of the
    // call is the bytes; a caller that names a destination on a connected
    // socket is told so, as Linux does.
    if let Some(file) = channel_of_fd(fd) {
        if !crate::uaccess::buffer_ok(buf, len, false, from_user) {
            return err::EFAULT;
        }
        if args[4] != 0 {
            return err::EISCONN;
        }
        if dontwait(fd, args[3]) && !file.inode().poll_ready().write {
            return err::EAGAIN;
        }
        let data = unsafe { slice::from_raw_parts(buf as *const u8, len) };
        return match file.write(data) {
            Ok(n) => n as isize,
            Err(crate::vfs::VfsError::BrokenPipe) => {
                // A stream whose peer is gone: `EPIPE`, and the `SIGPIPE`
                // Unix raises inside the send unless `MSG_NOSIGNAL` asked it
                // not to (measured, `docs/notes/probes/probe_sigpipe2.c`).
                raise_send_sigpipe(args[3]);
                err::EPIPE
            }
            Err(e) => crate::uaccess::err_of(e),
        };
    }
    // A vsock socket: the send is a protocol packet, chunked and
    // credit-checked by the device, not a write into a pipe of the
    // kernel's. A connected stream has no per-call destination, and a
    // caller that names one is told so - the same answer the channel
    // above gives.
    if let Ok(file) = crate::sched::current_fds().clone_at(fd)
        && let Some(sock) = file.inode().as_any().downcast_ref::<VsockSock>()
    {
        if !crate::uaccess::buffer_ok(buf, len, false, from_user) {
            return err::EFAULT;
        }
        if args[4] != 0 {
            return err::EISCONN;
        }
        let data = unsafe { slice::from_raw_parts(buf as *const u8, len) };
        let nonblock = dontwait(fd, args[3]);
        return match crate::net::vsock::send_blocking(sock, data, nonblock) {
            Ok(n) => n as isize,
            Err(e) => e,
        };
    }
    let handle = match socket_handle_of_fd(fd) {
        Ok(handle) => handle,
        Err(e) => return e,
    };
    if !crate::uaccess::buffer_ok(buf, len, false, from_user) {
        return err::EFAULT;
    }
    let data = unsafe { slice::from_raw_parts(buf as *const u8, len) };
    // The destination's port is nothing to a raw IP socket - the packet it
    // names carries its own protocol header - and Linux knows that: `ip_send_
    // msg` reads only `sin_addr` for `SOCK_RAW`, and a caller may leave the
    // whole address out (`NULL`) when the packet's own header says where it
    // goes. A raw channel therefore reads family and address through the same
    // parser but ignores what it would make of the port; every other type
    // keeps the parse exactly as it was. (The shape this answers for is
    // busybox's `udhcpc`: its renewal names `sockaddr_in{AF_INET, 0, server}`
    // with no port at all.)
    let dst = if args[4] != 0 {
        match parse_sockaddr_in(args[4], args[5], from_user) {
            Ok(endpoint) => Some(endpoint),
            Err(e) => return e,
        }
    } else {
        None
    };
    // `MSG_DONTWAIT` on the send must earn `EAGAIN` from a full queue, not
    // block: the wait decision reads the call flags too, like the receive side.
    let nonblock = dontwait(fd, args[3]);
    let answer = send_common(handle, data, dst, nonblock);
    // A stream with no connection to send into answers EPIPE from
    // `send_common`, and Linux raises `SIGPIPE` for it inside the call -
    // `MSG_NOSIGNAL` is the caller's way out.
    if answer == err::EPIPE {
        raise_send_sigpipe(args[3]);
    }
    answer
}

/// `sendmsg(fd, msghdr, flags)` - scatter-gather send. The iovecs are
/// collected into one buffer (the stack wants contiguous bytes anyway) and
/// the destination comes from `msg_name`, if there is one.
pub(crate) fn handle_sendmsg(args: [usize; 6], from_user: bool) -> isize {
    let fd = args[0] as i32;
    // The device-event socket in scatter-gather form, which is the call udev's
    // manager actually makes: `sendmsg` with the device's properties in one
    // iovec and the worker's address in `msg_name`. Both iovecs and the header
    // are read the same way the other families read them.
    if let Some(handle) = uevent_handle_of_fd(fd) {
        let (name, namelen, iov, iovlen) = match read_msghdr(args[1], from_user) {
            Ok(fields) => fields,
            Err(e) => return e,
        };
        let dest = if name != 0 {
            match parse_sockaddr_nl(name, namelen as usize, from_user) {
                Ok(pair) => Some(pair),
                Err(e) => return e,
            }
        } else {
            None
        };
        let mut data: Vec<u8> = Vec::new();
        if let Err(e) = gather_iovecs(iov, iovlen, from_user, &mut data) {
            return e;
        }
        let (cred, _) = task_identity();
        return crate::uevent::send(handle, dest, &data, cred);
    }
    if let Some(handle) = rtnl_handle_of_fd(fd) {
        let (_name, _namelen, iov, iovlen) = match read_msghdr(args[1], from_user) {
            Ok(fields) => fields,
            Err(e) => return e,
        };
        let mut data: Vec<u8> = Vec::new();
        if let Err(e) = gather_iovecs(iov, iovlen, from_user, &mut data) {
            return e;
        }
        return crate::net::rtnl::send(handle, &data);
    }
    // A sequenced-packet socket with no peer: `ENOTCONN`, whatever the name
    // says. Unlike `sendto`, the generic sendmsg layer does not bound
    // `msg_namelen` to `sockaddr_storage` (measured: 129 bytes still answers
    // `ENOTCONN`), but it does import the address bytes, the iovec array and
    // the control buffer, and an unreadable one is `EFAULT`. It does not touch
    // the buffers the iovec entries point at (a bad iovec base is
    // `ENOTCONN`), because no peer consumes them.
    if let Ok(file) = crate::sched::current_fds().clone_at(fd)
        && let Some(sock) = file.inode().as_any().downcast_ref::<UnixSock>()
        && sock.unconnected_seqpacket()
    {
        let (name, namelen, iov, iovlen) = match read_msghdr(args[1], from_user) {
            Ok(fields) => fields,
            Err(e) => return e,
        };
        // A NULL name pointer is "no name", whatever `msg_namelen` says
        // (measured: NULL with a length of 16 is `ENOTCONN`).
        if name != 0
            && namelen != 0
            && !crate::uaccess::buffer_ok(name, namelen as usize, false, from_user)
        {
            return err::EFAULT;
        }
        if iovlen > IOV_MAX {
            return err::EMSGSIZE;
        }
        if iovlen != 0
            && (iov == 0 || !crate::uaccess::buffer_ok(iov, iovlen * 16, false, from_user))
        {
            return err::EFAULT;
        }
        let (control, clen) = unsafe {
            (
                ((args[1] + MSGHDR_CONTROL) as *const usize).read_unaligned(),
                ((args[1] + MSGHDR_CONTROLLEN) as *const usize).read_unaligned(),
            )
        };
        if control != 0 && clen != 0 && !crate::uaccess::buffer_ok(control, clen, false, from_user)
        {
            return err::EFAULT;
        }
        return err::ENOTCONN;
    }
    // The message form of `sendmsg`: gather the iovecs, take the
    // destination from `msg_name` if there is one, and hand the whole to
    // the same single-message send `sendto` reaches. Control data rides the
    // message: descriptors named as `SCM_RIGHTS` are collected now and
    // installed by the receive that takes this message, which is the shape
    // a named sequenced-packet connection (udev's control socket) uses.
    if let Ok(file) = crate::sched::current_fds().clone_at(fd)
        && let Some(sock) = file.inode().as_any().downcast_ref::<UnixSock>()
        && sock.carries_messages()
    {
        let (name, namelen, iov, iovlen) = match read_msghdr(args[1], from_user) {
            Ok(fields) => fields,
            Err(e) => return e,
        };
        let dest = if name != 0 {
            if sock.ignores_send_address() {
                if let Err(e) = copy_send_address(name, namelen as usize, from_user) {
                    return e;
                }
                None
            } else {
                let raw = match read_sockaddr_un(name, namelen as usize, from_user) {
                    Ok(raw) => raw,
                    Err(e) => return e,
                };
                match crate::net::unix::sockaddr_un_addr(&raw) {
                    Ok(crate::net::unix::UnixAddrParse::Name(addr)) => Some(addr),
                    Ok(crate::net::unix::UnixAddrParse::Autobind) => return err::EINVAL,
                    Err(e) => return e,
                }
            }
        } else {
            None
        };
        let fds = match unsafe { collect_scm_rights(args[1], from_user) } {
            Ok(fds) => fds,
            Err(e) => return e,
        };
        let mut data: Vec<u8> = Vec::new();
        if let Err(e) = gather_iovecs(iov, iovlen, from_user, &mut data) {
            return e;
        }
        return crate::net::unix::send_dgram(sock, &data, dest.as_ref(), fds);
    }
    // A connected pair's end, in scatter-gather form: gather, then write.
    // No name is legal to send to, but an `SCM_RIGHTS` control buffer names
    // descriptors to hand across - the one thing a stream channel carries
    // beside its bytes. A caller that set `msg_name` is still told so.
    if let Some(file) = channel_of_fd(fd) {
        let (name, _namelen, iov, iovlen) = match read_msghdr(args[1], from_user) {
            Ok(fields) => fields,
            Err(e) => return e,
        };
        if name != 0 {
            return err::EISCONN;
        }
        let fds = match unsafe { collect_scm_rights(args[1], from_user) } {
            Ok(fds) => fds,
            Err(e) => return e,
        };
        let mut data: Vec<u8> = Vec::new();
        if let Err(e) = gather_iovecs(iov, iovlen, from_user, &mut data) {
            return e;
        }
        let nonblock = dontwait(fd, args[2]);
        if nonblock && !file.inode().poll_ready().write {
            return err::EAGAIN;
        }
        // An error arm never landed the bytes, so dropping `fds` there closes
        // the descriptors it named, as if the send had not carried them.
        if fds.is_empty() {
            return match file.write(&data) {
                Ok(n) => n as isize,
                Err(crate::vfs::VfsError::BrokenPipe) => {
                    // A stream's break is `EPIPE` with the `SIGPIPE` Unix raises
                    // inside the send; `MSG_NOSIGNAL` is the caller's suppression.
                    raise_send_sigpipe(args[2]);
                    err::EPIPE
                }
                Err(e) => return crate::uaccess::err_of(e),
            };
        }
        // Bytes and their descriptors are **one** queue update: a reader on
        // another core could otherwise take the byte before `send_scm` queued
        // the handover and import an unrelated descriptor (`t-prime`'s child
        // answered `EINVAL`, `docs/notes/` §17). No namespace check on the way
        // out: a descriptor handed to a task in another network namespace keeps
        // working there, against the stack it was made in (`net`'s `HOMES`) -
        // which is what Linux's `sk_net` buys.
        let written = on_channel(&file, |c| c.write_with_scm(&data, fds, nonblock))
            .expect("channel_of_fd answered a channel");
        return match written {
            Ok(n) => n as isize,
            Err(crate::vfs::VfsError::BrokenPipe) => {
                raise_send_sigpipe(args[2]);
                err::EPIPE
            }
            Err(e) => crate::uaccess::err_of(e),
        };
    }
    // The vsock form of the same: gathered bytes into the connected
    // stream, no name to name on a connected socket.
    if let Ok(file) = crate::sched::current_fds().clone_at(fd)
        && let Some(sock) = file.inode().as_any().downcast_ref::<VsockSock>()
    {
        let (name, _namelen, iov, iovlen) = match read_msghdr(args[1], from_user) {
            Ok(fields) => fields,
            Err(e) => return e,
        };
        if name != 0 {
            return err::EISCONN;
        }
        let mut data: Vec<u8> = Vec::new();
        if let Err(e) = gather_iovecs(iov, iovlen, from_user, &mut data) {
            return e;
        }
        let nonblock = dontwait(fd, args[2]);
        return match crate::net::vsock::send_blocking(sock, &data, nonblock) {
            Ok(n) => n as isize,
            Err(e) => e,
        };
    }
    let handle = match socket_handle_of_fd(fd) {
        Ok(handle) => handle,
        Err(e) => return e,
    };
    let (name, namelen, iov, iovlen) = match read_msghdr(args[1], from_user) {
        Ok(fields) => fields,
        Err(e) => return e,
    };
    let mut data: Vec<u8> = Vec::new();
    if let Err(e) = gather_iovecs(iov, iovlen, from_user, &mut data) {
        return e;
    }
    let dst = if name != 0 && namelen != 0 {
        match parse_sockaddr_in(name, namelen as usize, from_user) {
            Ok(endpoint) => Some(endpoint),
            Err(e) => return e,
        }
    } else {
        None
    };
    let nonblock = dontwait(fd, args[2]);
    let answer = send_common(handle, &data, dst, nonblock);
    // A stream with no connection to send into answers EPIPE, and Linux
    // raises `SIGPIPE` for it inside the call (`MSG_NOSIGNAL` suppresses it).
    if answer == err::EPIPE {
        raise_send_sigpipe(args[2]);
    }
    answer
}

enum SendStep {
    Sent(usize),
    Wait,
}

/// A send door answered `EPIPE`: raise the `SIGPIPE` Linux raises **inside**
/// the send, unless the caller suppressed it with `MSG_NOSIGNAL`.
///
/// Measured on a current host (`docs/notes/probes/probe_sigpipe.c` and
/// `probe_sigpipe3.c`, Linux 7.2.11): a broken stream pair, a reset stream and
/// a send on a listener all answer `EPIPE` with the handler run, and
/// `MSG_NOSIGNAL` turns the signal off without changing the errno. A
/// sequenced-packet message send never reaches this helper: its `EPIPE` comes
/// from `unix::send_dgram`, which Linux answers silently
/// (`UnixSock::silent_broken_pipe` has that measurement).
fn raise_send_sigpipe(flags: usize) {
    if flags & MSG_NOSIGNAL == 0 {
        crate::sched::raise_sigpipe();
    }
}

fn send_common(handle: usize, data: &[u8], dst: Option<IpEndpoint>, nonblock: bool) -> isize {
    let typ = super::with(handle, |_, entry| entry.typ);
    if typ.is_some() {
        let v6 = super::with(handle, |_, entry| matches!(entry.channel, Channel::Inet6));
        if v6.unwrap_or(false) {
            return err::ENETUNREACH;
        }
        // A listening socket is a socket with no connection, and Linux names
        // that rather than the descriptor: `send` on one is `EPIPE` (measured
        // on this host's kernel). It is not `ENOTSOCK`, which is what the
        // stream path below would answer for a channel it does not recognise.
        let listening = super::with(handle, |_, entry| {
            matches!(entry.channel, Channel::TcpListen { .. })
        });
        if listening.unwrap_or(false) {
            return err::EPIPE;
        }
    }
    match typ {
        Some(SOCK_STREAM) => tcp_send(handle, data, nonblock),
        Some(SOCK_DGRAM) => udp_send(handle, data, dst, nonblock),
        Some(SOCK_RAW) => raw_send(handle, data, dst),
        Some(_) => err::EINVAL,
        None => err::EBADF,
    }
}

/// Push bytes into a connected stream socket, blocking while the buffer is
/// full. An already-full buffer after a partial push is a completed partial
/// send: the caller asked for `len` and got fewer bytes back, which is a
/// legal answer for `send`.
fn tcp_send(handle: usize, data: &[u8], nonblock: bool) -> isize {
    let mut sent = 0usize;
    loop {
        let step = super::with(handle, |stack, entry| {
            stack.poll_once();
            let Channel::Tcp {
                home,
                handle: sock_handle,
                connected,
                ..
            } = &mut entry.channel
            else {
                return Err(err::ENOTSOCK);
            };
            let sock = stack
                .sockets_mut(*home)
                .get_mut::<tcp::Socket>(*sock_handle);
            if !sock.may_send() {
                // A handshake still in flight is not a break: Linux answers
                // `EAGAIN` to a non-blocking send on a socket in SYN-SENT
                // (measured on a current host, Linux 7.3.4, against
                // TEST-NET-2: `connect` says `EINPROGRESS`, `send` says
                // `EAGAIN`/`EWOULDBLOCK`, and no `SIGPIPE` is raised), and
                // blocks a blocking one until the connection is up. Reporting
                // `EPIPE` here named a finished connection for one nothing had
                // been sent on, which is what a TLS client saw as "the peer is
                // gone" (`docs/notes/` §8.0.19): thread the wait instead, and
                // let the park or the `EWOULDBLOCK` below be the answer.
                if matches!(sock.state(), tcp::State::SynSent | tcp::State::SynReceived) {
                    return Ok(SendStep::Wait);
                }
                // The connection is over - reset, timed out or shut down.
                // Writing into it reports the break, as EPIPE.
                return Err(err::EPIPE);
            }
            // A socket that can send is a connection this kernel has seen; see
            // `Channel::Tcp`'s `connected`.
            *connected = true;
            match sock.send_slice(&data[sent..]) {
                Ok(0) => Ok(SendStep::Wait),
                Ok(n) => {
                    // Bytes accepted are queued, not on the wire: one more
                    // poll hands them to the device now rather than at the
                    // next poll tick, so a request-response exchange does
                    // not pay a tick for the outbound leg.
                    stack.poll_once();
                    Ok(SendStep::Sent(n))
                }
                Err(_) => Err(err::EPIPE),
            }
        });
        match step {
            Some(Ok(SendStep::Sent(n))) => {
                sent += n;
                if sent == data.len() {
                    return sent as isize;
                }
                if nonblock {
                    // A non-blocking send reports what it queued rather than
                    // waiting for room for the rest: Linux's `tcp_sendmsg`
                    // copies what fits and returns the count, and answers
                    // `EAGAIN` only when nothing did. Falling through to the
                    // park below here hung the caller instead - measured by
                    // `t-sockbuf`'s unread-window push, whose 4096-byte sends
                    // stop fitting whole once the peer's window is small.
                    return sent as isize;
                }
            }
            Some(Ok(SendStep::Wait)) => {
                if nonblock {
                    return if sent > 0 {
                        sent as isize
                    } else {
                        err::EWOULDBLOCK
                    };
                }
            }
            Some(Err(e)) => return e,
            None => return err::EBADF,
        }
        // Park until there is room for the rest, or a signal ends the send.
        // A partial push already reported is a completed send: the park is
        // only for the bytes still owed.
        // `SO_SNDTIMEO` bounds this park (measured: a peer that never reads
        // makes `send(65536)` answer `EAGAIN` at 620 ms once the window is
        // full), and its expiry has the same two faces every send has - what
        // already went out is a completed send, and nothing out is `EAGAIN`.
        let e = park_with_timeout(
            || {
                super::with(handle, |stack, entry| {
                    let Channel::Tcp {
                        home,
                        handle: sock_handle,
                        ..
                    } = &entry.channel
                    else {
                        return true;
                    };
                    stack
                        .sockets_mut(*home)
                        .get_mut::<tcp::Socket>(*sock_handle)
                        .can_send()
                })
                .unwrap_or(true)
            },
            send_deadline(handle),
        );
        if e == err::EINTR || e == err::EAGAIN {
            return if sent > 0 { sent as isize } else { e };
        }
    }
}

/// Send one datagram. A first send on an unbound socket binds an anonymous
/// port first, which is what Linux's automatic bind on send does.
///
/// The socket's send buffer is finite, so a burst outruns it, and what the
/// caller hears then is the caller's question rather than the kernel's. Two
/// answers, and this kernel now gives both of Linux's:
///
/// * the datagram is **wider than the buffer that would hold it** -
///   `EMSGSIZE`, whatever the mode says, because waiting cannot make it fit;
/// * the buffer has **no room at this instant** - `EAGAIN` for a non-blocking
///   sender, and a **park** for a blocking one, which is Linux's answer.
///   Measured on a current host: with `SO_SNDBUF` at its floor and a neighbour
///   that never answers ARP holding the charge, three 1400-byte datagrams go
///   in and the fourth *blocking* send sleeps 3072-3098 ms until the neighbour
///   gives up and releases it, then returns the datagram; the non-blocking
///   send at the same point is `EAGAIN`
///   (the probe-udpblock*.c probe, Linux 7.2.9).
///
/// The park is what this kernel used to refuse to do, and the reason it gave
/// was that there is nothing to wait *on*: the buffer drains into the device's
/// TX ring, the ring drains when the device completes descriptors, and the
/// driver takes no interrupt for a completion. What was wrong with that
/// reasoning is the wakeup source's shape, not its existence - [`park_until`]
/// registers the sender with the wake list that **every stack poll** wakes
/// (the background service task each tick, `irq_service` on a device
/// interrupt), and a poll is exactly the event that drains a socket's send
/// buffer. So the wait has a wakeup, and what it needs is a condition that is
/// true only when the buffer can really take the datagram.
///
/// That condition is the whole difficulty, and both earlier shapes failed on
/// it: a park with no deadline stopped the sweep dead at `t-netstats`'s first
/// parked send, and a tick-bounded park spun at 97% CPU because the wait's own
/// readiness answer (`can_send()`, the **metadata** ring) was true while
/// `enqueue` still refused on the **payload** ring - and a park whose
/// condition holds returns at once, so the caller retried, was refused, and
/// parked again without ever sleeping. [`udp_room_for`] is the condition that
/// asks both questions `PacketBuffer::enqueue` asks.
///
/// This replaces a single mapping from smoltcp's `BufferFull` to `EMSGSIZE`,
/// which was wrong in the *common* case: smoltcp reports that one error for "no
/// room at this instant" as well as for "this datagram can never fit", so a
/// burst of ordinary 1400-byte datagrams was refused as though each were
/// oversized after four sends — the depth of the virtio TX ring. Measured by
/// `t-netstats`, whose 256-datagram burst is the pin.
/// How long a datagram sender may wait for the egress to take its datagram out
/// of the socket's send buffer before the answer becomes `EAGAIN`.
///
/// The bound is Linux's own neighbour resolution: measured on a current host, a
/// datagram queued behind a neighbour that never answers ARP is released
/// 3072-3098 ms later, when the neighbour goes FAILED and drops the queue
/// (the probe-udpblock*.c probe). This kernel cannot release a datagram that
/// way, because smoltcp keeps one its egress could not dispatch in the socket's
/// buffer; so a sender whose egress never drains would sleep forever, and the
/// wait gives up after the same window Linux resolves in. See
/// [`park_until_deadline`].
const DRAIN_WAIT_MS: u64 = 3000;

fn udp_send(handle: usize, data: &[u8], dst: Option<IpEndpoint>, nonblock: bool) -> isize {
    // The mode decides what a full buffer means: `EAGAIN` for a caller that
    // asked not to wait, a park for one that did. The loop is the park - the
    // doc above says what each turn costs and why the condition has to ask
    // both of `enqueue`'s questions. The deadline is taken once, before the
    // first attempt, so a wait that has to end ends on the whole call.
    let drain_deadline =
        crate::hal::since_boot_nanos().saturating_add(DRAIN_WAIT_MS.saturating_mul(1_000_000));
    // Two bounds meet here and the earlier one wins: the egress-drain bound
    // above (this kernel's own, because smoltcp keeps a datagram its egress
    // never dispatched - a state Linux's device drops out of) and the caller's
    // `SO_SNDTIMEO`, which is the caller's own number and therefore the one
    // that must not be exceeded.
    let deadline = match send_deadline(handle) {
        Some(socket) => socket.min(drain_deadline),
        None => drain_deadline,
    };
    loop {
        let sent = super::with(handle, |stack, entry| {
            stack.poll_once();
            let Channel::Udp {
                home,
                handle: sock_handle,
                peer,
                bound,
                local,
                rx_bytes,
            } = &mut entry.channel
            else {
                return Err(err::ENOTSOCK);
            };
            let Some(target) = dst.or(*peer) else {
                return Err(err::EDESTADDRREQ);
            };
            // Linux's own size line for one datagram: the IPv4 packet's 65 535
            // bytes less its 20-byte header and UDP's 8, so 65 507 leaves and
            // 65 508 is `EMSGSIZE` - whatever the socket's buffer says, because
            // this is a fact about the arguments (measured). The check sits
            // before the implicit bind and before the queue, so a refused
            // datagram neither binds a socket nor waits for room in one.
            if data.len() > super::MAX_UDP_DGRAM {
                return Err(err::EMSGSIZE);
            }
            // The link's own line, the second fact about a datagram's size: a
            // datagram wider than the device it leaves by has to be fragmented
            // at the IP layer, and this stack has none (the measured blocker is
            // `docs/notes/` §4.6). Linux's answer in the shape that forbids
            // fragmentation - `IP_MTU_DISCOVER` set to `IP_PMTUDISC_DO`, which
            // was measured on a 1500-byte link - is `EMSGSIZE`, so that is the
            // answer here for every link, whatever the ring can hold. The
            // loopback is the exception that proves the rule: its MTU is
            // Linux's 65 536, so the whole 65 507-byte datagram is one frame
            // and needs no fragments.
            let link_mtu = match super::home_of(target.addr) {
                super::Home::Lo => stack.lo.device.mtu,
                // No wire in this namespace: there is nowhere for the datagram
                // to go, and the send below answers that already.
                super::Home::Eth => match &stack.eth.device {
                    Some(device) => device.mtu,
                    None => usize::MAX,
                },
            };
            if data.len().saturating_add(28) > link_mtu {
                return Err(err::EMSGSIZE);
            }
            if !*bound {
                // The destination decides the interface for a socket that was
                // never bound - the implicit bind on first send is the first
                // address it is given, so it settles here exactly as a real
                // `bind` would.
                //
                // A stored `SO_RCVBUF` is applied here rather than at the
                // `setsockopt`, because this is the last moment the socket has
                // no queue to lose: one datagram makes the ring a fact, and
                // rebuilding it would drop what arrived.
                let want = super::home_of(target.addr);
                let ring = super::udp_rx_bytes(entry.opts.rcvbuf);
                if ring != *rx_bytes {
                    if stack.resize_udp(*home, sock_handle, ring).is_none() {
                        return Err(err::ENOBUFS);
                    }
                    *rx_bytes = ring;
                }
                if stack
                    .settle_udp(home, sock_handle, want, *rx_bytes)
                    .is_none()
                {
                    return Err(err::ENOBUFS);
                }
                let port = stack.ephemeral();
                let sock = stack
                    .sockets_mut(*home)
                    .get_mut::<udp::Socket>(*sock_handle);
                if sock.bind(IpListenEndpoint { addr: None, port }).is_err() {
                    return Err(err::EADDRINUSE);
                }
                *bound = true;
                // The implicit bind is a bind: `getsockname` answers from this
                // record, and a socket that sent without one used to report
                // `0.0.0.0:0` while its datagrams carried a real port - a
                // divergence `t-msg-peek`'s source-name claim found.
                *local = Some(IpEndpoint::new(IpAddress::v4(0, 0, 0, 0), port));
            }
            let sock = stack
                .sockets_mut(*home)
                .get_mut::<udp::Socket>(*sock_handle);
            let buffer_bytes = sock.payload_send_capacity();
            // The **send buffer's** own bound, asked before the enqueue because
            // the ring behind it is the larger of the two: a socket asked for
            // 4608 bytes must refuse its fourth 1400-byte datagram even though
            // the ring would still hold seven more. `SO_SNDBUF` is a memory
            // figure Linux doubles and clamps (`super::sock_buffer_size`) and
            // what a sender is really refused by, and the grace for an empty
            // queue is Linux's too - the accounting compares what is already
            // queued against the buffer *before* the new datagram is charged, so
            // one datagram goes in whatever its size (measured: 5600 bytes into
            // a socket reading 4608).
            //
            // `EAGAIN` here is the same answer the ring's full case gives, which
            // is what makes the two halves one rule: a non-blocking caller hears
            // it at once, and a blocking one parks on `udp_room_for`, whose
            // predicate asks this same question - a park whose predicate ignored
            // the buffer would return at once, retry, be refused here, and turn
            // the loop at full speed.
            let queued = sock.send_queue();
            if queued != 0 && queued.saturating_add(data.len()) > entry.opts.sndbuf as usize {
                return Err(err::EAGAIN);
            }
            match sock.send_slice(data, target) {
                Ok(()) => {
                    // Queued is not sent: the extra poll puts the datagram on
                    // the wire with this call instead of at the next poll tick.
                    stack.poll_once();
                    Ok(data.len() as isize)
                }
                // Wider than the buffer that would have to hold it: no amount of
                // retrying fits it, and Linux names that rather than hanging.
                Err(udp::SendError::BufferFull) if data.len() > buffer_bytes => Err(err::EMSGSIZE),
                // Full *now*: a non-blocking caller is told so, and a blocking
                // one parks below until room appears.
                Err(udp::SendError::BufferFull) => Err(err::EAGAIN),
                Err(udp::SendError::Unaddressable) => Err(err::EINVAL),
            }
        });
        match sent {
            Some(Ok(n)) => return n,
            Some(Err(e)) if e == err::EAGAIN && nonblock => return e,
            Some(Err(err::EAGAIN)) => {
                // Park until the buffer has room for this datagram, a catchable
                // signal ends the wait, or the egress proves it is not draining.
                // A fatal signal ends the task inside the park, which is what
                // `block_until_nanos` does with it.
                let e = park_until_deadline(|| udp_room_for(handle, data.len()), deadline);
                if e != 0 {
                    return e;
                }
            }
            Some(Err(e)) => return e,
            None => return err::EBADF,
        }
    }
}

/// Whether the socket's send buffer has room for a datagram of `size` bytes.
///
/// This is the question a parked sender re-asks after every wake, and it has
/// to be the *same* question `PacketBuffer::enqueue` answers, because a
/// predicate that is true while the enqueue still refuses is a wait that
/// cannot end: the park returns the instant the condition holds, the caller
/// retries, the enqueue refuses, and the loop turns at full speed (the 97% CPU
/// `udp_send`'s doc measures). Two numbers decide it, and neither alone is
/// enough:
///
/// * the **packet count** - `can_send()` is the metadata ring, which holds
///   four datagrams here whatever their size, so a burst of small datagrams
///   fills it while the payload ring is still empty;
/// * the **payload window** - `payload_send_capacity() - send_queue()`, the
///   bytes still free, which is what a burst of MTU-sized datagrams fills
///   first while the packet count still has slots left.
///
/// The one case this cannot see is the ring's wraparound: `enqueue` also
/// refuses when the free window is split across the ring's end with less slack
/// on the far side than the datagram needs. That state clears as the buffer
/// drains - each poll's dispatch takes one datagram out and moves the read
/// point forward, and an empty ring is reset to contiguous - so the worst it
/// costs is one more turn of `udp_send`'s loop, bounded by the packet slots
/// each of those polls takes one of.
fn udp_room_for(handle: usize, size: usize) -> bool {
    super::with(handle, |stack, entry| {
        let Channel::Udp {
            home,
            handle: sock_handle,
            ..
        } = &entry.channel
        else {
            return true;
        };
        let sock = stack.sockets(*home).get::<udp::Socket>(*sock_handle);
        let capacity = sock.payload_send_capacity();
        let queued = sock.send_queue();
        // A datagram wider than the whole ring can never be enqueued, and
        // `udp_send` has already answered `EMSGSIZE` for it: there is no room
        // to wait for, so the condition stays false rather than parking a
        // caller whose datagram cannot ever fit. The subtraction is saturating
        // because the queued count is the ring's own length, which is bounded
        // by its capacity - and a wait whose predicate panics is worse than one
        // that never ends.
        let ring_room = capacity >= size && capacity.saturating_sub(queued) >= size;
        // The second half is the **send buffer the caller asked for**, which is
        // a different number from the ring: `SO_SNDBUF` is a memory figure
        // Linux doubles and clamps (`super::sock_buffer_size`), and it is what a
        // sender is actually refused by. The grace for an empty queue is
        // Linux's own: the accounting compares what is *already queued* against
        // the buffer before the new datagram is charged, so one datagram goes in
        // whatever its size - measured, a 5600-byte datagram into a socket whose
        // `SO_SNDBUF` reads 4608.
        //
        // What is counted is the payload, where Linux counts each skb's
        // truesize (payload plus headers and structure, about 2.2 KiB for a
        // 1400-byte datagram there against 1.4 KiB here), so the same buffer
        // number admits three of them here and two there. The shape is the
        // claim - a bigger buffer admits more, a smaller one refuses sooner -
        // and `docs/uapi/` §5.2 names the accounting difference.
        let buffer = entry.opts.sndbuf as usize;
        let buffer_room = queued == 0 || queued.saturating_add(size) <= buffer;
        sock.can_send() && ring_room && buffer_room
    })
    .unwrap_or(true)
}

// ---------------------------------------------------------------------------
// recv family
// ---------------------------------------------------------------------------

/// `recvfrom(fd, buf, len, flags, src_addr, src_addrlen)` - and `recv`, with
/// no source slots.
pub(crate) fn handle_recvfrom(args: [usize; 6], from_user: bool) -> isize {
    let fd = args[0] as i32;
    let (buf, len) = (args[1], args[2]);
    if let Some(handle) = rtnl_handle_of_fd(fd) {
        if !crate::uaccess::buffer_ok(buf, len, true, from_user) {
            return err::EFAULT;
        }
        // args[3] is the flags word: `MSG_DONTWAIT` here means the caller
        // wants an answer only if one is queued; `MSG_PEEK` leaves the answer
        // where it is, and `MSG_TRUNC` makes the return the answer's own
        // length rather than the part that fitted. Measured on a current
        // host (`docs/notes/probes/probe_netlink_peek.c`).
        let peek = args[3] & MSG_PEEK != 0;
        let truncate = args[3] & MSG_TRUNC as usize != 0;
        let msg = match rtnl_answer(handle, args[3], fd, peek) {
            Ok(Some(msg)) => msg,
            Ok(None) => return err::EAGAIN,
            // `EINTR`: a signal ended the wait for an answer.
            Err(e) => return e,
        };
        let n = msg.len().min(len);
        unsafe {
            core::ptr::copy_nonoverlapping(msg.as_ptr(), buf as *mut u8, n);
        }
        // The source slots are reported after the take, in Linux's own order
        // (`report_netlink_name`): `EFAULT` with the answer consumed, the
        // length word first, and never a store into a slot the caller cannot
        // write - which would be a ring-0 fault that takes the machine with
        // it. The answer came from the kernel: pid 0, no group.
        if let Err(e) = report_netlink_name(args[4], args[5], from_user, 0, 0) {
            return e;
        }
        return if truncate { msg.len() } else { n } as isize;
    }
    // A device-event socket's receive. `recvmsg(2)` had a branch for these
    // handles and `recv(2)`/`read(2)` did not, so both of those fell through
    // to the IP registry - which does not know a uevent handle - and answered
    // `EBADF` on a descriptor the process had bound a moment earlier. Linux
    // answers the event on all three doors (measured, the  probe:
    // 156 bytes from each), and `udevd`'s older workers read the family without
    // `recvmsg`, so the door a listener happens to pick must not decide whether
    // it hears anything.
    if let Some(handle) = uevent_handle_of_fd(fd) {
        if !crate::uaccess::buffer_ok(buf, len, true, from_user) {
            return err::EFAULT;
        }
        // The slots are judged inside, **after** the event is taken: that is
        // Linux's order for this family, and refusing before the take would
        // keep an event a caller could never have read. The old shape here
        // asked `validate_source_slot` (a `sockaddr_in` width) and only when
        // *both* pointers were non-null, so `src_addr` set with a null
        // `src_addrlen` reached a twelve-byte store with no check at all.
        return recvfrom_netlink(fd, buf, len, args[4], args[5], handle, args[3], from_user);
    }
    // A packet socket's receive: one frame per call - the payload only for a
    // `SOCK_DGRAM` socket (the header is the kernel's to add back on a send),
    // the whole frame with its header on for a `SOCK_RAW` one (`sock.received`)
    // - and the sender's *link* address for the `src_addr` slots, a
    // `sockaddr_ll` naming the frame's source MAC and type, which is how a DHCP
    // client checks who answered.
    if let Ok(file) = crate::sched::current_fds().clone_at(fd)
        && let Some(sock) = file.inode().as_any().downcast_ref::<PacketSock>()
    {
        if !crate::uaccess::buffer_ok(buf, len, true, from_user) {
            return err::EFAULT;
        }
        // The flag word means here what it means on every other receive door:
        // `MSG_PEEK` looks at the front frame without taking it, and
        // `MSG_TRUNC` makes the return the frame's own length. Both were
        // refused or ignored until this landing; measured on a current host
        // (`docs/notes/probes/probe_packet_peek.c`).
        let peek = args[3] & MSG_PEEK != 0;
        let truncate = args[3] & MSG_TRUNC as usize != 0;
        let frame = if dontwait(fd, args[3]) {
            match if peek {
                sock.try_peek()
            } else {
                sock.try_recv()
            } {
                Some(frame) => frame,
                None => return err::EAGAIN,
            }
        } else {
            match if peek {
                sock.peek_blocking()
            } else {
                sock.recv_blocking()
            } {
                Ok(frame) => frame,
                // A catchable signal ended the wait for a frame, having taken
                // nothing - the shape `udhcpc`'s own retry loop is built on,
                // and `EINTR`'s meaning on every other door.
                Err(e) => return crate::uaccess::err_of(e),
            }
        };
        let (whole, src, proto) = frame;
        let payload = sock.received(&whole);
        let n = payload.len().min(len);
        unsafe {
            core::ptr::copy_nonoverlapping(payload.as_ptr(), buf as *mut u8, n);
        }
        if args[4] != 0 {
            if !crate::uaccess::buffer_ok(args[4], crate::link::SOCKADDR_LL_LEN, true, from_user) {
                return err::EFAULT;
            }
            crate::net::packet::write_sll(proto, &src, args[4]);
            if args[5] != 0 && crate::uaccess::buffer_ok(args[5], 4, true, from_user) {
                unsafe {
                    (args[5] as *mut u32).write_unaligned(crate::link::SOCKADDR_LL_LEN as u32);
                }
            }
        }
        return if truncate { payload.len() } else { n } as isize;
    }
    // The datagram receive: one message per call, the sender's name for
    // the `src_addr` slots - which is the whole reason `recvfrom` exists
    // beside `read` on a socket of this shape. A buffer smaller than the
    // message truncates it, discarding the rest, as unix datagrams do; the
    // *return* is the message's own length when `MSG_TRUNC` asked for it, and
    // `MSG_PEEK` copies without discarding anything (both measured on a
    // current host: `docs/notes/probes/probe_unix_peek.c`).
    if let Ok(file) = crate::sched::current_fds().clone_at(fd)
        && let Some(sock) = file.inode().as_any().downcast_ref::<UnixSock>()
        && sock.carries_messages()
    {
        if !crate::uaccess::buffer_ok(buf, len, true, from_user) {
            return err::EFAULT;
        }
        let peek = args[3] & MSG_PEEK != 0;
        let truncate = args[3] & MSG_TRUNC as usize != 0;
        if dontwait(fd, args[3]) && !file.inode().poll_ready().read {
            return err::EAGAIN;
        }
        let got = match if peek {
            sock.peek_dgram()
        } else {
            sock.take_dgram()
        } {
            Ok(Some(got)) => got,
            // A sequenced-packet connection whose peer is gone and whose
            // queue is empty: end-of-file, and no sender to report.
            Ok(None) => return 0,
            Err(e) => return crate::uaccess::err_of(e),
        };
        let n = got.data.len().min(len);
        if n > 0 {
            unsafe {
                core::ptr::copy_nonoverlapping(got.data.as_ptr(), buf as *mut u8, n);
            }
        }
        if args[4] != 0 {
            // A delivery from a sender with no name reports `addrlen` **zero**
            // and writes nothing: that is a different answer from a socket
            // naming itself (the bare family), so the nameless case takes its
            // own door here rather than the address writer's.
            let r = match got.from.as_ref() {
                Some(from) => crate::net::unix::write_addr(Some(from), args[4], args[5]),
                None => crate::net::unix::write_no_source(args[5]),
            };
            if r != 0 {
                return r;
            }
        }
        return if truncate { got.data.len() } else { n } as isize;
    }
    // The read side of a connected pair's end. `MSG_PEEK` looks at the front
    // without taking it; `MSG_TRUNC` is ignored on this family and the call
    // reaches the read it would have been without the flag (measured on a
    // current host, `docs/notes/probes/probe_unix_peek3.c` and `probe_unix_peek5.c`:
    // 4 of 10 with the flag answers 4, copies the same four bytes and takes
    // them, while the same peek leaves all ten - a TCP stream's `MSG_TRUNC` is
    // the count-only rule and this family does not share it).
    if let Some(file) = channel_of_fd(fd) {
        if !crate::uaccess::buffer_ok(buf, len, true, from_user) {
            return err::EFAULT;
        }
        let nonblock = dontwait(fd, args[3]);
        let out = unsafe { slice::from_raw_parts_mut(buf as *mut u8, len) };
        if args[3] & MSG_PEEK != 0 {
            return match channel_peek(&file, out, nonblock) {
                Ok(n) => n as isize,
                Err(e) => e,
            };
        }
        if nonblock && !file.inode().poll_ready().read {
            return err::EAGAIN;
        }
        return file
            .read(out)
            .map(|n| n as isize)
            .unwrap_or_else(crate::uaccess::err_of);
    }
    // The read side of a vsock stream: bytes out of the connection's
    // buffer, the peer's address into the source slot when the caller
    // left one. The slot is validated before anything is consumed - a
    // message delivered and then unreportable is a message lost.
    if let Ok(file) = crate::sched::current_fds().clone_at(fd)
        && let Some(sock) = file.inode().as_any().downcast_ref::<VsockSock>()
    {
        if !crate::uaccess::buffer_ok(buf, len, true, from_user) {
            return err::EFAULT;
        }
        if args[3] & MSG_PEEK != 0 {
            return err::EOPNOTSUPP;
        }
        if args[4] != 0
            && (args[5] == 0
                || !crate::uaccess::buffer_ok(args[4], 16, true, true)
                || !crate::uaccess::buffer_ok(args[5], 4, true, true))
        {
            return err::EFAULT;
        }
        let out = unsafe { slice::from_raw_parts_mut(buf as *mut u8, len) };
        let nonblock = dontwait(fd, args[3]);
        let got = match crate::net::vsock::recv_blocking(sock, out, nonblock) {
            Ok(n) => n,
            Err(e) => return e,
        };
        if args[4] != 0
            && got > 0
            && let Some((cid, port)) = crate::net::vsock::peername(sock)
        {
            crate::net::vsock::write_sockaddr_vm(args[4], args[5], cid, port);
        }
        return got as isize;
    }
    let handle = match socket_handle_of_fd(fd) {
        Ok(handle) => handle,
        Err(e) => return e,
    };
    if !crate::uaccess::buffer_ok(buf, len, true, from_user) {
        return err::EFAULT;
    }
    let out = unsafe { slice::from_raw_parts_mut(buf as *mut u8, len) };
    let src = if args[4] != 0 {
        Some((args[4], args[5]))
    } else {
        None
    };
    if let Err(e) = validate_source_slot(src) {
        return e;
    }
    // The wait is decided by the call flags too, not only the descriptor's
    // `O_NONBLOCK`: `MSG_DONTWAIT` earns `EAGAIN` here as it does for the other
    // families, which is what `dontwait` already encodes.
    let nonblock = dontwait(fd, args[3]);
    // `MSG_PEEK` looks at the front of the queue without taking it, and
    // `MSG_TRUNC` asks for the message's own length rather than the part that
    // fitted. Both are the measured Linux answers on this path now; the two
    // lengths `RecvAnswer` carries are what separates them.
    let peek = args[3] & MSG_PEEK != 0;
    let truncate = args[3] & MSG_TRUNC as usize != 0;
    match recv_common(handle, out, src, nonblock, peek, truncate) {
        Ok(answer) => {
            if truncate {
                answer.full as isize
            } else {
                answer.copied as isize
            }
        }
        Err(e) => e,
    }
}

/// `recvmsg(fd, msghdr, flags)` - scatter-gather receive. The first non-empty
/// iovec takes the bytes (one contiguous read; the stack has the rest only
/// if a later call asks), the source goes into `msg_name`, and `msg_flags`
/// is cleared.
pub(crate) fn handle_recvmsg(args: [usize; 6], from_user: bool) -> isize {
    let fd = args[0] as i32;
    let msghdr = args[1];
    if let Some(handle) = rtnl_handle_of_fd(fd) {
        let (name, _namelen, iov, iovlen) = match read_msghdr(msghdr, from_user) {
            Ok(fields) => fields,
            Err(e) => return e,
        };
        // The same zero-byte data room the unix branch below takes: netlink is
        // a message queue, so a receive with nothing to read into still
        // consumes the front message and answers zero. Measured rather than
        // assumed, on a `NETLINK_USERSOCK` socket that sent itself a message:
        // `recvmsg` with an empty iovec returned 0 with `MSG_TRUNC` set, and
        // the next real receive found the queue empty.
        let room = match DataRoom::parse(iov, iovlen, from_user) {
            Ok(room) => room,
            Err(e) => return e,
        };
        // args[2] is the flags word: `MSG_DONTWAIT` here means the caller
        // wants an answer only if one is queued; `MSG_PEEK` leaves the answer
        // in the queue, and `MSG_TRUNC` makes the return the answer's own
        // length. Measured on a current host
        // (`docs/notes/probes/probe_netlink_peek.c`).
        let peek = args[2] & MSG_PEEK != 0;
        let truncate = args[2] & MSG_TRUNC as usize != 0;
        let msg = match rtnl_answer(handle, args[2], fd, peek) {
            Ok(Some(msg)) => msg,
            Ok(None) => return err::EAGAIN,
            Err(e) => return e,
        };
        let n = match room.store(&msg) {
            Ok(n) => n,
            Err(e) => return e,
        };
        // Same order as the `recvfrom` door beside it: the answer is taken,
        // then the slots it is reported through are judged. `msg_name` and
        // the `msghdr` write-back are both caller memory, and a store into
        // one the caller cannot write is a ring-0 fault that stops the
        // machine; Linux's answer is `EFAULT` with the message consumed
        // (`probe_netlink_output_slots.c` B1/B2).
        if !crate::uaccess::buffer_ok(msghdr, MSGHDR_SIZE, true, from_user) {
            return err::EFAULT;
        }
        if let Err(e) = report_netlink_name(name, msghdr + 8, from_user, 0, 0) {
            return e;
        }
        unsafe {
            // `msg_flags` says what a short count cannot: the message did not
            // fit, so the rest of it is gone. Written either way, so a caller
            // never reads back a stale word. A `MSG_PEEK` reports the same cut:
            // the copy was still short even though the message stays.
            let flags = if n < msg.len() { MSG_TRUNC } else { 0 };
            ((msghdr + MSGHDR_FLAGS) as *mut i32).write_volatile(flags);
        }
        return if truncate { msg.len() } else { n } as isize;
    }
    // A packet socket's receive in scatter-gather form: one frame's payload
    // into the caller's whole data room, the sender's *link* address into
    // `msg_name` - the same `sockaddr_ll` the `recvfrom` door writes.
    //
    // This branch exists because `busybox udhcpc` asks for its DHCP replies
    // this way, and neither of the two calls beside it: `d4_recv_raw_packet`
    // moved off `safe_read` onto `recvmsg` so that it could read
    // `PACKET_AUXDATA` and skip the UDP checksum on a host that never
    // computed one. Measured on this machine's host - `strace` on `udhcpc`
    // shows the *listen* socket being `socket(PF_PACKET, SOCK_DGRAM,
    // htons(ETH_P_IP))`, bound to the ifindex, and the read being
    // `recvmsg(5, {msg_iovlen=1, msg_control=...})`. With no branch here the
    // call reached the registry's "not a socket" answer and the client printed
    // `read error: Not a socket, reopening socket` after every DISCOVER, while
    // `t-dhcp` - which reads the same socket with `recvfrom` - stayed green
    // (§4.5).
    if let Ok(file) = crate::sched::current_fds().clone_at(fd)
        && let Some(sock) = file.inode().as_any().downcast_ref::<PacketSock>()
    {
        let (name, _namelen, iov, iovlen) = match read_msghdr(msghdr, from_user) {
            Ok(fields) => fields,
            Err(e) => return e,
        };
        let room = match DataRoom::parse(iov, iovlen, from_user) {
            Ok(room) => room,
            Err(e) => return e,
        };
        // The same flag word as every other receive door: `MSG_PEEK` looks at
        // the front frame without taking it, and `MSG_TRUNC` makes the return
        // the frame's own length. Measured on a current host
        // (`docs/notes/probes/probe_packet_peek.c`).
        let peek = args[2] & MSG_PEEK != 0;
        let truncate = args[2] & MSG_TRUNC as usize != 0;
        let frame = if dontwait(fd, args[2]) {
            match if peek {
                sock.try_peek()
            } else {
                sock.try_recv()
            } {
                Some(frame) => frame,
                None => return err::EAGAIN,
            }
        } else {
            match if peek {
                sock.peek_blocking()
            } else {
                sock.recv_blocking()
            } {
                Ok(frame) => frame,
                // A catchable signal ended the wait having taken nothing - the
                // shape `udhcpc`'s own retry loop is built on.
                Err(e) => return crate::uaccess::err_of(e),
            }
        };
        let (whole, src, proto) = frame;
        let payload = sock.received(&whole);
        let n = match room.store(payload) {
            Ok(n) => n,
            Err(e) => return e,
        };
        if name != 0
            && !crate::uaccess::buffer_ok(name, crate::link::SOCKADDR_LL_LEN, true, from_user)
        {
            return err::EFAULT;
        }
        if !crate::uaccess::buffer_ok(msghdr, MSGHDR_SIZE, true, from_user) {
            return err::EFAULT;
        }
        unsafe {
            if name != 0 {
                crate::net::packet::write_sll(proto, &src, name);
                ((msghdr + 8) as *mut u32).write_unaligned(crate::link::SOCKADDR_LL_LEN as u32);
            }
            // No control data. `PACKET_AUXDATA` is the one thing a caller of
            // this family asks for and it is left unfilled rather than
            // invented: the reader that wants it uses it only to *skip* a
            // checksum check, so an empty buffer costs it a check it was
            // prepared to make anyway.
            ((msghdr + MSGHDR_CONTROLLEN) as *mut usize).write_unaligned(0);
            // `MSG_TRUNC`: the report a short buffer cannot make for itself -
            // and a peek reports it too, because the copy was still short.
            let flags = if n < payload.len() { MSG_TRUNC } else { 0 };
            ((msghdr + MSGHDR_FLAGS) as *mut i32).write_volatile(flags);
        }
        return if truncate { payload.len() } else { n } as isize;
    }
    // The datagram receive in scatter-gather form: one message into the
    // first iovec (the stack wants contiguity, and a syslog-sized message
    // fits the first iovec of every caller this image has), and the
    // sender's name back through `msg_name`.
    if let Ok(file) = crate::sched::current_fds().clone_at(fd)
        && let Some(sock) = file.inode().as_any().downcast_ref::<UnixSock>()
        && sock.carries_messages()
    {
        let (name, _namelen, iov, iovlen) = match read_msghdr(msghdr, from_user) {
            Ok(fields) => fields,
            Err(e) => return e,
        };
        // A message receive is allowed to bring *no data room at all* - one
        // iovec whose length is zero, or no iovec - and that is a receive, not
        // a refusal. A message's own length is its boundary, not the caller's
        // buffer: Linux consumes the front message, answers zero, and still
        // hands over the control data a reader asked for. The shape is not
        // exotic: eudev's worker channel is a `SOCK_DGRAM` pair whose whole
        // message is *zero bytes* (an empty `struct worker_message`, so the
        // sender's `loop_write` is a zero-length `write(2)` and the sender's
        // credentials are the payload), and a kernel that answered `EINVAL`
        // here left udevd spinning on "failed to receive message: Invalid
        // argument" with every device on the machine untagged.
        //
        // The iovec *array* is still validated first, so a caller whose iovec
        // pointer is unreadable gets `EFAULT` rather than a silent zero-length
        // receive out of a bad pointer - "no iovec" and "an iovec I cannot
        // read" are not the same answer.
        let room = match DataRoom::parse(iov, iovlen, from_user) {
            Ok(room) => room,
            Err(e) => return e,
        };
        let peek = args[2] & MSG_PEEK != 0;
        let truncate = args[2] & MSG_TRUNC as usize != 0;
        if dontwait(fd, args[2]) && !file.inode().poll_ready().read {
            return err::EAGAIN;
        }
        // A peek looks at the front and leaves it for the next receive; a take
        // pops it, and a chain is scattered after the take, so a segment the
        // caller cannot write leaves the message consumed, as Linux's own
        // fault does (measured: the next receive was `EAGAIN`).
        let got = match if peek {
            sock.peek_dgram()
        } else {
            sock.take_dgram()
        } {
            Ok(Some(got)) => got,
            // The same end-of-file the `recvfrom` door answers: zero bytes,
            // no sender and no control data to hand over.
            Ok(None) => return 0,
            Err(e) => return crate::uaccess::err_of(e),
        };
        let full = got.data.len();
        let n = match room.store(&got.data) {
            Ok(n) => n,
            Err(e) => return e,
        };
        let (from, cred, cut) = (got.from, got.cred, n < full);
        if name != 0 {
            let r = match from.as_ref() {
                Some(from) => crate::net::unix::write_addr(Some(from), name, msghdr + 8),
                None => crate::net::unix::write_no_source(msghdr + 8),
            };
            if r < 0 {
                return r;
            }
        }
        // The sender's credentials ride along when the reader
        // asked for them, and `msg_controllen` says how much
        // space the kernel actually used either way - leaving
        // the caller's capacity in place would have it walk a
        // control buffer nobody filled.
        //
        // `msg_flags` has two independent reports in it, and a
        // caller can only act on them if they are not confused
        // for each other: `MSG_CTRUNC` for control data the
        // buffer could not hold, `MSG_TRUNC` for the message
        // itself. A short return value cannot tell those apart -
        // a datagram that exactly filled its buffer and one that
        // was cut off look identical from the count alone.
        let want = if sock.passcred() { Some(cred) } else { None };
        let (used, ctrunc) = unsafe { emit_unix_control(msghdr, got.fds, want, false, from_user) };
        // The two words below are written back into the caller's own `msghdr`,
        // and `read_msghdr` only ever judged that struct **readable**. A
        // caller whose `msghdr` sits in a read-only page gets `EFAULT` here,
        // with the message already taken - Linux's own answer for this shape
        // (`probe_netlink_output_slots.c` B2); what it must never get is the
        // ring-0 fault an unchecked store is.
        if !crate::uaccess::buffer_ok(msghdr, MSGHDR_SIZE, true, from_user) {
            return err::EFAULT;
        }
        let mut flags = 0;
        if ctrunc {
            flags |= MSG_CTRUNC;
        }
        if cut {
            flags |= MSG_TRUNC;
        }
        unsafe {
            ((msghdr + MSGHDR_FLAGS) as *mut i32).write_volatile(flags);
            ((msghdr + MSGHDR_CONTROLLEN) as *mut usize).write_unaligned(used);
        }
        return if truncate { full } else { n } as isize;
    }
    // The read side of a connected pair's end, in scatter-gather form: the
    // caller's whole data room, plus the control chain a unix channel may
    // carry - handed-over descriptors and, for a reader that set
    // `SO_PASSCRED`, the peer's credentials. A zero-length room is a receive
    // too: it answers 0 when the stream is ready and takes nothing, and a
    // control-only read (a zero-length iovec, room for a cmsg) picks up a
    // queued handover.
    if let Some(file) = channel_of_fd(fd) {
        let (name, namelen, iov, iovlen) = match read_msghdr(msghdr, from_user) {
            Ok(fields) => fields,
            Err(e) => return e,
        };
        if !crate::uaccess::buffer_ok(msghdr, MSGHDR_SIZE, true, from_user) {
            return err::EFAULT;
        }
        let room = match DataRoom::parse(iov, iovlen, from_user) {
            Ok(room) => room,
            Err(e) => return e,
        };
        let peek = args[2] & MSG_PEEK != 0;
        // A stream's fault leaves its bytes queued (measured: 12 into
        // `4+unreadable` answered `EFAULT` and the next receive still read
        // all 12), so the room is checked whole before the read - and a peek
        // is no different: Linux validates the buffer even when the call is
        // one that leaves the stream alone (`docs/notes/probes/probe_unix_peek4.c`).
        if let Err(e) = room.validate() {
            return e;
        }
        // A handover that is already due, and no bytes to go with it, is the
        // one case where reading would park forever on something the caller
        // already has in hand: a `sendmsg` that carried descriptors and no
        // bytes leaves the stream exactly where it was, so its record is due
        // the moment it is queued and no byte will ever arrive *with* it. Ask
        // before reading, so the read can answer with the record instead.
        let empty_handover =
            on_channel(&file, |c| c.scm_due()).unwrap_or(false) && !file.inode().poll_ready().read;
        if dontwait(fd, args[2]) && !file.inode().poll_ready().read && !empty_handover {
            return err::EAGAIN;
        }
        let mut n = 0usize;
        if room.is_empty() {
            // A zero-length stream receive is Linux's readiness question: it
            // answers 0 when the stream has something to say - bytes, EOF, or
            // a descriptor handover waiting to be picked up - and takes
            // nothing; on an empty queue it parks like any other receive.
            // Measured on AF_UNIX: a signal that ends that park answers
            // `EINTR` (1000 ms then `EINTR`), where a TCP park of the same
            // shape answers 0 - and the park happens whether or not the caller
            // left room for control data, which is why this is not gated on
            // `wants_control`: a zero-length iovec *with* a cmsg buffer
            // parked on the probe's host exactly as one without did. A peek
            // asks the same question and parks the same way.
            let w = wait_channel(&file);
            if w != 0 {
                return w;
            }
        } else if !empty_handover {
            let got = if peek {
                room.receive(|out| match on_channel(&file, |c| c.peek(out)) {
                    Some(Ok(Some(n))) => Ok((n, n)),
                    Some(Ok(None)) => Ok((0, 0)),
                    Some(Err(e)) => Err(crate::uaccess::err_of(e)),
                    None => Err(err::ENOTSOCK),
                })
            } else {
                room.receive(|out| match file.read(out) {
                    Ok(n) => Ok((n, n)),
                    Err(e) => Err(crate::uaccess::err_of(e)),
                })
            };
            n = match got {
                Ok(n) => n,
                Err(e) => return e,
            };
            // Zero bytes, deliberately: the caller gets the descriptors and a
            // stream that has not ended. A receiver that sees a short read must
            // consult its control buffer before concluding end-of-stream - which
            // is the cost of asking for a record that has no bytes to arrive
            // with, and the alternative is the deadlock it replaces.
        }
        // Report or pop any descriptor handover queued for this channel and
        // decide whether the peer's credentials ride along. A peek reports the
        // same record without taking it - Linux installs the descriptors a
        // peeked `SCM_RIGHTS` carried and delivers them again to the read that
        // consumes the bytes (measured: `docs/notes/probes/probe_unix_peek.c`, both
        // fds live). A handover that crossed a network namespace is delivered
        // like any other: the descriptor's socket resolves against the stack
        // *it* was made in (`net`'s `HOMES`), so the receiver gets a working
        // socket rather than one of its own renumbered - which is Linux's
        // `sk_net` behaviour and the reason that mapping exists.
        let handover = if peek {
            on_channel(&file, |c| c.peek_scm()).flatten()
        } else {
            on_channel(&file, |c| c.take_scm()).flatten()
        };
        let want_cred = match file.inode().as_any().downcast_ref::<UnixSock>() {
            Some(sock) if sock.passcred() => sock.peer_cred(),
            _ => None,
        };
        let cloexec = args[2] & MSG_CMSG_CLOEXEC != 0;
        let (used, trunc) = unsafe {
            emit_unix_control(
                msghdr,
                handover.unwrap_or_default(),
                want_cred,
                cloexec,
                from_user,
            )
        };
        unsafe {
            ((msghdr + MSGHDR_FLAGS) as *mut i32).write_volatile(if trunc {
                MSG_CTRUNC
            } else {
                0
            });
            if name != 0 && namelen != 0 {
                ((msghdr + 8) as *mut u32).write_unaligned(0);
            }
            ((msghdr + MSGHDR_CONTROLLEN) as *mut usize).write_unaligned(used);
        }
        return n as isize;
    }
    // The vsock form: one contiguous read out of the connection, the
    // peer's address into `msg_name` when the caller left room for one,
    // and no control data - a stream carries none.
    if let Ok(file) = crate::sched::current_fds().clone_at(fd)
        && let Some(sock) = file.inode().as_any().downcast_ref::<VsockSock>()
    {
        let (name, namelen, iov, iovlen) = match read_msghdr(msghdr, from_user) {
            Ok(fields) => fields,
            Err(e) => return e,
        };
        let Some((buf, len)) = first_iovec(iov, iovlen, from_user) else {
            return err::EINVAL;
        };
        if len == 0 {
            return err::EINVAL;
        }
        if args[2] & MSG_PEEK != 0 {
            return err::EOPNOTSUPP;
        }
        // Both output rooms are judged **before** the read: the segment the
        // bytes go into (which `first_iovec` never looked at - it only reads
        // the iovec *array*) and the `msghdr` write-back. A stream's own fault
        // leaves its bytes queued on Linux (`probe_netlink_output_slots.c` D1:
        // `EFAULT`, and the next plain receive still read all twelve), so
        // refusing up front is the order that loses nothing - and it is the
        // only one that is not a ring-0 fault here.
        //
        // One ordering question is measured and answered the other way round:
        // an **unconnected** vsock `recvmsg` over an unmapped segment is
        // `ENOTCONN` on Linux (`docs/notes/probes/probe_vsock_iov.c`), so the
        // connection is asked before the room is. `recv_blocking` is what
        // asks, and it only reaches the room once the peer exists - so the
        // guards stay in front of the read and behind nothing else, which
        // answers a connected socket's fault before a byte moves and leaves an
        // unconnected one to its own `ENOTCONN`.
        if !crate::uaccess::buffer_ok(buf, len, true, from_user)
            || !crate::uaccess::buffer_ok(msghdr, MSGHDR_SIZE, true, from_user)
        {
            return err::EFAULT;
        }
        let out = unsafe { slice::from_raw_parts_mut(buf as *mut u8, len) };
        let nonblock = dontwait(fd, args[2]);
        let got = match crate::net::vsock::recv_blocking(sock, out, nonblock) {
            Ok(n) => n,
            Err(e) => return e,
        };
        unsafe {
            ((msghdr + MSGHDR_FLAGS) as *mut i32).write_volatile(0);
            if name != 0
                && namelen != 0
                && got > 0
                && let Some((cid, port)) = crate::net::vsock::peername(sock)
            {
                crate::net::vsock::write_sockaddr_vm(name, msghdr + 8, cid, port);
            }
            ((msghdr + MSGHDR_CONTROLLEN) as *mut u64).write_unaligned(0);
        }
        return got as isize;
    }
    let handle = match socket_handle_of_fd(fd) {
        Ok(handle) => handle,
        Err(e) => return e,
    };
    let (name, namelen, iov, iovlen) = match read_msghdr(msghdr, from_user) {
        Ok(fields) => fields,
        Err(e) => return e,
    };
    let room = match DataRoom::parse(iov, iovlen, from_user) {
        Ok(room) => room,
        Err(e) => return e,
    };
    // The source goes back into `msg_name`, its length into `msg_namelen`
    // at offset 8 - updated in place, as the socklen_t in-out it is.
    let src = if name != 0 && namelen != 0 {
        Some((name, msghdr + 8))
    } else {
        None
    };
    if let Err(e) = validate_source_slot(src) {
        return e;
    }
    if crate::uevent::exists(handle) {
        let got = room.receive(|out| {
            let n = recvmsg_netlink(
                msghdr,
                out.as_mut_ptr() as usize,
                out.len(),
                name,
                handle,
                dontwait(fd, args[2]),
                args[2] & MSG_PEEK != 0,
                args[2] & MSG_TRUNC as usize != 0,
                from_user,
            );
            if n < 0 { Err(n) } else { Ok((n as usize, n)) }
        });
        return match got {
            Ok(n) => n,
            Err(e) => e,
        };
    }
    let nonblock = dontwait(fd, args[2]);
    // The two readings `recvfrom` reads off the same flag word (`MSG_PEEK` and
    // `MSG_TRUNC`), plus what `recvmsg` alone can say: `msg_flags` reports a
    // datagram the buffer cut even though the count returned is the copy's.
    let peek = args[2] & MSG_PEEK != 0;
    let truncate = args[2] & MSG_TRUNC as usize != 0;
    let typ = super::with(handle, |_, entry| entry.typ).unwrap_or(0);
    // A stream checks its whole room first: its own fault leaves the bytes
    // queued (measured), unlike a datagram's - a raw packet whose chain has an
    // unwritable segment is lost with the `EFAULT` (measured), which is the
    // same rule a UDP datagram follows.
    if typ == SOCK_STREAM
        && let Err(e) = room.validate()
    {
        return e;
    }
    let (answer, ttl) = match room.receive(|out| {
        let answer = recv_common(handle, out, src, nonblock, peek, truncate)?;
        // The hop count is read here, while the answer's bytes are still in
        // hand: a chain has scattered them by the time `receive` returns. Only
        // what actually reached the caller's buffer is scattered - a stream
        // receive with `MSG_TRUNC` counted bytes it deliberately did not copy.
        // A raw packet names its own count, because the caller's copy may have
        // been too short to hold the header the octet lives in.
        let ttl = answer.ttl.or_else(|| out.get(8).copied());
        Ok((answer.written, (answer, ttl)))
    }) {
        Ok(answer) => answer,
        Err(e) => return e,
    };
    let n = answer.copied;
    if !crate::uaccess::buffer_ok(msghdr, MSGHDR_SIZE, true, from_user) {
        return err::EFAULT;
    }
    // The one control message this kernel knows is `IP_RECVTTL`: a raw
    // socket that asked to be told the hop count gets it as the control
    // buffer's sole entry, read out of the IP header that rides at the
    // front of every received raw packet. (UDP cannot carry it the same
    // way: smoltcp hands a datagram socket no view of the header its
    // packet arrived under - a recorded divergence.) Every other answer
    // carries no control data, and the length says so: a caller that
    // trusted its own stale `msg_controllen` would otherwise walk a
    // control buffer the kernel never filled - which is exactly how
    // `ping` came to print a word of stack garbage as its ttl.
    let want_ttl = super::with(handle, |_, entry| match entry.channel {
        Channel::Raw { .. } => entry.opts.recv_ttl,
        _ => false,
    })
    .unwrap_or(false);
    let control = unsafe { ((msghdr + MSGHDR_CONTROL) as *const usize).read_volatile() };
    let capacity = unsafe { ((msghdr + MSGHDR_CONTROLLEN) as *const u64).read_volatile() } as usize;
    let mut attached = false;
    // The gate is the **packet's** length, not the copy's: the hop count is
    // read off the packet's own header (below, in `raw_recv`), so a caller
    // whose buffer cut the header short still gets the record. Measured on a
    // current host (`docs/notes/probes/probe_raw_recvmsg.c`, `IP_RECVTTL` with a
    // 4-byte segment against a 36-byte packet: `controllen=24 cmsg_len=20
    // level=0 type=2 ttl=64`) - which is the same reason `RecvAnswer::ttl`
    // exists at all. Gating on the copy instead answered `controllen 0` for
    // exactly the short-buffer shape the option is most useful in.
    if want_ttl && answer.full >= 20 && control != 0 && capacity >= CMSG_RECVTTL_LEN {
        if !crate::uaccess::buffer_ok(control, CMSG_RECVTTL_LEN, true, from_user) {
            return err::EFAULT;
        }
        let ttl = ttl.unwrap_or(0) as u32;
        unsafe {
            let at = |offset: usize| (control + offset) as *mut u8;
            // `cmsg_len` is the record's own unpadded length; the space it
            // occupies is what `msg_controllen` reports.
            (at(0) as *mut u64).write_unaligned(cmsg_len(core::mem::size_of::<i32>()) as u64);
            (at(8) as *mut i32).write_unaligned(SOL_IP as i32); // cmsg_level
            (at(12) as *mut i32).write_unaligned(IP_TTL as i32); // cmsg_type
            (at(16) as *mut u32).write_unaligned(ttl); // the hop limit, as an int
            ((msghdr + MSGHDR_CONTROLLEN) as *mut u64).write_volatile(CMSG_RECVTTL_LEN as u64);
        }
        attached = true;
    }
    if !attached && control != 0 {
        unsafe {
            ((msghdr + MSGHDR_CONTROLLEN) as *mut u64).write_volatile(0);
        }
    }
    // `msg_flags` reports a datagram the buffer cut with `MSG_TRUNC`; a stream
    // has no message boundary to cut, and its own length is the copy's, so the
    // bit stays clear there (measured on both families, the  probe
    // `probe_msg_peek4.c`).
    let cut = answer.full > answer.copied;
    unsafe {
        ((msghdr + MSGHDR_FLAGS) as *mut i32).write_volatile(if cut { MSG_TRUNC } else { 0 });
    }
    if truncate {
        answer.full as isize
    } else {
        n as isize
    }
}

/// What a receive answered. `copied` is how many bytes went into the caller's
/// buffer; `full` is the message's own length, which differs from it only for
/// a datagram the buffer cut. The two are kept apart because `MSG_TRUNC`
/// returns `full` while the copy is `copied`, and because `recvmsg`'s
/// `msg_flags` names the cut with a bit of its own - a short count alone
/// cannot tell "exactly filled" from "cut off".
struct RecvAnswer {
    copied: usize,
    /// How many of those bytes actually reached the caller's buffer. They are
    /// the same number everywhere but one shape: a **stream** receive with
    /// `MSG_TRUNC` counts the bytes it would have copied and copies none of
    /// them (measured). A `recvmsg` into several iovecs scatters this many, so
    /// keeping it apart is what stops that shape writing zeros over a buffer
    /// Linux leaves alone.
    written: usize,
    full: usize,
    endpoint: Option<IpEndpoint>,
    /// The hop count, when the family reads one off the packet it was handed
    /// rather than off the caller's copy. Only a **raw** socket sets it: its
    /// packet starts with the IP header, and `IP_RECVTTL` attaches even when
    /// the caller's buffer cut the header short (measured: a 4-byte segment
    /// against a 36-byte packet still carried `ttl 64`), so reading the octet
    /// back out of the copy would answer 0 for a packet whose header the
    /// caller never saw.
    ttl: Option<u8>,
}

enum RecvStep {
    Got {
        copied: usize,
        written: usize,
        full: usize,
        endpoint: Option<IpEndpoint>,
    },
    Wait,
    Err(isize),
}

fn recv_common(
    handle: usize,
    out: &mut [u8],
    src: Option<(usize, usize)>,
    nonblock: bool,
    peek: bool,
    truncate: bool,
) -> Result<RecvAnswer, isize> {
    let typ = super::with(handle, |_, entry| entry.typ);
    if typ.is_some() {
        let v6 = super::with(handle, |_, entry| matches!(entry.channel, Channel::Inet6));
        if v6.unwrap_or(false) {
            return Err(err::ENETUNREACH);
        }
        // A listening socket has no data of its own to read - the connections
        // it has accepted are their own descriptors - and Linux answers
        // `ENOTCONN` for that (measured), not the `ENOTSOCK` the stream path
        // below would give a channel it does not recognise.
        let listening = super::with(handle, |_, entry| {
            matches!(entry.channel, Channel::TcpListen { .. })
        });
        if listening.unwrap_or(false) {
            return Err(err::ENOTCONN);
        }
    }
    // A raw socket's receive is a datagram door like a UDP socket's, and its
    // `MSG_PEEK` is served here for the same reason: measured on a host that
    // holds `CAP_NET_RAW` (`docs/notes/probes/probe_raw_recvmsg.c`, run inside a user
    // namespace of its own), a peek copies without dequeuing - through a
    // full-size segment and through a zero-length one alike.
    let answer = match typ {
        Some(SOCK_STREAM) => tcp_recv(handle, out, nonblock, peek, truncate)?,
        Some(SOCK_DGRAM) => udp_recv(handle, out, nonblock, peek)?,
        Some(SOCK_RAW) => raw_recv(handle, out, nonblock, peek)?,
        Some(_) => return Err(err::EINVAL),
        None => return Err(err::EBADF),
    };
    if let (Some((addr_ptr, len_ptr)), Some(endpoint)) = (src, answer.endpoint)
        && write_sockaddr_in(addr_ptr, len_ptr, endpoint).is_err()
    {
        return Err(err::EFAULT);
    }
    Ok(answer)
}

/// Drop `n` bytes a stream's receive buffer holds, without copying them.
/// `recv` hands out one contiguous run per call, so a ring that wrapped takes
/// two turns; the count never exceeds what `peek` just returned.
fn dequeue_stream(sock: &mut tcp::Socket, mut n: usize) {
    while n > 0 {
        let taken = sock
            .recv(|data| {
                let k = n.min(data.len());
                (k, k)
            })
            .unwrap_or(0);
        if taken == 0 {
            break;
        }
        n -= taken;
    }
}

/// Pull bytes from a stream socket. End of stream is `Ok(0)` - a FIN read to
/// the end, or a socket that was never really up - and "nothing yet" is the
/// wait-and-retry case, exactly as a pipe read behaves. smoltcp spells the
/// two zero cases differently: an empty buffer is `Ok(0)`, a drained FIN is
/// `Err(Finished)`.
///
/// `peek` is `MSG_PEEK`: look at the front of the buffer without dequeuing it.
/// `truncate` is `MSG_TRUNC`, whose meaning on a stream is not the datagram's
/// Measured on a current host, a stream's `MSG_TRUNC` receives answer the
/// number of bytes they *would* have copied and copy nothing (the  probe
/// `probe_msg_peek4.c`: 3 of 10 answers 3, 100 of 10 answers 10, and the
/// caller's buffer is untouched in both).
fn tcp_recv(
    handle: usize,
    out: &mut [u8],
    nonblock: bool,
    peek: bool,
    truncate: bool,
) -> Result<RecvAnswer, isize> {
    // A zero-length receive is Linux's readiness question with a zero-byte
    // answer: it can park and it can be interrupted, and what it answers is 0
    // either way. Measured on a current host (same probe): with data queued it
    // answers 0 at once and takes nothing; with nothing queued it parks, and a
    // signal that ends the park still answers 0 rather than `EINTR`.
    let empty = out.is_empty();
    loop {
        let step = super::with(handle, |stack, entry| {
            stack.poll_once();
            let Channel::Tcp {
                home,
                handle: sock_handle,
                connected,
                read_bytes,
                ..
            } = &mut entry.channel
            else {
                return RecvStep::Err(err::ENOTSOCK);
            };
            let sock = stack
                .sockets_mut(*home)
                .get_mut::<tcp::Socket>(*sock_handle);
            // A socket that is up is a connection this kernel has now seen,
            // and the record is what tells a later reset apart from a socket
            // that never connected - see `Channel::Tcp`'s `connected`. It
            // covers the socket that still holds bytes a reset left behind,
            // too: `may_recv` is true while the buffer is non-empty.
            if sock.may_recv() {
                *connected = true;
            }
            if empty {
                let report = RecvStep::Got {
                    copied: 0,
                    written: 0,
                    full: 0,
                    endpoint: None,
                };
                if sock.can_recv() {
                    return report;
                }
                return match sock.peek(1) {
                    Ok(_) => RecvStep::Wait,
                    Err(tcp::RecvError::Finished) => report,
                    Err(tcp::RecvError::InvalidState) => RecvStep::Err(if *connected {
                        err::ECONNRESET
                    } else {
                        err::ENOTCONN
                    }),
                };
            }
            // `peek` rather than `peek_slice`: the latter skips smoltcp's own
            // receive-state check, so a reset would read as an empty buffer
            // rather than the `ECONNRESET`/`ENOTCONN` pair below. A zero-length
            // chunk with the connection open is "nothing yet", the same answer
            // an empty receive buffer gives - but `Finished` is **not** that
            // answer: it is end of stream, which is a report (`0`) and not a
            // wait. Conflating them parks a peek at EOF for ever, which is what
            // the pin caught on its first guest run.
            let copied = match sock.peek(out.len()) {
                Ok(chunk) => {
                    let n = chunk.len();
                    if n > 0 && !truncate {
                        out[..n].copy_from_slice(chunk);
                    }
                    Some(n)
                }
                Err(tcp::RecvError::Finished) => None,
                // A read that cannot proceed, and the two reasons are not the
                // same answer: a connection that was **reset** reports
                // `ECONNRESET`, while one that never carried a connection
                // reports `ENOTCONN` (both measured on this host's kernel,
                // `docs/notes/probes/probe-linger.c`). smoltcp spells both
                // `InvalidState` - an `RST` clears the tuple, so the socket is
                // indistinguishable from a fresh one - which is why the
                // `connected` record has to decide it.
                Err(tcp::RecvError::InvalidState) => {
                    return RecvStep::Err(if *connected {
                        err::ECONNRESET
                    } else {
                        err::ENOTCONN
                    });
                }
            };
            match copied {
                None => RecvStep::Got {
                    copied: 0,
                    written: 0,
                    full: 0,
                    endpoint: None,
                },
                Some(0) => RecvStep::Wait,
                Some(n) => {
                    if !peek {
                        dequeue_stream(sock, n);
                        // Bytes handed to the application leave the ring, so
                        // the ring's occupancy no longer remembers them; the
                        // edge count does (`Channel::Tcp`'s `read_bytes`). A
                        // `MSG_PEEK` takes nothing and so moves neither.
                        read_bytes.set(read_bytes.get() + n as u64);
                    }
                    // `MSG_TRUNC` on a stream copies none of the bytes it
                    // counted (measured: the caller's buffer keeps every byte
                    // it came with), and `msg_flags` stays clear because a
                    // stream has no message boundary to cut.
                    RecvStep::Got {
                        copied: n,
                        written: if truncate { 0 } else { n },
                        full: n,
                        endpoint: None,
                    }
                }
            }
        });
        match step {
            Some(RecvStep::Got {
                copied,
                written,
                full,
                endpoint,
            }) => {
                return Ok(RecvAnswer {
                    copied,
                    written,
                    full,
                    endpoint,
                    ttl: None,
                });
            }
            Some(RecvStep::Err(e)) => return Err(e),
            Some(RecvStep::Wait) | None => {}
        }
        if nonblock {
            return Err(err::EWOULDBLOCK);
        }
        if crate::sched::has_deliverable_signal() {
            return if empty {
                Ok(RecvAnswer {
                    copied: 0,
                    written: 0,
                    full: 0,
                    endpoint: None,
                    ttl: None,
                })
            } else {
                Err(err::EINTR)
            };
        }
        // A receive is the door `SO_RCVTIMEO` bounds: the bound is the
        // socket's, read once here, and its expiry is `EAGAIN` (Linux's
        // answer, measured - `docs/notes/` §4.7).
        let woke = park_with_timeout(|| super::socket_ready(handle).read, recv_deadline(handle));
        if woke == err::EAGAIN {
            return Err(err::EAGAIN);
        }
        if woke == err::EINTR {
            return if empty {
                Ok(RecvAnswer {
                    copied: 0,
                    written: 0,
                    full: 0,
                    endpoint: None,
                    ttl: None,
                })
            } else {
                Err(err::EINTR)
            };
        }
    }
}

/// Take one datagram. A first receive on an unbound socket binds an anonymous
/// port, so a reply can find its way back.
///
/// `peek` is `MSG_PEEK`. The whole payload is copied by hand rather than with
/// smoltcp's `recv_slice`, because that call *drops* a datagram the buffer
/// cannot hold and reports `Truncated` - Linux answers the bytes that fitted
/// and, for `recvmsg`, sets `MSG_TRUNC` in `msg_flags`; the count and the cut
/// are then the two lengths `RecvAnswer` carries.
fn udp_recv(
    handle: usize,
    out: &mut [u8],
    nonblock: bool,
    peek: bool,
) -> Result<RecvAnswer, isize> {
    loop {
        let step = super::with(handle, |stack, entry| {
            stack.poll_once();
            let Channel::Udp {
                home,
                handle: sock_handle,
                bound,
                local,
                ..
            } = &mut entry.channel
            else {
                return RecvStep::Err(err::ENOTSOCK);
            };
            if !*bound {
                let port = stack.ephemeral();
                let sock = stack
                    .sockets_mut(*home)
                    .get_mut::<udp::Socket>(*sock_handle);
                if sock.bind(IpListenEndpoint { addr: None, port }).is_err() {
                    return RecvStep::Err(err::EADDRINUSE);
                }
                *bound = true;
                // The first receive is a bind too, and `getsockname` answers
                // from this record rather than from the socket - the same
                // reason the send path records it.
                *local = Some(IpEndpoint::new(IpAddress::v4(0, 0, 0, 0), port));
            }
            let sock = stack
                .sockets_mut(*home)
                .get_mut::<udp::Socket>(*sock_handle);
            // `peek` is the one read: it hands back the whole payload and the
            // sender without dequeuing. A caller that did not ask to peek gets
            // the same message taken off the front afterwards, so the two
            // shapes share one copy and cannot disagree about what fitted.
            let answer = sock.peek().map(|(payload, meta)| {
                let full = payload.len();
                let n = full.min(out.len());
                out[..n].copy_from_slice(&payload[..n]);
                (n, full, meta.endpoint)
            });
            match answer {
                Ok((copied, full, endpoint)) => {
                    if !peek {
                        let _ = sock.recv();
                    }
                    RecvStep::Got {
                        copied,
                        written: copied,
                        full,
                        endpoint: Some(endpoint),
                    }
                }
                Err(udp::RecvError::Exhausted) => RecvStep::Wait,
                // `peek` never truncates - it hands back the whole payload -
                // so this arm is unreachable, and it is still an answer rather
                // than a panic because a `RecvError` is not this kernel's to
                // promise against.
                Err(udp::RecvError::Truncated) => RecvStep::Err(err::EMSGSIZE),
            }
        });
        match step {
            Some(RecvStep::Got {
                copied,
                written,
                full,
                endpoint,
            }) => {
                return Ok(RecvAnswer {
                    copied,
                    written,
                    full,
                    endpoint,
                    ttl: None,
                });
            }
            Some(RecvStep::Err(e)) => return Err(e),
            Some(RecvStep::Wait) | None => {}
        }
        if nonblock {
            return Err(err::EWOULDBLOCK);
        }
        if crate::sched::has_deliverable_signal() {
            return Err(err::EINTR);
        }
        let woke = park_with_timeout(|| super::socket_ready(handle).read, recv_deadline(handle));
        if woke == err::EAGAIN {
            return Err(err::EAGAIN);
        }
        if woke == err::EINTR {
            return Err(err::EINTR);
        }
    }
}

// ---------------------------------------------------------------------------
// raw IP sockets
// ---------------------------------------------------------------------------

/// Send a raw IP packet. As on Linux's IPv4 raw socket without
/// `IP_HDRINCL`, the caller hands over the *protocol payload* (an ICMP
/// message, say) and the kernel builds the IPv4 header in front of it.
/// A destination address is mandatory for raw sockets (there is no
/// `connect` to pin one).
fn raw_send(handle: usize, data: &[u8], dst: Option<IpEndpoint>) -> isize {
    let target = match dst {
        Some(ep) => ep,
        None => return err::EDESTADDRREQ,
    };
    // A caller that named IPPROTO_RAW carries its own IP header when it wants
    // to (Linux's `IPPROTO_RAW` implies `IP_HDRINCL`, measured: a fresh socket
    // reads the option back as 1), and *that* packet goes to the **device**
    // rather than through smoltcp's raw socket. The measurement behind the
    // split is §4.5's: smoltcp's raw emit *discards* a queued packet whose IP
    // protocol byte is not the socket's (`socket/raw.rs`'s `dispatch`: "wrong
    // ip protocol, dropping"), and this channel's socket is bound to `255`
    // while a DHCP client's packet carries `17` - so the packet was queued,
    // `sendto` returned its whole length, and nothing left the machine.
    //
    // Which shape the call is, is read off the packet's own first nibble, not
    // off anything else: Linux answers an `IPPROTO_RAW` socket whose payload
    // starts with a v4 header by sending *it* (the caller's bytes are the
    // packet), and only when the first byte is not `0x4n` does it treat the
    // buffer as a protocol payload in need of the kernel's own header - the
    // same ICMP path `ping` has always used, where no drop can happen because
    // the socket's protocol byte matches what smoltcp stamps into the header
    // it builds. So one branch per shape, and both shapes share the door's
    // rules below.
    if raw_protocol(handle) != Some(IPPROTO_RAW as u8) || !data.first().is_some_and(|b| b >> 4 == 4)
    {
        return raw_emit_through_stack(handle, data, target);
    }
    let mut pkt = alloc::vec::Vec::from(data);
    let (dst_mac, len) = {
        // `new_checked` is where the IHL-at-least-five and fits-the-buffer
        // rules already live; a short or lying header is `EINVAL`, as Linux
        // answers. Version is already known to be 4 from the nibble above.
        let mut packet = match smoltcp::wire::Ipv4Packet::new_checked(&mut pkt[..]) {
            Ok(packet) => packet,
            Err(_) => return err::EINVAL,
        };
        // A header that claims *more* than the call sent is refused the way
        // Linux's `ip_raw_xmit`'s length check refuses it (`EINVAL`) - not
        // truncated onto the wire, which would send a frame whose bytes past
        // the caller's buffer are this kernel's own heap.
        if (packet.total_len() as usize) > data.len() {
            return err::EINVAL;
        }
        packet.set_total_len(data.len() as u16);
        if packet.src_addr() == smoltcp::wire::Ipv4Address::UNSPECIFIED {
            packet.set_src_addr(smoltcp::wire::Ipv4Address::new(
                super::LOCAL_IP[0],
                super::LOCAL_IP[1],
                super::LOCAL_IP[2],
                super::LOCAL_IP[3],
            ));
        }
        if packet.ident() == 0 {
            packet.set_ident(RAW_IDENT.fetch_add(1, core::sync::atomic::Ordering::Relaxed));
        }
        packet.fill_checksum();
        let dst = packet.dst_addr().octets();
        // A broadcast destination needs no neighbour: the limited broadcast is
        // `255.255.255.255`, and a subnet's *directed* broadcast is the
        // all-ones host of one of our own subnets. Either goes to the
        // broadcast MAC and ARPs for nobody.
        let dst_mac = if dst == [255, 255, 255, 255] || super::arp::is_subnet_broadcast(dst) {
            [0xffu8; 6]
        } else {
            // A unicast destination needs the next hop - on-link it is the
            // destination itself, otherwise the router a matching route names
            // (longest prefix first), and no route at all is `ENETUNREACH`,
            // measured on the host. Then the hop's link address, which is the
            // ARP/next-hop lookup smoltcp performs for every socket it sends
            // and which this direct-to-device door has to do for itself
            // (`docs/notes/` §4.5). An unanswered probe is `EHOSTUNREACH`: a
            // synchronous stack cannot queue the frame for a later retry, so
            // it says the frame did not leave rather than returning a length
            // for one that never did.
            let Some(next) = super::arp::next_hop(dst) else {
                return err::ENETUNREACH;
            };
            match super::arp::resolve(next) {
                Ok(mac) => mac,
                Err(e) => return e,
            }
        };
        (dst_mac, packet.total_len() as usize)
    };
    match super::packet::send_frame(dst_mac, crate::link::IPV4_ETHERTYPE, &pkt[..len]) {
        Ok(n) => n as isize,
        Err(e) => e,
    }
}

/// The header-less half of a raw send: the kernel builds the IPv4 header in
/// front of the caller's protocol payload - Linux's `SOCK_RAW` without
/// `IP_HDRINCL`, which is what `ping` speaks - and hands the packet to the
/// smoltcp socket, whose own protocol byte always matches the header stamped
/// here, so §4.5's silent drop cannot fire on this path.
///
/// The one shape that could steal the machine's delivery - a filterless
/// smoltcp raw socket - is never created: `add_raw` binds the channel's number
/// (`Unknown(255)` for the wildcard door), so the door's receive is the seam's
/// own queue (`echo_to_raw_doors`) and this socket's ingress stays empty by
/// construction.
fn raw_emit_through_stack(handle: usize, data: &[u8], target: IpEndpoint) -> isize {
    let sent = super::with(handle, |stack, entry| {
        stack.poll_once();
        let Channel::Raw {
            home,
            handle: sock_handle,
            protocol,
            ..
        } = &entry.channel
        else {
            return Err(err::ENOTSOCK);
        };
        let sock = stack
            .sockets_mut(*home)
            .get_mut::<raw_sock::Socket>(*sock_handle);
        // Build a complete IPv4 packet: 20-byte header + ICMP payload.
        let total_len = 20 + data.len();
        if total_len > 65535 {
            return Err(err::EMSGSIZE);
        }
        let mut pkt = alloc::vec![0u8; total_len];
        // IPv4 header (no options, IHL=5).
        pkt[0] = 0x45; // version=4, IHL=5
        pkt[1] = 0; // DSCP/ECN
        let len = (total_len as u16).to_be_bytes();
        pkt[2] = len[0];
        pkt[3] = len[1];
        pkt[4] = 0;
        pkt[5] = 0; // identification
        pkt[6] = 0x40; // flags: Don't Fragment
        pkt[7] = 0; // fragment offset
        pkt[8] = 64; // TTL
        pkt[9] = *protocol; // protocol
        // checksum = 0 (smoltcp fills it in)
        pkt[10] = 0;
        pkt[11] = 0;
        // source: local IP
        pkt[12] = super::LOCAL_IP[0];
        pkt[13] = super::LOCAL_IP[1];
        pkt[14] = super::LOCAL_IP[2];
        pkt[15] = super::LOCAL_IP[3];
        // destination
        let octets = match target.addr {
            IpAddress::Ipv4(addr) => addr.octets(),
        };
        pkt[16] = octets[0];
        pkt[17] = octets[1];
        pkt[18] = octets[2];
        pkt[19] = octets[3];
        // payload
        pkt[20..].copy_from_slice(data);
        match sock.send_slice(&pkt) {
            Ok(()) => {
                // Queued is not sent: the extra poll emits the frame now, so
                // a fire-and-forget request does not wait for the next poll
                // to leave the machine.
                stack.poll_once();
                Ok(data.len() as isize)
            }
            Err(raw_sock::SendError::BufferFull) => Err(err::ENOMEM),
        }
    });
    match sent {
        Some(Ok(n)) => n,
        Some(Err(e)) => e,
        None => err::EBADF,
    }
}

/// Receive a raw IP packet. As on Linux, the caller is handed the complete
/// IPv4 packet - header and all: `ping` reads its `ttl=` out of that header
/// and filters by its protocol byte, and a delivery that starts at the ICMP
/// octets instead hands every one of those reads the wrong bytes (which is
/// how a stable peer's replies came to print a ttl that wandered the whole
/// 0..=255 range).
/// One packet off a raw socket's queue, in the four answers Linux's door was
/// measured to give (`docs/notes/probes/probe_raw_recvmsg.c`, a host holding
/// `CAP_NET_RAW` through a user namespace of its own, ICMP echo replies on the
/// loopback):
///
/// * a buffer shorter than the packet takes what fits and still reports the
///   packet's own length - a 4-byte segment answered 4 with `MSG_TRUNC` set,
///   and 36 when the caller asked for the flag;
/// * `MSG_PEEK` copies without dequeuing, through a full segment and through a
///   zero-length one alike (0 and `MSG_TRUNC`, the packet still queued);
/// * a zero-length room with no peek takes the packet and copies nothing - the
///   queue is empty afterwards, which is the datagram rule every other message
///   door here follows;
/// * the hop count is read off the packet rather than off the copy, because
///   `IP_RECVTTL` attaches even when the buffer cut the IP header short.
fn raw_recv(
    handle: usize,
    out: &mut [u8],
    nonblock: bool,
    peek: bool,
) -> Result<RecvAnswer, isize> {
    // The wildcard door reads its own queue, not smoltcp's. Its smoltcp socket
    // is bound to `255` and matches no delivered packet by design (§4.5's
    // filterless-socket argument), so the queue the seam fills is the whole of
    // what this family ever receives here - and reading it first is what keeps
    // an ICMP-shaped door from waiting on a slot that can never fill.
    if raw_protocol(handle) == Some(IPPROTO_RAW as u8) {
        return raw_wildcard_recv(handle, out, nonblock, peek);
    }
    loop {
        // A frame that arrived while nobody was parked is taken at the start
        // of every attempt, not only after a park: the NIC seam queues it and
        // wakes whoever waits *then*, and a reader that comes later must still
        // find it. This is the poll-before-try order every other receive here
        // keeps (`tcp_recv`, `udp_recv`, and `service`'s wake in §10.1) - the
        // one the first version of this door forgot, which measured as a
        // blocking `recvfrom` sleeping through a reply already sitting in the
        // stack's own buffers (`EWOULDBLOCK` forever).
        super::with_stack(|stack| stack.poll_once());
        // The packet is received straight into the caller's buffer. It used to
        // land in a fresh 1500-byte `Vec` that was then copied out, which is one
        // heap allocation and one extra pass over up to a full MTU per datagram
        // - and the copy had a second cost: a packet larger than the caller's
        // buffer was detected *after* the allocation had been filled, so the
        // refusal came with the memory already spent. `recv_slice` answers
        // `Truncated` for that case instead, which is the same `EMSGSIZE` with
        // nothing to allocate.
        //
        // What stands here now is the queue's own look: `peek` for the
        // `MSG_PEEK` shape and `recv` for the take, each handing back the whole
        // packet so the copy can be the part that fits while the answer names
        // the packet's own length - which is the difference between this
        // family's truncation and Linux's, measured above.
        let result: Option<Result<RecvAnswer, isize>> = super::with(handle, |stack, entry| {
            stack.poll_once();
            let Channel::Raw {
                home,
                handle: sock_handle,
                ..
            } = &entry.channel
            else {
                return Err(err::ENOTSOCK);
            };
            let sock = stack
                .sockets_mut(*home)
                .get_mut::<raw_sock::Socket>(*sock_handle);
            let packet = if peek { sock.peek() } else { sock.recv() };
            let packet = match packet {
                Ok(packet) => packet,
                Err(raw_sock::RecvError::Exhausted) => return Err(err::EWOULDBLOCK),
                // Neither door truncates: both hand back the whole packet, so
                // this arm is unreachable, and it stays an answer rather than a
                // panic because a `RecvError` is not this kernel's to promise
                // against.
                Err(raw_sock::RecvError::Truncated) => return Err(err::EMSGSIZE),
            };
            let full = packet.len();
            let copied = full.min(out.len());
            out[..copied].copy_from_slice(&packet[..copied]);
            // The hop count and the source address are the IP header's, at
            // their documented offsets - read only when the packet is long
            // enough to have them, which a door that queues whole packets
            // still cannot promise of a runt.
            let ttl = (full > 8).then(|| packet[8]);
            let endpoint = (full >= 20).then(|| {
                IpEndpoint::new(
                    IpAddress::v4(packet[12], packet[13], packet[14], packet[15]),
                    0,
                )
            });
            Ok(RecvAnswer {
                copied,
                written: copied,
                full,
                endpoint,
                ttl,
            })
        });
        match result {
            Some(Ok(answer)) => return Ok(answer),
            Some(Err(e)) if e == err::EWOULDBLOCK && !nonblock => {}
            Some(Err(e)) => return Err(e),
            None => return Err(err::EBADF),
        }
        if nonblock {
            return Err(err::EWOULDBLOCK);
        }
        // Any signal with a handler ends the wait, not just a fatal one, and
        // the signal is left pending for the gate to deliver on the way out.
        // `ping` is the shape this is for: it arms `ITIMER_REAL` with a
        // SIGALRM handler and expects the blocking read to come back `EINTR`
        // once a second so that it can send the next request - a wait that
        // only noticed fatal signals never gave it the chance.
        if crate::sched::has_deliverable_signal() {
            return Err(err::EINTR);
        }
        // The park ends on the stack's own wakeup call - every poll wakes
        // the registered waiters - so the reply is noticed when it arrives,
        // not when the next clock tick happens to fall.
        let woke = park_with_timeout(|| super::socket_ready(handle).read, recv_deadline(handle));
        if woke == err::EAGAIN {
            return Err(err::EAGAIN);
        }
        if woke == err::EINTR {
            return Err(err::EINTR);
        }
    }
}

/// The wildcard door's `recvfrom`: one complete IPv4 packet per call, read off
/// the queue the NIC seam fills (§4.5 - a filterless smoltcp socket would steal
/// the machine's UDP and TCP delivery, so this family's receive is the kernel's
/// own copy, not the stack's). The wait shape is `raw_recv`'s, line for line:
/// `EWOULDBLOCK` non-blocking, any deliverable signal first (`udhcpc` arms a
/// `SIGALRM` and reads again), and the park ends on the stack's wake list. So
/// is the answer's: the copy is what the caller's room holds, the length is the
/// packet's own, `MSG_PEEK` looks without taking, and a zero-length room takes
/// the packet and copies nothing - the same four answers `raw_recv` gives,
/// measured whole on a host that holds `CAP_NET_RAW`.
fn raw_wildcard_recv(
    handle: usize,
    out: &mut [u8],
    nonblock: bool,
    peek: bool,
) -> Result<RecvAnswer, isize> {
    let Some(queue) = raw_echo_queue(handle) else {
        return Err(err::EBADF);
    };
    loop {
        // Drain the device first, every attempt. The seam that fills this
        // door's queue runs only when smoltcp reads a frame, and smoltcp reads
        // one only during a poll - so a reply that arrived while nobody was
        // parked sits in the driver's ring until someone asks for it. This is
        // the poll-before-try order `tcp_recv`/`udp_recv` keep (§10.1's event
        // shape), and the one the door's first version forgot: measured as a
        // blocking `recvfrom` sleeping through a reply already on the machine,
        // and an `MSG_DONTWAIT` read answering `EWOULDBLOCK` forever.
        super::with_stack(|stack| stack.poll_once());
        // A peek looks at the front of the queue and copies out of it without
        // taking it; the take is the pop, and both happen under the one lock -
        // a copy and a pop from two separate critical sections would let a
        // second reader on the same descriptor pop the packet this one copied.
        #[allow(clippy::question_mark)]
        let answer = crate::sync::irq::with(|cs| {
            let mut q = queue.borrow(cs).borrow_mut();
            let Some(slot) = q.front() else {
                return None;
            };
            // The held length is the frame's IP half as it arrived; a caller's
            // smaller buffer truncates the *copy*, never the record - Linux's
            // raw socket hands up the whole packet and lets `msg_flags` say
            // `MSG_TRUNC`, which the answer's `full` is what lets this door
            // report (the sub-gap §4.5 named, closed here).
            let full = slot.len();
            let copied = full.min(out.len());
            out[..copied].copy_from_slice(&slot[..copied]);
            // The sender is the IP header's, at its documented offset - read
            // only when the packet is long enough to have one, which a door
            // that queues whole packets still cannot promise of a truncated
            // frame.
            let src = if full >= 20 {
                IpAddress::v4(slot[12], slot[13], slot[14], slot[15])
            } else {
                IpAddress::Ipv4(Ipv4Address::UNSPECIFIED)
            };
            let ttl = (full > 8).then(|| slot[8]);
            if !peek {
                q.pop_front();
            }
            Some(RecvAnswer {
                copied,
                written: copied,
                full,
                endpoint: Some(IpEndpoint::new(src, 0)),
                ttl,
            })
        });
        if let Some(answer) = answer {
            return Ok(answer);
        }
        if nonblock {
            return Err(err::EWOULDBLOCK);
        }
        if crate::sched::has_deliverable_signal() {
            return Err(err::EINTR);
        }
        // Register before the park and unregister after, the same order
        // `park_until` keeps for the stack-wide list: between the last empty
        // check and the sleep a frame can arrive, and only a task already in
        // the door's list is woken by it.
        let me = crate::sched::current();
        echo_park(handle, me, true);
        let end = crate::sched::block_until_interruptible(|| {
            crate::sync::irq::with(|cs| !queue.borrow(cs).borrow().is_empty())
        });
        echo_park(handle, me, false);
        match end {
            crate::sched::WaitEnd::Interrupted => return Err(err::EINTR),
            crate::sched::WaitEnd::Condition | crate::sched::WaitEnd::Deadline => {}
        }
    }
}

// ---------------------------------------------------------------------------
// bind, listen, names, options
// ---------------------------------------------------------------------------

/// `bind(fd, addr, addrlen)`.
///
/// For a stream socket this only records the endpoint - there is nothing to
/// bind before a connection exists, and `connect` takes the record as its
/// source. A datagram socket binds for real: the receive queue starts
/// holding whatever arrives for the port.
pub(crate) fn handle_bind(args: [usize; 6], from_user: bool) -> isize {
    // AF_UNIX: the path bind. The address is a `sockaddr_un`; the socket's
    // whole namespace story - node, table, news - is `unix::bind_path`.
    if let Ok(file) = crate::sched::current_fds().clone_at(args[0] as i32) {
        if let Some(sock) = file.inode().as_any().downcast_ref::<UnixSock>() {
            let raw = match read_sockaddr_un(args[1], args[2], from_user) {
                Ok(raw) => raw,
                Err(e) => return e,
            };
            return match crate::net::unix::sockaddr_un_addr(&raw) {
                Ok(crate::net::unix::UnixAddrParse::Name(crate::net::unix::UnixAddr::Path(
                    path,
                ))) => crate::net::unix::bind_path(sock, &path),
                Ok(crate::net::unix::UnixAddrParse::Name(
                    crate::net::unix::UnixAddr::Abstract(name),
                )) => crate::net::unix::bind_name(sock, name),
                // An `addrlen` of just the family: Linux makes a name up.
                Ok(crate::net::unix::UnixAddrParse::Autobind) => {
                    crate::net::unix::bind_autobind(sock)
                }
                Err(e) => e,
            };
        }
        // A vsock socket binds a port; the CID in the address is the
        // guest's own whether the caller spells it or the wildcard,
        // because the host assigned it and nothing below the device can
        // change it.
        if let Some(sock) = file.inode().as_any().downcast_ref::<VsockSock>() {
            let (_cid, port) =
                match crate::net::vsock::parse_sockaddr_vm(args[1], args[2], from_user) {
                    Ok(pair) => pair,
                    Err(e) => return e,
                };
            return crate::net::vsock::bind(sock, port);
        }
        // A packet socket's bind records the interface index it is aimed at.
        // One interface exists, so the record changes nothing a filter would
        // not already give - but a second, *different* bind is refused the
        // way Linux refuses rebinding.
        if let Some(sock) = file.inode().as_any().downcast_ref::<PacketSock>() {
            let sll = match crate::net::packet::parse_sll_from_user(args[1], args[2], from_user) {
                Ok(sll) => sll,
                Err(e) => return e,
            };
            return if sock.set_bound(sll.ifindex) {
                0
            } else {
                err::EINVAL
            };
        }
    }
    // The netlink probes look up the *network registry's* handle - a unix
    // socket has none, so it can never be mistaken for one, even though
    // `sockaddr_un` and `sockaddr_nl` share the family's first bytes and a
    // unix bind carries enough bytes to satisfy either reader.
    if let Ok(handle) = socket_handle_of_fd(args[0] as i32)
        && crate::uevent::exists(handle)
    {
        // `struct sockaddr_nl`: family, pad, `nl_pid`, `nl_groups`. Both
        // fields matter here and for different reasons: the groups say which
        // events the socket wants - `nlplug-findfs` binds with every group set,
        // which is how a listener says "tell me about every device event" -
        // and the port id is the address a peer unicasts to. Zero asks for one,
        // which is what libudev does and then reads back with `getsockname`.
        let (pid, groups) = match parse_sockaddr_nl(args[1], args[2], from_user) {
            Ok(pair) => pair,
            Err(e) => return e,
        };
        let (_, prefer) = task_identity();
        return match crate::uevent::bind(handle, pid, groups, prefer) {
            Ok(()) => 0,
            Err(e) => e,
        };
    }
    if let Ok(handle) = socket_handle_of_fd(args[0] as i32)
        && crate::net::rtnl::exists(handle)
    {
        // A route session binds to name its port and join groups. The port id
        // matters beyond ceremony: every dump answer this session reads back
        // carries it in `nlmsg_pid`, and callers that filter on that field -
        // fastfetch's default-route probe - drop everything else as foreign
        // mail. An explicit nonzero pid is honored, zero asks for one.
        const SOCKADDR_NL_SIZE: usize = 12;
        let addr = args[1];
        if args[2] < SOCKADDR_NL_SIZE
            || !crate::uaccess::buffer_ok(addr, SOCKADDR_NL_SIZE, false, from_user)
        {
            return err::EINVAL;
        }
        let family = unsafe { (addr as *const u16).read_unaligned() };
        if family != crate::uevent::AF_NETLINK {
            return err::EINVAL;
        }
        let pid = unsafe { ((addr + 4) as *const u32).read_unaligned() };
        return crate::net::rtnl::bind(handle, pid);
    }

    let fd = args[0] as i32;
    let handle = match socket_handle_of_fd(fd) {
        Ok(handle) => handle,
        Err(e) => return e,
    };
    let endpoint = match parse_sockaddr_in(args[1], args[2], from_user) {
        Ok(endpoint) => endpoint,
        Err(e) => return e,
    };
    let bound = super::with(handle, |stack, entry| {
        match &mut entry.channel {
            // A listening socket's name is what its pool is bound to; Linux
            // answers `EINVAL` for a second `bind` on one (measured), and a
            // name the pool did not use would be a lie `getsockname` tells.
            Channel::TcpListen { .. } => Err(err::EINVAL),
            Channel::Tcp {
                home,
                handle: sock_handle,
                local,
                ..
            } => {
                if local.is_some() {
                    return Err(err::EINVAL);
                }
                // The address decides which interface carries this socket, and
                // it is decided here because `bind` is the first call that can
                // name one: `127.0.0.1` is the loopback's, anything else -
                // including the wildcard - eth0's. The socket has not been
                // touched yet, so the move is free; see `Stack::settle_tcp`.
                let want = super::home_of(endpoint.addr);
                if stack
                    .settle_tcp(
                        home,
                        sock_handle,
                        want,
                        super::tcp_rx_bytes(entry.opts.rcvbuf),
                    )
                    .is_none()
                {
                    return Err(err::ENOBUFS);
                }
                // A port of 0 means "pick one", and it is picked here rather
                // than at connect: `getsockname` has to be able to answer
                // before the caller connects to anything, which is the whole
                // point of binding first. The stack is told at `connect`,
                // which is where smoltcp wants the local endpoint - smoltcp's
                // own `connect` refuses port 0 and takes the source port as an
                // argument.
                let port = if endpoint.port == 0 {
                    match stack.bind_ephemeral(endpoint.addr, entry.opts.reuseaddr) {
                        Some(port) => port,
                        // Every port in the range is held - `EADDRINUSE`, which
                        // is what Linux answers when the ephemeral pool is
                        // exhausted rather than a name the caller chose.
                        None => return Err(err::EADDRINUSE),
                    }
                } else {
                    // One name, one socket. Nothing underneath tracks the
                    // ownership - smoltcp binds each socket on its own and the
                    // interface only picks between them when it polls - so the
                    // table that sees every socket is where the check has to
                    // live. `SO_REUSEADDR` is read here, where it means
                    // something: a `TIME-WAIT` holder is the one name a bind
                    // may take back, and only from a caller that asked
                    // (`net::Stack::tcp_name_taken`). This entry is lifted out
                    // of its slot while the closure runs, so it cannot match
                    // itself.
                    if stack.tcp_name_taken(endpoint, entry.opts.reuseaddr) {
                        return Err(err::EADDRINUSE);
                    }
                    endpoint.port
                };
                *local = Some(IpEndpoint {
                    addr: endpoint.addr,
                    port,
                });
                Ok(())
            }
            // The stub takes no addresses: its family has none to name.
            Channel::Inet6 => Err(err::EAFNOSUPPORT),
            // Raw sockets do not bind: `ping` uses `sendto` with a
            // per-call destination.
            Channel::Raw { .. } => Ok(()),
            Channel::Udp {
                home,
                handle: sock_handle,
                bound,
                local,
                rx_bytes,
                ..
            } => {
                if *bound {
                    return Err(err::EINVAL);
                }
                let addr = match endpoint.addr {
                    IpAddress::Ipv4(v4) if v4.is_unspecified() => None,
                    other => Some(other),
                };
                // The address decides the interface, exactly as it does for a
                // stream socket - and it has to be decided *before* the bind,
                // because that is the call that gives this socket state a new
                // one could not carry.
                let want = super::home_of(endpoint.addr);
                let ring = super::udp_rx_bytes(entry.opts.rcvbuf);
                if ring != *rx_bytes {
                    if stack.resize_udp(*home, sock_handle, ring).is_none() {
                        return Err(err::ENOBUFS);
                    }
                    *rx_bytes = ring;
                }
                if stack
                    .settle_udp(home, sock_handle, want, *rx_bytes)
                    .is_none()
                {
                    return Err(err::ENOBUFS);
                }
                let port = if endpoint.port == 0 {
                    stack.ephemeral()
                } else {
                    endpoint.port
                };
                let sock = stack
                    .sockets_mut(*home)
                    .get_mut::<udp::Socket>(*sock_handle);
                match sock.bind(IpListenEndpoint { addr, port }) {
                    Ok(()) => {
                        *bound = true;
                        // Remember what was actually bound, port and all, so
                        // `getsockname` can answer without asking the socket.
                        *local = Some(IpEndpoint {
                            addr: endpoint.addr,
                            port,
                        });
                        Ok(())
                    }
                    Err(_) => Err(err::EADDRINUSE),
                }
            }
        }
    });
    match bound {
        Some(Ok(())) => 0,
        Some(Err(e)) => e,
        None => err::EBADF,
    }
}

/// `listen(fd, backlog)` - a unix listener's queue opens here, and an IPv4
/// socket's passive-open side opens in `net::tcp_listen`.
///
/// The two are separate because the families are: a unix listener is its own
/// inode with its own queue, where an IPv4 listener is a pool of smoltcp
/// sockets behind a registry entry. What they share is the call, and the
/// refusal for everything else.
pub(crate) fn handle_listen(args: [usize; 6], _from_user: bool) -> isize {
    if let Ok(file) = crate::sched::current_fds().clone_at(args[0] as i32) {
        if let Some(sock) = file.inode().as_any().downcast_ref::<UnixSock>() {
            return match crate::net::unix::listen(sock, args[1] as i32) {
                Ok(()) => 0,
                Err(e) => e,
            };
        }
        // A vsock listener opens the accept queue at the device: from
        // here the host's requests to the port are answered, and `accept`
        // hands out what arrived.
        if let Some(sock) = file.inode().as_any().downcast_ref::<VsockSock>() {
            return crate::net::vsock::listen(sock, args[1] as i32);
        }
    }
    // The IPv4 family: a `SocketInode` whose handle this registry holds.
    // Anything else - a netlink or rtnetlink session, a descriptor that is
    // not a socket - keeps the straight refusal it always had.
    if let Ok(handle) = socket_handle_of_fd(args[0] as i32)
        && let Some(answer) = crate::net::tcp_listen(handle, args[1] as i32)
    {
        return answer;
    }
    err::EOPNOTSUPP
}

/// `accept(fd, addr, addrlen)` - a unix listener hands out the connected
/// socket a `connect` queued; see [`handle_listen`] for the network
/// refusal. The flags of the `accept4` spelling ride through both
/// parameters the modern call separates.
pub(crate) fn handle_accept(args: [usize; 6], _from_user: bool) -> isize {
    accept_common(args[0] as i32, args[1], args[2], 0)
}

/// The accept body for one set of descriptor flags (`SOCK_CLOEXEC |
/// SOCK_NONBLOCK` as `accept4` spells them).
fn accept_common(fd: i32, addr_ptr: usize, len_ptr: usize, flags: usize) -> isize {
    const SOCK_CLOEXEC_F: usize = 0o200_0000;
    const SOCK_NONBLOCK_F: usize = 0x800;
    let listener_arc = match crate::sched::current_fds().clone_at(fd) {
        Ok(f) => f,
        Err(e) => return crate::uaccess::err_of(e),
    };
    // A vsock listener hands out connections the host already made - the
    // device answered each request the moment it arrived, so accept is a
    // queue drain rather than a handshake.
    if let Some(listener) = listener_arc.inode().as_any().downcast_ref::<VsockSock>() {
        let nonblock =
            flags & SOCK_NONBLOCK_F != 0 || fd_status(fd) & crate::vfs::file::O_NONBLOCK != 0;
        let (sock, peer) = match crate::net::vsock::accept(listener, nonblock) {
            Ok(pair) => pair,
            Err(e) => return e,
        };
        let new_fd = match crate::vfs::open_inode(sock) {
            Ok(fd) => fd,
            Err(e) => return crate::uaccess::err_of(e),
        };
        if flags & SOCK_NONBLOCK_F != 0
            && let Ok(file) = crate::sched::current_fds().clone_at(new_fd)
        {
            file.set_status(crate::vfs::file::O_NONBLOCK);
        }
        if flags & SOCK_CLOEXEC_F != 0 {
            let _ = crate::sched::current_fds().fd_flags_set(new_fd, crate::vfs::file::FD_CLOEXEC);
        }
        // The peer's address, when the caller left a slot: the CID and
        // port the connection arrived from, which is what Linux writes
        // back for a vsock accept. The CID narrows to the 32 bits
        // `sockaddr_vm` carries.
        if addr_ptr != 0 && len_ptr != 0 {
            crate::net::vsock::write_sockaddr_vm(addr_ptr, len_ptr, peer.cid as u32, peer.port);
        }
        return new_fd as isize;
    }
    // The IPv4 listener: its completed connections are the queue the poll
    // fills, and accepting one is claiming a socket the pool has already
    // finished a handshake on. Linux's refusals, measured: a bound socket that
    // is not listening is `EINVAL`, and an empty queue on a non-blocking
    // listener is `EAGAIN`.
    if let Ok(handle) = socket_handle_of_fd(fd) {
        let listener_id = super::with(handle, |_, entry| match entry.channel {
            Channel::TcpListen { id, .. } => Some(id),
            _ => None,
        });
        match listener_id {
            Some(Some(id)) => {
                return accept_tcp(handle, id, fd, addr_ptr, len_ptr, flags);
            }
            Some(None) => return err::EINVAL,
            None => {}
        }
    }
    // The borrow that asks "is this a unix socket, and which id" cannot
    // outlive the statement; the id, and the Arc the registry hands back
    // for it, can.
    let Some(listener_id) = listener_arc
        .inode()
        .as_any()
        .downcast_ref::<UnixSock>()
        .map(|sock| sock.id())
    else {
        return err::EOPNOTSUPP;
    };
    // `listener_arc` is deliberately **not** dropped before the lookup: the
    // registry reuses a dead socket's slot, so an id only names the socket it
    // was read from while that socket lives. Holding the file (which holds the
    // socket) across `by_id` makes the pair a fact rather than a race with
    // another thread closing the descriptor.
    let listener = match crate::net::unix::by_id(listener_id) {
        Some(sock) => sock,
        None => return err::EBADF,
    };
    let nonblock =
        flags & SOCK_NONBLOCK_F != 0 || fd_status(fd) & crate::vfs::file::O_NONBLOCK != 0;
    // The accepted socket arrives as the Arc itself, not a slot number to
    // look up: the registry keeps its slots weak, so the only strong
    // reference between here and the fd table is the one `accept_face`
    // hands back. Asking it for an id and then re-resolving that id - the
    // old shape - re-found a slot whose socket had already died the moment
    // the accept returned, and answered `accept` with EBADF.
    //
    // `getsockname` on it answers the listener's name once the caller asks
    // (the write-back below), and with an absent address it is simply a new
    // fd.
    let sock = match crate::net::unix::accept_face(&listener, nonblock) {
        Ok(sock) => sock,
        Err(e) => return e,
    };
    let id = sock.id();
    let new_fd = match crate::vfs::open_inode(sock) {
        Ok(fd) => fd,
        Err(e) => return crate::uaccess::err_of(e),
    };
    if flags & SOCK_NONBLOCK_F != 0
        && let Ok(file) = crate::sched::current_fds().clone_at(new_fd)
    {
        file.set_status(crate::vfs::file::O_NONBLOCK);
    }
    if flags & SOCK_CLOEXEC_F != 0 {
        let _ = crate::sched::current_fds().fd_flags_set(new_fd, crate::vfs::file::FD_CLOEXEC);
    }
    // The caller's `addr`/`addrlen`: Linux writes the **connector's** name
    // there, not the listener's - an unbound client is the bare family and a
    // bound one is the path it bound (measured on a current host,
    // the probe_unix_accept3.c probe).
    //
    // The two pointers are asked about separately, which is Linux's own shape
    // (measured, the probe_unix_accept4.c probe): a NULL `addr` is "I do
    // not want the name" and the call serves it - with `addrlen` left exactly
    // as the caller left it - while a NULL `addrlen` beside a real `addr` is
    // the caller breaking their own word, `EFAULT` (14). The old condition
    // refused nothing and silently skipped both, which served a call Linux
    // refuses.
    if addr_ptr != 0 {
        if len_ptr == 0 {
            return err::EFAULT;
        }
        crate::net::unix::write_peer_by_id(id, addr_ptr, len_ptr);
    }
    new_fd as isize
}

/// `accept4(fd, addr, addrlen, flags)` - `accept` with the two flags the
/// modern spelling takes.
///
/// The flags are validated first, before the socket is looked at - the
/// man page's own order, and the one that matters to a caller probing for
/// the feature: an unknown bit is `EINVAL` whatever the socket is doing.
/// The two known bits belong to the descriptor the accepted connection
/// arrives on, and now that every family accepts through one body they are
/// honoured for all of them - the IPv4 listener sets `O_NONBLOCK` and
/// `FD_CLOEXEC` on the descriptor it hands back, exactly as the unix and vsock
/// listeners already did.
pub(crate) fn handle_accept4(args: [usize; 6], _from_user: bool) -> isize {
    const SOCK_CLOEXEC: usize = 0o200_0000;
    const SOCK_NONBLOCK: usize = 0x800;
    if args[3] & !(SOCK_CLOEXEC | SOCK_NONBLOCK) != 0 {
        return err::EINVAL;
    }
    accept_common(args[0] as i32, args[1], args[2], args[3])
}

/// The descriptor flags `accept` and `accept4` share, as `accept4` spells them.
const SOCK_CLOEXEC_F: usize = 0o200_0000;
const SOCK_NONBLOCK_F: usize = 0x800;

/// An IPv4 `accept`: claim one completed connection from the listener's queue
/// and give it a descriptor of its own.
///
/// The queue is filled by the poll, so this polls before every look and parks
/// on the same question `poll(2)` asks of a listener - `listener_has_pending`
/// Which means a waiter that is woken cannot find the queue empty, and a take
/// that finds it empty cannot have missed a wake.
fn accept_tcp(
    handle: usize,
    id: usize,
    fd: i32,
    addr_ptr: usize,
    len_ptr: usize,
    flags: usize,
) -> isize {
    let nonblock =
        flags & SOCK_NONBLOCK_F != 0 || fd_status(fd) & crate::vfs::file::O_NONBLOCK != 0;
    // The caller's address slot, validated before anything is claimed: a
    // connection taken off the queue and then not reportable would be a
    // connection lost, which is the ordering `recvfrom` already keeps.
    if addr_ptr != 0
        && let Err(e) = validate_source_slot(Some((addr_ptr, len_ptr)))
    {
        return e;
    }
    loop {
        // The listener's own options come out with the connection: Linux copies
        // `SO_REUSEADDR` onto a socket when it is accepted, and that inherited
        // bit is what lets a restart take the port back from the `TIME-WAIT`
        // 4-tuple this very connection will leave behind (see
        // `install_accepted` and `net::Stack::tcp_name_taken`).
        // `SO_RCVTIMEO` comes out with the connection too: Linux copies it onto
        // the accepted socket (measured, `docs/notes/` §4.7 - a listener set to
        // 0.3 s hands the accepted descriptor 0.300000, and its first empty
        // receive answers `EAGAIN` at 304 ms), which is the same inheritance
        // `SO_REUSEADDR` already gets here.
        let step = super::with(handle, |stack, entry| {
            stack.poll_once();
            (
                stack.listener_take(id),
                entry.opts.reuseaddr,
                entry.opts.rcvbuf,
                entry.opts.rcvtimeo,
            )
        });
        match step {
            Some((Some((home, sock_handle)), reuse, rcvbuf, rcvtimeo)) => {
                return install_accepted(
                    home,
                    sock_handle,
                    addr_ptr,
                    len_ptr,
                    flags,
                    nonblock,
                    reuse,
                    rcvbuf,
                    rcvtimeo,
                );
            }
            Some((None, ..)) => {
                if nonblock {
                    return err::EAGAIN;
                }
            }
            None => return err::EBADF,
        }
        if crate::sched::has_deliverable_signal() {
            return err::EINTR;
        }
        let arrived = || {
            super::with(handle, |stack, _| {
                stack.poll_once();
                stack.listener_has_pending(id)
            })
            .unwrap_or(true)
        };
        // `SO_RCVTIMEO` bounds an accept too (measured: a listener set to
        // 0.2 s with no connection answers `EAGAIN` at 207 ms).
        let woke = park_with_timeout(arrived, recv_deadline(handle));
        if woke == err::EAGAIN {
            return err::EAGAIN;
        }
        if woke == err::EINTR {
            return err::EINTR;
        }
    }
}

// The arguments are the ABI's own: each one is a field of the struct this
// call copies in or out, and a bundling type would be a private dialect where
// the uapi has a flat list (AGENTS.md §3, "No private dialects").
#[allow(clippy::too_many_arguments)]
/// Turn one completed connection into a descriptor: the registry entry, the
/// inode, and the flags the caller asked for.
fn install_accepted(
    home: super::Home,
    sock_handle: smoltcp::iface::SocketHandle,
    addr_ptr: usize,
    len_ptr: usize,
    flags: usize,
    nonblock: bool,
    reuseaddr: bool,
    rcvbuf: u32,
    rcvtimeo: (i32, i32),
) -> isize {
    // The peer's address is read *before* the socket becomes an entry: it is
    // the connection's own fact, and the entry hands the same socket to
    // whoever calls `getpeername` later, so the answer must not depend on how
    // it was first asked for.
    let peer = crate::net::tcp_peer(home, sock_handle);
    // `local` is left unset on purpose: `getsockname` then reads the socket's
    // own endpoint, which is the connection's address rather than whatever the
    // listener was bound to. That is the same answer `bind` would have
    // recorded, and one source of truth instead of two.
    // `reuseaddr` is the listener's, carried across: Linux's
    // `inet_csk_clone_lock` copies `SO_REUSEADDR` onto the accepted socket, and
    // that is load-bearing rather than tidiness - a server that closed first
    // leaves *this* connection in `TIME-WAIT` holding the port it listened on,
    // and a restart may only take that port back if the holder had the option
    // set too (`net::Stack::tcp_name_taken`). Without the inheritance the
    // option would not do the one thing it exists for.
    //
    // `rcvbuf` is copied for the same reason, and it is the number the
    // accepted socket reads back: Linux clones the listener's `sk_rcvbuf`
    // (`inet_csk_clone_lock` again) and the child's window is that buffer.
    // The *ring* this connection was built with is the pool socket's, sized
    // from the listener's option when that socket was made - which is the
    // same value unless the option changed between the handshake and this
    // accept (`Stack::set_listener_rx` names that race).
    let handle = match super::adopt_socket(
        Channel::Tcp {
            home,
            handle: sock_handle,
            local: None,
            connected: true,
            seen_read: core::cell::Cell::new(u64::MAX),
            seen_write: core::cell::Cell::new(u64::MAX),
            arrived_read: core::cell::Cell::new(0),
            arrived_write: core::cell::Cell::new(0),
            read_bytes: core::cell::Cell::new(0),
        },
        SOCK_STREAM,
        super::SockOpts {
            reuseaddr,
            rcvbuf,
            rcvtimeo,
            ..super::SockOpts::new(SOCK_STREAM)
        },
    ) {
        Ok(handle) => handle,
        Err(e) => return e,
    };
    let new_fd = match crate::vfs::open_inode(Arc::new(SocketInode { handle })) {
        Ok(fd) => fd,
        Err(e) => return crate::uaccess::err_of(e),
    };
    if nonblock && let Ok(file) = crate::sched::current_fds().clone_at(new_fd) {
        file.set_status(crate::vfs::file::O_NONBLOCK);
    }
    if flags & SOCK_CLOEXEC_F != 0 {
        let _ = crate::sched::current_fds().fd_flags_set(new_fd, crate::vfs::file::FD_CLOEXEC);
    }
    // The caller's `addr`/`addrlen`, when present: the peer a connection came
    // from, which is what Linux writes back for an accepted connection.
    if addr_ptr != 0
        && len_ptr != 0
        && let Some(peer) = peer
    {
        let _ = write_sockaddr_in(addr_ptr, len_ptr, peer);
    }
    new_fd as isize
}

/// One `struct mmsghdr`: a full `struct msghdr` (56 bytes) followed by the
/// `unsigned int msg_len` the multiple-message calls write their per-entry
/// byte counts into, padded to the 8-byte alignment the next record needs.
const MMSGHDR_SIZE: usize = 64;
/// Where `msg_len` sits inside a `struct mmsghdr`.
const MMSGHDR_LEN: usize = 56;
/// The ABI's ceiling on the record count of a multiple-message call - the
/// same `UIO_MAXIOV` the vectored I/O calls are bounded by.
const UIO_MAXIOV: usize = 1024;

/// `sendmmsg(fd, msgvec, vlen, flags)` - `sendmsg` over an array of
/// messages, one syscall for the round trip.
///
/// Each entry is sent as its own `sendmsg`; the byte count lands in the
/// entry's `msg_len` field, and the answer is how many entries went out. An
/// entry that fails ends the call: the count of what already left is the
/// answer - the man page's own "succeeds, and returns the number of messages
/// sent" for the partial case - and nothing is the answer only when nothing
/// left, in which case the failure itself is what the caller hears.
pub(crate) fn handle_sendmmsg(args: [usize; 6], from_user: bool) -> isize {
    let (fd, msgvec, vlen, flags) = (args[0] as i32, args[1], args[2], args[3]);
    if vlen == 0 {
        return 0;
    }
    if vlen > UIO_MAXIOV {
        return err::EINVAL;
    }
    let len = match vlen.checked_mul(MMSGHDR_SIZE) {
        Some(len) => len,
        None => return err::EINVAL,
    };
    // The headers are read and the lengths written back, so both
    // directions of the array must be reachable.
    if !crate::uaccess::buffer_ok(msgvec, len, true, from_user) {
        return err::EFAULT;
    }

    let mut sent = 0usize;
    for index in 0..vlen {
        let at = msgvec + index * MMSGHDR_SIZE;
        let n = handle_sendmsg([fd as usize, at, flags, 0, 0, 0], from_user);
        if n < 0 {
            if sent > 0 {
                return sent as isize;
            }
            return n;
        }
        unsafe { ((at + MMSGHDR_LEN) as *mut u32).write_volatile(n as u32) };
        sent += 1;
    }
    sent as isize
}

/// `recvmmsg(fd, msgvec, vlen, flags, timeout)` - `recvmsg` over an array
/// of messages, with a clock on the whole call.
///
/// A blocking call with no timeout waits the way `recvmsg` itself waits,
/// message by message. A timeout paces the whole call instead: every
/// attempt is a nonblocking one, the deadline is checked between them, and
/// when it expires the answer is how many arrived - zero included, which
/// is the man page's own answer for "the clock ran out before anything
/// came". `MSG_WAITFORONE` is honoured as its name says: after the first
/// message, nothing blocks - whatever is queued arrives and the call
/// answers.
pub(crate) fn handle_recvmmsg(args: [usize; 6], from_user: bool) -> isize {
    const MSG_WAITFORONE: usize = 0x10000;
    let (fd, msgvec, vlen, flags, timeout) = (args[0] as i32, args[1], args[2], args[3], args[4]);
    if vlen == 0 {
        return 0;
    }
    if vlen > UIO_MAXIOV {
        return err::EINVAL;
    }
    let len = match vlen.checked_mul(MMSGHDR_SIZE) {
        Some(len) => len,
        None => return err::EINVAL,
    };
    if !crate::uaccess::buffer_ok(msgvec, len, true, from_user) {
        return err::EFAULT;
    }
    let deadline = if timeout != 0 {
        if !crate::uaccess::buffer_ok(timeout, 16, false, from_user) {
            return err::EFAULT;
        }
        let (sec, nsec) = unsafe {
            (
                (timeout as *const i64).read_volatile(),
                ((timeout + 8) as *const i64).read_volatile(),
            )
        };
        if sec < 0 || !(0..1_000_000_000).contains(&nsec) {
            return err::EINVAL;
        }
        // A timeout is a lower bound, so the sub-second part rounds up -
        // the same fold `ppoll` makes. Both fields were validated above,
        // so both are non-negative and the u64 arithmetic below is the
        // whole story.
        let ms = (sec as u64)
            .saturating_mul(1_000)
            .saturating_add((nsec as u64).div_ceil(1_000_000));
        Some(crate::hal::since_boot_nanos().saturating_add(ms.saturating_mul(1_000_000)))
    } else {
        None
    };
    let wait_for_one = flags & MSG_WAITFORONE != 0;

    let mut received = 0usize;
    for index in 0..vlen {
        let at = msgvec + index * MMSGHDR_SIZE;
        let n = if index == 0 && deadline.is_none() {
            // The first message of an unclocked call is the ordinary
            // blocking receive - `recvmsg`'s own wait.
            handle_recvmsg([fd as usize, at, flags, 0, 0, 0], from_user)
        } else {
            match recv_one_bounded(fd, at, flags, from_user, deadline) {
                Ok(n) => n as isize,
                Err(e) => {
                    if e == err::EWOULDBLOCK && (deadline.is_some() || wait_for_one) {
                        // The clock ran out, or `MSG_WAITFORONE` said one
                        // was enough: the count is the answer, timeout and
                        // all, and a caller with none asks for `EAGAIN`.
                        if received == 0 && wait_for_one {
                            return err::EWOULDBLOCK;
                        }
                        return received as isize;
                    }
                    if e == err::EWOULDBLOCK && received == 0 {
                        return err::EWOULDBLOCK;
                    }
                    if received > 0 {
                        return received as isize;
                    }
                    return e;
                }
            }
        };
        if n < 0 {
            if received > 0 {
                return received as isize;
            }
            return n;
        }
        unsafe { ((at + MMSGHDR_LEN) as *mut u32).write_volatile(n as u32) };
        received += 1;
    }
    received as isize
}

/// One nonblocking `recvmsg` attempt, paced by a deadline: the descriptor
/// is made nonblocking for the duration, and `EWOULDBLOCK` is retried a
/// tick at a time until either data arrives or the clock runs out. The
/// `Err(EWOULDBLOCK)` the clock produces is indistinguishable from the
/// socket's own - deliberately, because to the caller both mean "nothing
/// else is coming now".
fn recv_one_bounded(
    fd: i32,
    at: usize,
    flags: usize,
    from_user: bool,
    deadline: Option<u64>,
) -> Result<usize, isize> {
    let file = crate::sched::current_fds()
        .clone_at(fd)
        .map_err(|_| err::EBADF)?;
    let saved = file.status();
    file.set_status(saved | crate::vfs::file::O_NONBLOCK);
    let answer = loop {
        let n = handle_recvmsg([fd as usize, at, flags, 0, 0, 0], from_user);
        if n != err::EWOULDBLOCK {
            break Ok(n as usize);
        }
        match deadline {
            None => break Err(err::EWOULDBLOCK),
            Some(end) if crate::hal::since_boot_nanos() >= end => break Err(err::EWOULDBLOCK),
            _ => crate::sched::sleep_ticks(1),
        }
    };
    file.set_status(saved);
    answer
}

/// `socketpair(domain, type, protocol, fds)`.
///
/// One shape is real: `AF_UNIX`/`SOCK_STREAM`, a connected, bidirectional
/// byte stream handed back as two descriptors. It is how a program gives a
/// helper process a private channel - busybox's `wget` builds one to talk to
/// its `ssl_client` child, which is the whole of its HTTPS support - so a
/// kernel that answers `EOPNOTSUPP` here cannot do HTTPS at all, however
/// well the TLS library on top of it works.
///
/// There is no Unix-domain *address* here, and no filesystem node: the two
/// ends are anonymous and exist only as descriptors, which is the only kind
/// `socketpair(2)` ever makes.
pub(crate) fn handle_socketpair(args: [usize; 6], from_user: bool) -> isize {
    let (domain, raw_type, protocol, out) = (args[0] as u16, args[1] as u32, args[2], args[3]);
    match domain {
        AF_UNIX => {}
        // A family this kernel speaks, but which has no pair operation: Linux
        // creates the socket, finds no `->socketpair`, and answers
        // `EOPNOTSUPP`. `EAFNOSUPPORT` would say the family is unknown, and a
        // caller that distinguishes the two would draw the wrong conclusion.
        AF_INET | AF_INET6 => return err::EOPNOTSUPP,
        _ => return err::EAFNOSUPPORT,
    }
    let type_bits = raw_type & !(SOCK_NONBLOCK | SOCK_CLOEXEC);
    // A word that is not a socket type at all is the syscall layer's `EINVAL`,
    // before the family is asked. Measured on Linux 7.2.11: 99 is `EINVAL`,
    // `SOCK_RDM` is `ESOCKTNOSUPPORT`, and `SOCK_RAW` is *served* by AF_UNIX -
    // the last is a gap here, answered honestly below.
    if type_bits > 0xf {
        return err::EINVAL;
    }
    let message_pair = match type_bits {
        t if t == SOCK_STREAM as u32 => false,
        // The two types that carry messages: a pair of these is two ends
        // pointing at each other, each `write` one whole message in the
        // other's queue. udevd's worker notification channel is one of them,
        // and it is what its workers announce themselves with.
        t if t == SOCK_DGRAM as u32 || t == SOCK_SEQPACKET as u32 => true,
        _ => return err::ESOCKTNOSUPPORT,
    };
    if protocol != 0 {
        return err::EPROTONOSUPPORT;
    }
    if out == 0 || !crate::uaccess::buffer_ok(out, 2 * size_of::<i32>(), true, from_user) {
        return err::EFAULT;
    }

    // The pair carries the credentials of the process that made it: each
    // end's peer is the other half, and the other half was created here. This
    // is what `getsockopt(SO_PEERCRED)` answers on Linux, and what a
    // compositor's `wl_client_create` asks a launcher socket.
    let creator = crate::net::unix::self_cred();
    let (first, second) = if message_pair {
        let (a, b) = crate::net::unix::pair(type_bits as u16);
        (a as Arc<dyn Inode>, b as Arc<dyn Inode>)
    } else {
        let (a, b) = crate::vfs::pipe::DuplexEnd::pair(creator);
        (a as Arc<dyn Inode>, b as Arc<dyn Inode>)
    };
    let fd0 = match crate::vfs::file::open_inode(first) {
        Ok(fd) => fd,
        Err(e) => return crate::uaccess::err_of(e),
    };
    let fd1 = match crate::vfs::file::open_inode(second) {
        Ok(fd) => fd,
        Err(e) => {
            // The first landed but the allowance ran out on the second: give
            // the first back rather than leak a descriptor the caller never
            // learns the number of.
            let _ = crate::vfs::close(fd0);
            return crate::uaccess::err_of(e);
        }
    };
    let fds = [fd0, fd1];
    let table = crate::sched::current_fds();
    for fd in fds {
        if raw_type & SOCK_CLOEXEC != 0 {
            let _ = table.fd_flags_set(fd, crate::vfs::file::FD_CLOEXEC);
        }
        if raw_type & SOCK_NONBLOCK != 0
            && let Ok(file) = table.clone_at(fd)
        {
            file.set_status(crate::vfs::file::O_NONBLOCK);
        }
    }
    unsafe {
        let slot = out as *mut i32;
        slot.write(fds[0]);
        slot.add(1).write(fds[1]);
    }
    0
}

/// `getsockname(fd, addr, addrlen)`.
/// Read a `sockaddr_un` of at most the header's whole size, as far as the
/// caller's `addrlen` reaches. The length bounds are the parser's question
/// (it owns the family and path rules); this reads the bytes and lets it
/// answer them.
fn read_sockaddr_un(ptr: usize, len: usize, from_user: bool) -> Result<alloc::vec::Vec<u8>, isize> {
    // The bounds are Linux's `unix_mkname`: at least the two family bytes (a
    // caller that names nothing at all is `bind`'s autobind case, measured),
    // and never more than the struct.
    if ptr == 0 || !(2..=2 + crate::net::unix::SUN_PATH_MAX).contains(&len) {
        return Err(err::EINVAL);
    }
    if !crate::uaccess::buffer_ok(ptr, len, false, from_user) {
        return Err(err::EFAULT);
    }
    let mut raw = alloc::vec![0u8; len];
    unsafe {
        core::ptr::copy_nonoverlapping(ptr as *const u8, raw.as_mut_ptr(), len);
    }
    Ok(raw)
}

/// The address of a send whose destination the socket will not look at, read
/// only as far as the syscall layer does: `move_addr_to_kernel` rejects a
/// length beyond `sockaddr_storage` and faults a pointer it cannot read, then
/// hands the copy to the protocol, which is where a connected sequenced-packet
/// send drops it.
///
/// Measured on Linux 7.2.11: such a send with `addrlen` of 110 or 128 and a
/// valid buffer still sends, while a bad pointer is `EFAULT`; a datagram send
/// with the same family-only address answers `EINVAL`.
fn copy_send_address(ptr: usize, len: usize, from_user: bool) -> Result<(), isize> {
    if len == 0 {
        return Ok(());
    }
    if len > 128 {
        return Err(err::EINVAL);
    }
    if ptr == 0 || !crate::uaccess::buffer_ok(ptr, len, false, from_user) {
        return Err(err::EFAULT);
    }
    Ok(())
}

pub(crate) fn handle_getsockname(args: [usize; 6], _from_user: bool) -> isize {
    let fd = args[0] as i32;
    let (addr_ptr, len_ptr) = (args[1], args[2]);
    // A unix socket's name is its bind path (or the empty name before it),
    // written back in `sockaddr_un` form with the in-out length the
    // man page spells.
    if let Ok(file) = crate::sched::current_fds().clone_at(fd) {
        if let Some(sock) = file.inode().as_any().downcast_ref::<UnixSock>() {
            return crate::net::unix::write_name(sock, addr_ptr, len_ptr);
        }
        // A vsock socket's name is the guest CID and the local port -
        // the address a peer would dial to reach it, zeros where nothing
        // was bound, the same shape a fresh AF_INET socket gives.
        if let Some(sock) = file.inode().as_any().downcast_ref::<VsockSock>() {
            let (cid, port) = crate::net::vsock::sockname(sock);
            return crate::net::vsock::write_sockaddr_vm(addr_ptr, len_ptr, cid, port);
        }
        // A packet socket's name is its `sockaddr_ll`: the socket's own
        // protocol number, eth0's index, and the device's MAC - the address
        // a frame it sends will carry as its source.
        if let Some(sock) = file.inode().as_any().downcast_ref::<PacketSock>() {
            return crate::net::packet::sockname(sock, addr_ptr, len_ptr);
        }
    }
    // A device-event socket names itself with the same `sockaddr_nl`, and here
    // the answer is not ceremony: libudev reads its monitor's port id back from
    // `getsockname` and hands it to the sockets that may unicast to it, so an
    // answer of zero - or a refusal - is a monitor nobody can hand a device to.
    if let Some(handle) = uevent_handle_of_fd(fd) {
        const SOCKADDR_NL_SIZE: usize = 12;
        if addr_ptr == 0
            || len_ptr == 0
            || !crate::uaccess::buffer_ok(addr_ptr, SOCKADDR_NL_SIZE, true, true)
            || !crate::uaccess::buffer_ok(len_ptr, 4, true, true)
        {
            return err::EFAULT;
        }
        // A socket that never bound reports the all-zero address, which is what
        // Linux answers and what libudev's own comment about "usually, but not
        // necessarily the pid" is about.
        let (pid, groups) = crate::uevent::port_of(handle).unwrap_or((0, 0));
        write_sockaddr_nl(addr_ptr, len_ptr, pid, groups);
        return 0;
    }
    // A route-netlink session names itself with a `sockaddr_nl`, not a
    // `sockaddr_in`. The port id `bind` assigned is the one thing a caller
    // needs from here: fastfetch's default-route probe reads it back and
    // then filters every dump answer by `nlmsg_pid == portid`, so answering
    // this wrong (or failing it - the fallback callers adopt is their own
    // process id) strands the exchange.
    if let Some(handle) = rtnl_handle_of_fd(fd) {
        const SOCKADDR_NL_SIZE: usize = 12;
        if addr_ptr == 0
            || len_ptr == 0
            || !crate::uaccess::buffer_ok(addr_ptr, SOCKADDR_NL_SIZE, true, true)
            || !crate::uaccess::buffer_ok(len_ptr, 4, true, true)
        {
            return err::EFAULT;
        }
        let pid = crate::net::rtnl::portid(handle).unwrap_or(0);
        write_sockaddr_nl(addr_ptr, len_ptr, pid, 0);
        return 0;
    }
    let handle = match socket_handle_of_fd(fd) {
        Ok(handle) => handle,
        Err(e) => return e,
    };
    if addr_ptr == 0 || len_ptr == 0 {
        return err::EFAULT;
    }
    if !crate::uaccess::buffer_ok(addr_ptr, SOCKADDR_IN_LEN, true, true)
        || !crate::uaccess::buffer_ok(len_ptr, 4, true, true)
    {
        return err::EFAULT;
    }
    // Nothing bound and nothing connected reads back as 0.0.0.0:0, which is
    // what Linux answers for a fresh socket as well.
    let endpoint = super::with(handle, |stack, entry| {
        stack.poll_once();
        match &entry.channel {
            // A listener answers with the name its pool listens on, which is
            // the bound address or the wildcard Linux's implicit bind chose -
            // `0.0.0.0:port`, exactly as Linux reports it.
            Channel::TcpListen { local, .. } => *local,
            Channel::Tcp {
                home,
                handle: sock_handle,
                local,
                ..
            } => match local {
                // The name `bind` settled - the one the caller is asking
                // about, and the one `connect` will send from.
                Some(local) => *local,
                // Not bound, but possibly connected: `connect` picks the
                // source port and hands it to the stack, which knows it even
                // though nothing here recorded it.
                None => stack
                    .sockets_mut(*home)
                    .get_mut::<tcp::Socket>(*sock_handle)
                    .local_endpoint()
                    .unwrap_or(UNSPECIFIED_ENDPOINT),
            },
            Channel::Udp { local, .. } => local.unwrap_or(UNSPECIFIED_ENDPOINT),
            // A raw socket has no bound address; reads back as unspecified.
            Channel::Raw { .. } => UNSPECIFIED_ENDPOINT,
            // A stub that cannot connect reads back as unspecified, the same
            // as a fresh IPv4 socket does.
            Channel::Inet6 => UNSPECIFIED_ENDPOINT,
        }
    });
    match endpoint {
        Some(endpoint) => match write_sockaddr_in(addr_ptr, len_ptr, endpoint) {
            Ok(()) => 0,
            Err(e) => e,
        },
        None => err::EBADF,
    }
}

/// `getpeername(fd, addr, addrlen)`.
pub(crate) fn handle_getpeername(args: [usize; 6], _from_user: bool) -> isize {
    let fd = args[0] as i32;
    let (addr_ptr, len_ptr) = (args[1], args[2]);
    // A unix stream's peer carries no name of its own in this kernel: the
    // client never binds, and the accepted half is a fresh anonymous end -
    // so the answer is the empty `AF_UNIX` sockaddr Linux gives for an
    // unnamed socket. An unconnected one has no peer to name at all,
    // which is `ENOTCONN` and not an empty answer: "nobody is there" is
    // a different fact from "everybody is anonymous".
    if let Ok(file) = crate::sched::current_fds().clone_at(fd) {
        if let Some(sock) = file.inode().as_any().downcast_ref::<UnixSock>() {
            // The peer's name is the one the connect recorded, and "no peer"
            // is `ENOTCONN` rather than an empty answer: a listener and a
            // fresh socket never dialled anything, while a connected end that
            // dialled an *unnamed* peer names that too (the bare family, two
            // bytes) - measured on a current host for a stream pair, a named
            // connection and a datagram sender alike.
            return match crate::net::unix::peer_name(sock) {
                Some(addr) => crate::net::unix::write_addr(Some(&addr), addr_ptr, len_ptr),
                None if sock.is_connected() => {
                    crate::net::unix::write_addr(None, addr_ptr, len_ptr)
                }
                None => err::ENOTCONN,
            };
        }
        // A vsock stream's peer is the CID and port the connection was
        // made with - the two numbers a connected caller can dial back
        // through, and `ENOTCONN` when no peer exists to name.
        if let Some(sock) = file.inode().as_any().downcast_ref::<VsockSock>() {
            return match crate::net::vsock::peername(sock) {
                Some((cid, port)) => {
                    crate::net::vsock::write_sockaddr_vm(addr_ptr, len_ptr, cid, port)
                }
                None => err::ENOTCONN,
            };
        }
    }
    let handle = match socket_handle_of_fd(fd) {
        Ok(handle) => handle,
        Err(e) => return e,
    };
    if addr_ptr == 0 || len_ptr == 0 {
        return err::EFAULT;
    }
    if !crate::uaccess::buffer_ok(addr_ptr, SOCKADDR_IN_LEN, true, true)
        || !crate::uaccess::buffer_ok(len_ptr, 4, true, true)
    {
        return err::EFAULT;
    }
    let endpoint = super::with(handle, |stack, entry| {
        stack.poll_once();
        match &entry.channel {
            // A listener is connected to nobody, which is what Linux answers
            // here (measured), and the same errno an inactive TCP socket gets
            // below.
            Channel::TcpListen { .. } => Err(err::ENOTCONN),
            Channel::Tcp {
                home,
                handle: sock_handle,
                ..
            } => {
                let sock = stack
                    .sockets_mut(*home)
                    .get_mut::<tcp::Socket>(*sock_handle);
                if !sock.is_active() {
                    return Err(err::ENOTCONN);
                }
                match sock.remote_endpoint() {
                    Some(endpoint) => Ok(endpoint),
                    None => Err(err::ENOTCONN),
                }
            }
            Channel::Udp { peer, .. } => match peer {
                Some(endpoint) => Ok(*endpoint),
                None => Err(err::ENOTCONN),
            },
            // Nowhere to be connected to, so no peer to name.
            Channel::Inet6 => Err(err::ENOTCONN),
            // Raw sockets are connectionless; no peer.
            Channel::Raw { .. } => Err(err::ENOTCONN),
        }
    });
    match endpoint {
        Some(Ok(endpoint)) => match write_sockaddr_in(addr_ptr, len_ptr, endpoint) {
            Ok(()) => 0,
            Err(e) => e,
        },
        Some(Err(e)) => e,
        None => err::EBADF,
    }
}

/// `shutdown(fd, how)` - a half-close for streams, a no-op for datagrams.
pub(crate) fn handle_shutdown(args: [usize; 6], _from_user: bool) -> isize {
    const SHUT_RD: usize = 0;
    const SHUT_WR: usize = 1;
    const SHUT_RDWR: usize = 2;

    let how = args[1];
    if how > SHUT_RDWR {
        return err::EINVAL;
    }
    // A `socketpair` end is not in the network stack - it is a pair of buffers
    // with no address and no connection - so its half-close is done on the
    // node itself. Everything else is a network socket, or is not one at all.
    // A connected unix socket half-closes through the same channel a
    // socketpair end does - the `unix_end` the file doors already route by.
    if let Ok(file) = crate::sched::current_fds().clone_at(args[0] as i32)
        && file.inode().unix_id() != 0
    {
        // A unix socket's `shutdown` is a *flag*, not a handshake: Linux's
        // `unix_shutdown` sets it on the socket and returns 0 without ever
        // asking whether there is a peer, so an unconnected stream socket, a
        // listener and a datagram socket all answer 0 (measured on a current
        // host - the probe_unix_shutdown.c probe, every type, every
        // direction, and `how` outside `0..=2` the only refusal). Only the
        // channel, when there is one, has a half to close.
        if let Some(end) = file.inode().unix_end() {
            if how == SHUT_RD || how == SHUT_RDWR {
                end.shut_read();
            }
            if how == SHUT_WR || how == SHUT_RDWR {
                end.shut_write();
            }
        }
        return 0;
    }
    if let Ok(file) = crate::sched::current_fds().clone_at(args[0] as i32)
        && let Some(end) = file.inode().as_duplex()
    {
        if how == SHUT_RD || how == SHUT_RDWR {
            end.shut_read();
        }
        if how == SHUT_WR || how == SHUT_RDWR {
            end.shut_write();
        }
        return 0;
    }
    // A vsock stream half-closes the way the protocol carries it: the
    // write side sends the shutdown packet the device acknowledges, the
    // read side is a local fact the buffered bytes survive.
    if let Ok(file) = crate::sched::current_fds().clone_at(args[0] as i32)
        && let Some(sock) = file.inode().as_any().downcast_ref::<VsockSock>()
    {
        return crate::net::vsock::shutdown(sock, how);
    }

    let handle = match socket_handle_of_fd(args[0] as i32) {
        Ok(handle) => handle,
        Err(e) => return e,
    };
    let done = super::with(handle, |stack, entry| match &entry.channel {
        Channel::Tcp {
            home,
            handle: sock_handle,
            ..
        } => {
            stack
                .sockets_mut(*home)
                .get_mut::<tcp::Socket>(*sock_handle)
                .close();
        }
        Channel::Udp { .. } => {}
        // Raw sockets are connectionless; nothing to tear down.
        Channel::Raw { .. } => {}
        // Nothing is connected, so there is nothing to tear down.
        Channel::Inet6 => {}
        // A listener has no connection to shut down and Linux still answers
        // success for both halves (measured), so the pool is left alone: the
        // connections it has already accepted are their own descriptors, and
        // the queue goes on filling until the listener itself closes.
        Channel::TcpListen { .. } => {}
    });
    match done {
        Some(()) => 0,
        None => err::EBADF,
    }
}

/// `setsockopt(fd, level, optname, optval, optlen)`.
///
/// Every option is remembered so `getsockopt` reads back what the caller set.
/// Four of them also reach the stack: `TCP_NODELAY` switches Nagle off on the
/// live socket, `SO_KEEPALIVE` arms its probe timer, `SO_REUSEADDR` is read
/// by `bind`'s conflict rule - where it says something about a *name* the
/// socket holds or is refused, not about the connection
/// (`net::Stack::tcp_name_taken`) - and `SO_LINGER{on, 0}` makes the last
/// `close` an `abort()` rather than a `close()`, which is the `RST` Linux
/// answers that shape with (`net::Stack::free_entry`). The rest - buffer sizes,
/// and a linger with a non-zero timeout - are recorded only: the timeouts they
/// ask for live in user code (`poll`).
pub(crate) fn handle_setsockopt(args: [usize; 6], from_user: bool) -> isize {
    let (fd, level, optname, optval, optlen) = (args[0] as i32, args[1], args[2], args[3], args[4]);
    // A packet socket's `SOL_PACKET` knobs: group membership, on a machine
    // whose tap hands every socket every frame of the socket's type (see
    // `packet`), is a request for something that is already true - so adding
    // or dropping it succeeds and records nothing it would misreport.
    // Anything else is the family's `ENOPROTOOPT`, Linux's own answer for a
    // level a socket does not carry.
    if let Ok(file) = crate::sched::current_fds().clone_at(fd)
        && file.inode().as_any().downcast_ref::<PacketSock>().is_some()
    {
        const SOL_PACKET: usize = 263;
        const PACKET_ADD_MEMBERSHIP: usize = 1;
        const PACKET_DROP_MEMBERSHIP: usize = 2;
        if level == SOL_PACKET && matches!(optname, PACKET_ADD_MEMBERSHIP | PACKET_DROP_MEMBERSHIP)
        {
            return 0;
        }
        return err::ENOPROTOOPT;
    }
    // A device-event socket takes the two knobs a listener sets on it:
    // `SO_PASSCRED`, which libudev turns on for every monitor it makes and then
    // *requires* to be honoured - it drops a message whose control chain carries
    // no credentials - and the ordinary bookkeeping options, accepted by name so
    // a caller's setup never fails on this family.
    if let Some(handle) = uevent_handle_of_fd(fd) {
        // `SO_DETACH_FILTER` takes **no** value - a NULL `optval` is the
        // caller's normal spelling, and `optlen` 0 - so it is answered before
        // the general "a set needs a value" refusal below. Linux accepts it
        // whether or not a program is attached.
        if level == SOL_SOCKET && optname == SO_DETACH_FILTER {
            crate::uevent::set_filter_attached(handle, false);
            return 0;
        }
        if optval == 0 {
            return err::EINVAL;
        }
        if (level, optname) == (SOL_SOCKET, SO_PASSCRED) {
            if optlen < 4 || !crate::uaccess::buffer_ok(optval, 4, false, from_user) {
                return err::EINVAL;
            }
            let val = unsafe { (optval as *const i32).read_unaligned() };
            crate::uevent::set_passcred(handle, val != 0);
            return 0;
        }
        // `SO_ATTACH_FILTER`/`SO_DETACH_FILTER`: libudev attaches a BPF program
        // to a `NETLINK_KOBJECT_UEVENT` socket as soon as a monitor asks for one
        // subsystem, and `udev_monitor_enable_receiving` applies it before the
        // `bind` - so refusing the attach makes a whole monitor look unbound and
        // a compositor sees no input devices at all (measured: weston 16 with
        // libinput prints "udev: failed to bind the udev monitor", then
        // "failed to create input devices", then dies; the same calls through
        // `libudev.so.1` with no filter added succeed, and return `-ENOPROTOOPT`
        // with one). This kernel has no BPF, so the program is accepted and
        // **not run**: a subscriber receives every device event rather than the
        // filtered subset, which is a superset its own userspace filter narrows.
        // A named gap, and better than a refusal that hides every input device
        // (`docs/notes/` §3.123).
        if level == SOL_SOCKET && (optname == SO_ATTACH_FILTER || optname == SO_DETACH_FILTER) {
            if optname == SO_ATTACH_FILTER
                && (optlen < 2 || !crate::uaccess::buffer_ok(optval, 2, false, from_user))
            {
                return err::EFAULT;
            }
            // Record what the caller did so `getsockopt` answers it and the
            // delivery path can report that the program is attached and not
            // applied. The old bare `return 0` was a silent no-op: a caller
            // that attached a filter was handed every event with no signal.
            if let Some(handle) = uevent_handle_of_fd(fd) {
                crate::uevent::set_filter_attached(handle, optname == SO_ATTACH_FILTER);
            }
            return 0;
        }
        let named = match crate::uevent::option_named(level, optname, true) {
            Ok(named) => named,
            Err(e) => return e,
        };
        // Linux wants the whole value: a 4-byte `struct linger` and a 4-byte
        // `struct timeval` are `EINVAL`, measured (the set probe,
        // `rt/tv2`), while the whole width is accepted.
        let width = named.width();
        if optlen < width || !crate::uaccess::buffer_ok(optval, width, false, from_user) {
            return err::EINVAL;
        }
        // A `struct timeval`'s two fields are eight bytes each and a `struct
        // linger`'s are four, so the value is read field by field rather than
        // word by word.
        let mut first = 0i32;
        let mut second = None;
        let mut index = 0;
        while let Some((_, field_width)) = named.field(index) {
            let value = unsafe {
                if field_width == 8 {
                    ((optval + index * 8) as *const i64).read_unaligned()
                } else {
                    ((optval + index * 4) as *const i32).read_unaligned() as i64
                }
            };
            if index == 0 {
                first = value as i32;
            } else {
                second = Some(value as i32);
            }
            index += 1;
        }
        // The buffer pair is not a plain word: Linux stores the ask doubled and
        // clamped, so a `set(4096)` reads back `8192` - the arithmetic
        // `super::sock_buffer_size` already owns for the IP family.
        let stored = match optname {
            SO_RCVBUF => super::sock_buffer_size(first, super::SOCK_MIN_RCVBUF) as i32,
            SO_SNDBUF => super::sock_buffer_size(first, super::SOCK_MIN_SNDBUF) as i32,
            _ => first,
        };
        // A `struct timeval` is stored the way Linux stores it: the range
        // check (`EDOM` on a bad `tv_usec`) and the rounding to whole
        // milliseconds belong to the pair, not to a field.
        if let (Some(b), Some(opt)) = (second, crate::uevent::pair_second_of(named.first)) {
            if named.layout == crate::uevent::Layout::Timeval {
                let (secs, usecs) = match crate::uevent::normalise_timeval(stored as i64, b as i64)
                {
                    Ok(pair) => pair,
                    Err(e) => return e,
                };
                crate::uevent::option_set(handle, named.first, secs);
                crate::uevent::option_set(handle, opt, usecs);
                return 0;
            }
            crate::uevent::option_set(handle, named.first, stored);
            crate::uevent::option_set(handle, opt, b);
            return 0;
        }
        crate::uevent::option_set(handle, named.first, stored);
        return 0;
    }
    // A unix socket is not in the network registry either; its options are the
    // credential knobs. `SO_PASSCRED` is the one that matters: it makes every
    // read carry the peer's `SCM_CREDENTIALS`. A sender's `SCM_CREDENTIALS`
    // opt-in is accepted too, though this kernel fills the peer's real ids at
    // connect and does not let a sender claim another's.
    if let Ok(file) = crate::sched::current_fds().clone_at(fd)
        && let Some(sock) = file.inode().as_any().downcast_ref::<UnixSock>()
    {
        if level != SOL_SOCKET {
            return err::ENOPROTOOPT;
        }
        // The socket timeouts come first because they are the one pair a unix
        // socket takes as a `struct timeval` rather than a word, and they are
        // not bookkeeping here: they bound this family's parks the way they
        // bound the IP family's (measured: an `AF_UNIX` stream and a
        // `SOCK_DGRAM` pair both answer `EAGAIN` at 257 ms with the option at
        // 0.2 s).
        if matches!(optname, SO_RCVTIMEO | SO_SNDTIMEO) {
            let Some(pair) = read_timeval(fd, optval, optlen, from_user) else {
                return err::EINVAL;
            };
            if optname == SO_RCVTIMEO {
                sock.set_rcvtimeo(pair);
            } else {
                sock.set_sndtimeo(pair);
            }
            return 0;
        }
        if optval == 0 || optlen < 4 || !crate::uaccess::buffer_ok(optval, 4, false, from_user) {
            return err::EINVAL;
        }
        let val = unsafe { (optval as *const i32).read_unaligned() };
        return match optname {
            SO_PASSCRED => {
                sock.set_passcred(val != 0);
                0
            }
            // `SCM_CREDENTIALS` (the sender's opt-in) shares `SO_REUSEADDR`'s
            // number, 2, at this level; it is accepted and recorded, and this
            // kernel always fills the peer's real ids at connect. The ordinary
            // socket bookkeeping options are accepted by name so a caller's
            // setup never fails on the family.
            SO_REUSEADDR | SO_SNDBUF | SO_RCVBUF | SO_KEEPALIVE | SO_LINGER => 0,
            _ => err::ENOPROTOOPT,
        };
    }
    // A `socketpair` end takes the same two knobs, for the same reason it
    // answers the same reads: the caller that sets `SO_PASSCRED` on it is the
    // one that will read `SO_PEERCRED` back.
    if let Ok(file) = crate::sched::current_fds().clone_at(fd)
        && let Some(pair) = file.inode().as_duplex()
    {
        if level != SOL_SOCKET {
            return err::ENOPROTOOPT;
        }
        if matches!(optname, SO_RCVTIMEO | SO_SNDTIMEO) {
            let Some(tv) = read_timeval(fd, optval, optlen, from_user) else {
                return err::EINVAL;
            };
            if optname == SO_RCVTIMEO {
                pair.set_rcvtimeo(tv);
            } else {
                pair.set_sndtimeo(tv);
            }
            return 0;
        }
        if optval == 0 || optlen < 4 || !crate::uaccess::buffer_ok(optval, 4, false, from_user) {
            return err::EINVAL;
        }
        let val = unsafe { (optval as *const i32).read_unaligned() };
        return match optname {
            SO_PASSCRED => {
                pair.set_passcred(val != 0);
                0
            }
            SO_REUSEADDR | SO_SNDBUF | SO_RCVBUF | SO_KEEPALIVE | SO_LINGER => 0,
            _ => err::ENOPROTOOPT,
        };
    }
    // A vsock socket is not in the network registry; its options are the
    // recorded-no-op kind - the four every stream socket is asked for at
    // setup, accepted by name so a caller's setup never fails on a family
    // the kernel does speak.
    if let Ok(file) = crate::sched::current_fds().clone_at(fd)
        && file.inode().as_any().downcast_ref::<VsockSock>().is_some()
    {
        if level != SOL_SOCKET {
            return err::EOPNOTSUPP;
        }
        let _ = (optval, optlen);
        return match optname {
            SO_REUSEADDR | SO_SNDBUF | SO_RCVBUF | SO_KEEPALIVE | SO_LINGER => 0,
            _ => err::ENOPROTOOPT,
        };
    }
    let handle = match socket_handle_of_fd(fd) {
        Ok(handle) => handle,
        Err(e) => return e,
    };
    // An int-valued option is 4 bytes; `struct linger` is two ints; the two
    // socket timeouts are a `struct timeval`, whose fields are 64 bits each -
    // the same 16-byte width the device-event family's table already serves,
    // and Linux refuses a shorter one `EINVAL` (measured, `docs/notes/` §4.7).
    let need = match (level, optname) {
        (SOL_SOCKET, SO_LINGER) => 8,
        (SOL_SOCKET, SO_RCVTIMEO | SO_SNDTIMEO) => 16,
        _ => 4,
    };
    if optval == 0 || optlen < need || !crate::uaccess::buffer_ok(optval, need, false, from_user) {
        return err::EINVAL;
    }
    let val = unsafe { (optval as *const i32).read_unaligned() };
    // The timeval pair is read whole before the store: `normalise_timeval`
    // owns the range check (`EDOM` on a field outside its unit) and the
    // rounding to whole milliseconds, and it has to see both fields at once to
    // carry `{0, 999999}` into `{1, 0}`.
    let timeval = if need == 16 {
        let secs = unsafe { (optval as *const i64).read_unaligned() };
        let usecs = unsafe { ((optval + 8) as *const i64).read_unaligned() };
        match crate::uevent::normalise_timeval(secs, usecs) {
            Ok(pair) => Some(pair),
            Err(e) => return e,
        }
    } else {
        None
    };
    // Two classes are refused before the store, because accepting them would be
    // a claim rather than a record: a name that is **read-only by definition**
    // (a socket cannot be told its own type, domain or pending error), and a
    // **level this socket's protocol stack does not have** (the `SOL_TCP`
    // class on a datagram socket). Both are Linux's own answers, measured on
    // 7.2.11 across every name of the three levels: the `set(2)` side answers
    // `ENOPROTOOPT` for *both* classes - a foreign level included, which is the
    // one place the two doors differ, since the `get(2)` side answers
    // `EOPNOTSUPP` there (`unknown_level_is_unsupported`).
    if matches!(
        (level, optname),
        (
            SOL_SOCKET,
            SO_TYPE | SO_ERROR | SO_DOMAIN | SO_PROTOCOL | SO_ACCEPTCONN
        )
    ) {
        return err::ENOPROTOOPT;
    }
    let sock_typ = super::with(handle, |_, entry| entry.typ).unwrap_or(0);
    if unknown_level_is_unsupported(sock_typ, level) {
        return err::ENOPROTOOPT;
    }
    super::with(handle, |stack, entry| {
        // The smoltcp socket behind this channel, when it is a TCP one. Two of
        // the options below actually steer the stack and so are applied here,
        // not merely remembered; `get_mut` downcasts and panics on a mismatch,
        // so it is only ever called with a handle this `Entry` owns as TCP.
        let tcp_sock = match entry.channel {
            Channel::Tcp {
                home, handle: h, ..
            } => Some((home, h)),
            _ => None,
        };
        match (level, optname) {
            (SOL_SOCKET, SO_REUSEADDR) => entry.opts.reuseaddr = val != 0,
            (SOL_SOCKET, SO_KEEPALIVE) => {
                entry.opts.keepalive = val != 0;
                // Turning keep-alive on arms smoltcp's probe timer; the interval
                // is Linux's default `TCP_KEEPINTVL`, which is the pace it then
                // holds the socket to.
                if let Some((home, h)) = tcp_sock {
                    let interval = (val != 0)
                        .then(|| smoltcp::time::Duration::from_secs(KEEPALIVE_INTERVAL_SECS));
                    stack
                        .sockets_mut(home)
                        .get_mut::<tcp::Socket>(h)
                        .set_keep_alive(interval);
                }
            }
            (SOL_SOCKET, SO_SNDBUF) => {
                entry.opts.sndbuf = super::sock_buffer_size(val, super::SOCK_MIN_SNDBUF);
            }
            (SOL_SOCKET, SO_RCVBUF) => {
                let stored = super::sock_buffer_size(val, super::SOCK_MIN_RCVBUF);
                entry.opts.rcvbuf = stored;
                // The number governs the TCP receive window now, as it does on
                // Linux. A socket still in `Closed` has nothing to lose by
                // being rebuilt with the new ring - its name, if it has one,
                // lives in `local`, not in smoltcp. Past that the ring cannot
                // move (smoltcp sizes the buffer at construction); the number
                // still updates, and the gap is named in `docs/notes/` §4.3.3.
                match &mut entry.channel {
                    Channel::Tcp {
                        home,
                        handle: h,
                        connected,
                        ..
                    } => {
                        if !*connected
                            && matches!(
                                stack.sockets_mut(*home).get_mut::<tcp::Socket>(*h).state(),
                                tcp::State::Closed
                            )
                        {
                            let old_rx =
                                stack.sockets(*home).get::<tcp::Socket>(*h).recv_capacity();
                            stack.drop_tcp(*home, *h);
                            match stack.add_tcp_sized(*home, super::tcp_rx_bytes(stored)) {
                                Some(new) => *h = new,
                                None => {
                                    // The old ring went back before the ask, so
                                    // rebuilding it fits: the socket stays
                                    // usable and the option answers `ENOBUFS`.
                                    *h = stack
                                        .add_tcp_sized(*home, old_rx)
                                        .expect("the ring just refunded fits again");
                                    return crate::err::ENOBUFS;
                                }
                            }
                        }
                    }
                    // A listener's pool is where its future connections get
                    // their window; the accepted ones inherit the number at
                    // accept, and `set_listener_rx` re-makes the waiting pool.
                    Channel::TcpListen { id, .. } => {
                        stack.set_listener_rx(*id, super::tcp_rx_bytes(stored));
                    }
                    // A datagram socket's ring is the queue's budget, so the
                    // number has to reach the ring while the ring is empty.
                    // An unbound, unconnected socket has received nothing; past
                    // that the queue is a fact and the number is recorded for
                    // the next bind (`docs/notes/` §4.3.3).
                    Channel::Udp {
                        home,
                        handle: h,
                        peer,
                        bound,
                        rx_bytes,
                        ..
                    } => {
                        let ring = super::udp_rx_bytes(stored);
                        if !*bound && peer.is_none() && ring != *rx_bytes {
                            stack.resize_udp(*home, h, ring);
                            *rx_bytes = ring;
                        }
                    }
                    _ => {}
                }
            }
            (SOL_SOCKET, SO_LINGER) => {
                let t = unsafe { ((optval + 4) as *const i32).read_unaligned() };
                entry.opts.linger_on = val != 0;
                entry.opts.linger_sec = t;
            }
            (SOL_TCP, TCP_NODELAY) => {
                entry.opts.nodelay = val != 0;
                // `TCP_NODELAY` is Nagle switched off, exactly the inverse of
                // the flag smoltcp names.
                if let Some((home, h)) = tcp_sock {
                    stack
                        .sockets_mut(home)
                        .get_mut::<tcp::Socket>(h)
                        .set_nagle_enabled(val == 0);
                }
            }
            (SOL_IP, IP_RECVTTL) => entry.opts.recv_ttl = val != 0,
            // The two socket timeouts. They bound the waits the receive, send
            // and accept doors park in, which is what Linux does with them on
            // every family (measured: a UDP receive answers `EAGAIN` at 207 ms
            // with the option at 0.2 s, a TCP send at 620 ms once the peer's
            // window is full, and an accept at 207 ms with nothing queued).
            // Storing them here is the whole of the option's job: the deadline
            // is computed at each call, because a timeout bounds a *call* and
            // the value belongs to the *socket*.
            (SOL_SOCKET, SO_RCVTIMEO) => {
                if let Some(pair) = timeval {
                    entry.opts.rcvtimeo = pair;
                }
            }
            (SOL_SOCKET, SO_SNDTIMEO) => {
                if let Some(pair) = timeval {
                    entry.opts.sndtimeo = pair;
                }
            }
            // An option this stack does not model is accepted and forgotten, the
            // way a lenient kernel lets a caller set an exotic one and ignore it.
            _ => {}
        }
        0
    })
    .unwrap_or(0)
}

/// Whether an unknown option name at `level` is `EOPNOTSUPP` rather than
/// `ENOPROTOOPT` for a socket of this type.
///
/// Linux routes an option by its level to the protocol that owns it, and each
/// level class is either present on the socket or absent. Measured on 7.2.11
/// for an unnamed name (`9999`): on a **datagram** socket, `SOL_SOCKET` (1),
/// `SOL_IP` (0) and `SOL_UDP` (17) answer `ENOPROTOOPT` while `SOL_TCP` (6),
/// `132` and `999` answer `EOPNOTSUPP`; on a **stream** socket `SOL_TCP`
/// answers `ENOPROTOOPT` and `17`/`0`/`999` answer `EOPNOTSUPP`. So the rule
/// is "is this level's protocol on this socket", not a fixed list.
fn unknown_level_is_unsupported(typ: u16, level: usize) -> bool {
    let stream = typ == SOCK_STREAM;
    match level {
        // The socket layer itself is on every socket.
        1 => false,
        // The IP layer is on an AF_INET socket of either type.
        0 => false,
        // The transport layer belongs to the socket's own type.
        6 => !stream,
        17 => stream,
        // A protocol this socket never had.
        _ => true,
    }
}

/// The refusal an unmodelled option name gets - Linux's answer, not a zero.
fn unknown_option_answer(level: usize, unsupported: bool) -> isize {
    let _ = level;
    if unsupported {
        err::EOPNOTSUPP
    } else {
        err::ENOPROTOOPT
    }
}

/// `getsockopt(fd, level, optname, optval, optlen)`.
///
/// `SO_TYPE` answers what `socket()` was told; `SO_ERROR` answers zero,
/// because every error this stack has is reported by the call that hit it.
/// Anything else reads back zero - a probe that wanted a real answer gets
/// the neutral one, and a caller checking whether an option *can* be set is
/// not something musl does on these paths.
pub(crate) fn handle_getsockopt(args: [usize; 6], from_user: bool) -> isize {
    let (fd, level, optname, optval, optlen_ptr) =
        (args[0] as i32, args[1], args[2], args[3], args[4]);
    // A device-event socket is not in the network registry either, and it does
    // not answer zero to a question it does not model: Linux's own per-name
    // table applies (`netlink` is a real family there, so `SO_TYPE` is
    // `SOCK_RAW`, an empty buffer reads back its sysctl default and a name the
    // family refuses answers `ENOPROTOOPT` - measured, `docs/notes/` §7.9s).
    // Answering `0` for every unmodelled name was a claim that the socket had
    // been told a value it never stored.
    if let Some(handle) = uevent_handle_of_fd(fd) {
        if optval == 0 || optlen_ptr == 0 {
            return err::EFAULT;
        }
        if !crate::uaccess::buffer_ok(optlen_ptr, 4, true, from_user) {
            return err::EFAULT;
        }
        let cap = unsafe { (optlen_ptr as *const u32).read_unaligned() } as usize;
        if (level, optname) == (SOL_SOCKET, SO_PASSCRED) {
            if cap < 4 || !crate::uaccess::buffer_ok(optval, 4, true, from_user) {
                return err::EINVAL;
            }
            unsafe {
                (optval as *mut i32).write_unaligned(crate::uevent::passcred(handle) as i32);
                (optlen_ptr as *mut u32).write_unaligned(4);
            }
            return 0;
        }
        // `SO_ATTACH_FILTER` reads back whether a program is attached - a
        // `sock_fprog` has no useful empty spelling to hand back, so the answer
        // is the one fact this kernel has: attached (1) or not (0). Linux
        // answers `EINVAL` for a `get` of this name; a caller asking here is
        // one checking whether its own attach stuck, which is exactly the
        // question the silent no-op made unanswerable.
        if level == SOL_SOCKET && optname == SO_ATTACH_FILTER {
            if cap < 4 || !crate::uaccess::buffer_ok(optval, 4, true, from_user) {
                return err::EINVAL;
            }
            unsafe {
                (optval as *mut i32)
                    .write_unaligned(i32::from(crate::uevent::filter_attached(handle)));
                (optlen_ptr as *mut u32).write_unaligned(4);
            }
            return 0;
        }
        let named = match crate::uevent::option_named(level, optname, false) {
            Ok(named) => named,
            Err(e) => return e,
        };
        // Linux truncates rather than refusing a short buffer: it copies the
        // bytes that fit and answers the *full* width in `optlen`. Measured
        // with a 2-byte buffer on `SO_RCVBUF` (the trunc probe), and
        // with `0`, which copies nothing and answers `0`.
        let width = named.width();
        // At most four words: a `struct timeval` is 16 bytes. The row's own
        // expansion supplies the high half of an eight-byte field as
        // `Opt::Zero`, so this loop is the same shape for all three layouts.
        // The index is the *word position* in the expanded field, which is
        // what `named.word(i)` and the write both take; an iterator over
        // `words` would say `value` where the answer is also about `i`.
        let mut words = [0i32; 4];
        #[allow(clippy::needless_range_loop)]
        for i in 0..(width / 4) {
            words[i] = named
                .word(i)
                .and_then(|opt| crate::uevent::option_get(handle, opt))
                .unwrap_or(0);
        }
        // ...and it answers `min(cap, width)`, not always `width`: a 4-byte
        // buffer on `SO_LINGER` copies the first word and reports 4, a 1-byte
        // buffer copies one byte and reports 1. Measured at every cap from 0
        // to 8 in the trunc probe.
        let copy = cap.min(width);
        if copy != 0 && !crate::uaccess::buffer_ok(optval, copy, true, from_user) {
            return err::EFAULT;
        }
        let full = copy / 4;
        // Same shape as the read loop above: `i` is the word position and the
        // byte offset into `optval` at once.
        #[allow(clippy::needless_range_loop)]
        for i in 0..full {
            unsafe {
                ((optval + i * 4) as *mut i32).write_unaligned(words[i]);
            }
        }
        // A partial trailing word is copied byte by byte, little-endian as the
        // word is stored - the shape the same probe measured.
        for i in full * 4..copy {
            let byte = (words[full] >> ((i % 4) * 8)) as u8;
            unsafe {
                ((optval + i) as *mut u8).write_unaligned(byte);
            }
        }
        unsafe {
            (optlen_ptr as *mut u32).write_unaligned(copy as u32);
        }
        return 0;
    }
    // A unix socket's own options, answered before the network registry (which
    // it is not part of) - and the same answers for the anonymous pair
    // `socketpair(2)` makes, which is not in it either. `SO_PEERCRED` is the
    // authentication read: the peer's `ucred`, captured when the connection was
    // made or, for a pair, when it was created. `SO_PASSCRED` reads back
    // whether the reader asked for credentials on every message.
    //
    // The pair is not a corner case: it is the channel a compositor uses to
    // launch its own clients, and libwayland asks it `SO_PEERCRED` before it
    // will take the descriptor at all - a pair that fell through to the
    // registry's `ENOTSOCK` cost weston every client it starts, which is what
    // it did.
    let channel = crate::sched::current_fds()
        .clone_at(fd)
        .ok()
        .and_then(|file| {
            let inode = file.inode();
            inode
                .as_any()
                .downcast_ref::<UnixSock>()
                .map(|s| {
                    (
                        s.peer_cred().unwrap_or_default(),
                        s.passcred(),
                        s.rcvtimeo(),
                        s.sndtimeo(),
                    )
                })
                .or_else(|| {
                    inode
                        .as_duplex()
                        .map(|d| (d.peer_cred(), d.passcred(), d.rcvtimeo(), d.sndtimeo()))
                })
        });
    if let Some((c, passcred, rcvtimeo, sndtimeo)) = channel {
        if level != SOL_SOCKET {
            return err::ENOPROTOOPT;
        }
        if optval == 0 || optlen_ptr == 0 {
            return err::EFAULT;
        }
        if !crate::uaccess::buffer_ok(optlen_ptr, 4, true, from_user) {
            return err::EFAULT;
        }
        let cap = unsafe { (optlen_ptr as *const u32).read_unaligned() } as usize;
        // A unix socket's two timeouts are a `struct timeval`, 16 bytes wide,
        // truncated to the caller's capacity with `optlen = min(cap, 16)` -
        // Linux's rule on every family (measured, `docs/notes/` §4.7).
        if matches!(optname, SO_RCVTIMEO | SO_SNDTIMEO) {
            let pair = if optname == SO_RCVTIMEO {
                rcvtimeo
            } else {
                sndtimeo
            };
            let copy = cap.min(16);
            if copy > 0 && !crate::uaccess::buffer_ok(optval, copy, true, from_user) {
                return err::EFAULT;
            }
            let words: [i32; 4] = [pair.0, 0, pair.1, 0];
            let mut done = 0usize;
            for word in words {
                if done >= copy {
                    break;
                }
                let take = (copy - done).min(4);
                for (i, byte) in word.to_le_bytes().iter().enumerate().take(take) {
                    unsafe { ((optval + done + i) as *mut u8).write_volatile(*byte) };
                }
                done += take;
            }
            unsafe { (optlen_ptr as *mut u32).write_volatile(copy as u32) };
            return 0;
        }
        // (value length, is-cred). Everything else is a 4-byte int.
        let (need, cred) = match optname {
            SO_PEERCRED => (UCREN_LEN, true),
            SO_PASSCRED => (4, false),
            SO_TYPE => (4, false),
            _ => (4, false),
        };
        if cap < 4 || !crate::uaccess::buffer_ok(optval, need.min(cap), true, from_user) {
            return err::EINVAL;
        }
        if cred {
            // The stored peer's ids are mapped through *this* reader's user
            // namespace at the read, which is where Linux renders them.
            let c = observed_cred(c);
            unsafe {
                if cap >= 4 {
                    (optval as *mut u32).write_unaligned(c.pid);
                }
                if cap >= 8 {
                    ((optval + 4) as *mut u32).write_unaligned(c.uid);
                }
                if cap >= 12 {
                    ((optval + 8) as *mut u32).write_unaligned(c.gid);
                }
            }
        } else {
            let value: i32 = match optname {
                SO_PASSCRED => passcred as i32,
                SO_TYPE => SOCK_STREAM as i32,
                // No error is ever pending between calls on a unix channel.
                SO_ERROR => 0,
                _ => 0,
            };
            unsafe {
                (optval as *mut i32).write_unaligned(value);
            }
        }
        unsafe {
            (optlen_ptr as *mut u32).write_unaligned(need as u32);
        }
        return 0;
    }
    // A vsock socket answers the questions a caller asks a stream socket
    // at setup - what it is, whether an error is pending, how big its
    // buffers are - and reads back zeros for the rest, the same permissive
    // answer the INET registry gives its unmodelled options.
    // at setup - what it is, whether an error is pending, how big its
    // buffers are - and reads back zeros for the rest, the same permissive
    // answer the INET registry gives its unmodelled options.
    if let Ok(file) = crate::sched::current_fds().clone_at(fd)
        && file.inode().as_any().downcast_ref::<VsockSock>().is_some()
    {
        if level != SOL_SOCKET {
            return err::EOPNOTSUPP;
        }
        if optval == 0 || optlen_ptr == 0 {
            return err::EFAULT;
        }
        if !crate::uaccess::buffer_ok(optlen_ptr, 4, true, from_user) {
            return err::EFAULT;
        }
        let cap = unsafe { (optlen_ptr as *const u32).read_unaligned() };
        if cap < 4 || !crate::uaccess::buffer_ok(optval, 4, true, from_user) {
            return err::EINVAL;
        }
        let value = match optname {
            SO_TYPE => SOCK_STREAM as i32,
            // Errors are reported by the calls that hit them; none is
            // ever pending between calls.
            SO_ERROR => 0,
            // The window the device advertises per connection - the one
            // real buffer number this family has.
            SO_SNDBUF | SO_RCVBUF => crate::drivers::virtio::VSOCK_PER_CONNECTION_BUFFER as i32,
            _ => 0,
        };
        unsafe {
            (optval as *mut i32).write_volatile(value);
            (optlen_ptr as *mut u32).write_volatile(4);
        }
        return 0;
    }
    let handle = match socket_handle_of_fd(fd) {
        Ok(handle) => handle,
        Err(e) => return e,
    };
    if optval == 0 || optlen_ptr == 0 {
        return err::EFAULT;
    }
    if !crate::uaccess::buffer_ok(optlen_ptr, 4, true, from_user) {
        return err::EFAULT;
    }
    let cap = unsafe { (optlen_ptr as *const u32).read_unaligned() };
    // `SO_LINGER` answers a `struct linger { int l_onoff; int l_linger; }`, so
    // The two socket timeouts are a `struct timeval`: 16 bytes on the wire,
    // and a short buffer is *truncated* with `optlen` answering
    // `min(cap, 16)` rather than refused (measured, `docs/notes/` §4.7: cap 2
    // copies the leading zero words, cap 12 copies twelve bytes and reports
    // twelve, cap 20 copies sixteen and leaves the caller's tail untouched).
    if (level, optname) == (SOL_SOCKET, SO_RCVTIMEO)
        || (level, optname) == (SOL_SOCKET, SO_SNDTIMEO)
    {
        if optval == 0 || optlen_ptr == 0 {
            return err::EFAULT;
        }
        if !crate::uaccess::buffer_ok(optlen_ptr, 4, true, from_user) {
            return err::EFAULT;
        }
        let cap = unsafe { (optlen_ptr as *const u32).read_unaligned() } as usize;
        let pair = super::with(handle, |_, entry| {
            if optname == SO_RCVTIMEO {
                entry.opts.rcvtimeo
            } else {
                entry.opts.sndtimeo
            }
        })
        .unwrap_or((0, 0));
        let copy = cap.min(16);
        if copy > 0 && !crate::uaccess::buffer_ok(optval, copy, true, from_user) {
            return err::EFAULT;
        }
        // Field by field, little-endian, so a buffer that ends inside a field
        // takes the bytes that fit - the same shape the device-event family's
        // table serves.
        let words: [i32; 4] = [pair.0, 0, pair.1, 0];
        let mut done = 0usize;
        for word in words {
            if done >= copy {
                break;
            }
            let take = (copy - done).min(4);
            let bytes = word.to_le_bytes();
            for (i, byte) in bytes.iter().enumerate().take(take) {
                unsafe { ((optval + done + i) as *mut u8).write_volatile(*byte) };
            }
            done += take;
        }
        unsafe { (optlen_ptr as *mut u32).write_volatile(copy as u32) };
        return 0;
    }
    // it is the one option eight bytes wide.
    if (level, optname) == (SOL_SOCKET, SO_LINGER) {
        if cap < 8 || !crate::uaccess::buffer_ok(optval, 8, true, from_user) {
            return err::EINVAL;
        }
        let (on, t) = super::with(handle, |_, entry| {
            (entry.opts.linger_on as i32, entry.opts.linger_sec)
        })
        .unwrap_or((0, 0));
        unsafe {
            (optval as *mut i32).write_unaligned(on);
            ((optval + 4) as *mut i32).write_unaligned(t);
            (optlen_ptr as *mut u32).write_unaligned(8);
        }
        return 0;
    }
    if cap < 4 || !crate::uaccess::buffer_ok(optval, 4, true, from_user) {
        return err::EINVAL;
    }
    // The socket's own type decides which level classes it has (see
    // `unknown_level_is_unsupported`), and `SO_TYPE` has already been answered
    // from the same place, so one lookup serves both.
    let ty = super::with(handle, |_, entry| entry.typ).unwrap_or(0);
    let value = match (level, optname) {
        (SOL_SOCKET, SO_TYPE) => super::with(handle, |_, entry| entry.typ as i32).unwrap_or(0),
        // Errors are reported by the calls that hit them, so a query reads
        // back "no error pending" - which for this stack is always true.
        (SOL_SOCKET, SO_ERROR) => 0,
        (SOL_SOCKET, SO_REUSEADDR) => {
            super::with(handle, |_, entry| entry.opts.reuseaddr as i32).unwrap_or(0)
        }
        (SOL_SOCKET, SO_KEEPALIVE) => {
            super::with(handle, |_, entry| entry.opts.keepalive as i32).unwrap_or(0)
        }
        (SOL_SOCKET, SO_SNDBUF) => {
            super::with(handle, |_, entry| entry.opts.sndbuf as i32).unwrap_or(0)
        }
        (SOL_SOCKET, SO_RCVBUF) => {
            super::with(handle, |_, entry| entry.opts.rcvbuf as i32).unwrap_or(0)
        }
        (SOL_TCP, TCP_NODELAY) => {
            super::with(handle, |_, entry| entry.opts.nodelay as i32).unwrap_or(0)
        }
        (SOL_IP, IP_RECVTTL) => {
            super::with(handle, |_, entry| entry.opts.recv_ttl as i32).unwrap_or(0)
        }
        // The names a socket answers that are *its own identity* rather than
        // a value somebody set: a protocol stack cannot be told them (Linux
        // refuses the set with ENOPROTOOPT) and a query must answer the truth
        // the socket was made with. Measured on 7.2.11 - a `SOCK_DGRAM`
        // socket reads `SO_TYPE` 2, `SO_DOMAIN` 2 and `SO_PROTOCOL` 17, a
        // `SOCK_STREAM` one reads 1/2/6, and `SO_ACCEPTCONN` is 0 until the
        // socket listens.
        (SOL_SOCKET, SO_DOMAIN) => super::with(handle, |_, entry| entry.family as i32).unwrap_or(0),
        (SOL_SOCKET, SO_PROTOCOL) => {
            super::with(handle, |_, entry| entry.protocol as i32).unwrap_or(0)
        }
        (SOL_SOCKET, SO_ACCEPTCONN) => {
            let listening = super::with(handle, |_, entry| {
                matches!(entry.channel, Channel::TcpListen { .. })
            })
            .unwrap_or(false);
            listening as i32
        }
        // A name this stack does not model is a name it cannot answer: Linux
        // answers `ENOPROTOOPT` for an unknown `SOL_SOCKET` name and
        // `EOPNOTSUPP` for a level class this socket does not have (measured:
        // on a datagram socket an unknown name under `SOL_TCP`, `132` or `999`
        // is `EOPNOTSUPP`, while under `SOL_SOCKET`, `SOL_IP` or `SOL_UDP` it
        // is `ENOPROTOOPT`; a `SOCK_STREAM` socket has the `SOL_TCP` class and
        // answers `ENOPROTOOPT` there). Answering zero was a claim that the
        // socket had been told a value nobody stored.
        _ => return unknown_option_answer(level, unknown_level_is_unsupported(ty, level)),
    };
    unsafe {
        (optval as *mut i32).write_volatile(value);
        (optlen_ptr as *mut u32).write_volatile(4);
    }
    0
}

// ---------------------------------------------------------------------------
// msghdr plumbing
// ---------------------------------------------------------------------------

/// Linux's `UIO_MAXIOV`. A chain longer than this is `EMSGSIZE` on both
/// `sendmsg` and `recvmsg` - measured on a current host, one iovec past the
/// cap, where an earlier reading of the man pages would have guessed `EINVAL`.
const IOV_MAX: usize = 1024;

/// The caller's data room for one receive: the iovec chain a `recvmsg` names,
/// or the one buffer a `read`/`recv`/`recvfrom` hands over.
///
/// The stack's receive doors take one contiguous slice, so a chain of more than
/// one non-empty segment is received into a scratch buffer and scattered once
/// the answer knows how many bytes it carries. A chain with exactly one
/// non-empty segment - every `read`, `recv` and `recvfrom`, and the ordinary
/// `recvmsg` - is that segment itself and costs no copy.
struct DataRoom {
    iov: usize,
    iovlen: usize,
    from_user: bool,
    /// The writable bytes the caller offered, capped at `MAX_IO` because that
    /// is the largest room the receive doors accept.
    total: usize,
    /// The only non-empty segment, when the chain has exactly one.
    single: Option<(usize, usize)>,
}

impl DataRoom {
    /// Read the iovec array. The *array* is validated here - an unreadable one
    /// is `EFAULT` - but the segments' pointers are not: a datagram receive is
    /// allowed to take the message before it discovers a segment it cannot
    /// write (Linux does exactly that, measured: a 12-byte datagram into
    /// `4+unreadable` answered `EFAULT` and the queue was empty afterwards),
    /// and `scatter` is where that discovery belongs. A stream calls
    /// `validate` first, because its own fault leaves the bytes queued.
    fn parse(iov: usize, iovlen: usize, from_user: bool) -> Result<Self, isize> {
        if iovlen > IOV_MAX {
            return Err(err::EMSGSIZE);
        }
        let mut room = DataRoom {
            iov,
            iovlen,
            from_user,
            total: 0,
            single: None,
        };
        if iovlen == 0 {
            return Ok(room);
        }
        if iov == 0 || !crate::uaccess::buffer_ok(iov, iovlen * 16, false, from_user) {
            return Err(err::EFAULT);
        }
        let mut single = None;
        let mut non_empty = 0;
        for i in 0..iovlen {
            let (ptr, len) = room.segment(i);
            if len == 0 {
                continue;
            }
            non_empty += 1;
            single = Some((ptr, len));
            room.total = room.total.saturating_add(len);
        }
        room.total = room.total.min(crate::uaccess::MAX_IO);
        if non_empty == 1 {
            room.single = single;
        }
        Ok(room)
    }

    fn segment(&self, i: usize) -> (usize, usize) {
        let base = self.iov + i * 16;
        unsafe {
            (
                (base as *const usize).read_volatile(),
                ((base + 8) as *const usize).read_volatile(),
            )
        }
    }

    fn is_empty(&self) -> bool {
        self.total == 0
    }

    /// Whether every non-empty segment can be written. A stream asks this
    /// before it reads: Linux's `EFAULT` on a stream leaves the bytes queued
    /// (measured: 12 into `4+unreadable` answered `EFAULT`, and the next
    /// receive still read all 12), and the only way to promise that is to
    /// refuse before the take.
    fn validate(&self) -> Result<(), isize> {
        for i in 0..self.iovlen {
            let (ptr, len) = self.segment(i);
            if len == 0 {
                continue;
            }
            if !crate::uaccess::buffer_ok(ptr, len, true, self.from_user) {
                return Err(err::EFAULT);
            }
        }
        Ok(())
    }

    /// Copy `data` into the room, segment by segment, and answer how many bytes
    /// fitted. Segments before an unwritable one keep what was written into
    /// them - the partial copy Linux's `copy_to_iter` makes before it faults.
    fn scatter(&self, data: &[u8]) -> Result<usize, isize> {
        let mut at = 0usize;
        for i in 0..self.iovlen {
            if at == data.len() {
                break;
            }
            let (ptr, len) = self.segment(i);
            if len == 0 {
                continue;
            }
            let take = len.min(data.len() - at);
            if !crate::uaccess::buffer_ok(ptr, take, true, self.from_user) {
                return Err(err::EFAULT);
            }
            unsafe {
                core::ptr::copy_nonoverlapping(data[at..].as_ptr(), ptr as *mut u8, take);
            }
            at += take;
        }
        Ok(at)
    }

    /// Put a message the family already holds (a netlink frame, a packet's
    /// payload) into the caller's room, and answer what fitted.
    fn store(&self, data: &[u8]) -> Result<usize, isize> {
        if let Some((ptr, len)) = self.single {
            if !crate::uaccess::buffer_ok(ptr, len, true, self.from_user) {
                return Err(err::EFAULT);
            }
            let n = data.len().min(len);
            if n > 0 {
                unsafe {
                    core::ptr::copy_nonoverlapping(data.as_ptr(), ptr as *mut u8, n);
                }
            }
            return Ok(n);
        }
        let n = data.len().min(self.total);
        self.scatter(&data[..n])
    }

    /// Receive into the caller's room. `fill` gets one contiguous buffer - the
    /// caller's own when the chain is one segment, else a scratch - and answers
    /// the byte count it wrote plus whatever the family needs to keep. A chain
    /// is scattered only after the answer knows the count.
    fn receive<T>(
        &self,
        fill: impl FnOnce(&mut [u8]) -> Result<(usize, T), isize>,
    ) -> Result<T, isize> {
        if let Some((ptr, len)) = self.single {
            if !crate::uaccess::buffer_ok(ptr, len, true, self.from_user) {
                return Err(err::EFAULT);
            }
            let out = unsafe { slice::from_raw_parts_mut(ptr as *mut u8, len) };
            return fill(out).map(|(_, value)| value);
        }
        // A scratch for the chain's whole room: the family fills it as if the
        // caller had handed one buffer, and `scatter` spreads the answer
        // afterwards. Zeroed rather than uninitialised because a caller reads
        // the segments it offered, not only the ones the kernel wrote.
        let mut scratch = alloc::vec![0u8; self.total];
        let (n, value) = fill(&mut scratch)?;
        let n = n.min(scratch.len());
        self.scatter(&scratch[..n])?;
        Ok(value)
    }
}

/// Read the four fields of a `struct msghdr` that matter here: destination
/// name and length, and the iovec array and its length.
fn read_msghdr(ptr: usize, from_user: bool) -> Result<(usize, u32, usize, usize), isize> {
    if ptr == 0 {
        return Err(err::EFAULT);
    }
    if !crate::uaccess::buffer_ok(ptr, MSGHDR_SIZE, false, from_user) {
        return Err(err::EFAULT);
    }
    unsafe {
        let name = (ptr as *const usize).read_volatile();
        let namelen = ((ptr + 8) as *const u32).read_volatile();
        let iov = ((ptr + 16) as *const usize).read_volatile();
        let iovlen = ((ptr + 24) as *const usize).read_volatile();
        Ok((name, namelen, iov, iovlen))
    }
}

/// Collect `iovlen` iovecs into `data`, validating each against the user
/// address space as it goes. The count is capped where Linux caps it.
fn gather_iovecs(
    iov: usize,
    iovlen: usize,
    from_user: bool,
    data: &mut Vec<u8>,
) -> Result<(), isize> {
    if iovlen > IOV_MAX {
        return Err(err::EMSGSIZE);
    }
    if iovlen == 0 {
        return Ok(());
    }
    if iov == 0 || !crate::uaccess::buffer_ok(iov, iovlen * 16, false, from_user) {
        return Err(err::EFAULT);
    }
    for i in 0..iovlen {
        let base = iov + i * 16;
        let (ptr, len) = unsafe {
            (
                (base as *const usize).read_volatile(),
                ((base + 8) as *const usize).read_volatile(),
            )
        };
        if len == 0 {
            continue;
        }
        if data.len() + len > crate::uaccess::MAX_IO {
            return Err(err::EINVAL);
        }
        if !crate::uaccess::buffer_ok(ptr, len, false, from_user) {
            return Err(err::EFAULT);
        }
        data.extend_from_slice(unsafe { slice::from_raw_parts(ptr as *const u8, len) });
    }
    Ok(())
}

/// The first non-empty iovec, as a raw (pointer, length) pair.
fn first_iovec(iov: usize, iovlen: usize, from_user: bool) -> Option<(usize, usize)> {
    if iovlen == 0 || iov == 0 || !crate::uaccess::buffer_ok(iov, iovlen * 16, false, from_user) {
        return None;
    }
    for i in 0..iovlen {
        let base = iov + i * 16;
        let (ptr, len) = unsafe {
            (
                (base as *const usize).read_volatile(),
                ((base + 8) as *const usize).read_volatile(),
            )
        };
        if len > 0 {
            return Some((ptr, len));
        }
    }
    None
}

// No `#[cfg(test)]` module here, unlike the files beside it: this one is only
// ever compiled for the machine (`src/lib.rs` gates `net` on `target_os =
// "none"`), so a test written in it would never run - which is exactly what the
// three that used to end this file did (NOTES.md §11.1.10, ARCHITECTURE.md §9
// V-11). What they pinned - `send`/`recv` and the `sendmsg`/`recvmsg` shapes on
// a `socketpair`, and its refusals (`EISCONN`, `MSG_DONTWAIT`/`EAGAIN`) - is
// pinned by `user/tests/src/bin/net/t-sockmsg.rs`, which boots. `xtask`'s
// `gates::dead_host_tests` is the check that keeps a fourth from being written.
