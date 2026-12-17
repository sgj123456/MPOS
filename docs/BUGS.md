# Known bugs

**The one place a bug is looked up.** `docs/ROADMAP.md` says what the kernel *is* and
what is next; this file says what is **broken or missing in it**, with the evidence
pointer for each. A question of the form "what bugs are left?" is answered by reading
this file, not by grepping the tree: the tree has 76 open-defect markers spread over 43
files, and a grep finds neither the ones that were fixed nor the ones whose statement is
in a note rather than a comment.

`docs/notes/` stays the authority for *why* a defect exists (the probes, the
counterfactual, the load). A row here carries the pointer; it never re-argues it.

---

## How to read a row

| field | meaning |
|---|---|
| `ID` | `BUG-NNN`, unique, **never reused** — a fixed bug keeps its row, marked fixed, so an old pointer still lands |
| `<counterfactual or evidence>` | the measurement that proves the defect (or a note that none exists) |
| `fix order` | `now` = cause and mechanism are known and measurable; `next` = cause is known, cost or prerequisite is not; `blocked` = a named prerequisite must land first; `unknown` = the cause is not localised |
| anchor | `file:line` where the defect's own statement lives — the registry gate keeps it real |

**A row that says `unknown` is not a bug that is being ignored.** It is one that has a
measurement and no mechanism, which is the honest state of the hardest one here
(`BUG-010`).

---

## The list

### Unknown cause — measured, mechanism not localised

| ID | What is broken | Evidence | Fix order | Anchor |
|---|---|---|---|---|
| `BUG-010` | An x86_64 **kernel-mode** **jump to address zero** (supervisor instruction fetch at 0). Eighteen diagnostics have excluded: the switch-resume contract, three registers, the GOT (0 zero entries of 1226), five vtables, the task body's fat pointer, the signal-frame buffer, and a stack paint. The fault is a `ret` to a zero with the *saved* `rsp` wrong, inside `with_table`'s critical section. Does not reproduce on demand. | `docs/notes/08-security-hardening.md` §8.0.20 (item 339) | unknown | `docs/notes/archive/roadmap-history.md:1855` |
| `BUG-012` | `t-mmap-count` (65 530 placements) **stalls a 6-lane aarch64 sweep**: `=== RUN t-mmap-count` then no output for 90 s. Green alone (2/2 runs). Reproduces on a **baseline kernel with none of the current branch's changes**, so it is not a regression of any single commit. | This round's gate runs (`build/gate-robust4.log`, baseline `build/gate-baseline-a64b.log`) | unknown | `docs/BUGS.md` (this row) |
| `BUG-011` | `rseq::tick` calls `read_user` from **interrupt context**. `read_user`'s contract has not been audited against that context (it may take a lock or fault a page). Never observed to fail; named as un-audited, not as broken. | the end of item 339 in `docs/ROADMAP.md` | next | `docs/notes/archive/roadmap-history.md:1913` |

### Clear cause, clear fix — the ones to do first

| ID | What is broken | Evidence | Fix order | Anchor |
|---|---|---|---|---|
| `BUG-013` | The **global allocator still panics on OOM**, which ends the machine: a user-steered `Vec` growth with no `try_reserve` path is a whole-machine stop. A demand-paged fault with no frame answers the OOM kill now; the allocator does not. The named remainder is "fallible collections end to end". | `docs/notes/08-security-hardening.md` §8.0.5, §8.0.1 | now | `src/kernel_services.rs:347` |
| `BUG-001` | A mapped page whose `read_at` **fails** (EIO) ends as **`SIGSEGV`**, where Linux sends `SIGBUS` with `BUS_OBJERR`. The fix is a third `PageFetch` variant for the I/O case; `BeyondEnd` is the wrong row (its `si_code` is `BUS_ADRERR`). | `src/vfs/filepages.rs` on the refusal; no pin | now | `src/vfs/filepages.rs:128` |
| `BUG-002` | `get_robust_list(pid)` **answers only about the caller**: a sibling's tid is `ESRCH`, and a worker naming its leader gets the *caller's* head. Every other pid door resolves the number through the namespace; this one compares against `current_tgid`. | `src/syscall/linux/abi.rs` | now | `src/syscall/linux/abi.rs:3539` |
| `BUG-008` | `RENAME_WHITEOUT` on **ext4** answers `EOPNOTSUPP`, and the stated reason ("ext4 has nowhere to put `i_rdev`") **stopped being true** when device nodes became storable. Ramfs already serves it (`ramfs.rs:1537`); ext4 has no `whiteout_rename`. | `src/syscall/linux/fs/file.rs`; item 372 vs the comment | now | `src/syscall/linux/fs/file.rs:2191` |
| `BUG-009` | `/proc/sys/net/ipv4/*` knobs (`tcp_syncookies`, `tcp_rfc1337`, `ping_group_range`, the six `conf/*` words) are **read-only stubs**: a write lands nowhere, so a program's tuning is silently lost. Named in `docs/uapi/` as "until a knob has a real effect", which no knob has. | `src/vfs/procfs.rs` `stub()`; `docs/uapi/03` | now | `src/vfs/procfs.rs:7601` |
| `BUG-003` | **PI futexes do not inherit priority.** The word, the owner bits and `EOWNERDEAD` are served; the scheduling half is not — this kernel's ready queues are internal bands, so nice does not order them. Not a bug in the futex code: a missing scheduler capability. | `src/sched/futex.rs` | next (needs a priority-ordered ready set) | `src/sched/futex.rs:479` |
| `BUG-004` | The **shared futex spelling** (a waiter without `FUTEX_PRIVATE_FLAG`) is refused `EOPNOTSUPP`: the wait table is keyed by one user address, so two processes' mappings of one word cannot be matched. Serving it needs a key that carries the object, not the address. | `src/syscall/linux/proc.rs` | next | `src/syscall/linux/proc.rs:6687` |

