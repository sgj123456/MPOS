# §8 Phase 8: Security Hardening (Low Priority)

Part of the split `docs/notes/` evidence library — routing for every `§N.M` pointer is in
[index.md](index.md). Section numbers are unchanged from the original `NOTES.md`.

## Phase 8: Security Hardening (Low Priority)

### 8.0 A userspace process could panic the kernel — **fixed: a file is not one buffer**

`dd if=/dev/zero of=/tmp/x bs=1M count=700` used to end in a kernel panic and
QEMU exit `35`. The cause is now read off the machine's own report rather than
inferred, and it was neither of the two things first written here:

    KERNEL PANIC: memory allocation of 134217728 bytes failed
      last 8 syscalls: nr 1 (write) ...

Not ramfs being unbounded, and not the ext4 block cache (fixed at 512 preallocated
slots). It was a **ramfs file's own storage**: one `Vec<u8>`, so growing a file
means a `realloc` for one *contiguous* run - doubling to 128 MiB - which is not a
shortage of memory but an order the buddy allocator never serves. The machine died
with bytes still in hand.

**Fixed** by the shape Linux uses: `Chunked`, a file as a list of 64 KiB chunks,
so growth allocates 64 KiB at a time however large the file gets
(`vfs/ramfs.rs`, `a_file_is_chunks_and_not_one_contiguous_run`). The invariant the
first version got wrong is worth stating because nothing else on the page says it:
**every chunk but the last is whole**, because a chunk that stops being last has
bytes after it now - a 5-byte interior chunk makes `len()` lie about everything
that follows, which three existing file tests caught at once.

Also landed, as the tmpfs behaviour this kernel genuinely lacked: a per-mount byte
budget, charged *before* allocating and answered with `ENOSPC`
(`Usage`, `a_full_mount_answers_enospc_instead_of_growing`), with room returned on
truncate-down and on the last reference dropping rather than on `unlink` - a
deleted-but-open file still occupies its bytes. The budget guard checks what the
machine could actually hand over: free frames **plus the heap's own cached
bytes**, since the heap keeps what it has taken and `free` never rises again.

`t-fill-ramfs` covers the end-to-end property (refused, not dead) and one
non-obvious trap it found: `ftruncate(0)` leaves the descriptor's offset where it
was, so the next write asks for a hundreds-of-megabytes hole and is refused
*correctly* - a test that forgets to `lseek` back measures the kernel's manners,
not its memory.

**Still open, and it is the rest of the original item**: the global allocator's
failure path is still `panic!`, so any *other* unbounded user-driven growth - a
`Vec` in another filesystem path, the page tables a process that touches enough of
what it mapped will need - still ends the machine. Anonymous demand paging
(§5.1/§5.2) took the cheapest half of that away: mapping too much is now a
statement about addresses rather than a claim on memory, so the
map-a-tebibyte-and-never-touch-it shape this item was written around costs one
VMA and nothing else. What remains is the work the old plan named: make
user-facing allocation fallible end to end (`ENOMEM` out of the syscall, not a
panic) and give a process that runs the memory out something to lose besides the
kernel.

#### 8.0.1 A fault that cannot get a frame answers like Linux's OOM killer — **DONE (2026-10-30)**

The section above was the *shape* of the failure (a file is not one buffer, a
mount's budget answers `ENOSPC`). This is the fault path's own answer, and it was
a **wrong shape rather than a missing one**: `populate_in` asked the frame
allocator for the page a process had just faulted on, and when there was none it
`return false`d - which every caller reads as "this address is not yours" and
turns into `SIGSEGV`. A machine with no memory therefore looked exactly like a
program with a wild pointer, and the same `return false` was what made the
earlier note's "the page tables a process that touches enough of what it mapped
will need" the next panic.

Linux was measured before any of it was written, and the instrument is part of
the finding because the obvious one lies on this host:

    systemd-run --user --scope -q -p MemoryMax=64M -p MemorySwapMax=0 <command>

(The two fixtures are `.workbuddy/probe_oom.c` - a child that touches a growing
anonymous mapping - and `.workbuddy/probe_oom_tmpfs.c` - the same for a
`/dev/shm` write and a `MAP_SHARED` touch -, both `gcc -O1 -static`.)

A cgroup whose `memory.max` is set but whose swap is not capped is not a memory
limit at all here: this host carries 4095 MB of swap, and with `MemoryMax=64M`
alone a child touched 512 MB and survived. With `MemorySwapMax=0` as well, Linux
7.2.11 answers:

    $ systemd-run --user --scope -q -p MemoryMax=64M -p MemorySwapMax=0 build/scratch/oom/oom
    parent: child killed by signal 9 (Killed)
    parent-after: touched 4 MB
    $ systemd-run --user --scope -q -p MemoryMax=64M -p MemorySwapMax=0 build/scratch/oom/shm
    writer: 48 MB
    writer: 56 MB
    parent: child killed by 9 (Killed)

So the answers are one rule with two mechanisms, and only the second was
missing here: a **memory** that has run out ends the process that asked
(`WIFSIGNALED`/`WTERMSIG == 9`, the parent and every sibling carrying on and
mapping 4 MB afterwards), while a **mount's size** running out is `ENOSPC` -
which this kernel's `Usage` budget already answered. The tmpfs probes show the
memory limit arriving as the killer rather than as a refusal, in the writer and
in a `MAP_SHARED` touch alike (`build/scratch/oom/map.out`: `mapper: 56 MB`, then
`parent: child killed by 9`), which is why the fault path is where this landed
rather than the filesystem's write path.

**The seam that makes the distinction expressible.** `resolve_anon_fault` used
to answer `bool`, and a `bool` cannot say whose fault an out-of-memory is. It now
answers `hal::kernel::FaultAnswer`:

- `Resolved` - the page is there; the instruction retries.
- `Refused` - not this process's to touch (no VMA, no permission, a
  frame-backed page its object will not hand over): the `SIGSEGV`/`EFAULT` every
  caller already had.
- `OutOfMemory` - the address *is* the process's and the machine has no frame
  for it. The fault handlers then call `hal::kernel::out_of_memory`:
  `sched::out_of_memory` prints one line and ends the **whole thread group**
  with `exit(-(SIGKILL as isize))`, the group rule `end_group_siblings` already
  carried for a fatal signal (`docs/notes/` §6.37) - a parked thread that never
  runs the syscall-exit gate is exactly the state that argument was measured
  against. The line is printed *before* the death, because after it there is no
  process to print from.

**The reserve, and why the answer needs one.** The frames this kernel refuses to
a process are the frames the death path itself spends: the console gathers its
line into a `Vec`, the kernel heap grows a slab, and the group's owned-frame
list - one `usize` per frame, ~500k of them for a 2 GiB machine - doubles to
2 MiB (512 frames) on its last growth. Refusing at zero free frames would be a
machine that panics inside its own out-of-memory answer. So
`pframe::USER_FRAME_RESERVE = 1024` frames (4 MiB) are what
`mm::alloc_user_frame` will not hand to demand paging; `Pmm::alloc_for_user`
tests and allocates under the one critical section, so the refusal is a fact
about the machine rather than a guess acted on later. The kernel's own
allocations still draw on the reserve, which is what lets the map that carried
the fault succeed after the data frame was granted.

**Named residuals, so the next reader does not think this closed R.8.** (1) The
page tables a fault's `try_map` needs come out of the same reserve, not from an
error path: a table frame taken by *another* path inside that one-fault window
would surface as `Refused` again. (2) aarch64's `Tables::frame` still `expect`s
for the **kernel's own** plan (`arch/src/arch/aarch64/paging.rs`), which is not a
process's fault. (3) The kernel heap's `Vec` growth still reaches
`handle_alloc_error` and panics: this item ends *demand paging's* half of
`ENOMEM`, not the allocator's. R.8 now says exactly that.

**The pin** is `user/tests/src/bin/t-oom-kill.rs`: two re-executed fixtures touch
a 1900 MiB anonymous mapping - one on its own thread, one on a *thread of* a
process whose leader sleeps 22 s - and the parent claims `WIFSIGNALED`/
`WTERMSIG == SIGKILL` for both, then maps and touches 16 MiB to show the frames
came back. The group case is a claim and not a detail because a kernel that ended
only the touching thread would let the leader finish its sleep and exit 0, which
the parent reads as an ordinary exit; neither claim runs on a host, where the
fixture would either fit or meet a real OOM killer that has nothing to do with
this kernel.

### 8.1 ASLR — **DONE** (four landmarks; `ET_EXEC`'s own address deliberately not one of them)

Measured on Linux before writing any of it, over 64 runs of the same program
each time: a position-independent binary's code base, its heap anchor and its
`mmap` page all move by amounts of the order of a tebibyte, and a process's
stack top moves too. The same program linked `-no-pie` kept its code address at
`0x401156` in every single run while its stack and its `mmap` page went on
moving. That last row is the shape of this feature: **a fixed-address image must
not be moved**, because the absolute addresses its own instructions carry were
chosen at link time, and "randomising" it produces a program that cannot start
rather than one that is hard to attack.

What is drawn per `exec`, in `Layout` (`src/sched/runtime.rs`):

| Landmark | Range | Notes |
|---|---|---|
| `ET_DYN` image load bias | a tebibyte's worth, page-aligned | `map_image` places every segment at `bias + vaddr`, and `AT_PHDR`/`AT_ENTRY`/`brk` are the *placed* addresses |
| The interpreter's base | the same, stacked below `mmap` | This is `libc` on this userland - a fixed base here is a supply of return addresses identical in every process |
| Stack top | 8 MiB | Linux bounds this by memory and rlimit, so the number is not portable; 8 MiB is what keeps the whole region clear of the image below |
| The `mmap` region's start | a tebibyte's worth | `mmap_cursor` starts here and grows down as before |

The regions are **stacked rather than drawn independently** - `mmap`'s start,
then the interpreter below it, then the image below that, with a fresh draw
between each pair - so no draw can land one region on top of another, and the
top of a placed image is always below `MMAP_BASE`, which is what keeps a bias
from walking a program's pages up into the kernel half. `fork` draws nothing: a
child that inherited its parent's pages at addresses of its own had would not
have inherited its parent's pages.

Relocation had to be settled to get here, and the answer is Linux's: **the
kernel relocates only an image that has no interpreter.** A dynamic one is
relocated by that interpreter, which finds the program's load address from
`AT_PHDR` - so a kernel that also applied the table would add the load bias to
every pointer twice. That pass used to run for both kinds, which was invisible
only while the bias was always zero, because writing `addend` twice and writing
`addend + 0` twice land in the same place.

`t-aslr` pins the parts a running program can see: it forks, `execve`s *itself*
in a reporting mode, and compares what two fresh runs say about themselves - the
stack and the `mmap` page differ, the code address and the heap anchor do not.
Self-exec is why it can do that without a shell, a fixture, or a runner that
passes arguments it does not pass to anything else. What it cannot cover is the
load bias, because every program in that initramfs is `ET_EXEC` and none of them
has an address the kernel is allowed to choose; that half is covered by the
desktop image, where every binary is a dynamic `ET_DYN` and a bias applied to
the mappings but not to `AT_PHDR` means the machine never reaches a login
prompt.

**Not done, and each one is a decision rather than an oversight**: no `vdso`
(there is none to move); the stack's range is our bound, not Linux's
memory-sized one; and the draws are 28 bits of page granularity where Linux
gives an `ET_DYN` base rather more. Adding `listen`/`accept`-shaped inbound TCP
(§3.3) and a `MAP_FIXED`-free `mmap` hole review would both want this layout
re-examined, which is worth knowing before either is attempted.

### 8.2 seccomp

| Syscall | Nr | Description | Status |
|---------|-----|-------------|--------|
| `seccomp` | 317 | Secure computing mode | Done (STRICT) |
| `prctl(PR_SET_SECCOMP/PR_GET_SECCOMP)` | 157 | Legacy latch spelling | Done (STRICT) |

