# §10 Phase 10: Performance

Part of the split `docs/notes/` evidence library — routing for every `§N.M` pointer is in
[index.md](index.md). Section numbers are unchanged from the original `NOTES.md`.

## Phase 10: Performance

One number framed this phase: `ping 127.0.0.1` measured 20 ms on the 100 Hz build (7.5 ms at the current 250 Hz) against the host's 0.03 ms. The cause was architectural rather than slow code - every blocking network wait slept a whole …

### 10.1 Network Latency — **DONE**

- Blocking socket calls (`recv`/`send`/`connect`, TCP/UDP/raw) park on their own readiness through `block_until_deadline` instead of sleeping a tick per round; signals still end them as `EINTR`. Sockets register with the stack through …

### 10.2 Context-Switch and Fork Cost — **PARTIAL** (three of four landed, measured)

**Why**: every task switch saved and restored 512 B of FPU state (`fxsave`/`fxrstor` unconditionally), rewrote CR3 with a full TLB flush, and `fork` walked the entire address space to mark pages COW with a flush after every page. A busybox …

_Anchors:_
- **Why PCID is not done, and it is a decision rather than an oversight.** Three

### 10.3 Syscall Path — **PARTIAL** (the cheap half landed)

**Why**: every scheduler turn and every clock tick scanned every task slot for an armed interval timer whether any process had armed one, and every user-buffer operation walked four page-table levels per page.

### 10.4 Pipes and Per-Frame Allocations — **DONE** (all three landed; the rate pair awaits two gate runs)

**Why**: pipe reads and writes moved bytes one at a time through a `VecDeque` (`pop_front`/`extend(iter().copied())`), and the network path allocates and frees a fresh `Vec` per frame in each direction.

