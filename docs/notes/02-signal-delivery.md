# §2 Phase 2: Signal Delivery (High Priority) — **DONE**, with three named remainders

Part of the split `docs/notes/` evidence library — routing for every `§N.M` pointer is in
[index.md](index.md). Section numbers are unchanged from the original `NOTES.md`.

## Phase 2: Signal Delivery (High Priority) — **DONE**, with three named remainders

Signals are now delivered to installed handlers, not just recorded. A signal that a process catches builds an `rt_sigframe` on the user stack, redirects the return into the handler, and resumes the interrupted code when the handler returns …

### 2.1 Signal Frame Delivery — policy in `src/syscall/linux/proc.rs`, layout in `arch/<arch>/signal.rs`

**Both machines' frames are the machine's since §13.2's Stages 2/3b**: x86_64's in `src/arch/x86_64/signal.rs` and aarch64's in `src/arch/aarch64/signal.rs`. Both now carry the interrupted floating-point state, and the ABI puts it in a …

### 2.2 Signal Mask Enforcement — implemented

`rt_sigprocmask` records the mask and delivery skips blocked signals (`take_deliverable_siginfo`, `deliverable`), which stay pending until unblocked; the unblocking syscall's own return is what runs them. `rt_sigreturn` puts the …

### 2.3 Signal Queue / siginfo — implemented

Each pending signal carries a `SigInfo` record (index into a `[SigInfo; SIGNALS]` slot table on the task — correct for the non-queued standard signals 1..=31 this kernel names). `kill`/`tgkill` deliver `SI_USER` with the sender's pid/uid …

### 2.4 Verification

`user/abitest/src/bin/t-signal-delivery.rs` runs a handler end-to-end in QEMU: it asserts the handler fires once and the interrupted `kill` resumes with its own return (2.1); that a blocked signal is held, reported pending by …

### 2.5 Interruptible waits, and `VMIN`/`VTIME` — implemented

A blocking read of a terminal is the wait almost every interactive program sits in, so its two rules are the two most expensive ones to get wrong.

_Anchors:_
- `SIGCONT` each left the read blocked for its full watchdog. So
- `t-wait-eintr` (a blocked `wait4` and `waitid` both end with `EINTR`, handler

### 2.6 Who may signal whom — **DONE** (2026-10-21; `SIGCONT`'s session door 2026-10-27)

**Why**: the `kill` family delivered whatever it was asked to. There was no uid rule and no `CAP_KILL` question anywhere in `src/sched/runtime/`, so a process that had dropped to another user could signal a root process — and the new …

_Anchors:_
- `become_session_leader` all existed (§13.12's getty is their user), so the

### 2.7 A child inherits its parent's dispositions — **LANDED** (2026-10-21)

Every process here used to start at `SIG_DFL`: `fork`/`clone` built the child's `Actions` from `default()` whatever the parent held. POSIX and Linux copy the table. The divergence was visible the day `clone3` landed (§6.10): its …

### 2.8 The kernel itself generates `SIGPIPE` — **LANDED** (2026-10-21)

Every signal this file has described so far was sent by a *task* (`kill`, `sigqueue`, a terminal's line discipline). `SIGPIPE` is the one the kernel generates from inside a syscall, and the difference is observable: Linux raises it during …

### 2.9 The kernel sends the signal a dying parent's child asked for - `PR_SET_PDEATHSIG` (LANDED 2026-10-23)

The option was one of the ones the `prctl` catch-all refused with `EINVAL` (the honest answer for an option nothing backs), and it is the last of that family with real state behind it: the value is read by the **exit path**, not by a …

### 2.10 `kill(-1)` is every process, and a group send is one copy per process (LANDED 2026-10-25)

Two divergences lived in the same two doors, and one measurement found both. `kill(-1)` answered the **caller's own process group** — a different set entirely, so a sibling that had made itself a group leader of its own was never reached — …

### 2.11 A POSIX timer belongs to the thread group (LANDED 2026-10-29)

The timer table lived on the **task**, and that one fact answered three questions wrong. A timer a worker thread created died with the worker; its expiry was queued on the task that created it rather than the process; and a `fork`'s child …

### 2.12 A process-directed signal goes to a thread that may take it (LANDED 2026-11-04)

Every process-directed door named one task and one task only, and it was the *wrong* task whenever the leader happened to be blocking that signal. This is the mechanism behind item 193's shutdown stall (`docs/notes/` §7.4h's still open …

_Anchors:_
- `send_signal_info` never looks at `task.blocked`, because a mask is a

### 2.13 A handled signal waits for a system call — **CLOSED ON BOTH MACHINES**

(aarch64 2026-11-12, x86_64 2026-11-13)

#### How it was closed on aarch64 — 2026-11-12

**The decision the whole fix turns on.** The syscall return was never the only *moment* a whole register file exists. It was the only moment this kernel had **built** one into the ABI's 27/34-word form. An interrupt taken from a program …

