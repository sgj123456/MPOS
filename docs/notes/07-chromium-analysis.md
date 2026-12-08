# Chromium on MPOS: what actually blocks it (measured 2026-11-16)

This is an **analysis**, not a plan retrofitted to look tidy. Everything below was
measured on the machine this repo boots, by booting the installed disk image and
running Chromium inside it.

## 0. The starting fact, and why it reframes the question

**Chromium is already installed in the image and already starts.**

_Anchors:_
- What remains is the gap between "the process starts" and "the browser renders a

## 1. How it was measured (so the readings can be trusted)

- `xtask run` cannot be used from this sandbox: its privileged image rebuild needs `sudo`, which the container blocks (`sudo: 已设置"no new privileges"标志`). - The **installed image** was booted directly as a virtio disk with OVMF, which is …

## 2. What the boot produced (the raw failure)

``` Chromium 157.0.8103.50 <- --version works inotify_reader[719]: segfault at 7e269cad419b ip 00007e269cad419b sp 000000003fa9de78 error 14 in /usr/lib/libdbus-1.so.3[1119b,7e269cac3000+25000] PFDIAG vma=0xd (r-xu) kind=object(private) …

## 3. Finding A — the `libdbus` fault and the `trap 3` are **Chromium's own CHECK**, and the kernel is right

The first reading of this run produced two alarming lines and both turned out to be **correct kernel behaviour**, which is worth recording because the wrong reading was written down here first and had to be overturned by measurement.

### `error 14` is not a reserved-bit violation

The Intel decode reads `14 = 0b1110` as `P=0, W=1, U=1, RSVD=1`, and the obvious reading — "the kernel set a reserved bit in a page table" — is **wrong**. On x86 the W bit is *undefined* when `P=0` (the SDM only defines it for protection …

### A never-touched executable page **does** populate

The follow-on hypothesis — that the demand path refuses to fill an executable page because the fault carries `W=1` and `Vma::permits(true)` is false for `r-x` — was **tested and refuted** (`probe-fetchfault`, a 256 KiB `r-x` private …

### `trap 3` with `bytes = [0f, 0b, …]` is self-consistent

`#BP`'s saved `rip` points **after** the `int3` — the kernel's own comment says so — so a byte dump from that `rip` shows the *next* instruction. Verified directly with a purpose-built page (`probe-ripafter`, bytes `cc 0f 0b cc 0f 0b cc …

## 3b. Finding A2 — FIXED: `mremap` made an eager page supervisor-only

With `DBUS_SESSION_BUS_ADDRESS` set, Chromium got further and produced a fault that **was** a real kernel bug. It is fixed; this is how it was found, because the route matters for the next one.

### The decode

- `error 5 = 0b101` → `P=1`, `U=1`, `W=0`: a ring-3 **read** of a page that **is present**; - the PTE is `0x800000003acfd003`. Masking the physical address out (`phys = 0x3acfd000`, which PFDIAG printed) leaves **`P=1, W=1, U=0, NX=1`** — …

### The bug

`mremap` carries each page's frame to the new address and re-maps it with `USER` only when the page is *reachable from ring 3*:

### The pin, and the counterfactual that had to be fixed first

`t-mremap-eager` (6 guest claims, both arms). Its **first** version used an anonymous mapping and passed **against a deliberately broken kernel**, because `MREMAP_MAYMOVE` only *permits* relocation — a page that can stay put is left alone …

## 3c. Re-measured on a kernel carrying the A2 fix — and how to boot one at all

### The measurement harness, recorded because it is not obvious

`cargo xtask run` cannot refresh the image here (its privileged half needs `sudo`, which this container blocks), and the **loader embeds the kernel**, so editing `build/mpos-uefi-x86_64.img`'s root filesystem can never change which kernel …

### What the fixed kernel showed

With `EFI/BOOT/BOOTX64.EFI` replaced by a loader built from the fixed kernel, Chromium ran again. **The `U=0` fault is gone**: the only `PFDIAG` line of the run is `pte=0x3fa18005 P=1 W=0 U=1` — a present, **user-accessible**, read-only …

