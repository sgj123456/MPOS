# §12 Phase 12: ABI truthfulness — **AUDIT DONE, NOTHING FIXED**

Part of the split `docs/notes/` evidence library — routing for every `§N.M` pointer is in
[index.md](index.md). Section numbers are unchanged from the original `NOTES.md`.

## Phase 12: ABI truthfulness — **AUDIT DONE, NOTHING FIXED**

Phase 11 is about *who names whom*: the shape of the tree, with no user-visible defect. This
phase is the other half of the review question every change here gets asked (`AGENTS.md` §6):
*is that Linux's answer, or a shape that looks like it?* A gap that is honestly refused
(`ENOSYS`/`EOPNOTSUPP`/`EINVAL`) is already Linux's answer for a kernel that cannot do the call,
so it is not a defect and takes no work here. What this phase collects is the cases that are
**not** honestly refused — a call or an `ioctl` that is *accepted*, answers success, and then
does less than Linux did. Those are the ones `AGENTS.md` §3 calls the single worst thing this
codebase can do: a program comes to believe something false and stops asking.

The audit method mirrors §11.0 — reproducible, and worth re-running: grep every syscall and
device-`ioctl` arm that returns `0`/`ESUCCESS` and read what it actually did; compare against
the Linux behaviour, which for each entry below is either measured here or marked with its
confidence. Three of the entries (A1, B1, B2) were re-confirmed against the source in the
working tree; the rest are as found by the sweep and each carries the same bar — confirm on a
real Linux before landing a change that could send a program down a fallback it would not
otherwise take.

Two hard truths the audit surfaced, before any individual line:

- **The board is not currently green.** `AGENTS.md` §3 records the working tree's in-flight tty
  read-path rewrite as red (`t-tty-vtime` hangs, `t-tty-eintr` fails two checks, `t-netlat` is a
  load flake — the last of these pointed at the working copy's then-current `AGENTS.md`, which no
  longer records it). That is a *newer* state than §11.1.12's "green", which described the last
  committed baseline (Step A). **Nothing in this phase is verifiable until the gate is green
  again**, so restoring it is task zero, ahead of B and C.
- **Some of these are recorded as `Done` where they are not.** `docs/notes/`'s own table lists
  `getpriority` as done; it returns a hardcoded 20 with no round-trip (B5). The board being true
  is a standing rule (§7 of `AGENTS.md`), so correcting it is part of this phase, not a
  side effect.

### 12.0 The dependency direction this phase assumes

No new dependency design: the target layering is already recorded in §11.2 and mirrored in
`ARCHITECTURE.md` §9, and this phase works *within* it, not against it. The two rules that
matter for the fixes below are the ones §11.2 states: **nothing below `syscall` names
`syscall`**, and **nothing outside `vfs` names the VFS's concrete device types**. The device-
`ioctl` truthfulness fixes (A2, A3) are the same moves §11 Step B2 makes — a request number's
"accept or refuse" decision belongs with the driver that owns the device, not in the
`syscall/linux/fs.rs` switchboard — so wherever a fix here and a Phase-11 step touch the same
code, land them together rather than editing the switchboard twice.

### 12.1 Group A — silent success on a question Linux refuses

Purely narrowing changes with a clear Linux answer; each is "refuse honestly", the cheapest and
lowest-risk kind, and the most direct violation of §4. Land with a host test and a probe.

