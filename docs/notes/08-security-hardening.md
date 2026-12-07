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

(The two fixtures are `probe_oom.c` - a child that touches a growing
anonymous mapping - and `probe_oom_tmpfs.c` - the same for a
`/dev/shm` write and a `MAP_SHARED` touch -, both `gcc -O1 -static`.)

A cgroup whose `memory.max` is set but whose swap is not capped is not a memory
limit at all here: this host carries 4095 MB of swap, and with `MemoryMax=64M`
alone a child touched 512 MB and survived. With `MemorySwapMax=0` as well, Linux
7.2.11 answers:

    $ systemd-run --user --scope -q -p MemoryMax=64M -p MemorySwapMax=0 ./probe_oom
    parent: child killed by signal 9 (Killed)
    parent-after: touched 4 MB
    $ systemd-run --user --scope -q -p MemoryMax=64M -p MemorySwapMax=0 ./probe_oom_shm
    writer: 48 MB
    writer: 56 MB
    parent: child killed by 9 (Killed)

So the answers are one rule with two mechanisms, and only the second was
missing here: a **memory** that has run out ends the process that asked
(`WIFSIGNALED`/`WTERMSIG == 9`, the parent and every sibling carrying on and
mapping 4 MB afterwards), while a **mount's size** running out is `ENOSPC` -
which this kernel's `Usage` budget already answered. The tmpfs probes show the
memory limit arriving as the killer rather than as a refusal, in the writer and
in a `MAP_SHARED` touch alike (`map.out`: `mapper: 56 MB`, then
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

**The pin** is `user/tests/src/bin/mm/t-oom-kill.rs`: two re-executed fixtures touch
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
      (7.2, `probe-ptrace-nr.c`): a judged `getpid` stopped with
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
      `probe-seccomp-order.c`, three modes): a filter on `getpid` with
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
        `docs/notes/probes/probe-ptrace-cancel.c` and `probe-seccomp-cancel.c`), four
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

**Measured first, on Linux 7.2.11 as an ordinary user** (`probe.c/probe2.c/probe3.c`):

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

