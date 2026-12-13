//! The network stack: smoltcp driven by the virtio-net adapter.
//!
//! The protocol machinery - IP, ICMP, ARP, TCP, UDP, retransmission, window
//! management - is smoltcp's. What this module adds is the two seams around
//! it: a [`Device`] implementation that moves frames between smoltcp and the
//! virtio-net driver, and a socket registry that gives every userspace socket
//! a stable handle the fd table can name.
//!
//! # Single core, one lock, no sleeping under it
//!
//! Everything the stack owns lives in one [`Stack`] behind
//! `critical_section::Mutex` - the same lock discipline as the rest of the
//! kernel. The rule that follows from it: no network operation may sleep
//! while holding the lock. Blocking calls therefore run a loop of
//! *lock, poll, try, unlock, park*, where the park ends on the stack's own
//! wakeup call - every task waiting on a socket registers itself with
//! [`subscribe`], and [`service`] wakes the whole list after every poll, so
//! a blocked reader resumes the instant anything moved rather than on the
//! next clock tick. A background task polls the interface once a tick, which
//! is what keeps a connection progressing while nobody is blocked on it.
//!
//! # Addresses
//!
//! The stack comes up static: 10.0.2.15/24 with gateway 10.0.2.2, the shape
//! QEMU's user networking always hands out. DNS is not served by the kernel -
//! musl resolves in userspace over UDP sockets, which is why the UDP path has
//! to work but no resolver lives here.
//!
//! # Two fabrics, because a route lookup is destination-only
//!
//! The loopback is real here - `127.0.0.1` is an address of an interface whose
//! device hands every transmitted frame back to the receiver - and it is a
//! *second* interface with a *second* socket set, which is the part that is not
//! optional. smoltcp's `Interface::route` answers `Some(dst)` when the
//! interface carries an address in `dst`'s prefix and otherwise hands the
//! question to the route table; and `Interface::poll` walks every socket in the
//! set it is given. One interface with one set therefore cannot serve both
//! wires: a `127.0.0.1` connect would either match eth0's default route and
//! leave by the NIC, or - with `127.0.0.0/8` added to eth0 - route "directly"
//! and still leave by the NIC. So a socket belongs to exactly one of the two,
//! [`Home`] records which, and it is decided by the first call that names an
//! address (`bind`, `connect`, `sendto`), since smoltcp has no operation that
//! moves a socket between sets.
//!
//! A raw socket is the one kind that cannot choose: its destination is a
//! per-call argument and one socket cannot serve two sets, so it stays on eth0
//! - which is why `ping 127.0.0.1` still travels the virtual wire (and still
//! works, through slirp) rather than the loopback.

/// Neighbour resolution for the raw-IP door: the cache the seam fills and the
/// ARP probe a unicast send runs (`docs/notes/` §4.5).
pub mod arp;
pub mod packet;
/// The seam's frame counters and buffer pool (§10.4).
///
/// Reached only through `crate::net`, which the host build skips - so its
/// pins live in `t-netstats`, the program that boots, rather than a
/// `cfg(test)` module here that would never run (`gates.rs`'s dead-host-test
/// check enforces exactly that reading, and `net/socket.rs`'s tail note is the
/// precedent).
pub mod pool;
pub mod rtnl;
pub mod socket;
pub mod unix;
pub mod vsock;

/// This module's boot self-test: the read side's arrival arithmetic, which is
/// the one part of an edge's rule that can be checked with no wire, no clock
/// and no second task.
///
/// A **boot** suite rather than a `cfg(test)` one, and that is the whole
/// reason it exists here: `crate::net` is compiled only for `target_os =
/// "none"` (`src/lib.rs`), so a host test inside it would never run - the
/// trap `xtask`'s dead-host-test check names. A `t-*` program cannot pin this
/// either, and that was measured: `t-epoll-socket-edge` passed on the
/// **unfixed** kernel, because a userspace race over a 64 KiB ring under TCG
/// cannot make an occupancy sample land on the same number twice (`docs/notes/`
/// §3.46). The property that the fix is, though, is arithmetic, and arithmetic
/// is deterministic.
#[cfg(all(target_os = "none", feature = "selftest"))]
pub mod kunit;

use alloc::collections::BTreeMap;
use alloc::collections::VecDeque;
use alloc::string::String;
use alloc::sync::Arc;
use alloc::vec::Vec;
use core::sync::atomic::{AtomicU64, AtomicUsize, Ordering};

use smoltcp::iface::{Config, Interface, Route, SocketHandle, SocketSet};
use smoltcp::phy::{Device, DeviceCapabilities, Medium, RxToken, TxToken};
use smoltcp::socket::AnySocket;
use smoltcp::socket::raw as raw_sock;
use smoltcp::socket::tcp;
use smoltcp::socket::udp;
use smoltcp::time::Instant as SmolInstant;
use smoltcp::wire::{
    EthernetAddress, HardwareAddress, IpAddress, IpCidr, IpEndpoint, IpListenEndpoint, IpProtocol,
    Ipv4Address,
};

use crate::drivers::virtio::NetDevice;

/// The address QEMU's user network hands out on its virtual wire.
pub(crate) const LOCAL_IP: [u8; 4] = [10, 0, 2, 15];
/// QEMU's default gateway on the same virtual wire.
pub(crate) const GATEWAY_IP: [u8; 4] = [10, 0, 2, 2];
const PREFIX_LEN: u8 = 24;
/// The virtual router: everything not on the local wire goes here.
const GATEWAY: [u8; 4] = [10, 0, 2, 2];
const MTU: usize = 1500;

/// Where anonymous local ports start - the range Linux draws from, so a port
/// in it never collides with one a server would deliberately bind.
const EPHEMERAL_MIN: u16 = 32768;
const EPHEMERAL_MAX: u16 = 60999;

/// Per-socket TCP window. A bigger receive window lets a bulk transfer fill
/// the pipe; the transmit side needs less, since slirp drains it promptly.
///
/// The receive side is sized against the device's ring rather than picked
/// freely: the window advertised to a peer is `min(this buffer, the ring's
/// capacity)`, so a buffer much larger than the ring would only promise
/// something the ring cannot hold. Sixty-four kilobytes is under the 128 KiB
/// the sixty-four receive buffers add up to, which is the pair this machine
/// was measured with.
///
/// It is also exactly [`tcp_rx_bytes`] of a fresh stream socket's stored
/// `SO_RCVBUF` (131072 / 2), so a caller who never sets the option and one who
/// asks for the default get the same ring.
const TCP_RX_BYTES: usize = 64 * 1024;
const TCP_TX_BYTES: usize = 16 * 1024;

/// The ceiling a TCP receive ring may reach, whatever `SO_RCVBUF` stores.
///
/// `SO_RCVBUF`'s number is Linux's up to the sysctl maximum, but this kernel
/// allocates the ring when the socket is made, where Linux charges its receive
/// memory as data arrives - so an ask of the sysctl maximum (8 MiB stored)
/// would cost eight eager mebibytes per socket and a handful of sockets would
/// end the machine (§8.0's allocator panics). The ring is therefore capped at
/// twice the stack's default; a larger ask still reads back its Linux number,
/// and the *window* it buys is named in `docs/notes/` §4.3.3 rather than
/// silently believed.
pub(crate) const TCP_RX_MAX: usize = 2 * TCP_RX_BYTES;

/// The receive ring a stream socket's stored `SO_RCVBUF` buys.
///
/// The stored figure is **twice** the ask (Linux's memory-versus-data
/// convention, `sock_buffer_size`), and per-`skb` overhead takes about half of
/// it back: measured on a current host, an accepted socket reading 65536
/// absorbed 47104 bytes from an 8192-byte client send buffer, and one reading
/// 524288 absorbed 212886 (`docs/notes/probes/probe_tcp_rcvbuf.c`, Linux 7.2.11). So
/// the ring is half the stored number, capped at [`TCP_RX_MAX`]. The floor is
/// the option's own: the smallest stored figure is 2304, which buys a
/// 1152-byte window - smaller than an MSS, and legal TCP.
pub(crate) fn tcp_rx_bytes(stored: u32) -> usize {
    ((stored as usize) / 2).clamp(1, TCP_RX_MAX)
}

/// The receive ring a datagram socket's stored `SO_RCVBUF` buys.
///
/// The measured shape (the probe.c probe, Linux 7.2.11, 1400-byte
/// datagrams on loopback): the depth a socket queues before a non-blocking
/// receive answers `EAGAIN` is the *stored memory figure*, charged per datagram
/// at about its size plus an `skb`'s overhead — `SO_RCVBUF` asked 1024 stored
/// 2304 and queued 1, asked 4096 stored 8192 queued 3, asked 16384 stored 32768
/// queued 14, asked 65536 stored 131072 queued 56, and the 212992 default
/// queued 92. So the number is the queue's budget, not only a number to read
/// back.
///
/// This kernel builds the ring when the socket is made (allocation happens at
/// the option, where the socket's own memory is charged eagerly), so the stored
/// figure is the payload budget **capped** at [`UDP_RX_MAX`]: 212992 would be a
/// third of a mebibyte of eager buffer per datagram socket, and the allocator
/// panics on failure (§8.0). A larger ask still reads back its Linux number and
/// the cap is named in `docs/notes/` §4.3.3 rather than silently believed.
pub(crate) const UDP_RX_MAX: usize = 64 * 1024;

/// The ring bytes a datagram socket's stored `SO_RCVBUF` buys: the stored
/// figure itself, floored at the smallest ring a datagram fits in and capped at
/// [`UDP_RX_MAX`].
pub(crate) fn udp_rx_bytes(stored: u32) -> usize {
    (stored as usize).clamp(1024, UDP_RX_MAX)
}

/// Metadata slots for a ring of `bytes`. One slot per 1 KiB of budget, so a
/// queue of small datagrams is bounded by slots and a queue of full ones by
/// bytes - Linux's own bound is memory, and the per-slot figure here is the
/// order its `skb` overhead lands at (a 1400-byte datagram is charged about
/// 2.3 KiB there, or one slot plus its bytes here).
fn udp_rx_slots(bytes: usize) -> usize {
    (bytes / 1024).clamp(1, 256)
}

/// The wildcard raw door's receive queue (`Channel::Raw`'s field, and the type
/// `socket::echo_to_raw_doors` fills): complete IPv4 packets, oldest first,
/// each at the length it arrived with. Named here because both this module's
/// channel and the socket module's seam and reader reach the same cells.
///
/// `Vec<u8>` rather than a fixed slot because a slot is a length this kernel
/// would be inventing: the reader hands the caller what it pops, so a
/// 512-byte slot made a 300-byte packet read back as 512 and dropped QEMU's
/// 576-byte BOOTP reply whole. The bound is the *count* (`socket::RAW_ECHO_
/// FRAMES`), which is the one that says how much memory a stopped reader can
/// cost the kernel.
pub(crate) type EchoQueue =
    alloc::sync::Arc<crate::sync::spin::RefLock<alloc::collections::VecDeque<alloc::vec::Vec<u8>>>>;

/// Datagrams a datagram socket's ring can hold at once, and the shared byte
/// pool behind them.
///
/// The byte pool is what `SO_SNDBUF`/`SO_RCVBUF` are measured against, so it
/// has to be larger than the smallest buffer a caller can ask for (4608) or the
/// option could never bind - a four-kilobyte ring was that mistake, and it also
/// refused a datagram a caller had a right to send. Sixteen kilobytes holds
/// eleven MTU-sized datagrams, which puts the ring above every legal buffer and
/// leaves the buffer in charge of when a sender is refused
/// (`docs/uapi/` §5.1 item 58).
const UDP_PACKET_SLOTS: usize = 16;
#[allow(dead_code)]
const UDP_PAYLOAD_BYTES: usize = 16 * 1024;

/// The largest datagram an IPv4 socket can carry: the IP packet's 65 535 bytes
/// less its 20-byte header and UDP's 8. Linux's own line, measured: 65 507
/// leaves, 65 508 is `EMSGSIZE` (`docs/notes/` §4.6, the probe_dgram*.c probe).
pub(crate) const MAX_UDP_DGRAM: usize = 65535 - 20 - 8;

/// The send ring one datagram socket owns.
///
/// Linux's `SO_SNDBUF` bounds the *queue*, not one datagram - a socket that
/// asked for 4 608 bytes still sends 65 507 in one call (measured). The ring
/// behind the queue therefore has to hold a maximum datagram whole, or the
/// memory figure is answering a question one step too early. It is one ring for
/// every datagram socket because smoltcp sizes the buffer at construction and a
/// *bound* socket's ring cannot be swapped here ([`Stack::resize_udp`] is safe
/// only while unbound); the cost is one ring per open descriptor, bounded by the
/// descriptor table rather than by anything a caller can steer.
const UDP_TX_BYTES: usize = 64 * 1024;

/// What one socket's record costs the machine's budget besides its ring bytes:
/// the `SocketSet` slot, the registry's [`Channel`], and the descriptor's own
/// bookkeeping. The rings are charged by their capacities; this is the part a
/// count of sockets multiplies that no capacity names.
const SOCKET_RECORD_COST: usize = 256;

/// The machine-wide ceiling on every namespace's socket rings, in bytes.
///
/// **A named divergence, forced by §8.0's allocator rule.** This kernel builds
/// a socket's receive and send rings **when the socket is made** (`socket()` on
/// TCP: 64 KiB + 16 KiB; UDP: up to 64 KiB + 64 KiB), where Linux sets the
/// buffer *limits* and charges memory as data arrives - measured, `/proc/net/
/// sockstat`'s TCP `mem` does not move across 4 096 idle sockets
/// (`probe_tcp_sock_mem.c`). The machine's file ceiling (65 536 descriptions)
/// times those eager rings is ~5 GiB, so Linux's answer to the pressure - the
/// OOM killer - is not available to an allocator that panics. 256 MiB serves
/// ~3 300 default TCP sockets and every listener pool; a `socket()`/
/// `listen()`/`connect()` that would add rings past it answers `ENOBUFS`,
/// Linux's own answer from `sk_alloc` when the socket cannot be made.
pub const MACHINE_SOCKET_BYTES: usize = 256 << 20;

/// The budget's arithmetic, the value type the other machine ceilings use
/// (`sysv_msg`'s messages, `sysv_sem`'s undo records): the same
/// `reserve`/`release` pair drives the static and a host test's own instance.
struct Budget {
    ceiling: usize,
    used: AtomicUsize,
}

impl Budget {
    const fn new(ceiling: usize) -> Budget {
        Budget {
            ceiling,
            used: AtomicUsize::new(0),
        }
    }

    /// Take `cost` from the budget, or answer `false` when it does not fit.
    /// Compare-and-swap rather than `fetch_add` so a refusal never moves the
    /// counter, and two cores cannot both take the last room.
    fn reserve(&self, cost: usize) -> bool {
        let mut used = self.used.load(Ordering::Relaxed);
        loop {
            let Some(next) = used.checked_add(cost) else {
                return false;
            };
            if next > self.ceiling {
                return false;
            }
            match self
                .used
                .compare_exchange_weak(used, next, Ordering::AcqRel, Ordering::Acquire)
            {
                Ok(_) => return true,
                Err(seen) => used = seen,
            }
        }
    }

    /// Give `cost` back: a socket removed from its set, a listener's pool torn
    /// down, a socket whose teardown finished.
    fn release(&self, cost: usize) {
        let _ = self
            .used
            .try_update(Ordering::AcqRel, Ordering::Acquire, |used| {
                Some(used.saturating_sub(cost))
            });
    }
}

static SOCKET_RINGS: Budget = Budget::new(MACHINE_SOCKET_BYTES);

/// A TCP socket's charge: the two rings a fresh socket is built with.
fn tcp_ring_cost(rx_bytes: usize) -> usize {
    rx_bytes + TCP_TX_BYTES + SOCKET_RECORD_COST
}

/// The same socket's charge read back from the socket itself, which is what
/// the teardown releases: the two must agree, and a `debug_assert` in
/// [`Stack::add_tcp_sized`] is what keeps them from drifting.
fn tcp_socket_cost(sock: &tcp::Socket) -> usize {
    sock.recv_capacity() + sock.send_capacity() + SOCKET_RECORD_COST
}

/// A datagram socket's charge: both payload rings and the metadata slots
/// smoltcp allocates beside them.
fn udp_socket_cost(sock: &udp::Socket) -> usize {
    sock.payload_recv_capacity()
        + sock.payload_send_capacity()
        + (sock.packet_recv_capacity() + sock.packet_send_capacity())
            * core::mem::size_of::<udp::PacketMetadata>()
        + SOCKET_RECORD_COST
}

/// A raw socket's charge, on the same terms as [`udp_socket_cost`].
fn raw_socket_cost(sock: &raw_sock::Socket) -> usize {
    sock.payload_recv_capacity()
        + sock.payload_send_capacity()
        + (sock.packet_recv_capacity() + sock.packet_send_capacity())
            * core::mem::size_of::<raw_sock::PacketMetadata>()
        + SOCKET_RECORD_COST
}

