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

