# SMP: the deferral, and how it ended

This file was written when the kernel was uniprocessor by construction and the multi-core conversion
was a *named deferral* with triggers. **The deferral ended.** What follows is the part that is still
true (the instrument it built, and the price tags a single-core design still pays), then a short record
of what closed it. The model as it stands is `docs/ARCHITECTURE.md` §7; the remaining work is
`docs/ROADMAP.md`'s SMP entry.

## The instrument: `sched::latency`

`sched::latency` records one span per syscall: the gates call `hal::kernel::note_syscall_enter` /
`note_syscall_exit` (both arches), the span between two `since_boot_nanos` readings folds into a
store-if-greater maximum, a count over the 10 ms slow threshold (two ticks), and a 64-bucket log-2
histogram — which makes a real **p99** computable, not just a maximum. Reads: `snapshot()` and
`percentile(p)`; the `heartbeat` feature prints `syscall max=…us slow=… samples=…` beside the block
layer's own `max-wait` line. The same file carries the per-core last-syscall ledger and
`machine_state()`, which `^A s` and `/proc/sysrq-trigger` render. Pins:

* host tests in `sched::latency` (`#[cfg(test)]`): bucket arithmetic, store-if-greater, the
  histogram/counts invariant, percentile ranks;
* `sched` suite cases `syscall_spans_are_recorded_through_the_bridge` (the full `hal::kernel` bridge
  is walked) and `the_span_record_reads_as_percentiles` (histogram and maximum are one record — the
  top bucket's bound covers the recorded maximum).

What the boot cases *cannot* reach are the two two-line hook insertions in the gate bodies themselves
(a boot suite runs before any ring-3 entry); their check is the heartbeat line on a `heartbeat` boot —
the count moves only if a gate called the instrument. `cpustat`'s "we do not time handlers" note names
this module as the exception's neighbour: handler stretches stay untimed because they are
architecturally bounded by their own bodies.

## The price tags a single-core design pays, and which of them SMP removed

The old file listed four. Three survive the conversion, because they are properties of *masking*, not
of having one core:

1. **Interrupt latency bounded by the longest masked stretch.** A tick and every device line wait at
   the controller until the gate restores `IF`/`DAIF`. No NMI exists to pierce a running gate.
2. **No watchdog path.** A kernel-mode loop that never gates and never parks is observed only through
   the heartbeat going silent; nothing can interrupt it by force. `latency`'s quiet-ms reading and the
   boot's progress heartbeat are the substitute.
3. **Tick/stime precision.** Kernel-mode work between gate boundaries is not sampled; the `utime`/
   `stime` split depends on where ticks land.

The fourth — "SMP is a rewrite, not a patch" — is the one that stopped being a price and became work
that got done, in rungs, each with its measurement.

## How the deferral ended

Not by a trigger firing on the instrument, but by the instrument's premise eroding: the tree had
already grown the pieces a second core needs (a per-processor block, per-core interrupt stacks,
per-core `currents`, a scheduler slot per core, per-core TSS and `swapgs` scratch, an AP tick, a
cross-core table lock), and the remaining distance was smaller than the audit the old file priced at
tier 1. The measurements that closed each rung — `3 distinct of 3` per-processor blocks, `4 of 4
core(s) entered their own scheduler loop`, `table_lock_holds_across_cores` at 16000 entries, the
per-task IPI that broke the boot's frame and the batch wake that replaced it — are
`docs/notes/` §13.16 and §15.52. What still stands between the model and Linux's answer is one named
gap, not a tier: a task that never expressed an affinity mask stays on the core it was born on, because
a stolen user task needs a per-core kernel mapping and SIMD save state this machine does not restore
yet (`docs/notes/` §13.16, `docs/modules/sched.md`).

## Verification

| Command | What it proves |
|---|---|
| `cargo test -p mpos --lib --target x86_64-unknown-linux-gnu` | the instrument's arithmetic (histogram, max, percentiles) |
| `cargo xtask depgraph` | no new `crate::` edge outside the ratchet |
| `cargo xtask clippy` | no new lint carried |
| `cargo xtask test` | the `sched` suite green including the two span cases; `=== SUMMARY` and exit code 33 |
| heartbeat boot log | `syscall max=… slow=… samples=…` moves — the gate hooks are live |
