# UAPI §5.2

Part of the split `docs/uapi/` inventory — index and reading rules in [index.md](index.md).
Section numbers are unchanged from the original `UAPI.md`.

### 5.2 Small, measured, and not yet landed

- **A socket's option names answer what the socket is, or refuse the name.** **Landed
  2026-11-01** (`docs/uapi/` §5.1 item 172, `docs/notes/` §4.8). `getsockopt(2)` on an IP
  socket ended in `_ => 0`, so an unmodelled name answered zero - a claim that the socket had
  been told a value nobody stored. Measured on Linux 7.2.11 first
  (`o.c/g.c/m.c/l.c/t.c`): the socket answers what it *is* (`SO_TYPE` 2/1,
  `SO_DOMAIN` 2, `SO_PROTOCOL` 17/6, `SO_ACCEPTCONN` 0 until it listens, `SO_ERROR` 0), and
  an unmodelled name is refused by whether the socket's protocol stack has that level -
  `ENOPROTOOPT` when it does, `EOPNOTSUPP` when it does not; the `set` door is `ENOPROTOOPT`
  for both, and refuses a read-only identity name. Served by four identity rows plus
  `unknown_option_answer`/`unknown_level_is_unsupported`; named divergence: `set` of an
  unknown name under a level the socket *has* is still accepted, because a partial allow-list
  would be stricter than Linux for the real names it omits. Pin **`t-sockopt-names`, 23
  claims**; counterfactual reddens exactly seven.

- **A socket's timeout bounds the wait, and every family keeps it.** **Landed 2026-11-01**
  (`docs/uapi/` §5.1 item 171, `docs/notes/` §4.7). `SO_RCVTIMEO`/`SO_SNDTIMEO` were stored,
  read back, and consulted by nothing: a `recv` on a socket with a 200 ms bound parked until
  the peer spoke. Measured on Linux 7.2.11 first (`a.c/b.c`): a 16-byte
  `struct timeval` whose `tv_usec` is rounded **up** to the next millisecond with carry
  (`{0,999999}` -> `{1,0}`) and refused as **`EDOM`** outside its unit; `{0,0}` is *no bound*;
  the bound ends an empty `recv`/`read`/`recvfrom`/`recvmsg` at 207-209 ms with `EAGAIN` and
  yields to an arrival inside the window; it bounds `accept` (207 ms) and the accepted socket
  **inherits** the listener's value; it bounds the send side (refused at 620 ms against a
  peer that never reads); it is per socket (a second empty receive waits it out again); and
  `AF_UNIX`/`socketpair` answer the same (257 ms). Served on all four shapes - IP, accepted,
  unix, `socketpair` - by one `park_with_timeout` plus `UnixState`'s pair and each
  `DuplexEnd`'s own. Pin **`t-sock-timeout`, 25 claims**; the distinguishing waits run in a
  bounded child, because a wait that never expires is killed at the program's 120 s budget
  and names no claim. Gates x86_64 `pass=248` / aarch64 `pass=247`, kunit 35 both; the
  counterfactual reddens exactly the seven wait claims and leaves every storing claim green.

- **A child inherits its parent's signal table, and `exec` resets only the caught slots.**
  **Landed 2026-10-21** (`docs/uapi/` §5.1 item 96) - `fork`/`clone` started every process
  at `SIG_DFL`, which is why `clone3`'s `CLONE_CLEAR_SIGHAND` was refused `EOPNOTSUPP`;
  `exec` also wiped an ignored disposition and the pending set. Measured on Linux 7.2.11
  first (`docs/notes/probes/probe_sig_inherit.c`, `docs/notes/probes/probe_altstack_fork.c`): a fork
  child carries the handler, `SIG_IGN`, blocked mask and alternate stack; after an exec a
  caught handler is `SIG_DFL`, `SIG_IGN` stays, the mask and a pending blocked signal
  cross, and the old alternate stack is gone; `clone3` hands the handler down and the
  flagged child starts at `SIG_DFL`; `CLEAR|SIGHAND` is `EINVAL`. Pins:
  **`t-signal-inherit`, 12 claims**, and **`t-clone3` 37 -> 40**; the counterfactual is 4
  of 12 red by name. The change also exposed a 16 KiB release stack too small for
  `spawn_copy`'s ~13.8 KiB frame; the release stack is 32 KiB now. Gate: x86_64 stage 1
  1074/0, `pass=197 fail=0`; aarch64 `pass=196 fail=0`; `mpos-kunit` 32/0 on both.

- **A peer's close is a hang-up, not silence, and a message socket's read after it is 0.**
  **Landed 2026-10-21** (`docs/uapi/` §5.1 item 95). The boot it cost was OpenRC's
  `udev-settle`: `udevadm settle` polls a connected `SOCK_SEQPACKET` control socket,
  udevd closes, and Linux answers `POLLIN|POLLHUP` at once where this kernel's client slept
  out the 120-second default at `* Waiting for uevents to be processed ...`. Measured on
  Linux 7.2.11 first (`docs/notes/probes/probe_unix_close.c`, `probe_seq_send_close.c`):
  `socketpair` and named ends, stream and seqpacket alike, answer poll `0x011`, epoll
  `0x11`, `recv` 0 and a seqpacket `send` `EPIPE`; a datagram's dead peer is the contrast -
  `POLLOUT` alone, `recv` `EAGAIN`, `send` `ECONNREFUSED` (`probe_dgram_close.c`).
  Pins: **`t-unix-close`, 19 claims**, wakes 99/97 ms against a 100 ms child and a 5 s
  patience; the counterfactual (gone-peer predicate removed) is 7 of 19 red, wakes at
  4997/5000 ms. Gate: x86_64 stage 1 1073/0, stage 2 `pass=196 fail=0`, `mpos-kunit` 32/0;
  the image reaches `mpos login:` 3.7 s after QEMU starts. Named: the send side is item 97,
  which corrected this bullet's first draft - a seqpacket `send` is `EPIPE` without
  `SIGPIPE`.

- **A write to a broken channel is `EPIPE`, and the `SIGPIPE` Linux raises behind it.**
  **Landed 2026-10-21** (`docs/uapi/` §5.1 item 97). The sender's half of item 95: a
  seqpacket `send` to a dead peer was `ENOTCONN`, a stream's write raised nothing, and no
  broken channel generated `SIGPIPE` at all. Measured on Linux 7.2.11 first
  (`docs/notes/probes/probe_sigpipe.c, docs/notes/probes/probe_sigpipe2.c, docs/notes/probes/probe_sigpipe3.c, docs/notes/probes/probe_sigpipe4.c`): a pipe, a `SOCK_STREAM` pair and a listener's
  send answer `EPIPE` **and run the handler before the call returns** (`si_code`
  `SI_USER`); a seqpacket pair answers `EPIPE` **silently** and remembers; a connected
  datagram answers `ECONNREFUSED` **once** and forgets, then `ENOTCONN`; an unconnected
  socket is `ENOTCONN`. `MSG_NOSIGNAL` keeps the errno and drops the signal, a blocked
  signal waits pending, `writev`/`splice`/`sendfile` raise once, and a partial write
  answers its count (a pipe also raises; a stream does not). Pin: **`t-sigpipe`, 32
  claims**; counterfactual (the primitive a no-op) **10 of 32 red** by name, every one a
  signal claim. Gate: x86_64 `pass=198 fail=0`; aarch64 `pass=197 fail=0`; `mpos-kunit`
  32/0 on both. Named: a TCP reset's first write is `ECONNRESET` on Linux and `EPIPE`
  here; vsock's signal half is unmeasured.

- **A named `SOCK_SEQPACKET` connection keeps its message boundaries, and its messages carry
  their descriptors.** **Landed 2026-10-21** (`docs/uapi/` §5.1 item 78) - the one divergence
  left in the AF_UNIX family: a listener's accepted pair used to be a `DuplexEnd` byte
  channel, so a type named "message boundaries over a stream" carried a byte stream for
  exactly the connections reached by a name. Measured on Linux 7.2.11 first
  (`probe_unix_seqpacket.c/probe_unix_seqpacket2.c/probe_unix_seqpacket3.c`): 3 then 5 bytes read back as 3 then 5, a 4+4+2
  `sendmsg` chain is one message of 10, a short read discards the rest, `MSG_TRUNC` returns
  the message's own length while `MSG_PEEK` leaves it, a zero-length send is a message while
  `read(fd, buf, 0)` is a no-op, and `SCM_RIGHTS` rides the message. Pins:
  **`t-unix-seqpacket`, 58 claims**; `t-unix-dgram`'s claim now says "listens". Gate: x86_64
  `pass=193 fail=0`, aarch64 `pass=192 fail=0`, `mpos-kunit` 32/0 on both. Named and served
  by item 79: `sendto` with a destination on a connected seqpacket socket answered `EISCONN`
  where Linux sends; item 79 adds eight claims here (58 -> 66) and six to `t-unix-dgram`.
  Item 80: a datagram's path naming a live socket of another type is `EPROTOTYPE` (abstract
  names stay `ECONNREFUSED`; `t-unix-dgram` 49 -> 57). Item 81: a seqpacket socket with no
  peer answers `ENOTCONN` on `write` and every `sendto`/`sendmsg` (it used to be `ENOTSOCK`);
  `t-unix-seqpacket` 69 -> 88.

- **Netlink's and `AF_PACKET`'s receive doors look without taking, and a truncated answer
  names its own length.** **Landed 2026-10-21** (`docs/uapi/` §5.1 item 77) - item 76's named
  residual on the two families that ignored the flag word. `NETLINK_ROUTE`'s `recvfrom` and
  `recvmsg` popped the front answer whatever `MSG_PEEK` said and returned the copy whatever
  `MSG_TRUNC` said, the uevent socket's `recvmsg` did the same, and every `AF_PACKET` door
  refused `MSG_PEEK` with `EOPNOTSUPP`. Measured on Linux 7.2.11 first
  (`docs/notes/probes/probe_netlink_peek.c`, `docs/notes/probes/probe_packet_peek.c`): a peek answers and
  leaves the front, a short receive answers 8 and consumes, and `MSG_TRUNC` returns the
  answer's **own** length (3020 through 8 bytes) with `msg_flags` reporting the cut unasked;
  for `AF_PACKET`, 8 bytes of a 16-byte frame answers 16 under the flag and 8 without it.
  Pins: `t-netlink` 14 new claims, `t-uevent` 5, `t-dhcp` 4 (external group), and one
  `mpos-link` unit test. Gate: x86_64 `pass=192 fail=0`, aarch64 `pass=191 fail=0`,
  `mpos-kunit` 32/0 on both. Named: the **vsock** family, measured and not served -
  `probe_vsock_recv.c`: serves a peek (10 of 10, still queued) and **ignores**
  `MSG_TRUNC` (4 of 10 answers 4 and consumes), uses the **whole** iovec chain (4+4+2 answers
  10), answers 0 for a zero-length room, and leaves a short room's remainder queued. The
  sweep's machine has no vsock peer to pin a peek against; the chain and zero-length room are
  the next item's work.

- **A device-event socket answers on every receive door, not only `recvmsg`.**
  **Landed 2026-10-31** (`docs/uapi/` §5.1 item 165). On a `NETLINK_KOBJECT_UEVENT` socket,
  `recv(2)`, `recvfrom(2)` and `read(2)` answered **`EBADF`** on a descriptor the process had
  just bound - only `recvmsg(2)` served the family, because `handle_recvfrom` had branches for
  the route family, packet, unix, channel and vsock sockets and then fell through to the IP
  registry (which answers `EBADF` for a kobject handle), while `handle_recvmsg` alone asked
  `crate::uevent::exists`. Measured on Linux 7.2.11 first (``): all
  three doors answer the announcement (156 bytes each), an empty queue is `EAGAIN` on each
  when the caller asked not to wait, and a blocking door is woken by an event 300 ms later.
  Served now: `recvfrom_netlink` - the same queue, the same `sockaddr_nl` source (kernel:
  port 0 on group 1), the same park, `MSG_PEEK`/`MSG_TRUNC` honoured. Pin
  **`t-uevent-doors`, 11 claims**; counterfactual 8 claims red with both `recvmsg` claims
  green. Divergence named rather than served: the socket's park registers on the caller's
  network namespace's stack while the bus wakes the machine's, which a NIC-less boot showed
  costs one scheduling cycle and nothing observable.

- **AF_UNIX's receive doors look without taking, and a datagram's `MSG_TRUNC` is its own
  length.** **Landed 2026-10-20** (`docs/uapi/` §5.1 item 76) - the AF_UNIX half of the
  `MSG_PEEK` bullet below. Both flags used to be refused `EOPNOTSUPP` on every unix door.
  Measured on Linux 7.2.x first (`probe_unix_peek.c/probe_unix_peek2.c/probe_unix_peek3.c/probe_unix_peek4.c/probe_unix_peek5.c/probe_unix_peek6.c/probe_unix_peek7.c`): a stream peek
  copies without taking and is repeatable; a stream's `MSG_TRUNC` changes nothing; a datagram
  peek leaves the front message and reports its own length under `MSG_TRUNC`, while a
  zero-length non-peek receive consumes; `recvmsg` sets `MSG_TRUNC` in `msg_flags` unasked;
  and a peeked `SCM_RIGHTS` record installs its descriptors and stays queued for the read that
  installs a second set. Pin: **`t-unix-peek`**, 63 claims, plus two `vfs::pipe` host tests.
  Counterfactual (the four refusals back): `pass=191 fail=1`, only `t-unix-peek` red, 18 of
  its claims by name. Gate: x86_64 `pass=192 fail=0`, aarch64 `pass=191 fail=0`, `mpos-kunit`
  32/0 on both. Named: vsock's peek and its first-segment `recvmsg`, and a zero-byte stream
  handover being receivable through `recvmsg` here where Linux answers `EAGAIN` (the existing
  `empty_handover` trade).

- **A `sockaddr_un` path ends at its first NUL, and the bytes after it are the caller's
  storage.** **Landed 2026-10-22** (`docs/uapi/` §5.1 item 82) - the last divergence §4.1.1
  carried, and an error rather than a gap: `bind`/`connect`/`sendto` answered `EINVAL` for
  an address Linux serves. Measured on Linux 7.2.11 first
  (`docs/notes/probes/probe_unix_path_tail.c`): `bind` with `"abc"` + NUL + `"XYZ"` succeeds and
  `getsockname` answers `family + "abc" + NUL` (six bytes); a 108-byte field with no NUL is
  taken whole and reported as **111** bytes; a `connect` with the trailing bytes reaches that
  listener and `"abc"` alone does not. Pin: **`t-unix`**, 74 → 80 claims. Gate: x86_64
  `pass=193 fail=0`, aarch64 `pass=192 fail=0`, `mpos-kunit` 32/0 on both. Named: the path
  half is still a `String`, so a non-UTF-8 path is refused here; `addrlen` past the struct
  is still `EINVAL`.

- **A socket's address is three answers, and `getpeername` is the connect's record.**
  **Landed 2026-10-22** (`docs/uapi/` §5.1 item 83). Measured on Linux 7.2.11 first
  (`probe_unix_unnamed.c`, `probe_unix_names{,2}.c`,
  `probe_unix_accepted_name.c`, `probe_unix_bind_after.c`, `probe_unix_from.c`,
  `probe_unix_noname_bytes.c`): an unbound socket (and a `socketpair` end) answers the bare
  family, two bytes, while binding the empty path answers three; `getpeername` is `ENOTCONN`
  for every unconnected shape and the listener's bound path on a connected client; an
  accepted end inherits the listener's address, so a second `bind` there is `EINVAL`; both
  names survive `unlink` and the peer's close; and a delivery from an unbound sender reports
  `addrlen` **0** with no byte written. Pin: **`t-unix`** 80 → 90 claims, plus
  `t-unix-dgram`'s unnamed-sender claim and `t-unix-rustix`'s `getpeername`. Gate: x86_64
  `pass=193 fail=0`, aarch64 `pass=192 fail=0`, `mpos-kunit` 32/0. Named: a socket handed
  over by `SCM_RIGHTS` was not measured.

- **A second `connect` moves a datagram's peer, and the name is resolved before it is
  refused.** **Landed 2026-10-22** (`docs/uapi/` §5.1 item 84). Measured on Linux 7.2.11
  first (`probe_unix_reconnect.c/probe_unix_reconnect2.c/probe_unix_reconnect3.c/probe_unix_reconnect4.c/probe_unix_reconnect5.c`, `probe_unix_dgram_connect.c`,
  `probe_unix_selfconnect.c`, `probe_unix_connect_order{,2}.c`): a datagram's second connect
  moves the peer, and a refused reconnect (dead name, wrong-type name, family-only address)
  leaves the previous one; a stream/seqpacket second connect is `EISCONN` (106) but only
  after the name resolves, so a dead path is `ENOENT` (2); a listening socket's own connect
  is `EINVAL` (22) and a bound but unlistening one's is `ECONNREFUSED` (111); a connect to a
  non-socket is `ECONNREFUSED` at 0666 and `EACCES` at 0000. Pins: **`t-unix-dgram`** 57 → 60 and
  **`t-unix`** 90 → 91. Gate: x86_64 `pass=193 fail=0`, aarch64 `pass=192 fail=0`,
  `mpos-kunit` 32/0. Counterfactual: `pass=192 fail=1`, the second-connect claim red with
  `EISCONN`.

- **`listen` is the named call, and a connected socket is not a listener.** **Landed
  2026-10-22** (`docs/uapi/` §5.1 item 85). Measured on Linux 7.2.11 first
  (`probe_unix_listen.c/probe_unix_listen2.c`): an unbound `SOCK_STREAM`/`SOCK_SEQPACKET` is
  `EINVAL` (22); a bound or abstract-bound one is 0, as is a second `listen`; a connected or
  accepted end is `EINVAL`; a datagram socket is `EOPNOTSUPP` (95). Pin: **`t-unix`** 91 →
  96. Gate: x86_64 `pass=193 fail=0`, aarch64 `pass=192 fail=0`, `mpos-kunit` 32/0.
  Counterfactual: `pass=192 fail=1`, the two unbound claims red.

- **`shutdown` is a flag on the socket, not a handshake with a peer.** **Landed 2026-10-22**
  (`docs/uapi/` §5.1 item 86). Measured on Linux 7.2.11 first
  (`probe_unix_shutdown.c`): an unconnected `SOCK_STREAM`, a listener, an
  unconnected datagram and a connected socket of every type answer 0 for all three
  directions; only `how` outside `0..=2` is `EINVAL` (22). Pin: **`t-unix`** 96 → 99. Gate:
  x86_64 `pass=193 fail=0`, aarch64 `pass=192 fail=0`, `mpos-kunit` 32/0. Counterfactual:
  `pass=192 fail=1`, the two unconnected claims red.

- **The "implicit rendezvous" was never Linux's shape.** **Corrected 2026-10-22**
  (`docs/uapi/` §5.1 item 87). Measured on Linux 7.2.11
  (`probe_unix_unlistened.c/probe_unix_unlistened2.c`): `SO_ACCEPTCONN` is 0, `connect` is
  `ECONNREFUSED` (111) until `listen`, a seqpacket answers the same, and a bound datagram
  connects without `listen`. Both machines already agreed; the record and two test claims
  were the only thing wrong.

- **`accept`'s `addr` is the connector's name, and its two pointers are asked separately.**
  **Landed 2026-10-22** (`docs/uapi/` §5.1 item 88). Measured on Linux 7.2.11 first
  (`probe_unix_accept3.c`, `probe_unix_accept{,2,4,5}.c`): an unbound client
  reports `addrlen` **2**; a bound one reports its path; a 4-byte room still reports the
  needed length; a NULL `addr` is served with `addrlen` untouched; a NULL `addrlen` beside a
  real `addr` is `EFAULT` (14). Pin: **`t-unix`** 99 → 106. Gate: x86_64 `pass=193 fail=0`,
  aarch64 `pass=192 fail=0`, `mpos-kunit` 32/0. Counterfactuals: the listener's name put
  back reds both address claims; the old pointer condition reds the `EFAULT` claim.

- **Real `MSG_PEEK` over TCP/UDP is served, and `MSG_TRUNC` is the message's own length.**
  **Landed 2026-10-20** (`docs/uapi/` §5.1 item 72). The §5.3 bullet it replaced said the flag
  was refused `EOPNOTSUPP`; smoltcp's `tcp::peek`/`udp::peek` already existed, and what was
  missing was reading the flag word. Measured on Linux 7.2.x first
  (`probe_msg_peek.c/probe_msg_peek2.c/probe_msg_peek3.c/probe_msg_peek4.c`): a UDP peek does not consume, a short one leaves the
  datagram whole, `MSG_TRUNC` answers its own length, a zero-length peek answers 0 without
  taking; a non-peek zero-length datagram receive consumes, and a short one copies the prefix
  and drops the rest (where this kernel answered `EMSGSIZE`); a stream's `MSG_TRUNC` answers
  the count it would have copied and copies **nothing** (3 of 10 answers 3, 100 of 10 answers
  10); a zero-length stream receive answers 0 without consuming, waits while nothing is
  readable, and answers 0 (not `EINTR`) when a signal ends that wait; `recvmsg` reports a cut
  datagram with `MSG_TRUNC` in `msg_flags` unasked, says nothing for a stream, and still names
  the sender on a peek. Pins: **`t-msg-peek`**, 47 claims, and the
  rewritten `t-sock-flags` (4 claims). Gate: x86_64 `pass=190 fail=0`, aarch64 `pass=189
  fail=0`, `mpos-kunit` 32/0. Counterfactual (every peek refused again): `pass=188 fail=2`,
  exactly the two pins. Two shapes stayed named: other families' peeks and a zero-length
  `recvmsg` data room (`EINVAL` predating the item). The raw peek was served by item 74,
  AF_UNIX's by 76, NETLINK/AF_PACKET's by 77; vsock's is measured and still named.

