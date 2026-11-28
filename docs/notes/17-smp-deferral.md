# SMP as a named deferral — the collision theorem, the tiers, the triggers

## What is deferred, and why

The kernel could become a multi-core kernel, and for now does not. The
uniprocessor model this kernel actually runs — every kernel-mode span with
interrupts masked, mutual exclusion carried by one `IF`/`DAIF` bit, shared
state behind `critical_section::Mutex<RefCell<T>>` — is not a temporary
stand-in awaiting SMP. It is a **design with its own proof of correctness**,
and this file records the analysis that says: *on this project's current
goals it is the near-optimal choice, the costs of leaving it are quantified,
and the conditions for leaving it are named before anyone is tempted to
re-litigate them from enthusiasm.*

The decision deferred here is therefore: **convert the kernel to symmetric
multi-processing.** Everything below is the reasoning that binds the deferral
to measurements rather than to taste, and the instrument that keeps the
decision honest while it stands.

## Why the current model is the near-optimal answer on one core

The concurrency model is derived from one fact and one theorem.

**The fact:** on a uniprocessor, the only sources of re-entrancy are
interrupts and task switches, and the tick can be latched. Disabling
interrupts *is* mutual exclusion — there is no second core to contend with,
so a lock's arbitration role ("others queue at the door") has no object to
arbitrate. `acquire` always succeeds immediately; contention is impossible by
construction, not by discipline.

**The theorem:** the one collision pair a uniprocessor cannot resolve any
other way is **task vs same-core handler**. A handler is not schedulable — it
is in no queue, so time slicing cannot rescue a spin; the holder it waits for
is frozen at the interrupt point until the handler returns. The wait cycle is
a fixed point the scheduler cannot break, and the only escape is to prevent
its formation: **hold ⇒ mask**. Every other pair has a mask-free correct
answer (sleeping locks for task-vs-task on one core, plain CAS locks across
cores), which is why Linux's sync API family splits the way it does.

Choosing the global mask over per-site masks then costs almost nothing on one
core: two clock reads at the gate, one bit, and the whole per-site tax —
thousands of `irqsave` calls, lock-order discipline, lockdep-class tooling —
is replaced by a single invariant the compiler helps enforce through the
`borrow(cs)` token. What the model buys is not mutual exclusion (free anyway);
it is the elimination of an entire bug class: a forgotten critical section
around shared data is mostly harmless here, because nothing can run in the
window anyway. SMP removes that structural safety.

## What conversion costs (the tiers, measured against the 230 k-line tree)

The tree carries **1 322 critical-section call sites/types** and ~90 global
shared ledgers; `sched` alone is ~50 k lines with the single-owner `&mut
Table` at its heart. The work splits into tiers:

| Tier | Scope | New lines (est.) | Lines touched (est.) |
|---|---|---|---|
| 1 — runs | Two cores boot, per-CPU `current`, tasks distributed, minimal lock conversion | 8–15 k | 30–50 k |
| 2 — correct | SpinLock/`preempt_count` family, per-CPU run queues and load balance, SMP boot + IPI (both arches), **TLB shootdown**, cross-core-correct signal/futex/ptrace/exit, IRQ affinity | 25–40 k | 60–80 k |
| 3 — aligned | Linux's scheduling features: full load balancing, EAS, cgroup CPU controllers, RCU/seqlock de-locking paths | unbounded — `kernel/sched/` alone is ~100 k lines | continuous |

The dominant cost is **not the new code**. It is the contract re-signing:
under the old model, bare shared data was *provably* safe; under the new one,
every one of the 1 322 sites must answer "which lock, which order, does the
handler take it". A forgotten answer is not a warning — it is a silent data
race, the class of bug whose shape is intermittent, load-dependent, and
unreproducible. The audit is the engineering; the line counts are its trace.

## The four price tags the current model already pays

The deferral is not free-riding. The single-core model explicitly spends:

1. **Interrupt latency bounded by the longest masked stretch.** A tick and
   every device line wait at the controller until `sysretq`/`eret` restores
   `IF`. No NMI exists to pierce a running gate.
2. **No watchdog path.** A kernel-mode loop that never gates and never parks
   can be observed only through the heartbeat going silent; nothing can
   interrupt it by force.
3. **Tick/stime precision.** Kernel-mode work between gate boundaries is not
   sampled; `utime`/`stime` split depends on where ticks land.
4. **SMP is a rewrite, not a patch** — the item this file defers.

The instrument below exists to keep price 1 and 2 *measured* while the
deferral stands: if a workload's tail says the stretches are long, the
deferral's premise is falsified and the tiers above come off the shelf.

## The instrument

`sched::latency` records one span per syscall: the gates call
`hal::kernel::note_syscall_enter` / `note_syscall_exit` (both arches), the
span between two `since_boot_nanos` readings folds into a store-if-greater
maximum, a count over the 10 ms slow threshold (two ticks), and a 64-bucket
log-2 histogram — which makes a real **p99** computable, not just a maximum.
Reads: `snapshot()` and `percentile(p)`; the `heartbeat` feature prints
`syscall max=…us slow=… samples=…` beside the block layer's own
`max-wait` line. Pins:

* host tests in `sched::latency` (`#[cfg(test)]`): bucket arithmetic,
  store-if-greater, the histogram/counts invariant, percentile ranks;
* `sched` suite cases `syscall_spans_are_recorded_through_the_bridge` (the
  full `hal::kernel` bridge is walked) and
  `the_span_record_reads_as_percentiles` (histogram and maximum are one
  record — the top bucket's bound covers the recorded maximum).

What the boot cases *cannot* reach are the two two-line hook insertions in
the gate bodies themselves (a boot suite runs before any ring-3 entry); their
check is the heartbeat line on a `heartbeat` boot — the count moves only if a
gate called the instrument. `cpustat`'s "we do not time handlers" note now
names this module as the exception's neighbour: handler stretches stay
untimed because they are architecturally bounded by their own bodies.

## The triggers — when the deferral ends

Any one of these starts the work, and none of them is enthusiasm:

1. **The instrument convicts the model.** A real workload (gate sweep, a
   weston session, a large build in the guest) whose `syscall max` or p99
   sits at tens of milliseconds says the masked stretches are pricing out
   interactivity — measure first, then convert.
2. **A user program genuinely needs cores.** A parallel workload that runs
   correctly but is pinned to one core's throughput by construction.
3. **The single-core surface is quiet.** The trap table stops growing, the
   named ABI gaps close, and the gate runs green without new entries — the
   point at which re-signing the concurrency contract no longer races
   semantic fixes.

Until a trigger fires, the standing instructions are the cheap ones: new
shared state keeps going behind the `Mutex<RefCell>` token (the migration
seam `sync`'s header reserves), and the instrument keeps measuring.

## Verification

| Command | What it proves |
|---|---|
| `cargo test -p mpos --lib --target x86_64-unknown-linux-gnu` | the instrument's arithmetic (histogram, max, percentiles) |
| `cargo xtask depgraph` | no new `crate::` edge outside the ratchet |
| `cargo xtask clippy` | no new lint carried |
| `cargo xtask test` | `sched` suite green including the two new cases; `=== SUMMARY` and exit code 33 |
| heartbeat boot log | `syscall max=… slow=… samples=…` moves — the gate hooks are live |