### Honest zeros and missing counters

| ID | What is broken | Evidence | Fix order | Anchor |
|---|---|---|---|---|
| `BUG-005` | `majflt`/`cmajflt` are **always 0** in `/proc/<pid>/stat` and `getrusage`: `MappedObject::frame_at` answers "the frame is here" and cannot say "and it cost a device read". | `docs/notes/06-process-management.md` §6.130 | next | `src/vfs/procfs.rs:2983` |
| `BUG-015` | `statm`'s **`dirty`** and `smaps`' dirty accounting print `0`: there is no dirty-page book. | `docs/notes/06-process-management.md` §6.103 | next | `src/vfs/procfs.rs:3269` |
| `BUG-014` | `/proc/<pid>/pagemap`'s **soft-dirty bit is always set**: nothing implements `clear_refs`' clearing, so a write to `clear_refs` is accepted and no bit moves. | `src/vfs/procfs.rs` header | next | `src/vfs/procfs.rs:330` |
| `BUG-006` | `RssFile` does not move a page on **CoW**: the split folds ranges, and a per-page private copy of a file page still counts as file. Needs a page cache. | `docs/notes/06-process-management.md` §6.103 | blocked (page cache) | `docs/notes/06-process-management.md:1881` |

### Real capabilities that are missing

| ID | What is broken | Evidence | Fix order | Anchor |
|---|---|---|---|---|
| `BUG-007` | **ext4 data writes are not journaled.** Metadata operations are one transaction each (rename, link, unlink, create, rmdir, tmpfile, xattr) since items 407-411; a `write(2)`'s *data* blocks stay on the write-back path by design. A crash can therefore lose a file's bytes while its size and block map survive, which is the one torn state the metadata journal does not cover. | `src/vfs/ext4/mod.rs` `write_at`; `docs/notes/03-filesystem.md` §3.127 | next | `src/vfs/ext4/mod.rs:5806` |
| `BUG-016` | A **net namespace's stack is never freed**: the registry's identity is a bare number with no refcount, so a namespace whose last task left keeps its stack until the machine stops. Bounded by `NET_NAMESPACE_MAX` (64), so it is a leak, not an unbounded one. | `src/vfs/ns.rs`, `src/net/mod.rs` | next | `src/net/mod.rs:3491` |
| `BUG-028` | `SO_ATTACH_FILTER` is **recorded and never run**: there is no BPF interpreter, so a monitor's filter is a superset with an observable flag. The observable half landed; the program still does not run. | `docs/notes/03-filesystem.md` §3.123 | blocked (needs a BPF interpreter) | `src/net/socket.rs:6033` |
| `BUG-019` | **aarch64 has no hardware-breakpoint state** (`u_hwdebug_state`): `ptrace`'s debug-register words are a no-op that keeps the code honest instead of silently zeroing. | `arch/src/hal/mod.rs` | next | `arch/src/hal/mod.rs:1286` |
| `BUG-020` | `/proc/stat`'s **`intr` per-source list is absent** — the total is one counter, not a per-IRQ table, on both machines. Linux's `intr` line carries each IRQ number. | `arch/src/arch/{x86_64,aarch64}` `INTERRUPTS` | next | `arch/src/arch/x86_64/idt.rs:49` |
| `BUG-022` | A machine with **no PCI bus has no `/sys/class/drm` card**, so card discovery by path fails there. | `src/drivers/virtio/gpu.rs` | next | `src/drivers/virtio/gpu.rs:385` |
| `BUG-024` | `tmpfs`' **`size=` is refused** although Linux reads it: this kernel's tmpfs takes its budget elsewhere, so the option answers `EINVAL`. A mount that passes `size=1024m` (what every fstab-shaped caller writes) fails. | `src/syscall/linux/fs/file.rs` | now | `src/syscall/linux/fs/file.rs:3457` |
| `BUG-026` | `timer_*` with **`TIMER_ABSTIME` on a CPU clock** answers `EINVAL`; Linux blocks on it. Served on the monotonic pair since 2026-12-12. | `docs/notes/06-process-management.md` §6.97 | next | `src/syscall/linux/proc.rs:5959` |
| `BUG-027` | `RNDZAPENTCNT`/`RNDCLEARPOOL` answer **`EOPNOTSUPP`**: this generator keeps no entropy count, so a drain would claim a clearing the next `RNDGETENTCNT` contradicts. Needs a count to serve. | `src/syscall/linux/fs/ioctl.rs` | next | `src/syscall/linux/fs/ioctl.rs:1141` |
| `BUG-021` | The OSS `/dev/dsp` control words beyond the query family (`SNDCTL_DSP_SUBDIVIDE`, `SETFRAGMENT`, `SETSYNC`, `NONBLOCK`) are `EINVAL`: the device's write blocks inside its hand-off, so the words would promise a queue this kernel does not have. | `src/syscall/linux/abi.rs` | blocked (needs a queued audio path) | `src/syscall/linux/abi.rs:3939` |
| `BUG-025` | `kcmp(`**`KCMP_EPOLL_TFD`**`)` compares only the descriptor, not the `struct epoll_slot` pointer Linux compares: the shape's third word is not imported. | `src/syscall/linux/proc.rs` | next | `src/syscall/linux/proc.rs:6838` |
| `BUG-023` | The **inline tail writer on a `metadata_csum` volume** is unexercised: a 100-byte body that stays inline must leave a checksummed image `e2fsck` calls clean, and no image has tested it. | `src/vfs/ext4/mod.rs` | now | `src/vfs/ext4/mod.rs:15703` |
| `BUG-017` | `chroot`'s **confinement is this kernel's own**: Linux's unconfined `chroot` lets a capable process escape, this one's is confined for everyone. Divergence in the stricter direction, but visible. | `src/syscall/linux/fs/file.rs` | next | `src/syscall/linux/fs/file.rs:4179` |
| `BUG-018` | `cred` does not model Linux's **per-`mm` dumpable** (it is per-credential here) or the **group ids and security-module consultation** in `ptrace_may_access`. | `crates/cred/src/lib.rs` | next | `crates/cred/src/lib.rs:537` |
| `BUG-029` | The **syscall return-area offsets** (`rseq`'s area minus the two words, `prctl`'s `PR_GET_SYSCALL_INFO`) are a named gap: the area carries offsets it does not fill. | `src/syscall/linux/abi.rs` | next | `src/syscall/linux/abi.rs:4654` |

