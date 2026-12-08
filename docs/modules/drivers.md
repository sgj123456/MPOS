# drivers

**Home:** `src/drivers/` · **Owns:** device discovery, the virtio transports and the devices they carry, and the `/dev` node set userland is handed

## What it owns

This module is the seam between the kernel above it and the paravirtual machine below it. It owns three things that are easy to conflate and are deliberately kept apart: *finding* a device (PCI config space on x86_64, a memory-mapped …

_Anchors:_
- `&mut T where T: Transport` — so `Box<dyn Transport>` does not exist. `AGENTS.md` §5 records that two

## Key files

The module is one directory per concern: `src/drivers/` for the bus, the node set and the machine-only drivers, `src/drivers/virtio/` for the transport seam and the device classes, and `src/drivers/video/` for the render task.

### Bus and transport

There is no `virtio/pci.rs`: the PCI transport is `hal.rs`'s `pci_transport` module (x86_64-only), re-exported as `hal::{pci_root, transport, transport_all, claim_drm_card, device_config}`. The module header that used to name a …

### Block

`AhciDisk` and `VirtioBlk` both implement `crate::blk::BlockDev`; the MMIO counterpart is `MmioBlk` in `virtio/mmio.rs`. How a disk reaches a `BlockDev` implementation and how its name and tree position are decided are …

### Network

### Display

### Input

### Other devices

### The node set

## Contracts

The contracts this module publishes fall into four groups: the virtio device contracts, the transport seam, the block/inode contracts it implements, and the display handshake between the DRM layer and the render task. The *edges* — who is …

## What userspace sees

This module owns the `/dev` node set and the ioctl families behind the nodes it publishes. The families themselves — their numbers, their verdicts and their remaining gaps — are docs/uapi/ §2's rows; this section names the doors, not their …

## Pins

The kernel-only halves of these drivers — port I/O, virtio rings, real registers — cannot run on the host, so their decisions were split into host-testable leaf crates and their effects are pinned by guest programs. Both halves are listed …

### Host tests

The driver modules themselves carry no `#[cfg(test)] mod tests` — they touch hardware. Their pure halves live in the leaf crates and are run by `cargo test -p mpos --lib --target x86_64-unknown-linux-gnu` and the crate-native suites:

### Guest programs

Run by `cargo xtask test`; the integration suite lives in `user/abitest/src/bin/integration/`, the `std`/`rustix` suite in `user/tests/src/bin/`.

## Evidence and open work

The reasoning, the measurements and the lessons behind every shape above are in `docs/notes/`; this page states the shape and points there rather than restating a number.

_Anchors:_
- - **The device classes and their measurements.** `docs/notes/` §7.1 (the display: virtio-gpu,
- - **Configuration space, and which mechanism reads it.** `docs/notes/` §7.6 (the ACPI tables, the
- MCFG reserved word a fixture agreed with the bug about) and §7.6a (the switch itself: one
- - **The seam and the aarch64 classes.** `docs/notes/` §9.1 (`map_mmio_window` taking the last
- - **The two traps.** `AGENTS.md` §5 carries them; `docs/notes/` §13.26 is the measurement that the
- GPU class cost a type-erasure refactor (`Gpu<T>` + `Box<dyn GpuDevice>`), and §13.23/§13.24 the
- - **The edges.** `docs/ARCHITECTURE.md` §2 (the module graph — `drivers` calls `mm`, `pci`,
- `sched`; `net` calls `drivers`, `sched`, `uevent`), §3 (what each layer owns, including the

