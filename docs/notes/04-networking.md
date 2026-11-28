# §4 Phase 4: Networking Enhancements (Medium Priority)

Part of the split `docs/notes/` evidence library — routing for every `§N.M` pointer is in
[index.md](index.md). Section numbers are unchanged from the original `NOTES.md`.

## Phase 4: Networking Enhancements (Medium Priority)

### 4.1 AF_UNIX Domain Sockets — **ANSWERED** (SOCK_STREAM)

The path family is real: `src/net/unix.rs` carries `socket(AF_UNIX,
SOCK_STREAM)` through `bind` (which creates a genuine `S_IFSOCK` node in
ramfs, visible to `stat`/`ls -l`/`find`, and `open` on which answers
`ENXIO`), `listen` with a clamped backlog, `connect` by resolved path
(symlinks and mounts ride the normal resolution), `accept`/`accept4`,
`getsockname` echoing the bound path, `shutdown`, and the full data path -
a connected unix socket *is* a `pipe::DuplexEnd` half, so `read`/`write`/
`sendmsg`/`recvmsg`/`poll`/`epoll` all speak to it unchanged. The bind
table is keyed by `(fs_id, ino)` like locks and inotify watches, so
`unlink` of the name retires the binding (hooked in `unlinkat`) while the
listener itself survives - exactly how a daemon outlives its own stale
socket file. Permissions: bind needs write+search on the parent (the
mkdirat rule), connect needs `W_OK` on the node.

Deliberate divergences from Linux (each asserted in `t-unix`/
`t-unix-rustix`): ext4 refuses socket nodes (`EOPNOTSUPP` - `/run` is ramfs);
`mknod(S_IFSOCK)` still refuses, so only `bind` creates a socket name. What
used to head this list - "a connect to a bound-but-never-listened name is
`ECONNREFUSED` rather than Linux's implicit rendezvous" - was retired by
measurement in §4.1.10: Linux refuses it too, so the claim is now Linux's
answer and not this kernel's shape. `SOCK_DGRAM` unix sockets are
served whole-message (`t-unix-dgram`), and so is a `SOCK_SEQPACKET` *pair*;
a *named* `SOCK_SEQPACKET` connection kept no message boundary until item 78,
which now serves it as the same message pair a `socketpair` half is
(`t-unix-seqpacket`): a send is one message, a short read discards the rest of
that message, `MSG_PEEK`/`MSG_TRUNC` are the message family's answers, and
`SCM_RIGHTS` rides the message's own record.

**`SCM_RIGHTS` / `SCM_CREDENTIALS` / `SO_PEERCRED` are now answered** (see
`t-unix-scm`): a unix (or socketpair) `sendmsg` can hand live descriptors
across, `recvmsg` installs them into the reader's table (respecting
`RLIMIT_NOFILE`, and `MSG_CMSG_CLOEXEC`), `SO_PASSCRED` makes every read
carry an `SCM_CREDENTIALS`, and `getsockopt(SO_PEERCRED)` returns the peer's
pid/uid/gid - the identity a dbus broker authenticates on. The handover rides
the connection's `PipeState` beside the bytes it travels with, so a descriptor
never taken is closed when the queue drops, and the peer's credentials are
captured at `connect`/`accept`/`socketpair`. v1 divergences: on `SOCK_STREAM`
the kernel keeps one cmsg boundary per send rather than per skb, a sender's
`SCM_CREDENTIALS` opt-in is accepted but the kernel always fills the peer's
real ids (no impersonation), and `SO_PEERCRED`/`SO_PASSCRED` are the unix
`connect` path's - a `socketpair` carries descriptors but not credentials.

A *data-less* `sendmsg` used to be the one deadlock left in the family: the
record rode a byte boundary and there was no byte, so the read parked on a
descriptor it already had. `PipeEnd::scm_due` now lets the read see that the
front record is due before it decides to wait, and the read returns the record
with zero bytes rather than waiting for the stream to advance - which is the
one case where a `recvmsg` on a stream can answer 0 and not mean end-of-stream,
so a receiver that takes a short read has to look at its control buffer before
concluding the peer is gone. That is the price of the record, and the
alternative was a hang; `t-unix-scm` pins both the delivery and the
non-blocking second read that follows it. **Measured 2026-10-20, that
deadlock-avoidance is this kernel's and not Linux's for a *stream*:** a
zero-byte `sendmsg` that carried a descriptor answers `EAGAIN` on `recv`,
`recvfrom` **and** `recvmsg` on the host - every door - until a byte arrives
(`docs/notes/probes/probe_unix_peek6.c`, `probe_unix_peek7.c`), while the caller the
rule was written for - eudev's worker channel - is a **datagram** pair, whose
zero-byte message is a message a reader does reach. The `empty_handover` path
stays (a deadlock is worse), and §4.1.2 records the divergence rather than
claiming Linux's shape.

**A message may be zero bytes long, and receiving one may offer no room.** The
rule sounds like a corner and is not: eudev's worker channel is a
`socketpair(AF_LOCAL, SOCK_DGRAM|SOCK_CLOEXEC, 0, ...)` whose whole message is
zero bytes - `struct worker_message` has no members, so the worker's
`loop_write` is a zero-length `write(2)`, and the credentials that arrive with
it *are* the payload the manager looks its worker up by - and the manager's
`recvmsg` therefore offers an iovec whose length is zero. That shape answered
`EINVAL`, which left udevd's loop stuck on the failing read and every device on
the machine untagged (the board's `t-udev-worker` entry carries the whole
story). What the family now does is Linux's, measured one call at a time before
it was written: a `recv`/`recvfrom`/`recvmsg` with a zero-byte data buffer
**consumes** the front message and answers 0, still delivering
`SCM_CREDENTIALS` when the reader asked and there is room (`MSG_CTRUNC` when
there is not), and `MSG_TRUNC` when the message was longer than the buffer -
the message's own length is its boundary, not the caller's buffer. `read(2)` is
the exception, and it is a *file-level* one rather than a socket rule:
`vfs_read` short-circuits a zero-length count, so `read(fd, buf, 0)` touches
nothing at all while `recv(fd, buf, 0)` takes a message. `netlink` follows the
same rule (a `NETLINK_USERSOCK` socket that sent itself a message was the
measurement).

**And a `listen` backlog is one deeper than the number it names.** Linux's
admission test is `queue_len > backlog`, so `listen(fd, 0)` is a queue of one -
which this kernel read as "never admits" until eudev's control socket turned up
created with exactly `listen(uctrl->sock, 0)` (`udev-ctrl.c`), leaving `udevadm`
unable to reach the daemon at all. Measured on the host: backlogs 0..=3
admitted 1, 2, 3 and 4 connections before the next `connect` answered `EAGAIN`.
`t-unix` pins the depth and the room an `accept` returns; the divergence that
remains is the *unlistened* name, which is still `ECONNREFUSED`.

**And a *negative* backlog is `SOMAXCONN`, not a refusal.** `clamp_backlog` used
to answer `EINVAL` for one, which reads as the man page's rule and is not
Linux's: `__sys_listen` compares the argument to `SOMAXCONN` as an *unsigned*
int, so every negative value lands on the ceiling rather than being refused.
Measured on the host before the rule was written: `listen(fd, -1)` returns 0 for
`AF_UNIX` and `AF_INET` alike, and `ss -lx`/`ss -ltn` then report the backlog as
4096 - `net.core.somaxconn`, not the zero a "negative means a closed queue"
reading would leave. Nor is it a number anybody has to go looking for: `-1` is
what Rust's std passes on Linux from `UnixListener::bind` *and*
`TcpListener::bind`, so every Rust server and compositor asks for it on every
bind - and the `EINVAL` it got here is where niri stopped (§7.4). The rule lives
in one place, `net::unix::clamp_backlog`, which the IPv4 pool reads as well: that
arm had read `-1` as **zero**, a queue one deep, which is the same defect in the
other family's clothes. Pinned from both sides, `t-unix` and `t-tcp-listen`.

#### 4.1.1 The abstract namespace — **SERVED** (2026-10-13)