/// How one open socket is wired into the stack: which smoltcp socket it owns,
/// and the endpoint state the syscalls layered on top of it maintain.
pub(crate) enum Channel {
    Tcp {
        /// Which interface's socket set the handle belongs to. A TCP socket is
        /// created on eth0 - the common case - and moved to the loopback when
        /// the first address it is given is one.
        home: Home,
        handle: SocketHandle,
        /// What `bind` recorded, if it ran. `connect` takes this as its
        /// source - a stream socket has nothing to bind before it connects,
        /// so the record is kept until then.
        local: Option<IpEndpoint>,
        /// Whether this socket ever carried a connection, set the moment one
        /// is established and never cleared.
        ///
        /// It exists for one question a read has to answer: a socket whose
        /// connection was **reset** must report `ECONNRESET`, while one that
        /// was never connected reports `ENOTCONN` (both measured on this
        /// host's kernel, `docs/notes/probes/probe-linger.c`). smoltcp cannot tell
        /// them apart at that point - an incoming `RST` moves the socket to
        /// `Closed` *and clears its tuple*, so `remote_endpoint()` is `None`
        /// exactly as it is on a socket that never connected, and
        /// `rx_fin_received` is false for both. The fact that the connection
        /// existed therefore has to be remembered here, on the syscall side,
        /// where it is set: a completed `connect`, an `accept`, and any
        /// operation that observes the socket open.
        connected: bool,
        /// What the socket last looked like, as **two** numbers - one per
        /// direction - plus how many times each has *changed* since the socket
        /// was made.
        ///
        /// The counts exist because an edge must be an **arrival**, not a
        /// difference between two scans. `epoll`'s `EPOLLET` used to be the
        /// latter: an entry reported its condition, recorded it, and reported
        /// again only when a later scan saw the condition *clear*. A caller
        /// that drains its socket between two scans - which is exactly what a
        /// reader written for `EPOLLET` must do - never shows a scan the clear,
        /// so the next arrival is invisible. Measured on the guest's own
        /// `rustup` download: `epoll_wait` was woken, the parked set was
        /// scanned, and `fd=4 ev=0x80002001 et=3 r=1 w=1 bits=0x0` was the
        /// whole answer for the rest of the transfer (`docs/notes/` §8.0.19,
        /// item 339).
        ///
        /// **Two** numbers, because Linux's edge is per direction and this used
        /// to be one (`docs/notes/` §3.44). Measured on Linux 7.3.6
        /// (the  probe): a peer draining its send window moves the
        /// *write* side only, and `EPOLLIN|EPOLLET` must not report for it
        /// (`l.c`: `n=0`), while data arriving moves the read side only and
        /// `EPOLLOUT|EPOLLET` must not report for that (`g.c`: `n=0`). The old
        /// single number folded `can_send` into the read count, which is
        /// exactly the false edge `l.c` refutes.
        ///
        /// Each is taken after each stack poll, so a **change** is what the
        /// network did in that direction - one more arrival, one more
        /// transition - and a caller that read part of a buffer still gets told
        /// about the rest arriving, which a level comparison cannot say.
        seen_read: core::cell::Cell<u64>,
        seen_write: core::cell::Cell<u64>,
        /// Bytes this kernel has handed to the application out of the receive
        /// ring, added back into the read number.
        ///
        /// The ring's **occupancy** is a level, and a level cannot count
        /// arrivals when the ring is saturated: a caller that drains a full
        /// ring between two polls and a peer that refills it before the next
        /// one leave the occupancy at the same number, so a sample comparison
        /// sees no change and counts no arrival. That is not a corner case, it
        /// is what a fast transfer *is* - measured on the guest, six loopback
        /// downloads read by three `epoll`+`EPOLLET` threads: `epoll_wait`
        /// woke on its own 500 ms timeout every time (`wakes` grew at exactly
        /// 2/s per thread) while `ioctl(FIONREAD)` answered a non-empty queue
        /// on 814 of those timeouts, and the same program on `poll(2)` or on
        /// level-triggered `epoll` moved 52-66 MB/s with no stall at all
        /// (`docs/notes/` §3.46). Dequeued bytes plus the current occupancy is
        /// a **cumulative** count: draining moves one term up and the other
        /// down, so the sum stands still, while an arrival moves only the
        /// occupancy, so the sum can only grow.
        read_bytes: core::cell::Cell<u64>,
        /// One more than the number of changes the matching `seen_*` has
        /// recorded.
        arrived_read: core::cell::Cell<u64>,
        arrived_write: core::cell::Cell<u64>,
    },
    Udp {
        home: Home,
        handle: SocketHandle,
        /// The endpoint `connect` pinned, if it did. `send` without a target
        /// uses it; `sendto` overrides per call.
        peer: Option<IpEndpoint>,
        /// Whether `bind` (or the automatic bind on first use) has run.
        bound: bool,
        /// What was actually bound - port and all - so `getsockname` answers
        /// from the record rather than from the socket.
        local: Option<IpEndpoint>,
        /// The receive ring the current smoltcp socket was built with, so a
        /// stored `SO_RCVBUF` that names a different ring can be recognised and
        /// applied while the socket has no queue to lose ([`Stack::resize_udp`]).
        rx_bytes: usize,
    },
    /// An `AF_INET6` socket with no machinery behind it. The stack speaks
    /// IPv4 only, but Linux always lets `socket(AF_INET6)` open - the failure
    /// shows up at `connect` as ENETUNREACH, which is what lets a caller
    /// walking a getaddrinfo list fall through to the IPv4 answer. Faking
    /// that shape keeps musl's dual-family resolve honest; refusing the
    /// socket outright turns the whole lookup into EAFNOSUPPORT.
    Inet6,
    /// A `listen`ing TCP socket: the passive-open side, which smoltcp has no
    /// socket of its own for.
    ///
    /// smoltcp's `tcp::Socket` is *one* connection - a listening socket that
    /// completes a handshake stops listening - so a listener here is a **pool**
    /// of sockets in `Listen` plus the queue of the ones that completed, kept
    /// in [`Stack::listeners`] under `id`. That is the shape smoltcp's own
    /// `listen` doc points at: re-listening an open socket needs an `abort`
    /// first, "but this means that incoming connections can actually get
    /// aborted between the abort() and the next listen()". The channel names
    /// the pool rather than a socket because there is no one socket to name.
    TcpListen {
        id: usize,
        /// The address the pool listens on, for `getsockname`: the caller's
        /// bound name, or the wildcard Linux's implicit bind gives an unbound
        /// `listen`.
        local: IpEndpoint,
    },
    /// A raw IP socket: sends and receives complete IP packets with a given
    /// protocol number. `ping` uses this with `IPPROTO_ICMP` (1) to send
    /// ICMP echo requests and receive replies.
    ///
    /// Always [`Home::Eth`], and it is the one channel whose home is not a
    /// decision: a raw socket's destination is a per-call argument (`sendto`),
    /// so a socket that could be aimed at the loopback *and* at the wire would
    /// have to be in both sets. Keeping it on the wire is what leaves
    /// `ping 127.0.0.1` behaving exactly as it did - it travels the virtual
    /// wire, and slirp answers it.
    Raw {
        home: Home,
        handle: SocketHandle,
        /// The IP protocol number this socket is bound to (e.g. 1 for ICMP).
        protocol: u8,
        /// The wildcard door (`IPPROTO_RAW`) keeps its own queue of complete
        /// IPv4 packets here, because it cannot keep them in smoltcp: a raw
        /// socket with *no* protocol filter matches every IPv4 packet, and the
        /// interface then reports each one *handled* (`iface/interface/ipv4.rs`:
        /// `process_udp`/`process_tcp` take the flag from `raw_socket_filter`),
        /// stealing the machine's UDP and TCP delivery. A bounded copy at the
        /// seam - Linux's `recvfrom` answer for this socket is "the packet you
        /// sent, if you are root on a box that echoes", which no client asks -
        /// is honest where an unbounded steal is not. Newest kept, oldest lost,
        /// the same shape as a packet socket's ring. An `Arc` so the seam can
        /// reach it by handle without nesting the stack lock inside itself.
        echoed: EchoQueue,
    },
}

/// Which of the stack's two interfaces a socket belongs to.
///
/// Two, not one, because routing here is by destination alone (see the module
/// header): a socket must be polled by the interface that can actually carry
/// its packets, and smoltcp has no way to move one between socket sets. The
/// value is a *fact about the socket* rather than a property of the address,
/// because it is decided once - by the first `bind`/`connect`/`sendto` - and
/// every later lookup resolves the handle through it.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(crate) enum Home {
    /// `eth0`: the virtio NIC and QEMU's user network.
    Eth,
    /// `lo`: the loopback device, carrying `127.0.0.0/8`.
    Lo,
}

/// The syscall-visible facts about one socket, indexed by handle - the number
/// a [`socket::SocketInode`] carries and every operation resolves through.
pub(crate) struct Entry {
    /// The address family the socket was created with. Recorded rather than
    /// consulted today - only `AF_INET` gets past `socket()` - but the
    /// registry's job is to keep the facts, not just the ones in use.
    #[allow(dead_code)]
    pub family: u16,
    pub typ: u16,
    /// The transport protocol the caller asked for - `SO_PROTOCOL`'s answer
    /// and the number a raw socket's frames are filtered by.
    ///
    /// A stream is TCP (6) and a datagram UDP (17) whatever word the caller
    /// passed, because the channel behind them is one of those; a raw socket
    /// keeps the caller's own number, which is what `SO_PROTOCOL` reports
    /// back (measured: a `SOCK_DGRAM` socket reads 17, a `SOCK_STREAM` one 6).
    pub protocol: u16,
    pub channel: Channel,
    /// The socket options `setsockopt` stored and `getsockopt` reads back. Kept
    /// per-socket so a set is not visible on its neighbours, and a query answers
    /// what the process asked for rather than a constant.
    pub opts: SockOpts,
    // A wildcard door's parked readers are *not* here. They live on the door
    // record the seam keeps (`socket::RawDoor`), because the seam runs inside
    // `poll_once` and cannot take this registry's lock to find them - a door
    // reached through the stack would re-enter `NET`'s borrow, which panics
    // (§4.5). The queue (`Channel::Raw`'s `echoed`) is the shared cell that
    // lets the two lists stay apart.
}

/// The `setsockopt`/`getsockopt` state a socket carries. The buffer sizes get
/// the stack's defaults so a query is a real number, not zero; the flags record
/// what was asked for.
#[derive(Clone, Copy, Debug)]
pub(crate) struct SockOpts {
    pub reuseaddr: bool,
    pub keepalive: bool,
    pub nodelay: bool,
    /// `IP_RECVTTL`: every received message also carries the hop count it
    /// arrived with, as a control message. `ping` reads its `ttl=` field
    /// from exactly that, and prints a stack word of garbage when the
    /// answer it asked for never comes.
    pub recv_ttl: bool,
    /// `struct linger`'s two fields, kept apart so `getsockopt` can rebuild it.
    pub linger_on: bool,
    pub linger_sec: i32,
    pub rcvbuf: u32,
    pub sndbuf: u32,
    /// `SO_RCVTIMEO`/`SO_SNDTIMEO`, as `struct timeval`'s two fields.
    ///
    /// Linux's contract, measured on 7.2.11 (`docs/notes/` §4.7): the value is
    /// per *socket*, not per call; `{0, 0}` is "no bound" and not a zero-second
    /// one; a field outside its unit is `EDOM` on `set`; a valid one is rounded
    /// **up** to the whole millisecond with a carry, so `{0, 1}` stores as
    /// `{0, 1000}` and `{0, 999999}` as `{1, 0}`; and the read-back is 16
    /// bytes, truncated to the caller's capacity with `optlen` reporting
    /// `min(cap, 16)`.
    ///
    /// Zero here means "no bound", which is why the fields start at zero: a
    /// caller that never asks for one gets the unbounded park it always had.
    pub rcvtimeo: (i32, i32),
    pub sndtimeo: (i32, i32),
}

/// The two sizes a fresh socket of each family reports before anyone asks.
///
/// These are Linux's own defaults rather than this kernel's taste, because the
/// number is the caller's *expectation*: `net.core.wmem_default` and
/// `rmem_default` (212992 on the host this was measured against,
/// `docs/notes/probes/probe_sockbuf.c`, Linux 7.2.11) for a datagram socket, and
/// `net.ipv4.tcp_wmem`/`tcp_rmem`'s first entries - 16384 and 131072 - for a
/// stream. A caller that reads one back and computes `buf / 2` for a datagram
/// size gets the number Linux gives it.
const SOCK_DGRAM_SNDBUF_DEFAULT: u32 = 212_992;
const SOCK_DGRAM_RCVBUF_DEFAULT: u32 = 212_992;
const SOCK_STREAM_SNDBUF_DEFAULT: u32 = 16 * 1024;
const SOCK_STREAM_RCVBUF_DEFAULT: u32 = 128 * 1024;

/// Linux's floors, and the ceiling both options share.
///
/// `sock_setsockopt` stores **twice** what the caller asked for (the number is
/// a *memory* figure and half of it is reserved for overhead) and clamps the
/// doubled figure from below at `SOCK_MIN_SNDBUF`/`SOCK_MIN_RCVBUF`, which are
/// 4608 and 2304 - measured: asking 100 for `SO_SNDBUF` reads back 4608, asking
/// 4608 reads back 9216, and asking 100 for `SO_RCVBUF` reads back 2304. The
/// ceiling is the sysctl maximum (`net.core.wmem_max`/`rmem_max`), applied to
/// the *asked* number before the doubling, so an ask of ten million reads back
/// twice four mebibytes. A negative ask is not an error: Linux reads it as an
/// unsigned number, which the ceiling then caps, so it means "the largest" -
/// measured, `setsockopt(SO_SNDBUF, -1)` answers `0` and reads back 8388608.
pub(crate) const SOCK_MIN_SNDBUF: u32 = 4608;
pub(crate) const SOCK_MIN_RCVBUF: u32 = 2304;
pub(crate) const SOCK_MEM_MAX: u32 = 4 * 1024 * 1024;

impl SockOpts {
    /// The state a fresh socket of `typ` starts with. Datagram and stream
    /// sockets report different defaults because Linux's two sysctl families do
    /// (`SOCK_DGRAM_SNDBUF_DEFAULT` above says which and why).
    pub(crate) fn new(typ: u16) -> SockOpts {
        let (sndbuf, rcvbuf) = if typ == crate::net::socket::SOCK_STREAM {
            (SOCK_STREAM_SNDBUF_DEFAULT, SOCK_STREAM_RCVBUF_DEFAULT)
        } else {
            (SOCK_DGRAM_SNDBUF_DEFAULT, SOCK_DGRAM_RCVBUF_DEFAULT)
        };
        SockOpts {
            reuseaddr: false,
            keepalive: false,
            nodelay: false,
            recv_ttl: false,
            linger_on: false,
            linger_sec: 0,
            rcvbuf,
            sndbuf,
            // `{0, 0}` is Linux's "no bound" - the unbounded park this kernel
            // had before the option existed, which is why a fresh socket costs
            // nothing for carrying it.
            rcvtimeo: (0, 0),
            sndtimeo: (0, 0),
        }
    }
}

/// The number `setsockopt` stores for a buffer-size option, in Linux's shape.
///
/// One rule for both options (the floors differ, the shape does not): the ask
/// is read as unsigned - so a negative amount means "as much as allowed" -
/// capped at `SOCK_MEM_MAX`, doubled, then clamped from below at `floor`. This
/// is the whole of what the two options *mean* to `getsockopt`; whether the
/// number also governs a buffer is the transport's question
/// (`src/net/socket.rs`'s `udp_room_for` asks it for a datagram socket).
pub(crate) fn sock_buffer_size(asked: i32, floor: u32) -> u32 {
    let capped = (asked as u32).min(SOCK_MEM_MAX);
    (capped.saturating_mul(2)).max(floor)
}

/// The loopback, with the one thing smoltcp's own cannot be told: its MTU.
///
/// smoltcp's `Loopback` is eleven lines that hand every transmitted frame back
/// to the next receive, and it reports a fixed 65 535 - which is right for
/// Linux's `lo` (65 536) until a caller sets another, and it exports none of its
/// tokens, so it cannot be wrapped. This is the same device with `mtu` a field.
///
/// It exists for a *measured* reason: `ip link set lo mtu 1500` is how Linux
/// makes loopback traffic fragment, and a 65 507-byte datagram still arrives
/// whole over that loopback because the stack puts it back together
/// (`unshare -rn`, `docs/notes/` §4.6). A reassembling stack whose loopback
/// can never be shown a fragment would have an untestable half, so `lo`'s MTU
/// is settable here the way the NIC's is.
struct LoDevice {
    queue: VecDeque<Vec<u8>>,
    /// The IP-layer frame size. Linux's own number for `lo` until a caller sets
    /// another through `SIOCSIFMTU`/`RTM_NEWLINK`.
    mtu: usize,
}

impl LoDevice {
    fn new(mtu: usize) -> LoDevice {
        LoDevice {
            queue: VecDeque::new(),
            mtu,
        }
    }
}

/// One frame the loopback handed back, copied out of the queue.
struct LoRx(Vec<u8>);

impl smoltcp::phy::RxToken for LoRx {
    fn consume<R, F>(self, f: F) -> R
    where
        F: FnOnce(&[u8]) -> R,
    {
        f(&self.0)
    }
}

/// The loopback's transmit side: a `len`-byte buffer that lands back in the same
/// queue. Length is whatever smoltcp asked for, so a fragmented datagram and a
/// maximum one both fit.
struct LoTx<'a>(&'a mut VecDeque<Vec<u8>>);

impl smoltcp::phy::TxToken for LoTx<'_> {
    fn consume<R, F>(self, len: usize, f: F) -> R
    where
        F: FnOnce(&mut [u8]) -> R,
    {
        let mut buffer = alloc::vec![0u8; len];
        let result = f(&mut buffer);
        self.0.push_back(buffer);
        result
    }
}

impl Device for LoDevice {
    type RxToken<'a>
        = LoRx
    where
        Self: 'a;
    type TxToken<'a>
        = LoTx<'a>
    where
        Self: 'a;

    fn receive(
        &mut self,
        _timestamp: SmolInstant,
    ) -> Option<(Self::RxToken<'_>, Self::TxToken<'_>)> {
        self.queue
            .pop_front()
            .map(move |buffer| (LoRx(buffer), LoTx(&mut self.queue)))
    }

    fn transmit(&mut self, _timestamp: SmolInstant) -> Option<Self::TxToken<'_>> {
        Some(LoTx(&mut self.queue))
    }

    fn capabilities(&self) -> DeviceCapabilities {
        let mut caps = DeviceCapabilities::default();
        caps.medium = Medium::Ethernet;
        caps.max_transmission_unit = self.mtu + ETHERNET_HEADER_BYTES;
        // A loopback frame is handed straight back, so its checksums are not a
        // question the wire can ask (smoltcp's own device ignores them too).
        caps.checksum = smoltcp::phy::ChecksumCapabilities::ignored();
        caps
    }
}

/// One interface, the device that carries it and the sockets that live on it.
///
/// The three always move together: an interface is polled *over* a device and
/// *with* a socket set, and smoltcp lets a socket move between sets by no
/// operation at all - so the grouping is not tidiness, it is the fact that
/// makes [`Home`] a decision rather than a lookup. The device is a type
/// parameter because the two fabrics have different ones ([`NicDevice`] and
/// [`LoDevice`]), and only [`Stack::poll_home`] needs them unified.
struct Fabric<D> {
    iface: Interface,
    device: D,
    sockets: SocketSet<'static>,
    /// The `ip link set <dev> up|down` bit. Down, this fabric stops being
    /// polled, which is what makes a downed link read as a downed link: frames
    /// are neither sent nor received - including on the loopback, which is why
    /// the flag is here rather than a courtesy in the link dump.
    up: bool,
}

/// Advance one fabric, if `ip link set` has left it up. A free function rather
/// than a method because the two fabrics are different types: the match that
/// picks one cannot bind them to a single name, but each arm can call this.
fn poll_fabric<D: Device>(fabric: &mut Fabric<D>, now: SmolInstant) {
    if fabric.up {
        fabric
            .iface
            .poll(now, &mut fabric.device, &mut fabric.sockets);
    }
}

/// Begin a TCP handshake on a socket of one fabric. `Interface::context` is a
/// mutable borrow of the interface that must stay live across the socket's own
/// `connect`, so the two field borrows belong in one place - here - rather than
/// at every call site.
fn connect_in<D: Device>(
    fabric: &mut Fabric<D>,
    h: SocketHandle,
    remote: IpEndpoint,
    local: IpListenEndpoint,
) -> Result<(), tcp::ConnectError> {
    let sock = fabric.sockets.get_mut::<tcp::Socket>(h);
    sock.connect(fabric.iface.context(), remote, local)
}

/// One `listen`ing socket's passive-open machinery: the pool of sockets
/// currently in `Listen`, and the queue of connections that completed a
/// handshake and are waiting for an `accept`.
///
/// The pool is the shape smoltcp forces (see [`Channel::TcpListen`]) and it is
/// also where the backlog is honoured. A socket that completes a handshake
/// *leaves* the pool - smoltcp's socket is the connection now - so the pool is
/// refilled after every poll from what the queue leaves room for, and when the
/// queue is full it is not refilled at all: the next `SYN` then finds no
/// listening socket and is dropped, which is what a full backlog does on Linux
/// too, and it costs no `abort` to arrange.
pub(crate) struct Listener {
    /// Which interface's set the pool lives in. A listener is bound to one
    /// address, so it is on one wire, and every connection it hands out
    /// inherits this.
    home: Home,
    /// The address the pool listens on, in the form smoltcp wants it: the
    /// wildcard is `addr: None` here, and `0.0.0.0` in the channel.
    local: IpListenEndpoint,
    /// What the caller asked `listen` for. Linux admits while `queue_len >
    /// backlog`, so this is "one deeper than it names" - the same rule the
    /// unix family was measured into (§4.1).
    backlog: usize,
    /// The receive ring every pool socket is built with, from the listener's
    /// `SO_RCVBUF` - which Linux copies onto an accepted socket
    /// (`inet_csk_clone_lock`), and which is therefore the connection's window
    /// before the connection exists. `docs/notes/` §4.3.3.
    rx_bytes: usize,
    /// Sockets in `Listen`. Between one and [`LISTEN_POOL_MAX`].
    listening: Vec<SocketHandle>,
    /// Completed connections, in arrival order. Bounded by `backlog + 1` plus
    /// whatever the pool had in flight when the queue filled.
    accepted: VecDeque<SocketHandle>,
}

/// How many sockets one listener may keep in `Listen` at once.
///
/// Each `tcp::Socket` is 80 KiB of buffers, so this is a memory decision rather
/// than a semantic one - and it is a small number because it bounds *simultaneous
/// handshakes*, not the backlog: a burst deeper than this relies on the peer's
/// own retransmission, exactly as a queue drop would. Four is enough to complete
/// several connections in one poll without leaving 640 KiB of buffers on a
/// socket that will never use them.
const LISTEN_POOL_MAX: usize = 4;

/// The pool depth a backlog justifies: at least one socket has to be listening
/// or nothing can ever connect.
fn pool_depth(backlog: usize) -> usize {
    backlog.clamp(1, LISTEN_POOL_MAX)
}

/// The wire: the NIC and the interface over it - or nothing at all.
///
/// A net namespace owns `lo` and, if it is the machine's own, the one NIC. A
/// namespace made by `clone(CLONE_NEWNET)` has **no wire**: that is Linux's shape
/// too (a fresh namespace holds `lo` alone until something moves a device in
/// with `ip link set eth0 netns N`, which this kernel has no place for), so the
/// device and the interface are optional and every door that needs one answers
/// the errno a machine with no link gives.
///
/// The **socket set is not optional**, and that is the point: a [`Home`] names
/// *which set* a socket lives in, so the set has to exist or the name stops
/// meaning anything. A wire-less namespace's eth set is simply always empty -
/// nothing can be addressed to a link that is not there.
pub(crate) struct Wire {
    device: Option<NicDevice>,
    iface: Option<Interface>,
    sockets: SocketSet<'static>,
    up: bool,
}

