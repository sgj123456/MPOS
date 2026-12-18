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
| anchor | `file:'a phrase'`, quoted from the line where the defect's own statement lives — the registry gate keeps it real. A phrase, not a line number: a number ages on every insert above it, and a stale one still *reads* like evidence |

**A row that says `unknown` is not a bug that is being ignored.** It is one that has a
measurement and no mechanism, which is the honest state of the hardest one here
(`BUG-010`).

---

## The list

### Unknown cause — measured, mechanism not localised

| ID | What is broken | Evidence | Fix order | Anchor |
|---|---|---|---|---|
| `BUG-010` | An x86_64 **kernel-mode** **jump to address zero** (supervisor instruction fetch at 0). Eighteen diagnostics have excluded: the switch-resume contract, three registers, the GOT (0 zero entries of 1226), five vtables, the task body's fat pointer, the signal-frame buffer, and a stack paint. The fault is a `ret` to a zero with the *saved* `rsp` wrong, inside `with_table`'s critical section. Does not reproduce on demand. | `docs/notes/08-security-hardening.md` §8.0.20 (item 339) | unknown | `docs/notes/archive/roadmap-history.md:'The jump to zero itself is still unexpla'` |
| `BUG-012` | `t-mmap-count` (65 530 placements) **stalls a 6-lane aarch64 sweep**: `=== RUN t-mmap-count` then no output for 90 s. Green alone (2/2 runs). Reproduces on a **baseline kernel with none of the current branch's changes**, so it is not a regression of any single commit. | This round's gate runs (`build/gate-robust4.log`, baseline `build/gate-baseline-a64b.log`) | unknown | `docs/BUGS.md` (this row) |
| `BUG-011` | `rseq::tick` calls `read_user` from **interrupt context**. `read_user`'s contract has not been audited against that context (it may take a lock or fault a page). Never observed to fail; named as un-audited, not as broken. | the end of item 339 in `docs/ROADMAP.md` | next | `docs/notes/archive/roadmap-history.md:'hardening of the shape, not a demonstrat'` |

### Clear cause, clear fix — the ones to do first