It used to answer `EINVAL`, and the reason was written down in the module
header: it "has no filesystem node, hence no part of this design that would hold
it, and **no target daemon reaches for it**". The last clause is what retired the
refusal: `xwayland-satellite` - which the image now carries, because `niri` is
installed - binds `@/tmp/.X11-unix/X0` and, refused, logs `error opening X11
sockets, disabling xwayland-satellite integration`. A refusal whose stated
reason has been measured false is a wrong shape, and the wrong shape is the work
(`docs/uapi/` §5's list).

**The rules were measured before they were written**
(`docs/notes/probes/probe_unix_abstract.c`, run on the host; three of the numbers are
ones a guess gets wrong):

| call | Linux |
|---|---|
| `bind` an explicit abstract name | 0 |
| `bind` it again | `EADDRINUSE` |
| — but from a **datagram** socket on a *stream* socket's name | 0 — the key is the name **and the socket type** |
| `getsockname` | family, the leading NUL, the name; `addrlen` = `3 + name.len()` |
| `listen`/`connect`/`accept` | all served |
| `connect` to a name nobody bound (stream *and* datagram) | `ECONNREFUSED` (111, not `ENOENT`) |
| a datagram `sendto` to a name nobody bound | `ECONNREFUSED` (111) |
| `addrlen` of just the family (`bind`) | 0 — **auto-binds**: `getsockname` answers a five-hex-character abstract name |
| the same `addrlen` for `connect`/`sendto` | `EINVAL` (Linux's `unix_mkname` refuses `len <= offsetof(sun_path)`) |
| a name with an interior NUL | 0 — the abstract name is length-delimited, not NUL-terminated |
| a name that is only the NUL (`addrlen == 3`) | 0 — a name of zero bytes is a name |

**What landed**: `UnixAddr` in `src/net/unix.rs` is the two namespaces as one
type - a path resolves to the node the table keys on, an abstract name is bytes
and nothing else - and the registry carries a second map, `by_name`, keyed on
`(name, socket_type)` because Linux is. The lifetime is the descriptor's:
nothing can `unlink` an abstract name, so the last close is what releases it
(the same `Drop` that retires a path's table key). One handshake serves both,
which is why `connect` was split into "find the listener" (by node, by name) and
`connect_to`. `bind`'s `addrlen == 2` generates a name, in Linux's *shape* rather
than its value; `sendto`/`sendmsg` carry an address rather than a path, so the
sender's abstract name reaches the receiver's `recvfrom`; and the reader's lower
bound moved from `3` to `2`, which is the gate that made the autobind case
unreachable at first (it was written for the old parser's "family + one NUL").

**One narrow rule stays named**: a *path* is still a `String`, so the path half
refuses non-UTF-8 (the abstract half does not - its name is bytes). The other
rule this section used to carry - "a path with bytes *after* its terminator is
`EINVAL` here where Linux ignores them" - is **gone** (§4.1.5): the `EINVAL`
was a refusal of a name Linux accepts, and the bytes are the caller's storage.

**Pinned by `t-unix`**, whose old claim said the opposite: the program asserted
"the abstract namespace answers `EINVAL`" (with a host branch naming Linux's
service), and now makes thirteen claims - each measured on the host first, and
all thirteen green on the machine. The counterfactual is the old kernel's answer
and the old claim: the program cannot pass against a kernel that refuses the
namespace.

**What it bought, measured**: `niri` on the same image now logs
`INFO niri: listening on X11 socket: :0` and no abstract-socket warning at all,
where before it logged `WARN niri::utils::xwayland::satellite: error opening X11
sockets, disabling xwayland-satellite integration: error binding to abstract
socket … Invalid argument`. The renderer warnings beside it are a different gap
(§7.4's Mesa chain) and are untouched.

#### 4.1.2 `MSG_PEEK` and `MSG_TRUNC` on the receive doors — **SERVED** (2026-10-20)

Both flags used to answer `EOPNOTSUPP` on every unix receive door, and the module's own comment
carried the reason: a pipe could not look at its front without taking it. The flags are what a
supervisor composes with - peek to see whether a whole message has arrived, `MSG_TRUNC` to learn
a datagram's length without room for it - and the reasons turned out to be two different
contracts, measured whole on a current host first (`probe_unix_peek.c/probe_unix_peek2.c/probe_unix_peek3.c/probe_unix_peek4.c/probe_unix_peek5.c/probe_unix_peek6.c/probe_unix_peek7.c`,
Linux 7.2.x, `mpos` working tree):

* **a stream peek copies and takes nothing.** Four bytes of ten answer 4, fill the caller's
  buffer with `abcd`, and the next read still returns all ten; the look is repeatable, a
  zero-length look answers 0 at once, and a look at end-of-stream answers 0.
* **a stream's `MSG_TRUNC` is not a datagram's.** A four-byte read with the flag answers 4,
  copies the four bytes and consumes them - byte for byte the read without it. (The TCP receive
  path is the count-only rule, which is why the two families cannot share an arm.)
* **a datagram peek is a full copy of the front**, and under `MSG_TRUNC` the return is the
  message's own length while the copy stays short; `recvmsg` reports the cut in `msg_flags`
  whether or not the flag was asked for. A zero-length peek leaves the message, a zero-length
  **non-peek** receive consumes it, and a peek names the sender like any other receive.
* **`SCM_RIGHTS` survives a peek.** Linux installs the descriptors a peeked send carried and
  leaves the record queued, so the read that consumes its bytes installs a second set and both
  stay live. A zero-byte handover is the exception: `recv`/`recvfrom` answer `EAGAIN` until a
  byte arrives (`probe_unix_peek6.c`), while the kernel's existing `empty_handover` path makes
  `recvmsg` receive it - a deliberate trade against the deadlock that shape once caused, and
  now a named divergence (`docs/uapi/` §5.2).

The landing keeps the look at the bottom of the family rather than in the syscall layer:
`PipeEnd::peek_once` copies the ring's front without moving the cursor, `PipeEnd::peek_scm`
clones the front handover (so a peek's installed descriptors share the queued files'
descriptions, Linux's `get_file` shape), and `DuplexEnd` forwards both. `UnixSock::peek_dgram`
clones the front `Dgram` and leaves the queue alone; `take_dgram`/`peek_dgram` answer a
`RecvDgram` that carries the message's whole length, which is what `MSG_TRUNC` reports. The
receive arms route the two flags and nothing else: the stream arms deliberately ignore
`MSG_TRUNC`, because on this family it changes nothing.

**Pin**: `t-unix-peek`, 63 claims, green on a current host first and all 63 green on both
machines - stream, datagram and seqpacket, both `MSG_TRUNC` shapes on each, `recvmsg`'s
`msg_flags`, an abstract sender name, and the handover a peek installs twice. The counterfactual
(the four peek refusals restored) is x86_64 `pass=191 fail=1`, only `t-unix-peek` red, 18 of its
63 claims by name. Gate: x86_64 `pass=192 fail=0`, `mpos-kunit 32 passed, 0 failed`, exit 33;
aarch64 `pass=191 fail=0`, `mpos-kunit 32 passed, 0 failed`, reaching `=== END`. Host suite 584
(two new `vfs::pipe` tests), `xtask` 123; fmt/clippy clean on the touched files and the depgraph
ratchet unchanged. Named rather than served: `NETLINK`/`AF_PACKET`/vsock peeks, the vsock
`recvmsg`'s first-segment chain, and the zero-byte stream handover above.

#### 4.1.3 A named `SOCK_SEQPACKET` connection keeps its messages — **SERVED** (2026-10-21)

The one divergence left in the family until item 78: a listener at a path (or an abstract name)
handed `accept` a `DuplexEnd` byte channel, so the connection the family calls "message
boundaries over a stream" carried a byte stream. A `socketpair(AF_UNIX, SOCK_SEQPACKET, ...)`
half was already a message queue; a *named* one was not, and the two shapes disagreed about the
same type name.

Measured whole on a current host first (`probe_unix_seqpacket.c/probe_unix_seqpacket2.c/probe_unix_seqpacket3.c`, Linux 7.2.11,
over abstract and path names):

| The call | Linux 7.2.11 |
|---|---|
| `write` 3 then 5, `read` 64 twice | 3 then 5 - one send is one message |
| `sendmsg` iovec 4+4+2, `read` 32 | 10, one message |
| ten-byte message through a four-byte `read` | 4, the rest of that message discarded; next read `EAGAIN` |
| `recvmsg(MSG_TRUNC, iov 4)` | 10, `msg_flags` `MSG_TRUNC`, consumed |
| `recvmsg(MSG_PEEK, iov 16)` | 10, message left; the read after is the same ten |
| zero-length send, `read` 8 | 0 - a zero-length message, consumed by that read |
| `read(fd, buf, 0)` | 0, the front message left where it was |
| `recvfrom`/`recvmsg` with a zero-length room | 0, `MSG_TRUNC` for `recvmsg`, message **consumed** |
| `sendmsg` with `SCM_RIGHTS` | the receive installs the descriptor; a peek installs its own set and the take installs a second, distinct one |
| zero-length message with `SCM_RIGHTS` | 0 and the descriptor is installed, message consumed |
| stream dialing a seqpacket path name (and the reverse) | `EPROTOTYPE` (91); an abstract name misses its type-keyed lookup and answers `ECONNREFUSED` |

The landing keeps the existing message machinery rather than adding a second one: the listener's
queue now holds a `Pending` that is either a `DuplexEnd` server half (stream) or a server
`UnixSock` already paired with the connector's (seqpacket), `connect_messages` mints and wires
that pair outside the listener's critical section (dropping an unqueued socket under the lock
would re-enter the registry's), and `accept` hands the queued socket straight out. Both ends then
carry messages through the same `recvq`/`push_dgram` a `socketpair` half uses. The type refusal
is `EPROTOTYPE` for a path name, which needed a new `ConnectRefused` arm and errno constant.

Three details the measurement forced, each in the doors rather than in the family: `read(2)`
with a zero-length buffer is a no-op (it used to take a message and answer 0, which consumed a
zero-length message and, on a nonblocking empty queue, answered `EAGAIN` where Linux answers 0);
`Dgram` now carries the message's `SCM_RIGHTS` descriptors, so `sendmsg` on a message socket
collects them and `recvmsg` installs them (a peek clones the `Arc` list, so the record stays
complete) - without that, moving the connection off `DuplexEnd` would have silently dropped the
descriptor handover udev's own control socket can use; and `recvfrom` drops them, because it has
no control buffer to install them into.

**Pin**: `t-unix-seqpacket`, 58 claims, green on a current host first. `t-unix-dgram`'s
"a named SOCK_SEQPACKET socket is served as a stream" claim became "…listens", which is what it
was ever measuring. Gate: x86_64 `pass=193 fail=0`; aarch64 `pass=192 fail=0`; `mpos-kunit` 32/0
on both. Named at landing and served by item 79: `sendto` with a destination on an
already-connected seqpacket socket answered `EISCONN` where Linux sends it to the peer.

#### 4.1.4 A send's destination is the socket type's rule — **SERVED** (2026-10-21)

Item 78's named residual was two rules wearing one sentence. Both message families answered
`EISCONN` when a connected socket's send named a destination; Linux decides by the type, and a
connected *datagram* socket does the opposite of a connected seqpacket one. Measured on a
current host first (`probe_unix_sendto_connected.c/probe_unix_sendto_connected2.c`,
`probe_unix_sendto_family_only.c`, `probe_unix_sendto_long_name.c`,
`probe_unix_sendto_wrongtype.c`, `probe_unix_sendto_huge_name.c`, Linux 7.2.11):

| The send | Linux 7.2.11 |
|---|---|
| seqpacket, connected, the listener's own name | sent to the peer, boundary kept |
| seqpacket, connected, a different live socket's name | sent to the peer; that socket gets nothing |
| seqpacket, connected, a dead path / dead abstract name | sent to the peer - the name is not resolved |
| seqpacket, connected, a stream listener's name | sent to the peer - the name is not validated |
| seqpacket, connected, a family-only `sockaddr_un` | sent to the peer (`EINVAL` for a datagram sender) |
| seqpacket, connected, `addrlen` 110 or 128 | sent to the peer; > 128 is `EINVAL`, a bad pointer `EFAULT` |
| seqpacket, unconnected or listening, any name | `ENOTCONN` (107) - served by item 81; the name is not looked at, and a NULL name pointer with a length is still "no name" |
| seqpacket, unconnected or listening, `sendto` `addrlen` 129 / a bad pointer | `EINVAL` (22) / `EFAULT` (14) - the syscall layer's copy still runs |
| seqpacket, unconnected or listening, `sendmsg` any name | `ENOTCONN`; 129 bytes is not `EINVAL`, a bad iovec base is not `EFAULT` |
| dgram, connected, a different live socket's name | that socket receives; the pinned peer does not |
| dgram, connected, a dead path | `ENOENT` (2) |
| dgram, connected, a dead abstract name / a regular file | `ECONNREFUSED` (111) |
| dgram, connected, a live stream listener's name | `EPROTOTYPE` (91) - served by item 80 (a *path*; abstract names of another type stay `ECONNREFUSED`) |
| dgram, connected, a family-only `sockaddr_un` | `EINVAL` (22) |
| stream pair, any name | `EISCONN` (106), unchanged |

Served by `UnixSock::ignores_send_address` (connected sequenced-packet only), a
`copy_send_address` that performs the syscall layer's bounds and readability check without
interpreting the bytes, and `send_dgram` resolving a datagram's name whether or not it is
connected. **Pins**: `t-unix-seqpacket` 58 -> 66 claims (the three ignored destinations, each
read back whole, the `EINVAL` a 129-byte address still earns, plus the empty queue);
`t-unix-dgram` gains six and loses its `EISCONN` divergence claim. Gate: x86_64 `pass=193
fail=0`; aarch64 `pass=192 fail=0`; `mpos-kunit` 32/0 on both. Counterfactual (the old rule
restored): `t-unix-dgram`'s first named-send claim is red with `EISCONN` (106), and the following
blocking read parks for a message that was never sent, so the arm was stopped rather than counted.
Served since: item 80 made a *path* naming another socket type `EPROTOTYPE` while an abstract
name of another type stays `ECONNREFUSED`, and item 81 made the no-peer seqpacket rows
`ENOTCONN`, with `sendto`'s 129-byte `EINVAL` and `sendmsg`'s import-only validation pinned
separately (`t-unix-dgram` 49 -> 57, `t-unix-seqpacket` 69 -> 88 host-run claims).

#### 4.1.5 A path's bytes after its terminator are the caller's storage — **SERVED** (2026-10-22)

§4.1.1's last named divergence, and the one shape a socket library gets wrong by
refusing rather than by omitting. Linux's `unix_mkname` is `strnlen(sun_path, len)`
over the caller's `addrlen`: a path **ends** at the first NUL, and whatever the
caller left behind it is storage, not part of the name. This kernel answered
`EINVAL` - an error for a name Linux serves, which is the wrong shape a caller
cannot fall back from (AGENTS.md §3).

**Measured whole on a current host first** (`docs/notes/probes/probe_unix_path_tail.c`,
Linux 7.2.11), one fresh name per scenario:

| The address | Linux 7.2.11 |
|---|---|
| `"abc"` + NUL + `"XYZ"`, `addrlen` covers all 7 | `bind` 0; `getsockname` answers `family + "abc" + NUL`, `addrlen` 6 |
| `"abc2"` + NUL + a zero tail, `addrlen` 12 | `bind` 0; `getsockname` `family + "abc2" + NUL`, `addrlen` 7 |
| `"abc3"`, no NUL, `addrlen` exactly its 4 bytes | `bind` 0; `getsockname` `family + "abc3" + NUL`, `addrlen` 7 |
| a 107-byte name with no NUL, `addrlen` 2+107 | `bind` 0; `addrlen` answered 110 |
| the whole 108-byte field non-NUL, `addrlen` 2+108 | `bind` 0; `addrlen` answered **111** - one past the field |
| `addrlen` 2+109 (past the struct) | `EINVAL` |
| `connect` to `"abc"` after `"abc\0XYZ"` was bound | `ECONNREFUSED` - the *name* is the prefix, and nothing listened |
| a datagram `sendto` naming `"abc\0tail"` | `ECONNREFUSED`, the same key |
| abstract `"\0abc\0XYZ"`, `addrlen` 8 | 0, and `getsockname` echoes **all eight** name bytes - the abstract half is length-delimited, so its NULs *are* the name |

**The rule that fell out is one deletion**: a path is `sun_path` up to its first
NUL (or the whole field when there is none), and nothing after it is looked at.
The interior-NUL check in `sockaddr_un_addr` was the only thing standing between
the parser and that rule; `UnixAddr::Path` already stores the prefix,
`sockaddr_un_bytes` already writes the prefix plus its own terminator, and
`bind_path` already keys the table on the resolved *node* - so the node, the
`EADDRINUSE` arbitration, the `getsockname` echo and the connect all followed
without a second change. What the deletion did *not* move is the parser's own
bound: an `addrlen` past the struct is still `EINVAL`, and it is pinned as its
own claim.

**Pinned by `t-unix`**, 74 → 80 claims: the tail bind, its short echo, the node
being the prefix's (and *not* `…sockXYZ`), a second bind of the bare prefix
answering `EADDRINUSE`, the listener accepting a connection spelled with the same
trailing bytes, and the 108-byte field's whole-field echo with its 111-byte
`addrlen`. The last one is what a host run is for: a first draft claimed the
reported terminator was *written*, and Linux writes only `min(len, ulen)` bytes
while still reporting 111 - so the echoed bytes are the field and only the count
is one longer. Every claim green on a current host first (`MPOS_ON_HOST=1`, 80 of
80), and the same 80 `ok:` lines on both machines.

**What stays named** is the one thing this item did not touch: the path half is
still a `String`, so a path that is not UTF-8 is refused here where Linux takes
any bytes. That is a type change (`UnixAddr::Path(Vec<u8>)` and every path door
under it), not a rule, and §4.1.1 names it beside the parser.

#### 4.1.6 A socket's address is three answers, and `getpeername` is the connect's record — **SERVED** (2026-10-22)

`getsockname`/`getpeername` answered one thing for every socket that had no
name - `AF_UNIX` plus an empty path, three bytes - and that single answer was
wrong in three different directions. Linux keeps the *address* on the socket
(`unix_sk(sk)->addr`) and the *peer's address* on the socket too (`unix_peer`),
and both outlive the things this kernel was reading them from.

**Measured whole on a current host first** (`probe_unix_unnamed.c`,
`probe_unix_names{,2}.c`, `probe_unix_accepted_name.c`, `probe_unix_bind_after.c`,
`probe_unix_from.c`, `probe_unix_noname_bytes.c`, Linux 7.2.11):

| The question | Linux 7.2.11 |
|---|---|
| `getsockname` on a fresh socket, any type | 0, `addrlen` **2** - the bare family, no path byte written |
| `getsockname` on a `socketpair` end | 0, `addrlen` 2 - the same |
| `getsockname` after `bind` of the empty path (`addrlen` 3) | 0, `addrlen` **3** - family + the NUL, which is a *name* of zero bytes |
| `getsockname` after `bind` of an `addrlen`-2 autobind | 0, `addrlen` 8 - family + NUL + five hex characters |
| `getpeername` on an unconnected socket, bound or not, listening or not | `ENOTCONN` (107) |
| `getpeername` on a connected **client** | the *listener's* bound path |
| `getpeername` on an **accepted** end | `addrlen` 2 - the client bound nothing |
| `getsockname` on an **accepted** end | the *listener's* bound path - inherited |
| `bind` on an accepted end | `EINVAL` (22) - it already answers a name |
| `bind` on the connected client end | 0 - it answers the unnamed address |
| `getsockname` after the name's node is `unlink`ed | still the bound path, on the listener and both connected ends |
| `getpeername` after the peer is closed | still the name the connect dialled |
| a datagram `sendto` with a name | does **not** move the socket's peer; only `connect` does |
| `recvfrom` from an unbound sender | `addrlen` **0**, and not one byte of the caller's storage touched |
| `recvfrom` from a sender bound to the empty path | `addrlen` 3 - the family and its NUL |

**The fix is two facts instead of one flag.** `UnixState` gains `local` - the
address `getsockname` answers, written by `bind` (path, abstract or autobind)
and by `accept` (the listener's) - and `peer_name`, written by `connect` from
the listener's `local` and never read off the peer. `is_bound` becomes "does
this socket answer a name" rather than "did `bind` run", which is what makes an
accepted end refuse a second bind while its client end accepts one; the two
questions were the same flag before and no measured shape agreed with that.
`write_addr` answers the nameless case with `write_no_name` (the bare family,
two bytes), and a delivery from a sender with no name takes its own door,
`write_no_source` (`addrlen` zero, nothing written) - three answers where there
was one, each measured.

**Pinned by `t-unix`** 80 → 90 claims: the unbound socket's two bytes and its
untouched storage, the empty path's three, the accepted end inheriting the
listener's name, the `EINVAL` that inheritance earns, the client end's bare
family and the bind it is therefore allowed, and `getpeername` naming the
dialled listener. `t-unix-dgram`'s unnamed-sender claim moved from "three bytes
of empty name" to "`addrlen` zero, storage untouched" - the shape it had been
asserting was this kernel's, not Linux's. `t-unix-rustix`'s `getpeername` claim
follows the same rule. All green on a current host first, and `ok:` for `ok:`
identical on both machines.

**Counterfactual** (the three accessors put back to the old flag, every pin
kept): `pass=191 fail=2`, five claims red by name - `t-unix`'s
`the accepted end's own name is the listener's`, `so a bind on the accepted end
is EINVAL`, `and its own bind is served` and `and the peer is the name the
connect dialled`, and `t-unix-rustix`'s `getpeername on the connected end names
the listener`.

**What stays named**: the address of a socket that travels through
`SCM_RIGHTS` was not measured here, so nothing is claimed about it -
`t-unix-scm` pins the descriptor's credentials and not its name.

#### 4.1.7 A second `connect` moves a datagram's peer, and the name is resolved before it is refused — **SERVED** (2026-10-22)

`connect` on a unix socket answered `EISCONN` whenever the socket already had a
peer, whatever its type. Linux decides by type, and asks the *name's* question
first: a datagram socket may connect as often as it likes and each connect moves
its peer, while a stream socket's second connect is `EISCONN` - after the name
has resolved.

**Measured whole on a current host first**
(`probe_unix_reconnect.c/probe_unix_reconnect2.c/probe_unix_reconnect3.c/probe_unix_reconnect4.c/probe_unix_reconnect5.c`,
`probe_unix_dgram_connect.c`, `probe_unix_selfconnect.c`,
`probe_unix_connect_order{,2}.c`, Linux 7.2.11):

| The connect | Linux 7.2.11 |
|---|---|
| a **datagram** socket's second connect, to another live name | 0, and `getpeername` reads the new one; a message sent afterwards reaches the new peer only |
| the same, back to the first name | 0, peer moves again |
| the same, to a dead name / a wrong-type name / a family-only address | `ENOENT` / `EPROTOTYPE` / `EINVAL` - and the **previous peer stays** |
| a **stream** socket's second connect, to a live name | `EISCONN` (106) |
| the same, to a dead name | `ENOENT` (2) - the name is resolved first |
| the same, to an unheld abstract name | `ECONNREFUSED` (111) |
| the same, to a family-only address / `addrlen` past the struct | `EINVAL` (22) |
| a **sequenced-packet** socket's second connect | `EISCONN`, with the same name-first order |
| a **listening** socket's own connect | `EINVAL` (22) |
| a *bound but not listening* socket's own connect | `ECONNREFUSED` (111) |
| a bound datagram socket's own connect | `ECONNREFUSED` (111) |
| a socket's connect to a *regular file* (mode 0666) | `ECONNREFUSED` - the node is not a socket |
| the same file at mode 0000 | `EACCES` - the permission is asked before the kind |

**The fix is the order and one type test.** `connect_path` resolves the node and
asks its permission before anything else (it already did), then gates `EISCONN`
on the socket being a **stream** rather than on "has a peer", so a datagram's
reconnect reaches `connect_to`'s datagram arm and moves `dgram_peer` and
`peer_name`. `connect_named` looks the name up first for the same reason. A
refused connect never reaches the arm that writes the peer, so the previous one
survives - which is the measured shape and not an accident of ordering.

**Pinned by `t-unix-dgram`** 57 → 60 claims: the second connect succeeding and
moving the peer, `getpeername` naming the dialled socket, and a refused
reconnect leaving the previous peer in place. `t-unix` gains the order claim on
the stream side (90 → 91): a connected socket naming a dead path hears `ENOENT`,
not `EISCONN`. The `t-unix-dgram` module header's divergence list loses its
first entry, because there is no divergence left to name. All green on a
current host first, and `ok:` for `ok:` identical on both machines.

**Counterfactual** (the old `EISCONN`-first rule for both types, every pin
kept): `pass=192 fail=1`, and the one red claim is `t-unix-dgram`'s
`a datagram socket connects a second time, and its peer moves (got Socket is
connected (os error 106))`.

#### 4.1.8 `listen` is the named call, and a connected socket is not a listener — **SERVED** (2026-10-22)

`listen` accepted anything that was not a datagram socket: a fresh, unbound
stream socket opened an accept queue nothing could ever reach. Linux's
`unix_listen` asks the socket's **address** first and answers `EINVAL` when
there is none, and asks its **state** as well, so a connected socket and an
accepted end are refused too.

**Measured whole on a current host first** (`probe_unix_listen.c`,
`probe_unix_listen2.c`, Linux 7.2.11):

| The call | Linux 7.2.11 |
|---|---|
| `listen` on a fresh, unbound `SOCK_STREAM` socket | `EINVAL` (22) |
| `listen` on a fresh, unbound `SOCK_SEQPACKET` socket | `EINVAL` (22) |
| `listen` on a bound stream socket | 0 |
| `listen` on an **abstract**-bound stream socket | 0 - the rule is the address, not the filesystem |
| `listen` again | 0 - it only replaces the backlog |
| `listen` with a negative backlog / with 0 | 0 |
| `listen` on a **connected** stream socket | `EINVAL` |
| `listen` on an **accepted** end | `EINVAL` |
| `listen` on a datagram socket, bound or not | `EOPNOTSUPP` (95) |

**The fix is two refusals in `net::unix::listen`**: a socket with no address
(`local_addr().is_none()`) is `EINVAL`, and so is one with a channel
(`end_of().is_some()`). The datagram refusal was already there and already
Linux's number; it is now pinned bound and unbound rather than only unbound.

**Pinned by `t-unix`** 91 → 96 claims: the two unbound refusals, the datagram
one, an abstract-bound socket listening (the address and not the path), and a
second `listen` succeeding on a bound socket.

**Counterfactual** (both new refusals removed, every pin kept): `pass=192
fail=1`, and the red claims are `listen on an unbound stream socket is EINVAL`
and `listen on an unbound seqpacket socket is EINVAL`.

#### 4.1.9 `shutdown` is a flag on the socket, not a handshake with a peer — **SERVED** (2026-10-22)

`shutdown` on a unix socket answered `ENOTCONN` when there was no channel. Linux's
`unix_shutdown` never asks: it sets a flag on the socket and returns 0, so an
unconnected stream socket, a listener and a datagram socket all succeed, and the
only thing refused is the `how` word.

**Measured whole on a current host first** (`probe_unix_shutdown.c`,
Linux 7.2.11):

| The call | Linux 7.2.11 |
|---|---|
| `shutdown` on an unconnected `SOCK_STREAM`, `SHUT_RD`/`SHUT_WR`/`SHUT_RDWR` | 0 for all three |
| the same on a **listening** socket | 0 |
| the same on an **unconnected datagram** socket | 0 |
| the same on a connected stream / datagram / sequenced-packet socket | 0 |
| `how` = 3, and `how` = -1 | `EINVAL` (22) |
| a second `shutdown` of the same half | 0 |
| the peer's read after all three directions | end of stream |

**The fix is the removal of one `ENOTCONN` arm.** The handler closes the channel
when the socket has one and reports success either way; the `how` bound
(`how > SHUT_RDWR` → `EINVAL`) was already there and is what the negative case
needs as well, because the argument arrives as an unsigned word.

**Pinned by `t-unix`** 96 → 99 claims: the unconnected stream, the datagram
socket, and the two out-of-range `how` words through the raw door (the word is
what the claim is about, and `rustix`'s enum cannot spell 3 or -1).

**Counterfactual** (the `ENOTCONN` arm restored, every pin kept): `pass=192
fail=1`, and the two red claims are `shutdown on an unconnected stream socket
answers 0` and `shutdown on a datagram socket answers 0`.

#### 4.1.10 The "implicit rendezvous" was never Linux's shape — **CORRECTED** (2026-10-22)

This module's header carried a divergence since the family was written: "a bound
*stream* socket that was never `listen`ed answers `ECONNREFUSED`; Linux's
implicit rendezvous at a socket nobody listened on is state this kernel declines
to model". It was a *record*, not a measurement, and it made a correct answer
look like a gap - `t-unix-rustix` asserted it as "(divergence: Linux joins)" and
`t-unix` accepted either answer under `MPOS_ON_HOST`.

**Measured on a current host first** (`probe_unix_unlistened.c/probe_unix_unlistened2.c`,
Linux 7.2.11):

| The call | Linux 7.2.11 |
|---|---|
| `SO_ACCEPTCONN` on a bound, never-`listen`ed stream socket | 0 |
| `connect` to it | `ECONNREFUSED` (111) |
| the same name after `listen(fd, 4)` runs | connects (0) |
| `connect` to a bound, never-`listen`ed **sequenced-packet** socket | `ECONNREFUSED` (111) |
| `connect` to a bound **datagram** socket | 0 - a datagram needs no `listen` |

So both machines already agreed; what was wrong was the record. `t-unix`'s claim
loses its `host_run()` escape and asserts the refusal on every machine,
`t-unix-rustix`'s claim loses the "(divergence: Linux joins)" text, and the
module header and §4.1's divergence list drop the entry.

**Pinned by the same claims, tightened**: `t-unix`'s unlistened-connect claim and
`t-unix-rustix`'s are now exact on both machines rather than forgiving on one.

**What this is worth recording as**: the trap `AGENTS.md` §5 names - "a recorded
measurement is about the machine that made it" - in its other direction. A
*claim* that was never measured became a permanent-looking refusal, and two
tests were built to accept it. The tell was the claim naming no probe, no
register and no run.

#### 4.1.11 `accept`'s `addr` is the connector's name, not the listener's — **SERVED** (2026-10-22)

`accept` wrote the **listener's** bound path into the caller's address buffer.
Linux writes the **connector's** name there: it is the answer to "who just
connected", and a server that reads its own address back concludes every client
is itself.

**Measured whole on a current host first** (`probe_unix_accept3.c`,
`probe_unix_accept{,2}.c`, Linux 7.2.11):

| The call | Linux 7.2.11 |
|---|---|
| `accept` with an **unbound** client | `addrlen` **2** - the bare family, no path byte written |
| `accept` with a client that bound a path | that path and its own length - the *client's* name, never the listener's |
| `accept` with a 4-byte room | `addrlen` is the *needed* length and four bytes are copied |
| `accept` with a NULL `addr` and a non-NULL `addrlen` | succeeds, and `addrlen` is left alone |
| `accept` with a non-NULL `addr` and a NULL `addrlen` | `EFAULT` (14) |
| `accept4` with an unknown flag bit | `EINVAL` (22), before anything else |

**The fix is one write-back and one field on the queue.** `Pending::Stream`
carries the connector's address beside the listener's (the connector's `local`
at the moment of the handshake), `with_state_connect` records it as the accepted
socket's `peer_name`, and `accept`'s write-back reads that instead of the
listener's own name. The nameless case then falls out of `write_addr`'s
`write_no_name`, which is the same bare-family answer `getsockname` gives - so
`accept` and `getpeername` on the accepted end now agree, as they do on Linux.

**The two pointers are asked about separately**, which is Linux's shape and was
measured in the same session (`probe_unix_accept4.c`,
`probe_unix_accept5.c`): a NULL `addr` is "I do not want the name" and the call
serves it, leaving `addrlen` exactly as the caller left it (a seeded 12345 comes
back 12345), while a NULL `addrlen` beside a real `addr` is `EFAULT` (14). The
old condition skipped both silently, so a call Linux refuses was served.

**Pinned by `t-unix`** 99 → 106 claims: the unbound client's two bytes, a
client that bound its own name being reported as itself rather than as the
listener, the NULL-`addr` shape served with `addrlen` untouched, and the
NULL-`addrlen` shape refused.

**Two counterfactuals**, one per half, each with every pin kept: the write-back
put back to the listener's name is `pass=192 fail=1` with both address claims
red (`accept of an unbound client writes the bare family`,
`accept writes the client's name, not the listener's`); the old
`addr_ptr != 0 && len_ptr != 0` condition restored is `pass=192 fail=1` with
`accept with a real addr and a NULL addrlen is EFAULT` red.

#### 4.1.12 A peer's close is a hang-up, not silence — **SERVED** (2026-10-21)

OpenRC's `udev-settle` service is the boot this cost. `udevadm settle` sends
udevd a control ping over a connected `AF_UNIX` `SOCK_SEQPACKET` socket and then
`poll`s that connection for a readable event, with the settle timeout as its
patience. udevd accepts the ping, handles it and closes its end - and on Linux
that close is `POLLIN|POLLHUP` on the client's descriptor, so `ctrl_send`
returns at once. This kernel's `UnixSock` never reported a hang-up at all:
`poll_hup` was the trait's `false`, and a connected **seqpacket** end's
readiness looked only at its receive queue, so the close was indistinguishable
from an empty queue. The client sat out settle's whole **120-second** default,
and the boot line `* Waiting for uevents to be processed ...` owned the delay.

**Measured whole on a current host first** (`docs/notes/probes/probe_unix_close.c`
and `probe_seq_send_close.c`, Linux 7.2.11). Every connected shape -
`socketpair` or named listener,
`SOCK_STREAM` or `SOCK_SEQPACKET` - answers a peer's close the same way:

| After the peer closes | Linux 7.2.11 |
|---|---|
| `poll(POLLIN)` | `POLLIN\|POLLHUP` (`0x011`) |
| `epoll_wait` with `EPOLLIN` | `EPOLLIN\|EPOLLHUP` (`0x11`) |
| `recv` | 0 |
| `send` (seqpacket) | `EPIPE` (32) |

The contrast is the **datagram** socket, whose dead peer is not an end of
stream (`probe_dgram_close.c`): `poll(POLLIN|POLLOUT)` reports
`POLLOUT` alone (`0x004`), a receive is `EAGAIN` and a send is
`ECONNREFUSED` (111) - the peer can be replaced by another `connect`, so a
hang-up there would be a lie.

**Measured in the guest before the fix** (`unixcloseprobe.c`):

```
socketpair seqpacket, peer closed  poll=0 revents=0x000 epoll=0 events=0x00000000 recv=-1 errno=11
socketpair stream, peer closed     poll=1 revents=0x011 epoll=1 events=0x00000051 recv=0 errno=0
named seqpacket, server closed     poll=0 revents=0x000 epoll=0 events=0x00000000 recv=-1 errno=11
named stream, server closed        poll=1 revents=0x001 epoll=1 events=0x00000041 recv=0 errno=0
```

Both seqpacket shapes answered nothing at all, and the named stream answered
readable but not hung up where its `socketpair` twin answered `0x011` - the
named end is a `UnixSock` wrapper around a `DuplexEnd`, and the wrapper's
`poll_hup` was the trait default while the pair's fd names the end directly.
(The extra `EPOLLRDNORM` bit in the guest's masks predates this item and is not
pinned here.)

**The fix is the end-of-stream the message shape was missing.** A connected
seqpacket socket already keeps a weak reference to its peer (`dgram_peer`); a
failed upgrade is now `message_peer_gone`, and that one predicate drives every
answer:

- `take_dgram`/`peek_dgram` drain the queue **first**, then answer `Ok(None)` -
  Linux keeps delivering messages a dead peer sent before it died, and only the
  read after them is end-of-file (`read_at` renders it as 0);
- `wait_for_dgram`'s condition includes the gone peer, so a parked reader is not
  put straight back to sleep after the wake;
- `poll_ready` reports readable when the queue is non-empty **or** the peer is
  gone (a `MSG_DONTWAIT` receive consults it before the take);
- `poll_hup` answers the same predicate; for a stream it forwards to the wrapped
  `DuplexEnd`, which is the named-end half the pair already had.

`Drop` takes the peer's `read_waiters` under the same critical section that
clears the slot and wakes them after every borrow is released: the weak
reference is how a peer *learns* of the close, but nothing would make it look.

**Pinned by `t-unix-close`** (new, default group, both machines), 19 claims:
the queued message surviving the close, the 0 after it, the `poll`/`epoll`
shapes above, the same for a `socketpair` end and a named stream, the two
**wakes** (a forked child closes 100 ms into a five-second wait, so an answer at
the deadline fails the claim), and the datagram contrast. Green on a current
host first (19/19); in the guest the wake measures **99 ms** for `poll` and
**97 ms** for `epoll_wait`.

**The counterfactual** (the four predicates put back: no gone peer in the take,
peek, wait or readiness, and `poll_hup` false) is **7 of 19 red** by name - the
read after the close, the seqpacket `poll` and `epoll` shapes, both wakes at
their deadlines (`4997 ms`, `5000 ms`), the pair's own `poll` and receive, and
the named stream's missing `POLLHUP`. The datagram contrast and every message-
ordering claim stayed green, which is what makes the seven the fix's own.

**Gate**: x86_64 stage 1 1073 tests / 0 failed; stage 2 196 programs,
`pass=196 fail=0`; `mpos-kunit 32 passed, 0 failed`.

**The boot after it**: the same image prints
`* Waiting for uevents to be processed ... [ ok ]` and reaches `mpos login:`
**3.7 s** after QEMU starts (18:59:21 → 18:59:24, `-serial file:`), where the
pre-fix boot spent the 120 s at that line.

**Named, not served**: the send side of the same close, which is §4.1.13.
That section also corrects one claim this one wrote down without measuring:
a sequenced-packet `send` to a dead peer answers `EPIPE` and raises **no**
`SIGPIPE`; the signal belongs to the stream and the pipe.

#### 4.1.13 The write side of a close: `EPIPE` and the `SIGPIPE` behind it — **SERVED** (2026-10-21)

§4.1.12 made a peer's close **visible** to a reader. The sender half was still
wrong: a seqpacket `send` to the dead peer answered `ENOTCONN`, a plain
`socketpair` stream's write answered `EPIPE` but raised nothing, and this
kernel raised no `SIGPIPE` for any broken channel at all - the pipe's write
returned `EPIPE` to a program Linux would have killed.

**Measured whole on a current host first** (`docs/notes/probes/probe_sigpipe.c`,
`probe_sigpipe2.c`, `probe_sigpipe3.c`, `probe_sigpipe4.c`; Linux 7.2.11):

| the broken channel | `write`/`send` | handler runs? |
|---|---|---|
| a pipe with no reader | `EPIPE` | **yes**, before the call returns |
| a `SOCK_STREAM` pair whose peer closed | `EPIPE` | **yes**, every call |
| `send` on a listener | `EPIPE` | **yes** |
| a reset stream's **second** write (the first is `ECONNRESET`) | `EPIPE` | **yes** |
| a `SOCK_SEQPACKET` pair whose peer closed | `EPIPE` | **no** |
| a connected `SOCK_DGRAM` whose peer closed | `ECONNREFUSED`, once | no |
| a socket that never connected | `ENOTCONN` | no |

Each row is repeatable except the datagram one, and *that* is the subtle
half: the first send that finds a datagram peer gone answers
`ECONNREFUSED` and **forgets the connection**, so the second call is the
`ENOTCONN` a socket that never dialled answers (`send` and `write` alike, on
a `socketpair` and a named pair). A seqpacket connection is remembered: its
`EPIPE` repeats. The record the handler reads is `SI_USER` (`si_code == 0`),
which is what `send_sig(SIGPIPE, current, 0)` stamps.

**The signal is not a flag on the errno.** Four more measurements decide the
details:

* **`MSG_NOSIGNAL` suppresses the signal and nothing else** - the send still
  answers `EPIPE`;
* **a blocked signal is pending** when the call answers `EPIPE`, and its
  handler runs when it is unblocked; a caught handler runs **before** the
  call returns to the caller's next instruction;
* **`writev`, `splice` and `sendfile`** into a broken pipe each answer
  `EPIPE` and raise once;
* **a partial write is answered by its count**, and there the pipe and the
  stream part ways: a 200000-byte write into a nearly full pipe whose reader
  closes mid-call answers 57344 **and raises `SIGPIPE`**, while the same race
  on a `SOCK_STREAM` pair answers 219264 silently. A zero-length write to a
  broken pipe is `0` with no signal.

**The landing.** `sched::raise_sigpipe` generates the signal for the running
task (the same `send_signal` a `kill` uses, so the record is `SI_USER`), and
the write-family doors raise it where Linux does: `write`, `writev`, `splice`
and `sendfile` on a `VfsError::BrokenPipe`; the channel and IP arms of
`sendto`/`sendmsg` on an `EPIPE`, with `MSG_NOSIGNAL` threaded through. The
seqpacket exemption is asked of the socket (`UnixSock::silent_broken_pipe`)
because that `EPIPE` arrives from the message path, not from a stream. The
datagram row is `UnixSock::message_peer`: a failed weak-reference upgrade
answers `ECONNREFUSED` **and clears the slot** for a datagram connection, and
`EPIPE` without clearing for a seqpacket one. The pipe/stream split of the
partial-write row lives in the buffer itself: `pair()` builds pipe and FIFO
ends with `partial_break_signals` set, `DuplexEnd::pair()` builds the halves
of a socketpair without it.

**Pinned by `t-sigpipe`** (new, default group, both machines), 32 claims: the
four rows of the first table with their handler counts, `si_code`, the
`MSG_NOSIGNAL` pair, the blocked-then-unblocked sequence, `writev`/`splice`/
`sendfile`, and a forked child at `SIG_DFL` that **dies of signal 13**. Green
on a current host first (32/32) and byte-for-byte the same in the guest on
both machines. **The counterfactual** (the primitive made a no-op) is **10 of
32 red by name**: every handler count and pending-set claim, the three copy
calls' signal halves, and the `SIG_DFL` death - while every errno claim stayed
green, which is what makes the ten the signal's own.

**Gate**: x86_64 `198 programs`, `pass=198 fail=0`; aarch64 `197 staged`,
`pass=197 fail=0`; `mpos-kunit 32 passed, 0 failed` on both.

**Named, not changed**: a TCP connection reset's **first** write answers
`ECONNRESET` on Linux and raises nothing; its second is `EPIPE` plus the
signal (measured). This kernel answers `EPIPE` to both - smoltcp clears the
tuple at the reset, so "first" is not a fact it kept - and now raises the
signal with its own errno; the errno divergence is §4.3's, predating this
item. vsock's `EPIPE` is left exactly as it was: there is no host device to
measure its signal half against, and a guess is not a measurement.

### 4.2 ICMP Improvements — **DONE**

`socket(AF_INET, SOCK_RAW, IPPROTO_ICMP)` is served by a raw smoltcp socket
(`alloc_socket` → `add_raw` + `ip_to_smoltcp_protocol`), giving `ping` its echo
request/reply path; the `t-udp` resolver test exercises the raw/UDP read path.
The socket now speaks Linux's exact shape both ways: `sendto` takes the
protocol payload and the kernel builds the IPv4 header (no `IP_HDRINCL`
needed), and receives deliver the **complete IP packet** - the earlier
header-stripped delivery is what made busybox's `ping` print a ttl wandering
0..255 (it reads `iphdr->ttl` at offset 8, which fell inside the echo data).
`IP_RECVTTL` is honoured too (setsockopt stored, the answer attached as a
24-byte cmsg, and `msg_controllen` zeroed when a message carries no control
data). `t-rawicmp` pins the delivered bytes; `t-dns`/`t-stdresolve` pin the
resolver's UDP path (12/12 raw queries, 20/20 musl `getaddrinfo`).

Current: auto echo reply only. No user-facing ICMP socket.

**Changes**:
- `socket(AF_INET, SOCK_RAW, IPPROTO_ICMP)` creates raw ICMP socket
- `sendto`/`recvfrom` on raw ICMP socket
- Enable `ping` command to work

### 4.3 TCP: the loopback, the listener, and the options — **DONE**

Three things live in this section, and all three are served: the **loopback**
(4.3.1), **`listen`/`accept`** (4.3.2), and the **socket options** (4.3.3) -
`TCP_NODELAY`, `SO_KEEPALIVE`, `SO_REUSEADDR`'s bind arbitration, `SO_LINGER`'s
reset, `SO_SNDBUF`'s datagram queue, and `SO_RCVBUF`, which is now the receive
window of a TCP connection and what a listener hands the socket it accepts.

#### 4.3.1 The loopback is a real wire — **DONE**

`lo` used to be a name the link dump filled in: `rtnl` reported `127.0.0.1/8`
because a reader expects it there, and a segment sent to that address left by the
NIC and was never seen again. It is now an interface over **smoltcp's own
`Loopback` device** (gated on `alloc`, which this crate already enables)
carrying `127.0.0.0/8`, with no routes and its own up flag - so the device this
section kept promising as "fifty lines" turned out to be zero lines, and what was
left was the shape.

The shape is that **smoltcp cannot route it with one socket set.** Its route
lookup is *destination-only* - `Interface::route` answers `in_same_network(dst)`
or the best matching route (`iface/interface/mod.rs:1010,1014`) - and
`Interface::poll` walks every socket in the set it is handed, so a shared set
would have eth0 claim a `127.0.0.1` socket and put the segment on the wire,
whether or not `127.0.0.0/8` was added to eth0. Two interfaces therefore mean two
socket sets, and smoltcp has no operation that moves a socket between them.

So `Stack` is two `Fabric`s (interface + device + set + its own up flag, with
`sockets_mut(home)`/`poll_home(home)` resolving a handle), a socket's channel
carries a `home`, and the home is decided by the first call that names an
address - `bind`, `connect`, `sendto` - through one rule: `127.0.0.0/8` is the
loopback's, everything else (the wildcard included) is eth0's. A socket created
before then is *relocated* by swapping it for a fresh one in the right set, which
is only ever done to a socket nothing has used yet (`Closed` for TCP, `!bound`
for UDP) and always before the call that would consume it.

Two boundaries, recorded rather than hidden. A **raw socket never moves**: its
destination is a per-call argument, so one socket cannot serve two sets - which
is what keeps the echo on the virtual wire, where slirp answers it. Measured
2026-10-28: this host's libslirp answers an echo to the **gateway** (`10.0.2.2`:
first round 260 µs, then 85-97 µs) and returns nothing for `127.0.0.1`, so
`t-netlat` peers with the gateway; the wire-only design means a loopback echo
has no local answer to fall back on (`docs/notes/` §10's latency numbers were
taken through slirp's path either way). And a **wildcard listener**
lives on eth0's fabric, so a loopback client does not reach it; the bound
`127.0.0.1` case is the supported one.

`t-udp-loopback` is the instrument: two datagram sockets in one process
exchanging a payload over `127.0.0.1`, an unbound sender relocated by its
destination (with the sender named back *on the loopback*, which is the assertion
a stack that forgot the move fails), and a datagram to a port nobody holds
answered by nothing at all.

#### 4.3.2 `listen` and `accept` — **DONE**

smoltcp has no listening socket: a `tcp::Socket` is *one* connection, and one
that completes a handshake stops listening. Its own `listen` doc points at the
answer - a pool, re-listed as each connection completes - so a listener here is a
**pool** of sockets in `Listen` (at most `LISTEN_POOL_MAX = 4`, because each is
80 KiB of buffers) plus the **queue** of the ones that completed, kept in
`Stack::listeners` and serviced after every poll: a socket that left `Listen` for
`Established` or `CloseWait` becomes a queued connection, one whose handshake
died is dropped and replaced, and the pool is refilled from what the queue leaves
room for. A full queue refills nothing, so the next `SYN` finds no listener and
is dropped - Linux's own answer to a full backlog - rather than being answered
and then abruptly refused.

The contract is Linux's, and each rule was measured on this host's kernel before
it was written:

| Call | Answer |
|---|---|
| `listen` on an unbound socket | succeeds: it implicitly binds `0.0.0.0` and an ephemeral port, and `getsockname` reports `0.0.0.0:port` |
| `listen` on a bound socket | succeeds; `getsockname` reports the bound name |
| `listen` again | succeeds, re-setting the backlog |
| `listen` on a connected socket | `EINVAL` |
| `bind` on a listening socket | `EINVAL` |
| `accept` with nothing queued, blocking | waits, woken by the poll that fills the queue |
| `accept` with nothing queued, non-blocking | `EAGAIN` |
| `accept` on a bound-but-not-listening socket | `EINVAL` |
| `recv` on a listener | `ENOTCONN` |
| `send` on a listener | `EPIPE` (recorded, not pinned: Linux also raises `SIGPIPE` here, and this kernel raises no signal for a broken channel at all) |
| `getpeername` on a listener | `ENOTCONN` |
| `shutdown` on a listener | succeeds for either half, and the queue is left alone |
| accepted `getsockname`/`getpeername` | the connection's own and its peer's names |
| `connect` where nothing listens | `ECONNREFUSED` - smoltcp resets an unclaimed segment, so the loopback answers rather than timing out |
| backlog admission | `queue_len > backlog`, one deeper than the number it names - the rule §4.1 measured on the unix family |

`accept4`'s `SOCK_CLOEXEC`/`SOCK_NONBLOCK` are honoured for this family too; they
had been accepted and dropped while the refusal was the whole implementation.
`/proc/net/tcp` reports a listener as one `LISTEN` row on its bound address (the
pool behind it is not a connection and has no row), and `poll`/`select`/`epoll`
report a listener readable exactly when the queue is non-empty - the same
question `accept` parks on, so a waiter that is woken cannot find the queue empty.

Closing a listener **resets** the connections still in its queue, which is
Linux's answer - the client's next read is `ECONNRESET` and its next write
`EPIPE` (measured, `docs/notes/probes/probe-linger.c`) - and this used to be a recorded
divergence because the note that once justified it was wrong (see 4.3.4): the
connections are `abort()`ed, and smoltcp's poll turns that into the `RST`. A
connection the listener *did* hand out is untouched, exactly as on Linux.

`t-tcp-listen` pins the whole shape: a server bound to `127.0.0.1:0`, a client
that connects over the loopback, the accept with both names read back, bytes both
ways, the client's *half*-close read as end-of-stream while the other direction
still carries, a second sequential connection (which is what fails if the pool
never refills), and every refusal in the table above.

#### 4.3.3 The options — **SERVED** (a stream's receive buffer is its window; a datagram's is its queue, measured 2026-10-28)

`setsockopt`/`getsockopt` are no longer a no-op: each socket's registry `Entry`
carries a `SockOpts`, and the common options round-trip with the correct ABI —
`SO_REUSEADDR`, `SO_KEEPALIVE`, `SO_SNDBUF`, `SO_RCVBUF`, `TCP_NODELAY` (`SOL_TCP`)
as 4-byte ints, `SO_LINGER` as an 8-byte `struct linger` (in-out length honoured),
plus `SO_TYPE`/`SO_ERROR`. The two buffer sizes are Linux's numbers, not this
kernel's taste (`net::sock_buffer_size`): a fresh socket reports its family's own
defaults — 212992 for both datagram options, 16384 send / 131072 receive for a
stream — a `setsockopt` stores **twice** the ask, clamped from below at 4608
(send) or 2304 (receive) and capped at 4 MiB before the doubling, and a negative
ask means "the largest" rather than an error. Unknown options are accepted and
read back as 0.

**`SO_REUSEADDR` is applied at `bind`/`listen`, and the rule it gates is not the
one the man page suggests.** That is the finding, so the measurement comes
first. On this host's kernel, `127.0.0.1`, with the holder's own
`SO_REUSEADDR` and the new socket's varied independently, and with the holder in
each of the states a name can be in:

| the name is held by | holder's `SO_REUSEADDR` | new socket's | `bind` |
|---|---|---|---|
| a listening socket, open | either | either | `EADDRINUSE` |
| a `TIME-WAIT` 4-tuple | no | **yes** | `EADDRINUSE` |
| a `TIME-WAIT` 4-tuple | yes | no | `EADDRINUSE` |
| a `TIME-WAIT` 4-tuple | yes | yes | **succeeds** |
| an established connection, listener closed | either | not both | `EADDRINUSE` |
| an established connection, listener closed | yes | yes | **succeeds** |
| a bound, never-connected socket | yes | yes | **succeeds** |

Three things fall out of that, and two of them are corrections to what this
option is usually described as doing:

* **The new socket's word is not enough.** The row where the holder did not set
  the option is `EADDRINUSE` *however loudly the new socket asks*. What makes a
  restart work is the other direction: Linux copies `SO_REUSEADDR` onto a socket
  when it is **accepted** (measured, `inet_csk_clone_lock`), so the listener's
  option is inherited by the connections that will later sit in `TIME-WAIT` on
  its port. A restart comes back because the *dead connections* had the option,
  not because the new socket does.
* **The exemption is not about `TIME-WAIT`.** A bound-but-unconnected socket and
  a live established connection both yield their name to a caller when both
  sides asked - so a port can be rebound while a connection is still open on it,
  and a listener can then *share* that name with it (measured: the new listener
  answers a fresh client while the old connection keeps its own). `TIME-WAIT` is
  simply the state this is usually noticed in.
* **A listener never yields.** Two live listeners on one name is what
  `SO_REUSEPORT` is for - it is not implemented here, and setting `SO_REUSEADDR`
  on *both* is not a substitute on Linux either (measured).

So `net::Stack::tcp_name_taken` is one clause over one table of holders: a
listening holder always conflicts; every other holder conflicts unless both it
and the caller set the option. The names it compares are the registry's recorded
ones plus, for a connection that recorded none (an accepted socket answers
`getsockname` from its own 4-tuple), the socket's own endpoint - and
`names_overlap` is the address half of the rule: the same port and either the
same address or the wildcard on one side, so `127.0.0.1:80` and `127.0.0.2:80`
coexist while either is refused beside `0.0.0.0:80` (measured). The holder's own
flag has to outlive its descriptor, so `Stack::teardown` carries it beside the
socket it named. The ephemeral pick behind a `bind(port 0)` (and behind
`listen`'s implicit bind) goes through the same predicate, which is what keeps an
implicit bind from landing on a `TIME-WAIT` port it would then have to refuse for
a name the caller never chose.

`t-tcp-listen` carries all of it - thirteen checks, every one of which is a line
of the table, plus "the restarted listener is *usable*" (a fresh client connects
to the taken-back name and its bytes arrive) and "a listener can share a name
with an open connection, and both serve". The whole test also runs on a Linux
host unchanged, which is the instrument: the same assertions that the guest must
satisfy are the ones a real kernel satisfies.

**A stream's receive buffer is its window, and a listener hands it on.** Linux
stores twice the ask (item 58) and the *effective* data capacity is roughly half
the stored figure, per-skb overhead taking the rest; a listener's `sk_rcvbuf` is
copied onto every accepted socket (`inet_csk_clone_lock`), whether the option was
set before or after `listen`. Measured first on a current host
(`docs/notes/probes/probe_tcp_rcvbuf.c`, Linux 7.2.11), with a server that never reads
and a client whose send buffer is 4096:

| listener asks | accepted socket reads | unread bytes absorbed |
|---|---|---|
| 2048 | 4096 | 8192 |
| 32768 | 65536 | 47104 |
| 262144 | 524288 | 212886 |
| (unset) | 131072 | — |

The landing is one number carried from the option to the ring: `tcp_rx_bytes`
turns the stored figure into half of it, `add_tcp_sized` builds a socket with
that receive buffer (the send buffer stays `TCP_TX_BYTES`), `Listener::rx_bytes`
carries it through the pool and its refills, `settle_tcp` carries it when a
socket is relocated to the loopback, and `set_listener_rx` rebuilds the pool's
`Listen` sockets on a post-`listen` `setsockopt` (a handshake already under way
stays where it is). `accept` copies the listener's stored number into the
accepted socket's options, so `getsockopt` on it reports Linux's answer.

**This measured a send bug too.** `tcp_send` looped on `send_slice`; when the
socket queued only *part* of the caller's buffer, the loop fell through to the
blocking park below it - `MSG_DONTWAIT` only gated the "queued nothing" case. A
4096-byte send against a 2048-byte window did exactly that, and with a peer that
never reads, the park has no end. Measured on the booted machine under gdb: the
test task sat in `tcp_send`'s `park_until` with `u64::MAX`, the scheduler idle
and the window closed. Linux's `tcp_sendmsg` returns the bytes it queued and
raises `EAGAIN` only when none fit, so the partial arm now returns `sent` on a
non-blocking send.

The pin is `t-sockbuf` grown from 12 claims to **18**: the inheritance before
`listen` (ask 2048 → accepted 4096) and after it (32768 → 65536), then the
effect - three sized listeners, each pushed until it refuses, with the
comparisons relative because the absolute figure includes the client's queue. On
this guest: **18432 / 49152 / 147456** bytes for asks 2048 / 32768 / 262144; on a
current host: 8192 / 47104 / 286561. Without the ring the three figures are one
(a 64 KiB default), so `large > small * 2` is the claim the wiring fails.
Counterfactual (`tcp_rx_bytes` pinned back to the default ring): the two
inheritance claims stay green (`Ok(4096)`, `Ok(65536)`) and **both effect claims
go red**, the three capacities collapsing to one number - 81920, the 64 KiB
default ring plus the client's 16 KiB queue. The number was already Linux's; the
window was not.

Gate: x86_64 198 programs, `pass=198 fail=0`; aarch64 197 staged,
`pass=197 fail=0`; `mpos-kunit 32 passed, 0 failed` on both. The production
boot (`cargo xtask run --mode terminal`) reaches `mpos login:` with every
OpenRC service `[ ok ]`, `udhcpc`'s lease included.

*Remaining, named:* a **connected** stream's own `setsockopt(SO_RCVBUF)` still changes the
number without resizing the live ring, because smoltcp's buffers are fixed at
construction and it has no setter (Linux applies it to the advertised window);
a handshake already in `SynReceived` when the option changes keeps the ring it
started with, where Linux clones the listener's figure at that moment;
the ring is capped at `TCP_RX_MAX` = 128 KiB per socket, half of what an ask at
the sysctl maximum would buy, because this kernel allocates both rings eagerly
and the global allocator panics on failure (§8.0) - a larger ask still reads
back its Linux number; and a stream's `SO_SNDBUF` still does not size its send
ring (`TCP_TX_BYTES` is fixed), which is why the guest's absorbed figures carry
a 16 KiB client queue where the host's carry the 8 KiB the ask bought.

Two more boundaries ride with the buffer number rather than the option. The
datagram-too-big line is still the ring's rather than Linux's 65507 — this stack
has no IP fragmentation, so a wider datagram could not leave the machine — and a
floor-sized buffer admits one 1400-byte datagram, as Linux does: the ring is now
the number (below), and the charge is the payload where Linux charges each skb's
truesize, which makes a mid-sized ask queue *more* datagrams here, not fewer.

Two named gaps ride with the rule rather than the option. The predicate lives in
`net/mod.rs`, which is gated `target_os = "none"` (`src/lib.rs:48`), so it has no
host unit test - the guest program is the pin, the same situation `AF_PACKET`'s
parsers are in (§4.5). And **smoltcp's `TIME-WAIT` is ten seconds**
(`CLOSE_DELAY`) where Linux's is sixty (`TCP_TIMEWAIT_LEN`), so this machine
gives a name back six times sooner. The rule about *who* may take it is
identical; only the wait is short.

#### 4.3.3.1 A datagram's receive buffer is its queue — **DONE** (2026-10-28)

The number was already Linux's; it was not yet about the queue. A datagram
socket's `SO_RCVBUF` is the memory its receive queue is allowed to spend, and
Linux spends it per datagram on the skb's truesize (payload plus its own
overhead). Measured on the host (`probe.c`, 7.2.11,
1400-byte datagrams on loopback, a non-blocking receive counted until `EAGAIN`):

| `SO_RCVBUF` ask | stored | Linux queued | here |
|---|---|---|---|
| 1024 | 2304 | 1 | 1 |
| 2048 | 4096 | 1 | 2 |
| 4096 | 8192 | 3 | 5 |
| 16384 | 32768 | 14 | 23 |
| 65536 | 131072 | 56 | 46 |
| (default) | 212992 | 92 | 46 |

The ring is now built from the stored figure (`net::udp_rx_bytes`) when the
socket is allocated, and the slot count is derived from it
(`udp_rx_slots`, one slot per 1 KiB, because a queue of *small* datagrams is
bounded by slots and a queue of full ones by bytes). Two boundaries ride with
it, and they are the ones the table's right column is not matching Linux's on:

* **The charge is the payload, not the skb.** Linux queues 14 datagrams in a
  32 KiB ring because each 1400-byte datagram costs it about 2.3 KiB; here the
  ring holds 23 because it costs 1.4 KiB. This stack has no skb, so the number
  that bounds its memory is the one the payload spends - and it does bound it.
* **The ring is capped at 64 KiB per socket** (`UDP_RX_MAX`). The default's
  212992 bytes would be an eighth of a mebibyte allocated eagerly for every
  datagram socket, and the global allocator panics on failure (§8.0). A larger
  ask still **reads back** its Linux number; only what it buys is capped, and
  the cap is named here rather than silently believed.

The option arrives before the queue does in every real sequence - a socket that
has received nothing is unbound - so `SO_RCVBUF` rebuilds the ring at the
`setsockopt` when the socket is unbound and unconnected, and the next `bind`
applies a number that arrived earlier. Past the first received datagram the
storee is the number and the ring it already has: smoltcp sizes the buffer at
construction, so resizing would drop what arrived.

**Pinned** by `t-sockbuf` (both machines), sections 8 and 9: a 2304-byte ring
queues at most four 1400-byte datagrams (measured: one), a 32 KiB ring queues
more than the floor (23 against 1), the default queues at least the 32 KiB ask
(46), and five one-byte datagrams leave in arrival order. The counterfactual:
with `udp_rx_bytes` pinned back to the fixed 16 KiB ring, the first and third
claims fail, and they are the ones the pinned names quote: "a 2304-byte datagram
ring queues few datagrams (11)" and "a larger SO_RCVBUF queues more datagrams
(11 -> 11)".

Full record: `docs/uapi/` §5.2, item 58's boundary.

#### 4.3.4 `close(2)`, and the teardown the descriptor could not wait for — **DONE**

Measured rather than assumed: a plain `close(2)` reached `net::free_entry`, which
called `sockets.remove(handle)` on the spot, while smoltcp only puts the `FIN` out
from its poll loop after the socket is marked closing (`shutdown(2)` did call
`close()`; the last close did not). A closing socket is now marked and parked in
`Stack::teardown` - bounded, because a peer that stops answering may cost a slot
but not the set - and `reap_teardown` frees it after the poll that carries its
last segment, so the descriptor is gone when the caller asks and the wire still
gets its four packets. `t-tcp-close` + a host-side listener through slirp
(`10.0.2.2:4599` → host `127.0.0.1:4599`) shows the peer receiving the bytes
*and* end-of-stream instead of sitting until it gives up. (The socket to reap
lives in one of two sets now, so the list carries its home - see 4.3.1.)

That producer went missing once, with the consumer, the bounded list and this
paragraph all still in place - `TEARDOWN_MAX` sitting unread was the only clue,
and a suite that passes says nothing, because `t-tcp-close` reports `skip:` and
passes whenever no host listener is up. Re-measured with the listener running:
its connection (the orderly close) reaches `GOT-FIN`. The lesson is that the
probe is only an instrument when somebody holds it: run it with the listener up
before believing this section.

`SO_LINGER{l_onoff=1, l_linger=0}` - "reset, discard unread" - **is served now
(2026-10-16).** It used to be left orderly on purpose, and the reason written
down was that "smoltcp 0.13's `abort()` only moves the socket to `Closed` and
transmits nothing". That is **false**, and it was measured false before anything
was built: smoltcp's own `test_established_abort` asserts the `RST` that
`abort()` dispatches, `dispatch` emits one for a socket in `Closed` with its
endpoint still named (`repr.control = TcpControl::Rst`), and `poll_at` returns
`PollAt::Now` for that state - so the poll the socket is reaped after always
carries it. What the note was probably seeing is the shape that *does* go
silent: `abort()` and then removing the socket before the poll, which is exactly
what `Stack::teardown` exists to prevent. The last close of a socket carrying
`{on, 0}` is now an `abort()`, and the peer's observation was measured on this
host's kernel first (`docs/notes/probes/probe-linger.c`):

| the close | the peer's read | the peer's next write |
|---|---|---|
| `{0, 0}` (the default) | `0`, end-of-stream | succeeds |
| `{1, 0}` | `ECONNRESET` | `EPIPE` |
| `{1, 0}`, with bytes already sent | the bytes, then `ECONNRESET` | `EPIPE` |
| `{1, 5}` | `0`, end-of-stream | succeeds |
| a *listener* closed with an unaccepted connection | `ECONNRESET` | `EPIPE` |

Two things fall out of that table and neither is the `RST` itself. **A reset is
not the same read as a socket that never connected.** Linux answers `ENOTCONN`
for a socket that never carried a connection (one that was never connected, and
one whose `connect` was refused) and `ECONNRESET` for one that was reset, and
this kernel used to answer `ENOTCONN` for both - because smoltcp spells both
`RecvError::InvalidState`: an incoming `RST` moves the socket to `Closed` *and
clears its tuple*, so it is indistinguishable from a fresh one. The fact that
the connection existed is therefore remembered on the syscall side, in
`Channel::Tcp`'s `connected`, set by a completed `connect`, by `accept`, and by
any read or write that finds the socket open. **A linger with a non-zero timeout
is not a reset** (`{1, 5}`): Linux waits for the send buffer to drain and then
closes orderly, and only the zero timeout is the reset, so `free_entry` makes
`abort()` conditional on `linger_sec == 0` alone. And the bytes of a `{1, 0}`
connection that were *already transmitted* still reach the peer before the
reset - smoltcp keeps the receive buffer readable while it holds data (`may_recv`
is true then), which is Linux's answer too.

`t-tcp-listen` pins all of it in-guest, over the loopback, where both ends are
the same process: an ordinary close reads end-of-stream, `{on, 0}` reads
`ECONNRESET` and then writes `EPIPE`, `{on, 5}` reads end-of-stream, and a
listener closed with an unaccepted connection resets that client. The same
program runs on a Linux host unchanged, which is the instrument.

*Remaining after those:* `SO_KEEPALIVE` probe packets. `SO_RCVBUF`/`SO_SNDBUF`
cannot be honoured per socket as things stand: smoltcp sizes its buffers when
the socket set is built, so a real answer needs either a set rebuilt per
requested size or a limit applied in the mpos read/write queue - and until one
of those exists the options should say so rather than round-trip a number that
changes nothing. `SO_REUSEADDR` used to be on this line and is not any more: it
is applied at `bind`/`listen` now (§3.3.3), and the rebind allowance it gates
turned out to be a rule about the *holder's* option as much as the caller's.

### 4.4 Netlink Write Operations — **DONE**

The write side is real: `ip addr add/del`, `ip route add/del/replace`,
`ip link set eth0 up|down|mtu N|name X` are parsed (`ifaddrmsg`/`rtmsg`/
`ifinfomsg` + `rtattr` walks) and applied to the live stack - smoltcp's own
address and route tables, so a route added is a route the packet path
follows. `ip link set eth0 down` stops the interface from being polled:
frames neither leave nor arrive, and a `ping` through it loses 100% until
`up` restores it. Dumps read the same live state, so what was written is
what `ip addr`/`ip route`/`ip link` print - with the Linux shapes filled in
(`IFLA_BROADCAST`, `IFLA_MTU`, `IFLA_QDISC "noqueue"`, `IFLA_TXQLEN`,
`IFA_F_PERMANENT`, secondary-address labels `eth0:1`).

Errnos match Linux: `EEXIST` on a duplicate, `EADDRNOTAVAIL`/`ESRCH` on a
delete of something absent, `ENODEV` on an unknown index, `EAFNOSUPPORT`
off-family, `ENOBUFS` when the fixed route table (four entries) is full.
The error rides back in `nlmsgerr.error` **negated** - the kernel's own
convention; writing it positive made busybox print the message for an errno
no table knows ("No error information") instead of "File exists".

Deliberate v1 divergences (each asserted in `t-netlink`): an exact-
duplicate `ip addr add` succeeds instead of `EEXIST` (the boot's own
idempotent re-configuration stays quiet); a route with no gateway is
`EINVAL` (smoltcp delivers the interface's own subnets implicitly, so an
on-link prefix has no second expression); `RTM_DELLINK` and `ip link add`
are `EOPNOTSUPP` (no dynamic interfaces); `lo`'s address and MTU are fixed
(flags and read-back work, the stack has no loopback device behind them).
The `ip link set` flags path also works through the **ioctls** busybox
reaches it by - `SIOCGIFFLAGS`/`SIOCSIFFLAGS`/`SIOCSIFMTU`/`SIOCGIFINDEX`
(the one musl's `if_nametoindex` needs), `SIOCGIFMTU`, `SIOCGIFTXQLEN`/
`SIOCGIFHWADDR` (whose numbers 0x8942/0x8927 had been swapped, answering
the MAC for a txqueue-length request). Two helper gaps this opened: AF_UNIX
`SOCK_DGRAM` had to *open* (musl's `if_nametoindex` asks for it as the bare
handle for its own `SIOCGIFINDEX`; the datagram transfer itself has since
landed - see §4.1); and `IFLA_TXQLEN`/`IFLA_MTU` are native-order words, the
endianness addresses are not.

**Changes**:
- `RTM_NEWADDR`/`RTM_DELADDR`: `ip addr add`/`del`, applied to the stack
- `RTM_NEWROUTE`/`RTM_DELROUTE`: `ip route add`/`del`/`replace`
- `RTM_NEWLINK`/`RTM_SETLINK`: link up/down (a real poll gate), MTU, name
- `ip addr`/`ip route`/`ip link` dumps read the live tables, not constants
- The `ifreq` ioctl set `ip link set` and `if_nametoindex` ride on

**The other netlink protocol has no write side. That was the last blocker on the
udevd path, and it is written now.** `NETLINK_ROUTE` was already applied to the
live stack; `NETLINK_KOBJECT_UEVENT` was a read-only channel the kernel
publishes into, and udev needs the userspace half of it: the device manager
hands an event to one of its workers with `udev_monitor_send_device(monitor,
worker->monitor, dev)` - a `sendmsg(2)` on a uevent socket carrying a 12-byte
`struct sockaddr_nl` - and publishes the processed device to the group every
listener joined. The send path here read that address as a `sockaddr_in`
(`len < SOCKADDR_IN_LEN`) and answered `EINVAL`, so the handoff failed and udevd
killed the worker that refused it: `worker [11] did not accept message -22
(Invalid argument), kill it`, with no device tagged while it happened.

What the family grew, and it is measured rather than recalled - `libudev-monitor.c`
for the shape udev uses, this host's kernel for the semantics:

| Question | Measured answer |
|---|---|
| where a port id comes from | the process's pid when it is free, a hash-derived id when it is not (libudev's own comment: "usually, but not necessarily the pid"); an unbound socket is given one by its first send |
| binding a port id another socket holds | `EADDRINUSE`; binding twice (even to add a group) is `EINVAL` |
| a unicast | delivered to the port id; the receiver's `msg_name` is the *sender's* `nl_pid` with `nl_groups == 0`; an unknown or closed port id is `ECONNREFUSED`; the sender never receives its own |
| a group send | goes to the **lowest** group in the mask (Linux computes `ffs` of it: `nl_groups = 6` reaches group 2 and not group 4); the receiver is told the *destination group* as `msg_name.nl_groups`; the sender is not told; an empty group is not an error - the byte count comes back anyway, which is what libudev's "a multicast `ECONNREFUSED` would be expected" tolerates |
| a send with no port id and no group | accepted, and addressed to the kernel |
| a 12-byte `sockaddr_nl` | the shape that works; a short address or a family that is not `AF_NETLINK` is `EINVAL` (not `EAFNOSUPPORT`) |
| credentials | with `SO_PASSCRED` every received message carries `SCM_CREDENTIALS` with the sender's real ids; without it there is no control data at all |
| `getsockname` before bind | the all-zero address, not an error |

The policy is `uevent`'s and is host-tested - nine tests over port ids, unicast,
groups (including the `ffs` artifact), the full-queue `ENOBUFS` a handoff must
hear rather than lose, and the autobind - while `t-uevent` pins the shape
end-to-end in the guest: two sockets, `SO_PASSCRED`, a `sendmsg` to the port id
`getsockname` reported, the payload, the source address and the credentials, and
the three refusals. **And the boot says the same:** `/dev/input/event0` carries
`ID_INPUT=1`, `ID_INPUT_KEY=1` and `ID_INPUT_KEYBOARD=1`, and
`/run/udev/data/c13:64` holds them - which is the tag libinput classifies a
keyboard by, and the end of the chain that began with a worker's zero-byte
message.

#### 4.4.1 The receive doors look without taking — **SERVED** (2026-10-21)

Item 76 closed `AF_UNIX`'s receive flags and named the families beside it. Two of those were
reading the flag word as nothing at all, and one of the two is this section's: **netlink**.
`recvfrom` and `recvmsg` on a `NETLINK_ROUTE` socket popped the front answer whatever `MSG_PEEK`
said, and returned `min(len, message)` whatever `MSG_TRUNC` said; the uevent socket's `recvmsg`
did the same behind its block. A peek that takes is worse than a peek refused - the caller gets
a number and loses the message it asked about - which is why this was a *wrong shape* and not a
smaller feature.

Measured whole on a current host first (`docs/notes/probes/probe_netlink_peek.c`, Linux 7.2.11, over a
`RTM_GETLINK` dump, so the queue holds several answers and "was the front taken?" is answered by
*which interface* the next answer names, not by an empty-queue `EAGAIN` alone):

| The call | Linux 7.2.11 |
|---|---|
| `recv(MSG_PEEK, 8192)` on the dump | 3020 (the first answer), and the plain receive after it is the same 3020 bytes |
| `recvmsg` with `MSG_PEEK`+`MSG_TRUNC`, iov 8 | **3020** - the answer's own length - with `msg_flags` `MSG_TRUNC`; the front is still there |
| `recvmsg(MSG_TRUNC, iov 8)` | 3020, copies 8, `msg_flags` `MSG_TRUNC`, and **consumes** it (the next plain receive is the second answer, 3436) |
| `recvmsg(iov 8)`, no flags | 8, `msg_flags` `MSG_TRUNC` **unasked**, consumes |
| zero-length room, `MSG_PEEK` | 0, `MSG_TRUNC` in `msg_flags`, front still there |
| zero-length room, plain | 0, `MSG_TRUNC`, front consumed |
| `MSG_DONTWAIT` on a drained queue | `EAGAIN` |

The same two flags on the same family's *write-half* socket are the rows this section's uevent
table already carries; the receive half is this landing. The fix is one look per layer, not one
in the syscall: `rtnl::peek` clones the queue's front and `recv_blocking(handle, look)` gives the
look the same interruptible park a receive has (`MSG_PEEK` must not turn a blocking read into
`EAGAIN`); `uevent::peek` clones a `Message`, whose bytes are already an `Arc` the send shared;
and the doors read the flag word - `handle_recvfrom`'s netlink branch, `handle_recvmsg`'s
netlink and uevent arms, and `recvmsg_netlink`, which now returns the block's own length when
`MSG_TRUNC` asked while the scatter wrapper still gets the copy's count, and reports the cut in
`msg_flags` either way.

**Pins**: `t-netlink`'s 14 new claims on the default sweep (both doors' looks, repeatability,
the short receive's consume and its `msg_flags`, `MSG_TRUNC`'s return, both zero-length shapes,
the drained-queue `EAGAIN`) and `t-uevent`'s 5 (the block's own length through 8 bytes, the cut
in `msg_flags`, the room that fits, a zero-length peek, a zero-length receive that consumes).
**Gate**: x86_64 `pass=192 fail=0`, `mpos-kunit 32 passed, 0 failed`, exit 33; aarch64
`pass=191 fail=0`, `mpos-kunit 32 passed, 0 failed`. The external group (which carries the
`AF_PACKET` door's own four claims in `t-dhcp`) is green at `pass=199 fail=0` (199 built).

---

### 4.5 `AF_PACKET` — the link layer as a socket — **CLOSED**

The kernel had been the last word on the machine's address with no door for
userland to overrule it: `10.0.2.15` was a boot-time constant and `EAFNOSUPPORT`
was the answer to every client that wanted to negotiate one. `src/net/packet.rs`
opens that door in the shape Linux spells: `socket(AF_PACKET, SOCK_DGRAM,
htons(proto))`, a tap hung on the NIC seam (`NicDevice::receive` hands every
frame to the sockets *before* the stack decides whose business it is — which is
the point: a BOOTP reply for an addressless machine is nobody's business in the
IP sense), `sendto` with a `sockaddr_ll` whose Ethernet header this kernel
builds from the device's own MAC, per-socket bounded rings with the oldest-frame
drop, and `bind`/`getsockname`/`recvfrom` answering through the same
`sockaddr_ll` (`linux/if_packet.h`'s real offsets: 20 bytes, address at 12).
`SOL_PACKET` membership requests succeed because the tap already sees every
frame of the socket's type; every other level is `ENOPROTOOPT`, Linux's own
answer. Both `AF_PACKET` types are served now: the paragraph above is the
`SOCK_DGRAM` shape, and `SOCK_RAW` — whole frames in, the caller's own header
out — is recorded in the closing bullet below.

The named gaps, each with what it waits on:

* **Closed (2026-10-14): `SOCK_RAW` — frames *with* their header on both sides.**
  The old `EOPNOTSUPP` was wrong twice over: it refused a shape a caller (an ARP
  resolver, a bridge, `busybox`'s own raw paths) legitimately wants, and it was
  not even Linux's refusal for an unsupported *type* — measured on the host
  (`probe_afpacket_type.c`, run under `sudo` for `CAP_NET_RAW`), an
  `AF_PACKET` of any type but `SOCK_DGRAM`/`SOCK_RAW` answers `ESOCKTNOSUPPORT`
  (94), while `SOCK_RAW` itself *opens*. The shape that landed, each rule
  measured first (`probe_afpacket_raw.c`, `probe_afpacket_raw2.c`,
  `probe_afpacket_addr.c`, over a veth pair, so the wire is real):

  * On **receive** a `SOCK_RAW` socket is handed the **whole** frame, its
    Ethernet header in front, where `SOCK_DGRAM`'s is the payload half (measured:
    the same 8-byte payload reads back as 22 bytes, the leading 14 the two MACs
    and `88 b5`). The seam therefore stores the frame whole and slices at the
    reader (`PacketSock::received`, `link::frame_payload`), so the tap — which
    knows the frame and not each socket's type — does not split per listener.
    `sll_protocol` still reports the frame's own ethertype and `sll_halen` is 6.
  * On **send** a `SOCK_RAW` socket carries the caller's own header, and the
    bytes go to the wire **untouched**. `sll_addr` names nothing (measured: the
    header's destination won when the two disagreed), `sll_protocol` is ignored
    (the frame's own type is the frame's), the only check is that a header is
    actually there — shorter than 14 is `EINVAL` (14 passes, 13 does not) — and
    the `sockaddr_ll` is still required because the frame alone cannot name the
    interface (`ENXIO` without one, measured).

  `t-dhcp` pins both halves on both machines: it opens a `SOCK_RAW` socket
  beside the `SOCK_DGRAM` one, reads the same DHCP answer through both — equal
  but for the fourteen-byte header, and that header names the device as the
  sender — and then builds a DISCOVER octet by octet with its *own* Ethernet
  header, sends it through the raw socket, and gets the server to answer the
  transaction id it wrote, which is the whole-frame path measured end to end.
  The unsupported-type refusal is pinned there too (`SOCK_STREAM` is
  `ESOCKTNOSUPPORT`). `link::frame_payload` carries the host unit test for the
  slice.
* **Closed (2026-10-21): the receive doors read the flag word — `MSG_PEEK` looks and
  `MSG_TRUNC` names the frame's own length.** Both were ignored here: every packet door
  refused `MSG_PEEK` with `EOPNOTSUPP`, and `MSG_TRUNC` changed nothing (the `recvmsg` door set
  the bit in `msg_flags` but still returned the copy). Measured whole on a current host first
  (`docs/notes/probes/probe_packet_peek.c`, Linux 7.2.11), inside
  `unshare(CLONE_NEWUSER | CLONE_NEWNET)` — the capability the host lacks made the way item
  74's probe made it — with `lo` up and one frame the socket sends to itself, since loopback
  hands the skb back through the receive path:

  | The call | Linux 7.2.11 |
  |---|---|
  | `recv(MSG_PEEK, 2048)` with a 16-byte frame queued | 16, and the plain receive after it is the same 16 bytes |
  | `recvmsg` with `MSG_PEEK`+`MSG_TRUNC`, iov 8 | **16** — the frame's own length — with `msg_flags` `MSG_TRUNC`, frame still queued |
  | `recvmsg(MSG_TRUNC, iov 8)` | 16, copies 8, consumes |
  | `recvmsg(iov 8)`, no flags | 8, `msg_flags` `MSG_TRUNC` **unasked** |
  | zero-length room, `MSG_PEEK` / plain | 0 with `MSG_TRUNC`; leaves it / consumes it |
  | `recv` with `MSG_PEEK`+`MSG_DONTWAIT`, frame queued | 16 |

  Served by `link::Frames::peek` (the ring is `mpos-link`'s, so the look belongs beside `pop`)
  and `PacketSock::try_peek`/`peek_blocking` in the kernel, with the two doors reading the flag
  word. **Pinned** by `t-dhcp`'s four new claims — one `recvfrom` and one `recvmsg` peek, each
  naming the frame's length and each leaving it for the read that follows — and by the
  `mpos-link` unit test `a_peek_shows_the_front_and_leaves_the_queue_alone`. `t-dhcp` is in the
  `external` group, so those four claims are the program's own gate rather than the default
  sweep's; run there, both looks name 576 bytes (the frame's own length) and both leave the same
  frame for the read after them (`pass=199 fail=0`, 199 built).

* The boot still has no *working* client, and the two halves of that sentence are
  measured separately now (2026-10-12). **The wiring is in the image and runs**:
  `assets/rootfs/core/usr/share/udhcpc/default.script` is the script `ifup` hands
  to `udhcpc -s` (without it a client leases and configures *nothing* - the
  interface keeps whatever address it had and the boot looks successful),
  `xtask/src/rootfs.rs`'s `SERVICES` enables `networking`, and a product boot
  shows both working: `* Starting networking ...` / `*   eth0 ...`. The client then
  stops on its **first** syscall:

  ```
  udhcpc: socket(AF_INET,3,255): Protocol not supported
  ifup: failed to change interface eth0 state to 'up'
  ```

  `AF_INET, SOCK_RAW, IPPROTO_RAW` — the door a DHCP client uses to *send* a
  DISCOVER before it has an address of its own, building the IP header itself.
  (The *receive* half needs no new door: it is `AF_PACKET` - and which *call*
  the client reads it with turned out to be the whole of what was left; see the
  bullet below.) This kernel serves `AF_INET`+`SOCK_RAW` for ICMP
  (`t-rawicmp`) and refuses the wildcard protocol with `EPROTONOSUPPORT`, so what
  is left of this gap is that one door, and its shape is named rather than
  guessed: the caller's own IP header under Linux's `IP_HDRINCL` rules (the total
  length, the checksum and the source address filled in when it is left zero),
  `CAP_NET_RAW` as the gate, and `EPROTONOSUPPORT` kept for every other protocol.
  The door is open now, and with the receive call settled (below) a product boot
  leases: `udhcpc: broadcasting discover` / `broadcasting select for 10.0.2.15,
  server 10.0.2.2` / `lease of 10.0.2.15 obtained from 10.0.2.2, lease time
  86400` (2026-10-13) - the address is the client's own negotiation from here,
  over a door userland drives, and not a number this kernel decided. The
  raw-IP door's unicast half, once named below, is closed (2026-10-15).
* **What a first attempt at that door measured, and why it was reverted** (2026-10-12).
  The rules were measured on the host first (`docs/notes/probes/probe_rawip.c`): `IP_HDRINCL`
  reads **1** on a fresh `SOCK_RAW`/`IPPROTO_RAW` socket (the protocol implies the
  option rather than the caller setting it); `sendto` with no destination is
  `EDESTADDRREQ`; a header shorter than its IHL is `EINVAL`; the **header's**
  destination wins over the argument and its total length is overwritten by the sent
  length; the source, the identification and the header checksum are filled in when the
  caller leaves them zero; `recv` on such a socket gets nothing, ever; and the whole
  raw family - `AF_PACKET` included, both its types - is `EPERM` for a caller without
  `CAP_NET_RAW`, asked *before* the protocol is judged. A draft that served the door
  took the boot past its first syscall — `udhcpc: started, v1.38.0` /
  `udhcpc: broadcasting discover` — and then the server never answered
  (`FAIL: the server answers through the raw door too (Ok(0))`, a poll timeout, while
  the same DISCOVER through `AF_PACKET` answers as it always did). So the packet was
  *queued* (`sendto` returned the full 292 bytes) and did not leave as built. The draft
  was reverted rather than landed, because a door that accepts a packet and drops it
  silently is worse than one that refuses.

  **The cause, found by reading smoltcp rather than by guessing.** The header is *not*
  rebuilt from the socket's field - the packet is **dropped**, and by name:
  `socket/raw.rs`'s `dispatch` carries

  ```rust
  if ip_protocol.is_some_and(|next_header| next_header != packet.next_header()) {
      net_trace!("raw: sent packet with wrong ip protocol, dropping.");
      return Ok(());
  }
  ```

  so a queued packet whose IP protocol byte is not the *socket's* is discarded silently
  (`Ok(())`), which is exactly the shape measured above: `sendto` returns the full
  length because it only queued, and nothing leaves. This kernel's `Channel::Raw`
  builds its socket with the channel's protocol - `255` for `IPPROTO_RAW` - while a
  DHCP client's packet carries `17`, so the door as written can never send UDP.

  **And the two obvious ways out are both wrong, for reasons worth writing down.**
  Creating the socket with *no* protocol filter makes smoltcp emit anything (the check
  is `is_some_and`), but `accepts` then matches every IPv4 packet and the interface's
  `raw_socket_filter` reports them *handled* - so such a socket would swallow the
  machine's UDP and TCP delivery. And binding the channel's socket to the header's
  protocol (per send, or lazily at the first one) breaks the other direction the same
  way: a socket bound to `17` receives UDP and steals it from the real UDP sockets.

  A raw-IP send therefore has to leave through the **device**, the way an `AF_PACKET`
  send already does - the frame built from the header plus the link address - and that
  is a door with its own prerequisite: a broadcast destination (all `dhcp` needs) needs
  no neighbour resolution, while a *unicast* one needs the ARP/next-hop lookup smoltcp
  would have done, so the honest first version serves broadcast and names unicast.
  The `CAP_NET_RAW` half **was** verified and landed: both raw doors ask it before the
  protocol, pinned by `t-caps` on both machines (a lowered caller answers `EPERM` for
  ICMP, for a protocol nothing has, and for `AF_PACKET`; the same calls succeed once the
  capability is back).
* **What the working client measured, and the two bugs it took to get there**
  (2026-10-13). With the door open, the boot reached `udhcpc: broadcasting
  discover` and then answered itself `udhcpc: read error: Not a socket,
  reopening socket` on every retry - while the NIC seam printed a 590-byte
  frame per DISCOVER, which is the server replying. So the client's own shape
  was measured on the host first, the way the door's rules were:

  ```
  socket(AF_INET, SOCK_RAW, IPPROTO_RAW) = 5      opened twice, closed both times
  socket(AF_PACKET, SOCK_DGRAM, htons(ETH_P_IP)) = 5   the *listen* socket
  bind(5, {AF_PACKET, ETH_P_IP, ifindex}) = 0
  setsockopt(5, SOL_PACKET, PACKET_AUXDATA, [1]) = 0
  sendto(6, "E\0\1H...", 328, ...)                DISCOVER, its own temp socket
  recvmsg(5, {msg_iov=656, msg_control=PACKET_AUXDATA}, 0) = 576
  ```

  (`sudo strace -f -e trace=network,read busybox udhcpc -i lo`; the host has
  1.36.1, the image 1.38.0, and the 1.38 binary carries the same strings.)
  `d4_recv_raw_packet` moved off `safe_read` onto `recvmsg` so that it could
  read `PACKET_AUXDATA` and skip a UDP checksum a VM never computed; the
  `AF_INET` raw socket is the door the client *dies* on when it is refused, and
  carries no byte. Two things were wrong on this side of that measurement:

  * `handle_recvmsg` had no `AF_PACKET` branch, so the call fell through to the
    registry's `ENOTSOCK`. `t-dhcp` could not see it: that program reads the
    same socket with `recvfrom`, which does have a branch - which is why "the
    receive half works" was true of one door and not the other. It reads one
    answer with each now, and a green pair is the claim that both answer.
  * The NIC seam's copy into the wildcard door (`echo_to_raw_doors`) compared
    the frame's two type bytes against a *second* spelling of the ethertype
    written with the wrong endian detour - `0x0800u16.to_le()`, where
    `from_le_bytes` of the wire's `08 00` is `0x0008`. Every frame returned at
    that line, which measured as "the seam runs and no door is ever filled".
    The constant is gone; the seam uses `packet::IPV4_ETHERTYPE`, the spelling
    that was measured. A constant written twice is §15's rule, and this is it
    again.

  And one the fix would have walked straight into: the seam took the **stack's
  lock** to find the doors, while `NicDevice::receive` is called from inside
  `poll_once`, which every caller reaches *already* holding `NET` borrowed - a
  re-entered `RefCell` is a panic, not a `None`. The doors are a static list of
  their own now (`socket::RAW_DOORS`, the shape `packet.rs`'s tap uses), each
  holding a clone of the queue's `Arc`, and a door whose channel is freed is
  dropped on the next frame. The queue holds `Vec<u8>` at the length the packet
  arrived with: the 512-byte slot it replaced dropped QEMU's **576**-byte
  BOOTREPLY whole (14 + 20 + 8 + 548 - `struct bootp_t` with `DHCP_OPT_LEN`
  312, the `len=590` the seam was printing) and made a short packet read back
  as a full slot. Measured green: `the door itself reads one whole packet (got
  576)`.
* **Closed (2026-10-13): the parsers over `sockaddr_ll` and the Ethernet frame
  have a host-side pin now.** They had none: `AGENTS.md` §3 asks every new parser
  for a fuzz target, and `net/packet.rs` carried neither a target nor a host test
  — not from oversight but from the §6 trap that gates the whole `net` module on
  `target_os = "none"`, so nothing host-compiled could reach it, and
  `net/socket.rs`'s annotated test module stood as the standing proof of that
  (V-11). The wire-format halves — the `sockaddr_ll` decode and encode, the
  Ethernet header, and the packet socket's bounded frame ring — moved to the
  `mpos-link` leaf crate (`crates/link`, re-exported as `crate::link`), the shape
  `evdev` and `uinput` took before them; `src/net/packet.rs` keeps what needs the
  machine (the tap on the NIC seam, the device's own MAC, the user-memory
  boundary). Ten host unit tests run in the gate's leaf stage
  (`cargo xtask test`'s stage 1), and `fuzz/link_wire` is the target — 60 000
  libFuzzer runs clean. What the crate can now *assert* is the point:
  `IPV4_ETHERTYPE == u16::from_le_bytes([0x08, 0x00])` is a pinned test, which is
  exactly the spelling a second copy of that constant got wrong two bullets up —
  so the parse that could not be tested is now the parse whose endianness cannot
  drift silently again.
* **Closed (2026-10-15): the raw-IP door's unicast half — the next hop, and its
  link address.** The door's broadcast shape (all a DHCP client sends before it
  has an address) needs no neighbour: the frame goes to the broadcast MAC. A
  **unicast** destination is the gap two bullets up named: it needs the route
  and the neighbour's MAC, the lookup smoltcp performs for every socket it sends
  and which this direct-to-device door has to do for itself. The routing rule was
  measured on the host first (`arp_probe.c`, an `IPPROTO_RAW` socket
  over a veth pair and a route-less netns):

  * **No route is `ENETUNREACH`**, synchronously. An `IPPROTO_RAW` `sendto` in a
    namespace whose only interface shares no subnet with the destination (and has
    no default route) answers `-1`/`ENETUNREACH` (101); with a route - the
    destination on-link, or a default route - the same call returns the length.
  * **A route with an unresolved neighbour returns the length anyway.** Linux
    queues the frame and resolves ARP in the background, so `sendto` is
    fire-and-forget for the neighbour. A synchronous stack has nowhere to queue,
    so this door resolves in place and answers `EHOSTUNREACH` if no reply comes.
    That is the door's one divergence from Linux, and it is the honest half of
    the pair: a length returned for a frame that never left is the one answer
    this kernel may not give (`AGENTS.md` §3.2).

  The lookup is Linux's routing rule, not a guess: a destination inside one of
  eth0's own subnets is on the wire (the next hop is the destination itself),
  anything else leaves by the matching route with the longest prefix (the default
  route's gateway, `10.0.2.2`), and no route at all is `ENETUNREACH`. The link
  address is ARP, in `src/net/arp.rs`: a bounded cache the NIC seam fills from
  every ARP frame (`arp::observe`, called beside `packet::deliver` and
  `echo_to_raw_doors` - the same frame that fills smoltcp's own `NeighborCache`,
  which is private and which this door, bypassing smoltcp, cannot reach), and a
  cache miss runs a bounded probe (`arp::resolve`: three one-second requests, the
  count Linux's own `ucast_solicit` uses) that drives the stack until the reply
  arrives. A subnet's *directed* broadcast (`10.0.2.255`) is also served, by the
  broadcast MAC and no probe. The ARP wire format is smoltcp's `ArpRepr`/
  `ArpPacket` - the parser the IP layer already trusts - so this adds a cache and
  a probe, not a parser, and owes no new fuzz target; the only wire fact this side
  adds is `link::ARP_ETHERTYPE`, pinned in `crates/link` beside `IPV4_ETHERTYPE`.

  `t-dhcp` pins it on both machines: the unicast DISCOVER aimed at the server now
  returns its whole length (a broken next-hop or ARP path would answer
  `EHOSTUNREACH` there instead), and a unicast ICMP echo - built here, so the door
  carries the caller's packet untouched - is answered by the peer `t-rawicmp`
  pings, which proves the frame left for the resolved link address (the router's
  MAC, since that peer is off-link). `link`'s host test pins `ARP_ETHERTYPE ==
  u16::from_le_bytes([0x08, 0x06])`.

---


## 4.6 A datagram's size line, and the link's line under it — **DONE** (2026-10-30)

The datagram family carried one wrong number for a long time: `sendto` answered
`EMSGSIZE` for anything wider than this kernel's own 16 KiB datagram ring
(`src/net/mod.rs`'s `UDP_PAYLOAD_BYTES`), so a 20 000-byte telemetry frame was
refused by the *buffer's* size while Linux sends it. The ring's number was the
only line. Two lines were measured on a current host first
(`probe_dgram.c`, `probe_dgram2.c`, `probe_dgram3.c`; Linux 7.2.11,
uid 1000 unless said otherwise):

| caller's shape | Linux's answer |
|---|---|
| `sendto` 65 507 on `127.0.0.1` | 65 507, and the receiver reads all of it back |
| `sendto` 65 508 / 70 000 | `EMSGSIZE` (90), both |
| `SO_SNDBUF` asked 4 608 (reads back 9 216) then 65 507 | still sent — the send buffer never bounds one datagram |
| 65 507 to the QEMU gateway over a 1 500-byte link | accepted — **Linux fragments it** |
| the same send with `IP_MTU_DISCOVER = IP_PMTUDISC_DO` | `EMSGSIZE`; 1 200 bytes still sends |
| in a netns, `ip link set lo mtu 1500`, then 65 507 | arrives **whole** — fragmented out, reassembled in |

So the size line is the IPv4 datagram's 65 535 less the 20-byte IP and 8-byte UDP
headers, and the line above it is the *link's*: a caller that may not fragment is
refused by the link's MTU, never by a buffer's, and between the two numbers the
MTU is the one that moves when `ip link set … mtu` moves.

**Landed.** `udp_send` answers `EMSGSIZE` for a payload past `MAX_UDP_DGRAM`
(65 507) *before* the implicit bind and before the queue, and answers `EMSGSIZE`
again when the IPv4 packet would not fit the destination link's MTU — which is
Linux's answer in the no-fragment shape, measured above. The datagram ring became
`UDP_TX_BYTES` = 64 KiB at socket construction: the ring has to hold one maximum
datagram while the egress sends it, and a *bound* socket's ring cannot be rebuilt
(`resize_udp` is legal only while unbound), so the size is the socket's from the
start and is bounded by the fd table rather than by a caller's claim. The
loopback is this module's own device now (`LoDevice`) instead of smoltcp's
`Loopback`, whose capabilities fix the MTU at 65 535 and whose tokens are not
exported: an owned queue with an adjustable MTU is what lets `ip link set lo mtu`
and `SIOCSIFMTU` mean something, and `lo`'s default MTU is reported as Linux's
**65 536** (`set_mtu(index, mtu)` serves both links now; before, `lo` answered
`EOPNOTSUPP` and `dump_links` printed a hardcoded number).

**A framing fact that bit on the way.** smoltcp's `DeviceCapabilities` reports a
*frame* budget and its `ip_mtu()` subtracts the 14-byte Ethernet header for the
Ethernet medium, while an `ifreq` MTU — what `SIOCGIFMTU` answers and what
`ip link set` writes — is the IP packet's. With the reported number used directly
as the frame budget, the 65 507-byte datagram "fit" the 65 536-byte loopback and
was then **dropped in silence** by smoltcp's no-fragmentation path (`net_debug!`
and `Ok(())` — the sender's buffer had accepted it, the receiver saw nothing);
both devices now give the frame budget as the reported MTU plus that header.

**Pin.** `user/tests/src/bin/net/t-dgram-size.rs`, 15 claims: 65 507 out and back on
the loopback (bytes compared at both ends), 65 508 and 70 000 `EMSGSIZE`, a small
send buffer still sending the maximum, a small datagram still going afterwards,
`lo`'s MTU read as 65 536, set to 1 500 (`SIOCSIFMTU`) with `eth0`'s number left
alone, the 65 507-byte datagram **`EMSGSIZE` at `lo` MTU 1 500** (the no-fragment
answer, where Linux fragments), restored to 65 536 and the datagram going through
again, and on the wire: the 65 507-byte datagram `EMSGSIZE` and a 1 400-byte one
leaving. A host run skips the privileged `lo` write and the wire half; measured
on this host, all nine remaining claims pass, which is what makes the
kernel-side answers the *divergence* rather than the shape.

**Gates.** x86_64 `verdict pass=233 fail=0`, `mpos-kunit 34 passed`, exit 0;
aarch64 `verdict pass=232 fail=0`, `mpos-kunit 34 passed`, exit 0 (the first
aarch64 run died on the known console-RX kunit flake, `arch.console_receive
FAILED: the poll after injecting 0x5a gave Some(109)` — re-run cleared it, §12.4a).

**Counterfactual.** Reverting the frame budget (both devices back to
`self.mtu`) leaves the accepts and the MTU writes green and turns exactly the
two arrival claims red — `FAIL: it arrives whole and unchanged (got None bytes)`,
`FAIL: it comes back whole after the MTU is restored` — which is the silent-drop
path above being pinned rather than described.

**The gap that stays: IP fragmentation.** It is *not* served, and the attempt to
serve it measured why. With smoltcp's `proto-ipv4-fragmentation` feature on and
`SMOLTCP_FRAGMENTATION_BUFFER_SIZE` = 65 535 (the fragmenter has to hold the whole
datagram), `Fragmenter` keeps `buffer: [u8; FRAGMENTATION_BUFFER_SIZE]` **inline
inside `Interface`** (`src/iface/fragmentation.rs`), and this kernel builds an
`Interface` on a **task** stack when a process enters a new network namespace
(`Stack::deviceless()`, 32 KiB release / 64 KiB debug — `STACK_ORDER`), so the
construction alone (`Interface::new` returns a 65 545-byte value, then it is
copied into `Fabric`) overflows it. The gate found it as memory corruption, not
as a clean failure: three user-mode page faults across two lanes at unrelated
addresses (`0x28`, `0x10`, `0x7ed2d3da9000`, two of them in `t-ns-net`, one
after it in another program), all clearing when the feature was removed. Closing
the gap therefore needs the interface to live somewhere 64 KiB is free — a heap
`Box<Interface>` construction (which needs `Box::new`'s in-place path to be
relied on, and `Fabric` re-typed) or a smoltcp change to hold the fragmenter's
buffer in a `Vec` (the crate is unpatched here). Until then the honest answers
are the two above: 65 507 on a 65 536-byte loopback, `EMSGSIZE` where a link's
MTU would have to be fragmented, and `IP_MTU_DISCOVER`/`IP_MTU` still refused
(named in `docs/uapi/` §5.1 item 58; the refusal is Linux's no-fragment shape,
not an invented limit).

## 4.7 A socket's receive and send timeout bounds the wait — **DONE** (2026-11-01)

`SO_RCVTIMEO`/`SO_SNDTIMEO` were stored and read back on every family, and
**steered no wait at all**: `recv(2)` on a socket with a 0.2 s receive timeout
parked forever instead of answering `EAGAIN` at 200 ms. The value was a number
the kernel kept and never consulted — the same shape as the option tables
§7.9s had to fix one door over. This section records Linux's contract, measured
before anything was written, and the four parks that now honour it.

### What Linux does (7.2.11, measured on the host)

`a.c` and `b.c`, unbuffered stdout, every answer timed with
`CLOCK_MONOTONIC` around the call.

**A bound on every door of the family.** `SO_RCVTIMEO` `{0, 200000}` on an
empty UDP socket: `recv(2)` answers `EAGAIN` (11) at 207 ms, `read(2)` at
209 ms, `recvfrom(2)` at 207 ms, `recvmsg(2)` at 208 ms. An arrival at 150 ms
wins the race and is returned (2 bytes) — so the option bounds the wait without
stealing an answer that comes in time.

**The value is a 16-byte `struct timeval`.** Two 64-bit fields on this
machine: `setsockopt` with `optlen` 4 or 8 is `EINVAL`; `getsockopt` with a
short buffer is **truncated** and reports `optlen = min(cap, 16)` — cap 0 copies
nothing and answers 0, cap 2/4/8 give the leading zero words, cap 12 gives 12
bytes (`400d0300` = 200000 little-endian), cap 20 copies 16 and leaves
`55555555` past the width untouched.

**Rounding and refusals, all on `set`.** `{0,1}` reads back `{0,1000}`,
`{0,4999}` -> `{0,5000}`, `{0,5001}` -> `{0,6000}`, `{0,999999}` -> `{1,0}`,
`{2,500000}` unchanged: a `tv_usec` is rounded **up to the next whole
millisecond, with carry into the seconds**. `{0,1000000}` is `EDOM` (33), and
so are `{0,-1}` and `{0,5000000}`; a negative second alone (`{-1,0}`) is
**accepted** and stores `{0,0}` — "no bound". A refused set leaves the old
value in place. `{0,0}` itself is not a zero-second timeout: the door parks.

**Per socket, not per call.** A successful receive leaves the value; the next
empty receive waits the same second out again (1039 ms measured with `{1,0}`).

**Inherited by an accepted socket.** A listener set to 0.3 s: `accept(2)` with
nothing queued answers `EAGAIN` at 207 ms, and the socket it returns reads back
`{0,300000}` — its own reads then answer `EAGAIN` at 304 ms.

**`SO_SNDTIMEO` bounds the send side the same way.** A TCP socket whose peer
never reads: `send(65536)` is refused with `EAGAIN` at 620 ms after 2 720 256
bytes went out under `{0,0}`'s blocking shape; `{1,250000}` reads back
verbatim.

**`AF_UNIX` shares the contract.** A stream pair with nothing sent answers
`EAGAIN` at 257 ms with a 0.2 s option; so does a `socketpair(AF_UNIX,
SOCK_DGRAM)`.

Not measured: `SO_RCVTIMEO` on a raw ICMP socket (needs `CAP_NET_RAW`; the host
refused), and the same option on a device-event socket, which §7.9t already
covers on its own terms.

### What this kernel now does

Four parks gained a deadline, and the deadline is Linux's answer rather than a
new policy:

* `src/net/socket.rs` — `fn timeval_deadline(opt: (i32, i32)) -> Option<u64>`
  turns the stored pair into an absolute deadline (`{0,0}` -> `None`), and
  `fn park_with_timeout(ready, deadline) -> isize` is the one park every
  receive uses: no deadline -> `park_until`, a deadline -> subscribe,
  `block_until_nanos`, unsubscribe, with `WaitEnd::Deadline` answering
  `EAGAIN`. The four receive parks and the `accept(2)` park call it. The TCP
  send park is bounded by `send_deadline` and, on expiry, reports the bytes it
  did move (a partial push is a completed `send(2)`, Linux's own rule); the UDP
  send takes `min(send_deadline, drain_deadline)`.
* `src/net/socket.rs`'s `install_accepted` takes the listener's
  `entry.opts.rcvtimeo` — the inheritance above, carried rather than assumed.
* `src/net/unix.rs` — `UnixState`/`UnixSock` keep the pair,
  `fn unix_deadline(tv) -> Option<u64>` is the same arithmetic for this
  module's parks, `wait_for_dgram` is bounded (`VfsError::Again` on expiry),
  and `AcceptStep` gained `TimedOut` so a listener's exhausted bound answers
  `EAGAIN` rather than `EINTR`.
* `src/vfs/pipe.rs` — a `socketpair`'s `DuplexEnd` keeps its own two pairs in
  `AtomicU64`s (each end is its own socket, Linux's per-socket rule), and
  `wait_channel`/`channel_peek` bound their parks by them.

Named divergences, all in the direction of refusing less than Linux does: the
rounding is applied by the same `normalise_timeval` §7.9t introduced (so
`EDOM` and the carry are shared, not re-derived), and a `SO_RCVTIMEO` on a
socket whose peer is gone still answers end-of-file before the bound — the
bound decides a wait, not an answer that already exists.

### Pin, gates, counterfactual

`user/tests/src/bin/net/t-sock-timeout.rs` — 25 claims: the fresh default, the
sub-millisecond set and its read-back, four explicit-bounded receives with a
`150..1100 ms` window (`EAGAIN`, the timing, a datagram inside the window, the
second wait), the 4-byte refusal, the truncated get with `len == 8`,
`{0,1000000}` -> `EDOM`, `{0,999999}` -> `{1,0}`, `{0,0}` reads back unset, the
loopback listener+client+accept trio, the send timeout's 16-byte value and its
`EAGAIN` at expiry, the listener's accept timeout, and the inheritance. Host
reference `MPOS_ON_HOST=1 ./target/x86_64-unknown-linux-gnu/debug/t-sock-timeout`
-> 25/25, `PASS`.

Gates: x86_64 `verdict pass=248 fail=0`, `mpos-kunit 35 passed, 0 failed`,
`X-EXIT=0`; aarch64 `verdict pass=247 fail=0`, kunit 35, `A-EXIT=0`. Host lib
720, `cargo test -p mpos-xtask` 146, `cargo xtask depgraph` within the ratchet,
`cargo fmt --all -- --check` clean.

The counterfactual (`park_with_timeout` ignoring the deadline, and the unix
parks back to `block_until_interruptible`) reddens exactly **seven** claims and
no others: the three receive claims, the two send claims and the two accept
claims — while every storing claim (`read-back`, `EDOM`, the rounding, the
truncation, the inheritance) stays green, which is the split this item is
about. A first attempt at the counterfactual could not be read at all: a wait
that never expires parks the program until its own 120 s budget kills it, so it
reports as `=== FAIL t-sock-timeout timeout=120s` with no claim named. The
distinguishing claims therefore run inside a **bounded child**
(`blocking_answer(f, bound_ms)`, the `t-uevent-doors` shape) so a regression
answers `EAGAIN`-or-nothing within a second and names itself.

## §4.8 A socket's option names answer what the socket is, or refuse the name — DONE (2026-11-01)

`getsockopt(2)` on an IP socket ended in `_ => 0`: every name this stack did not
model answered **zero**. That is the same violation §7.9s fixed on the
device-event socket one door over — *a shape that looks finished while doing
less*: a zero is a claim that the socket was told a value, and nobody stored
one. A caller that asks `SO_DOMAIN` and reads 0 learns the socket is
`AF_UNSPEC`, which is not a domain it can use.

### What Linux 7.2.11 answers (measured; ``)

The value a *modelled* name reports, on a `SOCK_DGRAM` socket:

| name | answer | note |
|---|---|---|
| `SO_TYPE` | 2 (`SOCK_DGRAM`) | 1 on a stream socket |
| `SO_DOMAIN` | 2 (`AF_INET`) | 16 for a netlink socket (§7.9s) |
| `SO_PROTOCOL` | 17 (`IPPROTO_UDP`) | 6 (`IPPROTO_TCP`) on a stream socket |
| `SO_ACCEPTCONN` | 0 | 1 only once the socket listens |
| `SO_ERROR` | 0 | true: nothing is pending |

The refusal rule is one question — *does this socket's protocol stack have this
level?* — answered per door (`m.c`, `l.c`):

| level | datagram socket | stream socket |
|---|---|---|
| `SOL_SOCKET` (1), unknown name | `ENOPROTOOPT` | `ENOPROTOOPT` |
| `SOL_IP` (0), unknown name | `ENOPROTOOPT` | `ENOPROTOOPT` |
| `SOL_UDP` (17), unknown name | `ENOPROTOOPT` | `EOPNOTSUPP` |
| `SOL_TCP` (6), unknown name | `EOPNOTSUPP` | `ENOPROTOOPT` |
| an unused level (999), unknown name | `EOPNOTSUPP` | `EOPNOTSUPP` |

The `set(2)` door answers `ENOPROTOOPT` for **both** classes — a foreign level
included — which is the one place the two doors differ. `set(2)` of a read-only
identity name (`SO_TYPE`, `SO_DOMAIN`, `SO_PROTOCOL`, `SO_ACCEPTCONN`,
`SO_ERROR`) is `ENOPROTOOPT` on every socket.

### Served shape

`handle_getsockopt`'s IP branch grew the four identity rows (`SO_DOMAIN` from
the entry's `family`, `SO_PROTOCOL` from its `protocol`, `SO_ACCEPTCONN` from
whether the channel is a listener) and `unknown_option_answer(level,
unknown_level_is_unsupported(typ, level))` as its tail — `ENOPROTOOPT` when the
socket has the level, `EOPNOTSUPP` when it does not. `handle_setsockopt` refuses
the five read-only identity names and a foreign level before the store, both
`ENOPROTOOPT` (the `set` door's own asymmetric answer).

### Named divergence

`set(2)` of an **unknown name under a level the socket does have** still answers
0 (accepted and forgotten), where Linux answers `ENOPROTOOPT`. Making it strict
would need Linux's whole per-level name table: a partial allow-list is *stricter*
than Linux for every real name it failed to list, and that is the failure that
stops a program's setup — `SO_TIMESTAMP`, `SO_RCVLOWAT`, `SO_OOBINLINE` and the
`SOL_IP`/`SOL_TCP` tuning names are all real. The read door is strict, so a name
accepted here is never read back as a stored value; the leniency has one
direction and no false claim. Pinned as a divergence by absence, with the reason
written at the claim site.

### Pin, gates, counterfactual

`user/tests/src/bin/net/t-sockopt-names.rs` (23 claims) — the identity rows on both
socket types, the two refusal classes on both doors, a modelled name still
answering, and a stream socket's own transport level refusing an unknown name.
Host run 23/23 `ok` against Linux 7.2.11.

Gates: x86_64 `verdict pass=249 fail=0`, aarch64 `pass=248 fail=0`, `mpos-kunit
35 passed, 0 failed` on both. Counterfactual (the identity rows back to zero and
the tail back to `_ => 0`): exactly **seven** distinguishing claims red — the
datagram domain, the `SOL_SOCKET` and `SOL_IP` refusals, both `EOPNOTSUPP`
classes, the stream socket's own-level refusal, and the unused level — with the
modelled-name claim still green. Restored byte-exact (`diff -q`).
