# MPOS Roadmap

**A functional report**: what MPOS is, phase by phase, and what each phase serves — the
objectives, the status board, and what is next. It is not a bug list: a defect or a missing
capability is [**`docs/BUGS.md`**](BUGS.md)'s, one row each, with the fix order.

Every measurement, gate run, lesson and trap behind a claim here lives in the
[`notes/`](notes/index.md) evidence library, which is where a design decision's reasoning belongs.
Read this file to know *what the kernel is and what to do next*; read `notes/` to know *why the
code is the way it is*; read `BUGS.md` to know *what is broken*. A `(§N)` pointer on a line here
names the section that carries that item's evidence; routing is [`notes/index.md`](notes/index.md).
An item whose evidence has not been written down says *(no evidence file yet)* — that is the
roadmap's debt against the notes, not a pointer into them. Each line is a conclusion plus its
pointer: what it *does* and how it was measured stays in `notes/`, and the item-by-item log the
roadmap used to carry inline is [`notes/archive/roadmap-history.md`](notes/archive/roadmap-history.md).

Legend: `[x]` done · `[~]` partial · `[ ]` todo · *(blocked: …)* = needs a prerequisite first

---


## Status board

One-glance status of the whole roadmap.

**Real-machine adaptation (2026-12, the "what does a real board still need" list)**

