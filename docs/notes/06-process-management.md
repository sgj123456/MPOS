# §6 Phase 6: Process Management Enhancements (Low-Medium Priority)

Part of the split `docs/notes/` evidence library — routing for every `§N.M` pointer is in
[index.md](index.md). Section numbers are unchanged from the original `NOTES.md`.

## Phase 6: Process Management Enhancements (Low-Medium Priority)

### 6.1 ptrace (Debugger Support) — **DONE**

`PTRACE_DETACH` used to return 0 and leave the tracee stopped. The cause was not the stop it was in but the one it had not reached: `PTRACE_ATTACH` injects a `SIGSTOP`, and while the tracee is still inside its current syscall that signal …

### 6.2 Process Resource Limits (Real) — **DONE**

`getrlimit`/`setrlimit`/`prlimit64` now operate on a real per-process table rather than returning constants: - A `[Rlimit; RLIM_NLIMITS]` table is stored on `Task`, seeded by `default_rlimits()` (8 MiB stack, 1024/1M `NOFILE`, 4096 …

_Anchors:_
- said 5 until §15.13, which is `RLIMIT_RSS`'s; copied on fork);
- - **`RLIMIT_SIGPENDING`** (11, landed 2026-10-17, `docs/uapi/` §5.1 item 35): the
- is the one corner `docs/uapi/` §5.2 names.

### 6.3 Namespace Support — **UTS BUILT; THE OTHER THREE DESIGNED**

Two calls (`unshare`, `setns`), eight kinds of namespace, and one of each kind until this pass. Most of this section is still the *decision record* rather than a to-do list, because the decisions are what §6.3 kept being deferred for …

_Anchors:_
- **The rule that decides the list is §4's rule 4** - refuse rather than
- | `CLONE_NEWCGROUP` | the cgroup tree a process sees | **served** (2026-10-25, §6.25): the tree exists now — organizational, controller-less, measured on a …
- The per-process *root* — the prerequisite this whole item was deferred on — is
- where the reusable-slot problem §7.1 already records for `VT_SETMODE`'s promise
- for the whole request, matching the honest-refusal rule (§3.2): the move is real on Linux and this
- (`vfs::ns::machine_net_id`) - so no edge is new and `ARCHITECTURE.md` §2's recorded weights stay
- and the witness stopped seeing the rename. That is the sixth time §6.3 records this drift, and it
- What remains of the rung is therefore the second half alone.

### 6.4 Additional Process Syscalls — **DONE**

All wired to real handlers in `posix.rs`/`proc.rs`: `getpgrp`, `setreuid`, `setregid`, `getresuid`, `getresgid`, `capget`, `capset`.

_Anchors:_
- What genuinely remains is narrower, and each item is named rather than implied:

### 6.5 Orphaned children are given to init, because a parent is a slot — **LANDED**

Linux's `forget_original_parent`: a process that exits hands every child that was still its own to init (or to the nearest subreaper), so no zombie ever keeps a parent that has ceased to exist. This kernel had that edge missing — `exit` …

_Anchors:_
- sides of the seam and that claim reads `1` on both machines (`docs/uapi/` §5.1

### 6.6 A namespace a descriptor can name — `setns` + `/proc/<pid>/ns/*` — **LANDED**

The half of MNT the step above left: `unshare` gives a caller a namespace of its own, `clone` gives one to a child, and neither lets a program *adopt* the namespace another process already made. That is what the descriptor is for - Linux's …

_Anchors:_
- question is the *name* rather than the path: `docs/uapi/` §5.1 item 45.) `path_of`'s render jail (`/proc/<pid>/cwd`

### R.6 (moved from ROADMAP's status board) — `/proc/<pid>/maps`: the three sources, and why two of them stay beside the VMA table

The file a crash reporter reads to find a program's base address: every mapping in Linux's six-field format — `start-end perms offset dev inode name`, addresses as lowercase hex, the offset zero-padded, `dev` as `%02x:%02x`, and the name …

_Anchors:_
- **And it is pinned now** (`t-maps`, 2026-10-23): a `MAP_PRIVATE` mapping of a three-page `memfd` — the shape whose pages come from the recorded range and not …
- **Two divergences, pinned as divergences:** an image's and a private file mapping's line reports `dev` `00:00` and inode `0`, because there is no object left …

### 6.7 A group's threads outlive their leader, so the slot that owns their address space outlives the exit code — **LANDED**

**The report.** A compositor aborted on a desktop boot. The shell beside it took its prompt back - its `wait` had a code to report - and a moment later the machine died:

_Anchors:_
- `rmdir(2)`'s pathname pointer (§7.4's EOPNOTSUPP note, fixed separately in
- * with it: the slot stays a zombie - its memory is already released, and what remains

### 6.8 A pidfd names a process, not a number — **LANDED** (2026-10-21)

**Why**: a pid is a slot index here, and `Table::alloc_slot` hands the first free slot to the next tenant the moment a reaped task lets go of it. Any handle that stores a bare number therefore names *whatever is there later*, which is …

_Anchors:_
- side reuses §2.6's `may_signal` and adds `send_signal_group_info`, the one group
- the three was served by §6.9** and **the third by §6.28**, below (the middle one
- is this section's own call's flag and landed with §6.10), and the older anonymous
- descriptors' type-less shape by §6.11. `st_blksize` stays this kernel's 512 where Linux's pidfd answers

### 6.9 A fetched descriptor is the same open file, not a copy of it — **LANDED** (2026-10-21)

`pidfd_open` names a process; `pidfd_getfd(2)` is the door that reaches through that name into the process's descriptor table and duplicates one entry. The object it duplicates is the **open file description**, the thing `dup` shares, not …

_Anchors:_
- **served by §6.28**, below; `clone3`'s `CLONE_PIDFD` was served by §6.10, below.
- The authority rule keeps §2.6's divergence: Linux's
- `fdinfo` (`Pid:`/`NSpid:`) remains unmeasured and un-promised. The older
- anonymous descriptors' `S_IFCHR` divergence landed as §6.11.

### 6.10 `clone3` is `clone` with a struct, and its `CLONE_PIDFD` names the child it just made — **LANDED** (2026-10-21)

`clone(2)` is a 32-bit flag word whose low byte is an exit signal, five positional arguments and no room to grow. `clone3(435)` replaces all of that with one versioned `struct clone_args`, and the door matters here for one flag …

_Anchors:_
- is not a cgroup. **Served since 2026-10-25** with the tree (§6.26) — the fd is
- and it was probed before it was deferred: its one advice with real work behind it
- behind it. **It was served by §6.28**, below, on that measurement read the other
- unflagged child were identical. The inheritance landed as §2.7 and the flag is
- `unshare(CLONE_NEWTIME)` is the door that serves the clocks, §6.3).

### 6.11 The anonymous descriptors are Linux's type-less shape — **LANDED** (2026-10-23)

The pidfd learned Linux's `anon_inode` shape in §6.8; the five older members of the family did not, and the difference was visible to any `/proc` reader. On Linux none of `eventfd`, `timerfd`, `signalfd`, `epoll`, `inotify` or `pidfd` has …

_Anchors:_
- **Named**: `st_blksize` remains this kernel's 512 where Linux answers 4096 (the

### 6.12 POSIX message queues — **LANDED** (2026-10-23, the IPC namespace's missing half)

`unshare(CLONE_NEWIPC)` was refused because there was nothing for it to isolate - "SysV IPC objects and POSIX message queues", and this kernel had neither (§6.3). The queue half is here now: `mq_open`, `mq_unlink`, `mq_timedsend` …

_Anchors:_
- which §8.0's allocator needs), but the accounting is per-uid and the sysctl that
- objects` remain), the `/dev/mqueue` view does not exist, and a blocked

### 6.13 System V shared memory — **LANDED** (2026-10-23, SysV's first family)

`CLONE_NEWIPC`'s reason has now been narrowed twice. It was "SysV IPC objects and POSIX message queues" (§6.3); §6.12 took the queues; this takes the first of the three System V families - `shmget`, `shmat`, `shmdt`, `shmctl`, plus the …

_Anchors:_
- allocator panics on failure (§8.0), and a smaller `SHMMAX` is a *configuration*

### 6.14 System V semaphores — **LANDED** (2026-10-23, SysV's second family)

`CLONE_NEWIPC`'s reason is down to one item. It was "SysV IPC objects and POSIX message queues" (§6.3); §6.12 took the queues, §6.13 the shared-memory family, and this takes the semaphores - `semget`, `semop`, `semtimedop`, `semctl`, the …

_Anchors:_
- adjustment, which is per-process state applied at death (ARCHITECTURE §3's V-3).
- * **a blocked `semop`** is counted by `GETNCNT`/`GETZCNT`, woken by another
- (`EINTR`, where a merely blocked signal does not end it) and **woken by
- configuration difference and the table's allocation is steerable, so §8.0's

### 6.15 System V message queues — **LANDED** (2026-10-23, SysV's third and last family)

The fourth door on the IPC namespace's contents: `msgget` (68/186), `msgsnd` (69/189), `msgrcv` (70/188) and `msgctl` (71/187) fell through the dispatch to `ENOSYS`. Measured on a current host first (Linux 7.2.11 …

_Anchors:_
- blocked send *and* a blocked receive);
- (§6.14's trap) one table of offsets serves both ports: the clocks at
- were all `IPC_NOWAIT`); lane 5 died mid-test at `t-sysv-msg`'s blocked
- same §8.0 allocation bound the other two families' tables carry; `MSGMAX`
- use — the message family's own "cursed fields", the same shape §6.14 recorded
- a guess dressed as a measurement, which is the shape §13.15 warns about;
- the same host limit §6.14 recorded, so no aarch64 figure is claimed.

### 6.16 `CLONE_NEWIPC` — **LANDED** (2026-10-23, the seventh rung, and the last thing the four IPC families waited on)

`unshare(CLONE_NEWIPC)` and `setns(fd, CLONE_NEWIPC)` were `EOPNOTSUPP` — the kind was refused with its reason narrowed to "the namespace object itself" as each of its four contents landed (§6.12–§6.15). This is the object: one number per …

_Anchors:_
- `CAP_SYS_ADMIN` over is `EPERM` — the same rule §6.3 recorded for MNT, which
- namespaces), which §8.0's panicking allocator turns into a dead machine. A
- and finds the objects, and a namespace nothing names is freed. What remains
- which is the drift §6.3 records over and over: `t-caps`'s unserved witness and

### 6.17 `PR_SET_VMA_ANON_NAME` — a mapping a profiler can name (LANDED 2026-10-23)

The last `prctl` option this kernel had state for: `PR_SET_VMA` with its one sub-operation names an anonymous mapping, so `/proc/<pid>/maps` prints `[anon:<name>]`. It is what Mesa and Chrome tag their arenas with, and the `name` field it …

_Anchors:_
- no VMA - §6.10's `MappedRange`), and the naming check looked only at the VMA

### 6.18 `PR_SET_CHILD_SUBREAPER` — an orphan comes to the marked ancestor, not to init (LANDED 2026-10-23)

The option was another `prctl` catch-all refusal, and what it buys is a shell's whole job: a grandchild whose own parent died is reparented to the nearest ancestor that asked for it instead of to init, so the shell can reap it and see its …

_Anchors:_
- **Closed 2026-10-28 by §6.31**: the pollution was `t-priority`'s

### 6.19 `PR_SET_NO_NEW_PRIVS` — the promise the seccomp door was missing a half of (LANDED 2026-10-23)

The option matters here for a reason that is not the obvious one. Its headline effect - `execve` of a setuid binary grants nothing - has nothing to read in this kernel, which does not honour setuid bits on exec at all. Its **second** …

### 6.20 `PR_GET_TID_ADDRESS` — and the process-shaped `clone` that never recorded it (LANDED 2026-10-23)

A small option with a real read: where `clone(CLONE_CHILD_CLEARTID)`'s word lives, which is the address a joiner sleeps on. The state existed - the thread path had recorded it since `CLONE_CHILD_CLEARTID` was served - and the option …

### 6.21 Three `prctl` options this kernel leaves refused — and the numbers that decide it (2026-10-23)

`prctl`'s catch-all answers `EINVAL` to every option the kernel does not model, and §4.2's rule is that an option is accepted only once real state backs it. Three were re-examined against that rule and **stay refused**, each for a measured …

_Anchors:_
- `MAP_HUGETLB` refusal is `ENOMEM` for the same reason, `docs/uapi/` §5.1): a
- stored flag whose only reader does not exist is precisely the §4.2 violation, so

### 6.22 The hang in `t-ns-pid`, made sayable (2026-10-23)

Two lanes died at 900 seconds this session with the same last line - `t-ns-pid`'s *"while a fork into the namespace whose init has exited is ENOMEM"* - while the same program passed on the runs between, and in one of the two cases another …

### 6.23 The aarch64 sweep's own hang, measured (2026-10-24) — OPEN

The first full aarch64 sweep this host has run since 2026-10-21 does not reach its end. Five runs — two on a working tree that touches no kernel source (§10.5's `t-diskbench` instrument), one on **`f908786` (HEAD) with the tree stashed** — …

_Anchors:_
- 2026-10-21's — the 2026-10-23 batch (the wait-deadline rework §10.7's commit,
- deadline, not at the next clock tick"** (§10.7's landing), on good `4c33638`
- `syscall::linux::fs::file::poll_wait`'s wait condition — §10.7's own code.
- problem; a blocked step means the vCPU thread itself is wedged. (3) **Capture

### 6.24 The freeze's mechanism, named and closed (2026-10-24, same day) — CLOSED

The trap table's row above is the short version; this is the mechanism, and it is not what the bisect's shape suggested. §10.7's wait-deadline landing did not break the aarch64 machine - it made a **second clock** load-bearing, and the …

_Anchors:_
- counter catches up in a burst when the mask lifts. §10.7's landing converted
- §6.23 read as "parked" were a loop turning at `since_boot_nanos`'s u128 divide
- batch whose aarch64 figure was never taken, §6.23's window):
- * `t-sysv-msg`'s blocked-send child died of its own `SIGUSR1`: the handler
- report nonsense (`AGENTS.md` §5's own row) - one run's output showed a

### 6.25 The cgroup tree, and `CLONE_NEWCGROUP` — the ladder's last rung (LANDED 2026-10-25)

The ladder §6.3 built rung by rung — UTS, MNT, PID, NET, TIME, USER, IPC — had one rung left, refused since the beginning with "there is no cgroup tree here to see". The tree is what landed first, and the namespace came with it in the same …

_Anchors:_
- `mkdir` is a user-steered allocation path (§10's rule 4).
- §6.3 has recorded once per rung, arriving all together for the last one. The
- remainder (`docs/uapi/` §1's unshare/setns row names it).

### 6.26 `CLONE_INTO_CGROUP` — the child is born in the group a descriptor names (LANDED 2026-10-25)

§6.10 left this flag refused with `EBADF` and a true sentence under it: *there is no cgroup tree here for a descriptor to name*, which is Linux's own answer for a descriptor that is not a cgroup. §6.25 built the tree, so that sentence …

_Anchors:_
- **What stays named.** The mount view of a cgroup namespace (§6.25's divergence)

### 6.27 The pid a door answers with is the caller's namespace's (LANDED 2026-10-25)

Item 106's own pin found this, and named it there rather than working around it silently. Inside a pid namespace, every door that hands a pid back answered the **scheduler's task slot**: `fork`/`vfork`, `clone` and `clone3`'s return value …

### 6.28 `process_madvise(2)` is `madvise` at a pidfd, and only four advices cross — **LANDED** (2026-10-27)

The pidfd family's last `ENOSYS`. §6.10 deferred it on a true measurement - its one advice with real work behind it (`MADV_DONTNEED`) is refused for another process on this host, and the advices it does accept are hints - but that …

_Anchors:_
- would differ, is named in §6.10/uapi §1.2 rather than guessed at.
- unmapped range answers `0` here where Linux answers `ENOMEM` (§5.2, `t-madvise`).
- kernel: there is no page cache to warm and no reclaim to steer, which §5.2

### 6.29 `futex_waitv(2)` — several words, one sleep, and the index that woke it (LANDED 2026-10-28)

**Why**: `FUTEX_WAIT` sleeps on one address. A runtime whose park condition is "whichever of these events happens first" cannot express that with a single-address wait, so it polls — and `futex_waitv` (449) is the call that exists for …

_Anchors:_
- (`EINVAL`): exactly `0x2` and `0x82` blocked. `probe_shared.c` also measured
- refusal is a named gap rather than a claim about Linux; `FUTEX_WAIT`'s older arm

### 6.30 The kernel keyring — `add_key(2)`, `request_key(2)`, `keyctl(2)` — **LANDED (2026-10-28)**

**Why**: the three calls were a blank `ENOSYS` — `t-enosys` walked `keyctl` and nothing else — and they are not optional for the programs this kernel exists to run: `keyutils`, PAM's session keyring, and the TLS/session stores several …

_Anchors:_
- shape without the helper would be the "nearly right" failure §3 ranks worst.
- moved the number out of §1.1 into the served table, and `item 113` records the

### 6.31 The `t-posix` "getpriority answers 20" flake is `t-priority`'s group set left in the runner — **diagnosed (2026-10-28)**

`t-posix`'s first priority claim - *"getpriority answers 20 (nice 0, kernel encoding)"* - reddened runs that touched no priority path: once on 2026-10-23 (recorded at §6.18's close), then repeatedly on aarch64 arms in the days after. It …

### 6.32 `io_uring(7)` — the ring is a mapping, and a completion carries the blocking call's answer (LANDED 2026-10-28)

**Why**: three numbers (`io_uring_setup` 425, `io_uring_enter` 426, `io_uring_register` 427) had no dispatch arm, so the honest answer was `ENOSYS` and a probing application fell back to its synchronous path. That fallback exists because …

_Anchors:_
- §8.0 memory bound: one ring is up to two frame ranges of four pages each.

### 6.33 `userfaultfd(2)` — the fault becomes a message, and the answer is the page — **LANDED (2026-10-28)**

**Why**: a live-migration or lazy-restore program maps memory it has no contents for yet and wants to be *told* about each page it touches, so it can supply the bytes itself. That is `userfaultfd`: a descriptor carrying a queue of 32-byte …

_Anchors:_
- allocator still panics on failure (`docs/notes/` §8.0). A page whose record
- Full record: `docs/uapi/` §5.1 item 116.

### 6.34 `futex_wake(2)`/`futex_wait(2)` — the futex2 pair — **DONE** (2026-10-28)

The futex family had three spellings before this: the operation-word `futex(2)` (`FUTEX_WAIT`/`FUTEX_WAKE`), its bitset pair, and the multi-word `futex_waitv(2)` (`§6.29`). The two remaining numbers are the syscall-numbered single-word …

_Anchors:_
- Full record: `docs/uapi/` §5.1 item 119.

### 6.35 `rseq(2)` — a restartable sequence, and the tick that must not break it — **LANDED (2026-10-28)**

`rseq(2)` (334 on x86_64, 293 on aarch64) is how a libc says "this thread has a block at this address; write the CPU it is running on into it, and never interrupt the sequence I arm through it". glibc registers one before `main` runs, and …

_Anchors:_
- deferred then killed rather than rewound to `abort_ip`; and an unregistration
- Full record: `docs/uapi/` §5.1 item 120.

### 6.35a `rseq_cs`'s alignment was a rule this kernel invented, and it hid behind a linker coincidence (LANDED 2026-11-27)

_Anchors:_
- **0** — rewound to abort
- **16** — rewound to abort

**Symptom.** The 2026-11-27 gate went red on x86_64 with two claims in `t-rseq`: `a tick inside an armed section ends it: the task dies of SIGSEGV, never resuming mid-span`, and `a tick inside an armed section reaps the whole process …

