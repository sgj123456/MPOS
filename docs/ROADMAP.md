**item 366** (2026-11-28). **A released inode left its record claiming its
blocks, so a filesystem check found duplicate blocks - FIXED, pinned.** The same
guest image failed `e2fsck -fn` with exit **12** and 26 inodes sharing blocks in
two groups; the legible pair was live `/root/hello` (1416) and a dead twin (1495)
both naming block 97638, which `icheck` and a `dd` of the block showed to be
hello's own valid directory content. The twin's record still read `Size 4096,
Links: 2, EXTENTS (0):97638, dtime 0`. `free_inode` freed the blocks and cleared
the bitmap bit and wrote **nothing**, so the record went on claiming blocks the
allocator was free to hand out again - and a check walks the inode *table*, not
the reachable tree. Linux's `ext4_free_inode` writes the record; measured on real
ext4 here (`build/scratch/freeino`, `debugfs stat` and a raw `dd` of the 128-byte
record before and after `unlink`, inode 4855994): `i_size`, `i_links_count`,
`i_blocks` and the extent tree go to zero, `i_dtime` is stamped, and mode, owner,
flags, `atime` and `mtime` are **kept** - not a memset, because a check names the
record by them. `free_inode` now writes that shape and `write_inode` re-runs
`inode_csum`; `i_dtime` also became an `InodeData` field rather than a word the
parser skipped, because `store` rewrites all 112 parsed bytes on every edit, so a
field the struct does not carry is one every write *erases* - which is why live
inodes answered `dtime 0` as well. Pin:
`a_released_inode_stops_claiming_its_blocks`, reading the raw on-disk words;
counterfactual, with the write removed, `i_size` is still 4096.
`docs/notes/03-filesystem.md` §3.49.

