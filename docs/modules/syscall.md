# syscall

**Home:** `src/syscall/` · **Owns:** the ABI gate — the syscall numbers, the dispatch table that maps them onto handlers, the validation of every user pointer that crosses the boundary, and the errno shape each refusal takes

## What it owns

This is the one layer that speaks Linux's calling convention to a binary the kernel did not compile. The register shape is Linux's: number in `rax`, arguments in `rdi, rsi, rdx, r10, r8, r9`, result in `rax`, errors as negative errno …

_Anchors:_
- `AGENTS.md` §3. First, **answer truthfully or refuse**: a call this kernel does

## Key files

## Contracts

`linux_dispatch` is the machine's single entry into the ABI — the syscall/trap gate reaches it through the kernel-services hook table (`crate::kernel_services`'s `dispatch_syscall`, `docs/notes/` §14.2), and the boot milestone checks call …

_Anchors:_
- **Adding a syscall is a recipe, and the recipe is `AGENTS.md` §4** — it is the

## What userspace sees

Everything. The syscall inventory — the numbers, which are served, which are deliberately `ENOSYS` with their prerequisite named, and which are served with a named sub-gap — belongs to docs/uapi/ §1 (with the raw number table in …

## Pins

**Host.** `src/syscall/linux/nr.rs` carries a `#[cfg(test)] mod tests` whose `syscall_numbers_match_the_x86_64_table` pins every number against the `syscall(2)` man page's x86_64 column, one assertion per name. `linux/abi.rs` has a large …

## Evidence and open work

`docs/notes/` is where the reasoning and measurements live: Phase 1 §1 and §1.3 (the syscall-completion pass and the calls left refused), §8.2 (seccomp, whose pre-checks sit at the top of `dispatch`), §11.2 Step E (the `fs.rs` split into …