| ID | What is broken | Evidence | Fix order | Anchor |
|---|---|---|---|---|
| `BUG-013` | The **global allocator still panics on OOM** for a growth with no `try_reserve` path, which ends the machine. The VMA description half is closed (see §Fixed: a split reserves its nodes and a door that cannot describe one answers `ENOMEM`); what remains is the **inventory**: the other user-steerable growth paths, which are written one at a time rather than through one type. | `docs/notes/08-security-hardening.md` §8.0.5, §8.0.1 | next | `src/kernel_services.rs:'the infallible allocator - fallible coll'` |
| `BUG-003` | **PI futexes do not inherit priority.** The word, the owner bits and `EOWNERDEAD` are served; the scheduling half is not — this kernel's ready queues are internal bands, so nice does not order them. Not a bug in the futex code: a missing scheduler capability. | `src/sched/futex.rs` | next (needs a priority-ordered ready set) | `src/sched/futex.rs:'does not order them, so there is no prio'` |
| `BUG-004` | The **shared futex spelling** (a waiter without `FUTEX_PRIVATE_FLAG`) is refused `EOPNOTSUPP`: the wait table is keyed by one user address, so two processes' mappings of one word cannot be matched. Serving it needs a key that carries the object, not the address. | `src/syscall/linux/proc.rs` | next | `src/syscall/linux/proc.rs:'The **shared** spelling (a waiter withou'` |

### Honest zeros and missing counters

| ID | What is broken | Evidence | Fix order | Anchor |
|---|---|---|---|---|
| `BUG-015` | **Corrected by measurement, then narrowed.** `statm`'s `dirty` printing `0` is **not** a divergence: Linux 7.3.6 prints `0` with 1 024 anonymous, 1 024 shared-file and 1 024 private-CoW pages written (`probe-page-books.c`) - the doc comment calling it "a named gap" was the defect and is fixed. What *is* a wrong number is the sibling rows of the same file: `smaps` prints `Private_Dirty: <rss>` on every record, where the host puts a read-in page in `Private_Clean` and a shared read page in `Shared_Clean` (`docs/notes/probes/probe-smap-split.c`). That half is `BUG-110`. | `docs/notes/06-process-management.md` §6.103, §6.217 | closed (the field is Linux's) | `docs/notes/06-process-management.md:'`statm`'s `dirty` remain honest zeros'` |
| `BUG-110` | `/proc/<pid>/smaps`' four clean/dirty columns are **one wrong number and three zeros**: every resident page is reported `Private_Dirty`, where the measured host puts an anonymous written page in `Private_Dirty`, a *read* file page in `Private_Clean`, a shared read page in `Shared_Clean`, and an untouched page in none of them (`docs/notes/probes/probe-smap-split.c`, Linux 7.3.6). Needs a per-page "was this page stored to" fact, which is what `BUG-014`'s soft-dirty bit needs as well. | `docs/notes/06-process-management.md` §6.217 | next | `src/vfs/procfs.rs:'smaps_kb(&mut out, "Private_Dirty:", rss_kb)'` |
| `BUG-014` | `/proc/<pid>/pagemap`'s **soft-dirty bit is always set** for every page inside a VMA (`pagemap_entry` starts every word with it), and there is **no `clear_refs` node at all** - the row's "a write is accepted and no bit moves" premise was wrong: the open is `ENOENT`. Measured: a write clears the bit and a *later write* sets it again, a later *read* does not (`probe-page-books.c`). Closing it needs the same per-page write-record `BUG-110` needs, plus the node. | `docs/notes/06-process-management.md` §6.217 | next (with `BUG-110`) | `src/vfs/procfs.rs:'cleared state is a named gap'` |
| `BUG-111` | `mincore` answers **page-table** residency, where Linux answers **page-cache** residency for a file mapping: measured on Linux 7.3.6 (`docs/notes/probes/probe-mincore.c`), a fresh private mapping of a *cached* file reads `vec=1`, the same mapping after `POSIX_FADV_DONTNEED` reads `0`, and after one touch reads `1` again. This kernel has no page cache to ask, so a never-touched file page reads "not resident" whatever the block cache holds - which makes "the page was evicted" unprovable from a user program, and the reverse claim ("a fill the cache holds is minor") the only one a fixture can state. Same missing object as `BUG-006`. | `docs/notes/probes/probe-mincore.c`; `docs/notes/06-process-management.md` §6.217 | blocked (page cache) | `src/syscall/linux/posix.rs:'The answer comes from the page tables'` |
| `BUG-006` | `RssFile` does not move a page on **CoW**: the split folds ranges, and a per-page private copy of a file page still counts as file. Needs a page cache. | `docs/notes/06-process-management.md` §6.103 | blocked (page cache) | `docs/notes/06-process-management.md:'is the named residual: it needs a page cache'` |

### Real capabilities that are missing

