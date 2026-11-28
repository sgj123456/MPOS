# mpos-contracts

Contracts — preconditions, invariants and result checks — for a kernel where a
panic ends the machine.

```rust
use mpos_contracts::{debug_ensures, debug_requires, old};

#[debug_requires(offset % 512 == 0, "a sector read starts on a sector boundary")]
#[debug_ensures(ret <= buf.len(), "a short read is not a long one")]
fn read_sector(offset: u64, buf: &[u8]) -> usize {
    let n = buf.len().min(512);
    n
}

#[debug_ensures(*v == old(*v) + 1, "the counter moves by one")]
fn bump(v: &mut u32) {
    *v += 1;
}
```

## Scope, and why it is narrow

A kernel that asserts on everything is a kernel that panics on a bad disk
sector. So a contract belongs at a **trust boundary** — where data the kernel
did not produce becomes data it acts on: a syscall argument, a pointer from
userland, a byte off a disk, a length a peer chose. Past that point the data is
the kernel's own and the type system plus the tests already cover it.

What the crate buys is *locality*. A violated precondition that surfaces as a
wrong answer twenty frames later costs a session and a bisect; the same
violation caught at the door costs a line number. A check that cannot fire is
worse than no check — it reads as coverage.

## Compiled out of the shipping build

Every door is `debug_assert!`-shaped, so a release build without
`debug-assertions` removes it entirely. `cargo xtask test` builds with them on.

## The syntax

Adopted from the [`contracts`](https://crates.io/crates/contracts) crate,
deliberately: an attribute sits on the function it talks about, the arguments
(and `ret` for a postcondition) are in scope by name, and `old()` names an
argument's value on entry.

| Attribute | What it asserts | Checked |
|---|---|---|
| `#[debug_requires(cond, "why")]` | what a caller must have ensured | assertions-on builds |
| `#[debug_ensures(cond, "why")]` | a result the function promises | assertions-on builds |
| `#[debug_invariant(cond, "why")]` | a state that must hold here | assertions-on builds |
| `#[requires]` / `#[ensures]` / `#[invariant]` | the same | **always** |

The `debug_` forms are the ones to use in this kernel: `requires` and friends
survive into a shipping build, and a shipping build here is a run people depend
on.

`Range` is the shape most of this kernel's boundaries take — a byte length, an
offset and a bound, all chosen by the caller. It answers `Option` rather than
asserting, because a length the caller got wrong is `EINVAL` to the program,
not the machine stopping.

## `count-only`

With that feature a violated contract is reported and the build carries on, so
a session can survey every violation in one boot instead of one per boot. Off by
default: the whole point is that a wrong answer does not travel.

## Licence

MIT OR Apache-2.0.
