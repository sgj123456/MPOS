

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

### 8.0.13 The same binary exits 0 on Linux: §8.0.12's "no kernel defect" was premature (2026-11-21, item 333)

§8.0.12 ended with "no kernel defect is demonstrated". A demonstration was
still owed, and it is cheap: run **the guest image's own binary** on real Linux.
It runs there, because the image's whole library closure comes out of the image
with one `debugfs -R "rdump /usr/lib …"` (the image's `/lib -> usr/lib` symlink
resolves, so no per-library chasing) and the host has a musl loader at
`/lib/ld-musl-x86_64.so.1`. Same binary, same musl, same `RLIMIT_STACK`:

    $ build/scratch/alac/host-run.sh          # headless weston + the guest's alacritty
    app running (pid …), sending SIGINT
    exit status 0

**It exits 0.** Linux hands the same program the same signal and it shuts
down cleanly; this kernel's guest gets a `SIGSEGV` at image offset `0x1e00xx`.
So something here does make a difference, and §8.0.12's chain — "the program
recurses, and Linux would recurse too" — is not enough.

Reproduced without a human at the keyboard, which is what makes it measurable
at all: the probe starts the image's own compositor (`/root/start-weston.sh`,
DRM+GL; the headless backend is not shipped in the image), starts alacritty on
it, and sends the signal itself.

    XDG_RUNTIME_DIR=/run/user/0 … /root/start-weston.sh --socket=alac &
    WAYLAND_DISPLAY=alac alacritty &   ; sleep 6 ; kill -INT $AP

**What the readings then exclude:**

* **It is not the `SIGINT` handler.** `kill -TERM` crashes identically
  (`[1e0047]`), so this is the **shutdown path**, whatever signal starts it.
* **It is not the compositor's GL path.** `LIBGL_ALWAYS_SOFTWARE=1` changes
  nothing.
* **It is not a list grown over the app's life.** `/proc/<pid>/status` sampled
  14 times over 28 s: `rss` 9580 → 31536 kB flat, `VmStk` 76 kB — nothing
  accumulates and the stack is untouched until the signal arrives.
* **It is not a short stack.** The recursion follows whatever stack it is
  given: `ulimit -s 2048` dies at 2 MiB, the default dies at 8 MiB, and with
  `USER_STACK_MAX` raised to 32 MiB and `ulimit -s 32768` it dies at 32 MiB.
  Unbounded, not a finite deep structure.
* **It needs a live Wayland connection.** With `WAYLAND_DISPLAY=nonexistent`
  the same binary exits **cleanly** (`exit=1`, winit's
  `WaylandError(Connection(NoCompositor))`); with a compositor it runs and then
  crashes. An app that never connected never recurses.
* **The crashing code is Rust drop glue, not the event loop.** Disassembling the
  FDE that covers the fault (`0x1df331..0x1e0a69`, 5 944 bytes) gives a 7-arm
  jump-table dispatch whose arms free the enum's fields through
  `mov 0x58(%rsp),%rdi; test %rdi,%rdi; je …; add $-8,%rdi; call *%r13` with
  `%r13 = free` (`1df3da: mov 0x2c1ad7(%rip),%r13  # free@Base`); one arm walks
  a slice freeing two pointers per 0x10-byte element. Stack samples across the
  whole descent repeat **the same** heap pointer, the `free` pointer and a
  return address inside that FDE in every frame — a frame chain re-entering the
  destructor of the same live object, i.e. a cyclic structure, dropped forever.
* **A "double free" was chased and the instrument lied.** An `LD_PRELOAD` free
  interposer that keeps a table of freed pointers reports `DUP-FREE` on this
  kernel — and **the same detector reports `DUP-FREE` on real Linux too**, with
  *different* call sites, because musl reuses addresses between frees. A
  duplicate with the *same* call site is the interesting shape; a detector that
  also tracks allocations (the way to tell them apart) breaks this program
  (`memory allocation of 512 bytes failed`, `SIGABRT`), so that instrument is
  out until its own breakage is understood. An instrument that stops calling
  the real `free` changes the program it measures; two earlier versions only
  stopped it and their readings are void.

