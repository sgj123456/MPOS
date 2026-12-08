# §14 Phase 14: `arch` becomes a crate — the machine seam, enforced by the compiler

Part of the split `docs/notes/` evidence library — routing for every `§N.M` pointer is in
[index.md](index.md). Section numbers are unchanged from the original `NOTES.md`.

## Phase 14: `arch` becomes a crate — the machine seam, enforced by the compiler

**Goal** (one sentence): `--arch x86_64|aarch64` switches the machine; `arch` and the HAL are one crate `mpos-arch` that depends on nothing in the kernel; every other module is written once.

_Anchors:_
- **Why a crate and not the ratchet we already have.** `cargo xtask depgraph` (§11.4) already fails

### 14.0 What was already true, and the one gap that was not

### 14.1 The whole obstacle: 128 upward references out of `src/arch/**`

Measured (`crate::` in `src/arch/**`, excluding `crate::hal`/`crate::arch`, comments excluded), after S1a. A crate boundary turns every one of these into a compile error, so each is either **moved down** (a leaf crate both sides depend …

### 14.2 The inversion: a static hook table, upward only

`mpos-arch` declares the kernel services it needs as one trait (or an equivalent struct of `fn` pointers) and the kernel registers its implementation once at boot. The *downward* direction — generic code asking the machine — stays exactly …

### 14.3 Stages

- [x] **S0 — `--arch` is one switch.** `xtask/src/arch.rs`: `Arch` carries the target triples, and `Arch::parse` refuses a machine this front end does not build. `build_kernel(profile, arch)` passes both `--target`s; `boot-aarch64`'s …

_Anchors:_
- `mpos-bootinfo` is a separate, self-contained cut (§14.3 S2-follow).
- - `drivers ↔ rand` **arrived in the previous slice** (`docs/notes/` §14.3 S3, slice 2) and was

### 14.4 What deliberately does not move

The Linux register ABI (`user_regs_struct`/`user_pt_regs`, the signal frame, the syscall gate) stays in `arch/<arch>/`: it *is* the machine's register layout, and wrapping it in a neutral type would be the private dialect `AGENTS.md` §3 …

### 14.5 Reading the paths in this document

Every section above (and the stage ledgers in §9.1, and `ARCHITECTURE.md`) names the files as they stood *when it was written*, and S4 moved two directories without rewriting them. The translation, for every path that starts with one of …

### 14.6 The loader's half of the machine layer

`mpos-boot` was the last thing in the tree that named an architecture - 20 `target_arch` sites in three groups, which its own file header listed:

_Anchors:_
- **One deviation from §14.3's plan, and why.** The stage list said `arch/src/arch/<arch>/early.rs`.

### 14.7 The loader becomes a crate, and the record one definition

Two smaller things landed before §14.8, and both are prerequisites of it.

### 14.8 The kernel's entry is one file, and the machine's half goes down

**What was wrong.** `src/main.rs` was a 34-line dispatcher whose whole body was a `#[path]` choice between two bodies, and each of those bodies re-stated the *machine's* half of the boot - the entry register, SSE, the record, physical …

### 14.9 The steps every machine's `init` runs are stated once

**What was wrong.** `board/x86_64.rs` and `board/aarch64.rs` each end in an `init` that hands the machine to `/init`, and each one re-stated the same five steps. Some of the statements were byte-identical - …

