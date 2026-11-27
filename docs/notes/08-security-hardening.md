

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

**The crash needs no signal at all, and the recursion is unbounded.** Two
measurements taken after the sections above shrank the question further:

* Run the *plain exit path*: `timeout 20 alacritty -e /bin/true` on the guest's
  own compositor. The child exits by itself, nothing sends a signal, and the
  app still dies — `EXIT-TEST1 rc=139`, `segfault at 3f5d7ff0 ip …[1e0079]
  error 6`, `died of signal 11`. So `SIGINT` was never the cause; it only made
  the moment repeatable. What recurses is the **teardown after the child
  exits**.
* Raise the stack ceiling and ask again. With the kernel's cap lifted and
  `ulimit -s 262144` (256 MiB), the same run still dies — `segfault at
  2f972ff8 ip …[1e004b]`, `sp 2f973000` — i.e. it descended the **whole 256
  MiB** and then faulted below it. A finite-but-deep structure would have
  finished somewhere; this one follows whatever stack it is given, so the drop
  chain is a cycle (the 2/8/32 MiB readings said the same at smaller sizes).

**What the last calls say.** The kernel trail filters by tid and printed the
dying thread's final six returns for that run: `poll` → `1`, `read` → `23`,
`read` → `-11` (`EAGAIN`), `poll` → `-4` (`EINTR`), `rt_sigaction` → `0`,
`rt_sigreturn` → the app's text. On real Linux the same program's teardown is a
long `munmap` storm (65536-byte blocks down to 4096) ending in `exit_group(0)`,
and an `int3` at the drop glue's own `.eh_frame` entry never fired there — the
Linux run does not execute that destructor at all. The guest enters it, and the
first thing it does is re-enter itself.

**Recycled memory is not the leak it looks like.** The obvious corruption
source — a frame handed back to a program without being scrubbed, so a fresh
object starts life holding the previous owner's pointers — was measured and is
absent: a probe maps 8 MiB, fills it with `0xaa`, unmaps, and repeats four
times (and three more after a forked child fills and exits); every mapping
reads `first=0 dirty=0`. A fresh anonymous page is zero here as it is on Linux.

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

**Correction (2026-11-22, item 336): the crash site was named 0x5000 away.**
This section's crash ip came from the kernel's own `segfault ... in
/usr/bin/alacritty[1e004f, ...]` line, and that bracket is a **file offset**,
not a virtual address - Linux's shape, `ip - vm_start + (vm_pgoff << PAGE_SHIFT)`.
The disassembly this file's earlier paragraphs quote is by **vaddr**, and this
binary's text `PT_LOAD` sits `0x5000` into its mapping, so the crashing
instruction is at vaddr `0x1e504f`, not `0x1e004f`. The runtime byte dump at the
fault stop says it outright:

    BYTES rip=0x7dae6c01d04f
      off=0x1e504f
      addr=0x0
      w=0x3d8b4c18ec834853   ->  53 48 83 ec 18 4c 8b 3d
      w=0xfff854d002c0c9d
      w=0x4f8b490000026484
      ...

`53 48 83 ec 18 4c 8b 3d` is `push %rbx; sub $0x18,%rsp; mov ...(%rip),%r15`:
the faulting instruction is the **fifth push of a function's prologue**, with
`sp` exactly at the stack floor (`addr = sp - 8`, `error 6`). That frame is five
pushes (40) + `0x18` (24) + the return address (8) = **`0x50` bytes** - the exact
stride of the repeating `0x50`-byte stack record §8.0.13 counted 26 times in
2 KiB. So those records are **the frames of this recursion**, not a data-filled
array, and the "either/or" this file left open was settled by the byte dump.

Everything armed before this correction was armed `0x5000` away (the "drop-glue
FDE `0x1df331..0x1e0a69`" attribution included), which is why every breakpoint
on it answered zero hits while the crash kept landing "inside" it.

**The armed A/B cannot be the discriminator (measured 2026-11-22).** With
`PTRACE_POKETEXT` repaired (§8.0.17) the tracer finally counts the trap it
plants, and what it reads is this: the recursion's prologue is vaddr `0x1e5048`
(`0x1e504f` is the push that faults), the frames march down `0x48` at a time,
and every level's saved return address is the same value - offset `0x1e51a9`,
the instruction after `call *%rax` at `0x1e51a7`, *inside the same function*. So
the function dispatches, through a pointer it reads out of the structure
(`mov -0xb8(%r12),%rax; cmp $0x2,%rax; ... call *%rax`), to itself: a cyclic
callback chain, which is what 256 MiB of stack and "no syscall before it dies"
had already implied.

What the breakpoint cannot be used for is the comparison. Real Linux, the guest
image's own binary under the tracer, five runs of the **no-signal** teardown
(`alacritty -e /bin/true`, whose child exits by itself): **unarmed**, 2 of 2 end
in `munmap` … `exit_group` with **zero** `SIGSEGV` stops; **armed at
`0x1e5048`**, 2 of 2 take **two** `SIGSEGV` stops (each handled - `epoll_pwait`,
`rt_sigaction(SIGSEGV)`, `rt_sigreturn`), never reach `exit_group`, and one
faulted with `BYTES rip=0x7` - a jump through a pointer whose value is not one.
Planting the trap changes Linux's own outcome, so a breakpoint cannot decide
whether the guest's data is cyclic. On the guest the same probe takes **no** hit
in its 25 s window (`BP armed at 0x7d35acb53048`, `BP byte read back 0xcc`):
tracing this teardown slows the app past the window's end. The one comparable
shape - Linux's single hit at `sp=0x7ffd03ea5730`, near the stack top, with its
caller in a different module (`base + 0x55888b`) - is recorded as suggestive,
not decisive. The next reading must be **read-only**: a write watchpoint on the
callback slot (`DR0`/`DR7`, whose own ABI has to be measured before it is
believed), or a kernel-side record of the teardown's VMA operations set against
the host `strace`.

**The protocol stream says the crash is before the first frame, and the caller
reading says the dispatch is jumped into (measured 2026-11-22).** Two readings
narrowed item 333 further, neither a diagnosis.

*The protocol stream.* `WAYLAND_DEBUG=1` on the app's own stderr, the same
binary and the same `-e /bin/true`, real Linux under a headless weston and the
guest under its own compositor (`build/imgcmd/alac-wd2.sh`, log
`build/scratch/alac/wd-host.log` for the host side). A line-for-line diff is
**not available**: the two compositors advertise different global sets and the
streams diverge at line 13 - the guest receives 125 `global` events against the
host's 105, because weston 16 in the image also advertises
`wp_alpha_modifier_v1`, `wp_commit_timing_manager_v1` and
`wp_fifo_manager_v1`. So "the same protocol conversation" is not what the two
machines have, and any conclusion that needs it needs the same compositor
version on both, which the image's weston (no headless backend) cannot give this
host. What the landmark counts do say is *where* the guest stops:

| landmark | guest | host |
|---|---|---|
| `get_subsurface` / `set_sync` | 5 / 5 | 5 / 10 |
| `create_region` | **0** | 5 |
| `create_pool` | 2 | 3 |
| `create_buffer` | **0** | 6 |
| `attach` | **0** | 6 |
| `delete_id` | 14 | 35 |

The guest creates its five cursor subsurfaces and then recurses **before the
first `create_region` and the first `create_buffer`** - inside window setup, not
after a signal and not (as the earlier runs suggested) inside the teardown that
follows one. The no-signal reading (`alacritty -e /bin/true` also dies) and this
one agree: what the app never reaches is the frame, and what it reaches and
never leaves is the setup that follows the cursor subsurfaces.

*The caller reading.* The tracer's breakpoint reports the word at `rsp` and the
word above it, resolved against `/proc/<pid>/maps` dumped in the same boot
(`GT_MAPS=1`; the reports are one `write(2)` per line, because per-word writes
interleaved with the console and split `MM a-b` from its path). At the first
hit: `rsp+0 = 0x13`, `rsp+8 = 0x7e9215a8588b`, resolved to
`/lib/ld-musl-x86_64.so.1 +0x4b88b` - which `objdump -d` shows inside musl's
`exp`, a register-save gap no caller can return to. So there is **no return
address** at the first hit: the first entry into the function is by a **jump**,
not a `call`. Every deeper hit has `rsp+8 = alacritty + 0x1e51a9` - the return
address of the `call *%rax` at `+0x1e51a7`, inside the same function - and
`rsp+0 = 0x2`, the key. The first entry's argument is `0x13`; the recursion's
is `0x2` at every level. On real Linux the same function is entered **once**
(key `0x11`, one hit) and returns.

*Instrument lesson.* A breakpoint on the first byte of a prologue is taken
**before the pushes**, so the word at `rsp+8` is not the return address and a
stale stack word looks like a caller in another module. The way to tell the two
apart is the resolution the tracer now prints: a return address is inside a
mapping with an offset that `objdump` knows; `so +0x4b88b` inside `exp` is not.
The reading that matters is the one at the level **below** the first, where the
`call` has happened.

Still open, and the next instrument is the write watchpoint on the callback slot
(`DR0`/`DR7`; Linux's own debug-register ABI is measured - `u_debugreg` at
offset 848, DR4/DR5 refusing `EIO`, a write watchpoint reporting `SIGTRAP` with
`si_code 4` and `si_addr` the instruction address - so the kernel half of it is
a named gap, not a guess), plus the aarch64 half of that ABI, whose shape is
`u_hwdebug_state` rather than this table.

### 8.0.14 `PTRACE_SINGLESTEP` across a syscall ended the machine: `MSR_FMASK` did not mask `TF` (2026-11-21, item 334)

Chasing item 333 the tracer was taught to single-step the tracee
(`GT_STEP=<n>`), and the guest answered with a machine-killer instead of a
trace:

    ST i=143  rip=0x6e370ba30  sp=0x3ff85bd0
    KERNEL PANIC: debug (vector 1)
    err 0x0  rip 0xffffffff8023d620  cs 0x8  rflags 0x102
    rip is kernel (not page-aligned), cs.rpl = 0

`rflags 0x102` is the smoking gun: **TF (bit 8) set with `cs = 0x8`**, i.e. the
debug trap was taken in kernel ring. `PTRACE_SINGLESTEP` arms `RFLAGS.TF` in the
tracee's saved flags (`STEP_BIT = (18, 1 << 8)`,
`arch/src/arch/x86_64/mod.rs:563`), and a `#DB` raised *by* the `syscall`
instruction is delivered **after** the instruction has switched to kernel ring —
so it is a kernel-mode exception, and the kernel-mode path
(`rust_trap_kernel`) panics: `KERNEL PANIC: debug (vector 1)`
(`src/kernel_services.rs:502` maps vector 1 to `"debug"`).

The defect was one constant in `arch/src/arch/x86_64/syscall.rs:66`: the
`wrmsr` of `MSR_FMASK (0xC000_0084)` wrote `(1u32 << 9)` — IF only — under a
comment that said exactly "mask interrupts on syscall entry (IF=0)". Linux's
syscall mask clears **TF** as well, and for precisely this reason: the mask is
applied to `RFLAGS` on entry, while the tracee's original flags go into `R11`
and come back through `sysret`, so masking TF on entry does not lose the step —
it moves the trap to user ring, where the tracee's own `#DB` is supposed to be
delivered. The fix writes `(1u32 << 9) | (1u32 << 8)`.

