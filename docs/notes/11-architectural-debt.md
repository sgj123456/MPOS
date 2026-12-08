# §11 Phase 11: Architectural Debt — **AUDIT DONE; STEPS A–G LANDED, AND V-1/V-4/V-13 CLOSED** (D.2b evaluated & rejected as no-value; surviving `drivers ↔ vfs` pair is its own finding)

Part of the split `docs/notes/` evidence library — routing for every `§N.M` pointer is in
[index.md](index.md). Section numbers are unchanged from the original `NOTES.md`.

## Phase 11: Architectural Debt — **AUDIT DONE; STEPS A–G LANDED, AND V-1/V-4/V-13 CLOSED** (D.2b evaluated & rejected as no-value; surviving `drivers ↔ vfs` pair is its own finding)

Everything above this phase is about *features*: what the kernel cannot yet do. This phase is about the *shape* of the kernel that does them, and it opens with a measurement rather than an opinion, because "bad architecture" is not a …

### 11.0 How the audit was made

Reproducible in a few seconds, and worth re-running after any structural change:

_Anchors:_
- The three numbers that came out of it, re-measured after Step A (§11.2):

### 11.1 The findings

Severity is about cost-to-change, not about user-visible bugs: none of these is a defect a program can observe today.

#### 11.1.1 — V-1: the `Inode` downcast chain (severity: high) — **CLOSED**

`src/vfs/mod.rs:453–546` gave the central VFS trait a method per concrete device and network type:

_Anchors:_
- **Closed by Step B1 (§11.2)**: all nine are gone and `src/vfs/mod.rs` names `crate::drivers::` and

#### 11.1.2 — V-2: device ioctl ABI lives in the syscall layer (severity: high)

`src/syscall/linux/fs.rs` is 6 311 lines and is the second-largest file in the tree. It is not only path-carrying file calls; it is also the switchboard for every device's ioctl contract:

#### 11.1.3 — V-3: the scheduler does other subsystems' cleanup (severity: high) — **CLOSED**

`sched/runtime.rs` is 6 397 lines — the largest file in the tree — and on task teardown it reaches into four unrelated subsystems:

_Anchors:_
- **it is 0 now** (§13.2): that field count is the machine's (`hal::Contexts::ABI_REG_COUNT` — 27 on
- `xtask/src/selftest.rs` and the `ARCHITECTURE.md` §1 graph.

#### 11.1.4 — V-4: the terminal emulator and console live inside the VFS (severity: medium) — **CLOSED** (the `vfs ↔ console` pair is broken; emulator + VC vocabulary + `vtmode` + active-console number in the `term` leaf; see §11.2 Step D)

`crates/term/` (the `mpos-term` crate) holds the cell grid, the key handling and an embedded 4 KiB `vga8x16.bin` font. `src/vfs/tty.rs` (2 359 lines), `src/vfs/pty.rs`, `src/vfs/devpts.rs` and `src/vfs/vcmux.rs` implement the console, and …

#### 11.1.5 — V-5 and V-9: user-pointer validation owned from below (severity: medium)

`drivers/drm.rs:595,741` calls `crate::syscall::buffer_ok(...)`, and `net/socket.rs` / `net/unix.rs` call `crate::syscall::buffer_ok` and `err_of` dozens of times. A driver validating a *user* pointer is an inversion — the driver is below …

#### 11.1.6 — V-6: a temporary trace in the dispatch hot path — **DONE**

`syscall/linux/mod.rs::trace_msg` was self-labelled:

#### 11.1.7 — V-7: orphan and duplicate machine modules — **DONE**

Three modules named `pci`, two named `rtc`, two named `serial`, two named `qemu`; two of the twelve were dead and one was a duplicate, which is how a reader learns to distrust the tree.

_Anchors:_
- *One number fell out of the deletion.* §11.0's extraction reads every file under `src/`, including

#### 11.1.8 — V-8: the aarch64 configuration points at a missing file — **DONE**