**Pin** `user/tests/src/bin/mm/t-secretmem.rs` (the gap gets its pin, per rule 6).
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
1185 tests (`secretmem-gate1.log`,
`secretmem-gate-a1.log`). Counterfactual: a temporary dispatch arm
`447 => 0` (the stub this repository's rules exist to forbid) — `CF-EXIT=1`,
`pass=229 fail=2 (231 built)`. `t-enosys` went red on its two claims
(`FAIL:  memfd_secret answers ENOSYS`, `FAIL:  memfd_secret asked a second time
still answers ENOSYS`), and `t-secretmem` fell into its *serving* branch because a
`0` return reads as "descriptor 0" (the descriptor is stdin), so its shape claims
went red (`FAIL:  the flags word is not a union of useful bits: 1 and 2 are
refused`, `FAIL:  the size is fixed once: the first ftruncate takes, the second is
EINVAL`). The arm was restored from `mod-secretmem.bak` in the same
job (`docs/uapi/` item 131; log `secretmem-cf.log`).

### R.8 (moved from ROADMAP's status board) — the allocator failure path, still open

8.0: **a userspace process could panic the kernel** — fixed for the case that was reproducing (a ramfs file grew as one `Vec`, and a 128 MiB contiguous `realloc` is an order the buddy allocator never serves), and tmpfs now has a byte budget answering `ENOSPC`; demand paging also took "maps too much" off the list, since a mapping is now an address space and backs nothing until it is touched.

**§8.0.1 (2026-10-30) took the fault path's half of "give the process something to lose instead of the kernel":** a fault that cannot get a frame now ends the whole thread group with `SIGKILL` - Linux's measured OOM answer - rather than being reported as `SIGSEGV`, and the 1024-frame reserve is what lets the death itself run. Still open, and these are the sentences that keep R.8 open: the **global allocator's** failure path is `panic!`, so a `Vec` grown on a user's behalf in any path other than demand paging still ends the machine; §8.0.1's own named residuals are the page-table frame a `try_map` may take inside the one-fault window, and aarch64's `Tables::frame` `expect` - which only the kernel's own plan reaches. **§8.0.2 (2026-10-30) turned that first sentence into a measured named gap rather than a patch**: Linux answers an accounted limit with `ENOMEM`/`ENOSPC` and unaccounted exhaustion with the OOM killer (both measured); a kill from inside `KernelHeap::alloc` was rejected because its null is reached under a caller's borrow and its death path allocates, so what landed is the death's own line (`mm::exhaustion_line`) and the doors that used to reach the panic are closed instead (items 136/139, §3.20, §3.21). The allocation failure itself still ends the machine, and that is what keeps R.8 open.

#### 8.0.2 The allocator's failure path is a named gap, and the measurement that says why — **named** (2026-10-30)

§8.0.1 took the fault path's half of R.8: a fault that cannot get a frame ends
the process with Linux's OOM `SIGKILL`. The other half — "the global allocator
still panics" — is where R.8 stays open, and this note records the measurement
that decided what to do about it, and the one thing landed (a legible death).

**Measured on Linux 7.2.11 first** (``):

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

Three probes say what it is not, each its own boot (`disk-flood.img`):

- **a repeating fault does not eat frames** - `flood2.c` ran a
  `SIGSEGV` handler that returns without repairing the page for 150 s, under a
  heartbeat: `hb 1..30 alive=yes`, no refusal, no panic. The 1 210 946-fault storm
  in §4af's boot is where the pressure was *noticed*, not where it came from. The
  loop is also slow - under 250 000 faults in 150 s, i.e. under ~1 700 a second.
- **a fault loop does not stall the machine** - same run. (The serial had gone
  silent because the shell was waiting on a foreground child. That is the second
  time in these notes silence was read as death; the heartbeat is the instrument
  that settles it.)
- **an exited process returns its frames** - `leak.c` forks a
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

**The measurement that shows it firing** (`squeeze5.sh`, 1 GiB
machine, `MEM=1024`, probe `squeeze.c`: four children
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
the correction rather than the story. `squeeze.c` makes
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
  `ESRCH`/`ENOENT` split for a zombie's `smaps_rollup`, `t.c`)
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

The way to keep it honest is to make the attempt a reservation: allocate one node's
worth from the global allocator with a raw `alloc::alloc::alloc` (never
`alloc_zeroed`, never anything that can abort - a null is the answer, not a panic),
keep that block until the insert has happened, then free it. **The exclusion has to
be cross-core** (`sync::spin::CsMutex`, `ARCHITECTURE.md` §7 R1), not a
`critical_section::with`: the critical section masks only this core's interrupts, so
on a machine running four cores a peer allocates out of the room between the probe
and the insert and the probe becomes advisory again - the shape this paragraph was
first written in, when the kernel was uniprocessor. Two numbers have to be measured
before the code is written: what one `Vma` plus its `BTreeMap` node actually costs
(today's `size_of::<Vma>()` and the map's `node` layout are both reachable from a
host test), and whether the mmap door is the only insertion point that matters
(`VmaTable` also splits and grows at faults - `brk`, stack growth and `MAP_FIXED`
all insert descriptions after admission).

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
(`squeeze.c`) stops today's kernel at the door's insert.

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
is the named-mapping probe already built (`squeeze.c`):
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
(the ESP refresh script: `$IMG` over the loader) and the boot must show the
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
  (``);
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

Measured on Linux 7.2.11 (`o.c`, `ulimit -s 8192`):
`HANDLER sig=11 code=1 addr=0x7ffda16229ec depth=2021`, exit word 42 — the handler runs on
the alternate stack, `si_code` 1 (`SEGV_MAPERR`). The same probe in a guest reproduced it
(`HANDLER sig=11 code=1 addr=0x3f3dcf5c depth=2022`, `OVERFLOW_RC=42`), so the delivery
path — `sigaltstack` (the per-thread record), `SA_ONSTACK` (`on_alt` in
`src/syscall/linux/proc.rs:128`), `deliver_at_trap` — is right for the shape a crash handler
depends on.

Pinned by `user/tests/src/bin/misc/t-stack-overflow.rs`: the child recurses 4 KiB frames past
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

    $ ./host-run.sh                           # headless weston + the guest's alacritty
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
`gtrace.c` with `gtrace-guest-alacritty.sh` and
`gtrace-host-alacritty.sh` (rebuild: `musl-gcc -static -O1 -o gtrace
gtrace.c`), and the clock probes as `clockjump.c` with
`alac-steady.sh` and `alac-delay.sh`. Exercising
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
guest under its own compositor (`alac-wd2.sh`, log
`wd-host.log` for the host side). A line-for-line diff is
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
(`gtrace.c`): a hex printer that "skips leading zeros" skips **every**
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
    bash esp-refresh.sh <img> \
      build/uefi-target/x86_64-unknown-uefi/release/mpos-boot.efi

### 8.0.15 A private mapping of a frame-backed object was a second name for it (2026-11-22, item 335)

Item 333's remaining reading was "the app's object graph is silently corrupted
into a cycle", and the sharpest way a kernel corrupts one is **aliasing**: two
mappings that should be independent sharing physical memory. The probe written
for it (`a.c`, `ALIAS` lines) makes four claims, each a form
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

`user/tests/src/bin/mm/t-mmap-memfd-private.rs` asserts the fourth probe's claims
through the descriptor (`pread`) as well as through the two mappings, so the
object's own bytes are read by a door no mapping shares. It is in the default
sweep on both machines.

The counterfactual is measured, not argued: the same test binary on the
**pre-fix** kernel (`disk-privold.img`) printed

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
  not. Measured on Linux 7.3.4 (`pk.c`): a tracer that writes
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

**Linux's contract, measured on 7.3.4** (`dr2.c`, and the shape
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
image built from the tree before the change (`disk-hwold.img`:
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

A note on the environment: the 4 GiB image rebuild removed ``, so
this round's harness copies and probe images were rebuilt from scratch
(`img-command-boot-2d.sh`, `esp-replace.py` for the loader)
rather than reused.

**The second and third defects: a never-connected socket is not readable, and
`EPOLLET`'s edge is an arrival, not a difference between two scans.** Once the
connect was served the download still stalled - `0: error decoding response body`
/ `2: operation timed out` - with the server's last byte retransmitted against
our zero window. Three readings closed it:

1. A socket that has **never connected** is in `tcp::State::Closed`, which was in
   `closing`, so it reported `read: true` and `epoll` published `EPOLLIN` for a
   socket nobody could read yet. Linux answers that state
   `EPOLLOUT|EPOLLHUP` (`0x14`), measured with `ep7.c`:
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
(`e.c`: four concurrent `execv`s of the guest's 21 753 664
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
probe (`e.c`) times `execv` of a binary and its own exit,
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

**And the instrument itself took the screen away (fixed 2026-12-04).** Both
`frame_changed` and `frame_rsp_changed` called
`crate::hal::kernel::force_serial()` before printing, on the reasoning that a
report nobody sees is no report. But a **trap-door signal delivery** moves those
two words *on purpose* - `rip` to the handler, `rsp` down by one `rt_sigframe`
(`0x3c0` here) - so every `SIGCHLD` delivered on a timer tick fired both
diagnostics, and `force_serial` put the console backend back on the wire for
good: `console::grids_live()` (`gpu_mode() || GRIDS_LIVE`) then answered false
and `paint_grids_if_live` stopped feeding the grid, so a `--mode mirror` boot
kept every later byte on the serial wire while the framebuffer window froze on
the last line painted before the flip. Measured on the guest with a raw-COM1
heartbeat inside `paint_grids_if_live`: `DBG grid n=32 len=2 live=true active=1`
then `n=64 live=false`, `n=96 live=false`, with no `paint_vc_if_live` call at
all - and `Alt+F2` switching consoles from the serial side changed nothing on
screen, because the backend, not the active console, was wrong. Four cores made
it reproducible because the extra cores deliver the tick more often with a
pending `SIGCHLD`; one core rarely lands one.

The fix separates the two questions. `deliver_at_trap` records the exact frame it
planted (`sched::delivery::note_planted(ip, sp)`, read through
`hal::kernel::planted_trap_ip/sp`), and the stub returns **silently** when the
change equals that record; and neither diagnostic calls `force_serial` any more,
because neither is fatal - the panic report that follows a genuine jump-to-zero
still pulls the console back (`force_serial` in `rust_trap_kernel`/`fatal`).
Verified: a `--mode mirror` boot now shows `live=true` at every heartbeat through
`mpos login:`, no `timer frame ... changed` line at all, and the window follows
the boot. Pin: the host test `a_planted_frame_is_remembered_word_for_word` in
`sched::delivery`, whose counterfactual is the measured `live=false` run above.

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
(`r.c/s.c`) on the image's own copy of that tree, and one of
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
every record's `d_reclen`/name against what was there before (`rmerr`
is the harness). It is not assumed here.

**That hypothesis is now measured and excluded** (`d.c`: raw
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
(`paint.img`: `rust_timer` paints `sp-0x40..sp-0x600` with `0x5a` at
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

### 8.0.23 The second machine's debug registers: the same watchpoint, an arm-shaped ABI (2026-12-01, item 435)

§8.0.18 closed the debug-register ABI on the first machine and left the second
one a named gap: its port had a **no-op** `DebugAccess` (enough to compile), no
`PTRACE_GETREGSET`/`SETREGSET` arm for debug state, and `t-hwbreakpoint` in its
`gaps` group. Linux arm64's shape is not x86_64's: the state is a
`struct user_hwdebug_state { __u32 dbg_info; __u32 pad; struct { __u64 addr;
__u32 ctrl; __u32 pad; } dbg_regs[16]; }`, handed over as an `NT_PRSTATUS`-style
regset named `NT_ARM_HW_WATCH` (0x403) / `NT_ARM_HW_BREAK` (0x402) through
`PTRACE_GETREGSET`/`SETREGSET` rather than the `user` area's `u_debugreg`.

**What landed.** `crate::hal::DebugRegs` carries the two machines' shapes in one
record: x86_64's `address`/`status`/`control`, and (cfg'd) `watch_address`/
`watch_control`/`break_control` for the four arm watch/break slots. `armed()`
asks each machine's own enable bit. The aarch64 `load_debug_regs` writes
`DBGBVR0..3`/`DBGBCR0..3` and `DBGWVR0..3`/`DBGWCR0..3`, then sets
**`MDSCR_EL1.MDE`**. That bit is the one worth recording: it is bit **15**, and
bit 0 is `SS` (single step) - arming bit 0 instead put every task with debug
registers into software-step mode and left the watchpoints dead (the first cut
of this change did exactly that, measured). A `FaultKind::HwBreakpoint` row was
added (`TRAP_HWBKPT = 4`, `si_addr` = the watched address, matching Linux arm64's
`debug_exception` → `force_sig_fault(SIGTRAP, TRAP_HWBKPT, far)`), and
`el0_sync` gained `EC_HW_BREAK_LOWER` (0x30) and `EC_WATCH_LOWER` (0x34) arms
(plus their same-EL twins) that park a traced task or signal an untraced one.
`sync_debug_regs()` is now called on the way back to code from both doors the
second machine has - `Contexts::resume` and the top of `el0_sync` - so the slots
are loaded exactly where x86_64's trap/syscall returns load them.

**The pin, and the machine.** `t-hwbreakpoint` now builds an aarch64 half:
`GETREGSET` reports `dbg_info >> 8` slots, `SETREGSET` writes slot 0 as
`DBGWCR0 = ENABLE | EL0 | store | BAS(4)`, `GETREGSET` reads it back slot for
slot, then the child's store is awaited. **QEMU's TCG does not raise an aarch64
debug-register watchpoint** - measured 2026-12-01: with the slot loaded (the
kernel's own print named the tracee) the store ran to completion. So the guest
half prints a note and the machine-independent pin is the ABI round-trip
(`GET` after `SET`), which answers `EINVAL` before this change; the kernel's
`si_code`/signal row is pinned by the host test
`a_hardware_watchpoint_names_the_watched_address`. This is the same honest shape
`t-trap-signal` uses for `#AC` under TCG: the claim the machine cannot exercise
is recorded, not pretended.

**Cost and the gap that remains.** One atomic compare per return to user mode
(the same cache §8.0.18 uses); the slot writes happen only when the owning task
changes. `t-hwbreakpoint` leaves the second machine's `gaps` group. The rows the
emulator cannot exercise are named here; a KVM or real-hardware run would be
what turns the round-trip pin into the stop pin. The two architectural
differences stay: `t-arch-prctl` and `t-exec-rdx`.