### Decision, not defect

Rows here are **deliberate and argued**, and the registry keeps them so the next reader
does not "fix" them into a lie. They are not bugs.

| ID | The decision | Why |
|---|---|---|
| `BUG-030` | Every "named divergence in the direction of the worst-case rule" — `ramfs`/`xattr` byte budgets, `locks` 4096 cap, `mount` machine byte ceiling, `user`/`net` namespace ceilings counted machine-wide rather than per-uid, `pipe` mode carrying | A bound that is stricter than Linux's keeps the heap bounded; the divergence is the price and `docs/uapi/` records each |

---

## Continuous repair plan

The order below is **the plan**, and it is ordered by *cause certainty* first, then by
what the next rung unblocks. Every round is one commit, and every round follows
AGENTS.md's "a bug fix is also a design fix": the counterfactual goes in the commit body,
and a class that a type can close is closed by a type rather than by a sentence.

| Round | Rows | Why now | Done when |
|---|---|---|---|
| **1** | `BUG-001`, `BUG-002`, `BUG-008`, `BUG-009`, `BUG-024`, `BUG-023` | cause, mechanism and the fix are all named in the tree; each is one call site | each pin reddens with its counterfactual and both arms are green |
| **2** | `BUG-013` | the machine-ending one; the remainder is a named inventory of user-steerable `Vec`s, so the round is "convert the list, not one call" | a guest that asks for more than it can have gets `ENOMEM`, and the machine stays up |
| **3** | `BUG-005`, `BUG-015`, `BUG-014` | they share one missing book (a per-page cost/state record); doing them together is one design, not three | the counters move and `/proc/<pid>/smaps` gains `Anonymous`/`Shared_*` from the same book |
| **4** | `BUG-004`, `BUG-003` | both need the wait table re-keyed by object and a priority-ordered ready set; the first is cheap, the second is a scheduler change | a shared `FUTEX_WAIT` is served and a waiter's priority raises its holder's |
| **5** | `BUG-028`, `BUG-007` | the two biggest paid in one round each (BPF interpreter; journal data blocks) | the filter runs; a data write joins the metadata transaction |
| **6** | `BUG-016`, `BUG-019`, `BUG-020`, `BUG-022`, `BUG-026`, `BUG-027`, `BUG-021`, `BUG-025`, `BUG-017`, `BUG-018`, `BUG-029` | independent, each well-understood; fit in the gaps of a bigger round | each lands with its own pin |
| **7** | `BUG-006`, `BUG-011`, `BUG-012` | blocked: `BUG-006` needs a page cache; `BUG-011` is an audit; `BUG-012` has no mechanism yet | the block clears, or the block itself is re-measured |
| **8** | `BUG-010` | no mechanism. Each round is one hypothesis with **one** diagnostic added, never an inferred fix | a diagnostic names the writer, or the row says what excluded the sixteenth hypothesis |