**The machine-killer is user-reachable and nothing pinned it.** `grep -rln
"PTRACE_SINGLESTEP" user/tests/src/bin` matched no file, while the kernel
advertised the request (`src/syscall/linux/proc.rs:1812`, the
`PTRACE_CONT | PTRACE_SYSCALL | PTRACE_SINGLESTEP` arm that arms `STEP_BIT`) —
a request it claims to serve, whose ordinary use kills the machine. `t-single-step`
now pins it: a parent forks, the child asks for `PTRACE_TRACEME`, stops, then
makes `CHILD_ITERATIONS = 24` real `getpid` calls, and the parent walks it with
`PTRACE_SINGLESTEP` counting stops. The child calls a syscall **on purpose**: a
pure-arithmetic loop never executes `syscall`, so a test built from arithmetic
passes on the broken kernel too. Claims: the first stop arrives; the child
exits on its own status 0; the walk ends before its 200 000-step ceiling; every
instruction produces a stop (`steps > CHILD_ITERATIONS`).

**Measured, both directions.**

    host Linux      2729 stops for 24 syscalls   PASS
    guest, fixed   2730 stops for 24 syscalls   PASS   (TSS_RC=0)
    guest, pre-fix  ok: the tracee's first stop arrives (713 = 713, stopped=true)
                    KERNEL PANIC: debug (vector 1)      ← the counterfactual

The counterfactual run used the same image and the same program, with only the
`MSR_FMASK` value reverted. After the fix the `GT_STEP` probe that had panicked
at `ST i=143` ran **101 steps with no panic**; it then goes quiet inside a
blocking wait, which is a limitation of the stepping instrument (a tracee parked
on purpose produces no instruction stops), not a second defect.

**The aarch64 half: one bit is not a step, and the exception class was wrong.**
The dual-arm gate - which the first commit's single-arm runs had not asked -
turned both aarch64 lanes red: `t-signal-trap-door` (a latent failure: the test
read the handler's register file at x86_64's offsets) and `t-single-step`.

*t-signal-trap-door*: aarch64 inserts the 128-byte signal mask between
`uc_stack` and `sigcontext` and 16-aligns it, so the register file starts at word
176 with `sc::PC` at word 33 and `sc::SP` at word 32
(`arch/src/arch/aarch64/signal.rs`, which is Linux's own `struct sigcontext`),
where x86_64's layout is word 40, 16 and 15. The test now carries both layouts
under `#[cfg(target_arch)]`.

*t-single-step*: aarch64's step is **two** bits - the tracee's `SPSR_EL1.SS`
(bit 21 of its saved `pstate`, `STEP_BIT`) *and* `MDSCR_EL1.SS`, the debug unit's
own enable. With only `SPSR` set the walk produced exactly **one** stop (the
`SIGSTOP` that armed it) and the child ran to `exit`. Where the arming lives
mattered as much: a stopped tracee is resumed through the **EL0 trap return**
(the restore block in `arch/src/arch/aarch64/vectors.rs` that writes `SPSR_EL1`
and `eret`s), **not** through `UserFrame::resume` - a diagnostic placed there
printed nothing at all, which is how the omission was found (twelve earlier
`on=false` prints had been consumed entirely by boot-time resumes).

The exception class was the other half: `0x36`, which the first cut guessed, is
not ARM's software step, so the exception fell into the EL0 fault classifier,
which read the **stale** `FAR_EL1` (no abort had happened) and killed the program
one instruction at a time -

    t-single-step[543]: segfault at feb962297000 ip 0x260ce8 … error 0
    user fault at 0xfeb962297000 (ESR 0xcb000022, pc 0x260ce8, sp 0x3f8f7b30)

`0xcb000022 >> 26 = 0x32`: ARM's **software step at EL0**, beside `0x33` at EL1,
`0x34`/`0x35` watchpoints and `0x3C` `BRK`.

**What is measured, and what is the emulator's.** For the same child on the same
program, x86_64 counts 2729 stops and aarch64 19 (twice: 19 and 19), while the
kernel's own counter records 18 step exceptions at **consecutive** `pc`s
(`0x260ce8, 0x260cec, 0x260cf0, …`) - real per-instruction stepping, but only for
the blocks the emulator translates *while the step is armed*: an already-translated
block runs un-stepped, so a loop stops stepping once its blocks are cached. That
is TCG's granularity rather than the kernel's, and this machine cannot distinguish
it from hardware's behaviour; the pin's bar is therefore per machine - more stops
than the loop's iteration count on x86_64, more than a handful on aarch64 (a
kernel that lost the arming stops exactly once). The claims that hold on both
machines are the ones the kernel owns: the request is accepted, stops arrive, the
tracee completes, and the machine is still running to print it.

Instrument lessons this round re-taught, all of them in the tracer
(`.workbuddy/gtrace.c`): a hex printer that "skips leading zeros" skips **every**
zero nibble, so `0x3f288000` printed as `0x3f2880` — every earlier `sp`/`rip`
reading was suspect; the ELF base is the mapping whose **file offset is 0**, not
the `r-xp` mapping (which starts `0x5000` in); and a `0xcc` written at the exec
stop is erased when the loader maps the program, so arming must be retried on
every stop until a hit arrives. The breakpoint then answered `hits=0` at
`base + 0x1df331`, `0x1e004f` and `0x1e01a9` **on both machines**, including a
run whose patched byte was read back as `0xcc` at the fault — so the FDE covers
more than the function that runs, and the repeated code pointer in the stack
record is data, not a call site. That leaves item 333's recursion unexplained
and its next instrument unchanged.

Rebuild note for a hand-built boot (the loader carries the kernel as a payload,
and `esp-refresh` is what puts it in an image):

    cargo build --target x86_64-unknown-none --release
    CARGO_TARGET_DIR=$PWD/build/uefi-target \
      MPOS_KERNEL_ELF=$PWD/target/x86_64-unknown-none/release/mpos \
      cargo build -p mpos-boot --release --target x86_64-unknown-uefi
    cp build/mpos-uefi-x86_64.img <img>
    bash build/imgcmd/esp-refresh.sh <img> \
      build/uefi-target/x86_64-unknown-uefi/release/mpos-boot.efi

### 8.0.15 A private mapping of a frame-backed object was a second name for it (2026-11-22, item 335)

Item 333's remaining reading was "the app's object graph is silently corrupted
into a cycle", and the sharpest way a kernel corrupts one is **aliasing**: two
mappings that should be independent sharing physical memory. The probe written
for it (`build/scratch/alias/a.c`, `ALIAS` lines) makes four claims, each a form
of "two things that are not the same must not behave as one":

1. two live 16 MiB anonymous mappings filled `0x11` / `0x22` and read back page
   by page;
2. `fork` copy-on-write in **both** directions - the child sees the parent's
   bytes, writes its own, and the parent still reads its own;
3. eight threads × twelve rounds, each mapping 4 MiB, filling a per-thread
   pattern and checking it - concurrency must not cross-contaminate;
4. a `memfd` mapped once `MAP_SHARED` twice and once `MAP_PRIVATE`: the two
   shared views are one memory, a private **write** must not reach the object,
   and a later shared write must not reach the private page after it was
   written.

On real Linux (the host, same static binary) all four are clean, and on the
guest the first three were clean too. The fourth failed, twice:

    FAIL: a private write does not reach the object (object 0x66)
    FAIL: a shared write does not reach the private copy (private 0x77)

The private view had written `0x66`; reading the object **through the
descriptor** (`pread`, no mapping involved) answered `0x66`. So the write went
into the object. Then a shared write of `0x77` changed what the private view
read. The private mapping was not a copy of the object; it was a second **name**
for it.

### The mechanism