- `SECCOMP_MODE_STRICT` — **done**. Latched via `seccomp(2)` (`op=0, flags=0,
  args=NULL`) or `prctl(PR_SET_SECCOMP, 1)`, and read back with
  `prctl(PR_GET_SECCOMP)` (0 unconfined, 1 strict). It is the real Linux
  allow-list, not a block-list: the thread may make only `read`, `write`,
  `exit` and `sigreturn`; every other syscall is fatal (`SIGKILL`), matching
  Linux's `do_exit(SIGKILL)` on a strict violation. The latch is per-task,
  cannot be cleared, survives `exec` and is inherited across `fork`/`clone`.
- `SECCOMP_MODE_FILTER` — **done, wired, and measured action by action**. The
  program, its validation and its evaluation are `src/seccomp.rs` (classic BPF
  with the packet idioms left out, one description of the instruction set shared
  by the validator and the interpreter, forward-only jumps that must land inside
  the program, an out-of-range load ending the program with `KILL_THREAD`, and
  the stacked action order compared as a *signed* field so `KILL_PROCESS`
  outranks `ALLOW`); the plumbing is `Task::seccomp_filters` — a cumulative
  per-thread list inherited across `fork` and kept across `exec` — reached
  through one `install_seccomp_filter` from both `seccomp(2)`'s op 1 and
  `prctl(PR_SET_SECCOMP, 2)`, which copies the program out of the caller and
  validates it *in full* before anything is stored (`EINVAL` malformed, `EFAULT`
  unreadable, `EACCES` for a caller that is not root, `EINVAL` for any flag), a
  machine-wide armed flag that keeps an unfiltered syscall to one relaxed load,
  and a gate that acts on the answer *before* the table runs.

**The answers were then measured**, one child per action and a control
beside every table, because four of them were not what this kernel did. The
three `TRACE` rows are one action met three ways — no tracer, a tracer that
asked for nothing, and a tracer that asked for the event:

| Action | What Linux does (measured, 7.2.7) | Before | Now |
|---|---|---|---|
| `ALLOW`, `LOG` | the call proceeds | same | same |
| `ERRNO\|d` | returns `-d` — and `d == 0` is a *successful* 0 | same | same |
| `TRAP` | no handler: killed by `SIGSYS`. With one: the handler runs, the call never happens, and the caller reads its own `rax` back (`getppid` answered 110, `getpid` 39 — the number, not a value) | `SIGSYS`, then `-ENOSYS` | `SIGSYS`, then `nr` |
| `KILL_THREAD` | killed by **`SIGSYS`**, not `SIGKILL` — and only the calling thread: a parked sibling keeps the process alive | `SIGKILL` | `SIGSYS`, the thread (item 195, §6.77d) |
| `KILL_PROCESS` | killed by **`SIGSYS`**, the whole group | `SIGKILL` | `SIGSYS`, the group (item 195, §6.77d) |
| `TRACE`, nobody tracing | the call fails with **`ENOSYS`** | allowed | `ENOSYS` |
| `TRACE`, tracer set nothing | the call fails with **`ENOSYS`** | allowed | `ENOSYS` |
| `TRACE`, tracer set `TRACESECCOMP` | a seccomp stop first — `SIGTRAP`, event **7**, the answer's data half in `PTRACE_GETEVENTMSG` — then the call runs | bit refused `EINVAL`; call allowed | the stop, then the call |
| `USER_NOTIF`, no listener | the call fails with `ENOSYS` | `ENOSYS` | same |
| anything unrecognised | killed by `SIGSYS` — the man page's "treated as `KILL_PROCESS`", confirmed here | `-ENOSYS` returned | killed |

Three drafts of that measurement were wrong in ways that produced plausible
numbers, which is why the control exists and why it is written down: judging
*every* syscall with the action measures libc's collapse rather than the kernel
(every line read `SIGSEGV`); `BPF_LD|BPF_W|BPF_ABS` is **0x20** and not 0x00, and
writing 0x00 makes it `ld #0` — after which every conditional filter quietly
judged nothing; and a parent that reads its child's pipe to EOF before waiting
hangs for ever when that child is *stopped* holding the write end. The control —
filtering `getpid` to `EPERM` must fail `getpid` with errno 1 while `gettid`
answers normally — caught each in turn.

- `SECCOMP_GET_ACTION_AVAIL` — **done, and it answers the truth**. Supported
  ⇒ 0, with the caller's own word left alone (Linux's return value carries the
  answer; there is nothing to write back); not implemented — today only
  `USER_NOTIF`, whose purpose is to hand the call to a userspace supervisor this
  machine cannot summon — or carrying *any* data bits, however supported the
  action in them is (`ERRNO|1` is refused, measured), ⇒ `EOPNOTSUPP`; a `flags`
  it would have to ignore ⇒ `EINVAL`; an unreadable pointer ⇒ `EFAULT`. Before
  this it answered success and wrote 0 for every question, so a caller that
  asked learned nothing at all — and since the probe exists precisely because
  Linux kills the process for an action it does not know, answering "no" to
  everything was at least survivable, while answering "yes" to something not
  implemented would not have been.
- **Pins.** `t-seccomp` is new and holds one line per fact: the probe's table
  including the data-bits refusal, one child per fatal action (each is killed by
  signal 31 and each must run before this process installs anything, because a
  filter is inherited and the more restrictive of several decides), the two
  refusals that leave the caller alive answering `ENOSYS`, `LOG` letting the call
  through, then install + the `ERRNO` answer + `PR_GET_SECCOMP` reading 2 + a
  second filter judging another number (the list is cumulative) + inheritance in
  a child that installs nothing + stacking, proved by a `TRAP` installed on top
  of an inherited `ERRNO` winning the decision. The `TRACE`-with-a-tracer case is
  pinned in the same file, before this process installs anything of its own: the
  parent traces a child, sets `PTRACE_O_TRACESECCOMP`, and reads the child's
  `RET_TRACE|0x1234` stop — status `0x7057f` (`WIFSTOPPED`, `SIGTRAP`, event 7),
  `PTRACE_GETEVENTMSG` answering `0x1234`, and the call then running. `t-posix`'s probe line — it used
  to assert the empty-set answer — now expects `EOPNOTSUPP` for a word naming no
  action at all.
- **The third `TRACE` case — done.** The `PTRACE_EVENT_SECCOMP` stop now has a
  producer (`sched::seccomp_trap`, reached from the gate's `RET_TRACE` arm
  through `proc::seccomp_trace_stop`): a task whose tracer set
  `PTRACE_O_TRACESECCOMP` stops at the filter's `TRACE` decision, *before* the
  call, with event **7** and the answer's **data half** in
  `PTRACE_GETEVENTMSG` (measured: `RET_TRACE|0x1234` on `getpid` reported
  `0x1234`; the stop word was `0x7057f`). The call is then made normally — the
  stop is a notice, not a refusal. `PTRACE_SETOPTIONS` now accepts the bit
  instead of refusing it `EINVAL`, and the *other* third case — a tracer present
  but silent, which this kernel used to let through — is now measured to fail the
  call `ENOSYS`, Linux's answer. The stop's `syscall` record is the in-flight
  entry one, so `PTRACE_GET_SYSCALL_INFO` describes the call.
  - **A rewrite at the stop changes the call — done (2026-10-16).** A
    `PTRACE_SETREGS` at the `PTRACE_EVENT_SECCOMP` stop redirects the syscall,
    which is the mechanism a syscall-table sandbox is built from. Measured on
    this developer's Linux first (a throwaway x86_64 host probe, kernel 7.2): the
    judged `getpid` stopped with `orig_rax = 39`, and rewriting that field to 110
    made the tracee's call answer its parent's pid (10621) instead of its own
    (10622).
    Two halves were missing. `dispatch`'s `RET_TRACE` arm now reads the number and
    the arguments out of the frame *after* the stop rather than reusing the ones
    it arrived with, through `hal::Gate`'s `syscall_number`/`syscall_args`. And
    the redirect has to reach that frame: on x86_64 `restore_user_regs` does not
    carry `orig_rax` — the number and the result share `rax`, and the result is
    the gate's to write after the handler — so `proc::seccomp_trace_stop` writes
    the tracer's `uregs::NUMBER` slot back through `hal::set_syscall_number`. On
    aarch64 the number is `x8`, which the frame conversion already carried; that
    write is the same value a second time. Pinned in `t-seccomp`'s
    `seccomp_stop_reaches_a_tracer`: the tracer reads the registers, rewrites the
    number slot to `getppid`, and the tracee exits 0 only if the call that ran
    answered its parent's pid — which the `getpid` it asked for cannot do. The
    pin is counterfactual: with the re-read removed, `t-seccomp` is the one red in
    the sweep (`pass=172 fail=1`); with it, x86_64 is `pass=173 fail=0` with
    `mpos-kunit 32 passed, 0 failed` and exit 33, aarch64 `pass=172 fail=0`.
    - **And the same rewrite at an ordinary `PTRACE_SYSCALL` entry stop — done
      (2026-10-16).** `proc::syscall_entry_stop` used to answer only the
      *arguments* a tracer may have rewritten; the number it was handed was the
      number `dispatch` made, which is why the two halves of the tracer's
      interface disagreed - the arguments came from the frame, the call did not.
      It now answers both, through the same `number_after_stop` the seccomp stop
      uses, and `linux_dispatch` rebinds `nr` to it so the exit stop's report and
      the signal delivery's restart question are about the call that runs rather
      than the one that was asked for.
      Linux honours this at that stop, measured on this developer's kernel first
      (7.2, `.workbuddy/probe-ptrace-nr.c`): a judged `getpid` stopped with
      `orig_rax = 39`, rewriting it to 110 made the tracee's call answer its
      parent's pid (16190) rather than its own (16155), and the stop after it
      read the *new* number back out of the same slot (`orig_rax = 110`). One
      trap in the probe, worth recording: without `PTRACE_O_TRACESYSGOOD` a
      syscall stop reports a plain `SIGTRAP` and is indistinguishable from a
      signal-delivery stop, which is the whole reason that option exists.
      Pinned in `t-ptrace`'s `entry_stop_rewrite_changes_the_call` - a tracer's
      own version of `t-seccomp`'s claim, with no filter and no event, just the
      syscall boundary any tracer asks for. The pin is counterfactual and the two
      kernels differ by one number: the exit stop answers the parent's pid (14)
      with the re-read and the tracee's own (15) without it, which is
      `pass=173 fail=0` with `mpos-kunit 32 passed, 0 failed` and exit 33
      against `pass=172 fail=1` with `t-ptrace` the one red; aarch64 is
      `pass=172 fail=0`, where the slot reads 172 and the answer is the parent's
      10.
      One ordering question these probes settled on the way, because the redirect
      is what makes it matter: with a `SECCOMP_RET_ERRNO` filter judging a call, a
      tracer at the *ordinary* entry stop still redirects it, and the filter
      judges the number the tracer **wrote**, not the one the program asked for.
      Measured on this developer's kernel first (7.2,
      `.workbuddy/probe-seccomp-order.c`, three modes): a filter on `getpid` with
      a rewrite to `getppid` ran `getppid` (the answer was a parent's pid); the
      *same* rewrite under a filter on `getppid` was refused `EPERM`; and no
      rewrite under the `getpid` filter was refused `EPERM`. The second mode is
      the one that tells the two orders apart - a kernel that judged the number
      the program asked for would have *allowed* it, since that filter never
      names `getpid`. `dispatch`'s order is Linux's already (the entry stop
      outside, the filter inside, both before the table), so nothing moved here.
      - **And the `-1` sentinel at either stop: the call is *cancelled* - done
        (2026-10-16).** A `PTRACE_SETREGS` that writes `-1` into the number slot
        asks for something other than a redirect: the call must not run at all,
        and the tracee reads `-ENOSYS`. Nothing in the sweep asked for it, so it
        was recorded rather than guessed. It is measured now, and the answer is
        that the kernel was already right - the tracer's number reaches the gate,
        matches no arm of the table, and falls to `_ => ENOSYS` without
        dispatching. What landed here is the *measurement* and the pin, not a
        handler.
        Measured on this developer's Linux first (kernel 7.2,
        `.workbuddy/probe-ptrace-cancel.c` and `probe-seccomp-cancel.c`), four
        shapes:

        | the stop | the write | the answer |
        |---|---|---|
        | `PTRACE_SYSCALL` entry | `-1` | the call is skipped; `rax = -ENOSYS` |
        | `PTRACE_SYSCALL` entry | `9999` (out of range) | the same: skipped, `-ENOSYS` |
        | `SECCOMP_RET_TRACE` | `-1` | the same: skipped, `-ENOSYS` |
        | `PTRACE_SYSCALL` exit | `-1` | a **no-op** - the call already ran, and its result stands |

        So `-1` is not special on the way in, only *unreachable*: any number the
        table has no arm for cancels, which is exactly what the catch-all arm
        already does. The **exit** stop is the one that must stay a no-op, and the
        natural way to get this feature wrong is to apply the cancel there - a
        kernel doing that would throw away a result the tracee already earned.
        Pinned in `t-ptrace`'s `entry_stop_cancel_skips_the_call` and
        `exit_stop_number_write_is_a_no_op`, and in `t-seccomp`'s
        `seccomp_stop_cancel_skips_the_call`. The entry-stop pin's verdict is not
        the errno but the **pipe**: the judged call is a `write` to a pipe the
        tracee's stdout was moved onto, so a kernel that answered `ENOSYS` *after*
        making the call would satisfy an errno check and still have written five
        bytes - only an empty pipe proves the call was skipped. Counterfactual:
        with `linux_dispatch`'s rebinding of `nr` removed (the same break the
        redirect's pin catches), `t-ptrace` is the one red, in five claims - the
        redirect's two and the cancel's three, the pipe holding `5 bytes` - while
        the exit-stop pin stays green, because its write is at the other stop.
        The suite is `pass=175 fail=0`, `mpos-kunit 32 passed, 0 failed`, exit 33;
        aarch64 is `pass=174 fail=0`, the number slot reading 172 where x86_64's
        reads 39.
