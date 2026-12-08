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