## 3d. Finding B — FIXED: `NT_PRFPREG` was the whole of crashpad's `EIO` storm

The 12 `ptrace: I/O error (5)` lines were **not** an unknown request: a temporary diagnostic on `ptrace`'s unknown-request arm printed nothing at all. Reading the `GETREGSET` arm found it:

## 3e. What actually blocks Chromium now — measured state of the live process tree

After the two kernel fixes (A2 `mremap`, B `NT_PRFPREG`), the picture changed enough that the earlier "it takes its own CHECK and dies" reading no longer holds. A harness that starts Chromium in the **background** and lets the guest shell …

## 3f. The live process, sampled over time — DOM once, then a stable stall on resources

Sampling `/proc/<pid>/syscall` three times across ~44 s (`ipc2.sh`) produced **9096 bytes of output in one run** — the only time DOM-like output has ever appeared — but a repeat with a longer wait and **no sampling** produced 0 bytes after …

## 3g. Negative results (2026-11-17) — what did NOT reproduce, so nothing was landed

Several follow-ups were tried and explicitly did **not** yield a landable fix. They are recorded so a later reader does not re-litigate them.

## 3h. FIXED — `/proc/<pid>/exe` reported the caller's raw argument, not an absolute path

Chromium's stderr named `/proc/self/chrome_100_percent.pak` and `/proc/self/resources.pak` as resource paths it could not load. A resource loader locates itself with `dirname(readlink("/proc/self/exe"))`, so a **relative** link sends it to …

## 3i. The `exe` fix verified on the image — and the next blocker is the GPU process

With a loader carrying the `/proc/<pid>/exe` fix built into the image's ESP, the Chromium run changed in a measurable way:

## 3j. The stall is real and stable: output freezes at ~100 s and never moves

Earlier passes called this "flaky" because short runs differed. A long, uninterrupted run with progress sampled every 25 s (`long.sh`) settles it - and the answer is **not** flakiness:

## 3k. Post-freeze sample: the main process is GONE, zygotes are zombies

Section 3j said output freezes at ~100 s. Sampling `/proc` **after** the freeze (`frozen.sh`, t=130 s) shows why, and it is not a deadlock:

_Anchors:_
- **concurrency** - the same shape `resolve_anon_fault`'s own §6.181 note records (a

## 3l. The concurrency probe reproduced nothing — and that names the untested half

Section 3k said the `error 14` needs concurrency. A 6-thread probe that maps a 512 KiB `r-x` file privately per thread and touches every page 40 times (`probe-mtfetch`) completed with **30720 page touches and no fault at all**.

## 3m–3n. Archived: two probes that faulted nowhere (moved 2026-12-07)

An ext4-concurrency probe and a cold-page probe, each of which faulted nowhere; the text is in [archive/07-chromium-negative-results.md](archive/07-chromium-negative-results.md).

## 3o. The whole sched family is correct — crashpad's ENOSYS warning is not this kernel's

Chromium's crash handler repeats `sched_getscheduler: Function not implemented (38)`, and three passes treated it as a possible kernel gap. It is not, and the measurement is direct rather than an inference.

## 3p. Archived: descriptor flags and handover were correct (moved 2026-12-07)

A negative result kept whole in [archive/07-chromium-negative-results.md](archive/07-chromium-negative-results.md).

## 3q. The stderr tail, finally — and what it rules out

Every earlier pass lost Chromium's stderr because the guest's `/tmp` died with it. A run whose shell prints `tail -30 /tmp/te.txt` **after** the browser is killed finally closed that gap (`tail.sh`). The last three lines:

## 3r–3s. Archived: the stderr tail and the self-locating trap (moved 2026-12-07)

Two more negative results in [archive/07-chromium-negative-results.md](archive/07-chromium-negative-results.md).

## 4. Finding B — FIXED: `PTRACE_SEIZE`/`PTRACE_INTERRUPT` were missing, and crashpad needs them

This was the first real, nameable gap in the trace:

