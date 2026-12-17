# MPOS Notes and Evidence — index

The evidence behind the roadmap, condensed: one entry per `§N.M` - a title and the
conclusion it reached - with the traps, named gaps and open work kept in full where
they still bite. A claim in the code or the roadmap carries a `§N.M` pointer here.
This library was one file, `docs/NOTES.md`; the numbering is unchanged, so an old
pointer still names its place. Long measurement narratives were pruned, not moved.

## Routing: a `§N.M` pointer lives in file N

| Prefix | Phase / subject | File |
|---|---|---|
| §1 | Syscall completion | [01-syscall-completion.md](01-syscall-completion.md) |
| §2 | Signal delivery | [02-signal-delivery.md](02-signal-delivery.md) |
| §3 | Filesystem enhancements | [03-filesystem.md](03-filesystem.md) |
| §4 | Networking enhancements | [04-networking.md](04-networking.md) |
| §5 | Memory management | [05-memory-management.md](05-memory-management.md) |
| §6 | Process management | [06-process-management.md](06-process-management.md) |
| §7 | Device drivers (display, input, AHCI, compositor analysis) | [07-device-drivers.md](07-device-drivers.md) |
| §7c | Chromium bring-up: the one program that uses the whole ABI at once | [07-chromium-analysis.md](07-chromium-analysis.md) |
| §8 | Security hardening | [08-security-hardening.md](08-security-hardening.md) |
| §9 | Architecture expansion (aarch64 boot, RISC-V) | [09-architecture-expansion.md](09-architecture-expansion.md) |
| §10 | Performance | [10-performance.md](10-performance.md) |
| §11 | Architectural debt | [11-architectural-debt.md](11-architectural-debt.md) |
| §12 | ABI truthfulness | [12-abi-truthfulness.md](12-abi-truthfulness.md) |
| §13 | Machine-seam purity and aarch64 parity | [13-machine-seam.md](13-machine-seam.md) |
| §14 | `arch` becomes a crate | [14-arch-crate.md](14-arch-crate.md) |
| §15 | One boot flow | [15-boot-flow.md](15-boot-flow.md) |
| §16 | A lane whose `/init` died before any program ran — the observation, the dump, and the rule the first reading broke | [16-init-boot-race.md](16-init-boot-race.md) |
| §17 | SMP as a named deferral — the collision theorem, the tiers, the triggers, and the span instrument | [17-smp-deferral.md](17-smp-deferral.md) |
| appendix | The evidence behind the status board | [appendix-status-board.md](appendix-status-board.md) |

A bare `§N` (no `.M`) means the whole phase — file N's top section. A `(§N)` pointer on a
`ROADMAP.md` line works the same way.

**Bugs are not this library's index.** `docs/BUGS.md` is the one place a *defect* is looked
up: one row per known bug or missing capability, with its evidence pointer, its fix order and
a machine-checked `file:line` anchor. This library answers *why* the code is the way it is; a
question of the form "what is broken" is answered there, not by reading these files in
sequence. `archive/roadmap-history.md` holds the roadmap's item log, moved out when
`ROADMAP.md` became a functional report.

## Exceptions worth knowing before you grep

- **§13.1–§13.36**: the numbered *entries* are checklist items in
  [appendix-status-board.md](appendix-status-board.md); [13-machine-seam.md](13-machine-seam.md) holds
  the phase's plan and measured starting state (§13.x as table rows). Search both.
- **§15.10–§15.86**: these entries are table rows inside [15-boot-flow.md](15-boot-flow.md), not
  headings. §15.8/§15.9/§15.12/§15.13 sit at the *end* of that file (they were appended after the
  appendix when the notes grew, and the split moved them back).
- **§12.4a** appears twice by history (the step-1 diagnosis, and the two-reds closure); keep both.
  The gate's latest measured summary line lives in [12-abi-truthfulness.md](12-abi-truthfulness.md)'s
  §12.4a entries.
- **§3a–§3z and §4a–§4ag** are [07-chromium-analysis.md](07-chromium-analysis.md)'s own findings, not
  phase 3/4: that file numbers its steps with a **single** number and a letter, so a letter directly
  after `§3`/`§4` (and `§5a`-style neighbours) routes there. A `§N.M` - two numbers - is the phase
  files' numbering, and a letter may follow it (`§12.4a` does). The distinction matters because
  `§4af`/`§4ag` are cited from `ROADMAP.md`, `t-oom-kill`'s own comment and `08-security-hardening.md`.
  §3m, §3n, §3p, §3r and §3s are **archived** (nothing cites them): [archive/07-chromium-negative-results.md](archive/07-chromium-negative-results.md).
- **R.\<n\>** headings at the end of a file are evidence moved out of `ROADMAP.md`'s status board when
  it was compressed; they keep the roadmap item's subject but carry an `R.` prefix so they cannot
  collide with a real `§N.M`.
- Source comments across the tree cite `` `docs/notes/` §X.Y `` — the old single-file name. Treat every
  such citation as pointing into this library; route through the table above.
