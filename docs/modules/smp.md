# smp

**Home:** `src/smp.rs` (+ `src/smp_kunit.rs`, `arch/src/arch/<machine>/smp.rs`) · **Owns:** the
processor registry, the landing/job protocol between cores, and the measurements that say more than one
core is really running

## What it owns

The registry of processors the firmware described, the protocol by which the boot processor starts the others, and the counters the boot uses to prove that a second core did something. It is the *bookkeeping and the seam*; it is not the …

### The wake, and why it is not free

A parked core is asleep in `idle`/`wfi` and is not looking at the ready queue. `wake_core` is a LAPIC IPI on x86_64 and an SGI on aarch64; `wake_application_processors` is the batch form. Three traps, all measured:

## Key files

## Contracts

- **Nothing here starts a processor.** The registry is bookkeeping; `arch::start_application_processors` is what jumps. A core that lands attaches its `percpu` block, marks itself online and runs the job it was given. - **A job runs on the …

## What userspace sees

Five doors describe the processor set, and they must all say the same thing — a reader sizes a thread pool from whichever it happens to open.

## Pins

The boot's own suite, `src/smp_kunit.rs` — 14 cases. On a machine with one core the seven that need a second core answer honestly by skipping, which is why the sweep pins the core count to `1` by default (`MPOS_CPUS` overrides it) …

## Evidence and open work

The bring-up and its traps are `docs/notes/` §13.16 (`3 of 3 application processor(s) ran the kernel's landing code`, the per-processor blocks, the exception storm) and §15.52 (the per-task IPI that broke the boot's frame). The `#PF at …