impl Wire {
    /// Advance the wire over its device, unless `ip link set eth0 down` has
    /// taken it down. Nothing to advance without a wire, and nothing to advance
    /// *for*: a downed link is not polled, which is what makes `down` read as
    /// down rather than as a link that quietly keeps talking.
    fn poll(&mut self, now: SmolInstant) {
        if !self.up {
            return;
        }
        if let (Some(device), Some(iface)) = (self.device.as_mut(), self.iface.as_mut()) {
            iface.poll(now, device, &mut self.sockets);
        }
    }

    /// Begin a handshake on a socket of this wire. With no wire there is nothing
    /// to address: `Unaddressable` is smoltcp's own word for "this destination
    /// is not reachable from here", which the caller turns into `ENETUNREACH`.
    fn connect(
        &mut self,
        h: SocketHandle,
        remote: IpEndpoint,
        local: IpListenEndpoint,
    ) -> Result<(), tcp::ConnectError> {
        let Some(iface) = self.iface.as_mut() else {
            return Err(tcp::ConnectError::Unaddressable);
        };
        let sock = self.sockets.get_mut::<tcp::Socket>(h);
        sock.connect(iface.context(), remote, local)
    }

    /// Hand the wire over to another namespace: the device and the interface,
    /// and nothing else.
    ///
    /// The **socket set stays behind**, and that is the whole difference between
    /// a device and a namespace: sockets belong to the namespace they were made
    /// in (`HOMES`) and stay in it when the wire leaves, which is what makes a
    /// socket aimed off-box in the namespace the wire left answer
    /// `ENETUNREACH` from here on rather than follow the device.
    fn hand_over(&mut self) -> Option<(NicDevice, Interface)> {
        match (self.device.take(), self.iface.take()) {
            (Some(device), Some(iface)) => {
                // What is left has no wire to poll.
                self.up = false;
                Some((device, iface))
            }
            // Never half a wire: a device with no interface, or the other way
            // round, is a stack this kernel did not build, so both go back
            // where they were and the caller hears "there is no wire here".
            (device, iface) => {
                self.device = device;
                self.iface = iface;
                None
            }
        }
    }

    /// Take a wire in, the way Linux hands one over: **down** and **with
    /// nothing configured on it**.
    ///
    /// Down because the device is closed on its way out and does not come back
    /// up by itself - measured on this developer's Linux (`ip link set X netns
    /// N` lands with `IFF_UP` clear). Unconfigured because an address belongs to
    /// the namespace holding it and not to the device: the same measurement
    /// shows the address and the route gone on *both* sides of a move, which is
    /// why an interface that arrives has to be configured again.
    fn take_in(&mut self, device: NicDevice, mut iface: Interface) {
        iface.update_ip_addrs(|addrs| addrs.clear());
        iface.routes_mut().update(|routes| routes.clear());
        self.device = Some(device);
        self.iface = Some(iface);
        self.up = false;
    }
}

/// Everything the network stack owns, in one place behind one lock.
pub(crate) struct Stack {
    /// eth0: the virtio NIC and QEMU's user network - absent in a namespace
    /// with no wire.
    eth: Wire,
    /// lo: `127.0.0.0/8`, carried by this module's own loopback device
    /// ([`LoDevice`]), whose MTU a caller can set the way Linux's can.
    lo: Fabric<LoDevice>,
    pub(crate) entries: Vec<Option<Entry>>,
    /// The passive-open state behind every `listen`ing socket, indexed by the
    /// id a [`Channel::TcpListen`] carries. Slots are reused, so a listener
    /// that goes away costs nothing but a `None`.
    listeners: Vec<Option<Listener>>,
    /// Sockets whose last descriptor is gone but whose teardown is still on the
    /// wire.
    ///
    /// `close(2)` has to unbind the fd immediately - the caller's whole point in
    /// closing is that the descriptor is free for reuse - but smoltcp only puts
    /// the `FIN` (or the `RST` an aborting `SO_LINGER` asks for) out from its
    /// poll loop. Removing the socket at that instant is how a close ends up
    /// saying nothing at all, and the peer finding out by writing into a void.
    ///
    /// They are listed here instead of discovered from the socket set because
    /// the registry slot that named them is already gone, and the list is
    /// bounded because a peer that stops answering may cost a slot, but not the
    /// set: past [`TEARDOWN_MAX`] the oldest is torn off without ceremony, which
    /// is exactly the abrupt close this is here to avoid - and the right price
    /// for one, rather than for thousands. The home rides with the handle
    /// because the socket to reap is in one of two sets.
    ///
    /// The third field is whether the socket had `SO_REUSEADDR` set when it was
    /// closed, and it is kept because a name outlives its descriptor: a
    /// `TIME-WAIT` 4-tuple still refuses `bind` for as long as it is here, and
    /// the option that lets a restart take that name back has to be read from
    /// the *holder* as well as from the caller (see
    /// [`Stack::tcp_name_taken`]).
    teardown: Vec<(Home, SocketHandle, bool)>,
    next_ephemeral: u16,
    /// eth0's name, settable by `ip link set eth0 name X` - what the link
    /// dump reports and what the address labels are derived from.
    eth_name: String,
}

impl Drop for Stack {
    fn drop(&mut self) {
        self.release_rings();
    }
}

/// The MTU `ip link set` writes, clamped to the floor the interface hardware
/// accepts. (IPv4's minimum, 68, is the floor; anything a setter says above
/// that the frame path will happily carry, since the driver allocates
/// per-frame.)
pub(crate) const MTU_FLOOR: usize = 68;
/// The MTU ceiling: an IPv4 datagram cannot name a length past 65535, and a
/// link that claims more only lies to whoever reads it back.
pub(crate) const MTU_CEIL: usize = 65536;

/// The interface indexes this kernel's loopback and its single NIC answer
/// under: `lo` is 1 and `eth0` is 2, the pair Linux's own enumeration of a
/// one-NIC machine would hand out. They are here rather than in the netlink
/// half because three doors index by them - `SIOCGIFMTU`/`SIOCSIFMTU`, the
/// link dump, and [`set_mtu`].
pub(crate) const LO_INDEX: u32 = 1;
pub(crate) const ETH_INDEX: u32 = 2;

/// Linux's `lo` MTU: 65 536, one past the largest IPv4 datagram, so every legal
/// datagram crosses the loopback as one frame until a caller sets `lo` smaller.
const LO_MTU: usize = 65536;

/// The Ethernet header's own 14 bytes: smoltcp's `DeviceCapabilities` reports a
/// *frame* budget and its `ip_mtu()` subtracts this header for the Ethernet
/// medium, while an `ifreq` MTU - Linux's, and what `SIOCGIFMTU` answers - is the
/// IP packet's. Both devices below therefore give the frame budget as the
/// reported MTU plus this header, so that a datagram which fits the reported MTU
/// also fits the frame. Without it a 65 507-byte datagram "fits" the 65 536-byte
/// loopback and is then dropped by smoltcp's no-fragmentation path, which
/// discards an over-`ip_mtu` datagram in silence (`docs/notes/` §4.6).
const ETHERNET_HEADER_BYTES: usize = 14;

/// How many closed-but-still-tearing-down sockets the stack carries at once.
const TEARDOWN_MAX: usize = 32;

impl Stack {
    /// Give every ring this stack still holds back to the machine's budget.
    ///
    /// A namespace's death drops the stack (and with it every socket set), and
    /// a socket's descriptors may outlive the namespace they were made in - so
    /// the refund cannot belong to `free_entry` alone. What is counted is what
    /// is *in the sets*: a socket already removed had its charge returned by
    /// the `drop_*` door that removed it.
    fn release_rings(&self) {
        let mut cost = 0usize;
        for set in [&self.eth.sockets, &self.lo.sockets] {
            for (_, socket) in set.iter() {
                if let Some(sock) = tcp::Socket::downcast(socket) {
                    cost += tcp_socket_cost(sock);
                } else if let Some(sock) = udp::Socket::downcast(socket) {
                    cost += udp_socket_cost(sock);
                } else if let Some(sock) = raw_sock::Socket::downcast(socket) {
                    cost += raw_socket_cost(sock);
                }
            }
        }
        SOCKET_RINGS.release(cost);
    }

