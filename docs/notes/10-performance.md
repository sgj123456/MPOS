# §10 Phase 10: Performance

Part of the split `docs/notes/` evidence library — routing for every `§N.M` pointer is in
[index.md](index.md). Section numbers are unchanged from the original `NOTES.md`.

## Phase 10: Performance

One number framed this phase: `ping 127.0.0.1` measured 20 ms on the 100 Hz
build (7.5 ms at the current 250 Hz) against the host's 0.03 ms. The cause
was architectural rather than slow code - every blocking network wait slept a
whole clock tick per round, arrived frames were discovered only by tick-rate
polling because the virtio-net adapter was never interrupted, and an AF_INET
socket had no wakeup source at all (pipes and AF_UNIX already did). Each
subsystem below names the same shape of fix: make the event end the wait.

### 10.1 Network Latency — **DONE**

- Blocking socket calls (`recv`/`send`/`connect`, TCP/UDP/raw) park on their
  own readiness through `block_until_deadline` instead of sleeping a tick per
  round; signals still end them as `EINTR`. Sockets register with the stack
  through `poll_subscribe`, and every poll wakes the registered list.
- `poll(2)`/`select(2)` park the same way, with the tick kept as the bound
  for descriptors that have no waker behind them (uevent, signalfd,
  eventfd). An unclocked `epoll_wait` over a network socket - which
  previously would sleep forever, having no wakeup source - now ends with
  the event (`t-epoll-socket`).
- The virtio-net adapter is armed for MSI-X: the vector table entry is
  programmed by hand and every queue bound to vector 0 through the common
  configuration, whose BAR is 64-bit and sits above 4 GiB (reading only the
  low dword maps ordinary RAM, and register "writes" round-trip through it
  while the device hears nothing). The handler polls, wakes the waiters,
  EOIs the local APIC, and preempts so the woken task runs immediately
  rather than at the next tick. The tick-rate polls all remain, so a machine
  where the interrupt cannot be armed runs exactly as it did.
- `sendto`/UDP/TCP emit immediately after queueing rather than at the next
  poll; smoltcp's clock reads the TSC instead of the tick counter; `xtask`
  builds release by default (the loader gained the `wcslen` its release
  codegen calls for).
- Measured by `t-netlat` (20 ICMP echo rounds through slirp): 7.5 ms → 0.3 ms
  average, 74 µs floor - the remainder is slirp's own path through the host. The
  instrument's peer is the slirp gateway (`10.0.2.2`) since 2026-10-28: this
  host's libslirp answers the gateway (260 µs first round, 85-97 µs after) and
  returns nothing for `127.0.0.1`, which the probe now says in two seconds
  instead of sitting on the lane's budget (`docs/notes/` §4.5).

### 10.2 Context-Switch and Fork Cost — **PARTIAL** (three of four landed, measured)

**Why**: every task switch saved and restored 512 B of FPU state
(`fxsave`/`fxrstor` unconditionally), rewrote CR3 with a full TLB flush, and
`fork` walked the entire address space to mark pages COW with a flush after
every page. A busybox fork+exec paid all three.

| Change | Where | State |
|---|---|---|
| Save FPU state lazily: `CR0.TS` on the task entered, its `#NM` restores it | `arch/x86_64/context.rs`, `idt.rs`, `sched/runtime.rs` | **done** |
| One TLB flush per fork instead of per-page `protect` calls | `sched/runtime.rs`, `arch/x86_64/paging.rs` | **done** |
| Kernel stacks smaller than the fixed 64 KiB per task | `sched/runtime.rs` | **done** |
| Enable PCID (`CR4.PCIDE`), keep per-process TLB entries across switches | `arch/x86_64/paging.rs` | **not done** — the argument is below |

**The lazy FPU.** `mpos_context_switch` no longer touches the 512 bytes of
`FpuState` at the head of each `Context`; it sets `CR0.TS` on the task it
enters, and that task's first floating-point instruction traps into the `#NM`
handler, which clears the bit and loads the image. The saving half stays eager
and moved into Rust (`Table::hand_over_fpu`), because that is the last moment
at which the outgoing task's registers are uncontroversially its own. A task's
`fpu_live` flag says whether the hardware holds its state, so the FPU is written
out only when it was actually used: a program that never executes a vector
instruction - which is most of this image, and all of a shell's `fork`+`exec` -
pays one `mov cr0` per switch and nothing else. `fork`/`clone` read the
creator's image through `Table::inherit_fpu` (registers when live, its saved
block when not) and `execve` claims the registers before `fninit`, because a
task that never used the FPU is running with `TS` set. The property the whole
scheme rests on - that the register file belongs to a task and not to the CPU -
was already pinned by `t-fpu-across-switch`, which stores two distinguishable
bit patterns to `xmm7` across a `sched_yield`; it passes unchanged, and it
exercises the deferred restore on both sides.

**The fork flush.** `parent_space.protect(..) + set_cow_bit(..)` per page became
`set_cow_bit_quietly(..)` per page and one `flush_if_active()` after the loop.
What that removes is 16384 CR3 writes for a parent with 8192 pages, and the
per-page `update_flags` round trip that re-derived the PTE's flags from the
walk's own report - the quiet form sets the COW bit and clears `WRITE` in one
write and leaves the rest of the entry alone, which also stops the fork from
dropping `ACCESSED`/`DIRTY` on the parent's pages.

**What the machine says.** `t-forkcost` (new, and in the suite) runs the *same*
fork/exit/wait loop twice: once with a 32 MiB arena mapped in the parent, and
once after `munmap` has given it back. The second parent has a few pages of
address space instead of 8192, so anything that scales with the mapping shrinks
by three orders of magnitude.

| 220 cycles, 200 timed | `fork` | `wait4` |
|---|---|---|
| 32 MiB parent, per-page flush (the old shape) | 349.0 µs | 7650.8 µs |
| 32 MiB parent, one flush (this change) | 350.9 µs | 7648.9 µs |
| no arena at all, one flush | **17.0 µs** | 7982.8 µs |

Three things fall out of that, and the first two are corrections to what this
section said before the measurement existed.

**The fork flush change is not measurable, and the reason is not subtle.** Sixteen
thousand CR3 writes moved the fork by 0.5% - inside the noise - because a CR3
write is not a TLB flush on this machine: QEMU runs with `-accel kvm`, the
guest's translations are tagged (`VPID`), and loading a CR3 is a tag switch
rather than an invalidation. The change is kept because it is strictly less work
and the smaller of the two shapes, but nobody should read a speedup into it.

**The cost of a `fork` is the mapping; the `wait4` after it was the clock.**
Taking the arena away cuts the fork from 351 µs to 17 µs - twenty-one times -
and used to leave the `wait4` where it was, at *eight milliseconds either way*.
An earlier draft read the second row as the child's exit and its 8192 frame
references coming home (`release_user_frames`), and the third row refuted it: a
parent reaping a child that owned nothing paid exactly the same 8 ms.

**What that 8 ms was, and why it mattered more than anything in this section.**
One tick of this build's 250 Hz clock, on *every* blocking wait, and the cause
was the boot task. `park()` - where the boot task spends the machine's life -
halted the core with `wait_for_interrupt` instead of blocking in the scheduler,
which left a permanently *runnable* task at NORMAL priority: the picker handed
it the CPU, `hlt` stopped the core while holding it, and a task that has halted
can only be taken off it by an interrupt - of which the one that reliably
arrives is the clock. Anything woken while the idle task was in that state (or
behind it in the ready queue) waited for the next tick. A probe in the scheduler
recording the wake-to-resume latency in whole ticks is what named it: 604 of 640
wakes took *exactly one* tick, never two, while the scheduler itself never went
idle, so the task was ready and the picker was choosing somebody else first.
Parking the boot task in the scheduler puts the idle halt back in the
scheduler's own loop, which is where the virtio-net handler's comment already
assumed it was - "in the scheduler's own context ... the scheduler's next turn
picks the woken task on its own". That is the whole fix: one call site.

| `t-forkcost`, 200 cycles | before | after |
|---|---|---|
| `wait4`, 32 MiB parent | 7 648 682 ns | 1 760 ns - 100 µs |
| `wait4`, no arena | 7 980 378 ns | 13 046 ns - 100 µs |
| `fork`, 32 MiB parent | 351 052 ns | 223 983 - 298 868 ns |

The `fork` row is the control and it is the mapping: it did not move. The `wait4`
rows are now the child's own exit and a picker turn instead of a clock tick, and
the *range* is the honest shape of that figure rather than noise in it: a parent
that reaches `wait4` after its child has already exited does not block at all and
reads ~2 µs, one that gets there first blocks and reads ~100 µs on a loaded
machine - and one of them can print *below* the clock's resolution, where a
negative figure is the TSC fraction's noise floor and not a negative time. What
matters for both is the same: they are tens of microseconds against a tick of
4 ms, which is what `t-forkcost` now *asserts* (§10.7). §10.4 carries the same
fix's effect where it was largest.

**Why PCID is not done, and it is a decision rather than an oversight.** Three
things have to be true before `CR4.PCIDE` pays for itself, and only the first is
straightforward. (1) Each address space needs a stable PCID and a way to
invalidate a *recycled* one - manageable, with 4096 of them and 64 task slots.
(2) The kernel half must be mapped `GLOBAL`, or every process carries its own
copy of the kernel's translations in the TLB: the `G` bit is only honoured on
the entry that maps a page, so making the kernel half global means setting it on
the bootloader's huge-page leaves, and `page_flags` deliberately leaves it off
today for exactly this reason. Without it, a PCID switch trades one flush for a
per-address-space replication of the kernel's working set. (3) Every existing
CR3 write has to be re-audited for *which* PCIDs it must invalidate: with
`PCIDE` on, `activate(root)` invalidates the PCID written and leaves the others
alone, so `map_mmio` and the kernel-half table walks - which is where a write
adds a mapping every address space must see - would leave stale entries in every
*other* PCID, which is a wrong translation rather than a slow one. On top of
that, the workload here is `fork`+`exec`, and every `exec` builds a fresh
`AddressSpace` with a fresh PCID, so the reuse PCID is paid for is rare by
construction: the win would be the parent's entries surviving a child's
lifetime, which the table above suggests is not where the time goes anyway.
Recorded rather than attempted, so the next person starts from the audit list
rather than from the idea.

### 10.3 Syscall Path — **PARTIAL** (the cheap half landed)

**Why**: every scheduler turn and every clock tick scanned all 64 task slots
for an armed interval timer whether any process had armed one, and every
user-buffer operation walked four page-table levels per page.

| Change | Where | State |
|---|---|---|
| A global "any itimer armed" flag; `check_itimers` skips the scan when clear | `sched/runtime.rs` | **done** |
| Validate user buffers with the copy itself (fault handler catches `EFAULT`) | `arch/x86_64/paging.rs`, `syscall/mod.rs` | **not done** — the argument is below |

**The itimer flag.** `ITIMER_ARMED` is set by `itimer_swap` - which is the only
place a timer is ever armed, because no task inherits one and `exec` clears them
- and recomputed *by the scan itself* when it runs. That ordering is the point:
a task that exits while armed disarms a timer without going through
`itimer_swap`, so a flag that was only ever "set on arm" would stay set for the
rest of the boot and quietly restore the full scan. Recomputing costs one extra
scan after the last timer goes away and makes the flag wrong only in the
direction of running the scan - never in the direction of skipping a timer that
is due. Only `ITIMER_REAL` is tracked, because it is the only one that is a
wall-clock deadline the scheduler has to honour.

**Why the fault-driven copy is not here.** The plan's premise does not survive
reading the code. There is no pre-walk separate from the copy: `read_user` and
`write_user` translate one page at a time *as they copy*, through the direct
map, and a read is therefore one walk per page, not two. Only the write
direction walks twice, and the second walk is the copy-on-write probe
(`is_cow_page` before `translate`) - which is a handful of loads against the
page-table entries the walk just touched, next to a `memcpy` of the same page.
Deferring all of it to the CPU's own address translation would mean the kernel
dereferencing a user pointer, and then a `#PF` taken in **ring 0** on a bad
pointer has to become `EFAULT` rather than a panic: that needs an
exception-table/fixup mechanism (identify the faulting RIP as inside the copy
routine, redirect the trap frame to a landing pad, resume), and getting the RIP
range check wrong turns a real kernel bug into a silent `EFAULT`. The safe shape
is kept: the kernel never dereferences a user pointer, so a bad one cannot fault
at all. What is left as a possible future is the one-walk dedup of the write
path, which is a strict reduction in work with no measurable claim attached.

### 10.4 Pipes and Per-Frame Allocations — **DONE** (all three landed; the rate pair awaits two gate runs)

**Why**: pipe reads and writes moved bytes one at a time through a `VecDeque`
(`pop_front`/`extend(iter().copied())`), and the network path allocates and
frees a fresh `Vec` per frame in each direction.

| Change | Where | State |
|---|---|---|
| A ring buffer with slice copies for pipe data | `vfs/pipe.rs` | **done** |
| The raw receive temporary sized from the actual datagram, or on the stack | `net/socket.rs` | **done** |
| A pool of frame buffers behind the smoltcp device seam | `net/pool.rs` | **done** |

**The pipe.** `PipeState::data` is now a [`Ring`] over a `Vec` whose live bytes
are `bytes[start..]`: storage taken lazily, reclaimed when the reader catches the
writer, and the dead prefix dropped with one `drain` on the pass where the
arrival would otherwise pass `CAPACITY`. A read is one slice copy and a write is
one `extend_from_slice`, where the old shape was 8192 deque operations for a
`PIPE_BUF` round trip. `t-pipecost` (new, and in the suite) measures it in two
phases, because the two turn out to answer different questions:

| 16 MiB through one pipe | before | after |
|---|---|---|
| one process, 4096-byte units (data path only) | 61.7 ms - 259 MiB/s | 6.1 ms - **2611 MiB/s** |
| two processes, 64 KiB chunks (a pipeline) | 2047.5 ms - 7 MiB/s | 2047.4 ms - 7 MiB/s |

The first row is the change: ten times the throughput, which is what two slice
copies per 4096 bytes instead of 8192 deque operations buys.

**The second row was the finding, and it was bigger than the change.** A
two-process transfer did not move at all when the ring landed - 2047.5 ms to
2047.4 ms - and the arithmetic said why: 2047 ms over 256 chunks is **8.0 ms per
64 KiB chunk**. The reading taken at the time was "two ticks per handover", and
the count was right while the unit was wrong: a chunk is not one handover but
*two blocking waits* - the writer waiting for room in a full pipe, the reader
waiting for data in an empty one - so the figure was **one tick per wait**, and
one tick was the cost of *any* wake on this machine (§10.2). The bytes were
never the cost. `t-pipecost` is the instrument, and it was deliberately in the
suite so the fix had a number waiting for it:

| 16 MiB through one pipe | before | after |
|---|---|---|
| one process, 4096-byte units (data path only) | 6.5 ms - 2 478 MiB/s | 1.6 ms - **10 206 MiB/s** |
| two processes, 64 KiB chunks (a pipeline) | 2047.3 ms - 7 MiB/s | 1.6 ms - **10 168 MiB/s** |

The second row is the whole point of the pair: the same 16 MiB, through the same
pipe, now crosses 256 task boundaries at *the same speed as the copy that
crosses none*. Nothing about the pipe changed for this - the fix is the boot
task's park (§10.2) - and it is the clearest statement of what a wake used to
cost, because the pipeline was previously 1 300 times slower than the data path
it was built out of.

**The raw receive.** `raw_recv` filled a fresh `alloc::vec![0u8; 1500]` and then
copied it into the caller's buffer. It now receives straight into `out`: no
allocation, no second pass over a full MTU, and the "packet larger than the
caller's buffer" case is `recv_slice`'s own `Truncated` - the same `EMSGSIZE`,
detected before anything has been allocated for it. Behaviourally identical for
every packet the MTU admits, which is all the old 1500-byte temporary could
hold either.

