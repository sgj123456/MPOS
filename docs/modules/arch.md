# arch

**Home:** `arch/` (crate `mpos-arch`) · **Owns:** the machine layer — the capability traits a port implements, the two ports behind them, and the machine code the loader needs before a kernel exists.

## What it owns

This crate is what used to be `src/hal/` and `src/arch/` inside the kernel, and it is a crate rather than two more modules for exactly one reason: a module boundary could not stop the machine layer from reaching up into the kernel, and a …

_Anchors:_
- `global_asm!`, so they cannot be generic anyway (docs/notes/ §14.2).

## Key files

## Contracts

**Downward.** Everything above the machine layer calls the forwards in `arch/src/hal/mod.rs`, never `Current`'s methods and never a port module. `hal::Platform` names only the baseline concerns; the optional capabilities are reached …

## What userspace sees

This crate owns no `docs/uapi/` row of its own — userspace never names a capability or a port. What it owns is the *per-machine half* of rows that other modules document: the `open(2)` flag vocabulary, the `struct stat`/`statx` sizes and …

## Pins

`mpos-arch` is not a host-testable crate — it is descriptor tables, MSRs and port I/O, and `xtask`'s `every_leaf_crate_is_tested` deliberately does not list it because it is not under `crates/`. So the pin is the bare-metal gate and the …

## Evidence and open work

The machine seam's reasoning, every measurement and the lessons that produced it are notes/ §13 ("Machine-seam purity and aarch64 parity") — §13.1 (the flag, not the architecture), §13.2 (the callers stop spelling the machine; still in …

