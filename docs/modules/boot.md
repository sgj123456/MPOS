# boot

**Home:** `src/boot/` · **Owns:** the handoff record and the command line the loader leaves behind, and the kernel's view of the machine they describe.

## What it owns

`src/boot/` is the kernel's side of the seam between the firmware and the machine. The loader (`mpos-boot`) reads three files, builds an address space and jumps; what crosses is one `#[repr(C)]` record and a command line. This module …

## Key files

## Contracts

- `Handoff` is a wire format: `#[repr(C)]`, written by one compilation (the UEFI loader), read by another (the kernel). `HANDOFF_MAGIC` is checked first: a boot volume assembled or half-updated by hand is a real thing to refuse, and the …

_Anchors:_
- `docs/ARCHITECTURE.md` §2/§3. The whole handoff sequence is drawn in `docs/ARCHITECTURE.md` §4.

## What userspace sees

`boot` owns one userspace fact: the command line. `src/vfs/procfs.rs` renders `/proc/cmdline` from `crate::boot::cmdline()`, and the initramfs's `/init` reads `root=`, `rootfstype=` and `rootflags=` from it (`assets/initramfs/core/init` …

## Pins

The module's real pins are host tests, which is why the crate is `no_std` but `test`-compiled on the host. Reading `src/boot/handoff.rs` (`#[cfg(test)] mod tests`):

## Evidence and open work

The reasoning is in `docs/notes/`: §14.7 (the loader becomes a library and the record one definition), §14.6 (the loader's half of the machine layer moved to `mpos-arch::early`), §13.17 (why a record offering the boot stack is refused) …

_Anchors:_
- One doc-level note: `docs/ARCHITECTURE.md` §9's `V-10` still says "the canary constant in