`mmap` records a frame-backed mapping as `VmaKind::Frames { object, offset,
shared }` (`src/syscall/linux/proc.rs`'s `frame_backed` arm) and the field's own
doc says what `shared: false` means: "a `memfd` mapped `MAP_PRIVATE` aliases the
same frames but is *not* a shared mapping - Linux prints it `p`, and a write
through it is a private fault that never reaches the object"
(`src/mm/vma.rs`). The fault path then installed the object's frame with the
VMA's own permissions: `claim_object_page` fetched the page from the object,
`adopt_claimed` mapped it, and `space.try_map(Mapping { .. flags: vma.prot })`
made it **writable** - so no write fault was ever raised, and nothing had a
chance to copy. The comment was a promise the code did not keep.

### The fix

Three places, one rule: a private `Frames` page is copied before it is adopted.

* `Claim::Frame` gained `private` (taken from the VMA's `shared` bit in
  `claim_object_page`), so the claim's caller **outside** the table borrow knows
  whether a copy is owed.
* `adopt_claim` (`src/sched/runtime/child_mm.rs`) makes it: `private_copy`
  allocates a user frame, copies the object's page into it, and hands the
  object's frame reference back - `page_at` frames are owned by whoever asked
  for them, and the copy has to be the only owner of the new page.
* `populate_in`'s `Frames` arm does the same, so the fault door and the
  non-faulting door (`process_vm_readv`, `PTRACE_POKEDATA`, `/proc/<pid>/mem`)
  cannot answer differently.

The copy is per page on first touch, the same shape a private mapping of an
ordinary file already has (`FilePages`), so a private mapping of a large
dma-buf or framebuffer costs one frame and one copy per page touched - what
Linux's own `MAP_PRIVATE` costs on the write.

### The pins

`user/tests/src/bin/t-mmap-memfd-private.rs` asserts the fourth probe's claims
through the descriptor (`pread`) as well as through the two mappings, so the
object's own bytes are read by a door no mapping shares. It is in the default
sweep on both machines.

The counterfactual is measured, not argued: the same test binary on the
**pre-fix** kernel (`build/imgcmd/disk-privold.img`) printed

    ok:    a private write does not reach the object ...  ->  FAIL: (object 0x66)
    ok:    a shared write does not reach the private copy ->  FAIL: (private 0x77)

and on the fixed one it prints `PASS`; real Linux prints `PASS` for the same
binary.

**This is not item 333's cause, and that is measured too**: with the fix in the
kernel the alacritty exit probe still dies (`EXIT-TEST1 rc=139`, `[1e0079]`;
`EXIT-TEST2 rc=139`, `[1e004f]`). A real aliasing defect was found and closed by
the route item 333 proposed; the teardown recursion is still open.

### 8.0.16 `PTRACE_GETSIGINFO` answered a record nobody queued (2026-11-22, item 336)

Chasing item 333 with the in-guest tracer, the byte dump above printed
`addr=0x0` **beside the kernel's own** `mpos: fault door ... addr=0x3f033ff8`:
the kernel knew the faulting address, and the door a tracer asks was not
answering it.

The mechanism was one line's shape: `PTRACE_GETSIGINFO` zero-filled the
`siginfo_t` and wrote only `si_signo` plus a code *derived from the stop's kind*
(`SI_USER` for a delivery stop, `SIGTRAP` for a boundary, the event number for
an event stop). But the record the tracee is about to be handed already existed
- `send_fault_signal` queues it through `send_signal_info`, which is where the
fault's `si_code` (`SEGV_MAPERR`/`SEGV_ACCERR`) and `si_addr` live, and the
tracer's stop is *the same signal*. So `si_addr` read `0` for every `SIGSEGV`
and `si_code` read `0` (`SI_USER`) for a fault no user sent - the two fields a
crash tracer reads first.

**The fix is a peek, not a synthesis.** `sched::pending_record_of(id, sig)` reads
the queued record without taking it (the standard-signal slot in
`task.siginfo`, or `RtQueue::first_of` for a real-time signal, and `None` when
the record was freed while its bit stayed), and the door renders it through
`SignalInfo::to_wire` - the same renderer a handler's frame and `sigtimedwait`
use, because three writers spelling one union is how they come to disagree.
The guard matters: a **syscall** stop carries `SIGTRAP | 0x80` when the tracer
asked for `TRACESYSGOOD`, which is not a signal number, so only a stop whose
reason is a signal (`event == 0 && signal <= 64`) consults the table at all -
asking the one-slot table with `0x85` would clamp onto `SIGRTMAX`'s record.
When nothing is queued (a boundary, an exec trap) the old minimal answer stands.

Measured on the fixture `t-ptrace-fault-stop` already had (a child storing to
`0x5_0000_0000`, `SIG_DFL`):

| where | `PTRACE_GETSIGINFO` at the fault stop |
|---|---|
| real Linux 7.3.4 | `signo 11 code 1 addr 0x500000000` |
| this kernel before | `signo 11 code 0 addr 0x0` |
| this kernel after | `signo 11 code 1 addr 0x500000000` |

The middle row is the counterfactual, measured on a pre-fix kernel image; the
claim is `t-ptrace-fault-stop`'s "and GETSIGINFO names the fault", which cannot
pass on the old answer because the fixture's address is non-zero on purpose.


### 8.0.17 A tracer's breakpoint was reported one instruction early, and AArch64's `brk` was not a breakpoint at all (2026-11-22, item 337)

Item 333's in-guest tracer had armed `PTRACE_POKETEXT` breakpoints at addresses
that the crash itself proved were executing and counted **zero** hits, while
`PTRACE_PEEKTEXT` read the patched byte back as `0xcc` the whole time. Two
defects held that shape, one per machine, and both are about the *stop* rather
than the *write*:

- **x86_64 rewound the tracer's `rip` by one.** The `#BP` door carried a comment
  saying "Linux's tracer rewinds it by one before reporting", and did it. It does
  not. Measured on Linux 7.3.4 (`build/scratch/pk/pk.c`): a tracer that writes
  `0xcc` over a live function's first byte and resumes reads `PTRACE_GETREGS`
  `rip = addr + 1` at the stop - the CPU pushes the *following* instruction, and
  the **debugger** subtracts the one because only the debugger knows what it
  wrote there. A kernel that subtracts on the tracer's behalf makes every
  debugger subtract twice and resume one byte into the previous instruction, so
  the tracer's own restore-and-continue landed on garbage: no hit was ever
  counted (and worse, the subject was pointed off the instruction it stopped on).
- **AArch64 had no arm for `ESR_EL1.EC` `0x3C` (`BRK`).** A planted `brk #0`
  fell through to the EL0 fault classifier, which read the **stale** `FAR_EL1`
  (no abort had happened) and killed the program with a `SIGSEGV`:

      t-ptrace-pokete[384]: segfault at fec9df9cd000 ip 0x254d64 … ESR 0xf2000000

  ARM's preferred return address for `BRK` is the trapping instruction itself,
  so the frame parks as it is; the new arm makes a traced one a breakpoint stop
  (`step_trap`) and a program's own `brk #0` a `SIGTRAP`
  (`FaultKind::Breakpoint`).

Both are pinned by `t-ptrace-poketext`, which patches a live Rust function's
first instruction, resumes its child until the child *calls* that function, and
claims the stop lands on the patched address (x86_64 one byte past the `int3`,
AArch64 on the `brk` - the one machine-shaped difference between the twins),
that restoring the instruction lets the child reach its own `_exit(0)`, and that
`PEEKTEXT` reads the write back. Measured:

| | real Linux 7.3.4 | this kernel before | after |
|---|---|---|---|
| x86_64 `rip` at a planted breakpoint | `addr + 1` | `addr` (rewound) | `addr + 1` |
| x86_64, restored instruction then resumed | child exits 0 | child never got the stop it was owed | child exits 0 |
| AArch64 `pc` at a planted `brk` | at the `brk` | `SIGSEGV` before any stop | at the `brk` |

The instrument lesson is the same one this file keeps paying for: the tracer was
not broken, the **kernel's report** was, and the zero it produced looked like
"the code never ran". With the rewind removed, the same tracer and the same
address (`vaddr 0x1e5048`, item 333's prologue) report hits immediately - 24 in
the first window after the `SIGINT`, all one past the patched byte - so the
prologue is a function the teardown calls over and over, which is the recursion
item 333 is still naming.

### 8.0.18 The debug-register ABI: a watchpoint that does not change the program (2026-11-22, item 338)

Item 333's last read-only instrument was a **data watchpoint**: a breakpoint
planted with `PTRACE_POKETEXT` changes the program under test (the traces above
show it changes Linux's own teardown outcome), while a watchpoint on the object
that is wrong does not touch a byte of code. That instrument had nothing to
stand on: `PTRACE_PEEKUSER`/`PTRACE_POKEUSER` accepted only the register file,
so every debug-register offset answered `EIO`.
`docs/ROADMAP.md` item 338 named the gap; this section is the measurement that
closes the x86_64 half.

**Linux's contract, measured on 7.3.4** (`build/scratch/dr/dr2.c`, and the shape
in `dr3.c` for the stop): `offsetof(struct user, u_debugreg) = 848`,
`sizeof(struct user) = 912`. DR0-DR3 are at 848/856/864/872, DR6 at 896, DR7 at
904. **DR4 and DR5 (880/888) do not exist**: a `POKEUSER` there answers `-1`
with `EIO`, and a `PEEKUSER` answers 0. Anything at or past 912 answers `EIO`.
`DR7` is not validated (`0xffffffff` reads back unmasked). A write watchpoint
armed as `DR7 = L0 | RW0=01 | LEN0=11` over an eight-byte-aligned word stops the
tracee at the store with **`SIGTRAP`, `si_code = 4` (`TRAP_HWBKPT`)**,
`si_addr` = the address of the **storing instruction**, and `rip` = the
instruction **after** the store - so a resume must not re-run it, which is the
one semantic a naive implementation gets wrong (the pin counts the store).

**What landed.** The per-task state is `crate::hal::DebugRegs { address: [u64;
4], status: u64, control: u64 }` carried in `Tracing::debug` beside the saved
register file, because the registers are part of *the stop*: a machine that
resumed without them would run the task with the previous tenant's watchpoints
armed. The door is the `PTRACE_PEEKUSER | PTRACE_POKEUSER` arm's debug area,
with the offsets and refusals above. Loading happens on the way back to code a
task will run - all three x86_64 trap stubs call a new
`rust_enter_user` after their Rust handler, and `rust_syscall` calls it after
the dispatcher returns, before `sysret` - so both doors carry the same state.
The cache is one word: `sync_debug_regs` compares the current task's slot and
skips the six `mov dr` writes when the owner has not changed; a slot is
**reusable**, so `alloc_slot` forgets it (`forget_debug_regs`), the same rule
that §6.90 paid for in exit records. AArch64 has the honest no-op
implementation (`u_hwdebug_state` is a different shape, still a named gap).

The `#DB` arm reads `DR6` and clears it (`take_debug_status`), clears `TF` in
the frame, and parks the task with a queued `SIGTRAP`/`TRAP_HWBKPT` record whose
`si_addr` is the instruction pointer. **One trap was measured on the way**:
`TRAP_HWBKPT` is 4, and 4 is also a `CLD_*` code, so a record without the
origin bit falls into the `_sigchld` union layout and renders `si_addr` as a
sender's `si_pid` - the guest answered `signo 5 code 4 addr 0x0` while the
kernel had queued `0x40808f`. Set `fault = true`
(`crate::hal::SignalInfo`'s one-bit origin, §6.102's rule) and the same stop
renders `addr=0x40808f`.

**The pin** is `t-hwbreakpoint`: a child traces itself, the parent pokes DR0 and
DR7 through `POKEUSER`, and the child's single `fetch_add` produces a stop whose
`GETSIGINFO` names `SIGTRAP`/`4` with a non-zero instruction address; then the
parent disarms, resumes **without** injecting the stop's signal, and the child's
exit status (1) proves the store ran once. The refusals are claims too: DR4/DR5
`EIO` on write and 0 on read, offset 912 `EIO`. Measured:

| claim | real Linux 7.3.4 | this kernel before | after |
|---|---|---|---|
| `POKEUSER` DR0 at 848 | served | `EIO` | served |
| `PEEKUSER` reads back | the word | `EIO` | the word |
| `POKEUSER` DR4/DR5 | `-1`/`EIO` | `EIO` (all offsets) | `-1`/`EIO` |
| `PEEKUSER` DR4 | 0 | `EIO` | 0 |
| offset 912 | `-1`/`EIO` | `EIO` | `-1`/`EIO` |
| the watched store | `SIGTRAP`, `si_code 4`, `si_addr` = instruction | never arrived | `SIGTRAP`, `si_code 4`, `addr 0x40808f` |
| after disarm + resume (signal suppressed) | store ran once | - | store ran once |

The pre-fix column is the pin's own counterfactual, measured in the guest on an
image built from the tree before the change (`build/imgcmd/disk-hwold.img`:
`FAIL: POKEUSER writes DR0 (Err(5))` … `FAILED`, exit 1). AArch64 leaves the
program out by name - `t-hwbreakpoint` is in that machine's `gaps` group, because
the machine has no debug-register area to give it.

**Cost.** One atomic compare per return to user mode; the six `mov dr` writes
happen only when the owning task changes. That is the price of a debugger's
instrument, paid by every program, so it is a load and a branch and not a
table climb.

### 8.0.19 A connecting socket reported itself readable, and a send on it said `EPIPE` (2026-11-22, item 339)

The report was a guest `rustup toolchain install stable`, which failed with
`client error (Connect) … tls handshake eof` while `curl` to the same URL, in the
same boot, answered `200`. The mirror, the DNS answer and TLS 1.3 were all fine
for `curl`, so the difference had to be in the caller.

**The wire.** A packet capture (`-object filter-dump` on the harness's user-mode
netdev) shows the two clients side by side: `curl`'s connection sends
`1603010614…` — a 1556-byte `ClientHello`, 1942 bytes over the life of the
connection — and completes; the failing client's connection completes the TCP
handshake (`SYN → SYN+ACK → ACK`) and then **sends nothing at all**, for the
whole 40 seconds until its own timeout killed it, after which the server's idle
close is what `rustup` reported as `tls handshake eof`.

**The smallest form.** A non-blocking `connect` to `198.51.100.1:443` (TEST-NET-2:
routed nowhere, so the socket stays in SYN-SENT) separates the three answers
that have to agree - `poll(2)`, `epoll_wait(2)` and `send(2)`:

| claim | Linux 7.3.4 | this kernel before | after |
|---|---|---|---|
| `connect` to a peer that never answers | `EINPROGRESS` | `EINPROGRESS` | `EINPROGRESS` |
| `poll(POLLIN \| POLLOUT)` on it | 0, `revents = 0` | `POLLIN` | 0, `revents = 0` |
| `send` on it, non-blocking | `EAGAIN`, no `SIGPIPE` | `EPIPE`, `SIGPIPE` raised | `EAGAIN`, no `SIGPIPE` |
| `epoll_wait(EPOLLIN \| EPOLLOUT)` on it | 0 events | 1 event, `EPOLLIN` | 0 events |
| a loopback connect that completes: `epoll_wait` | `EPOLLOUT` | `EPOLLIN` (never `EPOLLOUT`) | `EPOLLOUT` |
| `send` after it completed | copies the bytes | `EPIPE` | copies the bytes |
| the peer reads them back | yes | never sent | yes |

**The two defects, both predicates.** `socket_ready`'s TCP arm answered
`read: can_recv() || closing || !sock.may_recv()`, and smoltcp's `may_recv()` is
**false in SYN-SENT** — so a socket whose handshake is still in flight reported
itself readable. `tcp_send` answered `EPIPE` whenever `!sock.may_send()`, and
`may_send()` is false for the same states — so a send on that socket named a
*finished* connection for one nothing had been sent on, and raised `SIGPIPE`
with it. A `tokio`/`epoll` client (this one is `reqwest`/`aws-lc-rs`) registers
writability on the connecting socket, is handed `EPOLLIN` instead, and never
writes its first byte; a `poll`/`select` client (`curl`) asks for both
conditions at once and gets the right answer the moment the handshake lands,
which is why the same wire carried one and not the other. The end-of-stream case
the removed clause was standing in for is the `closing` set beside it: a received
FIN moves the connection to CLOSE-WAIT, which is in that set.

**Fixed.** `socket_ready` answers `read: sock.can_recv() || closing` and
`tcp_send` threads the wait for the two handshake states (`SynSent`,
`SynReceived`) instead of reporting a break. **Pinned by the new
`t-connect-ready`** (default sweep, both machines): the seven rows above are its
claims, and its guest arm on the pre-change kernel is the counterfactual -
`FAIL: poll on a connecting socket reports nothing ready (n=Ok(1), revents=0x1)`,
`FAIL: a non-blocking send … is EAGAIN (… BrokenPipe)`,
`FAIL: … and it raises no SIGPIPE (ran 1)`, `FAIL: epoll_wait … reports nothing
(n=1)`, `FAIL: epoll_wait publishes EPOLLOUT once the connection is up (n=1,
events=0x1)`, `FAIL: a send on the completed connection copies the bytes (…
BrokenPipe)`. On real Linux and on the fixed kernel the same binary prints all
thirteen `ok:` lines and `PASS`. The pin has since grown to twenty-two claims -
the two shapes above and the parked-waiter join are three runs' findings, each
added with its counterfactual instead of being folded into a neighbour.

A note on the environment: the 4 GiB image rebuild removed `build/imgcmd/`, so
this round's harness copies and probe images were rebuilt from scratch
(`.workbuddy/img-command-boot-2d.sh`, `.workbuddy/esp-replace.py` for the loader)
rather than reused.

**The second and third defects: a never-connected socket is not readable, and
`EPOLLET`'s edge is an arrival, not a difference between two scans.** Once the
connect was served the download still stalled - `0: error decoding response body`
/ `2: operation timed out` - with the server's last byte retransmitted against
our zero window. Three readings closed it:

1. A socket that has **never connected** is in `tcp::State::Closed`, which was in
   `closing`, so it reported `read: true` and `epoll` published `EPOLLIN` for a
   socket nobody could read yet. Linux answers that state
   `EPOLLOUT|EPOLLHUP` (`0x14`), measured with `build/scratch/ep/ep7.c`:
   `fresh: epoll n=1 ev=0x14 | poll=1 rev=0x14`, `synsent: ev=0x4`,
   `connected: ev=0x4`. Fixed by separating the two meanings of `Closed` (the
   `connected` bit already recorded which one it is), answering a never-connected
   socket writable, and giving `SocketInode` a `poll_hup` whose source is the
   socket's own state (`net::socket_hup`).
2. A descriptor added to an epoll set **while another thread was already parked**
   never joined that wait: `epoll_ctl(ADD)` did not subscribe the parked waiter to
   the new descriptor, so the connect's completion could not wake it. Measured
   with `mpos: eadd ep=5 fd=7 t=17071` against a wait that returned at
   `t=196777` - 180 seconds of one `epoll_wait` call. Fixed in `Epoll`: the
   instance keeps its parked waiters, and a successful `EPOLL_CTL_ADD` subscribes
   each of them to the new descriptor and wakes them when it is ready now.
3. **`EPOLLET` compared scans, and a draining caller never shows a scan the empty
   state.** `report()` reported a ready bit only when the previous scan had
   recorded it clear, and `collect` recorded the answer afterwards; a caller that
   reads to `EAGAIN` between two scans leaves the level set at every scan, so
   every later arrival was suppressed. The parked set said it plainly: `fd=4
   ev=0x80002001 et=3 r=1 w=1 bits=0x0` - the socket was readable, both bits had
   been recorded, and the answer was nothing. Fixed by making the edge an
   **arrival count**: each stream socket records
   `(state, recv_queue length, can_send)` after every stack poll, and the count of
   changes is what an `EPOLLET` entry compares instead of a scan difference
   (`Inode::poll_generation`, `Entry::et_gen`; nodes that cannot count keep the
   old comparison, generation `0`). **Superseded 2026-11-26**: one count served
   both directions, which fabricated an edge on the side that had not moved - the
   name is `Inode::poll_arrivals`/`Arrivals` now, one counter per direction
   (`docs/notes/03-filesystem.md` §3.44, item 358).

The acceptance moved in steps, each measured on the guest's own command
(`rustup -v toolchain install stable --profile minimal`): `client error
(Connect) … tls handshake eof` (defect 1) -> `error decoding response body`,
`operation timed out` (defects 2 and 3) -> rustup's own
`debug: downloading file url=https://rsproxy.cn/dist/2026-11-12/cargo-1.100.0-x86_64-unknown-linux-musl.tar.xz`
and `…/rust-std-1.100.0-…tar.xz`, both `debug: downloading with reqwest`, with
many parallel 16 KB stream reads (`mpos: rv h=23/h=36 … n=16464`). The next
failure in the same boot is a different bug: `tokio-rt-worker[714]: segfault at 0
ip 0000000000000000 … error 10` (instruction fetch from a not-present page), so
the toolchain install still fails - with `SIGSEGV` instead of a dead transfer.

That next bug's reading, recorded here so it is not re-derived: the crash is a
**broken resume through the syscall gate**, not an application pointer. A guard
at each door that returns to ring 3 (added temporarily, then removed) fired on
the gate door and printed `mpos: badreturn door=4 rip=0x0
rsp=0xffff8000781cacc0 task=18` - the frame the gate is about to `sysret` into
names the zero page as the next instruction and a **kernel stack** as the
program's stack, and `error 10` (`PFE_INSTRUCTION`, a fetch from a not-present
page) is what the CPU does next. `rsp` there is a kernel-stack address
(`ffff8000…`), so the value was never a user stack: the frame was written by
something that did not have a user context, or read from a block that was not
this task's. It does not reproduce on every boot (one run hung instead of
crashing), so the next instrument is a guard on the frame that *writes* it -
`deliver_at_trap`'s gate arm and `set_exec_return` - rather than on the door
that consumes it.

