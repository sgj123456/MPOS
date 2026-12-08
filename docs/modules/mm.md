# mm

**Home:** `src/mm/` · **Owns:** physical frames, the slab heap, the address-space mapping plan and the VMA table, and the ELF64 program-image parser

## What it owns

`mm` is the kernel's memory subsystem, layered deliberately: the frame allocator comes first and everything else is built on it, because the heap, the page tables and the task stacks are all *clients* of it rather than prerequisites. …

_Anchors:_
- `docs/ARCHITECTURE.md` §9. The VFS answers that trait for its inodes through `vfs::MappedInode`.
- **The layering rule this module is the clearest test case of.** `AGENTS.md` §3 and `src/lib.rs`'s
- `docs/ARCHITECTURE.md` §8's "host-compiled" box both list the heap among the host-compiled parts

## Key files

## Contracts

Everything below is a symbol other modules actually call. The *edges* — who is allowed to name `mm` — are `docs/ARCHITECTURE.md` §2/§3 plus its measured-edge tables in §6 and §9; this page does not copy them. What is worth stating here is …

_Anchors:_
- (`docs/ARCHITECTURE.md` §7 R5).
- The `PMM` still panics on failure — `docs/notes/` §8.0 — which is why the heap carries a bounded

## What userspace sees

`mm` owns **no dispatch row** of its own in `docs/uapi/`. The surface it participates in — `mmap`, `munmap`, `mprotect`, `madvise`, `mremap`, `brk`, `process_vm_readv`/`writev` — is dispatched in `src/syscall/linux/proc.rs`, and the …

## Pins

There is **no `t-*` program under `user/abitest` that targets `mm`** today: the `no_std` suite's live programs are `src/bin/integration/t-*.rs`, and none of them exercises the allocator, the VMA table or the ELF parser directly — the …

## Evidence and open work

The reasoning and the measurements are elsewhere and are not restated here. The frame allocator's statics and the heap's worst-case rule: `docs/notes/` §8.0. The VMA/`mmap` placement lesson (one hole reported twice from an unsorted table) …