## 4b. Finding C — `/proc/<pid>/maps` reports **file offset 0 and dev/inode 0 for every segment**, and that is a bug

Two crashpad lines come *before* the ptrace storm and are a **separate** defect:

## 4c. FIXED — the exec image reports the file it came from, and `.bss` is its own line

§4b's fact 2 said a fix needed "file-backed VMAs for `exec` images (a real memory-management change) or an acceptance that `maps`-based unwinders cannot resolve this kernel's images". The first reading was too strong, and measuring before …

## 4d. FIXED — `GETREGSET`'s `iov_len`, and a probe that refuted its own first reading

With `LISTEN` in and the image carrying the current kernel (§3s), the crashpad stderr changed shape:

## 4e. An observed defect that is **not** Chromium's: a static glibc binary cannot return from `main`

Chasing §3s's `CHECK` down, a smaller and much sharper fact fell out, and it is written down here because it changes what "the kernel's part of this chain is clean" can mean.

_Anchors:_
- Chromium child was doing in §3s: the `#BP` there is `IMMEDIATE_CRASH`, but a

## 4f. `PTRACE_SINGLESTEP` was a synonym for `SYSCALL`, and the static-exit bug is not PTR_MANGLE

§4e left two things open: why a static glibc program segfaults on its way out of `main`, and how to inspect it. The instrument came first, and it was itself the defect.

_Anchors:_
- So §4e's PTR_MANGLE reading was **a symptom, not the cause**: with the

## 4g. Two probe bugs, one real finding, and one still-open stop

§4f said "no `.init_array` constructor ever runs" from a trace, and §4e before it said the pointer guard was zero. **Both readings were artifacts of the probes**, and this section is the correction, because in this repository a wrong …

## 4h. A planted breakpoint is the tracer's stop, and the exit fault is located

Two more `ptrace` defects fell out of making the instrument honest, and with both fixed the static-exit question is finally narrowed to a **specific instruction range** rather than a guess.

## 4i. The second trip dispatches `ef_at`, and the probe's entry arithmetic was wrong

§4h ended with a narrow question: read the node that the second trip through `__run_exit_handlers` dispatches from. Measured (`trip2.c/rd.c`, breakpoints at `0x4063ff` and `0x406427`):

## 4j. `call_fini` returns cleanly; the fault is one instruction into the next dispatch

§4i's probe misread the entry, so this pass read the **register** instead of a guessed struct offset, and then walked the whole exit with breakpoints.

_Anchors:_
- *contains* is not yet claimed). §4e's and §4f's earlier stories are fully

## 4k. The dispatches point at `call_fini` twice, and the second one never returns

§4j left one question: is the node's `count` decrementing, and what does each dispatch actually call. Read from the register, at the mangle pair itself (`same.c/first.c/dump.c/cnt.c`):

_Anchors:_
- **correct**, and §4i's "the probe misread the entry" was right about the probe and

## 4l. `call_fini` returns, the guard byte works, and the fault is inside the first `dtors` call

§4k's last probe patched a call site *and* its return, which makes "did it return" unanswerable. With **one patch at a time** (`one.c/w.c/two.c`) the answers are clean:

_Anchors:_
- **The `completed.1` guard works, and §4k's recursion story is wrong.** Read
- `call_fini` is therefore **not** an infinite recursion - and §4k's model of it is

## 4m. The frame-info registration is called and does not land - the defect is named

§4l asked two questions and both are answered, which closes the search for the static-exit fault's *location*:

_Anchors:_
- (`docs/notes/` §9.1: a `static` with a zero initializer and no writer lands in

## 4n. `.bss` writes are fine, the registration works, and the fault is the second `btree_insert`

Three hypotheses from §4m fell in one pass, each to a reading.

_Anchors:_
- `p_memsz` correctly and a `.bss` write sticks. §4m's "`.bss` write that does not
- **The frame registration does work.** §4m read `registered_objects` after

## 4o. The last `.bss` page is filled with `0xff` at the moment of death

§4n ended on a lock question. The locks are not the fault, and the answer is stranger: **a page of the process's own `.bss` is overwritten with `0xff` as it dies.**

_Anchors:_
- **`.bss` writes themselves are fine** (§4n: 263 pages written and read back, the

## 4p. The `0xff` was the probe's own error return, and TLS is fine

§4o's headline - "the last `.bss` page is filled with `0xff` at the moment of death" - is **wrong, and it was the probe.** Two readings settle it.

_Anchors:_
- `0xff...ff` in §4o is that sentinel read as data. Read through `/proc/<pid>/mem`
- **TLS is not the defect either.** §4p's momentary suspect was `%fs` being zero,

## 4q. `malloc`'s arena resolves correctly, and the NULL is past the bin lookup

§4p left one question: why `__libc_malloc(0x100)` returns NULL during `frame_dummy`, when the same size succeeds thousands of times afterwards. This pass narrows where inside `malloc` it happens, and clears the parts that are fine.

## 4r. `ifunc` is fine, `_exit` is fine, and the fault is a second `call *%rax`

§4q left `malloc` returning NULL unexplained. This pass chased two suspects and **cleared both**, leaving one clean bracket around the fault.

## 4s. The exit loop never advances: `count` reads 2 at every dispatch, `rsp` never moves

§4r bracketed the fault to "the second `call *%rax`". This pass reads the loop directly, and the answer is not a bad pointer at all - it is a **loop that does not advance**.

_Anchors:_
- So §4p's ".bss writes" and this pass's fixed-address writes both work; the count

## 4t. Two of §4s's three conclusions survive; the third was the probe again

§4s concluded that `count` reads 2 at every dispatch. Two of its three readings hold up; the third was produced by a defect in the probe, and the difference matters for where the next pass looks.

## 4u. A fault's signal never reaches the tracer - the gap that hid every crash from me

§4t ended with "the next probe must re-arm correctly". It can, now (`clean.c` is a harness whose peek failure is fatal and whose re-arm is a single-step over the original instruction), and its first reading is clean and short:

_Anchors:_
- **One pass through the loop head, then death.** No repetition - so §4s's "count

## 4v. FIXED: a faulting tracee stops for its tracer - and the crash is inside `call_fini`

§4u named the gap. This pass closes it, and the first register set the tracer ever saw at a fault answers where the crash is.

## 4w. `call_fini` is clean; the first `atexit` entry holds a **stack address**

With §4v's `fault_stop` in, a breakpoint at `call_fini`'s loop body and `_fini`'s `ret` produces a complete, trustworthy trace of the finaliser walk (`loop2.c/after.c`):

_Anchors:_
- **And a correction to §4v**: its "the fault is inside `call_fini`" was wrong - the

## 4x. FIXED: `execve` did not zero `%rdx`, and that is the whole static-exit defect

The investigation that began at §4e with "a static glibc program segfaults returning from `main`" ends here, and it ends at **one instruction**.

_Anchors:_
- The `fault_stop` capability §4u named, and that §4v added, is what made the last

## 4y. Re-measured on the fixed kernel: Chromium's stderr is clean, and the trap site is confirmed

With `%rdx` fixed (§4x), the same headless run against the installed image:

_Anchors:_
- `No such process` storms, `Couldn't initialize main thread`) is gone. What remains

## 4z. FIXED: a traced task whose tracer passed the fault on now runs its own handler

Found while writing `t-ptrace-fault-stop` (§4v's pin), and it was the one shape in the `fault_stop` family left open at §4v - named then, **closed here**. It is recorded at this length because the section that named it stated a rule that …

_Anchors:_
- **The claim that was wrong, and how it got written.** §4z's first version said
- **What this kernel did instead**, measured when §4z was written (diagnostics since

## 4aa. FIXED: `/proc/<pid>/task/` answered `st_nlink = 2`, and that is why every zygote died

The `IMMEDIATE_CRASH` §4y located is not a `CHECK` with a message. Read at the instruction, it is a **`fstatat` of `self/task/` whose answer the program rejects** - and the reject is correct, because the number this kernel gave it …

### The instruction that fires

`rip` in the `traps:` dump is the `ud2` after the `int3`, and with no tracer attached this kernel does not rewind it (the `-1` is gated on `tracing_self()`, 0d7e65b), so the instruction that actually fired is one byte earlier. Disassembled …

### What Linux answers, measured

Host, Linux 7.3.4, `os.lstat`:

### What this kernel answered

One boot, `busybox stat -c '%h'`, **before** the fix:

### The fix

`Inode::nlink` is overridden where the count is a fact about the tree, with the rule recorded **on the directory** rather than derived from its contents, because two directories of the same shape disagree (`/proc/bus` is `2 + its one …

### Re-measured, same boot after the fix

``` /proc/1/task nlink=3 entries=1 <- Linux 3, and the number Chromium reads /proc/1/task/1 nlink=5 entries=17 <- 2 + 3 subdirs (this tree has fd/fdinfo/ns) /proc/1 nlink=6 entries=36 <- 2 + 4 subdirs /proc/1/fd nlink=2 <- unchanged …

### What it changes about Chromium

**The zygotes stop dying, and the browser runs where it used to vanish**: see §4ab for the sampled run. What was the first blocker is no longer one; the fault that remains is §3a's libdbus/libnss3 `r-x` self-write, which Linux refuses …

### The pin

- Host: `vfs::procfs::tests::a_proc_directories_nlink_counts_its_subdirectories` - the three rules, each as a **movement** (a file must not move the count, a subdirectory must; `/proc/sys` must stay `1` beside an identically-shaped …

### A second instance of the same defect, found by the pin - and FIXED

The pin's first draft used a scratch directory of its own as the control - "an empty tmpfs directory is `2`, one subdirectory makes it `3`", the rule everyone knows. It failed: **this kernel answered `2` there too.** `RamDir` …

## 4ab. Re-measured after §4aa: the browser survives, and the remaining fault is the §3a shape

With `st_nlink` fixed, the same headless run (`--dump-dom about:blank`, sampling every 15 s):

_Anchors:_
- **The fault that remains is §3a's, not a new one** - but the reading of it below
- `resolve_anon_fault` has already resolved the frame - §3l recorded that - and the

## 4ac. FIXED: the clear-tid word was one per address space, so `pthread_join` hung

The §4ab run left the browser alive and `--dump-dom` producing nothing. The next instrument was the §3k multi-thread `r-x` probe re-run against the fixed kernel. It reproduced something else, and it is a kernel defect, not a Chromium one.

## 4ad. Re-measured again after §4ac: `--dump-dom` produced a DOM, once

One run of three on the clear-tid-fixed kernel produced the DOM:

_Anchors:_
- - The zygotes no longer crash (§4aa), the browser survives well past the old
- - The clear-tid fix (§4ac) did not remove the two `error 14` faults that still
- `libnss3.so`) - so those are §4ab's corrected reading (an instruction fetch of

## 4ae. FIXED: the allocator's own refusal looped the machine to death

The five-run instrument §4ad asked for was tried, and it found a machine-killing defect instead of a rate.

### What the boot did

`dom6.sh` ran `--dump-dom about:blank` five times in one boot. Three runs launched and none produced a DOM (`rc=0 ve=8840 vo=0`, `rc=143 ve=2434 vo=0`, `rc=0 ve=6526 vo=0`); runs 4 and 5 never started, because after run 3 the kernel …

### The mechanism, which is two facts multiplying

**Fact one: the allocator printed from inside its own borrow.** `Slab::alloc_large` (`src/mm/heap.rs`) has two refusal diagnostics - the over-sized bookkeeping table full, and the frame allocator out of memory. Both were `crate::println!` …

### The fix, and it is two changes because the two facts are two bugs

1. **A refusal is data, not a print.** `Slab::alloc_large` now takes `refused: &mut Option<Refusal>` (`Refusal::{LargeTableFull, NoFrames}`) and `KernelHeap::alloc` speaks **after** the guard has been dropped, formatting into a 96-byte …

### The pin, and the two instrument errors it took

A heap pin cannot be a host test (`src/mm/heap.rs` is `#[cfg(target_os = "none")]` and has no `mod tests`), so it is a boot self-test case: `mm-late.refusal_speaks` in `src/mm/kunit.rs`, registered in `src/board/kunit.rs` as …

### The same misreading, in miniature, twice in one evening

Both facts above were "obvious from the code" and both were read wrongly first:

### And the `error 7` measurement this boot brought

The 776 lines immediately before the first panic are the clearest reading of §3a's `r-x` self-write yet obtained:

## 4af. FIXED: one fault site could write the boot's whole budget

§4ae's fix made the machine survive the five-run instrument, and the next run of it showed what had been *behind* the panic: not a browser problem but a report problem.

### What the bounded-panic kernel did instead

Same image, same script, same budget as §4ae's five-run attempt, on the kernel with the allocator refusal moved out of the borrow and the panic path made allocation-free:

### Why this kernel's report cannot be unbounded

Linux allows the loop: a `SIGSEGV` handler that cannot repair its page returns, the instruction re-executes, and it faults again, for ever. That part is the program's own bug and this kernel does not try to stop it (§4ae records the same …

### The cap

`crate::sched::signal::FaultRepeats` - a small pure state machine, host-tested, because the policy is "how much is this worth saying" and not "what does the machine's fault word mean":

## 4ag. NAMED GAP: with userspace holding the machine, the kernel heap can still panic

§4af's cap made the report bounded and the machine survived the fault storm. The boot still died, on the run *after* the storm, and the way it died is a defect of its own:

_Anchors:_
- That is `AGENTS.md` §8.0's named gap - the global allocator panics on failure -

### What the measurements rule out, and what they point at

Three probes, each its own boot on the same image (`disk-flood.img`):

### Why the reserve did not hold

`src/mm/pframe.rs:59 pub const USER_FRAME_RESERVE: usize = 1024` (4 MiB) is held back from **user demand paging only**: `Pmm::alloc_for_user` refuses at `free_frames() <= USER_FRAME_RESERVE` (`src/mm/pframe.rs:513`), and that is the whole …

_Anchors:_
- Named here rather than fixed: it is the global-allocator design change §8.0 has

## 4ah. The DOM rate measured with 6 GiB: memory pressure was not the blocker

§4ag named a real gap — a program that fills the machine can still panic its kernel heap — and it was reasonable to ask whether that gap was what kept `--dump-dom` from producing output. It is not. The same five-run instrument (§4ad) was …

_Anchors:_
- The only fault in the 6 GiB boot is §3a's shape: `inotify_reader[1059]: segfault

## 4ai. FIXED: two tasks faulting one file page killed the loser

§4ab corrected §3a's `error 14` to `0x14` = `P=0, I/D=1` — an instruction fetch from a not-present page — but left the mechanism open. This section closes it. The instrument is `domverbose.sh`: one `--dump-dom about:blank` with …

_Anchors:_
- DOM was serialized back out. What remains unmeasured is a page that needs the

## 4aj. The DOM "flake" and the run-4 heap panic: both were harness, not kernel

The populated-page run above hung once to the outer timeout on its first attempt. Before treating that as a probabilistic kernel hang, I measured a **four-round** sequence in one boot with a bounded harness (`domflakerate.sh`: `timeout -k …

## 5. Third item — the GFXINFO/sandbox surface, unmeasured here

Not reached in this run because the process died before the browser proper started, but known from the package's own dependency list and from what Chromium does first:

## 6. Recommended order, and why

1. **`PTRACE_SEIZE` / `PTRACE_INTERRUPT`** (Finding B) — **landed**, and re-measured on 2026-11-17: the option word, the two different refusals (`EIO` for an attached tracee, `ESRCH` for an untraced one) and `PTRACE_EVENT_STOP` are pinned …

## 7. What this analysis does **not** claim

- It does not claim Chromium is close to rendering. `--version` and a `main` entry are not a browser. - It does not claim the `libdbus` fault is harmless — only that it is not a **syscall-shape** bug, and that Linux behaves the same way …

