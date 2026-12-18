# §8 Phase 8: Security Hardening (Low Priority)

Part of the split `docs/notes/` evidence library — routing for every `§N.M` pointer is in
[index.md](index.md). Section numbers are unchanged from the original `NOTES.md`.

## Phase 8: Security Hardening (Low Priority)

### 8.0 A userspace process could panic the kernel — **fixed: a file is not one buffer**

`dd if=/dev/zero of=/tmp/x bs=1M count=700` used to end in a kernel panic and QEMU exit `35`. The cause is now read off the machine's own report rather than inferred, and it was neither of the two things first written here:

_Anchors:_
- (§5.1/§5.2) took the cheapest half of that away: mapping too much is now a
- VMA and nothing else. What remains is the work the old plan named: make

#### 8.0.1 A fault that cannot get a frame answers like Linux's OOM killer — **DONE (2026-10-30)**

The section above was the *shape* of the failure (a file is not one buffer, a mount's budget answers `ENOSPC`). This is the fault path's own answer, and it was a **wrong shape rather than a missing one**: `populate_in` asked the frame …

_Anchors:_
- **Named residuals, so the next reader does not think this closed R.8.** (1) The
- `ENOMEM`, not the allocator's. R.8 now says exactly that.

### 8.1 ASLR — **DONE** (four landmarks; `ET_EXEC`'s own address deliberately not one of them)

Measured on Linux before writing any of it, over 64 runs of the same program each time: a position-independent binary's code base, its heap anchor and its `mmap` page all move by amounts of the order of a tebibyte, and a process's stack …

_Anchors:_
- **Not done, and each one is a decision rather than an oversight**: no `vdso`
- (§3.3) and a `MAP_FIXED`-free `mmap` hole review would both want this layout

### 8.2 seccomp

- `SECCOMP_MODE_STRICT` — **done**. Latched via `seccomp(2)` (`op=0, flags=0, args=NULL`) or `prctl(PR_SET_SECCOMP, 1)`, and read back with `prctl(PR_GET_SECCOMP)` (0 unconfined, 1 strict). It is the real Linux allow-list, not a …

### 8.3 User Stack Canary — **DONE** (kernel side)

`AT_RANDOM` is now filled from the kernel ChaCha20 pool (RDRAND + boot-epoch + tick seeded) at every exec — **16 random, per-process, per-boot bytes** — which is exactly what musl/glibc derive `__stack_chk_guard` from, so a stack-protector …

### 8.4 `memfd_secret(2)` — the one gap whose honest answer is `ENOSYS` — **MEASURED AND PINNED** (2026-10-29)

`memfd_secret(2)` (447 on both machines) is the last number in the syscall table whose answer here is `ENOSYS`, and until this entry it was a *named* gap rather than a measured one: the row said "secret memory: the pages must be absent …

### R.8 (moved from ROADMAP's status board) — the allocator failure path, still open

8.0: **a userspace process could panic the kernel** — fixed for the case that was reproducing (a ramfs file grew as one `Vec`, and a 128 MiB contiguous `realloc` is an order the buddy allocator never serves), and tmpfs now has a byte …

_Anchors:_
- **§8.0.1 (2026-10-30) took the fault path's half of "give the process something to lose instead of the kernel":** a fault that cannot get a frame now ends the …

#### 8.0.2 The allocator's failure path is a named gap, and the measurement that says why — **named** (2026-10-30)

§8.0.1 took the fault path's half of R.8: a fault that cannot get a frame ends the process with Linux's OOM `SIGKILL`. The other half — "the global allocator still panics" — is where R.8 stays open, and this note records the measurement …

_Anchors:_
- **What stays named** (and why it is a gap and not a TODO): the allocator's
- VMA table (item 136), tmpfs `size=`/`nr_inodes=` (item 139), attributes (§3.20),

#### 8.0.3 That last sentence was wrong: a program reached it, and the reserve is why — **named** (2026-11-19)

§8.0.2 closed with "the panic is currently unreachable by a program rather than merely unexplored". It is reachable, and a browser reached it in ordinary use: `docs/notes/07-chromium-analysis.md` §4ag's five-run boot ended with

_Anchors:_
- The doors §8.0.2 closed were the ones where a *single* userspace request is

### 8.0.4 A page table's missing frame was answered as "your address is busy" — **FIXED** (2026-11-20, item 324)

§8.0 named two remaining ways a process's own request could end the machine, and this was the quieter one. Nothing panicked: `mmap` simply answered the wrong refusal, and the path that would have said `ENOMEM` never ran.

_Anchors:_
- `sched.taken_page_returns_claimed_frame` (§4ai, `Err(PageTaken)` → `Resolved`)
- **Still open, and it is the rest of §8.0:** the global allocator's failure path.

### 8.0.5 An allocation that could not be served now says so, and stops — **the honesty half FIXED** (2026-11-20, item 325)

`KernelHeap::alloc` has never panicked: it returns a null pointer, speaks its own refusal line (`mpos: heap exhausted: N bytes …`, §8.0.2) and lets Rust decide what a null means. What Rust decides, with no `#[alloc_error_handler]` in the …

_Anchors:_
- (`docs/ARCHITECTURE.md` §3 — no new `mm → sched` edge, and `cargo xtask depgraph`
- `&mut Table` **by design** (§6.181), so a kill shape here would turn one death
- Linux's OOM answer (§8.0.1, pinned). This handler cannot know that context, so it

### 8.0.6 The first user-facing body that could be told "not now" — **FIXED for the mapping files** (2026-11-20, item 326)

§8.0.5's remainder named fallible collections as the way to make exhaustion survivable: a growth a caller can be told `ENOMEM` about, instead of a growth that ends the machine. This is the first one, and it was chosen by arithmetic rather …

_Anchors:_
- The guest transcript in §8.0.5 ends `heap: no frames left for order 9 (1245184
- **Where §8.0's general half starts, and why it is not a `try_reserve` either.** The
- `Vec<u32>` of flags; its growth is fallible now, but the *contiguity* demand remains

### 8.0.7 The rule this section kept re-learning: a program-steered length must not be one flat buffer

Four times in one thread the machine stopped in the same shape, and each time the caller was a collection whose length a program steers:

_Anchors:_
- What is left of §8.0's original item is the general refactor: every other
- `map_frames` still insert VMA descriptions after admission. §5's GPU/compositor

### 8.0.8 A queued fatal signal's death names itself — diagnostic, LANDED (2026-11-20, item 328)

A page fault reports at its own door (`segfault at <addr> ip <rip> ... error <N>`), and a trap reports its vector; a **queued** fatal signal has no such door. It is delivered where the task next enters the kernel, and its default action …

### 8.0.9 An overflowed stack is a fault the program's own handler receives — pin, LANDED (2026-11-20, item 329)

A guest report ended in `error 6` at `sp - 8` with `sp` on a page boundary, 8.24 MiB below `0x4000_0000`: a `push` past the stack's ceiling. `USER_STACK_MAX` and the default `RLIMIT_STACK` are both 8 MiB, so refusing growth there is …

### 8.0.10 A `maps` reader that parked under the address space's lock ended the machine (2026-11-21, item 330)

**Measured, by a shell command in the guest:** `grep … /proc/613/maps` printed one `poll spin` line and then, before any output, the machine stopped:

_Anchors:_
- (`docs/notes/` §10.5). The callback therefore ran a park inside `with_table` **and** inside

### 8.0.11 A thread's stack book was its parent's (2026-11-21, item 331)

Found by reading `clone`'s thread path while chasing a 100%-reproducible `disk$0` crash: `src/sched/runtime/child_exit.rs`'s `spawn_thread` recorded

### 8.0.12 The reproducible `disk$0` crash: the chain is Linux's, and the handler has no stack (2026-11-21, item 332)

A desktop program died on `Ctrl+C` every time, and the fault line looked like a kernel answer that could be wrong:

_Anchors:_
- `sigaltstack` + `SA_ONSTACK`) is `t-stack-overflow` (§8.0.9). A program that

### 8.0.13 The same binary exits 0 on Linux: §8.0.12's "no kernel defect" was premature (2026-11-21, item 333)

§8.0.12 ended with "no kernel defect is demonstrated". A demonstration was still owed, and it is cheap: run **the guest image's own binary** on real Linux. It runs there, because the image's whole library closure comes out of the image …

_Anchors:_
- So something here does make a difference, and §8.0.12's chain — "the program
- `docs/notes/06-process-management.md` §6.136) is still a real, named divergence —
- `rt_sigreturn` — which also closes §8.0.12's open question: `poll` **does**
- `PTRACE_POKETEXT` repaired (§8.0.17) the tracer finally counts the trap it

### 8.0.14 `PTRACE_SINGLESTEP` across a syscall ended the machine: `MSR_FMASK` did not mask `TF` (2026-11-21, item 334)

Chasing item 333 the tracer was taught to single-step the tracee (`GT_STEP=<n>`), and the guest answered with a machine-killer instead of a trace:

### 8.0.15 A private mapping of a frame-backed object was a second name for it (2026-11-22, item 335)

Item 333's remaining reading was "the app's object graph is silently corrupted into a cycle", and the sharpest way a kernel corrupts one is **aliasing**: two mappings that should be independent sharing physical memory. The probe written …

### The mechanism

`mmap` records a frame-backed mapping as `VmaKind::Frames { object, offset, shared }` (`src/syscall/linux/proc.rs`'s `frame_backed` arm) and the field's own doc says what `shared: false` means: "a `memfd` mapped `MAP_PRIVATE` aliases the …

### The fix

Three places, one rule: a private `Frames` page is copied before it is adopted.

### The pins

`user/tests/src/bin/mm/t-mmap-memfd-private.rs` asserts the fourth probe's claims through the descriptor (`pread`) as well as through the two mappings, so the object's own bytes are read by a door no mapping shares. It is in the default …

### 8.0.16 `PTRACE_GETSIGINFO` answered a record nobody queued (2026-11-22, item 336)

Chasing item 333 with the in-guest tracer, the byte dump above printed `addr=0x0` **beside the kernel's own** `mpos: fault door ... addr=0x3f033ff8`: the kernel knew the faulting address, and the door a tracer asks was not answering it.

### 8.0.17 A tracer's breakpoint was reported one instruction early, and AArch64's `brk` was not a breakpoint at all (2026-11-22, item 337)

Item 333's in-guest tracer had armed `PTRACE_POKETEXT` breakpoints at addresses that the crash itself proved were executing and counted **zero** hits, while `PTRACE_PEEKTEXT` read the patched byte back as `0xcc` the whole time. Two defects …

### 8.0.18 The debug-register ABI: a watchpoint that does not change the program (2026-11-22, item 338)

Item 333's last read-only instrument was a **data watchpoint**: a breakpoint planted with `PTRACE_POKETEXT` changes the program under test (the traces above show it changes Linux's own teardown outcome), while a watchpoint on the object …

_Anchors:_
- (`crate::hal::SignalInfo`'s one-bit origin, §6.102's rule) and the same stop

### 8.0.19 A connecting socket reported itself readable, and a send on it said `EPIPE` (2026-11-22, item 339)

The report was a guest `rustup toolchain install stable`, which failed with `client error (Connect) … tls handshake eof` while `curl` to the same URL, in the same boot, answered `200`. The mirror, the DNS answer and TLS 1.3 were all fine …

_Anchors:_
- (`docs/notes/03-filesystem.md` §3.44, item 358).
- (59)** - blocked on block-device I/O inside `execve`, uninterruptibly, for

### 8.0.20 A ring-0 page fault was delivered as a userspace signal (2026-11-24, item 340)

Item 339's acceptance kept ending with `tokio-rt-worker[NNN]: segfault at 0 ip 0000000000000000 sp ffff8000… error 10`, and the error word is the whole story once it is decoded: `0x10` is `P = 0, W = 0, **U = 0**, I/D = 1`. The `U` bit is …

_Anchors:_
- **Corrected 2026-11-24 (item 346, `docs/notes/03-filesystem.md` §3.33).**
- `EIO`. Both are fixed and pinned in §3.33.

#### The second crash's register file, and the instrument it bought (2026-11-25)

`curl … | sh` (the rustup bootstrap) reproduced the same fault on a freshly checked image, now with the full register file the report prints:

_Anchors:_
- What remains is the shape itself: the interrupted function resumed with `rsp` at

### 8.0.21 The standard cgroup2 mount point was missing, and that ended `rustup`'s install (2026-11-24, item 341)

Item 339's acceptance had one failure left that was not "slow": a clean `rustup toolchain install stable --profile minimal` ran for **2 404 s**, printed `info: downloading N components` several times, gained `bin`, `etc`, `lib`, `libexec` …

#### Item 340's frame-pointer reading (measured 2026-11-24, same day)

The jump to zero reproduced four times, most recently **before the install even started** (no heartbeat yet: it died inside `rustup`'s first minutes). A diagnostic build with `-C force-frame-pointers=yes` turns the `rbp` walk into a real …

#### The acceptance, met (measured 2026-11-24, same day)

The long run after §8.0.21 — 2 301 s of `rustup toolchain install stable --profile minimal`, with the resume contract of item 340 armed as a passenger — ends with a **complete toolchain inside the guest**:

#### The `rm -rf` pair, measured in the guest (2026-11-24, same day)

The two lines the report carried were re-run as a probe (`r.c/s.c`) on the image's own copy of that tree, and one of them is now explained - differently from the first reading:

### 8.0.22 `/proc/meminfo` was three keys, and its consumer requires eight (2026-11-24, item 344)

§8.0.21 fixed the cgroup read that ended `rustup`'s install, and left one question open: whether the memory-limit query then *falls back* to `/proc/meminfo`. Reading the crates that query is made of answers what the fallback would meet. …

### 8.0.23 The second machine's debug registers: the same watchpoint, an arm-shaped ABI (2026-12-01, item 435)

§8.0.18 closed the debug-register ABI on the first machine and left the second one a named gap: its port had a **no-op** `DebugAccess` (enough to compile), no `PTRACE_GETREGSET`/`SETREGSET` arm for debug state, and `t-hwbreakpoint` in its …

_Anchors:_
- **Cost and the gap that remains.** One atomic compare per return to user mode
- (the same cache §8.0.18 uses); the slot writes happen only when the owning task


### 8.0.24 The delivery-frame record is per core (2026-12-11)

§8.0.20's timer stub compares the trap frame it found against the words a signal delivery planted, and the record behind that comparison (`sched::delivery`'s `START`/`WORDS`/`SP`/`PLANTED_IP`/`PLANTED_SP`) was one global. Every core runs `deliver_at_trap` on its own ring-3 ticks, so on a multi-core machine a delivery on another processor could rewrite the words this core's stub was about to compare against - either hiding a real frame change (the foreign planted pair happened to match) or reporting one that was not this core's. The x86_64 `t-ptrace-attach` 100-cycle SIGSTOP/SIGCONT fixture exercises exactly that shape, and the diagnostic is the only reader of these fields.

The five records are now `[AtomicUsize; MAX_CPUS]`, indexed by `core_index() % MAX_CPUS`; `planted_ip`/`planted_sp`/`last` read this core's slot, and the unit test writes a foreign slot and proves a local note leaves it untouched. The change does not fix the frame corruption the diagnostic reports - that remains open - but it makes the report a statement about the core whose stub printed it.

### 8.0.25 The buddy's pairs are physical, not zone-relative (2026-12-11)

The x86_64 `t-ptrace-attach` crash left a diagnostic behind it: `timer frame rip changed in phase 1: was 0x450660 now 0x0 (task 9)`, then a `#GP` at `iretq`. The zeroed frame sat on a task stack the reaper had freed (the allocator's history read `refs=0, last free src/sched/runtime/task.rs:4150`), and the stack's base was **not a physical block base**: another diagnostic measured `stack 0xffff800079bba000..0xffff800079bc2000 head 0x79bba000`, i.e. an order-3 (32 KiB) "block" beginning 0x2000 into a physical 0x8000 boundary. The allocator's own contract says an order-N block begins on a multiple of its own size, and a small probe found the same shape in the simplest possible call: `alloc_frames(1) answered 0x83000`.

The cause was that the buddy's arithmetic was **relative to the zone**. `Buddy::init` decomposed `[0, frames)` and `free` computed the buddy as `frame ^ (1 << order)`, both in frames counted from `pbase`, while `pbase` was only page-aligned (the first page after the zone's metadata). A zone that began one page off a power-of-two boundary therefore seeded a "64-page block" at `0x?1000` and split it into "order-1 blocks" at `0x?1000`-offsets: the allocator's answers were aligned to the zone, not to physical memory.

The first fix tried was to align `pbase` up to the largest block the zone could hold. It does make every answer physical, and it cost the machine every application processor: the boot's first usable region is 540 KiB below 1 MiB, 128 of its 134 frames went to the alignment and the 15 page-table frames exhausted the rest, and the wire read `smp: no page below 1 MiB for a startup trampoline; 3 processor(s) stay parked`. `every_started_core_answered_the_wake_up` then read `0 ready ... core 1 reached 0 (silent)`, and the vfs case panicked `drain: tasks nobody collects` on the tasks queued to cores that never started. Refused.

The shipped fix keeps the zone's frames and judges the decomposition in **absolute frame numbers**: `Buddy::init` walks `(pbase >> PAGE_SHIFT) + frame`, `free` converts the block before the XOR and converts the merged base back, and the stored free-list links and the state array stay zone-relative (`u32` - one word - because host allocations live above 2^32 frames). Every order-N block now begins on a physical multiple of its size whatever the zone's base, and `Pmm::zone_for` keeps every frame of a small region.

Pins. Host `pframe`: `allocations_are_disjoint` asserts the **physical** base of every answer and runs in a zone placed one page off a block boundary; `a_zone_that_starts_off_a_block_boundary_does_not_merge_frames_that_are_not_buddies` gives a four-frame zone one page of offset, frees every page and proves the only order-1 block it can hand back is the one physical pair, aligned - the relative merge would invent a second. `merging_cascades_all_the_way_up` keeps the aligned zone's full `MAX_ORDER` block. On the machine, `alloc_frames`/`free_frames` assert the base in release, the boot's own `mm::kunit::frames` case exercises the order-1 merge on every boot (`large_block` the 64 MiB one), and `Stack::new` asserts a task stack is a multiple of its own 32 KiB block.

Measured, x86_64, 4 cores: `smp: trampoline page 0x1d000`; `smp: bootstrap stack for 1 at 0x24000..0x28000` (0x24000 = 9 x 16 KiB), 2 and 3 likewise; `3 of 3 application processor(s) running in long mode on their own stacks and parked`; `4 online`; `3 of 3 ready core(s) answered the wake-up`; `4 of 4 core(s) entered their own scheduler loop`; `t-ptrace-attach` `=== PASS`, `kunit 75/0`, with zero `timer frame` and zero `#GP` lines in the serial log; host `1705 passed, 0 failed`. The named boot repeated clean ten times (10 of 10), and the full two-machine gate is `GATE_EXIT=0`: x86_64 370 programs, kunit 450/0; aarch64 369 programs, kunit 432/0.

- **Cost.** One add and one subtract per seed and per free merge step; the free lists, the state array and the metadata size are unchanged.
- **Refused.** Store absolute frames in the links: host addresses make frame numbers wider than `u32`, so the link word would have to grow and every free block's first 16 bytes would become allocator-owned. Align the zone base: measured above, it parks the machine's application processors. Leave the merge relative: the crash above.

### 8.0.26 A pty's input queue grew without a bound — **FIXED for the terminal** (2026-12-12)

The named remainder of §8.0 was "every other user-steerable collection"; this is the first one
since the mapping files, and it was found by reading the door rather than by a crash:
`PtyMaster::write_at` fed the slave's line discipline one byte at a time through
`Tty::receive_byte`, which appended to `LineDiscipline.out` (raw) or `pending` (canonical) with
**no bound**. A program that opened `/dev/ptmx` and wrote to the master it never read could
therefore grow the kernel heap until `KernelHeap` returned null and
`allocation_failed` stopped the machine - the original §8.0 shape, one door over.

Measured on Linux first (`docs/notes/probes/probe_pty_input.c`, a current host, 2026-12-12):
with the slave in raw mode and the master non-blocking, one-byte writes stop at **20480** with
`EAGAIN` (11); the slave then drains exactly 20480, and the next write is accepted. A
**canonical** line is not capped there: a line with no newline accepted more than 16 MiB without
a stop, so Linux's canonical buffer grows under memory pressure instead. This kernel cannot
copy that - its allocator answers pressure by ending the machine - so it holds the raw ceiling
exactly and caps canonical at 64 KiB, a **named divergence** for a canonical line larger than
64 KiB (`docs/uapi/05b`).

The fix: `LineDiscipline::input_len` counts the answer, the completed lines and the line being
edited; `input_room` compares it with the mode's ceiling; `Tty::receive_byte` drops a byte when
full (the console UART and a virtual console's keyboard are interrupt contexts that cannot
wait). A pty master write goes through `Pty::write_slave_backpressure`: it fills what fits,
parks interruptibly on `Tty::input_room` (a read that takes bytes wakes the writers), answers
`EAGAIN` for a non-blocking description with nothing accepted and a partial count when some
bytes landed - Linux's three shapes. `PtyMaster::poll_ready().write` is the room question, so
`POLLOUT` is clear on a full queue.

Pins: host `vfs::tty::tests::a_full_input_queue_stops_the_writer_at_the_linux_ceiling` (raw
stops at 20 480, a read makes room, canonical stops at 64 KiB);
`t-pty`'s "a non-blocking pty write stops at the input ceiling (wrote 20480, errno 11)" followed
by "a full pty's slave still reads its bounded buffer" and "the drained pty master is writable
again", green on the sweep. Full gate `build/gate-8input2.log` exit 0: host `1725/0`, x86_64
`pass=370` kunit `474/0`, aarch64 `pass=369` kunit `456/0`. What stays of §8.0:
the other user-steerable collections, and the allocator's own failure path still halting the
machine for a growth no caller can bound.

### 8.0.27 The DRM blob store was bounded per request, not in aggregate — **FIXED** (2026-12-12)

`MAX_BLOB` (1 MiB) already stopped one `drm_mode_create_blob` from filling the kernel heap, and its
comment said so. The *store* was the hole: `DrmState.blobs` is a `Vec<Option<Vec<u8>>>` that keeps
one entry per live client blob, and nothing counted the entries or their bytes. A program could call
`CREATE_BLOB` in a loop - each request legal, each copy at most 1 MiB - until the global allocator's
failure handler printed its line and stopped the machine: the §8.0 shape one door over from the
pty's queue. Linux has no aggregate ceiling because `drm_property_create_blob`'s failed `kvzalloc`
reaches the OOM killer, which reclaims; this kernel's heap cannot.

The door now answers Linux's `ENOMEM` at two aggregate ceilings: `MAX_BLOBS = 64` live client blobs
(the same width as the card's other handle tables) and `MAX_BLOB_BYTES = 16 MiB` total. A freed slot
is reused before the count is consulted, so a compositor that destroys its damage blobs never sees
either. Both checks happen under the one state borrow that inserts the blob, so two cores cannot
race past them.

Pins: `t-drm-props`' "a client that keeps its blobs is refused once the store is full" and "a client
that keeps megabytes of blobs is refused at the byte ceiling", green on both machines (each loops
one refusal past the ceiling, so a kernel without it fails both instead of exhausting memory). The
counterfactual that sets both constants to `usize::MAX` reddens exactly those two claims and nothing
else: `=== FAIL t-drm-props exit=1`, both `FAIL:` lines in
`build/t-drm-blob-counter2-lane.log`. Full gate `build/gate-drmblob.log` exit 0: host `1725/0`,
x86_64 `pass=371` kunit `474/0`, aarch64 `pass=370` kunit `456/0`.

### 8.0.28 The mount table had no ceiling — **FIXED** (2026-12-12)

Linux 4.9 added `fs.mount-max` for exactly this shape: a local user could create bind
mounts in a loop until the kernel ran out of memory (the advisory behind the change names
`MS_BIND`), and the ceiling is a per-mount-namespace number with a default of 100 000. The
answer on reaching it is `ENOSPC`, a number that has confused enough callers to have its own
kernel-bugzilla entry.

`MountTable.mounts` here was a `Vec` with no ceiling at all. A loop of bind mounts (or
`mount_at`s) added one `Mount` per call, each holding path/source strings and an inode and
filesystem reference, and every addition rebuilds the mount-point table by walking the whole
tree - so the growth was both memory and an O(n^2) refresh, with the allocator's failure
handler as the only stop. The table now carries `max_mounts`, copied into a namespace's copy,
and `mount`, `mount_at` and `bind_mount` refuse the push at it with `VfsError::NoSpace`
(`ENOSPC`). `/proc/sys/fs/mount-max` is the door: it reads the calling namespace's ceiling
and writes it with the same `sysctl_count` rules every other count in `/proc/sys` uses.

Pins: host `vfs::mount::tests::a_namespace_refuses_more_mounts_than_its_ceiling` (three
mounts below a ceiling of three, the fourth `NoSpace`, a released slot serves the next); and
`t-mount-max` - eight claims on both machines, which reads `/proc/self/mounts`, lowers the
ceiling to two above the namespace's current count, watches two bind mounts succeed and the
third answer `ENOSPC`, then restores the original value and unmounts its targets. The
counterfactual that removes the three enforcement checks reddens exactly one claim:
`FAIL: the next mount is refused with ENOSPC` (`build/t-mount-max-counter-lane.log`), while
the value read-back and every other claim stay green. Full gate `build/gate-mountmax6.log`
exit 0: host `1726/0`, x86_64 `pass=372` kunit `474/0`, aarch64 `pass=371` kunit `456/0`.

### 8.0.29 Open file descriptions had no machine-wide ceiling — **FIXED** (2026-12-12)

An `open` builds a `File` - the open file description, holding the inode reference, the cursor,
the flags and the f_owner - and puts an `Arc` of it in the caller's descriptor table. The table's
own growth was already fallible and `RLIMIT_NOFILE` bounded its slots, but nothing bounded the
*descriptions*: a loop of `open`s made one heap allocation each, straight through
`Arc::new(File::new(..))`, until `allocation_failed` stopped the machine. That is Linux's
`fs.file-max` question, and this kernel's answer is the door Linux names.

A `FileBudget` now counts every live description (`File::new` acquires, `File::drop`
releases), with `DEFAULT_FILE_MAX = 65_536`. `FdTable::install`/`install_at_least`, and
`install_at` for an empty slot, refuse past it with the new `VfsError::FileTableFull` ->
**`ENFILE`** - Linux's "open file table full", distinct from the per-process `EMFILE`.
`/proc/sys/fs/file-max` writes the ceiling, `/proc/sys/fs/file-nr` reads `live 0 max`.
The standard three of a new process go through a private unchecked install: a process must be
born with the descriptors POSIX promises even while a user has filled `file-max`, and their
descriptions are still counted.

The per-process half is `MAX_NOFILE = 262_144`: `RLIMIT_NOFILE`'s hard default, and the most a
`setrlimit` may set the hard row to, answering **`EPERM`** past it even for root (`do_prlimit`'s
rule against `fs.nr_open`). Linux's 1,048,576 is 12 MiB of table blocks for a process that
reaches it through a single `dup2`; the machine-wide description ceiling is what bounds the heap.

Pins: host `vfs::file::tests::a_file_budget_refuses_at_its_ceiling_and_forgives_a_release`; and
`t-file-max` - ten claims on both machines. It reads `file-nr`, lowers `file-max` to eight above
the live count, keeps opening `/dev/null` until one answers `ENFILE` (bounded at forty attempts,
so a kernel without the bound runs out of loop rather than machine), releases one held
description and requires the next open to be accepted, then restores the ceiling. The wider
margin and bounded loop are deliberate: the runner shell's own descriptors can open and close
while the program runs, so an exact "two above, third refused" handshake is not a stable reading.
It also reads the hard rlimit as 262,144, requires `1,048,576` to be `EPERM`, and restores the
pair. Counterfactuals: removing the budget check from `install` reddens exactly the `ENFILE`
claim (`build/t-file-max-counter-lane.log`); putting `MAX_NOFILE` back to 1,048,576 reddens
exactly the two hard-limit claims (`build/t-file-max-rlimit-counter-lane.log`). Full gate
`build/gate-filemax2.log` exit 0: host `1727/0`, x86_64 `pass=373` kunit `474/0`, aarch64
`pass=372` kunit `456/0`.

### 8.0.30 The epoll interest lists had a per-list ceiling but no machine-wide one — **FIXED** (2026-12-12)

Each `Epoll` already refused its 1025th entry (`MAX_WATCHES = 1024`), and the comment beside it
named Linux's `/proc/sys/fs/epoll/max_user_watches`. The gap was the multiplication: one process
can create many epoll instances and register the same thousand descriptors in each, and every
entry is a kernel-heap `Entry` holding an `Arc<File>` plus scalars. The new `fs.file-max` bounds
the fd *descriptions* (65 536), but E epoll fds and N target fds with E+N at that ceiling still
allow E×N interest entries - tens of millions of heap objects - and the `Vec` push had no ceiling
of its own.

A `WatchBudget` now counts entries across every live instance: `ADD` acquires, `DEL` releases,
the dead-entry `retain` in `ctl`/`collect` releases what it drops, and `Drop for Epoll` releases
the rest, so the count is live entries and not a latch. The ceiling is
`DEFAULT_MAX_USER_WATCHES = 65 536`, Linux's knob under its own name and path
(`/proc/sys/fs/epoll/max_user_watches`, writable by the same `/proc/sys` rules), and an `ADD`
past it answers **`ENOSPC`** - Linux's answer at that knob, distinct from the per-list
`MAX_WATCHES` answer. The list also asks for its next slot with `try_reserve`, so a heap that
cannot grow the `Vec` answers `ENOMEM` instead of reaching `allocation_failed`.

Pins: host `vfs::epoll::tests::a_watch_budget_refuses_at_its_ceiling_and_forgives_a_release`;
`t-epoll-max` on both machines - it lowers the ceiling to three, registers three eventfds,
requires the fourth `ADD` to be `ENOSPC`, then `DEL`s one entry and requires the fourth to be
accepted, and restores the number. The counterfactual that removes the `watch_acquire` check
reddens exactly the `ENOSPC` claim and the `DEL`-releases-a-place claim
(`build/t-epoll-max-counter-lane.log`); the value read-back stays green. Gate: both arms
separately on the same tree with `MPOS_TEST_LANES=2` - host `1728/0`, x86_64 `pass=374`
kunit `158/0` (`build/gate-epollmax-x86-2lane.log`), aarch64 `pass=373` kunit `152/0`
(`build/gate-epollmax-a64-2lane.log`). A single both-arm invocation at two lanes hit the
repository's known multi-arm TCG timing flake (`t-iret`'s CPU-time-signal claim twice, and
once the aarch64 silent-lane stall); `t-epoll-max` was green in every run.

