# AGENTS.md

Repository reference for MPOS. Related docs:
`README.md` = what MPOS *is*; `docs/ARCHITECTURE.md` = how it is put together, the module graph and
where the layering is violated; `docs/BUGS.md` = **what is broken or missing**, one row per defect;
`docs/ROADMAP.md` = what the kernel *is* and what is next; `docs/notes/` = the evidence behind both (one file per phase plus an
index split from the old single `NOTES.md`; a `§N.M` pointer routes through `docs/notes/index.md`);
`docs/uapi/` = the userspace-visible surface as one row per promise.

---

## 1. Repository map

| Path | What lives there |
|---|---|
| `src/` | kernel crate `mpos`: `lib.rs` (host-testable) + `main.rs`, the one architecture-independent entry and panic handler, over `src/board/` — the boot: one `start` and one flow for every machine (`flow.rs`: console, device step, ramfs, archive, display, wire, stack, pid-1 handoff), the steps with ordering contracts (`steps.rs`) and the banner/canary/park/panic reporting (`report.rs`). The flow carries no architecture; which *transport* carries a device is the probe's question (`src/drivers/virtio/probe.rs`), and the kernel mounts nothing but the ramfs — `/dev`/`/proc`/`/sys`/the root/the share are the initramfs script's (`assets/initramfs/core/init`). Why here and not `mpos-arch`: `docs/ARCHITECTURE.md` §3's downward-only rule. A test build adds `suites.rs` + `kunit.rs` (the one place that lists suites); the boot narrative and its measurements are `docs/notes/` §15.19–§15.23 |
| `arch/` | `mpos-arch`, the machine layer: `hal/` (the capability traits, their forwards, `hal::kernel`'s table of kernel services), `arch/{x86_64,aarch64}/` (the two ports, their linker scripts, everything that *is* the machine) and `early/` (the same machines as the *bootloader* sees them — descriptors, wire, jump — the tree compiled for `-unknown-uefi` rather than `-unknown-none`, `docs/notes/` §14.6). A crate so the machine layer cannot name the kernel (§3); `src/lib.rs` re-exports `{arch, hal}` so kernel paths are unchanged. Not under `crates/` — that means "host-testable leaf", and this cannot compile for the host |
| `crates/` | downward-only leaf crates (§3): `err`/`abi`/`pci`/`date`/`binfmt`/`cred`/`uts`/`seccomp`/`term`/`ahci`/`gpu`/`evdev`/`uinput`/`blk`/`fdt`/`bootinfo`/`vm` |
| `boot/` | `mpos-boot`, the UEFI loader — its own target (`-unknown-uefi`), no kernel dep, no architecture in it at all (the three machine things it needs are `mpos-arch`'s `early/`). A **library plus a thin `#[entry]` binary**: `src/lib.rs` (`mpos_boot::run`) holds the whole sequence and `src/main.rs` is the firmware entry that calls it, so the kernel can become the second caller (`docs/notes/` §14.7). The handoff record is one definition in the `crates/bootinfo` leaf, read by both machines and both sides of the seam |
| `xtask/` | `mpos-xtask`, the build/run/test front-end; `xtask/README.md` documents every command |
| `user/` | `mpos-user` (`std` programs); `user/tests/` is the whole ABI suite — the `no_std` suite that sat beside it in `user/abitest/` finished moving across (§15.11's last batch) and was deleted, as was the wired-into-no-build `user/staging/`; a measurement's instrument now lives beside the claim it measured (a probe under ``, a table in the `docs/notes/` row) or in the test itself |
| `fuzz/` | `mpos-fuzz`, **its own workspace**: libFuzzer targets over the kernel's parsers |
| `assets/rootfs/`, `assets/configs/rootfs.toml` | the guest image's contents, for both machines: `rootfs.toml` is one file in three sections (`[default]` is the baseline both read, `[x86_64]`/`[aarch64]` are each machine's own half), and `assets/rootfs/x86_64/` + `assets/rootfs/aarch64/` are the two overlay trees; `assets/rootfs/core/` is the shared half merged before either |
| `assets/initramfs/`, `assets/configs/initramfs.toml` | the early-userspace tree the kernel unpacks as its first root, and its packages — the **same three-part overlay as the rootfs** (`core/` merged first, carrying the one `/init` both machines run; each machine's own tree over it, empty today), built by the **same pipeline** (`xtask/src/initramfs.rs`) through its toml section |
| `assets/configs/machine.toml` | what the image is *booted* on — memory, cpus, devices, run mode — in the **same three sections**. Host-side only, so editing it never reinstalls |
| `assets/configs/tests.toml` | which test programs the sweep runs by default, and its groups — one file in the same three sections as every config file, where the only exclusion-shaped group is a machine's `gaps` |
| `assets/configs/busybox-applets.txt` | the applet paths (`bin/ls`, `sbin/init`, …) one per line, from `busybox --list-full` — the farm `rootfs::lay_applet_farm` links on every build, *before* the overlay; pinned on both machines by `t-busybox-farm`. Why the build lays it: `docs/notes/` §15.34 |
| `build/`, `target/`, `build-test/` | build output and scratch. Never edit, never commit |

Root `Cargo.toml`: `default-members = ["."]` is load-bearing — without it a plain `cargo build`
would build the musl user programs for the host.

---

## 2. Build, run, verify

Prereqs: the six targets and the host tools (`qemu-system-{x86_64,aarch64}`, OVMF/AAVMF, the image
and `musl` toolchain pieces) are listed in full in `xtask/README.md` — check them there.
`rootfs`/`initramfs` fetch Alpine packages over the network.

| Command | What it does | Root? |
|---|---|---|
| `cargo xtask build` [`--arch x86_64\|aarch64`] | kernel + UEFI loader, **for the machine `--arch` names** — the switch drives both `--target`s (`x86_64\|aarch64-unknown-none` and `-unknown-uefi`), not just which image gets booted | no |
| `cargo xtask disk`/`rootfs`/`all` [`--arch x86_64\|aarch64`] | the disk image and the Alpine tree installed into it, **for the machine `--arch` names**: `disk` creates its raw image, `rootfs` formats the GPT, installs the packages through the block layer and writes its boot files, `all` does the lot after the kernel and the archive. One implementation for both machines; the per-machine parts are the package architecture, the boot file name and the overlay tree. A kernel/loader/initramfs change refreshes **boot files only** — no package install | yes, taken by the command itself — run it as your own user |
| `cargo xtask run` [`--mode terminal\|gui\|mirror`] [`--arch x86_64\|aarch64`] | boot in QEMU, rebuilding stale bits. `--mode` picks the window backend and the guest's `console=` list together; `--arch` picks the image — each machine boots its own installed Alpine root (pid 1 is the disk's `/init`) | when needed |
| `cargo xtask test` [`--arch x86_64\|aarch64`] [`--all-targets`] | **the gate**: host unit tests once, then the *same* sweep on every machine it names. **Both machines are the default** (`--all-targets` spells it out); `--arch` narrows the run to one, `--no-all-targets` is the old single-machine default on purpose. Each arm runs the same lanes, the same live dashboard (`tui::Panel`) and the same report — the payload's *channel* is the only difference (the first machine's boot archive is its root; the second stages onto a disk its lanes lay). Neither arm can silently run the other machine | no |
| `cargo xtask depgraph` | measure the module graph against the Phase-11 ratchet; fails when an edge appears or a count grows | no |
| `cargo xtask clippy` | measure `cargo clippy`'s diagnostics for **every** crate — both kernel targets, the host `--lib` half, the user suite, xtask and the loader — against the per-lint counts recorded in `xtask/src/clippy.rs`. Fails on an error-level diagnostic, a count that grew, or a lint the arm has never carried; a count that *fell* prints the line telling you to lower the constant | no |
| `cargo test -p mpos --lib --target x86_64-unknown-linux-gnu` | just the host unit tests | no |
| `cargo test -p mpos-xtask --target x86_64-unknown-linux-gnu` | xtask's own tests | no |
| `cargo xtask clean` | remove `build/` and `target/` | when needed |

```bash
cargo fmt --check                                    # BOTH workspaces - fuzz/ is its own, and
cargo fmt --manifest-path fuzz/Cargo.toml --all --check   # `cargo fmt --check` at the root never
                                                     # saw it (`docs/notes/` §1.5)
cargo xtask clippy                                   # every arm, ratcheted; the gate runs this
```

**Commits.** One commit per roadmap item, once `cargo xtask test` is green: the code, its pin
and the `docs/notes/` + `docs/ROADMAP.md` entry together. A round that ends with a dirty tree is
unfinished work, not a checkpoint. Subject is `type(scope): imperative summary` — `type` is one of
`feat`/`fix`/`docs`/`test`/`refactor`/`chore`, `scope` the owning module (`smp`, `sched`, `vfs`,
`console`, `net`, `fs`, `aarch64`, `uevent`, …), the summary imperative with no trailing period;
the body says what was measured and why the alternative was refused.

**A bug fix is also a design fix.** Pinning the reported case is necessary but not sufficient:
ask how this class of bug is prevented by construction. Prefer code design (a type, one
constructor, an invariant checked at acquisition/entry) first, then a lint or a gate that fails
the build/tests when the shape returns — do not rely on documentation or reviewer memory as the
defence. Documentation records the rule and the measurement; tests/lint/gates enforce it. Name
the cases that remain review-only and why.

**Two build traps.** (1) **`--target` is mandatory for host work**: `.cargo/config.toml` pins
`[build] target = "x86_64-unknown-none"`, so a bare `cargo test` builds for bare metal and cannot
run. (2) **The aarch64 target links in `--release`
only**: a debug build fails with `relocation R_AARCH64_ABS64 …` from the *sysroot's* `liballoc`, and
no gate notices — anything hand-verifying an aarch64 change must pass `--release`.

**The self-test protocol.** Stage 1 = host unit tests. Stage 2 = builds the *test* kernel
(`--features selftest`, copied out of the shared target dir by `utils::build_test_kernel` — a
production build carries neither the boot's check families nor the harness that runs them,
`docs/notes/` §15.19), packs both user suites into a throwaway initramfs with a generated `/init`,
and parses the serial log for the kernel's own `mpos-kunit: N passed, M failed` line plus
`=== RUN/PASS/FAIL t-name` / `=== SUMMARY pass=N fail=N` / `=== END`. **Both** halves are asserted:
the sweep must end with a summary **and** QEMU exit code 33 (`isa-debug-exit`), and the kernel's line
must be there and say zero failed — a suite that silently never ran leaves its cases out of the
count. A test that hangs, crashes or never prints `=== PASS` counts as failed.

Both machines read the protocol from the same `TEST_INIT` runner and the same verdict reader; what
differs is where the payload sits — the first machine's programs ride in that throwaway archive
(its boot keeps it as its root), the second machine's ride on the root partition of a medium the
sweep lays for itself (`disk::sweep_medium`, its own `build/<arch>-sweep.img`, so it cannot
overwrite the image `run` installed), because its boot switches root. The *selection* is one
question on both arms now: a program runs when it is in no group or in a group the run asked for,
`--groups`/`--all-groups` mean the same thing on either machine, and the only group neither may
ask for is a machine's own `gaps` — its list of what it cannot serve yet (§15.36).

**`tests.toml` picks which programs run.** All are built; grouped ones are left out of the default
sweep. `[default]` holds the groups both machines read — `external` (needs the host network or a
listener), `slow` (measurement/seconds), `diagnostic` (not a check at all) — and a machine's own
section *adds* to the baseline group of the same name rather than replacing it. `--groups <a,b>`
replaces the file's `default`; `--all-groups` runs every group a machine can see; an undefined group
name is an error. Nothing a test runs can leak into the image `cargo xtask run` boots (test
artefacts live under `build/`).

---

## 3. Technical architecture and constraints

### The `no_std` split

Arch-independent logic lives in the library and is host-tested; anything touching port I/O,
descriptor tables, virtio rings, firmware or a real clock is gated behind `#[cfg(target_os = "none")]`
(and `target_arch = "x86_64"` where the hardware is). Pure logic belongs host-side even when its
only caller is bare metal. The per-module rule (home: `src/lib.rs`'s header): **a module is
host-compiled when its logic touches no hardware, no port I/O, no virtio ring and no real clock —
and then its dependencies must be host-compiled too, transitively.** `cargo xtask test` opens with
a mechanical check for a `#[cfg(test)]` module behind a `target_os = "none"` parent
(`xtask/src/gates.rs`).

### Concurrency and runtime constraints

- **Per-core atomicity** (no interrupt on *this* core runs the middle of a sequence) is
  `crate::sync::irq::with` and nothing else — it masks this core and needs no cross-core word.
  A site that reaches user space must never assume "disabling interrupts is mutual exclusion".
- **Cross-core state is `spin::Locked` (or `spin::RefLock` in a field).** The lock carries an
  owner word and a mask, so a same-core retake nests and a second core spins; it may not outlive
  a switch (`src/sync/mod.rs` is the rule source). **Never `spin::Mutex`** — busy-waiting on a
  lock held by a task this core preempted is a deadlock (`spin::Once` only for one-time `gdt`/`idt`). `critical_section::Mutex<RefCell<T>>` is the old form and is gone from the tree (0 real uses): it binds only the compiler to mask and hands a second core the same `RefMut`.
- **Never sleep holding a lock.** The pattern is *lock, poll, try, unlock, park* — see
  `src/net/mod.rs` and `docs/ARCHITECTURE.md` §7. Lock **classes** are enforced at acquisition (`mpos_spin::enter_class`), not by review.
- **Interrupt context** does none of: sleep, allocate, walk an unbounded structure, or take a lock a
  preempted task may hold.
- The idle halt belongs to the scheduler's loop; a task that `hlt`s while staying runnable costs a
  whole tick on every wake (`docs/notes/` §10.2).
- **Errors and panics**: `panic = "abort"` ends the machine (the panic handler exits QEMU). The
  global allocator still panics on OOM (`docs/notes/` §8.0), so user-steered allocations must be
  bounded. Syscall handlers return Linux errno constants through `err` and never unwrap user input.

---

## 4. Known traps

Each row is one shape this tree has already paid for: **the symptom a reader will see**, the
rule that keeps it out, and where the measurement lives. The measurement itself - the probes,
the counterfactual reading, the load - is in the note the row points at, which is the authority;
this table is the index to it, and a rule the code can enforce is a gate in
`xtask/src/gates.rs` rather than a sentence here.

| Trap | What to do |
|---|---|
| A new test program silently never built | Add the `[[bin]]` block; `xtask` errors on "no binary" only for sources it finds |
| `cargo xtask test` goes red on `t-posix`'s "getpriority answers 20" and nowhere else | Fixed by restoring by group in `t-priority`, pinned by its "group is left at the nice it started with" claim — a lane that still reddens is a *new* bug, not the old flake - `docs/notes/` §6.31 §6.18 |
| A lane times out at 900 s with `t-ns-pid`'s last line being "while a fork into the namespace whose init has exited is ENOMEM" | Since the per-program budget landed (`tests.toml`'s `timeout`/`timeouts`), a program that hangs is killed at its own budget and named `=== FAIL <name> timeout=<n>s`… `docs/notes/` §6.22 |
| A wait's deadline is built from `hal::ticks` (the tick *counter*) but its park answers `since_boot_nanos` | The rule now enforced by shape — `block_until_deadline`'s tick multiply is deleted, every wait names its deadline against `since_boot_nanos` and converts at construction… `docs/notes/` §6.24 |
| A door asks one question wide and acts on another, then waits on a third | Rule: a refusal, the work that clears it and the condition the retry sleeps on must all name the same span - and if a wait's condition can be true the moment it is asked… `docs/notes/` §3.41 |
| A borrow of the ext4 cache (or any `RefCell`) spans a device call | A claim in flight is neither a hit nor a victim, and one transfer in flight per device is the mailbox's own rule (`begin_request`/`finish_request`). (`docs/notes/` §10.5 §17) |
| An aarch64 lane dies at the boot's EL0 check with `EXCEPTION: synchronous` (EC 0x25, `FAR` the page past `kernel_end`) — the lane hangs at the exception | Kill the lane's QEMU so the harness concludes, re-run, quote the green one - `docs/notes/` §13.32 |
| A `src/` file nothing declares looks real | Check for the declared one before writing a new file |
| A module has a host body and a machine body | Both move, or it does not build. Run the bare-metal target on every pass (V-11: the host suite was green while `x86_64-unknown-none` failed on a non-exhaustive `#[cfg]` arm) |
| A door accepts a request a later path cannot serve | The counterfactual is the reported crash itself: `t-mmap-refuse[10]: segfault … exit=139` - `docs/notes/` §5.6 |
| A receive stores its answer into caller memory it never checked | Rule: a door that reports *through* caller memory names every slot it will write and judges each one, and when a write cannot be refused it is the record that is lost, never the event and never the machine. |
| A flag or struct constant looks shared but the machines disagree | It is the machine's — `open(2)`'s `O_*` words and the overlap bit (§13.13's session-costing `ELOOP` bug), `struct stat`/`statx`, the signal frame. (`docs/notes/` §13.13) |
| `cargo xtask run` prints no `mpos-kunit` lines | A session's wire shows the machine's own boot log and nothing else |
| `cargo xtask test` stage 1 goes red in `rand` and nowhere else | the generator is a value behind the lock - `docs/notes/` §12.4 |
| `cargo xtask test` stage 1 goes red and the captured tail names no failing test | The test now derives both stamps from what the write produced; a test asserting a *relationship* between two clocks must never invent one of them - `docs/notes/` §3.26 |
| A stop is a record, not a sleep — and a park that only re-checks it is half a fix | Isolated fixtures never saw it; six concurrent TCG lanes did (`t-ptrace-attach`'s `(state "", collected true)`). (`docs/notes/` §6.88) |
| A record read off the task table is a read of a different subject, not a stale one | The tell for this class: a lookup keyed on an id that can be recycled must find its ownership in the record, never in the structure the id indexes —, `t-steal` - `docs/notes/` §6.90 |
| A pid number handed to a syscall is used as a task-table slot | Rule: a door that takes a pid resolves it - never indexes with it -, item 204 - `docs/notes/` §6.91 |
| A pid-taking handler binds `let (_pid,...)` | Rule: resolve the number first and refuse `ESRCH`, and when several arguments are bad, use Linux's own order rather than a convenient one (`t-affinity-rules`; item 205) - `docs/notes/` §6.92 |
| A guard is written from the source instead of measured | Rule: measure the guard, not the comment (`v.c`, ) - `docs/notes/` §6.92 |
| A handler that changes another task answers `0` while writing it | And read the fetched `errno` carefully: `EACCES` is 13 and `EPERM` is 1, and an early reading here called the former the latter and made the rule look like direction alone (`y.c`; item 206, `t-nice-authority`) - `docs/notes/` §6.93 |
| A table's infinity is a default, and a default is a promise | Rule: walk the whole table before writing either "we have this row" or "we do not", and treat a row still holding the array's starting value as a decision nobody made (`r.c`; item 207, `t-prlimit64`) - `docs/notes/` §6.94 |
| A resolution is a promise about the readings, and the two doors must agree | `Clock::resolution_nanos` answers the counter's quantum, the coarse pair reads whole ticks; pin `t-clock-getres` (`g.c`, `k.c`, `m.c`; item 210) - `docs/notes/` §6.97 |
| A clock's name is a promise about what it counts | Both ids read `current_cpu_ticks`/`current_thread_cpu_ticks` now, and the resolution for them is the tick those counters move in; pin `t-cpuclock` (`p.c`; item 212) - `docs/notes/` §6.99 |
| A field readable in the common case is answered from the kernel, not from the common case | And note the pin has to set the uncommon value: the relation `priority == 20 + nice` passes with the literals too, so the counterfactual claim is the one that names the stored nice (`t-priority`; item 214) - `docs/notes/` §6.101 |
| A field two files share is one number in two units, and the *other* field is the other question | Two things to carry: `statm`'s `shared`/`text`/`library`/`data`/`dirty` are a named gap now - they print `0`, because a plausible number there is worse than an honest zero when `ps_mem` folds them into a total … `docs/notes/` §6.103 |
| A set printed as `0` is a promise about a layout, not just a value | The layout is the wire `sigset_t`'s, so no conversion belongs between the task's word and the file. (`docs/notes/` §6.102) |
| A wait whose deadline equals the tick is never seen asleep at the tick | Rule: an interval counter must be charged where the interval ends, not only where its state happens to be sampled - and a test that reads "the column did not move" must first prove the state it is sampling was there - `docs/notes/` §6.100 |
| A field a monitor subtracts is a counter, and "the nearest number" is not one | The rule: a parsed field is a promise the kernel *counts* that thing, and the nearest number at hand (here the uptime) is worse than leaving the line out; pin `t-procstat` (, item 213) - `docs/notes/` §6.100 |
| A counter that answers zero is not a serving of the counter | The rule: a number a reader parses must be the number the question asks for, and two doors over one kernel array read the array, not two copies; pin `t-loadavg` (, item 211) - `docs/notes/` §6.98 |
| A field a reader parses is a promise, and "we do not count that" ages | Rule: re-read the code a comment describes before trusting the "we do not do that" it states, and cross-check a procfs field against the syscall that reports the same number (, item 209, `t-times`) - `docs/notes/` §6.96 |
| A `who` Linux serves answers `EINVAL`, beside a sibling that resolves it | Rule: when `_ => EINVAL` sits next to an arm that resolves the same argument, check whether Linux serves the discarded value… `docs/notes/` §6.95 |
| `t-hwbreakpoint`'s "the watched store stops the child" fails, and nothing else does | The rule this is the third instance of: a claim about an event waits for the event; a poll window may only prove that nothing was collected (.21, a) - `docs/notes/` §8.0 §6.78 |
| A test claim is built on a poll window and reddens under load | Now `!gone && state == "T"`, 8/8 green in one boot, both arms green ( a) - `docs/notes/` §6.78 |
| `cargo xtask test` goes red on `t-cgroupfs`'s `mkdir grp: Os { code: 17, kind: AlreadyExists }` (`=== FAIL t-cgroupfs exit=134`) and nowhere else | Linux keeps it too (the `cgroup2` root is only freed when its last mount is gone *and* it has no children), so the fix is the program's own: `t-ns-cgroup` now `remove_dir`s what it made and asserts the tree's state `docs/notes/` §3.27 §3.28 |
| Stage 2 goes red on aarch64 only at `t-sleep-subtick`'s "and that remainder adds up to the wait that was asked for" | A red here is a timing reading under TCG, not a timer defect; re-run and quote the summary line, and only believe a *reproducible* offset (which would mean `nanosleep`'s remainder is computed from the wrong instant) |
| Stage 2 goes red on `t-clock-gettime`'s "two reads never go backwards" | Re-run before believing it; the mechanism and measurement: - `docs/notes/` §13.27 |
| A recorded measurement is about the machine that made it | The tell is a claim that made a refusal permanent without saying which register, program or run — re-measure before building on it - `docs/notes/` §13.15 |
| A driver holds the transport *inside* its device struct | Two shapes work, and the error count does not tell them apart: open the device inside the driver module and hand the rest only a contract (`NetDevice`, `ConsolePort`, `InputDevice`)… `docs/notes/` §13.26 |
| A machine declares a capability and still has no device behind it | And opening a device, proving the transport and dropping it is a milestone, not a driver - `docs/notes/` §13.23 §13.24 |
| A boot check reads a counter two comparators can move | The verdict reads the hardware now - the `CNTV` handler disarms the one-shot before the EOI, so `CNTV_CTL_EL0.enable` clear means it fired - and retries a confounded arm from a period boundary… `docs/notes/` §13.33 |
| A check on an aarch64 device runs in front of the machine's own `init` | A check may assert only what the kernel itself produces from the configured devices — never a file or byte pattern the build packed, or an image merely missing one becomes a machine that cannot boot. (`docs/notes/` §13.14 §15.34) |
| A core newer than the gate boots the kernel to a silent stop at its virtual entry | `cortex-a57` has no VHE, which is why the gate never saw either fault: a feature the gate's part lacks needs a named boot — `MPOS_AARCH64_CPU=neoverse-n2` - `docs/notes/` §13.35 §15.43 |
| A console write from a context that cannot park writes through the wire another writer holds | Full gate `build/gate-irqctx2.log` exit 0 - `docs/notes/` §17 |
| A `schedule` prepare closure returns without queueing | The tell is a parent parked in `wait4` beside a `?` child; counterfactual: `a stop cleared between the check and the sleep left the task in no queue` - `docs/notes/` §17 |
| A keyboard or pty can grow a kernel `Vec` without a bound | A program-steered length needs a ceiling and a written answer for a full queue (.26) - `docs/notes/` §8.0 |
| A per-request limit is not a store limit | Rule: a request cap is not a store cap - count what the store keeps, not just what one call accepts (.27) - `docs/notes/` §8.0 |
| A mount namespace has a ceiling, and Linux already named it | Rule: when Linux has already named the ceiling, implement that interface rather than a private constant; the counterfactual removing the three checks reddens only `t-mount-max`'s third-mount claim (.28) - `docs/notes/` §8.0 |
| An fd table's growth is fallible, but a description is not | Counterfactuals redden exactly the `ENFILE` + live-count claims and the two hard-row claims (.29) - `docs/notes/` §8.0 |
| A per-list ceiling multiplies into an unbounded machine store | The counterfactual that removes the acquire check reddens exactly the `ENOSPC` and DEL-release claims (.30) - `docs/notes/` §8.0 |
| An event queue is a store, and a commit that fills it must ask first | The counterfactual raising the ceiling to 1024 reddens exactly the `ENOMEM` claim (.31) - `docs/notes/` §8.0 |
| A namespace whose identity is a bare number is a store nothing reclaims | Rule: when a namespace is a number rather than an object, its registry needs a creation ceiling - the counterfactual that makes the reserve answer true reddens exactly the `ENOMEM` and one-namespace claims (.32) - `docs/notes/` §8.0 |
| A byte budget is not a row budget | Pinned by a host registry test and `t-mqueue-max`, whose counterfactual reddens the `ENOSPC` and ceiling claims (.33) - `docs/notes/` §8.0 |
| A registry of `Arc`s outlives the descriptor it names | Rule: an entry that must outlive a descriptor's *move* must not outlive its *last owner* - hold a weak handle and prune, and pin the count the user can read (`t-drm-lease`, counterfactual `got 64, want 0`;.34) - `docs/notes/` §8.0 |
| A socket registry with no close hook leaks the session and its port id | Rule: a table `open` pushes needs the `free_entry` arm that removes the row, and a socket's `nl_pid` is a name that dies with the socket. (`docs/notes/` §8.0) |
| A queue that spends no payload bytes is still a store | Rule: a queue's ceiling must charge what it keeps, not what its payload spends. (`docs/notes/` §8.0) |
| A registry of weak rows still counts them until something sweeps | The fix is `sweep_dead` at the top of `add_watch`, before the borrow that reads the cap… `docs/notes/` §8.0 |
| An owner map for objects the kernel cannot see die retains every one it numbers | Rule: a global map that keeps an object alive must be told when that object dies - if the ownership boundary cannot see the drop, bound the creations instead, and never register a row no reader will consult - `docs/notes/` §8.0 |
| A field named `pid` written from `current_tgid.0` holds a task slot | Rule: when a field's name and its writer disagree, the writer is the type - liveness, reporting and storage must all ask the same identity (.40) - `docs/notes/` §8.0 |
| A close hook cleans the tables it names, not the one it forgot | Rule: the close hook must walk every table that records an `ofd`, and the pin is a loop longer than the table's width (.41) - `docs/notes/` §8.0 |
| An owner row keyed by a number cannot see the object that number names die | Rule: a table keyed by an identity it does not own needs a weak handle to the object (or a close hook), and the sweep is what makes "live" the table's size (.42) - `docs/notes/` §8.0 |
| A strong registry is not a pool, and a monotonic number is not an allocator | The map holds `Weak<Pty>` and prunes on every lookup/listing, while the six virtual consoles are anchored strongly in `vcs` because a getty respawn must find the terminal it left. (`docs/notes/` §8.0) |
| A per-core ready queue makes one task runnable once, not once per queue | `Scheduler.queued` is the global set `push_ready_on` checks; `pick_on`, `steal_matching`, `leave_ready` and `retire` clear it. (`docs/notes/` §17) |
| An application processor does not inherit a control-register bit the boot set | Any architectural state the boot sets per core is not inherited by an INIT'd AP - check it where the AP actually runs - `docs/notes/` §17 |
| A preemption source must also account for the task it interrupts | Any second clock source a core arms must say the same thing the PIT does - `docs/notes/` §17 |
| A timer source that charges must ask whether another clock already bills the core | Pinned by `t-nanosleep`'s one-core CPU<=wall claim, whose counterfactual reddens exactly it - `docs/notes/` §17 |
| A `static` with a zero initializer and no writer lands in `.rodata` | The fix is frames from the allocator, not a section attribute; `-zmax-page-size` will not save you ( row 1d) - `docs/notes/` §9.1 |
| An assembly block that switches section switches it for every later block | The three defences and the measurement: - `docs/notes/` §13.16 |
| An aarch64 exception entry that can switch tasks does not save `ELR_EL1`/`SPSR_EL1` | Both stubs must save their resume state on their own stack; forgetting reads as the kernel resuming into another context's `PC`. (`docs/notes/` §13.21 §13.22) |
| No cross-architecture build | What compiles where, the three measured boot choices (`acpi=off`, `force-legacy=false`, device RAM cost) and the port's current reach: / - `docs/notes/` §9.1 §13 |
| `fuzz/` won't build from the root | It is its own workspace; run `cargo fuzz` from inside `fuzz/` |
| A `net/*` host test never runs | `src/lib.rs` gates the whole `net` module on `target_os = "none"`; a host test inside it is unreachable |
| Two `cargo xtask test` runs in one tree report nonsense | Trust the log's own summary + `=== END`, re-run alone |
| A lane's sweep refuses every program after a while with `timeout: fork: Resource temporarily unavailable`, or dies with `all 64 task slots are in use` | A red in this shape is a real fault again, not a flake: read 's watchdog ladder before suspecting a leak - `docs/notes/` §6.81 §6.84 |
| The two sweeps do not build the same programs | A `[default]` group's reason is the same on both machines, so a name in one is a program both arms build — the narrower question is not wrong, only smaller (`xtask/src/sweep.rs`'s `select` records why) - `docs/notes/` §15.11 |
| Bytes and an `SCM_RIGHTS` handover are two queue updates | Pin: `t-prime`'s child import on a four-core lane across six runs, green in all six - `docs/notes/` §17 |
| An in-place `debugfs` edit to the image "goes away" on the next build | A probe written into the image is removed in the same session, and a reading taken on an image names the files it was taken with this is how f's "the 120 s does not reproduce" was wrong - the image was still running the c probe… `docs/notes/` §7.9 |
| The test machine ≠ the run machine | A device only one has is a shape no test sees — name a driver's "controller with nothing on it" behaviour on the machine that has one before calling it measured (§7.3's 28 s empty-controller boot) `docs/notes/` §7.3 |
| A device class needs a *host* backend, not just a QEMU device | vsock is the one virtio device QEMU does not emulate in userspace — `vhost-vsock-*` is a host kernel module, so a machine naming it without `/dev/vhost-vsock` refuses to start. (`docs/notes/` §13.28) |
| A driver compiles, is host-tested, and nothing calls it | The tell is a boot log line that never changes: grep for it and check whether any commit changed it - `docs/notes/` §13.29 |
| A wire client that has never run against a real server | A protocol client's own fixtures are not a measurement of the server it talks to: ask the real one, and fix toward the dialect it serves rather than a negotiation loop that hides which one you got - `docs/notes/` §13.29 |
| A booted measurement was taken with a kernel the loader does not carry | After building either shape by hand, `rm -rf target/<arch>-unknown-uefi/release/build/mpos-boot` (or `touch` the kernel) before rebuilding the loader, and believe the wire rather than the file ( v) - `docs/notes/` §6.77 §7.9 |
| A full task table takes the machine with it | It answers `Option` now and every caller answers the errno; `t-fork-limit` is the pin and the panic's counterfactual kills the machine before the first claim prints (, item 198). (`docs/notes/` §6.81 §6.84) |
| A fixed-size store with an eviction path silently drops what it holds | And the pin for it must not fork all its subjects at once: space them so each frees its slot, or a lane crowded by the leak above reddens the *precondition* instead - `docs/notes/` §6.82 |
| `cargo xtask test` reports "the kernel's host unit tests failed" with no failing test named | The module now takes `crate::sched::test_lock::take` per test — and run a suite more than once before calling its green stable - `docs/notes/` §6.87 |
| A sweep's lane count is discovered, and on a pinned container it is one | Six lanes on that same one core is the other end: the scheduler's own timing cases fail (`mpos-kunit 32 passed, 3 failed`, `sched.alternating` read `[0, 1, 0, 0, 0, 1, 0, 1, 1, 1]`), because six TCG guests share one core. (`docs/notes/` §12.4) |
| `/tmp` and `/var/tmp` are not writable here | Write logs under `build/` and run the gate as `mkdir -p build/tmp && TMPDIR=$PWD/build/tmp cargo xtask test` (b) - `docs/notes/` §6.77 |
| A build that needs root starts by downloading a toolchain (`tls handshake eof` from the dist server) | If a mirror really is down, retry, or point `RUSTUP_DIST_SERVER` at one of the servers measured reachable that day (`https://static.rust-lang.org`, `https://mirrors.tuna.tsinghua.edu.cn/rustup`, `https://mirrors.ustc.edu.cn/rust-static`) |
| A namespace's identity is a number its object mints, not a value computed from what it shows | Rule: if two identities of a kind can share every value they show, the identity must be an allocation - and a cache keyed by something a caller can vary without a bound is a store - `docs/notes/` §8.0 |
| A charge with no release door is a leak the promise hides | Rule: every charge needs a named refund path, and a doc sentence promising a reclaim is a pin to measure - `docs/notes/` §8.0 |
| A table keyed by a handle the kernel mints needs the owner's death as a removal door | Rule: a context or handle the kernel mints belongs to something the kernel can watch die - name that owner when the row is made, and give both the exit and the exec door the removal - `docs/notes/` §8.0 |
| A per-object limit is not a per-machine limit when the objects multiply, and a byte budget does not bound a count | Rule: when a limit is stored on an object, ask what multiplies that object; and when the store keeps records, charge the record, not just its payload - `docs/notes/` §8.0 |
| A namespace a descriptor can pin is a store, and its tables multiply | Rule: a namespace kind with per-namespace tables needs a ceiling on its live objects… `docs/notes/` §8.0 |
| A per-namespace record ceiling is a multiplier, and a copy is a second store | Linux has no machine-wide mount ceiling at all (its OOM killer is the backstop), so there was no number to copy. |
| A namespace reference released at reap is held by a corpse, and the ceilings with it | The fix: `release_exited` takes the three budgeted/referenced objects and parks them on the scheduler's deferred-drop queue now `Deferred::Files` |
| A batch fed a byte at a time is a wake per byte, and an SMP reader takes the prefix | Rule: a batch into a queue with sleepers is one critical section and one wake; per-element wakes let a concurrent consumer see a partial batch - `docs/notes/` §8.0 |
| A per-pid proc file is generated from the reader, or re-resolves its slot | Rule: a proc file that names another task must describe that task's object, pinned when the file is opened - and a body proportional to a user-steerable store is a fallible render, not a `String` - `docs/notes/` §6.90 §8.0 |
| A registry of weak rows is numbered monotonically, so a close leaves the row | Rule: a registry row is a resource even when the object it names is weak - reuse the row, and keep the user-visible identity separate from the index (.52) - `docs/notes/` §8.0 |
| An adjustment that names an object outlives the object, and a per-task table multiplies | The second half is the multiplier `SEMMNS` hides: the records are per task, so 65 536 slots times 64 live IPC namespaces times `MAX_TASKS` admitted ~1 B records with no machine ceiling. (`docs/notes/` §8.0) |
| An address chosen in three steps is chosen twice, and a page another core filled is not a refusal | Rule: a placement that reads shared state, checks it and writes it back must do all three in one atomic step on the group's copy - and a fault whose page another core already installed is served, never refused. (`docs/notes/` §8.0) |
| A per-socket ceiling is a per-machine store once the socket count is a file-table multiplier | The aarch64 arm read 217 datagram sockets where x86 read 2 008 - a missing refund in `free_entry`'s teardown eviction (`remove` instead of `drop_tcp`), hidden on x86 by tick timing; the disagreement between the arms is the tell. (`docs/notes/` §8.0) |
| A reservation is not a description, and an insert takes the range it finds | The reverse order is documented (`MAP_FIXED` replaces); only fixed-first/plain-later is the bug. |
| An address-space copy is ordered by the table lock the placement already holds, not by the placement lock | Rule: before adding a lock to a path, name the fact it protects and ask which existing lock already orders that fact - and do not add one that would have to be held across a park (.57) - `docs/notes/` §8.0 |
| A task marked `exited` and retired is not a task that has stopped | Rule: retirement is a queue fact, not a CPU fact - memory shared with a sibling may be freed only after that sibling is off every core, and the test machine's core count is part of the claim (.59) - `docs/notes/` §8.0 |
| A read's block is not its own between the ensure and the copy-out | The write door had always re-derived here (`Retry`); the read door now does too (`Option<FnOnce>`, look-up-and-copy under one borrow, a missing block is another ensure). (`docs/notes/` §3.124) |
| A permitted mapping is not a resident page | Named residual: the table → cache closure still exists (it needs the cache → table half to cycle) and the socket/`getdents`/ioctl user-buffer doors are not audited… `docs/notes/` §3.125 |
| A word the kernel writes at exit is named by a syscall, and its page is not resident until something faults it | Rule: a user pointer a syscall *names* for a later in-kernel write must be faulted in at the naming door, and an exit writer must never ask a frame-backed object under the borrow - - `docs/notes/` §6.181 §3.126 |
| A syscall door converts an answer the scheduler already converted | .58 - `docs/notes/` §8.0 |
| A doc comment claims a guard a path does not have | Rule: the guard a comment promises is a measured promise — when a path reads through a caller's pointer, validate it before the read, and re-read the comment above a door against what the door does (.60) - `docs/notes/` §8.0 |

