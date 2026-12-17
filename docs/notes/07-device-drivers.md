# §7 Phase 7: Device Drivers — **7.1, 7.2 and 7.3 are done; §7.4 has two steps left**

Part of the split `docs/notes/` evidence library — routing for every `§N.M` pointer is in
[index.md](index.md). Section numbers are unchanged from the original `NOTES.md`.

## Phase 7: Device Drivers — **7.1, 7.2 and 7.3 are done; §7.4 has two steps left**

The device work is finished: display, input, and now storage. §7.4 is a different kind of thing - it is *analysis* of the compositors beyond weston, written from their sources and the UAPI rather than measured here, and two of its six …

### 7.1 Display: virtio-gpu (framebuffer + DRM/KMS) — **ANSWERED** (2D / software)

Two faces of the same virtio-gpu scanout, both driven by the single render task that owns the GPU (the only `flush()` caller).

### 7.1b What the console answers, and what it deliberately does not

A terminal question (`ESC [ 6 n`, `ESC [ 5 n`, `ESC [ c`, an `OSC 10/11 ; ?`, a `DCS 1 + q`) is answered by exactly one thing: the emulator that owns the screen those bytes are drawn on. Which one that is, is a per-terminal question, and …

_Anchors:_
- `crates/term/src/cursor.rs` - the window size, the scroll region, deferred autowrap,
- * **The kernel's line editor is gone; `n_tty`'s is what remains.** The canonical

### 7.1c Which consoles the kernel has — **DONE**, two gaps named

**The kernel used to be told how it was launched, which is not a fact about a machine.** `cargo xtask run --mode terminal|gui|mirror|weston` picked one of four words — `mpos.headless`, `mpos.nomirror`, `mpos.mirror`, `mpos.compositor` — …

### 7.1d The VT mode struct is Linux's, not a dialect — **LANDED** (2026-10-29)

The symptom came from a desktop session, not from the gate: on Linux one compositor can run on `tty1` and a second on `tty2`; here the second answered `Failed to open session: Function not implemented (os error 38)` while the first was …

_Anchors:_
- `t-seat` was green throughout for the reason §7.1's `t-drm-lease` paragraph

### 7.1e The switch lock, the acquire ack, and the call that was never Linux's — LANDED (2026-10-29)

The `'V'` family still had three dialect-shaped holes after §7.1d: `VT_LOCKSWITCH` (`0x560b`) had no arm at all (`ENOTTY`), `VT_UNLOCKSWITCH` (`0x560c`) was shadowed by an **invented** `VT_WAITUNTIL` arm — a command no Linux has, answering …

#### Measuring Linux first

The desktop's own console was the wrong instrument: VT 1 there is niri's `VT_PROCESS` console and answers every switch with a promise the compositor owns, so a probe run from a shell could not separate "the lock stopped it" from "the …

#### What landed

