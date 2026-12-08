# Landed records moved out of the notes

Two sections whose own pins and comments carry the lesson, and which no other
document cites: they were archived to keep `docs/` inside the budget the gate
measures (`xtask/src/gates.rs`'s `DOC_TOTAL_CEILING`). The numbering is kept, so
an old `§N.M` pointer still names its exact place.

## §3.122 An indexed directory's listing is published in cookie order — a readdir loop that never ended

Reported from the guest: python never reached its REPL, and `strace` showed
`getdents64(3, 0x7e000e086258 /* 60 entries */, 2048) = 2032` repeated for
ever. The syscall was not looping on its own: `handle_getdents64` looks its
place up with `entries.partition_point(|(at, _, _)| *at < start)` and chains the
returned `d_off` from `entries[idx + 1]`, which is only correct when that list
**ascends by cookie**. `Core::dir_entries_positioned` collects an indexed
directory's leaves in the order the index names them — hash order — while the
cookies it builds are block offsets, so the list arrived unsorted, `first` stayed
`0`, and the same sixty records and 2032 bytes came back on every call. Linear
directories were never affected (blocks are walked in logical order).

Measured on the 3 000-name htree image `debugfs htree_dump` describes: its root
names 58 leaves; swapping the first two children makes the walk order differ from
block order, and the unsorted list then chains `d_off` backwards, so a caller
that steps from each record's cookie to its successor's reads the first record
again instead of advancing. The fix is one place,
`dir::in_cookie_order`, applied at **both** exits of `dir_entries_positioned`
(the index branch and the linear branch, so a hole or a future walk order cannot
pass an unsorted list on).

**Pins.** `vfs::ext4::dir::tests::a_listing_is_published_in_cookie_order` (host,
always run) feeds a hash-ordered list and asserts ascending cookies plus a
`getdents64`-shaped walk that ends in exactly `len` records; the env-gated
`vfs::ext4::tests::two_out_of_order_leaves_are_still_listed_in_cookie_order`
does the same against the real image with two leaves pulled out of block order
(red without the fix: `cookies must ascend, the walk order is 58`);
`t-getdents64` builds a 300-file directory and walks it with a **2048-byte**
buffer — python's shape — asserting the loop ends and every name is handed back
exactly once (`.`/`..` are real entries on ext4 and are excluded by name).

**Named.** `handle_getdents64` still writes the record's ordinal `+ 1` in
`d_ino` rather than the entry's inode number; python reads only `d_name`, so it
is left as a separate item.

## §6.83 A test fixture's lifetime is its parent's, not a clock (LANDED 2026-11-04)

`t-proc-access` starts two processes it holds for the length of the program: one whose
`/proc` entry it reads, and one that `setuid(65534)`s itself so the entry names `nobody`.
Both used to `std::thread::sleep(120 s)` and the program's own budget in
`assets/configs/tests.toml` is `timeout = 120`, so the fixture and the budget expired at
the same instant. On a busy lane the machine then answered `FAIL:  and the dropped
process's entry still names it` — the fixture had exited between two of the program's own
steps, which is what the program's comment had already recorded once before
(`docs/notes/07-device-drivers.md` §7.9p raised the fixtures from 20 s to 120 s for exactly
that reason; the budget had caught up with them since).

A duration is a guess about how long the parent will take. The parent knows, so the
fixture waits for the parent to let it go instead: `fn wait_while_the_parent_holds_it()`
reads one byte from fd 0 until the read answers `<= 0`, the two spawns take
`.stdin(Stdio::piped())`, and the program drops both write ends where it used to finish —
so the fixtures cannot outlive the steps they exist for, whatever the lane's load.

The shape took three tries, and the failures are the lesson: a `libc::pipe` +
`Stdio::from_raw_fd` version handed the *same* descriptor to the second spawn, which got
`Os { code: 9, message: "Bad file descriptor" }` because `Stdio` takes ownership, and
`libc::dup`-ing the first read end answered `assertion failed: second_read_end >= 0`.
`Stdio::piped()` is the shape; the second read end comes from the second spawn's own pipe.

The claim now also carries its evidence: the message prints the entry's
`(uid, gid)` as the kernel answers it (`Ok((65534, 65534))` on the machine), so the next
red says *which* way it was wrong instead of only that it was. Under `MPOS_ON_HOST=1`
the fixture cannot drop to `nobody` (a host run is not root), so the claim asserts the
entry exists and names the invoking user's ids — the machine's own form is the one the
gate exercises.

## §6.198 `kcmp`: comparing two processes' resources by identity (item 319, LANDED 2026-11-16)

**What it is for.** `kcmp(312)` answers "is this the *same* kernel object in both
processes". Its callers are checkpoint/restore tools — what `criu` needs to know
before it can decide whether a descriptor is shared or merely duplicated — and no
other door answers that question. It was undeclared, so the dispatch answered
`ENOSYS`.

**The answer shape is the first thing to measure, because it inverts the house
convention.** A successful `kcmp` returns the comparison of two kernel pointers:

| value | meaning |
|---|---|
| `0` | **equal** |
| `1` | the first pointer is lower |
| `2` | the second pointer is lower |
| `3` | equal but distinct |

So **`0` here does not mean success** — it means equal — which is the opposite of
every other call in this interface, and `1`/`2` both mean *not equal*, with which
one depending on address order and therefore **not being a contract**. The pin
asserts equality or inequality and never a specific value; a first draft asserted
`2` and failed on the host, where the address order differs from the guest's run.
That is the same lesson §6.170 records for a comparison whose *direction* is the
implicit part.

**Measured, Linux 7.3.4** (`kcmp.c/kcmp2.c/kcmp3.c`):

| type | compares | measured |
|---|---|---|
| `KCMP_FILE` (0) | two descriptors' **open file descriptions** | one fd `0`; `dup`'d fds `0`; two `open`s **not equal** |
| `KCMP_VM` (1) | address space | self/self `0`; across `fork` **not equal** |
| `KCMP_FILES` (2) | descriptor table | self/self `0`; a descriptor inherited across `fork` is still the same open file |
| `KCMP_FS` (3) | cwd/root/umask | self/self `0`; across `fork` **not equal** |
| `KCMP_SIGHAND` (4) | handler table | self/self `0`; across `fork` **not equal** |
| `KCMP_IO` (5) | I/O context | self/self `0` |
| `KCMP_SYSVSEM` (6) | semaphore-undo state | **served** — self/self `0` for any index |
| `KCMP_EPOLL_TFD` (7) | an epoll slot | `idx` is a **pointer**; `NULL` is `EFAULT` |

Refusals, all measured: an unallocated descriptor is `EBADF`, a type at or past
`KCMP_TYPES` (`8`) is `EINVAL`, and a pid naming nothing is `ESRCH` — **including
`0`**, which is not "the caller" here the way it is at `kill`.

**Two corrections the measurement made, and they are the section's point.**

1. **`KCMP_SYSVSEM` is served, not refused.** A draft treated types 6 and 7
   together as "shapes this door cannot read". `6` is not a shape problem at all:
   a task's semaphore-undo state belongs to its **group**, so two lookups in one
   group are one object whatever the index — measured, self/self is `0` for
   indices 0, 1 and 2.
2. **`KCMP_EPOLL_TFD` refuses on its *argument*, not on its type.** Its `idx` is a
   pointer to a `struct epoll_slot`, so a `NULL` one is Linux's own **`EFAULT`**,
   not `EINVAL`. This door does not import that struct, so a non-`NULL` pointer is
   `EINVAL` — a named gap in the shape rather than a claim that the type is
   unknown.

**The implementation reuses what the kernel already has.** `Arc::as_ptr` on `File`
is **exactly** the identity `KCMP_FILE` asks about — `dup` puts one `Arc` in two
slots and two `open`s put two — so no new identity notion was invented. The four
group-owned types ask the group's identity, which is what `fork` changing them
means. Two accessors were added (`fds_of`, `group_identity`) carrying the
**identity** rather than a bool, because a bool would lose the distinction
`KCMP_FILES` is asked for — the same reason `tee` returns a count and not `OK`.

**Gate, and five findings all mine.** The eight-way match had an unreachable `_`
arm (the runtime guard refusing `kind >= KCMP_TYPES` is invisible to the
compiler's exhaustiveness check, which then demands an arm that is dead — the
resolution is an arm the compiler can reach, with the comment saying why). And
**`KCMP_SYSVSEM` was matched as a variable** because its `const` was missing from
the function's constant block: `non_snake_case` fired on a pattern that read as a
normal catch-all, which is precisely the class the ratchet exists to catch — a
match arm that silently binds everything.

`build/gate-item319b.log`, `GATE_EXIT=0`, both arms in one run: stage 1 **1341**
host tests 0 failed; stage 2 **333** on x86_64 and **329** on aarch64 — both up
one — `mpos-kunit 42 passed, 0 failed` per arm; clippy ratchet unchanged at
`162/168/393/272/3/1`; both workspaces formatted.

**What this does not do, named.**

1. **`KCMP_EPOLL_TFD` is not served.** Its `idx` is a `struct epoll_slot`
   (a target fd plus a file descriptor of the epoll instance), and this door does
   not import it; a `NULL` slot gets Linux's `EFAULT` and a real one gets
   `EINVAL`. Serving it needs the epoll instance's target table, which the epoll
   module owns.
2. **`KCMP_SYSVSEM` answers the group's identity for every index**, because this
   kernel keeps no per-index undo records. Linux's answer for a *shared* semaphore
   set is the same, and a pair of processes with different undo lists is a shape
   this kernel cannot make (it has no per-task semadj list), so the approximation
   is exact for every pair that exists here — but it is an approximation in
   principle and is recorded rather than hidden.
3. **The permission check is `may_inspect`**, this kernel's `ptrace_may_access`.
   Measured on Linux, a stranger's process without `CAP_SYS_PTRACE` is `EPERM`;
   the pin does not exercise that path because the payload cannot become a second
   user without dropping privileges for the rest of the lane.

## §6.213 the mask-only placement rule wedged a four-core session boot (fixed 2026-12-08)

`cargo xtask run --mode terminal` (x86_64, four cores) hung intermittently just after
`MPOS_SWITCH_ROOT_OK`, where the disk's `switch_root` execs busybox `init`.

**Counterfactual**, boots reaching `mpos login:`, same tree otherwise: staged `home_core` 10/10;
mask-only for user tasks only 8/8; for kernel tasks only 6/6; **full mask-only 2/12**. Both
half-rules are green and the full one is not, so the wedge needs **a kernel task and a user task
each roaming**.

**The wedge.** A stalled boot: three cores in `sti; hlt`, one in the HPET read, `TABLE_OWNER == 0`
(no lock deadlock), ready queue **empty**, and `pid 1 /sbin/switch_root park 4
(block_until_uninterruptible) syscall 165` - `mount(2)`, parked in the virtio-blk completion wait
(`src/drivers/virtio/blk.rs:227`) with nothing left to deliver the wake. A second boot died with a
kernel `#PF at rbp-0x48` inside `sleep_until` (`task.rs:4496`, `rbp = 0`), the same rule's second
face on the path `xhci::poll_task -> sleep_ticks -> sleep_until`.

**Why the gate missed it.** Every sweep lane was pinned to one core while `run` boots four.

**Fixes.** (1) `may_run_on` is `home_core` again, its doc comment rewritten (it had claimed the
mask-only rule was the goal while answering `home_core`). (2) `lane_cpus` boots lane 0 at four
cores - the machine `run` boots - and every other lane at one, both arms; the pin is
`only_the_first_lane_boots_a_multi_core_machine`. (3) Console writes hold a leaf `SpinLock` inside
`write_bytes`, because `record`'s `critical_section` masks only this core: two cores interleaved
bytes (`console mux: svhiertlilos- gopnu ...`, banner and a virtio-gpu line sharing one line). (4)
The two `smp` cases that need a second core now print and pass on a one-core machine, following
`every_started_core_ran_the_work_it_owned`'s precedent - booting four cores had revealed they were
failing on every one-core lane.

**Still open, named.** Re-breaking the rule kept `t-tlb-shared` green on the four-core lane: the test
kernel reaches its payload through the throwaway initramfs and never runs the disk's `switch_root`,
so the lane is necessary and not sufficient - this wedge lives on the disk-root boot path. The x86
broadcast flush stays open (`flush_if_active` asks only this core's `CR3`; a per-core ledger plus
reload did **not** fix this wedge - 8/8 still hung - so TLB staleness is separate), and so do per-core
run queues.