**The frame pool: three allocations, one of them out of reach.** The three the
plan names for the network path are the TX build, the RX copy and the raw
temporary; the raw one went first (above), and the seam's two remain - now
served from a pool rather than freed (§10.4's last item, landed with the
instrument that preceded it). One known cost stays deliberately: virtio-drivers'
inner `TxBuffer` allocates per send *below* `NetDevice::transmit`, across a crate
whose `Transport` trait is not object-safe (AGENTS.md §5's trap), so it is out of
this change's scope and the before/after figure is attributed to the seam's two
Vecs only - nothing here claims more.

**The instrument landed first, as demanded.** `net/pool.rs` counts every frame
at exactly the two seam points the pool reuses - one relaxed add when a
frame enters `NicDevice::receive`, one when `FrameTx::consume` builds an
outgoing frame (Linux's `tx_packets` counts frames handed to the driver, so a
refused send still counts) - and the door is Linux's own `/proc/net/dev`, which
this kernel did not have until now despite what `docs/uapi/03` claimed. The
file carries Linux's exact column widths (measured off a live `lo:` row, pinned
by procfs's host render test), an honest zeroed `lo` row - loopback runs on
smoltcp's internal device and never crosses this seam, so zeros are the truth
rather than invented numbers - and one named divergence appended past the last
standard column: `mtu <n> pool=<hits>:<misses>`. `t-netstats` (default group,
both machines) sends a 256-datagram UDP burst to slirp's gateway and asserts
the deltas exactly - `tx_packets` +256, `tx_bytes` +256·(1400+42, the whole
Ethernet frame: measured against a diagnostic frame, 62 bytes for a 20-byte
datagram) - because one
datagram within the MTU is one frame through this seam; the datagrams-per-second
figure is printed for §10.4's before/after ledger and follows `t-pipecost`'s
"reported, not asserted" rule. The harness refuses a sweep that staged the
program but saw no `NETSTAT` line.

**The pool itself.** Sixteen slots per direction, each 2048 bytes - the width
the driver's own receive ring already pre-allocates, so a slot is one of the
buffers the machine proves it wants - filled once at `net::init` and bounded at
**64 KiB resident** worst case before the first allocation exists (§10's rule-4
discipline: no user steers count or width). A frame wider than a slot - an MTU
raised past 2034 by `ip link set ... mtu` - falls back to a fresh allocation and
is counted as a miss rather than growing the bound; an exhausted list does the
same, so a leak anywhere upstream degrades into "the pool earns less", never
into a wrong answer. `FrameTx::consume` puts back at the site of last use, right
after the driver has copied the frame out; the RX direction has exactly one
`Drop` guard, `PendingFrame`, and the guard travels *into* the token (`FrameRx`
holds it), so a frame's slot comes back from one place whichever way the frame's
life ends — the stack reading it in `consume`, or smoltcp taking the token pair
and dropping it unread. The pin is the
warm-up claim in `t-netstats`: a second identical burst must move `pool_hits` by
at least 256 - the counterfactual being `fits_pool`'s bound off by one, which
would make every full-MTU frame a silent miss and leave hits where they were. A
host test could not run that pin: `pool.rs` lives behind the machine-gated
`crate::net` (the trap at `net/socket.rs`'s tail note), so the policy is pinned
by the program that boots.

**The one bug the pool landed with, and why the machine went silent (measured).**The first draft's handover left the frame in `NicDevice::pending` and handed the
token a buffer it had emptied, so every `receive` after the first one returned a
token pair over an *empty* frame instead of polling the driver. smoltcp reads an
empty frame as "a packet was processed, try again" (`iface/interface/mod.rs`,
`socket_ingress`), and `Interface::poll` loops on exactly that answer - so `poll`
never returned, and it was running inside the stack's critical section, which on
this uniprocessor machine means the clock interrupt was off too. What the gate
saw: the sweep reached `t-epoll-socket`, printed its first four claims, and then
produced no further byte for fourteen minutes (QEMU alive, the serial file's
offset frozen, the guest's own idle loop never reached). Three changes came out
of it. The handover now *clears* the slot (`Option::take`), which is the part the
next `receive` depends on. The guard rides into the token as described above, so
both endings return the slot from one `Drop` and `FrameRx::consume` no longer
carries an explicit `put_rx` - fewer owners, not more. And a zero-length frame
from the driver now answers `None` ("nothing arrived") rather than a token, since
that is the same infinite loop entered from the other side; a fabricated empty
token pair is never a truthful answer. The claim that caught it is
`t-epoll-socket`'s: a parked `epoll_wait` woken by an ICMP reply, which cannot be
woken once the stack has stopped seeing frames.

**And the same program's burst failed for a second reason *and* a third, which took five probes to
separate.** The first was the shared-state leak above (the MTU), a real cross-test bug whose
fix stands. With the link at 1500 the burst's datagrams *still* never reached the seam, and the
remaining cause turned out to be a **property of the stack under test**, not a fault:
`smoltcp`'s `socket_meta.rs` carries `DISCOVERY_SILENT_TIME = 1000 ms` — a socket whose dispatch
failed because the neighbour was unknown is **skipped by the egress for a full second**, and the
probe it fired (one ARP request, which is exactly what the seam showed once per burst) is rate
limited with it. A burst that begins inside that second therefore sees every `sendto` refused
(`EAGAIN` since the split above, `EMSGSIZE` before it) while the socket's send buffer fills —
2000 refusals and four frames at the seam, which reads *exactly* like a stack that stopped.

What the probes eliminated, in order, each a temporary print at the seam and once again removed:

1. the MTU (the leak above — fixed, and the refusal persisted at 1500);
2. pacing (the same burst with 1 ms between *accepted* sends behaved identically — the pause was
   on the wrong side of the wedge);
3. the ARP exchange itself: the request is well formed (`sender=10.0.2.15 target=10.0.2.2`), the
   reply arrives (`opcode=2`, dst **our exact MAC** `52:54:00:12:34:56`, src `52:55:0a:00:02:02`,
   target `10.0.2.15`), and the frame is *consumed by smoltcp* (printed inside the token's
   `consume`);
4. the interface's state throughout: `ip_addrs=[10.0.2.15/24]`, `has_10.0.2.15=true`, `up=true`;
5. the socket the entry names: in the polled fabric (`home=Eth`), **bound** (`*:32768`, the
   implicit bind), and `can_send()` **true** — which is what finally closed the argument: with
   room and a fitting size, `PacketBuffer::enqueue`'s only remaining refusal is the split free
   window, i.e. the socket *holds* datagrams the egress is not taking, and the egress was not
   taking them because its own rate limit had not expired.

The fix is at the *test's* end, not the kernel's: `t-netstats` **primes the link** — one datagram
per turn until the *datagram's* own frame (not the 42-byte probe's) appears at the seam, bounded at
the silent time plus slack — and re-baselines the counters afterwards. The same measurement
corrected one of its claims: the seam counts the *whole* Ethernet frame, so the byte assertion is
`+42` (Ethernet 14 + IP 20 + UDP 8), not `+28` — read off a diagnostic frame that was 62 bytes for
a 20-byte datagram. `t-netlink` also puts the MTU back now, which is the rule the repo states for a
check that changes shared state. **What remains a named kernel gap** is the answer a caller gets
inside that second: `EAGAIN` where Linux's sender would queue the packet behind the ARP entry and
*succeed* (see `docs/uapi/` §5.2) — the honest refusal this kernel gives until the TX ring has a
completion event to wait on.

| 512 UDP datagrams through the eth0 seam | before (fresh `Vec` per frame) | after (pool serving slots) |
|---|---|---|
| datagrams/s, x86_64 TCG | `12138` over the whole run's window, `13204` over the first burst's | `12213` and `11768` over the whole run's window on two runs, `13515` over the first burst's |
| datagrams/s, aarch64 TCG | `20372` over the whole run's window, `22678` over the first burst's | `19807` and `19652` over the whole run's window on two runs, `22699` over the first burst's |
| `pool=` word | `0:1036` (x86_64) and `0:1100` (aarch64) — every frame a miss | **`1036:0`** (x86_64) and **`1098:0`** (aarch64) — every take of the run was a hit, the counts being the two bursts' 1024 plus each machine's priming and ARP frames |

**The rate pair is measured now, and it says no** — which the plan allowed for
("the numbers are allowed to say 'no'"). The *before* column is one `cargo xtask
test` run per machine with the pool reverted to the pre-pool seam (a fresh `Vec`
per frame, the patch reverted after the run); the *after* column is two green
runs of the same command: the same machine reports `12213` and `11768` for
identical code, a **3.9 %** spread, and the other `19807`/`19652`, 0.8 %. The
before figures sit *inside* the after column's own spread — on aarch64 the before
figure is even the higher of the two. So the pool buys **no** throughput at this
burst size: 512 frames' worth of 2 KiB allocations is a few hundred microseconds
against a burst whose rate is set by smoltcp and the virtio ring, and the
instrument cannot resolve a difference that small against its own jitter.

What the other two columns do establish, and what the change is actually worth:
the steady path **never allocates** (1036 takes, 1036 hits, no miss on x86_64),
and the allocation it replaces is bounded at **64 KiB resident** before the first
frame exists rather than whatever a burst of a user's datagrams would ask for
(§10's rule-4 discipline). The counterfactual comes free with the before run: with
the pool reverted, `t-netstats`' warm-up claim — "a warmed pool serves a
full-MTU frame from a slot" — **fails** (`pool=0:1036`, the first burst's hits
unchanged), which is the pin doing its job; the rate keeps being printed either
way, so the failing run still yields its number. Both figures come from operator
runs of the same command (`cargo xtask test`, whose report prints the
`self-test (netstat)` line this table quotes).

**And the send buffer's *blocking* half, measured whole on the host before it was built**
(§5.1 item 27). The gap was named in this section's own entry — a blocking UDP send answered
`EAGAIN` where Linux waits — and the reason it gave was that there is no event to wait on, because
the driver takes no interrupt for a TX completion. That reasoning is wrong about the *shape* of the
wakeup source rather than its existence: the stack's wake list is woken by **every** poll (the
background service task each tick, `irq_service` on a device interrupt), and a poll is exactly the
event that drains a socket's send buffer. The state was measured on a current host
(`.workbuddy/probe-udpblock*.c`, Linux 7.2.9) in the one shape that fills the buffer without root —
an **on-link neighbour that never answers ARP**, whose queue holds the first datagram and whose skb
keeps its `sk_wmem_alloc` charge, so the buffer fills behind it exactly as it would behind a slow
device, and the neighbour gives up about three seconds later:

| the host's answer, `SO_SNDBUF` at its floor (2048 asked, 4608 reported) | measured |
|---|---|
| 1400-byte datagrams accepted before the buffer is full | **3** (the fourth's truesize overruns the soft limit) |
| the fourth *blocking* send | parked **3072-3098 ms**, then **returned the datagram** |
| the *non-blocking* send at the same point | `EAGAIN`, latency 0.001-0.004 ms |
| a signal inside the park, handler with no `SA_RESTART` | `-1/EINTR` at **exactly the alarm's 300.0 ms** |
| the same, handler with `SA_RESTART` | the send **restarted** and completed at the neighbour's timeout |
| a datagram wider than the whole buffer | `EMSGSIZE` at **65508**, accepted at **65507** — the maximum UDP datagram, not `SO_SNDBUF` |
| a datagram wider than `SO_SNDBUF` but under the maximum | **taken** (5600 bytes into a 4608-byte buffer) — the soft limit is a limit a single datagram may exceed |

The signal measurement carries its own instrument lesson, which is why the pipe control exists: the
first probe used glibc's `signal()`, which defaults to `SA_RESTART`, so its "no restart" arm was
silently *restarting* and both arms returned success after the full park. A control — a blocking
write to a full pipe, whose interruptibility is textbook — answered `EINTR` at exactly 300.0 ms with
the same setup, which proved the delivery was sound and the UDP park really was restarting. The
corrected probe then measured `EINTR` at 300.0 ms for the UDP send too. **A wait that cannot be
interrupted is a wait that cannot be measured.**

The guest's pin is `t-udpblock`, and its numbers are the same shape on a smaller buffer: **2**
datagrams of 1400 bytes fit (the payload ring is 4 KiB), the non-blocking send is `EAGAIN` at
0.004 ms, the blocking send parks and is answered `EINTR` by a 100 ms alarm at **98.3 ms**, the same
send under `SA_RESTART` waits the bound out and answers `EAGAIN` at **3096.2 ms**, and a fresh socket
still sends afterwards. The bound is `DRAIN_WAIT_MS` (three seconds, the window Linux's own neighbour
resolution takes): past it the answer is `EAGAIN`, because smoltcp *keeps* a datagram its egress could
not dispatch — an unknown neighbour's silent second, a datagram the MTU cannot carry, a link taken
down — where Linux's device drops the frame and releases the charge. That is the one divergence the
pin encodes, and it is the direction that makes the park safe: its worst case is the behaviour this
pass replaced.

**The counterfactual** is the condition, not the park: `udp_room_for`'s payload-window half removed
leaves the metadata-only predicate that spun at 97% CPU on the host, and the guest pin's blocking
claim then answers `EAGAIN` at once instead of parking — which is the old behaviour, and is what the
`wait lasted the alarm's delay` claim catches.

### 10.5 Filesystem and Block Read Path — **PARTIAL** (the verifiable one landed; the disk-backed instrument now stands too)

**Why**: ext4's cache was a 512-slot direct-mapped array that thrashes on large
working sets, path resolution reads a directory block per component on a miss,
and each 4 KiB write leaves for the device as eight 512-byte synchronous
requests. Write-through stays: crash visibility is a deliberate semantic, and
only the read side is being tuned.

| Change | Where | State |
|---|---|---|
| Set-associative cache with victim selection | `vfs/ext4/cache.rs` | **done** |
| A **demand run** past the block being asked for, in one device call | `vfs/ext4/cache.rs`, `crates/blk`, `drivers/ahci.rs` | **done, measured** (below) |
| virtio-blk's half of the same: a wide `max_transfer` behind a reachability test that proves it | `drivers/virtio/{blk,mmio}.rs`, `crates/blk` | **done, measured** (below; the first machine's own figure is named) |
| virtio-blk **interrupt-driven completions** — the mask a device call holds | `drivers/kunit.rs` | **measured, re-scoped** (below): the cost is the device's latency, µs–ms per call here, and only one of the two machines' clocks can see it |
| virtio-blk **multi-request pipelining** | — | **dropped** (below): one call is already one transfer (`e228275`) and nothing above asks for two in flight |
| A SATA probe that ends in an answer instead of a budget | `drivers/ahci.rs`, `crates/ahci` | **done, measured** |

**The probe's cost, before and after.** Not a throughput change but the same
ledger, because it is a device wait that the boot pays: on a `q35` machine whose
built-in SATA controller has no disk on it, the gap between `virtio-blk: vda, ...`
and `blk: no data partition ...` in the boot log was **28.412 s** and is now
**0.001 s**, measured on the same image copy with a timestamped serial log
(`-machine q35,sata=off` gives the same 2 ms, which is what named the probe as the
cost). The healthy path is unchanged and still measured - a command on a port
that really has a device retires at try 0-2 - and `t-ahci` is the pin that says
so. `docs/notes/` §7.3 holds the register dump, why a count of MMIO reads is still
the shape rather than a tick deadline, and the two gaps that were left open there
and are now closed.

**The cache.** Four-way set-associative, least-recently-used within a set, over
fast-lazily-allocated slots - and the set count kept at the 512 that the original
`ls` measurement justified, so the change is *only* about collision and not about
size. A block's set is `block % CACHE_SETS`; an empty way takes it first, and
otherwise the way whose block was asked for longest ago, dated on every access
including hits (dating only misses would make the policy "first loaded" rather
than "least recently used"). Slots no longer allocate their 4 KiB buffer at mount
- a slot takes its buffer the first time it holds a block - which is what makes
`CACHE_SLOTS` 2048 total slots (8 MiB, if a filesystem ever touches all of them)
affordable, and which also removes a fixed 2 MiB per mount that used to be paid
whether or not anything was read.

The instrument is a host unit test, not a clock, because a cache's quality is a
*count*: a mock `BlockDev` that counts reads per block and answers with a pattern
derived from the block number, so a slot handed back for the wrong block fails as
content rather than as slowness. The numbers are the same on every machine and
under TCG or KVM, which is why they are worth writing down:

| Trace | direct-mapped (before) | 4-way LRU (after) |
|---|---|---|
| four blocks a set-count apart, accessed round-robin, 4096 accesses | **4096 reads** (0% hits) | **4 reads** |
| a 2048-block sequential scan | 2048 reads | 2048 reads |
| one hot block read between 2048 scan blocks | <=5 reads of it | <=5 reads of it |

The first row is why the ways are there: a working set of four blocks that share
a set - four groups' inode tables, say - made a direct-mapped cache *not a
cache*, with every access evicting what the next one wanted. The second and third
rows are the traces that must not regress, and the second is also the honest
limit of this change: a sequential scan has no reuse in it, so no cache can help
it, and the two runs read the same 2048 blocks either way. 63 ext4 host tests
cover the driver through the new cache, including a byte-for-byte read of a large
file and a mount of an image the host's `mke2fs` made.

**Why the other two are not done, and it is one reason between them.** They
cannot be measured *well*, and they are each other's prerequisite. `BlockDev::read_at`
is capped at one 4 KiB page per call by its own contract - "drivers bounce through
a single page-sized, physically contiguous buffer" - so readahead cannot ask the
device for fewer, larger reads; it can only issue the same reads earlier, and
this kernel's block driver is synchronous and polled, so "earlier" overlaps
nothing. Readahead becomes worth having exactly when item 3 gives the device
asynchronous completions it can be pipelined behind, and until then it is a
prefetch into a cache that the reader is about to miss anyway.

The measurement gap was the real prerequisite, and it is worth stating plainly:
the test machine used to boot the conformance suite *without a filesystem on its
disk*, so no `t-*` program exercised the ext4 read path at all - the numbers
above existed only because the cache policy was pure enough to drive from a host
test. Either item would have been landed blind. **That gap closed with the entry
below**; what remains true is the ordering argument above — readahead's best
number still needs pipelining to overlap behind.

**The prerequisite landed (2026-10-11): the disk-backed instrument, in three parts.**

* **A filesystem on the test disk.** `xtask/src/disk.rs::build_ext4_image` lays
  one 84 MiB ext4 volume by hand (`mkfs.ext4 -d`, journal and metadata checksums
  off — the shapes this kernel's driver reads) carrying three files:
  `pattern.bin`, 64 MiB of `(block + byte) % 251`; `cached.bin`, 4 MiB of the same
  generator; and `hello.txt`. **Two generated sizes, because the instrument asks
  two questions**: 64 MiB is eight times the cache's 2048 slots, so a sequential
  scan of it must miss every block; 4 MiB is *half* the cache, so it fits, and a
  second pass over it must cost no device reads at all. The first draft asked the
  second question of the first file, where the answer is arithmetically forced to
  be "no" — the gate measured it (`cold=16387 warm=16384`, i.e. a warm pass that
  re-read every block because it could not be held), and `cached.bin` is that
  measurement's fix. The fixture's identity moved with it: `existing_or_build` now
  keys on the file's **size** rather than on its existence (the rule
  `ensure_sata_image` already used), so a tree holding the older two-file image
  rebuilds rather than answering a `t-diskbench` that expects a file inside it.
  The SATA backing file grew with the fixture —
  `SATA_TEST_BYTES` is now 96 MiB, sparse on the host so an untouched sweep pays
  nothing for it —   because a copy longer than the device's capacity is refused
  sector by sector (`ahci`'s `check_span`), which would read as a broken driver.
  Two pins moved with that number rather than being left to rot: `t-ahci`'s
  capacity claims, which now name 96 MiB (`98304` in `/proc/partitions`' 1 KiB
  column, and the read one sector past sector 196608 answering empty), and the
  disk's *state* — a sweep lays it fresh before every boot
  (`disk::reset_sata_image`), because `t-ahci`'s claims about the bytes *around*
  what it wrote ("and is still zero") are claims about a disk nothing else has
  touched, and the backing file outlives the run. `t-ahci`'s scratch sectors
  (4000 and 6000) sit inside the region this instrument's filesystem later
  occupies, harmlessly: every reader of that filesystem lays its own copy first,
  and the fresh lay is what keeps one run from reading the last one's writes.
  It rides each machine's own payload channel to the guest at
  `/dev-sda-fs.img`: an appended member of the x86_64
  test initramfs (`selftest::append_test_members`'s `extra` — absolute member
  name, which is how the boot's tar reader spells an absolute path), and a
  staged entry on the aarch64 sweep medium (`run_disk_sweep`'s `entries`, named
  from its already-rooted tree, which grows `SWEEP_DISK_BYTES` by the fixture
  when it rides). One guest path on both machines, so one pair of programs runs
  on both; the two spellings are pinned equal by
  `both_payload_channels_lay_the_fixture_at_one_path`. **The path is at the root
  and not under `/dev` where it started**: both boots mount a `devtmpfs` over
  `/dev`, so the first draft's file was shadowed the moment that mount landed —
  measured on the pair's first gate run, where the harness staged the fixture and
  both programs reported `ENOENT`. The harness's pin grew the rule with it (the
  member is an absolute name *outside* `/dev`).
* **`t-ext4-mount` copies it onto `/dev/sda` through the block door** — 1 MiB
  chunks through `write(2)`, which is the AHCI write path at volume, before the
  read path is judged — then mounts `-t ext4 /mnt/ext4test` and checks the tree
  back: `hello.txt`'s text, the pattern file's size, and its first two blocks'
  bytes against the generator. Content, not just speed. It leaves its mount
  standing, and nothing depends on that either way: the mount table is per-task
  (§6.3), the two programs of this instrument are separate processes, and *the
  runner walks `/bin/t-*` in name order* — `t-diskbench` is staged **before**
  `t-ext4-mount`, which the first gate run of the pair measured when
  `t-diskbench`'s mount found a disk still made of zeros. So each program lays
  its own copy through one shared loop
  (`user/tests/src/lib.rs::lay_ext4_fixture`) and mounts its own view:
  order-independent set members rather than a sequence, with `t-diskbench` still
  checking what the path is actually *on* (`statx`'s `st_dev` against the root's)
  and reporting which case it ran in.
* **The device-read counter, and the door it comes through.** `crates/blk` gained
  `Counted`: a wrapper `add_disk` puts around every registered device, counting
  *calls* per disk with relaxed atomics. The wrapper is at the seam rather than
  in either driver because every path to storage passes through a registered
  `BlockDev` — a cache miss, a partition window, a `dd` on `/dev/sda` — and a
  count taken anywhere else counts less than the machine does. `part::Window`
  deliberately wraps the counted device, so a partition's accesses are the
  disk's too (pinned: `a_window_over_a_counted_device_shares_the_count`; the
  counterfactual pin for the wrapper itself is
  `the_wrapper_counts_calls_and_forwards_every_access` — without those two tests
  a constant zero could pass every claim below).
  The counters reach userland through `uname(2)` on an **armed boot only**: the
  command-line word `mpos.diskstat` (`board/flow.rs::DISKSTAT_WORD`) arms the
  boot task's UTS namespace, `release` then answers the private magic
  `0x6d706f7300000001` (`abi::DISKSTAT_OSRELEASE_MAGIC`) and `version` carries
  `<name>:<reads>:<writes>,` rows rendered live at call time. A *private* ABI
  word, disclosed in `docs/uapi/01-syscall-table.md` §1.0's sub-gap table: no
  real kernel's osrelease is a number, nothing that parses the field can collide
  with it, and there is no other door — `/proc/partitions` is column-parsed by
  tools like `fdisk`, and this kernel has no sysfs attribute store a
  `/sys/class/block/*/stat` could live in. Arming is a boot-step fact with no
  syscall door, so userland can neither trigger nor spoof the protocol; the flag
  rides the namespace copy, so a `unshare(CLONE_NEWUTS)` inside an armed boot
  still reads real numbers (pinned by `an_armed_diskstat_protocol_survives_the_copy`).
  The renderer — magic word, `#1 ` prefix, one `<name>:<reads>:<writes>,` row
  per registered disk, live at call time — lives in `syscall::linux::abi`, where
  the host suite reaches it:
  `the_rows_name_every_registered_disk_and_track_live_reads` pins the door's
  *shape* against mock devices before any QEMU has run.
* **`t-diskbench` is the number.** A cold sequential pass over the 64 MiB file,
  then a cold pass and a warm one over the 4 MiB file, with the counters read
  before and after each through the door. Its claims: the big file's cold pass
  ≥ 16384 device reads (its own blocks — 64 MiB is eight times the cache's 2048
  slots, so every block misses whatever the policy does); the fitting file's
  cold pass ≥ 1024 (its blocks, which fit); and its warm pass == 0 (**the
  regression pin the cache policy has on the machine**, not only against the
  mock). Both stay in the **default** sweep for that reason — they are exact
  counts, not timings, as stable as the mock's were. The content check rode
  `t-ext4-mount`.
* **The harness reads the numbers back.** `t-diskbench` prints one line,
  `DISKSTAT sda cold=N warm=M`; `sweep::diskstat_readings` greps it out of the
  serial log (last word per disk wins) and both report paths print it beside the
  verdict — rule 6's before/after figure, automated. An armed run whose
  instrument left no reading behind is *refused* (the same rule the kernel's own
  suites are held to: a silent absence must not read as coverage). And the
  arming follows the staged list itself: each arm asks its own selection — the
  set it has already computed by the time it writes a boot line — whether
  `t-diskbench` is in it (`selftest::diskstat_for_staged`), and only then puts
  the word on the line; move the name out of the default group and the fixture,
  the arming and the reading all follow automatically, leaving no half-state.
  `sweep::in_default` answers the same membership question from `tests.toml`
  alone, and `run_tests` refuses a sweep configuration that ever leaves either
  instrument out of a plain run. The word the sweep writes and the word the boot
  reads are pinned equal by
  `the_diskstat_word_matches_the_kernels_constant` (xtask cannot name the kernel
  crate, so the pair is checked as text).

**What the instrument measured on its first green runs** (`cargo xtask test` — x86_64
`pass=166 fail=0`, aarch64 `pass=175 fail=0`): `DISKSTAT sda cold=16387 warm=0 smallcold=1024` on
**both** machines — the cold pass over the 64 MiB file costs **16387** device reads, exactly its
own 16384 blocks plus **three** metadata reads (the superblock, the extent tree and the inode's
own block, and no more: the layout is named in this section and the count agrees with it), and the
*fitting* file's warm pass costs **0**, which is the cache policy's pin on the machine rather than
against the mock. The pair the readahead work will be measured against is therefore (16387, 0): a
64 MiB sequential read is worth 16387 device reads today, and every name in `vfs/ext4/` that
changes that number has an instrument that will say so. What the numbers *cannot* say yet is how
much of the 16387 a readahead or a pipelined request would remove — that needs the change, and the
instrument is what makes it countable.

With the instrument standing, the two deferred items keep their order: readahead
(`vfs/ext4/`) can now be counted before and after on a real card, and virtio-blk
pipelining (`drivers/virtio/blk.rs`) likewise — each still wants the other for
its *best* number, but neither is blind any more.

**Before either is written: readahead cannot move the count, and the reason is the
transfer bound.** `cold=16387` is
already `16384 + 3` — every block of the file once, plus three metadata reads —
so a sequential pass has no read left to remove; readahead fetches blocks
*earlier*, not fewer, and on a full pass the prefetch is consumed exactly once.
And `Counted::read_at` counts **calls**, with `crates/blk`'s `PAGE_SIZE` (4096)
doc'd as "the largest buffer `read_at`/`write_at` is handed in one call" — one
ext4 block. So the count is `blocks + metadata` by construction, and the only
thing that changes it is one device transfer moving **more than one block**:
prefetch a run *and* hand it to the driver in a single call.

That is nearer than the trait's bound suggests, because the bound is the block
layer's, not the drivers'. `src/drivers/ahci.rs` already moves up to
`BOUNCE_PAGES * PAGE_SIZE` = **128 KiB in one command** — the bounce is a *list*
of pages and the PRDT is a scatter-gather table — and its own comment calls that
"a bound on one command, not on a request". virtio-blk hands its whole buffer to
the crate in one call
(`request_read` → `add_notify_wait_pop(&[req], &mut [data, resp], …)`); whether
the crate's queue splits that by `seg_max` internally is the one thing to check
before the bound is raised.

So the item is re-scoped rather than started: **a wider transfer** (ext4 fetching
a contiguous run into the cache in one call, with the trait's bound raised to a
size each driver really serves in one command), not readahead alone.

**What was implemented on top of that, and what it measured.** The item is a
*demand run*. `crates/blk`'s trait gained `max_transfer()` — the width a device
moves in **one transfer**, defaulting to `PAGE_SIZE` so a driver that says nothing
keeps the old contract (and both wrappers a mounted filesystem stands behind,
`Window` and `Counted`, forward it, which the first run of this change proved is
not a formality). `AhciDisk` answers its `MAX_TRANSFER` (128 KiB, the PRDT's
`BOUNCE_PAGES`). `vfs/ext4/cache.rs` gained `slot_run`: load `[block, block+want)`
in one device call into a scratch buffer bounded by `RUN_BLOCKS` = **16 blocks**
(64 KiB, the tighter of the two bounds), then scatter it into the per-block slots,
so every block of the run is resident and the next request for one of them is a
hit rather than a second read. `Inode::read_at` asks for the run its own request
needs — and `contiguous_run` walks the extent tree *in memory* to find how far the
device blocks are consecutive, so a file stored in scattered blocks takes exactly
the path it always did.

It is a **demand** run and not a readahead: `want` is what the caller's own request is about to
touch, so a random read of one block asks for one block and pays nothing, and
there is no heuristic to get wrong. A readahead past the request (Linux's
`file_ra_state`) would buy nothing here — the pass is full-rate either way — and
would add device reads to a random pattern that §10.5's instrument cannot see.

The numbers, `cargo xtask test`, **identical on both machines** (which is what a
count is for):

| instrument | before | after |
|---|---|---|
| `cold` — a 64 MiB sequential read | **16387** | **1027** (16384/16 plus the three metadata reads) |
| `smallcold` — the fitting file's cold pass | **1024** | **65** |
| `warm` — the fitting file's second pass | 0 | 0 |

**…and the figure was not reproducible from the commit that recorded it (found
2026-10-12, while extending the same width to the other transport).** The change above
landed in `3be89aa`, whose message and this section both say `AhciDisk` answers its
`MAX_TRANSFER` — and the committed tree does not: `impl BlockDev for AhciDisk` carries no
`max_transfer` at all, so the SATA disk answered the page default and the measured
filesystem's run width collapsed back to one block. The *wrappers*' forwarding landed
(`Window`, `Counted`, both host-pinned); the *driver's* override did not, and the first gate
run afterwards is therefore the counterfactual rather than a confirmation: x86_64
`=== SUMMARY pass=168 fail=1`, `=== FAIL t-diskbench exit=1`, with
`FAIL: the cold pass reached the device for the file's blocks, in runs`,
`FAIL: and in runs of at least eight blocks each` and
`FAIL: and its blocks came off the device in runs, because they fit the cache only now`, and
the instrument's own line reading `DISKSTAT sda cold=16387 warm=0 smallcold=1024` — the
"before" column of the table above, exactly. The override is restored in `20697b7` — one
method answering `MAX_TRANSFER` — and `t-diskbench`'s three run claims are its pin: red
without it, green with it, on both machines. The same experiment had been run *deliberately*
as that change's own counterfactual and reverted; what the committed tree showed was the same
number arriving on a tree where nobody had done it. The lesson is the one this file's trap
list keeps meeting in a new shape — a number written down is a claim about the tree that
*made* it, and `3be89aa`'s own "`pass=169 fail=0`" described a working copy whose `ahci.rs`
hunk never reached the commit, so the commit and its record disagreed for a day while nothing
in the tree could tell them apart. `cargo xtask test`, run on the committed tree, is what
told them apart.

**The first run of this change measured nothing at all, and the reason is the
lesson worth keeping: a wrapper is a driver to its callers.** The chain a mounted
filesystem sees is `ext4 → Window → Counted → AhciDisk`. `Window` forwarded
`max_transfer` (it must — the measured filesystem lives on a *partition*), and
`Counted` did not, so the disk's 128 KiB promise was replaced by the page default
one layer *below* the filesystem and `cold` came back as 16387. Nothing about the
cache was wrong; the width had been answered by a wrapper that had never been
asked. Both wrappers' forwarding now has a host test in `crates/blk`, and a
partition's window over a wide disk is one of them.

`t-diskbench`'s claims moved with the measurement, which is rule 1's carve-out:
"the cold pass reached the device for the file's blocks" was `cold >= 16384` — one
call per block, the behaviour this change removes — and is now "**in runs**"
(`0 < cold < 16384`) plus "runs of at least eight blocks each" (`cold <=
16384/8`). The exact figure is *reported* rather than asserted, because how wide a
run the device serves is the kernel's business; what the harness pins is that a
run happened at all and that no block was read twice. The counterfactual is the
claim's own proof: with `AhciDisk::max_transfer` put back to the page default for
one run, `cold` returns to **16387** and all three run claims fail.

**The root disk joined it (2026-10-12) — and the prerequisite this section first named for
it was already met.** An earlier draft of this entry said the root disk (`vda`) still read
one block per call and that the fix was a **physically-contiguous multi-frame bounce**, on the
argument that a descriptor carries one physical address so a wide buffer has to be contiguous —
"which a kernel `Vec` of 32 pages is not". Reading the crate and this kernel said
otherwise, twice over, and both are checkable in-tree:

* **The crate does not split a wide call.** `VirtIOBlk::read_blocks` is
  `queue.add_notify_wait_pop(&[req.as_bytes()], &mut [buf, resp.as_mut_bytes()], …)`, and each
  slice element becomes exactly **one** descriptor (`queue.rs`'s `InputOutputIter` →
  `Descriptor::set_buf` → `Hal::share`). So the open question §10.5 left here — "whether the
  crate's queue splits that by `seg_max` internally" — is answered no: one call is one
  request is one transfer, and `Counted`'s call count is not flattered by a wide buffer.
* **A kernel `Vec` of 32 pages *is* contiguous here.** `mm::heap`'s slab sends every
  allocation past its largest class (`class_of` → `MAX_CLASS`, 2 KiB) to `alloc_large` →
  `alloc_pages(order)` — a contiguous frame block, one order, addressed at `phys_to_virt`.
  The run scratch `vfs/ext4/cache.rs` reads into is a 64 KiB `Vec`, i.e. exactly that.
* **And what the device actually needs is weaker than contiguity — it is the direct map.**
  `HalImpl::share` answers with `mm::virt_to_phys(ptr)`, a *subtraction* from the hhdm
  offset. The direct map is affine, so any VA range inside it *is* one physical run with
  the right base address. A bounce would therefore have copied every read of the busiest
  disk — the first machine's root — to satisfy a condition this kernel's memory already
  satisfies.

So the change is the width plus the test that says when it holds, and not a bounce:
`crates/blk::direct_map_run` walks the buffer's pages through the machine's own page tables
(`hal::translate`) and answers true only when each page maps to *its own* address minus the
offset and is not user-accessible; `src/drivers/virtio/mod.rs::device_reaches` is that test
against this kernel's tables, and both transports ask it before handing a buffer down.
`BLK_MAX_TRANSFER` (32 pages = 128 KiB, the SATA disk's own figure, so the two disks a
machine can have answer one number) is what `max_transfer` now returns on both. The pointer
test it replaced was `ptr >= hhdm_offset()`, which is *necessary and not sufficient*: an MMIO
window or the kernel image is mapped in the kernel half, above the offset, and not *at* it —
so a wide buffer there would have been handed to the device at an address computed from the
wrong thing — a page's worth of it today, 128 KiB of it on the wide path. The PCI
transport keeps its 2 KiB stack bounce for the callers that need it (the syscalls hand user
pointers down; a kernel stack is itself a legal single descriptor), and the MMIO transport —
which has no bounce and never had a test at all — now refuses such a buffer by name instead
of panicking one layer down in `virt_to_phys`'s assert.

**Where it is measured, and where it is not.** A sweep's `vda` is not the same disk on the
two machines, and that decides the pins. The first machine's sweep boots QEMU's virtual-FAT
ESP (`qemu.rs`'s `Boot::Esp`): a read-only VFAT image, mounted by nothing, read three times
at boot by `find_filesystem` — so the PCI transport's wide path has **no counter in its own
sweep**, and its own figure is a named gap (the behaviour is live under `cargo xtask run`,
whose root is the installed ext4 image on `vda`; what is missing is a boot that counts it).
The second machine's sweep boots the sweep medium's ext4 root on virtio-**MMIO**, read by
every `exec` — and `t-diskbench` already reads it in the pass that lays the fixture:
`/dev-sda-fs.img` is a *file on that root*, so copying it to `/dev/sda` is a cold sequential
pass over the boot disk. Nothing new is read for the measurement; the counter is read around
the copy, and the figure comes out on a second line (`DISKSTAT vda bootcold=N bootblocks=M`),
reported by `xtask` beside the first.

| instrument | with the page default (the counterfactual) | with `BLK_MAX_TRANSFER` |
|---|---|---|
| `bootcold` — the boot disk's pass over the fixture file, 21504 blocks of which 17420 reached the device | **17420** (one call per block fetched) | **1093** |
| `cold` / `smallcold` / `warm` — the SATA disk's three passes, which this change does not touch | 1027 / 65 / 0 | 1027 / 65 / 0 |

The two `bootcold` figures are each other's check: at one block per call the pass costs one
call per block it *fetched* (17420 of 21504 — the rest of an 84 MiB file was still in the 8 MiB
cache when the copy began), and at 16 blocks per call the same 17420 blocks cost
`17420/16 + 4` metadata reads = **1093**, which is what the wide run measured. Its claims are
the cold pass's shape: `0 < bootcold < bootblocks`, and the discriminator, `bootcold <=
bootblocks/8`. The counterfactual run (`BLK_MAX_TRANSFER` put back to `PAGE_SIZE`, aarch64
`=== SUMMARY pass=177 fail=1`) is what says the second claim is the one that decides: it reads
`FAIL: and in runs of at least eight blocks each on vda` beside a *passing* `in runs` claim,
because one call per block still covers fewer calls than the file has blocks — a wide run is
what the tight claim asks for, and the loose one only says a cache was involved. The content
half is not this program's: the fixture it copies *off* the boot disk is mounted on
`/dev/sda` and its files' bytes are checked against their generator (`t-ext4-mount`, and this
program's own reads), so a wide read that returned the wrong run would fail on content rather
than on a count.


**The last row, measured and then re-scoped (2026-10-12): what a device call masks,
and which machine can see it.** `VirtIOBlk::read_dma` and `AhciDisk::read_at` both
hold the port inside `critical_section::with`, and the crate's wait is
`while !self.can_pop() { spin_loop(); }` — so for as long as a call takes, the machine
runs nothing else and no timer fires. `src/drivers/kunit.rs`'s boot suite
(`block.what_a_read_costs_the_clock`) measures that in the machine's own clock, on
every registered disk, at `Phase::Arch`:

| instrument | x86_64 (KVM) | aarch64 (TCG) |
|---|---|---|
| control — 12 ms of spinning, nothing masked | `3/3 ticks` | `3/3 ticks` |
| the reachability walk over the 64 MiB buffer | `61 µs` | `711 µs` |
| one 64 MiB read of `vda` (virtio) | `1 ms` (1 ms masked), `1/0 ticks` | `8 ms` (8 masked), **`2/2`** |
| one 64 MiB read of `sda` (SATA) | `3 ms` (3 ms masked), `1/0` | `42 ms` (41 masked), **`11/10`** |

Three findings, and the third is why the row moves rather than lands:

* **The mask's size is the device's latency, and nothing else.** 64 MiB is the
  largest single allocation the frame allocator has an order for (`MAX_ORDER`), so it
  is the largest one call can be; QEMU answers it from the host's page cache in
  1–42 ms. What the kernel *asks* for is far smaller: a filesystem run is 64 KiB in
  one call, 1/1024 of that span — **~8 µs of mask on the first machine and ~41 µs on
  the second**, against a scheduling quantum of 4 ms.
* **A mask moves the tick count only past the second period it spans, and on one
  machine it moves nothing at all.** The first draft of the case measured a perfect
  `3/3` reading 4 MiB pieces (0.75 ms each): the PIT is periodic, so a masked window
  *defers* a period — one interrupt arrives when the mask ends — and `m` periods
  masked cost `m − 1` ticks. Then the aarch64 arm measured `11/10` across a 41 ms
  mask, which is not noise but the machine's timer: `arch/x86_64/timer.rs`'s `tick`
  is `TICKS.fetch_add(1)`, so a mask is *lost from the count for ever*, while
  `arch/aarch64/timer.rs`'s adds the periods its own counter says have passed, so it
  **catches up**. §7.3's "a deadline in ticks would never expire" is still true
  *inside* the mask on both machines — no handler can run in there — but what the
  mask leaves behind is machine-shaped, and the case asserts the loss where it can be
  observed and prints the figures where it cannot.
* **So the row is a structure change with no number behind it here.** The mask is
  real and it is proportional to the *device's* latency: µs per filesystem read on
  these machines, and seconds in the one place the wait is unbounded — §7.3's probe
  on an empty controller, **28.412 s** in one mask, fixed there by ending the probe
  early rather than by not masking. A machine whose device is slow (real silicon, or
  a boot whose reads are not served from the host's cache) pays it in a unit a task
  feels, which is what §10.6 fixed for the serial: ~5 ms a line, with a ring the
  device interrupts. So the row's halves land differently. **Interrupt-driven
  completions** are a structure change whose justification is the unbounded case and
  whose pin is `drivers/kunit.rs`'s claim — dormant on these machines while every
  call is under a tick period, and firing the day one is not. And **multi-request
  pipelining is dropped**, not deferred: one call is already one transfer
  (`e228275`), the filesystem above is synchronous, and readahead — the only caller
  that would want two requests in flight — was re-scoped away in `9aa4f18` for the
  same reason (it cannot move the count).

The instrument is a boot suite and not a `t-` program for a reason the same work
measured: a userland window around a block read is mostly the work *around* the
device call — the devfs block window's allocation and zeroing, the copy out to the
caller's buffer — and those parts are preemptible, so a sibling task runs during
them. On a 32 MiB raw read that is 30–50 % of the window, the same order as the mask
itself, and a window that has to beat its own confounds by a factor is not a pin.

**Landed, the same day (2026-10-25): the completion is interrupt-driven on both machines,
and the transfer no longer holds a mask.** The shape change the row above scoped is in:
both virtio-blk drivers (the first machine's PCI device, the second machine's two MMIO
windows) submit **non-blocking**, wait for the device's completion interrupt, and retire —
so the masked window a read holds collapsed from the device's own latency to the
submit/retire edge. The x86_64 device arms MSI-X entry 0 on its own vector (0x42, beside
the network adapter's 0x41); the second machine's windows arm the SPI each tree node
names (`windows_with_lines` reads the node's own `interrupts` cell — QEMU's `virt` gives
the thirty-two windows SPIs 16..47), through `Interrupts::arm_block_line`, whose
**mask** the vector compares against — a set, because a machine carries one line per
block window, and the single-value shape this replaced held only the *last* device's
line while the earlier ones stormed (INTID 77 and 79 in service, the boot's timer check
dying at "0 interrupts in 100 ms" with the tick pending behind them).

Two lessons the landing cost, both measured:

* **A mask bit at one shift and a test at another is a mask that never matches.** The
  first cut armed bit `intid` (77) and tested bit `intid - 32` (45); `1u64 << 77` also
  silently truncates on a u64. The line never matched, never got serviced, and the
  storm froze every boot check. The shifts are now the same expression on both sides,
  with the out-of-range case named.
* **The wait must not yield.** The first cut parked the submitting task, and the gate
  died in `vfs::ext4`'s `RefCell already borrowed`: the block layer's callers hold
  non-reentrant borrows across the device call, and a task that yielded mid-operation
  let a second task walk into the same borrow. The wait is now an **unmasked poll**
  for the mailbox the handler marks — the timer, the network and every other line
  keep arriving while the device works, but no task switch happens, so the block
  layer's re-entrancy assumptions stay exactly as they were. The completion handler
  acks the transport (the level line must deassert before the vector's EOI, or it
  re-asserts into a storm), marks the mailbox, and returns to the interrupted core —
  no preempt, deliberately.

The pin flipped with the contract: `drivers::kunit`'s `what_a_read_costs_the_clock` used
to assert on the first machine that a wide read *lost* the ticks its mask predicted —
the machine held. It now asserts the opposite: **`lost() <= 1`, the machine is not
held**, and the counterfactual is exact and one flag away (with the completion line
unarmed, the transfer spins masked and `lost` climbs to `predicted`, firing the claim).
Measured, x86_64 `cargo xtask test`: the 64 MiB span read that used to mask for 9-46 ms
now shows a loss at the window's edge, and the gate figures are x86_64
`pass=205 fail=0`, aarch64 `pass=204 fail=0`, `mpos-kunit 32/0` on both, both arms green
in one invocation.

**Landed, the same day again (2026-10-25): the transfer parks its task, and the block
layer grew the re-entrancy the park had been refused for.** The wait's own history is
the section's argument in miniature: the masked spin was the device's whole latency
held against the machine; the first interrupt-driven cut waited by *polling* unmasked,
because a parked task let a second walk into the ext4 cache's borrow (`RefCell already
borrowed`, measured); this landing removes the reason. `docs/notes/` §10.5's last named
shape is in:

* **The wait is the scheduler's uninterruptible park**
  (`sched::task::block_until_uninterruptible` — this kernel's `TASK_UNINTERRUPTIBLE`).
  A signal may not end a wait whose descriptors name the waiting frame: the fatal
  signal stays pending and acts at the syscall gate, one frame later, Linux's own
  order (`wait_on_buffer` sleeps in `D` state and `SIGKILL` waits for the I/O). A
  4 ms deadline answers a *lost wire* — one poll of the used ring per period, the
  old shape's recovery — never a slow device's clock.
* **One transfer in flight per device.** The completion mailbox is one flag and one
  waiter; a submission under a parked one would clear the flag the first is sleeping
  on and retire against the wrong token. So the mailbox also arbitrates: a claim
  taken at submit, released at retire, and a wait list the losing claimant parks on
  — the second task sleeps instead of spins, and the list's bound is the task
  table's own. Nothing above asks for two in flight (§10.5 dropped pipelining on
  that measurement); the claim is the shape that makes one-in-flight a *rule*
  instead of an accident of polling.
* **The ext4 cache claims; no borrow of it spans a device call.** A slot carries a
  *loading* claim now: the claimant picks its way out of eviction's reach, takes the
  fill (or run) scratch out of the cache, releases the borrow, parks on the device,
  and lands the bytes under a fresh borrow (`vfs::ext4::cache`'s `FillClaim`/`RunClaim`;
  the host suite pins the machinery — a claim in flight is not a hit and not a
  victim, the scratch serves one claim at a time, a run claims every way its span
  touches *ready ones included*, because a slot left serving hits could be evicted
  before the scatter and the transfer's bytes would land on a stranger). A second
  asker of the same block finds the claim and waits for it instead of reading the
  device twice — the buffer lock Linux carries as `BH_Lock`, in the only form a
  `RefCell` cache can serve it. `update_block` copies the page out before the write,
  because a write is a device call too; write-through keeps its meaning — the disk
  holds every modification before the call returns.
* **The parked transfer's cost during device latency is now the scheduler's to
  spend.** That is the claim, and the pin is `t-blk-sleep`: a forked sibling spins a
  counter in a shared page; the parent makes 64 one-sector raw reads and counts how
  many of them the counter moved across. The probe is one *sector* — a window an
  order of magnitude under the tick — because the confound is a tick landing inside
  a probe, and the first cut's 64 KiB probes (a window ~a tick wide under TCG)
  measured **33 hits of 64 on the non-parking shape**: the tick got in through the
  read's own duration half the time. One sector collapses it; the bound (40 of 64)
  sits far from both the parked rate (64 of 64, measured on the first machine) and
  the non-parked rate (33 of 64 on the second, before this landed — the
  counterfactual, measured and not assumed). The scheduler-side machinery also has
  its boot-side witness: `drivers::kunit`'s 64 MiB read parks the boot task now, and
  its `lost() <= 1` claim passes with it.

Gate figures for this landing: x86_64 `pass=206 fail=0`, aarch64 `pass=205 fail=0`
(the new program on both arms), `mpos-kunit 32/0` both. What stays named of §10.5's
block row: nothing — multi-request pipelining stays *dropped* (nothing above asks
for two in flight, and the claim now says so by design), and task-sleeping block I/O
is this landing.

**The first machine's figure landed (2026-10-24): the PCI transport is counted in its own
sweep now, over the disk it had there all along.** The named gap above closes not by
changing what a sweep boots but by asking `t-diskbench` a fourth question: it looks for the
registered disk that is neither its fixture's (`sda`) nor the root's, and makes one bounded
raw pass over it — 64 MiB at 1 MiB `pread`s, capped so the pass stays bounded whatever the
device's size. The machine whose root is the boot archive has exactly one such disk: the
boot medium itself, the virtual-FAT ESP, which arrived over virtio-blk **PCI** and which
this boot mounts nothing on and reads for nothing but its own probes. That is the
transport the other two readers never reach — the ext4 runs are the AHCI driver's and
`bootcold` is the second machine's MMIO — and a raw pass over it is pure transport, because
no filesystem sits on it and no cache is in the way: the block node's sector window is a
kernel `Vec` in the direct map, and every 1 MiB window is one `read_dma`. The measured
figure, `cargo xtask test` on x86_64: `DISKSTAT vda sparecold=64 spareblocks=16384` — 64
calls for 64 MiB, one call per window, reproduced exactly across runs, with the SATA disk's
own figures unmoved beside it (`cold=1027 warm=0 smallcold=65`). The claims are the cold
pass's shape (`0 < calls < blocks`, and `calls <= blocks/8`), so a PCI transport that fell
back to the 2 KiB bounce — `device_reaches` answering false, or the walk broken — reads
`sparecold` at four times the block count and fails both; the second machine, whose only
virtio disk *is* its root, prints the skip line and claims nothing; and the figure rides
out of the sweep beside the other two readers (`sparedisk_readings`, printed as `vda
(spare disk): sparecold=64 of 16384 blocks`). What stays unmeasurable in a sweep is the
*production* root's own figure — the installed ext4 image on `vda` under `cargo xtask run`
is a different boot — but the transport's width is no longer a named gap: the
counterfactual is the bounce, and the claims catch it.

Gate: x86_64 `pass=205 fail=0`, `mpos-kunit 32 passed, 0 failed`, exit 0. The aarch64 arm
builds and claims nothing: its sweep hangs mid-run on this host today (§6.23), on HEAD
with this tree stashed as well.

### 10.6 Serial Output — **DONE**

**Why it mattered**: UART transmit used to be polled with the console lock held;
on real hardware a 60-byte line costs ~5 ms of machine-wide stall (QEMU's
emulated 16550 never blocks, which is why it does not show here). The kernel's
own hot paths log nothing, so this only bit on the day they did - which is what
a `bat` over a minified stylesheet turned into a machine that looked dead.

| Change | Where |
|---|---|
| A transmit ring drained by the TX-held interrupt; `write` only enqueues and parks on a full ring, re-arming before *every* park so a write larger than one drain burst cannot sleep unannounced | `drivers/serial.rs`, `console.rs` |
| The framebuffer console's serial **mirror** is best-effort: it hands bytes to the ring and returns, so a host terminal that cannot keep up drops bytes rather than throttling the window or the console mux | `console.rs` (`serial_mirror_now`) |

### 10.7 Sub-Tick Sleeps — **LANDED on the first machine** (the second's clock is the named gap)

**CLOSED, and the landing's own debt named and paid (2026-10-24, §6.24).** The
"second's clock is the named gap" line above outlived its truth by one day: the
second machine's clock was never the problem - the *second clock* was. The
deadline conversion this landing added at the park's boundary left a dozen
callers naming deadlines against the tick **counter**, and a park that answers
one clock a deadline named on the other is a self-sustaining spin that freezes
the tick counter itself (the aarch64 sweep freeze; mechanism, closure and the
both-machines gate figures in §6.24). The rule the landing's shape implied and
the tree now enforces: a wait is named on the clock its park answers -
`since_boot_nanos` - and converts at construction. Every sub-tick figure in
this section's tables survives the fix unchanged (the x86_64 numbers are the
same park, one door narrower).

**The wake latency was filed here and did not belong here; it is fixed.** Two
measurements said a *woken* task - not sleeping on a deadline, but parked in
`block_until` and made runnable by an event - did not resume for what looked
like two ticks:

| measured | before | after | instrument |
|---|---|---|---|
| `wait4` reaping a child, whatever that child owned | ~8.0 ms, unchanged when the child's 32 MiB address space is taken away | 1.8 µs | `t-forkcost` (§10.2) |
| a 64 KiB pipe handover between two processes | 8.0 ms per chunk, 7 MiB/s | 6.1 µs per chunk, 10 168 MiB/s | `t-pipecost` (§10.4) |

Neither was a sleep rounding to a tick, which is what this section is for: the
woken task was *ready* and the picker was not choosing it. §10.2 has the cause
(the boot task's `park()` halting the core while runnable), the fix and the
numbers, including the probe reading 604 of 640 wakes at exactly one tick.

**The bound is written, in the one place it is honest.** `t-forkcost` asserts
that *both* of its `wait4` rows - each a 200-round average - are under one clock
tick, which is the claim the wake fix owed. `t-pipecost` still only *reports*,
deliberately: its figures are throughputs, and a bound that holds under KVM can
flake under TCG.

**Why the rest of this section existed**: the tick was the smallest unit a sleep
could name. At 250 Hz that is 4 ms, and `nanosleep(1 ms)` took 4 ms because there
was no way to wake a task between two PIT interrupts. Linux's `nanosleep` ends at
the instant the caller named; a program that polls on a 1 ms timeout paid four
times its own interval here. Reading time was never the gap - `since_boot_nanos`
already resolves below the tick from the TSC - the *wake* was.

**What landed, and in which unit.** The scheduler's deadline is now a
**nanosecond** one. `Scheduler::now`/`Sleeper::deadline` moved to
nanoseconds-since-boot, `advance` is handed `hal::since_boot_nanos()`, and the two
public doors are `sched::sleep_ns` (relative) and `block_until_nanos` (absolute);
`sleep_ticks` and `block_until_deadline` keep their tick-denominated signatures
and convert at that one boundary (`hal::ns_per_tick()`), so no caller had to
re-derive its own arithmetic. `nanosleep(2)` takes `block_until_nanos`, which is
also what makes its `rem` an honest nanosecond remainder instead of a tick count
(`timespec_from_ticks`, now unused, was deleted rather than left dead).

**The wake is a resource of the machine, so it is a capability.** `hal::Clock`
gains `SUB_TICK_WAKE` (default `false`) and `arm_wake_ns(Option<u64>)` (default: do
nothing). The scheduler's `arm_next_wake` runs on every turn, after `advance`:
it takes the **minimum** of the sleep heap and, when that instant falls before the
next tick boundary, asks the machine to wake it there; otherwise it cancels. Taking
the minimum every turn is what keeps the coalescing trap shut - an arm that merely
pushed a new instant could postpone somebody else's deadline, and *recomputing* the
earliest is idempotent by construction.

**On the first machine** that is the local APIC's count-down timer, on vector
`0x40` (`lapic.rs`): one-shot, divide-by-one, unmasked, at a count measured in
**timer counts per millisecond**. `arch/x86_64/idt.rs`'s `apic_timer` handler does
no bookkeeping of its own - it EOIs the APIC and calls `kernel::preempt()`, so the
scheduler's next turn is the one place that reads the clock, moves it and wakes
whoever is due. The PIT stays armed underneath it: a lost one-shot costs a tick's
latency and cannot stall the machine.

**The calibration is in the unit the deadlines are written in.** The timer is
started from its maximum with its interrupt masked, and both its count and
`since_boot_nanos` are sampled twice; the two deltas give counts per millisecond
directly, so no third rate (the TSC's, the PIT's) can disagree with the timer at
the instant that matters. The first draft measured counts per TSC cycle and scaled
by the clock's own TSC rate - two calibrations that each drift being one more way
to arm the wrong instant than this needs. Three further guards: a measurement under
4 000 counts, or with no clock movement, is not trusted; a rate outside
1 MHz..4 GHz is refused; and a failure is retried on later turns (three failures
before the timer is written off), because one miss under load is not evidence.

**The bug this section cost, and how it read.** Some boots had *no* one-shot at
all and every sample measured one tick. It was found by the pin refusing to be
satisfied: `t-sleep-subtick` reported `25/50 inside one tick` - but that count was
the pin's own threshold at 4 000 µs, and the samples were 3 804..4 179 µs, i.e.
*all* tick-aligned. The cause was that the APIC was never enabled for delivery:
`IA32_APIC_BASE` bit 11 and the spurious-vector register's bit 8 were not set, so
the timer counted down and never raised its vector, and one failed calibration
latched "not ticking" for the rest of the boot. `lapic::init` now enables delivery
(base MSR bit 11, TPR 0, SVR `0x1FF`) and the IDT carries a spurious-vector
handler, because enabling delivery must not turn a race into an unhandled vector.

**Measured, same image, before → after** (x86_64 under TCG, `cargo xtask test`):

| trace | before | after |
|---|---|---|
| fifty `nanosleep(1 ms)` | **200.0 ms** (median 4 001 µs; samples 3 804..4 179 µs) | **52.7-58.6 ms** (median 1 042-1 126 µs; 50/50 under half a tick) |
| one `nanosleep(25 ms)` | 28.4 ms (seven ticks) | 25.1-25.3 ms |
| `nanosleep(200 ms)` interrupted by a 20 ms alarm | `EINTR` at ~20 ms | `EINTR` at 17-19 ms, `rem` 181-183 ms, `rem + elapsed` = 200 ms within a tick |

The pin is `t-sleep-subtick` (the fifty-sample distribution, the longer wait that
must not be cut short, and the interrupted sleep's remainder). Its counterfactual
is exact: with `SUB_TICK_WAKE` back to `false` the same program is
**`FAIL t-sleep-subtick`, 8 runs of 8**, with a median of 4 001 µs.

**The count claim, re-measured and recalibrated (2026-10-25).** The pin's
distribution half was "at least thirty of the fifty 1 ms sleeps end inside half a
tick", calibrated when the sweep ran beside less host load. Three consecutive
aarch64 arms measured it as load-dependent: `25/50`, `26/50`, `26/50` - one run
with the *first* half's median at 1 066 µs (fully sub-tick) and the *second's*
at 2 817 µs, the contention arriving mid-sample, six TCG machines to one host.
A count that moves with load is not a pin for a wake that does not. The claim
now reads the **minimum of each half of the sample**: contention only delays a
sample and never speeds one up, while a machine with no one-shot rounds *every*
sample to a tick boundary (the 3 804..4 179 µs band above) and cannot produce a
sub-tick minimum at any load - so the fastest sleep of each half ending inside
half a tick is the one-shot's answer, load-independent by construction, and the
red-green discrimination is unchanged (a tick-rounded machine fails it in both
halves). Measured green: aarch64 `pass=207 fail=0` with the fastest samples at
1 037/1 049 µs, beside the same host that had just measured 26/50.

**The median was not load-independent either, and the same measurement
(2026-10-27) retired that bound.** A six-lane aarch64 sweep under a busy host
measured the fifty sleeps as `first 25: min 1063 us, median 3894 us, max 4063 us`
and `second 25: min 1044 us, median 1132 us` - the one-shot answered in *both*
halves by their minima, but more than half of the first half was woken by the
tick, because the vCPU was not scheduled between the 1 ms deadline and the 4 ms
one. The pin's `median < 2.5 ms` failed at 3468 us on a machine whose wake was
working. Linux's `nanosleep` promises "not early", not "not late", so the median
moved with the host and is printed rather than bounded now; the per-half minimum
remains the discriminator, and a tick-only machine still fails both halves.

**The same sweep's `arch.console_receive` read the `m` of an in-flight console
line instead of its injected `Z`.** `pl011::inject_via_loopback` turned the
UART's `LBE` on with the transmit interrupt live, so the TX ring's pump could
write the next console byte into `DR` inside the window and land that byte in the
receive FIFO ahead of the probe. The injector (and `loopback_echoes`) now mask
`IMSC_TXIM` across the `LBE` window and restore it after.

Gate: x86_64 `pass=200 fail=0 (213 built)`, `mpos-kunit 32 passed, 0 failed`,
exit 0 - twelve consecutive green runs after the two fixture fixes below. The
second machine compiles the whole change (`cargo build --release --target
aarch64-unknown-none`, clippy clean) but its sweep could not boot on this host
(`egl-headless,gl=on` needs a DRM render node and this machine has no `/dev/dri`),
so its gate has not been re-run for this change and no aarch64 figure is claimed.

**Two fixtures had to be repaired, and both are the kind that could hide a bug.**
They are part of this landing because the accurate clock is what exposed them.

* **A pipe with two readers.** `t-exit-group`'s sibling-child fixture wrote one
  pid into one pipe, and both the leader and the parent read it - so whichever read
  ran first consumed the four bytes and the other side saw end-of-file. The gate
  measured *both* outcomes on the same tree: `child=9 waitpid=7 status=0x100` when
  the parent won (the leader read nothing, took `_exit(1)` and its exit_group is
  what handed the child on - so the fixture silently never exercised
  `exit_group`'s walk) and `child=0 waitpid=7 status=0x700` when the leader won (the
  two claims failed). It is two pipes now, the parent's copy written first, so the
  leader's exit_group cannot cut the write the parent needs off. The fixture is
  deterministic: `leader=7 child=9 waitpid=7 status=0x700` on every run.
* **A budget written as iterations × a sleep.** Six programs waited in
  `for _ in 0..400 { ...; sleep(5 ms) }` loops, which was eight seconds of wall
  clock only while a sleep was a whole tick. `t-exit-group`'s waits are now a
  wall-clock `WAIT_MS = 8_000` (its own comment says so); the same shape remains in
  `t-clone-exit`, `t-pidfd`, `t-recvmsg-iov`, `t-tid-dir` and `t-waitid`, which pass
  today but are the next place this will bite. A fixture budget is wall clock, and
  it must not be spelled in the clock's granularity.

**Claimed now too (2026-10-24, same day as §6.24)**: the second machine's wake
exists - the architecture gives it a *second* comparator, the EL1 **virtual**
timer (`CNTV_*`, PPI 11, INTID 27), independent of the physical one the tick
runs on, and `hal::Clock`'s `arm_wake_ns` arms it there as the x86_64 machine
arms its LAPIC one-shot. The conduit came from the machine's own device tree
(`arm,psci-*`-style honesty: the node names the line), the handler disarms
before its EOI (a one-shot left enabled with its compare in the past is a
level line that never deasserts), and the bring-up check arms it two
milliseconds out and proves `idle()` woke with the tick count unmoved. The
first cut of the line was delivered dead: the GIC group and priority were
configured and the *enable bit was never written*, so a fired interrupt sat
in the distributor's pending set for ever - measured by the check's own
register dump (ISTATUS set, count past the compare, `ISENABLER0` with bit 27
clear) and fixed in the same sentence that records it. With the wake live,
`t-sleep-subtick` runs on both machines and passed there first thing:
**median 1083 µs, 32/50 inside half a tick** (against 3983 µs and 0/50 with
the one-shot dead), and the whole aarch64 sweep dropped from 56 s to 16 s of
wall clock - every 1 ms poll the suite holds pays the difference. The gap
list is down to `t-arch-prctl`, which is the architecture's own difference
(arm64 has no such number) and not a missing handler.

The periodic timer scans stay
tick-quantised on purpose: `check_itimers` and `check_posix_timers` compare
`hal::ticks()`, so a POSIX timer's expiry still rounds up to a tick - only waits
with a *deadline* became sub-tick. `timerfd` and the TCP retransmit pacing still
sleep in ticks (`sleep_ticks(1)`), which is a tick of latency, not a wrong
answer. And a one-shot is one core's: nothing here is SMP-aware, as nothing else
is.

### 10.8 The build's own cost: an incremental rootfs, measured before and after — **LANDED** (xtask)

The change: `cargo xtask rootfs` used to answer *any* touch of `rootfs.toml` with a full reinstall
— GPT, both filesystems, `apk add --initdb` for thirty-odd packages over the network — because the
staleness rule was one mtime comparison (`utils::newer(rootfs.toml, stamp)`). Editing one package
name paid that whole bill. The mechanism now has three parts, each its own commit:

* **Two content hashes in the stamp** (`xtask/src/rootfs.rs`, `StampRecord`). The shape keys
  (mirror, branch, repos, filesystem, disk geometry) decide a fresh lay; the package lists plus the
  two overlay trees' digests decide the delta side. A v1 or unparseable stamp resolves towards the
  full install — the direction that costs one rebuild and cannot be wrong about what the image holds.
* **A per-machine download cache**: every `apk add` carries `--cache-dir build/apk-cache/<arch>`,
  and the index refresh is conditional — install from the warm cache first, retry with
  `--update-cache` only when resolution fails. An offline host with a warm cache installs.
* **The diff itself**: read `lib/apk/db/installed` (the tree's own truth, not a trusted record),
  add what the configuration names and the tree lacks, remove what the previous build *owned* and
  the configuration no longer names. A package in the tree but in no stamp belongs to nobody's
  diff — that is the safety property, pinned by `a_delta_installs_only_the_new_names_and_removes_only_owned_ones`.

**Measured before.** (To be filled by the operator's run on this machine: `time cargo xtask rootfs`
on a current image after appending one name to `rootfs.extra_packages` — the old path reinstalls
everything; the new path prints `Installing 1 package(s): <name>`.) The gate ran green around the
change without these numbers, so this entry records the mechanism and leaves the figure named rather
than invented — AGENTS §3 rule 6 asks for before/after, and the honest form of "not yet measured"
is this line, not a made-up number. The counterfactual pins are the host tests above; the timing
figure lands here on the first run that takes it.

### 10.9 The 9p share's message size — **LANDED** (client-side, measured)

QEMU printed this on every boot that mounted the host share:

```
qemu-system-x86_64: warning: 9p: degraded performance: a reasonable high msize
should be chosen on client/guest side (chosen msize is <= 8192).
```

It is QEMU's own threshold on the **client's** `Tversion` ask, and the client asked
8192 (`src/vfs/p9.rs`'s old `MSIZE`). Every 9p read and write chunks by the
negotiated size (`msize - header`), so the number is a request count: a 64 MiB
read is 8192 requests at 8 KiB and 512 at 128 KiB.

**Measured on the same wiring** (`.workbuddy/p9bench-boot.sh`: a throwaway
initramfs that mounts the share and runs `dd if=/mnt/share/bench.bin
of=/dev/null bs=1M count=64`, QEMU 11.1.2 under TCG):

| client asks | server answers | warning | 64 MiB read |
|---|---|---|---|
| 8192 | 8192 | yes | 0.255365 s — 250.6 MB/s |
| 131072 | 131072 | no | 0.071335 s — 897.2 MB/s |
| 131072 | 131072 | no | 0.064902 s — 986.1 MB/s |

The negotiation was read off QEMU's own trace (`-trace enable=v9fs_version
-trace enable=v9fs_version_return`), not inferred from the warning: the return
carries the granted size, and it equals the ask. The same trace showed the
server is not the limit at 128 KiB.

**The mechanism** is one constant in the wire half, `PROPOSED_MSIZE`, used for
`Tversion` and as the starting value of the per-mount `msize`; the server's
answer still overwrites it, as the protocol allows. The per-request buffer is
allocated at this size, which bounds the cost by the constant and not by
anything a user steers — one per message (§10.10 is where that was made one
per mount).

**A measurement worth keeping about QEMU**: its fsdev has **no `msize` option**
in 11.1.2 — `qemu-system-x86_64 -fsdev local,id=x,path=/tmp,security_model=none,help`
lists none, and passing one is `Invalid parameter 'msize'` (QEMU refuses to
start). The familiar `-virtfs ...,msize=131072` advice found on the wiki is for
configurations whose fsdev accepts it; here the client's ask is the only knob.
The first attempt at a "server-side" comparison was invalid for exactly this
reason, and the giveaway was a serial log that had not been rewritten.

**Pin**: the host unit test
`vfs::p9::tests::the_proposed_msize_is_above_the_degraded_line` — the request is
a constant, so the test is the only place a regression can be caught without a
boot; the negotiation and the throughput are this measurement's. Counterfactual:
with `PROPOSED_MSIZE` back at 8192 the test is red and the warning returns.

### 10.10 The 9p client's reply buffer — **LANDED** (measured; the round trip dominates)

**Why**: every 9p message built its answer in a fresh buffer as large as the
mount's negotiated `msize` — 128 KiB of `alloc_zeroed` per round trip, paid
identically by a 39-byte `Tread` and by a full read. `read_dir` paid a second
one per *iteration*: it allocated `msize - HEADER` bytes and copied the answer
into it before parsing entries. The constant bounded the size (nothing a user
steers), but on a machine whose global allocator still panics on failure (§8.0)
an allocation per message is also a failure path per message — and listing a
directory paid the zeroing again for every reply chunk.

**Shape**: the mount now owns one reply buffer, `P9fs::reply:
Mutex<RefCell<Option<Vec<u8>>>>`. `call` claims it for the round trip (a *move*,
so the transport — one request in flight with interrupts off — never holds a
borrow into it), runs the reply through a caller-supplied `FnOnce(&[u8])`
parser, and returns the buffer to the slot. It grows to cover the host's
answer and is never shrunk, so a mount's first messages pay the ask's size and
later ones the granted size. `read_dir` builds its own `Tread` and parses the
entries in place, so listing a directory allocates no per-reply chunk and
copies no answer.

**Measured** — `user/tests/src/bin/t-p9read.rs`, the `slow` group's 9P
round-trip instrument (20 000 `read`s of one 39-byte line through the boot's
share mount, timed with `rustix::time::clock_gettime(CLOCK_MONOTONIC)`, one
sample per run, the kernel rebuilt between shapes):

| shape | samples (ns/read) | mean | 20 000 reads |
|---|---|---|---|
| one `alloc_zeroed` per message | 244 723 · 253 742 | 249 233 | 4.894 s · 5.074 s |
| one claimed buffer | 235 835 · 238 968 · 242 519 | 239 107 | 4.716 s · 4.779 s · 4.850 s |

⇒ **−10 126 ns per read (−4.1 %)** by the means, and **−2 500 MiB of zeroing**
removed per 20 000 messages (128 KiB × 20 000).

**The honest reading**: the round trip is the wall — ≈240 µs per 39-byte
request on this wiring (QEMU 11.1.2 under KVM: virtio + the host's v9fs
syscalls), so the zeroing the change removes is ≈6 µs of that (128 KiB at
≈22 GB/s), and the instrument's own scatter is of the same order (the old shape
read 244.7 and 253.7 in its two samples). What is exact is the work removed:
2 500 MiB of zeroing, one allocation per message (and its failure path), and
`read_dir`'s per-iteration chunk and copy. A larger win would need fewer round
trips, and §10.9 already spent the one knob that changes that — QEMU's fsdev
accepts no server-side `msize`.

**Pin**: the assertion lives on the machine, not the host: `P9fs` cannot be
constructed off a device (its transport is the virtio device), so the parser is
exercised through the share mount by `t-9p` and the programs that read the
share, and `t-p9read` carries the measurement (a reported figure, not a claim —
the `slow` group's rule). Counterfactual: the old-shape column is the same tree
with `call`'s fresh `alloc_zeroed` restored and the same instrument re-run.
### 10.11 The VMA table is a tree, and a process may hold 65 530 mappings — **DONE** (2026-10-30)

R.8's remaining half was "the global allocator's `Vec` growth still panics", and
the question behind it is narrower than it reads: *which kernel allocation can a
user steer without a bound?* The audit answered it for every store but one.
Copies are bounded by `MAX_IO = 1 << 20` (`src/uaccess.rs:23`, and
`buffer_ok` refuses a longer buffer before anything is allocated, so `poll`'s
and `epoll_wait`'s arrays are bounded by the same number); inotify caps
instances, watches and queued events (`MAX_INSTANCES = 128`,
`MAX_WATCHES = 8192`, `MAX_QUEUED_EVENTS = 16384`, `src/vfs/inotify.rs:121`);
fanotify caps events, groups and marks (`src/vfs/fanotify.rs:156`); SysV IPC
caps identifiers (`SHMMNI = 4096`, `IPC_MNI = 32768`); keys already charge a
per-uid quota and answer `EDQUOT` (`src/sched/keys.rs:348`: 200 keys and 20 000
bytes for everyone, 1 000 000 and 25 000 000 for root); tasks are capped by
`MAX_TASKS`. **The virtual-memory area table had no cap and no shape that
tolerates one**: `VmaTable { vmas: Vec<Vma> }` (`src/mm/vma.rs:365`) took one
description per `mmap`, and its `insert` was `split_out` (a fresh
`Vec::with_capacity(len + 1)` and a copy of every entry) followed by `push` and
`tidy` (a `sort_unstable_by_key` over the whole vector plus a merge pass) — a
quadratic placement cost with an allocation per step, and a linear `lookup` on
every punch-through, fault and cross-process copy.

**Measured before the change** (this machine, `-accel kvm`, the gate's own
budget): a program mapping 4 KiB anonymous regions 70 000 times **timed out at
120 s**, and one limited to **20 480 regions also timed out** — the lane's
serial showed the task parked inside `syscall 9` (`mmap`) and not one of the
program's marks printed. So a process could not reach Linux's own ceiling at
all, which is why the fix is both a tree and a bound.

**Linux reference measured first** (7.2.11, uid 1000, probes
`build/scratch/mmapcount/p1.c` and `.workbuddy/probe_mapcount.c`):
`/proc/sys/vm/max_map_count` on this host is **1 048 576** (the kernel's default
is 65 530; this host is tuned up). Mapping one-page `PROT_NONE`/`PROT_READ`
regions alternately — so neighbours cannot merge — was refused after
**1 048 566** mappings (the process already had 10) with **`ENOMEM` (errno 12)**;
`/proc/self/maps` then listed 1 048 578 lines. `munmap` of one mapping let
exactly one more in; `MAP_FIXED` over an existing mapping did not change the
count; writing the sysctl as uid 1000 answered `EACCES`. So the count is the
gate, the answer past it is `ENOMEM`, and the number is a *policy* value
(`sysctl`) whose default is 65 530.

**The change**: `VmaTable` is now a `BTreeMap<usize, Vma>` keyed by an area's
first address, entries never overlapping (the invariant the old vector kept by
sorting). The public API is unchanged (`insert`, `insert_present`,
`remove_range`, `take_range`, `lift_range`, `seal_range`, `seal_present`,
`sealed_within`, `sealed_at`, `set_prot`, `set_anon_name`, `gaps`, `lookup`,
`covers`, `iter`, `is_empty`, `len`, `Clone`) except for the ceiling, so no
caller moved: `gaps` collects the overlapping areas by rank and sorts the
result (the caller wants the order, not the table), `lookup` is the
predecessor of the address, `split_out` removes the overlapping areas and
returns the pieces with nothing allocated when the new area covers no
existing one, `remove_range`/`take_range`/`lift_range`/`set_prot` each
retake only what they touched, and `seal_range` keeps the merged area *or*
the sealed splinters, never both. A merge between neighbours is a local
`merge_at`, so two touching mappings cost nothing.

**The ceiling**: `pub const MAX_MAP_COUNT: usize = 65_530;` in
`src/mm/vma.rs:380` — Linux's *default*, not this host's tuned value, because a
number a distribution tuned is not the answer this kernel owes a caller. The
refusal lives in the syscall layer before the backing is chosen
(`src/syscall/linux/fs/file.rs`'s `handle_mmap_impl`: `if !fixed &&
crate::sched::vma_count_reached() { return err::ENOMEM; }`), which is Linux's
own precedence — Linux answers `ENOMEM` for the count before it looks at the
mapping — and `sched::vma_count_reached()` is `current_mm().vma_count() >=
MAX_MAP_COUNT` (`src/sched/runtime/child_mm.rs:892`, which is the one place the
ceiling is asked). Named divergences, both small: there is no
`vm.max_map_count` sysctl to raise the number (Linux's default is compiled in
here, and raising it is a `docs/ROADMAP.md` gap), and the count says nothing
about the kernel bytes the descriptions themselves occupy (charged to the heap
like every other metadata, as a mount's xattrs and a directory's entries are).

**After the change**: the same mapping loop, with the marks printed, took
**24 ms for 20 480 mappings** (1 024 → 1 ms, 2 048 → 2, 4 096 → 4, 8 192 → 9,
12 288 → 14, 16 384 → 19, 20 480 → 24) — linear, and 5 000× the work the old
shape could not finish inside its budget. The pin then hands out all of the
65 530 descriptions in about a third of a second.

**Pin**: `user/tests/src/bin/t-mmap-count.rs` — a program maps one-page regions
(alternating permissions so nothing merges) until refused, and claims: the
refusal is `ENOMEM`; the number handed out is Linux's default less the
descriptions it started with (65 529 here, and the claim allows a small
baseline); sixty-four descriptions given back are room for sixty-four more
(`Linux`'s count is the gate, memory is not); and a forked process still gets a
page — the machine serves on after a process sat at the ceiling. The host
branch reports the host's own `/proc/sys/vm/max_map_count` as context instead of
pretending to measure the boundary (it is 1 048 576 on the development host).

**Gates**: x86_64 `all 235 user tests passed` / `mpos-kunit 34 passed` (`build/scratch/mmapcount-gate3.log`); aarch64 `all 234 user tests passed` / `mpos-kunit 34 passed` (`build/scratch/mmapcount-gate-a2.log`); the first aarch64 attempt failed on stage 1 alone — the documented host-suite load flake, 1200 tests in the same command being green standalone — and the re-run quoted above.

**Counterfactual**: the ceiling check disabled (`if false && crate::sched::vma_count_reached()`) → `t-mmap-count` alone red, `pass=234 fail=1` of 235 built, with exactly its first two claims red — `FAIL: the ceiling refuses with ENOMEM (errno 0)` and `FAIL: the process holds Linux's default 65530 descriptions … (65563 were handed out)` — while the relieved and forked claims stayed green (`build/scratch/mmapcount-cf.log`). The tree's own before/after is the 20 480-mapping number above: 120 s budget exhausted before, 24 ms after.

#### 10.11a The ceiling is a file, and the word on it is enforced — **DONE** (2026-10-30)

§10.11 named one divergence: there is no `vm.max_map_count` sysctl to raise the
number. On Linux that number *is* a file, and the next `mmap` is answered against
what the file says — so this kernel keeps it there too, and the file is the gate
rather than a copy of it.

**Measured first** (Linux 7.2.11; `.workbuddy/probe_max_map_count.c` and
`.workbuddy/probe_max_map_count_write.c`; the second runs as root): the file is mode
`0644`, owner root, and reads **`1 048 576`** on this host — a distribution's tuning;
the kernel's compiled default is 65 530. A root write of `1024` moves the ceiling, and
the *next* `mmap` is answered against 1 024 (993–994 one-page mappings fit, then
`ENOMEM` 12), while the same write as an ordinary user is `EACCES` 13. The value is a
decimal with a trailing newline; a word that is not a number this knob takes (`abc`,
`-1`, `2147483648`) is `EINVAL` 22 and moves nothing. `chmod` on it is `EPERM` 1 even
for root — procfs keeps no attributes — where `/dev/null`, a pipe and a socket accept
`fchmod` (measured: a blanket "this file keeps no modes" rule would be wrong in both
directions).

**Landed**: `src/mm/vma.rs`'s `MAX_MAP_COUNT` became `DEFAULT_MAX_MAP_COUNT = 65_530`
(what it was) plus `static MAX_MAP_COUNT: AtomicUsize` starting there, with
`max_map_count()` and `set_max_map_count(count)`; `sched::vma_count_reached()`
(`src/sched/runtime/child_mm.rs`) now answers `vma_count() >= max_map_count()`, so the
one place the ceiling is asked reads the file's number. `src/vfs/procfs.rs`'s
`/proc/sys` node gained a `vm` directory holding `max_map_count`: a `ProcCtl` whose
reader prints the number and whose writer runs the measured parse (a digit string in
`1..=u32::MAX`, an optional trailing newline, anything else `EINVAL` and no change),
the node reporting `0644` through the word it publishes.

**A wrong word found on the way.** The `0644` was decorative: procfs's nodes keep no
mode of their own (`keeps_modes()` answers false) and `may_as` deliberately answers
"not policed" for such a node, so an ordinary user's write **landed** — measured in
the guest, uid 65 534 moving the knob, the pin's first red claim. Linux's `0644` is
policed: its `/proc/sys` inode carries the word and refuses the *open* with `EACCES`.
So the handler now applies the rule the word states — `vfs::may_by_mode` (the same
triads, the same overrides, the same errno `may_as` uses) is asked at the top of
`ProcCtl::write_at`, and an unprivileged write is `EACCES`. The open still succeeds
here; that is a named divergence (this procfs keeps no modes, so the open is not
where it is refused), and `chmod` on such a node answers 0 where Linux answers
`EPERM` — the second named divergence, and a `docs/ROADMAP.md` gap of its own (the fix
is a per-filesystem "attributes refused" answer; a blanket rule would have to
contradict the pipe and socket rows measured above).

**Pin**: `user/tests/src/bin/t-map-count-sysctl.rs`, eight claims, both machines': the
file reads 65 530; an unprivileged writer cannot move the number (`EACCES`, value
still 65 530); root may lower it and the *next* `mmap` is answered against the lowered
number (refused with 12 after ~1 020 mappings, asserted as a band); three malformed
words are `EINVAL` and move nothing; a mapping made before the ceiling moved still
reads and writes; root may restore it; the restored ceiling accepts mappings again.
The pin formats nothing while the process sits at a lowered ceiling — its own heap's
next growth is an `mmap` like any other and at 1 024 of 1 024 the allocator's request
is refused (measured: `memory allocation of 32 bytes failed`, exit 134) — so it
munmaps a relief block and restores the ceiling before writing its claims. Its host
branch skips the write half on purpose (this development host's sysctl is 1 048 576, a
policy a test must not move); run by hand as root *without* `MPOS_ON_HOST` it is a
reference against Linux and agrees on seven of eight claims, the eighth being that
host's tuning.

**Gates**: x86_64 `all 237 user tests passed` / `mpos-kunit 34 passed`
(`build/scratch/sysctl-gate4.log`); aarch64 x86_64 `all 236 user tests passed` / `mpos-kunit 34 passed, 0 failed` (verdict `pass=236 fail=0`, `X-EXIT=0`, `build/scratch/sysctl-gate5.log`); aarch64 `all 235 user tests passed` / `mpos-kunit 34 passed` (verdict `pass=235 fail=0`, `A-EXIT=0`, total 31.63 s, `build/scratch/sysctl-gate-a2.log`).

**Counterfactual**: two, one per half. **The file is not the gate** — `max_map_count()` answering the compiled default again, which is the shape before this item — → `t-map-count-sysctl` alone red, `pass=235 fail=1` of 236 built, on exactly two claims: `FAIL: root may lower the ceiling to 1024` and `FAIL: the lowered ceiling is the one the next mmap is answered against (refused with 0, 1536 mapped, 1483 map rows now)` (`build/scratch/sysctl-cf1.log`). **The word is decorative again** — the `may_by_mode` call removed from `ProcCtl::write_at` — → exactly one claim red, `FAIL: an unprivileged writer cannot move the number (answered 100)`, the other seven green (`build/scratch/sysctl-cf2.log`); both stubs reverted before the final gate..

### 10.12 A wait's buffer is sized by what can be filled, and validated as it is written — **DONE** (2026-11-01)

R.8's remaining half was "the global allocator's `Vec` growth still panics", and
§10.11's audit found every store bounded but one — reading `buffer_ok` as the
answer for `poll`'s and `epoll_wait`'s arrays. It is not, and the reason is a
distinction the audit collapsed: `buffer_ok` bounds the *caller's* array, while
what the kernel allocates on its own side was sized from the same number.

**The defect, in one line of arithmetic.** `epoll_wait`'s collect buffer was
`Vec::with_capacity(maxevents.min(MAX_WATCHES))` after a fix that had already
seen the ceiling — but before it, `Vec::with_capacity(maxevents)` where
`maxevents` is the caller's `int`. A 1 GiB user mapping is a legal
**89 478 485** records, which is a **2.1 GB** `Vec` (24 bytes per `Reported`
against the caller's 12 per record) asked for in order to report at most
`MAX_WATCHES` = 1024 entries. This kernel's global allocator panics on failure
(`docs/notes/` §8.0), so a process could end the machine by asking for a large
wait with nothing in its interest list.

**Linux reference measured first** (7.2.11, `build/scratch/epmax/`).
* The ceiling exists and is arithmetic: `INT_MAX / sizeof(struct epoll_event)`.
  `m.c`: with a null array, `maxevents` 178 956 970 is **served** (0) and
  178 956 971 is **`EINVAL`**; the same boundary with a real one-record buffer
  and with a 1 GiB mapping (`m.c`'s last section, `maxevents=1GiB/12` served).
  So the refusal is about the caller's *byte count* overflowing a signed `int`,
  not about the kernel's own allocation.
* The caller's array is validated **lazily**. `d.c`: a one-record buffer with
  `maxevents=2` answers 0 when nothing is ready and **1** when one event is; a
  one-record buffer with `maxevents=64` and one ready answers **1**. `q.c`:
  two ready events copied into a one-page mapping whose page has been unmapped
  answer **`EFAULT`** — so the check does happen, per record, when the write
  reaches it.
* `poll(2)`'s `nfds` has the same shape for the same reason: `c.c` shows the
  array is read entry by entry (a huge `nfds` over a one-entry array blocks
  rather than faulting, which is why that probe had to be killed — the entry it
  could not read was never reached).

**The change.** Two bounds that were one:
* `vfs::epoll::MAX_EVENTS = i32::MAX / EPOLL_EVENT_SIZE` (the machine's record
  width: 12 on x86_64, 16 on aarch64 — a fixed 12 reddened the aarch64 arm's
  claim, which is how the width dependence was measured).
* `vfs::epoll::collect_capacity(maxevents) -> Result<usize, isize>`: `EINVAL`
  for `<= 0` and for `> MAX_EVENTS`, else `min(maxevents, MAX_WATCHES)`. This is
  the buffer's size, and the reason it can be smaller than `maxevents` without
  changing any answer is `collect`'s own `out.len() < capacity` push guard
  against an interest list capped at `MAX_WATCHES`.
* `epoll_wait` (`src/syscall/linux/fs/file.rs`) sizes the cell from
  `collect_capacity` and calls `buffer_ok` **inside the write loop**, one record
  at a time, instead of once over `maxevents * EPOLL_EVENT_SIZE` bytes.

Both files' host halves compile (`epoll.rs` is host-tested, `file.rs` is not —
which is why the arithmetic lives in `epoll.rs`).

**Pin.** `t-epoll` (both machines) gained: the ceiling is served and reports
nothing, the ceiling + 1 is `EINVAL`, `INT_MAX` is `EINVAL`, and a wait asking
for a hundred million events survives and reports nothing. The last one is the
defect stated as a claim: it is legal Linux and it used to be a 2.4 GB
allocation. The host test
`a_waits_collect_buffer_is_sized_by_what_can_be_filled_not_by_what_was_asked`
pins `MAX_EVENTS`, both sides of it, the non-positive refusals and the
clamping.

**Gates**: x86_64 `verdict pass=246 fail=0`, `mpos-kunit 35 passed`
(`build/scratch/epcap-gate3.log`); aarch64 `verdict pass=245 fail=0`, kunit 35
(`build/scratch/epcap-gate-a2.log`); host lib 720.

**Counterfactual**: `collect_capacity` returning the caller's number again
(no ceiling, no clamp) did not merely fail a claim — the pin's own legal
`maxevents` values took the kernel down:

```
KERNEL PANIC: panicked at library/alloc/src/alloc.rs:699:9:
memory allocation of 2863311520 bytes failed
self-test: 30 test(s) did not pass
```

2 863 311 520 bytes is `178 956 970 * 16` — the pin's ceiling claim asking a
machine whose record is 16 bytes wide for exactly what it said. That is R.8's
sentence made literal: a count a user names, an allocation the kernel makes, and
a `panic = "abort"` machine that ends. Restored and re-gated green.

### 10.13 A wait may name every descriptor it may hold, and the array is judged by what it reads — **DONE** (2026-11-01)

§10.12 fixed `epoll_wait` and named the shape; this asks the same question of the
other wait. `poll(2)`/`ppoll(2)` measured `nfds` against `MAX_IO` (one mebibyte,
131072 entries at eight bytes) and answered `EFAULT` past it, and it sized its own
bookkeeping `Vec` by the count the caller named. Both are the same two defects
`epoll_wait` had, reached through a different door.

**Linux's answer, measured** (`build/scratch/pmax/{p,q,r,s,u,v}.c`,
`build/scratch/pnfds/{l6,l7}.c`, 7.2.11, host):

- The ceiling is the caller's own descriptor limit, not a constant:
  `nfds` = `RLIMIT_NOFILE` is served, `+1` is `EINVAL`. Lowering the soft limit
  to 4096 moved the ceiling to 4096 and `4097` to `EINVAL`; lowering it to
  100000 moved the ceiling to 100000. Raising the soft limit to the hard one
  left 524288 as the largest served count — that host's `ulimit -n`.
- The refusal comes **before** the array is touched: an unmapped pointer with
  `nfds` one past the limit is `EINVAL`, while the same pointer inside the limit
  is `EFAULT`. So the count is the first thing read, and the answer is not a
  size question.
- The array is validated lazily, entry by entry: a hole in the middle of the
  range (`mprotect(PROT_NONE)` on the second of three pages) answers `EFAULT`,
  and a count that stops before the hole is served (`l6.c`).
- A legal maximum is a *large* array — 524288 entries is 4 MiB — and it is
  served with a zero timeout answering 0.

**What this kernel did.** `poll_wait` (`src/syscall/linux/fs/file.rs:4252`)
checked `nfds * POLLFD_SIZE` against `MAX_IO` as one range, so any `nfds` past
131072 was `EFAULT` regardless of the caller's limit — a quarter of this
machine's own soft `RLIMIT_NOFILE` (1024) would have been fine, but a process
at the hard limit (1048576, an 8 MiB array) could not wait at all. Its
`Vec<Option<PollWatch>>` was `Vec::with_capacity(nfds)`, so the caller's number
was the kernel's allocation.

**Served now.** The count is checked against `crate::sched::current_fds().nofile()`
first and refused with `EINVAL` past it; the range check is gone; each entry is
validated with `buffer_ok(at, POLLFD_SIZE, …)` immediately before it is read,
and a rejected entry unsubscribes the descriptors already registered; the node
list is `Vec::new()` and grows with the entries that pass, so its size follows
the work done rather than the number asked for.

**Pin and counterfactual.** `user/tests/src/bin/t-poll-wait.rs` gained four
claims — the machine answers its limit, a count past it is `EINVAL`, a count at
it over an array that large is served, a wait wider than one copy window is
still served — plus the existing fourteen. Host run: 18/18 `ok`. Gates:
x86_64 `pass=246 fail=0`, aarch64 `pass=245 fail=0`, kunit 35 both. The
counterfactual (old range check, `with_capacity(nfds)`, no limit) reddens
exactly the two claims that can distinguish the shapes — the EINVAL refusal and
the wide wait — while the at-limit claim stays green because a 1024-entry array
never crossed `MAX_IO`; the run also carried two unrelated flakes (`t-ptrace`'s
`PTRACE_SYSCALL`, `t-cgroupfs` exit 134) which passed on the re-run.

**Named divergence.** Linux applies the caller's `RLIMIT_NOFILE`; this kernel
does too, but its soft default is 1024 against the host's 524288, so the
absolute counts differ. The *rule* is the same; the number is the caller's.

## §10.14 `select(2)`'s count is the table's, not a libc constant — DONE (2026-11-01)

`select_inner` (`src/syscall/linux/fs/file.rs`) refused `nfds > FD_SETSIZE`
(1024, a **libc** constant, `src/syscall/linux/abi.rs:248`) and then sized its
copy from the caller's own number. Both halves are wrong, and the second one
was hiding a real defect: the write-back wrote microseconds into a `timespec`.

Measured on Linux 7.2.11 (`build/scratch/sel/`, static, `setvbuf(_IONBF)` — an
alarmed probe's buffered output is otherwise lost):

| what | Linux | this kernel, before |
|---|---|---|
| `nfds` past `FD_SETSIZE` | served (1024 … 2^40) | `EINVAL` |
| `nfds` negative | `EINVAL` | `EINVAL` |
| the real bound | table capacity, rounded to a power of two, min 64 | the caller's number |
| `RLIMIT_NOFILE` | does not move it | — |
| a bit at/above the clamp | never read, never reported, never cleared | `EFAULT` past 131072 entries |
| write-back width | `min(nfds, clamp)/8` | `nfds/8` |
| check order | timeout (EFAULT/EINVAL) → count (EINVAL) → sets (EFAULT) → bits (EBADF) | sets → timeout → count |
| `select`'s over-unit `tv_usec` | folded into seconds (`{0,2e6}` sleeps 2.002 s) | `EINVAL` |
| `pselect6`'s over-unit `tv_nsec` | `EINVAL` | `EINVAL` |
| upper bound | none (`LLONG_MAX` accepted) | `EINVAL` past 2^43 s |
| `EINTR` | sets untouched, **remainder written back** in the caller's unit | sets untouched, remainder never written |
| `pselect6` remainder unit | nanoseconds | microseconds (wrong by 1000×) |

The clamp was found by binary-searching the smallest mapped tail that still
succeeds, with a `PROT_NONE` guard page placed **after** the set so a read past
the interesting width faults (`t10.c`): 3 open → 8 bytes read, 65 → 16,
253 → 32, 503 → 64, 1003 → 128, 2003 → 256, 3003 → 512. An early probe measured
nothing because its guard page sat before the set, and two others reported
`EBADF`/zero because their junk bits named descriptors the test itself had
closed — the lesson is in the program's comments now.

**Served shape.** `nfds < 0` → `EINVAL`; the count is clamped to
`FdTable::select_clamp()` (`slot_count().next_power_of_two().max(64)`, a new
door on the table); `set_bytes = min(nfds, clamp).div_ceil(64) * 8`; the timeout
is judged first through `abi::select_timeout_ms(sec: i64, frac: i64, timespec)`,
which now folds `select`'s over-unit microseconds, refuses `pselect6`'s and any
negative field, and **saturates** rather than wrapping an unreachable deadline;
`write_time_left(tvp, deadline, timespec)` converts the remainder to the
caller's unit and is called both on the normal path and on `EINTR`.

**Pin.** `user/tests/src/bin/t-select.rs`, 22 claims. It is a new program
because nothing in the suite exercised `select` at all, and it rides raw sets
(libc's `fd_set` is 1024 bits, too small to state any of the interesting
counts). Host run: 22/22 `ok`. Gates: x86_64 `pass=247 fail=0`, aarch64
`pass=246 fail=0`, kunit 35 both, host lib 720.

**aarch64 has no `select` number** — the asm-generic table dropped it, which
`src/syscall/linux/nr_aarch64.rs` already records as "unreachable on aarch64".
libc emulates `select` over `pselect6` there, so the pin does the same, and the
one claim that is `select`'s own shape (the over-unit fold) is `cfg`-split: on
x86_64 it asserts the fold, on aarch64 it asserts that the emulation turns it
into `pselect6`'s `EINVAL`. The first aarch64 gate failed on exactly that
claim, which is how the divergence was found rather than assumed.

**Counterfactual** (the old `FD_SETSIZE` refusal plus the caller-sized bytes):
four claims red — a count past `FD_SETSIZE`, a count a million past the table,
a bit far above the table, and a count far past the table needing only the
table's bytes — and the other eighteen stay green, which is the measurement of
what those eighteen cannot see.

**Named divergences.** The clamp follows the fd table, so it is 1024 here where
a host process with 3000 descriptors reports 4096; the rule is the same and the
number is the caller's. `exceptfds` never reports a bit on either machine,
because nothing here generates OOB data. `select`'s impossible deadlines
(`LLONG_MAX`) are saturated into a `u64` of milliseconds rather than kept exact;
both shapes sleep "forever" either way.

## §10.15 A private mapping of a file faults its pages in — closed (2026-11-01)

Found while chasing why `sway` with `WLR_BACKENDS=drm` printed nothing for twenty seconds
(§7.4's note, item 175). `strace -f` on that run shows the time inside **one `mmap(2)`**:

    09:45:06.209342 mmap(NULL, 189906944, PROT_READ, MAP_PRIVATE, 3, 0) = 0x7e26db23b000
    09:45:18.275761 mmap(0x7e26db7c0000, 105525248, PROT_READ|PROT_EXEC, MAP_FIXED, 3, 0x585000) = …

`libLLVM.so.23.1` is 189 132 768 bytes; the loader maps it, then the `PROT_EXEC` piece, and each
call is seconds. Measured directly in the guest with one probe
(`build/scratch/ipc/pf2.c`, the page cache cold at each size):

| mapping | `mmap(2)` itself | first touch of every page |
|---:|---:|---:|
| 1 MiB | 21.6 ms | 0.1 ms |
| 8 MiB | 132.3 ms | 0.2 ms |
| 32 MiB | 498.6 ms | 0.7 ms |
| 128 MiB | 2 451.1 ms | 2.9 ms |
| 180 MiB | 3 439.9 ms | 4.3 ms |

Linear in the length, and the first touch afterwards is free: the `mmap` call has already read the
whole file. For comparison the same file by `read(2)` is **329 MB/s** and by `dd` **377 MB/s**, so
the device is not the problem — the copy is ~55 MB/s because it is 4 KiB per page, one
`alloc_frames` and one `inode.read_at` per page (46 000 of them for that file).

The code says why, and the reason is a missing capability rather than a bug in this loop
(`src/syscall/linux/proc.rs`, the ordinary-file arm of `handle_mmap_impl`): "the bytes are read in
now, because a mapping of a file this kernel does not page is a copy of what the file held and
nothing tracks the file afterwards". So a private mapping is turned into anonymous memory at map
time, page by page. An anonymous mapping, a `memfd` and a framebuffer alias are lazy (they go
through `map_frames`/`MappedInode` and fault in through `mmap_frame`); an ext4/ramfs file is not.

What it costs a real session: a compositor that starts through Mesa and LLVM maps a few hundred
megabytes of shared objects, so startup blocks for ~15 s inside `mmap` - the twenty seconds of
silence, measured. The direction is to give a plain file the same fault path the frame-backed
inodes have (the fault reads the page at the faulting offset from the inode, the VMA remembers the
descriptor's inode), and to keep the eager copy only where a copy is the correct semantics
(`MAP_SHARED` of a file this kernel cannot write back).

**Landed (2026-11-01, item 177, `FilePages` in `src/sched/runtime/child_mm.rs`).** A private mapping
of an ordinary file is now a VMA with a fault path, like the frame-backed inodes: `FilePages`
implements `MappedObject::frame_at(index)` by handing the fault path a frame it fills from
`inode.read_at(index * PAGE_SIZE)`, and `handle_mmap_impl`'s ordinary-file arm routes `!shared`
through `map_frames` with it. The eager copy stays for `MAP_SHARED` only, where a copy *is* the
semantics this kernel can honour (no writeback).

The same probe, same guest, after the change:

| mapping | `mmap(2)` itself | first touch of every page |
|---:|---:|---:|
| 1 MiB | 0.1 ms | 22.2 ms |
| 8 MiB | 0.0 ms | 147.6 ms |
| 32 MiB | 0.0 ms | 555.1 ms |
| 128 MiB | 0.0 ms | 2 560.3 ms |
| 180 MiB | 0.0 ms | 3 573.4 ms |

The call is now a statement about addresses at any size, and the I/O is paid per page on the fault
that needs it - which is also why a program that maps 190 MB and touches 10 MB of it now reads
10 MB. Read throughput is unchanged (the touch column is the same ~55 MB/s per page).

The pin is behavioural, not a stopwatch (`user/tests/src/bin/t-mmap-file-lazy.rs`): a file the
program creates, `fsync` + `posix_fadvise(POSIX_FADV_DONTNEED)` so its pages are cold, then
`mincore` **before** any touch answers "not resident", after two reads only those pages (and
Linux's fault-around window, measured with the same program on 7.2.11: up to 16 pages per fault,
so the claim is "the pages read are resident" and "fewer than half the mapping is"), a private
write leaves the file's byte alone, and a mapping longer than the file reads zeros past its end.
The eager copy fails the first and the third of those - which is what makes it a counterfactual
rather than a timing comparison.

## §10.15a A syscall may read a page of a private file mapping it has not touched — item 188

§10.15's fault path was right and its *admission rule* was left behind. `4930158` turned a private
mapping of an ordinary file into a faulting one, but `kernel_lazy_accessible` — the question
`buffer_ok` asks before a syscall does a raw copy into or out of a caller's buffer — still admitted
only `VmaKind::Anon`. So a page of such a mapping that the process had not touched yet answered
**`EFAULT`**, where Linux's `copy_from_user` faults it in exactly as a ring-3 load does.

Measured on the guest (kernel `9a0e0e6`, probe `build/scratch/egl/cold.c` -> `/t-cold`, image
`build/scratch/egl/n3.img`; the probe creates its own 8 MiB file, maps it `PROT_READ MAP_PRIVATE`,
never touches the page it then hands to `write(2)`):

```
file /tmp/coldprobe.bin size=8388608 mapped at 0x7e3a87701000 (no page of it touched)
write(4 bytes from an untouched page at +4194304) = -1 errno=14
direct read of the same page = 90
write again = 4 errno=0
```

Linux 7.2.11, the same program: `= 4 errno=0`. The second write succeeding is the tell: the page was
legal all along, the first call simply refused to bring it in.

This is what broke both compositors. weston and niri hand EGL/GBM buffers of their own mapped
objects to syscalls before touching every byte, and the failure surfaces far away from the call
that was refused (§7.4e's `eglInitialize` on the card node answering `EGL_NOT_INITIALIZED`
is that far-away symptom, not a Mesa loader choice).

The fix is the one word the object itself should have been saying: `MappedObject::lazy_populatable`
(`src/mm/vma.rs`, default `false`), `FilePages` answering `true`, and `kernel_lazy_accessible`
asking the object for a `VmaKind::Frames` page instead of refusing every frame-backed one. The
default stays `false` for a reason that is a lock order, not a policy: a dumb buffer, a dma-buf, the
framebuffer and a shared memfd are populated by calling into the node that owns them, and the DRM
ioctl path validates a caller's array **while holding the card's lock** — a page that needed the
card to answer a fault would be a lock taken twice. A private file mapping is read from the
filesystem, which no syscall holds a lock across, which is why it is the one object allowed here.

Pin: `t-mmap-file-lazy` gained three claims — the page handed to `write(2)` is not resident
(`mincore`), the call returns the byte count, and the kernel faulted that page in to do it. Host
reference green on 7.2.11 with `MPOS_TEST_DIR` naming the directory (`/tmp` there is tmpfs, whose
fault-around window made the "not resident yet" claim false — the reference run needs a real
file-backed directory, so the program takes one from the environment rather than assuming).

### The second half: the page is brought in *before* the copy, not under the filesystem's borrow

The admission rule above is necessary and not sufficient, and the aarch64 sweep is what said so:
`t-mmap-file-lazy` did not answer `EFAULT` there, it panicked —

```
KERNEL PANIC: panicked at src/vfs/ext4/mod.rs:558:55:
RefCell already borrowed
```

The copy that follows `buffer_ok` runs **inside the filesystem's own borrows**: `ext4`'s
`write_at`/`read_at` hold the block cache's `RefCell` across the transfer (`ensure_block`'s
`critical_section` borrow is live when the device is asked for the block). A page whose populate
re-enters `ext4` therefore meets the borrow it is already holding. `EFAULT` was the gentler face of
the same defect — aarch64 answered it lazily where x86_64's cache happened to be warm.

So `kernel_lazy_accessible` now *does* the work rather than granting permission for someone else to
fault: it reads the VMA under one `with_table`, drops that borrow, and for a page whose object says
`lazy_populatable` calls `populate_user_page_at` — `populate_in` with the table taken again — before
the caller's copy starts. Anonymous pages are left to the copy's own fault (a frame, no filesystem),
which is the state they were in before this item and costs the fast path nothing.

### 10.7a The loader's image read asked the device for one block per page

`execve` of the guest image's 21 753 664-byte static `rustup` spent almost all of
its kernel time in `map_image`'s per-page read: 4 641 pages, one `read_at` of
4 KiB each, and `read_at`'s own request width is the caller's
(`want = div_ceil(len, block) = 1`). Measured with a four-phase timer inside
`map_image` (`build/scratch/diag-mk/load.rs`; the instrument was reverted):

| phase, 4 641 pages | before | after |
|---|---|---|
| alloc frames | 12 ms | 3 ms |
| zero the frame | 16 ms | 7 ms |
| **read the page's bytes** | **617–698 ms** | **383–443 ms** |
| map (read + page tables) | 624–705 ms | 385–445 ms |
| whole `execve` (`execdone`) | 641–715 ms | 395–456 ms |

The change: a whole-block demand at a block boundary that **continues the last
read through the same handle** now asks for a device run (16 blocks, 64 KiB,
`RUN_BLOCKS`), while a read that does not continue the previous one still asks
for exactly its own blocks - so a random reader's device traffic is unchanged
(the sequential test is `Ext4Ino::read_end`, an `AtomicU64` the read updates).
The counterfactual for the exec number is the same timer on the pre-change
kernel, quoted above; the regression check is the 64 KiB-chunk sequential read
that the same probe measures, **584 ms vs 616 ms before**, i.e. unchanged within
the run-to-run spread.

One refused variant is worth keeping: raising `RUN_BLOCKS` 16 → 32 (128 KiB
requests - the device's own `BLK_MAX_TRANSFER`) made the same exec **slower**
(`read=560 ms map=562 ms`), so the width is left where the read-measurement put
it. This is also why the remaining cost is not a cache tuning question: with
~290 requests for 21 MB the walls are per-request latency (~1.3 ms), and the
next step would be a block-layer bulk read (one park per transfer, more than
128 KiB), not a wider run.

### 10.7b A write costs a millisecond, and that is what an install spends its hour on

`rustup toolchain install` completed correctly (a full stable toolchain in the
guest, `rustc --version` in 4 s - `docs/notes/` §8.0.21) but its *command* never
returned inside 2 300 s. The question was where the seconds go, and a probe
(`build/scratch/wio/w.c`, `musl-gcc -static -O1`) answers it by writing the same
bytes to tmpfs and to the ext4 root, and then by creating many small files:

| case | tmpfs `/tmp` | **ext4 `/`** | host, same probe |
|---|---|---|---|
| 32 MB, 4 KiB writes | 242 ms | **8 573 ms** | ~17 ms |
| 32 MB, 64 KiB writes | 26 ms | **6 278 ms** | ~10 ms |
| 500 files × 2 KiB (create+write+close) | 35 ms | **1 195 ms** | ~1 ms |

Readings, with the arithmetic spelled out because that is where the answer is:

* ext4 write throughput is **3.7 MB/s** at 4 KiB and **5.1 MB/s** at 64 KiB, so
  8 192 four-KiB writes cost 1.05 ms each and 512 sixty-four-KiB writes cost
  12.3 ms each - the cost tracks the **bytes**, not the request count, which is
  why widening the request from 4 KiB to 64 KiB buys only 1.4× and not 16×.
* a small file costs **2.4 ms** all in (create + 2 KiB write + close), against
  ~2 µs on the host: three orders of magnitude, and the dominant term of an
  unpack, which is tens of thousands of small files.
* tmpfs is fast in both shapes (26-242 ms, 35 ms for 500 files), so this is the
  **block layer and ext4's write path**, not the syscall path or the page cache.

That is enough to explain the hour without a second instrument: a Rust component
is tens of megabytes and thousands of files, so at 4-5 MB/s plus 2.4 ms per file
each component is minutes, and there are six. It is also consistent with the read
side's measurement (§10.7a: one block per request, ~1.3 ms of latency at 64 KiB).

**What the next change should be is therefore named and not guessed**: a
sequential *write* should ask the device for a run, the way `1002f7f` made a
sequential read do (`Ext4Ino::read_end`'s trick, on the write side, with the same
before/after measurement above as the comparison), and the per-file cost needs
its own reading before anything is designed - three metadata writes at ~0.8 ms
each would be the shape, and if it is the write-back of the directory entry that
dominates, batching *that* is the change and not the file's data.

Nothing here is changed yet: the numbers are the record, and the acceptance's
remaining gap (`the command does not return in 2300 s`) is a throughput item
rather than a correctness one.

#### §10.7b's second reading: it is the metadata, not the data

The same question asked per operation (`build/scratch/wcost/c.c`: 300 of each on the
ext4 root and on tmpfs, host numbers from the same probe):

| operation | **ext4 `/`** | tmpfs `/tmp` | host ext4 |
|---|---|---|---|
| `mkdir` | **1 917 µs** | 41 µs | 6 µs |
| `create` + `close` | **1 324 µs** | 139 µs | 8 µs |
| `rmdir` | **1 135 µs** | 54 µs | 2 µs |
| `unlink` | **875 µs** | 58 µs | 2 µs |
| `write(2 KiB)` into an open fd | **601 µs** | 61 µs | — |
| `open` + `read` + `close` (2 KiB) | 274 µs | 52 µs | 2 µs |
| `stat` of an existing file | 55 µs | 32 µs | 1 µs |
| `fsync` (one, after 300 writes) | 36 µs | 200 µs | — |

So the cost of an unpack is **its metadata traffic**: a `mkdir` is 1.9 ms and a
`create` 1.3 ms, each of which is several 4 KiB block writes at the ~0.5-1 ms per
write §10.7b measured (the new inode's table block, the directory's block, the
inode bitmap, the group descriptor, and the superblock's free counts), while
`stat` - no write - is 55 µs. `fsync` costing 36 µs *after* 300 writes is the
tell that the writes were not held: everything reached the device one call at a
time.

Two consequences for the next change, and one thing it must not be:

* batching a **sequential data write** into a run (the change §10.7b named) buys
  at most the `write(2 KiB)` line's 601 µs of the ~2.4 ms a file costs;
* the bulk is **metadata**: the change with the room is to stop writing each of
  those blocks synchronously per call - cache the inode table / bitmap / group
  descriptor blocks and flush them on a boundary (a `sync`, an `fsync`, or a
  count), which is what a journal or Linux's write-back does and what this
  filesystem has neither of;
* and it is *not* a request-width question: widening 4 KiB to 64 KiB moved the
  data path 1.4x (§10.7b), so a wider run cannot touch a 1.9 ms `mkdir` that is
  four separate blocks.

#### §10.7b's arithmetic, from the code: a `create` is five or six block writes

The measured 1 324 µs for `create`+`close` is not a mystery once the write calls
are counted (`src/vfs/ext4/{mod,alloc}.rs`):

| # | what | where |
|---|---|---|
| 1 | the inode bitmap block | `alloc_inode` → `update_block(group.inode_bitmap)` |
| 2 | the group descriptor block (free counts) | `alloc_inode` → `bump_free(g, 0, -1)` |
| 3 | the superblock (the same two counts, u32 shape) | `bump_free`'s second `update_block` |
| 4 | the new inode's inode-table block | `alloc_inode` → `update_block(block)` |
| 5 | the directory's data block (the new entry) | `dir_try_insert` |
| 6 | the parent directory's inode-table block | `write_inode(parent)` |

Six blocks at the ~0.5-1 ms per 4 KiB write §10.7b measured is 1.3 ms, which is
the measurement. `mkdir` adds the new directory's own block plus its inode, which
is why it is the slowest of the set at 1.9 ms - and `stat`, with none, is 55 µs.

That also says what the change has to be, in the repo's terms: **the cure is not a
wider request and not a batched data run** - it is that these six blocks must not
each reach the device inside their own syscall. Either a dirty-block cache flushed
on a boundary (`sync`/`fsync`/a count) - Linux's write-back - or a journal that
makes the group identical to the write set. Both are design changes with crash
semantics to name (`docs/notes/03-filesystem.md` is where that record belongs
before any code moves), and the two tables above are their before/after.

**The instrument that pins it** now exists in the host suite:
`vfs::ext4::tests::a_create_costs_this_many_device_writes` mounts the fixture on a
`blk::Counted` device and asserts the count one `create` costs. It first measured
**seven**, not the six the walk of the code predicted above - which is the
argument for an instrument over a reading: the walk counted `alloc_inode`'s four,
the directory block and the parent's inode, and the device saw one more. That one
is **`create`'s own stamp of the new inode's header** (`write_inode(child)` right
after `alloc_inode`), so four plus the directory block plus the parent plus the
child is seven.

**The seventh write is gone (measured 2026-11-24).** The seven included the same
inode-table block twice: `alloc_inode` zeroed the new record as one device write,
and `new_inode` then stored the child's header as another. Neither was wrong on
its own - the zeroing is what keeps a recycled number's extra area (xattrs, the
preserved tail) from surviving into the new incarnation - but they were one block
edit split in two. `new_inode` now calls `write_new_inode`, which zeroes the whole
on-disk record and stores the header and its checksum under one `update_block`,
and the instrument measures **six**:

```
MEASURED create cost 6
```

Nothing else changed: the write-through design and the on-disk result *after* the
call are the same, and the extra area is still zeroed (the fresh edit does it, in
the block that carries the header). The window inside the call is one device
write shorter, and a crash inside it would leave the new slot's previous
incarnation where the old path had already zeroed it - both are the
bitmap-set-but-header-unwritten state, and neither is a state a `create` returns
in. The bound is a ratchet, now six, so a
change that raises the amplification fails there and the cache that lowers it
lowers the constant in the same commit. What remains of item 342 is the other six
blocks - the bitmap, the two count blocks, the directory block, the parent's
inode and the child's - still reaching the device one call at a time. The
dirty-block cache is that change, and `docs/notes/03-filesystem.md` is where its
crash semantics are recorded before it moves.