- **Not measured, and recorded rather than guessed**: strict mode's own violation
  signal. `seccomp(SECCOMP_SET_MODE_STRICT)` answers `EINVAL` on this machine for
  every argument shape tried, including after `PR_SET_NO_NEW_PRIVS` and with
  `args == NULL`, which is what an outer sandbox filtering `seccomp(op = 0)`
  looks like. Strict therefore keeps `SIGKILL`, the documented answer, and
  `t-posix`'s pin of it stands unchanged.

### 8.3 User Stack Canary — **DONE** (kernel side)

`AT_RANDOM` is now filled from the kernel ChaCha20 pool (RDRAND + boot-epoch +
tick seeded) at every exec — **16 random, per-process, per-boot bytes** — which
is exactly what musl/glibc derive `__stack_chk_guard` from, so a stack-protector
canary is now unpredictable (it was a fixed constant before, defeating the point).
The fail path (`__stack_chk_fail` → `abort()` → `SIGABRT`) is musl's own and
needs no kernel work; `-fstack-protector-strong` is a user-build flag, not the
kernel's. Kernel-side stack protection is therefore complete.

---


### 8.4 `memfd_secret(2)` — the one gap whose honest answer is `ENOSYS` — **MEASURED AND PINNED** (2026-10-29)

`memfd_secret(2)` (447 on both machines) is the last number in the syscall table
whose answer here is `ENOSYS`, and until this entry it was a *named* gap rather
than a measured one: the row said "secret memory: the pages must be absent from
the kernel's own direct map" without ever writing down what Linux's call does,
so a reader could not tell a prerequisite from a guess.

**Measured first, on Linux 7.2.11 as an ordinary user** (`build/scratch/secretmem/
probe{,2,3}.c`):

| call | answer |
|---|---|
| `memfd_secret(0)` | a descriptor (3 here); `memfd_secret(1)`, `(2)` → `EINVAL` |
| `/proc/self/fd/N` | `/secretmem (deleted)`; `F_GETFL` is `O_RDWR`; **`FD_CLOEXEC` is not set** — the caller sets it |
| `fstat` | regular file, mode `0600`, the size last set |
| `ftruncate(4096)` then `(8192)`/`(0)` | `0`, then `EINVAL` — **the size is fixed once** |
| `mmap MAP_SHARED` | a mapping, writable; needs no size set first |
| `mmap MAP_PRIVATE` | `EINVAL` |
| `mmap` past the end, touched | `SIGBUS` |
| `mprotect` → `PROT_READ`/`PROT_WRITE`/`PROT_NONE` | `0`; → adding `PROT_EXEC` is `EACCES` |
| `mprotect` on one of two mappings | only that mapping's permission changes; the sibling still writes |
| `read`/`write` | `EINVAL` |
| `pread`/`pwrite`/`lseek` | `ESPIPE` |
| `F_ADD_SEALS` | `EINVAL` (not sealable) |
| `fork` | the child inherits the descriptor and the mapping and sees the bytes |

The descriptor row is bookkeeping; the syscall *is* the missing property: those
pages are never placed in the kernel's direct map (so no kernel path can read
them), never enter a core dump, and no mapping of them can become executable.

**Why this kernel refuses.** MPOS has one identity map of RAM, and every frame is
reached through it: `copy_from_user`/`copy_to_user`, the block and network
drivers, the allocator's own bookkeeping, every `Vec` behind ramfs/tmpfs. A page
the kernel can always read is not secret, so a served call would hand back a
descriptor whose name promises a property the machine does not have — rule 2's
worst outcome, the success that is a lie. `ENOSYS` is also **Linux's own answer
for a kernel built without `CONFIG_SECRETMEM`**: the number exists, the machine
has no such memory, and the caller is told exactly that. A libc probing the
number branches to its fallback, which is the behaviour the contract wants.

The prerequisite, restated in this kernel's terms (it was a sketch before): a
per-page carve-out from the identity map — unmap a 4 KiB page from the direct
map when it is turned secret, restore the mapping when the last mapping and the
descriptor are gone, and refuse every kernel path that would have walked the
identity map to reach it — plus the `SECRETMEM` accounting line in
`/proc/meminfo`, the fixed-once size rule, the shared-only mapping rule, the
no-exec rule and the coredump exclusion. None of that exists, and none of it is a
stub: each piece is what makes the property real.

**Pin** `user/tests/src/bin/t-secretmem.rs` (the gap gets its pin, per rule 6).
On the guest the claims are the refusal: `memfd_secret(2)` is absent and says
`ENOSYS`, and the absence is not a flag question (`1` and `0x8000_0000` are
`ENOSYS` too, because a missing call takes no flags). If a future kernel grows
the property, the same program measures Linux's shape instead — its host branch
carries the table above, ten claims (`0600`, no `CLOEXEC`, fixed-once size,
`MAP_PRIVATE` refused, `PROT_EXEC` `EACCES`, per-mapping permissions, `read`
`EINVAL`, `pread` `ESPIPE`), and `MPOS_ON_HOST=1` is its reference direction.
Host reference: **11/11 ok, `PASS`**. The `ENOSYS` claims are not vacuous: a stub
that answered success would fail them — measured (see the counterfactual below).

