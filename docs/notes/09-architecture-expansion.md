# §9 Phase 9: Architecture Expansion (Far Future)

Part of the split `docs/notes/` evidence library — routing for every `§N.M` pointer is in
[index.md](index.md). Section numbers are unchanged from the original `NOTES.md`.

## Phase 9: Architecture Expansion (Far Future)

### 9.1 aarch64 Complete Boot

_Anchors:_
- **2** — Kernel contexts: `src/arch/aarch64/context.rs` - `Context` with the callee-saved `x19..x28`/`fp`/`lr` on the task's own stack, `FpuState` (`q0..q31`, `FPCR` …
- **3** — Un-gate `sched` (the TLS `MSR` write moves behind `hal`/`arch`)
- **4** — Un-gate `console` and `vfs` (serial-only console first)
- **5** — Drivers: virtio-MMIO found through the tree, PL011 as the serial device, GIC line routing
- **6** — The rest of the aarch64 Linux ABI: `nr.rs` per arch (the numbers are the machine's - `exit_group` is 94 here and 231 on x86_64), signal frames, `TPIDR_EL0` …
- **7** — aarch64 userspace and the image: `aarch64-unknown-linux-musl` builds, ESP layout for AAVMF, arch-aware `xtask`
- **8** — The gate: `xtask test`/`run` grow an arch selection

Current status: **stages 1a-1f, 2, 5a, 5b, 6a-6h landed, and `hal` compiles for aarch64: the machine boots the way the x86_64 one does - the kernel owns its own address space, two kernel tasks suspend and resume each other, the machine …

_Anchors:_
- 2 — Kernel contexts: `src/arch/aarch64/context.rs` - `Context` with the callee-saved `x19..x28`/`fp`/`lr` on the task's own stack, `FpuState` (`q0..q31`, `FPCR` …
- 3 — Un-gate `sched` (the TLS `MSR` write moves behind `hal`/`arch`)
- 4 — Un-gate `console` and `vfs` (serial-only console first)
- 5 — Drivers: virtio-MMIO found through the tree, PL011 as the serial device, GIC line routing
- 6 — The rest of the aarch64 Linux ABI: `nr.rs` per arch (the numbers are the machine's - `exit_group` is 94 here and 231 on x86_64), signal frames, `TPIDR_EL0` …
- 7 — aarch64 userspace and the image: `aarch64-unknown-linux-musl` builds, ESP layout for AAVMF, arch-aware `xtask`
- 8 — The gate: `xtask test`/`run` grow an arch selection
- **Superseded, and the later cut is the better answer** (§13.2). The gate above was an

### 9.2 RISC-V Support

- SBI interface for boot/runtime services - PLIC interrupt controller - Sv39/Sv48 page tables - `mtime`/`mtimecmp` timer - UART via SIFIVE_UART or NS16550

