# percpu

**Home:** `src/percpu.rs` · **Owns:** the block each processor owns, and how code on that processor
finds it

## What it owns

One `Cpu` block per processor, and nothing else. The block is the shape SMP needs before any tier above it can hold per-core state: the uniprocessor model reads "which task is running" out of a single global, which is correct only while …

### How `here()` finds the block

Not through a per-core register. On x86_64 this kernel's `swapgs` scratch (`gdt::EntryScratch`, kept in `IA32_KERNEL_GS_BASE`) already owns GS in ring 0, and `%fs` belongs to the user's TLS — so the register a per-CPU base would normally …

## Key files

## Contracts

- **A block is per processor, and `here()` is the only way to ask for "mine".** A caller on another core that wants to *observe* a processor uses `of(id)`; a caller that uses `of` where it meant `here` reads a stranger's answer, which is …

### Two fields with no writer, and what they are not

`irq_depth` and `need_resched` are declared and initialised and **no code in the tree reads or writes either of them**. They are the Linux shape this kernel does not have yet, and a reader must not take their presence as a statement that …

### What this is *not*

Attaching a block does not make the scheduler multi-core. Its table is still one global behind one cross-core table lock, and placement is still one global run queue (`docs/modules/sched.md`). `percpu` lands the *addressing*, proven …

## What userspace sees

Nothing directly. The files built from the processor set are `sched`'s and `vfs`'s to render (`docs/modules/smp.md` lists the five doors and what each answers).

## Pins

Three host tests in `src/percpu.rs`, pinning the table rather than the machine: `two_processors_get_different_blocks`, `install_names_the_block_here_returns`, `a_task_slot_starts_empty`.