**Gates and counterfactual.** x86_64 `all 231 user tests passed` (15 not run),
aarch64 `all 230` (16 not run), `mpos-kunit 34 passed, 0 failed` both, stage 1
1185 tests (`build/scratch/secretmem-gate1.log`,
`build/scratch/secretmem-gate-a1.log`). Counterfactual: a temporary dispatch arm
`447 => 0` (the stub this repository's rules exist to forbid) — `CF-EXIT=1`,
`pass=229 fail=2 (231 built)`. `t-enosys` went red on its two claims
(`FAIL:  memfd_secret answers ENOSYS`, `FAIL:  memfd_secret asked a second time
still answers ENOSYS`), and `t-secretmem` fell into its *serving* branch because a
`0` return reads as "descriptor 0" (the descriptor is stdin), so its shape claims
went red (`FAIL:  the flags word is not a union of useful bits: 1 and 2 are
refused`, `FAIL:  the size is fixed once: the first ftruncate takes, the second is
EINVAL`). The arm was restored from `build/scratch/mod-secretmem.bak` in the same
job (`docs/uapi/` item 131; log `build/scratch/secretmem-cf.log`).

### R.8 (moved from ROADMAP's status board) — the allocator failure path, still open

8.0: **a userspace process could panic the kernel** — fixed for the case that was reproducing (a ramfs file grew as one `Vec`, and a 128 MiB contiguous `realloc` is an order the buddy allocator never serves), and tmpfs now has a byte budget answering `ENOSPC`; demand paging also took "maps too much" off the list, since a mapping is now an address space and backs nothing until it is touched.

**§8.0.1 (2026-10-30) took the fault path's half of "give the process something to lose instead of the kernel":** a fault that cannot get a frame now ends the whole thread group with `SIGKILL` - Linux's measured OOM answer - rather than being reported as `SIGSEGV`, and the 1024-frame reserve is what lets the death itself run. Still open, and these are the sentences that keep R.8 open: the **global allocator's** failure path is `panic!`, so a `Vec` grown on a user's behalf in any path other than demand paging still ends the machine; §8.0.1's own named residuals are the page-table frame a `try_map` may take inside the one-fault window, and aarch64's `Tables::frame` `expect` - which only the kernel's own plan reaches. **§8.0.2 (2026-10-30) turned that first sentence into a measured named gap rather than a patch**: Linux answers an accounted limit with `ENOMEM`/`ENOSPC` and unaccounted exhaustion with the OOM killer (both measured); a kill from inside `KernelHeap::alloc` was rejected because its null is reached under a caller's borrow and its death path allocates, so what landed is the death's own line (`mm::exhaustion_line`) and the doors that used to reach the panic are closed instead (items 136/139, §3.20, §3.21). The allocation failure itself still ends the machine, and that is what keeps R.8 open.

#### 8.0.2 The allocator's failure path is a named gap, and the measurement that says why — **named** (2026-10-30)

§8.0.1 took the fault path's half of R.8: a fault that cannot get a frame ends
the process with Linux's OOM `SIGKILL`. The other half — "the global allocator
still panics" — is where R.8 stays open, and this note records the measurement
that decided what to do about it, and the one thing landed (a legible death).

**Measured on Linux 7.2.11 first** (`build/scratch/allocfail/`):

| Shape | Linux's answer |
|---|---|
| `socket(2)`, `pipe(2)`, `mmap(64 MiB)`, `fork(2)` under `MemoryMax=64M` with 48 MiB already touched | all **succeed** — overcommit means no memory is allocated until a page is touched |
| touching that memory past the limit (measured for §8.0.1) | the touching process is **`SIGKILL`ed**, machine and siblings run on |
| the *accounted* objects under pressure (tmpfs names/inodes: 200 000 creates with 48 MiB held) | the whole scope is **`SIGKILL`ed** (exit `137`) — no `ENOMEM` ever comes back |
| an accounted *limit* (`ulimit -v 64M`) | `mmap(128 MiB)` → **`ENOMEM` 12** ("Cannot allocate memory") |
| `vm.overcommit_memory` | `0` (heuristic) on this host |

So Linux has exactly two answers, and they belong to two different things: a
**limit the caller's resource accounting knows about** answers `ENOMEM`/`ENOSPC`
(this kernel's VMA ceiling, tmpfs `size=`/`nr_inodes=`, the name and attribute
charges of §3.20/§3.21 are that shape), and **memory exhaustion nobody accounted
for is the OOM killer** — the process dies, the machine lives.

**Why the allocator's `panic!` was not replaced by a process kill.** The
tempting move is to make `KernelHeap::alloc`'s null path end the current process
like `out_of_memory()` does. It is not safe, for two measured-by-reading
reasons: (1) the allocator's null is reached *inside* whatever the caller was
doing — a `Vec` growth under a `Mutex<RefCell<_>>` borrow, an inode lock, a
directory borrowed for an insertion — so a kill from here abandons the machine
with those borrows still held, and the kernel then hangs instead of losing one
process; (2) the death path itself allocates (the console's `Vec` sink, the
group's frame list), which is the same allocator that just said no, so the kill
would recurse into its own failure. Linux escapes both because its allocation
call sites are fallible *return values* (`-ENOMEM` travels up the same stack that
still holds the locks) — a shape Rust's `GlobalAlloc` cannot express. Making
every call site fallible is a rewrite of the kernel, not an item.

**What landed**: the heap's last words, and nothing else.

`src/mm/mod.rs` grew `pub fn exhaustion_line(size, into: &mut [u8]) -> usize` — a
pure, host-tested formatter building `mpos: heap exhausted: N bytes (the machine
stops here; docs/notes/ 8.0.2)` into a caller's buffer, because a `format!` at
that point would ask the failed allocator for the string. `src/mm/heap.rs`
calls it through `crate::console::write_bytes` (which `record`s into a
fixed-size buffer and never allocates) before returning null, so Rust's own
`handle_alloc_error` panic still ends the machine — but the serial now says
which request it died of, where before it said only Rust's
"memory allocation of N bytes failed" with no kernel line at all.

Pin: `mm::exhaustion_tests::the_heaps_last_line_names_the_request` (host, 714th
test) asserts the exact bytes and the digit rendering for 0, 1, 999 and
123 456 789. The print is one-shot (`REPORTING` in `src/mm/heap.rs:381`): if the
console path ever allocated, the print would recurse into the allocator that
just refused, so a second entry stays silent and lets the panic come.

**What stays named** (and why it is a gap and not a TODO): the allocator's
failure path still ends the machine. Closing it honestly needs either fallible
allocation at every user-facing call site, or a reclaim policy that can free
memory without holding the locks the failing caller holds; both are design work,
not a patch. The doors that could reach it from user space were closed instead —
VMA table (item 136), tmpfs `size=`/`nr_inodes=` (item 139), attributes (§3.20),
names (§3.21) — which is why the panic is currently unreachable by a program
rather than merely unexplored.

#### 8.0.3 That last sentence was wrong: a program reached it, and the reserve is why — **named** (2026-11-19)

§8.0.2 closed with "the panic is currently unreachable by a program rather than
merely unexplored". It is reachable, and a browser reached it in ordinary use:
`docs/notes/07-chromium-analysis.md` §4ag's five-run boot ended with

```
heap: no frames left for order 0 (3072 bytes requested)
mpos: heap exhausted: 3072 bytes (the machine stops here; docs/notes/ 8.0.2)
KERNEL PANIC: panicked at library/alloc/src/alloc.rs:699:9:
memory allocation of 3072 bytes failed
```

The doors §8.0.2 closed were the ones where a *single* userspace request is
itself the allocation. This is a different door: every kernel allocation that
grows `KernelHeap` needs a frame from the same pool userspace pages come out of,
so **a program does not have to ask for the allocation — it only has to hold the
memory**. Nothing in the closed list bounds that.

Three probes say what it is not, each its own boot (`build/imgcmd/disk-flood.img`):

- **a repeating fault does not eat frames** - `build/scratch/flood/flood2.c` ran a
  `SIGSEGV` handler that returns without repairing the page for 150 s, under a
  heartbeat: `hb 1..30 alive=yes`, no refusal, no panic. The 1 210 946-fault storm
  in §4af's boot is where the pressure was *noticed*, not where it came from. The
  loop is also slow - under 250 000 faults in 150 s, i.e. under ~1 700 a second.
- **a fault loop does not stall the machine** - same run. (The serial had gone
  silent because the shell was waiting on a foreground child. That is the second
  time in these notes silence was read as death; the heartbeat is the instrument
  that settles it.)
- **an exited process returns its frames** - `build/scratch/flood/leak.c` forks a
  child that touches 200 MiB, waits for it, touches 200 MiB itself, and repeats:
  twelve rounds, 4.8 GiB through the reaper, not one refusal. So it is not a leak;
  it is **simultaneous** pressure.

So the budget is the defect. `src/mm/pframe.rs:59 USER_FRAME_RESERVE = 1024`
(4 MiB) is held back from **user demand paging alone** - `Pmm::alloc_for_user`
refuses at `free_frames() <= USER_FRAME_RESERVE` (`src/mm/pframe.rs:513`) - and it
has three claimants: the process's frame list doubling on its last growth (512
frames, what the comment sizes it for), the page tables of the address space, and
the heap's own growth plus the OOM death path. Page tables **scale with the
userspace that caused the pressure**: ~5 MiB of tables for 2.5 GiB of mappings.
They come through `mm::alloc_frames` (`src/mm/mod.rs:83`), the kernel door, which
does not check the reserve - so the tables spend it, and the next kernel
allocation that needs a *new* frame is a heap slab, which is where the panic
lands.

A bigger constant is not the fix and would read as one: a reserve with three
claimants and one number is a promise to two of them. The shape R.8 has asked for
since §8.0.2 is still the shape it wants - **a heap that answers `ENOMEM`
instead of ending the machine**, so a kernel allocation that cannot be served
becomes an error its caller handles; on the fault path that is already the OOM
kill, so the two would meet.

**And one pin, changed here with its measurement.** `t-oom-kill`'s `group`
fixture keeps a leader alive while a thread touches the machine out of memory:
the leader slept a fixed 22 s, and the touching thread had to reach the OOM
kill inside that window. Under host load that window is machine speed's, not the
kernel's: the same program cost **46.894 s** on a host at load average 3.5
against **21.820 s** on an idle one, and on the loaded run the leader's sleep won
- the group exited 0 and the pin read `FAIL: and its death is SIGKILL, not an
ordinary exit after the leader's sleep` on a kernel that had not changed. A
counterfactual confirmed it: stashing the session's kernel changes and re-running
the arm reproduced the red exactly. The leader now sleeps **150 s** (more than
three times the slowest measured exhaust), its reap window is 180 s, and
`assets/configs/tests.toml` raises the program's budget to 400 s. After the
change the arm is green and `t-oom-kill` costs 22.3 s on an idle host - the same
work, a window that cannot decide the answer.

### 8.0.4 A page table's missing frame was answered as "your address is busy" — **FIXED** (2026-11-20, item 324)

§8.0 named two remaining ways a process's own request could end the machine,
and this was the quieter one. Nothing panicked: `mmap` simply answered the wrong
refusal, and the path that would have said `ENOMEM` never ran.

**The measurement is in the type.** `AddressSpace::try_map` answered
`Result<(), PageTaken>` — one error value — and both machines built it from a
match that had more than one interesting arm:

```rust
// arch/src/arch/x86_64/paging.rs, before
match table.map_to(page, frame, flags, &mut FramePool { frames: 0 }) {
    Ok(flush) => flush.ignore(),
    Err(_) => return Err(PageTaken),          // <- two different facts, one answer
}
```

`x86_64` 0.15.5's `MapToError` is three-armed
(`.cargo/registry/.../x86_64-0.15.5/src/structures/paging/mapper/mod.rs:453`):
`FrameAllocationFailed`, `ParentEntryHugePage`, `PageAlreadyMapped`. The first
means the page-table walk asked `FramePool::allocate_frame` and got `None` —
`FramePool` already answered `Option`, and `crate::hal::kernel::alloc_frames(0)`
had already returned nothing — so the refusal was *representable* and was then
thrown away by the `Err(_)` arm. aarch64 was worse than wrong: `Tables::map_page`
→ `walk_to` → `next_table` → `frame()` reads
`crate::hal::kernel::alloc_frames(0).expect("out of frames for the kernel's page tables, which cannot be recovered from")`,
so a `MAP_FIXED` that needed one new table **panicked the machine** where the
first machine merely lied.

The kernel's own plan is allowed to assert (`map` and `map_one`'s `panic!` are
unchanged): a kernel that cannot build its boot tables has nothing to answer
with. A *process's* request is answerable, so it is answered.

**The fix is a name for the second fact.** `PageTaken` became

```rust
pub enum MapError {
    /// A page at that address was already spoken for.
    PageTaken,
    /// Mapping the page needed an intermediate page-table frame and the machine
    /// had none.
    NoFrame,
}
```

