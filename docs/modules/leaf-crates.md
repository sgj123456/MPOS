# leaf-crates

**Home:** `crates/` · **Owns:** the downward-only, host-testable leaves — the crates that may be named by anything above them and may name nothing back.

## What it owns

`crates/` is not "small stuff" and it is not a sorting bin. The directory means one thing: a **host-testable leaf**. A crate lands here when its body is a decision that can be argued with on the host — arithmetic over bytes, a wire format …

_Anchors:_
- Phase-11 leaf-crate work in `docs/ROADMAP.md` §11.E and its evidence in `docs/notes/`

## Key files

The intra-directory edges are the whole set the leaves are allowed: `abi → err`, `gpu → err`, `uinput → evdev`, `vm → bootinfo`, all downward and all cross-crate. Every other dependency in the table is an external crate or a …

## Contracts

Each leaf is entered through the symbols its dependents name:

_Anchors:_
- (`docs/notes/` §4.5).

## What userspace sees

The leaves do not serve syscalls, but several of them own the shape a userspace-visible row is written in. `docs/uapi/` names them by crate:

## Pins

The leaves are pinned by host tests first, and by the graph second:

## Evidence and open work

- `docs/notes/` §11.2 Step E — the extraction of the leaves and the enforcement it bought; `docs/ROADMAP.md` §11.E (including the three that followed and the reasons `gpu`/`evdev`/`uinput` had to wait for an injectable wake). - The crate …