**Rules the plan keeps.**

1. **A fixed row moves to §Fixed, it is not deleted.** The ID is the durable pointer a
   commit message and a code comment can name; deleting it turns a real pointer into a
   dangling one.
2. **A new defect gets its row before its fix.** The row is written when the measurement
   is, so the list is complete at the moment the reader asks, not at the moment the
   fixer resumes.
3. **A row's anchor is machine-checked** (`xtask`'s `bug_registry` gate): the `file:line`
   must exist and must still carry the defect's own words. An anchor that drifted is how
   a list starts lying.
4. **`unknown` is a state, not a parking lot.** A row may stay there only while each
   attempt produces a diagnostic that excludes a hypothesis.

---

## Fixed

Rows keep their ID and their evidence; the fix's commit names it.

| ID | What it was | Fixed by |
|---|---|---|
| `BUG-101` | `ITIMER_VIRTUAL`/`ITIMER_PROF` were armed, read back, and **never fired**: the scan compared them against the wall tick. | `c1eb2299` — `ItimerClock` makes the counter a field, `check_itimers` walks all three slots; pin `t-itimer-order` |
| `BUG-102` | A thread dying with a robust mutex left the word naming a **dead tid**, and **nobody waiting was woken**: the walk marked any non-zero word `OWNER_DIED` alone, compared no owner, kept no `WAITERS` bit, and never woke. | `8de36c48` + this round — `robust_death` states six rows; per-task head; pin `t-robust-list`, 9 claims on both machines |
| `BUG-103` | A **shared `memfd` mapping was writable past its length** and the fault grew the object. | `6ec38fcf` — `Inode::mmap_page_at`, `Memfd` answers `BeyondEnd`; pin `t-mmap-file-lazy` |
| `BUG-104` | `SO_ATTACH_FILTER` was accepted and **silently dropped**: no read-back, no signal that no filter ran. | `bf7cc98b` — `Subscriber.filter_attached`, `getsockopt` reads it back, one console line per socket |
| `BUG-105` | The robust-list head was stored on the group's `Mm`, so **two threads overwrote each other's list**. | this round — `Task.robust_head`; counterfactual reddens A as `0x13` and hangs the lane |
| `BUG-106` | A robust-death wake was issued **while the task table was borrowed**, aliasing a `&mut Table`: `t-exec-de-thread` died with a bare `trap sig=4` on aarch64. | this round — `Deferred::RobustWake`, drained outside the borrow |
| `BUG-107` | The sources of an fd's `F_GETFL` and a pty's peer reported a **pre-existing `O_CLOEXEC` divergence**. | recorded during item 467's round |
| `BUG-108` | A **tick-relative deadline gate** keyed by line number reddened on an untouched line when an unrelated edit shifted it. | this round — the exemption is a word at the site (`itimer-wall-clock-deadline`) |
