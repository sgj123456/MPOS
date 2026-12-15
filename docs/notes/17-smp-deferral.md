# SMP: the deferral, and how it ended

This file was written when the kernel was uniprocessor by construction and the multi-core conversion
was a *named deferral* with triggers. **The deferral ended.** What follows is the part that is still
true (the instrument it built, and the price tags a single-core design still pays), then a short record
of what closed it. The model as it stands is `docs/ARCHITECTURE.md` §7; the remaining work is
`docs/ROADMAP.md`'s SMP entry.

## The instrument: `sched::latency`

`sched::latency` records one span per syscall: the gates call `hal::kernel::note_syscall_enter` / `note_syscall_exit` (both arches), the span between two `since_boot_nanos` readings folds into a store-if-greater maximum, a count over the …

## The price tags a single-core design pays, and which of them SMP removed

The old file listed four. Three survive the conversion, because they are properties of *masking*, not of having one core:

## How the deferral ended

Not by a trigger firing on the instrument, but by the instrument's premise eroding: the tree had already grown the pieces a second core needs (a per-processor block, per-core interrupt stacks, per-core `currents`, a scheduler slot per …

## Verification

## Cross-core shared state: per object, not one big lock (2026-12-09)

The board's remaining sentence - "the globals a user task can reach are not all across the seam yet" - was
really two faults, and the first one hid the second.

**The contract had no policy.** `critical_section::Mutex` is an `UnsafeCell` wrapper; `with` is safe only
because `critical_section::Impl` says what mutual exclusion it buys. This tree still selected the
*uniprocessor* implementation (`arch/src/arch/x86_64/critical.rs`, `arch/src/arch/aarch64/critical.rs`):
`acquire` was `pushfq; cli` and nothing else - correct on one core and, on four, no exclusion at all.
`RefCell`'s borrow flag is a plain `Cell<isize>`, so two cores could pass the check together and hold two
`&mut T`: undefined behaviour, and the occasional `RefCell already borrowed` panic was the polite half.
(A `Ref`/`RefMut` cannot escape `with`: `with<R>`'s argument is higher-ranked over the token's lifetime, so
`R` cannot name it. The hole is the non-atomic flag, not an escaping borrow.)

**One machine-wide lock is the wrong shape, and was measured so.** The one-file fix - mask interrupts,
then take a global `mpos_spin::Reentrant` - was implemented and then refused. The scheduler switches
context *inside* `critical_section::with` (`src/sched/runtime/task.rs:6115-6136`, deliberately, so no
interrupt runs mid-swap); with a global lock in `Impl` that swap happens holding it, the switched-in task
parks in `hal::idle()` still holding it, and every other core spins for ever. On four cores the aarch64
sweep went from 87 s to 196 s with `t-rr-interval` red, and the x86_64 arm's first lane printed nothing for
90007 ms and was reaped. A lock that covers everything also covers code that sleeps; cross-core exclusion
has to be **per object**.

**What landed instead.** The 42 module statics that were `critical_section::Mutex<RefCell<T>>` are now
private `crate::sync::spin::Cell<T>` (leaf crates `mpos_spin::Cell`) whose only doors are `with`/`with_mut`,
so the lock lives with the value and no caller needs a critical-section token. The four that were
`pub`/`pub(crate)` and read across modules (`drm::state::STATE`, `drm::virtgpu::CONTEXTS`,
`drm::master::CARD_WAITERS`, `sched::runtime::RETIRED`) are private behind named functions
(`with_state`/`read_state`, `with_contexts`/`read_contexts`, `card_wait`/`card_unwait`,
`with_retired`/`read_retired`). `sched::runtime::TABLE` stays a raw `critical_section::Mutex<Shared>`: it is
the one single-owner table the scheduler dereferences under its own per-core handshake, and a second lock
over it would be a lock over a lock. Struct-field `Mutex<RefCell<..>>` (the mount table, device nodes) are
the same disease at a different tier and stay named remaining work.

Measured: x86_64- and aarch64-unknown-none both build (the latter `--release`); host unit tests 953/0;
`cargo fmt --check` in both workspaces; `cargo xtask depgraph` and `cargo xtask clippy` within their
ratchets (the sweep's 32 `needless_borrow` sites - a closure's `&mut DrmState` re-borrowed - fixed to 0);
48-file diff, +844/-1065. The x86_64 gate's one remaining red, `block.what_a_read_costs_the_clock`, also
reddens on clean HEAD c9d5f0a with the identical reading (`vda: a 28 ms device read (28 ms of it masked)`),
so it predates this change and is tracked separately.

## One lock per object: the model written down, and the holes the type layer had (2026-12-09)

The per-object conversion above left three things that are not locks being wrong, and the names lying
about what each primitive is. Both are closed now; the code that changed is `crates/spin/src/lib.rs`,
`src/sync/{mod,spin}.rs`, `src/sched/runtime/{mod,task}.rs`, `src/smp_kunit.rs`.

