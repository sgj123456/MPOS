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

