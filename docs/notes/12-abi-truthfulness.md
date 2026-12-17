# §12 Phase 12: ABI truthfulness — **AUDIT DONE, NOTHING FIXED**

Part of the split `docs/notes/` evidence library — routing for every `§N.M` pointer is in
[index.md](index.md). Section numbers are unchanged from the original `NOTES.md`.

## Phase 12: ABI truthfulness — **AUDIT DONE, NOTHING FIXED**

Phase 11 is about *who names whom*: the shape of the tree, with no user-visible defect. This phase is the other half of the review question every change here gets asked (`AGENTS.md` §6): *is that Linux's answer, or a shape that looks like …

_Anchors:_
- The audit method mirrors §11.0 — reproducible, and worth re-running: grep every syscall and
- - **The board is not currently green.** `AGENTS.md` §3 records the working tree's in-flight tty

### 12.0 The dependency direction this phase assumes

No new dependency design: the target layering is already recorded in §11.2 and mirrored in `ARCHITECTURE.md` §9, and this phase works *within* it, not against it. The two rules that matter for the fixes below are the ones §11.2 states …

### 12.1 Group A — silent success on a question Linux refuses

Purely narrowing changes with a clear Linux answer; each is "refuse honestly", the cheapest and lowest-risk kind, and the most direct violation of §4. Land with a host test and a probe.

