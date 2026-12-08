# user

**Home:** `user/` · **Owns:** the programs that run on the machine — the shipped `std` program and the one test suite that pins the Linux ABI.

## What it owns

`user/` is where a caller of this kernel lives. It holds two things, and the line between them is *what a program needs to be a program*:

_Anchors:_
- `nr.rs`) beside this `std` one, and `docs/notes/` §15.11 moved it across a batch

## Key files

## Contracts

- **The verdict protocol is one contract.** A program prints `ok:`/`FAIL:` per claim and a final `PASS`/`FAILED`, and exits 0 on pass, 1 on failure, 101 from the panic path, through `Report::check`/`Report::finish` (`tests/src/lib.rs`). …

## What userspace sees

These modules *are* userspace; they own no kernel promise, they **pin** the ones `docs/uapi/` records. Every row there names the program that would fail if the promise changed, and this suite is how those pins reach the machine rather than …

## Pins

## Evidence and open work

- `docs/notes/` §15.11 is the migration ledger: every batch, the fixture that moved, the rule clause it measured, the kernel bugs it found, and the gate runs — what to read before adding or moving a `t-` program. - `docs/ROADMAP.md`'s …

