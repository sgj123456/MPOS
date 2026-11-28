# A review of this repository's process and structure

Written 2026-11-28, by measuring the tree rather than reading it. Every number
below was taken that day; each names the command that produces it, so the next
reader can re-take it rather than trust it.

This is a **review**, not a plan. What to do next lives in
[`ROADMAP.md`](ROADMAP.md).

---

## 1. What the structure does well, and should not be changed

Four things here are better than most kernels of this size and are worth
naming before the criticism:

1. **The layering is enforced by the compiler.** `crates/*` are leaves that
   physically cannot call upward; `cargo xtask depgraph` re-measures every
   `crate::` edge against a ratchet. Measured: 24 leaf crates, and the graph
   is within its ratchet. Most projects say "we have layers"; this one fails
   the build when the layers are violated.
2. **Host testability is a gate, not an aspiration.**
   `gate::dead_host_tests` catches the failure the compiler cannot see - a
   `#[cfg(test)]` module behind a `target_os = "none"` parent, which never
   runs. Measured: it exists and it is green.
3. **The failure protocol is honest.** `_ => ENOSYS` crowded on purpose, a
   named gap for everything not served, `docs/uapi/` as a row-per-promise
   inventory with a gate that compares it to the dispatch arm by arm.
4. **Every lesson becomes a trap row.** `AGENTS.md` §5 is 60 rows of failures
   this repo paid for, each with the measurement. That is a rare asset.

The criticism that follows is about what happens *as this grows*, not about
what is wrong now.

---

## 2. The structural problems, measured

### 2.1 Files that have outgrown navigation

`find src -name '*.rs' | xargs wc -l | sort -rn`:

| Lines | File |
|---|---|
| 9,968 | `src/syscall/linux/fs/file.rs` |
| 9,811 | `src/vfs/procfs.rs` |
| 8,036 | `src/syscall/linux/abi.rs` |
| 7,190 | `src/syscall/linux/proc.rs` |
| 6,773 | `src/net/socket.rs` |
| 5,764 | `src/vfs/ext4/mod.rs` |

A ten-thousand-line file is not a module; it is a subsystem that was never
split. `fs/file.rs` at 9,968 lines holds path resolution, the descriptor table,
`open`/`close`/`dup`, `stat` and the `*at` family - five concepts in one file,
and the only reason it works is that the naming is disciplined.

**Recommendation**: the ext4 split just landed shows the shape that works -
take the *pure* half into a leaf crate, leave the driver. The same test applies
here: `procfs.rs` has 343 `crate::` references (it is a driver), but its
*formatters* - the text of each `/proc` file - are pure and are most of its
bulk. `abi.rs` is already pure (it is where "the ABI facts" live per
`AGENTS.md` §4); it is a crate waiting to happen.

### 2.2 The test pyramid has one level

Measured: 1,408 host unit tests, 362 + 356 guest programs, 50 + 49 boot
self-tests. That is a lot of *checks* and very little *structure*: there is no
distinction between a unit test (a function's contract), a component test (a
module against a fake), and an integration test (a syscall end to end). The
consequence is visible in the traps: several rows in `AGENTS.md` §5 are tests
that were *written at the wrong level* and therefore pinned the wrong thing
(`t-proc-auxv` measured musl's policy rather than the kernel's; `t-rseq`'s
alignment rule was invented; `t-ptrace-attach` asserted a poll window rather
than a state).

**Recommendation**: make the level explicit in the name. `t-*` programs are
integration tests and should say so; a `#[cfg(test)]` module is a unit test.
The real gap is **component** tests - a module against a fake `BlockDev`, a
fake clock, a fake scheduler - which is where the ext4 crate now lives and
where `net/` and `sched/` cannot follow today.

### 2.3 The evidence library had no ceiling (now fixed)

Measured before this session: 77,970 lines, `docs/notes/` growing ~2 KiB per
commit across 400 commits, one file at 19,585 lines. `gates::doc_budget` now
holds a total and a per-file ceiling with three named exits (`§11.3`).

What that gate does **not** fix is the shape: `06-process-management.md` is 119
sections in one file. The ceiling forces the decision eventually, but the
honest split is by *subject* (`06a-ptrace.md`, `06b-signals.md`,
`06c-namespaces.md`), which `docs/notes/index.md` already routes by number.

### 2.4 Citations outlived their instruments (now fixed)

613 cited probe paths, 430 of them nonexistent. `gates::dangling_citations`
and `docs/notes/probes/` close it. The *process* lesson is the one worth
carrying: **a citation is a promise a build is the only thing that can keep.**
The same question should be asked of `§N.M` pointers - do all of them resolve?
That is a gate this repo does not have and could.

---

## 3. The process problems

### 3.1 One commit carried two document regressions for a week

Measured: `6b729a5` (2026-11-21) reduced `docs/ROADMAP.md` from 4,291 lines to
11 and `docs/notes/08-security-hardening.md` from 1,532 to 29, in a commit
about a thread's stack bookkeeping. Nobody noticed for seven days.

The cause is the documented split-commit recipe (`AGENTS.md` §6): when a
working tree holds several intents, each commit is built by writing an
item-N-only *prefix* of every doc, and the last commit restores the full file.
The step that is easy to skip is the restore, and there is nothing that would
notice.

**Recommendation**: a gate that a doc never shrinks by more than N% in one
commit unless the commit says so. `git diff --stat` is right there; the check
is five lines in `xtask`. This is the highest-value missing gate in the repo,
because the failure mode is silent, cumulative, and already happened once.

### 3.2 Gates that report a number without saying what it means

The `dead_host_tests` gate is exemplary. The `doc_budget` gate is new. But most
of this repo's checks live in `AGENTS.md` prose, where a reader must remember
them. The pattern that works - *a check in `xtask`, its own tests, and a name
for what it refuses* - should be the default rather than the exception.

### 3.3 The step from "measured" to "written down" is manual

Several `§N.M` sections were written after the fix, some in a later commit.
`AGENTS.md` §4 step (6) says they must land together, and nothing enforces it.
A gate could: every commit touching `src/` with a behaviour change must add or
modify a `§N.M` line. That is hard to detect reliably; a cheaper proxy is a
**pre-commit reminder** rather than a gate.

---

## 4. What I would do next, in order

1. **A `docs-not-shrunk` gate** (§3.1). Cheapest, highest value, and it
   directly prevents the failure that already cost a week.
2. **`§N.M` pointer resolution** (§2.4). Every `§N.M` in `src/` and `docs/`
   names a heading that exists. Same shape as the citation gate.
3. **Split `06-process-management.md` by subject** (§2.3). The budget gate
   forces it eventually; doing it now keeps the splits clean.
4. **`crates/abi`** (§2.1). `src/syscall/linux/abi.rs` is 8,036 lines of pure
   ABI facts with no OS dependency; it is the next ext4-shaped extraction.
5. **Component-test harness** (§2.2) for the modules that cannot follow the
   ext4 pattern - a fake scheduler and fake device, so `net/` and `sched/` get
   the level of test their logic deserves.

Items 1 and 2 are gates; 3 and 4 are moves; 5 is a project. The order is the
order of value per effort.

---

## 5. What this review is not

It is not a case for rewriting anything. The layering, the honest-refusal
policy and the trap ledger are the best parts of this repository and every
recommendation above works *with* them. The problems are all of one kind:
**something that should fail loudly fails silently**, and silence is what this
project's own rules exist to refuse.
