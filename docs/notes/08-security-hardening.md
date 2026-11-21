

### 8.0.11 A thread's stack book was its parent's (2026-11-21, item 331)

Found by reading `clone`'s thread path while chasing a 100%-reproducible
`disk$0` crash: `src/sched/runtime/child_exit.rs`'s `spawn_thread` recorded

    let stack_top = parent.stack_top;

for the child thread - the **parent's** stack top, which is the group's main
stack (`0x3f…`), while the thread's own stack is the `mmap`-backed range the
caller handed `clone` (`0x7e…`, measured: `pthread_attr_setstacksize(1 MiB)`
comes back as `1052448` bytes in the guest, the same shape Linux reports).

`resolve_stack_growth` reads `stack_top` **per task**, so every fault a worker
took on its own stack compared `0x7e…` against `0x3f…` and left through the
`addr >= stack_top` arm: a refusal decided on numbers that were never about the
faulting stack. Linux does not grow a thread's stack either, so the *answer*
(SIGSEGV) was already right; what was wrong was the reasoning, and any
diagnostic written against those fields - including the one this hunt added -
could only ever describe the wrong map.

**What this does and does not claim.** It is bookkeeping with no behaviour
change to pin: a fault below a thread's own stack is refused before and after,
which is Linux's answer for a fixed-size thread stack. The reading it fixes is
the next diagnosis' (a refused thread fault now prints its own `top`/`floor`
rather than the group's), and the crash itself remains unexplained in §8.0.9's
terms - the faulting `sp` sits in the group's main-stack region, which no thread
should be using.

**The line's subject was a slot, and a thread's stack is not growable.** Two
corrections to §8.0.11, both found from the user's own reproduction:

- The refusal line printed `tid`/`tgid` as **task-table slots**, so `tid == tgid`
  was always true and `leader=true` carried no information; it also printed the
  group's `comm`, because that is the only name this kernel keeps. The line now
  asks the calling task's **pid namespace** directly (under the borrow it is
  already inside - `pid_number_of` takes the table again and would trip §6.181)
  and labels the name `comm=` with the honest note that a worker answers its
  group's.
- Growing a **thread's** stack is not Linux's behaviour, and here it was worse
  than wrong: `stack_floor` is the *group's* book, so a grown worker stack moved
  the low-water mark that the main stack's own growth is judged against - the
  next ordinary main-stack push was refused because a thread's address had
  become the floor. It showed up as `t-futex-requeue` dying with `exit=139` in
  one lane and nothing else. A fault below a thread's stack is now refused with
  `why=thread-stack`, which is the thread's own `SIGSEGV` and leaves the group's
  floor alone.

### 8.0.12 The reproducible `disk$0` crash: the chain is Linux's, and the handler has no stack (2026-11-21, item 332)

A desktop program died on `Ctrl+C` every time, and the fault line looked like a
kernel answer that could be wrong:

    alacrit:disk$0[736]: segfault at 3f19dff8 sp 000000003f19e000 error 6 ...
    mpos: alacrit:disk$0[736] died of signal 11

`error 6` is `0b110`: a **write** to a page that is not present, for a
user-mode instruction. `addr = sp - 8` with `sp` exactly page-aligned is a
`push` of a function prologue just below the stack pointer, and the bytes
`41 57 41 56 41 55 41 54 53 48 83 ec 18` are `push r15..rbx; sub rsp,0x18`
exactly. So the thread was at the very bottom of a stack it had used up.

Every step of the chain was measured, and every step is Linux's answer:

* **The stack walked down one page per fault, legally.** `mpos: stack grow`
  lines show `page` exactly one page below `was_floor` every time; the
  unbudgeted "jump" and `mremap` watchers never spoke; the eager list had
  `n=1`, `first=top−0x800000..top`, i.e. one `[stack]` range of exactly
  `RLIMIT_STACK` (8 MiB). The refusal then reads
  `page=0x3f19d000 top=0x3f99e000 floor=0x3f19e000 limit=0x800000 why=below-limit`
  — the 2049th page, which Linux refuses too.
* **`SIGSEGV` was raised and delivered to the program's own handler.**
  `mpos: deliver trap sig=11 handler=0x7da39d4aa0f0 sp=0x3f19e000 default=false`
  — a handler at image offset `0x22e0f0`, `default=false`, so this kernel chose
  the program's handler, as it must.
* **`Ctrl+C` is not the signal that kills it.** The delivery record for
  `SIGINT` is
  `mpos: deliver trap sig=2 handler=0x7d19b834e046 sp=0x3fc693c0 default=false flags=0x14000004`.
  `0x14000004` = `SA_SIGINFO | SA_RESTORER | SA_RESTART` and **`SA_ONSTACK`
  (`0x08000000`) is not set** — the program never asked to run on an alternate
  stack, and `sp` there is near the top of the stack, i.e. the delivery happened
  while the stack was shallow and correct.
* **No delivery storm, no misattribution.** The powers-of-two delivery counters
  never printed (fewer than 64 deliveries), `rt_sigreturn` semantics are pinned
  by `t-sigreturn` on both kernels, and the thread is the **leader**
  (`pid == tgid`, `leader=true`), so this was not a worker judged against the
  main stack — that defect (§8.0.11) was fixed first and changed nothing about
  this reproduction.

The chain, then: `SIGINT` reaches the program's handler while the stack is
shallow; the handler (or the cleanup it starts) recurses through one small
indirect-dispatch region of the program's own `.text` until the stack is
legally exhausted; the fault below the limit is refused the way Linux refuses
it; `SIGSEGV` is generated and delivered; and the program's `SIGSEGV` handler
cannot run, because the only stack it has is the one that just overflowed. The
thread dies of `SIGSEGV` on Linux exactly as it does here.

**No kernel defect is demonstrated, and that is the finding worth keeping.** The
diagnostics that produced it were bounded ad-hoc prints added while chasing the
crash (`mpos: stack deep`, `mpos: stack grow/jump/extent/eager`, the syscall
`trail`, and the delivery counters); all of them are removed in the same commit
that lands this section, and what stays is the pin for the shape the chain ends
on — `t-signal-no-altstack`, which overflows a stack under a `SIGSEGV` handler
with **no** `sigaltstack` and asserts the child dies of the signal rather than
leaving through the handler, on both kernels. The positive half (with
`sigaltstack` + `SA_ONSTACK`) is `t-stack-overflow` (§8.0.9). A program that
wants to survive a stack overflow has to ask the kernel for a stack to survive
on; the kernel's answer in both cases is Linux's.

Rebuild note, because a stale payload cost several readings here: `boot/build.rs`
watches the kernel file's mtime, so `cargo build --target x86_64-unknown-none
--release` must be followed by `rm -rf
target/x86_64-unknown-uefi/release/build/mpos-boot` and the `mpos-boot` rebuild,
then `cargo xtask rootfs --arch x86_64`.