    /// The socket set a socket with this home lives in.
    fn sockets_mut(&mut self, home: Home) -> &mut SocketSet<'static> {
        match home {
            Home::Eth => &mut self.eth.sockets,
            Home::Lo => &mut self.lo.sockets,
        }
    }

    /// The same set, read-only - what a question about a socket's *state*
    /// needs, and all `tcp_name_taken` is allowed, since it runs while the
    /// registry entry being bound is borrowed away from the stack.
    fn sockets(&self, home: Home) -> &SocketSet<'static> {
        match home {
            Home::Eth => &self.eth.sockets,
            Home::Lo => &self.lo.sockets,
        }
    }

    /// Poll one fabric: advance its interface over its device and its own set,
    /// unless `ip link set` has taken it down.
    fn poll_home(&mut self, home: Home, now: SmolInstant) {
        match home {
            Home::Eth => self.eth.poll(now),
            Home::Lo => poll_fabric(&mut self.lo, now),
        }
    }

    /// Advance every interface that is up once: drain received frames into
    /// smoltcp, hand it queued segments to transmit, let its timers retransmit
    /// and answer. A link administratively down does not advance - the whole
    /// point of `ip link set eth0 down` is that the machine stops talking.
    ///
    /// The loopback is polled second and unconditionally on its own flag: a
    /// socket it carries must progress even when the NIC is down, which is the
    /// one thing the single-interface version could not express.
    pub(crate) fn poll_once(&mut self) {
        let now = now();
        self.poll_home(Home::Eth, now);
        self.poll_home(Home::Lo, now);
        // After the poll, because a handshake completes *by* it: the socket
        // that moved from `Listen` to established is the one this has to move
        // from the pool to the queue, and the pool it refills is what lets the
        // next connection in.
        self.service_listeners();
        self.reap_teardown();
    }

    /// Move every completed handshake out of a listener's pool and into its
    /// accept queue, then refill the pool from what the queue leaves room for.
    ///
    /// This is what a listener *is* here, and it has to run inside the poll
    /// rather than at `accept`: the handshake is smoltcp's, it advances only
    /// when the interface is polled, and a socket that stopped listening is a
    /// socket no further connection can arrive on until this refills.
    fn service_listeners(&mut self) {
        for id in 0..self.listeners.len() {
            let Some((home, local, backlog, depth, rx_bytes)) =
                self.listeners[id].as_ref().map(|l| {
                    (
                        l.home,
                        l.local,
                        l.backlog,
                        pool_depth(l.backlog),
                        l.rx_bytes,
                    )
                })
            else {
                continue;
            };

            // 1. Sort the pool: a socket that left `Listen` is a connection.
            // Taken out whole so the borrow of `listeners` ends before the
            // socket set is touched at all.
            let pool = self.listeners[id]
                .as_mut()
                .map(|l| core::mem::take(&mut l.listening))
                .unwrap_or_default();
            let mut idle: Vec<SocketHandle> = Vec::with_capacity(pool.len());
            let mut done: Vec<SocketHandle> = Vec::new();
            let mut dead: Vec<SocketHandle> = Vec::new();
            for h in pool {
                match self.tcp_socket(home, h).state() {
                    // Waiting for the next connection: the socket *is* the
                    // listener it was listening as.
                    tcp::State::Listen => idle.push(h),
                    // A handshake under way. It stays in the pool (there is
                    // nothing to accept yet) and leaves it on the poll that
                    // completes it - which is why more than one is kept.
                    tcp::State::SynReceived => idle.push(h),
                    // Complete: this socket is a connection now, and the
                    // queue is where `accept` looks.
                    tcp::State::Established | tcp::State::CloseWait => done.push(h),
                    // A handshake that died - smoltcp aborts a SYN-RECEIVED
                    // socket to `Closed` once its retransmissions run out - or
                    // a connection that ended before anybody accepted it. It
                    // is not listening any more, so it goes and the refill
                    // below replaces it: keeping it would shrink the pool one
                    // dead handshake at a time until nothing could connect.
                    _ => dead.push(h),
                }
            }
            for h in dead {
                self.drop_tcp(home, h);
            }

            // 2. Refill, bounded by what the queue can still take. A full
            // queue leaves the pool empty on purpose: with nothing in
            // `Listen`, the next `SYN` is dropped by smoltcp rather than
            // answered and immediately refused, which is how a full backlog
            // behaves on Linux. An `abort` there would be the wrong answer -
            // it would reset a client Linux leaves waiting, not one it
            // refuses.
            let queued = self.listeners[id]
                .as_ref()
                .map(|l| l.accepted.len())
                .unwrap_or(0);
            let room = (backlog + 1).saturating_sub(queued + done.len());
            let want = room.min(depth);
            let mut listening = idle;
            while listening.len() < want {
                let Some(h) = self.add_tcp_sized(home, rx_bytes) else {
                    // The machine's ring budget is full: the pool stays short.
                    // A listener with fewer waiting sockets than its backlog
                    // still answers, and the next poll tries again.
                    break;
                };
                if self.tcp_socket(home, h).listen(local).is_err() {
                    // Only an open socket refuses, and a socket this fresh is
                    // not one; a refusal here would leave a stray, so drop it
                    // rather than grow the pool with something unlisted.
                    self.drop_tcp(home, h);
                    break;
                }
                listening.push(h);
            }

            if let Some(l) = self.listeners[id].as_mut() {
                l.listening = listening;
                l.accepted.extend(done);
            }
        }
    }

    /// One of this stack's TCP sockets, in whichever set its home names.
    fn tcp_socket(&mut self, home: Home, h: SocketHandle) -> &mut tcp::Socket<'static> {
        self.sockets_mut(home).get_mut::<tcp::Socket>(h)
    }

    /// Turn a bound, still-pristine TCP socket into a listener: build the
    /// pool, register it, and hand back the id the channel carries.
    ///
    /// `first` is the socket the caller already owns - reusing it saves an
    /// 80 KiB allocation and is safe because the caller has established it is
    /// pristine (see [`Stack::settle_tcp`]).
    pub(crate) fn open_listener(
        &mut self,
        home: Home,
        local: IpListenEndpoint,
        backlog: usize,
        first: SocketHandle,
        rx_bytes: usize,
    ) -> Option<usize> {
        let depth = pool_depth(backlog);
        let mut listening: Vec<SocketHandle> = Vec::with_capacity(depth);
        while listening.len() + 1 < depth {
            let Some(h) = self.add_tcp_sized(home, rx_bytes) else {
                // The machine's ring budget cannot build the pool. The caller's
                // socket stays its own (it is `first`, not pushed yet) and the
                // `listen` syscall answers `ENOBUFS`.
                for built in listening {
                    self.drop_tcp(home, built);
                }
                return None;
            };
            listening.push(h);
        }
        listening.push(first);
        // A socket that refuses to listen is dropped rather than carried: the
        // only refusal this can meet is an open socket, which the caller has
        // already excluded, so this is the belt to that braces.
        listening.retain(|h| self.tcp_socket(home, *h).listen(local).is_ok());
        let listener = Listener {
            home,
            local,
            backlog,
            rx_bytes,
            listening,
            accepted: VecDeque::new(),
        };
        match self.listeners.iter().position(|slot| slot.is_none()) {
            Some(i) => {
                self.listeners[i] = Some(listener);
                Some(i)
            }
            None => {
                self.listeners.push(Some(listener));
                Some(self.listeners.len() - 1)
            }
        }
    }

    /// Tear a listener down: every socket it holds goes, and the slot is
    /// freed.
    ///
    /// The connections still in the queue are **reset**, which is Linux's
    /// answer to closing a listening socket with an unaccepted connection
    /// sitting on it: the client's next read is `ECONNRESET` and its next
    /// write `EPIPE` (measured, `docs/notes/probes/probe-linger.c`). smoltcp's
    /// `abort()` is what sends that `RST` - it leaves the socket `Closed`
    /// with its endpoint named, and the poll turns that into the reset (see
    /// `free_entry`, which makes the same call for `SO_LINGER{on, 0}`). The
    /// old `close()` here left a `FIN`, which a client reads as a clean
    /// end-of-stream: a divergence this stack does not have to keep.
    fn close_listener(&mut self, id: usize, reuse: bool) {
        let Some(listener) = self.listeners.get_mut(id).and_then(|slot| slot.take()) else {
            return;
        };
        let home = listener.home;
        // A socket still in `Listen` has nothing outstanding and no state
        // anybody is waiting on: it is removed, not closed.
        for h in listener.listening {
            self.drop_tcp(home, h);
        }
        // `reuse` is the listener's own `SO_REUSEADDR`, which is also what an
        // accepted connection carries (Linux copies it across at accept, and
        // `install_accepted` does the same) - so it is the flag each of these
        // still-undelivered connections holds its name with.
        for h in listener.accepted {
            self.tcp_socket(home, h).abort();
            if self.teardown.len() >= TEARDOWN_MAX
                && let Some((old_home, oldest, _)) = self.teardown.first().copied()
            {
                self.teardown.remove(0);
                self.drop_tcp(old_home, oldest);
            }
            self.teardown.push((home, h, reuse));
        }
    }

    /// Hand one completed connection to `accept`: the id and the socket, or
    /// `None` when the queue is empty.
    pub(crate) fn listener_take(&mut self, id: usize) -> Option<(Home, SocketHandle)> {
        let listener = self.listeners.get_mut(id)?.as_mut()?;
        let h = listener.accepted.pop_front()?;
        Some((listener.home, h))
    }

    /// Whether this listener has a connection waiting - the question `accept`
    /// parks on, and the same one `poll(2)` reports it readable for.
    pub(crate) fn listener_has_pending(&self, id: usize) -> bool {
        self.listeners
            .get(id)
            .and_then(|slot| slot.as_ref())
            .is_some_and(|l| !l.accepted.is_empty())
    }

    /// Re-set a listener's backlog. Linux accepts a second `listen` and lets it
    /// change the queue length, rather than refusing the call, so this is what
    /// the second one does; the pool follows on the next poll.
    fn set_backlog(&mut self, id: usize, backlog: usize) {
        if let Some(l) = self.listeners.get_mut(id).and_then(|slot| slot.as_mut()) {
            l.backlog = backlog;
        }
    }

    /// Re-size a listener's receive ring from `SO_RCVBUF`.
    ///
    /// The pool sockets still waiting for a `SYN` are **rebuilt now**: a
    /// caller that sets the option after `listen` and connects at once must
    /// not meet the old ring, and a listening socket is the one state smoltcp
    /// lets be replaced without losing anything. A socket in `SynReceived` is
    /// left alone - its handshake is under way, and dropping its `SYN` over an
    /// option change would be a worse answer than the old window. That
    /// connection therefore keeps the ring it was built with; Linux, which
    /// sizes the child at accept, would use the new one. The race is named in
    /// `docs/notes/` §4.3.3.
    pub(crate) fn set_listener_rx(&mut self, id: usize, rx_bytes: usize) {
        let Some(mut listener) = self.listeners.get_mut(id).and_then(|slot| slot.take()) else {
            return;
        };
        listener.rx_bytes = rx_bytes;
        let home = listener.home;
        let local = listener.local;
        let mut keep = Vec::with_capacity(listener.listening.len());
        for h in core::mem::take(&mut listener.listening) {
            if self.tcp_socket(home, h).state() == tcp::State::SynReceived {
                keep.push(h);
                continue;
            }
            self.drop_tcp(home, h);
        }
        // Refill at once, and no deeper than a free backlog has room for:
        // `service_listeners` owns that rule, and a full queue must keep its
        // empty pool or the next SYN is answered beyond the backlog.
        let depth = pool_depth(listener.backlog);
        let room = (listener.backlog + 1).saturating_sub(listener.accepted.len());
        let want = room.min(depth);
        while keep.len() < want {
            let Some(h) = self.add_tcp_sized(home, rx_bytes) else {
                break;
            };
            if self.tcp_socket(home, h).listen(local).is_err() {
                self.drop_tcp(home, h);
                break;
            }
            keep.push(h);
        }
        listener.listening = keep;
        self.listeners[id] = Some(listener);
    }

    /// Whether a TCP socket is still in `Closed` - the precondition for every
    /// act that needs the socket to carry no state, which is `listen` and the
    /// move between fabrics. A socket that is open has started something.
    fn tcp_is_closed(&mut self, home: Home, h: SocketHandle) -> bool {
        matches!(self.tcp_socket(home, h).state(), tcp::State::Closed)
    }

    /// Start a TCP handshake on `h`, which lives in `home`'s set: the socket's
    /// own `connect` needs the interface's routing context *beside* the socket,
    /// and those are two fields of one `Fabric`.
    pub(crate) fn tcp_connect(
        &mut self,
        home: Home,
        h: SocketHandle,
        remote: IpEndpoint,
        local: IpListenEndpoint,
    ) -> Result<(), tcp::ConnectError> {
        match home {
            Home::Eth => self.eth.connect(h, remote, local),
            Home::Lo => connect_in(&mut self.lo, h, remote, local),
        }
    }

    /// Free the sockets whose teardown finished after their last descriptor
    /// went - see [`Stack::teardown`]. Checked after the poll rather than
    /// inside it, because a socket reaches `Closed` by the very processing this
    /// poll performs.
    fn reap_teardown(&mut self) {
        if self.teardown.is_empty() {
            return;
        }
        let mut finished: Vec<usize> = Vec::new();
        for i in 0..self.teardown.len() {
            let (home, h, _) = self.teardown[i];
            // `Closed` is the end of the graceful machine *and* the state an
            // aborted socket is dropped into - and smoltcp emits the reset from
            // there, during the poll this runs after. So one condition covers
            // both teardowns, and reaping after the poll is what lets the reset
            // actually leave before the socket disappears.
            if matches!(
                self.sockets_mut(home).get_mut::<tcp::Socket>(h).state(),
                tcp::State::Closed
            ) {
                finished.push(i);
            }
        }
        // Backwards, so each index still names the entry it was recorded for.
        for i in finished.into_iter().rev() {
            let (home, h, _) = self.teardown.remove(i);
            self.drop_tcp(home, h);
        }
    }

    /// Draw the next anonymous local port.
    fn alloc_ephemeral(&mut self) -> u16 {
        let port = self.next_ephemeral;
        self.next_ephemeral += 1;
        if self.next_ephemeral > EPHEMERAL_MAX {
            self.next_ephemeral = EPHEMERAL_MIN;
        }
        port
    }

    /// Draw an ephemeral port that is *free* for `addr`, which is what a bind
    /// that named port 0 gets on Linux: the kernel chooses, and it never
    /// chooses a name it would then refuse.
    ///
    /// The draw has to check at all only because of `TIME-WAIT`: an implicit
    /// bind that landed on a closed connection's port would be `EADDRINUSE`
    /// for a port the caller never named, while Linux would simply have picked
    /// the next one. `None` is the whole range spoken for - `EADDRINUSE`, and
    /// it takes a machine with 28 000 sockets on one address to reach.
    pub(crate) fn bind_ephemeral(&mut self, addr: IpAddress, reuse: bool) -> Option<u16> {
        // One turn of the range and no more: the counter returns to where it
        // started, and past that there is nothing left that has not been tried.
        let span = EPHEMERAL_MAX - EPHEMERAL_MIN + 1;
        for _ in 0..span {
            let port = self.alloc_ephemeral();
            if !self.tcp_name_taken(IpEndpoint { addr, port }, reuse) {
                return Some(port);
            }
        }
        None
    }

    /// Whether `local` is a name this stack has already given to somebody else,
    /// for a `bind` (or the implicit bind behind `listen`) that asked for
    /// `SO_REUSEADDR` or did not.
    ///
    /// Linux's rule, measured on this host's kernel before it was written
    /// (`NOTES.md` §4.3.3 carries the table). One clause decides every row:
    ///
    /// > a holder that is **listening** always keeps its name; any other
    /// > holder gives it up to a caller that set `SO_REUSEADDR` *and* whose
    /// > holder had set it too.
    ///
    /// The measurements that produced it, all on `127.0.0.1` with the
    /// holder's own `SO_REUSEADDR` and the new socket's varied independently:
    ///
    /// | the name is held by | holder's | new socket's | bind |
    /// |---|---|---|---|
    /// | a listening socket | either | either | `EADDRINUSE` |
    /// | a `TIME-WAIT` 4-tuple | no | yes | `EADDRINUSE` |
    /// | a `TIME-WAIT` 4-tuple | yes | no | `EADDRINUSE` |
    /// | a `TIME-WAIT` 4-tuple | yes | yes | **succeeds** |
    /// | an established connection | either | not both | `EADDRINUSE` |
    /// | a bound, never-connected socket | yes | yes | **succeeds** |
    ///
    /// So "the new socket asked for it" is *not* enough, which is the shape one
    /// writes from the man page and the reason this was measured: a restart
    /// comes back onto its own port because the listener set the option and the
    /// connections it accepted *inherited* it (also measured, and why
    /// `install_accepted` hands it on), not because the new socket asked
    /// loudly. And the exemption is not about `TIME-WAIT` at all - a bound or
    /// established socket grants it too, which is what lets a port be rebound
    /// while a connection is still open on it.
    ///
    /// Two names on one port collide when either is the wildcard or when they
    /// are the same address (see [`names_overlap`]).
    ///
    /// The scan is over the *registry* - plus the teardown list, which is where
    /// a closed connection lives until it is reaped - rather than over one
    /// socket set, and that is not tidiness: the two fabrics are one address
    /// space to the caller, and which set this stack happens to keep a socket
    /// in is not a fact a bind may depend on.
    pub(crate) fn tcp_name_taken(&self, local: IpEndpoint, reuse: bool) -> bool {
        let held = |names: IpEndpoint, listening: bool, holder_reuse: bool| {
            names_overlap(names, local) && (listening || !(reuse && holder_reuse))
        };
        self.entries.iter().flatten().any(|e| match &e.channel {
            // A connection, or a bound socket that has not connected: its name
            // is the one `bind` recorded, and failing that the one the socket
            // itself carries - an accepted connection records nothing (`local`
            // is `None`) and answers `getsockname` from its own endpoint, so
            // that is the name to hold it to here as well.
            Channel::Tcp {
                home,
                handle,
                local,
                ..
            } => {
                let Some(names) = (*local).or_else(|| self.tcp_name_at(*home, *handle)) else {
                    return false;
                };
                held(names, false, e.opts.reuseaddr)
            }
            Channel::TcpListen { local: names, .. } => held(*names, true, e.opts.reuseaddr),
            _ => false,
        }) || self.teardown.iter().any(|(home, h, holder_reuse)| {
            self.tcp_name_at(*home, *h)
                .is_some_and(|names| held(names, false, *holder_reuse))
        })
    }

    /// The name the TCP socket at `home`/`h` still holds, if it holds one.
    ///
    /// A socket that is listening answers from its listen endpoint rather than
    /// from a 4-tuple; those reach here through the registry (`TcpListen`), so
    /// this is the connected and closing half. The 4-tuple survives every state
    /// down to `Closed`, which is the state `reap_teardown` removes - and a
    /// socket past its last packet holds nothing, which is why `Closed` is not
    /// a name.
    ///
    /// One divergence rides here with the rule: smoltcp's wait is ten seconds
    /// where Linux's is sixty (`TCP_TIMEWAIT_LEN`), so a name comes back
    /// sooner on this machine. The rule about *who* may take it is the same.
    fn tcp_name_at(&self, home: Home, h: SocketHandle) -> Option<IpEndpoint> {
        let sock = self.sockets(home).get::<tcp::Socket>(h);
        if matches!(sock.state(), tcp::State::Closed) {
            return None;
        }
        sock.local_endpoint()
    }

    /// Add a freshly built TCP socket to `home`'s set and hand back its handle.
    pub(crate) fn add_tcp(&mut self, home: Home) -> Option<SocketHandle> {
        self.add_tcp_sized(home, TCP_RX_BYTES)
    }

    /// The same, with a receive ring of `rx_bytes` - what `SO_RCVBUF` buys a
    /// socket at birth (see [`tcp_rx_bytes`]) and what a listener's pool
    /// sockets are built with.
    ///
    /// Answers `None` when the machine's [`MACHINE_SOCKET_BYTES`] budget cannot
    /// serve the rings: the syscall doors map that to `ENOBUFS`, which is
    /// Linux's own answer from `sk_alloc` when a socket cannot be made. The
    /// charge is reserved **before** a byte is allocated, so a refusal leaves
    /// nothing behind.
    pub(crate) fn add_tcp_sized(&mut self, home: Home, rx_bytes: usize) -> Option<SocketHandle> {
        let cost = tcp_ring_cost(rx_bytes);
        if !SOCKET_RINGS.reserve(cost) {
            return None;
        }
        let rx = tcp::SocketBuffer::new(alloc::vec![0u8; rx_bytes]);
        let tx = tcp::SocketBuffer::new(alloc::vec![0u8; TCP_TX_BYTES]);
        let h = self.sockets_mut(home).add(tcp::Socket::new(rx, tx));
        // The charge read back from the socket has to be the one taken: a
        // resize or a teardown releases exactly this number
        // ([`Stack::drop_tcp`]).
        debug_assert_eq!(
            tcp_socket_cost(self.sockets(home).get::<tcp::Socket>(h)),
            cost,
            "the TCP charge and the socket's own capacities disagree"
        );
        Some(h)
    }

    /// A datagram socket with the default-sized ring.
    #[allow(dead_code)]
    pub(crate) fn add_udp(&mut self, home: Home) -> Option<SocketHandle> {
        self.add_udp_sized(home, UDP_PAYLOAD_BYTES)
    }

    /// The same, with a receive ring of `rx_bytes` — what the socket's stored
    /// `SO_RCVBUF` buys (see [`udp_rx_bytes`]). The send ring is
    /// [`UDP_TX_BYTES`] for every socket: `SO_SNDBUF` gates the *queue*
    /// (`socket::udp_room_for`), while one datagram of Linux's maximum size has
    /// to fit the ring at all.
    ///
    /// `None` is the machine's budget refusing the rings, as in
    /// [`Self::add_tcp_sized`].
    pub(crate) fn add_udp_sized(&mut self, home: Home, rx_bytes: usize) -> Option<SocketHandle> {
        let rx_meta = alloc::vec![udp::PacketMetadata::EMPTY; udp_rx_slots(rx_bytes)];
        let tx_meta = alloc::vec![udp::PacketMetadata::EMPTY; UDP_PACKET_SLOTS];
        let rx = udp::PacketBuffer::new(rx_meta, alloc::vec![0u8; rx_bytes]);
        let tx = udp::PacketBuffer::new(tx_meta, alloc::vec![0u8; UDP_TX_BYTES]);
        let sock = udp::Socket::new(rx, tx);
        let cost = udp_socket_cost(&sock);
        if !SOCKET_RINGS.reserve(cost) {
            return None;
        }
        Some(self.sockets_mut(home).add(sock))
    }

    /// Re-make a datagram socket with a new receive ring.
    ///
    /// Only safe while the socket cannot be holding a datagram: unbound and
    /// unconnected (an unbound datagram socket has received nothing). A bound
    /// socket's queue is where a datagram would be and smoltcp sizes the buffer
    /// at construction, so a resize past that point is recorded as the number
    /// (as Linux's `sk_rcvbuf` would be) and named in `docs/notes/` §4.3.3
    /// rather than answered by dropping what the socket already holds.
    ///
    /// The old ring is refunded before the new one is reserved, so a resize at
    /// the ceiling is served; a refusal leaves the old socket in place.
    pub(crate) fn resize_udp(
        &mut self,
        home: Home,
        h: &mut SocketHandle,
        rx_bytes: usize,
    ) -> Option<()> {
        self.drop_udp(home, *h);
        match self.add_udp_sized(home, rx_bytes) {
            Some(new) => {
                *h = new;
                Some(())
            }
            None => None,
        }
    }

    /// A raw IP socket bound to the given protocol number. The buffers are
    /// generous enough for ICMP echo requests/replies (which are well under
    /// 1 KiB).
    const RAW_RX_BYTES: usize = 4 * 1024;
    const RAW_TX_BYTES: usize = 4 * 1024;

    pub(crate) fn add_raw(&mut self, home: Home, protocol: u8) -> Option<SocketHandle> {
        let rx = raw_sock::PacketBuffer::new(
            alloc::vec![raw_sock::PacketMetadata::EMPTY; 4],
            alloc::vec![0u8; Self::RAW_RX_BYTES],
        );
        let tx = raw_sock::PacketBuffer::new(
            alloc::vec![raw_sock::PacketMetadata::EMPTY; 4],
            alloc::vec![0u8; Self::RAW_TX_BYTES],
        );
        let sock = raw_sock::Socket::new(None, Some(ip_to_smoltcp_protocol(protocol)), rx, tx);
        let cost = raw_socket_cost(&sock);
        if !SOCKET_RINGS.reserve(cost) {
            return None;
        }
        Some(self.sockets_mut(home).add(sock))
    }

    /// Remove a TCP socket from its set and give its rings back.
    ///
    /// Every removal goes through one of these doors rather than
    /// `sockets_mut(..).remove`: the refund is the socket's own capacities
    /// read back, which is what makes a resize, a listener's teardown and a
    /// finished `FIN` release exactly what construction reserved.
    pub(crate) fn drop_tcp(&mut self, home: Home, h: SocketHandle) {
        let cost = tcp_socket_cost(self.sockets(home).get::<tcp::Socket>(h));
        self.sockets_mut(home).remove(h);
        SOCKET_RINGS.release(cost);
    }

    /// Remove a datagram socket and give its rings back.
    pub(crate) fn drop_udp(&mut self, home: Home, h: SocketHandle) {
        let cost = udp_socket_cost(self.sockets(home).get::<udp::Socket>(h));
        self.sockets_mut(home).remove(h);
        SOCKET_RINGS.release(cost);
    }

    /// Remove a raw socket and give its rings back.
    pub(crate) fn drop_raw(&mut self, home: Home, h: SocketHandle) {
        let cost = raw_socket_cost(self.sockets(home).get::<raw_sock::Socket>(h));
        self.sockets_mut(home).remove(h);
        SOCKET_RINGS.release(cost);
    }

    /// The next anonymous local port for `stack` callers inside a `with`.
    pub(crate) fn ephemeral(&mut self) -> u16 {
        self.alloc_ephemeral()
    }

    /// Move a TCP socket to `want`'s set, if it is not already there and has
    /// not been used yet, and report the home it lives in from now on.
    ///
    /// The move has to happen *before* the call that names the address - a
    /// `bind` that only records the endpoint, a `connect` about to start - and
    /// it is only safe then: a socket that has begun a handshake carries state
    /// smoltcp has no way to hand to another set, so this removes and adds a
    /// *fresh* socket and every byte the old one held is deliberately nothing.
    /// `Closed` is exactly "nothing has happened yet" for a TCP socket: our own
    /// `bind` does not touch it (it records the endpoint in the registry and
    /// defers to `connect`), and the states past it are the handshake's.
    ///
    /// The fresh socket is built with `rx_bytes` - the ring the caller's
    /// `SO_RCVBUF` already bought ([`tcp_rx_bytes`]) - because a rebuild that
    /// forgot it would silently undo the option at the first `connect` to an
    /// address on the other interface.
    pub(crate) fn settle_tcp(
        &mut self,
        home: &mut Home,
        h: &mut SocketHandle,
        want: Home,
        rx_bytes: usize,
    ) -> Option<()> {
        if *home == want {
            return Some(());
        }
        let sock = self.sockets(*home).get::<tcp::Socket>(*h);
        let old_rx = sock.recv_capacity();
        debug_assert!(
            matches!(sock.state(), tcp::State::Closed),
            "a TCP socket that has left Closed cannot change interface"
        );
        self.drop_tcp(*home, *h);
        match self.add_tcp_sized(want, rx_bytes) {
            Some(new) => {
                *h = new;
                *home = want;
                Some(())
            }
            // The old ring went back before this ask, so rebuilding it in the
            // socket's own home always fits: the caller keeps a valid handle
            // and its syscall answers `ENOBUFS`.
            None => {
                *h = self
                    .add_tcp_sized(*home, old_rx)
                    .expect("the ring just refunded fits again");
                None
            }
        }
    }

    /// The same for a datagram socket. The caller's precondition is the same
    /// one, spelled in the registry rather than the socket: `!bound &&
    /// peer.is_none()`, checked *before* `sock.bind` runs - smoltcp keeps a
    /// bound UDP socket's name, and a new socket would lose it silently.
    pub(crate) fn settle_udp(
        &mut self,
        home: &mut Home,
        h: &mut SocketHandle,
        want: Home,
        rx_bytes: usize,
    ) -> Option<()> {
        if *home == want {
            return Some(());
        }
        let old_rx = self
            .sockets(*home)
            .get::<udp::Socket>(*h)
            .payload_recv_capacity();
        self.drop_udp(*home, *h);
        match self.add_udp_sized(want, rx_bytes) {
            Some(new) => {
                *h = new;
                *home = want;
                Some(())
            }
            None => {
                *h = self
                    .add_udp_sized(*home, old_rx)
                    .expect("the ring just refunded fits again");
                None
            }
        }
    }
}

/// Whether two bound names are the same name, in the sense a second `bind`
/// cares about: the same port, and either the same address or the wildcard on
/// one side.
///
/// The wildcard is the half that is easy to leave out and wrong to: `0.0.0.0`
/// promises every address this machine has, so it overlaps `127.0.0.1:80` as
/// much as it overlaps itself (measured - the specific bind beside a wildcard
/// one is `EADDRINUSE`), while `127.0.0.1:80` and `127.0.0.2:80` are two names
/// and both stand.
fn names_overlap(a: IpEndpoint, b: IpEndpoint) -> bool {
    let wild = |addr: IpAddress| matches!(addr, IpAddress::Ipv4(v4) if v4.is_unspecified());
    a.port == b.port && (a.addr == b.addr || wild(a.addr) || wild(b.addr))
}

/// Which interface a destination address belongs to.
///
/// The whole of the routing decision, and deliberately the only rule: smoltcp
/// routes by destination alone, so a socket aimed at `127.0.0.0/8` must be in
/// the loopback's set and everything else in eth0's. The wildcard address
/// (`0.0.0.0`), a port-0 bind and an unbound socket all land on eth0 - which is
/// where Linux's wildcard listener lives too, and the one place this diverges
/// is that a wildcard listener here does not also answer a loopback client
/// (there is no second socket to answer it with; see `NOTES.md` §4.3).
pub(crate) fn home_of(addr: IpAddress) -> Home {
    match addr {
        IpAddress::Ipv4(v4) => match v4.octets() {
            [127, ..] => Home::Lo,
            _ => Home::Eth,
        },
    }
}

/// Run `f` with the stack and the entry `handle` names. `None` means the
/// stack is down or the handle is stale - the caller maps that to `EBADF` or
/// `ENETDOWN` as it prefers. `f` runs with interrupts off: it must not sleep.
///
/// The entry is lifted out of its slot for the duration. Handing `f` both
/// the stack and a reference borrowed *from* the stack would be two mutable
/// borrows of one value; taking the entry out and putting it back gives `f`
/// genuinely disjoint access to both. A panicking `f` loses the entry - and
/// a panic ends the machine, so there is nothing left to lose it from.
pub(crate) fn with<R>(handle: usize, f: impl FnOnce(&mut Stack, &mut Entry) -> R) -> Option<R> {
    // The stack the **socket** was made in, not the caller's: a descriptor can
    // outlive the namespace it was made in (a task that `unshare`s keeps its
    // sockets, and a descriptor can be handed to a task that never was in that
    // namespace), and Linux resolves it against the socket's own `sk_net`. That
    // is what `HOMES` records, and it is the difference between a socket that
    // works across a namespace change and one that resolves in the wrong stack.
    let (ns, idx) = home_of_handle(handle)?;
    with_namespace(ns, |stack| {
        // The entry is lifted out of its slot for the duration: handing `f` a
        // reference borrowed *from* the stack would be two mutable borrows of one
        // value. A panicking `f` loses the entry - and a panic ends the machine,
        // so there is nothing left to lose it from.
        let mut entry = stack.entries.get_mut(idx)?.take()?;
        let result = f(stack, &mut entry);
        stack.entries[idx] = Some(entry);
        Some(result)
    })
    .flatten()
}

/// Run `f` with the stack alone - for operations that do not have a socket
/// open yet (`socket()` itself) or span several (`close_sockets_at_exit`).
/// eth0's hardware address - the one number a packet socket's frames must
/// carry as their source, read from the live device rather than restated.
pub(crate) fn packet_mac() -> Option<[u8; 6]> {
    with_stack(|st| st.eth.device.as_ref().map(|d| d.net.mac())).flatten()
}

/// Hand one complete Ethernet frame to the device, outside the stack lock
/// (the Arc outlives the borrow, and the transmit is the driver's own).
/// `ENETDOWN` with no card; a refused queue is `EIO`, not a lost silence.
pub(crate) fn packet_transmit(frame: &[u8]) -> Result<usize, isize> {
    let device: Option<Arc<dyn NetDevice>> =
        with_stack(|st| st.eth.device.as_ref().map(|d| d.net.clone())).flatten();
    match device {
        Some(device) => {
            if device.transmit(frame) {
                Ok(frame.len())
            } else {
                Err(crate::err::EIO)
            }
        }
        None => Err(crate::err::ENETDOWN),
    }
}

