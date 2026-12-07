# percpu

**Home:** `src/percpu.rs` · **Owns:** the block each processor owns, and how code on that processor
finds it

## What it owns

One `Cpu` block per processor, and nothing else. The block is the shape SMP needs before any tier
above it can hold per-core state: the uniprocessor model reads "which task is running" out of a single
global, which is correct only while exactly one core runs kernel code, and the same code runs on every
processor. `here()` answers "this processor's block" without a lookup structure, so a caller that
needs its own answer cannot accidentally read another core's.

| Field | What it is | Who writes it |
|---|---|---|
| `id` | the firmware's id (x86_64 LAPIC id, aarch64 `MPIDR_EL1`) | `init`, once per processor |
| `task` | the task this processor is running, or `NONE` | `sched`'s `enter`, on every dispatch |
| `irq_depth` | how deep this processor is inside interrupt handlers | **nothing** — see below |
| `need_resched` | "a wake aimed at this processor" | **nothing** — see below |
| `dispatched` | how many tasks this processor has dispatched, the scheduler excluded | `sched`'s `enter` |

`MAX_CPUS` is `8`, the same number `smp::MAX_CPUS` carries: the firmware's ceiling for a machine this
kernel claims to run. A machine reporting more boots as if it had eight and says so.

### How `here()` finds the block

Not through a per-core register. On x86_64 this kernel's `swapgs` scratch (`gdt::EntryScratch`, kept
in `IA32_KERNEL_GS_BASE`) already owns GS in ring 0, and `%fs` belongs to the user's TLS — so the
register a per-CPU base would normally use is taken. `here()` therefore indexes the table with the
machine's own processor id, one register read and no lookup structure. That read is a memory-mapped
access on x86_64, so the next rung (the scheduler's per-core run queue) should carry the id in a
per-core scratch word rather than re-reading it per switch; the table, not the addressing, is what this
module lands. On a host build there is no register a test can install into, so `install` records a
fixed index the test may set, and the host suite pins the table's arithmetic rather than the machine's
addressing.

## Key files

| File | What lives there |
|---|---|
| `src/percpu.rs` | `MAX_CPUS`, `NONE`, `Cpu`, the `CPUS` table, `init`/`install`/`attach`/`here`/`of`/`slot_ids`/`attached` |

## Contracts

- **A block is per processor, and `here()` is the only way to ask for "mine".** A caller on another
  core that wants to *observe* a processor uses `of(id)`; a caller that uses `of` where it meant
  `here` reads a stranger's answer, which is the mistake this module exists to make impossible.
- **The block is `static` and every field is atomic**, because the core that owns a block is not
  necessarily its only reader — the boot processor reads another core's block to report it.
- **`slot_ids()` is for a reader that must walk the table** rather than name a processor. A slot
  nothing has attached reads `0`, and no processor of this machine is id 0 unless it said so.

### Two fields with no writer, and what they are not

`irq_depth` and `need_resched` are declared and initialised and **no code in the tree reads or writes
either of them**. They are the Linux shape this kernel does not have yet, and a reader must not take
their presence as a statement that the mechanism exists:

- **`need_resched`** is Linux's "set it in the interrupt, act on it on the way out". This kernel does
  not do that: `preempt_now` calls `schedule` **directly from interrupt context**. There is no
  `need_resched` round trip, and therefore no `preempt_count` anywhere in the tree either — the
  concept "this region may not be preempted" does not exist here. `IRQ_FRAME_RESERVE` in `sched`'s
  runtime carries what `preempt_count` would have carried.
- **`irq_depth`** is the same absence stated as a counter: nothing asks "am I in an interrupt", so
  nothing increments it.

A change that wants either field has to bring the mechanism with it — writing `need_resched` alone
would be a flag nothing reads, which is the shape this paragraph exists to prevent.

### What this is *not*

Attaching a block does not make the scheduler multi-core. Its table is still one global behind one
cross-core table lock, and placement is still one global run queue (`docs/modules/sched.md`).
`percpu` lands the *addressing*, proven distinct per core at boot, so the tiers above have somewhere
to put their state.

## What userspace sees

Nothing directly. The files built from the processor set are `sched`'s and `vfs`'s to render
(`docs/modules/smp.md` lists the five doors and what each answers).

## Pins

Three host tests in `src/percpu.rs`, pinning the table rather than the machine:
`two_processors_get_different_blocks`, `install_names_the_block_here_returns`,
`a_task_slot_starts_empty`.

The machine's half is pinned by the boot: `smp`'s `each_started_core_has_its_own_loop` and
`cores_have_their_own_tss` (kunit) read blocks that only exist if `here()` resolved per core, and the
boot's report line (`per-processor blocks: N distinct of N`) is the measurement that the ids really
are distinct (`docs/notes/` §13.16).
