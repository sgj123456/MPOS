# §3 Phase 3: Filesystem Enhancements (Medium Priority)

Part of the split `docs/notes/` evidence library — routing for every `§N.M` pointer is in
[index.md](index.md). Section numbers are unchanged from the original `NOTES.md`.

## Phase 3: Filesystem Enhancements (Medium Priority)

### 3.1 Hard Links — **DONE**

`linkat` creates a real second name (ext4 adds a dirent and bumps `i_links_count`; ramfs shares the `Arc<dyn Inode>`), `unlink` decrements and frees only at zero, and `stat`/`statx` now report the true `st_nlink` (ext4 via …

### 3.2 File Locking (fcntl F_SETLK) — **DONE**

POSIX record locks are real: a global table keyed by `(dev, ino)`, each entry `{owner, pid, class, kind, [start,end), ofd}`, in `src/vfs/locks.rs` (the range math, conflict rule and split-on-relock are host-tested). Both lock families live …

_Anchors:_
- Linux's since 2026-10-16 (§15.16 carried the divergence and its measurement

### 3.3 File Timestamps — **DONE** (ext4; ramfs legacy calls remain)

`utimensat`/`futimens` now store the access and modification clocks on ext4 (`Inode::set_times`), stamping `ctime` to the current time as the metadata change it is; `stat`/`statx` report the three clocks separately (ext4 keeps …

### 3.4 Permission and Ownership Model — **DONE** (fully Linux-aligned)

`chmod`/`chown` store real values and every access path enforces Linux's model: - ext4 persists `i_uid`/`i_gid`/`i_mode` (read into `Inode::mode`/`owner`, written by `set_owner`/`set_mode`); ramfs keeps them in memory. - `stat`/`fstat` …

### 3.5 /proc Enhancements — **DONE**

procfs also carries the top-level `uptime`, `loadavg`, `cpuinfo`, `version`, `filesystems`, `partitions`, `devices`, `stat` and the `/proc/sys` knob tree (`kernel.ostype/osrelease/hostname/pid_max/...`), per-pid `statm` and `limits`, and …

### 3.6 A descriptor's filesystem is the one it was opened on — **DONE** (2026-10-21)

`fstatfs(2)` used to name a filesystem by the *inode*: a mount's own root inode named that mount, and everything else fell through to the root filesystem - so every regular file, every directory below a mountpoint and every `/proc/<pid>/` …

### 3.7 `f_fsid` is the filesystem's identity, and it is no longer zero — **DONE** (2026-10-21)

`statfs(2)`'s `f_fsid` was the one field this kernel cleared: every mount answered zero. `f_type` names the *kind* of filesystem, so two ramfs mounts and two ext4 mounts look identical under it; `f_fsid` is the per-*instance* answer …

_Anchors:_
- Full record: `docs/uapi/` §5.1 item 90.

### 3.8 A pty slave is born with its devpts mount's numbers — **DONE** (2026-10-28)

**Why**. An Alpine image's init mounts devpts with `-o mode=0620,gid=5`, and `login` hands the terminal over with a `chown` on the slave. This kernel's `mount(2)` never read its fifth argument at all, so every `/dev/pts/N` reported `0666 …

_Anchors:_
- Full record: `docs/uapi/` §5.1 item 111.

### 3.9 `fanotify_init`/`fanotify_mark` — the notification class — **DONE** (2026-10-28)

**Why**: the second file-event family a Linux userland reaches for. inotify answers "what happened on this inode" per process; fanotify answers the same question for a whole group descriptor, and its content classes add an antivirus-shaped …

_Anchors:_
- Full record: `docs/uapi/` §5.1 item 114.
- Full record: `docs/uapi/` §5.1 item 114.

### 3.10 `close_range(2)` — a span of descriptors, closed or marked — **DONE (2026-10-28)**

**Why**: a program that starts a child with exactly three descriptors - a shell, a supervisor, anything that has inherited a dozen fds it does not want to pass on - has two options: `close` every number in a loop (which is what `busybox` …

_Anchors:_
- Full record: `docs/uapi/` §5.1 item 117.

### 3.11 The mount API's attachment half — **DONE (2026-10-28, partial)**

Linux's `mount(2)` grew a family beside it: `open_tree(2)` (428) hands back a descriptor for a tree, `move_mount(2)` (429) attaches one tree somewhere else, and `mount_setattr(2)` (442) changes a mounted tree's attributes. This kernel …

_Anchors:_
- Full record: `docs/uapi/` §5.1 item 122.

### 3.12 An eventfd's pollers are woken by its write — **DONE (2026-10-29)**

The display frontier found this one sideways: a compositor that looked frozen for thirteen seconds after it started, and whose whole startup appeared at once when a signal interrupted its wait (the user's "Ctrl-C 时界面先正常出现"). The kernel's …

### 3.13 A timerfd's expiration reaches an `epoll_wait` park — **DONE (2026-10-29)**

`poll(2)` has always kept a one-tick floor under every timeout (`src/syscall/linux/fs/file.rs`'s `poll_wait`: `next = since_boot_nanos() + ns_per_tick()`, the floor named on the same clock as the deadline for §6.23's reason). `epoll_wait` …

_Anchors:_
- **153 ms**. The second case in the same probe — a `signalfd` with a blocked
- Full record: `docs/uapi/` §5.1 item 125.

### 3.14 `statmount(2)` and `listmount(2)` — the mount table describing itself — **DONE (2026-10-29)**

`open_tree`/`move_mount` (§3.11) give a program a mount *handle*; these two give it the namespace's *inventory*. `statmount(2)` (457) answers one mount's identity and settings into a 512-byte struct plus a string area, and `listmount(2)` …

_Anchors:_
- Full record: `docs/uapi/` §5.1 item 129.

### 3.15 The extended-attribute family keeps a store on the memory filesystems — **DONE (2026-10-30)**

The family (188–199: `setxattr`/`getxattr`/`listxattr`/`removexattr` and their `l`/`f` forms) was wired to the argument checks and then answered `EOPNOTSUPP` — the honest report for a filesystem with no xattr support, and the reason …

### 3.16 The mount API's superblock half — **DONE (2026-10-30)**

The mount family landed in two halves. The *attachment* half (`open_tree`, `move_mount`, `mount_setattr`, item 122, §3.11) and the introspection pair (`statmount`/`listmount`, item 129, §3.14) were already served; the *superblock* half - …

### 3.17 A node with no attributes refuses the change, it does not accept it — **DONE** (2026-10-30)

Item 137 named this divergence and deliberately did not widen its own fix: `chmod` on a procfs node answered `0` here where Linux answers `EPERM`. The tempting rule — "a filesystem that keeps no modes refuses `chmod`" — fails its own …

_Anchors:_
- **What stayed named here** (closed by §3.19, item 140): `chown` and `utimensat` on a

### 3.18 A memory filesystem's room is a number in its option string — **DONE** (2026-10-30)

`/tmp`'s byte budget (§8.0, `t-fill-ramfs`) was a fixed quarter of the machine and nothing else: a mount could not be told how much room it had, and the number of *names* it could hold was not a number at all. That second half is the same …

### 3.19 A node that keeps no owner and no clocks refuses or drops, as Linux does — **DONE** (2026-10-30)

Item 138 gave a `chmod` on a procfs/sysfs node its refusal (`EPERM`, the node's own answer, for root too) and named the other two attribute doors as still open: `chown(2)` and `utimensat(2)` answered `0` everywhere, because this tree keeps …

### 3.20 A mount's room covers the attributes its inodes keep — **DONE** (2026-10-30)

R.8's last open door was the one item 132 wrote down as a divergence: a `RamFs` charged file *contents* to a mount's room, and nothing else. An extended attribute is kernel heap (a `String` name and a `Vec` value per attribute), so a …

### 3.21 A mount's room covers the names it holds — **DONE** (2026-10-30)

§3.20 closed the attribute door and left this one named: a directory entry is a `String` on the kernel heap, and nothing charged it to the mount, so a caller creating names in a loop could grow the heap past any `size=` — the same …

### 3.22 A pid directory names the process it describes — **DONE** (2026-10-30)

The pid tree reported root's ownership for every node it made, which is what a `stat /proc/<pid>` of any program's directory answered. Linux does not: the nodes describing a process belong to that process.

### 3.22a The links and the thread's own trees, and a foreign descriptor followed — **DONE** (2026-10-30)

The ownership rule above stops at names; this section is what came after it, and it found two shapes missing rather than two rules wrong.

_Anchors:_
- Recorded in `docs/uapi/` §5.1's process-tree item.

### 3.23 sysfs reports its word and keeps it — **DONE** (2026-10-30)

sysfs reported a word and kept nothing: every node answered its kind's constant, a directory answered `0` and left the rendering to the stat door, and `keeps_modes()` was `false` - so `may_as` said "not policed" and an ordinary user …

_Anchors:_
- (`EACCES`) - closed by §3.25, the method door: the refusal is Linux's

### 3.24 A node that describes a process is read by a caller that may inspect it — **DONE** (2026-10-30)

`/proc/<pid>/maps` reports `0444`, and an ordinary user cannot read another user's. That is not a contradiction in Linux's file mode; it is a second rule on top of it, and the mode is not the one that decides. Measured first, because the …

### 3.25 An open for writing asks the method, not only the word — **DONE** (2026-10-31)

Item144 left one sentence named: root's `open(O_WRONLY)` on a read-only sysfs attribute answered a descriptor here, where Linux refuses the open itself. It looked like a permission question and is not one - the word says `0444` to everyone …

### 3.26 The `relatime` test was order-dependent, so stage 1 was green by luck — **FIXED** (2026-11-04)

The gate's stage 1 kept going red on `vfs::ext4::tests::relatime_moves_atime_only_when_something_has_happened` and nowhere else, and the reading written down twice (here and in §6.77c) called it an "unexplained concurrency transient" …

_Anchors:_
- Same shape as the two AGENTS.md §5 entries that were already written down (the `rand` generator and

### 3.27 A stale membership entry left its slot in *no* group, so the second cgrouped program in a boot was missing from the root — **FIXED** (2026-11-04)

AGENTS.md §5 had carried this as an **observed flake, not a diagnosis**: `cargo xtask test` going red on `t-cgroupfs`'s `mkdir grp: Os { code: 17, kind: AlreadyExists }` (`=== FAIL t-cgroupfs exit=134`), twice, both times re-running green. …

### 3.28 The cgroup tree outlives its mounts, so a program's groups are still there for the next program (LANDED 2026-11-04)

Two programs in the sweep each make a group called `grp`. They got away with it until a lane happened to place them next to each other, and then `t-cgroupfs` died of `mkdir grp: Os { code: 17, kind: AlreadyExists }` with its first six …

### 3.29 An inode's indirect-block word is disk data too, and nothing vetted it — **FOUND BY RUNNING A FUZZER** (2026-11-12)

`fuzz_targets/ext4_image.rs` did not compile for a month (§1.4's lesson in its own shape, and the reason `fuzz/` had no gate step). Brought back to building and then actually **run**, the target died at `-runs=400`, 6 times out of 6:

### 3.30 `/proc/sys/fs/inotify`: the three ceilings are policy, and a write moves them (item 275, LANDED 2026-11-14)

**The report.** Chromium on the disk image logged `Failed to read /proc/sys/fs/inotify/max_user_watches` and carried on; the path did not exist. Linux answers three files there, and programs read them before deciding how many watches they …

### 3.31 `/sys/devices/system/cpu`: the four lists crashpad reads (item 277, LANDED 2026-11-14)

Chromium's crash handler gave up on this tree before the guest could show why:

### 3.32 The write contract before any write-back: what a crash may lose, and what it may not

Item 342's measurement is that one `create` costs six block writes and therefore 1.3 ms, and that the fix has to be a dirty-block cache (or a journal) rather than a wider request (`docs/notes/10-performance.md` §10.7b). A cache defers …

_Anchors:_
- Free counts and bitmaps can therefore be deferred and **corrected at mount** (a

### 3.33 A dirent naming a deleted inode is `EUCLEAN`, and `stat` was hiding the state (2026-11-24, item 346)

A guest `stat` of a file reported it healthy (`Size: 17`, `Links: 1`) and `rm` of the same path answered `I/O error`. The image says what the file is: on disk, inode 9786 has **`Links: 0`** and the `bk` directory still names it (`debugfs …

### 3.34 Two writers of one block could land in the wrong order, and a dirent came back (2026-11-25, item 347)

A guest's `rm -rf .rustup/` answered `Data consistency error` for four entries, and the image says why: each is a dirent whose inode has `Links: 0`, and one is not even the kind it was - `toolchains/stable-x86_64-unknown-linux-musl` is …

### 3.35 A large directory could not be renamed, because the reach check walked the tree (2026-11-25, item 348)

`rustup` failed installing a component with

### 3.36 A directory read that deletes as it goes lost every name it skipped, and that is why `rustup` could not unpack — **FIXED** (2026-11-25, item 349)

`rustup` on the guest ended a toolchain install with

## §3.38 A write-back block cache measured 2.6-5x, then was reverted on a power-loss probe (item 351)

**What was built.** `src/vfs/ext4/cache.rs` held edited blocks in the cache until a watermark (`DIRTY_WATERMARK = 256`, one MiB), with `take_dirty` / `end_flush` handing the bytes to the device outside every borrow, `victim` and …

_Anchors:_
- The **write-through** kernel (the reverted tree rebuilt, with the §3.36 getdents

## §3.39 A flush asked for by a miss took whatever the scan reached, not what blocked it (item 352)

The write-back cache made the write benchmark 2.6-5x faster, but the *concurrent* workload it exists for - a writer rewriting a tree while a reader walks it back, which is `rustup`'s unpack-then-read shape - stayed slow: `race2.sh` (60 …

## §3.40 A claim's give-back released the claim and left its waiters asleep (item 353)

**What was reported.** `rustup default stable` inside the guest, installing a toolchain with rustup's own concurrency, freezes the whole machine with a probability - the same command comes through on some boots and leaves a console that …

_Anchors:_
- (the shape R.9 read as `fill-owner=slot 6 ... (no slot 6 in the live table)`
- `AGENTS.md` §5 states the rule for pids and pidfds (`docs/notes/` §6.90) and the

## §3.41 A refused run flushed one span and waited on another, and the machine stopped (item 354)

**What was reported.** `rustup default stable` inside the guest freezes the whole machine, sometimes. This time it was reproduced, diagnosed and fixed - the first time one of this workload's stalls has been read end to end, and the reading …

_Anchors:_
- **First the image could not boot at all** (`docs/notes/` §3.40's repairs were
- `AGENTS.md` §5's trap), so the addresses and the .debug_info come from one

### The stall after the fix: the guest stack is fine, the route was not (§3.41, corrected)

§3.41 called the remaining `downloading 6 components` wait "a different stall, and the next reading". It has now been read four times, and the honest answer is the opposite of the one the first reading expected - **the guest is not the …

_Anchors:_
- **Probe 2** (`serial-probe2.start`, the §3.41 recipe plus
- `ESTAB` socket to `:443` the whole time. So: a slow transfer, not the §3.41 spin.

## §3.42 `hx` quits and the shell never comes back - and the group was counted by the wrong rule

_Anchors:_
- **1** — `/proc/<pid>/status` for every task, every 5 s
- **2** — the surviving thread's `Tgid`
- **3** — `strace -f -o /tmp/hx.trace hx`, then `:q`
- **4** — `stty -a` on the console
- **1** — the leader under a live worker is a zombie
- **2** — the worker's `Tgid` is the leader's pid
- **3** — the group still counts the zombie leader (`Threads: 2`)
- **4** — the worker is nobody's child (`ECHILD`)

**Reported.** `apk add helix`, run `hx`, `:q` - the editor closes and the shell never prints a prompt again; `^C` and `^Z` only echo `^C`/`^Z`. Measured in a guest with the heartbeat kernel, one probe script, and the serial line driven …

_Anchors:_
- 1 — `/proc/<pid>/status` for every task, every 5 s
- 2 — the surviving thread's `Tgid`
- 3 — `strace -f -o /tmp/hx.trace hx`, then `:q`
- 4 — `stty -a` on the console
- 1 — the leader under a live worker is a zombie
- 2 — the worker's `Tgid` is the leader's pid
- 3 — the group still counts the zombie leader (`Threads: 2`)
- 4 — the worker is nobody's child (`ECHILD`)

## §3.43 `hx` quits and the shell burns a core: `poll` floored every wait at one tick

**Reported.** `apk add helix`, run `hx`, `:q` - the shell never prints a prompt again, `^C`/`^Z` only echo, and the machine stays busy.

## §3.44 `EPOLLET` is an arrival per direction, and one count cannot say it (item 358)

**The defect.** §3.43 left `hx`'s shell responsive again, but the editor's own shutdown still did not finish: `:q` closes the editor and the shell's prompt came back only because the shell was asleep, not because the runtime exited. The …

### §3.44a A terminal's arrival rule, measured (``, item 358)

§3.44 left `pty` and `tty` answering `None`, because no measurement said what a terminal's arrival was. It has now been asked, on Linux 7.3.6-arch1-1, with a harness that had to be rebuilt twice before its readings could be trusted.

_Anchors:_
- `None` (the state §3.44 left them in) and once with the counters, and a static

## §3.45 An unreadable package database is unknown contents, not a broken image (item 359)

`cargo xtask run --mode terminal` refused to boot with

## §3.46 A saturated ring's occupancy cannot count arrivals, so a fast transfer lost its edges (item 360)

`rustup default stable` with concurrent component downloads moved zero bytes a second in the guest, and the program was not frozen - `Ctrl+C` interrupted it at once. Two probes ruled out the wire and the concurrency before this one was …

## §3.47 A descriptor table was closed at the reap, not at the exit, so a zombie held a pipe open (item 361)

`cargo new hello` created its project and then never returned. The parent `cargo` sat in

## §3.48 An open description did not hold its number, so a write after `rename` was `ESTALE` (item 365)

`cargo r` in a fresh `cargo new hello` failed:

### The fix

A description is the unit `i_count` counts, so the claim belongs on `File`: `File::new` calls `inode.hold_number()`, and a new `impl Drop for File` calls `release_number()`. That is `dup`/`fork`-correct without extra work, because a …

### Pins, each with its counterfactual

Three host tests in `src/vfs/ext4/mod.rs`, each measured red on the unfixed code:

## §3.49 A released inode left its record claiming its blocks, so e2fsck found duplicate blocks (item 366)

The same guest image failed a filesystem check: `e2fsck -fn` exit **12**, `Filesystem state: not clean with errors`, **26 inodes sharing blocks** in two groups (`build/e2fsck-full.log`). Group B is the legible one: live `/root/hello` …

### The two defects were independent

Worth stating because the symptoms arrived together: the duplicate blocks were **not** the `ESTALE` cause. Blocks were legitimately reallocated (the stale record was unreachable), and `ESTALE` came from the generation gate alone. Each was …

## §3.50 The ext4 format is a crate, and the crate is what a tool can use (item 367)

Twelve thousand lines of ext4 sat in `src/vfs/ext4/`, and most of them had nothing to do with the kernel. Measured before the split: of twelve modules, **nine named no `crate::` path at all** - `alloc csum dirent dx extent hash inode …

### What moved and what stayed

**Moved** (`mpos-ext4`, 2,246 lines before documentation):

### The two judgement calls

**The clock became a parameter.** [`InodeData::store`] writes `atime`/`ctime`/ `mtime`/`dtime`, so something must supply them - and the old code did it with `#[cfg(target_os = "none")]`/`#[cfg(not(...))]` pairs calling `hal::boot_epoch()` …

### The pins

- **47 unit tests moved with the code** and still pass (the kernel's suite went 866 → 819, which is exactly 47 - a split that loses a test shows up as a count, not as a silence). - **A doctest**, which is new: the crate's front page …

## §3.51 ext4 keeps a device node's number, in both encodings (item 372)

The ext4 half of `mknod` used to refuse a device node outright: `InodeData` carried no `i_rdev`, so the driver answered `EOPNOTSUPP` rather than write a number it had nowhere to put. That was an honest refusal, but it left the second …

## §3.52 The ext4 in-inode xattr layout, measured before wiring it (2026-11-28)

The next named ext4 gap after §3.51 is extended attributes: this kernel's `Inode` trait answers `xattr_vault()` with an in-memory `Vault`, which is the right store for ramfs but cannot persist an attribute on a disk. Ext4 keeps small …

### §3.52a And the store that writes it (item 373)

The measurement in §3.52 is now a working store. The one-interface change it called for landed first: `Inode::xattr_vault() -> Option<&Vault>` became `Inode::xattr_store() -> Option<XattrStore>`, an enum over the in-memory `Vault` (ramfs …

### §3.52b The external xattr block, and the base a value is stored against

(item 374)

_Anchors:_
- `h_blocks > 1` is not a valid format (§3.52e). Large values stored in a hidden
- (§3.52c); a shared block (`h_refcount > 1`) is read (the reader ignores

### §3.52c  An ext4 attribute larger than a block lives in an inode of its own

**Measured, and the instrument.** `debugfs` cannot produce this shape: its `ea_set` truncates a 60000-byte value to one block whatever the features say. The reference library can, and a two-dozen-line C program over `ext2fs_xattr_set` is …

_Anchors:_
- (§3.52e); journaling of the parent, block and inode updates (a crash between

## §3.52d Shared xattr storage, and giving storage back on delete

Items 373-375 built the three places an ext4 inode may keep `user.*` bytes: the extra area, one external block named by `i_file_acl`, and a hidden `EA_INODE` inode for a value no block holds. Two holes survived that work, and this item …

_Anchors:_
- (§3.52e); the journal, deep htree and the crypto gaps stand; a crash between

## §3.52e `h_blocks` is a count of one: escaping a block is `ENOSPC`

Items 374, 375 and 376 each named "`h_blocks > 1`" as a gap, as if a set spanning several xattr blocks were a format still to write. It is not a format, and the measurement came before the (non-)work - probe script section H, e2fsprogs …

## §3.53 The crash window between the metadata updates, measured (item 378)

The ext4 store is not journaled. Every disk-backed attribute operation is several block updates, and the order they are issued in is the only thing between a crash and a filesystem e2fsck can repair without losing an attribute. This …

## §3.54 The durable order of a metadata update is a barrier (item 379)

§3.53 measured what a crash leaves *given* the store's order, and took that order from the code: block or hidden-inode bytes first, then the one inode record that names them, then the release of the storage the old record named. That is …

### 3.55 `fsync` includes the device's write cache (item 380)

Item 379 made the store's order explicit with a barrier at each commit point: `flush_all()` hands the cache's dirty blocks to the device, and `BlockDev::flush()` then asks the device to make its **own** cache durable. The two doors that …

## §3.56 The jbd2 journal's start, measured (item 381)

Item 378 measured what a crash between the store's two metadata updates leaves, and item 379 gave the store a barrier so that the updates at least land in the order it edits them. Both say the same thing in their "named" tails: the journal …

## §3.57 The inode checksum borrows only its checksum fields

Item 381's review found the last write-side checksum defect of the ext4 line: the crate's `csum::inode_csum` zeroed **four** bytes before folding, `i_checksum_lo` (124..126) and the reserved word behind it (126..128). The ext4 inode layout …

_Anchors:_
- **Gate.** Gate `build/gate-xattr16.log` exit 0: stage 1 1450/0 (37.6 s), x86_64 `pass=362 fail=0` (kunit 50/0, exit 33), aarch64 `pass=356 fail=0` (kunit 49/0 …

## §3.58 A journal transaction can be manufactured, and replayed (item 383)

The journal's start was measured in §3.56 with `e2fsprogs` alone: inode 8, an ordinary extent file, a big-endian jbd2 superblock in its first block, `s_start` 0 on a clean volume, `RECOVER` as the filesystem's own bit. What was missing was …

_Anchors:_
- `64BIT` (**bit `0x2`** - §3.116 corrects an earlier `0x8` reading) switches it to a
- The names were later read off `dumpe2fs -h` (§3.116): `0x2` is `journal_64bit`
- **§3.59** **Inline bodies live in the inode record: served, and a volume that carries them mounts read-only** (item 384).
- **Named, not approximated.** The inline write paths (grow an inline file past its room => convert to extents; grow an inline directory past 60 bytes => convert …

## 3.60 The journal's blocks parse, and the replay pass is still absent

§3.58 measured what a transaction *is*: a descriptor whose 8-byte tags name the filesystem blocks, the data blocks that follow in tag order, an optional revoke table before the commit, and a commit block whose transaction number is the …

## 3.61 The journal is replayed at mount (item 386)

Item 385 left the parsers in place and named the replay pass. The instrument is `build/replay/img.img`: `truncate -s 32M`, `mke2fs -q -F -t ext4 -b 1024 -I 256 -O ^metadata_csum`, a file `g` written with `debugfs -w -R "write old.txt g"` …

## 3.62 The write-back batch is one journal transaction (item 387)

**Instrument.** `Core::flush_dirty`/`flush_blocking` hand their claimed batch to `write_back`; with a journal and not inside the journal's own path, the batch becomes one committed transaction: `journal::descriptor_block` lays out the …

## 3.63 A write-back batch larger than the log is committed in chunks (item 388)

§3.62 named the gap: a batch whose claims did not fit the journal's free range fell back to direct device writes, so §3.53's crash window returned for it. The fixture journal measures the shape: eight 1 KiB log blocks with `s_first = 1` …

### 3.64 An inode whose checksum disagrees is refused, not described (2026-11-29, item 389)

§3.57 closed the write half of the inode checksum: the fold borrowed only its two checksum fields, so a metadata write on an inode with a nonzero `l_i_reserved` word produced the number e2fsprogs accepts. It left the read half named …

_Anchors:_
- `lookup`'s two child checks (the `links == 0` refusals of §3.33, inline and

### 3.65 The directory block's checksum is verified on read (2026-11-29, item 390)

§3.64 measured both metadata checksums and wired only the inode half: flipping one bit of a leaf directory block's trailer checksum makes `e2fsck -fn` answer rc 4 with `目录 inode 2，块 #0：目录通过了检查，但校验和错误。修复？否`, while the untouched image is …

_Anchors:_
- `VfsError::Unclean` when they disagree; `EUCLEAN` is §3.33's measured choice,

### 3.66 An extent-tree block whose checksum disagrees is refused (2026-11-29, item 391)

The inode residue covers the record that carries the extent root, and §3.65 covers a directory leaf; the blocks an **index entry** names carry a trailer of their own. Measured on `build/xprobe-ex/ext.img` (16M, `mke2fs -q -F -t ext4 -b …

_Anchors:_
- (§3.64/§3.65 named it); an inline directory has no block trailer; the guest

### 3.67 The inode bitmap's checksum is verified at mount (2026-11-29, item 392)

The mount already walked the group descriptor table and verified each descriptor's own checksum and the **block** bitmap's half of the bitmap pair (`ext4 block bitmap checksum does not match`); the second half - the inode bitmap's - was …

## §3.68 The descriptor's free counts are cross-checked against their bitmaps (item 393)

§3.67 left this named: the descriptor walk verified the two bitmap *checksums* but still trusted the two free *counts* the same descriptor carries. A count one off is exactly what a crash between a bitmap block and the descriptor block …

### 3.69 The superblock's own free totals are advisory (item 394)

`e2fsprogs` prints a correction for the superblock's `s_free_blocks_count` / `s_free_inodes_count` and exits **zero**. On a 16M `mke2fs -b 1024 -I 256 -O ^has_journal` metadata_csum image (seed `0xe79226e6`, superblock totals 15082 blocks …

_Anchors:_
- (§3.68); the superblock's totals are otherwise unconsumed, so a wrong one has

### 3.70 The orphan file is a cleanup job, not a refusal (item 395)

The classic orphan list (`s_last_orphan`, inode 11) is not what modern volumes keep: `mke2fs` gives them an **orphan file** (`compat` bit 12, inode 12 by default at `s_orphan_file_inum`, byte 640) and marks it dirty with `ro_compat` …

## §3.71 The classic orphan list is released at mount (item 396)

Item 395 released the *orphan file*; the older shape of the same job is one word in the superblock and a chain through the inodes themselves. `s_last_orphan` sits at superblock byte **232** (right after `s_journal_dev`; the header's …

_Anchors:_
- EA sharing - remain (§3.58, §3.70).

## §3.72 A bigalloc volume mounts read-only, and its units are clusters (item 397)

`bigalloc` is a `RO_COMPAT` feature (bit 9) that had been in the refused set since the first feature table: it changes what a block bitmap bit *is*. The measurement (`build/xprobe-bigalloc/`, and the probe script's new bigalloc section) on …

## §3.73 A depth-2 extent tree is read (item 398)

A file written often enough leaves its inode naming an **index** block rather than extents: the root's `eh_depth` is 2, its single entry gives a leaf block, and that leaf gives the data. The reader has always followed `eh_depth` …

## §3.74 A full root splits, and the tree grows to depth 2 (item 399)

A tree gets deeper by exactly one path: the root runs out of entries, its entries move into a fresh block, and the root becomes an index over two children (`ext_grow_root`). Item 398 measured *reading* a depth-2 tree on a real image; this …

_Anchors:_
- **Gate** `build/gate-xattr38.log` exit 0: stage 1 1512/0 (38.79 s), x86_64 `pass=362 fail=0` (kunit 52/0), aarch64 `pass=356 fail=0` (kunit 51/0, ended on `=== …
- `debugfs`-fragmented image, and a writer-side real-image referee remains a

## 3.75 Sharing one hidden inode between attributes (item 400)

**What was measured, and why sharing is a cache question.** The *format* can carry one value in one inode named by two entries - §3.52d measured that shape: the inode's count lives in the two words `i_ctime` (high half) and `i_version` …

## 3.76 A block size is the superblock's word (item 401)

**What was measured.** ext4 logs its block size at superblock byte 24 as `log2(blocksize / 1024)`: `0` for 1 KiB, `1` for 2 KiB, `2` for 4 KiB, and the twin fragment word at 28 must repeat it without bigalloc. A `mke2fs -q -F -t ext4 -b …

_Anchors:_
- **§3.77 The other block sizes, and the features whose numbers move with them (item 402).** Item 401
- **§3.78 A dirty journal on a 4 KiB-block volume is replayed at mount (item 403).** Item 401
- **§3.79 The legacy `uninit_bg` descriptor fold is measured, and one promise it makes (item 404).**

### 3.80 The crash between a rename's two directory writes, measured (item 405)

A rename's durability claim is not that each write is durable; it is that a crash leaves **one name**, never zero and never two. The store's send-off is still a write-back batch (§3.37, §3.54), and a batch is only as atomic as the …

### 3.81 A damaged orphan block is not cleaned, and the volume mounts read-only (item 406)

The orphan file's per-block checksum (§3.70) is not decoration: it is how a mount tells "the entries in this block are the ones the writer put there" from "this block is torn". Nothing released the entries of a damaged block before this …

_Anchors:_
- Measured (`build/csum-probe16/orphan-bad.img`: the §3.70 crafted volume with
- Operation boundaries (§3.80; the rename became one operation in §3.82, the

### 3.82 A rename is one journal transaction, and what the pin found on the way (item 407)

**What the operation is.** A cross-directory rename edits four metadata places: the new parent's directory block (the name appears), the child's first block (`..` moves), the old parent's directory block (the name leaves) and the two …

### 3.83 A hard link and an unlink are each one journal transaction (item 408)

**Two-place edits.** A hard link writes two metadata places - the directory block naming the inode and the inode's own `i_links_count` - and an unlink writes the same two in the other direction (and, for the last name, the inode bitmap …

### 3.84 A create is one journal transaction (item 409)

**Instrument.** `mke2fs -q -F -t ext4 -b 1024 -I 256 -O ^has_journal,^metadata_csum` on a 16 MiB file, `debugfs -w -R "write f.txt f"`, then two hand-built states (checker: `e2fsck -fn` on copies):

_Anchors:_
- `begin_operation` is inert on a volume with no journal (measured in §3.37: a
- **Named, not approximated.** `create_tmpfile` became an operation in §3.86

### 3.85 An rmdir is one journal transaction (item 410)

**Instrument.** `mke2fs -q -F -t ext4 -b 1024 -I 256 -O ^has_journal,^metadata_csum` on 16 MiB, `debugfs -w -R "mkdir d"` (root directory block 1158, child inode 12, child block 1172), then two hand-built states of one device-write window …

### 3.86 An O_TMPFILE inode is one journal transaction (item 411)

**Measured shape.** An `O_TMPFILE` inode is unnamed by design: the checker-visible state a half-made one leaves is a record the bitmaps do not know is taken (`独立的 inode 13` in the §3.84 table) or a bitmap bit for a record nobody wrote (the …

### 3.87 A symlink is one journal transaction (item 412)

**Measured shape.** A symlink writes the link inode's record (and, for a target too long for the block-pointer area, one data block) and the directory entry that names it. Its torn states are the two §3.84 classes: a record with no name …

### 3.88 The journal is a ring, and a wrapped transaction replays (item 413)

**Measured with e2fsprogs.** 32 MiB `mke2fs -q -F -t ext4 -b 1024 -I 256 -O ^metadata_csum` (journal inode 8, 4096 log blocks at physical 16385), file `f` (inode 12) whose data block is 2360. One hand-built transaction with its descriptor …

## §3.89 A `bigalloc` volume takes writes, and the allocation unit is the cluster (item 414)

Item 397 mounted these volumes read-only because the allocator reserved blocks while the bitmap and the descriptor count clusters. The write half is now there; what made it possible was measuring the units the reference tools use, and what …

## §3.90 An unwritten run reads as zeros, and a write initialises only its blocks (item 415)

**The gap.** `fallocate(2)` and Linux's own delayed allocation mark a run of allocated blocks *unwritten*: the run's `ee_len` carries the top bit, the blocks hold arbitrary bytes, and every read of them is zeros. This driver's reader …

## §3.91 A 4 KiB `bigalloc` volume's writes are the same derivation, in clusters (item 416)

**Why it needed a turn.** §3.89 gave the allocator a cluster unit and exercised it on the 1 KiB probe image (`-b 1024 -C 16384`, ratio 16); §3.77 measured a 4 KiB-block `bigalloc` volume but only *read* it, because at that time the feature …

_Anchors:_
- **The records corrected.** §3.72's paragraph in `docs/ARCHITECTURE.md` still

## §3.92 An indexed directory's limit is the word on disk, and an insert enters the tree (item 417)

**Why it needed a turn.** The htree walker has always compared the limit word an index block records against what the format should hold, and refused the tree when the two disagreed. It compared against a number one lower than the …

_Anchors:_
- `dir_add_indexed`'s `VfsError::NoSpace`, unchanged, and it is the named gap

## §3.93 A bigalloc volume's cluster unit at other sizes (item 418)

Item 414 measured the unit at 1 KiB blocks and 16 KiB clusters (§3.89), item 416 the same derivation at 4 KiB blocks and 64 KiB clusters (§3.91). The unit is `1 << (s_log_cluster_size - s_log_block_size)`, so the two other corners that a …

## §3.94 A block-mapped volume reads and writes through indirect blocks (item 419)

A volume without the `extents` feature is a **block map**: the fifteen 32-bit words of `i_block` are twelve direct pointers, then one single-indirect, one double-indirect and one triple-indirect pointer, and every inode - a directory …

## §3.95 A block map's triple-indirect level (item 420)

A block map's fourth level is `i_block[14]`, the triple-indirect pointer: the first logical block it can name is `12 + 256 + 65 536 = 65 804` (~64.3 MiB at 1 KiB blocks). The driver's `block_map_lookup`/`block_map_ensure` stopped at the …

## §3.96 A `huge_file` inode counts its `i_blocks` in filesystem blocks (item 421)

Everywhere in ext2/ext4 `i_blocks` is counted in 512-byte sectors - except on an inode carrying `i_flags & 0x40000` (the `huge_file` bit), where the same quantity is counted in **filesystem blocks**. The driver has carried that unit in …

_Anchors:_
- **Gate** `build/gate-xattr61.log`: exit 0 (with the lane count forced to two, `MPOS_TEST_LANES=2`) - stage 1 `1556 tests, 0 failed` (98.16 s), x86_64 `pass=362 …

## §3.97 A same-filesystem rename moves the entry, not the body (item 422)

`rename(2)` of a regular file or a symlink was the syscall layer's copy path: create a new inode under the new name, copy the bytes in 64 KiB chunks, then unlink the old name. Every directory's rename has been one transaction since §3.82 …

_Anchors:_
- `begin_operation`/`end_operation` (one journal transaction, §3.82's boundary),
- A rename whose two names are on **different** filesystems is §3.98's refusal
- (`EXDEV`); the copy path remains only for a pair whose identity neither side

## §3.98 A rename between two filesystems refuses with `EXDEV` (item 423)

§3.97 gave the syscall layer a same-filesystem entry move, but its `same_filesystem` answer has only two values and one of them is the default: "no" means *either* "two different filesystems" *or* "this implementation has not thought about …

## §3.99 A write may move a file's size past 4 GiB (item 424)

A regular file's size is two on-disk words: `i_size` at byte 4 and `i_size_high` at 108 (the word ext2 calls `i_dir_acl`). The driver has parsed both since the first ext4 commit, and `InodeData::store` wrote the high half back only for …

_Anchors:_
- `huge_file` unit (§3.96) is a different question and still counts `i_blocks`,

## §3.100 A directory index two levels deep is walked (item 425)

An indexed directory's root records `indirect_levels`; the format's `largedir` incompat bit (0x4000) is what lets that number reach 2, and the driver has carried `HTREE_MAX_LEVELS = 2` since item 417 (it fixed the limit words that had made …

### 3.101 An indexed directory on a `metadata_csum` volume (item 426)

The index's limit words are a promise about the block's **tail**, and `metadata_csum` spends eight of those bytes on the index's own checksum. The driver had carried item 417's measured `124`/`127` (a `^metadata_csum` image) and a real …

### 3.102 The first inode from a virgin group lays the group down (item 427)

`mke2fs` leaves most groups' inode tables and bitmaps **uninitialized** (`bg_flags & BG_INODE_UNINIT`, bit 0) and records the whole group free; the first allocation from such a group is what turns its descriptor into a normal one. This …

### 3.103 A block bitmap the tool left uninitialized (item 428)

`mke2fs` with lazy initialization leaves most groups' **block** bitmaps uninitialized too (`bg_flags & BG_BLOCK_UNINIT`, bit 1) and records every block of the group as free - the bitmap on disk is a run of zero bytes. The allocator's scan …

_Anchors:_
- **Gate** `build/gate-xattr68b.log`: exit 0 (two lanes) - stage 1 **1565 tests, 0 failed** (106.33 s), x86_64 **pass=362 fail=0** (kunit 52/0), aarch64 …

### 3.104 A full index node one level below the root splits into its parent (item 429)

A two-level htree's leaf split has one more frame to consult than a one-level tree's: the leaf's parent normally takes the new sibling, but when that parent is full, the split must lift - halve the parent node and file the new node in the …

_Anchors:_
- **Gate** `build/gate-xattr69b.log` exit 0 at two lanes: stage 1 1567/0 (105.92 s), x86_64 `pass=362 fail=0` (kunit 52/0), aarch64 `pass=356 fail=0` (kunit …

### 3.105 A two-level index on a `metadata_csum` volume is walked and split (item 430)

Item 429 exercised the second level on a **`^metadata_csum`** image, and item 426 the one-level index on a **`metadata_csum`** one. §3.104 named the combination as unmeasured for a reason: it is unreachable from names alone. …

_Anchors:_
- Instrument: `probe-ext4-htree.sh` §3.105, starting from §3.101's

### 3.106 A directory index's tail is checked before it names a leaf (item 431)

The `dx_tail` fold was named unmeasured twice - by §3.101 (item 426) and by §3.105's named list - because a brute force over the real root had produced `0x9b47b97a` against a stored `0xc7b18c2a`. The brute force was wrong, not the belief …

_Anchors:_
- (`MPOS_EXT4_HTREE_CSUM_BAD_IMG`, a clean copy of §3.101's image): the clean

### 3.107 A bigalloc volume's virgin group is laid down in clusters (item 432)

§3.103 implemented `GROUP_BLOCK_UNINIT` in the bitmap's unit - blocks - and named the case its unit was wrong for: a `bigalloc` bitmap counts clusters, so `alloc_block` **skipped** such a group rather than write bits meaning something …

### 3.108 The cluster ratio is the format's, up to 256 MiB (item 436)

_Anchors:_
- **2** — 2 KiB
- **32** — 32 KiB
- **128** — 128 KiB
- **512** — 512 KiB
- **1024** — 1 MiB
- **8192** — 8 MiB

§3.107 named "cluster ratios outside the measured set" as the gap it left, and §3.89/§3.92 had measured 8, 16 and 256 blocks per cluster. The parser carried a guard that said the same thing in code: `s_log_cluster_size > log_block_size + …

_Anchors:_
- The allocator needed no change - §3.107's mask and §3.89's `block_units` are
- 2 — 2 KiB
- 32 — 32 KiB
- 128 — 128 KiB
- 512 — 512 KiB
- 1024 — 1 MiB
- 8192 — 8 MiB

### 3.109 A full one-level index root grows a second level (item 437)

§3.104 closed the split of a full *node* into its parent, and its named list kept the growth of the root itself open: a directory whose one-level root is full answered `NoSpace`. This item is that growth.

### 3.110 The 256 MiB cluster works; the group shape is the tool's choice (item 438)

§3.108 stopped at the word: it widened the superblock guard to ext4's own ceiling (`log_cluster_size > 18` refused) but its named list still said a 256 MiB cluster "was not exercised (e2fsprogs cannot populate a volume at that ratio …

### 3.111 A virgin backup group is laid down without stealing its count (item 439)

§3.104's named list left "a virgin backup group" open: the layout is the same inode/bitmap/table shape, but a backup group's superblock copy sits in its range, and that copy's cost is already in the descriptor.

### 3.112 A virgin flex leader is not a state a valid volume can have (item 440)

§3.111's named list left "a virgin flex leader" open. It is closed as **impossible**, and the arithmetic is defensive.

_Anchors:_
- (§3.111): it marked every member's metadata inside the leader's range but

### 3.113 A wrapped transaction on a bigalloc volume is replayed (item 441)

§3.107's named list left "journal wraparound on a large-cluster volume" open. Closed as a **coverage pin**: the ring is per log *block*, and the cluster unit enters only the allocation of the home blocks, so no driver change was needed - …

## §3.114 An inline body is written in place, and grows into blocks (item 442)

§3.59 read the `inline_data` layout and stopped at the write side: every write that made an inline file or directory grow would have had to convert the inode, so the driver mounted such volumes read-only. That conversion is now written, in …

_Anchors:_
- **Named.** (The first and third were closed by §3.115: the `system.data` writer

## §3.115 An inline body's tail is written, so the record's own room is used (item 443)

§3.114 closed the write path but named its own ceiling: a body past the 60 bytes `i_block` holds converted to blocks even though `system.data` leaves up to 68 more bytes in a 256-byte inode record - because nothing wrote that tail. It is …

## §3.116 The journal's own feature bits are named, and the 64-bit tag is replayed (item 444)

**The names were read off e2fsprogs, and three constants were wrong.** `dumpe2fs -h` prints the name of every `s_feature_incompat` bit set on the journal superblock (`Journal features:`), and the probe now loops bits 1,2,4,8,16,32 to print …

_Anchors:_
- **accepted** and then misparsed, where §3.58 thought it was accepting a 64-bit

## §3.117 The format crate is shown usable without a kernel: an `ls` over an image (item 445)

The crate's README promises three callers — the driver, a fuzz target, and "a tool that inspects an image without mounting it" — and only the first two were demonstrated. `crates/ext4/examples/ls.rs` is the third made concrete: a `std` …

## §3.118 A `meta_bg` volume's descriptor table is read through its meta block groups (item 446)

`meta_bg` (`s_feature_incompat` bit 4) was on the refused list: the descriptor table is not one contiguous run after the superblock, so a reader that assumes `block = superblock+1 + index*desc_size / block_size` finds a bitmap where a …

## §3.119 A small inline directory edits its own record (item 447)

Item 442 converted an inline directory to a block-backed one on the **first** mutation - `inline_dir_to_extents` rebuilt the body into a page and cleared the flag on every add, remove or rename. That is correct but wasteful: a directory …

## §3.120 A `sparse_super2` volume keeps its backups where the superblock names them

`sparse_super2` was refused outright (`COMPAT_SUPPORTED` did not list it, so `Super::parse` answered "does not know about"), and it is not where its name suggests: it is a **compat** bit (`0x200`, bit 9), not an ro_compat one, and `mke2fs` …

## §3.121 The backup rule is one method on `Super`, and an `info` example reads an image

Which groups carry a metadata copy was decided in the allocator (`Core::is_backup_group`, §3.120), but it is a property of the *format* - the superblock's feature bits and `s_backup_bgs` - not of allocation. A second caller needed it: the …

## §3.122 An indexed directory's listing is published in cookie order — a readdir loop that never ended

Reported from the guest: python never reached its REPL, and `strace` showed `getdents64(3, 0x7e000e086258 /* 60 entries */, 2048) = 2032` repeated for ever. The syscall was not looping on its own: `handle_getdents64` looks its place up …

## §3.123 `setsockopt(SO_ATTACH_FILTER)` is accepted and not run — the udev monitor a compositor could not bind

**Measured 2026-12-04, in the guest.** `weston` 16 with the libinput backend went `initializing drm backend` → `using /dev/dri/card0` → `GL renderer: virgl` → `udev: failed to bind the udev monitor` → `failed to create input devices` → …


## §3.124 A read's block can leave the cache between its ensure and its copy-out — the four-core panic

**Reported from the installed image on 2026-12-14.** `cargo xtask run --mode terminal` on four
cores, `rustup` unpacking its toolchain into `/root/.cargo`, and the machine stopped with:

```
KERNEL PANIC: panicked at src/vfs/ext4/mod.rs:1236:18:
ensure_block left the block resident
  noticed on core 1
  last 8 syscalls, oldest first (number, arg0, arg1):
    nr 228 0x1 0x7efb732cfb40      (clock_gettime)
    ...
    nr  16 0x1 0x5413              (ioctl)
```

`cached_block` called `ensure_block(block)` and then borrowed the cache to copy the block out,
with an `expect` between the two; its comment justified that with "nothing between the two
yields, so on one core the block is where the ensure left it" - a **one-core** fact. The cache's
`victim` skips a way whose claim is in flight (`loading`) or dirty, and a **clean, ready** way is
exactly what it exists to take; on four cores a miss for a different block of the same set takes
this block's way as its victim between the ensure's borrow and the copy-out's. The block is then
gone and the door panicked. The write door has always re-derived from the top for the same state
(`Retry` in `write_block`: "the slot was claimed between ensure and here").

**The fix is the read door catching up.** The block is looked up under the same borrow that copies
it out, and a missing block is a `Retry`: `ensure_block` again, then look again. `f` is held in an
`Option<FnOnce>` so a retry copies nothing and the closure runs exactly once, on a slot still
holding the block. Within the borrow nothing can evict the block (a fill/victim is another
borrow), so the loop converges as soon as the ensure and the look are not interrupted; the device
is read again only when they were.

**Pin: host, deterministic.** `a_read_whose_block_is_evicted_before_the_copy_answers_it` arms a
thread-local with the root directory's own block (block 13 of `format()`'s 64-inode image) and
takes that clean ready way out in the exact gap (`Cache::evict_for_test`). The read must answer the
same bytes. Counterfactual - the arm kept, the retry removed - the test panics with the live
message, verbatim:

```
panicked at src/vfs/ext4/mod.rs:1242:18:
ensure_block left the block resident
```

The arm is exact (one block, one thread) rather than probabilistic, so this is a gate claim and
not a measurement. A four-core guest stress of the same door was written and **not committed**: the
sweep's lanes are one core, where neither this gap nor the residual below can happen, and its
4-core reading was the residual, not this panic.

**Named residual, and it is a machine-killer of its own.** That stress (eight threads creating,
writing, reading, renaming and removing files on a mounted ext4 fixture) deadlocked - before any
panic - on the ext4 **cache lock** and the scheduler **table lock**, taken in opposite orders:

* a task copying a read's bytes into the **caller's** page faults while it holds the cache lock,
  and the fault path (`claim_object_page`) takes `with_table` - cache → table;
* a `with_table` closure enters ext4 (`ensure_block`/`new_inode`/`bump_free_units`) - table →
  cache.

The gdbstub named it on a hung four-core boot: `TABLE_OWNER = 4` (the owner word is a core token,
`core_index + 1`, so `core_index 3`) while that same core spun on the cache's `RefLock` in
`ensure_blocks`; the core that owned the cache lock (owner `3`) spun in `table_lock_take` under
`claim_object_page::{closure#0}` - the fault taken under the cache. Pre-touching the test's read
buffers (`read_exact` into a filled `Vec` instead of `std::fs::read`) removed the fault and made the
stress green 3/3, which identifies that uaccess fault as the trigger on one side. The next round
owns the fix: a user buffer must be resident before a lock is taken (a fault-in at the syscall
boundary for the read/write family), and an fs call must not run under the table lock. This round's
host pin is independent of that: it arms the eviction directly, with no user memory involved.

Gate: both arms on the same tree, host `1765/0` (the new test included); x86_64 `PASS 387
programs, 6 lanes, kunit 492/0`; aarch64 `PASS 386 programs, 6 lanes, kunit 474/0`
(`build/gate-ext4-slot-r2.log`). The first x86_64 attempt reddened `t-iret` alone - the recorded
multi-arm TCG CPU-time-signal flake, `count exhaustion after 400000000 of 400000000 iteration(s)`
(§8.0.39) - and the re-run was green.

## §3.125 A permitted mapping is not a resident page — the ext4 cache lock against the task-table lock

§3.124's named residual, and the reason its four-core stress died before any panic. The cache lock and
the scheduler's task-table lock were taken in opposite orders:

* **cache → table**: `read(2)` hands the caller's buffer to the filesystem as a raw slice, and ext4's
  copy-out stores the block into it **under the cache lock**. `buffer_ok` had checked the range, but
  it asks whether the **mapping permits** the access - its page-table walk falls back to the VMA
  table for a page that has not been touched - so the store faults, and the fault path
  (`claim_object_page`) takes `with_table`.
* **table → cache**: a `with_table` closure that enters ext4
  (`ensure_block`/`new_inode`/`bump_free_units`) takes the cache lock.

The gdbstub named the cycle on a hung four-core boot: `TABLE_OWNER = 4` (the owner word is a core
token, `core_index + 1`) while that core spun on the cache's `RefLock` in `ensure_blocks`; the core
that owned the cache lock spun in `table_lock_take` under `claim_object_page::{closure#0}`. The
stress was eight threads creating, writing, reading, renaming and removing files on a mounted ext4
fixture; the serial stopped after `mounted`, with no panic.

**The fix is at the syscall boundary**: `uaccess::fault_in(buf, len, write, from_user)` touches one
byte per page - reading it, and for a kernel write putting the same byte back, so a private page's
copy-on-write break happens too - before the filesystem runs and outside every lock. `read`/`write`,
`pread64`/`pwrite64` and `readv`/`writev` call it after their `buffer_ok` (the vectored doors per
iovec, and before the socket split). The bytes probed are unchanged, and the read-modify-write is
the shape Linux's `fault_in_pages_writeable` uses; a caller writing its own buffer concurrently is
racing itself, not the kernel.

Measured on the 4-core one-test boot:

* the scratch probe (unfaulted heap buffers from `std::fs::read` + metadata work) hung **2 of 3**
  runs before the fix and completed **3 of 3** after it;
* the committed pin `t-ext4-cache-race` (a fresh 64 KiB `mmap` per round, so every copy-out has
  absent page-table entries - a heap `Vec` reuses pages the allocator has already touched, which is
  why the first draft could go a run without faulting) hung **1 of 3** before the fix and completed
  **4 of 4** four-core runs plus a one-core run with the SATA disk after it (`384 of 384` round trips).

The hang is probabilistic rather than deterministic because the cycle needs the **table → cache**
half concurrently; the fix removes the cache → table half for the read/write family, so the cycle
cannot close there.

**Named residuals.** The table → cache side still exists (a `with_table` closure that touches user
memory, whose fault path enters ext4); no single side is a deadlock, and finding that closure is the
next reading. Other doors copy caller memory under another subsystem's lock and are not audited here
(socket send/receive into user buffers, `getdents`, ext4's ioctls). And `fault_in` on a page the
fault path would refuse (a file mapping beyond EOF, a read-only page in a read buffer) faults in ring
0 exactly as the copy would have; a uaccess fixup answering `EFAULT` instead is not this kernel's
shape, so that divergence is unchanged rather than worsened.

Pin: `t-ext4-cache-race` (both machines). The sweep's lanes are one core by default, where the two
sides cannot overlap and the pin is a regression claim; the race's reading is the four-core one-test
boot and `MPOS_CPUS=4`.

Gate: both arms on the same tree, host `1765/0`; x86_64 `PASS 388 programs, 6 lanes, kunit
492/0`; aarch64 `PASS 387 programs, 6 lanes, kunit 474/0` (`build/gate-ext4-abba-r2.log`). The
first attempt failed the clippy ratchet on the host build's `fault_in` (the loop sat after the
machine-only early return, so it was unreachable there) - fixed by giving the host its own empty
arm - and its host stage reddened in a run whose local re-run passed `1013/0`; the re-run was
green on both arms.

## §3.126 A clear-tid word is a user pointer, and its page may be a lazy file page

§3.125's named residual, found at the scheduler's exit door. `set_tid_address(2)`, `clone(2)`'s
`CLONE_CHILD_CLEARTID` and `clone3`'s `child_tid` name a word the kernel zeroes when the thread
exits. The doors checked it with `buffer_ok`, which asks whether the **mapping permits** the
write - not whether the page is resident. `Table::write_clear_tid` then runs inside
`release_exited`, which is inside a `with_table` closure, and for an absent page it called
`populate_in`, whose frame-backed arm asks the mapping's object for the page
(`MappedObject::page_at`). `src/mm/vma.rs`'s contract says that call may **park** - a file's
object reads the filesystem - so the exit writer could park under the live table borrow (the
§6.181 assertion, a machine panic), and on a cache hit it took the ext4 cache lock under the
task-table lock (§3.125's inversion).

Reachable only where the address space outlives the exiting task: a process whose exit is its
group's last drops the space (`Mm::leave` true) before the clear-tid loop and the write is
skipped. A thread whose leader is alive - or any thread of a group with a survivor - keeps the
space, and the write runs. The same shape is in `write_pi_word` (an exiting PI-futex owner's
word) and in the `populate_in` calls the two writers make with the table already borrowed.

**The fix is the "claim outside, adopt inside" shape the fault path already uses, applied at the
doors.** `prefault_clear_tid(address, from_user)` runs `buffer_ok` then `uaccess::fault_in`, and
`set_tid_address`, `clone` (`CLONE_CHILD_CLEARTID`) and `clone3` call it where the caller is in a
syscall and a fault may sleep and may read the device. An address the caller cannot write is
accepted all the same - Linux accepts it and the failed write lands at the exit - so no fault is
attempted there. The exit writer itself populates only a `VmaKind::Anon` page; a frame-backed
page still absent is left to `write_user_u32`, whose translation check refuses. `write_pi_word`
takes the same guard: a PI word is resident by the time its holder locked it, and an absent
frame-backed one is refused rather than read under the borrow.

**Pin: `t-clear-tid-lazy` (both machines).** Each section forks a group: the leader names the
word and leaves through `SYS_exit`, the thread door, while a worker keeps the space alive and -
after a settle, the leader leaves immediately - reads the word, reports it through a pipe and
ends the group with a code the parent's `wait` checks. The surface is the one the boot has: when
`/` is ext4 on a block device the program mounts the root device again, lays the two files,
unmounts (dropping that mount's block cache) and remounts per section, so the first data read is
a device read; when `/` is memory (the initramfs) the files live at `/`. Section 1 names a lazy
file page with `set_tid_address`; section 2 names a `PROT_NONE` reserve and replaces it with the
file mapping afterwards, so nothing can prefault it.

Counterfactuals, same tree with the fix removed:

* **x86_64** (ramfs root, one-core one-test boot): section 2 reads the word as `0x0` - the exit
  writer read the file under the borrow and cleared it; with the fix the worker reads
  `0xabababab`.
* **aarch64** (ext4 on `/dev/vda2`, virtio-blk - a device whose read parks): the first section
  ends the machine, verbatim from the serial:

  ```
  KERNEL PANIC: panicked at src/sched/runtime/task.rs:6130:5:
  a task switch was asked for inside a `with_table` closure: that closure must not park, sleep or yield (see `with_table`'s doc, and `docs/notes/` 6.181 for the fault that did)
  ```

  The dump's last syscalls are `set_tid_address` (96) then `exit` (93): the park is the leader's
  exit writer reading the file page under the table. The single-program sweep reports
  `no verdict printed for it` instead of a claim.
* With the fix: the x86_64 one-test boot passes all four claims; `cargo xtask test
  t-clear-tid-lazy --arch aarch64` is `PASS 1 program, 1 lane, kunit 79/0`.

Named divergences: a word named while its destination is not writable, with a frame-backed
mapping appearing at that address later, keeps the file's bytes instead of being cleared
(section 2 measures it); and a PI word in an absent frame-backed page is refused the same way,
which the holder's own lock makes unreachable in practice.

Gate: both arms on the same tree, host `1765/0`; x86_64 `PASS 389 programs, 6 lanes, kunit
492/0`; aarch64 `PASS 388 programs, 6 lanes, kunit 474/0` (`build/gate-cleartid.log`, `EXIT=0`).

## §3.127 A hard poweroff no longer tears an `rmdir`: the journal is on and its commit point is ordered (item 450)

**The damage was measured before anything was changed.** The extracted root partition of an
installed image (`/tmp/opencode/mposprobe/root.ext4`, read with debugfs) carries three dirents
under `.rustup/tmp/m8nlkrdzer3dopje_dir/rust-docs/share/doc/rust/html/` — `alloc`,
`book/second-edition` and `clippy` — naming inodes **1898, 9149 and 9162**. Every one of those
is a directory with `Links: 0`: a live name pointing at an inode the allocator has already
handed back. That is §3.33/§3.34's shape (items 346/347) arriving again, by a different route.
The guest sees it as `can't stat …: Data consistency error` while `rm -rf .rustup/` walks the
tree, and OpenRC cannot create `/var/log/wtmp`: error 117, `EUCLEAN`, which is
`VfsError::Unclean` (`src/uaccess.rs:64`, `crates/err/src/lib.rs:31`) answering a directory read
whose inode is already free. `ERROR: bootmisc failed to start` is the same event one layer up.
Nothing in the guest can reconstruct a zero-link inode; a retry loop only re-reads the damage.

**Why the image arrived there is a build decision, not a stray write.** §3.85–§3.88 made a
syscall's metadata edits one journal transaction, but both `begin_operation` and `end_operation`
returned immediately when `sb.has_journal` was false — and every installed root and sweep
medium was built with `-O ^has_journal,^metadata_csum` (`assets/configs/rootfs.toml`,
`lay_ext4` in `xtask/src/disk.rs`, `xtask/src/config.rs`'s default). On those volumes the
promise was never in force: one `rmdir` dropped its name, two records, two bitmaps, a group
descriptor and the superblock as separate write-back batches in cache-scan order, and the
harness exits QEMU without unmounting. A hard poweroff inside that window is the measured shape.

**The medium can honour a barrier; the writer was not asking for one.** An 8 GiB
`-O ^metadata_csum` image puts an extent-mapped 64 MiB journal in inode 8 (blocks 1081344–
1097727 at 4 KiB blocks, 16384 log blocks), and `Journal features: (none)` means narrow tags.
QEMU's disks use the writeback cache and virtio-blk implements `flush`, so an ordered commit
point is available. Four changes use it:

1. **The journal is on by default.** `rootfs.toml`, `xtask/src/config.rs`, `lay_ext4` and the
   sweep medium now request `has_journal,^metadata_csum`. Mount reads the log's head first:
   replay runs whenever `has_journal && s_start != 0`, and a clean volume (`s_start == 0`)
   reads one block instead of all 16384. A stale `INCOMPAT_RECOVER` on a clean log is cleared
   with the superblock checksum recomputed; the mount becomes writable only after a successful
   replay when `metadata_csum_ok`. A log this driver cannot replay still mounts read-only.
2. **The commit point is ordered behind a device flush.** `journal_transaction` writes the
   descriptor, data and commit block straight to the device (`dev.write_at`, never through the
   cache) and flushes; only then does it write `s_sequence`/`s_start` in the journal superblock
   — the commit point — and flush again; then home blocks and flush; then `s_start = 0` with
   the measured `+1` sequence and a final flush. A crash before phase 2 leaves a log no mount
   replays and untouched homes; a crash after it replays the same transaction again. The head
   is read straight from the device for the same reason the log blocks bypass the cache.
3. **One transaction at a time.** A park-based `JournalGate` (owner token, re-entrant depth,
   waiters) is taken for the whole operation, not just its commit: another core's write-back
   pass cannot send half an edit set, and a second transaction cannot overwrite the log's one
   descriptor. `begin_operation`/`end_operation` take and leave it; nested operations only
   deepen the hold. `update_block` takes it on journaled volumes for non-operation edits too,
   closing the race where an edit slipped in while the gate was being acquired.
4. **The operation's edits are bounded and ordered.** They live in a per-core map outside the
   cache's dirty set, keyed by gate ownership; the owner sees them through its read overlay and
   every affected cache way is forgotten after commit, waiting on in-flight fills. A map over
   `OPERATION_MAP_MAX` (4 MiB, four times the dirty window) commits its current bytes as a
   transaction and starts again while the operation and its gate stay open; because every
   writer records blocks in a crash-safe order, the part that went early is always a **prefix**
   of the operation, never its dangerous tail. `commit_edits` uses `journal_claims`, which
   splits by the log's free range and a descriptor's exact `(block_size - 28) / 8` tag bound
   into several committed transactions, direct-writing only the part the log refuses at all.

**A release-only defect in the overlay, found by the guest.** The owner's read overlay copied the map's bytes into its local buffer inside a `debug_assert!`; a release build strips that call, so every block an operation edited was handed to the writer as **zeros**. Host tests run with assertions on and stayed green, while the aarch64 root - built in `--release` - failed to create even `/mnt/share` with `NoSpace`: the zeroed group descriptor reported no free blocks. The copy is now an ordinary call whose answer decides whether the overlay is used, with a fall-through to committed bytes if the map was drained between the membership test and the read. The guest's root-file pins (`t-xattr`, `t-mknod`) are the discriminator no debug host suite can give.

A descriptor's first tag carries the 16-byte uuid, so a full descriptor is `(len - 28) / 8`
entries; the old `(len - 20) / 8` let the last tag run eight bytes past its block. A block whose
own first word is the journal magic is logged with that word **zeroed** and the tag's `ESCAPE`
flag set, restored by replay; storing the magic would let a torn-tail scanner mistake payload
for a header. A journal declaring `s_wide_tags`/`64BIT` was refused by the writer at this
point, which direct-wrote and flushed instead; §3.128 measures and closes that refusal.

**Pins.** `an_operation_holds_its_blocks_out_of_the_write_back_set` and
`a_nested_operation_commits_once` measure the gate's ownership and re-entrancy;
`an_operation_split_by_its_memory_bound_keeps_both_halves` shrinks the cap so a create crosses
it and checks both prefixes after remount; `a_wide_tag_journal_is_written_directly_not_misparsed`
(renamed `a_wide_tag_journal_takes_a_transaction_instead_of_writing_directly` in §3.128)
checked the refusal left the log's head alone and the bytes on the medium;
`a_stale_recovery_flag_is_cleared_when_the_log_is_clean` checks `INCOMPAT_RECOVER` is cleared;
`an_escaped_log_block_hides_the_magic_and_replay_puts_it_back` reads the escaped copy from the
**data** block (`s_first + 1`, not the descriptor at `s_first`) and replay's restoration; the
`a_crash_in_an_rmdir_leaves_the_name_and_the_inode_together` sweep derives its write count from
a clean run and freezes every write point, asserting the name exists iff the inode is still
allocated. Its counterfactual is the damage above: with the operation and journal off, the name
survives a freed inode. Host `vfs::ext4`: **213 passed, 0 failed**.

Gate: both arms on the same tree, host `1775/0`; x86_64 `PASS 389 programs, 6 lanes, kunit
492/0`; aarch64 `PASS 388 programs, 6 lanes, kunit 474/0` (`build/gate-journal-green.log`,
`EXIT=0`). This machine needed `MPOS_TEST_QUIET=180`: `t-mmap-count` took 84 s in a one-lane
run against a 76 s baseline, so the default 90 s no-output limit fired on the six-lane aarch64
sweep before that program printed; with the wider window every program passed. `cargo xtask
clippy` within the ratchet on all six arms, both fmt workspaces clean.

**Named divergences.** A volume without a journal deliberately keeps the old write-back
behaviour: `begin_operation` returns early and no transaction promise is made, so an existing
pre-fix image is still damaged until it is rebuilt with a journal or repaired by the host's
`e2fsck`. A `64BIT` journal is now written in its own wide-tag shape (§3.128); checksummed
journals remain refused at parse. The writer uses one head position per
transaction and has no wraparound path — a log whose free range is shorter than an operation
splits into committed prefixes, but a wrap is not exercised here (item 441 measured the
reader's wrap separately). `INCOMPAT_RECOVER` is cleared on a clean mount rather than left for
the next checker; a volume whose superblock checksum cannot be recomputed is left alone and
mounted read-only.

## §3.128 A `64BIT` journal is written in its own wide-tag shape (item 451)

**The installed image's journal declares wide tags.** The 8 GiB root partition's journal
superblock reads `Journal features: journal_incompat_revoke journal_64bit`, i.e.
`s_feature_incompat = 0x3` (`INCOMPAT_REVOKE | INCOMPAT_64BIT`), which `dumpe2fs -h` prints as
the two names. The reader had accepted wide tags since §3.116, but `journal_transaction`
refused any journal whose superblock answered `wide_tags()` and returned `false` - so on the
installed image (and the aarch64 sweep root built the same way) **every** metadata operation
fell back to `write_claims` direct writes and flushes. The bytes survived, the all-or-nothing
promise the journal exists for did not: the first crash test after item 450's journal landed
reproduced the original torn-`rmdir` shape under the very journal that was meant to stop it.

**One width, chosen from the superblock.** A narrow tag is eight bytes (`t_blocknr` be32,
`t_checksum` be16, `t_flags` be16); a `64BIT` tag is twelve, with `t_blocknr_high` be32 after
its flags. `descriptor_block_tags(sequence, uuid, entries, wide, block)` lays out the shape the
journal's own bit names, `descriptor_block` delegates with `wide = false`, and both the tag
bound and `journal_capacity` follow the width: `(block_size - 28) / tag` (`/ 8` narrow,
`/ 12` wide), not `/ 8` for both. A narrow descriptor refuses a block number above 32 bits
instead of truncating it; a wide one carries the high word the reader (`descriptor_tags(...,
true)`) reads back. `journal_capacity` asks `superblock.wide_tags()`, mount passes that bit
to the writer, and the old refusal in `journal_transaction` is gone.

**Pins and counterfactuals.** Crate `a_wide_descriptor_the_writer_lays_out_reads_back` round
trips two wide tags including block numbers `0x1_0000_0102` and `0x2_0000_0003`, fills the
descriptor to `(1024 - 28) / 12` entries, refuses one past the bound, and checks the narrow
shape refuses a number it cannot carry. Host `a_wide_tag_journal_takes_a_transaction_instead_of_writing_directly`
mounts `roomy_journaled_volume_wide` (a 20-block log with `INCOMPAT_64BIT`): one committed
claim advances the journal sequence by one (`(before.0 + 1, 0)`), leaves `s_start = 0`, and
the descriptor at log block 1 read back with `descriptor_tags(..., true)` names the claimed
block 90. `a_crash_in_an_rmdir_on_a_wide_tag_journal_is_one_transaction` runs the rmdir crash
sweep over the same log. Counterfactual, with the refusal restored (`build/counter/wide-journal-counter.log`):
`a wide-tag journal takes the transaction` reddens and the sweep reports `name=false
inode=true` after one write - an `rmdir` torn into two direct writes.

## §3.129 A hard poweroff leaves no stale bitmap bit beside a freed inode or a written file (item 451)

**First defect: a freed extent inode was zeroed under `EXTENTS_FL`.** With the journal
actually committing, the probe's hard poweroff in `mkdir`/`rmdir` churn was consistent, but
`e2fsck -fn` on a copy whose `rm -rf .rustup/` had freed thirteen of the sixteen inode records
in table block 1613 (inodes 9156-9168) answered `Inode 9153/9154/9155 seems to contain
garbage. Clear?`, and `e2fsck -fy` then deleted the three **live** files sharing that block
(`/root/.profile`, `/root/.cargo/env`, a `cargo-miri` symlink; `build/counter` and
`/tmp/opencode/fix.log`). e2fsck's `check_inode_block_sanity` (`lib-inode.c
extent_head_looks_insane`) counts every record whose `i_flags` carries `EXTENTS_FL` over an
unparsable header, and once more than half of a block's records are insane it marks the block
`EXT2_ET_INODE_IS_GARBAGE` without looking at link counts. `Core::free_inode` zeroed
`i_block[0..15]` and kept `INODE_EXTENTS_FL`, so freed inodes poisoned the block. Linux's
`ext4_free_inode` re-initialises the root header; a scratch `mke2fs` image freed the same way
carries `0a f3 00 00 04 00 00 00 ...` (`EXTENT_MAGIC`, zero entries, `eh_max = 4`, depth 0).
The fix writes that empty-but-parsable header after the zeroing when `INODE_EXTENTS_FL` is
set; mode, owner, flags and times still stay as the checker names the record.

**Second defect: an operation folded dirty cache from a prior write.** The crash probe then
exposed a poweroff after completed `create` + `write_at` pairs leaving e2fsck's block bitmap
differences (`+(blocks)` and a free-block count that disagreed): an inode named a data block
whose bitmap bit was still `0`. `write_at` is not an operation: its block bitmap, group
descriptor, superblock and inode records sit in the cache's dirty set. The **next** create
opens an operation whose map builds on `cached_block`; where the two share an inode-table
block or the superblock, the create's transaction committed those dirty bytes too, while the
companion block-bitmap block stayed only in memory. The power loss then lost the bitmap edit
and kept the inode pointing at its block (other writes lost completely stayed size 0 - a
consistent old state). `begin_operation` now calls `flush_all()` under the journal gate
before opening its map, so every earlier non-operation dirty edit is committed in its own
transaction and the operation's base is committed bytes. The host fixture reproduces both
halves exactly (12 create/write pairs; before the fix inodes map blocks 14, 17, 18 ... whose
bits are clear and inodes 16, 20, 24 lose their size).

**Pins.** `a_freed_inode_keeps_a_parsable_extent_tree` creates twelve files and unlinks eleven
in a 4-record inode-table fixture (three freed records beside a live one), checks the live
file reads and rejects any block with more than half its records unparsable; its counterfactual
(`build/counter/freed-header-counter.log`) reads `inode-table block 8 holds 4 unparsable
freed trees of 4`. `a_power_loss_keeps_a_written_files_blocks_marked_in_the_bitmap` walks every
live extent's blocks after dropping the mount (the power loss) and requires each bitmap bit
set plus at least one write persisted; its counterfactual
(`build/counter/powerloss-counter.log`) reads `inode 13 names block 14 whose bitmap bit is
clear after the power loss`. The installed-image probe (`/tmp/opencode/rm_check3.py`,
`build/rm3-run.log`) boots, creates 200 files, removes the tree, starts `mkdir`/`rmdir` churn
and quits QEMU mid-loop: `e2fsck -fn` after the crash is exit 0; the next boot replays and
removes the crashed tree with exit 0, writes and cats a new file; `e2fsck -fn` after that is
exit 0 (`RESULT: PASS`).

Gate: both arms on the same tree, host `1779/0`; x86_64 `PASS 389 programs, 6 lanes, kunit
498/0`; aarch64 `PASS 388 programs, 6 lanes, kunit 474/0` (`build/gate-ext4-129.log`,
`EXIT=0`); `cargo xtask clippy` within the ratchet on all six arms, both fmt workspaces clean,
`cargo xtask depgraph` unmoved.

**Named divergences.** A volume without a journal keeps the old cached write-back behaviour;
a file write is not itself an operation and its dirty cache is committed when the next
operation opens, a forced flush runs, or the dirty watermark trips, so a power loss before
that loses the whole write (the old committed state) rather than tearing it. Checksummed
journals remain refused at parse.

## §3.130 Every metadata edit is one operation: the exchange doors, the record setters and `truncate` (item 459)

**The user's `rm -rf .rustup/` answered `Data consistency error` again, on an image item 450
and item 451 had already fixed.** The repro is the one §3.127 measures - boot the installed
image, churn, hard poweroff (the harness kills QEMU without the guest unmounting), boot again,
`rm -rf` the tree - and the guest's second walk answered **21 lines of `can't stat …: Data
consistency error`**. `e2fsck -fn` on the extracted root named the
damage: `目录 inode 9523，块 #1，偏移量 248：目录已损坏` - a **corrupted directory block**, not
§3.33's links-0 dirent. The block's walk shows the shape: the valid entry stream with eleven
12-byte regions carrying the *previous* version's bytes - each a four-byte inode field's worth
of shift past the holes the edits leave - i.e. a block that is a **mix of two versions**.

**The doors that could produce it were found by audit, not by the symptom.** §3.85–§3.88 made
a syscall's metadata edits one journal transaction, and every door that edits metadata takes
the operation - `create`, `unlink`, `rmdir`, `rename_*`, `symlink`, `link`, `create_tmpfile`.
Three groups did not:

1. **The exchange doors.** `exchange_children` (one directory) and `exchange_with` (two) do
   their four-byte `inode`-field rewrites and their inode-record writes with no
   `begin_operation`/`end_operation` around them.
2. **The inode-record setters.** `set_owner`, `set_mode`, `set_flags`, `set_times` and
   `touch_atime` each write the record straight through `update_block` - and a copy that
   preserves modes and times (rsync -a, the shape `.rustup` arrives in) calls them on every
   file.
3. **`truncate`.** The inode record, the allocator's bitmap and group descriptor and the data
   blocks a grow or a repack touches were all edited outside an operation.

**What that costs is the write-back path's whole atomicity.** An edit made outside an
operation lands in the cache's **dirty set**, and a write-back pass writes it - a whole block
per claim, but the pass's set is taken in cache-scan order, its base is whatever the cache way
held when the edit was made, and the device sees each block as one write with no commit point
behind it. A hard poweroff inside that window leaves whatever half of the set reached the
medium: here, a directory block carrying the new stream with the old stream's bytes in the
holes the four-byte rewrites left - and the next `stat` of that directory answers `EUCLEAN`
through the same door §3.33 measured (`lookup` refusing a name whose inode is damaged).

**The fix is the operation, on all three groups** - `begin_operation`/`end_operation` around
the exchange doors' edits, around each setter's record write, and around `truncate`'s whole
body - so every one of those edits is collected in the operation map and made durable as one
journal transaction, the same promise §3.127 gives the other doors. The map's prefix split
(§3.127) keeps `truncate`'s large edits inside the bound, and the setters' edits ride the
operation exactly as `utimens`'s do.

**Pin.** `a_crash_in_an_exchange_leaves_the_two_names_together` sweeps every write point of
one exchange on a journaled volume: both names must survive the crash (the exchange's first
step clears one entry, and a crash must not leave that cleared name behind) and the pair must
be wholly as it was or wholly swapped - never half-exchanged. The host fixture's write-back
pass journals the same edits, so the pin is a coherence regression rather than a discriminator
of the operation on the fixture; the discriminator is the installed image below.

**Verification, and its limit.** The failing run is the user's own image: the second boot's
`rm -rf` answered 21 EUCLEAN lines and `e2fsck -fn` named inode 9523's block 1 (measured
2026-12-15; the scratch logs were pruned by the gate). On the same image, a second churn-then-poweroff run with the fixed kernel
- create + chmod + utime, 200 iterations, SIGKILL mid-churn - added **no new error**: the
post-poweroff `e2fsck -fn` still named only the pre-existing inode 9523, and the second boot's
`rm -rf` of the churn tree answered **zero EUCLEAN**. A fully clean
end-to-end boot could not be completed in this session and is recorded as a named divergence:
a fresh rootfs install now fails because the Alpine repository no longer serves
`libxml2`/`so:libxml2.so.2` (`apk add failed after 4 attempts`), so
the repaired base-Alpine image is the cleanest baseline available (host `e2fsck -fy`, then
`e2fsck -fn` exit 0, `824 files`) and that image's serial getty is disabled (the failed install
never ran this build's console-config step). The host suite and the gate below are the
mechanism's pins; the installed-image end-to-end run remains the open measurement.

Gate `build/gate-ext4-130.log` exit 0: host `1779/0`, x86_64 `PASS 389 programs, 6 lanes,
kunit 528/0`, aarch64 `PASS 388 programs, 6 lanes, kunit 504/0`. Host `vfs::ext4` 217/0 (the
pin above); full host suite 1025/0; `cargo xtask clippy` within the ratchet; `cargo xtask
depgraph` 8/8; both fmt workspaces clean.

## §3.131 A 4 KiB-block volume journals block 0, and the parser refused it (item 464)

**The symptom.** A guest that was hard-killed mid-write came back with its root mounted read-only:
`touch` answered `Read-only file system` (EROFS) for everything, and the next boot's line was

```
ext4: journal replay failed (the journal is not a log this driver can replay); mounted read-only
```

It was not silent - the line is there - but it was *unexplained*: the same volume that had just
written it refused its own log, and `mount` still said `rw`.

**What it was not.** The mount's own mode words, printed at mount time on the crashed image:

| word | value |
|---|---|
| `must_read_only` (superblock) | false |
| `needs_recovery` | false |
| `has_meta_bg` | false |
| `metadata_csum_ok` | **true** (the volume carries no `metadata_csum`; stored csum `0x0`) |
| `recovery_failed` (this mount) | **true** |

So the read-only mode came from `replay_journal`, not from `metadata_csum_ok` and not from the
format's `must_read_only` - the branch §12.10's neighbour had been suspected of.

**What it was.** The journal's superblock named a transaction (`s_start = 1`, `s_sequence =
182991`) whose descriptor block was whole - magic, type, sequence all correct - but whose tag
array `descriptor_tags` refused. The refusal was one rule:

```rust
let blocknr = low | (high << 32);
if blocknr == 0 { return None; }        // "a tag that names block 0"
```

and the first tag of every transaction on this volume names **block 0**, because
`dumpe2fs -h` says `Block size: 4096`, `First block: 0`: the superblock's home *is* block 0
(`s_first_data_block` 0), and every transaction that touches the free counters journals it. A
boot's own write loop therefore wrote descriptors its own replay refused. `debugfs -R
"logdump -a"` reads the same descriptor as six tags and a commit block; `e2fsck` replays past
it. The rule was a torn-array heuristic ("a zeroed tag array is a torn descriptor, and a torn
descriptor looks like block 0") that cannot tell the two apart - and on a 4 KiB-block volume the
legal case is the common one.

**The fix.** The rule is gone; the checks that can tell the difference stay. A zeroed tag array
carries no uuid, and the uuid test refuses it at the first tag and at a zeroed tail behind a
whole one - which is exactly the shape the user's `a_torn_descriptor_after_a_committed_
transaction_keeps_the_prefix` builds.

**After**, the same crash and the same probe:

- the boot's console has no `journal replay failed` line;
- the root mounts `rw`, `touch` answers `WRITE-OK`, and 7051 of the churn loop's files are back
  (the uncommitted tail is lost, which is what a commit point means);
- `e2fsck -fn` on the image names **only** the pre-existing `/usr/bin` inode 27 damage described
  below - no new error from the crash.

**Named, not fixed.** The image carries a *pre-existing* directory defect at `/usr/bin`
(inode 27, block 3 at offset 56: a dirent with `rec_len` 0 whose tail bytes are a fragment of a
`pkg…` name, and a stray `7` in the previous entry's padding). Its mtime is the image assembly
time, it is in a directory this round never wrote, and it survives the incremental image updates
the same way §3.130's inode 9523 did - so it is inherited damage from before this build, not a
new one. It is also why `e2fsck -fn` aborts before checking the directories this round *did*
write; a from-scratch image (`cargo xtask clean` without `--keep-target`, then a full install)
is the discriminator, and the Alpine mirror no longer serving `libxml2` is what blocks it
(§3.130's named divergence).

**Pins.** `crates/ext4` `a_descriptor_may_name_block_zero` (a descriptor whose first tag is block
0, with the uuid behind it, reads back both tags) and `a_zeroed_tag_array_is_refused` (the torn
shapes the old rule was for, still refused - at the first tag and at a zeroed tail);
`vfs::ext4::tests::a_log_that_names_block_zero_is_replayed` mounts a fixture whose committed
transaction names block 0 and asserts the mount is **read-write** and the block landed.
Gate `build/gate-block0.log`: host `1793/0` (the two new `mpos-ext4` cases included),
`cargo xtask test --arch x86_64` `PASS 389 programs, 6 lanes, kunit 528/0` in 116 s (previous
60 s; this sweep rebuilt the image and ran on a cold page cache), `cargo xtask clippy` within
the ratchet, both kernel targets build, both fmt workspaces clean.