_Anchors:_
- **64 KiB resident** worst case before the first allocation exists (§10's rule-4
- *succeed* (see `docs/uapi/` §5.2) — the honest refusal this kernel gives until the TX ring has a
- (§10's rule-4 discipline). The counterfactual comes free with the before run: with
- (§5.1 item 27). The gap was named in this section's own entry — a blocking UDP send answered

### 10.5 Filesystem and Block Read Path — **PARTIAL** (the verifiable one landed; the disk-backed instrument now stands too)

**Why**: ext4's cache was a 512-slot direct-mapped array that thrashes on large working sets, path resolution reads a directory block per component on a miss, and each 4 KiB write leaves for the device as eight 512-byte synchronous …

_Anchors:_
- **Why the other two are not done, and it is one reason between them.** They
- (§6.3), the two programs of this instrument are separate processes, and *the
- With the instrument standing, the two deferred items keep their order: readahead
- `Descriptor::set_buf` → `Hal::share`). So the open question §10.5 left here — "whether the
- **catches up**. §7.3's "a deadline in ticks would never expire" is still true
- (the new program on both arms), `mpos-kunit 32/0` both. What stays named of §10.5's

### 10.6 Serial Output — **DONE**

**Why it mattered**: UART transmit used to be polled with the console lock held; on real hardware a 60-byte line costs ~5 ms of machine-wide stall (QEMU's emulated 16550 never blocks, which is why it does not show here). The kernel's own …

### 10.7 Sub-Tick Sleeps — **LANDED on the first machine** (the second's clock is the named gap)

**CLOSED, and the landing's own debt named and paid (2026-10-24, §6.24).** The "second's clock is the named gap" line above outlived its truth by one day: the second machine's clock was never the problem - the *second clock* was. The …

_Anchors:_
- **Claimed now too (2026-10-24, same day as §6.24)**: the second machine's wake

### 10.8 The build's own cost: an incremental rootfs, measured before and after — **LANDED** (xtask)

The change: `cargo xtask rootfs` used to answer *any* touch of `rootfs.toml` with a full reinstall — GPT, both filesystems, `apk add --initdb` for thirty-odd packages over the network — because the staleness rule was one mtime comparison …

### 10.9 The 9p share's message size — **LANDED** (client-side, measured)

_Anchors:_
- **8192** — 8192
- **131072** — 131072
- **131072** — 131072

QEMU printed this on every boot that mounted the host share:

_Anchors:_
- 8192 — 8192
- 131072 — 131072
- 131072 — 131072

### 10.10 The 9p client's reply buffer — **LANDED** (measured; the round trip dominates)

**Why**: every 9p message built its answer in a fresh buffer as large as the mount's negotiated `msize` — 128 KiB of `alloc_zeroed` per round trip, paid identically by a 39-byte `Tread` and by a full read. `read_dir` paid a second one per …

### 10.11 The VMA table is a tree, and a process may hold 65 530 mappings — **DONE** (2026-10-30)

R.8's remaining half was "the global allocator's `Vec` growth still panics", and the question behind it is narrower than it reads: *which kernel allocation can a user steer without a bound?* The audit answered it for every store but one. …

#### 10.11a The ceiling is a file, and the word on it is enforced — **DONE** (2026-10-30)

§10.11 named one divergence: there is no `vm.max_map_count` sysctl to raise the number. On Linux that number *is* a file, and the next `mmap` is answered against what the file says — so this kernel keeps it there too, and the file is the …

### 10.12 A wait's buffer is sized by what can be filled, and validated as it is written — **DONE** (2026-11-01)

R.8's remaining half was "the global allocator's `Vec` growth still panics", and §10.11's audit found every store bounded but one — reading `buffer_ok` as the answer for `poll`'s and `epoll_wait`'s arrays. It is not, and the reason is a …

_Anchors:_
- (`docs/notes/` §8.0), so a process could end the machine by asking for a large

### 10.13 A wait may name every descriptor it may hold, and the array is judged by what it reads — **DONE** (2026-11-01)

§10.12 fixed `epoll_wait` and named the shape; this asks the same question of the other wait. `poll(2)`/`ppoll(2)` measured `nfds` against `MAX_IO` (one mebibyte, 131072 entries at eight bytes) and answered `EFAULT` past it, and it sized …

## §10.14 `select(2)`'s count is the table's, not a libc constant — DONE (2026-11-01)

`select_inner` (`src/syscall/linux/fs/file.rs`) refused `nfds > FD_SETSIZE` (1024, a **libc** constant, `src/syscall/linux/abi.rs:248`) and then sized its copy from the caller's own number. Both halves are wrong, and the second one was …

## §10.15 A private mapping of a file faults its pages in — closed (2026-11-01)

Found while chasing why `sway` with `WLR_BACKENDS=drm` printed nothing for twenty seconds (§7.4's note, item 175). `strace -f` on that run shows the time inside **one `mmap(2)`**:

## §10.15a A syscall may read a page of a private file mapping it has not touched — item 188

§10.15's fault path was right and its *admission rule* was left behind. `4930158` turned a private mapping of an ordinary file into a faulting one, but `kernel_lazy_accessible` — the question `buffer_ok` asks before a syscall does a raw …

### The second half: the page is brought in *before* the copy, not under the filesystem's borrow

The admission rule above is necessary and not sufficient, and the aarch64 sweep is what said so: `t-mmap-file-lazy` did not answer `EFAULT` there, it panicked —

### 10.7a The loader's image read asked the device for one block per page

`execve` of the guest image's 21 753 664-byte static `rustup` spent almost all of its kernel time in `map_image`'s per-page read: 4 641 pages, one `read_at` of 4 KiB each, and `read_at`'s own request width is the caller's (`want = …

### 10.7b A write costs a millisecond, and that is what an install spends its hour on

`rustup toolchain install` completed correctly (a full stable toolchain in the guest, `rustc --version` in 4 s - `docs/notes/` §8.0.21) but its *command* never returned inside 2 300 s. The question was where the seconds go, and a probe …

#### §10.7b's second reading: it is the metadata, not the data

The same question asked per operation (`c.c`: 300 of each on the ext4 root and on tmpfs, host numbers from the same probe):

_Anchors:_
- * batching a **sequential data write** into a run (the change §10.7b named) buys

#### §10.7b's arithmetic, from the code: a `create` is five or six block writes

_Anchors:_
- **1** — the inode bitmap block
- **2** — the group descriptor block (free counts)
- **3** — the superblock (the same two counts, u32 shape)
- **4** — the new inode's inode-table block
- **5** — the directory's data block (the new entry)
- **6** — the parent directory's inode-table block

The measured 1 324 µs for `create`+`close` is not a mystery once the write calls are counted (`src/vfs/ext4/{mod,alloc}.rs`):

_Anchors:_
- 1 — the inode bitmap block
- 2 — the group descriptor block (free counts)
- 3 — the superblock (the same two counts, u32 shape)
- 4 — the new inode's inode-table block
- 5 — the directory's data block (the new entry)
- 6 — the parent directory's inode-table block
- Six blocks at the ~0.5-1 ms per 4 KiB write §10.7b measured is 1.3 ms, which is

### 10.16 A system call paid two traps for the time and one for its own core id — **DONE** (2026-12-16)

**Why it mattered**: the guest's `cargo --version` took **1.60 s** where the same binary
answers in milliseconds natively, and `strace -c` put 753 calls against 1.01 s - a fixed
cost per call, not a slow handler. Measured under KVM on the four-core machine
(`-accel kvm -cpu host`), with `rdtsc` in userspace around the call: `getpid`
**361 283 cycles (95 µs)** against **968** for the same probe natively, `mmap`+`munmap`
1 084 996, `clock_gettime` 414 365. The distribution is flat (minimum 271 320 across 20 000
calls), so this was not a tail: every call paid it.

**The two instructions.** Sampling the kernel's PC through QEMU's gdb stub (100 samples,
release + debuginfo, resolved with `addr2line`) put **81 %** of them in `hpet::read64` and
**16 %** in `__cpuid_count`. Both are traps out of a guest:

- `since_boot_nanos` read the HPET's memory-mapped counter directly - two loads, two VM
  exits, **11.5 µs each** (the kernel's own boot microbenchmark over 1 000 reads) - and the
  gate asks the clock about **five times** per call: the IF=0-span instrument's two, the
  itimer's check, the deferred-flush settlement, and each wait's deadline. (The count read
  nine with four temporary timestamps in the gate.)
- `core_index()` *is* `apic_id()`, which was `cpuid(1)`. `CPUID` is always emulated, and
  the scheduler's table lock asks for a core token on **every borrow** - `check_itimer`,
  `enter_syscall`, `leave_syscall`, `has_tracer`, `percpu::here`, `slot()` - so one system
  call paid it several times.

**The clock: the counter once a tick.** The PIT handler samples the counter once per period
(250 Hz) and publishes it with the TSC of the same instant under a seqlock
(`hpet::sample_at_tick`); a reading in between is that anchor plus the TSC's delta scaled by
the ratio the last two anchors measured, clamped below one tick so a stale anchor cannot
report past the tick that will replace it. The HPET stays the referee - it is re-read every
period, so no rate assumption outlives one - which is why the TSC alone was refused: its
drift does not announce itself, and that sentence is the reason this module exists. A fixed
cache window was refused the same way: a clock that steps is worse than one that costs. Only
the boot's pre-anchor reads still touch the register file.

**The core: the task register.** Every core loads its own TSS, so `STR` names a descriptor
whose index *is* the core's slot - one instruction, no memory, no trap (`gdt::core_slot`) -
with `cpuid` as the fallback before any TSS is loaded, and the APIC id cached per slot. **The
trap this hid**: a TSS takes *two* GDT entries (`append` reserves the descriptor and its
continuation), so the selectors are 40, 56, 72, 88 - indices 5, 7, 9, 11. The first version
computed `index - first`, which put core 1 on core 2's TSS: the four-core boot died mid-line
at the handoff (`mpos: ha`). The distance is halved and range-checked now, and the boot's own
`4 distinct TSS base(s) across 4 core(s)` passes.

**After**, same probe and machine: `getpid` **3 101 cycles**, `mmap`+`munmap` **14 826**,
`clock_gettime` **3 065** (native 1 118), and the guest's `cargo --version` **0.12 s**. The
clock's rate was cross-checked against `rdtsc` over a 10 ms window (263 600 ns per 10^6
cycles, 10.02 ms measured), 200 000 readings step backwards zero times with a 2 ns minimum
step, and a 100 ms `nanosleep` is 100.5 ms. Two named limits: the sub-tick wake's own latency
(a 1 ms sleep measures 1.0-3.2 ms, unchanged by this round - the LAPIC one-shot's jitter,
pinned by `t-sleep-subtick`), and the second machine, whose clock is the generic timer's
`mrs` and was not touched.

**Pin.** `cargo xtask test --arch x86_64`: `PASS 389 programs, 6 lanes, kunit 528/0` in 61 s
(`build/gate-cargo-latency2.log`); `cargo xtask clippy` within the ratchet; both kernel
targets build; both fmt workspaces clean. The sweep's first run hit a lane's 90 s quiet bound
in `blk-drain.a_flush_beside_a_read_keeps_the_ring_clean` and the rerun was green - the
lane-level observation §17 records, not a reading of this change.

### 10.17 A sub-tick wait was handed to the tick by a boundary the clock only guessed — **DONE** (2026-12-16)

**Why it mattered**: a 1 ms `nanosleep` came back in 1.0-3.2 ms, and the suite could not see
it - `t-sleep-subtick` asks that a 1 ms wait *can* end before a tick (each half's **minimum**),
which it could. The cost was the median: every such wait was late by up to a whole period, on
a machine whose one-shot was perfectly able to serve it.

**Two candidates, and the reading that told them apart.**
`docs/notes/probes/probe_sleep_overshoot.rs` sweeps the request and bins the overshoot in
200 us buckets; 100 calls per duration, four-core KVM, before the fix:

| request | min | avg | max | where the samples landed |
|---|---|---|---|---|
| 1.0 ms | 1028 us | 1632 us | 3954 us | 77 % at +0, 15 % at +2.6 ms |
| 2.0 ms | 2038 us | 3762 us | 4613 us | 12 % at +0, 86 % at +1.6..2.0 ms |
| 3.0 ms | 3045 us | 3935 us | 4897 us | 8 % at +0, 88 % at +0.6..1.0 ms |
| 8.0 ms | 8046 us | 8234 us | 10537 us | 94 % at +0, 6 % at +2.4 ms |

The **min** column answers the first candidate: every request came back 21-50 us late, which
is the one-shot's ns-to-counts conversion plus the wake path - and *better* than the host
Linux's own 50-60 us of timer slack measured with the same shape (750 us -> 805 us, 1.5 ms ->
1.556 ms). The conversion is not the problem. The **buckets** answer the second: the late
cluster sits one period after the deadline, which is the tick.

**The cause.** `Table::arm_next_wake` asks whether the earliest deadline is before "the next
tick" and arms the one-shot only if it is, and it computed that boundary as
`now / ns_per_tick + 1` - the next multiple of the period *in the clock's own timeline*. The
tick's phase is not the clock's zero: `OFFSET_NS` pins the HPET clock to the tick counter at
the hand-over, which happened mid-period, so the modelled boundary sits a fixed offset from
the real one for the whole boot. A wait whose deadline falls inside that gap was handed to
the PIT, which had never been armed for it, and came back up to a period late - on this
machine that is most requests, not a rare phase (86 of 100 at 2 ms).

**The fix.** The clock already publishes the counter's reading at each tick (§10.16's anchor,
`hpet::sample_at_tick`), so the port answers the boundary itself: `hal::Clock::next_tick_ns()`
is the anchor plus one period (`arch::x86_64::timer::next_tick_ns`), and `(ticks + 1) *
period` on a machine without the HPET, whose clock *is* the tick counter and whose arithmetic
is therefore exact. A port that cannot name the boundary answers `None` and `arm_next_wake`
keeps the division as its fallback - which is why the second machine, whose sub-tick wake is
the EL1 virtual timer and whose boundary was already exact, is untouched.

**After**, same probe and machine:

| request | min | avg | max | where the samples landed |
|---|---|---|---|---|
| 1.0 ms | 1037 us | 1068 us | 2031 us | 98 % at +0 |
| 2.0 ms | 2021 us | 2066 us | 3109 us | 99 % at +0 |
| 3.0 ms | 3036 us | 3073 us | 4140 us | 99 % at +0 |
| 8.0 ms | 8050 us | 8109 us | 8191 us | 100 % at +0 |

**Named, not fixed**: `nanosleep` still truncates the request to whole milliseconds
(`abi::nanosleep_ms`, with its own host test pinning `1 s + 1 999 999 ns -> 1000 ms`), so a
1.5 ms sleep is 1.0 ms and a 750 us one is none at all - measured on the host, Linux sleeps
1.556 ms and 805 us for the same two. That is the duration, not the wake, it changes an ABI
decision and the pin that states it, and it is its own round.

**Pin.** `cargo xtask test --arch x86_64`: `PASS 389 programs, 6 lanes, kunit 528/0` in 60 s
(`build/gate-subtick2.log`); `cargo xtask clippy` within the ratchet; both kernel targets
build; both fmt workspaces clean. The first sweep of this round read 88 s against the
previous 61 s and the rerun 60 s - the host was carrying this round's own guests, not a
regression.

### 10.18 A cached page was planned as a fetch — **DONE** (2026-12-17)

**Why it mattered**: `cargo clean; cargo r` on a hello-world crate took 3.0-3.2 s in the
guest against 0.09 s on the host, and `strace -wc` put 96 % of that time in `futex` and
`poll` - which is `cargo` *waiting for `rustc`*, not doing anything. `rustc` alone:
1.38 s for the same file (host 0.05 s), and **0.28-0.31 s for `rustc --version`**, so the
cost was not the compile at all: it was what the program costs to start - its 310 MiB
`librustc_driver.so` faulted in page by page.

**What a page costs**, measured with `docs/notes/probes/probe_read_shape.rs` (four-core KVM
guest; the right column is the same binary on the host, and tmpfs is the same kernel with a
page source that has no device behind it):

| shape | guest, ext4 | guest, tmpfs | host |
|---|---|---|---|
| private mapping, 1 MiB, cold | 13.4 us/page | 2.1 us/page | 0.2 us/page |
| private mapping, 8 MiB | 18.6-20.0 us/page | - | - |
| private mapping, 64 MiB | 20.3 us/page | - | 0.2 us/page |
| 4 KiB `read()`, warm | **13.1 us** | 2.7 us | - |

The device was not the cost. `/proc/diskstats` moves **nothing** across a warm 4 KiB pass
(+0 sectors over 256 reads, and +2584 on the cold one), and a 64 KiB read of the same warm
file is 3.6 us/page - so the 4 KiB shape was paying something per *call*, not per byte.

**The cause.** `read_at` plans a demand run before it fetches: `contiguous_run` walks up to
sixteen extents (`bmap_lookup` per block) to find how far the device could move in one call,
and that walk ran **before** anything asked whether the block was already in the cache. For
a page-at-a-time reader - a private mapping's fault, a loader, `dd bs=4096` - the plan was
made on every page for a block the cache already held: sixteen extent lookups, about 8-10 us
of the 13. For a 64 KiB reader the same plan is amortised over sixteen pages, which is why
that shape looked fine.

**The fix.** `Mount::block_resident` asks the block cache, and a resident block is read as
one block (`want = 1`) with no plan; the demand run still fires for a block that has to come
in, so readahead is unchanged. One cache borrow replaces sixteen extent lookups.

**After**, same probes and machine:

| shape | before | after |
|---|---|---|
| 4 KiB `read()`, warm (p50) | 13.1 us | **5.1 us** |
| private mapping, 1 MiB, cold | 13.4 us/page | **9.9 us/page** |
| private mapping, 1 MiB, cache-warm | 13.4 us/page | **4.0 us/page** |
| `rustc --version` | 0.28-0.31 s | **0.26 s** |
| `rustc --emit=metadata` | 0.60-0.64 s | **0.56 s** |
| `rustc -C debuginfo=2` | 1.32-1.40 s | **1.26 s** |
| `cargo build`, hello world | 3.0-3.2 s | **2.3 s** |

**Named, not fixed.** (1) What is left of a cached read is 5.1 us against tmpfs's 2.7: the
inode record read-and-checksum plus the extent lookup plus the copy, which is the state of
the driver's per-call metadata work rather than this rule. (2) The cold path still takes one
4 KiB device request per page except where the demand run covers sixteen - the run is
per-fetch, so a mapping that faults a page at a time gets one run in sixteen. (3) Writing the
LAPIC timer's mode (two memory-mapped writes per one-shot arm) was implemented and measured
**neutral** - KVM answers LAPIC MMIO in the kernel, unlike the HPET that §10.16 caught - and
was reverted rather than landed unmeasured. (4) The gap to the host is still ~20x, and most of
what is left is the guest's memory rate (~2 GB/s against the host's 6.5) plus that per-call
metadata work.

**Pin.** A host test, `vfs::ext4::tests::a_resident_block_is_copied_not_planned`, counts
demand-run **plans** (a new `RUN_PLANS` counter beside `note_run_begin`) rather than a clock:
the file is written through the mount, so its first block is resident, and three whole-block
reads must add no plan; with the rule removed the same test fails. Gate
`build/gate-readplan2.log`: `cargo xtask test --arch x86_64` `PASS 389 programs, 6 lanes,
kunit 528/0` in 60 s, `cargo xtask clippy` within the ratchet, both kernel targets build,
both fmt workspaces clean (this round's first sweep read 94 s - the host was carrying this
round's own guest).


### 10.19 A compiler startup re-read the whole driver every time — **DONE** (2026-12-17)

**Why it mattered**: `strace -wc cargo r` on a hello-world crate put 55 % in `futex` (24
calls, 1.54 s) and 40 % in `poll` (20 calls, 1.11 s) against 2.8 s total. Neither syscall was
slow: a time-stamped trace of cargo's own thread showed the `poll`s were the two output pipes
of four `rustc` probe children (each 0.20 s, `wait4` immediately after) and the `futex` waits
were cargo's completion condition while the compiler ran (0.425 + 0.499 + 0.499 + 0.149 =
1.57 s; the two 0.499 s ones returned `ETIMEDOUT` at a deadline exactly 500 ms out, not a
lost wake). A two-thread probe (`build/x86_64-9p-share/diag2.c` shape) measured the
primitives themselves: futex wake-to-waiter p50 15 us (p99 19), pipe-`poll` wake p50 17 us
(p99 59), `getpid` 0.72 us, an unmatched `FUTEX_WAKE` 0.67 us - 15-60 us wake into a blocked
waiter, not milliseconds. The time `strace -wc` puts in those two rows is time cargo spends
*blocked waiting*, so the cost is in what it waits for.

**What was actually slow**: `rustc --version` took 0.21 s on every invocation, and
`/proc/diskstats` showed each one read **73 080 sectors (37.4 MB)** from `vda2` - the hot part
of the 296 MiB `librustc_driver.so` the dynamic loader maps and relocates. A clean `cargo r`
on the same boot read **362-382 MB** from the device across cargo and its five rustc children
and took 2.84 s. The ext4 block cache was 512 sets x 4 ways x 4 KiB = 8 MiB, sized for the
directory scan that motivated the original 512, so a 39 MiB driver and a 45 MiB cargo binary
evicted each other on every pass: the cache was smaller than one process's working set.

**The fix**: `CACHE_SETS` 512 -> **16384**, with the same four ways and lazy slot buffers:
65536 slots, 256 MiB at most, allocated block by block as they are read (the table's empty
metadata is about 5 MiB). The capacity now covers the measured toolchain working set
(39 MiB driver + 45 MiB cargo) instead of only a directory listing. The two alias tests now
size their counting device from `CACHE_SETS` rather than a fixed 8192 blocks.

**After**, same four-core KVM guest and same commands:

| shape | 8 MiB cache | 256 MiB cache |
|---|---|---|
| `rustc --version`, cold | 0.21 s, 37.4 MB read | 0.21 s, 37.4 MB read |
| `rustc --version`, cached | 0.21 s, 37.6 MB read | **0.05 s, 0 sectors** (128 MiB run) |
| `cargo clean; cargo r` (first, cold cargo) | 2.84 s, 362 MB read | **1.66 s, 92 MB read** |
| `cargo clean; cargo r` (same boot, next) | 2.85 s, 382 MB read | **1.28 s, 12 MB read** |

(`cargo r`'s user time stayed 1.0-1.1 s; the whole saving is device reads removed from the
startup path. The 128 MiB point - `CACHE_SETS` 8192 - already held the 39 MiB driver: second
`rustc --version` 0.05 s and no device reads, `cargo r` 1.57 s; 256 MiB is what also keeps
cargo's 45 MiB across the probes.)

**Pin**: a host test, `vfs::ext4::cache::tests::a_compiler_sized_working_set_is_not_reread`,
demands a 10240-block (40 MiB) working set twice through the counting device and requires the
second pass to add no reads; with `CACHE_SETS` put back to 512 it fails (the old cache
re-reads ~three quarters of the set in the assertion). The two aliasing tests were widened to
`4 * CACHE_SETS` / `5 * CACHE_SETS` blocks so they remain meaningful at the new index range.

**Named**: this is still a fixed-capacity block cache serving as the page cache, not a
reclaimable page cache - a working set larger than 256 MiB, or a long desktop session that
fills it, evicts by LRU as before; and the first, cold pass over a toolchain still reads from
the device once. Gate `build/gate-cache256.log`: host unit
tests 1795/0, `cargo xtask test --arch x86_64` `PASS 389 programs, 6 lanes, kunit 528/0` in
98 s (the host was carrying this round's own guests), `cargo xtask clippy` within the
ratchet, both kernel targets build, both fmt workspaces clean.