- [x] ACPI tables beyond RSDP/XSDT — FADT/MADT/HPET/SPCR and `_S5`, with the x86_64
- [x] IOAPIC with MADT interrupt-source overrides, the 8259 kept as the tick's
- [x] SPCR console discovery (COM1 fallback; the walk allocates nothing, so it runs
- [x] x2APIC, falling back to xAPIC when `EEXD` is absent *(no evidence file yet)*
- [x] PS/2 i8042 keyboard published on `/dev/input` beside the virtio one
- [x] ACPI S5 power-off (`mpos_acpi_s5`), QEMU still leaving by `isa-debug-exit`
- [x] NVMe namespace as `/dev/nvme0n1` (block major 259), `t-nvme` measuring it (§15.40)
- [x] HPET as the wall clock (`since_boot_nanos` reads its main counter; the PIT stays (§15.41)
- [x] GOP framebuffer (the loader reads GOP into `KIND_FRAMEBUFFER`, the screen (§15.44, §15.49)
- [x] aarch64 device discovery from the device tree (the tree's serial, GIC and (§15.45)
- [x] aarch64 GICv3 (`gicv3.rs`: distributor + per-CPU redistributors, `ICC_*_EL1` system registers; **the gate machine is now `gic-version=3`**, so every aarch64 run exercises it, §15.46)
- [x] aarch64 EL2 entry/demotion (the gate's firmware now hands over at **EL2**: (§15.53)
- [x] aarch64 `FEAT_RNDR` (Arm's FEAT_RNG) entropy — `RNDRRS` wired; the gate's (§13.35, §15.43)
- [x] USB xHCI + HID (QEMU's `qemu-xhci` + `usb-kbd` on the x86 gate; a boot (§15.51)
- [x] e1000/e1000e (Intel 8254x as `eth0`; the x86 gate now runs on this part, (§15.47)
- [x] SDHCI/eMMC (the gate's x86 image is an eMMC on a QEMU SDHCI controller, (§15.48)
- [x] SMP tier 1 - `SpinLock`, per-CPU registry, boot id, APs into long mode, a broadcast wake every core answers (§15.52
- [x] Cross-core shared state: the 42 `Mutex<RefCell>` statics a syscall path can reach are private (§17)
- [x] The lock model is written down and the type layer closes its holes: `critical_section` = this (§17)
- [x] The field tier is `Locked` too, so a per-socket or per-device record a user task can reach from any (§17)
- [x] The mask is not a lock anywhere a second core can reach the datum, and the sweep now says so: (§17)
- [x] Two cores can write the console without the other's bytes landing in the middle of a line: a (§17)
- [x] A TLB shootdown reaches a **busy** core: the request is a per-core flag served at the scheduler's (§17)
- [x] A wake names the idle cores that may run the task, not just its home core and the waker - the (§17)
- [x] A task that never called `sched_setaffinity` runs on every core the machine brought up, as (§17)
- [x] A page-table edit on one core now names the others: `flush_if_active` keeps its own flush and adds (§17)
- [x] A narrowed affinity mask moves the task standing on the old core: (§17)
- [x] The `critical-section` crate itself is replaced by `crates/irq`: the mask is an (§17)
- [x] P1 Syscall completion — epoll · timerfd · 67/68 other calls (§1)
- [x] P2 Signal delivery — frame · mask · siginfo · interruptible waits (§2) — with
- [x] a signal is sent by someone who may send it — `kill`/`tkill`/`tgkill`/`rt_sigqueueinfo` (§2.6)
- [x] a number names a process or a thread, as the door says — a `kill` number names the (§6.77)
- [x] a child inherits its parent's signal dispositions — `fork`/`clone` copies the (§2.7)
- [x] a write to a broken channel is `EPIPE`, and the `SIGPIPE` behind it — a pipe, a (§4.1)
- [x] P3 Filesystem — hard links · locking · timestamps · perms · /proc (§3) — with
- [x] 4.1 AF_UNIX — both socket types, with per-message credentials and fd passing; the (§4.1, §7.9)
- [x] 4.2 ICMP — raw socket, complete-packet delivery, `IP_RECVTTL` (§4.2)
- [x] 4.3 TCP — loopback, listener, and the six options; a stream's `SO_RCVBUF` is its receive (§4.3)
- [x] 4.4 Netlink write side — `ip addr`/`route`/`link` applied live (§4.4)
- [x] 4.5 `AF_PACKET` — link layer as a socket, userland DHCP can ask; both types served — (§4.5)
- [x] anonymous demand paging — a `mmap` is an address space; `mincore` reads the page tables (§5.1, §5.2)
- [x] 5.1 Shared anon `mmap` — aliased frames cross a plain `fork` (§5.1)
- [x] 5.2 `madvise` — `MADV_DONTNEED` releases and refills; deliberate no-ops say why (§5.2)
- [x] 5.3 `process_vm_readv`/`writev` (§5.3)
- [x] 5.4 the exec image is demand-paged — a file-backed image's segments are VMAs over the (§5)
- [x] 5.8 a VMA merge asked the mount table under the VMA lock — `FilePages::identity` (§5.8)
- [x] 5.9 lock classes are enforced at acquisition — `mpos_spin::enter_class`/`ClassGuard` (§5.9)
- [x] 6.1 ptrace (§6.1) · [x] 6.2 real rlimits incl. NOFILE/STACK (§6.2) · [x] 6.4 identity/cap calls, threads via `clone(CLONE_THREAD)` (§6.4)
- [x] teardown at exit, not at reap (§6, R.15)
- [x] a thread is its group's child — its parent is the group's parent, its death notifies nobody, (§15.85)
- [x] a group's death is its last thread's — a worker's `exit_group` is reaped as the leader, a (§15.86)
- [x] a machine with no room for another task refuses, it does not die — `alloc_slot` answers (§6.81, §6.80, §6.84)
- [x] a dead child's status is kept until it is collected — the store of exit records is as wide (§6.82)
- [x] a pidfd names a process, not a number — `pidfd_open` records the slot **and** its tenant (§2.6, §6.8)
- [x] a number handed to a syscall is read in the caller's namespace — inside a pid namespace (§6.91)
- [x] an affinity mask is a request about a number, so the number is resolved first — (§6.92)
- [x] `setpriority` asks whose task, and says so with two different errnos — no arm of (§6.94, §6.93)
- [x] `RLIMIT_NICE` and `RLIMIT_RTPRIO` read `0/0`, the way Linux answers them — the two rows sat (§6.94)
- [x] `getrusage` serves all three `who` values, and the third is the thread's own CPU — `RUSAGE_SELF` (§6.95)
- [x] `/proc/<pid>/stat`'s CPU fields carry the CPU the kernel charges — fields 14-17 (`utime`, (§6.95, §6.96)
- [x] the clock family says what it delivers, and the coarse clocks are coarse — `clock_getres` (§6.97)
- [x] the two CPU-time clocks are CPU time, not machine uptime — `CLOCK_PROCESS_CPUTIME_ID` and (§6.97, §6.99)
- [x] `/proc/loadavg` and `sysinfo.loads` report the load average Linux computes — both doors printed (§6.98)
- [x] `/proc/stat` is counters, and the lines a monitor parses exist — the file printed the machine's (§6.100)
- [x] `/proc/<pid>/stat`'s nice pair are the stored nice, not two literals - fields 18/19 read (§6.101)
- [x] `/proc/<pid>/stat`'s four signal words are the kernel's sets - fields 31-34 (`signal`, (§6.102)
- [x] `vsize` and `statm`'s total are the address space, not the resident set - `/proc/<pid>/stat`'s (§6.118)
- [x] `starttime` is the moment the task was made — field 22 was the literal `0`, so `ps` computed (§6.104)
- [x] `getrusage`'s switch counters are the switches the scheduler took — `ru_nvcsw`/`ru_nivcsw` (§6.105)
- [x] `/proc/<pid>/status`'s mask and switch lines are the kernel's — six lines were literals (§6.102, §6.105, §6.106)
- [x] `/proc/<pid>/status`'s identity lines are the kernel's — `Umask`, `TracerPid`, `NoNewPrivs`, (§6.107)
- [x] `/proc/<pid>/status`'s `Groups:` line lists the supplementary groups — it was a bare tab for (§6.108)
- [x] `/proc/<pid>/status`'s four `Vm` lines are four different books — they were one `rss_pages` (§6.109)
- [x] `/proc/<pid>/status` counts `FDSize` and `SigQ` instead of printing `64` and `0/64` — (§6.110)
- [x] `/proc/<pid>/stat`'s field 25 (`rsslim`) is the task's `RLIMIT_RSS` soft row, not a literal (§6.111)
- [x] `/proc/<pid>/stat`'s field 52 (`exit_code`) is the encoded `wait4` status of the zombie, not (§6.112)
- [x] `getrusage`'s `ru_maxrss` is the resident-set high-water mark, not a literal `0` — Linux (§6.105, §6.109, §6.113)
- [x] the seven `sched_*` doors read `pid` as Linux's signed 32-bit `pid_t` — (§6.114)
- [x] the five buffered `sched_*` doors check their buffer **before** the pid (§6.114, §6.115)
- [x] the two `sched_*attr` doors negotiate a 32-bit `size`/`flags` word — Linux 7.2.14 reads (§6.116)
- [x] a death belongs to the parent that had it — the record of an exit outlives the task, so it (§6.90)
- [x] **a pid number is a promise, and here it is the task slot** — a number I held for a child I (§6.89, §6.121)
- [x] a pidfd can fetch a descriptor — `pidfd_getfd` duplicates the target's **open file (§6.9)
- [x] the door that names its own child — `clone3` (435) serves a versioned (§6.10, §6.26)
- [x] an anonymous descriptor has no file type — `eventfd`, `timerfd`, `signalfd`, (§6.11)
- [x] an eventfd's write wakes the pollers parked on it — `epoll_wait`/`poll`/ (§3.12)
- [x] a timerfd's expiration reaches an `epoll_wait` park — its readiness is the (§3.13)
- [x] 6.3 Namespaces - **all eight of `namespaces(7)`'s kinds served**, each with its pin (§6.3
- [x] inotify · [x] `memfd_create` (§7 Stage 3) · [x] xattrs — `user.*` is stored on the memory filesystems (`ramfs`/`tmpfs`) and charged to the mount's room, every other namespace and every filesystem with no store refused by name (items 132/139, §3.15/§3.20)
- [x] POSIX message queues — `mq_open`/`mq_unlink`/`mq_timedsend`/`mq_timedreceive`/ (§6.12, §6.13, §6.14)
- [x] the kernel keyring — `add_key` (248), `request_key` (249) and `keyctl` (250) (§6.30)
- [x] `fanotify_init`/`fanotify_mark` (300/301; 262/263 aarch64) — the (§3.9)
- [x] the extensible `clone` door — `clone3` (435) with a versioned argument (§6.10)
- [x] `process_madvise(2)` (440) — the pidfd family's last door, served on a host (§6.28, §6.8, §6.9)
- [x] `userfaultfd(2)` (323/282) — the fault becomes a message and the answer is the (§6.33)
- [x] `rseq(2)` (334/293) — the legacy 32-byte registration, served: the id words (§6.35, §6.77)
- [x] `close_range(2)` (436) — a span of descriptors, closed or marked: measured on (§3.10)
- [x] `mseal(2)` (462) — a span sealed against unmapping, resizing and (§5.5)
- [x] `futex_waitv(2)` (449) — several futex words, one sleep: up to 128 waiters,
- [x] `futex_wake(2)`/`futex_wait(2)` (454/455) — the futex2 pair: one 32-bit word, a bitset in `mask`, an absolute deadline per wait; the flag word requires `SIZE_U32`, a wide mask or wide `val` are `EINVAL`, `futex_wake`'s `int` `nr` caps the answer, and the node/policy words Linux serves are `EOPNOTSUPP` here (§6.34, item 119)
- [x] `futex_requeue(2)` (456) — move sleepers from one word to another: the same (§6.36, §6.29)
- [x] `open_tree(2)` (428) / `move_mount(2)` (429) / `mount_setattr(2)` (442) — (§3.16, §3.11)
- [x] `statmount(2)` (457) / `listmount(2)` (458) — the mount table reading (§3.14)
- [x] real-time signals `32..=64` — queued with per-copy `si_value`, bounded by the target user's `RLIMIT_SIGPENDING` (a full `sigqueue` is `EAGAIN`, `kill` drops and answers 0) (§2.3)
- [x] POSIX timers 222–226 — routed, tick-scanned, musl's `SIGEV_THREAD_ID` shape works; the table is the **thread group's** now, so a worker's timer outlives its maker, any thread may arm/delete it, a process-directed expiry lands on the process, a `fork` child inherits none of it, and a zombie leader's group keeps them (§2.11, item 128)
- [x] `io_uring_setup`/`enter`/`register` (425/426/427) - the ring ABI is **served** to Linux's measured layout (§6.1
- [ ] [~] 7.1 Display — `/dev/fb0` + DRM/KMS nodes, dumb buffers, atomic commits, PRIME both ways; weston-on-GL in software; no EDID-driven modes (§7.1, §7.4)
- [x] a boot that draws no window attaches the 2D card — `run --mode terminal` and file-log boots no longer take the configured GL card, so QEMU creates no host GL context for a boot that shows nothing and its Mesa `egl_cleanup` teardown no longer turns the guest's exit 33 into SIGSEGV; windowed `mirror`/`gui` keep the GL card (§7.4i, item 465)
- [x] 7.2 Input — virtio-input evdev, capability ioctls, `/dev/input/eventN` + uevents (§7.2)
- [x] 7.3 AHCI/SATA — second disk named under its own driver, pinned by `t-ahci` (§7.3)
- [x] `/dev/uinput` — a virtual input device from userspace, with its node and `add` uevent (§7.2)
- [x] the `/dev` node set is assembled by the drivers that own it (§7.5)
- [x] configuration space over MMIO (ECAM/MMCONFIG), refused unless both mechanisms agree (§7.6a)
- [x] **the window's other 3840 bytes**: a function publishes `dev->cfg_size` — 256, or the (§7.6)
- [x] **the second machine's configuration space too**: aarch64 declares `mpos_pci_config` now (§7.6)
- [x] peer credentials + fd passing · libinput classification · device discovery · `wl_shm` buffers · framebuffer present · DRM/KMS surface (§4.1, §7.1, §7.2)
- [x] the screen has an owner — `VT_SETMODE` negotiation, revocable DRM master (§7.1, `t-seat`)
- [x] the VT mode struct is Linux's, and the private dialect that hid a seat manager's promise (plain `0x5601`/`0x5602`, `__s16` signals, `VT_AUTO`/`VT_PROCESS` the right way round; §7.1d, item 126, `t-seat`)
- [x] the switch lock and the acquire ack — `VT_LOCKSWITCH`/`VT_UNLOCKSWITCH` (machine-wide, `CAP_SYS_TTY_CONFIG`), `VT_RELDISP(VT_ACKACQ)`, and `VT_WAITUNTIL` removed from `0x0c` where Linux has `VT_UNLOCKSWITCH` (§7.1e, item 127, `t-seat`)
- [x] `VT_OPENQRY`/`VT_DISALLOCATE` — a console's allocation answers Linux's state machine (`0` no-op, `EBUSY` for the screen/a held/an unallocated console, `ENXIO` above `MAX_NR_CONSOLES`, `0` once for an allocated idle one; §7.1f, item 130, `t-seat`)
- [x] seatd survives a re-run; Mesa GBM+EGL+GLES in software; parked evdev readers woken by the service task; `EVIOCGRAB` per-owner (§7.1, §7.2, R.7)
- [x] the aarch64 GL path's EL0 traps answered — `t-el0-sysreg` (§15.36)
- [x] the session environment — `XDG_RUNTIME_DIR` ships in the shared `core/` overlay, so both machines' login shells have it (R.7's gap, closed by §15.36/§15.37)
- [x] weston's EL0 write fault above its stack — resolved by `resolve_stack_growth` on the aarch64 EL0 data-abort path; the desktop comes up whole (R.7, §15.36)
- [ ] [~] the cursor plane drives a host pointer: the card, the queue, the transfer, the read-back and the aliasing are all cleared by weston-free probes, and the image's emptiness is now **measured at its source** — an interposer logging `gbm_bo_write`'s own input reads `buf=00000000…`: weston writes 16384 zero bytes and the write faithfully copies them. `gbm_bo_write` also only fires when the sprite changes, so a session where desktop-shell never comes up shows no write at all. Controls: a magenta block bound by a weston-free probe reaches the host (`nz=3072`); write-only mappings (`PROT_WRITE` alone, which is what weston asks for) alias across processes; every handle slot works; a plain process's `gbm_bo_write` lands. Remaining: weston's own cursor image, which it writes as 16 KiB of zeros into an object Mesa does not make the plane's backing — the epoll report fix that completed desktop-shell's startup does not touch it (§7.4, R.7)
- [x] epoll reports `revents & interest`: `EPOLLRDNORM` used to be set beside every `EPOLLIN`, so `weston-desktop-shell` — which registers its timerfd for `EPOLLIN` alone — printed `unexpected timerfd events 41` (hex) for every expiry, never read its timer and never finished starting up. Fixed in `vfs::epoll::report`; pinned by a timerfd case in `t-epoll` and by three host tests whose expectations were themselves the bug (§1.1)
- [x] the framebuffer console survives a `SIGCHLD` on a timer tick: the tick stub's frame-corruption diagnostics called `force_serial()`, and a trap-door signal delivery moves `rip`/`rsp` on purpose, so every such delivery pulled a `--mode mirror` boot's console off the framebuffer for good (`grids_live()` false, `paint_grids_if_live` silent) and the window froze on the last line painted - measured `live=true` at heartbeat 32 then `live=false` from 64 on, no `paint_vc_if_live` at all, `Alt+F2` changing nothing. `deliver_at_trap` records the frame it planted and the stub stays quiet about exactly it; neither diagnostic hijacks the console (§8.0.20)
- [x] the input-device monitor binds: libudev attaches a monitor's subsystem filter as a kernel BPF program inside `udev_monitor_enable_receiving`, and the `SO_ATTACH_FILTER` refusal it used to get read as "failed to bind the udev monitor" - no seat, no input devices, no compositor backend, and a `libgallium` `SIGSEGV` on the way out. The option is accepted and not run now (the subscriber narrows a superset itself); `weston` exits 0 and associates `event0..event3` (§3.123)
- [ ] [~] 3D / virgl / venus (`DRM_VIRTGPU_*`) — served and pinned, and *negotiated* on a (§7.4)
- [x] the sysfs side of a DRM node's identity — the node's own **devpath** is a child of the (§7.4)
- [x] the socket a compositor binds; `GETRESOURCES`' two-call idiom; property shapes (§7.4)
- [x] DRM sync objects incl. timeline flags, measured on the real card (§7.4, `t-drm-sync`)
- [x] the lease family with `drm.h`'s request numbers; legacy KMS queries refused by name; cursor plane driven (§7.4, `t-drm-lease`, `t-drm-args`)
- [x] `/proc/<pid>/maps` — three sources, two named divergences (§7.4, R.6); and the
- [x] niri booted end to end on the 3D card: the card negotiates its cap sets so (§7.4)
- [x] a resource is nameable by the context that names it: `EXECBUFFER` attaches what its (§7.4)
- [x] and the frame reaches the display the way Linux's does: a compositor's framebuffer is
- [x] and the client's resources are *created* the way Linux creates them: on a card that
- [x] a framebuffer is the description's object, and it has no properties: Linux's (§7.4)
- [x] the picture itself, in the window: **kmscube's cube and weston's desktop are both visible on (§7.4)
- [ ] [~] niri's own picture: both named leads are **measured and closed** — the buffer chain is (§7.4)
- [ ] [~] the property families a compositor finds by name — four built, three deliberately absent (§7.4, `t-drm-props`)
- [ ] [~] the DRM surface a wlroots pixman compositor needs — in place, never booted (§7.4)
- [x] the renderer Mesa picks: **virgl**, measured on the current tree (Mesa 26.2.5, GLES (§7.4)
- [ ] [~] 8.0 allocation-failure panic — reproducing case fixed, tmpfs budget landed; a demand-paged fault with no frame now answers Linux's OOM kill (`SIGKILL`, the group; a 4 MiB frame reserve pays for the death) instead of reading as `SIGSEGV` (§8.0.1, item 133); the global allocator's own `Vec` growth still panics: measured (`socket`/`pipe`/`mmap`/`fork` succeed under a 64 MiB cap by overcommit, pressure on accounted objects is a scope-wide `SIGKILL`, an accounted limit is `ENOMEM`), and the kill-from-the-allocator design rejected because its null is reached under a caller's borrow and its death path allocates; the death now prints which request it died of (`mm::exhaustion_line`, item 141, §8.0.2), and the one user-steerable store that had no bound — the VMA table — is a tree with Linux's 65 530-mapping ceiling now (item 136, §10.11), and that ceiling is `/proc/sys/vm/max_map_count`: a file the next `mmap` is answered against, its `0644` enforced on the write so an unprivileged caller is `EACCES` (item 137, §10.11a). The `chmod` that used to answer 0 on such a node is Linux's `EPERM` now (item 138, §3.17: procfs's inodes have no attributes, which is the node's answer and not a permission one, so root reads it too); the other two attribute doors followed (item 140, §3.19): a `/proc/sys` file refuses the owner with `EPERM` for root too and drops the timestamps, a pid directory refuses both, a device node and a sysfs directory drop them while an ordinary user's word is `EACCES`/`EPERM` by the reported mode; per-process ownership closed too (item 143, §3.22): a `/proc/<pid>` directory carries the process's own ids, its `status`/`fd` go back to root's for a process that made itself un-dumpable, and `status`'s `Uid:`/`Gid:` lines print the four ids; sysfs's word is a store now too (item 144, §3.23): root's `chmod`/`fchmod` writes it and the next `stat` reads it, an ordinary user's is `EPERM` and a write descriptor on a read-only attribute is `EACCES`, and the `open`-time refusal of a read-only attribute is Linux's too now (`EACCES` for root as well, because the rule is the node's write *method*; item 146, §3.25). The memory filesystem's room is its option string's now — `size=`/`nr_inodes=` as measured on Linux (`ENOSPC` at either, a name counted against the inode ceiling, the value refused at the `fsconfig` call that carries it, `size=N%` a share of memory), so the store that keeps a mount from reaching the allocator is a number the caller chose (item 139, §3.18), and that number covers everything the mount keeps — the attributes its inodes hold (item 139, §3.20) and now the names its directories hold (`ENOSPC` past it; item 140, §3.21); and the pty line-discipline input is bounded as its last user-steerable store: `INPUT_MAX` is Linux's measured raw-mode ceiling (20480, `EAGAIN`), canonical is capped at 64 KiB (named divergence), a full queue parks a blocking master write / answers `EAGAIN` under `O_NONBLOCK`, and console input that cannot wait drops the byte (`t-pty`, host test; §8.0.26). The DRM property-blob store is bounded in aggregate too: `MAX_BLOB` already bounded one request, and `MAX_BLOBS = 64` live client blobs / `MAX_BLOB_BYTES = 16 MiB` now bound the store, answering `ENOMEM` past either; the counterfactual that removes those ceilings reddens exactly its two `t-drm-props` claims (§8.0.27), and the mount table has Linux's `fs.mount-max` shape now - a per-namespace ceiling (`DEFAULT_MOUNT_MAX` 100 000) read and written through `/proc/sys/fs/mount-max`, enforced before every mount push with `ENOSPC`, pinned by a host test and `t-mount-max` on both machines (§8.0.28); and the open file descriptions have Linux's two ceilings now - a machine-wide `fs.file-max` of 65 536 live descriptions (`ENFILE` past it, `file-nr` for the count) and a hard `RLIMIT_NOFILE` of 262 144 that `setrlimit` may not lift (`EPERM`), pinned by a host budget test and `t-file-max`'s ten claims on both machines (§8.0.29); and the epoll interest lists are charged against Linux's machine-wide `fs.epoll.max_user_watches` (65 536 live entries, `ENOSPC` past it) with per-list `MAX_WATCHES` unchanged - a host budget test and `t-epoll-max` on both machines pin the ceiling, the live count's release on `DEL`, and the `ENOSPC` answer (§8.0.30); and the DRM completion-event queue is bounded at 64 pending slots (queued plus the reservations a commit holds) - a commit past it answers `ENOMEM` before moving a pixel, a read releases its slot, and the queue's room is reserved with `try_reserve` - pinned by a host budget test and `t-drm-events` on both machines (§8.0.31); and the network-namespace registry - the one `Vec` that never freed a stack, because a net namespace's identity is a bare number - has a machine-wide creation ceiling now (`NET_NAMESPACE_MAX` 64, `/proc/sys/user/max_net_namespaces`, `ENOMEM` before any other namespace kind moves), pinned by a host budget test and `t-netns-max` on both machines (§8.0.32); and the POSIX message-queue registry has Linux's row ceiling now - `fs.mqueue.queues_max` (`DEFAULT_QUEUES_MAX` 256, writable at `/proc/sys/fs/mqueue/queues_max`), a new queue past it answers `ENOSPC` while an existing name still opens - pinned by a host registry test and `t-mqueue-max` on both machines (§8.0.33); and the DRM lessee book is bounded by the lease files that exist now - a closed lease no longer leaves its id (and the `Arc` that kept its object list alive) in the master's table for the rest of the boot, so a `CREATE_LEASE`/`close` loop reclaims its row instead of growing the table - pinned by a host `LeaseBook` test and `t-drm-lease`'s three new claims, the counterfactual leaving 64 closed leases in `LIST_LESSES` (§8.0.34); and the pty pair registry reclaims a pair when its last descriptor closes - the map holds weak handles pruned on every lookup, the six virtual consoles stay strongly held for the machine's life, and `allocate_dynamic` reuses a freed number instead of spending a monotonic counter - pinned by two host `vfs::pty` tests and `t-pty`'s `/proc/sys/kernel/pty/nr` claim, the counterfactual counting `before 12, after 20` over eight open/close rounds (§8.0.35); and the route-netlink session table has the close hook it never had - a closed socket's row (and the port id it held) goes with its last descriptor, so the same `nl_pid` binds again instead of `EADDRINUSE`, and each session's answer queue is charged against Linux's measured `212992`-byte `SO_RCVBUF` with a one-shot `ENOBUFS` - pinned by two host `AnswerQueue` tests and `t-rtnl-max`'s three claims on both machines, the counterfactual leaking the row and draining past the budget (§8.0.36); and the socketpair's SCM_RIGHTS queue is charged against Linux's measured 212 992-byte receive budget (768 bytes per handover plus 8 per descriptor), so the data-less send loop - the shape that spends no pipe bytes, and this kernel's recorded divergence from Linux, which queues nothing - stops with `EAGAIN` at 274 entries instead of growing the heap, a read returns room, and a blocking send parks - pinned by two host pipe tests and `t-scm-max`'s six claims on both machines, the counterfactual running both loops to their 1000-send limit (§8.0.37); and the inotify watch registry retires a closed instance's rows before the add path reads the cap, so a program that adds watches on live targets and closes its descriptor no longer leaves them holding the system-wide `fs.inotify.max_user_watches` allowance and refusing every later add with `ENOSPC` (Linux returns the charge in `inotify_release`, measured `watch-charge-reclaimed=true` with the ceiling at 2) - pinned by the host `vfs::inotify::tests::the_add_path_retires_a_closed_instances_watch` and `t-inotify-limits`'s `dead 32, reclaimed true` claim on both machines, the counterfactual counting two rows for one key and refusing the guest's probe for 300 attempts (§8.0.38); and a user namespace takes no owner-table row now - its owner is the parent the object already carries, and the row that used to be written was never read while it kept every replaced namespace in a chain alive - and both creation doors are bounded by Linux's `/proc/sys/user/max_user_namespaces` (machine-wide and counting creations rather than per-uid live objects; 1024 here, `ENOSPC` past it), after measuring Linux serve two live namespaces through `unshare` and two through `clone` and refuse the next at a ceiling of 2 - pinned by host `a_user_namespace_is_not_registered_with_an_owner` (`left: 2, right: 0` without the fix) and `a_released_place_is_not_charged_to_the_budget`, and `t-userns-max`'s seven claims on both machines, the counterfactual reading `got 0, made 8` and clone `got 0` (§8.0.39); and the file-lock table - one global `Vec<Lock>` that every `fcntl(F_SETLK)` on a non-overlapping range grows, with no ceiling for a live task - is bounded at `MAX_LOCKS = 4096` with Linux's `ENOLCK`, an unlock always served so a caller at the ceiling can free a row and retry, and a blocking request at the ceiling refused instead of parked; the audit also found `prune_dead` asking `snapshot(l.pid)` as if the stored task id were a pid number, which pruned nearly every row on every request (so the table never grew) and could miss a live holder - it now asks `task_alive(TaskId(pid))` - pinned by a host `room_for` test and `t-lock-max`'s `got 37, made 4096` / `freed true, again 0` on both machines, the counterfactual running to its 8192-attempt bound with `got 0, made 8192` (§8.0.40); and a closed DRM description now gives its GEM handles and its 3D context back - `master_closed` calls `release_handles` (the handles collected under `STATE` and released through the same `destroy_handle` `GEM_CLOSE` uses) and `context_closed` (the row removed from `mpos-gpu`'s host-tested `contexts` book, and a `Job::ContextDestroy` queued for a context the device made), so an open/create/close loop no longer leaves 64 handle slots full of guest frames (`RESOURCE_CREATE` allocates every page before the command) or a `CONTEXTS` row for a reusable `ofd` address to inherit - pinned by three host `contexts` tests, the test kernel's `drm.a_closed_description_leaves_no_context` (the `master_closed` wiring), and `t-drm-close`'s 96 rounds on both machines, the counterfactual making 64 of 96 and answering the 65th `ENOSPC` (`made 64 of 96, last -28`) while the kunit case reads `the context row outlived the description that made it` (§8.0.41); and the owner table's rows for mount, IPC, PID, UTS and time namespaces go when the namespace does - each row now carries a type-erased `Weak` to the object and is swept before every mint and lookup, the five constructors the scheduler calls attach it in one place (`fresh_uts`/`fresh_pid`/`fresh_time`, with `IpcNs::fresh` and `MountTable::copy` doing the same inside), and the network kind's permanent row stays bounded by `NET_NAMESPACE_MAX` - so an `unshare(CLONE_NEW*)` loop no longer grows the table by a row per call, pinned by host `a_dead_namespace_takes_its_owner_row_with_it` (counterfactual `left: 1, right: 0`) and the test kernel's `vfs.a_dropped_namespace_leaves_no_owner_row` driving the five scheduler arms (§8.0.42); and a cgroup namespace is an object with its own minted number now, not a root looked up in a global path-keyed cache - so two `unshare(CLONE_NEWCGROUP)` calls from one group are two namespaces as they are on Linux (measured: two unshares from one group read two `ns_common.inum`s, and a fork reads the second), and the map that kept one path row per distinct view-root a boot ever saw is gone, with `fork`/`clone` sharing the object, `setns` joining the descriptor's, and the owner row reclaimed by §8.0.42's weak handle - pinned by host `two_cgroup_namespaces_from_one_group_are_two` and `t-ns-cgroup`'s "a second unshare from the same group is a second namespace" claim, the counterfactual restoring the path-keyed identity reddening exactly it (§8.0.43); and a key's quota is returned when the key is invalidated or its holding task dies - each key remembers the uid it was charged to (a chown and an update do not move the charge, Linux's `key->user`), `INVALIDATE` removes it from the table and refunds it, and a process exit computes reachability from every surviving ring so it frees what no one else can reach while a forked child's inherited session ring survives - pinned by three host reclaim tests and `t-keyctl`'s two claims (a child of nobody fills its 200-key quota and a second child of the same uid gets it back after the first exits), the counterfactual keeping the old lifetime reddening exactly that claim (§8.0.44); and a POSIX-AIO context dies with the process that made it - the machine's eight-context table (`MAX_CONTEXTS`) had no owner, so a program that `io_setup` eight times and exited spent it for the rest of the boot, and the context now carries its group's id and goes with that group's last exit or its `exec` (Linux's `exit_aio` in `__mmput`, measured off `/proc/sys/fs/aio-nr`: back to baseline after the holder exits and after it execs) - pinned by host `a_groups_contexts_go_with_the_group` and `t-aio`'s exit and exec claims on both machines, the two counterfactuals reddening the exit claim (`-1`) and the exec claim alone (`256`) (§8.0.45); and the SysV message store has a machine ceiling now - `msg_qbytes` bounds one queue and `MSGMNI` one namespace, and they multiply by the IPC namespaces a boot can pin while `qbytes` counts no zero-byte message's record, so every message is charged `len + 64` against a 16 MiB machine-wide budget (`ENOMEM` past it, Linux's `load_msg` answer; a receive, an `IPC_RMID` and a namespace's death return the charge), and `IPC_SET`'s `qbytes` raise asks the **initial** user namespace's `CAP_SYS_RESOURCE` as Linux's `capable()` does - measured: a task with full caps in a fresh user namespace is still refused in both its own and the initial IPC namespace - pinned by two host budget tests and `t-sysv-msg`'s five claims on both machines, the counterfactuals stopping at the queue's `qbytes` instead (`2176 messages, errno 11`) and serving both user-namespace raises (§8.0.46); and the live IPC-namespace set has a machine ceiling now - each namespace carries its own `MSGMNI`/`SEMMNI`/`SHMMNI` tables and a `/proc/self/ns/ipc` descriptor pins one, so the set is a store a program multiplied by `fs.file-max` - with `IPC_NAMESPACE_MAX` 64 live objects (machine-wide rather than Linux's per-uid ucount, whose 125239 this host enforced through both doors, measured), `reserve_ipc_namespace` taken before any namespace kind moves and returned by the object's last reference, and `/proc/sys/user/max_ipc_namespaces` reading and writing it - pinned by a host fill/drop/reuse test and `t-ns-ipc`'s three live-ceiling claims on both machines, the counterfactuals skipping the door reservation (`1019 held, errno 24`; the clone served) and keeping the place on drop (`60 held, errno 28`; host `left: 64, right: 63`) (§8.0.47); and the mount store has a machine ceiling now - `fs.mount-max` bounds one namespace and every copy carries every record (with its source string), so `MountTable::copy_unowned` charges the whole copied table against a 64 MiB machine budget under the source table's lock (`ENOMEM` past it, Linux's `copy_mnt_ns` answer, returned by `Drop for Mount`), and the live mount-namespace set is 64 objects (`ENOSPC`, measured on Linux as a per-uid live ucount of 125239 through both doors), reserved before any kind moves and adopted by the new user namespace after it; `/proc/sys/user/max_mnt_namespaces` and `nr_mnt_namespaces`, `/proc/sys/fs/mount-max-bytes` (lower only) and `mount-bytes` are the doors - pinned by two host budget tests, `t-mount-max`'s default/move/restore/ENOMEM/raise-refused claims and `t-ns-mnt`'s live-ceiling claims on both machines, the counterfactuals reddening exactly the `ENOMEM` claim and all four ceiling claims (§8.0.48); the pin also found that a zombie keeps its namespace references until reaped (the next round's candidate), which is closed now: `release_exited` hands the mount, IPC and cgroup namespaces to the deferred-drop queue at exit (Linux's `exit_task_namespaces`, measured: a zombie's nsproxy kinds answer ENOENT while ns/user and its own ns/pid resolve), `ns_of` gates the doors on the task being exited, and `t-ns-mnt`'s zombie section pins the live count and the store returning at exit with the two counterfactuals reddening exactly the machine-visible claims and the ENOENT claim (§8.0.49); the same measurement names `/proc/<pid>/mounts`/`mountinfo` rendering the reader's table for a target as the next round's item, now closed (§8.0.51); and one pty write is one arrival now - `Tty::write_input` fed the discipline a byte at a time and woke per byte, so an SMP reader could wake between two bytes of one write and take the prefix (the gate caught `t-tty-vtime` reading `Ok(2)` of one three-byte write), where Linux holds the tty lock across the write (measured: 200 000 three-byte writes, 0 short reads, `probe_pty_write_atomic.c`) - the batch feed (one lock pass, one echo flush, one wake, actions after) is pinned by `t-tty-vtime`'s 20 000-write two-thread stress (`20000 reads, 0 short`), the counterfactual byte-at-a-time loop reddening it (`25309 reads, 14795 short`) (§8.0.50); and `/proc/<pid>/mounts`/`mountinfo` render the **target** now - Linux pins the target's namespace and root at open (measured: a child's file names its own tmpfs while the reader's does not; after `chroot("/tmp")` the same file is 183 bytes instead of 2734, with root-relative paths and the mounts outside the root hidden; mountinfo keeps a hidden parent's id; a zombie's open is `EINVAL` and a reaped number `ENOENT`) - so this kernel resolves `sched::mount_subject` (the task's table and root inode, `Invalid` for a zombie, `NoEntry` for an empty slot), spells the mount points from that root, and captures the body at open through the fallible `Body`/`LargeGenerator` (a filled table answers `ENOMEM`) - pinned by two host renderer tests and `t-ns-mnt`'s target section, the counterfactual rendering the reader's table reddening exactly the three distinguishing claims (§8.0.51); and a unix socket's registry row is reused now - `alloc_in` took `len + 1` and pushed while `Drop` only set the row to `None`, so an unprivileged `socket`/`close` loop spent a row per round for the boot, and the slot id doubled as the visible inode number - measured on Linux (`probe_unix_sock_reuse.c`: create/close rounds read 257804, 257805, 257806, and a hole case 257807, 257808 -> 257809), the number is spent while the socket is freed - so the row is the lowest free slot, trailing rows truncate on close, the inode number comes from a separate monotonic counter in the `0x7100_0000` band, and `accept` holds the listener's file across its id lookup; pinned by the test kernel's `net.a_closed_unix_socket_leaves_no_registry_row` and `t-unix-rustix`'s `a new socket has a new inode number`, the counterfactuals reddening exactly each half (`ids went 1 then 2`; `1895825410 then 1895825410`) (§8.0.52); and a removed set takes its `SEM_UNDO` records with it now - `IPC_RMID` returns the `SEMMNS` allowance and drops the table row but every record naming the set held an `Arc` to it (its `values` array included) until the process exited, so a `semget`/`semop(SEM_UNDO)`/`IPC_RMID` loop grew the heap per round with no ceiling, and the per-namespace `SEMMNS` 65 536 times 64 live IPC namespaces times `MAX_TASKS` admitted ~1 B records with no machine budget - measured on Linux (`probe_sem_undo_rmid.c`: `SEM_INFO`'s `semusz` baseline 1, a live set 2, after `IPC_RMID` back to 1, three rounds 1, where Linux's `freeary` frees the `semadj`), so `Set` keeps weak names of the lists that recorded on it and `purge_undo` drops their records at `remove`/`forget` (a `REMOVALS` epoch sweeps a record that lands after the purge), while `MACHINE_UNDO_BYTES` (16 MiB of 48 B per record) charges every record - `UndoCharge` reserves before any counter is written, a refusal answers `ENOMEM` with nothing applied, and the charge travels through `take`/`apply_undo`/`unshare`'s move/`Drop` - pinned by four host tests and `t-sysv-sem`'s live/removed/three-rounds claims on both machines, the counterfactuals reddening exactly the two removal claims (`build/counter/sem-purge-serial.log`) and the two budget claims (`build/counter/sem-budget-host.log`) (§8.0.53); and the mmap door is one atomic, group-owned placement now - the non-fixed address used to be a per-task cursor read, walked and written back in three steps, so two cores (or two threads, whose `clone`-copied cursors never sync) placed two stacks over one range, and a page two cores faulted at once was refused to the loser with `SIGSEGV` although it was present - `sched::take_mmap_range` moves the group's cursor in the borrow that reads it (the loser lands below the winner) and a `PageTaken` is a satisfied fault, with `mmap`, `shmat` and `mremap` all through it - pinned by the new `t-mmap-parallel` (1024 placements from 8 threads pairwise disjoint, one page served to 8 faulting threads) and measured on the four-core run machine with the rayon probe and the guest's own `rustup-init` (zero faults after, the reported crash before), the counterfactuals reddening exactly the overlap/own-byte claims (`build/counter/mmap-place-counter.log`) and the `error 6` refusal (`build/counter/mmap-populate-counter.log`) (§8.0.54); and the socket rings have a machine-wide budget now - a socket's receive/send rings are built eagerly at `socket()` (TCP 64 KiB + 16 KiB, UDP up to 64 KiB + 64 KiB) and the descriptor ceiling multiplies them to ~5 GiB, so a loop of `socket()` stopped a 2 GiB guest silently between 13 000 and 14 000 sockets, where Linux charges its rings as data arrives (measured: 4 096 idle sockets leave `sockstat`'s `mem` at 0) and the OOM killer is not available here - `MACHINE_SOCKET_BYTES` (256 MiB) charges each socket its own capacities plus a record cost, every removal door and a dying namespace refund them, and the doors past it answer `ENOBUFS` - pinned by `t-socket-buffers` (stream loop stops at 3 266, datagram at 2 014, refunds serve again) and the saved before/after readings (`build/counter/socket-growth-{before,after}.log`), the aarch64 arm's 217-socket red finding a missing teardown refund (§8.0.55); and a placement and its description are one step now - `take_mmap_range` answered only for the address, and a `MAP_FIXED` landing before the plain insert let that insert overwrite the fixed mapping, so the caller answered `0` lost it - `Mm::placement` is a per-address-space lock held by every VMA-rewriting door (mmap in all its forms, munmap, mprotect, mremap, brk, madvise, mseal), pinned by the new `t-mmap-fixed-race` (192 of 447 plain-taken slots came back writable without the lock, 0 of 53 with it), with `with_placement` a no-op as the counterfactual (`build/counter/mmap-placement-counter.log`) (§8.0.56); and the two address-space copies need no placement lock - `fork`'s VMA snapshot is cloned under the same table borrow every insert holds, so a concurrent placement is ordered before (copied) or after (the legal child state), and the exec loader maps a private `AddressSpace` installed only after `de_thread` - argued at both sites and measured on Linux (`probe_fork_mmap_race.c`: 64 children, 64 consistent; exec consistent), the attempted guest pin instead finding and naming two separate defects for their own rounds: a `fork` answer lost to its child's exit (slot leaked, `waitpid` ECHILD) and an exec hang beside a placing sibling (`build/counter/fork-mmap-race-diagnostic.log`) (§8.0.57); **the first is closed**: the answer was converted twice - the syscall door read the scheduler's number as a slot, so a child numbered 14 was answered `6` and `waitpid(6)` resolved a stranger - fixed at all three doors, with `number_answer` and the wait selector falling back to `Retired::numbers` and the wait's answer reading them; pinned by `t-fork-answer` on both machines, counterfactuals `1 bad` (the conversion restored) and `7 of 11`/`36 bad` (the answer ignoring the record) (§8.0.58); **the second is closed too**: `exec`'s `de_thread` retired a sibling without stopping it, so on four cores the exec freed the old page tables/frames under a task still running in its `mmap` - the new image never ran, and the stop moved run to run; the fix marks, parks outside the table lock until no sibling is in `currents`/`switching_from` (re-scanning for a thread made in the window), then tears down, and `release_exited` skips a task still on a core; pinned by `t-exec-de-thread` (12 execs beside a `MAP_SHARED` placer), counterfactual hang 2/2 without the wait and 4/4 in the scratch probe, green 2/2 without the releaser's skip (§8.0.59); and a lease's object list is a validated caller's array now - `create_lease` read through the caller's object pointer with `from_raw_parts` straight after the count and flags checks while its own doc comment promised the `user_array` guard, so an unreadable pointer was a ring-0 page fault that took the whole machine down (`KERNEL PANIC: #PF at 0x1000`); the guard now lands before the read and answers Linux's `EFAULT` (`memdup_array_user`), with the per-object checks after it in Linux's order and the 16-object `E2BIG` named as this machine's divergence - pinned by `t-drm-lease`'s `an unreadable object list is EFAULT` on both machines, the counterfactual crashing the machine with no verdict printed (§8.0.60); and a receive no longer stores its answer into caller memory it never checked - six doors (route-netlink `recvfrom`/`recvmsg`, the device-event `recvfrom`/`recvmsg`, vsock `recvmsg` and the unix-datagram `recvmsg`) wrote `src_addr`, `src_addrlen`, `msg_name`, the `msghdr` write-back and the control buffer with no `buffer_ok`, so an unmapped slot was a ring-0 page fault that ended the machine; every answer is Linux's own, measured: the slots are judged **after** the take (`EFAULT` with the message consumed), the length word is written **first**, a null `src_addr` touches neither slot, zero offered bytes copies nothing, the name copy is bounded by the room, an unwritable control buffer **delivers** with `msg_controllen` 0 rather than faulting, and a short control room is delivered with `MSG_CTRUNC` (below 16 bytes nothing, 16-27 a record truncated to the room, 28 the whole one) where this kernel answered `EMSGSIZE` and dropped the event - pinned by `t-netlink`'s eleven claims, `t-uevent-doors`'s six and `t-unix-dgram`'s two, with the three counterfactuals each printing their own `KERNEL PANIC: #PF ... CAUSED_BY_WRITE` and no verdict (§8.0.61)
- [x] 8.1 ASLR · [x] 8.3 user stack canary (§8.1, §8.3)
- [x] 8.2 seccomp - STRICT + FILTER with all eight actions measured, the `PTRACE_EVENT_SECCOMP` stop, and a tracer redirecting the call (§8.2
- [x] 10.1 network latency — event-driven waits + MSI-X (§10.1)
- [ ] [~] 10.2 context-switch/fork cost — lazy FPU, one TLB flush, smaller stacks; PCID recorded as a decision (§10.2)
- [ ] [~] 10.3 syscall path — itimer flag landed; fault-driven user-buffer copy not (§10.3)
- [x] 10.4 pipes + per-frame allocations — ring, handover and the seam frame pool all landed; the rate-pair measurement is recorded (§10.4)
- [x] 10.5 ext4/virtio-blk read path — cache, wide transfer and the demand run landed and measured; completions interrupt-driven and the transfer **parking its task** (the ext4 cache claims its slots around the device call; `t-blk-sleep` pins the yield on both machines); multi-request pipelining dropped; the PCI transport counted in its own sweep (`t-diskbench`'s spare-disk pass, §10.5); the counters have a program's door now — `/proc/diskstats` in Linux's twenty fields, one row per disk and per partition, a partition's transfer also the disk's (item 142, §7.10); and a read's block is no longer assumed to stay where `ensure_block` left it: the cache may take a clean ready way as a `victim` for another block's miss between the ensure and the copy-out, which on four cores panicked the live image (`ensure_block left the block resident`, `rustup` on the installed disk); the read door re-derives like the write door always did, pinned deterministically by the host test that evicts the way in that gap, counterfactual the verbatim panic (§3.124); and the four-core stress that found it also deadlocked on the ext4 cache lock against the scheduler's task-table lock - a caller's permitted-but-lazy page faulted under the cache, and the fault path takes `with_table`, while a `with_table` closure enters ext4 - so `uaccess::fault_in` now touches one byte per page at the read/write family's syscall boundary, outside every lock (the probe went from hanging 2 of 3 four-core runs to 3 of 3; the committed pin from 1 of 3 to 4 of 4 after the fix, §3.125); and that entry's named table → cache half was found at the scheduler's **exit** door: `set_tid_address`/`CLONE_CHILD_CLEARTID`/`clone3` named a clear-tid word checked only by `buffer_ok`, and `write_clear_tid` - inside `release_exited`, inside `with_table` - populated its file page through `MappedObject::page_at`: a cache miss parked under the borrow (the aarch64 root's ext4-on-virtio-blk ended in the §6.181 assertion) and a hit took the ext4 cache under the table; the naming doors now prefault the page (`prefault_clear_tid`) and the writer populates only `VmaKind::Anon`, the same guard in `write_pi_word`, pinned by `t-clear-tid-lazy` with both counterfactuals (§3.126); and the installed roots no longer leave a hard poweroff holding a name for a freed inode: images carry a journal, a syscall's edits commit after their data is durable behind device flushes on one park-based gate, and an oversized operation checkpoints committed prefixes (item 450, §3.127); its journal on the installed images is `64BIT`, so the wide-tag writer landed (§3.128), the freed-inode extent header and operation-start dirty flush that the crash probe then found are fixed and pinned too (item 451, §3.129)
- [x] 10.6 serial TX ring · [x] 10.7 sub-tick sleeps — a deadline is a nanosecond one (§10.7)
- [x] the gate's own clock — `cargo xtask test` measured **80.7 s → 6.5 s (12.4x)** warm: a (§15.92, §15.93, §15.94)
- [x] the gate reports itself — a live lane dashboard and an end-of-run report (stage times, (§15.95)
- [x] 10.10 the 9p client's reply buffer — a mount claims one buffer instead of zeroing a (§10.10)
- [x] 10.16 a system call's clock and core id — the HPET counter (two MMIO loads, two VM (§10.16)
- [x] 10.17 a sub-tick wait's tick boundary — the scheduler decided whether the one-shot (§10.17)
- [x] 10.18 a cached page read as a fetch — `read_at` planned a demand run (`contiguous_run`, (§10.18)
- [x] 10.19 a compiler startup re-read its driver every time — `strace -wc cargo r`'s (§10.19)
- [x] 9.1 aarch64 complete boot — boots real Alpine to a login prompt and every service (§13.15, §13.16, §9.1)
- [ ] 9.2 RISC-V support (§9.2)
- [ ] [~] 13 Machine-seam purity + aarch64 parity — 13.1 and 13.3–13.31 landed; 13.2's (§13.2, §13, §15)
- [x] the boot is one flow — one `start`, one sequence, probes ask both transports (§15.8)
- [x] the kernel travels inside the loader — the ESP carries one bootable file (§15.9)
- [x] the self-test sweep is many machines' — the host half beside the guests, one lane per (§15.94)
- [x] the boot's EL0 check can be interrupted without dying — its return path used to put (§13.32)
- [x] `status`'s four mapping lines are Linux's four books, and `stat`'s three image (§6.117)
- [x] `statm`'s seven fields are four books, two of Linux's own zeros and one named gap — (§6.117, §6.118)
- [x] `mlock` and its family pin a page, or say why not — every well-formed request (§3, §6.119)
- [x] `/proc/<pid>/stat`'s data segment, break and string bounds are the load's (§6.117, §6.120)
- [x] the `sched_*` policy word is a policy number with an optional flag, and the (§6.122)
- [x] a POSIX timer is built on a clock, and one of those clocks is CPU time — (§6.95, §6.99, §6.168)
- [x] the `timer_*` doors judge in Linux's order, and `timer_settime`'s flags (§6.97, §6.124)
- [x] `setitimer`/`getitimer` judge in Linux's order, and `which` is an `int` — (§2.13, §6.125)
- [x] `/proc/uptime`'s two columns are two `%lu.%02lu` words and the idle column is a live counter, (§6.108, §6.125, §6.126)
- [x] `sched_rr_get_interval` answers a slice for a target on the runqueue and **zero** for one that (§6.122, §6.127, §11)
- [x] 11.A subtract · 11.B device seam · 11.C per-open-file registry · 11.D terminal out of `vfs` · 11.F host-test criterion · 11.G depgraph ratchet (§11.2)
- [x] the `mm`/`vfs` seam (V-13) — `MappedObject` trait (§11)
- [x] twelve leaf crates + `mpos-blk` as the thirteenth — enforcement by compile error (§11.2 Step E, R.11.E)
- [x] 11.4 the HAL, stages S1–S5 — machine seam enforced by the compiler (§11.4)
- [x] the two largest files stop being single files — `sched/runtime/` and `drivers/drm/`, one child (§12)
- [x] 12.0 green baseline restored (§12.4a)
- [ ] [~] 12.A honest-refusal batch — landed and gated through the buffer-direction audit (§12.1, R.12)
- [x] 12.B contract-completion batch (§12.2) · [x] 12.C stale rationale comments corrected (§12.3)
- [x] 12.D a descriptor's type tag — an anonymous pipe and a `socketpair` end reported (§12.10)
- [x] 12.E a pty's peer through its master — alacritty in weston-terminal stopped with (§12.11)
- [x] 12.G a wait's temporary signal mask is honoured — `epoll_pwait`/`ppoll`/`pselect6`/ (§12.12)
- [x] 12.F a pty writer kept its wake list — a blocking master write larger than the (§8.0)
---


### Suggested next moves (highest impact, tractable)

In the order that keeps each step verifiable on its own:

**A named non-goal, so it is not lost with the plan document it lived in:** the kernel
could become the loader's second caller, and does not. `mpos_boot::run()` (a library,
`boot/src/lib.rs`) already takes the loader sequence and a thin `#[entry]` calls it, so a kernel could call the same sequence and
skip `mpos.elf` entirely. It is *not* being done because the three costs are real and
unpaid: one allocator serving two firmware phases, the `x18` clash that makes a
`none` and a `uefi` build unable to be simultaneously correct, and the loss of the
`-kernel` bare-metal path a debugger needs (`docs/notes/14-arch-crate.md` §14.8 and
its §5.7-era record). The shape that landed instead is the **visible** half - one
artifact and no `mpos.elf` - which is §15's `run()` and costs none of the three
(`docs/notes/15-boot-flow.md`, "What it deliberately does not do").

**The SMP deferral ended.** It was once priced and instrumented as a named deferral
(`docs/notes/17-smp-deferral.md`); the tree then grew the pieces a second core needs rung by rung,
and the model is `docs/ARCHITECTURE.md` §7's three layers. The instrument it built survives and is
still worth reading (`sched::latency`: `syscall max`/p99 per span, the per-core last-syscall ledger,
`machine_state()` behind `^A s`). The two things this line used to blame are landed, checked rather
than assumed: each core has the kernel mapping (`ttbr1_el1`/`tcr_el1`/`mair_el1` in the aarch64 AP
handoff) and its own SIMD state (`cpacr_el1` there, `enable_user_simd` on x86). Two defects were the
rest. A page-table edit on one core was never broadcast - every aarch64 flush was the local `tlbi
vmalle1` - so two threads of one `CLONE_VM` process on two cores walked stale descriptors; it is
`vmalle1is` now, and `load_root0` keeps the local form because it runs on every dispatch (§13.16).
And a task made ready on another core's behalf never woke that core: the policy layer queues and the
runtime places, so nothing joined them, and two cores could each hold the other's work and sleep.
`Scheduler.recently_ready` records every door that makes a task ready, `Table::ready_wake_mask`
answers which cores may run it with the picker's own predicate, and the IPI goes after the table
lock is released (§6.210). A task whose mask names several cores now reaches all of them: the core
with room takes it and the busy one does not, pinned on four cores by
`a_mask_naming_two_cores_is_honoured_by_the_one_with_room` (2026-12-09). What is left is the
**partition** - one global queue with every core scanning it - rather than the placement decision.
**Landed 2026-12-12:** one band set per core, a global `queued` set so a task is runnable once, a
core picking its own queue, and an idle core stealing the highest-band task another queue holds;
`reap` moved to every core's turn for the waiters that now wake on an AP. Seven host tests in
`policy::per_core_queue_tests`, the runtime pin `smp.an_idle_core_steals_from_another_cores_queue`
(`an idle core stole a task from the boot core's queue and ran it on core 1`), and both arms green
in `build/gate-queues3.log`.

1. **namespaces** (§6.3) — **complete** (2026-10-25): all eight kinds of `namespaces(7)` are served, each with its pin, CGROUP last with the tree it views (§6.25). What remains in the family is parity work, not kinds — the mount's re-rooting inside a cgroup namespace, controllers behind the tree if a caller ever needs one. The original text follows for the record of how each rung landed: UTS, MNT, PID, NET and TIME are landed, and the ladder's remaining work  
   is named per rung: a **wire that can move** into a namespace has landed (2026-10-16) -  
   `ip link set eth0 netns N` moves the device, and it arrives **down and unconfigured** because  
   an address is the namespace's and not the device's (measured on Linux first; `t-ns-net` walks a  
   whole round trip, §6.3); and the **clocks can be moved** too (2026-10-16) - `unshare` arms the  
   caller's children slot, the offsets are written through `/proc/self/timens_offsets` and frozen  
   by the first task to enter, and `t-ns-time` walks the round trip both ways with the caller's own  
   readings pinned unmoved (§6.3). So what is left here is the **two** kinds with no entry at all  
   (IPC and cgroup - two of `namespaces(7)`'s eight), and of the three this item once named, the one  
   it picked is the one whose absence is felt by everything else (a container  
   runtime's first call is `unshare(CLONE_NEWUSER)`, and uid mapping is what the other two are  
   *scoped* by), which also made it the most expensive - it touched the credential model rather  
   than adding a namespace object. **USER landed on 2026-10-16**, its whole shape measured first  
   (§6.3, five probes run as root *and* unprivileged: `unshare` moves the caller, an unprivileged  
   caller may make one, the caller lands on the overflow id because the map starts empty, it holds  
   the **full** capability set inside the moment it is made - "root inside" - `uid_map` takes a  
   single self-naming line once and nothing else, `gid_map` waits for `setgroups=deny`, there is no  
   `user_for_children`, `clone` is a door on Linux and `setns` into one's own is `EINVAL`). What  
   landed is the map object and the translation at the four `getuid`-family readers, pinned in 23  
   claims, and then the same translation at the four `stat`-family doors (2026-10-16) - a file  
   created before an unshare reads the stored id from the machine map and the inside id from the  
   new one, `statx` agreeing with `stat` (§6.3, measured on the host first). A third surface, the  
   socket's, landed on 2026-10-16: `SO_PEERCRED` and the `SCM_CREDENTIALS` a read carries map the  
   peer's stored ids through the reading task's namespace, at the read rather than at capture  
   (§6.3, measured on the host first). And the rung's other  
   half, the **capability grant**, landed on 2026-10-16 as well: entering a namespace is itself the  
   grant, so `unshare`/`setns` hand the maker the full effective, permitted and bounding sets  
   (`t-ns-user`, a caller that drops first reads them back), measured across all four  
   doors on the host (§6.3). The **child-side creation** of `clone(CLONE_NEWUSER)` landed the same  
   day: a child born already inside a namespace of its own, the overflow id until its map is  
   written, the full set at birth, and the parent's `CLONE_NEWUSER` lifting the capability gate for  
   the other kinds beside it (`t-ns-user`, 46 claims, §6.3). And the socket's `ucred.pid` landed the  
   same day - the pid-namespace half of the same struct, rendered with `pid_vnr`'s rule so a reader  
   inside a namespace names a peer there and reads `0` for one it cannot see (`t-ns-pid`, §6.3).  
   The **netlink/uevent family's own `ucred`** followed (2026-10-16): its ids render through the  
   reading task's user namespace - the kernel's synthetic zero record included - and its pid is the  
   *sender's* number in the sender's own pid namespace, resolved once at send, which is also the  
   port id a zero-`nl_pid` bind prefers (three probes; `t-uevent`, §6.3). So nothing of the `ucred`  
   stays named now.  
   **IPC's wait is over in full** (2026-10-23): the four families landed
   (§6.12-§6.15) and then the namespace itself (§6.16) - `unshare`/`setns` move
   the caller, the four tables are one slot space per namespace, a number
   restarts at 0 inside one, and `t-ns-ipc` holds the pair for all four
   families, and the namespace is an `Arc` whose last holder (a task or a
   descriptor) frees its tables. All three doors serve it. **CGROUP's wait is
   over too** (2026-10-25): the tree it would isolate is organizational only -
   controller-less, measured on a current host before it was built - and the
   namespace is the view-root a `/proc/<pid>/cgroup` path renders from, with
   `t-ns-cgroup` walking the move, the fork, the identity and the `setns` back
   (§6.25). **The ladder has no rungs left: every kind of `namespaces(7)` is
   served.** Nested namespaces pin the  
   *numbers* two levels deep now, as the zap's reach already did. The `/proc/net` reader's rows were  
   per-namespace but unexercised; `t-ns-net` reads the file on both sides of the boundary now  
   (2026-10-15). Two more left this list on  
   2026-10-15: the pid namespace's own creation rules (one per process, and a sealed one takes no  
   tasks - both refused now with the errno Linux uses), and `NSpid`'s single number, which is the  
   chain in all four `NS*` fields now. `F_GETLK`'s `l_pid` is the reader's number too, from  
   2026-10-15 - and its `F_OFD_*` neighbours are served, in the same record domain, from the same  
   day (§3.2). `AF_UNIX` moved off this list  
   (2026-10-15) and vsock left it with a measurement instead of an implementation, both recorded in  
   §6.3. Beside it: seccomp's `PTRACE_EVENT_SECCOMP` stop landed (2026-10-15), and a tracer  
   rewriting the frame there redirects the call now (2026-10-16) - as it does at an ordinary  
   `PTRACE_SYSCALL` entry stop, from the same day, pinned counterfactually in `t-ptrace` (§8.2:  
   the exit stop answers the parent's pid with the re-read and the tracee's own without it).  
   What was unnamed there is closed now (2026-10-16): the `-1` sentinel that *cancels* a call  
   rather than replacing it is measured and pinned at both stops - the call does not run and the  
   tracee reads `-ENOSYS` - while a write at the *exit* stop is a no-op, and the ordering the  
   redirect implies is Linux's too (a `SECCOMP_RET_ERRNO` filter judges the number the tracer  
   wrote, not the one the program asked for). Nothing of the number slot stays unnamed (§8.2).
2. **interrupt-driven block completions** (§10.5's last row) — **landed, in two steps, both  
   2026-10-25**: both virtio-blk drivers submit non-blocking and wait on a completion interrupt  
   (x86_64 MSI-X on vector 0x42; aarch64 each MMIO window's own tree-named SPI through  
   `arm_block_line`), the masked window a read holds collapsed from the device's latency to the  
   submit/retire edge, and `drivers::kunit`'s pin flipped to "a wide read no longer holds the  
   machine". The same day, the wait became the scheduler's **uninterruptible park** — the ext4  
   cache grew the re-entrancy the park was refused for (a slot *claim* per miss, per-device  
   transfer serialization in the mailbox, no borrow spanning a device call — §10.5 carries the  
   whole measurement) — and the machine-side pin is `t-blk-sleep`: a sibling's counter moves  
   inside one-sector device calls (64 of 64 parked, 1 of 64 on the non-parking shape, measured  
   both ways). What stays named of the row: nothing; multi-request pipelining stays dropped  
   until something above asks for two in flight.
3. **the weston pointer on the window** (R.7, §7.4) — the root cause is fixed in code: the cursor  
   queue is configured when the device has one, `DRM_CLIENT_CAP_CURSOR_PLANE_HOTSPOT` is accepted  
   with `HOTSPOT_X`/`HOTSPOT_Y` published per-client, and binding or moving the plane hands the  
   pointer to the host over virtio-gpu `UPDATE_CURSOR`/`MOVE_CURSOR`; the software blend is now only  
   the no-cursorq fallback. Host tests, both bare-metal builds and `depgraph` are green and the pins  
   (`t-drm`, `t-drm-props`) cover the cap gating and the `RMFB` dangling-resource fix. Both turned  
   red on the sweep and are green again after three faults it found (2026-10-13): `OBJ_SETPROPERTY`'s  
   type check named `PLANE_ID` but not `CURSOR_PLANE_ID`, so every write to a cursor property was  
   `EINVAL` while the read of the same property reported the old value; the cursor plane's property  
   list carried `HOTSPOT_X` *and* `HOTSPOT_Y` but its count stopped one short of the second, so a  
   client that had set the cap was shown one of the two; and `t-drm`'s `NR_RMFB` was `0xA4`, which  
   is `MODE_GETGAMMA` and not `MODE_RMFB` (`0xAF`, read out of `drm.h`) - the card was answering a  
   gamma request's `EINVAL`, and the test read it as a refusal to remove the buffer. The measurement  
   a `t-*` program cannot make is answered: `run` binds a QMP socket  
   (`build/<arch>-9p-share/qmp.sock`), `input-send-event` moves the pointer, the pointer bitmap is  
   read back over VNC's `CursorWithAlpha` pseudo-encoding (`screendump` answers `no surface` on the  
   GL backends), and a whole weston session on the GL card shows the desktop up — the epoll report  
   fix (§1.1) removed the startup stall — with its cursor plane bound through atomic. **What the  
   plane receives is empty at its source**: weston's `gbm_bo_write` copies 16 KiB of zeros into an  
   object Mesa does not make the plane's backing, while a weston-free control's image reaches the  
   host. The remaining gap is inside Mesa's virtio-gpu GBM allocation for the cursor BO, upstream of  
   this kernel (§7.4); the no-cursorq fallback branch stays named, since neither configured machine  
   can exercise it.
4. **the display path specifically** — §7.4 carries its own order, and the step it named first is a  
   **dead end, measured 2026-10-18**: a wlroots compositor on `WLR_RENDERER=pixman` stops in  
   `wlr_allocator_autocreate` (`[wlr] [render/allocator/allocator.c:168] Failed to create  
   allocator` / `[sway/server.c:306]`) on the image's `wlroots 0.20.2` — that renderer is the one  
   with no allocator to be handed, while the same binary with its default renderer gets past the  
   line. What the same session found in its place: `sway 1.12` fails `Unable to bind IPC socket` on  
   the DRM backend and headless alike (the errno is the next measurement), and takes a user-mode  
   NULL dereference it survives (§7.4 carries both instruction sites). **Re-measured 2026-11-01: the
   headless backend now runs a whole sway session** - EGL on the virtio_gpu card, `HEADLESS-1`
   created and arranged, transactions committing, its IPC server accepting clients - so that line
   was that session's shape, not the socket's (the IPC doors answer 0 for an abstract name, a
   filesystem path and the blocking variant of each, as Linux 7.2.11 does); the **DRM** backend
   stalls before printing its first line, and `strace -f sway` on that run is the next measurement
   (§7.4, item 175).
5. **the renderer's device identity** — **answered** (2026-10-18). The devpath this item's own lead  
   named has landed (2026-10-13: `/sys/devices/pci0000:00/0000:00:04.0/drm/card0`, which `udevadm  
   info -a -n /dev/dri/card0` walks up to `SUBSYSTEMS=="pci" / DRIVERS=="virtio-pci"`), and Mesa is  
   on the card rather than on llvmpipe: `virgl (AMD Radeon 780M Graphics (radeonsi, phoenix, ACO,  
   DR...))`, Mesa 26.2.4, with weston's `Using GL renderer` behind it (§7.4). What keeps the GL card  
   from being the gate's default is the *host's* Mesa teardown crash, not a refusal this kernel  
   could answer (`machine.toml`'s key and §7.4 carry it), so the split stays.

---

## Current Status

  An exec from a worker thread ends the group, as Linux's `de_thread` does, and the old image's
  frames wait for the last member: before, the exec emptied the frame list while a sibling was still
  fetching instructions from those pages (`t-s[17]: segfault ... error 14`, an instruction fetch
  inside the old `.text`) - which is also the shape udevd, `openrc-run.sh` and `ebegin` died of
  (item 190, §6.74). `/proc/<pid>/status`'s `Threads:` is counted from the live members now, too:
  it answered 2 for the one-thread process an exec leaves. Pinned by `t-exec-threads`, whose host
  reference runs on Linux for seven claims, and whose counterfactual reddens the thread count while
  saying so honestly about the sibling claim that happened to stay green.
  A private mapping of a **file** crosses a `fork` private: the fork loop treated every
  `VmaKind::Frames` range as a shared object and never read the `shared` field, so between
  `4930158` and this item a child inherited its parent's file pages writable and unmarked and both
  wrote the same frames - measured as `child's writes visible to the parent: YES (BROKEN)` on the
  machine where Linux answers `no (correct)` (item 191, §6.75). That is the regression the user's
  bisect named, and the shape udevd's `mallocng` `#PF at 0x10`/`0x30` took: a forked child
  overwriting its parent's heap metadata. Pinned by three claims at the end of
  `t-mmap-file-lazy`. A boot of the fixed kernel printed **no** user-fault line at all through udev's
  device processing, where the baseline was five `udevd[..]` deaths per boot (§6.75a).
  A handled signal ends a parked wait with `EINTR`: measured on 7.2.11 and on this machine for a
  parked `epoll_wait(-1)` and a parked pipe `read(2)`, with the handler already run when the call
  returns; a `SIG_IGN` disposition is not an interruption and does not end it. Pinned by
  `t-signal-park`, whose seven claims each run their parked call in a bounded child so a lost
  interrupt fails under a name instead of spending the program's budget (item 192, §6.76). It also
  clears the cheapest explanation for weston's post-`SIGTERM` park, which did not reproduce when the
  signal landed during startup.
  A userland fault's report names the program that faulted, not a task slot: `<comm>[<tid>]:
  segfault at <addr> ip <ip> sp <sp> error <word> in <module>[<off>,<base>+<len>]`, and
  `traps: <comm>[<tid>] general protection fault ...` for a trap (item 189, §6.73). The shape is
  Linux's, measured on 7.2.11 across six fault kinds; the `in ...` clause appears only when the ip
  is in a named mapping, as Linux's does. Two things a compositor boot taught on the way: the
  reports named only a task slot, and their ring lines were filed without a newline, so `syslog(2)`
  answered two entries as one.
  A mapping that outlives its name says so, as Linux's does: `Inode::name_is_gone()` now exists
  beside the ambiguous `nlink()`, and a descriptor of an unlinked file reads as `<path> (deleted)`
  (item 184, pinned host-side). The guest-side pin taught what was really missing there, and it was
  not an orphan list: `Ext4Ino` was `(fs, ino)` with no incarnation, so a number recycled while a
  descriptor was open made that descriptor answer about the new file. Fixed in item 186 - the handle
  carries a generation, `alloc_inode` bumps it, and a stale handle answers `ESTALE` while its bytes
  stay readable until the number is reused - and since item 365 an open description holds its number,
  so the reuse cannot happen while one is open.
  A regular file's descriptor now keeps the path it was opened by, so its mapping's line in
  `/proc/<pid>/maps` is named as Linux's is and `/proc/self/fd/<n>` answers the path (item 183),
  with Linux's ` (deleted)` suffix once the name is gone (items 184, 186).
  An atomic commit is judged in Linux's order - flags, then `reserved`, then the pointers - so an
  empty commit (what a compositor's teardown sends) is served and a null array behind a nonzero count
  is `EFAULT`, both measured on 7.2.11 + `vkms` (item 187, §7.4f). The immutable-property refusal that
  a niri log opened the question with is Linux's own answer.
  A generated procfs file is a snapshot for the length of one read: `/proc/<pid>/maps` re-rendered
  on every `read_at`, so a chunked reader of a file the process was growing printed a span twice
  (`insert_present`'s clipping fixed a second defect on the same path; item 182).
  `t-maps` now also pins the maps offset column as the byte offset Linux prints, with the
  memfd's own inode beside it (item 181).
  The fault path item 177 introduced left its admission rule behind: a syscall reading a page of a
  private file mapping the process had not touched yet answered `EFAULT` where Linux faults it in,
  which is what made both compositors die far from the call that was refused. `MappedObject` now
  answers whether the kernel may populate a page on the caller's behalf - `true` only for a private
  file mapping, whose bytes come from the filesystem rather than from the card whose lock a DRM
  ioctl already holds - and populates it *before* the caller's copy, because that copy runs inside
  the filesystem's own borrow (item 188, §10.15a).
  That refusal was the display wall, not only a mmap bug: on kernel `3f6bd02` weston 16's DRM backend
  reports `EGL version: 1.5`, `GL renderer: virgl (AMD Radeon 780M ...)`, `Using GL renderer` and
  `Output 'Virtual-1' enabled`, then paints - the serial shows it scanning out two alternating
  resources. Before the fix the same boot ended at `EGL error state: EGL_NOT_INITIALIZED (0x3001)`.
  Card-node EGL was never a DRM door refusing it and never Mesa's loader choice; it was a syscall
  reading an untouched page of a private file mapping (§7.4g).
Two machines boot the same flow to a real Alpine userland; the ABI answers Linux's shape across  
syscalls, signals, filesystems, networking, memory, devices and security, with the honest refusals  
named. What is true today — counts, measurements, gates — is in [`notes/`](notes/index.md); this  
section states direction only: the frontier is the second compositor family (the wlroots one, which
now comes up on this kernel — `sway` runs as a compositor, binds its IPC socket and applies three
transactions, §7.4a; what it cannot do yet is scan out a client buffer - the wall is clientside, `wlr_buffer_get_dmabuf`
failing before any kernel door is reached (§7.4a) - and its log's one kernel-side gap, the
framebuffer-close request, is now served and pinned (`MODE_CLOSEFB`, item 179, §7.4b; the same
measurement moved two `ENOENT` answers `GETFB`/`GETFB2`/`RMFB` had wrong) and closing the remaining
ABI gaps below. `/proc/<pid>/smaps_rollup` is a pinned contract now
(`t-smaps-rollup`, 10 claims, item 180, §15.99); writing it down first suggested the two accounting
files disagree — re-measured, they do not: the `Pss_Anon`/`Pss_File`/`Pss_Shmem` split belongs to
`smaps_rollup` alone on Linux 7.2.11 too (`grep -c` is 0 on `smaps`, 1 on the rollup), and the pin
keeps that asymmetry as a claim. The block layer's counters
now read on a desktop boot — the submit/retire pair and the mailbox agree at all 115 heartbeats of
three boots — and that boot's own identified two-minute wait is `udev-settle` in `poll(7)`
(§7.9b, item 148). The kernel's half of it is now measured out: one uevent announcement reaches
every listener, parked or spinning, in one process or two (§7.9e, item 152, pinned by
`t-uevent-multi`), and every receive door on a device-event socket answers the event - `recv(2)`
and `read(2)` had answered `EBADF` while only `recvmsg(2)` worked (§7.9r, item 165, pinned by
`t-uevent-doors`), because a listener's choice of door must not decide whether it hears a device.
The compositor's twenty-second silence is measured out as well: a private mapping of a file copied
the whole file *inside* `mmap(2)` (3.4 s for a 189 MB shared object, linear in the length), and the
call now records an address range whose pages arrive on the fault that needs them - 0.0 ms at every
size measured, with the I/O paid per page actually used (§10.15, item 177, pinned by
`t-mmap-file-lazy`'s residency claims).
Its options are Linux's table now, too: a device-event socket used to answer **zero** to every
name it had not been told about - `SO_TYPE` included - and now answers `SOCK_RAW`/`AF_NETLINK`,
the datagram buffer defaults with Linux's doubling, and `ENOPROTOOPT`/`EOPNOTSUPP`/`EPERM` where
the family refuses (§7.9s, item 166, pinned by `t-uevent-opts`), and its
`SO_RCVTIMEO` now bounds the receive it used to only store (§7.9t, item 167,
pinned by `t-uevent-doors`'s timeout section). The allocation audit's last
user-steerable count is closed too: `epoll_wait`'s collect buffer was sized by
the caller's `maxevents`, so a large enough mapping asked the kernel for
gigabytes to report at most 1024 events and the allocator's `panic = "abort"`
ended the machine — the buffer is now bounded by what `collect` can fill, the
number by Linux's `INT_MAX / sizeof(struct epoll_event)`, and the caller's array
checked as each record is written rather than all of it up front (§10.12, item
168, pinned by `t-epoll`; the counterfactual is a 2 863 311 520-byte allocation
and 30 programs lost). Its sibling door is closed the same way: `poll(2)`/`ppoll(2)`
bounded `nfds` by a memory window instead of by the caller's own `RLIMIT_NOFILE`,
so a process allowed a million descriptors could not wait for them, and sized its
watch list from the same `int` — the count is now measured against the limit and
refused with `EINVAL` before any entry is read, each entry is validated as it is
reached, and the list grows with the entries that pass (§10.13, item 169, pinned
by `t-poll-wait`; the counterfactual reddens exactly the refusal and the wide
wait, while the at-limit claim stays green because a 1024-entry array crossed no
window — a green counterfactual is a measurement of what a claim cannot see).
The third door in that family was judged by a constant that was never the
kernel's: `select(2)` refused any count past libc's `FD_SETSIZE`, where Linux
clamps to the descriptor table's own capacity and never reads a bit above it -
and its `pselect6` sibling wrote the remainder back in microseconds through a
`timespec`, off by a thousand. Both shapes now answer Linux's measured table:
the count is a right and the clamp is the table's, the timeout is judged before
the count, an over-unit `tv_usec` folds for `select` and is refused for
`pselect6`, and a signal writes the remainder back in the caller's own unit
(§10.14, item 170, pinned by `t-select`; four distinguishing claims red and
eighteen green under the counterfactual).
One more wait was bounded the same way: a socket's `SO_RCVTIMEO`/`SO_SNDTIMEO` were stored
and never consulted, so a `recv(2)` with a 200 ms bound parked forever. Linux's measured
contract — a 16-byte `timeval`, `EDOM` outside its unit, a `tv_usec` rounded up with carry,
`{0,0}` meaning no bound, the bound honoured by every receive door *and* `accept` *and* the
send side, and inherited by an accepted socket — is now served on the IP family, a unix
socket and a `socketpair`; the seven distinguishing claims go red under the counterfactual
while every storing claim stays green (§4.7, item 171, pinned by `t-sock-timeout`).
The socket's *option names* answered the same way: an unmodelled name read back **zero**, a
claim that the socket had been told a value nobody stored — `SO_DOMAIN` as 0 is `AF_UNSPEC`.
Linux's rule is measured and served now: the socket answers what it *is* (`SO_TYPE`,
`SO_DOMAIN`, `SO_PROTOCOL`, `SO_ACCEPTCONN`, `SO_ERROR`), an unmodelled name is
`ENOPROTOOPT` under a level the socket's stack has and `EOPNOTSUPP` under one it does not,
and the `set` door refuses a read-only identity name and a foreign level before the store
(§4.8, item 172, pinned by `t-sockopt-names`; seven distinguishing claims red under the
counterfactual — the one leniency left, `set` of an unknown name under a level the socket
*has*, is a named divergence because a partial allow-list would be stricter than Linux for
the real names it omits).
The bus's wake list no longer belongs to a network stack, either: a machine with no NIC used to
park a device-event listener on no list at all, so `udevd` slept through every announcement —
its database stayed empty across a full trigger, `udevadm settle` burnt its timeout and the
boot's "Waiting for uevents" ran 555 serial lines; the list is machine-wide now and that boot
reaches "Starting networking" 2 lines later (§7.9u, item 173; the distinguishing evidence is
that NIC-less boot, because every lane attaches a NIC and the lane pins stay green either way).
What remains of the bus is how the image's `udevd` binds and reads. Two items left this list
on 2026-10-25: the block layer's completion path (completions interrupt-driven, the transfer
parking its task, §10.5), the namespace ladder (all eight kinds of `namespaces(7)` served,
§6.25) and `clone3`'s last unserved word (`CLONE_INTO_CGROUP`, §6.26).

The shutdown path is its own open item (item 193, `docs/notes/` §7.4h): with the kill landing after the main loop is up, weston logs `caught signal 15` and stays alive — `/proc/<pid>/stat` reads `S threads: 2` before and `R threads: 1` after, the survivor parked at a wait, so the group is never reaped. Half of the mechanism is now named and closed: the group-death rule had **two** doors and only one of them ended the group, so a task that killed itself died alone and left its parked sibling alive (`syscall 62` at the `kill` gate, `retired=false`) — the one door is `die_of_fatal_signal`, pinned by `t-kill-ends-group`'s self-kill fixture (§6.77b, item 123). The second half is named and closed too: the copy that killed the wrong thread was **process-directed but delivered to one task**, and Linux hands such a signal to a thread that may take it - measured as a parked worker's `FUTEX_WAIT` answering `EINTR` where this kernel's left the handler unrun and both threads parked (§2.12, item 197, pinned by `t-signal-park`'s third shape). What still stands open is the composition's own ending: weston's survivor may be a thread at a futex nobody wakes for a different reason (§7.4h's fourth and fifth readings, both measured with `retired=false`), and the confirmation still owed is weston's own boot reaching a reaped group.

Two more observations were named on 2026-11-04. **One is closed: a detach could hand back a tracee the user had
stopped.** `t-ptrace-attach`'s "a detach leaves a stop the user asked for alone" reddened twice on the second
machine's six-lane sweep, once with `(state "", collected true)`, and would not reproduce alone. The suspect named
here — `PTRACE_ATTACH`'s stop and the user's `SIGSTOP` sharing one stop object — was the wrong half; the defect was
in `trace::park`, which slept once while its task was still in the ready queue the picker pops from, so the park
came back on the first wake of any kind and the stopped task ran on (`mpos-dbg: PARKWAKE id=6 stop_now=true`, the
record still set, nothing clearing it). The fix is `policy::leave_ready` plus a re-park loop that also lets
`SIGKILL` through, and the reason two earlier versions of that loop were reverted is now part of the record: the
fixtures they were written against stayed green without the fix **because a stop-state copy cannot answer the
question** — `set_trace_regs` only asks whether `trace.stop` is `Some`, and the old park left it set even as the
task ran. What distinguishes the two is whether the stopped task ran, so the shipped pin arms a 50 ms timer in the
tracee before its stop and asks `waitpid(WNOHANG)` 200 ms later: `FAIL: and the tracee has not run past it
(waitpid 6)` without the fix, `waitpid 0` with it (§6.88, item 201), and the 100-cycle detach claim stays as the
detach guard. §6.79's open paragraph is closed by this.

**What that left, and is still open:** `t-seccomp`'s "the tracer can rewrite the syscall number at the seccomp
stop" was the same park answered `ESRCH` (§6.85), and it is green now that the stop holds. A lane that ran past
its 900 s budget with no summary has no reading yet.

---

### Chromium bring-up — measured, bounded, and not a phase

Chromium is installed in the image and reaches `main`; the whole measurement is
[notes/07-chromium-analysis.md](notes/07-chromium-analysis.md). What it has won so far is
**three real kernel defects** - `mremap` making an eager page supervisor-only (3b),
`NT_PRFPREG` behind crashpad's `EIO` storm (3d), and `/proc/<pid>/exe` reporting the caller's
raw argument (3h) - each landed with a pin. What it has not reached is a rendered page: the
main process exits, both zygotes become zombies, and worker threads die by their own
`ud2`/`IMMEDIATE_CRASH`.

The honest state is **"no measured kernel defect is left in this chain"**, not "the kernel is
clean": a failed `CHECK` can also be a call that returned a *wrong successful* value, and the
only thing that separates the two is the predicate text Chromium prints before the `ud2`. The
named next instrument is one run with `--v=1 --enable-logging=stderr --in-process-gpu` that
captures it; the reproducibility is poor (the same command has produced 0-byte stderr, a GPU
`FATAL`, and a 100 s freeze), so **one hypothesis per boot, and stop after two runs with no
new information**.

Three items the analysis names are worth doing on their own terms, in this order:

1. `PTRACE_SEIZE`/`PTRACE_INTERRUPT` (Finding B) - **landed 2026-11-16** (`57a9529`), and
   re-measured 2026-11-17: the option word, the `EIO`-not-`EINVAL` refusal, and
   `PTRACE_EVENT_STOP` on both the interrupt stop and an auto-attached child's first stop are
   now pinned by `t-ptrace-seize`, and `PTRACE_LISTEN` **landed 2026-11-18** with its whole
   shape measured first (the three `EIO` refusals, the held stop signals, `SIGCONT`'s `0x8005`,
   and the seized group stop's `0x8013`). Nothing of the `SEIZE` family stays named.
2. **Finding C is closed** (2026-11-18): the maps device column is the mount's `st_dev` (§4b),
   and the exec image's lines now report their file's own offset/device/inode with the `.bss`
   tail as a separate file-less line (§4c), pinned by `t-maps-identity` on both arms. **The image
   itself is demand-paged on both machines** (2026-11-29, item 433; the second machine joined
   2026-12-01 once the block path's missing clock landed): a file-backed image's segments are VMAs
   over the file, each page faulting in on first touch - `execve` of a 296 MB binary no longer
   reads or places the binary, only the stack and the pages relocation needs. A bytes-backed
   source (the kernel's own in-memory spawns, a script resolved into a buffer) keeps the eager
   fill, and `ETXTBSY` is still not raised for a write-open of a running executable (§4c).

**A defect found on the way, and FIXED** (2026-11-18, §4e → §4x): a
**statically linked glibc** program whose `main` simply returns died of `SIGSEGV`
(exit 139) on this kernel, while the same program calling `_exit(0)` or
`exit_group(0)` exited 0. Every self-contained C program on this machine ended
that way. The root cause was **`execve` not defining `%rdx`**: Linux enters a new
image with exactly two registers defined - `%rsp` and `%rdx` = `rtld_fini`, **0**
when there is no dynamic linker - and this kernel left `%rdx` holding whatever the
previous program had. glibc's `_start` (`0x402e46`, `mov %rdx,%r9`) passes it to
`__libc_start_main` as the `rtld_fini` callback, `0x405c5e` registers it with
`__cxa_atexit`, and at exit `__run_exit_handlers` **calls** it at `0x406552`. One
line closes it - `regs.rdx = 0` in `set_exec_return`
(`arch/src/arch/x86_64/syscall.rs`) - pinned by `t-exec-rdx`, whose counterfactual
reddens exactly that claim (`got 0x3fdcce68`).

The hunt is worth reading for what it cost rather than what it found: **thirteen
wrong readings**, every one of them the instrument or the model and none of them
the kernel - `PTRACE_SINGLESTEP` ran no instruction at all (answered as `SYSCALL`,
so a probe "stepping" 300 000 times reported one `rip`), a `ptrace` stop with no
`delivering` left its `SIGTRAP` pending so the next resume killed the tracee, a
`rip >= 0x406552` break condition matched `_dl_aux_init` at `0x41c560`, reads were
taken *before* the instruction they were read for ran, glibc's `exit_function`
layout was guessed three times, and `ptrace`'s `-1` error return was read as data.
`PTRACE_SINGLESTEP` and the `delivering` fix both landed as real defects found on
the way (`e00d4f5`, `1699220`), and §4w's `fault_stop` gap is what made the last
step possible at all.

**A gap the fixed kernel had, now closed** (§4z): a **traced** task that faults
with a handler installed got neither the handler nor death -
`deliver_at_trap` (`src/syscall/linux/proc.rs`) refused anything with a tracer, so
the task re-faulted until `fault_repeats` ended it. The section that named it
asserted Linux never runs a handler under a tracer, and **that was the probe's
flaw, not Linux's rule**: `fsp`'s handler returned without repairing
the page, so every resume faulted again and the repeated stops read as protocol.
`fsp2` (both handler shapes, Linux 7.3.4) measures the truth - a
pass-on releases the signal to the program's own handler, which runs at the
faulting instruction on the tracer's next resume. The refusal is now narrowed to
one signal: a traced task may be served a delivery for the fault its tracer has
just released (`sched::released_fault`, `Tracing::passed_on`), and any other
pending signal still takes the refusal, whose reason (a stop off a trap frame has
no syscall context for the tracer) is untouched. `sched::deliverable_signal`
answers "which signal is next" without consuming it, and `requeue_keeping_record`
keeps the fault's own `si_code`/`si_addr` instead of overwriting it with
`SI_USER`. Pin: `t-ptrace-fault-stop`'s last two claims (a third child, a handler
that repairs the page, `_exit(7)` on one resume), green on both arms.

**The zygote crash is FIXED, and it was `st_nlink`** (2026-11-18, §4aa): every
Chromium child died of `IMMEDIATE_CRASH` at the same instruction, and reading that
instruction against the binary showed it is not a `CHECK` - Chromium **stats
`self/task/` and crashes on purpose when `st_nlink <= 2`**, because a task
directory with no tasks is an impossible kernel (`0xbc0709c` `cmp $0x2,%rbx` /
`0xbc070a0` `jbe` into `int3;ud2`). This kernel answered the flat `2` that any
untracked directory falls back to, because procfs overrode `nlink` **nowhere**.
Linux's rule measured on the host: `2 + real subdirectories` for every ordinary
directory - which is what makes `task/` `2 + tasks`, not a rule of its own - and a
constant `1` for `/proc/sys` and everything beneath it. Both are implemented now
(`ProcDir`'s `links: Links` in `src/vfs/procfs.rs`, `SysDir::nlink` in
`src/vfs/sysfs.rs`), the `/proc` root is left on the fallback and named as a gap
because its count follows the process table *and* ~400 links no formula fitted.
Pins: `a_proc_directories_nlink_counts_its_subdirectories` (host) and
`t-proc-nlink` (guest, `task/` `3 -> 5 -> 3` with `pthread_create`/join while the
same process's `fd/` stays `2`). **The zygotes no longer die**: the browser now
stays alive for 150 s of a sampled run where it used to vanish before 45, stderr
drops from 4513 to 2423 bytes, and `--dump-dom` is still 0 bytes - but the
failure is now a *hang* rather than a crash.

**The §4ab reading of that remaining fault was WRONG, and is corrected there.**
`report_user_fault` prints `error` in hex, so `error 14` is `0x14` = `P=0`,
`I/D=1`: an **instruction fetch from a page that is not present**, not the
"write into the library's own text" the first version claimed (that would be
decimal 14). The `PFDIAG` line saying `P=1` is taken *after* `resolve_anon_fault`
has already resolved the frame (§3l). So the fault is a demand-paging miss on an
executable's text page - this kernel's own path, not a library misbehaving and
not a syscall gap - which is item 3's question restated.

**And that demand-paging miss is now FIXED** (§4ai): it was a cooperative race,
not a single faulty reader. `claim_object_page` calls `frame_at`, which parks on
block I/O (§10.5), *outside* the table borrow; a second task faulting the same
page mapped it first, and the loser's `adopt_claimed` treated `try_map`'s
`PageTaken` as `FaultAnswer::Refused` and killed it. A diagnostic counter
measured it live — `ADOPT-RACE page=0x7eb918c66000 frame=0x3fa79000 task=TaskId(17)`
followed by `inotify_reader[714]: segfault … error 14 in /usr/lib/libdbus-1.so.3`
with `PFDIAG` showing the page present at a *different* frame. `finish_adopt`
now frees the redundant claimed frame and answers `Resolved` (Linux's
`VM_FAULT_NOPAGE`), pinned by `taken_page_returns_claimed_frame` in the sched
suite, whose counterfactual reddens exactly that case. **And the browser now
completes `--dump-dom`**: the same verbose instrument that gave `dom=0` and a
frozen stderr before the fix now reports `rc=0`, **zero segfaults**, and a
40-byte DOM (the empty serialized document), with 907560 bytes of ordinary
Chromium histogram output through `WebUI.ShownUrl` — a browser that ran the UI
path to completion. A **populated page with JavaScript** dumps too: a local
`file://` page's inline script replaced its `<h1>` text, and the serialized DOM
came back with the script's marker (not the static one) — file I/O, HTML parsing,
`document.getElementById` and script execution all completed, zero faults,
`rc=0` (§4ai). **The DOM path is repeatable, and its two scares were harness
defects** (§4aj): a bounded four-round run produced the DOM in all three rounds
that completed with **0/3 hangs** (the original 540 s hang was `timeout`'s
TERM-only `wait`, and the `poll spin` line it came with is benign); a run-4
`heap exhausted` panic was four rounds of orphaned zygote/renderer/`crashpad`
processes the harness left alive by killing only the launcher — a broad cleanup
that matched `chrome_crashpad` returned `MemFree` to 99.5% of boot every round
with zero panics, closing the kernel-frame-leak reading. A network page, a real
GPU/compositor path and a full desktop session remain unmeasured (§5).

**A second instance of the same defect, found by the pin - and FIXED** (§4aa):
the pin's own first control failed, because **tmpfs directories answered
`st_nlink = 2` whatever they held** - `RamDir` (`src/vfs/ramfs.rs`) implemented no
`nlink`, so `/tmp`, `/run` and `/dev/shm` were wrong here where the host answers
`3` for a directory with one subdirectory. The rule is the one above, and it was
measured on the host with rename, rmdir and a symlink walked one step at a time:
tmpfs and ext4 answer identically. `RamDir::nlink` now **derives** `2 +
subdirectories` from its own entries instead of maintaining a counter - the
counter would have to be moved by five paths, and the `rename` shapes are where
such a counter drifts. Claimed in `t-proc-nlink` beside the procfs ones; the
counterfactual is the three tmpfs claims that redden when the override is
deleted, with every procfs and sysfs claim staying green.

**`pthread_join` hung on two threads, and the cause was a per-group clear-tid word**
(2026-11-18, §4ac): the §3k multi-thread `r-x` probe re-run against the fixed
kernel reproduced something else - a 2-thread `pthread_join` never returning,
with the survivors parked on `block_until_nanos` and the futex contract itself
measured correct. `CLONE_CHILD_CLEARTID`'s address lived on `Mm`, which the whole
thread group shares, so the second `pthread_create` overwrote the first thread's
address and the first thread out cleared the *second* thread's word. Linux keeps
it in `task_struct`; so does this kernel now (`Task::clear_tid`), with the read
moved out of `release_exited`'s `else` arm so the last thread to leave clears its
word too. The pin is `t-thread-join`, and what it does **not** say is as measured
as what it does: `std::thread::join` and musl's `pthread_join` both passed on a
kernel carrying the defect (static glibc's is the one that hangs), so the pin
claims the narrower fact - each thread names its own word and reads it back, and
three threads answer three different addresses - which reddens on the pre-fix
kernel (`disk-prefix.img`: two claims red) and passes on the fixed one.

**And the browser then produced a DOM, once in three runs** (§4ad): the
clear-tid-fixed kernel answered `--dump-dom about:blank` with `vo=40` and
`rc=0`, where 40 bytes is the whole serialized empty document (39 + the newline
`--dump-dom` appends) - the first non-zero answer in this investigation, and the
first run in which the process **ended** instead of hanging. Two further runs on
the same kernel and command line produced nothing, one hanging until its budget
and one dying at 195 s, so the honest reading is **the path works and is
reachable, but one run's outcome is not yet predictable**, and a single green run
is not "Chromium works". What all three runs agree on: the zygotes no longer
crash, the browser survives far past the old 45 s wall, `CHECK`/`FATAL` is 0, and
the two `error 14` faults (`libdbus-1.so.3` at 15 s, `libnss3.so` at 45 s) are
**recorded and survived** rather than fatal - §4ab's corrected reading of them (an
instruction fetch of a not-present text page, i.e. a demand-paging miss) is
therefore the open question, not a Chromium bug. Next instrument: five
`--dump-dom` cases in one boot, to turn "sometimes" into a rate.

**The five-run instrument found a machine-killing panic instead of a rate**
(2026-11-18, §4ae): three of the five cases launched, none produced a DOM, and after
run 3 the kernel entered an **unbounded panic loop** - one site
(`src/mm/heap.rs`'s `borrow_mut`), 762709 repeats, 188436 lines of nothing else, and
not one line of the panic handler's own context (`panic_context()` never printed a
byte). Two facts multiplied: `Slab::alloc_large`'s **two refusal diagnostics were
`println!` calls made from inside the heap's own borrow**, and `println!` gathers
its line into a `Vec` *before* writing any of it - so the print re-entered the
allocator it was reporting a refusal for and panicked having emitted nothing (which
is also why those lines had never appeared in any log: absence was the mechanism's
own fingerprint, not evidence the path was cold). Then `panic = "abort"` kept that
borrow for ever, so every line the panic handler printed panicked again, and
`exit_qemu` was never reached. Fixed in both halves: a refusal is now **data**
(`Slab::Refusal` carried out to `KernelHeap::alloc`, which formats through the new
allocation-free `mm::Line` and writes with `console::write_bytes` after the guard
drops), and the panic path is **allocation-free** (`console::note_panicking()` sets
`PANICKING` as the handler's first instruction, routing `print_args` to the
streaming half it already had for the pre-ring boot). Counterfactual, measured:
with the print back inside the borrow the machine panics **once** per boot instead
of 762709 and now says why (`kernel stack: sp … not a task stack`, the last eight
syscalls, the kernel-text stack words); with the fix `mm-late.refusal_speaks` is
green in all six lanes. The case had to move to `Phase::ConsoleTx` to pin anything -
at `Phase::Heap` the console is still polled and allocates nothing, and the case
passed with the defect restored. Its first version then failed on a correct kernel
with "112 frames leaked", which was **the instrument measuring itself**: the
refusal line grows the console's log ring, so the check is the slot, not the frames.

Not a gap, recorded so it is not chased again: crashpad's `sched_getscheduler: ENOSYS (38)` is
**musl's stub** (the image is Alpine), answered before any syscall, not a kernel refusal and not
a probe; a raw-syscall reader gets `SCHED_OTHER` (§3o, §3q).

**Then the panic was gone and the log volume took its place - fixed** (2026-11-19, §4af): the same
five-run boot on that kernel wrote **439980 fault reports** from three sites and never reached run 3,
so the loop was always two defects. A program whose handler cannot repair its page re-faults for
ever - Linux lets it, and so does this kernel, because the loop is the program's own bug - but a
report here is an **allocating** line, and its volume was steerable by a userspace loop, which is the
one thing the worst-case rule forbids. `sched::signal::FaultRepeats` bounds it per (task, instruction):
the first three are reported, the rest are counted, and the count is said once when the site moves, so
nothing is lost but the repetition (measured: the same boot after the cap wrote 9 lines and the one
summary `went unreported 1210946 more time(s)`). The pin is a host test of the state machine;
`t-fault-report` still claims the first report of a site and is untouched.

**And the boot still ends - in the frame allocator, which is §8.0's named gap arriving in public**
(2026-11-19, §4ag): after two runs the machine had **zero free frames**, so the heap could not grow a
3 KiB slab, so a kernel allocation panicked and the machine ended. Three probes say what it is *not*:
a repeating fault does not eat frames (150 s of the same loop, heartbeat green throughout, no refusal),
a fault loop does not stall the machine (that was a shell waiting on a foreground child, read as death
a second time), and an exited child does return its frames (4.8 GiB touched through the reaper, twelve
rounds, not one refusal). It is **simultaneous** pressure: `USER_FRAME_RESERVE` (4 MiB, `src/mm/pframe.rs:59`)
is held back from user demand paging only, while the page tables of a 2.5 GiB address space are kernel
frames that spend it, and the heap is the first kernel allocation to need a *new* one afterwards. The
fix is not a bigger constant - a reserve with three claimants and one number is a promise to two of
them - it is the fallible heap §8.0 has always asked for.

---

## Remaining ABI support (gaps + services)
The full inventory — grouped by what they block, with each refusal's reason — is  
[notes/appendix-status-board.md](notes/appendix-status-board.md)'s **R.Remaining**. In one line each:  
the delivery *point* is Linux's on **both machines** now - a handled signal is handed over on the
way back to ring 3 from a trap, not only from a system call, so a program computing without kernel
entries is still interrupted 

**The child is born in the group a descriptor names: `CLONE_INTO_CGROUP`**
(`docs/uapi/` §5.1 item 105, landed 2026-10-25). The last unserved word of
`struct clone_args`, and the one §6.10 deferred honestly - *there is no cgroup
tree here for a descriptor to name* - which stopped being true when the tree
landed the day before. 

**Every pid door answers the caller's namespace's number, and a `CLONE_NEWPID` child's two `SETTID` words are not the same number**
(`docs/uapi/` §5.1 item 107, landed 2026-10-25). Found by item 106's own pin and named there rather
than hidden: inside a pid namespace, `fork`/`vfork`, `clone` and `clone3`'s return value, `wait4`'s
return value and `waitid`'s `si_pid` all answered the scheduler's **task slot**. A parent outside
the namespace cannot see it (the slot *is* its number), which is why every existing claim was
green; a parent inside one - a container's own process - got a number no other call accepts. 

**A stream's receive buffer is its window, and a listener hands it to the socket it accepts**
(`docs/uapi/` §5.1 item 98, landed 2026-10-21): item 58 made `SO_RCVBUF` Linux's number, but on a
stream the number governed nothing — a listener's option stayed on the listener and every accepted
connection was built with the default ring, where Linux copies `sk_rcvbuf` onto the accepted socket
(`inet_csk_clone_lock`) and sizes the window from it. 

**A thread is its group's child: `CLONE_THREAD` implies `CLONE_PARENT`** (`docs/uapi/` §5.1  
item 66, landed 2026-10-19): item 65's own residual. A thread's `real_parent` on Linux is the  
parent of the group it joined, so a worker's `getppid`, `status`'s `PP 

**The group's last thread is the process's death** (`docs/uapi/` §5.1 item 67, landed  
2026-10-19): item 66's named residual, and the answer to *when* a process exists to be waited  
for. Linux's `group_dead` is the group's **last** thread leaving, so a non-leader's  
`exit_group(2)` is the process's death — the parent reaps the **leader**, with the dying thread's  
code — and a leader that leaves first on the thread door is a zombie (`Z`, `WNOHANG` 0, not  
`ECHILD`) until its group ends. 

**A device node made by `mknod` carries the number `mknod` was given** (`docs/uapi/` §5.1
item 71, landed 2026-10-20): the last thing standing in front of the call's `dev` argument, and one
§5.2 had charged to a prerequisite it does not need — a number-to-driv 

**`MSG_PEEK` looks without taking, and the stack's own `peek` was the missing door**
(`docs/uapi/` §5.1 item 72, landed 2026-10-20): the last flag-word item on the IP receive path, and
the one §5.3 had parked behind a prerequisite that never existed — `tcp::Socket::peek` and
`udp::Socket::peek` have been in the stack all along, and what was missing was the reading of two
flags. Both doors refused `MSG_PEEK` with `EOPNOTSUPP` (honest while a peek could not be
preserved) and `t-sock-flags` pinned that. 

**A `recvmsg`'s data room is the whole chain, and a stream's fault is not a datagram's**
(`docs/uapi/` §5.1 item 73, landed 2026-10-20): the item the `MSG_PEEK` landing above left named.
Every receive door but the message door takes one buffer, so `recvmsg` had read the **first
non-empty iovec** and stopped — a `4+4+2` chain got four bytes of a ten-byte message and answered
4 — and a zero-length data room was `EINVAL` for every family. 

**A raw socket's receive is a datagram's, and its hop count is read off the packet**
(`docs/uapi/` §5.1 item 74, landed 2026-10-20): the two receive shapes item 73 left named, both of
them named around a host that holds no `CAP_NET_RAW` - a zero-length data room answered `EINVAL`
and `MSG_PEEK` answered `EOPNOTSUPP`, because no probe could open the door. The probe makes the
capability instead of waiting for it: `unshare(CLONE_NEWUSER|CLONE_NEWNET)` hands the whole set
inside a user namespace of its own, and a network namespace that namespace owns is one
`ns_capable(CAP_NET_RAW)` answers for (item 43's rule from the other side). `lo` up, ICMP echo
*replies* to itself (type 0, the one the kernel's own ICMP input does not answer, so one send is
one packet), and every answer is the datagram's 

**The x86_64 signal frame carries the interrupted floating-point image, and a frame that names
none resets it** (`docs/uapi/` §5.1 item 75, landed 2026-10-20): the first machine's `rt_sigframe`
was 440 bytes, `sigcontext.fpstate` was null, and `rt_sigreturn` r 

**AF_UNIX's receive doors look without taking, and a datagram's `MSG_TRUNC` is its own length**
(`docs/uapi/` §5.1 item 76, landed 2026-10-20): both flags were refused `EOPNOTSUPP` on every
unix door. 

**Netlink's and `AF_PACKET`'s receive doors look without taking, and a truncated answer names
its own length** (`docs/uapi/` §5.1 item 77, landed 2026-10-21): item 76's named residual on the
two families that were not reading the flag word. A `NETLINK_ROUTE` ` 

**A named `SOCK_SEQPACKET` connection keeps its message boundaries, and its messages carry
their descriptors** (`docs/uapi/` §5.1 item 78, landed 2026-10-21): the last divergence in the
AF_UNIX family. A listener reached by a name handed `accept` a `DuplexEnd` 

**A send's destination on a connected AF_UNIX socket is the type's rule: a seqpacket connection
drops it, a datagram connection honours it** (`docs/uapi/` §5.1 item 79, landed 2026-10-21):
item 78's named residual, which turned out to be two opposite rules wea 

**A datagram aimed at a path naming another type is `EPROTOTYPE`; an abstract name of another
type stays `ECONNREFUSED`** (`docs/uapi/` §5.1 item 80, landed 2026-10-20): item 79's named
residual. A datagram send or connect answered `ECONNREFUSED` for any live 

**A seqpacket socket with no peer sends nothing, whatever the name says: `ENOTCONN`**
(`docs/uapi/` §5.1 item 81, landed 2026-10-20): item 79's other named residual. An unconnected
or listening `SOCK_SEQPACKET` socket has message doors but no peer; the doors recognised only
sockets that carried messages, so the shape fell through to `ENOTSOCK` (88), a named `sendto`
included. 

**A descriptor's filesystem is the one it was opened on, not the root's** (`docs/uapi/` §5.1
item 89, landed 2026-10-21): `fstatfs(2)` answered by inode identity - a mount's own root inode
named that mount and everything else fell through to `/` - so every reg 

**Every mount now carries an `f_fsid` of its own instead of a zero they all shared** (`docs/uapi/`
§5.1 item 90, landed 2026-10-21): `f_type` names the *kind* of filesystem - two ramfs mounts, or
two ext4 mounts, share it - so a caller comparing two mounts thr 

**A socket's buffer size is Linux's number, and a datagram queue is the size it names**  
(`docs/uapi/` §5.1 item 58, landed 2026-10-18): the pair the status board carried as  
record-only was wrong in both halves - the figure stored was the caller's rather than Linux's,  
and the figure governed nothing. 

**Giving the terminal back is the session's act, and only the session's** (`docs/uapi/` §5.1  
item 57, landed 2026-10-18): `TIOCNOTTY` is the residual item 56 named and did not serve. Linux  
answers two different things about *who* asks, measured whole on a 

**A terminal's foreground group is the session's, and a reader is not its owner** (`docs/uapi/`  
§5.1 item 56, landed 2026-10-18): the last divergence §5.2's terminal entry carried. Linux keeps a  
tty's foreground group strictly as *session state* — set when 

**A `poll` with no descriptors is a wait, and `pause()` is that call on arm64** (`docs/uapi/` §5.1  
item 55, landed 2026-10-18): a zero-`nfds` `poll`/`ppoll` answered `0` at once where Linux waits  
out the timeout (`poll(NULL, 0, 100)` answers after 100.1 ms 

**`/proc/<pid>/smaps` is served, and the three numbers this kernel cannot derive are a rule**  
(`docs/uapi/` §5.1 item 54, landed 2026-10-18): each record's header is that mapping's `maps` line  
byte for byte (both renderings of one gatherer, `procfs::mapping_lines`), then Linux's twenty-four  
field lines in Linux's order. `Pss`, the shared/private resident buckets and `Referenced` are the  
three this kernel's model cannot answer - no mapcount, no dirty bit with a page cache, no accessed  
bit - and each reads what the model does support rather than a fabricated number.

**A wait's two writes go where Linux's go — the wait, the rusage, then the record** (`docs/uapi/`  
§5.1 item 51, landed 2026-10-18): item 34 gave both wait doors the caller's `struct rusage`; what it  
left was *where* the writes sit, which only a caller with 

**`__WCLONE` narrows a wait to the kind of child `clone` named** (`docs/uapi/` §5.1 item 50, landed  
2026-10-18): `clone`'s low byte is the signal a child's death should report, and Linux reads it back  
at the other end — a child born to report `SIGCHLD` and 

**A `clone` child's own exit signal is what its death reports** (`docs/uapi/` §5.1 item 59, landed  
2026-10-18): item 50 read `clone`'s low byte at the *waiting* end; this is the other end — Linux's  
`do_notify_parent` sends the byte's own signal, so a `fork 

**A read of a watched file reports `IN_ACCESS`** (`docs/uapi/` §5.1 item 60, landed 2026-10-19):  
the inotify module's own header had carried `IN_ACCESS` as a deliberate non-event since it landed,  
on a rationale that had gone stale — "the read path does not bump atime" — while the ext4 read path  
had since grown the `relatime` bump, and a read is an access whatever the stored time then says.  
Linux's `fsnotify_access` sits at the syscall boundary, not in the VFS, because the kernel's own  
readers (`read_file`, the `execve` ELF load) reach `File::read` too and `kernel_read` reports  
nothing. 

**A write of a watched file reports `IN_MODIFY`, once per call** (`docs/uapi/` §5.1 item 61, landed  
2026-10-19): the write half of the same rule, and item 60's own named residual. A `copy_file_range`  
or a pipe→file `splice` wrote through `Inode::write_at`, 

**`numa_maps` and `smaps_rollup`: the two other spellings of `smaps`' accounting** (`docs/uapi/`  
§5.1 item 62, landed 2026-10-19): `/proc/<pid>` had `maps` and, since item 54, `smaps` — and  
neither of the two files `docs/uapi/` §5.2 had already measured, s 

**`/proc/<pid>/stat`'s `exit_signal` is the task's own byte, and a thread's is `-1`** (`docs/uapi/`  
§5.1 item 63, landed 2026-10-19): the field item 50 and item 59 both named and left standing ("a  
rendering nothing pins"), and the last named thing on the ` 

**A thread's tid names a `/proc` directory, and a dead thread names nothing** (`docs/uapi/` §5.1 item  
64, landed 2026-10-19): the gap item 63's pin found and §5.2 carried, and the last name a thread's  
record had. This tree's `/proc` directory was a *leader 

**A task's `children` are its own, and the parent a record names is its group** (`docs/uapi/` §5.1  
item 65, landed 2026-10-19): item 64's residual, and the last word on *which task* a record points  
at. `children` is reached through the *group* — `/proc/<pi 

**The `F_GETFL` word is the caller's own** (`docs/uapi/` §5.1 item 49, landed 2026-10-18): Linux  
answers `filp->f_flags`, so a caller that compares the word against what it opened with agrees — its  
mode, `O_DIRECTORY`, `O_NOFOLLOW`, `O_PATH`, `O_SYNC`, `O_ASYNC`, `O_DIRECT`, `O_NOATIME` — where  
this kernel answered the mode plus `O_APPEND` and `O_NONBLOCK` and nothing else. The open now records  
the word it was asked for (`File::born`), minus exactly what the open *spends* (the creation flags  
and `O_CLOEXEC`, which is a descriptor flag), and `F_SETFL` still reaches only its own bits — the  
split Linux's mask makes rather than a rule of this kernel. Two members of Linux's word stay  
deliberately missing and named in `docs/uapi/` §5.2: `O_LARGEFILE`, which this kernel neither defines  
nor invents, and two of the five bits Linux's `SETFL_MASK` carries (`O_ASYNC` and `O_DIRECT` are  
reported when an open asked for them but cannot be set afterwards — `O_ASYNC` for want of  
`fasync`/SIGIO plumbing, `O_DIRECT` for want of a direct-I/O path and because its number is  
machine-specific). The third, `O_NOATIME`, became settable 2026-11-13 (§6.148, item 265).

**The device tree removes a directory it made** (`docs/uapi/` §5.1 item 48, landed 2026-10-18): the  
`mpos: syscall 84 (path /dev/dri/by-path) -> EOPNOTSUPP` a boot printed once per boot was udev's  
per-boot idiom — remove that directory, then publish the `by-path` links under it again — meeting a  
filesystem that had no `rmdir` at all and an `unlink` that took a directory as readily as a device  
node, so the two doors were not a split. Both nodes own the door now, with Linux's order in front of  
the name going (`ENOTDIR` for a kind that is not a directory, `ENOTEMPTY` for one that still holds  
something), a refused `rmdir` therefore takes nothing away, `unlink` answers `EISDIR` where it used to  
remove, and the mount point's `EBUSY` was already the mount layer's (item 45). The boot that logged  
the line is quiet now and its `by-path` links are published. One shape stays named in `docs/uapi/`  
§5.2: a driver's own node cannot be re-made through `mknod` here — the device tree's names come from  
the drivers.

**A directory is not a byte stream** (`docs/uapi/` §5.1 item 47, landed 2026-10-18): its four read  
doors answer `EISDIR` — the *kind* before the *count*, so even a zero-length read of one is refused  
where the same count on a file is `0` — where this kernel answered `EOPNOTSUPP`, and `sendfile`'s  
*source* question answers `EINVAL` beside it, a different word for a different reason (the copy is  
a splice, and a directory has none). The write half needs no word of its own: a directory cannot be  
opened writable at all, and that refusal is where its `EISDIR` comes from.

**A FIFO is a channel now, not a file** (`mknodat(S_IFIFO)` served 2026-10-16, `docs/uapi/` §5.1  
item 26): its `open` runs Linux's **rendezvous** — a reader and a writer meet at the name, a  
peerless open parks (or is `ENXIO` under `O_NONBLOCK`), a parked reader counts as a reader so the  
arriving writer releases it, and the buffer is discarded when both counts reach zero — and the one  
shape that open used to leave behind is closed too (`docs/uapi/` §5.1 item 28, landed 2026-10-17): a  
**fatal** signal now *ends* the park instead of ending the task inside it, so the count comes back  
before the death, which happens at the syscall gate — Linux's own order, where `err_rd:` runs on  
`ERESTARTSYS` and the task dies after the syscall has unwound. `mknod`'s `dev` argument **carried no device number until item 71 landed on 2026-10-20** — a node
made here now reports the pair the caller named and `open(2)` of it answers `ENXIO`, no driver stands behind any number `mknod` can be given — this kernel's devices are objects a
driver published under a name, rather than entries in a table keyed by that word.

**A procfs/sysfs node reports its own word, not the kind's default** (`docs/uapi/` §5.1 item 37,  
landed 2026-10-17): both trees are filesystems that keep no modes, so every directory answered  
`0755`, every file `0644` and every link `0777` whatever Linux's 

**A device node asks `CAP_MKNOD` now** (`docs/uapi/` §5.1 item 36, landed 2026-10-17): exactly the  
two device types do — `S_IFREG`/`S_IFIFO`/`S_IFSOCK` nodes are served to a caller holding not one  
capability — in Linux's place in the order (after the type, the name, the name's existence `EEXIST`  
and the directory's own `EACCES`), with the character node whose `dev` is `0` served too, because  
that is how overlayfs spells a whiteout. The corner this paragraph used to name — Linux asks  
`capable(CAP_MKNOD)`, which is the **initial** user namespace, where this kernel's checks asked the  
caller's own — **closed 2026-10-17** (`docs/uapi/` §5.1 item 38): the capability model now carries  
the two questions Linux asks (`capable()` for the initial namespace, `has_effective()` for the  
caller's own), and the four gates whose Linux rule is `capable()` ask it — `mknod`, `FS_IOC_SETFLAGS`  
at the driver's/`fileattr_set`'s door, `reboot` and `syslog` 

**And the two object-shaped scopes landed the same night** (`docs/uapi/` §5.1 item 42): a capability
question about a namespace *object* asks that object's owner, not the caller's own standing —
`setns` asks `ns_capable(ns->user_ns, CAP_SYS_ADMIN)` about the namespace being **joined** and
`AF_PACKET` asks the same of the network namespace the socket is opened in, so a caller inside a
bare user namespace holding the whole set *in it* is refused the mount namespace it is standing in
(the no-op every other kind serves, which is what proves the question comes first) and served one
made inside its own. `vfs::ns`'s new owner table records whose each namespace is where it is made —
with a user namespace its own owner, Linux's `ns_common::user_ns` — and `userns::Caller::capable_in`
is the walk: the target is the caller's and the set is the answer; the machine's own reached from
below is not privileged over it; the caller *made* the next one down and holds every capability in
it whether or not its own set carries the bit; otherwise up one rung. That rung's last named gap
was **closed the same day** (`docs/uapi/` §5.1 item 44): a namespace descriptor *is* the namespace
now — the procfs link's followed name denotes a namespace-shaped file (`vfs::ns::NsFile`) holding
the object resolved at the open, so `setns` joins the namespace the descriptor named rather than
wherever its maker stands by then, and `stat`/`fstat` report a regular `0444` file whose `st_ino`
is the namespace's **own** number, which is what Linux's `nsfs` inode is
(`docs/notes/probes/probe_ns_fd_stat.c`: `lstat` symlink `0777`, `stat`/`fstat` regular `0444` with
`st_ino` `4026531832`, size 0, `read` `EINVAL`, `lseek` `ESPIPE`, a write-ish open `EPERM` for
root and unprivileged callers alike and `O_APPEND` served; `probe_ns_fd_pin.c`: the
three readlinks `4026531832`/`4026532932`/`4026531832`). `lstat` and `readlink` keep answering
live, because they stop at the link — the split Linux makes.

**And the third raw door was measured and closed with it** (`docs/uapi/` §5.1 item 43): the *same*
question in the door `ping` and a DHCP client take — `AF_INET`'s `SOCK_RAW` — which asked the
caller's own effective set for `CAP_NET_RAW` where Linux asks the network namespace's owner, exactly
as `AF_PACKET` does. The measurement is the other probe in the same three positions
(`docs/notes/probes/probe_rawip_ns.c`, Linux 7.2.9): the machine's root served, a caller inside a bare user
namespace holding the whole set *in it* refused `EPERM`, the same caller served the moment it has a
network namespace of its own — so the refusal was never about the set. Both raw doors now ask one
helper (`net::socket`'s `net_ns_capable`), because the two are one question and a second copy of it
is a second place to drift; `t-ns-net`'s section walks both doors in one child. Nothing else moved:
the capability is still asked **before** the protocol is judged, and a root caller is privileged
over the machine's own network namespace, so no guest answer that existed before changed.

**A mount point answers the mount, and a name a mount sits on may not be taken away**  
(`docs/uapi/` §5.1 item 45, landed 2026-10-18) — the last named divergence in the filesystem's own  
resolution, and the one §5.2's entry had called "not a two-line fix" because one helper answered two  
questions: the no-follow resolver looked the last name up *in its parent*, so the crossing the  
walking resolver performs on every child it looks up never happened for the final component  
(`lstat("/proc")` answered the ramfs directory the initramfs made, `0755`, where `stat` answered the  
mounted root's `0555`), while the make-or-remove doors want that same covered name — Linux's `rmdir`  
of a mount point is `EBUSY`, not the removal of the mounted root. ** 

**The three procfs names Linux makes links are links** (`docs/uapi/` §5.1 item 46, landed  
2026-10-18) — the third and last named consequence of item 37, and the one that program's own header  
carried from the other side: `/proc/self`, `/proc/thread-self` and `/proc/mounts` are `0777` links  
on Linux, where this kernel answered a directory (a mirror of the reading process) for the first two  
and a plain `0444` file for the third. ** 

**A child's death is one `SIGCHLD` record, and it is Linux's** (`docs/uapi/` §5.1 item 29, landed  
2026-10-17): the second book this kernel kept for "an exit whose signal is unread" is deleted — the  
exit queues the real signal with `CLD_EXITED`/`CLD_KILLED` 

One of those "buffer sizes" is served now, and the *blocking* half of it was the last of it: a  
**blocking UDP send waits for the send buffer** (`docs/uapi/` §5.1 item 27, landed 2026-10-16) — the  
wakeup source it was waiting for turned out to be the stack' 

---

*The phase-by-phase effort/impact table this file used to end with is retired: P1–P9's estimates  
predated Phases 12–15 landing, and "Recommended order: P1 → … → P9" orders work the status board  
above marks done. What is open lives in the board and the moves above; `docs/notes/`'s appendix  
carries the per-phase history.*
- [x] **`getcpu`'s two output pointers are two writes** — a bad `node` answered `EFAULT` and threw (§6.128)
- [x] **`/proc/<pid>/stat`'s `tty_nr`, `tpgid` and `session` are three answers** — fields 6, 7 and 8 (§6.129)
- [x] **`/proc/<pid>/stat`'s minor-fault columns are counters** — fields 10/11 

- **Item 274 — `getresuid`/`getresgid` write four bytes, not eight** (2026-11-14). The user's
  chromium died in musl's `a_crash()` a few instructions after `getresgid`: this kernel stored each
  id through a `*mut u64`, and glibc's three `uid_t` locals are four bytes each, so every call
  overwrote the words above them. Linux's shape measured first 

- **Item 275 — `/proc/sys/fs/inotify`: three ceilings that are policy, not constants** (2026-11-14).
  Chromium logged `Failed to read /proc/sys/fs/inotify/max_user_watches`; the numbers existed only as
  `const`s inside `src/vfs/inotify.rs` 

- **Item 285 — `/dev/zero` maps, and the descriptor's access mode is judged first**: `§5.6` left
  `/dev/zero` answering `ENODEV` where Linux maps it, calling the prerequisite "a zero-page mapping
  operation". Measured first, the prerequisite turned out not to exist: what `/dev/zero` hands a
  mapping is **fresh private anonymous memory** 

- **Item 286 — a timer's `siginfo_t` carries its handle and its miss count**: the
  `SI_TIMER` arm is `{ si_timerid; si_overrun; sigval }` and this kernel wrote only
  the payload — every timer record delivered `si_timerid` 0 and `si_overrun` 0, and
  `signalfd` left the flat struct's `ssi_tid` (byte 24), `ssi_overrun` (32) and
  `ssi_int` (44) at zero, so even a `sigqueue` payload read as 0 through the `int`
  view. Measured first on Linux 7.3.4, for `SIGALRM` and `SIGRTMIN+3` alike 

- **Item 287 — a deleted timer's record is freed, and the pending bit is left standing**:
  §6.166 closed with this as a named divergence — "this kernel keeps the record, Linux
  frees the `sigqueue` and a take answers `EAGAIN`". Measuring it showed the sentence was
  wrong in both directions. Linux frees the record and **leaves the pending bit set** 

- **Item 288 — a `CLOCK_THREAD_CPUTIME_ID` timer counts its creating thread, and is
  disarmed when that thread ends**: §6.166's gap 2 named the refusal with a reason that
  had never been measured — "the clock belongs to the creating thread while the timer
  hangs off the group and outlives it; Linux freezes the clock when the thread dies, and
  this table cannot express a frozen reading". The ownership half was right; the
  mechanism half was **wrong**. 

- **Item 289 — the clock's thread and the signal's thread are two roles**: §6.168
  separated them in code and named the gap in its own list — a
  `CLOCK_THREAD_CPUTIME_ID` timer's **clock** is the creating thread's CPU while its
  `SIGEV_THREAD_ID` **target** is the thread the caller named, and no fixture exercised
  a pair that differs, so "the record goes to the named thread" was a reading of the
  code. 

- **Item 290 — `si_code` names the door that raised the signal**: every sender door wrote
  `SI_USER` (0), so a receiver could not tell `tgkill` from `kill` — and `libc`'s `raise`
  **is** `tgkill`, which makes the wrong code reachable from a plain C program.
  `SI_TKILL` (-6) was already defined in `src/sched/signal.rs` (with its own measured note
  about `rt_sigqueueinfo` refusing it) and never used as a *sender's* code. 

- **Item 291 — `UFFDIO_COPY` is one page, and the span it accepted was a user-steered
  allocation**: found by scanning the syscall layer for an allocation whose *size* is the
  caller's, chasing §8.0's remaining allocator gap. Most candidates were properly capped 

- **Item 292 — a symlink target is `PATH_MAX - 1`, not one `NAME_MAX` component, and
  its inode's `size` was an allocation**: the inventory §6.172 said was owed — a hand
  walk of the syscall-facing layers for a length the caller *or the medium* supplies
  that reaches an allocation. The syscall layer came out clean 

- **Item 293 — the paired-door audit: `mknod` kept a body beside `mknodat`, and the two
  had drifted**: the audit §6.173 named. Item 292 found its defect through a *pair* of
  doors that a per-arm gate alone could not indict, and closed by naming the rest — this
  is that walk, and the method matters more than the result: every legacy syscall is
  Linux's `*at` form with `AT_FDCWD`, so the safe implementation is the one the dispatch
  already uses for `unlink`/`mkdir`/`rename`/`utimes`/`link` — build the argument list
  and call the `at` handler. Per pair: does the legacy name **delegate** or keep its own
  body? Seven do, two did not 

- **Item 294 — `dup3` accepted `O_CLOEXEC` and never installed it**: the argument-shaped
  half of §6.174's audit, and the same shape one level down — two doors offering one
  promise in different spellings, where both accepted it and one kept it.
  `handle_dup3`'s doc said "`dup2` with `O_CLOEXEC`", and its body validated the flag,
  dispatched `old == new` and unknown bits to `EINVAL`, then called `install_at` — which
  sets `flags[slot] = 0`, because clearing close-on-exec is exactly what **`dup2`** owes.
  `dup3` inherited the clearing and never undid it, so a caller asking for close-on-exec
  got a plain descriptor and leaked it across `execve` — nothing fails loudly, because a
  descriptor outliving an `execve` is a security property ordinary programs do not notice
  missing. 

- **Item 296 — the flag-to-getter sweep: `EFD_SEMAPHORE` was refused, and two claims were
  pinning comments**: the "flag accepted, effect never checked" gap had produced two
  defects in a row (§6.172's `UFFDIO_COPY`, §6.175's `dup3`), so instead of another pair
  this walks **every flag → getter pair** in one probe — `O_CLOEXEC`/`EFD_CLOEXEC`/
  `SFD_CLOEXEC`/`MFD_CLOEXEC` at `F_GETFD`, `O_NONBLOCK` and its three spellings at
  `F_GETFL`, `O_APPEND` by behaviour, `O_DIRECTORY` by refusal, `EFD_SEMAPHORE` by what a
  read returns. Twelve rows; all correct on Linux 

- **Item 297 — `O_PATH` was recorded and never enforced, so a descriptor that names was
  reading**: the third flag sweep, over the flags that have **no** getter. It split in
  two, and the first half came out **clean** — seven behavioural rows 

- **Item 298 — `O_PATH` as a dirfd, and two probes that measured the libc**: §6.177
  closed with this pairing as the flag's largest remaining use, and the walk is fourteen
  rows over Linux 7.3.4 (`t.c`). **One real defect, and it was not
  about `O_PATH`**: 

- **Item 299 — the rest of `O_PATH`'s refusals: seven doors served what nine must refuse**:
  §6.178's gap list said the predicate existed and "each is one line — but a line nobody
  has written is a gap, not a guarantee". This is the rest, and the sentence was right
  about the cost and wrong about the size: **seven more doors** needed it, two not merely
  lenient. Measured raw on Linux 7.3.4 

- **Item 300 — `fcntl`'s own `O_PATH` split: the commands that ask are served, the ones
  that act refuse**: the family §6.179 left for last, whose gap list said "this kernel's
  `fcntl` was not re-read for those two refusals, so the half that is wrong could be in
  either direction". The shape of the answer is why it belongs to the `O_PATH` family
  rather than the lock family: **`fcntl` is a table, and `O_PATH` partitions it.**
  Measured raw on Linux 7.3.4 

- **Item 303 — `O_PATH`'s last nine doors: a descriptor that names could read, copy,
  flush and lock**: §6.180's largest named gap ("`mmap` of an `O_PATH` descriptor is
  `EBADF` on Linux and was not swept"), and one grep for the predicate sized it —
  `is_path_only` had twelve call sites, all path or `*at` doors, and **nine calls that
  read or write an inode through a descriptor** had none. The mechanism is structural:
  they do not pass through `File::pre_read`/`pre_write`, where §6.179 put the rule; each
  calls `Inode::read_at`/`write_at` (or the lock table) directly. A rule at a funnel is
  only a rule for what enters the funnel. 

- **Item 304 — the open that asks the file's mode nothing, and the gap list that said it
  could not be pinned**: item 303's own fourth gap closed, and its stated reason was
  false. It read "the claim needs a file the guest's payload may not read — which the
  sweep's root payload cannot make without a second uid"; but `t-proc-access` and
  `t-affinity-rules` have `fork`ed to `nobody` for months and the id exists in both
  images. **A gap closed by naming a prerequisite nobody re-checked** — and it mattered
  more than the sentence suggests, because item 303's nine refusals hold *only because*
  the open asks nothing, while **the sweep's payload is root, where `CAP_DAC_OVERRIDE`
  answers every mode question "yes"** — so a claim made in the payload's own process
  would have stayed green through a regression of the fix's most important half. Measured
  on Linux 7.3.4: the owner's own `0000` file refuses `O_RDONLY` with `EACCES` and
  **serves `O_PATH`**; `/etc/shadow` 

- **Item 305 — the five door-shaped gaps the `O_PATH` family left open, all in one
  pass**: item 303 named four, item 304 closed one of its own, leaving three of 303's
  — and **one of 303's four was stated wrongly**. `syncfs` was never `ENOSYS`: the
  dispatch arm has existed all along and only the `O_PATH` check was missing, and the
  door is not "regular files only" either 

- **Item 306 — `O_PATH` as a dirfd, and the dirfd-relative link that compared two
  trees**: §6.179's named gap ("the flag's largest remaining use … the probe only
  used it as a *subject*"). Measured on Linux 7.3.4: **twelve** `*at` doors all
  serve an `O_PA 

- **Item 307 — renaming a directory: the comment said the subtree would have to
  move, and the tree does not work that way**: `renameat2` had no `NodeKind::Dir`
  arm at all (`_ => return err::EISDIR`, "a directory rename would have to move the
  whole subtre 

- **Item 308 — `RENAME_EXCHANGE` swaps two names, and neither name moves**: §6.186
  left this (with `RENAME_WHITEOUT`) at `EINVAL`; with the directory rename landed
  the first became servable. Measured on Linux 7.3.4
  (`rex.c/rex2.c/rex3.c/rex5.c`): two fil 

- **Item 309 — `RENAME_WHITEOUT`: the support was already there, and the note said
  it was not**: §6.187 left the flag refused with the reason "`mknod` of a char device
  is `ENXIO` because no driver stands behind any number, so creating one would be an
  object nothing in the tree can interpret". **Two of those three clauses are false**:
  `mknod` of a char device *is* served on a memory filesystem 

- **Item 310 — `execveat`: the door that runs a descriptor's own file**: found by a
  **census** rather than a gap list — libc's `__NR_*` table minus `nr_x86_64.rs` gave
  **86 numbers the kernel never declares**, most dead 

- **Item 311 — `ioprio_get`/`ioprio_set`: the block layer's ABI, and four drafts the
  measurement corrected**: the next pair from item 310's census (libc's `__NR_*`
  minus `nr_x86_64.rs`). Neither number was declared, so the dispatch answered
  `ENOSYS`; `ionice(1)` is the caller everybody has. **The measurement corrected the
  draft four times**, and each is a rule a written-from-memory version gets wrong:
  the `IOPRIO_WHO_*` values are **1, 2, 3** (not 0, 1, 2 — the draft would have
  answered `EINVAL` for every real caller); **bits above the 16-bit word are
  truncated, not refused** 

- **Item 312 — `tee`: the pair to `splice` that does not consume its source**:
  the third of item 310's four census calls, and the cheapest because `splice` was
  already here. The number was never declared, so the dispatch answered `ENOSYS`;
  `tee(1)` is the caller everybody has. 

- **Item 313 — `vmsplice`: the direction the man page does not prepare you for**:
  the last of item 310's four census calls (`execveat` 310, `ioprio_*` 311, `tee`
  312, this). Measured on Linux 7.3.4
  (`vms1.c/vms2.c/vms3.c`): a pipe's **write** end takes t 

- **Item 314 — the legacy `eventfd(284)` and `inotify_init(253)`: not aliases of
  their modern twins**: a **second** pass over item 310's census, because the first
  skipped these two as "the modern call exists, so the legacy one is the same" —
  which the measurement shows is wrong. On Linux 7.3.4 

- **Item 315 — the `pkey_*` trio: a refusal with a measurement behind it**: found
  walking the census after items 310–314 landed five calls. Measured on Linux 7.3.4
  (`pkey.c/pkey2.c/pkey3.c/pkey4.c/pkey5.c`): keys numbered from
  **1**, **15** of them then 

- **Item 316 — `rt_tgsigqueueinfo`: the door that names one thread, and the pair
  that must agree**: found by walking the census for a **sibling** —
  `rt_sigqueueinfo` (129) has been served for a long time, `rt_tgsigqueueinfo` (297)
  was never declared. The pair is the point: the first names a **process** and lets
  the group pick a thread that may take the copy; the second names a thread and
  nobody else may. 

- **Item 317 — the legacy POSIX AIO family: a context handle, not a ring**:
  `io_setup`/`io_destroy`/`io_submit`/`io_getevents` (206/207/209/208, plus
  `io_pgetevents` 333) — all undeclared, so a libaio caller heard `ENOSYS` from the
  first of them. **This is not `io_uring`**: that is a ring of shared memory (425,
  served since item 115), this is a context handle plus `struct iocb` pointers, and
  the shared prefix is a trap. 

- **Item 318 — `getdents`: the directory reader one header byte from its twin**: a
  **sibling**, not a leftover — `getdents64` (217) has been served for a long time,
  `getdents` (78) was never declared, so a program built against an old glibc heard
  `ENOSYS`. Most of the census's remaining numbers are dead calls or whole features;
  this is a second spellling **whose records differ**, which is exactly where "the
  modern call exists, so the old one is the same" is wrong. 

- **Item 319 — `kcmp`: comparing two processes' resources by identity**: `kcmp(312)`
  was undeclared, so a checkpoint/restore tool (`criu` and friends) heard `ENOSYS`
  on the one call that answers "is this the *same* kernel object in both processes"
  — no o 

- **Item 320 — `cachestat`: a refusal because four of its five fields would be
  lies**: `cachestat(451)` reports page-cache residency **and** the dirty,
  writeback and evicted counts beside it. This kernel has a cache, so the first
  question was whether the five fields map onto it 

**Item 323 — the ext4 handle cache keeps one incarnation per number, not one per lifetime
(§6.202, LANDED 2026-11-19).** `Core::handle` cached every `(ino, generation)` it had ever minted and
never removed one: measured over twenty `create`/`unlink` cycles on the standard fixture the map grew
`1 -> 21`, one monotonic entry per cycle, because the allocator bumps a number's generation on every
reuse (§6.72). `apk upgrade` is that shape at thousands of files through one mount, so the growth was
unbounded in a way no constant could cap. The fix drops every cached entry for **that one number**
whose generation is not the current one, at the point where a lookup has already missed — a superseded
entry can never be served again 

**Item 324 — a page table's missing frame was answered as "your address is busy" (§8.0.4, LANDED
2026-11-20).** `AddressSpace::try_map` answered one error value, `PageTaken`, and both machines built
it from a match with more than one interesting arm: x86_64's `Err(_) => return Err(PageTaken)` swallowed
`MapToError::FrameAllocationFailed` (the walk asked `FramePool::allocate_frame` and got `None` — a
refusal `FramePool` already represented), and aarch64's `Tables::map_page` →
`next_table` → `frame()` did `alloc_frames(0).expect("out of frames for the kernel's page tables, which
cannot be recovered from")`, so a `MAP_FIXED` that needed one new table **panicked the machine**. The
wrong-refusal half was quieter and just as wrong: `mmap` told a process `EEXIST` for an address that
was free on a machine with no memory, and the `ENOMEM` path never ran. `PageTaken` became
`pub enum MapError { PageTaken, NoFrame }` 

**Item 325 — an allocation the machine cannot serve now names itself and stops deliberately instead of
panicking (§8.0.5, LANDED 2026-11-20).** `KernelHeap` never panicked — it answered null and printed its
own refusal — but with no `#[alloc_error_handler]` in the tree, Rust's default `handle_alloc_error`
panicked under `panic = "abort"`, so the machine's last words were
`KERNEL PANIC: memory allocation of 1245184 bytes failed`: no context, and a panic payload formatted
out of the memory it had just run out of. The crate now carries `#![feature(alloc_error_handler)]` and a
handler in `src/mm/mod.rs` (the crate that owns the allocator) that reaches the kernel through a new
`Kernel::allocation_failed(size, align) -> !` door, so `mm` still names only `arch` and `boot` —
`cargo xtask depgraph` confirms no edge appeared. The impl builds one line with the existing
non-allocating `Line` builder 

- **326. `/proc/<pid>/maps` and its three siblings answer `ENOMEM` instead of ending the machine** —
  the first user-facing growth path made fallible end to end (2026-11-20,
  `docs/notes/08-security-hardening.md` §8.0.6). The body is rendered into a `Body` that `try_reserve`s
  before every append and refuses a byte short as `VfsError::NoMemory` 

**Item 327 (named, not built): the descriptor table is still one flat `Vec`.**
Its growth is fallible as of 2026-11-20 - `want_room` (`src/vfs/file.rs`) asks
`try_reserve` and answers `ENOMEM`, so the order-9 stop the squeeze probe found
(`allocation failed: 1 

**Item 327 (LANDED 2026-11-20): the descriptor table describes its slots in blocks.**
`FdTable` holds fixed 1024-slot blocks (8 KiB of descriptions, 4 KiB of flags - order
1 and order 0), so no descriptor growth asks for a contiguous run that grows with the
table; the flat `Vec`'s order-9 ask (1 245 184 bytes at the 155 648th slot, §8.0.6) is
gone. Every promise in the checklist is unchanged and pinned by
`a_descriptor_table_crosses_its_blocks_without_losing_a_number`, whose counterfactual
reddens exactly it (836/1 with block 0 read for every block, 837/0 restored). Measured
on the machine: the pipe phase that stopped at `ENOMEM` after 8 910 pipes now makes
60 000. The next flat collection the same probe finds is a 2 MiB ask (262 144
eight-byte entries) - named as the next item, not this one.

**Item 328 (named, not built): `take_all` gathers a whole process's descriptors into
one flat `Vec`.** The measured stop is `allocation failed: 2097152 bytes aligned 8`
with 180 000 descriptors open - `open_entries()`' `Vec<(usize, Arc<File>)>` and the
`Vec<Arc<File>>` collected from it, doubling to 262 144 × 8. Same rule as item 327,
one level out: the path that *empties* the table must not build one flat buffer;
`exit_files`' shape - walk the table, close each, defer the wakes - is what to build.

**Item 328 (LANDED 2026-11-20): `take_all` hands descriptors over in blocks.** The
flat collector that asked for 2 MiB at 180 000 descriptors (`2097152 = 262144 x 8`) is
gone: `take_all` answers a `FileBatch` of at most 1024 descriptions a block, each
`try_res 

- [x] **`/proc/<pid>/stack`** — served at both `/proc/<pid>/stack` and (§6.214)
- [x] **the VMA table's ceiling is survivable, measured** — 65 000 kept-apart mappings on a 1 GiB (§8.0)
- [x] **a queued fatal signal's death names itself** — `mpos: <comm>[<pid>] died of signal (§8.0)
- [x] **an overflowed stack reaches the program's `SA_ONSTACK` handler** — pinned by (§8.0)