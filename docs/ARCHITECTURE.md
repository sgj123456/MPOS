# MPOS Architecture

How the pieces fit together, which way the arrows point, and where they currently
point the wrong way.

This file is descriptive, not aspirational: every edge in §2 and §6 was read out of
the source (`crate::` references, `use` statements and module declarations), not
drawn from intent. Where the code and the intended layering disagree, §8 says so and
`docs/notes/` (Phase 11) carries the remediation plan.

- [1. The repository as crates](#1-the-repository-as-crates)
- [2. The kernel module graph](#2-the-kernel-module-graph)
- [3. What each layer owns](#3-what-each-layer-owns)
- [4. Boot and handoff](#4-boot-and-handoff)
- [5. The syscall path](#5-the-syscall-path)
- [6. Measured edges and cycles](#6-measured-edges-and-cycles)
- [7. Concurrency model (the SMP model, in three layers)](#7-concurrency-model-the-smp-model-in-three-layers)
- [8. Target gating and host testability](#8-target-gating-and-host-testability)
- [9. Known layering violations](#9-known-layering-violations)

---

## 1. The repository as crates

One Cargo workspace, five program members, a group of pure leaf crates under
`crates/`, plus one separate workspace. `default-members = ["."]`
in the root `Cargo.toml` means plain `cargo build` / `cargo test` / `cargo clippy` still
mean "the kernel", exactly as the old shell scripts assumed.

```mermaid
flowchart TB
    subgraph Host["Host-only tooling"]
        XTASK["mpos-xtask<br/>(xtask/)<br/>x86_64-unknown-linux-gnu"]
        FUZZ["mpos-fuzz<br/>(fuzz/)<br/>separate workspace"]
    end

    subgraph Loader["UEFI loader"]
        BOOT["mpos-boot<br/>(boot/)<br/>x86_64-unknown-uefi"]
    end

    subgraph Kernel["Kernel"]
        K["mpos<br/>(src/lib.rs + src/main.rs)<br/>x86_64-unknown-none<br/>host build for unit tests"]
    end

    subgraph Leaf["Pure leaf crates (crates/) — downward-only, cannot name the kernel"]
        ERR["mpos-err"]
        ABI["mpos-abi<br/>(clone flags, umask, rlimit)"]
        DATE["mpos-date"]
        BINFMT["mpos-binfmt"]
        CRED["mpos-cred"]
        UTS["mpos-uts"]
        SECCOMP["mpos-seccomp"]
        PCI["mpos-pci"]
        TERM["mpos-term"]
        AHCI["mpos-ahci"]
        GPU["mpos-gpu"]
        EVDEV["mpos-evdev"]
        UINPUT["mpos-uinput"]
        BLK["mpos-blk"]
        LINK["mpos-link<br/>(sockaddr_ll, Ethernet header, frame ring)"]
    end

    K --> ERR & ABI & DATE & BINFMT & CRED & UTS & SECCOMP & PCI & TERM & AHCI & GPU & EVDEV & UINPUT & BLK & LINK
    ABI --> ERR

    subgraph Userland["User programs"]
        U["mpos-user<br/>(user/)<br/>x86_64-unknown-linux-musl"]
        UT["mpos-user-tests<br/>(user/tests/)<br/>x86_64-unknown-linux-musl"]
        UA["mpos-user-abi<br/>(user/abitest/)<br/>x86_64-unknown-none, no_std"]
    end

    XTASK -->|"cargo build/run"| K
    XTASK -->|"cargo build"| BOOT
    XTASK -->|"cargo build"| U
    XTASK -->|"cargo build"| UT
    XTASK -->|"cargo build"| UA
    XTASK -->|"packs"| TAR["initramfs.tar"]
    XTASK -->|"assembles"| IMG["build/mpos-uefi-x86_64.img"]
    XTASK -->|"reads"| CFG["assets/configs/*.toml<br/>assets/rootfs/ · assets/initramfs/"]
    FUZZ -->|"host build of the lib"| K
    BOOT -->|"inflates the kernel it carries<br/>+ reads initramfs.tar, mpos.cmdline"| IMG
    K -->|"ELF loader, PT_INTERP-free<br/>static ET_EXEC"| U
    K -->|"_start(handoff: *const Handoff)"| BOOT

    UA -.->|"#[path] include of<br/>src/syscall/linux/nr.rs"| K
```

Two notes on the graph, then the leaf crates.

**`mpos-boot` does not depend on `mpos`.** They are separate compilations that agree on a
hand-written ABI: a `#[repr(C)]` record in `RDI` at `_start`, with its magic number and the
boot-stack canary. The record itself is one definition — the `mpos-bootinfo` leaf, which both
`mpos-boot` and the kernel depend on — so its layout is written once and checked by
`HANDOFF_MAGIC`. There is still no crate between the two *binaries* (the loader cannot link the
`no_std` kernel, built for a different target), and the canary in `crates/bootinfo` is spelled
on both sides; the record is not.

**`mpos-user-abi` reaches into kernel source.** Each test program does
`#[path = "../../../lib/lin.rs"]`, and `lin.rs` in turn does
`#[path = "../../../src/syscall/linux/nr.rs"]`. This is the one intentional source-level edge
from userland into the kernel, and it exists for one reason: kernel and tests cannot
disagree about a syscall number without one of them failing to build.

**The fuzz crate is its own workspace.** `fuzz/Cargo.toml` declares `[workspace]` so that
`cargo fuzz` can pick `x86_64-unknown-linux-gnu` over the root `.cargo/config.toml`'s
bare-metal default. It depends on `mpos` with `default-features = false`, i.e. it fuzzes
exactly the part of the kernel that `src/lib.rs` leaves ungated.

**The pure leaves are their own crates under `crates/`.** Each depends on
nothing in the kernel (only `core`/`alloc`, and `critical-section` for
`pci`/`uts`/`term`/`gpu`/`blk`; `mpos-uinput` depends on `mpos-evdev` for one constant), and
`src/lib.rs` re-exports them under their old names (`pub use mpos_err as err;`), so no call site
moved. The boundary buys enforcement, not tidiness: a leaf physically cannot write
`crate::sched::…`, so the downward-only rule §9 keeps re-auditing is a compile error rather than a
convention. The first seven (`err`, `date`, `binfmt`, `cred`, `uts`, `seccomp`, `pci`) already sat
*outside* the module graph's one strongly-connected component (§6); the rest were chosen for the
same reason plus placement — `term` (the terminal emulator: a cell grid is not a filesystem fact,
V-4), `ahci` (the port decode: arithmetic read only by machine code), `gpu` (the wire ABI, DRM
blobs, cursor blend, sync-object state machine) and the input policy pair `evdev`/`uinput` (which
of a device's readers sees which record, and the request vocabulary a program declares a device
with). `mpos-gpu` was *inside* the component by a single edge — `sync.rs` woke a parked waiter via
`sched::wake` — and the split forced that seam into a parameter (`gpu::sync::Waker`, injected by
`drivers/drm` and a recording test), which made the wake host-testable for the first time. `blk`
removed `src/blk`'s one upward-ish reference: `part.rs` sized its transfer buffer from
`mm::PAGE_SIZE`, so the bound now lives with the trait that states it (`mpos_blk::PAGE_SIZE`).
`link` was the first extracted for a *negative* reason: `AF_PACKET`'s `sockaddr_ll` decode, the
Ethernet header and the packet socket's frame ring sat in `src/net/packet.rs`, welded to the NIC
seam and so `target_os = "none"` — no host test and no `fuzz/` target could reach them. Below the
gate they gain both, and the boundary keeps them from reaching back up (`docs/notes/` §4.5,
`docs/uapi/` §5.4). Anything still inside the component stays in `mpos` until Phase 11 breaks the
cycles; `fuzz/` may later depend on these crates directly instead of through `mpos`.

---

## 2. The kernel module graph

The picture below is the **intended** shape: a strict one-way stack, with devices, PCI, the
RNG, uevents and the block layer as services that anyone may call. Every arrow is a real
`crate::` reference in the source.

```mermaid
flowchart TB
    MAIN["main.rs<br/>boot entry · milestone checks · panic handler"]

    subgraph L4["Entry / ABI"]
        SYSCALL["syscall<br/>dispatch · abi · fs · proc · posix · nr"]
    end

    subgraph L3["File and process context"]
        VFS["vfs<br/>inode · mount · ramfs · ext4 · procfs · sysfs · devfs<br/>pipe · epoll · timerfd · inotify · pty"]
        SCHED["sched<br/>policy · runtime · signal · futex"]
    end

    subgraph L2["Memory"]
        MM["mm<br/>pframe (buddy) · heap (slab) · vm · elf"]
    end

    subgraph L1["Machine abstraction"]
        ARCH["arch/x86_64<br/>gdt · idt · paging · context · timer · syscall gate · signal frame"]
        HAL["hal — the capability traits<br/>Clock · WallClock · Cpu · Current,<br/>and the forwards above them"]
        CONSOLE["console<br/>framebuffer + serial + virtual consoles"]
    end

    subgraph Services["Services (callable from anywhere)"]
        DRIVERS["drivers<br/>pci · virtio · drm · video · evdev/uinput · serial · rtc"]
        NET["net<br/>smoltcp · socket · unix · rtnl · vsock"]
        BLK["blk — mpos-blk crate<br/>BlockDev · GPT/MBR"]
        PCI["pci — mpos-pci crate<br/>device model · Linux spellings"]
        RAND["rand<br/>ChaCha20"]
        UEVENT["uevent<br/>kobject events over netlink"]
        BOOTMOD["boot<br/>handoff record"]
        BINFMT["logging · sync · uaccess · evdev · uinput<br/>(the `crates/` leaves are their own crates — §1)"]
    end

    MAIN --> SYSCALL
    MAIN --> SCHED
    MAIN --> VFS
    MAIN --> MM
    MAIN --> ARCH
    MAIN --> DRIVERS
    MAIN --> NET
    MAIN --> CONSOLE

    SYSCALL --> VFS
    SYSCALL --> SCHED
    SYSCALL --> MM
    SYSCALL --> DRIVERS
    SYSCALL --> NET

    VFS --> SCHED
    VFS --> MM
    VFS --> BLK
    VFS --> PCI

    SCHED --> MM
    SCHED --> ARCH
    SCHED --> BINFMT

    MM --> BOOTMOD
    ARCH --> MM
    ARCH --> HAL
    CONSOLE --> ARCH

    DRIVERS --> MM
    DRIVERS --> PCI
    DRIVERS --> SCHED
    NET --> DRIVERS
    NET --> SCHED
    NET --> UEVENT
    UEVENT --> BLK
    UEVENT --> NET
    RAND --> ARCH
```

Read it as "may call", not "calls on every path": `net` names `sched` because blocking
socket calls park in the scheduler, and `drivers` names `sched` because a driver's service
task is a scheduler task.

**`hal` is the machine seam.** `arch/src/hal/mod.rs` declares the capability traits every machine
implements (`Clock`, `WallClock`, `Cpu`, `Interrupts`, `Paging`, `Contexts`, the last three with
associated types), an `Entropy` concern for the machine's seed sources, the platform tag `Current`,
and *optional capability* traits (`Msi`, `FpuTrap`, `SignalFrame`) for what one machine does and
another has no hardware for — message-signalled delivery, the x87 lazy-FPU `#NM` trap protocol,
segment selectors. Each `arch/src/arch/<arch>/mod.rs` implements the six baseline concerns *for*
`Current` and only the capabilities its hardware has, so `arch → hal` is the only arrow between them
and everything above calls `crate::hal`'s forwards rather than naming `arch`; `arch/src/arch/mod.rs`
is a facade of four items with `pub(crate)` submodules. An absent capability is *absent* (the
aarch64 `Current` is not an `Msi`/`FpuTrap`; it is a `SignalFrame` since §13.2's Stage 3b, with its
own `rt_sigframe`), not a method that fakes an answer. Which capabilities a
build has is a `mpos_*` flag declared per target in `.cargo/config.toml` (beside each machine's
linker script, listed for `check-cfg` in `Cargo.toml`), so the forwards' `#[cfg]` gates name the
capability and never the architecture — `arch/src/hal/mod.rs` contains no machine name at all
(`docs/notes/` §13.1). The register ABI — the `syscall` gate, the trap frame, `user_regs_struct` —
is per-arch *by definition* and stays in `arch/`; a neutral wrapper would be the private dialect
rule 3 forbids, so a port writes `arch/<arch>/` and edits no shared file (`docs/notes/` §9.1).

**Honest caveat:** several boxes above are *not* one-way in the code. §6 lists the measured
differences — in particular `drivers → syscall`, `sched → vfs`/`net`/`drivers`,
`console → vfs` and the whole `vfs ↔ sched ↔ syscall ↔ net` cluster. Those are real edges
today; §9 explains what they are.

The leaf crates of §1 are deliberately *not* drawn into this graph's SCC: they are the
parts already outside it. `err`, `date`, `binfmt`, `cred`, `uts`, `seccomp`, `pci` and `blk`
depend only downward (on `core`/`alloc`, and `critical-section` for `pci`/`uts`/`blk`), so the
"may call" arrows into them are all that exist and none point back. Splitting them out changed
no edge in this picture — it made them un-buildable-in-reverse by the compiler. `drivers → pci`
and `drivers`/`uevent`/`vfs → blk` remain (the driver finds devices, the crate describes them);
they are cross-crate edges.

---

## 3. What each layer owns

| Layer | Module | Owns | Must not |
|---|---|---|---|
| Entry | `src/main.rs` | The one architecture-independent entry (`_start`, which takes the loader's record in the platform's first argument register and hands the machine its callbacks) and the one panic handler (the machine's wire, the machine's context dump, stop). Established a machine by `mpos_arch::arch::boot` on x86_64 and aarch64 alike | Contain reusable logic — everything reusable lives in the lib so the host can test it. Name no machine: the bring-up is `arch`'s, so nothing here is `#[cfg]`-ed |
| Board | `src/board/` | The boot, with no architecture in it: one `start` and one flow (`flow.rs` — console service, device step, the kernel's own boot: bootstrap ramfs, archive, display's task, wire, stack, seed, pid-1 handoff), the ordered steps (`steps.rs`), the banner and panic walk (`report.rs`), and a test build's evidence (`suites.rs`, `kunit.rs`). The device step is `drivers::virtio::probe`, which asks *both* transports — the PCI front-end and the record's MMIO windows — and registers what answers through each class's contract | Contain a second sequence or a machine's name. The machine name is legal in exactly one place, and it is not here: `mpos::arch::boot`, the machine layer's facade (`docs/notes/` §14.8). The kernel mounts nothing but its bootstrap ramfs — `/dev`, `/proc`, `/sys`, the real root and the host share are the early userland's (`assets/initramfs/core/init`, §15.6) |
| Machine | `arch/src/arch/x86_64/` | GDT/IDT/TSS, PIC and LAPIC, 4-level paging, context switch, the `syscall`/`sysret` gate, the PIT, port I/O | Be named from outside `arch::`/`hal::` — the submodules are `pub(crate)` behind `arch/mod.rs`'s four-item facade, and the depgraph fails on any module but `arch`/`hal`/`main`/`lib` naming it. The register ABI the syscall gate and trap frame carry is per-arch by definition and stays here |
| HAL | `arch/src/hal/` | The capability traits every machine implements (`Clock`, `WallClock`, `Cpu`, `Interrupts`, `Paging`, `Contexts`, `Console`, `Entropy`) with their associated types, the optional capability traits only some machines have (`Msi`, `SerialRing`, `FpuTrap`, `SignalFrame`), the platform tag `Current`, and the one-line forwards everything above calls | Hold machine logic: the `impl`s live in `arch/<arch>/`, so a port adds them there without editing a shared file. It is not `drivers::virtio::hal` (that is `virtio_drivers`' own `Hal`), and it is one trait per concern — not one per function — the baseline concerns every machine has plus optional capabilities a machine implements only if its hardware has them (`docs/notes/` §11.3) |
| Memory | `src/mm/` | Buddy frame allocator (order 0–12), slab heap (16–2048 B), mapping plans, the ELF64 loader | Know about files, tasks or devices |
| Scheduler | `src/sched/` | The 64-slot task table, priority bands + round-robin, sleep/block deadlines, signal state, futex | Be the place where a subsystem's per-process cleanup lives (see V-3) |
| VFS | `src/vfs/` | The `Inode`/`FileSystem` traits, mounts and path resolution, the fd table, every filesystem (ramfs, ext2/ext4, procfs, sysfs, devfs, devpts, p9, tmpfs), pipes, epoll, timerfd, eventfd, signalfd, inotify, locks, memfd/dmabuf | Contain the terminal emulator — that is the `term` leaf crate now, and the VC vocabulary/`vtmode`/active-console number moved there too (V-4 closed); the console mux stays here with the pty/tty nodes it orchestrates |
| Networking | `src/net/` | smoltcp integration, the socket registry and its handles, AF_INET/AF_UNIX/AF_NETLINK/AF_VSOCK, netlink route writes | Reach up into `syscall` to validate a user pointer (it borrows the `crate::uaccess` leaf — see V-9, closed by B3). It holds the machine's adapter and vsock device as `Arc<dyn drivers::virtio::{NetDevice, VsockDevice}>` and never the transport, so the stack names no PCI/MMIO and a machine whose card is MMIO runs the same code (`docs/notes/` §13.4) |
| Drivers | `src/drivers/` | virtio (blk, net, gpu, input, console, rng, sound, 9p, vsock, MSI-X) plus the transport-neutral contracts `NetDevice`/`VsockDevice` the stack above holds (one impl per transport - virtio-PCI for x86_64, virtio-MMIO for aarch64, both landed), DRM/KMS, the render task, evdev/uinput, PCI config space, the x86_64 serial console, the console's transmit queue (`tx_ring`, shared by both machines' UARTs), the RTC, the QEMU debug-exit port | Parse a device's ioctl ABI (that is `syscall/linux/fs/ioctl.rs` today — see V-2) |
| Console | `src/console.rs` | Log ring, serial output, the switch to the framebuffer, the six virtual consoles | Reach into the VFS for the grid — it names the `term` *crate* now, never `vfs::term` (V-4 closed: the `vfs ↔ console` pair is broken). The wire and its transmit ring are reached through `crate::hal`'s `Console`/`SerialRing` forwards, not by naming `drivers::serial`; on a machine with no ring the queue-and-park and framebuffer arms are `#[cfg]`-inert, so it compiles on a polled sink. Both machines are `SerialRing`s now (§13.7) and drain *one* queue - `drivers::tx_ring`, behind a three-method `Transmitter` - so the console's decision about who parks was written once rather than once per UART |
| ABI | `src/syscall/` | Numbers (`nr.rs`), pure ABI facts and argument validation (`abi.rs`), the dispatch table, and the handlers (`fs/file.rs` + `fs/ioctl.rs`, `proc.rs`, `posix.rs`) | Grow past the point where one file is a device-ioctl switchboard (see V-2) |

**The xattr store boundary** (recorded before the disk-backed half is built, §3.52): `vfs::xattr` owns both the generic name/flag/protocol rules and the one store interface every caller speaks. A filesystem answers `Inode::xattr_store()` with either an in-memory `Vault` (ramfs) or a disk-backed `DiskXattrs` implementation (ext4); both expose the same four operations (`get`/`set`/`remove`/`list`) so the syscall layer asks one question and never branches on filesystem. This is one trait in `vfs` and an enum of its two implementations - no new `crate::` edge: the syscall layer already names `vfs::xattr`, and `ext4` already names its parent module. A disk store writes bytes into the inode's extra area or, when the set no longer fits it, into a block of its own named by `i_file_acl`; the inode checksum is recomputed in that record's block update, and the external block carries its own block checksum and per-entry hashes, which that block's write recomputes - so the store owns two block updates and the caller never sees either. That is why returning the memory `Vault` by reference (the old shape) cannot serve it, and the external half added no new edge either (§3.52b). When even a block cannot hold the set and the volume advertises `ea_inode`, each oversized value is written to a hidden inode of its own (mode `0100600`, `EA_INODE|EXTENTS`, its CRC in `i_atime`, the entry replaced by a header-only `e_value_inum` reference), and the parent's `i_blocks` is charged for the hidden inode's data sectors in the same edit that names or unnames it - a third block writer with its own checksum, and still no new `crate::` edge (§3.52c). A second half followed items 374/375: the storage an inode names is released with it, by reference count - the external block's `h_refcount` and a hidden EA inode's two-word count (`i_ctime` high, `osd1`/`i_version` low) are decremented, and only a count of one frees; `free_inode` captures the pointers before zeroing the record and releases them after the zeroed record is written, so a crash leaks storage rather than leaving a dangling reference, and `store_xattrs` allocates a fresh block instead of rewriting a shared one. Read paths ignore counts, so a Linux image shares transparently. Sharing is released, never created - this kernel writes count 1 only (§3.52d).

**The crash window of the unjournaled store, measured (§3.53).** The disk store's multi-block updates are issued in one order: write the new storage (a block, or a hidden inode and its data), one inode-record edit naming that storage - the commit point, a single block write - and only after that edit succeeds, the release of storage the set no longer uses. A crash at any point cannot leave a name for storage that was never written, which is the data-losing shape; it can only leave storage nothing names, which `e2fsck` repairs by clearing the unreferenced bitmap bits and the unattached inode (space lost, no attribute lost). Both shapes are `e2fsck`-visible because there is no journal to replay, so a journal is a separate project with a written prerequisite list: transaction boundaries around the block and hidden-inode arms, a journal block/commit/replay format, replay before a writable mount (`RECOVER` stays a read-only refusal for images this kernel cannot replay), a barrier between the data writes and the commit record (the block layer has `flush()`, the ext4 dirty-block cache needs the ordering contract), and crash injection in the gate - the probe manufactures the states by hand today. Atomic rename needs the same layer. Measurement: `docs/notes/03-filesystem.md` §3.53, probe section I.
| Services | `crates/*` (leaf crates — §1); `src/rand.rs`, `src/uevent.rs`, `src/logging.rs`, `src/sync/`, `src/uaccess.rs` | One concern each, host-compiled where the logic is pure. The leaf crates depend only downward and cannot name the kernel — the split is the enforcement. `err` is the errno table itself: a leaf of constants every layer may answer with, so refusing in Linux's language never means naming `syscall` from below. `uaccess` is the userland-boundary leaf (`buffer_ok`/`user_accessible`/`MAX_IO`/`err_of`): a layer below `syscall` validates a caller's pointer and maps a `VfsError` without reaching up into the ABI layer | — |

**The durable order is a barrier, measured (§3.54).** The order §3.53 records is
the order of the cache edits, and the medium does not have to see them that
way: the write-back pass hands the device its claims in cache-slot scan order,
so the record can land before the block it names. The store therefore names a
commit point explicitly - `Core::barrier` is every dirty block written back
(`flush_all`) and the device asked to flush its own cache (`BlockDev::flush`),
said after new storage and before the record that names it, and after the
record before the storage it stopped naming is released. A device that answers
`false` to the flush has no cache concept, and the synchronous writes' program
order is the guarantee. Read paths need no barrier. The journal replaces these
three points with one commit record; until then the cost is a write-back pass
per multi-block `setxattr` (measured in §3.54).

`fsync` and `syncfs` cross the device cache, measured (§3.55). The sync doors
(`Ext4Ino::sync`, `FileSystem::sync`) say the same barrier the store says: the
block cache's dirty set reaches the device, and the device is asked to make its
own cache durable. A door that stops at the transport returns success while a
write-back cache still holds every byte - measured with a caching device whose
remount after a power loss had no file at all.

**The journal's start, measured (§3.56).** The journal is inode 8, an ordinary
extent-mapped file (mode `0600`, extents at both ends of the mounting point's
block numbers are not special); its block 0 is a jbd2 superblock in big-endian
words - magic `0xc03b3998`, blocktype 4, `first` 1 so logging starts at block 1,
`start` 0 for "nothing to replay", `sequence` 1, and no journal checksums even
on a `metadata_csum` filesystem. The filesystem superblock's `RECOVER` bit is
the promise that a replay is pending: e2fsck's read-only check skips it with a
warning and the read-write check replays, clears `RECOVER` and bumps the journal
sequence. The driver already answers the read-only half (a `RECOVER` volume
mounts read-only); the replay, a transaction writer and the orphan-file cleanup
(sb+640's `s_orphan_file_inum`, 12 here) are blocked on an instrument this
sandbox cannot build - a real Linux mount to crash - and that is the named
blocker in §3.56, not a missing shape.

**The inode checksum borrows only its checksum fields, measured (§3.57).** The
record a metadata write recomputes is folded with `i_checksum_lo` (124..126) and
`i_checksum_hi` (130..132) zeroed and every other byte - including the reserved
word between them - as stored; a fold that also steals the reserved bytes answers
a different number on any inode where that word is not zero, which is a shape
`e2fsck` refuses even though images written by `mke2fs`/Linux never show it. The
reader currently verifies no inode checksum at all, which is the named gap.

**A journal transaction can be manufactured and replayed, measured (§3.58).** A
descriptor block names the filesystem blocks to write and the journal blocks that
hold them, the commit block ends the transaction, and replay is `e2fsck`'s own
walker applying them; the shapes below were measured by building them by hand and
letting `logdump` and `e2fsck -fy` judge. The journal inode is an ordinary extent
file, its superblock's `s_start` names the first block to replay (0 = clean), the
tags are 8 bytes (block number, checksum word, flags) with a 16-byte uuid after a
tag unless `SAME_UUID` says the last one serves, `LAST_TAG` closes a descriptor,
`ESCAPE` marks a data block whose first word must be the journal magic, and a
revoke table (type 5) suppresses writes and sits before its transaction's commit.
The replay trigger is `s_start != 0`, not only the superblock's `RECOVER` bit; a
read-only check skips replay. 64-bit journals are measured and served (§3.116,
item 444); journal checksums (async commit, fast commit) are still named
unsupported - this `e2fsprogs` will not enable them to measure against, so the
crate refuses them rather than replaying blind. The driver now replays and
writes a journal (below and §3.60-§3.63, items 387-412); what it still cannot do
is wrap a whole operation in one transaction across a chunk boundary (§3.63).

**The journal's block formats are parsed, measured (§3.60).**
`crates/ext4/src/journal.rs` reads the journal superblock, a descriptor and its
narrow tags (uuid unless `SAME_UUID`, stop at `LAST_TAG`, `ESCAPE` exposed),
a commit block's transaction number, a revoke table in the width the
filesystem's 64BIT word dictates, and the filesystem words the mount needs
(`has_journal`, `RECOVER`). The replay pass walks the log, gates on commits,
suppresses revoked blocks, restores escaped ones and checkpoints
`s_start`/`s_sequence` (§3.61); it runs before a journaled volume is handed out.

**The journal is replayed before the volume is handed out, measured (§3.61).
The write-back batch is one journal transaction, measured (§3.62): it is laid
out as descriptor + data blocks + commit, the journal superblock then names it,
the home blocks follow, and only then is the log declared clean.
**
`Core::mount` reads inode 8's log through its extent tree, parses the journal
superblock, and - when `s_start` is not zero - plans the committed transactions
only: a descriptor's data blocks in tag order, revoke tables collected and
swept before the writes they name ever land, escaped blocks restored with the
jbd2 magic, an incomplete tail transaction dropped rather than guessed. The
planned writes go through the block cache's own update door, are made durable
with the flush the device's cache needs, and are followed by the journal
superblock's checkpoint (`s_start 0`, sequence + 2 measured) and the
filesystem superblock's `RECOVER` clearing - its checksum recomputed in the
same update when the volume carries one. A replay that fails sets a sticky
`recovery_failed`; a successful one is what lets a journaled volume mount
writable at all, except where `inline_data` or an untrusted superblock checksum
still say otherwise. The writer side journals this driver's own metadata writes
(§3.62, items 387-412): a write-back batch is one transaction, and a batch larger
than the log is committed in chunks (§3.63); what remains is a whole operation
that crosses a chunk boundary, where §3.53's window is left to the tail.

**A write-back batch larger than the log is committed in chunks, measured
(§3.63).** `journal_claims` commits at most one transaction's worth of claimed
blocks at a time - reading the checkpointed journal superblock before each
chunk - and checkpoints it before opening the next; only the remainder that no
chunk can hold is written direct, so the §3.53 window is left to a batch's tail
rather than to every batch the log cannot swallow whole. A chunk boundary is not
an operation boundary, so atomic rename and whole-operation transactions remain
named work. The ring is per log **block** even on a `bigalloc` volume, where the home
blocks a transaction writes are whole clusters: a descriptor on the last log
block continues at block 1, and the cluster unit enters only the allocation of
the home blocks (`docs/notes/` §3.113, item 441).


**An inline body is written, and a body that outgrows the record becomes blocks, measured (§3.114).** `inline_data` was read-only for as long as the driver had no conversion: a write that made the body grow would have left a half-converted inode. The write path now patches `i_block` in place while the body fits 60 bytes, and past that reads the whole body, resets the mapping to extents, writes it through the ordinary block loop and drops the `system.data` tail (the xattr store rebuilds the in-area entries from `user.*` alone); a directory converts by building its first page with `dir_init` and re-inserting each stored dirent. `must_read_only` no longer names the feature (`docs/notes/` §3.114, item 442).

**Orphan-file entries are released at mount, measured (§3.70).** The last
thing a mount does before handing a volume out (after any journal replay) is
read the orphan file through its own extent tree and free the inodes a crashed
unlink left recorded there: each block checked for its magic and CRC, each
entry freed through the ordinary `free_inode` (xattr storage included), the
entries cleared, and `orphan_present` cleared last, so a crash mid-cleanup
leaves a smaller true job rather than a volume that looks clean. An entry
naming a live inode refuses the cleanup, not guesses; a cleanup that cannot
finish keeps the volume read-only for this mount's lifetime.

**The classic orphan list is released at mount, measured (§3.71).** `s_last_orphan` (superblock byte 232) names the first inode; each inode stores the next orphan in `i_dtime` and zero ends the chain. The mount frees each released-while-open inode (link count zero), refuses a chain that loops, leaves the volume or names a live inode, then clears the head word (recomputing the superblock checksum when `metadata_csum` is on) and barriers after the orphan file has been handled - a cleanup that cannot finish keeps the volume read-only through the same bit (§3.71).

**A `bigalloc` volume mounted read-only when it was measured (§3.72); since
§3.89 it takes writes, in clusters.**
A committed transaction in a journal on a **4 KiB-block** volume replays the same way: the log's
superblock, its descriptor and its commit are read at four-kilobyte offsets, the target block is one
filesystem block, and the mount's checkpoint moves `s_start` to 0 and the sequence by the measured two
(§3.78).

**A damaged orphan block is not trusted, measured (§3.81).** The orphan file's per-block checksum is the mount's test of "these are the writer's entries"; a block that disagrees is refused by the cleanup, the volume falls to its sticky read-only answer, and the entries are left for e2fsprogs - not released piecemeal from a block the driver cannot vouch for.

**The crash between a rename's two directory writes, measured (§3.80).** A rename whose two directory-block edits land in different write-back batches leaves either both names for one inode or no name for an inode that keeps a link; both are e2fsck-visible states the volume still mounts. One transaction per syscall operation - a deferred send-off, the operation's own claim set, a refusal when the operation exceeds the log's free range - is the named next step, not a store change made here.

A legacy `uninit_bg` volume's descriptor fold stops before its checksum field (and covers a 64-byte
descriptor's tail), and its `bg_itable_unused` promise moves whenever an inode is taken from the
table's virgin tail - both measured (§3.79).
 The feature changes what a block bitmap bit is: one bit per cluster, descriptor free counts in clusters, superblock totals in blocks, and the superblock at byte 1024 rather than at `s_first_data_block` (a 1 KiB bigalloc volume reports that word as 0). The mount accepts the feature, verifies the bitmap's checksum over `clusters_per_group / 8` bytes and its count in valid clusters, multiplies the descriptor's count by the ratio in `statfs`, and kept the volume read-only because every allocation path here reserved
blocks; §3.89 gave the allocator the cluster unit and the volume takes writes
(1 KiB exercised there, 4 KiB in §3.91). File data reads through the extent tree
unchanged - extents name blocks - so the volume was readable from the start,
not refused.
**A depth-2 extent tree is read through its index blocks, measured (§3.73).**
A fragmented file's root can name an index block that names the leaves; `extent_lookup`
follows `eh_depth` until depth 0 (bounded by `EXTENT_MAX_DEPTH`), `extent_tree_ok`
verifies every node on a checksummed volume, and `ext_ensure_node` inserts and splits at
any level - so both directions of the tree are the same code path at any depth. The pin
builds a 2 MiB, 1024-hole file whose root is depth 2 and reads it byte-for-byte, with the
counterfactual `depth > 1 -> None` proving the second level is what is measured.
**A full root splits and the tree grows to depth 2, measured (§3.74).** A value two attributes share is not written twice: the mount keeps the
same bounded value-hash -> hidden-inode index Linux keeps in memory, borrows
the inode by moving its two count words, and hands the old entry's reference
back after the commit - the count is the promise a release consults (§3.75).
**A block size is the superblock's word, measured (§3.76).** The driver derives every position
from `1024 << s_log_block_size` - inode table block, journal blocks, an external xattr block's
length, the sector count of one block - so a 1 KiB guest image and a 4 KiB `mke2fs -b 4096` volume
mount through the same arithmetic; only the superblock's own start stays at byte 1024 inside block
0. The pin parses 4 KiB and 2 KiB superblocks (`block_size`, `sb_block`, `sb_off`) and refuses a log
past 2, and an env test reads a 4 KiB image whose writer path the probe has e2fsck referee.
The only path that
deepens an extent tree is `ext_grow_root`: the root's entries move into a fresh block and the
root becomes an index over two children. A real allocator hands out adjacent blocks, and
adjacent runs merge into one extent, so no real write sequence reaches the split cheaply; the
pin crafts the precondition (a four-entry root over four full 84-entry leaves) and writes one
block past the end, then checks the root's depth went 1 -> 2 with the new extent readable.
The counterfactual `depth + 1 > 1 -> FileTooBig` refuses that same write.

The block size is the superblock's word, and the features that ride on it are measured across
sizes (§3.77): a 2 KiB volume reads its file, a 4 KiB volume with `inline_data` serves bodies from
the inode record unchanged (no block size appears in that path), and a 4 KiB `bigalloc` volume
mounts read-only with `statfs` converting the descriptor's 64 KiB cluster count back to blocks -
while an 8 KiB log word is refused rather than truncated.


**The superblock's free totals are advisory, measured (§3.69).** The mount's
descriptor walk vouches for the group descriptors (checksums since §3.67,
counts against the bitmaps since §3.68); the superblock's own
`s_free_blocks_count` / `s_free_inodes_count` are the derived sum beside them,
which `e2fsprogs` corrects while still exiting zero. So nothing here reads
them: `statfs` sums the descriptors and every allocation bumps one, and a
fixture/real-image pin fails if the report ever starts answering from the
superblock's word. A wrong total is left in place rather than repaired.

**A record whose checksum disagrees is refused, measured (§3.64).** On a
`metadata_csum` volume the inode fold is verified on the doors that describe a
file: `Core::read_inode_checked` recomputes number + generation + seed over the
record with its two checksum fields borrowed and answers `EUCLEAN` for a record
that disagrees - the errno §3.33 measured for an inode `ext4_iget` refuses,
deliberately not `EIO`. `Ext4Ino::data` and `lookup`'s child checks go through
it; the writer paths keep the unchecked read because they own the record they
are about to rewrite. The reference checker refuses the same one-bit edit
(`Inode 12 通过检验，但其校验和与 inode 不符。修复？否`). The directory
half is verified too, measured (§3.65): `Core::dir_page` folds each leaf page
with the directory's number and generation before a walker sees its entries, so
the three directory readers take `dir_ino`; a page that disagrees is `EUCLEAN`
(the reference checker's `目录 inode 2，块 #0：目录通过了检查，但校验和错误。`).
Extent-tree blocks are verified too, measured (§3.66): every block an index
entry names is folded with the owning inode's number and generation, and a
volume whose tree disagrees is `EUCLEAN` before any door walks it. The two
bitmap halves are checked by the mount's descriptor walk - the block bitmap's
first, the inode bitmap's since §3.67 (`ext4 inode bitmap checksum does not
match`), and the free counts those descriptors carry are cross-checked
against the same bitmaps since §3.68 (`ext4 block bitmap disagrees with the
descriptor's free-block count`) - so the allocator only hands out bits whose
bytes the descriptor vouched for; xattr blocks have been since §3.52b. A 128-byte inode
carries only the low half, and its high-half field is never read.

**Inline bodies are read from the inode record, measured (§3.59).** A volume
carrying `inline_data` now mounts, read-only. A small regular file keeps its
bytes in the inode itself - the first 60 in `i_block`, the tail in a
`system.data` entry - and a small directory is a `be32` parent inode number then
its dirents, with no `.`/`..` on disk. The driver serves the body from the
record (no block map), synthesizes the two dot entries for a listing (cookies 0
and 1, real entries at `4 + byte offset`), and refuses the write that would grow
past the body's room, because that write converts the inode to extents and this
driver does not convert (§3.59).

**An exec image is a set of file-backed VMAs, measured (`docs/notes/05-memory-management.md`).** `execve`
no longer reads or places the program: `mm::elf::Source::page_object` is the
seam a source answers when its bytes live in a file, and the loader maps one
`VmaKind::Frames` run per `PT_LOAD` segment over that object plus an anonymous
run for the `.bss` tail - each page faulting in through the same private page
source a `MAP_PRIVATE` file `mmap` uses. `vfs::filepages::FilePages` is that
source, moved out of `sched` for the dependency shape: the loader asks the
*source*, and a `vfs`-side source is where the inode is, while `mm` cannot name
one. Only the `padzero` partial page and a static image's relocation targets are
placed inside the call (the kernel writes into them before the first
instruction). Four layouts - no file behind the source, an unaligned bias,
`p_offset` incongruent with `p_vaddr` modulo the page size, segments sharing a
page - keep the eager fill, which remains the honest load for a bytes-backed
source that cannot be read again. A failed page read faults in the program
(`SIGBUS`/`BUS_ADRERR`, measured on Linux 7.3.6 and answered since
`docs/BUGS.md` BUG-001 closed), not at the call. Both machines run it, and no
capability word decides it: what makes a lazy image safe is the transport's own
progress. The second machine's lazy image
first wedged a lane because its parked MMIO claim wait could sleep for the
machine's life; the wait is now bounded by the clock and re-registers before
every sleep (`docs/notes/07-device-drivers.md` §7 R.9's last open tail), so a
page fault on its ext4 medium makes progress like any other read.

**How this table is measured.** A module may call **downward only**, into what §2 draws; anything
else is a violation. The graph is *measured*: `cargo xtask depgraph` (a host test too) re-extracts
every `crate::` reference and fails when an edge appears that was not recorded in the ratchet
constants.

---

## 4. Boot and handoff

```mermaid
sequenceDiagram
    autonumber
    participant FW as UEFI firmware
    participant L as mpos-boot (BOOTX64.EFI)
    participant K as mpos kernel (_start)
    participant I as initramfs /init (pid 1)
    participant R as /sbin/init (OpenRC, on /dev/vda2)

    FW->>L: load EFI/BOOT/BOOTX64.EFI from partition 1
    L->>L: inflate the kernel carried in this image, read initramfs.tar + mpos.cmdline from the ESP
    L->>L: memory map -> page tables, image frames, stack, kernel + initramfs in memory
    L->>L: relocate the PIE image against KERNEL_VIRT_BASE
    L->>L: exit boot services (point of no return)
    L->>K: jump to _start with RDI = &Handoff
    K->>K: console::init(), enable_user_sse(), handoff::collect()
    K->>K: boot::set_cmdline() -> mm::init() -> logging::init()
    K->>K: init_arch (gdt, idt, pic, timer, rtc, syscall gate, paging::install)
    K->>K: init_sched -> init_vfs (ramfs root + untar initramfs)
    K->>K: init_pci -> init_blk (virtio-blk, GPT scan, /mnt) -> init_net
    K->>K: init_virtio (rng, console, gpu, input, sound, 9p, vsock) -> rand::init()
    K->>I: spawn_init(/init) with pid 1, then park the boot task
    I->>I: mount proc, sysfs, devtmpfs on the ramfs
    I->>I: parse root= from /proc/cmdline
    I->>R: mount /dev/vda2 (ext4), mount proc/sys/tmp/run, move /dev, devpts
    I->>R: switch_root /sysroot /sbin/init
    R->>R: OpenRC brings up services, devfs, networking
    R-->>K: /bin/sh (interactive shell on /dev/tty1)
```

Details worth knowing:

- **`_start` reaches the kernel already in long mode, ring 0, on a stack the loader mapped.**
  `src/boot/handoff.rs::collect` validates the record rather than trusting it; a wrong `RDI`
  is a panic, not a wild read.
- **The kernel mounts nothing but its own root.** `/proc`, `/sys`, `/dev`, the real root and
  `pivot_root` are all done by the initramfs's `/init`, because a kernel that assembles them
  first leaves the pieces an owner of the system cannot unmount. See
  `assets/initramfs/core/init` — one script for both machines.
- **The boot stack has a canary.** The loader plants one, and `check_boot_stack()` in
  `src/board/x86_64.rs` verifies it twice — before the handoff and again after `spawn_init`, which is
  the deepest call the boot task ever makes.
- **Boot words on the command line** (`mpos.cmdline`, or QEMU-generated): `console=` names the
  consoles the kernel's log goes to —
  `console=ttyS0` the serial wire, `console=tty0` the virtual console on the framebuffer. The
  parameter may be repeated, output goes to every console named, and the last is the preferred
  one; a value naming a console this kernel does not have is reported and ignored. There is no
  word for *how the machine was launched*, because that is not a fact about the machine: a
  QEMU booted without a window still has a virtio-gpu and still reports a display mode, so
  only the command line can say whether the framebuffer console is one of the consoles. The word
  the kernel used to read to decide whether to run its own checks (`mpos.selftest`) is gone from it:
  that is a build now, so the kernel reads `console=` and nothing about how it was launched
  (`docs/notes/` §15.19).
  `cargo xtask run --mode terminal|gui|mirror` picks the list — one word per machine:
  the wire alone, the framebuffer alone (`gui`: the text console shows in the window and
  the launcher reads the wire from `build/serial.log` instead of stdio), or the two with
  the framebuffer preferred (`src/boot/console_list.rs` reads it, `xtask/src/config.rs`
  writes it), and a compositor's
  claim on the scanout is arbitrated at runtime through the DRM master and `KDSETMODE`
  (`src/vfs/vcmux.rs`), never at boot.

---

## 5. The syscall path

```mermaid
flowchart LR
    U["user program<br/>syscall instruction"] --> G["arch/x86_64/syscall.rs<br/>syscall/sysret gate"]
    G --> D["syscall/linux/mod.rs<br/>dispatch(nr, args, from_user, regs)"]
    D --> SE["seccomp STRICT check<br/>only read/write/exit/rt_sigreturn survive"]
    D --> FS["fs.rs<br/>135 path/file/dev calls"]
    D --> PR["proc.rs<br/>50 memory/process/time calls"]
    D --> PO["posix.rs<br/>50 identity/caps/sched/clock calls"]
    D --> AB["abi.rs<br/>validation and constants"]
    D --> EN["_ => ENOSYS"]
    FS --> V["vfs / drivers / net"]
    PR --> S["sched / mm / net"]
    PO --> S2["sched / abi"]
    D --> DS["deliver_signal()<br/>on the way out"]
```

The routing counts come from the dispatch table itself and are worth stating because they
explain the file sizes: `fs.rs` carries every path-carrying call *and* every per-device ioctl,
which is why it is the second-largest file in the tree. `docs/notes/` Phase 11 (item B) proposes
moving the device ioctl contracts down into the drivers.

The one unusual return path is `deliver_signal`, called on the way out of every syscall: if a
signal became deliverable, the handler rewrites the task's register frame wholesale so the
return lands in the user's handler instead of the interrupted instruction.

---

## 6. Measured edges and cycles

Extracted from all of `src/**/*.rs` by matching `crate::<module>` on every file and mapping
each file to its top-level module. Weight = number of references; "e.g." names one file that
carries the edge. Self-edges (a module's own files) are excluded.

| From | To | W | Example carrier |
|---|---|---:|---|
| arch | mm | 4 | `arch/x86_64/idt.rs` |
| arch | boot, console, date, drivers, net, sched, syscall | 1 each | `arch/x86_64/paging.rs`, `idt.rs`, `rtc.rs`, `syscall.rs` |
| blk | mm | 1 | `blk/part.rs` |
| console | arch, drivers, sched, vfs | 1 each | `console.rs` |
| drivers | arch 7, mm 6, sched 7, vfs 11, console 3, blk 2, evdev 2, uevent 2, uinput 2, net 1, pci 1, rand 1, syscall 1, date 1 | 48 | `drivers/devices.rs`, `drivers/drm/ioctl.rs` |
| evdev | sched, vfs | 1 each | `evdev.rs` |
| logging | arch, boot, console | 1 each | `logging.rs` |
| main | sched, syscall | 1 each | `main.rs` |
| mm | arch 1, boot 3 | 4 | `mm/mod.rs` |
| net | sched 5, syscall 5, vfs 4, arch 3, drivers 3, uevent 2 | 22 | `net/mod.rs`, `net/socket.rs` |
| pci | drivers | 1 | `pci.rs` |
| rand | arch, drivers | 1 each | `rand.rs` |
| sched | syscall 3, mm 2, arch, binfmt, drivers, net, rand, vfs | 11 | `sched/runtime/task.rs`, `sched/futex.rs` |
| syscall | sched 6, vfs 5, arch 4, drivers 2, mm 2, net 2, console, rand, uinput | 24 | `syscall/linux/mod.rs`, `fs.rs` |
| uevent | blk, net | 1 each | `uevent.rs` |
| uinput | evdev | 1 | `uinput.rs` |
| vfs | sched 15, arch 5, drivers 5, blk 4, mm 4, console 3, uevent 3, net 2, pci 2, syscall 2, boot 1, rand 1 | 47 | `vfs/epoll.rs`, `vfs/devfs.rs`, `vfs/procfs.rs` |

**Mutual pairs (a cycle of length two, at module granularity):**

```
arch     <-> console      arch     <-> drivers     arch     <-> mm
arch     <-> net          arch     <-> sched       arch     <-> syscall
console  <-> drivers      console  <-> vfs         drivers  <-> net
drivers  <-> pci          drivers  <-> rand        drivers  <-> sched
drivers  <-> syscall      drivers  <-> vfs         net      <-> sched
net      <-> syscall      net      <-> uevent      net      <-> vfs
sched    <-> syscall      sched    <-> vfs         syscall  <-> vfs
```

That is 21 pairs among the eleven modules that appear in one (`arch`, `console`, `drivers`, `mm`,
`net`, `pci`, `rand`, `sched`, `syscall`, `vfs`, `uevent`). The module graph is, at this
granularity, one strongly connected component: **there is no layer that can be compiled, tested
or refactored in isolation.** §9 breaks the number down by cause; `docs/notes/` Phase 11 has the plan.

Two notes on the table above, both of them about trusting a measured number:

- It was measured **before Step A**, which deleted three files from `arch/x86_64`. One of them
  mattered to this list: `arch/x86_64/serial.rs` was never compiled - it was not declared in
  `arch/x86_64/mod.rs` - and the extraction reads files rather than builds, so the byte it
  contributed made `arch <-> vfs` a pair. `arch` no longer names `vfs` at all, which is why that
  row and that pair are gone above; the other twenty-one are real.
- The list used to be printed under a count of *23* "of the 25 possible". The list had 22 entries;
  the count was one too high and the denominator was never defined. `docs/notes/` §11.0 now carries
  the re-measured figures and names what participates, so the number and its scope arrive
  together.
- Re-measured at the AF_PACKET/sound landing (the commit that added V-13 and the `err` module),
  the weights above are stale in both directions. **Gone:** `pci→drivers` (the only remaining
  mention is a doc comment) and `evdev→vfs` — dropping `drivers↔pci` leaves 20 mutual pairs.
  **Much wider than the rows say:** `drivers→vfs` is 72 refs across ten carrier files (the row
  names two), `arch→sched` is 26, `syscall→console` is 6. **Real but never drawn in §2:**
  `sched→seccomp` (12), `syscall→seccomp` (5), `console→boot` (1). **Removed by that commit:**
  `uevent→syscall` (the errno table now lives at the crate root as `crate::err`, which cost
  ~110 below-`syscall` constant refs their upward edge across `net`, `sched`, `vfs`, `uevent`
  and `sound`) and `uevent→sched` (credentials are assembled by `net::socket::task_identity`,
  an allowed edge, and `bind` takes the preferred port id as a parameter). The SCC verdict
  stands: the remaining edges still make the module graph one component at this granularity.

**The ratchet is the live measurement.** `cargo xtask depgraph` (`docs/notes/` §11.2 Step G) runs
the same extraction as its own *check*, but strips `//` comments first, so it counts who names whom
in code rather than in prose. As steps A, C, E, F and G landed and the `mm`/`vfs` seam closed it
reported **18** mutual pairs where the text-matching extraction reports 23 — `uaccess ↔ syscall`,
`evdev ↔ vfs` and `mm ↔ sched` are prose, not edges, the lesson the `arch ↔ vfs` phantom taught
above, met again. Two came off in code: the exit-hook registry (`sched::exit`) removed `sched →
net`, and `mm` stopped naming `vfs` for a frame-backed mapping (V-13). Neither reverse direction
goes — `net → sched` is ordinary parking, `vfs → mm` is the tenant of the address space — because a
one-way edge is not a cycle. The HAL landing (S1, §11.4) took the count from 17 to **15**: `arch →
console` and `arch → net` fell to zero when every `crate::arch::timer`/`rtc`/`idle`/`halt` call
above the machine layer became a `crate::hal` one, and no pair was added (`hal`'s platform tag is its
own type; `arch` implements the traits for it, so `arch → hal` is the only arrow). S2 took it to
**14** (`hal::Interrupts` dropped `drivers → arch`, collapsing `arch ↔ drivers`). S3 kept **14**
while swapping the pair: `hal::Paging` removed `arch ↔ mm` (`mm` stopped naming `arch`) and created
`hal ↔ mm` (the trait speaks `mm`'s mapping vocabulary; `mm` asks the HAL to program an MMIO
window), which §9 argues is the seam's neighbour, not a leak. S4 took it to **12**: with the saved
context, FPU state and user frame behind `hal::Contexts`, `sched` and `syscall` stopped naming
`arch`, so `arch ↔ sched` and `arch ↔ syscall` collapsed. V-3's exit-hook and `FD_CLOEXEC`
registries took it to **10** (`sched → net` and `sched → drivers` fell to zero), and §13.2's move of
the `ptrace` protocol words to the `abi` leaf took it to **9**: `sched` stopped naming
`syscall::linux::abi`, so `sched → syscall` is 0. The tables above are the audit's snapshot, left as
read; from here the command is what they must agree with. Two further rules ride with it, each a
ratchet at its recorded number rather than an absolute refusal: no layer below `syscall` names
`crate::syscall::` (`drivers` 1, `sched` 0 since §13.2; `arch` and `main` are exempt by design —
the gate exists to enter the dispatcher), and `src/vfs/mod.rs` names no device — at **0**, down from
the 9 the nine `as_*` downcasts of V-1 cost, so a *single* new reference there fails the sweep.

---

## 7. Concurrency model (the SMP model, in three layers)

The machine is **not** uniprocessor any more, and the model it follows is best read as three
layers at three different stages. Which layer a rule belongs to is what stops a change from being
applied at the wrong one — the recurring bug in this area is a rule written for layer B while the
code that needs it lives in layer C, or a lock chosen for one core's exclusion applied to state two
cores touch.

### A. The physical layer — landed

Every core the firmware names runs the kernel. `arch::start_application_processors` jumps each one
through `smp::ap_entry_address` into the landing code, and a core that lands enters its own
`scheduler_loop`. Per core: one `percpu::Cpu` block (`id`, `task`, `irq_depth`, `need_resched`,
`dispatched`), its own interrupt stack (`ENTRY_CORES`), its own `currents[slot]`, its own
`scheduler_loop` frame, and its own scheduler task (`sched_slot(core) = MAX_TASKS - 1 - core`).

What is **not** per core is the task table. There is one `TABLE`, and its cross-core exclusion is
`TABLE_OWNER` + `table_lock_take`/`table_lock_release`, wrapped by the single borrow implementation
`table_hold`; `critical_section` masks *this* core's interrupts and provides no exclusion across
cores. `schedule()` asserts it was not called inside a `with_table` closure, because a switch inside
a borrow would hand another core a half-written `&mut Table`.

### B. The placement layer — landed

A task carries `affinity: u64`, where `u64::MAX` means "never expressed one". `may_run_on` is the
only placement predicate. An expressed mask is the whole answer; an unexpressed one answers the
**online set**, which is Linux's rule and what this kernel ships since 2026-12-12, when the
fork/COW class behind the four-core disk boot's stop was closed (`docs/notes/` §17). `home_core`
is a **preference**, never a placement rule: where `fork` queued the task and where it last ran,
updated when a core picks it and when a mask change moves it.

The ready queues are **per core**, not one global queue: `Scheduler.ready` is one band set per
core, `queued` keeps a task runnable once across them, a core's turn picks from its own queue
(`pick_on`) and, when that is empty, steals the highest-band task another core's queue holds that
its predicate accepts (`steal_matching`). A created task is queued on the core its home or mask
names; a wake or an expiring sleep returns it to the queue of the core it last ran on; and
`set_affinity` moves a queued task to a core the new mask names rather than leaving it where the
old mask put it.

### C. The userspace layer — landed

`sched_getaffinity` answers the online mask and `sched_setaffinity` narrows a mask; a **user** task
that never expressed one may be picked by any online core, because `prepare` restores its address
space on the picking core (`switch_to_root` is that core's) and the per-core kernel mapping and
SIMD save state are each core's own. The earlier refusal was measured: `virtio-mmio`'s interrupt
path met a `RefCell` borrow held on another core (357 of 366 programs red), and with that driver
converted the lane hung. The blocker turned out to be the fork/COW class, whose last piece was the
x86_64 AP trampoline leaving `CR0.WP` clear; with it set every core write-protects its own ring 0
and the online rule passes both the sweep and the four-core disk boot (`docs/notes/` §17).

### The rules

| Rule | Why |
|---|---|
| **R1** State two cores may touch is `sync::spin::CsMutex<T>`, never `critical_section::Mutex<RefCell<T>>` | The critical section masks one core. A re-entrant spin lock alone does not stop two cores holding the *same* `RefMut`, so `CsMutex::borrow` keeps the `critical_section` call shape and holds its `Reentrant` guard until the borrow ends |
| **R2** A wake that could land on a parked core must call `hal::wake_core`; `push_ready` is not a door | A core asleep in `idle`/`wfi` is not looking at the queue, and on this machine an AP has no periodic tick unless the boot asked for one, so nothing else will bring it back |
| **R3** A door that takes an id **resolves** it — `core_slot()` is `core_index() % MAX_CPUS`, and a pid goes through `resolve_pid` | `core_index()` is the machine's id and `core_slot()` is an index into per-core arrays; mixing them indexes another core's state. The pid rule is §6.91's, the same mistake one layer down |
| **R4** `home_core` is a preference, never a placement rule | It says where `fork` queued the task and where it last ran; `may_run_on` is the only placement predicate, and a wake/queue target follows the mask, not the field |
| **R5** `SpinLock` is never held across a preemption point; it replaces no `critical_section` site | A spin lock held across a preemption on its own core deadlocks exactly as `spin::Mutex` would — that conversion is tier 2 |
| **R6** A task is runnable **once** across the per-core queues; `Scheduler.queued` is the set | The partition must not turn one task into two entries when a wake races a push on another core; two entries run the task twice per rotation, the alternating case's `[0, 0, 1, 1, …]` shape |
| **R7** A lock that carries a class is taken only under an equal or lower class; the acquisition panics with both classes otherwise | The class list was a review rule until the VMA/task-table inversion froze the machine (`docs/notes/` §5.8–5.9); `mpos_spin::enter_class` enforces it at acquisition for the ranked locks (task table 20, address space 25) and class 0 remains an unranked leaf |
| Interrupts off **is** mutual exclusion **on one core** | Which is why the universal lock is still `critical_section::Mutex<RefCell<T>>` for state only one core can reach |
| `spin::Mutex` is never used | Busy-waiting on a lock held by a task this same core just preempted would deadlock |
| `spin::Once` only for one-time hardware init (`gdt`, `idt`, `board::x86_64::DATA_DEV`) | The places where "exactly once" must survive |
| Never sleep while holding a lock | The hanging protocol is *lock, poll, try, unlock, park* — see `src/net/mod.rs` |
| A woken task must be made runnable, and the idle halt lives in the scheduler's own loop | The boot task's `park()` blocks rather than `hlt`-ing while runnable; that one call site was a tick of latency on every blocking wait (`docs/notes/` §10.2) |

The firewall is only as good as the discipline around it. With one core and one lock type, nothing
in the type system stopped a driver from taking a VFS lock, and nothing stopped a syscall handler
from being called from a driver — that is how several of §9's violations arose. More than one core
adds a second, sharper version of the same hole: the compiler cannot tell a `critical_section`
section (this core only) from a cross-core section, so R1 is a review rule, and the tell that it was
missed is `RefCell already borrowed` on a core that never took the borrow.

---

## 8. Target gating and host testability

`src/lib.rs` gates machine-dependent modules behind `target_os = "none"` (and `x86_64`
where the hardware does), which is what makes
`cargo test --lib --target x86_64-unknown-linux-gnu` meaningful.

```mermaid
flowchart TB
    subgraph Gated["#[cfg(target_os = \"none\")] — machine only"]
        A1["arch"]
        A1b["hal (the machine traits + Current)"]
        A2["console"]
        A3["drivers"]
        A4["net"]
        A5["uevent (netlink side)"]
        A6["vfs::vcmux, vfs::memfd, vfs::dmabuf, syscall::fs, syscall::proc, syscall::posix"]
    end
    subgraph Host["Compiled for the host too — unit-testable"]
        H1["mm (pframe, heap, vm, elf)"]
        H2["sched (policy, signal, futex)"]
        H3["vfs (inode, mount, ramfs, ext4, procfs, sysfs, path, pipe, epoll, …)"]
        H4["syscall (nr, abi)"]
        H5["pci, binfmt, date, evdev, uinput, logging, rand<br/>+ the `crates/` leaves (§1)"]
    end
```

The gate is a **per-module judgement**, and the criterion it is made with is written down in
`src/lib.rs`'s header and `AGENTS.md` §3: a module is host-compiled when its logic
touches no hardware, no port I/O, no virtio ring and no real clock — and then its dependencies
must be host-compiled too, transitively. The *intent* was always right and the split is still
uneven (`vfs::epoll` and `vfs::pipe` are host-compiled while `vfs::memfd` is gated; `vfs::devfs`
is host-compiled while `vfs::vcmux` is not), but the rule behind the unevenness is no longer
unwritten, which is what made the split depend on who wrote which module.

The transitive half is the one the compiler cannot check, so `cargo xtask test` opens with a
mechanical one: `xtask/src/gates.rs::dead_host_tests` walks `src/lib.rs`'s `mod` declarations,
carries each module's gate down to the file it resolves to, and fails on a `#[cfg(test)]` module
inside a `target_os = "none"` one. It has its own counterfactual tests — a two-file tree of one
gated and one ungated file, where the same annotation must be reported for the first and not the
second — because a checker that has stopped being able to tell the two apart would report a clean
tree.

Measured 2026-10-02: 635 `#[test]` functions in `src/` (plus 42 in `xtask/`), 104 030 lines across
125 `.rs` files.

**V-11 is closed, and the case it was found on turned out to be a duplicate.** `src/lib.rs` gates
`pub mod net` on `target_os = "none"`, so the whole module is absent from a host build — while
`src/net/socket.rs` annotated a test module `#[cfg(all(test, not(target_os = "none")))]`, "run me on
the host", honoured only in a build that never included the file; those three tests never ran once.
`send`/`recv` and the `sendmsg`/`recvmsg` shapes on a `socketpair`, and its refusals (`EISCONN`,
`MSG_DONTWAIT`/`EAGAIN`), are pinned line for line by `user/tests/src/bin/net/t-sockmsg.rs`, a program
the sweep boots, so the module was deleted and the coverage is where it always was. The check above
exists so the next one is a red gate rather than three tests nobody counts (§9, V-11).

---

## 9. Known layering violations

Each item names the evidence and the plan item that addresses it. The `Done`/`Resolved` rows
are items this table caught and later work closed; an *Open* or *Widened* row is live debt, and
`docs/notes/` Phase 11 is the work list.

| # | Violation | Evidence | Plan |
|---|---|---|---|
| V-1 | `Inode` downcasts to concrete devices and networks | `src/vfs/mod.rs` defined `as_fb`, `as_evdev`, `as_uinput`, `as_drm`, `as_syncobj_fd`, `as_sync_file`, `as_vsock`, `as_packet`, `as_unix` as default-`None` trait methods — nine, one per concrete device and socket type — so adding a device type meant editing the VFS trait and `vfs` could not be compiled without naming every driver. **Closed by Step B1**: the trait carries `core::any::Any` as a supertrait (which every `'static` type already implements, so no impl grew a line) and one inherent upcast, `impl dyn Inode { fn as_any(&self) -> &dyn core::any::Any }`; a caller asks for the type it knows is there — `inode.as_any().downcast_ref::<FbDev>()` — and the caller is the layer that owns the type (`syscall` for a device it is about to drive, `net` for its own family, `drivers` for its own node). Removed one device per commit, fbdev first and DRM last, six of them with a conformance program in the default sweep. `src/vfs/mod.rs` now names `crate::drivers::` and `crate::net::` **zero** times, and the depgraph constant is 0. It does *not* remove the `drivers ↔ vfs` pair: `vfs` still names `drivers` 17 times and `net` 4 from `vcmux`, `procfs`, `sysfs` and `p9`, which are V-4's remaining half and the PCI-config/9p doors — their own findings, their own steps | **Done** (Phase 11 B1) |
| V-2 | Per-device ioctl ABI parsed in the syscall layer | `src/syscall/linux/fs.rs` switches on fbdev/RTC/uinput and TTY request numbers. **B2** routed the DRM (`'d`) family to `drivers::drm::drm_ioctl`, the **evdev (`'E`) family to `drivers::virtio::input::EvdevNode::ioctl`**, the **KD (`'K`) family to `vfs::tty::Tty::kd_ioctl`**, the **`'U'` family to `drivers/uinput.rs` (`Uinput::ioctl`)** — the family check moving into the `mpos-uinput` crate as `nr_of`, since the magic is that crate's vocabulary — and the **`'V'` family to `vfs/tty.rs` (`Tty::vt_ioctl`)**. Each device owns its accept/reject vocabulary with fd-resolution at the syscall boundary, and the facts above the VFS are handed *down*: `kd_ioctl` takes the DRM `card_grabbed_by_current()` answer as `owns_card`, so `vfs::tty` never names `drivers`; `vt_ioctl` takes a `VtCaller` (the caller's task, whether it is root, the thread group a `VT_SETMODE` promise is recorded against). Both guest-verified `pass=136 fail=0`; `fs.rs` lost 212 lines. Every family this audit named now states its own contract: `'d'`, `'E'`, `'K'`, `'U'`, `'V'`, plus the fbdev/RTC requests already routed. What remains is **B1**: the twenty-odd `Inode::as_*` downcasts that let the boundary *find* the device, which the ratchet counts as `vfs/mod.rs → drivers|net` 9 | **Done** (Phase 11 B1: zero) |
| V-3 | The scheduler performs other subsystems' per-process cleanup | **Closed** — fully by Step C plus the `FD_CLOEXEC` registry. The exit path walks `sched::exit`'s hook list (each subsystem registers from `main.rs`), so `runtime.rs` names none of `net::socket`, `vfs::inotify`, `vfs::locks` or `drivers::uinput` — `sched → net` is 0. The last piece was the *execve* `FD_CLOEXEC` pass, which named the two input drivers directly; it now walks a **second** `sched::exit` list (`register_cloexec`/`run_cloexec`) that the same two drivers register into, so `sched → drivers` is 0 and the `drivers ↔ sched` pair — the one Step C left standing, mutual pairs 12 → 11 — is gone. The two events stay deliberately apart (a different set of subsystems for a process that lives on, not dies), just expressed in two typed lists instead of one plus hardcoded calls | Phase 11 C (exit path); FD_CLOEXEC registry (`docs/notes/` §9.1) |
| V-4 | The terminal emulator and console mux live inside the VFS | **The `vfs ↔ console` pair is closed** (Phase 11 D, gate green `pass=140 fail=0`, mutual pairs 18 → 17): the emulator is the `mpos-term` leaf, and D.1/D.1b/D.2a moved into `crate::term` the mux's shared vocabulary (`VC_COUNT`, the `KD_*`/`K_*` mode words → `crate::term::vc`), its pure handover table (`vfs::vtmode` → `crate::term::vtmode`) and the active-console number (`vfs::vcmux::ACTIVE`/`active()` → `crate::term::vc::active`/`set_active`). That last move broke the pair: `console → vfs` was a single read (`console.rs::active_grid` asking which console is on screen), and pointing it at the leaf drove `console → vfs` to zero, leaving one-way `vfs → console`. No new forbidden edge (`console` may name `term`); `vfs/mod.rs → drivers|net` stays 0; `crate::term` stays out of the pair set. **Remaining (D.2b), rejected:** relocating the `vcmux.rs` *file* into `console` would turn `console` — a designed leaf (may name only `arch`/`boot`/`term`) — into a mid-layer depending on `vfs`(pty/tty), `drivers`(drm/video) and `sched`, the opposite of V-4's direction; a bare move re-creates `console → vfs` from the mux's pty/tty calls, and a mux-only hook inversion moves no ratchet, because `vfs → console` has 3 non-`vcmux` callers (`tty.rs`×2, `ext4`×1) and `vfs → drivers` has 10 (`procfs`/`sysfs`/`p9`). The file stays in `vfs`, where its pty/tty console-switch orchestration belongs; the only surviving mutual pair is `drivers ↔ vfs` (the procfs/sysfs/9p device-state door, §11.1) — a different finding, not V-4 | Phase 11 D (**closed**; D.2b rejected) |
| V-5 | A driver calls back into the syscall layer | `drivers/drm/` validated user pointers via `crate::syscall::buffer_ok`; **B3 closed that half — it now names `crate::uaccess::buffer_ok`.** The remaining edge is `drivers/virtio/sound.rs` naming `crate::syscall::linux::abi` for ioctl ABI constants (its former `crate::syscall::err::` refs already became `crate::err`); that is the device-ioctl-ABI concern (V-2), not the two helpers | Phase 11 B |
| V-6 | A debug trace sat in the dispatch hot path | `syscall/linux/mod.rs::trace_msg`, self-labelled `TEMPORARY (udevd worker-channel hunt)`, wrote `[msgtrace]` lines from any failed `sendto`/`recvfrom`/`sendmsg`/`recvmsg` | **Done** (Phase 11 A) |
| V-7 | Dead and duplicate machine modules | `arch/x86_64/serial.rs` and `arch/x86_64/qemu.rs` were not declared in `arch/x86_64/mod.rs` at all; `qemu.rs` was byte-identical to `drivers/qemu.rs`. Three PCI modules existed (`arch/x86_64/pci.rs` was a stale earlier copy of `drivers/pci.rs`), two RTC, two serial | **Done** (Phase 11 A) — all three deleted, `drivers/rtc` renamed `drivers/rtc_dev` |
| V-8 | Cross-architecture config pointed at a missing file | `.cargo/config.toml` set `link-arg=--script=arch/aarch64/linker.ld`; only `arch/x86_64/linker.ld` exists, so the `aarch64-unknown-none` build could not link | **Done** (Phase 11 A) — the profile is gone, and `docs/notes/` §9.1 keeps what a port needs |
| V-9 | The network layer validates user pointers with the syscall layer's helper | **Closed by B3.** `buffer_ok`/`user_accessible`/`MAX_IO`/`err_of` moved to the crate-root leaf `src/uaccess.rs`; the 99 below-`syscall` call-sites in `net/{socket,unix,packet,vsock}.rs` and `drivers/drm/` now name `crate::uaccess::*`, so no layer below `syscall` reaches up for a page walk or an errno mapping. `syscall` re-exports the same names for its own handlers, and the bare-metal build is green (the `cfg(target_os = "none")` split of `err_of`/`user_accessible` moved intact — V-11's lesson held) | **Done** (Phase 11 B3) |
| V-10 | `handoff` ABI is hand-duplicated across two crates with no shared definition | `boot/src/handoff.rs` vs `src/boot/handoff.rs` + the canary constant in `src/main.rs` | **Closed for the record** — `boot/src/handoff.rs` is gone and both sides read the one definition in the `mpos-bootinfo` leaf; the canary constant in `src/main.rs` is still spelled on both sides |
| V-11 | A host test module sits behind a module that is never host-compiled | `src/net/socket.rs` was `#[cfg(all(test, not(target_os = "none")))]` while `src/lib.rs` gated `pub mod net` on `target_os = "none"`; 3 tests never ran. **Closed by Step F**: the module was deleted (its three claims are pinned by `user/tests/src/bin/net/t-sockmsg.rs`, which boots), the criterion is written down (`src/lib.rs`, `AGENTS.md` §3), and `xtask/src/gates.rs::dead_host_tests` — run at the head of `cargo xtask test` — now fails on the shape | **Done** (Phase 11 F) |
| V-12 | The tree was mid-refactor and did not build for the host | The uncommitted work renamed `user/abitest/src/bin/t-*.rs` into `syscall/`+`integration/` and edited `vfs/ext4/*`, `vfs/tty.rs`; `cargo test --lib --target x86_64-unknown-linux-gnu` failed to compile | **Resolved** — finished and committed; the gate is green (`docs/notes/` §11.1.12) |
| V-13 | Memory knows about files: `mm` calls up into `vfs` | `src/mm/vma.rs` used to do `use crate::vfs::Inode;` (a frame-backed VMA named an inode), committed in eb4b337 after this audit. **Closed**: the trait it needed is `mm::vma::MappedObject` — three questions, no files — and the VFS answers it for its inodes through `vfs::MappedInode`. `mm`'s node for a mapping is now an object it can ask, and the merge rule (two adjacent mappings of one object become one maps line) is asked of the object rather than compared by `Arc` address, which a trait object cannot do without a downcast; for the four node types that are frame-backed - a `memfd`, a dma-buf, the framebuffer, a DRM dumb buffer - identity is unique per object, so it is the same answer as a value | **Done** (Phase 11, with Step C) |
| V-14 | The uevent bus reached up into `syscall` and `sched` | Found at the AF_PACKET/sound re-audit: `uevent.rs` used `crate::syscall::err` for its refusals and a `self_cred()` that read the task table (`crate::sched::current_real_owner`/`current_tgid`) — a service naming the ABI layer violated §9's own acceptance rule, and the task-table reach made the bus untestable in isolation | **Done** — the errno table moved to the crate root (`src/err.rs`, re-exported through `syscall`), and credentials/the preferred bind port id are now assembled by the caller `net::socket::task_identity` (allowed `net→sched`) and passed in as plain values; `uevent` compiles on the host with no upward edge |

**The dependency direction to aim for** (used as the acceptance criterion in Phase 11):

```
drivers, net, pci, rand, uevent        →  may use: hal, mm, sched, sync
        ↓
      vfs, sched                       →  may use: mm, hal, sync, blk, pci
        ↓
     syscall                           →  may use: vfs, sched, mm, net, drivers, hal
        ↓
       main                            →  may use everything

       hal                             →  may use: mm (the mapping vocabulary its
                                            paging trait speaks), boot (the record
                                            `install` takes)
   arch/<arch>                         →  may use: hal, mm's mapping vocabulary
```

`hal ↔ mm` is a deliberate cycle, not a leak: the paging trait says *what a
mapping is* in `mm`'s words (`Mapping`/`MapFlags`/`MapError`/`KernelSections`,
which `mm` owns because it owns the mapping plan), and `mm` names the HAL for the
one call that programs a device window it handed out. Stage 3 swapped it for the
old `arch ↔ mm` pair rather than adding to the count (`docs/notes/` §11.4).

The leaf crates (`crates/`, §1) sit below all of these and may use nothing in the kernel —
`blk` is named by `vfs`/`drivers`/`uevent` and names nothing back, and `link` by `net`.

with two hard rules: **nothing below `syscall` names `syscall`**, and **nothing outside
`vfs` names `vfs`'s concrete device types**. Both are measured: `cargo xtask depgraph` reports the
counts and fails when either grows (§6, `docs/notes/` §11.2 Step G). A third rule rides with them
from the HAL work (`docs/notes/` §11.4): **no layer outside `arch`/`hal`/`main`/`lib` names
`crate::arch::`** — an allow-list, now satisfied at zero; the S1–S4 stages behind it are §6's
ledger.

**A rename is one journal transaction, measured (§3.82).** A directory rename
edits two directory blocks, the child's first block and two inode records; the
driver records the blocks an operation touches (`Core::edits`), claims exactly
those out of the write-back cache at the operation's end
(`Cache::claim_dirty_blocks`) and writes them as one committed journal
transaction, refusing the operation (and handing the claims back untouched) when
the log cannot hold them. The pinned measurement found two reference-tool
defects on the way: the dirent rewrite wrote the inode number over the name's
first bytes, and the group's used-directory count never moved (descriptor offset
16, covered by its own checksum); both are part of the same item. Only
`rename_dir_into` is wrapped so far.

**A hard link and an unlink are each one journal transaction, measured
(§3.83).** Both are two-place edits - a directory block and the inode's
`i_links_count` (and, for the last name, the bitmaps/descriptor/superblock
through `free_inode`) - and both now open/close a `Core` operation so their
edits are claimed together and committed as one transaction. Without the
operation the calls return before any transaction exists (the log stays at its
old sequence) and a later write-back pass commits whatever slots the scan
finds; a last-name unlink needs seven payload blocks, which is why the pin's
fixture log is twenty blocks. `create`, `rmdir` and `create_tmpfile` are not
operations yet.

The same operation boundary covers a create. `Ext4Ino::create` names the fresh
inode's record, its bitmaps, the parent's link count and the directory entry in
one `begin_operation`/`end_operation` pair; an error inside frees the fresh inode
before the pair closes, so a failure leaves neither name nor allocation. The pair
is inert on a volume with no journal - there the cache's write-back pass is the
only durability mechanism and the old deferral stands - so the edit set reaches
the log as one committed transaction exactly where atomicity exists to be kept
(`docs/notes/` §3.84, item 409). `rmdir`/`create_tmpfile` remain named as the
next operations.

The same boundary covers `rmdir`: the parent's directory block and link count, the
child's record, the child's own directory block and both bitmaps are one
transaction, and the empty/kind validation stays before the pair so a refusal
leaves the directory untouched. A crash inside the pair is replayed whole or not
at all, which is what turns the two measured checker shapes - `未被连接的目录` and
`含有已删除或未使用的 inode` - into states the volume cannot be left in
(`docs/notes/` §3.85, item 410).

`create_tmpfile` closes the operation boundary over the allocation itself: the
unnamed inode's record, its bitmap bit and the group/superblock counts are one
transaction, so a crash leaves the whole unnamed inode or no allocation - never a
bitmap bit for a record nobody wrote (`docs/notes/` §3.86, item 411).

`symlink` closes the operation boundary over the link inode, its target bytes and
the name: one transaction, with the fresh inode freed inside the pair on an error
so a failed link leaves neither (`docs/notes/` §3.87, item 412).

The journal is a ring: `journal::plan` walks from `s_start` through `first ..=
maxlen - 1` and wraps to `first`, bounded by one turn of the ring. A transaction
whose descriptor sits on the last log block and whose data continues at block 1
replays - measured with e2fsprogs (`docs/notes/` §3.88, item 413). The driver's
own writer never wraps (it checkpoints each batch to `s_start = 0`), which is
named.

A `bigalloc` volume's allocation unit is the **cluster**: the block bitmap's bit
covers `blocks_per_cluster` blocks, the descriptor counts clusters while the
superblock counts blocks, every allocation zeroes its whole unit, and `i_blocks`
charges the unit - while the file's extents keep block numbers and only their
start block is cluster-aligned. The allocator, the free path and the extent
writer's intra-cluster reuse all take that unit, and the descriptor block is
derived from the superblock's position rather than the first data block
(`docs/notes/` §3.89, item 414).

A `fallocate` run is allocated but unwritten, and the promise a reader holds is
zeros; the writer keeps it by zeroing the block it initialises and splitting the
run into what is still unwritten around it, so a write publishes only the bytes
it covered (`docs/notes/` §3.90, item 415).

A 4 KiB-block `bigalloc` volume takes the same write path: the unit words are
read from the superblock, the bitmap bit covers 16 blocks of 4 KiB, the extent
writer reuses blocks inside an allocated cluster and the journal's blocks are
ordinary 4 KiB blocks, so a 70000-byte write commits transactions and takes two
clusters, and a journaled volume's log checkpoints between them
(`docs/notes/` §3.91, item 416).

The directory index is probed against the limit word the block records: a
1 KiB root holds 124 entries and an intermediate block 127, and an insert is
written into the leaf the index names for its hash rather than appended past
the end of a linear walk (`docs/notes/` §3.92, item 417).

The cluster unit is one derivation over both superblock size words, so the
same write path serves 2 KiB blocks with 16 KiB clusters (ratio 8) and 4 KiB
blocks with 1 MiB clusters (ratio 256); a sequential write charges whole
units because the bitmap bit and the intra-cluster reuse are unit-based
(`docs/notes/` §3.93, item 418).

A volume without the `extents` feature is a block map, and the same
`bmap_lookup`/`bmap_ensure` pair takes it: `i_block`'s twelve direct words,
then the single-, double- and triple-indirect blocks, every level walked and
charged the same way; a `bigalloc` volume cannot be block-mapped at all
(`mke2fs -O bigalloc,^extent` refuses) (`docs/notes/` §3.94, item 419). The
triple level is the format's last: its first block is logical 65 804, and both
halves descend and allocate through it (`docs/notes/` §3.95, item 420). On such
an inode the `huge_file` bit changes `i_blocks`' unit from sectors to filesystem
blocks, and every charge goes through one `block_units(flags)` (`docs/notes/`
§3.96, item 421). A same-filesystem rename of a non-directory moves the entry
itself (`Inode::rename_child`, one operation - §3.97, item 422): the inode, its
other hard links, its mode and its extended attributes survive, where the
syscall layer's copy path gave the new name a fresh inode. A rename whose
two names sit on two **known** filesystem instances is refused with `EXDEV` -
the answer the copy hid - through `Inode::different_filesystem`'s third value;
`None` still keeps the copy for a filesystem that has not named itself
(`docs/notes/` §3.98, item 423). A regular file's size is two on-disk words,
and a write past `u32::MAX` bytes moves the high one: the write path's refusal
is the format's ceiling - 32-bit logical *blocks* - not a size in bytes
(`docs/notes/` §3.99, item 424). A directory index's two levels are walked,
not treated as foreign: `largedir`'s `indirect_levels = 2` is the format's
bound, and the walk passes through the interior node it names
(`docs/notes/` §3.100, item 425). A `metadata_csum` volume's index blocks
spend eight tail bytes on the index's own checksum, so their limit words read
123/126 rather than 124/127: `csum_tail` is the block's, the index records it,
and an indexed directory is read **through** the index - the hash names one
leaf, and its own `dx_tail` fold is never assumed for the leaf's trailer
(`docs/notes/` §3.101, item 426). The first inode taken from a group whose
descriptor still says its inode bitmap/table are uninitialized lays the group
down - bitmap zeroed with its padding set, table zeroed unless promised, the
flag cleared and the descriptor re-checksummed - because `mke2fs` leaves most
groups virgin and a name in one that still says so is what e2fsck refuses
(`docs/notes/` §3.102, item 427). The same is true of the **block** bitmap
(`bg_flags` bit 1): a virgin group's bitmap reads as zero, so the first block
taken from it was the group's own bitmap block until `alloc_block` learned to
lay the group down first - its own bitmaps and inode table, a flex's members,
and the superblock/descriptor reserve a backup group carries, with every bit
past the volume's last block set as padding (`docs/notes/` §3.103, item 428).
The index's entries name their children by the child's **minimum** hash - the
hash of the first name in the child's first leaf - and a split keeps that
invariant: the entry that named the old half is left alone, the new sibling is
keyed by the first hash that moved, and a full node one level below the root
lifts its split into the frame above it (`docs/notes/` §3.104, item 429). The
walk carries every frame it descended; a one-frame `Option` was the shape of a
one-level tree and silently named a leaf's parent's parent as the frame a leaf
split belonged to.
The same walk and the same split work one level below the root on a
`metadata_csum` volume, where every index block spends eight bytes on its own
`dx_tail` (root limit 123, node 126): the tail is written from the limit the
block records, so the split needed no second mechanism, and a real two-level
checksummed image - built by hand, since names alone reach only the root's
second entry - walks, splits and passes `e2fsck -fn` (`docs/notes/` §3.105,
item 430).

An index page's `dx_tail` is now **checked** before it is walked: the fold
(`crc32c` of the seed, the directory's inode and generation, the header and the
used entries, then `dt_reserved` and a zero word) reproduces every index block
on the probe images and the driver's own stamps, and a page whose tail disagrees
is refused with `EUCLEAN` rather than treated as a tree (`docs/notes/` §3.106,
item 431).

A virgin group's block bitmap is laid down in the unit that bitmap counts: blocks
on an ordinary volume (§3.103) and **clusters** on a `bigalloc` one, where the
descriptor's free count is already net of the clusters the group's own metadata
touches and the mask is built from the same marked blocks (§3.107, item 432).
A full one-level index root grows a second level: its entries become two
interior nodes (each keyed by its subtree's minimum hash, §3.104) and the
root page is rewritten one level higher - and written back as part of the
split, because a root left unwritten made the next probe split it again for
ever (`docs/notes/` §3.109, item 437).

A group is a whole number of allocation units, at most the standard eight
per KiB: the exact count is `mke2fs`'s, and a volume at the format's 256 MiB
cluster ceiling steps its group down to 8184 units, so the superblock check
and the group-bitmap checksum length follow the tool's count rather than the
usual answer (`docs/notes/` §3.110, item 438).

A backup group's superblock copy is already excluded from its descriptor's
free count, so laying a virgin backup group down must count that copy as
"already netted" rather than as newly consumed - and a group whose block
bitmap is still `_BLOCK_UNINIT` has no written map to check against
(`docs/notes/` §3.111, item 439).

A flex leader's own metadata is inside its range, so a "virgin leader" is
not a layout any valid volume carries - e2fsck refuses it - and the driver's
leader accounting is defensive arithmetic, not a contract (`docs/notes/`
§3.112, item 440).