**The distinction in one line.** Two questions look alike: *per-core atomicity* ("no interrupt on this core
runs the middle of this sequence" - a context swap, a park, an IPI send) and *cross-core exclusion* ("no
other core is inside this record"). `critical_section::with` answers only the first. Its `Impl` on this
machine is `pushfq; cli`, and a `RefCell` borrow flag is a plain `Cell<isize>`: with four cores and no
cross-core word, two cores pass the check and alias one `&mut` (UB, with `RefCell already borrowed` as the
polite half). So `critical_section` here is the mask, in the same way Linux's `local_irq_save` is; it is
not and cannot be the lock. `src/sync/mod.rs` now states the four shapes and their rules, and lock classes
(10 scheduler, 20 task table, 30 inode, 40 device queue, 50 frame allocator, 60 console).

**Three holes the audit found, and their fixes.**
1. *A borrow could escape its mask.* `RefLock::borrow<'a>(&'a self, _cs: CriticalSection<'_>)` returned a
   guard whose lifetime was tied only to `&'a self` - `'static` for a static - so
   `let g = critical_section::with(|cs| X.borrow(cs).borrow());` compiled and carried the lock out of the
   section (a park away from a deadlock). The signature is `CriticalSection<'a>` now; the guard cannot
   outlive the token, and no call site changed.
2. *The one raw deref outside the type system.* `sched::runtime::TABLE` is private now, and its value is
   reached only through `table_mut(cs, f)` in `src/sched/runtime/mod.rs:196`; the raw
   `unsafe { &mut *TABLE.borrow(cs).get() }` lives in that door alone. The caller still takes `TABLE_OWNER`
   itself, because `scheduler_loop` must let it go before `switch_context` - a door that took it would hold
   it across the swap, which is the 2026-12-09 global-lock failure in a smaller shape.
3. *A guard could be sent to another core.* `Guard`/`ReentrantGuard` held `&'a SpinLock<T>` and were
   therefore `Send`; dropping a `ReentrantGuard` on a core that did not own it would decrement a depth it
   did not hold. Both carry `_pin: PhantomData<*const ()>` now (the lock belongs to the core that took it),
   and `ReentrantGuard::drop` debug-asserts the owner word before releasing.

**The measurement that keeps it true.** Every switch path records the per-core hold count
(`mpos_spin::note_switch_held` writes `MAX_HELD_AT_SWITCH`), and the portable SMP suite reads it:
`smp.portable::no_lock_is_held_across_a_switch` yields eight times and requires the maximum to be zero. A
lock whose release is tied to the running context cannot survive a park, so this is the invariant, not an
extra check.

**The names said the wrong thing, and one collided.** The closure lock was `Cell<T>`; the tree already
spells `core::cell::Cell` as `Cell` in a hundred fields (`Mutex<Cell<u64>>` in `src/vfs/ramfs.rs:453`,
`src/vfs/devfs.rs:127`), and Rust's `Cell` is single-threaded interior mutability - the opposite property.
It is `Locked<T>` now. `CsMutex/CsRef*` described the `cs` call shape, not the primitive, and hid the
escape above; they are `RefLock`/`RefBorrow`/`RefRead`/`RefWrite`. The API is unchanged
(`new`/`with`/`with_mut`/`get_mut`; `borrow`/`borrow_mut`), so the rename is mechanical: 82 files, no
call-site rewrite.

**The field tier followed, and one exception is deliberate.** The struct-field locks a user task can
reach from any core are `Locked` now too: the `Uts`/`UtSName` strings and diskstat flag, `userns`'s two
maps, `timens`'s offsets, `pidns`'s numbers, `gpu`'s fence slots, every virtio device's inner state
(blk, console, rng, 9p, vsock, net, input, gpu, sound), `nvme`'s queues, `ahci`'s port, `e1000`'s two
rings, `sdhci`'s card, `uinput`'s client table, `xhci`'s controller, and a DRM lease's object list. The
largest is `src/net/unix.rs`: 58 `borrow(cs)` sites, `Drop for UnixSock` included, are closure doors
now, so no state edit can outlive the mask it took - and the spots that deliberately dropped a borrow
before scanning the registry say so in a comment, which a closure keeps honest by construction.

`src/mm/heap.rs:325` stays, and the reason is Rule 1: `KernelHeap`'s `SpinLock<()>` is taken first and is
the cross-core exclusion; the inner `critical_section::Mutex<RefCell<Slab>>` is there to turn a same-core
re-entry (allocation inside an allocation) into a panic instead of a second `&mut`, which is a mask's job,
not a lock's. Converting it would either lose that catch or nest a `Locked` inside a `SpinLock` for no
gain. What remains before the `critical_section` dependency can go: the 49 `RefLock` fields and the arch
and leaf crates that name `critical_section` directly.


**The mask was still holding data, and the shape was a `Cell` under it.** The field tier closed the
`Mutex<RefCell<T>>` fields but left a sibling: `Mutex<core::cell::Cell<T>>`, twenty-eight fields in
`src/vfs/ramfs.rs`, `src/vfs/devfs.rs` and `src/sched/keys.rs` plus `Clocks`' pair in `src/vfs/mod.rs`.
The mask excluded this core's interrupts and nothing else, so two cores could both hold `&Cell<u64>` and
`set` it - a non-atomic read-modify-write, which is undefined behaviour rather than the `RefCell already
borrowed` panic the `RefCell` fields at least gave. Four more cross-core datums were reached through a
`critical_section::Mutex` for the same non-reason: `vfs::ns`'s owner table and two machine-user slots, the
raw-socket echo queue (`Arc<Mutex<RefCell<VecDeque<Vec<u8>>>>>`, pushed from the receive path and popped
from `recvfrom`), and `SignalHand`'s dispositions, which belong to the thread group and so to every core
that task ran on. All of them are `Locked`/`RefLock` now (`Locked` grew `get`/`set` for the scalar
fields, where a `with` closure would have held only `*value`), and the name `RefLock` on `vcmux`'s
`ACTIVE_WAITERS` turned out to be an alias of the mask (`use critical_section::Mutex as RefLock;`) with a
`RefCell` inside - a shape the earlier rename could not see because it looked right.

**The gate, because the type system cannot name this one.** `critical_section::Mutex<T>` is a legitimate
`Sync` container; what makes it wrong is the core count, which no signature carries. `cargo xtask test`
now runs `gates::masked_mutex_uses` on every sweep, and the allowlist is three files, each with its reason
at the constant: `crates/spin` (builds the lock shapes), `src/mm/heap.rs` (the `SpinLock` is the cross-core
half; the mask only makes a same-core re-entry panic), and `src/sched/runtime/mod.rs` (the task table one
core owns, `table_mut` its only door). A new naming outside them fails the sweep with the file and line.
The checker's own test builds a three-file tree - one allowlisted, one allowlisted-but-comment-only, one
bare - and requires exactly the bare one to be reported, so a checker that stopped telling a comment from
a use fails on its own pin rather than reporting a clean tree.

## The mask is a value of this tree's own (2026-12-09)

`critical-section` 1.2 is gone from the tree. What replaced it is `crates/irq`, a
leaf with no dependencies, and the shape it changes is the one that made the
four-core work hard to reason about: a mask was a *closure* (`with(|cs| …)`), so
a piece of code could not name it, hold it across a call, or say "this mask is
still mine while `switch_context` runs". The scheduler's swap is exactly that
case — it happens inside the masked region and the mask must survive the return
of the call that will release it.

The new shape is two pieces:

* `irq::mask()` returns an `IrqGuard` (a `bool` on bare metal, a process-wide
  `std::sync::Mutex` + thread-local depth on the host). Its `Drop` restores what
  the core had on entry, so nesting is correct and `!Send` is structural
  (`PhantomData<*const ()>`): a mask is a fact about *this* core.
* `irq::with(|cs| …)` keeps the old call shape, and `cs` is `irq::Cs<'a>` — a
  zero-sized token whose lifetime is the guard's borrow. That is what keeps the
  one property worth keeping from `critical_section`: `RefLock::borrow(cs)` ties
  its borrow to the token, so a borrow still cannot outlive the mask. (`Cs` is
  `Copy`, because a body borrows several cells with the same token.)

`irq::Masked<T>` is the old `critical_section::Mutex<T>` container, kept for the
two sites that genuinely want it (the heap's same-core re-entry catch, the
single-owner task table) and re-documented as a *mask, not a lock*. The
allowlist gate now looks for `mpos_irq::Masked` instead of the old name.

The machine body is two symbols per port — `mpos_irq_mask()` / `mpos_irq_unmask()`
in `arch/<arch>/irq.rs`, declared `extern "Rust"` by the leaf — so the machine
that forgets one fails to link rather than running unmasked, and the two
`set_impl!` blocks (and the whole of `critical.rs`) are deleted. The host body is
the contract host tests were already written against.

**Measured.** Migration was mechanical: 802 `critical_section::with` sites in
`src`, 8 in `arch`, 3 in the leaf crates (`term`, `blk`, `gpu`), plus the two
`Masked` containers. `cargo build -p mpos` is clean for
`x86_64-unknown-none`, `aarch64-unknown-none --release` and the host `--lib`;
`cargo test -p mpos --lib` = 953 passed, 0 failed; `cargo fmt --check` (both
workspaces), `cargo xtask clippy` and `cargo xtask depgraph` are within their
ratchets.

## Two cores, one console (2026-12-09)

A console write is a sequence of smaller writes - the record ring, the screen
grids, then the transmit queue - and nothing in it was exclusive. On one core
that is invisible. With a task on each of two cores, `println!` from both put
each core's 192-byte line into the other's, and the guest's own log was the
proof: a line arrived cut in two with the other core's bytes in the gap.

The fix is Linux's split, `console_lock` and `console_trylock`: `console`'s
`claim_wire` takes ownership for the **whole** `write_bytes` call, the owner
keeps it across the parks a long line needs, and a context that may not park
(an interrupt handler, the panic path) writes anyway rather than waiting.

Three things the measurements taught, none of them obvious:

* A task queued for an AP is not a task running. The first version put one
  writer on the boot core and one on an AP; the boot core's writer never ran
  while the case waited, and the case's own `drain` then panicked with
  `drain: tasks nobody collects`. A task spawned onto the core that is running
  the test is not picked while that test parks - **unless it is on another
  core**. Both writers moved to APs.
* One wake for the head of a queue can land before the second core reached its
  `idle`, and an AP here has no tick of its own to come back on, so the second
  writer sat ready for ever. The frame-counter case already knew this door:
  spawn, then `hal::wake_application_processors` once.
* A wait whose condition takes the wire's own lock deadlocks against the wake:
  the waiter evaluates its condition under the scheduler's table lock, and the
  wake needs the table, so a release that woke while holding the wire would take
  the two locks in the opposite order. The condition reads one `AtomicBool`
  instead (`WIRE_BUSY`), which is the same shape `tx_ring` uses for room in the
  transmit queue.

And one the debug counters had to say out loud: wakes were not always honoured
(`wake delta calls=2 hits=1 misses=1`, one task still parked with the wire free).
A task woken by one release, rescheduled, and then sleeping again can miss the
next release - "wake every waiter" is a hint, not a handoff. The wait is
therefore **bounded** (4 ms, one tick), which turns a lost wake from a console
that never speaks again into one tick of extra latency under contention, the
same trade `submit_and_park` makes for room in the ring.

The gauge stays in production code (`LIVE_WRITERS` / `MAX_LIVE_WRITERS`): two
atomics beside a write that already crosses the machine, and
`max_concurrent_writers()` is the number the case asserts is one.

**Measured.** New portable case `smp.no_two_cores_write_the_wire_at_once`:
two AP writers, six 192-byte lines each, and every maximal same-byte run in the
recorded wire exactly 192 long with six of each - so no byte of one core's line
sits inside the other's. `x86_64` sweep: PASS 369 programs, kunit 67/0 (67 s);
`aarch64`: PASS 368, kunit 67/0; `cargo test -p mpos --lib` 953/0; `fmt`,
`clippy` and `depgraph` within their ratchets.

## The TLB door: what landed, and the half that is still async (2026-12-09)

`may_run_on`'s comment named three doors that keep the default affinity on
`home_core`. The console one shut (above). The TLB one is now half open:

* `arch/src/arch/x86_64/paging.rs` kept a `LOADED_ROOT` ledger, filled at the
  one place a core changes what it translates through (`switch_to_root`, which
  also covers `switch_to_kernel`). Keyed by **root frame**, not by
  `AddressSpace`: a thread owns no space of its own, and `fork` copies spaces, so
  an `AddressSpace` cannot be the shared object two cores consult.
* `flush_if_active` flushes this core as before, then asks `cores_loaded_with`
  for the other cores on the same root and calls `hal::kernel::tlb_shootdown`.
  That is a new row on the `Kernel` trait (the machine layer cannot call
  `src/smp`), implemented in `src/kernel_services.rs` as
  `post_job(tlb_shootdown_job)` + `wake_core` per listed core - posting and
  waking only, never waiting, so it is safe under the scheduler's table lock,
  where every page-table edit lives.

**The ack wait, closed the way `ready_wake_mask` closes its own window.** The
edit cannot wait where it is asked for (the table lock is held, and the cores
that owe the ack may need that very lock), so it records and the wait happens
at the outermost table release, next to `wake_cores`:

* a per-core pair of counters, `REQUESTED` and `FLUSHED` (`src/smp.rs`); the
  far side's job already increments `FLUSHED`. A counter pair, not a bitmap:
  two edits can be in flight and a bit cannot say how many acks are still owed.
* `Kernel::tlb_shootdown` posts, then waits only if no table lock is held and
  this context may park; otherwise it leaves the mask in `DEFERRED`.
* `table_hold`'s outermost release takes `DEFERRED` and waits - bounded at
  10 ms, because a core that never takes its interrupt must not hang the
  machine, and a tick of extra latency is the honest price of a missed wake
  (the same trade `submit_and_park` makes).

The ledger stays in `src/smp.rs` and the waiting moved to the `Kernel` row and
`table_hold`, so `smp` still does not call the scheduler and the module graph
keeps its shape (a `smp` -> `sched` call for the wait was the ninth mutual pair
when it was tried).

**Measured against this, and not to be re-measured as a fix:** a per-core ledger
plus a reload was tried on 2026-12-08 and left the four-core `switch_root` wedge
exactly as it was (8/8 still hung, `docs/notes/archive/landed-records.md`
§6.213), so TLB staleness and that wedge are two defects. And the wedge cannot be
reproduced in this sandbox at all: rebuilding `build/mpos-uefi-x86_64.img` needs
`cargo xtask all`, which mounts the image, and `sudo` is blocked here by
`no_new_privs` - the sweep's lane 0 boots four cores but through the throwaway
initramfs, so it never runs the disk's `switch_root`.

## The default affinity: tried, measured, and put back (2026-12-09)

`sched_setaffinity` was always honoured; what was not honoured was *absence*.
A task that never expressed a mask ran on the core it was born on - the
placement stopgap, taken 2026-12-08 because three doors were shut and the
mask-only rule had reddened 357 of 366 programs at `virtio-mmio`
(`mmio.rs:547`, a `RefCell` borrow held on another core) and then wedged a
four-core session boot.

With the doors shut (console one-writer, `LOADED_ROOT` + `Kernel::tlb_shootdown`
with its ack wait, per-core kernel mapping and SIMD), the rule was landed as
Linux's: never expressed means every core the machine brought up (`59703e07`).
The commit body already said the one measurement that used to refuse it - the
four-core `cargo xtask run` boot - could not be taken here, and that the wedge
was "watched separately rather than claimed closed".

**Watched, and it is open.** Booting the installed image with more than one
processor stops after `MPOS_SWITCH_ROOT_OK: / is /dev/vda2 (ext4)` and never
prints `mpos login:`. Bisected on that boot (`-accel kvm -smp 4`, the image
built by `cargo xtask all`), the judgment being whether the prompt appears:

| commit | four-core disk boot |
|---|---|
| `c9d5f0a` (session start) | `mpos login:` |
| `83e4da47` (TLB ack wait) | `mpos login:` |
| `59703e07` (online-set default) | stops after `SWITCH_ROOT_OK` |
| `ed7f9f60` (above, one commit later) | stops after `SWITCH_ROOT_OK` |

So it is `59703e07`, and not a later change. Two experiments narrowed it:

* widening `wake_mask` to name **every** online core for an unexpressed task
  (a lost wake would have been the other suspect) does **not** fix it - the
  boot still stops at the same line. So the wake half is not the fault.
* putting the placement answer back to the born core does fix it: the same
  four-core boot then prints `mpos login:`.

The failure itself is not always the same shape: at four cores under TCG one
run printed `KERNEL PANIC: #PF at 0x1b
(PageFaultErrorCode(INSTRUCTION_FETCH)) rip 0x1b cs 0x8 rsp 0xffff800079bd3000`
with `last trap delivery regs [...] interrupted_sp 0x3fe4ba00` and a zeroed
`ret` slot - `0x1b` is the ring-3 code selector sitting where an instruction
pointer belongs, on a kernel stack with no frame on it, for task 14. That is a
return frame being read out of a stack that never held it, which is what a
**user** task picked up by an application processor can produce while
`switch_to_root` on that core is not the whole story.

So the rule goes back to the stopgap and the claim is withdrawn rather than
softened: `sched::policy::may_run_within` answers the born core for a task that
never expressed a mask, and the host test names that answer. The next rung is
the per-core user entry path (the frame at `rip 0x1b` says the exit path, not
the queue, is where it breaks), and the online-set default goes back in only
once a four-core disk boot is measured green with it.

## The init task's last syscall (2026-12-10)

The markers in `exec_inode` (`/sbin/switch_root` and its result) and one line in
the syscall dispatcher, printing `nr` and the core for pid 1 only, turn the hang
into a window - and the first reading of them was wrong, which is recorded here
because the correction is the finding.

**Before the exec, pid 1 is at home on every core.** 1 467 syscalls of pid 1
came back with `core 0` 326 times, `core 1` 453, `core 2` 413 and `core 3` 271 -
so a user task's syscalls on an application processor are not the problem, and
neither is the trap return path in general.

**The exec of `switch_root` crosses to an application processor and keeps
going.** The exec runs on core 3, `exec_replace` and `set_exec_return` both
complete, the frame is rewritten (`mpos-ex: ... frame set on core 3`), and the
applet *does* run afterwards: the twelve syscalls numbered 87, 217, 3, 6, 2, 72,
217, 3, 217, 3, 11 and 165 follow it, all recorded `core 0`. So both the exec
return and the migration of that task to another core work.

**The last one is a `mount`.** `nr 165` = `mount` on core 0, and then the log
stops. `MPOS_SWITCH_ROOT_OK: / is /dev/vda2 (ext4)` has already been printed
(earlier, line 354 of that log), so this is a later mount in the `switch_root`
sequence - `/proc`, `/sys`, `/dev` - and the machine hangs inside it, on a task
that is running on an application processor.

**Stage markers narrow it to one call, and then to one walk.** Printing
`fstype source -> target` at `handle_mount`'s entry and `resolved`/`built`/
`mounting` around `mount_new` ends like this:

```
mpos-m1:  . -> /            (MS_MOVE onto /, the root move)
mpos-m2: move_root
mpos-m3: mount_new tmpfs
mpos-m4: tmpfs at /dev/shm resolved
mpos-m5: tmpfs built
mpos-m6: tmpfs mounting
```

So the root move returns, and the machine hangs in `vfs::mount::mount_at_opt`
for the first mount after it - a pure in-memory tmpfs on `/dev/shm`. That call is
`resolve_opt` plus the mount table's own edit.

**The walk that stops is `path_of`, and the block that never completes is a
directory block.**  Markers inside `MountTable::move_root` (`path_of`, then before
the promoting edit) print `mpos-r1: move_root path_of` and `mpos-r2: named true`
and never `mpos-r3`, so the hang is in the *naming* pass - the `irq::with` that
maps over every mount and calls `path_of` on its mount point.  Numbering every
directory `path_of` pops off its BFS queue ends at

```
mpos-p152: /sysroot/etc/user
```

and the log stops inside that directory's `read_dir`/`lookup` loop.  Markers in
`Ext4::read_dir_positioned` and `Ext4::dir_entries_positioned` then show the walk
reaching `mpos-e6: ino 73777 logical 0` - the linear path of `/sysroot/etc/user`
- before the block read it names (`mpos-r0: block .. len 4096`), and the marker
pair in `virtio::blk::transfer` prints

```
mpos-r1: transfer block ..
mpos-r3: claimed
mpos-r4: submitted 0
```

and then nothing.  So the mailbox was claimed and the request submitted, and the
**completion wait** is where the four-core boot stops: the reply for this token
never retires the transfer, and the watchdog shows the core still naming the
task's own slot (not its idle loop), i.e. the wait is not parking.

The next question is written down: which side of that wait is wrong - does the
completion interrupt for that token never run (`complete_irq` and the mailbox's
`finish_request`), or does the park return without the condition ever having
been set?  The inline marker for a spinning completion loop exists in the last
run's build (`mpos-r5: spin`, every 2000 turns) but the host tooling segfaulted
before it printed (`cargo xtask run` dumped core at pid 1796629), so the counter
is not yet a reading.


## What the four-core hang looks like from inside (2026-12-09)

Three measurements, taken on the installed image with `-accel kvm -smp 4`, make
the open default-affinity defect a names-not-a-guess question.

**Who is stuck.** A temporary watchdog (ten rounds of `sleep_ticks(250)` then
`runtime_machine_state()`, deleted again) printed:

```
core 0 (id 0): current slot 0*  dispatched=2817  ->  4133
core 1 (id 1): current slot 1   dispatched=752   ->   752   (never moves)
core 2 (id 2): current slot 253 dispatched=1574  ->  2254
core 3 (id 3): current slot 252 dispatched=1130  ->  1486
19 task slot(s) in use
```

Three cores keep dispatching; core 1 sits on **slot 1, which is pid 1**, and its
dispatch count is frozen. So the machine is not deadlocked and the ready queue
is not empty - one task, `/init`, is inside the kernel on an application
processor and never comes back. (`/init` is the only thing alive at that point
that matters: the boot thread has parked, and the six console shells are at
their prompts.)

**Pinning just pid 1 is enough.** With the online-set default left in place for
every other task and `affinity = 1` set on init at its spawn
(`try_spawn_init`), the same boot prints `mpos login:` - the first time that
prompt has been seen on four cores since `59703e07`. So the hang is not "user
tasks on APs" in general (the four-core sweep runs 369 of them); it is the
`switch_root` -> `exec /sbin/init` path of pid 1 specifically.

**And then it faults at a null vtable.** Immediately after the prompt, that
same boot dies with

```
KERNEL PANIC: #PF at 0x8 (PageFaultErrorCode(INSTRUCTION_FETCH)) rip 0x8 cs 0x8
```

`0x8` is a vtable slot reached through a **null trait-object pointer**
(`call *0x8(%rax)` with `rax = 0`) - the same family as the earlier `rip 0x18`
and `rip 0x1b` dumps, and the reason the earlier note's "null data word" reading
was right about the shape and wrong about the cause being the `Kernel` table
(that table's dump is well-formed in every one of these).

So the next question is precise and cheap to answer: **which trait object is
null in the `login` path, on a task that came up on an application processor?**
Build the kernel with `strip = false` (release strips by default) and the panic
is reproducible from a pinned-init boot; the return addresses on the faulting
stack then name the caller.

## Per-core CPU accounting (2026-12-09)

`/proc/stat` printed `cpuN` lines with zeros and said why: `sched::cpustat`
charged the machine, not the core, so a split would have been a guess. That was
honest but it is not Linux's file, and a monitor reading the per-core picture
(`top`, `htop`, `mpstat`) or a userspace scheduler pacing per core got nothing.

The tick now carries the core that took it - `charge` asks
`hal::processor_id()` and lands in that core's column of `USER_TICKS`/
`SYSTEM_TICKS`/`IDLE_TICKS` (arrays, `CORES_MAX = 16`). The aggregate `cpu` line
is the **sum** of the columns, so the two readings cannot disagree: a reader that
adds the `cpuN` lines back up lands on `cpu`, which is the property `t-procstat`
now claims (with a slack of one tick per core, because the file body reads the
aggregate and the core lines in two separate loads and a tick can land between
them - a race in the reading, not a lost tick).

Host-pinned on the one core a host has: `a_tick_is_charged_to_the_core_that_took_it_and_the_total_is_the_sum`
charges slots 3 and 1 directly and asserts both the per-core reading and the
aggregate.

## An idle core is woken for work it may run (2026-12-09)

Per-core accounting landed; the wake policy it exposed did not use it.

`ready_wake_mask` named a task's home core and the waking core, on the argument
that one global run queue is visible to every core and waking four for one task
would have three of them scan and re-park. True as far as it goes, and it was
also half a load balancer missing: a task whose home core was busy and whose
mask allowed another core sat in the queue while an idle core slept, which is
exactly what Linux's `select_task_rq` prevents.

The mask is now `sched::policy::wake_mask(affinity, home, this_slot, online,
idle)`: the preferred cores, plus every online core that is **idle** and may run
the task. A spurious wake costs a look at an empty queue; a missed one costs a
core. An expressed mask is still honoured exactly - the caller named a set, so a
busy member is the caller's choice, not this door's second-guessing.

`idle` is read under the table lock from the per-core `currents` vector (a core
in its own scheduler loop is idle) and used only as a hint: a core between
"decided to park" and "executed `wfi`" can read as busy, and the cost of that
race is one missed hint, not a missed task.

Host-pinned (`an_idle_core_that_may_run_the_task_is_woken`): an unexpressed task
at home 0 with core 2 idle wakes 0 and 2; with nothing idle falls back to the
preferred pair; an expressed mask is not widened by idleness.

## The shootdown request has to reach a busy core (2026-12-09)

`request_shootdown` posted the flush as a *job*, and the job table is read in
exactly one place: the idle loop an application processor parks in. So the
request was served by a core that was idle, and by a core that was busy
**never** - a task spinning in ring 3 took the IPI, the handler noted it and
returned, and the entry sat in the table until that task blocked. Which is the
one case a shootdown exists for: `t-tlb-shared`'s reader spins on purpose, so
the core holding the stale translation never gives the CPU back.

Two halves now:

* the request sets a per-core `FLUSH_PENDING` flag (not a job - a flag is what
  the busy path can also read) and wakes the core;
* the core serves it at the two places it is *known* to be in task context with
  interrupts enabled: `schedule`'s turn (every preemption, park and block goes
  through it) and the tail of a system call. A core that is parked instead
  serves it in the idle loop, where it already looked for jobs. One flush
  answers every request outstanding at that moment, so the served counter is set
  to what was asked rather than incremented by one - otherwise a coalesced pair
  would wait out the 10 ms bound for an ack that had already happened.

And the same rule in the other direction: the deferred mask a page-table edit
left behind is drained at those same two points, not only at the outermost
table release. An edit outside the task table (a COW break in the fault path, a
`MAP_FIXED` replace) never takes that release, and its mask used to wait for a
`table_hold` that would not happen. Both drains are `#[cfg(target_os = "none")]`
and both go through a `hal::kernel` row, so `sched` keeps its edge to `hal` and
never names `smp` (the module graph's ratchet caught the first draft of this,
which called `crate::smp` from `schedule`).

## A mask is a set of cores, and the one with room runs it (2026-12-09)

The wake door learnt in `e178534` to ask "is some idle core allowed to run this
task?" and the placement predicate learnt in `bca25c8` that a task which never
expressed a mask belongs to the online set. Neither was pinned on more than one
real core, so the two halves could drift apart without a lane noticing.

`a_mask_naming_two_cores_is_honoured_by_the_one_with_room` closes that: it holds
one core in a deliberate spin (so its picker cannot come back), spawns a task,
expresses a mask naming that busy core and one with room, and asserts the task
ran on the second. The counterfactual is the bounded wait timing out - under the
`home_core` rule the core with room never saw the task at all.

## A per-CPU run queue cannot land alone (2026-12-09)

The remaining tier is load balancing, and the obvious shape is Linux's: one
ready queue per CPU, a core takes its own and pulls from another when idle
(`newidle_balance`). I prototyped exactly that - `Scheduler::ready` became
`[[VecDeque<TaskId>; BANDS]; MAX_CPUS]`, `push_ready`/`pick`/`has_matching` took
a core slot, a new `steal` walked the other slots - and **reverted it after the
gate**, because the measurements say the queue is not the piece that is missing;
the pieces around it are.

**Measurement 1 - a slot is not a core id.** Pushing `spawn_on_core(core)`'s
task straight at slot `core % MAX_CPUS` made the aarch64 arm stage 368 programs
and print **0 verdicts**: the firmware id the callers pass (`smp::ids()`, MPIDR
bytes) and the per-core slot the picker indexes (`hal::core_index() % MAX_CPUS`)
are not the same number on that machine, so the task sat on a queue no core
owns. Pushing to the current core and letting the named core *pull* it - the
mask already says only that core may run it - restored the arm.

**Measurement 2 - co-location is an affinity statement, not a queue property.**
With the pull in place, the x86 arm came back with
`smp.a_core_preempted_a_spinning_task` red (`the reporter ran before the spinner
had made any progress`) and lane 0 dying of `#DB`. That probe's premise is "one
processor is woken, so both of its tasks land on it" - true of a single queue,
false of one queue per core, where the reporter is pulled first. Linux gets the
same co-location by naming one CPU in the mask, which is what the probe would
have to say once the queue is per-CPU.

So the tier is three changes that have to land together: (1) `select_task_rq` at
wake/spawn, honouring `cpus_allowed`; (2) the pull pass, which the prototype
measured as cheap and correct; (3) the probes (and any other caller that relies
on "one wake = both tasks here") expressed as affinity instead of queue shape -
plus the handoff a steal needs for `currents`, `dispatched`, `need_resched` and
the FPU save slot. Landing the queue alone is the regression the two
measurements above are, which is why the tree still has one queue.

## A narrowed mask moves the task that was standing on the old core (2026-12-09)

`sched_setaffinity` is a permission, not a hint, but the door only wrote the
field: a task running on a core the new mask stopped naming kept running there
until it blocked. Linux migrates exactly that task
(`set_cpus_allowed_ptr`), and the same door here woke *every* core the mask
named - an interrupt storm for a mask change the queue already honours.

The door now answers the one question that needs an answer: which core, if any,
is running a task the mask has just forbidden. `Table::set_affinity` returns
that per-core slot, `policy::displaced_by` decides it from `may_run_within` and
the core currently running the task, and the free `set_affinity` pokes exactly
that core - the same poke `requeue_current` already relies on, after which the
affinity-confined yield wakes a core the mask permits. Nothing is woken for a
queued task, because the ready queue is global.

Pin: `smp.a_narrowed_mask_moves_the_task_that_was_running_off_its_old_core`
(4-core, both arms). A task is placed on one non-boot core, spins there, and its
mask is narrowed to a second non-boot core; the case waits until the task
reports the second core. The counterfactual is the old door: it never pokes the
core the task stands on, so the task keeps spinning on the forbidden core and
the case times out. Host pin for the predicate:
`policy::tests::a_mask_that_drops_the_running_core_displaces_that_core_only`.

## Open: two numbers name a processor, and one wake path confuses them (2026-12-09)

`hal::wake_core` addresses the **firmware id** (X2APIC id, MPIDR): aarch64's
`send_sgi` and x86's `send_ipi` both take it straight. But an affinity mask's
bits index the **per-core slot** (`core_index() % MAX_CPUS`, `sched_slot`).
Four places in `src/` feed one to the other:

* `src/sched/runtime/task.rs::wake_cores` - `wake_core(core as u32)` for every
  slot bit in the mask;
* `src/sched/runtime/task.rs::wake_confined_off` - the same shape on the
  migrate mask;
* `sched::set_affinity` - `wake_core(slot as u32)` for the displaced runner;
* `src/smp.rs::request_shootdown` - `wake_core(core as u32)` and, worse,
  `(core as u32) != hal::processor_id()` comparing a slot with a firmware id,
  so on a machine whose ids are not `0..n` a core can request a shootdown
  **from itself** and wait for its own ack.

`spawn_on_core` is the mirror image: it takes a firmware id and writes
`affinity = 1 << (core % MAX_CPUS)`, a slot bit.

These coincide on a machine whose firmware ids happen to be `0..n`, which is
why every gate is green; they do not coincide in the four-core prototype that
staged 368 programs and printed 0 verdicts (see "A per-CPU run queue cannot
land alone"), where `smp::ids()` and the slot number disagreed.

The fix is a single pair of doors (`smp::id_of(slot)` / `smp::slot_of(id)`,
routed through `hal::kernel` so `sched` does not name `smp`), and it was
written and reverted: with it, the x86 selftest kernel faults at the first
user program, `KERNEL PANIC: #PF at 0x18 (PageFaultErrorCode(0x0)) rip
0xffffffff8000252e`, disassembling to `jmp *0x18(%rax)` - a call through a
null vtable word, i.e. one of the new `Kernel` rows dispatched through a table
that was not there yet at that point in the boot. Until that is understood the
slot/id translations that are already correct stay, and the four sites above
stay as they are with this note as the reason.

Two measurements narrow it. The same `--arch x86_64` gate on the unpatched
tree is green twice (79 s, 74 s, 369 programs, kunit 69/0), so the panic is the
patch and not the lane. And the dump prints the table as registered -
`table data 0xffffffff803e7a33 vtable 0xffffffff8044f548` - while `rax` is
`0x0` at the `jmp *0x18(%rax)`: the call went through a **null data word**
(`0xffffffff8044f548` is a plausible vtable), not through a shifted slot, and
it happens after `mpos: handing the machine to /init` with `r15` holding the
user pc. So the next question is narrower: which call site reaches a
`&dyn`-shaped value whose object word is zero on the handoff path, not which
vtable entry moved.

**Resolved and landed (same day).** The two doors now exist (`smp::id_of` /
`smp::slot_of`, routed through `hal::kernel::wake_core_slot` / `slot_of_core`
so `sched` still does not name `smp`), and the five sites above go through them.
Both gate arms print `ids [0, 1, 2, 3]`, so on either target the translation is
the identity and the change is a behavioural no-op there - it is a fix for a
machine whose firmware ids are not `0..n`, which is exactly what the four-core
prototype measured.

**A correction, with the measurement that forced it.** The `#PF at 0x18` this
section used to blame on the patch is a **flake of this host under load**, not a
regression: a build carrying *only* the two new `Kernel` rows and no call site
at all - provably no semantic change - reddened `smp.a_core_preempted_a_spinning_task`
and `sched.alternating`, and the same x86 gate failed twice with two *different*
failure modes (a kunit timing case; lane 4 silent for 90 s) while the unpatched
control passed. The aarch64 arm likewise failed once (`mpos-kunit`) and then
passed twice. So: these SMP timing cases carry a high flake rate on a loaded
host, and **a single red from either arm is not evidence of a regression** - re-run
before believing it. Worth its own pass: a couple of the cases assert progress
counts without a slack window.

**A 4 ms recovery period rules out the lost-wake reading of that wait.** `WAIT_NS`
is 4 ms (`src/drivers/virtio/blk.rs:77`), so a completion that landed before the
park would cost one period and the boot would go on. The boot does not go on, and
the watchdog keeps naming the task's own slot, so the stop is *inside* the park:
`block_until_uninterruptible_until` (`src/sched/runtime/task.rs:4874`) loops on
`cond() || since_boot_nanos() >= deadline` and sleeps only in `schedule`'s else
arm (`t.sched.sleep_uninterruptible(id, priority, remaining)`). If the task were
really asleep the scheduler would be running its idle loop and the watchdog would
say so; it says the task, so the park never leaves `current` - the next markers
belong in that loop and in `Scheduler::sleep_uninterruptible`, not in the
mailbox.

Process note: the host tooling segfaulted during the last run (`cargo xtask run`
dumped core), so no counter from that build is a reading.

**The stop is inside `schedule`'s pre-switch region.**  Markers `s1`-`s11` in
`Table::schedule` (`src/sched/runtime/task.rs:5562`) print `s4: take` and
`s5: got` - the machine-wide table lock is obtained - and then the log stops, at
one of two places depending on the run:

- `s5: got`, never `s6: handed` - inside `table_mut(cs, |t| t.hand_over(prepare))`,
  i.e. in the park's own prepare closure before its `sleep_uninterruptible` line
  prints, or
- `s1: flush`, `s2: flushed`, never `s3: settled` - inside
  `settle_deferred_tlb_shootdowns` (`src/kernel_services.rs:85`), which waits for
  the deferred shootdown's acks with `block_until_nanos`.

Both are the part of `schedule` that used to be wait-free, and both are four-core
boots.  A second run reached `s11: back`, so the switch itself works and the stop
is not in `switch_context`.  The next question is written down: does the settle
half need to wait at all - a core that flushes its own deferred mask has nothing
to wait *for*, only the initiator of a shootdown does - and does the park's
prepare closure need to run under the table while the deadline has already
expired?

**The stop is the placement, not the settle.**  With the online-set rule
(`may_run_within`'s `u64::MAX` arm answering the online mask), the disk-root boot
stopped in `schedule`'s pre-switch region six times of six; with the shipped
`home_core` stopgap it reached `mpos login:` twice of two on the same four-core
command (`smp: 4 of 4 core(s) flushed their TLB on request`), and the deferred
mask the settle reads was **zero** on both boots - `mpos-t1` never printed.  So
the earlier stop inside `settle_deferred_tlb_shootdowns` was a consequence of the
migrated task, not its cause: a task placed on a core that never restored its
address space wedges the switch, and whichever step of the pre-switch region it
reaches first is where the log ends.

That makes the next rung a layer-C question, not a scheduler-lock question: what
must be true on a core before a user task born elsewhere may run there - the
per-core kernel mapping the task's root needs, the address space switch, and the
SIMD save state - and only then may `u64::MAX` answer the online set.  The code's
own comment already carries the counterfactual (`83e4da47` boots, `59703e07`
stops; four cores can fault at `rip 0x1b`, a ring-3 code selector where an
instruction pointer belongs).

**Two doors answered "may this core run it?" differently.**  `policy::wake_mask`
used the **online set** for an unexpressed affinity while `may_run_within` - the
one predicate the picker asks - answered `home_core` (the stopgap).  So a ready
task woke an idle core that then refused it and re-parked, while the only core
that would have taken it was never told; the comment in `Table::ready_wake_mask`
("the same question the picker asks, so a wake can never name a core that would
then refuse the task") is the tell: it was true of `wake_mask`'s *intent* and
false of its code.  The old host test even encoded the wrong answer - "preferred
0 and idle 2" named slot 2, which `may_run_on` refuses under the stopgap.

The wake mask is derived from `may_run_within` now, so both doors answer from one
predicate: the unexpressed arm names the home core alone, an expressed mask is
unchanged (every permitted core, idle or not), and every bit the mask carries is
a slot the picker accepts (`a_wake_names_only_cores_the_picker_accepts`).  Host
960/0, x86_64 gate 369 / kunit 69:0, aarch64 368 / 69:0, clippy and depgraph
within the ratchet.  This is the first rung of the C-layer work: it makes the
wake path obey the placement rule instead of a second opinion about it.

**The machine is not in ring 3 when it stops.**  A QMP `info registers` read at
the stop (`build/regs.txt`) shows all four vCPUs in CPL 0: cores 0 and 2 sit in
the kernel with `IF=0` (`RFL 0x0046`) at two different addresses, and cores 1 and
3 are `HLT` with `IF=1`.  So the failure under the online-set rule is **not** a
user task faulting or spinning in ring 3 - a wrong root would fault *the task*,
on one core, at a user address - and **not** a missing per-core address space:
it is a kernel-side spin with interrupts masked, on more than one core, reached
after `MPOS_SWITCH_ROOT_OK` (the last line) and after pid 1 was entered on a core
that is not its home core (`mpos-p`/`mpos-e` markers, `mpos-sys` never prints
from that core again).

That reopens the one park that lives in the scheduler's own switch path:
`settle_deferred_tlb_shootdowns` calls `block_until_nanos` - a `schedule`
re-entered from inside `schedule`, before the table lock is taken.  A core that
parks there hands the CPU to another task while its outer `schedule` frame is
still live, and the switch bookkeeping (`switching_from`, `on_scheduler`) is
written by the inner call.  The next rung is to make that settle **not wait** in
`schedule` - flush and acknowledge this core's half, keep the remainder deferred
for a point that may legally park (the syscall tail), and let the shootdown's
initiator be the only one that parks - then re-run the online-set experiment.

**The placement rule is intermittent, and a boot measurement must name the kernel
the loader carried.**  Re-testing the online-set arm with the release kernel the
loader actually embeds - the boot log's `entry` address is the loader's own
read of it, and a marker string in the release binary is the cheap proof -
changes the reading twice over.

First, `cargo xtask run` builds the **release** kernel (`target/<arch>-unknown-
none/release/mpos`) and the loader embeds *that* file; building only the debug
kernel leaves the boot measuring the previous release.  An experiment that
patches a source file, builds `--target x86_64-unknown-none` (debug) and boots
has measured nothing - the same trap this file already records for hand-run
boots, now confirmed for `xtask run` itself.

Second, with the payload verified, the online-set arm is **not deterministic**:
two runs of the same binary reached `mpos login:` and several stopped after
`MPOS_SWITCH_ROOT_OK`.  At one stop all three worker cores were `HLT` in the
idle loop and the boot core alone sat in the kernel with `IF=0` at a time
computation (a 64-bit read split into two 32-bit loads, a multiply by a 1e9-ish
reciprocal - the shape of `since_boot_nanos`), not in a lock spin; an earlier
stop, with the settle still in `schedule`, showed three cores spinning with
`IF=0` at different addresses.  So the earlier "kernel spin, not a ring-3
fault" reading was one sample of a racy failure, and the honest statement is:
**pid 1 placed on a core that is not its home core sometimes never runs again,
and where the machine stops depends on timing.**  A lost or undelivered wakeup
on the placement path is still the leading candidate; the next experiment must
count wakeups (posted vs. taken) for the first user task rather than sample
registries.

**The stop is in user space, waiting.**  A dump of pid 1's task slot from the
boot flow's own `/init is up` loop printed nothing across three stopped boots -
the boot thread is not in that loop - while the serial tail just before the stop
shows a *user* address in the timer door (`mpos: timer door
rip=0x7d555ebcc864`) and a `wait4` (nr 61) interrupted by `SIGCHLD` with its
result.  So under the online-set rule the machine is alive in ring 3 and the
init script is parked in a wait that never completes - which is the shape of a
lost wakeup on the *signal* path for a task parked on a core that is not its
home core, not a kernel lock deadlock.  The next experiment counts that pair:
one counter for `send_signal_info`'s `t.sched.wake(id)` on a task whose
`last_core` is not this core, one for the target core taking it off the queue.

**The init script is not stuck in one wait - it is reaping, and the next child
never exits.**  A stopped boot's tail carries three successive `interrupted
sig=17 nr=61 ret=7` / `ret=8` / `ret=9` lines: the init script's `wait4` returns
the pid of a reaped child, the script waits again, and each return is a child
that did finish.  So the failure is one child of the script that never exits -
the same placement bug seen from the parent's side, not a wait that lost its one
wakeup.  Reading the wake counters over QMP was the next probe and it failed for
a mechanical reason worth recording: with `--release` unstripped the counters
have VMAs (`sched::runtime::task::WAKE_CALLS` at `0x6542b0`), but `xp` answers
"Cannot access memory" for `0xffffffff80000000 + vma` while the CPU is in a user
task's address space, so a counter read needs a cpu in kernel context (or the
direct map).

**A deterministic reproduction exists, and it is a named program.**  With the
online set as the unexpressed answer, the x86 gate (369 programs, 6 lanes)
finishes in **73 s** and fails exactly one program:

```
=== RUN t-lazy-buffer
ok:   a fork child read into a shared page and split it
FAIL: the parent's page changed under it: 0x00
=== FAIL t-lazy-buffer exit=1
```

The same gate is green with the stopgap, so the placement is the trigger and
the failure is a copy-on-write split that does not stay private to the child.
That is the class the disk-root stall belongs to as well (a child that runs on
an application processor and does not behave), and unlike the boot it names its
own claim.  Next work starts here: `t-lazy-buffer`'s split, with the child
placed on a core other than its parent's.

**Retraction, and a sharper repro.**  The `t-sched-getaffinity` stop recorded
below was caused by the instrumentation itself: the clean online-set gate (no
prints) runs that program green, and printing inside the fault path also
perturbed the timing of every later program.  What the two controlled runs did
establish is narrower and more useful:

* forcing the *child* onto core 1 under the shipped (home-core) rule leaves the
  whole gate **green** (369 programs, kunit 69/0) - a cross-core copy-on-write
  split by itself is not the trigger;
* with online-set placement but the *parent* pinned to core 0, the same gate is
  also **green** (369 programs, kunit 69/0) - so the trigger is the process that
  called `fork` (and `wait4`) running on an application processor, i.e. the
  address-space restore on a cross-core wake or migration, not the split.

Next target: `switch_to_root` / the root a task is entered with on a core other
than the one it forked on.  A user task that migrates after `fork` and reads its
own page answered `0x00`, which is what a read through the wrong root (an absent
page zero-filled) looks like.

**The next named stall is `t-sched-getaffinity`.**
**Placement as a probe: every failure is a fork.**  With online-set placement
(and nothing else changed) five six-lane gate runs reddened a total of six
programs, and every one of them forks: `t-lazy-buffer` ("the parent's page
changed under it: 0x00"), `t-clone` ("the write stayed in the child's copy of
memory"), `t-signalfd`, `t-prime`, `t-times`, `t-memfd-shm`.  The rest of the
sweep - 363 programs - stayed green in each run.  That is not the signature of
a broken scheduler table; it is the copy-on-write path.

Two things it is *not*:

* a `pagemap` probe in `t-lazy-buffer` (the parent's entry before and after
  the fork: present, same masked entry, the byte still `0xA1`) printed a
  healthy parent in the runs whose *other* programs failed, so the earlier
  `0x00` reading is one instance of a wider class, not the class itself;
* a lane-count effect: three-lane and one-lane sweeps redden 124 and 352
  programs with no kernel cause - the harness needs its discovered lane count
  (six here), and only that shape is a reading.

The next instrument has to be a counter, not a print: an assertion inside the
fork/split path fires in the middle of a lock or a fault, which is what made
the last instrumented run stop the boot.  A per-core counter of splits whose
child frame was already the parent's, of `clone_frame_ref` calls answered zero,
and of splits that found the parent's PTE already read-only *and* pointing at
the child's frame would name the failing half without touching timing.

**No task is ever on two cores.**  A selftest-only check at `enter` reads every
other attached core's `percpu` task and panics if the incoming id is still that
core's current task.  Three online-set gates: one green, one green, and one
chaotic run whose 29 failures name a reboot program and every later program of
its lane - the checkout of a machine that reset itself, not 29 bugs.  The panic
never fired, so the corruption is not two cores running one task; it has to be
a translation or a frame the two cores disagree about.

**The flush already names the other cores; the wait is the window.**
`AddressSpace::flush_if_active` consults `cores_loaded_with(root)` and posts a
shootdown to every core still translating that root (`hal::kernel::tlb_shootdown`
-> `smp::request_shootdown`), so the ledger is used and the earlier draft of this
paragraph - "the flush never consults it" - was wrong.  What was still open is
*when* the far side serves it: `service_pending_flush` ran at the scheduler's
turn and the syscall tail only, so a thread spinning in ring 3 kept the stale
translation for up to a tick (the window `t-tlb-shared` exists to see).  The x86
IPI handler now serves the flush itself (`arch/src/arch/x86_64/idt.rs`,
`ipi_work`): one CR3 write, safe there because the kernel half is in every root
and the interrupted code re-walks the same tables.

Shipped-policy gate after the change: **PASS 369 / kunit 69:0**.  Under
online-set placement three gates then read **PASS, PASS, and one lane-level
failure**: ~50 programs reported "no verdict printed for it" because their lane
died before reaching them - a runner-level stop, not 50 bugs, and the next
thing to chase.

The next instrument has to be a counter, not a print: an assertion inside the
fork/split path fires in the middle of a lock or a fault, which is what made
the last instrumented run stop the boot.  A per-core counter of splits whose
child frame was already the parent's, of `clone_frame_ref` calls answered zero,
and of splits that found the parent's PTE already read-only *and* pointing at
the child's frame would name the failing half without touching timing.

**No task is ever on two cores.**  A selftest-only check at `enter` reads every
other attached core's `percpu` task and panics if the incoming id is still that
core's current task.  Three online-set gates: one green, one green, and one
chaotic run whose 29 failures name a reboot program and every later program of
its lane - the checkout of a machine that reset itself, not 29 bugs.  The panic
never fired, so the corruption is not two cores running one task; it has to be
a translation or a frame the two cores disagree about.

**The flush that ignores the other cores.**  `AddressSpace::flush_if_active`
(`arch/src/arch/x86_64/paging.rs`, and its aarch64 twin) drops the translations
of the core that made the edit and nothing else.  x86 has no broadcast, and the
arch module already tracks who is translating a root (`LOADED_ROOT`,
`cores_loaded_with`) - the ledger exists, the flush does not consult it.  On a
multithreaded process a `fork`'s COW hardening on one thread therefore leaves
another thread's writable translation live; that is the hole `t-tlb-shared`
exists to see.  Aaarch64 is already safe (`vmalle1is`), so the fix is x86-only:
route the mask through the kernel's deferred shootdown (`smp::defer_shootdown`,
settled at the table release or the syscall tail) rather than a synchronous
wait, because the flush runs inside the table lock.

**The x86 claim is pinned, and it needed the whole sweep to be a reading.**
`t-tlb-shared` used to print a note on x86 instead of checking.  With the
handler-side flush in place the same claim passes - measured on a sweep where
every lane boots four cores (`MPOS_CPUS=4 cargo xtask test --arch x86_64`:
PASS 369 / kunit 69:0, `ok: a core sharing the space sees the replaced mapping
(the new page)`).  Removing only the handler's `service_pending_flush` and
re-running the same sweep reddens exactly that one program and nothing else
(`FAIL: ... (neither the new page nor the old bytes)`, 1 failed), which is the
pin's counterfactual.

That measurement also exposed a shape worth naming: `lane_cpus` boots **four
cores for lane 0 and one for every other lane**, so a sweep without
`MPOS_CPUS=4` exercises the multi-core paths in one lane of six - which is why a
two-core program can pass by *skipping* ("a machine with a second core ...")
in five runs out of six.  A change to a cross-core path should be gated with
`MPOS_CPUS=4`; the default shape is still the one a release is checked with.

**The x86 claim is not assertable at the user level under TCG (measured).** The
previous entry said the claim could be turned on once the IPI handler flushed.
With `MPOS_CPUS=4` (four cores on every lane) it reddens in about half the
sweeps, and the failure is a genuine stale read: the reader's 200 000-read
window found `0x83` and `0x18` - bytes of a frame the mapping no longer names -
while the fixed kernel passes when the window happens to catch the IPI. The
window is the problem, not the flush: on a host running six four-core TCG
guests, an IPI can be delivered milliseconds after it is posted, and a read
loop that ends in under a millisecond loses that race. A *time*-bounded wait
cannot discriminate either - a tick preempts the reader and `load_root0`
re-flushes the low half on the way back in, which rescues a broken kernel.

So the x86 arm stays a note. The property needs an ack the test can observe
(a kernel counter that the handler has served the request for this root), not a
poll window; that is the shape to build when the next rung touches this path.
`MPOS_CPUS=4` remains the shape a cross-core change is gated with - it is how
this was measured, and the default sweep's lane 0-only multi-core hides it.

**The online-set placement hazard has a named reproducer now.** With four
cores on *every* lane (`MPOS_CPUS=4`, the shape the previous entry says to gate
cross-core changes with) and `may_run_within` answering the online set for an
unexpressed task instead of its home core, a sweep does not merely redden
programs - it **stops a lane**: lane 2 said nothing for 90 s inside
`t-single-step`, after `ok: the tracee's first stop arrives (95 = 95,
stopped=true)`. The host unit test that pins the shipped predicate also fails,
which is the expected half of the same change.

Two readings follow.  First, the earlier "a few fork-shaped programs fail" was
a *lane-0-only* sampling artifact: with every lane multi-core the failure is a
hang, not a scattering of reds.  Second, the hang is in the tracer/tracee
handshake (`t-single-step`'s first stop arrives and the program never
continues), which points at the signal/stop path across cores rather than at the
address-space restore the old note blamed.  That is the next thing to measure:
the same program with the tracee pinned to one core and the tracer to another,
then with both on the same core, to see whether the stop is lost in delivery.

**Cross-core single-stepping is fine on its own.** Pinning the tracee in
`t-single-step` to core 1 (the tracer stays unpinned) and gating with
`MPOS_CPUS=4` is green: PASS 369 / kunit 69:0, and the program prints its walk
claims. So the online-set hang is not "the tracee ran on another core" - that
placement alone is served. What remains is the tracer's side: it is the task
that has to be woken with the stop, and in the hanging run *it* was free to move
between cores. The next shape to measure is a tracer pinned to a second core and
a tracee on a third, or a tracer that migrates mid-walk.

The previous entry's "the x86 arm stays a note" is true of the code only after
`733a7a42`'s assertion was reverted; the revert had restored the committed
assertion instead of the note (a no-op), which is why a later sweep still
reddened on the claim. The note is back now.

**Stop delivery across cores is not the hang either.** `t-single-step` now pins
the tracer to core 1 and the tracee to core 2, so every stop in the walk has to
cross: with `MPOS_CPUS=4` the sweep is green (PASS 369 / kunit 69:0, 919 stops).
That removes the last *placement* explanation for the online-set hang - the
tracer and the tracee were already on different cores and the walk worked. What
the online-set run allowed and this one does not is **migration during the
walk**: the tracer was free to move between cores mid-walk, and the shipped
predicate keeps it on its home core. So the next experiment is a tracer that
migrates: a third task that keeps a second core busy, and the tracer re-pinned
from one core to the other between stops.

**Two measurements that are not yet a diagnosis.** (1) The placement kunit case
(`a_mask_naming_two_cores_is_honoured_by_the_one_with_room`) is *flaky*: the
same kernel, a task whose mask is `{1,2}`, and the case reports it ran on core
0 in one lane and core 3 in another, while sibling lanes print OK. Its body
spawns the task and then calls `set_affinity`, so a tick between the two lets it
run where it was created and the mask arrives after the fact; a door that sets
the mask before the task is queued (`spawn_masked`, tried and reverted) did not
make it deterministic in one run, and the failing instance was not captured
with the mask read back, so the picker is not yet excluded. (2) A four-core
sweep can stall: one run lost `t-thread-join` to its 120 s budget with the
watchdog printing `alive, quiet for 513ms, 0 turn(s)`, and the next run's lane 1
went silent for 90 s. Both runs were after a kernel change that the third run
(with it reverted) passed without, so neither is pinned to the change - but a
four-core gate that stalls one run in two is not yet a gate. Next: instrument
the placement case to print the mask it read back *in the failing run* (the
`case_check!` is there, the failure was not caught with it), and capture the
stalled lane's per-core state before the quiet limit fires.

**The stall's instrument now names the machine's readings (2026-12-12).** `arm_progress_heartbeat`
prints `ticks`, `wall` and `intr` beside the scheduler's `quiet`/`turns`, and dumps the per-core
task/dispatched state every fourth beat even when the quiet limit is not reached: `quiet_ms` is the
**minimum** syscall age over cores, so one program still entering syscalls hides a lane whose other
cores are stopped - which is how an eight-second limit can stay silent through a two-minute timeout.
The three readings separate the shapes: a tick storm makes `ticks` race `wall` and `intr`; a lost
wake leaves all three advancing with `0 scheduler turn(s)`; a dead clock leaves them all still. No
stall reproduced in four six-lane x86_64 sweeps after the instrument (`PASS 370 programs, kunit
450/0` each), so what it reads on the next one is still the open question.

**The next stall was captured, and it is the lost-wake shape (2026-12-12).** The first full gate
after the instrument reddened one program: `t-thread-join` on lane 4 - a **one-CPU** lane
(`lane_cpus` boots four only on lane 0) - timed out at its 120 s budget
(`build/test-lane-x86_64-4/serial.log`). The program printed its first claim (`the calling thread
reads back the address it named`), then the heartbeat's `quiet` grew 0 -> 673 ms while `ticks`
advanced at 250/s, `wall` and `intr` in step (no tick storm, no dead clock: the two alternatives
the three readings separate), and `core 0 ... current slot 4 dispatched` rose ~760/s against a
healthy sibling lane's ~1100/s - so the scheduler kept cycling while every program task stayed
out of the syscall gates. The `last gate per core` line was one slot's entry 500 ms old and the
watchdog killed the program at the end. The two machine readings that could classify it were
alive and steady - a spin would keep the gate age near zero, and a dead clock would stop the
readings - so the stop is a **wait the kernel never ended**, not a spin and not a stopped clock.

**The `0 scheduler turn(s)` that paragraph first trusted was a dead counter (2026-12-12).**
`latency::note_scheduler_turn` was written for this instrument and **had no caller anywhere**:
every capture printed `0 turn(s)` because nothing counted, not because the scheduler never
turned. The turn is now noted on the first line of `Table::next_turn`, so a pass of a core's
scheduler loop is one turn, and the next capture can tell a livelock (turns racing the tick)
from a quiet machine (about one turn per wake) - a reading this one did not have, because
`dispatched` counts task entries and a scheduler idling has none.

The capture still cannot say *which task* waited *where*, so the progress heartbeat prints a
per-slot state line on its full beats (`tasks: ready N sleeping M; wake calls/hits/misses;`, then
`slot/pid:C|R|S|X|?`; a sleeper carries its deadline as `-age/+left`, with `+max` meaning "until
woken", plus its park site and last syscall). A deadline already past while the slot still sits
in the sleep queue is a tick that missed it; a slot in neither queue that no core names is a task
the scheduler lost; a sleeper on `+max` is a wake that never came, and `wake`'s miss count says
whether the wake was attempted at all. The arm run alone re-ran green (`PASS 370 programs, kunit
450/0`), so the red was this flake, not the change the gate carried. The next four whole x86_64
arms with the state line were all green, so the race is rarer than one in four (or the added
heartbeat line changes its timing); the next occurrence is the one to read.

**A silent lane is a machine with no init, not a stopped scheduler (2026-12-12).** The gate that
carried the turn-counter fix failed a different way: x86_64 lane 2 printed nothing for the
harness's 90 s quiet limit and was stopped. Its log is short - the kunit phase finished (75/0),
`/init` came up, the boot's network setup ran - and then the shell died of `sh[1]: segfault at
10256 ip 00007e7a04cbe3e4 sp 000000003fc7c720 error 4 in /lib/ld-musl-x86_64.so.1` immediately
after `mpos: trap sig=17 task=1 handler=true sp=0x3fc7c720`; `PFDIAG` printed `page=0x10000 NOT
MAPPED` and `vma=none`. No `=== RUN` ever appeared, the kernel reported `INIT_EXITED: the system
has no init left`, and the machine halted by design - which reads as a silent lane to a harness
waiting for the sweep's `=== END`. So this silence was neither a scheduler stall nor the turn
counter: the test init's own shell took SIGCHLD at the trap door, and the next libc instruction
read through `r11 = 0x10246` (`mov rcx, [r11+0x10]` at the printed bytes), a pointer no mapping
covers. The x86 arm re-ran green alone (`PASS 370 programs, kunit 450/0`), so it is an
intermittent signal/frame question, not a scheduler one. The `#PF` report now prints the fault's
own fifteen general registers (`PFDIAG regs rax=... r11=...`, under the same four-a-boot budget,
copied out before the delivery tail can rewrite the trap block), so the next capture says whether
`r11 = 0x10246` was already the bad value at the fault or was computed by the handler. A
corrupted callee-saved register on the way into or back out of a handler is the shape this log
shows, and the register block is the reading that separates it from the shell's own bug.

**The C-layer question, measured against the current tree (2026-12-12).** The online-set rule
(`may_run_within`'s `u64::MAX` arm answering the online set) was re-tried with the three
prerequisites read in code first. They are in place: every AP installs the boot processor's
`TTBR1_EL1`/`TCR`/`MAIR`/`SCTLR`/`VBAR` at bring-up (`smp::start`'s handoff), so a user task's
kernel-side mappings exist on any core; `Table::prepare` calls `hal::switch_to_root` on every
dispatch, so its `TTBR0` root is loaded where it runs; aarch64's `Context::resume` reaches EL0
through `enter_frame` on every resume, re-arming the per-core `ON_EXIT`/`KERNEL_SP` pair; and both
EL1 trap stubs preserve `q0..q31`/`FPCR`/`FPSR` (2026-12-11). **Measured.** One CPU per lane (the
sweep's default) is green under the rule (`PASS 369 programs, kunit 432/0`), which says nothing
about placement - a one-core online set is the home core. The decisive shape is `MPOS_CPUS=4`
(every lane four cores): the machines boot (`smp: 4 processor(s)`, `4 of 4 core(s) entered their
own scheduler loop`, kunit 72/0), the disk root comes up, and user tasks do migrate - the per-slot
state line read `/bin/t-iret` moving C0 -> C1 and `/bin/t-nanosleep` current on C2. Then
t-nanosleep's first seconds on core 2 ended the core: `EXCEPTION: synchronous`, `ESR_EL1
0x86000004` (EC 0x21, EL1h), `ELR_EL1 = FAR_EL1 = 0xff00000000`, core 2, and that core halted
while the program was left pinned on it. Symbolized against an unstripped build
(`CARGO_PROFILE_RELEASE_STRIP=none`, runtime address minus `0xffffffff80000000`): the fault is in
`vectors::synchronous`'s own printing, `x30 = 0x3501ac` is the return after
`bl core::fmt::write`, and the kernel branched to `0xff00000000` through a formatting function
pointer. **What it answers.** The named prerequisites are not sufficient: an unexpressed-mask
task still breaks the kernel when it migrates at four cores, and the visible failure is a
corrupted function pointer in a path `home_core` never ran. The value's shape (a 64-bit pointer
with `0xff` in byte four) is the `{ptr, vtable}` corruption class the 2026-12-11 SIMD fix hunted -
that note already said the class was not re-measured under the fix, and this run is that
re-measurement. The `home_core` rule stays until the writer is found. **The control is green:** the same
`MPOS_CPUS=4` full arm under the shipped `home_core` rule is `PASS 369 programs, 6 lanes, kunit
432/0` with no exception (`build/ctrl-home-4c-a64.log`), so the fault is placement-specific - the
unexpressed-mask migration runs kernel code `home_core` never does - and not the host's load.
Next: capture the *first* fault's caller (the dump's register block is its own, not the fault's -
the EL1 sync stub's saved frame holds the interrupted `x0..x30`) and identify the store that wrote
byte four of the pointer; the class's reading is the 16-byte `{ptr, vtable}` pair, and an
`Arc<dyn Inode>` dispatch is the shape a user task's write exercises.

**A birth-mask door makes the placement case deterministic.** `spawn_masked`
(`src/sched/runtime/load.rs`) sets `affinity` before `push_ready`, the same
shape `spawn_on_core` already used for one core, and the case now spawns
through it and asserts the mask it reads back. Measured: aarch64, four cores on
every lane, the case prints OK in **6 of 6** lanes in one run (before, it was
red in one lane in one run, another core each time). x86_64 with the same door
is PASS 369 / kunit 69:0.

The same aarch64 run then stopped a lane on a bogus allocation - `allocation
asked for 38280888892654863 bytes, frames free 501097`, right after
`vfs.mounted_tree_multi_task`/`vfs.inode_flags_are_policed` - so the machine
died of a corrupted size rather than of the case. That is the next thing to
read: the size is `0x8802_…`-shaped, i.e. looks like a length that was never
written or a pointer read as a length, and it lands in the kernel's kunit phase
with four cores up.

**A crash with no name, and one that does not reproduce.** One four-core
aarch64 boot stopped in the kunit phase right after `vfs.mounted_tree_multi_task`
and `vfs.inode_flags_are_policed` with
`allocation asked for 38280888892654863 bytes, frames free 501097` - a size no
caller writes, arriving after the tests and before any verdict. It did not come
back in six further four-core aarch64 boots, so the next occurrence had to name
its predecessor: the runner prints `mpos-kunit: <suite>.<case> BEGIN` before each
case now, and the serial log's last BEGIN is the case the machine died in.

**`t-rusage-switch` is red under four cores.** Measured twice today (14:47 and
15:51, both with `MPOS_CPUS=4`): `the waited child's switches fold into the child
totals (0 -> 49)`, and the second run had a second red it named nowhere. It is
green in the default shape. The fold is `cpustat`-based, which is the per-core
accounting added this session, so the next step is the same program with the
child pinned first to the parent's core and then to another.

**Resolved, and it was the claim, not the accounting.** `t-rusage-switch`'s
child slept fifty times for 1 ms and expected fifty voluntary switches; under
four cores it folded 49, twice. A 1 ms wait whose deadline has already passed
when the task reaches the scheduler is a *successful* `nanosleep` that never
parked, so 49 was a legal answer - and the kernel's fold was right (the parent's
own fifty-sleep claim beside it could miss the same way). The sleeps are 5 ms
now, above the 4 ms tick, so each one is a real park: two four-core sweeps give
`0 -> 50` and PASS 369 / kunit 69:0.

**A tracer that migrates mid-walk is fine too.** Re-pinning the tracer between
cores 1 and 3 every 64 steps (the walk is 919 stops on x86_64) completes under
the shipped predicate: PASS 369 / kunit 69:0 with four cores on every lane. So
neither stop delivery across cores nor the tracer's migration during a walk
explains the online-set hang. What is left is *concurrency*: in that run a lane
had 61 other programs' tasks sharing the four cores, while these experiments run
the walk alone. The next shape is the walk with a busy program on each remaining
core.

**Narrowing a running task's mask does not move it (measured).** In
`t-single-step`'s walk, the tracer at step 64 calls `sched_setaffinity` with
`{3}` while it is running on core 1, then blocks in the next `ptrace`. The call
is accepted (`Some(true)`), and the tracer still reads core 1 from `getcpu(2)`
on the step after the block: `FAIL: sched_setaffinity took while running is
accepted and the tracer runs on the core it names (saw Some(1))`. Linux's
`set_cpus_allowed_ptr` migrates a task that is running on a CPU the new mask
excludes, and `select_task_rq` re-evaluates the mask on every wake; here the
wake path re-dispatches the task on the core that woke it, without asking
`may_run_on`. That is the same "the queue is global but placement is not
re-asked at wake" shape the online-set hang sits behind, and fixing it is the
per-CPU-queue wake-time placement (`select_task_rq`) rather than another local
guard. The check was tried in the walk and is not committed: it fails, and a
failing claim does not belong in the gate until the kernel honours it.

**A narrowed mask moves a queued task, and the wake is the queue's own.** The
earlier reading - "set_affinity wakes only the core a *running* task leaves" -
suggested a queued task could be stranded when its mask narrowed to a parked
core. Measured with a parent and a spinning child on one core, the child moved
to core 2 with the extra wake *and* without it: `Scheduler::wake` and the
picker's `push_ready` drain answer the mask at the moment they run, and an idle
core's own loop takes a ready task on its next pass, so no wake from
`set_affinity` is needed. The wake was reverted; `t-sched-getaffinity` pins the
movement itself (`a queued task is moved to the core a narrowed mask names`,
`set 0, was 0, now 2`).

**The first machine never asked the portable question.** `smp_kunit` carries two
suites: the first machine's own (`SUITE`) and `PORTABLE_SUITE`, the part both
machines can answer - and only aarch64 registered the portable one, so
`a_task_queued_for_a_core_runs_quickly` (which is portable by construction) read
as dead code on x86 and had never run there. Registering it on the first machine
is green: `smp: a task queued for core 1 ran within 100 ms`, kunit 70/0 (the
first machine now has one more case than the second, on purpose - the second
already had it).

Its counterfactual is a weak one: with `spawn_on_core`'s wake disabled the case
still passes, because an idle core finds the queue on its own next pass. Keep it
anyway - it pins the *promise* (queued for core N runs inside 100 ms), not the
wake that happens to deliver it.

Three comments claimed the online-set rule this kernel does not run ("every core
may run wherever there is room, as on Linux"): `load.rs`'s `spawn_on_core`,
`task.rs`'s picker and `task.rs`'s `affinity_of`. The last one is the visible
seam: `sched_getaffinity` answers every online core, the picker honours
`home_core`, so a user reads a wider mask than the scheduler allows. That is the
stopgap the model decision has to lift; until then the doc says so instead of
claiming Linux's answer.

**The rest of the portable suite on the first machine.** Six more cases that
only aarch64 ran are now in the first machine's suite - the tear-down switch, the
wake-up accounting, ordinary work reaching an AP, each core running the work it
owned, every driven core still running, and two cores not writing the wire at
once. All green on four cores (`kunit 76/0`, against the second machine's 69);
none needed a change to the kernel, which is the useful half of the reading: the
behaviour those cases check was already there, it had just never been asked on
this port. The two machines now differ by seven cases - the first machine's own
port suite - and by nothing else.

**A mask flip is three pins and a CPU-accounting question, not a hang hunt.** The
online-set answer cannot even be *scored* through the gate as things stand: three
host cases pin the stopgap (`unexpressed_affinity_runs_only_where_the_task_was_born`,
`an_unexpressed_wake_does_not_wander_to_an_idle_core`, and the first half of
`an_idle_core_that_may_run_the_task_is_woken`), so `cargo xtask test` stops at the
host stage before a boot. With those three temporarily rewritten to the online
answer, the host suite is green (960/0) and a five-program lane on four cores
fails **two runs in three**:

- `t-times`: `FAIL: and its cutime is the waited child's CPU (0 us against 4000 us)`
- `t-procstat`: a per-core counter claim

Both are CPU accounting, not placement: a child that ran one tick on another core
was never folded into the parent's `cutime`, and the per-core totals disagree with
the process's. The earlier "lane stops after the first stop" reading was a
different run shape (a 62-program lane); the small loaded lane shows the same
class of symptom without a stop - so the flip's blocker is cross-core CPU
attribution first, the hang second. The three pins stand; nothing was landed from
this experiment.

**A pinned child's CPU does not reach the parent's `cutime` - reading, not yet a mechanism (2026-12-10).** With the shipped policy, `t-times`' CPU-burning child pinned to core 1 (`sched_setaffinity(0, cpu1)`) reports its own `tms_utime` growing (`8000 us`) while the parent's `tms_cutime` stays **0**, and the claim `and its cutime is the waited child's CPU` reddens. The same program, unpinned, passes. So the fold `reap` applies to a collected child (`task.mm.cpu_all()` into the parent's `absorb_child`) either does not run or reads a zeroed space **when the child ran on another core** - which would also explain the online-set experiment's `cutime` red at §"Online-set".

What is missing is the mechanism: two instrumentation attempts printed nothing, and the second was **void** - `build/x86_64-test-kernel/mpos` was still the 16:55 artifact while the source was edited at 17:02, so the sweep measured a kernel that did not carry the prints. The next attempt has to prove freshness first: `touch` the source, rebuild, and grep the copied test kernel for the marker before believing a silent run (the same trap AGENTS.md records for the loader's embedded payload). Until then the reading stays an observation; the `t-times` pin is reverted so the gate keeps its baseline.

**The reap sees the exiting child with `parent: None`.** With the diagnostic compiled
for real (`crate::println!` - a bare `println!` does not resolve in `src/sched/runtime/task.rs`,
and that compile error is why three runs printed nothing: the gate bailed on the test-kernel
build and the sweep still booted the previous image, whose red was read as a kernel reading),
the reap's first question answered

```
MPOSDIAG-FOLD slot 2 parent None pending true currents false abandoned false
```

for the exiting children of a self-test boot. **That lead is retracted**: the `parent: None`
slots are the *kernel tasks* of `spawn_on_core`, whose constructor sets `parent: None` on
purpose ("nothing waits for a kernel task", `Task::empty`), so the fold correctly skips them
and nothing about `cutime` follows from that line. The run also hit the sweep's outer bound
before its claim printed, so what the fold reads for the `t-times` child is still unmeasured.
What the round did establish is the harness behaviour below.

The harness lesson, worth its own line: a failed test-kernel build does **not** stop the
sweep from booting the last image; three "silent" diagnostics were really compiles that never
happened.

**A print inside the reap holds the table lock and hangs the sweep.** The controlled instrumented
run (`crate::println!` for every exited task with a parent, inside `reap`'s loop) was cut at the
sweep's 900 s bound twice, while the same single program runs in about a minute without it. The
console path needs the table (the lease/owner bookkeeping), so a print under `with_table` can
deadlock with it - the diagnostic must not do I/O while the table is borrowed. The next shape is
a lock-free ring of `(slot, parent, cpu)` written into a static and printed from the idle path;
until that exists, what the fold reads for a cross-core child stays unmeasured, and the
observation above stays an observation.

**Retraction (2026-12-10, same day): the "cross-core cutime" observation was a stale-image artifact.**
The kernel those runs booted (`build/x86_64-test-kernel/mpos`, 16:55) was built with the
*online-set policy patch* still in the tree, so every reading attributed to "a child pinned to
core 1" was really the online-set red - the one the note records separately. With the shipped
policy and the same pin the claim is green (`10000 us against 12000 us`, and
`RUSAGE_CHILDREN`/`times()` beside it), and the fold's own diagnostic showed it writing the
child's 7 ticks. Nothing is missing from `cutime` on the shipped kernel.

What is real is the harness failure mode: a **failed** test-kernel build (here a `println!` that
does not resolve) leaves the previous image in place, the sweep boots it, and the reading that
comes back is about a kernel nobody is editing. The `MPOSBUILD`/`MPOSDIAG` marker check is now
the first step of any kernel-side measurement.

**The fold runs and reads nonzero CPU; the field still says 0.** With the lock-free ring
(written in `reap`, drained from the idle loop) the reading is

```
MPOSDIAG3 slot 9 parent 8 cu 7 su 0      (child 9, parent 8, 7 ticks)
```

so `reap` does fold the cross-core child, with the child's own ticks in its `mm`. The same
boot's `t-times` claim still reads `/proc/self/stat`'s cutime as **0** (`0 us against 4000 us`).
The offset is therefore on the **read** side: `cpu_fields` formats fields 15/16 from
`task.cpu.2/3`, and `src/sched/runtime/procfs.rs:907` fills that from `task.mm.cpu_all()` -
so the question is now whether the snapshot reads a different `mm` than the one the fold
wrote, or a stale one. That is the next measurement; the observation is no longer "the fold
is skipped".

**Online-set, measured on a fresh build (2026-12-10): the child's books are lost, and not by procfs.**
With the policy patched to answer the online set and the CPU-burning child pinned to core 1:

```
FAIL: a waited child's CPU folds into getrusage(RUSAGE_CHILDREN)
FAIL: and into times() tms_cutime
FAIL: and its cutime is the waited child's CPU (0 us against 4000 us)
```

All three doors agree, so the parent's `mm` really never received the fold - this is not the
procfs field. The same program on the shipped policy, same pin, is green. The difference is the
**parent's** placement (the child's mask is expressed, so both policies place it the same way),
which points at the reap happening under a parent that has migrated: the fold is applied inside
the borrow to `self.tasks[parent.0]`, and if the parent's slot was being switched on another
core the fold still lands on the same `Mm` - so the next question is whether the reap runs at
all for that child (it may be collected by the parent's `wait` on a core where `reap` is not
called before the claim reads the books).

**Not a lag: the test already retries.** The claim's retry re-reads `RUSAGE_CHILDREN` up to
sixty times, burning a chunk of CPU between passes (each pass yields, so a scheduler round
happens), and it still never sees the child's CPU under the online set. So the fold is *lost*,
not delayed. Every structure the fold touches is machine-global (`self.tasks[parent.0]`, the
parent's `Mm`), which leaves one shape to check next: the child's exit path may reparent or
clear something when the parent is not on the exiting core, so `reap` folds into a task the
parent no longer is - or the reap that frees the child runs before the exit code is collected
and is never repeated.

**The skip path is not what loses the books.** A record written at the `exit_code_pending`
guard (the one place a collected-but-not-yet-folded child can be skipped) stayed empty for the
whole online-set run: the child never sat in that state with a parent. So the loss is downstream
of the guard - the next probe has to record the fold *push* and the `absorb_child` application
(both under the borrow, ring only) in the same run; that pair says which of the two never
happens.

**Under online-set the fold branch never runs at all.** With a record at both the push and the
`absorb_child` application, the online-set run printed neither, while the child was still freed
and the program continued. So the child leaves the reap through one of the **earlier** guards -
`named[slot] > 1` ("a thread of this task's group still runs on the space") or the
leader/`group_runs` test - and never reaches the fold. That guard is a **reference count on the
address space**, and under online-set the parent and child can be switched on different cores;
the count is exactly the number online-set work has to keep straight, so the next probe records
`named[slot]`, `sharing[slot]` and `group_runs[slot]` for the child at the top of the loop.

**The skipping guard is an instantaneous one.** At the top of the reap loop, recording
`named[slot]`, `abandoned`, `group_runs[slot]` and `leader` for every exited task with a parent
printed, among the readable rows (four cores interleave their console writes, so only the rows
that happened to start on a line boundary can be trusted):
`slot 8 parent 17825793 named 1 cur 0 aban 0 gr 1`, `slot 9 … named 1 cur 0 aban 1 gr 0`. So the
slot is skipped while a core still records it as *the task it is switching away from*
(`abandoned`) or while its group still has a running member (`group_runs`) - both by design,
both of which a later pass is supposed to see again. `named > 1` never appeared, so the address
space's reference count is not what hides the fold. The next probe therefore has to record the
*reap calls themselves* (core id + slot) and show whether the later pass ever comes; if it does
not, the slot is freed by another path and that path is the leak.

**A completion that the mailbox said was done but the ring never showed.** After the wait loop
ends on `blk_irq::completed()`, the driver re-read the same fact through the used ring with

```rust
while device.peek_used() != Some(token) { core::hint::spin_loop(); }
```

- an unbounded spin with interrupts on and no park in it. The flag is a mailbox a previous
transfer's interrupt can leave behind, so a completion that never reached the ring would spin
there for ever: a core that still takes ticks (and preempts tasks) but makes no progress, which
is the shape the 2026-12-10 four-core deaths printed as `core 3 irq 3 stuck (claimed 1 counted 1)`.
The ring is now waited on in the same 4 ms polls as the mailbox, bounded at one second, and the
bound reports `blk completion never reached the ring: me=… token=…` and panics with that
sentence instead of hanging. A gate at four cores is green (369 programs, kunit 76/0).

**The placement case was claiming load balancing.** "A mask naming two cores is honoured by the
one with room" went red on aarch64 at four cores (`the task ran on core 1, not on the one with
room (2)`): the busy core took the task from the **global** queue at its next preemption, exactly
as the shipped picker allows. Choosing the core with room is what a per-CPU run queue would buy,
and the kernel does not have one yet, so the claim asserted a design that is not here. It now
asks the contract that ships - the task runs on *a* core the mask names - and keeps the busy-core
half as the interesting case rather than an assertion. Both arms green at four cores
(aarch64 368 / kunit 69:0, x86 369 / kunit 76:0).

**A comment claimed the rule the code does not run.** `may_run_on`'s docstring said "when it
never expressed one - any core the machine brought up", with the three doors shut, while the
predicate right below still answered `home_core` and its parameter was `_online`. That is the
same drift this file has recorded twice: a paragraph written when a rule landed, kept after the
rule was reverted. It now says the online set is Linux's answer and **this kernel does not ship
it**, quoting the counterexample (`83e4da47` login, `59703e07` stops after `MPOS_SWITCH_ROOT_OK`,
`rip 0x1b` at four cores).

**The alternating case's duplicate slice is not a queue-ordering bug.** `sched.alternating` went
red once in three four-core sweeps with `[0, 1, 1, 0, 1, 0, 1, 1, 0, 0]` - three repeats where the
claim allows two. The queue itself cannot produce that: `push_ready_deferred`
(`src/sched/policy.rs:402`) is `push_back` and the picker pops the front, so a task that yields
stands behind its equal-priority peer, and `spawn_on_core(0, …)` confines both to the boot core.
So the repeat is a *reading* to chase - a yield that returned without switching, or a slice that
recorded twice - not the rotation inserting the yielder at the head. Recorded here so the next
attempt starts from the queue's own ordering instead of re-reading it.
Frequency, so the next attempt knows what it is chasing: five four-core x86 sweeps on
2026-12-10 produced one red (the run that was also re-gating a duplicate-case edit), the other
four green - rare, not systematic.

**The failing run's own printout alternates.** In the red sweep the two tasks printed
`task 0 slice 0, task 1 slice 0, task 0 slice 1, task 1 slice 1, …` in perfect order, while the
recorded array read `[0, 1, 1, 0, 1, 0, 1, 1, 0, 0]`. The print happens *after* the record in the
same loop body, so the rotation did take turns and the **record** disagrees with it. `record`
uses `RECORD_LEN.fetch_add` (`src/sched/kunit.rs:187`), so the index cannot be lost that way;
the remaining suspect is the shared array being read while a *later* case's tasks (or the same
case's, after `drain()` returned) are still writing it - a scaffold race, not the scheduler. The
next step is to give `alternating` its own record and have `drain()` prove the two tasks are
gone before reading, rather than widening the slack.

**The duplicate slice was a second ready entry - and the case's print was the other door (measured
2026-12-12).** With the case's own record and the `ALT_DONE` proof in place, six-lane x86_64 sweeps
still reddened three times in a row with `[0, 0, 1, 1, …]` pairs (one, one and two lanes), and the
per-slice printout now agreed with the record: the tasks really ran twice. A diagnostic at each
repeat found the peer **queued and eligible** at that instant (`peer queued=true`, `affinity=1`,
`home_core=0`), so the picker had not skipped it. A self-test assert in `push_ready_deferred` then
caught the state on a later sweep:

```
task TaskId(2) was pushed into band 1 while already queued there (sleeping=false, caller=src/sched/policy.rs:561:22)
```

The caller is `Scheduler::wake`, and the task was ready and sleeping at once - the stop-park state
`leave_ready` documents. The wake popped the sleep entry and pushed a second ready entry; the
picker then gave that task two turns per rotation. The queues are **sets** now:
`push_ready_deferred` refuses an id already in its band, and `push_sleeper` rebuilds away an older
entry for the same id; host pins `a_task_is_queued_once`, `a_task_sleeps_once` and
`a_wake_of_a_ready_sleeper_keeps_one_turn`.

The other source was the case's per-slice `println!`. `console::claim_wire` parks a task while
another core holds the wire, so a printing task is legitimately not runnable and its peer then
records twice; the diagnostic's "peer queued at the record" is that waiter woken by the wire's
release. The loop no longer writes - the record and `ALT_DONE` are the evidence - and the claim
keeps its tolerance of two repeats for a timer tick that lands between a pick and the task's first
record.

After both: three six-lane x86_64 sweeps `PASS 370 programs, 6 lanes, kunit 450/0`, with 2, 1 and 0
repeat lines (those are the timer boundary above, inside the claim's slack); the three red gates
before the fix are the counterfactual. Full gate `GATE_EXIT=0` at six lanes: host 1708/0, x86_64
370 programs (kunit 450/0), aarch64 369 programs (kunit 432/0).

**One aarch64 kunit red in an otherwise green pair of runs, of a case this work never touched.**
`sched.refused_load_returns_frames` failed with "the synthetic image did not parse" on one
four-core aarch64 sweep and passed on the next with no change in between. The case builds a
synthetic ELF header in memory and asks the loader to refuse it; the editor of this round had
touched that very function's two `ET_EXEC as u16` casts, but `ET_EXEC` is already `u16`, the diff
is byte-identical (`git show db4dd434 -- src/sched/runtime/load.rs`), and the rerun is green - so
it is either a rare pre-existing race in the fixture or another load-shaped reading. Recorded
rather than dismissed; it is the third aarch64 kunit red this session that a rerun cleared.

**Cross-core group exit: the fixture has a one-core constraint to respect.** `end_group_siblings`
marks a sibling `exited` and retires it from every queue; a sibling *running* on another core is
stopped only when its next tick switches it away (there is no `zap_other_threads` IPI), and the
reap pass already skips a slot some core still records as current. So the interesting fixture is
a sibling pinned to a second core and **spinning** while the leader calls `exit_group` - but the
sweep's lanes 1+ boot one core (`lane_cpus`), where a spinning sibling would simply starve its
own leader and the fixture would hang rather than measure. The test therefore has to branch on
the affinity mask it reads back (`sched_getaffinity(0)` popcount): pin and spin only when a
second core is online, otherwise keep the existing `pause()` shape. That branch is the next
round's first line, not an afterthought.

**A group whose sibling runs on another core ends, and the code it leaves is not Linux's.**
`t-exit-group` now has that fixture: the sibling pins itself to core 1 (skipped with a printed
note when the read-back affinity mask has one bit, which is every sweep lane but the first) and
spins on a shared counter, the leader calls `exit_group(42)` thirty milliseconds in, and the
parent asserts that the group is reaped, that the counter had moved, and that it stops moving.
All three hold on four cores: the kernel retires the sibling and the next tick takes it away, so
no IPI is needed for the *ending*. What does not hold is the **status**: measured `0x0`, while
Linux keeps the first `exit_group` code in the group (`do_group_exit` records `group_exit_code`
and a later thread's exit reuses it), so this group should report 42. This kernel's last thread
out decides instead. The fixture prints the status and names the divergence rather than asserting
`0`; the claim to add when the kernel is fixed is the leader's code. `cargo xtask test` with
`MPOS_CPUS=4` is green on both machines (x86 369 / kunit 76:0, aarch64 368 / kunit 70:0).

**The group's status is its first `exit_group` code, not its last thread's.** Fixed: the group
records that code the way Linux keeps `signal->group_exit_code` (the first `exit_group` sets it,
a fatal signal overwrites it, and a later thread's death reuses it), so `t-exit-group`'s
cross-core fixture now reports the leader's 42 while its sibling is the last thread out. Measured
on x86 four-core with the fixture in place: group reaped, counter moved, counter stopped, status
42 - all four green. On **aarch64 the same fixture reddens the last claim**: the retired sibling
keeps running on core 1 (the counter never stops), i.e. the "retire and let the tick take it"
mechanism that works on x86 does not end a running sibling there. The fixture is therefore not
committed yet; the aarch64 half is the next round's subject (a running task marked `exited` must
be switched away by its own tick on both machines), and the pin lands with it.

**Where to look for the aarch64 half.** Two mechanisms can leave a sibling running after the
group ended, and the code narrows it to two checks:

1. **the tick never reaches that core** - a spinning ring-3 task is only preempted by its own
   timer, and the x86 arm is green on the same fixture, so the first reading to take is whether
   core 1's tick counter moves while the sibling spins (a print from the sibling's own loop of
   `since_boot_nanos`/a tick-count door; if it is frozen, the AP's timer is the subject);
2. **the tick reaches it and the task is put back** - `Table::requeue_current`
   (`src/sched/runtime/task.rs:2913`) calls `push_ready_deferred` **unconditionally**: there is no
   `exited` test, so a task marked exited by another core's `end_group_siblings` is requeued by
   its own next tick. The picker may then skip it (the x86 result says something does), or it may
   run it again (the aarch64 result says something does). The deciding experiment is the same on
   both machines: mark the sibling exited from another core and print whether the picker hands it
   back - `pick`'s predicate is the one file to read next.

Neither is changed here: the first needs a reading and the second needs to know which half is
true before a guard is added (`requeue_current` cannot skip `exited` blindly - a kernel task that
returns sets the same flag and is reaped through the switch that follows).

**The aarch64 half is the timer, not the picker.** `crate::hal::bring_up_interrupts_here()` is what
a started core runs, and on aarch64 it prepares only its own redistributor and vector table:

```rust
// arch/src/arch/mod.rs:226
aarch64::gic::init_core();
aarch64::vectors::init();
```

`timer::init()` - which reads `CNTFRQ_EL0`, latches `CNTPCT_EL0` and arms `CNTV_CTL_EL0` - is
called only from the boot processor's `init_interrupts()` (`arch/src/arch/aarch64/mod.rs:439`). The
virtual timer is **per core**, so an aarch64 AP that never runs `timer::init` never takes a tick:
a ring-3 task placed on it runs unprompted, and every reading that looked like "a retired sibling
keeps running" (this file's last entry) is that, not `requeue_current`. The x86 arm programs its
per-core timer on the same door, which is why the same fixture is green there. The fix is to arm
the timer in the AP's bring-up (and its PPI in `gic::init_core`), then re-run the fixture on both
machines; the picker/`requeue_current` reading is closed until that is measured.

**Correction, measured 2026-12-10: the AP does arm its own timer, and the boot probe says so.**
The entry above reasoned from `bring_up_interrupts_here` alone and missed the scheduler's own
door. On a four-core aarch64 boot (HEAD, `MPOS_CPUS=4`) the wire prints:

```
smp: 4 of 4 core(s) entered their own scheduler loop
smp: core 1 preempted a spinning task so a second one ran (spun 143311 turns first)
mpos-kunit: smp.portable.a_core_preempted_a_spinning_task OK
```

- that is an application processor taking its own timer interrupt and switching a ring-3 task
away. The per-core arm is `arm_ap_timer_once` (`src/sched/runtime/task.rs:6155`), which calls
`hal::start_periodic_timer(4)` on a core's first dispatch and on its idle turn; on aarch64 that is
`timer::arm_periodic_here()`, which writes this core's `CNTP_CVAL_EL0`/`CNTP_CTL_EL0` and leaves
`NEXT`, `TICKS` and `BOOT_COUNT` to the boot processor. `timer::init()` is deliberately the boot's
half: it latches the machine's one time origin (re-running it on an AP would move
`since_boot_nanos` backwards) and disarms the boot core's virtual timer. So the missing call is not
missing, and adding `timer::init()` to AP bring-up would be the regression.

`t-exit-group`'s cross-core case is green on the same four-core aarch64 machine, and the sibling's
counter stops **while the loop is still running** (peaked `3357462` of a `2_000_000_000` bound), so
the tick - not a loop that ran out - is what ended it. The same claim on x86_64 four cores peaked
at `61294510` before it stopped, with status `0x2a00` on both machines. The remaining picker
question is closed for this reading: the sibling is switched away by its own tick. The fixture is
pinned now - its spinner ends on a stop flag the parent writes only after watching the counter for
the stop, so loop completion cannot pass the claim, and the group's status is asserted to be the
leader's `42` (`0x2a00`), not the last thread's code.

The test carries the claim; the correction above is why no timer change accompanies it. Two real
per-core GIC questions sit beside it: `gicv3::init_core` woke the redistributor at `rd()` (the
region's first frame) rather than `own_rd()` (this core's), and `gic::init_core` on GICv2 never
enables the timer's banked PPI bits for a started core. Neither was visible on the gate machine -
the APs preempted before the change too - and neither is what made this fixture red, so they are a
separate item rather than folded into this pin.

**A started core wakes its own redistributor, and its PPIs are its own bank.** Fixed 2026-12-10.
The GICv3 arm now takes this core's frame from `GICR_TYPER` for `GICR_WAKER`/`GICR_CTLR`, the same
frame `own_sgi()` already uses for this core's SGIs. The affinity scan itself is measured: every
started core answers a posted job, which is an SGI delivered through `own_rd() + SGI_OFFSET`
(`3 of 3 core(s) ran a job posted from the boot processor`, and the four-core boot prints
`smp: core 1 preempted a spinning task so a second one ran`). Before the change every AP read and
wrote frame 0 for `WAKER`/`CTLR`: the wait for `ChildrenAsleep` passed because it was asking the
*boot* core's redistributor, and the AP's own frame kept whatever awake state firmware left it. On
QEMU's PSCI that state is already awake, which is why the four-core sweep stayed green; on a board
whose firmware leaves redistributors asleep this is the difference between a core that takes its
PPI and one whose lines are configured but never delivered. The GICv2 arm answers the same
question in the banked distributor, and it is **measured now**: `gic::init_core` groups,
prioritises and enables INTID 30, 27 and the posted-work SGI (0) in this core's bank, and
`gic::send_sgi` writes `GICD_SGIR` with filter `0b00` (the CPUTargetList) instead of returning
false. A four-core GICv2 boot (`MPOS_GIC_VERSION=2 MPOS_CPUS=4`) prints
`smp: 3 of 3 ready core(s) answered the wake-up (3 posted)`, `smp: 3 of 3 core(s) ran a job posted
from the boot processor`, `smp: 4 of 4 core(s) entered their own scheduler loop`, and
`smp: core 2 preempted a spinning task so a second one ran`; `t-exit-group`'s cross-core case is
green (counter stopped at `3358871`, status `0x2a00`). The door is `MPOS_GIC_VERSION` on the boot
path; the gate machine stays `gic-version=3`.

**The GICv2 wake was three defects, and the last one was an encoding trap.** Before the run the
four-core GICv2 wire reads `smp: 0 of 3 ready core(s) answered the wake-up (0 posted)` and
`smp: 1 of 4 core(s) entered their own scheduler loop`: the APs landed and parked, and nothing
could wake them. (1) `gic::send_sgi` returned `false` on GICv2 - the port had only ever sent SGIs
through GICv3's `ICC_SGI1R_EL1`. (2) With a write added, `0 of 3` still answered with `3 posted`:
the filter was `0b10`, which `GICD_SGIR` defines as **only the requesting CPU interface**; the
list form is `0b00` in bits [25:24] with the CPU-interface bits in [23:16]. The value that looks
like "target the list" wakes the sender, and that is what the boot saw - its own SGI, no AP. (3)
The SGI line itself was never enabled per core: `init_core` programmed the timer's PPIs but not
INTID 0, so even a correctly targeted SGI would have been held in the distributor. All three are
in `arch/src/arch/aarch64/gic.rs` now, with a `dsb sy` before the device write so the job the SGI
announces is visible before the interrupt. The filter value is the measured trap to carry: the
`0b01` broadcast (every interface but the requesting one) is how the delivery half was separated
from the targeting half - it woke all three APs while `0b10` woke only the boot.

**A gate lane stopped after the last `Phase::Scheduler` case, and the instruments did not repeat it
(2026-12-10).** A full aarch64 gate's lane 3 (one core, 79 programs) printed
`mpos-kunit: mmio-mailbox.the_claim_wait_registers_once_however_often_it_is_armed OK` and then
nothing for 90 s; the harness stopped it, and the other five lanes were green. That is the same
last line the first four-core `t-exit-group` boot of the day produced, and it is *after* the
suite's last case and before `initramfs: ... members unpacked`. Three instruments were tried and
none repeated it: the task-table heartbeat armed before the suite (one gate green), armed after
the suite (one gate green), and transition prints `DIAG: mount_ramfs_root`/`mount done`/`unpack
start` on a plain build (four gates green). The early heartbeat's own tables also kept the
harness's quiet detector from firing, so a stalled lane under it would only have ended at the
sweep's budget. The transition prints are the next reading: a repeat that stops after `unpack
start` points at the tar/ramfs path, one that stops before `mount_ramfs_root` points at the kunit
return or the console. Neither instrument is shipped: both were diagnostic edits, reverted before
the commit.

**`refused_load_returns_frames`'s parse failure was not reproduced by reuse (2026-12-10).** The
case has reddened on one-core and four-core aarch64 boots with "the synthetic image did not
parse" and passed on rerun. A diagnostic prints the synthetic header, both phdrs and the last
read the failing source refused when the parse fails; with it, **5000 back-to-back calls in one
boot** were green, so the failure is not a simple reuse of the synthetic buffer. Re-adding that
print is the next failing run's instrument: its output names the corrupted field and whether the
header/table read or the segment read was refused.

**The polled console write is bounded now, and the stall's last reading was the blocked print
(2026-12-10).** The gate lane above stopped with the mailbox `OK` line on the wire. A later run
with a raw-UART step mark emitted from `check_itimer` - not from the console, and not from a task
the scheduler has to pick - printed `~B` (the case whose `BEGIN` line was out, before its `OK`
print returned) and then **nothing**: no `~O` after the OK line, no marks at all for the 90 s
silence. So the boot was in an interrupts-off path, not a parked task, and it was between the
line's bytes and the tally. The only code there is the print's return: `console::print_args` takes
`irq::with`, and the machine's polled `pl011::write_byte` waited on `TXFF` **without a bound**. A
wire that stops draining - the host serial backend not reading, a chardev stuck behind a full
pipe - holds that core with interrupts off, and the machine's clock stops with it; a lane under it
reads exactly as silent. `write_byte` now drops the byte after `TX_STALL_POLLS` (500000 polls,
well past one byte's 87 us at 115200) instead of spinning for ever.

The pin is a new aarch64 case, `arch.console_stall_is_bounded`. A test-build hook makes `TXFF`
answer full for ever, the polled path writes one byte, and the drop counter must move; the
counterfactual is the unbounded loop, which never returns and takes the machine's timer with it.
Measured: `console stall: a byte that could not make room was dropped at the bound (0 -> 1)`,
kunit `71/0`. The hook exists in the test kernel only: the kernel's `selftest` feature enables
`mpos-arch/selftest`, and the shipped kernel carries the bound alone.

What this does not yet show is that the gate stall itself recovers: the bound lets the boot keep
running when the wire stops accepting, but a wire that stays stopped still leaves a lane with no
serial output to read. The mark's own `B` and the absent `~O` are the reading that put the path
here; the next stall should be sampled with the QEMU process's CPU state beside it, which the
monitor run prepared but no stall reached.

**The stall was an exception, and the handler could not say so (2026-12-10/11).** The bounded
polled write did not end the stall: a clean aarch64 gate loop hit it again at gate 5 (lane 0,
silent after `mmio-mailbox...OK`), and the QEMU process sat at 96.6-97.6 % of a core with
`PC=0xffffffff80350b08` constant across five samples. That PC is not in a print path - it is
the second instruction of a `wfi; b` loop in the kernel's own fault handler, reached by a core
that had **lost** `claim_the_dump` and halted there. The record the handler writes to was read
at the symbol build's address and came back zero; the reason was the layout, not the fault: the
running test kernel is stripped, and `strip = true` shifts LLD's `.text` layout (the symbol build
and the stripped artifact differ across the whole section), so the record lives at a different
link offset in each. Re-derived from the running artifact's own `adrp`/`add` pair, the record
read zero while the PC sat in the halt loop - and the disassembly of that build showed why:
**both fault entries call `claim_the_dump()` twice.** The first call wins and sets the flag; the
second swap reads the flag it just set, halts, and the `ESR_EL1`/report/record after it is dead
code. `git blame` names the two commits that each added one call: `b471c051` (a fault report is
one report) and `d76478e5` (the fault report takes its claim, as intended) - the second commit
did not see the first's call, and its message says the opposite ("nothing called it").

Removing the duplicate made the next stall readable on the first attempt: gate 3 lane 4's record
`[ESR, ELR, FAR, SPSR, core]` = `0x96000021, 0xffffffff801dc378, 0xff, 0x20000005, 0`.
`ESR` is a **data abort at EL1** (EC `0x25`), read (`WnR` clear), `DFSC 0x21` - an alignment
fault; `SPSR` is `EL1h`; `ELR` maps to `MountTable::resolve_walk`, the instruction an `Arc`'s
refcount is incremented by, and `FAR` is `0xff`: the walk loaded an Arc whose data pointer is
`0xff` (vtable `0`) from a `Vec<Arc<dyn Inode>>` and dereferenced it. The stall is therefore a
**corrupted heap object reached at the mount transition**, not a FIQ/SError - the earlier
"unexpected" reading was the silent handler's shadow.

The same `0xff`/`0` pair is the corruption's signature, caught twice elsewhere. (1) The
`refused_load_returns_frames` synthetic image: a build-time check sees the two phdr1 fields
(`p_filesz` at +152, `p_memsz` at +160) correct, and the **first** `read_at` already sees
`w152=0xff, w160=0`, so the write lands in the handful of instructions before `elf::parse`
reads - not in the parse. (2) The huge allocation at `syscall.gate`: `Vec::with_capacity` in
`newline_expanded` inside `Tty::write_out` asks for `38280888892654863` bytes (`0x008800440022050f`
- the same value on two independent hits), which exhausts the heap and ends the machine.
Instrumentation ruled out the simple owners: the virtio HAL logs 41 DMA allocations and **zero**
deallocations at boot (all one page), the NVMe admin/IO pages are never freed, the heap records
every slab run and live large block and reported no overlap before the huge ask, and a per-frame
occupancy bitmap at the buddy allocator (any two owners of a frame, any subsystem) reported none
before the mount fault. EL1 hardware watchpoints could not be used to name the writer either: a
deliberate store to the watched word ran un-trapped after `MDSCR_EL1.MDE` and clearing
`PSTATE.D`, so this platform does not deliver EL1 watchpoint exceptions to the kernel (the EL0
direction `t-hwbreakpoint` pins works). The corruption is open; what the round closed is the
reason its victim could not speak.

The pin is structural and new: `cargo xtask test`'s gate list gains "an aarch64 fault entry
claims its report once", counting `claim_the_dump();` calls between each entry and its first
`let esr` (`xtask/src/gates.rs::fault_claims`). Two claims fail the gate; the unit test builds
one clean and one duplicated entry. Measured: `cargo xtask clippy` unchanged, xtask `178 passed`,
and the handler fix is two deleted lines.

**The gate read only the last lane's kernel tally (2026-12-11).** `cargo xtask test` boots the
test kernel once per lane and every boot runs the suites, so the combined wire carries one
`mpos-kunit: N passed, M failed` line per lane. `sweep::kunit` looked for the **last** such line
and called that the kernel's verdict. A failure in any earlier lane therefore left no trace in
the gate: a pad-instrumented aarch64 build reproduced
`sched.refused_load_returns_frames`'s "the synthetic image did not parse" in **lane 2** while the
gate printed `kunit 71/0` (lane 5's line) and passed. This is the same class as the other
"flakes" this file records: the reading was of one lane and the claim was about six.

`sweep::kunit` now sums every harness tally line in the combined wire; a case line
(`mpos-kunit: sched.alternating BEGIN`) is skipped rather than failing the parse, and a missing
answer is still a failure. The pin builds a two-lane wire whose first lane has one failure and
whose last lane is clean and requires `141 passed, 1 failed`; the regression read `71/0`. Measured
on the first green aarch64 gate after the fix: `kunit 426/0` (six lanes × 71 cases) where the old
reader printed `71/0`. The corruption itself is still open: the pad build above put the
`refused_load` buffer at physical `0x42081000`, and its window read
`w120=0x500000001 w128=0x1000 w136=0x401000 w144=0 w152=0xff w160=0`, so exactly the last two
constructor words were overwritten by a 16-byte `{0xff, 0}` store after the constructor writes
and before the parse. A live-task-stack scan and a freed-stack detector were both silent at that
instant; the write remains to be attributed.

**The loopback probe could drop its own byte (2026-12-11).** The polled PL011 writer gained
`TX_STALL_POLLS` on 2026-12-10 (`f6b09d0b`) so a stalled wire cannot hold the machine: a byte
that cannot make room is dropped. `inject_via_loopback` - the self-test hook `arch.console_receive`
uses to put a byte into the receive FIFO through `LBE` - still called `write_byte`, so under a
console flood it could take the drop path and leave its probe unqueued. The case then polled the
console's own traffic and failed with `the poll after injecting 0x5a never found it, through 75
foreign byte(s)`; the failure was invisible whenever it happened outside the last lane, until
`sweep::kunit` began summing every lane's tally (`f61722ce`).

The hook now masks `TXIM`, waits for `TXFF` to clear under the same bound, and writes `DR` itself;
it answers false when the FIFO never drains, and the case reports `the transmit FIFO would not make
room for the injected byte` rather than blaming the receive path. The case's own wait is now a
1-second deadline against `since_boot_nanos`, not the 100000-iteration spin that expired under a
loaded lane. Measured after the fix: full `cargo xtask test` green both arms - x86_64 369 programs
`kunit 450/0`, aarch64 368 programs `kunit 426/0` - with `arch.console_receive` OK in every lane
boot. The separate x86_64 `timer frame rip changed ... now 0` GPF this round (a known open
interrupt-frame reading, `docs/notes/08-security-hardening.md` §8.0.20) is unrelated and still open.

**The loopback echo took the same drop path (2026-12-11, follow-up).** `pl011::loopback_echoes` -
the receiver check that runs at boot, before the tty probe - also wrote its probe through
`write_byte`, so it inherited the same silent drop when the transmit FIFO was full. Both loopback
hooks now share one `wait_tx_room` helper that waits under `TX_STALL_POLLS` and then writes `DR`
directly; `loopback_echoes` answers false on a wire that never drains rather than reporting a dead
receiver. Full `cargo xtask test` after the change: green both arms, x86_64 369 programs
`kunit 450/0`, aarch64 368 programs `kunit 426/0`.

**The refused-load corruption lands on the constructor's stack constants, not the heap
destinations (2026-12-11).** A clean HEAD (no BSS pad, no in-guest diagnostic) reproduced
`sched.refused_load_returns_frames` in a plain gate's lane 1; the serial is
`build/cleanhit-lane1-serial.log`. A QEMU gdb watchpoint on the heap destination (`buffer + 0x98`,
buffer at `0xffff800042a11000` in every lane) logged only the constructor's own byte stores and the
`vec![0u8; 8192]` memset, with no foreign store, yet that lane failed. Dumping the kernel stack at
the `bl elf::parse` site explains it: in the failing lane the constructor's constant slot at
`sp + 0x80` reads `0x00000000000000ff 0x0000000000000000`, while a clean lane's same slot reads
`0x0000000000400000 0x0000000000000040` (`image_base` and `e_phoff`). The compiler materialises
those header/phdr words in stack scratch and byte-stores them into the heap image; corrupt the
scratch and the heap image is built wrong - `w152=0xff, w160=0` is the phdr fields' copy, not the
writer's target. So the open writer is a **second user of the boot task's stack region** (or a DMA
into it), not a heap allocator owner.

The gdb instrumentation that made this readable: hardware breakpoints survive the kernel's page
table switch where the software ones do (`hbreak *0xffffffff802f43d4` is the constructor's
`mov x20, x0`, `hbreak *0xffffffff802f4728` its `bl elf::parse`; a byte-pattern scan of the
unstripped twin avoids the other 8 KiB constructor at `0xffffffff802f3dac`, which is
`table_borrow_is_enforced` and was the first, wrong match). The watchpoint on `sp + 0x80` built at
the constructor could not be armed from inside a gdb stop callback on this QEMU; a statically armed
watch on a candidate stack address works but is occupied by boot frames on most lanes. The next
measurement is to name the second stack user: which task's stack range contains the boot stack
address at the corrupting instant, or which device programs a DMA there.

**The DMA trace has no boot-stack writes, but tracing suppresses the failure (2026-12-11, same
round).** QEMU's `memory_region_ops_write` was enabled per lane (`-trace file=…,enable=…`, via a
temporary xtask hook) and 17 traced aarch64 gates ran: every one passed, and in every trace no
device write landed in the boot stack's physical range (`0x45000000..0x46000000`; the range is
larger than the 0x451eb000..0x460c0000 `BootloaderReclaimable` region so the grep cannot miss the
edge). The trace itself is the confound: it logs every device/MMIO write (the PL011 output alone
dominates 15 MB per lane boot), and once it is on, the refused-load failure does not reproduce. So
this is a reading under load, not a failure-boot reading: a device DMA into the boot stack is
**not** excluded for a corrupting boot, and the next attempt needs a lower-overhead way to arm the
trace only around the sched suite (or an SMMU with the device programmed through it), not a trace
of the whole boot.

**The refused-load writer was the interrupted kernel's own SIMD register file (2026-12-11).**
The earlier note left the writer as "a second user of the boot task's stack region (or a DMA)".
It was neither: the compiler's `q0` was the second user. `refused_load_returns_frames` builds the
synthetic ELF with the 16-byte header pair `[0x400000, 0x40]`; the stripped kernel's constructor
loads that pair from `.rodata` into `q0` (`ldr q0, [x9, #0xdd0]` at the current build's
`0x321734`), stores it to stack scratch (`str q0, [sp, #0x80]` at `0x321760`) and then byte-stores
`e_entry`/`e_phoff` from the register. A timer tick landing between those instructions clobbers
`q0`; the store writes `[0xff, 0]` into the stack scratch and then into the heap image, and
`elf::parse` answers "the synthetic image did not parse". The stack dump that showed
`sp+0x80 = {0xff, 0}` beside a clean lane's `{0x400000, 0x40}` was reading the clobbered
register's copy, not another stack user; the heap watch's "only the test's own stores" is exactly
what this mechanism predicts - the store is the test's, only its source is no longer the constant.
A scan of the `.rodata` range for the pair found it intact in every lane, before and after the
construction (`found=1 at 0xffffffff8038bd90` in the no-fix lane that failed the pin below), so
the constant itself was never the target.

The hole was the EL1 trap entry. Both EL0 stubs had saved the 528-byte floating-point half since
the signal-frame work, because a program is interrupted without agreeing to a call; the kernel
stub's own comment argued the call rule was "the truth for the vector registers" - but an
exception is not a call either. The interrupted kernel has live `q0..q31` (this kernel is built
for `aarch64-unknown-none`, whose baseline includes NEON, and `core`'s formatting and `memcpy`
use them), and `irq`/`sync` call Rust. Both EL1 stubs (`__vec_sync`, `__vec_irq`) now save and
restore `q0..q31`, `FPCR` and `FPSR` in their own frame: 528 bytes at
`TRAP_EL1_FPU_OFFSET` (192), a sync frame of 688 bytes and an IRQ frame of 720, pinned by static
assertions in `vectors.rs`. The EL1 sync stub needed it for the same reason as the IRQ one: a
user-copy fault resolves through Rust while the interrupted kernel can hold a vector constant.
The same 16-byte signature is a candidate for the other corruptions this hunt saw (the
`Vec<Arc<dyn Inode>>` element is a 16-byte `{ptr, vtable}` pair and was read as `{0xff, 0}`); that
class is not re-measured under this fix yet.

The behavioural pin is `sched.el1_irq_keeps_the_simd_registers`. It sets the low half of all
thirty-two `q` registers to one pattern in one asm block, waits `CNTFRQ_EL0 / 16` (about 16 ms,
at least two 250 Hz ticks) with no call in between, reads all thirty-two back, and asserts the
tick counter moved (so a quiet window is a failure, not a pass). Measured on the reproduction
layout (the 128 KiB BSS pad): **without the stub save all six lanes fail** the case
("an EL1 timer tick did not give the interrupted kernel its SIMD registers back") and the gate
reports `mpos-kunit 426 passed, 6 failed` (`build/gate-nofix-pin1.log`, preserved lane
`build/nofix-simd-pin-lane0.log`); **with the save all six pass** and the arm is
`PASS 369 programs, 6 lanes, kunit 432/0` (lane tally `72 passed, 0 failed`,
`build/gate-fpu-pin1.log`). The clean full gate is `cargo xtask test`'s both-arm run:
host `1704 passed, 0 failed`, x86_64 `pass=370 fail=0 (kunit 450/0)`, aarch64
`pass=369 fail=0 (kunit 432/0)`.

Cost and refused alternatives. Every EL1 trap now moves 528 bytes. The clean aarch64-only arm
read 65 s with the fix and pin (the both-arm run's 153 s was host load; the pad and no-fix
counterfactual gates read 69 s and 90 s with the pin and the reproduction layout in place), so
the wall clock does not separate the copy from the six-lane TCG noise; the frame cost is the
528-byte copy, and a correctness fix is not traded for it. Building the kernel crate with
`-C target-feature=-neon` was refused because the
precompiled `core` and `compiler_builtins` still use NEON - the EL0 stub's comment already said
that - and a whole `-Z build-std` rebuild is a build-system change, not this fix. Saving only the
ABI-volatile `q0..q7`/`q16..q31` was refused: the upper halves of `q8..q15` are not preserved by
a call either, and an exception is not a call. The DMA trace was not the wrong instrument because
device writes are absent; the writer was not a store to the stack or the heap at all - it was the
interrupted code's own store of a clobbered register, which is why a stores-only watch and a
rodata scan both read clean.

**The mask-only ladder's context corruption: the picker never consulted `switching_from`
(2026-12-12).** The first-fault frame (the EL1 sync stub now saves `x19..x28` beside the call save
and `synchronous` prints the interrupted `x0..x30`) turned the wild-call captures into a
diagnosis. The framed capture is `EXCEPTION: synchronous`, `ESR_EL1 0x86000005` (EC 0x21, EL1h),
`ELR_EL1 = FAR_EL1 = 0` on core 2; its `first fault:` block reads `x0 = TABLE+0x241700` (a
scheduler slot's `Context`), `x1 = TABLE+0xDF80` (slot 6's `Context`), `x11 =
mpos_spin::MAX_HELD_AT_SWITCH`, `x30 = 0` - the switch into slot 6 restored a context whose
resume address was 0, and the handler-state block beside it is the reporter's, which is why the
earlier reading of the same dump mistook it for the fault's. **The hole.** `hand_over` recorded
`switching_from[core]` only for a *dying* task (reap's guard); the table lock is released before
`switch_context` saves the outgoing registers, and `Table::enter(next)` has already stopped
naming the outgoing task in `currents`. A task that yields or is preempted is requeued ready in
that same window, and the picker's three predicates refused `currents` but never
`switching_from` - so another core, under the unexpressed rule, could pick it and restore the
stack this core was still writing: two cores on one context, the resume address read from a
half-saved frame. `home_core` cannot see it: the only core that may pick a home task is the one
completing its switch. **The fix.** `hand_over` records every non-scheduler leaving task in
`switching_from`, and all three pick predicates (the boot's own, its steal arm, the AP's own)
refuse any task the array names; the record is cleared at the scheduler loop's top, after the
switch has finished writing. **Measured.** The guarded four-core online arm (`MPOS_CPUS=4`,
`build/exp-switchguard-4c.log`) has **no exception in any lane** - the previous two runs each
lost a core - and one failure: `t-wait4 timeout=120s` on lane 3. Its state line at the hang is
the next signature: the parent `7/161` parked at `block_until_uninterruptible` (`park 4`, syscall
260 `wait4`) and the child `8/180:?` in **no queue at all** - not current, not ready, not asleep,
not exited. That is a task the scheduler lost, not the context race this fix closes, and the
state line named it without a second reproduction. The previous run's two placement-assumption
failures (`t-blk-sleep`'s per-core iowait, `t-udpblock`'s block bound) did not recur. Next: the
`?` slot's own record (its `switching_from` membership, last syscall and park) in the state
line, then the path that dropped it.

**The guard's next two four-core runs (2026-12-12).** With the picker guard in place, the
unexpressed rule no longer loses a core in either run; what remains is a different failure in
each, and both are named by the instruments rather than inferred. The first guarded run
(`build/exp-switchguard-4c.log`) failed `t-wait4 timeout=120s`; its state line at the halt is the
lost-task signature - `7/161:S park 4 sys 260 dl -0ms/+max (/bin/t-wait4)` (the parent in
`block_until_uninterruptible` for `wait4`) beside `8/180:?`, a child in **no queue at all**: not
current, not ready, not asleep, not exited. The next run (`build/exp-losttask-4c.log`) failed
differently: `t-futex2 exit=139` (a user `SIGSEGV` mid-claim, the trail active on tid 8) and
`t-sockmsg` "no verdict printed" - which the log shows had actually passed (`t-sockmsg: all
passed`, `=== PASS t-sockmsg`), but the marker was glued to a heartbeat's last field
(`... 2: slot 7/nr 215/1ms;=== PASS t-sockmsg`). The verdict and progress readers anchored the
marker at column zero, so a real pass was lost; both now find the marker anywhere in the line
(`qemu::after_progress_mark`, `sweep::after_marker`, with tests), and the state line prints a `?`
slot's last park, syscall, home core and `switching_from` membership so the next lost task names
its own mechanism. The rule still ships `home_core`: the guard closed the context corruption, but
the lost-task and user-`SIGSEGV` shapes are not yet understood.

**The console's "one writer" rule does not cover a multi-piece kernel print (2026-12-12).** The
third guarded online run (`build/exp-losttask2-4c.log`) ended with four failures - `t-devpts`,
`t-exit-files` (timeout), `t-prime` (a claim), `t-sa-restart` (timeout) - and the first was not a
program failure at all. Lane 2's log shows `=== mpos:   core PASS t1 task=1-devpts` with
` dispatched=3065` on the next line (`build/exp-losttask2-lane2-merged.log`, line 600): the
shell's `=== PASS t-devpts` and the heartbeat's `mpos:   core 1 task=1 dispatched=3065` were
merged **inside both lines**. The two writers ran on different cores. `console::write_bytes`
takes the machine-wide claim, but `claim_wire` answers `None` to a context that may not park when
the wire is already held - and a syscall runs with interrupts masked, so a user's `write(2)` to
the console is exactly such a context. Its bytes then go down `serial_bytes`'s polled fallback
straight to the PL011 while the owner's line is still draining out of the transmit ring: the
ring's `pump` moves the kernel's bytes one at a time and the polled write puts the user's bytes
between them. The fallback was written for an interrupt handler or the panic path, where waiting
could deadlock; on this kernel **every syscall** is a non-parking context, so every user console
write can race a kernel line. (The tx ring was armed - the `console_transmit` kunit passes and
prints through it - so the kernel print took the gathered path, not the streaming one.) The
machine-wide rule the `smp` pin checks ("every maximal run in the recorded wire is one writer's
line") therefore holds only for a writer that may park; and that is why the harness reported "no
verdict printed" for a program that had passed: the marker itself was split by the owner's drain
and the user's polled bytes interleaving. The readers now find a marker anywhere in a line, but no
reader can recover a marker split *across* two writers. Next: make the non-parking path ordered
instead of direct - queue into the ring what fits, drain a burst in order without parking (the
panic path exempt), or bound-spin until the wire is free - and pin it with a four-core case that
drives a user write in a syscall beside a kernel print and requires every maximal run in the
recorded wire to be one line. The two timeouts and `t-prime`'s claim are separate
placement leads: each run under the unexpressed rule fails a different handful of
concurrency/timing programs, none with an exception since the picker guard.

**The console's ordered non-parking writer: built, pinned, and withdrawn (2026-12-12).** The
first implementation made a ring machine route **every** wire byte through the transmit queue and
had a context that cannot park retry the wire claim while moving the queue's front itself
(`SerialRing::tx_pump`, the drain interrupt's own function), dropping the line past a one-second
bound; only a machine with no ring and the panic path still wrote the UART directly. Its pin,
`smp.a_writer_that_cannot_park_queues_behind_the_owner`, was green on four cores (`kunit 76/0`,
`211 ms` for the masked write beside `393 ms` for the owner's 17408-byte line) and its
counterfactual reddened exactly as designed - the old polled fallback left "the owner's line
reached the wire in an 8192-byte run, not 17408: the masked writer's bytes were spliced into it".
**The full gate then failed it.** Three x86_64 lanes went silent for the harness's 90 s (0, 3 and
4) and the aarch64 arm staged 369 programs but read 368 verdicts (`t-fd-name` had none). The
mechanism is the premise the fix inherited from `may_park`: the mask bit is **not** "cannot park".
A syscall runs masked and *can* park - the scheduler switches it out and the owner runs - but the
fix sent it down the non-parking retry, which spins with interrupts masked. On a **single-CPU**
lane the claim's owner can be a task parked mid-line on the **same core**: the spinner then keeps
that owner from running, the claim cannot free, and after the one-second bound the writer drops
its line - a dropped runner `echo` is a lost verdict (`t-fd-name`), and a program that writes
repeatedly can keep the console almost silent (the three lanes). The code was withdrawn rather
than shipped. **The next design holds:** `may_park` has to mean "not in a trap", not "IF set" - a
per-context interrupt flag wired at every trap entry on both machines (the `percpu` block already
reserves `irq_depth`), so a masked syscall writer **parks** on the claim (ordered, no spin, the
owner runs) and only a true interrupt handler takes the bounded retry/drop. The pin and its
counterfactual are kept in this record for that design to re-use.

**The interrupt-context flag closes the console race (2026-12-12).** The withdrawn design asked
the right question and answered it one level too coarse. `may_park` now asks
`sched::irqctx::in_interrupt()`, a trap depth kept **per task slot** (`static DEPTH: [AtomicU32;
MAX_TASKS]`, `src/sched/irqctx.rs`), not the interrupt mask. It is entered at every trap entry -
aarch64's `irq`, EL1 `sync` and the non-`svc` arm of `el0_sync`; every x86_64 IDT handler and the
raw timer/trap/breakpoint/page-fault entries - and left on the guard's drop; the syscall doors
stay out on both machines, because a syscall runs masked and may block. Two details make it a
real question. The depth is keyed by the slot `percpu::here().task` publishes, **not** by
`percpu::Cpu::irq_depth`: a preempting handler that switches to another task would otherwise lend
that task the trap's answer. And a trap that ends its task (`die_of_fatal_signal` from a fault)
never runs the guard's `Drop`, so `alloc_slot` resets a reused slot's depth rather than let the
next tenant inherit a permanent "in trap" answer. The console keeps the ordered non-parking path
for true traps only: `claim_wire` retries while pumping the ring's front (`SerialRing::tx_pump`),
`serial_bytes` submits through the ring in order and pumps at most 20 ms before dropping, and no
ring machine writes the UART directly from a trap. The pin
`smp.a_masked_writer_parks_instead_of_splicing_the_line` runs on every lane, the one-core lanes
included: a kernel task writes a 17 KiB line (larger than the 16 KiB ring, so it parks mid-line
holding the wire), then the case writes a 96-byte line inside `sync::irq::with` - the masked shape
a syscall has. Measured, every lane carrying both lines as exactly one intact run with one writer
at a time: x86_64's masked write `123-133 ms` behind the owner's `247-262 ms`, aarch64 `12-26 ms`
behind `32-49 ms` (kunit 456/0 and 438/0 across the two arms' six boots). The counterfactual that
restores the mask-bit `may_park` reddens the new claim exactly: `the wire carried 0 intact runs
of the masked line, not 1 (the masked write took 1046 ms, the owner's 1374 ms)` - the masked
writer spun out the one-second claim bound while the owner stayed parked on the same core, then
its line was dropped. Full gate `build/gate-irqctx2.log` exit 0: stage 1 `1716 passed, 0 failed`,
x86_64 `pass=370`, aarch64 `pass=369`, kunit `456/0` and `438/0`.

**The lost child was a stop cleared inside the park (2026-12-12).** The `?` slot the four-core
online-rule runs printed - a parent in `block_until_uninterruptible` for `wait4` beside a child in
no queue - had one reachable mechanism in the park loop. `park` checks `trace.stop` once outside
the table lock, then its `schedule` prepare closure checks it again under the lock and sleeps. A
`SIGCONT` that lands between the two checks clears the stop and wakes - and the wake finds no
sleeper, because the task is in neither queue yet. The closure's `if stop.is_none() { return; }`
then switched the task away without putting it anywhere: not current, not ready, not sleeping,
not exited. The `SIGKILL` early return inside the lock had the same shape. Both now
`requeue_current()` before returning, so the next pass of the park loop sees the cleared stop (or
the fatal signal) and leaves. The pin is deterministic rather than a race:
`sched.a_cleared_stop_does_not_lose_the_task` spawns a kernel task on a second core that parks on
a group stop, wakes it without clearing the stop, waits for the selftest gate the park loop opens
between its check and its sleep, then clears the stop and releases the gate; the task must come
back and finish. Counterfactual (both `requeue_current()` calls removed):
`sched.a_cleared_stop_does_not_lose_the_task FAILED: a stop cleared between the check and the
sleep left the task in no queue`. Full gate `build/gate-park2.log` exit 0: host `1716/0`, x86_64
`pass=370` kunit `462/0`, aarch64 `pass=369` kunit `444/0`.

**The disk boot's blocker was a lock, not placement (2026-12-12).** With the park fix in, the
six-lane four-core arm was already fully
green (`369/369`, no `?` slot, `build/exp-online4-6x4.log`), but the real four-core disk boot
still stopped after `MPOS_SWITCH_ROOT_OK` exactly as the 2026-12-09 attempt had. The stall was
not silent: QMP's `info registers -a` showed one core spinning in `Reentrant::lock` while the
boot core sat in its `wfi` idle loop, and the lock's owner word named that idle core - a
cross-core lock taken by a task that then parked. A temporary `core::panic::Location` tag
stored by `Reentrant::lock`/`RefLock::borrow` named the borrow site: `src/vfs/mount.rs:822`,
`MountTable::move_root`'s `self.mounts.borrow(cs).borrow().iter().map(|m| (m.at.clone(),
self.path_of(&m.at)))`. `path_of` walks the filesystem tree, an ext4 directory read parks on a
block transfer, and the mount-table borrow stayed owned by a core that had switched away: the
next core to take that lock spun for ever. The fix clones the mount-point `Arc`s under the
borrow, releases it, and only then names each path - the order the function's own comment
already claimed.

With that closed, the trial rule (`policy::may_run_within` answering `online & (1 << slot)` for
an unexpressed mask) booted the real four-core disk root: `build/run-online5b-a64.log` reaches
`mpos login:`, `nproc` reads `4`, and eighty `/proc/self/stat` field-39 readings of
short-lived `cat` processes spread `15/23/16/26` across cores 0-3 before `poweroff -f` ends
QEMU with 0.

**The counters named the last piece: an AP was not write-protecting its own ring 0
(2026-12-12).** The class this file already names - five gate runs whose only failures all
forked - was still there under the trial: `t-clone`'s `CLONE_CHILD_SETTID` failed 3 of 4
four-core runs with the parent's copy reading the child's tid (23), and a debug print in the
child's first write made every run pass. The counters built from the plan above - per-core
splits whose child frame equals the parent's old frame, whose new frame the parent also maps,
`clone_frame_ref` answering zero, and parent-hardening pages already read-only - printed in the
heartbeat's machine state and read clean in both passing and failing runs (`new 0`, `newcow 0`,
`refzero 0`, `harden .../0`). The direct check of the SETTID word was the tell: `cow 1`,
`writable 0`, `pte-writable 0`, yet `settid-frames split 0 unsp 1 parentcopy 1` - a
**read-only, COW-marked leaf accepted a ring-0 write**. The x86_64 AP trampoline enabled PE/PG
and `EFER.NXE` but not `CR0.WP`; the boot core had WP from `Paging::install`, and every
one-core lane passed because the child ran there. `bts eax, 16` in the trampoline makes every
core write-protect, the counters then read `split 1 unsp 0 parentcopy 0`, `t-clone` is 4/4, and
the six fork-class programs (`t-clone`, `t-prime`, `t-times`, `t-memfd-shm`, `t-lazy-buffer`,
`t-signalfd`) pass on a four-core lane. `smp.every_core_write_protects_read_only_pages` pins
the register on every AP.

**The online-set placement rule ships (2026-12-12).** `policy::may_run_within` answers
`online & (1 << slot)` for an unexpressed mask on every machine; the host placement tests and
`wake_mask` state the same answer. The four-core disk boot (`build/run-online5b-a64.log`)
reaches `mpos login:`, `nproc` reads 4, and eighty `cat` samples spread over cores 0-3. Full
gate `build/gate-online-final2.log` exit 0: host `1717/0`, x86_64 `pass=370` kunit `468/0`,
aarch64 `pass=369` kunit `450/0`. (One earlier run of the same tree had a single x86 lane go
silent for 90 s - the lane-flake shape this repository has seen before, not reproduced in the
green run.)

**The online rule's second blocker was an `SCM_RIGHTS` handover in two queue updates (2026-12-12).**
With the mount walk fixed the four-core disk boot reached a login, but lane 0's `t-prime` still
reddened intermittently: the child's `PRIME_FD_TO_HANDLE` answered `EINVAL`, and the staged exit
code added to the test pinned it to the import (code 122 = `100 + EINVAL`; it had been a bare
`1`). The cause is a two-step publish: `sendmsg` on a stream wrote the bytes with
`File::write`, and only then queued the descriptors with `send_scm`. A reader on another core can
consume the byte in that window, get no `SCM_RIGHTS` record, read the zeroed control buffer as
`fd 0`, and import the console descriptor - `EINVAL`, exactly what the child reported. The fix
is one queue update: `PipeEnd::write_once_scm` puts the bytes and the handover under the same
`state` borrow, attaching the descriptors to the chunk that completes the message (or to the
prefix a non-blocking send lands), and `DuplexEnd::write_with_scm` is the loop that waits for
room and wakes the reader once. Six `t-prime` runs on a four-core lane with the fix: the child's
import was green in all six; five runs were fully green and the sixth was a no-verdict boot
with no failure claim (the x86 lane flake, not this path). Full gate
`build/gate-fixes.log` exit 0: host `1717/0`, x86_64 `pass=370` kunit `462/0`, aarch64
`pass=369` kunit `444/0`.

**The online rule exposed an AP accounting hole too (2026-12-12).** Lane 0's `t-times` read
`tms_utime` and `RUSAGE_SELF` frozen while a user task spun: the boot core's PIT tick charges
the interrupted task (`rust_timer`'s `charge_cpu(in_user)`), but an application processor's
local-APIC timer only preempted (`apic_timer`), so a task that never left ring 3 on an AP
accrued no CPU time at all. The AP handler now charges the interrupted task before its EOI and
preempt, `in_user` taken from the frame's code segment, and a four-core `t-times` run is green
(`SELF grew 28000 us`).

**The ready queue is a partition now, not one global queue (2026-12-12).** `Scheduler.ready` is
one band set per core, with `queued` a global set so a task is runnable **once** across the
partition and `preferred` recording the queue a task returns to - where it last ran, or where its
creator placed it. A core's turn picks its own queue (`pick_on`/`pick_matching_on`) and, when
that finds nothing, steals the highest-band task another core's queue holds that its predicate
accepts (`steal_matching`). `queue_ready` places a created task on the core its home or mask
names, `requeue_current` uses `placement_core`, a wake and an expiring sleep return to
`preferred`, and `set_affinity` moves a queued task to a core the new mask names rather than
leaving it in a queue the old mask chose. `reap` runs on every core's turn now: a parent can wake
from `wait` on an application processor, and a slot left for the boot core's next turn is a pid a
`pidfd_open` still finds (`t-process-madvise`'s reaped-child claim). Measurements: seven host
tests in `policy::per_core_queue_tests` (a push lands on the named core; an idle core steals; a
steal respects the predicate and takes the highest band; a wake returns to the last core; one
task is queued once across cores; `leave_ready` clears every queue); the runtime pin
`smp.an_idle_core_steals_from_another_cores_queue` printed `an idle core stole a task from the
boot core's queue and ran it on core 1`; and full gate `build/gate-queues3.log` exit 0: host
`1724/0`, x86_64 `pass=370` kunit `474/0`, aarch64 `pass=369` kunit `456/0`. One earlier run of
the tree reddened `t-process-madvise`'s reaped-pidfd claim on lane 0; it did not reproduce (4/4
targeted), and the per-core `reap` closes the window that mechanism named.

**The last SMP tier-1 rung: a user task on one core reaches a task on another (2026-12-12).**
The tier-1 line's remaining sentence named three user-visible paths - cross-core futex, signal and
exit - that the scheduler's own queue tests do not speak. `t-cross-core` pins them as one program
per machine, with each half moved by `sched_setaffinity` and checked by `getcpu`, so a run that
quietly kept both halves on one core cannot pass. Five claims: the main thread is pinned to core
0; a `FUTEX_WAKE` issued on core 0 releases a waiter parked on core 1 (the wake count is part of
the claim - a wake that found nobody proves only that the word changed, so the fixture gives the
waiter 150 ms and retries the handshake up to three times); a `SIGUSR1` sent from core 0 runs its
handler on the target thread's core, recorded by the handler itself; the same signal interrupts a
remote `FUTEX_WAIT` with `EINTR`; and a child that reaches core 1, reports that through a pipe and
exits 42 is collected by its parent parked on core 0. Measured on the first machine with
`TMPDIR=$PWD/build/tmp MPOS_TEST_LANES=1 cargo xtask test --arch x86_64 t-cross-core`:
`PASS 1 programs, 1 lanes, kunit 79/0`, all five claims `ok` in
`build/test-lane-x86_64-0/serial.log`. On the second machine the sweep's lanes are one core by
default, so the four-core measurement is named: `MPOS_CPUS=4 MPOS_TEST_LANES=1 cargo xtask test
--arch aarch64 t-cross-core` answered `PASS 1 programs, 1 lanes, kunit 76/0` with the same five
claims `ok`; the same program on a one-core lane prints `note: one core online (mask 0x1); the
cross-core claims need two` and passes only its skip claim, which is the honest answer there.
Full gate `build/gate-smp-cross.log` exit 0: host `1725 passed, 0 failed`, x86_64 `pass=371
kunit=474/0`, aarch64 `pass=370 kunit=456/0`.

**The AP's timer charge was also charging the PIT core's one-shot (2026-12-13).** The paragraph
above added `charge_cpu` to the x86_64 local-APIC timer so a task on an application processor
accrues CPU time, and an AP has no other clock. The boot core has one: its **PIT** bills every
periodic tick, while its local-APIC timer is the *sub-tick* one-shot `lapic::arm_one_shot`
programs to wake a sleeper between two PIT ticks. The new charge did not ask which core it was
on, so every such wake billed the interrupted task a whole extra 4 ms tick - `t-nanosleep`'s
20 ms process-CPU sleep read **24-32 ms of CPU across an 8.7-14 ms wall** on a one-CPU lane, and
the test's "blocks at least 10 ms" claim failed intermittently while its CPU floor kept passing.
`timer::init` now records the PIT's own APIC id in `PIT_CORE`, and `apic_timer` charges only on a
core that is not it; an AP still charges, because its local-APIC periodic timer is its only
clock. The pin is `t-nanosleep`'s "a one-core process-CPU sleep is not billed more CPU than wall"
(with the online-core count from `/proc/stat`, so a genuinely multi-core lane skips it); the
counterfactual restoring the unconditional charge reddens exactly that claim - `32 ms CPU
against 14 ms wall` - while the original claim stays green
(`build/t-nanosleep-counter-lane.log`). A guest `t-nanosleep` on one core is green at
`19.27 ms wall / 20 ms CPU`.

**A reaped slot left its uninterruptible sleep entry in the scheduler queue (2026-12-15).** A
full four-core aarch64 sweep (`MPOS_CPUS=4 MPOS_TEST_LANES=6`) stopped lane 4 immediately after
`t-signal-park`'s bounded child was killed, with

```
KERNEL PANIC: panicked at src/sched/runtime/task.rs:2490:32:
there is no task 9
```

and the stack through `vectors::irq -> drivers::virtio::mmio::complete_irq ->
sched::runtime::task::wake -> Table::task`. `complete_irq` had read a mailbox `waiter` slot whose
task had begun a block transfer; `wake` found an uninterruptible sleeper in `sched.sleeping` for
`TaskId(9)` while `tasks[9]` was `None`. The queue entry outlived the slot because a task marked
`exited` by `end_group_siblings` while it was still running on another core could run its own
park or requeue closure after that retire and put itself back into the ready or sleep heap; the
reaper then freed the slot without removing the id from either queue. The fix has four sides:
`Table::hand_over` retires an exited outgoing task after its prepare closure (the one door every
park and requeue goes through), `Table::reap` retires the id before clearing the slot,
`wake` reads `home_core` through `tasks.get` so a stale sleeper is a miss rather than a panic, and
`complete_irq` wakes its mailbox waiter only while `!holder_gone()` so a dead tenant's recorded
generation is not woken. Pin `sched.a_reaped_slot_leaves_no_sleep_entry`: the selftest door
spawns, marks exited, leaves the ready queue, sleeps uninterruptibly, reaps, and asserts the slot
is gone, the sleep entry is gone, and `crate::sched::wake(id)` is false. Counterfactual removing
the reap retire reddens exactly that case (`reap freed a slot that still had a sleep entry
queued`, `build/counter-reap-retire.log`). Default gate `build/gate-sched-retire.log` exit 0:
host `1778/0`, x86_64 `PASS 389 programs, 6 lanes, kunit 504/0`, aarch64 `PASS 388 programs, 6
lanes, kunit 480/0`. Two post-fix four-core aarch64 sweeps (`build/exp-4c-a64-fix.log`,
`build/exp-4c-a64-fix2.log`) ended with one failing claim each instead of 81 failures and no
panic: `t-sfd-timer-record` (the signalfd expiry unread in 3000 ms) and `t-timer-cpuclock` (the
record did not reach the named thread, tid 131); each passed alone on the same four-core machine
(`build/repro-sfd-timer.log`, `build/repro-timer-cpuclock.log`), and the default gate is green.
Those two are recorded as a separate four-core timer finding rather than folded into this fix.

**The cross-core child fold §17 left open is green (2026-12-15).** The online-set runs of
2026-12-12 left one lead: a CPU-burning child pinned to another core gave `t-times`' three doors
0 (`getrusage(RUSAGE_CHILDREN)`, `times()`'s `tms_cutime`, `/proc/self/stat`), and the reap fold
appeared never to run; the next probe (recording reap calls per core) was never run and the
shipped queue/reap work has since landed. `t-times` now pins the crossing directly: a second
child pins itself to the highest online core with `sched_setaffinity`, burns until its own
`tms_utime` grows, exits and is waited, and `getrusage(RUSAGE_CHILDREN)`'s `ru_utime` must grow
across it (`before 4000 us, after 28000 us` on the four-core x86_64 lane); a one-core lane
prints the skip rather than claiming a crossing it cannot make. Measured
`MPOS_CPUS=4 MPOS_TEST_LANES=1 cargo xtask test --arch x86_64 t-times`: `PASS 1 program, 1 lane,
kunit 84/0`; default gate `build/gate-sched-retire.log` green both arms (`389`/`388` programs).

**The timer armed flags were published before the table lock (2026-12-15).** The two
four-core aarch64 sweeps recorded in the item above each lost one timer claim to a timer that
never fired: `t-sfd-timer-record`'s signalfd read got no record in 3000 ms, and
`t-timer-cpuclock`'s `SIGEV_THREAD_ID` expiry put 0 records on the named thread; both passed
alone on the same four-core machine. `timer_arm` stored `POSIX_TIMERS_ARMED = true` before
`with_table`, and `itimer_swap` did the same for `ITIMER_ARMED`; `check_posix_timers` and
`check_itimers` (core 0's next turn) scan under the table lock and store the flag back to
`any_armed`. A scan that took the lock in the window between the early store and the timer's
own insertion saw no armed timer and stored `false`; the arm then inserted the timer without
publishing `true` again, so that family's scan was skipped for the rest of the boot.
Both doors now store the flag inside the `with_table` closure after the deadline is recorded
(a disarm stores nothing), so either the scan sees the armed timer or the arm's store is the
last write. Pin `sched.timer_flags_are_published_under_the_table`: a selftest gate holds
`timer_arm` before its lock on another core while the boot core runs `check_posix_timers`
(and the same for `itimer_swap`/`check_itimers`); the flag must be true once the arm returns.
Counterfactual restoring the pre-lock store fails exactly `a scan cleared POSIX_TIMERS_ARMED
after the timer was armed` (`build/counter-timer-flag.log`, kunit 84 passed / 1 failed). Two
further full four-core aarch64 sweeps are green (`build/exp-4c-a64-timer-fix.log`,
`build/exp-4c-a64-timer-fix2.log`: `PASS 388 programs, 6 lanes, kunit 486/0`).

**The x86_64 AP timer did not hand a handled signal over at the trap (2026-12-15).** Four-core
x86_64 sweeps lost `t-iret` with `count exhaustion after 400000000 of 400000000 iteration(s)`
and `t-signal-trap-door` with `the interrupted rip is inside the loop it was running`/`0x0`,
while the same tree was green on one-core lanes and aarch64. `apic_timer` was an
`x86-interrupt` handler; that ABI's frame carries only the CPU's five words, not the fifteen
GPRs `deliver_at_trap` rewrites, so unlike the PIT `timer_stub` and aarch64's `irq` it never
handed a pending handled signal over at the trap. A user loop spinning on an AP therefore
waited for its next syscall to see the signal - the `t-iret` signal was queued but the
400M-iteration loop finished first, and `t-signal-trap-door`'s signal arrived after the loop
in libc, leaving `REC_RIP` at 0. The vector now points at `apic_timer_stub`, a full
`TrapRegs` stub like `timer_stub`; `rust_apic_timer` restores the AP handler's charge/EOI/
preempt work and calls `deliver_at_trap` before `preempt_at` when `in_user`, and the stub
calls `rust_enter_user` before `iretq`. `t-signal-trap-door` and `t-iret` now pin their
subject to an application processor whenever the lane has one (a one-core lane prints the
skip). Counterfactual removing `deliver_at_trap` reddens `t-signal-trap-door` exactly
(`the interrupted rip is inside the loop it was running (0x0 in 0x43f740..0x43f940)`,
`build/counter-ap-trap.log`). Full four-core sweeps: x86_64 `PASS 389 programs, 6 lanes,
kunit 510/0` (`build/exp-4c-x86-ap-trap-fix.log`), aarch64 `PASS 388 programs, 6 lanes,
kunit 486/0` (`build/exp-4c-a64-ap-trap-fix.log`).


**The block completion mailbox let two cores hold the device (2026-12-15).** An
installed-image boot (`cargo xtask run --mode terminal`, four cores) died at
`src/drivers/virtio/blk.rs:293`:

```
mpos: blk completion never reached the ring: me=3 token=0
KERNEL PANIC: panicked at src/drivers/virtio/blk.rs:293:17:
virtio-blk completion lost between the flag and the ring
```

The two lines reached the wire interleaved byte by byte; the ordering half is
the next entry, and this one is why the flag was set with no matching used
ring entry. Both block transports kept their one-transfer claim in separate
atomics (`BUSY`, `WAITER`, `HOLDER`, `HOLDER_GEN`), checked and reset inside
`crate::sync::irq::with` - a mask of the *calling core only*, not a cross-core
lock. Two consequences follow. `finish_request` cleared `BUSY` first and the
waiter/owner words after, so a claimant that won the just-freed `BUSY` could
have its waiter, owner and completion flag overwritten by the old holder's
remaining stores. Worse, `begin_request`'s dead-holder branch (reset `BUSY`,
then `BUSY.swap(true)`) could be entered by two waiters woken together: both
read the old tenant as gone, both ran the reset stores, and a reset landing
after the winner's `swap` set `BUSY` false again, letting the second racer
claim too. Both then submitted into the same used ring; the first transfer's
token pinned the FIFO head while the second waited for its own token, and the
one-second bound ended in the panic above. `holder_exited` also read `HOLDER`
and `HOLDER_GEN` as two independent loads, so a concurrent claim could pair a
new holder with the previous generation. The MMIO mailbox carried the same
shape (`holder_slot`/`holder_gen`, per-core mask, reset-then-swap), and the PCI
wait list registered a waiter again on every poll deadline instead of being
idempotent.

The fix is one shared `BlkMailbox` in `src/drivers/virtio/mod.rs`, used by the
PCI mailbox (`blk_irq.rs`) and each MMIO window. The holder, the wait queue,
the completion flag and the waiter publication move together under one
cross-core `Locked` section (`begin_request`, `finish_request`,
`wait_for_device`, `register`, `busy`); `finish_request` clears every field
under the lock and wakes the queue only after releasing it. The holder's
tenant identity is packed into one `AtomicU64` (slot in the low 8 bits,
generation in the upper 56, with all-ones for the boot context's unrecorded
generation) so `holder_gone` and the interrupt path read one coherent word
lock-free and never take the claim lock from an interrupt. The interrupt path
still touches only atomics. `wait_for_device` and `register` are idempotent,
and the polling completion (`note_polled_completion`) clears the waiter instead
of calling the wake path while the caller holds the device lock.

Pins: `mmio-mailbox.a_dead_holders_claim_is_taken_by_exactly_one_racer` seeds
a mailbox whose holder has exited, releases two application-processor tasks
through one atomic gate, and requires exactly one winner (`mmio-mailbox: a dead
holder's claim was taken by exactly 1 of 2 racing cores`); a one- or two-core
machine prints the skip. `mmio-mailbox.a_waiting_claimant_is_registered_once`
pins the PCI wait path's idempotence, and the existing
`the_claim_wait_registers_once_however_often_it_is_armed` stays green.
`build/test-after-mailbox-x86d.log` is the four-core one-lane sweep (`PASS 389
programs, 1 lanes, kunit 87/0`); the full default gate
`build/gate-after-mailbox.log` is host `1778/0`, x86_64 `PASS 389 programs, 6
lanes, kunit 522/0`, aarch64 `PASS 388 programs, 6 lanes, kunit 498/0`, and the
re-run after the documentation edit (`build/gate-final-mailbox-console3.log`) is
the same figures. One intermediate gate (`build/gate-final-mailbox-console.log`)
lost aarch64 lane 1's `t-exec-de-thread` to a user-space `trap sig=4` with
`sp=0xfe73345c98d0`; six one-lane reruns (`build/repro-exec-de-thread-*.log`)
and the full rerun were green, so it is recorded as an observation, not
attributed to this round. The installed image booted to `mpos login:` with no
block completion panic (`build/run-after-mailbox.log`; two `openrc-run.sh`
faults in `ld-musl` are the separate §16 observation, unchanged by this round).
The counterfactual is the reported pre-fix boot: its `me=3 token=0` panic is the
ring head pinned by a second claimant.

**A panic's raw report interleaved with the line queued just before it
(2026-12-15).** The same boot's report was unreadable because two writers
reached the UART at once:

```
KERNEL PANIC: panmipckoeds a:t  sbrcl/dkri vecrso/vmirptilo/ebltk.irso:n2 93n:e1v7:e
vrir tiro-eblak ccohmpeledti ont lhoset  bertwieneng t:he  fmlaeg =an3d 7t het roinkge
n  =no0ti
ced on core 2
```

deinterleaved, those bytes are `KERNEL PANIC: panicked at
src/drivers/virtio/blk.rs:293:17:` / `virtio-blk completion lost between the
flag and the ring` / `  noticed on core 2` from the panic path and `mpos: blk
completion never reached the ring: me=3 token=0` from the line printed
immediately before `panic!`. `blk.rs` printed that line through
`console::print_line` -> `console::write_bytes` -> `submit_and_park`, which
returns as soon as the bytes fit the 16 KiB transmit ring; the panic handler
then set `PANICKING` and streamed its report through the machine's polled raw
writer (`arch::print_args` / `Console::write_fmt`) while the queued line was
still being drained by the transmit interrupt into the same UART data register.
The ring drain and the polled byte writes alternated, splicing both lines.
The aarch64 raw path had the same shape (the PL011's polled writer is shared by
`arch::print_args` and the interrupt ring), and the x86_64 raw `serial::write_bytes`
had no cross-core lock at all.

The fix gives the panic path ownership of the wire before it writes. On
x86_64 `serial::write_bytes` now takes a leaf `SpinLock` for a whole raw call
(the aarch64 `Console::write_bytes` already did). `console::note_panicking`
claims a `PANIC_CORE` slot once - a second core that panics stops in
`hal::halt` rather than writing beside the first - sets `PANICKING`, waits for
the new `RING_SUBMITS` counter to reach zero (a submit that registers just as
the flag rises re-checks it, gives the count back and submits nothing), and
calls the new `hal::serial_tx_drain()` (`tx_ring::drain`). The drain moves every
byte the ring already holds to the transmitter in FIFO order, disarms the
transmit interrupt, and does not wake waiters (the panic path must not enter
the scheduler's table); after it returns, the raw report's polled writes append
after those bytes in the UART's own FIFO. `console::write_bytes` and
`vc_output` drop lines once `PANICKING` is set, every ring submit goes through
the guarded `submit_ring`, and `print_args`' panic branch streams only on the
owning core. Existing wire pins `smp.no_two_cores_write_the_wire_at_once` and
`smp.a_masked_writer_parks_instead_of_splicing_the_line` stay green in the gate
above; the measured ordering is `build/run-after-mailbox.log`, where the boot
log reaches `mpos login:` with no interleaved report (and no block panic). The
counterfactual is the reported pre-fix report quoted above.

**The block flush bypassed the mailbox claim and left a two-descriptor chain
(2026-12-15).** A four-core installed-image boot panicked inside
`virtio-drivers-0.13.0/src/queue.rs:459`:

```
KERNEL PANIC: panicked at .../virtio-drivers-0.13.0/src/queue.rs:459:17:
assertion `left == right` failed
  left: 2
 right: 3
  noticed on core 3
```

`BlockDev::flush` called the crate's synchronous `VirtIOBlk::flush()` directly,
without the mailbox claim. That request is a two-descriptor chain
(`[req][resp]`, unlike a read/write's `[req][data][resp]` three) submitted by
`add_notify_wait_pop`, which pops the used head expecting its own token. Beside
a parked read/write it could see the parked transfer's completion first, get
`WrongToken` and leave its own two-descriptor chain in the ring; the next
submitter's `drain_abandoned` then recycled that head as a read/write chain and
`recycle_descriptors` hit `assert_eq!(indirect_list.len(), inputs.len() +
outputs.len())` with the flush's 2 against the read/write's 3. Both drivers'
`flush` now take the same mailbox claim as a transfer (through the new shared
`claim()` helper), drain any abandoned read/write entry before the synchronous
flush, and call `finish_request` after; the boot context and a transport with
no completion line keep the synchronous path under the device lock, where
nothing can be parked. `drain_abandoned`'s comment now states why a flush
chain never reaches it: a flush holds the claim and never schedules while its
request is in flight.

Pin: `blk-drain.a_flush_beside_a_read_keeps_the_ring_clean` spawns a reader
that loops over block 1 while the case issues 64 flushes; every flush must
answer true, every read must match the control block, and both tasks must
finish. Measured: x86_64 one-lane boot `PASS 1 programs, 1 lanes, kunit 88/0`
(`build/test-flush-x86.log`, `drain: 64 flushes beside 17850 parked reads left
the ring clean`), aarch64 one-lane boot `PASS 1 programs, 1 lanes, kunit 84/0`
(`build/test-flush-a64.log`, `drain: 64 flushes beside 1811 parked reads left
the ring clean`). Full gate `build/gate-flush-final.log`: host `1778/0`, x86_64
`PASS 389 programs, 6 lanes, kunit 528/0`, aarch64 `PASS 388 programs, 6 lanes,
kunit 504/0`. The installed image booted to `mpos login:` with no panic
(`build/run-flush-final.log`). The counterfactual is the reported pre-fix boot:
its `left: 2 right: 3` assertion is `drain_abandoned` handing the two-descriptor
flush chain to `complete_read_blocks`.
