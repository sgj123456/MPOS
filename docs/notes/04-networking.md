# §4 Phase 4: Networking Enhancements (Medium Priority)

Part of the split `docs/notes/` evidence library — routing for every `§N.M` pointer is in
[index.md](index.md). Section numbers are unchanged from the original `NOTES.md`.

## Phase 4: Networking Enhancements (Medium Priority)

### 4.1 AF_UNIX Domain Sockets — **ANSWERED** (SOCK_STREAM)

The path family is real: `src/net/unix.rs` carries `socket(AF_UNIX, SOCK_STREAM)` through `bind` (which creates a genuine `S_IFSOCK` node in ramfs, visible to `stat`/`ls -l`/`find`, and `open` on which answers `ENXIO`), `listen` with a …

#### 4.1.1 The abstract namespace — **SERVED** (2026-10-13)

It used to answer `EINVAL`, and the reason was written down in the module header: it "has no filesystem node, hence no part of this design that would hold it, and **no target daemon reaches for it**". The last clause is what retired the …

_Anchors:_
- `EINVAL` here where Linux ignores them" - is **gone** (§4.1.5): the `EINVAL`
- (§7.4's Mesa chain) and are untouched.

#### 4.1.2 `MSG_PEEK` and `MSG_TRUNC` on the receive doors — **SERVED** (2026-10-20)

Both flags used to answer `EOPNOTSUPP` on every unix receive door, and the module's own comment carried the reason: a pipe could not look at its front without taking it. The flags are what a supervisor composes with - peek to see whether a …

#### 4.1.3 A named `SOCK_SEQPACKET` connection keeps its messages — **SERVED** (2026-10-21)

The one divergence left in the family until item 78: a listener at a path (or an abstract name) handed `accept` a `DuplexEnd` byte channel, so the connection the family calls "message boundaries over a stream" carried a byte stream. A …

#### 4.1.4 A send's destination is the socket type's rule — **SERVED** (2026-10-21)

Item 78's named residual was two rules wearing one sentence. Both message families answered `EISCONN` when a connected socket's send named a destination; Linux decides by the type, and a connected *datagram* socket does the opposite of a …

#### 4.1.5 A path's bytes after its terminator are the caller's storage — **SERVED** (2026-10-22)

§4.1.1's last named divergence, and the one shape a socket library gets wrong by refusing rather than by omitting. Linux's `unix_mkname` is `strnlen(sun_path, len)` over the caller's `addrlen`: a path **ends** at the first NUL, and …

#### 4.1.6 A socket's address is three answers, and `getpeername` is the connect's record — **SERVED** (2026-10-22)

`getsockname`/`getpeername` answered one thing for every socket that had no name - `AF_UNIX` plus an empty path, three bytes - and that single answer was wrong in three different directions. Linux keeps the *address* on the socket …

#### 4.1.7 A second `connect` moves a datagram's peer, and the name is resolved before it is refused — **SERVED** (2026-10-22)

`connect` on a unix socket answered `EISCONN` whenever the socket already had a peer, whatever its type. Linux decides by type, and asks the *name's* question first: a datagram socket may connect as often as it likes and each connect moves …

#### 4.1.8 `listen` is the named call, and a connected socket is not a listener — **SERVED** (2026-10-22)

`listen` accepted anything that was not a datagram socket: a fresh, unbound stream socket opened an accept queue nothing could ever reach. Linux's `unix_listen` asks the socket's **address** first and answers `EINVAL` when there is none …

#### 4.1.9 `shutdown` is a flag on the socket, not a handshake with a peer — **SERVED** (2026-10-22)

`shutdown` on a unix socket answered `ENOTCONN` when there was no channel. Linux's `unix_shutdown` never asks: it sets a flag on the socket and returns 0, so an unconnected stream socket, a listener and a datagram socket all succeed, and …

#### 4.1.10 The "implicit rendezvous" was never Linux's shape — **CORRECTED** (2026-10-22)

This module's header carried a divergence since the family was written: "a bound *stream* socket that was never `listen`ed answers `ECONNREFUSED`; Linux's implicit rendezvous at a socket nobody listened on is state this kernel declines to …

_Anchors:_
- **What this is worth recording as**: the trap `AGENTS.md` §5 names - "a recorded

#### 4.1.11 `accept`'s `addr` is the connector's name, not the listener's — **SERVED** (2026-10-22)

`accept` wrote the **listener's** bound path into the caller's address buffer. Linux writes the **connector's** name there: it is the answer to "who just connected", and a server that reads its own address back concludes every client is …

#### 4.1.12 A peer's close is a hang-up, not silence — **SERVED** (2026-10-21)

OpenRC's `udev-settle` service is the boot this cost. `udevadm settle` sends udevd a control ping over a connected `AF_UNIX` `SOCK_SEQPACKET` socket and then `poll`s that connection for a readable event, with the settle timeout as its …

_Anchors:_
- **Named, not served**: the send side of the same close, which is §4.1.13.

#### 4.1.13 The write side of a close: `EPIPE` and the `SIGPIPE` behind it — **SERVED** (2026-10-21)

§4.1.12 made a peer's close **visible** to a reader. The sender half was still wrong: a seqpacket `send` to the dead peer answered `ENOTCONN`, a plain `socketpair` stream's write answered `EPIPE` but raised nothing, and this kernel raised …

_Anchors:_
- * **a blocked signal is pending** when the call answers `EPIPE`, and its
- `MSG_NOSIGNAL` pair, the blocked-then-unblocked sequence, `writev`/`splice`/

### 4.2 ICMP Improvements — **DONE**

`socket(AF_INET, SOCK_RAW, IPPROTO_ICMP)` is served by a raw smoltcp socket (`alloc_socket` → `add_raw` + `ip_to_smoltcp_protocol`), giving `ping` its echo request/reply path; the `t-udp` resolver test exercises the raw/UDP read path. The …

### 4.3 TCP: the loopback, the listener, and the options — **DONE**

Three things live in this section, and all three are served: the **loopback** (4.3.1), **`listen`/`accept`** (4.3.2), and the **socket options** (4.3.3) - `TCP_NODELAY`, `SO_KEEPALIVE`, `SO_REUSEADDR`'s bind arbitration, `SO_LINGER`'s …

#### 4.3.1 The loopback is a real wire — **DONE**

`lo` used to be a name the link dump filled in: `rtnl` reported `127.0.0.1/8` because a reader expects it there, and a segment sent to that address left by the NIC and was never seen again. It is now an interface over **smoltcp's own …

#### 4.3.2 `listen` and `accept` — **DONE**

smoltcp has no listening socket: a `tcp::Socket` is *one* connection, and one that completes a handshake stops listening. Its own `listen` doc points at the answer - a pool, re-listed as each connection completes - so a listener here is a …

#### 4.3.3 The options — **SERVED** (a stream's receive buffer is its window; a datagram's is its queue, measured 2026-10-28)

_Anchors:_
- **2048** — 4096
- **32768** — 65536
- **262144** — 524288

`setsockopt`/`getsockopt` are no longer a no-op: each socket's registry `Entry` carries a `SockOpts`, and the common options round-trip with the correct ABI — `SO_REUSEADDR`, `SO_KEEPALIVE`, `SO_SNDBUF`, `SO_RCVBUF`, `TCP_NODELAY` …

_Anchors:_
- 2048 — 4096
- 32768 — 65536
- 262144 — 524288

#### 4.3.3.1 A datagram's receive buffer is its queue — **DONE** (2026-10-28)

_Anchors:_
- **1024** — 2304
- **2048** — 4096
- **4096** — 8192
- **16384** — 32768
- **65536** — 131072

The number was already Linux's; it was not yet about the queue. A datagram socket's `SO_RCVBUF` is the memory its receive queue is allowed to spend, and Linux spends it per datagram on the skb's truesize (payload plus its own overhead). …

_Anchors:_
- 1024 — 2304
- 2048 — 4096
- 4096 — 8192
- 16384 — 32768
- 65536 — 131072
- Full record: `docs/uapi/` §5.2, item 58's boundary.

#### 4.3.4 `close(2)`, and the teardown the descriptor could not wait for — **DONE**

Measured rather than assumed: a plain `close(2)` reached `net::free_entry`, which called `sockets.remove(handle)` on the spot, while smoltcp only puts the `FIN` out from its poll loop after the socket is marked closing (`shutdown(2)` did …

### 4.4 Netlink Write Operations — **DONE**

The write side is real: `ip addr add/del`, `ip route add/del/replace`, `ip link set eth0 up|down|mtu N|name X` are parsed (`ifaddrmsg`/`rtmsg`/ `ifinfomsg` + `rtattr` walks) and applied to the live stack - smoltcp's own address and route …

#### 4.4.1 The receive doors look without taking — **SERVED** (2026-10-21)

Item 76 closed `AF_UNIX`'s receive flags and named the families beside it. Two of those were reading the flag word as nothing at all, and one of the two is this section's: **netlink**. `recvfrom` and `recvmsg` on a `NETLINK_ROUTE` socket …

### 4.5 `AF_PACKET` — the link layer as a socket — **CLOSED**

The kernel had been the last word on the machine's address with no door for userland to overrule it: `10.0.2.15` was a boot-time constant and `EAFNOSUPPORT` was the answer to every client that wanted to negotiate one. `src/net/packet.rs` …

## 4.6 A datagram's size line, and the link's line under it — **DONE** (2026-10-30)

The datagram family carried one wrong number for a long time: `sendto` answered `EMSGSIZE` for anything wider than this kernel's own 16 KiB datagram ring (`src/net/mod.rs`'s `UDP_PAYLOAD_BYTES`), so a 20 000-byte telemetry frame was …

_Anchors:_
- FAILED: the poll after injecting 0x5a gave Some(109)` — re-run cleared it, §12.4a).
- (named in `docs/uapi/` §5.1 item 58; the refusal is Linux's no-fragment shape,

## 4.7 A socket's receive and send timeout bounds the wait — **DONE** (2026-11-01)

`SO_RCVTIMEO`/`SO_SNDTIMEO` were stored and read back on every family, and **steered no wait at all**: `recv(2)` on a socket with a 0.2 s receive timeout parked forever instead of answering `EAGAIN` at 200 ms. The value was a number the …

### What Linux does (7.2.11, measured on the host)

`a.c` and `b.c`, unbuffered stdout, every answer timed with `CLOCK_MONOTONIC` around the call.

### What this kernel now does

Four parks gained a deadline, and the deadline is Linux's answer rather than a new policy:

### Pin, gates, counterfactual

`user/tests/src/bin/net/t-sock-timeout.rs` — 25 claims: the fresh default, the sub-millisecond set and its read-back, four explicit-bounded receives with a `150..1100 ms` window (`EAGAIN`, the timing, a datagram inside the window, the …

## §4.8 A socket's option names answer what the socket is, or refuse the name — DONE (2026-11-01)

`getsockopt(2)` on an IP socket ended in `_ => 0`: every name this stack did not model answered **zero**. That is the same violation §7.9s fixed on the device-event socket one door over — *a shape that looks finished while doing less*: a …

### What Linux 7.2.11 answers (measured; ``)

The value a *modelled* name reports, on a `SOCK_DGRAM` socket:

### Served shape

`handle_getsockopt`'s IP branch grew the four identity rows (`SO_DOMAIN` from the entry's `family`, `SO_PROTOCOL` from its `protocol`, `SO_ACCEPTCONN` from whether the channel is a listener) and `unknown_option_answer(level …

### Named divergence

`set(2)` of an **unknown name under a level the socket does have** still answers 0 (accepted and forgotten), where Linux answers `ENOPROTOOPT`. Making it strict would need Linux's whole per-level name table: a partial allow-list is …

### Pin, gates, counterfactual

`user/tests/src/bin/net/t-sockopt-names.rs` (23 claims) — the identity rows on both socket types, the two refusal classes on both doors, a modelled name still answering, and a stream socket's own transport level refusing an unknown name. …

