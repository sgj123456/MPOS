# sync

**Home:** `src/sync/` (implementation in the `mpos-spin` leaf, `crates/spin/`) · **Owns:** the lock
primitives, and the one rule each shape keeps

## What it owns

`src/sync/` is unusual among these pages: it is almost entirely a *written contract*, not a body of
code. `src/sync/mod.rs` holds no types; `src/sync/spin.rs` re-exports the `mpos-spin` leaf crate, so
kernel code keeps naming `crate::sync::spin::…` while the primitive itself lives where the pure crates
and the machine layer can also reach it (the terminal's screen grid names the same lock, and neither
of those may depend on the kernel).

Three shapes live in the leaf, and *which* shape a call site needs is the only question this module
asks. The model they serve — the three layers, the five rules R1–R5, and the measurements behind them
— is `docs/ARCHITECTURE.md` §7; this page does not restate it.

| Shape | Guards | Its rule |
|---|---|---|
| `critical_section::Mutex<RefCell<T>>` | one core's state: the run queue, a device's registers, the console, a task's own fields | masks this core's interrupts, which *is* exclusion on one core. Each port supplies it: `arch/src/arch/{x86_64,aarch64}/critical.rs` read the flag *before* masking, so a nested section records "interrupts were off" and only the outermost re-enables |
| `sync::spin::CsMutex<T>` | state two cores may touch: the task table, a filesystem cache, a socket's receive queue, the entropy pool | keeps the `critical_section::Mutex` call shape (`borrow(cs)`) but the `CsRef` carries a `Reentrant` guard, so the exclusion lasts until the borrow **ends**. A re-entrant lock alone does not stop two cores holding the same `RefMut` — that is R1 |
| `SpinLock<T>` | four *sequences* rather than values: `mm`'s `PMM_LOCK` and `KernelHeap`'s second field, `sched`'s `RELEASE_CROSS`, `arch`'s `tx_ring::RING_LOCK` | masks nothing, so it may only be held where no preempted task on this core can already hold it, and it is taken **inside** a critical section, never instead of one (R5) |

`spin::Mutex` is never used: busy-waiting on a lock held by a task this same core just preempted would
deadlock. `spin::Once` is for one-time hardware initialisation that must happen exactly once —
`arch::x86_64::gdt`, `arch::x86_64::idt`, and `src/board/x86_64.rs`'s `DATA_DEV`.

## How the leaf is built

`Reentrant` is re-entrant by owner word and depth: `lock()` takes a free word, and a second take from
the same core increments a depth instead of spinning. The "same core" answer comes from an injected
hook (`set_core_index`, installed by `src/board/flow.rs` before any second core exists) because this
is a leaf crate and cannot read `hal`; until it is installed every context is the boot core's. A
waiter that spins past `SPIN_REPORT_AFTER` calls an injected report hook **once**, so a machine that
has stopped scheduling names the core holding the word instead of saying nothing at all — the hook is
a function pointer for the same reason: this crate cannot name a console.

`SpinLock` and `Reentrant` are written to Linux's `spinlock_t` contract: acquire and release are
`Acquire`/`Release`, so the protected writes are ordered around the lock and nothing else needs a
fence.

## What this module deliberately does not own

The *blocking* half of concurrency. `sched` owns `block_until`, `block_until_on` and
`block_until_nanos`, and the discipline that goes with them — *lock, poll, try, unlock, park* — is
stated in `src/net/mod.rs` and `docs/ARCHITECTURE.md` §7, because a sleeping wait is the scheduler's
business and this module is the lock's. The rule they share is **never sleep holding a lock**; a
section that parks while holding one has stopped the core that could release it, and with two cores
the *other* core may be the one that needs the word.

## Key files

| File | What lives there |
|---|---|
| `src/sync/mod.rs` | the doctrine in prose: which lock for which state, never `spin::Mutex`, `spin::Once` for one-time init |
| `src/sync/spin.rs` | the re-export of `mpos-spin`, `install_core_index`, and the host tests that pin the primitive's contract inside the kernel library |
| `crates/spin/src/lib.rs` | the implementation: `SpinLock`, `Reentrant`, `CsMutex` and its `CsRef` guards |
| `arch/src/arch/{x86_64,aarch64}/critical.rs` | each machine's `critical_section::Impl` |
| `docs/ARCHITECTURE.md` §7 | the model and R1–R5, which this page points at instead of repeating |
| `src/net/mod.rs` | the working copy of *lock, poll, try, unlock, park* |

The edges — who may call this module and whom it may call — are `docs/ARCHITECTURE.md` §2/§3. There
is no trait or entry point here that another module links against; the "contract" is the invariant
each caller of `critical_section::with` or `CsMutex::borrow` keeps, and §7 states it.

## What userspace sees

Nothing. `sync` is a purely kernel-internal concern, and a lock bug in it surfaces to userspace as a
hang, a lost wakeup or a stall rather than as any errno. There is no row here for `docs/uapi/` to own.

## Pins

The leaf's own contract is pinned by four host tests in `src/sync/spin.rs`, and they pin the *shape*
rather than the machine's contention:

- `a_lock_is_free_until_it_is_taken_and_free_again_after`
- `a_second_taker_is_told_the_lock_is_busy`
- `the_guard_is_the_only_way_in_and_it_releases_on_drop`
- `a_cross_core_cell_reads_and_writes_inside_a_critical_section` — the `CsMutex` call shape the kernel
  uses, run under the host's `critical_section` implementation.

What is *not* pinned by a test of its own is the doctrine: a `spin::Mutex` or a mis-shaped lock is
visible in a diff, not in a red gate. What is pinned is the behaviour that depends on it — `t-futex`,
`t-epoll`, `t-tty-eintr`, `t-tty-vtime`, `t-eventfd`, `t-pipe2` and the console's transmit-ring parking
path (`t-tty-*`), plus the boot's own serial checks. Those tests would fail if a wait deadlocked, but
they are tests of `sched`/`console`, so the pin list here is genuinely an indirect one.

The cross-core half is pinned where it broke: the `RefCell already borrowed` sites became `CsMutex`
one at a time, each with the boot that caught it (`docs/notes/` §13.16 for the ext4 cache and the
primitive's origin; the later conversions — `vcmux`, `uevent`, `packet`, `rand` — carry their own
measurements in the same ledger).

## Evidence and open work

`docs/ARCHITECTURE.md` §7 is the model and the rules. The measurement that a re-entrant spin lock is
not enough on its own, the ext4 cache's `CsMutex` + `with_mount` shape, and the per-processor blocks
that came with the same landing are `docs/notes/` §13.16. The idle-halt cost and the "a wake nobody
re-reads is a wait that never ends" reasoning are `docs/notes/` §10.2 and §12.4a. `docs/ROADMAP.md`
owns the remaining work: the tier-2 conversion that would let a `SpinLock` replace a
`critical_section` site, which needs the preemption-point audit §7's rules are the precondition for.
