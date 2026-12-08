# board

**Home:** `src/board/` · **Owns:** this machine's boot wiring, its devices and its milestone checks, and the five steps every port's `init` runs.

## What it owns

`src/board/` is the kernel's *wiring* layer: everything between "a machine is running on the loader's tables" and "a userspace owns the machine". `src/main.rs` enters it through `board::start`, the same `start` on both ports …

## Key files

## Contracts

- `board::start(handoff: *const Handoff) -> !` (re-exported per machine) - `src/main.rs`'s `_start` hands it to `mpos_arch::arch::boot` as *the* entry, and it never returns. - The three callbacks - `milestone`, `devices`, `init`. …

_Anchors:_
- Who may call this module, and which edges exist, are `docs/ARCHITECTURE.md` §2/§3 (the `Board` row
- The boot *sequence* is `docs/ARCHITECTURE.md` §4.

## What userspace sees

`board` owns no `docs/uapi/` rows - it is the wiring, not an ABI surface. What it decides of the userspace's world is reached through rows another module owns: `/init` becomes pid 1 (so `/proc/1/cmdline` exists), the aarch64 body builds …

## Pins

`src/board/` contains **no `#[cfg(test)] mod tests`** - verified by reading every file under it and grepping for `cfg(test)`. It is the one module whose truth is only observable on a booted machine, so its pins are the milestone checks the …

## Evidence and open work

The reasoning, and where each claim was measured, is in `docs/notes/`: §14.9 (why the five steps are stated once and live in the wiring crate, not the library), §14.8 (the machine's half moved into `mpos-arch`), §13.23 (the neutral checks …