**That writer-side reading, and the two variants of the failure (measured
2026-11-23).** With `#[track_caller]` on the frame writer and a print when the
file it is handed names `rip == 0` or a non-user stack, the crash names its own
site: `mpos: badapply ip=0x0 sp=0xffff8000781cacf0 task=18 t=17795
at=src/syscall/linux/proc.rs:534`, and line 534 is `handle_rt_sigreturn`'s
**`apply_frame`** - so the gate is not what corrupts the frame; a handler
returned through a `rt_sigreturn` whose **frame bytes** carried `RIP = 0` and a
kernel-stack `RSP`, and the frame the delivery built was measured good at build
time (the matching print in `build_frame_at`, `mpos: badbuild …`, never fired).
The same command also fails a second way on other boots, and that one is **not a
kernel defect**: `mpos: rustc[716] died of signal 9` is preceded by
`mpos: kill9 sender=17 comm=tokio-rt-worker target=21 code=0` - rustup's own
tokio worker `SIGKILL`ed the `rustc` proxy child it had spawned, which had stopped
answering. So the kernel obeyed a user's kill; what remains is why that child
stops answering, and the leading candidate is the same frame shape (a handler
loop or a resume that never completes). The next instrument is therefore a
**round-trip pin** on the frame itself - `SignalFrame::enter` writes, `exit`
reads, byte for byte, with a counterfactual that fails today - which the kernel
does not have: the two operations are only ever exercised through a live
handler, so a `sigcontext` offset that drifted between them has nothing to fail
on.

**The round-trip pin landed the same day, and it passes - so the drift is not a
plain offset (measured 2026-11-23).** The two frame operations had no test of
their own: both were only ever exercised through a live handler, so a
`sigcontext` offset that moved between the write and the read had nothing to fail
on. The new `ipc` self-test case `signal_frame` (`src/syscall/kunit.rs`) lays a
frame out from a synthetic interrupted context - every register slot distinct,
`IP`/`STACK`/`EFLAGS` set to user-shaped values, a handler, a restorer - then
reads it back and requires every slot it names to come back unchanged, that the
handler is what the frame resumes on, that the frame is where a function entry
puts its stack (`sp % 16 == 8`), and that the frame's first word is the
restorer. It passes on both machines (`mpos-kunit 47 passed, 0 failed`), so the
writer and the reader agree on the layout for a *kernel-built* frame; what the
guest's `rustup` crash does is therefore either a frame the program itself
rewrote (a handler returning with a stack it clobbered) or a delivery whose
*interrupted context* was already wrong - the two live candidates the next
reading has to separate. The case is worth keeping while it passes: it is the
counterfactual for any future offset edit, the same role `t-mmap-*` plays for
the mapping surface.
**The frame is not rewritten, and the other variant is a `execve` parked on the
disk (measured 2026-11-23).** Two readings closed the first candidate and opened
the second.

The frame carries a fingerprint at both ends now: `build_frame_at` logs
`mpos: fpw n=… frame=… task=… sig=… handler=… restorer=… rip=… rsp=…` when it
lays a frame down, and `handle_rt_sigreturn` logs the same words as
`mpos: fpr n=… frame=… sp=… task=… restorer=… rip=… rsp=… eflags=…` when it reads
one back. Over 40 frames in an acceptance boot the two lines agree word for word
(same `frame`, same `restorer`, same `rip`, same `rsp` — e.g.
`fpw n=33 frame=0x3fa7cde8 … rip=0x7e1b325878ce rsp=0x3fa7d1a8` beside
`fpr n=33 frame=0x3fa7cde8 … rip=0x7e1b325878ce rsp=0x3fa7d1a8`), so the program
does not rewrite its frame between the write and the read: the `RIP = 0` /
kernel-`RSP` frame the crash applies was written that way. That leaves the
delivery's *interrupted context* as the candidate - and the round-trip pin
(`88e93d3`) already showed the layout itself is consistent, so the question is
now which caller hands `build_frame_at` a bad context, not what the layout is.

