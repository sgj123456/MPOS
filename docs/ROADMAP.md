

**item 331** (2026-11-21). **A thread's recorded stack top was its parent's
— FIXED (bookkeeping).** `spawn_thread` (`src/sched/runtime/child_exit.rs`) wrote
`let stack_top = parent.stack_top;`, so a worker thread's faults were judged
against the group's main stack (`0x3f…`) instead of its own `mmap` stack
(`0x7e…`); `resolve_stack_growth` then always took its `addr >= stack_top` exit.
The answer (SIGSEGV for a fault below a fixed-size thread stack) was already
Linux's; the books now name the right map, which is what the next reading of the
reproducible `disk$0` crash needs (`docs/notes/08-security-hardening.md`
§8.0.11). No behaviour change to pin, stated there rather than pretended.

**item 333** (2026-11-21). **The `disk$0` crash is NOT settled: the same
binary exits 0 on real Linux — OPEN.** §8.0.12's "no kernel defect" rested on
each link of the chain being legal on its own; the guest image's own
`/usr/bin/alacritty` plus its library closure, run on this host under a headless
compositor (`build/scratch/alac/host-run.sh`), exits **0** on the same `SIGINT`.
Reproduced without a human: the crash follows whatever stack it is given (2, 8
and 32 MiB all die at the limit), needs a live Wayland connection, and lands in
one Rust drop-glue FDE (`0x1df331..0x1e0a69`) whose frames repeat the same heap
pointer — a cyclic structure dropped forever. The `LD_PRELOAD` free detector
reports a "double free" on the host too (address reuse), so it is void. **The
"never blocks / 23 % of a core" lead was measured and is refuted**: 16 ticks in
25 s at 35 s of uptime (≈0.6 %), `state=S`, and the crash also comes at 30 s and
60 s of uptime, so it is not a startup window; `CLOCK_MONOTONIC` is monotone in
the guest (20 s of reads: `max_step=1 153 680 ns`, `jumps=0`; 48 ms under
startup load), so the compositor's `large timestamp jump` is starvation, not a
clock defect, and the absent vDSO (§6.136) stays a named divergence rather than
evidence. What the two traces now show: a syscall tracer **inside the guest**
(`PTRACE_SYSCALL` + `PTRACE_GET_SYSCALL_INFO`, first real use of that ABI:
`/bin/true` → 20 calls, the guest's alacritty → 1 350) places the end exactly —
SIGINT, one fault, `rt_sigaction(SIGSEGV)`, `rt_sigreturn` into
`base + 0x1e0046`, second fault, death — and where the host's same thread ends
with a `munmap` storm (`65536×12, 32768×4, 16384×6, …`) then `exit_group(0)`,
the guest's shutdown makes **no syscall at all**. The kernel's own trail agrees
and closes §8.0.12's question: `poll` returns `EINTR(-4)` for a pending signal.
The one measurement that still separates the two runs is the settled shape —
guest **3 threads / 238 mappings** at ~0.6 % CPU against host **38 / 420** at 0 —
so the next reading is an `int3` at `base + 0x1e0047` counted on both machines
(the guest tracer can poke it; on the host a `setarch -R` absolute breakpoint is
the fallback, because Yama's `ptrace_scope` blocks a sibling `gdb` attach), which
names the recursion's depth and the object it keeps dropping.
`docs/notes/08-security-hardening.md` §8.0.13.

**item 332** (2026-11-21). **The reproducible `disk$0` crash is Linux's chain,
end to end — and the program's own `SIGSEGV` handler has no stack — CLOSED, no
kernel change.** Measured: the stack walks down one page per fault to
`RLIMIT_STACK` (`n=1`, extent exactly 8 MiB, no jump, no `mremap`), the 2049th
page is refused as Linux refuses it, `SIGSEGV` is delivered to the program's
handler (`handler=0x22e0f0`, `default=false`), `SIGINT` is delivered earlier
while the stack is shallow with `flags=0x14000004` (`SA_ONSTACK` clear), and the
handler then cannot run on the exhausted stack. The ad-hoc diagnostics that
produced this are removed; the shape is pinned by `t-signal-no-altstack`
(negative) beside `t-stack-overflow` (positive). `docs/notes/08-security-hardening.md`
§8.0.12.