/// Run `f` with the stack of the namespace **the caller is in**.
///
/// This is the whole of what a network namespace changes: the address and route
/// tables, the port space, the listeners and the socket sets a task reaches are
/// its own namespace's. A task that never asked for one holds no namespace
/// number ([`crate::sched::current_net_ns`] answers `None`) and resolves to the
/// machine's stack - so for every path that existed before namespaces this is
/// still that one stack, unchanged.
pub(crate) fn with_stack<R>(f: impl FnOnce(&mut Stack) -> R) -> Option<R> {
    with_namespace(crate::sched::current_net_ns(), f)
}

/// Run `f` with the stack of a **named** namespace - `None` for the machine's
/// own. The one resolver every other door ends at: a socket's operations go
/// through it with the namespace the *socket* was made in (`HOMES`), and the
/// creation paths with the namespace the *caller* is in
/// ([`crate::sched::current_net_ns`]).
pub(crate) fn with_namespace<R>(ns: Option<u64>, f: impl FnOnce(&mut Stack) -> R) -> Option<R> {
    match ns {
        None => with_machine_stack(f),
        // The machine's own number names the machine's own stack: a `setns` back
        // to it is a way *back*, not a lookup that cannot succeed.
        Some(id) if id == crate::vfs::ns::machine_net_id() => with_machine_stack(f),
        Some(id) => NAMESPACES.with_mut(|stacks| {
            stacks
                .iter_mut()
                .find(|(number, _)| *number == id)
                .map(|(_, stack)| f(stack))
        }),
    }
}

/// The live socket table for `/proc/net/tcp` (`tcp` set) or `/proc/net/udp`.
/// Walks every registry entry, reads the smoltcp socket behind the ones of the
/// requested kind, and reduces each to a `NetRow` the procfs formatter prints.
/// A stack that never came up yields nothing.
///
/// Gated with `procfs`'s own condition rather than a new `mpos_*` capability:
/// the only caller is `/proc/net`, so this collector and the `NetRow` type it
/// builds exist exactly where procfs does. That condition used to be "x86_64",
/// because procfs was the first machine's alone; procfs is built on both
/// machines now (`/proc` is what a real init - Alpine's openrc - reads, and the
/// socket table it carries is the same stack on both), so the condition is
/// "bare metal" and the collector comes with it instead of inventing a
/// capability no other caller would declare.
#[cfg(target_os = "none")]
// A row of a live socket read from the home table: a local port, an optional
// remote one, which table it came from, the socket's handle and the peer.
// A `type` alias would name the tuple and hide which field is which at the
// one place it is built and the one place it is consumed.
#[allow(clippy::type_complexity)]
pub(crate) fn collect_net_sockets(tcp: bool) -> Vec<crate::vfs::procfs::NetRow> {
    use smoltcp::wire::{IpAddress, IpEndpoint, Ipv4Address};
    let zero = || IpEndpoint {
        addr: IpAddress::Ipv4(Ipv4Address::new(0, 0, 0, 0)),
        port: 0,
    };
    /// What one registry entry contributes to a row.
    ///
    /// The entry itself cannot be carried out of the stack it lives in - reading
    /// the socket behind it borrows that same stack - so the connection facts
    /// are reduced to this while the lock is held.
    enum Shape {
        Tcp(Home, SocketHandle, Option<IpEndpoint>),
        Listen(IpEndpoint),
        Udp(Option<IpEndpoint>, Option<IpEndpoint>),
        Other,
    }
    let row_of = |ep: IpEndpoint| -> ([u8; 4], u16) {
        match ep.addr {
            IpAddress::Ipv4(v4) => (v4.octets(), ep.port),
        }
    };
    // The reader's namespace's sockets, each under the handle its descriptor
    // carries - which is the number `readlink /proc/<pid>/fd/N` prints, so the
    // table and the descriptor agree. A socket made in *another* namespace is
    // not this reader's to see, and one whose entry is gone by the time the row
    // is built is simply skipped: the table is a snapshot of live state.
    let mine = normalize(crate::sched::current_net_ns());
    let mut rows = Vec::new();
    let mut connected: Vec<(u64, Option<u64>, Home, SocketHandle, Option<IpEndpoint>)> = Vec::new();
    let mine = normalize(mine);
    for (handle, ns, idx) in all_homes() {
        if ns != mine {
            continue;
        }
        let inode = handle;
        // What a row needs from the entry, lifted out while its namespace's
        // stack is locked: the entry itself cannot be held across the socket
        // read below, because the socket lives in that same stack.
        let shape = with_namespace(ns, |st| {
            st.entries
                .get(idx)
                .and_then(|slot| slot.as_ref())
                .map(|entry| match &entry.channel {
                    Channel::Tcp {
                        home,
                        handle,
                        local,
                        ..
                    } => Shape::Tcp(*home, *handle, *local),
                    Channel::TcpListen { local, .. } => Shape::Listen(*local),
                    Channel::Udp { local, peer, .. } => Shape::Udp(*local, *peer),
                    _ => Shape::Other,
                })
        })
        .flatten();
        match shape {
            Some(Shape::Tcp(home, sock, local)) if tcp => {
                connected.push((inode, ns, home, sock, local));
            }
            // A listener is one row, in `LISTEN`, on the address it listens
            // on - which is where `ss`/`netstat` find a server. The pool
            // behind it is not a connection and has no row.
            Some(Shape::Listen(local)) if tcp => {
                rows.push(crate::vfs::procfs::NetRow {
                    local: row_of(local),
                    remote: row_of(zero()),
                    state: 10,
                    uid: 0,
                    inode,
                });
            }
            // UDP reports the bound/connected endpoints the entry records;
            // its datagram "state" is 0, as Linux shows.
            Some(Shape::Udp(local, peer)) if !tcp => {
                rows.push(crate::vfs::procfs::NetRow {
                    local: row_of(local.unwrap_or_else(zero)),
                    remote: row_of(peer.unwrap_or_else(zero)),
                    state: 0,
                    uid: 0,
                    inode,
                });
            }
            _ => {}
        }
    }
    for (inode, ns, home, handle, local) in connected {
        let info = with_namespace(ns, |st| {
            let sock = st.sockets_mut(home).get::<tcp::Socket>(handle);
            let local_ep = sock.local_endpoint().or(local).unwrap_or_else(zero);
            let remote_ep = sock.remote_endpoint().unwrap_or_else(zero);
            (local_ep, remote_ep, tcp_proc_state(sock))
        });
        let (local_ep, remote_ep, state) = match info {
            Some(three) => three,
            None => continue,
        };
        rows.push(crate::vfs::procfs::NetRow {
            local: row_of(local_ep),
            remote: row_of(remote_ep),
            state,
            uid: 0,
            inode,
        });
    }
    rows
}

/// The per-interface counters for `/proc/net/dev`: the seam's totals beside the
/// link's live MTU, in `pool::NetDevStats` rows.
///
/// Same gating and same shape as [`collect_net_sockets`] - the only caller is
/// `/proc/net`, so it exists exactly where procfs does - with one addition the
/// socket table never needed: the numbers *must* answer even when the stack
/// never came up. A machine with no adapter has a stack that was never built
/// (`init` is not called) but still has an eth0 to name in the file, whose
/// counters are the zeros the statics hold; reading the MTU through the stack
/// therefore defaults to the boot value rather than dropping the row. The
/// counters themselves live in `pool`'s statics precisely so this door never
/// depends on the stack existing.
#[cfg(target_os = "none")]
pub(crate) fn net_dev_rows() -> Vec<pool::NetDevStats> {
    let mtu = with_stack(|st| st.eth.device.as_ref().map(|d| d.mtu))
        .flatten()
        .unwrap_or(MTU);
    pool::net_dev_stats(mtu)
}

/// A smoltcp TCP socket's state as the numeric `/proc/net/tcp` `st` byte
/// (LISTEN=10, ESTABLISHED=1, TIME_WAIT=6, ...).
fn tcp_proc_state(sock: &tcp::Socket) -> u8 {
    if sock.is_listening() {
        return 10;
    }
    match sock.state() {
        tcp::State::Established => 1,
        tcp::State::SynSent => 2,
        tcp::State::SynReceived => 3,
        tcp::State::FinWait1 => 4,
        tcp::State::FinWait2 => 5,
        tcp::State::TimeWait => 6,
        tcp::State::CloseWait => 8,
        tcp::State::LastAck => 9,
        tcp::State::Closing => 11,
        _ => 7, // Closed and any unrecognised state read as CLOSE.
    }
}

/// Register a new socket of the given family and type, and hand back its
/// handle. The smoltcp socket - with its buffers - is built inside the lock,
/// since the socket set is part of the stack. `ENETDOWN` when the stack never
/// came up: a kernel without a network card has no sockets to give.
///
/// `protocol` is the IP protocol number for raw sockets (e.g. 1 for ICMP);
/// ignored for TCP and UDP.
pub(crate) fn alloc_socket(family: u16, typ: u16, protocol: u32) -> Result<usize, isize> {
    // The **caller's** namespace's stack: a socket is made in the stack the
    // caller resolves through, and the handle it is given records that fact
    // (`attach`), so every later operation finds it wherever it lives - even
    // after the caller (or a task it handed the descriptor to) changes
    // namespace.
    let ns = crate::sched::current_net_ns();
    with_namespace(ns, |stack| {
        let owned = match (family, typ) {
            (socket::AF_INET, socket::SOCK_STREAM) => {
                let Some(handle) = stack.add_tcp(Home::Eth) else {
                    return Err(crate::err::ENOBUFS);
                };
                Channel::Tcp {
                    // Created on eth0 because that is what most sockets are for;
                    // the first address the socket is given moves it to the
                    // loopback if that is where it belongs. See `Home`.
                    home: Home::Eth,
                    handle,
                    local: None,
                    connected: false,
                    seen_read: core::cell::Cell::new(u64::MAX),
                    seen_write: core::cell::Cell::new(u64::MAX),
                    arrived_read: core::cell::Cell::new(0),
                    arrived_write: core::cell::Cell::new(0),
                    read_bytes: core::cell::Cell::new(0),
                }
            }
            (socket::AF_INET, socket::SOCK_DGRAM) => {
                let rx_bytes = udp_rx_bytes(SockOpts::new(typ).rcvbuf);
                let Some(handle) = stack.add_udp_sized(Home::Eth, rx_bytes) else {
                    return Err(crate::err::ENOBUFS);
                };
                Channel::Udp {
                    home: Home::Eth,
                    handle,
                    peer: None,
                    bound: false,
                    local: None,
                    rx_bytes,
                }
            }
            (socket::AF_INET, socket::SOCK_RAW) => {
                let Some(handle) = stack.add_raw(Home::Eth, protocol as u8) else {
                    return Err(crate::err::ENOBUFS);
                };
                Channel::Raw {
                    // The one channel that never moves: a raw socket's destination
                    // is per call, so it cannot be tied to one interface's set.
                    home: Home::Eth,
                    handle,
                    protocol: protocol as u8,
                    echoed: alloc::sync::Arc::new(crate::sync::spin::RefLock::new(
                        alloc::collections::VecDeque::new(),
                    )),
                }
            }
            // The IPv6 stub: an entry with no smoltcp socket behind it.
            (socket::AF_INET6, _) => Channel::Inet6,
            // Two ways to ask for something that is not here, and Linux
            // names them apart: a family this kernel does not speak at all
            // is EAFNOSUPPORT, while a family it speaks but a type that
            // family does not carry - SOCK_SEQPACKET over IPv4 - is
            // EPROTONOSUPPORT. A caller walking a getaddrinfo list uses
            // the first to skip to the next answer.
            (socket::AF_INET, _) => return Err(crate::err::EPROTONOSUPPORT),
            _ => return Err(crate::err::EAFNOSUPPORT),
        };
        // The protocol the channel actually is, not the word the caller may
        // have repeated back: a stream is TCP and a datagram UDP (a caller
        // passing 0 asks for "the default one", and Linux answers the same
        // number either way).
        let spoken = match typ {
            socket::SOCK_STREAM => 6,
            socket::SOCK_DGRAM => 17,
            _ => protocol as u16,
        };
        let entry = Entry {
            family,
            typ,
            protocol: spoken,
            channel: owned,
            opts: SockOpts::new(typ),
        };
        // The slot, then the handle that names it: the handle is global (see
        // `attach`) so a descriptor's number means one socket on the whole
        // machine, and the mapping is what says which stack that socket is in.
        let local = match stack.entries.iter().position(|slot| slot.is_none()) {
            Some(pos) => {
                stack.entries[pos] = Some(entry);
                pos
            }
            None => {
                stack.entries.push(Some(entry));
                stack.entries.len() - 1
            }
        };
        Ok(attach(ns, local))
    })
    .unwrap_or(Err(crate::err::ENETDOWN))
}

/// Register an `Entry` for a socket that already exists and hand back its
/// handle - what `accept` needs, where the smoltcp socket is one the listener's
/// pool completed rather than one this call builds.
///
/// `EBADF` with no stack behind it, matching the register path's `ENETDOWN`
/// being reserved for "there is no network card": a descriptor cannot be
/// waiting to be accepted on a stack that was never up.
///
/// `opts` is the option set the new socket starts with rather than
/// [`SockOpts::default`] for one caller: an accepted connection inherits the
/// listener's `SO_REUSEADDR`, which is Linux's behaviour (`inet_csk_clone_lock`
/// copies it) and the fact that makes a restart work at all - the connections
/// the listener accepted are what sits in `TIME-WAIT` holding its port, and the
/// option that lets the next bind take that port back has to be read from
/// *them* as well as from the caller (`Stack::tcp_name_taken`).
pub(crate) fn adopt_socket(channel: Channel, typ: u16, opts: SockOpts) -> Result<usize, isize> {
    // The caller's namespace's stack, for `alloc_socket`'s reason.
    let ns = crate::sched::current_net_ns();
    with_namespace(ns, |stack| {
        let entry = Entry {
            family: socket::AF_INET,
            typ,
            // An accepted connection is TCP: it came off a listener.
            protocol: 6,
            channel,
            opts,
        };
        // The slot, then the handle that names it: the handle is global (see
        // `attach`) so a descriptor's number means one socket on the whole
        // machine, and the mapping is what says which stack that socket is in.
        let local = match stack.entries.iter().position(|slot| slot.is_none()) {
            Some(pos) => {
                stack.entries[pos] = Some(entry);
                pos
            }
            None => {
                stack.entries.push(Some(entry));
                stack.entries.len() - 1
            }
        };
        Ok(attach(ns, local))
    })
    .unwrap_or(Err(crate::err::ENETDOWN))
}

/// `listen(2)` on an IPv4 socket: open the passive-open side, or re-set the
/// backlog of one already open.
///
/// `None` when the handle is not this registry's - a netlink or rtnetlink
/// socket, which the caller answers `EOPNOTSUPP` for as it always did.
///
/// The rules are Linux's, each measured on this host's kernel before being
/// written:
///
///   * `listen` on an **unbound** socket succeeds: it implicitly binds the
///     wildcard address and an ephemeral port, and `getsockname` then reports
///     `0.0.0.0:port`.
///   * `listen` on an **already listening** socket succeeds and re-sets the
///     backlog.
///   * `listen` on a **connected** socket is `EINVAL`.
///   * `listen` on a **datagram or raw** socket is `EOPNOTSUPP` - which is
///     what `t-udp` already pins.
pub(crate) fn tcp_listen(handle: usize, backlog: i32) -> Option<isize> {
    with(handle, |stack, entry| {
        // The backlog is clamped before either family sees the call, and a
        // negative one is `SOMAXCONN` rather than zero - the rule, and the
        // `-1` Rust's std sends, belong to `net::unix::clamp_backlog`. The
        // ceiling above that is `LISTEN_POOL_MAX` in practice because that is
        // all the pool grows to, not because the queue is short: `accepted`
        // holds `backlog + 1` completed connections.
        let backlog = crate::net::unix::clamp_backlog(backlog);
        let (mut home, mut sock_handle, local) = match &entry.channel {
            Channel::TcpListen { id, .. } => {
                stack.set_backlog(*id, backlog);
                return 0;
            }
            Channel::Tcp {
                home,
                handle,
                local,
                ..
            } => (*home, *handle, *local),
            _ => return crate::err::EOPNOTSUPP,
        };
        // A socket that has already connected - or been shut down - is not
        // something `listen` can turn around; Linux answers `EINVAL`, and the
        // pool would have to be built on a socket carrying another
        // connection's state, which smoltcp cannot hand on.
        if !stack.tcp_is_closed(home, sock_handle) {
            return crate::err::EINVAL;
        }
        let endpoint = match local {
            Some(l) => l,
            None => {
                // The implicit bind: the socket is named before it can listen,
                // because a listener with no port is not a listener. The
                // wildcard is the address Linux gives it, and the port is one
                // nothing else holds - the same rule `bind` applies, because it
                // is the same act (see [`Stack::tcp_name_taken`]). A listener
                // that had to be refused here would be one this stack cannot
                // name at all, which is `EADDRINUSE` and not a silent overlap.
                let addr = IpAddress::v4(0, 0, 0, 0);
                let Some(port) = stack.bind_ephemeral(addr, entry.opts.reuseaddr) else {
                    return crate::err::EADDRINUSE;
                };
                IpEndpoint { addr, port }
            }
        };
        // Which wire: the bound address decides, exactly as it does for
        // `bind` and `connect`, and this is the last moment the socket can
        // move - `listen` is what gives it state.
        let want = home_of(endpoint.addr);
        if stack
            .settle_tcp(
                &mut home,
                &mut sock_handle,
                want,
                tcp_rx_bytes(entry.opts.rcvbuf),
            )
            .is_none()
        {
            return crate::err::ENOBUFS;
        }
        // smoltcp wants the wildcard as an absent address rather than as
        // `0.0.0.0`, and the two spellings have to agree with what
        // `getsockname` will report.
        let listen_at = match endpoint.addr {
            IpAddress::Ipv4(v4) if v4.is_unspecified() => IpListenEndpoint {
                addr: None,
                port: endpoint.port,
            },
            other => IpListenEndpoint {
                addr: Some(other),
                port: endpoint.port,
            },
        };
        let Some(id) = stack.open_listener(
            home,
            listen_at,
            backlog,
            sock_handle,
            tcp_rx_bytes(entry.opts.rcvbuf),
        ) else {
            return crate::err::ENOBUFS;
        };
        entry.channel = Channel::TcpListen {
            id,
            local: endpoint,
        };
        0
    })
}

/// The peer a completed connection was accepted from, for the address `accept`
/// writes back.
pub(crate) fn tcp_peer(home: Home, h: SocketHandle) -> Option<IpEndpoint> {
    with_stack(|st| st.tcp_socket(home, h).remote_endpoint()).flatten()
}

