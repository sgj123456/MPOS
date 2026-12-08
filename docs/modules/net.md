# net

**Home:** `src/net/` · **Owns:** smoltcp driven by the machine's adapter, the socket registry that gives every userspace socket a stable handle the fd table can name, and the families that run without an IP stack (`AF_UNIX`, `AF_PACKET`, `AF_NETLINK`, `AF_VSOCK`)

## What it owns

The protocol machinery — IPv4, ICMP, ARP, TCP and its retransmission and window logic, UDP — is smoltcp's and not this module's. What `net` adds is the two seams around it. The first is `NicDevice`, a `smoltcp::phy::Device` that moves …

## Key files

## Contracts

The bring-up pair is `init(dev: Arc<dyn NetDevice>)` — which builds both fabrics and stamps the static configuration — and `spawn_service()`, which starts one permanent background task that polls once a tick; both are called from …

_Anchors:_
- `syscall` (the design rule recorded in `docs/ARCHITECTURE.md` §3). Non-syscall

## What userspace sees

The rows this module owns are in `docs/uapi/`: the `socket`/`bind`/`connect`/ `listen`/`accept`/`send*`/`recv*`/`getsock{name,opt}` family in §1, the `SIOC*` (`0x89xx`) interface-ioctl row that routes through `fs/ioctl.rs`, and the …

## Pins

`src/net/` has **no host tests**, and that is a documented property rather than an omission: `src/lib.rs` gates `pub mod net;` on `target_os = "none"`, so a `#[cfg(test)]` module inside it would never run — the reason `net/socket.rs` ends …

## Evidence and open work

The reasoning and measurements behind each landing are `docs/notes/` §4.1 (`AF_UNIX`), §4.2 (ICMP and `IP_RECVTTL`), §4.4 (the netlink write side), §4.5 (`AF_PACKET`, still partial) and §10.1 (network latency); the aarch64 stack flip and …