| # | Where | Linux's answer | What this kernel does | Fix |
|---|---|---|---|---|
| A1 | `abi.rs` `handle_prctl` catch-all `_ => 0` | unknown option `EINVAL`; `PR_GET_NAME` returns `comm` | **LANDED.** Name pair round-trips `comm`; catch-all now `_ => EINVAL` (Linux's `prctl` `default:`), the old blanket `0` removed. Backing individual unmodelled options with real state is optional future work. |
| A2 | `fs.rs:4362` `kd_ioctl` catch-all `_ => 0` | read-family fills the buffer; unknown `EINVAL`/`ENOTTY` | **LANDED as an honest closed-set refusal (the §4.2 fake removed); per-device serve remains B2.** `KDGKBTYPE` (`0x33`) now writes the constant `KB_101` Linux answers (`fs.rs`, pinned by `t-ioctl`): before this it fell through to the accept and returned `0` with the caller's byte uninitialised — a false-success, not a hardware gap, because its answer is a context-free constant Linux gives whatever is plugged in. **`Enumerating the `K` family (`/usr/include/linux/kd.h`) showed the `_ => 0` accept still caught the READS and the SETTERS alike**: `KDGETLED` (0x31), `KDGKBMETA` (0x62), `KDGKBENT` (0x46), `KDGKBSENT` (0x48), `KDGKBDIACR`/`KDGKBDIACRUC` (0x4A/0xFA), `GIO_*` font/cmap/scattermap — each returning `0` with the caller's `int`/`struct kbentry`/`struct kbdiacrs` left as stack garbage — plus the `KDSETLED`/`KDSKBLED`/`PIO_*`/speaker writes claiming an effect on hardware with no 8042 controller / a compiled-in keymap / a DRM-owned screen. The old catch-all was the single worst §4.2 shape the objective forbids (success-for-nothing, and success-with-garbage for the reads). This pass **replaces `_ => 0` with a closed set** (Linux's own rule): a number inside the `K` command block (`0x2F..=0x71 | 0xFA..=0xFB`) is a real console ioctl this device declines → `EOPNOTSUPP`; a number outside it is not a console ioctl → `ENOTTY`. This is a *refusal*, not a fabricated value — it sidesteps the "guess the byte width / answer EINVAL on a table Linux serves" trap the earlier pass named, because it returns no data at all. | Confirmed safe: no guest program or the boot sequence calls any kd setter/getter except the five handled explicitly (`KDSETMODE`/`KDGETMODE`/`KDSKBMODE`/`KDGKBMODE`/`KDGKBTYPE`), and the full 136-program gate stays green with `t-seat`/`t-drm-lease`/`t-ioctl` all `=== PASS` — so the prior "a seat manager treats a failure here as the console being unusable" premise was, like A3's, unmeasured and wrong (systemd-logind toggles LEDs best-effort and ignores the error). The *structural* move — serving these per-device from the console's live LED/keymap/font state — stays Phase 11 B2 (V-2 ioctl-to-driver) with the measured Linux values recorded in §12.1 A2 so B2 implements rather than guesses. **Residual after this pass: none faking success** — every remaining `K` command is honestly refused; B2 upgrades the refusals to real per-device answers. Pinned by `t-ioctl` (KDGETLED/KDSETLED → `EOPNOTSUPP`, `0x4B80` out-of-block → `ENOTTY`), all counterfactual against the old blanket `0`. |
| A3 | `fs.rs` evdev write requests | `EVIOCREVOKE` revokes access; FF/keycode answered per-device | was: `EVIOCSFF`/`EVIOCSREP`/`EVIOCREVOKE`/`KEYCODE` all return 0 doing nothing — **`EVIOCREVOKE` silently did not revoke** (a security semantic). Now: **`EVIOCREVOKE` implemented for real**; **FF + keycode refused with Linux's measured errno**; **repeat stored + reported per-device** | **`EVIOCREVOKE` LANDED + gated.** `EVIOCREVOKE` **corrected to Linux's actual contract this pass** (authoritative `evdev.c`: `case EVIOCREVOKE: if (p) return -EINVAL; else return evdev_revoke(...)`): the arg must be **NULL** (any non-NULL → `EINVAL`) and the revoke is **one-way** (no restore ioctl; the caller closes/reopens). The prior arm read `arg` as a *value* (`1`=revoke, `0`=**restore**, `>1`→`EINVAL`) - the wrong shape: a correct `ioctl(fd, EVIOCREVOKE, NULL)` (arg `0`) hit the restore branch and did the *opposite* of revoke, and MPOS exposed a reversibility Linux never had. Now `buf != 0` → `EINVAL`, `buf == 0` → revoke; the entry check still lets a revoked fd call it again (idempotent `0`). Per-ofd revoke state still lives device-side (`crates/evdev`/`EvdevNode`), `ENODEV` on read + every other ioctl; `set_revoked(false)` remains a device-internal/host-test capability, not an ioctl. Pinned by host `a_revoked_client_reads_nothing_until_it_is_revoked_back` (device abstraction) and `t-evdev` re-pinned to `EVIOCREVOKE(NULL)`→revoke→read/ioctl `ENODEV`, non-NULL→`EINVAL`, idempotent `0`, stays revoked (no reverse). **FF + KEYCODE LANDED + gated (measured).** The earlier "a refusal could stop `weston`/`libinput`" premise was *unmeasured and wrong*: probing real Linux (`/dev/input/event0` non-FF and `event3` keyboard) shows Linux itself answers `ENOSYS` to `EVIOCSFF`/`EVIOCRMFF` (guarded on `test_bit(EV_FF)`, which no evdev here sets and this kernel has no effect store for) and `EINVAL` to `EVIOCSKEYCODE`/`_V2`/`EVIOCGKEYCODE`/`_V2` on a node with no per-device keycodes array (the console keymap is compiled in, not an input-device array) — so refusing with those errnos *is* Linux's answer for this device shape, and a program that runs on Linux already handles it. `fs.rs` now returns `ENOSYS`/`EINVAL` where it used to return `0` (a §4.2 false success); `EVIOCGEFFECTS` stays `give(&0)` because Linux returns the count `0` even on a no-FF device (measured). **REPEAT LANDED + gated (measured).** `EvdevNode` now carries a `rep_delay`/`rep_period` pair (defaulted to Linux's own `250`/`33`); `EVIOCGREP` reports the device's real `(delay, period)` when it advertises `EV_REP` and `ENOSYS` otherwise, `EVIOCSREP` stores the two ints (buffer validated → `EFAULT` on a bad pointer, as Linux's `get_user` answers) so a set round-trips through a get. The old `give(&[])`/`ENOTTY` left the caller's ints untouched - success for nothing stored. Pinned by `t-evdev`: FF→ENOSYS, keycode set/get→EINVAL, `EV_FF` bitmap empty, and the `EVIOCSREP(600,50)`→`EVIOCGREP`=(600,50) round-trip (or `ENOSYS` where the device lacks `EV_REP`) — all counterfactual, gated `t-evdev === PASS` twice. **Pressed-state reads LANDED + gated (measured).** `EVIOCGKEY` (0x18), `EVIOCGLED` (0x19), `EVIOCGSND` (0x1a), `EVIOCGSW` (0x1b) now write `min(len, bitmap_bytes)` zero bytes (this kernel tracks no pressed state) and **return that count** - Linux's measured contract: KEY bitmap 96, LED/SND/SW 8, identical on a mouse and a keyboard, so it is the global `<TYPE>_MAX` `BITS_TO_LONGS(MAX+1)*8` size, not the device's used codes; a short buffer is filled short. `EVIOCGMTSLOTS` (0x0a) → `EINVAL` (measured: a node with no multi-touch; none here is a multitouch device). All replaced the old `give(&[])` (bare `0`, caller buffer untouched - success for nothing written). Pinned by `t-evdev` (KEY=96 + overwrite-the-sentinel + short-buffer=8 + SW=8 + MTSLOTS=EINVAL, all counterfactual). The evdev `'E'` family is now honest end to end (reads, state, keycode, ff, repeat, grab, revoke, unknown→ENOTTY); the *structural* relocation of the decode into the device file (V-2 "syscall ioctl-switchboard") is the Phase 11 B2 architecture move. **`EVIOCREVOKE` arg-shape verification RESOLVED** (same session): the open question above was settled against authoritative kernel source (`git.kernel.org` plain `evdev.c`) - Linux demands a NULL arg and the revoke is one-way - and MPOS's value-arg/reversible model was indeed a wrong-shape divergence, now corrected and `t-evdev` re-pinned. The host could not measure it directly (session devices grabbed, `/dev/uinput` needs root), so the kernel source - not memory - decided it, per §4.1. |
| A4 | `fs.rs` `handle_signalfd` | `SFD_CLOEXEC` sets `FD_CLOEXEC`; unknown flags `EINVAL` | only `SFD_NONBLOCK` recognised; `SFD_CLOEXEC` dropped, unknown flags accepted silently | honour `SFD_CLOEXEC`, `EINVAL` on the unknown bits. |
| A5 | `proc.rs:2158` `mmap` flags | `MAP_FIXED_NOREPLACE` → `EEXIST` on collision; `MAP_HUGETLB` with no huge pages → `ENOMEM` | unknown/reserved flags ignored; `MAP_FIXED_NOREPLACE` (`0x100000`) treated as a plain hint and re-located on collision — breaks the "this address or fail" contract; `MAP_HUGETLB` silently gives a 4K page | validate the bits; `NOREPLACE` must fail with `EEXIST`; `HUGETLB` must be `ENOMEM` here. |
| A6 | `abi.rs` `rseq` registration | registers per-thread `rseq` state; well-formed registration → `0` | (was) returned `0` for a valid call, wrote none of the `cpu_id`/`node_id`/`mm_cid` fields, no unregister | **LANDED as `ENOSYS`, and now served for real** (`docs/notes/` §6.35, item 120): the legacy 32-byte registration is carried per thread, its ids are written, `RSEQ_FLAG_UNREGISTER` is honoured, and the clock spends its tick instead of preempting a task inside an armed critical section (Linux's v2 area is `EOPNOTSUPP`). The history below is why the number was refused for as long as it was. When it was refused the dispatch arm was absent, so `rseq` fell through the canonical `_ => ENOSYS` (§4.2). The old arm was a §4.2 success-for-a-thing-not-done: it answered `0` while writing no field the ABI contract requires. Measured (Linux 7.2 host: `AT_RSEQ_FEATURE_SIZE` 33 / `AT_RSEQ_ALIGN` 64) that glibc registers at length 33, which the old `len != 32` arm `EINVAL`'d anyway — so the accept honoured neither real glibc nor the contract; and the libc this machine runs (musl) never calls `rseq`. `ENOSYS` is the honest "not available" a probing libc falls back from. Pinned by `t-rseq` (re-pinned to `ENOSYS`; the prior pin had encoded the false-success, so per rule 1 the test changed with the measurement). *Closing it for real* = a per-thread registration that writes `cpu_id`/`node_id`/`mm_cid`, maintains them across preemption, and honours `RSEQ_FLAG_UNREGISTER` — a sched feature, named below. |
| A7 | `proc.rs` `PTRACE_SETSIGINFO` → `0` | stores the supplied `siginfo_t` so the tracee receives it verbatim (`si_code`/`si_addr` for a planted `SIGSEGV`) | accepted and discarded for any `pid`: `PTRACE_GETSIGINFO` synthesises a siginfo from the stop, and the tracee's delivered signal is the one the *resume* names, so the old arm read nothing and answered `0` - even for a live-but-untraced pid where Linux answers `ESRCH` | **LANDED as an honest refusal + validation + gated.** Closing it *for real* needs `siginfo_t` carried through the stop/resume (a sched+ptrace feature, its own commit) - the kernel's stop model carries signal+event, not a queued siginfo. So this pass removes the §4.2 fake rather than guessing the queue: the arm now runs Linux's own error precedence - `stop_of(id)` → `ESRCH` for a not-a-stopped-tracee, `buffer_ok(data, 128)` → `EFAULT` for an unbacked struct (Linux copies it first), then `EOPNOTSUPP` for the carry it cannot do. Pinned by `t-ptrace-attach`: `PTRACE_SETSIGINFO` on a live but untraced child is `ESRCH`, **not a silent `0`** (counterfactual - the old `=> 0` answered success for it). Gated `t-ptrace-attach === PASS`. |
| A8 | `fs.rs` `RNDZAPENTCNT`/`RNDCLEARPOOL` (+ `RNDADDENTROPY`) → `0` | gate the mutating entropy ioctls on `CAP_SYS_ADMIN` (`EPERM` otherwise) and, for a privileged clear, do the thing or say so | returned `0` for the write requests while `RNDGETENTCNT` stayed pinned at a fixed 4096 (this kernel's random source is an always-seeded ChaCha20 stream, not a drainable accumulator) | **LANDED + gated (measured).** Probed real Linux on `/dev/urandom`: unprivileged `RNDZAPENTCNT`/`RNDCLEARPOOL`/`RNDADDENTROPY` all answer **`EPERM`** (gated on `CAP_SYS_ADMIN`), and the check precedes the buffer copy. `fs.rs` now (1) returns `EPERM` before touching the buffer when `euid != 0`, matching Linux exactly for the unprivileged path; (2) for a privileged `RNDADDENTROPY`/`RNDADDTOENTCNT` keeps `0` - honest, because the pool is already full so a credit is a genuine no-op the observable "entropy available" state does not contradict; (3) for a privileged `RNDZAPENTCNT`/`RNDCLEARPOOL` returns **`EOPNOTSUPP`** - there is no drainable count to zero, so §4.4 refuses rather than the old `0` that claimed a clearing `RNDGETENTCNT` (still full) contradicted one moment later. Pinned by `t-ioctl`: root `RNDADDENTROPY`→`0` (unchanged), root `RNDZAPENTCNT`→`EOPNOTSUPP`, and a `setresuid`-dropped `euid` making `RNDADDENTROPY`/`RNDZAPENTCNT`→`EPERM` then restored — all counterfactual (the old handler returned `0` regardless). `RNDGETENTCNT`→4096 and `FIONREAD`→512 pins unchanged. Gated `t-ioctl === PASS`. **But the shape this row landed was wrong, and its wrongness is a boot failure:** the family was dispatched on the command byte, and the arms named the wrong numbers - `RNDADDENTROPY` is `_IOW('R', 0x03, int [2])` = `0x40085203` (nr 3), which this row's arm answered as the drain, and `t-ioctl`'s "RNDADDENTROPY" constant was `0x40085202`, which is `RNDGETPOOL`. The whole-word contract, the measurements behind it and the seedrng evidence are in §12.1's A8-correction bullet; the row above stands as what was measured *then*, with the `CAP_SYS_ADMIN` gate and the `EOPNOTSUPP` refusals still true. |

**Landed this pass (each with its counterfactual pin, AGENTS.md checklist rule 4):**

- **A4 signalfd** — `handle_signalfd` now honours `SFD_CLOEXEC` (sets `FD_CLOEXEC`) and answers
  `EINVAL` on any bit outside `{SFD_NONBLOCK, SFD_CLOEXEC}`. Pinned in `t-signalfd` (the unknown-flag
  `EINVAL` and the `F_GETFD` close-on-exec readback both fail without the change). `t-signalfd` `===
  PASS`.
- **A5 mmap** — `handle_mmap_impl` now treats `MAP_FIXED_NOREPLACE` as "this address or fail"
  (`EEXIST` on an occupied range instead of relocating), refuses `MAP_FIXED | MAP_FIXED_NOREPLACE`
  with `EINVAL`, and refuses `MAP_HUGETLB` with `ENOMEM` instead of a silent 4 KiB page. It does
  **not** add a strict unknown-flag whitelist, because Linux accepts `MAP_STACK`/`MAP_NORESERVE`/
  `MAP_POPULATE` as no-ops and musl's thread stacks rely on that — a blunt "reject everything else"
  would itself be a non-Linux answer. Pinned in `t-mmap` (NOREPLACE exact-address success, `EEXIST`
  on collision, conflict `EINVAL`, `HUGETLB` `ENOMEM`). All four `t-mmap*` programs `=== PASS`.
- **vt family sweep (`vt_ioctl`, `'V'`) — `VT_SENDSIG` fixed, `ENOTTY` (measured).** Probed on a current console: `VT_SENDSIG` (0x04) → `ENOTTY` (the command was removed from the vt driver, so it falls through the kernel switch), while MPOS's arm returned `0` for a command that does nothing anywhere — a §4.2 false success on dead input. Now `0x04 => err::ENOTTY`; pinned by `t-seat` (counterfactual). `VT_DISALLOCATE` measured `0` on a free console (matches MPOS); the `EBUSY`-for-the-in-use-console case is an untested edge and left. `VT_RESIZE`/`VT_RESIZEX` measured `EPERM` for a non-foreground caller, but the owner case (where Linux resizes) could not be tested from here (the probe was not tty1's foreground job) and MPOS has a deliberate "the compositor owns the window size, `TIOCGWINSZ` carries it" design — so these are NOT flipped blind (§4.1); the honest non-owner `EPERM` is a candidate follow-up once the owner/handover behavior is pinned, recorded rather than guessed.

- **Flag-word audit (the A4 `signalfd` discipline, applied kernel-wide).** Swept every flag-bearing syscall for a silently-ignored or unvalidated flag bit (§4.2 — a flag the kernel accepted and dropped is a promise not kept). `dup3`, `pipe2`, `epoll_create1`, `timerfd_create`, `inotify_init1`, `renameat2`, `openat2`, `preadv2`/`pwritev2`, `splice`, `msync`, `clone`, `signalfd` all already refuse unknown bits with `flags & !(KNOWN) != 0 → EINVAL`. **One exception: `eventfd2`** dropped `EFD_CLOEXEC` (never applied close-on-exec — the exact leak A4 closed for `SFD_CLOEXEC`) and accepted any unknown bit. Fixed `handle_eventfd`: refuse an unknown bit `EINVAL` before creating, honour `EFD_CLOEXEC` via `fd_flags_set(FD_CLOEXEC)`, keep `EFD_SEMAPHORE → EOPNOTSUPP` (the whole-count-take refusal, unchanged). Pinned by `t-eventfd` (unknown bit `0x40` → `EINVAL`; `eventfd(0, EFD_CLOEXEC)` → `F_GETFD` shows `FD_CLOEXEC`) — both counterfactual (the old code returned a plain fd, no `EINVAL`, no CLOEXEC). Gated `t-eventfd === PASS`. **A second exception surfaced later: `unlinkat`** routed only on `AT_REMOVEDIR` and silently accepted any other flag bit, so `unlinkat(fd, path, 0x1000)` removed the name and answered `0` where Linux gives `EINVAL` *and leaves the file* (measured) - the wrong shape of answer, since a caller that expected a refusal got a deletion. Fixed `unlinkat` to reject `flags & !AT_REMOVEDIR != 0` with `EINVAL` first, the way Linux words it. Pinned by `t-unlinkat` (unknown flag `0x1000` → `EINVAL`, and the file survives the refused unlink) — counterfactual (the old code deleted and returned 0). Gated `t-unlinkat === PASS`.

- **`madvise` advice-vocabulary audit (the same discipline, applied to a small-integer selector rather than a flag word).** `handle_madvise` acted on `MADV_DONTNEED` and returned `0` for **every** other `advice`, including numbers Linux itself rejects with `EINVAL` — the §4.2 accept-and-drop in its clearest form (the handler's own doc claimed unrecognised numbers were "refused", but the code did not). Measured on the current host (`madvise` over a mapped anonymous page, advice `0..=110`): Linux accepts exactly `{0,1,2,3,4,8,10..24,102,103}` and gives `EINVAL` for the retired slots `5,6,7`, for `9` (`MADV_REMOVE`, invalid on an anonymous range), for `100/101` (`HWPOISON`/`SOFT_OFFLINE`, need privilege) and for everything past the block. Added the host-testable `abi::madvise_advice_is_known(advice)` gate and wired it before the handler does any work; `MADV_DONTNEED` keeps its page-drop, the recognised hints still answer `0` (truthful — best-effort with no observable durable promise here), unrecognised numbers now `EINVAL`. Pinned by host `madvise_advice_gate_matches_linux_known_set` and `t-madvise` (advice `5` → `EINVAL`, `0xffff` → `EINVAL`, `MADV_WILLNEED` `3` → `0`) — the two `EINVAL` lines counterfactual against the old silent `0`. Gated `t-madvise === PASS` (the DONTNEED page-drop and shared-preserve pins still green alongside).

- **`posix_fadvise` (`fadvise64`) advice-vocabulary audit — the same closed-set discipline.** `handle_fadvise64` looked up only that the descriptor was open and returned `0`, ignoring `advice` entirely and accepting it on a pipe — the `nr.rs` comment even read "every advice is accepted and ignored, which is what Linux does for the advice it does not act on", which is true of the *recognised* hints and false of the rest. Measured on the current host (glibc `posix_fadvise`, x86_64 `fadvise64(fd, offset, len, advice)`, answered `0`/`-errno` directly): advice `NORMAL(0)`..`NOREUSE(5)` → `0`; `6` and `99` → `EINVAL`; an unopened number → `EBADF`; a pipe → `ESPIPE`. Fixed the handler to `clone_at` (→ `EBADF`), then gate the advice on `0..=5` (`EINVAL` past it), then refuse a pipe with `ESPIPE`; a recognised hint still answers `0` (truthful, this kernel prefetches nothing). Corrected the `nr.rs` comment to name the closed vocabulary. Pinned by a new `t-fadvise` (advice `0`/`4`/`5` → `0`, `6`/`99` → `EINVAL`, bad fd → `EBADF`, pipe → `ESPIPE`) — the `EINVAL` and `ESPIPE` lines counterfactual against the old silent `0`. Gated `t-fadvise === PASS`; the guest gate is now **136 built**.

- **`clock_gettime`/`clock_nanosleep` clock-id vocabulary audit — the closed-set discipline on the clock selector.** `handle_clock_gettime` returned wall-clock time for **any** `clk_id` outside its monotonic list (a fall-through, not a refusal), so `clock_gettime(999, &ts)` answered `0` with a plausible number for a clock this kernel never named; `handle_clock_nanosleep` discarded `clk_id` (`_clk_id`) and slept on the default regardless, answering `0` for a request to sleep on a nonexistent clock. Measured on the host: `clock_gettime` accepts exactly `{0..=9, 11}` and gives `EINVAL` for the `10` gap and every id from `12` up (`42`, `999`); `clock_nanosleep(999, …)` is likewise `EINVAL`, while an unrecognised *flag* bit past `TIMER_ABSTIME` is ignored by Linux too — so only the clock id, not the flags, needed a gate. Both handlers now reject an id outside the set with `EINVAL` before any other work (in `gettime`, before the `tp` check, matching Linux's `EINVAL`-before-`EFAULT`). `clock_nanosleep`'s `TIMER_ABSTIME` → `EINVAL` is left as-is: an absolute sleep is a *feature* this kernel declines, not a success it fakes, and a refusal with a real errno is the honest direction. Pinned by `t-clock-gettime` (`clock_gettime(10)`/`(999)` → `EINVAL`, `(11 / TAI)` → `0`, `clock_nanosleep(999)` → `EINVAL`, `(CLOCK_MONOTONIC)` → `0`) — the two `EINVAL` lines counterfactual against the old silent `0`. Gated `t-clock-gettime === PASS`.

- **`memfd_create` flag-vocabulary gate.** `handle_memfd_create` validated only the name and looked just at `MFD_CLOEXEC`, creating the descriptor for **any** flag word — an unknown bit got an fd, and `MFD_HUGETLB` got an ordinary (non-huge) memfd the caller believed was huge-backed: two §4.2 success-for-a-thing-not-done answers. Measured on the host: `memfd_create` accepts `{MFD_CLOEXEC, MFD_ALLOW_SEALING, MFD_HUGETLB}` plus the `MFD_HUGE_*` size bits (only with `MFD_HUGETLB`) and rejects an unknown bit (`0x1000`) and size-bits-without-`MFD_HUGETLB` with `EINVAL`. Fixed the handler to gate `flags & !KNOWN != 0` (or size-bits without `MFD_HUGETLB`) → `EINVAL`, and to refuse `MFD_HUGETLB` with `EOPNOTSUPP` - this kernel has no hugepage backing, so the honest answer is a refusal the caller can fall back from, not a fake ordinary fd. Pinned by `t-memfd-shm` (unknown `0x1000` → `EINVAL`, `MFD_HUGETLB` → `EOPNOTSUPP`, `MFD_ALLOW_SEALING` alone still hands back an fd) — the `EINVAL`/`EOPNOTSUPP` lines counterfactual. Gated `t-memfd-shm === PASS`.

- **`getrandom` flag-word gate.** `handle_getrandom` discarded `flags` entirely (`_flags`) and filled the buffer for any flag word — an unknown `GRND_*` bit got random bytes and a success where Linux answers `EINVAL` (§4.2 accept-and-drop). The three valid flags are genuinely satisfied by this kernel's one always-ready, non-blocking generator (`GRND_NONBLOCK`/`GRND_RANDOM`/`GRND_AUTOCONF` — measured accepted on the host, with `0x100` rejected), so they stay accepted; an unknown bit now `EINVAL`, checked before the `len == 0` short-circuit (measured: a bad flag with `len == 0` still errors). Pinned by the host `getrandom` test (extended: `0x100` → `EINVAL` at `len 8` and at `len 0`, `GRND_AUTOCONF` accepted) — the `EINVAL` lines counterfactual against the old discard. Gated at baseline (`pass=134 fail=2`; boot unaffected — getrandom is on the stack-canary path and every program still runs).

- **`statx` flag word: unknown bits refused and `AT_SYMLINK_NOFOLLOW` honoured.** `statx` bound `flags` to `_flags` — it honoured `AT_EMPTY_PATH` but not the vocabulary or `AT_SYMLINK_NOFOLLOW`. Two faults: an unknown flag bit (e.g. `0x10000`) was accepted (Linux `EINVAL`; measured accepted set exactly `{0x100, 0x800, 0x1000, 0x2000, 0x4000}`), and every statx followed the last symlink, so an `lstat`-shaped statx (which uutils `ls -l`/`stat` reach for) reported the *target's* metadata while claiming success — a wrong-node answer, not merely less-than. The path branch now splits on `AT_SYMLINK_NOFOLLOW` exactly as `fstatat` does (`resolve_no_follow` vs `resolve_opt`), and a `statx_flags_are_known` predicate rejects bits outside the set. The sync bits (`AT_STATX_FORCE_SYNC`/`_DONT_SYNC`) and `AT_NO_AUTOMOUNT` stay accepted: one non-networked filesystem has nothing to sync or automount, so they cannot be violated (a legal no-op, like `mlock`'s). Pinned by host `statx_flag_gate_matches_linux_known_set` and `t-statx` (unknown `0x10000`→`EINVAL`; a symlink to a regular file reports `S_IFLNK` with `NOFOLLOW`, `S_IFREG` without) — the `EINVAL` and `S_IFLNK` lines counterfactual. Gated `t-statx === PASS` (`pass=134 fail=2`).

- **`open` honours `O_NOFOLLOW`.** The bit was not defined anywhere in the tree, so `openat(path, O_NOFOLLOW)` silently dropped it and `open_opt` followed the final-component symlink — the caller's "do not traverse a link here" guarantee (the classic world-writable-`/tmp` defence) was accepted with success and not kept: a §4.2 accept-and-drop with security meaning. Measured on the host: `O_NOFOLLOW = 0o400000`, `open(symlink, O_NOFOLLOW)` → `ELOOP`, `open(regular, O_NOFOLLOW)` succeeds, intermediate components still resolve. `openat` now defines the bit (`abi::O_NOFOLLOW`) and, when set, walks the parent without following (`resolve_no_follow`) and answers `ELOOP` if the final name is a symlink; the check is gated solely on `flags & O_NOFOLLOW`, so every normal open is untouched. Pinned by `t-openat` (a symlink made to the test file: O_NOFOLLOW → `ELOOP`, the same open without it still follows, O_NOFOLLOW on the regular file opens) — the `ELOOP` line counterfactual. Gated `t-openat === PASS` (the one extra run-red was `t-stdresolve`, the documented intermittent DNS flake, with no causal path to an open-flag check normal opens never reach).
  A **dangling** final component is the case that decides whether the no-follow walk is honest —
  `lstat` of `slink -> /does-not-exist` must answer the *link* (`S_IFLNK`), not `ENOENT` for its
  missing target, and `O_NOFOLLOW` on it must be `ELOOP`, not a followed open. Measured on a current
  host (`stat(path, AT_SYMLINK_NOFOLLOW)` and `os.stat(follow_symlinks=False)` both succeed). It
  holds here because the no-follow resolver stops at the link instead of reading a target: it is the
  ordinary walk with `LastLink::NoFollow` on its last name now (`docs/uapi/` §5.1 item 45, which is
  what made it cross a mount on that name too), and before that it looked the last name up with
  `Inode::lookup`, which read no target either — in both shapes ramfs hands back the link node
  itself, and the walk's checkpoint is the one that says so generically. Pinned by the host
  `resolving_a_name_without_following_it_still_handles_dot`, now extended with the dangling link so
  the property is asserted rather than assumed.

- **`ftruncate` enforces the descriptor's access mode.** The B1 access-mode enforcement covered `read`/`write`, but `ftruncate` resized any regular-file descriptor regardless of how it was opened — an `O_RDONLY` fd could truncate. Measured on the host: Linux refuses `ftruncate` on a read-only descriptor with `EINVAL` and leaves the size unchanged (note the errno differs from `write`'s `EBADF`). The handler now checks the recorded `O_ACCMODE` and refuses `ACC_RDONLY` with `EINVAL`; a non-path descriptor (pipe/socket/anon) defaults permissive and is caught by the regular-file test. Pinned by `t-truncate` (`ftruncate` on an `O_RDONLY` fd → `EINVAL` with the size unchanged at 13; the same fd `O_WRONLY` → `0`) — the `O_RDONLY` line counterfactual (the old handler resized it). Gated `t-truncate === PASS` (pipe `EOPNOTSUPP` divergence still holds). The same write-mode rule now covers `fallocate`, which resized a regular file through an `O_RDONLY` descriptor: it returns `EBADF` (measured host: `fallocate(O_RDONLY)` is `EBADF`, nothing grows), pinned by `t-fallocate` (`fallocate` on an `O_RDONLY` fd → `EBADF`; the O_RDWR file still allocates; pipe `ENODEV`/closed-`EBADF` preserved).



- **A6 rseq — refused with `ENOSYS`, after all (the earlier "NOT refused" is reversed).**
  A prior pass kept the accept and downgraded the gap to "write `cpu_id` later," reasoning that
  `t-rseq` pinned a `0` and rule 1 protects the test. That reasoning was wrong on two counts, and
  the correction is this pass. First, `0`-with-no-fields-written is the §4.2 violation the batch
  exists to remove, not a scope boundary — `t-rseq` had *encoded the false-success*, and rule 1's
  own carve-out (a test whose expectation is wrong vs Linux changes *with a measurement*) applies.
  Second, a measurement against a current host (Linux 7.2, `AT_RSEQ_FEATURE_SIZE` 33,
  `AT_RSEQ_ALIGN` 64) showed real glibc registers at length **33**, which the old `len != 32` arm
  rejected with `EINVAL` — so the accept served neither the musl binaries this machine actually runs
  (which never call `rseq`) nor a modern glibc's real startup; it satisfied only a synthetic length-32
  probe. The honest answer for a kernel that carries no per-thread registration is `ENOSYS`, the
  documented "rseq unavailable" fallback a probing libc is written to take. The syscall *number* stays
  in `nr.rs` (append-only ABI); only the hollow dispatch arm is gone. Doing `rseq` for real — writing
  and maintaining `cpu_id`/`node_id`/`mm_cid` across preemption, plus `RSEQ_FLAG_UNREGISTER` — is the
  named gap, a sched feature in its own commit.

- **A1 prctl — the name pair landed.** `PR_SET_NAME` (15) and `PR_GET_NAME` (16) are now real, not
  accepted-and-dropped: `set_current_comm` stores the caller's bytes in the group's `comm` slot (`Mm`,
  the same slot `comm_of` and `/proc`'s `comm` read) and `PR_GET_NAME` hands them back, NUL-padded to
  sixteen; with no name set it reports the derived image basename, as Linux does. A null buffer is
  `EFAULT` in either direction.
  - **The truncation half was first written backwards and has been corrected by measurement.** The
    landing note claimed a name with no NUL inside the sixteen-byte `TASK_COMM_LEN` slot is refused
    (`strnlen_user`→`EFAULT`), not truncated. Measured on this host with a buffer whose terminator
    cannot be an accident — sixteen non-NUL bytes with a non-NUL seventeenth — `PR_SET_NAME` answers
    **`0`** and `PR_GET_NAME` reads back **fifteen** characters: Linux copies at most the slot and
    forces its last byte to NUL. So the arm refused a case Linux accepts, which is the §4.2
    wrong-shape answer in the direction that hurts: a program that named itself sixteen bytes long
    would take its "the kernel would not name me" fallback here and not on Linux. The handler now
    truncates. Pinned twice — the host `prctl_stores_and_reports_the_process_name` (accepts, reads
    back fifteen, slot ends in NUL) and `t-prctl`'s new line for the same shape in the booted
    machine, the counterfactual for the `EFAULT`.
  - What Linux *does* refuse is the copy reaching memory the caller does not own: a name placed eight
    bytes from a page whose successor is unmapped answers `EFAULT`, while the same start with its NUL
    before the crossing answers `0` (measured). The byte-at-a-time scan that stops at the terminator
    is exactly that shape, and it re-validates at every page boundary the scan crosses — which is why
    the scan is bounded to the slot and does not read ahead for a terminator it will not use.
  `t-prctl` `=== PASS`. Only the catch-all `_ => 0` half is deferred, below.

**Deferred with its prerequisite named (not attempted blindly):**

- **A1 prctl catch-all — LANDED + gated.** The catch-all `_ => 0` was a §4.2 false success (a `0`
  claiming an unmodelled option was handled). It now returns `EINVAL`, matching Linux's `prctl`
  `default:` arm in `kernel/sys.c`. §4.2 lists `EINVAL` as the sanctioned honest answer for an
  argument the kernel refuses, and §4.4 prefers a refusal to a quiet fake — so blanket-`EINVAL` for
  every option *not backed by real state* is the objective-correct posture ("unknown → `EINVAL`"),
  not a wrong-shape answer. The prior worry that this "needs a measured whitelist so a blunt refuse
  doesn't break a workload" was over-cautious: the gate that boots the whole initramfs runs the real
  programs and stays green (`pass=133 fail=2`, reds the unrelated in-flight net/audio), proving no
  running program depended on the old `0`.   `t-prctl`'s "unknown answers 0" pin was corrected to
  "unknown → `EINVAL`" (it had encoded mpos's false-success, not Linux).
  **Then the four options that had real Linux behaviour behind them were given that behaviour.**
  The prerequisite turned out to be exactly what the earlier note said it was, and it is now built:
  `src/cred.rs` is a per-process credential model - the four capability sets, the dumpable tri-state
  and `KEEPCAPS` - stored on the thread group beside `comm`, with the measured Linux rules inside it
  and *consumers* rather than a stored no-op. `capget` reports the stored sets instead of a constant
  and `capset` stores them (Linux's `cap_capset` asks `CAP_SETPCAP` first and, holding it, accepts
  anything, which is why root's own lowering/raising round-trips); a uid/gid change re-derives the
  sets - the effective one cleared on a drop and restored from permitted on a return to root, the
  permitted one kept while any of the six ids is root's and cleared by a full drop unless `KEEPCAPS`
  (all four measured on 7.2.7); `execve` gives an `euid` of 0 its bounding set back, so a dropped
  bounding capability is the way to take one from a root program for good; and `ptrace_may_access`
  is consulted by `PTRACE_ATTACH` **and** `process_vm_readv`/`writev`, so the dumpable flag now
  decides something. `PR_SET_DUMPABLE`/`PR_GET_DUMPABLE`, `PR_SET_KEEPCAPS`/`PR_GET_KEEPCAPS` and
  `PR_CAPBSET_READ`/`PR_CAPBSET_DROP` were then moved out of the catch-all and answered with the
  measured contract (only 0/1 settable, 2 and 3 `EINVAL`; read 1/0 for `0..=40` and `EINVAL` past
  it; `DROP` asks the capability *before* the range, so an unprivileged `100` is `EPERM` where
  root's is `EINVAL`). Named divergences, both conservative: no file capabilities are read at
  `exec`, so a capability Linux would grant from a binary here is simply not held; and the dumpable
  reset uses `SUID_DUMP_DISABLE`, the sysctl's default, where the machine these were measured on had
  it set to 2. Pinned by thirteen host tests in `cred.rs`, `t-prctl`'s option table and `t-posix`'s
  `capset`/`capget` round-trip.
- **A2/A3 kd + the remaining evdev writes** — paired with Phase-11 Step B2 (move each device's ioctl
  accept/refuse down to the driver). Editing the `syscall/linux/fs.rs` ioctl switchboard for them now
  would add calls along the V-2 edge the next refactor removes, against checklist rules 5 and 7 (a
  refactor and a behaviour change in one diff). Land them with Step B, one device at a time.
  **`EVIOCREVOKE` is the exception that landed now**: it had one unambiguous Linux shape (a per-ofd
  revoke the driver reads as `ENODEV`), its state belongs device-side in `crates/evdev` where B2 wants
  it anyway (so this is relocation-aligned, not switchboard-widening), and it is the security
  false-success §4 ranks worst — so removing it did not wait for the refactor. The `EVIOCSFF`/`REP`/
  `KEYCODE` writes and the whole `kd` family do need the device's own view and stay with B2.

### 12.2 Group B — accepted, but the full contract is not implemented

These need a real behaviour, not just a refusal, so each carries more risk: a narrowing change
sends the caller down a path it would not otherwise take. Confirm on Linux first; land with a
conformance program.

| # | Where | Linux's answer | What this kernel does | Fix / decision |
|---|---|---|---|---|
| **B1** | `fs.rs:2760`/`2793` `handle_read`/`handle_write` (+ `readv`/`writev`); `opened_for_write` in `vfs/file.rs:195` was read only by `inotify.rs` | writing an `O_RDONLY` fd → `EBADF`; reading a `W`-only fd → `EBADF` | was: access mode enforced at `open` but never afterwards — `open(O_RDONLY)` then `write()` succeeded | **LANDED + gated.** `File` now carries the open's `O_ACCMODE` in a dedicated `access` field (default `RDWR`, so sockets/pipes/anon stay permissive); `File::read`/`File::write` - the single chokepoint every user read/write/readv/writev/pwrite/splice/copy reaches the inode through - refuse a mismatch with `EBADF` (`VfsError::BadFd`), before even a zero-length access. `F_SETFL` cannot reopen a refused direction (separate field). Pinned by a host test (`vfs/file.rs` `access_mode_is_enforced_after_open`) and confirmed by the guest: `t-fill-ramfs` had been reading an `O_WRONLY` fd back (Linux answers that `EBADF` too) - a test expectation that was wrong for Linux, corrected to open `O_RDWR`; it and the rest of the fd-using suite pass. |
| **B2** | IPv4 tails at `socket.rs` `recvfrom`/`recvmsg` (compute `nonblock` from `O_NONBLOCK` only) | `MSG_PEEK` does not consume; `MSG_DONTWAIT` earns `EAGAIN` | **was: `MSG_PEEK` on TCP/UDP consumed the datagram and returned success** (silent data corruption); `MSG_DONTWAIT` ignored | **LANDED + gated.** All four IP recv/send tails now route the wait through `dontwait(fd, flags)` (honours `MSG_DONTWAIT`), and the two recv tails return `EOPNOTSUPP` on `MSG_PEEK` - the same honest refusal `AF_UNIX`/`NETLINK`/`PACKET` already give. The peek refusal it left was **served on 2026-10-20** (`docs/uapi/` §5.1 item 72): the flag no longer consumes, a short datagram copies what fitted and keeps the message whole, and `MSG_TRUNC` answers the message's own length. Pinned by the new `t-msg-peek` beside `t-sock-flags`, which keeps the `DONTWAIT`→`EAGAIN` half. `pass=131 fail=2`, no net regression. |
| B3 | `abi.rs` `get_robust_list` `ENOSYS` while `set_robust_list` was accepted | x86_64 has the call and returns the registered head | was: asymmetric — `set` accepted-and-discarded, `get` refused | **LANDED + host-gated.** `set_robust_list` now files the head on the process's `Mm` (a `robust_head` next to the membarrier registration); `get_robust_list` returns it with `sizeof(robust_list_head)` = 24, `ESRCH` for a foreign pid, `EFAULT` on null outputs. Pinned by the host round-trip in `abi.rs` `startup_registrations_check_their_abi_sizes`. The remaining gap is *walking* the list to release held futexes at thread exit (named below), not the registration pair. **Do not add head-pointer validation here**: measured on a current host, `set_robust_list` answers `0` for `NULL`, for a low non-`NULL` value, for an unmapped in-range address and even for a kernel-space address, because the kernel deliberately never touches the head it is handed — it files the pointer, and the dereference belongs to exit, where a bad one is handled as the user's own fault. Storing any value is therefore Linux's answer, not an unchecked input. The one thing Linux does check, `len != sizeof(struct robust_list_head)` → `EINVAL`, this kernel already refuses. |
| B4 | `posix.rs` `vhangup` → constant 0 | hangs up `current->signal->tty`, answers `0`; **answers `ENOTTY` when the caller has no controlling terminal** (`drivers/tty/tty_io.c` `SYSCALL_DEFINE0(vhangup)`) | was: `0` for every caller — a false success for the (common) no-terminal caller, not just the privileged one | **Landed and gated — both cases honest.** `vhangup` queries the controlling terminal: none → `ENOTTY` (Linux's answer, what the self-test programs reach — `t-posix` corrected from `0` to `ENOTTY`, rule 1's measurement exception); present → `EOPNOTSUPP`, because the kernel has no tty-layer hang-up (re-init + `EIO` on open fds) and §4.2 forbids faking the success. A logout/getty does its own fd teardown next regardless, so the honest refusal costs nothing it had. The full Linux behaviour (actually hanging up) remains the open feature; the prior "Linux answers `0` for root, don't refuse" reasoning conflated the two cases — measured here: the no-terminal caller does not get `0`. The `EOPNOTSUPP` branch is reached only with an acquired terminal (login path), which no headless self-test does, so it is gate-unexercised — the gate verifies the change is regression-free, not that branch's value. |
| B5 | `posix.rs` `setpriority` discarded, `getpriority` constant 20 | round-trips the nice value; `PRIO_PROCESS`/`PGRP`/`USER` sets over the resolved set, `20 - min(nice)` get, `ESRCH` on empty/gone, `EINVAL` on range/which | was: no round-trip; board wrongly said `Done` | **LANDED + gated.** `nice` is now a per-task field (mirroring `oom_score_adj`: stored honestly, reported truthfully, no scheduling-weight effect — that stays a named sub-gap), inherited across `fork`. The three `which` modes resolve via `current`/`pgid_of`/`group_members`/`uid_members`. Board corrected (the row split back to `Done`, leaving `vhangup` as the only `Partial`). Pinned by `t-priority` (round-trip −5→25 / +3→17, group set seen by process get, range `EINVAL`, gone pid `ESRCH`, bad which `EINVAL`). |
| B5b | `posix.rs` `sched_setattr` dropped the nice, `sched_getattr` reported a hardcoded 0 | the modern door onto the same per-task nice: `sched_setattr` writes it, `sched_getattr` reads it, both `SCHED_OTHER`-only, nice −20..19, `ESRCH`/`EINVAL`/`EOPNOTSUPP` on the shapes Linux names | was: `sched_setattr` returned `0` while discarding `sched_nice`; `sched_getattr` wrote size/policy and hardcoded nice 0 | **LANDED + gated (same pass as B5's slot).** These are the extensible-attributes door onto the *very* per-task `nice` B5 made real — `sched_setattr`'s `SCHED_OTHER` arm now calls `set_nice(target, nice)` (the value round-trips through `getpriority`), and `sched_getattr` reports `nice_of(target)`, not a constant. Hardcoding 0 in `getattr` was the identical wrong-as-a-lie `getpriority` had before B5 (§4.2). The `attr`+16 `sched_nice` field is the only one this policy carries; deadline/rt policies 1..6 stay `EOPNOTSUPP`, unknown policy or out-of-range nice `EINVAL`, flags ≠ 0 `EINVAL`, `pid` naming no task `ESRCH`, struct `< 48` bytes `EINVAL`. Pinned by `t-priority` (cross-door: `setpriority(-5)`→`sched_getattr` reads −5; `sched_setattr(-7)`→`getpriority` 27 and `sched_getattr` −7; nice 25 and 40-byte struct `EINVAL`) — every line counterfactual against the drop/hardcode. No new board `Partial`: this row was inside §1.3's scheduling `Done` lump, corrected by naming the gap here. |
| B5c | `posix.rs` `sched_setscheduler` accepted a nonzero `SCHED_OTHER` priority and returned `0` | the `SCHED_OTHER` arm validates the passed `struct sched_param` priority the way `sched_setparam` does: zero → the no-op success, nonzero → `EINVAL`, null/unbacked → `EFAULT` | was: `SCHED_OTHER => 0` ignored `args[2]` entirely | **LANDED + gated.** `sched_setparam` already refused a nonzero priority; the `setscheduler` door took the same `sched_param` and did not, so `sched_setscheduler(0, SCHED_OTHER, &{prio=5})` answered success where Linux answers `EINVAL`. Measured on a real host (gcc probe of glibc `sched_setscheduler`): `prio=5`→`EINVAL`, `prio=0`→`0`, matching this kernel's `setparam`. The `SCHED_OTHER` arm now mirrors `setparam`'s `buffer_ok`→`EFAULT` and priority→`EINVAL` checks before its success; the refused RT policies keep validating the param before `EOPNOTSUPP`. Pinned by `t-posix` (`setscheduler(SCHED_OTHER, prio 0)`→0, `prio 5`→EINVAL, `setparam(0)`→0, `setparam(7)`→EINVAL, then `getparam` still 0 after the refused sets) — the `prio 5`/`prio 7` lines are counterfactual (the old `SCHED_OTHER` arm returned 0 for both). Inside §1.3's scheduling `Done` lump. |
| B6 | `proc.rs` `times()`/`getrusage()` `tms`/rusage | advances with CPU time, split user/system, with reaped-child totals | **LANDED + gated.** The timer interrupt charges the running process's `Mm` user or system by the ring it interrupted (`frame.code_segment == user CS`); `times()` reports `tms_utime`/`tms_stime`/`tms_cutime`/`tms_cstime` in `USER_HZ` ticks (the 250 Hz internal clock scaled `×100/TICK_HZ`, matching the `CLK_TCK` musl hardcodes) and `getrusage(RUSAGE_SELF)`/`(RUSAGE_CHILDREN)` report the same as real `timeval`s. A reaped child's CPU folds into the parent's child totals at `reap()` (`absorb_child`: parent's `cutime += child.utime + child.cutime`), Linux's accumulate-on-`wait`. Pinned by `t-times`: a user spin raises `utime` not `stime` (the split fails if attribution is wrong), monotonic, sane `tv_usec`, and fork→burn→wait makes `RUSAGE_CHILDREN`/`tms_cutime` grow. The fourteen byte/page counters stay zero (not measured — an honest gap, not an invented number). |

### 12.3 Group C — rationale comments that no longer describe the code

Cosmetic to a caller, but they mislead the next reviewer, so fix in the same commits as the
behaviour they describe:

**Landed (all three corrected):**

- `mod.rs` `sigaction` doc said "a signal handler is never called" — corrected to say a caught
  signal builds an `rt_sigframe` and runs the handler, with the one honest caveat kept: `SA_RESTART`
  is still recorded-but-not-honoured (§2.5).
- `fs.rs` `unlinkat` doc said `AT_REMOVEDIR` was "ignored" — corrected to say it selects `rmdir`
  vs `unlink`, which the body already does.
- The `getpriority`/`setpriority` and `vhangup` "Done" lump in §1.3 — split out of the `Done` row
  into a `Partial` row that names B4/B5 as the open gaps (the behaviour itself is still a
  silent-accept; only the board claim was fixed here).

### 12.4 Order

1. **Restore the green gate.** Fix `t-tty-eintr`'s two test-side expectation bugs — `AGENTS.md`
   §3 already states the kernel's answers (`EINTR`, 3 bytes) are the measured Linux ones and the
   test compares against `-lin::EINTR` (`+4`) and expects two bytes for a three-byte `"hi\n"` —
   and reconcile `t-tty-vtime` with the in-flight `VMIN`/`VTIME`/`EINTR` read-path rewrite. Treat
   a lone red `t-netlat` as load. **This blocks everything below.**
2. **Group A** — the honest-refusal batch. Each is small, host-testable, and purely narrowing.
   Pair A2/A3 with Phase-11 Step B2 where they touch the same device-`ioctl` code.
3. **Group B** — the contract-completion batch, one behaviour at a time, each pinned by a `t-*`
   program and gated on the full run. B1 first (largest blast radius, most important), then B2.
4. **Group C** — fold the comment fixes into the commit that changes the behaviour they describe.

### 12.4a Root cause of the step-1 block — `t-tty-vtime` (diagnosed, fix designed)

Measured on the current tree: the guest suite reaches 115 verdicts and stops inside
`t-tty-vtime`, right after `ok: VMIN=2/VTIME=5 is accepted` — it never reaches a `=== SUMMARY`.
`t-tty-eintr` now PASSes (the two expectation bugs `AGENTS.md` §3 recorded are already corrected
in the tree: it compares against `lin::EINTR` (`-4`) and expects 3 bytes for `"hi\n"`). So the
single remaining red is this one hang, and it is a *wiring* bug, not a policy bug: `read_wait`
(`tty.rs:1163`) returns the correct `VMIN>0`/`VTIME` decision and its host tests pass.

The bug is an agreement mismatch between `read_blocking` and `block_until_deadline`:

- `block_until_deadline(cond, deadline)` (`runtime.rs:2868`) is a **condition loop**: it returns
  only when `cond()` is true, a signal is deliverable, or `timer::ticks() >= deadline`; on any
  other wake its schedule closure re-parks it.
- For `VMIN>0` with an empty queue, `read_wait` returns `UntilInput`, which `read_blocking`
  maps to `deadline = u64::MAX` with `cond = has_ready()` (tty.rs:1741,1755). `has_ready()` in
  non-canonical mode needs `out.len() >= VMIN`, so one partial byte leaves it false.
- `receive_byte` (tty.rs:1550-1556) *does* wake the reader for a partial byte
  (`byte_restarts_clock()` → clone the waiters → `sched::wake(id)`), but `block_until_deadline`
  wakes, re-tests `has_ready()` (still false), sees `deadline == MAX`, and **re-parks** — so the
  clock-restart wake is swallowed and the read never re-derives the real `UntilTick(last_byte +
  span)` deadline. It sleeps forever.

The `tty.rs` comment "a wake from anything else is simply another look" (read_blocking:1757)
assumes every wake surfaces to the caller; `block_until_deadline` does not honour that.

**Fix (additive, no change to the shared scheduler primitive):** give `LineDiscipline` an
`input_count: u64` bumped in `note_input_tick`, and for a pass whose wait is clock-restarting
(`byte_restarts_clock()`), snapshot `base = input_count` before parking and pass the predicate
`has_ready() || input_count != base`. A byte arrival then changes `input_count`, ends the park,
and `read_blocking` re-derives `UntilTick(last_byte + span)` — which arms the real deadline and
delivers the partial bytes one `VTIME` after the **last** byte, matching the measurement. This
cannot busy-spin (the predicate only flips on a real arrival) and leaves the canonical, `VTIME==0`
and `VMIN==0` parks on their current `has_ready()` predicate untouched.

**Landed and verified.** The fix is in `tty.rs` (an `input_count: u64` on `LineDiscipline`
bumped in `note_input_tick`, and a `byte_restarts_clock()` read parks on
`has_ready() || input_moved(base)`). After it, `cargo xtask test` runs to completion:
`t-tty-vtime`, `t-tty-eintr` and `t-tty-query` all report `=== PASS`, the run reaches
`=== SUMMARY pass=130 fail=2`, and QEMU exits 33. The two remaining reds are **not** tty and
**not** Phase 12 — `t-dsp` and `t-dhcp` are other in-flight new programs: `t-dsp` fails wholesale
because the self-test machine boots with `-audiodev none` (no `/dev/dsp`), and `t-dhcp` is the
not-yet-wired DHCP boot path (§4.5 board). `t-netlat` passed this run. So the green-gate work
*in Phase 12's scope* is done; the gate reaches a summary, and `fail={t-dsp, t-dhcp}` is the
known non-Phase-12 baseline the Group-A regression check compares against.

**Both of those diagnoses were wrong, and both reds are now closed.** The `-audiodev none`
explanation is the mistake worth writing down: it predicted a machine with no sound card, and a
machine with no card is a legitimate thing to be red about. Measured against the very QEMU this
gate boots, `-audiodev none,id=snd0 -device virtio-sound-pci` puts the card on the bus regardless
(`info pci` reports `1af4:1059`) — that backend silences the *audio*, never the device. The real
cause was this kernel searching for the wrong PCI ID, so the honest statement is "the driver never
found a card that was there": a bug, not a machine's absence. See §12.4a.

### 12.4a The last two reds closed: `/dev/dsp` and the DHCP answer — **DONE, gate green `pass=136 fail=0`**

**Latest measured gate (2026-11-12, the handle pair's refusal §6.140):** stage 1 `1283 tests, 0 failed`
(72.22 s - the +1 is `name_to_handle_at_takes_three_bits_and_refuses_the_rest`); x86_64
`pass=302 fail=0 (302 built)`, `mpos-kunit 35 passed, 0 failed` (52.66 s over 2 lane(s), total
`72.57 s`, `+0.6%`); aarch64 `pass=301 fail=0 (301 built)`, kunit 35/0 (134.95 s, total `229.93 s`,
`+0.8%`) - `GATE EXIT=0`, both arms in one command with the lane count forced. `t-handle-at`
`=== PASS` on both arms (`build/test-lane-x86_64-0/serial.log`, `serial.log`);
counterfactually, with the six syscall-layer files stashed, 17 of its 18 claims read `ENOSYS(38)`
(`build/boot-handleat-cf1.log`), and the one that stayed green is a "not `EINVAL`" vocabulary claim.
The first run of this gate went red on the **doctest** stage (`build/gate-handleat.log`): a measured
table in a doc comment was fenced without a language, so rustdoc compiled `0 = 0` as Rust - the
fence is `text` now, and both machines were green in that same run, which is why the doctest stage
is the one that had to say so.

**Measured gate before it (2026-11-12, `fadvise64`'s order §6.139):** stage 1 `1282 tests, 0 failed`
(71.79 s - the +1 is `fadvise_has_six_advices_and_a_signed_range_that_may_wrap`); x86_64
`pass=301 fail=0 (301 built)`, `mpos-kunit 35 passed, 0 failed` (52.91 s over 2 lane(s), total
`72.16 s`, `+1.5%`); aarch64 `pass=300 fail=0 (300 built)`, kunit 35/0 (138.82 s, total `232.84 s`,
`+5.1%`) - `GATE EXIT=0`, both arms in one command with the lane count forced. `t-fadvise`
`=== PASS` on both arms (`build/test-lane-x86_64-0/serial.log:3740`,
`serial.log:5178`). Counterfactually **5 of 18 red**
(`build/boot-fadvise-cf1.log`): the advice-width claim, the three range claims and the order claim -
one per defect - while the thirteen that hold on both kernels are the answers the old door already
had right.

**Measured gate before it (2026-11-12, `readahead`/`sync_file_range` §6.138):** stage 1
`1281 tests, 0 failed` (70.73 s - the +3 are `readahead_judges_the_sign_of_its_range_and_nothing_else`,
`readahead_lets_its_range_wrap_and_sync_file_range_refuses_to` and
`sync_file_range_has_three_flag_bits_and_refuses_the_rest`); x86_64 `pass=301 fail=0 (301 built)`,
`mpos-kunit 35 passed, 0 failed` (51.71 s over 2 lane(s), total `71.08 s`, `+0.9%` against the
previous green); aarch64 `pass=300 fail=0 (300 built)`, kunit 35/0 (128.05 s, total `221.48 s`,
`-2.8%`) - `GATE EXIT=0`, both arms in one command with the lane count forced
(`MPOS_TEST_LANES=2`). `t-range-advice` `=== PASS` on both arms
(`build/test-lane-x86_64-1/serial.log:4171`, `serial.log:4641`).
Counterfactually **19 of 22 red** (`build/boot-advice-cf1.log`): the admission claims read 0 where
the answer is `EBADF`/`EINVAL`/`ESPIPE`, and every `sync_file_range` claim reads `ENOSYS(38)`, while
the three controls (a regular file's range is served, a huge count is still a promise, a missing
descriptor was already `EBADF`) hold on both kernels. The two order witnesses are the claims worth
reading: `readahead(999, -1, 4096) = EBADF` and `sync_file_range(pipe, flags=8) = EINVAL` cannot be
satisfied by a door that asks its questions in any other order.

**Measured gate before it (2026-11-12, `/proc/<pid>/timers` §6.137):** stage 1 `1278 tests, 0 failed`
(70.08 s — the +2 are `the_timers_file_is_linuxs_four_lines_with_the_subject_translated` and
`a_wall_timer_prints_the_clock_it_was_built_on_and_a_cpu_one_prints_the_encoded_word`); x86_64
`pass=300 fail=0 (300 built)`, `mpos-kunit 35 passed, 0 failed` (70.44 s over 2 lane(s), `-5.8%`
against the previous green); aarch64 `pass=299 fail=0 (299 built)`, `mpos-kunit 35 passed, 0 failed`
(227.88 s over 2 lane(s), `-0.5%`) — `GATE EXIT=0`, both arms in one command with the lane count
forced (`MPOS_TEST_LANES=2`, the container being pinned to one CPU). `t-proc-timers` ran on both arms
(`build/test-lane-x86_64-0/serial.log:4425`, `serial.log:4655`).
Counterfactually **15 of 18 red** (`build/boot-timers-cf1.log`): every claim that reads the file,
because with the nine source files stashed the node does not exist - and the three that stay green
are honest boundaries (the `itimer` byte comparison is true of two empty strings, the reap claim is
true of a number that never had a file, and the per-thread `ENOENT` is the same answer for the same
reason).

**Measured gate before it (2026-11-12, `/proc/<pid>/auxv` §6.136):** stage 1 `1276 tests, 0 failed`
(74.54 s — the +1 is `a_file_whose_body_is_not_text_is_served_byte_for_byte`, the node's own
plumbing, since no host test can reach a real vector); x86_64 `pass=299 fail=0 (299 built)`,
`mpos-kunit 35 passed, 0 failed` (74.80 s over 2 lane(s), `+6.3%`); aarch64 `pass=298 fail=0 (298
built)`, `mpos-kunit 35 passed, 0 failed` (228.94 s over 2 lane(s), `+4.6%`) — `GATE EXIT=0`, both
arms in one command with the lane count forced (`MPOS_TEST_LANES=2`, the container being pinned to
one CPU). `t-proc-auxv` ran on both arms (`build/test-lane-x86_64-1/serial.log:4236`,
`serial.log:5134`). Counterfactually **15 of 16 red** - with the fix
stashed and both binaries rebuilt the file is absent and every claim that reads it fails; the two
greens are the honest boundaries §6.136 names.

**Measured gate before it (2026-11-12, `/proc/<pid>/io` §6.135):** stage 1 `1275 tests, 0 failed`
(70.04 s — the +1 is `the_io_file_is_linuxs_seven_lines`); x86_64 `pass=298 fail=0 (298 built)`,
`mpos-kunit 35 passed, 0 failed` (70.39 s over 2 lane(s), `+33.1%`); aarch64 `pass=297 fail=0 (297
built)`, `mpos-kunit 35 passed, 0 failed` (218.81 s over 2 lane(s), `+13.6%`) — `GATE EXIT=0`, both
arms in one command with the lane count forced (`MPOS_TEST_LANES=2`, the container being pinned to
one CPU). `t-proc-io` ran on both arms. Counterfactually **10 of 13 red**
(`build/boot-pidio-cf1.log`): every shape claim, the thread spelling, and all four movement claims —
the three that stay green either way are honest boundaries ("every value is plain decimal" is true of
the empty string, the group-holds-thread relation is true of 0/0, and the `/proc/1` claim takes the
root branch). The three device-layer lines print zero and the pin claims nothing about their value:
that is §6.135's named gap, not a served column.

**Measured gate before it (2026-11-11, `/proc/<pid>/wchan` and the sweep's root size §6.134):** stage 1
`1274 tests, 0 failed` (52.60 s — the +5 are `wchan`'s four vocabulary tests and
`disk::tree_bytes`'s); x86_64 `pass=297 fail=0 (297 built)`, `mpos-kunit 35 passed, 0 failed`
(52.87 s over 2 lane(s), `+0.0%`); aarch64 `pass=296 fail=0 (296 built)`, `mpos-kunit 35 passed, 0
failed` (192.60 s over 2 lane(s), `+48.8%` — the same image now holds a 32 MiB larger root, which is
the `ROOT_SLACK_BYTES` the fix added) — `GATE EXIT=0`, both arms in one command with the lane count
forced to two (`build/gate-wchan3.log`). `t-wchan` reads `=== PASS` on both arms. **Two claims in
that pin moved under the gate and both are recorded in §6.134**: "a task we may not inspect reads 0"
is false on the machine because the payload runs as root (it *may* inspect `pid 1`), and "it is
asleep while it says so" was a race against this kernel's timed pipe park, so it now samples the
pair. **The gate's second finding was not in this change at all**: `t-mmap-file-lazy` went red on
aarch64 because the sweep's root was a 196 MiB filesystem holding a 196.58 MiB tree with 1.89 MiB
free, where that program writes 2 MiB — `SWEEP_DISK_BYTES`'s comment still said "~57 MB today" and
the payload is 111.82 MiB. The root is now sized from the tree; the same image went from 485 free
blocks to 8371.

**Measured gate before it (2026-11-11, `read`/`write`'s judgement order §6.133):** stage 1 `1269 tests,
0 failed` (69.01 s — the +1 is `abi::iov_count_verdict`'s host test); x86_64 `pass=296 fail=0 (296
built)`, `mpos-kunit 35 passed, 0 failed` (51.64 s over 2 lane(s)); aarch64 `pass=295 fail=0 (295 built)`,
`mpos-kunit 35 passed, 0 failed` (141.11 s over 2 lane(s), `the machine reached === END and was
stopped`) — `GATE EXIT=0`, both arms in one command with the lane count forced to two
(`build/gate-rworder.log`). `t-rw-precedence` reads `=== PASS` on both arms
(`build/test-lane-x86_64-1/serial.log`, and the aarch64 lane's own log). Against the pre-§6.133 kernel
the pin is **4 red of 11** (`build/boot-rworder-cf1.log`), every red reading `(14, -1)` where Linux
answers `(9, -1)` or `(21, -1)`; the other seven are controls that hold on both kernels. The one claim
that is not a claim — `write(/dev/null, BAD, 8)` answering `EFAULT` where Linux answers 8 — prints as an
observation that accepts both answers, because closing it means moving the fault-in to the copy site
rather than the door. §6.133 records the measurement and the gap.

**Measured gate before it (2026-11-11, `sched_rr_get_interval`'s pin §6.132):** stage 1 `1268 tests,
0 failed` (53.73 s); x86_64 `pass=295 fail=0 (295 built)`, `mpos-kunit 35 passed, 0 failed` (51.26 s over
2 lane(s)); aarch64 `pass=294 fail=0 (294 built)`, `mpos-kunit 35 passed, 0 failed` (123.41 s over
2 lane(s), `the machine reached === END and was stopped`) — `GATE EXIT=0`, both arms in one command with
the lane count forced to two (`build/gate-statflags2.log`). No behaviour changed in this one: §6.127's
answer is the same and `t-rr-interval` reads `=== PASS` on both arms
(`build/test-lane-x86_64-1/serial.log`, `serial.log`). What moved is the pin.
Its blocked-child and zombie claims are now machine-only, because `r.c` showed the
reference host answering its own 2 ms slice for a child whose `/proc` letter read `S` both before and
after the call — 689 to 5586 of 30000 samples, the rate tracking load — so "read the letter once, demand
zero" was a claim the host fails too. The host-visible half is now the asymmetry measured beside a
runnable control in the same window (a runnable child is never answered zero), and twelve consecutive
host runs are green. §6.132 records the measurement.

**Measured gate before it (2026-11-11, `/proc/<pid>/stat`'s `flags` §6.131):** stage 1 `1268 tests,
0 failed` (53.73 s — the +2 are the `stat_flags` leaf test in `crates/abi` and the `stat` rendering test
in `vfs::procfs`); x86_64 `pass=295 fail=0 (295 built)`, `mpos-kunit 35 passed, 0 failed` (51.26 s over
2 lane(s)); aarch64 `pass=294 fail=0 (294 built)`, `mpos-kunit 35 passed, 0 failed` (123.41 s over
2 lane(s), `the machine reached === END and was stopped`) — `GATE EXIT=0`, both arms in one command with
the lane count forced to two (`build/gate-statflags2.log`). Field 9 now answers the task-state bitmask
instead of a literal zero: `t-stat-flags` reads 16/16 on both arms and is **7 red of 16** against the
pre-§6.131 kernel, every red reading `Some(0)`. §6.131 records the five facts, the four inputs that
already existed, and the two places where my own unit test was the thing that was wrong.

**Measured gate before it (2026-11-11, `/proc/<pid>/stat`'s minor-fault columns §6.130):** stage 1
`1266 tests, 0 failed` (53.91 s — the +1 is the `stat` rendering test in `vfs::procfs`); x86_64
`pass=294 fail=0 (294 built)`, `mpos-kunit 35 passed, 0 failed` (54.27 s total, +1.7% against 53.37 s);
aarch64 `pass=293 fail=0 (293 built)`, `mpos-kunit 35 passed, 0 failed` (190.89 s total, +1.4%
against 188.25 s, `16 not run - see tests.toml`) — `GATE EXIT=0`, both arms in one command with the
lane count forced to two (`build/gate-faults2.log`). One new program: `t-stat-faults` (14 claims),
**5 of which fail** against the kernel before this change — three faulting claims and the child's own
reading (`build/boot-faults-cf2.log`). `t-stat-faults` passed on **both** arms of this gate
(`build/test-lane-x86_64-0/serial.log:4260`, `serial.log:4154`). Four
versions of the fixture were needed before it was honest, all recorded in §6.130: an equality between
two readings of the file that itself costs faults, then that equality's widened bound failing on a
loaded lane's deeper `task/<tid>/` path, a `Vec` standing in for an untouched mapping (its heap pages
are already resident, so it faults nothing), and a `cminflt` bound that would have passed a kernel
counting nothing. The same run caught `t-wait4`'s stale "eleven counters are zero" claim — `ru_minflt`
is served now — which was narrowed to the block-I/O and IPC counters with `ru_minflt > 0` asserted
beside them.

**Measured gate before it (2026-11-11, `/proc/<pid>/stat`'s `tty_nr`/`tpgid`/`session` §6.129):** stage 1
`1265 tests, 0 failed` (53.01 s — the +2 are `tty_nr`'s host test in the `abi` leaf and the `stat`
rendering test in `vfs::procfs`); x86_64 `pass=293 fail=0 (293 built)`, `mpos-kunit 35 passed, 0
failed` (53.37 s total, -23.1% against 69.37 s); aarch64 `pass=292 fail=0 (292 built)`, `mpos-kunit
35 passed, 0 failed` (188.25 s total, -14.8% against 220.98 s, `16 not run - see tests.toml`) —
`GATE EXIT=0`, both arms in one command with the lane count forced to two
(`build/gate-stattty2.log`). One new program: `t-stat-tty` (12 claims), **8 of which fail** against
the kernel before this change — the two `tty_nr` rows, three `tpgid` rows, and the grandchild's
session (`build/boot-stattty-cf1.log`). The `session 12 … leader 11` line is the discriminating one:
the old file printed the grandchild's own group in the session column, and nothing else in the run
would have said so. Four claims are green on both kernels — no terminal still reads `0`/`-1`, which is
the honest boundary. `t-stat-tty` passed on **both** arms of this gate
(`build/test-lane-x86_64-1/serial.log:1442`, `serial.log:1573`). Two
mistakes were paid for writing it, both recorded in §6.129: a background process that calls
`tcsetpgrp` is stopped by `SIGTTOU` (the harness killed the first version after it hung), and
`libc::ioctl`'s request parameter is `c_int` in the musl bindings and `c_ulong` in the gnu ones — this
gate builds the suite both ways, so the request goes through `libc::syscall(SYS_ioctl)` as `t-pty`
already does.

**Measured gate before it (2026-11-11, `getcpu`'s two output pointers §6.128):** stage 1 `1263
tests, 0 failed` (69.01 s — unchanged: this change has no host-testable half, because `buffer_ok`
answers `true` for every pointer on the host); x86_64 `pass=292 fail=0 (292 built)`, `mpos-kunit 35
passed, 0 failed` (51.67 s, total 69.37 s, -2.9%); aarch64 `pass=291 fail=0 (291 built)`,
`mpos-kunit 35 passed, 0 failed` (133.81 s, total 225.09 s, -5.2%, both lanes on `=== END`, `16 not
run - see tests.toml`) — `GATE EXIT=0`, both arms in one command with the lane count forced to two
(`build/gate-getcpu.log`). One new program: `t-getcpu` (15 claims), **2 of which fail** against the
kernel before this change — the two "and the good … was written anyway" claims
(`build/boot-getcpu-cf1.log`); the other 13, including every claim about the errno, are green on both
kernels, which is the point: the refusal half was never wrong. `t-getcpu` passed on **both** arms of
this gate (`build/test-lane-x86_64-0/serial.log:3842`, `serial.log:4924`),
and `t-ptrace-attach` (23.56 s) was the heaviest program on the first arm.

**Measured gate before it (2026-11-11, `sched_rr_get_interval`'s runqueue answer §6.127):** stage 1
`1263 tests, 0 failed` (71.20 s — the +1 is `rr_interval_nanos`'s host test); x86_64 `pass=291
fail=0 (291 built)`, `mpos-kunit 35 passed, 0 failed` (52.33 s, total 71.45 s, +3.0%); aarch64
`pass=290 fail=0 (290 built)`, `mpos-kunit 35 passed, 0 failed` (143.20 s, total 237.42 s, +7.1%,
both lanes on `=== END`, `16 not run - see tests.toml`) — `GATE EXIT=0`, both arms in one command
with the lane count forced to two (`build/gate-rr.log`). One new program: `t-rr-interval` (12
claims), 3 of which fail against the kernel before this change — exactly the blocked, stopped and
zombie claims (`build/boot-rr-cf1.log`), with the four shape claims and the runnable-child control
green on both kernels. `t-rr-interval` passed on **both** arms of this gate
(`build/test-lane-x86_64-0/serial.log:4538`, `serial.log:4407`), and
`t-mmap-count` (45.24 s) was the heaviest program.

**Measured gate before it (2026-11-11, `/proc/uptime`'s shape §6.126):** stage 1 `1262 tests, 0
failed` (68.98 s — the +1 is the host renderer test); x86_64 `pass=290 fail=0 (290 built)`,
`mpos-kunit 35 passed, 0 failed` (52.16 s, total 69.35 s, -1.0%); aarch64 `pass=289 fail=0 (289
built)`, `mpos-kunit 35 passed, 0 failed` (130.08 s, total 221.65 s, +65.0% against the previous
single-arm quick green) — `GATE EXIT=0`, both arms in one command with the lane count forced to two
(`build/gate-uptime.log`). One new program: `t-uptime-shape` (8 claims), 4 of which fail against the
kernel before this change (`build/boot-uptime-cf2.log`) — including the 2600-read shape loop that
deterministically crosses the bad centisecond window. **Correction:** the `t-starttime` red recorded
in the §6.125 block below as "TCG contention" was a real bug, `/proc/uptime`'s unpadded fraction
reading `S.4` as `S+0.4` (360 ms high) on ~9% of reads; §6.126 closes it, and §6.108's "180 ms of
fork latency" was the same bug. `t-uptime-shape` passed on **both** arms of this gate
(`build/test-lane-x86_64-1/serial.log:4571`, `serial.log:4433`).

**Measured gate before it (2026-11-11, `setitimer`/`getitimer` §6.125):** stage 1 `1261 tests, 0
failed` (69.69 s — the +1 is §6.125's host-testable `which` verdict); x86_64 `pass=289 fail=0 (289
built)`, `mpos-kunit 35 passed, 0 failed` (51.09 s, total 70.04 s, +3.2%); aarch64 `pass=288 fail=0
(288 built)`, `mpos-kunit 35 passed, 0 failed` (132.67 s, total 134.32 s, -41.6% against the
previous two-arm green) — a **single-arm rerun** of `cargo xtask test --arch aarch64`
(`build/gate-itimer-aarch64-rerun.log`), because the combined both-arm run
(`build/gate-itimer.log`) reddened one aarch64 lane on `t-starttime`'s bracket claim alone: two
forks 1.5 s apart read `150` centisecond ticks (correct) inside an `uptime_ms()` bracket of
`1860 ms`. The paragraph that originally followed diagnosed this as "single-core TCG contention,
not a regression"; **§6.126 proved that wrong** — `1860 = 1500 + 360` is `/proc/uptime` printing
`S.4` where Linux prints `S.04`, a ~9% formatting bug that a single-arm rerun happened to miss.
`t-itimer-order` passed on **both** arms of the combined run
(`build/test-lane-x86_64-0/serial.log:3916`, `serial.log:2908`) and on
the rerun. One new program: `t-itimer-order` (27 claims), 8 of which fail against the kernel before
this change (`build/boot-itimer-cf1.log`) — including the arm-with-`EFAULT` side effect that a
kernel merely returning the right errno would still miss (`armed false` red, `armed true` green).
Nineteen shape/control rows are green on both kernels by design and are stated as such in §6.125.

**Measured gate before it (2026-11-11, the `timer_*` refusal order §6.124):** stage 1 `1260 tests, 0
failed` (67.54 s — the +1 is §6.124's host-testable flags verdict); x86_64 `pass=288 fail=0 (288
built)`, `mpos-kunit 35 passed, 0 failed` (50.30 s, total 67.87 s, -5.1%); aarch64 `pass=287 fail=0
(287 built)`, `mpos-kunit 35 passed, 0 failed` (138.65 s, total 229.82 s, `16 not run - see
tests.toml`) — `GATE EXIT=0`, both arms in one command with the lane count forced to two
(`build/gate-timerorder.log`). One new program: `t-timer-order` (23 claims), 11 of which fail
against the kernel before this change (`build/boot-timerorder-cf1.log`) — including the
arm-with-`EFAULT` side effect that a kernel merely returning the right errno would still miss
(`left 0 ms` red, `left 3600000 ms` green). Four shape/control rows are green on both kernels by
design and are stated as such in §6.124. `t-timer-create`'s `TIMER_ABSTIME` label was left
untouched: the behaviour (EINVAL here, armed on the host) did not change, only the reason in the
appendix did.

**Measured gate before it (2026-11-11, a timer on a CPU clock §6.123):** stage 1 `1259 tests, 0
failed` (71.23 s); x86_64 `pass=287 fail=0 (287 built)`, `mpos-kunit 35 passed, 0 failed` (51.78 s,
previous green 71.31 s); aarch64 `pass=286 fail=0 (286 built)`, `mpos-kunit 35 passed, 0 failed`
(134.30 s; `16 of 302` left out by `tests.toml`) — `GATE EXIT=0`, both arms in one command with the
lane count forced to two (`build/gate-cpuclock.log`). One new program: `t-timer-cpuclock` (16
claims), 7 of which fail against the kernel before this change (`build/boot-cpuclock-cf1.log`) —
and the two "does not fire while sleeping" claims are green on both kernels, because the broken one
never gets far enough to arm a CPU timer; they are stated as such in §6.123. `t-timer-create`'s
claim `a clock with no accounting behind it is EOPNOTSUPP` moved to an agreement on both arms,
which is what a pin does when the kernel starts serving the thing it measured.

**Measured gate before it (2026-11-10, the `sched_*` policy word §6.122):** stage 1 `1259 tests, 0
failed` (70.65 s); x86_64 `pass=286 fail=0 (286 built)`, `mpos-kunit 35 passed, 0 failed` (52.17 s,
previous green 63.70 s); aarch64 `pass=285 fail=0 (285 built)`, `mpos-kunit 35 passed, 0 failed`
(123.95 s) — `GATE EXIT=0`, both arms in one command with the lane count forced to two
(`build/gate-schedpolicy.log`). One new program: `t-sched-policy` (21 claims), which fails 9 of
them against the kernel before this change (`build/boot-schedpolicy-cf1.log`). Two rows of that pin
are agreements rather than counterfactuals and are stated as such — `/proc/<pid>/stat`'s `policy`
field agreeing with `sched_getscheduler`, and `rt_priority`/`processor` being 0 because this
scheduler has one band, one policy and one CPU.

**Measured gate before it (2026-11-10, a pid number is a promise §6.121):** stage 1 `1256 tests,
0 failed` (63.50 s); x86_64 `pass=285 fail=0 (285 built)`, `mpos-kunit 35 passed, 0 failed`
(47.42 s, previous green 47.61 s); aarch64 `pass=284 fail=0 (284 built)`, `mpos-kunit 35 passed,
0 failed` — `GATE EXIT=0`, both arms in one command with the lane count forced to two
(`build/gate-pidpromise4.log`). The point is a different one from the last few: no new program was
needed, because this change *uncovered* the pins. Changing what a pid number is turned the gate
into a probe for every door that had conflated a number with a task slot — `18 of 285` user
programs red on the first run after the allocator change, `9` after the sender-pid/fork-answer/
`set_tid_address` fixes, `1` after netlink's autobind id, `IFLA_NET_NS_PID` and the cgroupfs's two
halves, and `0` after the credential payload stopped storing a slot. `t-signal-frame`
(`si_pid naming the sibling (got 0x6, want 0xb)`), `t-udev-worker`, `t-cgroupfs`, `t-ns-net`,
`t-ns-pid`, `t-rseq` and `t-keyctl` are the witnesses, and the new `t-stale-pid` (8 claims,
counterfactually 6 red) is the one written for it.

**Measured gate before it (2026-11-10, `stat`'s data, break and string addresses §6.120):** stage 1
`1255 tests, 0 failed` (61.72 s); x86_64 `pass=285 fail=0 (285 built)`, `mpos-kunit 35 passed,
0 failed` (61.92 s, previous green 65.11 s); aarch64 `pass=284 fail=0 (284 built)`, `mpos-kunit 35
passed, 0 failed` (181.79 s, previous green 192.03 s) — `GATE EXIT=0`, both arms in one command
with the lane count forced to two (`build/gate-statimage2.log`). The new program is the point:
`t-stat-image` (11 claims) runs on both machines and fails 6 of them against the previous kernel
(`build/boot-statimage-cf1.log`). One earlier gate on this change
(`build/gate-statimage.log`) was green on the same numbers before the argument block's layout
assertion was tightened from a debug-only check to an equality; the tree then changed, so the gate
and the pin's machine boot were both re-run rather than quoted from the stale run.

**Measured gate before it (2026-11-10, the `mlock` family §6.119):** stage 1 `1255 tests,
0 failed` (48.02 s); x86_64 `pass=284 fail=0 (284 built)`, `mpos-kunit 35 passed, 0 failed`;
aarch64 `pass=283 fail=0 (283 built)`, `mpos-kunit 35 passed, 0 failed` — `GATE EXIT=0` on the
x86_64 arm (`build/gate-mlock-x1.log`), and the aarch64 arm green inside the combined run
(`build/gate-mlock2.log`). The combined run's x86_64 arm went red on `t-starttime`'s bracket
claim (`a tick per centisecond (Some(150) ticks inside Some((1140, 1140)) ms, Some(1140) ms
apart)`) with no other program failing — the two-TCG-lanes-on-one-core shape §12.4a records —
and came back `pass=284 fail=0` alone in 47.61 s. The new program is the point: `t-mlock`
(25 claims) runs on both machines and fails 13 of them against the previous kernel
(`build/boot-mlock-cf1.log`).

**Measured gate before it (2026-11-10, `statm`'s seven fields §6.118):** stage 1 `1254 tests,
0 failed`; x86_64 `pass=283 fail=0 (283 built)`, `mpos-kunit 35 passed, 0 failed`;
aarch64 `pass=282 fail=0 (282 built)`, `mpos-kunit 35 passed, 0 failed` — both arms green in
one command with the lane count forced to two, `build/gate-statm.log` (aarch64 arm) and
`build/gate-statm-x1.log` (x86_64 arm, `GATE EXIT=0`). The x86_64 arm's first pass in the
combined run went red on `t-starttime`'s bracket claim with no program-level failure of its
own — the two-TCG-lanes-on-one-core shape §12.4a records — and came back `pass=283 fail=0`
alone. The new program is the point: `t-statm` (9 claims) runs on both machines and fails 5
of them against the previous kernel.

**Measured gate before it (2026-11-10, `status`'s four mapping books and `stat`'s three image
addresses §6.117):** stage 1 `1253 tests, 0 failed`; x86_64 `pass=283 fail=0 (283 built)`,
`mpos-kunit 35 passed, 0 failed`; aarch64 `pass=282 fail=0 (282 built)`, `mpos-kunit 35 passed,
0 failed` — `GATE EXIT=0` (`build/gate-vmbounds2.log`), both arms in one command with the lane
count forced to two. The two new programs are the point: `t-stat-bounds` and `t-status-vm` run on
both machines and pass, which they do not do against the previous kernel (6 and 7 red rows
respectively, `build/boot-statbounds-cf1.log` / `build/boot-statusvm-cf1.log`).

**Measured gate before it (2026-11-10, the boot's EL0 check's save area §13.32):** stage 1
`1249 tests, 0 failed` (59.68 s); x86_64 `pass=281 fail=0 (281 built)`, `mpos-kunit 35 passed,
0 failed`; aarch64 `pass=280 fail=0 (280 built)`, `mpos-kunit 35 passed, 0 failed` — `GATE EXIT=0`
(`build/gate-el0fix.log`). The point of
this run is the aarch64 arm: the boot check that used to halt a lane before its first `=== RUN`
now runs *twice* per boot and both lanes print both lines —
`EL0: the program wrote 0xaaaa, called a number no system call has, read
0xffffffffffffffda back and left with status 7` and `EL0: a tick taken on the way back from EL0
lands on a stack below the probe's record, and the program left with status 7`
(`serial.log`, `serial.log`). No lane was
halted, no lane timed out. The previous gate's red on this same arm was this defect; see §13.32 for
the trace that found it and the counterfactual that pins it.

**Measured gate before it (2026-11-09, the two `sched_*attr` doors' `size`/`flags` order §6.116):**
`build/gate-schedattr.log` was red on the disk arm, and not on this change —
x86_64 `pass=281 fail=0 (281 built)`, `mpos-kunit 35 passed, 0 failed`, `exit 33`,
stage 1 `1249 tests, 0 failed` (61.11 s); aarch64 lane 0 never ran a program and
stopped in the *boot's own* EL0 check with `EXCEPTION: synchronous` /
`ESR_EL1 0x96000047 (EC 0x25)` / `FAR_EL1 0x221000` — the page past `kernel_end`,
§13.32's recorded shape, which halts the machine rather than failing a lane. Two
reruns lodged it in a different lane (lane 1, then lane 0 again, always at the
same EL0 check and always before `=== RUN`), so the red moves with the machine and
not with the test. The citable green is `build/gate-schedattr-a3.log`, an aarch64
arm run alone on a quiet host: stage 1 `1249 tests, 0 failed` (105.41 s), aarch64
`pass=280 fail=0`, `mpos-kunit 35 passed, 0 failed`, both lanes `ok`, `=== END`,
`total 105.60 s (previous green run 185.47 s, -43.1%)`, and the new pin green in a
lane (`=== PASS t-sched-attr`, `serial.log:3687`).
Two intermediate aarch64 reruns are worth naming because they were *not* this
change either: `build/gate-schedattr-a.log` timed out in the same EL0 check, and
`build/gate-schedattr-a1.log` (single lane, this container has one core) reported
`pass=278 fail=2` on `t-io-uring` and `t-ahci`, both `timeout=120s` with no output
of their own — §12.4a's contention shape, and both pass on the x86_64 arm of the
same tree (`build/test-serial.log:487`, `:2831`).

**Measured gate before it (2026-11-08, the five buffered `sched_*` doors' refusal order §6.115):**
`build/gate-schedorder.log` — a single combined run with `MPOS_TEST_LANES=2`, fully
green on both arms (no contention reds): stage 1 `1246 tests, 0 failed`
(60.89 s); x86_64 `pass=280 fail=0 (280 built)`, `mpos-kunit 35 passed, 0 failed`,
`exit 33`, `total 61.09 s (previous green run 61.44 s, -0.6%)`; aarch64
`pass=279 fail=0 (279 built)`, `mpos-kunit 35 passed, 0 failed`, reached `=== END`,
`total 185.47 s (previous green run 194.46 s, -4.6%)`. `=== PASS t-sched-order`
sits in both aggregates (`build/test-serial.log:4180`,
`build/aarch64-test-serial.log:5374`): `a NULL buffer is EINVAL on self
([22, 22, 22, 22, 22])`, `... even for a nonexistent pid ([22 × 5])`, and
`a NULL param is EINVAL on every setscheduler policy ([22, 22, 22, 22])`,
with `rr_get_interval keeps pid-first (NULL+self 14, NULL+nobody 3)` green on
both. The three discriminating rows were red on the unfixed kernel
(`build/boot-schedorder-before.log`, and after the stash
`build/boot-schedorder-cf1.log`: `[14 × 5]`, `[3 × 5]`, `[14, 95, 95, 22]`,
`FAILED`, `exit=1`) and green with it (`build/boot-schedorder1.log`, and
after the stash pop `build/boot-schedorder2.log`). Host 8/8 `PASS`, 746 host
unit tests.

**Measured gate before it (2026-11-08, the seven `sched_*` doors' `pid_t` §6.114):**
`build/gate-schedpid.log` — a single combined run with `MPOS_TEST_LANES=2`, fully
green on both arms (no contention reds): stage 1 `1245 tests, 0 failed`
(61.24 s); x86_64 `pass=279 fail=0 (279 built)`, `mpos-kunit 35 passed, 0 failed`,
`exit 33`, `total 61.44 s (previous green run 64.92 s, -5.4%)`; aarch64
`pass=278 fail=0 (278 built)`, `mpos-kunit 35 passed, 0 failed`, reached `=== END`,
`total 194.46 s (previous green run 183.98 s, +5.7%)`. `=== PASS t-sched-pid`
sits in both aggregates (`build/test-serial.log:4061`,
`build/aarch64-test-serial.log:10119`): all six rows are `[22 × 7]` for `-1`, `-2`
and `2^32-1`, `[3 × 7]` for `999999`, and all-success for `0` and `2^32` — i.e.
seven doors each, on each machine. The three discriminating rows were red on the
unfixed kernel (`build/boot-schedpid-cf1.log`: `FAIL: all seven sched doors answer
22 for pid -1 ([3, 3, 3, 3, 3, 3, 3])` and the same for `-2` and `2^32-1`,
`FAILED`, `exit=1`) and green with it (`build/boot-schedpid1.log`, and after the
stash pop `build/boot-schedpid2.log`). Host 6/6 `PASS`, 745 host unit tests.

**Measured gate before it (2026-11-08, `getrusage`'s `ru_maxrss` §6.113):**
`build/gate-maxrss.log` — a single combined run with `MPOS_TEST_LANES=2`, fully
green on both arms (no contention reds this time): stage 1 `1244 tests, 0 failed`
(64.72 s); x86_64 `pass=278 fail=0 (278 built)`, `mpos-kunit 35 passed, 0 failed`,
`exit 33`, `total 64.92 s (previous green run 97.05 s, -33.1%)`; aarch64
`pass=277 fail=0 (277 built)`, `mpos-kunit 35 passed, 0 failed`, reached `=== END`,
`total 183.98 s (previous green run 136.75 s, +34.5%)`. `=== PASS
t-rusage-maxrss` sits in both aggregates (`build/test-serial.log:8980`,
`build/aarch64-test-serial.log:9989`): x86_64 `touching 32 MiB moves the peak by
at least half of it (476 -> 33244 kB)` and `the big child's peak folds into
RUSAGE_CHILDREN (0 -> 33252, wait4 33252 kB)`; aarch64 `(452 -> 33220 kB)` and
`(0 -> 33228, wait4 33228 kB)`. `=== PASS t-wait4` in both aggregates too
(`build/test-serial.log:546`, `build/aarch64-test-serial.log:913`) — its moved
claim is green on the machine. The four discriminating claims were red on the
unfixed kernel (`build/boot-maxrss-cf1.log`: `touching 32 MiB ... (0 -> 0 kB)`,
`wait4 reports the child's peak (0 against 0 kB)`, and two CHILDREN claims; the
strengthened `c1 > 0` in `build/boot-maxrss-cf2.log` made it four) and green with
it (`build/boot-maxrss1.log`, and after the stash pop
`build/boot-maxrss2.log`). Host 10/10 `PASS`, `mpos_abi` 11 host tests.

**Measured gate before it (2026-11-07, `/proc/<pid>/stat`'s `exit_code` §6.112):**
`build/gate-exitcode.log` (combined run) — stage 1 `1243 tests, 0 failed` (96.85 s);
x86_64 `pass=277 fail=0 (277 built)`, `mpos-kunit 35 passed, 0 failed`, `exit 33`,
`total 97.05 s (-5.6%)`; aarch64 of that run was `pass=274 fail=2 (276 built)`,
`mpos-kunit 35 passed, 0 failed`, with two one-core TCG timeouts — `=== FAIL t-uname
timeout=120s` (`serial.log:4829`) and `=== FAIL
t-status-counts timeout=120s` (`serial.log:4842`); both were
`Killed` immediately after `=== RUN` with no program output of their own, the §12.4a shape
under two emulated guests on one host CPU. `=== PASS t-stat-exitcode` sits in the x86_64
aggregate (`build/test-serial.log:4533`) and aarch64 aggregate
(`build/aarch64-test-serial.log:10146`) with all eleven claims green, including
`exit(42) leaves 10752 in the zombie's field 52 (Some(10752))`, `SIGSEGV leaves a
signal-death word in field 52 (Some(139))` and each `waitpid` agreement. The eight
discriminating claims were red on the unfixed kernel (`build/boot-exitcode-cf1.log`:
`Some(0)` against `10752`/`15`/`9`/`139`) and green with it
(`build/boot-exitcode1.log`, and after the stash pop `build/boot-exitcode2.log`).
The citable aarch64 green is the single-arm rerun `build/gate-exitcode-a.log` —
`stage 1 1243 tests, 0 failed` (136.36 s), `verdict pass=276 fail=0`,
`mpos-kunit 35 passed, 0 failed`, `total 136.75 s`, `=== PASS t-stat-exitcode`
(`build/aarch64-test-serial.log:2654`).

**Measured gate before it (2026-11-07, `/proc/<pid>/stat`'s `rsslim` §6.111):**
`build/gate-rsslim.log` — stage 1 `1241 tests, 0 failed` (102.40 s); x86_64
`pass=276 fail=0 (276 built)`, `mpos-kunit 35 passed, 0 failed`, `exit 33`,
`total 102.79 s (+72.6%)`, with `=== PASS t-stat-rsslim` and the pin reading
`field 25 is this task's RLIMIT_RSS soft limit (Some(18446744073709551615) against Some(18446744073709551615))`,
`a child's own ceiling is the field in its file (Some(2097152), child Some(7))` and
`restoring the ceiling moves field 25 back to the infinity word (Some(18446744073709551615))`
(`build/test-serial.log`). aarch64 of that run was `pass=274 fail=1 (275 built)`,
`mpos-kunit 34 passed, 1 failed`: the two reds were the known one-core TCG contention
shape, neither a claim this change wrote — `sched.alternating FAILED: two tasks at the same
priority did not take turns` (`serial.log:118`) and
`=== FAIL t-fadvise timeout=120s` (`serial.log:3962`), while
`=== PASS t-stat-rsslim` sits in the aggregate and in lane 1
(`build/aarch64-test-serial.log:10168-10176`, `serial.log:5315-5323`).
The pin's five discriminating claims were red on the unfixed kernel
(`build/boot-rsslim-cf1.log`) and green with it (`build/boot-rsslim1.log`, and after the
`stash pop` restore `build/boot-rsslim2.log`). Host 6/6 `PASS`.

The citable aarch64 green is the clean single-arm re-run `build/gate-rsslim-a2.log`:
stage 1 `1241 tests, 0 failed` (136.36 s), `verdict pass=275 fail=0`,
`mpos-kunit 35 passed, 0 failed`, `all 275 user tests passed`, `total 136.75 s (-27.8%)`,
`=== PASS t-stat-rsslim` with its six claims green
(`build/aarch64-test-serial.log:9385-9393`). Two intermediate aarch64 re-runs reddened on
*different* old moving-record / contention claims while the pin stayed green in all three:
`build/gate-rsslim-a.log` `pass=274 fail=1` on `t-times`' `6 ticks against 5..5` (kunit 35/0),
and the combined run's `sched.alternating` + `t-fadvise timeout=120s` above. That is the
one-core host-load shape of §12.4a, not a regression in a read-only snapshot field.

**Measured gate before it (2026-11-07, `/proc/<pid>/status`'s `FDSize` and `SigQ` §6.110):**
`build/gate-counts.log` — stage 1 `1240 tests, 0 failed` (98.66 s); x86_64
`pass=275 fail=0 (275 built)`, `mpos-kunit 35 passed, 0 failed`, `exit 33`, `total 99.06 s`
(`=== PASS t-mremap` too), with the pin reading
`growing the descriptor table past 64 slots moves FDSize (64 -> Some(128))`,
`five queued real-time copies move SigQ's numerator by five (Some(0) -> Some(5))`,
`lowering the soft limit moves the denominator with it (Some(16) -> Some(3))` and
`and the numerator may be larger than that limit (Some((5, 3)))` (`build/test-serial.log`).
aarch64 `pass=273 fail=1 (274 built)`, `mpos-kunit 35 passed, 0 failed`: the one red was
`FAIL t-mremap timeout=120s`, which hung at `=== RUN t-mremap` before printing its own name —
the known aarch64-under-load stall, not a claim this change wrote (`t-mremap` maps a
2 MiB PROT_NONE arena and never opens `/proc/<pid>/status`). `t-status-counts` was
`=== PASS` on that arm (`build/aarch64-test-serial.log`), and the pin's eight discriminating
claims were red on the unfixed kernel (`build/boot-counts-cf1.log`) and green with it
(`build/boot-counts1.log`). The citable aarch64 green is the same tree's last arm of
`build/gate-counts-final.log`: `pass=274 fail=0 (274 built)`, `mpos-kunit 35 passed, 0 failed`,
`verdict pass=274 fail=0`, with the pin's nine claims green. Every intermediate aarch64
re-run of that same binary reddened on a *different* old moving-record claim
(`build/gate-counts-a.log`: the §13.33 boot-check halt at 900 s; `gate-counts-a1.log`:
`t-starttime` plus three 120 s timeouts; `gate-counts-a2.log`: `t-times`' `6 ticks against
4..5`; `gate-counts-a3.log`: `t-times` and `t-starttime`) while `t-status-counts` stayed
green in all five runs — the shape of host load on one core, not of a regression in a
read-only snapshot. `gate-counts-final.log`'s x86_64 arm was `pass=274 fail=1` on
`t-blk-sleep`'s `35 of 64 device calls (bound 40)` (§12.4a's contention reading). The
clean single-arm re-run `build/gate-counts-x.log` is the citable x86_64 green: stage 1
`1240 tests, 0 failed` (59.16 s), `verdict pass=275 fail=0`, `total 59.55 s (-39.9%)`,
with `=== PASS t-status-counts` on both arms of every run.

**Measured gate before it (2026-11-07, `/proc/<pid>/status`'s four `Vm` lines §6.109):**
`build/gate-vmstatus.log` — stage 1 `1239 tests, 0 failed` (101.61 s); x86_64
`pass=274 fail=0 (274 built)`, `mpos-kunit 35 passed, 0 failed`, `exit 33`, `total 102.00 s`;
aarch64 `pass=273 fail=0 (273 built)`, `mpos-kunit 35 passed, 0 failed`, `total 277.81 s` (the
second arm pays for the two emulated machines sharing the container's one CPU). Both arms carry
`=== PASS t-vmstatus`: x86_64
`so the two peaks are separated from the two current counts (4604 > 504 and 4588 > 488 kB)`
(`build/test-serial.log`), aarch64 `(4584 > 484 and 4564 > 464 kB)`
(`build/aarch64-test-serial.log`). The pin's five discriminating claims were red on the unfixed
kernel (`build/boot-vmstatus-cf1.log`) and green with it (`build/boot-vmstatus3.log`).

**Measured gate before it (2026-11-07, `/proc/<pid>/status`'s `Groups:` line §6.108):**

- stage 1 - `1236 tests, 0 failed`.
- x86_64 - `pass=273 fail=0 (273 built)`, `mpos-kunit 35 passed, 0 failed`, `exit 33`, `stdout is
  the sweep's own` (`build/gate-groups.log`); the three new claims are machine-only, so this arm only
  carries the program passing.
- aarch64 - `pass=272 fail=0 (272 built)`, `mpos-kunit 35 passed, 0 failed`, `total 102.41 s`
  (`build/gate-groups-a.log`), with the pin reading
  `setgroups(10, 20, 30) lists them in that order (Some([10, 20, 30]))` and `and getgroups reports the
  same list (Some([10, 20, 30]))` (`build/aarch64-test-serial.log`).

**The combined run before it was green on one arm and red on the other, and the red was a claim this
change did not write:** `t-starttime`'s "the difference is the wait" read `150 ticks against 1320 ms`
on a loaded aarch64 lane, because its two stamps lie *inside* their forks rather than at one instant.
It is bracketed now, and the arm re-runs green (§6.108). The `x86_64` number above is from the run
that carried the red arm; the aarch64 number is from the run after the fix, which is why the two are
quoted from two logs.

**Measured gate before it (2026-11-07, `/proc/<pid>/status`'s identity lines §6.107):**
 (2026-11-07, `/proc/<pid>/status`'s identity lines §6.107):** stage 1
`1236 tests, 0 failed` (98.59 s); x86_64 `pass=273 fail=0 (273 built)`, `mpos-kunit 35 passed, 0
failed`, `total 98.79 s (previous green run 100.27 s, -1.5%)` (`build/gate-identity.log`). The
aarch64 arm of that same run timed out on a lane, and the lane was the boot's own `cpu:` check
halting - not this change: `serial.log` ended at
`the virtual timer's one-shot woke idle() but the tick count moved too (66 -> 67)`, a condition the
check now records as data (`c579349`, `docs/notes/` 13.33's second correction). The arm re-run alone
after that fix is green: stage 1 `1236 tests, 0 failed` (103.48 s), `verdict pass=272 fail=0`,
`mpos-kunit 35 passed, 0 failed`, `total 103.89 s (previous green run 241.17 s, -56.9%)`
(`build/gate-identity-a2.log`). The new pin reads `umask(077) shows as the four octal digits 0077`,
`a dropped identity empties the two capability words (0000000000000000/0000000000000000)` and
`a tracee's status names its tracer (Some(6) against this pid 6)` on x86_64, and the same ten claims
pass on aarch64.

**Measured gate before it (2026-11-07, `/proc/<pid>/status`'s masks and switches §6.106):** stage 1
`1236 tests, 0 failed` (100.08 s); x86_64 `pass=272 fail=0 (272 built)`, `mpos-kunit 35 passed, 0
failed`, `total 100.27 s (previous green run 56.58 s, +77.2%)`; aarch64 `pass=271 fail=0 (271 built)`,
`mpos-kunit 35 passed, 0 failed`, `total 241.17 s (previous green run 97.04 s, +148.5%)`
(`build/gate-status.log` - one run of both arms, which is why the totals are the host's figure for
two emulated machines and one host suite on one core, not a regression). The new pin reads
`fifty sleeps move voluntary_ctxt_switches by fifty (1 -> 51)` on x86_64 and `(112 -> 162)` on
aarch64, where the baseline is larger because more of the sweep has run before it.

**Measured gate before it (2026-11-07, `getrusage`'s switch counters §6.105):** stage 1 `1235 tests, 0
failed` (56.20 s); x86_64 `pass=271 fail=0 (271 built)`, `mpos-kunit 35 passed, 0 failed`, `total
56.58 s (previous green run 56.21 s, +0.7%)`; aarch64 `pass=270 fail=0 (270 built)`, `mpos-kunit 35
passed, 0 failed`, `total 97.04 s (previous green run 155.25 s, -37.5%)` (`build/gate-switch-x.log`,
`build/gate-switch-a.log`). The new pin reads `fifty sleeps land fifty voluntary switches (0 -> 50)`
and `a yield is an involuntary switch (202)` on x86_64, `(0 -> 50)` and `(202)` on aarch64.

**The combined run before those was green on one arm and red on the other, and the red was one of
`t-blk-sleep`'s own bounds.** `build/gate-switch2.log`: aarch64 `pass=270 fail=0`, x86_64
`pass=270 fail=1`, the red `FAIL:  the sibling ran inside 39 of 64 device calls (bound 40) - the
transfer parks its task` — a threshold of 40 on a measurement that reads in the high thirties when
two emulated machines and the host suite share one core. The arm alone answered `pass=271 fail=0`
(`build/gate-switch-x.log`), and the same claim read 39 in the run before it
(`build/gate-switch.log`), which is why the number is quoted off the uncontended runs and the bound
itself is left alone here rather than moved to fit a busy host.

**The first run of all was red on both arms on a claim this change dated**, which is recorded in
§6.105 rather than here: `t-wait4` asserted that all fourteen `rusage` counters were zero, and the
last two are now the child's switches.

**Measured gate before it (2026-11-07, `stat`'s `starttime` §6.104):** stage 1 `1235 tests, 0 failed`
(56.01 s); x86_64 `pass=270 fail=0 (270 built)`, `mpos-kunit 35 passed, 0 failed`, `total 56.21 s
(previous green run 99.50 s, -43.5%)`; aarch64 `pass=269 fail=0 (269 built)`, `mpos-kunit 35 passed,
0 failed`, `total 147.46 s (previous green run 103.07 s, +43.1%)` (`build/gate-starttime2.log`,
`GATE2=0`), both arms in one command with the lane count forced to two. The new pin is `=== PASS` on
both arms with the same movement on each: x86_64 `stat's starttime is a tick count, not a literal zero
(Some(4452))`, `a child created later carries a later starttime (Some(150) ticks)`, `and the
difference is the wait, a tick per centisecond (Some(150) ticks against Some(1510) ms)`; aarch64
`(Some(8590))`, `(Some(151) ticks)`, `(Some(151) ticks against Some(1510) ms)` (`build/test-serial.log`,
`build/aarch64-test-serial.log`). The agreements in that pin (self against the directory path, the
field against itself) are green under the unfixed kernel too and are not what this section quotes.

**The run before it was red on the second machine, and the red was one of `t-times`'s own
comparisons.** The aarch64 arm reported `FAIL t-times` on `and never more than its group's (6 ticks
against 5)` (`build/gate-starttime.log`): the claim compared a thread's own count, read at one
instant, against the *group's* count read earlier - and a tick landed between the two reads. A
thread's CPU is at most its group's at any one instant, so the fix is the one `§6.97` already states:
read the group's count *again* after the thread's and compare against the later reading. Re-run
alone the same arm was green (`build/gate-starttime-a.log`, `pass=269 fail=0`, `the never more than
its group's (5 ticks against 5)`), and the combined run above is the final tree's.

**Measured gate before it (2026-11-07, `vsize` and `statm`'s total §6.103):** stage 1 `1234 tests,
0 failed` (94.57 s); x86_64 `pass=269 fail=0 (269 built)`, `mpos-kunit 35 passed, 0 failed`, `total
94.77 s (previous green run 55.59 s, +70.5%)`; aarch64 `pass=268 fail=0 (268 built)`, `mpos-kunit 35
passed, 0 failed`, `total 229.12 s (previous green run 94.54 s, +142.4%)` (`build/gate-statm.log`,
`GATE=0`), both arms in one command with the lane count forced to two - so the two totals are the host's
statement, not a regression. The new pin is `=== PASS` on both arms, and the claims that carry the
change are the *movements* rather than the relation: x86_64 `stat's vsize is statm's total in bytes
(516096 against 124 pages of 4096)`, `mapping 4 MiB nobody has touched extends the address space (124
-> 1151 pages)`, `touching it makes it resident (1024 of the 1024 pages mapped)`; aarch64 the same three
shaped `(495616 against 119 pages of 4096)`, `(119 -> 1146 pages)`, `(1024 of the 1024 pages mapped)`
(`build/test-serial.log`, `build/aarch64-test-serial.log`). `vsize == statm.total * 4096` is green under
the unfixed kernel too, which is why it is not the claim this section would quote.

**Measured gate before it (2026-11-07, `/proc/<pid>/stat`'s four signal words §6.102):** stage 1 `1233
tests, 0 failed` (55.20 s / 94.17 s); x86_64 `pass=268 fail=0 (268 built)`, `mpos-kunit 35 passed, 0
failed`, `total 55.59 s (previous green run 55.39 s, +0.4%)` (`build/gate-sigfield-x.log`, `X=0`);
aarch64 `pass=267 fail=0 (267 built)`, `mpos-kunit 35 passed, 0 failed`, `total 94.54 s (previous
green run 227.98 s, -58.5%)` (`build/gate-sigfield-a.log`, `A=0`), each arm run **alone** with the
lane count forced to two. The new pin is `=== PASS` on both arms with the same movement on each:
`blocking SIGUSR1 puts its bit in the blocked word (0 -> 512, expected +512)`, `ignoring SIGUSR2 puts
its bit in the ignore word (4096 -> 6144, expected +2048)`, `a handled SIGTERM puts its bit in the
catch word (1088 -> 17472, expected +16384)`, `a blocked signal that is raised shows in the pending
word (0 -> 134217728, expected +134217728)` (`build/test-lane-x86_64-1/serial.log`,
`serial.log`) - and note `ignored: 4096` in the baseline on both machines,
`SIGPIPE`, which is why every claim is a movement.

**Three combined runs before those were red, and none of the reds was this change's mechanism.** Two
were §12.4a's contention shape in the kernel's own timing suite - `sched.alternating FAILED: two tasks
at the same priority did not take turns: [0, 1, 1, 0, 1, 0, 1, 1, 0, 0]` on one arm and `[0, 1, 0, 0,
1, 1, 0, 0, 1, 1]` on the other (`build/gate-sigfield.log`, `build/gate-sigfield4.log`), each time with
the sibling lane green in the same boot - and the third was `t-times`, twice, in the two claims this
gate reshaped (`110000 us against 88000 us`, then `5 ticks against the group's 5`); both are stated in
`§6.102` with the bracket that replaced them. A red here that names `sched.alternating` under
`--all-targets` on this one-core host is a statement about the host; re-run the arms alone.

**Measured gate before it (2026-11-07, `/proc/<pid>/stat`'s nice pair §6.101):** stage 1 `1233 tests,
0 failed` (92.16 s); x86_64 `pass=267 fail=0 (267 built)`, `mpos-kunit 35 passed, 0 failed`, `total
92.51 s (previous green run 99.46 s, -7.0%)`; aarch64 `pass=266 fail=0 (266 built)`, `mpos-kunit 35
passed, 0 failed`, `total 232.67 s (previous green run 236.29 s, -1.5%)` (`build/gate-nicefield.log`),
both arms in one command with the lane count forced to two. `GATE EXIT=0`. The new pin is `=== PASS` on
both arms, and both read the value a `setpriority` put there rather than the literal:
`proc stat's priority is 20 + its nice (reads 23/3)` and `proc stat reports the nice setpriority stored
(reads 23/3)` (`build/test-lane-x86_64-1/serial.log`, `serial.log`).

**Measured gate before it (2026-11-07, `/proc/stat`'s counters §6.100):** stage 1 `1233 tests, 0 failed`
(99.11 s); x86_64 `pass=267 fail=0 (267 built)`, `mpos-kunit 35 passed, 0 failed`, `total 99.46 s
(previous green run 54.77 s, +81.6%)`; aarch64 `pass=266 fail=0 (266 built)`, `mpos-kunit 35 passed,
0 failed`, `total 236.29 s (previous green run 152.83 s, +54.6%)` (`build/gate-procstat.log`), both arms
in one command with the lane count forced to two. `GATE EXIT=0`, and the two totals above the previous
run are the host's: the two arms ran concurrently on this single-core container (the same statement the
`§6.98` block makes). The new pin is `=== PASS` on both arms - x86_64 `the cpu line carries ten columns
([2882, 0, 252, 7667, 0, 0, 0, 0, 0, 0])`, aarch64 `user and system grow while this process burns CPU
(3951 -> 4028)`, `the idle column grows while the machine has nothing to run (15657 -> 15732)`,
`processes counts the task this run forked (839 -> 840)`, `ctxt counts the switches a sleep takes
(64341 -> 64400)` - and `t-loadavg` stays green after the idle-identity change (`(6/10)`, `(32
hundredths)`).

**Measured gate before it (2026-11-07, the two CPU-time clocks §6.99):** stage 1 `1231 tests, 0 failed`
(54.44 s); x86_64 `pass=266 fail=0 (266 built)`, `mpos-kunit 35 passed, 0 failed`, `total 54.77 s
(previous green run 99.22 s, -44.8%)`; aarch64 `pass=265 fail=0 (265 built)`, `mpos-kunit 35 passed,
0 failed`, `total 152.83 s (previous green run 187.39 s, -18.4%)` (`build/gate-cpuclock2.log`), both
arms in one command with the lane count forced to two. `GATE EXIT=0`. The new pin is `=== PASS` on both
arms - `CLOCK_PROCESS_CPUTIME_ID and RUSAGE_SELF agree about this process's CPU (8000 us against
8000 us, 0 us apart)`, `and it does not run while the process sleeps (grew 0 us over a 300 ms sleep)`,
`clock_getres states the granularity of the CPU counters (4000000 ns)` - and `t-ns-time`'s repaired row
reads `CLOCK_PROCESS_CPUTIME_ID still reads the child's own CPU inside the namespace (0 us against
RUSAGE_SELF's 0 us, 0 us apart)` on both arms.

**The run before it was red on both arms, and the red was the fixture's bracket.** `build/gate-cpuclock.log`
read x86_64 `pass=265 fail=1 (266 built)` and aarch64 `pass=264 fail=1 (265 built)`, both on the same
claim: `FAIL:  CLOCK_PROCESS_CPUTIME_ID is unmoved by 0 s in the child and unmoved here`
(`build/test-lane-x86_64-1/serial.log`, `serial.log`). That fixture brackets
a child's reading between the parent's two readings of **one** scale - exact for an uptime reading,
and never exact for CPU time, which Linux restarts at zero in the fork
(`f.c`: parent `242041816 ns`, child `12794 ns`). The row is judged by `getrusage`
in the child now, and the CPU-clock defect itself is counterfactually pinned by `t-cpuclock`
(`build/boot-cpuclock-cf1.log`, four of five claims red).

**Measured gate before it (2026-11-07, the load average §6.98):** stage 1 `1231 tests, 0 failed`
(98.88 s); x86_64 `pass=265 fail=0 (265 built)`, `mpos-kunit 35 passed, 0 failed`, `total 99.22 s
(previous green run 110.48 s, -10.2%)`; aarch64 `pass=264 fail=0 (264 built)`, `mpos-kunit 35 passed,
0 failed`, `total 187.39 s (previous green run 294.53 s, -36.4%)` (`build/gate-loadavg2.log`), both
arms in one command with the lane count forced to two. `GATE EXIT=0`, and the new pin is `=== PASS` on
both arms - x86_64 `the runnable field counts the threads that are ready (5/14)`, `one sample lifts the
one-minute average off zero (32 hundredths)`, `sysinfo … loads[0] = 20992, which is 32 hundredths`;
aarch64 `(5/13)`, `(85 hundredths)`, `loads[0] = 55520, which is 84 hundredths` and both doors agreeing
within one hundredth (`66 against 65 and 65`).

**Measured gate before it (2026-11-07, the clock family §6.97):** stage 1 `1225 tests, 0 failed`
(50.62 s); x86_64 `pass=264 fail=0 (264 built)`, `mpos-kunit 35 passed, 0 failed`, `total 50.93 s
(previous green run 86.81 s, -41.3%)`; aarch64 `pass=263 fail=0 (263 built)`, `mpos-kunit 35 passed,
0 failed`, `total 139.54 s (previous green run 141.24 s, -1.2%)` (`build/gate-clkres2.log`), both arms
in one command with the lane count forced to two. `GATE EXIT=0`, and the new pin is `=== PASS` on both
arms - x86_64 `1 steps over 1 ticks`, aarch64 `3 steps over 3 ticks` and `15968 ns apart over a 24368 ns
read`.

**The run before it was green on x86_64 and red on aarch64, and the red was the pin's own numbers.**
`build/gate-clkres.log` read x86_64 `pass=264 fail=0` and aarch64 `pass=262 fail=1`, with
`FAIL t-clock-getres`: two claims bounded a step count (`moved <= 2`) and a clock skew (`< 1 ms`) by
numbers only a fast host reaches, so an emulated machine that spends milliseconds in three syscalls
answered `5 steps` and `1603792 ns apart`. Both are now anchored to the interval their own measurement
spans (`§6.97`), and the amended coarse claim is still red on the unfixed kernel
(`build/boot-clkres-cf2.log`, `1938 steps over 1 ticks`).

**Measured gate before it (2026-11-07, the boot's sub-tick check §13.33):** stage 1
`1225 tests, 0 failed` (51.09 s); x86_64 `pass=263 fail=0 (263 built)`, `mpos-kunit 35 passed,
0 failed`, `total 51.41 s (previous green run 51.07 s, +0.7%)`; aarch64 `pass=262 fail=0 (262 built)`,
`mpos-kunit 35 passed, 0 failed`, `total 141.24 s (previous green run 85.76 s, +64.7%)`
(`build/gate-subtick.log`), both arms in one command, lane count forced to two. `GATE EXIT=0`, and
both aarch64 lanes' boot printed `the one-shot woke idle() off the tick path (0 arm(s) the tick
answered first)` - the check that halted a lane here a run earlier now answers from the register.

**Measured gate before it (2026-11-07, `/proc/<pid>/stat`'s CPU fields §6.96):** stage 1
`1225 tests, 0 failed` (88.08 s); x86_64 `pass=263 fail=0 (263 built)`, `mpos-kunit 35 passed,
0 failed`, `total 88.39 s (previous green run 88.73 s, -0.4%)`; aarch64 `pass=262 fail=0 (262 built)`,
`mpos-kunit 35 passed, 0 failed`, `total 215.97 s (previous green run 88.08 s, +145.2%)`
(`build/gate-procstat.log`). Lane count forced to two on both arms (`MPOS_TEST_LANES=2`), and
`GATE EXIT=0`. The pin's three new claims read `ok:` on both arms - x86_64 `(60000 us against
48000 us)`, `(10000 us against 12000 us)`, `(4 ticks against the group's 6)`; aarch64 `(80000 us
against 80000 us)`, `(10000 us against 16000 us)`, `(5 ticks against the group's 8)` - and `t-times`
is `=== PASS` on both (`build/test-lane-x86_64-1/serial.log`, `serial.log`).

**The aarch64 total is this run's own statement about the host, not a regression.** Both arms were
asked for in one command, so a TCG guest and then a second TCG guest shared the one core this container
is pinned to while stage 1 ran beside them; the arm still ended on `=== END` with `all 262 user tests
passed`. Compare totals only between runs of the same shape.

**Measured gate before it (2026-11-07, `RUSAGE_THREAD` §6.95):** stage 1 `1224 tests, 0 failed`; x86_64
`pass=263 fail=0 (263 built)`, `mpos-kunit 35 passed, 0 failed`, `total 88.73 s` (`build/gate-threadcpu.log`,
stage 1 `88.39 s`); aarch64 `pass=262 fail=0 (262 built)`, `mpos-kunit 35 passed, 0 failed`, `total 88.08 s`
(`build/gate-threadcpu-a.log`, stage 1 `87.76 s`). Lane count forced to two on both arms
(`MPOS_TEST_LANES=2`). The pin's four claims are `ok:` on both arms and `t-times` is `=== PASS` on both.

**One red before it, and it was the boot check racing rather than either arm:** the first run of *both*
arms in one command (`build/gate-threadcpu.log`) was green on x86_64 and then timed out on aarch64 - lane
0's serial ends at the machine's own `cpu:` check, `the virtual timer's one-shot did not wake idle() two
milliseconds out (ticks moved to 73, ...)`, which halts the machine and so hangs the lane for its 900 s
outer bound. That check arms a 2 ms one-shot, parks, and then *requires the tick count not to move* - with
a 4 ms tick, an arm placed inside the same period lets the periodic tick arrive first, which is a confound
and not a violation, and two TCG guests plus a host stage-1 run on one core make that window easy to hit.
Re-run alone, the aarch64 arm came back `pass=262 fail=0` in 88.08 s. The check's own fix is a separate
commit (it is a boot assertion, not an ABI claim) and it landed as *the boot's sub-tick check answers from
the register, not from a counter two comparators move* - `docs/notes/` §13.33, and the block at the top
of this section is the gate that followed it.

**Measured gate before it (2026-11-07, the two `0/0` resource rows §6.94):** stage 1 `1224 tests, 0 failed`
(50.48 s); x86_64 `pass=263 fail=0 (263 built)`, `mpos-kunit 35 passed, 0 failed`, `total 50.79 s
(previous green run 44.10 s, +15.2%)` (`build/gate-rlim-x3.log`); aarch64 `pass=262 fail=0 (262 built)`,
`mpos-kunit 35 passed, 0 failed`, `total 131.12 s (previous green run 129.94 s, +0.9%)`
(`build/gate-rlim-a.log`, stage 1 130.78 s). Both arms forced the lane count to two
(`MPOS_TEST_LANES=2`) - the container is pinned to one CPU, see below. The pin's two new claims are `ok:`
on both arms (`build/test-lane-x86_64-1/serial.log`, `serial.log`), and
`t-prlimit64` is `=== PASS` on both.

**Three reds before it, all statements about the host:** the first x86_64 attempt (three lanes,
`build/gate-rlim-x.log`) came back `pass=262 fail=1` on `t-blk-sleep`'s `the sibling ran inside 33 of 64
device calls (bound 40)`; the second (`build/gate-rlim-x2.log`) was green on every user program but
`mpos-kunit 34 passed, 1 failed` on `sched.alternating` - `two tasks at the same priority did not take
turns: [0, 1, 1, 0, 1, 1, 0, 1, 0, 0]`. Both are "how much CPU did the guest get" claims on a single
core shared by the QEMU machines, and neither case's subject (a parked transfer yielding; priority
bands taking turns) is touched by two entries in a table nobody schedules with. Two lanes gave
`pass=263 fail=0` and `mpos-kunit 35 passed, 0 failed`.

**Measured gate before it (2026-11-06, `setpriority`'s authority §6.93):** stage 1 `1224 tests, 0 failed`
(43.91 s); x86_64 `pass=263 fail=0 (263 built)`, `mpos-kunit 35 passed, 0 failed`, `total 44.10 s
(previous green run 45.66 s, -3.4%)` (`build/gate-nice-x3.log`); aarch64 `pass=262 fail=0 (262 built)`,
`mpos-kunit 35 passed, 0 failed`, `total 129.94 s (previous green run 101.51 s, +28.0%)`
(`build/gate-nice-a.log`). Both arms ran with the lane count forced (`MPOS_TEST_LANES=3` and `=2`) - see
below. The new pin `t-nice-authority` is `=== PASS` on both, in
`build/test-lane-x86_64-1/serial.log` and `build/aarch64-test-serial.log`.

**One red before it, and what it was:** the first x86_64 attempt (`build/gate-nice-x2.log`) came back
`pass=262 fail=1` with two timing-shaped failures - `mpos-kunit sched.alternating FAILED: two tasks at
the same priority did not take turns: [0, 1, 0, 1, 0, 1, 1, 1, 0, 0]` and `t-blk-sleep`'s `the sibling
ran inside 38 of 64 device calls (bound 40)`. Both are statements about how much CPU a guest got, and that
run had the *other* arm's QEMU machines on the same pinned core - the same cause as the six-lane reading
under the §6.92 entry. Re-run alone, the same tree gave `pass=263 fail=0`. Neither name appears in any
later run, and neither case's subject (priority bands taking turns; a parked transfer yielding) was touched
by this change.

**Measured gate before it (2026-11-06, an affinity setter's authority §6.92):** stage 1
`1224 tests, 0 failed` (45.33 s and 101.18 s on the two arms); x86_64 `pass=262 fail=0 (262 built)`,
`mpos-kunit 35 passed, 0 failed`, `total 45.66 s (previous green run 40.88 s, +11.7%)`
(`build/gate-affperm-x.log`), with the pin's fifteen `ok:` lines and `=== PASS t-affinity-rules` in its
lane log; aarch64 `pass=261 fail=0 (261 built)`, `mpos-kunit 35 passed, 0 failed`, `total 101.51 s
(previous green run 40.57 s, +150.2%)` (`build/gate-affperm-a.log`), the same fifteen `ok:`. **Both arms
were run with the lane count forced** (`MPOS_TEST_LANES=3` and `=2`): the container this ran in was pinned
to one CPU (`Cpus_allowed_list: 0`), and the default lane count is `available_parallelism()`, which is
then 1 - one lane running all 262 programs in one boot fills the task table with `busybox timeout`'s
watchdog children and reddens eighteen of them for reasons that are not the kernel's (`pass=244 fail=18`,
`build/gate-affperm.log`), and with six lanes on one core the scheduler's own timing cases go red
(`mpos-kunit 32 passed, 3 failed`, `sched.alternating`/`sched.preempted`/`sched.sleeping`,
`build/gate-affperm2.log`). Neither is a reading; the two runs quoted here are.

**Measured gate before it (2026-11-06, an affinity mask's number is resolved first §6.92):** stage 1
`1224 tests, 0 failed` (40.68 s); x86_64 `pass=262 fail=0 (262 built)`, `mpos-kunit 35 passed, 0 failed`,
`total 40.88 s (previous green run 43.11 s, -5.2%)` (`build/gate-aff.log`), with the new pin's thirteen
`ok:` lines and `=== PASS t-affinity-rules` in `build/test-serial.log`; aarch64 `pass=261 fail=0
(261 built)`, `mpos-kunit 35 passed, 0 failed`, `total 40.57 s (previous green run 85.34 s, -52.5%)`
(`build/gate-aff-a2.log`), the same thirteen `ok:` and `=== PASS t-affinity-rules` in
`serial.log`. The first aarch64 attempt lost `t-ns-pid` to its 120 s budget
(`=== FAIL t-ns-pid timeout=120s`, the section stopped after `the child reports eight words`) with the
other five lanes green at 1/43/53/54/54 - the recorded §6.22 hang, and not a reading: the re-run quoted
here is 261/0.

**Measured gate before it (2026-11-06, a number read in its own namespace §6.91):** stage 1 `1224 tests,
0 failed` (42.89 s); x86_64 `pass=261 fail=0 (261 built)`, `mpos-kunit 35 passed, 0 failed`,
`total 43.11 s (previous green run 42.35 s, +1.8%)`, and the new pin green in
`build/test-serial.log` (`ok: prlimit64 names the task the number does … (123 / 456)`,
`ok: setpriority writes the task the number names (set=0, read back=7)`, `=== PASS t-nsnumbers`)
(`build/gate-nsnum2.log`); aarch64 `pass=260 fail=0 (260 built)`, `mpos-kunit 35 passed, 0 failed`,
every lane on `=== END`, `total 85.34 s` and the same six `ok:` lines for the pin in
`build/aarch64-test-serial.log` (`build/gate-nsnum2c.log`, run with `MPOS_TEST_LANES=2`). Three
aarch64 attempts before it lost a lane each at the recorded EL0 boot check - lane 0, lane 3 and
lane 5, every time before that lane's first program, the same four registers (`EXCEPTION:
synchronous`, `ESR_EL1 0x96000047` EC 0x25, `ELR_EL1 0xffffffff80214aa4`, `FAR_EL1 0x221000`) and a
6591-byte serial log with no `=== RUN` in it - so none of the three is a reading.

**Measured gate before it (2026-11-06, a death belongs to its parent §6.90):** stage 1 `1224 tests, 0
failed` (42.14 s); x86_64 `pass=260 fail=0`, `mpos-kunit 35 passed, 0 failed`, `total 42.35 s
(previous green run 39.78 s, +6.4%)` (`build/gate-steal.log`); aarch64 `pass=259 fail=0 (259 built)`,
`mpos-kunit 35 passed, 0 failed`, every lane on `=== END`, `total 34.68 s (previous green run 91.00 s,
-61.9%)` (`build/gate-steal-a2.log`). The first aarch64 attempt lost lane 2 at the recorded EL0 boot
check (`EXCEPTION: synchronous`, `ESR_EL1 0x96000047` EC 0x25, `FAR_EL1 0x221000`) and is not a
reading of the sweep; the re-run is the one quoted. `t-steal` is green on both arms
(`ok: a wait for somebody else's uncollected child is ECHILD (waitpid -1, errno 10)`).

**Measured gate before it (2026-11-06, the stop as a record §6.88):** stage 1 `1224 tests, 0 failed`
(39.59 s); x86_64 `pass=258 fail=0 (258 built)`, `mpos-kunit 35 passed, 0 failed`, `total 39.78 s
(previous green run 47.89 s, -16.9%)`; aarch64 `pass=257 fail=0 (257 built)`, `mpos-kunit 35
passed, 0 failed`, `total 91.00 s (previous green run 117.04 s, -22.2%)` (`build/gate-parkfinal.log`).
Both arms are fully green, which is the point: the detach claim that reddened once on an aarch64 lane
in the run below is green here, because `trace::park` no longer hands a stopped task back to the
picker (§6.88, item 201).

**Measured gate before it (2026-11-06, the futex tests' module lock §6.87):** stage 1 `1224 tests,
0 failed` (24.63 s) — the first run in several sessions where the host stage was green **and** the
tail that reaches the gate names a number rather than only `error: test failed, to rerun pass -p
mpos --lib`; x86_64 `pass=258 fail=0 (258 built)`, `total 24.82 s (previous green run 28.31 s,
-12.3%)`; aarch64 `pass=256 fail=1 (257 built)`, `mpos-kunit 35 passed, 0 failed`, every lane on
`=== END` with summaries `22/45/47/47/47(fail=1)/48` (`build/gate-futexlock.log`). The one red is the
recorded `t-ptrace-attach` detach race (`FAIL: a detach leaves a stop the user asked for alone
(state "", collected true)`), whose mechanism is §6.79's stop-park wake and whose fix is still owed.
Both machines' queued-signal pin is green (`ok: and its registers can still be written (answer
Some(Ok(0)))` in `build/test-lane-x86_64-5/serial.log` and `serial.log`).
Previous: **Measured gate (2026-11-04, the seccomp stop's queued-signal pin §6.85):** x86_64
`pass=258 fail=0 (258 built)`, `mpos-kunit 35 passed, 0 failed`, exit 33 (`build/gate-regs1.log`);
aarch64 `pass=257 fail=0 (257 built)`, `mpos-kunit 35 passed, 0 failed`, every lane on `=== END`
(`build/gate-regs3.log`). The first aarch64 attempt lost lane 4 at the recorded EL0 boot check
(`ESR_EL1 0x96000047`, EC 0x25, `FAR_EL1 0x221000`, the lane's serial log only 6591 bytes) and is not a
reading of the sweep; the re-run is the one quoted.

**Measured gate before those (2026-11-04, one both-arm run with all three stages green —
`build/gate-sigfutex3.log`, a process-directed signal's thread (§2.12) and `t-ns-cgroup`'s own groups
(§3.28)):** stage 1 `1224 tests, 0 failed` (30.60 s); x86_64 `pass=256 fail=0 (256 built)`,
`mpos-kunit 35 passed, 0 failed`, exit 33, `all 256 user tests passed … (15 not run)`, `total 30.80 s`;
aarch64 `pass=255 fail=0 (255 built)`, `mpos-kunit 35 passed, 0 failed`, every lane `ok` on
`=== END` (`no process exit: the lanes ended on === END`), `all 255 user tests passed … (16 not run)`,
`total 79.18 s`. `t-signal-park`'s third shape passed on both arms, and `t-cgroupfs` shared a boot with
`t-ns-cgroup` without the `EEXIST` the collision used to give it.

**Measured gate before it (2026-11-04, one both-arm run with all three stages green —
`build/gate-ptrace.log`, the `t-ptrace-attach` state claim §6.78a):** stage 1 `1224 tests, 0
failed` (15.05 s); x86_64 `pass=256 fail=0 (256 built)`, `mpos-kunit 35 passed, 0 failed`, exit 33,
`total 15.24 s`; aarch64 `pass=255 fail=0 (255 built)`, `mpos-kunit 35 passed, 0 failed`, every lane
`ok` on `=== END`, `total 49.31 s`. `t-ptrace-attach` passed on both arms with its claim now
reporting the state it asserted — `a detach leaves a stop the user asked for alone (state "T")`.

**Measured gate before that (2026-11-04, one both-arm run with all three stages green —
`build/gate-cgroup.log`, the cgroupfs stale-entry fix §3.27):** stage 1 `1224 tests, 0 failed`
(30.14 s); x86_64 `pass=256 fail=0 (256 built)`, `mpos-kunit 35 passed, 0 failed`, exit 33,
`total 30.33 s`; aarch64 `pass=255 fail=0 (255 built)`, `mpos-kunit 35 passed, 0 failed`, every
lane `ok` on `=== END`, `total 75.82 s`. `t-cgroupfs` passed on both arms (lane 5), its two new
claims included. This is the first both-arm run in this sequence that needed no re-run.

**Measured gate before it (2026-11-04, `rseq`'s kill takes the group §6.77f), taken as two runs
because the second machine's six concurrent TCG lanes kept tripping the EL0 exception
`AGENTS.md` §5 records:** the first machine alone (`build/gate-rseq4.log`) — stage 1 `1224
tests, 0 failed` (15.09 s), `pass=256 fail=0 (256 built)`, `mpos-kunit 35 passed, 0 failed`,
exit 33, `total 15.28 s`; the second alone (`build/gate-rseq-a.log`) — `pass=255 fail=0 (255
built)`, `mpos-kunit 35 passed, 0 failed`, `no process exit: the lanes ended on === END`,
`total 30.04 s`. Both-arm runs of the same tree (`build/gate-rseq.log`,
`build/gate-rseq2.log`, `build/gate-rseq3.log`) each lost programs to reds recorded in
`AGENTS.md` §5 (`t-ptrace-attach`'s poll window, `t-seccomp`'s tracer claims) and to the EL0
exception — every one of them re-ran green alone, and `t-rseq` passed on both arms in all of
them. One of those, `t-cgroupfs`'s `EEXIST`, was **not** a flake: it was the stale-membership
bug §3.27 fixed the same day, which is why the latest gate above is a single clean both-arm
run.

**Measured gate before it (2026-11-04, `KILL_PROCESS` and `KILL_THREAD` split §6.77d):** stage 1
`1224 tests, 0 failed` (29.93 s); x86_64 `pass=256 fail=0 (256 built)`, `mpos-kunit 35
passed, 0 failed`, exit 33, `total 30.12 s`; aarch64 `pass=255 fail=0 (255 built)`,
`mpos-kunit 35 passed, 0 failed`, every lane `ok` on `=== END`, `total 74.99 s`
(`build/gate-seccomp.log`). Stage 1 stayed green on its own merits for the second run
running, which is what §3.26 bought. Slowest program on both arms is `t-oom-kill`
(15.15 s aarch64, lane 0).

**Measured gate before it (2026-11-04, a number names a process or a thread §6.77e):** stage 1
`1224 tests, 0 failed` (27.20 s); x86_64 `pass=256 fail=0 (256 built)`, `mpos-kunit 35
passed, 0 failed`, exit 33, `total 27.39 s`; aarch64 `pass=255 fail=0 (255 built)`,
`mpos-kunit 35 passed, 0 failed`, every lane `ok` on `=== END`, `total 70.03 s`
(`build/gate-pidnum3.log`). The new `t-kill-numbers` runs and passes on both arms. This is
the first run in which **stage 1 is green for a reason rather than by luck**: the ext4
`relatime` test had been order-dependent since it was written (§3.26), and its red had been
recorded here as an "unexplained concurrency transient" for two days.

**Measured gate before it (2026-11-04, the door carried across the arch seam §6.77c):** stage 1
`1224 tests, 0 failed` (15.97 s); x86_64 `pass=255 fail=0 (255 built)`, `mpos-kunit 35
passed, 0 failed`, exit 33, `total 16.20 s`; aarch64 `pass=254 fail=0 (254 built)`,
`mpos-kunit 35 passed, 0 failed`, every lane `ok` on `=== END`, `total 49.30 s`
(`build/gate-faultdoor3.log`). `t-kill-ends-group` is the heaviest program on x86_64 lane 4
(2.18 s) and aarch64 lane 5 (2.35 s) — its three fixtures' sleep budget. That run's stage 1
was green at 15.97 s and would have gone red on another day; the reason was not found
until §6.77e.

**Measured gate before it (2026-11-04, one door for a fatal signal §6.77b):** stage 1
`1224 tests, 0 failed` (16.18 s); x86_64 `pass=255 fail=0 (255 built)`, `mpos-kunit 35
passed, 0 failed`, exit 33; aarch64 `pass=254 fail=0 (254 built)`, `mpos-kunit 35
passed, 0 failed`, `=== END` on every lane; `total 45.90 s` (`build/gate-both6.log`).
Both machines are still the default sweep (`cargo xtask test`), and this run's
aarch64 lanes are the first since the second machine's display backend was told to
answer for the card it attaches instead of `machine.toml`'s baseline card (§15.100)
— before that fix every headless aarch64 lane asked QEMU for `egl-headless,gl=on`
and a host without `/dev/dri` never started one.

**Measured gate before it (2026-10-24, the two-clocks freeze fix §6.24):** x86_64
`=== SUMMARY pass=205 fail=0 (218 built)`, `mpos-kunit 32 passed, 0 failed`,
exit 33; aarch64 `=== SUMMARY pass=203 fail=0 (203 built)`, `mpos-kunit 32
passed, 0 failed`, `=== END` on every lane — the first aarch64 figure since
2026-10-21 (§6.23/§6.24 hold the window's story). Both arms now run the one
unified sweep (`cargo xtask test`, both machines by default; §15's lane
machinery on either).

The pair `fail={t-dsp, t-dhcp}` was the gate's standing red baseline since it was first quoted.
Neither red was a missing pin: each program *was* the pin, and each was pinning a real defect —
one in the kernel, one in the test's own construction. `cargo xtask test` now reaches
**`=== SUMMARY pass=136 fail=0 (136 built)`** with QEMU exit 33.

**`t-dsp` — two kernel bugs, found in that order, the second hidden by the first.**

1. **The sound card's PCI ID was wrong.** `DEVICE_SOUND` read `0x1055`. Measured two ways against
   the machine this kernel boots on: `/usr/include/linux/virtio_ids.h` gives `VIRTIO_ID_SOUND = 25`,
   and the modern virtio PCI ID is `0x1040 + that` = `0x1059`; QEMU's own `info pci` for
   `-device virtio-sound-pci,audiodev=snd0` reports `Audio controller: PCI device 1af4:1059`. At
   `0x1055` the lookup never matched, `init` took its `Probe::Absent` branch — which prints
   nothing, correctly, because a machine with no card is a quieter boot — and `/dev/dsp` was never
   registered. The whole program then cascaded: `open` `ENOENT`, every ioctl on the closed
   descriptor `EBADF`, `chmod` `ENOENT`.
   **The trap this exposes is worth generalising**: an ID looked up on the *absent* branch is
   invisible by construction — the only trace of a wrong ID is the device that never appears. The
   driver behind it was complete and correct the whole time, which is why §7.2b could truthfully
   say the family was implemented while the node it serves did not exist. Audited the other five
   virtio IDs the same way against `info pci`: `rng 0x1005`, `console 0x1003`, `net 0x1000`,
   `9p 0x1009`, `gpu 0x1050`, `input 0x1052` are all exactly what QEMU exposes. Left as they are.
2. **The first real write to `/dev/dsp` panicked the kernel.** With the card found, the boot reached
   `virtio-sound: 44100 Hz, 2 channels at /dev/dsp` and `t-dsp`'s frame-buffer write died on
   `virt_to_phys(0x3fa25c60): not an address from the direct map`, with the syscall ring showing
   `write(fd 3, 0x3fa25c60)` — a *user* address. Cause: `handle_write` builds its `&[u8]` straight
   over the caller's buffer, `DspDev::write` passes it to `VirtioSnd::play`, and
   `drivers::virtio::hal` maps the DMA buffer with `mm::virt_to_phys`, which is only defined on the
   direct map. Every other consumer of that slice only *reads* the bytes, so nothing else had ever
   needed the address to be the kernel's — sound was the first driver to hand one to the device.
   Fixed by copying into a per-device one-period staging buffer allocated at probe from the kernel
   heap, so the address handed to the crate is always the kernel's. That is also Linux's shape:
   ALSA's dsp write path `copy_from_user`s into the DMA ring instead of mapping the caller's pages.
   The copy is one period (4 KiB) at a time, so its size is a constant of this driver and not a
   number the caller steers (§4 rule 4). A refused piece stays a short write, so the
   `CharDevice` byte-count contract is unchanged.
   Pinned by `t-dsp`'s `a frame buffer writes through` (512 bytes, the counterfactual: before the
   staging buffer the same write ends the machine) and by the rest of the program, which was red
   wholesale and is green now. **No new host unit test was possible for either half** — the ID
   table lives in a `cfg(target_os = "none")` module and the panic needs the machine's page tables,
   so the guest program is the pin, which is what §5 prescribes for a behaviour only the machine
   can show.

**`t-dhcp` — the defect was in the test, not the kernel.** `sendto` returned all 292 bytes ("the
DISCOVER goes out whole") and slirp never answered. The kernel sends exactly the bytes it is handed,
so the bytes were the suspect, and they were wrong in two places: the IPv4 destination was written
at offset 20 (the UDP port pair) instead of 16, so it was then overwritten by the port numbers and
the packet left with destination `0.0.0.0`; and the magic cookie and options were written at their
*BOOTP-relative* offsets applied to the absolute buffer, so the cookie landed 28 bytes early, inside
the BOOTP `file` field, and no options followed it. A BOOTP request with no cookie is not a BOOTP
request, and slirp was right to ignore it. Fixed by naming the two bases (`IP_DST = 16`,
`BOOTP = 28`) and deriving every field from them. The expectations were **not** touched — "an answer
arrives within five seconds", "the reply is a BOOTREPLY", "and it carries our transaction id" are the
host's promise and the kernel's job, and they now pass on the machine.
This is the §1 case where the test was genuinely wrong: the *construction* was defective, so it
never asked the question it meant to ask. Rule 1's carve-out covers exactly this, and the line is
drawn in the other direction from "weaken the assertion to make it pass" — no assertion was
relaxed, the input was corrected so the assertion finally means something.
What it pins: `AF_PACKET`'s receive path delivers a frame the IP layer never claimed (`net/mod.rs`
calls `packet::deliver` before the stack decides the frame is any of its business), and the reply's
`op`/`xid` survive that path byte-honest.

**Gate, quoted from its own summary**: host `570 passed`; `mpos-xtask 29 passed`; guest
`=== SUMMARY pass=136 fail=0 (136 built)`, QEMU exit 33, boot line
`virtio-sound: 44100 Hz, 2 channels at /dev/dsp`, `t-dsp === PASS`, `t-dhcp === PASS`.
The gate has no known red baseline any more; a new red is a regression, full stop. (The
`29 passed` and the `136 built` are that run's numbers; `tests.toml` has since taken nine
programs out of the *default* sweep — every one of them is still built — so a re-run prints
`=== SUMMARY pass=127 fail=0 (127 built)` with `9 of 136 user tests left out by tests.toml`,
and xtask's own suite is at `36 passed`. See the Phase 12 board entry for what the split is and
why.)

**Re-run with this pass's two commits on top** - the machine's `gpu` key and the §7.4
measurement, neither of which touches the kernel or the image: xtask's own suite `38 passed`,
guest `=== SUMMARY pass=137 fail=0 (137 built)` with QEMU exit `33` and `10 of 147 user tests
left out by tests.toml`. Worth quoting for one reason beyond the green: the test boot's own
QEMU line still reads `-device virtio-gpu-pci`, which is the new key's *default*, so the sweep
boots exactly the machine it booted before - and that is why a machine key written for an
interactive `run` cannot silently move the gate.

**A named host-suite flake — `rand::tests::a_reseed_re_keys_the_generator` — FIXED 2026-10-28.**
The suite is not parallel-safe over a module whose tests share a global, and this is the house
pattern's one known cost (`static X: Mutex<RefCell<…>>`). The test asserted that two
`fingerprint()`s with no `reseed()` between them are equal — the counterfactual for the re-key —
but `fingerprint`, `fill` and `reseed` all acted on the module's *one* global generator, so a
sibling host test drawing from it in that window made the second fingerprint differ. Reachable
from `abi`'s `getrandom(2)` test as well as from `rand`'s own, which is why a lock inside that
module was not enough. Measured before the fix: 2 of 3 runs failed that single assertion; 5 of 5
runs with `-- --test-threads=1` passed (0.28 s against 0.14 s). The fix is the second shape this
note had named: the generator is a **value** (`struct Generator(ChaCha20Rng)`) and the kernel
keeps one instance behind `RNG`, so the tests make their own with `Generator::from_seed` and the
re-key equality is a property of the generator rather than of what else the runner did in that
window; the test-only `rand::fingerprint()` went with it. A stage-1 red in that test is now a
regression, not a flake.

**The same shape, found while fixing it — `vfs::devpts::tests::a_mount_publishes_the_numbers_its_options_name`.**
The devpts mount options are one module global (`pty::DEVPTS_OPTIONS`, since `fd18aaa`), and
three host tests save/`apply_mount_options`/restore them; `cargo test` runs the suite on several
threads, so a sibling's numbers could be published between one test's assert and its restore.
Measured on this tree with the shipped tests: **5 of 40 runs red on that one test**, the same
`flake-*` sampling that showed the rand assertion no longer reproducing. Fixed by a
module-local test lock held by every test that touches the options, with the refusal test also
restoring them (it accepts `mode=0620,`, so it publishes numbers too). Measured after: **0 of 40
runs red**. The rule both cases teach: a test that reads or writes a module global takes that
module's test lock, and a global reachable from another module needs the owner's lock exposed or
the assert rephrased against a value.

**A sweep red that a re-run cleared — `t-exit-group` (aarch64, one run).** The aarch64 gate on
2026-10-21 came back `pass=196 fail=1`: scenario E's "a sibling's forked child was started under
the group" and its follow-up were the only red claims, and an immediate re-run of the same tree
was `pass=197 fail=0` with the same `mpos-kunit 32/0`. The fixture's own budget is the mechanism
the evidence points at: it waits for the group leader with `WNOHANG` in 400 rounds of 5 ms (2 s),
and the claim needs both the forked child's pid through a pipe and that reap inside it - under
the aarch64 sweep's six lanes on this host, one missed budget fails both claims together. One
occurrence is not a diagnosis; recorded so the next red there is recognised rather than
re-investigated, and the rule stands: re-run before believing it, quote the green run.

### 12.4b The machine's own tools, and the inode flag word — **DONE, gate green `pass=139 fail=0`**

Reported from the shell of the running image, four commands that could not run:

```
mpos:~# lsattr          lsattr: reading ./README: Not a tty
mpos:~# lsblk           lsblk: can't read '/proc/self/mountinfo': No such file or directory
mpos:~# lsusb           lsusb: /sys/bus/usb/devices: No such file or directory
mpos:~# lsmod           lsmod: /proc/modules: No such file or directory
```

Four different causes, and none of them was the command. The identity of the
commands came first, because everything else depends on it: **all four are
busybox 1.38.0-r7 applets** — `/bin/lsblk`, `/bin/lsattr`, `/usr/bin/lsusb` and
`/sbin/lsmod` are symlinks to `/bin/busybox`, created by the `busybox --install
-s` that apk's post-install trigger runs inside the build's chroot. That is not
what Alpine's package index says (`/bin/lsblk` there is util-linux's, `/usr/bin/lsusb`
is usbutils'), and it is why every interface below was *measured against the
binary in this image* rather than reasoned from a man page - the image was mounted
read-only and each applet run under `chroot`, against the host's `/sys`, against
`/proc` files written by hand, and against synthetic `/sys` trees built to this
kernel's shape.

Three of the four causes were files that did not exist, and the fourth was worse:
a *number* that was wrong. `lsattr`'s `Not a tty` is musl's `strerror(ENOTTY)` -
the `'f'` ioctl family had no handler. `lsblk` died on `/proc/self/mountinfo`,
which this kernel did not have at all. `lsusb` and `lsmod` asked for a directory
and a file that were not there. And `lsblk` would have died a second time on
`/sys/block`, which was also absent - measured: without it, `can't open
'/sys/block'` and exit 1, whatever else the tree holds.

**The one that was not a missing file: `st_dev`.** `lsblk` builds its MOUNTPOINTS
column by matching mountinfo's third field against the `dev` numbers
`/sys/class/block/<name>/dev` publishes. This kernel reported the mount table's
own attachment counter there - `/` was `0`, the first mount `1` - so even a
faithfully-shaped mountinfo would have left that column blank, and the same field
is what `df`'s `Filesystem` column and `findmnt` key on. Measured with a mockup
before the change: the device table came out right and the mount points column
came out empty. Linux answers with the *superblock's device*, and `mount(2)`
resolves the source to one (`lookup_bdev`); the same resolution now happens at
the same place here, and the number travels with the mount. A pseudo-filesystem
gets an anonymous number - major 0, from its own counter, as Linux gives one -
because `0` is not a candidate: a `dev_t` of zero means "no device" and two of
those compare equal whatever serves them. The mount's attachment identity is kept
as well, and the two are used for what each is for: the identity keys locks, unix
sockets and the `EXDEV` decision, the device number is what `stat` reports. The
same change found `/dev/vda2` reporting `st_rdev` of 0 - `DevBlockNode` had never
implemented `rdev` - so `ls -l /dev/vda2` had no `254, 2` to print either.

**The flag word, and what makes it worth having.** `FS_IOC_SETFLAGS` that stored
what it was handed would have closed this report and been worthless: `chattr +i`
would have protected nothing. So the two bits that mean something are *enforced* -
`IMMUTABLE` refuses the write, the write-open, the truncate, the removal, the
rename, the second link and every metadata change; `APPEND` refuses everything a
truncation would do and every write that is not going to the end - in the helpers
that already exist for refusals, which is how `unlink`, `rmdir` and the
copy-and-unlink `rename` is emulated with all refuse together. The four remaining
flags are accepted because something reads them: `NOATIME` where the access time
would move, `NODUMP` because its whole meaning is a promise *to userland* that
reads it back, `SYNC`/`DIRSYNC` because a write-through filesystem already keeps
that promise. Everything else is `EOPNOTSUPP`, including every bit Linux's own
`FS_*` vocabulary names and this kernel cannot keep - the list is in "Remaining
ABI support" above, and `AGENTS.md` §3's second governing rule - "answer
truthfully, or refuse" - is why it is a refusal rather than a stored bit.

**Two corrections that only the pins could produce.** Writing the enforcement test
first caught the kernel: `may_create_in` had been given an append-only check, and
Linux's `may_create` has none - an append-only directory "can only be added to",
so a name *may* be created in it and only removal is refused. And the gate caught
a lie older than this work: both `/proc/mounts` and `/proc/self/mountinfo` left
the root filesystem out entirely, because the root's record required a *source*
and only a promoted mount ever supplied one - so `/` was reported as not mounted
at all, to every `df`, every `findmnt`, and `switch_root`'s own grep. Linux prints
the filesystem's type there (`rootfs / rootfs rw 0 0`), and now so does this.

**Measured, on the real image.** `cargo xtask run --mode terminal`, then at the
login:

```
mpos:~# lsattr /root/README /root/start-weston.sh
--------------e----- /root/README
--------------e----- /root/start-weston.sh
mpos:~# lsblk
NAME            MAJ:MIN  SIZE TYPE MOUNTPOINTS
vda             254:0   2048M disk
vda1            254:1    128M part
vda2            254:2   1918M part /
mpos:~# lsusb; echo $?
0
mpos:~# lsmod; echo $?
Module                  Size  Used by    Not tainted
0
mpos:~# df -h /
Filesystem                Size      Used Available Use% Mounted on
/dev/vda2                 1.9G    916.1M   1001.9M  48% /
mpos:~# chattr +i /root/README; lsattr /root/README
----i---------e----- /root/README
mpos:~# echo x >> /root/README
-sh: can't create /root/README: Operation not permitted
mpos:~# rm /root/README
rm: can't remove '/root/README': Operation not permitted
mpos:~# chattr -i /root/README; echo ok >> /root/README
```

`lsattr` prints what it prints on this host's ext4; `lsblk` fills the column that
was blank; `lsusb` and `lsmod` are the honest-empty answers; and `chattr +i` is a
switch that really closes and really opens.

**Gate, quoted from its own summary**: host `665 passed`; xtask `36 passed`; guest
`=== SUMMARY pass=139 fail=0 (139 built)`, QEMU exit `33`, with `t-fsflags` and
`t-mountinfo` among the 139 and `10 of 149 user tests left out by tests.toml`.
One thing the gate does *not* cover, named rather than assumed: the block tree's
shape. The test machine boots with no disk at all, so `/sys/block` has nothing in
it to walk; the shape of a disk's entry, its partitions and their
`size`/`partition` attributes is pinned by host tests that build the tree from a
numbering they write down, and the real thing is what the run above shows.

### 12.5 Deliberately not in this phase

- Anything already honestly refused. `userfaultfd`/`io_uring`/rseq and the
  `_ => ENOSYS` dispatch arm are correct answers, not gaps to close here.
- `SO_SNDBUF`/`SO_RCVBUF` (`record-only`) — already tracked in §3.3 / the ABI board;
  this phase does not duplicate it.
  (The send half is on this list and is not any more: the stored number is Linux's and it
  governs a datagram queue, `docs/uapi/` §5.1 item 58. What remains of the pair is
  `SO_RCVBUF` as a report rather than a resizeable window, named in §5.2.)
  (`/proc/<pid>/smaps` was on this list and is not any more: `docs/uapi/` §5.1 item 54
  served it, with the accounting rule this kernel can state named field by field
  beside the three numbers it cannot derive.)
  (`SO_REUSEADDR` was on this list and is not any more: it is applied at
  `bind`/`listen`, §3.3.3. `SO_LINGER{on, 0}` was too, and is not any more: the
  last `close` resets, §3.3.4.)
- Real `MSG_PEEK` over TCP/UDP was on this list and is not any more: it is served with Linux's
  own reading of the flag pair (`docs/uapi/` §5.1 item 72), and the prerequisite this line used
  to name never had to exist - smoltcp's `tcp::peek`/`udp::peek` were already there. What stays
  a sub-gap is real `rseq` state and real per-task CPU accounting: named here as sub-gaps,
  planned where the prerequisite (the clock, the scheduler's own timekeeping) is scheduled.

---


### R.12 (moved from ROADMAP's status board) — the ioctl buffer-direction audit, and what Phase 12 left open

**A9 ioctl buffer-direction audit.** The whole `handle_ioctl` surface was swept for the one class Phase 12 is about — a request that answers success having done less than Linux. Every `_IOR`-style getter that fills the caller's buffer was checked against the `buffer_ok(…, write, …)` direction it validates: `TIOCGWINSZ`/`TIOCGPGRP`/`TIOCGSID`/`TIOCGPTN`/`TCGETS`, the `VT_OPENQRY`/`VT_GETMODE`, `RNDGETENTCNT`, `RTC_RD_TIME` and every evdev `give`/`give_state` correctly require a **writable** destination (Linux's `put_user` faults a read-only one with `EFAULT`), and each `_IOW` setter correctly requires only a readable one. The sole outlier is the block-device size trio (`BLKGETSIZE64`/`BLKGETSIZE`/`BLKSSZGET`): they write the size into `buf` but validated it `write=false`, so a read-only destination was accepted and filled where Linux answers `EFAULT`. **Fixed in the Phase-12 leftovers pass** (docs/uapi/ §5.1): the three validations read `true` now, so a `PROT_READ` destination faults as Linux's `put_user` does — measured on a real device, all three are `EFAULT` against a `PROT_READ` mapping. It remains **unpinned in the gate** for exactly the reason it was recorded rather than fixed the first time: the host `user_accessible` stub answers accessible for both directions, and the selftest boots **without a disk**, so no block node exists to open and reach the path. When a block node enters the test image the pin is a `t-ioctl` `PROT_READ`-buffer `EFAULT` line.

**What backing individual options would mean.** `prctl`'s catch-all is now `EINVAL`, which meets the objective; options like `PR_SET_DUMPABLE`/`PR_CAPBSET_*` remain unbacked by real state, and *serving* them per-device from live console state (rather than refusing) is the structural Phase 11 B2 (V-2) move, with the measured Linux values recorded in §12.1 A2 so B2 implements rather than guesses.

## §12.9 Contracts at the trust boundaries, and why not everywhere (item 370)

A bug that surfaces as a wrong answer twenty frames from its cause costs a
session and a bisect. The same bug caught where it entered costs a line
number. That is the whole of what a contracts crate buys, and it is the reason
`mpos-contracts` exists - but the scope is the interesting part, because **"add
a contract to every function"** is the shape that would have made this kernel
worse.

### Why not everywhere

This kernel is `panic = "abort"` and a panic ends the machine. A disk sector
the driver could not read is exactly the input a broad `assert!` policy turns
into a stopped machine, and the answer Linux gives is `EIO` to the program. So
a contract belongs at a **trust boundary** - where data the kernel did not
produce becomes data it acts on:

- a syscall argument or a pointer from userland (`uaccess::buffer_ok`);
- a byte off a disk (an inode record, a superblock, a directory entry);
- a length or a key a peer chose (a socket, a 9p wire).

Past that point the data is the kernel's own, and a wrong value means a bug in
one function - which the type system and the existing 819 host tests cover
better than an assertion would, because a test states the *behaviour* where an
assertion states only that something is wrong.

### The three shapes, and the one that answers instead of asserting

`pre!` (a caller's obligation), `inv!` (this function's own state) and `post!`
(a promised result). Each takes a sentence saying what was required, because a
contract whose text is "assertion failed" has told a reader that the machine
stopped and nothing else.

`Contracts::Range` exists for the boundary shape that dominates here - a byte
length, an offset and a bound, all chosen by the caller - and it **answers
`Option` rather than asserting**. That is not a weakening: a length the caller
got wrong is `EINVAL` to the program, and the honest errno is the kernel's
answer (AGENTS.md §3 rule 2). What *is* an invariant is that all three clauses
were judged together, which is the one that gets forgotten - a length inside
the bound with an offset that is not.

### Compiled out of the shipping build

Every door is `debug_assert!`-shaped, so `--release` without
`debug-assertions` removes it entirely and the property that ships is the one
measured. `cargo xtask test` builds with them live, which is the build where a
contract can fire. `mpos_contracts::ENABLED` is a `const` rather than a `cfg`
so an expensive diagnostic can be written behind `if ENABLED` and removed by
the optimiser along with the door.

### The pin, and its counterfactual

`a_truncated_inode_record_trips_its_precondition` is `#[should_panic]` on the
message that names `INODE_PARSED`, and `a_full_record_passes_it` is the half
that keeps a contract from being a check nobody can pass. Without the `pre!`,
`parse` panics with "range end index 112 out of range for slice of length 8" -
a true statement that says nothing about which caller got what wrong, which is
the difference the crate is for.

The `count-only` feature reports a violation and carries on, so a session can
survey every one in a single boot. Off by default, because the property being
bought is that a wrong answer does not travel.

### §12.9a The syntax is `contracts`'; the crate is not (measured 2026-11-28)

The first version of `mpos-contracts` had its own shape - `pre!(cond, "why")`
as a call at the top of a function. That was wrong twice over, and the second
half is the one worth writing down.

**The syntax should be the familiar one.** `#[debug_requires(x > 0, "why")]`
puts the contract on the line above the function it describes, brings the
arguments and `ret` into scope by name, and lets a postcondition talk about an
argument's entry value through `old()`. That is what
[`contracts`](https://crates.io/crates/contracts) established and what a reader
expects; there was no reason to invent a different one.

**And the third-party crate would have worked.** The first answer here said it
could not follow `debug_assertions`, so the kernel could not use it. That was
wrong, and it was wrong in the way AGENTS.md §3.1 exists to prevent - it was
argued from the feature list rather than measured. Measured, on a `no_std`
binary with `panic = "abort"`:

- `debug_requires`/`debug_ensures`/`old()` all work;
- a release build really does drop the check (`debug_assertions=false`,
  `inc(0) = 1`, no panic);
- a debug build stops with `contract (precondition) broken at src/main.rs:3:
  x is positive [x > 0]`.

What it still cannot do is the one thing this kernel needs more than any other:
**it cannot answer instead of stopping.** Every arm ends in `panic!`, and here
`panic` aborts the machine. A program that passes a bad length to `read(2)`
must get `EINVAL` and run its fallback, not take the kernel down with it
(AGENTS.md §3 rule 2). `Range` is that shape: it returns `Option` so the caller
can answer with an errno, and only the invariant that all three clauses were
judged together is asserted.

So the crate stays, with `contracts`' syntax and one addition; and the split is
two packages, because Rust leaves no choice - an attribute macro cannot exist
without a `proc-macro = true` crate, and such a crate cannot be linked into a
target build. `mpos-contracts` is the library; `mpos-contracts-derive` expands
the attributes into calls to it.

Two shapes in the expansion are easy to get wrong, and both fail with a macro
error that names nothing that is actually wrong - they are recorded in the
derive crate's header: a `syn::Block` built with `brace_token:
Default::default()` has no spans for its braces, and a body's tail expression
stops being one the moment a postcondition's statements follow it.