(`crates/vm/src/lib.rs`), `AddressSpaceOps::try_map` answers `Result<(), MapError>`,
x86_64 maps `Err(MapToError::FrameAllocationFailed) => Err(MapError::NoFrame)` and
aarch64 gained a fallible table walker (`try_map_page`/`try_walk_to`/`try_next_table`,
leaving `map_page`/`walk_to`/`next_table` and their asserts for the kernel's plan).
Then every caller that had been treating one value as the other was corrected:

| door | `PageTaken` | `NoFrame` |
|---|---|---|
| `mmap`/`MAP_FIXED` (`child_mm::current_map_user`) | `EEXIST` | `ENOMEM` |
| a fault claiming a page (`adopt_claimed`/`finish_adopt`) | `Resolved` — §4ai's race | `OutOfMemory` → §8.0.1's OOM kill |
| `populate_in` | `Refused` | `OutOfMemory` |
| `brk` growth | `ENOMEM` (both: `brk` has no word for a taken address) | `ENOMEM` |
| `execve`'s image (`map_image`) | `ENOEXEC` (segments overlapping is a bad image) | `ENOMEM` |
| `execve`'s stack layout | `ENOEXEC` | `ENOMEM` |

The fault-path rows are the ones that matter for a program: before this, a
process touching a mapping whose page table could not grow was sent `SIGSEGV`
for a fault the machine caused. It now takes §8.0.1's answer — the Linux OOM
kill.

**The pins.** A host test cannot reach `try_map` (both bodies are machine-only),
so the decision was made a door: `finish_adopt` takes `try_map`'s own
`Result<(), MapError>` and answers a `FaultAnswer`, and two `#[cfg(feature =
"selftest")]` functions in `child_mm` drive the two arms a counterfactual can
distinguish —
`sched.taken_page_returns_claimed_frame` (§4ai, `Err(PageTaken)` → `Resolved`)
and `sched.a_missing_page_table_frame_ends_the_process`
(`Err(NoFrame)` → `OutOfMemory`, and the frame goes back). Wiring the second one
red as expected the first time it ran: the case was added to `sched::kunit`'s
suite in the same edit as the door.

**The counterfactual** is folding `NoFrame` back into the old answer — answering
`Resolved` from that arm, which is what the code did when the two errors were
one value:

```
mpos-kunit: sched.a_missing_page_table_frame_ends_the_process FAILED: a page table
the machine had no frame for was not reported as memory: Resolved
```

exactly that one case, neighbours green, every lane (`build/test-lane-x86_64-{1..5}/serial.log`).

**Still open, and it is the rest of §8.0:** the global allocator's failure path.
`KernelHeap` already returns a null pointer rather than panicking
(`src/mm/heap.rs`), but Rust's default `handle_alloc_error` panics under
`panic = "abort"`, and there is no `#[alloc_error_handler]` anywhere in the
tree. So an allocation that fails inside a `Vec` growth — the VMA table's
`BTreeMap` at `src/mm/vma.rs:775` is the obvious user-steerable one, bounded at
`/proc/sys/vm/max_map_count`'s 65 530 — still ends the machine. Closing it needs
a decision the code cannot make for itself (the handler has no caller identity)
and fallible collections through the user-facing paths, so it is its own round
rather than half of this one.

### 8.0.5 An allocation that could not be served now says so, and stops — **the honesty half FIXED** (2026-11-20, item 325)

`KernelHeap::alloc` has never panicked: it returns a null pointer, speaks its own
refusal line (`mpos: heap exhausted: N bytes …`, §8.0.2) and lets Rust decide what
a null means. What Rust decides, with no `#[alloc_error_handler]` in the tree, is
`handle_alloc_error` — and under `panic = "abort"` that is a panic:

```
mpos: heap exhausted: 1245184 bytes (the machine stops here; docs/notes/ 8.0.2)
KERNEL PANIC: memory allocation of 1245184 bytes failed
```

The panic is not wrong about the fact. It is wrong about two other things: it
names no context (which request, what alignment, what the machine had been doing),
and it spends the last of the machine's memory formatting a panic payload.

**What was built.** `#[alloc_error_handler]` in `src/mm/mod.rs` (the crate that
owns the allocator), reached through a new `Kernel::allocation_failed(size, align)
-> !` door so the `mm` module keeps its architecture-only edges
(`docs/ARCHITECTURE.md` §3 — no new `mm → sched` edge, and `cargo xtask depgraph`
confirms it). The handler builds one line with the existing non-allocating `Line`
builder (`mm::allocation_failed_line`) and writes it straight to the console
(`console::write_bytes`, which records, paints and wires bytes and never grows a
collection), then stops the machine with `hal::halt()`.

**Why it does not try to end the process**, which is the first thing an OOM
handler is asked to do, and the reason this is a design decision rather than an
omission: the handler runs at whatever depth the failing allocation was made —
inside a `with_table` borrow, inside a filesystem's own borrow, inside the
scheduler, inside an interrupt that took a lock a preempted task holds. Ending a
task needs the task table, and `schedule` refuses to switch inside a live
`&mut Table` **by design** (§6.181), so a kill shape here would turn one death
into a second, different panic on an already-borrowed table. The shape that does
kill a process already exists and is reached from somewhere the context *is*
known: a fault that cannot get a frame goes to `sched::out_of_memory` and takes
Linux's OOM answer (§8.0.1, pinned). This handler cannot know that context, so it
does the one thing that is always safe.

**The measurement that shows it firing** (`build/imgcmd/squeeze5.sh`, 1 GiB
machine, `MEM=1024`, probe `build/scratch/allocfail2/squeeze.c`: four children
holding 225 MiB resident each, then 20 000 small mappings, 60 000 descriptors
with `RLIMIT_NOFILE` raised — the default stops it at 1021 — and eight passes of
reading `/proc/self/maps` into a growing megabyte buffer):

```
=== SQUEEZE5 START ===
Mem:         951308       43708      907600           0           0      907584
child touched MiB: 225
mpos: out of memory: a fault could not get a page, ending the process (SIGKILL, tid 21 group 21; Linux's OOM answer, docs/notes/ §8.0)
child touched MiB: 225
child touched MiB: 225
maps made: 20000
files opened: 60000
heap: no frames left for order 9 (1245184 bytes requested)
mpos: heap exhausted: 1245184 bytes (the machine stops here; docs/notes/ 8.0.2)
mpos: allocation failed: 1245184 bytes aligned 8 (the machine stops here; docs/notes/ 8.0.5)
```

Three lines, three different facts, and **no `KERNEL PANIC`** where the third used
to be. The heap's own refusal (order 9, the slab run that would not fit) is
followed by the allocator's end-of-road line naming the size and the alignment.

**What reaching it took, and why the earlier attempts did not.** Six boots before
this one measured `no failure at all`, and the reason is worth recording because
it is a fact about this kernel rather than about the probe: memory pressure alone
does not exhaust the heap. 6 × 512 MiB resident on a 3 GiB machine left
`MemFree: 234508 kB` and every allocation still served; `free` showing 82 MB left
is not the heap being out of frames. What reaches it is **holding frames so the
heap cannot grow a slab run** (frames and heap are one pool, §8.0.3) *while*
asking the kernel for many small objects: descriptors, inode handles, pipes, and a
megabyte-scale `/proc/self/maps` read per round. Four of those six boots instead
measured the *fault* path's answer — `mpos: out of memory: a fault could not get
a page` (§8.0.1) — which is the sibling shape and not this one: it kills one
process and the machine survives, which is correct and was already pinned.

**Pins.** A host test cannot call the handler (it is `#[cfg(target_os = "none")]`),
so the decision was made a door the same way §8.0.4's was:
`mm::allocation_failed_line` is pure text, and
`the_alloc_error_handlers_line_names_the_request` asserts its exact bytes on the
host, beside the three other death lines. The handler's own existence is asserted
by construction — remove it and Rust's default panics again, which the guest
transcript above is the counterfactual for (the pre-fix line is §8.0.2's measured
`KERNEL PANIC: memory allocation of N bytes failed`).

**Still open, and it is the rest of this item.** This is the honesty half: an
allocation that fails is now named and deliberate, but it still ends the machine.
Making it *survivable* is not a handler's job — it is making the user-facing
growth paths **fallible end to end**: a `Vec`/`BTreeMap` growth that the caller
can be told `ENOMEM` about, which means `try_reserve`-shaped collections through
the syscall paths that a process can steer. The VMA table
(`src/mm/vma.rs:775`, bounded at `/proc/sys/vm/max_map_count`'s 65 530) is the
obvious first one. That refactor is its own round; §8.0 still says so, and this
section narrows what "open" means rather than claiming it closed.

### 8.0.6 The first user-facing body that could be told "not now" — **FIXED for the mapping files** (2026-11-20, item 326)

§8.0.5's remainder named fallible collections as the way to make exhaustion
survivable: a growth a caller can be told `ENOMEM` about, instead of a growth
that ends the machine. This is the first one, and it was chosen by arithmetic
rather than by taste.

**The arithmetic that pointed at it — and the measurement that refuted it.**
The guest transcript in §8.0.5 ends `heap: no frames left for order 9 (1245184
bytes requested)`. That number is `622592 × 2`: a `String` doubling from 608 KiB,
and 608 KiB is about `20 000 × 70` — which reads like twenty thousand lines of
`/proc/<pid>/maps`. Three allocations *would* stand between such a program and
the machine if the body really were that big:

1. the renderer built the whole body into one `String`, growing by doubling;
2. then converted that `String` into `Arc<[u8]>` — `convert::from`, which copies
   into a **second** contiguous buffer of the same length (peak 2× the body);
3. and built each line with `alloc::format!` plus `perms.iter().collect::<String>()`,
   which is two more allocations per line.

The last round's boot says the identity was a coincidence, and this section keeps
the correction rather than the story. `build/scratch/allocfail2/squeeze.c` makes
**20 000 `mmap` calls** and then reads `/proc/self/maps`: the read answered **626
bytes** in every round ("maps round bytes: 626", then 675). Twenty thousand
single-page `MAP_ANONYMOUS` calls merge, because `VmaTable::merge_at`
(`src/mm/vma.rs`, and `map_anon_named`'s plain `vma_insert`) joins adjacent
ranges of the same kind — so the process really had about nine mappings, not
twenty thousand, and the maps body was never the 608 KiB `String`. **Where
§8.0.5's 1245184-byte allocation came from is therefore still unnamed.** A probe
that wants a wide `maps` body has to leave a page between the mappings so they
cannot merge; that probe has not been written, and the machine-level `ENOMEM`
answer below is consequently **not** measured end to end — only the decision is.

**Measured the round after (2026-11-20), with the mappings kept apart.** The same
probe with alternating protections (`(i & 1) ? PROT_READ : PROT_READ|PROT_WRITE`,
so `merge_at` cannot join neighbours) reaches `maps made: 20000` and then stops
the machine inside the first `maps` read:

```
maps made: 20000
mpos: heap exhausted: 2490368 bytes (the machine stops here; docs/notes/ 8.0.2)
mpos: allocation failed: 2490368 bytes aligned 8 (the machine stops here; docs/notes/ 8.0.5)
```

`2490368 = 4 x 622592`: the doubling chain `608 KiB -> 1.2 MB -> 2.4 MB`, where
20 000 kept-apart mappings make a body of about 1.4 MB that no longer fits the
1.2 MB step. **So the allocation is now named**: it is the `Vec`/`String` a
twenty-thousand-entry mapping table is collected into - `vma_snapshot()` and
`mapping_lines()` in `src/sched/runtime/procfs.rs` / `src/vfs/procfs.rs` - not the
body's own text, which `Body::push` now `try_reserve`s (517a860). The handler
(479af34) fires as designed: no `KERNEL PANIC`, one named line, then a deliberate
stop. The next fallible step is that collection, not the render.

**That step, taken the same day.** The collection is fallible now: `mapping_lines`
asks for the whole count up front (`lines.try_reserve(facts.vmas.len() +
facts.eager.len())`, answering `VfsError::NoMemory` -> `ENOMEM`) instead of letting
the `Vec` double until the allocator ends the machine, and both it and
`resident_lines` carry that refusal instead of the bare `None` that used to become
`ENOENT`. Pinned by the procfs host tests (`vfs::procfs`, 63 green); the guest
counterfactual - the same `squeeze.c` reading `ENOMEM` where it used to stop the
machine - is the next measurement, not this paragraph's claim.

**The guest counterfactual, measured (2026-11-20).** Same probe, same `MEM=1024`,
same script - only the kernel differs. Before `2a2d168` the first `maps` read
stopped the machine at `heap exhausted: 2490368 bytes`; after it the read is
served whole and the machine finishes:

```
maps made: 20000
maps round bytes: 980626      (x8 rounds, identical)
=== squeeze done, machine still alive ===
```

No `heap exhausted`, no `allocation failed`, no `KERNEL PANIC`, and (because the
body fitted) no `ENOMEM` either - the refusal path is exercised by the host pin
`a_body_the_machine_cannot_afford_is_refused_not_truncated`, not by this boot. What
this boot establishes is the part that mattered: an address space whose `maps`
body is nearly a megabyte no longer ends the machine. Still named rather than
built: each line still carries its own `Option<String>` name, so a mapping table
with a name on every line is a per-line allocation the reserve does not cover.

**And it is measured, not assumed (2026-11-20).** The same probe mapping
`/etc/passwd` page 0 twenty thousand times (a repeated offset is not a continuing
one, so `merge_at` cannot join them) makes every line carry a name - and the
machine still stops:

```
maps made: 20000
mpos: allocation failed: 2490368 bytes aligned 8 (the machine stops here; docs/notes/ 8.0.5)
```

The same `2490368` doubling step, now upstream of `2a2d168`: the up-front reserve
covers the `SmapsLine` table, not the two plain-`push` allocations still under it -
`sched::map_facts`'s `vma_snapshot()` `Vec<Vma>` and the `String` each named line
holds. So the next fallible step is those, and this paragraph is the measurement
that says so rather than a guess about which one costs the most.

**Why the next step is not a `try_reserve`.** The obvious fix - reserve the
snapshot too - does not apply: `Mm::vma_snapshot()` (`src/sched/runtime/child_mm.rs:2491`)
answers a **`VmaTable`**, a `BTreeMap<usize, Vma>` clone (`src/mm/vma.rs:775`), and a
`BTreeMap` has no `try_reserve` and no fallible growth - every node it allocates
goes through the same `#[global_allocator]`. So the shape that works is not "clone
then reserve" but "do not clone": render the lines while walking the table under
the lock it is already read through, into a `Body` whose every append is fallible.
That changes what a reader holds (no whole-table copy at all), which is why it is
its own piece of work rather than a line.



**What changed** (all in `src/vfs/procfs.rs`):

- a `Body` under construction: `push` checks the room **before** it grows
  (`try_reserve`, mapped to `VfsError::NoMemory`, which the syscall door already
  answers as `ENOMEM`, item 272) — a body one byte short of its room is refused
  rather than truncated;
- the per-line prefix is rendered into a 96-byte **stack** buffer walked by a
  `core::fmt::Write` implementation, so a line costs the body's growth and
  nothing else; the permission word became four bytes instead of a `collect`;
- the snapshot is `Arc<Vec<u8>>`, so the second copy is gone;
- `ProcFile` carries `large: Option<LargeGenerator>`, a generator that answers
  `VfsResult<Vec<u8>>`. A node is one shape or the other, never both, and
  `read_at` takes the fallible one first — so a refusal reaches the reader as
  the errno instead of becoming `NoEntry`;
- `maps`, `smaps`, `numa_maps` and `smaps_rollup` are wired to it, and the two
  constructors they were using (`task_file`, `memory_text_file`, whose bodies
  were `Option<String>`) are **deleted**; their measured gate rationale (Linux's
  `ESRCH`/`ENOENT` split for a zombie's `smaps_rollup`, `build/scratch/zombiemm/t.c`)
  moved into the fallible twins' docs rather than being lost with them.

**Pins** (host, in `vfs::procfs::tests`):

- `a_body_the_machine_cannot_afford_is_refused_not_truncated`: the same body
  rendered at its exact length fits, and at one byte less answers
  `Err(VfsError::NoMemory)` — the counterfactual is the missing budget check,
  without which the short-room call would answer a body one byte shorter;
- `a_generated_file_carries_its_body_generators_refusal_to_the_reader`: a
  `ProcFile` whose `large` answers `Err(NoMemory)` gives that to the reader (its
  `generate` is the empty one, so without the field the answer would be
  `NoEntry`), and one that answers bytes serves them, twice — the snapshot is
  held, not re-rendered.

Both redden together and nothing else does when the budget check and the
`large` arm are removed (`834 passed, 2 failed`); restored, `836 passed, 0 failed`.

**Named rather than claimed.** The four files whose body is proportional to a
program's *mapping count* are the ones this section moved. The family's other
members are still on the infallible path (`status`, `mounts`, the descriptor
tables), which is not the same defect because the kernels bound them: a
descriptor table by `RLIMIT_NOFILE`, the VMA table by `max_map_count`. What the
change does **not** do is make the heap survivable in general — §8.0.5's handler
is still what a `Vec` growth that fails leads to. The rule this section adds is
the one a future file of this shape must follow: a body whose length a program
steers joins `LargeGenerator`, it does not grow a `String` and hope.

**The clone is gone, and the step it cost (2026-11-20).** `Mm::vma_for_each`
(`src/sched/runtime/child_mm.rs`) walks the table under its own lock and hands the
reader each VMA; `sched::map_facts_meta` answers `eager`/`heap`/`exited` without a
table copy; `mapping_lines` reserves from a counting walk and then fills from a
second one. The named probe that used to stop the machine at `2490368` bytes now
stops at **`1245184`** - one doubling step lower, which is the table clone's step
gone. It still stops, so the next cost remains: the per-line name `String`, which
is the piece named above and still not built.

**The last measured cost, paid (2026-11-20).** `MapLine.name` was
`Option<String>`, so a table named on every line made twenty thousand small
allocations - and with the table clone gone that was the step the probe died on
(`allocation failed: 1245184`). It is `Option<alloc::sync::Arc<str>>` now: the line
takes a reference to the VMA's own name (the `(deleted)` suffix is the one case
that still makes a new string, because it is new text - and it is shared by every
line that names the same lost file). Same probe, same machine:

```
maps round bytes: 1700626      (x7 rounds, identical)
=== squeeze done, machine still alive ===
```

Where the previous kernel stopped at `1245184`, this one serves a 1.7 MB body seven
times. So the whole chain a `maps` read used to walk - the body's `String`, the
`Arc` conversion, the table clone, the per-line name - is now either fallible or
absent, and what remains of §8.0 is the general one: a `Vec`/`BTreeMap` anywhere
else in the tree is still plain and still ends the machine.

**Where §8.0's general half starts, and why it is not a `try_reserve` either.** The
next plain collection a program can push at is the VMA table itself
(`src/mm/vma.rs:775`, `BTreeMap<usize, Vma>`). Its *count* is bounded already -
`/proc/sys/vm/max_map_count`, 65 530 by default, and `mmap` refuses past it - but the
*bytes* that bound costs are not: every `mmap` inserts a node, and a `BTreeMap` has
neither `try_reserve` nor fallible growth, so a program that reaches the ceiling
asks the allocator for the ceiling's worth of nodes and the answer to a full heap is
the same machine stop. There is no "reserve the map" shape here; what the syscall
can do is refuse **earlier** and with `ENOMEM` rather than `ENOMEM`-that-is really a
panic - i.e. the table's own admission point has to know the machine's remaining
frames and answer, which is a policy question (`docs/notes/` §8.0.2's accounted-limit
table) rather than a collection change. That is the next decision, and it is the
user's to make: a lower ceiling that programs cannot reach, or an admission test
against the frame count.

**The decision, recorded (2026-11-20, user: "完全按照linux行为").** Linux does not
consult the machine's free memory at `mmap`; it *tries* to allocate the description
(`kmem_cache_alloc(vm_area_cachep, GFP_KERNEL)`) and answers `-ENOMEM` when the
allocation fails. The ceiling (`max_map_count`) is `-ENOMEM` too. What it never does
is end the machine for a mapping. So the shape here is not a frame count and not a
lower ceiling: it is **make the attempt, and answer the attempt's failure** - and the
one place this kernel can do that exactly is the admission point, because a
`BTreeMap` insert cannot hand back the node it failed to get.

The way to keep it honest on a uniprocessor is to make the attempt a reservation:
disable interrupts (`critical_section::with`), allocate one node's worth from the
global allocator with a raw `alloc::alloc::alloc` (never `alloc_zeroed`, never
anything that can abort - a null is the answer, not a panic), keep that block until
the insert has happened, then free it. With interrupts off nothing else can consume
the room between the probe and the insert, so the probe is not advisory. Two
numbers have to be measured before the code is written: what one `Vma` plus its
`BTreeMap` node actually costs (today's `size_of::<Vma>()` and the map's
`node` layout are both reachable from a host test), and whether the mmap door is the
only insertion point that matters (`VmaTable` also splits and grows at faults -
`brk`, stack growth and `MAP_FIXED` all insert descriptions after admission).

Until that lands, the measured state stands as above: the *body* chain is fallible,
the *table* is not, and a program that pushes the table into a full heap still stops
the machine at the door's insert rather than receiving `-ENOMEM`.

**The two numbers, measured (2026-11-20).** `size_of::<Vma>()` is **72** bytes
(`VmaKind` 32 - one `Arc` plus an index and a flag - `MapFlags` 1, `RangeFile` 24),
measured from a host test and then removed, since it printed rather than asserted.
A `BTreeMap` node holds at most 11 entries at B = 6, so the worst single insertion
step asks for 11 x (8-byte key + 72-byte value) + four child pointers + a length =
**920 bytes**; a probe of **1024** covers it with room for the allocator's own
metadata, and that arithmetic - rather than a guessed constant - is what the probe
should ask for.

The insertion points, enumerated: `src/sched/runtime/child_mm.rs:855`
(`map_anon`, an anonymous `mmap`), `:1024` (the file/object `mmap` arm), `:1652`
and `:1662` (`map_frames`, the eager exec/stack placement), and `:1806` (the fork
copy, which cannot exceed what the parent already held). `vma_lift_range` at
`:1544` is the odd one: it *removes* descriptions and answers a `Vec<Vma>` the
caller then re-inserts, so a split allocates too. Admission therefore has to be
checked at the two syscall doors (`mmap` and `brk`) plus the split path, not at
`vma_insert` alone - which is exactly why the probe belongs in the door whose
failure the caller can see, and not in the map.

Not yet written: the probe itself (`critical_section::with`, a raw
`alloc::alloc::alloc` of 1024 bytes, kept across the insert, then freed) and its
pin. The counterfactual is already built: the named-mapping probe
(`build/scratch/allocfail2/squeeze.c`) stops today's kernel at the door's insert.

**The room is taken before the insert (2026-11-20).** `mm::description_room()`
(`src/mm/heap.rs`) takes 1024 bytes with a raw `alloc::alloc::alloc` and answers
`None` when the machine cannot serve one more description; the block is held by an
`mm::DescriptionRoom` whose `Drop` frees it. The `mmap` door takes it immediately
after the `max_map_count` question (`src/syscall/linux/proc.rs:4426`) and holds it
until the call returns, so a refusal on that path is `-ENOMEM` - the answer Linux
gives when `kmem_cache_alloc(vm_area_cachep)` fails - instead of the heap ending the
machine. Both bare-metal targets build clean and the host suite is 836/0.

What this does **not** yet cover, and must before the item closes: `brk`,
`vma_lift_range`'s split-and-reinsert, and `map_frames` (the eager exec/stack
placement) still insert descriptions after admission, so a program that grows the
table through those doors reaches the same insert. The measurement that closes it
is the named-mapping probe already built (`build/scratch/allocfail2/squeeze.c`):
today it stops the kernel at the insert, and the item is done when the same probe
gets `ENOMEM` from `mmap` and the machine stays up.

**What the probe measured against the door (2026-11-20).** Same named-mapping probe,
same 1 GiB machine: `maps made: 20000`, `maps round bytes: 1700626` in all eight
rounds, `=== squeeze done, machine still alive ===`. One allocation did fail and
was *survived* - `mpos: heap exhausted: 4096 bytes (the machine stops here;
docs/notes/ 8.0.2)` - with no `allocation failed` line and no panic, i.e. the
caller reaped a null and carried on. So this run does not yet exercise the door's
`-ENOMEM` (the mappings fitted), and the 4096-byte refusal is a *different* site:
the heap is still tight enough that a small allocation fails, and that site's
caller already handles it. Making the door's answer measurable needs pressure that
lands on the `mmap` call itself rather than on the maps read - the next probe.

**A run that measured the wrong kernel, recorded so it is not mistaken for a
reading (2026-11-20).** The errno-reporting probe (`MMAP ERRNO:` on the first
refused mapping) was booted from an image built with `esp-refresh.sh` and *no*
loader argument, and it stopped exactly as the pre-`274bdc6` kernel does -
`maps made: 20000`, then `allocation failed: 1245184`. That signature is the one
measured on the kernel *before* the `Arc<str>` name change, so the image carried an
older loader payload: §7.9v's trap ("a booted measurement was taken with a kernel
the loader does not carry") in its usual shape. The rule this run earns: every
image built by hand must name the loader
(`bash build/imgcmd/esp-refresh.sh $IMG <loader>`) and the boot must show the
kernel-side line that proves which build it is, before any number from it is
written down. The door's `-ENOMEM` therefore still has no machine-level reading;
the probe and the image recipe are ready for the next attempt, and the numbers
above are not a measurement of the current kernel.

**The same probe, the named loader, and a stop that did not repeat (2026-11-20).**
Re-run with the loader named explicitly (`esp-refresh.sh $IMG $L`,
`target/x86_64-unknown-uefi/release/mpos-boot.efi`, 1 397 760 bytes, 17:59): the
image carried the current kernel, and the probe stopped again -
`maps made: 20000` then `allocation failed: 1245184 bytes aligned 8`. That is the
*kernel that survived the same probe eight rounds earlier* in this same session, so
the difference is not the build. Two readings follow, and neither is yet a
conclusion: the 1.2 MB refusal happens **before the first `maps round bytes:` line**,
i.e. on the way to the first read rather than inside the render (whose `Body` is
fallible and would answer `ENOMEM`), and it does not reproduce every boot - the
earlier run served 8 x 1.7 MB and finished with `machine still alive`.

The next probe is a bisection, not a bigger squeeze: run with the mapping loop only
(no maps read) to see whether the 1.2 MB site belongs to the read at all, then with
the read but no names, then with names. The `MMAP ERRNO` line the door should print
never appeared, so the door's `-ENOMEM` still has no machine-level reading either.

**Bisected: the stop is on the mapping path, not on the read (2026-11-20).** The
probe grew a `noread` switch that keeps the 20 000 mappings and the resident
children but never opens `maps`. Same named loader, same 1 GiB:

```
=== NOREAD START ===
maps made: 20000
mpos: allocation failed: 1245184 bytes aligned 8 (the machine stops here; docs/notes/ 8.0.5)
```

So the read path is exonerated - the `Body` render is fallible and this failure
happens with no read at all - and the 1.2 MB allocation belongs to the **mapping**
path, after the 20 000th description and before the probe's next line. That is the
VMA-table side, which is exactly where the door's reservation and the table's own
growth live; `MMAP ERRNO` was not printed, so the door's `-ENOMEM` still has no
reading and the failing site is not the door's probe either (the probe is 1024
bytes, and it would have answered `ENOMEM` before any 1.2 MB ask).

The next bisection is therefore on the mapping loop itself: fewer descriptors
(1 000 / 5 000 / 10 000) to find the step where the 1.2 MB ask appears, and a
version that prints each loop iteration's count so the failing index is known. A
1.2 MB single allocation at that point is a `Vec` whose capacity doubled - the
suspect is whatever collects descriptions for `fork`/`take_vmas`, not the table's
`BTreeMap` (which grows in 920-byte nodes).

**The index bisection did not reproduce it, so the instrument is wrong
(2026-11-20).** The probe grew a `MAP INDEX:` line every thousand mappings and ran
the same `noread` shape on the same image recipe: every index printed, `maps made:
20000`, and **no** `allocation failed` at all - the 1.2 MB ask that stopped two
previous boots did not happen this time. So the failure is state-dependent rather
than index-dependent: it appears only when the heap happens to be arranged one way
when the 20000th description is added (the resident children's timing and the slab's
run layout both move that arrangement), and a count bisection cannot name it.

The instrument that can is the allocator's own failure path: `KernelHeap::alloc`
already knows the requested size when it answers null, so print - beside the size -
the live heap figures (`heap_stats()`: live, cached, mapped) and the frames-free
counter at that moment. A 1.2 MB ask under a 282 KB heap can only be a slab-run
allocation for a new size class or a `MAX_LARGE` entry, and those two are
distinguishable from those numbers. Until that prints, this item's machine-level
answer is `ENOMEM`-or-nothing at the door and an unexplained stop on the mapping
path that does not reproduce.

**The refused ask, named (2026-11-20) - and it is not frames.** With the diagnostic
kernel, the same `noread` probe printed:

```
mpos: allocation asked for 4096 bytes, frames free 234047
MAP INDEX: 20000
maps made: 20000
mpos: allocation failed: 1245184 bytes aligned 8 (the machine stops here; docs/notes/ 8.0.5)
```

Two facts, and the first is the finding: the heap refused a **4096-byte** allocation
while the machine had **234 047 free frames** (914 MiB). So the stop was never the
frame allocator - `4 KiB` and `1.2 MiB` are both above the slab's largest class
(`MAX_CLASS = 11` = 2 KiB), which means both are **large** allocations, and the
`MAX_LARGE = 128` side table (`src/mm/heap.rs`) is what ran out. `note_ask` is
one-shot, so only the first refusal printed; the second ask - a `Vec`/`String`
doubling to 1 245 184 - aborted through `handle_alloc_error` instead of being refused,
which is why the machine stopped.

So the item this round was chasing is not a page shortage at all: it is a **fixed
128-entry table for every allocation over 2 KiB**, and a program that makes 129
simultaneous large allocations (a `maps` body, a large `Vec`, a screenshot buffer)
gets `large table full` with the machine's memory untouched. Linux has no such cap -
a `kmalloc` over the slab size goes straight to the page allocator, and its failure
mode is `ENOMEM`, not exhaustion. The fix is therefore in the heap's own shape
(chain more large entries, or take whole pages for them the way `kmalloc_large`
does), not in the mapping path; the `description_room` door stays as it is.

**Corrected the same round: the table is not the cause - order-9 contiguity is
(2026-11-20).** Re-reading `alloc_large` (`src/mm/heap.rs:220`) against the printed
line: the `MAX_LARGE` side table is consulted only for an **over-aligned** request
(`layout.align() > PAGE_SIZE`), and a plain 4 KiB or 1.2 MiB ask is served as its own
block with the order derived from the layout on free. So the `4096 bytes` line with
234 047 frames free is the *kunit* case's own `align 8192` refusal at boot (the one
that fills the table on purpose to test the refusal path, §8.0.3) - noise, not the
stop. The stop is the other line: `1245184` bytes is `order 9` (512 contiguous
pages, 2 MiB), and the earlier transcript already named it - `heap: no frames left
for order 9 (1245184 bytes requested)` - with 234 047 frames free. **The machine had
plenty of memory and no 2 MiB *contiguous* run left**: external fragmentation, not a
count and not a table.