- **A `recvmsg`'s data room is the whole iovec chain, and a stream's fault is not a datagram's.**
  **Landed 2026-10-20** (`docs/uapi/` §5.1 item 73) - the item the `MSG_PEEK` bullet above left
  named. The message door had read the *first non-empty iovec* and nothing else: a `4+4+2`
  chain got four bytes of a ten-byte message, and a zero-length data room was `EINVAL` for
  every family. Measured on Linux 7.2.x first (`docs/notes/probes/probe_recvmsg_iov.c`): a datagram
  fills the chain in order (`12` into `5+5+5` answers 12; `12` into `4+4+2` answers 10, copies
  the prefix and sets `MSG_TRUNC` in `msg_flags` unasked; with the flag asked for, the return
  is the datagram's own length while the copy stays 10), a zero-length chain and an empty
  iovec array answer 0 with the cut flag and **consume**, and a segment the kernel cannot write
  is `EFAULT` *after* the take; a stream has no message to cut (`20` into `4+4+2` answers 10
  with `msg_flags` clear and leaves ten queued; `MSG_TRUNC` counts ten, copies **none** and
  consumes them; a zero-length chain takes nothing; its `EFAULT` leaves every byte queued); an
  iovec array longer than `UIO_MAXIOV` (1024) is `EMSGSIZE` on both `recvmsg` and `sendmsg`,
  where this kernel answered `EINVAL` for the send side; `msg_name` is written the same
  whatever the chain looks like. Pin: **`t-recvmsg-iov`**, 56 claims;
  its first guest run found two things recorded in item 73 (a Linux `connect` binds a datagram
  socket where this kernel's does not, and a zero-length `AF_UNIX` receive parks even with
  room for control data). Named: the **vsock** branch still reads first-iovec only.

- **A raw socket's receive is a datagram's, and its hop count is read off the packet.**
  **Landed 2026-10-20** (`docs/uapi/` §5.1 item 74) - the two shapes items 72 and 73 left
  named, both named around a host with no `CAP_NET_RAW`. The probe makes the capability:
  `unshare(CLONE_NEWUSER|CLONE_NEWNET)` hands the whole set inside a user namespace of its own,
  and a network namespace it owns is one `ns_capable(CAP_NET_RAW)` answers for (item 43's rule
  from the other side); `lo` up, ICMP echo replies to itself (type 0, so one send is one
  packet). Every answer is the datagram's (`docs/notes/probes/probe_raw_recvmsg.c`, Linux 7.2.11): a
  zero-length room answers 0 with `MSG_TRUNC` and **consumes**, no iovec answers 0 and
  consumes, a 4-byte segment of a 36-byte packet answers 4 with `MSG_TRUNC` **unasked** and 36
  when the flag is asked, `MSG_PEEK` copies without taking, a chain 4+`PROT_NONE` is `EFAULT`
  with the packet gone, 1025 segments is `EMSGSIZE` with the packet queued. The `IP_RECVTTL`
  record rides along even when the buffer cut the header short: the octet is read off the
  packet, `cmsg_len` is `CMSG_LEN(4)` (20; occupying 24, what `msg_controllen` reports), and
  `cmsg_type` is `IP_TTL` (2), not `IP_RECVTTL` (12) - `t-rawicmp` read 24 and 12, now 20 and
  2. Pin: **`t-raw-recvmsg`**, 50 claims. Its first guest run lost one echo beyond slirp, so
  `queue_one` now drains, sends and confirms with a bounded peek. Named: the **vsock** branch
  reads its chain's first segment only.

- **The second machine's configuration space, and a skip that was a claim.** **Landed
  2026-10-19** (`docs/uapi/` §5.1 item 70) — aarch64 already enumerated its bus through the
  device tree's `pci-host-ecam-generic` window (`pci: ECAM is this machine's only mechanism
  and the walk read 2 functions`), but `mpos_pci_config` was x86_64's flag: both `config`
  nodes existed with the right lengths and `pread64` answered `EOPNOTSUPP`. Declaring the
  flag was the whole fix; the test boot now carries one `nvme,serial=...` with no drive, so
  the PCIe half has a device on both machines (§7.6c). `t-pci`'s unreadable-file skip became
  a claim, and the one skip left is the host's 64-byte clamp. Pin: `t-pci`'s eight claims;
  the counterfactual removes the aarch64 flag and reads `pass=187 fail=1`, readability and
  length claims red.

- **A function's configuration space is as long as its device says.** **Landed 2026-10-19**
  (`docs/uapi/` §5.1 item 69) — §7.6a's follow-on: the ECAM window reached 4 KiB per function
  and every reader still stopped at 256. Linux sizes the file from the **device**, not the
  mechanism the firmware named. Measured on Linux 7.2.11 first
  (`docs/notes/probes/probe_pci_ext.c`): `/sys/.../config` is 4096 for PCIe functions and host
  bridges and 256 for an IOMMU, an SMBus controller and an LPC bridge; as root a 4096-byte
  file answers at 0x100, 0xfff and 0xff8 (8 bytes of 16), with 0x1000 EOF, while a 256-byte
  file is EOF at 0x100. Linux's `pci_cfg_space_size` is the rule: only a PCIe function, a
  host bridge or a PCI-X mode 2 bridge is asked at 0x100; all ones means the extended space
  is unreachable; a repeated standard header at every 0x100 boundary is a bridge aliasing its
  low 256 bytes. Pin: `t-pci` (seven claims at landing; eight after item 70's readability
  claim), with the gate's machine carrying one NVMe controller (no namespace) because all
  fourteen of q35's own functions are conventional PCI. Named: Linux clamps a
  non-`CAP_SYS_ADMIN` reader to 64 bytes, which this kernel does not do.

- **A framebuffer is its description's object, and it has no properties.** **Landed
  2026-10-19** (`docs/uapi/` §5.1 item 68) — the entry §7.4 carried as "a framebuffer
  object's own properties" was two facts, and the empty list it asked for was the wrong
  half of both. Measured on a current host first (`docs/notes/probes/probe_drm_fb_owner.c`,
  `probe_fb_props.c`, Linux 7.2.11): `GETRESOURCES`'s `count_fbs`/`fb_id_ptr` are the
  **open file description's** — a child that made fb 464 read 1, its own, while the
  parent on a second description read 0; after the parent made 465 its own list read 1
  and the child's stayed 464 — because `drm_mode_getresources` walks `file_priv->fbs`
  while the crtc/connector/encoder lists are the card's. And `OBJ_GETPROPERTIES` on an
  fb answers **`EINVAL`** — the description's own, another description's, and the same
  id under `OBJECT_ANY` alike — because a framebuffer has no property list; the
  `width`, `height`, `format` and `modifier` the old note called fb properties are
  `struct drm_framebuffer` fields, and `GETFB2` is the request that reports them.
  Served by `get_resources` filtering on `Framebuffer::owner` (the description
  `ADDFB`/`ADDFB2` already record and the release path already prunes) and by removing
  the framebuffer arm from `obj_get_properties`, leaving the `_ => None` that is
  `EINVAL`. The niri failure the empty list worked around was the device-wide list, not
  a missing property: it walked the ids `GETRESOURCES` gave it and found kmscube's fb
  100, an object it may not name. Pin: `t-drm`'s four claims, each red on the rule it pins.

- **A task's `children` are its own, and the parent a record names is its group.** **Landed
  2026-10-19** (`docs/uapi/` §5.1 item 65) — item 64's own residual, and the entry it replaces is
  the paragraph at the end of item 64's below, which said `children` was the *task's* list on
  Linux and the process's here. Both halves of one link were wrong, and one probe settled both
  (`docs/notes/probes/probe_children_owner.c`, Linux 7.2.11, a leader forking a child beside a thread
  forking another, three identical runs):

  * **the file is the `task/` set's alone.** `/proc/<pid>/children` and `/proc/<tid>/children`
    are both `ENOENT` *even for a task that has children* — the name is one of the ones Linux's
    `tid_base_stuff` carries and `base_stuff` does not — so a reader reaches it through the group
    and no other way;
  * **the list is one task's**: with the leader `42204` forking `42205`/`42206` while the thread
    `42207` forked `42208`, the leader's file was `"42205 42206 "` and the thread's `"42208 "` —
    neither held the other's child, and a `pthread_create`d thread appears on neither;
  * **the bytes are Linux's**: `<pid> ` per child, no newline, and a **zero-byte** file for a
    task that has forked nobody;
  * **a corpse stays until it is reaped**, not until it exits;
  * and **the parent a record *names* is the group**: the thread's child read `getppid`,
    `status`'s `PPid` and `stat`'s field 4 as `42204`, the group's leader, where the thread that
    forked it was `42207`.

  Served by `vfs::procfs::child_slots` (the list rule: keyed on the link, leaders only, a zombie
  included), `children_of` (Linux's own separator, and the *task's* directory clause as its gate
  — item 64's `tid_has_a_directory`, which is what retired `pid_exists`), a
  `sched::TaskSnapshot` that carries the link beside a `ppid` that is now the parent's **group**
  (`sched::runtime::procfs::parent_group`), and `getppid` asking the new
  `sched::parent_group_of`. Pin: **`t-tid-dir`'s 11 new claims** (26 → 37) and the host unit test
  `a_children_file_lists_the_children_the_task_itself_forked`.

  **The link's *other* end landed the same day** (`docs/uapi/` §5.1 item 66, the entry below):
  a thread's own parent is its group's parent, its death notifies nobody, a dying task hands its
  children to an alive task of its group, and `wait` walks the caller's group.

- **A thread is its group's child: `CLONE_THREAD` implies `CLONE_PARENT`.** **Landed 2026-10-19**
  (`docs/uapi/` §5.1 item 66) — item 65's own residual, and the correction of the sentence above
  that said "this kernel's clone stores the creating task": `spawn_thread` gave a thread **no
  link** (`parent: None`), so `getppid`, `status`'s `PPid` and `stat`'s field 4 read `0`. Measured
  on a current host (`docs/notes/probes/probe_children_owner.c`, Linux 7.2.11): the leader `87096`, whose
  own parent was `87094`, started the worker `87099`, and the worker read `87094` through all
  three doors. The three behaviours that move with the link were measured in the same session,
  and the leader-exit mirror in a second probe (`docs/notes/probes/probe_leader_exit.c`):

  * **a thread's death notifies nobody** — a `fork` child's death queues `SIGCHLD` with the signal
    blocked, a thread's queues none;
  * **a dying task hands its children to an alive task of its group before init** — the thread's
    child moved onto the leader's list; a leader that leaves on `pthread_exit` under a live
    worker gives the **worker** its child, whose `PPid` still names the group (the worker's
    `tgid`);
  * and **`wait` walks every thread of the caller's group** — the leader's
    `waitpid(child, WNOHANG)` over a worker's child answered `0`, then the blocking call collected
    it (pid and status `7`).

  Served by `spawn_thread`'s `parent: parent.parent`, `trace::waitable` asking the caller's
  **group** and admitting only a **leader** (a tracer the exception), the same question in
  `child_alive_for`, a leader gate on the death path's notify/wake/console and on `trace::park`,
  `alive_thread_of`'s reaper choice, and a reap-time fold only for leaders (a thread's `cpu_all`
  is the group's). Pin: **`t-tid-dir`'s 8 new claims** (37 → 45), green on a current host first;
  four counterfactuals, one per half, each red on exactly its own claims (`docs/notes/` §15.85
  carries the table). **What stays named**: a non-leader's `exit_group(2)` still records nothing
  for the group and announces nothing to its parent.

- **The group's last thread is the process's death, and the parent hears the leader.** **Landed
  2026-10-19** (`docs/uapi/` §5.1 item 67) — item 66's named residual. Linux's `group_dead` is the
  group's **last** thread leaving, so a non-leader's `exit_group(2)` is the process's death — the
  parent reaps the **leader**, with the dying thread's code — and a leader that leaves first is a
  zombie (`Z`, `WNOHANG` 0, not `ECHILD`) until its group ends. Measured on a current host first
  (`docs/notes/probes/probe_exit_group_thread.c`, Linux 7.2.11, five scenarios): a worker's
  `exit_group(7)` reaps the leader with 7 (A); the leader's own `exit_group(3)` with a worker
  alive reaps it with 3 (B); a leader that `pthread_exit`s first is reaped only when the group
  dies, with the *last thread's* code (7 under `exit_group`, 5 under plain `exit`) (C, C2); a
  `clone(SIGUSR1)` group's death is invisible to a plain wait and collected by `__WCLONE`, and
  its death delivers the **leader's** byte, SIGUSR1, not SIGCHLD (D); and a thread's child is
  handed to a live task outside the group (init here, the nearest subreaper on that host) (E).
  Served by `exit`'s `group_dead` gate (the record names `tgid`, takes the dying thread's code
  and uid and the leader's byte and tracer), `trace::group_has_live_task` with `is_child` and
  `child_alive_for` admitting a zombie leader whose group still runs, and `exit_group`'s reparent
  walk for a sibling's children. Pin: **`t-exit-group`'s 18 new claims** (4 → 22), green on a
  current host first; four counterfactuals, one per rule (`docs/notes/` §15.86).

- **A thread's tid names a `/proc` directory now, and the clause that came with it.** **Landed
  2026-10-19** (`docs/uapi/` §5.1 item 64) — found by item 63's pin, which claimed a thread's
  `exit_signal` through the one spelling this kernel served and measured the other on the host in
  the same run. The entry this replaces said a tid named no directory here, where Linux serves
  one, and named what the fix turned on (`process_dir` for a non-leader tid, the number a reader
  names such a task by, the `NSpid`-shaped fields). It also named the question worth measuring
  *first* — which of the two names a **program** uses — and that is measured now
  (`docs/notes/probes/probe_tid_dir.c`, Linux 7.2.11): under `strace`, `ps -eLf` walks the group (306
  opens of the *relative* name `task`, beside not one absolute `/proc/<pid>/task/<tid>` path)
  while `gdb -p <tid>` opens **`/proc/<tid>/status`** outright. Both spellings have a program
  behind them, and the tid's own is a debugger's.

  So the directory is built for the *task* rather than for its leader: `process_dir(slot)` takes
  the slot the name resolved to, `stat`'s field 1 and `status`'s `Pid`/`NSpid` are the tid's
  while `Tgid`/`NStgid` stay the group's, and the names whose Linux owner is the *thread group*
  (`task`, `limits`, `oom_score_adj`) are asked of the leader. Measured whole in the same probe:

  * the tid's directory carries the **process** file set — its names are the leader's exactly, 54
    against 54 — where `/proc/<pid>/task/<tid>` is the narrower *thread* set (47: `children` in,
    eight process-only names out). That split is Linux's own (`base_stuff` against
    `tid_base_stuff`), which is why `/proc/<tid>/children` is `ENOENT` where the `task/` spelling
    answers it;
  * `readdir /proc` still lists no tid — a listing carries processes, and the tid is looked *up*;
  * and the *task's own* structures are what the tid's directory reads, which is the half a
    leader-shaped answer gets wrong: a thread that `unshare(CLONE_FS)`s and `chdir`s reports its
    own `cwd` through `/proc/<tid>/cwd` while its leader's still reports the old one, and one that
    `unshare(CLONE_FILES)`s lists its new descriptor under `/proc/<tid>/fd` alone.

  **One clause came with it, because a lookup has to be Linux's gate and not merely a wider one.**
  Linux unhooks a task from the namespace it was numbered in **at its exit** unless it leads its
  group (`__unhash_process`'s `thread_group_leader`), so a dead thread's tid names nothing at all
  where a zombie *process* keeps its `/proc/<pid>` — measured in the same probe (a thread that
  returned from its start routine is out of `/proc/<pid>/task` in the same instant, joined or
  not). This kernel's table needs the clause said in the tree's own words, because it holds a dead
  thread's **slot** until the slot is reused (the thread's retired record is what holds it): it is
  `vfs::procfs::tid_has_a_directory(state, tid, pid)`, asked at the two funnels that *name* a task
  (`process_dir` and `thread_ids`).

  Pin: **`t-tid-dir`**, a new program, 26 claims at this landing (37 after item 65's section, which
  is the file the two spellings disagree about by *ownership* — the one thing this entry named and
  left standing), and `t-clone-exit`'s one more (41 → 42), which now reads the tid's own spelling
  beside the group's. **The residual this entry carried is served now** (2026-10-19, `docs/uapi/`
  §5.1 item 65, the entry above): `children` is the *task's* child list, keyed on the link, with
  Linux's bytes — and the parent a record names is the group.

- **A FIFO is served now, parked `open` and all.** **Landed 2026-10-16** (`docs/uapi/` §5.1 item 26).
  The entry this replaces said `mknodat(S_IFIFO)` was refused
  (`EOPNOTSUPP`) and designed the node a real one needed; the design is built. The name is a
  `S_IFIFO` node (size `0`, `nlink` 1) and its `open` runs Linux's **rendezvous**: a reader and a
  writer meet at the name, a reader with no writer and a writer with no reader both park (a parked
  reader counts as a reader, so the arriving writer releases it), `O_RDWR` is its own peer and does
  not park, `O_RDONLY|O_NONBLOCK` returns at once, `O_WRONLY|O_NONBLOCK` with no reader is
  **`ENXIO`**, the buffer is **discarded** when both counts reach zero, and an opened description
  reports `S_IFIFO` (and `ESPIPE`s a seek). The whole measured contract (`docs/notes/probes/probe_fifo.c`,
  Linux 7.2.9) is §5.1 item 26's, and `t-fifo` (42 claims) is its pin.

  **The one residual this entry used to carry is closed (2026-10-17, `docs/uapi/` §5.1 item 28).** It
  said a **fatal** signal delivered while a task is parked in a FIFO's `open` ends the task inside the
  wait, so the count that open took is never given back and the FIFO remembers a peer that never
  arrived. It is not the count that has to be owned by something the exit pass drops, as this entry
  first read the problem: the *wait* is what had to change, and Linux's own order is the answer —
  the park ends for a fatal signal like it does for a catchable one, the `open` runs the give-back it
  already had, and the death happens at the syscall gate, exactly where `fifo_open`'s `err_rd:` runs
  on `ERESTARTSYS`. Measured on a current host first (`docs/notes/probes/probe_fifo_park.c`, Linux 7.2.9): a
  parked reader killed inside the park leaves `open(O_WRONLY|O_NONBLOCK)` at **`ENXIO`**, a parked
  writer's death leaves a reader reading **`0`**, and `t-fifo`'s killed-opener section pins both on
  both machines — so the rendezvous claims no longer need to release their openers to stay honest,
  though they still do, because a released opener is the claim they are about.


- **The device-node capability is asked now, in Linux's place in the order.** **Landed 2026-10-17**
  (`docs/uapi/` §5.1 item 36). The entry this replaces said both `mknod` doors built a device node for
  **any** caller where Linux answers `EPERM` without `CAP_MKNOD`, and that the gate was not one line
  because a `setuid` here did not re-derive the capability sets. That prerequisite landed on its own in
  the meantime (`set_current_identity` runs `Credentials::on_identity_change`, the measured
  `cap_emulate_setxuid` rule `t-caps` pins), so the gate is asked now — of the caller's **effective
  set**, and of exactly one kind of node. Measured whole on a current host first
  (`docs/notes/probes/probe_mknod_cap.c`, Linux 7.2.9, an unprivileged caller, one scenario per answer):
  `S_IFCHR` and `S_IFBLK` are **`EPERM`**; `S_IFREG`, `S_IFIFO` and `S_IFSOCK` are **served** to a
  caller holding not one capability; the character node whose `dev` is **`0`** is served too — that is
  how overlayfs spells a *whiteout*, and the exception is the character type's alone, since a *block*
  node with the same `0` is `EPERM`; and the question comes **last**, after the type, the name, the
  name's existence (`EEXIST` wins) and the directory's writability (a device node in a directory the
  caller may not write is `EACCES`, not `EPERM`). `abi::mknod_needs_capability` holds the rule and
  `t-mknod`'s capability section pins all of it from both sides — a root caller that lowers its
  effective id for the duration, and an ordinary user, which is what a host run is.

  **Which namespace the capability is held in — landed 2026-10-17** (`docs/uapi/` §5.1 item 38).
  Linux's `vfs_mknod` asks `capable(CAP_MKNOD)`, and `capable` is the **initial** user namespace —
  so a caller that has entered a user namespace, is uid 0 in it and reads the whole set back *still*
  cannot make a device node on a filesystem the parent namespace owns (measured:
  `probe_mknod_userns.sh`, Linux 7.2.9 — `touch` in the same directory answers `0` while
  `mknod c 1 3` answers `EPERM`, and the `dev 0` whiteout is served there as it is outside). The
  entry this replaces said this kernel's checks ask the caller's own namespace, so that caller was
  served here, and named the gap as the capability model's. It is closed for the four call sites
  whose Linux rule is `capable()` — `mknod`'s `CAP_MKNOD`, `fileattr_set`'s `CAP_LINUX_IMMUTABLE`,
  `reboot`'s `CAP_SYS_BOOT` and `syslog`'s `CAP_SYSLOG` — through `Credentials::capable`
  (`crates/cred`), with the three *other* shapes named below rather than approximated.

- **A device node made by `mknod` carries the number `mknod` was given — landed
  2026-10-20** (`docs/uapi/` §5.1 item 71). `st_rdev` is the field `mknod(2)`'s
  `dev` argument fills - measured on the host, `/dev/null` reports `rdev 1:3`, the
  number its own creation passed - and this kernel ignored the argument, so every
  device node made here reported `rdev 0:0` whatever number the caller named. **The
  pair now travels with the kind**: `Inode::create` takes it, because a device node
  reached through any other door would be a node answering `stat` about a device
  nobody made; both `mknod` doors unpack the argument's low 32 bits into a `(major,
  minor)` pair with Linux's `new_decode_dev`; and the memory filesystem keeps the
  **pair** rather than the word, because the two are not the same number for every
  device whose minor carries a high part - the packing this replaced kept only a
  minor's low byte, so `136:300` would have been read back as `136:44`, another
  device's number. A node made from `S_IFBLK` reports a **block** node now, where
  every device node used to answer as a character one; the mode is the caller's word
  less its umask; and `open(2)` of the node is Linux's **`ENXIO`**, because no driver
  here answers to any number `mknod` can be given - this kernel's `/dev/null` *is*
  the null device, an object a driver published under a name, so what the old node
  did there (opened, read end-of-file, swallowed writes) was `/dev/null`'s own answer
  coming back for a device that was not there.

  **Measured whole before it was written** (`docs/notes/probes/probe_mknod_rdev.c`, Linux
  7.2.11, a tmpfs and an ext4 agreeing on every row): `makedev(136, 300)` reports
  `st_rdev` `0x0010882c` and decodes back to `136:300`; a block node's
  `makedev(254, 70000)` reports `0x1110fe70`; `4095:1048575` - the whole field -
  reports `0xffffffff`; a `dev` whose upper word is set contributes nothing beyond
  its low 32 bits (a node made with `0x10300000103` reports `1:3`); `st_rdev`'s pair
  survives the round trip through both stat doors and through `statx`, whose
  `stx_rdev_major`/`minor` carry it unencoded; and `0666` under `umask 027` leaves
  `0640`, the type untouched. **What cannot be claimed here is opening one**, because
  that answer belongs to the machine rather than to the rule: on a `nodev` mount
  Linux answers `EACCES` for *every* device node before it consults the number (this
  host's `/tmp` is one), while off one the number is what answers - `makedev(1, 3)`
  opens the **real** `/dev/null` there, `136:300` answers `EIO` from a pts driver with
  no tty behind it, and an unowned number answers `ENXIO`; `O_PATH` succeeds in every
  case, which is the one door that asks no driver for anything. So `t-mknod` claims
  the pair, the kind and the mode - identical on both machines - and the kernel's own
  `ENXIO` is pinned where it is made, in `vfs::ramfs`'s host tests. Survivors, named:
  a number still reaches no driver, so this kernel's devices remain objects published
  under a name; and the filesystems that cannot keep a number (9p, devfs) refuse
  a device node as they did before rather than inventing one.

- **A descriptor's second name now denotes the file behind it — and what that leaves.** **Landed
  2026-10-16** (`docs/uapi/` §5.1 item 24). The entry this replaces said a pipe "cannot be named by
  its own descriptor's procfs link here", and read the answer as `ENOENT` from the code; the
  measurement (`docs/notes/probes/probe_fdlink.c`, Linux 7.2.9, through `syscall(2)`) says the call
  answered **`EINVAL`**, and that the door was acting on the link rather than on the file the name
  denotes. It was never only about a pipe: *every* following door acted on the link, so `stat` of
  `/proc/self/fd/N` returned a success carrying the *link's* metadata where Linux returns the
  file's, a name inside a path was `ENOTDIR`, and `open` cloned the descriptor where Linux opens
  the file fresh. The walk denotes now, so the whole family is Linux's — and four things stay
  named, each measured by the same probe or by the pin's own first run:

  (a) **A *foreign* process's descriptor is not nameable here, and its channel is spliced as
  though it were a path.** Linux names one: measured, a child's `pipe:[…]` entry under
  `/proc/<child>/fd/N` answers `stat` as the pipe (`S_IFIFO`, the pipe's own inode) and `truncate`
  refuses `EINVAL` like any other pipe. This kernel's link lends a descriptor only to the caller's
  own thread group (`ProcLink::as_fd`'s gate), and a link that carries no payload is *spliced by
  its target text* — which is right for the named file such an entry reports (it is reached by the
  path it names) and wrong for a channel, whose report is `pipe:[<ino>]` and not a path at all, so
  the same call is `ENOENT`. Owner: `src/vfs/procfs.rs`'s `ProcLink::as_fd` gate + the walk's
  splice fallback; closing it means deciding what a descriptor *denotes* for a caller that may not
  clone it, which is a permission question this kernel answers by thread group where Linux answers
  it by ptrace access (`proc(5)`; not measured here — every descriptor the probe reached was the
  caller's own child, and the probe ran as root).

  (b) **`st_dev` through a name that denotes another filesystem is the *name's*.** Measured on the
  host, `stat("/proc/self/fd/<file>")` reports the file's device (`st_dev` 52, the file's own
  filesystem) beside the file's inode; here the path is what the device is looked up by, so the
  answer is the name's filesystem's (`t-fd-name`'s guest run printed `2 by path, 3 by the name`,
  whose `3` is the procfs `st_dev`). This is the limitation §5.1 item 5 already owns — an inode
  does not say which filesystem it belongs to, which is why `File` records the device at `open` —
  and the shape is older than this name: the stat doors look the device up by the caller's *path*
  string, so any followed symlink that crosses a mount reports its own directory's filesystem (read
  from the code rather than measured here — it wants a second mount to measure against). Owner: the
  stat doors' `dev_of_path`.

  (c) **`..` after a descriptor's second name steps back along the walk's chain, not from the
  file.** Linux jumps the walk onto the file, so `/proc/self/fd/<a directory>/..` is that file's
  own parent — measured, the same inode as `/tmp/..`. Here the walk's *stack* answers `..`, and the
  stack's last directory is `/proc/self/fd`, so the parent is the name's. Reaching Linux's would
  mean asking where the denoted node lives (`MountTable::parent_of`'s bounded search) on every
  `..` the walk meets, which is the cost the walk's chain exists to avoid. Owner:
  `src/vfs/mount.rs`'s `resolve_walk`.

  (d) **The link's own metadata is Linux's now. Landed 2026-10-17** (`docs/uapi/` §5.1 item 24).
  The entry this replaces said `ProcLink` reported the trait's `mode()` of `0` and its own
  `size: 0`, and the *observable* was the kind's default in both fields — `lstat` answered
  `S_IFLNK | 0777` and size `0`, because `reported_mode` reads a filesystem that keeps no modes as
  its kind's default, so the `0` was never what a caller saw (the counterfactual run reads back
  `got Some(1ff)`). Measured whole on a current host first (`docs/notes/probes/probe_proclink_mode.c`,
  Linux 7.2.9, `lstat` through `syscall(2)`): the link's mode is the *direction* its descriptor was
  opened in, as two bits — `0500` read-only, `0300` write-only, `0700` both, and `0` for a
  descriptor with neither (`O_PATH`) — its `st_size` is **64** whatever the target's text is
  (`readlink` on the same name answers the *target*: 9 bytes for `/dev/null`), and every other magic
  link (`exe`, `cwd`, `root`, `ns/*`, `/proc/self`) is `0777` with size `0`. The directory those
  links live in has metadata of its own too: `/proc/<pid>/fd` is `S_IFDIR | 0500` rather than the
  kind's `0755`, with a size that is **the number of descriptors it lists** (3 answer 3, 23 answer
  23, and a hole is a number rather than a span — fds 0 and 200 with one more open answer 3).
  `ProcLink::mode`/`metadata` report the link's half, `ProcDir` gained the two fields that let one
  directory answer the other, and the direction is read off the live description
  (`sched::descriptor_access`, the one record of what the open asked for), so the answer follows a
  descriptor reopened or closed between two stats. **One thing stays named** (the entry's other
  residual — the rest of both trees — landed as its own item below): an `O_PATH` descriptor, a flag
  this kernel drops and serves as the open it was asked for, would report the direction the open
  actually got where Linux reports neither bit. Owner: `src/vfs/procfs.rs`'s `ProcLink`/`ProcDir`,
  `src/sched/runtime/procfs.rs`'s `descriptor_access`. Pin: `t-fd-name`.

- **Every other procfs/sysfs node reports its own word. Landed 2026-10-17** (`docs/uapi/` §5.1
  item 37) — the entry (d) above used to name this as its remaining half. Measured whole on a
  current host first (`docs/notes/probes/probe_proc_node_modes.c`, Linux 7.2.9, `lstat` through
  `syscall(2)`, over every path this kernel's two trees build): a proc directory is `0555`
  (`/proc` itself, `/proc/sys/...`, every `/proc/<pid>`, `/proc/<pid>/task`,
  `/proc/bus/pci/<bus>`); a generated file nothing can write is `0444` (`/proc/version`,
  `/proc/meminfo`, `/proc/<pid>/status`, `/proc/net/tcp`); a file that *can* be written is `0644`
  (the sysctls, `/proc/<pid>/oom_score_adj` and `uid_map`, and the live configuration space
  `/proc/bus/pci/<bus>/<dev>.<func>`); `/proc/<pid>/environ` is `0400` where its neighbour
  `cmdline` is `0444`; `/proc/<pid>/ns` is `0511`; and `/proc/cmdline`'s own `st_size` is the length
  of the line it answers. In `/sys`, the tree's root is `0555` while every directory under it is the
  kind's `0755`, a read-only attribute is `0444` (`dev`, `size`, a function's `vendor`) and the
  attribute that can be written — a device's `uevent`, the door `udevadm trigger` writes — is
  `0644`. **The word follows each node's *shape***, which is Linux's own rule for both trees
  (`proc_create` with no mode means `S_IRUGO`; `DEVICE_ATTR_RO` against `DEVICE_ATTR_RW`), and three
  consequences are named rather than hidden. First, the nodes Linux makes writable and this kernel
  did not — `/proc/sys/kernel/pid_max`, `threads-max`, `pty/max`, `/proc/<pid>/comm` — report the
  read-only word, because the file refuses the write and the word says so. Second, the word is a
  *report* and not a gate: procfs keeps no modes to enforce, so an `0400` node is readable by any
  caller exactly as its `0444` neighbours are — the mode-less filesystem's own limit, unchanged by
  this pass. Third, three names differ in *kind* before the mode can: Linux answers `0777` links for
  `/proc/self`, `/proc/thread-self` and `/proc/mounts`, where this kernel answered a directory (a
  mirror of the process, and a mount table), so their word followed from the shape - and that
  consequence **landed on 2026-10-18** (`docs/uapi/` §5.1 item 46): the shapes are Linux's now, the
  `MirrorDir` node those two names were built from is deleted, and the same program claims the kind,
  the target text, the registered `st_size` and the `DT_LNK` a listing hands out. Owner:
  `src/vfs/procfs.rs`'s node types
  (`ProcFile`/`ProcCtl`/`ProcDir`/`ProcConfig`) and `src/vfs/sysfs.rs`'s
  (`SysDir`/`SysFile`/`SysConfig`/`SysPciEvent`/`SysEventAttr`). Pin: `t-proc-modes`.

- **A proc/sys directory answers `st_nlink` by the rule its tree follows. Landed 2026-11-18**
  (`docs/notes/07-chromium-analysis.md` §4aa). This kernel answered the flat `2` that any
  *untracked* directory falls back to (`nlink_of` in `src/syscall/linux/abi.rs`: a non-zero
  tracked count, else `2` for a directory) for **every** directory in both synthetic trees,
  because procfs and sysfs overrode `nlink` nowhere. Measured whole on a current host first
  (Linux 7.3.4, `os.lstat`): an ordinary directory is **`2 + its real subdirectories`** - which
  is what makes `/proc/<pid>/task` answer `3` for a single-threaded process and `n + 3` for one
  with `n` extra threads (`threads 1 → 3`, `4 → 6`, back to `3` after joining), so `task/` is
  *not* a special thread-count rule at all; `/proc/<pid>` is `9` (`2 + 7`), `/proc/<pid>/task/<tid>`
  is `7`, `/proc/<pid>/fd` and `/ns` are `2`, `/proc/bus` is `4`, `/sys` is `13` and
  `/sys/kernel` is `18`. **`/proc/sys` and every directory beneath it are `1`**, constant,
  whatever they hold - a rule of their own, and the one this kernel had wrong in the *other*
  direction (it said `2` where Linux says `1`). The number is read as a fact about the tree by
  real programs: **Chromium's zygote `fstatat`s `self/task/` and crashes on purpose when the
  answer is `<= 2`**, because a task directory with no tasks is an impossible kernel
  (`0xbc0709c` `cmp $0x2,%rbx` / `0xbc070a0` `jbe` into its own `int3;ud2`), so the flat `2` was
  the whole reason every Chromium child died on startup here. **The same rule in tmpfs** (`RamDir`,
  `src/vfs/ramfs.rs`) was the pin's own first counterexample and is fixed in the
  same commit: `/tmp`, `/run` and `/dev/shm` answered `2` whatever they held, and
  now derive `2 + subdirectories` from their entries (measured on the host with
  `mkdir`, `rename` out of and into a parent, a cross-parent `rename`, `rmdir`
  and a symlink to a directory walked one step at a time - tmpfs and ext4 agree
  at every step). **One number stays named**:
  `/proc` itself follows the process table *and* roughly 400 links no formula fitted
  (`2 + direct subdirs` = 16, `2 + recursive dirs` = 339, `2 + direct dirs + their surplus` = 125
  against a measured 400), so the root keeps the trait's `0` - the honest fallback - rather than
  a guessed number. Owner: `src/vfs/procfs.rs`'s `ProcDir` (`links: Links`, `sys_dir()`) and
  `src/vfs/sysfs.rs`'s `SysDir::nlink`. Pins: `t-proc-nlink` (guest) and
  `a_proc_directories_nlink_counts_its_subdirectories` and
  `a_directory_counts_its_subdirectories_and_nothing_else` (host).

- **`getcwd` derives the cwd's name from the directory. Landed 2026-10-17** (`docs/uapi/` §5.1
  item 31). This entry used to read that `getcwd` reported the path the process `chdir`'d by where
  Linux canonicalises it, because this kernel's cwd was the path *string* `chdir` stored; the fix
  makes `adopt_cwd` - the one writer of the cwd - store the name `MountTable::path_of` finds for
  the directory instead of the argument, with the caller's spelling kept as the fallback for a node
  the tree cannot name. Measured whole on a current host first (`docs/notes/probes/probe_getcwd.c`, Linux
  7.2.9): a symlink at the end and in the middle of the argument answers the target, a descriptor's
  `/proc/self/fd/N` name and a `fchdir` through a symlinked descriptor answer the canonical path,
  and a `..` taken after a link that crosses to another parent climbs from the *target's* parent.
  `t-fd-name` claims the descriptor-name, symlink and cross-parent shapes now. **Two consequences
  stay named**: the search can answer a *different* name for a directory the tree reaches several
  ways, or `None` for a cwd deeper than its visit budget; and a cwd **removed underneath the
  caller** is `ENOENT` on Linux, where this kernel - keeping no parent edge - answers the stale
  name. Owner: `src/syscall/linux/fs/file.rs`'s `chdir`/`fchdir`/`adopt_cwd`.

- **The reported `F_GETFL` word holds the mode and the two flags, where Linux's holds more.**
  **Landed 2026-10-16** (`docs/uapi/` §5.1 item 21) for the half a caller reads to learn a
  descriptor's direction: the access mode the description was made under is in the word - a path
  `open`, a `pipe2` end and an `inotify` queue all answer Linux's mode - and `F_SETFL` no longer
  clears it. **The other half landed 2026-10-18** (`docs/uapi/` §5.1 item 49): what the open was
  *asked* for comes back too, because Linux reports `filp->f_flags` and `F_SETFL` only rewrites the
  `SETFL_MASK` member of it. Measured on a current host through `syscall(2)`
  (`docs/notes/probes/probe_getfl.c`, Linux 7.2.11): `open(O_RDONLY)` reports `0x8000` and
  `open(O_WRONLY)` `0x8001`, where `0x8000` is `O_LARGEFILE` - the kernel *adds* that bit to every
  path open, machine-dependently (`0o100000` on x86_64, `0o20000` on arm64, where this repository's
  own uapi table deliberately defines neither) - and beside it every flag the caller named:
  `open(dir, O_RDONLY|O_DIRECTORY)` `0x18000`, `open(O_RDONLY|O_NOFOLLOW)` `0x28000` (`O_NOFOLLOW`
  *is* reported, so the bit is not open-only on Linux, which `src/syscall/linux/abi.rs`'s comment
  about it used to say it was), `open(O_PATH)` `0x200000`, `O_SYNC`/`O_DSYNC` `0x109001`,
  `O_ASYNC` `0xa000`, `O_DIRECT` `0xc002`, `O_NOATIME` `0x48000` - while `O_CREAT`/`O_TRUNC` and
  `O_CLOEXEC` are **not** reported, the first pair being spent by the open and the last being a
  *descriptor* flag (`F_GETFD`'s word). Two members of Linux's word stay deliberately missing here:
  `O_LARGEFILE`, which this kernel neither defines nor invents (`t-open-flags` pins that it is
  ignored on both machines), and two of the five bits Linux's `SETFL_MASK` carries - `O_ASYNC` and
  `O_DIRECT` are **reported** when an open asked for them but cannot be *set* through `F_SETFL`.
  Both are named residuals rather than oversights: `O_ASYNC` needs `fasync`/SIGIO plumbing this
  kernel has none of (Linux itself reports it from `F_GETFL` only for an inode with an `fasync`
  method, so `F_SETFL(O_ASYNC)` on a regular file returns 0 and the bit never appears there either),
  and `O_DIRECT` has no direct-I/O path here and a machine-specific number (x86 `0o40000`, aarch64
  `0o200000`), so one shared mask cannot name it for both machines. **`O_NOATIME` left this list
  2026-11-13** (item 265): it is a member of `SETFL_MASK` now, so `F_SETFL` sets and clears it with
  Linux's owner/`CAP_FOWNER` guard on the fresh 0->1 edge only, and the read path honours the
  effective word - `t-setfl` is the pin, `docs/notes/` §6.148 the measurement. A caller that
  compares the whole word
  against what it opened with now agrees on everything it can ask for, which is what `rustix::fs`'s
  `Dir` and any reopened `/proc/self/fd` entry read it for. Owner: `src/vfs/file.rs`'s
  `File::born`/`set_born` and `open_flags`, set at the one open path; `SETFL_MASK` and
  `setfl_fresh_noatime` for the changeable half. `docs/notes/` §15.16, §15.67, §6.148.
- **`__WCLONE` narrows the wait to the kind of child `clone`'s low byte named, and
  the byte survives on the task. Landed 2026-10-18** (`docs/uapi/` §5.1 item 50).
  The bit is not a hint: Linux reads `clone`'s low byte at the *other* end and
  splits children into two kinds — born to report `SIGCHLD` ("non-clone") and born
  to report nothing or something else ("clone") — and a wait may only be answered
  about the kind its option word admits. `__WCLONE` is the clone kind alone,
  `__WALL` both, and neither is the non-clone kind alone. This kernel accepted the
  bit and reported every child, so the two doors disagreed with Linux about which
  children the caller has — measured whole on a current host first
  (`docs/notes/probes/probe_wclone.c` and `probe_wclone_block.c`, Linux 7.2.9):

  * **a "clone" child is not a child a plain wait has**: `clone(0)` child exited,
    `wait4(-1, WNOHANG)` is `ECHILD` (**not** `WNOHANG`'s 0) — and so is
    `wait4(clone_pid, WNOHANG)` and `waitid(P_PID, clone_pid, WEXITED)`: naming a
    child does not widen the option word. `__WCLONE` collects it, status word and
    all;
  * **the mixed set is the shape that tells a filter from a widening**: with a
    forked child and a live `clone(0)` child, `wait4(-1, 0)` returns the *forked*
    one, and the next `wait4(-1, WNOHANG)` is `ECHILD` with the clone child still
    alive — and stays `ECHILD` after it dies. `__WALL` is what collects it;
  * **a non-`SIGCHLD` signal makes a clone child too**: `clone(SIGTERM)` is
    invisible to a plain wait and visible to `__WCLONE` (`__WALL` collects it);
  * **the blocking shapes answer at once**: with only a live clone child,
    `wait4(-1, 0)` and `waitid(P_ALL, WEXITED)` are `ECHILD` immediately rather
    than parking — the half a scan can get wrong while every non-blocking answer
    is right;
  * **`__WALL` wins over `__WCLONE`** when both bits are set (a `SIGCHLD` child is
    reported by `__WALL|__WCLONE`, where `__WCLONE` alone is `ECHILD`);
  * **the delivery half landed 2026-10-18, and the whole rule was measured rather
    than assumed** (`docs/uapi/` §5.1 item 59): Linux uses the same byte to notify
    the parent, so a `clone(SIGTERM)` child's death puts a `SIGTERM` —
    **not** a `SIGCHLD` — with `si_code` `CLD_EXITED` (1), the child's pid and real
    uid and the exit code in the parent's queue. Measured one scenario per
    disposition on a current host first (`docs/notes/probes/probe_exitsig.c`, Linux
    7.2.11): a `clone(0)` child delivers **nothing** whatever the mask; the byte
    is the signal, not a flag; and the predicate has two named halves — `SIG_IGN`
    **drops** a non-`SIGCHLD` byte even when blocked, the one place "a blocked
    signal is never ignored" does not hold (F1 against K1), and the set of exit
    signals Linux ignores by default is exactly `sig_kernel_ignore`
    (`{SIGCHLD, SIGURG, SIGWINCH}`), so a `clone(SIGURG)` death is dropped at
    `SIG_DFL` unblocked while a `clone(SIGTERM)` death at `SIG_DFL` unblocked
    **kills** the parent. `SIGCONT` is *not* in that set, which a second probe
    settles the only way it can be seen — its default is *resume*, so a
    `clone(SIGCONT)` child's death resumes a **stopped** parent
    (`docs/notes/probes/probe_exitsig_cont.c`), and the record is delivered. Served by
    `sched::notify_parent_of_death`, pinned by `t-clone-exit`.
    `__WNOTHREAD` also stays accepted-and-ignored (there is no second scan for it
    to exclude a sibling group from). The record's own byte as a *report* — the
    last thing this entry named — **landed 2026-10-19** (`docs/uapi/` §5.1 item
    **63**): the file is `/proc/<pid>/stat`'s field 38, not the `status` line this
    entry named (Linux's `status` has no such line at all, measured), it carries
    the task's own byte with **`-1`** for a thread, and `t-clone-exit` pins the
    five records.

  Owner: `src/sched/runtime/task.rs`'s `ChildKind` and `Task::exit_signal`,
  threaded through the one eligibility rule (`trace.rs::waitable`) and the record
  (`Retired::exit_signal`), and `src/syscall/linux/proc.rs`'s
  `wait_child_kind` — one decoder for both doors. Pins: `t-wait4` (11 claims,
  51 in the file) and `t-waitid` (5, 68 in the file), every one of them green on
  a current host before it was green here (61 of the 68 are reachable there; the
  rest move a child's ids, which needs a privilege). `docs/notes/` §15.68. The
  delivery half is `src/sched/runtime/child_signal.rs`'s `notify_parent_of_death`
  (the rule and its measurement), called from `child_exit.rs` with
  `signal::SigInfo::child`, `sched::signal::ignored_by_default` beside
  `default_action`, and the pin `t-clone-exit` (29 claims); `docs/notes/` §15.78.

- **`signalfd(2)` and `SIGCHLD`: the three divergences are served, and what the
  record still leaves.** **Landed 2026-10-17** (`docs/uapi/` §5.1 item 29), after
  the whole contract was re-measured on a current host with
  `docs/notes/probes/probe_signalfd_chld.c` (Linux 7.2.9) — a scenario per disposition,
  each in its own forked child, because the first draft of that probe measured
  its own leftovers. The entry this replaces named three divergences; all three
  are gone, and the measurement is what replaced them:

  * **one death is one record.** A child's death *is* the `SIGCHLD` record —
    Linux's pending queue is the one table — and the second table this kernel
    kept for it (`sched::read_sigchld`, read by the descriptor as a synthetic
    child-exit record) is deleted. Measured, blocked `SIG_DFL`: exactly one
    record, `code=1[CLD_EXITED] pid uid status=7`, then `EAGAIN`;
  * **that record is Linux's**, with the exit code in `si_status`:
    `CLD_EXITED`+7 for an exit, `CLD_KILLED`+9 for a child that takes `SIGKILL`,
    the child's pid and its real uid — through the descriptor, through a
    handler's `siginfo_t` and through `sigtimedwait` alike (all three measured,
    and all three now render the status the same way);
  * **a death the parent never asked to be signalled for leaves nothing**.
    Measured, the four dispositions: unblocked `SIG_DFL` → **nothing** (the
    zombie is still `wait(2)`'s), blocked `SIG_DFL` → the one record,
    `SIG_IGN` → nothing *and* `waitpid(WNOHANG)` is `ECHILD`, and a handler →
    the record. This kernel reported the exit whatever the mask said, which is
    what the no-std version had relied on.

  `t-signalfd` is the pin — 46 claims at this landing, **62** after the CPU pair
  below (60 with two notes on a host run, where the real uid cannot be moved:
  `t-waitid`'s shape for that field), no per-machine branch left, green on a
  current host first — and it claims both halves of the disposition rule
  (the unblocked death is `EAGAIN`; the sigkill record is `CLD_KILLED` with the
  signal in the status) plus the frame's rendering of the same record.

  **One residual stays named rather than hidden.** A child whose `SIGCHLD` is
  **ignored** is reaped by the kernel on Linux (`waitpid(WNOHANG)` measured as
  `ECHILD`); this kernel keeps the zombie, so a parent that ignores the signal and
  never waits holds a slot where Linux holds none. Closing it means skipping the
  retired record for such a parent *and* making the reap prompt, which is a second
  behaviour rather than a line of this one. Owner: `src/sched/runtime/`'s exit
  path. `docs/notes/` §15.11 (batch 21, where the divergences were named) and
  §15.44 (the landing). **The other two residuals this entry named have since
  landed:** the record's `si_utime`/`si_stime` (Linux's are the child's CPU in
  ticks — `9` for a 100 ms child, `0`/`0` for one that only exited; now carried,
  §5.1 item **33**) and `CLD_DUMPED`/`WCOREDUMP` (§5.1 item **32** — the entry
  below carries it, and it is the one whose measurement also corrected the
  *reason* this tree used to give, so it is worth reading beside the paragraph
  above).

- **A death by a core-dumping signal is `CLD_DUMPED` with `WCOREDUMP` — when the
  child was dumpable.** **Landed 2026-10-17** (`docs/uapi/` §5.1 item 32). The
  third residual of the `SIGCHLD` entry above, closed. Two probes, because the
  rule has two halves. `docs/notes/probes/probe_coredump_signals.c` (Linux 7.2.9,
  `RLIMIT_CORE` 0) walks every fatal signal and reads back both the `wait4`
  status word and `waitid`'s `si_code`: exactly **`SIGQUIT`, `SIGILL`, `SIGTRAP`,
  `SIGABRT`, `SIGBUS`, `SIGFPE`, `SIGSEGV`, `SIGXCPU`, `SIGXFSZ`, `SIGSYS`** dump
  (`sig_kernel_coredump`'s set) and every other fatal signal is `CLD_KILLED` —
  and the bit ignores `RLIMIT_CORE`, which is what made the "mpos writes no core
  files" reason this kernel's comment gave the *wrong* reason: a `SIGSEGV` child
  reports the bit with the limit at 0 and read back as 0. The second probe,
  `docs/notes/probes/probe_wcore_dumpable.c`, then split *signal* from *dump attempted*:
  under `PR_SET_DUMPABLE 0` — which makes `do_coredump()` bail at its first check,
  where this host's **pipe** `core_pattern` defeats `RLIMIT_CORE` — the *same*
  `SIGSEGV` death is `CLD_KILLED`/bit-clear, while `dumpable` 1 sets it, and the
  flag is the *child's* (the kernel's own `SUID_DUMP_ROOT` value, 2, is not
  settable through this door — Linux answers `EINVAL` — so 1-versus-0 is the pair
  the door can show). Served by computing the classification once at the
  death (the signal's `abi::signal_dumps_core` **and** the child's `dumpable`) and
  threading it through `abi::exit_chld`/`abi::wait_status` on both records, so
  `wait4` and `waitid` agree about one death. Pins: `t-wait4` (a dumpable
  `SIGSEGV` sets the bit, `SIGTERM` clears it, and a `PR_SET_DUMPABLE 0`
  `SIGSEGV` clears it) and `t-signalfd` (`CLD_DUMPED` through the descriptor,
  `CLD_KILLED` when the child is non-dumpable). `docs/notes/` §15.49.

- **A UDP send's full buffer answered `EMSGSIZE`, so a burst stopped at four — and the blocking
  half of Linux's rule is served now, with its bound named.** A socket's send buffer is finite, so a
  burst outruns it; what the caller hears then is Linux's question, and Linux's answer has two halves
  — a *blocking* sender waits for room, a non-blocking one is `EAGAIN` — with `EMSGSIZE` kept for the
  datagram wider than the buffer that would have to hold it. This kernel had one mapping for both of
  `smoltcp`'s meanings of `BufferFull` ("wider than the buffer" and "no room at this instant") and
  answered **`EMSGSIZE`** to each, so a perfectly ordinary 1400-byte datagram was refused as though it
  were oversized. Measured by `t-netstats`, which sends 256 of them back to back: **four were
  accepted** — the depth of the virtio TX ring — and every send after that was refused, so
  `tx_packets` moved by four and the burst's rate said nothing. `src/net/socket.rs`'s `udp_send` now
  asks which case it is (`data.len() > sock.payload_send_capacity()` keeps `EMSGSIZE`) and answers
  **`EAGAIN`** to the momentary full. **The wait is served too**, and it is §5.1 item 27: the state a
  full buffer puts a caller in is one Linux's blocking sender *parks* out of, and the park's wakeup
  source turned out to be the stack's own poll — the wake list every poll wakes, which is exactly the
  event that drains a socket's send buffer — so what it needed was a condition true only when the
  buffer can really take the datagram. Both earlier shapes failed on that condition rather than on the
  wakeup: a park with no deadline stopped the sweep dead at `t-netstats`'s first parked send, and a
  tick-bounded park spun at **97% CPU** because the wait's own readiness answer (`can_send()`, the
  metadata ring) was true while `enqueue` still refused on the payload ring — a park whose condition
  holds returns at once, so the caller retried, was refused and parked again without ever sleeping.
  The condition now asks **both** of `enqueue`'s questions: the packet count and the payload window
  (`udp_room_for`), whose one blind spot — the ring's wraparound — clears as the buffer drains and
  costs one more turn of a loop bounded by the four packet slots. **Measured whole on a current host
  first** (`probe-udpblock*.c`, Linux 7.2.9): with `SO_SNDBUF` at its floor and an on-link
  neighbour that never answers ARP holding the charge, three 1400-byte datagrams go in, the fourth
  *blocking* send sleeps **3072-3098 ms** until the neighbour gives up and then returns the datagram,
  and the non-blocking send at the same point is `EAGAIN` at once; a signal inside the park answers
  `EINTR` without `SA_RESTART` and is swallowed — the send restarted and completed — with it.
  **Three things stay named rather than served**, and two of them are the *size* question rather than
  the room one: **Linux's `EMSGSIZE` line is the maximum UDP datagram** (65507 accepted, 65508
  refused, measured), not the send buffer, so a datagram *wider* than `SO_SNDBUF` is still taken
  (5600 bytes into a 4608-byte buffer) — where this kernel refuses it, because its payload ring is
  4 KiB and the datagram can never be enqueued; that is the buffer-size item the ROADMAP carries
  (`SO_SNDBUF`/`SO_RCVBUF` record-only), and it moves the line the day the ring does. **The park is
  bounded** at `DRAIN_WAIT_MS` (three seconds, the window Linux's own neighbour resolution takes):
  past it the answer is `EAGAIN`, because smoltcp *keeps* a datagram its egress could not dispatch —
  an unknown neighbour's silent second, a datagram the MTU cannot carry, a link taken down — where
  Linux's device drops the frame and releases the charge, so an unbounded park here would be a hang
  rather than a wait; the bound's worst case is the behaviour this pass replaced. And the
  **wraparound** above. Until then `t-netstats`'s burst retries on `EAGAIN` (a bound, not a tolerance)
  and prints the retry count as a measurement, and its exactness pair — one `sendto` moves
  `tx_packets` by exactly one and `tx_bytes` by exactly the frame's size — is the pin. The park
  itself is `t-udpblock`. `docs/notes/` §10.4.

- **The buffer numbers are Linux's, and a datagram socket's send queue is the number it
  names. Landed 2026-10-18** (`docs/uapi/` §5.1 item 58). What stood here was
  "`SO_SNDBUF`/`SO_RCVBUF` are record-only": this kernel stored the caller's figure
  unchanged, read it back unchanged, and let the ring behind it answer for capacity.
  Measured whole on a current host first (`docs/notes/probes/probe_sockbuf.c`, Linux 7.2.11,
  `net.core.wmem_max` and `rmem_max` both 4194304, their `*_default` both 212992):
  `setsockopt` stores **twice** the ask (2304 reads 4608, 10000 reads 20000, 100000 reads
  200000); the doubling is clamped from below at each option's own floor - `SO_SNDBUF`
  4608, which is why asking 100, 1 or 0 all read 4608, and `SO_RCVBUF` 2304, whose
  doubling is visible again at 2048 -> 4096; the ceiling is the sysctl maximum applied to
  the *ask*, which is why ten million reads back 8388608; and a **negative** ask is not an
  error at all - read as unsigned it is capped at the maximum, so `setsockopt(-1)` answers
  0 and the option reads 8388608. A fresh socket reports its family's own default: 212992
  for both datagram options and 16384/131072 for a stream (`tcp_wmem`/`tcp_rmem`'s first
  entries). The queue behind the number was measured too, with the dead-neighbour fill
  `docs/notes/` §10.4 uses: 1400-byte datagrams from an unread buffer stop after **2** at
  the floor, 4 at 9216, 9 at 20000 and 57 at 131072 - about 2.2 KiB charged per datagram,
  and a 5600-byte datagram is *accepted* into a socket whose buffer reads 4608, so the
  send buffer is not the datagram line.

  Both halves are served now. The number is Linux's (`net::sock_buffer_size`, its floors
  and its 4 MiB ceiling), and for a datagram socket it is what a sender is **refused by**:
  `udp_send` asks the buffer before the enqueue and `udp_room_for` asks the same question,
  so a socket at the floor admits three 1400-byte datagrams and one at the default admits
  the ring's eleven. Linux's grace rides with it - an empty queue admits one datagram
  whatever its size. The ring rose from 4 KiB to 16 KiB for this to be possible at all (a
  ring smaller than the smallest buffer a caller can ask for could never be the one that
  binds) and from 4 packet slots to 16, so the pool can hold the eleven.

  **What stays named.** On a **datagram** socket `SO_RCVBUF` is still the number a caller
  reads and not a window this kernel resizes: the receive ring is fixed at 16 KiB, so a
  socket that asks for less does not shrink it (Linux drops at delivery once the queue
  passes the buffer). A **stream's** number is its window now - item 98 below. The
  datagram-too-big line is Linux's 65507 now and the line above it is the destination
  link's MTU (item 134, `docs/notes/` §4.6) - a datagram wider than a frame cannot leave
  because this stack has no IP fragmentation, so `EMSGSIZE` is the honest answer where a
  queue entry would die at dispatch. And the count a floor buffer
  admits is 3 here against Linux's 2, because this kernel charges the payload where Linux
  charges each skb's truesize.

  Pins: `t-sockbuf`, a new program with **12 claims** - the transformations, runnable on a
  host as well as in the guest because the floors and the ceiling are the same numbers on
  both - and `t-udpblock`'s `the fill stops where the send buffer's number says`, which is
  the governing half. `docs/notes/` §15.77 carries the gates and the counterfactual.

- **A stream's receive buffer is its window, and a listener hands it to the socket it
  accepts. Landed 2026-10-21** (`docs/uapi/` §5.1 item 98). Item 58 made `SO_RCVBUF`
  Linux's number, but on a stream the number still governed nothing: the listener's option
  stayed there, and every accepted connection was built with the default ring. Measured
  whole on a current host first (`docs/notes/probes/probe_tcp_rcvbuf.c`, Linux 7.2.11, a server
  that never reads): a listener asking 2048 is inherited as 4096 by the accepted socket and
  absorbs 8192 unread bytes, 32768 as 65536 and 47104, 262144 as 524288 and 212886 - before
  and after `listen` alike. The ring is half the stored figure (`tcp_rx_bytes`), the
  listener carries it through its pool and refills (`Listener::rx_bytes`, `add_tcp_sized`,
  `set_listener_rx`), `settle_tcp` carries it to the loopback, and `accept` copies the
  number onto the accepted socket. Pins: `t-sockbuf` grown to **18 claims** - two
  inheritance claims and three pushes until refusal, compared relatively (guest
  18432/49152/147456, host 8192/47104/286561). It also caught a send bug: `tcp_send` parked
  on a partial `send_slice` under `MSG_DONTWAIT` (a 4096-byte send against a 2048-byte
  window never returned), now answered with the count queued, as Linux's `tcp_sendmsg`
  does. Named: a datagram's ring is still fixed, a connected stream's own `setsockopt`
  cannot resize the live ring, the ring is capped at 128 KiB under §8.0's allocator, and a
  stream's `SO_SNDBUF` does not size its send ring. `docs/notes/` §4.3.3.

- **A terminal's foreground group is *session state*, and a reader is not its owner.
  Landed 2026-10-18** (`docs/uapi/` §5.1 item 56). The entry that stood here had two
  halves; the second - the number `TIOCGPTN` mints past the six virtual consoles - is
  this kernel's own and stays pinned as its own (`t-pty`: the payload under the sweep,
  the host's number printed under `MPOS_ON_HOST`). The first was the divergence, and it
  is closed: Linux keeps a terminal's foreground group strictly as the *session's*
  answer, set when a session leader makes the tty its controlling terminal
  (`__proc_set_tty`) or by `TIOCSPGRP` from that session, and reading never sets it.
  This kernel answered with the reader - `Tty::read` recorded the reading task's group
  as the terminal's foreground ("the same answer for a program that never asks") - so a
  program that read a tty it never claimed became its owner: it received the typed
  `SIGINT`/`SIGQUIT`/`SIGTSTP` and the resize `SIGWINCH`, and `tcgetpgrp` named it.
  Measured whole on a current host first (`docs/notes/probes/probe_tty_fg.c` and
  `probe_tty_fg2.c`, Linux 7.2.11, every scenario in a session of its own):

  * **a pair nobody holds has no group**: `TIOCGPGRP` on the *slave* is `ENOTTY`
    (errno 25) and on its *master* answers `0`; `TIOCSPGRP` is `ENOTTY` on either end,
    and `TIOCSWINSZ` succeeds with nobody to tell. The master's answer is not an
    oversight - Linux asks the controlling-terminal question of the slave end only
    (`tty == real_tty && current->signal->tty != real_tty`), because a supervisor that
    holds nothing but the master has no other way to learn whether it can do job
    control at all;
  * **being a session leader is not holding it**: the same answers after `setsid`
    until `TIOCSCTTY` lands, and then the group is the leader's own - on both ends,
    since a pair is one terminal;
  * **the refusals are ordered and distinguishable**: from the owning session
    `TIOCSPGRP` answers `EFAULT` for a bad pointer, `EINVAL` for a negative number,
    `ESRCH` for one that names no process (zero included), `EPERM` for a group in
    another session - and the group it would not take is where it was;
  * **reading is not claiming**: a process in *another session* reads the slave and the
    answer does not move. That is the row the old kernel failed.

  Two more measured shapes are named rather than built: a background group that tries
  to change the terminal is refused `ENOTTY` when its group is orphaned (with `SIGTTOU`
  caught) and served when `SIGTTOU` is ignored - this kernel has no terminal-generated
  `SIGTTOU` to send, so it serves the call; and a *background read* of the terminal's
  own session is `SIGTTIN`'s business on Linux (measured: the reader is stopped, its
  read never completes), which is a signal this kernel does not raise either. Neither
  is reachable from the fixture, which puts its reader in another session precisely so
  both sides of the boundary are the shapes measured. `TIOCNOTTY` is served now
  (§5.1 item 57): the leader's call gives the *session's* terminal back - its foreground
  group hears a `SIGCONT` and a `SIGHUP`, the terminal keeps no foreground, `/dev/tty`
  stops opening for every task that named it, and the pair is not hung up - while any
  other member's call clears only its own record and the session keeps the line.

  Owner: `src/vfs/tty.rs`'s `read`/`foreground` (the claim is gone), the `0x540F`/`0x5410`
  and `0x5422` arms of `src/syscall/linux/fs/ioctl.rs` (the session questions, the order
  of the refusals, and the hand-back), and `src/sched/runtime/child_signal.rs`'s
  `session_of`, `session_of_tty` and `release_controlling_tty`. Pin: `t-pty`'s three
  sections - the two foreground ones, **17 claims** (54 in the file, was 37), and the
  hand-back's **18** (72 now) - all 67 printed claims green on a current host first.
  `docs/notes/` §15.75 and §15.76 carry the gates, the counterfactuals and the fixture
  lessons.

- **A terminal's input is bounded, and a full pty master stops its writer.** Measured on Linux
  first (`docs/notes/probes/probe_pty_input.c`, 2026-12-12): raw one-byte non-blocking writes to a
  pty master stop at **20480** with `EAGAIN`, the slave drains all 20480, and the next write is
  accepted; a canonical line grows past 16 MiB without a stop. This kernel holds the raw ceiling
  (`vfs::tty::INPUT_MAX = 20_480`) and caps canonical input at 64 KiB (`CANONICAL_INPUT_MAX`) - a
  named divergence for canonical lines, because its allocator answers pressure by stopping the
  machine. A full queue parks a blocking master write (interruptible), answers `EAGAIN` under
  `O_NONBLOCK`, and `poll(POLLOUT)` is clear; console/keyboard input that cannot wait drops the
  byte. Pins: `t-pty` (`wrote 20480, errno 11`) and host
  `a_full_input_queue_stops_the_writer_at_the_linux_ceiling` (`docs/notes/` §8.0.26).

- **The DRM property-blob store is bounded in aggregate.** `MAX_BLOB` (1 MiB) bounds one
  `drm_mode_create_blob`; the store itself is capped at **64 live client blobs** and **16 MiB
  total** (`MAX_BLOBS`, `MAX_BLOB_BYTES`), and a request past either answers `ENOMEM` - Linux's
  answer when `drm_property_create_blob`'s `kvzalloc` fails, which this kernel's heap would turn
  into a machine stop. Pins: `t-drm-props`' "a client that keeps its blobs is refused once the
  store is full" and "a client that keeps megabytes of blobs is refused at the byte ceiling",
  both red on the counterfactual that removes the ceilings (`docs/notes/` §8.0.27).

- **The mount table has Linux's `fs.mount-max` ceiling.** `/proc/sys/fs/mount-max` reads and
  writes the calling namespace's ceiling (default **100 000**, Linux's own), each namespace's
  copy inherits its parent's value, and the next `mount(2)`/bind past it answers **`ENOSPC`** -
  the number Linux's own reports name for this case. Pins: host
  `vfs::mount::tests::a_namespace_refuses_more_mounts_than_its_ceiling` and `t-mount-max`'s
  eight claims on both machines, whose counterfactual reddens exactly the `ENOSPC` claim
  (`docs/notes/` §8.0.28).

- **Open file descriptions have a machine-wide ceiling, and the hard
  `RLIMIT_NOFILE` is capped.** `/proc/sys/fs/file-max` reads and writes the live-description
  budget (default **65 536**); `/proc/sys/fs/file-nr` reports `live 0 max`; an `open` past it
  answers **`ENFILE`** rather than the per-process **`EMFILE`**. `RLIMIT_NOFILE`'s hard row
  defaults to **262 144** and a `setrlimit` that would lift it past that is **`EPERM`** (Linux's
  `fs.nr_open` rule), even for root. Pins: host
  `vfs::file::tests::a_file_budget_refuses_at_its_ceiling_and_forgives_a_release` and
  `t-file-max`'s ten claims on both machines; counterfactuals redden exactly the affected
  claims (`docs/notes/` §8.0.29).

- **Epoll interest lists are charged against a machine-wide ceiling.**
  `/proc/sys/fs/epoll/max_user_watches` reads and writes it (default **65 536** live
  entries), each instance keeps Linux's per-list 1024, and an `EPOLL_CTL_ADD` past the
  machine ceiling answers **`ENOSPC`** - Linux's answer at this knob. A `DEL`, a dead
  descriptor's reap, and the instance's own drop all release their entries. Pins: host
  `vfs::epoll::tests::a_watch_budget_refuses_at_its_ceiling_and_forgives_a_release` and
  `t-epoll-max`'s eight claims on both machines; the counterfactual reddens the `ENOSPC`
  and release claims (`docs/notes/` §8.0.30).

- **The DRM completion-event queue is bounded.** A `PAGE_FLIP_EVENT` commit queues a 32-byte
  `drm_event_vblank` until the card fd is read; the queue holds at most **64 pending slots**
  (events queued plus the reservations a commit holds), and a commit past it answers **`ENOMEM`**
  before moving a pixel - Linux's failure mode for an event it could not allocate. A read
  releases its slot. Pins: host `mpos_gpu::events::tests::an_event_budget_refuses_past_its_ceiling_and_forgives_a_release`
  and `t-drm-events`' five claims on both machines; the counterfactual reddens exactly the
  `ENOMEM` claim (`docs/notes/` §8.0.31).

- **Network namespaces have a machine-wide creation ceiling.**
  `/proc/sys/user/max_net_namespaces` reads and writes it (default **64** here; Linux's path,
  machine-wide rather than per-uid, because this kernel has one user, and 64 rather than
  Linux's 0 = unlimited because a stack is a store the heap must bound). A
  `unshare(CLONE_NEWNET)` or `clone(CLONE_NEWNET)` past it answers **`ENOMEM`** before any other
  namespace kind moves. Pins: host `vfs::ns::tests::a_namespace_budget_refuses_at_its_ceiling`
  and `t-netns-max`'s six claims on both machines; the counterfactual reddens the `ENOMEM` and
  one-namespace claims (`docs/notes/` §8.0.32).

- **POSIX message queues have Linux's registry ceiling.**
  `/proc/sys/fs/mqueue/queues_max` reads and writes it (default **256**; `msg_max`/`msgsize_max`
  stay named constants). A **new**  name past the ceiling answers **`ENOSPC`**, while an
  `O_CREAT` open of an existing name is still served - the byte budget alone would let a
  one-byte-message queue cost one byte and fill the registry. Pins: host
  `vfs::mqueue::tests::the_registry_refuses_a_new_queue_at_its_ceiling` and `t-mqueue-max`'s six
  claims on both machines; the counterfactual reddens the `ENOSPC` and ceiling claims
  (`docs/notes/` §8.0.33).

- **`FIONREAD` answers Linux's per-type byte count on a regular file, a pipe, a socket and a
  terminal. Landed 2026-10-17** (`docs/uapi/` §5.1 item 30). The entry this replaces said this
  kernel answered `ENOTTY` for everything that is not the entropy pair; Linux's answer is one rule
  *per file type*, all measured on a current host first (`docs/notes/probes/probe_fionread.c`,
  `probe_fionread2.c`, `probe_ttyinq.c`, `probe_netinq.c`, `probe_unixinq.c`, Linux 7.2.9): a
  regular file is `i_size - f_pos` and is **not clamped** (a 10-byte file at offset 20 answers
  `-10`, because Linux's `put_user(i_size_read(inode) - file->f_pos, int __user *)` truncates the
  wide subtraction to a signed 32-bit word; a `/proc` file, a regular file by `S_ISREG` with size
  0, answers `-f_pos`); a pipe is its queued bytes on *both* ends; a **socket** answers its own
  receive queue - a connected **stream** end (a `socketpair` stream half, an AF_UNIX stream, TCP)
  the whole readable stream (3 + 4 written answers 7, not the first write), a **datagram** end its
  *first* pending message (5 then 9 queued answers 5, an empty queue 0), a fresh unconnected stream
  0, and a **listener** `EINVAL` (TCP and AF_UNIX alike); a **terminal** answers its input queue - a
  completed canonical line (canonical `"hi"` answers 0, `"hi\n"` 3, `"ab\ncd\n"` 6) or every raw
  byte (raw `"hello"` 5, 3 after a two-byte read) - while a pty **master** reports what the slave
  has printed (3). The two entropy devices answer `EINVAL`; a directory, an `eventfd`, `/dev/null`,
  `/dev/zero` and a **netlink** socket answer `ENOTTY`. Each node that holds the queue answers
  through the new `Inode::fionread` trait method (`src/vfs/mod.rs`), so the syscall layer keeps only
  the two answers it alone can give - the regular file's `size - pos` and the kind refusal.
  **The correction this entry carries**: the old text said a tty "answers 0", which is only the
  canonical-mode case where nothing complete is queued (the earlier probe had left raw bytes in the
  line buffer); the real rule is the readable input, measured cleanly per case above. **One
  residual stays named**: a **raw** socket's Linux answer is unmeasured here and the socket is
  unreachable to a caller, so it is refused `ENOTTY` rather than guessed. Owner:
  `src/syscall/linux/fs/ioctl.rs`'s `0x541B` arm plus the `Inode::fionread` overrides in
  `src/vfs/pipe.rs`, `src/vfs/tty.rs`, `src/vfs/pty.rs`, `src/net/socket.rs`, `src/net/unix.rs` and
  `src/net/mod.rs`; pinned by `t-ioctl` (regular file, pipe, `socketpair` stream + datagram),
  `t-pty`, `t-tcp-listen` and `t-udp-loopback`.
- **`RNDRESEEDCRNG` provenance.** Now that the reseed is real, `RNDGETENTCNT`'s 4096 stays
  a constant across it; a caller that reseeds and re-reads sees the same figure Linux shows,
  so no change is needed — recorded so the next reader does not "fix" it into a lie.
- **`/proc/<pid>/smaps` is served, and the three numbers this kernel cannot derive are a
  rule rather than a guess. Landed 2026-10-18** (`docs/uapi/` §5.1 item 54). The entry this
  replaces said `maps` was served in Linux's exact format while the two siblings were
  unwritten. `smaps` is the one `smem`, `ps_mem` and every compositor asking how much of a
  client's `wl_shm` buffer is resident read, and it is now served in Linux's own shape:
  each record *is* the `maps` line for its mapping byte for byte (measured over a process
  covering every shape: 34 of 34 records agreed), then Linux's twenty-four field lines in
  Linux's order, each value ending in column 24 whatever its width, with `THPeligible` and
  `ProtectionKey` carrying no unit and `VmFlags`' words each followed by a space.

  What is *not* Linux's is three of the accounting numbers, because this kernel has none of
  what Linux computes them from — no mapcount (`Pss`), no dirty bit and no page cache (the
  four shared/private buckets), no accessed bit (`Referenced`) — and each divergence is
  measured on both sides rather than asserted. The file answers with one rule: **every
  resident page is this mapping's own, and it is dirty**, so `Pss`, `Pss_Dirty` and
  `Private_Dirty` are `Rss`, `Shared_*`/`Private_Clean` are zero, `Referenced` is `Rss`
  (a page here becomes resident only by being faulted in), and `Anonymous` is the resident
  set exactly when no object owns the pages — which is Linux's own answer for the two
  shared shapes measured (`memfd`, shared anon: `Private_Dirty`, `Anonymous: 0`). Everything
  else is zero because the feature behind it does not exist: no KSM, no huge page, no pmd-mapped
  page, no hugetlb, no swap, no pkey, and `Locked` because `mlock` here takes no lock.
  `VmFlags` carries the same *grant* the `maps` permission column does — `rd`/`wr`/`ex`,
  `sh`/`ms`, and `mr`/`mw`/`me` unconditionally — with Linux's `ac` and `sd` deliberately
  absent, since printing either would claim a state nothing here keeps. Pin: `t-smaps`, 34
  claims, green on this host first, beside four renderer unit tests; `docs/notes/` §15.73
  carries the gates, the counterfactual and the two fixture lessons.

- **`/proc/<pid>/numa_maps` and `/proc/<pid>/smaps_rollup` are served — the two
  other spellings of `smaps`' accounting. Landed 2026-10-19** (`docs/uapi/` §5.1 item
  62). The entry that stood here had both files' formats written down and neither
  file written: "`numa_maps` is `<start> default [file=…] [anon=N] [dirty=N]
  [mapped=N] [mapmax=N] [active=N] N0=N kernelpagesize_kB=4` with spaces inside a
  name escaped as `\040`", and "`smaps_rollup` is one record for the whole address
  space under a `[rollup]` header". Both are now served, and both were measured
  again rather than taken from that note — because two of the measurements are
  mistakes a probe makes before it knows better:

  * **`/tmp` is tmpfs on this host**, so a "file" mapping made there is a shmem
    mapping whose folios are dirty from the moment the probe wrote them: a
    *read-only* mapping reported `dirty=4`. The files moved to ext4 and the answer
    changed shape.
  * **adjacent anonymous mappings merge**, so two shapes became one VMA and one of
    them looked absent. Every shape is fenced by `PROT_NONE` pages now, and the
    `maps` line beside every answer proves it.

  What `numa_maps` says, one line per mapping in `maps`' order (the gate VMA
  excepted: `[vsyscall]` has a `maps` line and no `numa_maps` one, because it is not
  a VMA of the address space at all): the **start alone, no `-end`**, then the
  policy — `default` for every mapping, since `set_mempolicy`/`mbind` are not served
  — then the name, which is `file=<path>` when a path is known, `heap` for the heap
  and `stack` for the stack, and **nothing at all** for a name that is not a path
  (`[vdso]`, `[vvar_vclock]`: measured, they print no name either). A path's space is
  `\040` and its tab `\011`; a backslash is left alone. Then, **only when the range
  holds a page**: `anon=` for a range whose pages are the mapping's own, `dirty=` for
  any the kernel counted dirty, `mapped=` where Linux's own `anon`+`file` counts do
  not add up to its total, `mapmax=` when some page's mapcount exceeds one,
  `active=`, one `N<node>=` per node, and `kernelpagesize_kB=4`. A range with no
  resident page prints the policy and no number at all — not `N0=0`.

  Two of those are the reason this kernel's line is shorter than Linux's, and both
  are named: **`mapped=` and `mapmax=` are absent**, because the first is a question
  about Linux's own two counters and the second is a mapcount — the same fact
  `smaps`' `Pss` already names. So is the **`stack`** word: this kernel names the
  heap and not the stack. And a *read-only* object-backed range answers `dirty=N`
  where Linux answers `mapped=N`, because nothing here records whether a page was
  written — item 54's rule, "every resident page is this mapping's own, and it is
  dirty", applied once more. `active=0` is the honest number: the count is the pages
  on Linux's active LRU list and this kernel keeps no LRU, and Linux prints the field
  for every range whose count differs from its total, which is every range holding a
  page.

  **One divergence is the other way round and is worth a sentence of its own:
  reading an anonymous page gathers nothing on Linux.** A read fault is satisfied
  with the shared zero page, which is not a page it counts, so a two-page read of a
  private anonymous range came back with no counts at all — where this kernel
  materialises a real frame and reports `anon=1 dirty=1`. It is named rather than
  claimed (`t-numamaps`' header carries it), because a claim has to be true on both.

  `smaps_rollup` is one record for the whole address space: a header that is the
  **bounds** of the space rather than one mapping's — `<first start>-<last end>
  ---p 00000000 00:00 0`, with `[rollup]` in the same column 73 a `maps` line names
  its mapping — and then twenty-two field lines, which is `smaps`' twenty-five with
  three taken out and three put in: out go `Size`, `KernelPageSize`, `MMUPageSize`
  and `THPeligible`, `ProtectionKey`, `VmFlags` (all one mapping's); in come
  `Pss_Anon`, `Pss_File` and `Pss_Shmem`. Its numbers are the sums of `smaps`' —
  `Rss` measured exactly (`smaps` 2096, rollup 2096) where `Pss` is not (278 against
  281, because each record's is rounded before it is added).

  Owner: `src/vfs/procfs.rs`'s `format_numa_maps`, `push_escaped_path`,
  `format_smaps_rollup` (the ABI, compiled for the host) and `resident_lines` (the one
  place the residency is counted, so the three files cannot disagree), and the two
  nodes beside `smaps` in `/proc/<pid>`. Pins: **`t-numamaps`**, a new program, 20
  claims, and `t-smaps`' ten more (33 → 43) — every one run against a current host
  first, and byte-identical across the two machines.
- **`devfs` birth modes — served (item 110).** A `/dev` node is born with devtmpfs's number:
  `0666` for `null|zero|full|random|urandom|tty|ptmx`, `0644` for `kmsg`, `0600` for the rest
  (the console tty, `tty0`, `ttyS0`, DRM, evdev, `uinput`, `rtc0`, block devices). The
  image's own eudev does the widening, measured on a real boot; the tty class's group
  ownership is the half its rules do not reach. Pinned by `t-dev-birth` on both machines
  (`docs/notes/` §3.4, item 110). A pty slave's devpts `mode=`/`gid=` mount options are
  served by item 111 (below).
- **A pty slave is born with its devpts mount's `mode=`/`gid=` — served (item 111).** Measured
  on Linux 7.2.11 (`probe.py/probe2.py/probe3.py/probe4.py` under `unshare -Urm`): an
  option-less mount births the slave `0600 0:0` (not the `0620` a comment here used to claim —
  that is the init script's own request), `mode=`/`gid=` set the slave's bits and group,
  `uid=` overrides the minting euid (which is otherwise the owner, and the minting process's
  *group* is ignored because the mount's `gid=` wins), and an unknown option fails the mount
  with `EINVAL`. The kernel's own defaults, the pair's storage (`Pty::perm`, because a
  `PtySlave` is made per lookup) and the owner hand-over are in `docs/notes/` §3.8.
  `newinstance`, `ptmxmode=` and `max=` answer `EOPNOTSUPP` rather than being ignored: there
  is one machine-wide `/dev/ptmx` and no `/dev/pts/ptmx` node, so each mount's options are
  the machine's minting defaults from then on and a pair's numbers are fixed at mint —
  unlike Linux, whose default is one instance per mount. Options for every other filesystem
  type are still ignored (named, unchanged), and `MS_REMOUNT` still carries read-only only.
  Pinned by `t-devpts` on both machines plus three host tests; counterfactual red on exactly
  five claims, each `(is 0666 …)` (item 111).
- **The console tty is published under the machine's own serial name.** `/dev/ttyS0` on
  x86_64, `/dev/ttyAMA0` on aarch64 - one node (the console tty, where the kernel log goes
  and which the kernel's standard descriptors are) under the name the psABI gives that
  machine's first serial port, which is also the name `console=` spells. `mount -t proc` and
  `mount -t sysfs` are served on **both** machines (a real init mounts and reads them); the
  machine-dependent parts - PCI config-space read/write, the evdev registry `/sys/class/input`
  enumerates - sit behind the `mpos_pci_config`/`mpos_input_registry` capability flags, so a
  machine without one builds the tree from the neutral model instead of refusing the filesystem.
  Both flags are declared by both machines now: aarch64 reaches PCI configuration space through
  the device tree's ECAM window and its virtio-input through the MMIO transport (§7.6c, §13.24).
- **`open(2)`'s flag *numbers* are the machine's, and four differ.** arm64's
  `asm/fcntl.h` overrides `O_DIRECTORY` (`0x4000` vs x86_64's `0x10000`), `O_NOFOLLOW`
  (`0x8000` vs `0x20000`), `O_DIRECT` (`0x10000` vs `0x4000`) and `O_LARGEFILE` (`0x20000`
  vs `0`, i.e. absent) before including `asm-generic/fcntl.h`. `O_TMPFILE` is
  `O_DIRECTORY`'s partner, so its composite moves with it (`0x404000` on arm64, `0x410000`
  on x86_64) while its own bit, `__O_TMPFILE` (`0x400000`), does not. The overlap is
  load-bearing rather than tidy: arm64's `O_LARGEFILE` is x86_64's `O_NOFOLLOW` bit, and
  musl's `open()` adds `O_LARGEFILE` to every open - so a kernel carrying one table answered
  `ELOOP` to every `open()` of a symbolic link on aarch64, which is what stopped `openrc`
  starting its syslog service (the loader opening `libcap.so.2 -> libcap.so.2.78`). Pinned by
  `user/tests/src/bin/fs/t-open-flags.rs` on both machines. `O_LARGEFILE` is deliberately
  undefined in the kernel: it is ignored, as Linux ignores it, and what matters is that
  ignoring it does not mean mistaking it for another flag.
- **The `DRM_VIRTGPU_*` family (`0x41..=0x4b`) is served, 2D and 3D both.** All eleven
  requests are dispatched, and each answers per card shape, as Linux's does
  (the instrument was `user/staging/virtgpu-probe/`, now deleted - its table is
  in `docs/notes/` §7.4, as are the GL card's own answers -
  `virgl=1 context_init=1 capsets=2 cached=2 mask=0x6`), with
  its one named divergence left in the `'d'` row above (of the three it carried, two
  are closed). The **mailbox** (`render::job` - an
  ioctl describes a device command and parks, because the control queue belongs to the
  render task) and a **device resource** behind a GEM handle (`Dumb.resource` in
  `drivers/drm/`) carry both halves, and the 3D commands ride the same machinery:
  `CTX_CREATE`/`DESTROY`/`ATTACH_RESOURCE`, `RESOURCE_CREATE_3D`,
  `TRANSFER_{TO,FROM}_HOST_3D`, `SUBMIT_3D`, `GET_CAPSET_INFO`/`GET_CAPSET`. There is no
  command-stream parser to fuzz because there is nothing to parse - Linux forwards the
  stream with `vmemdup_user` and never reads it (§4 rule 2's target is the
  variable-length `GET_CAPSET` reply instead, and it is
  `fuzz/fuzz_targets/virtgpu_capset.rs`). **What the family still does not buy is a
  renderer, and the reason is not in this row**: Mesa never loads the virtio driver,
  because the DRM device's parent chain carries no bus identity, so `drmGetDevices2`
  finds no card and every EGL platform falls back to `llvmpipe` - measured, with the
  sysfs attributes and the two interpositions that ruled other explanations out, in
  `docs/notes/` §7.4. **And one fix the 2D half already owes**: `CREATE_DUMB` should create a
  device resource as Linux's does, which would remove two of the three divergences above.
  It is not done because it would make every dumb buffer eagerly backed and add a device
  round trip to the path the console, weston and `/dev/fb0` all allocate through.
- **The EL0 system-instruction traps Linux answers and this kernel refuses.** Two rows of
  Linux's `do_el0_sys` table are served - the `CTR_EL0` read and the
  `DC CVAU`/`CVAC`/`CIVAC`/`IC IVAU` maintenance family, pinned by `t-el0-sysreg` - and what
  is left of that table falls through to `SIGILL`, which is Linux's own answer for a trap its
  table has no row for *but is not Linux's answer for four of these*. Linux serves the counter
  reads (`CNTVCT_EL0`/`CNTVCTSS_EL0`, `CNTFRQ_EL0`), the `CPUID` reads (`do_emulate_mrs`),
  `WFI` (whose handler simply skips it), and the point-of-persistence pair of maintenance
  operations (`DC CVAP`/`DC CVADP`). The pair is refused here for a reason the others do not
  share and it is worth naming: they need `FEAT_DPB`, and running an EL1 spelling of an
  operation the CPU does not implement is an *undefined instruction*, which this machine
  answers by stopping - so a refusal is the safe answer as well as the honest one. None of the
  four has been asked for on either machine yet (llvmpipe's flush asks for the pair that is
  served), so what is missing is need rather than design, and each refusal is a signal a caller
  can see rather than silence. Owner: `arch/src/arch/aarch64/vectors.rs`'s `el0_sys`, whose own
  doc names each. `docs/notes/` §15.36.

- **The two wait doors' writers sit where Linux's sit: the wait, then the rusage, then
  the record — and a refusal writes the record too. Landed 2026-10-18** (`docs/uapi/`
  §5.1 item 51). Item 34 gave both doors the caller's `struct rusage`; what it left was
  *where* the writes sit relative to the wait and to each other, and that is visible only
  to a caller that hands over a pointer the kernel cannot write to. Linux's `do_waitid`
  collects (or refuses) inside `kernel_waitid`, copies the `struct rusage` when — and
  only when — it has an event to report, and writes the six-word `siginfo_t` **last**, on
  every path, with that copy's own `EFAULT` outranking whatever the wait said. This door
  cleared the whole record up front, which made a bad `rusage` leave *zeros* where Linux
  leaves the caller's bytes, and made a bad record refuse *before* the wait — so the child
  Linux collects was still there. Measured whole on a current host first
  (`docs/notes/probes/probe_waitid_record.c`, Linux 7.2.9, scenarios P–Z and AA–AH):

  * **the wait comes first, and its child is gone by the time anything is refused**: a bad
    `rusage` (P), a bad record (Q), both (R) and a *straddling* rusage (AH) all leave the
    child collected — the second wait is `ECHILD`;
  * **the rusage is copied only when something was reported**: `EINVAL` (AB) and the
    `WNOHANG` "nothing yet" (AC) leave it untouched, where a reported death fills it
    *before* the record is touched — which is why a bad `rusage` leaves a writable record
    exactly as the caller wrote it (P: all `0xAA`);
  * **the record is written on every path**: a report writes the event, and `EINVAL`
    (S, AE for `ECHILD`), an interrupted wait and the `WNOHANG` zero write **six zeros** —
    and nothing else, so `__pad0` at 12 and every byte from 28 on stay the caller's own
    (S: `si_signo`/`si_errno`/`si_code`/`si_pid`/`si_uid`/`si_status` zero, the tail still
    `0xAA`);
  * **the record's refusal outranks the wait's**: `EINVAL` (T, U), `ECHILD` (V), a bad
    idtype (AD) and the `WNOHANG` zero (AF) all answer **`EFAULT`** when the record cannot
    be written — Linux writes the record after the wait and returns the write's error;
  * **a null record is legal**, and collects (W) — the caller that wants only the reap;
  * **the check is per word, not for the record**: a record whose *tail* is unmapped but
    whose six words all land is written and answers 0 (X), and one whose third word
    straddles the boundary is `EFAULT` with the two words before it already written
    (AG: `si_signo` 17, `si_errno` 0, `si_code` untouched). A whole-record check answers
    both the other way round;
  * **the rusage is a range copy, and it shows**: one that straddles into the unmapped
    page leaves its mapped head written and answers `EFAULT` (AH). This kernel refused the
    whole range before writing a byte, which was the same mistake one door over and is why
    the writer changed with the record's.

  Implemented as a split, not a reordering: `waitid_collect` does the word, the selector
  and the collection and returns a `WaitIdAnswer` (an errno, plus the event when there is
  one), touching no caller pointer; `handle_waitid` then runs the two writers in Linux's
  order and lets the last one's `EFAULT` win. `abi::write_waitid_info` /
  `write_waitid_empty` write the six words through one `put_siginfo_word`, which checks
  the word's own four bytes — that is what makes X and AG come out right — and
  `write_rusage` builds the 144 bytes and hands them to `sched::write_user`, the page-by-
  page copy Linux's `copy_to_user` is. Host unit tests: one per writer shape (the six
  words, the untouched `__pad0` and tail, the no-event zeros).

  Pin: `t-waitid`, **34 new claims** (102 in the file), every one of the reachable ones
  green on a current host first (`MPOS_ON_HOST=1`, 95 of them; the other seven move a
  child's ids, which needs a privilege, and none of the new ones does). Gate: x86_64
  183/0, aarch64 182/0, kunit 32/0, both machines' `ok:` lines byte-identical.
  Counterfactual (both writers put back): stage 1 unchanged at 565/0 — the unit tests pin the
  writers' *shape*, and that is not what moved — and the sweep `182/1` with `FAIL t-waitid` and
  **eleven** red claims by name. The precedence claims stay green there on purpose: refusing
  *before* the wait still answers `EFAULT`, so only "what happened to the child" tells the two
  shapes apart, and those are the claims that do.

  The `*status` half of that question is its own entry below (`docs/uapi/` §5.1 item 53) and was
  measured rather than assumed; the `si_uid` line `/proc/<pid>/status` prints is still the constant
  it always was, which is item 50's leftover rather than this one's.

- **A `wait4` status word is one `put_user`, and this door already answered it that way. Landed
  2026-10-18** (`docs/uapi/` §5.1 item 53). Item 51 named it as the neighbour it had not measured:
  `*status` was checked with a whole-word `buffer_ok` before a single write, and the open question
  was whether Linux's `put_user` there is **atomic** or a range copy that leaves its head behind the
  way `struct rusage` does (AG). Measured on a current host first
  (`docs/notes/probes/probe_wait4_status.c`, Linux 7.2.9, fourteen scenarios A–N), and the answer is
  atomic — so this door's shape was right and nothing in the kernel changed. With the whole page
  filled `0xAA` before every call:

  * **a word that straddles the page end is `EFAULT` with nothing written** — B, C and D (two bytes
    in and two out, one in and three out, three in and one out) all leave both reachable bytes
    `0xaa`, where the record's own range copy in the same call leaves its head behind
    (`probe_waitid_record.c` AH). The word goes whole or not at all;
  * **the reach is "mapped" *and* "writable"**: wholly inside `PROT_NONE` (E) and inside a page the
    caller made read-only (N) are both `EFAULT`, and the read-only page still holds its seeded byte
    afterwards, so the check is the permission and not just the mapping;
  * **a null pointer is "not interested"** (F): the child is reaped and the answer is its pid;
  * **`*status` is written before the record**: a refused word leaves a good `rusage` untouched (G),
    which is the mirror of item 51's own pair, where a refused record leaves the word written (H);
  * **the two answers that are not reports never reach the word**: the `WNOHANG` zero (J) is still
    `0` and `ECHILD` (K) is still `ECHILD`, both with a pointer the kernel could not write to;
  * **a refusal that does reach a report has already taken the event**: a refused death leaves the
    second wait `ECHILD` (M), and a refused *stop* is gone on the next look (L) — the loss is
    Linux's own behaviour here, not an accident of this kernel.

  Pin: `t-wait4`, **33 new claims** (84 in the file, was 51), all green on a current host first
  (`MPOS_ON_HOST=1`, and none of them needs a privilege) — every one of the fourteen scenarios the
  probe walked is a claim now, the control (A), the other two splits (C, D) and the both-refused
  shape (I) included. Gate: x86_64 `pass=183 fail=0 (183 built)`, aarch64 `pass=182 fail=0`,
  `mpos-kunit 32 passed, 0 failed` on both, exit 0; both machines' `ok:` lines byte-identical (84
  and 84, diffed clean), and equal to this host's own run but for item 34's one named divergence
  line about `ru_maxrss` and the fault/switch counters. Counterfactual: writing the word byte by
  byte with each byte passing its own `buffer_ok` — the range-copy shape, i.e. the shape the record
  has — is `pass=182 fail=1 (183 built)` with `FAIL t-wait4 exit=1` and **four** claims red by name:
  the three reachable-byte claims (B, C, D) and the both-refused one (I). Each of their own `EFAULT`
  claims stays green either way, and that asymmetry is the point: an error alone cannot distinguish
  "refused atomically" from "refused after writing what it could reach".

- **A raised `RLIMIT_SIGPENDING` buys no room past the ring.** **Landed 2026-10-17** (`docs/uapi/`
  §5.1 item 35): the queue's bound is the resource now, in Linux's shape — the target user's total
  against the target's `RLIMIT_SIGPENDING`, with `sigqueue` answering `EAGAIN` and `kill` dropping
  the copy. The one corner the storage leaves: the records live in a fixed per-task ring of
  `RT_QUEUE_LEN` (16), so the resource's **default** is 16 rather than Linux's `max_threads / 2`,
  and a caller that *raises* the limit (root may raise the hard one) still meets the ring — it gets
  `EAGAIN` at 16 anyway, which is honest about what this machine can hold but is not Linux's count.
  It is a corner rather than a hole because nothing is lost silently and the refusal is a signal a
  caller can see; growing the ring is bounded memory per task (the worst-case rule, `AGENTS.md` §4),
  which is why the number is where it is. Owner: `src/sched/signal.rs`'s `RT_QUEUE_LEN`, named in
  its own doc. Pinned incidentally by `abi.rs`'s row-11 test, which reads the default against the
  ring.

- **A mount point answers the mount, and a name a mount sits on may not be taken away. Landed
  2026-10-18** (`docs/uapi/` §5.1 item 45). Named 2026-10-17 by §5.1 item 37's own gate run, which
  is where the first half was seen: the no-follow resolver split the last name off its parent,
  resolved the parent, and looked the final component up *in it* — so the mount crossing the walking
  resolver performs on every child it looks up never happened for the last component, and
  `lstat("/proc")` answered the ramfs directory the initramfs created (`0755`, where the same name
  through the *following* door answered the mounted root's `0555`). This entry's own sentence about
  why it was not a two-line fix is what the landing turned on: one helper answered both questions,
  and the stat doors want the crossing while the make-or-remove doors want the covered **name**
  (Linux's `rmdir` of a mount point is `EBUSY`, not the removal of the mounted root). Measured whole
  on a current host first, in nine sections (`docs/notes/probes/probe_mountpoint_doors.c`, Linux 7.2.9,
  root) with a tmpfs over a `0755` directory and a file bind so one mode word and one `st_dev` say
  which inode answered; the tables, the orderings and the tokens are in §5.1 item 45 and in
  `docs/notes/` §15.63. **What landed is the split the sentence implied**: `resolve_walk` gained a
  trailing-link mode (Linux's `LOOKUP_FOLLOW` against `LOOKUP_NOFOLLOW` for the last name only —
  the flag says nothing about mounts, which are crossed under either, which is exactly why the two
  questions are two arguments), the no-follow resolver *became* that walk so the crossing happens
  with the walk's own bind state, and the old parent-and-lookup body survives as
  `resolve_entry`/`resolve_entry_at` for the three doors whose question is a name (`mkdirat`'s,
  `mknod`'s and `mknodat`'s `EEXIST` probes). The refusal is `is_mount_point` — a fact about the
  node, Linux's own `d_mountpoint` — asked at the end of `may_remove` (after the permission half,
  where the measurement puts `EACCES` before `EBUSY`) and on either end of `renameat2`, whose type
  pair (`EISDIR`/`ENOTDIR`) comes first for the same reason. Pin: `t-mountpoint` (37 claims, both
  machines, green on this host first) beside `t-proc-modes`' 20 and three host unit tests. **Two
  things the probe found stay named**: a `rename` between a bind's own view and the outer tree is
  `EXDEV` on Linux (`old_path.mnt != new_path.mnt`) and is still served here, and the *file* mount
  point — the only case where `unlink`'s half of the refusal is reachable — cannot exist in this
  kernel, since every mount it can make lands on a directory.

- **The three capability scopes this kernel's one word could not express. Named 2026-10-17, all
  three landed by 2026-10-18** (`docs/uapi/`
  §5.1 items 38, 39, 40 and 42; `crates/cred`'s `Credentials::user_ns_initial`). The landed change
  gives the model the two questions Linux's own call sites ask — the caller's *own* namespace
  (`has_effective`, what `unshare`'s `CAP_SYS_ADMIN` and `chroot`'s `CAP_SYS_CHROOT` ask) and the
  **initial** one (`capable`, what `mknod`'s, `fileattr_set`'s, `syslog`'s and `reboot`'s ask,
  measured in `docs/notes/probes/probe_capable_scope.sh`: a user-namespace root is served the first two and
  refused the last four). Linux has three more shapes, and each site below asks one of them:

  - **`setns` asks the namespace being *joined*** — `ns_capable(ns->user_ns, CAP_SYS_ADMIN)` — and
    the check comes *before* the "already in it" no-op. Measured (the probe's `setns` mode): a
    credential scoped to a child user namespace, holding the whole set in it, is `EPERM` when it
    joins a mount namespace owned by the initial one. This kernel asked the caller's own, so such a
    caller was allowed where Linux refused. **Landed 2026-10-18** (`docs/uapi/` §5.1 item 42):
    `Namespace::owner` holds whose each namespace is — written where one is *made*
    (`vfs::ns::mint_owned`), with `USER` its own owner, which is Linux's `ns_common::user_ns` and
    the reason joining a *sibling* from inside one is `EPERM` while joining one made *inside* it is
    served — and `userns::Caller::capable_in` is the four-clause walk that answers it, whose third
    clause (the caller *made* the next one down) is what makes a namespace a grant rather than a
    view: a caller with an empty set can still join what it made. The whole table is a host unit
    test in `crates/userns`, and `t-ns-setns` pins the two halves on the machine — `EPERM` for the
    no-op the machine's own namespace is served, and `0` for the same no-op once the namespace is
    the caller's own (a *real* re-join is not expressible here yet: a descriptor in this kernel
    follows the process, which is the entry at the bottom of this file).
  - **`AF_PACKET` asks the *network* namespace's owner** — `ns_capable(sock_net(sk)->user_ns,
    CAP_NET_RAW)` — which is why the measurement splits the two ways it does: `EPERM` inside a bare
    user namespace (the net namespace is still the machine's, whose owner is the initial one) and
    **served** inside a user namespace made *with* `CLONE_NEWNET` (its owner is that user
    namespace). This kernel asked the caller's own, so the bare case was served where Linux
    refuses. **Landed 2026-10-18** (§5.1 item 42, the same `owner` table): the door asks
    `ns_capable_of(owner_of(current_net_ns))`, and `t-ns-net` pins both halves in one child — the
    whole set held inside a bare user namespace still hears `EPERM`, and the same caller opens the
    same socket in a namespace it made.
  - **`CAP_DAC_OVERRIDE` and `CAP_DAC_READ_SEARCH` ask the *file's* filesystem's user namespace**
    - `capable_wrt_inode_uidgid` - and they are the reason a check is not "is the
    caller root". **Landed 2026-10-17** (`docs/uapi/` §5.1 item 39). Measured whole on a current
    host first (`probe_capable_scope.sh dac`, root with each capability dropped from the
    effective set in turn, against mode `0000` and `0444` fixtures): `CAP_DAC_OVERRIDE` grants a
    read *and* a write on a non-directory **whatever its bits are** - the clause that required some
    triad to carry the bit is gone from Linux, so a `chmod 000` file is readable and writable by a
    caller holding it, where this kernel refused both - and grants execute only where some execute
    bit exists (`S_IXUGO`), which is what makes `access(X_OK)` on a `0644` file `EACCES` even for
    root and the compound `R_OK|W_OK|X_OK` refused where `R_OK|W_OK` is granted;
    `CAP_DAC_READ_SEARCH` grants a read on its own and everything on a directory but a write; and a
    caller whose credentials are *not* in the file's namespace - uid 0 mapped to the outside root,
    the probe's fourth block - is refused by both. **The rest of the family landed 2026-10-18**
    (`docs/uapi/` §5.1 item 40) - the *owner-shaped* calls asked "is the caller root or the owner"
    where Linux asks `inode_owner_or_capable` = `fsuid == owner || capable_wrt_inode_uidgid(
    CAP_FOWNER)`, and `chmod`'s set-group-id rule asked `uid 0` where Linux asks
    `in_group_or_capable(.., CAP_FSETID)`. Both are measured the same way and were their own pass,
    which is what this entry said; it is done now, together with `CAP_CHOWN` (which `chown`'s two
    arms ask) and the discovery that the timestamps call is *two* questions rather than one
    (`ATTR_TOUCH` accepts write permission, `ATTR_TIMES_SET` does not). The two object-shaped
    scopes above — the namespace being joined and the network namespace a packet socket is opened
    in — landed together on 2026-10-18 (§5.1 item 42), because they are one question: whose the
    *object* is. **What stays named** is the same capability's third door, below.

- **A write to a set-uid file leaves the bit, and `CAP_FSETID` is what would have taken it.**
  **Landed 2026-10-18** (`docs/uapi/` §5.1 item 41). Linux's
  `file_remove_privs` runs the same two bits off a **write** and a **truncate** as it does off a
  `chown`, which is the whole reason a set-uid program cannot be handed to somebody by editing it
  in place - and it is `CAP_FSETID` that spares them, so this is the same capability's third door.
  Measured on a current host (`docs/notes/probes/probe_suid_write.c`, Linux 7.2.9, a root caller writing
  one byte to fixtures carrying the bits): with the whole set held a write to `04755` leaves
  `04755` and one to `02755` leaves `02755`, and with `CAP_FSETID` dropped alone both come back
  storing **`0755`** - the set-uid bit **and** the set-group-id bit, including the set-group-id of
  a file in a group the caller is *not* in, which is where this door differs from `chmod`'s (there,
  being in the group spares the bit; here only the capability does). A `truncate` to zero does the
  same thing, because it is the same helper. The one shape the rule leaves alone is the
  set-group-id with no group execute - `02644` stays `02644` - the same locking-mark clause a
  `chown` honours and a `chmod` does not. This kernel's write path touched neither bit, so a caller
  that dropped the capability kept an authority Linux would have taken away. It asks now, through
  `crate::vfs::remove_privs` (and the `without_set_id` two clauses it shares with item 40's `chown`
  door), at the four doors Linux reaches: `File::write`, `ftruncate`, `truncate` and an `open`'s
  `O_TRUNC`. **One shape stays named**: a write through a mapping, which Linux does not strip
  either. The other one - `fallocate`'s resize, which reached `Inode::truncate` without passing any
  of those doors - is measured and closed one bullet down (§5.1 item 52), and it turned out to be
  wider than a resize: the flag question and the clocks were missing on every successful call, the
  ones that grow nothing included.

- **`fallocate` is a write even when it writes no byte: it costs the file its set-id bits and
  stamps its clocks. Landed 2026-10-18** (`docs/uapi/` §5.1 item 52). Item 41 gave the write path
  Linux's `file_remove_privs` at four doors and named this one as unmeasured. Measuring it widened
  the question: Linux's `vfs_fallocate` ends **every** successful path in `file_modified`, and that
  is three facts at once - the set-id bits go unless `CAP_FSETID` spares them, `mtime`/`ctime`
  move, `IN_MODIFY` is reported - while the immutable flag refuses the call before anything is
  allocated. This door reached `Inode::truncate` directly, so it passed none of them, and the two
  paths that grow nothing (`KEEP_SIZE`, a range already inside the file) passed nothing at all
  because they never reached the truncate. Measured whole on a current host first
  (`docs/notes/probes/probe_fallocate_mode.c`, Linux 7.2.9, on ext4 under `/home` and on tmpfs under
  `/tmp`, the two agreeing):

  * **the bits go on every successful call, not only on a resize**: a `4755` file stores `0755` for
    a grow (A), a `KEEP_SIZE` that leaves the length at 4 (B), a range starting past the end (C),
    a `KEEP_SIZE` past the end (D) and a range already inside the file (E), and a `2755` set-gid
    file stores `0755` too (F). The rule is the call's, not the size change's;
  * **the clock moves on the same set and on no other**: with `mtime` pinned to `1000000000` by
    `utimensat`, all six successful calls come back reporting the current second, and a refused one
    (J: `EPERM` on an immutable file) leaves both the pinned second and the 4-byte size exactly
    where they were - so the stamp belongs to the success arm, not to the call;
  * **the capability is what spares the bits, and only them**: as root, which holds `CAP_FSETID`,
    the same grow leaves `4755` and *still* moves `mtime` (H). Two rules, two questions;
  * **the immutable flag refuses this door, and the append-only flag does not**: a descriptor
    opened before `chattr +i` answers `EPERM` with the size unchanged (J), while an append-only
    file serves both the growing range and one inside the file (I, K). That is
    `crate::vfs::may_modify` and **not** `may_alter`, which would have refused the `a` file Linux
    serves - the measurement is the whole reason the narrower predicate is the right one.

  Implemented as a flag question where Linux asks it (after the descriptor's write mode, before the
  kind) and one helper at both success arms: `fallocate_modified` runs `remove_privs`, then
  `set_times(atime, now)` - the `ctime` rides with it, as `set_times` promises - then the
  `IN_MODIFY` event, which is `file_modified`'s order.

  Pin: **13 claims** - `t-fallocate` 9 (the pinned clock, the allocation that cannot change the
  length, the moved `mtime`, the length that did not move, the re-pin, the refused `EINVAL` and its
  untouched clock), `t-caps` 2 (the set-id bits with `CAP_FSETID` dropped, beside the whole set's
  control) and `t-fsflags` 2 (the `EPERM` and the size it left alone). Host: every one of the nine
  `t-fallocate` claims green on a current host under `MPOS_ON_HOST=1`; the `t-caps` and
  `t-fsflags` ones are the gated kind (a dropped capability, an immutable file), and both files
  name that and stop on an unprivileged host - which is what the sweep, running as root, measures.
  Gate: x86_64 `pass=183 fail=0 (183 built)`, `mpos-kunit 32 passed, 0 failed`, exit 33; aarch64 `pass=182 fail=0 (182 built)`, kunit 32/0; both machines' `ok:` lines for the three programs identical claim by claim (diffed, carriage returns aside). Counterfactual (both halves put back - no flag question, no
  `fallocate_modified`): stage 1 unchanged (`565 passed; 0 failed` - no unit test asks this question, and the writers are not what moved), and the sweep `pass=180 fail=3 (183 built)` with `FAIL t-caps`, `FAIL t-fallocate` and `FAIL t-fsflags`, **three** red claims by name: `FSETID dropped: an allocation costs the same two bits (got 4755)`, `an allocation moves mtime off the pinned second`, and `fallocate is EPERM (got errno 0, want 1)`. The other two new claims are controls and saying so is the point: `whole set: and so does an allocation` holds on the old kernel because root keeps the bits either way, and `and the file did not grow` holds because the request was `KEEP_SIZE`, so the size never depended on the fix.

- **A namespace descriptor *is* the namespace, and the pin is what makes `setns` a
  join. Named 2026-10-18, landed the same day** (`docs/uapi/` §5.1 item 44;
  `probe_ns_fd_pin.c` for the pin, `docs/notes/probes/probe_ns_fd_stat.c` for
  the file's shape, Linux 7.2.9). Linux's `/proc/<pid>/ns/<kind>` is a procfs *link*
  whose target is an `nsfs` inode - opening it resolves the object **once**, and the
  descriptor names that namespace for as long as it is held. That is what makes
  `setns(fd)` a join rather than a question about where the maker stands now, and
  what lets a namespace outlive the process that made it. Measured as the probe's
  three readlinks - `4026531832`, the copy's `4026532932` after an `unshare`, then
  `4026531832` again - and as the file's own shape: `lstat` reports the link
  (`symlink 0777`, the procfs inode's own number), `stat` and `fstat` report a
  **regular `0444` file of size 0 whose `st_ino` is the namespace's own number**
  (two names of one namespace agree on it), `read` is `EINVAL`, `lseek` `ESPIPE`,
  and a write-ish open (`O_WRONLY`, `O_RDWR`, `O_TRUNC`) is `EPERM` for root and
  unprivileged callers alike, while `O_APPEND` alone is served. This kernel handed
  the *link* back for the opened descriptor, so `setns` re-resolved the `(pid,
  entry)` pair and the same three readlinks answered the copy's number twice - and
  `stat` of a namespace name reported the link rather than the file it is followed
  to. Both are the same missing thing, closed in one pass: `vfs::ns::NsFile` is the
  file the walk now denotes for a followed namespace name (owner: `src/vfs/ns.rs`,
  the substitution in `src/vfs/mount.rs`'s walk, the doc contract on
  `Inode::as_namespace`), with `readlink`/`lstat` untouched because they stop at the
  link, which is the split Linux makes. Pin: `t-ns-setns`' descriptor section - the
  five discriminating claims are the two shapes, the inode number, the write-ish
  refusal, and the join landing in the descriptor's namespace rather than the copy -
  beside the host unit test `an_opened_namespace_descriptor_has_the_shape_a_host_measured`.

- **A directory's `read(2)` answers `EOPNOTSUPP` where Linux answers `EISDIR` — and
  `sendfile(2)` from one answers `EOPNOTSUPP` where Linux answers `EINVAL`. Landed 2026-10-18**
  (`docs/uapi/` §5.1 item 47). Measured on a current host first (Linux 7.2.9, `read(2)`
  through `ctypes`: `-1`, errno **21** `Is a directory`, and `python3`'s `os.read` agreeing;
  `sendfile(1, dirfd, NULL, 16)`: `-1`, errno **22** `Invalid argument`, while the same call
  from a regular file copies the bytes it was asked for) and then in this kernel's own words
  on a booted machine (2026-10-18, `cat` on a directory: `mpos: syscall 0 (fd 3) ->
  EOPNOTSUPP`, `cat: read error: Not supported`, with `mpos: syscall 40 (fd 1) -> EOPNOTSUPP`
  for the `sendfile` attempt that preceded it). Both are the *shape* rule of §3:
  `EOPNOTSUPP` tells a caller "this kind of file cannot be read that way", and Linux's two
  answers tell it *what it named* — a program that probes a path with `read` branches on the
  two differently. The owner of the first was the trait's default (`Inode::read_at` is
  `Err(VfsError::Unsupported)`, and a directory overrides the *listing* door rather than this
  one): Linux's rule lives in the directory's own `f_op` (`read = generic_read_dir`, which
  returns `-EISDIR`), so it is a kind-wide answer, and the landing spelled it once in the door
  every read reaches (`File::read`, after the mode check and *before* the empty-buffer
  short-circuit — measured, a directory's zero-length read is refused too, where a file's is
  `0`). The second is `sendfile`'s own source question (`EINVAL`), asked after its own
  count-0 return (measured: `0`), and the write half needs no twin: a directory cannot be
  *opened* writable at all (`open(dir, O_RDWR)`/`O_WRONLY` are `EISDIR`), so a caller only ever
  meets a read-only description's `EBADF`. The whole table — five read doors, the two
  `sendfile` answers, the open refusals and the controls on a regular file — is
  `docs/notes/probes/probe_dir_io.c`, and the pin is `t-dir-io` (14 claims) beside the host unit test
  `a_directory_has_no_byte_reader`; item 47 carries the gates and the counterfactual.


- **`rmdir` inside the device tree answered `EOPNOTSUPP`, where Linux's `devtmpfs` removes the
  directory. Landed 2026-10-18** (`docs/uapi/` §5.1 item 48). Measured in this kernel's own words on
  a booted machine (2026-10-18, the first machine's GL card): `mpos: syscall 84 (path
  /dev/dri/by-path) -> EOPNOTSUPP`, which is udev doing what it does to that directory at every boot
  — remove it, then publish the `by-path` links again — while a current host serves the same call
  (measured as root on devtmpfs: `mkdir /dev/<name>` and `rmdir /dev/<name>` both answer 0), which is
  why the host's own database entry carries a `by-path` symlink beside the node (§7.4). The
  asymmetry was this tree's rather than the kind's, and it was wider than the one line that found
  it: `devfs`'s `create` *did* accept a directory (`DevDirNode`, `src/vfs/devfs.rs`), so `mkdir`
  there was served, while neither node had an `rmdir` at all **and** each `unlink` was a plain map
  removal that took a directory as readily as a node — so the two doors were not a split, and the
  trait's default `Unsupported` answered the call udev makes. Both nodes own the door now
  (`check_empty_dir` asks the kind and then the emptiness, *before* the name goes, which is what
  makes a refused `rmdir` leave the directory where it was), `unlink` gained the `EISDIR` it lacked,
  and the mount-point half needed nothing: `may_remove` already refused it with `EBUSY` (§5.1 item
  45). Pin: `t-devtmpfs`'s removal section, **14 claims** (44 in the file, was 30) beside two host
  unit tests over the same table; item 48 carries the measured host table, the gates and the
  counterfactual, and the boot that logged this line is quiet now — `/dev/dri/by-path` published, and
  no `mpos: syscall` line in the whole console. One shape stays named: a regular file and a symlink
  under `/dev` are removable through `unlink`, as on Linux, but a driver's own *node* cannot be
  re-made through `mknod` here — the device tree's names come from the drivers, which is a property
  of the tree rather than of the removal doors.

- **A read of a watched file reports `IN_ACCESS` — at the doors, not inside `File::read`.
  Landed 2026-10-19** (`docs/uapi/` §5.1 item 60). The inotify module's header had carried
  `IN_ACCESS` as a deliberate non-event since it landed, on a rationale that had gone stale:
  "the read path does not bump atime, so the event would be half a lie". The read path *does*
  bump atime now (ext4's `relatime` bump, §3.3), and Linux's answer is unconditional — one
  `IN_ACCESS` per successful read-family or copy call that moved bytes, whatever the stored
  time then says. Measured whole on a current host first (`docs/notes/probes/probe_inotify_access.c`,
  Linux 7.2.11, one scenario per leaf): a `read` reports one record with an empty name, and so
  do `pread`, a two-iovec `readv` (**one**, not two), `sendfile` (either offset form),
  `copy_file_range`'s source and a file→pipe `splice`; a read at EOF, a zero-length read, a
  failed read, a directory read (`EISDIR`) and an **`mmap` page fault** all report nothing; a
  pipe→file `splice` reports `IN_MODIFY` instead; and a watch that did not ask for the bit is
  silent. Where the emit sits is the measured half: Linux's `fsnotify_access` is at the syscall
  boundary, because the kernel's own readers (`read_file`, the `execve` load) reach
  `File::read` too and `kernel_read` reports nothing — so the owner is the syscall layer
  (`notice_access`, the single call-site helper the three read doors and the three copy doors
  ask) over `vfs::inotify::emit_access`. Pin: `t-inotify`'s 22 new claims (24 → 46) beside the
  host unit test `emit_access_reports_a_read_only_to_a_watch_that_asked`; item 60 carries the
  gates and the counterfactual. The one shape it named as still open — a *write* made by a copy
  door was invisible to `IN_MODIFY` — is closed by the entry below (item 61).

- **A write of a watched file reports `IN_MODIFY` once per call — the write half of the record
  above. Landed 2026-10-19** (`docs/uapi/` §5.1 item 61). The entry item 60 named as still open:
  a `copy_file_range` or a pipe→file `splice` wrote through `Inode::write_at`, below the
  `File::write` chokepoint that reports, so a watcher on the destination heard nothing — and the
  `File::write` comment claiming every copy door reached it "so the event is said once" was
  simply false. Measuring on a current host first (`docs/notes/probes/probe_inotify_modify.c`, Linux
  7.2.11) found the rule is the one `IN_ACCESS` already follows — *one `IN_MODIFY` per call
  however many pieces carried it*: a two-iovec `writev`/`pwritev`/`pwritev2` reports **one**, and
  so does a 10 KB `sendfile` (three 4 KiB chunks), a 10 KB `copy_file_range` and a pipe→file
  `splice`; the source of a copy is read and hears none; a zero-length write moves nothing; and a
  watch whose mask lacks the bit is not told. Only the scalar `write`/`pwrite` doors already
  reported correctly, through `File::write`. The fix is a `write_quiet` on `File`
  (`write_reporting(buf, false)` — `remove_privs` still runs, only the report is held) that the
  vectored and copy doors write their call through, each saying the one event itself from the
  syscall layer's `notice_modify(fd)`, the mirror of `notice_access`: the `handle_writev` wrapper
  (whose body moved to `writev_inner`, so `writev`/`pwritev`/`pwritev2` share it), and
  `handle_sendfile`/`handle_copy_file_range`/`handle_splice` (the last only when its output is
  not a pipe). Pin: `t-inotify` grows **21 claims** (46 → 67) beside the host unit test
  `write_quiet_moves_bytes_without_reporting_modify`; item 61 carries the gates and the
  counterfactual. The module's departures — `IN_UNMOUNT`, a watched directory's `IN_MOVE_SELF`,
  and a watched *regular file* not surviving a rename — are unchanged (item 267 closed the
  replaced-name bookkeeping below).

- **A rename that replaces a name is one move, and it retires the replaced inode's watch
  (item 267).** The watched directory was told `IN_MOVED_FROM` + `IN_MOVED_TO` on one cookie and
  **nothing else** — measured on a current host first (`docs/notes/probes/probe_inotify_rename.c`, Linux
  7.2.14), where `vfs_rename` does not report the unlink it performs — while the victim's own watch
  heard `IN_DELETE_SELF` then retired with `IN_IGNORED`, after which `inotify_rm_watch` of it is
  `EINVAL`. This kernel's copy-based rename unlinked the victim through `dir.unlink` and reported
  nothing, so that watch stayed in the registry for ever keyed on an inode no name reached; the fix
  is the missing `notify_deleted` for the inode `renameat2` already looks up. Pin: `t-inotify` 8 new
  claims (67 → 75) on both machines, the leak detector being `rm_watch` of the retired wd answering
  `EINVAL` where a leaked watch answers 0; the counterfactual reddens exactly those two claims.
  Item 267 carries the gates. What is still structural: a watched regular file does not survive a
  rename here — the copy is a fresh inode, so its watch is retired where Linux hands it
  `IN_MOVE_SELF` and keeps it — and `IN_UNMOUNT` and a directory's `IN_MOVE_SELF` stay named.

- **A datagram socket's `SO_RCVBUF` sizes its receive queue — served (item 58's boundary).**
  The number was Linux's and nothing read it: the receive ring was a fixed 16 KiB, so a
  small ask did not shrink the queue and a large one did not grow it. Measured on the host
  first (`probe.c`, Linux 7.2.11, 1400-byte datagrams on loopback,
  non-blocking receive counted until `EAGAIN`): the stored figure *is* the queue's budget —
  ask 1024 stored 2304 queued 1; 4096/8192/3; 16384/32768/14; 65536/131072/56; the 212992
  default queued 92, i.e. about 2.3 KiB charged per full-size datagram (its skb's truesize).
  Here the ring is built from the stored figure (`net::udp_rx_bytes`, slots
  `udp_rx_slots`), capped at 64 KiB per socket (§8.0: allocated eagerly, allocator panics)
  and charged the payload rather than the truesize: 1 / 5 / 23 / 46, with the cap named.
  Pinned by `t-sockbuf` sections 8 and 9; counterfactual (`udp_rx_bytes` pinned to the old
  ring) reddens the two comparison claims by name. Record: `docs/notes/` §4.3.3.1,
  `docs/uapi/` §5.1 item 58's addendum.

- **`io_uring_setup`/`enter` — served for the measured synchronous subset (item 115).**
  The ring ABI was measured on a real-root Linux 7.2.11 with a hand-built ring: a
  120-byte params struct whose offsets are Linux's own, three mmaps at
  `0`/`0x8000000`/`0x10000000`, `cq = 2 x sq`, entries rounded up to a power of two,
  `enter` answering the SQEs it consumed, and per-opcode completions
  (`NOP` 0, `READ`/`WRITE`/`READV`/`WRITEV` the byte count, `FSYNC`/`CLOSE` 0,
  unknown opcode `-EINVAL`, bad SQE fd `-EBADF`, `GETEVENTS` parking until `EINTR`).
  Served in that shape; a served opcode keeps working while anything outside the subset
  completes `-EOPNOTSUPP` per item. Named refusals: every non-zero setup flag, every
  `io_uring_register` op, and the SQ cap at 1024 entries (Linux 32768, §8.0's bound).
  Pinned by `t-io-uring` (22/22 on the host, Linux being the reference, and the guest
  claims including the three divergences); counterfactual reddens the pin with `-38`.
  Record: `docs/notes/` §6.32, item 115.
- **A dead task's memory files refuse the *open*, and the open keeps what it took (item 268).**
  `/proc/<pid>/auxv` and `/proc/<pid>/environ` refused at the read and always with `ENOENT`, so a
  task that had just died looked like a number that never existed — and `environ` did not refuse at
  all, handing out the dead task's 14 bytes of environment. Measured on a current host first
  (`z.c`, `q.c`, `s.c`, `t.c`; Linux 7.2.14): a zombie's `auxv`, `environ`,
  `smaps_rollup`, `pagemap` and `mem` refuse the **open** with `ESRCH`, a collected number with
  `ENOENT`, a stranger's open of a root-owned zombie with `EACCES` (the permission word answers
  first), and `cmdline`/`maps`/`smaps`/`numa_maps` open and read nothing; a descriptor opened while
  the task lived serves what the open took (`16 + 352 = 368` of `368`, with no read before the
  kill), where a *re*open after the death is `ENOENT`. This kernel now answers through
  `crate::sched::TaskMemory` (`Bytes`/`NoMemory`/`NoTask`, in `sched/policy.rs` because `runtime`
  is bare-metal only) and a defaulted `Inode::open_check` asked by the open handler **after** the
  permission word — not in `open_replacement`, which runs before it and would answer `ESRCH` to the
  stranger Linux answers `EACCES`. `ProcFile` gained a `capture` the open runs, distinct from
  `generate`, so a captured body is the descriptor's for its life. Pin `t-proc-dead` (17 claims) is
  green on both machines and under `MPOS_ON_HOST=1`; three counterfactuals redden exactly the
  claims they remove (`.../cf2.log` 3, `.../cf3.log` 3, `.../cf4.log` 1), and a host unit test pins
  the two refusals and the capture. Named leftovers at the time: `pagemap`/`mem`/`stack` had no node here
  (`ENOENT` for the path, so Linux's `ESRCH` was moot) - `pagemap` was built by **item 269**
  (`docs/notes/` §6.150), `mem` by **item 270** (§6.152), `stack` still has none - and the
  `X`-state task shares only the zombie's measured answers. `docs/notes/` §6.149.

- **`/proc/<pid>/pagemap` answers the page tables as words (item 269), with three bits named as
  models.** No node existed at all (`ENOENT` for the path). Measured on a current host first
  (`p.c/q.c/s.c`, Linux 7.2.14): `0400` and `st_size` **0**; the offset is a byte
  offset into a stream of 8-byte words, so a non-word offset or a non-word length is `EINVAL(22)`
  and a read past the top of the address space is a plain end-of-file; a touched private anon page
  reads `0x8180_0000_0000_0000` (present, exclusive, soft-dirty), an untouched page of the same
  mapping reads soft-dirty alone, a read-faulted private file page adds the file-page bit, an
  address in no VMA reads `0x0`, a zombie's open is `ESRCH(3)`, a collected number's is
  `ENOENT(2)`, and a stranger's open of a root-owned zombie's is `EACCES(13)` because the ptrace
  question answers before the address space is asked about. This kernel answers the same words
  from the two structures it keeps - the describing ranges (`sched::map_facts`) and the page
  tables (a new `sched::page_present`, one walk per page, the table's lock entered and left around
  each) - and names its three derived bits instead of faking them: PFNs are always 0 (Linux's own
  unprivileged answer), soft-dirty is always set inside a VMA because nothing here has ever cleared
  a reference and there is no `clear_refs`, and `exclusive` means "present and not shared" because
  there is no page mapcount (measured divergence: a single-process `MAP_SHARED|MAP_ANONYMOUS` page
  is `0xa180_…` on the host and `0xa080_…` here). Pin `t-pagemap` (17 claims) is green on both
  machines and under `MPOS_ON_HOST=1`; two host unit tests pin the arithmetic; counterfactuals
  redden exactly 3 and exactly 1 claim. `docs/notes/` §6.150.

- **`/proc/<pid>/mem` serves the address space as a byte stream, both directions (item 270).**
  Linux measured first (`m.c/n.c/o.c/p.c`, 7.2.14): `0600` and `st_size 0`; the
  offset is the virtual address, byte granular; `EIO(5)` in no mapping and `EINVAL(22)` for a
  negative offset; short transfers that stop at the first unservable page; `FOLL_FORCE` serving
  writes into `PROT_READ` and both halves of a `PROT_NONE` page; `EBADF` for the wrong direction;
  and item 268/269's refusal ladder (`EACCES` first, then `ESRCH`/`ENOENT`). What a plain copy
  cannot do is the interesting part: the pager gained a `force` parameter, and a write **breaks
  the copy-on-write page first** with the tracee's own `Mm` books (`break_cow_at`), because a
  debugger poking a page a forked tracee shares must not write the frame the fork also maps.
  Pin `t-proc-mem` (17 claims; two guest-only, skipped with a `note:` on the host) is green on
  both machines; four counterfactuals redden exactly their claims, and the two claims that first
  measured nothing - a grandchild that read before the poke, and a `describes_task` a stranger
  could not see - were reworked until they did. Named leftovers: the descriptor does not hold the
  `mm`, `stack` has no node, no swap or huge-page bits exist here. `docs/notes/` §6.152.

### A node with no pages is refused at the `mmap` call, not at its first fault (item 271)

Reported from the guest: `mkfontscale` died of `SIGSEGV` inside a mapping of `/root/.local`,
and `/root/.local` is a **directory**. The guest's own `strace` shows the call - `open` (`4`),
`fstat` (`S_IFDIR|0700`), `mmap(NULL, 4096, PROT_READ, MAP_PRIVATE, 4, 0)` - and this kernel
answered it with a mapping. The first touch asked the directory for its bytes, `read_at`
answered `EISDIR`, and the fault killed the task.

Measured on Linux 7.2.14 (`p.c/q.c/r.c`): `mmap` of a directory, a FIFO, a
socket, `/dev/null` and every `procfs`/`sysfs` file is `-1 ENODEV`; a regular file maps and
reads back; `/dev/zero` maps. `len 0` and an unaligned offset are `EINVAL`, `fd = -1` is
`EBADF`, all before the node is asked - and `PROT_NONE`/`MAP_SHARED` are still `ENODEV`.

Served now by a defaulted `Inode::mappable()` (Linux's `f_op->mmap`), answered `false` unless
the node says its bytes are storage - `RamFile`, `Ext4Ino` (a regular file's inode) and
`P9Inode` do - with the door answering `err::ENODEV` before either copy arm. Defaulting to
`false` is deliberate: a node that forgets is refused with Linux's number, where a default of
`true` would accept a mapping its faults cannot serve - and that failure is a kill, not an
errno. Pin `t-mmap-refuse` (14 claims, host + both arms); the counterfactual reproduces the
report (`exit=139`). `/dev/zero` was a named divergence then; **item 285** (§5.7) maps it, via a
third question (`maps_as_anonymous()`) that routes it into the anonymous arm instead of adding a
mapping kind, and gives the door the descriptor-access rule it had never had. (§5.6, item 271)

**`execve` reads a window, not the file (item 272, §6.154).** The guest's `chromium` answered
`/usr/bin/chromium: exec: line 36: /usr/lib/chromium/chromium: No space left on device` for a
294 MiB binary on a filesystem with **549 MB free** - the number was the memory allocator's, not the
disk's. Linux reads `BINPRM_BUF_SIZE` (256) bytes to decide what the file is and lets the loader map
the segments its headers name, reading each page when it is wanted; this kernel read the whole file
into one `Vec` (a 294 MB request against a 64 MiB largest block, `MAX_ORDER = 14`) and reported the
allocation failure as the disk's `ENOSPC`. Now: `mm::elf` parses from a `Source` (header, program
header table and the two small relocation tables, each bounded), `map_image` reads each page through
the source, `vfs::InodeSource` hands the loader the file itself, `handle_execve` reads the 256-byte
window and a script's prefix goes to the resolver, and an allocation the machine cannot serve is
`ENOMEM` (`VfsError::NoMemory`). Pin `t-exec-big` (5 claims: a 96 MiB padded `/bin/sh` copy loads and
answers its own exit code, a 96 MiB non-program is `ENOEXEC`, a 96 MiB script runs, a 96 MiB file's
refusal is not `ENOSPC`); host PASS, guest 5/5. Counterfactual: the whole-file read restored reddens
those three with `ENOMEM` 12, and with the errno lie restored, `ENOSPC` 28 - the report.

- **`execve` no longer places the image at all (2026-11-29, item 433).** Item 272 bounded the
  reading; on both machines the segments are VMAs over the file now and each page faults in
  on first touch, so the 296 MB shape above costs the stack and the relocation pages - the eager
  fill is gone for every file-backed image. The interpreter is not read whole either. Record:
  [`docs/uapi/05-work-list.md`](05-work-list.md) item 433, `docs/notes/05-memory-management.md`.

- **`FUTEX_LOCK_PI`/`UNLOCK_PI`/`TRYLOCK_PI` are served** (item 276, §6.157): the PI word names its owner's tid and honours `FUTEX_WAITERS`/`FUTEX_OWNER_DIED`, a dead owner's word is handed on, and `PTHREAD_PRIO_INHERIT` is no longer `ENOSYS` — which is what pulseaudio's assert was waiting for. Priority inheritance itself is still a named gap (kernel-internal ready bands).

- **`/sys/devices/system/cpu/{online,present,possible,offline}` are served** (item 277, §3.31): a Linux CPU list rendered from the scheduler's online mask on every read, and an empty `offline` — what crashpad reads before it can size its thread list. No `cpuN` directories or hotplug yet.

- **The clear-tid word is a fact about a thread, not about an address space** (2026-11-18, §4ac):
  `set_tid_address` (and `clone`'s `CLONE_CHILD_CLEARTID`) records "when *this* thread exits, store
  zero at *this* address and wake whoever sleeps there", and Linux keeps that address in
  `task_struct`. This kernel kept it on `Mm`, which the whole thread group shares, so the second
  `pthread_create` overwrote the first thread's address and the first thread out cleared the
  *second* thread's word - and the first thread's joiner slept for ever. Measured before the fix:
  two threads plus `pthread_join` never returns (`j3.c`, a static glibc program;
  the survivors park on `block_until_nanos` while the futex contract itself is correct). It is
  `Task::clear_tid` now, and every thread that named a word clears it, including the one that takes
  the last reference (that read had sat in `release_exited`'s `else` arm). Pin `t-thread-join`,
  which claims the narrower directly observable fact - each thread names its own word and
  `prctl(PR_GET_TID_ADDRESS)` answers for the calling thread, three threads answering three
  different addresses - because `std::thread::join` and musl's `pthread_join` both **passed on a
  kernel carrying the defect** and only static glibc's hangs: a pin that depends on which libc the
  payload links is a pin of the libc. Two claims redden on the pre-fix kernel
  (`disk-prefix.img`, `FAILED exit=1`) and all four pass on the fixed one.

- **A clear-tid word may name a lazily mapped file page** (2026-12-14, §3.126): the naming doors
  (`set_tid_address`, `clone`'s `CLONE_CHILD_CLEARTID`, `clone3`) bring the page in before the
  thread can exit, because the exit writer runs inside the scheduler's task-table borrow and must
  not read a file there. One divergence follows and is pinned (`t-clear-tid-lazy` section 2): a
  word named while its destination is not writable (a `PROT_NONE` reserve) and covered by a
  frame-backed mapping only afterwards is **not** cleared - the store is refused on the missing
  translation - so the word keeps the file's bytes; Linux would fault the page in and zero it.

- **A DRM lease's lessee id dies with the lease's descriptor.** `MODE_LIST_LESSES` reports only
  live leases: the master's book holds a **weak** handle to each lease, and an entry whose
  descriptor has closed - revocation or not - is pruned on the next insert or read. This makes a
  `MODE_CREATE_LEASE`/`close` loop reclaim its row, where the old strong table left every closed
  lease in `LIST_LESSES` (64 rounds answered 64, Linux answers 0), and a revoke of a closed id is
  now Linux's **`EINVAL`**. Pins: host `mpos_gpu::lease::tests::a_closed_lease_leaves_the_book`
  and `t-drm-lease`'s three new claims on both machines; the counterfactual reddens the list and
  revoke claims (`docs/notes/` §8.0.34).

- **A pty pair's number and memory die with its last descriptor.** The pair registry holds a
  **weak** handle per pair and prunes it on every lookup or listing, so `/proc/sys/kernel/pty/nr`
  falls back when the master closes (measured on Linux: `before=3 after_open=4 after_close=3`),
  where the old strong map kept every closed pair - and its 64 KiB output queue - for the rest of
  the boot (eight guest rounds: `before 12, after 20`). The virtual consoles are the exception,
  held strongly for the machine's life so a getty respawn finds the terminal it left, and
  `/dev/ptmx` reuses the lowest free number rather than spending a monotonic counter until
  `ENOSPC`. Pins: host `vfs::pty::tests::a_closed_pair_leaves_the_registry` and
  `a_virtual_console_outlives_its_opener`, plus `t-pty`'s `/proc/sys/kernel/pty/nr` claim on both
  machines (`docs/notes/` §8.0.35).

- **A route-netlink session and its port id die with the socket, and its receive queue is
  bounded.** Closing the last descriptor of a `socket(AF_NETLINK, SOCK_RAW, NETLINK_ROUTE)` frees
  the session row, so the same `nl_pid` binds again - a dead row used to answer `EADDRINUSE` for
  a socket nobody held. The session's answer queue is charged against the `SO_RCVBUF` Linux gives
  a fresh route socket (measured `212992`), each answer costing its payload plus a per-message
  allocation charge; a whole answer set that does not fit is dropped and the reader's next
  `recv` answers **`ENOBUFS`** once, then the messages already queued - what 250 unread
  `RTM_GETLINK` dumps measured on Linux (`recv[0]` `ENOBUFS`). Pins: host
  `uevent::tests::an_answer_queue_stops_at_its_byte_ceiling` and
  `a_flood_of_small_answers_stops_at_the_budget`, plus `t-rtnl-max`'s three claims on both
  machines (`docs/notes/` §8.0.36).

- **A socketpair's SCM_RIGHTS queue is charged against the receive budget.** Each queued
  handover costs a fixed message charge plus its descriptors against 212 992 bytes - a fresh
  socketpair's `SO_RCVBUF` on Linux, which measured 278 one-byte messages with one descriptor
  each before `EAGAIN`. A send past the budget answers **`EAGAIN`** (a blocking send parks until
  a read returns room). A data-less send is this kernel's recorded divergence from Linux, which
  accepts it and queues nothing, so it is charged the same way. Pins: host
  `vfs::pipe::tests::the_handover_queue_stops_at_its_receive_budget` and
  `a_data_less_handover_spends_the_same_budget`, plus `t-scm-max`'s six claims on both
  machines (`docs/notes/` §8.0.37).

- **A closed inotify instance gives its watches back to the system-wide allowance.** The global
  `REGISTRY` keeps each watch weakly, and the add path now sweeps the rows whose descriptor has
  closed before it reads `fs.inotify.max_user_watches`; without that sweep a program that filled
  the allowance on live targets and closed its descriptor made every later `inotify_add_watch` in
  the boot answer **`ENOSPC`**. Linux returns the charge in `inotify_release`: measured with the
  ceiling at 2 under a fresh real uid, one instance's two watches are served, a third add is
  `ENOSPC`, and after `close` a fresh instance's add is served (`watch-charge-reclaimed=true`).
  Pins: host `vfs::inotify::tests::the_add_path_retires_a_closed_instances_watch`, plus
  `t-inotify-limits`'s `dead 32, reclaimed true` claim on both machines (`docs/notes/` §8.0.38).

- **A user namespace is charged against a ceiling and takes no owner-table row.** Both doors that
  make one - `unshare(CLONE_NEWUSER)` and `clone(CLONE_NEWUSER)` - are bounded by
  `/proc/sys/user/max_user_namespaces` (default **1024** here, machine-wide and counting
  creations; Linux's file is per-real-uid and counts live namespaces), and the refusal is
  **`ENOSPC`**, the answer measured on Linux with the ceiling at 2 through both doors. The object
  is numbered by `mint()` rather than `mint_owned`: its owner is its parent field, which
  `Namespace::owner` answers for the `User` arm, so an owner-table row would never be read while
  its strong `Arc` outlived every namespace a chain replaced. Pins: two host `vfs::ns` tests and
  `t-userns-max`'s seven claims on both machines (`docs/notes/` §8.0.39).

- **A file-lock table at its ceiling answers `ENOLCK`, and an unlock always fits.** The one global
  lock table is bounded at 4 096 rows (`vfs::locks::MAX_LOCKS`); Linux's `RLIMIT_LOCKS` is
  documented but not enforced on a current host (measured: `{1, 1}` still served three
  `F_SETLK`s), so the machine-wide cap is a named divergence. A non-blocking request past it is
  **`ENOLCK`**, a blocking one is refused rather than parked on a release that cannot happen, and
  an unlock never adds a row, so a caller at the ceiling can free one and retry. Pins: host
  `a_full_table_refuses_a_lock_but_never_an_unlock`, plus `t-lock-max`'s `got 37, made 4096` /
  `freed true, again 0` on both machines (`docs/notes/` §8.0.40).

- **A closed DRM description gives its GEM handles and its 3D context back.** Linux's
  `drm_file_free` runs `drm_gem_release` for every handle the closing `struct drm_file` holds,
  and `virtio_gpu_driver_postclose` sends `CTX_DESTROY`; this card released neither on close.
  The handle half is the machine-killer: `RESOURCE_CREATE` allocates all of a resource's pages up
  front, the card has 64 slots, and a closed description's slot was never reused - so an
  open/create/close loop filled the table with guest frames and then answered **`ENOSPC`**
  (`made 64 of 96, last -28` without the fix) for the rest of the boot. The context half leaked a
  `CONTEXTS` row per description, and because an `ofd` is a reusable `Arc<File>` address, the next
  file at that block inherited the old id, its `created` flag (an explicit `CONTEXT_INIT` answered
  `EEXIST`) and its attached-resource list. `master_closed` now calls `release_handles` and
  `context_closed` after `release_framebuffers`; a context the device made is destroyed with
  `Job::ContextDestroy`. Pins: three host `contexts` tests, the test kernel's
  `drm.a_closed_description_leaves_no_context`, and `t-drm-close`'s 96 open/create/close rounds
  on both machines - every round served, every handle `1` (`docs/notes/` §8.0.41).

- **A namespace's owner row dies with the namespace.** The table behind `setns`'s capability
  question is keyed by the namespace's number, and its owner is the user namespace its maker
  stood in. Every mount, IPC, PID, UTS and time namespace used to leave its row - and a strong
  `Arc` to its owner - for the rest of the boot, so a loop of `unshare(CLONE_NEWNS)` grew the
  kernel by one entry per call. Each row now carries a type-erased `Weak` to the object and is
  swept before every mint and lookup, so the table is the **live** namespaces; the network
  namespace's stack has no object to watch, and its permanent row is bounded by
  `max_net_namespaces` (64). No new ceiling is exposed, because Linux counts live namespaces and
  a loop that replaces its old one is served there. Pins: host
  `a_dead_namespace_takes_its_owner_row_with_it` and the test kernel's
  `vfs.a_dropped_namespace_leaves_no_owner_row` (`docs/notes/` §8.0.42).

- **A cgroup namespace's number is minted, not looked up by its path.** The kind used to hold
  only its view-root, with the number cached per path in a global `BTreeMap` that nothing pruned:
  two `unshare(CLONE_NEWCGROUP)` calls from one group read one id (Linux mints a fresh
  `ns_common.inum` per call - measured, two unshares from one group read two numbers and a fork
  reads the second), and a make/move/unshare/remove loop added one path row per iteration for the
  rest of the boot. `CgroupNs { root, id }` is the object now: `fork`/`clone` share it, `unshare`
  and `clone(CLONE_NEWCGROUP)` mint a fresh one, `setns` joins the descriptor's, the machine's own
  is held in a static, and its owner row goes with it through the same weak handle. The path-keyed
  cache is deleted. Pins: host `two_cgroup_namespaces_from_one_group_are_two` and `t-ns-cgroup`'s
  "a second unshare from the same group is a second namespace" claim, the counterfactual restoring
  the path-keyed identity reddening exactly it (`docs/notes/` §8.0.43).

- **A key's quota comes back when the key is destroyed.** Every key is charged to the uid that
  allocated it (200 keys / 20 000 bytes unprivileged), and no door returned a charge: `INVALIDATE`
  cleared the payload and left the key in the table, and a process exit kept every ring and key.
  A key now remembers its allocation uid (a chown and an update do not move the charge - Linux's
  `key->user`), `INVALIDATE` removes it and refunds it synchronously, and a dying task/group frees
  the rings it held and everything only those rings could reach - a forked child's inherited
  session ring survives the parent's death. Linux measured: after invalidating a full 199-key
  quota the next add is served on the second 10 ms retry, and a dead process's `/proc/key-users`
  row is gone, so the next process of the uid has its whole quota. A merely unlinked key stays
  addressable by serial and charged until invalidated or its holder dies (the recorded
  divergence), which is how `t-keyctl` observes it. Pins: three host reclaim tests and `t-keyctl`'s
  "an exiting process returns its keys' quota to its uid", the counterfactual keeping the old
  lifetime reddening exactly it (`docs/notes/` §8.0.44).

- **A POSIX-AIO context dies with the process that made it.** The machine's AIO table is eight
  contexts wide, and only `io_destroy` ever removed a row, so a process could `io_setup` eight
  times and exit and every later `io_setup` on the machine answered `EAGAIN` for the rest of the
  boot. Linux frees the rings from `exit_aio` in `__mmput`, measured off the machine-wide
  `/proc/sys/fs/aio-nr` as returning to its baseline when the only holder exits *and* when it
  execs (`docs/notes/probes/probe_aio_context_lifetime.c`). A context now names its thread group,
  and both events - the group's last exit and `exec_replace` - drop that group's contexts. Pins:
  host `a_groups_contexts_go_with_the_group` and `t-aio`'s two claims (a child fills the eight and
  its exit gives the table back; a child fills them and execs this program's helper, which must
  fill them again); the counterfactuals redden the exit claim (`-1`) and, with only the exec hook
  removed, the exec claim alone (`256`) (`docs/notes/` §8.0.45).

- **The SysV message store has a machine ceiling.** A queue is bounded by `msg_qbytes` and a
  namespace by `MSGMNI`, both of which multiply by the IPC namespaces a boot can pin, and
  `qbytes` counts payload only - so a loop of zero-byte messages (each a record in the queue's
  `Vec`) or one queue per pinned namespace could grow the kernel heap until the allocator
  panicked, Linux's own numbers relying on its OOM killer instead. Every queued message now
  holds `len + 64` of a machine-wide 16 MiB budget, released by a receive, an `IPC_RMID` or a
  namespace's death; past it `msgsnd` answers `ENOMEM`, Linux's `load_msg` failure answer (a
  named divergence, because Linux's limits are per queue and per namespace). The audit also
  fixed `IPC_SET`'s guard: Linux's `capable(CAP_SYS_RESOURCE)` is a check against the **initial**
  user namespace, measured with a task holding `CapEff 000001ffffffffff` in a fresh namespace -
  refused with `EPERM` in both the initial IPC namespace and one it made itself - where this
  kernel had asked the caller's own. Pins: two host budget tests and `t-sysv-msg`'s root-raise,
  two user-namespace-refusal, ceiling (`2032 messages, errno 12`) and receive-returns-room
  claims; the counterfactuals stop at the queue's `qbytes` (`2176 messages, errno 11`) and
  serve both user-namespace raises (`docs/notes/` §8.0.46).

- **The live IPC-namespace set is capped.** An IPC namespace carries its own `MSGMNI` message
  queues, `SEMMNI` semaphore sets, `SHMMNI` segments and POSIX queue table, and a
  `/proc/self/ns/ipc` descriptor keeps one alive after its maker leaves it - so the number of
  live namespaces is a store, and `fs.file-max`'s 65 536 descriptions multiplied every table.
  `IPC_NAMESPACE_MAX` is 64 live objects now (machine-wide rather than Linux's per-uid ucount;
  measured on a current host, 125 239 live namespaces were served and both `unshare` and
  `clone(CLONE_NEWIPC)` then answered `ENOSPC`, with a closed descriptor returning a place), a
  place is reserved before any namespace kind moves and returned by the object's last
  reference, and `/proc/sys/user/max_ipc_namespaces` reads and writes the ceiling. Pins: host
  `an_ipc_namespace_place_comes_back_with_its_object` and `t-ns-ipc`'s live-ceiling,
  clone-refusal and close-returns-a-place claims; the counterfactuals skip the door reservation
  (`1019 held, errno 24`) and keep the place on drop (`60 held, errno 28`) (`docs/notes/`
  §8.0.47).

- **The mount store is bounded on the machine, not per namespace.** `fs.mount-max` bounds one
  namespace's table and a namespace copy carries every record (each with a `source` string, and a
  `/proc/self/ns/mnt` descriptor keeps the table alive), so the per-namespace number multiplied.
  Every record is now charged `2 * size_of::<Mount>() + fstype.len() + source.len()` against a
  64 MiB machine budget - reserved by all four push sites and by `MountTable::copy_unowned` for
  the whole copied table under the source lock, returned by `Drop for Mount` - answering `ENOMEM`
  past it (Linux's `copy_mnt_ns` failure); the live mount-namespace set is 64 objects, machine-wide
  (`ENOSPC`, Linux's ucount answer measured as 125239 live on a current host with both doors
  refusing). The files are `/proc/sys/user/max_mnt_namespaces` (read/write),
  `/proc/sys/user/nr_mnt_namespaces` (read-only live count), `/proc/sys/fs/mount-max-bytes`
  (read/write, may only lower; above the built-in bound is `EINVAL`) and `/proc/sys/fs/mount-bytes`
  (read-only usage). Pins: two host budget tests, `t-mount-max`'s seven store claims and
  `t-ns-mnt`'s four live-ceiling claims; the counterfactuals redden exactly the `ENOMEM` claim and
  all four ceiling claims (`docs/notes/` §8.0.48).

- **A zombie's namespace files are gone, and its references with them.** Linux's
  `exit_task_namespaces` runs at the end of `do_exit`, so a zombie's nsproxy kinds do not
  resolve: measured on a current host (`probe_zombie_ns.c`), `/proc/<pid>/ns/{mnt,ipc,uts,net,
  cgroup,time,pid_for_children,time_for_children}` answer `ENOENT` while `ns/user` (held by the
  credentials) and the task's own `ns/pid` (held by the pid) still resolve; `mounts`/`mountinfo`
  answer `EINVAL`, and `cgroup`/`uid_map`/`status`/`timens_offsets` still read. This kernel now
  drops `fs_ns`, `ipc_ns` and `cgroup_ns` in `release_exited` (on the scheduler's deferred-drop
  queue, because a mount table's drop is filesystem code), and `ns_of` gates every entry but
  `user` and the own `pid` on the task being exited - so an un-waited unsharing child returns its
  live-ceiling place and its mount store at exit instead of at the reap. Pins: `t-ns-mnt`'s
  zombie section (live count back, store back exactly, the three ENOENT links, the two that
  resolve, the reap changing nothing); the counterfactuals redden exactly the two machine-visible
  claims and the ENOENT claim (`docs/notes/` §8.0.49). The follow-up that entry named - the two
  mount files describing the reader rather than the target - is closed by §8.0.51.

- **One pty write is one arrival.** `Tty::write_input` used to call `receive_byte` per byte, and
  each call woke the readers - so a reader on another core could wake between two bytes of one
  write and, with `VMIN=0`, take the prefix: the x86_64 gate caught `t-tty-vtime` reading
  `Ok(2)` of one three-byte write. Linux's `n_tty_receive_buf` holds the tty lock across a
  write; measured on a current host (`probe_pty_write_atomic.c`), 200 000 single three-byte
  writes read from another thread gave 0 short reads. This kernel now feeds the whole slice under
  one discipline pass, with one echo flush and one wake decision (a clock restart still only
  clones the waiter list, so poll/epoll subscribers stay subscribed), and `receive_byte` remains
  the interrupt-driven single-byte path. Pins: `t-tty-vtime`'s 20 000-write writer-thread/reader
  stress (`20000 reads, 0 short`); the counterfactual byte-at-a-time loop reads `25309 reads,
  14795 short` (`docs/notes/` §8.0.50).

- **`/proc/<pid>/mounts` and `mountinfo` describe the target.** Both files used to render the
  **reader's** mount table for every pid: a parent reading its child's file in another mount
  namespace saw its own mounts, and a zombie's file opened normally. Measured on a current host
  (`probe_target_mounts.c`, Linux 7.3.6): a child's own file names the tmpfs it mounted while the
  reader's does not; the child's root spells the mount points (after `chroot("/tmp")` the same
  file is 183 bytes instead of 2734, one line at `/mp_target_mounts_…`, the mounts outside the
  root hidden, and mountinfo keeps a `parent` id the reader cannot resolve); a zombie's open
  answers `EINVAL`; a reaped number `ENOENT`. This kernel resolves the target through
  `sched::mount_subject` (the task's table and root inode; `EINVAL` for a zombie, `ENOENT` for an
  empty slot), spells the mount points relative to that root, hides the mounts outside it, and
  captures the body at **open** - where Linux's `EINVAL` lives and where a recycled slot number
  can no longer be re-resolved. The body is rendered through the fallible `Body` and a
  `LargeGenerator`, so a mount table a program filled answers `ENOMEM` rather than reaching the
  allocator. Pins: two host renderer tests and `t-ns-mnt`'s target claims (live target, chrooted
  spelling, zombie `EINVAL`, reaped `ENOENT`); the counterfactual rendering the reader's table
  reddens exactly the three distinguishing claims. Named divergences: the body is frozen at open
  (Linux re-renders a pinned namespace per read), and a root the tree walk cannot name falls back
  to the namespace-absolute spelling (`docs/notes/` §8.0.51).

- **A unix socket's registry row is reused, and its inode number is not.** The AF_UNIX registry
  numbered each socket `len + 1` and pushed a row; `Drop` set the row to `None` and never removed
  it, so an unprivileged `socket`/`close` loop spent one `Slot` per round for the life of the boot
  (the allocator's failure ends the machine), and the slot id doubled as the socket's visible
  inode number (`0x7100_0000 + id`). Measured on a current host (`probe_unix_sock_reuse.c`, Linux
  7.3.6): create/close rounds read inode numbers `257804, 257805, 257806`, and a hole case
  `257807, 257808 -> 257809` - the number is spent, the socket freed. This kernel reuses the
  lowest free row, truncates trailing rows on close, and takes the inode number from a separate
  monotonic counter; `accept` holds the listener's file across its id lookup. Pins: the test
  kernel's `net.a_closed_unix_socket_leaves_no_registry_row` (row reuse; 64 rounds leave the table
  the size they found it) and `t-unix-rustix`'s `a new socket has a new inode number`; the
  counterfactuals redden exactly each half (`ids went 1 then 2`; `1895825410 then 1895825410`).
  Named residual: the table's capacity keeps the boot's high-water mark
  (`docs/notes/` §8.0.52).

- **A removed semaphore set takes its `SEM_UNDO` records with it, and the
  machine's undo store has a ceiling.** `IPC_RMID` removes a set at once and
  returns its `SEMMNS` allowance, but every undo record naming it kept an `Arc`
  to the object - and its `values` array - until the process exited, so a
  `semget`/`semop(SEM_UNDO)`/`IPC_RMID` loop grew the heap without bound, and
  the per-namespace allowance times 64 live IPC namespaces times `MAX_TASKS`
  processes admitted ~1 B records with no machine budget. Measured on a current
  host (`probe_sem_undo_rmid.c`, Linux 7.3.6): `SEM_INFO`'s `semusz` counts the
  undo structures and returns to its baseline at `IPC_RMID` (`1 -> 2 -> 1`, and
  three create/record/remove rounds still `1`), where Linux's `freeary` frees
  the `semadj`. This kernel now registers each recording list weakly on its set
  and purges the set's records at `remove`/`forget` (a `REMOVALS` epoch sweeps a
  record that lands after the purge), and charges every record against a 16 MiB
  machine-wide `MACHINE_UNDO_BYTES` (48 B per record, its `Vec` slack included)
  - `UndoCharge` reserves the call's array before any counter is written, a
  refusal answers `ENOMEM` (Linux's `get_sem_undo_list` answer) with nothing
  applied, and the charge follows the records through `take`, `apply_undo`,
  `unshare(CLONE_SYSVSEM)`'s move and `Drop`. Pins: four host tests and
  `t-sysv-sem`'s `a live set's undo records are counted` / `removing the set
  returns its records` / `three create/record/remove rounds leave the count
  where they found it`; the counterfactuals redden exactly the two removal
  claims (`build/counter/sem-purge-serial.log`) and the two budget claims
  (`build/counter/sem-budget-host.log`). Named divergences: Linux has no
  machine-wide undo ceiling (the OOM killer is its answer), and `record`'s fold
  search is linear in the list, capped by the budget at 349 525 records
  (`docs/notes/` §8.0.53).

- **A placement is one step, and a page another core populated is served.**
  `mmap`'s non-fixed address was chosen by reading a **per-task** cursor,
  walking the VMA table and writing the cursor back — three steps two cores (or
  two threads, whose `clone`-copied cursors never sync) could interleave, and
  the same free run was handed to two thread stacks; the second stack's TLS
  block then sat inside the first's guard page. Separately, two cores faulting
  one anonymous page each claimed a frame, one installed it, and the loser's
  `try_map` answered `PageTaken` — which `populate_in` turned into `SIGSEGV`
  although the page was present. Measured on the four-core run machine with the
  rayon pool probe and the guest's own `rustup-init` (the reported crash before,
  zero faults after): the placement is now `sched::take_mmap_range`, moving the
  **group's** cursor in the borrow that reads it (a loser recomputes below the
  winner), used by `mmap`, `shmat` and `mremap`; a taken page is a satisfied
  fault. Pins: `t-mmap-parallel` (1024 placements from eight threads pairwise
  disjoint and each keeps its byte; one page faulted by eight threads at a
  barrier is served to all; a quiet placement still lands). Counterfactuals
  redden exactly the overlap/own-byte claims
  (`build/counter/mmap-place-counter.log`) and the two-thread `error 6` refusal
  with the page present (`build/counter/mmap-populate-counter.log`). Named
  residual: a concurrent `MAP_FIXED`/`munmap` can still land between the door's
  reservation and the VMA insert — that needs a per-mm mmap lock
  (`docs/notes/` §8.0.54).

- **The socket rings are a machine-wide budget, and a full one is `ENOBUFS`.**
  A socket's receive and send rings are built when the socket is made (TCP
  64 KiB + 16 KiB; UDP up to 64 KiB + 64 KiB), where Linux sets the buffer
  *limits* and charges memory as data arrives — measured on a current host,
  4 096 idle TCP sockets leave `/proc/net/sockstat`'s `mem` unchanged
  (`probe_tcp_sock_mem.c`). The descriptor ceiling (65 536) times those rings
  is ~5 GiB: a `socket()` loop on the run machine's own 2 GiB stopped the
  machine silently between 13 000 and 14 000 sockets. This kernel now charges
  every ring against one 256 MiB `MACHINE_SOCKET_BYTES` budget (each socket's
  own capacities plus a record cost), refunds it at every removal door
  (`drop_tcp`/`drop_udp`/`drop_raw`) and when a namespace dies, and answers
  `ENOBUFS` — Linux's `sk_alloc` answer — when the next ring does not fit.
  Pins: `t-socket-buffers` (a stream loop stops at 3 266, a datagram loop at
  2 014, both on the budget rather than the descriptor table, and closing them
  serves a new socket); the raw loop reads `stopped at 3266 … done 3266`
  against the saved silent stop (`build/counter/socket-growth-before.log`).
  Named divergences: Linux has no such ceiling (the OOM killer is its answer),
  and 256 MiB serves ~3 300 default TCP sockets against 65 536 descriptors; a
  lazy ring would raise the count without raising the budget
  (`docs/notes/` §8.0.55).

- **A placement and its description are one step.** `mmap`'s address choice
  (`take_mmap_range`) and the VMA table's description were two operations, so a
  concurrent `MAP_FIXED` could take the reserved run in between and the plain
  insert - which has `MAP_FIXED`'s take-the-range semantics - then overwrote
  it: the caller answered `0` by the fixed call lost the mapping it made. A
  per-address-space placement lock (`Mm::placement`, Linux's `mmap_lock`'s
  write half) is held by every door that rewrites the table - `mmap` in all its
  forms, `munmap`, `mprotect`, `mremap`, `brk`, `madvise`, `mseal` - through
  `sched::with_placement`. Pin: the new `t-mmap-fixed-race` (a 128 MiB arena
  released and handed out slot by slot; a forked child writes each slot the
  plain call took, which must fault because the fixed mapping survives).
  Counterfactual (with_placement a no-op): 192 of 447 plain-taken slots came
  back writable (`build/counter/mmap-placement-counter.log`); with the lock, 0
  of 53. Named residual: the exec loader's own mapping calls and `fork`'s table
  copy do not take it yet, and the lock serializes a whole process's
  placements where Linux also has a read mode (`docs/notes/` §8.0.56).

- **The two address-space copies need no placement lock.** `fork` copies the
  parent's VMA table with `Mm::vma_snapshot`, cloned under the same borrow every
  placement's `VmaTable::insert` takes: a concurrent placement is ordered
  before (and copied) or after (the child's legal state), and the cursor read
  beside it is under the task table either way. The `exec` loader maps into a
  private `AddressSpace` and installs the new `Mm` only after
  `end_group_siblings` (Linux's `de_thread` before `exec_mmap`), so no sibling
  can name the new space while it is built - and a lock there would be held
  across the loader's block-device parks. Measured on a current host
  (`probe_fork_mmap_race.c`, Linux 7.3.6): `fork: 64 children, 64 consistent`,
  `exec: new image consistent, mapping served`. The guest pin attempted for the
  sweep instead found two separate defects, named for their own rounds: a
  `fork` answer converted twice - the scheduler door answered the child's
  number and the syscall door read that number as a slot, so `waitpid` for the
  answer resolved a stranger and was `ECHILD` - and an `exec` beside a placing
  sibling hanging past 300 s (`build/counter/fork-mmap-race-diagnostic.log`;
  `docs/notes/` §8.0.57, §8.0.58).

- **`fork`'s answer is converted once.** `crate::sched::fork`/`vfork`/`clone`
  answer the child's number in the caller's namespace (`number_answer`), and
  `handle_fork`/`handle_clone_impl`/`handle_clone3` converted it again with
  `pid_answer(TaskId(child))` - the number read as a slot. Inside a pid
  namespace a live task at that slot turned the answer into *its* number:
  measured in the one-test boot as `round 6: fork=6 waitpid=-1 errno=10`,
  where the child's number was 14 and `waitpid(6)` named a shell child's slot.
  The three doors now return the scheduler's answer unchanged. The record
  halves: `number_answer` falls back to `Retired::numbers` when the live
  lookup has nothing to ask, and a wait selector resolves a number whose slot
  the table has let go from the record. Pin: the new `t-fork-answer` (300
  rounds as pid 1 of a fresh namespace - the caller's own slot is in the
  number range, so the collision round is reached every run - plus a child
  that ended before the wait, `11 of 11`). Counterfactuals: the double
  conversion restored reddens the loop `1 bad`; the wait answering `&[]`
  instead of the record's numbers reddens `7 of 11` and `36 bad`
  (`docs/notes/` §8.0.58).

- **An `exec`'s `de_thread` must wait for a sibling to leave its core.** `exec_replace` marked the
  group's other threads `exited` and retired them, then dropped the old `AddressSpace` and frames
  **in the same table-lock hold**: on one core the placer could never run concurrently and every
  variant passed, but on a 4-core boot a sibling kept executing its `mmap` on the page tables the
  exec had just freed - the new image never ran, and instrumenting the path put the stop at a
  different site each run (`load_user`, `write_arg_block`, the syscall gate's return). The fix is
  two phases: mark under the table lock, park outside it until no marked sibling is in
  `currents`/`switching_from` (re-scanning for a thread made in the window), then tear down; and
  `release_exited` skips a task still on a core. Pin: the new `t-exec-de-thread` - 12 rounds, each
  image spawning a `MAP_SHARED` placer and execing itself with the next round on the argv, the
  final image's `/proc/self/maps` a partition and a private mapping served (`11 lines`, `exit=0`).
  Counterfactuals on the 4-core one-test boot: without the wait the pin hung 2/2 and the scratch
  probe 4/4; with the wait but without the releaser's skip, 2/2 green (the wait is the
  load-bearing half the pin measures). Named residual: a running sibling can still enter syscalls,
  another `execve` included, until its next tick (`docs/notes/` §8.0.59).

- **A DRM lease's object list is read as a caller's array, not dereferenced.** `MODE_CREATE_LEASE`
  copies the object list with `memdup_array_user` on Linux, so a pointer the caller cannot read
  answers `EFAULT` before any object is judged. This kernel read through the caller's pointer with
  `from_raw_parts` after only the count/flags checks — a ring-0 page fault on a user address that
  took the whole machine down on one (`KERNEL PANIC: #PF at 0x1000`, `build/counter-rtn25-serial.log`) —
  and its own doc comment claimed the `user_array` guard the body never had. The guard now lands
  before the read (`user_array(objects_ptr, count, 4, false)`), answering `EFAULT` as Linux does,
  with the per-object `EINVAL` checks after it; the 16-object `E2BIG` is this machine's named
  divergence (Linux has no ceiling, but this card holds four KMS objects, so no served request
  reaches it). Pin: `t-drm-lease`'s `an unreadable object list is EFAULT` on both machines, the
  claim being that the machine stays up and answers `EFAULT` (`docs/notes/` §8.0.60).

- **A receive's output slots are judged, and the ones Linux does not fault on are not faulted
  on.** `recvfrom`'s `src_addr`/`src_addrlen` and `recvmsg`'s `msg_name`, the `msghdr`
  write-back (`msg_flags`, `msg_namelen`, `msg_controllen`) and the control buffer are caller
  memory; this kernel stored into six doors' worth of them with no `buffer_ok`, so an unmapped
  slot was a ring-0 page fault that ended the machine (`KERNEL PANIC: #PF … CAUSED_BY_WRITE`,
  `build/counter-r26-*.log`). Linux's answers, measured on a current host
  (`docs/notes/probes/probe_netlink_output_slots.c`, `probe_netlink_control_room.c`): an
  unwritable `src_addr`/`src_addrlen`/`msg_name` and an `msghdr` in a read-only page are each
  `EFAULT` **with the message consumed**, so the slots are judged after the take; the **length
  word is written first**, so an unwritable `src_addrlen` leaves the name buffer untouched; a
  null `src_addr` touches **neither** slot while `src_addr` with a null length is `EFAULT`; zero
  bytes offered copies no name and answers, over an unmapped pointer included; and the name is
  copied over the **room offered**, not the whole struct. The control buffer is the one that
  does not fault: an unmapped or read-only pointer is **delivered** with `msg_controllen` 0 and
  no flag, and a short room is delivered with `MSG_CTRUNC` — below 16 bytes nothing is written,
  16 to 27 a record truncated to the room with `cmsg_len` the count written, from 28 the whole
  record — where this kernel answered `EMSGSIZE` and dropped the event, an answer Linux never
  gives on this door. Pins: `t-netlink` (eleven claims), `t-uevent-doors` (six) and
  `t-unix-dgram` (two); the read-only-`msghdr` rows ride the raw `SYS_recvmsg` because musl's
  wrapper writes the caller's `msghdr` itself (`docs/notes/` §8.0.61).