* `crates/term/src/vtmode.rs`: `MAX_NR_CONSOLES = 63`, `VT_ACKACQ = 2`, `VT_LOCKSWITCH = 0x0b`, `VT_UNLOCKSWITCH = 0x0c` (each with the measurement beside it); a `locked: bool` on the table (Linux's one `vt_dont_switch`, not a per-console …

#### Pins, gates, counterfactual

`t-seat` is the pin (both machines; host makes no claim — §7.1d's reason). Green tree: x86_64 `pass=229 fail=0 (229 built)`, aarch64 `pass=228 fail=0 (228 built)`, `mpos-kunit 34 passed, 0 failed` on all lanes, host stage `1178 tests, 0 …

#### Named divergences

* The capability gate is `root` (uid 0), the proxy this kernel uses for `CAP_SYS_TTY_CONFIG` elsewhere — Linux's check is the capability bit, which a root-less credential holder could have. Same shape, narrower access. * The lock is never …

### 7.1f `VT_OPENQRY`/`VT_DISALLOCATE`: allocation has answers — LANDED (2026-10-29)

The `'V'` family's last hole was not a wrong answer but a *made-up* one: `VT_DISALLOCATE` (`0x5608`) was `0x08 => 0, // VT_DISALLOCATE: nothing to free.` Every argument, every console, every state: success. A seat manager that handed a …

_Anchors:_
- `Full record: docs/uapi/ §5.1 item 130`.

### 7.2 Input: virtio-input (evdev) — **DONE**

`src/drivers/virtio/input.rs` is a real evdev provider, and this is what makes `libinput` accept a device. At `init` each device's capability picture is read from the virtio config (`ev_bits` per event type, `abs_info` per axis …

### 7.2b `/dev/dsp`: the OSS parameters belong to the writer — **DONE**

The virtio-sound driver used to decide everything at boot — S16LE, two channels, 44.1 kHz "or the nearest", and a header comment that openly said no userland existed to ask. On Linux those numbers are *negotiated per open*, through the …

_Anchors:_
- **This bullet was untrue when first written and is true only now** — see §12.4a. The

### 7.3 AHCI/SATA (stretch) — **DONE: the driver, the second disk, and what measuring it corrected**

**Why**: real hardware support beyond virtio. Every block device this kernel had driven hung off a virtio transport, so the storage path was only ever exercised on a machine that already has the paravirtualisation the kernel needs for …

_Anchors:_
- **What it is not**: it is not on the compositor path. §7.4's list is about pixels

#### A disk has a *name* now, and that is the part to settle first

`crate::uevent::Numbering::of_boot_disk` is the one function the whole system agrees on for what a block device is called: `/dev` builds its nodes from it, `/sys/class/block/*/dev` prints it, `/proc/partitions` lists it, and a uevent …

_Anchors:_
- So the work has two halves and the smaller one comes first, which is §4 rule 7's

#### The driver, mechanically

- **Probe by class code, not by vendor.** `crate::pci::find` matches vendor and device ids, which is what a virtio device has and what a SATA controller does not: the class is `01`/`06`/`01` - mass storage, SATA, AHCI 1.0 - and …

#### The machine, and the pin

The self-test machine boots its ESP through virtio-blk and must keep doing so: the point of the SATA disk is that there are *two* disks, not that the boot moved. So the test boot gains an `ich9-ahci` controller with one raw disk image …

#### One thing that is a choice rather than a gap

The controller's interrupt is not wired to anything, and `BlockDev` has no interrupt-driven path: the driver polls `PxCI`. That is honest rather than temporary - one command in flight per device is the contract the block layer's mailbox …

#### What was built, and the two things the machine corrected

`src/drivers/ahci.rs` is the driver: probe by class code, BAR5 through `mm::map_mmio`, the spec's reset sequence, stop-the-port-then-point-it-at-our-memory bring-up, four aligned DMA pages, one command at a time through slot 0, and …

#### The third thing the machine corrected: what the driver costs a boot

`cargo xtask run` stopped printing anything after `virtio-blk: vda, ...` for **28.4 s** before the next line, which reads as a hang and is not one - the boot completes. Measured on a copy of the image with the same wiring and a timestamped …

_Anchors:_
- `src/drivers/kunit.rs`'s `block.what_a_read_costs_the_clock` (written for §10.5's
- `BlockDev`'s, and §3.3 says whose limit it therefore is: the driver's.

### 7.4 The next compositor: niri, wlroots, and the renderer families — **ANALYSIS**

§7.1–§7.2 answer *weston*: DRM/KMS to present on, evdev for input, `memfd` + `SCM_RIGHTS` for buffers, and Mesa's software GL through GBM and EGL. That is one family, and a narrow one - the wlroots architecture with its GL renderer. This …

#### What wlroots' pixman route already has

`WLR_RENDERER=pixman` on the DRM backend never creates an EGL context at all; `wlr_allocator_autocreate` walks gbm → shm → **drm dumb** → udmabuf and, with no GBM to be had, settles on the dumb allocator. Its requirements are short and the …

#### What niri needs, and the two things that still stop it

**Where it stopped first, measured.** niri 26.04, booted in the guest, does not reach the renderer at all - it dies in the TTY backend's setup with

#### Measured: what Linux's card answers, request by request

The family is written from an observation rather than from the UAPI header, because the part worth knowing is not in the header at all: **which requests a card with no 3D refuses, and with which errno.** The instrument and the full table …

#### The two decisions the kernel work starts from

With the measurement in hand the kernel work has two forks already settled, and both are written down because each rejects an option that looks cheaper.

_Anchors:_
- **(b) has landed**, as the refactor §7's rule wants landed first: the same
- **Explicit sync is the one that remains**: Smithay will

#### The renderer families, and what each asks of the kernel

- **llvmpipe** (software GL - the driver behind today's weston). The JIT needs anonymous memory made executable: `MAP_PRIVATE|MAP_ANON` and then `mprotect` `RW`→`RX` or straight `RWX`, which `mmap`/`mprotect` already allow. It wants …

#### The gap, as a list

Devices and ioctls, roughly in the order the compositors reach for them: `MODE_GETFB2` ✅; `CRTC_GET_SEQUENCE`/`CRTC_QUEUE_SEQUENCE` ✅ (refused, with the reason); `MODE_CURSOR`/`MODE_CURSOR2` and `MODE_GETGAMMA`/`MODE_SETGAMMA` (the legacy …

_Anchors:_
- **The software blend is a fallback that a device-frame cannot use, and that is now stated.** `copy_to_scanout` returns early for a framebuffer whose pixels are …
- A property whose write changes nothing is the silent success `AGENTS.md` §3

#### What the sync object family answers, measured and then built

`SYNCOBJ_*` is the last item on the list above besides `DRM_VIRTGPU_*`, and its design is now written from measurement rather than from the sources, because the two disagree about the one question the whole family turns on: **what a …

#### Order

Each step stands on its own, which is the only reason the order is this one:

_Anchors:_
- (§7.4's third update): the node hangs off the display-class PCI function, and

### 7.5 The device set is assembled by the drivers that own it — **LANDED**

`drivers::devices::standard_devfs` used to decide which hardware nodes to publish by naming the drivers: `if let Some(rng) = crate::drivers::virtio::rng::global()`, and the same shape for the console port, the sound card, the framebuffer …

### 7.6 Configuration space over MMIO: what the firmware names, and the reserved word that hid it — **LANDED**

x86_64 reads configuration space through the 0xcf8/0xcfc port pair (mechanism 1), which reaches 256 bytes per function - the address register has eight bits of offset - so a device's PCIe extended capabilities are outside it. A PCIe …

### 7.6a The switch itself: mapped a bus at a time, and trusted only after both mechanisms agreed — **LANDED**

The three pieces the paragraph above named are in, and the shape they took is worth recording because two of them are not the obvious ones.

### 7.6b The other 3840 bytes: the device says how long its configuration space is — **LANDED**

The follow-on §7.6a named was written as "a size rather than a smell": the window reaches a full 4 KiB per function, and every reader still stopped at 256. The doubt it recorded - that a `/sys/.../config` file's size would start depending …

### 7.6c The second machine's configuration space too: the capability was the missing word — **LANDED**

§7.6b closed with one skip named: on aarch64 `t-pci` printed `skip: this machine's configuration space is not readable through this path`, because `mpos_pci_config` was the first machine's flag. The skip was honest and the reason was not …

_Anchors:_
- (x86_64) and **80** (aarch64 - two fewer than §7.6b's 82, because the capability makes the

### R.7 (moved from ROADMAP's status board) — the weston seat chain, the compositor's cursor and console, and the gaps that have since closed

**`start-weston.sh` survives being run twice.** It asks whether a seatd is *answering* rather than whether `/run/seatd.sock` exists (a socket path outlives the daemon that bound it, here as on Linux), removes the stale name before a new …

_Anchors:_
- **`--mode gui` keyboard rule, stated exactly.** A keystroke reaches the active console's shell unless a compositor is *both* grabbing the device and holding …
- **The pointer composited by the one flusher**, in a host-tested pure function (`crates/gpu/src/cursor.rs`, 10 host tests); `CRTC_X`/`CRTC_Y` steer rather than …
- **The two blobs the property families point at, as pure encoders** in `crates/gpu/src/blob.rs` with 15 host tests — `drivers/drm.rs` is kernel-only, so the …
- **Gap closed — the aarch64 session environment.** A login shell on the aarch64 image had no `XDG_RUNTIME_DIR` (measured 2026-10-11) and weston started from it …
- **Gap closed — weston's EL0 write fault, and the cursor it was hiding.** With a runtime dir weston used to reach `Compositor capabilities:`, create …
- Served by `get_resources` filtering `st.fbs` on `Framebuffer::owner` — the open file description `ADDFB`/`ADDFB2` already record, and the release path already …
- **One thing this work paid for that is not about the picture: the console's own input.** Every measurement above was driven by typing one short line into the …

## The desktop boot's black screen after a host resize - the card answered a size it was not driving

Measured 2026-10-14 on the first machine's GL card, a window opened at 952x1135 (that is the size the window manager gave it) against a card booted at 1280x800. The kernel had been narrating the whole failure once per frame, and the line …

## A session's own two prerequisites, and what the GL card answers on it — the pixman probe the plan named is a dead end

Measured 2026-10-18 on this host, the first machine, `cargo xtask run --arch x86_64 --mode terminal` with a root shell on the serial line, against the image baked 2026-10-17 00:59 — 25 commits behind `HEAD`, and every card fact below is …

_Anchors:_
- (measured, §7.4's earlier rounds), but whether its pointer takes that card's cursor queue or the
- `EISDIR` (`docs/uapi/` §5.1 item 48, `t-devtmpfs`); a boot of the same image prints no `mpos: syscall`

### R.9 Two concurrent `exec`s deadlock the parked-transfer path — **observed, not diagnosed** (2026-10-25)

Found while chasing a desktop-image boot that stops at OpenRC's `Starting udev ...` (this session's own commits are **not** involved: the same hang reproduces on `1adfb6e`, the commit before them, with a `rootfs --force-full` image laid …

_Anchors:_
- `t-posix` priority claim has (`docs/notes/` §6.18's entry, and this file's
- The signature of what remains is now the cleanest it has been in this whole section -
- * what remains is **the image's `/dev`**: `udevd` runs healthily (`epoll_pwait`,

## The renderer the GL card actually picks — measured 2026-10-29 — and the frame that does not reach the scanout

The record this file ended on (and the ROADMAP rows it fed) said the renderer on a `virtio-gpu-gl-pci` boot was still **llvmpipe**, because Mesa could not identify the node its devpath named, and that the devpath under `virtual/` was the …

_Anchors:_
- (`06-process-management.md` §6.37) doing its job.
- `KD_GRAPHICS` (the yield is measured in §7.4's VT-handshake paragraph: the same

### 7.9a The completion wait behind a head that is not ours — the loop, and the window that could not be constructed (2026-10-30)

R.9 leaves the block audit with one transfer "submitted and never retired" (§7.9), and the completion wait it points at had two shapes a reader can see without a boot:

_Anchors:_
- **What did land: the gate's first concurrent reader of the disk.** R.9's reproduction is four children that each `exec` a binary off the ext4 root; the record …
- One correction for the record: the aarch64 arm was run **twice in one tree at once** during this measurement, and the first pair reported `t-ns-pid` …
- **The measurement R.9 asked for next: the submit/retire pair, and the heartbeat's header.** R.9's last reduction was "a device transfer that is submitted and …
- A stall with the two numbers one apart for a boot's worth of beats is a transfer the device accepted and nobody finished — the shape R.9 left open — and the …

### 7.9b A desktop boot: the pair and the mailbox agree, and the boot's own wait is `udev-settle` (2026-10-31)

The counters were built to catch the interactive stall (§7.9, R.9); the desktop image is where that stall was seen, so it is where the counters were first read. The image is the one `cargo xtask rootfs` refreshes …

### 7.10 The disk's counters have a door: `/proc/diskstats` — **DONE** (2026-10-30)

§7.9a landed the submit/retire pair and the heartbeat that prints it, and named what was missing: the counters were readable only by a *measurement* (the `mpos.diskstat` boot word wiring them into `uname(2)`'s release field), not by a …

#### 7.9c The kernel's event counter is a file — **DONE (2026-10-31)**

A desktop boot spent 120 s in `udev-settle` before the session started (§7.9b's measurement: 115 heartbeats before `setup-session`, and the block layer quiet). One of the inputs that wait reads was missing from this kernel's `/sys` …

#### 7.9d `poll`'s deadline is a wait, and the boot's settle is udevd's queue file — **DONE (2026-10-31)**

§7.9c left one question open: the boot's 120 s `udev-settle`. The kernel's own heartbeat named the suspects, and one of them was this kernel's `poll`:

#### 7.9e Two uevent listeners, the queue file, and what is left of the 120 s (2026-10-31)

The boot's 120 s settle (§7.9d) was traced to udevd leaving its queue non-empty, with the daemon *idle*. This round measured who actually receives the machine's uevents, by holding the kernel's own counter next to a listener started before …

_Anchors:_
- `/etc/local.d` (named `aa-*` so it runs before the session script, §7.9e's
- What remains is udevd's own half, and the next instrument is narrower than

#### 7.9f The boot's park table, and the 120 s that does not reproduce (2026-10-31)

The daemon's own park is visible without a probe: the kernel prints every parked task on its 5 s heartbeat (`src/sched/runtime/task.rs`, `park {kind} syscall {n} parks={n}`), so a plain boot's serial *is* the instrument. One 130 s boot of …

_Anchors:_
- (before the settle script was instrumented and restored, §7.9c), so the open
- The uninterruptible park this table shows is §7.9g's question, and it is

### §7.9g The parked transfer's wait, measured: ten milliseconds is the ceiling

§7.9f left one reading open. A `udevadm` was parked *uninterruptibly* on `mmap` 619 times, which is the shape the interactive-session stall was reported in - but a park **count** cannot tell many short waits from one long one, and …

### §7.9h The 120 s `udev-settle` is the shipped script - and the image had been carrying my probe

§7.9f's correction ("the 120 s does not reproduce on the current image") was itself wrong, and the reason is an instrument that outlived its measurement: the image's `/etc/init.d/udev-settle` was **still the probe from §7.9c**. Its …

_Anchors:_
- What this settles: the open question §7.9f left was "which boot state starts

### §7.9i The endless park is woken again, and again

§7.9h's park table reads as a lost wake: `udevd`'s workers sit in `epoll_pwait` (281) with `parks=1` - woken once at startup and never again - while the daemon records three devices and stops. An endless `epoll_wait(2)` (timeout `-1`) is …

### §7.9j What the machine actually announces, counted

The phrase "the daemon's silence" (§7.9f-§7.9i) was shorthand and it read as a claim about the system, which it never was: the boot completes, the sweep is green, and a session starts. What was silent is one daemon's *record*, and the …

### §7.9k Why the daemon records three devices: the path it is told to read does not exist

§7.9j counted the announcements. §7.9i pinned delivery. Both are discharged, so the instrument went to the daemon's own side: a temporary print in `syscall::linux::dispatch` named every call whose answer was a refusal, for the pids `udevd` …

_Anchors:_
- The kernel announces `DEVPATH=/devices/virtio/block/vda` (§7.9j's seq 11-16), and the

### §7.9l The announced path now exists: block devices get a home under `/sys/devices`

§7.9k found the daemon reading `/sys/devices/virtio/block/vda/uevent` and getting `ENOENT`, while every event announced `DEVPATH=/devices/virtio/block/vda`. This is the tree change that closes it.

_Anchors:_
- `parks=1` in §7.9f's table - so the events the daemon had been handed are being

### §7.9m The partition's announcement was a level too shallow

§7.9l's tree change made `vda`'s own home readable, and one boot later the refusal table had moved rather than gone (`diag3.txt`): `vda` was gone, but

### §7.9n The daemon's own view: one record, an empty queue file, and a syspath it cannot find

The tree half is closed (§7.9l/m), so the next measurement is udevd's own account, taken from a probe that runs after the boot (`aa-queue.start`, `queue-boot.log`) and from an earlier one that asks the daemon to trigger …

### §7.9o The tree had no `net` class, and an interface's own changes

The refusal table of a desktop boot (§7.9n) was down to four sources this tree does not have. One of them is the whole network side of a device manager:

### §7.9p The two directories a device manager probes, and the one Linux does not have

§7.9o closed the network side of the refusal table. What was left in it, after the partitions (§7.9m), the tree (§7.9l) and the class (§7.9o):

### §7.9q With a NIC on the bus, `settle` returns at once

Two boots of the same image (the tree of §7.9o/§7.9p in both), differing only in whether QEMU was given `-device virtio-net-pci`:

_Anchors:_
- So the 120 s wait of §7.9h is **not** a fixed cost: on a machine whose bus carries a

### §7.9r Every receive door on a device-event socket, not only `recvmsg`

The bus was handed a socket whose `recvmsg(2)` worked and whose `read(2)` and `recv(2)` answered `EBADF`. Both facts are measured, on both sides of the seam.

### 7.9s A device-event socket answers its options, or refuses the name

A `NETLINK_KOBJECT_UEVENT` socket is not in the network registry, so `getsockopt(2)` reached a branch written when the only option anyone asked was `SO_PASSCRED`: one name answered from stored state, **everything else a zero**. That zero …

### §7.9t The receive timeout a device-event socket stores, and the wait it bounds

`SO_RCVTIMEO` was one of the options §7.9s taught the socket to *answer*: it stored a value, read it back, and steered nothing. A blocking receive on an empty queue therefore waited forever however small the timeout was, which is not …

### §7.9u A parked listener wakes on a machine that has no network device

The bus's wake list was a field of a **network stack** (`Stack.waiters`), and `subscribe`/`wake_waiters` both went through `with_stack(…)`. A machine with no NIC has no stack, so both calls were no-ops: a listener that parked in …

### Served shape

`src/net/mod.rs` now keeps one machine-wide `static WAITERS: Mutex<RefCell< Vec<TaskId>>>`; `subscribe`/`unsubscribe`/`wake_waiters` use it directly, and `service`/`irq_service` call `wake_waiters()` after their polls instead of cloning a …

### Why the pin is a boot measurement, not a `t-*` program

Every sweep lane attaches a `virtio-net-*` device (`docs/notes/` §15.64), so `with_stack` answers `Some` in every lane and the defective path is unreachable there. Reverting the fix leaves `t-uevent-multi` **green**, and that green is the …

### §7.9v The heartbeat is a build switch: a boot's console belongs to whoever is using it

The hang instrument §7.9 built prints one table of every task slot, every five seconds, in **every** build. That is right for a boot being read and wrong for a boot being used: five seconds of quiet is not enough time to type a command …

_Anchors:_
- (a build switch, not a run-time word: §15.19/§15.24's rule that whether a kernel
- **The trap this ran into, which sharpens AGENTS.md §5's.** The first

### 7.4a Where the wlroots scan-out wall actually is — **MEASUREMENT**

Item 178 recorded the DRM backend starting and every commit failing at `fb.c:147` with `Failed to get DMA-BUF from buffer`. The first reading of that line - "so our `drmPrimeHandleToFD` is refusing" - was wrong, and the wlroots 0.20.1 …

### 7.4e Master is not the variable: card-node EGL stays uninitialized — **MEASUREMENT**

§7.4d left two shapes: `drmSetMaster` before `eglInitialize` on the card node, and the card-node path with `prime_handle_to_fd` instrumented. The first was measured (``, source `eglprobe2.c`, one boot, `-I/usr/include/libdrm` because …

_Anchors:_
- So the card node's EGL does not initialize even as master, and the split §7.4d found is Mesa's
- The remaining question is therefore not "can this kernel export" (both spellings succeed, §7.4d)

### 7.4f An empty atomic commit is served, and `reserved` is Linux's own `EINVAL` — **MEASUREMENT + FIX**

niri 26.04's boot log carried `mpos-dbg: commit refused at parse: obj=35 prop=87 value=1073741825: -22`. `obj=35` is `CONNECTOR_ID`, `prop=87` is `PROP_EDID`, and `1073741825` is `0x4000_0001`, which is the blob id this card publishes as …

### 7.4d The export doors answer; EGL on the card node does not initialize — **MEASUREMENT**

§7.4c named the next instrument: a guest probe that exports a GBM buffer through both spellings. It was built from the image §7.4a used (``, source `gbm.c` and `eglprobe.c`; `apk add gcc musl-dev mesa-dev` inside the guest), and it answers …

### 7.4c The wall is the atomic swapchain's dma-buf export, not the prime door — **MEASUREMENT**

§7.4a localized the failure to `wlr_buffer_get_dmabuf` and cleared the kernel's prime door. The question left was *which* buffer fails to answer. One boot answered it by varying what wlroots' DRM backend is allowed to use …

_Anchors:_
- `DRM_IOCTL_PRIME_HANDLE_TO_FD`, which this card serves (two exports, zero refusals in §7.4a's

### 7.4b `MODE_CLOSEFB` served, and the two `ENOENT` answers that came with it — **MEASUREMENT**

The sway probe of §7.4a left one kernel-side gap: `drmModeCloseFB` (`DRM_IOCTL_MODE_CLOSEFB`, `0xD0`, `struct drm_mode_closefb { __u32 fb_id; __u32 pad; }`) fell off the dispatch's `match` and answered `sequence_refused()`'s `-25`, which …

## §7.4g The EGL wall was the mapping one: card-node `eglInitialize` works once a syscall may read an untouched page — MEASUREMENT

§7.4e recorded that `eglInitialize` on `/dev/dri/card0` answered `EGL_NOT_INITIALIZED (0x3001)` while the same call on `/dev/dri/renderD128` succeeded, and left the reason open. It was not a DRM door and not Mesa's loader choice: it was …

_Anchors:_
- `park 1 (block_until_on)`. So §7.4's scan-out row is past the EGL wall and the next defect is the

## §7.4h The compositor's shutdown leaves one thread spinning in a block wait — MEASUREMENT

`§7.4g` ended on an open line: weston logged `caught signal 15` and stayed alive. `§6.76`'s pin (`t-signal-park`) then removed the cheapest explanation — a caught signal **does** end a parked `epoll_wait(-1)` and a parked pipe `read(2)` …

_Anchors:_
- So the stall **is** real in the shape §7.4g recorded, once the signal lands after the compositor's

### §7.4h, second half: the group is not what stalls, and the wait's loop body never runs

Two follow-ups measured on the same image (``, ``), both narrowing §7.4h's two candidates:

### §7.4h, third half: the park itself never returns

A second instrumented kernel put three prints inside `transfer`'s wait (`src/drivers/virtio/blk.rs`): one at the wait's entry when `busy()` is false or the holder is not the waiter, one after the park returns without a completion, and one …

_Anchors:_
- Combined with §7.4h's earlier zero-firing of the fourth-pass print, the reading is now: the task enters

### §7.4h, a correction: the park does return

An instrument inside `block_until_uninterruptible_until` itself - one line before every `schedule` and one after the wait returns, for `weston` tasks only - ran in a boot of the instrumented kernel. Every line it printed was a **pair** …

### §7.4h, the outcome is not one shape: weston on this machine has three

The same probe (`aa-wsig2.start`: start `weston --backend=drm`, poll its log for `Output 'Virtual-1' enabled` up to 120 s, sleep, `SIGTERM`, sleep, report) produced three different endings across boots:

_Anchors:_
- `caught signal 15` (twice; §7.4g/§7.4h);

### §7.4h, the state the machine actually reaches: weston asleep on a futex with nothing to wake it

A probe that records the child's exit status and its stderr (`aa-wsig4.start`; weston writes its log to **stderr**, so `>/root/wset.log 2>/root/wset.err` puts everything in the second file) and polls for `Output 'Virtual-1' enabled` …

_Anchors:_
- (`docs/notes/` §6.76 measured `EINTR` for `epoll_wait`/`read`, not for a futex park).

### §7.4h, the futex that is never woken

An instrument on the futex door (`src/sched/futex.rs::wait_bitset`, printing the address, expected value and bitset on entry and how the wait ended, for `weston` tasks only) ran in a boot where the compositor **did** paint (`waited 2 s for …

_Anchors:_
- **Question (a) is answered, and the answer is neither of those two calls** (§6.77b). The group-death
- **Question (b) is answered too, and the answer was "Linux does, this kernel did not"** (§2.12). A

### R.9's last tail: the MMIO claim wait had no clock (2026-12-01, item 433)

R.9 closed with one transfer "submitted and never retired" and the parked-path hunt behind it. Demand paging made that latent shape routine on the second machine, because a lazy image faults its first instruction on the **ext4** sweep …

## §7.4i A terminal run's shutdown died of SIGSEGV in the host's Mesa, not in the guest — **FIXED** (2026-12-17, item 465)

**The report.** In a host fish shell, `cargo xtask run --mode terminal` stopped printing when the guest was shut down, and the shell reported `作业 1, 'cargo xtask run --mode terminal' 终止于信号 SIGSEGV`. The guest had reached `mpos: reboot`; nothing in its shutdown path faulted. The signal was QEMU's, at the end of its own `qemu_cleanup`: `egl_cleanup` in the host's `libgallium` (the 2026-10-14 `coredumpctl` reading beside `machine.toml`'s `qemu.gpu` and commit `9930b04a`, which made the gate override its boot to the 2D card for the same reason). The guest's exit status — `isa-debug-exit` with `0x10`, QEMU status `(0x10 << 1) | 1 = 33` — was thrown away before the shell could read it.

**Why a terminal boot had a GL teardown at all.** `machine.toml` names `virtio-gpu-gl-pci` for a compositor, and `machine_args` attached that card in every mode. A GL card cannot sit beside `-display none` (QEMU: "The display backend does not have OpenGL support enabled"), so `wiring` handed a windowless boot `-display egl-headless,gl=on` instead. It had no window to show and nothing to draw, but it still created a host GL context, asked the host for a render node, and exited through `/dev/dri`-backed Mesa teardown. `selftest::boot_tests` already forced its sweep boot back to `virtio-gpu-pci` for this crash; `cargo xtask run --mode terminal`, the human-facing headless boot, did not.

**Measured.** On this host (TCG, no `/dev/dri`, so the GL card cannot start here and the crash reading is the recorded one above), the same guest shutdown with the 2D card's command line reaches `mpos: reboot` and returns **exit 33** after 349.5 s of TCG boot — no signal, no lost status. The host's QEMU refuses `virtio-gpu-gl-pci` beside `-display none` verbatim: `-device virtio-gpu-gl-pci: The display backend does not have OpenGL support enabled`. The guest half is unchanged.

**The fix.** `qemu::card_for` answers the card a boot actually attaches: a console that renders nowhere (`Run(RunMode::Terminal)` or `File`) gets `virtio-gpu-pci`, whatever `qemu.gpu` names; a windowed `mirror`/`gui` boot keeps the configured GL card and its `,gl=on` context. `windowless_display` is now `none` unconditionally. `selftest.rs`'s explicit 2D override stays as a belt-and-braces statement of its own boot's contract; the launcher no longer needs a second caller to remember the rule. `machine.toml`'s comments say the same thing the code does: the GL card is for the window, the 2D card is for every boot that has none. A terminal boot still attaches a display device, so `/dev/fb0` and `/dev/dri/card0` still answer; only the host's absent GL context is gone.

**Pins.** `xtask::qemu` tests `a_boot_that_renders_nowhere_never_attaches_the_gl_card` (terminal and file-log boots with `virtio-gpu-gl-pci` configured carry `virtio-gpu-pci` and `-display none`, no `egl-headless`; `mirror`/`gui` keep the GL card and `sdl,gl=on`), plus the updated assertions in `the_gpu_is_the_machines_choice_and_nothing_elses` and `an_interactive_run_opens_a_window_for_the_framebuffer`. `cargo test -p mpos-xtask`: **187 passed, 0 failed**. No kernel code changed, so the kernel gate was not rerun in this host (it has no `/dev/kvm`); both fmt workspaces clean.

**Named.** A windowed GL boot still exits through the host Mesa teardown; that is the host's crash, not something this launcher can answer, and the `gui`/`mirror` modes still expose it to a human. A host without `/dev/dri` can now run `--mode terminal` on the shipped `qemu.gpu = "virtio-gpu-gl-pci"` without the boot asking for a render node; `--mode mirror`/`gui` still require one, as their window asks.

