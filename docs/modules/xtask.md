# xtask

**Home:** `xtask/` · **Owns:** the build, run and test front-end — one command that folds the old `scripts/mkdisk.sh` and `scripts/run.sh` into `cargo xtask <command>`.

## What it owns

`xtask` is the only supported way to build, boot and sweep the kernel, and what it owns is the *sequence* plus the privilege model around it. The command is reached through the alias in the root `Cargo.toml` (`xtask = "run --quiet …

## Key files

There is no separate `build.rs` module: "build the kernel and loader" is `utils::build_kernel`, called from `dispatch`'s `Commands::Build` arm and from the commands that need artefacts current before they escalate.

## Contracts

- `cargo xtask <command>` is the contract with the user; the command table and every flag is `xtask/README.md`'s, and the `cargo xtask` alias is the root `Cargo.toml`'s. - `dispatch` is entered with one `Invocation` (arch, build dir …

_Anchors:_
- `docs/ARCHITECTURE.md` §2/§3 — xtask is a host tool outside the kernel graph.

## What userspace sees

`xtask` makes no syscall promise of its own — it is not in the kernel graph and serves no `docs/uapi/` row. The only thing it hands the guest is the boot command line it bakes into `mpos.cmdline` (the `console=` list, chosen with `--mode`) …

## Pins

## Evidence and open work

- The command reference is `xtask/README.md`; where a command's behaviour belongs to a phase, the module header cites it: `depgraph.rs` §11.2 Step G, `gates.rs` §11.2 Step F, `selftest.rs` the self-test protocol, `initramfs.rs` §15.6 …