### 8.0.31 The DRM completion-event queue had no ceiling — **FIXED** (2026-12-12)

`DrmState.events` is a `VecDeque<drm_event::Vblank>` shared by every client of the card, and
`queue_flip_event` pushed one 32-byte record for every event-bearing commit
(`PAGE_FLIP_EVENT` on the legacy flip or `MODE_ATOMIC`). Nothing bounded it: a client that
commits with the flag and never reads could grow the queue for as long as it can commit, one
kernel-heap record per frame. Linux allocates each event with `kzalloc` and fails the commit
`ENOMEM` when that allocation fails; a count ceiling is the same answer before the heap is
exhausted.

The queue now carries an `EventBudget` (the pure counter lives in `crates/gpu/src/events.rs`
so the host suite can drive it). `reserve_flip_event` takes a slot before the commit applies
anything, and also reserves the `VecDeque`'s room for every outstanding slot with
`try_reserve`, so neither the commit nor the completion can allocate; a refused commit calls
`cancel_flip_event`, and `read_at` releases the slot when the event is consumed.
`DEFAULT_MAX_PENDING = 64` - a second of 60 Hz output, 2 KiB of heap - is the ceiling, and a
commit past it answers **`ENOMEM`**, Linux's own failure mode for an event it could not
allocate, before any pixel moves.

Pins: host `mpos_gpu::events::tests::an_event_budget_refuses_past_its_ceiling_and_forgives_a_release`;
and `t-drm-events` on both machines - it drains the card's queue, makes 64 empty event-bearing
atomic commits (Linux serves an empty commit), requires the 65th to answer `ENOMEM`, reads one
event and requires the 65th to be accepted, then drains what it queued. The counterfactual that
raises `DEFAULT_MAX_PENDING` to 1024 reddens exactly the `ENOMEM` claim and nothing else
(`build/t-drm-events-counter-lane.log`). Full gate `build/gate-drmevents3.log` exit 0 with
`MPOS_CPUS=1 MPOS_TEST_LANES=2`: host `1729/0`, x86_64 `pass=375` kunit `158/0`, aarch64
`pass=374` kunit `152/0`. The one-CPU override is deliberate: the four-core lane was
hitting the repository's known multi-core TCG flakes on this host (`t-loadavg` segfault,
`t-futex-requeue`, `t-signal-trap-door`) and this change is not SMP; the DRM event pin is
green on both machines in the same sweep.

### 8.0.32 The network-namespace registry never freed a stack — **BOUNDED** (2026-12-12)

`net`'s `NAMESPACES` is a `Vec<(u64, Stack)>` and the module already named the gap: a net
namespace's identity is a bare number, not a refcounted object, so "nothing frees one - a
namespace whose last task left keeps its stack until the machine stops." A caller could
therefore loop `unshare(CLONE_NEWNET)` in one task and push a whole deviceless smoltcp stack
into that registry per call: the collection had no ceiling and the machine had no way to
reclaim it. (The other namespace kinds are objects with lifetimes; NET is the one that leaks by
construction.)

The registry now has a creation budget - `NET_NAMESPACE_MAX = 64`, exposed at Linux's
`/proc/sys/user/max_net_namespaces`. It is machine-wide rather than per-uid because this kernel
has one user, and its default is 64 rather than Linux's 0 ("unlimited") because the stacks are
a store the heap must bound; both are named divergences. `unshare` takes the place **before any
kind has moved** and the NET arm spends it, so a refusal answers `ENOMEM` with the caller's
UID/UTS/mount/PID namespaces untouched; `clone`/`clone3` with `CLONE_NEWNET` map the same
refusal to `ENOMEM` before creating a child. The budget type lives in `vfs::ns` so the host
suite can drive a copy.

Pins: host `vfs::ns::tests::a_namespace_budget_refuses_at_its_ceiling`; `t-netns-max` on both
machines - lower the knob to one, unshare until refused, require `ENOMEM` and at most one
namespace made, restore the number and require the next unshare to be accepted. The
counterfactual that makes `reserve_net_namespace` answer true without counting reddens exactly
the `ENOMEM` and "at most one namespace" claims (`build/t-netns-max-counter-lane.log`).
Gate: both arms separately on the same tree with `MPOS_CPUS=1 MPOS_TEST_LANES=2` - host
`1730/0`, x86_64 `pass=376` kunit `158/0` (`build/gate-netnsmax-x86.log`), aarch64
`pass=375` kunit `152/0` (`build/gate-netnsmax-a64.log`). A combined invocation lost only
x86 `t-select`'s tv_usec-folding claim, a timing-sensitive TCG reading; both arm runs are
green.

### 8.0.33 The POSIX message-queue registry had a byte budget but no row ceiling — **FIXED** (2026-12-12)

`RLIMIT_MSGQUEUE` charges a queue its maximal byte size (`mq_maxmsg * mq_msgsize`), and the
`mqueue` registry charges that at creation. But the minimum is one message of one byte: a
caller could open a fresh queue with `maxmsg = 1, msgsize = 1` for one byte of its budget and
put a `RegistryRow` (a name `String`, an `Arc<Queue>` and a namespace tag) in the kernel heap,
repeated until the 819 200-byte budget ran out - hundreds of thousands of rows. Linux names the
row ceiling separately: `fs.mqueue.queues_max`, default 256, and `mq_open` answers `ENOSPC` at
it.

`DEFAULT_QUEUES_MAX = 256` now bounds the registry under Linux's path
(`/proc/sys/fs/mqueue/queues_max`, writable by the same `/proc/sys` rules). The check runs
after the name lookup, so `O_CREAT` without `O_EXCL` still opens an existing queue at the
ceiling; only a *new* name is refused, with `MqError::NoSpace` -> `ENOSPC`. `msg_max` and
`msgsize_max` remain the named constants the module header describes.

Pins: host `vfs::mqueue::tests::the_registry_refuses_a_new_queue_at_its_ceiling` (ceiling set
two above the live registry count, two queues made, the third `NoSpace`, unlink releases the
rows); `t-mqueue-max` on both machines - lower the knob to 32, open one-byte queues until refused,
require `ENOSPC` and at most 32 made, unlink everything and restore the number. The
counterfactual that removes the registry check reddens exactly the `ENOSPC` and
"ceiling of 32 was not passed" claims (`build/t-mqueue-max-counter-lane.log`). Full gate
`build/gate-mqueuemax.log` exit 0: host `1731/0`, x86_64 `pass=377` kunit `158/0`, aarch64
`pass=376` kunit `152/0`.

### 8.0.34 A lessee book of strong handles outlives the leases it names — **FIXED** (2026-12-13)

The DRM lease family hands a lessor an id that must keep naming the lease after its descriptor
has gone to another process - `MODE_REVOKE_LEASE` arrives on the master carrying the id, not the
fd - so `drivers/drm/master.rs` kept `LESSEES: Vec<(u32, Arc<LeaseSet>)>`. The strong handle was
the leak: a lease closed **without** a revoke stayed in the table for the rest of the boot, and
`MODE_CREATE_LEASE` needs only the master, so `CREATE_LEASE` then `close` was a user loop that
grew a global kernel table with no ceiling. Measured on the guest: 64 create/close rounds left
`LIST_LESSES` answering **64**, where Linux answers **0** - Linux keeps the book in the lessor's
file and destroys a lease when its file does - and a revoke of a closed id answered **0** where
Linux answers `EINVAL` for a lease that no longer exists.

The book holds `Weak<LeaseSet>` now and prunes dead entries on every insert and read
(`crates/gpu/src/lease.rs`, whose host test drives the book with its own `Arc`s). A live lease is
bounded by its open file description, itself bounded by `fs.file-max` (§8.0.29), so the stored
size is the live leases and nothing else - the create/close loop reuses the one row. Pins:
`t-drm-lease` adds three claims - 64 leases can be created and closed without a revoke, the
lessee list is back at its baseline, and revoking the id of a closed lease is `EINVAL`. The
counterfactual (the old strong-`Arc` book, `build/t-drm-lease-counter.log`) reddens exactly the
last two: `a closed lease is gone from the lessee list (got 64, want 0)` and
`revoking the id of a closed lease is EINVAL (got 0, want -22)`. Full gate
`build/gate-drlease.log` exit 0: host `1732/0`, x86_64 `pass=377` kunit `158/0`, aarch64
`pass=376` kunit `152/0`.

### 8.0.35 A pty registry of strong handles outlives the pair it names — **FIXED** (2026-12-13)

`vfs::pty`'s `PAIRS` held one `Arc<Pty>` per pair, and nothing ever removed an entry - the
comment said the virtual consoles "never leave it", but `/dev/ptmx`'s dynamic pairs were in the
same map. A program could open and close `/dev/ptmx` in a loop and each round left a dead
terminal behind, together with the buffers it had grown - up to 64 KiB of output queue and the
line discipline's input buffer (`TO_MASTER_MAX`, from §8.0.26) - so a few thousand rounds could
hold hundreds of megabytes, and the allocator panics rather than OOM-killing. `/proc/sys/kernel/pty/nr` is the user-visible count,
and Linux falls it back when the last end of a pair closes (measured on the host: `before=3
after_open=4 after_close=3`). This kernel only grew it: on the guest the counterfactual run
(gate `build/t-pty-counter.log`) measured `before Some(12), after Some(20), made 8`.

The pool had a second, independent defect: `NEXT_NUMBER` was a monotonic `u32`, so even if
entries had been reclaimed the 4096th open would answer `ENOSPC` for the rest of the boot. The
numbers are live names, not a sequence to spend once - Linux's pty ida reuses a released one.