Linux does not need order-9 contiguity to serve userspace bytes: a program's buffer
is a user page, and `kmalloc_large`'s order-9 ask only happens for the kernel's own
large objects, which Linux either avoids (`kvcalloc`, `vmalloc`) or serves through
high-order fallbacks with compaction. Our kernel's heap is built on the *direct map*,
so a 1.2 MiB block must be contiguous frames - which is exactly what a fragmented
machine cannot give.

Two honest directions, and the first is the one to try: (a) **stop asking the heap
for 1.2 MiB at all** - the failing asks in this session are all one caller's
`String`/`Vec` growth (a body read into memory), and chunking that caller removes the
order-9 ask entirely; (b) give the heap a kernel virtual range it can map arbitrary
frames into (a vmalloc), which is the general answer but a new VA allocator, not a
heap tweak. The named item is therefore "no large kernel allocation may require more
than order-3 contiguity", with the callers listed as they are found.

**Named at last: the descriptor table's `Vec` (2026-11-20).** Bisected with a
`maps_only` probe shape that keeps the 20 000 mappings and skips the files, the pipes
and the maps read: `=== MAPSONLY START === / maps made: 20000 / === MAPSONLY DONE ===`,
machine alive. So the 1.2 MB order-9 ask is **not** on the mapping path at all - it is
in the descriptor phase the previous shape still ran (60 000 `open`s), and the
arithmetic names it exactly: `FdTable`
(`src/vfs/file.rs:767`) holds `slots: Mutex<RefCell<Vec<Option<Arc<File>>>>>` and a
parallel `Vec<u32>` of flags. `Option<Arc<File>>` is 8 bytes, so a `Vec` at capacity
155 648 is 155 648 x 8 = **1 245 184** - the measured size, to the byte. A `Vec`
that large must be one contiguous block, so the heap asks for order 9 (2 MiB) and a
fragmented machine refuses.

