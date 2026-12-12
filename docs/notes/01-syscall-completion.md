# §1 Phase 1: Syscall Completion — **DONE**

Part of the split `docs/notes/` evidence library — routing for every `§N.M` pointer is in
[index.md](index.md). Section numbers are unchanged from the original `NOTES.md`.

## Phase 1: Syscall Completion — **DONE**

The POSIX completion set landed: epoll, timerfd, the `*at` relatives and modern file forms, the identity/capability family, scheduling, memory advice, and the machine-level calls — every one implemented per its man page, with flag values …

### 1.1 epoll (Critical) — implemented in `src/vfs/epoll.rs`

Beyond the plan: level and edge trigger (`EPOLLET` with dip tracking), one-shot (`EPOLLONESHOT` with MOD re-arm), `EPOLLEXCLUSIVE` vocabulary, `ELOOP` cycle detection for epoll-on-epoll, `EPERM` for regular files, close-time entry reaping …

_Anchors:_
- `EPOLLHUP` and nothing else (§7.2), so a pipe that stayed quiet about its

### 1.2 timerfd (High) — implemented in `src/vfs/timerfd.rs`

Beyond the plan: an O(1) interval expiry (division, not a loop), a saturating expiration counter, and the `TFD_TIMER_CANCEL_ON_SET` registry the `clock_settime` handler walks — the first read after a set answers `ECANCELED` and consumes the cancellation (measured on the host, `probe_timerfd_clock_was_set.c`; the second read is `EAGAIN`), and a wall-absolute arm's deadline is re-derived under the new anchor (2026-12-12, `§6.97`).

### 1.3 Other Missing Syscalls — done, 67 of 68

---

### 1.4 The inventory's own invariant, re-measured — **it was false** (2026-11-12)

**What was claimed.** `docs/uapi/index.md` states the rule beside a one-line generator: extract `pub const NAME: u64 = N` from `nr_x86_64.rs`, keep the names that appear as `nr::NAME` in the dispatch, and *"what matters is arms = rows: a …

_Anchors:_
- `**293**` arms and `**251**` §1.0 rows, and neither number was true. Comparing names rather than
- `what: "`sync_file_range` has a dispatch arm but no §1.0 row"`.

### 1.5 The same blindness, twice more: the fuzz workspace and `cargo fmt`

§1.4 recorded a document that stated its own invariant beside a check nobody ran. Two more instruments turned out to have the same shape, found the same week by asking of each "what would make this go red?":

_Anchors:_
- **Rule, and it is §1.4's rule generalised:** for every convention this repository states, the

### 1.6 The same blindness a fourth time: `cargo clippy`, and no stage ever ran it (2026-11-13)

§1.4 and §1.5 found three instruments nobody pulled: a `docs/uapi` inventory, the `fuzz/` workspace, and `cargo fmt --check`'s view of that workspace. The fourth was found the same way it always is - by asking, of `AGENTS.md` §2's list …

_Anchors:_
- **`cargo fmt --check` arrived with it**, as the same step, because it is 1.5-1.8 s and §1.5 had paid

### §1.6a The ratchet's first harvest: zero warnings on `x86_64-unknown-none` (2026-11-27)

The ratchet in §1.6 was written when the tree carried 162 diagnostics on `x86_64-unknown-none` and 168 on `aarch64-unknown-none`. A pass over the machine-only warnings took both arms down without touching a constant upward:

