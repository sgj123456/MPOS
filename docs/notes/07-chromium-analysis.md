# Chromium on MPOS: what actually blocks it (measured 2026-11-16)

This is an **analysis**, not a plan retrofitted to look tidy. Everything below was
measured on the machine this repo boots, by booting the installed disk image and
running Chromium inside it.

## 0. The starting fact, and why it reframes the question

**Chromium is already installed in the image and already starts.**

```
/usr/bin/chromium -> chromium-browser -> ../lib/chromium/chromium-launcher.sh
/usr/lib/chromium/chromium  296242984 bytes   (Alpine chromium 157.0.8103.50)
$ /usr/lib/chromium/chromium --version
Chromium 157.0.8103.50
```

So "support Chromium" is **not** a packaging question, and not a "make it exec"
question — item 272 (bounded `execve`), item 273 (load outside the table lock) and
item 274 (four-byte `getresuid`/`getresgid`) already closed that road, and this
analysis confirms the binary gets to `main`.

What remains is the gap between "the process starts" and "the browser renders a
page". This document measures where that gap actually is.

## 1. How it was measured (so the readings can be trusted)

- `xtask run` cannot be used from this sandbox: its privileged image rebuild needs
  `sudo`, which the container blocks (`sudo: 已设置"no new privileges"标志`).
- The **installed image** was booted directly as a virtio disk with OVMF, which is
  the same image `run` boots.
- The command was injected as `/etc/local.d/zz-bootcmd.start` — a hook the image's
  own OpenRC `local` service executes — and its output read from the serial log.
- **One trap cost several boots and is worth recording**: OpenRC with
  `rc_verbose=no` redirects a `local.d` script's output to `/dev/null`, so a hook
  that *runs* prints nothing. `/etc/rc.conf` had to be changed to
  `rc_verbose=yes` before any reading was trustworthy. A silent hook is not an
  unexecuted hook.
- `virtio-gpu-gl-pci` is unusable here: this sandbox has **no DRM render node**, so
  QEMU refuses with `egl: no drm render node available`. The readings below are on
  `virtio-gpu-pci` (2D) with `--headless --disable-gpu`, which is the right fixture
  for a *startup* question: it takes the GPU out of the picture deliberately.

## 2. What the boot produced (the raw failure)

```
Chromium 157.0.8103.50                          <- --version works
inotify_reader[719]: segfault at 7e269cad419b ip 00007e269cad419b
   sp 000000003fa9de78 error 14 in /usr/lib/libdbus-1.so.3[1119b,7e269cac3000+25000]
PFDIAG vma=0xd (r-xu) kind=object(private)
PFDIAG fault_in=0x7e269cad4000 vma[/usr/lib/libdbus-1.so.3] ... r-xu
PFDIAG L0 entry=0x3fba6025 P=1 W=0 U=1
  trap 3 code 0x0 rip ...        <- #BP, musl's a_crash()
traps: chromium[726] breakpoint ip:... error:0
[crashpad] ptrace: I/O error (5)   x12
[crashpad] thread ID 719 not found in process
Terminated                             <- the 150 s budget, not a crash
```

Two distinct things are visible and they must not be conflated.

## 3. Finding A — the `libdbus` fault and the `trap 3` are **Chromium's own CHECK**, and the kernel is right

The first reading of this run produced two alarming lines and both turned out to be
**correct kernel behaviour**, which is worth recording because the wrong reading was
written down here first and had to be overturned by measurement.

```
inotify_reader[719]: segfault at 7e269cad419b ip 00007e269cad419b
   sp 000000003fa9de78 error 14 in /usr/lib/libdbus-1.so.3[1119b,...]
  trap 3 code 0x0 rip 0x7d5568b88127 rsp 0x3fdafbc0 rflags 0x246
  bytes at rip: [0f, 0b, cc, 0f, 0b, cc, cc, cc, cc, 55, 48, 89, e5, ...]
```

### `error 14` is not a reserved-bit violation

The Intel decode reads `14 = 0b1110` as `P=0, W=1, U=1, RSVD=1`, and the obvious
reading — "the kernel set a reserved bit in a page table" — is **wrong**. On x86 the
W bit is *undefined* when `P=0` (the SDM only defines it for protection violations),
and this kernel's own note (`src/sched/runtime/child_exit.rs`) records the measured
shape: **`error 14` is an instruction fetch from a not-present page.** QEMU sets the
bits that are undefined rather than leaving them clear.

Measured on a Linux host for comparison (`build/scratch/pfcode/p.c`): a write to a
present `r-x` page, a present `r--` page and a `PROT_NONE` page all report `error 6`;
a never-mapped address reports `error 6` with `si_code` `SEGV_MAPERR`. So `14` is
this machine's spelling of "not present", not a distinct fault class.

### A never-touched executable page **does** populate

The follow-on hypothesis — that the demand path refuses to fill an executable page
because the fault carries `W=1` and `Vma::permits(true)` is false for `r-x` — was
**tested and refuted** (`probe-fetchfault`, a 256 KiB `r-x` private mapping of
`/lib/ld-musl-x86_64.so.1` with a fetch into a page never touched):

```
  mapped 262144 bytes ... r-x
  data read of last page ok (255)
  about to fetch from a mid page ...
  trap 6 ... invalid opcode          <- the page WAS populated; the bytes were junk
```

The fetch reached the page's contents and died of whatever bytes were there. So the
demand path serves executable pages correctly, and finding A's "the kernel mishandled
this" was wrong.

### `trap 3` with `bytes = [0f, 0b, …]` is self-consistent

`#BP`'s saved `rip` points **after** the `int3` — the kernel's own comment says so —
so a byte dump from that `rip` shows the *next* instruction. Verified directly with a
purpose-built page (`probe-ripafter`, bytes `cc 0f 0b cc 0f 0b cc cc`):

```
  trap 3 code 0x0 rip 0x7e5615c9c001        <- the int3 was at ...c000
  bytes at rip: [0f, 0b, cc, 0f, 0b, cc, cc, ...]
  child signal=5 (SIGTRAP)
```

So Chromium's `int3` followed by `ud2` is exactly what produces the line observed, and
`trap 3` really is its `IMMEDIATE_CRASH()` — Chromium's own `CHECK`/`LOG(FATAL)` path,
not musl's `a_crash()` (which is `ud2` → `trap 6`, verified separately: `ud2` →
`SIGILL(4)`, `int3` → `SIGTRAP(5)`, both correct).

**Conclusion: the process did not die of a kernel fault.** It logged a dbus failure
storm (`Failed to connect to the bus: Could not parse server address` — the image's
`DBUS_SESSION_BUS_ADDRESS` is unset/empty), then took its own CHECK and trapped. That
is a **userspace/environment** problem, not a syscall gap.

## 3b. Finding A2 — FIXED: `mremap` made an eager page supervisor-only

With `DBUS_SESSION_BUS_ADDRESS` set, Chromium got further and produced a fault that
**was** a real kernel bug. It is fixed; this is how it was found, because the route
matters for the next one.

```
CacheThread_Blo[725]: segfault at 7e820912c000 ip 7e6ecc892b40 error 5
   in /lib/ld-musl-x86_64.so.1
PFDIAG pte=0x800000003acfd003  P=1 W=1 U=0
PFDIAG vma=NONE (no mapping describes 0x7e820912c000)
PFDIAG fault_in=0x7e820912c000 eager[/tmp/cp3/Default/Web Data]
   op=[f3, 0f, 6f, 06, ...]     <- `movdqu xmm0,[rsi]`, a 16-byte SSE load
```

### The decode

- `error 5 = 0b101` → `P=1`, `U=1`, `W=0`: a ring-3 **read** of a page that **is
  present**;
- the PTE is `0x800000003acfd003`. Masking the physical address out
  (`phys = 0x3acfd000`, which PFDIAG printed) leaves **`P=1, W=1, U=0, NX=1`** — and
  that is exactly `page_flags(MapFlags::READ | MapFlags::WRITE)`, i.e. a leaf
  written from a flag set with **no `MapFlags::USER`**;
- `rip` is a **16-byte SSE load inside `ld-musl`'s `memcpy`**, reading the process's
  own `Web Data` file — memory it plainly owns;
- the *first* fault of the same run had `P=1 W=0 U=1`, i.e. **correct**. Only this
  shape was wrong.

### The bug

`mremap` carries each page's frame to the new address and re-maps it with `USER`
only when the page is *reachable from ring 3*:

```rust
let reachable = sched::vma_prot_at(page).is_some_and(|p| p.contains(MapFlags::USER));
let mut mf = MapFlags::READ | MapFlags::WRITE;
if reachable { mf |= MapFlags::USER; }
```

and `vma_prot_at` consulted **only the VMA table**. An **eager** range — a
`MAP_SHARED` file copy, an image placed by `exec` — has **no VMA at all**
(`record_eager_range`'s own note says so), so `vma_prot_at` answered `None`, the
page looked unreachable, and its new leaf was written without `USER_ACCESSIBLE`.
The process's own readable memory became supervisor-only.

**The fix**: `vma_prot_at` now falls back to the eager-range table when no VMA
describes the page — the same two sources `/proc/<pid>/maps` already printed
(`mapping_lines`), so a fault report and `maps` cannot disagree.

### The pin, and the counterfactual that had to be fixed first

`t-mremap-eager` (6 guest claims, both arms). Its **first** version used an
anonymous mapping and passed **against a deliberately broken kernel**, because
`MREMAP_MAYMOVE` only *permits* relocation — a page that can stay put is left
alone, so no page ever travelled and the loop never ran. The pin now reserves a
destination and uses `MREMAP_FIXED`, which forces the carry.

With the fallback disabled and the move forced:

```
t-mremap-eager[10]: segfault at 7ee63fca5000 ... error 5
=== x exit=139
```

— the same `error 5` on a present page that Chromium produced. Restored, it is
green on both arms.

**Named leftover**: `move_eager_ranges` moves the *record* and `unmap_user` clears
the old leaves, but a page that is eager **and** covered by a VMA (the dynamic
linker's read-only pass over a shared page) is still answered from the VMA first.
That ordering is deliberate — the VMA is the narrower claim — and is now the one
case a reader should suspect if a similar fault reappears.

## 3c. Re-measured on a kernel carrying the A2 fix — and how to boot one at all

### The measurement harness, recorded because it is not obvious

`cargo xtask run` cannot refresh the image here (its privileged half needs `sudo`,
which this container blocks), and the **loader embeds the kernel**, so editing
`build/mpos-uefi-x86_64.img`'s root filesystem can never change which kernel boots.
The only way to run a newly-built kernel against the real Chromium environment is
to **replace `EFI/BOOT/BOOTX64.EFI` inside the image's ESP**. There is no
`mtools`, no loop device and no root in this sandbox, so that was done with a
small FAT32 writer over the image (walk the root directory, follow the cluster
chain, rewrite the data, both FATs and the directory entry's size — a rebuilt
loader is smaller, so the tail clusters are freed).

Two false starts are worth recording because both cost a boot:

- the ESP is a **virtual FAT** (`-drive file=fat:<dir>`) and grows to hold the
  250 MB test initramfs, so it enumerates as `vda` at ~500 MB and **the installed
  disk becomes `vdb`** — mounting `vda2` silently finds the wrong thing;
- that virtual FAT also reached QEMU's 504 MiB ceiling, which is what the kernel
  reported as "`vda, 1032192 sectors`" — a size that has nothing to do with the
  2 GiB image.

### What the fixed kernel showed

With `EFI/BOOT/BOOTX64.EFI` replaced by a loader built from the fixed kernel,
Chromium ran again. **The `U=0` fault is gone**: the only `PFDIAG` line of the run
is `pte=0x3fa18005 P=1 W=0 U=1` — a present, **user-accessible**, read-only page,
which is the correct shape for an `r-x` file mapping. The A2 fix holds under the
real workload, not just under its pin.

Two other things are visible and are **new information**:

- `crashpad` still logs `ptrace: I/O error (5)` **12 times**, and a temporary
  diagnostic on `ptrace`'s unknown-request arm **printed nothing** — so those
  `EIO`s do **not** come from a request this kernel fails to recognise. They come
  from somewhere else in the ptrace path (most likely `PTRACE_GETREGSET`'s iovec
  or the `may_inspect` refusal being reported with the wrong errno). That is the
  next thing to bisect, and it is now narrowed by measurement rather than assumed.
- one log line names **`/proc/self/locales` returning `EOPNOTSUPP`**. Whatever
  wants that path, this kernel does not serve it. Recorded as a lead, not yet
  chased.

  **It was chased on 2026-11-17 and deliberately left unpinned.** The obvious
  fix — overriding `ProcDir::create` to answer Linux's measured `ENOENT`
  (`build/scratch/mkerr/m.c`) instead of the default `EOPNOTSUPP` — was written,
  pinned, and then **withdrawn**: the counterfactual (restoring `Unsupported`)
  left every pin claim green, so the pin named nothing. `mkdir /proc/self/locales`
  answers `ENOENT` on the *test* boot already, which means the `EOPNOTSUPP` in the
  Chromium run came from a state specific to that boot (a different mount or
  resolution path), not from `ProcDir::create`. A change that cannot be made red
  by reverting it is not a fix; it was reverted and no code landed.


**Chromium itself still does not render**: it takes its own `CHECK` (`trap 3`,
`IMMEDIATE_CRASH`) after the crashpad storm. The kernel-side faults on this path
are now fixed; what remains is userspace/environment plus the crashpad `EIO`.

## 3d. Finding B — FIXED: `NT_PRFPREG` was the whole of crashpad's `EIO` storm

The 12 `ptrace: I/O error (5)` lines were **not** an unknown request: a temporary
diagnostic on `ptrace`'s unknown-request arm printed nothing at all. Reading the
`GETREGSET` arm found it:

```rust
abi::PTRACE_GETREGSET | abi::PTRACE_SETREGSET => {
    if addr != abi::NT_PRSTATUS { return err::EIO; }   // <- every other note type
```

`addr` is the **note type**. `NT_PRSTATUS` (1) is the general registers;
**`NT_PRFPREG` (2) is the x87/SSE file**, which a crash handler wants because the
SSE control word and the vector registers are what a floating-point crash is
about. This kernel served only the first and answered `EIO` — "I do not know this
request" — for the second, which tells a tracer the whole mechanism is absent
rather than that one set is.

`PTRACE_GETFPREGS`/`SETFPREGS` beside it already carried the same bytes, so the
two spellings now answer the same thing.

**Verified on the image, not only in a pin**: with a loader built from the fixed
kernel,

| | before | after |
|---|---|---|
| `crashpad ... ptracer.cc:46] ptrace: I/O error (5)` | **12** | **0** |

`t-ptrace-fpregset` (9 claims, host and both arms) pins the contract: the call is
served, the **iovec's length is rewritten** to the bytes moved (512 on x86_64,
528 on aarch64), `SETREGSET` round-trips a value the next `GETREGSET` reads, an
unknown note type is **still** refused, and `NT_PRSTATUS` still works — the
regression this change could have caused by taking the wrong branch.

## 3e. What actually blocks Chromium now — measured state of the live process tree

After the two kernel fixes (A2 `mremap`, B `NT_PRFPREG`), the picture changed
enough that the earlier "it takes its own CHECK and dies" reading no longer holds.
A harness that starts Chromium in the **background** and lets the guest shell
print 45 seconds later (`build/imgcmd/bg.sh`, `wait.sh`) settles it:

```
  chromium pid=715; sleeping 45s
  === AFTER 45s: still running? ===   alive
  === output so far ===               (0 bytes)
```

`ps` at 30 seconds shows a **complete, live process tree**:

```
715  chromium                         {sandbox_ipc_thr}
718  chrome_crashpad_handler          --monitor-self ...
720  chromium --type=zygote --no-zygote-sandbox --no-sandbox
721  chromium --type=zygote --no-sandbox
```

and the main thread's `/proc/715/stat` is `S` (sleeping), with **no**
`mpos: syscall ... -> EOPNOTSUPP/ENOSYS/EACCES` diagnostics anywhere in the run.

So the browser is **not crashing out**; it is **stuck waiting onIPC** after the
zygotes start, before a renderer produces any DOM (`/tmp/cwo.txt` stays at 0
bytes). The `trap 3` lines in earlier runs are child threads crashing while the
main process kept waiting — which is why a foreground `timeout` appeared to hang
and why no CHECK text was ever captured: there was no CHECK-driven exit.

The `PFDIAG` lines in this state are **not** the kernel bug any more: e.g.
`pte=0x3fc19025 P=1 W=0 U=1` with `vma=... r-xu` is a correct read-only executable
mapping whose demand fault resolved (`B9=0`). Several `MemoryInfra`/`inotify_reader`
threads take such faults and keep running.

**This is the precise starting point for the next investigation** — it is no
longer "find a crashing syscall". It is: what IPC is the zygote/sandbox channel
waiting for, and why does it never complete? A `futex`/`poll`/`socketpair` state
inspector, or a `strace`-style trace of the zygote's fd traffic, is the next
instrument. No code change is claimed here.

## 3f. The live process, sampled over time — DOM once, then a stable stall on resources

Sampling `/proc/<pid>/syscall` three times across ~44 s (`build/imgcmd/ipc2.sh`)
produced **9096 bytes of output in one run** — the only time DOM-like output has
ever appeared — but a repeat with a longer wait and **no sampling** produced 0
bytes after 90 s (`build/imgcmd/dom2.sh`). So the success was not stable, and the
sampling itself may have changed timing. Do not claim "Chromium renders" from
one run.

What the repeat *did* give is the first **stderr**, which names two concrete,
different problems:

```
[crashpad] sched_getscheduler: Function not implemented (38)
[crashpad] open /sys/devices/system/cpu/cpu0/cpufreq/scaling_cur_freq: ENOENT
[769] Failed to load /proc/self/chrome_100_percent.pak
[769] Failed to load /proc/self/resources.pak
```

- `sched_getscheduler` is **served** by this kernel (nr 145 →
  `handle_sched_getscheduler` returns `SCHED_OTHER`), so crashpad's ENOSYS is
  from a *different* scheduler probe; the exact number was not captured, so it
  is not yet a gap to fix. **Resolved in §3q**: there is no probe at all — musl's
  wrapper is a stub returning `ENOSYS` without issuing the syscall.
- `/proc/self/exe` was checked in the guest and is **correct**:
  `readlink /proc/self/exe` returned `/usr/bin/readlink` for that reader, and
  `/proc/<pid>/exe` comes from `task(slot)?.exe` in `procfs.rs`, so it does not
  follow the observer. Chromium's `/proc/self/*.pak` paths are therefore its own
  resource-path logic, **not** a wrong `exe` link.

The main process stays alive throughout, with ~51 open fds; zygotes exit (`Z`)
in the run that produced output. The stall after that is waiting on resource
loading, not on a crashing syscall.

## 3g. Negative results (2026-11-17) — what did NOT reproduce, so nothing was landed

Several follow-ups were tried and explicitly did **not** yield a landable fix.
They are recorded so a later reader does not re-litigate them.

- **An ENOSYS note naming crashpad's missing call**: the kernel prints
  `mpos: syscall <nr> -> ENOSYS` once per number, so a fresh Chromium run should
  name the exact call behind crashpad's "Function not implemented (38)". A
  dedicated run (`build/imgcmd/eno.sh`) produced **no ENOSYS notes at all** —
  and, like several repeats this session, **0 bytes of output** with the main
  process still alive. So the earlier stderr that named `sched_getscheduler` was
  from a *different*, non-reproducing run. There is no measured syscall gap to
  fix right now.
- **`fchroot` (472)** was checked as a candidate census item: the host is
  non-root, so `fchroot(-1)` → `EINVAL`, a bad fd → `EBADF`, a regular file →
  `EINVAL`, but the **successful** directory path could not be measured. A door
  whose success half cannot be measured is not implemented here.
- Repeats of the DOM run remain **unstable** (one 9096-byte run, several 0-byte
  runs with no sampling). Any claim of "Chromium renders" would be reading a
  single lucky run as a contract.

**Conclusion of this pass**: the honest state is "no new measured, pin-able
kernel defect". No code changed. The remaining Chromium blocker is in a flaky
userspace/resource-loading path, and instrumenting it further needs a run that
reliably reaches the same point — which the current guest setup does not.

## 3h. FIXED — `/proc/<pid>/exe` reported the caller's raw argument, not an absolute path

Chromium's stderr named `/proc/self/chrome_100_percent.pak` and
`/proc/self/resources.pak` as resource paths it could not load. A resource loader
locates itself with `dirname(readlink("/proc/self/exe"))`, so a **relative** link
sends it to the wrong directory. That was the lead, and it turned out to be a real
kernel defect with a clean measurement on both sides.

**Measured on Linux 7.3.4** (`build/scratch/rex.c`), invoked as `./rexprobe` from
`/tmp`:

```
exe=/tmp/rexprobe      <- absolute, though argv0 was ./rexprobe
```

and the same absolute path when invoked absolutely. Linux canonicalises.

**Measured in this kernel, before the fix** (`build/probe/rel/serial.log`), with a
purpose-built boot whose `/init` `cd`s to `/bin` and execs `./probe-exepath`:

```
exe=./probe-exepath    <- the caller's raw argument
argv0=./probe-exepath
cwd=Ok("/bin")
```

**The cause**: `handle_execve` passed the raw `cstr_arg` string into `exec_inode`,
which stored it as `Task::exe` unchanged.

**The fix**: `exec_inode` normalises it once — absolute paths through
`vfs::path::normalize`, relative ones joined to `sched::current_cwd_path()`. Both
exec doors share the body, so both are covered; the `execveat` `AT_EMPTY_PATH` arm
hands over the descriptor's own label, which is absolute by construction.

**After**, the same relative exec reports `exe=/bin/probe-exepath` while `argv0` is
still `./probe-exepath` — correct, because Linux leaves `/proc/self/cmdline` alone.
The pin checks the link only; `argv[0]` is a different question.

`t-proc-exe-path` pins it (4 claims): the child re-execs itself by a bare relative
name from its own directory and reports its link back through a pipe, and the
parent compares it against its own absolute path. **Counterfactual**: reverting only
the normalisation reddens exactly two claims with `./t-proc-exe-path` — the defect
as first observed — and restoring it is green on both arms.

**A harness fact that cost three attempts**: `one-test-boot.sh` rewrites
`stage/init` from its own template on every run, so a custom init is silently
overwritten. The measurement only worked once the boot script was written
separately (`.workbuddy/relative-exec-boot.sh`), and the earlier "the relative case
was never measured" conclusion in this file was a consequence of that, not of the
kernel.

## 3i. The `exe` fix verified on the image — and the next blocker is the GPU process

With a loader carrying the `/proc/<pid>/exe` fix built into the image's ESP, the
Chromium run changed in a measurable way:

| signal | before | after |
|---|---|---|
| `Failed to load /proc/self/chrome_100_percent.pak` | present | **0 occurrences** |
| `Failed to load /proc/self/resources.pak` | present | **0 occurrences** |

The fix did what it was supposed to: a resource loader that finds itself with
`dirname(readlink("/proc/self/exe"))` now lands in the right directory.

**The next blocker is named and different**:

```
6x ERROR:content/browser/gpu/gpu_process_host.cc:1036] GPU process launch failed
 1x FATAL:content/browser/gpu/gpu_data_manager_impl_private.cc:385]
    GPU process isn't usable. Goodbye.
```

Chromium launches a GPU process, it fails six times, and the browser gives up with
a **FATAL** — a decided exit, not a hang. That is progress: the failure moved from
"resources cannot be found" to "the GPU process cannot start".

Two caveats stated plainly:

- the guest stays **flaky** — repeats of the same command sometimes produce this
  GPU FATAL and sometimes no stderr at all, with DOM output at 0 bytes either way;
- the `PFDIAG` lines that appear alongside (`libdbus`, `libfontconfig`,
  `pte=…025 P=1 W=0 U=1`) are **not** a leftover from an old kernel — `pf_diag`
  lives in `arch/src/arch/x86_64/idt.rs` and runs *after* `resolve_anon_fault`, so
  `P=1` is the **resolved** state and the faulting access was genuinely a
  not-present page that the handler then filled.

A single-threaded probe that maps `ld-musl` `r-x` and walks all 64 pages with data
reads plus fetches through `ret` pages completed with **no fault**, so the
`error 14` seen under Chromium needs concurrency to reproduce — consistent with
the §6.181 note in `resolve_anon_fault` (a block transfer parks the task and the
borrow is what suffers). Nothing was changed on that basis.

## 3j. The stall is real and stable: output freezes at ~100 s and never moves

Earlier passes called this "flaky" because short runs differed. A long,
uninterrupted run with progress sampled every 25 s (`build/imgcmd/long.sh`)
settles it - and the answer is **not** flakiness:

```
  t=25s  alive=Y dom=0 err=0
  t=50s  alive=Y dom=0 err=5736
  t=75s  alive=Y dom=0 err=12472
  t=100s alive=Y dom=0 err=12785
  t=125s alive=Y dom=0 err=12785
  ...
  t=300s alive=Y dom=0 err=12785      <- unchanged for 200 s
```

Chromium **does** make progress for the first ~100 s (crashpad, policy loader,
variations, dbus name lookups) and then **stops dead**, process alive, `dom` at 0
bytes forever. That is a permanent block, not a slow machine - a 296 MB binary
under TCG slows *progress*, it does not freeze a byte count.

The last stderr lines repeat:

```
WARNING:crashpad ... sched_getscheduler: Function not implemented (38)
```

**That warning is not from a kernel gap**: the kernel serves `sched_getscheduler`
(nr 145 -> `SCHED_OTHER`), and a run this long would have printed the kernel's
once-per-number `mpos: syscall <nr> -> ENOSYS` note - **no such note appears
anywhere in the log**. So whatever crashpad probes, the kernel answers it without
`ENOSYS`.

**The open question is now narrow**: after ~100 s, which thread is parked on what?
Sample `/proc/<pid>/syscall` **after** the freeze, not before it.

## 3k. Post-freeze sample: the main process is GONE, zygotes are zombies

Section 3j said output freezes at ~100 s. Sampling `/proc` **after** the freeze
(`build/imgcmd/frozen.sh`, t=130 s) shows why, and it is not a deadlock:

```
  pid=717 comm=chrome_crashpad   tid=717 st=S   tid=743 st=S
  pid=719 comm=chromium          tid=719 st=Z      <- zombie
  pid=720 comm=chromium          tid=720 st=Z      <- zombie
  pid=742 comm=chrome_crashpad   tid=742 st=S
```

- the **main browser process is not in the list at all** - it exited;
- both **zygotes are zombies** (`Z`), dead and uncollected;
- only the **crashpad handlers** remain, sleeping (`S`).

So the freeze is the parent shell waiting on a `--dump-dom` whose process already
died, with the orphaned crashpad handler keeping the wait alive. The last records
before it are the two zygotes' `int3` (`IMMEDIATE_CRASH` - their own CHECK), and
`VideoCaptureThr` taking an `error 14` fetch fault on `libfontconfig` first.

**What that narrows to**: the browser dies because its zygotes crash, and the
zygote crash is preceded by a fetch fault on a private `r-x` file mapping. A
single-threaded walk of 64 such pages faulted nowhere (§3i), so the fault needs
**concurrency** - the same shape `resolve_anon_fault`'s own §6.181 note records (a
block transfer parks the task; the borrow is what suffers).

**Next instrument, named**: a multi-threaded probe that hammers `r-x` file pages
from several threads at once, to reproduce `error 14` under concurrency without
Chromium's 100-second startup. That is the shortest path from here to a landable
fix, and this pass did not attempt it.

## 3l. The concurrency probe reproduced nothing — and that names the untested half

Section 3k said the `error 14` needs concurrency. A 6-thread probe that maps a
512 KiB `r-x` file privately per thread and touches every page 40 times
(`probe-mtfetch`) completed with **30720 page touches and no fault at all**.

So concurrency alone is not the trigger. What the probe is missing is the one
thing the note in `resolve_anon_fault` names: **the file it mapped lives on the
initramfs (ramfs), where `frame_at` never parks.** Chromium maps its libraries
from the **ext4 disk**, where the block transfer parks the faulting task - and
that park, while a borrow is meant not to be held, is exactly the §6.181 shape.

**That is the untested half, and it is now the only remaining hypothesis with a
named mechanism**: a multi-threaded probe over an `r-x` file on the ext4 root (a
file the test creates on the disk, not one shipped in the initramfs), so
`frame_at` really parks. Everything else about the fault is measured:

- `ip == fault address` and `error 14` -> an instruction fetch from a not-present page;
- `PFDIAG` prints `P=1` because it runs *after* `resolve_anon_fault` resolved it;
- the main process exits and leaves zygote zombies (§3k).

No code was changed in this pass; the probe was removed after its negative result.

## 3m. The ext4 concurrency probe also faulted nowhere — so the trigger is neither concurrency nor parking

Section 3l named the last hypothesis with a mechanism: a multi-threaded probe over
an `r-x` file **on the ext4 disk**, so `frame_at` really parks. That probe was
written and run (`probe-ext4mt`: 8 threads, each mapping its own private `r-x`
view of the mounted ext4 fixture and walking 64 cold pages 8 times, with the SATA
disk attached through AHCI exactly as the gate wires it):

```
  target size=67108864
  4096 ext4 page touches across 8 threads, no fault
```

**4096 cold ext4 page touches, 8 threads, concurrent parking through the block
layer - and no fault.** Combined with §3l's ramfs probe (30720 touches, no fault),
both candidate triggers are refuted by direct measurement:

| hypothesis | probe | result |
|---|---|---|
| concurrency on a ramfs `r-x` mapping | 6 threads, 30720 touches | no fault |
| concurrency **and** block-layer parking on ext4 | 8 threads, 4096 cold touches | no fault |

So the `error 14` under Chromium needs something neither probe reproduces. The
remaining difference is the hardest to fake in a small fixture: in Chromium the
mapping is a **shared object being concurrently executed** while the page is still
cold - the faulting instruction *is* the page's own first instruction, and other
threads enter the same library at that moment. A probe that reads bytes never asks
the CPU to *execute* an unfetched page, which is precisely what `ip == fault
address` says happened.

**Named as the next instrument**: a probe that maps a real ELF `r-x` segment from
ext4 and *calls into it* from several threads at once, so the first instruction of
a cold page is a fetch. That is a different probe from both above, and it is where
the remaining evidence points. No code changed in this pass.

## 3n. Calling into cold ext4 pages also faulted nowhere — three probes, three refutations

Section 3m's next instrument was built and run (`probe-callfetch`): the test
creates a file **on the mounted ext4 disk** filled with `ret` (0xc3) one byte per
page, maps it `PROT_READ|PROT_EXEC` privately in 8 threads, and **calls** into a
different page per thread — so each call's first instruction is a fetch of a cold
page, and two threads race on the same page by construction.

```
  wrote 64 pages of ret into /mnt/cf/fetch.bin
  512 cold-page CALLS across 8 threads, no fault
```

All three probes now agree:

| hypothesis | probe | result |
|---|---|---|
| concurrency on a ramfs `r-x` mapping | 6 threads, 30720 byte touches | no fault |
| concurrency + block-layer parking on ext4 | 8 threads, 4096 cold byte touches | no fault |
| **cold-page instruction FETCH from ext4, 8 threads racing** | 512 calls | **no fault** |

**What that establishes**: this kernel's demand-fetch path for a private `r-x`
file mapping is correct under concurrency, under block-layer parking, and when the
very first instruction of a cold page is the faulting one. The `error 14` Chromium
hits is therefore **not** a general defect in that path, and three separate
attempts to reproduce it with a small fixture have failed.

**The honest conclusion for this line of investigation**: the remaining difference
is not something a synthetic probe has captured yet — it is Chromium's own
`SIGSEGV` handler interaction, or the trace showing `ip == addr` is being read
from a *different* task than the fault. Continuing to guess at the mechanism
without a reproducing fixture is no longer productive; the useful next step is
a **reproducing Chromium run with `ptrace` attached to the zygote**, so the fault
can be inspected live rather than reconstructed from a serial log. No code
changed in this pass.

## 3o. The whole sched family is correct — crashpad's ENOSYS warning is not this kernel's

Chromium's crash handler repeats `sched_getscheduler: Function not implemented
(38)`, and three passes treated it as a possible kernel gap. It is not, and the
measurement is direct rather than an inference.

**On Linux 7.3.4** (`build/scratch/schedcmp/s.c`) and **in the guest**
(`probe-sched`, `probe-sched2`), every call in the family answers the same:

| call | Linux | this kernel |
|---|---|---|
| `sched_getscheduler` | `0` (SCHED_OTHER) | `0` |
| `sched_getparam` | `0` | `0` |
| `sched_getattr(48)` | `0`, size 48 / nice 0 / policy 0 | identical fields |
| `sched_getaffinity(128)` | `8` | `8` |
| `sched_rr_get_interval` | `0` | `0` |
| `prio_max/min(SCHED_OTHER)` | `0` / `0` | `0` / `0` |
| `prio_max/min(SCHED_FIFO)` | `99` / `1` | `99` / `1` |
| `prio_max(SCHED_RR)` | `99` | `99` |
| `prio_max(SCHED_BATCH)` | `0` | `0` |

**No run of this kernel has ever printed its own `mpos: syscall <nr> -> ENOSYS`
note** - grep of every saved serial log and gate log finds none. The kernel prints
that note exactly once per number the first time it answers `ENOSYS`, so a
`sched_getscheduler` that returned `ENOSYS` would have left a line. There is none,
and the guest answers `rc=0`.

So the warning is **crashpad's own**, not the kernel's answer: the runner is either
reading a stale cached capability or attributing an unrelated failure to the
scheduler query. Nothing to fix here, and this closes the last syscall-shaped
hypothesis for the Chromium stall.

The family is already pinned - `t-sched-policy` covers the priority bounds,
`t-sched-attr` the `getattr` shapes and error order, `t-sched-getaffinity`,
`t-sched-pid` and `sched-order` the rest - so no new pin was needed for a
confirmation that is already a contract.

**Postscript (2026-11-17): the warning's source is named, not argued.** It is
musl's own stub: `src/sched/sched_getscheduler.c` is
`return __syscall_ret(-ENOSYS);` (its `sched_setscheduler.c` sibling is the
same), so the wrapper answers before any syscall exists - which is why no
`mpos: syscall 145 -> ENOSYS` line can appear and why the warning repeats once
per thread. The table above stands as the kernel's answer to the *raw* syscall;
a program using musl's wrapper gets the stub's `ENOSYS` on this machine exactly
as it would on any musl system. §3q carries the correction in place.

## 3p. FD flags and descriptor handover are correct — and one probe of mine was wrong

Two measurements this pass, one of which is a correction of my own.

### The CLOEXEC family: correct, and my first probe was wrong

A probe that checked `FD_CLOEXEC` after each door that claims to set it reported
`eventfd2(EFD_CLOEXEC)` as a MISMATCH. **The probe was wrong, not the kernel**: it
passed `1`, which is `EFD_SEMAPHORE`, not `EFD_CLOEXEC` (`0x80000`). The kernel
correctly did *not* set `CLOEXEC` for a flag word that never asked for it.

Corrected and re-measured on Linux 7.3.4 and in the guest, all thirteen agree:

| door | `F_GETFD` CLOEXEC |
|---|---|
| `open(O_CLOEXEC)` / `open(0)` | `1` / `0` |
| `pipe2(O_CLOEXEC)` / `pipe2(0)` | `1` / `0` |
| `dup3(O_CLOEXEC)` / `dup3(0)` | `1` / `0` |
| `eventfd2(EFD_CLOEXEC)` / `(EFD_SEMAPHORE)` / `(both)` | `1` / `0` / `1` |
| `inotify_init1(IN_CLOEXEC)` | `1` |
| `F_DUPFD_CLOEXEC` | `1` |
| `F_SETFD` set / clear then get | `1` / `0` |

**The lesson is the one this repo already states**: a probe's own constants are
part of the measurement, and a mismatch is as likely to be the instrument as the
target. Had this been reported without re-reading the flag word, it would have
been a fabricated kernel bug.

### Descriptor handover: also correct

Chromium's GPU child dies with `Crashing due to FD ownership violation:` (no name
after the colon), which is `ScopedFD`'s bookkeeping DCHECK. `probe-fdsem` measured
the primitives that bookkeeping rests on, on Linux and in the guest:

```
  open a=3, dup(a)=4
  after close(a): fcntl(b)=0        <- the copy survives closing the original
  after close(b): fcntl(b)=-1       <- and the close is real
  closed 3 then opened 3            <- lowest-free reuse
  sendmsg(SCM_RIGHTS) -> 1
  sender fd 5 still open? fcntl=0
  received fd=5, read 10 bytes      <- the received descriptor is USABLE
```

Every line matches Linux. So neither the flag family nor `dup`/`close`/`SCM_RIGHTS`
is the cause, and the GPU child's DCHECK fires for a reason downstream of both -
its own `ScopedFD` lifecycle, not a syscall shape this kernel gets wrong.

`t-unix-scm` already pins the handover, `t-unix-peek`/`t-unix-dgram`/`t-unix-close`
the rest of the unix-socket surface, so no new pin was warranted for a confirmation
that is already a contract.

## 3q. The stderr tail, finally — and what it rules out

Every earlier pass lost Chromium's stderr because the guest's `/tmp` died with
it. A run whose shell prints `tail -30 /tmp/te.txt` **after** the browser is
killed finally closed that gap (`build/imgcmd/tail.sh`). The last three lines:

```
[..:WARNING:crashpad..process_reader_linux.cc:95] sched_getscheduler: Function not implemented (38)   x27
[..:ERROR:crashpad..file_io_posix.cc:145] open /sys/devices/system/cpu/cpu0/cpufreq/scaling_cur_freq: ENOENT
[..:ERROR:crashpad..file_io_posix.cc:145] open /sys/devices/system/cpu/cpu0/cpufreq/scaling_max_freq: ENOENT
[..:ERROR:crashpad..exception_handler_server.cc:131] tgkill: No such process (3)
```

Four things that follow, each checked rather than assumed:

1. **`sched_getscheduler: Function not implemented (38)` never reaches this
   kernel.** The image is Alpine, so the libc is musl, and musl does not
   implement this call: its `src/sched/sched_getscheduler.c` is
   `return __syscall_ret(-ENOSYS);` and `sched_setscheduler.c` is the same, so
   the wrapper answers with `ENOSYS` **before issuing a syscall**. That is why
   the kernel printed none of its once-per-number `mpos: syscall <nr> -> ENOSYS`
   notes (`grep -c` = 0) and why the line repeats once per thread (`x27`)
   rather than once: no `ptrace`-visible syscall happened. A probe that calls
   the *raw* syscall answers `0` (SCHED_OTHER), so the kernel's side is served;
   the warning is musl's stub, not a kernel refusal, and not "crashpad's
   inference" either — crashpad is reporting the errno musl handed it. The
   sibling stub is worth carrying: a program using musl's `sched_setscheduler`
   gets `ENOSYS` on this machine as it would on any musl system.
2. **The `cpufreq` reads are a missing sysfs file**, not a syscall gap — this
   kernel has no cpufreq driver, and `ENOENT` is the honest answer for a file
   that does not exist.
3. **The last line before the freeze is `tgkill: No such process`** — crashpad's
   exception handler signalling a thread that has already exited. `ESRCH` is
   Linux's answer there too, so the kernel is right; crashpad gives up on that
   client and the browser stops making progress.
4. **The threads it was signalling die by their own `CHECK`, not by a fault.**
   `CacheThread_Blo` appears with three different tids (727, 728, 741) — the
   thread is recreated — and each one takes a `trap 3` with `0f 0b` at `rip`:
   Chromium's `IMMUTABLE_CRASH`. Its registers at that point are all plausible
   (`rdi = 0x395400004a20`, `r10 = 0x39500011bc80`, `rbx` a live stack address),
   so it is a **failed predicate**, not a wild pointer.

**So no measured defect is left on the kernel's side of this chain**: the
`libnss3` fetch faults are resolved (`PTE P=1` afterwards, `run=` growing),
`ESRCH` is the correct answer, and no syscall was refused. This is not "the
kernel is clean" — a failed predicate can also be a wrong *successful* answer —
it is "nothing here is measured wrong". What remains is Chromium's own decision
to abort a worker, which is where the next instrument belongs — a run with
`--v=1` and `--enable-logging=stderr` that captures the `CHECK` message the
`ud2` follows, rather than the crashpad chatter that precedes it.

## 3r. The CHECK text: not on this channel, and the trap is flaky

The instrument §3q named was run - headless Chromium with
`--v=1 --enable-logging=stderr --in-process-gpu` on the installed image, stderr
captured to a file and printed after the browser was killed - plus a sampler that
copied `/proc/<pid>/maps` for every `chromium` process every two seconds. Five
boots; what they settled:

1. **No `CHECK`/`FATAL` line ever appears on that stderr.** `grep -aE
   "CHECK|FATAL|Check failed"` matched nothing in any run, and the byte count was
   4 524 in one and **20 562 in three**, i.e. the child's log is not reaching this
   file at all. The crash is in a child (the trapping pids 737/738 are forked
   after the zygote start, not the browser 715), and a child's `CHECK` is not on
   the parent's stderr: the `--enable-logging=stderr` switch routes the process
   that owns the flag, not its zygote children. So "capture the CHECK text this
   way" was the wrong instrument, and the run says so rather than nearly working.
2. **The `#BP` itself is flaky.** It appeared in two of five runs, always in a
   forked child, at the same instruction class (`rip` on a `ud2` whose preceding
   byte is `int3`); the other three runs ran to the kill with no trap. Two
   consecutive runs without it ended the probe, per the rule the Chromium plan
   states.
3. **The registers at the trap are a real datum** (`rax 0`, `rbx 2`,
   `r12 0xffffff00`, `rdi 0`, `rsi` a module pointer), and they are now printed
   with the module clause (below). What they do **not** establish is a kernel
   defect: no syscall failed, and the values are a child's own computation.
4. **Outside-in address arithmetic cannot close it.** The obvious move - derive
   the image's load base from `rsi - <string offset>` and read the instruction's
   file offset - does not survive this kernel's exec image: every segment is
   pre-populated private anonymous memory, so `maps` prints file offset `0` for
   all of them (§4b, fact 2), and the ELF's `p_vaddr - p_offset` differs per
   segment (`readelf -lW`: the executable LOAD is `offset 0x1e64304`, `vaddr
   0x1e65304`). Two alignments fit the trap word, disagreeing by `0x2f49000`,
   one landing in string data and one in code. **No claim is made** about which
   function crashed; a "probably `pa_context_get_state`" from one of the two was
   discarded rather than written down.

**Instrument added instead.** The kernel's `traps:` line now carries the same
`in <module>[<offset>,<base>+<len>]` clause the `segfault` line has
(`src/kernel_services.rs`). The kernel laid the image, so it can say which
mapping the `ip` is in and at what offset - the two facts an outside reader
cannot recover - and every future user trap is self-locating. The next Chromium
run that reproduces the trap reads the module and offset straight out of the
line; if it does not reproduce, the next instrument is a live tracer
(`PTRACE_SEIZE` is now faithful, §4) rather than another stderr capture.

## 4. Finding B — FIXED: `PTRACE_SEIZE`/`PTRACE_INTERRUPT` were missing, and crashpad needs them

This was the first real, nameable gap in the trace:

```
[crashpad] ptrace: I/O error (5)   x12
```

`EIO` from `ptrace` is Linux's own answer for **a request the kernel does not know**
(`src/syscall/linux/proc.rs`, the `_ => err::EIO` arm), and crashpad probes with it.
What this kernel served then, and what crashpad asks for:

| request | number | before this fix |
|---|---|---|
| `PTRACE_TRACEME` | 0 | served |
| `PTRACE_ATTACH` | 16 | served |
| `PTRACE_GETREGSET` | 0x4204 | served |
| `PTRACE_GETSIGINFO` | 0x4202 | served |
| `PTRACE_CONT` | 7 | served |
| `PTRACE_SEIZE` | 0x4206 | **not defined → `EIO`** |
| `PTRACE_INTERRUPT` | 0x4207 | **not defined → `EIO`** |
| `PTRACE_LISTEN` | 0x4208 | not defined → `EIO` (still; see below) |

Crashpad is Chromium's crash handler; since Linux 3.4 it prefers the
`SEIZE`/`INTERRUPT` pair over `ATTACH`, because `SEIZE` attaches **without** stopping
the tracee and `INTERRUPT` then asks for a stop explicitly. Every probe of it here
got `EIO`, crashpad concluded it could not inspect the crashing process, and
`thread ID 719 not found in process` followed.

**Landed 2026-11-16 (`57a9529`), and re-measured 2026-11-17 against Linux 7.3.4
(`build/scratch/seize2/{p,q,r,t}.c`).** `SEIZE` writes the link and takes the
`PTRACE_O_*` word in its `data`; `INTERRUPT` records a request the tracee honours at
its next syscall boundary. Four answers separate it from `ATTACH`, and all four are
pinned by `t-ptrace-seize`:

| question | Linux | this kernel |
|---|---|---|
| `SEIZE(child, 0)` then `waitpid(WNOHANG)` | `0` — still running | `0` |
| `INTERRUPT` on a seized, running tracee | `status >> 8 == 0x8005` (`SIGTRAP` + `EVENT_STOP`) | same |
| `INTERRUPT` on an `ATTACH`ed tracee | `EIO` (5) | `EIO` |
| `SEIZE(child, 0x200)` (unknown option bit) | `EIO`, no link written | `EIO`, no link written |
| a child auto-attached from a seized parent | born stopped with `SIGTRAP` + `EVENT_STOP` | same |

That last row was measured separately (`seize2/t.c`): the fork event stop is
`SIGTRAP` + `PTRACE_EVENT_FORK` with `GETEVENTMSG` naming the child, and the child's
own initial stop is `SIGTRAP` + `PTRACE_EVENT_STOP` — not the `SIGSTOP` an
`ATTACH`-era child gets.

**`PTRACE_LISTEN` — landed 2026-11-18**, with the whole shape measured first
(`build/scratch/listen/l{1,2,3,4,5,6}.c`, Linux 7.3.4). The earlier note here had
two rows wrong, and the probes that produced it are kept because the correction is
the interesting part:

| question | Linux | this kernel |
|---|---|---|
| `LISTEN` on a **running** seized tracee | `ESRCH` | `ESRCH` |
| `LISTEN` on a `SEIZE`+`INTERRUPT` stop | **`0`** | `0` |
| `LISTEN` on an `ATTACH`ed tracee | `EIO` | `EIO` |
| `LISTEN` on a **group-stopped** seized tracee | `0` | `0` |
| a stop signal **while listening** | **held**, `waitpid(WNOHANG)` stays 0 | held |
| `SIGCONT` while listening | ends it: tracer sees `0x8005`, tracee **still `t`** | same |
| the seized group stop itself | `0x8013` = `SIGSTOP` + `PTRACE_EVENT_STOP` | same |
| an `ATTACH`ed tracee's group stop | plain `0x13` | same |

**Three readings were wrong on the way to this table, and each was corrected by
a probe rather than by re-reading the code** - which is the point of writing the
table down at all:

1. the first draft said a stop signal arriving during a listen is *reported*;
   three `SIGSTOP`s and a `SIGTERM` all leave `waitpid(WNOHANG)` at 0 and
   `/proc/<pid>/stat` at `t` (`l6.c`, `l10.c`). It is **held**.
2. it said `SIGCONT` *wakes* the listening tracee; the tracer is told
   (`0x8005`) and the tracee stays `t` (`l10.c`).
3. it said `LISTEN` on an `INTERRUPT` stop is `EIO`, and that a running tracee's
   is `EIO` too. Both wrong: the interrupt stop is **served** and a running one
   is `ESRCH` (`l7.c`, `l8.c`). Only an `ATTACH`ed tracee is `EIO`.

One shape is still **not measured, and is named rather than guessed**: after a
`LISTEN` on an *interrupt* stop, a later `SIGSTOP` never arrives at the tracer at
all (`l9.c` blocks indefinitely where the group-stop case reports at once), and
neither does a second `LISTEN` answer cleanly (`ESRCH` after `SIGSTOP`). What
Linux is doing there needs a probe that does not block to find out, and this
kernel's answer - the stop simply stays a listening stop - is the shape the
measured rows require. Closing it is its own item.

What this needed in the kernel, and it is small because the machinery was there:

- `Stop` grew `listening`, and a seized tracee's **group stop** reports
  `PTRACE_EVENT_STOP` (the delivery stop that precedes it stays a plain `0x13` -
  the distinction is "the program was stopped" versus "the tracer asked to be
  told", and only the second is the pair's own event stop).
- `sched::listen_traced` marks the stop; the three refusals are answered there
  because they are questions about two records the syscall layer already holds
  (the link's `seized` bit and the stop's `group` bit).
- `SIGCONT` on a listening stop does **not** clear it: it rewrites the stop as an
  event stop and wakes the tracer, which is exactly what `l6.c` shows.

Pinned by five new claims in `t-ptrace-seize` (the running-`EIO`, the delivery
stop, the group stop's `0x8013`, the held-while-listening signal, and `SIGCONT`'s
`0x8005`), green on both arms. Counterfactual: making the request answer `EIO`
unconditionally reddens exactly `LISTEN of a group-stopped seized tracee is
served (-1)` and leaves the other claims green.

**Why the item was first**: Chromium treats its crash handler as load-bearing. A
browser whose crashpad cannot attach is not required to abort, but it logs a storm
and loses its crash reporting; and on a kernel where the *renderer* crashes the
crashpad failure is what turns a recoverable renderer death into an unexplained
hang. What the fix does **not** do is make Chromium render — the stall in §3j-§3q
survived it, and that is why the next instrument is the `CHECK` text.

## 3s. The trap is now self-locating — and it lands in Chromium's own crash stub

§3r added the `in <module>[<offset>,<base>+<len>]` clause to the `traps:` line and
said the next reproduction would read straight out of it. It did, on the first
boot: the image's ESP was refreshed with the current loader/kernel first (§7.9v's
trap), and the run produced

```
traps: CacheThread_Blo[741] breakpoint ip:7e0db94f96cc sp:7ea183f71580 error:0 \
       in /usr/lib/chromium/chromium[8c4f6cc,7e0db08aa000+ee39000]
```

That offset is a **mapping** offset, and the mapping is the executable segment's
range. With the file in hand (`debugfs -R dump` of the image, then `readelf -lW`:
the executable LOAD is `p_offset 0x1e64304`, `p_vaddr 0x1e65304`, aligned down to
`0x1e64000`) the trap's file offset is `0x1e64000 + 0x8c4f6cc = 0xaab36cc`, and
the bytes there are **`cc 0f 0b`** - exactly Chromium's `IMMEDIATE_CRASH()`.

So the crash is Chromium's own `CHECK`, confirmed at the instruction rather than
inferred from registers, and the register reading in §3q was right. The block
around it is the shape a `LOG`-then-crash takes: a call, a branch on its answer,
then `mov ecx, 2` / another call / `jmp` back / `int3` / `ud2`.

**The kernel's part is now measured, not argued**: the fault is a breakpoint at a
mapped, present, executable page of the program's own image. Nothing was refused,
no address was wrong, and the module attribution the crash handler needs works -
which is what §4c's columns bought.

**Two things this needed that are worth recording**:

1. The image had to carry the current kernel at all. `cargo xtask run` needs root
   and the loader embeds the kernel, so the installed image was booting the kernel
   it was built with. A root-free path now exists: the loader is built with
   `MPOS_KERNEL_ELF`, a 32 MiB FAT is made by `mkfs.fat`, and the repository's own
   FAT32 writer fills it (`xtask/src/bin/fat-populate.rs`) - then 262 144 sectors
   are `dd`'d over partition 1. The ESP carries exactly three files: the loader
   (kernel inside), `initramfs.tar` (the **installed** one,
   `build/initramfs.tar`, 8.4 MiB - not the 230 MiB test archive) and
   `mpos.cmdline` (`root=/dev/vda2 rootfstype=ext4 rootflags=rw console=ttyS0`).
   Verified by the wire rather than by mtime: the boot prints the 1216 KiB
   compressed / 5137 KiB loaded payload and reaches the disk's own Alpine
   userland.
2. The offset in the clause is worth reading against the **page-aligned**
   `p_offset`, not the raw one: the loader reports the range's own start, which
   is aligned out, so `p_offset` and `p_vaddr` differ by `0x1000` and only the
   aligned pair lands on the `int3`.

What is still **not** answered: *which* `CHECK` it is. The message is not in the
binary at that site - it is a `LOG`/`CHECK` with a runtime-built stream - so the
next instrument is a run whose crash handler can report the stream contents, i.e.
exactly what crashpad does and what `PTRACE_LISTEN`/the seized group-stop path
(§4) still stands in the way of.

## 4b. Finding C — `/proc/<pid>/maps` reports **file offset 0 and dev/inode 0 for every segment**, and that is a bug

Two crashpad lines come *before* the ptrace storm and are a **separate** defect:

```
[crashpad] Incorrect ELF magic number
[crashpad] no module mappings 0x7d5404541000
```

The first hypothesis — that a path was wrong or the header read returned bad bytes —
was **measured and refuted** inside the guest:

```
exe -> /usr/lib/chromium/chromium
 177   E   L   F          <- reading the file directly gives the right magic
dbus path = /usr/lib/libdbus-1.so.3
 177   E   L   F
```

The paths from `/proc/<pid>/maps` are correct and the files read correctly. The
defect is in the **maps columns themselves**:

```
this kernel:
7e2fe9a47000-7e2feb8ac000 r--p 00000000 00:00 0   /usr/lib/chromium/chromium
7e2feb8ac000-7e2ffa6e5000 r-xp 00000000 00:00 0   /usr/lib/chromium/chromium
7e2ffa6e5000-7e2ffb3ce000 rw-p 00000000 00:00 0   /usr/lib/chromium/chromium

Linux, the same binary:
55b242496000-55b242497000 r--p 00000000 00:4a 8   /tmp/mref
55b242497000-55b242498000 r-xp 00001000 00:4a 8   /tmp/mref
55b242498000-55b242499000 r--p 00002000 00:4a 8   /tmp/mref
55b242499000-55b24249a000 r--p 00002000 00:4a 8   /tmp/mref
55b24249a000-55b24249b000 rw-p 00003000 00:4a 8   /tmp/mref
```

**Every `maps` line here says offset `00000000`, device `00:00`, inode `0`.** Linux
prints the segment's own file offset (`00001000`, `00002000`, `00003000` for the
code, rodata and data segments) and the file's real device and inode.

That is exactly what produces crashpad's two lines. A snapshot reader that builds a
module's layout from `maps` computes each segment's file offset from column 3; given
0 for all of them it reads the **ELF header** where it expects the code segment, and
`7f 45 4c 46` where it expects program data is "Incorrect ELF magic number". The
module list then comes out empty, which is `no module mappings`.

**The diagnosis below is from reading the four functions the columns come from and
from two probes in the guest, not from guessing.** The chain is:

- `maps_of` → `format_map_lines` prints `line.offset`, `line.dev`, `line.inode` —
  **the formatter is correct**;
- `mapping_lines` builds each `MapLine` from `VmaKind::Anon` → `(0, (0,0), 0, false)`
  and from `VmaKind::Frames { offset, .. }` → `object.identity()`;
- `map_frames` records the offset the syscall was given, and `sliced()` adjusts it —
  so the offset column has the right input, **and this was verified in the guest**:
  mapping one file at offsets 0 and 8192 prints `00000000` and `00002000`
  respectively. **The offset column is correct.**
- `MappedInode::identity()` is `(self.0.rdev().unwrap_or((0, 0)), self.0.metadata().ino)`.

So there is **one** defect, and one *different* fact that explains the rest:

1. **FIXED (this turn) — the device column was `00:00` for every ordinary file,
   because `rdev()` is the wrong question.** `rdev` is the device a *device node*
   names — right for `/dev/*`, and `(0,0)` for every regular file. `maps` wants
   **`st_dev`, the filesystem the file lives on**. The comment in `MapLine` stated the
   alibi plainly: "Both zero for a mapping with no file behind it, and for a file on
   this kernel - `stat` reports zero there too, so the two agree rather than
   disagreeing." **Two files agreeing about a value neither can compute is not
   agreement**; it is one shared gap, reported twice.

   There were in fact **two** such functions, in different layers: `FilePages`
   (`src/sched/runtime/child_mm.rs`, the object a **private** file mapping is built
   from) and `MappedInode` (`src/vfs/mod.rs`, the frame-backed one). Both asked
   `rdev()`; fixing only `MappedInode` changed nothing for an ordinary file, and the
   measurement said so — the guest still printed `00:00`. Both now ask the mount
   table, the same door `fstat` uses, so the two files agree by construction.
   Verified in the guest: `/bin/busybox` mapped at offset 4096 now prints
   `00001000 00:01 323` where it printed `00001000 00:00 323`, and `stat` answers
   `(0,1)`/`323` — the same pair. Pinned by `t-maps-identity` (9 claims, host and
   both arms).
2. **The executable's segments show offset 0 because exec does not create file-backed
   VMAs at all.** `map_image` (`src/sched/runtime/load.rs`) allocates a frame per page,
   fills it from the image's source, and records `space.map(Mapping { .. })` — a
   **pre-populated private anonymous** mapping. That is a deliberate design (the image
   is placed and honoured, and `.bss` falls out of the zeroed tail), and it means the
   program's text is genuinely not backed by the file afterwards. `maps` reports what
   the VMA is, so `0` is *honest* about the offset — the mapping really has none.

**That second point is what crashpad actually trips over**, and it is a far more
interesting finding than a wrong column: a snapshot tool that reads `maps` to recover
each module's segment layout cannot work against a kernel that never keeps the file
backing. The ELF header is at file offset 0 in *every* `[vdso]`-less module, so
`pread(exe_fd, 0, 4)` is what crashpad does for all of them, and for the data
segments that returns header bytes. **This is not fixable by correcting a column** —
it needs either file-backed VMAs for `exec` images (a real memory-management change)
or an acceptance that `maps`-based unwinders cannot resolve this kernel's images.

**Why this matters beyond crashpad**: `maps` is what every profiler, heap tracer and
JIT symboliser reads to map an address back to a file and an offset. A device column of
`00:00` for every file, and possibly an offset of zero for every segment, makes *any*
such tool unable to attribute an address — and it fails **silently**, because the
numbers are well-formed, just wrong. That is the same class as §6.101's "a field
readable in the common case is answered from the kernel, not from the common case":
here the common case (no device node) is answered for every file.

## 4c. FIXED — the exec image reports the file it came from, and `.bss` is its own line

§4b's fact 2 said a fix needed "file-backed VMAs for `exec` images (a real
memory-management change) or an acceptance that `maps`-based unwinders cannot
resolve this kernel's images". The first reading was too strong, and measuring
before designing is what showed it.

**What Linux actually provides** (`build/scratch/execmap/{probe6,s1,t1,t2}.c`):
a program's segments are printed with **their own file offset, the file's device
and its inode**, and a segment whose `p_memsz` exceeds its `p_filesz` gets a
**second line** for the zero-filled tail - `rw-p 00000000 00:00 0 ` with a blank
name. The pages themselves are demand-paged, but that is not what the columns
describe: they describe **where the bytes came from**. That question has an
answer here too, and it does not require the paging to change.

So the fix is the columns, not the pager:

- `mm::elf::Source` grew `identity()` - default `None` (a `&[u8]` really has no
  file), and `vfs::InodeSource` answers its inode's device/inode through the
  same door the mapping objects use, so `maps` and `fstat` cannot disagree.
- `MappedRange` carries `file: Option<RangeFile>` (`offset`, `dev`, `inode`).
  Two runs merge only where the file offsets continue each other **and** the
  identity matches - otherwise a merged line would report an offset that is
  wrong for half of it, and a `.bss` tail would claim to be the file's.
- `segment_ranges` splits each segment at `p_filesz`: file bytes under the
  path, tail under no name and the zero triple.
- The private-copy `mmap` arm records the same three numbers for the range it
  fills, so a `MAP_PRIVATE` mapping of a file reports the file - Linux does the
  same (`pmap` and a crash reporter both read it that way).

**Pinned** by four new claims in `t-maps-identity`: the exec image has named
lines, every one reports its file's device and inode, at least one segment
offset is non-zero, and an unnamed range reports no file. Green on both arms
(x86_64 `pass=338`, aarch64 `pass=334`, kunit 42/0 each). Host tests pin the
merge rule in `mm::vma` (offsets continue / a gap / a file range beside a
file-less one).

**Counterfactual**: restoring `let source = None` reddens exactly the two
claims about the image's columns (`every exec-image line reports the file's
device and inode`, `and its segment offsets are the file's own (non-zero:
false)`) and leaves the rest green - so the pin measures this change and not a
neighbour.

**What is still not file-backed, and is now named rather than assumed**: the
pages are still filled at load time, so `mprotect(PROT_WRITE)` on the text does
not change the file, `MAP_SHARED` semantics do not apply to an image, and
`ETXTBSY` - which Linux raises for a write-open of a running executable
(`build/scratch/execmap/t1.c`: `O_WRONLY` and `O_RDWR` are `26 (Text file
busy)` while a copy runs, `truncate` the same, `unlink` succeeds) - is not
implemented here. That is the smaller half of Linux's answer and it is what a
boot loader's "replace the running binary" step would need; it is not on
Chromium's path, which is why it is named and not built.

## 4d. FIXED — `GETREGSET`'s `iov_len`, and a probe that refuted its own first reading

With `LISTEN` in and the image carrying the current kernel (§3s), the crashpad
stderr changed shape:

```
ptracer.cc:482  Unexpected registers size 0 != 216
ptracer.cc:569  ptrace: No such process (3)
```

The first line is exact and was the real defect: `PTRACE_GETREGSET` answered `0`
(served) while leaving the caller's `iov_len` at **0**, so a tracer read a
successful call as an empty register file. Measured on Linux 7.3.4
(`build/scratch/regsz/q.c`) - and the two register sets **disagree**, which is
why each row was taken rather than generalised:

| offered | Linux |
|---|---|
| `NT_PRSTATUS` 216 (exact) | `0`, `iov_len` 216 |
| `NT_PRSTATUS` 1024 (roomy) | `0`, `iov_len` **216** - the size moved |
| `NT_PRSTATUS` 100 (short) | `EINVAL` (22), buffer untouched |
| `NT_PRSTATUS` 0 | `0`, `iov_len` 0 - a query answered with nothing |
| `NT_PRFPREG` 1024 (roomy) | `0`, `iov_len` **512** |
| `NT_PRFPREG` 128 (short) | `0`, `iov_len` 128 - **truncated**, not refused |
| an unknown note type | `EINVAL` |

The kernel now writes the moved size back on both sets, truncates `NT_PRFPREG`
to what the caller offered, refuses a short `NT_PRSTATUS` with `EINVAL` (it had
been `EIO`), and answers an unknown note type with `EINVAL` rather than `EIO` -
`EIO` being the answer a tracer reads as "this kernel has no ptrace at all".
Pinned by four new claims in `t-ptrace-fpregset`; counterfactual restores
`moved = 0` and reddens exactly the two `NT_PRSTATUS` claims (`len 0`,
`EIO`) and leaves the `NT_PRFPREG` ones green.

**After the fix, on the image**: `Unexpected registers size` is gone from the
stderr entirely, and so is every `ptracer.cc` line except two `ESRCH`s for a
process that had already exited.

**And then the probe refuted its own first reading, which is the part worth
recording.** The next crashpad line was

```
directory_reader_posix.cc:43  opendir /proc/730/task: No such file or directory (2)
```

`730` was the `inotify_reader` thread that had just died in `libdbus`
(`inotify_reader[730]: segfault …`). A shell fixture appeared to show that this
kernel drops a killed child's `/proc/<pid>` **at exit**, which would have been a
real divergence from Linux's `__unhash_process` (it unhooks a task at exit
*unless it leads the group*, so a zombie keeps its directory until it is
collected). It does not: **the shell was reaping its own background child**, so
every reading was of a *collected* process - `ENOENT` on Linux too. A probe that
never calls `waitpid` (`build/scratch/zprobe/{z,y}.c`) shows the truth:

- a killed, unreaped child keeps `/proc/<pid>/stat` at `state=Z`, and its
  `/proc/<pid>/task` stays readable;
- the same holds when the reader is a **different process** (the crashpad
  shape), with the dead group's tids still listed;
- and both disappear at the `waitpid`, which is the other side of the rule.

So the `ENOENT` crashpad logs is about a process that had already been *reaped*
by the time the handler looked - Linux answers `ENOENT` there too. No kernel
defect, and the claims that say so are now pinned in `t-tid-dir` (four of them:
the zombie's state, its directory, its `task/` listing, and both going away at
the reap).

## 4e. An observed defect that is **not** Chromium's: a static glibc binary cannot return from `main`

Chasing §3s's `CHECK` down, a smaller and much sharper fact fell out, and it is
written down here because it changes what "the kernel's part of this chain is
clean" can mean.

**Reproduction, five boots, identical every time.** A statically linked glibc
program whose `main` simply returns dies with `SIGSEGV`:

```c
int main(void){ return 0; }          /* cc -static -O0 */
```
```
m[717]: segfault at 7dcde46043f0 ip 00007dcde46043f0 sp 000000003fc53a08 error 14
rc=139
```

- the same program calling `_exit(0)` exits **0**, and one calling
  `syscall(SYS_exit_group, 0)` exits **0** - so the kernel's exit path is fine;
- `atexit` handlers **do** run before the fault (a handler that writes
  `HANDLER RAN` prints, then the crash);
- it is not the binary: `gcc -static -O0/-O2` and a bare `int main(void){return 0;}`
  all crash, at `rip == fault address` with the page reported `NOT MAPPED`;
- the fault is a **`call *%rax`** in glibc's `__run_exit_handlers`
  (`0x406552` in the fixture), whose `%rax` was just unmangled by
  `ror $0x11` over `__pointer_chk_guard_local` - glibc's PTR_MANGLE pair;
- that guard is derived from the `AT_RANDOM` auxv bytes, and `AT_RANDOM` itself
  is **correct here**: measured in the guest, it reads `0x3fe87ff0` for
  `sp = 0x3fe87a08`, i.e. exactly 16 bytes below the stack top, inside the
  argument block, holding fresh random bytes.

So the defect is **downstream of `AT_RANDOM`** and upstream of the exit: the
mangled pointer does not survive its round trip. That much is measured; *why* is
not, and no fix is claimed here. The two candidates a later pass should separate
are the `fs:`-relative read of the guard versus the static global glibc actually
uses, and whether `__libc_start_main`'s `%fs:0x28` canary and the guard are being
written from the same 8 bytes when glibc expects two different offsets.

**Why this matters beyond the fixture**: every statically linked C program on
this machine ends in this fault - which includes anything a boot or a test would
build to be self-contained - and the failure is a `SIGSEGV` at exit, i.e. a
*successful* program reported as killed. It is also very possibly what a real
Chromium child was doing in §3s: the `#BP` there is `IMMEDIATE_CRASH`, but a
child that segfaults on its way out needs no `CHECK` at all to look like one.

**No pin yet, deliberately.** The claim would have to compile C inside the
guest, and the installed image has no compiler; a checked-in static binary would
pin this suite's build rather than the libc's exit path. The honest state is a
named gap with a five-run reproduction, recorded here, and the next step is a
kernel-side instrument rather than another userland probe - the guard's value at
`__libc_start_main` and at the unmangle, printed from a build that can see both.

## 4f. `PTRACE_SINGLESTEP` was a synonym for `SYSCALL`, and the static-exit bug is not PTR_MANGLE

§4e left two things open: why a static glibc program segfaults on its way out of
`main`, and how to inspect it. The instrument came first, and it was itself the
defect.

**`PTRACE_SINGLESTEP` ran no instruction.** `handle_ptrace` answered it exactly as
`PTRACE_SYSCALL` - the comment said so plainly ("this kernel has no single-step
trap, and a tracer that asked for one gets stops at the next boundaries rather
than none at all"). That is not the same contract: a tracee sitting on a
`syscall` instruction never advances, so a probe built on it reported the **same
`rip` for 300 000 steps** - the first trace produced
`rip range [0x41c509..0x41c509]`, one address, and every conclusion drawn from it
was worthless. It is worth stating exactly why that mattered: I had already
written down `_dl_random == 0` as a finding before noticing the probe could not
move.

**Now it steps, and the shape is the machine's.** `Contexts::STEP_BIT` (a `hal`
associated constant, so both ports answer and neither arch is named in the
kernel) carries x86_64's `(EFLAGS slot, 1<<8)` and aarch64's `(SPSR slot, 1<<21)`;
`resume_traced_with` sets or clears that bit on whichever register file the stop
saved; a `#DB` vector was installed (`trap_db`, signed `SIGTRAP` through a new
`FaultKind::Breakpoint` row); and `rust_trap` turns vector 1 into the tracer's
stop through a new `Kernel::step_trap` seam rather than into a signal. A resume
that is **not** a step clears the bit, or a tracee would trap for ever.

**What the working instrument then showed** (`build/scratch/zprobe/bp{7,8,9}.c`,
frame converted through `capture_trap_regs`/`restore_trap_regs` - the `TrapRegs`
block is *not* the ABI register file, its word 15 is `rip` where `uregs` keeps
`orig_rax`, and the first cast-based version faulted on step two):

- the step trace is real: 107 steps to `_dl_aux_init`, then on to the faulting
  call at `0x406552`;
- `__pointer_chk_guard_local` is **0 all the way**, and so are the four words of
  the `__exit_funcs` node the call dispatches through
  (`__exit_funcs = 0x4bb360` is inside `.bss`, `0x4baa40`, which is NOBITS -
  everything there starts zero and glibc fills it at run time);
- and **no `.init_array` constructor ever ran**: across the whole trace the
  instruction pointer never left `[0x402e40..0x41c560]`, so the table at
  `0x4b5160` was never entered.

So §4e's PTR_MANGLE reading was **a symptom, not the cause**: with the
constructors skipped, the guard and the exit-func list are still zero, and the
unmangled "pointer" is whatever those zeroes produce. The real question is why
`__libc_start_main` never reaches its `.init_array` loop - and that is where the
next pass starts, with an instrument that now works.

**Unpinned, and named**: `PTRACE_SINGLESTEP` has no claim yet. A pin needs a
tracee whose instruction stream the test can predict - a three-instruction
fixture, stepping and reading `rip` after each - and that fixture has to run on
both machines, whose step bits differ. The mechanism is in and the full gate is
green with it; the contract is not yet asserted.

## 4g. Two probe bugs, one real finding, and one still-open stop

§4f said "no `.init_array` constructor ever runs" from a trace, and §4e before it
said the pointer guard was zero. **Both readings were artifacts of the probes**,
and this section is the correction, because in this repository a wrong reading
written down is worse than no reading.

1. **The loop's break condition was wrong.** `bp9`/`bp10` broke on
   `rip >= 0x406552`, but `_dl_aux_init` lives at `0x41c560` - **above** that
   address - so the "we reached the faulting call" line fired on the *first*
   entry into `_dl_aux_init`, after 107 steps, and every "visited: all false"
   reading was the probe stopping early rather than the program skipping code.
2. **The reads happened before the instruction executed.** A single-step stop
   lands *on* the instruction, so reading `_dl_random` at `0x41c636` gives the
   value from before the store. Read at the *next* instruction (`0x41c63d`) it
   is right:

```
i=345 at _dl_aux_init store 0x41c636: rdx=0x3ff92ff0  _dl_random(after)=0
i=346 AFTER the store (0x41c63d): _dl_random=0x3ff92ff0
```

So **`_dl_random` is written correctly**, with `AT_RANDOM`'s own address, and
§4e's "the guard never got filled" was measuring nothing. What survives from
§4e is the *observation* - a static glibc program segfaults returning from
`main` (five boots, `rc=139`, `int main(void){return 0;}` is enough) - and the
`__exit_funcs` node reading four zero words, which is real but is a
consequence to be explained, not a cause.

**A real defect the probing did find** (and this one is in the kernel): a
`ptrace` stop whose `Stop::delivering` is `None` leaves the machine's pending
`SIGTRAP` in the task's signal set, so the tracer's *next* resume delivers it and
the tracee dies where the tracer meant to continue it. Measured as every probe
ending `ended sig=5` on its first `PTRACE_CONT`. `step_trap` now sets
`delivering: Some(SIGTRAP)`; the **exec** stop after `PTRACE_TRACEME` still does
not, which is why the same symptom survives for a tracer that plants a
breakpoint in a freshly-exec'd child. That is the next thing to fix, and it has
nothing to do with Chromium.

**Where the static-exit question stands**: the instrument now works (single-step
is real, and reads must be taken *after* the instruction), `_dl_random` is
confirmed correct, and the faulting `call *%rax` in `__run_exit_handlers`
dispatches through an `__exit_funcs` node that is still zero at that moment. The
next pass should read the guard and the node **at `0x406552` with after-execution
timing**, which the two bugs above prevented every earlier attempt from doing.

## 4h. A planted breakpoint is the tracer's stop, and the exit fault is located

Two more `ptrace` defects fell out of making the instrument honest, and with both
fixed the static-exit question is finally narrowed to a **specific instruction
range** rather than a guess.

**1. A planted `int3` killed the tracee.** `PTRACE_POKETEXT` writes `0xcc` over an
instruction; the tracee executes it; this kernel signed it `SIGTRAP` and the
**default disposition killed the process** - so a tracer could plant a breakpoint
and then watch its subject die on the first resume. Linux instead parks the
tracee and reports the stop to the tracer, and it rewinds `rip` by one so
`PTRACE_GETREGS` answers the byte the tracer wrote (which is what lets a tracer
restore the original instruction and continue). Both halves are now there.

**The rewind is the tracer's, not the program's** - and getting that wrong cost a
gate run: applying it unconditionally put a program's *own* `int3` back on itself
for ever, and `t-trap-at-trap` hung at
`traps: … breakpoint ip:43abc4` until its budget ran out (338/338 → `FAIL
t-trap-at-trap timeout=120s`). It is gated on `tracing_self()` now, and the gate
is green again. The lesson is the repository's own: a change to how a trap is
*signed* is a change to every program that handles `SIGTRAP`, not only to the
tracer's path.

**2. Where the static-exit fault actually is.** With breakpoints that work, three
stops bracket the exit (`build/scratch/zprobe/near.c`,
`build/scratch/zprobe/final.c`):

```
planted; guard at start = 0
AT 406552 (the faulting `call *%rax`): guard=0x9740cec rax=0x402f80
  __exit_funcs=0x4bb360  node: [0]=0 [1]=0x1 [2]=0x4 [3]=0x6dfcce880000
HIT after call_fini at 0x406554
HIT loop head       at 0x40645b
DIED sig=11
```

Read what that overturns: at `0x406552` the guard is **non-zero**
(`0x9740cec`), `rax` is **`0x402f80 = call_fini`** - a real function, unmangled
correctly - and the `__exit_funcs` node **has content**. So §4e's "the guard is
never filled" and §4f's "no constructor runs" are both dead: the machinery works
up to and including `call_fini`. The fault is **after** it: `call_fini` returns
cleanly, the loop head at `0x40645b` runs, and the `jne 0x4063d0` at `0x406465`
takes a **second trip** through the handler loop - because `__new_exitfn_called`
changed, i.e. something registered an atexit function during `call_fini` - and
that second trip dispatches a pointer that faults.

That is the next measurement, and it is a narrow one: read the node the second
trip dispatches from, at its own `call *%rax`, with the timing lesson of §4g
applied (read *after* the instruction).

## 4i. The second trip dispatches `ef_at`, and the probe's entry arithmetic was wrong

§4h ended with a narrow question: read the node that the second trip through
`__run_exit_handlers` dispatches from. Measured
(`build/scratch/zprobe/{trip2,rd}.c`, breakpoints at `0x4063ff` and `0x406427`):

```
DISPATCH trip 1: r15(node)=0x4bb360 rax(count)=0x2
  after shl/add: rax=0x4bb380 (index*32 + node)
  entry=0x4bb380  [0]=0 [1]=0 type(+0x10)=0x4 fn(+0x18)=0x998f35090046cc7d
DIED sig=11
```

Two facts, and one of them is mine, not the kernel's:

1. **The dispatched entry is flavor `4`** - `ef_at`, an `atexit`-registered
   function - and it is dispatched through `0x406520`, which takes `+0x18`, does
   `ror $0x11` over the guard and calls it. That is the branch that faults.
2. **The value at `+0x18` is not a pointer.** `0x998f35090046cc7d` unmangles to
   `0x663eccc793f08ccf` under the guard read at that moment, and its low 24 bits
   (`0x46cc7d`) land inside `.text` - in `__mpn_impn_sqr_n_basecase`, a GMP
   routine with nothing to do with exiting. That is the signature of reading a
   **struct field that is not the one I think it is**, not of a corrupted pointer.

**And that is what it was.** glibc's `struct exit_function` is
`{ flavor; fn; ... }` laid out from `fl_entry`, and the entries of one
`exit_function_list` begin at `node + 0x20` - while the dispatch arithmetic is
`node + index*0x20`. With `count = 2` the code's last index is 1, so it reads
`node + 0x20`, **entry 0**. The probe read `+0x10`/`+0x18` off *that* address
believing it was entry 1's `flavor`/`fn` pair, so it reported entry 0's
neighbouring words as if they were a mangled function pointer. A wrong field
offset in the instrument, for the fourth time in this investigation.

**So the honest state of the static-exit question**: the machinery up to and
including `call_fini` is confirmed working (guard non-zero and correct there,
`rax = call_fini`), the second trip is confirmed to dispatch a flavor-`4` entry
through the guard-mangling path, and **the value it actually dispatches has not
yet been read correctly**. The next probe must compute the entry address the way
glibc does (`node + index*0x20`, where index is `count - 1` and entry 0 lives at
`node + 0x20`) and read `flavor`/`fn` from *that*, or better, read the pointer
out of `%rax` at `0x406552` after the `ror`/`xor` pair has run - the register,
not a guessed struct offset.

**What this section is for**: four rounds of this investigation have now produced
a wrong reading from a probe (the `>=` break condition, reads taken before the
instruction, and twice a wrong struct offset). The pattern is worth naming: every
one was found by asking *what would this probe print if my assumption about the
layout were wrong*, and every one cost a round. The instrument is the thing to
verify first.

## 4j. `call_fini` returns cleanly; the fault is one instruction into the next dispatch

§4i's probe misread the entry, so this pass read the **register** instead of a
guessed struct offset, and then walked the whole exit with breakpoints.

**Everything through `call_fini` is correct** (`build/scratch/zprobe/{reg,reg2,fin,ret}.c`):

```
CALL #1: rax=0x402f80 (guard non-zero)          <- call_fini, unmangled correctly
HIT fini loop call      at 0x402fb0  (rbx=0x2 r12=0x4b5168 rax=0x4b5170)
HIT __do_global_dtors_aux at 0x402f00
HIT deregister_tm_clones  at 0x402e90
HIT __deregister_frame_info at 0x47cb00
HIT _fini               at 0x47f630
AT _fini's ret: rsp=0x3fea6a08  [rsp]=0x406554      <- the right return address
  after the ret: rip=0x406554                        <- and it lands there
```

So the whole `.fini_array` walk runs, `__deregister_frame_info` is called with
its `.eh_frame` argument, `_fini` returns to exactly `0x406554`, and `.fini_array`
holds two valid code pointers (`0x402f00`, `0x402dc0`). Nothing here is broken.

**The fault is the next dispatch, and it is bracketed to one instruction.** From
`0x406554` the single-step trace runs cleanly to `0x4063f8` and stops:

```
step  9: rip=0x4063e9  rax=0x1     <- sub $1
step 10: rip=0x4063ed  rax=0       <- count is now 0
step 11: rip=0x4063f4
step 12: rip=0x4063f8  rax=0       <- shl $0x5 of 0
   (no step 13: the process dies here)
```

`shl $0x5` of 0 is 0, `add %r15` makes the entry address **`0x4bb360` - the node's
own header**, not an entry - and `0x4063ff` then reads `+0x10` (`0x4bb370`, inside
`.bss`, which is mapped and reads zero). A zero flavor matches none of the three
`cmp`s, so `0x40641b`'s `jne` sends control back to `0x4063dc`, which reads
`0x8(%r15)` - the count - and loops. **That is where the run ends**, and the next
pass must read the count and the entry address at `0x4063dc`/`0x4063e9` on the
*second* visit with breakpoints (not single-step, which is far too slow here).

**The question to ask next** is therefore narrow and testable: is `count` at
`node + 0x8` actually decrementing, or is `exited`/`ef_free` re-arming it? A node
whose count never reaches zero would walk its header for ever, and each pass
reads a "flavor" out of whatever neighbours `+0x10` - which is exactly the shape
of the fault.

**What is now ruled out, with readings**: the guard (correct, non-zero, at the
call), pointer mangling (unmangles to a real function), `AT_RANDOM`
(`_dl_random` = its address), the `.fini_array` walk and `_fini`'s return, and
and `__exit_funcs` being empty (the shape of one node holds a flavor-`4` entry;
its `count`/`flavor` were read with the wrong offsets in §4i, so what that node
*contains* is not yet claimed). §4e's and §4f's earlier stories are fully
retracted.

## 4k. The dispatches point at `call_fini` twice, and the second one never returns

§4j left one question: is the node's `count` decrementing, and what does each
dispatch actually call. Read from the register, at the mangle pair itself
(`build/scratch/zprobe/{same,first,dump,cnt}.c`):

```
mangle site: rax(mangled)=0x1b185b1a3aed5ed4 guard=0xaf6a0d8c2dcd32f6
             -> unmangled=0x402f80     in .text? YES
   after ror+xor: rax=0x402f80
```

**`0x402f80` is `call_fini` again.** So the entry the exit loop dispatches is
glibc's own `__cxa_atexit(call_fini, dso, …)` registration - the one that runs
the *finalisers* - and what happens is:

```
LOOP count=0x2
  CALL call_fini #1
  DIED (the RET is never reached)
```

**The node's layout, now read whole rather than inferred** (`dump.c`, twelve words
from the node):

```
node=0x4bb360  count=0x1  rax(entry)=0x4bb380
  +0x08 = 0x1            count
  +0x10 = 0x4            entry 0 flavor  (ef_at)
  +0x18 = 0xbd39...2594  entry 0 fn      (mangled: unmangles to call_fini)
  +0x20 = 0
  +0x28 = 0
  +0x30 = 0x4            entry 1 flavor
  +0x38 = 0xbd39...2594  entry 1 fn      (call_fini too)
```

So the header is `next@0x0`, `count@0x8`, and the entries begin at **`+0x10`**,
each `0x20` bytes - the dispatch arithmetic `node + index*0x20 + 0x10` is
**correct**, and §4i's "the probe misread the entry" was right about the probe and
wrong about the code. Both flavours are `4` and both functions are `call_fini`.

**That is a recursion, and it is the fault.** `call_fini` walks `.fini_array` →
`__do_global_dtors_aux` → `deregister_tm_clones` → `__deregister_frame_info` →
`_fini` → returns into `__run_exit_handlers`, which dispatches the *next* entry -
also `call_fini` - and re-enters it. On Linux this terminates; here the second
call never returns, and the process dies with `SIGSEGV` at the depth the machine
can still reach.

**What is NOT yet established** is which half is wrong on this machine: whether
`call_fini` should be registered twice at all (a `DT_NEEDED`/`__cxa_finalize`
question), or whether the *first* invocation does not reach the state that makes
the second a no-op. The instrument to tell them apart is a breakpoint on
`0x406554` (the return) with the call site left **un**patched, which the last
probe could not do because it had patched both - the run above `DIED` with the
`RET` breakpoint never hit, and an `int3` planted over the `call *%rax` is itself
part of that picture.

**One more probe defect, recorded so it is not repeated**: patching both the call
site and its return address makes "did it return" unanswerable, because the call
site's `int3` replaces the call. Every breakpoint experiment that asks a
*control-flow* question needs one patch at a time.

## 4l. `call_fini` returns, the guard byte works, and the fault is inside the first `dtors` call

§4k's last probe patched a call site *and* its return, which makes "did it return"
unanswerable. With **one patch at a time** (`build/scratch/zprobe/{one,w,two}.c`)
the answers are clean:

```
RETURN #1 from call_fini, sp=0x3ffd5a10  count now=0x1
DIED sig=11 after 1 return(s)
```

So `call_fini` **does** return, and the count is 1 by then - the entry was
consumed before the call, as `0x4063f4` stores it. The node is decrementing
correctly.

**The `completed.1` guard works, and §4k's recursion story is wrong.** Read
immediately after its store:

```
AFTER the movb: completed.1=0x1
after pop/ret:  completed.1=0x1
```

The byte is set and it persists, so a second `call_fini` would find it and take
`__do_global_dtors_aux`'s early `ret` at `0x402f38`. A node whose both entries are
`call_fini` is therefore **not** an infinite recursion - and §4k's model of it is
retracted here.

**Where it actually dies.** Breakpoints at `call_fini`'s entry, the
`.fini_array` call, and `__do_global_dtors_aux`'s entry:

```
call_fini ENTRY          sp=0x3f948a08 rbx=0x2 completed.1=0
fini_array call          sp=0x3f9489f0 rbx=0x2 completed.1=0
__do_global_dtors_aux    sp=0x3f9489e8 rbx=0x1 completed.1=0
DIED sig=11
```

Three hits, then death - inside `__do_global_dtors_aux`'s **first** invocation,
after `completed.1` was read as 0 (correct for the first pass). What that body
does, in order: `cmpb completed.1` (0, so fall through) → `deregister_tm_clones`
(measured safe: `0x4baa28 == 0x4baa28` so it takes its `ret` immediately) →
`cmpq $0, 0x4b8f50` → **if non-zero**, `mov $0x49c178,%edi` and
`call __deregister_frame_info`. That function reads `[0x49c178]` (inside
`.eh_frame`) and, when the word is non-zero, tail-jumps into
`__deregister_frame_info_bases` - the one remaining branch that has not been
measured.

**So the next measurement is one read**: `[0x49c178]` at that moment, and then
whether `__deregister_frame_info_bases` is entered. Both are a single breakpoint
each (`0x47cb09` and `0x47bf70`), and the answer decides between "the frame-info
list is malformed" and "the call itself is refused".

**Probe discipline, now written into the method**: one patch per question. Every
run in this section that mixed a call-site patch with a return-site patch could
not answer the control-flow question it was built for, and one of them produced
the wrong "it never returns" reading that §4k was written on.

## 4m. The frame-info registration is called and does not land - the defect is named

§4l asked two questions and both are answered, which closes the search for the
static-exit fault's *location*:

```
AT the [rdi] read: rdi=0x49c178  [rdi]=0x5c0000001c
ENTERED __deregister_frame_info_bases (rdi=0x49c178)
```

So the `.eh_frame` word is a well-formed CIE length (`0x5c0000001c`), not a
zeroed hole, and the deregister path **is** entered. Inside it, the first act is
`btree_remove(&registered_objects, 0x49c178)` at `0x47bf83`, and
`registered_objects` lives at `0x4c0270` - inside `.bss`, which starts all-zero.

**And that is the defect, measured:**

```
at exec stop: GOT[0x4b8fc8] = 0x47c990
frame_dummy:  GOT[0x4b8fc8] = 0x47c990  -> WILL REGISTER
after frame_dummy: registered_objects head = 0
```

`frame_dummy` is `.init_array`'s first entry and its whole job is
`__register_frame_info(0x49c178, &registered_objects_node)`; its gate is the GOT
slot at `0x4b8fc8`, which holds the function's address (`0x47c990`), so the branch
is **taken** and the call **is made**. Yet the tree head is still zero afterwards.

So the chain is: the registration call runs and leaves the btree empty → the
finaliser's `btree_remove` walks a tree that was never populated → `get_pc_range`
on a null/absent node → `SIGSEGV` in `__deregister_frame_info_bases`. The
breakpoint at `0x47bf70` proved the entry; the tree being empty is what the
death follows from.

**Why `__register_frame_info` does not land is now the single open question**, and
it is narrow: whether the call is entered at all (a breakpoint at `0x47c990`
answers it), and whether its internal `btree_insert` is reached. `0x47c990`'s
first acts are a NULL/zero-length guard on `%rdi` (`test %rdi,%rdi`, `mov (%rdi)`
= `0x5c0000001c`, so non-zero - it does not take the early `ret`) and then the
node initialisation into `(%rsi)`. A breakpoint on the insert call is the next
measurement.

**What is now established beyond doubt about this defect**: it is not `AT_RANDOM`,
not pointer mangling, not `_dl_random`, not `.fini_array` contents, not `_fini`'s
return, not infinite recursion, and not the `.eh_frame` data being malformed. It
is a **registration that does not register**, and every earlier story in §4e-§4k
was a symptom read one layer too high.

**And it is very plausibly not a libc problem at all.** A `.bss` write that does
not appear to stick is the shape this repository has been bitten by before
(`docs/notes/` §9.1: a `static` with a zero initializer and no writer lands in
`.rodata`, and a write to it faults or is lost). `registered_objects` is
`.bss`-resident and starts zero, and `0x4c0270` sits **past** the point where the
loader's `.bss` mapping is known to be correct for this image - the exact
question a static binary with a 0x58e8-byte `.bss` at the end of its last LOAD
would ask of a kernel that maps `.memsz` correctly or does not.

That is the next thing to test, and it is a kernel measurement, not a libc one:
write a byte into the last page of this image's `.bss` from userland and read it
back.

## 4n. `.bss` writes are fine, the registration works, and the fault is the second `btree_insert`

Three hypotheses from §4m fell in one pass, each to a reading.

**`.bss` is not the problem.** A probe that writes every page of a 1 MiB `.bss`
and reads it back (`build/scratch/zprobe/bss.c`):

```
__bss_start=0x4bb000 _end=0x5c1888 span=1075336 bytes
page writes: 263 pages, 0 did not stick, first at +-1
last byte 0x5c1887: wrote 0xa5, read 0xa5
```

263 pages written and read back, the last byte included. The kernel maps
`p_memsz` correctly and a `.bss` write sticks. §4m's "`.bss` write that does not
stick" is retracted.

**The frame registration does work.** §4m read `registered_objects` after
`frame_dummy` and saw zero; that was a **timing artifact of 60 single steps**,
which do not reach the insert. With breakpoints at the insert itself:

```
register_pc_range_for_object  head=0
btree_insert                  head=0
after btree_insert            head=0x4c2160      <- the tree IS populated
```

**And `get_pc_range` returns a correct range.** Breaking it and its caller:

```
get_pc_range ENTRY rdi=0x4baa60
after get_pc_range: [rbp-0x20]=0x4010c0 [rbp-0x18]=0x47f62d
taking the registered_frames insert path
DIED sig=11
```

`0x4010c0..0x47f62d` is exactly this image's `.text`. So the unwind tables are
read correctly, the object is registered in the btree, and the pc-range is
extracted.

**The fault is the second `btree_insert`** - the one into `registered_frames` at
`0x47c057`, which runs only when the pc-range is non-empty (it is). That is the
last unmeasured step, and it is one breakpoint away: the entry is `0x47aab0` with
`%rdi = 0x4c0290`, and its first act is
`version_lock_lock_exclusive(&tree->lock)` on `0x4c02a0`, whose slow path falls
back to the global `version_lock_mutex` at `0x4c0300`.

**What is left is a lock question, and it is testable in one run**: whether
`registered_frames`' lock word is already held when that insert begins. Two
`btree_insert`s are made against **different** trees (`0x4c0270` and `0x4c0290`,
locks at `0x4c0280`/`0x4c02a0`), so a self-deadlock would mean they are not
different after all - or that the first insert leaves the *global* mutex held.
A single read of `[0x4c02a0]` and `[0x4c0300]` at `0x47aab0` answers it.

**Honest tally of this investigation**: six wrong readings have now been found
and retracted in the course of it (a `>=` break condition, reads taken before the
instruction, three wrong struct offsets, and a 60-step "registration does not
land"), plus one wrong model (infinite recursion). Every one was corrected by a
reading, not by argument, and each correction is recorded at the point it was
overturned rather than edited away. That is the only way this file stays usable
to whoever picks it up next.

## 4o. The last `.bss` page is filled with `0xff` at the moment of death

§4n ended on a lock question. The locks are not the fault, and the answer is
stranger: **a page of the process's own `.bss` is overwritten with `0xff` as it
dies.**

Measured with a sentinel, a value no code in this program writes
(`build/scratch/zprobe/{lock,ff,sentinel,lastlive,alive}.c`):

```
exec:              obj.root=0 obj.lock=0 frm.root=0
insert entry rdi=0x4c0270
after insert #1:   obj.root=0x4c2160 obj.lock=0x4 frm.root=0     <- all correct
DIED sig=11
death: obj.root=0xffffffffffffffff obj.lock=0xffffffffffffffff frm.root=0xffffffffffffffff
```

The btree insert **works** the first time: root set to a real node, lock word
`0x4` (a version, unheld - exactly what `version_lock_lock_exclusive` leaves). The
second insert at `0x47c057` is where it dies, and by then three separate globals -
`registered_objects` at `0x4c0270`, `registered_frames` at `0x4c0290`, the global
mutex at `0x4c0300` - are **all** `0xffffffffffffffff`.

**A sentinel proves it is an overwrite, not a stale read.** Stamping
`0x5e571e1100000001` into that page through `PTRACE_POKEDATA` and sampling at
every stop:

```
stamped [0x4c0300]=0x5e571e1100000001 (read back 0x5e571e1100000001)
stop 0: alive=1 sig=5 sentinel=0x5e571e1100000001
stop 1: alive=1 sig=5 sentinel=0x5e571e1100000001
stop 2: alive=0 sig=-1 sentinel=0xffffffffffffffff
```

Two live stops see the sentinel intact; the stop that reports the death sees the
whole page as `0xff`. And the same value is read **after the reap**, so it is not
a reading of a torn-down address space either (`lastlive.c`).

**Why this matters**: `0x4c0270..0x4c0328` is the **last page** of this image's
`.bss` (`_end = 0x4c0328`, page base `0x4c0000`), i.e. the tail of the last
`PT_LOAD`'s `p_memsz` - the part of the image with no file bytes behind it, which
the loader has to create by zero-filling. Everything the exit path needs lives on
that one page. A kernel that either mis-sizes the last page's frame, or reuses a
frame that is still mapped, would produce exactly this: correct for the whole run,
then the content of one page replaced by another owner's `0xff` fill at the end.

**`.bss` writes themselves are fine** (§4n: 263 pages written and read back, the
last byte included), so this is not a general mapping failure - it is specific to
what happens to that page around the death.

**The next measurement is a kernel one, and it is small**: whether a byte written
to the last page of the image's `.bss` survives a `SIGSEGV`-triggered death at all
when *no* tracer is attached - i.e. is `0xff` the *fault path's* doing (a frame
handed back and re-used while still mapped) or a property of this process only.
The fixture is a static binary that stamps its own `.bss` tail, faults
deliberately, and a parent with a core-dump-free `waitpid` that reads the page
through `/proc/<pid>/mem` before reaping. If the sentinel survives there and is
destroyed only under `ptrace`, the story is about stops; if it is destroyed in
both, it is about death.

**Honest status**: this is the first reading in the whole investigation that
points at the **kernel's own page lifetime** rather than at libc or at a probe.
It is not yet a diagnosis - the `0xff` fill has not been found in this kernel's
source (there is no `0xff` poison in `mm` or `child_exit`), so either it comes
from a path not yet read, or from a frame that was freed and re-filled by an
allocator this tree does share. That is what the next run decides.

## 4p. The `0xff` was the probe's own error return, and TLS is fine

§4o's headline - "the last `.bss` page is filled with `0xff` at the moment of
death" - is **wrong, and it was the probe.** Two readings settle it.

**`ptrace` returns `-1` with an errno when it cannot read, and my probe cast that
to an unsigned word.** With the return value honoured
(`build/scratch/zprobe/{strict,pre,notrace}.c`):

```
stop 0: alive=0 peek_ok=0 val=0 errno=3
```

The stop that reports the death is not a stop at all - the task is gone - and
`PTRACE_PEEKDATA` answers `ESRCH`, whose `-1` is `0xffffffffffffffff`. Every
`0xff...ff` in §4o is that sentinel read as data. Read through `/proc/<pid>/mem`
instead, the same page answers `0x5e571e1100000001` while alive and `EIO` at
death, never `0xff`.

**And `ESRCH` is Linux's own answer there**: measured on the host
(`build/scratch/zprobe/lx.c`), `open("/proc/<pid>/mem")` on an unreaped zombie is
`-1 ESRCH` on Linux 7.3.4 too.

**TLS is not the defect either.** §4p's momentary suspect was `%fs` being zero,
because `PTRACE_GETREGS` reported `fs_base=0`. That field is `uregs::FS_BASE`
(`src/syscall/linux/abi.rs:1273`), which **nothing in this kernel ever writes** -
`ARCH_SET_FS` stores the base on the task and calls `hal::set_thread_pointer`,
the register file's slot stays zero. A probe reading it reads a constant. The
kernel's TLS works:

```
tlsvar = 0x1234
after write = 0x5678
```

So `%fs` is live, per-thread variables have their own copy, and glibc's
`__libc_setup_tls` reaches `ARCH_SET_FS` successfully.

**Where that leaves the defect - and it is a real one.** With one patch at a time
and the return values honoured:

```
AT 47c057 (2nd insert): obj.root ok=1 0x4c2160  frm.root ok=1 0
btree_allocate_node: rdi(tree)=0x4c0270 rsi=0  tree+8(freelist)=0
  after malloc: rip=0x40b127 rax=0
```

`btree_allocate_node` calls `__libc_malloc(0x100)` and gets **NULL**, then writes
through it at `0x47a983` with no null check (`movq $0x1,(%rax)`) - a store to
address 0, which is the `SIGSEGV`. And `malloc(0x100)` is not exhausted:

```
allocated 4000 blocks of 0x100 and filled them
malloc(64MiB) = 0x7edf27a80010 errno=0
filled 64MiB ok
```

So the open question is now sharp and entirely inside `__libc_malloc`: why it
returns NULL for 0x100 bytes **at that moment** - during `frame_dummy`, i.e. from
inside `.init_array`, before `main` has run - when the same size succeeds
thousands of times afterwards. The next measurement is the malloc path's own
state at that call: `mp_` at `0x4b9120` and the TLS slot it dereferences at
`%fs-0x50`.

**Tally**: seven wrong probe readings retracted (a `>=` break condition, reads
taken before the instruction, three struct-offset guesses, a 60-step sampling, and
this `-1`-as-data), plus two wrong models (infinite recursion, `.bss` page
clobbered). The instrument has been the harder subject in every one of them.

## 4q. `malloc`'s arena resolves correctly, and the NULL is past the bin lookup

§4p left one question: why `__libc_malloc(0x100)` returns NULL during
`frame_dummy`, when the same size succeeds thousands of times afterwards. This
pass narrows where inside `malloc` it happens, and clears the parts that are fine.

**The `%fs`-relative arena lookup is correct.** Breaking right after the
`mov %fs:0xffffffffffffffb0,%rcx` at `0x40b154` (one patch, return values
honoured, `build/scratch/zprobe/{mp,fs2,f3}.c`):

```
fs-load gave rcx=0x486ec0  (arena) ok=1 [arena]=0  rax(sz)=0x1d
```

`0x486ec0` is a real address in this image's data, so the TLS base is live and the
arena pointer it dereferences is right. `[arena]` being 0 is the empty first bin,
which is the normal state before the first allocation carves into it.

**And `malloc`'s own globals are sane at that moment:**

```
malloc#1 size=0x6  mp_+0x78 ok=1 0x411  mp_ ok=1 0x20000  mp_+0x20 ok=1 0
malloc#2 size=0x10 mp_+0x78 ok=1 0x411  mp_ ok=1 0x20000  mp_+0x20 ok=1 0
```

`mp_` holds a real value (`0x20000`), the mmap threshold beside it is `0x411`, and
both small requests reach the size-class branch at `0x40b138` and complete. So the
heap's own bookkeeping is initialised by the time `frame_dummy` runs.

**What that leaves**: the failing `0x100` request does not die in the arena
lookup, the `mp_` reads, or the TLS base - it dies after the bin chain is walked
and a chunk is carved, or in the path taken when the bin is empty
(`0x40b196`'s early return, which the caller then dereferences). The distinction
matters: the first would be a chunk-header bug in glibc's view of this
machine's memory, the second would be `malloc` legitimately returning NULL - and
only the second is consistent with "it works later".

**One probe note, so the next pass does not repeat it**: reading `%rsi` one
instruction after `0x40b15d` returned `0x4844fe` on every call - a code address,
not a bin index - because the single-step window landed past the `lea` that sets
it. A stop's register set is only valid for the instruction the stop is *on*;
sampling one instruction later reads a different program point. That is the same
class as §4g's timing lesson, one layer finer.

**Tally**: eight wrong probe readings now, all from the instrument. The single
kernel-side fact that has survived every retraction is still §4p's: a static glibc
image reaches `btree_allocate_node`, gets NULL from `malloc(0x100)`, and stores
through it at `0x47a983` with no null check.

## 4r. `ifunc` is fine, `_exit` is fine, and the fault is a second `call *%rax`

§4q left `malloc` returning NULL unexplained. This pass chased two suspects and
**cleared both**, leaving one clean bracket around the fault.

**`IRELATIVE` is not the kernel's to resolve, and I implemented it wrongly before
noticing.** The image carries 22 `R_X86_64_IRELATIVE` records - glibc's `ifunc`
slots for `memcpy`, `strlen`, the `str*` family - and it is tempting to conclude
the loader must call the resolvers. It must not: this binary has **no
`PT_DYNAMIC`** and no dynamic section (verified with `readelf -lW`/`-dW`), so its
relocations live in `.rela.plt` and are applied by glibc's own `__libc_csu_irel`,
which is an ordinary `.init_array` constructor. A stub-based implementation was
written, measured, and **reverted** - and the measurement that proved it wrong is
the useful part:

```
at exec: GOT[0x4b8f40] ok=1 0x1000000
at main(): GOT ifunc slots:
  [0x4b8f40] = 0x4668b0      <- __wcslen_ifunc's choice
  [0x4b8f48] = 0x431950
  [0x4b8f80] = 0x40cdc0
  ...
```

Every slot is a real code address by the time `main` runs, and the value at exec
(`0x1000000`) is what the static linker pre-set. So `.init_array` **does** run -
`_IO_stdfiles_init` is its other entry and `printf` works - and `ifunc` resolves.
§4f's "no `.init_array` constructor ever runs" is dead for the second time, now
with a GOT dump instead of a step trace.

**And `_exit` is fine.** On the current kernel:

```
--- t (_exit(0)) ---        about to _exit(0)   rc=0
--- m (printf, return) ---  hello               segfault   rc=139
--- m3 (bare return) ---                        segfault   rc=139
```

A program that calls `_exit(0)` leaves cleanly; one that *returns from `main`*
crashes. That difference is entirely inside glibc's exit path, and it is the same
distinction §4e opened with - now measured on a kernel that has every ptrace fix
in this file.

**Where the fault is.** With one breakpoint at the mangle pair:

```
entry word(rax)=0x650f24e8c0d8cb72 guard=0x65b9328792344fec -> unmangled=0x402f80
  is that a code address? YES
```

The first dispatch of `__run_exit_handlers` resolves correctly to `call_fini`, so
the guard, the mangling and the node's first entry are all sound. The crash comes
**after** it, and the two runs put it in different places - `0x7e47...398` in one,
`0x3fcb4b98` (inside the user stack's page range) in another - which is the
signature of a value read from a structure being called as a function, with the
structure's contents varying run to run.

**So the bracket is now**: first dispatch correct → `call_fini` runs → something
in the second pass calls a value that is not code. The next measurement is the
same register read one dispatch later, which the `flame` probe already has the
shape for.

**Tally**: nine wrong readings or wrong turns retracted (the `>=` condition, reads
before the instruction, three struct-offset guesses, 60-step sampling, `-1` as
data, a wrong `.bss` clobber model, a wrong `IRELATIVE` implementation), and one
implementation written then reverted. The instrument - and my own structural
assumptions about it - has been the harder subject every time.

## 4s. The exit loop never advances: `count` reads 2 at every dispatch, `rsp` never moves

§4r bracketed the fault to "the second `call *%rax`". This pass reads the loop
directly, and the answer is not a bad pointer at all - it is a **loop that does
not advance**.

Two breakpoints, one before the count is decremented (`0x4063dc`) and one after
(`0x4063ff`), both printing the node's own count word at `0x4bb368`
(`build/scratch/zprobe/{cx,cnt2,deep}.c`):

```
BEFORE decrement: count=0x2 rsp=0x3ff69a10
BEFORE decrement: count=0x2 rsp=0x3ff69a10
BEFORE decrement: count=0x2 rsp=0x3ff69a10
   ... 12 times, identical
```

and, watching the dispatch itself:

```
dispatch  1: count 0x1  flavor=0x4  rsp=0x3f86aa10
dispatch  2: count 0x1  flavor=0x4  rsp=0x3f86aa10
   ... 12 times, identical
```

**Three things follow, and they rule out the previous story.**

1. **`count` is 2 before the decrement and 1 after it**, every time - so the
   store at `0x4063f4` *does* land, and by the next dispatch the word is **2
   again**. Something re-arms it between iterations. §4k's "the second call never
   returns" and §4r's "a structure value called as a function" were both reading
   the eventual death, not the cause.
2. **`rsp` is identical at every dispatch.** So this is not recursion and not
   stack growth - it is one loop spinning, which is why the crash takes as long
   as it does and why the earlier probes saw the same mangled value ten times.
3. **The same entry is dispatched every time** (`unmangled=0x402f80`, `call_fini`,
   identical mangled word and guard). The loop re-enters the *first* entry forever.

**And the word itself is writable.** A program that writes those exact fixed
addresses and reads them back gets what it wrote:

```
before: 0
after write #1: 0xdeadbeef
after write #2: 0
[0x4bb000] = 0
after write: 0x1234
rmw store: 0x1
```

So §4p's ".bss writes" and this pass's fixed-address writes both work; the count
being 2 again is not a lost store.

**What that leaves, precisely**: something between one dispatch and the next
writes 2 back into `node + 8`. The candidates are `__new_exitfn` (which is what a
`__cxa_atexit` during exit would call - and `call_fini` runs the `.fini_array`,
whose constructors could register), or the loop reading a **different node** each
time whose header happens to look identical. The next measurement distinguishes
them in one run: break at the store `0x4063f4` and at whatever writes `0x4bb368`,
and compare the two write sites' addresses.

**Tally**: ten wrong readings or wrong turns retracted. The instrument has been
the harder subject in every single one, and this pass is the first that narrowed
by *eliminating a cause* (the store lands) rather than by finding a new suspect.

## 4t. Two of §4s's three conclusions survive; the third was the probe again

§4s concluded that `count` reads 2 at every dispatch. Two of its three readings
hold up; the third was produced by a defect in the probe, and the difference
matters for where the next pass looks.

**What still holds, re-measured:**

```
after store: node=0x4bb360 count=0x1 rsp=0x3fb69a10
after store: node=0x4bb360 count=0x1 rsp=0x3fb69a10
```

The store at `0x4063f4` lands (`count` is 1 right after it), and `rsp` is the same
on both visits, so this is still **one loop, not recursion**.

**What does not hold: "the same store site is entered repeatedly" is my own
re-arming, not glibc's loop.** `0x4063f8` is not the target of any `jmp` or
conditional branch in this image - checked with `objdump` - so a repeated hit on
it cannot be the program's control flow. It is the probe: the restore path is

```c
unsigned long o; pk(c, 0x4063f8UL, &o);
ptrace(PTRACE_POKETEXT, c, (void*)0x4063f8UL, (void*)o);
r.rip = 0x4063f8UL; ptrace(PTRACE_SETREGS, c, 0, &r);
```

and `pk` returns **0 without writing `o`** when the peek fails, leaving `o`
uninitialised; `POKETEXT` then writes whatever was on the stack over the
instruction, `rip` is set back to the patched address, and the breakpoint fires
again. A breakpoint harness must treat a failed peek as fatal, not as a value.

**And the `r15`/`rax` readings in that run are therefore the probe's own state,**
not evidence about the loop.

**What the kernel side shows, and it is a real finding to keep**: `PTRACE_SETREGS`
is applied on resume - `park` ends with
`*regs = with_table(|t| t.task(id).trace.regs).unwrap_or(snapshot)`
(`src/sched/runtime/trace.rs:582`), so a tracer's edit to `rip` does reach the
frame. That is why the earlier, correctly-written probes (which restored, stepped
one instruction, and re-armed deliberately) produced sane traces, and why this one
did not.

**Where that leaves the search.** The surviving facts are: `_exit(0)` leaves
cleanly and `return` from `main` does not; the first `__run_exit_handlers`
dispatch resolves correctly to `call_fini`; and `.bss`/fixed-address writes stick.
The next probe must re-arm breakpoints by **single-stepping over the original
instruction** rather than by restoring a word whose read it did not verify - and
read the count at the `0x4063dc` head, which the §4s probe did reach and did show
as 2.

**Tally**: eleven. The instrument, not the kernel, has been the subject of ten of
them.

## 4u. A fault's signal never reaches the tracer - the gap that hid every crash from me

§4t ended with "the next probe must re-arm correctly". It can, now
(`build/scratch/zprobe/clean.c` is a harness whose peek failure is fatal and
whose re-arm is a single-step over the original instruction), and its first
reading is clean and short:

```
head 0: count ok=1 0x2  rsp=0x3f9bea10  r15=0x4bb360
DIED sig=11 after 1 heads
```

**One pass through the loop head, then death.** No repetition - so §4s's "count
reads 2 every dispatch" was indeed the probe, and the loop runs *once*. The fault
is inside `call_fini`, not in a loop.

**And the reason every attempt to look at it failed is a kernel gap, not a probe
one.** A tracer that asks for the fault never gets it:

```c
ptrace(PTRACE_CONT, c, 0, 0);          /* then wait */
/* -> ended sig=11, with NO stop reported */
```

Linux delivers a faulting signal to a tracer as a **signal-delivery-stop**: the
tracer is woken with `WIFSTOPPED` and `WSTOPSIG == SIGSEGV`, reads the registers
and `PTRACE_GETSIGINFO`, and decides whether to pass it on. This kernel's trap
path calls `send_fault_signal` and then goes straight to

```rust
if crate::hal::kernel::disposition_is_default(sig) {
    crate::hal::kernel::die_of_fatal_signal(sig);
}
```

(`arch/src/arch/x86_64/idt.rs`, the vector-agnostic tail of `rust_trap`) - no
consultation of the tracer at all. So a traced process that faults **dies without
its tracer being told**, and every reading taken after that point was a reading of
a corpse: `rip=0x100`, `rsp=0x4ba140`, `rbp=0x1080000` in one run, and `0xffff…`
from a failed peek in another. That is the mechanism behind most of this file's
retractions: **the instrument was not merely imprecise, it was being handed
state from after the event it meant to observe.**

**This is a real, nameable ptrace gap and it is the next thing to fix**: a
faulting traced task must park in a signal-delivery stop before the signal is
acted on, exactly as `trace_signal_stop` already does for an ordinary signal
(`src/sched/runtime/trace.rs`), with the fault's `siginfo_t` record available to
`PTRACE_GETSIGINFO` at that stop. Once that lands, the crash that this whole
investigation has been circling becomes readable in one run: `rip`, the register
file and the return address, at the fault, instead of after it.

**Tally**: twelve. Ten of them were the instrument, one was a wrong model, one was
an implementation written and reverted - and this pass names the reason the
instrument kept being wrong.

## 4v. FIXED: a faulting tracee stops for its tracer - and the crash is inside `call_fini`

§4u named the gap. This pass closes it, and the first register set the tracer ever
saw at a fault answers where the crash is.

**The fix** is `sched::fault_stop`, offered from **both** fatal-signal paths -
`rust_trap` (the exception vectors) and `rust_page_fault` (`#PF`, its own
`die_of_fatal_signal`). Adding it to only the first looked like it had not worked
at all, because a `SIGSEGV` here is a page fault and takes the second path: the
diagnostic never printed once. That is the same "two doors" mistake §6.90 records,
and it cost one build cycle to find.

`fault_stop` parks the tracee in a signal-delivery stop with `delivering: sig`, so
`PTRACE_GETSIGINFO` answers the fault's own record and a resume that names nothing
drops the signal - the contract `trace_signal_stop` already has for an ordinary
signal. `SIGKILL` is exempt, as it is on Linux.

**And the reading it buys, at the fault, from a live process:**

```
STOP sig=11 rip=0x3ff0fba8 rsp=0x3fef8a08 rbp=0x3fef8a60 rax=0x3ff0fba8
      rbx=0x2 rcx=0 rdx=0x4c0280 rsi=0 rdi=0 r15=0x4bb360
```

- `rax == rip` and the page is unmapped: an **instruction fetch** at an address
  nothing maps.
- `r15 = 0x4bb360` (the `__exit_funcs` node), `rbx = 2` (its count),
  `rdx = 0x4c0280` (`registered_objects.lock`): we are **inside
  `__run_exit_handlers`'s dispatch**, not lost in libc.
- and the stack names the frame: `[rsp] = 0x406554`, which is exactly the return
  address `call_fini` leaves behind, with `[rsp+80] = 0x4b5160` and
  `[rsp+56] = 0x1`, `[rsp+72] = 0x2` - the array cursor and loop counters of
  `call_fini`'s own walk.

So the fault is **inside `call_fini`, while it walks the fini/init array and calls
an entry**: the address it calls is a **stack** address (`0x3ff0fba8`, just above
`rsp`), not a code address. `.fini_array` itself holds two valid pointers
(`0x402f00`, `0x402dc0`), so the bad value is not in the array - it is what the
walk computes or what a callee leaves in a register.

**What to do with this next, precisely**: `call_fini`'s loop body is `call
*(%r12,%rbx,8)` at `0x402fb0`, with `%r12 = &fini_array - 8` and `%rbx` counting
down from 2. A breakpoint on `0x402fb0` with the register set read there names
the index and the target on the very call that faults - and the tracer can now do
that, which it could not before this pass.

**Tally**: this is the first pass in the file whose result is a kernel
*capability* rather than a retraction. The tracer can see faults now; every
earlier reading of this crash was taken from a corpse because it could not.

## 4w. `call_fini` is clean; the first `atexit` entry holds a **stack address**

With §4v's `fault_stop` in, a breakpoint at `call_fini`'s loop body and `_fini`'s
`ret` produces a complete, trustworthy trace of the finaliser walk
(`build/scratch/zprobe/{loop2,after}.c`):

```
LOOP rbx=0x2 -> *(r12+rbx*8)=[0x4b5178] ok=1 0x402dc0
LOOP rbx=0x1 -> *(r12+rbx*8)=[0x4b5170] ok=1 0x402f00
_fini ret: rsp=0x3fee9a08 [rsp]=0x406554
```

Both `.fini_array` entries are read correctly and both are code
(`0x402dc0`, `0x402f00`); `_fini` returns to exactly `0x406554`. **`call_fini` is
clean** - it is not where the bad value comes from, and §4w's "the fault is inside
`call_fini`" is narrowed to "the fault follows it".

**The node right after that return** is where the bad value is:

```
after call_fini: count 0x1 | entry0 fn 0x1086e7c3289dbf21 | entry1 fn 0x108698e7c0cdbf21
                 guard 0xdf9088434c33cfe6
```

Unmangled with the guard read in the same stop:

| slot | mangled | unmangled | verdict |
|---|---|---|---|
| `node+0x38` (entry 1) | `0x108698e7c0cdbf21` | **`0x402f80`** | `call_fini` - correct |
| `node+0x18` (entry 0) | `0x1086e7c3289dbf21` | **`0x3fd25ba8`** | a **stack address**, not code |

So the registration machinery works: both entries carry plausible mangled words
and the guard unmangles one of them to exactly the function that was registered.
The **first** entry's function pointer unmangles to a stack address - which is
precisely the shape the fault has (`rax == rip` on unmapped stack memory), and it
is the same class of value as the `0x3ff0fba8` in §4v's register dump.

**How the slot is written, read from the binary** (`__internal_atexit`,
`0x406291`-`0x4062a8`):

```
xor  __pointer_chk_guard_local,%rbx     ; rbx = fn
mov  %r13,0x10(%rax)                    ; arg
rol  $0x11,%rbx                         ; mangle
mov  %r12,0x18(%rax)                    ; <- +0x18 receives %r12, NOT the fn
mov  %rbx,0x8(%rax)                     ; <- +0x08 receives the mangled fn
movq $0x4,(%rax)                        ; flavor
```

That is glibc's `struct exit_function` as this build lays it out: `flavor@0`,
`fn@8`, `arg@0x10`, `dso@0x18` - **sixteen bytes per entry from `+0`**, not the
`+0x10`-relative layout the dispatcher's arithmetic suggested. So the question is
now sharp and one breakpoint wide: **`__internal_atexit` ran with an `%r12` that
was a stack address**, or the dispatcher is reading a different slot than
`__internal_atexit` wrote. Breaking at `0x4062a0` (the `+0x18` store) and at
`0x406520` (the `ef_at` dispatch) in one run names both.

**And a correction to §4v**: its "the fault is inside `call_fini`" was wrong - the
walk is clean, and the death follows the return. That is the thirteenth reading in
this file to need correction, and the first that was corrected *by* the capability
the pass before it added.

## 4x. FIXED: `execve` did not zero `%rdx`, and that is the whole static-exit defect

The investigation that began at §4e with "a static glibc program segfaults
returning from `main`" ends here, and it ends at **one instruction**.

**The measurement.** A 38-byte assembly `_start` that writes the eight bytes of
its incoming `%rdx` to fd 1 and exits:

```
guest:  00000000  28 76 d7 40 9c 7e 00 00      -> %rdx = 0x7e9c40d77628
Linux 7.3.4:                                    -> %rdx = 0x0
```

**The chain, and every link is now measured**:

1. Linux's `execve` contract defines exactly two registers on entry to the new
   program: `%rsp`, and `%rdx` = the dynamic loader's finaliser, **zero when there
   is no dynamic linker**.
2. glibc's `_start` does `mov %rdx,%r9` and passes it to `__libc_start_main` as
   `rtld_fini` (verified in the binary: `0x402e46`, and `0x405c5e` reads the
   saved copy before `call __cxa_atexit`).
3. `__cxa_atexit` registers it, so it becomes an **exit handler**.
4. At exit, `__run_exit_handlers` **calls** it - and what the register held is a
   leftover pointer, not a function. Watched at registration:

```
REGISTER #0: fn(rbx)=0x3fcb4ba8 dso(r12)=0 arg(r13)=0xc   <- the bad one
REGISTER #1: fn(rbx)=0x402f80 dso(r12)=0 arg(r13)=0xc     <- call_fini, correct
```

`__internal_atexit`'s caller is `0x405c6e` inside `__libc_start_main`, and it is
`__cxa_atexit(saved_r9, 0, 0)` - the `rtld_fini` slot.

**The fix** is one line in `set_exec_return` (`arch/src/arch/x86_64/syscall.rs`):
`regs.rdx = 0`. That function already rewrote the frame's `rcx` (the entry) and
`user_rsp`; `%rdx` was the register the ABI also pins, and it was left carrying
whatever the pre-exec call had in it.

**Verified on the machine**, the three programs that used to exit `139`:

```
rdx at _start: 00 00 00 00 00 00 00 00
m3 (bare return):    rc=0
m  (printf, return): hello   rc=0
d  (atexit handler): HANDLER RAN   rc=0
```

**Pinned** by `t-exec-rdx`, which builds a 38-byte ELF in `/tmp` (hand-assembled
so the guest needs no compiler), forks it with a pipe on stdout, and asserts the
eight bytes are zero. **Counterfactual**: commenting out the one line reddens
exactly that claim with `got 0x3fdcce68` and leaves the neighbour green.

**And the accounting this file owes a reader**: this took thirteen wrong readings
to reach - a `>=` break condition, reads taken before the instruction, three
struct-offset guesses, a 60-step sampling, ptrace's `-1` read as data, a wrong
`.bss` clobber model, a wrong `IRELATIVE` implementation, a wrong recursion model,
a broken breakpoint restore, and two "the fault is inside X" claims that the next
pass overturned. **All thirteen were the instrument or the model, none was the
kernel** - and the defect itself, when it came, was a single register the ABI
pins and the loader did not write.

The `fault_stop` capability §4u named, and that §4v added, is what made the last
step possible: without a tracer that can see a fault, the bad value is invisible.

## 4y. Re-measured on the fixed kernel: Chromium's stderr is clean, and the trap site is confirmed

With `%rdx` fixed (§4x), the same headless run against the installed image:

```
=== ve=4513 vo=0 ===
--- CHECK/FATAL ---   (none)
last lines:
  crashpad file_io_posix.cc:145  open /sys/devices/system/cpu/cpu0/cpufreq/scaling_cur_freq: ENOENT
  crashpad file_io_posix.cc:145  open /sys/devices/system/cpu/cpu0/cpufreq/scaling_max_freq: ENOENT
```

That is a **new baseline**: no `CHECK`, no `FATAL`, and - for the first time in
this file - **no `ptrace` error at all**. Every crashpad complaint that earlier
passes chased (`EIO`, `no module mappings`, `Unexpected registers size`,
`No such process` storms, `Couldn't initialize main thread`) is gone. What remains
is a sysfs file this kernel does not have, which is the honest `ENOENT`.

**And the `traps:` line now names a site without any base arithmetic.** Two child
threads died at the *same* module offset:

```
traps: chromium[720] breakpoint ip:7d2b2d4f5127 ... in /usr/lib/chromium/chromium[9da2127,...]
traps: chromium[721] breakpoint ip:7ca006f74127 ... in /usr/lib/chromium/chromium[9da2127,...]
```

`0x9da2127` is a *mapping* offset, and with the executable LOAD's page-aligned
`p_offset` (`0x1e64000`) the file offset is `0xbc06127` - whose bytes are

```
0bc06123: cc          int3
0bc06124: 0f 0b       ud2
0bc06126: cc          int3
0bc06127: 0f 0b       ud2
```

**exactly Chromium's `IMMEDIATE_CRASH()` idiom**, and the same instruction class
§3s identified by hand. So the crash has not moved; what changed is that the
kernel reports it correctly on the first try.

**What this does and does not change about the Chromium question.** The kernel's
part of the chain now has *no* measurable defect left in it: the static-exit bug
that produced a storm of child deaths is fixed, crashpad's own calls all answer
correctly, and the surviving fault is the program's own `CHECK` at a named
instruction. The stderr still freezes and `--dump-dom` still yields 0 bytes, so
the browser still does not render - and the one instrument that would read *why*
is a crash handler that can inspect the CHECK's message, which is the `sized`
capability §4v's `fault_stop` now makes possible for the first time.

## 4z. FIXED: a traced task whose tracer passed the fault on now runs its own handler

Found while writing `t-ptrace-fault-stop` (§4v's pin), and it was the one shape in
the `fault_stop` family left open at §4v - named then, **closed here**. It is
recorded at this length because the section that named it stated a rule that was
never measured, and the measurement refuted the rule.

**The claim that was wrong, and how it got written.** §4z's first version said
"Linux's own answer for the handler case is that the handler does not run while the
task is traced - each pass-on is a fresh signal-delivery-stop, and only a tracer's
`PTRACE_CONT` **with signal 0** after that lets the tracee run the handler". That
came from `build/scratch/fsp`, whose handler could not repair the page: it printed,
returned, and the faulting instruction faulted again, so every resume produced a
`0x0b7f` stop and the probe read protocol where it was looking at its own fixture.
The identical-looking stops are **new faults**, not repeated delivery stops.

**The measurement that decides it** (`build/scratch/fsp2`, the same fork/trace/
fault fixture as a host Rust `std` program, Linux 7.3.4, two handler shapes):

| handler | what the tracer sees after one pass-on |
|---|---|
| prints `HANDLER`, returns without repairing | `HANDLER` printed, then a stop for **a new fault** at the same instruction, for ever |
| prints `HANDLER`, `mprotect`s the page, returns | `HANDLER` printed, then `EXITED code=7` - the child reached its own `_exit` |

So a pass-on **does** release the signal to the program's own handler, and it runs
at once, whether or not a tracer is watching. There is no second delivery stop.

**What this kernel did instead**, measured when §4z was written (diagnostics since
removed):

```
RSDIAG resumed id=7 signal=11 reported=Some(11)
FSDIAG sig=11 passed=true
PFDIAG2 sig=11 default=false
FAIL:  passing the signal on kills it (288, signaled false)
```

`passed_on` worked: the resume recorded it, `fault_stop` consumed it and returned
`false`, so the fault path was entered. It then asked
`disposition_is_default(SIGSEGV)` - `false`, the tracee has a handler - so
`die_of_fatal_signal` was skipped, and `deliver_at_trap`
(`src/syscall/linux/proc.rs`) **declined anything with a tracer**. The tracee was
therefore neither handed its handler nor ended; it re-faulted until
`fault_repeats(rip)` (`arch/src/arch/x86_64/idt.rs`) ended it at
`FAULT_REPEAT_LIMIT` with "died of SIGSEGV it could not be handed".

**The fix, and why it is this shape.** Two roads were open: let `fault_stop` build
the frame itself (it holds the `AbiRegs`), or narrow the trap door's refusal. The
second was taken, because the refusal's own reason is narrow and the fix should keep
it: a stop taken off a trap frame is a stop whose *syscall context* the tracer
cannot read (`docs/notes/` §2.13 - the aarch64 `there is no task 255` measurement),
which is why the door refuses a traced task at all. A **delivery** raises no new
stop, so it is not that question. The refusal now asks about the *signal*:

```rust
    if crate::sched::has_tracer(crate::sched::current()) {
        match crate::sched::released_fault() {
            Some(released) if crate::sched::deliverable_signal() == Some(released) => {
                // Spent here, before the frame is built: the licence is for
                // **one** delivery, and a second fault must earn its own.
                crate::sched::clear_released_fault();
            }
            _ => return false,
        }
    }
```

Four supporting pieces, each of them load-bearing:

- `Tracing::passed_on: Option<u8>` (`src/sched/runtime/task.rs`) records the number
  the tracer named at `PTRACE_CONT` - a resume is the *tracer's* syscall and the
  signal's effect belongs to the *tracee*, so the decision is recorded where it can
  be acted on. `sched::released_fault()` / `clear_released_fault()`
  (`src/sched/runtime/trace.rs`) are its readers, and `fault_stop` leaves the record
  standing when it is **this fault's own signal** (a resume that names a fault's
  signal hands the task back to the faulting instruction, so the same fault arrives
  a second time - parking again is how a tracee came to stop for ever at one
  address).
- `sched::deliverable_signal()` (`src/sched/runtime/child_signal.rs`) answers *which*
  signal is next without consuming it, so the door can ask "is the released one the
  pending one" before the frame exists. `take_deliverable_siginfo` destroys the
  answer.
- `requeue_keeping_record` replaces `queue_signal` in `resume_traced_with`: the
  fault's `si_code`/`si_addr` record is already queued by `send_fault_signal`, and
  `queue_signal` would overwrite it with `SI_USER` - telling the handler that the
  tracer's pid is the faulting address. Linux's handler sees `SEGV_MAPERR` and the
  real address.
- The licence is spent **before** the frame is built, so one delivery cannot serve
  a second fault.

**The pin** gained the handler shape as its last two claims
(`user/tests/src/bin/t-ptrace-fault-stop.rs`): a third child maps a page, starts
unmapping it inside its handler, and on one `PTRACE_CONT` with `SIGSEGV` must print
neither stop nor death but reach its own `_exit(7)` -
`ok: and one resume runs the program's own handler (…, code 7)`. Counterfactual:
restoring the flat `if has_tracer { return false; }` reddens exactly that claim.

**The second machine had the same hole at two levels** (both found while pinning
this, 2026-11-18). At first aarch64's `deliver_or_die`
(`arch/src/arch/aarch64/vectors.rs`) went straight to
`deliver_at_trap`-or-`die_of_fatal_signal` and never offered the fault to a tracer,
so the pin failed **four of its six claims** on that arm - the fault arrived as an
*exit*, `WSTOPSIG` read `-1`, the register file was unreadable and the pass-on had
nothing to pass on:

```
FAIL:  the fault arrives as a STOP, not an exit (445)
FAIL:  and its signal is SIGSEGV (-1)
FAIL:  the register file is readable there (ip None)
FAIL:  passing the signal on kills it (-1, signaled true)
```

`fault_stop` now runs **before** `deliver_at_trap` there, matching x86_64's order
(the tracer decides whether the signal is passed on at all, so asking the handler
first would run a handler for a signal the tracer had not yet released). The
delivery fix itself is machine-independent - aarch64's EL0 fault paths all funnel
through the one `deliver_or_die` - so the handler claims pass on both arms.

**Reach on Chromium's path: none measured.** crashpad wants a *stop* to inspect a
crash, which is what `fault_stop` gives it; whether it wants to pass a signal on and
run a handler afterwards is not something §4y's run exercised. This was a
correctness gap in the ptrace surface, not a named Chromium blocker - recorded
because "nearly right" there is the shape that sends a caller down a path it cannot
recover from.

## 4aa. FIXED: `/proc/<pid>/task/` answered `st_nlink = 2`, and that is why every zygote died

The `IMMEDIATE_CRASH` §4y located is not a `CHECK` with a message. Read at the
instruction, it is a **`fstatat` of `self/task/` whose answer the program
rejects** - and the reject is correct, because the number this kernel gave it
described an impossible kernel.

### The instruction that fires

`rip` in the `traps:` dump is the `ud2` after the `int3`, and with no tracer
attached this kernel does not rewind it (the `-1` is gated on `tracing_self()`,
0d7e65b), so the instruction that actually fired is one byte earlier. Disassembled
against `build/imgout/chromium.bin` - whose text LOAD carries
`vaddr = file offset + 0x1000`, so `--start-address` wants **file** offsets:

```
     bc0701c: mov %fs:0x28,%rax
     bc07025: mov %rax,-0x10(%rbp)          <- canary stored (a real one)
     bc0707b: lea -0x9ffd736(%rip),%rsi    # 1c0994c   <- in LOAD0, vaddr==offset
     bc07082: lea -0xa0(%rbp),%rdx                      <- &statbuf
     bc07089: xor %ecx,%ecx
     bc0708b: call *0x5d7e1b7(%rip)        # 11985248   <- fstatat (GLOB_DAT)
     bc07091: test %eax,%eax ; jne bc07101              <- the call failed
     bc07095: mov -0x90(%rbp),%rbx          <- statbuf+0x10 == st_nlink
     bc0709c: cmp $0x2,%rbx
     bc070a0: jbe bc07126                   <- ** THE FAULTING BRANCH **
     ...
     bc070e1: cmp $0x3,%rbx ; sete %al      <- "exactly 3" == "one thread"
     bc07126: cc          int3              <- fired here (rip reported the ud2)
     bc07127: 0f 0b       ud2
```

The path string at vaddr `0x1c0994c` is **`self/task/`**: that vaddr lies in
LOAD0 (`file 0x0 / vaddr 0x0`), where vaddr *is* the file offset. Applying the
text LOAD's `-0x1000` instead lands in the neighbouring `.rodata.str1.1` and
reads `omo_dark.svg`, which is how an earlier reading of this site went wrong
twice - once by taking the `ud2` for the faulting instruction, once by reading
the string through the wrong LOAD.

The registers agree with the disassembly rather than with a canary: `rax = 0`
(the `fstatat` succeeded), `rbx = 2` (the number it got), `rcx = 0` (never
loaded - `%fs:0x28` is read only on the return path at `bc070e8`, which this
branch does not take).

**So the program asks "how many tasks does this process have" by statting the
directory, and crashes on purpose when the answer says "none".**

### What Linux answers, measured

Host, Linux 7.3.4, `os.lstat`:

```
/proc                  nlink=  400 entries=   63 realdirs=   14
/proc/sys              nlink=    1 entries=    9 realdirs=   9
/proc/sys/kernel       nlink=    1 entries=  131 realdirs=    6
/proc/bus              nlink=    4 entries=    2 realdirs=    2
/proc/1                nlink=    9 entries=   54 realdirs=    7
/proc/1/task           nlink=    3 entries=    1 realdirs=    1   threads=1
/proc/1/task           nlink=    6 entries=    4                    threads=4
/proc/1/task/1         nlink=    7 entries=   60 realdirs=    5
/sys                   nlink=   13 entries=   11 realdirs=   11
/sys/kernel            nlink=   18 entries=   35 realdirs=   16
```

Three rules, and the one that matters is the ordinary one:

1. **`2 + real subdirectories`** for every directory whose number was measured -
   which includes `task/`. It is *not* a special thread-count rule: `task/` is
   `2 + tasks` because a process's tasks *are* its subdirectories. Measured both
   ways (`threads 1 -> 3`, `4 -> 6`, and back to `3` after joining).
2. **`1`, constant**, for `/proc/sys` and every directory beneath it -
   `sys`, `sys/kernel`, `sys/kernel/random`, `sys/kernel/pty`, `sys/net`,
   `sys/net/ipv4`, `sys/net/ipv4/conf`, `sys/net/ipv4/conf/all`, `sys/fs`,
   `sys/vm` alike, while `/proc/sysvipc` beside them answers `2`. `stat -f`
   says both are the same `proc` filesystem, so this is a per-inode rule and
   not a separate mount.
3. **`/proc` root fits none of them**, and is deliberately not fixed. It follows
   the process table (`403 -> 407` with four children, back after reaping) *and*
   roughly 400 links nothing accounted for: `2 + direct subdirs` = 16,
   `2 + recursive dirs` = 339, `2 + direct dirs + their surplus` = 125,
   `2 + Σ(recursive nlink - 2)` = 238, `2 + all recursive entries` = 3022. A
   guessed number there would be worse than the honest fallback, so `/proc`
   keeps the trait's `0` (which the `stat` writer reads as a directory's `2`) and
   is a **named gap**.

### What this kernel answered

One boot, `busybox stat -c '%h'`, **before** the fix:

```
/proc/1/task      nlink=2      <- Linux 3   ** the Chromium crash **
/proc/self/task   nlink=2      <- Linux 3   ** the Chromium crash **
/proc             nlink=2      <- Linux 400
/proc/1           nlink=2      <- Linux 9
/proc/sys         nlink=2      <- Linux 1   (wrong in the OTHER direction)
/sys              nlink=2      <- Linux 13
/sys/kernel       nlink=2      <- Linux 18
```

`2` is what an **untracked** directory falls back to (`nlink_of` in
`src/syscall/linux/abi.rs`: `tracked` if non-zero, else `2` for a directory),
and procfs overrode `nlink` **nowhere** - so every directory in both synthetic
trees answered the same flat two, as an empty tmpfs directory does.

### The fix

`Inode::nlink` is overridden where the count is a fact about the tree, with the
rule recorded **on the directory** rather than derived from its contents,
because two directories of the same shape disagree (`/proc/bus` is `2 + its one
subdirectory`, `/proc/sys` is `1` however many it holds):

- `src/vfs/procfs.rs` - `ProcDir` gained `links: Links`, with
  `Links::{Children, One, Untracked}` and a doc comment per variant carrying the
  measurement; `nlink()` answers `2 + Dir-kind entries` from `read_dir()` (which
  already merges the fixed entries with the live ones, de-duplicates and sorts -
  the same door `size_is_count` already used), `1` for `One`, and the trait's `0`
  for `Untracked`. `sys_dir()` is the constructor for the whole `/proc/sys`
  subtree; `ProcFs::new` marks the root `Untracked`.
- `src/vfs/sysfs.rs` - `SysDir::nlink()` answers the same `2 + Dir-kind entries`,
  because `/sys` and `/sys/kernel` were wrong for the same reason.

`Metadata` deliberately did **not** grow a field: it is documented as the ABI's
shape, and adding one would touch every filesystem for a number only two keep.

### Re-measured, same boot after the fix

```
/proc/1/task      nlink=3   entries=1     <- Linux 3, and the number Chromium reads
/proc/1/task/1    nlink=5   entries=17    <- 2 + 3 subdirs (this tree has fd/fdinfo/ns)
/proc/1           nlink=6   entries=36    <- 2 + 4 subdirs
/proc/1/fd        nlink=2                 <- unchanged, correctly
/proc/1/ns        nlink=2
/proc/sys         nlink=1                 <- was 2, wrong in the other direction
/proc/sys/kernel  nlink=1
/proc/sys/net     nlink=1
/proc/sys/net/ipv4 nlink=1
/proc/sys/fs      nlink=1
/proc/sys/vm      nlink=1
/proc/net         nlink=2  /proc/sysvipc nlink=2   <- ordinary rule, as on Linux
/proc/bus         nlink=3                 <- 2 + pci (Linux 4: it has one more)
/proc             nlink=2                 <- the named gap, unchanged
/sys              nlink=9                 <- 2 + 7 subdirs this tree has
/sys/kernel       nlink=2                 <- 2 + 0 subdirs this tree has
```

The absolute numbers differ from the host where the *trees* differ - this kernel
has no `/proc/fs`, no `/proc/irq`, four subdirectories under a pid where Linux
has seven - and the rule is what is claimed, not the constant.

### What it changes about Chromium

**The zygotes stop dying, and the browser runs where it used to vanish**: see
§4ab for the sampled run. What was the first blocker is no longer one; the fault
that remains is §3a's libdbus/libnss3 `r-x` self-write, which Linux refuses
identically - a loader/package question, not a `st_nlink` one. `--dump-dom` is
still 0 bytes, and the failure is now a hang rather than a crash.

### The pin

- Host: `vfs::procfs::tests::a_proc_directories_nlink_counts_its_subdirectories` -
  the three rules, each as a **movement** (a file must not move the count, a
  subdirectory must; `/proc/sys` must stay `1` beside an identically-shaped
  ordinary directory that answers `3`; the root must answer `0` rather than a
  number it invented).
- Guest: `user/tests/src/bin/t-proc-nlink.rs` - `task/` is `3`, two threads make
  it `5`, joining brings it back to `3`; the same process's `fd/` stays `2`
  throughout (a `2 + entries` implementation counts files and answers tens); the
  `/proc/sys` subtree is `1` while `/proc/bus` is not; `fstatat(dirfd, "task/")`
  - the exact door Chromium uses - answers the same; and a scratch directory of
  the program's own keeps the ordinary rule, which is the claim that catches a
  *global* change to the directory fallback.

**Counterfactual**: restoring `fn nlink(&self) -> u64 { 0 }` on `ProcDir` (the
trait default, i.e. the flat `2`) reddens the `task/` claims and the `/proc/sys`
claims while leaving `fd/` and the scratch-directory control green.

### A second instance of the same defect, found by the pin - and FIXED

The pin's first draft used a scratch directory of its own as the control - "an
empty tmpfs directory is `2`, one subdirectory makes it `3`", the rule everyone
knows. It failed: **this kernel answered `2` there too.** `RamDir`
(`src/vfs/ramfs.rs`) implemented no `nlink` at all, so a tmpfs mount - which is
what `/tmp`, `/run` and `/dev/shm` are here - reported the flat `2` for every
directory, and the host answers `3` for a directory holding one.

That is the same defect in a *third* filesystem, and the rule is the same one:
`2 + subdirectories`. Measured on the host with every step walked
(`build/scratch/nlkt`):

```
mkdir -p d1/a d2 ; touch f     root=4  d1=3  d2=2    2 subdirs, and `a` inside d1
mv d1/a .                      root=5  d1=2           root gained a `..`, d1 lost it
mv a d1/                       root=4  d1=3           and back
mv d1/a d2/                    d1=2    d2=3           one link across parents
rmdir d2/a                     d2=2                   `rmdir` takes it back
ln -s d1 lnk                   root=4                 a symlink adds nothing
mkdir -p deep/x                deep=3  root=5         a fresh pair, same rule
```

The same script on tmpfs (`/tmp`, `stat -f` -> `tmpfs`) and on ext4 gives these
same numbers at every step, which is what makes one rule enough.

**The fix derives the number instead of maintaining it.** `RamDir::nlink` counts
its `Dir`-kind entries and adds two. The alternative - a counter moved by
`create`, `mkdir`, `unlink`, `rmdir` and `rename` - is five paths that must
agree, and the `rename` shapes are exactly where such a counter drifts (a
directory renamed out of one parent and into another moves one link from one
count to the other; a rename that replaces an empty directory takes one and
gives one). Since the entries map *is* the tree, the derived number cannot
disagree with it. The cost is a walk under one lock rather than a field read,
which is the cheaper half on a `tmpfs` whose entries are one `BTreeMap`.

Claimed in `t-proc-nlink` itself rather than in a program of its own - it is one
rule in two filesystems, and the tmpfs claims sit beside the procfs ones. The
counterfactual is the three claims that redden with the override deleted:
`and a subdirectory makes it 3 (got Some(2))`, `while a file in it adds
nothing`, `and neither does a symlink aimed at one`, while every procfs and
sysfs claim stays green.

Host pin: `a_directory_counts_its_subdirectories_and_nothing_else` - the empty
case, a file and two symlinks adding nothing, a subdirectory adding one,
`rmdir` giving it back, and a `rename_dir_into` moving a link from one parent to
the other.

**A pin that was never running, found on the way.** `a_proc_nodes_own_mode_follows_its_shape`
in `src/vfs/procfs.rs` was written without a `#[test]` attribute in 2b4693a
(2026-10-17) and had never executed: the compiler called it dead and the suite
reported one fewer test. The attribute is restored in the same commit, so the
three words it asserts are pinned now rather than claimed in a commit message.

## 4ab. Re-measured after §4aa: the browser survives, and the remaining fault is the §3a shape

With `st_nlink` fixed, the same headless run (`--dump-dom about:blank`, sampling every
15 s):

```
=== DOM3 START ===
  t=15s alive=A dom_bytes=0 procs=18
inotify_reader[715]: segfault at 7e4272513134 ip 00007e4272513134 sp 3fdb6048
  error 14 in /usr/lib/libdbus-1.so.3[1e134,7e42724f5000+25000]
PFDIAG page=0x7e4272513000 pte=0x3f9e7025 P=1 W=0 U=1
PFDIAG vma=0xd (r-xu) kind=object(private)
  t=30s alive=A dom_bytes=0 procs=20
  ... (nothing sampled in between) ...
  t=150s alive=A dom_bytes=0 procs=19
=== ve=2423 vo=0 ===
--- CHECK/FATAL ---   (none)
```

**Three things changed, and one did not.** The browser process is `alive=A` at every
sample for 150 s - it used to be gone before 45 s (§3j/§3k's freeze was the shell
waiting on a process that had already died). Both zygotes live. `CHECK`/`FATAL` is
zero and stderr is 2423 bytes, *smaller* than §4y's 4513: the two zygote crash
dumps are no longer written. What did not change is `--dump-dom`: 0 bytes.

**The fault that remains is §3a's, not a new one** - but the reading of it below
was wrong when this section was first written, and the correction is the point.

`report_user_fault` prints `error` **in hexadecimal** (`{error:x}`,
`src/kernel_services.rs`), so `error 14` is `0x14`, not decimal fourteen. Decoded:
bit 0 `P=0` (the page was **not present**), bit 1 `W=0`, bit 2 `U=1`, bit 4
`I/D=1` (an **instruction fetch**). With `addr == ip` that is one thing: an
instruction fetch from a page that was not there. That is what §3d/§3g/§3k/§3l
already recorded, and what the original text of this section got backwards (it
called it "`P=1` … `W=1` … a write to the library's own text", which would be
decimal 14). The `PFDIAG` line prints `P=1` because it runs **after**
`resolve_anon_fault` has already resolved the frame - §3l recorded that - and the
`segfault` line prints only after both `resolve_anon_fault` and
`resolve_stack_growth` refused, so a VMA (`vma=0xd (r-xu) kind=object(private)`)
covered the address and no frame was produced for a *fetch*.

The consequence is the opposite of what this section first claimed: this is **not**
"a library writing its own text that Linux would refuse too", because there is no
write. It is a fault on the kernel's own demand-paging path for an executable's
text page - the class §3l's probe could not reproduce with six threads touching
`r-x` pages (30720 touches, no fault). The `libdbus` disassembly at the named
offset agrees: `0x1e134` is `cmp %r12d,%eax`, and the reported fault address
`…13134` is **not on an instruction boundary** there - consistent with a fetch of
the page, not with a write landing in it.

Both readings are recorded here rather than the wrong one being quietly replaced,
for the reason this file's own §3l section states: the wrong reading was written
down as a measurement, and only the hex/decoding mismatch exposed it.

**What this does and does not establish.** The `st_nlink` fix removed the first
blocker and moved the failure past the point every earlier run stopped at; the
browser now runs long enough to reach the D-Bus/inotify work that faults. Whether
the DOM would ever be produced with that fault fixed is **unmeasured** - the run
ends at the 150 s budget with the process still alive and no output, so it is a
*hang* rather than a crash now, and a hang has no stack to read. The next
instrument is a `--dump-dom` run with `--enable-logging=stderr --v=1` past the
same point, plus the §3k multi-thread `r-x` probe re-run against the fixed kernel -
neither of which is Chromium's `st_nlink` question.

## 4ac. FIXED: the clear-tid word was one per address space, so `pthread_join` hung

The §4ab run left the browser alive and `--dump-dom` producing nothing. The next
instrument was the §3k multi-thread `r-x` probe re-run against the fixed kernel.
It reproduced something else, and it is a kernel defect, not a Chromium one.

**The observation.** A 4-thread fixture that touches one distinct file page per
thread printed every read as `ok:` and then never printed `all joined`
(`build/scratch/race/hang.c`, `=== exit=143` from the harness's `timeout`). A
fixture with **no mmap at all** hung the same way (`j4.c`), so it was not the
page faults. The smallest reproduction is 2 threads and a join (`j3.c`; workers
`usleep(120000)` so they are alive when the join arrives):

```
=== n=1
create 0 e=0
joining 0
t0 exiting
j0 e=0 r=0            <- one thread joins normally
all joined
=== n=2
create 0 e=0
create 1 e=0
joining 0
t1 exiting
t0 exiting            <- both workers are gone ...
=== exit=143          <- ... and the join of the first never returns
```

The same fixture on a current host (Linux 7.3.4) joins both threads, so the hang
was the kernel's. A post-hang `/proc/<pid>/stat` sample shows the surviving
thread `S` with `wchan` = `block_until_nanos`: parked for ever on a futex nobody
would wake. The futex contract itself measured **correct**
(`build/scratch/race/fx.c`: a mismatched `FUTEX_WAIT` is `EAGAIN` at once, a
timeout is `ETIMEDOUT`), so the wait was legitimate and the wake never came.

**The mechanism.** `pthread_join` waits on a word the exiting thread stores zero
into, and the kernel's whole part of it is `CLONE_CHILD_CLEARTID`: "when *this*
thread exits, store zero at *this* address and wake whoever sleeps there". The
address is named by `set_tid_address`/the clone flag and read back through
`prctl(PR_GET_TID_ADDRESS)`. **Linux keeps it in `task_struct` - per thread.**
This kernel kept it on `Mm`, and `Mm` is shared by the whole thread group
(`Task::mm: Arc<Mm>`), so the second `pthread_create` overwrote the first
thread's address: the first thread out cleared the *second* thread's word, and the
first thread's joiner slept for ever on a word nobody was going to write.

A second defect sat beside it: in `Table::release_exited` the clear lived in the
**`else` of `if last`**, so the thread that took the last reference never cleared
its word at all - a single-threaded process's own `set_tid_address` word could
stay non-zero after it exited.

**The fix** (`src/sched/runtime/task.rs`, `child_mm.rs`, `child_exit.rs`): a
`clear_tid: Option<usize>` on `Task` instead of on `Mm`, written by both clone
shapes and by `set_tid_address`, read back by `current_tid_address`; and the read
moved **out of** the `else` arm and **before** `mm.leave()`, so every thread that
named a word clears it. Nothing else about the teardown order moved -
`write_clear_tid` already answers nothing for a task whose space is gone, which is
why clearing for a group that is being torn down is harmless.

**The pin, and the three shapes that were rejected before it** (AGENTS.md: a pin
that passes with *and* without the change pins nothing). `user/tests/src/bin/t-thread-join.rs`:

1. `std::thread::spawn` + `join` - passed on a kernel carrying the defect. Rust's
   join does not wait on the word this flag clears for a plain worker.
2. musl's own `pthread_create`/`pthread_join` - passed on the **genuine pre-fix
   kernel** (`build/imgcmd/disk-prefix.img`). musl's join re-reads its worker's
   word on a retry path and survives the wrong address; static **glibc**'s does
   not. A pin that depends on which libc the payload links is a pin of the libc.
3. A hang as the claim - a sweep reports `timeout`, not a named failure, so a
   hanging program cannot say *which* half was wrong.

What landed instead pins the narrower fact the kernel actually promises: **each
thread names its own word and reads it back**, so a group-wide slot hands every
thread the last address named and at most one can match. Measured on both
kernels with the same binary:

```
fixed kernel (build/imgcmd/disk-fix3.img)      pre-fix kernel (disk-prefix.img)
ok: the calling thread reads back ...          ok: the calling thread reads back ...
ok: three threads each read back their own     FAIL: three threads each read back ...
ok: and the three are three different          FAIL: and the three are three different
ok: the process reaches its end                ok: the process reaches its end
PASS  exit=0                                   FAILED  exit=1
```

Three instrument bugs were paid for on the way and are recorded in the file: the
`prctl` request number (`0x5005` remembered, where the ABI's value is 40 - the
kernel refused the unknown option and the claim failed on a *correct* kernel); the
argument position of the output pointer (the second, measured in
`build/scratch/prt/r.c`: a pointer in the third slot is `-1` with the word
untouched); and a spin barrier, which cannot work on this machine
(`assets/configs/machine.toml`: `qemu.cpus = 1`) and hung the fixture until it
became a parking `Barrier`.

**Reach on Chromium's path: measured, and it is the remaining hang.**
`--dump-dom about:blank` on the fixed kernel runs alive past 150 s producing
nothing. A hang with no output and no stack is exactly what a two-thread
`pthread_join` looked like from outside before it was reduced, so this defect is
the first candidate for the silence - but that is a hypothesis, not a measurement,
and it is stated as one.

## 4ad. Re-measured again after §4ac: `--dump-dom` produced a DOM, once

One run of three on the clear-tid-fixed kernel produced the DOM:

```
=== DOM3 START ===
  t=15s alive=A dom_bytes=0 procs=19
inotify_reader[737]: segfault at 7e5a4a3d4ea4 ... error 14 in /usr/lib/libdbus-1.so.3 ...
  t=30s alive=A dom_bytes=0 procs=22
  ...
  t=105s alive=A dom_bytes=0 procs=28
  t=120s alive=X dom_bytes=40 procs=20      <- the process EXITED, having written 40 bytes
=== ve=9993 vo=40 ===
--- CHECK/FATAL ---  0
```

**40 bytes is the whole answer for `about:blank`**, not a truncation: the
serialized empty document is `<html><head></head><body></body></html>` (39 bytes)
plus the newline `--dump-dom` writes. So the browser reached its own exit having
written a complete DOM - the first non-zero `--dump-dom` in this entire
investigation, and the first run in which the process **ended** rather than
hanging.

**It is not yet reproducible, and that is the honest reading.** Two other runs on
the same kernel, the same image and the same command line produced `dom_bytes=0`
for their whole budget: one hung until the harness's `timeout` (`qemu exit=124`,
`rc=143` at 255 s in the version that waited), the other sampled `alive=A
dom_bytes=0` at every 15 s step through 180 s and then died at 195 s with
`ve=2423 vo=0`. The runs differ in wall-clock behaviour and in nothing else I
controlled - no argument changed. So the right statement is: **the path works and
is reachable; whether one run takes it is not yet a property I can predict**, and
a single green run must not be reported as "Chromium works".

What the three runs together do establish:
- The zygotes no longer crash (§4aa), the browser survives well past the old
  45 s wall, and `CHECK`/`FATAL` is 0 in all three.
- The clear-tid fix (§4ac) did not remove the two `error 14` faults that still
  appear at 15 s and 45 s on two different libraries (`libdbus-1.so.3`,
  `libnss3.so`) - so those are §4ab's corrected reading (an instruction fetch of
  a not-present text page), a demand-paging miss, and **still the open question**.
  It is worth noting they are *recorded and survived* in the run that finished.
- A `mpos: poll spin slot=17 exe=/usr/lib/chromium/chromium ... ready=10` line
  appears once at 90 s in the run that finished (`src/syscall/linux/fs/file.rs`
  prints it when a `poll` comes back ready without progress). One sample is not a
  finding; it is named here so the next run can count them.

The next instrument, stated so the next range does not re-derive it: run the
`--dump-dom` case **five times on one boot** and count how many produce 40 bytes,
rather than one run per boot. That turns "sometimes" into a rate, which is what
the two `error 14` faults need before either can be blamed or cleared.

## 4ae. FIXED: the allocator's own refusal looped the machine to death

The five-run instrument §4ad asked for was tried, and it found a machine-killing
defect instead of a rate.

### What the boot did

`build/imgcmd/dom6.sh` ran `--dump-dom about:blank` five times in one boot. Three
runs launched and none produced a DOM (`rc=0 ve=8840 vo=0`, `rc=143 ve=2434 vo=0`,
`rc=0 ve=6526 vo=0`); runs 4 and 5 never started, because after run 3 the kernel
entered a panic loop and stayed in it until the harness powered the machine off:

```
line 334691:   run 3: rc=0   elapsed=351s vo=0 ve=6526
line 334693:   KERNEL PANIC: panicked at src/mm/heap.rs:340:65:
               RefCell already borrowed                       (x 762709, to the end)
```

One panic site in 106 MB of serial output, repeated 762709 times, with 188436
lines of nothing else after the first one. `grep -c "kernel stack: sp\|stack from\|last .* syscalls"`
was **0**: not one line of the panic handler's own context ever reached the wire.

### The mechanism, which is two facts multiplying

**Fact one: the allocator printed from inside its own borrow.** `Slab::alloc_large`
(`src/mm/heap.rs`) has two refusal diagnostics - the over-sized bookkeeping table
full, and the frame allocator out of memory. Both were `crate::println!` calls, and
both ran while `&mut Slab` was live from `KernelHeap::alloc`'s
`critical_section::with(|cs| self.0.borrow(cs).borrow_mut().alloc(layout))`. So the
print that reported the refusal **re-entered the allocator it was refusing for**.

`println!` reaches `console::print_args`, and once the console is interrupt-driven
that function gathers the line before writing any of it:

```rust
let mut sink = Sink(Vec::new());     // allocates HERE
let _ = sink.write_fmt(args);        // formats here
write_bytes(&sink.0);                // writes here
```

The allocation is the **first** thing it does, so the refusal print panicked on the
heap's own live borrow having emitted **no bytes at all**. That is why the refusal
lines had never appeared in any log, and - this is the reading that cost the most
time - it is also why "the line is absent, so this path never ran" was the wrong
inference: absence is exactly what the mechanism predicts.

**Fact two: `panic = "abort"` never releases the borrow.** With no unwinding, the
`RefMut` live at the first panic stays live for the rest of the machine's life.
Every line the panic handler then tries to print allocates, finds the same borrow,
and panics again - and `board::panic_context()` prints only through `println!`. So
the handler could not say anything and could not reach `exit_qemu`: 762709 panics,
each one inheriting the borrow of the one before.

### The fix, and it is two changes because the two facts are two bugs

1. **A refusal is data, not a print.** `Slab::alloc_large` now takes
   `refused: &mut Option<Refusal>` (`Refusal::{LargeTableFull, NoFrames}`) and
   `KernelHeap::alloc` speaks **after** the guard has been dropped, formatting into
   a 96-byte stack buffer through `crate::mm::{large_table_full_line, no_frames_line}`
   and writing with `crate::console::write_bytes` - the same allocation-free path
   `note_exhausted` already used. A new `mm::Line` builder (`text`/`dec`/`hex`, no
   `alloc`) is what those two formatters are made of; it is host-compiled, so the
   formatting itself is pinned by host tests (`the_allocators_refusals_are_text_not_prints`,
   `a_line_that_does_not_fit_reports_it`, `hex_leads_with_0x_and_drops_leading_zeros`).
2. **The panic path stops allocating.** `console::print_args` gained a
   `static PANICKING: AtomicBool`, set by the panic handler's **first** instruction
   via `mpos::console::note_panicking()`, and that flag routes `print_args` to the
   non-allocating streaming half it already had for the pre-ring boot. So from the
   first panic onward every line streams through the console sink and none of them
   asks the heap for anything. The handler now prints its context and reaches
   `exit_qemu`.

Measured on the counterfactual that keeps fact one (the print back inside the
borrow) and fixes only fact two: **one** panic per boot instead of 762709, and this
time it said why and where from -

```
KERNEL PANIC: panicked at src/mm/heap.rs:385:59:
RefCell already borrowed
  kernel stack: sp 0xffff80007d53bc30, not a task stack
  last 8 syscalls, oldest first (number, arg0, arg1):
    nr   0 0x3 0x0
    nr   1 0x7 0x0
    ...
  stack from 0xffff80007d53bc30, kernel-text words only:
```

That is the amplifier half proved on its own: a panic that used to be inaudible now
names itself, dumps the trail, and shuts the machine down.

### The pin, and the two instrument errors it took

A heap pin cannot be a host test (`src/mm/heap.rs` is `#[cfg(target_os = "none")]`
and has no `mod tests`), so it is a boot self-test case:
`mm-late.refusal_speaks` in `src/mm/kunit.rs`, registered in `src/board/kunit.rs`
as `mpos::mm::kunit::LATE_SUITE`. It allocates over-aligned pages until the large
table fills, checks that the refusal happens, that no more blocks came back than the
table holds, and that a freed slot is offered again.

It has to run at `Phase::ConsoleTx`, and finding that out cost two gate runs:

- **At `Phase::Heap` it passed with the defect restored.** That phase runs before
  the console's transmit ring is armed, so `print_args` takes the non-allocating
  half and the print under the borrow cannot re-enter. The suite that owns the
  allocator is the wrong suite for a case about the console's allocation.
- **Then it failed on a correct kernel** with `frames leaked through the refusal
  path: 321249 free before, 321137 after` - by 112 frames, a different number in
  each of the three affected lanes. The case was measuring its own instrument: the
  refusal line goes through `write_bytes` into the console's log ring, whose
  `VecDeque` grows on demand, so the refusals it exists to see take heap frames
  between any two `frame_stats()` readings. The frame comparison was removed; what
  the case checks is the **slot** (offered back after `dealloc`), which is the
  resource the refusal path actually owes.

The counterfactual, measured: with the print moved back inside the borrow, all six
lanes panic at `src/mm/heap.rs:385:59` and the gate fails on x86_64; with the fix,
`mm-late.refusal_speaks OK` in all six lanes and the arm is green.

### The same misreading, in miniature, twice in one evening

Both facts above were "obvious from the code" and both were read wrongly first:

- The two `println!` calls were read as **latent** ("they never fired, the log has
  no such line"), when the absent line was the mechanism's own fingerprint.
- The panic's 762709 repeats were read as 762709 independent events, when they were
  one event and an amplifier. `panic = "abort"` plus a `RefCell` is a trap that
  turns one diagnostic into an unbounded log, and the tell is a single panic site
  with **no** handler context after it.

### And the `error 7` measurement this boot brought

The 776 lines immediately before the first panic are the clearest reading of §3a's
`r-x` self-write yet obtained:

```
CacheThread_Blo[889]: segfault at 7e91e606876d ip 00007e91e6068701
  sp 00007e90db602ae8 error 7 in /usr/lib/libdbus-1.so.3[1e701,7e91e604a000+25000]
```

`error 7` is `0x7` = `P=1, W=1, U=1` - a **write to a present, read-only user page**,
which is the protection violation §3a describes, and it is *not* §4ab's `0x14`
(`P=0, I/D=1`, a fetch of a not-present page). Both are real and they are different
faults; §4ab's correction stands, and this is the second code the investigation
needed. The same tid re-faulted the same ip 776 times with the kernel reporting
each one - and that is **not** the `fault_repeats` backstop failing. Read the
order in `rust_page_fault`: `deliver_at_trap` hands the signal to the program's
own handler and returns, so the backstop (limit 3, keyed on the same task and ip)
is never consulted. The handler here returned without repairing the page, so the
instruction re-executed and faulted again - which is exactly what Linux does with
a `SIGSEGV` handler that cannot fix its page (§4z's `build/scratch/fsp2` shape A
measured the same loop, 4 stops and counting). The `comm` changing halfway
(`CacheThread_Blo` -> `Shutdown watchd`) is the same thread renaming itself, not
a second task. So the repeats are the program's own loop, not a kernel gap; what
they cost is log volume.

## 4af. FIXED: one fault site could write the boot's whole budget

§4ae's fix made the machine survive the five-run instrument, and the next run of
it showed what had been *behind* the panic: not a browser problem but a report
problem.

### What the bounded-panic kernel did instead

Same image, same script, same budget as §4ae's five-run attempt, on the kernel
with the allocator refusal moved out of the borrow and the panic path made
allocation-free:

```
run 1: rc=0 elapsed=201s vo=0 ve=4020
run 2: rc=0 elapsed=284s vo=0 ve=142
   ... 439980 segfault lines ...
(no `run 3:` line, no `produced=` line; the boot used its whole 1300 s)
```

The panic is gone - `grep -c "RefCell already borrowed"` is **0** - and the log is
now dominated by the other half of the same storm: 439980 identical fault reports,
three distinct sites, and the machine never reached run 3's end. So the loop was
always two defects; the panic was the loud one and the report volume is the quiet
one.

### Why this kernel's report cannot be unbounded

Linux allows the loop: a `SIGSEGV` handler that cannot repair its page returns, the
instruction re-executes, and it faults again, for ever. That part is the program's
own bug and this kernel does not try to stop it (§4ae records the same reading for
the 776 repeats). But Linux does **not** file an allocating kernel-log line per
occurrence with no ceiling, and this kernel did: `report_user_fault` builds two
`String`s per fault and writes them to the console and the log ring. So the volume
of a **kernel allocation** was steerable by a userspace loop, which is precisely
what `AGENTS.md` §4's worst-case rule forbids.

### The cap

`crate::sched::signal::FaultRepeats` - a small pure state machine, host-tested,
because the policy is "how much is this worth saying" and not "what does the
machine's fault word mean":

- per **(task, instruction)** site, the first **3** faults are reported
  (`FaultRepeats::CAP`, the same three the arch backstop uses for "stuck");
- after that the faults are only counted, and **the count is not lost**: the next
  report at a different site is preceded by one line saying how many were held
  back. So a reader still learns "it kept doing it, 439977 more times";
- the state is one site at a time, deliberately. A table of every site would
  itself be unbounded, so a program that faults at a *different* instruction every
  time is not bounded by this - named here rather than hidden, and it is a
  different problem: that program is executing new code rather than stuck on one.

The pin is the host test `a_fault_site_is_reported_a_few_times_and_then_counted`
in `src/sched/signal.rs`: three `Report`s, a thousand `Suppress`es, then
`ReportAfter(1000)` when the site moves, and the count is spent once said rather
than carried twice.

`t-fault-report` is the other half and it stays green: it claims that a fault is
filed under the program's own name in Linux's shape, which is about the *first*
report of a site and so is untouched by the cap.

## 4ag. NAMED GAP: with userspace holding the machine, the kernel heap can still panic

§4af's cap made the report bounded and the machine survived the fault storm. The
boot still died, on the run *after* the storm, and the way it died is a defect of
its own:

```
heap: no frames left for order 0 (3072 bytes requested)
mpos: heap exhausted: 3072 bytes (the machine stops here; docs/notes/ 8.0.2)
KERNEL PANIC: panicked at library/alloc/src/alloc.rs:699:9:
memory allocation of 3072 bytes failed
```

That is `AGENTS.md` §8.0's named gap - the global allocator panics on failure -
arriving from a new direction: the frame allocator had **no free frames at all**,
so the heap could not grow a 3 KiB slab, so a *kernel* allocation failed, so the
machine ended. `docs/notes/` §8.0 has always said this is a gap; what is new is
that it is reachable by an ordinary program doing ordinary things on a machine
whose RAM it has claimed.

### What the measurements rule out, and what they point at

Three probes, each its own boot on the same image
(`build/imgcmd/disk-flood.img`):

1. **A repeating fault does not eat frames.** `build/scratch/flood/flood2.c` - a
   `SIGSEGV` handler that returns without repairing the page, so the faulting
   store re-executes - ran for 150 s under a heartbeat script
   (`build/imgcmd/flood3.sh`): `hb 1..30 alive=yes` every 5 s, the machine healthy
   throughout, no panic, no frame refusal. So the 1 210 946-fault storm in §4af's
   boot was **not** what used the machine up; the loop is merely where the
   pressure was noticed. (It is also slow: fewer than 250 000 faults in 150 s,
   i.e. under ~1 700 a second, which is why the storm's own count took minutes to
   accumulate.)
2. **A fault loop does not stall the machine.** Same run: the guest's shell
   answered `kill -0` and `date` every 5 s while the loop spun. An earlier reading
   of "the serial goes silent" was the shell waiting on a foreground child, not a
   dead machine - a reading worth recording because it is the second time in this
   file that silence was read as death.
3. **An exited child does return its frames.** `build/scratch/flood/leak.c` forks
   a child that touches N MiB, waits for it, then touches the same N MiB itself,
   and repeats - so a frame the reaper fails to return shows up as a round that
   cannot allocate rather than as a silent drift. Measured in the guest
   (`/tmp/leak 200 12`, i.e. twelve children of 200 MiB with the same 200 MiB
   touched again in the parent between them):
```
leak: 200 MB per round, 12 rounds
round 1: child touched parent touched
   ... every round the same ...
round 12: child touched parent touched
=== leak probe survived ===
```
   4.8 GiB touched through the reaper and the machine never refused a frame. So the
   reaper is not leaking, and the exhaustion in the Chromium boot is not a leak at
   all: it is **simultaneous** pressure - the browser's own live memory plus the
   kernel allocations that scale with it.

### Why the reserve did not hold

`src/mm/pframe.rs:59 pub const USER_FRAME_RESERVE: usize = 1024` (4 MiB) is held
back from **user demand paging only**: `Pmm::alloc_for_user` refuses at
`free_frames() <= USER_FRAME_RESERVE` (`src/mm/pframe.rs:513`), and that is the
whole of the kernel's protection. Its own doc comment states what the 4 MiB is
for: the process's frame list doubling on its last growth (512 frames) plus the
console line and the heap's bookkeeping for the OOM death.

But a machine whose userspace holds ~2.5 GiB needs kernel allocations that
**scale with that userspace**: the page tables of a large address space are
kernel frames (5 MiB of tables for 2.5 GiB of mappings, at three levels), and
`mm::alloc_frames` (`src/mm/mod.rs:83`, the kernel door) does not check the
reserve - only `alloc_for_user` does. So the tables spend the reserve, and the
first kernel allocation after that which needs a *new* frame is the heap's next
slab, which is where the panic lands.

The honest reading is not "raise the constant". A reserve that has to cover page
tables, the heap, and the death path is a budget with three claimants and one
number, and any size chosen for the busiest claimant is silently a promise to the
other two. The shape the gap actually wants is the one `AGENTS.md` §8.0 asks for:
**a heap that answers `ENOMEM` instead of ending the machine**, so a kernel
allocation that cannot be served becomes an error its caller handles - and, for
the fault path, a process that dies of its own OOM rather than taking the kernel
with it.

Named here rather than fixed: it is the global-allocator design change §8.0 has
been carrying since before this thread, and the measurement above is the first
that shows a program reaching it in ordinary use - `docs/notes/08-security-hardening.md`
§8.0.3 corrects that section's own closing claim ("the panic is currently
unreachable by a program") and carries the three probes and the reserve analysis.

## 4ah. The DOM rate measured with 6 GiB: memory pressure was not the blocker

§4ag named a real gap — a program that fills the machine can still panic its
kernel heap — and it was reasonable to ask whether that gap was what kept
`--dump-dom` from producing output. It is not. The same five-run instrument
(§4ad) was booted on the **same image** with the guest given 6144 MiB instead of
3072 (`.workbuddy/img-command-boot-2d.sh` takes `MEM`, so no rebuild was
involved) and 1500 s of budget:

```
run 1: rc=0   elapsed=204s vo=0 ve=4020
run 2: rc=143 elapsed=201s vo=0 ve=2434
run 3: rc=0   elapsed=229s vo=0 ve=142
run 4: rc=0   elapsed=389s vo=0 ve=9175
```

Run 5 was still going when the 1500 s budget ended, so the script's own
`=== produced=N of 5 ===` line never printed; four runs launched and none
produced a DOM, read off the four `vo=0` lines above. The boot ended by **timeout**, not
by panic: `grep -c "KERNEL PANIC"` is 0, and the machine's own memory report at
the end reads `pmm: 10 zones, 1542491 frames (6025 MiB)`, `page tables: 14
frames (56 KiB)`, `heap: 147216 B live` — the frame pool was never close to
empty. So §8.0.3's defect is real but **not on this path**: giving Chromium twice
the memory did not move the DOM rate at all.

The only fault in the 6 GiB boot is §3a's shape: `inotify_reader[1059]: segfault
… error 14 in /usr/lib/libdbus-1.so.3` (an instruction fetch from a not-present
page) followed by `ThreadPoolForeg[1059]: segfault … error 7 in
/usr/lib/libdbus-1.so.3[1e701,…]` — `0x7` = present+write+user, a write to the
library's own read-only text. Linux refuses that write too, so it is an upstream
loader / `TEXTREL` question rather than an ABI gap, and the browser hangs without
ever writing a DOM. **Whether a DOM would ever be produced remains unmeasured**,
now on a machine with three times the frame headroom and no kernel panic at all.

## 4ai. FIXED: two tasks faulting one file page killed the loser

§4ab corrected §3a's `error 14` to `0x14` = `P=0, I/D=1` — an instruction fetch
from a not-present page — but left the mechanism open. This section closes it.
The instrument is `build/imgcmd/domverbose.sh`: one `--dump-dom about:blank` with
`--enable-logging=stderr --v=1`, sampled at t=120 s and t=300 s, on the current
kernel (rebuilt into `build/imgcmd/disk-chromium.img`; the installed image had
been stale by several commits). The browser was **alive** — six processes at
both samples — with `dom=0` bytes and `stderr=13493` bytes frozen after t=120,
no `CHECK` and no `FATAL`. So this is a hang of the browser proper, not the
main-process crash §3j/§3k saw, and not the heap panic §4ag named.

The one fault carries the whole story:

```
VideoCaptureThr[716]: segfault at 7e45985e00e5 ip 00007e45985e00e5 ... error 14 in /usr/lib/libfontconfig.so.1[180e5,...]
```

The eight bytes at the faulting ip are `ff 25 7d 7d 02 00` — a PLT stub's
`jmp *GOT`. `PFDIAG` then read the page as `pte=0x40272025 P=1 W=0 U=1 B9=0
phys=0x40272000`, `vma=0xd (r-xu) kind=object(private)`: the fault was `P=0`,
yet the page was **present by the time the diagnostic ran**, mapped to a
*different* physical frame. That contradiction is the symptom of a cooperative
race, not a bad PTE:

1. Task A faults the page. `claim_object_page` (`src/sched/runtime/child_mm.rs:467`)
   allocates a frame and calls `MappedObject::frame_at` **outside** the table
   borrow, because reading the file page can park on block I/O (§10.5).
2. A parks on the cache miss. Task B faults the *same* page, claims its own
   frame, and wins `space.try_map`.
3. A resumes. Its `adopt_claimed` (`child_mm.rs:499`) calls `try_map` again,
   gets `Err(PageTaken)` (`arch/src/arch/x86_64/paging.rs:347`), freed its frame
   and — the defect — answered `FaultAnswer::Refused`. The tracee died of a
   `SIGSEGV` on a page that was, at that instant, correctly mapped.

Linux's second caller gets `VM_FAULT_NOPAGE` and returns to the faulting
instruction. A diagnostic counter in `adopt_claimed`'s `Err(_)` arm, booted into
`build/imgcmd/disk-race.img` with `build/imgcmd/raceprobe.sh`, measured it
directly:

```
ADOPT-RACE page=0x7eb918c66000 frame=0x3fa79000 task=TaskId(17)
inotify_reader[714]: segfault at 7eb918c6619b ... error 14 in /usr/lib/libdbus-1.so.3[1119b,7eb918c55000+25000]
PFDIAG page=0x7eb918c66000 pte=0x3fa78025 P=1 W=0 U=1 ... phys=0x3fa78000
```

Task 17 claimed frame `0x3fa79000` and parked; another task mapped the page with
frame `0x3fa78000` (the one `PFDIAG` saw); the loser's `try_map` returned
`PageTaken`, and it died. This is not CPU concurrency — `machine.toml` has
`cpus = 1` — it is the park in `frame_at` handing the core to a second task.

**FIX.** `adopt_claimed` now funnels the post-`try_map` decision through
`finish_adopt(mm, mapped, frame)`: on `mapped = false` (the `PageTaken` arm) it
frees the redundant claimed frame and answers `FaultAnswer::Resolved` — the
winner's frame is in the tables and its owner called `mm.own`, so there is no
second owner and the fault is already satisfied. `claim_object_page` requires
`vma.permits(write)` (the `USER` bit) before a page can be claimed, so a
`PROT_NONE` mapping never reaches `adopt_claimed`: treating "taken" as
"resolved" cannot hide a genuine refusal.

**PIN.** `taken_page_returns_claimed_frame` (`src/sched/runtime/child_mm.rs`,
a `#[cfg(feature = "selftest")]` door called from `src/sched/kunit.rs`) drives
`finish_adopt(&mm, false, frame)` directly — the uniprocessor race cannot be
scheduled deterministically, but its decision can. It asserts both that the
answer is `Resolved` and that the claimed frame went back to the allocator
(baseline read after fixture construction, so heap growth cannot confound the
count). Counterfactual: restoring the old `Refused` answer reddens exactly
`mpos-kunit: sched.taken_page_returns_claimed_frame FAILED: a page another task
installed was reported as a refused fault: Refused` while its neighbours stay
green.

**AND THE DOM NOW COMES OUT.** The same verbose instrument (`domverbose.sh`,
rebuilt kernel and loader into `disk-chromium.img`, `--enable-logging=stderr
--v=1`) was re-run on the fixed kernel:

```
--- sample t=120 elapsed=177s ---
chrome procs: 12
dom bytes so far: 0
stderr bytes so far: 56834
segfault lines so far: 0
--- sample t=300 elapsed=300s ---
chrome procs: 4
dom bytes so far: 40
stderr bytes so far: 907560
segfault lines so far: 0
=== rc=0 elapsed=301s dom=40 stderr=907560 ===
```

Before the fix this exact instrument gave `dom=0`, stderr frozen at 13493 bytes
after t=120, and a `VideoCaptureThr` `error 14` fault. Now: **zero segfaults**
(the two `segfault lines so far: 0` lines are the only "segfault" strings in the
serial log), `rc=0`, and a **40-byte DOM** — the empty serialized document that
§4ad once saw in one of three runs, now reproducible. Stderr grew to 907560 bytes
of ordinary Chromium `Histogram:` output through `WebUI.ShownUrl`,
`Webapp.NavigationCapturing.Result` and the rest — a browser that ran the UI
path to completion, not one that died halfway. The 40 bytes are the empty
document (`<html><head></head><body></body></html>`-shaped), so a *populated*
page is still unmeasured; what is measured is that the browser completes
`--dump-dom about:blank` with a zero exit on this kernel, and the fault that used
to kill `inotify_reader` is gone.

**A POPULATED PAGE, WITH JAVASCRIPT, NOW DUMPS TOO.** The empty document left
open whether the *content* path works, so `domcontent2.sh` dumped a local
`file://` page whose `<h1>` held a static marker `MPOS_DOM_CONTENT_7f3a9c` and
whose inline script replaced that text with `MPOS_DOM_SCRIPT_2b8e1d`. First run
(`domcontent.sh`, no sampling) hung to the outer timeout — the same probabilistic
flake §4ad recorded, not a stable failure — so it was re-run with sampling:

```
--- sample t=90  elapsed=182s ---  chrome procs: 12  dom: 0    content=0 script=0
--- sample t=180 elapsed=183s ---  chrome procs: 12  dom: 0    content=0 script=0
--- sample t=300 elapsed=301s ---  chrome procs: 4   dom: 240  content=0 script=2
--- sample t=420 elapsed=420s ---  chrome procs: 4   dom: 240  content=0 script=2
=== rc=0 elapsed=420s dom=240 stderr=4918 ===
```

The serialized DOM is the whole page:

```html
<!DOCTYPE html>
<html><head><title>MPOS DOM Probe</title></head>
<body><h1 id="probe">MPOS_DOM_SCRIPT_2b8e1d</h1><p>hello from mpos</p>
<script>document.getElementById('probe').textContent='MPOS_DOM_SCRIPT_2b8e1d';</script>
</body></html>
```

The static marker is **absent** and the script marker appears **twice** (the `<h1>`
plus the literal inside the `<script>` source): the DOM was serialized **after
the inline JavaScript ran and mutated the tree**. Zero segfaults, zero `error
14`/`error 7`, `rc=0`. This is not an empty shell — file I/O, HTML parsing,
`document.getElementById`, and script execution all completed, and the mutated
DOM was serialized back out. What remains unmeasured is a page that needs the
network, a real compositor/GPU path, or a full desktop session (§5); the DOM
content-and-script path itself is now measured working.

## 4aj. The DOM "flake" and the run-4 heap panic: both were harness, not kernel

The populated-page run above hung once to the outer timeout on its first attempt.
Before treating that as a probabilistic kernel hang, I measured a **four-round**
sequence in one boot with a bounded harness (`build/imgcmd/domflakerate.sh`:
`timeout -k 10 360`, early exit as soon as the DOM file is non-empty, and a
`HANG STATE: chromium procs=…` line whenever the 360 s KILL backstop fires):

```
run 1: rc=0 elapsed=276s dom=240 script=2 stderr=4918
run 2: rc=0 elapsed=308s dom=240 script=2 stderr=4920
run 3: rc=0 elapsed=367s dom=240 script=2 stderr=4958
run 4: (never reported)
chrome_crashpad[1187]: segfault … error 4 in /lib/ld-musl-x86_64.so.1
PFDIAG page=… NOT MAPPED … vma=0x9 (r--) kind=object(private) … nothing brought it in
PFDIAG fault_in=vma[/usr/lib/libstdc++.so.6] … r--u kind=object(private)
heap: no frames left for order 0 (4096 bytes requested)
KERNEL PANIC: memory allocation of 4096 bytes failed
```

Three findings, each a correction of an earlier reading:

1. **No DOM hang reproduced: 0/3 rounds** hit the KILL backstop or printed a
   `HANG STATE`. Every completed round produced the 240-byte DOM with the script
   marker twice. The original 540 s hang was the harness: `timeout 420` sends
   TERM only, Chromium ignores it, and `wait` never returns. The `poll spin
   slot=17 … read=false write=true` line that appeared alongside it also appears
   in **successful** rounds, so it is a benign diagnostic, not the hang.
2. **The run-4 heap panic was orphan accumulation, not a kernel frame leak.**
   The harness killed only the launcher with `kill -9`; Chromium's zygote,
   renderers and two `chrome_crashpad` helpers are reparented to init and keep
   their address spaces (Linux's own `forget_original_parent` behaviour, already
   measured here in §4's exit-signal work). Four rounds leave four such orphans
   per round holding frames until the PMM runs dry. The crashpad fault's
   "nothing brought it in" is the §5.6 shape (a mapping whose node has no pages
   once the allocator itself is out), not a new fault path.
3. **Frames are returned correctly when the processes actually exit.** A
   follow-up (`build/imgcmd/leakprobe2.sh`) matched **all** chrome-family process
   names (`chrom|crashpad`, the original `grep '[c]hromium'` missed
   `chrome_crashpad`), printed the survivor list, and sampled `MemFree` between
   rounds:

   | point | MemFree (kB) | chrome procs |
   |---|---|---|
   | boot | 2993924 | 0 |
   | run 1 end | 2292576 | 4 (`chromium` ×2, `chrome_crashpad` ×2) |
   | broad cleanup | 2979232 | 0 |
   | run 2 end | 2284120 | 4 (`chromium` ×2, `chrome_crashpad` ×2) |
   | broad cleanup | 2970776 | 0 |

   Recovering to 99.5% of boot every round, with another clean DOM on run 2 and
   zero panics, closes the leak reading. The ~15–23 MB residual is the kernel
   slab high-water mark — `src/mm/heap.rs:16-19` documents that
   slab runs are never returned — plus log-ring growth, both bounded by design.

DOM content-and-script is therefore not just reachable but repeatable; the two
scares on its path were both harness defects, and no kernel change came out of
this section.

## 5. Third item — the GFXINFO/sandbox surface, unmeasured here

Not reached in this run because the process died before the browser proper started,
but known from the package's own dependency list and from what Chromium does first:

- it is started **without** `--no-sandbox` in a desktop session, so `chrome-sandbox`
  (a setuid helper, present in the image at mode `04755`) runs, and it wants
  **user namespaces**, `prctl(PR_SET_NO_NEW_PRIVS)`, and `seccomp` — all served, but
  the combination under a sandbox is not pinned;
- `--headless --disable-gpu` deliberately avoids the GPU path. A **rendering**
  browser needs DRM/GBM/EGL, and this repo's own §7.4 records that the GL path
  works for weston and niri and kmscube — but `chromium`'s own GPU process has
  never been measured here.

These are listed as **unmeasured**, not as gaps, precisely because this run did not
reach them. Naming them as gaps would repeat the mistake §6.194 records.

## 6. Recommended order, and why

1. **`PTRACE_SEIZE` / `PTRACE_INTERRUPT`** (Finding B) — **landed**, and re-measured
   on 2026-11-17: the option word, the two different refusals (`EIO` for an attached
   tracee, `ESRCH` for an untraced one) and `PTRACE_EVENT_STOP` are pinned by
   `t-ptrace-seize`. What remains of this item is `PTRACE_LISTEN`, which needs the
   seized group-stop path first (§4).
2. **`st_dev` in `Metadata`, and the maps device column** — **done** (§4b, defect 1):
   the column is the mount's `st_dev` now and `t-maps-identity` pins it. Finding C's
   *fact 2* is **done too** (§4c): the exec image's lines report their file's offset,
   device and inode, and its `.bss` tail is a separate file-less line. What remains of
   the family is the paging itself (the pages are still placed, not demand-paged) and
   `ETXTBSY`, both named in §4c and neither on Chromium's path.
3. **The `libdbus` `r-x` write** (Finding A). Not a syscall gap — Linux faults on the
   same access — but a library writing its own text segment means something upstream
   is wrong: a relocation the loader mishandled, or a `TEXTREL` the package should not
   have. Worth finding because it is a *reader* of the loader, and the loader is what
   every program here goes through.
4. **The `exec`-image file-backing question** (Finding C's fact 2). This is the one
   that needs a design decision rather than a fix. It is listed last because it is the
   largest, and because the first three items may change what it needs to be.

**What Chromium itself needs after these is unknown, and that is stated rather than
predicted.** The run above never reached the browser proper — it died in the crash
handler before the GPU or sandbox paths were touched. Any claim about "Chromium needs
X next" beyond the four items above would be a guess dressed as a plan.

## 7. What this analysis does **not** claim

- It does not claim Chromium is close to rendering. `--version` and a `main` entry
  are not a browser.
- It does not claim the `libdbus` fault is harmless — only that it is not a
  **syscall-shape** bug, and that Linux behaves the same way for the same mapping.
- It does not claim `PTRACE_SEIZE` is all that stands between this kernel and a
  browser. It claims it is the **first measured** blocker, which is a different and
  checkable statement.
- It does not claim a browser will render after the four items. It claims those four
  are what the measurements name, and that everything past them is unmeasured.
