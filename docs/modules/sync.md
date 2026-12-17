# sync

**Home:** `src/sync/` (implementation in the `mpos-spin` leaf, `crates/spin/`) · **Owns:** the lock
primitives, and the one rule each shape keeps

## What it owns

`src/sync/` is unusual among these pages: it is almost entirely a *written contract*, not a body of code. `src/sync/mod.rs` holds no types; `src/sync/spin.rs` re-exports the `mpos-spin` leaf crate, so kernel code keeps naming …

## How the leaf is built

`Reentrant` is re-entrant by owner word and depth: `lock()` takes a free word, and a second take from the same core increments a depth instead of spinning. The "same core" answer comes from an injected hook (`set_core_index`, installed by …

## What this module deliberately does not own

The *blocking* half of concurrency. `sched` owns `block_until`, `block_until_on` and `block_until_nanos`, and the discipline that goes with them — *lock, poll, try, unlock, park* — is stated in `src/net/mod.rs` and `docs/ARCHITECTURE.md` …

## Key files

The edges — who may call this module and whom it may call — are `docs/ARCHITECTURE.md` §2/§3. There is no trait or entry point here that another module links against; the "contract" is the invariant each caller of `critical_section::with` …

_Anchors:_
- The edges — who may call this module and whom it may call — are `docs/ARCHITECTURE.md` §2/§3. There

## What userspace sees

Nothing. `sync` is a purely kernel-internal concern, and a lock bug in it surfaces to userspace as a hang, a lost wakeup or a stall rather than as any errno. There is no row here for `docs/uapi/` to own.

## Pins

The leaf's own contract is pinned by four host tests in `src/sync/spin.rs` and the lock-class test in `crates/spin/src/lib.rs`, and they pin the *shape* rather than the machine's contention:

## Evidence and open work

`docs/ARCHITECTURE.md` §7 is the model and the rules. The measurement that a re-entrant spin lock is not enough on its own, the ext4 cache's `CsMutex` + `with_mount` shape, and the per-processor blocks that came with the same landing are …