Linux never asks that: its descriptor table is a multi-level (radix) tree, so
growing it allocates small nodes and never needs contiguity. That is the fix this
item earns - `FdTable` grows in chunks (a `Vec` of fixed-size blocks, or the
radix shape) instead of one flat `Vec` - and it is the second caller found this way
after the maps body, both of them "a `Vec` sized by something a program steers".

The rule to carry: **a kernel collection whose length a program steers must not be a
single flat `Vec`**, because its growth asks for contiguous frames and the answer to
a fragmented machine is a stop; chunk it, or index it like Linux does.

**The descriptor table asks before it grows (2026-11-20).** `FdTable` is still one
flat `Vec` - the radix refactor is the real fix - but its growth is now fallible:
`want_room` (`src/vfs/file.rs`) asks `try_reserve` for the next slot in both vectors
and answers `VfsError::NoMemory` when the machine says no, so a 60 000-descriptor
table that cannot get its next 1.2 MB block fails `open(2)` instead of stopping the
kernel through `handle_alloc_error` in the middle of a doubling. That is Linux's
honesty rule with our shape: the allocation is attempted and its failure is
answered; only the *contiguity* the flat table demands is still ours, and it is the
next item (a chunked or radix table removes it). Host suite 836/0, both bare-metal
targets clean, clippy/depgraph/fmt within the ratchet, full dual-arm gate exit 0.

**The counterfactual, at the machine level (2026-11-20).** Same probe, same 1 GiB,
same named loader, full shape (children, 20 000 mappings, 60 000 `open`s, pipes, then
eight maps reads):

```
maps made: 20000
files opened: 60000
pipes made: 8910
=== squeeze done, machine still alive ===
```

Where the boot before the descriptor change stopped at `allocation failed: 1245184`
right after `maps made: 20000`, this one **opens sixty thousand descriptors and keeps
running** - the fallible growth answered instead of the machine ending (the pipe
phase then stops for its own reason, a descriptor ceiling rather than memory). That
is the end-to-end reading §8.0.6 was missing: the chain from a `maps` body to the
descriptor table now either fits or is refused, and no user-reachable allocation in
this probe stops the machine.

Still named, and unchanged by this: `FdTable` is a flat `Vec`, so its *contiguity*
demand remains (a chunked table should serve 60 000 descriptors with no large ask at
all); `brk`, the VMA-split path and `map_frames` still insert descriptions after
admission; and §8.0.5's general remainder stands.

**And the phase after it refuses truthfully (2026-11-20).** The same boot, with the
probe taught to print why `pipe(2)` stopped: `PIPE ERRNO: 12` - `ENOMEM`. So after
sixty thousand descriptors and twenty thousand mappings, the machine's answer to the
next pipe is **Linux's answer**, and the machine keeps running. Nothing in this
probe stops it any more: every resource it can steer either fits or is refused with
the number Linux uses.

**What a chunked table has to keep (2026-11-20, the checklist for the refactor).**
`FdTable` (`src/vfs/file.rs`) is one flat `Vec<Option<Arc<File>>>` plus a parallel
`Vec<u32>` of flags; its growth is fallible now, but the *contiguity* demand remains
- sixty thousand descriptors wants a 1.2 MB block (order 9). A chunked or radix
table removes that demand. The methods below are the whole contract, and each has a
measured reason, so a refactor has to satisfy all of them:

- `install` - lowest free slot first (`slots.iter().position(Option::is_none)`), and
  a number at or past `nofile` is `EMFILE` (`VfsError::TooManyDescriptors`), not
  growth;
- `install_at_least` - the lowest free slot at or above `at`, leaving free slots
  below the floor alone (`fcntl(F_DUPFD)`);
- `install_at` - grow the described span up to `new` with `None` holes (`dup2`);
- `get` - a closed or absent number is `EBADF`, cloned out because a read may block;
- `close` - the slot becomes free, the description dies when the last fd naming it
  does;
- `take_all` - **returns** the descriptions (dropping one can wake a task inside a
  critical section) and clears the flags; a zombie keeps the table, not the files;
- `close_span(first, last)` - clamped to the table's high-water mark, returns rather
  than drops, and stops at the first free span's end;
- `slot_count` - the high-water mark, which `close_range(2)` needs as a bound;
- `select_clamp` - `slot_count().next_power_of_two().max(64)`, **never shrinking**,
  because Linux measured it not shrinking as descriptors close
  (`build/scratch/sel/`);
- `duplicate` - same numbering, same shared descriptions, same flags, copied whole;
- `open_files` - open entries only, in number order (`/proc/<pid>/fd`).

Until that lands, `want_room` answers `NoMemory` at the growth site, which is why
the 60 000-descriptor boot keeps running instead of stopping.

**The chunked table, measured (2026-11-20).** `FdTable` now describes its slots in
fixed blocks of 1024 (`FD_CHUNK`, `src/vfs/file.rs`): a block is 8 KiB of
`Option<Arc<File>>` and 4 KiB of flags - order 1 and order 0 - so no descriptor
growth ever asks for a contiguous run that grows with the table. The contract in the
checklist above still holds; the new pin is
`a_descriptor_table_crosses_its_blocks_without_losing_a_number` (2500 descriptors,
flags set and read past the first block, a `close_range` span crossing a boundary,
the high-water mark counting every block, lowest-first reuse after a `close`), and
the counterfactual reddens exactly it: with every block read from block 0 the test
fails `836 passed; 1 failed`, restored it is `837 passed; 0 failed`.