The registry is `Registry { pairs: BTreeMap<u32, Weak<Pty>>, vcs: Vec<Arc<Pty>> }` now: an entry
is a weak handle pruned on every lookup and listing, so the last descriptor is the pair's life;
the six virtual consoles are held strongly in `vcs` because a respawned getty must find the
terminal it left (its termios and screen), not a fresh one. `allocate_dynamic` scans for the
lowest free number instead of incrementing a counter, so a closed number is reused. Host pins:
`vfs::pty::tests::a_closed_pair_leaves_the_registry` (drop the last `Arc`, `lookup`/`pairs` no
longer name it) and `a_virtual_console_outlives_its_opener` (the console's address survives its
opener). The guest pin is `t-pty`'s "a closed pty pair returns `/proc/sys/kernel/pty/nr`", which
opens and closes eight pairs and requires the count back at its baseline; it passes on both
machines (`before Some(7), after Some(7), made 8`), and the counterfactual with the old strong
map reddens exactly it (`before Some(12), after Some(20), made 8`). The devpts tests used to
mint a pair with a bare `allocate(...)` whose result they dropped; that fixture now keeps the
binding alive, which is the same lifetime the real device has. The guest `t-devpts` fixture had
the mirror of the same mistake: its `mint()` returned only the number and dropped the master
before the test stat'ed `/dev/pts/N`, so the weak registry reclaimed the pair and the first full
gate after the change failed there on both machines (`stat: ENOENT`); it now returns the master
with the number like `t-pty`'s fixture does, because a pair lives while one of its ends is open.
Full gate `build/gate-pty.log` exit 0: host `1734/0`, x86_64 `pass=377` kunit `158/0`, aarch64
`pass=376` kunit `152/0`.

### 8.0.36 A socket registry with no close hook leaks the session and its port id — **FIXED** (2026-12-13)

`net::rtnl`'s `TABLE` was a `Vec<(usize, Session)>` that `open()` pushed on every
`socket(AF_NETLINK, SOCK_RAW, NETLINK_ROUTE)` and nothing removed: a program that opened and
closed route sockets in a loop grew the table for the rest of the boot, and every dead row kept
its `portid`, so a later bind of the same `nl_pid` answered `EADDRINUSE` where Linux frees the id
with the socket. The same session also held `queue: VecDeque<Vec<u8>>`, filled by every dump
request a caller sent without reading - each `RTM_GETLINK` answers with two link messages and a
`NLMSG_DONE` - so one socket could hold unbounded heap. Linux bounds it with `sk_rcvbuf`: a fresh
route socket's `SO_RCVBUF` measured `212992` on this host, and 250 unread `RTM_GETLINK` dumps
later the first `recv` answered `ENOBUFS`, then the remaining dump messages
(`build/rtnlprobe/probe2.c`, `probe3.c`).