## 5. Documentation map

- `docs/BUGS.md` — **the one place a bug is looked up.** Every known defect or missing
  capability gets a row there (`BUG-NNN`, what is broken, the evidence, the fix order,
  a `file:line` anchor) before its fix, and a fixed row moves to that file's `Fixed`
  section rather than being deleted. "What bugs are left?" is answered by reading it;
  never by grepping for `named gap`. Its rows are machine-checked
  (`xtask/src/gates.rs`'s `bug_registry`): unique IDs and anchors that still name the
  defect. The order in it is the continuous-repair plan.
- `docs/ROADMAP.md` — **a functional report**: what the kernel is, phase by phase, the
  status board, and what is next. It carries conclusions and `§N.M` pointers; the item
  log that used to sit inline is `docs/notes/archive/roadmap-history.md`.
- `docs/notes/` — the evidence: the ledger of gate runs, performance changes and lessons
  *with their measurements*, and the reasoning behind divergences the roadmap names.
- `docs/uapi/` — the userspace surface as an inventory (syscalls, ioctl families, layouts, flag
  vocabularies), each row carrying Linux's answer, this kernel's, the owning module and the pin.
- `docs/ARCHITECTURE.md` §9 — the debt audit, mirrored in `docs/notes/` Phase 11 with an ordered
  remediation plan.
- `docs/notes/probes/` — the C/Rust/shell measurement probe programs referenced by `docs/notes/`.