On the machine (1 GiB, same probe): where the fallible-but-flat table stopped the
pipe phase at `PIPE ERRNO: 12` after 8910 pipes, the chunked one makes **60 000
pipes** - `maps made: 20000 / files opened: 60000 / pipes made: 60000 /
=== squeeze done, machine still alive ===`. The next stop in that boot is a
different collection: `allocation failed: 2097152 bytes aligned 8` - a 2 MiB
contiguous ask, i.e. a flat `Vec` of 262 144 eight-byte entries, which is the next
item and not the descriptor table.

**The 2 MiB ask named: `take_all` collects a whole process's descriptors into one flat
`Vec` (2026-11-20, item 328).** The chunked table made 60 000 pipes, and the next stop
in the same boot was `allocation failed: 2097152 bytes aligned 8`. The arithmetic
names it: this probe's parent holds 60 000 files plus 120 000 pipe ends = 180 000
descriptors when it exits, and `FdTable::take_all` (`src/vfs/file.rs:940`) builds them
into one flat vector twice over - `open_entries()` returns
`Vec<(usize, Arc<File>)>` (16 bytes an entry) and then `take_all` collects those into
`Vec<Arc<File>>` (8 bytes an entry), whose doubling lands exactly on
`180 000 → 262 144 × 8 = 2 097 152`. So the rule the descriptor table just learned
applies to the *path that empties it*: a collector whose length a program steers must
not be one flat vector. The shape to build is Linux's: `exit_files` walks the table
and closes each descriptor, deferring the wake rather than gathering every `Arc` into
one buffer - `take_all`'s own doc already gives the reason it returns instead of
dropping, so the deferred-wake list is the part to redesign, not the policy.

**`take_all` hands the descriptors over in blocks - and the probe walks the whole way
through (2026-11-20).** `FdTable::take_all` answers a `FileBatch`
(`src/vfs/file.rs`: `Vec<Vec<Arc<File>>>`, at most 1024 descriptions a block, each
block `try_reserve`d), and the scheduler's release queue parks that batch, so a
process exiting with 180 000 descriptors asks for 8 KiB at a time instead of 2 MiB in
one piece. The pin is `take_all_hands_descriptors_over_in_blocks`: 2500 descriptors
come back as `[1024, 1024, 455]`, the count is exact, and the table is empty
afterwards.

The machine reading is the end of this thread: same 1 GiB, same probe
(`/t-squeeze 225 4 20000 60000`), the boot now walks the whole shape and prints

```
maps round bytes: 1700626   (x8)
=== squeeze done, machine still alive ===
```

with **no** `allocation failed` line at all. Twenty thousand mappings, sixty thousand
descriptors, sixty thousand pipes, eight reads of a 1.7 MB `maps` body, and then a
clean exit holding all of it - where the same probe four commits ago stopped at
`allocation failed: 1245184` immediately after the mapping loop.

### 8.0.7 The rule this section kept re-learning: a program-steered length must not be one flat buffer

Four times in one thread the machine stopped in the same shape, and each time the
caller was a collection whose length a program steers:

| where | the ask | why it was flat |
|---|---|---|
| `/proc/<pid>/maps` body | 608 KiB → 2.4 MB doubling | one `String` for the whole body |
| the mapping table it is built from | 2 490 368 | `Vec`/`BTreeMap` collected per read |
| the descriptor table's slots | 1 245 184 (order 9) | one `Vec` for every fd |
| `take_all` at exit | 2 097 152 | the whole process's descriptors in one `Vec` |

A flat buffer asks for one contiguous run, and the run grows with the program's
ambition - so on a fragmented machine the *contiguity* fails while gigabytes are
free. The answer every time was the same: make the growth fallible **and** stop
asking for one run - blocks (1024 slots, 8 KiB), walks instead of clones, shared
`Arc<str>` names, and fallible `try_reserve` at the door so the answer is `ENOMEM`
rather than a stop.

Two ways to find the next one, both cheap: the allocator now prints its own refusal
size and the frames that were left (`mpos: allocation asked for N bytes, frames free
M`, item 325), which names the doubling step exactly; and the size itself is an
arithmetic identity - `capacity × element size` - so `2097152` speaks: 262 144
pointers, or 2 MiB of something.

**Measured after this rule was written: the VMA table's ceiling is survivable.**
The next candidate was the mapping table's own descriptions - `map_frames` and
`Mm::vma_insert` insert a `Vma` into a `BTreeMap` inside the critical section,
after admission, and a `BTreeMap` has no fallible growth. A 1 GiB guest that mapped
up to the ceiling - 65 000 mappings, kept apart by alternating protections so the
table cannot merge them, the ceiling itself `/proc/sys/vm/max_map_count` = 65 530 -
answered `maps made: 65000` and `=== squeeze done, machine still alive ===` with no
allocation-failed line. So the count ceiling bounds the bytes well enough at this
size, and the VMA-side rewrite is a project rather than a defect to repair: what the
measurement removes is the reason to do it *now*. The rule still stands for a
collection whose length has no ceiling behind it.

What is left of §8.0's original item is the general refactor: every other
program-steerable collection in the kernel should get the same treatment where a
program can reach it, and `brk`, `vma_lift_range`'s split-and-reinsert and
`map_frames` still insert VMA descriptions after admission. §5's GPU/compositor
surface remains unmeasured.

### 8.0.8 A queued fatal signal's death names itself — diagnostic, LANDED (2026-11-20, item 328)

A page fault reports at its own door (`segfault at <addr> ip <rip> ... error <N>`), and a
trap reports its vector; a **queued** fatal signal has no such door. It is delivered where
the task next enters the kernel, and its default action ends the whole group through
`die_of_fatal_signal`, which until this landed printed nothing at all. Measured in a guest:
a desktop terminal died of `SIGSEGV` under Ctrl+C, and the only trace anywhere was the
shell's `Segmentation fault (core dumped)` — no line, no thread, no signal, so the report
could not be read back.

The line is one stack-buffered sentence, `mpos: <comm>[<pid>] died of signal <N>`, with
`, ending group <leader pid>` when the dying thread is not the group leader (the whole group
dies, so a reader looking for the process needs the leader's number). The number is the pid,
not the task-table slot: the fault line beside it names the pid, and two numbers for one death
cannot be matched up (`sched::pid_number_of`).. The name is the
`PR_SET_NAME` bytes when set, and the image's basename otherwise — the same fallback
`/proc/<pid>/status` takes. It must not allocate, so it is `mm::Line` over a 128-byte
buffer, printed through the `hal::kernel` seam (`Kernel::signal_death`) because `sched`
does not name `console` (the module graph says so, and the first draft tripped exactly
that rule).

Measured on the fixed kernel (`/t-death`, a static probe that calls `kill(getpid(),
SIGSEGV)` and then writes "survived"):

```
=== DEATHLINE START ===
probe start
mpos: t-death[17] died of signal 11
DEATH_RC=139
```

`DEATH_RC=139` is the parent's `WTERMSIG` reading back `SIGSEGV`, i.e. the process really
died of the signal it took. Pinned by the host test
`a_signal_death_line_names_the_thread_and_the_group` on `sched::signal::died_of_signal_line`
(exact bytes for a leader and for a thread of a group).

### 8.0.9 An overflowed stack is a fault the program's own handler receives — pin, LANDED (2026-11-20, item 329)

A guest report ended in `error 6` at `sp - 8` with `sp` on a page boundary, 8.24 MiB below
`0x4000_0000`: a `push` past the stack's ceiling. `USER_STACK_MAX` and the default
`RLIMIT_STACK` are both 8 MiB, so refusing growth there is Linux's own rule
(`resolve_stack_growth`, `src/sched/runtime/child_mm.rs:2038`, refuses past
`stack_top - stack_max`). What was *not* known is the half that matters to a Rust program:
once the stack is gone, does the fault reach the `SA_ONSTACK` handler the program installed
on a `sigaltstack` buffer?

Measured on Linux 7.2.11 (`build/scratch/overflow/o.c`, `ulimit -s 8192`):
`HANDLER sig=11 code=1 addr=0x7ffda16229ec depth=2021`, exit word 42 — the handler runs on
the alternate stack, `si_code` 1 (`SEGV_MAPERR`). The same probe in a guest reproduced it
(`HANDLER sig=11 code=1 addr=0x3f3dcf5c depth=2022`, `OVERFLOW_RC=42`), so the delivery
path — `sigaltstack` (the per-thread record), `SA_ONSTACK` (`on_alt` in
`src/syscall/linux/proc.rs:128`), `deliver_at_trap` — is right for the shape a crash handler
depends on.

Pinned by `user/tests/src/bin/t-stack-overflow.rs`: the child recurses 4 KiB frames past
1900 deep (8 MiB), the handler encodes `si_code`/address/depth in its exit word, and the
parent asserts every part. Green on the host and on both arms (`=== RUN t-stack-overflow` →
`=== PASS t-stack-overflow`, x86_64 345 user tests, aarch64 340).

**What this does not explain, on purpose:** a thread that never called `sigaltstack` gets the
other answer on both kernels — the handler cannot run on an exhausted stack, the second
fault kills it, and the parent reads `SIGSEGV`. That is the shape a `disk$0`-named worker
thread showed in the guest, and matching Linux there is the honest outcome.

### 8.0.10 A `maps` reader that parked under the address space's lock ended the machine (2026-11-21, item 330)

**Measured, by a shell command in the guest:** `grep … /proc/613/maps` printed one
`poll spin` line and then, before any output, the machine stopped:

```
KERNEL PANIC: panicked at src/sched/runtime/task.rs:4650:5:
a task switch was asked for inside a `with_table` closure: that closure must not park,
sleep or yield (see `with_table`'s doc, and `docs/notes/` 6.181 for the fault that did)
```

That is the worst shape this kernel can have: **a user program could end the machine by
reading a file**, and the file is one a monitor reads constantly.

**The cause was the fix three commits earlier.** `5c53758` stopped cloning the VMA table
for `maps` by walking it in place (`Mm::vma_for_each`) and letting the reader format each
line in the callback. But the callback asks the mapping's object two questions, and one
of them — `MappedObject::name_is_gone`, the ` (deleted)` test — reaches the filesystem,
and a filesystem read **parks on a block transfer** when the answer is not cached
(`docs/notes/` §10.5). The callback therefore ran a park inside `with_table` **and** inside
the address space's own `critical_section`, which is exactly the fault §6.181 exists for.
It did not fail deterministically: a warm inode cache answers without parking, which is
why the full dual-arm gate passed `5c53758` and a `grep` afterwards did not. That is also
why the earlier `t-maps-*` programs never caught it — their mappings' pages and metadata
were already in the cache from the same boot.

**The fix is a boundary, not a bigger lock:** `sched::vma_copy(pid)` takes the task table
only long enough to clone the address space's `Arc`, releases it, and then copies each
VMA's fields (`VmaCopy`: `start`, `end`, `prot`, `locked`, `name`, `object`, `offset`,
`shared`) out from under the space's lock with no caller code involved. `mapping_lines`
formats those records afterwards, where asking the object `identity` and `name_is_gone`
is legal and may park. No callback is handed to the walk any more, so the class of bug —
"the reader does its work under the lock" — is gone by construction rather than by care.

**The pin** is `t-maps-self`: it maps a file, reads its own `/proc/self/maps` twice, and
claims the machine survived and that the mapping has a line naming the file. The
counterfactual is the transcript above, taken from the shipped kernel of `5c53758`; the
program is not a deterministic red there because the murder needs a cache miss, and that
is recorded here rather than pretended away. What the program does pin is the whole path
a `maps` read takes — table walk, object identity, name formatting — twice in one boot.

**What it cost:** four boots of the guest and one panic reading that named the exact
`assert!` line, `src/sched/runtime/task.rs:4650`.