_Anchors:_
- `AREA_ALIGN`, and that is Linux's, measured in §6.35 - but the descriptor the
- 0 — rewound to abort
- 16 — rewound to abort
- (The `SIGSEGV` at offset 0 is not the bug: it is the named divergence §6.35
- The neighbouring case is §6.104's: a field readable in the common case is

### 6.36 `futex_requeue(2)` — move sleepers from one word to another — **LANDED (2026-10-28)**

`futex_requeue` is the futex family's last unserved number (456 on both machines), and its shape is the whole of `FUTEX_WAITV`'s descriptor pair plus two counts: `futex_requeue(waiters /*two struct futex_waitv*/, flags, nr_wake …

_Anchors:_
- Full record: `docs/uapi/` §5.1 item 121.

### 6.37 A fatal signal ends the whole thread group — **LANDED (2026-10-29)**

The display work found this one by hanging inside `timeout(1)`: `timeout -s KILL 15 kmscube` sent its `SIGKILL` and then waited, and the wait never finished. The kernel's own park dump said which half was stuck — the killed process's …

_Anchors:_
- (§6.77b, and §6.77c for the same rule at the arch's own fault handlers). Having
- the asymmetry the single-fixture pin could not see (§6.77b).
- Full record: `docs/uapi/` §5.1 item 123.

### 6.68 One range, two descriptions: `/proc/<pid>/maps` printed a span twice — **FIXED (2026-11-02)**

`t-maps` was extended to a private mapping of a real file and a pre-existing claim went red: the maps file had **two lines for one address span**, an unnamed inode-`0` `rw-s` line above the named one, and `line_at` (first match) read the …

_Anchors:_
- §15.18) — but it was written as if the caller could only ever hand it a hole or abutting run, while
- Full record: `docs/uapi/` §5.1 item 182.

### 6.69 A regular file's descriptor kept no path, so its mapping had no name — **FIXED (2026-11-02)**

The private-file claims of §6.68 left one column unchecked. `t-maps` grew "and its line names the file, as Linux's does" and it went red on a guest while the same claim passed on Linux: the mapping of `/t-maps-dup.bin` was listed with the …

_Anchors:_
- Full record: `docs/uapi/` §5.1 item 183.

### 6.70 An unlinked descriptor's name lacks " (deleted)" — **a named divergence (2026-11-02)**

Linux appends ` (deleted)` to a name once the path it was opened by is gone, and it does so on both doors (`del.c`, Linux 7.2.11):

_Anchors:_
- Full record: `docs/uapi/` §5.1 item 184.

### 6.71 A mapping that outlives its name says so — **FIXED, pinned host-side (2026-11-02)**

§6.70 named the divergence: Linux appends ` (deleted)` to a descriptor's path and to a mapping's name column once every name that reached the file is gone, and this kernel could not, because `nlink()`'s `0` means "no names" *or* "this …

_Anchors:_
- the descriptor as `anon:[12939]`, which is the pre-§6.69 behaviour the label work replaced.

#### 6.71a The orphan list is not what is missing — the next open of the same name is

The plan this section ended with was an ext4 orphan list (Linux's answer: keep an unlinked-but-open inode's table entry and its blocks until the last reference goes). Two measurements say that plan addresses the wrong thing, and both were …

### 6.72 A handle names an incarnation, not a number — **FIXED (2026-11-02)**

§6.71a left the defect named and this section closes it: `Ext4Ino` was `(fs, ino)`, so once `unlink` put the number back into the bitmap, the next `create` of the same name inherited every handle still open on the old file. …

_Anchors:_
- bytes (measured, §6.71a: 256 KiB intact through 64 fillers that force block reuse), and it can only

## §6.73 A userland fault's report names the program, as Linux's does — MEASUREMENT + FIX

The machine already printed a fault. It printed the wrong identity: `user #PF at 0x10 code=PageFaultErrorCode(USER_MODE) rip=0x7e276355cc53`, `PFDIAG page=0x0 NOT MAPPED task=10`, and `user #GP/#SS/#NP at rip 0x7e27ca342986 cs 0x23`. …

### What Linux files (7.2.11, ``, `dmesg -C` before each run)

Six fault shapes, one line each, quoted from the boot's own dmesg:

### What this kernel printed, and what it prints now

The `in …` clause comes from `sched::mapping_span_at(ip)` (`src/sched/runtime/child_mm.rs`), which answers from the eager ranges the interpreter recorded (the image and every library it mapped) and then from the VMA's own name — and …

### The defect found on the way: a ring line with no newline

`src/kernel_services.rs` filed each of these lines with `self.log_line(format_args!("{line}"))` and no `\n`. The kernel log is a **byte stream** — `log_bytes` appends and `dmesg_snapshot` returns the whole buffer — so the next writer's …

### The pin (`user/tests/src/bin/misc/t-fault-report.rs`)

Raw `syslog(2)` (this kernel's `dmesg` ring, read with `kind = READ_ALL`), a forked child that sets `PR_SET_NAME` to `tfaultchild` so the searched name is one the test invented, then: the child dies of SIGSEGV; the ring names …

### Counterfactual

`fault_identity()` replaced by `(format!("task{}", self.current()), 0)` — the old slot-shaped identity — reddens exactly four claims: `the kernel log names the program that faulted, and its thread`, `and files the fault in Linux's shape …

### Gates

x86_64 `verdict pass=253 fail=0`; aarch64 `verdict pass=252 fail=0`, `mpos-kunit 35 passed`.

## §6.74 An `exec` from a worker thread ends the group - MEASUREMENT + FIX

`execve(2)` from a worker ends every other thread of the process on Linux, and the group keeps the number its **leader** was born with. This kernel ended nothing: it emptied the old image's frame list out from under the threads still …

### The measured crash (`s.img`, kernel `89e1fa7`)

Probe `s.c` (`musl-gcc -O1 -static -pthread`): the leader forks once, the child starts a sibling that fills a private page and reports over the inherited fd 1, and a worker that `execve`s `/bin/sh`. The child's output:

_Anchors:_
- and the machine's own serial, now that §6.73 names the program:

### Linux's identity rule (7.2.11 / 7.2.14, ``)

- `id.c`: main tid 72987, a **worker** execs → `sh` reports `own pid=72987`, `Tgid 72987`, `Pid 72987`. The numbers are the leader's. - `tid.c`, three runs: main tid 73156 / worker 73157 execs → `Tgid: 73156`, `Pid: 73156`, `Threads: 1`. …

### The fix

1. `src/sched/runtime/child_exit.rs`'s `exec_replace` now runs `end_group_siblings(t, id, tgid)` **before** touching the address space, then hands the old space and the old frames back only `if old_mm.leave()` - the last thread out. A …

### The pin: `user/tests/src/bin/sched/t-exec-threads.rs`

A phase-2 re-exec of `/proc/self/exe` (the environment is inherited and `MPOS_ET_PHASE=2` is added, because a first draft that handed over only that one word also dropped `MPOS_TEST_DIR` and the host reference run could not find its own …

### Counterfactual

With `end_group_siblings` removed from the exec path and the frames handed back unconditionally (`if !true || old_mm.leave()`), `cargo xtask test --arch x86_64` answers `FAIL: and the group has one thread afterwards` - and **only** that …

### Gates

- x86_64: `verdict pass=254 fail=0` (`gate-execthr-x3.log`), kunit 35. - aarch64: `verdict pass=253 fail=0` (`gate-execthr-a1.log`), kunit 35. - `cargo fmt --all -- --check` clean, `cargo xtask depgraph` within the ratchet, `cargo test -p …

### Also fixed in passing

`src/syscall/linux/proc.rs`'s `clone` doc comment still claimed `CLONE_THREAD` was refused with `ENOSYS` and that these address spaces are "owned by one task". Threads have been served for several rounds (`spawn_thread` shares the parent's …

## §6.75 A `fork` hands a private file mapping over private - MEASUREMENT + FIX

`MAP_PRIVATE` means the child's stores are the child's. This kernel broke that rule for exactly one kind of mapping: a private mapping of a **file**, the kind item 177 made frame-backed. A child inherited it writable and unhardened, so …

### The defect

`src/sched/runtime/child_exit.rs`'s fork loop collects the ranges that cross the fork as **shared objects** (the pages a second process watches together, mapped writable with no COW bit):

### The measurement (`pf.c`, `musl-gcc -static`)

Creates a four-page file, maps it `PROT_READ|PROT_WRITE, MAP_PRIVATE`, fills it with `'A'`, forks, the child overwrites every page with `'C'` and exits, the parent re-reads.

### The fix

```rust .filter(|vma| matches!(vma.kind, VmaKind::Frames { shared: true, .. })) ```

### The pin (`user/tests/src/bin/mm/t-mmap-file-lazy.rs`, 21 claims)

Three claims added at the end of the file, on a writable private mapping of the same file: it succeeds, the child overwrites every page and exits, and `a child's writes to a private file mapping do not reach the parent` checks the first …

### A claim corrected while writing it

The same file's older "past the end of the file" claim asserted a page **wholly** past EOF reads zero. Measured on Linux 7.2.11 (`tail.c`): a read of a page wholly beyond EOF kills the reader with `SIGBUS` (`Bus error`), while a byte …

## §6.76 A handled signal ends a parked wait with `EINTR` - MEASUREMENT + PIN

weston was recorded parked after `caught signal 15` (`park 1 block_until_on`, §7.4g), and the first question about any such stall is whether the signal path can end a park at all. It can, and the shape is a claim now.

### Linux 7.2.11 (`e.c/p.c`, `musl-gcc -static`)

A child parks, the parent sends `SIGTERM` 300 ms later, and the child prints its call's answer:

### This machine (``, one boot)

The same `epoll_wait` probe on the guest prints the identical line, `rc=0`. The same boot also ran weston and `kill -TERM`ed it 20 s in: weston was **gone** (`alive after TERM: no`, `state=Z`), so what §7.4g recorded as a shutdown stall …

### The pin (`user/tests/src/bin/signal/t-signal-park.rs`, 7 claims)

`epoll_wait` and `read` each in a forked child that parks, with the parent sending `SIGTERM` 300 ms in; the child reports `(rc, errno, handler_ran)` back through a pipe. A call that never returns is the failure mode, so the parent waits …

### Counterfactual

Swallowing the interrupt inside the epoll door (`WaitEnd::Interrupted => {}` in `file.rs`'s `epoll_wait`, so the call answers its ready set - none - instead of `EINTR`) reddens exactly the two claims that describe it, and nothing else:

### Gates

x86_64 `verdict pass=255 fail=0`, `mpos-kunit 35 passed`; aarch64 `verdict pass=254 fail=0`, `mpos-kunit 35 passed` (a first aarch64 run died on the documented `EXCEPTION: synchronous` boot check, `EC 0x25`, and was re-run green). Host …

### §6.75a the boot after the fix: no fault lines at all

The baseline this item was opened on was five `udevd[..]` fault lines per boot (three `#PF` at NULL plus the two `#GP`s at musl's `a_crash()`). A boot of the kernel carrying §6.74 and §6.75, with the network and `seatd` started and the …

### §6.77 a fatal signal ends only the thread that took it, not the group

The compositor's stalls (§7.4h) left a worker thread parked on a futex after the main thread was gone. A minimal probe (`p.c`, host build with glibc, guest with `musl-gcc -static -pthread`) makes the same shape without any display code …

### §6.77a the signal reaches the leader, and the leader never takes it

An instrument on the delivery door (`send_signal_info`, printing `sig`, target tid, target's recorded park site, and whether the wake was held) and on `take_fatal_signal` (printing every fatal it takes), run in a boot of the same probe:

_Anchors:_
- instrument is therefore narrower: print, inside `block_until_nanos`'s loop, the pending-but-not-blocked
- mpos-dbg: nanos tid=17 pending=0x0 blocked=0x0
- mpos-dbg: nanos tid=18 pending=0x0 blocked=0x0
- mpos-dbg: nanos tid=19 pending=0x0 blocked=0x0

### §6.77b there were two doors, and only one of them ended the group - **FIXED (2026-11-04)**

The next instrument gates on the task id, as §6.77a's own closing line asked. It printed, for the second child - the one that kills itself:

_Anchors:_
- same day by carrying the door across that seam - `hal::kernel::die_of_fatal_signal` (§6.77c).

### §6.77c the same two doors, one layer down: the machine's own fault handler - **FIXED (2026-11-04)**

§6.77b closed every *signal* door. It left one family open, and the audit that found the fix's shape named it: the arch's fault handlers end a task without going through `sched::exit` at all. There were seven of them, and every one …

_Anchors:_
- *and* loader rebuilt - see §6.77b's trap), the pin reports
- same claim whose 20x10 ms poll was tightened for budget in §15.93. Both re-ran green without a change

### §6.77d `KILL_PROCESS` and `KILL_THREAD` are not the same word, and this machine had one answer - **FIXED (2026-11-04)**

The audit that produced §6.77b and §6.77c left one naming on its risk list: the seccomp gate's `_ => crate::sched::exit(-(SIGSYS as isize))` arm served **both** `SECCOMP_RET_KILL_PROCESS` and `SECCOMP_RET_KILL_THREAD`. Its own comment …

_Anchors:_
- arm, and routes the process one through §6.77b's door:
- measured killing the process with `SIGSYS` (§8.2). The two "ended by the exit door, not by queueing a
- §6.77b's trap):
- **Not fixed here, and named**: the *strict* mode's `SIGKILL` (§8.2's first arm) is a different
- promise and stays `exit`; and the three arch fault sites of §6.77c are untouched by this section.

### §6.77e a number names a process or a thread, and this machine had one answer for both - **FIXED (2026-11-04)**

Found while pinning §6.77d: the new `t-seccomp` claims reached `ok: KILL_PROCESS reaps a process whose other thread is parked in a futex` and then the boot hung with a stall dump whose three lines say everything -

_Anchors:_
- **Counterfactual, measured.** With the four doors reverted (loader rebuilt too - §6.77b's trap), the

### §6.77f the last `-11`: `rseq`'s kill decided the task's fate, not its group's - **FIXED (2026-11-04)**

§6.77c closed the arch's own fault handlers and, in its last line, named two sites it had not touched: `out_of_memory` (which already walks the group) and `rseq`'s `Tick::Kill`, whose exit code `-11` claimed a `SIGSEGV` death while ending …

_Anchors:_
- instructions, never a millisecond - §6.35). Either way the task must die of `SIGSEGV`, and **a fault
- claim instead of hanging the lane (the lesson §6.77e paid for), and kills and reaps on the survivor's
- **Counterfactual, measured** (the site back to `exit(-11)`, kernel *and* loader rebuilt - §6.77b's
- EL0 `EXCEPTION: synchronous` flake recorded in `AGENTS.md` §5 (`build/gate-rseq.log` had x86_64 green

### §6.78a a `ptrace` claim read a clock where it should have read a state - **FIXED (2026-11-04)**

`t-ptrace-attach`'s "a detach leaves a stop the user asked for alone" went red in gate runs on 2026-11-04, twice on the aarch64 arm and once on the x86_64 arm, each time alone on its lane and each time re-running green. It was carried as a …

### 6.79 A detach handed back a tracee the user had stopped (2026-11-04, closed by §6.88)

`t-ptrace-attach`'s "a detach leaves a stop the user asked for alone" reddened twice in one afternoon on the **second** machine's six-lane sweep, printing `(state "", collected true)` - `waitpid(WNOHANG)` collected the child inside the 200 …

_Anchors:_
- Two candidate mechanisms were named by reading, and **§6.88 found which**: `trace::park` published the
- pin had to be whether the task *ran* (§6.88's fixture). The 20 × 10 ms `waitpid` window was the second
- half: §6.78a replaced it with the `T` state assertion.

### 6.80 A one-lane sweep ran out of the 64 task slots (2026-11-04, closed by §6.81 and §6.84)

The first full sweep attempted on a single lane (`MPOS_TEST_LANES=1 cargo xtask test --arch aarch64`, the shape a serial debugging run wants) died in the kernel, immediately after `=== RUN t-stdspawn` / `ok: /bin/true ran and exited 0`:

_Anchors:_
- own task limit - **§6.81** made it an `Option` with every spawn door answering the errno. The table also
- timeout`'s own **watchdog**, one per program, sleeping out the whole budget - **§6.84** measured that

## §6.81 A machine with no room for another task answers `EAGAIN`, not a panic (LANDED 2026-11-04)

§6.80 left a panic and two candidates. The panic's half needed no further measurement to act on, so it landed first. Linux's own answer, measured on this host before the fix (`p.c`, `gcc -O1 -o p p.c`: every child parks on a pipe read, the …

_Anchors:_
- §6.80's own question — which `busybox` loop the lane leaves one of per program — is §6.84's answer: the

## §6.82 A death was dropped when the store of deaths was full (LANDED 2026-11-04)

The `EAGAIN` fix's pin is what walked into this one. `t-fork-limit` made 57 children, closed their pipe, and then hung: two claims printed, then nothing, with the parent parked in `wait4` (`parks=11`) while every child read `released=true …

_Anchors:_
- where §6.80's leak already holds most of the table it read `FAIL: enough children died at once to fill

## §6.84 The task table was smaller than the machine's own runner (LANDED 2026-11-04)

§6.80 left one question open - *which* `busybox` was in a one-second loop, and why the lane keeps one per program - and the answer is: none of the kernel's business. It is `busybox timeout`'s own **watchdog**.

_Anchors:_
- A lane is ~50 programs and `MAX_TASKS` was 64. That is the whole of §6.80's ladder: the lane fills the
- - which is §6.81's honest `EAGAIN` reaching a caller that can name it, instead of §6.80's panic. The

## §6.85 The seccomp stop's `SETREGS` answered `ESRCH` once — the same park, a cheaper witness

**An observation with a mechanism, not a diagnosis (2026-11-04).** One aarch64 arm run, on the first `t-seccomp` after the task table widened, reddened on two claims in a row:

_Anchors:_
- **That is §6.79's mechanism seen from the tracer's side.** A stop is recorded at the task's own
- without the fix and the fix becomes pinnable — which is exactly what §6.79's re-park loop could not do.
- blocked signal, `PTRACE_SETREGS`, assert `Ok(0)`, then `PTRACE_CONT` and read the tracee's exit status.
- blocked signal between the stop and the `SETREGS`.
- `getppid` here), the blocked `SIGUSR1`, and the `PR_SET_NO_NEW_PRIVS` promise this one has to make before
- removed all of them: judging `getpid` instead of `getppid` still answered `ENOSYS`, dropping the blocked
- as the cgroup tree outliving its mounts (§3.28): a claim that leaves process-wide state behind, measured by
- tree outliving its mounts (§3.28): a claim that leaves process-wide state behind, measured by a later

## §6.86 A stop is ended by a resume, not by any wake — witness found, fix not shipped (2026-11-04)

`trace::park` slept **once** (`policy::sleep(id, priority, u64::MAX)`) and returned on the first wake of any kind, so a stopped task came back the moment its own armed timer expired, a signal was queued to it, or its group got a `SIGCONT`. …

_Anchors:_
- park's publish-and-sleep, and the lost-wake window is ruled out by construction. What remains is the
- child that is waiting to be resumed - a stopped task waiting on a stopped task, exactly the shape §6.86
- parent polls and never gets a record (not correct, and §6.86's `CE-REPORTED` line says the stop's
- That is §6.89's defect, and its fix is not in the wait path at all.

### 6.87 The futex tests shared one map and raced each other — LANDED (2026-11-06)

`cargo xtask test` has spent several sessions reporting **"the kernel's host unit tests failed"** with no failing test name in the captured tail: stage 1 runs in a thread beside the first arm's sweep, and `run_captured` keeps only the last …

_Anchors:_
- carries a header saying why. This is not new policy: `AGENTS.md` §3 already says *a test that touches a module

## §6.88 A stop is a record, not a sleep: `trace::park` returned on the first wake of any kind (LANDED 2026-11-06)

§6.79 named the shape - a stop published by `trace::park`, and any wake ending it - and §6.86 recorded seven attempts to pin it, every one of which either stayed green or hung `t-waitid`. This section is the one that landed, and the reason …

_Anchors:_
- and without the fix, because nothing in that fixture produces a wake that is not a resume. This is §6.78a's
- mpos` rebuild alone measures the old one, §6.77b):

## §6.89 A pid number is a promise on Linux; here it is the task slot (2026-11-06)

Found while re-measuring §6.86's "last door". That suspicion turned out to be false (see the correction in §6.86), and chasing the same probe one step further produced a **real, reproducible divergence** that the roadmap had only ever …

_Anchors:_
- so slot reuse there is exactly what `docs/notes/` §7.1 records as an open problem, unmoved by this crate").
- blocking second wait is `ECHILD` too, which is what refutes §6.86's last-door reading: there was never a
- measurement are §6.90 - the record now carries its owner, and every reader asks the record instead of the
- bug fix, and it is why this section names the gap instead of stubbing it (AGENTS.md §3 rule 5):
- every run and the sweep must stay a statement about the kernel (AGENTS.md §5's group rule - a known

## §6.90 A death belongs to the parent that had it — `Retired::parent` (LANDED 2026-11-06)

Found while booting §6.89's instrument for its machine reading. The instrument asked the natural follow-up question of a stale number - what does `waitpid` answer - and got the stranger's exit status back.

_Anchors:_
- The `waitpid` line is the new fact. §6.89 had recorded the `wait` path as the safe half, and it was - for the
- **What it does not fix.** §6.89's four doors stay open: they are about a **live** tenant taking a number, and

## §6.91 A number handed to a syscall is read in the caller's namespace (LANDED 2026-11-06)

Found while costing Item 202 (§6.89), and it is not that defect. §6.89 is about a number that no longer names *any* task - a recycled slot. This is about a number that is completely valid **in the namespace it was written in**, handed to a …

_Anchors:_
- Two of those are the worst answer this repo has a name for (`AGENTS.md` §3 rule 2): **success for a thing not
- §6.77b):

## §6.92 An affinity mask is a request about a number, so the number comes first (LANDED 2026-11-06)

`sched_getaffinity`/`sched_setaffinity` were the last two pid-taking calls whose handler never looked at the pid. Both bound the argument as `let (_pid, len, mask) = (args[0], args[1], args[2]);` and went straight to the mask, so a number …

_Anchors:_
- means (§6.91), and `-1` is a number like any other here - Linux measured `ESRCH`, not "the caller" as `wait4`

## §6.93 `setpriority` asks whose task, and says so with two different errnos (LANDED 2026-11-06)

`handle_setpriority` had no authority check in any of its three arms. A program running as one user could lower the nice of *another* user's task and the call answered `0` - and wrote it, so a later `getpriority` on that task read the …

## §6.94 `RLIMIT_NICE` and `RLIMIT_RTPRIO` are zero on Linux; infinity is a promise (LANDED 2026-11-07)

The row was found by following §6.93 to the sentence it had inherited: `nice_may_raise`'s doc comment said "this kernel does not carry `RLIMIT_NICE`". A `getrlimit` walk over all sixteen rows shows that only half true - the row exists, and …

_Anchors:_
- is told it may raise its priority freely, and that is a promise this kernel does not keep - §3's rule 2, the
- **What is not here, and why it is a named gap by shape.** The row's *reading* half - calling `can_nice` inside

**The reading half landed (2026-12-14).** `nice_may_raise` now asks the target task's `RLIMIT_NICE` through the host-tested `crate::abi::nice_raise_allowed(has_cap, current_nice, requested, rlim_cur)` - Linux's `can_nice` plus `set_one_prio`'s raise/lower gate: lowering a task's priority (a larger or equal nice) needs nothing, and a raise (a smaller nice) is admitted by `CAP_SYS_NICE` or when the rlimit-style value `20 - requested_nice` is at or below the row's soft limit. The ceiling is read by the new slot-direct `sched::nice_ceiling_of(TaskId)` (the existing `rlimits_of` carries a `pid == 0 -> current` shortcut that does not fit a resolved slot; `nice_of`/`set_nice` already index by slot). The startup default `0/0` admits no raise for an unprivileged caller, so `t-nice-authority`'s existing "raise back to 0 is `EACCES`" claim is unchanged and stays the no-exemption case. The exemption is observable only for a limit root sets and a dropped child inherits: a dedicated probe in `t-nice-authority` raises `RLIMIT_NICE` to 25/25 while still root (`setrlimit` is admitted for the initial-userns root payload; the child then `setuid(nobody)`, which preserves the row and drops the capability), lowers to nice 19, and asserts 19 -> -5 is served (`20-(-5)=25 <= 25`), -5 -> -10 is `EACCES` (`30 > 25`), and lowering back to a positive nice is served; the parent and the original probe keep `0/0` in a separate fork. Host pin `nice_raise_reads_the_rlimit_ceiling` (`src/syscall/linux/abi.rs`), doctest on the leaf. Gate `build/gate-rlimit-nice.log`: `cargo xtask test --arch x86_64` exit 0, host 1767/0, x86_64 `PASS 389 programs, 6 lanes, kunit 492/0`.

## §6.95 `RUSAGE_THREAD` is the thread's CPU, and this kernel refused it as a bad argument (LANDED 2026-11-07)

`getrusage(2)`'s `who` has three values: `RUSAGE_SELF` (0), `RUSAGE_THREAD` (1) and `RUSAGE_CHILDREN` (-1). This kernel served two of them and answered `EINVAL` for the third - a *valid* constant refused the way a bad argument is, which is …

_Anchors:_
- "the call succeeds" claim and hands back a body that is the wrong process's (`docs/notes/` §3's rule 4,
- `_ => EINVAL` arm here is the same disagreement §6.91 found in `prlimit64`'s cross-process half).

## §6.96 `/proc/<pid>/stat`'s CPU fields were zero while the kernel counted them (LANDED 2026-11-07)

The `stat` file's fields 14-17 are `utime`, `stime`, `cutime`, `cstime`, and this kernel printed `0` in all four. The comment beside them said so on purpose - "fields this kernel does not account - page faults, CPU time, wchan - are zero …

_Anchors:_
- answer - and `cpu_own: (utime, stime)` from the per-thread atomics §6.95 added. `stat_line` takes
- busy, which is the silent-success shape §3 rule 2 forbids in a syscall and forbids just as much in a

## §6.97 `clock_getres` told every caller the tick, while the clock stepped in nanoseconds (LANDED 2026-11-07)

A clock's advertised resolution is not decoration: `epoll` loops, `timerfd` arming, a compositor's frame pacing and a program's own back-off all read it to decide how coarse their arithmetic has to be. Two things were wrong with this …

_Anchors:_
- for a malformed argument. One argument, two doors, two verdicts: the same shape §6.95 recorded for

**`clock_nanosleep`'s raw door keeps the negative errno convention (re-measured 2026-12-12).** The pin's `refused(r999, EINVAL)` was briefly read as if the door owed the C API's positive error, and the handler was changed to return `+22`: the raw pin then read 22, but Rust std's `thread::sleep` - which calls the libc's `clock_nanosleep`, whose contract *is* the positive error - **aborted the guest** with `left: -4, right: 4` on an interrupted sleep, and `t-nanosleep`/`t-sleep-subtick` failed beside it. The libc negates the kernel's value to produce the man page's positive error, so the kernel's own answer must stay negative. Measured raw on the host (the cns-probe): `syscall(SYS_clock_nanosleep, 999, …)` answers -1 with errno 22, while the same clock through the **C function** answers 22 - the two layers, one number apart in sign. The handler keeps the family's `-errno` convention and the pin keeps `refused`. The probe's class table is served where Linux refuses: the raw/coarse pair (`4..=6`) answers `-EOPNOTSUPP`, and the `REALTIME/MONOTONIC/BOOTTIME/TAI` group sleeps. The alarm pair (`8, 9`) is `CAP_WAKE_ALARM`'s on this door too, measured with `probe_alarm_nanosleep.c` (2026-12-12): as uid 1000 both ids answer `EPERM` for every form, but a null pointer is `EFAULT` and a malformed `tv_nsec` is `EINVAL` **before** the capability is asked, and as root they are served by their base clock (`8` wall, `9` boottime). `alarm_nanosleep_gate` now sits exactly there; `9`'s absolute form rides the boottime counter and `8`'s the wall clock's own sleep (the paragraph below), so both are served. `TIMER_ABSTIME` is served on `CLOCK_MONOTONIC`/`CLOCK_BOOTTIME`: the deadline is an instant on the counter the wait is measured against, and a past one returns at once (measured on the host: 0). The `REALTIME`/`TAI` absolute forms are served through the wall-clock sleep that follows a settled clock (the paragraph below): the wait keeps the instant and recomputes it when the clock is set. The CPU-time clocks' divergence was recorded here as "Linux blocks on `2, 3`" and that was too broad: the **thread** clock is `EINVAL` on Linux itself and the **process** clock is the one that blocks - served now, the paragraph below (`probe_cpu_nanosleep.c`, 2026-12-12). `timer_settime`'s `TIMER_ABSTIME` moved one step further on the same day and kept going: the monotonic pair serves it exactly, the wall clock serves it through the epoch and a settled clock re-derives it (the paragraph below), and only the CPU clocks answer `EINVAL` from the arm door (`TimerArm::ClockNotAbsolute`), because their instant is on a counter the deadline is not measured in - Linux serves them on that counter, so this refusal stays a named gap rather than a claim of equivalence.

**`timer_settime`'s wall-clock absolute arm follows a settled clock (2026-12-12).** Linux accepts an absolute `CLOCK_REALTIME` arm and re-arms it when the clock is set, while a **relative** realtime arm is explicitly the monotonic clock on both kernels: `common_hrtimer_arm` selects `clock_monotonic` for it with the comment "Relative CLOCK_REALTIME timers are not affected by clock modifications" (read from the source rather than inferred). This kernel's shape is the same split: only an absolute wall arm stores the **anchor** its tick deadline is a reading under (`PosixTimer::wall_anchor`, the boot-epoch **nanosecond** the arm converted the named instant through - `ticks_of_wall_ns`, rounded up, an instant before the anchor saturating to zero so a past deadline is due at once), and the anchor rather than the instant is what keeps a periodic timer's grid: the deadline advances in whole intervals, so it maps to the same wall point under the anchor it was armed with. `set_wall_clock` - the one door both `settimeofday` and `clock_settime` go through - calls `sched::retime_wall_timers()` and `vfs::timerfd::clock_was_set()` (the timerfd sibling: wall-absolute deadlines re-derived the same way, `CANCEL_ON_SET` arms canceled). The walk re-derives **armed** timers only: `deadline.is_some()` is the armed flag, and a one-shot that has fired has no deadline, so the walk skips it rather than resurrecting it. A forward set can therefore make an armed absolute wall timer due within a tick, a backward one pushes it out by the same span; the guest's pin arms five seconds out, moves the clock an hour forward and reads remaining `0`, then arms ten seconds out, steps the clock five seconds back and reads fifteen, restoring the clock after each (a set's sub-second part lands in the nanosecond anchor, so a restore reads back within a tick; `t-clock-gettime` pins both set doors with a half and a quarter second, measured on the host first with `probe_subsecond_set.c` as 0 ms past the named instant). Pinned by `t-timer-create`'s wall half and `t-timer-order`'s past-realtime claim; the clock-moving claims are the guest's, because a host run as an ordinary user is refused the clock. The timerfd's half is pinned too (`timerfd`'s `clock_was_set`, measured with the `probe_timerfd_clock_was_set.c` probe: a +1 h set left a five-second one-shot reading **one** expiration, a -2 s set pushed a four-second absolute arm to six, a +3 s set coalesced a one-second periodic arm's **three** expirations and left the next on the grid - `t-timerfd` read `count 3, next 984 ms` on x86_64 and `988 ms` on aarch64 - a `CANCEL_ON_SET` arm answered `ECANCELED` on the first read and `EAGAIN` on the second, and a relative arm's remaining time did not move). The **periodic** case is closed by the anchor model: after a period has fired the deadline is the next grid point, and a set re-derives **that** point rather than the arm's first instant - measured on the host (`probe_posix_periodic_clock_set.c`: a +3.3 s set moved a 1 s periodic arm's remaining from 799 ms to 499 ms of the kept grid, and a -0.6 s set grew it by exactly 600 ms, three runs agreeing), and pinned in the guest (a 1 s periodic arm, one period fired, then a -1 s clock step read 804 ms -> 1804 ms on x86_64 and 808 ms -> 1808 ms on aarch64; a re-derivation from the arm's first instant would have read ~804 ms again). Measured in the guest on both arms (named run, 2026-12-12): the five-second arm read zero remaining after the clock moved an hour forward, the ten-second arm read inside its `14 000..=16 500` ms window after the clock stepped five seconds back (the ten seconds plus the five the set took away), and the clock read back within a tick of where it was restored; `t-timer-create` and `t-timer-order` PASS on x86_64 and aarch64 (kunit 300/0 and 288/0 in that named run), and the full six-lane gate is green: host 1711/0, x86_64 370 programs (kunit 450/0), aarch64 369 programs (kunit 432/0).

**A wall-clock `clock_nanosleep` follows a settled clock (2026-12-12).** Linux's absolute realtime sleep is a realtime hrtimer: a forward set past the named instant wakes the sleeper and the call returns 0, a backward set pushes it out by the span the clock took away. This kernel had refused the form as a named gap ("a sleep that would have to follow the adjustment"); it is served now by a park that keeps the **instant** rather than a converted deadline. `Task::wall_sleep` holds the nanosecond instant, `sleep_until_wall`'s loop recomputes `instant - anchor` on every pass, and `set_wall_clock` calls `sched::wake_wall_sleepers()` (gated on `WALL_SLEEPERS`) so a set makes every such sleeper recompute: a forward set beyond the instant ends the loop at once, a backward one re-parks with the longer span. The same instant is what the realtime alarm clock's absolute form rides, so `CLOCK_REALTIME_ALARM`'s absolute sleep is served too. The claims are the guest's, because a host run as an ordinary user cannot set the clock. Measured on the host first (`probe_wall_nanosleep.c`): a five-second absolute sleep ended at 50 ms when the clock jumped an hour forward, a one-second sleep returned at 2050 ms after a one-second backward set (POSIX's rule - the adjusted clock decides - and the +3 s cases read 4100 ms and 2100 ms), so the loop follows a set in both directions. Measured in the guest on both arms (`t-nanosleep`, named run): a past realtime absolute returned in 274 µs (x86_64) / 890 µs (aarch64), a +20 ms one slept 20.49/20.76 ms, a five-second sleep ended 53.2/54.4 ms into it when a helper thread set the clock an hour forward, and a one-second sleep returned at 1.9995 s after the clock stepped a second back.

**The wall anchor is nanoseconds (2026-12-12).** `settimeofday` carries microseconds and `clock_settime` nanoseconds, and the boot anchor kept only whole seconds: a set with a fractional part read back up to a second low (the pins said so in words - "the sub-second part is dropped by this kernel's whole-second anchor"). `WallClock` gained `boot_epoch_nanos`/`set_boot_epoch_nanos` (the machine stores nanoseconds; `boot_epoch` is that divided by 10^9, so every second-granularity reader is unchanged), and every wall **instant** uses the nanosecond reading: `clock_gettime`'s REALTIME/TAI total, `gettimeofday`, `vfs::now_seconds`, the RTC device, input timestamps, `wall_instant_ticks`'s anchor parameter, and the POSIX/timerfd/sleep anchors. Measured on the host first (`probe_subsecond_set.c`: the half-second `settimeofday` and the quarter-second `clock_settime` both read **0 ms** past the instant), then in the guest (`t-clock-gettime`'s guest-only claims read `0 ms` on both arms). The aarch64 boot check that moves the anchor to an implausible epoch used `1 << 40` seconds (year 36812); nanoseconds saturate past 2554, so it moves to `1 << 33` now - still a year no RTC reads.

**`clock_nanosleep` on the process CPU clock (2026-12-12).** The class table's CPU entry was refused for both ids, with the reason "Linux blocks until its own CPU time accrues" - measured properly, that is one id and two forms (`probe_cpu_nanosleep.c`): `CLOCK_THREAD_CPUTIME_ID` answers **`EINVAL`** for every form (zero request, absolute, and a clock named through `pthread_getcpuclockid` all included - sleeping on the sleeping thread's own CPU is not a sleep Linux offers), while `CLOCK_PROCESS_CPUTIME_ID` really blocks: a relative 20 ms request returned 0 after 20.7 ms of wall with a sibling thread burning the group's CPU, an absolute instant already past returned 0 at once, a future one waited 20.7 ms, and a `SIGALRM` a second into a 5 s relative request answered `EINTR` with `rem` `4.0068 s` - the **CPU** time still owed, not the wall time. An interrupted **absolute** CPU wait leaves `rem` untouched (a `7.777777777 s` sentinel came back unchanged), the same contract the monotonic absolute form has. The kernel now parks the calling task on a CPU target instead of a wall deadline: `Task::cpu_sleep_target` (the group's `utime + stime` at which the wait ends), `CPU_SLEEPERS` as the scan's gate, `Table::check_cpu_sleeps` waking a crossed target where the scheduler already looks at the clock each turn (the tick handler may not allocate the ready queue's growth), and `sleep_until_process_cpu` handing the condition the table so its re-check cannot nest a critical section. `sleep_for_cpu_timespec` converts the request with `timespec_ticks` (valid, rounded up - the CPU clock's own readings are whole ticks) and writes the CPU remainder for a **relative** interruption only. The thread clock stays `EINVAL`, which is now Linux's number rather than this kernel's refusal. Pinned by `t-nanosleep`: the guest read a 20 ms CPU span as 17.1 ms wall / 20 ms CPU (x86_64) and 21.6 ms / 20 ms (aarch64), the interrupted relative wait as `5000 ms left against 5000 ms of group CPU owed` at ~298/300 ms of wall, the absolute `rem` sentinel unchanged, and the alarm child (uid 65534) as `EPERM/1, EFAULT/14, EINVAL/22` in the order Linux answers.

**The alarm clocks' guard is modelled (2026-12-12).** `timerfd_create` and `timer_create` accepted the alarm pair (`8, 9`) for any caller - the timerfd's comment said so outright, because "this kernel's one user is root". Measured on the host as an unprivileged caller (the cns-probe's `tfd.c`): both doors answer `EPERM`, and a bad flags word answers `EINVAL` first; a root caller holds `CAP_WAKE_ALARM` and is served, the timer behaving as its base clock (there is no suspend for an alarm to reach through). `CAP_WAKE_ALARM` (35) is a `cred` constant now and the timer doors take the same guard; `clock_nanosleep` joined them the same day (`probe_alarm_nanosleep.c`: `EPERM` without the bit, after the request's own `EFAULT`/`EINVAL`; served with it). The pins drop a forked child to nobody and require `EPERM` on both ids, while the guest's root builds one. The timer_create door's own comment had said `EPERM` while its match answered `EOPNOTSUPP` for the pair - the code now agrees with the measurement.

## §6.98 `/proc/loadavg` printed zeros, and `sysinfo.loads` printed zeros beside it (LANDED 2026-11-07)

**What Linux answers.** A load average is not the runnable count; it is a decayed integral of it, in fixed point, resampled once every five seconds. `p.c` (musl static, 16 CPUs, Linux 7.2.14) read both doors on an idle host, then with four …

_Anchors:_
- `loadavg` as served "as the neutral renderings", so this was not a named gap but a shape that looks
- finished while doing less (AGENTS.md §3 rule 5) - and unlike most divergences here, a caller cannot
- sleepers this kernel parks as blocked-transfers, now carrying a flag) and the running task. Three

## §6.99 `CLOCK_PROCESS_CPUTIME_ID` was machine uptime wearing a CPU clock's name (LANDED 2026-11-07)

**What Linux answers.** The two cputime clocks are not clocks that run with the machine: they report CPU time, so they stand still while the task sleeps and cover only what the machine charged to it. `p.c` (musl static pthread, Linux …

_Anchors:_
- a resolution is a promise about the readings (`§6.97`), and `1 ns` beside a counter that steps in 4 ms

## §6.100 `/proc/stat` printed the uptime as CPU time, and three of its lines did not exist (LANDED 2026-11-07)

**What Linux answers.** `/proc/stat` is the first file a monitor reads, and every field in it is a *counter*: two readings subtracted are a rate, one reading is "since boot". Measured on the host (`s.c`, musl static pthread, Linux 7.2.14):

_Anchors:_
- had never taken an interrupt - the one kind of lie `AGENTS.md` §3 forbids. Both are recorded in
- the scheduler places a task by its `home_core`, so pinning is a named gap

**The `nice` column, served (2026-12-12).** §6.100 left the `cpu` line's unaccounted columns as zeros, and `src/sched/cpustat.rs`'s header explains why each was honest. One of them was not missing a dimension: `nice` is Linux's **user** time of the tasks whose nice is above zero (`account_user_time` splits a user tick on `task_nice(tsk) > 0`), and this kernel already stores every task's nice. `cpustat::charge` now takes the running task's nice from the tick's own table borrow and charges a user-mode tick to `NICE_TICKS` when it is positive; the aggregate `Counters`, `core_ticks` and `/proc/stat`'s field 2 of both `cpu` and `cpuN` carry it. The `t-procstat` pin forks a nice-10 child that burns 400 ms in user mode and waits for it: both machines move the new column and not `user` - x86_64 `(nice 98, user 6)`, aarch64 `(nice 100, user 2)` - while the nice-0 burn still moves `user` in the case above. The other five columns (irq/softirq/steal/guest/guest_nice) stay named, for the reasons the module header gives.

**The `iowait` column, served (2026-12-12).** The next zero was a dimension the kernel *does* have: an idle tick on a core that owns an **uninterruptible** waiter is Linux's iowait (`account_idle_time` charges `CPUTIME_IOWAIT` when `nr_iowait` is set), and the block drivers already park there - `virtio-blk`'s `block_until_uninterruptible_until`. `cpustat::charge` takes the flag from the tick: `!running`, and `Scheduler::uninterruptible_matching` finds a sleeper whose `home_core` is this core; the predicate reads the task table the tick already holds, so the policy stays free of task fields. The aggregate `Counters`, `core_ticks` and `/proc/stat`'s field 5 of `cpu` and `cpuN` carry it. Pin: `t-blk-sleep` stops its spinner (so the core can idle), then walks `min(16 MiB, device)` twice in the block layer's per-call transfer cap (measured: 1 MiB per `pread`) against the same device, comparing `/proc/stat` before and after. Measured: x86_64 `iowait 14 -> 17` over 476.7 ms (the aggregate `idle` moved `651 -> 735` for the other cores, which is why the iowait delta is the reading); aarch64 `iowait 0 -> 16` over 286.5 ms with `idle 840 -> 841`. Before the split the column was a literal zero. **The claim reads the waiter's core, not the aggregate (2026-12-12).** A six-lane aarch64 sweep reddened it once with the aggregate `idle` moving `5095 -> 5220` and `iowait` `56 -> 56`: the aggregate line cannot say whether a tick landed in the park at all, because a lane's other cores charge their own idle ticks to it. `t-blk-sleep` now reads the waiter's `cpu<N>` line (`/proc/self/stat`'s field 39 names the core) before and after the transfer, and asserts the core's iowait movement only when that core's **idle-or-iowait** columns moved at all - a tick whose scheduler current was `SCHED_ID` while the test was parked, which is exactly the tick the column is about. When a loaded host leaves the lane's vCPU unscheduled for the whole transfer, no such tick is delivered (the guest wall clock advances, the tick counter does not), and the test prints `BLKSLEEP iowait not measured` rather than a zero that reads like a defect. After the change the claim read `cpu0: 3 -> 19` ticks over 20 park ticks on x86_64 and `cpu0: 4 -> 14` over 108 on aarch64, and both arms' six-lane sweeps are green. The five columns left (irq/softirq/steal/guest/guest_nice) stay zeros for the reasons above.

**The tick that *ends* a park is iowait too (2026-12-13).** The block driver parks with a poll
deadline of one tick (`WAIT_NS`), so a transfer slower than 4 ms - every 1 MiB read on an emulated
aarch64 disk - ends its park on the deadline rather than on the completion interrupt. The tick
that expires it runs the scheduler's `advance`, which moves the task to the ready queue; when
`charge_cpu` then looks, `uninterruptible_matching` finds no sleeper and charges plain `idle`.
On this host that was not a rare race: sampling every eighth idle tick during a 32 MiB read showed
the probe `deadline=None current=None ready=true` at every sample, and the long-read claim read
`iowait 4 -> 4` over 88 idle ticks three times in a row (once `5 -> 5` over 119). Linux samples
`nr_iowait` at the tick too, but its block wait does not wake every tick, so the same code does
not lose the reading there; the poll deadline is this kernel's.

`cpustat::IOWAIT_WOKE` records the interval instead of the instant: a per-core flag set where an
uninterruptible sleeper is made ready - `runtime::wake` (a device interrupt) and the scheduler
turn's `Scheduler::advance_with` (a deadline) - and taken by the next tick on that core, which
charges `iowait` even though the sleeper is already queued. A real task entering the core clears
the flag (`Table::enter`); the scheduler's own slot leaves it for the tick. The seam is a callback
because the policy does not know a task's `home_core`, the same reason
`uninterruptible_matching` is one. Host pins:
`sched::policy::tests::advance_reports_the_uninterruptible_wakes_it_ends` and
`sched::cpustat::tests::an_uninterruptible_wake_is_charged_to_one_tick`. The guest pin is
`t-blk-sleep`'s existing long-read claim, now green 5 of 5 targeted aarch64 runs with the column
moving `585 -> 679`, `621 -> 722`, `630 -> 728`, `614 -> 698` and `659 -> 784`; the counterfactual
that drops the flag from the predicate reddens it (`iowait 5 -> 5` over 76 idle ticks,
`build/t-blk-sleep-iowake-counter-1.log`), though the old flake can also pass - which is why the
fix is pinned by the five-run movement, not by one red.

**The `intr` line's total, served (2026-12-12).** The line was absent because this kernel kept no per-vector count, and a zero would have been the lie §6.100 refused. The machine does know the number Linux's `intr` total is the sum of: every hardware-**IRQ** entry counts once - the PIT tick, the local-APIC timer, the posted-work IPI, the serial line, the virtio block/net messages and the PS/2 pair on x86_64; the one GIC INTID dispatch on aarch64 - while exceptions and spurious deliveries are not interrupts in that sense and are not counted. `hal::interrupts_taken` reads the total through the `Cpu` capability, and `/proc/stat` prints `intr <total>` before `ctxt`. The **per-source tail** stays a named gap: this machine keeps one total, not a vector table. Pin `t-procstat`'s `the_interrupt_line_counts`: a 100 ms window moves the total on both arms (the periodic tick alone is an interrupt every 4 ms) - measured `2715 -> 2760` on x86_64 and `6979 -> 7145` on aarch64.

## §6.101 `/proc/<pid>/stat`'s nice pair were two literals (LANDED 2026-11-07)

`/proc/<pid>/stat` fields 18 and 19 — `priority` and `nice` — were the string literals `"20"` and `"0"`, so a process that had called `setpriority` was still described by a `ps` as nice 0 at priority 20. It is one number reported twice …

## §6.102 `/proc/<pid>/stat`'s four signal words were zeros (LANDED 2026-11-07)

Fields 31-34 of `/proc/<pid>/stat` are `signal`, `blocked`, `sigignore` and `sigcatch`: what is pending **on this task**, what it has blocked, and the two disposition sets of its **process**. This kernel printed `0` for all four. That is …

_Anchors:_
- All four were already in the table: `Task::signals` and `Task::blocked` are the pending and blocked
- baseline sigpnd=0 blocked=0 ignore=16781312 catch=0
- after blocking SIGUSR1 (10) sigpnd=0 blocked=512 ignore=16781312 catch=0
- after SIG_IGN SIGUSR2 (12) sigpnd=0 blocked=512 ignore=16783360 catch=0
- after a SIGTERM (15) handler sigpnd=0 blocked=512 ignore=16783360 catch=16384
- after raising a blocked SIGWINCH sigpnd=134217728 blocked=134218240 ignore=16799744 catch=0
- after unblocking (default ignore) sigpnd=0 blocked=134217728 ignore=16799744 catch=0
- **The fix.** `TaskSnapshot` carries `pending`, `blocked`, `ignored`, `caught`

## §6.103 `vsize` and `statm`'s total counted only the pages that were *present* (LANDED 2026-11-07)

Two files answer the two memory questions a monitor asks separately, and this kernel answered both with the same number. `/proc/<pid>/statm`'s seven fields are total, resident, shared, text, library, data and dirty, in pages …

_Anchors:_
- - **`statm`'s other five fields print `0` and are a named gap**, not a shape. `shared`, `text`,

## §6.104 `stat`'s `starttime` was the literal zero, so every process started at boot (LANDED 2026-11-07)

`/proc/<pid>/stat`'s field 22 is the instant a task came into being, in `USER_HZ` ticks since boot, and this kernel printed `0` there under a comment that said there was no per-task record of when a process began. The comment was true when …

## §6.105 `getrusage`'s two switch counters were zeros, beside a CPU pair it counted

**LANDED 2026-11-07.** `struct rusage` has been 144 bytes since the beginning: two `timeval`s of CPU, twelve counters of page faults, block I/O, IPC and signals, and then the pair only a scheduler can answer — `ru_nvcsw` (the times the …

### What Linux does (measured)

`switch.c` (musl static, `-pthread`, Linux 7.2.14, one CPU):

_Anchors:_
- has the totals, exactly as its CPU pair does (§6.95), and `RUSAGE_CHILDREN` is the third set — the

### What this kernel answered

`write_rusage` (`src/syscall/linux/proc.rs`) built the wire record with the two `timeval`s and nothing else, so bytes 128..144 stayed zero on **every** door: `getrusage`'s three `who` values, `wait4`'s and `waitid`'s `rusage`. A program …

### The fix

* `Task` gained `nvcsw`/`nivcsw` atomics (the **thread**'s pair) beside `cpu_user`/`cpu_system`; `Mm` gained `nvcsw`/`nivcsw`/`cnvcsw`/`cnivcsw` (the **group**'s own and children's columns). * The classification is made in …

### The pin

`user/tests/src/bin/sched/t-rusage-switch.rs`, seven claims, all movements:

### One old claim had to move with it

`t-wait4` asserted that **all fourteen** counters were zero after a `wait4` - an honest statement while `write_rusage` filled two `timeval`s and nothing else, and a false one the moment the last two became real. The gate answered it on …

### Named gap

The twelve counters between the `timeval`s and the switch pair — `ru_maxrss`, `ru_minflt`, `ru_majflt`, `ru_nswap`, `ru_inblock`, `ru_oublock`, `ru_msgsnd`, `ru_msgrcv`, `ru_nsignals` — stay zero. The CPU pair and the switches are things …

## §6.106 `/proc/<pid>/status` printed zeros for the masks and the switches

**LANDED 2026-11-07.** `/proc/<pid>/status` is the long form of the process table — what `top`, `ps`, a shell's job control and a debugger read. Six of its lines were literals in the kernel while the facts behind them were already in the …

### What Linux prints (measured)

`t.c` (musl static, Linux 7.2.14):

_Anchors:_
- blocked USR1+INT+ILL: SigBlk: 000000000000020a
- raised USR1 (blocked): SigPnd: 0000000000000200
- group's number. So the status lines are the thread's pair (§6.105's `Task::nvcsw`/`nivcsw`), not the

### The fix

`status_of` renders all six lines from the same `TaskSnapshot` that `stat`'s fields read (§6.102, §6.105), through one helper:

_Anchors:_
- * `SigPnd`/`SigBlk` — this thread's pending and blocked sets.
- fact that makes the group word answerable is §6.78b's delivery rule: a process-directed signal

### The pin

`user/tests/src/bin/proc/t-status-masks.rs`, eleven claims, movements and two-door agreements:

_Anchors:_
- ok: and stat's blocked word says the same (Some(512))
- ok: a raised blocked signal shows in SigPnd (0000000000000200)
- FAIL: and stat's blocked word says the same (Some(512))
- FAIL: a raised blocked signal shows in SigPnd (0000000000000000)
- **The rule.** A second door onto the same fact is not free: §6.102 made `stat`'s words real and this

## §6.107 `/proc/<pid>/status`'s identity lines were constants

**LANDED 2026-11-07.** §6.106 made the masks and the switch lines real; ten lines below them were still literals, and every one of the facts behind them was held by the kernel: the process's umask, the task's tracer, `no_new_privs`, the …

### What Linux prints (measured, `p.c`)

``` baseline Umask: 0022 TracerPid: 0 NoNewPrivs: 0 Seccomp: 0 Seccomp_filters: 0 after umask(077) + PR_SET_NO_NEW_PRIVS Umask: 0077 NoNewPrivs: 1 after seccomp(SET_MODE_FILTER, one filter) Seccomp: 2 Seccomp_filters: 1 tracee's status …

### The fix

`TaskSnapshot` gained `umask`, `no_new_privs`, `seccomp_mode`, `seccomp_filters` and the four credential masks; `status_of` renders them through two helpers:

### The pin

`user/tests/src/bin/proc/t-status-identity.rs`, ten claims — movements, a two-door agreement against `capget(2)`/`PR_CAPBSET_READ`, and a **dropped-identity** child so a constant cannot pass:

_Anchors:_
- holds the same set. §6.93 and §6.106 each set a precedent: measure the thing the field reports, and

## §6.108 `/proc/<pid>/status`'s `Groups:` line was empty, and two of the notation tests were never run

**LANDED 2026-11-07.** §6.107 made the identity lines real. The `Groups:` line under them was a literal part after the tab - empty for every task - while the identity record has carried the supplementary group list since `setgroups(2)` was …

### What Linux prints (measured, `g.c`)

``` Groups: 953 966 992 998 1000 ```

### The fix

`TaskSnapshot` gained `groups: Vec<u32>` (a clone of the identity record's list, which is small and per process); `status_of` renders it through

### The pin

Three new claims in `t-status-identity` (thirteen total), machine-only because `setgroups(2)` needs privilege the host test lacks:

### A test-integrity correction, in the same file

`5b28889` reported that host tests pin both notations, and at that commit only one of them ran: the `#[test]` attribute belonged to `a_signal_mask_is_sixteen_lowercase_hex_digits`, and inserting `a_umask_is_four_octal_digits` *above* it …

### A claim this gate had to reshape, in the same commit (corrected by §6.126)

`t-starttime`'s "the difference is the wait, a tick per centisecond" compared one number (`delta*10`) to one number (`late_at - born_at`) with 60 ms of slop. On the aarch64 arm it read `150 ticks against 1320 ms` (`build/gate-groups.log`). …

## §6.109 `status`'s four `Vm` lines were one number, and a high water is a memory (LANDED 2026-11-07)

**LANDED 2026-11-07.** §6.103 gave `/proc/<pid>/stat`'s `vsize` and `statm`'s total the address space rather than the resident set, and §6.108 finished the `Groups:` line. The four `Vm` lines below them in `/proc/<pid>/status` still came …

### What Linux answers (7.2.14, measured)

`u.c` maps 4 MiB `MAP_PRIVATE|MAP_ANONYMOUS`, touches all of it, then unmaps it, reading the four lines at each step with `sscanf(strchr(buf, ':') + 1, "%ld", …)` (the tab after the colon is why a fixed `buf + 6` reads -1):

### The fix

- `src/sched/runtime/child_mm.rs`: `Mm` gains `hwm_frames: AtomicUsize` and `peak_pages: AtomicUsize`. `own()` does `self.hwm_frames.fetch_max(frames.len(), Relaxed)` inside its `critical_section::with`, and a private `record_peak()` does …

_Anchors:_
- Guessing would be a shape that looks finished while doing less, so that stays a **named gap**

### The pin

`user/tests/src/bin/proc/t-vmstatus.rs` (14 claims) walks the same four steps as the Linux probe and asserts the separations: mapping moves `VmSize`/`VmPeak` and leaves `VmRSS`/`VmHWM` alone; touching moves `VmRSS`/`VmHWM` and leaves …

### §6.110 `/proc/<pid>/status` printed constants for `FDSize` and `SigQ` (LANDED 2026-11-07)

Two more lines of `status_of` were literals: `FDSize:\t64` and `SigQ:\t0/64`. Neither number was the kernel's. Linux 7.2.14, measured with probes that hold their own `/proc/self/status` stream open (a probe that reopens the file allocates …

_Anchors:_
- `Cpus_allowed*`, `Mems_allowed*`, the other `Vm*` lines) stay a named gap — item 222 covers the
- (the host count had stayed at 741 instead of 742 — the same tell as §6.108).

### 6.111 `stat`'s `rsslim` was a literal zero, so no process had ever been given a ceiling (LANDED 2026-11-07)

`/proc/<pid>/stat`'s field 25 is `rsslim`. Linux prints the *task's* `RLIMIT_RSS.rlim_cur` as a bare `u64` word: infinity is the twenty digits of `u64::MAX`, not `-1` and not `0`. Measured on the host, Linux 7.2.14 (`q.c`, the token read …

_Anchors:_
- `stat_line` itself cannot be unit-tested (the same shape as §6.109's `vm_lines` and §6.110's

### 6.112 `stat`'s `exit_code` was a literal zero, so a zombie looked like a live task (LANDED 2026-11-07)

`/proc/<pid>/stat`'s field 52 is `exit_code`, but it is **not** a raw exit code: it is the encoded `wait4` status word of the zombie, and `0` while the task (or its group) is still alive. Measured on the host, Linux 7.2.14 (`q.c`, `ulimit …

_Anchors:_
- (`docs/ARCHITECTURE.md` §2/§3, the `vfs ↔ sched ↔ syscall ↔ net` cluster) already lists as a
- same extraction §6.109-§6.111 used.

### 6.113 `getrusage`'s `ru_maxrss` was a literal zero, beside a CPU pair it counted (LANDED 2026-11-08)

`struct rusage` is 144 bytes: two `timeval`s of CPU (offsets 0-31), then fourteen `long` counters. The third `long`, at **offset 32**, is `ru_maxrss` — the process's resident-set high-water mark in **KB**. §6.105 landed the last two …

_Anchors:_
- one call per statement with `setvbuf(stdout,0,_IONBF,0)` (§6.92's printf
- reaped children's peaks) beside the `hwm_frames` §6.109 already kept.
- still reachable — the same reason §6.105 carried `nvcsw`/`nivcsw`). The
- claim had to move with it (§6.105's rule again): `t-wait4`'s "the twelve
- current count — §6.109's rule applied to a second door. Three tempting
- not (§6.105).

### 6.114 the seven `sched_*` doors read a 64-bit register where Linux reads a `pid_t` (LANDED 2026-11-08)

Measured on Linux 7.2.14 (`vector.c`, musl static, raw `syscall()` so the *full 64-bit word* reaches the kernel and the truncation is the kernel's, not a userspace wrapper's). Each row is the errno of all seven doors — `sched_setparam` …

_Anchors:_
- answered `ESRCH` instead of success. §6.91 had already fixed these doors to
- also still host-configuration-dependent (§6.114's own measurement: 2 ms on
- SCHED_OTHER, 100 ms on SCHED_RR, 0 on SCHED_FIFO) and remains a named gap —

### 6.115 the five buffered `sched_*` doors check the buffer before the pid (LANDED 2026-11-08)

§6.114 closed the negative-pid half of the `sched_*` family and deliberately left its counterpart named: the *order* in which the doors refuse. Measured on Linux 7.2.14 (`matrix.c`, `edges.c`, `ambig.c`, `sizes.c`, musl static, raw …

_Anchors:_
- `EFAULT`, `rr_get_interval(999999, NULL)` is `ESRCH`). §6.114 had already
- **The defect.** After §6.114 every handler called `sched_target(word)` first
- Result<i32, isize>`: it asks §6.114's `sched_pid_verdict` (truncation +
- task is gone). §6.114 fixed the width of the word; this fixed the precedence
- style. What is *still* a named gap, measured but deliberately out of this

### 6.116 the two `sched_*attr` doors' `size`/`flags` words and their guard order (LANDED 2026-11-09)

§6.115 named this as a gap: the five buffered `sched_*` doors share one NULL-buffer-before-pid guard, but the two `sched_*attr` doors have their own `size` and `flags` guards with a *different* order. Every measurement here is Linux 7.2.14 …

_Anchors:_
- buffer, so `setattr` then read 48, not 4. §13.15's rule applied: re-measure
- (the verdict style §6.114/§6.115 established) and leaves `posix.rs` two doors

### 6.117 `VmData`/`VmStk`/`VmExe`/`VmLib` and `stat`'s three addresses (LANDED 2026-11-10)

Item 222's named gap, plus the three `stat` fields that were borrowed zeros in the same block of the file. Both are the same question asked twice: *which mapping is this page, and which mapping is the image?* — and both were answered by …

#### What Linux answers

`fs/proc/task_mmu.c`'s `task_mem`:

#### The measurements

Fetched from `git.kernel.org/.../torvalds/linux.git/plain/<path>` into `` (`task_mmu.c`, `binfmt_elf.c`, `mmap.c`, `vma.h`, `mm.h`, `mm_types.h`, `internal.h`, `mm_inline.h`, `mman.h`), then checked against probes on Linux 7.2.14.

#### The code

The bookkeeping is deliberately *recounted* rather than *incremented*. This kernel keeps an address space in two tables — `Mm::vmas` for what can fault and `Mm::eager` for what was filled at load — and a counter would need six mutation …

#### The pins

`user/tests/src/bin/proc/t-stat-bounds.rs` (10 claims) and `user/tests/src/bin/proc/t-status-vm.rs` (12 claims), both runnable on the host with `MPOS_ON_HOST=1`.

_Anchors:_
- **§6.147 / item 264** closed it six days later by recounting the *describing*
- resident set. This paragraph records the state at §6.109's landing, not a live

## §6.118 `/proc/<pid>/statm`'s seven fields are four books and three of Linux's zeros

`statm` answered `"<virtual_pages> <rss_pages> 0 0 0 0 0"` — two counts this kernel keeps and five borrowed zeros, and the two it did keep were the wrong two: Linux's first field is the address space and its second is the resident set, but …

### What Linux answers

`fs/proc/task_mmu.c`'s `task_statm` is four assignments and a return:

_Anchors:_
- `16 kB` is what remains of the four-page executable book after the clamp. The
- mapped-vs-resident split §6.103 taught `statm`'s `size`/`resident` pair.
- line at all for the same reason (§6.117).

### What was wrong here

`src/vfs/procfs.rs`'s `statm_text` was `format!("{} {} 0 0 0 0 0\n", task.virtual_pages, task.rss_pages)` — five literal zeros, and its doc comment said so honestly ("the remaining five are a named gap"), which is why this was a documented …

### The fix

- `src/vfs/procfs.rs`: `text_span_pages(bounds)` is the expression both readers share, computed once — the unclamped span, in pages. `text_and_lib_kb` now calls it and clamps, which is the one place the two doors differ, and the doc …

### The pin

`user/tests/src/bin/proc/t-statm.rs`, 9 claims, green on the host and on the machine (`build/boot-statm1.log`, `build/boot-statm2.log`, `exit=0`):

_Anchors:_
- satisfied by the old file too, and `status`'s `VmData` moved because §6.117

## §6.119 `mlock`, `munlock`, `mlock2`, `mlockall`: a limit, a bit on the mapping, and a set of refusals

`AGENTS.md` calls it the single worst thing this codebase can do: return success for something not implemented. The `mlock` family was that, in its purest form — every well-formed request answered `0`, nothing was pinned, and no reader …

### The six answers Linux gives, measured

Everything below was read off a current host (7.2.14, `euid` 1000, `RLIMIT_MEMLOCK` `8388608/8388608`) with the probes in ``, and cross-checked against `mm/mlock.c` fetched from the kernel tree (`mlock.c`).

### What changed here

* `crates/abi`: `RLIMIT_MEMLOCK` (row 8) is a constant and `default_rlimits()` fills it with Linux's 8 MiB — it had been left at `RLIM_INFINITY`, which is the row every `mlock` limit test reads. * `mm/vma`: `Vma` and `MappedRange` carry …

### Named gaps this leaves

`munlock` on a range this process never locked answers `0` here and `0` on Linux too, so no gap. What is *not* served: `MADV_DONTNEED_LOCKED` (a `madvise` flag that lets the advice through a pinned range — it has no constant in this …

### The pin

`user/tests/src/bin/mm/t-mlock.rs`, **25 claims**, every one a movement or a refusal — never a fixed `VmLck`, which belongs to the test binary's loader history. Host green (`MPOS_ON_HOST=1`: `Some(0) -> Some(32)`, `Some(32) -> Some(20)` …

### 6.120 `/proc/<pid>/stat`'s data, break and string addresses

Fields 45-51 (`start_data`, `end_data`, `start_brk`, `arg_start`, `arg_end`, `env_start`, `env_end`) were seven literal `Cow::Borrowed("0")` in `src/vfs/procfs.rs`'s `stat_fields`. They are the other half of §6.117's `ImageBounds`: the …

_Anchors:_
- zeros by the time it gets there (§6.117's branch).

## §6.121 A pid number is a promise: the init namespace allocates its own, it does not number by slot

**The reading, before and after.** `t-stale-pid` is what §6.89's hand-booted probe became (`kslot.c` → `user/tests/src/bin/t-kslot.rs` → this): it collects a child, lets an unrelated helper's child take the pool slot that number just left …

_Anchors:_
- header said so, and pointed at `docs/notes/` §7.1 as the open question (§7.1 did not carry it - a
- dangling citation, §6.89's second reading).
- (`t-stranger`, `t-slotowner`, §6.89), a death carries its owner (`Retired::parent`, §6.90), and a
- number is read in the caller's namespace (§6.91). Four doors agreeing on a promise the allocator
- same integer. `/proc/<pid>/stat`'s `exit_code` fix (§6.112) and `Retired::parent` (§6.90) had
- one outside it (§6.3's measurement - a peer in an ancestor namespace is not a member of the
- **Counterfactual, the door half.** The allocator half was already witnessed (§6.89's reading above,

## §6.122 The policy word: a policy number with an optional flag, and the band judged before support

`sched_setscheduler`'s second argument is not a policy number. It is a policy number with `SCHED_RESET_ON_FORK` optionally OR-ed into it, and Linux takes the flag off before it asks which policy the rest names. Around that word Linux has …

### What Linux answers (measured, one `fork` per case)

```text build/scratch/statpolicy/d.c (sched_setscheduler, fresh process per row) sched_setscheduler(0, SCHED_OTHER, {0}) -> 0 sched_setscheduler(0, SCHED_BATCH, {0}) -> 0 sched_setscheduler(0, SCHED_IDLE, {0}) -> 0 sched_setscheduler(0 …

### What this kernel answered before (§6.122's before-reading)

`build/boot-schedpolicy0.log`, the new pin on the kernel as it stood at `0df1e62`:

### The fix

The judgements are pure facts about Linux's ABI, so they live in the host-compiled `abi.rs` beside §6.116's `sched_attr` verdicts, and the two handlers only read the caller's memory and dispatch:

### The pin

`user/tests/src/bin/sched/t-sched-policy.rs`, 21 claims, every one of them a row of the tables above. Two of the claims are *agreements* rather than counterfactuals and say so: `/proc/<pid>/stat`'s `policy` field is the policy …

_Anchors:_
- is a raw syscall, the same shape §6.116's pin uses.

### The counterfactual

`git stash push -q -m cf-schedpolicy -- src/syscall/linux/abi.rs src/syscall/linux/posix.rs`, kernel and loader rebuilt, the pin booted (`build/boot-schedpolicy-cf1.log`): **9 of 21 red** - the nine rows above, unchanged. Restored …

### Named gaps this does not close

`SCHED_RESET_ON_FORK` is now *recognised* and refused rather than being called a bad word, but it is not remembered: this scheduler has no per-task policy to reset at a fork, because it has no policies but one. `SCHED_BATCH`, `SCHED_IDLE` …

### The rule

**A word that names a thing and a word that modifies it are different questions, and the errno has to say which one failed.** `EINVAL` means "that is not a thing"; `EOPNOTSUPP` means "that is a thing, and this kernel cannot do it". A …

## §6.123 A timer on a CPU clock counts CPU, not machine uptime

The POSIX timer section of the status appendix said, for two years' worth of commits, that this kernel "refuses the CPU-time clocks with `EOPNOTSUPP`, **because it keeps no per-task CPU accounting**". That sentence stopped being true at …

### What Linux does, measured

`timer_create` on every clock id, on the host (7.2.14, `t.c`):

### What this kernel did

`handle_timer_create` refused clock 2 in the same arm as clock 3, and `handle_timer_settime` computed the deadline as `crate::hal::ticks() + value_ticks` for *every* timer. Both halves were one assumption: that a timer's clock is the …

### The fix

A timer now carries the clock it was built on, and the deadline arithmetic goes through it.

_Anchors:_
- moved rather than deleted (see the named gap below), and the doc's old sentence - "this kernel

### The pin

`user/tests/src/bin/time/t-timer-cpuclock.rs`, 16 claims, all of them the movement the two clocks differ by rather than a snapshot:

_Anchors:_
- sentence is still true and §2.13 says why: its handlers get an `InterruptStackFrame` with the
- there. **`docs/notes/` §2.13 measures that difference and names what remains**
- §7.4h is about a different question - which thread a delivered signal went to.
- on both arms. This is the second time in this series (§6.105's `t-wait4` narrow, §6.123's move);

### The counterfactual

`git stash push -q -m cf-cpuclock -- src/sched/runtime/task.rs src/syscall/linux/proc.rs src/sched/mod.rs`, kernel and loader rebuilt, the pin booted (`build/boot-cpuclock-cf1.log`): **7 of 16 red** - the timer cannot be built at all …

_Anchors:_
- The honest limit, and it is the same shape as §6.105's: the two "does not fire while sleeping"

### Named gaps this does not close

- **`CLOCK_THREAD_CPUTIME_ID` (3) stays `EOPNOTSUPP`.** Its clock belongs to the thread that called `timer_create`, while the timer hangs off the group (`PosixTimer` lives in the leader's table) and outlives that thread. Linux freezes the …

### The rule

**A deadline is meaningless without the clock it was measured on, and the clock is part of the timer, not part of the arithmetic at each door.** The old code had one reading - `hal::ticks()` - woven through four places that each looked …

## §6.124 The `timer_*` doors judge in Linux's order, and their flags carry one bit

§6.123 gave a POSIX timer a clock. This section is about the *shape of a refusal*: the five calls of the family each answer two questions - is the request well-formed, and is the thing it names there - and a man page does not say which is …

### What Linux does, measured

`timer_create`: an unreadable `sevp` is `EFAULT` **before** the clock is judged.

_Anchors:_
- still answers `EINVAL` for it, but that is now a **named gap** with a truthful reason - one

### What this kernel answered before

`handle_timer_create` matched the `clockid` at the very top, then checked `timer_t*`, then copied and validated the `sigevent`. `handle_timer_settime` began with two checks - `flags & !TIMER_ABSTIME != 0` and `flags & TIMER_ABSTIME != 0` - …

### The fix

- `src/syscall/linux/abi.rs`: `pub(crate) fn timer_settime_flags_verdict(word: usize) -> Result<(), isize>` truncates to `u32` and refuses only bit 0 (`Err(err::EINVAL)`), returning `Ok(())` for every other word. It lives in the …

### The pin and its counterfactual

`user/tests/src/bin/time/t-timer-order.rs` (23 claims, raw `libc::syscall` with self-spelled `SigEvent`/`Itimerspec` wire records, errno compared as plain numbers so neither arm's `Errno` spelling decides a verdict): host 23/23, machine …

_Anchors:_
- design (the two plain doors, the refused-clock-before-meaning row, ABSTIME's named gap), and are

### Named gaps this does not close

`TIMER_ABSTIME` was refused here for every clock (one monotonic clock, no `CLOCK_REALTIME` epoch); the monotonic pair is served since 2026-12-12 - the instant is a point on the very tick counter the deadline keeps - and the wall clock's form since the same day's later step (the timer keeps the instant and a settled clock re-derives it); only the CPU clocks' absolute arms stay `EINVAL`, their instant being on their own counters (`§6.97`). The alarm clocks' `EOPNOTSUPP` was closed by `d06f3d97` (`EPERM` without `CAP_WAKE_ALARM`, served with it). `timer_create` still stops signal numbers at `SIGRTMIN` (32); the table is still …

### The rule

**A refusal is part of the ABI: which question a door asks first is as much a promise as the errno it returns.** Four independent doors here each held a locally-sensible check in the wrong position, and one of them changed a side effect …

## §6.125 `setitimer`/`getitimer`: `which` is an `int`, the order is Linux's, and the arm survives an `EFAULT`

Two old interval-timer calls answer three questions at once — *is this request well-formed*, *which clock does it name*, *what did the previous timer look like*. Which question is asked first is a promise, and one of the four checks …

_Anchors:_
- reason went stale in §6.95/§6.99/§6.123: `Task::cpu_user`/`cpu_system` and `Mm::cpu_all()` *do*
- — there is no such code) were corrected to that honest, named gap. Closing the expiry scan is a
- larger change that also collides with §2.13 (a handled signal is delivered only on a syscall

### Linux's answers (host 7.2.14, ``)

`which` is a 32-bit `int`, not the `usize` register it arrives in. `width.c` passes the full 64-bit word as a vararg so the kernel does the `(int)` truncation:

### What changed

- `src/syscall/linux/abi.rs`: new host-testable `pub(crate) fn itimer_which_verdict(word: usize) -> Result<usize, isize>` = `let which = word as u32 as i32; if (0..=2).contains(&which) { Ok(..) } else { Err(err::EINVAL) }`. It uses literal …

### Pin — `user/tests/src/bin/time/t-itimer-order.rs` (27 claims)

Raw `libc::syscall` with a self-spelled, size-asserted `struct itimerval` (musl has no binding for these), the bad pointer `1`, and `Report`'s `ok:`/`FAIL:` per claim. Two plain doors, six `which` truncation claims, five new-pointer/which …

### `ITIMER_VIRTUAL`/`ITIMER_PROF` expire now (2026-12-17)

The gap this section left open is closed. Measured on Linux 7.2.14 first
(`p.c`/`q.c`): a 100 ms `ITIMER_VIRTUAL` fires **only while the process
spins** - armed, slept 300 ms, nothing; armed, spun 400 ms, one `SIGVTALRM`
(26) with `si_code` 128 (`SI_KERNEL`) and no `_timer` words - and
`ITIMER_PROF` (27) behaves the same against user *plus* system time. A 50 ms
periodic timer crossed 300 ms of CPU time five times, not six, because the
reload counts from where it was due.

What the kernel needed was not a new clock (§2.13 closed the "delivery waits
for a syscall" blocker on both machines on 2026-11-12/13) but a **deadline
measured in the right counter**. `ItimerState` carries an `ItimerClock`
(`Wall` / `TaskCpu` / `ProcessCpu`), `ItimerClock::now(task)` is the single
door every reader goes through, and `check_itimers` walks the three slots and
compares each deadline against exactly the counter its clock names. The
`match` on the enum leaves no arm to forget, which is the design the old
"named gap" sentence could only describe.

The pin is `t-itimer-order`'s new CPU section: a 20 ms timer must stay quiet
across 120 ms of sleep, fire at least once across 200 ms of spin, and report
`si_code` 128 - and the counterfactual (`for which in [ITIMER_REAL]`, the
pre-fix scan) reddens exactly `a spinning process crosses a ITIMER_PROF
deadline (fired 0)` on both machines.

### The rule

**A word's width is as much an ABI promise as its value.** `which` and `flags` arrived in a 64-bit register and were compared as `usize`; Linux truncates both to 32 bits first, so a caller passing `2^32` names a real clock, not an error. A …

## §6.126 `/proc/uptime` was two wrong shapes, and a "flake" was the bug (LANDED 2026-11-11)

**Correction to §6.108 and §6.125's ledger.** Twice this session a red on `t-starttime`'s "a tick per centisecond" claim was written down as a timing artefact — "the child is born up to 180 ms before `born_at` on a contended TCG lane" …

### What Linux prints, measured

`/proc/uptime` is two columns, each `%lu.%02lu`: seconds plus a **zero-padded two-digit** centisecond fraction. The second column is the sum of per-CPU idle time, a live counter — not a constant. `shape.c` (1200 reads across a second …

_Anchors:_
- one of them the `AGENTS.md` §3 violation: a live number served as a constant zero.

### The mechanism, and why it read as a flake

`uptime()` computes `centis = (ticks % 250) * 100 / 250` (TICK_HZ = 250 on both machines), which walks `0..=99`. Nine of those hundred values are one digit. For those nine, the file printed `S.4` and a caller's `atof("S.4")` reads `S + …

_Anchors:_
- `90 * centis` ms. The §6.125 gate's `150 ticks inside 1860 ms` is `1500 + 360` (centis 4); §6.108's

### What changed

- `src/vfs/procfs.rs`: `uptime()` now returns four words `(secs, centis, idle_secs, idle_centis)`; the idle pair comes from `crate::sched::cpustat::counters().idle` — the same counter `/proc/stat`'s idle column has read since §6.100 …

### Pin — `user/tests/src/bin/proc/t-uptime-shape.rs` (8 claims)

Two columns; a shape loop of `130 batches x 20 reads`, each batch followed by a 10 ms sleep, so 2600 reads cover a **whole 1.3 s centisecond cycle** from any starting point; both columns' fractions always exactly two digits; the first …

### The gate

`build/gate-uptime.log`, `GATE EXIT=0`: stage 1 `1262 tests, 0 failed` (68.98 s, the +1 is the host renderer test); x86_64 `pass=290 fail=0 (290 built)`, `mpos-kunit 35 passed, 0 failed` (52.16 s, total 69.35 s, -1.0%); aarch64 `pass=289 …

### Named gaps this does not close

The idle counter is a per-tick accumulator, so the second column advances in 4 ms steps rather than Linux's finer accounting; the first column is still the tick counter, not `since_boot_nanos()`. Both are honest readings of the one clock …

### The rule

**A formatting bug is a behaviour bug.** `{centis}` and `{centis:02}` return the same *number* to a reader who parses a decimal point as a decimal point only when the number has two digits; on the other nine values out of a hundred they …

## §6.127 `sched_rr_get_interval` answers a slice for a task on the runqueue and zero for one that is not (LANDED 2026-11-11)

**Correction to §6.122's named gaps.** That section recorded this door's difference from the reference host as *"`sched_rr_get_interval` still answers this kernel's own slice (`1_000_000_000 / TICK_HZ`, 4 ms) where the reference host …

### What Linux answers, measured

`` — eight probes on host 7.2.14 (`nproc` 16, `sched_rr_timeslice_ms = 100`), raw syscall, uid 1000:

_Anchors:_
- | `d.c` | **only the target's state** | blocked in `read()` = **0**; parent (running) = `2000000`; spinning child = `2000000`; zombie not reaped = **0**; after …
- | `e.c` | `SIGSTOP` / `SIGCONT` | a child held at a stop = **0**; after `SIGCONT` still **0** (it stays blocked in `pause()`) |

### What this kernel did

```rust let hz = crate::hal::TICK_HZ as u64; unsafe { (tp as *mut i64).write_unaligned(0); ((tp + 8) as *mut i64).write_unaligned(1_000_000_000 / hz as i64); } ``` The `tv_nsec` was the constant `1_000_000_000 / TICK_HZ` for every target — …

### The fix: the state letter, derived once

The runnability question is the same one `/proc/<pid>/stat`'s `state` field answers, and this kernel had exactly one derivation of it — inside `snapshot_of`. Writing a second one in the syscall layer would have created a door that could …

### The pin — `user/tests/src/bin/sched/t-rr-interval.rs`, 12 claims

One child read in three states, plus controls, so a red line names which question was answered wrongly. Each state claim prints the letter the kernel reported, which is what makes a red diagnosable rather than merely red:

_Anchors:_
- ok: a child blocked in a read is answered zero (state S, got 0, 0 ns)

### Counterfactual

`git stash push -q -m cf-rr -- src/syscall/linux/abi.rs src/syscall/linux/posix.rs src/sched/runtime/procfs.rs src/sched/mod.rs`, kernel and loader rebuilt, `build/boot-rr-cf1.log`: **3 of 12 red**, exactly the three state claims —

_Anchors:_
- FAIL: a child blocked in a read is answered zero (state S, got 0, 4000000 ns)

### Host and machine

Host (`MPOS_ON_HOST=1`): 12/12, and the states read `S`, `T`, `Z`, `R` exactly as Linux's own `/proc/<pid>/stat` reports them — the same letter this kernel now derives. Machine (`build/boot-rr1.log`): 12/12, `exit=0`, slice `4000000` ns …

### Named gaps this does not close

The slice **value** stays this kernel's own (one tick). Linux's is `sched_rr_timeslice_ms` (sysctl-tunable, 100 ms on the reference host) divided by its HZ; this kernel has no tunable and one round-robin band, so serving its tick is the …

### The rule

**A constant that is right for one state is a wrong answer for every other state.** The door looked like a getter for a machine constant, and a machine constant has no reason to vary — so nobody checked whether Linux varied it. The tell …

## §6.128 `getcpu`'s two output pointers are two writes, and neither cancels the other (LANDED 2026-11-11)

`getcpu(cpu, node, tcache)` answers two numbers. On these boards there is nothing to watch move — the image configures `qemu.cpus = 1` (`assets/configs/machine.toml:45`) and no machine model here has a NUMA node — so both numbers are `0` …

### The shape this kernel had

```rust for ptr in [cpu, node] { if ptr != 0 && !buffer_ok(ptr, 4, true, from_user) { return err::EFAULT; } } for ptr in [cpu, node] { if ptr != 0 { unsafe { (ptr as *mut u32).write_unaligned(0) }; } } ```

_Anchors:_
- `AGENTS.md` §3 rule 4 names: refusing is fine, but refusing a call does not license the kernel to

### What Linux does — measured

`p.c`, `q.c`, `r.c` on the host (7.2.14), raw `syscall(SYS_getcpu, …)`, both buffers reset to a sentinel before each call so "was it written" is a comparison rather than an assumption:

### The fix

`src/syscall/linux/posix.rs::handle_getcpu`: one loop, Linux's order (`cpu` then `node`), each pointer attempted independently, the failures accumulated and answered at the end.

_Anchors:_
- **No pure function was extracted, and that is deliberate.** §6.127's fix had a genuinely pure half

### The pin: `user/tests/src/bin/sched/t-getcpu.rs`, 15 claims

Every claim is written as the **pair** (errno, side effect) because either half alone is satisfied by the wrong kernel: the broken one answers the right `EFAULT`, and a hypothetical kernel that wrote both words unconditionally would …

### Gate

`build/gate-getcpu.log`, `GATE EXIT=0`, both arms in one command with the lane count forced to two: stage 1 `1263 tests, 0 failed` (69.01 s — unchanged, this change adds no host-testable half); x86_64 `pass=292 fail=0 (292 built)` over 2 …

### Named gaps this does not close

- **The processor number is a constant because the machine has one CPU.** A second vCPU is what makes this field a reading rather than a correct-looking zero; `qemu.cpus` is a machine-config question, not a syscall one. - **The node is …

### The rule

*A refusal is not permission to skip the rest of the call.* When a syscall reports `EFAULT` for one of several output pointers, the caller still receives the pointers it did not ask about being wrong — and a kernel that pre-checks them all …

## §6.129 `/proc/<pid>/stat`'s `tty_nr`, `tpgid` and `session` are three answers, not two literals and a copy (LANDED 2026-11-11)

Fields 6, 7 and 8 of `stat` are `session`, `tty_nr` and `tpgid`. This file answered field 6 with `pgid`, field 7 with the literal `0`, and field 8 with the literal `-1`. The two literals carried a comment saying why: *"no controlling …

### What Linux answers — measured

`b.c` on the host (7.2.14). The probe forks, because a container's shell is already a process-group leader and `setsid` then answers `EPERM`; it also sets `setvbuf(stdout, NULL, _IONBF, 0)`, because a child that exits with buffered output …

### The shape this kernel had

```rust Cow::Owned(alloc::format!("{}", reader_number(task.pgid))), // 6: session Cow::Borrowed("0"), // 7: tty_nr Cow::Borrowed("-1"), // 8: tpgid ```

_Anchors:_
- That is the shape §6.129's counterfactual produced, `session 12` where the leader is `11`.

### The fix

- **`crates/abi/src/lib.rs`** — `pub const fn tty_nr(dev: Option<(u32, u32)>) -> u32`, the recoding above and `0` for `None`. It lives in the leaf because two layers need the same word: `sched` produces the snapshot, and a future `statx` …

### The pin — `user/tests/src/bin/proc/t-stat-tty.rs`, 12 claims

It mints a pty pair (`/dev/ptmx` + `TIOCGPTN` + `TIOCSPTLCK`), forks a child that `setsid`s and takes the slave with `TIOCSCTTY`, then forks a grandchild that `setpgid`s itself, and moves the foreground to it. Two mistakes were paid for …

### Counterfactually 8 of 12 red

`git stash push -q -m cf-stat-tty -- crates/abi/src/lib.rs src/sched/runtime/procfs.rs src/vfs/procfs.rs`, both kernel and loader rebuilt, `build/boot-stattty-cf1.log`:

### Gate

`build/gate-stattty2.log`, `GATE EXIT=0`, both arms in one command with the lane count forced to two: stage 1 `1265 tests, 0 failed` (53.01 s — the +2 are `tty_nr`'s host test in the `abi` leaf and the `stat` rendering test in …

### Named gaps this does not close

- **`tpgid` for a task whose terminal has no foreground group** reads `-1`, which the measurement above does not cover on Linux (a pty with no `tcsetpgrp` yet). It is the same word a terminal-less task prints, so the two cases are …

### The rule

*A column that copies its neighbour is a column nobody can test.* Field 6 was wrong for as long as `setsid` worked, and it stayed invisible because the process that reads a file is almost never the process that called `setsid`. A literal …

## §6.130 `/proc/<pid>/stat`'s minor-fault columns are counters, and `getrusage` reads the same book (LANDED 2026-11-11)

Fields 10 and 11 of `stat` are `minflt` and `cminflt`; offsets 64 and 72 of `struct rusage` are `ru_minflt` and `ru_majflt`. All four were written as constants — `Cow::Borrowed("0")` in the file, an untouched zero in `write_rusage`. Unlike …

_Anchors:_
- `Mm::nvcsw`/`nivcsw` (§6.105) proved the pattern — an `AtomicU64` on the address space for the group,

### What Linux answers — measured

`` on the host (7.2.14). `field(pid, n)` is the zero-based index `n - 3` of the split that starts after the **last** `)`; the first attempt in this session indexed from field 1 and read one column to the left everywhere.

### What changed

- **`Mm` gained `minflt`/`cminflt`** (`src/sched/runtime/child_mm.rs`), the group's own count and what its reaped children added, plus `charge_minor_fault()`, `minor_faults_own()`, `minor_faults_both()`, `absorb_child_faults()` and …

### The pin, and the four things it got wrong first

`user/tests/src/bin/proc/t-stat-faults.rs`, 14 claims. Host 14/14 `PASS`; machine 14/14 `PASS` (`build/boot-faults4.log`); counterfactually **5 red** of 14 (`build/boot-faults-cf2.log`) — the faulting claims and the child's own reading …

_Anchors:_
- minimum is the count with the tax taken off, and what remains is slack for the path's own depth.
- "unmeasured" set (§6.105, §6.113 and now here), which is the cost of writing a shrinking set as a

### Named gaps this does not close

- **`majflt`/`cmajflt` (fields 12, 13) and `ru_majflt` stay `0`.** A major fault is one the kernel answered by reading the backing device, and nothing on this kernel's frame path carries that fact — `MappedObject::frame_at` answers *which …

### The rule

*A counter the reader cannot compare against itself is a counter with no pin.* Every wrong version of this fixture compared two numbers that the act of measuring moved — and the file it was measuring was the one whose reading cost the …

## §6.131 `/proc/<pid>/stat`'s flags is a task-state bitmask, and every input was already there (LANDED 2026-11-11)

Field 9 of `stat` is `flags`, and this kernel printed `0`. It is the last of the columns §6.101–§6.130 worked through, and unlike the counters before it this one is not a number at all: it is a bitmask of what the task *is* at this moment …

### What the reference host prints

`flags2.c` and its siblings, at the raw `/proc` level, decoding field 9 as a **decimal** word (`flags3.c` first read it as hex and produced `0x4194304`, an artefact of the probe, not of the kernel):

_Anchors:_
- same rule `wait_status` already encodes (§6.112).

### Why this was contained rather than a feature

Nothing new had to be counted. All four inputs existed:

_Anchors:_
- (§6.112) — so `signalled` is `(status & 0x7f)` neither 0 nor `0x7f`, and `dumped` is its `0x80` bit;
- for every image this tree builds, and the reason it is a named gap rather than a proof.
- (§6.129) and `wait_status` (§6.112) and for the same reason: `sched` and `vfs` both need the number and

### Two arguments with my own test, both wrong in the same direction

The leaf's unit test is a set of literals copied from the host's output, so it is only as good as the copy. Two mistakes surfaced while writing it, and both were the test being wrong rather than the function:

### The pin, and the trap that cost the most time

`t-stat-flags` has 16 claims: a live process is not zero and carries no fork or death bit; a forked child carries `PF_FORKNOEXEC` and *only* that bit more than its parent; a stopped child carries no death bit and still carries the fork …

### The rule

*A bit is a claim about now, and a zero is a claim about never.* The counters before this one were wrong in a way only a busy process noticed; this one was wrong for every process at every instant, and it went unseen because a reader that …

## §6.132 `sched_rr_get_interval`'s blocked child is a machine claim, because the host's is not stable (LANDED 2026-11-11)

§6.131's gate went red on one line, on one arm:

_Anchors:_
- FAIL: a child blocked in a read is answered zero (state S, got 0, 4000000 ns)
- `state S` and `4000000 ns` in the same line is the shape the pin existed to catch — §6.127 built this
- door to answer zero for a task that cannot run, and here a blocked child was answered the slice. The
- same line had reddened §6.127's own gate a few hours earlier, which by this session's standing rule

### The measurement

`p.c` is the pin's fixture transplanted to the host: fork a child that blocks in a `read` on a pipe nobody writes to, sleep 150 ms, then per iteration read `/proc/<pid>/stat` field 3, call `sched_rr_get_interval`, and read field 3 again.

_Anchors:_
- `s.c` then sampled the blocked child *beside* a spinner in the same window, eight
- blocked zero=200 slice=0 | spinner zero=0 slice=200
- blocked zero=164 slice=36 | spinner zero=0 slice=200
- `spinner zero=0 slice=200`). The blocked child and the zombie are not: their answers come in whole

### Why the host is allowed to do that, and what the ABI actually says

`/proc/<pid>/stat`'s letter and `sched_rr_get_interval`'s answer are two reads of one moving record. Every one of the host's slices was answered while the letter said `S`, so the disagreement is not a race the reader lost — the kernel's …

### The fix, and where each half is pinned

- `t-rr-interval`'s blocked-child claim is **machine-only** (`!host_run()`), and asserts `blocked_zero == SAMPLES` — 200 of 200. That is legitimate because this kernel's answer is not a sample of a moving record …

### The rule

*Two reads of one moving record are not an invariant, and a pin that needs a control in the same window is telling you which half is the contract.* The direction is the promise; the rate is the host's load average wearing a syscall's name.

## §6.133 `read`/`write` ask about the descriptor before they ask about the buffer (LANDED 2026-11-11)

`read(-1, bad_pointer, 8)` has two things wrong with it and only one answer. Linux answers `EBADF`: the descriptor is resolved first, and a caller that got its buffer from an arithmetic bug is told about the descriptor it also got wrong. …

### What Linux does, measured

`o.c/z.c/p.c/v.c/w.c/x.c/y.c/z2.c/copy.c/copy2.c`, a current host (Linux 7.2.14), `BAD = (void *)1`, every call at the raw-syscall level:

### Why this kernel was wrong, and what the fix moved

The VFS layer was already right and said so in a comment: `File::read` checked readability, then `refuses_file_io`, then `NodeKind::Dir`, and only then looked at `buf.is_empty()`. The syscall doors above it jumped the queue with …

### The pin, and the claim that had to become an observation

`user/tests/src/bin/fs/t-rw-precedence.rs`, eleven claims, each written as an `(errno, value)` pair because the errno alone does not say whether the call did any work: descriptor-before-buffer for `read` and `write` …

_Anchors:_
- kernel's *named gap* (§6.133, below). It is now a printed observation that accepts both answers,

### The named gap this leaves

`write(/dev/null, BAD, 8)` still answers `EFAULT` here where Linux answers 8, and the reason is not the door: this kernel validates the caller's buffer **once, up front**, and a node that copies nothing still passes through that …

### The rule

*Which question a door asks first is part of the answer it gives.* Two things can be wrong at once and the caller branches on the errno; a kernel that judges the cheap argument first hands back a refusal about something the caller had not …

## §6.134 `/proc/<pid>/wchan` is the wait a task is in now, and the sweep's root had no room to say so (LANDED 2026-11-11)

`/proc/<pid>/stat`'s field 35 records the *last* park a task entered - it is the stuck-machine instrument, and it is meant to stay set after the task wakes. `/proc/<pid>/wchan` is the other question: what is this task waiting on *now*. …

_Anchors:_
- blocked in a pipe read n=14 text="anon_pipe_read"
- blocked in nanosleep n=17 text="hrtimer_nanosleep"
- * **Per-thread, not per-group.** `threaded.c`: with a worker blocked in a pipe read and the leader

### The change

`src/sched/wchan.rs` (new, host-compiled) holds the vocabulary: `pub enum Wait { Nothing, Parked(u8), GroupStop, TraceStop }`, `wchan_word`, and `PARK_SITES` - the park-site table **moved out of `src/sched/runtime/task.rs`**, because the …

### The pin (`user/tests/src/bin/sched/t-wchan.rs`, 12 claims)

Shape and movement, not this kernel's vocabulary: the file exists; carries no newline; a running task reads `0`; a child parked in a pipe read names a wait that is neither empty nor `0`; a sample of the two files together finds the task …

_Anchors:_
- read is a *timed* park, so a blocked reader alternates between parked and briefly runnable;

### The gate found the second bug, and it was not in this change

The first both-arm gate went red on `t-mmap-file-lazy` on aarch64 with `FAIL: the file is written in full`. The arithmetic is exact: `build/aarch64-sweep-ext4.img` was a 196 MiB filesystem holding a 196.58 MiB tree, leaving **485 free …

### The rule

*A column that says "now" and a column that says "last time" are two answers, and a machine with only the second is missing the one a debugger reads first.* The gate's second finding is the other half of the lesson: a size constant with a …

## §6.135 `/proc/<pid>/io` reports the bytes and calls a task made (LANDED 2026-11-12)

This kernel had no `/proc/<pid>/io` at all (`grep -c '"io"' src/vfs/procfs.rs` was 0), which meant a program asking how much it had read got `ENOENT` where Linux gives it seven numbers. The file is one answering five questions, and the …

### What the numbers are

Three rules, each a place a plausible kernel is wrong. Measured with a child performing one call per round while its parent reads `/proc/<pid>/io` around it (`charge3.c`; the child's own read of its command byte is the `+1` that every row …

### The fix

`Task` gains `rchar`/`wchar`/`syscr`/`syscw` (the thread's book) and `Mm` gains the same four (the group's), charged together by one `sched::charge_io(reading, chars)` so the two doors cannot disagree about how many bytes there were - …

### The three storage lines are a named gap

`read_bytes`, `write_bytes` and `cancelled_write_bytes` print **zero**, and that is a refusal rather than an answer. They count bytes that actually reached or came from a device, and nothing here counts **device-layer** bytes per task …

### The pin

`user/tests/src/bin/proc/t-proc-io.rs`, 13 claims: the file exists with exactly Linux's seven names in Linux's order; every value is plain decimal; the last line ends in a newline; the three storage lines are present as numbers; the thread …

### The gate

``` stage 1 host unit tests 1275 tests, 0 failed 70.04 s x86_64 pass=298 fail=0 (298 built) kunit 35/0 total 70.39 s (+33.1%) aarch64 pass=297 fail=0 (297 built) kunit 35/0 total 218.81 s (+13.6%) ```

_Anchors:_
- pin's: the aarch64 sweep had just been given a root sized from its tree (§6.134), so both arms built

### The rule

*The bytes a caller was handed and the bytes a device moved are two different questions, and a file that answers the second with the first is worse than one that refuses it.* The charge point is the other half: it belongs where the answer …

## §6.136 `/proc/<pid>/auxv` is the vector the program was handed (LANDED 2026-11-12)

Linux hands a program its auxiliary vector on the initial stack and keeps a copy in the address space (`mm->saved_auxv`) so `/proc/<pid>/auxv` can report the same words later. This kernel wrote the vector onto the stack and kept nothing …

### What this kernel had

`src/sched/runtime/load.rs`'s `auxv()` built sixteen entries - `AT_PHDR`, `AT_PHENT`, `AT_PHNUM`, `AT_PAGESZ`, `AT_BASE`, `AT_ENTRY`, the four ids, `AT_HWCAP`, `AT_CLKTCK`, the `rseq` pair, `AT_SECURE`, `AT_RANDOM`, `AT_EXECFN`, `AT_NULL` …

### The fix

One builder, one copy, four places that hand it over:

### The pin

`user/tests/src/bin/proc/t-proc-auxv.rs`, sixteen claims:

### Named gaps

* **This kernel's vector is sixteen entries; Linux's is twenty-three.** The file reports what this kernel *actually handed each program*, which is the right answer for this kernel - `AT_SYSINFO_EHDR` (there is no vDSO), `AT_MINSIGSTKSZ` …

### The rule

A file that reports what a process was handed must read the copy, not rebuild it. The stack and the file are two doors onto one vector, and the only way they cannot disagree is for the second door to be the first one's own bytes.

## §6.137 `/proc/<pid>/timers` is the group's table, and a timer's number is not its slot (LANDED 2026-11-12)

The POSIX timer calls existed since §6.123 and §6.124, but nothing let a program *list* what it held: a probe that wanted to know which numbers were live had to remember every call it made, and a program that forgot one could not find out. …

### The number is a counter, not a slot

The measurement that made this a defect rather than a new file (`t.c`):

_Anchors:_
- failure shape `AGENTS.md` §3 rules 2 and 3 exist to prevent.

### The fix

Four places, one idea: the number and the slot are two different things.

### The pin

`user/tests/src/bin/proc/t-proc-timers.rs`, 18 claims: the empty file's zero bytes; one timer's whole body byte for byte; the subject is this process; the `sigval` in the signal word; `ClockID` for all four wall clocks; `-6` for the …

### Gate

`build/gate-timers.log`, `MPOS_TEST_LANES=2 TMPDIR=$PWD/build/tmp cargo xtask test --all-targets`: stage 1 `1278 tests, 0 failed` (70.08 s); x86_64 `pass=300 fail=0 (300 built)`, `mpos-kunit 35 passed, 0 failed`, `total 70.44 s` (-5.8% …

### The rule

A handle is a promise about *which object*, not about *where it is stored*. The two coincide until something is deleted, which is why an index-as-handle passes every test that never frees anything - and why the file that finally listed the …

## §6.138 `readahead` and `sync_file_range` judge a range, and the two laws differ (LANDED 2026-11-12)

Two neighbouring calls, both of the shape "here is a byte range, do something sensible with it", both answered by the wrong thing for the same reason: this kernel treated the *subject* as the whole question. `readahead(2)` was

### What the host answers

Measured on Linux 7.2.14 (`p.c/q.c/r.c/t.c/u.c/v.c/w.c/x.c/y.c`), with one correction worth stating up front: the first probe passed the range words through `syscall(2)`'s variable arguments as `int`, so the register held …

### The shape here

`readahead`'s mode test is `File::check_readable()`, and its kind test needs the `as_pipe()`/`as_duplex()` pair as well as the kind, for the reason `fsync` already carries: a pipe end and a `socketpair` end report `NodeKind::File`, because …

### The pin

`user/tests/src/bin/mm/t-range-advice.rs`, 22 claims. It creates its own file under `/tmp` (a regular file is what `readahead` will serve), opens the same file write-only for the mode test, and uses `/tmp` itself, `/dev/null` and a …

### The gate

`GATE EXIT=0`. Stage 1 `1281 tests, 0 failed` (70.73 s) - the +3 are `readahead_judges_the_sign_of_its_range_and_nothing_else`, `readahead_lets_its_range_wrap_and_sync_file_range_refuses_to` and …

### Named gaps

- **`MAX_READAHEAD`**. Linux truncates the range it will actually pull in to `MAX_READAHEAD` (128 KiB) and expands a read to `readahead_expand()`. This kernel reads eagerly, so there is no window to fill; the call is admission and the …

### The rule

An admission is a promise, and a promise about a *range* is not a promise about its *subject*. "The descriptor exists" answers which object, never whether this call can do anything with that object - which is why both doors here had to be …

## §6.139 `fadvise64` is a hint, and a hint still has an order (LANDED 2026-11-12)

The door was written on a sentence: "it is only a hint, so every advice on every open descriptor is a success". Three separate answers came out of that one sentence, and each belonged to a caller with something to lose:

_Anchors:_
- question `§6.124` settled for `TIMER_ABSTIME` and `§6.138` settled for

### What the host answers

Measured on Linux 7.2.14 (`f.c/g.c/h.c/i.c/j.c`):

### The shape here

Two verdicts in `abi.rs`, one per word, each with its own measurement:

### The pin

`user/tests/src/bin/fs/t-fadvise.rs`, 18 claims, host 18/18 and machine 18/18 (`build/boot-fadvise1.log`). Against the kernel without the change (`build/boot-fadvise-cf1.log`, the two syscall-layer files stashed and both the kernel and the …

### The gate

`GATE EXIT=0`. Stage 1 `1282 tests, 0 failed` (71.79 s; the +1 over the previous green is `fadvise_has_six_advices_and_a_signed_range_that_may_wrap`). x86_64 `pass=301 fail=0 (301 built)` with `mpos-kunit 35 passed, 0 failed` (52.91 s over …

### Named gaps

- **The advice does nothing.** `POSIX_FADV_WILLNEED` and `DONTNEED` are accepted and have no effect, because this kernel reads eagerly and caches nothing evictable. That is Linux's own contract for a hint - best effort, no promise - so the …

### The rule

"A hint has nothing to refuse" is false in a specific way: a hint still names a *subject*, a *range* and a *word*, and each of the three can be malformed. The order in which a door asks about them is part of its ABI - the caller who has …

## §6.140 `name_to_handle_at` answers what a filesystem without handles answers (LANDED 2026-11-12)

The pair `name_to_handle_at(2)`/`open_by_handle_at(2)` exists so a caller can name an object by something a rename cannot invalidate - the mechanism behind `tar --xattrs --acls`'s handle cache, `rsync`'s `--copy-devices` fallback, and …

### What the door does now

``` name_to_handle_at(dirfd, path, handle, mount_id, flags): flags & !(0x200 | 0x400 | 0x1000) -> EINVAL the name (dirfd, pointer, existence) -> EBADF / EFAULT / ENOENT otherwise -> EOPNOTSUPP ```

### Two divergences this records

* **`AT_HANDLE_FID` succeeds on Linux and `EOPNOTSUPP`s here.** Linux builds a fid for that flag on *any* inode, export operations or not (`procfs` measured `0`), because the fid is deliberately non-decodable: it exists to be handed to …

### The pin

`user/tests/src/bin/fs/t-handle-at.rs`, 18 claims: the served-call answer, the three-bit vocabulary with its two refusals, the flag-before-descriptor witness (`(999, relative, 0x100) = EINVAL`), the name-before-descriptor witness (absolute …

### The gate caught one thing the compiler did not

The measured table at the top of this section first sat in `name_to_handle_at_flags_verdict`'s doc comment inside a bare fenced block, and `cargo test -p mpos --doc` compiles every bare fence as Rust: `0 = 0` is not an item, so the gate …

### The rule

`ENOSYS` and `EOPNOTSUPP` are different claims about the world, and the one a caller can act on is the second. A kernel that cannot do a thing but knows the shape of the thing owes the caller the refusal that names *what* is missing - …

## §6.141 `/proc/<pid>/fdinfo/<n>` exists, and its four lines are Linux's relations (LANDED 2026-11-12)

`/proc/<pid>/fd` answers *which* descriptors a process has and what each one names; it does not answer where one is positioned or what flags it carries. That is what `/proc/<pid>/fdinfo/<n>` is for, and this kernel built none of it: a tool …

### Four lines, four radixes, four relations

Each line is a *relation* to a door this kernel already serves, which is why the pin claims the relation rather than the number - a host and this guest do not agree on any of the four values, and both agree on every relation:

### What an anonymous descriptor reports

An `epoll`, an `eventfd`, a pipe end, a socket and a `memfd` have no mount, and Linux reports a **pseudo** id there rather than 0 - measured, `19` for every `anon_inodefs` kind, `18` for `pipefs`, `12` for `sockfs`, and `0` for a `memfd` …

### The directory is not the `fd` one

Measured (`edge.c/size.c`), Linux's two directories have different words, and both halves matter:

### The per-kind half

Each node answers for itself through a new `Inode::fdinfo_lines` hook, for the reason `fd_name` is a hook: the state a line reports lives on the object the descriptor opens, and the node is the only thing procfs has. Four kinds serve a …

_Anchors:_
- `name_to_handle_at`'s finding (item 254, §6.140) one item later. On such a

### How it is verified

Host unit tests cover the renderers: `vfs::fdinfo` (four), `vfs::eventfd::tests`, `vfs::signalfd::tests`, `vfs::timerfd::tests`, `vfs::epoll::tests` (two) and `vfs::inotify::tests` - each comparing **whole measured lines**, because a …

_Anchors:_
- arm's span), which is the same lesson §12.4a already records: a test asserting a

### The guest caught one the host could not see, and clippy caught another

The **socketpair** claim went red on the machine while every host test was green: `/proc/<pid>/fdinfo` for a `socketpair(2)` end reported the pipe pseudo id instead of `sockfs`'s. The classifier had put `as_pipe` and `as_duplex` in one …

## §6.142 `personality` and `oom_adj`: two views, one owner each (LANDED 2026-11-12)

Both of these `/proc/<pid>` files are **views** - one of `personality(2)`'s word, one of the modern `oom_score_adj` under the deprecated fifteen-step name - and both are the kind of file that is easy to serve *wrongly* by keeping a second …

### `personality`: eight hex digits, and the syscall's own answer

The file is the execution-environment word in eight lowercase hex digits, zero padded, `0400` and read-only (`open(O_WRONLY)` answered `EACCES`); another process's file was readable in the same run, so the `0400` is the word's and not a …

_Anchors:_
- own would be the shape §6.101 records, a field answered from "the case that is

### `oom_adj`: a conversion, not a second store

`oom_adj` is the old -17..15 scale. Linux keeps one `oom_score_adj` and renders this file from it, and a write either way moves that one word. Measured, all in one run:

### A wrong errno the guest found, and the rule behind it

The pin's first version claimed `open("/proc/self/personality", O_WRONLY)` is `EACCES`, and the guest answered `95` (`EOPNOTSUPP`) on the write, where the host had answered `13` (`EACCES`) at the open - the guest had handed back a …

### The pin

`user/tests/src/bin/proc/t-proc-words.rs`, 19 claims: the word's shape and its agreement with `personality(2)`, the `0400` and the read-only refusal, another process's readability, `oom_adj`'s mode, the conversion as a *relation* between …

## §6.143 `/proc/<pid>/syscall`: the call a task is inside (LANDED 2026-11-12)

The file `strace -p` reads, and the only door for a task's **current** syscall that needs neither the caller to be a tracer nor the task to be stopped: `PTRACE_GET_SYSCALL_INFO` needs both. It did not exist here - `ENOENT`.

### What it took, and why at the gate

The record has to be taken at **dispatch entry**: the arguments live in registers that the handler is free to clobber, and the frame that holds `sp`/`pc` is on the task's own kernel stack, so nothing may read it later. So `enter_syscall` …

### The pin

`user/tests/src/bin/proc/t-proc-syscall.rs`, 14 claims, and its strongest two are relations rather than numbers, which is what lets the same program pass on a host and a guest whose addresses and syscall tables differ:

_Anchors:_
- * a **parked** task (a child blocked on a pipe read) reports `read` and that

## §6.144 `t-wchan`'s single-sample claim was a race, and the gate proved it (2026-11-12)

The first full sweep after `/proc/<pid>/syscall` landed (`§6.143`) went `x86_64 pass=304 fail=1`, and the one red was `t-wchan`:

_Anchors:_
- FAIL: a child blocked in a read names its wait (Some("0"), state Some('R'))
- blocked reader alternates between parked and briefly runnable" - and loops up
- **The rule this is an instance of** (the same one §6.78a records for

## §6.144a `t-rr-interval`'s blocked-child claim, the same shape one sweep later (2026-11-12)

The next full sweep after `/proc/<pid>/oom_score` landed had its own single red, and it was the *second* instance of §6.144's class found in two consecutive sweeps:

_Anchors:_
- FAIL: and the blocked child is answered zero every time (199 of 200)
- The program's own comment already says why, and had said it since §6.132: this
- kernel's parks are **timed**, so a task blocked in a pipe read alternates
- §6.144 bears repeating because it keeps being violated in a new file: assert the

## §6.145 `/proc/<pid>/oom_score`: the resident set and the adjustment, as a view (LANDED 2026-11-12)

The OOM killer's badness score for a task, the file a supervisor or a monitor reads before it decides whom to spare. It did not exist here - a read was `ENOENT` - while everything it needs already was: the per-task `oom_score_adj` (with …

### What the host's number is, and is not

The documented shape is `(rss + swap) * 1000 / total_pages + oom_score_adj`, clamped to `0..=1000`. The host measured here obeys none of that literally: at a fixed small resident set the score moved by exactly **two thirds** of the …

### The implementation

One pure function, host-tested:

_Anchors:_
- method - §6.142's finding). The denominator is `mm::frame_stats().total`, which

### The pin, and a probe that measured the compiler

`user/tests/src/bin/mm/t-oom-score.rs`, 13 claims, all relations: the body's shape (decimal, one newline, no padding), `0444` and the `EACCES` write-open, the score rising when `oom_score_adj` rises by 200 and returning when it is written …

### Counterfactual

With `src/vfs/procfs.rs` stashed and the kernel **and loader** rebuilt (`build/boot-oomscore-counterfactual.log`), the same staged pin read `ENOENT` for its own score and went `FAILED` - 10 of 13 claims red (the three that still pass are …

### The one red the first gate produced was not this file

The first full sweep after this change went `x86_64 pass=... fail=1` on `t-rr-interval`'s "the blocked child is answered zero every time (176 of 200)". That program alone was green 3/3 boots (200/200 each), and its claim is the 200-sample …

## §6.146 the poll-window class closed across the suite: four claims, and the last one was §6.144a's own (2026-11-12)

§6.144a closed with a warning rather than a conclusion: with `t-ptrace-attach`, `t-wchan` and `t-rr-interval` fixed in three consecutive sweeps, "the suite's remaining *unconditional* samples of a parkable task are the same defect waiting …

_Anchors:_
- fourth is the sharp one: the conditional shape §6.144a prescribed - read the state letter once, in

### `t-proc-syscall`: one sample of a timed park, and a zombie after a fixed sleep

The newest program (§6.143) carried the class's first signal twice. Its "a task parked in `read(2)` reports read and its descriptor" slept 150 ms and read `/proc/<pid>/syscall` **once**, demanding the answer every time - the same "any look …

### `t-wchan`: "a zombie is not waiting either" was a fixed sleep, not a state

§6.144 fixed the single sample *above* this claim and left it as the file's other window: spawn a child that exits at once, sleep 400 ms, read `wchan` once, expect `0`. It even printed the state and never asserted it - and a running task …

### `t-waitid`: the named child was slept through the sibling's settle loop

The class's third signal is exact here. "A zombie sibling is not the named child's event" forked the named child beside the sibling, then waited (up to 400 x 5 ms, a **2000 ms** bound) for the sibling to become a zombie, then sampled the …

### `t-rr-interval`: §6.144a's one-letter conditional was one letter short

The gate that closed this audit went red on the *previous* fix, on the second machine:

_Anchors:_
- FAIL: a sample that finds the blocked child asleep is answered zero (99 asleep of 200, 8 disagreed, 102 zeros overall)
- In the same run the paired control passed - `0 zeros, 200 of 200 slices; the blocked child read 102
- claim is skipped there for §6.132's reason.

### Audited, and deliberately not touched

- **State reads that already loop**: `t-clone-exit`, `t-leader-outlived`, `t-exit-group`, `t-stat-bounds`, `t-stat-flags`, `t-statm`, `t-status-vm`, `t-stale-pid`, `t-tid-dir` and `t-proc-timers` all wait for the state letter (`Z`) with a …

### Verification and the sweep

Host (`MPOS_ON_HOST=1`, rebuilt for `x86_64-unknown-linux-musl`): `t-proc-syscall`, `t-wchan`, `t-waitid` and `t-rr-interval` all `PASS`. Guest, single-boot harness (`MEM=3072`, `one-test-boot.sh`, three boots each) …

## §6.147 the resident set is three books, not one number with three names (LANDED 2026-11-13)

`/proc/<pid>/status` printed the *whole* resident set as `RssAnon:` and a literal `0 kB` for `RssFile:`/`RssShmem:`; `/proc/<pid>/statm` printed a literal `0` for its third field, `shared`. Three places called it a named gap on the same …

### The measurement (Linux 7.2.14, `p.c/q.c/r.c/s.c`)

Read `/proc/self/status` and `/proc/self/statm` at one instant, then make and **touch** one mapping at a time. The three lines are not three estimates of `VmRSS`; they partition it:

### Why a recount, and why anon is the remainder

Two designs were on the table. The obvious one - tag each frame with its backing at `own()` time - would change `frames: Mutex<RefCell<Vec<usize>>>` to a tagged vector and touch all eight `own`/`disown` sites, `replace` (CoW) …

_Anchors:_
- `RssAnon`. Naming that residual is AGENTS.md §3 rule 5; printing the nearest
- (AGENTS.md §3 rule 5). `resident_pages` re-enters `with_table` once per page
- is already at clippy's `too_many_arguments` limit and the ratchet (§1.6) would

### Pins, and their counterfactuals

* `user/tests/src/bin/mm/t-rsssplit.rs` - 13 claims, ungrouped (default sweep on both machines). Reads both files at one instant; asserts the sum, `statm`'s `shared`, that an untouched program's image is `RssFile > 0` (the old kernel …

### What is still not covered

`RssFile`'s per-page CoW move (above) is the named residual: it needs a page cache, which this kernel does not have. `VmPTE`, `VmSwap`, `VmLck`/`VmPin` accounting and `statm`'s `dirty` remain honest zeros, as items 222/232 record. A shared …

## §6.148 `F_SETFL` can set `O_NOATIME`, and the flag has teeth (LANDED 2026-11-13)

`docs/uapi/05b-small-measured.md` §5.2 carried one sentence for months: "the three bits `SETFL_MASK` is narrower by - `O_ASYNC`, `O_DIRECT` and `O_NOATIME` are **reported** when an open asked for them but cannot be *set* through `F_SETFL` …

### What Linux actually does (measured, Linux 7.2.14, uid 1000)

`p.c/q.c/r.c/s.c/t.c/u.c`, `gcc -O1`:

### What landed

`SETFL_MASK` is `O_APPEND | O_NONBLOCK | O_NOATIME` now (`src/vfs/file.rs:106`). The two Linux members it still lacks are **named residuals with reasons**, not oversights: `O_ASYNC` needs `fasync`/SIGIO plumbing this kernel has none of …

### Pins and counterfactuals

- `user/tests/src/bin/fs/t-setfl.rs` (new, 9 claims): the word's set/clear in both directions (including clearing a bit the open carried), the atime teeth with the clock forced to `1000000000`, the two-bit word, the narrow `O_ASYNC` claim …

### What is still not covered

`O_ASYNC` (needs `fasync`/SIGIO delivery - Linux's own reporting of it depends on the inode having a method) and `O_DIRECT` (no direct-I/O path, machine-specific number). Both stay in `docs/uapi/05b-small-measured.md` §5.2. `F_SETFL` still …

## §6.149 a dead task's memory files refuse the open, and the open keeps what it took (LANDED 2026-11-13)

`/proc/<pid>/auxv` and `/proc/<pid>/environ` were served from the process table's snapshot, so a task that had died answered at the **read** and always with `ENOENT` - the shape a number that names nothing gets. Linux splits those two …

### The shape of the fix

- `crate::sched::TaskMemory` - `Bytes(Vec<u8>)` / `NoMemory` / `NoTask` - lives in `sched/policy.rs` rather than beside the lookups, because `mod runtime` is `#[cfg(target_os = "none")]` and the enum is what the host stubs answer with. …

### Pins and counterfactuals

`user/tests/src/bin/proc/t-proc-dead.rs`, 17 claims, green on both machines and under `MPOS_ON_HOST=1` on Linux 7.2.14: the live opens; a fork child's `environ` equal to its parent's block; the zombie's `auxv`/`environ`/`smaps_rollup` …

### What this does not cover, named

- `pagemap` was in this list when §6.149 landed ("no node in this kernel at all"); item 269 built the node and its own section, §6.150, carries the shape. `mem` had no node when §6.149 landed; **item 270** built it and §6.152 carries the …

## §6.150 `/proc/<pid>/pagemap`: the page tables as words, and the three bits this kernel can only model (LANDED 2026-11-13)

§6.149 ended by naming `pagemap` as a file with **no node at all**. Item 269 built it. The shape was measured on a current host before it was written (`p.c/q.c/s.c`, `gcc -O1`, Linux 7.2.14, uid 1000; `s.c` under `sudo -n` for the …

_Anchors:_
- cannot enter the cleared state (a named gap, not a silently zeroed bit);
- `t-rr-interval`'s sampling window - §6.151 is that measurement and its fix.
- built it (§6.152) - and `stack` still has none (the path is `ENOENT`); bit 62 (swapped) is

## §6.151 the rr-interval sampling claim gets the measurement its window needs (LANDED 2026-11-13)

The item-269 gate failed on aarch64 with one line, and the line named its own problem:

_Anchors:_
- FAIL: a sample that finds the blocked child asleep on both sides is answered
- zero interval whenever both letters say `S` (§6.144's two-sided form, itself the
- one-sided form this replaced measured **8 of 99** in a loaded sweep (§6.144).
- Rule, the same one §6.144 wrote down in another file: a claim built on samples of
- 8 of 99 (the one-sided form this replaced, §6.144), 6 of 45 (four lanes, this

## §6.152 `/proc/<pid>/mem`: the address space as a byte stream, and the two things a write needs that a read does not (LANDED 2026-11-13)

**The gap this closes.** `/proc/<pid>/mem` had no node at all: `/proc/<pid>/pagemap` was built by item 269 and `auxv`/`environ` by item 268, and the ROADMAP's "Remaining ABI support" said `mem` and `stack` still had nothing behind them. A …

### What Linux does (measured first, 7.2.14, `m.c/n.c/o.c/p.c`)

The last three rows are the same ladder item 268 and item 269 built, and it is why the node carries both `describes_task` (the ptrace question) and an open gate (the address space): the measured order is permission, then space, then the …

### What the kernel does

- `src/sched/runtime/child_mm.rs`'s `populate_in` gained a `force: bool` fifth parameter; the permission line is now `if !vma.permits(write) && !force { return FaultAnswer::Refused; }`. The doc names `FOLL_FORCE`/`POKEDATA` and the …

### Pins

`user/tests/src/bin/proc/t-proc-mem.rs` (17 claims; `MPOS_ON_HOST=1` runs 15 and skips two with a `note:`, because both need to drop ids or capabilities a non-root host cannot): the open's `0600`/`st_size 0`; byte-for-byte service; the …

### Counterfactuals (each: patch, rebuild kernel + re-embed the loader, boot, restore byte-identically)

### Gate

`build/gate-procmem2.log` exit 0: stage 1 `1318 tests, 0 failed`; x86_64 `pass=312 fail=0`, aarch64 `pass=311 fail=0` (311 built, 16 of 327 left out by `tests.toml`); `t-proc-mem` green in both arms; `mpos-kunit 35 passed, 0 failed` per …

_Anchors:_
- measurements in §6.151 and §6.153; this log is the sweep after those fixes.

### What this does not do, named

- **The descriptor does not hold the `mm`.** Linux's open takes a reference on the address space, so an `fd` opened while the task lived keeps serving after it dies; here a read after the death answers `ESRCH`/`ENOENT` through the same …

## §6.153 the group's CPU number can lag a thread's by one tick - and the two claims that read a moving pair (LANDED 2026-11-13)

Item 270's gate (`build/gate-procmem.log`) failed on the aarch64 arm with two lines, and both were about the same class of claim:

_Anchors:_
- FAIL: a sample that finds the blocked child asleep on both sides is answered
- The first is §6.151's bound, re-derived in that section. The second is new, and
- `thread < group` shape (`5 against 5`, §6.96) - an honest reading against a shape
- byte the pattern §6.87 asks for) spun 200 µs of user code per round, 400 rounds,
- `with_table` block (§6.96's item 209). So this is not a lost charge and not a
- own shape, which would turn this relation into an invariant - is **a named gap**
- The same round's gate also re-derived §6.151's rr-interval bound from 12.5% to a
- Rule this round adds to §6.144/§6.151's: when two counters are charged together

## §6.154 `execve` loads the image in pieces: a 296 MB program on a 64 MiB ceiling (item 272, LANDED 2026-11-14)

The report came from the guest, not from a probe: `chromium` answered

_Anchors:_
- through at most eight foreign bytes (`docs/notes/` §15.102).

## §6.155 the image is loaded before the table lock is taken, and before the old one is torn down (item 273, LANDED 2026-11-14)

**The report.** `cargo xtask run --mode terminal` died with `SIGSEGV` after `MPOS_SWITCH_ROOT_OK: / is /dev/vda2 (ext4)`, and the guest's console never reached a prompt (`m11282`). The signal itself was QEMU's: a `coredumpctl info` reading …

_Anchors:_
- **The cause: a file read under the task-table lock.** Item 272 (`§6.154`) made `execve` read the
- task while the device answers — `docs/notes/` §10.5's rule — and the space was being built inside
- case's input. `c4a6443` puts the bound on the wait instead, drains after, and `§15.102` records both

## §6.156 three four-byte words: the eight-byte store in `getresuid`, and the chromium crash it caused (item 274, LANDED 2026-11-14)

**The report.** `chromium` on the disk image got past the loader and then died: with strace, the main thread's last two syscalls were `getresuid(...) = 0` and `getresgid(...) = 0`, and the next line was `+++ killed by SIGSEGV (core dumped) …

_Anchors:_
- AGENTS.md §5 trap); clearing that directory made the harness appear and the gate green.
- `docs/notes/` §3.30), and then

## §6.157 the priority-inheritance futex trio, and the `ENOSYS` that aborted chromium (item 276, LANDED 2026-11-14)

Chromium aborted in the guest before it drew anything, and the abort was pulseaudio's:

### The measurement that named it

A probe replicating pulseaudio's attribute sequence, run on the host and then in the guest (``, the guest's copy staged into the image's `/root` with `debugfs`):

_Anchors:_
- fixed the same day, §6.158).

### Linux's answers, measured first

`probe.c` (`gcc -O1`, 7.2.14):

### What landed

- `crates/err` grew `EDEADLK` (-35) and `EOWNERDEAD` (-130); the number table in `src/syscall/linux/nr_{x86_64,aarch64}.rs` grew `FUTEX_LOCK_PI = 6`, `FUTEX_UNLOCK_PI = 7`, `FUTEX_TRYLOCK_PI = 8`. - `src/sched/futex.rs` gained the PI …

### Pins

- Host unit tests in `src/sched/futex.rs`: the word's layout, the handover's grant order and the waiters bit behind it, one place per task and address. - `user/tests/src/bin/sched/t-pi-futex.rs` (22 claims): every row of the measured table …

### The counterfactual

With the three dispatch arms made to answer `ENOSYS` (the state before this item) and everything else untouched, the guest reddens **17** claims — every PI claim including `pthread_mutexattr_setprotocol(PRIO_INHERIT) answers 0` — and ends …

### What this does not do, named

1. **No priority inheritance.** The word's states are Linux's; *acting* on them — raising the owner's scheduling priority to its waiter's while it holds the word — is not implemented, because this kernel's ready queues are kernel-internal …

## §6.158 one trap door, six exceptions, one word: the `#UD` chromium never took (item 278, LANDED 2026-11-14)

### The observation

A chromium crash for the second time in two days, and the log said the same thing both times:

### Why this is a bug and not cosmetics

A trap frame preserves three facts — the interrupted `rip`, `rsp`, the error code — and the error code is usually zero for all six. The vector is the *only* thing that says which exception happened. Naming it wrongly is worse than not …

_Anchors:_
- `docs/notes/` §6.73 records the shape this line *should* have — a `traps:` line carries no
- `at <address>` because the machine did not name one — and that remains right. What was wrong is the

### What was measured, and what could not be

- The `#UD` was produced deliberately: `u.c` is `__asm__ volatile("ud2")`, exits 132 (`Illegal instruction (core dumped)`) on Linux 7.2.14. - **Linux's own wording per vector could not be measured here**: `dmesg` answers `读取内核缓冲区失败 …

### The change

1. `hal::kernel::Kernel::report_user_trap` takes the vector: `fn report_user_trap(&self, vector: u8, ip: usize, sp: usize, error: usize)` (with the forwarder in `arch/src/hal/kernel.rs`). The seam carries the *number*, not the word, so the …

### The pins

The reporter itself cannot be driven from a boot self-test — a fault taken from a suite would end the boot it is reporting on — so the pin is the table, which is the whole of the change:

### The counterfactual

With the old behaviour restored in the table — vector 6 answering `general protection fault`, i.e. the one-word reporter — the same boot reads:

### The field reading

The same guest kernel, booted on the disk image, runs chromium again (`--no-sandbox --headless=new --disable-gpu --dump-dom about:blank`, still `rc=191`) and its three traps are all vector 13, so the line is unchanged **and correct**:

### What this does not do, named

1. **The words are not Linux's.** `dmesg` is unreadable here (above), so reproducing `traps:` wording per vector would be recalled, not measured. A program cannot see this line either way — it is a diagnostic, not ABI — and the doc says …

## §6.159 one signal for six traps became six signals: a synchronous x86_64 exception ends the process with its vector's own signal (item 279, LANDED 2026-11-14)

### The observation

Item 278 fixed the *name* in the `traps:` line and left the *verdict* alone. That was the next wrong shape this kernel shipped: `user_fault_or_die` in `arch/src/arch/x86_64/idt.rs` is one door for `#DE` (0), `#UD` (6), `#NP` (11), `#SS` …

### The measurement, on the host first

Linux 7.2.14, one instruction in a forked child per trial, read back through `wait4`'s `WTERMSIG` (`w.c`, `g.c`, `ac.c`, `s.c`):

### The change

1. `src/sched/signal.rs` owns `signal_for_trap(vector) -> u8`, a host-compiled table beside the signal constants (the arch crate has no `mpos-abi` dependency, so the map sits in the vocabulary module and is reached through the same seam …

_Anchors:_
- delivered at a syscall boundary was rewritten. §2.13 *did* build a trap-time delivery door
- of the same instruction. That is a named gap, not a design presented as complete.

### The pins

- `src/sched/signal.rs::a_trap_vector_ends_the_process_with_its_own_signal` (host unit test) pins all eight rows of the map and asserts `#DE` and `#PF` are not the same answer. `numbers_are_pinned` asserts the three new constants. - …

### The counterfactual

The five changed kernel files were saved to `*.trapfix`, the map replaced with `match vector { _ => SIGSEGV }`, the breakpoint gate put back to DPL 0, and the kernel + loader rebuilt (payload cache cleared). Guest one-shot …

### Gate

`build/gate-trapsignal-final.log`, exit 0: stage 1 **1327** host tests, 0 failed (30.27 s); x86_64 `verdict pass=318 fail=0`; aarch64 `verdict pass=316 fail=0` (`t-trap-signal` built there and correctly left out as a named gap) …

### What this does not do, named

1. **A handler is still not entered at the trap.** The vector's signal is queued and the death carries its number; §2.13's `deliver_at_trap` is only on the PIT stub. A process that installs `SIGILL`/`SIGFPE`/`SIGTRAP` and then faults still …

## §6.160 `siginfo_t`'s `si_addr` and `si_code`: a fault record is not a sender (item 280, LANDED 2026-11-14)

### The observation

Item 279 gave every synchronous x86_64 exception its own signal number, but the *record* the signal carried was still a sender's. `hal::kernel::send_signal` queues `SigInfo::user` — `si_code = SI_USER` (0) with the sender's pid and uid at …

_Anchors:_
- only §2.13's PIT timer stub has a GPR-preserving frame that can call
- vectors is therefore still the named gap of §6.159; this item pins the

### The measurement, on the host first

Linux 7.2.14, one forked child per trial, an `SA_SIGINFO` handler that prints and `_exit(0)`s (`wire.c`, `faultcodes.c`, `probe2.c`). `sizeof(siginfo_t) = 128`. A null store's first 48 bytes:

### The change

1. **One renderer.** `hal::SignalInfo` and `sched::SigInfo` carry `addr: u64` and `fault: bool`; `hal::SignalInfo::to_wire() -> [u8; 128]` is the single writer of signo/errno/code at 0/4/8, the union at 16/20/24/32/40, and the fault branch …

### Pins and counterfactual

- **Boot kunit, both machines** (`src/kernel_services/kunit.rs`, three new cases in the `kernel_services` suite): a sender keeps `si_pid`/`si_uid`/ `sigval` at 16/20/24; a fault record with decoy sender fields puts `si_code` 1 and `si_addr …

### What this does not do, named

1. **Handler-at-trap delivery was absent at the time of writing** for all synchronous faults. §6.161 has since closed it for `#PF` (a hand-written GPR-preserving stub, 2/16 → 16/16); the six `x86-interrupt` exception vectors still wait for …

## §6.161 A handled `#PF` enters its handler at the trap, not a timer tick

**The gap Item 280 named.** A queued `SIGSEGV` for a fault a task installed a handler for could only be handed over by §2.13's PIT `timer_stub`, because the `x86-interrupt` ABI on `page_fault` hides the fifteen general registers behind a …

_Anchors:_
- queued record when this landed — its `ESR`→signal map was §6.159's named gap,
- and item 284 closed it (§6.165).
- accepts either and refuses `SI_USER` (0). That divergence is named in §6.160.

### What this does not do, named

1. **The other six `x86-interrupt` exception vectors** (`#DE`, `#UD`, `#BP`, `#NP`, `#SS`, `#GP`, `#AC`) still have no GPR-preserving stub: a handled `SIGILL`/`SIGFPE`/`SIGTRAP` still waits for a timer tick. Each needs an error-code-aware …

## §6.162 a page fault's `si_code` asks the mapping, not the page table (item 282, LANDED 2026-11-15)

**The question `si_code` answers.** A `SIGSEGV` handler's first branch is usually a `switch` on `si_code`: `SEGV_ACCERR` means "a mapping covers this address and refused the access — repair it with `mprotect` and retry", and `SEGV_MAPERR` …

_Anchors:_
- tenant (§2.13 measured that exact panic). With no task there is no address
- had no `ESR`→signal map at all; item 284 opened the wall (§6.165), and the same

### What this does not do, named

1. **The other six `x86-interrupt` exception vectors** still have no GPR-preserving stub (§6.161's gap 1), so a handled `SIGILL`/`SIGFPE`/ `SIGTRAP` still waits for a timer tick. Their `si_code` rows are measured and pinned, but the …

## §6.163 the ASLR pin drew two samples from 2048 pages and called the draw a proof (LANDED 2026-11-15)

**What happened.** Item 282's first gate run went red on `t-aslr`, and on nothing else:

_Anchors:_
- non-test file moves. It is the pin for §6.162 being made honest, and a pin that

### What this does not do, named

1. **The draw's *magnitude* is still not pinned.** A kernel that randomises over two pages passes this as surely as one that randomises over 2048. What would pin the magnitude is a claim over many runs about the observed spread against …

## §6.164 the seven process-visible exception vectors enter their handler at the trap (LANDED 2026-11-15)

**The observation.** Item 282's report closed with a named gap: only `#PF` had a register-preserving stub, so a *handled* `SIGILL`, `SIGFPE` or `SIGTRAP` was queued and then waited for the next system call or timer tick. A guest probe …

_Anchors:_
- trap and `iretq` enters the handler directly. §2.13's `deliver_at_trap` was
- the program now runs on both (§6.165).

### What this does not do, named

1. **The second machine had no equivalent when this landed.** `el0_sync` decoded an `ESR` into an exception class and this port mapped none of them to a signal, so a refused EL0 fault there died without queueing anything (§6.159's gap). …

## §6.165 a fault's *class*, not a vector: aarch64 signs its EL0 faults and delivers them at the trap (item 284, LANDED 2026-11-15)

**The observation.** Item 283 closed the x86_64 half of §2.13's question and, in its own closing list, named the other half: "the second machine has no equivalent". `arch/src/arch/aarch64/vectors.rs`'s `el0_sync` decoded `ESR_EL1` into a …

_Anchors:_
- already (`docs/notes/` §14.2: the kernel-services table "was written twice only
- it over through the door §2.13 built, via a new `deliver_or_die`:

### What this does not do, named

1. **`t-fault-at-trap` and `t-trap-at-trap` stay in `[aarch64] gaps`.** The first pins a register-preserving `#PF` entry and the second names seven x86_64 vectors; both subjects are the *first* machine's. What aarch64 now has is the …

## §6.166 a timer's record carries its handle and its miss count, and `si_overrun` is a live number (item 286, LANDED 2026-11-15)

**The observation.** `siginfo_t`'s `SI_TIMER` arm is `{ int _tid; int _overrun; sigval_t _sigval; }` and this kernel wrote only the payload. A `signalfd` reader was worse off: `ssi_tid`, `ssi_overrun` and `ssi_int` were all left zero …

### What this does not do, named

1. ~~**A deleted timer's queued record is kept.**~~ **Closed by item 287** (§6.167), and the sentence above was wrong about Linux in both directions: the delete frees the record but leaves the pending **bit** standing, so a take answers …

## §6.167 a deleted timer's record is freed, and the pending bit is left standing (item 287, LANDED 2026-11-15)

**The observation.** §6.166 closed its list with a named divergence: "a deleted timer's queued record is kept. Linux frees the `sigqueue` and a polling take answers `EAGAIN`; this kernel leaves the record takeable." Reading that as a …

_Anchors:_
- answer" — which is exactly the shape AGENTS.md §3 rule 2 forbids, and it had
- blocked in a syscall uses — took the stale bit and ran `die_of_fatal_signal`,

### What this does not do, named

1. **The stale bit is carried on the record, so a *second* delete cannot add one.** Two timers on one signal, each deleted with a record queued, leave one stale bit and one marker: the second delete finds the bit set but the record already …

## §6.168 a `CLOCK_THREAD_CPUTIME_ID` timer counts its creating thread, and is disarmed when that thread ends (item 288, LANDED 2026-11-15)

§6.166's gap 2 named `timer_create(CLOCK_THREAD_CPUTIME_ID)` staying `EOPNOTSUPP`. The refusal's *reason* — "the clock belongs to the thread that called `timer_create`, while the timer hangs off the group and outlives that thread; Linux …

_Anchors:_
- recycled slot from reading a stranger's CPU - the class AGENTS.md §5 records for
- timer table (a worker may create a timer that outlives it, `§2.11`), and for each
- Two earlier aarch64 attempts are part of this item's record and §6.169 carries
- **The pair, now witnessed** (§6.170, item 289). A `SIGEV_THREAD_ID` expiry aims
- `CLOCK_THREAD_CPUTIME_ID`'s `clock_gettime` reading was already served (§6.99);

## §6.169 the aarch64 arm's lane isolation is `TMPDIR`, not a crippled `snapshot=on` (a sandbox lesson, and the claim it caught)

**What happened.** This sandbox's `/var/tmp` is read-only, and QEMU puts a `-drive ...,snapshot=on` overlay there, so on 2026-11-15 every aarch64 lane refused to start:

_Anchors:_
- **The correct answer was already in this library.** §6.145/§6.44's gate lines are
- would fail with `si_overrun` 0. That is the same lesson §6.128 records for a

## §6.170 the clock's thread and the signal's thread are two roles (item 289, LANDED 2026-11-15)

**The gap this closes.** §6.168 separated two things in code and said so in its own "named" list: a `CLOCK_THREAD_CPUTIME_ID` timer's **clock** is the creating thread's CPU, while its `SIGEV_THREAD_ID` **target** is whichever thread the …

_Anchors:_
- a claim about the host's speed, the same mistake §6.169 records for a drain
- behaviour.** `t-timer-cpuclock` grew five claims — the signal can be blocked, a
- `ESRCH`. Nothing in the kernel moved: §6.168's routing arm
- which is itself the answer to §6.169: with `TMPDIR=$PWD/build/tmp` in the

### What this does not do, named

1. **The mirror pair was not built**: a timer whose *target* thread exits while the *clock's* thread lives. Its reading would be the opposite — the clock goes on counting and deliveries are dropped, because `TimerNotify::Thread`'s …

## §6.171 `si_code` names the door that raised the signal (item 290, LANDED 2026-11-15)

**The observation, and an errand that turned into a correction.** §6.166's gap 3 said `signalfd_siginfo.ssi_addr` "still is not written", as though `signalfd` owed it. Measuring that turned out to be two findings, and the second is the …

_Anchors:_
- * a record reaches a `signalfd` only for a **blocked** signal;
- * a real CPU fault **kills the process even with its fault signal blocked** -
- that had blocked them and opened a descriptor, so a fault record can never
- corrected in place (§6.166 gap 3) rather than deleted, because a gap that turns
- had, which is where a reader of this file would look: `raise` of a blocked signal
- succeeds, and its record is `SI_TKILL`; `kill` of the same blocked signal
- second consecutive one since §6.169 recorded why: `TMPDIR=$PWD/build/tmp`).

### What this does not do, named

1. **`si_code` for `pidfd_send_signal` and `rt_sigqueueinfo` is unchanged** - both already keep the caller's code verbatim (`SigInfo::signed`), and `SI_TKILL` from a caller stays `EPERM`, which `t-pidfd` pins. 2. **`SI_TIMER`'s door …

## §6.172 `UFFDIO_COPY` is one page, and the span it accepted was an allocation a user steered (item 291, LANDED 2026-11-15)

**How this was found.** Chasing §8.0's remaining allocator gap - "the global allocator still panics, so a `Vec` grown on a user's behalf still ends the machine" - by scanning the syscall layer for an allocation whose *size* is the …

_Anchors:_
- work that was not done - while the kernel had allocated 64 KiB at a number the
- number arbitrarily large, which is exactly the shape §8.0.2 catalogues ("a `Vec`
- inside `unshare -Ur` - re-confirmed here, both ways, before concluding it. §6.33
- of implying otherwise (AGENTS.md §5: "a recorded measurement is about the machine

### What this does not do, named

1. **§8.0.2 stays open.** This closed one *instance* of "a user-steered allocation with no bound", which is the shape that keeps R.8 open, and it is worth saying plainly that it is one instance and not the cause: the allocator's null path …

## §6.173 a symlink target is `PATH_MAX - 1`, not one `NAME_MAX` component - and its inode's `size` was an allocation (item 292, LANDED 2026-11-15)

**How this was found.** The inventory §6.172 said was owed: walking the syscall-facing layers for a length the caller (or the medium) supplies that reaches an allocation. The syscall layer itself came out clean - `keys.rs`'s `MAX_PAYLOAD` …

_Anchors:_
- hostile image names any length it likes: §8.0.2's catalogue exactly, a `Vec`

### What this does not do, named

1. **The inventory §6.172 owed is now done for the *syscall* layer and for `vfs`'s user-facing reads; it is not a proof.** It is a hand walk of `with_capacity`/`vec![` in `src/syscall/` and `src/vfs/`, each site read. The structural fix (a …

## §6.174 the paired-door audit: `mknod` kept a body beside `mknodat`, and the two had drifted (item 293, LANDED 2026-11-15)

**The audit §6.173 named.** Item 292 found its defect through a *pair* of doors (`symlink`/`symlinkat`) that a per-arm gate alone could not indict, and closed by naming the rest: "`mknod`/`mknodat`, `chmod`/`fchmodat`, `utimes`/`utimensat` …

_Anchors:_
- is the same lesson §6.171 records one layer down, in a different currency: a
- kernel. This is a third shape for the pair rule - §6.173's was "one arm alone is

### What this does not do, named

1. **The audit covered the `fs` door pairs, not every pair in the tree.** ABI pairs elsewhere - `kill`/`tgkill`, `dup`/`dup3`, `poll`/`ppoll`, `select`/`pselect6`, `getrlimit`/`prlimit64` - were not walked, and the ones with distinct …

## §6.175 `dup3` accepted `O_CLOEXEC` and never installed it (item 294, LANDED 2026-11-15)

**The argument-shaped half of §6.174's audit.** Item 293 walked the pairs whose legacy form delegates to its `*at` sibling, and named the rest: "`kill`/`tgkill`, `dup`/`dup3`, `poll`/`ppoll`, `select`/`pselect6`, `getrlimit`/`prlimit64` - …

_Anchors:_
- gap §6.172 found in `UFFDIO_COPY`'s pin (a positive answer checked, a bound not).

### What this does not do, named

1. **`kill`/`tgkill`, `poll`/`ppoll`, `getrlimit`/`prlimit64` are still unaudited.** Each needs its own judgement about what "the same rule" is - `poll`/`ppoll` differ by a `sigset_t` and a `timespec`, `getrlimit`/`prlimit64` by the …

## §6.176 the flag-to-getter sweep: `EFD_SEMAPHORE` was refused, and two claims were pinning comments (item 296, LANDED 2026-11-15)

**The sweep, and why it was worth running.** The "flag accepted, effect never checked" gap had produced two defects in a row (§6.172's `UFFDIO_COPY` bound, §6.175's `dup3`). So instead of another pair, this walks every *flag → getter* pair …

_Anchors:_
- the shape §3 rule 2 forbids dressed as honesty, and it hid a real gap.

### What this does not do, named

1. **The sweep is one probe, not a suite.** Twelve rows, and every flag that has a getter that can see it. Flags with **no** getter (`O_TRUNC`'s effect, `O_EXCL`'s, `O_NOFOLLOW`'s) need behavioural probes of their own, and were not swept. …

## §6.177 `O_PATH` was recorded and never enforced - a descriptor that names was reading (item 297, LANDED 2026-11-15)

**The third sweep, and the first with two halves.** §6.176 swept the flags that *have* a getter. This takes the ones that do not, and it split in two: the flags whose effect is only visible through a *later call*, and `O_PATH`, whose …

_Anchors:_
- **`O_PATH` was not clean, and it is the same shape as §6.175's `dup3` one layer

### What this does not do, named

1. **`O_NOCTTY` was not swept.** Its effect is on the *session*, not on the descriptor: opening a tty without it claims the controlling terminal, and nothing here makes a session and a tty to observe that. 2. **`O_PATH` as a dirfd was not …

## §6.178 `O_PATH` as a dirfd, and two probes that measured the libc (§6.177's next slice)

**What was swept.** §6.177 closed with "`O_PATH` as a dirfd was not exercised — it is the flag's largest remaining use". This is that walk: an `O_PATH` descriptor on a directory handed to every `*at` door, plus the doors that must refuse …

_Anchors:_
- before they touch the file. That is the same lesson §6.176's `O_PATH` item recorded

### What this does not do, named

1. **The dirfd sweep covered twelve doors, not every one.** `readlinkat`, `mknodat`, `symlinkat`, `unlinkat`, `mkdirat`, `renameat`, `faccessat`, `fchmodat`, `fchownat`, `utimensat`, `openat`, `fstatat`, `linkat` and the legacy spellings …

## §6.179 the rest of `O_PATH`'s refusals: seven doors served what nine must refuse (item 299, LANDED 2026-11-15)

**What §6.178 left.** Its own named gap list said: "`fchmod`/`getdents64` are the two refusals claimed, not the set… the predicate exists now, so each is one line — but a line nobody has written is a gap, not a guarantee." This is the rest …

_Anchors:_
- §6.178 showed that two of these doors have libc fallbacks that hide the kernel's
- arrangement §6.178 recommended for the rest of the set, found already in place;

### What this does not do, named

1. **The nine are the doors that *delete* or *write*; `O_PATH` also changes what a door may *read*.** `getdents64` (§6.178) and `read`/`write` are claimed; `readv`/ `pread64`/`preadv` go through the same `pre_read` and are therefore …

## §6.180 `fcntl`'s own `O_PATH` split: the commands that ask are served, the ones that act refuse (item 300, LANDED 2026-11-15)

**The family §6.179 left for last.** Its own gap list said "`fcntl` is deliberately not in the list… this kernel's `fcntl` was not re-read for those two refusals, so the half that is wrong could be in either direction." This is that read …

_Anchors:_
- the same order §6.179 records for `ftruncate`. The six lock commands are **one
- named gap rather than a refusal to correct. Recording that distinction is the point
- was green — no arm needed a second attempt, which after §6.179's init death is worth

### What this does not do, named

1. **`F_GETOWN`/`F_SETOWN` are unimplemented**, not misrefused, and they answer `EINVAL` on an ordinary descriptor as well. Serving them needs `f_owner` (`SIGIO`'s recipient) and the `F_SETSIG`/`F_GETSIG` pair beside it; `F_SETLEASE` and …

## §6.181 a private file mapping's fault resolved its page *inside* the task table's borrow (item 301, fix landed, **pin not yet**)

**The report.** The user ran `weston` on the guest and got an intermittent segfault:

_Anchors:_
- block transfer **parks its task** (`docs/notes/` §10.5 - "the ext4 cache claims its
- (§10.5), so it needs a device-backed filesystem *and* two tasks wanting one block -
- work, named rather than papered over: **AGENTS.md §3 rule 6 says a gap gets a pin or
- it is not done, and by that rule this item is not done** - it is a fix landed against
- parks the task, §10.5), and says where that is illegal - not inside a `with_table`

### What this does not do, named

1. **No counterfactual** (above). The next attempt should force the park: a file large enough that the cache cannot hold it, faulted from one thread while a second holds the table in a syscall known to touch it, with the fill site …

## §6.182 `O_PATH`'s last nine doors, and the two halves that made the flag a lie in both directions (item 303, LANDED 2026-11-16)

**What §6.180 left.** Its own gap list named three things and this is the largest: "**`mmap` of an `O_PATH` descriptor** is `EBADF` on Linux and was not swept." A grep for the predicate settled the size in one command: `is_path_only` had …

_Anchors:_
- which §6.179 had already claimed. The two served halves are `fstat` and `fchdir`.
- blocked, which is what a splice between a file and a pipe does when the descriptor
- §6.179's pair (argument judged before descriptor). The same shape turned up here in
- raw, for §6.178's reason.
- 2. **`fcntl`'s ordinary-descriptor half** was read by §6.180's probe but is still
- 3. **`syncfs`** — CLOSED by §6.184, and the sentence here was **wrong**: it said
- `syncfs` is served). See §6.184.
- 4. **The `open`-side permission rule has no pin of its own - CLOSED by §6.183.**

## §6.183 the open that asks the file's mode nothing - and the gap list that said it could not be pinned (item 304, LANDED 2026-11-16)

**What §6.182 left, and got wrong.** Its gap list's fourth entry read: "**The `open`-side permission rule has no pin of its own.** … the claim needs a file the guest's payload may not read - which the sweep's root payload cannot make …

_Anchors:_
- **Why it mattered that this one was unpinned.** The nine refusals §6.182 landed are
- removed. The claims §6.182 shipped would have stayed green through a regression of
- §6.102's signal-field pin records (assert the *parsed* value, not a fragment).
- **What this does not do — and all of it was closed by §6.184.** The
- objection recorded here was an imagined one). The three remaining §6.182 gaps were
- implemented and pinned. What survives from this paragraph is only what §6.184 names:

## §6.184 the five door-shaped gaps the `O_PATH` family left open - all of them, in one pass (item 305, LANDED 2026-11-16)

**What §6.182 and §6.183 left, and it was five separate things.** Item 303's gap list named four, item 304's closed one of its own and left three of 303's standing, and one of item 303's four had already been stated **wrongly**. §6.184 is …

### `syncfs` was never `ENOSYS` - it was dispatched, and it served `O_PATH`

Item 303 wrote: "**`syncfs`** takes a descriptor too and was not swept; it is `ENOSYS` here rather than refused for an `O_PATH` one, so it belongs with the unimplemented family." The first clause of that sentence was false: `nr::SYNCFS => …

### `linkat(fd, "", …, AT_EMPTY_PATH)` - the one door that names an unnamed file

Item 303 called this "a missing **door**, not a wrong answer" and left it, on the grounds that `apk` reaches the same end through `/proc/self/fd/N`. That reasoning is sound about `apk` and wrong about the ABI: this is the only call that …

_Anchors:_
- in §6.71a's neighbourhood records the first.

### `F_GETOWN`/`F_SETOWN` - the state was missing, not the door

Item 300 named these as "**unimplemented**, falling through the `fcntl` table's default arm", and correctly distinguished that from misrefused. They are implemented now, and the shape is the interesting part:

### `F_GETPIPE_SZ`/`F_SETPIPE_SZ` - a capacity that was a constant

Also item 300's. The pipe's capacity was a `const CAPACITY` static to the ring, so the pair could not have been served honestly: it moved onto `PipeState`, where both ends and every `dup` share one number - Linux's own shape …

### The `0000` directory: item 304's own named gap

§6.183 closed with "the `0000`-directory case is measured but not claimed … the fixture would need a directory the payload then has to clean up as `nobody`". The cleanup was the imagined obstacle and it is not one: **the parent makes the …

### Pins and counterfactual

23 claims across three programs, all raw where the wrapper cannot express the claim (`rustix` has no `F_GETOWN` binding; its `AtFlags` has no `AT_EMPTY_PATH`):

### Gate

`build/gate-item305.log`, `GATE_EXIT=0`, both arms in one run: stage 1 **1340** host tests 0 failed; stage 2 **324** programs over 6 lanes on x86_64 and **320** on aarch64; `pass=324 fail=0` / `pass=320 fail=0`, `mpos-kunit 42 passed, 0 …

## §6.185 `O_PATH` as a dirfd, and the dirfd-relative link that compared two different trees (item 306, LANDED 2026-11-16)

**The gap §6.179 left.** Its own list named "`O_PATH` as a dirfd was not exercised: it is the flag's largest remaining use (`openat(O_PATH_fd, "child")`), and the probe only used it as a *subject*". That is the question this section …

_Anchors:_
- It is a deliberate named gap in the code, it answers the same for every dirfd
- 1. **Directory rename is `EISDIR`** for every dirfd spelling — the named gap above.

## §6.186 renaming a directory: the comment said the subtree would have to move, and the tree does not work that way (item 307, LANDED 2026-11-16)

**The gap, and it was a comment rather than a plan.** `renameat2` had no `NodeKind::Dir` arm at all:

_Anchors:_
- 2. **`RENAME_EXCHANGE` is served now** (§6.187, item 308); **`RENAME_WHITEOUT`
- remains `EINVAL`**, and §6.187 measured *why* it must be: Linux implements it

## §6.187 `RENAME_EXCHANGE` swaps two names, and neither name moves (item 308, LANDED 2026-11-16)

**What §6.186 left.** Its gap list said: "`RENAME_EXCHANGE` and `RENAME_WHITEOUT` remain `EINVAL` — measured before this item and unchanged by it: the door refuses both flag bits as a pair rather than half-serving them." After the …

_Anchors:_
- has to follow, and the whole "move the tree" problem §6.186 solved does not arise
- §6.186's own — a sentence about a structure the call does not touch — and it is
- (`subtree_contains`, the same reach §6.186's rename uses), and reports two
- 1. **`RENAME_WHITEOUT` is served now** (§6.188, item 309) — and this paragraph's

## §6.188 `RENAME_WHITEOUT`: the support was already there, and the note said it was not (item 309, LANDED 2026-11-16)

**What §6.187 left, and it was wrong.** Its gap list said: "`RENAME_WHITEOUT` is still `EINVAL` … Linux implements it by leaving a character device with `rdev 0`, and no overlay mount here has anything that could read one, and `mknod` of a …

_Anchors:_
- §6.184's `syncfs`, §6.186's parent pointer, and this.

## §6.189 `execveat`: the door that runs a descriptor's own file (item 310, LANDED 2026-11-16)

**How it was found.** Not from a gap list — from a census. Comparing libc's `__NR_*` table against `nr_x86_64.rs` gave **86 numbers the kernel never declares**, and most are dead (`uselib`, `_sysctl`, `query_module`, the `*_module` family …

## §6.190 `ioprio_get`/`ioprio_set`: the block layer's ABI, and four drafts the measurement corrected (item 311, LANDED 2026-11-16)

**Where it came from.** Item 310's census — libc's `__NR_*` table minus `nr_x86_64.rs` — named four calls real programs make; this is the pair, and the next two (`tee`, `vmsplice`) remain. Neither number was declared, so the dispatch …

_Anchors:_
- 150 ms sleep**: the first reused one pipe in both directions (the child blocked

## §6.191 `tee`: the pair to `splice` that does not consume its source (item 312, LANDED 2026-11-16)

**Where it came from.** Item 310's census — libc's `__NR_*` minus `nr_x86_64.rs` — named four calls real programs make. `execveat` (310) and `ioprio_*` (311) are landed; this is the third and the cheapest, because `splice` was already …

_Anchors:_
- 3. **`vmsplice` (278)** remains undeclared and answers `ENOSYS` — the last of item

## §6.192 `vmsplice`: the direction the man page does not prepare you for (item 313, LANDED 2026-11-16)

**The last of item 310's four census calls**, and the one that finishes it: `execveat` (310), `ioprio_get`/`ioprio_set` (311), `tee` (312), `vmsplice` (313). Never declared, so the dispatch answered `ENOSYS`.

_Anchors:_
- performance shape (`docs/notes/` §10 territory), not a correctness one, and it

## §6.193 the legacy `eventfd(284)` and `inotify_init(253)`: not aliases of their modern twins (item 314, LANDED 2026-11-16)

**Where they came from.** Item 310's census again — but a second pass over it, because the first pass had skipped these two as "the modern call exists, so the legacy one is the same". That reading is wrong, and the measurement is why.

_Anchors:_
- disagrees with what was asked for, which is the §4.2 accept-and-drop shape
- §6.176 closed.
- The modern door **must** validate its word (measured in §6.176); the legacy one
- claim was about the program, not the kernel — the same shape §6.185 warned

## §6.194 the `pkey_*` trio: a refusal with a measurement behind it, and a pin that was broken before it (item 315, LANDED 2026-11-16)

**Found by walking the census again.** After items 310–314 landed five calls, the remaining plausible gaps were `pkey_alloc`/`pkey_free`/`pkey_mprotect` (330/331/329), `fspick`, the `landlock_*` and `lsm_*` families, and the `*xattrat` …

_Anchors:_
- the exact failure `AGENTS.md` §3.2 forbids. Linux itself runs these only under
- stage's own report is easy to read past — the same shape §6.183 recorded (a gap
- would call other calls on one of them, the defect §6.193's pin records.

## §6.195 `rt_tgsigqueueinfo`: the door that names one thread, and the pair that must agree (item 316, LANDED 2026-11-16)

**Found by walking the census for a sibling.** `rt_sigqueueinfo` (129) has been served for a long time; `rt_tgsigqueueinfo` (297) was never declared, so the dispatch answered `ENOSYS`. The pair is the whole point: the first names a …

_Anchors:_
- signal, which is exactly the class of defect §6.19x in this family keeps finding.

## §6.196 the legacy POSIX AIO family: a context handle, not a ring (item 317, LANDED 2026-11-16)

**What it is, and what it is not.** `io_setup`/`io_destroy`/`io_submit`/ `io_getevents` (206/207/209/208, plus `io_pgetevents` 333) are the interface Linux has had since 2.5 and that `io_uring` replaced. They are **not** the same thing and …

_Anchors:_
- refuses**, which `AGENTS.md` §3.2 names as the worst thing this codebase can
- **The scope is the synchronous subset** — the same one §6.32 records for
- **The handle-gone property is pinned because of §6.90's class.** `io_destroy`
- host build of the ring. That is the §1.6 shape: a `replace` that matched a
- refusal is this kernel's **named gap**, not a claim about Linux. A caller that
- 4. **The completions are never deferred**, so `io_submit` may block where Linux's

## §6.197 `getdents`: the directory reader one header byte from its twin (item 318, LANDED 2026-11-16)

**A sibling, not a leftover.** `getdents64` (217) has been served for a long time; `getdents` (78) was never declared, so a program built against an old glibc heard `ENOSYS`. Most of the census's remaining numbers are dead calls or whole …

_Anchors:_
- position, which is the same reason §6.196 shares its record copy with its own
- **This is the second time this session** (§6.193's item 314 records the first):

## §6.199 `cachestat`: a refusal because four of its five fields would be lies (item 320, LANDED 2026-11-16)

**The call, and why it looked implementable.** `cachestat(451)` reports what the page cache holds for a byte range of a file — `nr_cache`, `nr_dirty`, `nr_writeback`, `nr_evicted`, `nr_recently_evicted`. This kernel *does* have a cache, so …

_Anchors:_
- `nr_cache` and leave the other four zero. That is the failure `AGENTS.md` §3.2

## §6.200 a live mapping keeps its inode number, so a lazily-read page survives `unlink` (item 321, LANDED 2026-11-19)

§6.71a named the hole and §6.72 closed the half that a **descriptor** needs: a handle names an incarnation, and a recycled number makes the old handle answer `ESTALE`. The other half was never closed, because nothing in a host test could …

### The reported failure

The user ran `apk upgrade` in the guest and pressed `Ctrl+C` while it was replacing `libcrypto3`:

### The mechanism, measured in three probes

`` holds the three programs, each built twice (`gcc -static` for the Linux reference, `musl-gcc -static` for the guest):

_Anchors:_
- and the number must be **recycled**. Unlink alone leaves the bytes readable (that is §6.71a's
- §6.72 designed it to. Every piece was doing its documented job; the design simply never said that a

### The fix: a pin the mapping holds, and an orphan list underneath it

Linux answers this with the orphan list: the number and the blocks stay allocated while anything still refers to the inode. Two halves are needed here, and the split is forced by where the release runs.

_Anchors:_
- critical section, where parking is a stopped machine (§6.181). So it does no I/O: it decrements, and

### Pins

Host tests in `vfs::ext4::tests`:

### The user's own scenario, re-run on the fixed kernel

The report that started this section was not a probe: it was `apk upgrade` interrupted with `^C`, which segfaulted in `libcrypto.so.3` (the transcript above). That exact shape, re-run on the kernel carrying this fix and §6.202:

### The counterfactual the first re-run could not be

The re-run above was honest but incomplete: it showed the fixed kernel surviving, not that the same script kills the kernel before the fix. Two things had to be fixed before that comparison could be made.

_Anchors:_
- Both faults are the same shape as the report and as §6.200's probe: `error 14` = `0x14` = `P=0,

### What is left named rather than built

The orphan's **blocks** are freed by `free_blocks_of` when `drain_ready` runs, and `drain_ready` runs only from `alloc_inode`/`unlink`. A mapping that lives to the end of the mount (an `exec`'d `.so` kept open for the whole boot) therefore …

## §6.201 a page wholly past the end of a mapped file is `SIGBUS`, not zeros (item 322, LANDED 2026-11-19)

### The measurement that started it

`docs/notes/06-process-management.md` §6.71b's own follow-up note (`:5004`, `tail.c`, Linux 7.2.11) had recorded half of this and named the rest as "its own item": a page lying **wholly** past the end of a mapped file kills its reader with …

### What this kernel answered

`g.c`, statically linked with `musl-gcc` and run against the installed image's ext4 root:

_Anchors:_
- program, while zeros are an answer that looks like data — the failure mode §10.15's whole program is

### The fix, in two halves

An `Option<usize>` cannot carry the distinction, so both ends of the seam grew a third answer.

_Anchors:_
- (`§10.5`, `§6.181`). `resolve_anon_fault` turns `Claim::BeyondEnd` into `FaultAnswer::ObjectEnd`, and

### The pins

`user/tests/src/bin/mm/t-mmap-file-lazy.rs`, replacing the block whose comment used to say the `SIGBUS` shape "is its own item":

### The `memfd` half, landed 2026-12-17

- **A `memfd`'s page past its length** is `SIGBUS` too now, and the fault does
  not grow the object. Measured on Linux 7.3.6 (`p.c`/`q.c`): shared and
  private, read and write all raise `SIGBUS`/`BUS_ADRERR` (2), `fstat` still
  reads the length it had, and the first page inside the object keeps working.
  The wiring is `Inode::mmap_page_at` - the frame-backed twin of
  `FilePages::page_at` - which `Memfd` overrides so `MappedInode` can answer
  `BeyondEnd` without any caller learning a new type. The pin is
  `t-mmap-file-lazy`'s memfd section, and the counterfactual is its own pre-fix
  reading: `a write past a memfd's length is SIGBUS (child status 0x0)`.

## §6.202 the handle cache keeps one incarnation per number, not one per lifetime (item 323, LANDED 2026-11-19)

`Core::handle` mints the `Arc<Ext4Ino>` a fresh handle names, and it caches them keyed on `(ino, generation)` so that two descriptors naming one incarnation get the same `Arc` (which is what makes `Arc::ptr_eq` on two resolved inodes mean …

_Anchors:_
- that number out again (`alloc_inode`, `docs/notes/` §6.72), so each reuse is a *new* key. The growth
- (§6.200), so the two share a cause: the mount's memory is keyed on incarnations, and incarnations

### 6.121 `strace pwd` printed one line: three ptrace stop-shape defects, measured and fixed (2026-11-24, item 345)

A guest `strace pwd` printed

_Anchors:_
- 1. **`PTRACE_INTERRUPT` on an already-stopped tracee was deferred to the next

#### The same day, found through Python: `rt_sigaction`'s out-record was the *new* action (item 345)

A guest `python3` printed its banner, then never reached the prompt after a window-size change, and a `Ctrl+Z` that aborted it let the next run work. The task was **running**, not parked (`/proc/<pid>/syscall: running`, state `R`), so it …

## §6.203 `AT_MINSIGSTKSZ` was pinned through the libc's policy, not the kernel's rule (LANDED 2026-11-27)

**Symptom.** The 2026-11-27 x86_64 gate went red on `t-proc-auxv`:

_Anchors:_
- advertises - the two agree, which is the property §6.35's neighbour claimed and
- **The rule this is an instance of**, and it is AGENTS §3 rule 2 read from the
- that refuses something it promised. The same shape as §6.104 (a field answered
- from the common case) and §6.92 (a guard written from the source instead of

## §6.204 `clippy::large_unopt_stack_frames`: two false positives and one real finding (LANDED 2026-11-27)

The 2026-11-25 nightly (`1.102.0-nightly (6c709eb42 2026-11-25)`) added this lint, and the ratchet opened on a table recorded 2026-11-13 - so the gate failed on **three** findings in a tree that had not changed:

_Anchors:_
- with that reasoning on the line, per AGENTS §5's convention for a lint that is

## §6.200 the second machine's ESR classes reach their own rows: `BRK`/`UDF` at the trap (item 434, LANDED 2026-12-01)

Item 284 gave `el0_sync` an `ESR`→`FaultKind` map, but two classes with their own Linux arm64 rows still slipped through, and the payload table was one machine's. Measured by the pins on both arms:

## §6.205 `FUTEX_REQUEUE`: the call node's `Ctrl+D` blocks on (item 279, LANDED 2026-12-05)

### The observation

A node REPL in the guest would not exit on `Ctrl+D`; a second `Ctrl+C` then printed `mpos: futex op 0x3 -> ENOSYS`. `0x3` is `FUTEX_REQUEUE`, and node's exit path is a libuv condvar broadcast: it must hand the sleepers parked on the …

### Measured on Linux 7.2.14 before writing anything

The NULL row is the one that matters: **the private spelling never resolves the destination**, so a NULL `uaddr2` is not `EFAULT` (the moved sleepers become unreachable instead - the same shape the man page describes for a zero requeue …

### What landed

- `src/syscall/linux/nr_{x86_64,aarch64}.rs`: `FUTEX_REQUEUE_OP = 3`, `FUTEX_CMP_REQUEUE_OP = 4` (operation words, not the 456 syscall number). - `src/sched/futex.rs::requeue_any(source, target, nr_wake, nr_requeue)` reuses …

### What this does not do, named

`FUTEX_WAKE_OP` (5) and the two PI requeue ops (12/13) still answer `ENOSYS`.

## §6.206 two doors asked one question and answered it differently, and a cross-core child fell between them (item 342, LANDED 2026-12-07)

### The observation

The mask-only ladder's fourth full sweep reddened one program and nothing else: `t-forkcost`, whose child `fork`s and exits at once, answered `ECHILD` for a child it had just made. The program is the smallest thing that can ask: sixteen …

### The mechanism, and why one core could never see it

`handle_wait` asks two questions in two separate borrows of the task table: `take_retired_current` (look for the death record) and `is_child` (is this mine?). A child on another core can die **between** them, and the two doors then …

### What landed

- `src/sched/runtime/trace.rs::is_child` - the predicate is `waitable(t, id, parent, kind)`. - `src/syscall/linux/proc.rs::handle_wait` - the `WNOHANG` arm re-checks the record before `0`. - Pin `user/tests/src/bin/mm/t-forkcost.rs` …

### The rule

Two doors over one concept must give one answer. When a handler's verdict is assembled from two independent looks at a table two cores write, the *pair* is the measurement, not either look: name which one can miss and prove the other …

## §6.207 a frame that had already been taken was released again, and `retain` leaked its twin (item 343, LANDED 2026-12-07)

### The observation

Under mask-only placement the machine died with `double free of 0xbe668000 (frame 484607, state 1, order 0); an earlier release recorded itself at src/sched/runtime/child_mm.rs:246`, noticed on an application processor, after …

### The mechanism

`munmap_user` is two independent `with_table` borrows: `unmap_user` takes the frames out of the mapping, `release_user_frames` disowns and frees them. Between the two, the reaper can `take_frames` (`core::mem::take`) the whole list and …

### The second defect in the same function

`retain` was also wrong in the ordinary case. One frame can legitimately appear **twice** in a group's list - the same `memfd` page mapped at two addresses is two `own` calls and two reference counts - and `retain` deleted both entries …

### The instrument that made it readable

`pframe.rs`'s double-free panic names the history now (`and the last claim of it was taken at {}`, `crate::mm::own_history(phys)`), which is what pointed at `child_mm.rs:432` rather than at the mapping code that had been suspected. …

### Measured

A 41-program multi-threaded slice that had reproduced the panic ran 41/41 with zero panics, and the mask-only full sweep then read `PASS 380 programs, kunit 64 passed, 0 failed`, `EXIT=0` - its first fully green run …

_Anchors:_
- still blocked on the per-core kernel mapping and SIMD save state a stolen user task needs (§13.16).

### The rule

A `disown`/`take` that can find nothing must say so; a caller that frees unconditionally is a double free the moment another task may have taken the record first. And a `retain` over a list that may hold the same key twice is a leak - …

## §6.208 a released signal was offered as a stop a second time, and the event bit was lost (item 344, LANDED 2026-12-07)

### The observation

Mask-only sweep r6 reddened one program and nothing else: `t-ptrace-seize`'s `FAIL: and the group stop follows (sh=0x13)`. Everything around it passed, including `LISTEN of a group-stopped seized tracee is served (0)` - so the tracee …

### The mechanism

`trace_signal_stop` had no `passed_on` guard, and `fault_stop` - its mirror - had one. After the tracer `PTRACE_CONT`s naming `SIGSTOP`, `resume_traced_with` re-queues that signal and records the release in `trace.passed_on`. The very next …

### What landed

- `src/sched/runtime/trace.rs::trace_signal_stop` - a guard before the stop is built: if `trace.passed_on == Some(sig)`, the licence is **spent** (`passed_on = None`) and the function returns, leaving the signal to the delivery path. - The …

### Why the licence is spent, not merely read

`passed_on` is a one-shot permit: it says "this tracer has already answered for this signal". A reader that leaves it set swallows the *next* signal of the same number, which is the bug `fault_stop`'s own doc records (measured there …

### Measured

A five-program ptrace slice answered 5/5 with `ok: and the group stop follows (sh=0x8013)`, and the mask-only full sweep then read `PASS 380 programs, kunit 64 passed, 0 failed`, `EXIT=0` (`build/gate-a64-maskonly-r7.log`; §6.207's note …

### The rule

A guard written for one door must be written for its mirror in the same commit; two doors over one record that disagree is how a defect becomes a coin toss between cores. And when a guard's state is written by one core and read by another …

## §6.209 a pin asserted the machine, not the file, and the cross-check replaced the literal (item 345, LANDED 2026-12-07)

### `t-sysfs-cpu` asserted the machine, not the file

Its `/sys/devices/system/cpu/online` claim read `online == [0]`, written when this kernel ran one CPU. A mask-only lane with four cores online reddened it, and the file was right: `/proc/stat`'s aggregate `cpu ...` row had been parsed as a …

_Anchors:_
- cannot survive the machine it describes changing. That is the same rule §6.101 states for a procfs

## §6.210 a task made ready on another core's behalf has to wake that core (item 450, LANDED 2026-12-08)

### The reading: two cores asleep, each holding the other's work

`t-tlb-shared` hung in 3 of 6 boots. The instrument (§6.205's shape) published through atomics and printed only on core 0, and the decisive one is `apexit-8`: core 1's `FUTEX_WAIT` returned `rc=-1` after its full 2 s with `ms=0`; core 0's …

### The fix: the policy layer says who is ready, the runtime says who can run it

Recording it at the 25 `push_ready`/`wake` call sites would have been 25 chances to forget one, and the policy layer has no business naming cores. So `Scheduler` grew a `recently_ready: Vec<TaskId>` that **every** door which makes a task …

### Measured

`t-tlb-shared` on a four-core aarch64 lane (`MPOS_TEST_LANES=1 MPOS_CPUS=4`), one boot per row: before the fix, 3 of 6 boots hung; after it, **11 of 11 boots green** (r6-r16), `=== SUMMARY pass=1 fail=0`, `mpos-kunit: 64 passed, 0 failed` …

_Anchors:_
- named subset stages only the names it is given, which §6.209's predecessor recorded as
- §6.206's lesson). It leaves `gaps` with this change; the two remaining names
- (`docs/notes/` §6.78a): the reader thread spins so it never takes a context switch (a

## §6.211 three defects the mask-only placement rule exposed: a counter, a clock, a sample (items 451-453, LANDED 2026-12-08)

### What asked the question

Item 450 fixed one door into the four-core placement rule. Running the whole suite under the rule (`build/maskonly-copy.sh`: `may_run_on` answers the mask alone, Linux's own, instead of also requiring `home_core == this core`) then found …

### Defect 1: `nr_running` counted this core, and the scheduler is the machine's

`runnable_count()` read `t.cur()` - the core *asking* - beside `t.sched.ready_count()`. But `Table.sched` is one `Scheduler` per table and the table is the machine's, so the ready half was already machine-wide while the running half was …

### Defect 2: an application processor had no tick at all

`AP_TICK` was a boot switch, off by default, that only `steps::smp_preempt_probe` turned on; its comment said steady-state cores have nothing to preempt - true while every ordinary task was confined to the boot processor, false the moment …

### Defect 3: the load average sampled once per core, so four cores sampled four times as often

`loadavg::sample_tick` counts *calls*, not time (`SINCE_SAMPLE.fetch_add` then `store(0)`), and it ran from the tick handler - now on every core, so the five-second boundary became 1.25 s and the decay integral `calc_load` uses was …

### Measured, and two pins that moved with the premise

`build/fixB-r1-serial.log` - `t-iret`, `t-signal-trap-door`, `t-proc-syscall`, `t-rr-interval`: `=== SUMMARY pass=4 fail=0`, `mpos-kunit: 65 passed, 0 failed`. `build/tail-r1-serial.log` - the last 128 programs, the half that carried every …

## §6.212 `current()` answered from the per-processor block, and the block's address walked the LAPIC (item 454, LANDED 2026-12-08)

### What broke

`cargo xtask run --mode terminal` on x86_64 stopped booting: `MK: after init_interrupts` was the last line, then a `CPU Reset` and QEMU exiting `0`. Bisected to one hunk of §6.210's work - the one making `current()` read …

### The chain, and why it is an interrupt-context fault

`percpu::here()` addresses the block by `crate::hal::processor_id()`, and on x86_64 that was `lapic::hardware_id()`, whose first statement is `lapic::init()` - which lazily maps the LAPIC register page (`map_mmio_window(phys, 0x1000)`), an …

### The fix

`processor_id()` on x86_64 reads `CPUID.01H:EBX[31:24]` (`x86_64::apic_id()`, which `core_index()` now shares), the same number `hardware_id()` reports with no page to walk. The machine's own comment beside `core_index()` had already …

## §6.213 mask-only placement wedged a four-core boot (2026-12-08)

10 of 12 four-core boots hung, one died `#PF rbp-0x48` in `sleep_until`, every lane was one core; [archive](archive/landed-records.md), reason `may_run_on`'s comment.


## §6.214 `/proc/<pid>/stack` is served (2026-12-11)

### What was missing

The file had no node at all: `/proc/<pid>/stack` and `/proc/<pid>/task/<tid>/stack` both returned
`ENOENT` because this kernel keeps no frame-pointer chain on aarch64 and had no reader for the one
the x86_64 build does keep. The ROADMAP named it a gap rather than a promise; `t-proc-stack`
exists now and makes it a promise.

### What it serves

`/proc/<pid>/stack` and `/proc/<pid>/task/<tid>/stack` are generated files, `0400`, behind the same
`ptrace_may_access` rule `maps`/`smaps` use (`crate::sched::may_inspect`). The body is the words in
the task's own kernel-stack range that fall inside `kernel_sections().text` - the same reading the
aarch64 fault report's `walked_stack` uses - printed one per line as `[<0>] 0x...`. There are no
symbols in the image to name, so a raw address is the honest frame; a data word that happens to
point into the text range can appear as one frame, which the fault report accepts for the same
reason. A zombie's and a reaped task's stack is absent, so the read is `ENOENT`, like
`try_get_task_stack` failing on Linux.

The table lock is held across the stack scan so a concurrent reap cannot return the range to the
frame allocator under the reader; up to 64 candidate addresses are collected under the lock and
formatted after it.

### Measured

`t-proc-stack`: `/proc/self/stack` reads 64 `[<0>]` lines on aarch64 (the syscall path's return
addresses), is mode `0400`, a parent reads a blocked child's stack through the ptrace rule (21
frames), and an unreaped zombie's read is `ENOENT`. Full `cargo xtask test` green both arms:
x86_64 370 programs `kunit 450/0`, aarch64 369 programs `kunit 426/0`.

## §6.215 `exit_robust_list` is six answers, not one: an owner comparison, a kept `WAITERS`, and a wake (2026-12-18)

### What the first walk got wrong

`walk_robust_list` (2026-12-17) marked **every** word with owner bits set
`FUTEX_OWNER_DIED` and woke nobody, taking §6.201's single no-waiter reading as
the whole contract. All three of the differences below are visible to a libc.

### Measured first (`death_matrix.c`, Linux 7.3.6, six cases)

| the word when the thread dies | Linux's answer |
|---|---|
| owner = this thread, no waiters | `0x40000000` |
| owner = this thread, `WAITERS` set | `0xc0000000` - the bit is **kept** - and one waiter is woken |
| owner = another live thread | **unchanged**, no wake |
| owner = 0, `WAITERS` set, **pending** | **unchanged**, one waiter woken (an unlock in flight) |
| owner = 0, `WAITERS` set, **listed** | **unchanged**, no wake |
| owner = 0, no waiters | **unchanged** |

Two corollaries the probe settled rather than the man page:

* **An empty circle is `list.next == &head->list`, not zero.** With a zero there,
  Linux's walk dereferences NULL and never reaches `list_op_pending`, so the
  pending row's waiter is not woken. The first version of the guest pin failed
  on this - `D: the waiter parked on an ownerless word` - and it was the *pin*
  that was wrong, which the probe's own ordering had hidden.
* **`list_op_pending` is walked even when the circle is empty.** The first walk
  returned early on `first == head`; that is the mid-insert shape a waiter is
  most exposed to.

### A fourth difference, found while writing the fix: the head is per-thread

`set_robust_list` stored the head on the group's `Mm`, which threads share by
`Arc` - so a second thread's registration **overwrote** the first's. The first
thread out then walked the survivor's list: the survivor's live lock was marked
`FUTEX_OWNER_DIED` (its next taker told a death that never happened) while the
dying thread's own lock kept naming a dead tid. The field moved to `Task`
(`robust_head`), beside `clear_tid` for the identical reason, and the exit walk
reads the dying task's own. Counterfactual (the field put back on `Mm`): case
A's word reads `0x13` - the dead tid, no `OWNER_DIED` - and the lane then hangs
to its 120 s timeout, because the *first* thread to register is the one whose
head is lost.

### The fix

`futex::robust_death(&RobustWord, tid)` states the table once, so the exit path
cannot decide per site, and `walk_robust_list` returns `(address, value,
pending)` instead of a bare address list - it no longer filters by "non-zero",
because the filter is wrong. The exit path collects the stores and the wakes,
writes each word, and wakes **after** the writes so a freed sleeper reads the
marked word rather than the one it expected.

The tid compared against the owner bits is the dying **thread's own** number
(`pid_ns.number_of(id)`, asked directly: `sched::pid_number_of` takes the table
lock `release_exited` already holds), not the group leader's - a worker's lock
would otherwise be classified as another task's and skipped.

### Pins

* host, deterministic: `a_robust_death_decides_by_the_words_owner_and_its_waiters`
  (the six rows) and `a_robust_walk_answers_the_circle_and_the_pending_entry`
  (the layout, including the empty-circle-with-pending shape the first version
  could not return).
* guest, `t-robust-list`, **nine claims**: the registration pair, the six rows
  (A-D) and the two-thread pair (E). Nine of nine green on the host Linux and on
  **both machines**. Counterfactuals: the old single-rule death reddens the
  `WAITERS` row with `left: (Some(1073741824), false)` = `0x40000000` against
  `right: 0xC0000000`; the group-wide head reddens A (`0x13`) and hangs the lane.

### A gate that was keyed to a line number

The tick-deadline gate exempted two sites by `(file, line)`, so adding forty
lines to `task.rs` turned it red on a line nobody had touched. The exemption is
now a word at the site (`itimer-wall-clock-deadline`), which is what a gate's
allowance should always be: the reason travels with the code.

Gate: the x86_64 arm `PASS 391 programs, 6 lanes, kunit 528/0`, and the pin alone
`PASS 1 programs, 1 lanes, kunit 88/0` there and `84/0` on aarch64; host
`1806/0`; clippy within the ratchet; depgraph `8/8` pairs unmoved; both fmt
workspaces clean.

## §6.216 A failed page read is `SIGBUS`, and the `si_code` this tree had assumed was wrong (2026-12-18)

BUG-001. `docs/BUGS.md` carried the row as "a mapped page whose `read_at` fails ends
as `SIGSEGV`, where Linux sends `SIGBUS` with `BUS_OBJERR`", and the source comment
explained why the fix was not made: `BeyondEnd`'s `si_code` is `BUS_ADRERR`, so
folding the I/O case into it would be a second, wrong signal, and a third kind
would have to be invented.

**Both halves of that argument were wrong, and the measurement is what said so.**

#### The instrument

`docs/notes/probes/probe-sigbus-eio.c` - a FUSE filesystem, because FUSE is the one
way an unprivileged process can make the read of a *mapped* page fail on demand. It
serves a three-page file whose first two pages read and whose third answers `EIO`, so
the fault happens on a page **inside** the object. That distinction cost two drafts:
a short read at a page boundary reads as end-of-file, and the first and second drafts
measured a `BUS_ADRERR` that was really a past-EOF fault (the fixture's size is
`3 * PAGE` and the failing page starts at `2 * PAGE`; a mount that answered a straddling
request short turned the third page's fault into "no such page").

Two smaller traps, both worth writing down because both cost a cycle:

* `fuse_main` was handed `argc = 6` for a five-entry `argv`, so it read past the array and
  the daemon died with `Segmentation fault` before mounting. The probe now diagnoses
  an early-exit child rather than waiting out its timeout in silence.
* `mke2fs`'s `-O` list and a relative mountpoint: FUSE wants an absolute one, and the
  probe converts rather than leaving `fusermount3` to refuse.

Needs: `libfuse3`, a writable `/dev/fuse` (this host has it `crw-rw-rw-`), `fusermount3`
setuid. No root.

#### The measurement, Linux 7.3.6

| subject | signal | `si_code` | `si_addr` |
|---|---|---|---|
| A. `MAP_PRIVATE`, read | `SIGBUS` (7) | **2** (`BUS_ADRERR`) | the faulting page |
| B. `MAP_PRIVATE`, write | `SIGBUS` (7) | **2** (`BUS_ADRERR`) | the faulting page |
| C. `MAP_SHARED`, read | `SIGBUS` (7) | **2** (`BUS_ADRERR`) | the faulting page |
| D. a page that reads fine | no fault (value `0`) | - | - |

So the failing read is `SIGBUS` **and** `BUS_ADRERR`: exactly the record a page past
the object's end gets. `BUS_OBJERR` (3) is real in Linux's headers and is **not**
what a failed page read produces. The subject D row is in the probe so a record
from A-C cannot be read as "a fault that always happens".

#### The code

* `mm::vma::PageFetch::ReadFailed` - the fourth answer, and the one the old comment
  argued against on a false premise.
* `mm::vma::classify_read(Result<usize, E>) -> PageRead` - the *decision* of which fact
  a read produced, lifted out of the frame-filling loop. The lift is the design fix:
  `FilePages::page_at` spends `alloc_user_frame`, which is bare-metal only, so an
  in-place decision had no host test - which is how the failed read stayed mis-answered.
  `mm::vma` is host-compiled, so the one place that decides what a `0` and an `Err`
  mean now has one.
* `FaultKind::ReadFailed` in `crates/vm`, routed to `SIGBUS`/`BUS_ADRERR` beside
  `ObjectEnd` in `sched::signal`. It stays a **distinct** kind even though the record
  is the same: one fact is "the object is shorter than the page" and the other is
  "the object is damaged", and if a future `si_code` separates them there is one place
  to change.
* `hal::kernel::FaultAnswer::ReadFailed`, carried through both ports' fault paths. At
  EL1 on aarch64 there is no process to signal, so the new answer joins `ObjectEnd`
  in the kernel-fault report.

#### Pins

* host, deterministic: `a_failed_read_is_the_bus_error_and_a_short_one_is_not`
  (`mm::vma`) - `Ok(n)` is progress, `Ok(0)` is a legal short body (no fault), and
  `Err` is `Failed`. Counterfactual (fold `Err` into `Short`): red, `left: Short`.
* host, deterministic: `a_failed_page_read_is_the_same_bus_error_as_a_page_past_the_end`
  (`sched::signal`) - both kinds answer `SIGBUS`/`BUS_ADRERR` at the faulting address, and
  the kinds stay distinct. Counterfactual (route `ReadFailed` back to `Page`):
  `left: 11` (`SIGSEGV`) against `right: 7` (`SIGBUS`).
* guest reach: this kernel's only frame-backed mapping sources are `Memfd` (`BeyondEnd`,
  BUG-103) and the file-backed `FilePages`; a guest cannot make an ext4 page read
  fail without a damaged medium, which is why the measurement is a host FUSE probe
  and the pins are the two decisions above. **Named residual**: no guest program
  reconstructs "a page in the middle of a mapped file whose read answers EIO", so the
  signal a *booted* machine delivers for `ReadFailed` is traced, not pinned by a
  program.

#### Also this round

* `BUG-023` - the inline tail writer's test read its image from an env var, so the
  default gate never built one. It now builds its own `mke2fs -O inline_data,metadata_csum`
  image and adds `e2fsck -fn` as a third claim. Counterfactual (one bit flipped in the restamped
  inode checksum): the remount refuses the record (`v30: Unclean`) and `e2fsck` reports
  errors - both red.
* `BUG-002` - `get_robust_list` resolved its pid through the scheduler and read the
  per-task head (BUG-105's `Task.robust_head`); pin `t-robust-list` case F.
* `a_resident_block_is_copied_not_planned` took `sched::test_lock`: its claim is a *difference*
  of the process-global `RUN_PLANS` counter, and the new self-fixturing ext4 test
  plans runs in parallel with it. Measured before the lock: red once in three whole host
  runs; after it, three in three green.

## §6.217 Two "named gaps" were not gaps, and one was a wrong number (2026-12-18)

`docs/BUGS.md` round 3 named three rows that were to share one per-page
cost/state record: `BUG-005` (`majflt` always `0`), `BUG-015` (`statm`'s
`dirty` and `smaps`' dirty lines print `0`), and `BUG-014` (`pagemap`'s
soft-dirty bit is always set). A probe was written before any code
(`docs/notes/probes/probe-page-books.c`, Linux 7.3.6) and it settled all
three - two of them in the direction of *the tree being right and the row
being wrong*.

### What the host answers

| Question | Measured on 7.3.6 |
|---|---|
| `statm`'s field 7, `dirty`, with 1 024 anonymous pages written | **`0`** - before, during, after |
| the same, with 1 024 pages written through a **shared file** mapping | **`0`** |
| the same, with 1 024 pages written through a **private CoW** file mapping | **`0`** |
| `statm`'s field 5, `library` | `0` at every step |
| `majflt`, a page the cache already holds | **does not move** (minor moves by 1) |
| `majflt`, a page read from the device | **moves by 1**; a re-touch of the same page later is minor again |
| soft-dirty after `clear_refs` `4` | cleared; a later **write** sets it, a later **read** does not |

The `majflt` rows were taken with `posix_fadvise(DONTNEED)` rather than
`drop_caches` (which needs privilege a probe cannot have), and the pairing is
what makes the reading a measurement rather than a guess: the same page, the
same mapping, one fault from the device and one from the cache, one major and
one minor.

### What this changes about the rows

* **`BUG-015` is not a missing book - the prose was wrong.** `dirty` reading
  `0` is Linux's answer on a host with no swap and no writeback pressure; a
  kernel that *counted* it would disagree with the reference. The doc comment
  above `statm_line` called it "a named gap - no dirty-page book exists", which
  is a statement about this tree presented as a statement about a promise. It
  is corrected; the field stays `0`, and now for the measured reason.
* **`BUG-015`'s `smaps` half is real, and it is a wrong number, not a zero.**
  Linux's `smaps` splits a range's resident pages into `Shared_Clean`,
  `Shared_Dirty`, `Private_Clean` and `Private_Dirty`; this kernel printed
  `Private_Dirty: <rss>` for every range and `0` for the rest - measured on
  the host, a read-in shared library page is `Shared_Clean: 172 kB,
  Private_Dirty: 0`, where this tree would print `Private_Dirty: 172 kB`. That
  is the same class as the `statm` `data` field §6.103 fixed: a plausible
  number answering a different question. It is left open as its own row
  (`BUG-110`), because closing it needs the *dirty* half (which page was
  written) and the shared/private split at per-page granularity.
* **`BUG-014` is real and has a mechanism**: `pagemap_entry` sets
  `PAGEMAP_SOFT_DIRTY` unconditionally for every page inside a VMA, and there
  is no `clear_refs` node at all in the tree, so the "accepted and no bit
  moved" premise of the row was wrong too - a write to it is `ENOENT` because
  the file does not exist. Closing it needs a per-page write-record (which is
  exactly what the `smaps` split above needs too), plus the node.
* **`BUG-005` is real**: a page filled from the device and one served from the
  block cache are different faults on Linux, and this tree counts both as
  minor because `MappedObject::page_at` answers only "here is a frame". Its
  mechanism is the same missing per-page cost record.

### The rule

*A "named gap" is a claim about a promise, and it has to be measured like one.*

Three rows in the registry said "we do not serve X" and one of them was a
statement about a promise that the reference host does not make either - so
the tree was right and the row was the defect. The fix for that kind of row
is a probe and a corrected sentence, not a feature: writing the feature would
have made this kernel *diverge* from Linux while looking more complete.

### §6.217's follow-up: a major fault needs a device, and the fixture has to prove it

`BUG-005`'s pin (`t-stat-faults`) states the claim on the arm that can *fail* -
a file on a filesystem with a device behind it - and the first two drafts of
that fixture each measured the wrong thing, which is why the preconditions are
asserted rather than assumed:

* **A warm cache cannot produce a major fault.** The first draft faulted a page
  this program had just written; the page was resident, the fill was a copy, and
  the reference host counted a *minor* fault. The fixture now drops the page
  with `POSIX_FADV_DONTNEED` and **proves** the drop with `mincore`, which is
  the only caller-side way to ask "is this page resident now?" - and on a tmpfs
  root the advice answers 0 and evicts nothing, which `mincore` reports as
  resident and the fixture now reads as "the precondition did not hold".
* **A ramfs/tmpfs root has no device.** The guest's first machine boots with a
  ramfs as its root, so the only fault any file page of it can take is a
  *minor* one; asserting a major fault there would fail a machine that is
  right. The fixture asks the file's own `st_dev`: measured on a current host,
  a tmpfs file answers `0:53` and a disk file `259:6`, and **major 0 is Linux's
  spelling of "no device"**. A `/proc/mounts` search for `ramfs` was the first
  attempt and answered `false` on the guest for a root that *is* a ramfs -
  the mount line is the archive's `rootfs`, not the word the fixture looked
  for.
* **The reference host cannot prove the kernel.** A counterfactual that made
  `fill_cost` answer `Minor` for every block left the host arm green, because
  the host arm measures **Linux**, not this kernel - the claim is a statement
  about the guest, and the counterfactual belongs there. Stated so a reader
  does not mistake a green host line for a proof of the tree's own code.

### What the guest measured, and what is still not covered

On the x86_64 guest (ext4 root, a device behind it) the claim reads
`majflt 0 -> 1, minflt +1`: one cold fill charged to the major book, the
re-touch after it charged minor. The ramfs arm states the zero it supports
(`no major fault without the preconditions`) rather than a claim about a
device it does not have.

Still not covered: a **page cache** (so a page of a *frame-backed* object -
`memfd`, dma-buf, the framebuffer - has no device behind its fill and is
always minor, which matches Linux because those objects live in memory too),
and a ramfs root's own file pages, which are copied rather than fetched.

### §6.218 BUG-005 closed: the fill cost travels with the frame, and the books are two

**The mechanism.** `MappedObject::page_at` answered a bare frame, so the fault
path could not tell a fill that took a device read from one that found the
block in the cache - every fault was charged `minflt`, and `majflt`/`cmajflt`
were two literals. The fix is a value at the seam rather than a guess at the
charge: `PageFetch::Frame` now carries a `mm::vma::Fill` (`Minor`/`Major`),
the **inode** decides it (`Inode::fill_cost`, answering the ext4 block cache's
own `block_resident`), and `child_mm::finish_adopt` decides what it means.
`Inode::fill_cost` is asked **before** the read, which is load-bearing: after
it every block is resident by construction and the question would answer
`Minor` for every page.

**Two books, one charge.** `finish_adopt` returns an `Adopted { answer,
charge }` rather than writing the books itself, because the charge belongs to
**both** Linux books - the group's (`/proc/<pid>/stat` field 10/12) and the
faulting thread's (`task/<tid>/stat`) - and the thread half needs the task
table, which the decision must not (two `kunit` cases drive it with an `Mm`
and nothing else). One `charge_fault(t, mm, fill)` writes both, so a path
cannot charge the group and forget the thread: the file-mapping arm did
exactly that in the first draft, and the guest's pre-existing control claim
(`a one-thread process's two spellings are the same book`) read
`Some(121) / Some(18)` to say so.

**What the guest measured** (aarch64, the arm whose root has a device behind
it - x86_64's sweep root is the ramfs archive):

```text
this program's own image came off a device, and its fills are major (Some(43))
a fill the cache already holds is minor, and the major book does not move
  (majflt Some(43) -> Some(43), minflt Some(305) -> Some(309), read true)
fields 12 and 13 are numbers (Some(42), Some(1))
RUSAGE_CHILDREN's ru_majflt is the same book as cmajflt (Some(1), Some(1))
```

The two counterfactuals were run on that arm and each reddens **exactly one**
of the two claims, in opposite directions - which is what makes them a statement
about `fill_cost` rather than about fault counting:

```text
fill_cost => Minor for every block:
  FAIL: this program's own image came off a device, and its fills are major (Some(0))
  ok:   a fill the cache already holds is minor ... (majflt 0 -> 0)

fill_cost => Major for every block:
  ok:   this program's own image came off a device, and its fills are major (Some(48))
  FAIL: a fill the cache already holds is minor ... (majflt 48 -> 50)
```

**The fixture's premise had to change, and the reason is a divergence.** The
first draft tried to *prove* a page cold with `POSIX_FADV_DONTNEED` plus
`mincore`, the way the reference host allows. On this kernel that proof is
vacuous: `mincore` answers the **mapping's page table**, not a file cache
(there is none), so a never-touched file page reads "not resident"
unconditionally. Measured on Linux 7.3.6 with `probe-mincore.c`: a fresh
mapping of a *cached* file reads `vec=1`, after `DONTNEED` `0`, after a touch
`1` again - Linux is answering the cache. So no caller here can prove a page
cold, and the claim was restated as the two facts the machine supports: a
fill the cache holds is minor, and this program's own image fills (nothing
cached them) are major on a device-backed root. The divergence is
`docs/BUGS.md` BUG-111.

**Named remainder.** A page of a frame-backed object (`memfd`, dma-buf, the
framebuffer) is always `Minor`, which matches Linux because those objects live
in memory; a ramfs/tmpfs root can only produce minor faults, and the fixture
states the zero that root supports instead of asserting a device it does not
have.