**The "never blocks" lead was measured and is refuted, and the two machines'
shutdowns can now be diffed call by call.** The 23 % figure was startup load:
sampled again, the app reads `ticks=101` at 10 s and `ticks=117` at 35 s — 16
ticks over 25 s, ≈0.6 % of one core, `state=S` — so it *does* reach a settled
idle state, and the crash also comes when the signal is sent at **30 s** and
**60 s** of uptime (`[1e0047]`, same death), so it is not a startup window and
the "the loop is ours" question it raised is not the question. The clock was
measured rather than argued too: 20 s of back-to-back `clock_gettime
(CLOCK_MONOTONIC)` in the guest gives `samples=4 780 817 max_step=1 153 680 ns
big_step=1 153 680 ns jumps=0`, and under startup load `max_step=48 390 825 ns
jumps=0`, against the host's `samples=420 253 668 max_step=117 422 ns jumps=0` —
no backwards step and no discontinuity, so the compositor log's `unexpectedly
large timestamp jump (from 25363 to 31517)` is starvation while the app started,
not a clock defect. The missing **vDSO** (`AT_SYSINFO_EHDR` absent,
`docs/notes/06-process-management.md` §6.136) is still a real, named divergence —
it changes which door a signal is taken at and the syscall shape of every clock
read — but it is not evidence for this crash.

Both halves of that claim come from an instrument this kernel can now use *in
the guest*: `PTRACE_SYSCALL` and `PTRACE_GET_SYSCALL_INFO` are served
(`src/syscall/linux/proc.rs:1812`, `:1639`), so a static musl tracer was written
and run inside the guest — the same per-call record the host `strace` gives,
which is the only way to diff the machines. It validates end to end:
`/opt/gtrace /bin/true` → `calls=20` with entries and exits in order
(`rt_sigprocmask`, `execve`, `mmap`, `mprotect`, … `exit_group`), and the same
tracer on the host's alacritty → `calls=4096`. On the guest's own alacritty
(SIGINT after 8 s) it counts **1 350** calls for the whole life of the traced
leader, and its in-sequence markers place the end exactly:

    --- signal 2       (call 1343 of 1350)
    --- signal 11      (1344)
    rt_sigaction a0=11 (1345, the app installs its SIGSEGV disposition)
    rt_sigreturn       (1347, returning to image base + 0x1e0046)
    --- signal 11      (1349)  → died of signal 11

and the kernel's own trail of that death is `poll ret=-4`, `rt_sigaction`,
`rt_sigreturn` — which also closes §8.0.12's open question: `poll` **does**
answer `EINTR` for a pending signal. What separates the two machines is not the
event loop and not the clock but the shutdown: on the host the same thread's
last calls are a `munmap` storm (`65536 ×12, 32768 ×4, 16384 ×6, 12288 ×2,
4096, 8192 ×2, 4096 ×3`) ending in `exit_group(0)`, while in the guest there is
**no `munmap` after the signal at all** — the thread returns into the drop glue
and recurses without a single syscall, so the object it keeps dropping is
already destroyed or cyclic before the shutdown walks its structure.

**The settled shape is the CPU count, not a missing initialisation.** The same
binary, from the image's own library closure, idles on the host with **38 threads
and 420 mappings** (`36` ticks, unchanged over 5 s, `SIGINT` → exit 0) and in the
guest with **3 threads and 238 mappings** at ≈0.6 % CPU before it dies. The host
has **16** CPUs and `assets/configs/machine.toml:45` gives the guest **1**; the
extra thirty-odd host threads are mesa/LLVM worker pools that scale with the CPU
count, while the guest's own trace shows the app creating exactly the threads it
asks for (two `clone` successes, `PTRACE_SYSCALL`-visible, `ret=0`). So the
thread count is a consequence of the machine's size and not the divergence.

**The stack-consuming code keeps re-entering one function.** A deep-frame dump at
the `SIGSEGV` stop — 256 words read through `PTRACE_PEEKDATA` by the tracer, which
is the only process that can read the tracee's stack without the kernel changing —
shows the stack floor filled with a **0x50-byte record repeated every 80 bytes**,
26 times in 2 KiB and byte-identical: four pointers (`0x7e56fc6d7250`,
`0x7d8a97e9d300`, `0x7e56fc7efe90`, `0x7e56fc81b750`), the constant `2`, a code
pointer `base + 0x1e01a9` **inside the same drop-glue FDE** (`0x1df331..
0x1e0a69`) and two stack pointers. The control is the same instrument's first
dump, at the `SIGINT` stop (`sp=0x3fa7e140`, the event loop): no repeated record —
the most common value there appears five times — so the repetition is the
recursion's own shape, not the dump's. Two readings fit it, and the next
instrument separates them: if `base + 0x1e01a9` is executed once per level, the
recursion's frame is 80 bytes and the difference from Linux is in the data; if it
is never executed, the stack is being filled with identical 80-byte records and
the destructor is a symptom, not the cause. An `int3` at that address counted with
each hit's `rsp` decides it — `rsp`s 0x50 apart are frames, a `rsp` that does not
move is data — and the tracer can write it in the guest and on the host alike,
which is what makes this an A/B rather than another hypothesis.

An instrument lesson from the same run: `puthex` in the tracer writes its line
with **one** `syscall(SYS_write)`, so a short write on the serial console turned
`0x3f288000` into `0x3f2880`. A digit-count mismatch is an instrument bug before
it is an address — the words read at the true `sp` were valid, which is why the
dump looked right while the number printed wrong.

**State of the tree after this section:** the syscall `trail` (256 entries,
run-length folded, printed once per crash to `die_of_fatal_signal`) is **kept**
as a bounded, allocation-free instrument because the next reading needs it;
every other ad-hoc print from §8.0.12's round is gone. The in-guest tracer is a
probe, not shipped code, so it lives beside the claim it measured as
`.workbuddy/gtrace.c` with `.workbuddy/gtrace-guest-alacritty.sh` and
`.workbuddy/gtrace-host-alacritty.sh` (rebuild: `musl-gcc -static -O1 -o gtrace
gtrace.c`), and the clock probes as `.workbuddy/clockjump.c` with
`.workbuddy/alac-steady.sh` and `.workbuddy/alac-delay.sh`. Exercising
`PTRACE_SYSCALL`/`PTRACE_GET_SYSCALL_INFO` with a real tracer is itself the
first proof that those calls are served — §8.0.12 could only read the dispatch
arms. What is pinned today is the two-kernel equivalence §8.0.12 already pinned
(`t-signal-no-altstack`, `t-signal-trap-door`, `t-sigreturn`); nothing here pins
the recursion, because its cause is still open.

The standing lesson is the one this file keeps re-learning: **a chain of
individually-legal steps is not a measurement of the outcome.** §8.0.12's every
link was correct and the conclusion was still wrong, because the way to test
"Linux would do the same" is to run Linux.