/// Tear down socket `handle`: its registry slot goes empty and its smoltcp
/// socket is removed from the set, which frees its buffers.
pub(crate) fn free_entry(handle: usize) {
    // A netlink socket is not in this registry - it has its own table - so
    // its teardown happens here, where every socket's last close arrives.
    if crate::uevent::exists(handle) {
        crate::uevent::close(handle);
        return;
    }
    // The route family is the other netlink table, with the same rule: its
    // session (and the port id it holds) goes with the last descriptor. A
    // session left behind made a later `bind` of the same port id answer
    // `EADDRINUSE` for a socket that no longer existed.
    if crate::net::rtnl::exists(handle) {
        crate::net::rtnl::close(handle);
        return;
    }

    // The *socket's* namespace, not the caller's: the last `close` of a
    // descriptor may arrive from a task that changed namespace since, or never
    // was in it, and the entry to free is the one this handle was minted for.
    let Some((ns, idx)) = home_of_handle(handle) else {
        return;
    };
    with_namespace(ns, |stack| {
        let Some(entry) = stack.entries.get_mut(idx).and_then(|slot| slot.take()) else {
            return;
        };
        // A listener owns a *pool* of sockets and a queue of connections, not
        // one socket, so its teardown is its own act: the queued connections
        // are closed (see `Stack::close_listener`), the ordinary teardown path
        // is for one socket, and neither the pool nor the channel has one.
        if let Channel::TcpListen { id, .. } = &entry.channel {
            stack.close_listener(*id, entry.opts.reuseaddr);
            return;
        }
        let owned = match &entry.channel {
            Channel::Tcp { home, handle, .. } => Some((*home, *handle)),
            Channel::Udp { home, handle, .. } => Some((*home, *handle)),
            Channel::Raw { home, handle, .. } => Some((*home, *handle)),
            // The IPv6 stub owns no smoltcp socket; the registry slot is all
            // there is to free. The listener returned above.
            Channel::Inet6 | Channel::TcpListen { .. } => None,
        };
        if let Some((home, h)) = owned {
            // A TCP socket's last close is the one that has something left to
            // say. `close()` on smoltcp does not transmit - it marks the socket
            // closing and waits for the poll loop to put the `FIN` out - so
            // removing it here would delete the packet that has not been sent
            // yet, and the peer would learn about the close by writing into a
            // closed port. The other kinds are connectionless: nothing is
            // outstanding, and their buffers come back now.
            if matches!(&entry.channel, Channel::Tcp { .. }) {
                // `SO_LINGER{on, 0}` is the one close that is *not* orderly:
                // Linux answers it with a **reset** - the peer's next read is
                // `ECONNRESET` and its next write `EPIPE` - and this stack can
                // send one after all. `abort()` moves the socket to `Closed`
                // while its endpoint is still named, which is exactly the
                // state smoltcp's poll turns into an `RST` (its own
                // `test_established_abort` asserts that, and `reap_teardown`
                // below is written for it). The note that once stood here -
                // that `abort()` "transmits nothing" - was wrong, and the
                // `FIN` it kept sending is the one shape this option exists to
                // ask against.
                let sock = stack.sockets_mut(home).get_mut::<tcp::Socket>(h);
                if entry.opts.linger_on && entry.opts.linger_sec == 0 {
                    sock.abort();
                } else {
                    sock.close();
                }
                // Bounded, and the oldest goes first: 32 unanswered teardowns is
                // already more than any real peer owes a machine that closed on
                // it, and the alternative is a set that fills up and refuses new
                // sockets forever.
                if stack.teardown.len() >= TEARDOWN_MAX
                    && let Some((old_home, oldest, _)) = stack.teardown.first().copied()
                {
                    stack.teardown.remove(0);
                    stack.drop_tcp(old_home, oldest);
                }
                stack.teardown.push((home, h, entry.opts.reuseaddr));
            } else {
                match &entry.channel {
                    Channel::Udp { .. } => stack.drop_udp(home, h),
                    Channel::Raw { .. } => stack.drop_raw(home, h),
                    _ => {}
                }
            }
        }
        // The wildcard door's queue is the one piece of a raw channel that is
        // not smoltcp's, so its retirement is this table's act: drop the Arc,
        // and the seam stops copying frames into it from here on. A stillborn
        // entry (a socket whose last close lands while another task sits in
        // `recvfrom`) wakes nothing - that reader's own next step reads the
        // slot gone and answers `EBADF`, which is every other teardown's race
        // answer here too. `entry` is dropped with the closure, and the queue
        // goes with it - the seam holds no reference of its own.
    });
    // The handle is spent whatever the closure did with the entry: a number
    // that outlived its socket would name a slot the next `socket()` may take,
    // which is the aliasing this whole mapping exists to prevent.
    detach(handle);
}

/// Poll every stack once, unconditionally, then wake every task registered as
/// waiting on socket readiness. The background task calls this every tick;
/// socket operations poll inline before they try, so a response that arrived
/// in the last tick is seen without waiting for the task.
///
/// **Every** stack, not just the caller's. This task lives in the machine's
/// network namespace, and [`with_stack`] resolves to the *caller's* namespace,
/// so polling through it reached the machine's stack alone. A task inside a
/// fresh namespace registers itself as a waiter of *that* stack
/// ([`subscribe`] goes through `with_stack` too), and nothing else ever polled
/// it: the namespace's own task is parked in the call it is waiting on, which
/// is the definition of the wait. The handshake it waited for therefore only
/// moved when its deadline expired and the scheduler re-evaluated the
/// condition, which polls once more. `t-ns-net` measured exactly that - a
/// loopback `connect` in a fresh namespace took 29.997s and then *succeeded*,
/// the 30-second connect deadline being the only thing that had advanced it
/// (`docs/notes/` §15.92).
///
/// The rule this restores is the one every parked wait here already states:
/// a stack that can have a parked task must be advanced by a task that is not
/// the parked one.
///
/// The wake is deliberately unselective - every waiter, every poll. The
/// alternative, tracking which socket changed and waking only its waiters,
/// is state the stack would have to keep true through smoltcp's dispatch,
/// while a spurious wake costs one re-check of a condition that is already
/// in memory. The waiters are woken *after* the poll, outside the stacks'
/// locks, so a woken task never runs under one.
pub fn service() {
    // The machine's stack first: it is the one with the wire, and the one
    // whose poll a device interrupt would have driven anyway.
    with_machine_stack(|stack| {
        stack.poll_once();
        record_arrivals(stack);
    });
    // Then each namespace's, under the one lock that names them. A namespace
    // with no wire has no interrupt to acknowledge and no frame to receive;
    // its loopback still has to progress, which is the whole point.
    NAMESPACES.with_mut(|stacks| {
        for (_, stack) in stacks.iter_mut() {
            stack.poll_once();
            record_arrivals(stack);
        }
    });
    // One machine-wide waiter list, woken after the polls and outside every
    // stack's lock (`WAITERS`). It outlives the stacks on purpose: a machine
    // with no NIC still has device-event sockets whose listeners must wake.
    wake_waiters();
}

/// The tasks parked on socket readiness, woken by [`wake_waiters`].
///
/// One list for the whole machine, and deliberately **not** a field of a
/// stack: a device-event socket is servable whether or not this machine has a
/// network device, and a list that only exists inside a stack made a parked
/// listener unwakeable on a machine with no NIC. Measured on a NIC-less boot
/// (`docs/notes/` §7.9u): `udevd` parked in `epoll_wait(-1)` never woke, its
/// database stayed empty across a full `udevadm trigger`, and the boot's
/// `udevadm settle` burnt its whole timeout - the events were queued and the
/// daemon was asleep. A wake is allowed to be spurious (the woken task
/// re-checks its own condition), so one flat list is enough and is less state
/// to keep true than a waiter set per stack.
static WAITERS: crate::sync::spin::Locked<Vec<crate::sched::policy::TaskId>> =
    crate::sync::spin::Locked::new(Vec::new());

/// Register `id` to be woken after every stack poll and after every
/// announcement, until the matching [`unsubscribe`]. The `poll_subscribe` on
/// [`socket::SocketInode`] is what routes a `poll(2)`/`epoll` wait through
/// here; the blocked socket calls in `socket.rs` use it directly. A task
/// already registered is not added twice.
pub(crate) fn subscribe(id: crate::sched::policy::TaskId) {
    WAITERS.with_mut(|waiters| {
        if !waiters.contains(&id) {
            waiters.push(id);
        }
    });
}

/// Take `id` back out of the wake list - the wait it was registered for has
/// ended, however it ended. A task that is not registered is a no-op, which
/// is what makes an interrupted wait's cleanup unconditional.
pub(crate) fn unsubscribe(id: crate::sched::policy::TaskId) {
    WAITERS.with_mut(|w| w.retain(|x| *x != id));
}

/// Wake everything parked on a socket, without touching the network.
///
/// A wake only means "look again": each waiter re-reads its own condition and
/// sleeps on if nothing has changed, so waking the whole list is cheap and
/// never wrong. This is the entry a *device* event needs. A uevent becomes
/// ready on a netlink socket long before the next frame arrives, and on a
/// machine with nothing to receive - which a cold-plug is exactly - a listener
/// that is only ever woken by network traffic never wakes at all. That is how
/// `udevd` ended up with an empty database here: the events were queued, the
/// daemon was asleep, and `udevadm trigger` returned having changed nothing.
pub(crate) fn wake_waiters() {
    let waiters = WAITERS.with(|w| w.clone());
    for id in waiters {
        crate::sched::wake(id);
    }
}

/// The interrupt-shaped entry into the stack: poll, wake the registered
/// waiters, then acknowledge the device.
///
/// The acknowledgement is the one step [`service`] cannot take - a poll from
/// a syscall or the background task has no interrupt to acknowledge - and it
/// is what lets the next arrival raise the vector again. The local APIC's
/// EOI, which ends the delivery itself, belongs to the caller's handler, not
/// to the stack: it is machine bookkeeping, not network state.
pub fn irq_service() {
    with_stack(|stack| {
        stack.poll_once();
        // A namespace with no wire has no interrupt to acknowledge; the
        // service task still walks its other interfaces.
        if let Some(device) = stack.eth.device.as_ref() {
            device.net.ack_interrupt();
        }
    });
    wake_waiters();
}

// ---------------------------------------------------------------------------
// The rtnetlink write side: what `ip addr add` and friends actually change
// ---------------------------------------------------------------------------

/// One IPv4 address the address dump reports: the address and its prefix
/// length.
pub(crate) struct AddrFacts {
    pub ip: [u8; 4],
    pub prefix: u8,
}

/// One route the route dump reports: the destination network, its prefix
/// length, and the router the prefix leaves by.
pub(crate) struct RouteFacts {
    pub dst: [u8; 4],
    pub dst_len: u8,
    pub gateway: [u8; 4],
}

/// Everything a link dump reports about the two interfaces: the loopback's
/// and eth0's administrative flags, eth0's name, MTU and MAC. `None` means
/// the stack never came up - no NIC, no links worth the name.
pub(crate) struct LinkFacts {
    pub lo_up: bool,
    /// Whether there is a wire at all - the difference between `eth0 down` and
    /// no `eth0`, which the link dump has to keep.
    pub eth_present: bool,
    pub eth_up: bool,
    pub eth_name: String,
    pub mtu: u32,
    /// `lo`'s MTU, which `ip link set lo mtu N` changes - Linux's 65 536 by
    /// default, and the number that decides whether a loopback datagram is one
    /// frame or fragments.
    pub lo_mtu: u32,
    pub mac: [u8; 6],
}

/// eth0's IPv4 addresses, in the order the interface holds them.
///
/// eth0's and not "the addresses this machine has": the loopback's are
/// [`lo_addrs`], because a route dump has to say *which* interface an address
/// belongs to and the two are separate interfaces here.
pub(crate) fn ipv4_addrs() -> Vec<AddrFacts> {
    addrs_of(Home::Eth)
}

/// The loopback's IPv4 addresses. One, as the machine is configured - but read
/// from the live interface rather than from a constant, so §4.4's "the dumps
/// read the live tables" stays true for the interface that is actually up.
pub(crate) fn lo_addrs() -> Vec<AddrFacts> {
    addrs_of(Home::Lo)
}

fn addrs_of(home: Home) -> Vec<AddrFacts> {
    with_stack(|st| {
        let iface = match home {
            Home::Eth => match st.eth.iface.as_ref() {
                Some(iface) => iface,
                // An interface that is not there has no addresses to list, and
                // an empty list is what a `getifaddrs` walk in a wire-less
                // namespace must see.
                None => return Vec::new(),
            },
            Home::Lo => &st.lo.iface,
        };
        iface
            .ip_addrs()
            .iter()
            .filter_map(|cidr| match cidr {
                IpCidr::Ipv4(v4) => Some(AddrFacts {
                    ip: v4.address().octets(),
                    prefix: v4.prefix_len(),
                }),
                // The stack builds without IPv6, so the enum's other arm
                // does not exist here; the wildcard would be unreachable.
                #[allow(unreachable_patterns)]
                _ => None,
            })
            .collect()
    })
    .unwrap_or_default()
}

/// The routing table as it stands, one entry per prefix. eth0's table: the
/// loopback has none, which is the fact that keeps a lo-set socket aimed off-box
/// silent rather than leaky.
pub(crate) fn routes() -> Vec<RouteFacts> {
    with_stack(|st| {
        // A namespace with no wire has no routing table: every entry it could
        // hold is a way out of the machine, and there is nowhere to go.
        let Some(wire) = st.eth.iface.as_mut() else {
            return Vec::new();
        };
        let mut out = Vec::new();
        wire.routes_mut().update(|storage| {
            for route in storage.iter() {
                let (dst, dst_len) = match route.cidr {
                    IpCidr::Ipv4(v4) => (v4.address().octets(), v4.prefix_len()),
                    // See `ipv4_addrs` for why the wildcard is gated.
                    #[allow(unreachable_patterns)]
                    _ => continue,
                };
                let gateway = match route.via_router {
                    IpAddress::Ipv4(v4) => v4.octets(),
                    #[allow(unreachable_patterns)]
                    _ => continue,
                };
                out.push(RouteFacts {
                    dst,
                    dst_len,
                    gateway,
                });
            }
        });
        out
    })
    .unwrap_or_default()
}

/// The whole of what a link dump reports, or `None` with no stack behind it.
pub(crate) fn link_facts() -> Option<LinkFacts> {
    with_stack(|st| LinkFacts {
        lo_up: st.lo.up,
        // A wire-less namespace has no eth0 *at all*, which is not the same
        // report as an eth0 that is down: `eth_present` is what the link dump
        // reads before it writes the entry, so a namespace with no wire lists
        // `lo` and nothing else rather than a phantom NIC with no carrier.
        eth_present: st.eth.device.is_some(),
        eth_up: st.eth.up && st.eth.device.is_some(),
        eth_name: st.eth_name.clone(),
        mtu: st.eth.device.as_ref().map_or(MTU as u32, |d| d.mtu as u32),
        lo_mtu: st.lo.device.mtu as u32,
        mac: st.eth.device.as_ref().map_or([0; 6], |d| d.net.mac()),
    })
}

/// eth0's preferred source address - the first IPv4 address the interface
/// carries, which is what a route dump reports as `RTA_PREFSRC` and what
/// `fastfetch` reads as the machine's local IP.
pub(crate) fn primary_ipv4() -> Option<[u8; 4]> {
    with_stack(|st| {
        st.eth
            .iface
            .as_ref()
            .and_then(|i| i.ipv4_addr().map(|a| a.octets()))
    })
    .flatten()
}

/// `ip addr add` on eth0: the address the interface does not yet carry. An
/// exact duplicate is Linux's `EEXIST`; a table with no room left (eight is
/// the interface's bound) is `ENOBUFS`. No stack at all is `ENODEV` - there
/// is no device to configure.
pub(crate) fn add_ipv4_addr(ip: [u8; 4], prefix: u8) -> Result<(), isize> {
    with_stack(|st| {
        let cidr = IpCidr::new(
            IpAddress::Ipv4(Ipv4Address::new(ip[0], ip[1], ip[2], ip[3])),
            prefix,
        );
        let Some(iface) = st.eth.iface.as_mut() else {
            // No wire, no device to configure: the same `ENODEV` the absent
            // stack gives at the end of this function.
            return Err(crate::err::ENODEV);
        };
        let mut rc = Ok(());
        iface.update_ip_addrs(|addrs| {
            if addrs.contains(&cidr) {
                rc = Err(crate::err::EEXIST);
                return;
            }
            if addrs.push(cidr).is_err() {
                rc = Err(crate::err::ENOBUFS);
            }
        });
        rc
    })
    .unwrap_or(Err(crate::err::ENODEV))
}

/// `ip addr del`: the local address itself names the entry, whatever prefix
/// the request carries (Linux matches on the address). Nothing to remove is
/// `EADDRNOTAVAIL`.
pub(crate) fn del_ipv4_addr(ip: [u8; 4]) -> Result<(), isize> {
    with_stack(|st| {
        let Some(iface) = st.eth.iface.as_mut() else {
            return Err(crate::err::ENODEV);
        };
        let mut rc = Err(crate::err::EADDRNOTAVAIL);
        iface.update_ip_addrs(|addrs| {
            let hit = addrs.iter().position(|a| match a {
                IpCidr::Ipv4(v4) => v4.address().octets() == ip,
                // See `ipv4_addrs` for why the wildcard is gated.
                #[allow(unreachable_patterns)]
                _ => false,
            });
            if let Some(pos) = hit {
                addrs.remove(pos);
                rc = Ok(());
            }
        });
        rc
    })
    .unwrap_or(Err(crate::err::ENODEV))
}

/// `ip route add`: a destination prefix and the router it leaves by. The
/// prefix already routed is `EEXIST` (a `replace` settles its own conflict by
/// deleting first); a table with no room left (four is its bound) is
/// `ENOBUFS`.
pub(crate) fn add_route(dst: [u8; 4], dst_len: u8, gateway: [u8; 4]) -> Result<(), isize> {
    with_stack(|st| {
        let cidr = IpCidr::new(
            IpAddress::Ipv4(Ipv4Address::new(dst[0], dst[1], dst[2], dst[3])),
            dst_len,
        );
        let via = IpAddress::Ipv4(Ipv4Address::new(
            gateway[0], gateway[1], gateway[2], gateway[3],
        ));
        let Some(iface) = st.eth.iface.as_mut() else {
            return Err(crate::err::ENODEV);
        };
        let mut rc = Ok(());
        iface.routes_mut().update(|storage| {
            if storage.iter().any(|r| r.cidr == cidr) {
                rc = Err(crate::err::EEXIST);
                return;
            }
            let route = Route {
                cidr,
                via_router: via,
                preferred_until: None,
                expires_at: None,
            };
            if storage.push(route).is_err() {
                rc = Err(crate::err::ENOBUFS);
            }
        });
        rc
    })
    .unwrap_or(Err(crate::err::ENODEV))
}

/// `ip route del`: the destination prefix names the route. No such route is
/// `ESRCH` - "no such process", Linux's own answer for a route that is not
/// there to delete.
pub(crate) fn del_route(dst: [u8; 4], dst_len: u8) -> Result<(), isize> {
    with_stack(|st| {
        let want = IpCidr::new(
            IpAddress::Ipv4(Ipv4Address::new(dst[0], dst[1], dst[2], dst[3])),
            dst_len,
        );
        let Some(iface) = st.eth.iface.as_mut() else {
            return Err(crate::err::ENODEV);
        };
        let mut rc = Err(crate::err::ESRCH);
        iface.routes_mut().update(|storage| {
            if let Some(pos) = storage.iter().position(|r| r.cidr == want) {
                storage.remove(pos);
                rc = Ok(());
            }
        });
        rc
    })
    .unwrap_or(Err(crate::err::ENODEV))
}

/// `ip link set <dev> up|down`. Index 1 is the loopback, index 2 is eth0; each
/// flag gates its own interface's polling, so a downed link really stops
/// carrying frames - including the loopback, which is no longer a device that
/// cannot be turned off. Anything else is `ENODEV`.
pub(crate) fn set_link_up(index: u32, up: bool) -> Result<(), isize> {
    with_stack(|st| match index {
        1 => {
            st.lo.up = up;
            Ok(())
        }
        2 => {
            if st.eth.device.is_none() {
                // `ip link set eth0 up` in a namespace that has no wire: there
                // is no device to bring up, which is `ENODEV` and not a success
                // that would leave the caller believing the link is running.
                return Err(crate::err::ENODEV);
            }
            st.eth.up = up;
            Ok(())
        }
        _ => Err(crate::err::ENODEV),
    })
    .unwrap_or(Err(crate::err::ENODEV))
}

/// `ip link set <dev> mtu N`, for `lo` and `eth0` alike. The floor is the
/// smallest an IPv4 datagram can be; above that the frame path carries whatever
/// a setter names (the loopback's frames are `vec!`-sized, the NIC's are one
/// driver frame each). Out of range is `EINVAL`, and an index that names no link
/// here is `ENODEV`.
///
/// `lo` is settable because that is Linux's own way to make loopback traffic
/// fragment: at its 65 536 a maximum datagram is one frame, and below it the
/// same datagram is fragmented by the IP layer and reassembled on the way in
/// (measured on Linux, `docs/notes/` §4.6) - the only instrument this kernel
/// has for its own reassembly.
/// The words an interface's announcement carries in its `ACTION`.
const ADD: &str = "add";
const CHANGE: &str = "change";
const MOVE: &str = "move";

/// Announce an interface, the way the kernel announces one when `ip link` changes
/// it.
///
/// Measured on this host (the netmon3.txt probe/`netmon4.txt`): creating a
/// link announces `add` at `/devices/virtual/net/<name>` with `SUBSYSTEM=net`,
/// `INTERFACE=` and `IFINDEX=`; renaming it announces `move` at the *new* path;
/// deleting it announces `remove`; and neither an up/down nor an mtu change
/// announces **anything** (netdev's `NETDEV_CHANGE` for those two is not a
/// uevent - `rtnl_notify` runs only for the register/unregister/rename cases).
/// That last half is the one a listener can be surprised by: a daemon that only
/// watches the bus never learns the mtu moved, which is why `udevadm` reports
/// nothing after `ip link set lo mtu 1200`.
pub(crate) fn announce_link(index: u32, action: &'static str) {
    let Some(facts) = link_facts() else { return };
    let (name, arp_type) = match index {
        LO_INDEX => (String::from("lo"), 772u32),
        ETH_INDEX if facts.eth_present => (facts.eth_name.clone(), 1),
        _ => return,
    };
    crate::uevent::publish(&crate::uevent::Event {
        action,
        devpath: alloc::format!("/devices/virtual/net/{name}"),
        subsystem: "net",
        // The device's name under `/dev` is empty: a net device has no node
        // there, and Linux's own record carries `INTERFACE`/`IFINDEX` instead.
        devname: name,
        major: 0,
        minor: index,
        extra: if arp_type == 772 {
            &[("DEVTYPE", "loopback")]
        } else {
            &[("DEVTYPE", "ether")]
        },
    });
}

