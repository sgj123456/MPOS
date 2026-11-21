

**item 331** (2026-11-21). **A thread's recorded stack top was its parent's
— FIXED (bookkeeping).** `spawn_thread` (`src/sched/runtime/child_exit.rs`) wrote
`let stack_top = parent.stack_top;`, so a worker thread's faults were judged
against the group's main stack (`0x3f…`) instead of its own `mmap` stack
(`0x7e…`); `resolve_stack_growth` then always took its `addr >= stack_top` exit.
The answer (SIGSEGV for a fault below a fixed-size thread stack) was already
Linux's; the books now name the right map, which is what the next reading of the
reproducible `disk$0` crash needs (`docs/notes/08-security-hardening.md`
§8.0.11). No behaviour change to pin, stated there rather than pretended.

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