The fix is two doors: `free_entry` hands a route handle to `rtnl::close`, which removes the row
(the hook the uevent family already had), and each session's queue is an
`uevent::AnswerQueue` - a byte-bounded FIFO that charges each answer its payload plus a fixed
per-message allocation cost (the role Linux's `skb->truesize` plays), refuses a whole answer set
that would cross the budget, and leaves a one-shot overflow report that `rtnl_answer` turns into
`ENOBUFS` before the messages already queued. `push_set` is all-or-nothing because a dump cut in
the middle leaves a reader waiting for a `NLMSG_DONE` that never comes.

Pins: host `uevent::tests::an_answer_queue_stops_at_its_byte_ceiling` and
`a_flood_of_small_answers_stops_at_the_budget`; `t-rtnl-max`'s three claims on both machines - a
closed socket's port id binds again, a 1500-dump flood is stopped with `ENOBUFS`, and the drained
payload stays at or under `212_992` bytes. The counterfactual (removing the close hook and raising
the budget) reddens the port-reuse claim (`FAIL: a closed route socket's port id binds again`) and
the flood with its first queued answer instead of `ENOBUFS`, the drain then passing 212 992 bytes
(`build/t-rtnl-max-counter.log`, `build/test-serial.log`).
Full gate `build/gate-rtnl.log` exit 0: host `1736/0`, x86_64 `pass=378` kunit `158/0`, aarch64
`pass=377` kunit `152/0`.

### 8.0.37 A socketpair's SCM_RIGHTS queue is a receive buffer with no ceiling — **FIXED** (2026-12-13)

`vfs::pipe`'s `PipeState.scm` was one `VecDeque<Scm>` per direction, and every `sendmsg` that
carried descriptors appended one entry. A *data-less* `sendmsg` spends no pipe bytes at all, so a
loop of them grew the kernel heap with nothing to stop it; even a one-byte message was bounded
only by the pipe's 64 KiB byte capacity, not by the receive memory Linux's `sk_rcvbuf` charges.
Measured on the host (`build/scmprobe/probe2.c`): a fresh stream socketpair's `SO_RCVBUF` is
`212992`, and with one descriptor per message it holds **278** one-byte messages - 278 sends
accepted, the next `EAGAIN`, and the drain takes 278 messages with 278 descriptors. The datagram
pair answers the same 278. A data-less *stream* send is accepted 1000 times and queues **nothing**
on Linux; this kernel's recorded divergence is that it delivers such a handover, which is exactly
the shape a loop can mint without spending pipe buffer, so it needs the ceiling most.

The queue charges every entry `SCM_MESSAGE_COST` (768) plus `SCM_FD_COST` (8) per descriptor
against `SCM_QUEUE_BUDGET` (212992) - the role Linux's `skb->truesize` plays - and refuses the one
past it with `EAGAIN` (`VfsError::Again`). `PipeState.scm_bytes` holds the sum; a read that takes a
handover returns its charge and wakes a parked writer. A blocking `sendmsg` whose descriptors are
ready but the queue full parks in `wait_scm_room` (interruptible, so a signal is `EINTR`), while
`O_NONBLOCK` answers `EAGAIN`; the check runs before any byte of the message lands, because a byte
written ahead of a refused handover would be sent twice when the caller retries. `send_scm` reports
whether the entry fit.

Pins: host `vfs::pipe::tests::the_handover_queue_stops_at_its_receive_budget` and
`a_data_less_handover_spends_the_same_budget` - both loops stop at 274 entries in the 212 992-byte
budget, and a read makes room; `t-scm-max`'s six claims on both machines - a data-less loop stops
at 274 with `EAGAIN` and the accepted handover arrives with its descriptor, a one-byte loop stops
at 274 the same way, and each read returns room. The counterfactual (the budget raised to 1 TiB,
with the two host pins ignored so stage 1 reaches the guest) reddens exactly the two budget
claims - `accepted 1000, stopped Ok(0)` for both loops (`build/t-scm-max-counter.log`, serial in
`build/t-scm-max-counter-serial.log`). Full gate `build/gate-scm.log` exit 0: host `1738/0`,
x86_64 `pass=379` kunit `158/0`, aarch64 `pass=378` kunit `152/0`.

### 8.0.38 The inotify watch registry never retired a closed instance's watches — **FIXED** (2026-12-13)

`vfs::inotify`'s `REGISTRY` is a global list of `Watch` rows, each carrying its instance as a
`Weak<dyn Inode>` and each counted against Linux's system-wide `fs.inotify.max_user_watches`
(default 8192). A row whose instance has closed is a tombstone, and `sweep_dead()` existed to
remove those rows - but its comment said it was called from "the add path's cap refusal", and no
production caller existed: the only caller in the tree was the unit test
`closed_instances_leave_no_tombstones_after_a_sweep`. `add_watch` instead read
`reg.watches.len() >= max_watches()` over the whole list, tombstones included. A program could
therefore add its share of watches on targets it keeps alive, close the descriptor, and leave
every row holding the machine's allowance for the rest of the boot: every later
`inotify_add_watch` answered `ENOSPC`, for every process. Linux frees a group's marks in
`inotify_release` (`fsnotify_destroy_group`) and returns their charge with the descriptor.

Measured on the host first (`docs/notes/probes/probe_inotify_watch_reclaim.c`, a current Linux,
the probe under a fresh real uid because the count lives on the host's `struct user_struct` and
root's own already carried its services' watches): with `max_user_watches` lowered to 2, one
instance's first two adds take wd 1 and 2, the third answers `-ENOSPC` (28), the instance closes,
and a fresh instance's add is served with wd 1 - `watch-charge-reclaimed=true`.

The fix is one call: `sweep_dead()` at the top of `add_watch`, before the registry borrow that
reads the cap. It stays lazy - a tombstone costs memory alone until a watch is wanted again - and
it cannot resurrect anything: a dead instance's `Weak` cannot upgrade, and its `Drop` only
returns its instance slot. The host pin is
`vfs::inotify::tests::the_add_path_retires_a_closed_instances_watch`: it adds a watch under a key
unique to the test, drops the instance, has a second instance add under the same key, and counts
the rows that key still has. One row is the claim; without the sweep the dead row and the new one
are both there (`left: 2, right: 1`; `build/t-inotify-host-counter.log`). The test holds the module's test lock for its whole body and
`closed_instances_leave_no_tombstones_after_a_sweep` now does the same, so the one other caller
of `sweep_dead` in a counterfactual build cannot clear the row between the adds.

The guest pin is a new claim in `t-inotify-limits`: it adds 32 watches through one instance on
directories it keeps **alive** (deleting a watched target retires its row through
`notify_deleted`, which is a different path), closes the instance, lowers `max_user_watches` to
1, and retries a fresh instance's add until one is served. With the sweep it happens on the first
try - `ok: a closed instance's watches do not hold the watch ceiling (dead 32, reclaimed true)`.
The counterfactual (the sweep removed, the host pin ignored so stage 1 reaches the guest) fails
exactly that claim - `FAIL: a closed instance's watches do not hold the watch ceiling (dead 32,
reclaimed false)` after 300 x 10 ms attempts, `=== SUMMARY pass=0 fail=1`
(`build/t-inotify-counter.log`, serial in `build/t-inotify-counter-serial.log`). Full gate
`build/gate-inotify.log` exit 0: host `1739/0`, x86_64 `pass=379` kunit `158/0`, aarch64
`pass=378` kunit `152/0`.

### 8.0.39 User namespaces had no ceiling and took an owner-table row — **FIXED** (2026-12-13)

Two faults met in one call. `vfs::ns::OWNERS` maps a namespace's number to the `Arc<UserNs>` that
owns it, and `mint_owned(owner)` wrote a row on every namespace creation with no removal path.
A user namespace was registered through that door (`UserNs::fresh(mint_owned(parent), parent,
uid)` at both creation sites) even though its owner **is** its `parent` field and
`Namespace::owner` answers the `User` arm as the object itself. The row was therefore never read,
while its strong `Arc<UserNs>` outlived every namespace the chain had replaced: a task that
unshared once and exited left its whole chain in the table because each child's row held the
parent alive. The second fault is the live loop: `UserNs::fresh` stores its parent, so every
`unshare(CLONE_NEWUSER)` makes the next link from the namespace the caller stands in, and one
task looping the call grows the chain for as long as it runs - `MAX_TASKS` caps tasks, not
namespaces. The kernel already said this shape was fatal under §8.0's panicking allocator for
`CLONE_NEWIPC` (`IpcNs::Drop` frees the four tables); user namespaces had neither a Drop hook nor
a ceiling.

Measured on the host first (`docs/notes/probes/probe_userns_limit.c`). Linux's default here is
125239 (`max_threads / 2` for a 250478-thread ceiling), and the count is per **real uid** and
counts live namespaces. With `max_user_namespaces` lowered to 2 and the probe run as a fresh real
uid (54321): `unshare(CLONE_NEWUSER)` served two live namespaces and the third answered
**`ENOSPC`** (28); `clone(CLONE_NEWUSER)` served two live children and the third answered
`ENOSPC`. The chain experiment (each `unshare` made from the previous namespace) could not reach
the ceiling on this host: `kernel.apparmor_restrict_unprivileged_userns=1` answers `EPERM` to the
second nested call for an unprivileged uid, which is a host restriction rather than the ucount
rule - the two live-shape experiments are the measurement.

The fix has two halves. `vfs::ns::fresh_user_ns` numbers a user namespace with `mint()` and not
`mint_owned`: the owner is the `parent` the object carries, so no row is written and nothing
outlives the chain's last holder. `USER_NAMESPACE_MAX = 1024` then bounds the live chain behind
Linux's path, `/proc/sys/user/max_user_namespaces`, with Linux's measured `ENOSPC`. Two
divergences are named: the count is machine-wide rather than per-uid (this kernel has one user,
as for NET in §8.0.32), and it counts creations rather than live namespaces (the object's last
drop is `mpos-userns`', a leaf the kernel cannot hook, so a successful creation is never
returned). `unshare` takes the user place **before any kind moves** and gives it back when a
`CLONE_NEWNET` refusal empties the word, so a refused word spends neither budget; `clone` takes
it in the phase-1 refusal closure, before a slot exists, and returns it on the one later exit
(`EAGAIN`) that can lose the child.

Pins. Host `vfs::ns::tests::a_user_namespace_is_not_registered_with_an_owner` creates a parent
and a grandchild through `fresh_user_ns` and counts the owner rows across them; the counterfactual
that goes back to `mint_owned` reads `left: 2, right: 0`
(`build/t-userns-owner-counter.log`). `a_released_place_is_not_charged_to_the_budget` drives a
copy: one place taken, a release makes it available again, and extra releases saturate at zero.
The guest `t-userns-max` lowers the ceiling to one, has a **child** unshare until refused (after
the first success the caller stands in an empty user namespace and can no longer write the knob),
requires `ENOSPC` and at most one namespace, requires `clone(CLONE_NEWUSER)` to answer `ENOSPC`
at the same ceiling, restores the number, and requires the next unshare to be accepted. On both
machines: `got 28, made 1`, `clone ... got 28`, restored accepted. The counterfactual that removes
both budget checks reddens exactly the three ceiling claims - `got 0, made 8` and clone `got 0` -
while the restore claim stays green (`build/t-userns-max-counter2.log`, serial in
`build/t-userns-max-counter2-serial.log`).

What this does **not** close: `OWNERS` still keeps one row for every mount, IPC, UTS, PID and
time namespace created, and those rows are retained after the object dies - the user chain was the
fast path (a chain of objects, not one row per call), while a long loop of `unshare(CLONE_NEWNS)`
still grows the table by an entry per call. Those objects live in five crates and a row holds
their owner strongly, so the next round is the per-kind lifetime: a `Drop` hook for the two kinds
the kernel owns (`IpcNs`, `MountTable`), or Linux's per-kind `/proc/sys/user/max_*_namespaces`
ceilings for the rest.

Gate: the combined run `build/gate-userns-iowake.log` was green on aarch64 (`pass=379` kunit
`152/0`) and lost only x86_64's `t-nanosleep` one-core CPU<=wall claim (`32 ms CPU against 18 ms
wall`), the documented TCG double-billing flake (§17); the x86_64 arm alone on the same tree is
green (`pass=380` kunit `158/0`, `build/gate-userns-iowake-x86-rerun.log`), host `1743/0` in both.

### 8.0.40 The file-lock table had no ceiling, and pruned live holders — **FIXED** (2026-12-13)

`vfs::locks::FILE_LOCKS` is one global `Vec<Lock>`, and every `fcntl(F_SETLK)` on a
non-overlapping range appends a row: a record lock belongs to the thread group, so one task can
walk one-byte ranges for as long as it likes. The exit path frees a dead group's rows
(`take_owned`), but a **live** task has no such bound, and the global allocator's panic is the
machine's death (§8.0). Linux's documented interface is `RLIMIT_LOCKS`, but measured on a current
host (7.3) it is not enforced: `setrlimit(RLIMIT_LOCKS, {1, 1})` followed by three `F_SETLK`s on
one file answered `0, 0, 0` (`build/locksprobe2/p.c`), so there is no Linux ceiling to copy. This
kernel's cap is therefore a machine-wide named divergence: `MAX_LOCKS = 4096` (about 200 KiB of
rows), and the refusal is Linux's own **`ENOLCK`** (37). An unlock never adds a row and is always
served, so a caller at the ceiling can free one and retry; a blocking `F_SETLKW` at the ceiling
answers `ENOLCK` rather than parking on a lock that no release can make room for
(`ArmOutcome::NoSpace`).

The audit found a second, older fault in the same table. `prune_dead` ran once per held lock on
every request and asked `crate::sched::snapshot(l.pid as usize)` whether the holder was alive -
but `Lock::pid` is the owner's **task id** (a slot), not a pid number; `holder_pid_in` is the one
place that translates it for `F_GETLK`. On a fresh boot a slot number is usually not a live pid,
so the prune deleted nearly every row on every request: the table could not grow to its new
ceiling (the first ceiling run made 8 192 locks and never refused), and a conflict with a live
holder could be missed whenever its slot number was not also somebody's pid. `prune_dead` now
asks `task_alive(TaskId(l.pid as usize))`, the same slot question the owner is stored as, and it
is cheap - the old `snapshot` built a whole `/proc` record per held lock, which made filling the
table quadratic in the expensive way and kept a 4 096-lock fill past the lane's 90 s quiet bound.
The same prune now leaves a `flock` and an `F_OFD_*` row alone: those belong to the **open file
description**, not the process, and `drop_with_description` is what retires them - a task's death
must not take a lock another process still holds through a `dup`.

Pins: host `vfs::locks::tests::a_full_table_refuses_a_lock_but_never_an_unlock` (the pure
`room_for` rule); `t-lock-max` on both machines fills one-byte ranges until refused and requires
`ENOLCK` with 4 096 rows made, then unlocks one and requires the next lock to be accepted
(`got 37, made 4096`, `freed true, again 0`). The counterfactual with both `room_for` checks
removed runs to the test's 8 192-attempt bound and reads `got 0, made 8192`
(`build/t-lock-max-counter.log`). Full gate `build/gate-lock2.log` exit 0: host `1744/0`,
x86_64 `pass=381` kunit `158/0`, aarch64 `pass=380` kunit `152/0`.

### 8.0.41 A closed DRM description left its handles and its 3D context behind — **FIXED** (2026-12-13)

Linux's `drm_file_free` runs `drm_gem_release` over the closing `struct drm_file`'s
`object_idr`, and `virtio_gpu_driver_postclose` sends `VIRTIO_GPU_CMD_CTX_DESTROY` for the 3D
context it made. This card's `master_closed` cleaned the master, magics, authorisations, sync
objects, the two client-capability sets and the framebuffers - every per-description table but
two: the GEM handles in `DrmState.dumb`, whose `holders` lists still named the closed
description, and `virtgpu::CONTEXTS`, whose row was pushed by `context_of` and never removed.

The handle half is the one that kills the machine. `RESOURCE_CREATE` allocates every page of the
resource before it sends the create command, the card has 64 handle slots (`MAX_HANDLES`), and a
create only reclaims a slot that is `None`; a program that opens `/dev/dri/card0`, makes a
resource and closes the descriptor therefore leaves both the frames and the slot behind. The
measured shape is `t-drm-close`: 96 rounds of open / `RESOURCE_CREATE` 64 KiB / close on the
counterfactual card (both calls in `master_closed` removed) make 64 resources and the 65th
request answers **`ENOSPC`**, `made 64 of 96, last -28`
(`build/t-drm-close-counter-serial.log`) - and the 64 resources' 4 MiB of guest frames never come
back. A caller can ask for up to `PAGES_PER_BUFFER` pages per resource, so the wrong end of the
slot table is 16 GiB of frames and the machine ends under the allocator's own failure handler
(§8.0).

The context half is a heap table and a reusable address. `context_of` is reached by
`CONTEXT_INIT` (which opens the row before it validates the parameters), by resource-create on a
virgl card, by transfers and by `EXECBUFFER`; one row per description was a `Vec` grown by every
open/close loop until the allocator stopped the machine. An `ofd` is the `Arc<File>`'s address,
so a row left behind handed the next description at that block the old id, a `created` flag that
made its explicit `CONTEXT_INIT` answer `EEXIST` for a context it never made, and an
`attached` list naming resources it never imported.

The fix is one close hook, in the order Linux releases them. `master_closed` now calls
`fb::release_handles(ofd)` - the handles are collected under `STATE` and released outside it
through the same `destroy_handle` `GEM_CLOSE` uses, because a device job parks and the state lock
must not span it - then `virtgpu::context_closed(ofd)`. That removes the row through
`mpos-gpu`'s new `contexts` book (`open`, `find_mut`, `close`, host-tested) and, when the device
was actually told to make the context, queues `Job::ContextDestroy`, the render task's
`GpuDevice::ctx_destroy` (the device's `ctx_destroy` already existed at the control layer but had
no trait arm and no job). A row the device never made is dropped without a command.

Pins. Host `contexts::tests::a_closed_description_takes_its_context_with_it` (the reused address
gets a new id and `created == false`), `a_create_close_loop_keeps_no_context_rows` (10 000 rounds,
table empty) and `find_mut_answers_only_the_row_it_names`. The test kernel's
`drm.a_closed_description_leaves_no_context` drives the wiring no host build can see:
`context_of` opens a row, `master_closed` - the same hook `close(2)` and the exit path call - must
remove it, and a second open at that address must answer a different id. The counterfactual
removing both calls in `master_closed` reddens exactly that case (`the context row outlived the
description that made it`) and the guest (`made 64 of 96, last -28`; serial
`build/t-drm-close-counter-serial.log`). With the fix, `t-drm-close` makes all 96 resources and
every create answers handle `1` - the freed slot is the lowest-first one - and the kunit case is
green (`build/t-drm-close-run2.log`).

What this does **not** close: `CREATE_BLOB` still has no owner field, so a description's blobs
survive its close until `DESTROY_BLOB` or the store's 64-row / 16 MiB ceiling (§8.0.27). That is
bounded and cannot grow past the ceiling, so it is the next per-description table rather than a
part of this fix.

Gate: `build/gate-drm-close.log` exit 0: host `1747/0`, x86_64 `pass=382` kunit `480/0`,
aarch64 `pass=381` kunit `462/0` (six lanes; the kunit line sums one boot per lane).

### 8.0.42 Five namespace kinds kept an owner row for the rest of the boot — **FIXED** (2026-12-13)

`vfs::ns::OWNERS` answered one question - whose user namespace does the namespace numbered `id`
belong to - and its row held an `Arc<UserNs>` strongly. `mint_owned` pushed a row on every mount,
IPC, PID, UTS and time namespace creation and nothing removed one: the object's last `Arc` drop is
invisible to a table that only numbers ids, and `unshare`/`clone` reached `mint_owned` from seven
places. A task that loops `unshare(CLONE_NEWNS)` (or `NEWIPC`, `NEWUTS`, `NEWTIME`) therefore
grows the table by one row per call for as long as it runs, and each row keeps its owner alive;
`MAX_TASKS` caps tasks, not namespaces (§8.0's panicking allocator is the death). The previous
round closed the `USER` half by not registering it at all (§8.0.39); this closes the five that
are minted.

The fix makes the row answer "is the object still alive" as well as "whose is it". The table now
stores a type-erased `Weak<dyn Any + Send + Sync>` beside the owner, and `own(id, &Arc<T>)`
attaches it after the object is built. A `sweep` before every mint and every lookup retires rows
whose `strong_count` is zero, so the table's size is the **live** namespaces rather than every
one since boot. The registration cannot be forgotten by a driver of the old shape: `fresh_uts`,
`fresh_pid` and `fresh_time` are the only constructors the scheduler now calls (they mint, copy,
and attach in one place), `IpcNs::fresh` attaches inside itself, and `MountTable::copy` attaches
after building the table. The network namespace is the one kind with no object to watch - its
stack is a registry row - so `mint_unowned` names its permanent row, which `NET_NAMESPACE_MAX`
(64) bounds; a user namespace still takes no row. A per-kind creation ceiling was refused: Linux
counts **live** namespaces, and a loop of `unshare(CLONE_NEWNS)` replaces the old one each time,
so a creation cap would refuse a sequence Linux serves. The weak row is that same live rule, and
the live objects are themselves bounded by the task table and `fs.file-max` (an `NsFile`
descriptor pins one).

Pins. Host `vfs::ns::tests::a_dead_namespace_takes_its_owner_row_with_it` makes one of each of
the five kinds, requires `owner_of` to name the maker for each, drops them, sweeps, and requires
the table's size back where it started. The counterfactual that skips `own` in `fresh_uts` leaves
one row behind (`left: 1, right: 0`, `build/t-ns-owner-counter.log`); the failing host stage stops
the gate before a boot, so the kunit half is pinned by the green run (`build/t-ns-owner-run2.log`,
kunit `81/0`). The test kernel's `vfs.a_dropped_namespace_leaves_no_owner_row` is the wiring pin
the host test cannot be: it spawns a task that calls the same `sched::unshare_mnt`, `unshare_ipc`,
`unshare_uts`, `unshare_time` and `unshare_pid` the syscall arms call, reaps it, sweeps, and
requires the owner table not to have grown. The kunit counterfactual was measured with `own`
skipped in the **selftest** build alone, so the host stage stays green and the boot is the
reader: it answered `mpos-kunit 80 passed, 1 failed` with `the owner table grew from 0 to 1 rows
when a task unshared mount/ipc/uts/time/pid and exited`
(`build/t-ns-owner-kunit-counter.log`), which is the shape a scheduler arm that went back to a
bare `mint_pending` would leave.

What this does **not** close: a `mint_pending` row whose constructor fails before `own` would be
permanent, which is why the fresh constructors are infallible after the mint; the network rows
are permanent by design and bounded by their own registry ceiling.

Gate: `build/gate-ns-owner.log` was green on the host (`1748/0`) and on x86_64 (`pass=382`
kunit `486/0`); its aarch64 arm lost only `t-nanosleep`'s one-core CPU<=wall claim, reading
`36 ms CPU against 27 ms wall` - exactly the two ticks the claim's own slack allows for reading
granularity against a 27.97 ms wall, with its `as_millis()` floor turning the bound into 35 for
one millisecond. That is the TCG reading this claim has produced under loaded gates before
(§17's claim note; §8.0.39's x86_64 arm lost it the same way), not a CPU-billing defect. The
aarch64 arm alone on the same tree is green: `pass=381` kunit `468/0`,
`build/gate-ns-owner-aarch64-rerun.log` (six lanes; the kunit line sums one boot per lane).

### 8.0.43 A cgroup namespace's id was cached by its path, and the cache never shrank — **FIXED** (2026-12-13)

`vfs::ns` gave a cgroup namespace its identity by *looking up its view-root*: `Namespace::Cgroup`
held only an `Arc<str>` root, and `cgroup_ns_id(root)` minted a number once per distinct path into
a global `BTreeMap<Arc<str>, u64>`. Two consequences, one of them a machine-killer:

- **The number is not the namespace's.** Two `unshare(CLONE_NEWCGROUP)` calls from the same group
  ask for the same path and got the same id, where Linux mints a fresh `ns_common.inum` per call.
  Measured on a current host with `docs/notes/probes/probe_cgroup_ns_identity.c` (the namespaces
  held by open descriptors so a freed number cannot be recycled): the inherited view read
  `4026533303`, the first unshare `4026533310`, the second `4026533312`; a fork of the task in the
  second read `4026533312`. `same-across-unshares no`, `fork-shares yes`, `all-distinct yes`.
- **The cache never shrank.** Its bound was "the count of distinct roots a boot has seen", and a
  root's last holder being gone pruned nothing - the file said so. A program can make a group
  (`mkdir`), move itself in (`cgroup.procs`), `unshare(CLONE_NEWCGROUP)`, move back and remove the
  group, and repeat with a new name: the live tree stays inside `DESCENDANTS_CEILING` (256), but
  the map gains one `Arc<str>` path and one number row per iteration for the rest of the boot.
  Under §8.0's panicking allocator that is the machine's death, and only root can reach it - the
  same standing `t-ns-cgroup` runs with.

The fix gives the kind the object the other seven kinds have. `CgroupNs { root, id }` is minted
once by `fresh(root, owner)`, which registers its owner row through §8.0.42's weak-handle pair
(so `setns`'s capability question now asks the user namespace that actually made the namespace,
not the machine's fallback). `Task.cgroup_ns` and `Namespace::Cgroup` hold the `Arc`; `fork` and
`clone` without `CLONE_NEWCGROUP` share it; `unshare` and `clone` with the flag mint a fresh one;
`setns` stores the descriptor's object, so the joining task reads the descriptor's number. The
machine's own view is a lazily built `Arc<CgroupNs>` rooted at `/`, held in a static, so every
task that moved nowhere reads one number. `CGROUP_NS_IDS` and `cgroup_ns_id` are deleted: there is
no global table left to grow, and the namespace dies with its last task or `/proc/<pid>/ns/cgroup`
descriptor - Linux's `ns_common` refcount.

Pins. Host `vfs::ns::tests::two_cgroup_namespaces_from_one_group_are_two` builds two namespaces
from one root, requires distinct numbers, requires `Namespace::Cgroup` to report the object's own,
requires the maker's owner row, requires a clone of the `Arc` to keep the number, and requires
both rows to be gone after the drops. The guest pin is `t-ns-cgroup`'s new claim, "a second
unshare from the same group is a second namespace", taken where the program is already in
`/grp` and moves again; the counterfactual restoring the path-keyed identity (reuse the current
namespace when its root equals the new one) reddens exactly that claim with everything else green
(`build/cgroup-ns-counter.log`). Fresh numbers are retired by the object, not by a ceiling, so no
new user-visible limit is exposed; the loop that grew the map was never a sequence Linux refuses.

Gate: `build/gate-cgroup-ns.log` exit 0: host `1749/0`, x86_64 `pass=382` kunit `486/0`,
aarch64 `pass=381` kunit `468/0` (six lanes; the kunit line sums one boot per lane).

### 8.0.44 A key's quota was charged for ever: no door returned it — **FIXED** (2026-12-13)

`sched::keys` charges every key to its user (`limits`: 200 keys / 20 000 bytes, or root's
1 000 000 / 25 000 000), but nothing ever gave a charge back. `keyctl_invalidate` set the state,
cleared the payload and left the key in `KEYS`; `exit_cleanup` removed the thread/group map
entries and kept every ring and key they named. The module's own header promised the quoted
reclaim ("quota the program can reclaim with `KEYCTL_INVALIDATE`") that the code never
implemented, so a caller that filled its quota could not get it back - and a process that filled
200 keys and exited left them charged to its uid for the rest of the boot.

Measured on Linux first. `docs/notes/probes/probe_key_quota_reclaim.c`:
- a create+unlink loop on a fresh uid makes **199** keys and stops with `EDQUOT` - unlink's
  retirement is the asynchronous key GC, so the tight shape is not a reclaim door even there;
- after filling the quota and invalidating all 199 keys, the next add is served on the **second**
  10 ms retry (`attempt=2 ... after=0.020s`): invalidate does return the quota, one GC turn later.
`docs/notes/probes/probe_key_uid_lifetime.c`, on a fresh uid: the child creates the process keyring
and fills 199 keys, prints the `/proc/key-users` row while alive (`200 200/200`), exits, and the
row is **gone** (`row=0`) one second later. A user keyring is different and is *not* reclaimed by
a process exit - uid 54321's row persisted with 3 keys across runs, which is why this fix leaves
`USER_RINGS` alone.

The fix gives a key two things it needed. `Key.charge_uid` is the uid the key was charged to,
fixed at allocation (Linux's `key->user`; a `KEYCTL_CHOWN` does not move it, and `update_bytes`
now charges this uid - Linux's `key_payload_reserve` - not whoever happened to update). `release`
removes a key from `KEYS` and returns its whole charge; `keyctl_invalidate` calls it after the
unlink sweep, and `charge` deletes a `USAGE` row that reaches zero. `exit_cleanup` feeds the dying
thread/group rings into `drop_rings`, which computes **reachability** from every surviving map
root (`THREAD_RINGS`/`GROUP_RINGS`/`USER_RINGS`) and frees only the candidates no surviving root
can reach - so a forked child's inherited session ring (its parent's serial in the child's group
entry) survives the parent's death, and a session ring two groups shared goes with the last one.
The unlink divergence is untouched: a key a program merely unlinks stays addressable by serial and
charged until it asks for `INVALIDATE` (or the holding task dies), which is now the working door
the header promised.

Pins. Host `invalidating_a_key_returns_its_charge` (a full byte quota, `EDQUOT`, invalidate, the
next add served; the uid's row gone with its last key), `an_exiting_group_frees_the_keys_its_rings_held`
(process + session rings and their key, all `ENOKEY`, the row gone) and
`a_childs_inherited_session_ring_survives_the_parents_exit` (the parent's death leaves the
session ring and its key for the child; the child's death frees them). `t-keyctl`'s two new
claims are the guest pin: a child of nobody fills its 200-key quota and is refused the next, then
a second child of the same uid makes its own ring and key - green with the fix
(`build/key-reclaim-run1.log`, `host 1752/0`, kunit `81/0`). The counterfactual that keeps the
pre-fix lifetime (`let _ = dying` in `exit_cleanup`) reddens exactly the second claim
(`an exiting process returns its keys' quota to its uid`, `build/key-reclaim-counter.log`) and the
host exit test, while the fill claim stays green.

What this does **not** close: `KEYCTL_JOIN_SESSION_KEYRING` with a fresh name replaces the group's
session serial and the old ring stays addressable by serial - which is Linux's measured answer
(`t-keyctl` asks `request_key` into it and gets `EACCES`, not `ENOKEY`), so it is kept, and its
creator can `INVALIDATE` it by the serial it was answered. Unlinked keys are the same trade.

Gate: both arms on this tree, host `1752/0`; x86_64 alone `PASS 382 programs, 6 lanes,
kunit 486/0` (`build/x86-rr-repro2.log`), aarch64 inside the both-arm invocation `PASS 381
programs, 6 lanes, kunit 468/0` (`build/gate-key-reclaim-rerun.log`). Neither both-arm
invocation ended green, and neither red was this change: the first lost x86_64's `t-fifo` to
`timeout=120s` (its log stops after "a doomed reader's open does not return (it is parked)",
`build/gate-key-reclaim.log`), an x86-only rerun lost `t-rr-interval` to the harness's 90 s
quiet limit on lane 5 (`said nothing at all for 90020 ms`, log tail `alive ... wall 22302ms,
ticks 5575`, `build/gate-key-reclaim-x86-rerun.log`), and the second both-arm invocation lost
`t-iret`'s CPU-time-signal claim - `count exhaustion after 400000000 of 400000000 iteration(s)`,
the repository's recorded multi-arm TCG timing flake beside the aarch64 silent-lane stall
(§8.0.30) - while `t-keyctl` and every other program passed. The two silent lanes are recorded
as observed hangs, not diagnosed: each was a different program in a different lane, both arms
alone were green on the same tree, and the heartbeat of the captured one was still advancing
(`ticks` at exactly 250/s of its `wall`) when the wire went quiet.

### 8.0.45 A POSIX-AIO context outlived the process that made it — **FIXED** (2026-12-13)

`vfs::aio`'s `CONTEXTS` is the machine's table, eight contexts wide (`MAX_CONTEXTS`), and a
context carried no owner: only `io_destroy` removed a row. A process that called `io_setup`
eight times and exited left all eight rows for the rest of the boot, so every later `io_setup`
on the machine answered `EAGAIN` - a program could spend the facility permanently without
holding anything.

Measured on Linux first, off the machine-wide `/proc/sys/fs/aio-nr`
(`docs/notes/probes/probe_aio_context_lifetime.c`):

- a child's `io_setup(512, …)` moves it `0 -> 512`, and the child's exit returns it to `0`
  (`reclaimed=yes`) without an `io_destroy`;
- a context created by the image that then `exec`s is gone in the image the exec leaves behind
  (`aio-nr=0`, `freed-by-exec=yes`).

That is Linux's `exit_aio`, run from `__mmput`: a context's lifetime is the address space's,
not the handle's.

The fix puts the owner on the context - `AioContext.owner`, the group leader's task id, which
`io_setup` passes from `current_tgid()` - and adds `aio::exit_cleanup(owner)`. It is called
from the group's last exit (`child_exit`, beside the keyring teardown, and only when
`group_dead`: a thread that is not last leaves the group's `Mm` alive) and from `exec_replace`,
after every fallible step, where the old image is torn down. A `clone(CLONE_VM)` child is a
thread of the group in this kernel, so the group and the `Mm` are one lifetime and the owner is
the same answer for both doors.

Pins. Host `vfs::aio::tests::a_groups_contexts_go_with_the_group`: one group fills eight, a
second group is `Again`, a stranger's exit frees nothing, the owner's exit empties the table
and the next `setup` is served. `t-aio`'s two new claims on both machines: a child fills all
eight and its exit gives the table back; a child fills eight and `exec`s this program's helper
through `/proc/self/exe`, and the new image must fill eight again. Counterfactuals:
removing the exit call reddens `and its exit gives the table back (-1)` and the exec claim
(`768`, the helper's exit 3) with every other claim green (`build/t-aio-counter-exit.log`);
removing the exec call alone leaves the exit claim green and reddens only
`and an exec frees them before the new image runs (256, the helper's exit 1)`
(`build/t-aio-counter-exec.log`).

Gate: both arms separately on the same tree, host `1753/0`; x86_64 `PASS 382 programs, 6
lanes, kunit 486/0` (`build/gate-aio-x86.log`), aarch64 `PASS 381 programs, 6 lanes, kunit
468/0` (`build/gate-aio-a64.log`). The arms were run one at a time for the reason §8.0.30
records: the both-arm invocation is the shape the repository's multi-arm TCG timing flakes
appear in, and this tree's two arms were green on their own. `t-aio` passed in both, with the
two new claims.

### 8.0.46 The SysV message store was per queue and per namespace — **FIXED** (2026-12-13)

`sched::sysv_msg` bounded a queue by `msg_qbytes` (16 KiB at creation, raiseable) and a
namespace by `MSGMNI` (4096 queues), and every IPC namespace has its own table - so neither
bound was the machine's. A task could pin one namespace per descriptor (bounded only by
`fs.file-max`, 65 536) and multiply 4096 x 16 KiB by that, and `qbytes` counts **payload**, so
a loop of zero-byte messages spent none of it and grew the queue's `Vec` without limit. This
kernel's allocator panics where Linux's OOM killer acts, so a program could end the machine
without exceeding any limit the module enforced.

The same audit found the capability check on `IPC_SET` asking the **caller's own** user
namespace. Linux asks `capable(CAP_SYS_RESOURCE)`, which is the *initial* one. Measured on a
current host (`docs/notes/probes/probe_sysv_msg_qbytes_userns.c`): a task that unshared a user
namespace prints `CapEff 000001ffffffffff` there and Linux still refuses its raise with `EPERM`
in the initial IPC namespace **and** in one it made itself (readback 16384 in both). The old
guard would have served it.

The fix has two halves:

- `MACHINE_MSG_BYTES` is 16 MiB, one machine-wide `Budget` (an atomic CAS, no lock), and every
  queued message holds `len + MESSAGE_COST` (64) of it. The record cost is what bounds a
  *count*: `qbytes` cannot see a zero-byte message. A receive, an `IPC_RMID` and a namespace's
  death release the charge (`Drop for Inner`), and a send past the ceiling answers
  **`ENOMEM`** - Linux's own answer when `load_msg` cannot allocate the message. This is a
  named divergence: Linux's limits are per queue and per namespace with the OOM killer as the
  backstop, and this kernel has no backstop.
- `IPC_SET` asks `ns_capable_of(machine_user_ns(), CAP_SYS_RESOURCE)`, the initial user
  namespace's set - which is the question Linux's `capable()` asks.

Pins. Host `the_machine_budget_charges_every_message_and_its_record` (a local `Budget`: three
messages fit, a zero-byte one does not, a release is exactly what the next reserve takes) and
`a_send_and_a_receive_move_the_machines_message_store` (the send's exact charge, the receive's
exact return, and a removed queue's charge held until its last `Arc` drops). `t-sysv-msg`'s
five new claims on both machines: root's raise is served, the user-namespace child's raise is
`EPERM` in the initial IPC namespace and in its own, the store stops after **2032** messages
(16 MiB / (8192 + 64)) with `ENOMEM`, and one receive returns room the next send uses.
Counterfactuals: with `MACHINE_MSG_BYTES = usize::MAX` the fill stops at the queue's own
`qbytes` instead - `2176 messages, errno 11` (`build/t-sysv-msg-counter-budget.log`); with the
guard back on `current_user_ns()` both user-namespace claims redden and the store claims stay
green (`build/t-sysv-msg-counter-userns.log`).

Gate: both arms separately on the same tree, host `1755/0`; x86_64 `PASS 382 programs, 6
lanes, kunit 486/0` (`build/gate-sysv-msg-x86.log`), aarch64 `PASS 381 programs, 6 lanes,
kunit 468/0` (`build/gate-sysv-msg-a64.log`). `t-sysv-msg` passed in both, with all five new
claims.




### 8.0.47 The live IPC-namespace set had no ceiling — **FIXED** (2026-12-13)

The IPC namespace is the one kind whose object carries four per-namespace tables of its own:
`MSGMNI` (4096) message queues, `SEMMNI` (4096) semaphore sets, `SHMMNI` (4096) shared-memory
segments and the POSIX queue table. A task can pin one namespace per `/proc/self/ns/ipc`
descriptor, and `fs.file-max` allows 65 536 live descriptions - so a program could hold tens of
thousands of live namespaces and multiply every per-namespace capacity by that, far past this
machine's heap, where the allocator panics instead of Linux's OOM killer acting. The USER and NET
kinds had creation ceilings (§8.0.39, §8.0.32) and the owner-row round (§8.0.42) reclaims an IPC
namespace's rows when it dies, but nothing counted the **live** ones: the two tables an `IpcNs`
holds are exactly what a program multiplies by holding the namespace, and the object outlives its
task whenever a descriptor does.

Measured first. `docs/notes/probes/probe_ipcns_limit.c` (2026-12-13, Linux 7.3.6) runs in a fresh
user namespace with `RLIMIT_NOFILE` raised, pins each namespace it makes with a descriptor, and
walks until the kernel refuses:

```
max_ipc_namespaces=2147483647
clone(CLONE_NEWIPC) with room: rc=1660009 errno=0
held 125239 ipc namespaces; unshare(CLONE_NEWIPC) then errno=28
clone(CLONE_NEWIPC) at the ceiling: rc=-1 errno=28
after closing one namespace (fd 3, rc 0): unshare rc=0 errno=0
```

Two facts in that reading beyond the refusal itself. The host's *initial* user namespace held
`/proc/sys/user/max_ipc_namespaces` = **125239** for uid 1000 (read outside the probe), and the
loop held exactly that many - the file read from inside the fresh user namespace said 2147483647
because the charges land on the initial namespace's uid, so the in-namespace reading is not the
ceiling that applies. And the count is **live**, not creations: closing one namespace's descriptor
let the next `unshare` through. Both doors answer the same refusal (`ENOSPC`), and the probe's
first version closed a *count* (`close(held)`) whose number happened to be one of its descriptors;
`close(first)` makes the release deliberate.

The fix is a live-count ceiling in `src/vfs/ns.rs`, the same file the USER and NET budgets live in:

- `IPC_NAMESPACE_MAX` is **64**, machine-wide and counting live objects. That is two named
  divergences - Linux's is per-uid and this host's was 125239 - and the same pair `NET_NAMESPACE_MAX`
  and `USER_NAMESPACE_MAX` already carry.
- `LiveBudget` is an atomic CAS (`live`/`max`; `give` saturates so a release racing `set_max`
  cannot wrap). A place is taken by `reserve_ipc_namespace` and returned by `Drop for IpcNs`,
  after the four `forget` calls that drop the tables' id spaces.
- `IpcNs::fresh` returns `Option<Arc<IpcNs>>` and reserves; `fresh_reserved` spends a reservation
  already taken and cannot fail. Both `unshare` and `clone`/`clone3` reserve **before any kind
  moves**: in `handle_unshare` the IPC question is last, and a refusal gives back the USER and NET
  places (`vfs::ns::release_user_namespace`, `net::release_namespace`) so a refused word spends
  nothing; after it no step can fail. In the clone doors the object is made before the net mint
  (which can refuse `ENOMEM`) and before a task slot exists, so every later refusal drops the
  object and its place, and a successful clone hands the `Arc` to the child whose exit returns it.
- `/proc/sys/user/max_ipc_namespaces` reads and writes the budget, beside the USER and NET files
  under the same directory.

A creation ceiling (NET's shape) was refused: Linux counts live namespaces, and a loop that
*replaces* its namespace - `unshare` and drop the old one - is a sequence Linux serves without ever
reaching 125239 live objects; a cap on creations would refuse it. Releasing the place on `unshare`
instead of on the last reference was refused for the same reason the object is an `Arc`: a
descriptor or a child can hold the namespace after its maker has left it.

Pins. Host `vfs::ns::tests::an_ipc_namespace_place_comes_back_with_its_object`: fill to the
ceiling, drop one, the count falls by one and the next `fresh` is served. The test kernel's
`a_dropped_namespace_leaves_no_owner_row` calls the scheduler arm and now takes its reservation
first, so the boot also pins that the wiring in `sched::unshare_ipc_reserved` is the reserved one.
`t-ns-ipc`'s three new claims on both machines, sitting at the live ceiling: `the live ceiling
stops at max_ipc_namespaces (64, 63 held, errno 28)`, `and clone(CLONE_NEWIPC) is refused the
same way (-1, 28)`, `and closing one namespace returns its place`. The first version of the third
claim closed the **last** descriptor - the namespace the task is standing in, whose own reference
keeps it alive - and the fixed kernel answered `ENOSPC` for the next `unshare`; the claim removes
`held[0]` now, and the reason is in its comment.

Counterfactuals. (1) Both doors skip the reservation (`wants_ipc && !true` in `handle_unshare`,
`fresh_reserved` in place of `fresh` in both clone doors), host tests green because they take the
reserved path: the loop holds 1019 namespaces and stops at `EMFILE`, not the ceiling -
`FAIL: the live ceiling stops at max_ipc_namespaces (64, 1019 held, errno 24)` - and the raw
clone is served: `FAIL: and clone(CLONE_NEWIPC) is refused the same way (22, 24)`
(`build/counter-ipcns-door.log`). (2) `Drop for IpcNs` does not release: the namespaces the
earlier sections made and left are never returned, so the ceiling claim reddens before the loop
reaches it - `FAIL: the live ceiling stops at max_ipc_namespaces (64, 60 held, errno 28)` - and
`FAIL: and closing one namespace returns its place`; the host pin reads `left: 64, right: 63`
(`build/counter-ipcns-norelease.log`).

Gate: both arms separately on the same tree, host `1756/0`; x86_64 `PASS 382 programs, 6
lanes, kunit 486/0` (`build/gate-ipcns-x86.log`), aarch64 `PASS 381 programs, 6 lanes, kunit
468/0` (`build/gate-ipcns-a64.log`). `t-ns-ipc` passed in both arms, with all three new claims.
The arms were run one at a time for the reason §8.0.30 records.

### 8.0.48 The mount store multiplied by every namespace copy — **FIXED** (2026-12-13)

Every mount namespace has its own `Vec<Mount>`, `fs.mount-max` bounds one table at 100 000
records, a copy carries every record the source held (each with a `source` string that can be a
full path), and `/proc/self/ns/mnt` keeps a namespace alive after its task leaves it. So the
per-namespace number was a multiplier, not the machine's bound: `fs.file-max` allows 65 536 live
namespace descriptors, and a program could fill a table with long-source bind mounts and copy it
until the allocator's failure handler stopped the machine. Even one table with 4 KiB sources held
400 MB; copies multiplied it again. Linux has no machine-wide mount ceiling at all - its OOM
killer is the backstop - which is why this is a named divergence rather than a number copied from
it.

Measured first. `docs/notes/probes/probe_mntns_limit.c` (2026-12-13, Linux 7.3.6) makes a private
mount namespace, pins each namespace it makes with `/proc/self/ns/mnt`, and walks the live set:

```
max_mnt_namespaces=2147483647
mounts: 28, detached 0, left 28
clone(CLONE_NEWNS) with room: rc=3329 errno=0
held 125239 mnt namespaces; unshare(CLONE_NEWNS) then errno=28
clone(CLONE_NEWNS) at the ceiling: rc=-1 errno=28
after closing one namespace (fd 3, rc 0): unshare rc=0 errno=0
```

The host's **initial** user namespace held `/proc/sys/user/max_mnt_namespaces` = **125239** for
uid 1000 (read outside the probe), and the loop held exactly that many; inside a fresh user
namespace the same file read 2147483647 while the charges still landed on uid 1000's 125239 - the
same split `probe_ipcns_limit.c` records. Both doors answer `ENOSPC` at the live ceiling, and a
closed descriptor returns a place. Two details the probe had to accept: an unprivileged caller
**cannot trim the copied mounts** (they are locked to the initial user namespace; 0 of 28
detached, and bubblewrap drops `CAP_SYS_ADMIN` even in its own), so the measurement carries the
session's 28 mounts in every namespace - which is exactly the multiplication this round bounds.
The first draft of the guest pin then read `live_before = 3`: two un-waited unsharing children
were zombies, and **a zombie keeps its namespace references in this kernel** (Linux's
`exit_task_namespaces` drops them at exit; our slot is released at reap). That is named here as
the next round's candidate - the ceilings bound it (a boot can hold at most 64 mount namespaces,
and a zombie's slot is recycled by the next task), so the pin reaps every child it makes.

The fix has three parts, all in `vfs::mount` and `vfs::ns`:

- **The machine's mount-record store.** `MACHINE_MOUNT_BYTES` is 64 MiB and `MountBudget` is an
  atomic CAS. A record's charge is `2 * size_of::<Mount>() + fstype.len() + source.len()` - the
  table stores records inline, so the size and the vector's doubling slack are part of what a
  copy costs, and a 4 KiB source is visible to the ceiling. Every push site (`mount`,
  `mount_at`, `bind_mount`, and `pivot_root`'s replacement record, which reserves before its
  `clear`) reserves the charge, and `MountTable::copy_unowned` reserves the **whole copied
  table** under the source table's lock - the charge and the copy read the same records, so a
  concurrent mount cannot slip between them. `Drop for Mount` returns the charge, which is what
  makes `umount`, `retain`, `clear` and a table's death all release without a second accounting
  path. Past the ceiling: `ENOMEM` (Linux's `copy_mnt_ns` failure answer).
- **The live mount-namespace set.** `MNT_NAMESPACE_MAX` is 64 live objects, machine-wide, on the
  same `LiveBudget` shape as the IPC ceiling (§8.0.47). `copy_unowned` takes the place and
  `Drop for MountTable` returns it; a refusal is `ENOSPC`, Linux's ucount answer measured through
  both doors. The copy is split from its owner (`copy_unowned` + `adopt`) because
  `unshare(CLONE_NEWUSER|CLONE_NEWNS)` must take the copy **before** the caller moves - a
  refusal leaves every namespace as it was - while the copy's owner is the *new* user
  namespace, installed by `set_mnt_table` after the move. The unshare door releases the USER, NET
  and IPC places it reserved when either mount ceiling refuses. The clone doors make and adopt
  the copy in the syscall layer, before the IPC/NET objects and the task slot, and pass it in
  `CloneRequest.mnt_ns`; `child_exit` only installs it.
- **Four files.** `/proc/sys/user/max_mnt_namespaces` (read/write) and the read-only
  `/proc/sys/user/nr_mnt_namespaces` (the live count, as `file-nr` is to `file-max`; Linux's
  `/proc/sys/user` lists only ceilings, so it is a named divergence), plus
  `/proc/sys/fs/mount-max-bytes` (read/write, may only **lower** the ceiling - a write above the
  built-in bound is `EINVAL`, because raising it re-opens the allocation path the bound exists to
  close) and the read-only `/proc/sys/fs/mount-bytes` (usage).

Pins. Host `vfs::mount::budget_tests::a_mount_budget_takes_and_returns_exactly` (a local budget:
a refusal moves nothing, a release returns exactly what was taken, the ceiling may be lowered
but not raised past the built-in bound) and `a_mount_record_is_charged_its_size_and_names`.
`t-mount-max`'s seven new claims on both machines: the budget's default is 64 MiB; the store
reports what the boot holds; a mount grows it; unmounting returns **exactly** what it took; a
zeroed ceiling refuses the next mount with `ENOMEM`; restoring the ceiling serves it again; and a
write above the built-in bound is refused and leaves the ceiling in place. `t-ns-mnt`'s four new
claims: the live count file is readable (it read `Some(0)` on a lane that ran the program alone,
and the claim below treats the number as a **movement**, because a lane's earlier programs can
leave an orphan that still holds one); the live ceiling is 64 with the loop ending at `ENOSPC`
(read from `nr_mnt_namespaces`, so the claim is a real live count and not a held-descriptor
guess); `clone(CLONE_NEWNS)` is refused the same way; and closing one namespace returns its
place.

Counterfactuals. (1) `MountBudget::reserve` charges but never refuses: every other mount-store
claim stays green and exactly `FAIL: a full machine store refuses the next mount with ENOMEM`
reddens; the host budget test panics `a refusal must not fit`
(`build/counter-mount-budget.log`). (2) `reserve_mnt_namespace` answers true: all four
live-ceiling claims redden - the loop runs to `EMFILE` (`64, 1020 held, live None, errno 24`),
the clone is served (`23`), and the close claim cannot read the count (`EMFILE`) - while the host
suite stays green (`build/counter-mnt-ceiling.log`).

Gate: both arms separately on the same tree, host `1758/0`; x86_64 `PASS 382 programs, 6
lanes, kunit 486/0` (`build/gate-mount-store-x86.log`), aarch64 `PASS 381 programs, 6 lanes,
kunit 468/0` (`build/gate-mount-store-a64.log`). `t-mount-max` and `t-ns-mnt` passed in both
arms, with all eleven new claims. The arms were run one at a time for the reason §8.0.30 records.

### 8.0.49 A zombie held its namespaces, and the ceilings with them — **FIXED** (2026-12-13)

`Task.fs_ns`, `Task.ipc_ns` and `Task.cgroup_ns` were released only when the slot's `Task` was
dropped at the **reap**. Linux releases a task's `nsproxy` in `exit_task_namespaces`, at the end
of `do_exit` - before the task is a zombie. The difference was measurable in this kernel: a
program that forked a child which unshared a mount (or IPC) namespace and exited, with the
parent never waiting, left a live-ceiling place taken and the child's mount table charged to the
machine's store until something reaped it; 63 such zombies could exhaust the 64-place mount
ceiling for the rest of the boot, and every one of them still resolved through
`/proc/<pid>/ns/*`, which Linux does not.

Measured first (`docs/notes/probes/probe_zombie_ns.c`, Linux 7.3.6). The child unshares a user
namespace, then IPC and MNT, tells the parent through a pipe, and is let go; the parent reads
the live control, waits for state `Z`, and reads the same doors:

```
<pid>/ipc: ipc:[4026533103]
<pid>/mnt: mnt:[4026533046]
state=Z
<pid>/ipc: errno=2
<pid>/mnt: errno=2
<pid>/user: user:[4026532933]
<pid>/uts: errno=2
<pid>/pid: pid:[4026531836]
<pid>/pid_for_children: errno=2
<pid>/time_for_children: errno=2
<pid>/net: errno=2
<pid>/cgroup: errno=2
<pid>/time: errno=2
<pid>/mounts: errno=22
<pid>/mountinfo: errno=22
<pid>/cgroup: rc=80 errno=0 first=0::/user.slice/…
<pid>/uid_map: rc=33 errno=0 first=         0       1000          1
<pid>/timens_offsets: rc=0 errno=0 first=
<pid>/status: rc=850 errno=0 nspid=1 first=Name:	probe_zombie_ns
```

So the split is Linux's: the nsproxy kinds (`mnt`, `ipc`, `uts`, `net`, `cgroup`, `time`) and
the **children** slots (`pid_for_children`, `time_for_children`) answer `ENOENT` for a zombie;
`user` resolves because the credentials hold it, and the task's **own** `pid` because the pid
object does; `/proc/<pid>/mounts` and `mountinfo` are `EINVAL`; and `cgroup`, `uid_map`, `status`
and `timens_offsets` still read, which this kernel's doors already did.

The fix:

- `Table::release_exited` - the exit-time release that already drops the address space, the
  frames and the descriptors - takes `fs_ns`, `ipc_ns` and `cgroup_ns` off the task and parks
  them on the deferred-release queue, now `Deferred::Files` | `Deferred::Namespaces` and drained
  by the scheduler outside the task table's borrow. The parking is not cosmetic: a mount table's
  drop runs `Arc<dyn Inode>`/`Arc<dyn FileSystem>` drops, which is filesystem code, and this is
  the same rule the descriptors follow.
- `sched::ns_of` answers `None` (`ENOENT`) for an exited task on every entry except `user` and
  the task's own `pid`; `pid_for_children` is gated like the rest, which is the measurement
  above and not an inference from the kind.
- A user namespace is still held (the task's credentials) and the task's own pid namespace is
  still held (the pid), so those two keep resolving exactly as Linux's do. An **open**
  `/proc/<pid>/ns/*` descriptor keeps its object alive through the `NsFile`'s `Arc` (Linux's
  `nsfs` shape), so `nr_mnt_namespaces` falls only when no descriptor holds it.
- Still held by a zombie and named here: the UTS and time objects (their doors are gated, they
  are not budgeted, and `MAX_TASKS` bounds the corpses). A later cleanup may take them too; the
  observable surface already matches.

Pins: `t-ns-mnt`'s guest-only zombie section - fork a child, have it unshare `CLONE_NEWNS|
CLONE_NEWIPC` and signal, see the live count move by one and the mount store grow; let it exit
and wait for `Z`; assert the live count is back, the store is back **exactly**, `ns/mnt`,
`ns/ipc` and `ns/pid_for_children` are `ENOENT`, `ns/user` and `ns/pid` still resolve, and the
reap changes nothing. Counterfactuals: (1) leaving the namespaces on the corpse reddens exactly
the two machine-visible claims - `and a zombie holds no mount-namespace place` and `and its
mount table's store is returned` - while the `ENOENT` claims stay green
(`build/counter-zombie-hold.log`); (2) `ns_of` without the exited gate reddens exactly
`a zombie's ns/mnt, ns/ipc and ns/pid_for_children are ENOENT` and leaves the live-count claims
green (`build/counter-zombie-gate.log`).

One divergence the measurement names and this round leaves alone: `/proc/<pid>/mounts` and
`mountinfo` render the **reader's** table for every target (`mounts_text` is a plain generator),
so a zombie does not yet answer the `EINVAL` Linux does, and a live target in another namespace
is shown the wrong mounts. That is the next round's item - the fix needs a per-target, fallible
file generator, which no current door has.

Gate: both arms separately on the same tree, host `1758/0`; x86_64 `PASS 382 programs, 6
lanes, kunit 486/0` (`build/gate-zombie-ns-x86c.log`), aarch64 `PASS 381 programs, 6 lanes,
kunit 468/0` (`build/gate-zombie-ns-a64.log`). `t-ns-mnt` and `t-ns-time` passed in both arms,
with the zombie section's eight claims. Two earlier full runs of the same tree recorded
observations this round does not fix: one reddened `t-tty-vtime`'s three-byte claim with
`got Ok(2) … bytes [120, 121]` - the pty's `write_input` feeds one byte at a time and wakes per
byte, so a reader on another core can take a prefix of one write where Linux's tty lock makes it
whole (the next round's item, named in the commit); the other was a silent lane inside `t-seat`
after the heartbeat had been advancing (`ticks 7416, wall 29665ms`), the recorded multi-arm TCG
class (§12.4a). Neither reproduced in the green run.

### 8.0.50 A pty write was fed a byte at a time, and a reader could take the prefix — **FIXED** (2026-12-13)

`Tty::write_input` - the door a pty master's write uses to reach the slave's line discipline -
called `receive_byte` once per byte. Each call took the discipline's lock, flushed its own echo
and **woke the readers**, so a reader on another core could wake between two bytes of one write
and take the prefix. The x86_64 full gate caught it on 2026-12-13: `t-tty-vtime`'s three-byte
claim read `Ok(2) … bytes [120, 121]` (`"xy"`) and the next read began with the third byte
(`[122, 27]` = `"z"` plus the next claim's escape) - a reader that got two thirds of one write
and then the rest in the next. Not a machine-killer, but a measured divergence: Linux's
`n_tty_receive_buf` holds the tty lock across a write, so the write is one arrival.

Measured first. `docs/notes/probes/probe_pty_write_atomic.c` writes a known three-byte pattern
from one thread and reads it with `VMIN=0` from another, 200 000 times:

```
reads 200000 bytes 600000 short 0 first -1
```

Zero short reads: no reader ever saw part of one write. (The probe's first draft hung on its
first write: it set `VMIN`/`VTIME` without clearing `ICANON`, and canonical mode ignores both and
waits for a line - the same trap `t-tty-vtime`'s read-back after every `tcsetattr` exists for.)

The fix is one pass per write in [`Tty::write_input`]: feed every byte under a single discipline
borrow, accumulate the echo and call `note_output` once, take the wake decision once (`has_ready`
takes the waiter list; a clock restart only clones it, so poll/epoll subscribers stay
subscribed), flush the echo once, and send any collected `ISIG` actions after. The accepted count
still stops at `INPUT_MAX`, and the backpressure loop offers the rest, so a full queue keeps the
same answer. [`Tty::receive_byte`] stays as it was: it is the interrupt-driven single-byte path
(the UART, a virtual console's keyboard), where a batch does not exist.

Pins. `t-tty-vtime` section 8: `VMIN=0/VTIME=1`, a writer thread makes 20 000 single three-byte
writes while the main thread reads with a three-byte buffer; every read must be exactly `"xyz"`,
and the drain loop ends only when every byte has come out and the writer has finished (a deadline
while a writer is parked on a full queue is the join hanging, which the first 50 000-write draft
did on the old kernel). Fixed kernel: `50000 reads, 0 short` at 50k and `20000 reads, 0 short` at
20k, the test 42 s end to end. Counterfactual, the byte-at-a-time loop restored:
`FAIL: a write is never split for another thread's reader (25309 reads, 14795 short, 0 bad
writes)` (`build/counter-pty-split20k.log`) - the window is real and the loop finds it 15 000
times out of 20 000 writes, where 2 000 writes had not been enough to hit it.

Gate: both arms separately on the same tree, host `1758/0`; x86_64 `PASS 382 programs, 6 lanes,
kunit 486/0` (`build/gate-pty-atomic-x86.log`), aarch64 `PASS 381 programs, 6 lanes, kunit
468/0` (`build/gate-pty-atomic-a64.log`). `t-tty-vtime` passed in both arms with section 8's
20 000-write claim; the race this round fixes is the one an earlier full x86 run reddened it
with (recorded next door in §8.0.49's Gate paragraph), and no new red appeared in either of
these runs.

### 8.0.51 `/proc/<pid>/mounts` and `mountinfo` described the reader, not the target — **FIXED** (2026-12-13)

Both files were built by `mounts_text`/`mountinfo_text`, plain generators over
`mount::mount_records()` - the free function that routes by `process_fs_context`, which is the
**caller's** table. There was no target parameter at all: a parent reading
`/proc/<child>/mounts` in another mount namespace was handed its own mounts, a zombie's file
opened and rendered normally, and a program that filled its namespace's mount table and read the
file asked the allocator for a body proportional to the store (the §8.0.5 shape one door over -
`mount_records` was infallible too).

Measured first. `docs/notes/probes/probe_target_mounts.c` on Linux 7.3.6: a child unshares a user
and a mount namespace, mounts a tmpfs, then is asked to `chroot("/tmp")`:

```
self/mounts: needle=no
child/mounts (live): needle=yes line="tmpfs /tmp/mp_target_mounts_… tmpfs rw,relatime,…"
child/mountinfo (live): needle=yes line="331 328 0:62 / /tmp/mp_target_mounts_… rw,relatime - tmpfs tmpfs …"
child/mounts (chrooted): bytes=183 needle=yes line="tmpfs /mp_target_mounts_… …"
child/mountinfo (chrooted): bytes=226 needle=yes line="331 328 0:62 / /mp_target_mounts_… …"
child/mounts (zombie): open errno=22
child/mountinfo (zombie): open errno=22
child/mounts (reaped): open errno=2
child/mountinfo (reaped): open errno=2
```

Four facts, and the fix follows each. The *target's* namespace is the subject; its *root* is the
spelling - the same child's file fell from 2734 bytes to 183 once its root was `/tmp`, one line
with the short path, the namespace's mounts outside the root hidden, and the mountinfo `parent`
id (`328`) naming a mount the reader cannot see; a zombie's **open** is `EINVAL`
(`mounts_open_common` asks `task_nsproxy`, NULL after `exit_task_namespaces`); a reaped number is
`ENOENT`.

[`crate::sched::MountSubject`] and `sched::mount_subject(slot)` are the new door: the target's
table (its own `fs_ns`, or the machine's when it never unshared) and its root inode, with
`NoEntry` for an empty slot and `Invalid` for a zombie. The renderers take the table **and** the
root: `visible_path` returns the record's path verbatim for root `/`, `/` for the root's own
mount, and the suffix for a mount under it, hiding the rest - and a hidden mount's `parent` id is
left as the table computed it, which is what Linux prints. The body is built through [`Body`], so
a render the machine cannot afford is `ENOMEM` (the record snapshot `mount_records` itself is
still infallible, but it is bounded by the 64 MiB machine mount budget of §8.0.48; the renderer's
growth is the part that had no bound); the node is a `LargeGenerator` **and** a
`Capture`, rendered at open. The capture is the faithful half: Linux pins the namespace and root
at open (which is where the zombie's `EINVAL` lives), and a descriptor opened before the target
died stops re-resolving a slot number that can be recycled (§6.90's shape). A named divergence:
the captured body is not re-rendered per read, so a mount made after the open is not seen - Linux
pins the namespace but walks its live list at read time; the machinery for a captured *subject*
does not exist, and the freeze is what keeps the open-time errno honest. Root spelling falls back
to the namespace-absolute form when `path_of` cannot name the target's root (its walk is bounded
at 512 visits).

Pins. Host `vfs::procfs::tests::a_mount_table_is_spelled_from_the_targets_root` (the chrooted
spelling, the hidden mounts and the preserved hidden parent id) and
`a_mount_body_the_machine_cannot_afford_is_refused_not_truncated` (both spellings refuse at
exactly their room). Guest, `t-ns-mnt`'s zombie section: the live target's file names its tmpfs
while the reader's `/proc/mounts` does not; after the target chroots, its mount point is
`/t-ns-mnt-target` and the absolute spelling is gone; a zombie `open`s both files to `EINVAL`; a
reaped number is `ENOENT`. Counterfactual, the reader's table and root `/` restored
(`build/counter/target-mounts-counter.log`): the three distinguishing claims redden and the rest
stay green (`FAIL: a live target's mounts file is the target's namespace`, `FAIL: and its mount
points are spelled from its root, under it only`, `FAIL: a zombie's mounts and mountinfo answer
EINVAL at open`); the reaped claim passes either way because `/proc/<pid>` itself is gone, which
is the protocol's own fact rather than this fix's.

Gate: both arms separately on the same tree, host `1760/0` (the two new renderer tests
included); x86_64 `PASS 382 programs, 6 lanes, kunit 486/0`
(`build/gate-target-mounts-x86b.log`), aarch64 `PASS 381 programs, 6 lanes, kunit 468/0`
(`build/gate-target-mounts-a64.log`). `t-ns-mnt` passed in both arms with the target section.
One earlier x86_64 run of the same tree reddened `t-iret`'s CPU-time-signal claim - `with a 30 ms
CPU-time signal armed, the loop leaves at the signal: count exhaustion after 400000000 of
400000000 iteration(s)` - which is the repository's recorded TCG timing flake (§8.0.30, §8.0.44);
the immediate re-run was green, and this round changes no timer, signal or scheduling code.

### 8.0.52 A unix socket's registry row outlived its socket — **FIXED** (2026-12-13)

`net::unix`'s registry is the machine's table of AF_UNIX sockets: `slots: Vec<Option<Slot>>`,
one row per socket, each row a weak handle plus the two name keys the socket holds. `alloc_in`
numbered the next row `slots.len() + 1` and pushed; `Drop for UnixSock` set its row to `None` and
stopped there. So a `socket(AF_UNIX, SOCK_STREAM, 0)`/`close` loop - unprivileged, and the shape
every daemon's restart loop runs - spent one `Slot` per round for the life of the boot, and the
allocator's `allocation_failed` is a machine stop (§8.0.0). The id was also the socket's visible
inode number (`0x7100_0000 + id`), which is what made reuse look forbidden.

Measured first. `docs/notes/probes/probe_unix_sock_reuse.c` on Linux 7.3.6:

```
inos 257804 257805 257806 reused=0
hole 257807 257808 -> 257809 took_hole=0
```

Linux **spends** a socket inode number and never recycles it (`get_next_ino`), while the socket
object itself is freed and its slot in the kernel's own tables goes back. The two facts are
separate: the visible number must keep advancing, the registry row must be reused.

The fix follows that split. `alloc_in` takes the lowest free row (or pushes when every row is
live), `Drop` truncates the trailing free rows after clearing its own, and the inode number comes
from a new monotonic `Registry.next_ino`, masked into the `0x7100_0000` band - Linux's
fixed-width counter shape, where a repeated number can only name a socket that is long dead
because the counter spends one number per *allocation* and at most `fs.file-max` sockets are live.
Reuse is safe because every table that stores an id (`by_node`, `by_name`, a row's own key) is
cleaned in `Drop` **before** the row is freed, and the one lookup that does not start from a live
socket - `accept` resolving its listener through `by_id` - now keeps the listener's file open
across the lookup, where it used to drop the file and re-resolve a number that could by then name
another socket.

Pins. The test kernel's `net.a_closed_unix_socket_leaves_no_registry_row`: the next socket takes a
slot no larger than the one just freed, and 64 rounds of `alloc`/drop leave the table the size
they found it (the registry length is not user-visible, which is why this half is a boot suite).
`t-unix-rustix`'s new claim: a new socket has a new inode number - Linux's measured shape - which
is the half a `t-*` program *can* read. Counterfactuals: the monotonic push with no truncation
reddens exactly the kunit case (`a freed slot was not reused: the ids went 1 then 2`,
`build/counter/unix-slot-serial.log`) while the inode claim stays green; tying the inode back to
the slot reddens exactly the guest claim (`a new socket has a new inode number (1895825410 then
1895825410)`, `build/counter/unix-ino-counter.log`) while the kunit case stays green.

Named residual: the `Vec`'s **capacity** keeps the boot's high-water mark - truncation pops rows,
it does not shrink the allocation. The rows are bounded by the live sockets, which `fs.file-max`
bounds (§8.0.29); a burst's capacity is the same kind of high-water mark Linux's slabs keep.

Gate: both arms separately on the same tree, host `1760/0`; x86_64 `PASS 382 programs, 6 lanes,
kunit 492/0` (`build/gate-unix-slots-x86.log`), aarch64 `PASS 381 programs, 6 lanes, kunit
474/0` (`build/gate-unix-slots-a64.log`). The new case ran in every lane boot on both arms (the
count moved from 486/468 to 492/474 - one case times six lanes), and `t-unix-rustix`'s inode
claim passed in both.

### 8.0.53 A removed set kept its `SEM_UNDO` records, and nothing bounded the list — **FIXED** (2026-12-14)

`src/sched/sysv_sem.rs`'s undo list is a process's adjustments: one `Undo { set: Arc<Set>, sem,
adjustment }` per (set, slot) a `SEM_UNDO` operation touched, held by the task and shared by the
tasks a `CLONE_SYSVSEM` clone makes. `record()` pushed into a `Vec`; only `apply_undo` at the
group's last exit and the `Drop` took anything out. So `IPC_RMID` - which **removes** a set at
once and returns its `SEMMNS` allowance, and is where Linux's `freeary` frees the undo
structures - left every record naming the set in place, holding the `Arc` to the removed set (its
`values` array and its `Perm`) until the process died. A loop of `semget(IPC_PRIVATE, 1024)`,
`semop(+1, SEM_UNDO)` on every slot, `IPC_RMID` grew the heap by ~24 B/slot plus the set's 4 KiB
per round with no ceiling. The other direction was a multiplier, not a loop: the per-namespace
`SEMMNS` (65 536) times the 64 live IPC namespaces times `MAX_TASKS` processes admits ~1 B
records - tens of GB - where Linux has the OOM killer and this kernel has a panicking allocator
(§8.0.0).

Measured first. `docs/notes/probes/probe_sem_undo_rmid.c` on Linux 7.3.6-arch1-2:

```
start           rc=0 semusz=1 semaem=1 semmni=32000 ...
after undo      rc=1 semusz=2 semaem=5 ...
after rmid      rc=0 semusz=1 semaem=1 ...
after 3 rounds  rc=0 semusz=1 semaem=1 ...
```

`SEM_INFO`'s `semusz` is Linux's undo-structure count, and the baseline is **not zero** (another
process held a structure), so the pin reads the *movement*: one live set's record is counted,
`IPC_RMID` returns the count, and three create/record/remove rounds leave it where they found it.
Linux frees the `semadj` array in `freeary`; this kernel's records named the object, so the
object's death was the door they were missing.

The fix has two doors.

* **The object's death takes its records.** `Set` keeps `undo_lists: RefLock<Vec<Weak<UndoList>>>`
  - `sma->list_id` inverted, because a record names the set object: every list that pushes a
  record registers a weak name on the set, and `Set::purge_undo` (called from `remove` and from a
  namespace's `forget`) drops those lists' records naming the set and returns their charge. A
  record that lands **after** the purge - a `semop` already holding the `Arc`, which no removal
  can stop from the table's side - is swept by the next record on that list: a machine-wide
  `REMOVALS` epoch and a per-list `swept` stamp make the sweep one pass on the first record after
  any removal, and its charge goes back with it.
* **The machine has a ceiling.** `MACHINE_UNDO_BYTES` is 16 MiB of
  `UNDO_RECORD_COST = 2 * size_of::<Undo>()` (48 B: the record plus the slack a doubling `Vec`
  keeps), kept by the §8.0.46 budget value with a compare-and-swap `reserve`/`release`.
  `UndoCharge` reserves the call's whole adjustment array **before** the first counter is
  written, `record()` reports which deltas actually became new records, and the unused part goes
  back - so a refusal is `Attempt::Refused(NoMemory)` → `ENOMEM` (Linux's answer when
  `get_sem_undo_list` cannot allocate its `semadj`) with **nothing** applied, rather than a raise
  whose adjustment nobody can undo. The charge travels with the records: `take` hands it to the
  caller, `apply_undo` releases it once the adjustments are applied, `unshare(CLONE_SYSVSEM)`
  **moves** them (`adopt`) instead of re-recording them, and `Drop for UndoList` releases what
  is left. Named divergence: Linux carries no machine-wide undo ceiling; its answer is the OOM
  killer, which this kernel cannot have.

Pins. Host `a_removed_set_takes_its_undo_records_and_their_charge` (the budget read before and
after `remove`), `a_record_left_on_a_removed_set_is_swept_by_the_next_one` (the epoch backstop,
reached without a `remove` call), `the_undo_budget_refuses_past_its_ceiling_and_a_release_makes_room`
(the value's arithmetic), and `a_full_undo_budget_refuses_the_semop_before_it_applies` (a full
store leaves the counter at 0 and records nothing, and the same call is served once the room
returns). Guest `t-sysv-sem`'s new section: `a live set's undo records are counted` (the 64-slot
set moves `SEM_INFO`'s `semusz` by 64), `removing the set returns its records`, and `three
create/record/remove rounds leave the count where they found it` - the shape the probe measured
on Linux.

Counterfactuals. With `purge_undo` removed from `remove` and the epoch sweep left in place
(`build/counter/sem-purge-serial.log`), exactly the two removal claims redden (`FAIL: removing
the set returns its records`, `FAIL: three create/record/remove rounds leave the count where
they found it`) while the live-set movement stays green - the count is real, the lifetime was the
bug. With the ceiling check removed from `Budget::reserve`
(`build/counter/sem-budget-host.log`), exactly the two budget claims redden and the rest of the
module's tests stay green.

Named residual: `record`'s fold search is linear in the list, and the budget caps a list at
349 525 records, so the worst-case `semop` is 500 × list comparisons. Bounded, not cheap; a keyed
lookup (Linux's shape is one `sem_undo` per process and set carrying a `semadj` array) is the
follow-up this names rather than hides.

Gate: both arms separately on the same tree, host `1764/0` (the four new tests included); x86_64
`PASS 382 programs, 6 lanes, kunit 492/0` (`build/gate-sem-x86b.log`), aarch64 `PASS 381
programs, 6 lanes, kunit 474/0` (`build/gate-sem-a64c.log`). `t-sysv-sem` passed in both final
sweeps with its three new claims (`build/test-serial.log`, `build/test-lane-aarch64-1/serial.log`).
Two earlier readings, all unrelated to this round's code and recorded rather than hidden: a single
two-arm run reddened lane 1 on **both** arms - x86_64 stopped printing inside `t-sfd-timer-record`
(a timer program, its last claim then silence past the 90 s quiet limit) and aarch64 died at
`hand_to_init` with the `EXCEPTION: synchronous` observation §13.32 already records as
untrustworthy under a loaded host - and the first aarch64-only run reddened
`sched.alternating` (`[0, 0, 1, 0, 1, 0, 0, 1, 1, 1]`), the scheduler's recorded TCG timing flake
(§12.4a). The isolated re-runs were green; this round touches no timer, signal, scheduler or
boot-handoff code.

### 8.0.54 Two cores placed two stacks at one address, and a page faulted by two cores was refused — **FIXED** (2026-12-14)

The report was the guest's `curl --proto '=https' --tlsv1.2 -sSf https://rsproxy.cn/rustup-init.sh | sh`
on the four-core run machine: a `tokio-rt-worker` of `rustup-init` died with
`segfault at 0 ip 00007dfed7960341 … error 6` and `PFDIAG regs … rdi=0x0`. The bytes at the fault
(`f0 48 ff 07`, `lock incq (%rdi)`) and the module offset (`0x1dd341` from the mapping start)
named `crossbeam_epoch::collector::Collector::register`; `rdi` was the Collector's `Arc` pointer,
read as zero from a `OnceLock` whose value cell had never been written — and the thread-local
`HANDLE` slot that led there held a pointer into **another thread's stack guard page**. A minimal
reproducer — `rayon::ThreadPoolBuilder::new().num_threads(8).build()` in a loop
(`docs/notes/probes/rayon_pool.rs`, which is the shape `rustup-init`'s `install.rs` builds for
`remove_dir_all`) — crashed the same way on four cores and passed on one. Two independent SMP
defects sat behind it, both in the mmap doors.

**1. The placement cursor was per task and read in three steps.** `mmap`'s non-fixed placement
read `get_mmap_cursor()` (the *running task's* field), walked the VMA table (`free_range`), and
wrote the cursor back (`set_mmap_cursor`). Two cores that read the same cursor, both found the
same free run and both placed before either wrote anything took **the same range for two
mappings** — two thread stacks at one address, each thread's TLS block inside the other's stack.
The cursor was also per task, and a thread's copy is the snapshot `clone` made at creation: two
threads placing from those copies are two cursors that never sync. Fixed by one door,
`sched::take_mmap_range`: the **group's** cursor (`space_owner`) is moved by the same borrow that
reads it, and a core that loses that race recomputes from the advanced cursor and lands strictly
below the winner (the search window ends at the cursor, and the winner's base *is* the new
cursor). `free_range` moved from `syscall/linux/proc.rs` into `sched/runtime/child_mm.rs`, and
`mmap`, `shmat` and `mremap`'s move arm all use the one door.

**2. A page populated by another core was refused to the loser.** Two cores faulting one
anonymous page each allocate a frame and zero it; one installs the page, the other's `try_map`
answers `PageTaken`, and `populate_in` turned that into `FaultAnswer::Refused` — a `SIGSEGV` for
a page that is **present**. The file-backed path (`finish_adopt`) had always answered `Resolved`
for the same race; the anonymous arm had not. Fixed: a taken page is a satisfied fault (the
loser's frame goes back).

Measured. The reproducer passed on one core before the fixes, and on four cores it died at the
`Collector` (defect 1). With only the placement door fixed it still died — now with
`segfault at … error 6` on a page two workers faulted at once, `PFDIAG pte=… P=1 W=1 U=1` printed
a moment later (defect 2). With both fixed it prints `ok` on four cores. The pins make each red
exact:

```
counterfactual A (placement three-step again)  FAIL: two threads' placements do not overlap
                                              ((139183770112000, 139183770177536) and the same)
                                              FAIL: thread 0 round 6: its own byte did not read back
counterfactual B (PageTaken -> Refused)       segfault at 7ee477364000 … error 6, two threads,
                                              PFDIAG pte=… P=1 W=1 U=1
```

(`build/counter/mmap-place-counter.log`, `build/counter/mmap-populate-counter.log`; each keeps the
other's claim green.) The pins are the new `t-mmap-parallel` — 1024 placements from eight threads
are pairwise disjoint and each keeps its own byte; one page faulted by eight threads at a barrier
is served to all; a quiet placement still lands — and the probe.

**Named measurement, because the test machine is not the run machine.** The sweep's lanes are
one core, where neither race can interleave; the reading is from the machine's own four-core boot
(`-smp 4`) with the production kernel. The real workload was the user's: the 21 753 664-byte
musl `rustup-init` (sha256 `1552169a…`, downloaded **inside** the guest from the installer's URL
and hashed equal to the host's copy, so the binary was not the variable). Before the fixes it died
at the same point as the report — after `info: default host tuple is …`, when `install.rs` builds
the rayon pool — and after them it syncs the channel and downloads components with **zero**
`segfault` and zero `mpos: trap` lines.

Named residual: `take_mmap_range`'s check-then-place is atomic against another placement, not
against a concurrent `MAP_FIXED`/`munmap` of the range it just reserved (the VMA insert still
happens after the door returns). That race predates this round and needs a per-mm mmap lock to
close; the placement door removes the one a plain `mmap` can hit.

Gate: both arms separately on the same tree, host `1764/0`; x86_64 `PASS 383 programs, 6 lanes,
kunit 492/0` (`build/gate-mmap-x86.log`), aarch64 `PASS 382 programs, 6 lanes, kunit 474/0`
(`build/gate-mmap-a64b.log`), `t-mmap-parallel` passing in both (`build/test-serial.log`,
`build/test-lane-aarch64-4/serial.log`). The first aarch64 run reddened `t-timer-create`'s "and
its remaining time is the span to that instant, within a tick (got 44)" - a 30 ms absolute arm
read back 44 ms, one tick past the claim's 40 ms bound on an emulated aarch64 under lane load,
the recorded timing class (`t-sleep-subtick`, §13.27's clock flake); the immediate re-run was
green, and this round touches no timer or clock code. The SMP reading itself is the named
four-core measurement above, because the sweep's lanes are one core.

### 8.0.55 A socket's rings are eager, and the socket count multiplied them — **FIXED** (2026-12-14)

Every `socket(AF_INET, SOCK_STREAM)` builds a 64 KiB receive ring and a 16 KiB send ring at
once (`Stack::add_tcp_sized`); a datagram socket up to 64 KiB + 64 KiB plus its metadata slots
(`add_udp_sized`), and a listener a pool of up to `LISTEN_POOL_MAX` of them (`open_listener`).
The **per-socket** caps already named this shape (`TCP_RX_MAX`/`UDP_RX_MAX`: "a handful of
sockets would end the machine") - but nothing bounded the **count**, and the descriptor ceiling
is 65 536 (`fs.file-max`, §8.0.29). 65 536 × 80 KiB is ~5 GiB, and a listener's pool or an
`SO_RCVBUF` raise multiplies it again.

Measured. Linux first (`probe_tcp_sock_mem.c`, Linux 7.3.6): default `SO_RCVBUF` stored 131 072
and `SO_SNDBUF` stored 16 384, `somaxconn` 4096, and **4 096 idle TCP sockets moved
`/proc/net/sockstat`'s `alloc` by 4 096 and its `mem` by 0** - Linux charges the rings as data
arrives, not when the socket is made. This kernel's guest, on the run machine's own 2 GiB
(`-smp 4 -m 2048`): a loop of `socket()` printed every 1 000 and **stopped between 13 000 and
14 000** with the machine silent - no `ENOBUFS`, no panic line, the serial ending at
`made 13000` (`build/counter/socket-growth-before.log`). That is ~1 GiB of eager rings beside the
kernel; Linux's answer to the pressure, the OOM killer, is not available to an allocator that
panics (§8.0).

The fix: one machine-wide ring budget, `MACHINE_SOCKET_BYTES` = 256 MiB. A socket's charge is its
**own capacities read back** - TCP `recv_capacity()+send_capacity()`, datagram/raw payload rings
plus their metadata slots - plus a 256-byte `SOCKET_RECORD_COST`, so the refund is exact by
construction. `add_tcp_sized`/`add_udp_sized`/`add_raw` reserve before allocating and answer
`None`, which every socket door maps to `ENOBUFS` - Linux's own answer from `sk_alloc` when the
socket cannot be made. Every removal goes through `Stack::drop_tcp`/`drop_udp`/`drop_raw`, which
read the socket's capacities and refund them: the listener pool and its refills, `close_listener`,
`reap_teardown`, both teardown evictions (`free_entry`'s and `close_listener`'s), the
`settle_*`/`resize_*` re-makes, and `free_entry`'s own immediate removals. `Drop for Stack`
refunds whatever a dying namespace still holds - a namespace can die around descriptors another
task kept. `settle_tcp`/`settle_udp` rebuild the old ring when their move cannot afford the new
one, so a refused `bind`/`connect`/`SO_RCVBUF` leaves a valid socket rather than a dangling
handle.

Measured, and pinned. `t-socket-buffers`: a stream loop stops at **3 266** with `ENOBUFS (105)` -
the budget's number (256 MiB / 80 KiB), not the descriptor ceiling - closing them serves a new
socket, and the datagram loop stops at **2 014** on the same budget with the same refund. The
same loop without the budget is the saved before-reading; with it the raw probe prints
`stopped at 3266: No buffer space available (os error 105)` then `done 3266` and the machine
exits cleanly (`build/counter/socket-growth-after.log`). The aarch64 arm caught a **missing
refund** the x86 arm had hidden behind tick timing: `free_entry`'s teardown eviction removed the
oldest socket with `remove` instead of `drop_tcp`, so on the slower arm the datagram loop stopped
at 217 instead of ~2 000. One line, and the refund is exact on both.

Named divergences: Linux carries no such ceiling (its rings are charged as data arrives and the
OOM killer backs it), and 256 MiB serves ~3 300 default TCP sockets where the file table would
allow 65 536 - the number is the allocator's, not Linux's. A lazy ring (small at `socket()`,
sized at `listen`/`connect`) would raise the count without raising the budget; named, not done.

Gate: both arms separately on the same tree, host `1764/0`; x86_64 `PASS 384 programs, 6 lanes,
kunit 492/0` (`build/gate-sock-x86b.log`), aarch64 `PASS 383 programs, 6 lanes, kunit 474/0`
(`build/gate-sock-a64b.log`), `t-socket-buffers` passing in both.

### 8.0.56 A placement and its description were two steps, and `MAP_FIXED` took the run between them — **FIXED** (2026-12-14)

§8.0.54 gave `mmap`'s address choice one atomic door (`take_mmap_range`) and named what it left
open: the run was **reserved** there and **described** in the VMA table later, and another door
could land in between. The harmful order is specific: a `MAP_FIXED` at the reserved run inserts
its mapping, then the plain call's insert uses `VmaTable::insert`'s take-the-range semantics - so
the plain mapping **overwrites the fixed one**, and the caller that was answered `0` loses the
mapping it made (for a populated fixed mapping its frames are left without a description too).
The other order is legal and documented: `MAP_FIXED` replaces whatever is there, so a plain
mapping made first may be replaced afterwards. Only "fixed first, plain insert later" is a bug.

Measured. New `t-mmap-fixed-race`: a 64 MiB anonymous arena is placed and immediately released,
which pins an address range this test owns (later plain placements descend below it, so nothing
else uses it) and leaves every slot free. Two worker threads walk the slots in lockstep - one
hinting a **shared** read-write `mmap` (its arm builds an unnamed `Memfd` between the address
choice and the table insert, which is the window this test is about), one `MAP_FIXED`ing
`PROT_NONE` at the same slot - released together at a barrier each round. The reading is a kernel
copy out of the slot (`process_vm_readv`): it applies the mapping's permissions without faulting
the caller, so the legitimate outcome (the fixed call came after, the slot is `PROT_NONE`) is an
`EFAULT` and not the test's own death. A **readable** slot when the plain call returned it is the
plain insert having overwritten the fixed one. On the kernel with the lock **removed**
(`with_placement` a no-op): **415 of the 934 slots the plain call took came back readable**
(`build/counter/mmap-placement-counter.log`; the first shape of this pin, a forked child writing
a private mapping, read `192 of 447` at 2 048 slots and `61 of 107` at 512). With the lock: 0 of
26 in the final run.

The fix: `Mm::placement`, a per-address-space lock that every door rewriting the VMA table holds
through `sched::with_placement` - `handle_mmap` (plain, hinted, `MAP_FIXED`, `MAP_FIXED_NOREPLACE`
alike), `munmap`, `mprotect`, `mremap`, `brk`, `madvise` and `mseal`. It is a `SpinLock`, not a
`RefLock`: the guard has to be held across the syscall's own helpers (`take_mmap_range`,
`map_anon`, `vma_insert`), each of which opens its own critical section, and a `RefLock::borrow`
cannot leave the closure it was taken in. The holders are the syscall doors, which run with
interrupts masked, so no holder can be preempted on its own core - the rule that forbids spinning
on a lock a preempted task holds - and none of the bodies parks. This is Linux's `mmap_lock`'s
placement half.

Named residual: the exec loader's own `map_anon`/`map_frames` calls and `fork`'s VMA-table copy
do not take the lock yet, so an `exec` beside a sibling's `mmap`/`brk` is still unordered; and
the lock serializes a whole process's placements, where Linux also allows concurrent reads
(`mmap_lock` read mode) - a placement is a write, so this round is the write half only.

Gate: both arms separately on the same tree, host `1764/0`; x86_64 `PASS 385 programs, 6 lanes,
kunit 492/0` (`build/gate-place-x86f.log`), aarch64 `PASS 384 programs, 6 lanes, kunit 474/0`
(`build/gate-place-a64.log`), `t-mmap-fixed-race` passing in both (`500 slots taken by the plain
call, 0 overwritten` on the aarch64 lane's own one core).

### 8.0.57 The exec loader and `fork`'s table copy need no placement lock — **ARGUED** (2026-12-14)

§8.0.56 named these two open. Both close by argument **at the site**, and the argument has a
Linux reading; no lock was added, because the locks that already exist give the same ordering.

* **`fork`** (`spawn_copy`): the parent's VMA table is copied by `Mm::vma_snapshot`, which
  clones it **under the same borrow** `VmaTable::insert` takes (`src/sched/runtime/child_mm.rs`).
  A concurrent placement therefore lands either **before** the clone - and is copied - or
  **after** it, which is the child's legal "after the fork" state. The cursor read beside it is
  under the task table; either interleaving is consistent: an advanced cursor with no
  description only skips a run, and a description under an older cursor is seen by `free_range`
  in the child's table and skipped. Linux gets the same ordering from `mmap_lock` (write in
  `dup_mmap`); the table's own lock is this kernel's `mmap_lock` for that copy.
* **`exec`** (`exec_replace`/`load_user`): the loader maps into a **private `AddressSpace`** and
  its own `vmas`/`frames` vectors - never into the calling group's `Mm` - and the new `Mm` is
  installed inside `with_table` only **after** `end_group_siblings` (Linux's `de_thread` before
  `exec_mmap`). No other thread can name the new space before the install, and after it the
  group's other threads are gone, so there is nothing left to race. A placement lock here would
  also have to be held while the loader **parks** on a block-device read of the image - the
  park-inside-lock the scheduler forbids.

Measured on Linux first (`docs/notes/probes/probe_fork_mmap_race.c`, 7.3.6): a thread places user
mappings at full speed while the main forks 64 children, each child checks its own
`/proc/self/maps` is a partition and places a mapping of its own - `fork: 64 children, 64
consistent` - and then the same sibling places while the main `exec`s itself: `exec: new image
consistent, mapping served`.

**Attempted pin, and the two defects it found instead.** A `t-fork-mmap-race` was written to race
the same shapes in the sweep; it is **not committed**, because its fork phase exposed a separate
defect and its exec phase a second, both now named for their own rounds:

1. `fork`'s answer can be lost to its own child. With a placing sibling, the test's seventh
   `fork` answered **6** and `waitpid(6)` answered `ECHILD`, while the kernel's own answer log
   showed the child's **caller-level** number was 8 (the child's `getpid` read 14 at its own
   level - the two levels differ by design, `t-ns-pid`). `number_answer`'s live lookup
   (`pid_number_of`) had lost the child's registration by the time the door answered - the child
   had run and exited first - and its `map_or(child, …)` then leaked the **slot**. The child's
   number is on the death record by then (`Retired::numbers`: "the slot is free by the time a
   wait reads the record, so `pid_number_of` has nothing left to ask"), so the fix is to read the
   record there and to let a `wait` selector resolve a number whose live task is gone. A
   prototype of both was measured working for the direct `waitpid` case and is **reverted
   unverified**: it changes `fork`'s and every wait door's answers, and this round has no gate
   for it. The readings are in `build/counter/fork-mmap-race-diagnostic.log`.
2. An `exec` beside a sibling placing mappings **hung** past the harness's 300 s in the same
   test: the sibling is ended by `de_thread` inside the exec, and the new image never ran its
   claim. Whether the hang is the exec path, the test's exec, or the ending of a thread that is
   inside a syscall is not yet measured; the next round owns the reading.

The residual §8.0.56 named is therefore closed as **not a placement-lock defect**, with the
ordering argued from the locks each path already takes and specified against Linux's own.

Gate: both arms separately on the same tree, host `1764/0`; x86_64 `PASS 385 programs, 6 lanes,
kunit 492/0` (`build/gate-fork-x86.log`), aarch64 `PASS 384 programs, 6 lanes, kunit 474/0`
(`build/gate-fork-a64c.log`). The first aarch64 run reddened `t-nanosleep`'s "a one-core
process-CPU sleep is not billed more CPU than wall (40 ms CPU against 31 ms wall)" - the recorded
timer-accounting reading under a six-lane TCG host (§17's AP-clock notes), on a round that
changes no code but comments; the re-run was green. (One intermediate re-run was killed by the
session harness mid-sweep and carries no verdict.) One cross-round caveat, measured rather
than papered over: the x86 arm's `t-rusage-switch`/`t-status-masks` involuntary-switch noise guard
(35) reddened on four consecutive sweeps of this round (+41, +42, +56, +36) while both passed
**alone** (`2 programs, 2 lanes`, `build/gate-switch-alone.log`) and a sweep of the **unmodified
Round-17 tree** - this round's diff stashed - reddened the same sibling claim at `44 -> 80` (+36,
`build/gate-stash-x86.log`): the host's noise had moved, not the accounting. The guard's decisive
half is the voluntary one (a park that is not a park leaves it at +0), so the ceiling was widened
to 64 with today's readings - the same widening its comment records for 10 -> 25 -> 35 - and the
next sweeps of both arms were green.

### 8.0.58 A `fork` answer converted twice names another task — **FIXED** (2026-12-14)

The first defect §8.0.57 named. That entry's own reading of the mechanism was wrong, and the
correction is the point: `number_answer`'s live lookup had **not** lost the child - it answered
`14`, the child's number in the caller's namespace - and the parent still received `6`.

The probe (a `fork`/`waitpid` loop whose child exits at once, run through the one-test harness
inside the boot's pid namespace `4026531841`) read:

```
round 6: fork=6 waitpid=-1 errno=No child process (os error 10)
round 7: fork=7 waitpid=-1 errno=No child process (os error 10)
bad=2
```

and an answer log around the failing round -

```
DBG number_answer slot=16 level=0xf0000001 live=Some(14) chain=[(4026531841, 14)] retired=None
DBG wait_pid_task pid=6 live=Some(14) rec=None
```

- says the scheduler's door answered **14** and the syscall door returned **6**, with
`waitpid(6)` resolving a live slot 14 (a shell child's, number 6) and not the probe's child
(slot 16). One conversion too many: `crate::sched::fork`/`vfork`/`clone` end in `number_answer`,
which turns the spawn's slot into the child's number in the caller's namespace, and
`handle_fork`, `handle_clone_impl` and `handle_clone3` then called `pid_answer(TaskId(child))` on
that **number** - `pid_number_of(number)`, the number read as a slot. Rounds 0-5 survived because
their intermediate numbers (8..13) named no live registration, so the second conversion was a
no-op; round 6's number 14 named slot 14, whose live tenant was number 6, and the answer became
6. That is also why no existing pin saw it: `t-pid-numbers`' fresh-namespace children have
numbers below the slots they occupy, and a lane whose numbers have outrun `MAX_TASKS` (256) never
lands on a live slot at all - the collision needs a live task *in the caller's namespace* at the
slot the number names.

The fix is the three doors returning the scheduler's answer unchanged. The `clone3` handler's own
pidfd path already treated `child` as a number (`pid_task(child)`), so the two spellings inside
one handler disagreed, which is the tell that a conversion belonged to one layer only. The other
half of the round's shape is the record: `number_answer` now falls back to `Retired::numbers` (the
number at the caller's level) when the live lookup has nothing to ask, a wait selector
(`wait_pid_task`) resolves a number whose slot the table has let go from the record, and
`child_visible_to` asks the record's `exit_signal`/tracer for a free slot.

**The lifetime, measured before writing it down.** `release_exited` gives back the memory and the
descriptors at the death but **keeps the slot and its numbers**; `reap` frees them and skips any
slot whose record is still on file. A zombie's number therefore still resolves live, and the
record is load-bearing at the **answer**: `take_retired_current` takes the record and reaps before
`finish_wait`, so `pid_number_of` has nothing left to ask and `pid_answer(id,
&retired.numbers)` reads the record's level. The two fallbacks are the doors' contract for the
other order - a slot gone while its death is still owed - which today's reaper does not produce;
§8.0.57's sentence "the slot is free by the time a wait reads the record" describes the record's
**answer** path, not the selector's.

Pin: `t-fork-answer`, both machines. Claim 1 runs the loop as pid **1 of a fresh pid namespace**
for 300 rounds: the numbers start at 2 and the caller's own slot (≤ `MAX_TASKS`) is in that
range, so the round whose number equals it is reached on every run. Claim 2 forks a child that
exits at once, sleeps 100 ms, and waits - the record's numbers are what the wait reports
(`a child that ended before the wait is still collectable (11 of 11)` in the one-test boot).

Counterfactuals, each on its own kernel and the same pin:

* restore `pid_answer(TaskId(child))` in `handle_fork`: `300 rounds, 1 bad` - the collision round
  - while claim 2 stays green;
* make the named wait pass `&[]` instead of `&retired.numbers`: claim 2 `7 of 11` (the slot
  answered for the number) and claim 1 `300 rounds, 36 bad` (the rounds whose child was already a
  zombie when the wait's first record look ran).

Gate: both arms on the same tree, host `1764/0`; x86_64 `PASS 386 programs, 6 lanes, kunit
492/0`; aarch64 `PASS 385 programs, 6 lanes, kunit 474/0` (`build/gate-fork-answer.log`).

### 8.0.59 `de_thread` retires a sibling without stopping it — **FIXED** (2026-12-14)

The second defect §8.0.57 named, and the first reading of it was a guess at three places ("the exec
path, `de_thread` ending the sibling, or a thread killed inside a syscall"). The reproducer decides
it, and the deciding detail is the core count: the one-test harness boots **one** core, where the
placer can never be running while the execing thread is, and every variant passed. On a 4-core boot
(`build/probes/one-test-boot-smp.sh`, a copy of the harness with `-smp 4`) a minimal program - spawn
a thread that maps/unmaps in a loop, sleep 20 ms, `execve` itself - stopped after
`execrace: execing`, with the new image never printing a line.

Instrumenting `exec_replace`, `linux_dispatch`, the syscall gate and the loader put the stop at a
**different place each run**: inside `load_user`, inside `write_arg_block`, after
`publish syscall result`, at the gate's `sysret`. That is not one missing wait; it is freed memory
being read later. The mechanism, read from the code the prints confirmed:

* `exec_replace` took the task-table lock, called `end_group_siblings` - which marks every sibling
  `exited`, removes it from the group and `retire`s it from the scheduler - and then, **in the same
  lock hold**, dropped the old `AddressSpace` (freeing its page tables) and returned the frames the
  old image owned.
* Retiring removes a task from the queues; it does not stop a task that is **running on another
  core**. That sibling kept executing inside its `mmap`/`munmap` on the page tables the exec had
  just freed, and returned to user mode through them. The comment the teardown carried - "every
  sibling is retired now, so none of them can run on those tables again" - is true only on one core.
* `release_exited` (the scheduler's reaper) had the same gap from the other side: it releases
  **every** `exited && !released` task, so it could free a running sibling's `Mm` frames and
  address space before the sibling had left its core.

**The fix is two phases plus one filter.**

1. `exec_replace` marks the siblings under the table lock and **returns** it, then parks
   (`sleep_ns(1 ms)`) until no marked sibling is in `currents` or `switching_from` - the test
   `reap`'s own loop already uses for stacks. The mark is a loop that re-scans after each wait: a
   sibling still running can make one more `CLONE_THREAD` child in the window, and only a scan
   after it has stopped proves the group quiet. Then the teardown/install runs under the table lock
   as before (`Table::any_running`, `end_group_siblings` now answers the ids it ended).
2. `release_exited` skips a due task that is still on a core (`id == me` excepted: the exit path
   releases the leaving task itself, which is in the kernel's exit sequence and runs no user code
   again). A task on a core has not finished running, and its memory is not the reaper's to free.

**Pin: `t-exec-de-thread`** (both machines). The race is SMP-only, and the default sweep's lanes
are one core (`xtask/src/selftest.rs` sets `config.cpus` to `MPOS_CPUS` or 1), where the pin passes
trivially; the reading is the same gate with `MPOS_CPUS=4`, whose lanes are the four-core machine
this race is about. Twelve rounds: each image spawns a
`MAP_SHARED|MAP_ANONYMOUS` placer (the shared arm builds a file between the address choice and the
table insert, the longer placement), sleeps 5 ms, and `execve`s itself with the next round's number
on the argv; the final image asserts `/proc/self/maps` is a partition and a private mapping is
served. Four-core one-test boot: `ok: the exec'd image's maps is a partition (11 lines)`,
`ok: a mapping the exec'd image makes is served`, `exit=0`.

Counterfactuals on the same 4-core boot:

* **without the wait** (mark, retire, tear down in one lock hold): the pin hung 2 of 2 runs at
  `=== RUN t-exec-de-thread` until the harness's timeout, and the scratch probe hung 4 of 4 at
  `execrace: execing`;
* **with the wait but without the `release_exited` skip**: 2 of 2 green, so the wait is the
  load-bearing half this pin measures - the skip is the other door's side of the same rule, and the
  wait alone shrinks its window below this pin's reach.

Named residuals: a sibling that is *running* can still enter syscalls (another `execve` included)
until its next tick, so two execs from one group are not ordered against each other - the wait only
bounds the teardown to after the sibling is off-core; and the execing task parks in 1 ms sleeps, so
a sibling stuck in an uninterruptible kernel path delays the exec (Linux's `de_thread` waits too).

Gate: both arms on the same tree, host `1764/0`; x86_64 `PASS 387 programs, 6 lanes, kunit
492/0` (`build/gate-de-thread-r2.log`), aarch64 `PASS 386 programs, 6 lanes, kunit 474/0`. The
first x86_64 attempt reddened `t-iret` and nothing else (`=== FAIL t-iret exit=1`, the recorded
multi-arm TCG CPU-time-signal flake, §8.0.39), and the re-run was green. The sweep's lanes are one
core, so the pin passes there trivially; its SMP reading is the four-core one-test boot above.

### 8.0.60 A lease's object list is a caller's pointer read without a guard — **FIXED** (2026-12-14)

`DRM_IOCTL_MODE_CREATE_LEASE` reads a `u64` pointer and a `u32` count from the ioctl argument
and then built `core::slice::from_raw_parts` over the caller's pointer and iterated it. Every
other array this card reads is validated by `user_array` first (`src/drivers/drm/ioctl.rs`:
`count == 0 || ptr == 0` refuses, else `buffer_ok(ptr, count * elem, write, from_user)` — a
pointer the caller cannot read answers `EFAULT`) — but `create_lease` only checked the count
for `0`, the flags, and its 16-object bound. The doc comment above the door even claimed the
`user_array` guard: a pointer the caller cannot read was therefore a **ring-0 page fault on a
user address**, and this machine takes the whole boot down on one (`panic = "abort"`, the
QEMU reset). The machine-killer shape was the raw deref itself: the fix is the guard the
comment promised.

Measured against Linux's `drm_mode_create_lease_ioctl` (drivers/gpu/drm/drm_lease.c): the
object list is copied with `memdup_array_user(_obj_ids, object_count, sizeof(__u32))`, whose
`copy_from_user` is definitionally `EFAULT` on a pointer the caller cannot read; `EINVAL` for
the per-object checks follows it, and the whole list is read before any object is judged.
This kernel's order matches: flags `EINVAL` first, then the array itself (`EFAULT`), then
object by object (`EINVAL`). The 16-object `E2BIG` is a named divergence — Linux has no
ceiling here, but this card holds four KMS objects, so no caller that passes ids the card can
serve ever reaches it; it remains only as the garbage-count tripwire it was written for.

**Pin: `t-drm-lease`'s `an unreadable object list is EFAULT` claim, both machines.** The
claim builds a valid request struct whose `object_ids` is `0x1000` — an address nothing maps —
and asserts the ioctl answers `EFAULT` and the machine stays up. The struct being valid is
what makes the refusal land in the array: the same request with a mapped list is served, so
only the pointer can be the reason.

Counterfactuals (the machine-killer, captured before the guard):

* `build/counter-rtn25-serial.log` — the ioctl read through `0x1000` directly:
  `ok:    an empty lease is refused` then `KERNEL PANIC: #PF at 0x1000 (PageFaultErrorCode(0x0))`
  with the faulting registers naming the request (`r12 0x4` = one `u32` element, `r14 0x1000` =
  the object-list pointer) and the machine stopped before any verdict printed;
* `build/counter-rtn25.log` — the run wrapper's `0 verdict(s) in the log` and lane exit
  `Some(35)` (the reset code) against `test x86_64: FAIL`.

Gate: both arms on the same tree, host `1765/0`, x86_64 `PASS 389 programs, 6 lanes, kunit
492/0`, aarch64 `PASS 388 programs, 6 lanes, kunit 474/0` (`build/gate-lease-objarray-r2.log`),
with the claim at `ok:` in both machines' lane serials. The first both-arm invocation lost
x86_64's `t-iret` alone (`=== FAIL t-iret exit=1`, `count exhaustion after 400000000 of
400000000 iteration(s)`) — the recorded multi-arm TCG CPU-time-signal flake (§8.0.30, §8.0.44,
§8.0.59) — and the immediate re-run was green, exactly as that record predicts; this round
changes no timer, signal or scheduling code.

### 8.0.61 A receive wrote its answer into caller memory it never checked — **FIXED** (2026-12-14)

Six receive doors stored into the caller's memory after taking a message, and none of them
asked whether that memory could be written. A `sockaddr_nl` is twelve bytes; the slots a
receive fills are `recvfrom`'s `src_addr`/`src_addrlen`, `recvmsg`'s `msg_name`, the
`msghdr` write-back (`msg_flags`, `msg_namelen`, `msg_controllen`) and the control buffer —
and `src/net/socket.rs` wrote them with `write_unaligned`, `write_bytes` and
`copy_nonoverlapping` on numbers that arrived from user space:

* the route-netlink `recvfrom` guarded the payload with `buffer_ok(buf, len, …)` and then
  wrote `AF_NETLINK` at `args[4]+0`, two zero words at `+4`/`+8` and `12` into `args[5]` —
  neither slot ever checked;
* the route-netlink `recvmsg` wrote `msg_flags` at `msghdr+48` and the address into `name`,
  where `read_msghdr` had only judged the struct **readable** (`buffer_ok(…, false, …)`);
* `recvmsg_netlink` wrote twelve zero bytes over `name`, then a 28-byte `SCM_CREDENTIALS`
  into `control` — the only test was `control_len >= CMSG_LEN`, never `buffer_ok` — and
  `msg_flags` at the end;
* the device-event `recvfrom` built its slot pair only when **both** pointers were non-null,
  so `src_addr` set with a null `src_addrlen` reached a twelve-byte store with no check at
  all, and the `validate_source_slot` it did call is a `sockaddr_in` width (16) for a
  `sockaddr_nl` (12);
* the vsock `recvmsg` took the first iovec with `first_iovec` (which validates the iovec
  **array** and nothing else), built `slice::from_raw_parts_mut` over the segment and only
  then asked about the `msghdr`;
* the unix-datagram `recvmsg` wrote `msg_flags` and `msg_controllen` back through a guard
  that covered neither.

Each of those is a ring-0 page fault on a user address, and this machine ends on one
(`panic = "abort"`). The shape is §8.0.60's one door over: a caller's pointer used without
the check the code beside it already makes.

**Measured against Linux before the fix** (`docs/notes/probes/probe_netlink_output_slots.c`,
a current host, one queued `RTM_GETLINK` dump per row so "was the front consumed?" is
answered by *which* interface the next peek names; `docs/notes/probes/probe_netlink_control_room.c`
for the control room, row by row from 0 to 34 bytes; `docs/notes/probes/probe_vsock_iov.c`
for the vsock ordering):

* an unwritable `src_addr`, an unwritable `src_addrlen`, an unwritable `msg_name` and an
  `msghdr` in a read-only page are each **`EFAULT` with the message consumed** (the front
  moves from `lo` to `eth0`) — so the slots are judged *after* the take, never before it;
* the **length word is written first**: with an unmapped `src_addr` the `*src_addrlen` still
  reads 12, and with an unmapped `src_addrlen` the name buffer is untouched. That ordering
  is why the guard is two steps, not one;
* `src_addr` set with a null `src_addrlen` is `EFAULT`; a null `src_addr` touches **neither**
  slot (the sentinel survives); zero bytes offered copies no name and answers, over an
  unmapped pointer included; four bytes offered over four mapped bytes copies
  `10 00 00 00` and answers — the copy is bounded by the **room**, not by the struct;
* the control buffer is the one that does **not** fault: an unmapped or read-only control
  pointer is **delivered** with `msg_controllen` 0 and no flag (the record is lost, not the
  event), and a room shorter than the record is delivered with `MSG_CTRUNC` — below 16
  bytes nothing is written and the length reads 0, from 16 to 27 a record truncated to the
  room with `cmsg_len` the count written, from 28 the whole record. This kernel answered
  **`EMSGSIZE` and dropped the event** for a short room, which is no answer Linux gives on
  this door at all;
* an unconnected vsock `recvmsg` over an unmapped segment is `ENOTCONN`, so the connection
  is asked before the room is.

**Pins.** `t-netlink` carries eleven claims (the two route doors: unmapped `src_addr`,
unmapped `src_addrlen`, the null-length half-pair, the null address, zero bytes offered,
unmapped `msg_name`, a read-only `msghdr`, and that the refused answer is consumed and the
socket still works). `t-uevent-doors` carries the device-event door's (unmapped `msg_name`,
read-only `msghdr`, an unmapped control buffer losing the record and not the event, and
three control rooms — 8, 20 and 64 bytes). `t-unix-dgram` carries the unix door's
read-only `msghdr` and the consumed message behind it. The read-only-`msghdr` rows ride the
raw `SYS_recvmsg`, not musl's wrapper: the wrapper writes the caller's `msghdr` itself, and
the claim is about what the *kernel* stores (measured — through the wrapper the row died in
user space with `segfault at 7e3dddfad000` before the kernel was reached).

Two harness lessons, both measured here. A poll loop that stops only on `n >= 0` **discards
the refusal it is waiting for** and reports the last `EAGAIN` — the read-only-`msghdr` row
read `errno=Some(11)` while the kernel had answered `EFAULT` on its first try; `poll_raw`
now stops on any errno but `EAGAIN`. And an unconnected datagram socket answers `ENOTCONN`
to a plain `send`, so the unix row uses a `socketpair`.

Counterfactuals (the machine-killer, one door at a time, the guard stashed):

* `build/counter-r26-netlink-x86.log` — the route door alone:
  `KERNEL PANIC: #PF at 0x1000 (PageFaultErrorCode(CAUSED_BY_WRITE))` at the `UNMAPPED`
  address, lane `Some(35)`, `0 verdict(s) in the log`;
* `build/counter-r26-x86.log` — the device-event door alone:
  `KERNEL PANIC: #PF at 0x7eca679b5030 (PageFaultErrorCode(PROTECTION_VIOLATION | CAUSED_BY_WRITE))`,
  the same lane verdict;
* `build/counter-r26-unixdgram-x86.log` — the unix door alone:
  `KERNEL PANIC: #PF at 0x7e0345682030 (PageFaultErrorCode(PROTECTION_VIOLATION | CAUSED_BY_WRITE))`,
  the same lane verdict.

With the guards, the same three programs print every claim `ok:` and the lanes end 0.

Named residual: the vsock `recvmsg` door has no pin. A test boot never has the vsock bus
(`xtask/src/selftest.rs` sets `config.vsock = false` — two lanes claiming one CID abort
QEMU), so no `t-*` program can reach it; its guard is the same `buffer_ok` pair as the
others, and the ordering question its comment cites is measured (`probe_vsock_iov.c`) but
only on the unconnected shape, because this host's bus refused every loopback connect
(`ENODEV` on cid 1 and 2, `ECONNRESET` on cid 3).

Gate: both arms on the same tree, host `1765/0`, x86_64 `PASS 389 programs, 6 lanes, kunit 492/0`,
aarch64 `PASS 388 programs, 6 lanes, kunit 474/0` (`build/gate-r26-r2.log`, `GATE_EXIT=0`), with
the new claims at `ok:` in both machines' lane serials. The first both-arm invocation
(`build/gate-r26.log`) lost x86_64's `t-iret` alone on its recorded claim — `count exhaustion
after 400000000 of 400000000 iteration(s)`, the multi-arm TCG CPU-time-signal flake (§8.0.30,
§8.0.39, §8.0.44, §8.0.59) — and `t-nanosleep`'s `a one-core process-CPU sleep is not billed
more CPU than wall (32 ms CPU against 23 ms wall)`, a timing reading under six TCG guests
sharing a host (AGENTS.md's recorded shape for it). Both passed alone on the immediate re-run
(`PASS 2 programs, 2 lanes, kunit 164/0`) and the full re-run was green on both arms; this
round changes no timer, signal or scheduling code, and its own three pins were green in the
first invocation too.

### 8.0.62 A pty writer consumed its wake list, and a large master write froze the tty — **FIXED** (2026-12-17)

A single tty could stop for ever while the rest of the machine - and another tty - kept working.
`probe_pty_bigwrite.c` pins the kernel shape: a raw pty slave drains 256 bytes every 2 ms while a
blocking master writes 100 000 bytes in one call (the length is larger than `INPUT_MAX`). Before
this round the probe died by `alarm`: `mpos: probe_pty_bigwri[923] died of signal 14` (`Alarm
clock`, rc 142), and after it `master write: n=100000 errno=0`, `child status=0 total_ok=1`, rc 0.

`Tty::wake_input_writers` **took** `input_waiters` with `core::mem::take` on the first wake.
`write_slave_backpressure` subscribes once, then loops: the first read frees room, the writer
writes its part into a queue that fills again, and the second wait parks with its id no longer on
the list - every later read wakes an empty list, so the writer never returns. The same take was
used for `Tty.waiters` on completed lines: safe only for a blocking reader that re-arms on its
next pass, not for a `poll`/`epoll` subscriber that re-parks inside its own loop or for a second
reader that lost the line to a sibling. A waker must not own the removal of a waiter.

**Design fix:** `WaitList` (`src/vfs/tty.rs`, used by `Tty` and `Pty`) has only `subscribe`,
`unsubscribe`, `snapshot` and `wake_all`; there is no operation that consumes the list. `snapshot`
copies under the lock when the producer decides to wake (still under the same critical section as
the condition it read), and `wake_all` wakes that copy after the lock; waiters leave only through
their own `unsubscribe` when their wait returns. `Tty::receive_byte`, `write_input` and `write_at`
snapshot readers; `read`, `poll`/`epoll` and pty writers unsubscribe themselves. Host pin:
`vfs::tty::tests::a_wait_lists_wake_does_not_consume_its_subscribers`; guest pin: `t-pty`'s
`a blocking 64 KiB master write completes as the slave drains (wrote 65536, errno 0, read 65536)`.
`t-pty` passes in the guest; the 100 000-byte probe is the counterfactual measurement above.
Gate `build/gate-tty-wake.log`: host 1798/0, x86_64 `PASS 390 programs, 6 lanes, kunit 528/0`
in 100 s, clippy within the ratchet, both kernel targets build, both fmt workspaces clean.

### 8.0.52 The VMA description split reserved nothing, and a `mprotect` could reach the infallible allocator (BUG-013's first half, 2026-12-18)

The `mmap` handler reserved one `BTreeMap` node before an insert, because a
`BTreeMap::insert` cannot hand back the node it failed to get (`§8.0.6`). Every
other door that rewrites the VMA table reserved **nothing**:

* `munmap` / `mprotect` / `mlock` go through `VmaTable::split_out`, which takes
  a description out and puts up to **two** back - the halves either side of a
  hole in the middle of a run;
* `mremap`'s move lifts the source descriptions and re-inserts them one at a
  time;
* `brk`'s shrink clips its tail, and its grow claims one description per gap;
* `shmat` inserted a description with no reservation at all.

So a table whose node could not be had reached the infallible allocator, and
that answer is to stop the machine. Linux never gives it: measured on 7.3.6
(`docs/notes/probes/probe-split-limit.c`), with `max_map_count` **reached**,
`mprotect` of one page inside a two-page range answered `0`. A split is not an
addition, so the ceiling does not charge for it - and a kernel that answered
`ENOMEM` there, or stopped, would be wrong in a way no program can report.

#### What the probe also measured

`probe-split-limit.c` walks to the ceiling (1 048 576 descriptions on this
host) and then splits a page at it: `mprotect` a one-page hole answered `0`.
The sysctl itself is **not** namespaced, so the earlier draft that tried to
lower it inside `unshare --map-root-user` was refused `EACCES` - a user
namespace grants `CAP_SYS_ADMIN` over its own namespaces, not over the host's
sysctl. The ceiling had to be walked to rather than set.

#### The code

* `heap::DescriptionRoom` now holds **two slots**, and `description_rooms(n)`
  takes the count a split needs. The reservation is all-or-nothing: a second
  slot that cannot be had releases the first, because half a reservation is a
  promise the caller cannot keep.
* `reserve_split()` at the `munmap`/`mprotect`/`mremap`/`brk` facades asks
  **before** anything is released, and answers `ENOMEM` - Linux's own answer
  for a `munmap` whose split the machine cannot describe. A clip whose nodes
  could not be had after the frames were gone would leave the table describing
  a freed range, which is a second free waiting to happen.
* The room is a **parameter** on every mutating table door
  (`vma_insert`, `vma_insert_present`, `vma_remove_range`, `vma_lift_range`,
  `vma_set_prot`, `vma_take_range`). That is the design fix: a new door cannot
  forget the reservation, because the compiler will not let it compile without
  one. The pre-fix tree had no such parameter, so nothing enforced it.
* `brk` needed a read-only plan first: it runs inside `with_table`, where an
  allocation re-enters a borrowed table, so `brk_plan` answers what the call
  will change (refuse / idle / shrink / grow with a gap count) and the
  reservations are taken outside the borrow. `if let` on a decline and nothing
  else: the body consumes exactly the rooms the plan promised.
* `mremap`'s **move** took the reservations one at a time, right where each
  reinsert happened - and that was wrong in the way this round exists to stop.
  The lift comes first, the pages move second, the reinserts third, so a
  refusal at the third step returned `ENOMEM` with the mapping's descriptions
  already out of the table and its frames already at the new address: the
  mapping would be described by nothing, at an address the next `mmap` could
  hand out. Found by re-reading the diff before it was committed, not by a
  test. The fix is that the door **counts first**: `VmaTable::overlapping_len`
  (read under no mutation) says how many descriptions the lift will hand back,
  and `mremap` reserves two for the split plus one per lifted description plus
  one for the grown tail *before* it lifts a single one. `take_vmas` now takes
  its room as a parameter, so the lift cannot quietly ask for its own after
  the fact.

#### Pins and what is review-only

* Guest: `t-map-count-sysctl` gained a **split-at-the-ceiling** claim - a
  three-page run, a `PROT_NONE` hole in the middle, while the table is at its
  lowered ceiling. A hole at an *end* trims one description into one (no
  second node), so a first draft that holed the first page was not a split and
  stayed green under a refused-reservation counterfactual; the middle hole is
  the shape that needs the pair.
* Counterfactual: `protect_user_range` refusing the split (`return
  Err(ENOMEM)`) reddens the claim - measured, the lane hung rather than
  printing the summary, because the program's earlier claims had already
  asked for a split.
* **Review-only, and named:** the reservation's *failure* cannot be forced at
  runtime - the machine allocator has no fail-on-demand knob, and `mm::heap`
  is machine-compiled so a host test cannot reach `description_rooms`. The
  guarantee is therefore structural (the parameter) and behavioural (the
  ceiling claim), not a red-run. If a future change removes the parameter, the
  compiler catches it; if it removes the reservation *inside* the facade, only
  review does.

#### The remainder of BUG-013

The row stays open for the other user-steerable growth paths. A hand walk of
the syscall layer this round found them already bounded: `semop` is capped at
`SEMOPM` before `read_sembufs` (500), `semctl`'s `GETALL`/`SETALL` at `nsems`
(`SEMMSL`), `msgrcv`'s payload at `queue.msgsize`, `getsockopt`'s id array at
`collect_capacity`, `keyctl`'s payload at `MAX_PAYLOAD`, `setgroups` at
`NGROUPS_MAX`, `userfaultfd`'s `UFFDIO_COPY` at one page (`copy_len_ok`), and
`futex_waitv` at `WAITV_MAX`. What the walk found instead was the VMA table -
the one store every one of those paths can reach indirectly.
