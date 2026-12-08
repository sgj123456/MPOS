# fuzz

**Home:** `fuzz/` · **Owns:** the libFuzzer targets over the kernel's parsers — the places where untrusted bytes become something the kernel then trusts.

## What it owns

`fuzz/` is a **separate cargo workspace** from the kernel (an empty `[workspace]` table in `fuzz/Cargo.toml`; the root workspace does not list it). That is not tidiness: without its own workspace root, `mpos-fuzz` would believe it belongs …

_Anchors:_
- `docs/notes/` says why not (`AGENTS.md` §3, extended rule 2). Its scope is exactly

## Key files

`p9_stat` is newer than `README.md`'s target table — the target and its corpus exist, the table has not caught up. `support.rs` is not a target. Some inputs are structured (`arbitrary`-derived `Input` structs) rather than byte strings …

## Contracts

- Every target is a `fuzz_target!(|input| { … })` function; the build is `cargo fuzz build`, a single run is `cargo fuzz run <target>` (optionally `-- -max_total_time=…`), and a minimised input is `cargo fuzz tmin <target> …

## What userspace sees

The fuzz targets make no userspace-visible promise of their own: `fuzz/` is not in the kernel graph and owns no row in `docs/uapi/`. They fuzz the *parsers* that rows elsewhere in the tree depend on; which syscall or ioctl reaches each …

## Pins

There is **no gate** that runs the fuzz targets: `cargo xtask test` neither builds nor invokes them, and no CI hook here does. The real pin is the rule in `AGENTS.md` §3 (extended rule 2) — a new parser lands with a target, or …

## Evidence and open work

- `docs/notes/` §13.29 records why `p9_stat` exists at all: a `statu` record's own length word decides where it ends over bytes a *server* chose, and a slice that panics instead of answering `None` takes the machine down when a share …