| ID | What is broken | Evidence | Fix order | Anchor |
|---|---|---|---|---|
| `BUG-007` | **ext4 data writes are not journaled.** Metadata operations are one transaction each (rename, link, unlink, create, rmdir, tmpfile, xattr) since items 407-411; a `write(2)`'s *data* blocks stay on the write-back path by design. A crash can therefore lose a file's bytes while its size and block map survive, which is the one torn state the metadata journal does not cover. | `src/vfs/ext4/mod.rs` `write_at`; `docs/notes/03-filesystem.md` §3.127 | next | `src/vfs/ext4/mod.rs:'transaction would flush per write() call'` |
| `BUG-016` | A **net namespace's stack is never freed**: the registry's identity is a bare number with no refcount, so a namespace whose last task left keeps its stack until the machine stops. Bounded by `NET_NAMESPACE_MAX` (64), so it is a leak, not an unbounded one. | `src/vfs/ns.rs`, `src/net/mod.rs` | next | `src/net/mod.rs:'one - a **named gap**, because the ident'` |
| `BUG-028` | `SO_ATTACH_FILTER` is **recorded and never run**: there is no BPF interpreter, so a monitor's filter is a superset with an observable flag. The observable half landed; the program still does not run. | `docs/notes/03-filesystem.md` §3.123 | blocked (needs a BPF interpreter) | `src/net/socket.rs:'A named gap, and better than a refusal t'` |
| `BUG-019` | **aarch64 has no hardware-breakpoint state** (`u_hwdebug_state`): `ptrace`'s debug-register words are a no-op that keeps the code honest instead of silently zeroing. | `arch/src/hal/mod.rs:'u_hwdebug_state`, a named gap'` | next | `arch/src/hal/mod.rs:'shape is `u_hwdebug_state`, a named gap'` |
| `BUG-020` | `/proc/stat`'s **`intr` per-source list is absent** — the total is one counter, not a per-IRQ table, on both machines. Linux's `intr` line carries each IRQ number. | `arch/src/arch/{x86_64,aarch64}` `INTERRUPTS` | next | `arch/src/arch/x86_64/idt.rs:'this port keeps one'` |
| `BUG-022` | A machine with **no PCI bus has no `/sys/class/drm` card**, so card discovery by path fails there. | `src/drivers/virtio/gpu.rs:'has no `/sys/class/drm` card'` | next | `src/drivers/virtio/gpu.rs:'it has no `/sys/class/drm` card'` |
| `BUG-026` | `timer_*` with **`TIMER_ABSTIME` on a CPU clock** answers `EINVAL`; Linux blocks on it. Served on the monotonic pair since 2026-12-12. | `docs/notes/06-process-management.md` §6.97 | next | `src/syscall/linux/proc.rs:'stays the named gap (`§6.97`)'` |
| `BUG-027` | `RNDZAPENTCNT`/`RNDCLEARPOOL` answer **`EOPNOTSUPP`**: this generator keeps no entropy count, so a drain would claim a clearing the next `RNDGETENTCNT` contradicts. Needs a count to serve. | `src/syscall/linux/fs/ioctl.rs` | next | `src/syscall/linux/fs/ioctl.rs:'the named gap in `NOTES.md`.'` |
| `BUG-021` | The OSS `/dev/dsp` control words beyond the query family (`SNDCTL_DSP_SUBDIVIDE`, `SETFRAGMENT`, `SETSYNC`, `NONBLOCK`) are `EINVAL`: the device's write blocks inside its hand-off, so the words would promise a queue this kernel does not have. | `src/syscall/linux/abi.rs` | blocked (needs a queued audio path) | `src/syscall/linux/abi.rs:'pub const SNDCTL_DSP_STEREO: u32 = 0xC00'` |
| `BUG-025` | `kcmp(KCMP_EPOLL_TFD)` answers **`EINVAL`** for any non-`NULL` `idx`: Linux's `idx` is a `struct epoll_slot` pointer, this door imports only the descriptor half, so the shape is refused by name rather than approximated with a comparison of the wrong thing. | `src/syscall/linux/proc.rs` | next | `src/syscall/linux/proc.rs:'This door does not import that struct'` |
| `BUG-017` | `chroot`'s **confinement is this kernel's own**: Linux's unconfined `chroot` lets a capable process escape, this one's is confined for everyone. Divergence in the stricter direction, but visible. | `src/syscall/linux/fs/file.rs` | next | `src/syscall/linux/fs/file.rs:'re-homes the process, not the namespace'` |
| `BUG-018` | `cred` does not model Linux's **per-`mm` dumpable** (it is per-credential here) or the **group ids and security-module consultation** in `ptrace_may_access`. | `crates/cred/src/lib.rs` | next | `crates/cred/src/lib.rs:'What is not modelled, and is a named div'` |
| `BUG-029` | The **syscall return-area offsets** (`rseq`'s area minus the two words, `prctl`'s `PR_GET_SYSCALL_INFO`) are a named gap: the area carries offsets it does not fill. | `src/syscall/linux/abi.rs` | next | `src/syscall/linux/abi.rs:'area is a named gap here and the door answers'` |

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
| **1** | **done** — `BUG-001`, `BUG-002`, `BUG-008`, `BUG-009`, `BUG-024`, `BUG-023` all moved to §Fixed | cause, mechanism and the fix were named in the tree; each was one call site | each pin reddened with its counterfactual and both arms are green |
| **2** | `BUG-013`'s **VMA half done** (the split reserves its nodes); what stays is the inventory of the other user-steerable growth paths, one at a time rather than through one type | the machine-ending one; the VMA path was the one a program can reach with a plain `mprotect`, and it is closed | a guest that asks for more than it can have gets `ENOMEM`, and the machine stays up |
| **3** | `BUG-005` **closed** (§Fixed: a fill's cost is a `Fill` the inode decides, and one `charge_fault` writes both books); `BUG-015`'s prose corrected; `BUG-014` and the new `BUG-110` still share one missing per-page write record, and `BUG-111` (no page cache, so `mincore` cannot answer what Linux answers) joined the same blocked set (`docs/notes/` §6.217 §6.218). The round's first act was three probes, and two of the three original rows turned out to be wrong about the *promise* rather than the code | three rows were meant to share one design; the probes showed one was not a defect at all, one was real with a mechanism (`BUG-005`), and the `smaps` split was a wrong number rather than a missing one | `majflt`/`cmajflt` are the reference's own facts; `/proc/<pid>/smaps` splits its pages the way `probe-smap-split.c` measured |
| **4** | `BUG-004`, `BUG-003` | both need the wait table re-keyed by object and a priority-ordered ready set; the first is cheap, the second is a scheduler change | a shared `FUTEX_WAIT` is served and a waiter's priority raises its holder's |
| **5** | `BUG-028`, `BUG-007` | the two biggest paid in one round each (BPF interpreter; journal data blocks) | the filter runs; a data write joins the metadata transaction |
| **6** | `BUG-016`, `BUG-019`, `BUG-020`, `BUG-022`, `BUG-026`, `BUG-027`, `BUG-021`, `BUG-025`, `BUG-017`, `BUG-018`, `BUG-029` | independent, each well-understood; fit in the gaps of a bigger round | each lands with its own pin |
| **7** | `BUG-006`, `BUG-011`, `BUG-012`, `BUG-111` | blocked: `BUG-006` and `BUG-111` need a page cache; `BUG-011` is an audit; `BUG-012` has no mechanism yet | the block clears, or the block itself is re-measured |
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
| `BUG-005` | `majflt`/`cmajflt` were **always 0**: `MappedObject::page_at` answered "the frame is here" and could not say "and it cost a device read", so every fill was charged minor. `cmajflt` was a literal, not a fold. | this round — `PageFetch::Frame` carries a `mm::vma::Fill`, decided by `Inode::fill_cost` from the ext4 block cache **before** the read consumes the hit; `finish_adopt` returns an `Adopted { answer, charge }` and `charge_fault` writes **both** books (group + faulting thread); `Mm::cmajflt` folded at the reap. Pin: `t-stat-faults` on the aarch64 arm (`majflt Some(43)` for the program's own image, unchanged for a cached fill); two counterfactuals each redden exactly one claim. Remainder named: a frame-backed object's page is always minor (it lives in memory, as Linux's does) |
| `BUG-101` | `ITIMER_VIRTUAL`/`ITIMER_PROF` were armed, read back, and **never fired**: the scan compared them against the wall tick. | `c1eb2299` — `ItimerClock` makes the counter a field, `check_itimers` walks all three slots; pin `t-itimer-order` |
| `BUG-102` | A thread dying with a robust mutex left the word naming a **dead tid**, and **nobody waiting was woken**: the walk marked any non-zero word `OWNER_DIED` alone, compared no owner, kept no `WAITERS` bit, and never woke. | `8de36c48` + this round — `robust_death` states six rows; per-task head; pin `t-robust-list`, 9 claims on both machines |
| `BUG-103` | A **shared `memfd` mapping was writable past its length** and the fault grew the object. | `6ec38fcf` — `Inode::mmap_page_at`, `Memfd` answers `BeyondEnd`; pin `t-mmap-file-lazy` |
| `BUG-104` | `SO_ATTACH_FILTER` was accepted and **silently dropped**: no read-back, no signal that no filter ran. | `bf7cc98b` — `Subscriber.filter_attached`, `getsockopt` reads it back, one console line per socket |
| `BUG-105` | The robust-list head was stored on the group's `Mm`, so **two threads overwrote each other's list**. | this round — `Task.robust_head`; counterfactual reddens A as `0x13` and hangs the lane |
| `BUG-106` | A robust-death wake was issued **while the task table was borrowed**, aliasing a `&mut Table`: `t-exec-de-thread` died with a bare `trap sig=4` on aarch64. | this round — `Deferred::RobustWake`, drained outside the borrow |
| `BUG-107` | The sources of an fd's `F_GETFL` and a pty's peer reported a **pre-existing `O_CLOEXEC` divergence**. | recorded during item 467's round |
| `BUG-108` | A **tick-relative deadline gate** keyed by line number reddened on an untouched line when an unrelated edit shifted it. | this round — the exemption is a word at the site (`itimer-wall-clock-deadline`) |
| `BUG-008` | `RENAME_WHITEOUT` on **ext4** answered `EOPNOTSUPP` on a reason that had expired: ext4 had nowhere to put `i_rdev`, which stopped being true at item 372. | this round - `Ext4Ino::whiteout_rename` (one transaction, allocation inside it); driver test + `t-renameat2` now requires the call be **served** on both roots |
| `BUG-009` | The `/proc/sys/net` knobs **accepted a write and changed nothing** (`stub`'s `\|_\| Ok(())`): a program that tuned `tcp_syncookies` was told `0` while the kernel kept the old behaviour. | this round - `read_only_knob` answers `EOPNOTSUPP` and the value stays Linux's default; pin `t-sysctl-net`, 14 claims on both machines |
| `BUG-024` | `tmpfs`'s **`size=`/`nr_inodes=` were called a named gap** in `option_key_accepted`'s doc while the code beside it accepted the keys and `ramfs::usage_from_options` parsed them - a stale statement of a missing feature that was already served. | the comment corrected; `t-tmpfs-limits`, `t-fsmount` pin the served behaviour |
| `BUG-001` | A mapped page whose `read_at` **failed** (EIO) ended as **`SIGSEGV`**: the page source answered the failure as `Absent`, on the belief that Linux's code for it was `BUS_OBJERR` and that a second row would be a second, wrong signal. Neither half survived measurement - Linux 7.3.6 raises **`SIGBUS`/`BUS_ADRERR` (2)** for a failed read of a page *inside* a mapped file, in a private read, a private write and a shared read alike. | this round — `PageFetch::ReadFailed` + `FaultKind::ReadFailed` (`SIGBUS`/`BUS_ADRERR`), the read classified by `mm::vma::classify_read` where a host test can drive it; pins `a_failed_read_is_the_bus_error_and_a_short_one_is_not` and `a_failed_page_read_is_the_same_bus_error_as_a_page_past_the_end`, both measured against `docs/notes/probes/probe-sigbus-eio.c` |
| `BUG-002` | `get_robust_list(pid)` **answered only about the caller**: a sibling's tid was `ESRCH`, and a worker naming its leader got the *caller's* head. Every other pid door resolves a number through the namespace; this one compared it against `current_tgid`. | this round — the pid resolves through `sched::resolve_pid`/`named_process` and the head comes from `sched::robust_head_of(target)`, the per-task head BUG-105 moved there; a pid naming nothing is `ESRCH`; pin `t-robust-list` case F (a sibling's head served, `0` names the leader, an unassigned tid `ESRCH`) |
| `BUG-109` | The **VMA description split** reserved no heap room: `munmap`/`mprotect`/`mlock`/`mremap` go through `VmaTable::split_out`, which takes one description out and puts up to **two** back, and those doors asked for no node at all - so a table that could not get one reached the infallible allocator and stopped the machine. Linux never gives that answer: measured on 7.3.6, `mprotect` a page inside a two-page range at `max_map_count` answered `0`. | this round — `DescriptionRoom` with one slot for an add and **two for a split** (`heap::description_rooms`), `reserve_split` at the `munmap`/`mprotect`/`mremap`/`brk` facades answering `ENOMEM` before anything is released, and the room as a **parameter** on every mutating table door so a new door cannot skip it. `mremap`'s move counts first (`VmaTable::overlapping_len`) and reserves two for the split plus one per lifted description plus one for the tail *before* it lifts one, so a refusal cannot leave the mapping moved and undescribed. Pinned by `t-map-count-sysctl`'s split-at-the-ceiling claim |
| `BUG-023` | The **inline tail writer on a `metadata_csum` volume** was unexercised: the test that covers it read an image path from an environment variable, so the default gate returned early and no image was ever built for it. | this round — the test builds its own `mke2fs -O inline_data,metadata_csum` image and adds the reference checker (`e2fsck -fn`) to its claims; counterfactual (a one-bit wrong checksum restamp) reddens both the remount (`Unclean`) and `e2fsck`'s own verdict |