The other variant's victim says where it was: a bounded print in
`send_signal_info` for `SIGKILL` named `mpos: killvictim target=21
comm=tokio-rt-worker site=4 lastnr=59 sender=17`, i.e. the child rustup killed
was parked in **`block_until_uninterruptible`** (park-site 4) after **`execve`
(59)** - blocked on block-device I/O inside `execve`, uninterruptibly, for
longer than rustup's own patience (the SIGKILL then lands at a trap, which is
why the kill succeeded at all). A probe that measures that cost without rustup
(`build/scratch/exechang/e.c`: four concurrent `execv`s of the guest's 21 753 664
-byte static `rustup` per round, three rounds) shows each round completing but
taking **15.5 s, 16.6 s and 16.4 s** against sub-second `exec` of the same file
on the host. So the remaining gap is what `execve` costs on this disk - demand-
paged reads of the image, one park each - and a bigger toolchain binary under
rustup's parallel load crosses the timeout, which is how the proxy child comes
to be killed. That is the next thing to measure: the I/O per `exec` (reads,
their sizes, their parks), not the signal path.
**Correction (measured 2026-11-23, same day): the 11 s is not `execve`.**
The probe above times a child from `fork` to its own exit, so it measured the
*program's whole life*, not the kernel's exec. Timed separately in the kernel:
`mpos: execdone n=… ok=true ms=…` around `crate::sched::exec_replace` answers
**722, 795, 797, 801, 817, 859, 881 ms** for that 21 753 664-byte image, of
which `map_image` is `pages=4096 ms=507…629` (about 0.14 ms per mapped page,
and the same probe's 64 MiB anonymous touch and 64 KiB file read are 21 µs per
fault and ~35 MB/s). What the rest of the second is, is the program's own
startup - and rustup's startup is where the ten seconds are: in one boot
`/root/.cargo/bin/rustup --help` answers in **0 s**, `RUSTUP_TOOLCHAIN=none
/root/.cargo/bin/rustup --version` in **1 s**, while plain `rustup --version`
takes **12 s** and spawns a `rustc` child it later `SIGKILL`s, and
`/root/.cargo/bin/cargo --version` takes **19 s** and fails. The 12-19 s runs
are the ones that consult the (here incomplete: `lib/rustlib` present, `bin`
absent) default toolchain, and the process sits in
`poll(nfds=2, timeout=10000)` for its own ten-second timeout while its child is
still inside `execve`. So the cost that must not be laid at `execve`'s door is
the toolchain-resolution wait; the kernel's exec is under a second for the
whole image, and the size-scaling table above is age, not measurement. What
still stands from it is the shape of the failure: the proxy child is killed
because the parent waits with its own timeout, and the item that keeps the
acceptance red is the **broken resume** the next paragraph measures, not I/O.
**The `execve` cost measured against size, and against the host (2026-11-23).** A
probe (`build/scratch/exechang/e.c`) times `execv` of a binary and its own exit,
one child per round, three sizes in one boot: `/bin/true` (busybox, ~1 MB)
**32 ms / 21 ms**, `/bin/sh` (same busybox) **36 ms / 29 ms**, and the guest's
21 753 664-byte static `rustup` **11 623 ms / 11 777 ms**. The same `rustup`
binary extracted from the image and run on the host, three times, starts and
answers `--version` in **6 ms / 6 ms / 5 ms**. So the cost is the image's size,
not the program's work, and it is ~2 000x the host's for a file that is every
byte a mapped executable: the guest pays it in demand-paged faults on the
executable mapping, and the `killvictim` line above shows each of those parks is
`block_until_uninterruptible` on the disk. That is why a toolchain binary under
rustup's parallel load can sit in `execve` for longer than rustup waits and get
killed: the arithmetic is a per-page disk round-trip. The next instrument is the
I/O itself - how many requests `execve` makes, of what size, and where they
park - and the honest fix shape is read-ahead on an executable mapping rather
than one 4 KiB request per fault.

### 8.0.20 A ring-0 page fault was delivered as a userspace signal (2026-11-24, item 340)

Item 339's acceptance kept ending with `tokio-rt-worker[NNN]: segfault at 0 ip
0000000000000000 sp ffff8000… error 10`, and the error word is the whole story
once it is decoded: `0x10` is `P = 0, W = 0, **U = 0**, I/D = 1`. The `U` bit is
the ring the fault came from - **the kernel's** - so this was never a program
faulting at nothing; it was the kernel **jumping to address zero**, in ring 0.

**The defect that hid it.** `rust_page_fault` decided whether a fault belonged to
a program from the faulting *address* (`addr < 1 << 47`) and from
`rip < 1 << 47`, not from the ring in the trap frame. `trap_common` already
branches on `cs & 3` - the page-fault stub is the one path that did not - so a
ring-0 fetch at 0 walked into the user tail:

* it printed a user fault (`report_user_fault`, `PFDIAG`, `fault door sig=11
  rip=0x0 byte…`), queued `SIGSEGV` with `si_addr = 0`, and
* `deliver_at_trap` built a handler frame **from a kernel trap frame** and
  installed it, which is a `RIP` of 0 and a direct-map `RSP` written into a user
  context:

```
mpos: badinput sig=11 at_trap=true ip=0x0 sp=0xffff800078362cf0 \
      isp=0xffff800078362cf0 task=18
```

A program cannot see a kernel stack pointer, and here it was handed one - then
`rt_sigreturn` restored exactly those words (`wrote_rip=0x0 wrote_rsp=0xffff8000…
read_rip=0x0 read_rsp=0xffff8000…`), which is how item 339's "broken resume"
readings (and the `rt_sigreturn ret=-140735471342152`, a kernel address as the
restored `rax`) came about. Every one of those readings was a *consequence*: a
kernel bug, reported as a userspace `SIGSEGV`, two steps from its own cause.

**The fix.** The ring decides, and the address no longer does:

```rust
let from_user = cs & 3 == 3;
```

gates the whole signal tail (`report_user_fault`, the record, `fault_stop`,
`die_of_fatal_signal`, `deliver_at_trap`, `fault_repeats`). The address-based
`resolve_cow_fault` / `resolve_anon_fault` / `resolve_stack_growth` arms stay
where they are, deliberately: the kernel legally writes into a user buffer
through a syscall (`uname`, `getrandom`, `clock_gettime`) and those faults must
still resolve. A ring-0 fault at a *user* address now ends in the panic arm,
which is what the comment above that test always intended.

**The counterfactual, measured** (same image, same `rustup toolchain install`
boot, two kernels):

```
before   tokio-rt-worker[716]: segfault at 0 ip 0 sp ffff800078362cf0 error 10
         PFDIAG page=0x0 NOT MAPPED …   mpos: trap sig=11 task=18 handler=true
after    KERNEL PANIC: #PF at 0x0 (PageFaultErrorCode(INSTRUCTION_FETCH)) \
         rip 0x0 cs 0x8 rsp 0xffff800078889cf0
