# loader

**Home:** `boot/` (crate `mpos-boot`) · **Owns:** the UEFI firmware phase that becomes the kernel — decompress the kernel it carries, read the two files beside it off the boot partition, build an address space, and stop being a program.

## What it owns

The firmware loads this, it loads the kernel, and then it stops existing. What it leaves behind is a `Handoff`'s worth of plain data and an address space, handed over in one instruction — so the interesting part of this crate is not the …

## Key files

## Contracts

**The entry point.** `mpos_boot::run() -> Status` is the whole sequence and the only thing `main.rs` calls. The ordering contract is the load-bearing part: everything the firmware owns — its file protocols, its memory map, its allocator …

_Anchors:_
- `HANDOFF_MAGIC` is bumped unless the change is append-only (AGENTS.md §4). `BOOT_STACK_CANARY` lives beside the magic for the same reason: the loader

## What userspace sees

The loader leaves no syscall row: it is gone before userspace exists. What it does leave userspace is data. The command line it copied is what `/proc/cmdline` reports and what the initramfs's `init` reads to learn `root=` (the kernel …

## Pins

`mpos-boot` is bare-metal/UEFI-only and is not under `crates/`, so it is not in `xtask`'s `LEAF_CRATES` and has no host unit test of its own — there is also no `t-*` program that can run before the kernel exists. The pin is the gate, and …

## Evidence and open work

The reasoning behind the crate's shape is notes/ §14.6 ("the loader's half of the machine layer" — the three machine things that moved to `mpos_arch::early`, and the two that deliberately did not) and §14.7 ("the loader becomes a crate …