/// One word of an interface, read live: what `/sys/class/net/<name>` answers for
/// the attributes the stack owns (`docs/notes/` §7.9o).
///
/// The tree asks for these at the moment a file is read, not when it was built,
/// because they move: `SIOCSIFMTU` changes the mtu, `SIOCSIFFLAGS` the flags,
/// and Linux's own `netdev_show` reads the device rather than a copy
/// (`netdev_mtu_show` prints `dev->mtu`). A stored word would be a claim about
/// the machine at boot.
pub(crate) fn sysfs_word(index: u32, which: u8) -> Option<u64> {
    let facts = link_facts()?;
    let (up, mtu, loopback) = match index {
        LO_INDEX => (facts.lo_up, facts.lo_mtu, true),
        ETH_INDEX if facts.eth_present => (facts.eth_up, facts.mtu, false),
        _ => return None,
    };
    Some(match which {
        // 0 = mtu, 1 = flags.
        0 => mtu as u64,
        _ => {
            // `IFF_UP`, `IFF_BROADCAST`/`IFF_LOOPBACK`, `IFF_RUNNING` and
            // `IFF_MULTICAST` - the words Linux reports for these two kinds
            // (measured: `lo` is `0x9` up, an ethernet link `0x1003` up and
            // `0x1002` down).
            let mut word: u64 = if loopback { 0x8 } else { 0x1002 };
            if up {
                word |= 0x1;
            }
            if up && !loopback {
                word |= 0x40;
            }
            word
        }
    })
}

/// The interfaces the tree should show, as `/sys/class/net` needs them: the
/// identity of each (name, index, kind, address) plus the words it starts with.
/// The mutable ones are re-read through [`sysfs_word`] on every open.
pub(crate) fn sysfs_links() -> Vec<crate::vfs::sysfs::SysLink> {
    let mut links = Vec::new();
    let Some(facts) = link_facts() else {
        return links;
    };
    links.push(crate::vfs::sysfs::SysLink {
        name: String::from("lo"),
        index: LO_INDEX,
        mtu: facts.lo_mtu,
        address: [0; 6],
        arp_type: 772,
        flags: sysfs_word(LO_INDEX, 1).unwrap_or(0) as u16,
        up: facts.lo_up,
    });
    if facts.eth_present {
        links.push(crate::vfs::sysfs::SysLink {
            name: facts.eth_name.clone(),
            index: ETH_INDEX,
            mtu: facts.mtu,
            address: facts.mac,
            arp_type: 1,
            flags: sysfs_word(ETH_INDEX, 1).unwrap_or(0) as u16,
            up: facts.eth_up,
        });
    }
    links
}

pub(crate) fn set_mtu(index: u32, mtu: u32) -> Result<(), isize> {
    if !(MTU_FLOOR..=MTU_CEIL).contains(&(mtu as usize)) {
        return Err(crate::err::EINVAL);
    }
    let answer = with_stack(|st| match index {
        LO_INDEX => {
            st.lo.device.mtu = mtu as usize;
            Ok(())
        }
        ETH_INDEX => match st.eth.device.as_mut() {
            Some(device) => {
                device.mtu = mtu as usize;
                Ok(())
            }
            None => Err(crate::err::ENODEV),
        },
        _ => Err(crate::err::ENODEV),
    })
    .unwrap_or(Err(crate::err::ENODEV));
    // Measured (the netmon3.txt probe, host 7.2.11): a rename announces
    // `move`, a link arriving or leaving announces `add`/`remove`, and neither an
    // mtu change nor a link going up/down announces **anything** - netdev's own
    // notifier does not reach the event bus for those two, which is why
    // `udevadm monitor` stays silent after `ip link set lo mtu 1200`.
    if answer.is_ok() {
        announce_link(index, CHANGE);
    }
    answer
}

/// `ip link set eth0 name X`: one to fifteen bytes, and not the name the
/// loopback already answers to. The new name is what the dumps report from
/// then on - the stack itself never looks itself up by name.
pub(crate) fn set_eth_name(name: &str) -> Result<(), isize> {
    let answer = with_stack(|st| {
        if name.is_empty() || name.len() > 15 {
            return Err(crate::err::EINVAL);
        }
        if name == "lo" {
            return Err(crate::err::EEXIST);
        }
        st.eth_name = String::from(name);
        Ok(())
    })
    .unwrap_or(Err(crate::err::ENODEV));
    if answer.is_ok() {
        announce_link(ETH_INDEX, MOVE);
    }
    answer
}

/// What a descriptor on this socket could do right now, for `poll(2)`.
///
/// The interface is polled first so the answer reflects frames that arrived
/// since the last tick. A TCP socket in a closing phase reports readable even
/// with an empty buffer - a read then returns end-of-file rather than
/// blocking, which is the fact a caller waiting for a connection to finish
/// needs to see.
pub(crate) fn socket_ready(handle: usize) -> crate::vfs::Ready {
    if crate::uevent::exists(handle) {
        // A device event is either waiting or not; nothing is ever blocked
        // behind a send, so the write side is always ready.
        return crate::vfs::Ready {
            read: crate::uevent::ready(handle),
            write: true,
        };
    }
    let polled = with(handle, |stack, entry| {
        stack.poll_once();
        match &entry.channel {
            Channel::Tcp {
                home,
                handle: h,
                connected,
                ..
            } => {
                let sock = stack.sockets_mut(*home).get_mut::<tcp::Socket>(*h);
                let state = sock.state();
                // A connection that has received its FIN is readable, and this
                // set is exactly the states that follow one.
                let closing = matches!(
                    state,
                    tcp::State::CloseWait
                        | tcp::State::LastAck
                        | tcp::State::Closing
                        | tcp::State::TimeWait
                );
                // `Closed` is two different sockets. One never carried a
                // connection - a client that has registered its interest and
                // has not called `connect` yet - and Linux answers that one
                // writable-and-hung-up, `EPOLLOUT|EPOLLHUP` (measured:
                // the ep7.c probe, `fresh: epoll n=1 ev=0x14`). The
                // other had a connection that ended (a peer reset, or a
                // completed close), and that one is readable at its end.
                //
                // Folding both into `closing` is what made a never-connected
                // socket report `EPOLLIN`, which is not a plausible interest
                // for a socket nobody can read from yet: the guest's own
                // `rustup` registered writability on its connecting socket,
                // was handed `EPOLLIN`, and never wrote the ClientHello that
                // starts the TLS handshake (`docs/notes/` §8.0.19,
                // `t-connect-ready`).
                let never_connected = state == tcp::State::Closed && !*connected;
                let ended = state == tcp::State::Closed && *connected;
                // A socket whose handshake is still in flight is ready for
                // nothing. `!sock.may_recv()` used to stand in for the
                // end-of-stream case here, and it is also true in SYN-SENT - so
                // a connecting socket reported itself readable, an
                // `epoll_wait` on a client that had registered writability
                // returned `EPOLLIN` at once, and the caller that believed it
                // never wrote its first byte (measured on the guest's own
                // `rustup`: the TLS connection was established and **no
                // ClientHello was ever sent**, `docs/notes/` §8.0.19; the same
                // shape pinned by `t-connect-ready`). The end-of-stream case is
                // the `closing` set above: a received FIN moves the connection
                // to CLOSE-WAIT, which is in it.
                crate::vfs::Ready {
                    read: sock.can_recv() || closing || ended,
                    write: sock.can_send() || never_connected,
                }
            }
            Channel::Udp {
                home, handle: h, ..
            } => {
                let sock = stack.sockets_mut(*home).get_mut::<udp::Socket>(*h);
                crate::vfs::Ready {
                    read: sock.can_recv(),
                    write: sock.can_send(),
                }
            }
            Channel::Raw {
                home,
                handle: h,
                echoed,
                ..
            } => {
                let sock = stack.sockets_mut(*home).get_mut::<raw_sock::Socket>(*h);
                // The wildcard door's own queue counts as readable - it is the
                // only one that ever fills (the seam copies a delivered packet
                // in), and its readiness is what ends a blocking `recvfrom`.
                let echoed_ready =
                    crate::sync::irq::with(|cs| !echoed.borrow(cs).borrow().is_empty());
                crate::vfs::Ready {
                    read: sock.can_recv() || echoed_ready,
                    write: sock.can_send(),
                }
            }
            // A listener is readable when a connection is waiting to be
            // accepted and never writable - Linux's answer, and what makes a
            // `poll`/`select`/`epoll` accept loop work without blocking.
            Channel::TcpListen { id, .. } => crate::vfs::Ready {
                read: stack
                    .listeners
                    .get(*id)
                    .and_then(|slot| slot.as_ref())
                    .is_some_and(|l| !l.accepted.is_empty()),
                write: false,
            },
            // The IPv6 stub has no queues to ask and no route anywhere:
            // never ready, which a caller only reaches if it polls without
            // having tried to connect - and connect already said no.
            Channel::Inet6 => crate::vfs::Ready::NONE,
        }
    });
    polled.unwrap_or(crate::vfs::Ready::NONE)
}

/// Whether the network socket `handle` reports hang-up - Linux's `EPOLLHUP` /
/// `POLLHUP`, which `epoll` reports to every waiter whatever mask it registered.
///
/// A TCP socket is hung up in one state: `Closed`. That state is two different
/// sockets, and Linux answers both with `EPOLLHUP`, so this answers `true` for
/// both: one that **never carried a connection** (Linux: `EPOLLOUT|EPOLLHUP`,
/// measured - the ep7.c probe, `fresh: epoll n=1 ev=0x14`) and one
/// whose connection has **ended** (a peer reset, or a completed close). The
/// first is why this exists at all rather than being folded into the readiness
/// answer: a client registers writability on the socket it is about to
/// `connect` and Linux tells it the socket is writable-and-hung-up, while this
/// stack said only "readable", which is an interest a socket with no connection
/// cannot serve (`docs/notes/` §8.0.19, `t-connect-ready`).
///
/// Every other channel answers `false`: a `listen`ing socket, a UDP one, a raw
/// one and the IPv6 stub have no connection to lose.
/// How many times [`socket_ready`] has watched this socket become ready for
/// something it was not ready for: the count an edge-triggered wait compares.
///
/// The scan is made here (not merely read back) so a rise that happened while
/// nobody was looking is still one arrival, which is what Linux's edge means:
/// the file's own wait queue was signalled.
/// What a socket looks like as one number: enough to tell "the network did
/// something" from "it looks the same as last time" after a poll.
///
/// The receive queue's length is the load-bearing part of the **read** side -
/// an arrival while a caller is halfway through a record leaves the connection
/// in the same state with the same flags, so a state-only number would miss it -
/// and the state covers the handshake, a FIN and a reset.
///
/// The **write** side is `can_send` alone. It used to be folded into the read
/// number above, which made a peer draining its send window report an
/// `EPOLLIN|EPOLLET` edge that never happened - measured on Linux 7.3.6
/// (the l.c probe: 5 unread bytes, peer drains 128 KB, `n=0`), and
/// the same fold in reverse made data arriving report `EPOLLOUT|EPOLLET`
/// (`g.c`: `n=0`). The two directions are therefore two numbers (`docs/notes/`
/// §3.44).
///
/// The read side is `read_bytes + recv_queue`, **not** `recv_queue`: the ring's
/// occupancy is a level, and a saturated ring that a caller drains and a peer
/// refills between two polls comes back to the same occupancy, so a level
/// sample counts no arrival and the edge never fires again. The sum is
/// cumulative - draining moves one term up and the other down, an arrival only
/// moves the occupancy - so it grows on every arrival whatever the ring does in
/// between (`docs/notes/` §3.46, `Channel::Tcp`'s `read_bytes`).
fn read_arrival_number(sock: &tcp::Socket, read_bytes: u64) -> u64 {
    read_number(read_bytes, sock.recv_queue() as u64, sock.state())
}

/// The read number's arithmetic, with the socket left out of it.
///
/// Separated so a boot self-test can pin the property that makes it an arrival
/// count rather than a level sample - the one thing about this fix that can be
/// checked without a wire and without a clock (`net::kunit`). `read_bytes` is
/// what the application has taken out of the ring, `queued` is what is in it
/// now; the sum is therefore **cumulative**, and a drain moves one term up and
/// the other down while an arrival moves only the occupancy.
///
/// The state needs four bits (`tcp::State` has eleven values) and the sum sits
/// above them; a socket would have to carry 2^60 bytes for the shift to lose
/// anything.
fn read_number(read_bytes: u64, queued: u64, state: tcp::State) -> u64 {
    ((read_bytes + queued) << 4) | (state as u64)
}

/// The send side's own number: room in the window, and the state, because a
/// closed connection is a write condition too.
fn write_arrival_number(sock: &tcp::Socket) -> u64 {
    ((sock.state() as u64) << 4) | (sock.can_send() as u64)
}

/// Take every stream socket's new numbers after a poll, bumping the count of
/// changes an edge-triggered wait compares (`socket_arrivals`). Each direction
/// counts its own changes, so one moving does not report the other.
fn record_arrivals(stack: &mut Stack) {
    // The entry is lifted out of its slot for the same reason [`with`] lifts
    // it: the socket set and the entry table are two mutable parts of one
    // stack, and taking the entry out gives the loop genuinely disjoint
    // access to both.
    for index in 0..stack.entries.len() {
        let Some(mut entry) = stack.entries[index].take() else {
            continue;
        };
        if let Channel::Tcp {
            home,
            handle,
            seen_read,
            seen_write,
            arrived_read,
            arrived_write,
            read_bytes,
            ..
        } = &mut entry.channel
        {
            let sock = stack.sockets_mut(*home).get_mut::<tcp::Socket>(*handle);
            let read = read_arrival_number(sock, read_bytes.get());
            if read != seen_read.get() {
                seen_read.set(read);
                arrived_read.set(arrived_read.get() + 1);
            }
            let write = write_arrival_number(sock);
            if write != seen_write.get() {
                seen_write.set(write);
                arrived_write.set(arrived_write.get() + 1);
            }
        }
        stack.entries[index] = Some(entry);
    }
}

pub(crate) fn socket_arrivals(handle: usize) -> Option<crate::vfs::Arrivals> {
    with(handle, |_stack, entry| match &entry.channel {
        Channel::Tcp {
            arrived_read,
            arrived_write,
            ..
        } => Some(crate::vfs::Arrivals {
            read: arrived_read.get(),
            write: arrived_write.get(),
        }),
        _ => None,
    })
    .unwrap_or(None)
}

pub(crate) fn socket_hup(handle: usize) -> bool {
    if crate::uevent::exists(handle) {
        return false;
    }
    with(handle, |stack, entry| match &entry.channel {
        Channel::Tcp {
            home, handle: h, ..
        } => {
            let sock = stack.sockets_mut(*home).get_mut::<tcp::Socket>(*h);
            sock.state() == tcp::State::Closed
        }
        _ => false,
    })
    .unwrap_or(false)
}

/// `FIONREAD`'s byte count for the network socket `handle`.
///
/// Linux answers the request per socket type, and this mirrors it: a **stream**
/// socket (`tcp::Socket`) reports the bytes queued in its receive buffer
/// (`recv_queue`), a **datagram** one reports the length of its **first**
/// pending datagram (`peek`, not the whole queue) - both measured on the host
/// (`docs/notes/probes/probe_netinq.c`, Linux 7.2.9: 5 then 9 sent to a UDP socket
/// answers 5; a TCP connection answers its whole readable stream, 10 then 6
/// after a 4-byte read). A **listening** stream socket has no connection of its
/// own and Linux refuses with `EINVAL`, not a count (measured). `None` is a
/// channel this registry has no byte answer for - a raw socket, whose Linux
/// answer is unmeasured here, or a handle from another table (the netlink and
/// uevent sockets number their own, and Linux refuses `FIONREAD` on them with
/// `ENOTTY`) - and the caller falls back to the node kind.
///
/// The stack is polled first, exactly as [`socket_ready`] and the read path do:
/// a datagram delivered to the device but not yet processed is not yet in the
/// socket's queue, and a caller asking "how many bytes can I read" means *now*.
pub(crate) fn fionread(handle: usize) -> Option<crate::vfs::VfsResult<usize>> {
    with(handle, |stack, entry| {
        stack.poll_once();
        match &entry.channel {
            Channel::Tcp {
                home, handle: h, ..
            } => {
                let sock = stack.sockets_mut(*home).get_mut::<tcp::Socket>(*h);
                Some(Ok(sock.recv_queue()))
            }
            Channel::Udp {
                home, handle: h, ..
            } => {
                let sock = stack.sockets_mut(*home).get_mut::<udp::Socket>(*h);
                Some(Ok(sock.peek().map(|(data, _)| data.len()).unwrap_or(0)))
            }
            // A listener carries no connection's bytes; Linux's answer is a
            // refusal, and `EINVAL` is the number it uses (measured).
            Channel::TcpListen { .. } => Some(Err(crate::vfs::VfsError::Invalid)),
            // The IPv6 stub can hold nothing: a socket on it answers 0, which is
            // what Linux gives an unconnected IPv4 socket too.
            Channel::Inet6 => Some(Ok(0)),
            // A raw socket's Linux answer is a datagram length, but the socket
            // is unreachable to a caller here (nothing holds its description but
            // the kernel's own DHCP/ARP path), so the question is left to the
            // node kind rather than guessed at.
            Channel::Raw { .. } => None,
        }
    })
    .flatten()
}

/// Bring the stack up over `dev`, the machine's network adapter: build the
/// interface around it and stamp in the static QEMU-user configuration.
///
/// Finding the adapter is the *machine's* step, not the stack's - a PCI probe
/// on x86_64, an MMIO window on aarch64 - which is why it arrives as an
/// argument through the [`NetDevice`] seam. A machine with no adapter never
/// calls this and leaves every socket call answering `ENETDOWN`, which is where
/// the stack already was before it came up.
pub fn init(dev: Arc<dyn NetDevice>) {
    // Fill the seam's frame pool before the first frame can arrive (§10.4).
    // Here rather than at the first take because a steady-path allocation is
    // exactly what the pool exists to remove, and `init` runs once with the
    // allocator up and no lock held against a frame.
    pool::init();
    let mac = dev.mac();

    let mut device = NicDevice {
        net: dev,
        pending: None,
        mtu: MTU,
    };
    let mut iface = Interface::new(
        Config::new(HardwareAddress::Ethernet(EthernetAddress(mac))),
        &mut device,
        now(),
    );
    iface.update_ip_addrs(|addrs| {
        let _ = addrs.push(IpCidr::new(
            IpAddress::v4(LOCAL_IP[0], LOCAL_IP[1], LOCAL_IP[2], LOCAL_IP[3]),
            PREFIX_LEN,
        ));
    });
    let _ = iface.routes_mut().add_default_ipv4_route(Ipv4Address::new(
        GATEWAY[0], GATEWAY[1], GATEWAY[2], GATEWAY[3],
    ));

    // The loopback: this module's own device ([`LoDevice`]), which hands every
    // transmitted frame back to the next receive and reports the MTU a caller
    // set (Linux's 65 536 until then). It carries `127.0.0.0/8` - the prefix Linux
    // gives `lo`, so the whole range routes here rather than only the one
    // address - and it has no routes at all, which is deliberate: a socket in
    // its set aimed at anything off-box finds no route and emits nothing,
    // rather than leaking onto the wire it was kept away from.
    //
    // It borrows eth0's MAC because Linux's `lo` has no hardware address and
    // smoltcp's Ethernet medium insists on one, and because a self-addressed
    // first packet resolves by ARP against ourselves - the answer has to be the
    // address the frame was sent to.
    let mut lo_device = LoDevice::new(LO_MTU);
    let mut lo_iface = Interface::new(
        Config::new(HardwareAddress::Ethernet(EthernetAddress(mac))),
        &mut lo_device,
        now(),
    );
    lo_iface.update_ip_addrs(|addrs| {
        let _ = addrs.push(IpCidr::new(IpAddress::v4(127, 0, 0, 1), 8));
    });

    NET.with_mut(|net| {
        *net = Some(Stack {
            eth: Wire {
                iface: Some(iface),
                device: Some(device),
                sockets: SocketSet::new(Vec::new()),
                up: true,
            },
            lo: Fabric {
                iface: lo_iface,
                device: lo_device,
                sockets: SocketSet::new(Vec::new()),
                up: true,
            },
            entries: Vec::new(),
            listeners: Vec::new(),
            teardown: Vec::new(),
            next_ephemeral: EPHEMERAL_MIN,
            eth_name: String::from("eth0"),
        });
    });
    // The interfaces the machine came up with are announced once, now that the
    // stack can say what they are: a listener that bound after this point finds
    // them through `/sys/class/net`, and one that bound before it gets the
    // events (the shape Linux's own `netdev_register_kobject` produces, and the
    // reason the boot's uevent count carries a `lo` at all).
    announce_link(ETH_INDEX, ADD);
    announce_link(LO_INDEX, ADD);
}