```

**The report that made it legible.** The kernel-`#PF` arm now prints more than
the address: the fault's register file, the depth of the stack it came from
(`gdt::kernel_stack_top()` reads `TSS.RSP0` back, and a ring-0 trap does not
switch stacks, so that is this task's top), and 64 raw stack words. That is what
showed the fault is a `ret` that popped a **zero**:

```
  kernel stack top 0xffff800078882000, rsp 0xffff800078881cf0, 784 bytes deep
  regs: rax 0xffff800078881db8 rbx 0xffff800078881f60 rcx 0x0 rdx 0xffff800078881db8 \
        rsi 0x1b rdi 0xffff800078881ce0 rbp 0x0
  stack from rsp … (task 18): rsp+0x00..0xc8 all 0x0, then the timer path's frames
```

**Measured, and excluded, on the way:** 784 bytes into a 32 KiB stack is not
overflow; a switch-resume contract (publish `base..top` per dispatch in
`set_kernel_stack`, check the incoming `Context`'s stack pointer and `ret` target
in `arch/…/context.rs`'s `switch`) did **not** fire, so no task was resumed with
a bad stack; and `report_frames` walks the kernel stack only for words that look
like kernel text, so its scans cannot tell a live frame from a stale one - the
raw 64-word window and the register file are what carried the reading.

**What is still open, named.** The kernel's jump to zero is *not* explained: a
`ret` popping a zero out of a 216-byte zeroed area, with the timer path
(`rust_timer → preempt_at → rseq::tick → with_table`) and the allocator in the
frame. The two instruments that would settle it are a frame-pointer diagnostic
build (the walk is otherwise guesswork) and an audit of `rseq::tick`'s
`read_user` in interrupt context - it resolves and can populate a user page from
a path that is documented not to allocate.

**Two more readings from the same run, one explained and one not.** The
acceptance's own `rm -rf` of the half-installed toolchain answered:

```
rm: can't remove '/root/.rustup/tmp/…/LICENSE-MIT': I/O error
rm: can't stat '/root/.rustup/tmp/…/bk/': Bad address
```

The `EIO` is **the honest answer to a damaged tree**, and it is worth writing
down because it names a real property of this filesystem: `ext4::unlink`
refuses a directory entry that names an inode whose link count is already zero
(`VfsError::Corrupt` -> `EIO`), and a *killed* install is exactly what produces
one - the entry is written, the inode header is not, and there is no journal to
put the two back together. The refusal is by design (the comment there records
why it must come before anything is touched: a `links -= 1` on a zero either
stops a debug build or wraps to 65535 and leaks the file's blocks). What this
run adds is the *frequency*: our own repeated interrupted installs leave trees
like this, and every later `rm -rf` then reports `I/O error` for files that are
there. A journal, or an install path that orders its writes, is the missing
piece; nothing in the kernel is answering wrongly here.

**Corrected 2026-11-24 (item 346, `docs/notes/03-filesystem.md` §3.33).**
Re-measured against Linux on the same state - a directory entry naming an inode
whose `i_links_count` is 0 - both `newfstatat` and `unlinkat` answer **`EUCLEAN`**
("Structure needs cleaning"), not `EIO`, and `ext4_iget` refuses the inode so
`stat` never describes it. The tree *is* damaged (that reading stands), but this
kernel's two answers were not Linux's: `stat` folded the tracked zero into the
"untracked" convention and reported `Links: 1`, and only `unlink` refused, with
`EIO`. Both are fixed and pinned in §3.33.

The `Bad address` (`EFAULT`) from `stat` is **not** explained. `cstr_limit` only
answers `EFAULT` for a path whose *page* is not mapped in the caller's space, and
the path `rm` builds is on its own stack; a `getdents64` that returned a length
or a name that made the caller build an address outside its mappings would look
like this, and so would a page-crossing read of a string whose terminator lands
past a mapping. It has no instrument yet - the entry is here so the next round
starts from the transcript rather than rediscovering it.

#### The second crash's register file, and the instrument it bought (2026-11-25)

`curl … | sh` (the rustup bootstrap) reproduced the same fault on a freshly
checked image, now with the full register file the report prints:

```
KERNEL PANIC: #PF at 0x0 (INSTRUCTION_FETCH) rip 0x0 cs 0x8 rsp 0xffff800071ff9cf0
  kernel stack top 0xffff800071ffa000, rsp 0xffff800071ff9cf0, 784 bytes deep
  rax 0xffff800071ff9db8 rbx 0xffff800071ff9f60 rcx 0x0 rdx 0xffff800071ff9db8
  rsi 0x1b rdi 0xffff800071ff9ce0 rbp 0x0
```

Three facts the earlier runs did not carry:

1. **`rsi` is `0x1b` = `ABI_REG_COUNT` (27)**, `rdx` and `rax` are the same
   stack address 0xc8 above `rsp`, and `rdi` is 0x10 below `rsp`. That is
   `capture_trap_regs`' argument shape - the 27-word register array is the
   object this fault is standing in.
2. **`rbp` is 0**, which is not a frame pointer: whatever the core was in, it no
   longer had one. A `ret` to zero and a `call`/`jmp` through a zeroed pointer
   are still the two candidates, and the panic's scanned "return addresses" do
   not separate them - they are any kernel-text-looking word in the window, and
   one of them (`0x1463ce`) is a saved pointer inside `KernelHeap::alloc`, not a
   frame on this path.
3. The low twelve bits of `rsp` (`0xcf0`) are **the same depth** the painted
   delivery frame was measured at, and this panic's zeroed run is again the
   `0xd0`-byte shape.

So the next question is no longer "which depth" but **"is it that buffer"**, and
it is now one comparison away: `deliver_at_trap` records
`(regs.as_ptr(), regs.len(), interrupted_sp)` on every ring-3 tick (before the
pending check, because the buffer exists whether a signal is pending or not),
and the ring-0 `#PF` report prints

```
  last trap delivery: regs [start, end), interrupted_sp …; fault rsp … is INSIDE/outside the register buffer
```

A fault `rsp` **inside** `[start, end)` makes the capture's own frame the
subject, and the next question is which write of those 27 words moved a return
address; **outside** excludes it and sends the search back to the trap stub's
`iretq` frame. Either answer is a reading, not a guess, and this is the
instrument the paint experiment asked for - a full-address discriminator rather
than a depth every frame on the timer path shares.

**The next crash answered `outside`, and the rest of its frame says why that is
the useful answer** (same day, task 14, `cargo downloading`):

```
last trap delivery: regs [0xffff800071919db8, 0xffff800071919e90),
                    interrupted_sp 0x7e36b25f6988;
                    fault rsp 0xffff800071919cf0 is outside the register buffer
  rax 0xffff800071919db8 rbx 0xffff800071919f60 rcx 0x0 rdx 0xffff800071919db8
  rsi 0x1b rdi 0xffff800071919ce0 rbp 0x0
```

The recorded delivery is a **user** tick (`interrupted_sp` in `0x7e36…`), and
its buffer sits 0xc8 **above** the fault's `rsp` - the faulting context is not
that frame. It is the timer stub's **own saved context**, and the tells are
that `[rsp]` is 0 while `cs` is 8: an `iretq` into ring 0 at `RIP = 0`, with
`rsp` the value the frame restored. The registers restored with it
(`rax`/`rdx` = the 27-word buffer's start, `rsi` = 27, `rdi` = frame, `rbp` = 0)
are the registers of a `capture_trap_regs` call - i.e. the tick interrupted the
kernel **inside a signal delivery**, and the frame it saved was no longer the
instruction it interrupted when the stub returned to it. So the zeroed word is
the **timer stub's `TrapRegs.rip`**, not a register-buffer local, and the
question is which of the two Rust calls moved it.

**The stub now answers that itself.** It keeps the interrupted RIP in `r15`
(callee-saved, and the program's own value is already in the saved block) and
compares it after each call:

```
mpos: timer frame rip changed in phase 1: was … now … (task …)
```

Phase `1` is `rust_timer` (the preempt/schedule path), phase `2` is
`rust_enter_user` (the debug-register reload). A matching frame followed by the
same `#PF at 0` would move the search to the stub's own `iretq` frame instead -
the two are now separable from one boot's wire. The gate boots both machines
with the comparison armed and printed nothing, so it does not fire on a healthy
timer path (1375 host tests, 356 x86_64 / 350 aarch64 programs, 47/46 kunit).

**It printed nothing on the next crash either, and that retires the iret
reading.** The panic's scanned words had shifted with the probe's own code
(`rust_timer`/`timer_stub` +0x30/+0x40), so the instrument was in the running
kernel; neither call changed the stub's saved RIP. The fault therefore is **not**
the stub's `iretq`: it is a **`ret` that popped a zero**, exactly the first
reading, because a `ret` leaves `rsp` one word *above* the slot it read and the
dump's `[rsp]` is the next word - zero, in all three crashes. `[rsp - 8]` is
the popped return address, and the report now prints it by name.

The other lesson is about the report itself: its "return addresses" are a scan,
not a chain. Two of them proved it - `0x8001f94ae` lands **inside** a `mov`
instruction, and `0x800336ac` is the return point of a `call *GOT[release]`
whose `rdi` must be the restore state (0/1) while the fault's `rdi` is a stack
pointer. They are stale words on a reused kernel stack.

**The walkable frames are the instrument now.** The x86_64 target builds with
`force-frame-pointers`, and the ring-0 `#PF` report prints

```
  ret slot [rsp-8] = …
  frame 0: rbp … ret …
  frame 1: rbp … ret …
```

walking `rbp` while it stays inside `[rsp, stack_top)` and strictly climbs. The
faulting context's `rbp` was 0 only because the build kept no frame pointer; the
next crash's chain names the function whose `ret` slot is zero, and a chain that
ends at a zero `rbp` before reaching a frame with a zero `ret` is the
stack-pointer shape rather than a clobbered slot.

The cost, measured by the gate that landed it: stage 1 **1375** / 0, x86_64
**356** / 0 with kunit **47**, aarch64 **350** / 0 with kunit **46**, exit 0.
The x86_64 arm's wall clock was **52.88 s** against the previous build's
**45.55 s** (+16.1%); the aarch64 arm, whose code did not change, read
**102.27 s** against **91.53 s** (+11.7%) in the same run, so the host was also
busier and only the x86_64 half of that gap is the flag's.

**The first frame-chain crash named the function and the word** (same day,
task 12):

```
  ret slot [0xffff800072051ce8] = 0x0
  frame 0: rbp 0xffff800072051f00 ret 0xffffffff80245076
  frame 1: rbp 0xffff800072051f50 ret 0xffffffff80244c02
  frame 2: rbp 0xffff800072051f60 ret 0x0
```

`0x80245076` is the instruction after `call *0xf8(%rax)` in `rust_timer` - the
service-table call to **`deliver_at_trap`** - and `0x80244c02` is after
`call rust_timer` in `timer_stub`. `frame 2` is the stub's register block, not a
frame: `[rbp + 8]` there is the saved `r14`, which is why its `ret` is zero.

Read against the frame itself: `rbp = …1f00` and `rsp = …1cf0` differ by
**0x218**, exactly `deliver_at_trap`'s prologue (`sub rsp, 0x1e8` plus five
saved registers) - i.e. the interrupted function had `rsp` at the **bottom of
its own frame** when it executed a `ret`, so the slot it popped
(`rsp - 8` = `…1ce8`) is one nothing ever wrote, and it read zero. The frame
pointer and the return address it names are intact: **it is the saved `rsp`
that is wrong, not the saved `rip`** - which is why the phase-1 probe (RIP only)
stayed silent.

So the timer stub now stashes `[rbp + 144]` (the CPU frame's `rsp`) in `rbx`, a
second callee-saved register, and compares it after both calls the same way:

```
mpos: timer frame rsp changed in phase N: was … now … (task …)
```

A phase line here says a scheduler/debug-door call rewrote the stack pointer the
interrupted function will resume with; two matching words with the same crash
would put the fault inside `deliver_at_trap`'s own code rather than in the frame
it was given.

**It printed nothing on the next crash, and the frame chain now reads as a
call target that is zero.** The chain was

```
  ret slot [0xffff800076831ce8] = 0
  frame 0: rbp 0xffff800076831f00 ret 0xffffffff802523e6
  frame 1: rbp 0xffff800076831f50 ret 0xffffffff80251f29
```

`0x80251f29` is after `call rust_timer` in `timer_stub`, so the chain is real up
to `rust_timer`; `0x802523e6` is **inside `rust_timer`'s own tail-call epilogue**
(`pop rbp; jmp *0xe0(%rax)`), which is why that frame's "ret" is not a return
address at all - a tail jump pushes nothing, and the walk cannot know. What it
does say is `rbp - rsp = 0x210`, again the interrupted function's **frame
bottom**, and `[rsp - 8] = 0`: the saved frame is intact (the rsp probe is
silent), so what is zero is the **address the code called or jumped through**.

The GOT is the one writable table in the image whose entries are function
addresses, and a static PIE routes every interposable call through it; a slot
written to zero turns a `call *slot` into exactly this fetch. The linker script
now names the section (`__got_start`/`__got_end`) and the ring-0 `#PF` report
scans it, printing

```
  got zero at 0x…
  got 0x… .. 0x…: N zero entries of M
```

so the next crash either names the corrupted slot by address or excludes the
table for good.

**The scan came back clean: `0 zero entries of 1226` - the GOT is not it.** The
same crash's registers name the code instead: `r13` is `sched::runtime::TABLE`
and `r12` is `TABLE_DEPTH`'s address, so the fault is inside
`with_table`'s critical section (the tail-called `preempt` ->
`preempt_now` -> `check_itimer` -> `with_table` chain), with `rbp - rsp = 0x210`
again and `frame 0`'s "ret" landing in `rust_timer`'s own tail-jump epilogue -
not a return address. A clean GOT therefore moves the question to the **other**
call-through-memory: a function slot in kernel data (the service table's vtable
lives in the writable image, not the read-only section), or a slot one of the
two data pointers names. The report now also prints

```
  r12 … -> …
  r13 … -> …
  table data … vtable …
  vtable entry 0x… = 0
```

for the words it holds and the entries the timer path calls, so the next crash
either names the zeroed slot or excludes that table too.

**The watchpoint run, and the one dynamic call left.** An in-kernel write
watchpoint on the four stack depths the reports put the zero at (DR0-DR3,
re-armed per task, filtered to a slot changing from non-zero to zero) showed the
watched words are **written by stack initialisation** - the hits were a
soft-float helper spilling to the bootstrap stack - so the zeroed return address
is an **unwritten** slot, not a scribble. The only dynamic call in the scheduler
is `Task::body: Option<Box<dyn FnOnce()>>`, invoked by `task_entry` as `body()`
right after its `with_table` - which is a `call_once` through **vtable + 0x18**
and explains the fault's `r12`/`r13` (`TABLE_DEPTH`'s address and `&TABLE`)
without any corrupted GOT or service vtable. `task_entry` now decomposes the fat
pointer before the call and prints

```
mpos: task body data 0x… vtable 0x… call_once 0x…
```

when the vtable is not a kernel-image address or the entry is zero - a call
through a data slot is exactly the fetch at 0 this report is about. A clean body
prints nothing; the gate boots both machines with the check in place.

The body check stayed silent on the next crash, so that fat pointer is fine too.
What remains is the shape itself: the interrupted function resumed with `rsp` at
the bottom of its own frame and popped an unwritten slot, which a `call` cannot
produce and a tail jump can. The one forwarding layer still visible in
`deliver_at_trap` was the arch `Gate` implementation of `capture_trap_regs`, so
it is `#[inline(always)]` now - the register copy is inlined into the delivery
and the disassembly has no call or jump to it, removing that return-address slot
from the frame the crash is in. That is a hardening of a shape, not a
demonstrated fix; the next run either stops crashing at that depth or keeps the
remaining lead (a call through a stack-loaded pointer) for a live debugger.

**Both tables are now excluded.** The next crash read `0 zero entries of 1226`,
no zero vtable entry, and dereferenced both data words as 0 - which is what a
`RefCell` borrow flag and a `TABLE_DEPTH` counter legitimately read as, not a
pointer. What is left is the word the report already labels: the **return
address a `call` pushed** is 0, and a `call` pushes a constant, so the slot was
written while the callee ran. `capture_trap_regs` now reads its own
return-address slot (`rbp + 8`) before and after its stores and prints

```
mpos: capture_trap_regs: ra slot 0x… changed 0x… -> 0x…
```

if it changed - the crash's shape caught in the frame that owns it rather than
at the fetch, which names the writer's frame instead of a later one.

That guard stayed silent on the next crash, so the capture's own return is not
the one written. The same check now brackets `deliver_at_trap`'s own steps -
`after capture`, `after take_deliverable_siginfo`, `before` and `after
build_frame_at` - and prints the step a change first appears at:

```
mpos: deliver_at_trap ra slot 0x… changed at <step>: 0x… -> 0x…
```

so the next crash names the phase of the delivery that wrote the caller's
return address, which is one level finer than a `ret` to zero can show.

Both guards stayed silent on the next crash - and its shape had moved one push
deeper (`rsp = top - 0x320`, 800 bytes, the delivery buffer at `rsp + 0x20`),
with its first walked frame landing in the panic's own `report_frames`, so the
walk had nothing to say. The registers still bracket `capture_trap_regs`' entry
after its `push rbp`, and **its return-address slot reads 0 there** - a `call`
pushes a constant, so that slot being zero at entry means the frame was reached
without a call (a tail jump), and its own `ret` then fetches at 0. The guard now
checks the doorway:

```
mpos: capture_trap_regs entered with a zero return address (slot 0x…)
```

printed before the fetch, so the next crash either confirms that shape or moves
the zero to after the entry.

### 8.0.21 The standard cgroup2 mount point was missing, and that ended `rustup`'s install (2026-11-24, item 341)

Item 339's acceptance had one failure left that was not "slow": a clean
`rustup toolchain install stable --profile minimal` ran for **2 404 s**, printed
`info: downloading N components` several times, gained `bin`, `etc`, `lib`,
`libexec`, `share` in the toolchain directory (a heartbeat every 30 s showed it
progressing, load 0.16–2.3), and then ended with the same line **three times**,
after which it never finished:

```
error: can't determine memory limit: sysinfo failure
error: can't determine memory limit: sysinfo failure
error: can't determine memory limit: sysinfo failure
```

`sysinfo failure` is the `sysinfo` crate's own `Display` for an I/O error behind
its memory query, so the question was *which read fails*. Instrumented with a
bounded print in `open`, `openat` and `newfstatat` for the paths that query could
name (`/proc/meminfo`, `/proc/self/cgroup`, `/sys/fs/cgroup/**`), one attempt
reads:

```
mpos: probe path /proc/self/cgroup -> 3                     (an fd)
mpos: probe path /sys/fs/cgroup/cgroup.controllers -> 0     (a stat)
```

three times, and **`/proc/meminfo` is never opened at all**. So the crate reads
its cgroup line (`0::/` — this machine's honest answer), decides cgroup v2, and
then *requires* `cgroup.controllers` at the standard path; the absence is the
error, and it never reaches the meminfo fallback.

**The defect on this side: sysfs had no `/sys/fs` at all.** The kernel's cgroup2
filesystem (`src/vfs/cgroupfs.rs`) exists, is honest (no `cpu`, no `memory`, no
`pids`, so `cgroup.controllers` is zero bytes) and is tested — but neither
`/sys/fs` nor `/sys/fs/cgroup` existed as a directory on either image, so the
standard mount point that every program looks for could not even be created, and
nothing had ever mounted the tree there. `docs/uapi/`'s own row said so plainly
("present as a mount, not as `/sys`'s child").

**The fix, three pieces of one intent.** sysfs gains `/sys/fs` and
`/sys/fs/cgroup` as directories — Linux's shape, where the directory exists
whether or not anything is mounted on it, which is what makes it usable *as* a
mount point; the initramfs's `init` mounts the cgroup2 view on the real root's
`/sys/fs/cgroup`; and `t-cgroupfs` pins both halves, at the standard path, as two
separate claims (the directory, then the zero-byte `cgroup.controllers` with the
view mounted there).

**Measured in the guest** (the same image, the file set the crate asked for):

```
--- /sys/fs:
drwxr-xr-x    2 root     root             0 Jan  1  1970 cgroup
--- controllers bytes:
0
--- procs:
1
587
789
--- self cgroup:
0::/
```

**What is not yet measured.** Whether `sysinfo` then *falls back* to
`/proc/meminfo` and lets the install continue: the run that would have shown it
hit the jump-to-zero (item 340) first, and that is the next acceptance attempt's
question. And a reader that wants a memory *limit* still finds none — `memory.max`
does not exist here, which is this machine's honest answer (it enforces no
cgroup memory limit), so a program has to fall back rather than be told a number
nobody counts.

**The jump to zero reproduced under the ring fix**, and its report (from item
340) is what makes the register file readable: `rip 0x0 cs 0x8`, 784 bytes into a
32 KiB stack, 216 zero bytes above `rsp`, and `r12 = TABLE`,
`r15 = TABLE_DEPTH`, `r13 = _critical_section_1_0_acquire` — i.e. the fault is
inside `with_table` → `critical_section::with`, reached from the timer path. The
scan's text words put `rust_timer`, `Scheduler::wake`, `check_itimer` and
`KernelHeap::alloc` on the stack, but a scan cannot tell a live frame from a
stale word, so the chain above `rsp` is a hint and not a reading. The next
instruments are the ones item 340 names: a frame-pointer build (whose `rbp` chain
would be a real walk) and toggling the timer door's delivery as a bisection,
since the register file puts the fault in that path.

#### Item 340's frame-pointer reading (measured 2026-11-24, same day)

The jump to zero reproduced four times, most recently **before the install even
started** (no heartbeat yet: it died inside `rustup`'s first minutes). A
diagnostic build with `-C force-frame-pointers=yes` turns the `rbp` walk into a
real chain — the earlier builds had `rbp = 0`, which made the walk impossible —
and it is short:

```
KERNEL PANIC: #PF at 0x0 (PageFaultErrorCode(INSTRUCTION_FETCH)) rip 0x0 cs 0x8
  kernel stack top 0xffff800078a8a000, rsp 0xffff800078a89cf0, 784 bytes deep
  regs: rax 0xffff800078a89d58 rbx 0xffff800078a89f60 rcx 0x0 rdx 0xffff800078a89d58 \
        rsi 0x1b rdi 0xffff800078a89c80 rbp 0xffff800078a89f00 \
        r12 0xffffffff802e6490 r13 0xffffffff80243f30 r14 0xffff800078a89d58 \
        r15 0xffffffff80520ad0
  rbp 0xffff800078a89f00 -> ret 0xffffffff802443c6 next 0xffff800078a89f50
  rbp 0xffff800078a89f50 -> ret 0xffffffff80243f8e next 0xffff800078a89f60
  rbp 0xffff800078a89f60 -> ret 0x0000000000000000 next 0x0000000000000000
```

Resolved against that build: `0xffffffff802443c6` is `rust_timer + 0xd6`, the
instruction right after `call *0xf8(%rax)` — the seam's **`preempt_at`** — and
`0xffffffff80243f8e` is `timer_stub + 0x3e`. So the faulting frame is called
from `rust_timer`'s `preempt_at` call, i.e. it is **`preempt_at`'s own inlined
body** (with LTO this body carries `rseq::tick`, `preempt_now`, `check_itimer` and
`with_table` inlined into it), and the registers say exactly where inside it:
`r12 = TABLE`, `r15 = TABLE_DEPTH`, `r13 = _critical_section_1_0_acquire` — the
code is at or immediately after `critical_section::with`'s indirect `acquire`
call, i.e. inside `with_table`.

Two things the earlier readings got wrong and this one fixes:

* the scan's `KernelHeap::alloc`, `RawVec::finish_grow` and `check_itimer` words
  are **stale** frame remnants, not live callers: `Table::check_itimers` allocates
  nothing (read, not inferred), so nothing in the timer's own path can be inside a
  `Vec` growth;
* `rbp = 0` was not "a build without frame pointers" — it was this build's `rbp`
  slot being zero because the faulting code has no caller frame of its own beyond
  `preempt_at`'s, which the chain now prints.

What a `ret` popping zero means here, given the frame: the return address the
`call *%r13` pushed is the one that came back as zero, so the slot was overwritten
between the call and the return — and a `call` cannot push zero. The zeroed words
the report dumps (`rsp+0x00..0x68` are all zero, then plausible data) are the only
place such a write can have landed, and the timer path holds two objects of that
size: `deliver_at_trap`'s `[u64; 27]` (216 bytes) and `build_frame_at`'s
`[u8; SIGNAL_FRAME_BYTES]`. The next instrument is therefore a guard on that
window rather than a wider scan: paint the unused kernel stack below `rsp` with a
non-zero pattern at every timer entry and, at the fault, report how many bytes of
the pattern were overwritten with zeros — which names the writer's length, and
with it the object.

#### The acceptance, met (measured 2026-11-24, same day)

The long run after §8.0.21 — 2 301 s of `rustup toolchain install stable
--profile minimal`, with the resume contract of item 340 armed as a passenger —
ends with a **complete toolchain inside the guest**:

```
inst_rc=143 secs=2301          (our own timeout; the command had not returned)
sysinfo_failures=3
rustc_rc=0 secs=4              ← the toolchain answers, and quickly
```

and the booted image's own directory, read back with `debugfs` afterwards, is
`lib bin etc share libexec` with `bin/{cargo, rustc, rustdoc, rust-gdb, rust-lldb,
rust-gdbgui}`. So the original report — `rustup toolchain install` inside this
kernel failing at `tls handshake eof` — is closed end to end: the connection
works, the components download and unpack, the toolchain is installed, and
`rustc --version` answers in **4 s** (down from 11–12 s on the broken
half-installed tree, where the proxy's resolution scanned a state that had been
killed mid-write).

Two things stay named rather than fixed:

* `sysinfo failure` still appears **three times** per install even with
  `/sys/fs/cgroup/cgroup.controllers` present, so the crate's memory query wants
  one more thing than that file — `memory.max`/`memory.current`, which this
  machine honestly does not have (it enforces no cgroup memory limit). It is a
  warning in practice: the install completes anyway.
* the install *command* does not return within 2 300 s — it keeps verifying and
  re-fetching — so "installs in one pass with a clean exit" is still a
  throughput question (§10), not a correctness one: the guest's syscall cost is
  10–40× a host's (`stat` 20–43 µs, `readdir` 13 µs/entry) and this QEMU is TCG.

**The resume contract of item 340 was armed through two runs (~50 minutes of
install work, thousands of switches) and never fired** — and neither did the jump
to zero, in either run, while the four earlier attempts without it all crashed.
That is suggestive and not a measurement: a guard that only halts cannot prevent
a fault, so the honest reading is that the event is flaky and layout-dependent.
It is left out of the tree rather than shipped unexercised, and item 340 keeps
the next instruments (a painted stack window; the frame-pointer build already
narrowed the site to `preempt_at`'s inlined body at `critical_section::with`).

#### The `rm -rf` pair, measured in the guest (2026-11-24, same day)

The two lines the report carried were re-run as a probe
(`build/scratch/rmerr/{r,s}.c`) on the image's own copy of that tree, and one of
them is now explained - differently from the first reading:

```
lstat(…_dir/bk)            = 0   mode=40755 nlink=2 size=4096
lstat(…_dir/bk/)           = 0   mode=40755 nlink=2 size=4096      ← the EFAULT does not reproduce
lstat(…/clippy/LICENSE-MIT)= 0   mode=100644 nlink=1 size=1081     ← the file is healthy
unlink(…/clippy/LICENSE-MIT) = -1 errno=5 (I/O error)              ← reproduced
unlinkat(that dir's fd, LICENSE-MIT) = -1 errno=5 (I/O error)      ← reproduced through a dirfd too
openat(same fd, probe-tmp, O_CREAT) = 4; unlinkat(same fd, probe-tmp) = 0
```

So the earlier "a directory entry naming a zero-link inode" reading was **wrong
for this file**: the inode is healthy (`nlink = 1`, a plausible size) and the
*directory* is healthy too - a fresh file created and unlinked in it answers `0`.
What `unlink` refuses is something about **that file's own blocks**: the path
after `data.links` reaches zero writes the inode header and then frees the block
range (`free_blocks_of` -> `free_inode`), and that is where an `EIO` can come from
(`VfsError::Corrupt`). Linux's ext4 answers `EIO` for an inconsistent block
bitmap as well, so this is plausibly the *honest* answer to a tree a killed
install left half-written - which puts the real defect where §8.0.20 already named
it (no journal, no write ordering), not in the refusal.

The `Bad address` did **not** reproduce in any of the shapes tried - absolute
path, `fstatat` through the parent's dirfd, with and without the trailing slash -
so the leading hypothesis is now about *ordering inside one `rm -rf`*: the run
first fails a `remove` in a directory (the `EIO` above), and busybox keeps
iterating that directory with `readdir` while unlinking; if our `dir_remove`
modified the block before the later step failed, a subsequent record can be framed
from changed bytes, the caller builds a path out of a malformed name, and the
`stat` of that path is where `EFAULT` comes from. That is a hypothesis with a
cheap test: after a failed `unlink` in a directory, `readdir` it again and check
every record's `d_reclen`/name against what was there before (`build/scratch/rmerr`
is the harness). It is not assumed here.

**That hypothesis is now measured and excluded** (`build/scratch/rmerr/d.c`: raw
`getdents64` before and after the refused `unlink`, hashed byte for byte):

```
before bytes=80 hash=0x97d83674a8c6b845
  .  ..  LICENSE-MIT        (reclen 24/24/32, our synthetic d_ino 1/2/3)
unlink = -1 errno=5 (I/O error)
after  bytes=80 hash=0x97d83674a8c6b845     ← the same bytes, to the bit
lstat(file) after = 0 nlink=1               ← the file is untouched too
```

So `ext4::unlink`'s refusal is **clean**: it returns `EIO` before touching a
single byte, which is the promise its own comment makes, and a later `readdir`
therefore cannot be framing a record the refusal changed. The `Bad address`
comes from somewhere else, and the leading candidate is now the caller's own
shape - the report's path was *relative* (`.rustup/tmp/…/bk/`) from `~`, which is
the one shape not yet tried (every probe used an absolute path or a dirfd) - or
the exact sequence busybox's `rm -rf` runs (it keeps iterating and recursing after
a failed `remove`).

The instrument that would settle it without guessing is the in-guest tracer this
session already has: `gtrace` records every call with its arguments **and the path
string**, so `gtrace /bin/busybox rm -rf <a copy of that tree>` shows the failing
`fstatat`'s own `path` pointer and contents, which distinguishes "a malformed name
the caller built" from "a path shape this kernel mishandles". It is not run here -
one boot of a traced `rm` is the whole cost - and the refusal itself stays as
measured above: honest, and the damage it reports belongs to item 342's missing
write ordering.

**And the traced run does not reproduce either error** (`gtrace /bin/busybox rm
-rf /root/.rustup/tmp` on a fresh copy of the same image, `calls=3890`):

```
=== RM4 START ===  GT CHILD=822  calls=3890  === GT END ===  rm_rc=0
```

`rm -rf` returned **0** and the whole `tmp` tree is gone. So both lines the report
carried are **state-dependent**, not reproducible properties of this kernel and
image: the same file that answered `EIO` to `unlink` in one boot was removed
cleanly in another, and the `Bad address` did not appear at all. That is
consistent with the reading the measurements above support - both were about a
tree left half-written by an install that was killed mid-flight (block bookkeeping
that one boot's cache happened to satisfy and another's did not), which is item
342's missing write ordering, and not a defect in the refusal paths: the refusal
was measured clean (no byte of the directory changed, the file untouched), and
`lstat`/`fstatat` answered correctly in every shape tried.

So item 343 closes as: **one wrong reading retracted** (zero-link inode), **one
hypothesis excluded by measurement** (a damaged record), and **both symptoms
attributed to state the kernel's own killed writes left behind** - with the
remedy in item 342 (metadata write-back and ordering) rather than in `unlink`,
`stat` or `rm`.

**The painted window has been run**, and its two numbers are both readings
(`build/imgcmd/paint.img`: `rust_timer` paints `sp-0x40..sp-0x600` with `0x5a` at
every entry; the kernel-`#PF` report counts the zeros at the fault and looks for the
first surviving pattern):

```
KERNEL PANIC: #PF at 0x0 (INSTRUCTION_FETCH) rip 0x0 cs 0x8 rsp 0xffff800078a81cf0
  paint: zeros at rsp for 0xd0 bytes, first pattern at +0xffffffffffffffff
```

1. **208 bytes at `rsp` were painted and then zeroed** - the fault `rsp` sits
   inside the painted window (entry `sp` is 0x270 above it), and `0x5a` does not
   survive there, so something *wrote* those zeros after the paint. 0xd0 is one
   word short of 0xd8 = **216 = `[u64; 27]`**, this kernel's `ABI_REG_COUNT` - the
   size of `deliver_at_trap`'s `[0u64; 27]`, which is the one object of that size on
   the timer path (`build_frame_at`'s frame buffer is ~944).
2. **No pattern survives anywhere above `rsp`** (the search is 0x1f00 wide), so the
   painted window was entirely consumed by the frames the handler built between the
   paint and the fault - which means this shape of the instrument cannot locate the
   *lower* boundary of the zeroed run: everything below it is used stack, not
   pattern.

So the next version has to paint **deeper than the deepest frame the handler
reaches** (`sp-0x1000`, not `sp-0x600`) and, more importantly, record *which* pass
laid the pattern (a counter in the paint and in the report): the 208 zeros may be a
`deliver_at_trap` buffer that a *previous* invocation of this same handler zeroed and
never filled - its frame is above the fault's `rsp` - in which case they are
innocent and the `ret` to zero is a separate event. That distinction is one boot
away with the counter, and it is the next step rather than a conclusion.

**The delivery frame measured, and it moves the fault inside it.** Printing
`deliver_at_trap`'s register buffer against the stack (`sp`, `regs`, `end`; 60
lines, then reverted) gives, on every delivery:

```
mpos: dregs sp=0xffff800075969cf0 regs=0xffff800075969e00 end=0xffff800075969ed8
```

so the 216-byte `[0u64; ABI_REG_COUNT]` sits at **`sp + 0x110`** and ends at
`sp + 0x1d8`. Read against the two earlier readings, that is three facts:

1. The `#PF at 0x0` came with `rsp 0xffff800078a81cf0` - **the low twelve bits
   equal this `sp`'s (`0xcf0`)**, i.e. the fault happened at exactly a delivery's
   own frame depth (a different task, so a different stack base, same depth).
2. The painted window measured **208 zero bytes from that `rsp` upward**, which is
   `0xd0` - ending **0x40 short of `regs`' start**. So the zeros are *not* the
   register buffer; they are a local area immediately **below** it in the same
   frame.
3. `capture_trap_regs` is the only thing that fills the buffer, and the fault's
   `ret`/fetch to zero happens at this depth.

So the picture the measurements support is: the chain is inside `preempt_at` with
`deliver_at_trap` inlined, the frame's bottom 0xd0 bytes are zeroed, the register
buffer sits 0x40 above them, and the code at the bottom returns into that zeroed
area. That is a **stack-pointer** shape (something restored `sp` too high or too
low), not a stray write - and the discriminator is one comparison that this run
could not make because it did not fault: whether the faulting `rsp` lies in
`[regs - 0x110, regs)` (the frame's unused local area - then the defect is in how
`preempt_at`'s inlined body restores `sp`, and `asm!` plus `#[inline(always)]` is
where to look) or in `[regs, end)` (then it is the buffer and
`capture_trap_regs`' failure path). That comparison, with the full address rather
than the depth, is the next boot's single question.

### 8.0.22 `/proc/meminfo` was three keys, and its consumer requires eight (2026-11-24, item 344)

§8.0.21 fixed the cgroup read that ended `rustup`'s install, and left one
question open: whether the memory-limit query then *falls back* to
`/proc/meminfo`. Reading the crates that query is made of answers what the
fallback would meet. `rustup` 1.29.1's `diskio::unpack_ram` sizes its two-chunk
budget from `effective_limits::memory_limit()` (`src/diskio/mod.rs:487`);
`effective-limits` 0.5.5 calls `sys_info::mem_info()` (`src/lib.rs:170`) and wraps
its error as `SysInfo`, whose `Display` is the literal **`sysinfo failure`**
(`src/lib.rs:20-21`); and `sys-info` 0.9.0's `mem_info()` (`lib.rs:693-717`)
opens `/proc/meminfo`, parses it into a map by key, and then requires:

```
MemTotal, MemFree, Buffers, Cached,
MemAvailable  (or SReclaimable + Shmem),
SwapTotal, SwapFree
```

A missing key is `Error::Unknown`. This kernel printed three lines -
`MemTotal`, `MemFree`, `MemAvailable` - so the parse failed at `Buffers`, and
every read before it had succeeded: not an I/O error, a *shape* error, which is
why the failure read as "sysinfo" in general and not as a missing file.

**The fix is the served shape, not a number.** `meminfo_text` writes the eight
keys in Linux's order and columns. The keys that name memory this machine does
not have read zero rather than a plausible figure: `Buffers`, `SwapTotal`,
`SwapFree`, `SwapCached` (no block-device buffer cache, no swap) and `Cached`
(ext4's block cache is bounded, driver-owned and not reclaimable, so counting it
would make `free` subtract memory the machine cannot give back). `MemAvailable`
is `MemFree` for the same reason - there is no reclaimable cache to add. The
counters no one here keeps (`Active`, `Inactive`, `Slab`, `PageTables`, ...) are
**omitted** rather than printed as zero, which is Linux's own answer for a
feature out of the build.

**Measured on the host** (the same program, `MPOS_ON_HOST=1`), against a real
Linux `/proc/meminfo`:

```
ok:  every key the memory query requires is there once (missing [], duplicated [])
ok:  and the available figure is a key, not something a reader derives
ok:  the required keys are in Linux's order (8 of 8)
ok:  MemTotal is a page-granular figure (32117472 kB, 8029368 pages)
ok:  MemFree is within the total (1968032 <= 32117472)
ok:  MemAvailable is between free and total (1968032 <= 25044104 <= 32117472)
PASS
```

The host run also corrected the pin's first draft: real Linux omits the unit on
the bare counters (`HugePages_Total: 0`), so a reader that insists on
`<key> <value> kB` on every line cannot parse the host's own file. The unit
claim is therefore guest-only - this machine writes `kB` on all eight lines -
while the key, order and relation claims run on both.

**Measured in both guests, through a real open and read** (`cargo xtask test`,
2026-11-24; the same claims on both machines, the figures differ):

```
x86_64   MemTotal 1520928 kB   MemFree 1188880 kB   MemAvailable 1188880 kB
aarch64  MemTotal 2016232 kB   MemFree 1964036 kB   MemAvailable 1964036 kB
both:  every key there once (8 of 8), in order, all `kB`, and
       Buffers/Cached/SwapCached/SwapTotal/SwapFree = 0
```

The gate run that measured them: stage 1 **1372 host tests, 0 failed**; x86_64
`pass=355 fail=0`, `mpos-kunit 47 passed, 0 failed`; aarch64 `pass=349 fail=0`,
`mpos-kunit 46 passed, 0 failed`; exit **0**. `t-meminfo` appears in both
sweeps' logs as `=== RUN t-meminfo` / `=== PASS t-meminfo`.

**Pinned twice**, as the split requires: a host unit test
(`meminfo_carries_the_keys_linux_consumers_require`) on the text itself, and
`t-meminfo` on the machine, ungrouped so both sweeps run it. The counterfactual
is the file this kernel printed before: the unit test's key list fails at
`Buffers`, and `t-meminfo` reports the same missing key through a real open and
read of `/proc/meminfo`.

**What is not measured.** Whether the query now gets all the way through:
§8.0.21's remaining `sysinfo failure` is a *different* reader asking for
`memory.max`, which this machine honestly does not have, so a successful
meminfo parse has not been observed end to end. What is measured is the file's
shape, against the source of the parser that reads it.