_Anchors:_
- - **vt family sweep (`vt_ioctl`, `'V'`) — `VT_SENDSIG` fixed, `ENOTTY` (measured).** Probed on a current console: `VT_SENDSIG` (0x04) → `ENOTTY` (the command …
- - **Flag-word audit (the A4 `signalfd` discipline, applied kernel-wide).** Swept every flag-bearing syscall for a silently-ignored or unvalidated flag bit …
- - **`madvise` advice-vocabulary audit (the same discipline, applied to a small-integer selector rather than a flag word).** `handle_madvise` acted on …
- - **`memfd_create` flag-vocabulary gate.** `handle_memfd_create` validated only the name and looked just at `MFD_CLOEXEC`, creating the descriptor for **any** …
- - **`getrandom` flag-word gate.** `handle_getrandom` discarded `flags` entirely (`_flags`) and filled the buffer for any flag word — an unknown `GRND_*` bit …
- - **`open` honours `O_NOFOLLOW`.** The bit was not defined anywhere in the tree, so `openat(path, O_NOFOLLOW)` silently dropped it and `open_opt` followed the …
- `t-prctl` `=== PASS`. Only the catch-all `_ => 0` half is deferred, below.
- **Deferred with its prerequisite named (not attempted blindly):**

### 12.2 Group B — accepted, but the full contract is not implemented

These need a real behaviour, not just a refusal, so each carries more risk: a narrowing change sends the caller down a path it would not otherwise take. Confirm on Linux first; land with a conformance program.

### 12.3 Group C — rationale comments that no longer describe the code

Cosmetic to a caller, but they mislead the next reviewer, so fix in the same commits as the behaviour they describe:

_Anchors:_
- - The `getpriority`/`setpriority` and `vhangup` "Done" lump in §1.3 — split out of the `Done` row

### 12.4 Order

1. **Restore the green gate.** Fix `t-tty-eintr`'s two test-side expectation bugs — `AGENTS.md` §3 already states the kernel's answers (`EINTR`, 3 bytes) are the measured Linux ones and the test compares against `-lin::EINTR` (`+4`) and …

### 12.4a Root cause of the step-1 block — `t-tty-vtime` (diagnosed, fix designed)

Measured on the current tree: the guest suite reaches 115 verdicts and stops inside `t-tty-vtime`, right after `ok: VMIN=2/VTIME=5 is accepted` — it never reaches a `=== SUMMARY`. `t-tty-eintr` now PASSes (the two expectation bugs …

### 12.4a The last two reds closed: `/dev/dsp` and the DHCP answer — **DONE, gate green `pass=136 fail=0`**

**Latest measured gate (2026-11-12, the handle pair's refusal §6.140):** stage 1 `1283 tests, 0 failed` (72.22 s - the +1 is `name_to_handle_at_takes_three_bits_and_refuses_the_rest`); x86_64 `pass=302 fail=0 (302 built)`, `mpos-kunit 35 …

_Anchors:_
- **Measured gate before it (2026-11-12, `fadvise64`'s order §6.139):** stage 1 `1282 tests, 0 failed`
- **Measured gate before it (2026-11-12, `readahead`/`sync_file_range` §6.138):** stage 1
- **Measured gate before it (2026-11-12, `/proc/<pid>/timers` §6.137):** stage 1 `1278 tests, 0 failed`
- **Measured gate before it (2026-11-12, `/proc/<pid>/auxv` §6.136):** stage 1 `1276 tests, 0 failed`
- **Measured gate before it (2026-11-12, `/proc/<pid>/io` §6.135):** stage 1 `1275 tests, 0 failed`
- **Measured gate before it (2026-11-11, `/proc/<pid>/wchan` and the sweep's root size §6.134):** stage 1
- **Measured gate before it (2026-11-11, `read`/`write`'s judgement order §6.133):** stage 1 `1269 tests,
- (`build/test-lane-x86_64-1/serial.log`, and the aarch64 lane's own log). Against the pre-§6.133 kernel

### 12.4b The machine's own tools, and the inode flag word — **DONE, gate green `pass=139 fail=0`**

Reported from the shell of the running image, four commands that could not run:

_Anchors:_
- ABI support" above, and `AGENTS.md` §3's second governing rule - "answer

### 12.5 Deliberately not in this phase

- Anything already honestly refused. `userfaultfd`/`io_uring`/rseq and the `_ => ENOSYS` dispatch arm are correct answers, not gaps to close here. - `SO_SNDBUF`/`SO_RCVBUF` (`record-only`) — already tracked in §3.3 / the ABI board; this …

### R.12 (moved from ROADMAP's status board) — the ioctl buffer-direction audit, and what Phase 12 left open

**A9 ioctl buffer-direction audit.** The whole `handle_ioctl` surface was swept for the one class Phase 12 is about — a request that answers success having done less than Linux. Every `_IOR`-style getter that fills the caller's buffer was …

_Anchors:_
- **What backing individual options would mean.** `prctl`'s catch-all is now `EINVAL`, which meets the objective; options like `PR_SET_DUMPABLE`/`PR_CAPBSET_*` …

## §12.9 Contracts at the trust boundaries, and why not everywhere (item 370)

A bug that surfaces as a wrong answer twenty frames from its cause costs a session and a bisect. The same bug caught where it entered costs a line number. That is the whole of what a contracts crate buys, and it is the reason …

### Why not everywhere

This kernel is `panic = "abort"` and a panic ends the machine. A disk sector the driver could not read is exactly the input a broad `assert!` policy turns into a stopped machine, and the answer Linux gives is `EIO` to the program. So a …

### The three shapes, and the one that answers instead of asserting

`pre!` (a caller's obligation), `inv!` (this function's own state) and `post!` (a promised result). Each takes a sentence saying what was required, because a contract whose text is "assertion failed" has told a reader that the machine …

### Compiled out of the shipping build

Every door is `debug_assert!`-shaped, so `--release` without `debug-assertions` removes it entirely and the property that ships is the one measured. `cargo xtask test` builds with them live, which is the build where a contract can fire. …

### The pin, and its counterfactual

`a_truncated_inode_record_trips_its_precondition` is `#[should_panic]` on the message that names `INODE_PARSED`, and `a_full_record_passes_it` is the half that keeps a contract from being a check nobody can pass. Without the `pre!` …

### §12.9a The syntax is `contracts`'; the crate is not (measured 2026-11-28)

The first version of `mpos-contracts` had its own shape - `pre!(cond, "why")` as a call at the top of a function. That was wrong twice over, and the second half is the one worth writing down.

_Anchors:_
- (AGENTS.md §3 rule 2). `Range` is that shape: it returns `Option` so the caller


## §12.10 What a descriptor that is not a file says it is — the pipe and the socket (item 462)

**The report.** `cargo r` in the guest answered a warning instead of a build:

```
warning: failed to connect to jobserver from environment variable
`CARGO_MAKEFLAGS="-j --jobserver-fds=3,5 --jobserver-auth=3,5"`: file descriptor
3 from the jobserver environment variable value is not a pipe
```

The build then succeeded, which is why it read as noise. It is not: cargo's
jobserver client fstats the descriptors `CARGO_MAKEFLAGS` names and requires
`S_ISFIFO` of them, so the machine was telling its own build tool that the two
ends of a pipe were regular files.

**Measured.** A throwaway initramfs whose `/init` runs the probe
(`docs/notes/probes/probe_desc_mode.c` for the host half; the guest half is the
same shapes through raw `syscall`, `fstat` into a 144-byte record):

| descriptor | this kernel, before | the host |
|---|---|---|
| anonymous pipe | `0o100644` - **`S_IFREG`** | `0o010600` - `S_IFIFO|0600` |
| `socketpair` end | `0o100644` - **`S_IFREG`** | `0o140777` - `S_IFSOCK|0777` |
| `/dev/null` | `0o020666` | `0o020666` |
| ordinary file | `0o100644` | `0o100644` |

So the type tag was right for every node with a *name* and wrong for both
anonymous families - which is exactly the line the code draws.

**The cause.** `vfs::pipe::pair_ends` minted both ends of an anonymous pipe with
`kind: NodeKind::File`, and its own comment claimed Linux answers `File` there
and `S_IFIFO` only for a FIFO opened through a name; `DuplexEnd::metadata` did
the same for a `socketpair` half, with a comment saying the vocabulary had "no
better word". Measured, Linux's `pipefs` inode *is* `S_IFIFO|0600` and any socket
descriptor is `S_IFSOCK|0777` (a *name* a socket is bound to carries the umask's
answer, `0o140755` - the one row that matches this kernel's `Socket` default).
With `kind: File` the stat door's `mode_of` formatted `S_IFREG|0644` for both.

**The fix.** The anonymous pair is `NodeKind::Fifo` with a per-end `mode` of
`0o600`, and a FIFO's own ends carry `0` so their name's word is what stands
(`Channel` has no mode of its own yet - the divergence below). `DuplexEnd`
reports `NodeKind::Socket` and `mode()` `0o777`. Nothing new polices anything:
`reported_mode` already passes a node's nonzero `mode()` through without
claiming `keeps_modes`, so a pipe still answers "not policed" to `may_as` and its
reads and writes are its handler's business, not a permission check's.

**After.** The same guest probe: pipe `0o010600`, `socketpair` `0o140777`,
`/dev/null` and the ordinary file unchanged.

**Why it mattered beyond the warning.** Every `S_ISFIFO`/`S_ISSOCK` reader was
misled: cargo's jobserver could never connect (so a build script that spawns
`rustc` shares no tokens), `test -p`, `find -type p` and the `tar`/`zstd` stdin
checks all read a pipe as an ordinary file, and `ps`/`lsof` typed descriptors
wrong.

**Pins.** Host `vfs::pipe` tests `a_pipe_is_a_fifo_with_the_missing_permissions`
(kind, mode, and that a pipe is still *not* policed) and
`a_socketpair_end_is_a_socket`; the guest's `t-fstat` grew six claims - a pipe
is `S_IFIFO` and `0600`, a socketpair end is `S_IFSOCK` and `0777`, each with its
own "the call succeeded" - and the probe above is the instrument both numbers
came from. The claims are the vfs's, so both machines run `t-fstat`; this round's
gate was x86_64.

**Named divergence.** A *named* FIFO's **descriptor** still reports the kind
default `0o010644` rather than the mode its name carries: `Channel` has no mode
to hand its ends (`mode: 0`, so `reported_mode` defers to the kind), and `stat`
of the name - the node's own word - is unaffected. That one is the code's shape
rather than a measurement of this round: the guest's root refuses `mknodat` for
*every* type (`S_IFIFO`, `S_IFCHR`, `S_IFSOCK` and `S_IFREG` all answer `EINVAL`
there, in an initramfs boot), which is its own question and not this entry's.

Gate `build/gate-desc-mode2.log`: `cargo xtask test --arch x86_64` `PASS 389
programs, 6 lanes, kunit 528/0` in 56 s; `cargo xtask clippy` within the ratchet;
both kernel targets build; both fmt workspaces clean. (This round's first sweep
read 90 s against the previous 60 s and the rerun 56 s - the host carrying this
round's own guests, the same reading §10.17 records.)

## §12.11 A pty's peer through its master: TIOCGPTPEER (item 467)

The terminal emulator **alacritty** started inside weston-terminal exited before drawing
anything with `Error: Os { code: 25, kind: Uncategorized, message: "Not a tty" }`. A
headless-weston reproducer (`weston --backend=drm -- weston-terminal --shell=...`, the
shell writing its transcript to a file) showed the process had a real pty slave -
`tty` answered `/dev/pts/7`, `stty -a` worked - and strace put the failure on one call:

```
ioctl(25, TIOCGPTPEER, 0x80102) = -1 ENOTTY (Not a tty)
```

`0x80102` is `O_RDWR | O_NOCTTY | O_CLOEXEC`. Rustix's pty setup (and alacritty's) opens
the slave through its master with `TIOCGPTPEER` instead of `TIOCGPTN` + `open("/dev/pts/N")`;
the kernel had no arm for `0x5441` (`_IO('T', 0x41)`), so it fell to the generic
`ENOTTY`. Alacritty read that as its terminal not being a tty.

**Measured on Linux 7.2.14** with `docs/notes/probes/probe_ptpeer.c` (host output, same
shape run in the guest after the fix):

| request | Linux | mpos before |
|---|---|---|
| locked master, `O_RDWR` | `-1 EIO` | `-1 ENOTTY` |
| locked master, `O_PATH` | fd, `F_GETFL=0x200000` | `-1 ENOTTY` |
| unlocked, `O_RDWR\\|O_NOCTTY\\|O_CLOEXEC` | fd, `F_GETFL=0x80002`, `FD_CLOEXEC=1` | `-1 ENOTTY` |
| unlocked, `O_RDONLY` / `O_WRONLY` | fd, `F_GETFL=0` / `1` | `-1 ENOTTY` |
| slave name chmod 000 | fd (permissions not consulted) | - |
| `readlink /proc/self/fd/N` | `/dev/pts/N` | - |
| on the slave fd | `EIO` | `ENOTTY` |
| on a pipe / a regular file | `ENOTTY` | `ENOTTY` |
| on a closed fd | `EBADF` | `EBADF` |

The host answers say the call is a sibling of `open("/dev/pts/N", flags)` rather than a
permission-checked path walk: the flags become the new description's access mode, status
and `FD_CLOEXEC`; `O_NOCTTY` and `O_CLOEXEC` are spent at the open as `F_GETFL` (host
reports `O_CLOEXEC` back in `F_GETFL` on this kernel, mpos's `SPENT_AT_OPEN` strips it -
the one pre-existing F_GETFL divergence this path inherits); the label is `/dev/pts/N`; a
locked pair refuses until `unlockpt` except for `O_PATH`; and a pty slave that is asked
for its own peer is `EIO`, while anything not a pty is `ENOTTY`.

**The fix** is the `0x5441` arm in `src/syscall/linux/fs/ioctl.rs`. It takes the master's
pair, checks the lock unless `O_PATH` is set, builds the same `PtySlave` node devpts
serves, installs a `File` for it, and records the access mode, the status/born flag word,
`FD_CLOEXEC`, the non-blocking bit (`sync_nonblocking`) and the `/dev/pts/N` label/device
by the same rules a path open uses. `vfs::pty::Pty::locked` is visible to the syscall
layer so the lock check is the pair's own answer, not a second copy.

**After**: `alacritty -e /bin/true` under weston-terminal on the weston DRM backend logs
`RC=0` and no error (previously `Error: Os { code: 25, ... }`, rc=1). The new pin
`user/tests/src/bin/drivers/t-ptpeer.rs` (built for both the host and the guest, run by
the guest with `MPOS_ON_HOST` unset) carries all 14 claims of the table: locked/`O_PATH`,
unlocked flags and `FD_CLOEXEC`, `TCGETS`, `/proc/self/fd` naming the peer, the peer's
wiring to the master's typed bytes, `chmod 000` still opening, slave `EIO`, pipe
`ENOTTY`, closed `EBADF`. It passes on the host's Linux and in the guest.

Gate `build/gate-ptpeer.log`: host unit tests 1795/0, `cargo xtask test --arch x86_64`
`PASS 390 programs, 6 lanes, kunit 528/0` in 116 s, `cargo xtask clippy`
within the ratchet, both kernel targets build, both fmt workspaces clean.

## §12.12 A wait's temporary signal mask was ignored, so foot never closed after `exit` (item 471)

Running `weston`, then `weston-terminal`, then `foot` inside that terminal on mpos and typing
`exit` + Enter left foot blocked in `epoll_pwait` while the host closed it as expected. The
guest's child `sh` was a zombie (`PPid` foot), and foot's `/proc/<pid>/status` showed SIGCHLD
in both `SigPnd` and `SigBlk`: foot blocks its handled signals and passes a temporary mask to
`epoll_pwait`, the classic race-free `epoll_pwait` shape. The kernel ignored the mask with the
comment "signals delivered on the way out of a syscall rather than by interrupting one" - so
the child's SIGCHLD stayed blocked, its handler never ran, and the wait never saw a deliverable
signal.

**Measured on the host Linux (7.3.6)** with `docs/notes/probes/probe_pwait_mask.c` and
`probe_pselect6_mask.c`: while the caller's mask blocks SIGUSR1 and the wait's temporary mask
is empty, the handler runs *before* the call returns (`handler ran sig=10 usr1_blocked=1`),
`epoll_pwait`/`pselect6` return `-1`/`EINTR`, and the caller's mask is still blocking SIGUSR1
afterwards (`usr1_blocked_after=1`). The handler's frame therefore carries the **saved original
mask**, not the temporary one, and `rt_sigreturn` restores it.

**The fix** adds a per-task saved mask (`saved_blocked`, `temporary_blocked`) and three scheduler
doors - `set_temporary_blocked`, `delivery_blocked` and `restore_temporary_blocked` - used by
all the ABI calls whose `sigmask` argument swaps the blocked set for a wait: `epoll_pwait`,
`epoll_pwait2`, `ppoll`, `pselect6`, and `rt_sigsuspend`. The wait runs under the substitute
mask; a signal that becomes deliverable ends it with `EINTR`; the syscall gate restores the
saved mask after `deliver_signal`, while `build_frame_at` saves the original mask in the
handler frame and `set_current_blocked` clears the temporary flag. `wait_sigmask` validates the
8-byte `sigset_t` and `sigsetsize` (only when a non-null mask is named), and `pselect6` reads
the `{sigmask, sigsetsize}` pair its sixth argument names.

**After**: the exact `weston` + `weston-terminal` + `foot` repro closes foot after `exit`; the
`t-epoll` claims "epoll_pwait's temporary mask unblocks a handled signal and yields EINTR" and
"the caller's own mask is restored after the handler returns" print `ok:` on the host Linux and
in the guest (`setup true, call -1, errno 4, ran false->true`). Gate `build/gate-pwait-mask.log`:
host 1798/0, x86_64 `PASS 390 programs, 6 lanes, kunit 528/0` in 84 s, `cargo xtask clippy`
within the ratchet, both kernel targets build, both fmt workspaces clean.