impl Stack {
    /// A namespace's own stack: `lo`, and no wire.
    ///
    /// The loopback is built exactly the way the machine's is - smoltcp's own
    /// loopback device over an Ethernet medium - and it comes **up, carrying
    /// `127.0.0.1/8`**. That is a deliberate divergence from Linux, where a fresh
    /// namespace's `lo` is down and unaddressed until an init script runs
    /// `ip link set lo up` and `ip addr add`, and the reason is this kernel's own
    /// refusal: `RTM_NEWADDR` on `lo` answers `EOPNOTSUPP` (its one address is the
    /// kernel's, not a caller's to change - `rtnl.rs`'s measurement), so a
    /// namespace whose loopback started empty could never be given one, and its
    /// private network would be unusable rather than private. The pin holds both
    /// halves: the child's own loopback answers, and asking to add the address is
    /// refused.
    ///
    /// eth0 is **absent** rather than down, because a namespace has no device to
    /// bring up: moving one in is `ip link set ... netns`, which this kernel has no
    /// place for yet.
    pub(crate) fn deviceless() -> Stack {
        let mut lo_device = LoDevice::new(LO_MTU);
        let mut lo_iface = Interface::new(
            Config::new(HardwareAddress::Ethernet(EthernetAddress([
                0x02, 0, 0, 0, 0, 0,
            ]))),
            &mut lo_device,
            now(),
        );
        lo_iface.update_ip_addrs(|addrs| {
            let _ = addrs.push(IpCidr::new(IpAddress::v4(127, 0, 0, 1), 8));
        });
        Stack {
            eth: Wire {
                device: None,
                iface: None,
                sockets: SocketSet::new(Vec::new()),
                up: false,
            },
            lo: Fabric {
                iface: lo_iface,
                device: lo_device,
                sockets: SocketSet::new(Vec::new()),
                up: true,
            },
            entries: Vec::new(),
            listeners: Vec::new(),
            teardown: Vec::new(),
            next_ephemeral: EPHEMERAL_MIN,
            eth_name: String::from("eth0"),
        }
    }
}

/// Spawn the task that keeps the interface moving between userland polls.
///
/// Without it a connection only progresses while someone is blocked on a
/// socket call - a `connect` from one process would not see its SYN-ACK
/// unless it polled. One tick of sleep per round is the cost of progress:
/// at 100 ticks a second the stack checks for arrived frames 10 times more
/// often than slirp needs to answer.
pub fn spawn_service() {
    // Permanent: a connection has to keep making progress while the task that
    // opened it sits blocked in the kernel, and this is the task that does it -
    // so it runs for the machine's whole life. Started as permanent, not as an
    // ordinary task, because the boot code's `drain` waits for every task a
    // check started to be reaped and this one never will be.
    crate::sched::spawn_permanent(
        || loop {
            service();
            crate::sched::sleep_ticks(1);
        },
        crate::sched::Priority::NORMAL,
    );
}

/// smoltcp's clock. Smoltcp wants milliseconds; the source is the TSC's
/// sub-tick nanoseconds rather than the tick counter, so a retransmission
/// timer or an RTT sample is measured to the resolution the hardware reads
/// at instead of snapping to whole ticks - the tick still drives *when* the
/// stack is polled, but no longer rounds what it measures.
fn now() -> SmolInstant {
    SmolInstant::from_millis(crate::hal::since_boot_nanos() as i64 / 1_000_000)
}

/// Convert a raw IP protocol number to smoltcp's `IpProtocol` enum.
fn ip_to_smoltcp_protocol(num: u8) -> IpProtocol {
    match num {
        1 => IpProtocol::Icmp,
        6 => IpProtocol::Tcp,
        17 => IpProtocol::Udp,
        _ => IpProtocol::Unknown(num),
    }
}

/// The whole stack, behind the usual kernel lock. `None` until [`init`].
static NET: crate::sync::spin::Locked<Option<Stack>> = crate::sync::spin::Locked::new(None);

/// Run `f` with the machine's own stack - the one every boot path builds, and the
/// init namespace's.
pub(crate) fn with_machine_stack<R>(f: impl FnOnce(&mut Stack) -> R) -> Option<R> {
    NET.with_mut(|net| net.as_mut().map(f))
}

/// Every network namespace but the machine's own, keyed by the number the
/// identity layer minted for it.
///
/// A `Vec` scanned linearly rather than a map: a machine has a handful of these
/// at most, and each one is a whole stack with its own socket sets. Nothing frees
/// one - a **named gap**, because the identity carries no reference count: a
/// namespace whose last task left keeps its stack until the machine stops, where
/// Linux frees it with the last `struct net`.
static NAMESPACES: crate::sync::spin::Locked<Vec<(u64, Stack)>> =
    crate::sync::spin::Locked::new(Vec::new());

// These are `Cell`s, not `critical_section::Mutex<RefCell<..>>`: the net-service
// task and a user task's socket call can run on two cores at once, which a
// critical section does not exclude (`docs/notes/` §13.16). The `Cell` also owns
// the mask, so a caller cannot forget it - 3472c49 put these four behind a
// cross-core lock by hand after `RefCell already borrowed` on the second core.
#[allow(clippy::type_complexity)]
/// Which namespace each socket descriptor's entry lives in, and where in that
/// namespace's registry it sits.
///
/// The one fact a handle cannot carry: a handle is an index into *some* stack's
/// entry table, and which stack that is is not derivable from the number. Linux
/// keeps the same fact inside the socket itself - a `struct sock` holds its
/// `sk_net` - and that is what lets a descriptor outlive a namespace change: a
/// socket made before `unshare(CLONE_NEWNET)` goes on working against the stack
/// it was made in, and one handed to a task in another namespace goes on working
/// *there*, against that same stack. The entries live in per-namespace tables
/// here, so the address of the entry is a side table keyed by the handle, and
/// the handles come from **one** counter so two namespaces can never mint the
/// same number.
static HOMES: crate::sync::spin::Locked<BTreeMap<u64, (Option<u64>, usize)>> =
    crate::sync::spin::Locked::new(BTreeMap::new());

/// The next registry handle: one for the machine, not one per stack.
static NEXT_HANDLE: AtomicU64 = AtomicU64::new(1);

/// The machine's own namespace is spelled `None` everywhere, so a task that
/// `setns`es back into it is the same key as a task that never left - which is
/// what makes the tables comparable without asking the identity layer at every
/// comparison.
///
/// Shared with `unix.rs`, which keeps the family's names per namespace: the two
/// registries have to agree on the spelling, or a unix socket made after a
/// `setns` back would be in a namespace of its own that nothing else can name.
pub(crate) fn normalize(ns: Option<u64>) -> Option<u64> {
    if ns == Some(crate::vfs::ns::machine_net_id()) {
        None
    } else {
        ns
    }
}

/// Record where a socket's entry lives, answering the handle that names it.
fn attach(ns: Option<u64>, local: usize) -> usize {
    let ns = normalize(ns);
    let handle = NEXT_HANDLE.fetch_add(1, Ordering::Relaxed);
    HOMES.with_mut(|h| h.insert(handle, (ns, local)));
    handle as usize
}

/// Where a handle's entry lives, or `None` for a handle nobody minted.
fn home_of_handle(handle: usize) -> Option<(Option<u64>, usize)> {
    HOMES.with(|h| h.get(&(handle as u64)).copied())
}

/// Forget a handle, at the end of its socket's life.
fn detach(handle: usize) {
    HOMES.with_mut(|h| h.remove(&(handle as u64)));
}

/// Every handle and where it lives - what `/proc/net` walks, one row per socket
/// of the reader's namespace.
fn all_homes() -> Vec<(u64, Option<u64>, usize)> {
    HOMES.with(|h| {
        h.iter()
            .map(|(handle, (ns, idx))| (*handle, *ns, *idx))
            .collect()
    })
}

/// Make a network namespace: a number from the one pool, whose stack - `lo`, and
/// no wire - is in the registry before the call returns.
///
/// Both halves in one call on purpose: a caller that holds the number must be
/// able to resolve the stack, which is what a `clone` child's first `socket`
/// depends on. Minting the number anywhere else would leave a window where a
/// namespace exists on paper and has nothing behind it.
///
/// `owner` is the user namespace the maker stands in, and it is the answer to
/// `AF_PACKET`'s question: Linux asks `ns_capable(sock_net(sk)->user_ns,
/// CAP_NET_RAW)` - the *network* namespace's owner - which is why a bare user
/// namespace is refused a packet socket (its net namespace is still the
/// machine's) and one that made its own is served (measured,
/// `docs/notes/probes/probe_ns_owner.c`).
pub fn mint_namespace(owner: Arc<crate::userns::UserNs>) -> Option<u64> {
    if !reserve_namespace() {
        return None;
    }
    Some(mint_reserved_namespace(owner))
}

/// Reserve a place for a namespace from `unshare`, before any other part of
/// the word has been applied: a refused unshare must leave every kind unmoved,
/// and the NET arm runs after USER/UTS/MOUNT/PID. The caller that reserved is
/// the caller that mints.
pub fn reserve_namespace() -> bool {
    crate::vfs::ns::reserve_net_namespace()
}

/// Give back a place [`reserve_namespace`] took when a **later** part of the
/// same `unshare` word was refused: the place was reserved and never minted, so
/// the registry never learned of it. The one caller is IPC's ceiling, which is
/// asked after NET's in `handle_unshare`.
pub fn release_namespace() {
    crate::vfs::ns::release_net_namespace();
}

/// Make the namespace whose place [`reserve_namespace`] took. The reservation
/// is spent here; the registry keeps the stack for the rest of the boot.
pub fn mint_reserved_namespace(owner: Arc<crate::userns::UserNs>) -> u64 {
    let id = crate::vfs::ns::mint_unowned(owner);
    NAMESPACES.with_mut(|s| s.push((id, Stack::deviceless())));
    id
}

/// Whether a namespace number resolves to a stack - the machine's own always
/// does once [`init`] has run, and one minted by [`mint_namespace`] does from
/// the moment it is handed out.
fn stack_lives(ns: Option<u64>) -> bool {
    with_namespace(ns, |_| true).unwrap_or(false)
}

/// Move the machine's one movable device out of the stack `from` owns and into
/// the stack `to` owns.
///
/// `None` is the machine's own namespace, the spelling every task that never
/// unshared carries. What the move means is Linux's shape, measured on this
/// developer's kernel before any of it was written (`docs/notes/` §6.3): the
/// device keeps its name, its MTU, its hardware address and its interface
/// index, and it arrives **down** and **unconfigured** - because an address
/// belongs to the namespace holding it, not to the device, both sides of a
/// move end up with none.
///
/// That last part is why this is not a rename with extra steps: the namespace
/// the wire left loses its addresses and its routes too, so a caller that
/// moves a device and expects to go on using the network through it has to
/// configure it again - which is what a script does on Linux for the same
/// reason.
pub(crate) fn move_wire(from: Option<u64>, to: Option<u64>) -> Result<(), isize> {
    // Moving into the namespace it is already in succeeds and does nothing:
    // Linux gets out before it touches the device (`net_eq`), which is why the
    // address survives that call and not a real move.
    if normalize(from) == normalize(to) {
        return Ok(());
    }
    // Both doors have to exist *before* the device leaves the first one,
    // because a wire taken out of a namespace that cannot take it in is lost -
    // and the errno is the one Linux gives a name it cannot resolve.
    if !stack_lives(to) {
        return Err(crate::err::ESRCH);
    }
    let taken = with_namespace(from, |st| {
        st.eth.hand_over().map(|wire| (wire, st.eth_name.clone()))
    });
    let Some(((device, iface), name)) = taken.flatten() else {
        // No wire here to move: a namespace with no device, or the machine
        // after its one device has left it.
        return Err(crate::err::ENODEV);
    };
    with_namespace(to, |st| {
        st.eth.take_in(device, iface);
        // The name travels with the device, which is what Linux's own
        // `dev_change_net_namespace(dev, net, pat)` carries it for.
        st.eth_name = name;
    });
    Ok(())
}

// ---------------------------------------------------------------------------
// The smoltcp <-> virtio-net seam
// ---------------------------------------------------------------------------

/// The adapter smoltcp sees. It wraps the kernel's virtio-net driver and
/// carries at most one arrived frame between `receive` calls, because the
/// `Device` contract hands frames over one token pair at a time.
struct NicDevice {
    net: Arc<dyn NetDevice>,
    /// The frame polled from the driver and not yet handed to smoltcp, with its
    /// pool guard.
    ///
    /// The handover **clears** this slot: from `receive`'s return the token owns
    /// the frame, so the next call polls the driver again. That is not a detail.
    /// A `receive` that kept handing out a token pair after the first frame gave
    /// the stack an *empty* frame for ever, and smoltcp's ingress loop reads an
    /// empty frame as "a packet was processed, try again"
    /// (`iface/interface/mod.rs`, `socket_ingress`), so `poll` never returned:
    /// measured on the first gate run after §10.4's pool landed, as a machine
    /// that stopped at `t-epoll-socket` and never printed again — that loop runs
    /// inside the stack's critical section, so the timer interrupt was off too.
    ///
    /// A [`pool::PendingFrame`] rather than a bare `Vec` because the guard is
    /// what returns the pool slot when the frame's life ends: the token carries
    /// the same guard, so both endings (the stack read the frame; smoltcp took
    /// the pair and dropped it unread) hand the slot back exactly once. §10.4's
    /// one Drop guard, by design — every other recycle point is an explicit put
    /// at the site of last use.
    pending: Option<pool::PendingFrame>,
    /// The MTU the link reports. Settable through `RTM_SETLINK`; defaults to
    /// [MTU] at boot. smoltcp reads it via `capabilities()` on every poll, so
    /// a change applies to the next frame without any state to flush.
    mtu: usize,
}

impl Device for NicDevice {
    type RxToken<'a>
        = FrameRx
    where
        Self: 'a;
    type TxToken<'a>
        = FrameTx
    where
        Self: 'a;

    fn receive(
        &mut self,
        _timestamp: SmolInstant,
    ) -> Option<(Self::RxToken<'_>, Self::TxToken<'_>)> {
        if self.pending.is_none() {
            // The seam's own copy-out of the driver's frame (§10.4's RX half):
            // `NetDevice::poll` hands back bytes it borrowed from the ring, and
            // this is where they become an owned buffer - so this is where the
            // pool takes its slot. A pooled take keeps the ring's bounce from
            // being a fresh heap allocation on every arrival.
            let frame = self.net.poll()?;
            // An empty frame is "nothing arrived", not a frame. Answering it
            // with a token would be the same hang the handover below records
            // from the other side: smoltcp reads an empty frame as *processed*
            // and asks again, so its ingress loop would never end - inside the
            // stack's critical section, with the clock off. `?`-style `None` is
            // also the truthful answer: a zero-length frame is a driver that
            // read nothing.
            if frame.is_empty() {
                return None;
            }
            let len = frame.len();
            let mut buf = pool::take_rx(len);
            buf.copy_from_slice(&frame);
            self.pending = Some(pool::PendingFrame::new(buf));
        }
        // The handover — and it *clears* the slot: from here the token owns the
        // frame, guard included, so the next `receive` polls the driver for the
        // next arrival. Leaving the frame in place is what made the stack see
        // one frame and then an endless run of empty ones, which is the hang
        // this field's own note records.
        let pending = self.pending.take()?;
        // One count per frame crossing the seam, taken here rather than at
        // `packet::deliver` below: a frame polled is a frame received whether
        // or not smoltcp's token pair is later read, and this is the one line
        // every arrival passes - the sockets' reader and the raw family both
        // consume the same token. (§10.4's instrument; see `pool.rs`.)
        pool::record_rx(pending.as_slice().len());
        // The packet sockets see the frame before the stack decides whether
        // it is any of the IP layer's business - which is the whole point of
        // the family (see `packet`).
        packet::deliver(pending.as_slice());
        // Learn the sender of any ARP frame before smoltcp sees it: the
        // raw-IP door's unicast half resolves its next hop through this cache
        // (`arp::observe`/`arp::resolve`), and the reply to its own probe is
        // one of the frames this line is the only place to catch - smoltcp
        // keeps its own cache private, and this stack's raw door bypasses
        // smoltcp entirely (`docs/notes/` §4.5).
        arp::observe(pending.as_slice());
        // The wildcard raw door (`AF_INET`+`SOCK_RAW`+`IPPROTO_RAW`) cannot
        // hold a filterless smoltcp socket - it would swallow the machine's
        // UDP and TCP delivery - so its receive queue is filled by a bounded
        // copy taken at this seam, before the stack decides whose business
        // the frame is. `None` costs nothing: no such socket is open.
        socket::echo_to_raw_doors(pending.as_slice());
        Some((
            FrameRx { frame: pending },
            FrameTx {
                net: self.net.clone(),
            },
        ))
    }

    fn transmit(&mut self, _timestamp: SmolInstant) -> Option<Self::TxToken<'_>> {
        Some(FrameTx {
            net: self.net.clone(),
        })
    }

    fn capabilities(&self) -> DeviceCapabilities {
        let mut caps = DeviceCapabilities::default();
        caps.medium = Medium::Ethernet;
        caps.max_transmission_unit = self.mtu + ETHERNET_HEADER_BYTES;
        // Not a description of the hardware - smoltcp multiplies this by the
        // segment size and clamps every advertised receive window to the
        // result (`iface/packet.rs`, and the comment there calls it "a
        // terrible hack"). It is the one place the library lets a driver say
        // how many frames can pile up before the next one has to be dropped,
        // which for this device is exactly the receive ring.
        //
        // `Some(1)` - the value in smoltcp's own example, and what this was -
        // advertised 1460 bytes: one segment in flight, so the peer had to
        // wait a round trip for every segment. Measured on this machine that
        // is 72 KB/s of download, and it looks exactly like slirp being slow.
        // The window is what it was spending.
        caps.max_burst_size = Some(self.net.rx_frames());
        caps
    }
}

/// One received frame, handed to smoltcp as raw bytes.
///
/// The frame carries its pool guard, and that is the whole recycle story for
/// this direction: `consume` reads the bytes, and the guard returns the slot
/// when the token drops — whether that happens here (the stack read the frame)
/// or on the path where smoltcp takes the token pair and drops it unread. One
/// owner, both endings, and no `put_rx` call at either site.
struct FrameRx {
    frame: pool::PendingFrame,
}

impl RxToken for FrameRx {
    fn consume<R, F: FnOnce(&[u8]) -> R>(self, f: F) -> R {
        // The guard is dropped at the end of this call, after `f` has read the
        // bytes: §10.4's site of last use is the token's own end, and the two
        // endings share it because they share the owner.
        let Self { frame } = self;
        f(frame.as_slice())
    }
}

/// An outgoing frame: smoltcp fills the buffer, the driver sends it.
struct FrameTx {
    net: Arc<dyn NetDevice>,
}

impl TxToken for FrameTx {
    fn consume<R, F: FnOnce(&mut [u8]) -> R>(self, len: usize, f: F) -> R {
        // §10.4's TX half: the buffer smoltcp fills comes from the pool when a
        // slot can serve it and from a fresh allocation otherwise - the
        // fallback is counted as a miss rather than hidden.
        let mut frame = pool::take_tx(len);
        let result = f(&mut frame);
        // One count per outgoing frame built at the seam, taken *before* the
        // transmit's own success or failure: a full hardware queue drops the
        // frame here (the comment below), and Linux's `tx_packets` counts the
        // frames the stack handed the driver, which is what this column can
        // honestly mean. (§10.4's instrument; see `pool.rs`.)
        pool::record_tx(len);
        // A full hardware queue drops the frame here. TCP retransmits on its
        // own; a dropped datagram is the lossy-network behavior UDP promises.
        let _ = self.net.transmit(&frame);
        // The seam's TX recycle point: `transmit` copies into the driver's own
        // buffer, so this Vec's last use ended with that call and the slot
        // comes straight back.
        pool::put_tx(frame);
        result
    }
}