`.cargo/config.toml` set `-C link-arg=--script=arch/aarch64/linker.ld`; only `arch/x86_64/linker.ld` exists. The target could not link. §9.1 calls aarch64 "under development", which understates it: there is no linker script, and …

_Anchors:_
- (§9.1). Re-adding it is one line next to a linker script that exists: the configuration no longer

#### 11.1.9 — V-10: the handoff ABI is written twice (severity: accepted)

`boot/src/handoff.rs` and `src/boot/handoff.rs` are separate definitions of one record, and `BOOT_STACK_CANARY` is spelled out in `src/board/x86_64.rs` as well as in the loader. This is deliberate — the loader is a UEFI application on a …

#### 11.1.10 — V-11: a host test module behind a never-host-compiled parent (severity: low) — **DONE**

`src/lib.rs` gates `pub mod net` on `target_os = "none"`, so the module is absent from every host build — while `src/net/socket.rs` annotated a test module `#[cfg(all(test, not(target_os = "none")))]`, i.e. "run me on the host". The …

#### 11.1.11 — Sizes, for the record

Long files are a symptom here, not the disease: `ext4/mod.rs` is long because a filesystem is large, and splitting it would buy nothing. `sched/runtime.rs` and `syscall/linux/fs.rs` are long *because each holds several subsystems' …

#### 11.1.12 — V-12: the in-flight refactor, and the green baseline it was blocking (resolved)

