# Archived: Chromium analysis §3m, §3n, §3p, §3r, §3s (negative results)

Moved out of [07-chromium-analysis.md](../07-chromium-analysis.md) on 2026-12-07 to keep
the doc budget (the three honest answers are cut, archive, split). None of these is cited
by a `§3m`/`§3n`/`§3p`/`§3r`/`§3s` pointer anywhere in the tree; the text is unchanged,
so a later reader can still find why each hypothesis was refused. §3l, §3o and §3q - which
`ROADMAP.md` does cite - stay in the live file.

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