**item 365** (2026-11-28). **An open description did not hold its number, so a
write after a `rename` was `ESTALE` - FIXED, pinned.** `cargo r` in a fresh
`cargo new hello` failed with `failed to write file .../dep-graph.part.bin:
Stale file handle (os error 116)`. `ESTALE` has exactly one producer here
(`Ext4Ino::data()`'s incarnation gate) and `generation` moves in exactly one place
(`alloc_inode`), so the number had been freed and re-handed between the open and
the write. Linux forbids that: an inode whose last name went with `i_count > 0`
joins the orphan list and is freed when the last description closes - measured on
this host's real ext4, an unlinked file's number was not handed out through 5000
`create`s and its descriptor still read and wrote (`build/scratch/orphan2/p.c`).
This driver had the machinery (`pin_number`/`mark_orphaned`/`drain_ready`) and
only the `mmap` half wired; `docs/uapi/05-work-list.md` item 185 admitted the
open-descriptor half was missing. Reachable through `rename`, which is a copy and
a delete here (`claim_name!` unlinks the destination and re-creates it), and
cargo's incremental writer does exactly that. A description is what `i_count`
counts, so the claim moved onto `File`: `File::new` calls `hold_number()`, a new
`Drop` calls `release_number()`, and `dup`/`fork` are correct for free because
they share the whole `Arc<File>`. `rmdir` now holds like `unlink`; `link` cancels
the wait (`unnote_orphaned`, Linux's `ext4_orphan_del` in `ext4_link`), without
which a re-linked number is freed under a live name - a case `mmap` could already
reach and `linkat(AT_EMPTY_PATH)` now can too. Three host pins, each measured red
on the unfixed code; two existing tests were corrected because they asserted that
a **bare** inode handle keeps reading after `unlink`, a host-test shape with no
Linux analogue. `docs/notes/03-filesystem.md` §3.48.

**item 364** (2026-11-27). **The second machine's user programs had quietly
become `ET_DYN`, so a gate reddened on two tests that were right - a build
flag the config said was the target's default was the toolchain's choice.**
The aarch64 arm went red on `t-aslr` (`a fixed-address image keeps its code
address - that is what fixed means`, and its heap anchor) and `t-stat-bounds`
(`and both are inside the user half of the address space`); the x86_64 arm with
the same source was green, and neither file had been touched. `e_type` off the
ELF headers named it: `x86_64: ET_DYN 0 / ET_EXEC 378`, `aarch64: ET_DYN 377 /
ET_EXEC 0` - the whole of the second machine's userland had become
position-independent, a shape this loader refuses before its first instruction.
`.cargo/config.toml`'s `[target.aarch64-unknown-linux-musl]` block carried only
`crt-static` and `linker=rust-lld`, under a comment saying
"`relocation-model=static`/`-no-pie` are left to the target default:
`aarch64-unknown-linux-musl` is non-PIE". That was true of the toolchain that
was measured and false of the one that arrived at 18:29 that evening (the same
update that moved x86_64's musl `libc.a` and reddened `t-rseq`, item 363); the
first machine's block spells `-no-pie` out, which is the only reason it was
unaffected. Both flags are written now, and after the fix `x86_64: ET_DYN 0 /
ET_EXEC 378`, `aarch64: ET_DYN 0 / ET_EXEC 377`; the aarch64 gate is
`pass=356 fail=0` (kunit 49) with no change to either test. The rule: where two
per-machine build blocks exist to say what the loader accepts, **both say it** -
a difference that is implied rather than written is one the next toolchain gets
to change. `docs/notes/appendix-status-board.md` §13.34.

**item 363** (2026-11-27). **`rseq_cs`'s 32-byte alignment was a rule this
kernel invented, and a linker coincidence hid it for months - FIXED, pinned.**
The gate went red on `t-rseq`'s two armed-span claims on x86_64 while aarch64
stayed green with the same source; the only delta was the nightly toolchain's
musl `libc.a` at `18:30:03`, which re-laid the link and moved the test's
descriptor to `0x46d350` (`% 32 == 16`). `src/sched/rseq.rs`'s `tick()` read the
armed descriptor only under `cs.is_multiple_of(CS_LEN)`, and an unaligned `cs`
fell through to the arm that *disarms* the span - so the kernel treated an armed
sequence as an unarmed one, which user space cannot detect, because it looks
exactly like "the span ran unbroken". Measured on Linux 7.3.6
(`build/probe/rq.c`, `rq2.c`): descriptors at offsets 0, 8, 16 and 24 of a
64-byte buffer are **all** rewound to the abort label, so Linux asks nothing of
the descriptor's alignment. (The registered *area*'s alignment, `rseq.rs:243`,
is Linux's and stays.) The alignment gate is deleted; the `read_user` guard
stays, and it is what refuses a bad pointer. The pin had to stop inheriting the
linker's choice - a probe whose subject is an *address* must choose the address
- so `t-rseq`'s `global_asm!` descriptor became an **argument**
(`rseq_arm_and_spin(area, cs)`) and the test arms a `#[repr(C, align(64))]`
buffer at offset 0 **and** 16, one claim each. Machine counterfactual, same
image, same binary, only the embedded kernel differs: before
(`e0626a4fa7bfe88478e348ce30a1f418`) the offset-16 claim is **FAIL** and the run
`FAILED`; after (`e4526a0f4152723343bbecae6720f5a2`) both offsets are `ok`. The
`SIGSEGV` at offset 0 is *not* the bug - it is §6.35's recorded divergence (one
tick defers, a second inside the span kills) and the test already asserted it.
`docs/notes/06-process-management.md` §6.35a.

**item 362** (2026-11-27). **Two pre-existing gate reds that were the
*instrument's* fault, not the kernel's - both closed.** Neither came from this
session's changes; both had been latent and the toolchain update is what made
them visible (proven by stashing every change and re-running: HEAD is red
identically). (a) `t-proc-auxv`'s `and a stack of exactly that size is accepted`
read `2048` from `AT_MINSIGSTKSZ`, installed exactly that, and answered `false`.
The **kernel accepts it** - the raw `syscall(SYS_sigaltstack, 2048)` returns `0`
and a binary search puts the floor at exactly `2048` (2047 refused) - but
**musl's `sigaltstack` wrapper** enforces `ss_size >= sysconf(_SC_MINSIGSTKSZ)`,
and that is `AT_MINSIGSTKSZ + 1024` (guest `3072`, host `4400`; the same static
binary on real Linux refuses too). The claim was measuring libc policy and
calling it the kernel's rule, which is the direction that *looks* like a kernel
refusing its own promise. It now calls the raw syscall, and the `cfg` that
limited it to x86_64 - whose comment guessed "a kernel inconsistency or the
`stack_t` musl passes" - is gone, because the real answer was the same on both
machines. Counterfactual: old binary `FAIL (2048 -> false)`, new binary
`ok (2048 -> true)`, same boot image. (b) `clippy::large_unopt_stack_frames`
(three findings) came from the 2026-11-25 nightly against a table recorded
2026-11-13. Two are wrong about this code - `Shared::new`/`Table::new` take a
`Table` by value but are only ever const-evaluated in the `TABLE` static's
initializer, so there is no frame; allowed at the site with that reason on the
line. The third was real: `t-fill-ramfs` held a `[u8; 1 MiB]` local in a test
whose subject *is* memory exhaustion, so it is a `vec![0u8; CHUNK]` now. The
baseline table was deliberately **not** lowered - a `2` there would record a
lint that can never legitimately fire, which is a ratchet that stopped
ratcheting. `docs/notes/06-process-management.md` §6.203, §6.204.

**item 361** (2026-11-27). **A descriptor table was closed at the reap, not
at the exit, so a zombie held a pipe open and `cargo new` never returned - FIXED,
pinned.** `cargo new hello` created its project and hung; the parent `cargo` sat in
`poll([{fd=4},{fd=6}], 2, -1)` with no deadline while the `rustfmt` child it had
spawned was already a zombie (`state=Z`). The zombie's `fd 1`/`fd 2` still pointed
at the two pipes cargo waited to see close, so `writers` never reached zero,
`poll_hup()` stayed false, and the wait had no reason to end. Linux closes a
process's descriptors in `do_exit` -> `exit_files`, **before** the task becomes a
zombie; this kernel did it in `Table::release_exited`, gated on
`Arc::strong_count(&task.fds) == 1` - the wrong question, because `Arc<FdTable>` is
cloned for *reading* too (`current_fds()`, `fds_of`, `pidfd_fd_table`), so a table
no task named could be over-counted forever; and `released` is set
unconditionally just above it, so one failed test leaked the table for the rest of
the boot. The heartbeat named the shape exactly: `gone slot 12 ... fds=3 strong=2
sharers=0` - two `Arc`s and not one task naming the table, the extra clone made
**before** `exit()` was entered. The gate now asks whether any **live** task still
names the table (`share_count == 0`, a pre-pass **counter** over running tasks with
the same `Arc::as_ptr`, skipping already-exited members so the last one out of a
`CLONE_FILES` group is the one that closes it - a `u64` bitmask would have been
the wrong shape, since `MAX_TASKS` is 256 and slots 0 and 64 would alias) and
refuses the kernel's table **by
name** rather than by count - Linux asks this of `files->count`, which only a
`task_struct` holds. Machine counterfactual on one installed image, two kernels
differing only in this gate: `t-exit-files`'s two claims (`a thread group's exit
closes the descriptors it held`, `a task killed inside a park still closes its
descriptors`) are **FAIL/FAIL -> ok/ok**, verdict `FAILED -> PASS`, and `cargo new
hello` returns. The pin is a `t-*` program because `Table` is
`target_os = "none"` only; it forks, and both children are deliberately unreaped
when their claim is made so "closed at exit" and "closed at reap" cannot be
confused. `docs/notes/03-filesystem.md` §3.47.

**item 360** (2026-11-27). **A saturated ring's occupancy cannot count
arrivals, so a fast transfer lost its edges - FIXED, pinned.** `rustup default
stable` with concurrent component downloads moved zero bytes a second while
`Ctrl+C` still interrupted the program at once. The wire and the concurrency were
ruled out first (`two.c`: 200 MiB per connection at 27 MB/s; `many.c`: 1.2 GB over
six connections at 66 MB/s; both `poll(2)`, both zero stalls, both against a
host-local server, because the mirror itself moved 0.15 -> 10.8 MB/s between
runs). The variable is the **wait door**: `poll(2)` 66 MB/s zero stalls,
level-triggered `epoll` 52 MB/s zero stalls, `epoll` + `EPOLLET` frozen ~3 s of
every 6 s - and `epoll_wait` woke on its own 500 ms timeout every time, with
`ioctl(FIONREAD)` answering a non-empty queue on **814** of those timeouts.
`read_arrival_number` used `recv_queue()` - the ring's **occupancy**, a level - so
with a 64 KiB ring refilled four-plus times per 4 ms `service()` poll, every
sample landed on the same saturated 65536 and no arrival was ever counted. It is
now `read_bytes + recv_queue()` (`Channel::Tcp`'s new `read_bytes`, bumped in
`tcp_recv` after `dequeue_stream`; `MSG_PEEK` moves neither): draining moves one
term up and the other down so the sum stands still, an arrival moves only the
occupancy so the sum only grows - monotonic, which `record_arrivals` needs because
it counts a change in either direction. The shift went `<<16` -> `<<4` (`tcp::State`
has eleven values). The write side stays a `can_send()` sample on purpose:
`EPOLLOUT`'s edge is a state transition and a missed one is harmless, while
`EPOLLIN`'s is fatal. Machine counterfactual: the same six-connection
`EPOLLET` probe reads `MISSED=814` with periodic stalls before and `MISSED=0` at a
steady 52 MB/s after. Pinned by three boot self-test cases on the extracted
`read_number` (`src/net/kunit.rs`): a drain+refill of a full ring *is* an arrival
though the occupancy is the same at both ends, a drain alone is not, and the
number never goes backwards. `t-epoll-socket-edge` was written, measured to pass
on the **unfixed** kernel under TCG, and deleted - the two shapes tried and why
neither could pin it are in `docs/notes/03-filesystem.md` §3.46. Gate: x86_64
`pass=361 fail=0` (kunit 50), aarch64 `pass=355 fail=0` (kunit 49).

**item 359** (2026-11-27). **An unreadable package database is unknown
contents, not a broken image - CLOSED.** `cargo xtask run --mode terminal`
refused the image with `stream did not contain valid UTF-8` reading
`lib/apk/db/installed`, while `cargo xtask rootfs` alone succeeded: the
incremental path reads the installed set to compute a difference, the plain
path never reads what it is about to replace. The database was genuinely corrupt
(machine code where `P:` records belong, from an earlier hand-run `e2fsck -fy`
that made a directory share a block), so the reader was right - but "I cannot
read the set" is not "the image is unusable". `installed_names_in` answers
`Result<Option<Vec<String>>>` so the two are different values, `build_rootfs`
upgrades to a full install on its own, `install_base` clears `lib/apk/db` first
(`--initdb` does not ignore a corrupt database), and `create_user` reads
`/etc/passwd` instead of chrooting. Measured on the image that failed:
`--force-full` installs 356 packages, exit 0, `e2fsck -fn` then reports zero
errors (before it, pass 2 aborted on `/usr/share/helix/runtime/themes`), and
`cargo xtask run --mode terminal` boots to `mpos login:`. 163 `mpos-xtask` tests
pass. `docs/notes/03-filesystem.md` §3.45.

**item 358** (2026-11-26). **`EPOLLET` is an arrival per direction - one count
faked edges on the other side - FIXED, pinned.** With item 357's fix the shell
stays responsive, but `hx`'s runtime still does not finish shutting down: a
`tokio-rt-worker` sat in `epoll_pwait` with its `parks` counter **frozen** while
its leader waited on a `futex` word nobody cleared - a self-pipe wake that was
never delivered. The edge was decided by comparing scans, and §8.0.19's earlier
fix made it one *count* for both directions, so a node that moved it for the read
side fabricated an edge on the write side and vice versa. Measured on Linux
7.3.6 (`build/scratch/etfd/`, twelve programs): `EPOLLET` is **wake-driven** - an
`eventfd` reports every write while its counter is already non-zero (`a.c`), a
pipe every write onto a non-empty buffer (`c.c`), a semaphore eventfd
`EPOLLOUT` on every read 3->2->1->0 (`m.c`) - while the two directions have
*different* rules on one node: a pipe's write side fires only on
**full -> not-full** (`j.c`), a socket's sides are independent (`g.c`, `l.c`),
and a write is never the write side's edge (`d.c`, `k.c`).
`Inode::poll_generation() -> u64` is now `poll_arrivals() -> Option<Arrivals>`
with `Arrivals { read, write }` (`UNSEEN` so an already-ready `ADD` reports
once); each direction compares its own counter, and a node answering `None`
keeps the old comparison. Counts go where the node wakes its pollers: `eventfd`
(write/read), `pipe` (every write; a read only from `was_full`), and the socket's
single pair split into `read_arrival_number`/`write_arrival_number` so
`can_send` stops moving the read side. Found on the way and fixed: `EPOLL_CTL_DEL`
never called `poll_unsubscribe`, so a departed task stayed in the node's
`waiters` for ever - a wake storm, not a hang; it is reconciled now, because one
node watched through two descriptors would be deafened by a plain unsubscribe.
Pinned by five host tests in `src/vfs/epoll.rs`, one per measured row plus the
`DEL` half (whose claim is read off the *node's* waiter count, since the
instance's list was already right), with
**both** counterfactuals run: `eventfd` answering `None` fails exactly the two
eventfd tests, and folding the pipe's two counters into one fails exactly the
`k.c` claim - the one a single count cannot serve.
`docs/notes/03-filesystem.md` §3.44.

The gap §3.44 named is closed (§3.44a): a terminal's arrival rule was measured on
Linux 7.3.6 (`build/scratch/pty/y.c`, after three harnesses whose own bugs had
produced plausible wrong tables), and `pty`/`tty` answer `poll_arrivals` now. The
rule is one table, and two of its rows are the opposite of a pipe's: a pty's
write side fires on **this end's own write** and on **the peer's read**, not on a
full → not-full dip, and the discipline's **echo** is the master's read-side
arrival but *not* the slave's write-side one - the terminal talking is not the
program talking. The slave's read side counts "readable content grew" (raw: each
byte; canonical: each completed line, even beside an unread one; an `EOF`, which
adds no byte anywhere), which is why it is a counter on `LineDiscipline` rather
than a length compared against a stored one. The four counters live in one
`TtyArrivals` block shared by the pair through `Arc`, because every one of them
moves on the *other* end's action. Two pins - one per end, one per direction -
with four counterfactuals (peer-read bump, echo guard, per-line vs per-byte,
the `EOF` bump), each failing exactly its own claim. `TO_MASTER_MAX` remains a
named divergence (mpos 64 KiB, host measured 20480, slave's capacity unstable).
**And the machine counterfactual, because a host pin cannot make this one**:
the installed image was booted twice, once with both `poll_arrivals` arms back
at `None`, and a probe on the serial console read one byte per wake so later
keystrokes landed on a still-non-empty queue. Pre-fix it woke **once** (`a`) and
never again - `b`, `c` and `q` were invisible, which is the editor freeze in
miniature; post-fix it woke **four** times, in order.

**item 357** (2026-11-26). **`hx` quits and the shell burns a core - `poll`
floored every wait at one tick - FIXED, pinned.** `apk add helix`, `hx`, `:q`:
the shell never comes back, `^C`/`^Z` only echo, and the machine stays busy. Four
earlier suspects were measured and dropped (the `exit`/`exit_group` path finishes
and writes its `Retired`; a worker's `Tgid` is its leader's; `epoll_wait`'s
`collect()` loses nothing) - the shell's last syscall is **271 = `ppoll`**. The
reading that found it is the heartbeat's `parks` counter: **~200 a second** on an
idle shell, each park lasting **4.02 ms of a 4 ms tick**, watching `fd=0` (a tty,
`no_waker=0` - it has a waker). `poll_wait` floored *every* wait at one tick, and
that floor belongs only to nodes that cannot announce their own readiness
(`timerfd`, `eventfd`, signalfd). It now asks
`Inode::ready_without_waker()` - the trait's own answer, `false` by default and
`true` for `timerfd` - and sleeps to its deadline or a real wake when every node
can push. Counterfactual on the machine, same image and probe: `parks`
`7664 -> 8902 -> 11376` before, `147 -> 147 -> 147` after, and with the shell
asleep again `hx` -> `:q` -> an `echo` prints and the prompt returns. Pinned by
`t-poll-idle` (both machines, default sweep): a `poll` on a pipe with nothing to
read must time out, wait its whole timeout, and take at most 50 involuntary
context switches where a ticking wait takes 250 - counted from
`/proc/<pid>/stat`'s `nivcsw`, so the claim is a count and not a clock.
`docs/notes/03-filesystem.md` §3.43, whose tail also records the three deploy
faults that had earlier readings coming from a kernel that was not the one just
built.

**item 356** (2026-11-26). **`hx` quits and the shell never comes back - the
thread group was counted by the wrong rule - FIXED, pinned.** `apk add helix`,
`hx`, `:q`: the editor closes, the shell never prints a prompt, `^C`/`^Z` only
echo. Read in a guest with the heartbeat kernel and the serial line driven as a
pty (after `hx` runs the terminal is raw, so input goes to a dead process and the
shell cannot be the instrument): the editor's leader is **gone**, one
`tokio-runtime-w` thread is alive, and `strace -f` shows `exit_group(0)` →
`+++ exited with 0 +++` beside `exit(0` → `<unfinished ...>` for ever. The group
therefore never died and `sh`'s child wait could not return. The kernel's half is
`/proc/<pid>/status`'s `Threads:`: it was filtered on `!task.exited`, so a leader
that left on the thread door was dropped from the group's census - exactly the
task whose slot the group's identity lives in. Linux's `nr_threads` counts
*members*: the host answers `Threads: 2` there, which is also how the first draft
of the claim (which said `1`) was corrected before anything was changed. Neither
of the two cheap words answers it - `!exited` drops the zombie leader, and
`released` drops it too - so the task now carries the fact itself
(`Task::left_group`, set at `exit`'s thread door and in `end_group_siblings`) and
`Threads` counts members. Pinned by `t-leader-exit` (both machines, default
sweep): a forked group whose leader leaves on `SYS_exit` under a live worker, five
claims read from `/proc` - the zombie leader, the worker's `Tgid` being the
leader's pid, `Threads` counting the zombie, the worker being nobody's child, and
the group's death being collectable at the leader. Two wrong turns are recorded
with it (a `released` filter, and freeing the exec-ended siblings' *slots*, which
panicked `t-exit-group` with `there is no task 7`). The machine counterfactual is
the report itself: on the fixed kernel `hx`, `:q!`, then `echo STILLBACK` is
echoed **and executed**. `docs/notes/03-filesystem.md` §3.42.

**item 355** (2026-11-26, corrected). **The stall after item 354 is the route, not
the guest - and the first reading of it was wrong.** `rustup` printed
`downloading 6 components` and appeared to stop; with `RUSTUP_LOG=debug` on the
heartbeat kernel it is measured *moving* (23 091 h2 `Data` frames, 430
`WindowUpdate`s the guest sent, every counter balanced, 266 heartbeats never
missed). Throughput, though, read 0.41 MB/s for 110 MB - and the first explanation
(a pipe/copy cost in this kernel) died under a reversal: the same two shapes in
the opposite order on the same image both reach **~10 MB/s**, host speed, and a
pipe measured with no network at all (`dd` into `cat`) does 256 MiB in 0.17-0.30 s.
The spread 0.15 -> 10.8 MB/s follows *when* the run happened, not the shape, so
the earlier "the guest moves 0.4 MB/s" was a measurement of the mirror's CDN edge
during those minutes - `AGENTS.md` §5's "a recorded measurement is about the
machine that made it", which is why this item is corrected rather than left
standing. What remains is the variance (a congested edge, or a path the guest
handles worse than a Linux host): the separating reading is per-minute
`/proc/net/dev` counters on a run that *is* slow, and it belongs to
`docs/notes/10-performance.md`, not here. `docs/notes/03-filesystem.md` §3.41's
tail.

**item 354** (2026-11-26). **A refused run flushed one span and waited on another,
and the guest stopped with the interrupts off - reproduced, diagnosed, fixed.**
Reported as `rustup default stable` freezing the machine; this time it was read
end to end. `ensure_run` chose its `NeedsFlush` arm with
`span_blocked_by_dirty(block, RUN_BLOCKS)` (sixteen sets) and then flushed
`flush_blocking(block, width)` (the run's own width), so a dirty way inside the
first and outside the second took the arm for a block the flush never touches;
the flush answered 0 and the fallback park's condition - `set_in_flight(block)`,
the head block's own set - was already true, so the loop re-derived the same two
answers with a critical section taken and dropped each turn. The tick starved:
the serial log stops dead while QEMU holds 99.7 % of a core, which is why this
never looked like a queue of parked tasks (`blk submits=65777 retires=65776`).
One door now answers the refusal with the run's own width (`Cache::run_refusal`,
`RunRefusal::{Flush, Wait}`), and both waits sleep on `span_in_flight(block,
width)`. Pinned by `cache::tests::a_run_waits_on_the_span_it_was_refused_for`
(its counterfactual - the sixteen-block window back in the door - reddens it),
and the machine counterfactual is the freeze itself: the same image and probe ran
25 minutes on the fixed kernel with `submits=962838 retires=962838` and every
claim balanced. The image also needed `e2fsck -fy` first (21 repairs, one
multiply-claimed block shared with an interrupted rustup unpack), and after the
freeze was gone rustup stalled at `downloading 6 components` with no host socket
and a live machine - a *different* stall, named as the next reading.
`docs/notes/03-filesystem.md` §3.41.

**item 353** (2026-11-26). **A claim's give-back released the claim and left every
waiter asleep - and an owner was recorded as a slot number, which a later tenant
inherits.** Reported as `rustup default stable` on the guest freezing the whole
machine with a probability. `Cache::forget_abandoned` answers "this holder is
gone" by clearing the flags, the owners and the ways the claims marked `loading`,
and handed back **nobody**: every other end of a claim (`end_fill`, `end_run`,
`end_write`, `end_flush`) drains `claim_waiters` and the claimed slots' own
lists, and a task parked on such a wait sleeps with `u64::MAX` as its deadline,
so the released claim's waiters never ran again. The liveness question it asked
was `sched::task_alive(slot)`, a bare slot index a reaped task's slot hands to
the next tenant - the class `AGENTS.md` §5 records and `docs/notes/` §6.90
settles: a dead owner under a reused slot read **alive** (the claim never given
back, every later reader of the block parked for ever) and a live claim could be
given away to a stranger. The record is now `ClaimOwner { slot, generation }`
(`sched::slot_tenant` answers the pair), a give-back accumulates the tasks it
released into `Cache::released`, and each of the five doors that can give a claim
back wakes them outside every borrow. `flush_all` also stops after a pass that
claims nothing instead of spinning around a slot another task's flush holds.
Pinned by `a_claim_given_back_hands_its_waiters_back` (its counterfactual, the
old give-back, prints `[TaskId(10)]` where the test wants `[TaskId(9),
TaskId(10)]`) and `a_claim_belongs_to_the_tenant_that_took_it_not_to_its_slot`
(a slot-only comparison answers *true* for the next tenant). The freeze itself is
not yet reproduced against a heartbeat build, and the end-to-end pin - a task
that dies holding a claim leaves the cache usable - is still owed
`docs/notes/03-filesystem.md` §3.40.

**item 352** (2026-11-26). **A flush a missing read asks for takes the sets that
blocked it, not the first 64 dirty slots the scan reaches.** `ensure_run`
answered "a set of this span is dirty" with `flush_dirty(64)`, and `take_dirty`
is an unordered scan, so one small miss could write back megabytes of unrelated
blocks. `take_dirty_blocking`/`flush_blocking` claim only the span's sets; a
zero answer parks on the flush claim instead of flushing around it. Pinned by
`vfs::ext4::cache::tests::a_blocking_flush_takes_only_the_sets_it_was_asked_about`;
the guest timing that would isolate the amplification is still owed
`docs/notes/03-filesystem.md` §3.39.

**item 351** (2026-11-25, re-landed 2026-11-26). **An ext4 write-back block
cache: a create is one device write instead of seven - 2.6-5x on the guest -
re-landed after the flush-claim hole was found and closed.** Six to seven device
writes per create were the cost (`query-blockstats`: ≈7 writes and 28.1 KiB per
empty file, 0.39 ms per write), and holding edited blocks in the cache (watermark
256) cut the guest's create 4000 from 11 s to 4-5 s, `rm -rf` 4000 from 6 s to
2 s, a 20 MB `dd` from 5 s to 1-2 s and untarring 2000 files from 9 s to 5 s.
The first landing (`66cb1a1`) was reverted (`5189d75`) after a power-loss probe
left `/etc/shadow` as NUL bytes and `e2fsck` named block 311982 as claimed by
both inode 379 and the bench's 20 MB file - a bitmap page in the cache that no
longer agreed with the device, so the allocator zeroed a block another inode
still owned. The hole was a **run opening a second way for a block whose only
copy was in flight to the device**; `begin_run` now skips that block (the
claim's bytes are authoritative and `cached_block` waits for the claim), pinned
by `vfs::ext4::cache::tests::a_run_does_not_place_a_block_a_flush_has_claimed`.
The corridor that produced the damage (durability probe, hard poweroff, reboot,
benchmark, hard poweroff) now comes through with `/etc/shadow` intact, inode 379
byte-identical to the pristine image and its block still in use. The measurement,
the corruption evidence and the guard are `docs/notes/03-filesystem.md` §3.38.

**item 349** (2026-11-25). **A directory read that deletes as it goes lost
every name it skipped, and that is why `rustup` could not unpack - FIXED,
pinned.** `rustup` answered `failed to extract package: IO receiver for
'…/rust-std-x86_64-unknown-linux-musl/…/libcore-….rmeta' disconnected`, and its
`toolchain uninstall` then answered `Directory not empty` on a directory that
looked empty to `ls`. The cause was the directory descriptor's position: both
`getdents64` and `getdents` stored an **ordinal index** into a listing that was
re-read on every call, so a caller that unlinks the entry it was just handed -
busybox `rm -rf`, Rust's `remove_dir_all`, `find -delete`, `rustup`'s unpacker -
shifted every later entry one place earlier and the next call resumed past the
entry that had moved into the skipped slot. Only directories with more entries
than one `getdents` buffer lost names; ten files were fine, 3000 files answered
`Directory not empty` and left `f100`, `f1000`, `f1001` behind. Linux's `d_off`
is a cookie that addresses the directory data (ext4's is the byte offset of the
next record), which is why an `rm -rf` works there. The file description now
carries a cookie from a new `Inode::read_dir_positioned` (trait default keeps
the ordinal, for the read-mostly namespaces); ext4 reports each record's block
offset and RamFs its child's inode number, which is monotonic and leaves a
survivor's cookie where it was when a neighbour is removed, so the sweep's
RamFs root serves it too; both doors write the next record's cookie as `d_off`
and the last record the measured `0x7fff_ffff`. Pinned by
`vfs::ext4::tests::read_dir_positioned_cookies_are_record_offsets_that_survive_a_deletion`,
`t-readdir-delete` (300 files through a 512-byte buffer, unlinking as it walks,
then 1200 through `remove_dir_all`; default sweep), and a guest rerun of the
3000-file `rm -rf` (RC 1 before, 0 after). 9p keeps the ordinal - reporting the
server's own `d_off` is the work that closes it. `docs/notes/03-filesystem.md`
§3.36.

**item 348** (2026-11-25). **A directory with more than 512 subdirectories
could not be renamed - FIXED, pinned.** `rustup` answered `Invalid argument` on
renaming its extracted `rust-docs/share/doc/rust/html` into the toolchain. The
rename's reach check (`subtree_contains`, the "not into its own subtree" rule)
walked the **source tree downward** and answered **true** - refuse - once it had
visited 512 directories, so a legal rename was refused by a bound unrelated to
the question. Linux walks **up** from the destination (`is_subdir`); the check
now does the same through `..` until the ancestor or the root, and the source's
size no longer enters. Pinned by `t-rename-big` (513 subdirectories, one past the
old bound; both machines, default sweep). `docs/notes/03-filesystem.md` §3.35.

**item 347** (2026-11-25). **Two writers of one directory block could land in
the wrong order and resurrect a dirent - FIXED, pinned.** `rm -rf .rustup/`
answered `Data consistency error` for four names; the image shows dirents whose
inodes have `Links: 0`, one of them a regular file where a toolchain directory
had been - a name over a freed and **reused** inode. `update_block` edited the
cache page, copied it out, released the cache and wrote it; two tasks updating
the same block (a parallel `rustup` in one temp directory) finish their device
transfers in scheduling order, so the **older** copy could land last and put
back the name the newer writer removed. The cache's `loading` claim - the buffer
lock a second asker of a block already parks on - now covers the whole
read-modify-write: `begin_write`/`end_write` around the edit and the device
call, tracked per (slot, owner) so two different blocks can still be written at
once, and released on every path including a declined edit. A concurrent fill
or writer of that block waits instead of loading or copying stale bytes. Pinned
by `a_write_claim_locks_the_block_until_it_ends`; ext4 131 host tests green.
Existing damaged names still need `e2fsck` (it removed these four); what this
removes is their source. `docs/notes/03-filesystem.md` §3.34.

**item 346** (2026-11-24). **A dirent naming a deleted inode is `EUCLEAN` on
Linux, and this kernel answered `EIO` while `stat` hid the state - FIXED,
pinned.** The guest's `stat` reported `Links: 1` for `.rustup/tmp/…/bk/>&` and
`rm` answered `I/O error`. The image says the inode's `Links` is **0** and the
directory entry still names it - the state a killed writer leaves. Measured on
Linux first (a 32 MiB ext4 image with one inode's `links_count` set to 0 under
its entry): `ext4_iget` refuses the inode, so `newfstatat` **and** `unlinkat`
both answer `-EUCLEAN` ("Structure needs cleaning"), not `EIO`. Two defects
here: `Inode::nlink` answered `0` both for "untracked" and for a tracked zero,
and `nlink_of` folded it into the kind's convention (one name), so the damage
was invisible; and the refusal lived only at the bottom of `unlink`, as
`Corrupt` → `EIO`. `nlink` is `Option<u64>` now (`None` untracked, `Some(0)`
deleted) and `nlink_of` reports a tracked count as it stands - `fstat` of an
unlinked-but-open file reads 0 like Linux; ext4's `lookup` refuses a dirent
naming a zero-link inode with a new `VfsError::Unclean` → `EUCLEAN`, so every
path door refuses, as `ext4_iget` does. Pinned by
`a_dirent_naming_a_deleted_inode_is_refused_as_unclean` and the stat test's
`nlink_of(Some(0)) == 0`. The file still cannot be removed (Linux either); what
creates such trees is item 342. `docs/notes/03-filesystem.md` §3.33.

**item 345** (2026-11-24). **`strace pwd` printed one line, and the trace's three
stop-shape defects are fixed.** The guest's `strace` reported
`Stray PTRACE_EVENT_EXEC`, one raw-pointer `execve` and nothing else (the program
itself ran and exited 0). Measured on Linux first, then on the machine, three
independent defects: (1) `PTRACE_INTERRUPT` on an already-stopped tracee was
deferred to a syscall boundary, so `strace`'s `SIGCONT` could run the tracee into
`execve` before the tracer armed (a boot-to-boot race) - it now converts the
existing stop to `PTRACE_EVENT_STOP` at once; (2) a syscall-exit stop was
delivered even when that call's entry stop had never been reported (a lone exit;
`entering, ptrace_syscall_info.op == 2`) - the exit stop is now paired by
`Tracing::entry_reported`; (3) the exec event returned the task-table **slot**
for `PTRACE_GETEVENTMSG` and the in-flight `ENTRY` for
`PTRACE_GET_SYSCALL_INFO` where Linux answers the former tid and `NONE` -
`strace`'s recovery decoded the old argv and re-hid the log. Pinned by the new
`t-ptrace-exec` (both machines); the real `strace 7.2` in a one-shot guest went
from that one line to the full trace, four runs in a row. The legacy (no
`TRACEEXEC`) order is Linux's too now - entry, exit, then the plain `SIGTRAP`
(`exec_trap_after_exit`), pinned by the same program's second phase. **A fourth
defect came out of the same day's Python report**: `rt_sigaction`'s `oldact`
reported the action being *installed* instead of the one it replaced, so
readline's SIGWINCH handler - which saves the previous handler to chain to -
called itself for ever, and a live Python spun in ring 3. Fixed (read the
replaced action before installing; validate both buffers first) and pinned by
four claims in `t-rt-sigaction`, whose first and last redden on the pre-fix
kernel. `docs/notes/` §6.121.

**item 344** (2026-11-24). **`/proc/meminfo` was three keys, and the parser behind
`rustup`'s memory query requires eight - FIXED, pinned.** §8.0.21 left open
whether the memory-limit query falls back to `/proc/meminfo`; reading the crates
says what it would meet. `rustup` 1.29.1 `diskio::unpack_ram` asks
`effective_limits::memory_limit()`, `effective-limits` 0.5.5 calls
`sys_info::mem_info()`, and `sys-info` 0.9.0's `mem_info()` opens this file and
*requires* `MemTotal`, `MemFree`, `Buffers`, `Cached`, `MemAvailable` (or
`SReclaimable` + `Shmem`), `SwapTotal` and `SwapFree` - a missing key is its
`Error::Unknown` (the `sysinfo failure` string). This kernel printed three, so
the parse failed at `Buffers` after the open and the read had both succeeded.
Fixed: `meminfo_text` writes all eight keys in Linux's order, the memory this
machine does not have (buffer cache, swap) reads **zero** rather than a
plausible number, and the counters it does not keep are omitted rather than
zeroed. `MemAvailable` is `MemFree` because ext4's block cache is bounded and
not reclaimable. Pinned by a host unit test on the text and `t-meminfo` on both
machines (ungrouped); the host run also caught that real Linux omits the unit on
bare counters, so the `kB`-on-every-line claim is guest-only.
`docs/notes/` §8.0.22.

**item 343** (2026-11-24). **The `rm -rf` pair, measured: one explained, one
narrowed.** `rm -rf .rustup/` answered `can't stat '…/bk/': Bad address` and
`can't remove '…/clippy/LICENSE-MIT': I/O error`. Re-run as a probe on the image's
own copy: the `EFAULT` does **not** reproduce (absolute path, `fstatat` through the
parent's dirfd, with and without the trailing slash all answer `0`), and the
`EIO` **does** - through a path and through `unlinkat(dirfd)`. The file is healthy
(`nlink = 1`, `size = 1081`) and so is its directory (a fresh file created and
unlinked in it answers `0`), so the earlier "zero-link inode" reading is wrong for
this case: what `unlink` refuses is that inode's **blocks** (`free_blocks_of`),
and Linux's ext4 answers `EIO` for an inconsistent bitmap too - i.e. the honest
answer to a tree a killed install left half-written, which is the missing
journal/write-ordering of item 342 rather than a wrong refusal. The `EFAULT`'s
leading hypothesis (a failed `remove` leaving a record a later `readdir` frames
from changed bytes) is **measured and excluded**: the raw directory bytes are
byte-identical before and after the refusal (`bytes=80`, same hash, same three
records) and the file is untouched, so the refusal is clean. **And the traced run does not reproduce either**: `gtrace busybox rm -rf
/root/.rustup/tmp` on a fresh copy of the same image returns **0** (`calls=3890`,
tree gone), so both symptoms are **state-dependent**, not properties of this
kernel's `unlink`/`stat`: the same file that answered `EIO` in one boot was removed
cleanly in another. Item 343 therefore closes with one reading retracted (the
zero-link inode), one hypothesis excluded by measurement (a damaged record), and
both symptoms attributed to the tree our own killed writes left behind - the
remedy is item 342's metadata write-back and ordering, not the refusal paths.
`docs/notes/08-security-hardening.md` §8.0.20.

**item 342** (2026-11-24). **An ext4 write costs a millisecond, and that is the
acceptance's remaining gap - measured, not fixed.** The install completes but its
command does not return inside 2 300 s, so a probe wrote the same bytes to tmpfs
and to the ext4 root: 32 MB in 4 KiB writes costs **8 573 ms** on ext4 against
242 ms on tmpfs (host ~17 ms), 64 KiB writes **6 278 ms** against 26 ms, and 500
small files **1 195 ms** against 35 ms (host ~1 ms). So ext4 writes run at
3.7-5.1 MB/s and a small file costs 2.4 ms - the bytes dominate, not the request
count (widening 4 KiB to 64 KiB buys 1.4x), and tmpfs is fast in both shapes, so
it is the block layer and ext4's write path. The next change is named: make a
sequential *write* ask the device for a run, as `1002f7f` did for reads, with the
same table as its before/after - and measure the per-file cost's split before
designing anything. **That split is now measured** (`build/scratch/wcost/c.c`):
`mkdir` **1 917 µs**, `create` **1 324 µs**, `rmdir` 1 135 µs, `unlink` 875 µs,
`write(2 KiB)` 601 µs, `open+read+close` 274 µs, `stat` 55 µs (tmpfs 32-139 µs
throughout; host 1-8 µs), and `fsync` only 36 µs *after* 300 writes - i.e. every
metadata block reached the device synchronously, one call at a time. So the room
is in **metadata write-back** (cache the inode table / bitmap / group descriptor
and flush on a boundary), not in the data path: batching a write into a run can
address at most the 601 µs `write` line, and widening 4 KiB to 64 KiB already
moved the data path only 1.4x. **The write calls are now counted from the code**:
one `create` is six blocks - inode bitmap, group descriptor, superblock, the new
inode's table block, the directory's data block, the parent's table block - and
six of those at 0.5-1 ms *is* the measured 1 324 µs (`mkdir` adds the new
directory's block and inode, hence 1 917 µs; `stat`, with none, 55 µs). So the
change is a dirty-block cache flushed on a boundary, or a journal - a design
change whose crash semantics belong in `docs/notes/03-filesystem.md` before any
code moves (§3.32 records them: allocations may be deferred and recomputed at
mount, a referenced block may never be marked free, the link is written last).
**A painted-window reading** (`rust_timer` paints `sp-0x40..sp-0x600` with
`0x5a`, the `#PF` report counts the zeros at the fault): `zeros at rsp for 0xd0
bytes, first pattern at +0xffffffffffffffff`. So 208 bytes at the fault's `rsp`
were painted and then **zeroed by something** - one word short of 216 =
`[u64; 27]`, the size of `deliver_at_trap`'s register buffer, the only object of
that size on the timer path - and no pattern survives anywhere above because the
handler's own frames consumed the painted window. The next version paints deeper
and carries a **pass counter**, to tell a previous invocation's unfilled buffer
(innocent, its frame is above the fault's `rsp`) apart from a live writer.
**The delivery frame is now measured**: `deliver_at_trap`'s 216-byte register
buffer sits at `sp + 0x110 .. sp + 0x1d8`, the fault's `rsp` shares that `sp`'s low
twelve bits (same frame depth), and the 208 painted-then-zeroed bytes end 0x40
*below* the buffer - so the zeros are a local area at the frame's bottom, not the
buffer, and the fault is a stack-pointer shape inside `preempt_at`'s inlined body.
The next boot answers one comparison - is the faulting `rsp` in
`[regs-0x110, regs)` or in `[regs, end)` - and picks which of the two to fix.
**The create-count is pinned by an instrument, and the seventh write is gone**:
`a_create_costs_this_many_device_writes` mounts the host fixture on a counting
device. It first measured **seven**, one more than the walk of the code predicted;
the extra was the new inode's own record written twice - zeroed by `alloc_inode`
and then stamped as the child's header - so `new_inode` now makes that one edit
(`write_new_inode`) and the instrument measures **six** (2026-11-24). The
remaining six still reach the device one call at a time: the write-back cache is
the rest of item 342's claim. `docs/notes/10-performance.md` §10.7b.

**item 341** (2026-11-24). **The standard cgroup2 mount point was missing, and
that is what ended `rustup`'s install - FIXED, pinned, guest-verified.** A clean
`rustup toolchain install` ran 2 404 s, downloaded and unpacked components, and
then failed the same way three times: `error: can't determine memory limit:
sysinfo failure` (the `sysinfo` crate's I/O error). A bounded print in
`open`/`openat`/`newfstatat` names the reads: `/proc/self/cgroup` (fd 3) then
`/sys/fs/cgroup/cgroup.controllers` (stat), three times, and **`/proc/meminfo` is
never opened** - the crate decides cgroup v2 from `0::/` and requires that file.
This machine's sysfs had no `/sys/fs` at all, so the standard mount point did not
exist and the (already honest, controller-less) cgroup2 view was never mounted
where a program looks. Fixed: sysfs carries `/sys/fs` + `/sys/fs/cgroup` as
directories, the initramfs `init` mounts the view there, and `t-cgroupfs` pins
both halves at the standard path. Guest-measured: `cgroup.controllers` is **0
bytes**, `cgroup.procs` lists the machine's pids, `/proc/self/cgroup` reads
`0::/`. **The acceptance is met**: a 2 301 s clean install leaves a *complete* stable
toolchain inside the guest (`bin/{cargo,rustc,rustdoc,…}`, read back with
`debugfs`) and `rustc --version` answers `rc=0` in **4 s**. `sysinfo failure`
still logs three times (the query wants `memory.max`, which this machine honestly
does not have) and the install command does not return within 2 300 s - a
throughput question, not a correctness one. The resume contract of item 340 was
armed through two runs (~50 min) without firing, and the jump to zero did not
recur in either; it is left out of the tree rather than shipped unexercised.
`docs/notes/` §8.0.21.

**item 340** (2026-11-24). **A ring-0 page fault was delivered as a userspace
signal, and it hid itself - FIXED.** Chasing item 339's
`tokio-rt-worker … segfault at 0 ip 0`, the fault's error word decodes as `0x10`
- `P=0, W=0, U=0, I/D=1` - a **supervisor** instruction fetch at address zero,
i.e. a kernel jump to nothing. `rust_page_fault` decided "user fault" from the
faulting *address* (`addr < 1 << 47`) and from `rip < 1 << 47` instead of from
the ring the trap came from, so that ring-0 fault took the user tail: it reported
a user fault, queued `SIGSEGV`, and `deliver_at_trap` built a handler frame **out
of a kernel trap frame** - writing `RIP = 0` and a direct-map `RSP` into the
program's context (`mpos: badinput … at_trap=true ip=0x0 sp=0xffff800078362cf0`).
That is the "bad resume" item 339 recorded: a kernel bug arriving as a userspace
`SIGSEGV` two steps from its cause, with a kernel stack pointer in a register
file a program then restored. Fixed by gating the signal tail on
`cs & 3 == 3` - the test `trap_common` already makes - while the address-based
COW, demand and stack resolution stays, so the kernel's own writes into user
memory still resolve. Counterfactual, same image and same boot script: before,
`segfault at 0 ip 0 … error 10` + `PFDIAG` + `trap sig=11`; after,
`KERNEL PANIC: #PF at 0x0 (INSTRUCTION_FETCH) rip 0x0 cs 0x8 rsp …`. The
kernel-`#PF` report now prints the fault's register file, the stack depth read
back from `TSS.RSP0` (`gdt::kernel_stack_top()`) and 64 raw stack words.
**The jump to zero itself is still unexplained**: 784 bytes into a 32 KiB stack,
with the switch-resume contract (written, tried, not kept - it published
`base..top` per dispatch and did not fire) excluded. A second crash on
2026-11-25 sharpened it: `rsi = 27 = ABI_REG_COUNT`, `rax`/`rdx` bracketing a
27-word stack array and `rbp = 0` - the register shape of `capture_trap_regs`,
the object the earlier paint named (216 bytes) at the same frame depth. The
report now prints the last trap delivery's buffer range and says whether the
fault's `rsp` is **inside** it; the next crash answered `outside`. An interim
reading took `[rsp]=0` with `cs=8` for an `iretq` into ring 0 at RIP 0 with the
timer stub's saved `TrapRegs.rip` zeroed, and the registers restored with it
are a `capture_trap_regs` call's (a tick inside a signal delivery on behalf of a
user task). The stub keeps the interrupted RIP in a callee-saved register and
compares it after `rust_timer` (phase 1) and `rust_enter_user` (phase 2); the
next crash printed **neither** phase line, so the stub's frame is
untouched and the `iretq` reading is retired - the fault is a **`ret` to a
zero**, with `[rsp - 8]` the popped slot. The report's scanned "return
addresses" are stale words (one lands mid-instruction), so the x86_64 kernel now
builds with `force-frame-pointers` and the report walks `rbp`, printing each
frame's saved return address; a frame with a zero `ret` names the caller, and a
chain that ends at a zero `rbp` is the stack-pointer shape. The first chain
named **`deliver_at_trap`** (its return lands after `rust_timer`'s service-table
call) with `rbp` intact and `rsp = rbp - 0x218` - the function's **frame
bottom** - so the `ret` popped a never-written zero: the **saved `rsp`** is
wrong, not the `rip`, which is why the RIP probe stayed silent. The stub now
stashes the saved `rsp` too and prints `timer frame rsp changed in phase N`.
It printed nothing on the next crash either, and the walk's frame 0 was
`rust_timer`'s own tail-call epilogue (`pop rbp; jmp *0xe0`) with
`rbp - rsp = 0x210` again - the frame is intact, so the zero is the **call
target**: the linker now names `.got` (`__got_start`/`__got_end`) and the report
scans it for zero entries, printing each by address, so the next crash names the
corrupted slot or excludes the table. That scan came back **`0 zero entries of
1226`**: the GOT is excluded, and the registers (`r13` = `&TABLE`, `r12` =
`TABLE_DEPTH`'s address) place the fault inside `with_table`'s critical section.
The report now also dereferences those two words and prints the service table's
(data, vtable) and the vtable entries the timer path calls, for the same
name-it-or-exclude-it answer. Both tables came back clean (0 zero GOT entries,
no zero vtable entry, and the two data words are a borrow flag and a depth
counter - 0 is their normal value). What is left is the **return address a call
pushed** being 0, which a call cannot push: `capture_trap_regs` now reads its
own return-address slot before and after its stores and prints a change. That
stayed silent, so the same check now brackets `deliver_at_trap`'s own steps
(after the capture, after taking the pending signal, before and after building
the frame) and names the phase a change first appears at. Both stayed silent on
the next crash, whose shape moved one push deeper and whose frame walk landed in
the panic's own reporter; the registers still bracket `capture_trap_regs`' entry
after its `push rbp`, and its return-address slot reads **0 there** - a call
pushes a constant, so the guard also prints at the doorway when it is entered
with nothing to return to. An in-kernel DR0-DR3 watchpoint run then showed the
watched stack words are **born zero** (initialisation/soft-float spills), so the
slot is unwritten rather than scribbled. The only dynamic call in the scheduler
is `Task::body: Option<Box<dyn FnOnce()>>` - `body()` in `task_entry`, right
after its `with_table` - a `call_once` through **vtable + 0x18**; `task_entry`
now checks the fat pointer before the call and prints
`mpos: task body data … vtable … call_once …` when the vtable is not a
kernel-image address or the entry is zero; it stayed silent, so that fat pointer
is fine too. The arch `Gate::capture_trap_regs` is now `#[inline(always)]` - the
register copy lands in `deliver_at_trap` and the disassembly has no call or jump
to it, removing a return-address slot from the frame the crash is in. That is a
hardening of the shape, not a demonstrated fix. Still open: the audit of
`rseq::tick`'s `read_user` in interrupt context. The
`rm -rf` `I/O error` reading is **superseded** (item 346: Linux answers
`EUCLEAN`, and the tracked zero the `stat` called `Links: 1` was this kernel's
masking); the `stat` `Bad address` remains unexplained and named.
`docs/notes/08-security-hardening.md` §8.0.20.

**item 339** (2026-11-22). **A connecting socket reported itself readable, and a
send on it said `EPIPE` - FIXED, pinned.** A guest `rustup toolchain install`
failed `client error (Connect) … tls handshake eof` while `curl` to the same URL
in the same boot answered `200`; a packet capture shows the failing client's
connection established at the TCP level with **no ClientHello ever sent**. Two
predicates disagreed with Linux: `socket_ready`'s TCP arm said `read: can_recv()
|| closing || !may_recv()`, and smoltcp's `may_recv()` is false in SYN-SENT, so a
handshake in flight reported itself readable (`epoll_wait` answered `EPOLLIN` at
once); `tcp_send` said `EPIPE` whenever `!may_send()`, which is also false for
those states, so a send on a connecting socket named a break and raised
`SIGPIPE`. Measured on Linux 7.3.4 (`build/scratch/connt/c2.c`): `poll` on a
SYN-SENT socket answers 0, `send` answers `EAGAIN` with no signal, and an
`epoll_wait` on a socket whose connection completes answers `EPOLLOUT`. Fixed by
`read: can_recv() || closing` and by threading the wait for `SynSent`/
`SynReceived`; the end-of-stream case the removed clause covered is the
`closing` set (a received FIN is CLOSE-WAIT). Pinned by the new `t-connect-ready`
(thirteen claims, both machines; its guest arm on the pre-change kernel is the
counterfactual). **Two more defects fell out of the same acceptance**: a
never-connected socket answered `EPOLLIN` (Linux answers `EPOLLOUT|EPOLLHUP`,
`0x14`) and `EPOLLET`'s edge was a scan difference rather than an arrival, so a
caller that drained a socket between scans was never told about the next
arrival; and an `EPOLL_CTL_ADD` made while another thread was parked never joined
that wait. All three fixed (`SocketInode::poll_hup`,
`Epoll`'s parked-waiter join, `Inode::poll_generation`/`Entry::et_gen` - the
last of which item 358 replaced with `poll_arrivals`/`Arrivals`, one counter per
direction), pinned by
`t-connect-ready`'s twenty-two claims. The acceptance now reaches the component
downloads and stops at a `tokio-rt-worker … segfault at 0 ip 0` - measured
2026-11-23 as a `rt_sigreturn` whose frame bytes carried `RIP = 0` and a
kernel-stack `RSP` (`mpos: badapply … at=src/syscall/linux/proc.rs:534`, the
frame measured good at build time), with a second, non-kernel variant where
rustup's own tokio worker `SIGKILL`s its stuck `rustc` proxy
(`mpos: kill9 sender=17 comm=tokio-rt-worker target=21 code=0`) - whose reading
is a **broken syscall-gate resume**: a guard at the door fired with
`rip=0x0 rsp=0xffff8000…` (a kernel stack as the program's stack), so the frame
was written without a user context - to chase next (`docs/notes/`
§8.0.19).
`docs/notes/08-security-hardening.md` §8.0.19.

**item 338** (2026-11-22, x86_64 half closed; aarch64 open). **The
debug-register ABI was absent - FIXED on x86_64, pinned; aarch64 still a named
gap.** No request reached `DR0`-`DR3`, `DR6` or `DR7`: `PTRACE_PEEKUSER`/
`POKEUSER` accepted only the register file, so a debugger could not arm a
hardware breakpoint or a data watchpoint (and item 333's one read-only
instrument was unavailable). Linux 7.3.4 measured the contract
(`build/scratch/dr/dr2.c`, `dr3.c`): `u_debugreg` at 848, `sizeof(struct user)`
912, DR0-3/DR6/DR7 at 848/856/864/872/896/904, **DR4/DR5 (880/888) `EIO` on
write and 0 on read, at/past 912 `EIO`**, and a write watchpoint reporting
`SIGTRAP` with `si_code = 4` (`TRAP_HWBKPT`), `si_addr` = the storing
instruction's address, `rip` after the store. Now: per-task `DebugRegs` in the
trace state, loaded on every return to user code on both doors (three trap stubs
+ `rust_syscall`) behind a one-word "loaded for which slot" cache that `alloc_slot`
forgets (a slot is reusable), the `PEEKUSER`/`POKEUSER` area with Linux's
refusals, and a `#DB` arm that parks with a queued `SIGTRAP`/`TRAP_HWBKPT` record.
Pinned by the new `t-hwbreakpoint` (parent arms DR0/DR7, the child's store stops
it, `GETSIGINFO` names the address, disarm + resume without injecting the signal
lets the child exit having run the store once; DR4/DR5 and offset 912 refusals
are claims). Counterfactual: the same program on the pre-change kernel answers
`EIO` and fails. **The trap the fix found**: `TRAP_HWBKPT` is 4, which is also a
`CLD_*` code, so without `SignalInfo::fault` the record rendered `si_addr = 0`
while the kernel had queued the right address. **AArch64 remains a named gap**:
its shape is `u_hwdebug_state` and a watchpoint's `SIGTRAP` comes from
`ESR_EL1.WnR`; that machine's `gaps` list leaves `t-hwbreakpoint` out by name.
`docs/notes/08-security-hardening.md` §8.0.18.

**item 337** (2026-11-22). **A tracer's breakpoint was reported one instruction
early, and AArch64's `brk` was not a breakpoint at all - FIXED, pinned.** Item
333's tracer counted zero hits at an address its own crash dump proves executed.
Two defects, one per machine: x86_64 rewound the tracer's `rip` by one (a comment
claimed Linux's tracer did that; Linux 7.3.4 reports `addr + 1` and the debugger
subtracts), and AArch64 had no `ESR_EL1.EC` `0x3c` (`BRK`) arm, so a planted
`brk #0` fell into the EL0 fault classifier and killed the program with a
`SIGSEGV` read off the stale `FAR_EL1`. Fixed by deleting the rewind and adding
the arm (traced `BRK` = breakpoint stop, a program's own = `SIGTRAP`). Pinned by
the new `t-ptrace-poketext` (patch a live function, resume until the child calls
it, assert the stop's `ip` and that the restored instruction still runs); its
guest arms are the counterfactuals. With the fix the same tracer and the same
address now report hits at once - 24 in the first window after `SIGINT` - which
is the measurement item 333 continues from.
`docs/notes/08-security-hardening.md` §8.0.17.

**item 336** (2026-11-22). **`PTRACE_GETSIGINFO` answered a record nobody queued
- FIXED, pinned.** Found while chasing item 333: the in-guest tracer's byte dump
printed `addr=0x0` beside the kernel's own fault line `addr=0x3f033ff8`. The
door zero-filled the `siginfo_t` and wrote only `si_signo` plus a code guessed
from the stop's kind, while the record the tracee is about to be handed - the
fault's `si_code`/`si_addr`, a sender's `si_pid`/`si_uid`, a timer's handle - was
queued all along by `send_fault_signal`/`send_signal_info`. Fixed by peeking the
queued record (`sched::pending_record_of`, `RtQueue::first_of` for a real-time
signal) and rendering it through the one `SignalInfo::to_wire` that a handler's
frame and `sigtimedwait` already use; a stop whose reason is not a signal
(`event != 0`, or `SIGTRAP | 0x80` from `TRACESYSGOOD`) does not consult the
table. Measured: real Linux `signo 11 code 1 addr 0x500000000`; this kernel
before `signo 11 code 0 addr 0x0`; after, Linux's own answer. Pinned by
`t-ptrace-fault-stop`'s "and GETSIGINFO names the fault" (the fixture faults at
a non-zero address on purpose, so a zero-filled answer cannot pass).
`docs/notes/08-security-hardening.md` 8.0.16.

**item 335** (2026-11-22). **A private mapping of a frame-backed object was a
second name for it - FIXED, pinned.** Found by the aliasing probe item 333
proposed (two live anonymous mappings, fork copy-on-write both ways, eight
threads, and a `memfd` mapped shared twice and private once - all clean on
Linux and on the guest except the last). The private view wrote `0x66`, and
reading the object through the descriptor answered `0x66`; a shared write of
`0x77` then changed what the private view read. `mmap` recorded the range as
`VmaKind::Frames { shared: false }` - whose own doc promises "a write through
it is a private fault that never reaches the object" - but the fault path
mapped the object's frame with the VMA's permissions, so it was writable from
the start and no copy was ever made. Fixed by carrying the private bit in
`Claim::Frame`, copying in `adopt_claim` (`private_copy`, which also hands the
object's frame reference back) and the same in `populate_in`'s non-faulting
arm, so the two doors cannot drift. Measured counterfactual: the new
`t-mmap-memfd-private` FAILs "a private write does not reach the object
(object 0x66)" and "a shared write does not reach the private copy (private
0x77)" on the pre-fix kernel and PASSes on the fixed one and on real Linux.
**It is not item 333's cause**: with the fix installed the alacritty exit probe
still dies (`rc=139`, `[1e0079]` and `[1e004f]`).
`docs/notes/08-security-hardening.md` §8.0.15.

**item 334** (2026-11-21). **`PTRACE_SINGLESTEP` across a syscall ended the
machine: `MSR_FMASK` masked IF but not TF — FIXED, pinned.** `arch/src/arch/x86_64/syscall.rs:66`
wrote `MSR_FMASK (0xC000_0084)` as `(1u32 << 9)` (IF) only, so a single-stepped
`syscall` raised its `#DB` after the instruction had switched to kernel ring: the
trap arrived as a kernel-mode exception and the kernel answered `KERNEL PANIC:
debug (vector 1)` with `cs = 0x8`, `rflags 0x102` (TF set). Linux masks TF on
syscall entry for exactly this reason — the tracee's flags return through `R11`
and `sysret`, so the stop still arrives, in user ring. Now `(1 << 9) | (1 << 8)`.
No test exercised `PTRACE_SINGLESTEP` at all, which is how a request the kernel
advertises could ship a machine-killer; `t-single-step` pins it (a traced child
making real `getpid` calls under a walk: host 2729 stops, guest 2730, and the
pre-fix kernel prints one claim then panics). **The aarch64 half landed in the
same round**: its step is `SPSR_EL1.SS` *and* `MDSCR_EL1.SS`, armed on the EL0
return path rather than in `UserFrame::resume`, and its exception class is
`0x32`, not the `0x36` guessed first (the wrong number read the stale `FAR_EL1`
and killed the program one instruction at a time). The lane now walks too (19
stops, where x86_64 counts 2729 for the same child - the emulator raises a
guest-armed step only for blocks it translates while the step is armed, so the
pin's bar is per machine). `t-signal-trap-door` was reading aarch64's handler
register file at x86_64's offsets and now carries both layouts.
`docs/notes/08-security-hardening.md` §8.0.14.

**item 331** (2026-11-21). **A thread's recorded stack top was its parent's
— FIXED (bookkeeping).** `spawn_thread` (`src/sched/runtime/child_exit.rs`) wrote
`let stack_top = parent.stack_top;`, so a worker thread's faults were judged
against the group's main stack (`0x3f…`) instead of its own `mmap` stack
(`0x7e…`); `resolve_stack_growth` then always took its `addr >= stack_top` exit.
The answer (SIGSEGV for a fault below a fixed-size thread stack) was already
Linux's; the books now name the right map, which is what the next reading of the
reproducible `disk$0` crash needs (`docs/notes/08-security-hardening.md`
§8.0.11). No behaviour change to pin, stated there rather than pretended.

**item 333** (2026-11-21). **The `disk$0` crash is NOT settled: the same
binary exits 0 on real Linux — OPEN.** §8.0.12's "no kernel defect" rested on
each link of the chain being legal on its own; the guest image's own
`/usr/bin/alacritty` plus its library closure, run on this host under a headless
compositor (`build/scratch/alac/host-run.sh`), exits **0** on the same `SIGINT`.
Reproduced without a human, and since then narrowed to three facts that each
rule a hypothesis out:

* **No signal is needed at all.** `alacritty -e /bin/true` on the image's own
  compositor — the child exits by itself, nothing is sent — still dies
  (`rc=139`, `[1e0079]`, `died of signal 11`). So the recursion needs no signal
  at all; `SIGINT` only made the moment repeatable. The protocol stream below
  corrects where in the app's life it happens: **window setup**, not teardown.
* **The drop chain is a cycle, not a deep structure.** With the kernel's stack
  ceiling lifted and `ulimit -s 262144`, the run descends the whole **256 MiB**
  and faults below it (2, 8 and 32 MiB died at their limits the same way).
* **Recycled memory is not the corruption.** A probe that fills 8 MiB with
  `0xaa`, unmaps, and maps again (four times, plus three after a forked child
  fills and exits) reads `first=0 dirty=0` every time: a fresh anonymous page is
  zero here as on Linux.
* **The guest never gets to its first frame.** `WAYLAND_DEBUG=1` on the app's
  own stderr, same binary, same `-e /bin/true`, real Linux under headless weston
  against the guest's own compositor: the two streams are not comparable line by
  line (weston 16 in the image advertises `wp_alpha_modifier_v1`,
  `wp_commit_timing_manager_v1` and `wp_fifo_manager_v1` on top of the host's 15,
  so they diverge at line 13, 125 `global` events against 105), but the landmark
  counts are: the guest creates the five cursor subsurfaces (`get_subsurface` 5,
  `set_sync` 5) and then **zero** `create_region`, **zero** `create_buffer`,
  **zero** `attach`, against the host's 5/6/6 after the same five. So the
  recursion starts between the cursor subsurfaces and the first buffer.
* **The dispatch is jumped into, and its first caller leaves no return
  address.** Dumped maps plus a resolved caller chain at the first hit
  (`GT_MAPS=1`; one `write(2)` per line, because per-word writes interleaved and
  split lines): `rsp+0 = 0x13`, `rsp+8 = ld-musl +0x4b88b` - which `objdump`
  shows inside `exp`, where no caller can return, so that word is stale and the
  first entry is a **jump**. Every deeper hit has `rsp+8 = alacritty +
  0x1e51a9` (after the `call *%rax` at `+0x1e51a7` in the same function) and
  `rsp+0 = 0x2`, the key; the first entry's argument is `0x13`. On real Linux
  the same function is entered **once** (key `0x11`) and returns. Instrument
  lesson: a breakpoint on a prologue's first byte is taken before the pushes, so
  the word above `rsp` is not the return address - resolve it against the maps
  before believing it names a caller.
* **The crash site, and how the recursion calls itself.** The crash ip's bracket
  is a file offset, not a vaddr: the text `PT_LOAD` sits `0x5000` in, so the
  faulting push is at vaddr `0x1e504f` and the function's prologue at
  `0x1e5048` (§8.0.13's correction; every earlier breakpoint, including the
  `0x1df331` one, was armed `0x5000` away). With `PTRACE_POKETEXT` repaired
  (item 337) the tracer counts its traps: the frames descend `0x48` each, every
  level's return address is offset `0x1e51a9` - the instruction after
  `call *%rax` inside the same function - and the pointer it calls is read out of
  the structure (`mov -0xb8(%r12),%rax; cmp $0x2,%rax; ...; call *%rax`). It is
  self-recursion through one call site, i.e. a cyclic callback chain.
* **The breakpoint cannot be the discriminator.** Arm it in the no-signal
  teardown on real Linux under the tracer (five runs): unarmed, 2 of 2 end in
  `munmap` … `exit_group` with zero `SIGSEGV` stops; armed at `0x1e5048`, 2 of 2
  take two `SIGSEGV` stops, never reach `exit_group`, and one faults at
  `rip=0x7`. Planting the trap changes Linux's own outcome; on the guest the same
  probe takes no hit in its window because tracing the teardown slows it past
  the window. The next reading must be read-only: a write watchpoint on the
  callback slot (`DR0`/`DR7`). Linux's own half of that ABI is now measured
  (`u_debugreg` at offset 848, DR4/DR5 refusing `EIO`, a write watchpoint
  reporting `SIGTRAP` with `si_code 4` and `si_addr` the instruction address),
  which makes **this kernel's missing debug-register ABI a named gap of its
  own** - `PTRACE_POKEUSER` refuses every offset past the register file - with
  aarch64's `u_hwdebug_state` shape as its second half. That gap has to close
  before the watchpoint reading can be taken.

The dying thread's final six returns are `poll`→1, `read`→23, `read`→−11
(`EAGAIN`), `poll`→−4 (`EINTR`), `rt_sigaction`→0, `rt_sigreturn`; the host's
same thread ends in a `munmap` storm then `exit_group(0)` and never executes
that destructor at all. Closed along the way: the "never blocks / 23 % of a
core" lead (0.6 % at 35 s of uptime; crash also at 30 s and 60 s, so not a
startup window), `CLOCK_MONOTONIC` monotonicity (`jumps=0`), the `LD_PRELOAD`
free detector (void: it reports "double free" on the host too), and the absent
vDSO (§6.136) which stays a named divergence rather than evidence. Next reading
proposed: a frame-aliasing check — one physical frame mapped at two addresses
(or into two tasks) is the shape that silently corrupts a Rust object graph, and
it is checkable as a kernel invariant plus a user-space probe.
`docs/notes/08-security-hardening.md` §8.0.13.

**item 332** (2026-11-21). **The reproducible `disk$0` crash is Linux's chain,
end to end — and the program's own `SIGSEGV` handler has no stack — CLOSED, no
kernel change.** Measured: the stack walks down one page per fault to
`RLIMIT_STACK` (`n=1`, extent exactly 8 MiB, no jump, no `mremap`), the 2049th
page is refused as Linux refuses it, `SIGSEGV` is delivered to the program's
handler (`handler=0x22e0f0`, `default=false`), `SIGINT` is delivered earlier
while the stack is shallow with `flags=0x14000004` (`SA_ONSTACK` clear), and the
handler then cannot run on the exhausted stack. The ad-hoc diagnostics that
produced this are removed; the shape is pinned by `t-signal-no-altstack`
(negative) beside `t-stack-overflow` (positive). `docs/notes/08-security-hardening.md`
§8.0.12.
