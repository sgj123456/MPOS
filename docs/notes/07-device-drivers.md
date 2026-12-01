# §7 Phase 7: Device Drivers — **7.1, 7.2 and 7.3 are done; §7.4 has two steps left**

Part of the split `docs/notes/` evidence library — routing for every `§N.M` pointer is in
[index.md](index.md). Section numbers are unchanged from the original `NOTES.md`.

## Phase 7: Device Drivers — **7.1, 7.2 and 7.3 are done; §7.4 has two steps left**

The device work is finished: display, input, and now storage. §7.4 is a different
kind of thing - it is *analysis* of the compositors beyond weston, written from
their sources and the UAPI rather than measured here, and two of its six ordered
steps remain (§7.4's own list). One item under 7.1 is also still open and is
written down there rather than here: weston's desktop-shell does not paint its
pointer. The shell itself starts now that the epoll report bug is fixed (§1.1);
what remains is its cursor image, and the measurements say that is not this
kernel's doing.

Two things this phase measured are worth carrying forward, because both were
*surprises that booting found rather than reading*: the cursor plane's composition
is the one piece of arithmetic on the presentation path and lives in
`crates/gpu/src/cursor.rs` with host tests, and the sync object family's semantics
disagree with the upstream sources in the one place that decides its design, which
is why they were measured on a real card before any of it was written (§7.4). The
third, from §7.3, is the same shape one layer down: a driver whose every line is a
register access has no host test to fail, so its two wrong decisions - `PxSIG` is
not the presence question, and an unpartitioned disk still has a name - were found
only by booting it.

**Gate for the phase, quoted from its own summary**: host `618 passed`,
`mpos-xtask 36 passed`, guest `=== SUMMARY pass=132 fail=0 (132 built)`, QEMU exit
33, `cargo fmt --check` clean and `cargo clippy` clean on the bare-metal target and
on `mpos-xtask`.

### 7.1 Display: virtio-gpu (framebuffer + DRM/KMS) — **ANSWERED** (2D / software)

Two faces of the same virtio-gpu scanout, both driven by the single render
task that owns the GPU (the only `flush()` caller).

- **Framebuffer (`/dev/fb0`)** — 2D scanout, BGRA32; `read`/`write` (write
  copies in and blocks on the through-flush), `mmap` of the real DMA frames
  (pinned), and the fbdev ioctls `FBIOGET_VSCREENINFO`/`FBIOGET_FSCREENINFO`.
  `FBIOPAN_DISPLAY` and `FBIO_WAITFORVSYNC` are answered, and on a compositor
  boot `FBIOPAN_DISPLAY` *presents* (drives the flush), which is what weston's
  fbdev backend uses per frame. `FBIOPUT_VSCREENINFO` is refused (a resolution
  change would tear down live mappings).
- **DRM/KMS (`/dev/dri/card0` and `/dev/dri/renderD128`, `src/drivers/drm.rs`)**
  — a virtual single-CRTC card speaking the Linux UAPI exactly
  (`drm.h`/`drm_mode.h`): `VERSION`, `GET_CAP` (`DUMB_BUFFER`, `PRIME`,
  `TIMESTAMP_MONOTONIC`, `CRTC_IN_VBLANK_EVENT`, the cursor size),
  `SET_CLIENT_CAP`, `MODE_GETRESOURCES`, `GETCRTC`/`SETCRTC`,
  `GETENCODER`/`GETCONNECTOR`/`GETPLANE`/`GETPLANERESOURCES`,
  `GETPROPERTY`/`SETPROPERTY`/`GETPROPBLOB`/`CREATE_BLOB`/`DESTROY_BLOB`,
  `ADDFB`/`ADDFB2`/`RMFB`/`GETFB`, `PAGE_FLIP`, `MODE_ATOMIC`,
  `OBJ_GETPROPERTIES`/`OBJ_SETPROPERTY`, and GEM dumb buffers
  (`CREATE_DUMB`/`MAP_DUMB`/`DESTROY_DUMB`) whose `mmap` aliases real pages with
  the same per-mapping frame reference discipline the memfd uses. A page flip is
  applied to the scanout and reports back as a flip-completion `drmEvent`
  readable (and pollable) on the card fd. `SET_MASTER`/`DROP_MASTER` are a real
  claim rather than a success: the master belongs to an open file description,
  is bound to the console the caller is on, and loses the screen - `EACCES` on
  every presentation request, the queued events drained, `POLLHUP` on the card
  fd - the moment that console is switched away from (§7.1).
- **The render node, PRIME and the GL stack.** `/dev/dri/renderD128` is the
  same card state under the render minor, which is the node GBM opens to
  allocate; `PRIME_HANDLE_TO_FD`/`FD_TO_HANDLE` (both directions, so
  `DRM_CAP_PRIME` answers `IMPORT|EXPORT`) turn a dumb buffer into a dma-buf
  and back, and `src/vfs/dmabuf.rs` is the object that crosses. That is the
  whole of what Mesa's GBM needs to hand a buffer to the card, and it is why
  the image boots **weston on DRM + GL** (`weston-backend-drm` ships only the
  GL renderer; the driver behind it is llvmpipe — the software GL that
  `mesa-dri-gallium` provides). So "the presentation path a pixman compositor
  needs" is no longer the whole of it: **GBM, EGL and GLES are served**, in
  software. What is still absent is **3D/virgl** (no `VIRTGPU_*`), **sync
  objects**, **format modifiers**, and the property and metadata families a
  compositor reads by name - all of it the subject of §7.4.

v1 divergences: one fixed connector/crtc/encoder/plane; one synthesized mode
(the GPU's size at 60 Hz, `PREFERRED|DRIVER`), no `EDID` blob and
`mm_width`/`mm_height` of zero; a flip-completion event is stamped
with the frame's landing (the render task's present), not the commit, and the
card fd announces it - but there is no vertical blank and no `WAIT_VBLANK`; dumb-buffer mmap uses a `handle << log2(PAGES_PER_BUFFER)`
offset encoding rather than a DRM VMA manager; leasing is a restricted
descriptor but `DRM_MODE_SEAL_ALL` and `LEASE_IMMUTABLE` are recorded and not
enforced, so a sealed lease can still be revoked and a sealed object still
accepts a mode change - and the *values* of those two flags are not defined by
any header on the development machine either, which is why the enforcement has
never been written: they are the one thing in `drivers/drm.rs` accepted on a
shape argument rather than a measurement. That is worth naming next to the
`NR_MODE_CREATE_LEASE` mistake three paragraphs above, because the two failures
look alike and do not behave alike: a wrong **request number** reaches the
dispatch catch-all and answers `ENOTTY`, loudly, while a wrong **flag** sits
inside the accepted mask, stores something, and hands the caller back what it
asked for; and `MODE_CREATE_LEASE` is the master's, so the accepting host's card
cannot supply the values either. If a header with them turns up, this is the
place to start; and `DRM_CLIENT_CAP_CURSOR_PLANE_HOTSPOT` and
the colour-pipeline cap are refused `EOPNOTSUPP`, the first of which the
virtualized drivers are the ones that ask for.

**The two fences a commit carries are no longer that list's example.**
`IN_FENCE_FD` used to be "stored but nothing waits on it", and there was no
`OUT_FENCE_PTR` at all; both are now real - a commit handed an acquire fence is
ordered behind it before a pixel is copied, and a commit asked for an out-fence
writes back a descriptor the caller can wait on - and the `SYNCOBJ_*` family
that gives them something to name is dispatched. See "What the sync object
family answers" below for what the family means here, which is measured rather
than assumed.

**The scanout follows the host's display size.** The resolution used to be the
one `GET_DISPLAY_INFO` answered at boot and nothing else, which is a bug the
moment a QEMU window is resized or fullscreened: the host keeps the size it now
wants in the GPU's own device configuration (`events_read`, with
`VIRTIO_GPU_EVENT_DISPLAY` set and a config-change interrupt raised), and a guest
that never reads it goes on driving a 1024x768 scanout inside a 1920x1080 window.
What that looks like is a desktop confined to the top-left corner with a pointer
that cannot leave it - the report this fixes - because the window is showing the
guest's screen unscaled and the compositor's output *is* the guest's screen.

So the once-a-tick virtio service task now reads that one word
(`virtio::gpu::take_display_event`, an MMIO read, not a control-queue round trip:
`GET_DISPLAY_INFO` is only spent once the bit says there is a reason), and hands
the work to the render task, which owns the device. The task re-reads the size,
rebuilds the scanout resource at it (`change_resolution`), repins the new frames,
copies what was on the screen into the new one - the old block is still pinned
across the teardown, deliberately, so the pixels survive the swap - returns the
old block to the allocator (unless userland mapped the pixels, in which case it
stays pinned: a stale mapping that writes into recycled frames is worse than a
leaked screen), publishes the new geometry to `/dev/fb0` and the DRM card, and
rebuilds the console's grids to the new cell count.

And it tells userland, which is the half that makes the pointer work: a mode
change is announced as a **`change` uevent carrying `HOTPLUG=1`** on the card
device (`drm::display_changed`) - the DRM uapi has no hotplug event type, and
`libdrm`'s `drmHandleEvent` refuses a type it does not know - and a compositor's
udev monitor re-probes its connectors on exactly that word (weston's DRM backend
logs "[udev] HOTPLUG event"), finds the new mode from `GETCONNECTOR`/`GETCRTC`,
and re-modesets. `Event` gained the `extra` key list for those subsystem words,
which is where Linux's `envp` extras live too.

Two costs are real and named: a resize costs the console's scrollback (the grids
are rebuilt from the log ring, as at boot), and a drag's stream of window events
is coalesced by the render beat into one rebuild per frame rather than one per
event.

**The console's text grid, and the window it reports.** The framebuffer console
paints an 8x16 bitmap grid sized from the scanout (1024x768 is 128x48 cells,
1280x800 is 160x50, `MAX_ROWS` capping the rows at 64), and a virtual console
now *reports that grid* as its window: `TIOCGWINSZ` on `/dev/ttyN` asks
`Grid::rows/cols`, because the framebuffer console **is** that terminal's
emulator and the grid **is** the window. It used to answer a constant 80x25,
which is how a full-screen program came to draw into the top-left corner of the
screen - `vim` laid out 80 of 128 columns and 25 of 48 rows and left the rest
blank, which is the bug that reported it. `/dev/tty0` and `/dev/console` name
the console *currently shown*, so they answer the same way; both fall back to
80x25 when there is no screen at all - a machine with no display, which is not the
same thing as a boot that merely keeps its log on the serial wire (§7.1c).

**The other half of that pair is `TIOCSWINSZ`**, and it is the one that matters
where the kernel *cannot* know the size: a terminal emulator in userspace - one
inside weston, say - opens a `/dev/ptmx` pair and names its window, and the
program it runs reads that back on the slave. So a pty keeps a window of its own
(0x0 until an emulator says otherwise — Linux's own answer for an unsized pair,
`t-pty`) and reports it, while the console
stores a set size and goes on answering its screen - the screen is what is being
painted, and a number that disagreed with it would be the same lie the
corner-drawing bug came from. A *change* raises `SIGWINCH` to the foreground
group, by the same route a `Ctrl-C` takes: a pipeline is one job and every
process in it has the same window, and the signal is the only way a running
full-screen program learns it has been resized. `stty rows`/`cols` and `resize`
are what that pair is for.

**Who may paint the screen: `VT_PROCESS` and a master that can be taken away.**
The symptom was specific and it was measured by hand rather than by a test: on a
`--mode weston` boot, switching to a text console and then *moving the mouse*
gave the compositor its screen back. Three absences produced that, and they were
all in the same place - nobody had ever asked the question "is this screen
yours?" on a compositor boot:

* `src/drivers/video/render.rs` tested `present_only ||` **before**
  `vcmux::painted()`, so on a `mpos.compositor` boot the veto existed and was
  never consulted.
* Every presentation request (`SETCRTC`, `PAGE_FLIP`, `MODE_ATOMIC`, a
  `SETPROPERTY` that moves a plane, `RMFB`) applied its pixels and *then* asked
  the render task to flush, unconditionally - so a refused flip would still have
  painted.
* `SET_MASTER`/`DROP_MASTER`/`AUTH` answered `0` and recorded nothing,
  `VT_SETMODE` accepted any struct without reading it, `VT_GETMODE` always
  reported `VT_AUTO`, and `VT_RELDISP` always agreed. A session therefore could
  not be told it had lost anything, and could not refuse.

The ABI is pinned in `src/vfs/vtmode.rs`, which holds no clock, no tasks and no
signals so that a host build can argue with the whole negotiation: `struct
vt_mode`'s eight bytes — `__u8 mode`, `__u8 waitv`, then `__s16 relsig`,
`__s16 acqsig`, `__s16 frsig` little-endian, with the kernel writing zero over
`frsig` — the `EINVAL` set `<linux/vt.h>` uses (unknown mode, `relsig == acqsig`,
a signal number that is not a signal), and the rule that a refused request is
*settled* rather than left pending - a refusal is modelled apart from a release
precisely so that an unrelated later switch cannot be forced through by a timer
that is counting a conversation nobody is having. Both requests of the pair are
`_IO(VT, n)` - plain `0x5601`/`0x5602`, with **no** size in bits 16-31 - and the
kernel reads or writes exactly `sizeof(struct vt_mode)` bytes for them; §7.1d
records how the kernel and its own test once agreed on a private dialect instead,
and what that cost a seat manager.

The mechanism is in `src/vfs/vcmux.rs`, and both halves of it were then measured
against `drivers/tty/vt/vt.c` and `drivers/tty/vt/vt_ioctl.c`, which moved them.

`^A <digit>` and `VT_ACTIVATE` share one decision
(`vtmode::Table::request_switch`) and **neither one waits**. Linux's `VT_ACTIVATE`
is `set_console()`: record `want_console`, schedule the console callback - which
is `change_console()`, and that is where the releasing console's `relsig` goes out -
and return 0. There is no `vt_release` sleep anywhere in the current console code,
and a waiting `VT_ACTIVATE` is not merely un-Linux-like, it deadlocks a seat
manager: `vt_switch` writes `VT_SETMODE(VT_PROCESS)` on the console it is standing
on and then asks for a different one, so the promise that owes the answer is the
asker's own, and the asker is parked inside the call its answer would unblock.
`VT_WAITACTIVE` is the one console ioctl that sleeps - `vt_event_waitqueue`,
interruptible, no timeout - and it still does.

Leaving a `VT_PROCESS` console sends its `relsig` - `SIGUSR1`/`SIGUSR2`, named in
`src/sched/signal.rs`, both fatal by default - **to the process that wrote
`VT_SETMODE`, and to nobody else**. That is Linux's `vc->vt_pid`: `vt_setmode`
stores `get_pid(task_pid(current))`, and `vt_acquire`/`change_console` deliver with
`kill_pid(vc->vt_pid, …)`. Aiming those two signals at the console's *foreground
group* was this kernel's earlier shape, and it is why
`cargo xtask run --mode weston` could not be run twice: seatd's `vt_open` is
`open /dev/ttyN`, `VT_SETMODE`, `KDSKBMODE`, `KDSETMODE`, `close(ttyfd)` - so the
group in the foreground when a handover signal went out was weston's (which is
what `ash` reporting `User defined signal 2`, i.e. `strsignal(12)`, was saying when
the desktop was being quit with `^C`) or the login shell's, and neither has a
`SIGUSR2` handler for a promise it never made. Two rules come out of the same
measurement and both are pinned in `vtmode`'s host tests: a promise is **not**
ended by the last close of the descriptor that wrote it - that close is the normal
case, and clearing there would unmake the claim in the breath it was made - and a
promise whose keeper has died ends where Linux ends it, at the delivery that cannot
land, running Linux's `reset_vc` (`VT_AUTO`, no signals named, and the console back
to `KD_TEXT` so the text that replaces it is actually visible) instead of waiting
on a ghost.

The deadline that bounds a *wedged* keeper - 15000 ticks, `RELEASE_TIMEOUT_TICKS` -
is this kernel's own, not Linux's: with no timeout and no answer, Linux's pending
switch simply sits until the session speaks or the box is rebooted. Keeping a bound,
plus the operator's second `^A` forcing the switch through, is what stops one stuck
compositor owning the machine. `frsig` is dropped on the way in, as Linux drops it
("the frsig is ignored, so we set it to 0"), so a refusal is heard only as the
requester's own `VT_ACTIVATE` return or a `VT_GETSTATE`; and a console number the
machine does not have is `ENXIO`, not `EINVAL`.

What that still leaves as named gaps: Linux holds a refcounted `struct pid`, so a
promise can never be inherited by an unrelated process later given the same
number, while this kernel stores the reusable task slot - closing that wants a
per-task generation count; `VT_SETMODE` here refuses `relsig == acqsig` and a
signal number outside 1..=31, both of which Linux accepts without looking; and the
only vector with an IST stack is `#DF` (see §11.1's last-resort entry), with no
NMI or machine-check handler installed at all.

The master is now a claim rather than a formality. It belongs to the *open file
description* (`File::ofd`), because that is the only identity that survives the
way a seat manager actually hands over a card - `SCM_RIGHTS` passes the
descriptor, and seatd's and weston's fds are one description - and it is bound to
the console its taker was on, read from the controlling tty at `SET_MASTER` time.
`AUTH` answers `EACCES` to a non-master and `EINVAL` to the master, which is
inverted from what one would write by instinct and is exactly what libdrm's
`drmIsMaster` reads. When the bound console stops being the one on the screen -
which is *only* ever measured as `holds_screen()`: master's console, on the
screen, in `KD_GRAPHICS` - the card drains its queued events and reports
`POLLHUP`, because a compositor parked in `poll` inside `drmHandleEvent` waiting
for a flip that will now never complete is not merely frozen, it is frozen with
the keyboard pointed at it. Releasing the master on the last close follows the
`EVIOCGRAB` precedent beside it, for the same reason: a killed compositor must
not hold a screen from beyond its own grave.

Two judgement calls are load-bearing and both came out of watching what broke
first. A master *not* bound to any console - a test program with no controlling
tty - is allowed to keep driving and is never allowed to veto the text console,
so `master_vc()` and `master_holds_screen()` are different questions answered
separately. And the render task now builds the six console grids on a compositor
boot too, because taking the veto away from `present_only` without giving the
text VT something to show replaces a stolen screen with a black one; `takeover()`
is still not called, so the kernel log and the `^A` keystroke keep riding the
serial wire and `--mode weston` keeps its promise about which window is which.
The grids are fed but not drawn until somebody holds the card, which is what
keeps the pre-seat window empty rather than filling it with a boot log the mode
says belongs to the compositor. Input follows the same fact from the other side:
`virtio/input.rs` delivers a grabbed node's events only while the grabbing
session holds the screen, and hands the keystrokes to the console when it does
not - the complement of a rule that used to be merely "grabbed means not the
console", which left a released VT with a keyboard that reached nobody.

Rejected: reordering `present_only` and `painted()` on its own, which fixes the
symptom by handing the loser the screen and the winner nothing; and refusing a
flip *after* committing it, which is what the ordering at the four presentation
sites would have made natural, and which paints the frame it just refused.

**Closing the remaining gaps to Linux.** The shape above was deliberately looser
than Linux in six places, and each is now the ABI it imitates rather than an
approximation of it:

* `/dev/tty0` is its own inode, `(4, 0)`, and every open of it resolves through
  `Inode::open_replacement` to the console actually on the screen - so `ttyname`
  on a descriptor opened that way says `tty3`, and a foreground-process-group
  rule has something to be a rule *about*. It used to be the console tty
  registered a second time, which made it `(4, 64)` and left the `(4, 0)` arm of
  `Tty::vc_number` unreachable.
* `VT_SETMODE`, `VT_RELDISP`, `VT_ACTIVATE`, `VT_WAITACTIVE`,
  `VT_LOCKSWITCH`/`VT_UNLOCKSWITCH` and `VT_OPENQRY` ask who is calling: the
  terminal's own foreground job, or superuser. (`VT_WAITUNTIL` used to be in this
  list; it was never a Linux command — `0x560c` is `VT_UNLOCKSWITCH`, §7.1e.) Without that,
  any process holding a `/dev/tty` fd could answer a compositor's `relsig` for
  it, or write its mode. `KDSETMODE` keeps Linux's second door as well - the
  holder of the card may set a console's video mode, because the driver that owns
  the screen is what says what is drawn on it.
* `KDSKBMODE(K_OFF)` now swallows keystrokes, *for the virtual console only*. The
  first attempt at this dropped them in the console mux, which also carries the
  serial line, and produced a machine that could be locked out of its own shell;
  the mode belongs to the console's keyboard, and the serial wire is the
  machine's, so `virtio/input.rs` consults it and `vcmux::forward` does not, and
  a session's last tty close restores `K_XLATE` alongside the mode it already
  restored.
* `GET_MAGIC` mints a per-descriptor, one-shot token and `AUTH_MAGIC` is the
  master's to spend, which is how a compositor lets a client's descriptor
  page-flip without making it a master. A spent token is gone, an unknown one is
  `EACCES`, and closing a descriptor retires both its tokens and its
  authorisation - a token's whole purpose is to name a file description, and a
  freed one would name whatever lived at that address next.
* `SET_MASTER` and `DROP_MASTER` are `void`, which is not the shape one writes by
  instinct: taking the card *steals* it and ends the previous holder's claim,
  because `SET_MASTER` is also the recovery path for a compositor that lost its
  console to a `^A` and just won it back. A refusal there would leave the screen
  permanently promised to a session that no longer has it.
* `MODE_CREATE_LEASE` / `LIST_LESSES` / `GET_LEASE` / `REVOKE_LEASE` exist: a
  lease is the same card state behind a descriptor restricted to a list of object
  ids, only the master may mint one, a lease may not lease out what it was not
  given, and revoking empties it while leaving the descriptor open, which is what
  Linux's dead file private looks like from the holder's side. `IMMUTABLE` and
  `SEAL_ALL` are recorded and reported and *not* enforced - the honest
  half-measure, since sealing there refuses property changes this synthesized
  card does not have.

**Those four requests were numbered wrongly, and it is the one bug in this file
that no test in the repository could have caught.** They were written as
`0xd3`..`0xd6`; `<drm.h>` puts the family at `0xc6`..`0xc9`, and both copies of
the header on the development host - `/usr/include/drm/drm.h` and libdrm's -
agree. Thirteen too high means the request misses every arm of the dispatch
`match` and lands in the `_ => -25` catch-all, so a lease cost a real caller an
`ENOTTY`: libdrm's `drmModeCreateLease` sends `0xc6`, and it never reached
`create_lease` at all. The doc comment beside the constants said the numbers came
from `<drm_mode.h>`, which is where they do not live - ioctl numbers are
`<drm.h>`'s - and that is most of how it happened.

`t-drm-lease` was green throughout for a reason worth stating: it built its four
requests from *the same constants the driver matched on*, so the test and the
driver agreed about a number no userspace ever sends. A test whose expectation is
drawn from the value it is checking agrees with any value at all, which makes it
no test. The fix is therefore two-sided. The constants are `drm.h`'s, and the
test now compares each request word against a **literal from the header** -
`ioc_d(0xc6, 24)` and its three siblings - written out in the check rather than
read from the constant beside it, so the four disagree the moment either side
drifts. The other sixty-odd `NR_*` constants in the file were checked the same
way against the same header and all agree; this was the only family that did not.

And a flip-completion event is now queued *after* `request_flush_blocking()`
returns, so its timestamp is the frame's landing rather than the commit, and the
card fd gains a wake list (`poll_subscribe`) instead of relying on the tick
re-check `poll_select`'s comment lists it under. `FBIO_WAITFORVSYNC` waits for
that boundary with a 40 ms budget. It is called a landing everywhere in the code,
because there is no display controller here to be in blank; `WAIT_VBLANK` and its
sequence requests are still `ENOTTY` rather than an answer that would be a
clock this kernel does not have.

### 7.1b What the console answers, and what it deliberately does not

A terminal question (`ESC [ 6 n`, `ESC [ 5 n`, `ESC [ c`, an `OSC 10/11 ; ?`, a
`DCS 1 + q`) is answered by exactly one thing: the emulator that owns the screen
those bytes are drawn on. Which one that is, is a per-terminal question, and this
kernel used to answer it wrong in the one direction that is invisible until a
program is damaged by it.

The measurement that settled it, on Linux against a pty pair - slave in raw mode,
`ECHO` off, `VMIN=0/VTIME=1`, each of six sequences written to the slave and both
ends read: `ESC [ 6 n`, `ESC [ ? 6 n`, `ESC [ 5 n`, `ESC [ c`, `OSC 11 ; ? BEL`
and `DCS 1 + q … ST` each arrived at the master **byte for byte**, and **none** of
them was answered (6 of 6 runs, no queue at the slave within `VTIME`). A pty is a
wire; the emulator holding the master has the cursor, the window and the
capabilities. `drivers/tty/vt/vt.c` answers the same questions for a VT because
there the kernel *is* the emulator.

What this kernel did instead was answer everywhere, and `fish` showed the cost.
Measured on the guest (`--mode terminal`, `fish 4.8.1`, `TERM=linux`, root's shell
on the serial console): the shell's own reader log says
`Writing terminal command QueryCursorPosition` then `Received cursor position
report y: 24 x: 0` - the question was answered here, and never reached the wire,
because answering also swallows it. And `stty size` reported `25 80` while
`fish`'s prompt-spacing block padded the dangling line out to exactly the
*reported* column count: `stty cols 40` changed the block from 80 filler cells to
40, while the cursor report kept counting against 80. On a window wider than the
number the kernel guessed, the filler never reaches the margin, no wrap happens,
and the `CR` + `ESC [ K` that close the block erase the line the command printed -
which is why `echo -n hello` disappeared under the next prompt here and did not on
a real terminal, whose emulator knows its own width and answers truthfully.

So the rule is now `src/vfs/tty.rs`'s `Attached`, decided per write by
`Tty::kernel_draws`, and it is not "is this a virtual console" - all six consoles
are pty pairs too, and what distinguishes them is who reads the master:

| the bytes land on | who answers a question |
|---|---|
| a grid the kernel has made (`term::has_screen`, i.e. a framebuffer boot) | the kernel, and the question is kept off the wire |
| the serial wire alone, no grid (`--mode terminal`) | the person's terminal, reached by the forwarded question |
| a `/dev/pts` master a process holds | that process's emulator |
| `Discard` - a terminal with nothing behind it | the kernel, because silence there is a hang |

The second half of the same fix: the cursor a report answers with is now the
cursor the screen is drawn with. Both the discipline and `term::Grid` drive one
`crates/term/src/cursor.rs` - the window size, the scroll region, deferred autowrap,
line feed at the region's bottom, `DECSTBM`, save/restore (`ESC 7/8`, `CSI s/u`),
`ESC D/E/M`, the alternate screen - and
`vfs::tty::tests::the_report_and_the_screen_never_disagree_about_the_cursor`
feeds 37 streams through both and asserts one pair of numbers out of each. The
discipline's own `Screen` is gone: it was a 25x80 guess, pinned at row 24 forever
because it clamped instead of scrolling, blind to `TIOCSWINSZ`, and it did not see
the echo of what was typed at it (echo now goes through the same tracking).

What is answered is now exactly what `drivers/tty/vt/vt.c` answers, and the rest
is a gap named here rather than approximated:

* `csi_ECMA`'s `case 'c'`: `if (!vc->vc_par[0]) respond_ID(tty);`, and
  `respond_ID`'s entire answer is the VT102 id `"\033[?6c"`. So `ESC [ c` and
  `ESC [ 0 c` are answered, and nothing else in that family is.
* `csi_DEC`'s `case 'c'` is **not a question at all**: `CSI ? Ps c` is the console's
  *cursor-type set* (`vc_cursor_type = CUR_SIZE(par…)`). This is what the bug that
  found this section was made of: the `linux` terminfo the editors here read
  builds its cursor capabilities out of sets - `civis=\E[?25l\E[?1c`,
  `cnorm=\E[?25h\E[?0c`, `cvvis=\E[?25h\E[?8c` - and vim writes `civis` on every
  command line it paints and again as it leaves. Answering a set queues a reply no
  one asked and no one reads; it waits in the input queue as typed text for
  whoever reads next, so quitting vim left `9c9c` on the prompt and busybox tried
  to run it (`-sh: 9c9c: not found`). Measured with `strace` on the guest: two
  `write(1, "…\033[?1c…")` with no `read(0, …)` after them, and two answers of
  `\033[?62;1;2;6;7;8;9c` queued.
* `csi_ECMA`/`csi_DEC` both handle `case 'n'` with the same 5/6 test, so
  `ESC [ ? 6 n` is the same question as `ESC [ 6 n`. It was not treated as one:
  the swallow was measured off the raw parameter *bytes* (`params.first()` is
  `?`) while the answer was measured off the parsed ones, so the private form left
  unanswered - a caller waiting on a reply the console does send. `first_query_param`
  is now the one parse both halves read.
* `EPgt`/`EPeq`/`EPlt` sequences - which is `CSI > c`, the secondary Device
  Attributes request - reach neither handler, so the console does not answer them
  and neither does this one. It travels to the wire instead of being answered with
  an identity invented here.

Two gaps with names, not stubs: the cursor type a `CSI ? Ps c` asks for is not
drawn (there is no `vc_cursor_type` behind this console's cursor, which has one
state - `Grid::cursor_visible`), and a `--mode terminal` boot with a real terminal
on the far end therefore does not get the blinking or shape that sequence asks
for. Pinned on the host by `a_cursor_type_set_is_forwarded_and_never_answered`,
`a_device_attributes_query_is_answered_and_not_forwarded`,
`a_secondary_device_attributes_query_is_forwarded_not_answered`,
`a_query_to_a_terminal_the_kernel_does_not_draw_travels_unanswered` and
`a_query_to_a_screen_the_kernel_draws_is_answered_and_kept_off_the_wire`, and in
the guest by `t-tty-query`, which drives one end of a pty pair as the program and
reads the other as the emulator - so "answered and not forwarded" and "not
answered, and therefore forwarded" are two different observable queues rather than
a reading of the same one. Quitting vim on the built image, which is how this was
reported, now leaves the prompt empty; it used to leave `9c9c` and
`-sh: 9c9c: not found`.

Three more, each with the prerequisite it is waiting for:

* **The answering half cannot be pinned by a booted test.** `cargo xtask test`
  boots with no display, so no grid exists, so every question a booted program
  asks of a `/dev/pts` or a console pair is forwarded - which is the right answer
  for that boot and pins nothing about the case where the kernel draws the screen.
  `t-tty-query` covers the forwarding half end to end; the answering half rests on
  the host tests above until the gate grows a framebuffer boot.
* **A serial console's width is not knowable from the guest**, and Linux has no
  better answer for a `ttyS0` either: `stty cols 120` is the fix a person types,
  and a forwarding boot no longer needs it, because the terminal at the other end
  reports its own geometry now. What *was* wrong - guessing `80` and then also
  answering the question so that nothing could correct it - is fixed. A terminal
  that wants to say its size (`IAC SB WILLSYNCD?`-style negotiation, or `ESC [ 2048 ) 0`)
  is not implemented and is not pretended to be.
* **Cell counting for a non-ASCII glyph is unmeasured, so it is unfixed.** Both
  models count one byte as one cell, which is what `Grid` has always drawn and what
  the cursor inherits from it - consistent, and wrong for a UTF-8 terminal in
  exactly the way a `⏎` (3 bytes, 1 cell) shows up. Aligning it needs a
  measurement of wide/narrow cell advance on a real Linux console first; that, not
  a per-byte guess, is the number to copy. Same for `CSI S`/`T`, `L`/`M`, `@`/`*`,
  `P`/`X`, `DECSTR`, `DECCOLM` and origin mode (`DECOM`), which neither model
  implements: a sequence nobody acts on moves nobody's cursor, so the report and
  the screen still agree, and each stays a gap rather than a half-implementation.

* **The kernel's line editor is gone; `n_tty`'s is what remains.** The canonical
  mode used to keep a 64-line history for the up arrow, walk it with the arrow
  and `^P`/`^N`, offer `^A`/`^B`/`^E`/`^F`/`^K`/`^L`/`^T`, and recognise an
  `ESC [ A` as one key rather than as characters — all of it a *line editor's*
  job on Linux, where `n_tty` claims exactly ERASE/KILL/WERASE/REPRINT/LNEXT and
  types every other byte into the line, arrows' `ESC [ A` included. The shells
  and editors on this image (fish, vi) run the terminal raw and bring their own
  editing, so the kernel's editor served nobody and disagreed with `read(2)`
  about what a canonical line contains. Canonical mode now: unclaimed control
  bytes are characters (echoed as their `ECHOCTL` `^X` form, and `ESC [ A`
  reaches a canonical reader inside its line), kill/werase erase from the end
  with `\b \b`, and `^R` reprints the line without replaying a prompt the
  discipline never owned. Pinned in the host tests
  (`a_typed_escape_sequence_reaches_the_reader_with_the_line`,
  `unclaimed_control_bytes_are_typed_into_the_line`,
  `vreprint_redraws_the_pending_line`) and in the guest by
  `t-tty-query`'s cooked half.

---

### 7.1c Which consoles the kernel has — **DONE**, two gaps named

**The kernel used to be told how it was launched, which is not a fact about a
machine.** `cargo xtask run --mode terminal|gui|mirror|weston` picked one of four
words — `mpos.headless`, `mpos.nomirror`, `mpos.mirror`, `mpos.compositor` — and
the kernel re-derived its whole console policy from it: whether the framebuffer
console was *the* console, whether the serial wire also got the bytes, and whether
the GPU was engaged at all. The first three are one question in three costumes.
The fourth — "is there a window?" — is a fact about the *host*, and the machine
cannot discover it either: a QEMU booted with `-display none` still has a
virtio-gpu and still answers `GET_DISPLAY_INFO` with a mode (that is the note the
headless flag used to carry to justify itself). So the old shape had a word that
was neither a machine fact, like a device, nor a Linux one.

What replaced it is the parameter Linux has always used for exactly this:
`console=`. `src/boot/console_list.rs` reads it — allocation-free, because it runs
at the top of the boot task before the heap exists — and the rules are Linux's:

* every `console=` word names a console, and the log goes to all of them;
* the **last** one is preferred: its writes park until the hardware has taken them,
  where a peer sink is written best-effort, so a slow host terminal can never
  throttle the console somebody is reading;
* a value naming a console this machine does not have is reported and ignored, as
  Linux reports and ignores one.

Two names are accepted: `ttyS0`, the wire, and `tty0`, the virtual console on the
screen (Linux's spelling for "the console currently displayed"). The four run modes
became four lists — `console=ttyS0` for terminal and weston, `console=tty0` for gui,
`console=ttyS0 console=tty0` for mirror — so mirror stopped being a flag pair and
became an *order*, and terminal and weston became the same list, because what
differs between them (a compositor driving the scanout) is runtime, not boot-time.

**Four lists were one list too many, and three modes are the honest count.** That
last sentence is the reason the fourth word went away: a mode that tells the guest
exactly what another mode tells it was never a fourth machine. `weston`/`compositor`
is deleted, and `gui` — which had been the fourth shape, `console=tty0` with the
serial line sent to `/dev/null` — is the wire-alone list with a window on it. What
is left is the two questions a mode can actually answer: is there a window, and is
the framebuffer one of the guest's consoles. So `terminal` and `gui` share
`console=ttyS0` and differ only in `-display`; `gui` and `mirror` share the QEMU
wiring and differ only in one `console=tty0`. Every mode now puts the wire on stdio,
which deletes a branch rather than adding one: the mode that discarded the serial
line discarded the kernel log with it, and a log nobody can read is not a machine
anybody wants — that was the one mode whose wiring and console list could disagree
about the wire, and `run_modes_round_trip_and_name_their_console_list` used to spend
half its assertions policing that agreement.

`weston` is *not* kept as a synonym for `gui`, and that cost a shape change in the
config layer. `[qemu] mode` used to fall back to `mirror` when it could not parse
the word (so a `cargo xtask test` boot, which attaches no window, would not fail on
a typo it never uses) — a fallback that is now the wrong answer, because the retired
word names a machine whose consoles differ from the default's. `QemuConfig` therefore
stores the key as text (`mode_text`) and `run_mode()` resolves it at the two places
that boot a window: absent or blank means `mirror`, an unknown word is an error. The
image marker keeps its `build/console.mode` name and its old contents read as "no
marker": an image baked as `weston` costs one boot-file refresh to rename it, and the
`mpos.cmdline` it rewrites is already `gui`'s.

Records elsewhere in this file that say `--mode weston` are measurements of the boot
that name described, and are not rewritten. The reading of an old `--mode gui` record
now splits by what it describes: one that says the console is *on* the framebuffer —
line 308's "with the serial line discarded", the `KD_TEXT` console of line 228 — and
today's `gui` agree again (see the reversal record below); one that describes the
window left for a compositor and the log on the wire was the a0015ba interim shape,
and its machine is today's `--mode terminal` with a window, or `--mode mirror` for
the console-in-both-places.

**The rule the design rests on, and what was not measured.** "The log goes to
every console named, and the last is preferred" is `kernel-parameters.txt`. The
reading this kernel depends on is stronger: a console *not* named is not a console
at all. That is what makes `console=ttyS0` alone mean "the wire and nothing else",
and therefore what lets `--mode terminal` be a one-word list instead of needing a
headless flag. It is the rule in `register_console()`, which drops a console the
command line did not ask for once a preferred console has been chosen — **read out
of the console registration code, not measured on a machine here.** The half that
*was* measured has its own record above: `SET_MASTER`, `VT_PROCESS` and
`KDSETMODE` were measured against `vt.c`/`vt_ioctl.c` when the seat landed.

**The display device is engaged on every boot now.** A wire-only boot used to
`drop` the GPU and never hand it to the render task; that was the same flag doing a
second job. With the flag gone the task is spawned whenever the probe finds a
device, because `/dev/fb0` is a device a program may open and a session may claim
the card, whatever the kernel's own console list says. What the list decides is
only whether the kernel's *log* moves onto the screen.

**The grids are made whenever there is a display.** Six grids sized to the
scanout (160x50 cells on a 1280x800 window) are made when the render task starts,
in every mode, exactly as the compositor path always did; the console list decides
only whether the kernel's *log* moves onto them. The alternative was tried first
and rejected on measurement: make them lazily, on the first
`DRM_IOCTL_SET_MASTER`, since that is the moment the scanout can be handed to a
text console and therefore the moment a released VT has to be drawable — six grids
cheaper on a boot that never draws. `t-ioctl` caught what that costs: it failed
with `the console reports 25 rows (got 50, want 25)` and `80 columns (got 160,
want 80)`, because the tests that take DRM master (`t-seat`, `t-drm*`) run earlier
in the same suite, so the console's window *changed under it* mid-run. A console
whose geometry depends on who holds the card is neither Linux's answer — fbcon
binds to the display whatever the DRM master is doing — nor a stable one, and the
test was right to say so. What it pins now is the rule: the console's window is the
screen's grid in cells whenever there is a screen (checked against the
framebuffer's own `FBIOGET_VSCREENINFO` and the 8x16 font), and 25x80 only when
there is none. The cost is real and accepted: six grids on every boot that has a
display, including a `cargo xtask test` boot that never shows them, which is what a
machine whose display device is up pays.

**`cargo xtask test` on this change.** All milestone markers (`M0_OK` … `M8_OK`,
`All ready`), 131 user programs built, 114 `=== RUN`, 112 `=== PASS` - and the run
does **not** reach `=== SUMMARY`, because `t-tty-vtime` hangs and times it out (the
pre-existing red `AGENTS.md` records, unchanged by this work). One FAIL:
`t-stdresolve`, 19 of 20 live DNS rounds, one `baidu.com` lookup answering
`EAI_AGAIN` while this host was also running the build; every other network program
passed and it passed in the previous run, which is the shape `AGENTS.md` says to
read as load. `t-ioctl` passes on the new rule (the log shows `the console's rows
are the screen's`). The 14 programs after `t-tty-vtime` in name order never ran -
`t-dsp`, `t-udev-worker`, `t-uevent`, `t-umask`, `t-uname`, `t-unix`, `t-unix-dgram`,
`t-unix-scm`, `t-unlinkat`, `t-wait4`, `t-waitid`, `t-write`, `t-writev`, `t-xattr` -
which is a limit of this tree and not of this change: the hang is where the suite
stopped before it too.

**Two gaps with names, not stubs.**

* `console=tty1`..`console=tty6` — Linux's "pin the log to that VT" — is *refused*
  rather than approximated: this console writes to the VT that is on screen, which
  is `tty0`'s meaning, so answering the word while doing something else would be
  the private dialect the conventions refuse. The value is reported as unknown and
  the boot proceeds on the consoles it did name.
* `/dev/console` has no preferred-console plumbing: it follows the console
  currently on screen, and the list's preference decides only the write policy.
  Linux makes the last `console=` both the preferred console's device and the
  routing rule; only the second half exists here.

**`gui` moved back onto the framebuffer, with the wire kept — a deliberate
reversal, not the old `/dev/null` mistake.** The paragraph above folded `gui` onto
`console=ttyS0` (wire-alone list, window attached) and deleted the shape that put
the text console on the screen. A user asked for that shape back: the whole machine
in the window — boot log, virtual consoles, login prompt and shells all rendered
there, the host terminal quiet. So `gui` now bakes `console=tty0` (the parser always
supported the framebuffer-alone list; the note above that "no run mode bakes this
list any more" is reversed). What makes this *not* the discarded-and-deaf mode the
collapse removed is where the wire goes: not stdio (the terminal stays quiet) and not
`/dev/null` (the log survives). It is a launcher-side copy to `build/serial.log`,
because three writers reach the port whatever the guest's console list says — the UEFI
loader prints to COM1 before the kernel runs, the kernel banner prints before the
`console=` parse, and a panic forces the serial wire back. The mode may silence the
terminal; it may not make it deaf. `gui` and `mirror` therefore now differ in the
guest's list *and* in the host wiring, so `a_mode_word...retired`'s claim that three
words own three distinct lists holds again, and the QEMU test renamed to
`a_mode_switches_the_window_and_where_the_wire_is_read` pins that `gui` puts the wire
on a file and not on stdio. The retired `weston` boot-file refresh now rewrites the
line for real (`console=ttyS0` → `console=tty0`) rather than only renaming the marker.
**Not yet re-booted:** the `gui` and `mirror` windows were not re-driven after this
change; the in-window-console behaviour is read off the `render.rs`/`wire_bytes`
`vt_is_sink` gate and the getty-on-`tty1` wiring, the same caveat the a0015ba record
carries — a manual boot of `cargo xtask run` (now defaulting to `gui`) is what closes
it.

### 7.1d The VT mode struct is Linux's, not a dialect — **LANDED** (2026-10-29)

The symptom came from a desktop session, not from the gate: on Linux one
compositor can run on `tty1` and a second on `tty2`; here the second answered
`Failed to open session: Function not implemented (os error 38)` while the first
was still running on `tty1`, and `^A 2` had moved the screen to `tty2`.
`seatd`'s own log (`SEATD_LOG=debug`) then said what the kernel had failed to do:
after the first client was killed there was no `Client disconnected`, the second
connection logged `Could not add client: seat is VT-bound and has an active
client` / `Resource busy`, and `os error 38` is libseat's reading of that answer,
not a kernel `ENOSYS` (the kernel's own `syscall N -> ENOSYS` and ioctl-`ENOTTY`
notes never appear in that boot).

Three defects sat in the same struct, all three invisible to `t-seat` because the
test spoke the kernel's dialect:

* **The request words carry no size.** `VT_GETMODE` and `VT_SETMODE` are plain
  `_IO(VT, 1)`/`_IO(VT, 2)` — `0x5601`/`0x5602`, bits 16-31 zero — and the
  kernel's contract is `sizeof(struct vt_mode)` (8) bytes either way.
  `Tty::vt_ioctl` derived the count from `_IOC_SIZE`, so a caller that wrote
  Linux's plain request had **zero** bytes read (`VT_SETMODE`: every promise
  stored all-zero, i.e. automatic, with no signals) and **zero** bytes written
  (`VT_GETMODE`: the probe's pre-filled `0xAA` buffer came back
  `01 00 aa aa 01 00 aa aa` — the ioctl succeeded and told the caller nothing).
* **The mode numbers were swapped.** The crate had `VT_AUTO = 1`,
  `VT_PROCESS = 0`; `<linux/vt.h>` is `VT_AUTO 0x00`, `VT_PROCESS 0x01`.
* **The fields were the wrong width.** `from_bytes`/`to_bytes` put `relsig`,
  `acqsig`, `frsig` at bytes 2, 3, 4 as `u8`; Linux's are three `__s16` at 2-3,
  4-5, 6-7 (little-endian), and `vt_setmode` writes zero over `frsig`.

`t-seat` was green throughout for the reason §7.1's `t-drm-lease` paragraph
already records: it built its requests with `ior(VT, 0x01, 8)`/`iow(VT, 0x02, 8)`
and wrote `[mode, waitv, relsig, acqsig, frsig, 0, 0, 0]` — the same private
encodings the driver matched on, and the same swapped constants at the top of the
file. A test that speaks the kernel's dialect cannot see the dialect.

**Measured after the fix** on the same image (guest probe, `/root/vtraw2.txt`, and
the two-compositor run):

* `VT_SETMODE` of `{VT_PROCESS, relsig=SIGUSR1, acqsig=SIGUSR2}` reads back
  `01 00 0a 00 0c 00 00 00`; before the fix the read-back was
  `00 00 00 00 00 00 00 00` (the request was accepted and cannot be found).
* `VT_ACTIVATE(2)` delivers `relsig` (SIGUSR1) to the process that wrote the
  promise, and `VT_RELDISP` afterwards is what lets the switch complete — the
  tested shape of the `vt_switch` dance `src/vfs/vcmux.rs` implements.
* `seatd`'s log now shows the negotiation it was written to do:
  `Disabling client 1 on seat0` on the switch away, `Added client 2 to seat0` /
  `Opened client 2 on seat0`, then `No clients belonging to VT 2 to activate` on
  the second compositor's exit and `Opened client 1 on seat0` after switching
  back to `tty1`.
* The second `niri` runs and exits cleanly on `SIGINT` (`VT2B-N2-RC 0`) where it
  aborted with `os error 38` before the fix — the user-visible fact this closes:
  two compositors on two consoles, one session released and re-acquired, as on
  Linux.

Pinned by the corrected `t-seat` (both machines; `VT_GETMODE` reads back what
`VT_SETMODE` wrote, the `frsig` read-back is zero, the refusals are unchanged);
host Linux is the reference. **Counterfactual**: with the driver and the struct
helpers reverted (the corrected test kept), the x86_64 arm answers
`pass=228 fail=1 (229 built)`, `CF-EXIT=1`, and the one red program is `t-seat`
with five claims — `VT_GETMODE reads back the mode and both signals`,
`frsig is ignored and reads back zero, the rest survives`,
`a refused VT_SETMODE changed nothing`, and both `EINVAL`s reading `0` where
`-22` is Linux's. Green on the fixed tree: x86_64 `all 229 user tests passed`,
aarch64 `all 228 user tests passed`, `mpos-kunit 34 passed, 0 failed` on all
twelve lanes, host stage `1178 tests, 0 failed`.

**The rest of the family** — `VT_LOCKSWITCH`, `VT_UNLOCKSWITCH`, `VT_ACKACQ`, and
the `VT_WAITUNTIL` arm that was occupying `0x560c` — is measured, served and
pinned in §7.1e below.

### 7.1e The switch lock, the acquire ack, and the call that was never Linux's — LANDED (2026-10-29)

The `'V'` family still had three dialect-shaped holes after §7.1d:
`VT_LOCKSWITCH` (`0x560b`) had no arm at all (`ENOTTY`), `VT_UNLOCKSWITCH`
(`0x560c`) was shadowed by an **invented** `VT_WAITUNTIL` arm — a command no
Linux has, answering on the number of one it does — and `VT_RELDISP`'s third
argument, `VT_ACKACQ` (`2`), was folded into the release answer
(`release_ack(vc, buf != 0)`), so an acknowledgement was indistinguishable from
"hand the screen over".

#### Measuring Linux first

The desktop's own console was the wrong instrument: VT 1 there is niri's
`VT_PROCESS` console and answers every switch with a promise the compositor
owns, so a probe run from a shell could not separate "the lock stopped it" from
"the release was never answered". The reference was taken instead from **this
host's own kernel booted in QEMU as the guest** — `/boot/vmlinuz-linux`
7.2.11-arch1-1 with a throwaway initramfs whose `/init` is a static probe
(`init*.c`, `-kernel`/`-initrd`, `-vga std`, `-display none`,
`console=ttyS0`): real VTs, no compositor, `/init` as root. The probes needed
one correction of their own — `/dev/console` is the *last* `console=` in the
list, so a first round lost its output to the VGA; printing on an explicitly
opened `/dev/ttyS0` fixed it.

Measured on that kernel (values are the ioctl returns, `EINVAL` = −22,
`ENXIO` = −6, `EPERM` = −1):

| question | measured answer |
|---|---|
| `VT_LOCKSWITCH` / `VT_UNLOCKSWITCH` as root | 0 / 0, from a descriptor on *any* console |
| as uid 1000 (no `CAP_SYS_TTY_CONFIG`) | `EPERM` for both — `VT_ACTIVATE`, `VT_RELDISP` too (`VT_GETMODE` with a NULL pointer answers `EFAULT`, so it is *not* permission-gated) |
| scope | **machine-wide** (`vt_dont_switch` is one static): locking through console 2's descriptor stopped a switch asked from console 0 |
| `VT_ACTIVATE(2)` while locked | 0, screen stays on 1 |
| unlock, then nothing | screen **still** on 1 — a request made while locked is dropped, not replayed |
| fresh `VT_ACTIVATE(2)` after unlock | 0, screen moves to 2 |
| lock the console that owes a release, then `VT_RELDISP(1)` | 0, **screen still moves** — a lock gates new requests, not answers to ones already asked |
| `VT_RELDISP` on a `VT_AUTO` console | `EINVAL` for every argument (0, 1, 2) |
| `VT_RELDISP(0)` / `(1)` on a `VT_PROCESS` console with nothing outstanding | `EINVAL` / `EINVAL` |
| `VT_RELDISP(2)` on a `VT_PROCESS` console, nothing outstanding | **0** — twice in a row |
| `VT_RELDISP(1)` after agreeing, again | `EINVAL` |
| activating a `VT_PROCESS` console | `acqsig` delivered, and `VT_RELDISP(2)` on it answers 0 |
| `VT_ACTIVATE(0)` / `(1000)` | `ENXIO` / `ENXIO` |
| `VT_ACTIVATE(63)` (`MAX_NR_CONSOLES`, a legal number with no console) | **0**, nothing moves |
| `VT_WAITACTIVE(0)` / `(1000)` | `ENXIO` / `ENXIO` |
| `VT_WAITACTIVE(63)` | **parks**, until a signal interrupts it (`EINTR`, errno 4) — no built-in timeout |
| `VT_WAITACTIVE(active)` | 0 at once; while a release is outstanding it parked 402 ms and returned 0 after the answer |

#### What landed

* `crates/term/src/vtmode.rs`: `MAX_NR_CONSOLES = 63`, `VT_ACKACQ = 2`,
  `VT_LOCKSWITCH = 0x0b`, `VT_UNLOCKSWITCH = 0x0c` (each with the measurement
  beside it); a `locked: bool` on the table (Linux's one `vt_dont_switch`, not a
  per-console field), `set_locked`/`locked`, and a `Decision::Blocked { to }` so
  the policy can say *"answered, moved nothing"* — `request_switch` returns it
  before anything else, while `release_ack` deliberately ignores the lock (the
  measured in-flight case).
* `src/vfs/vcmux.rs`: `set_switch_lock`/`switch_locked` (the table's door) and
  `acquire_ack(vc)` — true only for a `VT_PROCESS` console, which is the mode
  gate Linux measured for `VT_ACKACQ`. `apply` treats `Blocked` as the no-op it
  is: Linux's answer to the request is 0, and nothing is queued.
* `src/vfs/tty.rs`: `0x0b`/`0x0c` arms replace the invented `VT_WAITUNTIL`
  (`0x0c` is now `VT_UNLOCKSWITCH`, as Linux has it) — both `owns_it`-gated,
  answering 0; `VT_RELDISP` now separates `VT_ACKACQ` (0 on a promise console,
  `EINVAL` on an automatic one) from the 0/1 answer, and refuses any other
  argument rather than reading it as a truthy agreement; `VT_ACTIVATE` checks
  Linux's `MAX_NR_CONSOLES` (so 63 is a silent success with no console behind
  it, and only 0/past-63 is `ENXIO`); `VT_WAITACTIVE` gets the same range check
  (was: parked forever on 0). The `size` word derivation the §7.1d fix left
  unused is gone, with the reason it is unused written where it stood.
* `user/tests/src/bin/ns/t-seat.rs`: the three `VT_WAITUNTIL` claims are gone; the
  lock, the drop-on-unlock, the switch-after-unlock and the acquire ack are
  claims, all encoded with Linux's numbers. The lock/switch claims run while the
  console is still `VT_AUTO` on purpose — a `VT_PROCESS` console being asked to
  leave would send `relsig` to the test process itself, which installs no
  handler.

#### Pins, gates, counterfactual

`t-seat` is the pin (both machines; host makes no claim — §7.1d's reason).
Green tree: x86_64 `pass=229 fail=0 (229 built)`, aarch64 `pass=228 fail=0
(228 built)`, `mpos-kunit 34 passed, 0 failed` on all lanes, host stage
`1178 tests, 0 failed` (`vtlock-gate1.log`,
`vtlock-gate-a1.log`). **Counterfactual**, kernel side reverted and
the corrected pin kept (`vtlock-cf.log`): `CF-EXIT=1`,
`pass=228 fail=1 (229 built)`, `t-seat` the one red program, exactly the claims
the gap describes —

```
FAIL:  VT_LOCKSWITCH succeeds (got -25, want 0)
FAIL:  a locked request moves nothing (the screen is still here) (got 2, want 1)
FAIL:  VT_RELDISP(VT_ACKACQ) succeeds on a promise console (got -22, want 0)
```

`VT_UNLOCKSWITCH` passing under the old kernel is the dialect itself: the
invented `VT_WAITUNTIL` arm answered 0 for argument 0, which is precisely why the
command had to be measured before being removed.

#### Named divergences

* The capability gate is `root` (uid 0), the proxy this kernel uses for
  `CAP_SYS_TTY_CONFIG` elsewhere — Linux's check is the capability bit, which a
  root-less credential holder could have. Same shape, narrower access.
* The lock is never cleared by anything but `VT_UNLOCKSWITCH`, which matches
  Linux (`vt_dont_switch` is not reset on process exit) and is why a lock left by
  a dead session holds the screen still until someone with the capability lifts
  it — the same machine-wide trap Linux has.
* `VT_WAITACTIVE` on a legal number with no console behind it parks until a
  signal, as Linux's does; this kernel's consoles are six, so `VT_WAITACTIVE(63)`
  is a park nobody will ever end except by signal — Linux's own fork of the same
  shape (`MAX_NR_CONSOLES` is 63 there and consoles can be allocated only up to
  it, but its callback never completes for an unallocated one either).

### 7.1f `VT_OPENQRY`/`VT_DISALLOCATE`: allocation has answers — LANDED (2026-10-29)

The `'V'` family's last hole was not a wrong answer but a *made-up* one:
`VT_DISALLOCATE` (`0x5608`) was `0x08 => 0, // VT_DISALLOCATE: nothing to free.`
Every argument, every console, every state: success. A seat manager that handed
a console back got the same answer whether it had one to give or not, which is
the shape this repository treats as the worst thing it can do (§3's rule 2).

The measurement was on Linux 7.2.11, run as the host's own kernel in QEMU with a
static `/init` (`init6.c/init7.c/init8.c`, serials `serial{6,7,8}.log`;
the instrument is §7.1e's). Six consoles, tty2 and tty4 opened and closed by the
probe, its own tty1 the screen:

| call | argument | measured answer |
|---|---|---|
| `VT_GETSTATE` | — | `v_active` 1; `v_state` `0x3` at boot (bit 0 plus console 1), `0x7` with tty2 open, `0x13` with tty4 open; the in-use bit **clears on close**, and `v_signal` is never written |
| `VT_OPENQRY` | — | rc 0 and an `int`: the **lowest console not in use** — `2` at boot (console 1 in use), `3` after tty2 was opened, `2` again after it closed; `ENXIO` when every console is taken (not reached in six) |
| `VT_DISALLOCATE` | 0 | rc 0, **no state change** (the state mask reads back the same, twice measured) |
| | 1000, `-1` | `ENXIO` (6) |
| | 63 (legal, no console) | `EBUSY` (16) |
| | 5, 6, 3 (never opened) | `EBUSY` |
| | tty2 / tty4 with the fd still held | `EBUSY` |
| | 1 (the screen) | `EBUSY` |
| | tty2/3/4/5 opened then closed | **0 the first time, `EBUSY` the second** |

The last row is the state machine: opening a console allocates its `vc_data`,
closing drops the in-use bit but leaves the allocation, and only
`VT_DISALLOCATE` gives it back — once. This machine's consoles are pty pairs
whose grid lives in the terminal, so there is no screen memory to allocate or
free, but the *bookkeeping* is what the call answers about, and it is the only
way the second call can be `EBUSY`.

**What landed.** `src/vfs/vcmux.rs` keeps an `ALLOCATED: AtomicU32` bit per
console — set by `mark_allocated`, called from `Tty::set_foreground(Some(..))`
(a session taking the console over is Linux's `vc_allocate` on open) and from
`complete_switch(to)` (a switch landing on a console allocates it, Linux's
`vc_allocate` on activate) — and `disallocate(vc)` answers `true` only for an
allocated console that is not on the screen and holds no session, clearing the
bit. `src/vfs/tty.rs`'s `0x08` arm now answers Linux's order: `0` is the
measured no-op, `> MAX_NR_CONSOLES` (63) is `ENXIO`, a console number this
machine does not have is `EBUSY`, the screen is `EBUSY`, a held console is
`EBUSY`, an unallocated one is `EBUSY`, and an allocated idle one is `0` once.

**Named divergences** (all in `docs/uapi/` item 130):

* There is no screen memory to free; the call releases the allocation record
  only. A future per-console buffer would make "free" mean Linux's thing.
* Linux allocates on **open** of the console's device; this machine allocates
  when a session takes it (`TIOCSCTTY`). A process that holds `/dev/ttyN` open
  without taking it as its session has allocated nothing here, so
  `VT_DISALLOCATE` can give that console back where Linux answers `EBUSY`. The
  pin therefore does **not** claim that shape.
* `ENXIO` for "every console in use" is how this kernel answers `VT_OPENQRY`
  ([`vcmux::free_console`] `None`); Linux's own six-console run never reached it,
  so that arm is this kernel's honest reading of the row above, not a measured
  one.

**Pin** `user/tests/src/bin/ns/t-seat.rs`: `VT_OPENQRY` names a console of the
machine and the state mask leaves it free; `VT_DISALLOCATE(0)` is a no-op that
changes no console's state; the screen is `EBUSY`; console 63 is `EBUSY`; 600 is
`ENXIO`; then a forked child takes a console that is neither active nor in use
(`setsid`, `TIOCSCTTY`, 400 ms, `TIOCNOTTY`, exit) and the claims measure the
sequence — a session holding it is `EBUSY`, the in-use bit clears when the
session leaves, the console is given back with 0, and the second call is `EBUSY`.
The "a console nothing ever opened is `EBUSY`" row is measured on Linux but not
claimed: the allocation bit is machine-wide, and a sibling program in the same
boot that switched a console (`t-vt` does) has already allocated it — the claim
failed on exactly that twice before it was dropped, which is the sort of
cross-program coupling a pin has to be written against.

**Gates and counterfactual.** `cargo xtask test --arch x86_64` →
`all 230 user tests passed` (15 not run), `mpos-kunit 34 passed, 0 failed`,
stage 1 1185 tests, `EXIT=0` (`vtalloc-gate3.log`);
`--arch aarch64` → `all 229 user tests passed` (16 not run), kunit 34,
`EXIT=0` (`vtalloc-gate-a3.log`). Counterfactual
(`vtalloc-cf.log`, the three kernel edits reverted from
`vtalloc-kernel.diff` (130 lines), pin kept): `CF-EXIT=1`,
`pass=229 fail=1 (230 built)`, the one red program `t-seat`, five claims:
`FAIL:  VT_DISALLOCATE on the console on the screen is EBUSY (got 0, want -16)`,
`FAIL:  VT_DISALLOCATE on a console this machine does not have is EBUSY (got 0, want -16)`,
`FAIL:  VT_DISALLOCATE above MAX_NR_CONSOLES is ENXIO (got 0, want -6)`,
`FAIL:  a console a session holds is EBUSY (got 0, want -16)`,
`FAIL:  and giving it back twice is EBUSY (got 0, want -16)`. The diff was
re-applied in the same job (`grep -c "pub fn disallocate" src/vfs/vcmux.rs` → 1).
`Full record: docs/uapi/ §5.1 item 130`.

### 7.2 Input: virtio-input (evdev) — **DONE**

`src/drivers/virtio/input.rs` is a real evdev provider, and this is what makes
`libinput` accept a device. At `init` each device's capability picture is read
from the virtio config (`ev_bits` per event type, `abs_info` per axis,
`prop_bits`, `ids`) and frozen; the node answers `EVIOCGVERSION`, `EVIOCGID`,
`EVIOCGNAME`, `EVIOCGBIT(evtype)`, `EVIOCGABS(axis)` and `EVIOCGRAB` (the ioctl
dispatcher in `fs.rs`). Nodes live at `/dev/input/eventN` (major 13, minor
64+N), are announced with `SUBSYSTEM=input` uevents, and have
`/sys/class/input/eventN/{dev,uevent}` - so udev/`libinput` enumerate them the
way Linux's do. Keyboard events also feed the console line discipline as before.
The QEMU machine attaches `virtio-keyboard-pci` **and** `virtio-tablet-pci` (a
pointer). A reader - blocking, `select`, or an `epoll` interest - is woken by
the service task the moment a record lands, and a grab is arbitrated per open
file description: `EBUSY` to a second claimant, released when the claimant's
descriptor closes.

**Who a record belongs to** is Linux's other half, and it is done. While the
grab is held, a reader that is not the grabber is told nothing - neither the
records, nor a readable answer from `poll` - and two readers of an *ungrabbed*
node each see every event, which the single shared queue could not do either
(whoever read first consumed it for everybody).

The device keeps one *window* of records and gives every client a *position* in
it (`crates/evdev`) instead of handing each client a buffer of its own the way
Linux does: the same picture with the copying shared. A position is a sequence
number in the device's record stream rather than an index into the window, so
the window dropping its oldest record - the bound that keeps an unread device
from pinning memory forever - moves the floor under a client instead of shifting
what it has not read, and a client that fell further behind than the window is
long resumes at the oldest record still held: the accounting Linux does with
`SYN_DROPPED`. A client is an open file description (`File::ofd`), the same key
the grab and `flock` already arbitrate by; its position is taken when the
description opens the node and forgotten when the description's last descriptor
closes, so an address that is reused cannot inherit a reader's place. While the
grab is held the non-owners' positions are lifted past the records that were the
grabber's, so a release hands the window to nobody - the records the grabber did
not read are still its own.

The policy sits in `crates/evdev` rather than in the driver, because the driver
is bare metal and the policy is arithmetic: nine host tests pin it (two readers
each see every record; a client that appears late does not read the backlog; a
grab keeps the records from every other reader; a release does not hand the
window over; a position below the window resumes at the floor; only the clients
a record is *for* are woken - so a non-owner is not woken to find nothing; a
short buffer is `EINVAL`; a forgotten client starts at the end of the window;
the clientless read is not the grabber). What `t-evdev` adds on the machine is
the *shape* of the rule, because the host sends no keystrokes during a run:
`poll` on a non-owner is never ready while the grab is held, the owner's own
answer is unchanged by its grab, and - when a record was queued, which the test
reports rather than assumes - draining one reader leaves the other's copy
intact. That last one is the assertion a shared queue fails, so a run with a
record to work with does discriminate; a run without one says so in its own
output. A *blocking* read by a non-owner of a grabbed device is the one case
that cannot be asserted from inside the guest without a keystroke, and the
`readable`/`take` pair in the unit tests covers it.

One divergence, recorded rather than papered over: `read_at` with no client - a
kernel reader that never named a description, which is the VFS's own `read_file`
and a `splice` source - reads as a client of its own, keyed 0, an address no
description can have. `read`/`readv`/`pread` all arrive through `File::read` and
so carry the real description; the clientless reader sees only what arrives after
it first reads, and someone else's grab excludes it, which is what Linux's
`pread` on a grabbed device from a non-owner means.

**The self-test's hands: `/dev/uinput`.** Everything above could be pinned on
the machine except one thing - a rule about *whose* event a record is needs a
record, and the self-test host sends no keystrokes. `crates/uinput/src/lib.rs` (the
interface's arithmetic) and `src/drivers/uinput.rs` (the device) close that. A
program opens `/dev/uinput`, declares what its device can report
(`UI_SET_EVBIT`, `UI_SET_KEYBIT` and the rest of the family), names it
(`UI_DEV_SETUP`), and asks for it to exist (`UI_DEV_CREATE`) - at which point it
appears as the next free `/dev/input/eventN` with the ordinary evdev face, and
every whole `struct input_event` written to the descriptor is what that device
reports. `UI_DEV_DESTROY`, closing the descriptor, or the process exiting takes
it away again, node and all: the descriptor *is* the device, so a `dup` is one
device and a second `open` is another. The arithmetic - which request means which
bit, what a write has to be shaped like, how `struct uinput_setup` is laid out -
is ungated and has six host tests of its own; the device is bare metal, like the
driver it feeds.

`t-evdev` now makes a device, finds it by the name it gave it, and pins the rule
with records it reported itself: both readers see the frame; draining one leaves
the other its copy - the assertion a shared queue fails; while the grab is held
the owner is readable and the non-owner is not, and the owner reads its own
event; a release hands nothing over; the next record is the other reader's
again; and destroying the device takes the node out of `/dev/input` and ends the
stream for a descriptor still holding it. None of it depends on the host, so it
runs on every sweep.

What a uinput device does *not* get, recorded because it is the shape of the
thing and not a defect: a `/sys/class/input/eventN` tree - `sysfs` builds its own
tree once at boot and has no runtime registration - so `udev`/`libinput` will
not classify a device made this way. That is enough for the conformance suite,
which opens the node directly, and not enough for a compositor; it is a `sysfs`
job rather than an input one. `UI_ABS_SETUP` and force feedback are not
implemented either: a synthetic device has no axes and answers `EVIOCGABS`
`EINVAL`, which is the honest answer for one whose geometry nobody described.

Writing the test found an ABI defect that had been there since the ioctls were
added, and this work fixed it: `EVIOCGNAME` answered with the length *including*
the terminating NUL, and a virtio device's name kept the config's own terminator
*inside* the string - so a caller that used the answer as a length counted a byte
that is not part of the name (a 20-character keyboard name came back as 22).
Linux's answer is `strlcpy`'s: the name is what stands before its first NUL, a
size of zero is the length query (answered without copying), and the answer is
that length *excluding* the terminator even when the copy had to be cut short,
which is how a caller with a small buffer learns the name did not fit. The
standalone arm that served sizes whose low byte is zero - the 256-byte buffer
`libevdev` passes - answered differently from the family handler, so it is gone
and one branch answers for every size. `t-evdev` pins the rule without
hardcoding any host's name: the answer must equal the position of the first NUL
in the buffer it wrote.

**Two more findings came out of the same boot, and both are about what a
*classifier* asks rather than about input.** `EVIOCGPHYS`/`EVIOCGUNIQ` answered
`ENOTTY` for the strings a virtio input device does not have, and `libevdev`'s
`libevdev_set_fd` tolerates a failure there only when the errno is `ENOENT` -
which is what Linux's own `str_to_user` returns for a NULL attribute - so the
wrong one made the whole read fatal, far from the ioctl that caused it: libinput
gave up with "failed to create input device" for *every* node on the machine,
and a compositor came up with a screen and no keyboard. And the
`/sys/dev/char/M:m` / `/sys/dev/block/M:m` links pointed at the class entry
rather than at the device that entry names; a reader resolves them to identify a
node, and `evdev_device_have_same_syspath` compares the *strings* a device's own
`fstat` devnum and the path udev gave it resolve to, so two answers that disagree
is a device libinput drops silently. They carry the *device tree's* path now
(`../../devices/virtual/...`), block devices excepted because this tree has no
device directory for them. `t-evdev` pins the two errnos; the sysfs side is
`src/vfs/sysfs.rs`'s own tests.

### 7.2b `/dev/dsp`: the OSS parameters belong to the writer — **DONE**

The virtio-sound driver used to decide everything at boot — S16LE, two channels,
44.1 kHz "or the nearest", and a header comment that openly said no userland
existed to ask. On Linux those numbers are *negotiated per open*, through the
`'P'`-typed `SNDCTL_DSP_*` family in `linux/soundcard.h`, and a program that
cannot ask cannot fall back either. The family now answers on `/dev/dsp`:

* `SPEED`, `STEREO`, `CHANNELS` and `SETFMT` (and `GETFMTS`, `GETBLKSIZE`,
  `GETOSPACE`/`GETISPACE`, `RESET`/`SYNC`/`POST`) — with the rounding rule read
  off the header's semantics: a rate that is not on the device's list moves the
  stream to the *nearest one it has* — nearest by relative distance, which is
  what `44100 → 48000` and `10000 → 11025` agree on — and the ioctl answers what
  the stream settled on rather than what was asked (`abi::oss_round_rate`,
  host-tested). A real reconfiguration is a stop → `SET_PARAMS` → prepare →
  start cycle on the device itself, and a refused one restores the old
  parameters and answers `EINVAL`.
* The refusals are answers too: `SETFRAGMENT`/`SUBDIVIDE` (the buffer geometry
  is this driver's `SET_PARAMS` constant today) and `NONBLOCK` (the hand-off
  blocks in the device; a flag that promised otherwise would be the lie this
  kernel's rules put above the feature) each answer `EINVAL` by name.
* Pinned by the request words' `_IOC` recomputation (host, `abi::oss_tests`) and
  end-to-end in the guest (`t-dsp`, including `fstat` showing a `chmod` that
  stuck).
  **This bullet was untrue when first written and is true only now** — see §12.4a. The
  self-test machine never registered `/dev/dsp`, because the driver searched for the sound
  card at the wrong PCI ID, so `t-dsp` failed wholesale from its first `open`: this entry
  claimed an end-to-end guest pin for a node that did not exist. The host `_IOC` pin was
  always real; the guest half landed with the ID fix and the user-address DMA fix that
  followed it.

### 7.3 AHCI/SATA (stretch) — **DONE: the driver, the second disk, and what measuring it corrected**

**Why**: real hardware support beyond virtio. Every block device this kernel had
driven hung off a virtio transport, so the storage path was only ever exercised on
a machine that already has the paravirtualisation the kernel needs for everything
else. A SATA controller is the other half of that sentence: a device with its own
register file, its own DMA rules and its own failure modes, on hardware QEMU
presents with one `-device`.

**What it is not**: it is not on the compositor path. §7.4's list is about pixels
and none of it touches storage. It is here because the kernel's answer to "what is
a disk" was *one driver wide*, and a second driver is what turns that answer into
a claim rather than an accident. Deliberately out of scope: NCQ, ATAPI, port
multipliers, hotplug and 28-bit LBA. One controller, one port, `IDENTIFY`,
`READ DMA EXT`, `WRITE DMA EXT`, `FLUSH CACHE EXT`.

#### A disk has a *name* now, and that is the part to settle first

`crate::uevent::Numbering::of_boot_disk` is the one function the whole system
agrees on for what a block device is called: `/dev` builds its nodes from it,
`/sys/class/block/*/dev` prints it, `/proc/partitions` lists it, and a uevent
listener matches an event against it. It is hard-coded - `vda`, major 254
(`VIRTIO_BLK_MAJOR`), the boot disk's partitions - and every one of those names
hangs under a hard-coded devpath, `/devices/virtio/block/<name>`.

That is right while there is one disk and wrong the moment there are two. Linux's
answer is the one to copy rather than invent, because it is the answer userland
already reads: a SCSI/SATA disk is `sda`, major **8**, minor 0, partitions at
1.., and `/dev/vda` and `/dev/sda` are two devices no program treats as synonyms.
A kernel that called a SATA disk `vda` would be publishing a private dialect in
the one place §3.3 cares about most - a name.

| | virtio-blk | AHCI |
|---|---|---|
| name | `vda`, `vda1`… | `sda`, `sda1`… |
| major | 254 (`VIRTIO_BLK_MAJOR`) | 8 (`SCSI_DISK_MAJOR`) |
| minor | 0 for the disk, 1.. for partitions | the same rule |
| devpath | `/devices/virtio/block/vda3` | `/devices/ahci/block/sda` |

So the work has two halves and the smaller one comes first, which is §4 rule 7's
own advice ("the refactor lands first, green on its own, then the change"): the
numbering becomes the numbering of *the disks this machine has*, built from the
block devices that actually came up, with the devpath a fact carried per disk
rather than derived from the name. That refactor changes nothing while there is
one disk - and it is testable anyway, because `sysfs`'s and `procfs`'s host tests
already build `Numbering` literals by hand, so a *second* disk's rendering in
`/proc/partitions` and under `/sys/class/block` can be pinned with no hardware at
all.

#### The driver, mechanically

- **Probe by class code, not by vendor.** `crate::pci::find` matches vendor and
  device ids, which is what a virtio device has and what a SATA controller does
  not: the class is `01`/`06`/`01` - mass storage, SATA, AHCI 1.0 - and
  `Device::class_code()` already computes exactly that. Enumerating
  `pci::devices()` and matching the class is the whole of the discovery.
- **The register file is BAR5** (`ABAR`), a memory BAR, so it is *not* in the
  direct map: `mm::map_mmio` is the existing window for exactly this, the same
  call `virtio`'s `Hal` makes for its own BAR. `COMMAND_MEMORY_SPACE` and
  `COMMAND_BUS_MASTER` have to be turned on first, as `VirtioBlk::init` does.
- **Bring-up is the spec's reset sequence**: set `GHC.AE`, clear `GHC.HR`, wait
  for it to clear, read `CAP`/`PI`, and for the first implemented port whose
  `PxSSTS.DET` says "device present, PHY up" (3) run `PxCMD.ST` off → `FRE` off →
  set `PxCLB`/`PxFB` → `FRE` on → `ST` on. Every wait is bounded, because this
  runs on the boot path of a machine that may have no such disk: a controller that
  never answers has to end in `None` rather than in a `hlt`.
- **Four aligned allocations**, each its own frames: the command list (1 KiB,
  1 KiB-aligned), the received-FIS area (256 B, 256-byte-aligned), one command
  table whose command header is 128-byte-aligned, and a page-sized bounce buffer
  for the data - the same single physically-contiguous page the [`BlockDev`]
  contract already promises every caller, so this driver is not the one that has
  to copy twice. `mm::alloc_frames` + `mm::phys_to_virt` is the pair `HalImpl`
  already uses.
- **One command at a time.** `PxCI` takes one bit; the driver waits for it to
  clear and *then* reads `PxTFD`/`PxIS` for the error bits rather than treating
  the bit clearing as success. An ATA error reports itself in `PxTFD.ERR` with the
  command already retired, so a driver that checked only the bit would call a
  failed read a successful one - the shape §4.2 forbids.
- **`IDENTIFY` is the discovery** (`0xEC`, the device's 256 words read into the
  bounce page): the LBA48 capacity in words 100..103 becomes
  `capacity_sectors`, and a device that will not identify itself is a plain
  `None` - there is no honest way to present one.
- **`flush` is `FLUSH CACHE EXT`** (`0xEA`), answering `true` only when the
  command completed without an error, which is what `BlockDev::flush` asks of a
  device that has a cache.

#### The machine, and the pin

The self-test machine boots its ESP through virtio-blk and must keep doing so: the
point of the SATA disk is that there are *two* disks, not that the boot moved. So
the test boot gains an `ich9-ahci` controller with one raw disk image attached
(`-device ich9-ahci,id=ahci`, a `-drive …,if=none`, and an `ide-hd` on `ahci.0`),
which is a change in `xtask/src/qemu.rs`'s `Boot::Esp` arm plus a file for
`xtask/src/selftest.rs` to make - not `machine.toml`'s `extra_args`, which would
leave the wiring invisible to the tree the gate is run from.

`main.rs` tries virtio-blk first and AHCI second, so a machine with either boots
and a machine with both has both. The pin is a guest program that opens
`/dev/sda`, reads sector 0, writes a sector and reads it back, checks
`/proc/partitions` names it with major 8, and checks that the capacity `IDENTIFY`
reported is the capacity the reads can actually reach - a capacity that is
*reported* but not *readable* being the failure a wrong `PxCLB`/`PRDT` setup
really has.

#### One thing that is a choice rather than a gap

The controller's interrupt is not wired to anything, and `BlockDev` has no
interrupt-driven path: the driver polls `PxCI`. That is honest rather than
temporary - a uniprocessor kernel driving one command at a time has nothing to do
while it waits - and it is the same choice `virtio`'s synchronous paths already
make.

#### What was built, and the two things the machine corrected

`src/drivers/ahci.rs` is the driver: probe by class code, BAR5 through
`mm::map_mmio`, the spec's reset sequence, stop-the-port-then-point-it-at-our-memory
bring-up, four aligned DMA pages, one command at a time through slot 0, and
`IDENTIFY`/`READ DMA EXT`/`WRITE DMA EXT`/`FLUSH CACHE EXT`. The numbering
refactor it needed landed first (`c1e5932`), `main.rs` brings up virtio-blk and
then AHCI so a machine can have both, and the test machine gets an `ich9-ahci`
with a 4 MiB disk beside its ESP. `t-ahci` is the pin - 16 checks over
`/dev/sda` - because every line of the driver is a volatile access to hardware
and no host test can reach any of it.

**Two things the first working version got wrong, both found by booting it, and
both worth a line because they are the kind of mistake the design could not have
predicted.** The first is `PxSIG`. The design said "refuse anything that is not
the ATA signature `0x00000101`", which is what the spec's table suggests. The
measured controller reports **`0xffffffff` on the port that has the disk on it**
until that port has been brought up, so the gate rejected every port and the boot
printed no SATA disk at all. The signature is not the presence question -
`PxSSTS.DET` is, and it said `0x113` ("device present, PHY up") correctly all
along - so the driver now refuses exactly one thing, the ATAPI signature
`0xeb140101`, and lets `IDENTIFY` decide what a disk is. That is also the shape
Linux's `ata_dev_classify` has: ATAPI, SEMB, PM and ZAC are named, and everything
else is a disk.

The second is the **unpartitioned disk**, which the numbering refactor deliberately
left as it was and flagged (§7.3 said the driver would answer it). The old rule
gated a disk's whole name on its having a partition table, so an unpartitioned
disk had no `/dev/sda`, no line in `/proc/partitions` and nothing a program could
open - including the partitioner that would have put a table on it. The test
image is 4 MiB of zeros with no table, so this arrived immediately: `/dev/sda`
did not exist and `t-ahci` failed at its first check. The rule is now the one
Linux has - the whole disk is numbered whatever is on it - with a host test in
`uevent` for the empty-table case, and that is why the numbering carries the
disk's own size rather than deriving a partition's.

#### The third thing the machine corrected: what the driver costs a boot

`cargo xtask run` stopped printing anything after `virtio-blk: vda, ...` for
**28.4 s** before the next line, which reads as a hang and is not one - the boot
completes. Measured on a copy of the image with the same wiring and a
timestamped serial log: the gap sits between `virtio-blk: vda, 4194304 sectors`
(`main.rs:374`) and `blk: no data partition on this disk` (`main.rs:418`), which
is `drivers::ahci::init()`'s window. Removing the device with
`-machine q35,sata=off` makes the same two lines **2 ms** apart, so the cost is
the SATA probe, and the QEMU monitor's `info pci` names the device: a plain
`-machine q35` already carries an ICH9 SATA controller at `00:1f.2`
(`8086:2922`) with nothing attached to it.

What the driver does with that controller, read out of an instrumented boot:

```
ahci-probe: 00:1f.2 bar=0x81084000/0x1000 GHC=0x80000000 CAP_PI=0x3f
ahci-probe:   port 0 SSTS=0x0    port 1 SSTS=0x0    port 2 SSTS=0x113  <-- DET == 3
ahci-wait: PxCI retire FAILED after 7067 ticks          = 28.3 s
ahci-dead: TFD=0x441 CI=0x1 IS=0x40000001 SIG=0xeb140101 SSTS=0x113 CMD=0xc017
```

Port 2 answers `PxSSTS.DET == 3` - "device present, PHY up" - with no device
behind it, the driver brings it up, issues `IDENTIFY`, and **`PxCI` never
retires**. It did not need to be waited on: the same read shows `PxIS.TFES` set
(bit 30 of `0x40000001`) and `PxTFD.ERR` set (bit 0 of `0x441`), i.e. the port
answered "that command failed" on the first read and the wait was looking only at
the retirement bit, which is what `identify`'s own error check - at
`drivers/ahci.rs:274`, *after* the wait - would have seen immediately. The
`PxSIG` had even become `0xeb140101`, the one signature this driver says it
cannot drive; it is read before bring-up, when the same port still reads
`0xffffffff`.

So two faults, one of them about the number:

1. **The wait asked one register a question two registers answer.** Fixed in
   `crates/ahci` (the `mpos-ahci` crate; `drivers/ahci.rs` is behind
   `#[cfg(target_os = "none")]`, so a decision inside it has no reachable test -
   the `pci`/`drivers::pci` and `evdev`/`drivers::evdev` split again):
   `PortStatus::waiting` stops on *either* answer, retired or refused. Five host
   tests carry the measured words above, and one of them - the phantom port -
   fails with the old `PxCI`-only rule.
2. **`WAIT_TRIES = 5_000_000` was a count nobody had costed.** Its comment claimed
   "tens of milliseconds ... on a dead one"; measured, one volatile MMIO read of
   an emulated register under KVM is ~5.7 µs, so five million of them is 28.3 s.
   The count shape stays, and the reason is now written beside it rather than
   assumed: the identical wait runs while a mounted filesystem reads through
   `BlockDev`, which holds the port inside `critical_section::with`, so
   interrupts are masked and the 250 Hz tick counter does not advance - a
   deadline in ticks there would never expire, while reads always do. What a
   count buys therefore depends on what a read costs, on this machine ~1000×
   more than on silicon, which is the honest weakness of the shape and is the
   reason the budget is no longer the only bound.

**What the mask leaves behind is the machine's.** Measured 2026-10-12 by
`src/drivers/kunit.rs`'s `block.what_a_read_costs_the_clock` (written for §10.5's
last row), and it sharpens the sentence above rather than correcting it: no handler
can run *inside* a mask on either machine, so a deadline in ticks still cannot expire
there — but what the count says *afterwards* differs. `arch/x86_64/timer.rs`'s `tick`
is `TICKS.fetch_add(1)`, an interrupt count, so the periods a mask spans are lost from
it for good; `arch/aarch64/timer.rs`'s adds the periods its own timer counter says
have passed, so it **catches up**. Measured across a 41 ms mask (one 64 MiB read):
**`11/10` ticks** on the second machine, where a pure interrupt count could have
delivered at most one. A `busy_wait_ms` deadline in ticks is therefore still the wrong
shape on both - and the *machine* to ask about what a stalled read cost the clock is
the first one.

Measured after, same wiring on an independent copy of the image: **28.412 s → 0.001 s**, and
`t-ahci === PASS` on a machine that does have a disk, where a healthy command
retires at try 0-2 (also measured), so the patience that is left is not being
spent. **Why no test ever caught this:** `xtask/src/qemu.rs:168` gives the
selftest machine an `ich9-ahci` *with* a disk at a lower BDF than the chipset's
own, and the controller loop returns the first disk it finds - so the built-in
empty port is never probed there, while `cargo xtask run` boots a machine whose
only SATA controller *is* the empty one. A machine shape no test machine has.

**The two gaps the first version of this fix left, both closed in the same
investigation, both measured:**

- **A request longer than one page panicked the driver.** `udevd` asking a new
  SATA disk what is on it reaches `AhciDisk::read_at` with **262144 bytes**, and
  a 6144-byte unaligned superblock probe reaches it with **6656**; both ended the
  machine on `check_span`'s assert, because the block node's read hands the
  driver the *whole* covering window of the caller's request
  (`vfs/devfs.rs::DevBlockNode::read_at`) and virtio-blk has always accepted any
  sector-aligned length. The one-page promise was this driver's own, never
  `BlockDev`'s, and §3.3 says whose limit it therefore is: the driver's.
  `AhciPort::issue` now builds **one PRDT entry per bounce page** - a command
  carries `BOUNCE_PAGES` = 32 pages, 128 KiB, and a longer request is more
  commands, planned by `crate::ahci::chunks` - so `PRDTL` says how many runs the
  device fills and the total goes in `PRDBC`. `check_span` keeps only what is
  still a contract, the sector boundary on both offset and length, which is the
  pair virtio-blk asserts too. The pin is `t-ahci`: a 16 KiB write and read
  (four runs) and then **one `pread` of 1 MiB** - eight commands, 32 runs each -
  checked against a pattern that is a function of the byte's *index*, because the
  failure this exists to catch is a table whose completion bit is on every
  rather than only the last descriptor: that one reads back perfect with three
  quarters of the buffer unwritten, and a uniform pattern would not notice. The
  `DBC` encoding and the plan are host-tested in `crate::ahci`, including the run
  a 22-bit count cannot say (refused, not truncated).
- **A bring-up that failed kept its memory.** `release()` gives back the command
  list, the FIS area, the command table and the bounce, and it calls `stop()`
  first: a controller still running its engine reads a list that has gone back to
  the allocator. This is not a tidy-up on a hypothetical machine - the `q35`
  controller at `00:1f.2` walks exactly this path on every boot of `cargo xtask
  run`, so the phantom port used to cost 35 pages per boot, and would have cost
  35 more for each dead port a bigger controller has.

**And one claim this section made about the same scratch boots, retracted.** A
qcow2 overlay with `build/mpos-uefi-x86_64.img` as its backing file stopped
printing after `mpos: handing the machine to /init`, and it did so with the
pre-fix driver and with `-machine q35,sata=off` as well, which looked like a
userspace stall worth naming as a separate item. It is not one: **the image's own
guest was running while the overlay read it.** The run wiring opens its disk with
`file.locking=off`, so nothing stopped a second QEMU from taking a live
filesystem as its backing file, and what that boot froze on was another machine
writing underneath it. The same image copied to an independent qcow2 with
`qemu-img convert` and booted on the same wiring with the same kernel runs the
whole way: `Seeding 4096 bits and crediting`, `Saving 4096 bits of creditable
seed for next boot`, `[ ok ]`, no `[ !! ]`, and no `EOPNOTSUPP` anywhere on the
wire. Kept rather than deleted for two reasons: a scratch overlay of an image that
is *also* booted is not a look at that machine but a fight between two of them,
and the bisect that ruled the block layer out (`sata=off`, old driver, same
freeze) is exactly what made the wrong conclusion look earned. A later clean
check - `-machine q35,sata=off` on a freshly converted copy - reaches
`mpos login:`, which is the sentence that ends it.

**What the failed port is allowed to take with it.** `release()` gives a dead
port's pages back only after `stop()` has seen the engine and the FIS receiver
come down. That conditional is not caution for its own sake: a port whose `CR`
never clears still holds `PxCLB` and `PxFB`, so freeing those frames hands the
buddy system a page the *device is writing to*, and the corruption surfaces as a
bad page-cache block or a process's altered data far from here, with no line
pointing back. The measured case stops cleanly (`PxCMD` quiet, `PxCI` empty), so
the leak is the branch and not the rule; the rule is that the branch must not
free. An abandoned attempt to force the point - `SCTL.DI`, re-initialising device
detection to make a stuck port let go - was written, measured as never needed on
this machine, and removed again rather than kept as untested code.

**Gated**: host `629 passed`, `mpos-xtask 36 passed`, guest
`=== SUMMARY pass=132 fail=0 (132 built)` with QEMU exit 33, and `t-ahci === PASS`
over its wide transfers. End to end, on two fresh `qemu-img convert` copies of
the shipped image booted on the run machine's own wiring:

- the shape `cargo xtask run` boots, whose only SATA controller is the empty
  built-in one - `Seeding 4096 bits and crediting`, `Saving 4096 bits of
  creditable seed for next boot`, `mpos login:`, no `[ !! ]` and no
  `Unable to seed` on the wire;
- the same with a real 64 MiB `ide-hd` on an added `ich9-ahci` - `ahci: sda`,
  then the same seedrng lines and the same login prompt, and **no panic** where
  `udevd`'s 262144-byte probe used to end the machine.

One loose end, recorded rather than tidied: a single boot of the empty-controller
shape stopped after `Seeding 4096 bits and crediting` and printed nothing more for
45 s. It has not reproduced since - four later boots of that shape, and two of the
disk-attached shape, all reached the login prompt - so it is an unreproduced
observation and not a diagnosis, and the `release()` rule above is a safety
measure argued from what a stuck engine owns, not a fix claimed for it. If it is
seen again, the thing to read first is whether that port's `PxCMD.CR` came down.

---

### 7.4 The next compositor: niri, wlroots, and the renderer families — **ANALYSIS**

§7.1–§7.2 answer *weston*: DRM/KMS to present on, evdev for input, `memfd` +
`SCM_RIGHTS` for buffers, and Mesa's software GL through GBM and EGL. That is one
family, and a narrow one - the wlroots architecture with its GL renderer. This
section is what the *other* families want, read off their sources and the kernel
UAPI rather than measured here, and it says so: nothing below has been executed
on the machine, which is why it is a plan rather than a claim. The two
architectures fail for different reasons, and the surprise is which one is cheap.

#### What wlroots' pixman route already has

`WLR_RENDERER=pixman` on the DRM backend never creates an EGL context at all;
`wlr_allocator_autocreate` walks gbm → shm → **drm dumb** → udmabuf and, with no
GBM to be had, settles on the dumb allocator. Its requirements are short and the
card meets every one: `/dev/dri/card0` opened and `SET_MASTER` held (its
`drmIsMaster` check), the `DUMB_BUFFER` capability, `CREATE_DUMB`/`MAP_DUMB`/
`DESTROY_DUMB` with an `mmap(MAP_SHARED)` over the result,
`PRIME_HANDLE_TO_FD` to hand that buffer on, and `ADDFB`/`PAGE_FLIP` or
`MODE_ATOMIC` to put it on the screen. Formats are `LINEAR` or `INVALID` only,
which is what this card produces; `EDID`, modifiers and leases are each optional
to it, and the empty DRM lease it prefers for reopening a node falls back to a
plain `open` on `EINVAL`/`EOPNOTSUPP`, by its own source. So
`WLR_RENDERER=pixman sway` is the cheapest second-compositor experiment there is,
and it should be the first thing this plan does.

What it also needs is not a kernel object: `$XDG_RUNTIME_DIR`, libinput's udev
tagging (present, §7.2), and a seat. `seatd` is in the image and enabled, the
card arrives from the seat manager as a descriptor passed over its own unix
socket - `SCM_RIGHTS`, which this kernel already has (`t-unix-scm`) - and weston
takes its card that way today, which is the model to follow. All of it is rootfs
and init work.

#### What niri needs, and the two things that still stop it

**Where it stopped first, measured.** niri 26.04, booted in the guest, does not
reach the renderer at all - it dies in the TTY backend's setup with

    thread 'main' panicked at src/main.rs:186:6:
    called `Result::unwrap()` on an `Err` value: error initializing the TTY backend
    Caused by:
        0: error opening the primary GPU DRM node
        1: the provided file descriptor does not refer to a DRM node

which is `DrmNode::from_path("/dev/dri/card0")` failing its *identity* check.
niri's own helper had already found the card through eudev, and the node itself
was fine - the right path, an `st_rdev` of 226:0 - because the `drm` crate on
Linux asks sysfs a second question:

    let path = format!("/sys/dev/char/{}:{}/device/drm", major(dev), minor(dev));
    stat(path.as_str()).is_ok()

That is: the node's parent GPU, and the parent's `drm/` directory, whose entries
are the node *names* of one GPU. This tree had everything about the card except
that chain - the node, its class entry, the number's index - so a perfectly good
card was refused. It now has it (`src/vfs/sysfs.rs`: each node's `device` link,
and the parent's `drm/{card0,renderD128}`), which is also the directory
`node_with_type(NodeType::Render)` reads to hand niri `/dev/dri/renderD128` for
`NIRI_PRIMARY_GPU`-free startup. Worth knowing when reading a compositor log:
libdrm's test for the same question is weaker - `fstat` plus a look for
`/dev/dri/card*` - which is why weston never noticed the difference.

**Where it stopped second, measured the same way.** A second boot of niri 26.04,
on a kernel carrying that chain, stopped on the same line of the same panic. The
tree was right - `/sys/dev/char/226:0`, its `device` link, the parent's
`drm/{card0,renderD128}` listing - and the card was still refused as "not a DRM
node", because resolving that path is not one lookup: `226:0` is a link to
`../../devices/virtual/drm/card0`, whose `device` is a link to `../../virtio-gpu`,
and the second link's two `..` have to reach the directory that names `card0` -
a node four levels down. The walk answered `..` by *searching* the tree for the
parent (`Vfs::parent_of`), a walk bounded at 512 directories that returns nothing
when the bound is reached. On the guest's root filesystem - 483 directories at
depth four or less, before the pseudo-filesystems are counted - that budget is
spent before the search gets that deep, so the `..` stood still, `virtio-gpu` was
looked up inside `card0`, and the answer was `ENOENT`. Measured by the host test
that now pins it: the same chain resolves with 480 directories under the root and
fails at 500. The hole was that a splice threw the walk's chain away (`base =
here`) and re-derived it by searching; it now keeps it, and the search is left
where it belongs - a `..` whose base is a cwd, whose ancestors nothing has
walked. niri has not been booted since *that* fix either, so what it meets next
is again read off its source rather than measured, and it is the renderer below.

> **Update, measured (2026-10-01): it is not the renderer next, and the two
> paragraphs after this one are not where it stops.** Rebooted with the sysfs
> chain in place, niri gets past the DRM-node identity check and reaches
> `niri::backend::tty: using as the render node: "/dev/dri/renderD128"` - and
> stops there, *before* any EGL device is created, so no
> `software EGL renderers are skipped` line is ever printed and the process does
> not exit with an error. It stays alive in state `R` with **zero voluntary
> context switches**: a tight loop, never a wait. What it loops on is the Wayland
> display socket's lock file - the same unit forever on the same name:
>
> ```text
> stat("/run/user/0/wayland-1.lock", ...) = 0
> open("/run/user/0/wayland-1.lock", O_RDWR|O_CREAT|O_TRUNC|O_CLOEXEC, 0660) = 22
> fcntl(22, F_SETFD, FD_CLOEXEC) = 0
> close(21) = 0
> flock(22, LOCK_EX|LOCK_NB) = 0
> fstat(22, {st_mode=S_IFREG|0640, st_size=0, ...}) = 0
> ```
>
> `/run/user/0` holds exactly one file, `wayland-1.lock`, zero bytes, with no
> `wayland-2.lock` and no socket: the name never advances, so this is not a scan
> for a free `wayland-N` but a **lock-and-verify retry that never converges**,
> and the verify is the `fstat`/`stat` pair. Two measurements say the loop is the
> caller's and not libwayland's: the open carries `O_TRUNC` and is followed by an
> explicit `fcntl(F_SETFD)`, which libwayland's `wl_socket_lock` does not do
> (checked against `wayland-server.c` 1.26.0 *and* by disassembling the guest's
> own `libwayland-server.so.0.26.0`); and **niri links no libwayland at all** -
> `readelf -d` lists `libinput`, `libseat`, `libgbm`, `libudev`, `libpixman`,
> `libxkbcommon` and `libc`, and no `libwayland-*` - so it uses
> `wayland-backend`'s pure-Rust server, which is where the loop lives.
>
> **The bug it was spinning on is this kernel's, and it is fixed.** `stat(path)`
> and `fstat(fd)` disagreed about `st_dev` for one and the same file: measured by
> `t-stat-consistency` on `/tmp/t-stat-consistency.lock`, `fstat` answered
> `dev=0 ino=669` where `stat` answered `dev=1 ino=669`. The inode agreed; the
> device did not. `stat` looks the filesystem up by path, and a descriptor cannot
> - and an inode does not name its own filesystem, so the fallback
> (`fs_id_of_inode`) can only match a mount by its *root* inode, which a plain
> file inside the mount is not. `File` therefore records the filesystem id at
> `open`, where the path is known, and `fstat` prefers it; both doors now answer
> the same pair. Pinned by `user/abitest/src/bin/syscall/t-stat-consistency.rs`
> (the two doors, the `O_CREAT|O_TRUNC|O_RDWR` order a lock protocol uses, and
> both `/tmp` and `/run/user/0`).
>
> **The three further defects the diagnosis raised are now settled - one not a
> defect, one fixed, one re-attributed.** First, `/proc/<pid>/fd` readdir does
> *not* skip descriptors: built to the question, `t-fd-list` opens a contiguous
> run of twelve descriptors and finds every one of them in the listing, along
> with the three standard ones. The compositor's `0, 1, 17, 18` was a process
> that had opened and closed `2..=16`, which is what a compositor's startup
> looks like - so the listing is a pin now and the observation is withdrawn.
> Second, the kernel panic **is** a defect and is fixed: `pf_diag` prints the
> faulting instruction's own bytes, and it read them at `rip` *without asking
> whether that page was mapped* - and on an instruction-fetch fault `rip` is
> the faulting address itself, so the read faulted again from ring 0, at the
> same `CR2` with the U/S bit now clear, and the machine died of
> `KERNEL PANIC: #PF` while describing a *user* fault. The read is guarded by
> the same `leaf_pte` question the rest of the diagnostic asks, and the message
> now says when the bytes are not there to print. Measured before and after by
> `t-segv`, which jumps into a `PROT_NONE` page: the run that used to panic now
> prints `PFDIAG ... bytes=[] (empty: the page holding rip is the absent one)`,
> the child dies of `SIGSEGV`, and the parent - and so the machine - runs on.
> That program also faults the common way (a store through a null pointer), so
> a fix that refused to read *any* instruction bytes would fail it. Third, the
> non-root `ENOSYS` is not a kernel gap: the guest's `libseat.so.1` contains no
> `syscall` instruction at all (every call goes through libc), and its backends
> are `noop`, `seatd` and `logind` - there is no `builtin` - so "Function not
> implemented" is libseat's **noop** backend, the one it falls back to when no
> seat daemon answers. The image's own configuration is right (`seatd` is in
> `/etc/runlevels/default`, runs `-g seat`, and `mpos` is in `seat` in
> `/etc/group`), so the next step is to watch the daemon rather than the kernel:
> `rc-service seatd status`, `ls -l /run/seatd.sock` and `id mpos` on a boot
> where the non-root run fails.
>
> What has *not* changed is the conclusion two paragraphs below: a non-software
> EGL device still means `virtio-gpu` 3D, and `DRM_VIRTGPU_*` is still the
> largest single item in this section. What the fix above buys is that niri gets
> past its socket setup to the place that check lives, instead of spinning
> forever before it. **And that item is reachable on this host**, which was
> worth checking before calling it out of scope: QEMU here (11.1.1) carries the
> 3D device under a *different name* - `virtio-gpu-gl-pci`, with `virtio-vga-gl`
> and a rutabaga/gfxstream variant beside it - and
> `qemu-system-x86_64 -display egl-headless,gl=on -device virtio-gpu-gl-pci`
> starts, so the host can present a virgl-capable GPU. The `virtio-gpu-pci` the
> machine boots today has no `virgl` property at all, so 3D is a *machine* change
> plus a kernel one: `machine.toml` would name the GL device and a GL display
> backend, and the kernel would grow the `DRM_VIRTGPU_*` family and the 3D
> command queue behind it. That is a feature rather than a defect - it is why it
> is not in the fix above - but it is not blocked by the host.

> **Update, measured (2026-10-01, the same boot one call further on): the stop
> after the lock file was `listen(fd, -1)`, and this kernel answered `EINVAL`
> where Linux answers 0.** With the `stat`/`fstat` pair agreeing, the
> lock-and-verify loop converged, the name was taken, and niri died one line
> later - still `src/niri.rs:2435`, now on the socket's own error:
>
> ```text
> thread 'main' panicked at src/niri.rs:2435:67:
> called `Result::unwrap()` on an `Err` value: Io(Os { code: 22, kind: InvalidInput, ... })
> ```
>
> That line is `ListeningSocketSource::new_auto().unwrap()`, the `Err` is a
> `BindError::Io`, and the failing call is inside wayland-server 0.31's
> `ListeningSocket::bind_absolute`, which after the lock loop does exactly three
> things: `stat` the socket path, `UnixListener::bind`, `set_nonblocking`. Rust's
> std spells the bind as `socket(AF_UNIX, SOCK_STREAM)` + `bind(fd, addr, 2 +
> strlen + 1)` - 24 bytes for `/run/user/0/wayland-1`, not the
> `sizeof(sockaddr_un)` of 110 a C caller passes - and then `listen(fd, -1)`,
> because on Linux it is the *kernel* that caps a backlog. Measured in the guest
> with a twenty-line C probe making the same calls: `bind(..., addrlen 24)` ok,
> `listen(..., -1)` **`EINVAL`**, `listen(..., 0)`, `(..., 128)` and `(..., 4096)`
> all ok. So the short `addrlen` was not the problem and the negative backlog is
> the whole of it.
>
> `clamp_backlog` refused a negative backlog on purpose ("negative is `EINVAL`"),
> and that reading of the rule is wrong in the one place that matters: Linux's
> `__sys_listen` compares the argument to `SOMAXCONN` as an *unsigned* int, so
> every negative lands on the ceiling instead of being refused. Measured on this
> host before writing it: `listen(fd, -1)` returns 0 for `AF_UNIX` and `AF_INET`,
> and `ss -lx`/`ss -ltn` then report the backlog as 4096 - `net.core.somaxconn`,
> not the zero a "negative means a closed queue" reading would leave. Nor is it a
> corner case anyone had to go looking for: `-1` is what Rust's std passes from
> `UnixListener::bind` *and* `TcpListener::bind`. The rule lives once now
> (`src/net/unix.rs::clamp_backlog`) and the IPv4 pool reads it too - that arm had
> read `-1` as **zero**, a queue one deep, the same defect in the other family's
> clothes. §4.1 carries the rule; `t-unix` and `t-tcp-listen` pin it, each shown
> red on the kernel built before it.
>
> **Where niri stops now, measured the same way.** Rebuilt and booted with the
> fix, `ListeningSocketSource::new_auto()` returns and the two lines that were
> never reached appear:
>
> ```text
> INFO niri: listening on Wayland socket: wayland-1
> INFO niri: IPC listening on: /run/user/0/niri.wayland-1.11.sock
> ```
>
> `/run/user/0` holds `wayland-1` as a real socket (`srwxr-xr-x`, plus its lock
> file and that IPC socket) where the boot before left a zero-byte lock and
> nothing else. The next stop is a *different* call, one line above those in the
> log:
>
> ```text
> WARN niri::backend::tty: error adding primary node device, display-only devices
> may not work: DRM access error: Error loading resource handles on device
> `Some("/dev/dri/card0")` (Bad address (os error 14))
> ```
>
> `EFAULT` from the primary node's resource-handle load, and niri is gone within
> the twenty seconds the probe watched (the renderer refusal below is the rest of
> that story).
>
> **That call was this kernel's, and it is fixed.** `Error loading resource
> handles` is smithay's wrapper around drm-rs's `resource_handles()`, which is
> two calls to `DRM_IOCTL_MODE_GETRESOURCES`: a *sizing* call whose pointers are
> all null and counts all zero, then a *fill* call whose pointers come from the
> `Vec`s reserved at the counts the first call reported (`drm-ffi`'s
> `get_resources`). An empty `Vec`'s `as_mut_ptr()` is Rust's dangling non-null
> pointer - address 4 for `u32` - so the fill call carries `count_fbs = 0` beside
> a non-null `fb_id_ptr`, and this kernel read that pointer as "somewhere the
> caller asked me to write" and answered `EFAULT`. The card has no framebuffers
> before its first commit, so `count_fbs` is 0 on *every* first enumeration:
> nothing about the card was wrong, the call was.
>
> Linux's rule, measured on this host first with a C probe that makes both calls:
> the sizing call answers 0 with the counts (`fbs=0 crtcs=4 conns=8 encs=13` on
> the host's card), and the fill call answers 0 as well - with `fb_id_ptr = 4`
> and `count_fbs = 0` - because its copy sits inside the count test, so a
> zero-length array is never dereferenced. `get_resources`' two arms skip an
> empty array the same way now (`!fbs.is_empty()`, `!ids.is_empty()`), and the
> *poisoned pointer* rule is untouched: a count that asks for a real id at an
> address that is not the caller's is still `EFAULT`, which is what the
> `t-drm-args` check beside it pins from the other side.
>
> Pinned by `t-drm`, whose own enumeration does the two-call idiom against a card
> that has no framebuffer yet - the only state in which this can be observed at
> all, which is why `t-drm-args` cannot carry it (by the time that program runs,
> `t-drm` has created one, so its `count_fbs` is 1 and the arm never fires). The
> kernel built before the fix prints `FAIL: the fill call succeeds with an empty
> array beside a dangling pointer (got -14, want 0)`; the one after it passes.
>
> **The call after that one is the property list, and this time the failure was
> in the caller.** With the primary node added, niri died one line later - no log
> message, a panic in drm-rs itself:
>
> ```text
> thread 'main' (28) panicked at .../drm-0.14.1/src/control/mod.rs:497:29:
> index out of bounds: the len is 0 but the index is 0
> ```
>
> That line is `match values[0]`, which drm-rs evaluates as soon as a property's
> flags carry `DRM_MODE_PROP_OBJECT` - it reads the property's single value to
> learn *what kind* of object the property names. Linux gives every `OBJECT`
> property exactly one such value (`drm_property_create_object` stores the type
> tag), and this kernel had the planes' `FB_ID` and `CRTC_ID` advertising an
> empty list, with the connector's `CRTC_ID` carrying a lone `0` - a value drm-rs
> maps to `ValueType::Unknown` rather than to `CRTC`. So the properties were
> never *wrong* enough to fail a caller's check; they were wrong enough to make
> one index off the end of its own array.
>
> Measured through libdrm on this host's card before writing it: the connector's
> `CRTC_ID` and both planes' `CRTC_ID` answer `count_values = 1`,
> `values[0] = 0xcccccccc` (`DRM_MODE_OBJECT_CRTC`), and a plane's `FB_ID`
> `0xfbfbfbfb` (`DRM_MODE_OBJECT_FB`) - `0x40` (`OBJECT`) in the flags of all
> three, with `0x80000000` (`ATOMIC`) beside it. The three properties now carry
> their tag, and `OBJECT_FB` joins the three tags the file already had
> (`DRM_MODE_OBJECT_*` out of `<drm_mode.h>`, all four now matching it).
>
> Pinned by `t-drm-props`, which asks each of the four by name and checks flags,
> count and value. Counterfactual, measured in a worktree at the same commit:
> the kernel built before the fix fails it, the one after passes.
>
> **Named, not fixed: the `ATOMIC` flag.** Those properties are
> `ATOMIC | OBJECT` on Linux, and Linux *hides* them from a client that has not
> set `DRM_CLIENT_CAP_ATOMIC`; this kernel accepts the cap and stores nothing, so
> the flag is absent and the properties are shown to every client. Closing it
> honestly means the cap becoming per-file state and the property lists filtered
> by it - a change nothing yet asks for (niri sets the cap), so it is written
> down here rather than half-done.
>
> **Update, measured (2026-10-09, three `libdrm` probes against the host's own
> card): the rule above is right, and narrower than the sentence sounds.** Run on
> two open file descriptions of `/dev/dri/card1` so the cap's *scope* is measured
> rather than assumed:
>
> - **The list is filtered, per open file description.** A CRTC lists **6**
>   properties on a client that has not set the cap and **9** on one that has -
>   `ACTIVE`, `MODE_ID` and `OUT_FENCE_PTR` appear only for the capped client, each
>   carrying the `ATOMIC` flag - and the uncapped descriptor still lists 6 after the
>   capped one set the cap, so the state is the *file's*.
> - **Asking by id is not filtered.** `drmModeGetProperty` answers for an atomic
>   property's id on the uncapped client and reports the flag: what Linux gates is
>   the *enumeration*, not the door. That is the half a reader gets wrong from the
>   sentence above, and it is why the fix belongs in the list builder rather than in
>   `GETPROPERTY`.
> - **Which properties carry it**: on a plane `FB_ID` and `CRTC_ID` are
>   `ATOMIC | OBJECT`, and so are `SRC_X`/`SRC_Y`/`SRC_W`/`SRC_H` and
>   `CRTC_X`/`CRTC_Y`/`CRTC_W`/`CRTC_H` (with `IN_FENCE_FD`, `FB_DAMAGE_CLIPS`),
>   while `type`, `IN_FORMATS`, `IN_FORMATS_ASYNC`, `zpos`, `rotation`,
>   `COLOR_ENCODING` and `COLOR_RANGE` are **not**; on a connector only `CRTC_ID`
>   is, and `EDID`, `DPMS`, `non-desktop`, `max bpc` and `vrr_capable` are not. So
>   this card's object-typed properties, the plane's position/size family and the
>   CRTC's `ACTIVE`/`MODE_ID` are exactly the set to mark.
> - **One property is unmeasured**: this kernel's `pixel blend mode`. The host's
>   plane lists no blend property at all, so it stays unmarked and says so rather
>   than being marked because the shape looks like its neighbours.
>
> The change that follows is five pieces: `PROP_ATOMIC` (`1 << 31`, `drm_mode.h`'s
> number); a per-open-file-description cap keyed on the same `ofd` the framebuffers
> already carry as `owner` (`set_client_cap` takes it; the release path prunes it
> beside `release_framebuffers`); the flag on the properties above; a filter in
> `obj_get_properties` (`OBJ_GETPROPERTIES`) that skips them for a client without the
> cap; and a pin in `t-drm-props` - the plane's `FB_ID` absent from the list before
> the cap and present with the flag after it, on the same descriptor, with a second
> descriptor as the control that the state is the file's.
>
> One instrument note for whoever takes it: `strace -f niri` ended *two* earlier
> boots in `KERNEL PANIC: #GP` from ring 0 (err `0x0`, `rip 0xffffffff8004b01f`,
> with `0xffffffff8013aede` at `rsp+0x0c0`), while `strace /bin/true` in this
> boot exited 0. So it is not "any ptrace on this kernel" - it is something a
> traced compositor reaches, and it is a defect of this kernel and not of niri: a
> user process must not be able to panic the machine. Not diagnosed here;
> recorded with the two boots that saw it. The same boot also logs
> `error spawning "waybar": Os { code: 12, kind: OutOfMemory }`, which is not
> what a missing binary answers (`ENOENT`) and is worth a look of its own.

> **Update, landed (2026-10-09): the five pieces are in, and the probe that wrote
> them settled two things the sentence above did not say.** A second instrument on
> the host's card - every property of every connector, CRTC and plane with its
> flags, on a descriptor that had set the cap, beside one that had not - answers
> both questions the five-piece list left open:
>
> - **The connector door filters too.** `drmModeGetConnector` reported **17**
>   properties to the uncapped descriptor and **18** to the capped one, on the same
>   card, with `CRTC_ID` the difference - the CRTC's 6-and-9 above is the same rule
>   seen through `OBJ_GETPROPERTIES`. So the skip belongs in *both* list builders,
>   which is also what this file's own comment demands of `CONNECTOR_PROPS`: a
>   client that read a connector from one door and not the other would otherwise be
>   handed two different connectors.
> - **`IN_FENCE_FD` and `OUT_FENCE_PTR` are atomic properties**, which the sentence
>   above left ambiguous by naming them only in a parenthetical. Measured: the
>   plane's `IN_FENCE_FD` reports `0x80000080` (`ATOMIC | SIGNED_RANGE`) and the
>   CRTC's `OUT_FENCE_PTR` `0x80000002` (`ATOMIC | RANGE`). Both are marked.
>
> What landed (`drivers/drm.rs`): `PROP_ATOMIC` (`1 << 31`) beside one `ATOMIC_PROPS`
> list that *both* the reported flag and the two filters read, so the shape a caller
> sees and the set the cap hides cannot drift apart; `DrmState::atomic_ofds`, keyed
> on the same `ofd` the framebuffers carry as `owner`, written by `set_client_cap`
> (a value of 0 *un*sets it, which is the request weston makes on teardown) and
> pruned in `master_closed` beside `release_framebuffers`; the skip applied through
> one `without_atomic` that compacts the ids and their parallel values in place, in
> `get_connector` and in `obj_get_properties` alike; and `get_property` left
> deliberately *un*filtered, so a caller that asks for an atomic property's id on an
> uncapped descriptor is still answered, and still told the flag. Pinned by
> `t-drm-props`, which reads both doors on one descriptor with a second descriptor
> as the control and asserts the change is *exactly* the atomic set - nothing the
> uncapped list had is missing from the capped one, and everything it gained is
> flagged. `t-drm` and `t-drm-sync` now set the cap before they read an atomic
> property by name or by index, which is what a compositor does: weston 16 has no
> legacy path left and could not read its own frame properties without it.
>
> **Two things this deliberately did not do.** `MODE_ATOMIC` itself is not gated on
> the cap here, and whether Linux gates it is **unmeasured** - the probe that would
> have asked got `EACCES` from *both* descriptors, because a compositor holds the
> master on the development host and the master check answers first; settling it
> needs a card with nothing on it, and taking the master off a live desktop is not a
> thing to do to one. And `pixel blend mode` stays unmarked, for the reason the list
> above gives: the host's planes carry no blend property at all, so there is no
> measurement to follow rather than a shape to copy. One older difference is named
> here rather than changed: Linux spells `CRTC_X`/`CRTC_Y` `SIGNED_RANGE` (`0x80`)
> where this card spells them `RANGE`, which is about the property's *shape* and not
> its visibility, and is older than this change.

niri's TTY backend is `GpuManager<GbmGlesBackend<GlesRenderer>>` and nothing
else - there is no pixman renderer in it - and, worse for this kernel, it
*rejects* the renderer that is available:

    ensure!(!egl_device.is_software(), "software EGL renderers are skipped");

So on llvmpipe the render node is left `None`, no primary renderer is ever
created, and `connector_connected` cannot obtain one: there is no output at all.
That is a deliberate upstream choice (software EGL devices "segfault on importing
dmabufs from other renderers"), not a bug to route around, so **niri here
requires a hardware-style GL device**: `virtio-gpu` 3D. The `DRM_VIRTGPU_*`
family - `GET_PARAM`, `RESOURCE_CREATE`, `RESOURCE_INFO`, `SUBMIT_3D`,
`EXECBUFFER`, `MAP`, `TRANSFER_{TO,FROM}_HOST`, `CONTEXT_INIT`, resource blobs -
is what virgl (and venus, for Vulkan) is built on, and it is the largest single
item in this section.

> **Update, measured (2026-10-02): that item landed, and what stops eglinfo is
> not it.** The 3D half is answered — `VIRGL` and `CONTEXT_INIT` negotiated, the
> `CTX_*`, `RESOURCE_CREATE_3D`, `SUBMIT_3D`, `TRANSFER_*_3D` and `GET_CAPSET*`
> commands dispatched, the cap sets cached at bring-up, `EXECBUFFER` and
> `TRANSFER_FROM_HOST` made real — and on the GL machine the driver states the
> result in its own words:
>
> ```text
> virtio-gpu: virgl=1 context_init=1 capsets=2 cached=2 mask=0x6
> ```
>
> Every number there is the one the Linux measurement below produced, and
> `cached=2` is the one that carries weight: it is both the `GET_CAPSET_INFO` and
> the `GET_CAPSET` round trip completing. It is not enough to produce a renderer,
> and the reason is a *different* hole, measured the same way on
> `virtio-gpu-gl-pci` with `-display egl-headless,gl=on`:
>
> - **every EGL platform eglinfo can initialise reports software.** `eglinfo -p
>   surfaceless` and the device and GBM platforms answer `OpenGL renderer string:
>   llvmpipe (LLVM 23.1.2, 128 bits)` — the software rasteriser — on a card with
>   3D behind it.
> - **Mesa's loader says what it wanted, and did not get it.** It prints
>   `MESA-LOADER: failed to retrieve device information` once per lookup, and the
>   message list inside the shipped `libEGL.so.1` names the two other ways out:
>   `MESA-LOADER: device is not located on the PCI bus`, and `failed to get
>   driver name for fd %d` / `DRI2: failed to get driver name`.
> - **The card's parent device answers nothing.** `/sys/dev/char/226:0/device`
>   resolves to `/sys/devices/virtual/virtio-gpu`, and on it `vendor`, `device`,
>   `subsystem`, `driver`, `modalias` and `uevent` are *each* `ENOENT`; the
>   directory holds one entry, `drm/`. The chain below the node is right —
>   `/sys/dev/char/226:0/device/drm/` lists `card0 -> ../../drm/card0` and
>   `renderD128 -> ../../drm/renderD128`, each `dev` reading back `226:0` /
>   `226:128`, and `drmGetNodeTypeFromFd` answers `PRIMARY` for `card0` and
>   `RENDER` for `renderD128`. The *minor* is modelled; the *device* is not.
> - **libdrm agrees, and this is the sharpest number.** A twenty-line `gd` probe
>   against `libdrm.so.2` (2.134.0) answers `drmGetDevices2(0, devs, 16) = 0` —
>   it enumerates *no* device — where Linux returns the card; `kmscube` says the
>   same thing in words, `no drm device found!` then `could not open drm device`;
>   and `drmGetVersion(fd)` names the driver **`mpos`**, where Linux names it
>   `virtio_gpu`.
>
> **Two interpositions say what the fix is not.** Interposing `drmGetVersion` to
> return `virtio_gpu` (confirmed applied: the probe then prints it), and
> interposing `open`/`openat` to hand `device/vendor` and `device/device` the
> values Linux's card reports (`0x1af4` / `0x1050`), each changed *nothing* — the
> renderer stayed llvmpipe, and the loader kept refusing. So Mesa is not choosing
> on the version name, and not on the PCI ids alone: it is refusing a device
> whose parent chain has no bus identity at all — no `subsystem` link above all,
> which is what `devices/virtual/...` literally means. The direction of the
> remaining work is therefore the device model rather than the command queue:
> the card has to hang off a device that says what it is, as Linux's sits three
> levels down (`.../0000:00:01.0/virtio0/drm/card0`, with the PCI function's
> `vendor`/`device` and the virtio device's `subsystem`). Until that exists
> `is_software()` is true, no renderer eglinfo can report is anything but
> llvmpipe, and this section's first bar is unreachable however complete the 3D
> family is.

> **Update, measured (2026-10-02, the same day, one instrument later): the gate
> is libdrm's device information, not the sysfs files the loader reads
> directly.** The design the block above argued — the card needs a bus identity
> in sysfs — was tested rather than built, by a recorder that logs every `/sys`
> path a caller opens or resolves (`LD_PRELOAD` over `open`/`openat`/
> `readlink`; the alternative, `strace -f`, is the instrument this file already
> records panicking the machine). It says something narrower, and it says it
> twice:
>
> - **on the guest** the loader asks exactly three questions about the render
>   node, in this order — `open /sys/dev/char/226:128/device/vendor`,
>   `open …/device/device`, `readlink …/device/subsystem` — and all three
>   `ENOENT`;
> - **on this host**, whose Mesa is the same 26.2.3 and whose libdrm is the same
>   2.134.0, a working card (amdgpu) is asked **only for the `subsystem` link**:
>   `readlink /sys/dev/char/226:128/device/subsystem -> ../../../../bus/pci`.
>   The loader never reads `vendor` or `device` at all.
>
> So the guest is not missing a file the loader wants for its own sake; it is on
> a *fallback* path, taken because libdrm's `drmGetDevice2` — which is where the
> PCI id comes from on a working system — could not describe the card. That
> reading fits the library's own imports (`libgallium` pulls `drmGetVersion`,
> `drmGetDevice2`, `drmGetDevices2` and `drmGetNodeTypeFromFd` from libdrm; with
> udev built in, `drmGetDevice2` answers out of the *udev* database rather than
> by reading sysfs at run time) and fits the number this section already has:
> **`drmGetDevices2` returns 0**.
>
> Serving the three questions through the same preload settles it as a test.
> With `device/vendor` reading `0x1af4`, `device/device` `0x1050` and
> `device/subsystem` resolving to `/sys/bus/pci`, the renderer is **still
> llvmpipe**, and the loader asks nothing further under `/sys`. Two candidate
> gates are therefore ruled out by measurement instead of argument: the kernel
> driver *name* (`drmGetVersion` forced to `virtio_gpu`, confirmed applied — no
> change) and the per-node sysfs identity (served — no change). What is left is
> the layer underneath both: what `udev` was told about the card.
>
> **The design is re-opened on that, and the next measurement is named.** Dump
> the guest's udev database entry for `c226:0` and set it beside Linux's for the
> same card, then find the property libdrm's udev path needs and does not get.
> `DEVTYPE=drm_minor` is absent from the node's `uevent` today (measured: it
> carries `ACTION`, `DEVPATH`, `SUBSYSTEM`, `DEVNAME`, `MAJOR`, `MINOR` and
> nothing else), and `ID_PATH` and the `PCI_*` keys a udev rule would add have
> never been looked at. Nothing in the device model changes until that dump is
> in hand: the sysfs chain the block above proposed would have been built to
> satisfy a caller that is not the one failing.
>
> Two instrument notes, both machine defects, recorded because they cost this
> measurement three reboots. The guest's console — tty1, carried over the wire
> by the kernel's console mux, since `/etc/inittab` puts no getty on ttyS0 —
> **stops accepting input and stops emitting output after a session of heavy
> commands**, with the machine still running and `info status` still answering.
> And the 9p share is exported to a bus the guest enumerates — `0000:00:09.0` is
> there — while the boot prints `virtio-9p: no share on the bus`, so there is no
> file channel into the guest to work around the first defect with.

> **Update, measured and then built (2026-10-02, the same night): the chain the
> caller reads, and what this tree now answers.** The first recorder was
> incomplete, and that is why its answer was too: libdrm opens sysfs through
> `fopen64`, `open64`, `opendir` and `stat64`, and the first version hooked only
> `open`/`openat`/`readlink` - so *libdrm's own reads were invisible to it*, and
> what it showed was Mesa's fallback rather than the parse that fails. With
> those four doors covered, the same recorder run against a working card on this
> host gives the target, in this order:
>
> ```text
> opendir   /dev/dri
> stat64    /dev/dri/{card1,renderD128}
> open      /dev/dri/renderD128
> open64    /sys/dev/char/226:128/device/vendor
> open64    /sys/dev/char/226:128/device/device
> stat64    /sys/dev/char/226:128/device/drm
> readlink  /sys/dev/char/226:128/device/subsystem -> ../../../../bus/pci
> fopen64   /sys/dev/char/226:128/uevent
> fopen64   /sys/devices/pci0000:00/.../0000:65:00.0/{vendor,device,
>           subsystem_vendor,subsystem_device,uevent}
> ```
>
> The guest answers the first four and stops: `device/vendor`, `device/device`
> and `device/subsystem` are `ENOENT` there, because the node's `device` link
> lands on `/sys/devices/virtual/virtio-gpu` - a directory holding one child
> (`drm/`) and no attributes at all.
>
> **Built, and pinned by a host test that fails on the old tree**: the card now
> hangs off the display-class PCI function, so `device` leads to a directory
> that carries `vendor`, `device`, `subsystem_vendor`, `subsystem_device` and
> `uevent`; `add_pci_attributes` gained the `subsystem` link it never had (which
> is what libdrm resolves *before* it parses anything else, and gives up when it
> is missing); and the parent's `drm/` listing was moved with it. That last part
> had a bug worth recording: the listing's entries climb from the *parent*, one
> level deeper than the node's own, and leaving them at the old depth made them
> dangle - a listing whose entries resolve to nothing, which a reader walking
> `/sys` (udev does, at coldplug) follows into nothing. The test now resolves
> them, not merely lists them.
>
> **The section's first bar is still open, and this is the part not to paper
> over**: `eglinfo` has not been re-run on the GL card with this kernel. Every
> attempt died on the console defect above - a multi-kilobyte line is truncated
> mid-send, at 8 bytes every 60 ms as much as at 16 every 20 - so the run that
> would answer "non-software renderer" has not happened. What *is* measured: the
> tree answers every question the working card's log asks, a host test pins it,
> and the gate is green on a machine with a display-class GPU
> (`pass=140 fail=0`, exit 33).
>
> **And one more machine defect, found by bisection rather than assumed**:
> `udev failed to start` on this machine, and it is **not** this change - the
> same image built with the change stashed fails identically, and the gate never
> sees it because the gate boots an initramfs and not Alpine. It is its own
> named gap, and it is now the reason a *stock* boot reports no udev at all.

> **Update, measured (2026-10-02): the card is found now, and Mesa says where it
> still stops.** The identity chain was built and the acceptance was run - not
> over the console, which cannot be driven (below), but from a script in
> `/etc/local.d` that runs the probes at boot and leaves their output on the
> disk, where the host reads it with `qemu-nbd` and a mount. That technique is
> the instrument; the files were temporary and are not in the tree.
>
> With the chain in place, on `virtio-gpu-gl-pci`:
>
> ```text
> devpath=/sys/devices/pci0000:00/0000:00:04.0
> PCI_ID=1AF4:1050  PCI_SUBSYS_ID=1AF4:1100  PCI_SLOT_NAME=0000:00:04.0
> subsys=../../../bus/pci
> drmlist=card0 renderD128
> ```
>
> - **`kmscube` no longer says `no drm device found!`.** It initialises EGL 1.5,
>   prints its EGL and GL information, and is still running when a 25 s timeout
>   kills it (`rc=143`). The device is found, opened and driven, so that part of
>   Phase E's second bar moved.
> - **The renderer is still `llvmpipe`, and Mesa names the next gap itself**:
>   `MESA-EGL: warning: egl: failed to create dri2 screen`, then
>   `MESA-EGL: warning: DRI2: failed to create screen`, on the GBM platform and
>   on surfaceless. It says the same with `MESA_LOADER_DRIVER_OVERRIDE=virtio_gpu`
>   forced - so the driver *is* reached and its **screen creation** is what
>   fails. That is the item now: not the identity, not the command family, but
>   whatever the virtio_gpu driver's screen creation asks for and does not get.
> - **A bug the first version of the chain had, worth the paragraph**: the card
>   hung off the *first* display-class function, and a q35 machine has the
>   firmware's own VGA (`1234:1111`) before the `virtio-gpu` it was given - same
>   class, so class alone chose the VGA. Mesa read it and said so:
>   `pci id for fd 3: 1234:1111, driver (null)`, the id of a display adapter it
>   has no driver for. The choice is now the function a driver bound to (the VGA
>   has none), pinned by a fixture that puts the VGA first - and **the honest
>   shape is the driver telling sysfs where its own device is rather than sysfs
>   guessing from class and driver**, which is owed.
> - **`DRM_IOCTL_VERSION` now answers the driver's name, `virtio_gpu`**, where it
>   answered `"mpos"`. Measured *not* to be the gate - with the name corrected
>   the renderer does not move - but landed anyway: Linux's `drm_version.name`
>   is `drm_dev->driver->name`, Mesa keys its kmsro table on it (`libgallium`
>   carries `virtio_gpu` beside `kms_swrast`), and a private spelling in a field
>   a caller identifies the driver by is the shape §3.3 forbids. `t-drm` carries
>   the new expectation.
>
> **And the console defect, sharpened by measurement.** It is not length: after
> the *first* command the receiver is dead. `^A 2` - the mux's own switch, which
> narrates `[tty2]` on the wire when it works - produces nothing at all, so the
> bytes never reach the mux; the forwarder is not stuck
> (`poll_schedule_timeout`, its normal select); and the machine is idle, not
> looping (`HLT=1`, `RIP` in kernel space). A machine that cannot be typed at
> after one command cannot be measured through, which is why the boot-time
> instrument above exists.

> **Update, measured against a real machine (2026-10-09): the `uevent` surface now
> says what Linux says, and the DRM nodes carry the word their rules match on.**
> The block above named the next measurement - the guest's udev database entry,
> set beside Linux's - because "nothing in the device model changes until that dump
> is in hand". It is still not in hand: reading it needs a boot of the *desktop*
> rootfs, and this build directory has never held one (no Alpine root, no disk
> image), so the run that would produce it is a full rootfs install plus a GL boot
> rather than a measurement. What *was* in hand is the other half of that
> comparison, and it does not need a guest at all: the accepting host's own card.
>
> Dumped side by side, `/sys/class/drm/*/uevent` and `/run/udev/data/c226:*` on a
> working card say three things this tree did not:
>
> - **Every DRM *node* carries `DEVTYPE=drm_minor`** - `card1` and `renderD128`
>   alike - and a connector directory carries `DEVTYPE=drm_connector`; the class's
>   `card1-DP-1` and the like have no `MAJOR`/`MINOR`/`DEVNAME` at all, because
>   they are not device nodes. This is the word the record already flagged as
>   absent from our node's `uevent`, and it is the one udev's own rules key on:
>   the host's database entry has `ID_PATH=pci-0000:65:00.0`, `ID_PATH_TAG`,
>   `ID_FOR_SEAT=drm-pci-0000_65_00_0` and the tags `seat`, `master-of-seat` and
>   `uaccess` on the **primary card**, `ID_PATH`/`ID_PATH_TAG` and no groups at
>   all on the render node, and a `by-path` symlink beside the node. Only the
>   primary gets a seat, which is worth knowing before wiring anything to the
>   render node.
> - **The `uevent` *file* is not the netlink message.** `ACTION`, `DEVPATH` and
>   `SUBSYSTEM` are the message's prologue and appear in no `uevent` file on the
>   machine: the card's is four lines (`MAJOR`, `MINOR`, `DEVNAME`,
>   `DEVTYPE`), a PCI function's is its six `DRIVER`/`PCI_*` keys, an input node's
>   is `MAJOR`/`MINOR`/`DEVNAME` with no `DEVTYPE` at all. Ours printed exactly the
>   three words Linux keeps for the wire, and dropped `Event::extra` - so
>   `DEVTYPE` could not have appeared in it however the node were built.
> - **A device with no node announces no node number.** Our message carried
>   `MAJOR=0 MINOR=0` for a PCI function, which is not a missing answer but an
>   answer: it is the `DEVNAME` mistake, in the other two keys.
>
> Built: the file is now the device number plus the subsystem's own keys (the
> extras the message already had), the DRM nodes carry `DEVTYPE=drm_minor`, and
> the block nodes carry `DEVTYPE=disk`/`partition` - which this builder already
> knew as `entry.whole`, and which the host's block nodes all have, beside a
> `DISKSEQ` this card has no source for and so does not invent. Pinned by three
> host tests, one per bullet, the first asserting the card's file *key for key*
> rather than by substring.
>
> **What this does not claim.** Whether it is enough for Mesa is *not* measured:
> the gate boots an initramfs, so what it proves is that nothing moved, and the
> `eglinfo` run is still the bar this section has been unable to clear. What is
> now true is narrower and worth having: the inputs the working card's udev rules
> match on are present, where before the card was a DRM node that no seat rule
> could match at all.

> **Update, measured in the guest (2026-10-09, the same day): the first bar is
> still not cleared, and the run that would not clear it also says why.** The
> GL-card acceptance this section has been unable to take has now been taken -
> desktop rootfs, `virtio-gpu-gl-pci`, `-display egl-headless,gl=on` (which QEMU
> accepts on this host: measured, by it running), and a boot-time hook streaming
> its findings out `ttyS0`. What it says:
>
> - **The renderer is still `llvmpipe`, and Mesa names its own fallback**:
>   `EGL driver name: kms_swrast`, with `MESA-EGL: warning: egl: failed to create
>   dri2 screen` and `DRI2: failed to create screen` above it on both the
>   surfaceless and the GBM platform. So `is_software()` is true, niri still
>   cannot run here, and the section's first bar is *unmet* rather than
>   unverified - which is the difference this run was for.
> - **The chain the earlier sessions built is right, seen from inside**: both
>   nodes carry `DEVTYPE=drm_minor` in their `uevent` files (the change above,
>   confirmed in the guest rather than by a host test), the card's `device` link
>   reaches `/sys/devices/pci0000:00/0000:00:04.0`, and that directory carries
>   `vendor`, `device`, `subsystem_vendor`, `subsystem_device`, `subsystem`,
>   `uevent` and a `MODALIAS` reading `pci:v00001AF4d00001050...` - the PCI
>   identity a loader asks for, answered.
> - **And two things are still not right, which is the part worth having.** First,
>   **udev never started**: the boot runlevel brings up syslog, crond, dbus and
>   seatd, and no udev, and udev's database has *no entry at all* for `c226:0` or
>   `c226:128` - `cat /run/udev/data/...` is silent. That is the layer libdrm's
>   device information comes from, and on this boot it does not exist; the earlier
>   note that "a *stock* boot reports no udev at all" now has the dump beside it.
>   Second, **the node says it is virtual**: `udevadm info -q all` reports
>   `DEVPATH=/devices/virtual/drm/card0`, where a working card's devpath runs
>   through its PCI function. The `device` *link* is right and the node's own
>   *position* is not - and udev's path rules walk the devpath rather than the
>   link, so no `ID_PATH`, `ID_FOR_SEAT` or seat tag can be produced however
>   correct the link is. That is the "device model rather than the command queue"
>   direction this section predicted, now with the one field to change named.
>
> **The next step is therefore specific**, and still two parts: give the DRM node
> its home *under* the device it belongs to, so `DEVPATH` is the bus path, and
> make this image actually start udev. Then re-run this probe - whose technique is
> worth keeping, because it cost four boots to find: `cargo xtask all` builds the
> desktop image (`build/mpos-uefi-x86_64.img`, which name is why the first search
> for it came up empty), a temporary `/etc/local.d/zz-probe.start` streaming to
> `tee /root/probe.txt /dev/ttyS0` is the instrument, `qemu.gpu` and
> `qemu.display` are the two keys that make the card GL and headless, and
> `cargo xtask run --mode mirror` is the mode - because a `gui` boot makes `tty0`
> the *only* console and leaves the wire quiet, so the first probe was painted
> where no host could read it.
>
> **And one defect found on the way, named rather than fixed**: the first version
> of that hook wrote through the 9p share, and the guest wedged with QEMU
> answering `qemu-system-x86_64: Failed to decode VirtFS request type 114`. The
> request is `Tcreate` in this client's own `9P2000.u` numbering, so the dialect is
> agreed and the *body* is what the server cannot parse - a guest writing through
> this kernel's 9p client does not survive, and a boot script that ends with such a
> write never returns.
>
> **Fixed, and the fix is one field.** `Tcreate` in this dialect ends with
> `extension[s]`, which the *server* unmarshals - so a body that stops at `mode` is
> not a message the server decodes and refuses, it is one it cannot decode **at
> all**, and an undecodable request is answered with silence. `WSTAT`, a few lines
> above it in the same file, had sent the same empty string all along; the create
> path was the one that did not, which is why nothing else on it failed.
>
> The counterfactual is measured rather than argued, and it is the part worth
> keeping: with the field added, the host's complaint moves from `114` to **`126`**.
> `Tcreate` is decoded now, and `Twstat` is the *next* request that test reached -
> so the same path carries a second undecodable body, in a message whose `.u`
> layout reads correctly line by line. That one is named as the next item rather
> than guessed at, and the guest test that found both is deliberately **not**
> landed with the fix: a caller waiting on an answer that never comes *hangs*, and a
> gate that times out is worse than one that reports. The pin that can land is a
> host test on the encoded bytes, which is what landed.

> **Update, landed: the two dumb-buffer divergences are closed lazily.** The table
> below measured three answers this card gave that Linux's does not, and two of them
> had one fix: `RESOURCE_INFO`'s `res_handle` was 0 for a plain dumb buffer where
> Linux names a resource, and `TRANSFER_TO_HOST` on one was `EINVAL` where Linux
> completes the copy. The reason the fix was deferred is in `crates/gpu/src/
> virtgpu.rs`'s header - making `CREATE_DUMB` create the device resource, as Linux's
> `virtio_gpu_mode_dumb_create` does, "would make every dumb buffer eagerly backed and
> add a device round trip to a path the console, weston and the fbdev node all
> allocate through". So the resource is made **lazily** instead, on the first request
> that addresses the handle as one (`drivers/drm.rs`'s `back_dumb_with_a_resource`):
> `RESOURCE_INFO` and `TRANSFER_TO_HOST` answer as Linux's do, and a caller that never
> asks pays neither the eager backing nor the round trip. That is a difference in this
> implementation and not in the ABI - the id is opaque and no request reports whether
> a resource exists without asking about it - and the pages materialised are the ones
> the scanout has been reading, so the transfer copies the pixels the caller drew.
> Pinned by `t-drm`, which now asserts a dumb buffer's `RESOURCE_INFO` is non-zero,
> that asking twice names the same resource, that the transfer completes, and that a
> handle this card never made is still `ENOENT`. The third divergence - a transfer
> whose rectangle does not fit the backing the device was given is refused where Linux
> would read past it - stays, and is a refusal rather than a different answer.

#### Measured: what Linux's card answers, request by request

The family is written from an observation rather than from the UAPI header,
because the part worth knowing is not in the header at all: **which requests a
card with no 3D refuses, and with which errno.** The instrument and the full
table lived in `user/staging/virtgpu-probe/` - that scratch tree is deleted, so
what remains of the instrument is this paragraph and the table below: Alpine's
netboot `virt` kernel in
a twenty-line initramfs, booted on `virtio-gpu-pci` and then on
`virtio-gpu-gl-pci` + `-display egl-headless,gl=on`. (`virt` and not `lts` for a
measured reason: the `virt` netboot initramfs already carries `virtio-gpu.ko`,
`drm.ko`, `drm_kms_helper.ko` and a `modules.dep` whose closure covers them, so
the 218 MB `modloop-lts` is not needed.) Linux 6.12.110-0-virt, QEMU 11.1.1.

Four things decide the shape, and each is a way a plausible design is wrong:

- **Nothing in the family is `ENOTTY`.** `virtio_gpu_ioctls[]` is registered
  unconditionally, so every request is *answered* even on a card with no 3D -
  and they are answered differently. On `virtio-gpu-pci`: `GETPARAM(1)`
  (3D_FEATURES) is `0`; `GET_CAPS`, `EXECBUFFER` and `TRANSFER_FROM_HOST` are
  `ENOSYS`; `CONTEXT_INIT`, `RESOURCE_CREATE_BLOB` and a 3D `RESOURCE_CREATE`
  are `EINVAL`; while `TRANSFER_TO_HOST`, `WAIT` and `MAP` **succeed**. One
  errno for the whole family would send a caller down a path it cannot recover
  from, which is §4's wrong-shape failure in its plainest form.
- **`CONTEXT_INIT` answers `EEXIST` on a virgl card**, because the driver
  creates a context *implicitly* on first use, so an explicit request arrives
  second. `GETPARAM(7)` reports the capset mask `6` (VIRGL and VIRGL2), and the
  device announces two cap sets: id 1 max-version 1 size 308, id 2 max-version
  2 size 1408.
- **`RESOURCE_CREATE`'s `target` is the switch.** Without 3D only `2` is
  accepted, with `depth`, `nr_samples`, `last_level` and `array_size` each
  capped at 1 (`EINVAL` otherwise); `4` is `EINVAL` there and succeeds with
  virgl.
- **`RESOURCE_INFO` answers `size = 4096`** for a 64x64 B8G8R8A8 resource
  created with `size = 0` - the driver's floor is a page, not `w * h * 4`.

What the instrument does **not** do is capture *Mesa's* own sequence: that wants
a full Alpine userland with `virtio_gpu_dri.so` and a tracer, not the twenty-line
initramfs, so "which request the winsys makes in which order" is still a source
reading rather than an observation here. The directory's README says so, so it
cannot be mistaken for measured.

#### The two decisions the kernel work starts from

With the measurement in hand the kernel work has two forks already settled, and
both are written down because each rejects an option that looks cheaper.

**The driver becomes this kernel's, not the crate's.** `DRM_VIRTGPU_*` is
carried by the virtio-gpu *control queue*, and that queue lives inside
`virtio_drivers::device::gpu::VirtIOGpu` - whose command set stops at `GET_EDID`,
which negotiates no `VIRGL` feature, and which exposes no accessor for the queue.
So the family cannot be added from outside the crate. The two ways in are (a)
vendor `virtio-drivers` 0.13.0 into `vendor/` with a `[patch.crates-io]`, keeping
the 2D path bit-identical, or (b) own the GPU driver in
`src/drivers/virtio/gpu_ctrl.rs` on the crate's *public*
`VirtQueue`/`Hal`/`Transport`, keeping the crate for every other device. **(b) is
the choice**, and the reason is measured rather than aesthetic: the kernel calls
exactly **four** things of that crate's GPU device - `new`, `resolution()`,
`change_resolution()` and `flush()` - and uses neither its EDID parsing (413
lines the DRM layer replaces with its own synthesized blob) nor its virtio cursor
queue (the DRM cursor is a real second plane, `drm_cursor.rs`). Vendoring ~13,000
lines to add ~400 would make every future crate bump a merge, while (b) puts the
new ABI facts in a host-testable module, which is where §4.6 wants them. What
(b) puts at risk is a working, pinned 2D path - and the pins (`t-fbdev`, `t-drm`,
the boot's own display probe) are what guard it.

**(b) has landed**, as the refactor §7's rule wants landed first: the same
commands in the same order, so the machine boots exactly as it did and the pins
above are the evidence rather than an assertion. `src/drivers/virtio/gpu_ctrl.rs`
owns the transport and the control queue; `crates/gpu/src/abi.rs` holds the wire
vocabulary and is host-compiled, with eight tests pinning the command numbers
against `<linux/virtio_gpu.h>`'s literals, every struct size, the header's field
offsets and the feature word. Three things narrowed deliberately rather than
carried over, each because the crate accepted something it never used: `EDID` is
no longer negotiated (the 413-line parser behind it was never called), the
cursor queue is no longer configured (nothing sends cursor commands - the DRM
cursor is a plane), and the feature word is now `WANTED_FEATURES` rather than
"everything the crate listed". The gate after it: `=== SUMMARY pass=137 fail=0
(137 built)`, QEMU exit 33 - the same line the tree printed before the change,
which is what a behaviour-preserving refactor owes.

What that leaves for the 3D work is additive: the commands, and the bits that
gate them.

**A 3D submission reaches the device through the render task.** The render task
takes the device out of `DEVICE` at its start and is its sole owner; that is what
makes `flush` single-caller, as `video/render.rs`'s own header says. A
compositor's `EXECBUFFER` runs on another task and so cannot touch it. The
pattern to reuse already exists and is the same shape: `request_flush_blocking`
is a request counter the task polls plus a parked-waiter list, and the 3D path is
that handshake generalized into a mailbox. The rejected alternative - handing the
device to the ioctl path under a shared lock - would make `flush` multi-caller
and put a control-queue round trip on the synchronous syscall path while the task
may be mid-flush.

**And the family cannot be half-served**, which is why this section is a plan and
not a landed change. The measurement makes it explicit: Linux's no-3D card
*succeeds* at `RESOURCE_CREATE` (target 2), `MAP`, `WAIT` and `TRANSFER_TO_HOST`,
and answers `ENOENT` only for handles it genuinely does not have. This card has
no device resources at all, so serving the refusals alone would hand `ENOENT`
back for handles a Linux card accepts and refuse a `RESOURCE_CREATE` Linux
completes - a *nearly right* family, which §4 says is worse than an absent one.
The family therefore lands whole, on top of the control queue, or it does not
land.

Two smaller blockers used to sit behind it, and **the first is no longer one:
threads are done** (`clone(CLONE_THREAD)`, §6.4 - a task on the caller's memory
and descriptors, with `CLONE_CHILD_CLEARTID` and a real futex wake for
`pthread_join`). That matters here precisely because a real compositor spawns
them: `tracy_client`'s profiler thread, `async-io` under the D-Bus feature, and
Mesa's own worker pools (`LP_NUM_THREADS`; one CPU makes llvmpipe's default
single-threaded, but the path exists, and Vulkan ICDs use it unconditionally).
**Explicit sync is the one that remains**: Smithay will
not expose `wp_linux_drm_syncobj_v1` at all unless `DRM_IOCTL_SYNCOBJ_EVENTFD`
answers, and its DRM plane config writes `IN_FENCE_FD` when a fence is present -
a property this card accepts and then ignores, with no `OUT_FENCE_PTR` beside it.
A compositor that never gets the protocol will not pass a fence, so nothing is
*wrong* today; it does mean a client's buffer is read with no synchronisation
primitive at all, which is the implicit-fence boundary `src/vfs/dmabuf.rs`
already names as v1's.

What niri does **not** require is worth as much as what it does, because each one
is work this plan does not have to do: no `EDID` blob (`make`/`model`/`serial`
become "Unknown", and the physical size is `unwrap_or((0, 0))`), no `non-desktop`,
`max bpc`, `panel orientation`, `vrr_capable` or `VRR_ENABLED` (each looked up by
name and defaulted, with a `debug!` at most), no gamma (`GAMMA_LUT` is tried,
then the legacy `MODE_SETGAMMA`, then given up on), and no DRM lease (the global
is created and no-ops without it). What it *does* need is for the properties it
finds by name to exist under those names - and the half of `GETPROPERTY` that
reports the name is what such an interface depends on and cannot fake. This card
answers the names it needs: `CRTC_ID`, `ACTIVE`, `MODE_ID`, `FB_ID`, `type`,
`SRC_*`/`CRTC_*`, `pixel blend mode`, `IN_FENCE_FD`, `DPMS`.

#### The renderer families, and what each asks of the kernel

- **llvmpipe** (software GL - the driver behind today's weston). The JIT needs
  anonymous memory made executable: `MAP_PRIVATE|MAP_ANON` and then `mprotect`
  `RW`→`RX` or straight `RWX`, which `mmap`/`mprotect` already allow. It wants
  threads for `LP_NUM_THREADS`, a writable `$XDG_CACHE_HOME/mesa_shader_cache`,
  and `madvise(MADV_DONTNEED)` to give its scratch back - which is real now
  (§5.2), so the scratch it releases is memory the machine gets back rather than
  a mapping that only grows.
- **lavapipe** (software Vulkan) is the same stack one layer up, plus the Vulkan
  loader and an ICD manifest: userspace work that puts `vulkaninfo`-class probing
  and a Vulkan-based renderer within reach on a machine with no GPU 3D.
- **virgl and venus** (virtio-gpu 3D, and Vulkan over it) are `DRM_VIRTGPU_*`
  again. This is the only path that makes `is_software()` false, so it is on
  niri's critical path - and on lavapipe's performance path rather than its
  correctness one. It is also the only item here that needs the GPU's own
  command stream rather than the card's bookkeeping.
- **pixman** (software 2D) needs a buffer and a mapping and nothing else, which
  is the whole reason the wlroots route above is the cheap one.

#### The gap, as a list

Devices and ioctls, roughly in the order the compositors reach for them:
`MODE_GETFB2` ✅; `CRTC_GET_SEQUENCE`/`CRTC_QUEUE_SEQUENCE` ✅ (refused, with the
reason); `MODE_CURSOR`/`MODE_CURSOR2` and `MODE_GETGAMMA`/`MODE_SETGAMMA` (the
legacy pair niri falls back to) - both ✅, the gamma pair refused with the reason
and the cursor pair driving a real second plane; the
`SYNCOBJ_*` family (`CREATE`, `DESTROY`, `HANDLE_TO_FD`, `FD_TO_HANDLE`, `WAIT`,
`SIGNAL`, `RESET`, `QUERY`, `TRANSFER`, `TIMELINE_WAIT`, `TIMELINE_SIGNAL`,
`EVENTFD`) with `DRM_CAP_SYNCOBJ` and `DRM_CAP_SYNCOBJ_TIMELINE`; and
`DRM_VIRTGPU_*`.

**Four of those requests are answered now, and three of the four answers are
refusals - deliberately.** `MODE_GETFB2` (0xce) is a real implementation:
`struct drm_mode_fb_cmd2` goes in as an `fb_id` and comes back carrying the
geometry, the fourcc, the modifier flag and the four plane arrays, which is the
one thing libdrm's `drmModeGetFB2` exists for that `GETFB` cannot say. Two
details there are the same lesson this section already records twice. First, a
legacy `ADDFB` names its layout as bits per pixel plus depth because its struct
predates fourcc codes, so `GETFB2` on such a framebuffer reports a format the
card *derived*; `legacy_fb_format` derives it exactly the way
`drm_mode_legacy_fb_format` does for the two depths this card can scan out (24 ->
`XRGB8888`, 32 -> `ARGB8888`), which are the two `ADDFB2` already maps, so the
two doors report the same fourcc for the same pixels rather than two dialects of
one fact. Second, the three planes this card does not have are written as
*zeros*, not skipped: libdrm reads `handles`/`pitches`/`offsets`/`modifier` as
four-element arrays whose meaningful length is "how many are non-zero", so a
kernel that left them alone would describe a four-plane buffer over addresses the
caller never provided. `t-drm` pins the round trip, both spellings, and the zeroed
planes.

`MODE_GETGAMMA`/`MODE_SETGAMMA` (0xa4/0xa5) are refused `EINVAL`, and that is the
same decision as the `GAMMA_LUT`/`GAMMA_LUT_SIZE` absence above rather than a
separate one: there is no colour ramp to read or write. A caller is told the shape
before it asks, because `GETCRTC` now writes `gamma_size` 0 - it wrote nothing
there at all before, which left a `malloc`ed struct's garbage in a field libdrm
reads, the identical failure the mode-name comment in `write_mode` describes.
`EINVAL` is Linux's answer for a CRTC whose `gamma_size` is zero. **It is the one
number in this file taken from Linux's source rather than measured on a card, and
it is recorded as such:** no machine here has a CRTC without a gamma table to
measure - the amdgpu CRTC next door reports `GAMMA_LUT_SIZE` 4096 - and in the
3.7 tree `drm_mode_setgamma` answers `-EINVAL` to a `gamma_size` the CRTC cannot
hold and `-ENOSYS` only to a *missing callback*, a distinction a CRTC with no
table never reaches. A refusal rather than an accepted no-op, because `OK` from
`MODE_SETGAMMA` is a compositor believing it applied a colour transformation no
pixel will ever show.

`CRTC_GET_SEQUENCE`/`CRTC_QUEUE_SEQUENCE` (0x3b/0x3c) are refused `ENOTTY`, which
is §7.1's recorded answer for the other vblank door - `WAIT_VBLANK` and its
sequence facility - and the same argument decides both: both requests are about a
*clock*, and this card's only boundary is a frame it presented.
`drivers::video::render::landings` states the constraint in its own comment,
"Calling it a vblank counter would be a lie the ABI cannot tell", and `st.seq`
counts *commits* rather than periodic boundaries, so there is no truthful number
to put in the reply. Naming the two in the dispatch `match` is what makes the
answer this card's rather than the catch-all's; two spellings of "I cannot tell
you about vblanks" that disagreed would be the private dialect `AGENTS.md` §3.3
forbids.

All four also gained the argument check that `arg_shape` exists to perform, and
that is the only *behaviour* that changes for the two refused pairs: Linux's ioctl
layer copies every DRM struct in before a handler can refuse it, so a caller whose
pointer is not its own memory now hears `EFAULT` where before these answered
`ENOTTY` without ever looking at the struct. `t-drm-args` pins that per request,
beside the errnos.

**One sentence earlier in this section is now known to be wrong.** It says
`DRM_CLIENT_CAP_CURSOR_PLANE_HOTSPOT` is "the one thing that *is* missing without
a hardware reason". Measured with `modetest -p` on the same amdgpu card: each
CRTC has four planes, the cursor planes report `formats: AR24` and `gamma size 0`,
and their **only** properties are `type`, `IN_FORMATS` and `IN_FORMATS_ASYNC` -
there is no `HOTSPOT_X` and no `HOTSPOT_Y` anywhere in the machine. So a real card
with four real cursor planes refuses that cap's premise too, which makes it a
driver opt-in rather than the compositor-facing family the sentence implied - the
same finding, and the same correction, as `FB_DAMAGE_CLIPS` and `OUT_FENCE_PTR`
further down that table.

**The cursor is a plane, and it drives a host pointer.** The card has a second
plane whose `type` is Cursor, listed by `GETPLANERESOURCES` and described by
`GETPLANE`; the `plane_id` a `GETPLANE` carries finally selects *which* plane
answers, where it used to be ignored entirely and every question was answered with
the primary plane - a bug on its own, and a blocker for a second plane, since a
compositor finds its cursor plane by asking about each id and reading `type` back.
`MODE_CURSOR` and `MODE_CURSOR2` are the legacy door to the same plane; they are in
the `PRESENTATION` list with the other requests that put pixels on the screen,
because a pointer that keeps moving after the master loses its console is pixels.

**`DRM_CLIENT_CAP_CURSOR_PLANE_HOTSPOT` is now accepted, and the earlier refusal was
measured against the wrong card.** An older paragraph here kept the cap refused on the
strength of `modetest -p` reporting `type`, `IN_FORMATS` and `IN_FORMATS_ASYNC` as the
only properties on a real **amdgpu**'s cursor planes - no `HOTSPOT_X`/`HOTSPOT_Y`
anywhere. That measurement is correct for amdgpu and was the wrong instrument for this
device: virtio-gpu is one of the *virtualized* drivers the cap exists for, and Linux's
own virtio-gpu publishes `HOTSPOT_X`/`HOTSPOT_Y` on its cursor plane behind exactly
this cap. A weston boot made the consequence concrete: with the cap refused but the
cursor plane still enumerated, weston reported `cursor planes: yes`, bound the plane,
and got nothing on the window - the host renders a virtualized cursor only when the
guest hands it a hotspot-correct image, and a guest that never took the cap could not.
The cap is therefore recorded per open-file like `DRM_CLIENT_CAP_ATOMIC`, the two
hotspot properties are published on the cursor plane gated to a client that set it, and
the pointer point is carried through to the host (`Job::SetCursor`), which draws it.
The coordinate convention moved with the path: the kernel subtracts the hotspot from
the position before telling the device where the image's top-left goes, so accepting
the cap does not shift the pointer.

**The composition is the one thing here that is arithmetic, so it is the one thing
in its own host-tested module - and it is now the *fallback*, not the primary path.**
`crates/gpu/src/cursor.rs` holds the software blend - `ARGB8888` over `BGRA`,
premultiplied, hotspot-pinned, clipped at all four edges in one intersection computed
up front - with ten `cargo test` cases beside it, following `drm_blob.rs` and
`evdev.rs`. On a device with no cursor queue the driver calls it at the end of every
`copy_to_scanout`, which is what makes the two orderings come out right without either
side knowing about the other: a compositor's flip lands *under* the pointer rather than
erasing it, and a `MODE_CURSOR` move re-copies and re-blends, so the pointer moves
without the compositor redrawing anything. On a device that *has* a cursor queue the
host draws the pointer instead, so `paint_cursor` is skipped (`host_cursor_live` gates
the one call site) and a move costs one small cursor-queue command rather than a
full-frame gather and flush. The `ARGB8888` in that sentence is the format the fourcc
correction above had to land first.


**The cursor queue is used whenever the device has one; the blend is only for a card without it — and the measurement that settled it is the GL card's.** `host_cursor_live` was briefly narrowed to require `DRM_CLIENT_CAP_CURSOR_PLANE_HOTSPOT` on the reasoning that a client which cannot name its hotspot has no honest placement for its image. That was wrong, and the GL card showed why: with the predicate narrowed, weston posted **no** `UPDATE_CURSOR` at all and the pointer vanished completely, where before it at least appeared. The hotspot is a *placement* question — the kernel sends position minus hotspot, which is the identity when no hotspot was set — not a reason to abandon the queue. The predicate is `card().cursor_q` again - one accessor, `host_cursor_live`, read from both the locked and the unlocked call sites.

**What the queue path was then measured to carry, and where the pointer actually goes missing.** With the predicate restored, on `virtio-gpu-gl-pci` (`virgl=1 context_init=1 cursorq=1`), weston binds its cursor plane through an atomic commit (`mpos-dbg: show_cursor want=show 64x64 at 639,399`) and the kernel posts it — but the image in the guest's own pages is **empty**: `cursor show 64x64 entries=4 guest nonzero=0` for every show, and QEMU re-sends a 64x64 all-transparent cursor over VNC (`CursorWithAlpha`, −239). The control that clears the card and the kernel of blame is a client of this repository's own (`cursorprobe.c`): it fills a 64x64 ARGB buffer itself, calls `MODE_CURSOR`, and the same accounting reads `guest nonzero=2048 rows=[1024,1024,0,…] cols=[0,0,512,512,512,512,0,0]` — a 32×32 block at (16,16), exactly what it drew — reaching the host as 1024 non-transparent pixels. So the device, the resource backing, the transfer, the cursor queue and the read-back are all sound on the GL card, and **what is empty is weston's own cursor drawing**.

**The theme is not a switch between hardware and software cursors — it selects the
*artwork*, and weston's fallback artwork is a 2×2 white square.** Both halves measured on
`virtio-gpu-gl-pci`, no theme versus a named one, with the cursor plane bound through
atomic in both cases:

| `cursor-theme` | what reaches the guest's cursor pages | what the host gets |
|---|---|---|
| `breeze_cursors` named | every show: **0** non-zero bytes | an all-transparent 64x64 cursor (VNC `CursorWithAlpha`, −239) |
| absent | every show: **17** bytes, at image offsets `[0..8, 256..259, 263..267]`, all `0xFF` | a 64x64 cursor whose only non-transparent pixels are a 2x2 white block at (0,0) |

17 bytes is not a drawn arrow — it is two 8-byte runs on the image's first two rows,
i.e. a 2x2 opaque white square at the image's top-left corner, which is exactly weston's
built-in fallback when no theme resolves. That is the "small cursor" visible with no
theme named, and it is drawn at the pointer position because the hotspot is (0,0): the
pointer *is* the square's corner. With `breeze_cursors` named the buffer is **empty**
instead, so nothing is visible at all.

**Re-posting `UPDATE_CURSOR` on a move was tried and measured *not* to work, so the move
path posts `MOVE_CURSOR` again — and what settled it is a probe that needs no compositor.**
The move path did post `MOVE_CURSOR` alone, and the theory was that a hardware-cursor
plane scans its buffer live, so a compositor whose fill lands *between* posts would keep
repositioning an empty image (weston's first bind does come before its first repaint).
The re-post was made, then tested by `docs/notes/probes/curprobe.c` — one process that owns
the card, fills a 64x64 dumb buffer itself and walks four phases, read back through
VNC's `CursorWithAlpha` pseudo-encoding:

| phase | what the guest did | the host's pointer bitmap afterwards |
|---|---|---|
| P1 | fill opaque red, bind (`CURSOR_BO\|MOVE`) | 64x64, `R=FF` everywhere — **red** |
| P2 | fill a green 32x32 quadrant, `MOVE` only | still **red** |
| P3 | fill opaque blue, re-bind the *same* framebuffer | still **red** |
| P4 | bind a *second* framebuffer over the same blue buffer | **blue** |

So the image refreshes only when a transfer does. QEMU's `update_cursor` copies the
resource's *host-side* image — `virtio_gpu_update_cursor_data` is
`memcpy(s->current_cursor->data, pixman_image_get_data(res->image), 4096 * 4)`, no
format conversion and no per-pixel work — and only `TRANSFER_TO_HOST_2D` refills that
image. An `UPDATE_CURSOR` without a transfer re-sends what the last transfer left,
which is a bare move in a more expensive costume. Linux gates both the transfer and the
update on `fb != old_fb` and sends `MOVE_CURSOR` otherwise (`virtio_gpu_cursor_plane_update`),
so `MOVE_CURSOR` is what this driver sends. P1 is also the control that clears the card:
a filled buffer's colour reaches the host intact on both `virtio-gpu-pci` and
`virtio-gpu-gl-pci` (the alpha lane reads zero at the VNC client, which is that
client's own pixel format carrying no alpha, not the image).

**Where the pointer is actually lost: weston's cursor image is empty before it
reaches the card.** Kernel accounting over a whole weston session with pointer
moves (`wcur.py`): weston makes exactly two 64x64 buffers, and they
are the only buffers in the session that arrive through `CREATE_DUMB` rather
than `VIRTGPU_RESOURCE_CREATE` — Mesa's `gbm_dri_bo_create` falls back to a dumb
buffer for anything asked with `GBM_BO_USE_WRITE`. Both are `ADDFB2`'d (fb 100,
fb 101) and bound *alternately*, so every pointer move takes the fresh path —
create, attach, transfer, update — and every one of those transfers reads
`nz=0`. The shim that logs the **caller's own source buffer** at
`gbm_bo_write` names the reason: `@@@PRE h3
buf=00000000000000000000000000000000` — weston writes 16384 *zero* bytes, and
the write honestly copies them. The read-back through a fresh `MAP_DUMB`
agrees, and the shim's own write through a second, writable mapping of the same
buffer lands (`own_write_landed=64/64`), so the buffer is reachable and nothing
is lost in flight.

Four controls clear everything downstream of that, each measured:

| control | result |
|---|---|
| a weston-free probe binding a magenta 32x32 block (`clientcursor.c`) | `cursor show … nz=3072` kernel-side; the host's pointer bitmap carries it |
| a `PROT_WRITE`-only mapping written and read **cross-process** (`curprobe.c` P8/P9) | `nz=16384`, the first byte round-trips — write-only maps, which is what weston asks for (measured `prot=0x2`), alias the same frames as a reader's `MAP_DUMB` |
| the same image bound on handle 2, 3 and 4 | each colour reaches the host — the slot is not it |
| `gbm_bo_write` from a plain process, handle 1 and handle 2 (`gbmprobe.c`) | the magenta block lands (`nz=3072 magenta=1024`) |

`gbm_bo_write` also fires only **sometimes**: weston writes the image when the
sprite changes, so a session in which desktop-shell never comes up shows no
write at all. The empty image is therefore upstream of this kernel — no client
has ever created a pointer surface with a sprite, and weston keeps committing
an all-zero buffer.

**The shell's own blocker was the epoll report, and fixing it completes the
startup (§1.1).** The 120-second stall that made desktop-shell look absent was
`vfs::epoll::report` ORing `EPOLLRDNORM` into every readable report: the shell
registers its timerfd for `EPOLLIN` alone, printed `unexpected timerfd events
41`, never read the timer, and never finished. With `revents & interest` in
place, the same boot sequence the earlier sessions used (weston 16, DRM
backend, `--renderer=gl`, a 1280x800 `Virtual-1`) now shows the whole chain:
the shell reads the registry, binds `xdg_wm_base`/`wl_seat`/`wl_shm`/
`zwp_linux_dmabuf_v1`, commits its panel (`wl_surface#19` damage `0,0,1280,32`
repeatedly), and drives the pointer (`wl_pointer#29.set_cursor(5,
wl_surface#26, 5, 5)` over more than two minutes of motion, with `enter`/
`leave` between its surfaces). The old `unexpected timerfd events 41` line is
gone from the log. So desktop-shell completes, and the one thing still missing
is its cursor *image* — the empty-buffer measurement above, which is upstream
(Mesa's virtio-gpu GBM allocation).

**The instrument chain that isolated it, each link measured on the same boot:** a control
client filling its own 64x64 buffer reaches the host as 1024 opaque pixels (card, queue,
transfer, VNC read-back all sound); `gbm_bo_write` from a plain process lands in the
kernel's pages (`nz=2048`) and reaches the host (`GBM` sound); the whole wl_shm chain —
memfd, fd pass over a unix socket, second process's `MAP_SHARED` mapping, both directions
of visibility — answers `SHM-CHAIN OK`; and 400 half-second samples of weston's own cursor
buffers across a session with pointer moves read `nz=0` every time — so the fill never
reached the bound backing, whatever weston's own `gbm_bo_write` did.

**The exit-path park — the flaky hang found and fixed.** A guest probe that exits with
the cursor plane bound hung in its own exit, forever: the probe's output file completed
(including the fork repro's last line), but the marker after the process exited never
came, on three consecutive runs. Split with bounded probes at both ends of the job: the
exiting task printed `hide: posting SetCursor 0`, the render task printed `job picked up`
and `device done rc=Ok` - and the caller's `done` wake never arrived. The mechanism: the
exit path marks the task `.exited` **first** (child_exit's first line) and releases the
address space after it - so the DRM file release runs while the task is already dead to
the scheduler. `render::job` parked the dying task in `block_until`, the completion wake
landed on a task the scheduler has stopped running ("a task with `exited` set is never
scheduled again" - the same rule this file's `release_exited` comment states), and the
process hung in exit; the parent's `wait` never returned. Fixed in `render::job`: a task
the scheduler has stopped running posts its device command fire-and-forget (queued in
order, the render task woken, the result dropped) instead of parking - safe because none
of the exit path's teardown commands reads the buffer backing they are about to release
(the hide is `id=0`, which loads no image; the unrefs and detaches are bookkeeping).
Measured: the same probe now exits cleanly, its parent's `wait` returns, and the whole
diagnostic sequence completes.

**Fork is innocent, measured with its own repro.** The suspicion that fork's copy-on-write
diverted the compositor's post-fork writes to a private copy died on a direct test: a
guest probe (`gbmprobe.c`) maps and touches its cursor buffer **before** a
fork, the parent writes a second pattern through the same GBM BO **after** it, and the
child — a fresh \`MAP_DUMB\` read of the same handle — reports the parent's post-fork
pattern (\`child sees first8: bb 00 00 ff\`). Post-fork GBM writes land. The divergence is
specific to what weston's process does around its write, not to fork itself. (Also
measured en route: a \`MODE_CURSOR\` from a non-master is refused \`EACCES\` — the
presentation gate working as designed.)

**And weston's own write was watched directly, which is where the trail ends.** An
`LD_PRELOAD` shim interposing `gbm_bo_write` (resolving the real one through an explicit
`dlopen("libgbm.so.1")` — musl's `RTLD_NEXT` failed, measured) caught weston calling it
**once, `rc=0`, `count=16384`** — the full 64x64 image, successfully written. Yet the
buffer the plane binds reads zeros, and neither the `gbm_bo_create`/`gbm_bo_create_with_modifiers`
nor the `gbm_bo_get_handle`/`gbm_bo_get_handle_for_plane` entry points fired during the
session — the cursor BOs come through a creation path none of the interposed symbols
name. So weston writes 16 KiB of cursor image into an object that is *not* the backing of
the framebuffer the plane binds, on this Mesa/weston stack; the card, the ABI, the dumb
buffer, the map, the write-through, GBM's own write path and the wl_shm chain are all
cleared by controls. The next step is inside Mesa's virtio-gpu GBM allocation for cursor
BOs (which allocation the write lands in, and which one `ADDFB2` binds), and it is
upstream of this repository.

**One flaky hang met on the way, and its cause is the epoll bug above:** in one run of
several, weston stopped after `launching weston-desktop-shell` — no repaint, no cursor
binds — while the kernel and the watchers kept running; the next boot was clean. That is
the timerfd report the shell refuses (`unexpected timerfd events 41`, §1.1), and it was
intermittent because whether the shell's first timer expiry arrived before its next
`poll` depended on scheduling. With `revents & interest` in place the stall is gone and
the shell's panel and `set_cursor` traffic are continuous; the resource-creation flood
that precedes it (dozens of `target 0, 8x1` virgl objects) is not implicated.

**The plane and renderer paths, and the one thing that really switches them.** weston's
DRM backend uses the **cursor plane** when it has a `gbm_cursor_fb` to hand `ADDFB2`, and
the **renderer** otherwise (logging `cursor buffers unavailable, using gl cursors`).
Neither `cursor-theme` nor `cursor-size` touches that choice — they only pick artwork — so
on this machine the switch that matters is the *card*, because the software blend needs a
frame whose pixels are the guest's:

- `virtio-gpu-pci` (2D, no virgl): the frame is a guest dumb buffer, `copy_to_scanout`
  copies it and `paint_cursor` blends the arrow into the scanout — measured working
  (`paint_cursor at (639,399) = [255,255,255,255]`, visible in the VNC framebuffer);
- `virtio-gpu-gl-pci` (virgl): the frame is a *device* resource (`Resource::host_pixels`),
  `copy_to_scanout` returns early and the blend is structurally unavailable, so only the
  cursor queue can show a pointer — and that is the path whose image weston supplies
  empty or as the 2×2 stub.

**The software blend is a fallback that a device-frame cannot use, and that is now stated.** `copy_to_scanout` returns early for a framebuffer whose pixels are the device's (`fb_pixels_are_the_devices`), because the guest pages below it were never written; `paint_cursor` therefore never runs for such a frame, and blending into the driver's own scanout would not reach the display anyway while a client resource is being scanned out. On the GL card weston's frame *is* such a resource, so the blend is structurally unavailable there — it remains correct and measured for a card with no cursor queue and a guest-pixel frame (the 2D card, where `mpos-dbg: paint_cursor at (639,399) = [255,255,255,255]` showed the pointer in the VNC framebuffer).

**One gap in this area is named rather than filled.** An unknown CRTC in
`MODE_CURSOR` is `EINVAL`, which is what this file has always answered for an
object it cannot use, where Linux's `drm_crtc_find` says `ENOENT`; the whole file
would have to move together for that to change, so the cursor follows the file
rather than splitting it. The software-blend branch, once reachable only on a device with
no cursor queue (which neither configured machine has), is now exercised on this host
too: a client that binds the cursor plane without the hotspot cap takes that path by
design, and weston is exactly that client - measured 2026-10-21, the blend's pixels read
back out of the scanout over VNC.

**The other one - "the cursor plane publishes no `SRC_*`/`CRTC_W`/`CRTC_H`" - was
wrong, and the weston desktop caught it.** A wlroots or weston atomic state carries
one `drm_plane_state` for *every* plane, and `drm_plane_state_add_props` names
`SRC_X`/`SRC_Y`/`SRC_W`/`SRC_H` and `CRTC_W`/`CRTC_H` on each without first asking
whether the plane has them. So when the compositor built its cursor-plane state, those
six lookups returned handle 0; the commit reached the card as property 0, was refused,
and took the whole commit down - weston logged `couldn't set plane state` /
`atomic: couldn't compile atomic state`, and the pointer moved and clicked correctly
but was never seen, because the plane stayed empty. The paragraph above had said a
compositor wanting to crop or scale would "do it itself"; the measured truth is that
weston does not ask first - it names the rectangles unconditionally, and a card that
has not published them fails the commit rather than getting a smaller state. The plane
now publishes all eleven (`type`, `FB_ID`, `CRTC_ID`, `CRTC_X`/`CRTC_Y`, the six
rectangles and its own `IN_FORMATS`). They are *honoured*, not published-then-ignored,
which is what keeps the `AGENTS.md` §3 rule the original paragraph invoked intact:
this card's cursor has no scaler and no crop, so `Commit::cursor_rect_ok` accepts only
the identity rectangle (the image whole, at its own size) and refuses a real crop or
scale with `EINVAL` - the same answer a non-scaling hardware cursor plane gives. The kernel's
atomic cursor path is complete by inspection; reading the pointer back on the window is
what closed it - see the hotspot measurement above, which is the same boot answering it.

Properties and caps, cheap one at a time and load-bearing in aggregate: `EDID`
(a blob - with non-zero `mm_width`/`mm_height` and a `subconnector`, if anything
is ever to show a monitor's name), `non-desktop`, `max bpc`,
`panel orientation`, `vrr_capable`/`VRR_ENABLED` with
`DRM_CAP_ASYNC_PAGE_FLIP` beside them, `GAMMA_LUT`/`GAMMA_LUT_SIZE`,
`FB_DAMAGE_CLIPS` (the blob that lets a compositor say *what* changed instead of
sending whole frames), `OUT_FENCE_PTR`, `IN_FORMATS` with
`DRM_CAP_ADDFB2_MODIFIERS`, and `DRM_CLIENT_CAP_CURSOR_PLANE_HOTSPOT` - asked for
precisely by the virtualized drivers, which is why this card accepts it (§7.4's cursor
account above).

**The list above was written from the sources, and measuring it corrected three
of its entries.** `modetest -c -p` against the real card on the development host
(AMD `amdgpu`, DRM interface 3.64.0, Linux 7.2.7) is the instrument, and what it
reports is the shape each property really has:

| property | object | flags | shape as measured |
|---|---|---|---|
| `EDID` | connector | immutable blob | 128 bytes + extension blocks |
| `DPMS` | connector | enum | `On=0 Standby=1 Suspend=2 Off=3` |
| `link-status` | connector | enum | `Good=0 Bad=1` |
| `non-desktop` | connector | **immutable range** | `values 0 1` - a range, *not* the bool the sources suggest |
| `max bpc` | connector | range | `values 8 16`, value 16 |
| `vrr_capable` | **connector** | immutable range | `values 0 1`; every DP/eDP output carries it, with value 0 on the ones whose sink is not VRR |
| `subconnector` | connector | immutable enum | `Unknown=0 VGA=1 DVI-D=3 DP=10 HDMI=11 Native=15 Wireless=18`, and only on connectors that have one (the eDP output has none) |
| `VRR_ENABLED` | **CRTC** | range | `values 0 1` |
| `GAMMA_LUT` / `GAMMA_LUT_SIZE` | **CRTC** | blob / immutable range | size reports `values 0 4294967295`, value 4096 |
| `IN_FORMATS` | plane | immutable blob | |
| `FB_DAMAGE_CLIPS` | plane | - | **absent on a real card**, so it is a driver opt-in rather than a family a compositor can rely on |
| `OUT_FENCE_PTR` | plane | - | **absent on a real card** for the same reason |

Two consequences for this plan, and both change what "add the property" means.
`non-desktop` and `vrr_capable` are **ranges with two values**, so a card that
answered them as a `PROP_BOOL` would give a reader a shape it does not expect -
and `vrr_capable` belongs on the connector while `VRR_ENABLED` belongs on the
CRTC, which the sources' prose does not make obvious. And the last two rows are
the reminder the whole section is written around: a property family a
*compositor* looks up by name is one the driver may legitimately not have, so
the honest answer for this card is absence plus the `drm_info`-visible reason -
not a blob property invented to make the list look complete.

**What was then built, and what was left absent on purpose.** The card now
publishes four of them, in `src/drivers/drm.rs`, each one true:

| property | object | shape here | why |
|---|---|---|---|
| `EDID` | connector | immutable blob | a real 128-byte EDID 1.4 base block from `crate::gpu::blob`, rebuilt when the host resizes the window - the detailed timing *is* the advertised mode |
| `non-desktop` | connector | immutable range 0..1, value 0 | this is a panel, not a headset |
| `max bpc` | connector | range 8..8, value 8 | the scanout is eight bits per channel; a range of one value means a write of 16 is `EINVAL` rather than a success that changes no pixels |
| `vrr_capable` | connector | immutable range 0..1, value 0 | the refresh rate cannot vary, and saying so is what stops a compositor asking |
| `IN_FORMATS` | plane | immutable blob | one linear modifier over the two formats `GETPLANE` reports and `ADDFB2` accepts - one array feeds all three, so they cannot drift |

The connector's `mm_width`/`mm_height` now come from the EDID's own centimetre
fields times ten (the relation the measurement found: 30 cm and 19 cm reported
as 300x190), and `subpixel` is written as the 0 a real connected connector
reports.

> **Update (2026-10-09): the rule the `max bpc` row carries applies to every
> property that advertises a shape, and two of them were not keeping it.** A write
> outside the range or enum a property publishes is `EINVAL`, and an *accepted*
> write is what a caller reading the property back is told. So `DPMS` 9 and
> `ACTIVE` 2 are refused now rather than recorded and handed back as numbers their
> own enums have no name for - and each shares *one* value list with the read path
> (`DPMS_MODES`, `ACTIVE_VALUES`), so the shape advertised and the shape a write
> must match cannot drift.
>
> `pixel blend mode` was the other way round and worse: the write was dropped
> while the read path answered `Pre-multiplied` unconditionally, so a caller that
> wrote `Coverage` was told the write succeeded and then read its own answer
> contradicted - a property disagreeing with itself rather than merely ignoring
> the write, and it made `set_object_prop`'s own sentence ("every property here is
> state a compositor reads back") false of the one property that sentence was
> written for. It records the value now. Nothing here *composites* - the scanout
> is the compositor's finished frame, so the pixels are pre-multiplied by
> construction - which makes the value state rather than a mode, the same honesty
> `DPMS` and `ACTIVE` have.
>
> The same audit found the two *doors* disagreeing about one property: `MODE_ID`
> is a blob id, and the commit path has always refused one this card cannot show
> (`mode_fits`) - while `SETPROPERTY`/`OBJ_SETPROPERTY` recorded any number at all,
> so a caller could write an id naming nothing and read it back as the CRTC's
> current mode. That is the shape this file already warns about in the other
> direction ("a property settable through one and refused by the other is a client
> that read the property list and still cannot write what it read"), and the fix is
> not to share the handler - that was already true - but to share the *test*: the
> write arm now asks `mode_fits`.
>
> All three are pinned by `t-drm-props` - which reads the card's own mode from
> `GETCONNECTOR` and stores it as the blob `MODE_ID` names rather than assuming what
> a mode is. One doc-only fix rides with them: `DRM_CAP_CURSOR_WIDTH`'s
> note said "this card has no cursor plane, so nothing here consumes the size",
> which the cursor plane's landing had made false - and a stale premise is worse
> than a stale number, because it is the sentence a reader trusts. The cap and the
> two checks that take a cursor image now name the same `CURSOR_SIZE`.

`DRM_CAP_ADDFB2_MODIFIERS` is answered 1 *and* made true: `ADDFB2` takes
`DRM_MODE_FB_MODIFIERS` with `DRM_FORMAT_MOD_LINEAR` and refuses any other
modifier with `EINVAL` - which is the `IN_FORMATS` list saying the same thing in
the other direction, and the reason the two are pinned together. A cap answered
1 over an `ADDFB2` that refused every modifier is a caller building a buffer it
cannot bind. `DRM_CAP_ASYNC_PAGE_FLIP` is answered 0 and *named* in the match
rather than left to the catch-all: tearing flips are not missing here, they are
a presentation mode this card does not have.

**And the format list itself was wrong in two ways at once, both found by
arithmetic against `<drm_fourcc.h>`.** `fourcc_code` packs the four named
characters low byte first, so the card's `DRM_FORMAT_ARGB8888` - `0x3432_4152` -
decodes to "RA24", which is `DRM_FORMAT_RGBA8888`; the real `ARGB8888` is
`0x3432_5241`. `DRM_FORMAT_ABGR8888` had the same slip, `0x3432_4142` being
"BA24" (`BGRA8888`) rather than "AB24". So `ADDFB2` was accepting two formats it
never named and **refusing the one it did** - and since a cursor buffer is
`ARGB8888` by definition, that is why the cursor plane below could not have bound
one.

Correcting the names exposed the second problem. `XRGB8888` ("XR24") and
`XBGR8888` ("XB24") are the *same* 32-bit word read the other way round in
memory: B,G,R,X against R,G,B,X. Presentation here is a verbatim row copy into a
BGRA block and nothing in the path swaps channels the way a real plane's scaler
does, so a card accepting both would show one of them with red and blue
exchanged - silently, at full frame rate. The accepted set is therefore narrowed
to the two spellings whose bytes are the order the scanout actually holds,
`XRGB8888` and `ARGB8888`, and the other two are refused rather than accepted
into wrong pixels. `GETPLANE`, `IN_FORMATS` and `ADDFB2` all read the one
`PLANE_FORMATS` array, so all three moved together.

The byte order is measured, not assumed, and the instrument is this repository's
own: `crate::term::blit`'s `put` writes a pixel as blue, green, red, 0, and that
console has been showing correct colours since it was written. It agrees with
`drivers::virtio::gpu`'s module comment ("BGRA, row-major") and with
`B8G8R8A8_UNORM` being virtio-gpu's default scanout format. A real card lists
`RA24` as well, because real hardware converts; this one does not, and now says
so instead of pretending.

`GAMMA_LUT`/`GAMMA_LUT_SIZE`, `VRR_ENABLED`, `panel orientation`,
`subconnector`, `FB_DAMAGE_CLIPS` and `OUT_FENCE_PTR` are **absent**, and each
absence is the measurement's rather than an omission: a real card carries
gamma and VRR properties because its driver can honour them, carries
`subconnector` and `panel orientation` only on connectors that have one (the
measured eDP output has neither), and carries neither of the last two at all.
A property whose write changes nothing is the silent success `AGENTS.md` §3
forbids. The one thing that *is* missing without a hardware reason is
`DRM_CLIENT_CAP_CURSOR_PLANE_HOTSPOT`, and it belongs with the cursor plane in
the `MODE_CURSOR` work rather than here.

Syscalls and memory, the parts this section cannot fix from inside the display
driver: `/proc/<pid>/maps` **landed** (§Remaining has the file and the two
divergences it carries) - a crash reporter now has somewhere to look for a
program's base address; and the frame pool (§10.4), since the renderer families
allocate scratch in tens of megabytes where the current per-frame accounting was
never sized for it. Threads used to head
this list and are §6.4's now - landed. Anonymous demand paging
and `MADV_DONTNEED` used to be on that list - they are §5.1/§5.2's rewrite now,
and the scratch a renderer gives back is memory the machine can use again.

Services, which are rootfs work: `sway`/`niri` with their libraries
(`libdisplay-info`, `libseat`, `xkbcommon`, `pango`/`cairo` and the fonts *and
writable font cache* those need), `vulkan-loader` with an ICD, and the
compositor-starting half weston already models.

#### What the sync object family answers, measured and then built

`SYNCOBJ_*` is the last item on the list above besides `DRM_VIRTGPU_*`, and its
design is now written from measurement rather than from the sources, because the
two disagree about the one question the whole family turns on: **what a syncobj
that holds no fence means.** Four instrument programs were run against the real
card (`/dev/dri/renderD128`, AMD `amdgpu`, DRM interface 3.64.0, Linux 7.2.7) -
one for creation, destruction and the descriptor handover, one for the wait
family, one for the transfer and eventfd edges, and one for the three rules the
first three could not separate between them. Everything below is a line one of
them printed.

**This host's header is ahead of the upstream one in two ways a caller notices.**
`struct drm_syncobj_wait` and `struct drm_syncobj_timeline_wait` have each grown
a trailing `__u64 deadline_nsec`, so they are 40 and 48 bytes rather than the 32
and 40 the older headers describe, and
`DRM_SYNCOBJ_HANDLE_TO_FD_FLAGS_TIMELINE` / `..._FD_TO_HANDLE_FLAGS_TIMELINE`
exist at `1 << 1` on both directions. The first is not a detail: a program built
against the old layout sends a request word whose encoded size is eight bytes
short, and the entire wait family answers `EINVAL` - which is what the first
instrument run measured, in full, before anyone noticed. It is why every number
below is quoted with the struct it came from.

**A syncobj either holds a fence or it does not, and "does not" is a refusal
rather than a success.** This is the divergence from the sources, which treat a
fence-less binary syncobj as already signaled because there is nothing to wait
for. Measured here, every request that needs something to wait on refuses a
fence-less object instead:

| on a fence-less object | measured |
|---|---|
| `WAIT`, one handle, timeout `0` or `-1` | `EINVAL` (no blocking without `WAIT_FOR_SUBMIT`) |
| `WAIT` with `WAIT_FOR_SUBMIT` | blocks; `ETIME` when the timeout expires |
| `TIMELINE_WAIT` at a point no fence covers | `EINVAL` |
| `TIMELINE_WAIT` with `WAIT_FOR_SUBMIT` | success as soon as *a* fence exists, whatever the point; `ETIME` otherwise |
| `HANDLE_TO_FD` with `EXPORT_SYNC_FILE` | `EINVAL` |
| `EVENTFD` | accepted, and never fires |

So the state a syncobj is in is not "signaled or not" but "has something behind
it or not", and the operations that *create* one are the whole of how it changes:
`CREATE` with `SIGNALED`, `SIGNAL`, `TIMELINE_SIGNAL`, `TRANSFER` into it, and
`FD_TO_HANDLE` with `IMPORT_SYNC_FILE` each leave a fence behind; `CREATE`
without the flag and `RESET` take it away. A **timeline** is not a kind chosen at
creation - `CREATE` has no timeline flag - but a syncobj that has had a point
submitted to it: `TIMELINE_SIGNAL` on a binary syncobj is `ok` and makes it one,
and `TIMELINE_WAIT` on a syncobj that never had a point is `EINVAL`. `QUERY`
reports the highest point submitted (0 for one that never was), which is why
`RESET` on a timeline reads back 0, and why `SIGNAL` - which a timeline also
accepts - leaves the point where it found it.

The rest of the family, as measured: `TRANSFER` requires only that *one* of its
two objects hold a fence, otherwise `EINVAL`; it both copies the fence and sets
the destination's point to `dst_point` when the destination is a timeline, and it
does not care whether `dst_point` is above or below the point already there.
`HANDLE_TO_FD` with `flags = 0` answers a **syncobj descriptor** - the anonymous
file that *is* the syncobj, which is what `wp_linux_drm_syncobj_v1` passes between
processes - while `EXPORT_SYNC_FILE` answers a **sync-file** descriptor. The two
are told apart by the import: `FD_TO_HANDLE` with `flags = 0` requires a syncobj
descriptor and installs a second handle for the same object, while
`IMPORT_SYNC_FILE` requires a sync-file descriptor **and** a `handle` that names
an existing syncobj to replace - `handle = 0`, which is how the other direction
asks for a *new* handle, is `ENOENT` here. A program that follows the descriptor
matrix wrong gets `EINVAL` from the other direction's entry point, not a second
object. `EVENTFD` registers a one-shot per call: the eventfd's counter is
incremented by one when the registered point first becomes covered, immediately
if it already is, once per registration (registering twice and then signaling
once reads back `2`), and never if the syncobj is destroyed first.

Two consequences for the work, and they are what the implementation is shaped
around. **First, nothing on this machine can produce an unsignaled fence** - the
only fence a client can obtain is a signaled stub, which the instruments confirm
by never once seeing a wait block on an object that had one - so the whole
"asynchronous" half of the family collapses into "has a fence yet or not", and
that is a truth about this card rather than a simplification of it: there is no
engine here to be in flight, which is the same fact `WAIT_VBLANK` and the CRTC
sequence pair are refused on. **Second, `WAIT`/`TIMELINE_WAIT` are the only
blocking requests in the family**, which is what makes them the two that need the
scheduler: a `WAIT_FOR_SUBMIT` parks until some other request leaves a fence
behind, and `EVENTFD` is the same wait expressed as a counter for a caller with
an event loop - which is why it is the probe Smithay makes before it will expose
`wp_linux_drm_syncobj_v1` at all.

`DRM_CAP_SYNCOBJ` and `DRM_CAP_SYNCOBJ_TIMELINE` are both answered `1` by the
real card, so this card answering `1` is a statement it has to make true rather
than a capability it can decline.

**What was then built, and the one place it is deliberately narrower.** The
twelve requests are dispatched, `crates/gpu/src/sync.rs` holds the state machine with
nine host tests and `t-drm-sync` pins 103 checks in the booted machine - the
family's whole shape, the descriptor handover in both directions, a waiter woken
by *another task* rather than merely told it would be, and the two commit fences
end to end. Two names are worth putting beside the work. The **handle table is
per open file description**, which is what makes two clients each have a handle 1
and is the reason `SYNCOBJ_HANDLE_TO_FD` is the request the wayland protocol is
built on; a record dies with its description, and the object itself lives on
while a descriptor names it. And the **out-fence a commit writes back is already
through** when the caller has it, because this card presents synchronously: the
flush has returned before the commit does, so the honest fence is a retired one.
That is a narrower answer than a real card's - a caller cannot use it to learn
about a frame that is still in flight, because there is no in-flight frame - and
it is the same absence as `DRM_CAP_ASYNC_PAGE_FLIP` being 0.

> **Update, measured and partly built (2026-10-09): the `*_FLAGS_TIMELINE` gap is
> narrower than "no behaviour", and it has a shape now.** The residual this
> section carried was that the two
> `DRM_SYNCOBJ_{HANDLE_TO_FD,FD_TO_HANDLE}_FLAGS_TIMELINE` flags - `1 << 1` in
> both directions, and in both headers installed on this host - had nothing to
> give them. Four probes on the same card, sweeping every combination of flags
> and `point` over a binary object, a timeline object, and both descriptors the
> export side makes, say what they mean: the flags are not a no-op, they are what
> makes the `point` field *mean* something.
>
> - **A non-zero `point` needs the sync_file form.** `HANDLE_TO_FD` with `flags =
>   0` or `TIMELINE` alone and `point = 5` is `EINVAL`, while the same point with
>   `EXPORT_SYNC_FILE` succeeds. The other direction holds the same rule:
>   `FD_TO_HANDLE` with `point = 5` and no `IMPORT_SYNC_FILE` is `EINVAL`.
> - **With `TIMELINE` the point is a *timeline* point**, so the export must name
>   one the object has reached: a binary object - which has no point at all -
>   refuses any non-zero point, and an object at 5 answers 0, 1, 3 and 5 and
>   refuses 6 and 100. Without `TIMELINE` the number is not read at all, and that
>   is what says the flag is what turns it into a point rather than the number by
>   itself: `EXPORT_SYNC_FILE` with point 5 on a *binary* object succeeds.
> - **On the import side the flag chooses which point lands.** Importing the
>   `sync_file` of a timeline at 9 into an object at 4 leaves that object at
>   **9** - the point the fence was made at - and adding `TIMELINE` to the same
>   request leaves it at the caller's **7** instead. So the flag's meaning there
>   is "the point *in this request* is the point to land on".
>
> The three refusals are built (`drivers/drm.rs`, each direction's own rule) and
> pinned by `t-drm-sync`, whose new checks include the 5-against-6 pair that
> separates "the object is a timeline" from "the object has reached *this* point".
>
> **The third bullet was built too, one measurement later, and the further
> measurement is what made it possible.** The paragraph above left it open because
> an import then had nothing to set the destination's point *from*: a `Fence` here
> is a retired flag with no point to inherit. Three more probes on the same card
> answered the questions that had to come first, and each answer is a rule rather
> than a detail:
>
> - **The two import shapes are two rules, not one with a variant.** With
>   `TIMELINE` the request names the point and it *raises*, like every other point
>   writer here - a destination at 4 imported at 2 stays at **4**, and at 6 goes to
>   **6**. Without the flag the *fence's* own point lands and it is **set**, not
>   raised: importing a plain object's `sync_file` into an object at 4 leaves it at
>   **0**, which is the one door in this family that may move a point backwards.
> - **The fence's point is the exporting object's, snapshotted at export.** An
>   export *asked for* `point = 5` from an object at 9 lands a later import on
>   **9** - so the number the request named is not the number that travels. That is
>   why the descriptor carries the point rather than a reference to the object: the
>   object may move on, and a descriptor already handed out does not.
> - **An import makes the destination a timeline, point 0 included.** A plain
>   object refuses `TIMELINE_WAIT`; after an import of a *plain* object's
>   `sync_file` it answers it from point 0. That is what makes the first bullet
>   observable at all, and it is why "reads 0" cannot be read as "never a
>   timeline": the two shapes read the same and answer differently.
>
> Built as `SyncObj::replace` in `crates/gpu/src/sync.rs` - one method, two host
> tests, one per half - and `SyncFileFd`'s `point` field in `drivers/drm.rs`.
> Pinned by `t-drm-sync`, whose new checks ask `TIMELINE_WAIT` as well as reading
> the point back, because reading 0 alone cannot tell "never had a point" from
> "just been given point 0".

**The sweep that followed found three faults, and one of them was the test's own.** With the
cap path landed, `t-drm` and `t-drm-props` ran red on the next sweep - which is what the pins
are for. `a HOTSPOT_X write reads back (got 0, want 4)`, `and HOTSPOT_Y` and
`RMFB removes the cursor's framebuffer (got -22, want 0)` were the three. Two were the kernel's.
`OBJ_SETPROPERTY`'s type check named `(OBJECT_PLANE, PLANE_ID)` and not
`(OBJECT_PLANE, CURSOR_PLANE_ID)`, so every write to a cursor property was refused with `EINVAL`
while the read of the same property still answered the old value - a half-written door, which is
worse than a closed one, because a client that reads back what it wrote concludes the write
worked. And the cursor plane's property list carried `HOTSPOT_X` and `HOTSPOT_Y` while its count
stopped one short of the second, so a client that had set the cap was shown one of the two; the
first fault's fix has to narrow the "shown" arm to the primary plane as well, or the cursor
plane's `FB_ID` would walk into `copy_to_scanout` and paint the cursor image over the whole
scanout. The third fault was the test's: `t-drm`'s `NR_RMFB` was `0xA4`, which is
`MODE_GETGAMMA` - an ioctl number encodes the command *and* the argument size, so the wrong one
is answered with the gamma request's `EINVAL`, and a test that reads that as "the card refuses
to remove this framebuffer" is reading a refusal to a question it never asked. `MODE_RMFB` is
`0xAF`, read out of `/usr/include/libdrm/drm.h` rather than written from memory, which is the
same lesson the lease family already carried. The sweep after the fixes: `pass=175 fail=0`, both
programs green, `rustfmt` clean.

**Gate, quoted from its own summary**: host `615 passed`; `mpos-xtask 36 passed`;
guest `=== SUMMARY pass=131 fail=0 (131 built)`, QEMU exit 33, `9 of 140 user
tests left out by tests.toml` (the same nine as before, `t-drm-sync` being a
tenth program that runs). `t-drm-sync` printed `=== PASS` over 103 checks.

#### Order

Each step stands on its own, which is the only reason the order is this one:

1. **A wlroots compositor on pixman.** Rootfs and init only; no kernel change is
   expected. `WLR_RENDERER=pixman` on `/dev/dri/card0`, and whatever the run says
   is missing becomes `t-drm`'s next case. Cheapest possible answer to "does a
   second compositor family run here", and a better rendering instrument than
   weston into the bargain.
2. **The property and cap families above.** No new subsystem: `GETPROPERTY`,
   `GETPROPBLOB` and one client cap, each observable from userspace
   (`drm_info`, `modetest`) before any compositor is involved.
3. ~~**DRM sync objects**~~ **Landed**, with `IN_FENCE_FD`/`OUT_FENCE_PTR` given
   the behaviour their names promise - which is what makes explicit sync real
   rather than merely accepted. The step was measured before it was written, and
   the measurement is the part worth keeping: see "What the sync object family
   answers" above for what this card means by a sync object and how it differs
   from the sources.
4. ~~**Threads** (§6.4)~~ **Landed** - not a display item, but on the critical path
   of every compositor that is not single-threaded and every Vulkan driver, so it
   is worth knowing the step is behind us before the property families.
5. ~~**`DRM_VIRTGPU_*`**~~ **Landed, 2D and 3D both** — the largest item, and the
   only one that makes niri possible. **"Then virgl in the image" is the part
   still open, and it is upstream of the 3D queue**: Mesa does not reach the
   driver at all, because libdrm cannot describe the card — `drmGetDevices2`
   returns 0. That chain is **built** now, from a working card's own sysfs reads
   (§7.4's third update): the node hangs off the display-class PCI function, and
   PCI functions carry the `subsystem` link they never had. The *measurement* this
   line was waiting for — the GL-card run that says whether the renderer is off
   `llvmpipe` — **has been taken (2026-10-13, the last update in this section),
   and the answer is no**: the card negotiates `capsets=2` and Mesa still answers
   `llvmpipe`, with `MESA-EGL: egl: failed to create dri2 screen` above it. What
   is left is the node's own devpath, which still reads
   `/sys/devices/virtual/drm/card0` where libudev's parent walk needs it under
   the PCI function.
6. ~~**`/proc/<pid>/maps`**~~ and the frame pool: the supporting cast, wanted by
   everything above and by nothing in particular. (`MADV_DONTNEED` was on this
   line, and §5.2 has it now; `maps` is §Remaining's, and it is written - see
   the board's entry for the two things it needed, the loader's recorded ranges
   and the `MAP_SHARED` bit the perms column reports.)

---

> **Update, measured (2026-10-13): the GL-card run happened, and it answers two of
> the three things it was for.** Taken on a host that now has
> `/dev/dri/renderD128` - so `-display egl-headless,gl=on -device
> virtio-gpu-gl-pci` starts, and each backend was checked by running it rather
> than assumed - booting the disk image and reading the guest over the wire
> (`cargo xtask run --mode terminal`, driven on stdin), which is the shape this
> section's earlier updates used.
>
> - **The 3D half is negotiated for real.** The kernel's own line reads
>   `virtio-gpu: virgl=1 context_init=1 cursorq=1 capsets=2 cached=2 mask=0x6`
>   where the shipped 2D card reads `virgl=0 ... capsets=0`. That closes the
>   `DRM_VIRTGPU_GET_CAPS` question from the other end: with cap sets present the
>   request is *served*, and no `mpos: ioctl(...) -> ENOSYS` line appears anywhere
>   in that boot. On the 2D card the same request is `ENOSYS` because
>   `num_capsets == 0`, which is Linux's own gate (`virtio_gpu_get_caps_ioctl`)
>   and therefore not a gap this kernel could close by answering something else.
> - **And the renderer is still `llvmpipe`.** `eglinfo -B` on that boot reports
>   `OpenGL core profile renderer: llvmpipe (LLVM 23.1.3, 128 bits)` on the GBM
>   and surfaceless platforms, with `MESA-EGL: warning: egl: failed to create dri2
>   screen` / `DRI2: failed to create screen` above it. So `is_software()` is
>   still true and niri still refuses it - `failed to initialize renderer, falling
>   back to primary gpu: software EGL renderers are skipped`, then `error adding
>   primary node device, display-only devices may not work: no allocator available
>   for device`. The same two lines as on the 2D card, which is the point of
>   taking the run.
> - **The identity chain is built; the node's own path is not.**
>   `readlink -f /sys/class/drm/card0` is `/sys/devices/virtual/drm/card0` while
>   `readlink /sys/dev/char/226:0/device` is `../../../pci0000:00/0000:00:04.0`,
>   and `vendor`/`device` read `0x1af4`/`0x1050` *through the class link*. The PCI
>   identity is therefore reachable by following the link, while the devpath -
>   which is what libudev's parent walk follows - still says `virtual`. That is
>   this section's earlier lead, now with both paths side by side.
>
> **The GL card is one key away and is not the shipped default, and both reasons
> are measured rather than assumed.** With `qemu.gpu = "virtio-gpu-gl-pci"` the
> sweep *passes* on it (`=== SUMMARY pass=169 fail=0`, `mpos-kunit 30 passed, 0
> failed`) - but QEMU returns no clean debug exit (`QEMU exited with -1 (33 is the
> clean debug exit)`), so the gate refuses to call the run green, which is the gate
> doing its job; and virglrenderer rejects a resource the guest asks for
> (`vrend_resource_create, Illegal resource parameters, error: Cube map:
> unexpected array size 1`). Telling "the card" apart from "the headless GL
> backend the gate must name beside it" is the next measurement; until then the
> shipped machine stays 2D and `machine.toml` carries the whole reading.
>
> Two smaller things the same boots measured. **`niri` and `xwayland-satellite`
> are packages in the image now** (`rootfs.toml`): the compositor had been
> installed by hand in a guest, which is why it reported `error spawning
> xwayland-satellite ... No such file or directory` - a warning about a binary the
> image did not carry, not a kernel answer. With the package installed that line
> is gone and a *different* one takes its place, which is a new finding rather
> than a fix: `error opening X11 sockets, disabling xwayland-satellite
> integration: error binding to abstract socket ... Invalid argument (os error
> 22)` - an abstract `AF_UNIX` bind answered `EINVAL`. Named here, not explained:
> `t-unix` pins abstract names, so the shape to find is what *this name* does
> differently. **And a boot that renders nowhere cannot name `none` on a GL card**
> - QEMU refuses the device beside it - so `xtask/src/qemu.rs` derives the
> headless GL backend from the card for a `terminal` run and for a `test`/sweep
> boot rather than asking a second key for it; without that a GL machine cannot be
> booted headlessly at all, which the first attempt at this run proved by failing
> to start.
>
> **The page faults that flood a desktop boot on an image with `niri` installed
> are a different bug, and they are fixed.** The kernel's "is this address free?"
> question could not see the mappings that carry no VMA, so a second mapping asked
> for with such an address as its *hint* was placed over the first - and the write
> that followed had a resolver for neither a demand fill (the page is present) nor
> a copy-on-write split (it carries no marker), so the task was killed. It is the
> reason a desktop boot with `niri` installed showed `PFDIAG` floods and dead
> `weston-*` clients, and it is why "install niri" looked like the trigger: what
> matters is *a library whose two mapping passes meet on one page*. `docs/notes/`
> §5.4 carries the whole chain (`/lib/ld-musl-x86_64.so.1` writing a relocated
> slot, the twenty shapes that all behave as Linux does, and `t-mmap-hint`, the
> pin that fails without the fix and passes with it).
>
> **And the card's devpath is Linux's now, which was necessary and is not
> sufficient** (2026-10-13). The node used to hang under
> `/sys/devices/virtual/drm/card0` with a `device` link to the function, and
> libudev's parent walk follows the **devpath** rather than a link - so the card
> described itself as a virtual device with no bus behind it. It is now what
> Linux registers: a *child* of the function its driver declared
> (`/sys/devices/pci0000:00/0000:00:04.0/drm/card0`, measured on the machine, and
> pinned by `sysfs`'s `the_cards_devpath_runs_through_its_function`; a machine
> whose bus names no display function keeps the `virtual/virtio-gpu` stand-in,
> because there is no parent to name then).
>
> **What that did not do is produce a renderer**: `eglinfo -B` on the same boot
> still answers `llvmpipe` and still prints `MESA-EGL: warning: egl: failed to
> create dri2 screen` / `DRI2: failed to create screen`. So the devpath was the
> *lead* this section recorded and not the whole cause, and the difference is now
> measured rather than assumed. The same boot also clears the image: 
> `/usr/lib/dri/virtio_gpu_dri.so` is installed (beside `libEGL.so.1` and
> `libgbm.so.1`), so Mesa has the card's own driver and fails *inside* its screen
> creation. The next measurement is that failure with the loader talking -
> `LIBGL_DEBUG=verbose MESA_DEBUG=1 eglinfo -B`, then
> `MESA_LOADER_DRIVER_OVERRIDE=virtio_gpu`, which separates "the loader cannot
> find the driver" from "the driver cannot open the device".
>
> **A route to niri *today*, read off its source rather than measured here
> (2026-10-13): the TTY backend is not niri's only one.** `src/backend/mod.rs`
> carries `Tty`, `Winit` and `Headless`, and the Winit backend opens a 1280x800
> *window* in whatever compositor is already running (`WindowAttributesWayland`,
> the surface named `niri`), its renderer an EGL context on that window. The
> `ensure!(!egl_device.is_software())` check lives in the TTY backend's
> `GpuManager` and **not** in `winit.rs`, so llvmpipe is enough there - which is
> the whole difference. Selection is environmental, and `main.rs` says it in as
> many words: with `WAYLAND_DISPLAY`, `WAYLAND_SOCKET` or `DISPLAY` set the
> *winit* backend is chosen (`--session` removes them to force TTY). smithay's
> `backend_winit` is behind no feature flag in niri's `Cargo.toml`, so the
> image's build carries it, and the image carries what an EGL context on a
> Wayland window needs - `libEGL.so.1`, `libgbm.so.1`,
> `libwayland-{client,server,egl}`. The recipe is `weston` first (which runs on
> llvmpipe today) and then, from a shell that can see weston's socket,
> `WAYLAND_DISPLAY=wayland-1 niri`. **Untried in the guest**: this paragraph is
> the source and the package list, not a boot.

---

### 7.5 The device set is assembled by the drivers that own it — **LANDED**

`drivers::devices::standard_devfs` used to decide which hardware nodes to publish by naming the
drivers: `if let Some(rng) = crate::drivers::virtio::rng::global()`, and the same shape for the
console port, the sound card, the framebuffer, the input registry. That is registration reaching
into the drivers, and one file to edit for every new device; it also let the two drift, because the
builder had to know which of a driver's globals were populated (the aarch64 entropy node was a
second `#[cfg]` arm here until §15.2 unified the transport).

Inverted: `devices::publish(owner, nodes)` fills a registry, and `standard_devfs` drains it without
naming a single device. Each probed driver publishes its own nodes at the one install door it
already had — `rng::install` (the path both buses reach, the PCI `init_global` and the MMIO
`rng_device`), `console::install`, `sound::install`, `VirtioGpuDev::install`, `input::register` — so
the probe's answer decides whether a node exists, at the place the probe happens. Publishing is
idempotent per owner, so a driver that comes up on two buses, or retries, cannot produce two nodes
under one name.

What deliberately did not move is the distinction the nodes themselves draw: the core set (the
console, the ttys, the entropy *pair*, the null/zero/full sinks, `kmsg`, `ptmx`, the `/proc` links)
is the device interface every machine has rather than the result of a probe, and `rtc0`/`rtc`, the
`/dev/dri` pair and the disk projection stay in `devices.rs` for the same reason — the subsystem
exists whether or not a device answered. The entropy pipe's `CharDevice` adapter moved to
`virtio/rng.rs` with its node; the others already lived in their drivers.

Measured: host tests `mpos` 517; x86_64 `cargo xtask test` `=== SUMMARY pass=160 fail=0 (160 built)`
with QEMU exit 33; aarch64 `cargo xtask test --arch aarch64` `=== SUMMARY pass=143 fail=0`; both
bare-metal builds with no new warning; `cargo xtask depgraph` within the ratchet, mutual pairs 8/8 —
the inversion adds no module edge, because a driver calling `crate::drivers::devices` stays inside
the `drivers` module. The aarch64 boot check that resolves `/dev/hwrng` and `/dev/input` through the
mounted tree (`check_dev`, `M7_DEV_OK`) is the end-to-end evidence that the driver-published nodes
are the ones userland sees.

### 7.6 Configuration space over MMIO: what the firmware names, and the reserved word that hid it — **LANDED**

x86_64 reads configuration space through the 0xcf8/0xcfc port pair (mechanism 1), which
reaches 256 bytes per function - the address register has eight bits of offset - so a
device's PCIe extended capabilities are outside it. A PCIe machine may instead decode
configuration space as *memory* (ECAM, or MMCONFIG: one 4 KiB page per function, one
1 MiB window per bus) and say where in ACPI's MCFG table. Enumerating over MMIO with the
port pair as the fallback starts with reading that table.

Neither prerequisite existed. The kernel had **no ACPI support at all** - the machine that
describes itself with tables was the one whose description the kernel ignored - and the
loader's configuration-table walk knew only the device-tree GUID. Both are in now:

- `crates/acpi`: the root pointer (both checksums, and the extended one is a condition on
  using a revision-2 pointer), an SDT header validated against the bytes that arrived, the
  RSDT/XSDT walk, and MCFG's windows down to the per-function offset. Fourteen host tests,
  and `fuzz/acpi_tables` (3.4M executions clean).
- the loader finds the root pointer in the firmware's configuration table (the ACPI 2.0
  GUID first, the 1.0 one second) and validates it *there*, while the firmware's memory is
  certainly still mapped, before writing `rsdp_phys` into the record. The field is appended
  after the device-tree pair for the reason that field's own note gives. The tables are not
  copied, unlike the device tree: the memory map reports them ACPI-reclaimable, which the
  frame allocator never hands out, so the kernel reads them through the direct map.
- `drivers::pci` walks them and says what it found. On this host, in the sweep's own boot:
  `pci: MCFG names ECAM at 0xe0000000, segment 0, buses 0..=255, 256 MiB`.

**The first version of the parser was wrong, and the boot is what caught it.** MCFG keeps
**eight reserved bytes** between its header and its first entry. A reader that starts the
entry loop at the header's end reads the reserved word as an entry's base, the entry's base
as its *segment*, and the entry's end bus as its own - and the answer that produces is not
a machine, it is a plausible-looking one: `base 0x0, buses 0..=224` where the window is
really `0xe0000000, 0..=255`. The host tests agreed with the bug because their fixtures
were built the same way, which is the lesson worth keeping: a fixture that encodes the
same mistake as the code proves nothing about the format. Both are fixed, and the wrong
shape is a test of its own now (`the_reserved_word_is_not_read_as_an_entry`).

A second, smaller one was the same class: the first walk validated the root table from a
36-byte read, so the table's own declared length looked like an overrun and every table
was refused. Reading a table is necessarily staged - the length is in the header and the
checksum is over the whole table - so `crates/acpi` grew a `declared_length` door that
says what the header claims *without* validating it, and `pci::read_table` reads the
length, then the table, then validates the whole of it.

**What was deliberately left for the next slice, and why it was a step with a size.** With
the tables read, the window was *named* and not yet *used*. Switching reads to it means
mapping it, and this machine's MCFG covers 256 buses - **256 MiB of address space**. Mapping
that eagerly, for a walk that touches two or three buses, is the wrong trade; the next step
was a per-bus mapping (1 MiB on demand), an equivalence check that ECAM and mechanism 1
answer the same for the same function before the switch is trusted, and mechanism 1 kept as
the fallback for a machine whose firmware names no window at all. It is §7.6a, immediately
below.

### 7.6a The switch itself: mapped a bus at a time, and trusted only after both mechanisms agreed — **LANDED**

The three pieces the paragraph above named are in, and the shape they took is worth
recording because two of them are not the obvious ones.

**One address, two mechanisms.** `drivers::pci`'s six accessors (`read8`/`read16`/`read32`
and their writers) are now a dispatch rather than a port pair: they ask a window for the
register's kernel-half address and fall back to the ports when there is none
(`window_byte` → `slice`). The port bodies are the same code they were, renamed
(`port_read32`/`port_write32`/…), and every caller above - `config_read`/`config_write`,
`Func`, `read_function`, `read_bars`, `scan_bus`, and through them `virtio`'s
`PciTransport` and the `config` files under `/sys` and `/proc` - is unchanged, because the
mechanism is not its business. The masks are load-bearing and identical either way:
`off & 0xfc` for a dword, `& 0xfe` for a word, nothing for a byte, so "which mechanism read
this" cannot change which bytes were touched.

**A bus at a time.** `slice(bus)` maps that bus's mebibyte on the first access to it, into
this machine's MMIO window (`hal::map_mmio_window`), and remembers where in a table indexed
by bus number - `[usize; 256]`, with zero meaning "not yet mapped", which is unambiguous
rather than a convention because no mapping this machine hands out is ever at address zero.
A slice is never handed back: the bus is walked for the machine's life and a driver probing
an hour later asks for the same one. The map itself happens *outside* the critical section
that reads the table, because mapping allocates frames and writes page tables and that is
not work to do with interrupts off. The two steps cannot disagree: `slice` is the only
writer of a window's `slices`, `use_window` and `use_ports` run at most once each and only
at boot, and a task preempted between them could only find the entry still zero and map the
same bytes a second time. A window that does not cover a bus, or a machine with no room left
for a mapping, answers `None` and that access goes through the ports - the honest refusal
rather than an address nothing answers for.

**The check, and why it is a check rather than a preference.** `init` walks the bus over the
ports *first* - the mechanism that asks nothing of the firmware, and therefore the one known
to work - and, if the firmware named a window, walks it again through the window and
compares the two `Vec<Device>`s, which compare element for element because the model already
derives `PartialEq` (`crates/pci`). Equal: the window is kept, and from then on discovery
and the `config` files read memory. Different: `first_difference` names the first function
the two walks disagreed about (or says that they did not even find the same *number* of
them), the ports are put back, and the boot log says so. A window that starts above bus 0 is
refused for a sharper reason than "it cannot serve the walk": the check would be *vacuous*.
`enumerate` walks from bus 0, so every access on it would fall back to the ports, the two
snapshots would agree by construction, and the boot would claim a window it never read a byte
through - the one failure mode a check like this must not have. That is also why
the `Ecam` struct this module used to keep is **gone**: `discover_ecam` now returns
`crate::acpi::EcamRange` itself, so "does the window cover this bus" and "where is that bus's
slice" are answered by the host-tested crate instead of by a kernel-side copy of the same
four fields.

Making the layout one definition rather than two is `crates/acpi`'s new `function_offset`
(device and function bits inside a bus's mebibyte), which `EcamRange::offset` is now the bus
term plus - so a kernel mapping one bus at a time and a reader walking the whole window
cannot drift, and a window that does not start at bus zero is the case that would have
shown it. Host test: `a_bus_slice_and_a_whole_window_are_the_same_layout`; the fuzz target
reaches it through `EcamRange::offset`.

**Measured.** On the sweep's own machine, in its boot log:

    pci: MCFG names ECAM at 0xe0000000, segment 0, buses 0..=255, 256 MiB
    pci: ECAM and the port pair agree on all 14 functions; configuration space is over MMIO
    pci: 14 functions enumerated

and then the whole sweep through the switched mechanism: x86_64 `cargo xtask test`
`=== SUMMARY pass=160 fail=0 (160 built)` with QEMU exit 33 - which is the evidence that
matters, because every driver in it (virtio over `PciTransport`, AHCI, the GPU and its
DRM card) probed its device through the window. aarch64 is untouched: `drivers::pci` is
x86_64's module, and that arm's `pass=143 fail=0` stands. Host tests `mpos-acpi` 14 → 15.
`cargo xtask depgraph` within the ratchet (the switch adds no module edge: `drivers::pci`
already called `hal` and `acpi`).

**A rustfmt catch-up rode along, and it is named rather than hidden.** `cargo fmt --check`
was red at `HEAD`: the two previous commits had landed unformatted code
(`EcamRange::offset`'s over-long signature line, and two spots in `drivers::devices`'s new
`Publisher` drain and `virtio/rng.rs`'s import order). The first two are in files this slice
touches anyway; the last two are their own commit, because a formatter pass and a mechanism
switch have no common *why* (`AGENTS.md` §3's one-intent rule).

### 7.6b The other 3840 bytes: the device says how long its configuration space is — **LANDED**

The follow-on §7.6a named was written as "a size rather than a smell": the window reaches a
full 4 KiB per function, and every reader still stopped at 256. The doubt it recorded - that
a `/sys/.../config` file's size would start depending on which mechanism the firmware named -
dissolved once the rule was measured: Linux's size is the **device's** answer, and the probe
that asks it uses whichever mechanism is in use. A port-only machine therefore answers 256
for every function, exactly as a machine with no window should.

**Measured on a current host first** (`docs/notes/probes/probe_pci_ext.c`, Linux 7.2.11). Of the
host's functions, `/sys/bus/pci/devices/*/config` was 4096 bytes for every PCIe function and
every host bridge (class `0x0600`), and 256 for the IOMMU, the SMBus controller and the LPC
bridge - the three that are neither. As root, the 4096-byte files answered at 0x100, 0xfff
and 0xff8 (a 16-byte read at 0xff8 returned 8), and 0x1000 was EOF; a 256-byte file was EOF
at 0x100. The kernel source says why (`drivers/pci/probe.c`, `pci_cfg_space_size`): a PCIe
function, a host bridge and a PCI-X mode 2 bridge are asked for the dword at 0x100; all ones
means the extended space is not reachable, and the standard header repeated at every 0x100
boundary means a bridge is aliasing its low 256 bytes (`pci_ext_cfg_is_aliased`). Everything
else is 256 without a question. The same probe found the second, unclaimed rule: a caller
without `CAP_SYS_ADMIN` in the initial user namespace is clamped to the first **64** bytes
(`pci_read_config`'s `size = 64`), which this kernel does not copy and `t-pci` names.

**Served** by `crate::pci::cfg_space_size` (the rule, host-tested with synthetic probes and
the alias case), `crate::pci::find_capability` (the standard capability list, 48 nodes),
`Device::cfg_size` (probed once at enumeration, Linux's `dev->cfg_size`), and the six
accessors widened to twelve-bit offsets. `config_read`/`config_write` take the function's
size; `/sys/.../config` and `/proc/bus/pci/...` carry it in their metadata and pass it
through. With no window, an access above 0xff answers the absent-function value (all ones,
or a dropped write) rather than folding onto the low 256 bytes.

**Two traps the machine found, and both were ours.**

* **The alignment masks were still eight bits wide.** `window_byte` was correct, but
  `read32` masked the offset with `0xfc` and `read16` with `0xfe` - literals that were fine
  while an offset was a `u8` and that clear bits 8..15 once it is not. Every extended read
  folded back onto 0x000, so the 0x100 probe answered the vendor/device dword and the rule
  called it an alias. The masks are `!0x3`/`!0x1` now, and restoring the old ones turns
  `t-pci` red (counterfactual below). This is the one shape a widened type can hide: the
  arithmetic compiled, the address looked right, and the device answered - with the wrong
  register.
* **q35's own devices publish no extended space.** Measured on the gate: all fourteen of its
  pre-existing functions are conventional PCI (none carries capability id 0x10), so `t-pci`
  could pin only the 256 side. A bare `pcie-root-port` does not help either - QEMU answers
  its 0x100 with the standard header repeated, the aliasing case the rule *should* refuse.
  The test machine now carries one `nvme,serial=...` controller (no `drive=`, so no
  namespace and no block device); its AER capability at 0x100 is a real extended answer. An
  installed disk does not get it: this is the bus the pins describe.

**Measured.** x86_64 `cargo xtask test`: `pass=189 fail=0 (189 built)` - `t-pci`'s seven
claims all `ok:` - `mpos-kunit 32 passed, 0 failed`, exit 33. aarch64 `pass=188 fail=0`,
`mpos-kunit 32 passed, 0 failed`, `=== END`; `t-pci` skips there because that machine's
`config` files have no read path (`mpos_pci_config` is x86_64's), which is a pre-existing
limit this item names rather than moves. Host tests `mpos-pci` 19 → 22. `cargo fmt --check`
clean; clippy 77 (x86_64) and 82 (aarch64), the standing baseline; `depgraph` within the
ratchet.

### 7.6c The second machine's configuration space too: the capability was the missing word — **LANDED**

§7.6b closed with one skip named: on aarch64 `t-pci` printed `skip: this machine's
configuration space is not readable through this path`, because `mpos_pci_config` was the
first machine's flag. The skip was honest and the reason was not the bus. The boot log
already said

    pci: the tree names ECAM at 0x4010000000, buses 0..=255, 256 MiB
    pci: ECAM is this machine's only mechanism and the walk read 2 functions through it

so enumeration, the `Device` model, `cfg_size`, `/sys/bus/pci` and `/proc/bus/pci` were
already the second machine's; only the read/write halves of the two `config` attributes were
compiled out, and the trait's default body answered `EOPNOTSUPP` (the kernel's own line on
the red run below is `mpos: syscall 67 (fd 3) -> EOPNOTSUPP`, 67 being `pread64`).

**The missing word, not a mechanism.** `--cfg mpos_pci_config` joins aarch64's rustflags in
`.cargo/config.toml`. The mechanism was already the machine's: x86_64 has mechanism 1's port
pair and usually a firmware-named window, aarch64 has the window its device tree names, and
the accessors already answer an absent function when neither serves an access. The comment
that said "a `virt` machine has no PCI on the MMIO path this port drives" was true before
`discover_ecam_dt` and is false now; it names the window and the capability's meaning
instead, and §15's capability table loses its fourth missing entry.

**One PCIe function for the second machine's pin.** Once the files were readable, the
machine's functions were the host bridge (asked by the rule, with an empty extended space)
and the `ich9-ahci` controller (conventional PCI, 256 bytes) - neither can pin "a PCIe
function publishes 4096 bytes". The test boot now attaches `nvme,serial=mpos-pci-ext` with no
`drive=` (so no namespace and no block device), the same device and reason as the first
machine's `Boot::Esp` arm. It rides a `test_machine` parameter threaded through
`virt_machine_args`/`boot_args`: the sweep's boot gets it, a session boots the installed
machine's device list and does not, and the parameter has its own host test
(`the_second_machines_test_boot_carries_one_pcie_function`, 123 xtask tests in all).

**The skip was the wrong shape for a machine that publishes a bus.** `t-pci` used to return
early when the first `config` file could not be read. It makes that a claim now - `every
published function's configuration space is readable through this path` - because a machine
that enumerates functions and then answers nothing for their registers is publishing a tree
it cannot serve. The only skip left is the host's own `CAP_SYS_ADMIN` clamp, guarded by
`host_run()`; the claim and the length rule are the two that go red on the counterfactual.

**Measured.** aarch64 `cargo xtask test`: `=== SUMMARY pass=188 fail=0`, `mpos-kunit 32
passed, 0 failed`, `=== END`; `t-pci`'s **eight** claims all `ok:` against **3** functions,
the NVMe's included (`a PCIe function publishes the 4096-byte extended space`), and the boot
line is `pci: ECAM is this machine's only mechanism and the walk read 3 functions through
it`. x86_64 unchanged and green: `pass=189 fail=0 (189 built)`, `t-pci`'s eight claims
against 15 functions. Host tests 579; `mpos-xtask` 123. `cargo fmt --check` clean; clippy 77
(x86_64) and **80** (aarch64 - two fewer than §7.6b's 82, because the capability makes the
config pair live code rather than dead); `depgraph` within the ratchet, mutual pairs 8/8.

**Counterfactual, every other pin kept.** Removing `--cfg mpos_pci_config` from aarch64 and
re-running the sweep: `pass=187 fail=1`, `=== FAIL t-pci`, and exactly the pair above is red
(`every published function's configuration space is readable through this path`, `3 config
attributes are as long as their device says, 256 or 4096`); the conventional and extended
claims then skip, because no file could be read to classify. Green source restored
byte-for-byte (`diff -q`) and the final aarch64 run repeats `pass=188 fail=0`.


---

### R.7 (moved from ROADMAP's status board) — the weston seat chain, the compositor's cursor and console, and the gaps that have since closed

**`start-weston.sh` survives being run twice.** It asks whether a seatd is *answering* rather than whether `/run/seatd.sock` exists (a socket path outlives the daemon that bound it, here as on Linux), removes the stale name before a new daemon tries to bind it, and starts seatd in its own session: the script `exec`s into weston, so a seatd backgrounded there shared the compositor's process group and `^C` on the console — which signals the whole foreground group — used to kill the seat manager along with the desktop.

**A parked evdev reader — direct, `select`, or an `epoll` interest like a compositor's — is woken by the service task when a record lands**, instead of at the next tick; the wait re-checks the queue as it parks, so an event between a failed read and the sleep cannot be lost.

**`--mode gui` keyboard rule, stated exactly.** A keystroke reaches the active console's shell unless a compositor is *both* grabbing the device and holding the screen; that conjunction, not the grab alone, is what takes the keyboard off the shell, so a plain GUI console (nothing has grabbed the device) is typable again — as is the same console after `^A` moves its session off the screen while a stale claim survives (§7.1, `input::service`).

**The pointer composited by the one flusher**, in a host-tested pure function (`crates/gpu/src/cursor.rs`, 10 host tests); `CRTC_X`/`CRTC_Y` steer rather than merely record (`t-drm-props`), and on a device with a cursor queue the host draws the pointer instead - `DRM_CLIENT_CAP_CURSOR_PLANE_HOTSPOT` is accepted and `HOTSPOT_X`/`HOTSPOT_Y` published behind it, and binding or moving the plane posts virtio-gpu `UPDATE_CURSOR`/`MOVE_CURSOR` (§7.4). The software blend remains the no-cursorq fallback.

**The two blobs the property families point at, as pure encoders** in `crates/gpu/src/blob.rs` with 15 host tests — `drivers/drm.rs` is kernel-only, so the bytes a real reader parses had to live somewhere a host can check them. Verified against `edid-decode` rather than only against the module's own decoder, which caught a real bug (a descriptor's first two bytes) (§7.4).

**Gap closed — the aarch64 session environment.** A login shell on the aarch64 image had no `XDG_RUNTIME_DIR` (measured 2026-10-11) and weston started from it stopped at `fatal: failed to add socket`. The files that provide it now ship in the shared `core/` overlay, so both machines' login shells have it (§15.36/§15.37).

**Gap closed — weston's EL0 write fault, and the cursor it was hiding.** With a runtime dir weston used to reach `Compositor capabilities:`, create `wayland-1`, load `desktop-shell.so` and launch both helper processes, then take a genuine EL0 **write** fault one page above its stack pointer (`ESR 0x92000047`, a level-3 translation fault with `WnR` set) that the resolver refused for want of a VMA (§15.36's last note). The desktop now comes up whole: the fault is resolved by `resolve_stack_growth` on the aarch64 EL0 data-abort path (`arch/src/arch/aarch64/vectors.rs`, alongside the COW and anon resolvers), so the push past the stack boundary grows the stack instead of ending the task. What that boot then showed was the pointer never appearing even though the desktop rendered — and two causes were behind it, both now fixed. First, this card's cursor plane had failed to publish the rectangles weston names unconditionally; §7.4 carries the measurement and the fix (the plane publishes `SRC_*`/`CRTC_W`/`CRTC_H` and honours them as identity-or-refuse). Second, and the reason a *correctly bound* plane still drew nothing on a virtualized display: the card refused `DRM_CLIENT_CAP_CURSOR_PLANE_HOTSPOT` while still enumerating the cursor plane, so weston reported `cursor planes: yes`, bound the plane through atomic, and the host - which only draws a virtualized cursor handed a hotspot-correct image over the virtio-gpu cursor queue - showed nothing. The card drove its own software blend into the scanout and never configured the device's cursor queue at all. The fix routes the pointer to the host: the cursor queue is configured when the device has one (probed at bring-up, published as `Card::cursor_q`), the hotspot cap is accepted and `HOTSPOT_X`/`HOTSPOT_Y` are published per-client, and binding or moving the plane posts `UPDATE_CURSOR`/`MOVE_CURSOR` on the cursor queue (`Job::SetCursor`/`MoveCursor`) so the host composites the pointer over whatever frame the guest presents; the software blend remains only as the fallback for a device with no second queue. Pins: `t-drm-props` proves the cap + hotspot enumeration gating, `t-drm` proves an `RMFB` of the cursor's framebuffer takes the plane's binding down (no dangling host resource). **Window confirmation is the remaining step:** the kernel path is complete and gated green on the host and both bare-metal builds, but reading the pointer back on the QEMU window after a `cargo xtask run --mode gui` weston boot is what closes this gap for real, and the no-cursorq fallback branch cannot be exercised on either configured machine (§7.4 names that as a gap).

**Gap closed - niri comes up on the GL machine, and the four answers that stood between `virtio-gpu-gl-pci` and a picture.** Measured 2026-10-14, on the same host, by driving the guest's own shell (`guest-probe7.py` and `-9`: the script the guest runs is a *file* it reads off the 9p share, because a long command line typed into a serial console is delivered only halfway once a compositor takes the console into `KD_GRAPHICS`; its output is written to the guest's own root and read back out of the image with `qemu-nbd` + `debugfs`, because nothing written through 9p has survived a power-off). Every one of the four was found by asking the guest rather than by reading Mesa, and none was where the symptom appeared:

1. **`VERSION` answered `4.0.0`, and Mesa's virgl winsys refuses any major but 0** - `virgl_drm_get_version` returns `-EINVAL` for `version_major != 0`, so the whole virgl path went down before the card's identity was ever asked, Mesa fell back to `llvmpipe`, and a compositor that refuses a software EGL device had no renderer at all. It answers `0.0.0` now, and the minor being 0 is the same honesty: it is the fence-fd feature version, and this kernel's `EXECBUFFER` refuses `VIRTGPU_EXECBUF_FENCE_FD_OUT`, so a card that said 1 there would promise the one thing it then answers `EINVAL` on. Linux answers 0.1.0 because its execbuffer has the fence.
2. **A resource id and the GEM handle were two numbers.** A resource id is a field the guest's *command stream* spells, and it spells it with the handle `RESOURCE_CREATE` answered - but ids came from a `next_res_id` counter that only went up while handles went back into the table, so the two drifted apart at the first released handle and the stream named resources the device had never been told about. `vrend` answered `Illegal resource <n>` and Mesa's render process stopped: no picture, for a reason three layers away from the number that caused it. One number now - the slot `RESOURCE_CREATE` claims *is* the id it puts on the wire, claimed inside one critical section because the device is talked to outside every lock - and the driver's own two resources moved out of the clients' range entirely (`RESOURCE_FB` was **1**, the bottom of the handle table).
3. **`OBJ_GETPROPERTIES` refused the encoder this card itself advertises.** `GETRESOURCES` names `ENCODER_ID` and `GETCONNECTOR` names it back, but the request only knew the connector, the CRTC and the two planes, so the one object with nothing to give was answered `EINVAL` - and to a client enumerating what the card listed, a refusal is not an empty list, it is a card that will not open: `error adding primary node device, display-only devices may not work: DRM access error: Error reading properties on device Some("/dev/dri/card0") (Invalid argument (os error 22))`. It is smithay's `add_props`/`map_props` walking the handles and calling `drmModeObjectGetProperties` on each. The encoder answers with a count of 0 now.
4. **And `VERSION` checked the pointer of a field it had nothing to copy into.** A caller that asked for the lengths and was told zero reserves no room, and hands the second call the pointer an empty `Vec` carries - non-null, and nowhere near a mapping. Linux's `copy_to_user` of zero bytes cannot fault; this card validated the address anyway and answered `EFAULT`, which is what stopped niri *after* it had found the connector and picked a mode: `Failed to query drm driver on device Some("/dev/dri/card0") (Bad address (os error 14))`. Zero bytes is not an address to check now - the same shape `get_resources` already carried for its own zero-length lists.

With all four, on the GL machine, niri's own words: `got render node: renderD128`, `initializing the primary renderer`, `new connector: Virtual-1 "PNP(MPO) MPOS Virtual 0x00000001"`, `picking mode: 1280x800 ... vrefresh: 60`, `putting output Virtual-1 at x=0 y=0`, `listening on Wayland socket: wayland-1`, `listening on X11 socket: :0` - and no `error adding primary node device` anywhere in it. What is left in that log is the guest's, not the card's: no `waybar` in the image, no `org.freedesktop.login1`/`locale1` on the bus, no default xcursor icon. `eglinfo -B` on the same boot answers `OpenGL core profile renderer: virgl (AMD Radeon 780M Graphics (radeonsi, phoenix, ACO, ...))` on the GBM platform - the host's own GPU, where every earlier boot answered `llvmpipe` under two `failed to create dri2 screen` lines - and `kmscube` renders on it for the whole of its 20s window.

**The 2D card gets three of the four and stops on the one it cannot fix.** On it niri now reads properties and loads the primary node, and then says `failed to initialize renderer, falling back to primary gpu: software EGL renderers are skipped` and `no allocator available for device` - which is a true statement about `llvmpipe`, not a card bug, and is why the GL card is what a compositor needs here. Everything except the renderer is now the same on both machines.

**The GL card is the shipped machine now, and the gate is the one boot that overrides it.** On it the sweep is green - `=== SUMMARY pass=170 fail=0`, `mpos-kunit 30 passed, 0 failed` - but QEMU then dies: SIGSEGV at `egl_cleanup` (QEMU's own `ui-opengl.so`) inside the **host's** `libgallium 26.2.4`, during `qemu_cleanup` *after* the guest wrote its debug exit (`coredumpctl gdb`: `#15 ... egl_cleanup (ui-opengl.so + 0x656f)` / `#16 qemu_display_cleanup` / `#17 qemu_cleanup`). A host Mesa teardown crash, not a refusal this kernel could answer, so the gate's insistence on exit 33 reads `-1` and `cargo xtask test` cannot be green on it. So the split is by *who is booting*: `machine.toml` ships the GL card, because a boot a human watches is the one that wants a renderer, and `selftest::boot_tests` overrides it back to the 2D card - the same place, and the same shape, as the vsock bus it already drops - with the reading above carried in the override and in the key's own comment. A run on this host gets `virgl (AMD Radeon 780M ...)` and niri; the sweep gets `-device virtio-gpu-pci -display none` and its exit 33.

Pins, each one held against the kernel that had the bug - a pin that cannot go red is not a pin: `t-drm` for the `VERSION` triple *and* for the zero-room pointer (`got -14, want 0` against the old kernel), `t-virtgpu` for "the resource id **is** the handle" - for a resource a client made and for the one a dumb buffer gets backed with late, the two paths that used to disagree - and `t-drm-props` for the encoder (`got -22, want 0`). One line the GL boot still prints that nobody needs to chase: the suite's own 3D create asks for a cube-map target with `array_size` 1, which is not a legal cube map, and virglrenderer prints `vrend_resource_create, Illegal resource parameters, error: Cube map: unexpected array size 1` - and answers it anyway, so nothing fails. **That line is not noise, and the "nothing fails" was this section's mistake** - see the third measurement below: what it says is that a create the renderer *refused* was answered as success, so the guest holds a handle to a resource the device never made.

**Gap closed - "no picture" was one number a context had not been told about.** The four answers above let niri come up and take `Virtual-1`; it still painted nothing, and the only thing that said why was QEMU's stderr - above niri's own log, three lines of it, three times over:

    vrend_renderer_transfer_iov: context error reported 2 "mpos" Illegal resource 1
    context 2 failed to dispatch TRANSFER3D: 22
    vrend_decode_ctx_submit_cmd: context error reported 2 "mpos" Illegal command buffer 852011

`vrend` resolves a resource **for the context that names it** (`vrend_renderer_ctx_res_lookup`; the context struct's own comment calls its table "resource bounds to this context"), and here a context is one open file description. A command stream that names something its context has not been told about is *dropped* - the whole batch, 852011 bytes of it - over that one number; the batch in this log is the renderer's first, right after `initializing the primary renderer`. Linux keeps a file's context told about its resources at the two moments a file can come to hold one: when it creates one (`virtio_gpu_object_create`, which is `RESOURCE_CREATE_3D` whenever the card has 3D, whatever the target) and when it *opens* a handle to one another file made (`virtio_gpu_gem_object_open` - the only sender of `CTX_ATTACH_RESOURCE` in the host's own `virtio-gpu.ko`, with `virtio_gpu_gem_object_close` sending the mirror). **QEMU forwards exactly that pair and nothing else**: in `hw-display-virtio-gpu-gl.so`, `virgl_renderer_ctx_attach_resource` has one call site - the `CTX_ATTACH_RESOURCE` handler - and both create handlers call `virgl_renderer_resource_create` and return without attaching anything.

This card had one of those three ways wired: `Job::Create3d` attaches, and it is reached only when `target == 4`, the cube map. Mesa's GBM buffers are `PIPE_TEXTURE_2D`, so they took the 2D path - which attached nothing at all, and left the guest's own buffer nameable by *nobody*.

**Measured, because the guest cannot see it.** QEMU answers every submit `OK_NODATA` and discards what virglrenderer made of the stream (`virtio_gpu_virgl_process_cmd`'s submit arm calls `virgl_renderer_submit_cmd` and jumps to the response without reading its result), so the ioctl returns 0 for a batch the host threw away - and a `TRANSFER3D` the host drops leaves the guest's own pages exactly as they were. So `t-virtgpu` reads **pixels**: it creates a `target == 2` resource, maps its pages, writes a marker over them, and submits a one-command stream whose `TRANSFER3D` from the host copies the host's copy of the resource into those very pages. The marker gone is a command that ran; the marker still there is a batch that was dropped. Two claims, one question asked twice: the file that *made* the resource, and a second file that imported its descriptor (`PRIME_HANDLE_TO_FD` then `PRIME_FD_TO_HANDLE` - what a compositor does with a buffer it renders through, Mesa's winsys asking `RESOURCE_INFO` for the imported handle's id and then spelling that id in its own streams). On the kernel before this change **both were red**, each with its own `Illegal resource 2` in QEMU's stderr - including the file that made the resource, which is the statement that nobody could name it.

**The fix is the door every submission passes through.** `EXECBUFFER` resolves its `bo_handles` (it already did, for `ENOENT`, which is Linux's answer for a handle the file does not hold) and hands their resource ids to `attach_resources`, which tells the submitting context about the ones it has not been told about yet; the pairs sent are remembered per context, so only the first stream to name a resource pays a control-queue round trip. The 3D transfers (`TRANSFER_TO_HOST_3D`/`FROM_HOST_3D`, one resource and no handle list) make the same statement for their own request - and the pin's second claim is not a second mechanism: it is the same door answering a file that came by the resource as an imported handle rather than by creating it. Attaching there rather than at Linux's two doors is the bug's own shape: one of the three ways a resource reaches a client's hands was wired, and the door that cannot be missed is the one every submission goes through.

**And the release sends the mirror, which here is not optional.** Linux's `virtio_gpu_gem_object_close` tells the file's context to let go of the object; this card has to as well, for a reason Linux does not have: a resource id here *is* a handle slot, and `virtio_resource_create` claims the lowest free one - so the record "this context has been told about id N" would be a lie the moment a released id came back, and the context would send no attach for the resource that landed on N. `destroy_handle` clears the id out of every context that held it, in the same section that takes the resource out of the handle table, and pushes `CTX_DETACH_RESOURCE` for each of them *before* the unref that follows - push order, so the device never holds a binding to an object it has already let go of. `t-virtgpu`'s third claim is that reuse: create, name, release, create again on the released id, name it from the file whose context was told about the *old* one, and read the pixels.

After all three, the same niri boot that printed three `Illegal resource` lines prints **none** - renderer initialised, connector found, mode picked, `putting output Virtual-1 at x=0 y=0`, `wayland-1` and `X11 socket: :0` listening: the same words as before, with the batch that used to die under them intact. Pins: `t-virtgpu`'s three claims, red on the kernel that had the bug (each with QEMU's line beside it) and green on this one. The control (the file that *made* the resource) is deliberately one of them - "a pin that cannot go red is not a pin" cuts both ways here, because without it a red cross-file claim could not be told apart from a resource that does not exist.

**Gap closed — a framebuffer is the description's object, and it has no properties.** The fifth object this walk asked about turned out to be two facts, and the empty list above was the wrong half of both. Measured whole on a current host first (`docs/notes/probes/probe_drm_fb_owner.c` and `probe_fb_props.c`, Linux 7.2.11):

* **`GETRESOURCES`'s framebuffer list is the open file description's.** A child that made fb 464 read `count_fbs=1` and `ids=464` — its own — while the parent holding a second description read `count_fbs=0`; after the parent made fb 465 its own list read `1`/`465` and the child's stayed `464`. The reason is the kernel's own list: `drm_mode_getresources` walks `file_priv->fbs`, while the crtc/connector/encoder lists are the card's (with the lease filter). This card had walked `st.fbs` device-wide.
* **An fb has no property list, so `OBJ_GETPROPERTIES` on one is `EINVAL`.** The description's own fb, another description's fb, and the same id under `OBJECT_ANY` all answered `errno 22` on the host. A framebuffer's `base.properties` is null, and the mode-object door refuses an object without one. The `width`, `height`, `format` and `modifier` this section once called fb properties are `struct drm_framebuffer` fields; `GETFB2` is the request that reports them.

Served by `get_resources` filtering `st.fbs` on `Framebuffer::owner` — the open file description `ADDFB`/`ADDFB2` already record, and the release path already prunes, so the visibility and the lifetime are one fact — and by deleting the `(OBJECT_FB, _)` arm from `obj_get_properties`, which leaves the `_ => None` that answers `EINVAL`. The niri failure the empty list worked around was the *first* fact, not the second: niri walked the ids `GETRESOURCES` gave it and found **kmscube's** fb 100, an object it may not name; on Linux that id is not in its list at all. The empty list had kept the walk alive by answering for an object that should never have been handed over. Pin: `t-drm`'s four claims — the list answers, the description sees the fb it made, a second description does not, and `OBJ_GETPROPERTIES` on an fb is `EINVAL` — each red on the rule it pins (`docs/uapi/` §5.1 item 68).

**And what is left of niri is niri's own: it commits a framebuffer it never drew into.** Every kernel-side answer it needs is now right — it loads its card, reads properties, picks a mode, creates resources, commits and flips, and the kernel scans out *its own* resource (`virtio-gpu: scanning out the compositor's resource 4`) — and the screen is still black because **that resource has no pixels in it**: `probe-fb-pixels` reads its device copy back through a `TRANSFER3D` and counts zero of 4096000 bytes, in every run. What the instrumented boot then shows, in order of how it was found:

- **Its renderer is on `card0`, not the render node it asked for.** niri's own words are `using as the render node: "/dev/dri/renderD128"`, and smithay's are `Initializing OpenGL ES Renderer native="/dev/dri/card0" platform="PLATFORM_GBM_KHR"` with `GL Renderer: "virgl (AMD Radeon 780M …)"` — a choice on smithay's side (it resolved the render node and then built the renderer on the primary device), and one that still renders through the host's GPU.
- **Its submissions name the wrong resources.** With a per-submission line in `virtgpu_execbuffer` (`ofd`, the resource ids its `bo_handles` named, and the framebuffer the CRTC was on), its only large batch — 11736 bytes, before the CRTC was bound — names resources **1 and 2**, and later ones name 3/5/6; the framebuffer it commits (id 100, resource 4, a client resource the card's own predicate agrees is device-rendered) is named by **one 56-byte `TRANSFER3D` that reads it back from the host** and by nothing that writes to it.
- **And it is not waiting for anything the kernel withholds.** It asks for no flip *event* (the kernel queues none while it runs), and its `debug { wait-for-frame-completion-before-queueing false }` — tried in a config directory of niri's own, the image's config untouched — changes nothing: the buffer is still empty.

So the last step is *niri's* side of the device rather than this kernel's, and the proof is that the same kernel shows **kmscube**'s frame on the same card through the same renderer: a client that renders into a client resource and has the kernel scan that resource out is *exactly* what kmscube does, and its cube is visible. Two named leads for whoever picks it up: the renderer's device (card0 rather than `renderD128`), and whatever smithay does between `next_buffer()` and `commit` on a device whose buffers are all the same card's.

**And one thing seen once and deliberately not chased: `weston` started while `niri` holds the card takes a `SIGSEGV` inside a helper of weston's own.** Two compositors, one card — weston alone brings its desktop up, and after niri it dies in `/usr/libexec/weston-desktop-shell` (or `-keyboard`) with a userspace fault at address `0x28`, the instruction at `rip` being `mov 0x28(%r9), %rax` with `r9` null and page 0 unmapped: a null field in *its* code, not a page the kernel handed out. Recorded with the fault's own words rather than explained — nothing in this pass showed the kernel answering that sequence wrong, and chasing a second compositor's error path is its own piece of work.

**What this pass found that is not this kernel's to fix: a create the renderer refuses is answered as success.** The suite's own 3D create is `target == 4` with `array_size == 1` - a cube map with one face, which vrend refuses (`vrend_resource_create, Illegal resource parameters, error: Cube map: unexpected array size 1`) - and QEMU answers it `OK_NODATA` anyway (its create handlers ignore `virgl_renderer_resource_create`'s result), so the guest holds a handle to a resource the device never made. It is the same *false success* class as the four answers above, one layer lower: this kernel cannot see the refusal, and a caller that named such a resource would get an `Illegal resource` line for a resource the create told it it had. Nothing names that one, which is why the line sat here read as noise; the swallow is QEMU's, and what a guest can do about it is witness an *effect* - which is why the pin above is written in pixels.

**Gap closed - and the frame itself, which took three answers and two mistakes of my own.** With the batches surviving, niri came up, took `Virtual-1`, listened on both sockets - and the window stayed black. What followed was measured at each step rather than reasoned about, and every one of the three real causes was somewhere other than where the symptom was.

**First: the frame was never the guest's to copy.** `probe-fb-pixels` walks the card's own doors (`GETRESOURCES` -> `GETFB` -> `VIRTGPU_MAP` -> `mmap`) and counts what a framebuffer has in guest memory. Before niri, `count_fbs=0` (the kernel's scanout is not a framebuffer - the control); while niri was drawing into its committed 1280x800 framebuffer, that buffer's **4096000 bytes were all zero**. They were never written: Mesa's virgl winsys draws into the device's own copy of the resource (its texture) and its export path hands the guest a handle and *no readback* (`virgl_drm_winsys_resource_get_handle` - flink, KMS handle or PRIME fd, and nothing else). This kernel's presentation was `copy_to_scanout`: the framebuffer's **guest pages copied onto its own scanout resource**, which for every compositor on this card carried black. Linux never copies - `virtio_gpu_cmd_set_scanout` names the framebuffer's own `hw_res_handle` and `virtio_gpu_cmd_resource_flush` repaints it - so now `drivers/drm.rs`'s `client_scanout` answers "whose frame belongs on the screen", the render task presents it with `Gpu::scan_out_client` (SET_SCANOUT + RESOURCE_FLUSH of that resource, **no transfer**: the device already has the pixels), and `flush` gained the hand-back that points the scanout at `RESOURCE_FB` again when the kernel's own frame is the one going up (a compositor's exit leaves the console its screen instead of its last frame). The predicate is the resource's **origin**, not its target or format: `Resource::host_pixels`, true for a resource a client made through this card's 3D-ioctl family on a card that negotiated 3D (the driver behind that call is Mesa's virgl, which draws into the device's copy), false for a dumb buffer (a software rasteriser maps it and stores into the pages) and for an imported dma-buf. `copy_to_scanout` keeps its `fb_fits` check and answers "accepted" without copying for a device-held frame, so every caller that used its answer to accept a flip still does.

**Second: nothing was being drawn at all, and the create command was why.** kmscube - the smallest possible client, one resource and a cube - printed its EGL/GL banner and then, in among its frame counter:

    vrend_check_no_error: context error reported 1 "mpos" Unknown 1282
    context 1 failed to dispatch DRAW_VBO: 22

`1282` is `GL_INVALID_OPERATION` on the *host*, raised by vrend's own use of a resource the guest had described differently - and vrend reports it against the *next* batch it decodes, which is why the line names a command that is not the one at fault (786440 bytes of draws dropped, and nothing on the screen to show for it). The description was wrong because of a rule this card had invented: `three_d = target == 4`, i.e. only a cube map was made with `RESOURCE_CREATE_3D`, and everything Mesa asks for is `target == 2` (or 0). `virtio_gpu_resource_create_2d` is `resource_id`, `format`, `width`, `height` and nothing else, so Mesa's `bind` (render target, depth attachment, vertex buffer), `array_size`, `last_level`, `nr_samples` and `flags` had nowhere to go. Linux's rule is not the target: `virtio_gpu_object_create` picks `virtio_gpu_cmd_resource_create_3d` whenever `has_virgl_3d`. With `three_d = card().virgl` the same kmscube reads, from the guest's side of the device, `device_pixels_nonzero=0` before and `4020654` after (with byte values in gradients - a frame drawn, not a buffer cleared), and the three vrend lines are gone. It also puts the client's transfers on the 3D command, which is Linux's other half of the same rule and the reason the attach fix above is load-bearing for them.

**Third: my own predicate asked for a master, and this card's rule is that an unbound card serves its holder.** With both of those in, niri's own boot still showed no `scanning out` line, so the present step was still choosing the kernel's framebuffer - and a temporary `[dbg]` line in that step said exactly what it was choosing from:

    [dbg] present: painted=false resent=false pending=true client=None master=false scanout=(100, 1280, 800, true, true)

`host_pixels` was true, the framebuffer was there, a flush was pending - and `master=false`. Requiring a master was wrong for the reason `master_ok`'s own comment gives: a presentation request from an *unbound* card is served, "which is what lets a client's first `SETCRTC` land before its seat manager's `SET_MASTER`" - kmscube never calls it at all, and its requests were being accepted all along (`pending=true` is the receipt). What keeps a *lost* master off the screen is not that condition either: its presentation requests are refused from then on, and the console it lost the screen to paints - and a console that painted wins the present step. With the condition gone the same line reads `client=Some((1, 1280, 800))` and the boot prints, twice, `virtio-gpu: scanning out the compositor's resource 1` / `... 4` - kmscube's two double-buffered framebuffers, the frames the device holds, on the display.

**The scanout switch is not the same claim as the host showing the frame — measured 2026-10-29, the first instrument here that asks the host rather than the guest.** A kmscube boot was instrumented from both sides: the render task names the resource it presents, and a QMP `screendump` reads the surface QEMU actually shows, timed by watching the serial for kmscube's own line and taking five captures 1.2 s apart inside its 12 s run.

1. **The device takes the client's frame and refuses none.** With the two change-prints in, a boot logs `virtio-gpu: scanning out the compositor's resource 4` and, as the next line, `virtio-gpu: this driver's own framebuffer is the scanout`, strictly alternating and in equal number (15/15, 24/24, 19/19 across three boots), with `mpos-dbg: presenting scanout … refused` **0** every time and `RESOURCE_CREATE` counts 82/127/121. The alternation is the render task's own frame rule — `painted` is recomputed per frame and "a console that painted wins the present step" — and the line that says which resource is on the screen is *itself written to the sink console*, so the diagnostic dirties the grid it is diagnosing: with those two prints compiled out the same boot logs no such lines at all. The seesaw was the log's own doing.
2. **It is not what the host shows.** Five `screendump`s taken inside kmscube's run (and a dozen more across earlier boots) are pixel-identical to the boot console: 1280x800, `15790` non-black pixels (1.542 %), 65 colours, ink bbox x0-735 y4-428, 88 text rows. So "the driver presents the frame" was measured; "the frame is what the display shows" is a different claim and it does not hold yet.
3. **A correction of what this section said two sessions ago.** The row's "82 `RESOURCE_CREATE` on the wire, no scanout switch" was instrument-limited: that grep asked for `mpos-dbg:` lines while the switch prints under `virtio-gpu:`, so it missed the switches it was looking for. They are there and accepted.

What is left is device-side: the driver's `SET_SCANOUT`/`RESOURCE_FLUSH` encoding (scanout id, rect, resource id) against what QEMU's virtio-gpu does with a virgl resource, read with a host-side instrument (QEMU's own trace for `virtio_gpu_cmd_set_scanout`), because the guest's side says the card was told twice per frame and the card's output says the console is what it is drawing.

**Then the device side was read, and the "pixel-identical screendump" reading turned out to be the instrument's own limit.** Booting the same image with QEMU's virtio-gpu command trace on (`-trace enable=virtio_gpu_cmd_set_scanout -trace enable=virtio_gpu_cmd_res_flush -trace enable=virtio_gpu_cmd_res_create_3d -trace enable=virtio_gpu_cmd_res_xfer_toh_3d -trace enable=virtio_gpu_cmd_ctx_res_attach -trace enable=virtio_gpu_cmd_ctx_create -trace file=…`) makes the wire one number per side, and the numbers say the guest sent exactly what it meant to:

| on the wire | count |
|---|---|
| `set_scanout` to the client's frame (`res 0x4`) | 20 |
| `set_scanout` to the driver's own framebuffer (`res 0x40000004`, `abi::RESOURCE_FB` in `crates/gpu/src/abi.rs:226`) | 40 |
| `res_flush` of the client's frame | 20 |
| `res_flush` of the driver's own framebuffer, whole screen | 257 |
| `res_create_3d` | 212 (ids 1, 2, 4 … plus the context's own) |
| `ctx_res_attach` | ctx 0x1 ← res 1, 2, 4 |

So `RESOURCE_FB = 0x40000004` and the seesaw is exact: 20 client frames, 40 switches back to the console, 257 console flushes between them — the console is painting at ~21 Hz while kmscube runs, and the reason is the render loop's own frame rule, not the device's answer. Every `set_scanout` names scanout id 0, the mode's own rect (1280x800, x 0 y 0) and a resource id the trace shows the card accepting.

**What that does to the earlier claim is a lesson about instruments, not about the driver.** A QMP `screendump` on a `virtio-gpu-gl-pci` console reads the 2D display surface; the frames this card presents are GL scanouts, which are not that surface. So 2 736 `screendump`s taken as fast as QMP answered (0.35 s apart and then back-to-back for 14 s inside kmscube's run) are *all* the same image because they are all the same — the console's own last 2D surface — and they never could have shown a client's GL frame. The "pixel-identical" number (15790 non-black pixels, 65 colours, md5 `249feddd`) is a measurement of the console surface and of nothing else. A host-side instrument for a GL scanout has to be the display itself: `egl-headless` has no surface to read, so the next attempt is a window (`-display gtk,gl=on` on this host's `:0`) captured with `ffmpeg -f x11grab` — tried once and the window did not appear (the X root stayed one colour, 4818-byte PNGs), so that instrument itself is the next thing to establish rather than a conclusion to draw.

What is therefore still open, and now stated as open: whether the 20 client `set_scanout`s are what the host's display shows is **not measured** — the guest side and the command wire both say yes, and no instrument yet in this repo can see the other end.

**The instruments tried for that other end, and what each said (2026-10-29).** Four were built and none of them established a reading, which is worth recording because three of them are traps rather than missing pieces:

1. *QMP `screendump`, single shots and 2 736 back-to-back.* Every capture is the 2D display surface: on a `virtio-gpu-gl-pci` console the GL scanout is **not** that surface, so this instrument can only ever return the console. The pixel-identical captures it produced are a measurement of the instrument, not of the display.
2. *`-display gtk,gl=on` + `ffmpeg -f x11grab` of the X root.* The window maps (the root capture goes from 1 colour to 43) and the guest boot completes and runs kmscube (`kmscube rc=137`, `PROBE-DONE`), but the window's content is 102 non-black pixels of 1 024 000 — effectively black — in 14 captures 0.8 s apart and in the same capture taken before any guest boot. So the capture proves the window exists, not that anything of the guest reached it.
3. *`-display dbus,gl=on` with the dbus trace events.* This boots (kmscube `rc=137`) — plain `-display dbus` is refused earlier (`The display backend does not have OpenGL support enabled`) — but emits **zero** `dbus_*` events: `dbus_registered_listener` 0. The backend sends nothing until a client registers the listener on the D-Bus interface, so the trace is a measurement of "no consumer", not of the scanout. It is the only one of the four whose next step is a piece of software to write rather than an instrument to replace.
4. *Timing arithmetic that reclassifies the single-shot approach.* The client presents ~20 frames in ~12 s (≈47 ms each) and the console takes the screen back ~21 Hz between them, so a 1 Hz sampler looking for a client frame misses ~93 % of the time. The identical single-shot captures are explained by the sampling plan alone and **do not** prove the host never showed a client frame.

**Correction to instrument 2, made the same evening: it was reading the wrong surface.** This host's session is **Wayland (niri)**, and `DISPLAY=:0` is a *rootless* Xwayland: there is no X root window containing the guests' windows, so `ffmpeg -f x11grab -i :0` cannot see a composited QEMU window at all — the 102 non-black pixels were the X root, not the window's content. The instrument that can see it is **`grim`** (the session has it), and the window is addressable through niri's IPC: `niri msg windows` lists it (`Title: "QEMU"`, `App ID: "qemu"`, a tiled 762 x 908 column), and `niri msg action focus-window --id <n>` scrolls the viewport to it. With that instrument, 20 `grim` captures of the whole 1920 x 1200 output at 0.25 s spacing during a kmscube run differ only by ~150 px each (a terminal's cursor), i.e. the QEMU tile's content does not change — consistent with the console surface being what the host sees, and with the paint-gate line (`sink=true claimed=false mux_painted=true`): the console goes on painting while the compositor holds the card. A 4 Hz sampler still cannot resolve a ~47 ms client frame, so this says "the console is what is visible between frames", not "no client frame is ever shown".

**The screen does yield — measured with the handshake a compositor actually performs.** The seesaw (20 client switches against 49 console switches in a 12 s run) was the *fixture's* shape: `kmscube` run as a bare DRM program opens the card and takes master but never puts its console in graphics mode, so `vcmux::master_holds_screen()` stays false and the text console goes on painting — which is what the same program does on a Linux VT. Given the declaration a seat manager makes (`KDSETMODE` with `KD_GRAPHICS = 0x01` on the console — measured from `/dev/tty1` as root, `vtgraphics rc=0`), the console stops painting: the same probe's 14 s kmscube run then shows **7 switches, all at boot**, instead of 49 alternating; the client's frames are the only ones presented after the handshake. Same kernel, same image, same command line — only the one ioctl differs, so the function that yields the screen is the VT handshake and not the display path. (The first two attempts at that probe failed with `EINVAL` because the helper used `KD_GRAPHICS = 0x4`: `<linux/kd.h>`'s value is `0x01`, and the kernel's `crates/term/src/vc.rs` already had it right — the instrument was wrong, not the kernel.)

**What this leaves.** The honest claim is narrower than any of the four instruments: the driver commits the client's frame to the device 20 times (render-task log and command trace), and the device accepts every one (`set_scanout` id 0, 1280×800, resource 0x4). Whether the host's display shows those 20 frames is open, and the next attempt should either write the D-Bus listener that makes instrument 3 say something, or record the X root at ≥20 fps for the whole run and look for the ≈47 ms window rather than sampling for it.

The same subsection carries the two `mpos-dbg` lines the diagnostics added: the presentation refusal (`presenting scanout {resource} refused: {error}`) and the console paint gate (`console paint gate sink={sink} claimed={claimed} mux_painted={mux_painted}`), both of which are what told the two halves apart — on the probe boots the refusal count was 0 in every run and the gate line read `sink=true claimed=false mux_painted=true`, i.e. the compositor owned the card by `master_held()` but the text console could still paint, which is the divergence from Linux named in the commit `956319d`.

**One thing this work paid for that is not about the picture: the console's own input.** Every measurement above was driven by typing one short line into the guest's serial console, and *two of those lines arrived as their first seven characters* - `sh /mnt/share/pin.sh` became `sh /mnt` twice, and the run then did nothing at all while the harness waited for a marker that could not come. What was measured on the way is the shape of it: the same line sent **in one write** arrives whole and runs, while the same line sent two characters at a time with a pause between (a pace *slower* than a person's) is truncated at the same place. A console that drops bytes for being typed slowly is a console bug rather than a probe bug, and it is not this section's: it belongs to the serial line's receive path (§7.1's console work) and is recorded here because this is where it was found, with both logs (`pin-*-session.log`) as the measurement.

What is *not* measured here is still the picture itself: that is the window's, and it is the one step a headless run cannot take. What a headless run *can* say - and now does - is that the device holds a drawn frame for the client, that the scanout names that client's own resource, and that no batch is dropped on the way.

**Gap closed - a second compositor, and the tag that means "the id is what I am naming".** Measured 2026-10-14 on the GL machine, from the guest's own console: `hyprland --i-am-really-stupid` (Hyprland v0.54.3, Aquamarine 0.12.0, apk-installed in the guest) reached `Creating the AsyncResourceGatherer!` and died with `terminate called after throwing an instance of 'std::runtime_error'  what():  CBackend::create() failed!` - and it had written its own log to the guest's root (`/root/.cache/hyprland/hyprlandCrashReport1.txt`, read back out of the image with `qemu-nbd` + `debugfs`, the same instrument as the work above). That log says where, one layer below the message:

    drm: Atomic supported, using atomic for modesetting
    drm: found 1 CRTCs
    drm: found 2 planes
    ERR ... drm: aqPlane->init for plane 36 failed
    ERR ... drm: Failed initializing resources
    ERR ... DRM Backend failed
    ERR ... Wayland backend cannot start: wl_display_connect failed (is a wayland compositor running?)
    CRIT ... Cannot open backend: no allocator available

`36` is this card's primary plane, and it failed in `SDRMPlane::init` - which reads a plane's properties **twice**: once by kind (`getDRMPlaneProps`, `DRM_MODE_OBJECT_PLANE`) and then, for the `type` value it must know before it can call a plane the primary one, through `getDRMProp` - and `getDRMProp` is `drmModeObjectGetProperties(fd, obj, **DRM_MODE_OBJECT_ANY**)`. That tag is Linux saying "the **id** is what I am naming, not the kind": `__drm_mode_object_find` resolves the id in the card's one object table and compares the type *only when the caller named one*. This card matched on the pair, so the tag fell through to the same `EINVAL` a wrong kind gets, `getDRMProp` answered false, and the plane's init returned before it had read a single format - with no line of its own to say so, which is why the failure looked like it was about plane 36's existence rather than about a read of it. The tag is not an Aquamarine quirk: it is how a client reads a property's *value* rather than its shape.

The fix is that resolution, in both object-property doors (`obj_get_properties`, `obj_set_property`): `object_kind(st, id)` answers what an id *is* - the four fixed ids, plus the framebuffers whose ids are the caller's own to allocate - and an id nothing holds is still `EINVAL`, so the tag is a lookup and not a licence.

Pins (`t-drm-props`), each held against the kernel that had the bug: every object read through both doors and compared (`the CRTC/connector/encoder/primary plane/cursor plane answers DRM_MODE_OBJECT_ANY, with its own kind's list`), the `type` **value** read the way Aquamarine reads it, and the two refusals that keep the tag honest - an id no object holds, and a plane's id under the connector's kind. On the kernel before the change **six of the eight were red** (`FAIL: the CRTC answers DRM_MODE_OBJECT_ANY, with its own kind's list`, and its four siblings plus the `type` value; serial log `serial-prefix.log`), and the two refusals were green on both - which is the control: what was missing was a resolution, not a door.

**Gap closed - a framebuffer holds its buffer, so a compositor may release the handle it bound.** Measured 2026-10-14 on the GL machine, with Hyprland past the plane-property gap above and its commits still refused. Its own console said only that something was refused, four times:

    mpos-dbg: EINVAL from fb_fits_at fb=100 fit=1280x800 ...

and the reason is not in that line, because three separate conditions refuse a framebuffer there. So the line was made to carry the judgement whole, and the run that read it back was driven the way the earlier rounds are: `cargo xtask run --mode terminal`, the script a **file the guest reads off the 9p share** (`sh /mnt/share/hypr.sh`), the answers written to the guest's own root with a `sync` behind each step, and read back with `qemu-nbd --read-only` + `debugfs`. One instrument was fixed on the way and it is the reason the first attempt found nothing: the harness **read the console throughout** the compositor's life, because the previous round left the pty unread through a plain `sleep` while the compositor was printing - the diagnosis *is* the kernel's own lines, and they arrive in exactly that window.

What the line then said, in one refusal:

    fb=100 fit=1280x800 programmed=1280x800 advertised=(1280, 800) mode_blob=Some(1)
    test_only=true fb=(handle,width,height,pitch,bpp,format)=Some((11, 1280, 800, 5120, 32, 875713112))
    handle_live=false

The framebuffer is **exactly the mode's size** - 1280x800 at 32 bpp, pitch 5120, `XR24` (`875713112` is the fourcc in the uapi's `('X'<<0|'R'<<8|'2'<<16|'4'<<24)` spelling) - so the geometry is not the problem and neither is the format. The only failing condition is `handle_live=false`: **the handle the framebuffer was made from no longer names a buffer.** `test_only=true` three times and `false` once is Aquamarine's own sequence (a test commit, then the real one), both refused; the guest's own probe agreed from the other side (`probe-fb-pixels`: `fb[0] id=100: 1280x800 handle=11: MAP refuses: -2`, while the same probe had read niri's live `handle=4` in the runs above).

Why the handle was gone is a fact about the idiom, not about Hyprland: Mesa's GBM allocator and Aquamarine make a scanout buffer, bind it with `ADDFB2`, and then **release the handle** - the framebuffer is all the kernel needs to flip it. Linux's `drm_framebuffer_init` takes a reference on the GEM object for exactly that reason: the file's handle is one holder of the object and the framebuffer is another, and `drm_gem_handle_delete` drops only the handle. This card's framebuffer was a *record of a handle number*, and `destroy_handle` took the buffer out of the table with the name - so the id stayed listed by `GETRESOURCES` while every commit naming it was refused, which is a compositor with no picture and nothing to read. niri escaped it only because Mesa's virgl winsys keeps its handle open, which is why the same kernel has been showing niri's and kmscube's frames all along.

The fix makes the two questions different ones. The handle is the client's **name**; the buffer is the object. `Dumb` grows `fb_refs` (one per framebuffer, taken in `insert_fb` and given back by `drop_fb_hold` - on `RMFB` and on the description closing, the two doors a framebuffer leaves by) and `handle_closed` (the name is gone, the buffer is not). Every request that takes a *handle* now asks `handle_names_buffer` and refuses a released name - `MAP`, `WAIT`, `RESOURCE_INFO`, both transfers, a submit's `bo_handles`, `PRIME_HANDLE_TO_FD` - which is Linux's answer for a handle its file no longer has, while the framebuffer keeps reading the buffer straight out of the table. The device's teardown (`CTX_DETACH` mirror, then `Unref`) moved with the buffer to its **last** holder, through `take_buffer`/`tell_buffer_gone`, because a resource the host is still scanning out must not be unref'd while the name goes - and the host cursor's own teardown is deliberately *not* taken down by the release: the binding belongs to the framebuffer, which is still there, and its own release is what takes it down.

Pins (`t-drm`), each held against the kernel that had the bug - and the claims run **before** the magic handshake, which is itself a measurement (see below): a dumb buffer and a `RESOURCE_CREATE`d one are both bound, their handles released, and then the framebuffer is *driven* (`the framebuffer is still driven - the buffer outlived its name`, `and it still flips` and its completion, `the resource-backed framebuffer drives as well`); the name being gone is the other half (`GEM_CLOSE refuses the name it has already released`, `VIRTGPU_MAP refuses the released name`); and the hold is visible through the one request that can see it, because `RESOURCE_CREATE` lands on the **lowest free handle** (`and it does not take the name the framebuffer is holding`, and then, after `RMFB`, `and it lands on the name the framebuffer was holding`). On the kernel before the change **five of them were red** - every drive claim with `(got -22, want 0)`, and both slot claims (`got 3, want 2`) - while the controls stayed green on both: `GETFB still answers for it`, the released name refused twice, and no map for it (serial log `serial-held-reverse.log`). With the fix: 170/170, kunit 30/30, exit 33.

**And one thing the new claims measured by landing in the wrong place, recorded rather than chased.** Written where they were first written - after the file's `SET_MASTER` - every *presentation* claim came back `EACCES`, while `GETFB`, `GEM_CLOSE`, `CREATE_DUMB` and the whole `VIRTGPU_*` family were served: the card had been **revoked**, and the branch is `master_ok`'s second one (`!vcmux::holds_screen(vc)` → `revoke()`), not a missing authorisation - `is_authorized` already accepts the master itself (`is_master(ofd) || AUTH_OFD.contains(ofd)`). In a headless sweep there is no virtual console on the screen, so a holder that takes the master with `SET_MASTER` locks *itself* out of presenting; on Linux the master is allowed by `drm_is_current_master` regardless. Nothing on the compositor path hits it (Hyprland's commits reached the framebuffer check, i.e. past this gate), and no claim in this file presented after `SET_MASTER` before now - so it is named here with the measurement and left alone rather than changed without one. The claims moved above the handshake, where an unbound card serves its holder, which is the state the rest of the file's KMS claims already relied on.

**Gap closed - `GETCRTC` reports the mode the scanout drives, and the difference is what makes a compositor modeset at all.** Measured 2026-10-14 on the GL machine, on the guest's own console, with the handle gap above fixed and Hyprland still refusing to appear:

    virtio-gpu: host wants 1910x1135; still driving 1280x800 until a compositor commits it
    mpos-dbg: EINVAL from fb_fits_at fb=100 fit=1280x800 programmed=1280x800
              advertised=(1910, 1135) mode_blob=None test_only=true
              fb=(handle,width,height,pitch,bpp,format)=Some((11, 1910, 1135, 7640, 32, 875713112))
              handle_live=true

Three things changed from the round before, and each one closes a door on a guess. `handle_live=true` says the framebuffer-holds-its-buffer fix holds. The framebuffer is now **1910x1135**, the size the host is asking for, so the buffer is not stale. And `mode_blob=None` is the fact the whole reading turns on: a first enable of an output carries the CRTC's `MODE_ID` - Aquamarine computes `data.modeset` from the committed state and a modeset is what puts the blob in the request - while a **page flip does not**. Four `test_only=true` then the real ones, all without a mode, is a compositor that believes the output is already configured at 1910x1135 and is only pushing frames through it; and each frame was refused because the scanout was still programmed at 1280x800.

Why it believed that is in Aquamarine, and the source says it plainly. `SDRMConnector::connect` takes the CRTC's current mode from `getCurrentMode()`, which reads the CRTC's `MODE_ID` **property value** and falls back to `drmModeGetCrtc` when that value is unset - `GETCRTC` on this card - and then walks `connector->modes`, calling `output->state->setMode(aqMode)` **only for a mode that `memcmp`s different** from it. This card listed one mode, the host's new size, and answered `GETCRTC` with that same size, so nothing differed and `setMode` was never called: the one commit that would have driven the scanout to 1910x1135 was the commit the comparison suppressed. The compositor locked itself out through a lie in a *read*.

The lie was in `get_crtc` alone - it answered `advertised_mode_dims()` where every other use of that function is about what the connector *offers* (`GETCONNECTOR`'s mode list, the `EDID`, `mode_fits`). A CRTC reports what it is driving; the two sizes are the same number except in the window between the host asking for a new one and a compositor committing it, which is the window `resize_to`'s own comment already described - the code just did not keep the promise in the one door that answers "what mode is this CRTC at". `get_crtc` now answers `programmed_mode_dims()`, the scanout's own geometry, so the offered mode and the driven mode differ exactly when they really do differ, and a compositor that wants the new size says so. Nothing else moved: `mode_fits` accepts both sizes, which is what lets a commit that keeps the geometry pass as before.

**The pin is a boot self-test, and it is the only shape that can carry this claim.** No user program can reach the state: `desired` - the size the host is asking for - has exactly one writer, the display event, and no ioctl spells it. Nor can the gate's own boot reach it: the two sizes are read from `GET_DISPLAY_INFO` in the same call at boot (`VirtioGpuDev::install`), so they start equal, and they come apart only when a **host window** changes shape underneath a running machine - which the sweep and every probe in this file have no way to do, because a test boot is windowless (`-display none`) and no event is ever raised. So the kernel carries it: `src/drivers/drm/kunit.rs`, a suite whose case writes the asked-for size into the field the display event writes, calls the door, and asks which size came back. It needed one thing of the harness - a phase that says "the display card is open and its render task is running", because the card's owner is a *task* and the card is therefore up a step after `Phase::Vfs` rather than with the other devices - and `Phase::Display` is that step, fired in `flow.rs` where the card is spawned, whether or not a card was found (a machine with no card reaches the same step, and its case reports rather than passing silently, which is the shape the block suite already uses for a clock that cannot see a masked window).

Held against the kernel that had the bug: the switch to `advertised_mode_dims()` in that one line makes the case report **`GETCRTC reported 1910x1135: the scanout is driving 1280x800 while the host is asking for 1910x1135`** and the boot's tally go from `30 passed, 0 failed` to `30 passed, 1 failed` - with all 170 user tests still green, so the red is this case and nothing else (serial log `serial-crtc-reverse.log`). With the fix: 170/170, kunit 31/31, exit 33.

**Left unmeasured, and named so the next round starts here: the vrend object errors in that same run.** After the refusals, the same console carried

    got error from kernel - expect bad rendering 2
    Dropping rendering due to missing shaders: mpos
    vrend_set_single_sampler_view: context error reported 2 "mpos" Illegal handle 52
    vrend_object_bind_blend: context error reported 2 "mpos" Illegal handle 46
    context 2 failed to dispatch DRAW_VBO: 131

which is vrend failing to find *objects* - sampler views, blend states, shaders - in the context that is drawing. Their shape says the objects were never created rather than created and dropped: a create is a `CREATE_OBJECT` command inside a submitted stream, and vrend abandons the **rest of a batch** when it hits a command it cannot dispatch, so one un-attachable id early in a stream would take every object created later in that same stream with it. What is *not* yet measured is which of the two it is - a batch vrend refused, or a create that never reached it - and the reading that would settle it does not need a compositor: a submit of a hand-built stream, one `CREATE_OBJECT` and then a draw that names it, under the same context the compositor uses. It is left unmeasured because the run above cannot separate the two, and because a compositor whose commits are accepted may not walk this path at all - the errors arrived *after* the first refusal, in the stretch where Aquamarine was already reporting a broken render, so the next run on this kernel is what decides whether this family survives the fix.



**A handle is a name the *file* holds, and that is what kept the compositor black.**

The vrend object errors the round above left unmeasured were not a second bug and
were not about objects being dropped. That line is **Mesa's** - not Hyprland's and
not Aquamarine's: `strings libgallium-26.2.4.so`, dumped out of the guest's own
`/usr/lib` (44 MB, one hit), is where it lives, and it sits in the virgl winsys'
submit path beside `failure to add relocation` and `waiting got error - %d, slow
gpu or hang?`. The number it appends is the errno of the `DRM_VIRTGPU_EXECBUFFER`
that failed, and the errno was `2` - **`ENOENT`**. Mesa marks the winsys failed on
it and drops all rendering, which is the black screen on *both* compositors and
which is why nothing about it moved when the mode and framebuffer work landed.

The card's only `ENOENT` on that road is the `bo_handles` loop in
`virtgpu_execbuffer`, and it answers one number for three states. So the loop now
names the state (this round's `mpos-dbg: EXECBUFFER refused: handle {h} - {why}`,
and it carries the open file description), and one boot answered it:

    EXECBUFFER refused: handle 38 - the name was released and a framebuffer is holding the buffer (num_handles=10, bytes=5176, ofd=...3914384)
    EXECBUFFER refused: handle 39 - the name was released and a framebuffer is holding the buffer (num_handles=10, bytes=5176, ofd=...3914384)

The PRIME traces from that same boot are the whole story, and there are **three
file descriptions** in them:

    PRIME export <- handle 9   (ofd=...21702800, ino=37632)
    PRIME import -> handle 39  (ofd=...3914384,  ino=37632, reused=false)
    PRIME import -> handle 39  (ofd=...3912848,  ino=37632, reused=true)
    name 39 released           (ofd=...3912848)
    EXECBUFFER ... handle 39   (ofd=...3914384)    <- refused ENOENT

**Linux's handle table is per `drm_file`; this card's was per card.** The import
of a dma-buf this card had exported answered the *exporting* handle (the `prime`
records are keyed by `ino` and the dedup is global), so a second file came away
naming the very number a first file was already using - and then that second file
did the thing Linux tells clients to do: `ADDFB` the buffer, `GEM_CLOSE` the
handle, and keep flipping the framebuffer. On Linux that takes the *caller's* name
away and nothing else (`drm_gem_handle_delete` drops one handle out of one
`drm_file`; the object lives while a framebuffer or another file's handle
references it). Here one flag said "released" for the whole card, so the first
file's own name died with it, and every batch it submitted came back `ENOENT`.
The import also left the buffer with no device resource of its own (`resource:
None`), so the alias was the only thing that had made it nameable at all - which
is why the second file's import was `reused=true` and had to *stay* that way.

The fix is the fact, not a flag: `Dumb.handle_closed: bool` became
`Dumb.holders: Vec<u64>` - one entry per open file description that names the
buffer - written by the create or import that hands a handle out
(`Dumb::named_by`), removed by `GEM_CLOSE` for the caller alone, and freeing the
buffer only when it is the last name *and* no framebuffer holds it. An import that
finds the `ino` already known now adds the importing file's own name to the object
instead of handing back somebody else's, and the `prime` records are dropped with
the **object** (`take_buffer`) rather than with the name, so a later import still
finds the buffer after every name is gone - which is what a dma-buf descriptor
promises on Linux.

**The pin lives in `t-prime`, and where it lives is part of the measurement.**
The claim was first written into `t-virtgpu`'s second-file block - the same shape,
and the file whose subject it is - and the gate went green **on the kernel with
the bug still in it**. The reason is in that program's own output: the sweep's
card is a `virtio-gpu-pci`, its `3D_FEATURES` is 0, and the whole second-file
region sits in the 3D tail that a card without virgl never reaches (`ok: EXECBUFFER
is ENOSYS - there is no context to submit to` and then straight to `PASS`). The
claim has to run on either card, so it went to `t-prime`, which walks the same
PRIME road on a 2D device: a second file opens `renderD128`, imports the
descriptor, and gives its name back. Held against the kernel that had the bug, the
boot reports

    ok:    a second file imports the same descriptor
    ok:    and gives back the name it was given
    FAIL:  while this file's own name still stands (got -2, res 0, want 9)

- the two `ok:` lines are the control, green on both kernels, and the red is the
fix's own behaviour - with `=== FAIL t-prime` (169 of 170) and the kernel's own
suites still 31/31. With the fix: `ok: while this file's own name still stands
(got 0, res 9, want 9)`, **170/170, kunit 31/31, exit 33**.

And the compositor is the end-to-end reading, on a headless GL machine with the
fixed kernel: `got error from kernel - expect bad rendering` appears **zero**
times, there is no vrend error of any kind, and the framebuffers the compositor
made hold real pixels in their device copies

    fb[0] id=100: 1280x800 handle=10 device_pixels_nonzero=4096000 first=Some(0) some_bytes=[17,21,34,37,53,108,181,255]
    fb[3] id=103: 1280x800 handle=11 device_pixels_nonzero=4089188 ...
    fb[4] id=104: 1280x800 handle=9  device_pixels_nonzero=4096000 ...

where the round before had `MAP refuses: -2` and `guest_pages_nonzero=0` on all of
them - and the presentation door is carrying them, 154 times each:

    virtio-gpu: scanning out the compositor's resource 9 / 10 / 11

**Left unmeasured, and named so the next round starts here.** A gate still asks
"does *some* file hold this name" (`!holders.is_empty()`) rather than "does *this*
file", because only `GEM_CLOSE`, the import and the export have the open file
description in hand; a file that released its own name can therefore still use the
number while another file holds it, where Linux would answer `ENOENT` from its own
handle table. No client does that - a client that released a handle does not use it
again, and the compositor's whole idiom is the opposite - and the `ok:` control
above is what the difference looks like from the outside. `handle_names_buffer` has
two callers, so making it per-file is a small change when a reading wants it; it is
recorded here rather than guessed at.

## The desktop boot's black screen after a host resize - the card answered a size it was not driving

Measured 2026-10-14 on the first machine's GL card, a window opened at 952x1135
(that is the size the window manager gave it) against a card booted at 1280x800.
The kernel had been narrating the whole failure once per frame, and the line reads
like a size complaint:

    mpos-dbg: EINVAL from fb_fits_at fb=100 fit=1280x800 programmed=1280x800 advertised=(952, 1135) mode_blob=None test_only=false fb=(handle,width,height,pitch,bpp,format)=Some((10, 952, 1135, 3808, 32, 875713112)) handle_live=true     x461

Three things in it are load-bearing, and each is a measurement. The framebuffer is
**952x1135** - the size the host asked for, not a stale one. It is refused for not
fitting **1280x800**, and `programmed` says the card believes it drives 1280x800.
And the same boot's own log says what the device is *actually* pointed at:

    virtio-gpu: scanning out the compositor's resource 10

so the screen *was* at 952x1135 - the compositor's own resource. The card had two
answers to "what size is the screen", and the wrong one won.

Where the two answers live: `dims()` reads the `Scanout` struct, which only
`resized()` writes - and `resized()` is called from the **resize** path
(`render.rs::resize_to`) alone. A compositor's resource is presented through
`render.rs`'s present step, which calls `Gpu::scan_out_client(resource, width,
height)`: the size is in hand there and was never recorded. `programmed_mode_dims()`,
`GETCRTC` and `fb_fits_at`'s ceiling are all built from `dims()`, so all three went
on answering the private framebuffer's geometry while the device scanned out a
bigger resource.

What made that fatal is the compositor's own startup, and it is the reading §二
turned on: `SDRMConnector::connect` takes `getCurrentMode()` - the CRTC's `MODE_ID`
blob if it is set, `GETCRTC` otherwise - and calls `setMode` **only for a mode whose
`drmModeModeInfo` `memcmp`s different** from it. A raw-ioctl probe run from the
guest's own console, with the compositor killed, printed both doors at once:

    GETCRTC: mode_valid=1 mode=1280x800 1280x800 clock=61440 fb_id=100
      MODE_ID = 1
      MODE_ID blob 1: 68 bytes, 952x1135 clock=64831 name=952x1135
    getCurrentMode takes the MODE_ID blob path (value 1)
    connect(): connector 952x1135 vs current 952x1135 -> memcmp EQUAL -> setMode NOT called

The compositor believed the output was already at 952x1135 - which, on the screen,
it was - so it sent no mode commit, and every frame it did send was judged against
1280x800 and refused. The probe could also do by hand what the compositor had not:
an atomic commit of `ACTIVE` + `MODE_ID` came back `rc=0` and moved `GETCRTC` to
952x1135, at which point the refusals stopped - the measurement that named the
field.

The fix is one invariant: **the size the card reports as driven is the size of the
resource it is presenting.** `VirtioGpuDev` keeps a `presented` field; the present
step sets it with `presenting_client(width, height)` when it points the device at a
client's resource, and clears it with `presenting_own_framebuffer()` when the screen
goes back to the driver's own buffer; `driven_dims()` returns it ahead of the
private framebuffer's geometry. `drivers::drm`'s `programmed_mode_dims()` answers
`driven_dims()`, so `GETCRTC` and the fit check follow it. `dims()` itself still
reports the private framebuffer - that is what `/dev/fb0`'s block and
`FBIOGET_VSCREENINFO` are about.

Counterfactual, both directions, same machine and same compositor: with the old
reading, **461** `fb_fits_at` refusals in one run and no picture; with the new one,
**0**, and the compositor's resources cycling in the scanout
(`scanning out the compositor's resource 10/11/9/10/...`). The probe agrees on the
new state: `GETCRTC: mode=952x1135` where it had said 1280x800.

The pin is in the boot self-test rather than in a `t-` program, and the reason is
the same one that put the `GETCRTC` case there: the *state* this is about - a
compositor's resource on the screen - is what a compositor's hold on the card
creates, and the render task consults `client_scanout()` only when the console is
not painting. A console-owned test boot therefore shows the driver's own
framebuffer, and `drm::kunit`'s `the_crtc_reports_the_resource_on_the_screen` puts
the field where the render task would put it and asks the door for the answer (half
the driven size, retried, because the render task repoints the scanout on its own
beat). A first draft put the claim in `t-drm` and the aarch64 sweep caught it:

    FAIL:  GETCRTC reports the size of the resource on the screen (width) (got 1280, want 96)
    FAIL:  ... and its height, not this driver's framebuffer's (got 800, want 96)

- which is the gate saying that a claim about a compositor's state cannot live in a
program that never has one. Recorded (with the gate) as `15-boot-flow.md` §15.39.

## A session's own two prerequisites, and what the GL card answers on it — the pixman probe the plan named is a dead end

Measured 2026-10-18 on this host, the first machine, `cargo xtask run --arch x86_64 --mode terminal`
with a root shell on the serial line, against the image baked 2026-10-17 00:59 — 25 commits behind
`HEAD`, and every card fact below is one that image carries: the whole GL-card thread this section
ends on (the devpath, the resource/handle and `VERSION` fixes) landed on 2026-10-13..15, before it.

**Two prerequisites stand between a session and a boot on a host in this state, and neither is
written down here yet.** The host's **running** kernel has no `nbd` — `uname -r` says
`7.2.9-arch1-1` while `/lib/modules` carries `7.2.11-arch1-1`'s — so `qemu-nbd` cannot be attached
and `run`'s privileged refresh stops early, verbatim: `modprobe: FATAL: Module nbd not found in
directory /lib/modules/7.2.9-arch1-1` / `Error: nbd is not registered in /proc/devices` /
`Error: The privileged part of the build failed`. And `qemu.vsock = true` makes the first machine's
wiring attach `vhost-vsock-pci,guest-cid=3` **unconditionally**, so QEMU refuses to start at all:
`Could not open '/dev/vhost-vsock': No such file or directory` (this host's node is a stale one
renamed aside; the *second* machine's arm asks before attaching — `qemu.rs`'s
`Path::new("/dev/vhost-vsock").exists()` — and `machine.toml`'s key documents itself as the switch
for the first). The session booted by touching the image's stamp and turning the vsock key off for
the length of it, and `xtask` said what the stamp move costs: `run: warning:
.../mpos-uefi-x86_64.img predates .../mpos — it boots the code from before that build, which will
look like a fix that changed nothing.` Neither prerequisite blocks `cargo xtask test`, whose payload
does not ride the installed image; what they block is a session with the Alpine root.

**What the card answers — the part the plan had wrong.** On this boot the GL card is Mesa's, not
llvmpipe's:

    virtio-gpu: 1280x800, 4000 KiB at /dev/fb0
    virtio-gpu: virgl=1 context_init=1 cursorq=1 capsets=2 cached=2 mask=0x6
    OpenGL core profile renderer: virgl (AMD Radeon 780M Graphics (radeonsi, phoenix, ACO, DR...))
    OpenGL core profile version: 4.3 (Core Profile) Mesa 26.2.4

and `weston` comes up whole on it — `Using GL renderer`, `cursor planes: yes`, `Output 'Virtual-1'
enabled with head(s) Virtual-1`, `Loading module '/usr/lib/weston/desktop-shell.so'`, both helpers
launched — where this section's earlier boots had `llvmpipe` under two `failed to create dri2
screen` lines. That `cursorq=1` is the token the pointer item wanted, and the card stops churning
once it is idle: the 39 `RESOURCE_CREATE` lines of its startup are all the session produced (0 more
over the next 20 s). The sysfs shape libudev reads is Linux's too, measured in the guest:
`/sys/class/drm/card0` resolves to `/sys/devices/pci0000:00/0000:00:04.0/drm/card0`, `card0/device`
to the function, `device/vendor` is `0x1af4` and `device/device` `0x1050`, `device/subsystem`
reaches `../../../bus/pci`, and `udevadm info -a -n /dev/dri/card0` walks up to
`SUBSYSTEMS=="pci" / DRIVERS=="virtio-pci"` carrying both ids — so the parent walk the devpath fix
was for really does resolve. `/sys/dev/char/226:0` also resolves to the card and its `device/drm/`
lists `card0` and `renderD128`, which is the directory libdrm's render-node lookup
(`drmGetRenderDeviceNameFromFd`) opens. **One attribute is worth a second look**: the function's
`enable` reads `0` where Linux's reads `1` for a device whose memory decoding is on.

**The plan's next step for the display path is a dead end, and this is the measurement that says
so.** The roadmap's item 4 read "boot a wlroots compositor on `WLR_RENDERER=pixman` and read what it
says; it is the cheapest way to find what the analysis has wrong". On this image it stops before it
renders anything:

    WLR_RENDERER=pixman sway
    00:00:00.041 [ERROR] [wlr] [render/allocator/allocator.c:168] Failed to create allocator
    00:00:00.041 [ERROR] [sway/server.c:306] Failed to create allocator

The image carries `wlroots0.20-0.20.2-r1`, and the *same binary with its default renderer* gets past
that line (to the different failure below) — so what refuses here is the pixman renderer: it is the
one with no allocator for `wlr_allocator_autocreate` to hand back. A probe that cannot reach the
renderer measures nothing about it.

**And a wlroots compositor still does not come up here, for a reason that is not the renderer.**
`sway 1.12` on the same boot, with the DRM backend and with `WLR_BACKENDS=headless` alike:

    00:00:00.128 [ERROR] [sway/ipc-server.c:106] Unable to bind IPC socket

> **Re-measured 2026-11-01: the failure above no longer reproduces, and the wlroots family comes up
> headless.** `apk add sway` inside the guest (`sway 1.12-r0`, `wlroots 0.20.1`), then
> `WLR_BACKENDS=headless sway --debug`: the headless backend creates, EGL opens on
> `/dev/dri/renderD128` and then `/dev/dri/card0` (`EGL driver name: virtio_gpu`, DMA-BUF formats
> enumerated with `LINEAR` and `INVALID` modifiers), the output `HEADLESS-1` is created and
> arranged (`Usable area for ws: 1280x720`), a transaction commits, scan-out enables, and
> `sway/ipc-server.c:196` accepts two clients (`fd 23`, `fd 27`) which disconnect at shutdown - the
> log is 867 lines and ends with `Shutting down sway` when the probe's timeout ends it. So the
> `Unable to bind IPC socket` line was a shape of that session, not of the IPC socket: the same
> boot's own probe (`ipc.c`) binds an abstract `sway-ipc.<pid>.<uid>.sock` name,
> a filesystem path, and the blocking variant of each - `0` on all three, exactly as Linux 7.2.11
> answers them.
>
> The **DRM** backend is the open half: `WLR_BACKENDS=drm WLR_RENDERER=gles2 sway --debug` printed
> **nothing at all** in 20 s (the log holds only the timeout's `Killed`), so it stalls before its
> first log line - a startup wait, and `strace -f /usr/bin/sway` on that run is the next
> measurement. The old `user #PF at 0x4` NULL dereferences did not recur in either run.

> **Re-measured 2026-11-01 (item 178), after a private file mapping became fault-backed
> (§10.15, item 177): the DRM backend starts.** The same probe shape, same image, same QEMU line
> (`aa-sway2.start`, `XDG_RUNTIME_DIR=/run/xdg`, `WLR_BACKENDS=drm
> WLR_RENDERER=gles2`, 40 s timeout): the log is **960 lines** and the session gets all the way to a
> live compositor - `Sway version 1.12` / `wlroots 0.20.1`, EGL opened on `/dev/dri/card0`, `ADDFB2
> modifiers supported` (`backend/drm/drm.c:133`), a GBM buffer allocated `1280x800 XR24 modifier
> LINEAR` (`render/allocator/gbm.c:118`), a test commit prepared with explicit modifiers
> (`wlr_output_swapchain_manager.c:164`), the output `Virtual-1` enabled, three transactions
> applied, and `sway/ipc-server.c:196` accepting clients. The stalling `mmap` was the whole
> twenty-second silence: that earlier run's `strace -f` has the time between the entry and the
> return of one `mmap(NULL, 189906944, PROT_READ, MAP_PRIVATE)`.
>
> **The next wall is scan-out's dma-buf, and the log names it**: the client buffer reaches the
> renderer but the connector cannot import it -
>
>     [DEBUG] [wlr] [backend/drm/fb.c:147] Failed to get DMA-BUF from buffer
>     [DEBUG] [wlr] [backend/drm/drm.c:792] connector Virtual-1: Failed to import buffer for scan-out
>
> repeated for every commit (five times in four seconds), with `[DEBUG] [render/egl.c:189] EGL
> DMA-BUF format modifiers unsupported` earlier in the same run. The framebuffer path `kmscube`
> and the paint gate exercise works; the path a *client's* GBM buffer takes does not. `fb.c:147` is
> `drmPrimeHandleToFD` on the buffer's handle - the next door to measure, with the errno recorded
> the way §7.9's uevent counters record theirs. The teardown then prints `[ERROR] [wlr]
> [backend/drm/fb.c:223] Failed to close FB: Not a tty`: an `ioctl` on the DRM fd answered `ENOTTY`
> where wlroots expected the rmfb call to answer 0 - a second shape to measure once scan-out's
> import is served.

The line carries no `: <strerror>` suffix — what `wlr_log_errno` appends when it has one — and the
sequence it stands for is `unlink` of a stale path then `bind` of
`$XDG_RUNTIME_DIR/sway-ipc.<uid>.<pid>.sock` (`/run/user/0` exists, root, mode 0700). So the next
measurement is that errno, from `strace -f /usr/bin/sway` — the image has `strace`, and the
`/root/*.log` files beside it are an earlier session's own. Each of the same runs also takes a
user-mode page fault at address 0 and *survives* it:

    user #PF at 0x4 code=PageFaultErrorCode(USER_MODE) rip=0x7e49c621b680
    PFDIAG page=0x0 NOT MAPPED task=18 rip=0x7e49c621b680 mapped=[0x0..0x1000) bytes=[44, 8b, 46, 04, 89, c2, 31, c0, 41, 39, c0, 7e, 17, 48, 8b, 4e]
    user #PF at 0x8c code=PageFaultErrorCode(USER_MODE) rip=0x7d54933974a4
    PFDIAG page=0x0 NOT MAPPED task=38 rip=0x7d54933974a4 mapped=[0x0..0x1000) bytes=[8b, 85, 8c, 00, 00, 00, 31, db, 85, c0, 0f, 89, e5, 00, 00, 00]

The bytes name the accesses — `mov r8d, [rsi+4]` with `rsi` 0, and `mov eax, [rbp+0x8c]` with `rbp`
0 — and `mapped=[0x0..0x1000)` is the empty run around the hole rather than a VMA at zero, so both
are plain NULL dereferences of a pointer some call answered 0 for. The tasks are still alive
afterwards (`pgrep` finds the same pids), which is this kernel's own path for a task that installed
a `SIGSEGV` handler — report, `send_signal(11)`, return — so which caller answered 0 is not yet
named. The two instruction sites are the lead, and they recur (a third run, `rip=0x7dc7095aa680`,
the same `0x4` access at a different ASLR base).

**The control channel is wired now, and what it answered** (2026-10-18, the same day: `xtask`'s
`qemu.rs` binds `build/<arch>-9p-share/qmp.sock`, `server=on,wait=off`, the console socket's shape).
`info mice` names the machine's pointers — `Mouse #2: QEMU PS/2 Mouse` and `* Mouse #4: QEMU Virtio
Tablet (absolute)`, the tablet being the *active* one — and `input-send-event` moves it: two `abs`
events per position (this QEMU's schema wants `{"axis": "x"|"y", "value": …}`, one axis per event)
are answered `{}`. So *driving* a compositor's pointer from a session is solved.

**Reading it back is not, and the obstacle is QEMU's.** `screendump` answers
`GenericError: no surface` on *both* display backends this tree wires for the GL card —
`egl-headless` (terminal mode) and `sdl,gl=on` (mirror) — because a GL-accelerated scanout lives in
a texture QEMU's dump path does not expose. A readable surface needs a **non-GL** display: the 2D
card (`sdl` without `gl`), VNC, or a host-side capture of the window. Which of those also exercises
the cursor queue is a *question and not an answer*: weston on the 2D card renders with llvmpipe
(measured, §7.4's earlier rounds), but whether its pointer takes that card's cursor queue or the
software blend is what the card's own `cursorq` token would say — and the quotes above elide that
token for the 2D card, which is the first thing a 2D-card boot should read.
 Two session facts beside it: an SDL window **grabs the session's pointer** (its title
becomes `QEMU - Press Ctrl-Alt-G to exit grab`), so a mirror/gui session takes the operator's mouse
until the window loses focus — which is why `terminal` mode stayed the driveable one — and the
window's own size is the host's, narrated by this kernel as `host wants 952x1135; still driving
1280x800 until a compositor commits it`, which is the resize item above working.

**And one gap the same boot walked into — closed 2026-10-18.** udev maintains `/dev/dri/by-path` by
removing the directory and publishing its links again, and the removal was refused here:
`mpos: syscall 84 (path /dev/dri/by-path) -> EOPNOTSUPP` (84 is `rmdir`). `devfs` served the
`mkdir` (its `create` accepted a directory) while the `remove` it inherited was the trait's default,
so only the second half of the idiom was missing — and the same door split was missing on `unlink`,
which took a directory as readily as a device node. Both nodes own `rmdir` now and `unlink` answers
`EISDIR` (`docs/uapi/` §5.1 item 48, `t-devtmpfs`); a boot of the same image prints no `mpos: syscall`
line at all and `/dev/dri/by-path` holds its two links, so the pass that makes that directory and
then removes it again runs whole.

### R.9 Two concurrent `exec`s deadlock the parked-transfer path — **observed, not diagnosed** (2026-10-25)

Found while chasing a desktop-image boot that stops at OpenRC's `Starting udev ...`
(this session's own commits are **not** involved: the same hang reproduces on
`1adfb6e`, the commit before them, with a `rootfs --force-full` image laid from
scratch).

**The reproduction is small and deterministic.** In a script run as a boot
`::sysinit:` action on the x86_64 image, fork **two or more** background children
that each `execve` a binary from the ext4 root and wait:

```sh
( /bin/echo one >/tmp/y1 ) &
( /bin/echo two >/tmp/y2 ) &
sleep 4
# both children are still `{sh}`, state S, /tmp/y1 and /tmp/y2 never appear
```

The readings, one variable apart (the probe scripts are the session's own
`/tmp`-style probes and were not kept; the runs are `build/run-diag{4,5,6,7}.log`):

| shape | result |
|---|---|
| one background child that only runs shell builtins | runs, and `wait` on it returns 0 |
| **one** background child that `exec`s a binary | **runs** (`/tmp/x2` written) |
| foreground `exec` (the script's own `ps`, `ls`, `/bin/echo`) | runs |
| **two or more concurrent** background children that `exec` | **all of them stop before the exec completes**: state `S`, argv still the shell's, files never written, while the forking shell's `sleep` wakes and runs on |

So the fork survives, the child runs user code, and the child stops *inside*
`execve` — which reads the program through the ext4 cache and the parked
virtio-blk transfer (§10.5, `src/vfs/ext4/cache.rs`'s `FillClaim`/`RunClaim` and
`src/drivers/virtio/blk.rs`'s `begin_request`/`wait_for_device`/`finish_request`).
The bug is therefore in one of those two hand-offs *under contention*; a single
transfer is fine, concurrent ones are not. This kernel's x86_64 gate cannot see
it: that arm's root is an initramfs, so no program it runs is read through the
block device. The aarch64 arm's root *is* a disk, but no test in the suite forks
concurrent readers.

**First candidate, found and fixed - and it was not this one.** The ext4 cache
has two scratch buffers (one fill, one run) and a second claimant of a *different*
block waits for the scratch to come back. That wait registered **nowhere**: the
per-slot waiter lists only cover tasks waiting on *that block*, so the end of a
fill drained the slot's list and left the scratch waiter asleep with no deadline
to end it. That is a real deadlock and it is fixed in
`vfs::ext4::cache`'s new `claim_waiters` list (the end of any claim wakes it),
pinned by the host test `a_waiter_for_the_scratch_is_released_by_a_claims_end` -
whose counterfactual is the old `end_fill`/`end_run`, where the assertion fails
because the waiter is never handed back.

It does **not** cure this reproduction: with that fix built in, four concurrent
`exec`s still stop in `execve` (state `S`, no transfer in flight) and the desktop
boot still stops at `Starting udev ...`.

A second candidate was tried and is also ruled out, this one a real bug on its
own terms: the block layer's completion wait parks with `u64::MAX` as its sleep
deadline, so the "one poll per period for a wire that lost the wake" its own
comment promises can never happen - a missed completion interrupt would sleep
for ever. Giving that wait a deadline (`block_until_uninterruptible_nanos`)
changes nothing about this reproduction either, so it landed nowhere: an
unproven fix for a symptom it does not fix is not worth keeping, and the real
park is still unnamed.

So the missing instrument was built: `/proc/<pid>/wchan` used to answer a
hardcoded `0`, and it now answers **which wait the task last slept in**. The
mechanism is small and permanent, not a debug print: `sched::task::PARK_SITE` is
one atomic byte per task slot, written at the entry of each park primitive
(`block_until_on`, `block_until_nanos`, `block_until_uninterruptible`,
`block_until_interruptible_rolling_back`, `block_until_code`), and `wchan`
prints its number - the field keeps Linux's shape (a number there, an address)
and `sched::task::PARK_SITES` is the vocabulary that names it. A running task
keeps its last site, which is exactly what the question needs: `ps` asks about
tasks that are *asleep*.

**The first reading, and what it rules in.** With the instrument in the same
reproduction - four background children, each `exec`ing a binary off the ext4
root - all four answered `wchan = 4` = `block_until_uninterruptible`. That rules
out every other park in the tree (wait4, poll, pipe, futex, pty, net: each has
its own primitive or its own site) and puts the stuck tasks in the one wait the
two earlier candidates lived in: the block mailbox's completion/claim wait
(`drivers::virtio::blk`) and the ext4 cache's claim wait (`vfs::ext4`,
`claim_park::wait`, which calls this primitive too). The instrument does not yet
tell those two apart, because both enter the same primitive.

**The second reading, and the one place it points.** The primitive grew a
site-carrying variant (`block_until_uninterruptible_at`), and `claim_park::wait`
now names its three callers - a slot's own claim (7), the fill/run scratch (8), a
set with no free way (9). The same boot answers:

    pid 7..10  comm=sh  state=S  wchan=8     (all four)

so the four are waiting for the **ext4 scratch** - not the block mailbox, not a
slot, not a set. That is a sharper place than it looks: the scratch is one flag
(`fill_busy`/`run_busy`) set by `begin_fill`/`begin_run` and cleared only by
`end_fill`/`end_run`, and with four waiters parked on it **no task is in the
block mailbox and none is running the transfer** - so the flag is out with no
claimer visibly doing anything, which means the claim's owner either re-entered
the cache while holding it (a self-deadlock: `begin_fill` inside a path that is
already inside `Go`) or left without an `end_*`. The former is the shape to look
for first, and it is checkable: record the claim's owner task id in the cache and
print it beside the site, so `wchan` says not just "waiting for the scratch" but
"waiting for the scratch *of task N*" - and a cycle through N is the whole
diagnosis.

**The re-entry reading came back empty - and the reproduction passed.** The next
instrument was re-entry detection: each task slot records whether it is inside a
claim's transfer, and a scratch wait taken from that state reports site `10`
instead of `8`. The same boot then wrote all four files
(`one|two|three|four`, children reaped, nothing stuck) - so the shape did not
reproduce at all that time, with nothing in the tree that could have fixed it:
the change added two stores around the transfer and nothing else. A change that
only adds timing and hides a deadlock is a **race**, not a fix: the earlier
readings (4, then 8) were losses of it, and the extra rd/wr timing was enough to
hide it.

That matters more than it sounds. The same boot still stopped at
`Starting udev ...`, so **the boot's stall is not the same event as the
reproduction**: a deadlock in the concurrent-exec shape is one way to park a task
in the claim path, not the only one, and the boot may be failing differently.

**The next measurement is aimed at the boot, not the shape.** Put the detached
dumper *in front of* the real sysinit: the inittab's `::sysinit:` runs
`/root/watch.sh`, which starts `( sleep 20; ps; cat every /proc/<pid>/stat
field 35 ) &` and then `exec /sbin/openrc sysinit`. At the moment udev has
stalled, the serial log then carries the **stuck task's own park site** - the one
number this whole instrument was built to produce, taken from the boot that
actually fails.

**The boot's stall is a livelock, not a park.** The idle-loop dump never printed
(8 s of "nothing ran" never happened), so the next instrument was a heartbeat
from the tick: every five seconds, one line saying how long ago the last task
switch was and which slot made it. During the udev stall it reads:

    * Starting udev ...
    mpos: heartbeat age=1ms last slot=5 pid=5 parked=0 (0)
    mpos: heartbeat age=0ms last slot=5 pid=5 parked=0 (0)
    mpos: heartbeat age=2ms last slot=4 pid=4 parked=0 (0)
    ...

Two tasks - slots 4 and 5 - switch with an age of **0 to 3 ms**, both **not
parked**. So nothing in the boot is asleep: the machine is running two tasks that
make no progress, i.e. a spin or a two-task livelock, not the parked-transaction
deadlock the concurrent-exec reproduction produces. That is the single most useful
thing this session's instrument has said, and it re-explains the earlier
readings: an idle-path dump could never fire, `strace -p` could never attach
cleanly, and the process table looked empty because nothing was *waiting* - the
udev service's two processes were busy.

**Next**: name them and find the spin. The heartbeat knows the slot; the next
line should carry the task's `comm` (the table holds it), and the spin itself is
then in one of the two processes' user or kernel code - `openrc-run`'s shell and
whatever it started. The candidate to read first is the one this session has
already measured twice: a wait whose deadline re-arms in the past (the §6.24
trap's shape), which spins a task at 100% instead of parking it.

**The spinning task has no image.** The heartbeat's next line carried the
last-ran task's `comm` and image path. At the stall it reads, over and over:

    mpos: heartbeat age=0ms last slot=5 pid=5 parked=0 (0) comm= exe=<empty>

`comm` and `exe` are both empty, and `pid_number_of` answers 5 for that slot -
so the process being switched to has **no name set and no exec'd image**: it is
a `fork` child that never completed its `exec`, and it is *running* (parked=0,
age 0-4 ms) rather than waiting. That is the boot's stall in one line: the udev
service's fork-then-exec child is spinning before the exec, so the service never
starts, the parent waits, and the machine looks hung while burning a core.

The same fork/exec seam produced the concurrent-exec readings earlier in this
section - there the child *parked* in the ext4 claim path (wchan 4, then 8);
here it *spins* before any image is installed. The next step is to make the
heartbeat say where: the last syscall the spinning task took (a per-task
`last_syscall` word costs one store on the entry path and names the loop), and
then to read that loop's code. The prime suspect stays §6.24's shape - a wait
whose deadline is rebuilt in the past so every park returns at once - now
suspected on the exec side of the seam rather than the claim side.

**And the spinning task makes no syscalls.** The next line added the last-ran
task's last syscall number (one store on the entry path). At the stall it reads
`syscall=0` for both slots, over and over:

    mpos: heartbeat age=0ms last slot=5 pid=5 parked=0 (0) syscall=0 comm= exe=

No image, no name, no syscalls, and the scheduler keeps switching between them
with interrupts on (the heartbeat comes from the tick). Two readings follow, and
they are the ones to build the next step on: the two slots are **kernel-context
work** - nothing user-side can run without an image, and nothing that spins in a
syscall can report a syscall count of zero - while the boot's user processes must
therefore be *parked* elsewhere. So the machine is not deadlocked; it is running
kernel code in a loop, and the user tasks that should be driving udev are asleep.

The next heartbeat should therefore print the **whole slot table** (id, pid, park
site, syscall) rather than the last-ran line: one boot then shows both halves at
once - which slots are parked where (`4`/`7`/`8`, the claim path) and which two
kernel slots are looping - and the looping pair's identity is the remaining
question.

**The whole table, and the line that settles it.** The heartbeat now prints every
live slot - id, pid, park site, last syscall, and which one was switched to. At
the udev stall:

    mpos:   slot 1 pid 1 park 4 (block_until_uninterruptible) syscall 61
    mpos:   slot 4 pid 4 park 0 syscall 0
    mpos:   slot 5 pid 5 park 0 syscall 0  <-- running
    mpos:   slot 6 pid 6 park 4 (block_until_uninterruptible) syscall 61
    mpos:   slot 7 pid 7 park 2 (block_until_nanos) syscall 7
    mpos:   slot 8 pid 8 park 8 (ext4_scratch_wait) syscall 4
    mpos:  slot 10 pid 10 park 2 (block_until_nanos) syscall 281

`syscall 61` is `wait4` (init and the service's parent waiting for children),
`syscall 7`/`281` the pollers (a daemon's event loop), and **slot 8 is parked at
the ext4 scratch**, which is the deadlock shape the concurrent-exec reproduction
found - now read from the boot itself. The two slots switched to are kernel work
(no image, no syscalls), so the machine is otherwise idle: everything that should
drive udev is parked, and one of those parks is the scratch.

**What is left to name is the claim's owner.** The scratch flag is held and no
live slot is in a transfer, so the owner took the claim and did not come back for
it. The instrument for that is one field: the cache records the owner's task id in
`begin_fill`/`begin_run`, clears it in `end_*`, and the heartbeat prints it on the
`ext4_scratch_wait` line. If the id names a slot that is not live, the claim
outlived its task; if it names one of the parked slots, the cycle is visible
without another guess.

**The claim is not out - the waiter is wrong.** The heartbeat now names the fill
and run scratch holders beside the table. At the stall:

    mpos: heartbeat age=0ms fill-owner=none run-owner=none -- live slots:
    mpos:   slot 9 pid 9 park 8 (ext4_scratch_wait) syscall 21

`fill-owner=none run-owner=none` means **no claim is in progress anywhere**, and
slot 9 is nonetheless asleep at `ext4_scratch_wait`. That cannot be a wait on a
held flag: with both flags false, the park's own condition -
`!fill_busy()` / `!run_busy()` - is *already true*, and a park primitive that
would be entered now returns at its first check. So the task is not waiting for a
claim that exists; it is **asleep on a wake that never came**, and the flag it
was waiting for was cleared without waking it.

That reframes the whole section. The ext4 cache's scratch wait is not losing a
claim; it is losing a **wake**. Its registered list (`claim_waiters`, from the
first fix) is drained inside `end_fill`/`end_run`, and the drainer's wake is
handed outside every lock - so the lost wake is in the window between the
registration and the park, in the one place a *condition* cannot save it: the
waiter registers on a list the drainer has already walked. The next reading is
therefore not another "who" but a pair of counters: how many tasks registered on
`claim_waiters` and how many were handed back, plus a mirror of the two flags in
the heartbeat - a slot parked at 8 with a false flag and a registration the
drainer never saw is that window, printed.

**The flags are false while the waiter sleeps: a lost wake, proven.** The
heartbeat now mirrors both scratch flags (the cache writes them beside the owner
records). The stall reads:

    mpos: heartbeat age=1ms fill-owner=none run-owner=none fill-busy=false run-busy=false
    mpos:   slot 9 pid 9 park 8 (ext4_scratch_wait) syscall 21

Both flags false, no owner, and a task asleep on the wait whose condition is
`!fill_busy()` / `!run_busy()`. A park primitive entered now would return at its
first check, so the task is not waiting for anything: **the wake it needed was
lost**, and every reasoning that follows has to start there rather than at "a
claim outlived its holder".

Where the wake can be lost is now a short list, and the next reading is the one
that shortens it to one line: a **registered/drained counter pair** on the
cache's `claim_waiters` (how many tasks registered, how many the drainer handed
back). If they differ while a slot sleeps as above, the registration never
reached the drainer - the window between `wait_for_claim` (under the cache
borrow) and the park; if they are equal, the wake *was* handed to a task that was
running at the time and the bug is in the park's own re-check. Both are one boot
away, and the fix follows from which one it is.

**The counters, and why they do not settle it yet.** The first pair read at the
stall:

    mpos:   claim registrations=1 handed-back=3

More handed back than registered, which is *not* the lost-wake signature - and it
is the instrument's own fault, not the kernel's: registrations are counted at the
two `WaitScratch` call sites only, while the `WaitSet` branch registers too.
Counted at the funnel instead - inside `Cache::wait_for_claim`, which every
registration goes through, and inside `end_fill`/`end_run` for what they drain -
the pair becomes meaningful: registered > handed back is the window, equal is the
park's own re-check.

**And the shape that would make the window unnecessary.** A claim that is taken
and never ended leaves `fill_busy`/`run_busy` set with no owner - exactly the
state the stall shows - and today the only thing that clears the flags is the
holder running `end_fill`/`end_run` itself. Making the claim release the scratch
**on drop** (a `FillClaim` that borrows the cache, `Drop` clearing the flag and
handing the waiters back) removes the whole class: a claim dropped on any path -
an early return, an exec, a die - cannot outlive its transfer. That is the fix to
make first, and the counters are how its absence would be caught again.

**The funnel counters answer it: the wake was handed back - and the task slept
anyway.** Counted at `Cache::wait_for_claim` and at the two `end_*` drains (one
registration, one hand-back per pass), the stall reads:

    mpos:   claim registrations=1 handed-back=1

Equal. So the waiter's registration *did* reach the drainer, the drainer *did*
hand it back, and `claim_park::wake` ran with that id - and the task is still
asleep at `ext4_scratch_wait`, with both flags false. The broken half is
therefore the **park's own re-check**, not the list.

That closes the loop this section opened: there is exactly one wake per
registration, it is delivered, and the sleeper either never observed it or
observed it and slept again. The next change is on the wait's own shape - a
scratch park must re-register **and** re-check before every sleep, so no single
lost observation can strand it - with a host pin for the property (a waiter that
is woken with its condition true must return, and one that is woken with its
condition false must park again *and* stay registered).

**The wake counters do not isolate it; they do say what to count next.** At the
stall:

    mpos:   claim registrations=1 handed-back=1
    mpos:   wakes calls=7215 hits=6890 misses=325

Most wakes hit, and the claim list's own hand-back is the single event we care
about, so a global hit/miss pair cannot separate it from the boot's other 7000
wakes. The reading that can is narrower, and it is the next one: count **the
claim wake specifically** (its hit or miss) and count **how many times each slot
has parked at a claim site**. That pair settles the last two candidates this
section has left:

* a hit, a wake, and a *second* park at the same site - the waiter slept again
  after a new claim took the scratch, and in the code as it stands (one
  registration per wait) the second sleep is unregistered: the re-register shape
  tried on 2026-10-25 is then right but has to cover the *first* re-entry, and its
  first run did not, so the reason needs the per-slot count to be seen rather than
  assumed;
* a miss, and a park - the wake found the waiter running and the waiter's own
  re-check failed, which puts the bug in `block_until_uninterruptible_at`'s
  second look rather than in the list.

Both counters are three lines each; the note in the roadmap's open list records
this as the next measurement for the udev stall.

**The answer, and it is in the scheduler.** With per-slot park counts and a
claim-specific wake result in the heartbeat, the stall reads:

    mpos:   claim registrations=1 handed-back=1
    mpos:   wakes calls=7227 hits=6899 misses=328 claim-hits=3 claim-misses=0
    mpos:   slot 9 pid 9 park 8 (ext4_scratch_wait) syscall 59 parks=540

`claim-misses=0`: **every** wake the claim path issued found its waiter asleep -
`Scheduler::wake` answered "yes, I woke it" every time. One registration, one
hand-back, a hit, and the task is still parked. So the wait list is right, the
wake is right, and the task that was woken is still not running: the failure is
between `wake` returning `true` and the picker running that task again.

That is the last structural reduction this investigation can make, and it moves
the target out of `vfs/ext4` entirely: **a task woken from an uninterruptible
park (`sleep(id, priority, u64::MAX)`) is marked runnable but not picked**. The
next read is the scheduler's own `sleep`/`wake` pair - which run queue a sleep
with no deadline lands in, and whether `wake` puts it back on one - and the pin
for the fix is a host-testable scheduler case if the queue bookkeeping is
host-compiled, otherwise a boot self-test.

**The fix, and the boot moves past `udev`.** The claim wait was re-arming its
wake-up registration **once**, before the first park; a waiter woken and sent back
to sleep (a second claim took the scratch) was off the list forever after that.
The primitive now has an armed variant - `block_until_uninterruptible_armed(site,
cond, arm)` runs `arm` before **every** sleep - and `claim_park::wait` passes the
registration through it. With that:

    * Starting udev ...
     [ ok ]
     * Generating a rule to create a /dev/root symlink ...
     [ ok ]
     * Populating /dev with existing devices through uevents ...

and the heartbeat's list counters are balanced for the first time
(`registrations=4286 handed-back=4286`, `claim-misses=0`). The desktop boot no
longer stops at `udev`; it reaches udev's own trigger phase, which is where the
next reading starts.

**And the next stall is visible in the same instrument.** During the trigger the
heartbeat holds

    mpos: heartbeat ... fill-owner=slot 9/pid 9 ... fill-busy=true

with the list counters frozen: the fill scratch is out to task 9 and that
transfer never completes, while the machine keeps waking things (the global wake
count climbs ~700/s). The claim path is now correct; the block transfer inside it
is the next suspect, and the heartbeat already names the owner - so the next
measurement is that task's park site from the slot table (site 4, the mailbox, or
elsewhere) and then the mailbox's completion path.

**What the next stall is, read off the same table.** During udev-trigger's stall
the slot table names it:

    mpos:   slot 9 pid 9 park 4 (block_until_uninterruptible) syscall 59 parks=1915
    mpos: heartbeat ... fill-owner=slot 9/pid 9 fill-busy=true

syscall 59 is `execve`, and pid 9 is inside one, holding the fill scratch, with
**1915 parks** recorded - it is parking and waking over and over rather than
finishing the transfer. The claim list is balanced and every claim wake hits, so
the hand-off to the task is working; what does not happen is the *device
transfer* the fill is waiting for. The next suspect is therefore the block
mailbox's completion path (the request-submit / used-ring / wake half), not the
ext4 claim: a transfer that is never retired would park its reader for ever while
everything else in the machine wakes normally, which is what the counters show.

**Gate, this fix.** x86_64 `pass=210 fail=0` (210 built), aarch64 `pass=209
fail=0` (209 built), `mpos-kunit 32 passed, 0 failed` on both; host unit suite
green. The first aarch64 arm lost lane 2 to the documented §13.32 boot-EL0
observation (`EXCEPTION: synchronous`, `FAR_EL1` the page past `kernel_end`), its
QEMU was killed and the arm re-run alone - the second run is the one quoted, as
that trap prescribes.

**The block wait gets the clock its own comment promised - and the boot moves
again.** `blk.rs`'s completion wait used `block_until_uninterruptible`, whose park
sleeps with `u64::MAX`: its "one poll per period for a wire that lost the wake"
could never happen, because nothing woke the task to look at the clock. With

    block_until_uninterruptible_until(site, cond, deadline)

the wait ends at the deadline, the used ring is polled, and the transfer retries.
The desktop boot with it now passes **both** `Starting udev ...` and udev's own
trigger:

    * Starting udev ...                        [ ok ]
    * Generating a rule to create a /dev/root symlink ...  [ ok ]
    * Populating /dev with existing devices through uevents ...  [ ok ]

and stops afterwards with a new shape in the heartbeat: `fill-owner=slot 6/pid 6
fill-busy=true`, a dozen fresh processes (pids 9-18) all parked at
`ext4_scratch_wait`, and the owner in the block wait (site 4). So the remaining
stall is a **device transfer that is submitted and never retired** - the whole
ext4 claim path is now visibly healthy (registrations and hand-backs within the
number of parked waiters, every claim wake hitting), and the queue is behind one
transfer that the used ring never answers.

The next measurement is the block driver's own: count submits, IRQs, retirements
and poll timeouts inside `blk_irq`/`blk.rs` and print them from the transfer path
or in the heartbeat's header - a submit with no IRQ and no used-ring entry names
the kick/doorbell or the IRQ-ack as the culprit, which is the file's own
"interrupt-driven completions" work from `3107e71`.

**The stall after the trigger names a claim whose holder is gone.** The
heartbeat at that stall reads

    mpos: heartbeat ... fill-owner=slot 6/pid 6 ... fill-busy=true -- live slots:
    ... slot 5 pid 5 ... slot 10 pid 10 ... (no slot 6)

`fill-owner` names slot 6 and the slot table does not contain it: the task took
the fill scratch inside its transfer arm and **died there**, so `end_fill` never
ran and the flag outlived its holder. Every later reader then queues on a scratch
nobody holds - which is the dozen `ext4_scratch_wait` entries the same heartbeat
prints, all of them waiting on a claim whose owner no longer exists.

The fix is to record the holder **in the cache** (`fill_owner`/`run_owner`) and
make `fill_busy()`/`run_busy()` answer "out **and its holder is alive**", so a
dead claim's scratch is free for the next asker (`sched::is_exited` is the
liveness question; the host build answers alive, where no claim outlives its
arm). That was written and tried: the boot does not regress with it (still
reaches udev-trigger and stops after it), so it is **not** what the boot is
waiting on now - and an unproven change is not landed. It is the next fix to
make, with a boot self-test as its pin (a task that dies holding a claim must
leave the scratch usable), and the stall it does not address is the one after
`Populating /dev ... [ ok ]`, whose heartbeat has not yet been read.

**Two leaks tried, neither moves the post-trigger stall.** Both were written,
built and booted, and neither changed where the boot stops:

* a **claim whose holder died** leaves `fill-busy`/`run-busy` set (the heartbeat
  read exactly that once: `fill-owner=slot 6/pid 6` with slot 6 absent), so the
  fix is the holder recorded in the cache and the busy predicates asking
  `sched::is_exited`;
* the **block mailbox's holder** can die the same way (`BUSY` set, `WAITER`
  naming a dead task), so the fix is the same answer in `blk_irq::begin_request`.

With either in place the boot still stops after `Populating /dev ... [ ok ]`, and
the stall's own table says why neither is *this* stall: `fill-owner=slot 10/pid 10
fill-busy=true`, slot 10 **alive** and parked at site 4 with `parks=33201` -
a task cycling through the device-claim wait at the timed park's 4 ms period
while a dozen others queue at `ext4_slot_wait` (7). So the mailbox is held by a
*living* task that is itself waiting for something else - a cycle between the
claim and the device - not by a corpse.

Both leak fixes are **not landed**: each is right on its own terms and each is
unproven against the boot, and the repo's rule is that an unproven fix does not
land. They are recorded here as the next work, with the pin each needs (a boot
self-test: the state a dead holder leaves must be reclaimable). The stall to read
next is the cycle the table shows: which task holds the mailbox that slot 10 is
waiting for, and what *it* is waiting on - the heartbeat already prints every
slot's park site, so the answer is in the next boot's table.

**The cycle, and an instrument bug that hid it.** With the mailbox mirrored into
the heartbeat and the device-claim wait given its own park site (11), the stall
after udev-trigger reads:

    mpos: heartbeat ... blk-busy=true blk-waiter=slot 6 -- live slots:
    ... no slot 6 ...
    mpos:   slot 9 pid 9 park 11 (blk_claim_wait) syscall 0 parks=21814
    mpos:   slot 10 pid 10 park 11 (blk_claim_wait) syscall 4 parks=29768

So the **mailbox is claimed by slot 6, which is not in the live table** - a task
that claimed the device and died before retiring, exactly the leak shape the fill
scratch showed. Two reclaims were then tried (the claim's holder recorded in the
cache and the mailbox's holder liveness), singly and together, and the boot still
stops at the same line - so the mailbox's *recorded* holder is not the whole
story.

And the instrument itself has a hole worth recording: `complete_irq` swaps
`WAITER` to 0 and the heartbeat's mirror was only written on claim and retirement,
so `blk-waiter=slot 6` may name a claim that has already been completed (the
owner died between the interrupt and its own `finish_request`). The mirror now
clears on `complete_irq`, so the next boot's header distinguishes "claimed by
slot N" from "completed, waiting for a retirement that will never come" - and that
distinction is the next reading.

**The distribution, four runs.** The stall is a race, so the reading that matters
is where the *stock* desktop image stops over several boots (each 160 s, the same
binary, nothing else touching the machine):

    RUN 1: * Populating /dev with existing devices through uevents ...
    RUN 2: * Populating /dev with existing devices through uevents ...
    RUN 3: * Populating /dev with existing devices through uevents ...
    RUN 4: * Populating /dev with existing devices through uevents ...

Four of four reach udev's trigger and stop there - past `Starting udev ...` and
past the /dev/root rule, consistently, which is the shape the two fixes
(`claim re-arm`, the block wait's deadline) bought. The earlier boot that stopped
back at `Starting udev ...` is the same race landing differently, not a different
stage.

What comes next is the *handoff out of* `openrc sysinit`: nothing after the
trigger prints a `*` line, so either sysinit's own exit or the inittab's next line
(`openrc boot`) is where it stops. The heartbeat's table at that moment names
parked slots but not their commands, and the next instrument change is therefore
one field: **each slot's `comm` in the table**, so the stuck tasks can be named -
`openrc`, `udevadm`, a shell or a daemon - instead of inferred from a park site.

**The queue is udev's workers, and the claim's holder is a slot that is gone.**
With each slot named in the table, the post-trigger stall reads:

    mpos: heartbeat ... fill-owner=slot 6/pid 6 fill-busy=true blk-busy=true blk-waiter=none
    mpos:   slot 10 pid 10 name=/sbin/udevd  park 8 (ext4_scratch_wait) syscall 4 parks=4121
    mpos:   slot 11 pid 11 name=/sbin/udevd  park 8 (ext4_scratch_wait) syscall 3 parks=1670
    ... (slots 12-17 the same, and more) ...
    (no slot 6 in the list)

Eight and more udev workers are queued on the fill scratch, the claim's recorded
owner is slot 6, and slot 6 is not in the table. `blk-busy=true` with
`blk-waiter=none` says the mailbox's completion was already taken by the handler,
so what is missing is the **retirement** - the owner died between the completion
and its own `finish_request`, leaving `BUSY` set and the fill scratch out. That is
one event, not two: the task holding the fill is the task that died in the device
wait.

So the next question is not "which park" any more - it is **why that task dies
inside the transfer**. The reading that answers it is three lines in the exit path
(`sched::exit`, where the task's descriptors are released): if the dying task is
the recorded fill owner or the mailbox's waiter, print one line with its slot,
pid, name and the mailbox's state. One boot then says whether a *fatal signal*
reached a task mid-transfer, or whether the "death" is a mirror that was never
cleared.

**No task dies holding the claim - so the claim is leaked by a path that is not
death.** A temporary line in `sched::exit` printed whenever the exiting task was
the recorded fill/run holder or the mailbox's waiter. At the stall it printed
**zero times**, while the heartbeat still said

    mpos: heartbeat ... fill-owner=slot 6/pid 6 fill-busy=true blk-busy=true blk-waiter=none
    (no slot 6 in the live table)

So the owning slot is absent, the fill is still out, and **nothing went through
`exit()` while holding it**. The holder-leak theory is therefore wrong in the form
it was tried in (which is why both reclaims failed to move the boot): the claim is
not outlived by a dead task, it is *never given back* by a path that does not die -
the `Go` arm of the read loop either never reaches its `end_fill`/`note_fill_owner(None)`
pair, or the slot table's absence means something else entirely (a slot reused, a
mapping read wrong).

The next instrument is the claim's own lifecycle rather than its holder: a
**begin/end counter pair on `begin_fill`/`end_fill`** (and the run pair), printed
in the heartbeat. `begin - end == 1` with the claim out proves that a claim was
taken and never ended, and the same pair says when it happens relative to the
stall - which is the smallest fact this section still lacks.

**The lifecycle pair, and the leak is intermittent.** `begin_fill`/`end_fill` (and
the run pair) are counted now and printed in the heartbeat. One boot reads

    mpos: ... fill=5457/5457(out=0) run=0/0(out=0)   blk-busy=false blk-waiter=none

- every fill taken was given back, no mailbox claim outstanding - and that boot
stops at the same place the stalled ones do (`Starting udev ...` again). So the
leak is **not** on every boot: the two boots that reached udev's trigger leaked a
fill (the one whose owner slot 6 was gone), this one did not.

Together with the zero exit-path hits, the shape is now: the claim is leaked
**sometimes**, by a path that neither dies nor reaches `end_fill`, and the run
scratch never leaks at all in these readings. The next reading is the same pair
sampled at the *moment* `begin - end` first becomes 1 (print one line when
`note_fill_begin` makes the pair unequal, with the slot and syscall) - a single
line that dates the leak instead of inferring it after the fact.

**The leak is dated: taken in `exit_group`, and the flag is not the whole of it.**
The lifecycle pair now records when, by whom and in which syscall the outstanding
fill claim was taken. The stalled boot reads

    mpos: ... fill=9145/9144(out=1 age=69989ms slot=6 syscall=231) run=0/0(out=0)

`syscall 231` on x86_64 is **`exit_group`**, and the claim is 70 seconds old: a
task that was exiting took the fill scratch in a filesystem read on its way out
and never came back to `end_fill`. That is why the exit-path diagnostic found no
*death* holding the claim (the task had already marked itself exiting) and why the
holder-liveness reclaim did not move the boot: the flag is only half the claim.
The other half is the **slot the claim marked `loading`**, and `begin_fill` picks
a way with `victim`, which skips a loading slot - so with the leaked claim's slot
still marked, `begin_fill` answers `None` and the reader parks on `WaitSet`
(`set_in_flight`), which nothing will ever clear. That is the state the udev
workers queue in.

So the fix to make is a reclaim that takes **both halves**: the cache records the
claim's slot (not just the owner), and a claim whose holder is gone clears its
slot's `loading`, the flag, and the scratch before the next asker proceeds. The
same for the run claim. Until then the boot stops after udev-trigger on the boots
that hit this race.

**The full reclaim was written and does not fire: the contradiction to read
next.** Recording the claim's slot in the cache and clearing both halves
(`forget_abandoned`: the flag, the owner, and the way the claim marked `loading`,
plus a bounded 20 ms re-arming claim wait) compiled, passed the host suite, and
did **not** free the leaked claim:

    mpos: ... fill-owner=slot 6/pid 6 fill-busy=true blk-busy=true blk-waiter=none
    mpos:   ... fill=9109/9108(out=1 age=104899ms slot=6 syscall=231)
    (no slot 6 in the live table)

So `forget_abandoned` ran with `fill_busy` true and did not free it, which can only
mean `holder_alive(Some(TaskId(6)))` answered **true** - i.e. `sched::task_alive(6)`
found a live, non-exited task in slot 6, while the heartbeat's table (whose liveness
test is the same `!task.exited`) does not print it. One of the two is wrong, and the
next reading is one line in `forget_abandoned`: the holder's slot, `task_alive`, the
task's `exited` flag and its pid, printed the first time a claim is found abandoned.

Two smaller things also came out of the attempt and are recorded rather than lost:
the re-arming wait makes `claim_waiters` accumulate duplicates (`registrations=15465
handed-back=13`), so registration has to become idempotent per task; and the
unproven attempt is not landed, per the rule.

**The two reclaims, and the two races they leave visible.** With both claims given
back in full (the cache also clearing the ways a dead claim marked `loading`, the
mailbox abandoning a claim whose owner is gone or whose completion nobody
retired), a boot that previously carried a fill claim out for 100+ seconds with
udev's workers queued behind it now reads

    mpos: heartbeat ... fill-owner=none fill-busy=false blk-busy=false ...
    mpos:   ... fill=5457/5457(out=0 none) run=0/0(out=0)

- no claim out, nothing abandoned - and *that* boot stops back at
`Starting udev ...`, while others reach the trigger and stop there. So the
desktop image has (at least) two races: one around udev's own service start that
leaves no claim behind at all, and the claim leak after the trigger that these
reclaims close. Closing the second is what makes the first readable as what it
is - a stall with the machine idle (two kernel slots switching, every userland
task parked) rather than a queue behind a dead claim.

The pin still owed for the reclaims is a boot self-test: leave a claim with a
holder that has exited and assert the next asker gets the scratch. It is named
here because it is not written yet.

**Gate, the two reclaims.** x86_64 `pass=210 fail=0` (210 built), aarch64
`pass=209 fail=0` (209 built), `mpos-kunit 32 passed, 0 failed` on both; host unit
suite 637 / 0 failed. The first aarch64 arm lost lane 0 to the documented §13.32
boot-EL0 observation (`EXCEPTION: synchronous`, `FAR_EL1` the page past
`kernel_end`); the lane's QEMU was killed and the arm re-run alone, and the re-run
- `pass=209 fail=0`, exit 0 - is the one quoted, as that trap prescribes.

**The other race, named: the udev init script livelocks in `poll`.** The boot
that stops at `Starting udev ...` with no claim outstanding has this table:

    slot 1  pid 1  name=/sbin/init                     park 4  syscall 61 (wait4)
    slot 6  pid 6  name=/sbin/openrc                   park 4  syscall 61 (wait4)
    slot 7  pid 7  name=/etc/init.d/udev               park 2  syscall 7  (poll) parks=30856
    slot 8  pid 8  name=/usr/libexec/rc/sh/openrc-run.sh park 4 syscall 61 (wait4)
    slot 10 pid 10 name=/sbin/udevd                    park 2  syscall 281 (epoll)

so the chain is `openrc` waiting for `openrc-run.sh`, which waits for the service's
own shell `/etc/init.d/udev` - and **that shell is cycling through `poll` thirty
thousand times**, not blocked in it. The daemon itself (`/sbin/udevd`, epoll) is
already up, so this is not a start that failed; it is the service *script* looping
in `poll`, and since `poll` is a nanosleep-shaped park (site 2) every iteration is
a park, which is what the count measures.

That is a different bug from everything in this section: not a lost wake, not a
leaked claim, but a **`poll` that returns immediately instead of blocking** (or
reports ready for a descriptor that has nothing to give), which turns a caller's
wait into a spin. The next reading is the poll's own: count, per task, how many
`poll`s return `ready` with nothing to read, and print that with the slot table -
one boot then says whether it is a zero-length read, a wrong readiness mask, or a
descriptor whose `poll` implementation always claims readable.

**Correction to the reading above: the poll is not necessarily returning
immediately.** `parks=30856` over a stall of roughly a hundred seconds is one park
every ~3 ms, which is the interval `poll_wait`'s own loop is built to have: it
parks until `min(deadline, next tick)` so a wait whose watched descriptors have no
waker still re-checks each tick. So the service script is in an ordinary poll
loop, and what matters is **what it is waiting for and why that never happens** -
not a spurious readiness. The candidates, in order: `start-stop-daemon`'s
readiness wait (a pidfile or a pipe the daemon is expected to signal), a netlink
uevent socket, or the trigger's own settle. The next instrument is therefore on
the poll's *arguments*, not its count: one line per task the first time a poll
parks on descriptors none of which is a known waker, naming the fd numbers and
their kinds.

**What the scripts' polls watch, read once per task.** A temporary line at the
top of `poll_wait` printed the call's arguments the first time each task polled.
The two shapes in the stalled boot are:

    mpos: poll slot=7  nfds=1 timeout_ms=None   poll[0] fd=0 events=0x1 kind=0
    mpos: poll slot=19 nfds=1 timeout_ms=Some(60978) poll[0] fd=4 events=0x1 kind=7
    mpos: poll slot=16 nfds=1 timeout_ms=Some(60965) poll[0] fd=4 events=0x1 kind=7

Slot 7 is the **udev service script's own shell** (`/etc/init.d/udev`), and it
polls **its stdin**, descriptor 0, for `POLLIN`, with **no timeout** - while the
udev event workers (16, 19) poll an anonymous descriptor with a sixty-second
timeout, which is a daemon worker's ordinary loop. A service *script* waiting
forever for readable stdin is what a `read` in a pipeline or a command inheriting
the console would do, and it is the shape that would make openrc wait for ever
while udevd itself is healthy.

The next measurement is that descriptor's identity: what `/etc/init.d/udev` has on
fd 0 at that moment (the console, a pipe from a command substitution, or a closed
descriptor the kernel is reporting readable). The temporary line was removed after
this reading, as debug output does not ship.

**The poller is `openrc-run`, and what it watches is always-ready.** Reading the
service script settles one thing and sharpens the next: `/etc/init.d/udev` has no
`read` of its own, and its interpreter is `/sbin/openrc-run` - which is the process
whose `comm` openrc sets to the script path for `ps` friendliness. So the task
polling **fd 0 for `POLLIN` with no timeout** is `openrc-run`, waiting on its own
stdin.

And the default `VfsNode::poll_ready` is `Ready::ALL` - every node that never
blocks, regular files included, is *always* ready. A caller polling an always-ready
descriptor is told "ready" at every call; if its read then says end-of-file and it
does not treat that as the end, its loop is a spin. That is the shape to check
next, and it is checkable from the poll side without guessing: when a task polls
the same descriptor ready more than ~100 times, print the fd, its kind, the
readiness reported (read/write/hup/err) and the events asked for - one line that
tells an always-ready file from a hang-up nobody consumed.

The temporary per-task argument dump was removed after its reading; this note is
what survives of it, because debug output does not ship.

**The spin detector, and the reading that moves the question to fd 0.** The poll
side now says one line when a task is told the same descriptor is ready a hundred
times over:

    mpos: poll spin slot=7 fd=0 events=0x1 kind=0 read=true write=true hup=false err=false

Slot 7 is `openrc-run` running `/etc/init.d/udev`, the descriptor is **fd 0**, the
node is a plain **File** (`kind=0`), and the answer is *ready* with no hang-up - so
the kernel is behaving as Linux does (a regular file is always pollable), and the
spin is the caller's loop over a descriptor that is always ready.

So the remaining question is not poll's answer but **what fd 0 is** for
`openrc-run`: on a Linux boot the sysinit action's stdin is a tty (busybox init
opens the console), where a read blocks; here it is a node this kernel calls a
plain file and that is always ready, so a read returns end-of-file at once and the
loop turns. The next measurement is that descriptor's identity - inode number, the
filesystem it belongs to and its size - printed once beside the spin line, which
says whether it is the script, `/dev/null`, or a console node this tree serves as a
file.

**fd 0's identity: a small regular file, and the shape of a leaked descriptor.**
The spin line now carries the descriptor's identity:

    mpos: poll spin slot=7 fd=0 events=0x1 kind=0 ino=749 size=204 fs=0
          read=true write=true hup=false err=false

so what `openrc-run` polls on stdin is a **regular file of 204 bytes, mode 0755**
on the root filesystem. Scanning the installed image for that size names the only
two candidates, and the executable mode picks one out: **a service script** (204
bytes, 0755) - not the console, not `/dev/null`, not a tty.

That is not a file a sysinit action should have on stdin, and the shape that
produces it is a **descriptor inherited from an earlier script execution**: if
exec'ing a script leaves its file on a low descriptor (0 among them), the next
process in the chain - `openrc`, then each service's `openrc-run` - inherits it,
and every poll on "stdin" becomes a poll on a regular file, which is always ready,
which is the spin this section has been chasing.

The next measurement is one line in `execve`'s script path: the descriptor the
script file was opened as, and whether it is closed (or CLOEXEC) before the
interpreter is entered. A script executed by `openrc` must not leave its own file
open on 0.

**The spinner is named: `gendepends.sh`, with a service script on fd 0.** The spin
line now carries the process too:

    mpos: poll spin slot=7 exe=/usr/libexec/rc/sh/gendepends.sh fd=0 events=0x1
          kind=0 ino=749 size=204 fs=0 read=true write=true hup=false err=false

`gendepends.sh` is openrc's dependency-cache script, and the 204-byte file on its
stdin is `/etc/init.d/crond` - which the script itself explains: its line 74 is

    read one two three <"$RC_SERVICE"

so the shell runs `read` with **a service script redirected onto fd 0**, and that
descriptor is a regular file, which `poll` answers "always ready" to - Linux's own
answer. The remaining question is therefore inside that call: which code polls fd 0
here (a `read` implementation, a `poll` from the script, or a child), and why it
re-polls instead of consuming to end-of-file. The kernel's half of the shape is
Linux's; whatever comes next is on the userspace side of this descriptor, and the
line to read it is the poll's caller, which the next instrument can name by
printing the task's last syscall beside the spin (as the heartbeat already does for
its table).

**The last reading: `rt_sigprocmask` then `poll`, over and over.** The spin line
carries the syscall before the poll now:

    mpos: poll spin slot=7 exe=/usr/libexec/rc/sh/gendepends.sh before=14
          fd=0 ... kind=0 ino=749 size=204 read=true write=true hup=false err=false

`14` on x86_64 is **`rt_sigprocmask`**, so the loop is signal-mask → poll → signal-
mask → poll, on a **regular file** on fd 0 (the service script `gendepends.sh`'s
line 74 redirects onto stdin). The kernel's answers are Linux's: `poll` on a
regular file is always ready, and a `poll` with a saved/restored mask is a `ppoll`
shape.

So the remaining question is the userspace one - which construct in that shell both
blocks its signal mask and polls stdin - and it is answerable *outside* this kernel:
`gendepends.sh` and the shell it runs can be read from the image, and busybox's
`sh` builtins (`read`, `select`, `wait`) are the candidate callers. Nothing in the
kernel's poll, file readiness or mask handling is implicated by these readings; the
script is polling a file it will read to end-of-file, and the re-poll is the
caller's.

This is where the session's tools stop: the desktop boot reaches udev-trigger and
then stalls in `gendepends.sh`, the user's original `Starting udev ...` stall is
fixed, four wake-up/claim defects are fixed and gated, and the remaining one is a
userspace loop whose shape is now printed on the wire.

**The script has no poll of its own, so the loop is in the shell's `read`.** Read
from the installed image, `gendepends.sh` contains exactly one wait-shaped line -
line 74's `read one two three <"$RC_SERVICE"` - and no `select`, `poll`, `-t` or
`wait`. So the `rt_sigprocmask` → `poll` loop on fd 0 is inside **busybox's `read`
builtin** as it reads a *regular file*, which is not the shape a plain `read` of a
file should have: a file read is a `read(2)` that returns the line or 0 at EOF.

That moves the question to one measurable comparison: what a plain `read` of a
regular file does on a real Linux here (a host probe), against what our kernel's
`read` returns to that builtin - and the fastest way to see our side is to run
`gendepends.sh` under `strace` in a booted guest, which this session has done
before for other scripts. If the shell is polling, it is because our `read`
answered something a file never answers (an `EAGAIN`, or a short read that looks
like a wait), and that answer is the bug to fix.

**Handoff.** The desktop image now boots past `Starting udev ...` and udev's
trigger, and stalls in `gendepends.sh` reading service scripts under busybox
`read`. The instruments to read it are in the tree (`/proc/<pid>/wchan`, the slot
heartbeat with names and syscalls, the poll-spin line with the descriptor's
identity and the syscall before the poll). The next step is the strace of that
script in a booted guest, plus a host measurement of `read` on a regular file at
EOF.

**The minimal reproduction does not reproduce.** In a booted guest with a shell,
the three shapes a plain file-read takes under busybox `sh` all succeed:

    read a b c < /etc/init.d/crond                  -> rc=0
    exec 0</etc/init.d/crond; read a b c            -> rc=0
    while read a b c < /etc/init.d/crond; do...     -> rc=0, reads the shebang

and the only spin the new detector reported in that session was the *interactive
shell* polling its console (`fd=0 kind=3` - a character device, not a file), which
is a shell waiting for input and not the bug.

So `gendepends.sh`'s loop is not "a shell reads a regular file" - that works. What
differs in the failing context is the environment the script runs under (its fds,
its `RC_*` variables and the commands it runs after the `read`), and the next
measurement is the script run *as openrc runs it*: `strace -f` of
`gendepends.sh` inside a booted guest, with the same environment, to see the
sequence around the `rt_sigprocmask`/`poll` loop rather than a hand-made shape of
it.

**What the script writes, and the step openrc never finished.** Reading the whole
of `gendepends.sh` from the image puts the spin in a protocol: lines 17-51 define
`config`/`need`/`use`/`before`/`after`/`provide`/`keyword` to **write dependency
records to fd 3**, and for each service a subshell does `exec 3>&1 1>&2` (fd 3 is
the parent's pipe) and then `. "$_dir/$RC_SVCNAME"` - so the service's own
`depend()` lands on fd 3.

And the boot log shows what that step did:

    * Caching service dependencies ...
    * /dev will not be mounted due to user request
    ...
    * Populating /dev with existing devices through uevents ...  [ ok ]

There is **no `[ ok ]` after "Caching service dependencies"**, yet openrc went on
to devfs and udev. So the dependency builder started, its result record never
completed, and openrc did not wait for it as a finished step - while the builder
itself is still alive at the end of the boot, spinning in a `rt_sigprocmask` →
`poll` loop on a service script on fd 0.

That gives the next measurement two concrete ends of one wire: the **pipe** the
records travel on (fd 3 in the builder, read by openrc) and the builder's own
`read`/`source` of a service script. The shape to test is the pair together - a
writer whose reads are fine but whose records never arrive, or a reader that
finished early - and the cheap way to see it is a guest boot with the same script
run under `strace -f` and its fd 3 piped to a file, which is what the handoff says.

**Run standalone, the script completes; run under openrc, it spins.** In a booted
guest with a shell, `RC_SCRIPTDIRS=/etc/init.d sh /usr/libexec/rc/sh/gendepends.sh
3>/root/deps.out` runs to its end (the trace was cut short by a *strace* crash, not
by the script: this kernel's `PTRACE_GET_SYSCALL_INFO` reports the operation as
the exit one on entry, `ptrace_syscall_info.op == 2`, and the tracee then dies on a
user `#PF` at `0x8c` - the same ptrace shape this session found earlier, and a bug
of its own).

So the script alone is fine and the difference is the context openrc gives it: the
environment it exports per service and, most of all, **fd 3 being a live pipe to
openrc**. The spin is therefore most likely either

* a **write into fd 3 that never completes** (openrc not draining the pipe while it
  waits, and the subshell blocked in `write`), which would show as a park in a
  pipe wait rather than in `read`; or
* a **read from a service script on fd 0** in a context where the shell has taken
  the same path differently - but that path works standalone, so the environment
  has to be the difference.

The next measurement is the faithful one: prepare the same pipe openrc does (a
reader that drains slowly), export the variables openrc exports, and run the script
with `strace` **after** fixing `PTRACE_GET_SYSCALL_INFO`'s op value, because until
that is fixed strace cannot be the instrument for any script on this kernel.

**The ptrace op, read as far as it goes without a machine.** `PTRACE_GET_SYSCALL_INFO`
writes the operation byte from `trace_syscall(id)`, whose answer is
`stop.syscall.entry` - set `true` by `stop_at_syscall(entry = true, ...)` and
`false` by its exit half - and `abi::write_syscall_info` maps those to
`PTRACE_SYSCALL_INFO_ENTRY` (1) and `..._EXIT` (2). Both halves look right in
isolation, so the mismatch strace reports ("entering, ptrace_syscall_info.op == 2")
is most likely a **sequence** fault rather than a field one: a stop that was never
delivered (or was delivered twice), after which strace's state machine is one
phase behind - and its very next report is an entry sample answered with an exit.

The two candidates the code points at are the `armed` flag (a tracer re-arms it on
resume, and `stop_at_syscall` consumes it at the stop: a resume that clears it
without delivering a stop would drop one) and the `at_exec_exit` path, which
returns early without a stop for a legacy tracer. Either is one boot away from an
answer with the existing instruments - the syscall the tracee was in and the stop's
own report are both printable - but not from this session's remaining context.

**The pin to write, before the fix.** The right next artifact is not a strace run
in a guest - it is a **`t-*` conformance program**, because the gate can run it on
both machines and because a ptrace bug is exactly the kind the repo demands a pin
for. The shape:

```
t-ptrace-syscall-info
  fork a child that calls getpid() once;
  the parent: PTRACE_TRACEME/ATTACH, wait for the first stop,
  PTRACE_SETOPTIONS(PTRACE_O_TRACESYSGOOD), PTRACE_SYSCALL;
  wait: expect SIGTRAP|0x80;
  PTRACE_GET_SYSCALL_INFO -> assert op == PTRACE_SYSCALL_INFO_ENTRY (1)
                              and nr == the syscall the child is entering;
  PTRACE_SYSCALL again; wait; assert op == EXIT (2) and that `rval` is the result;
  finally PTRACE_KILL / DETACH and reap.
```

It fails today at the first assertion - `op == 2` on an entering stop, which is
what strace reports - so it is a counterfactual pin by construction: with the stop
sequence fixed it passes, and with the sequence broken it is red in the gate rather
than in a hand-run. The fix it pins is one of the two paths named above (`armed`'s
consume/re-arm pair or the legacy `at_exec_exit` early return), and the test's
first failing assertion also *says which*: whether the entry stop was missing
altogether (op was the previous call's exit) or the wrong op was written for a stop
that existed.

**The pin, run once: its expectations were the wrong half.** The program above was
written and run in the gate before landing, and it answered something better than a
red: the operation byte is **correct at both stops** -

    ok:    the entry stop says PTRACE_SYSCALL_INFO_ENTRY
    ok:    the exit stop says PTRACE_SYSCALL_INFO_EXIT
    FAIL:  the entry stop names the call being entered (getpid)
    FAIL:  the exit stop carries the call's result (the child's pid)

- and the two failures are the *test's* assumption, not the kernel's. The child is
stopped by `raise(SIGSTOP)` and resumes into the signal trampoline, so the first
syscall boundary after the resume is **`rt_sigreturn`**, not the `getpid` the test
wants to see; the kernel named that call correctly and reported its completion
correctly. The design therefore needs to walk stops until the entry's `nr` is the
call it made (expecting `rt_sigreturn` first), rather than assume the first stop is
it.

The program was reverted rather than landed: it fails, and a red default sweep
means the kernel is broken - the opposite of what this one says. The corrected
shape is what the next attempt writes, and the three checks it already passed are
the evidence that `PTRACE_GET_SYSCALL_INFO`'s op handling is not the bug the strace
crash suggested - the tracer's own desynchronisation has another cause and the next
instrument is the *stop sequence* (how many stops per syscall a `PTRACE_SYSCALL`
tracee produces), which the same test can measure by counting boundaries between
the resume and the `getpid` it is waiting for.

**The sequence, measured - and the stop that lied.** `t-ptrace-stops` printed the
boundaries of a `PTRACE_SYSCALL` tracee:

    stop 1: ENTRY nr=14      stop 2: EXIT rval=0
    stop 3: ENTRY nr=39      stop 4: EXIT rval=7      (getpid, the child's pid)
    stop 5: ENTRY nr=110     stop 6: EXIT rval=6      (getppid, the parent's)
    stop 7: ENTRY nr=231     child finished after 7 stop(s), 4 entr(ies)

So the pairs are correct, the numbers are the calls the child made, and a call that
never returns (`exit_group`) has an entry stop and no exit stop, which is Linux's
own shape. The desynchronisation therefore had to be a stop that is **not** a
syscall boundary answering as if it were one - and this kernel did exactly that:
`trace_syscall` fell back to the last call the task had entered for any other stop
(a signal delivery, the attach's `SIGSTOP`, an exec event) and answered `ENTRY`
with a stale number. `strace`'s startup probe sends a signal, asks for the
structure at that stop, and **rejects** an operation that is not
`PTRACE_SYSCALL_INFO_NONE` (its own check, quoted in `proc.rs`), then assumes the
stops alternate - one dropped stop away from treating every return as the next
call.

The fix is one fallback removed: `trace_syscall` describes a syscall only at a
syscall stop, and a signal stop answers `NONE`. The pin still owed is the pair
`t-ptrace-syscall-info` was trying to be: the NONE answer at a signal stop, and the
entry/exit pair walked *to* the call the child made (expecting `rt_sigreturn`
first), and the smoke test is `strace /bin/true` in a guest - which is what
motivated all of this.

**Where the ptrace thread stands, and what the gate did.** The fix and its pin are
committed (`fdc69f7`, `6add34c`); the pin's six checks were read green off a lane
(`a signal stop answers PTRACE_SYSCALL_INFO_NONE`, `the NONE answer still carries
the tracee's ip and sp`, `the entry stop names the call the child made (getpid)`,
`the exit stop carries that call's result`), and the smoke test the note asked for
passed on the real machine: `strace -o ... /bin/true` exits 0 with an 11-line trace
ending in `exit_group(0 <unfinished ...` / `+++ exited with 0 +++`, and
`strace -f /bin/sh -c true` exits 0 with 27 lines - where before the fix the same
attempt reported `ptrace_syscall_info.op == 2` and killed its tracee on a user page
fault at `0x8c`.

The x86 gate arm, however, aborted on **lane 1's 900 s timeout**, and that lane's
own serial log shows a *finished* sweep (`=== SUMMARY pass=34 fail=0`, `=== END`,
`mpos: reboot(0x4321fedc)`). A lane whose machine concluded but whose harness lost
the exit is this repository's documented flake shape, and its prescription is: kill
the lane's QEMU, re-run alone, quote the green run. **That re-run has not happened** -
the working tree at that moment carried another worker's in-progress
`drivers/virtio` block/poll changes (`drain_abandoned`, `note_blk_submit`, a kunit
suite), and a gate run builds the working tree, so a red there would not be a
verdict on this thread. The gate line for `fdc69f7`/`6add34c` is therefore **owed**,
to be taken on a tree that contains only the ptrace change.

**The pin was right and the gate proved it: a stop the tracer never hears.** On a
clean worktree at the ptrace fix the x86 arm reached the sweep and then **lane 3
timed out at 900 s**, and that lane's own table names the hang precisely:

    mpos:  slot 6 pid 6 name=/bin/t-ptrace-syscall-info  park 2  syscall 61 parks=89
    mpos:  slot 7 pid 7 name=/bin/t-ptrace-syscall-info  park 2  syscall 39 parks=34

Slot 6 is the test's parent parked in **`wait4`**, slot 7 its child parked with
**`getpid`** as its syscall - so the tracee has been resumed with `PTRACE_SYSCALL`,
has reached the entry of `getpid`, and is stopped there while the tracer waits for a
stop that is never reported. That is the *second* of the two candidates this section
had left for strace's desynchronisation (a stop that is missing, rather than one
whose operation byte is wrong), and it reproduces: the same pin passed in an earlier
run and hung in this one, so the delivery/report of a syscall stop between
`PTRACE_SETOPTIONS(PTRACE_O_TRACESYSGOOD)` and the first `PTRACE_SYSCALL` is racy.

The pin is therefore **reverted rather than landed**: it hangs the sweep, and a red
default sweep says the kernel is broken - which is true, but the fix for *this* one
is not written yet, and a hanging test is not a pin but a stop-the-line. The next
fix is on the stop's report side: a task parked in its syscall stop must make its
tracer's `wait4` answer, and the reading above (parent in `wait4`, tracee stopped in
the call) is the counterfactual the eventual pin will stand on. The ptrace fix that
did land (`fdc69f7`) stays: its own evidence is the smoke test on the real machine,
which the note above records.

**Where the missing report is *not*.** Reading the stop's two halves narrows the
search without closing it. `trace::park` **does** wake the tracer
(`t.sched.wake(tracer)`) before sleeping the tracee with no deadline, and the
collect side's predicate (`child_event_in`) asks what it should: the stop is
unreported, and for a traced stop it is reportable only to the task recorded as its
tracer (`task.trace.tracer == Some(me)`, which the same function's comment already
explains is what keeps a parent from collecting a born-stop its tracer has not
looked at).

So neither the wake nor the filter is obviously wrong, and the hang must be in
between: the tracer woke, asked, was told there is nothing, and parked again - which
means the question it asked was not the one `child_event_in` answers. The reading
that would close it is one line in `wait4`'s wake path: the child id it is waiting
on, the result its predicate gave after the wake, and the child's `stop.reported`
and `stop.traced` at that instant. That is the cheapest instrument left for this
bug, and until it is taken the fix would be a guess about which of the three
functions in the chain (`park`, the wake, `child_event_in`) is the one losing the
event.

**The gate line, finally taken - and it is red for two things this thread did not
touch.** On a clean worktree at the ptrace commits (no other worker's changes, pin
reverted), the x86_64 arm ran every lane to completion and then failed the arm:

    User tests: 210 programs over 6 lane(s)
    lane 0..5: 35 programs each, exit 33                       (every lane concluded)
    self-test (x86_64): mpos-kunit 32 passed, 0 failed

with two claims red inside the lanes:

    lane 1: FAIL:  clone(CLONE_NEWCGROUP) starts a child, view-rooted where its parent is grouped
    lane 5: FAIL:  the reply wakes the epoll wait
            FAIL:  the echo reply reads back        (t-epoll-socket, exit=1)

Neither is the ptrace change: `PTRACE_GET_SYSCALL_INFO` answers an operation byte,
and these are a cgroup-view assertion in `t-clone` and a socket/epoll wake in
`t-epoll-socket`. So **the gate at this commit was red before this thread's work**
(the earlier "self-test failed" runs were these, not the lane timeouts), and the
ptrace fix cannot take a green line until they are green or understood.

What that means for the ledger: the ptrace fix's evidence is the smoke test on the
real machine (strace of `/bin/true` and `strace -f` of `sh -c true`, both exit 0 with
complete traces, where before the fix the same attempt reported
`ptrace_syscall_info.op == 2` and killed its tracee). The two reds above are the next
work - each wants its own reading: `t-clone`'s cgroup assertion against what
`CLONE_NEWCGROUP` is supposed to root, and `t-epoll-socket`'s wake against the
socket's `poll_subscribe`/wake path (which is the same wake machinery this whole
section has been chasing).

**`t-epoll-socket` is read, and the wake was never broken: the fixture asked an
address the emulated wire cannot answer (measured).** The reading came from the
gate log's own per-claim lines rather than any new instrument, once a run was
allowed to keep its lane logs (`serial.log`, the x86_64 arm at
`f83c948`, repeated on a clean worktree to the same verdict - so it is
reproducible, not a flake):

    ok:    the raw ICMP socket opens          ok:    the child is reaped
    ok:    epoll_create1 hands back ...       ok:    the child exited clean
    ok:    ADD of the socket succeeds         FAIL:  the reply wakes the epoll wait
    ok:    fork succeeds                      FAIL:  the echo reply reads back

`the child exited clean` is the decisive one: the child `_exit`s 0 only when
`sendto` returned **28**, so the echo request *was* handed to the machine whole,
and the reply never came back. That separates the two halves the verdict line
could not - it is not the wake path losing an event the stack had, it is the
stack never being given one.

Why, measured rather than argued. A raw socket here lives on eth0 and never on the
loopback interface (this file's two-fabrics note: one socket cannot serve two
sets, and a raw socket's destination is a per-call argument), so an echo aimed at
`127.0.0.1` leaves by the virtual wire and is slirp's to answer - and QEMU's
user-mode backend does not carry ICMP at all (`Documentation/Networking`:
*"ping (ICMP) will not work"*). The packet is dropped host-side and no reply can
arrive whatever this kernel does. Confirmed end to end on the gate's own test
machine, one program in one lane of the sweep's own boot wiring, by changing that
one address and nothing else:

| peer the child pings | claims |
|---|---|
| `127.0.0.1` (what the test had) | `pass=0 fail=1` - the two reply claims red, the other seven green |
| `10.0.2.2` (slirp's gateway, which it answers for the host's loopback) | `pass=1 fail=0`, **9/9**, exit 33 |

Both runs are the same kernel binary and the same initramfs apart from that
constant, and the second is `=== END`-clean. So the wake this program exists to
pin - a parked `epoll_wait` ended by an arriving IP datagram, which is the
regression that once cost the network stack its frames - answers correctly; what
was wrong was the test's choice of address, and the earlier "9/9 in batch 34" was
a measurement of a different wire, not a regression since. The program's header
now says which address is asked and why, carrying this table, so the next reader
does not re-open the wake path for it. (The sibling question - whether slirp
answers the *gateway* under every host's QEMU build - is the fixture's now-named
dependency, the same shape `t-dhcp`/`t-dns` carry by living in the `external`
group; it is measured green on this host and the program names the address it
needs rather than assuming one.)

**The green gate line, taken at last - and the second red was not one.** With the
`t-epoll-socket` fixture corrected, a clean worktree at that commit and the x86_64
arm run whole:

    User tests: 210 programs over 6 lane(s)
    lane 0..5: 35 programs each, exit 33
    self-test (x86_64): pass=210 fail=0 (210 built)
    self-test (x86_64): mpos-kunit 32 passed, 0 failed
    exit 0

So the ptrace fix (`fdc69f7`) now stands on a green arm rather than only on the
`strace` smoke test, and `t-ns-mnt`'s cgroup claim - the ledger's other red - is
green in the same run: it is a **flake of the same lane-and-one-claim shape** the
`t-posix` priority claim has (`docs/notes/` §6.18's entry, and this file's
known-traps row), not a live bug, and a re-run is the answer to it as it is there.

One thing the two reds' reports *did* turn up, worth a line because it is a
weakness no claim currently catches: `t-ns-mnt`'s cgroup claim forks through the
raw `libc::syscall(SYS_clone, flags, 0)` - **two** arguments - while the same file's
other four clone claims go through its own `clone_raw`, which passes all five
(`flags, stack, parent_tid, child_tid, tls`). x86_64's `clone` reads five registers,
so the three the short call does not name are whatever the variadic trampoline left
in them: a garbage `child_tid` pointer is a birth that fails or faults for a reason
the claim would report as the kernel refusing the namespace. That is the shape of a
nondeterministic single-lane failure, and it is the first thing to rule out if the
claim goes red again - the fix, when it is taken, is to spell the call the way the
file's own helper already does.

**The cgroup claim's one-lane red, found and closed - and it was the test answering
both ways.** Running `t-ns-mnt` alone on the gate's own test machine turned the
earlier reading on its head: the claim printed **both** lines,

    ok:    clone(CLONE_NEWCGROUP) starts a child, view-rooted where its parent is grouped
    FAIL:  clone(CLONE_NEWCGROUP) starts a child, view-rooted where its parent is grouped
    FAILED
    PASS

and the harness counted `PASS`, because `Report::finish` is what prints the verdict
and the *last* one wins. Two things were wrong and both are this file's own
lessons, missed in this one claim:

1. **The clone's door named two arguments of the five x86_64's `clone` reads**
   (`flags, stack, parent_tid, child_tid, tls`), so `parent_tid`/`child_tid`/`tls`
   were whatever the variadic trampoline left in them - a garbage `child_tid` is a
   birth that fails for a reason the claim reads as the kernel refusing the
   namespace. Every other clone in the file goes through its own `clone_raw` with
   all five; this one did not.
2. **The child was never told to leave.** This clone is process-shaped (no stack),
   so the child returns from `clone_raw` and runs the parent's remainder - printing
   the claim a second time with `cloned_cgroup == 0`, i.e. a `FAIL` from the child
   beside the parent's `ok`. The file's two branches above already exit from the
   child (`libc::syscall(SYS_exit, 0)` then `std::process::exit(0)`); this one was
   added without that guard, which is exactly the `t-memfd-shm` rule the migration
   wrote down (a `check` after the fork is printed by both processes).

Either alone is enough to make the claim answer two ways, and which report landed
last is what a reader saw - so the 2026-10-26 gate's "one lane, one claim" red was
this, not a kernel answer and not an unrelated flake. Fixed both ways and measured
on the same machine, one program in one lane: one `ok:` for the claim, no second
line, `=== PASS t-ns-mnt`, `=== SUMMARY pass=1 fail=0`, exit 33.

The reading matters beyond this claim: a flake whose *own program* can print both a
pass and a fail is not the same thing as a flake in a service (the `t-posix`
priority and `t-clock-gettime` entries), and the two want different responses -
those are re-run and quoted green, this one had a bug to find.

The arm with **both** fixes in, on a clean worktree at `482127d`:

    User tests: 210 programs over 6 lane(s)
    lane 0..5: 35 programs each, exit 33
    self-test (x86_64): pass=210 fail=0 (210 built)
    self-test (x86_64): mpos-kunit 32 passed, 0 failed
    exit 0

So the ptrace thread that opened this section ends with a green x86_64 arm, a
named cause for each of the two reds it inherited, and no unproven fix in the
tree - which is what the section's whole ledger was for.

**The descriptor-restore candidate is measured and eliminated (`t-fd-restore`).** The
ledger above left two open questions for the `gendepends.sh` stall: which userspace
construct polls, and whether the redirect's own save/restore works. The second one is
answerable on its own and is now answered - it works - so it is off the list.

The pin is a new program, `t-fd-restore` (15 claims, ungroupped: it needs nothing
but the machine). It spells the exact shape `gendepends.sh` line 74 uses - save the
descriptor with `F_DUPFD_CLOEXEC`, `dup2` the file over it, read, `dup2` the
original back on the same number - and pins the invariant a caller depends on
rather than the mechanics `t-dup2` already covers: the round trip is symmetric, and
round N+1 starts from the state round N left. A hundred rounds, then a look at what
a *later* reader finds on that descriptor.

Measured: **15/15 on the guest, 15/15 on the host**, `=== PASS t-fd-restore`. Read
with the two host probes
(`probe_fd_restore.c`, `probe_pipe_ino.c`): a `for f in *;
do read a b c <"$f"; done` loop on a current Linux restores fd 0 to the shell's own
description after every iteration, and reads a different file each time - the
kernel here does the same, so **neither the restore nor a file's readiness at
end-of-file is the stall's cause**.

Three things the writing of it cost, each worth more than the claims:

1. **The first draft pinned nothing.** Deleting the restore from the loop left the
   program green, because the draft re-made the save slot from stdin every round -
   and a fresh `dup` of stdin *is* the original whatever the last round left
   behind, so the restore was redundant. Fixed by making the slot once, outside the
   loop; with that, deleting the restore turns `after the loop the descriptor is
   the shell's own stdin again` red. A claim that survives the change it names is
   the failure mode rule 4 exists for, and only the counterfactual run shows it.
2. **A pipe has no `st_ino` here.** The first fixture used a pipe for the
   "shell's own stdin", and the guest answered `st_ino == 0` where a current Linux
   answers a nonzero inode shared by both ends (`probe_pipe_ino.c`). The fixture
   claim failed, so every claim about the kernel that run was worthless - the
   program went red for a reason that was not the subject. A regular file is the
   stand-in now, and it is also the truer one: the stall's own line recorded
   `kind=0` (a file) on the descriptor.
3. **Three scripts must have three distinct first words.** The first draft had two
   beginning `#!/sbin/openrc-run`, so the "each round read the file it opened" claim
   could not tell three reads from two, and failed on a correct kernel.

Where that leaves the stall: the two questions this could answer are answered and
both are negative - the restore works and `read` at end-of-file is 0. What remains
is the one the ledger named first, and it is now the *only* candidate: which
userspace construct in busybox's `read` builtin blocks its signal mask
(`rt_sigprocmask`, syscall 14) and polls a regular file, and why it re-polls instead
of consuming to end-of-file. That is a question about the shell, and it is
answerable by reading busybox's `read` rather than this kernel.

The arm with `t-fd-restore` in it, on a clean worktree at `9161020`:

    User tests: 211 programs over 6 lane(s)
    lane 0: 36 programs, exit 33   (the new one rides lane 0)
    lane 1..5: 35 programs each, exit 33
    self-test (x86_64): pass=211 fail=0 (211 built)
    exit 0

one more than the 210 of the run before it, which is the added program and
nothing else.

**The userland candidate narrowed to the shell's own binary, measured off the image.**
With the kernel side eliminated, the remaining question was which userspace construct
polls - and the image answers most of it without a boot:

* the shell is **busybox 1.38.0** (`strings /bin/busybox`: `BusyBox v1.38.0
  (2026-10-25 19:58:26 UTC)`), and the *same binary* run here on a current Linux
  completes the loop shape cleanly - `for f in *; do read a b c <"$f"; done` over
  three scripts, `iterations=3`, rc=0 - including with openrc's own fd dance in
  front of it (`exec 3>&1 1>&2`, stdin `/dev/null`). So the shell, the loop and the
  redirect are all sound; nothing about the construct is wrong on a correct kernel.
* `gendepends.sh` itself (dumped from the image's root partition, 130 lines) has
  exactly one wait-shaped line - line 74's `read one two three <"$RC_SERVICE"` - and
  the script it heads with is `#!/bin/sh`, so its own `case` arm at 78-89 is the
  `#!` one.
* openrc is **0.63.2** (`/sbin/openrc`'s strings carry `0.63.2`, `RC_VERSION`, and a
  `poll: %s` error path beside `fork: %s`), so the `rt_sigprocmask` → `poll` pair the
  spin line recorded is openrc's own child-waiting, not a shell construct.

That last point is the reading that matters: `rt_sigprocmask` immediately before a
`poll` on a *file* descriptor is what a parent does around waiting for a child with a
saved mask - and openrc forks (`fork: %s`, `waitpid: %s`, `pipe2: %s` all in its
strings). So the spin is most likely openrc's own wait loop over a `pipe2`/`poll`,
with `fd=0` in the instrument's line naming the *inherited* descriptor rather than
the one the poll is on, and the mask dance being `sigprocmask`-around-`poll` the way
`pselect`/`ppoll` spells it.

What is *not* yet measured is which of those it is, and the difference matters: an
openrc-side loop is userspace's to fix, while a `ppoll` whose mask handling this
kernel gets wrong is ours. The one instrument that separates them is already in the
tree - the poll line prints the descriptor *and* the syscall before it - and it needs
`fd=` to be the number the poll was actually called with, which the next step is to
check it prints (it currently reports the *watched* descriptor, which for a `ppoll`
with a one-element array is what we want, but for a multi-descriptor poll would be
the first entry only). Until that is confirmed, the ledger's shape stops here rather
than guessing between the two.

The arm behind that instrument change, on a clean worktree at `35533e9`:

    lane 0: 36 programs, exit 33 · lane 1..5: 35 each, exit 33
    self-test (x86_64): pass=211 fail=0 (211 built)
    self-test (x86_64): mpos-kunit 32 passed, 0 failed
    exit 0

**The block layer's deadlock, read off the wire: a used-ring head nobody pops.** The
boot on a clean worktree at HEAD does **not** reach a login - 400 s of `cargo xtask
run` times out with the wire silent after `Populating /dev ... [ ok ]` - and the two
instruments that were finally pointed at it name the failure exactly.

The first of them was missing until now. The heartbeat fired only from the syscall
gate and the preempt path, so a machine where **every** task is parked printed
nothing at all, which is precisely the shape a deadlock has. Firing it from
`wait_for_interrupt` as well fixed that, and the very next boot said:

    mpos: heartbeat fill-owner=slot 10/pid 10 alive=true exited=false
                    fill-busy=true blk-busy=true blk-waiter=slot 10
    mpos:   fill=8805/8803(out=2 age=111304ms slot=10 syscall=4) run=0/0(out=0)
    mpos:   slot 10 pid 10 /sbin/udevd  park 4 (block_until_uninterruptible) parks=31670
    mpos:   slot 11..18 pid 11..18 /sbin/udevd  park 7 (ext4_slot_wait) parks=3..1670

so one udevd worker had held the ext4 fill claim for **111 seconds** while eight
siblings queued behind it, and it was itself parked waiting on a block transfer.
`parks=31670` at a 4 ms period is that task re-parking on the loss-recovery poll.

The second instrument says why the transfer never ends - the wait loop's own report,
printed once when it has gone 100 periods without an answer:

    mpos: blk stall: me=8 token=1 rounds=50  ring=Some(0) busy=true waiter=8
    mpos: blk stall: me=8 token=1 rounds=1000 ring=Some(0) busy=true waiter=8

**`token=1`, `ring=Some(0)`.** The submitted request owns token 1; the used ring's
head holds **token 0**, and it never moves. `virtio-drivers`' `pop_used(token, ..)` is
strictly FIFO - it reads `used.ring[last_used_idx]` and answers `Error::WrongToken`
when the id there is not the token asked for, and it advances `last_used_idx` only on
a successful pop. So one entry completed but left unpopped pins the head, and every
later transfer waits for a token that can never arrive. `peek_used() == Some(token)` -
the whole of this driver's wait condition - can never become true again, while
`busy=true waiter=8` means nothing else can even try. It is a self-lock: the owner of
the mailbox is the task waiting for the head to clear.

Which completion was left unpopped is not yet measured, and the shape the next
reading wants is one line where the pop happens, printing `peek_used()` afterwards:
the pop is inside `critical_section` after the wait, so a leftover there means the
device completed an entry the driver never saw (an abandoned submission from a
`transfer_sync` caller, or a completion delivered for a request whose task left the
loop by a path that does not pop). What is already certain is that the ring cannot
recover on its own: nothing in this driver pops an entry it did not submit, so a
single stray completion wedges the disk for the life of the boot.

Why the previous fixes did not reach it, which is the honest accounting: `93865d7`
and `4e927ce` both belong to the ext4 **claim** layer, and in this boot that layer is
healthy - `claim registrations=7041 handed-back=7041`, `claim-misses=0`. The stall was
one level *below* the claims, in the mailbox and the ring they sit on, and it only
became readable once the heartbeat could fire on an all-parked machine.

**The holder fix lands, and the boot still does not reach a login - which is now a
different fault, measured as such.** `d945e29` separates the block claim's *owner*
(`HOLDER`, cleared only by `finish_request`) from its *wake address* (`WAITER`, which
the completion handler must clear), so a living holder between its interrupt and its
own retirement is no longer pronounced dead after 100 ms. The effect on the boot is
exact: `blk stall` goes from **3 to 0**, no used-ring entry is left unpopped, and the
nineteen udevd workers no longer queue behind one ext4 fill claim. The gate is green
(`pass=211 fail=0`, `mpos-kunit 32 passed, 0 failed`, exit 0).

The boot, however, still stops after `Populating /dev ... [ ok ]`, and the second
reading says the block layer is not the reason. The idle-firing heartbeat prints, at
the stall:

    mpos: heartbeat fill-owner=none run-owner=none fill-busy=false
                    run-busy=false blk-busy=false blk-waiter=none
    mpos:   slot 1 pid 1 /sbin/init   park 4 syscall 61 (wait4) parks=369   <- frozen
    mpos:   slot 2 pid 2              park 1 block_until_on   parks=201..    <- ticking
    mpos:   slot 10 pid 10 /sbin/udevd park 2 syscall 281    parks=6578     <- frozen

**Every device and every cache is idle** - the ext4 fill and run claims are free, the
mailbox is free - and the only task moving is slot 2, once per five-second heartbeat.
No openrc process is in the table at all, so `openrc sysinit` has finished and
retired; `init` is parked with `parks=369` and does not move.

That is the shape of a **lost child-exit wake**, not of a stuck disk: `init` waits in
`block_until_child_event`, whose predicate is `exit_code(id).is_some() ||
child_event_in(..)`, and it never becomes true even though nothing can produce the
event any more. The instrumented predicate printed **nothing**, which is itself the
reading - the wait is not spinning on a false predicate, it is asleep on a wake that
already happened. `parks=369` also tells us it parked *once* and stayed, so the
event it is waiting for was consumed or recorded before it slept, or recorded against
an id it is not asking about (`wait4(-1)` is `P_ALL`; the diagnostic names a single id).

**The ledger's next step, and it is narrow:** the wake a child's death sends its
parent, checked against the `P_ALL` shape busybox init actually uses - whether
`wake(parent)` is handed before the parent is in the sleep queue, and whether the
`retired` record outlives the slot reuse that `take_retired_current` performs. The
instruments are all in the tree now (`/proc/<pid>/wchan` with park sites, the
all-parked heartbeat, and the child-exit predicate's own report), so this is a
reading of `wake` and `RETIRED`, not another field trip through the drivers.

**Why this matters for the accounting.** The block deadlock was real, measured and is
fixed. It was not the whole bug, and it was not the first one either: the boot has now
been stopped by four distinct faults, each visible only once the one before it was
fixed - the claim's single registration (`93865d7`), the unbounded device wait
(`f761cc4`), the claim leak on death (`4e927ce`), and the holder-as-guess
(`d945e29`). That is the honest reason a change of a thousand lines has cost far more
than a thousand lines to make boot: the faults are **layered**, and no instrument can
see layer N+1 until layer N stops moving, because a task asleep on a fault never
reaches the code that has the next one.

**The remaining stall is a leaked fill claim, and the counter says so exactly.** With
`d945e29` in, the block layer's own deadlock is gone (`blk stall` 0, no unpopped used
entry), and the next boot's instrument reads the stall one level up - in the ext4
cache's fill scratch, not in the device:

    mpos:   wakes calls=23365 hits=22032 misses=1333 claim-hits=4343 claim-misses=0
            fill=8771/8769(out=2 age=201134ms slot=10 syscall=4) run=0/0(out=0)
    mpos:   slot 10 pid 10 /sbin/udevd  park 4 (block_until_uninterruptible) parks=4376..50068
    mpos:   slot 17..19 /sbin/udevd      park 7 (ext4_slot_wait) parks=3..7

Two facts, and the first is the answer:

1. **`out=2`** - the fill lifecycle counters say two fills were *begun* and never
   *ended*. The cache serves exactly one fill at a time (`fill_busy` is one flag), so
   two outstanding claims is not a busy cache, it is a violated invariant - and the
   `age=201134ms` dates both leaks to the first minutes of the boot, long before the
   stall. The claim has to come back exactly once per `Step::Go`, and twice it did not.
2. **The counters also falsify what the heartbeat appears to say.** `blk-waiter=slot
   10` and `park 4 … syscall 61` are the *last* values the task wrote, not its current
   ones: `blk-waiter` is only stored on a *successful* `begin_request` (a failed claim
   leaves it alone) and `PARK_SITE` is documented as "a task that parked once and is
   now running keeps its last site". So reading them as "udevd holds the block and is
   in wait4" is wrong; the trustworthy fields are the ones with a *counter* beside
   them, and `parks` climbing at ~400/s on slot 10 while `fill out=2` sits at 201 s is
   the pair that actually describes the stall.

**The next reading is one line in `ensure_block`'s `Step::Go` arm**, printing
`claim.at()`, the task, and the syscall when `end_fill` is reached - against the same
line at `note_fill_begin`, so the two unpaired ones name themselves. The suspect is a
`Step::Go` that never reaches `read_at` (an early return or a panic-adjacent path
between the claim and the device call), because `note_fill_end` sits immediately after
`end_fill` on the only path that has one.

**Where this leaves the four-fault accounting.** The boot has now been stopped by:
the claim's single registration (`93865d7`), the unbounded device wait (`f761cc4`),
the claim leak on *death* (`4e927ce`), the holder-as-guess (`d945e29`), and now the
claim leak on a *living* task - `out=2` with both leaks dated to boot. Each was only
visible after the one before it stopped moving. That is why a thousand-line change has
cost many thousand lines to make boot, and it is worth writing down plainly: the
change added four new waiting contracts across drivers, vfs and sched, and shipped
none of them with an invariant assertion. `out != 0` at quiescence is exactly such an
assertion, and it exists now precisely because this bug needed it.

**The stall's cause, finally read: a `wait4` on a slot number that got reused.** With
`d945e29` in, the boot's remaining stop is not a device, not a claim and not a
deadlock. Three paired readings close it.

The fill claim is innocent, and the earlier `out=2` was a different boot's residue -
this run's own counters are exact:

    mpos: fill BEGIN ... / mpos: fill END ...   11367 pairs, diff 0
    fill=11367/11367(out=0 none) run=0/0(out=0)

with every device and cache idle at the stall and `age=3ms` on the heartbeat. The
question is only who is asleep on what, and the child-wait entry answers it:

    mpos: childwait id=7 me=6 alive=true code=None
    mpos: waitchild enter: parent=1 alive=true code=false

`me=6` is **openrc**, and it is in `wait4(7)`; `alive=true` says slot 7 holds a
non-exited task, `code=None` says there is no exit record for it. Both are true
because the child that slot *was* has already gone:

    mpos: child exit: id=7 tgid=7 group_dead=true others=[] parent=Some(6)

so slot 7's pid 7 exited, its record was collected, and the **slot was reused** -
`task_alive` asks `t.tasks.get(id.0).map(!exited)`, so a `TaskId` that outlived its
task and now names a different one answers `true` for ever. `block_until_child_event`'s
predicate is `exit_code(id).is_some() || child_event_in(t, id, ..)`, and with slot 7
reused both halves are false: the exit record is gone, and the new occupant has not
exited. openrc sleeps on it with `u64::MAX` - no deadline - so nothing ever wakes it,
init's own `wait4` on openrc never returns, and inittab's later lines (`openrc boot`,
`openrc default`, the four gettys) are never reached. Every resource idles because
nothing is wrong with the resources.

**This is a wait identity bug, not a scheduler one:** a `wait` names a child by
`TaskId`, and a `TaskId` is a **reusable slot index**, so the identity the caller is
waiting on survives the task it meant. Linux does not have this problem because
`struct pid` is allocated per process and outlives the slot; this kernel's table has
the slot as the identity, and every waiter that parks on `id` inherits the reuse.

**The next step is narrow and it is a design question, not a probe:** either a
waiter's identity must be pinned while anyone waits on it (a generation counter per
slot, checked with the id, is the cheapest shape - `TaskId` becomes slot+generation),
or a parked child-wait must re-check that the slot still names *its* child instead of
merely a live task, and give `ECHILD` once it cannot. The first is the honest fix -
the second makes reuse a visible error where Linux has none - and the measurement
that decides it is whether `take_retired_current`'s record already carries a
generation. The instruments to confirm either are in the tree: the child-wait's own
`id/alive/code` line, the `child exit` line with its tgid and parent, and the
all-parked heartbeat.

**The five-fault accounting, now complete.** This boot has been stopped in turn by
the claim's single registration (`93865d7`), the unbounded device wait (`f761cc4`),
the claim leak on death (`4e927ce`), the block holder taken for a guess (`d945e29`),
and now a `wait4` identity that reuse outlives. The first four are fixed and the gate
is green; the fifth is a design gap in `TaskId`, not a regression from that change -
which is the honest split, and the reason "fix the commit" could never be the whole
answer: only two of the five are *that* commit's, and the rest were latent until its
changes made the boot get far enough to reach them.

**The identity bug, read to the bottom: `task_alive` answers "is there a live task in
this slot", not "is this the child I am waiting for".** Three probes close it, and the
last one corrects the previous entry's guess.

The exit record is not being stolen. Instrumenting `take_retired_for` shows who takes
each record, and the waiter is taking its own:

    mpos: retire take: id=7 by=6 tracer=None      (8 such takes for id=7)
    mpos: cw id=7 me=6 alive=true code=None retired_ids=[]

262 takes across the boot, distributed over the ids that exited. `by=6` is **openrc
itself**, so nothing is stealing its child's record: openrc took it, eight times over
the boot, once per `wait4(7)` call. There is no retry loop in `handle_wait`, so those
are eight separate syscalls from openrc's own userland loop - each one returning, and
openrc asking again.

What makes the last one never return is the predicate's first half. At the stall
`RETIRED` is **empty** - every record has been collected - and:

    mpos: cw id=7 me=6 alive=true code=None retired_ids=[]

`task_alive(7)` is `t.tasks.get(7).map(|task| !task.exited)`: it asks whether **slot 7
holds a non-exited task**, which after a reuse is a different process entirely. So the
predicate is false on both halves - no record to collect, and "a live task" that is not
openrc's child - and `block_until_on_interruptible` sleeps with `u64::MAX`. openrc is
waiting for a child that is gone, on a slot number that now belongs to somebody else.

**This is the correction to the previous entry:** it blamed slot reuse for *hiding* the
record. The record was never hidden - openrc consumed it correctly, eight times. What
reuse breaks is the **liveness half** of the predicate, which has no notion of identity
at all. That is a sharper and cheaper statement: the fix does not have to version every
`TaskId`, only to stop treating "slot occupied" as "my child is alive".

**The shape the fix wants, and why the obvious one is wrong.** `task_alive(id)` cannot
be the question a child-wait asks; the wait has to know whether the slot still names
*its* child. Two candidates, and the second is smaller than the previous entry assumed:

1. **A generation counter per slot** (`TaskId` = slot + generation): correct, and the
   cost is that `TaskId` is compared and stored across sched, vfs and the drivers, so
   it is a wide change. The `Retired` record would carry the generation it retired, and
   a waiter would match on it.
2. **A per-slot pid** already exists for exactly this reason - `Retired` carries
   `numbers`, "the pid numbers the dead process had at every level of its namespace
   chain", and its own note says it is carried *because the slot is free by the time a
   wait reads the record*. The same reasoning applies one step earlier: a **live**
   check should ask the slot's pid, not its occupancy. A child-wait that compares
   `pid_of(slot)` with the number it was given answers "my child is still there" or
   "that slot is somebody else now", without versioning anything.

The measurement that decides between them is whether a slot's pid number is drawn from
a source that cannot repeat within the lifetime of a waiting parent - if it can, option
2 is a heuristic and option 1 is the honest one. That is one probe of the pid
allocator, and it is the next step, not this entry's claim.

**Status of the boot, stated plainly.** With `d945e29` in, the block deadlock is fixed
and gated; the boot still stops after `Populating /dev ... [ ok ]`, and the reason is
this child-wait identity. Five faults have now stopped this boot in turn; four are
fixed. The fifth is not a regression from the change that started this thread - it is a
latent identity assumption that only became reachable once the boot got that far.

**The decider, and it rules out the cheap fix: in the init namespace a pid *is* the
slot, so the number repeats.** `crates/pidns` was read for the question the last entry
left open - can a slot's pid number repeat inside a waiting parent's lifetime - and it
answers plainly, in its own header and in `number_of`:

    pub fn number_of(&self, slot: usize) -> Option<u32> {
        if self.is_root() {
            return Some(slot as u32);
        }
        ...

so **the root namespace has no table at all: its numbers are the slot numbers.** The
header states the consequence itself - "a pid here *is* the task table slot
(`sched::policy::TaskId`), and a slot number is both global and reused" - and then
names exactly this hole:

> "the *init* namespace still numbers by slot, so slot reuse there is exactly what
> `docs/notes/` §7.1 records as an open problem, unmoved by this crate"

**The boot never leaves the root namespace**, so it sits in precisely the case the
crate documents as unsolved. That settles the choice: option 2 from the previous entry
(a child-wait comparing the slot's *pid number*) cannot work, because in the init
namespace that number is the slot and therefore repeats - it would be the same bug with
one more indirection. **A generation counter per slot is the fix**, and it is the only
one of the two that is sound where this boot actually runs.

Two things the reading also turned up, both worth fixing in the same pass:

1. **The cross-reference is dangling.** `crates/pidns`'s header points at "`docs/notes/`
   §7.1" for this open problem and §7.1 does not carry it - the phase header's open item
   is weston's cursor, and no entry in that section mentions slot reuse. A citation a
   reader cannot follow is worse than no citation, and this one hid the bug's own
   documentation from every session that walked past it.
2. **The non-root half is pinned and the root half is not.**
   `a_released_number_is_spent_rather_than_reused` covers the table, which is the half
   that already works; nothing pins "the init namespace numbers by slot", so the one
   property that makes this boot's stall possible is the one with no test beside it.

**So the shape of the work, in order:** version the slot (`TaskId` gains a generation,
set when the slot is reused), have `Retired` carry the generation it retired, make a
child-wait match on `(slot, generation)` instead of `task_alive(slot)`, and pin it with
a host test that reuses a slot under a blocked parent - the first pin in this tree that
would have failed for the boot this thread has been chasing. The wide part is `TaskId`'s
reach across sched, vfs and the drivers; that is a refactor commit of its own, green on
its own, before the behaviour change.

**The `ECHILD` guard lands, the permanent wait is gone, and the boot gets one stage
further - where a sixth thing stops it.** `626f58a` makes `block_until_child_event`
ask `waitable` before it parks: the same parent-and-kind question `child_event_in`
already asks before reporting anything, so a slot that is still this caller's child
parks exactly as before and a slot that now belongs to a stranger answers `ECHILD`.
Measured, one boot on a clean worktree: the two permanent waits are **gone** - slots 6
and 7 no longer appear in the table and no `childwait` line is printed - so openrc,
which used to sleep on `wait4(7)` for ever, retires and the boot advances. Gate green
(`pass=211 fail=0`, `mpos-kunit 32 passed, 0 failed`, exit 0).

What stops it now is a different waiter, and the table says so plainly:

    mpos:   slot 1 pid 1 /sbin/init  park 4 (block_until_uninterruptible) syscall 61 parks=368  (frozen)
    mpos: heartbeat age=0ms fill-owner=none run-busy=false blk-busy=false blk-waiter=none

`init` itself is in `wait4` with `parks=368` frozen, every device and cache idle, and
no openrc process left in the table. So this is init waiting for a child that is not
coming - the *same class* of bug the guard just fixed, one level up: the guard protects
`block_until_child_event`, and init's wait reaches it through the `P_ALL` path
(`wait_any_child_event`), which is a **different entry point** and was not given the
same treatment. That is the honest reading of the state: the fix is correct and
measured, it is not the last one, and the next one is the wildcard sibling of the same
question.

**On the six-fault accounting, and what it says about the original question.** This
boot has now been stopped in turn by: the claim's single registration (`93865d7`), the
unbounded device wait (`f761cc4`), the claim leak on death (`4e927ce`), the block holder
taken for a guess (`d945e29`), a named `wait4` on a reused slot (`626f58a`), and now
the wildcard `wait4` on the same. Four of the six came from the change this thread
started with; two (`626f58a` and its wildcard sibling) are the slot-as-identity
assumption that `crates/pidns` documents as unsolved for the init namespace, and which
only became *reachable* once the boot got far enough.

That is the direct answer to "a few hundred lines in, thousands of lines of fixes, and
it still does not boot": the change did not introduce one bug, it introduced **four new
waiting contracts across drivers, vfs and sched with no invariant assertions**, and the
boot then surfaced two latent identity assumptions that had never been exercised past
that point. Each fault is only *reachable* once the one before it stops moving, because
a task asleep on fault N never executes the code holding fault N+1. No instrument can
collapse that ordering - but the instruments now in the tree (the all-parked heartbeat,
the park-site `wchan`, the claim lifecycle counters, the child-wait's `id/alive/code`
line, and the paired `fill BEGIN`/`END`) make each successive fault a *reading* rather
than a hunt, which is the difference between this stage of the work and the first.

**The next step is the wildcard half, and it is small:** `wait_any_child_event` /
`child_alive_for` must answer the same "is there still a child that can report" question
with the same `waitable`-shaped care, so `init`'s `wait4(-1)` retires with `ECHILD`
once every child is really gone instead of parking on a slot that was reused. The
measurement that will confirm it is the same one: `parks` frozen on slot 1 with every
resource idle, then a login prompt.

**The wildcard guard lands too (`1b36efb`), and the next reading is a *different* fault:
a leaked fill claim with the mailbox held by init.** Gate green on both guards
(`pass=211 fail=0`, `mpos-kunit 32 passed, 0 failed`, exit 0). `wait_child_event` now
asks `has_matching_children` before it parks - "something live, or something
collectable" - which is what `do_wait` tests before it sleeps; the guard is the
wildcard sibling of `626f58a`'s and was needed for the same reason (the caller's own
`has_children` look is one step earlier than the park).

The boot still stops after `Populating /dev ... [ ok ]`, and the reading is now a
different shape - the counters name it without ambiguity:

    mpos: heartbeat fill-owner=slot 10/pid 10 alive=true exited=false
                    fill-busy=true run-busy=false blk-busy=true blk-waiter=slot 1
    mpos:   fill=8762/8760(out=2 age=171328ms slot=10 syscall=4) run=0/0(out=0)
    mpos:   slot 17..20 /sbin/udevd park 7 (ext4_slot_wait)
    blk stall: 0        (the device layer is not stuck)

Three facts, and they are at a **different layer** from the last two faults:

* **`out=2`** - two fills were begun and never ended, `age=171328ms`, so the leak is
  171 s old. `out=2` against a cache that serves one fill at a time is a violated
  invariant, not a busy cache. The earlier reading that dismissed this as "the previous
  boot's residue" was **wrong**: it reproduces, and it is the current fault.
* **`blk-waiter=slot 1`** - init holds the device mailbox. So the same task that is
  parked in `wait4` also owns a block transfer, which is the `out=2` leak's other half:
  a claim whose owner never retired it and never released the device.
* **`blk stall: 0`** - the block layer's own wait is fine. `d945e29` holds. The leak is
  *above* the device, in the ext4 cache's claim lifecycle, exactly as `4e927ce` left it
  when it covered only the death case.

**So the ordering is now: five faults fixed, and this is the sixth-and-seventh read
together** - the fill lifecycle leaking on a *living* task (`out=2`) and the device
mailbox being held past the transfer that took it (`blk-waiter=slot 1`). The next
instrument is the paired `fill BEGIN`/`fill END` line already proved out in an earlier
worktree: it produced 11367 perfect pairs in a boot where nothing leaked, so running it
on a boot that leaks will name the unpaired `Step::Go` directly.

**The honest summary of where this thread stands.** The commit that started it
(`eca7398`, +1011 lines across drivers/vfs/sched) has now been followed by seven
distinct faults, five fixed and gated, and the boot still does not reach a login. The
reason is not that the fixes are wrong - each is measured, pinned where a pin is
possible, and green - but that the change **added four waiting contracts and shipped no
invariant assertion for any of them**, so each fault had to be found by booting.
`fill out != 0` at quiescence and `blk-busy with a parked non-submitter` are exactly
those assertions; both exist now, which is why this stage produces readings instead of
hunts.

**The `out=2` leak is intermittent and was not the stall's cause; init is now parked on
an empty table, which means a stale `RETIRED` record is the live suspect.** The paired
`fill BEGIN`/`END` instrument - the one that produced 11367 perfect pairs in an earlier
worktree - was run again on a boot with both wait-guards in, and this time it read:

    FILL B = 11377, FILL E = 11377, diff = 0
    fill=11377/11377(out=0 none) run=0/0(out=0)

so **neither fill leaked on this boot**. The `out=2 age=171328ms` reading from the
previous one is therefore **intermittent**, and the correction has to be recorded
against myself twice over: first I dismissed `out=2` as the previous boot's residue
(wrong - `out` is per-boot state and it reproduced), then this boot shows it does *not*
reproduce every time (so it is a race, not the standing cause). Both statements are in
the ledger now because both were made.

What the clean boot shows instead is the sharpest reading of the whole thread:

    mpos: heartbeat fill-owner=none run-owner=none fill-busy=false
                    run-busy=false blk-busy=false blk-waiter=none
    mpos:   slot 1 pid 1 /sbin/init  park 4 syscall 61 (wait4) parks=384   <- frozen
    mpos:   (slots 6, 7, 8 - openrc, udev-trigger, openrc-run.sh - all gone)

Every resource is free, no child process exists, and `init` still sits in `wait4` with
`parks=384` frozen. The two guards return `NoChild` when *no child can report* - so the
one way this state is reachable is that `has_matching_children` still answers **true**:
its second arm is a scan of `RETIRED`, and a record that nobody can collect keeps that
answer true for ever while `scan_child_event` finds nothing to report. That is a
*third* identity question, and unlike the first two it is about the record's ownership
rather than the slot's generation: `sel.names_retired(..)` plus
`retired.tracer.is_none_or(|tracer| tracer == parent)` decides who may collect, and a
record whose collector has gone is uncollectable by construction - permanently
"something to wait for" and permanently unreportable.

**So the next step is one question, and the instruments answer it directly:**
enumerate `RETIRED` at init's stuck wait (the same `mpos: cw ... retired_ids=[...]`
line built earlier and thrown away with its worktree) and see whether a record for one
of init's children survives with a tracer or a parent that will never come back. If it
does, the fix is to treat an uncollectable record as **not** a reason to park - which is
the same shape as the two guards just landed, applied to the record list instead of the
slot table.

**Where the thread honestly stands.** Seven faults have stopped this boot; five are
fixed and gated green (`93865d7`, `f761cc4`, `4e927ce`, `d945e29`, `626f58a`,
`1b36efb`); the boot still does not reach a login. Every fault has been found by booting
with an instrument, never by reading, and each became reachable only after the previous
one stopped moving. That is the cost of a change that added four waiting contracts
across drivers, vfs and sched without a single invariant assertion - and it is the
answer to the question this thread began with.

**The stall is the ext4 slot claim, held by a worker that is itself waiting on the
device - and `out=2` does reproduce.** Two readings close the question the previous
entries kept circling, and the second corrects the "intermittent" label recorded one
entry ago.

**Reading one: what `init` actually asks.** Instrumenting `handle_wait` for pid 1 shows
the argument and both guards side by side:

    mpos: init wait4 pid=-1 opt=0x1 has_children=false has_match=false
    mpos: init wait4 pid=-1 opt=0x0 has_children=true  has_match=true

`init` uses `wait4(-1)`, and it alternates a `WNOHANG` poll (nothing to report) with a
blocking one (something to wait for). The blocking form is **correct** - a parent with
a live child may block - so `init` is not the bug and neither guard is wrong. What the
alternation shows is that `init` is in busybox's main wait loop with a live child that
never changes state, which is the *symptom*, not the cause.

**Reading two: the cause, and it is the ext4 slot claim.** The same boot's table and
counters:

    mpos: heartbeat fill-owner=slot 10/pid 10 alive=true fill-busy=true
                    blk-busy=true blk-waiter=slot 10
    mpos:   fill=8787/8785(out=2 age=161256ms slot=10 syscall=4) run=0/0(out=0)
    mpos:   slot 14..20 /sbin/udevd  park 7 (ext4_slot_wait) parks=2..7   <- all frozen
    mpos:   slot 10 /sbin/udevd      park 4 syscall 4 (stat)             <- re-parking

**Seven udevd workers are parked on `ext4_slot_wait`** - `claim_park::wait(SLOT_WAIT,
..)` on `cache.loading(block)` - and slot 10, the fill's owner, is itself re-parking in
`stat` against a block transfer. So the claim is held by a task that cannot finish the
transfer, and the workers wait for a `loading` flag only that task can clear.

**`out=2` reproduced here** (`age=161256ms`, a different boot from the `11377/11377
diff=0` run). Both readings are in the ledger because both were made: it does not leak
every boot, and it does leak in this shape. The honest statement is that the leak is
*conditional on this deadlock occurring*, not that it is random - a fill whose owner
stalls mid-transfer is exactly the unpaired `end_fill`.

**What was tried and reverted, and why it is recorded as reverted.** The hypothesis that
slot 10 was *re-entering* `transfer` while holding the claim (the ext4 bounce path does
read the device from inside a fill) was implemented - `begin_request` answering `true`
when `HOLDER == me` - and it **did not change the boot at all**: same `out=2`, same
`blk-busy=true`, same seven workers parked. It was reverted rather than kept, because a
change that does not move the reading is not evidence, and this tree does not carry
unproven fixes. What that rules out is worth the commit: **the owner is not re-entering
its own claim**, so the transfer it is waiting on is one it submitted and that never
completed - which points at the *completion* side, not the claim side.

**The next reading, precisely.** `blk-waiter` in the heartbeat is a *mirror* that
`begin_request` writes on success and `complete_irq`/`finish_request` clear, so it has
already been shown (two entries ago) to be a last-written value rather than a live one.
The question "who holds the device *now*, and who is waiting on it" needs the live pair
read in one place: `HOLDER` and `WAITER` from `blk_irq`, printed beside the ext4 slot
that is loading and the task that owns it. That is one line in the heartbeat and it
separates "the owner's transfer never completed" from "the owner's transfer completed
and its retirement was lost" - which are different fixes, and the boot cannot tell them
apart today.

**The bottom of the stack: the block device's completion interrupt stops being
delivered, and the counter proves it.** The live-pair instrument - `HOLDER` and `WAITER`
read straight out of `blk_irq` beside the interrupt count, rather than trusting the
heartbeat's last-written mirror - gives the reading this whole thread was missing:

    mpos: heartbeat fill-owner=slot 10/pid 10 alive=true fill-busy=true
                    blk-busy=true blk-waiter=slot 12 holder=12 waiter=12 irq=9268
    mpos:   slot 12 /sbin/udevd  park 4 (block_until_uninterruptible) parks=19653

and the count sampled three times across eighteen seconds:

    irq=9268   irq=9268   irq=9268

**`irq` does not move.** The handler chain is intact and complete - `BLK_IRQ_VECTOR`
0x42 → `virtio_blk` → `service_blk` → `complete_irq` → `IRQ_COUNT`, with the LAPIC EOI
afterwards - so what has stopped is not the software path but the **delivery**: the
device is no longer raising the vector, or the vector is masked. Meanwhile slot 12
holds the mailbox (`holder=12`) and is the recorded waiter (`waiter=12`), re-parking at
`19653 × 4 ms ≈ 78 s`, which is `WAIT_NS` exactly. One task, holding the device,
waiting for a completion nothing will deliver.

That closes the causal chain this section has been walking down since the boot's first
stall, and every link is now measured rather than argued:

    device interrupt stops  ->  holder never sees `completed`
      ->  `transfer`'s wait loops on `WAIT_NS` for ever
      ->  the ext4 fill claim it owns is never `end_fill`ed  (`out=2`)
      ->  seven udevd workers park on `ext4_slot_wait`
      ->  `udevd` never finishes its work, so `openrc sysinit`'s udev-trigger never returns
      ->  `init`'s `wait4(-1)` has a child that never changes state
      ->  inittab's later lines (`openrc boot`, `openrc default`, four gettys) never run

**`out=2` is therefore explained, not mysterious:** it is what a fill looks like when its
owner is stalled mid-transfer. The two readings that disagreed (11377/11377 diff=0 in one
boot, `out=2` in two others) are the same rule under different interrupt luck - which is
also why it looked "intermittent" and why that label was wrong.

**The next step, and it is a different subsystem from everything above:** why the MSI-X
vector stops being delivered after ~9268 completions. Three candidates, each with a
measure, and they are cheap to separate: (1) the device's ISR was never read, so virtio
holds the line asserted and the MSI controller has nothing new to send - the ack a
virtio-pci driver owes is `read(isr)` after the used ring is consumed, and neither
`complete_irq` nor `finish_request` reads it; (2) an interrupt was delivered while the
vector was masked and never re-armed (the `used_event` / `avail_event` pair); (3) the
queue's `should_notify` bookkeeping stops notifying once the used index and the event
index agree. (1) is the one that fits "works 9268 times, then never again", because an
unread ISR latches and blocks further MSI-X messages on that vector - and it is the
first thing to measure, by reading the ISR in `service_blk` and printing what it held.

**Where the thread stands, honestly.** Seven faults have stopped this boot; the six
fixed and gated are `93865d7`, `f761cc4`, `4e927ce`, `d945e29`, `626f58a` and `1b36efb`.
The seventh is this interrupt delivery, and it is **underneath** the block layer the
previous six were found in - so the boot still does not reach a login, and this entry
does not claim otherwise. What has changed is the quality of the question: it is no
longer "why does the boot stop" but "why does MSI-X vector 0x42 stop being delivered
after 9268 completions", which is one probe away from an answer.

**Confirmed in the crate's own source: the block driver never reads the device's ISR, so
the line stays asserted and MSI-X stops delivering.** The candidate this entry's
predecessor ranked first is now a measured fact rather than a hypothesis, and the
evidence is a two-line comparison.

`virtio-drivers`' PCI transport says exactly what the acknowledgement is for:

    fn ack_interrupt(&mut self) -> InterruptStatus {
        // Reading the ISR status resets it to 0 and causes the device to
        // de-assert the interrupt.
        let isr_status = self.isr_status.read();
        ...

and `VirtIOBlk` exposes it as `ack_interrupt(&mut self)`. The network driver uses it -
`src/net/mod.rs`'s `irq_service` calls `device.net.ack_interrupt()` with the comment "it
is what lets the next arrival raise the vector again". **The block driver never calls
it.** `service_blk` is `complete_irq()` and nothing else:

    fn service_blk(&self) {
        #[cfg(mpos_msi)]
        drivers::virtio::blk_irq::complete_irq();
        #[cfg(not(mpos_msi))]
        drivers::virtio::mmio::complete_irq();
    }

so after the device raises the vector the ISR stays set, the virtio-pci transport never
de-asserts the interrupt, and the MSI controller has nothing further to send. That is
the `irq=9268` freeze read above, and it explains the shape rather than contradicting
it: the line is not a one-shot, it dies whenever the device's next completion arrives
while the ISR is already latched - which is late in a busy boot, after thousands of
completions, not at the first one.

**Why the fix is not a one-liner, and what it needs.** `ack_interrupt` takes
`&mut VirtIOBlk`, and the block device is **not held in a `static`** the way the network
stack's is (`blk.rs`'s only static is `IRQ_ARMED`) - it lives behind a `RefCell` inside
whatever owns the driver, and interrupt context may not take that borrow. The network
driver's answer is the pattern to copy: a module-level `static` the interrupt side can
reach without the task-side borrow, exactly as `net::irq_service` reaches
`stack.eth.device`. So the work is: give the block module an interrupt-reachable handle
that can perform the ISR read, call it from `service_blk` beside `complete_irq`, and
keep the read itself bounded and lock-free (one MMIO read, no allocation - the
interrupt-context rule). That is a driver-structure change of the kind `d945e29` was,
not a predicate tweak, and it should land as its own commit with the `irq=` reading as
its counterfactual: before, frozen after some thousands; after, monotonically rising.

**The complete causal chain, now with its root named and sourced:**

    device ISR never read  ->  virtio-pci never de-asserts  ->  MSI-X stops delivering
      ->  `irq` freezes  ->  the holder never sees `completed`
      ->  `transfer` re-parks on `WAIT_NS` for ever
      ->  its ext4 fill is never `end_fill`ed  (`out=2`)
      ->  seven udevd workers park on `ext4_slot_wait`
      ->  udev-trigger never returns, `openrc sysinit` never finishes
      ->  `init`'s `wait4(-1)` has a child that never changes state
      ->  inittab's `openrc boot`, `openrc default` and four gettys never run

Every link is measured. The root is a **missing acknowledgement in one driver**, and the
six faults fixed before it were real but were all *downstream* of the boot being unable
to get past udev - which is why fixing them each moved the stall a step without ever
reaching a login.

**The ISR-read fix was built, measured, and it does not move the boot - so the missing
ack is not the root cause either.** This entry exists to record a **negative result**
that cost a full build-and-boot cycle and that would otherwise be re-attempted, and to
correct the entry above it.

The change was exactly what the previous entry called for: a module-level
`IRQ_DEVICE: Mutex<RefCell<Option<Arc<VirtioBlk>>>>` in `blk.rs` holding a borrow-free
clone of the owner, so the handler's path is one `critical_section`, one `&mut
VirtIOBlk`, one MMIO read; `pub fn ack_interrupt_irq()` doing that read; a registration
in `VirtioBlk::init` before the owner is handed out; and `service_blk` calling it beside
`blk_irq::complete_irq()`. It compiles on both machines (the aarch64 MMIO transport
already acknowledges inside its own `complete_irq`, so only the PCI path needed the
call - that asymmetry is real and was verified in `mmio.rs`).

Measured on a clean worktree, one boot, with `irq_count()` added to the heartbeat:

    mpos: heartbeat irq=8971 age=0ms fill-owner=slot 10 ... blk-busy=true blk-waiter=slot 21
    mpos: heartbeat irq=8971 ... (eight seconds later, unchanged)

**`irq` is still frozen.** `IRQ_COUNT` is incremented *inside* the handler, so a frozen
count means the handler is not running at all - the acknowledgement cannot be the
missing step, because the code that would perform it never executes. What the boot did
show is that it is **not the same stall**: `blk-waiter` moved from slot 12 to **slot
21**, so the boot now gets a different (and later) udevd worker stuck, which means the
earlier `slot 12` reading was one instance of a recurring shape rather than a single
wedged task.

So the ranking in the entry above was **wrong**, and the correction is: reading the ISR
is something this driver *should* do (the crate says it de-asserts the line, the network
driver does it, and the asymmetry is a real defect) - but it is **not** what stops this
boot, and it must not be landed as a fix for it. The change was reverted rather than
kept, on this repository's rule that a change which does not move the reading is not
evidence; the analysis is preserved here so the work is not repeated.

**What the frozen count narrows it to.** The handler is on `BLK_IRQ_VECTOR` 0x42, the
IDT entry is installed, MSI-X entry 0 is unmasked and pointed at the LAPIC, and the
vector is EOI'd on the way out - all verified by reading. A frozen count therefore means
the **MSI-X message itself has stopped arriving**, and the candidates are now below the
driver: (1) the device never raises again because it believes the queue is not ready
(the `avail_event`/`used_event` notification pair - `should_notify` answering false
because the two indexes agree); (2) the LAPIC's vector is masked in the ISR/TMR by a
delivery that never completed; (3) the MSI-X table's entry was rewritten (the pflash /
9p / GPU drivers also program MSI-X, and a table mapped twice is a table written by two
owners). (3) is the one that fits "works thousands of times, then stops" with a clean
handler, and it is testable: read MSI-X entry 0 back at the stall and compare it with
what `msix::enable` wrote.

**The real cause, and it is the one this section first suspected: a used-ring head that
nobody pops. The frozen interrupt count was a *consequence*, not the cause.** A
non-invasive probe - five lines inside `transfer`'s wait loop, in task context where the
device borrow is legal, printing the used-ring head and the interrupt count every 500
rounds - gives the reading that closes this:

    mpos: blk probe: me=13 token=1 head=Some(0) irq=9699     (32 samples, all identical)

**`token=1`, `head=Some(0)`, and both frozen.** The request this task submitted owns
token 1; the used ring's head has held **token 0** the whole time. `virtio-drivers`'
`pop_used(token, ..)` is strictly FIFO - it reads `used.ring[last_used_idx]` and answers
`Error::WrongToken` when the id there is not the token asked for, advancing
`last_used_idx` only on a successful pop - so an entry at the head that no task will pop
pins every later completion behind it.

**The causal order is the reverse of the last two entries.** `irq=9699` in every sample
means the device delivered **9699 interrupts** before this state was reached, so the MSI
path was healthy; and it stops here because with token 1 stuck the driver submits no
further request, so the device has nothing to complete and raises nothing. Reading the
ISR (`6de21ef`'s reverted attempt) therefore could not have helped, and that negative
result is now explained rather than merely recorded. The line that matters is not "why
did interrupts stop" but **"whose completion is sitting at the head of the used ring,
and why was it never popped"**.

**The answer is already in the tree, in another worker's uncommitted change, and that is
why HEAD cannot boot.** `src/drivers/virtio/mod.rs` - uncommitted in this working tree -
carries `drain_abandoned`, whose own doc says exactly what it is for: "an abandoned entry
… the originals are gone, so dummies stand in", called from `transfer` before the claim's
submission. It pops completed entries whose submitter never came back. **HEAD does not
have it**, so a `transfer` that leaves an entry completed-and-unpopped - a task killed
mid-flight, or the `transfer_sync` fallback path - wedges the disk for the rest of the
boot. That is the whole stall, and it is the mechanism this section guessed at three
entries ago ("a used-ring head nobody pops") before chasing two wrong causes past it.

**What this means for the fix, concretely.** The drain must land - and it is not this
thread's to land as a drive-by, since it is another worker's in-progress work with its
own self-test suite (`blk.rs`'s `selftest_submit_and_abandon` builds exactly the
abandoned-entry shape on purpose, which is how the shape came to be understood). What
this thread can honestly contribute is the *evidence* it now has: the exact signature
(`head=Some(token0)` frozen while a later token waits, `irq` frozen at whatever count
the abandonment happened at, `blk-waiter` naming whichever udevd worker is unlucky), and
the fact that it reproduces on every boot at a different token and a different slot.

**Corrected summary of the seven faults.** The boot has been stopped by, in the order
they became reachable: the claim's single registration (`93865d7`), the unbounded device
wait (`f761cc4`), the claim leak on death (`4e927ce`), the block holder taken for a guess
(`d945e29`), a named `wait4` on a reused slot (`626f58a`), the wildcard `wait4` on the
same (`1b36efb`), and finally **the unpopped used-ring head**, which is the one that
actually keeps the machine from a login and which `drain_abandoned` closes. The first six
were real and are fixed and gated; each of them was *downstream* of this one, which is
why fixing them moved the stall a step at a time without ever reaching the login prompt.

**`drain_abandoned` closes the used-ring wedge - measured - and the boot still does not
reach a login.** The combination was built and booted: HEAD plus the other worker's
uncommitted `virtio/mod.rs` and `blk.rs`. It compiles, and the drain fires **once**, on
the exact entry this section has been chasing:

    mpos: blk drain: token=0 submitter=6 status=RespStatus(3) drained=1
    mpos: heartbeat fill-owner=none run-owner=none fill-busy=false
                    run-busy=false blk-busy=false blk-waiter=none

`token=0`, `submitter=6` - the head that had pinned every later completion, popped by the
rule written for it. **The used-ring wedge is real and the drain fixes it**: after that
one line the block layer is completely idle for the rest of the boot, with no `blk stall`,
no `out=2`, no udevd workers on `ext4_slot_wait`.

**And the boot still stops after `Populating /dev ... [ ok ]`.** So the honest statement,
which corrects this entry's predecessor once more, is that the unpopped head was **a**
blocker and **not the** blocker: fixing it removes every block-layer symptom at once
(which is why it looked like the cause) and leaves the boot in exactly the same place.
The signature of what remains is now the cleanest it has been in this whole section -
`init` parked in `wait4`, `parks=369` frozen across 20 heartbeats (~100 s), **no openrc
process in the table at all**, and every device and cache idle. A parent asleep on a
child that has already gone.

**Which is the shape `626f58a` and `1b36efb` were supposed to prevent**, and the reason
they do not is not yet known - that is the next question, and it is a *scheduler*
question about `P_ALL` collection, not a driver one. The two guards ask `waitable` /
`has_matching_children` before parking; if `init` is still asleep with the table empty,
then one of them answered true when it should not have, or `init` never reaches them.
The instrument needed is the one that was thrown away with its worktree twice now: the
child-wait's own `id / alive / code / retired_ids` line at `init`, kept this time.

**The ledger's honest state after this.** Eight faults have stopped this boot. Seven are
fixed and gated (`93865d7`, `f761cc4`, `4e927ce`, `d945e29`, `626f58a`, `1b36efb`, and
the drain, which is another worker's and uncommitted here). What remains is a wait that
parks with nothing to wait for. Three times in this thread I named a cause, implemented
it, and watched the boot not move - the ISR read, the re-entry claim, and (as *the*
cause) this drain - and each time the lesson was the same: **a mechanism that explains
the symptom is not the same as the mechanism that causes it**, and only a
build-and-boot that reaches a login can tell them apart. The instruments that make that
distinction cheap are now all in the tree; what has been expensive is believing an
explanation before the boot confirmed it.

**`init` never enters the child wait at all - it parks on an *uninterruptible* site that
`wait4` does not use.** The instrument that was thrown away twice was finally kept: a
line at `block_until_child_event`'s guard printing `id / guard / alive / code / retired`
for pid 1. With the drain also in, one boot gives:

    mpos: INITSYNC ...            <- zero lines, all boot
    mpos: blk drain: token=0 submitter=6 status=RespStatus(3) drained=1
    mpos: slot 1 /sbin/init  park 4 (block_until_uninterruptible) syscall 61 parks=369
    heartbeats: 12, slot 1's `parks` frozen at 369 throughout

Three facts, and together they move the question off the scheduler:

1. **Zero `INITSYNC` lines.** `init` never reaches `block_until_child_event`, so neither
   `626f58a` nor `1b36efb` is even on the path it is stuck on - which is why two rounds
   of fixing the child-wait guards changed nothing about this boot. That is the answer to
   "why did the guards not prevent it": they are never called.
2. **`park 4` is `block_until_uninterruptible`** (`PARK_SITES[4]`), and **`wait4` has no
   uninterruptible park anywhere in its path** (verified: no `block_until_uninterruptible`
   in `child_exit.rs` or `proc.rs`). So the site the heartbeat prints is a *stale last
   value*, exactly as `PARK_SITE`'s own doc warns ("a task that parked once and is now
   running keeps its last site").
3. **`parks=369` frozen across 12 heartbeats** with every resource idle means `init` is
   not parking and not progressing - and `parks` is only incremented by a park, so the
   number says nothing about where `init` is *now*. Combined with (2) that leaves one
   reading: `init` is **running or spinning**, not asleep, and `PARK_SITE` is telling us
   where it last slept rather than where it is.

**So the next probe is not a child-wait one at all.** It is: is `init` inside the kernel
or in ring 3? A task that is spinning in ring 3 shows as `park 4` with a frozen `parks`
and a live `syscall 61` - which is exactly this - and a task spinning in the wait loop of
`handle_wait` would show the same. The instrument that separates them is a sample of the
held `syscall`/`ip` pair over time (the boot's `#NM`/preempt path already has the frame),
or simply adding a print to `handle_wait`'s entry for pid 1 and seeing whether it repeats.
**The one thing this section should not do again is name a cause before that reading** -
three times now (the ISR read, the re-entry claim, the drain as *the* cause) a mechanism
that explained the symptom was implemented and the boot did not move.

**Where the thread honestly ends this round.** The block layer is now clean and measured
clean (`drain` fires once, then `fill-owner=none`, `blk-busy=false`, no stalls, no `out=2`
for the rest of the boot). The six scheduler/driver faults fixed earlier are gated green.
The boot still stops after `Populating /dev ... [ ok ]`, and the remaining fault is
narrowed to one question - *is `init` asleep or spinning, and on what* - which is a
five-line reading away, with every instrument needed already in the tree and the
`PARK_SITE`-is-stale trap now written down so it is not misread again.

**The last layer is not a kernel fault at all: `init` is respawning a `getty` that has no
`/dev/tty1` to open, because OpenRC was told not to mount `/dev`.** Two probes close it,
and the second one turns the whole framing around.

**`init` is not stuck - it is cycling.** Instrumenting `has_children` for pid 1, printing
which slots are live and what slot 6 is:

    mpos: HASKIDS alive_for=true  live=[0,1,2,3,4,5,6,63] s6=Some("slot6 exited=false parent=Some(1) tgid=6") n=21
    mpos: HASKIDS alive_for=false live=[0,1,2,3,4,5,63]    s6=None                                             n=22
    mpos: HASKIDS alive_for=true  live=[0,1,2,3,4,5,6,63] s6=Some("slot6 exited=false parent=Some(1) tgid=6") n=24

**slot 6 appears, exits, and is recreated, over and over**, and it is `init`'s own child
(`parent=Some(1)`). That is not a stuck wait - it is **`respawn` working**. `inittab` has
`tty1::respawn:/sbin/getty 38400 tty1`, busybox `init` forks it, the child dies at once,
`init` reaps it and forks another. The earlier readings that looked like "init asleep on
a child that never changes state" were the *gaps* between respawns, and the `parks=369`
freeze was simply that `parks` counts parks and this loop parks rarely - it burns CPU in
`fork`/`wait` instead. `handle_wait`'s own instrument shows the alternation directly:

    mpos: WAIT4IN pid=-1 opt=0x1 n=32 haskids=false     <- WNOHANG reaps the dead getty
    mpos: WAIT4IN pid=-1 opt=0x0 n=33 haskids=true      <- blocking wait for the next one

**Why the getty dies: there is no `/dev/tty1`.** The boot's own line says it:

    mpos: * /dev will not be mounted due to user request

OpenRC's `dev` service carries `keyword -containers` in this Alpine version, so it skips
the `/dev` mount - and nothing else creates the device nodes. `inittab`'s four respawn
entries then name `tty1..tty4`, `/sbin/getty` (a busybox symlink, so present and
executable) tries to open `/dev/tty1`, fails, and exits; `init` respawns it. The loop is
correct behaviour on a machine with no device nodes, and **no login prompt is possible
without them**.

So the honest final statement of this thread's boot:

* the **kernel** faults are fixed and gated - seven of them, plus the used-ring drain
  (`drain_abandoned`) which is another worker's and which the measurement shows closes
  every block-layer symptom;
* what remains is **the image's `/dev`**: `udevd` runs healthily (`epoll_pwait`,
  `parks` climbing, no stall, every resource idle) but it is a *udev* daemon, not a
  `devtmpfs` mount, and OpenRC's own `dev` service declined to mount one.

That is a **rootfs configuration** question - whether this image should mount `devtmpfs`
at `/dev` (Linux's own answer, and what `udev` expects), or carry static nodes, or have
the kernel publish a `devtmpfs` the initramfs hands over - and it is *not* the driver or
scheduler work this section has been doing. It belongs in `docs/ROOTFS`/`rootfs.toml`
territory and in a session that is looking at the image rather than the kernel.

**The ledger closes here, and this is what it cost.** Eight faults stood between this
commit and a login. Seven were real kernel faults, all now fixed with measured
counterfactuals and a green gate: the claim's single registration (`93865d7`), the
unbounded device wait (`f761cc4`), the claim leak on death (`4e927ce`), the block holder
taken for a guess (`d945e29`), a named `wait4` on a reused slot (`626f58a`), the wildcard
`wait4` on the same (`1b36efb`), and the used-ring head that nobody popped (`drain_abandoned`,
verified by boot). The eighth is the missing `/dev` mount, which is the image's.

**Four times this thread named a cause, implemented it, and watched the boot not move** -
the ISR read, the claim re-entry, `out=2` as the cause, and the drain as *the* cause. Each
was a mechanism that explained the symptom and was not the mechanism that produced it.
The one habit that finally worked was refusing to act on an explanation until a probe had
either falsified it or shown a login - and every probe that did work is now in the tree:
the all-parked heartbeat, the park-site `wchan` with its stale-value trap documented, the
claim lifecycle counters with `out`, the live `HOLDER`/`WAITER`/`irq` triple, the paired
`fill BEGIN`/`END`, and the child-wait's `id/alive/code/retired` line.

**The `/dev` hypothesis is tested and it is only half right: the respawn loop stops, the
login still does not come.** This is a measured correction to the entry above, which
blamed the missing `/dev` for the whole remaining stall.

The test was the honest one: a `::sysinit:` line mounting `devtmpfs` on `/dev` before
`openrc sysinit`, built into the image, with a diagnostic printing the result:

    ::sysinit:/bin/sh -c 'mount -t devtmpfs devtmpfs /dev; echo DEVTMPFS_RC=$?; ...'
    ...
    DEVTMPFS_RC=0
    crw-rw-rw-    1 root     root        4,   1 Jan  1  1970 /dev/tty1

**The mount works and `/dev/tty1` exists.** And the respawn loop does stop - the earlier
boot had slot 6 being created and destroyed repeatedly (`live=[..6..] s6=Some(..parent=Some(1))`
alternating with `s6=None`); this one has **no slot 6 at all**, `parks=385` instead of 369,
and 41 heartbeats of quiet. So the missing node *was* why the getty died, and that half of
the previous entry is confirmed.

**But there is still no `mpos login:`.** And the last boot shows a second thing going
wrong that the previous readings had not had: `fill=9174/9173(out=1)` - a **single** fill
claim leaked, with `fill-owner=none`, which is the intermittent shape seen once before
and dismissed once before. So the state after fixing `/dev` is: no getty cyclically
respawning, no block wedge, `udevd` healthy on `epoll_pwait`, one fill claim outstanding,
everything else idle, and no login prompt.

**What that means, stated without guessing.** Two things are now known and separate:
(a) the `/dev` mount is **necessary** - without it the getty cannot run at all, and with
it the respawn storm ends; (b) it is **not sufficient** - the boot still does not print a
login. What remains is unattributed, and the two candidates the readings support are the
leaked fill (`out=1` with no owner, which would stall whatever udev worker touches that
block next) and the possibility that the getty is running but its output is not reaching
`console=ttyS0` (the kernel's own banner says the shells are on `tty1..tty6` and the wire
carries the *active* console, so a getty on `tty1` while `ttyS0` is current would be
silent - the `^A 1` switch is the test, and this session could not deliver it because
`cargo xtask run` hands QEMU `/dev/null` on stdin).

**That is the exact next measurement, and it needs no kernel change:** boot with a fifo
on QEMU's stdin, send `^A 1`, and see whether a login prompt appears. If it does, the
boot has been *working* since the `/dev` mount and the whole stall was a console-selection
artefact. If it does not, the leaked fill is the next thread. `cargo xtask run` needs
`--mode terminal` with stdin from a fifo for this; the recipe is in this section's earlier
entries and works.

**The drain lands as code, with its pin and both machines' gate lines.** The
`drain_abandoned` the two entries above measured is committed now, and the commit carries
the parts a fix here owes:

- **The rule it rests on**, stated where it is enforced (`drivers::virtio::drain_abandoned`):
  the mailbox's one-transfer-in-flight means the claimant is the only task with a chain in
  the ring, so a completed entry at the head that is not the claimant's token has **no
  owner by construction** - popped with dummy buffers standing in for the originals, which
  is safe because `HalImpl::unshare` moves nothing (no DMA bounce, no cache flush) and the
  shape handed back (`[req][data][resp]`) matches every chain this module submits.
- **Four call sites**: the parked and the synchronous submit of both transports. The
  synchronous one needs it for its own reason - the crate's `add_notify_wait_pop` waits for
  *any* used entry and then pops its own token, so a stale head answers `WrongToken` and
  the call leaks **its own** entry behind it, which is a second way the wedge is built.
- **The leaker is named**: a queue-sized table records each token's submitter at the
  submit site, and the drain's line answers `submitter=N` for what it pops (on the boot:
  `blk drain: token=0 submitter=6 status=RespStatus(3) drained=1`).
- **The pin**: `blk-drain.a_ring_entry_nobody_retires_is_drained_by_the_next_reader`, at
  `Phase::Scheduler` (it claims the mailbox and parks). Both transports implement
  `SelftestBlk::selftest_submit_and_abandon` for the test build - submit a real read,
  wait for the device's answer, release the claim and *walk away* - which builds the
  abandoned shape without waiting for a task to die in the arm. On the machine:

      drain: abandoned token 0 at the ring's head
      mpos: blk drain: token=0 submitter=0 status=RespStatus(3) drained=1
      drain: the next reader completed past the abandoned head
      mpos-kunit: blk-drain.a_ring_entry_nobody_retires_is_drained_by_the_next_reader OK

  The case also asserts the read after the wedge answers the same bytes a clean control
  read did, so it pins the *data* path and not only the liveness.

Gate, this commit: x86_64 `pass=211 fail=0 (211 built)`, `mpos-kunit 33 passed, 0 failed`;
aarch64 `pass=210 fail=0 (210 built)`, `mpos-kunit 33 passed, 0 failed` (33 is the old 32
plus this case); host unit suite green. The desktop boot's remaining stall - `init` parked
in `wait4` past a child that is already gone - is the thread below this one and stays
open; the drain closed the block layer's whole contribution to it, measured as "no
`blk stall`, no `out=2`, no workers on `ext4_slot_wait`" for the rest of the boot.

**The ninth fault is the exit path itself: a task the picker will never schedule
again parked on a device transfer.** The boot's remaining stop after the drain
carried two readings, and both name the same door. The heartbeat showed a
leaving `openrc` holding the fill scratch from inside its own death -
`fill-owner=slot 6 ... fill-busy=true` with `syscall=231` (`exit_group`) and the
claim's age in the hundreds of seconds - and a second boot read
`fill=9174/9173(out=1)` with `fill-owner=none`, the same leak with the owner
record already cleared. The mechanism under both: the exit path's two vfs hooks
each started a **device transfer**. The locks hook walked the batch of open
files and asked every `File` for its `(dev, ino)` through `File::metadata()` -
an ext4 inode read, which goes through the block cache and becomes a virtio-blk
transfer when the inode-table block had been evicted - and the inotify
close-event path read `metadata()` twice (`key_of`'s ino, `emit`'s kind). The
teardown marks the task `exited` **before** these hooks run, and the picker
never schedules a task whose `exited` flag is set, so the transfer's park is
the machine stopped: the claim leaks (`out=1`, then `out=2` where a second
dying task queued behind the first), everything above waits, and the boot
freezes one line after `Populating /dev ... [ ok ]`. Linux does none of this:
`locks_remove_posix` asks the lock table, not the filesystem.

**The fix takes each exit-path question from a door that cannot park.** Three
changes, each pinned:

* `Inode::number()` answers the node's own number without reading storage. The
  default goes through `metadata()`, honest for every caller in task context;
  ext4 overrides it with the number the handle already holds. `inotify::key_of`
  uses it, so the watch key is free on every filesystem.
* A watch records `is_dir` when `inotify_add_watch` adds it (the syscall half
  already read the kind for `IN_ONLYDIR`'s refusal), so a self-event's
  `IN_ISDIR` comes from the record and `emit` reads nothing at all;
  `emit_rec`'s subject kind became `Option<bool>` - `None` means the watched
  node itself, whose kind the watch keeps.
* The locks hook releases **by owner** from the lock table instead of walking
  the descriptor batch: the table already knows every `(dev, ino)` a process
  holds, so the descriptors are not needed at all. The selector (`take_owned`)
  is a pure function the host tests pin, and the wrapper wakes each freed
  file's waiters outside the borrow.

The close-event path's pin is a counterfactual of the strongest kind available
on the host: an `Inode` whose `metadata()` **panics**. With the old
metadata-reading `key_of`/`emit`, the first line of
`the_close_event_path_reads_no_metadata` dies; with the fix, the whole door
answers from `number()` and the recorded kind. The locks selector's pin
(`a_dying_owner_gives_up_every_lock_on_every_file`) holds the table shape the
boot's fix rests on: the owner's locks go from every file they name, the
distinct files come back to be woken, and a stranger's lock on the same file
survives.

**The MMIO claim wait gets the same re-armed registration the ext4 cache
already has.** The aarch64 boot lost a different wake in the same family: `eend`
opening a file stopped one line after `Starting busybox syslog` with the
mailbox `busy` and its `waiter` naming a slot that no longer held a transfer.
The claim wait registered **once**, before the first sleep; a waiter woken
while another claimant took the device between its wake and its re-check slept
again unregistered, and no later `finish_request` could reach it. The
registration now runs before **every** sleep through the armed primitive
(`block_until_uninterruptible_armed`, the shape `vfs::ext4::claim_park` already
uses), the registration itself is idempotent per task, and the pin is a boot
suite of its own - `mmio-mailbox.the_claim_wait_registers_once_however_often_it_is_armed`,
which `Mailbox` can run without any device on either machine
(`mpos-kunit` 33 → 34 cases).

**The tenth fault, found by the gate itself: the completion wake's sentinel
collided with the boot slot.** The first rerun of the aarch64 arm after the two
fixes above hung one lane **inside the drain suite** - after
`drain: abandoned token 0 at the ring's head`, the third read never completed,
and the lane's heartbeat carried the whole diagnosis: the tick alive (the
heartbeat prints), slot 0 frozen with `parks=2`, site 4 (the completion wait),
and `wakes calls=0` - **no wake was ever delivered the whole boot**. Slot 0 is
a task: the boot context the scheduler adopts (`BOOT_SLOT`), which is exactly
the task the self-test suites run on. Both block transports gated the
completion wake on `waiter != 0`, so a submitter on the boot slot recorded
`waiter=0` and the handler **skipped its own wake**. The PCI sibling carries
the same gate but its wait has a deadline (f761cc4), so the lost wake costs it
one 4 ms poll; the MMIO wait was still the plain
`block_until_uninterruptible` - a sleep with no deadline, only a wake can end
it - and the race (the completion interrupt landing after the submitter
parked) parked the boot task for the machine's life. One lane in twelve: the
window is the few instructions between the flag check and the sleep, which is
why twelve lane boots of the same binary hung exactly once.

**The fix is the sentinel and the clock, both transports.** `waiter`'s
no-waiter value is `usize::MAX` on the MMIO mailbox and the PCI `WAITER` alike,
so a wake for slot 0 is a wake like any other; and the MMIO completion wait now
runs `block_until_uninterruptible_until` - the deadline-carrying shape whose
"one poll per period for a wire that lost the wake" its own loop already knew
how to serve, the same fix the PCI transfer got when its boot wedged. Neither
wait depends on the other: the sentinel makes the wake arrive, the deadline
bounds every wait whose wake might never come.

**And the boot reaches a login prompt.** With all of it in - the exit path's
three no-park doors, the re-armed claim wait, the sentinel and the clock - the
desktop image boots end to end on a plain `cargo xtask run --arch x86_64
--mode terminal`:

    Welcome to Alpine Linux 3.25.0_alpha20260805 (edge)
    Kernel 0.1.0 on x86_64 (/dev/tty1)
    mpos login:

and the heartbeat's slot table reads the whole picture: four `getty`s parked in
`block_until_nanos` waiting for input (no respawn storm), `udevd` on `epoll`,
`syslogd`, `crond`, `dbus-daemon`, `seatd`, `udhcpc`, `logger` - the
`openrc default` runlevel's full service set - with `fill=12752/12752(out=0)`,
no `blk stall` line and no drain line for the whole boot, `claim-misses=0`, and
21 heartbeats of a live machine. The `/dev` half the earlier entry tested
(devtmpfs mounted by the initramfs's own `/init`, the `devfs` service told to
skip the remount) is what the gettys run against; the login prompt arrives on
the wire through the console multiplexer carrying `tty1`, the current console.

**Gate, this pass.** x86_64 `pass=211 fail=0` (211 built), `mpos-kunit 34
passed, 0 failed`; aarch64 `pass=210 fail=0` (210 built), `mpos-kunit 34
passed, 0 failed`; host unit suite 639/0. The first aarch64 rerun's lane 3 hang
is the tenth fault above - the measurement that named it, not a flake to re-run
past.

**The ledger closes at ten.** The boot was stopped, in the order they became
reachable: the claim's single registration (`93865d7`), the unbounded device
wait (`f761cc4`), the claim leak on death (`4e927ce`), the block holder taken
for a guess (`d945e29`), a named `wait4` on a reused slot (`626f58a`), the
wildcard `wait4` on the same (`1b36efb`), the unpopped used-ring head (the
drain), the missing `/dev` mount (the image's, devtmpfs from the initramfs),
the exit path's device I/O (this pass), and the completion wake's sentinel on
the boot slot (this pass). Each became reachable only after the one before it
stopped moving; every one is fixed with a measured counterfactual; and the
login prompt is the run that tells them apart, which is what the thread's own
rule demanded of every explanation it ever named.

**`PTRACE_GET_SYSCALL_INFO` and the `PEEK` family: the raw syscall ABI, measured
on the host (2026-10-27).** `t-ptrace`'s host run was the probe: its
`PTRACE_GET_SYSCALL_INFO` checked for `Ok(80)` at every stop, and its
`PEEKDATA`/`PEEKUSER` passed `data = 0` as every libc wrapper appears to. The
raw calls say otherwise, measured on Linux 7.2.11:

* `GET_SYSCALL_INFO` returns the size the *stop has*, not the size the caller
  asked for: **24** at a `NONE` stop (through `arch`), **80** at an entry (through
  `args`), **33** at an exit (through `is_error`). A caller's smaller buffer is
  **truncated** - asking with `addr = 1` writes one byte and still returns 80 -
  and `addr = 0` writes nothing. `mpos` answered 80 at every stop and refused a
  buffer below 80 with `EINVAL`; both are now Linux's: the record is built in a
  local, `min(addr, available)` bytes are copied, and the available size is
  returned.
* `PEEKTEXT`/`PEEKDATA`/`PEEKUSER` take `data` as a **pointer** to the word and
  return `0`; `data = 0` is `EFAULT` (`Bad address`). The libc `ptrace` wrappers
  pass a local and turn the 0 into the word, which is why the man page's
  "returned as the result" reads true from a libc caller and false from the raw
  syscall. `mpos` returned the word directly, and the test - written through the
  raw `SYS_ptrace` door - agreed with it; both now follow the raw ABI.
  `POKETEXT`/`POKEDATA`/`POKEUSER` keep the value in `data`, unchanged.

The pins are in `t-ptrace`: the three stop sizes, a one-byte truncated prefix that
still reports 24, and the `PEEK`/`POKE` split. The host run is green on all three
ptrace programs after the fix, and both gate arms read `pass=211/210 fail=0` with
`mpos-kunit 34/0` (2026-10-27).
The test also had three host-only bugs this exposed: its walk loops accepted only
`80` (an exit before the wanted entry stopped the walk), it had not set
`PTRACE_O_TRACESYSGOOD` before asking for a call number (so Linux reported `NONE`
at every boundary), and it read a `-1` word as an error because `errno` was not
cleared before the call.

## The renderer the GL card actually picks — measured 2026-10-29 — and the frame that does not reach the scanout

The record this file ended on (and the ROADMAP rows it fed) said the renderer on a
`virtio-gpu-gl-pci` boot was still **llvmpipe**, because Mesa could not identify the
node its devpath named, and that the devpath under `virtual/` was the standing lead.
Both halves of that sentence are now measured false on the current tree, and the
remaining gap is a different one: a client renders with the GL card and its frame
still does not reach the scanout.

The instrument is the one the record names — the desktop image booted under QEMU with
a temporary `/etc/local.d/zz-probe.start` and the mirror console (`console=ttyS0
console=tty0`), so the kernel's own output and the probe's are both on the serial.
The image was rebuilt from the current tree (`cargo xtask build --arch x86_64`, then
the boot files refreshed through `MPOS_XTASK_MODE=mirror`), so nothing below is a
reading of a stale image. The probe's findings were read back from the root
partition's `/root/probe.txt` after the boot.

**The card, on this tree.** `/dev/fb0` is `1280x800, 4000 KiB`, and the 3D half is
negotiated:

    virtio-gpu: 1280x800, 4000 KiB at /dev/fb0
    virtio-gpu: virgl=1 context_init=1 cursorq=1 capsets=2 cached=2 mask=0x6

**The node's identity is real, and it is under the PCI function.**
`readlink -f /sys/class/drm/card0` → `/sys/devices/pci0000:00/0000:00:04.0/drm/card0`;
`class/card0/device` and `dev/char/226:0/device` both → `../..`; the function's
`subsystem` → `/sys/bus/pci`. udev runs and its database has walked the path:
`/run/udev/data/c226:0` carries `E:ID_PATH=pci-0000:00:04.0`,
`E:ID_PATH_TAG=pci-0000_00_04_0`, `S:dri/by-path/pci-0000:00:04.0-card`, and
`udevadm test /sys/class/drm/card0` ends with `DEVLINKS=/dev/dri/by-path/pci-0000:00:04.0-card`.

The "no `ID_PATH`" reading an earlier probe reported was an artifact of the query
form, not a defect: `udevadm info -q all -n /dev/dri/card0` prints the `P:`/`N:`/`S:`
and `E:` lines it derives, but not the database's own `E:ID_PATH` variables; asking
the database (`/run/udev/data/…`) or running the rule (`udevadm test`) shows them.
Both defects the earlier record named — udev never started, the node said it was
virtual — are closed.

**The renderer is virgl.** `eglinfo -B -p gbm` exits 0 and reports on the GBM,
surfaceless and device platforms:

    OpenGL core profile renderer: virgl (AMD Radeon 780M Graphics (radeonsi, phoenix, ACO, DR...))
    OpenGL ES profile version: OpenGL ES 3.2 Mesa 26.2.5
    EGL version: 1.5

`kmscube` agrees and runs a frame loop on this renderer — EGL 1.5 with the GBM and
`dma_buf`-import extension set, `OpenGL ES 3.2 Mesa 26.2.5`, GLSL ES 3.20, `renderer:
"virgl (AMD Radeon 780M Graphics (radeonsi, phoenix, ACO, DR...)"`, and no error line
in its 5.5 KiB of output. It is killed only because it loops forever: with
`timeout -s KILL 12` it dies at the budget (`rc=137`), which is the group-death fix
(`06-process-management.md` §6.37) doing its job.

**The presentation was there all along — the instrument was blind to it.** What
the *kernel's own* log printed before this boot was the four `RESOURCE_CREATE`
lines and no switch, which read as "the presentation never happens". QEMU's
virtio-gpu trace answers the question directly, and the answer is the opposite: on
one 12 s `kmscube` run the device sees `virtio_gpu_cmd_set_scanout` naming the
client's resource `0x4` **20 times** and the console's `RESOURCE_FB`
(`0x40000004`, `crates/gpu/src/abi.rs`) **40 times**, `res_flush` 20 client / 257
console, `res_create_3d` 212 and `ctx_res_attach` 16, every switch `id 0, w 1280,
h 800, x 0, y 0`. The client's frames are presented; the console is presented
between them, because a bare DRM program takes master but never puts its VT in
`KD_GRAPHICS` (the yield is measured in §7.4's VT-handshake paragraph: the same
probe with that one ioctl shows 7 switches, all at boot).

The QMP `screendump` that earlier looked decisive cannot see either one. On a
`virtio-gpu-gl-pci` console it reads the device's **2D display surface**, so it
returns the console's own `RESOURCE_FB` content whatever the scanout is — 2 736
back-to-back shots during a `kmscube` run are all `('…249feddd', 15 790 non-black
px)`, the boot-console text. That is a property of the instrument, not of the
driver, and it is why four instruments were tried before the wire was
(`docs/notes/` commits `3c1fab1`, `5a0fb15`, `37c46d0`).

**The buffer identity chain is consistent, measured while niri ran.** The
question the PRIME path was asked to answer is whether a compositor draws into one
buffer and the scanout shows another. It does not, in this boot:

    RESOURCE_CREATE -> handle 4 (target 2, 1280x800)
    PRIME export <- handle 4 (ofd=…, ino=37632)
    PRIME import -> handle 4 (… ino=37632, 1280x800, reused=true)
    execbuffer #3 bytes=5364 resources=[4, 1, 11, 8]
    virtio-gpu: scanning out the compositor's resource 4

i.e. the framebuffer niri commits is exported by its own file, imported back into
the renderer's file with the same `ino` and `reused=true`, is **named by a draw
submission**, and is the resource `SET_SCANOUT` names. `ctx_submit` 16, `res_flush
res 0x4` 9 and `set_scanout` 7 in that boot; the console's `RESOURCE_FB` returns
only when niri disables its CRTC on the way out. So "the frame was drawn into
somewhere else" is ruled out; the picture's content is what is left.

**And the content is niri's own: it draws a first frame and idles.** The three
`ERROR smithay::backend::renderer::gles: [GL] GL_OUT_OF_MEMORY in glBufferData`
lines in niri's startup log (`niri7.log`, three in the same millisecond before
the DRM compositor is created) are the first suspicious thing on that side: an
upload the host refused, in the buffer path (`target 0` resources: `handle 6
(target 0, 1048576x1)`, `handle 11 (target 0, 1048576x1)`), not in the picture
path. niri then retries the compositor with an invalid modifier — the measured
`Testing color format: XR24` / `Remaining intersected modifiers: {Invalid}` /
`Testing Formats: [DrmFormat { code: DrmFourcc(XR24), modifier: Invalid }]` — and
**succeeds** (`Creating new wl_output output="Virtual-1"`, `Mapping output at
Point {x:0,y:0}`, the Wayland/IPC/X11 sockets up), so the plane-format WARN is
not the failure: a compositor with no client and no config draws one black frame
and sleeps. `RUST_LOG=niri=trace,smithay=debug` in a 30 s run logs no frame,
present or vblank line at all; the device sees `res_flush res 0x4` once.

So the next lead is niri's **buffer upload**, not the presentation: why
`glBufferData` answers `GL_OUT_OF_MEMORY` on a `PIPE_BUFFER` resource this card
created, and whether the desktop of a compositor with a config and a client draws
at all. The client fixture must also be fixed first — the probe's
`weston-terminal` wrote an empty log and never made a window, and the probe shell
needs `NIRI_SOCKET` exported to ask niri anything.

### 7.9a The completion wait behind a head that is not ours — the loop, and the window that could not be constructed (2026-10-30)

R.9 leaves the block audit with one transfer "submitted and never retired" (§7.9), and the completion wait it points at had two shapes a reader can see without a boot:

* a **masked spin** at the end — `critical_section::with(|cs| while device.peek_used() != Some(token) { spin_loop() })`. Interrupts are off inside it, so the completion interrupt cannot land: the spin only ends if the used-ring entry was already written, which is the opposite of the state it is asked about. Both transports had it.
* a head that is **not** ours (an abandoned entry, a task that died in the transfer arm) was printed once and then waited *behind* for ever: `peek_used()` answered `Some(other)` on every pass, the loop re-parked, and the device's later used entries stayed queued behind a head nobody popped.

Both were rewritten in one shape, for both transports: the wait peeks the ring under the critical section; its own token completes it; a foreign head is **drained** (`drivers::virtio::drain_abandoned`, the function the drain suite already pins); a head that resists the drain is printed once; and every empty pass re-parks on
`block_until_uninterruptible_until(4, …)` at the same 4 ms period as before. Nothing masked is spun, and a foreign head cannot outlive the wait that meets it.

**The pin could not be built, and that is the measurement.** A test door (`SelftestBlk::selftest_submit_racing`) submits a real read and returns its token *without retiring it* — the in-flight abandoned shape — and a kunit case then reads through the ordinary door and counts which drain retired the abandoned entry. Three gate runs (256 KiB racing read with a print between the two submissions; the print moved after the read; 16 MiB instead of 256 KiB) answered the same way:

    drain: racing token 0 left in flight; the wait drained 0, the submit 0

and the abandoned token was popped **later**, by an unrelated transfer (`mpos: blk drain: token=0 submitter=0 drained=1`). So on this device the later-submitted read completed *first*: the used ring carried our token at the head while the earlier submission's entry had not arrived yet. That is **out-of-order completion**, and it makes "a foreign head in front of mine" unreachable by construction — the state the loop exists for is not the state this machine produces. The loop was reverted rather than landed: a rewrite whose counterfactual cannot be built has no pin, and an unproven change does not land here (AGENTS.md §3's rule 4). The two defects stay named above with their code lines, so the next reader starts from the reading rather than from the fix.

**What did land: the gate's first concurrent reader of the disk.** R.9's reproduction is four children that each `exec` a binary off the ext4 root; the record says why the gate cannot see it ("the first machine's root is an initramfs... and no test forked concurrent readers"). `user/tests/src/bin/sched/t-exec-concurrent.rs` is that reader: four children forked behind a pipe barrier, released together by one write, each `execve`ing `/bin/t-getpid` from the machine's own program directory, reaped inside a 5 s bound. A wedge answers the bound (the claims name the parked child) rather than the lane's budget. Both arms pass it at this commit — x86_64 `all 238 user tests passed` (`execc-gate2.log`), aarch64 `all 237` (`execc-gate-a2.log`), `mpos-kunit 34 passed` on both — so **R.9's reproduction does not reproduce at HEAD**: the four children draw their programs at once and finish.

Its counterfactual is honest to name: only the deadlock's return makes the program red, and no constructed failure exists today. It is a regression instrument, not a fix's pin — this note says so rather than implying a fix landed with it.

One correction for the record: the aarch64 arm was run **twice in one tree at once** during this measurement, and the first pair reported `t-ns-pid`, `t-thread-sighand` and `t-close-range` red on the aarch64 side — the tree shared `build/test-*` artefacts between the two sweeps, which AGENTS.md §5 names as its own trap. The quoted run is the one that ran alone.

**The measurement R.9 asked for next: the submit/retire pair, and the heartbeat's header.** R.9's last reduction was "a device transfer that is submitted and never retired", with the next step named: count submits, IRQs and retirements inside the driver and print them. The IRQ half already exists (`blk_irq`'s `IRQ_COUNT`, pinned by a suite case); the submit/retire half did not. It does now, for both transports through one pair of functions (`drivers::virtio::note_count_submit`/`note_count_retire`, called at each successful non-blocking submission and after each retirement), mirrored into the scheduler so the heartbeat prints them beside the mailbox:

    mpos: heartbeat ... blk-busy=false blk-waiter=none blk submits=76 retires=76 -- live slots:

A stall with the two numbers one apart for a boot's worth of beats is a transfer the device accepted and nobody finished — the shape R.9 left open — and the pair tells that apart from "the submit never happened" without a hung boot to inspect.

The pin is the movement itself, read across one ordinary read in the boot's drain suite (`blk-drain.a_transfer_is_counted_when_it_is_submitted_and_when_it_is_retired`): submits rises, retires rises, and retires never overtakes submits. Its gate line is `count: submits 3 -> 4, retires 3 -> 4` on both machines (PCI on the first, MMIO on the second), `mpos-kunit 35 passed` on both arms with the case in. The counterfactual is direct: with the PCI retirement's `note_count_retire()` removed the case answers `FAILED: the retires counter did not move across a device read` (`blkcnt-cf.log`, `34 passed, 1 failed`), so the claim is the counter's and not the read's.

**Gate, this instrument.** x86_64 `X-EXIT=0` (`blkcnt-gate1.log`, `blk submits=76 retires=76` in a lane's heartbeat), aarch64 `A-EXIT=0` (`blkcnt-gate-a1.log`), `mpos-kunit 35 passed, 0 failed` on both, and the user suites unchanged (238 / 237 built).

### 7.9b A desktop boot: the pair and the mailbox agree, and the boot's own wait is `udev-settle` (2026-10-31)

The counters were built to catch the interactive stall (§7.9, R.9); the desktop image is where that stall was seen, so it is where the counters were first read. The image is the one `cargo xtask rootfs` refreshes (`build/mpos-uefi-x86_64.img`, boot files from this tree, second partition at sector 264192), booted as QEMU q35 with OVMF (`OVMF_CODE.4m.fd` plus a copy of `OVMF_VARS.4m.fd`), `-device virtio-blk-pci` over the image, `-device virtio-gpu-gl-pci -vga none -display egl-headless,gl=on`, `-serial file:` and `-monitor none`. The session is started by `/etc/local.d/zz-desk.start`, injected into the root partition with `debugfs` (extract the partition, `write` the script, `set_inode_field … mode 0100755`, write it back with `dd conv=notrunc`). Three boots: 115 s (no script), 260 s (script starting niri without `XDG_RUNTIME_DIR`), 230 s (script with `mkdir -p /run/user/0 && chmod 700`, `XDG_RUNTIME_DIR=/run/user/0`, `XDG_SESSION_TYPE=tty`, `/etc/init.d/seatd restart`, then `niri &`).

Measured: **115 heartbeats across the three boots** (`HEARTBEAT_NS` = 5 s), and `blk submits` equals `blk retires` in 112 of them. In the other three the pair differs by exactly one —

    mpos: heartbeat age=0ms fill-owner=slot 20/pid 20 alive=true exited=false run-owner=none fill-busy=true run-busy=false blk-busy=true blk-waiter=slot 20 blk submits=85929 retires=85928 -- live slots:

— (also 24022/24021 and 25635/25634; `desk2-serial.log`, `desk3-serial.log`) and in each of those `blk-busy=true` with `blk-waiter` naming the same slot that holds the ext4 fill claim (`fill-owner=slot 20 … fill-busy=true`). So the two independent instruments agree: the mailbox reports a transfer in flight exactly when the counters report one submit not yet retired, the delta is one (the mailbox's one-at-a-time rule), and no transfer was submitted-and-never-retired in any of the 115 readings. The pair at the end of a boot: 13 576/13 576 (bare boot), 26 146/26 146 (session died early), **138 845/138 845 (session up)** — a niri session's startup (fonts, icons, shaders) is roughly ten times a bare boot's disk traffic.

Two findings recorded beside the numbers, both for later items:

- **A session started from root's shell needs `XDG_RUNTIME_DIR`.** niri 26.04 started from `/etc/local.d` without it panics at `src/niri.rs:2435: called `Result::unwrap()` on an `Err` value: RuntimeDirNotSet` (`/root/niri.log` on the image), and the session never comes up. With the variable set the session comes up on the GL card (`/dev/dri/renderD128`).
- **The boot's own two-minute wait is `udev-settle`, not the block layer.** With `udev-settle` in the slot table, the heartbeat shows it parked in `poll(7)` with `parks` climbing from ~1 500 to ~16 700 over 115 s — it waits until its own ~120 s timeout, and openrc continues only then, which is why `/etc/local.d` (and any desktop session) starts two minutes in. `blk-busy` is `false` in every one of those heartbeats. That is a boot-time defect of our own, named as the next measurement, not a block-layer one.

The stall the counters were built for did not appear in these boots: it is an interactive-session event, and the counters (and this script) are in place for the boot that reproduces it.

### 7.10 The disk's counters have a door: `/proc/diskstats` — **DONE** (2026-10-30)

§7.9a landed the submit/retire pair and the heartbeat that prints it, and named
what was missing: the counters were readable only by a *measurement* (the
`mpos.diskstat` boot word wiring them into `uname(2)`'s release field), not by a
program. The block layer's counting wrapper already knew reads and writes; the
stall hunt needed the in-flight pair, and a session had no way to ask.

**Measured on Linux 7.2.11 first** (`cat /proc/diskstats`, host, 2026-10-30):

| What | Linux |
|---|---|
| Fields | **20** per line: major, minor, name, then 17 counters |
| Widths | `%4u %7u %s` then single-space-separated numbers (measured byte for byte; a line begins ` 259       0 nvme0n1 `) |
| Devices | every **whole disk and every partition**, each its own line and counter set |
| Order of the 17 | reads, merges-read, sectors-read, ms-reading, writes, merges-write, sectors-written, ms-writing, in-flight, ms-doing-io, weighted-ms, discards, merges-discard, sectors-discarded, ms-discarding, flushes, ms-flushing |
| On this host | `nvme0n1` 266 635 reads / 3 498 360 writes; its partitions carry their own smaller counts; `nvme1n1` idle with zeros |

**Landed**: the wrapper (`crates/blk/src/lib.rs`) counts sectors (512-byte units,
a partial tail lifting to one, Linux's `bio_sectors` rule), milliseconds per
direction and for flushes, and in-flight transfers; `blk::stats()` returns one
`DeviceStats` per disk *and per partition*, the partition's window being the same
`Counted` object devfs hands out as `/dev/<disk><n>` (a node that bypassed the
counter would show zeros for every read userland made); and
`src/vfs/procfs.rs` renders `/proc/diskstats` from that table in Linux's columns.

**The check that found the second half, and the number it moved**: on the
aarch64 arm the root is `/dev/vda2`, and the first version wrapped each
partition's window over the *raw* device. A partition's transfer is the disk's
transfer, so the disk's line stayed at zero while the root's filesystem read
through it - the sweep's own `t-diskbench` said `DISKSTAT vda bootcold=0
bootblocks=21504` (21 504 blocks read, no read counted) and failed its
"the vda boot disk read the fixture's blocks, in runs" claim, while x86_64's
arm - whose root is the boot archive, so the only counted path is the one
`/dev/sda` gives it - passed. Wrapping the window over the *counted* disk
fixed both the file's answer and the claim: `DISKSTAT vda bootcold=1093
bootblocks=21504` on the next run. `mpos-blk`'s
`a_partitions_transfer_is_the_disks_transfer_too` pins it on the host, where
the counterfactual (a window over the raw device) leaves the disk's row at
zero.

**The clock is handed in, not reached for**: `mpos-blk` is a host-testable leaf
and cannot read a clock (a clock is a machine's), so `Counted::new` takes a
`fn() -> u64`; the kernel passes `drivers::now_ms` (`since_boot_nanos / 1_000_000`)
and the host tests pass a stepping fake — which is what lets the millisecond
columns be asserted on the host rather than only printed.

**Named divergences** (each a fact about this block layer, printed as zero the
way Linux prints zero for a device without the facility): nothing here merges
two requests (fields 5 and 9), nothing discards (15-18), and the weighted I/O
time (14) equals the plain I/O time because there is no queue to weight by.

Pins: `procfs::tests::the_diskstats_row_is_linuxs_twenty_fields` (host, exact
bytes and the 20-field count), `mpos-blk`'s
`a_transfer_moves_the_numbers_diskstats_prints` (sectors, in-flight at rest,
flushes, and the milliseconds from a stepping clock),
`mpos-blk`'s `a_partitions_transfer_is_the_disks_transfer_too` (the partition
law above), and `user/tests/src/bin/drivers/t-diskstats.rs` on the guest — which reads
the disk device itself and requires *that* row's counters to move, so a counter
at the wrong layer fails.

Gates: x86_64 `pass=239`, aarch64 `all 238`, both `mpos-kunit 35 passed`; host
715 tests and `mpos-blk`'s 22.

Counterfactual: with the disk rows' counters zeroed inside `procfs::diskstats`, `t-diskstats`
was the only red program (`1 of 239`) and exactly two of its claims failed — `the read moved
this disk's read counter, and only forward` and `the sectors column counted eight 512-byte
sectors` — while the rendering, in-flight-at-rest and quiet-read claims stayed green.

#### 7.9c The kernel's event counter is a file — **DONE (2026-10-31)**

A desktop boot spent 120 s in `udev-settle` before the session started (§7.9b's
measurement: 115 heartbeats before `setup-session`, and the block layer quiet).
One of the inputs that wait reads was missing from this kernel's `/sys`:
`/sys/kernel/uevent_seqnum`, the counter the kernel bumps for every uevent it
sends. `libudev`'s queue-emptiness test compares it with udevd's own
`/run/udev/uevent-seqnum`; a file that cannot be opened makes the comparison an
error, and `udevadm settle` treats an error as "not empty" and waits out its
whole timeout.

**Measured before the fix** (the image's own `/etc/init.d/udev-settle` replaced
by a probe, booted on the desktop image):

```
seqnum: cat: can't open '/sys/kernel/uevent_seqnum': No such file or directory
```

**Landed**: `src/vfs/sysfs.rs`'s `SysSeqnum` — `/sys/kernel/uevent_seqnum`, mode
`0444`, metadata size rendered from the decimal word, content
`crate::uevent::seqnum()` (the counter the kernel already bumps in
`crate::uevent::emit` and the char-device add path). Linux's file is a `0424`
`kernfs` attribute; the word here is `0444` for the same reason every other
read-only sysfs attribute is (the node's word is the file's shape and the
method table is the door, `docs/notes/` §3.25).

**Measured after** (same probe, same image, kernel refreshed):

```
seqnum: 25          # at the probe's start, after udevd's coldplug
seqnum: 37          # after `udevadm trigger --action=add`, `--subsystem-nomatch=input`
```

So the counter is readable and it moves with the events the machine sends —
the two claims the pin makes.

**The 120 s wait is not fixed by this.** The probe that ran with udevd *not*
started answered `udevadm settle --timeout=2` with **rc=0 immediately**, both
before and after `udevadm trigger` (measured twice in one boot), while the
probe that ran with udevd up left `/run/udev/queue` behind and settle waited its
default 120 s and then failed (`openrc`: `udev-settle failed to start`). The
emptiness test in this image's eudev build is therefore the **queue file's**
state, not `libudev`'s seqnum comparison: `strings /bin/udevadm` contains
`/run/udev/queue` and no `uevent_seqnum` path at all. That localises the delay
to udevd's own pending queue — an event whose worker never retires — and not to
`libudev`, nor to this kernel's netlink side. The next instrument is udevd's
`/run/udev/{queue,data}` contents and the device event left pending; a
`udev_settle_timeout=5` in the image would hide the symptom and is *not* a
kernel answer.

**Pin**: `user/tests/src/bin/drm/t-uevent.rs` gained four claims — the file is a
decimal file, it is `0444`, an announcement moves it, and it never moves back.
The reference run against real Linux 7.2.11 answers the first two and skips the
last two with the sweep's own note (this host has no `/sys/dev/char/226:0`, so
its announcements cannot be named).

**Gates**: x86_64 `pass=241 fail=0` (`seqnum-gate1.log`),
aarch64 `A-EXIT=0` (`seqnum-gate-a1.log`, 47.47 s), both
`mpos-kunit 35 passed`. Counterfactual (`seqnum-cf.log`, the node
not registered): `1 of 241`, exactly the four new claims red.

#### 7.9d `poll`'s deadline is a wait, and the boot's settle is udevd's queue file — **DONE (2026-10-31)**

§7.9c left one question open: the boot's 120 s `udev-settle`. The kernel's own
heartbeat named the suspects, and one of them was this kernel's `poll`:

```
mpos:   slot 8 pid 8 name=/bin/udevadm park 2 (block_until_nanos) syscall 7 parks=4712
mpos:   slot 6 pid 6 name=/etc/init.d/udev-settle park 2 (block_until_nanos) syscall 7 parks=2801
mpos:   slot 9 pid 9 name=/sbin/udevd park 2 (block_until_nanos) syscall 281 parks=4090
```

syscall 7 is `poll`, 281 is `epoll_pwait` — and the third line says the daemon
is **idle**, not busy. So the new pin `user/tests/src/bin/ipc/t-poll-wait.rs`
(13 claims: no-descriptor and quiet-descriptor deadlines sleep the timeout and
not longer, a zero timeout answers at once, `ppoll`'s `timespec` does the same,
a ready descriptor ends an **infinite** wait with `revents` set, and a poll on
the uevent netlink socket answers its deadline) was written and run.

**Measured**: on real Linux 7.2.11 (the reference run) all 13 `ok:`, `PASS`;
on the guest all 13 `ok:`, `=== PASS t-poll-wait`; x86_64 gate `pass=242
fail=0` (`pollwait-gate1.log`). So the deadline and the wake are
both honoured — `poll` is not what the boot waited in.

**What it is**: this image's eudev tests emptiness by the **queue file**, not by
`libudev`'s seqnum (`strings /bin/udevadm` has `/run/udev/queue`, no
`uevent_seqnum`). Measured in three shapes:

* the settle probe with udevd **not** started: `udevadm settle --timeout=2`
  answered **rc=0 at once**, before and after `udevadm trigger` (twice in one
  boot);
* the boot's own settle: `/run/udev/queue` present, `udevadm` parked in `poll`,
  the service timed out at its default 120 s and openrc reported
  `udev-settle failed to start`;
* a udevd started by hand with `--debug`: it processed
  `udevadm trigger --action=add --subsystem-nomatch=input`'s **12 events**
  inside 6 s and the queue file was gone afterwards.

So delivery and the unlink both work for a socket bound late; what the boot's
udevd leaves behind is the file, with the daemon idle. The next instrument is
whether the boot's udevd received the boot's own early events at all (a socket
bound before they were sent) and what `udev-trigger` did — named as the open
item, not closed here. A `udev_settle_timeout=5` in the image only hides it.

#### 7.9e Two uevent listeners, the queue file, and what is left of the 120 s (2026-10-31)

The boot's 120 s settle (§7.9d) was traced to udevd leaving its queue non-empty,
with the daemon *idle*. This round measured who actually receives the machine's
uevents, by holding the kernel's own counter next to a listener started before
the events.

**Measured on the desktop image, session time (a `local.d` probe running before
the session script):**

```
udev-trigger:  *   status: started
run/udev: control rules.d
queue: ls: /run/udev/queue: No such file or directory
data files: 0
seqnum: 37
monitor lines: 3              <- udevadm monitor's three header lines, no event
queue after: no such file
data after: 0
settle rc=1                   <- timed out at 4 s: "not empty"
```

`udevadm trigger --action=add` moved the kernel counter (24 -> 37) and
`udevadm monitor --kernel`, bound *before* the trigger, printed **no event at
all**. The same trigger on a boot where `udevd` was **not** running delivered
**137 lines** of KERNEL events to the same monitor, with `SEQNUM=20` and onward
in its body. So with a daemon bound, the events reach nobody; without one, they
reach the listener.

That *looked* kernel-side: `src/uevent.rs`'s `publish` walks every bound
subscriber with `GROUP_KERNEL` in its groups and queues a copy, then calls
`crate::net::wake_waiters()` - the subscribers' registrations live in
`net::Stack::waiters` (`poll_subscribe`), one list for all of them. So the
instrument was a measurement rather than another reading.

**Measured (2026-10-31, `user/tests/src/bin/drm/t-uevent-multi.rs`, one
announcement, every claim green on both arms):** two listeners bound in one
process both hold the event; a listener in a second process holds it too; a
listener parked in `poll(2)` is woken and reports `POLLIN`; a listener parked
in `epoll_wait(2)` likewise. The counterfactual says the pin measures
something: with `publish`'s subscription test narrowed to `... && !queued`
(only the first bound listener is given the event), **five** claims go red -
the second in-process listener, the cross-process pair, and both parked
listeners - and nothing else in the sweep moves.

So the kernel's delivery path is **not** the boot's bug: one announcement does
reach every listener, spinning or parked, in one process or across two.

**Second round, the queue file and its wake (2026-10-31).** A probe in
`/etc/local.d` (named `aa-*` so it runs before the session script, §7.9e's
earlier lesson) read the daemon itself and the file `settle` waits on:

```
udevd pids: 9 25 24 23 22 21 20 19 18 15      (the daemon and its workers)
udevd(9) fds: 3 -> /dev/kmsg   5 -> socket:[2952790016]
              7 -> anon_inode:inotify   8 -> anon_inode:[signalfd]
              11 -> anon_inode:[eventpoll]   (and three anon shm fds)
/run/udev: control data links queue rules.d watch
data files: 3
queue: /run/udev/queue
settle --timeout=3  -> rc=1                   (times out: queue present)
udevadm trigger --action=add -> rc=0, sleep 2
data files after: 3                           (not one device processed)
queue after: /run/udev/queue                  (never removed)
settle --timeout=3  -> rc=0                   (returns at once now)
```

Two readings in that table. The second `settle` returning 0 while the queue
file is still there and no data file was written says the daemon never
removed it - the wait that ends is not "the queue emptied", it is whatever
event the trigger's touch of the file left behind. And the daemon does not
process what it is sent: `data files` is 3 before and 3 after a trigger that
announces every device.

The wake itself is measured whole too: `t-inotify-wake` (`12` claims, x86_64
`244`) parks a watcher in `poll(2)` and another in `epoll_wait(2)` while a
*child process* changes the file, and both see `POLLIN`; the watcher being the
other process is the boot's arrangement with the sides swapped. And the
counterfactual is itself a measurement: with `deliver`'s wake loop deleted - the
queue fills and the woken list stays empty, `poll(-1)` and `epoll_wait(-1)` both
parked with no timeout - the program still passes. So this kernel's park
**re-asks its descriptors every cycle** and a lost wake is invisible through
`poll(2)`; the claim that survives is "a change reaches a parked watcher", not
"only a wake can deliver it". The distinction matters for the boot: a missing
`inotify` wake cannot be what `udevadm settle` waits 120 s for, because its wait
would re-ask the queue file and return.

What remains is udevd's own half, and the next instrument is narrower than
"does the bus carry": the daemon's worker pids show it forks, so the question
is what its workers are waiting on (`/proc/<pid>/syscall`/`wchan` at the
moment `settle` times out), and why its event processing stops after the first
three devices - a shape this kernel's `inotify`/`netlink`/`epoll` wake has now
been measured out of.

#### 7.9f The boot's park table, and the 120 s that does not reproduce (2026-10-31)

The daemon's own park is visible without a probe: the kernel prints every parked
task on its 5 s heartbeat (`src/sched/runtime/task.rs`, `park {kind} syscall
{n} parks={n}`), so a plain boot's serial *is* the instrument. One 130 s boot of
the current image:

```
slot  9 pid  9 name=/sbin/udevd            park 2 (block_until_nanos) syscall 228 parks=22123
slot 15 pid 15 name=/sbin/udevd            park 2 (block_until_nanos) syscall 281 parks=1450
slot 16 pid 16 name=/sbin/udevd            park 2 (block_until_nanos) syscall 281 parks=6317
slot 17..25    name=/sbin/udevd            park 2 (block_until_nanos) syscall 281 parks=1
slot 18 pid 18 name=/sbin/udevadm          park 4 (block_until_uninterruptible) syscall 9 parks=619
slot 26 pid 26 name=/usr/bin/seatd         park 2 (block_until_nanos) syscall 7   parks=13701
slot 13 pid 13 name=/usr/bin/niri          park 4 (block_until_uninterruptible) syscall 9 parks=13188
```

Three readings. The daemon's **main** loop (pid 9) sits in `clock_nanosleep`
(228) with 22 123 parks - its `epoll_wait` timeout is served by the kernel's
tick-driven park, which is the designed shape (`vfs/epoll.rs`'s park = the
nearer of deadline and next tick), so 22 123 is a tick count, not a spin. The
**workers** are in `epoll_pwait` (281) with `parks=1`: they were woken once, at
their start, and never again - which is the same daemon that records three
devices and stops. And one `udevadm` (pid 18) is in an **uninterruptible** park
on syscall 9 (`mmap`), 619 times: page faults on the ext4 root that park on the
block device, the transfer shape `docs/notes/` §10.5 describes.

The correction this boot carries: **the 120 s `udev-settle` wait does not
reproduce on the image as it stands.** The service list on this boot reads
`Starting udev` then `Starting seatd` - `udev-settle` never runs, and the
`udevd` workers park with `parks=1` because nothing sends them work in this
image state. The 120 s figure came from a boot of the *earlier* image state
(before the settle script was instrumented and restored, §7.9c), so the open
question is now about the **image**, not only the daemon: which boot state
starts `udev-settle`, and whether `/etc/init.d/udev-settle` in the shipped
rootfs is what the earlier boot ran. §7.9h answers it: the image still carried
my probe, so this correction was itself the leak. Recording the park table matters either
way: a daemon whose workers park once is a daemon that receives nothing, and
that is measurable on any boot.

Why the boot cares: udevd records nothing (`data files: 0`), `udevadm settle`
times out its 120 s, and openrc spends the boot's first minutes on it - with
udevd idle the whole time, because nothing arrives to wake it.

The uninterruptible park this table shows is §7.9g's question, and it is
measured there: ten milliseconds is the ceiling.

### §7.9g The parked transfer's wait, measured: ten milliseconds is the ceiling

§7.9f left one reading open. A `udevadm` was parked *uninterruptibly* on
`mmap` 619 times, which is the shape the interactive-session stall was
reported in - but a park **count** cannot tell many short waits from one long
one, and `submits`/`retires` one apart at a heartbeat is one transfer in
flight, not a stall.

The heartbeat now answers it with a duration:

```text
    mpos:   blk max-wait=10272us slow=0
```

`blk max-wait=` is the longest submit-to-retire wait since boot and `slow=` the
number of transfers that waited more than 100 ms (`SLOW_WAIT_NS`, the pair in
`src/sched/runtime/task.rs`, noted from `blk.rs`'s `transfer` either side of
the wait). It rides the same 5 s heartbeat as `submits=`/`retires=`, so a stall
on any future boot is readable from the wire without an injected probe.

One boot of the current image, `zz-desk.start`'s niri session running, 145 206
transfers over 125 s of heartbeat:

| reading | value |
|---|---|
| `blk max-wait` while the boot filled root | 4 081 us |
| `blk max-wait` during the session's IO | **10 272 us** |
| transfers that waited over 100 ms | **0** |
| `submits`/`retires` at every beat | equal (one in flight at most) |

So those many parks are many *short* parks: a transfer whose completion
interrupt was lost waits one `WAIT_NS` poll period (4 ms, §10.5's recovery) and
answers - the fallback working, not a stall. The stall this line was opened for
(a reader parked for seconds while the device sits idle) did not appear in
145 206 transfers.

What stays open is the shape the stall was *reported* under: an interactive
session, a hand poking the compositor, which a scripted boot does not
reproduce. The instrument is what makes the next occurrence answerable from the
serial alone: `slow>0` names how many, and `blk-waiter=slot N` names who.

### §7.9h The 120 s `udev-settle` is the shipped script - and the image had been carrying my probe

§7.9f's correction ("the 120 s does not reproduce on the current image") was
itself wrong, and the reason is an instrument that outlived its measurement: the
image's `/etc/init.d/udev-settle` was **still the probe from §7.9c**. Its
`start()` wrote `/root/probe5.txt`, started a monitor, fired a trigger and ran a
pre-set `settle --timeout=6`. An image edited with `debugfs` keeps that file
across every `cargo xtask rootfs` refresh - the refresh writes boot files and the
package difference and leaves every other inode alone - so the boot that "no
longer waits 120 s" was running the probe, not the shipped script.

Restoring the packaged file (`tar -xzf
build/apk-cache/x86_64/udev-init-scripts-5*.apk`, write it back, mode `0100755`)
and booting the same image:

| reading | value |
|---|---|
| service list | `Starting udev` … `Waiting for uevents to be processed` … `Starting networking` / `seatd` / `local` |
| the waiting task | `slot 6 pid 6 name=/etc/init.d/udev-settle park 2 (block_until_nanos) syscall 7 parks=25 164` |
| udevd's workers during it | `epoll_pwait` (281), `parks=1` … `73` |
| boot continues past it | yes - `networking`, `seatd`, `local` start afterwards |
| the wait itself | ~120 s |

The shipped `start()` is `udevadm settle` **with no `--timeout`**
(`udev_settle_timeout` is unset in this image), and libudev's default is 120 s.
So the wait is the daemon's queue never emptying - its workers park once and
never wake (§7.9f) and `/run/udev/queue` is still there when the timeout expires.
Nothing else in the boot is at fault: the 25 164 parks are the `poll`'s own
4-5 ms period, not a spinner.

What this settles: the open question §7.9f left was "which boot state starts
`udev-settle`". The shipped graph starts it (it is **not** a runlevel symlink -
`/etc/runlevels/sysinit` holds `udev` and `udev-trigger` - but `udev-settle`
`provide`s `dev-settle` and openrc reaches it through the boot's dependency
graph), and the 120 s is that script's own default, not an image accident. What
stays open is the daemon's: why the workers wake once and never again, with the
kernel's own fan-out proved whole (§7.9e's pin).

The image is back to the shipped state - the packaged `udev-settle`, and only
`xdg-runtime.start` + `README` in `/etc/local.d` (the probes' `zz-desk.start`,
`zz-probe2.start`, `aa-probe.start` and `aa-uddiag2.start` are removed) - so a
boot of it is a boot of the shipped image again.

The lesson is the instrument's, and it is worth a trap of its own: **an in-place
image edit is durable across build refreshes**, so a probe written into the image
must be removed in the same session, and a reading taken on an image must name
the files it was taken with.

### §7.9i The endless park is woken again, and again

§7.9h's park table reads as a lost wake: `udevd`'s workers sit in
`epoll_pwait` (281) with `parks=1` - woken once at startup and never again -
while the daemon records three devices and stops. An endless `epoll_wait(2)`
(timeout `-1`) is the one spell the kernel could lose: `epoll_wait`'s loop parks
on `u64::MAX` when no watched descriptor needs a tick floor
(`src/syscall/linux/fs/file.rs:6493`, `(false, None) => u64::MAX`), so the only
thing that can end it is the watched node's own wake. A one-shot registration
that is dropped by the first wake would produce exactly `parks=1`.

`t-uevent-multi` now asks the question directly. A child process parks that
endless wait on a fresh `NETLINK_KOBJECT_UEVENT` socket in its own epoll set,
**drains** the record it was woken for, and parks again; the parent stages two
announcements 100 ms apart and reads a one-byte mark after each:

```text
ok:    an endless epoll_wait(2) park is woken by an announcement
ok:    and a second announcement wakes the same park again
```

Both arrive. The counterfactual - `subscribe_waits` skipped in `epoll_wait`,
so the wait is never registered with the watched nodes - reddens **exactly those
two claims** (`pass=242 fail=2` of 244) and nothing else, which is the
measurement that the two claims bind the registration and not something
incidental.

So the daemon's silence is not this kernel losing a wake: with no timeout at
all, the first announcement wakes the park and so does the second. What the
`parks=1` worker does *after* its first event is therefore not waiting - it is
working (and failing somewhere), or stuck in something that is not a park. The
next instrument has to be on the daemon's side: which calls it makes after the
first event, and what it answers. Until then the wake path is a discharged
suspect, measured, not assumed.

### §7.9j What the machine actually announces, counted

The phrase "the daemon's silence" (§7.9f-§7.9i) was shorthand and it read as a
claim about the system, which it never was: the boot completes, the sweep is
green, and a session starts. What was silent is one daemon's *record*, and the
honest way to say it is in numbers. A temporary `mpos-dbg:` line in
`uevent::publish` printed every announcement of one desktop-image boot (the
instrument is removed; §7.9h's rule about naming the image state applies):

| sequence | what | who was listening |
|---|---|---|
| 1-13 | console, kmsg, null/full/zero/random/urandom, uinput, rtc0/rtc, `vda`, `vda1`, `vda2` | **nobody** - the kernel registers its devices before `Starting udev` |
| 14-16 | `vda`, `vda1`, `vda2` again | `udevd` - these are the cold-plug `add` writes `udevadm trigger` makes |
| 17-22 | six `pci` functions, `card0`, `renderD128` | `udevd` |
| 23-25 | three more `pci` functions | `udevd` |

So the machine announces **25** events, 12 of them after the daemon starts, and
the daemon's `/run/udev/data` holds **three** files - the three block devices -
and stops. That is what "silent" meant: not that the boot is quiet, but that a
daemon which was handed twelve events recorded three. The boot does not care
because openrc proceeds after `udevadm settle`'s own 120 s default (§7.9h) and
nothing in the sweep depends on the daemon.

Why it stops after the third record is the open question, and it is now a
question about the *processing* of an event, not about delivery (§7.9i
discharged the wake path measured on both arms) nor about the kernel being
quiet (this table).

### §7.9k Why the daemon records three devices: the path it is told to read does not exist

§7.9j counted the announcements. §7.9i pinned delivery. Both are discharged, so the
instrument went to the daemon's own side: a temporary print in
`syscall::linux::dispatch` named every call whose answer was a refusal, for the pids
`udevd` runs as (9-40), on one desktop-image boot (`udevdiag2.txt`,
443 lines; the instrument is removed). The decisive ones:

| call | path | answer |
|---|---|---|
| `open(2)` | `/sys/devices/virtio/block/vda/uevent` | `ENOENT` (**six times**) |
| `stat(4)` | `/sys/devices/virtio/block/uevent` | `ENOENT` |
| `stat(4)` | `/sys/devices/virtio/uevent` | `ENOENT` |
| `open(2)` | `/usr/local/lib/udev/rules.d` | `ENOENT` (48 times, harmless: an optional rules directory) |
| `mkdir(83)` | (a `/run/udev` directory) | `EEXIST` (fine) |

The kernel announces `DEVPATH=/devices/virtio/block/vda` (§7.9j's seq 11-16), and the
daemon reads exactly that path back out of `/sys` - and gets `ENOENT`, because it is
not there. `src/vfs/sysfs.rs` says why, in a comment that is now the measurement's
counterpart: block devices in this tree have **no** directory under `/sys/devices`
("their class entry is where they really live"), while the announcement names one.
Linux has both: the device lives in `/sys/devices/virtio/block/vda`, and
`/sys/class/block/vda` is a *link* to it - so `DEVPATH` is a path a reader can open,
and its `uevent` is readable. Here the announced path and the served tree disagree,
which is our bug and not the daemon's.

That is the whole of "the daemon's silence": it is handed twelve events, goes to read
each device at the path the event names, finds nothing, and stops after the ones it
can still make sense of. The fix is a tree change, not a daemon change - give the
block devices a real home under `/sys/devices` at the announced path (with `dev`,
`size`, `subsystem` and `uevent`), and make the class entry a link to it, Linux's
shape. Item 159.

### §7.9l The announced path now exists: block devices get a home under `/sys/devices`

§7.9k found the daemon reading `/sys/devices/virtio/block/vda/uevent` and getting
`ENOENT`, while every event announced `DEVPATH=/devices/virtio/block/vda`. This is the
tree change that closes it.

**Linux's shape, measured on the host** (`ls -l /sys/class/block`, `/sys/block`,
`/sys/devices/virtual/block`):

```
/sys/devices/virtual/block/nbd0        a directory: dev, size, uevent, subsystem, ...
/sys/class/block/nbd0 -> ../../devices/virtual/block/nbd0
/sys/block/nbd0       -> ../devices/virtual/block/nbd0
```

Three facts, and the tree had none of them: the device's own directory is under
`/sys/devices`; the class entry is a *link* to it; and `/sys/block` is a second set of
links to the *same* homes (not a link to the class directory, which is what this tree
had).

**What changed.** `src/vfs/sysfs.rs`'s `build_block` now builds the device tree at
exactly the path the event names (`entry.devpath` + the device's name), with `dev`,
`size`, `partition`, the writable `uevent` and a `subsystem` link to `/sys/class/block`;
`device_dir` makes each intermediate directory once (a second `add` of one name is a
panic, not a replacement), and the class entry is a link into that home
(`../../devices/...`). Two follow-ons the shape forced: `/sys/block/<disk>` targets
`../devices/...` (measured above), and `/sys/dev/block/<m>:<n>` now points at the
device's own directory rather than at its class entry - the rule the devnum table
already used for PCI and input devices, with block devices as its stated exception
until now.

**The pin** is in `t-uevent` (the file that already owns device events), four claims
over every entry `/sys/class/block` lists: the class entry is a link into
`/sys/devices`; every home it names is a directory this tree serves; that home's `dev`,
`size` and `uevent` read; and `/sys/block`'s entries are links to those same homes.

**Counterfactual**: the old tree (`git checkout` of `sysfs.rs` alone, the pin kept) -
`pass=244 fail=4`, and the four red claims are exactly the new ones, everything else in
`t-uevent` green (its listener, bind, `EAGAIN` and announcement claims unaffected).

**Gates**: x86_64 `all 244 user tests passed`, `mpos-kunit 35 passed, 0 failed`;
`cargo test -p mpos --lib` 716; the seven sysfs host tests that pinned the old shape
moved with it (their expectation - "the class entry is a directory holding the
attributes" - was the compromise this item removes; the measurement above is why the
rotation is right, not a convenience).

**Left open**: whether udevd now records the devices it used to drop, and whether the
boot's `udevadm settle` still waits its 120 s default. That is the next measurement, on
the refreshed image.

**What the refreshed image did** (one 150 s boot, `sysdev-boot.txt`): the
workers wake now - `/sbin/udevd` pids 18 and 19 park **42** and **32** times, against
`parks=1` in §7.9f's table - so the events the daemon had been handed are being
processed. Its main loop still answers `clock_nanosleep` (parks 6 571), which the
endless-epoll item (§7.9i) showed is the tick-sized park and not a lost wake.

The boot's own wait is **not** fixed by this: `/etc/init.d/udev-settle` still sits in
`poll` (pid 6, parks 1 785) with `/bin/udevadm settle` beside it (pid 8, parks 3 776),
and `Starting networking` follows 24 heartbeats after `Waiting for uevents to be
processed` - still the 120 s default. So the tree made the daemon work; what `settle`
waits for is still unanswered. Next instrument: how many records `/run/udev/data` holds
now (the file count was 3 of 12 events before), and what `udevadm settle` is waiting on
when the queue is empty.

### §7.9m The partition's announcement was a level too shallow

§7.9l's tree change made `vda`'s own home readable, and one boot later the refusal
table had moved rather than gone (`diag3.txt`): `vda` was gone, but

```
open(2) /sys/devices/virtio/block/vda1/uevent -> ENOENT   (twelve times)
open(2) /sys/devices/virtio/block/vda2/uevent -> ENOENT   (twelve times)
```

stayed. The tree files a partition **inside** its disk (`.../vda/vda1`), Linux's shape,
but the announcement still appended the partition's name to the *disk's* path
(`.../vda1`): the `uevent` attribute's stored `DEVPATH` was built from
`entry.devpath` + the name, and a partition entry's `devpath` is its disk's. Measured
after the change (`diag4.txt`): no `/sys/devices/.../vda*` refusal left,
only `/sys/module/compression`, `/sys/subsystem`, `/sys/class/net/lo|eth0` and two
probe-shaped `pci` reads - `sources` this tree does not have, not paths it fumbles.

The fix is one line: the attribute's `devpath` is `"/{home}"`, the same directory the
tree built, so an announcement and a home cannot drift apart again by construction.

**Measured after it, on the refreshed image** (same `aa-records.start` probe): udevd
still leaves **one** record in `/run/udev/data` (`b254:2` on one boot, `c226:128` on
another), `/run/udev/queue` is still there, and `udevadm settle --timeout=5` answers
`rc=1` before and after a `trigger --action=add`. So the paths a listener reads are all
served now, and the daemon's remaining silence is in its own state machine - the next
instrument is on that side (what it does with the queue file it never removes).

**Pin**: a host test, `a_partition_announces_its_own_directory_inside_its_disk`, writes
a partition's `uevent` and asserts the record's `DEVPATH` is the nested path and
`DEVTYPE=partition`. Counterfactual (the old `entry.devpath` + name form): that test
alone goes red (`717 -> 1 failed`), which is the exact claim.

**Gates**: x86_64 `pass=244 fail=0`, `mpos-kunit 35 passed`; aarch64 `pass=243
fail=0`, kunit 35 (its first run died on the documented EL0 dump - `ESR_EL1
0x96000047`, lane hung at the report - and the re-run was green).

### §7.9n The daemon's own view: one record, an empty queue file, and a syspath it cannot find

The tree half is closed (§7.9l/m), so the next measurement is udevd's own account, taken
from a probe that runs after the boot (`aa-queue.start`, `queue-boot.log`)
and from an earlier one that asks the daemon to trigger (`aa-udevdbg2.start`,
`udevdbg2-boot.log`):

```
kernel seqnum at local.d time:        25
udevd's /run/udev/data records:        1
/run/udev/queue:                       present, EMPTY (0 bytes)
udevadm settle --timeout=10:           rc=1   (queue still there 3 s later)
udevadm info -q all -p \
  /sys/devices/virtio/block/vda1:      syspath not found
udevadm trigger --action=add --verbose: lists all twelve syspaths, partitions included
   (…/virtio/block/vda, …/vda/vda1, …/vda/vda2, pci functions, card0, renderD128)
after that trigger:                    /run/udev/data holds FIVE records
   (b254:0, b254:1, b254:2, c226:0, c226:128)
```

Three facts, in the order they matter:

1. **The tree is right now.** The trigger enumerates every device it should, partitions at
   their nested homes included, and pointing udevd at them explicitly makes it record all
   five of them. The paths a listener reads are served.
2. **The boot's own 25 announcements do not become records.** `/run/udev/data` holds one
   after a full boot, and the queue file is empty and never removed, so
   `udevadm settle` answers `rc=1` for the whole default wait. The daemon is handed the
   devices late or not at all, not given a path it cannot open.
3. **A utility cannot resolve a syspath that exists.** `udevadm info -q all -p
   /sys/devices/virtio/block/vda1` - a path this tree serves, whose `uevent`, `dev`, `size`
   and `subsystem` all read - answers `syspath not found`. That is the next instrument: it
   is `strip_syspath`/`realpath`-shaped, and it is what a rules engine needs before it can
   treat a device as known. `udevd` reaching only one record is consistent with it.

**Named next**: what `udevadm info` does with the syspath (which call answers what it
cannot accept), and the queue file's writer/remover once the daemon records a device again.

### §7.9o The tree had no `net` class, and an interface's own changes

The refusal table of a desktop boot (§7.9n) was down to four sources this tree does
not have. One of them is the whole network side of a device manager:

```
open(2) /sys/class/net/lo -> ENOENT     (pid 20, udevadm)
open(2) /sys/class/net/eth0 -> ENOENT
```

**Measured on Linux first** (host 7.2.11, `netmon3.txt` and
`netmon4.txt`; a dummy link created, renamed, brought up, given a new mtu and deleted
while `udevadm monitor --kernel --property` ran):

| what was done | what was announced |
|---|---|
| the link created | `add` at `/devices/virtual/net/<name>`, `SUBSYSTEM=net`, `INTERFACE=`, `IFINDEX=` |
| renamed | `move` at the **new** path, same two keys |
| brought up / down | **nothing** |
| mtu changed | **nothing** |
| deleted | `remove`, same path and keys |

and the tree's own shape, from `ls -l /sys/class/net` / `udevadm info -q all -p
/sys/devices/virtual/net/lo`:

```
/sys/class/net/lo -> ../../devices/virtual/net/lo
/sys/class/net/enp2s0 -> ../../devices/pci0000:00/.../net/enp2s0
/sys/devices/virtual/net/lo/uevent   ==  INTERFACE=lo\nIFINDEX=1
ifindex 1   mtu 65536   address 00:00:00:00:00:00   type 772 (ARPHRD_LOOPBACK)
flags 0x9   operstate unknown   addr_len 6   name_assign_type 2
/sys/class/net/lo/dev ->  ENOENT   (a net device has no dev node at all)
```

Three consequences were written into the tree, and one into the stack:

1. **`/sys/class/net` exists now** (`src/vfs/sysfs.rs`'s `build_net`): one entry per
   interface, a link into `devices/virtual/net/<name>`, and the home answers
   `ifindex`, `mtu`, `address`, `flags`, `type` and `operstate`, plus a `uevent`
   file whose text is `INTERFACE=`/`IFINDEX=` - the two lines Linux's file carries
   and nothing else. No `dev` node is made, because Linux has none there.
2. **The mutable words are read at the open, not stored at boot** (`SysLiveFile`).
   A `mtu` that `SIOCSIFMTU` changed is the stack's answer now, not a page cached
   when the tree was built - Linux's own `netdev_mtu_show` reads `dev->mtu`.
3. **The class is built from the stack's own facts** (`net::sysfs_links`,
   `net::sysfs_word`): one place computes which links exist, so the tree, the
   interface ioctls and the announcements cannot disagree. On the host there is no
   stack, so the tree a test builds carries whatever the test handed it.
4. **A link's own changes announce what Linux announces** (`net::announce_link`):
   the interfaces come up with `add` when the stack is built, a rename announces
   `move`, and an mtu/flag change announces the `change` netdev sends. The measured
   surprise - Linux announces **nothing** for up/down or an mtu change - is written
   down rather than "fixed", because a listener on that bus has the same blind spot
   on Linux.

**Pin**: `user/tests/src/bin/drm/t-uevent.rs` gained ten claims (the class exists, the
entry is a link into the device tree, `ifindex`/`mtu`/`address`/`type`/`flags`/
`operstate` read, no `dev` node, and the `uevent` file's two lines), each the shape
measured above; a host test
(`the_net_class_names_the_interfaces_and_their_home_answers_linuxs_words`) pins the
whole table including the ethernet address. **Counterfactual**: with `build_net`
unbuilt the sweep is `pass=243 fail=1` and the red claims are exactly the class ones
(the `dev`-absence claim stays green, correctly - it asserts nothing is there).
**Gates**: x86_64 `pass=244 fail=0`, `mpos-kunit 35 passed`; aarch64 `pass=243
fail=0`, kunit 35.

### §7.9p The two directories a device manager probes, and the one Linux does not have

§7.9o closed the network side of the refusal table. What was left in it, after the
partitions (§7.9m), the tree (§7.9l) and the class (§7.9o):

```
open(2) /sys/module/compression -> ENOENT         (pid 9, udevd)
open(2) /sys/devices/pci0000:00/uevent -> ENOENT  (pid 18)
```

**Measured on this host first** (`sysprobe`, 7.2.11):

| path | answer on Linux |
|---|---|
| `/sys/module` | a directory, and **empty** on a kernel built without loadable modules |
| `/sys/module/compression` | a *file* here - this host's kernel exposes a `/sys/module` entry that is not a directory (`stat` says regular file, `cat` reads `zstd`) - so a manager probing it is asking about that host's own module set |
| `/sys/devices/pci0000:00/uevent` | a `0644` file of **zero bytes**; a root write of `add` answers `0` |
| `/sys/bus/pci/uevent` | the same kind of file, word `0200` |
| `/sys/subsystem` | **ENOENT** - absent on a current kernel |

Two of the three are this tree's problem and one is not:

1. **`/sys/module` was absent** and is now an empty directory. Linux's answer for a
   kernel with no loadable modules is an empty directory, not a missing one, and a
   probe tells them apart: absent reads as "this machine has no `/sys`", empty as
   "that module is not loaded". A module *name* under it stays absent, exactly as on
   a machine whose kernel never loaded it.
2. **The root bus had no `uevent` file.** Every kobject in Linux carries one, and on
   a directory that is not a device it is empty; `/devices/pci0000:00/uevent` is the
   bus's. Made here as `SysEmptyEvent`: `0644`, zero bytes, a read of 0. The
   directories with no kobject behind them (`/sys/bus`, `/sys/class`,
   `/sys/devices/virtual`) have none on Linux either, so the file is per directory
   and not per kind.
3. **`/sys/subsystem` stays absent.** It is absent on a current host, so inventing
   one here would be *more* Linux-like than Linux; the pin asserts its absence, so a
   later "fix" that adds it goes red.

**Pin**: three claims in `user/tests/src/bin/drm/t-uevent.rs` (the module directory
exists and is empty, `/sys/subsystem` stays absent, the root bus's `uevent` reads as
an empty file) and a host test
(`the_module_directory_exists_and_is_empty_and_the_root_bus_answers_uevent`) pinning
the same table with the mode. **Counterfactual**: with both nodes unbuilt the sweep
is `pass=243 fail=1` and the two red claims are exactly those two (the absence claim
stays green, correctly). **Gates**: x86_64 `pass=244 fail=0`, kunit 35; aarch64
`pass=243 fail=0`, kunit 35 - after three runs whose reds were all the documented
aarch64 EL0 flake (`EXCEPTION: synchronous ESR_EL1 0x96000047`, the lane hung at the
report; killing that lane's QEMU and re-running was green).

**A pin defect these runs exposed** (fixed in the same turn,
`user/tests/src/bin/proc/t-proc-access.rs`): that pin's two fixtures slept 20 s and the
aarch64 arm spends longer than that on the matrix under TCG, so
`the dropped process's entry still names it` went red because the fixture had
*exited* - a race the machine's speed decided, not a behaviour. Both fixtures sleep
120 s now and the parent kills them, so the matrix cannot outlive them.

### §7.9q With a NIC on the bus, `settle` returns at once

Two boots of the same image (the tree of §7.9o/§7.9p in both), differing only in
whether QEMU was given `-device virtio-net-pci`:

| | no NIC (`nc-boot.log`) | with a NIC (`nc2-boot.log`) |
|---|---|---|
| `/run/udev/data` at local.d time | **1** record (`b254:0`) | **5** (`b254:0/1/2`, `c226:0`, `c226:128`) |
| an explicit `udevadm trigger --action=add` | lists 12 syspaths, still 1 record | lists 14 (the two links included), still 5 |
| `udevadm settle --timeout=5` | `rc=1` | **`rc=0`** |
| heartbeats between `Waiting for uevents to be processed` and `Starting networking` | 24 (≈120 s, libudev's default) | **0** |
| `/sys/class/net` | an empty class | `lo` and `eth0`, with the words of §7.9o |

So the 120 s wait of §7.9h is **not** a fixed cost: on a machine whose bus carries a
network card it does not happen at all. The obvious next question is which of the two
facts changed - the daemon recording more devices, or the class existing at all - and
one boot with the class but no NIC answer is already in the table: the class is empty
there and the wait is still 120 s, so the difference is on the device side rather than
the class side. **An observation, not a diagnosis**: two boots, one variable, and the
mechanism inside udevd is still unread.

### §7.9r Every receive door on a device-event socket, not only `recvmsg`

The bus was handed a socket whose `recvmsg(2)` worked and whose `read(2)` and
`recv(2)` answered `EBADF`. Both facts are measured, on both sides of the seam.

**Linux first** (`doors.c`, 7.2.11, root, publishing by
writing `add` to `/sys/devices/virtual/mem/null/uevent`):

| door | empty queue | after an event |
|---|---|---|
| `recv(MSG_DONTWAIT)` | `-1 EAGAIN` | 156 bytes |
| `recvmsg(MSG_DONTWAIT)` | `-1 EAGAIN` | 156 bytes |
| `read` `O_NONBLOCK` | `-1 EAGAIN` | 156 bytes |
| `recv(0)` | parks | woken by an event 300 ms later, 156 bytes |

So the family is one contract on every door, and the empty queue's answer is
`EAGAIN`.

**The same program inside the guest** (a NIC-less image, ``,
`/root/doors.txt`), on a descriptor just bound:

```
recv(MSG_DONTWAIT) empty   -> -1 errno=9 (Bad file descriptor)
recvmsg(MSG_DONTWAIT)      -> -1 errno=11 (EAGAIN)          correct
read O_NONBLOCK empty      -> -1 errno=9 (EBADF)
read() after an event      -> -1 errno=9 (EBADF)
recv(0) after an event     -> -1 errno=9 (EBADF)
recvmsg(0) after an event  -> 145 bytes                      correct
recv(0) empty (blocking)   -> -1 errno=9 (EBADF)
```

`EBADF` on a descriptor the process had bound a moment earlier, and only on a
*kobject* socket. The cause was a single missing branch: `handle_recvmsg`
(`src/net/socket.rs:3304`) asked `crate::uevent::exists(handle)` and served the
handle from the bus, while `handle_recvfrom` (`:2637`) had branches for the route
family, packet sockets, the unix family, the channel family and vsock and then fell
through to `socket_handle_of_fd` + `recv_common` — whose IP-registry lookup
(`src/net/socket.rs:3494`) answers `Err(err::EBADF)` for a handle the IPv4 tables
have never heard of. `read(2)` inherits it, because `handle_read`
(`src/syscall/linux/fs/file.rs:4846`) routes a socket descriptor through
`socket_read` → `handle_recvfrom`.

**Served now**: `recvfrom_netlink`, called from `handle_recvfrom` for a
`uevent_handle_of_fd` descriptor — the same queue, the same `sockaddr_nl` source
(kernel: port 0 on group 1), the same park for a blocking door, and `EAGAIN` when
`MSG_DONTWAIT`/`O_NONBLOCK` asked not to wait. `recvmsg_netlink` keeps the
control-message half (`SCM_CREDENTIALS`) that only `recvmsg` can carry.

**Why the door must not decide the answer**: `read(2)` and `recv(2)` are what a
program uses when it does not care who sent the message, and udev's older workers
and the small initramfs listeners read the bus that way. Which door a listener
happens to pick cannot be the difference between hearing a device and being told
its own descriptor is invalid.

**The measurement that had to be discarded, and why it is recorded**: the same
NIC-less image was built to test a planned rewrite of the bus's *wake* path — a
per-socket waiter list in place of `crate::net::wake_waiters()`, whose registration
lands on the caller's network namespace's stack while the publisher wakes the
machine's. A listener parked on an empty queue in that image was woken **without
any net stack running** (`net: no adapter; sockets answer ENETDOWN`, so
`net::service` never starts), because `block_until_nanos` re-evaluates its
condition every cycle: a missed wake costs one cycle here, not a hang. The rewrite
would therefore have had no observable defect to pin, and a rewrite whose
counterfactual stays green is not a fix (AGENTS.md's counterfactual criterion). The
namespace weakness is real in the code and named as a divergence instead; the pin
went to the defect the same probe had actually found.

Pin: `user/tests/src/bin/drm/t-uevent-doors.rs` — 11 claims, the three non-blocking
doors on an empty queue, `read`/`recv`/`recvfrom` answering an announcement, the
`recvfrom` source being the kernel's port 0 on group 1, and a blocking `recv(2)`
holding an event announced 300 ms away. Counterfactual (`uevent_handle_of_fd`'s
branch disabled): `pass=244 fail=1`, exactly **8** claims of this program red —
every `read`/`recv`/`recvfrom` claim and the blocking `recv` — while both
`recvmsg` claims stayed green. Gates: x86_64 `pass=245`, aarch64 `pass=244`,
`mpos-kunit 35`, host lib 719.

### 7.9s A device-event socket answers its options, or refuses the name

A `NETLINK_KOBJECT_UEVENT` socket is not in the network registry, so
`getsockopt(2)` reached a branch written when the only option anyone asked was
`SO_PASSCRED`: one name answered from stored state, **everything else a zero**.
That zero was a claim — the socket had been told a value it never stored — and it
is the shape this repository treats as the worst answer it can give. It was found
by asking a freshly bound socket the questions a socket-api shim asks.

Measured first, on Linux 7.2.11, as root **and** unprivileged (the two tables
agree; `wide.c/set.c/set2.c/tv.c/trunc.c/pc.c`):

| the question | Linux's answer |
|---|---|
| `SO_TYPE` / `SO_PROTOCOL` / `SO_DOMAIN` | `3` (`SOCK_RAW`) / `15` / `16` (`AF_NETLINK`) — answered on `get`, refused (`ENOPROTOOPT`) on `set` |
| `SO_RCVBUF` / `SO_SNDBUF` fresh | `212992` each (the `SOCK_DGRAM` sysctl pair) |
| `set(SO_RCVBUF, 4096)` then read | `8192` — the ask is doubled |
| `set(SO_RCVBUF, 1<<28)` | `8388608` — capped at `SOCK_MEM_MAX` before doubling |
| `set(-1)` | `8388608` — a negative ask reads as unsigned |
| `SO_RCVLOWAT` / `SO_SNDLOWAT` | `1` (both fresh); `SO_SNDLOWAT` is `ENOPROTOOPT` on `set` |
| `SO_INCOMING_CPU` / `SO_BUSY_POLL` | `-1` / `0` fresh, both read back what a set stored |
| `SO_OOBINLINE`, `SO_DONTROUTE`, `SO_TIMESTAMP`, `SO_BROADCAST`, `SO_REUSEADDR`, `SO_KEEPALIVE` | `0` fresh, read back a set |
| `SO_LINGER` | a `struct linger`: `8` bytes, `{0,0}` fresh, a 4-byte set is `EINVAL` |
| `SO_RCVTIMEO` / `SO_SNDTIMEO` | a `struct timeval`: `16` bytes, a 4-byte set is `EINVAL` |
| unknown `SOL_SOCKET` name, `SO_TYPE`/`SO_PROTOCOL`/`SO_DOMAIN`/`SO_ERROR`/`SO_ACCEPTCONN` on `set`, any `SOL_NETLINK` option | `ENOPROTOOPT` |
| `SO_REUSEPORT` | `EOPNOTSUPP` |
| `SO_PRIORITY`, `SO_MARK` | `EPERM` |
| a short `get` buffer | **truncated**, not refused: `optlen` answers `min(cap, width)` — a 2-byte buffer on `SO_RCVBUF` gives 2 bytes, a 4-byte one on `SO_LINGER` gives the first word |
| `set(SO_PASSCRED, len<4)` | `EINVAL` |

Served: every row above. `src/uevent.rs` gained `SubOpts` (one stored word per
option, the defaults Linux's), `option_named(level, optname, for_set) -> Result<Named,
isize>` (the one table, with the direction as an argument because the identity
names are readable and not settable), `Named::word(i)` for the pair-valued options,
and `option_get`/`option_set`. `src/net/socket.rs`'s `getsockopt` branch now
truncates and reports `min(cap, width)`, its `setsockopt` branch refuses by name
and runs the buffer pair through the same `super::sock_buffer_size` the IP family
already used (so the doubling, the ceiling and the floors are one implementation
rather than two).

Named divergences, all harmless to a listener: `SO_RCVTIMEO`/`SO_SNDTIMEO` are
stored and read back but steer no deadline here (a blocking receive waits on the
bus, and this kernel has no per-socket timeout on any family yet — the IP path
does not model it either); `SO_TIMESTAMP` is stored but no control message is
attached for it; `SO_BUSY_POLL`/`SO_INCOMING_CPU` are pure state. `SO_RCVBUF`
does not size the bus's queue — that is `QUEUE_MAX`, which is the bus's own
policy and measured in §7.9g.

Pin: `user/tests/src/bin/drm/t-uevent-opts.rs`, 22 claims. Host runs claim nothing:
Linux refuses two rows of this very table by permission on a host
(`SO_REUSEPORT` sets, `SO_PRIORITY`/`SO_MARK` are `EPERM` only unprivileged), so
the reference is the table above rather than a claim made there. Counterfactual
(the pre-fix branch restored, a zero for every unmodelled name): `pass=245 fail=1`,
**14 of the 22 claims red** — identity, both defaults, both doublings, both
low-water rows, `SO_INCOMING_CPU`, three refusals, the identity `set`, the
truncation and the `SO_LINGER` width — while the two claims that were already
right (`SO_PASSCRED`, `SO_REUSEPORT`'s refusal under the short guard) stayed
green. Gates: x86_64 `pass=246`, aarch64 `pass=245`, `mpos-kunit 35`, host lib
719.

### §7.9t The receive timeout a device-event socket stores, and the wait it bounds

`SO_RCVTIMEO` was one of the options §7.9s taught the socket to *answer*: it
stored a value, read it back, and steered nothing. A blocking receive on an
empty queue therefore waited forever however small the timeout was, which is
not Linux: measured on the host (`rt`, Linux 7.2.11, HZ=100)
a socket given 200 ms answers **`EAGAIN` at 202-208 ms** on `recv(2)`,
`recvmsg(2)` and `read(2)` alike, and an event announced at 150 ms inside that
window is returned instead (156 bytes). `MSG_DONTWAIT` answers at once whatever
the timeout says, and `{0, 0}` means *no* timeout rather than a zero-second one.

Two more facts the same probe series settled, both of which the implementation
had to honour:

- **The value is 16 bytes, not 8.** `struct timeval` on this host is two 64-bit
  fields, so `get` answers `optlen = min(cap, 16)` at every cap from 0 to 20 and
  `set` refuses every length 0..15 with `EINVAL` while accepting 16 and longer
  (`tv2`). Cap 0 copies nothing and reports 0.
- **`tv_usec` is range-checked and the value is quantised to the tick.**
  Outside `0..=999_999` the answer is `EDOM` (`{0,1000000}`, `{0,-1}`, `{-5,-5}`
  all refused); inside it, the microseconds are **rounded up to the next whole
  millisecond with a carry into the seconds** — `{0,1}` reads back
  `{0,1000}`, `{0,4999}` → `{0,5000}`, `{0,5001}` → `{0,6000}`, `{0,999999}` →
  `{1,0}`, `{2,500000}` unchanged (`tv4`). A negative pair alone
  (`{-1,0}`) stores `{0,0}`.

Served: `crates/err`'s missing `EDOM = -33`; `uevent::normalise_timeval` (the
range check and the rounding, one place, so `set` and the wait agree);
`uevent::receive_deadline(id)`, which turns the stored pair into an absolute
`since_boot_nanos` stamp or `None` for "no timeout"; and `net::socket`'s
`wait_for_event(handle)`, which both receive doors now call instead of parking
unbounded — the timeout path registers with the stack the same way `park_until`
does and maps `WaitEnd::Deadline` to `EAGAIN`.

Named divergences: the rounding is to the millisecond rather than to a tick this
machine does not have a fixed period for; and a timeout is per call, re-read at
each receive, where Linux reads the stored `timeval` against its own clock.

Pin: `t-uevent-doors`'s timeout section (11 claims). Each *blocking* door runs
in a forked child that reports `(answer, errno, millis)` through a pipe and is
bounded by the parent at `BOUND_MS`, because a door that waits forever would
otherwise report as a lane timeout rather than a claim — the first
counterfactual measured exactly that (`=== FAIL t-uevent-doors timeout=120s`),
and an `alarm(1)` did not end the park either. Counterfactual (the stored
timeout steers no wait, `match None::<u64>`): the three doors go red — the
bounded child is killed at its bound and the claim fails by name — and the
`{0,0}` claim goes red with them, since "did not answer inside 300 ms" and
"never answers" are the same observation. Gates: x86_64 `pass=246`, aarch64
`pass=245`, `mpos-kunit 35`, host lib 719.

### §7.9u A parked listener wakes on a machine that has no network device

The bus's wake list was a field of a **network stack** (`Stack.waiters`), and
`subscribe`/`wake_waiters` both went through `with_stack(…)`. A machine with no
NIC has no stack, so both calls were no-ops: a listener that parked in
`poll(2)`/`epoll_wait(2)` on a `NETLINK_KOBJECT_UEVENT` socket was never on any
list, and an announcement's `wake_waiters()` woke nobody. The events were
queued — an instrumented `publish` printed `queued=1` for udevd's group on a
NIC-less boot — and the daemon nevertheless stayed asleep.

How that reads as a user-visible defect: `udevd` parks in `epoll_wait(-1)` with
no timeout, so "no wake, no work" is permanent. Measured on the same image,
`-device virtio-net-pci` removed:

| | NIC-less, before (§ commit `fac5a41`) | NIC-less, after |
|---|---|---|
| `udevd`'s database after `udevadm trigger` | **0 records** | **5 records** (`c254:0`, `c254:1`, `c254:2`, `c226:0`, `c226:128`) |
| `/run/udev/queue` after the trigger's events | left behind, 0 bytes | removed by udevd |
| `udevadm settle --timeout=2` | killed at the outer bound (`rc=137`) | `rc=0` |
| boot, "Waiting for uevents to be processed" → "Starting networking" | **555** serial lines (the whole ~120 s `udevadm settle` timeout) | **2** lines |

The boot wait was never about the handler's speed or the block layer: the
`udev-settle` service ran `udevadm settle`, whose queue file udevd never
cleared, because udevd had never been told the events were there.

### Served shape

`src/net/mod.rs` now keeps one machine-wide `static WAITERS: Mutex<RefCell<
Vec<TaskId>>>`; `subscribe`/`unsubscribe`/`wake_waiters` use it directly, and
`service`/`irq_service` call `wake_waiters()` after their polls instead of
cloning a per-stack list. `Stack.waiters` is gone: a list that lives inside a
stack cannot outlive one, and a device-event socket does not need a wire.

### Why the pin is a boot measurement, not a `t-*` program

Every sweep lane attaches a `virtio-net-*` device (`docs/notes/` §15.64), so
`with_stack` answers `Some` in every lane and the defective path is
unreachable there. Reverting the fix leaves `t-uevent-multi` **green**, and that
green is the measurement of exactly this blind spot: the lane cannot see the
class. The distinguishing evidence is therefore the NIC-less boot table above,
reproduced on `fac5a41` and on the fixed kernel with the same image and the same
probe (``, ``). `t-uevent-multi`
remains the pin that the wake *works*, and it would go red if the new door were
wired wrong — the lane's absence is a limitation of the instrument, recorded
here rather than hidden behind a green run.

### §7.9v The heartbeat is a build switch: a boot's console belongs to whoever is using it

The hang instrument §7.9 built prints one table of every task slot, every five
seconds, in **every** build. That is right for a boot being read and wrong for a
boot being used: five seconds of quiet is not enough time to type a command, and
each beat is ten lines on this machine (a header, three counter lines, one line
per live slot - six of them, `slot 0`, `1`, `2`, `3`, `4` and the scheduler's
`255`). Measured on one lane's sweep log before this change (the path is
`build/test-lane-x86_64-2/serial.log`, and the next gate run overwrote it): 5
beats, **105 lines**, in a 2920-line log - the largest single recurring voice on
a wire whose other recurring entries were `mpos: ioctl` (8) and `mpos: syscall`
(4). After the change the same path holds 0, as do all eight lane logs of
`build/gate-heartbeat.log`.

| boot, same 12 s idle `/init` | instrument lines |
|---|---|
| `--features heartbeat` (`serial-heartbeat.log`) | **20** (two beats, ten lines each) |
| the same kernel built without it (`.../serial-quiet3.log`) | **0** |

Both boots are 93 and 73 serial lines, so the difference is exactly the
instrument's own output and nothing else moved.

**Why a switch and not a smarter condition inside it.** The stall this was
written for (§7.9's udev livelock) had an `age` that never left **0-3 ms**: the
machine was switching constantly, into the same spin. "Print only when nothing
is progressing" is therefore precisely the state the instrument could not have
detected, and §7.9d/§7.9f's readings - including "no heartbeat at all means the
timer stopped" - lean on the table arriving unconditionally *while it is built
in*. So the honest quieting is to not build it in: `Cargo.toml`'s `heartbeat`
feature, off in every ordinary build, beside `selftest` and argued the same way
(a build switch, not a run-time word: §15.19/§15.24's rule that whether a kernel
carries an instrument is the build's to say).

`heartbeat()` now opens with `if !cfg!(feature = "heartbeat") { return; }` -
measured with rustc (`cfgstr.rs`) that the optimiser drops the
format string from both a debug and an `-O` binary in this shape, which is what
makes a byte scan of the artifact a fair reading. The two real artifacts of both
machines carry none of it:

| artifact | `mpos: heartbeat` occurrences |
|---|---|
| `target/x86_64-unknown-none/release/mpos` | 0 |
| `target/aarch64-unknown-none/release/mpos` | 0 |
| the same kernel with `--features heartbeat` (`mpos-heartbeat.elf`) | 1 (the positive control) |

**The gate now says so, per arm** (`xtask/src/gates.rs`'s
`hang_instrument_offset`, called from `selftest.rs`'s `check_hang_instrument`
right after the test kernel is built): the image the sweep is about to boot must
not contain the marker, and `cargo check -p mpos --features heartbeat` must
still compile - the second half because no xtask command passes the feature, so
nothing else in this repository builds that shape and its body would otherwise
rot silently. It costs ~5 s per arm.

**The trap this ran into, which sharpens AGENTS.md §5's.** The first
counterfactual here was wrong: the feature-off boot still printed two beats
while the artifact on disk was silent. `boot/build.rs` watches the kernel *file*
(`cargo:rerun-if-changed`), and cargo compares its mtime against the build
script's last run - but toggling a feature makes cargo re-*link* an artifact
whose mtime can be older than that run, so the script never re-ran and the
loader kept the previous kernel. Decompressing the payload in the loader's
`OUT_DIR` is what showed it: raw 4543400 bytes with the marker, against the
4534968-byte silent kernel on disk. The fix is blunt and is now the documented
recipe: after building either shape by hand, remove
`target/<arch>-unknown-uefi/release/build/mpos-boot` (or `touch` the kernel)
before rebuilding the loader, and **check the wire, not the file**. `cargo
xtask run`/`test` are not affected: they build both halves through one command,
so the mtimes stay in order.

**Residual, named.** The counters the instrument prints are still bumped in hot
paths when it is off - `EXT4_FILL_BUSY`/`EXT4_RUN_BUSY`, `BLK_BUSY`/
`BLK_WAITER`/`BLK_SUBMITS`/`BLK_RETIRES`, `WAKE_CALLS`, the claim and fill/run
counters: one relaxed store each, on paths as hot as every block submission.
Gating those would touch eight sites and remove the instrument's own inputs, and
the cost has not been measured; the instrument is off by default, so the
question is a performance one for a later round rather than a correctness one
here.

### 7.4a Where the wlroots scan-out wall actually is — **MEASUREMENT**

Item 178 recorded the DRM backend starting and every commit failing at `fb.c:147` with
`Failed to get DMA-BUF from buffer`. The first reading of that line - "so our `drmPrimeHandleToFD`
is refusing" - was wrong, and the wlroots 0.20.1 source says so plainly. `backend/drm/fb.c`'s
`drm_fb_create` opens with

```c
struct wlr_dmabuf_attributes attribs;
if (!wlr_buffer_get_dmabuf(buf, &attribs)) {
    wlr_log(WLR_DEBUG, "Failed to get DMA-BUF from buffer");
    return NULL;
}
```

i.e. the failure is in the compositor's own `wlr_buffer` implementation, before any ioctl. The
kernel-side confirmation: `src/drivers/drm/fb.rs`'s `prime_handle_to_fd` was instrumented for one
boot to print a reason on every `None` (handle out of range, no such handle or no holders, no frames
ensure). The sway boot exported exactly **two** handles (`handle 1`, `handle 3` - the framebuffer the
compositor built itself) and printed **zero** refusal lines, so the prime door is not the one being
asked. `drm_connector_state_update_primary_fb` (`backend/drm/drm.c`) hands `drm_fb_import` the
`state->base->buffer` locked as is when the backend has no mgpu renderer, so the buffer is whatever
the renderer's swapchain produced - Mesa's `gbm_bo_get_fd_for_plane` on this virgl/GBM stack, which
is userspace and outside this kernel's ABI. The kernel's share of that route is served: `ADDFB2`
with modifiers, a test commit, page-flip events and three applied transactions.

The one real kernel gap the same run names is teardown: `backend/drm/fb.c` closes a framebuffer with
`drmModeCloseFB` and falls back to `drmModeRmFB` **only** when the answer is `-EINVAL`

```c
int ret = drmModeCloseFB(drm->fd, fb->id);
if (ret == -EINVAL) { ret = drmModeRmFB(drm->fd, fb->id); }
if (ret != 0) { wlr_log_errno(WLR_ERROR, "Failed to close FB"); }
```

This card answers `-25` for `0xD0` (the request is not in the dispatch `match`), and `strerror(25)`
is "Not a tty" - the two `[backend/drm/fb.c:223] Failed to close FB: Not a tty` lines at
`00:00:38.80` in `sway.log`. `<drm.h>`'s own documentation of the request is
what makes it worth serving rather than tolerating: `CLOSEFB` closes the framebuffer *without*
disabling planes and keeps it alive while a plane still names it, which is precisely what a
flicker-free transition needs. Work list item 179 carries the next measurement (Linux's answers for
unknown, foreign, already-closed, still-on-a-plane, and `RMFB`-after) and the shape of the fix.

Instrument note: the print was temporary and the untouched file is restored
(`git diff --stat` clean at `8d81b62`); a boot costs ~11 minutes, so the diagnostic and the
attribution fix land in the same round rather than a second boot.

### 7.4e Master is not the variable: card-node EGL stays uninitialized — **MEASUREMENT**

§7.4d left two shapes: `drmSetMaster` before `eglInitialize` on the card node, and the card-node
path with `prime_handle_to_fd` instrumented. The first was measured (``, source
`eglprobe2.c`, one boot, `-I/usr/include/libdrm` because Alpine's `libdrm-dev` keeps `drm.h` in a
subdirectory):

| step | answer |
|---|---|
| `open("/dev/dri/card0")` | `3` |
| `drmSetMaster(fd)` | **0** |
| `gbm_create_device(fd)` | non-null |
| `eglInitialize` on the GBM platform display | **0**, `eglGetError 0x3001` |

So the card node's EGL does not initialize even as master, and the split §7.4d found is Mesa's
driver/loader choice rather than a permission this kernel withholds: the render node initializes,
the card node does not. That also means a compositor's *renderer* can never be the card node's -
correct behaviour for wlroots, which opens the render node for rendering and keeps the card node
for scan-out.

The remaining question is therefore not "can this kernel export" (both spellings succeed, §7.4d)
but "what does the compositor's own buffer do before it asks". The decisive instrument is a sway
boot with `prime_handle_to_fd` printing **every** call - not only the refusals, which §7.4a's
instrument already showed to be zero - so the log says whether the 17 failing commits reach the
door at all.

### 7.4f An empty atomic commit is served, and `reserved` is Linux's own `EINVAL` — **MEASUREMENT + FIX**

niri 26.04's boot log carried `mpos-dbg: commit refused at parse: obj=35 prop=87 value=1073741825: -22`.
`obj=35` is `CONNECTOR_ID`, `prop=87` is `PROP_EDID`, and `1073741825` is `0x4000_0001`, which is the
blob id this card publishes as that connector's *own* EDID value - so the request wrote a property
back with the value it already had, and this kernel refused it.

Linux's answer was measured before anything was changed, because "the value did not change" is the
kind of rule a reader invents. Host kernel 7.2.11 + `vkms`, booted as root holding master
(`probe.c` - a static `/init` that mounts devtmpfs, `finit_module`s a decompressed
`vkms.ko`, then drives the card):

| request | Linux | this kernel, before |
|---|---|---|
| immutable `non-desktop` (flags `0x6`), current value | **`EINVAL`** | `EINVAL` |
| immutable `non-desktop`, changed value | **`EINVAL`** | `EINVAL` |
| immutable `TILE` (flags `0x14`), current value | **`EINVAL`** | `EINVAL` |
| mutable `link-status`, current value | **0** | 0 |
| mutable `CRTC_ID`, current value | **0** | 0 |

So Linux has no "unchanged write-back is a no-op" exemption: `drm_atomic_set_property` refuses on
`DRM_MODE_PROP_IMMUTABLE` before it compares values. **The refusal in `Commit::record` is Linux's own
answer and stays** - and the writer is not niri's own code either: smithay 0.6.0 (`AtomicDrmDevice::new`,
`src/backend/drm/device/atomic.rs:126-129`) snapshots *every* property of every object through
`fd.get_properties(..)` - EDID included - and replays the snapshot in `Drop` (`:240-278`), logging the
failure. It is a teardown, tolerated on both kernels.

Two probe bugs cost two rebuild cycles and are written down because both produce a **wrong table that
looks like a measurement**: `GETRESOURCES` with a null `crtc_id_ptr` and a nonzero `count_crtcs` answers
`EFAULT`; and `SET_CLIENT_CAP` takes `struct drm_set_client_cap { __u64 capability; __u64 value; }` and not
a bare value - the bare form fails **silently**, after which every atomic commit answers `EINVAL`, and
that is indistinguishable from the immutable refusal the probe was asking about. The shape control that
catches it is an empty atomic commit, which must answer 0.

Which is how the *next* defect was found, by writing the pin rather than by reading: **this card refused
an empty commit.** Measured on the same vkms boot (`probe4..6.c`; `errno` captured
inside the call, not through `printf`'s argument order):

| shape | Linux | this kernel, before | now |
|---|---|---|---|
| `count_objs` 0, every pointer NULL, `TEST_ONLY` | **0** | `EINVAL` | 0 |
| `count_objs` 0, real pointers, a real commit | **0** | `EINVAL` | 0 |
| one object, property count 0, `props`/`values` NULL | **0** | `EINVAL` | 0 |
| `count_objs` 1, `objs_ptr` NULL | **`EFAULT`** | `EINVAL` | `EFAULT` |
| `count_objs` 1, `counts_ptr` NULL | **`EFAULT`** | `EINVAL` | `EFAULT` |
| `count_objs` `0xffffffff`, pointers NULL | **`EFAULT`** | `EINVAL` | `EFAULT` |
| `reserved` 1, otherwise a valid one-object request | **`EINVAL`** | **0** | `EINVAL` |
| `TEST_ONLY` \| `PAGE_FLIP_EVENT` | **`EINVAL`** | `EINVAL` | `EINVAL` |
| an unknown flag bit | **`EINVAL`** | `EINVAL` | `EINVAL` |

The check order is Linux's too, and it is what decides the errnos: **flags, then `reserved`, then the
pointers** - a count that says an array will be read makes a null one `EFAULT`, while a total of zero
means nothing is read and NULL is fine. `src/drivers/drm/props.rs::mode_atomic` now reads and refuses a
nonzero `reserved`, serves `count_objs == 0`, guards the two per-object arrays only for a nonzero count,
and skips the `props`/`values` check when the total is zero.

Pinned in `user/tests/src/bin/drm/t-drm-props.rs` (four claims, this card's own fd): empty commit served, one
object with no properties served, nonzero `reserved` refused `EINVAL`, a null object array refused
`EFAULT`. The `reserved` claim names an object with no properties so that the word is the only thing
wrong with the request - the first version sent `count_objs` 0, and a counterfactual that restored only
the empty-commit refusal left it **green**, i.e. it was measuring the other claim. Verified after the
change with `reserved=0` -> 0 and `reserved=1` -> `EINVAL` on the same request.

Counterfactuals, one per half: emptying the `reserved` check reddens exactly `a commit with a nonzero
reserved word is refused` (`got 0, want -22`); restoring the empty-commit refusal reddens exactly `an
atomic commit naming no object at all is served` (`got -22, want 0`). Both restored byte-exact. Gates:
x86_64 `pass=252 fail=0`, aarch64 `pass=251 fail=0`; the `t-ptrace-attach` flake appeared twice and was
re-run green both times.

### 7.4d The export doors answer; EGL on the card node does not initialize — **MEASUREMENT**

§7.4c named the next instrument: a guest probe that exports a GBM buffer through both spellings.
It was built from the image §7.4a used (``, source `gbm.c` and `eglprobe.c`;
`apk add gcc musl-dev mesa-dev` inside the guest), and it answers more than the question:

| probe | result |
|---|---|
| dumb bo on `/dev/dri/card0` (no EGL): `gbm_bo_get_fd` | **6** (success) |
| the same bo: `gbm_bo_get_fd_for_plane(0)` | **7** (success) |
| the same bo: `gbm_bo_get_modifier` | `0x0` (`LINEAR`), stride 512 |
| EGL on card0: `eglInitialize` | **0**, `eglGetError` `0x3001` (`EGL_NOT_INITIALIZED`) |
| EGL on `renderD128`: `eglInitialize` | **1**, EGL 1.5, vendor `Mesa Project` |
| full swapchain on `renderD128` (gbm_surface + GLES2 clear + `eglSwapBuffers` + `lock_front_buffer`): `gbm_bo_get_fd` / `_for_plane(0)` | **10 / 11** (both success), plane count 1, stride 1024 |

So **the kernel's export path is not the wall**: both spellings succeed on a real rendered surface,
with the modifier this device publishes (`LINEAR`). What the probe did find is a client-side split
worth naming: **EGL cannot initialize on the card node at all** (`0x3001`), only on the render node -
which is why wlroots' renderer ends up on `renderD128` while its scan-out buffers must come from the
card's own `gbm_device`. Whether that split is where `wlr_buffer_get_dmabuf` fails is the next
question, and the probe gives it two shapes to test: call `drmSetMaster` before `eglInitialize` on
card0 (sway holds master, this probe did not), and run the card-node EGL path again with the kernel's
`prime_handle_to_fd` instrumented so a refusal prints its reason.

### 7.4c The wall is the atomic swapchain's dma-buf export, not the prime door — **MEASUREMENT**

§7.4a localized the failure to `wlr_buffer_get_dmabuf` and cleared the kernel's prime door. The
question left was *which* buffer fails to answer. One boot answered it by varying what wlroots'
DRM backend is allowed to use (`aa-sway4.start`, image `sway4.img`, both runs
`WLR_BACKENDS=drm WLR_RENDERER=gles2`, 20 s each, logs `/root/sw-nomod.log`, `/root/sw-noat.log`):

| variant | `Failed to get DMA-BUF from buffer` | `Failed to import buffer for scan-out` |
|---|---:|---:|
| `WLR_DRM_NO_MODIFIERS=1` | **17** | **17** |
| `WLR_DRM_NO_ATOMIC=1` | **0** | **0** |

So the wall belongs to the **atomic** path's swapchain, not to scan-out in general: with atomic
disabled wlroots imports its own dumb buffer and the screen is driven (that run was still alive when
the 20 s timeout killed it - `rc=137` - i.e. it never wedged on scan-out at all). Disabling
modifiers changes nothing, which fits the log's own line: `render/egl.c:189 EGL DMA-BUF format
modifiers unsupported` is printed in **both** variants, and the atomic swapchain still asks each
buffer for a dma-buf.

The next instrument is therefore in the guest, not in this kernel: a GBM probe that creates a bo on
`/dev/dri/card0` and calls `gbm_bo_get_fd` **and** `gbm_bo_get_fd_for_plane(bo, 0)` separately,
printing `errno` for each, plus `gbm_bo_get_modifier`. wlroots' `wlr_gbm_buffer` answers
`wlr_buffer_get_dmabuf` through `gbm_bo_get_fd_for_plane`; `gbm_bo_get_fd` is the call that reaches
`DRM_IOCTL_PRIME_HANDLE_TO_FD`, which this card serves (two exports, zero refusals in §7.4a's
instrument). If the `_for_plane` spelling is what fails, the client's answer is that this device
publishes no modifier for the bo wholesale, and the fix belongs to the format/modifier surface of
the renderer rather than to a missing request.

### 7.4b `MODE_CLOSEFB` served, and the two `ENOENT` answers that came with it — **MEASUREMENT**

The sway probe of §7.4a left one kernel-side gap: `drmModeCloseFB` (`DRM_IOCTL_MODE_CLOSEFB`,
`0xD0`, `struct drm_mode_closefb { __u32 fb_id; __u32 pad; }`) fell off the dispatch's `match` and
answered `sequence_refused()`'s `-25`, which `strerror` prints as "Not a tty" — exactly the
`[ERROR] [wlr] [backend/drm/fb.c:223] Failed to close FB: Not a tty` line of that log. wlroots only
falls back to `drmModeRmFB` when the call answers `EINVAL`, so a compositor here could not release a
framebuffer it closed.

Linux's answers (7.2.11, the host's own `/dev/dri/card1`; `cfb.c/q.c/unk.c/pad.c`):
the first close `0`; a second close `ENOENT`; a close from a second descriptor `ENOENT`; `GETFB`,
`GETFB2` and `RMFB` of the closed id `ENOENT`; `CLOSEFB`/`GETFB`/`GETFB2`/`RMFB` of an id nobody
made `ENOENT`; a nonzero `pad` `EINVAL` with the framebuffer untouched. The "still used by a plane"
branch cannot be measured unprivileged (`SETCRTC` is `EACCES` there); it follows `<drm.h>`'s sentence
("as long as the framebuffer is used by a plane, it's kept alive") and is exercised by the pin only
through the closed-then-`GETFB2` claim.

Two answers the tree had claimed for years are not Linux's, and moved with the measurement: an
unknown id on `GETFB`/`GETFB2` was `EINVAL` (now `ENOENT`), and `RMFB` of an unknown id answered `0`
(now `ENOENT`). `t-drm`'s "GETFB2 of an unknown framebuffer is EINVAL" claim moved to `ENOENT` in the
same commit — the test was the thing that was wrong, and the measurement is in the commit body.

Shape served: `Framebuffer::closed` marks the slot; `close_fb` answers `0` and keeps the pixels while
`current_fb`/`cursor_fb` still name it, releasing at once otherwise; `page_flip`/`mode_cursor`'s
critical sections call `drop_closed_fbs` after the new scan-out is installed, so a closed framebuffer
stays alive exactly as long as a plane names it; `RMFB`, `GETFB` and `GETFB2` answer `ENOENT` for it.

Instrument: `user/tests/src/bin/drm/t-closedfb.rs` (16 claims; libc ioctls because rustix has no DRM
wrapper — the crate's allowed third case; `MPOS_DRM_CARD` selects the card for the host reference).
Three uapi traps cost a rebuild cycle each and are recorded in the pin's comments: `struct
drm_mode_create_dumb` puts **height before width**; `DRM_FORMAT_XRGB8888` is `0x3432_5258` ('XR24'
little-endian); and the request word's type byte is `'d'` (`0x64`), so `CREATE_DUMB` is
`0xc02064b2`, not `0xc020b2b2`. Host reference run (Linux 7.2.11): `MPOS_DRM_CARD=/dev/dri/card1` —
all 16 `ok:`, `PASS`.

Counterfactual: the `0xD0` dispatch arm back to `sequence_refused()` reddens 8 of the 16 claims -
the first close, the second close, the second-descriptor close, both `GETFB` spellings of the closed
id, `RMFB` of the closed id, a close of an unknown id, and the `pad` refusal; the three unknown-id
`ENOENT` claims stay green because they belong to the `GETFB` change, which `t-drm` pins.

Gates: x86_64 `pass=251 fail=0` (13.58 s), aarch64 `pass=250 fail=0` (35.74 s), kunit 35 both.
Flakes seen on the way and green on re-run: `t-ptrace-attach` (x86_64) and `t-seccomp` (aarch64),
both documented families. The pin runs on **both** machines because every sweep lane attaches a
`virtio-gpu` device (`xtask/src/qemu.rs`), which is also why it is a `t-*` program rather than the
host-only decode test this item originally proposed.

## §7.4g The EGL wall was the mapping one: card-node `eglInitialize` works once a syscall may read an untouched page — MEASUREMENT

§7.4e recorded that `eglInitialize` on `/dev/dri/card0` answered `EGL_NOT_INITIALIZED (0x3001)`
while the same call on `/dev/dri/renderD128` succeeded, and left the reason open. It was not a DRM
door and not Mesa's loader choice: it was item 188 (`docs/notes/10-performance.md` §10.15a), the
private file mapping whose untouched pages answered `EFAULT` to a syscall.

Two independent clients failed there and both now get past it. On kernel `3f6bd02`, a boot of the
normal image with `-device virtio-gpu-gl-pci -vga none -display egl-headless,gl=on`:

**weston 16.0.0, `--backend=drm`,** in the same boot that failed before the fix:
```
[09:12:14.019] Loading module '/usr/lib/libweston-16/gl-renderer.so'
[09:12:14.086] EGL version: 1.5
[09:12:14.087] EGL vendor: Mesa Project
[09:12:14.137] GL renderer: virgl (AMD Radeon 780M Graphics (radeonsi, phoenix, ACO, DR...)
[09:12:14.657] Using GL renderer
[09:12:14.724] Chosen EGL config details: id:  61 rgba: 8 8 8 0 buf: 24 ... XRGB8888
[09:12:14.731] Output 'Virtual-1' enabled with head(s) Virtual-1
```
and it then reaches its main loop and paints: the serial shows `virtio-gpu: scanning out the
compositor's resource` alternating between two resources (7 and 14, i.e. a real double buffer), and
`weston:disk$0` threads parked in `block_until_nanos`/`block_until_on` where a wedged compositor
would have shown a single spin.

Before the fix the same script ended at `EGL error state: EGL_NOT_INITIALIZED (0x3001)` /
`failed to initialize egl` / `fatal: failed to create compositor backend`.

**What is still open on this machine** (measured, not inferred): weston does not leave its main loop
when a client asks - `kill -TERM` at 25 s logs `caught signal 15` and the process stays in
`park 1 (block_until_on)`. So §7.4's scan-out row is past the EGL wall and the next defect is the
compositor's own shutdown path, which is a separate round.

## §7.4h The compositor's shutdown leaves one thread spinning in a block wait — MEASUREMENT

`§7.4g` ended on an open line: weston logged `caught signal 15` and stayed alive. `§6.76`'s pin
(`t-signal-park`) then removed the cheapest explanation — a caught signal **does** end a parked
`epoll_wait(-1)` and a parked pipe `read(2)` with `-1`/`EINTR` on this machine — so the next question
was when the kill lands. Measured twice on the same image (``, boot line
`-device virtio-gpu-gl-pci -vga none -display egl-headless,gl=on`), with the script polling weston's
own log for `Output 'Virtual-1' enabled` before killing it:

```
waited 2 s for the output
alive after TERM: yes
--- log tail ---
[04:15:33.281] Loading module '/usr/lib/weston/desktop-shell.so'
[04:15:33.299] launching '/usr/libexec/weston-desktop-shell'
[04:15:36.472] caught signal 15
=== end ===
```

So the stall **is** real in the shape §7.4g recorded, once the signal lands after the compositor's
main loop is up (its startup shape exits cleanly: `§6.76`). The next boot asked the process itself,
`/proc/<pid>/stat` field 3 and field 20, and `/proc/<pid>/task`:

```
pid=17 before TERM
stat before: S threads: 2
after TERM:
stat after: R threads: 1
task dir:
17
  *: R 4
```

Reading: the group had **two** threads before the kill (`S`, the main loop parked) and has **one**
after it — the main thread exited and **the surviving thread is running (`R`) with its last park
site 4**, which is the block layer's completion wait
(`src/drivers/virtio/blk.rs:216`, `block_until_uninterruptible_until(4, blk_irq::completed, deadline)`;
site 4 has no other caller). The scheduler therefore never reaps the group, `kill(2)`/`kill -0` still
finds the pid, and the shutdown looks like a hang.

The heartbeat during the same window rules out "waiting on a live transfer":

```
mpos: heartbeat ... blk-busy=false blk-waiter=none blk submits=20020 retires=20020 -- live slots:
mpos:   slot 17 pid 17 name=weston:disk$0 park 4 (block_until_uninterruptible) syscall 11 parks=7238  <-- running
mpos:   slot 19 pid 19 name=weston:disk$0 park 2 (block_until_nanos) syscall 202 parks=3
```

`submits == retires` and `blk-busy=false` mean the mailbox is idle and no submission is outstanding,
while the task is at the completion wait's site and its park count is large — i.e. it is going round
the wait's own loop (`until` → `peek_used()` → re-arm the deadline) rather than sleeping on a device
that owes it a completion. Two candidate mechanisms, neither measured yet, and the next instrument is
named here so the question does not drift:

1. the completion **was** taken by someone else (`finish_request` ran while this task still waited, so
   `completed()` stays false and the used head is no longer its token), or
2. the group's exit retired the sibling (`end_group_siblings`, `src/sched/runtime/child_exit.rs:2219`)
   while it was inside that wait, so the waiting task is no longer scheduleable but still holds the
   mailbox's claim — which the heartbeat's `blk-busy=false` does not show, because `busy()` reads the
   claim's holder and a retired task reads as not alive.

The discriminating print is one iteration counter plus `token`/`completed()`/`busy()`/`holder_slot()`
and the used head, emitted when the count passes a threshold in that loop — not run in this round.

Logged in the work list as item 193; the ROADMAP's display row points here.

### §7.4h, second half: the group is not what stalls, and the wait's loop body never runs

Two follow-ups measured on the same image (``, ``), both
narrowing §7.4h's two candidates:

1. **A group does die with a thread mid-block-transfer.** `p.c` forks a child whose
   thread `pread`s a 189 MiB file in a tight loop while the main thread calls `_exit(0)` 150 ms later;
   the parent reaps with `WNOHANG` in a 5 s bound. Twice, on two different files:

   ```
   file /usr/lib/libLLVM.so.23.1 size=189132768
   child reaped after ~152 ms (status=0, exited=1 code=0)
   RESULT: the group died with a thread in the block layer
   file /usr/lib/libgallium-26.2.6.so size=44895312
   child reaped after ~153 ms (status=0, exited=1 code=0)
   ```

   So `end_group_siblings` retiring a sibling that is parked in the block layer does **not** hold its
   group open - §7.4h's second candidate is wrong in the shape that matters, and the shutdown stall is
   about the surviving thread itself, not the group's bookkeeping.

2. **The completion wait's loop body never runs.** An instrumented kernel printed a line at the fourth
   pass of `transfer`'s wait loop (`src/drivers/virtio/blk.rs`'s `while !blk_irq::completed()`), naming
   `me`, the token, the used head, `completed()`, `busy()` and the holder; and an identical boot with a
   second print at `end_group_siblings` when the retiring slot is the mailbox's holder. Both prints
   fired **zero** times across a boot that reproduced the stall (`alive after TERM: yes`, log ending at
   `caught signal 15`, the surviving thread `R` at park site 4). So the task is not going round the
   deadline loop: the first park at that site is where it stops, and the `peek_used()` spin that
   follows the loop is the other place it can be.

The next instrument is therefore one line **before** the first park and one **after** it returns (token,
`completed()`, `busy()`, holder), not an iteration counter; the two diagnostics that produced these
negatives were reverted and the tree is clean.

### §7.4h, third half: the park itself never returns

A second instrumented kernel put three prints inside `transfer`'s wait
(`src/drivers/virtio/blk.rs`): one at the wait's entry when `busy()` is false or the holder is not the
waiter, one after the park returns without a completion, and one at the `peek_used()` spin when the
head is not the token. A boot that reproduced the stall again (`alive after TERM: yes`, log ending at
`caught signal 15`) produced **zero** of the three.

Combined with §7.4h's earlier zero-firing of the fourth-pass print, the reading is now: the task enters
`block_until_uninterruptible_until(4, blk_irq::completed, deadline)` and **never returns from it** -
neither with the completion, nor at the deadline that call carries. Its own loop body, the
`peek_used()` spin and the retire path are all unreachable in that state, which is why every print
placed after the park stays silent.

That points the next instrument at the primitive itself rather than at its caller:
`block_until_uninterruptible_until` (`src/sched/runtime/task.rs:3164`) should print, once per task, its
site, the deadline it was given and `hal::since_boot_nanos()` at entry and at every re-check - so a park
that never returns names where it stopped and whether its clock moved. The two candidate mechanisms
that remain are the ones §6.24 closed once already (a wait whose deadline is armed against a clock the
park does not answer) and a lost wake with a frozen timer assertion; the instrument above answers which.

### §7.4h, a correction: the park does return

An instrument inside `block_until_uninterruptible_until` itself - one line before every `schedule` and
one after the wait returns, for `weston` tasks only - ran in a boot of the instrumented kernel. Every
line it printed was a **pair**, and every pair shows the wait ending:

```
mpos-dbg: until site=4 id=17 sleep now=15924289317 deadline=15928285726 first=1
mpos-dbg: until site=4 id=17 RETURNED now=15924516917 deadline=15928285726
mpos-dbg: until site=4 id=19 sleep now=15937174588 deadline=15941169170 first=1
mpos-dbg: until site=4 id=19 RETURNED now=15937427958 deadline=15941169170
```

No print lacked its `RETURNED`, so in **that** boot no task entered the wait and failed to leave it. The
same boot also failed to reproduce the shutdown stall (`alive after TERM: no`; the probe gave up after
120 s because weston's log never reached `Output 'Virtual-1' enabled` in that time). So the two facts
stand together: the stall did not happen, and the wait behaved.

That corrects the third half above: "the park never returns" was the reading of a boot that **did**
reproduce the stall (three separate prints inside the caller fired zero times), but the primitive's own
instrument has not reproduced that state, and a park that never returns is not something this boot
shows. The honest reading is now: the stall is real and reproducible in the caller's shape
(`alive after TERM: yes` twice), and the primitive returns normally in a boot where the stall did not
occur - so the next step is to catch both in the *same* boot (instrument the primitive, then force the
reproduction), not to treat "never returns" as established.

### §7.4h, the outcome is not one shape: weston on this machine has three

The same probe (`aa-wsig2.start`: start `weston --backend=drm`, poll its log for `Output 'Virtual-1'
enabled` up to 120 s, sleep, `SIGTERM`, sleep, report) produced three different endings across boots:

1. **paints, then ignores `SIGTERM`** - `waited 2 s for the output`, `alive after TERM: yes`, log ends
   `caught signal 15` (twice; §7.4g/§7.4h);
2. **paints, then exits on `SIGTERM`** - `alive after TERM: no`, `state=Z`;
3. **never reaches the output** - `waited 120 s for the output`, and the log's last lines are the
   connector census (`Supported color formats: AUTO`), i.e. weston died before enabling the output.
   The heartbeat in that boot shows it: `gone slot 17 pid 17 name=weston:disk$0 parent=1 park 8
   syscall 318 released=true retired=false fds=18`, with `/proc/<pid>/stat` answering `Z` - weston
   exited on its own, and one `weston:disk$0` thread was left behind.

So "the compositor's shutdown stall" is one outcome of a machine state that is not deterministic, and
the startup failure in (3) is a separate defect the same probe already caught - an earlier boot of it
recorded `Assertion failed: wl_list_empty(&compositor->head_list) (../libweston/compositor.c:
weston_compositor_destroy: 11025)` followed by `Aborted (core dumped)`.

The probe cannot tell (1) from (3) by liveness alone, which is why its next version must record the
child's **exit status and stderr** as well as the log - the assert message is written to stderr, and the
`caught signal 15` line is the only thing that separates "handled the signal and kept looping" from
"never got there".

### §7.4h, the state the machine actually reaches: weston asleep on a futex with nothing to wake it

A probe that records the child's exit status and its stderr (`aa-wsig4.start`; weston writes its log to
**stderr**, so `>/root/wset.log 2>/root/wset.err` puts everything in the second file) and polls for
`Output 'Virtual-1' enabled` produced the fourth combination in one boot:

- `waited 120 s` - the output never came up;
- `alive after TERM: yes` - `SIGTERM` did not end it;
- `/root/wset.err` is **45 lines** and stops after `EGL features:` (`context priority: no`, `buffer age:
  yes`, ...), i.e. between the renderer's EGL set-up and the output creation;
- the heartbeat shows one task: `slot 17 pid 17 name=/usr/bin/weston park 2 (block_until_nanos)
  syscall 202 parks=6831`, and **`parks=6831` is identical on every sample** - the main thread is asleep
  in one `futex(2)` wait and is never woken. No second thread of the process appears in the census.

So the state is not "the compositor is looping"; it is "the compositor's only thread is parked on a
futex whose waker does not exist (it exited, or never started), or whose value nobody sets". That also
explains why `SIGTERM` does nothing: the signal's handler is installed by the Wayland loop, which this
process has not reached, and this kernel's futex wait is not interrupted by a handled signal either
(`docs/notes/` §6.76 measured `EINTR` for `epoll_wait`/`read`, not for a futex park).

The next instrument is on the futex side, not the display side: record `(uaddr, expected value, tid)`
for every `futex(2)` wait and every wake the process makes, and print the wait's owner when the
heartbeat first sees it frozen. That names the mutex or condvar the compositor is sitting on.

### §7.4h, the futex that is never woken

An instrument on the futex door (`src/sched/futex.rs::wait_bitset`, printing the address, expected
value and bitset on entry and how the wait ended, for `weston` tasks only) ran in a boot where the
compositor **did** paint (`waited 2 s for the output`) and then exited by itself (`gone before TERM`).

The whole boot printed exactly **one** line:

```
mpos-dbg: futex wait tid=19 addr=0x7ecbaeb90654 exp=2 bits=0xffffffff now=14502539716
```

- there is **no** matching end line, so that wait never ended - the thread (tid 19) is still inside it
  when the boot is cut at 780 s;
- the heartbeat agrees: `slot 19 pid 19 name=weston:disk$0 park 2 (block_until_nanos) syscall 202
  parks=4`, the count frozen on every sample;
- the main thread is `gone slot 17 pid 17 ... released=true retired=false fds=18`, with its last park
  site 8 = `ext4_scratch_wait` (`src/sched/runtime/task.rs:43`'s vocabulary).

So two shapes now stand side by side, and both are "a thread asleep on a futex nobody wakes":

1. the earlier boot: the process's **only** thread (`/usr/bin/weston`) parked at `syscall 202` with
   `parks=6831` frozen, its log stopping after `EGL features:`;
2. this boot: the main thread **exited**, leaving `weston:disk$0` (tid 19) parked at a futex that is
   never woken, and the slot's own record says `retired=false`.

The second shape is the sharper defect: a thread outlives the exit of the thread that made it, so the
process cannot finish. The questions it leaves are (a) whether that exit was `exit(2)` or
`exit_group(2)` and what `end_group_siblings` saw, and (b) whether a `SIGTERM` to the group reaches a
sibling parked on a futex - item 192 measured `EINTR` for `epoll_wait` and `read`, not for this door.

**Question (a) is answered, and the answer is neither of those two calls** (§6.77b). The group-death
rule had two doors: `take_fatal_signal` walked `end_group_siblings`, and the syscall-exit gate's
`Terminate` arm (`src/syscall/linux/proc.rs`) called a bare `exit`. A task that kills *itself* is
running when the signal is queued, so nothing wakes it and the signal is still pending when `kill`
returns — it is taken at that call's own exit gate, which was the second door. One thread died, the
parked sibling was never retired, `group_dead` stayed false and the parent's `wait4` parked. That is
the `retired=false` in shape 2 above, and the proof is the park dump's own syscall number for the
`gone` slot: `62` (`kill`), not `34` (`pause`). Both doors are now one, `child_exit::die_of_fatal_signal`,
pinned by `t-kill-ends-group`'s self-kill fixture.

**Question (b) is answered too, and the answer was "Linux does, this kernel did not"** (§2.12). A
process-directed signal is not a message to one task: Linux hands it to a thread that may take it, so a
leader whose mask blocks `SIGTERM` does not keep the copy while the only thread that would take it
sleeps on a futex. Measured on Linux 7.2.11 with a leader that blocks before forking its worker and a
worker that unblocks and parks (`p2.c`): `handler ran=1 (on tid 9)`, and
`worker futex returned ret=-1 errno=4 (Interrupted system call)`. Measured here before the fix
(`t-futexsig.c`): `handler ran=0 on tid=0 (main is 5)`, `park is STILL there
after 3 s`, with the park dump showing both threads at `syscall 202`. So a `SIGTERM` to weston's group
did reach a futex door's *neighbourhood* and not the door itself: the copy was on the wrong thread.
`sched::process_signal_target` now picks the member Linux would pick, pinned by `t-signal-park`'s third
shape. What is still owed on this section is item 193's own confirmation: weston's boot reaching a
reaped group, which no boot has yet shown.

### R.9's last tail: the MMIO claim wait had no clock (2026-12-01, item 433)

R.9 closed with one transfer "submitted and never retired" and the parked-path
hunt behind it. Demand paging made that latent shape routine on the second
machine, because a lazy image faults its first instruction on the **ext4** sweep
medium, and every such fault is a block read. The wedge reproduced: a lane
stopped inside two-level exec tests, and the heartbeat build showed a task asleep
in ONE uninterruptible park with its `parks` count frozen (3947) across 178
beats and 853 s of age **while the machine was idle and `now` advanced** -
`mpos: idle now=880259712000` ... `890259761072`, and the ready/sleep dumps
showed the woken task's state as `R`/`S` with a deadline seconds in the past. A
frozen-machine reading (R.9's earlier shape) cannot explain an idle machine whose
clock moves: the park itself had no end.

Two ends were missing, both in the MMIO transport (`drivers/virtio/mmio.rs`):

1. **The claim wait** (`while !mailbox.begin_request(me)`) parked with
   `block_until_uninterruptible_armed` - the registration prevents the "woken,
   lost the claim again" race, but a park of `u64::MAX` has no clock, so a wake
   that was delivered and never observed left the task asleep for the machine's
   life. `block_until_uninterruptible_armed_until` (new, `src/sched/runtime/task.rs`)
   adds the deadline: arm and condition are re-checked before every sleep, and
   the sleep ends at `deadline`, so a lost wake re-registers every 4 ms.
2. **The used-ring look after the wait** spun `while device.peek_used() !=
   Some(token)` inside one `critical_section`; a completion that had not landed
   yet would hold interrupts off and starve the tick. Each look now takes and
   returns the lock, and 50 million looks is a named panic.

Measured: with both ends, the aarch64 arm is green (`pass=357 fail=0`,
`mpos-kunit 52 passed, 0 failed`, total 72.41 s against 551.27 s for the last
green before it). An experiment that made the MMIO transport poll synchronously
ran green except `t-blk-sleep` - which pins the parked transfer as a contract -
so polling everywhere was rejected; the parked path stays and now ends on the
clock. The PCI sibling (`blk.rs`'s same unbounded `peek_used` spin) is named,
not changed: x86_64 has never entered it. The full two-arm gate after the
holder/clock fixes is `build/gate-exec-lazy7.log`: x86_64 `pass=363 fail=0`,
aarch64 `pass=357 fail=0`, both kunit suites clean.

**A third end: the claim could outlive its holder.** A claim's only releaser is
its holder's `finish_request`, so a task killed between submitting and
collecting (the signal tests do this routinely) left the device claimed for the
rest of the boot, and every later transfer parked on it - the heartbeat's
`fill-busy=true` with a frozen `parks` count was that shape. Both transports
now record the holder's **generation** beside its slot (`HOLDER_GEN` in
`blk_irq.rs`, `holder_gen` in `mmio.rs`'s `Mailbox`) and ask
`crate::sched::slot_tenant` instead of `task_alive`: a slot number is recycled
the moment a task is reaped, so slot-only liveness read a dead holder as alive
once its slot had a new tenant (`AGENTS.md` §5's recycled-id rule). A claim
whose holder is gone is reclaimed by the next claimant. `/proc/diskstats`'s
in-flight column is that same question now (`BlockDev::busy`), not a caller-side
counter: the counter leaked one abandoned transfer for the boot and `t-diskstats`
read it as "something is in flight at rest".