This item was written while the tree did not build: an in-flight refactor (the `user/abitest` programs moving into `syscall/` and `integration/` subdirectories, plus edits across `vfs/ext4`, `vfs/tty.rs` and the syscall layer) left `cargo …

### 11.2 The remediation plan

Ordered so each step is independently verifiable, behaviour-preserving, and leaves the machine bootable. Every step states its acceptance criterion as something a test can decide.

_Anchors:_
- The dependency direction to converge on (also in `ARCHITECTURE.md` §9):

#### Step A — Subtract: dead modules, the leftover trace, the phantom target (V-6, V-7, V-8) — **DONE**

*No behaviour change. Do it first: it is a deletion, and it removes the clutter that makes the rest of the audit hard to read.*

#### Step B — Give devices a seam the VFS can hold without naming them (V-1, V-2, V-5) — **DONE (B1, B2, B3)**

The largest step, and the one that pays for the others: it removes the largest cause of the 23-cycle count.

_Anchors:_
- `crate::err` (§11.1.5), and `uevent`'s task-table reach went with it (V-14), so B3 owns exactly

#### Step C — Let subsystems own their per-open-file resources (V-3) — **DONE**

The plan: turn `close_at_exit` ×4 in the scheduler into a **registry** of hooks each subsystem registers at boot, walked on task exit through nothing but the scheduler's own trait; a subsystem that registers nothing costs nothing.

#### Step D — Move the terminal emulator out of the VFS (V-4) — **CLOSED** (emulator + VC vocabulary + `vtmode` + the active-console number all in the `term` leaf; the `vfs ↔ console` pair broken by D.2a; D.2b evaluated and rejected)

**Plan:** create `src/term/` (grid, keys, font, escape parsing) and `src/console/vcmux`, leaving in `vfs` only filesystem facts (`/dev/tty*` and `/dev/pts/*` nodes, the line discipline, `termios`); `console` depends on `term`, and `vfs` on …

_Anchors:_
- **What remains is the mux, and it is not mechanical.** `vcmux.rs` looks like the same shape and is
- - **The move would regress the layering.** `console` is a designed leaf — `AGENTS.md` §3 lets it name
- `vcmux`'s to break — it is the procfs/sysfs/9p door, a different finding (§11.1).
- Per §4 ("refuse rather than approximate", "high cohesion — locate the module that owns the concept"),

#### Step E — Split `fs.rs` along its real seams (follow-up to B2) — **LANDED**

After B2 the file should be much smaller. What remains is still two jobs: the path-carrying calls (`open`, `stat`, `getdents64`, …) and the device-ioctl entry point. Split into `syscall/linux/file.rs` and `syscall/linux/dev.rs`, or leave …

#### Step F — Make the target gate a rule, not a habit (V-11 + the `ARCHITECTURE.md` §8 drift) — **DONE**

*The one step in this phase that is pure rule-making: it changes no behaviour and removes no cycle, and it exists because the gate's failures are silent.*

#### Step G — Keep the graph from regressing — **DONE**

**Plan:** add a `depgraph` subcommand (or host test) that re-runs §11.0's extraction and asserts no lower-layer edge into `syscall` (`drivers`, `net`, `blk`, `pci`, `rand`, `uevent`, `vfs`, `sched`), no `crate::drivers::`/`crate::net::` …

_Anchors:_
- `arch ↔ vfs` came from a file the compiler never saw (§11.1.7's deleted `arch/x86_64/serial.rs`).

### 11.3 Order, and what is deliberately not in this plan

**Do this, in this order:**

_Anchors:_
- (§11.2 Step A): the three dead modules, the `[msgtrace]` trace and the aarch64 profile are
- `ARCHITECTURE.md` §7's locking rules exist because that is what makes the design legible.

### 11.4 The HAL: a machine seam under `arch/` — **CLOSED (S1–S5 LANDED)**

Phase 11 is "who names whom"; this is the largest remaining piece of it, deferred above until now. Goal: everything above the machine layer compiles against *capability traits* instead of `arch::x86_64::*`, so a second architecture is …

_Anchors:_
- `cargo xtask depgraph` measured **17 → 15** mutual pairs on S1 (`ARCHITECTURE.md` §6).
- **Stages**, each its own commit and green alone (AGENTS §3 rule 7):

### R.11.E (moved from ROADMAP's status board) — the leaf crates, each with what it cost and what it proved

**The seven pure, downward-only leaves** (`err`, `pci`, `date`, `binfmt`, `cred`, `uts`, `seccomp`) moved out of `src/` into `crates/*` as workspace members, re-exported from `src/lib.rs` under their old names (`pub use mpos_err as err;`). …

_Anchors:_
- **Three more of the same kind**, extracted once the seven above had shown the pattern: `mpos-term` (the terminal emulator — grid, cursor, blitter, keymap …
- **The input policy pair followed the same seam**: `mpos-evdev` (the record window and its clients) and `mpos-uinput` (the request vocabulary a program declares …
- **The HAL's stages S2–S5.** §11.4's table records each stage's capability, pairs and gate, and its S4

### R.11.F — the two largest files stop being single files: a split by responsibility, and what a mechanical move quietly dropped

`sched/runtime.rs` (9 099 lines) and `drivers/drm.rs` (8 593 lines) were the two largest files in the tree, and the two §11.1.11 named as long *because each holds several subsystems' concerns* rather than because its subject is large. Both …

## §11.3 A document library with no ceiling, and the two gates that now hold one (items 368, 369)

`docs/` is this project's evidence library: every measurement, every gate run, every trap that cost a session. That is the right thing for it to be, and it is also a library that only grows - nothing in the toolchain ever noticed a `§N.M` …

### The gate, and the three exits it names

`gates::doc_budget` (item 368) holds two numbers - a total (84,000 lines) and one file's share (21,000) - set with a margin above where the tree measured, so the gate lands without an argument the day it is written. A red names the file …

_Anchors:_
- The two oversized sections in `06` (`§6.109` at 986 lines, `§6.76` at 803)

### The citation gate, and what it found

The same session found the mirror-image defect next door (item 369): the library cited its instruments by path into a directory git does not carry. **613 distinct probe paths** were cited from `src/`, `arch/`, `crates/`, `xtask/` and …

### Fourth gate: a comment may not carry a rule the code could (2026-12-05)

Three gates now guard what the documentation *says*; the fourth guards what a **comment** asks of its reader. A sentence like "the caller must hold the task table" is a rule the compiler cannot see: every caller has to remember it, and the …

