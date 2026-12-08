# misc

**Home:** `src/{rand,uevent,uaccess,kernel_services}.rs` · **Owns:** the kernel's odd corners: entropy, kobject events, user-memory access, and the service table the machine layer calls back into

## What it owns

This page collects four small kernel-wide concerns that each earn a file at the crate root rather than a module directory. They share a shape rather than a subject: each is a service the rest of the kernel calls by name, each sits at a …

### Entropy (`src/rand.rs`)

The kernel's random source, and the reason it exists is concrete: `/dev/urandom` is the only entropy source a busybox userland has - its TLS implementation reads that one file and nothing else, not even `getrandom(2)` - so a kernel with no …

### kobject events (`src/uevent.rs`)

The device-event bus: Linux narrates its device tree over `NETLINK_KOBJECT_UEVENT`, and every piece of userland that has to *find* a device listens there - udev, mdev's hotplug mode, and mkinitfs's `nlplug-findfs`, which is what decides …

### User-memory validation (`src/uaccess.rs`)

The userland-boundary primitives: validate a caller's pointer, and turn a filesystem error into the errno a caller reads. `MAX_IO` bounds a single read or write, `buffer_ok` is the length-and-access check, `user_accessible` is its …

_Anchors:_
- `docs/ARCHITECTURE.md` §11.1.5 (V-9) records. `syscall` re-exports them so the paths its handlers

### The kernel service table (`src/kernel_services.rs`)

`arch/**` has to ask the kernel whether a faulting page is one to populate, where a `svc` goes, and what a line of console input means, and it asks through `hal::kernel::Kernel` - a trait the *kernel* crate implements - so the machine …

## Key files

## Contracts

**Entropy:** `init`, `fill(&mut [u8])`, `reseed`, `set_device_entropy(fn() -> Option<[u8; 32]>)`; the one stream is shared by `getrandom(2)` and `/dev/urandom`, which is the invariant a caller relies on. `fingerprint()` is test-only and …

_Anchors:_
- The edges - who may call these modules and whom they may call - are `docs/ARCHITECTURE.md` §2/§3.

## What userspace sees

- `src/rand.rs`: the `'R'` ioctl row in `docs/uapi/` - `RNDGETENTCNT`, the `RNDADDENTROPY` credit, and `RNDRESEEDCRNG` (a real re-key) served; `RNDZAPENTCNT`/`RNDCLEARPOOL` refused `EOPNOTSUPP`; `FIONREAD` answering `EINVAL` as Linux does. …

_Anchors:_
- The `RNDRESEEDCRNG` provenance and the `FIONREAD` divergence are docs/uapi/ §5.1; the
- `PROT_READ`-destination `EFAULT` case is §5.2.

## Pins

`src/uaccess.rs` has no `#[cfg(test)]` module of its own (grep), and `src/kernel_services.rs` has none; `uaccess` is pinned through its callers and `kernel_services` is compiled into every boot, so a wrong body is a boot failure on a …

## Evidence and open work

The measurements and the lessons behind each corner are in `docs/notes/`: the entropy device injection and the machine-seam rule in §14.2/§14.3, the aarch64 virtio-disk `DEVPATH` defect that `VIRTIO_BLK_DEVPATH` fixes in §15.10, and the …

