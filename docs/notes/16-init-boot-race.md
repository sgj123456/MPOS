# A lane whose `/init` dies before any program runs — an observation, and a rule it broke

## What was seen

During a full `cargo xtask test` on 2026-11-17 (both arms in one run), **one** of the six x86_64 lanes never ran a program. Its serial log ended:

## What the dump says

- `error 4` is a **read**, not a fetch: the faulting address `0x7da9be10b430` is 2.8 GB away from `rip`, so this is a data access made from code in `ld-musl`. - `PFDIAG ... NOT MAPPED ... mapped=none around the page` is explicit that **no …

## Frequency, and what was tried

**Not reproducible in five later gates**: three `--arch x86_64 --no-all-targets` sweeps and two full dual-arm sweeps, all green with six summaries each. Nothing was changed in the tree between the failing run and those five.

## The rule this broke

The failure was first reported as "a flake, re-ran green, not a regression". That conclusion was reached from the *re-run* alone, and it is not what this repository asks for. `AGENTS.md` §5's entries for this class all say the same thing …

## If it recurs

The decisive next measurement is **the init's own address space at the moment of the fault**: whether the mapping that should hold the libc table exists but is absent from the VMA list (a bookkeeping loss), or was never created (an exec / …

## The exec path was audited against that dump, and is sound

The dump points at the initial-stack and auxv construction, so those were read line by line against the fault. Each is **not** the cause:

## Second occurrence, 2026-11-17 — and this time the log was kept

A later full gate stalled `x86_64` lane 5 at 900 s. The lane's serial log (`lane5-timeout-*.log`) ends:

### What the dump rules out

- **The bytes at `rip` are a byte-wise `memcmp`** (`movzx`/`cmp`/`jne`/`inc rcx`). A byte load cannot fault for alignment, so `#GP` here means a **bad base register** (non-canonical) rather than a misaligned access. `rflags = 0x10216` has …

### The honest state

Two occurrences, both `sh[1]` dying in user space before its lane finishes, with different fault classes and the same terminal line. Neither reproduces on demand (five clean gates between them, and several after). The one thing that has …

## Third occurrence, 2026-11-30 — a full dual-arm gate's lane 5

One occurrence, same terminal signature as the second, on x86_64 lane 5 of a full `cargo xtask test` (`build/gate-xattr54.log`): after `=== PASS t-rt-tgsigqueueinfo`, the timer stub printed its frame comparisons (`mpos: timer frame rip …

## The crash, dissected as far as a log allows

The 2026-11-17 log is worth reading closely, because it narrows the fault to one instruction class even without the registers.

## Replaying the failing lane: the sequence and the load are both ruled out

Section "Why it will not reproduce" named the confound: `deal_lanes` re-deals by measured cost on every run, so the failing lane's composition cannot come back on its own. The fix is to **replay the sequence by hand** rather than hope the …

