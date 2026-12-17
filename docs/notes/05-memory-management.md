# §5 Phase 5: Memory Management Enhancements (Medium Priority)

Part of the split `docs/notes/` evidence library — routing for every `§N.M` pointer is in
[index.md](index.md). Section numbers are unchanged from the original `NOTES.md`.

## Phase 5: Memory Management Enhancements (Medium Priority)

### 5.1 Shared Anonymous mmap — **DONE**

`mmap(MAP_SHARED | MAP_ANONYMOUS)` is a *shared object*, not a private range: the mapping is a frame-backed VMA over a fresh unnamed `Memfd` - the same frame store `memfd_create` hands out, with real pages grown on demand, refcounted and …

### 5.2 madvise — **DONE**

`madvise` answers `EINVAL` for a range whose start is not page-aligned (Linux's rule) and recognises the `MADV_*` advisories, of which one now does something: `MADV_DONTNEED` walks the range and drops the pages a VMA covers, leaving the …

### 5.3 Process_vm_readv / Process_vm_writev — **DONE**

`process_vm_readv(310)` and `process_vm_writev(311)` are implemented in `proc.rs` (`handle_process_vm_readv`/`_writev`), walking two iovec arrays in step to move bytes between the caller and a remote task's address space. Used by debuggers …

### 5.4 The occupancy question forgot a whole class of mapping — **DONE**, and it was killing the desktop

Every "is this address free?" question in this kernel funnels through one function, `Mm::vma_gaps` (it is what `vma_range_free`, `mmap`'s hint check, `MAP_FIXED_NOREPLACE`, `free_range`'s cursor search and `mremap`'s grow all ask). It …

### 5.5 `mseal(2)` — a span that may not be unmapped, resized or reprotected — **DONE** (2026-10-28)

`mseal(2)` is the call that lets a program promise its own address space will not change: seal the text, seal a JIT's code, seal a framebuffer nobody may unmap. This kernel had no arm for it (the number `462` was unserved), which is one of …

_Anchors:_
- Full record: [`docs/uapi/`](../uapi/05-work-list.md) §5.1 item 118.

### 5.6 `mmap` of a node with no pages is `ENODEV` — **DONE** (2026-11-13)

A user reported `mkfontscale` dying in the guest. The kernel's own fault report named the whole story in three lines:

_Anchors:_
- Full record: [`docs/uapi/`](../uapi/05-work-list.md) §5.1 item 271.

### 5.7 `/dev/zero` maps, and what it maps is anonymous memory — **DONE** (2026-11-15)

`§5.6` left one name behind, in its own closing sentence and in four other places that quoted it: "`/dev/zero` still answers `ENODEV` where Linux maps it (it needs a zero-page mapping operation, named rather than faked)". That was honest …

## The exec image is demand-paged (2026-11-29, item 433)

`execve`'s last eager act - item 272 bounded the *reading* of an image, but `map_image` still read and placed **every page of every `PT_LOAD` segment inside the call** - is replaced by Linux's `load_elf_binary` shape: one file-backed VMA …

_Anchors:_
- (`docs/notes/07-device-drivers.md` §7 R.9's last open tail). Both machines now

### 5.8 A VMA merge asked the mount table under the VMA lock — **DONE** (2026-12-17)

Running `alacritty` inside `weston-terminal` on the weston DRM desktop froze the machine; the
serial wire stopped answering and all four vCPUs sat in kernel spin loops. Reproduced with
`weston --backend=drm -- weston-terminal --shell=...` running an alacritty output workload
and a `/proc` reader, and read live through QEMU's gdbstub (HMP `gdbserver`):

| CPU | RIP | waiting on |
|---|---|---|
| 0 | `table_hold::<..., procfs::current_fs_context>` | `TABLE_OWNER` (memory value 3) |
| 1, 3 | `table_hold::<(), child_signal::charge_cpu>` | `TABLE_OWNER` |
| 2 | `<Mm>::mapped_pages` | the `Mm::vmas` lock (`Reentrant` owner 1, depth 1) |

The locks formed a cycle. CPU 0 held its `Mm::vmas` lock inside `VmaTable::insert` ->
`merge_at` -> `Vma::abuts` -> `VmaKind::same_object` -> `FilePages::same_as` ->
`FilePages::identity`, which called `vfs::mount::dev_of_inode` -> `caller_table` ->
`process_fs_context` -> `sched::current_fs_context` -> the task table lock. CPU 2 held the
task table lock in `procfs::snapshot_of` (a `/proc/<pid>/stat`/`status` read inside
`with_table`) and called `task.mm.mapped_pages()`, which takes the `vmas` lock. The table ->
vmas direction is the ordinary one (page faults take the table in `claim_object_page` and
ask `mm.vma_at`; procfs snapshots count `mapped_pages`), so the single reverse edge in
`identity` closed the ABBA: cores 1 and 3 then entered the table lock in their timer tick
(`charge_cpu`) with interrupts masked and joined the wait.

**The fix** moves the mount-table answer out of `identity` to the moment a mapping object is
created:

* `vfs::filepages::FilePages` stores `dev: u64`, supplied by its caller or resolved once in
  `new`; `identity` now reads that cached word and the inode's number.
* `vfs::MappedInode` resolves `None` once in `new` instead of in `identity` (the `memfd` and
  `/dev/zero` paths passed `None`).
* `vfs::InodeSource` caches the device at construction (`page_object` hands it to
  `FilePages`; `identity` uses it), so an exec image's mapping needs no lookup under any lock.
* the private-file `mmap` path in `proc.rs` passes the descriptor's own device (`File::dev`,
  label path, or mount fallback) into `FilePages::new`, the same rule the frame-backed branch
  already used for `MappedInode`.

**After**: the reproducer (alacritty printing 4000 lines and then a `ps`, a continuous
3000-line loop for >45 s, 60 lines typed into an interactive alacritty over QMP, and 20
sequential `alacritty -e /bin/true` launches) all complete with the shell responsive. A host
test, `vfs::tests::a_mapped_inodes_identity_uses_the_device_captured_at_creation`, pins that
`identity` answers the cached device with the inode number (`MappedInode` is the host-built
twin of `FilePages`; the latter is machine-only).

Gate `build/gate-vma-lock.log`: host unit tests 1796/0, `cargo xtask test --arch x86_64`
`PASS 390 programs, 6 lanes, kunit 528/0` in 79 s, `cargo xtask clippy`
within the ratchet, both kernel targets build, both fmt workspaces clean.

### 5.9 Lock classes are enforced at acquisition — **DONE** (2026-12-17)

§5.8 was not a missing cache: the two locks were each right on their own, and the bug was one
edge taken in the wrong order. The class list in `src/sync/mod.rs` said the order was a review
rule; now a lock that carries a class checks it when it is taken.

* `mpos_spin::enter_class(class)` records the highest class held on this core (in
  `crates/spin/src/lib.rs`, at `CLASS_MAX[core]`), returning a `ClassGuard` that restores the
  previous high-water mark on drop. Taking a class lower than one already held panics with
  `lock order violation: class {class} acquired while class {prev} is held`, before the lock
  spins instead of after all cores have joined the deadlock. Class 0 is an unranked leaf; it
  is neither checked nor recorded.
* `Locked::new_in_class(class, value)` and `RefLock::new_in_class(class, value)` enter the class
  before the lock is acquired and keep the guard in the lock guard (also on the re-entrant
  path). `new` keeps class 0.
* The classes live in one place, `src/sync/mod.rs`: scheduler 10, **task table 20**, **address
  space (VMA table) 25**, inode/cache 30, device queue 40, frame allocator 50, console 60. The
  task table takes its class at `table_lock_take` (its `TABLE_OWNER` is a hand-written lock, not
  a `Reentrant`), and `Mm::vmas` is constructed with `RefLock::new_in_class`: table -> vmas is
  allowed, vmas -> table now refuses before spinning. `src/sync/spin.rs` re-exports
  `enter_class`/`ClassGuard` with the rest of the leaf.
* The check runs in the machine build and in `mpos-spin`'s own tests. Host library test
  binaries run several test threads through one `core_token`, so the host build of the leaf
  leaves `CLASS_CHECK` off rather than report another test's guard as this core's; the pin is
  `mpos-spin`'s `a_ranked_lock_refuses_a_lower_class_while_a_higher_one_is_held`, which nests
  20 -> 25 successfully and catches the panic for 25 -> 20, then confirms both guards restore
  the core's high-water mark. Only ranked locks are checked: an unranked lock nested with a
  ranked one still relies on review, so each cross-subsystem lock added later takes a class.

Gate `build/gate-lock-class.log`: host unit tests 1797/0 (the new leaf test included), `cargo
xtask test --arch x86_64` `PASS 390 programs, 6 lanes, kunit 528/0` in 104 s, `cargo xtask
clippy` within the ratchet, both kernel targets build, both fmt workspaces clean.

