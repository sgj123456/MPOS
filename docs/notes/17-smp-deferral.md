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
