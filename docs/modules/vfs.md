# vfs

**Home:** `src/vfs/` · **Owns:** inodes, name edges, mounts and path resolution, the per-process descriptor table, and every filesystem behind them — the real ones, the pseudo ones, and the anonymous objects a descriptor reaches (pipes, epoll, timerfd, eventfd, signalfd, inotify, memfd, mqueue, dma-buf, locks).

## What it owns

The seam of the whole module is the `Inode` trait in `src/vfs/mod.rs`. Everything above it — resolution, the fd table, the syscall layer — speaks only `Arc<dyn Inode>`; everything below it (ramfs, the ext4 driver, the tar initramfs …

## Key files

Grouped by area, because "where do I put this change" is the question the page exists to answer.

## Contracts

The traits other layers are allowed to name are in `src/vfs/mod.rs`:

_Anchors:_
- (`frame_at`, `identity`) that closed the `mm → vfs` cycle (V-13, `docs/notes/` §11.1/§11.2; the
- - **The `vfs ↔ console` pair is broken** (V-4, `docs/notes/` §11.1.4 / §11.2 Step D): the emulator, the
- - **The `syscall/linux/fs.rs` split** (Phase 11 E, `docs/notes/` §11.2 Step E) is why the path/file
- `docs/ARCHITECTURE.md` §2/§3 for the edges and §9 for the debt audit; this page does not restate

## What userspace sees

The syscall gate is `src/syscall/linux/fs/` (one row per handler in docs/uapi/ §1), but the families it serves are this module's objects. The rows this module owns in `docs/uapi/`:

_Anchors:_
- - **Device-`ioctl` families** (docs/uapi/ §2): `'V'` virtual consoles (`vfs/tty.rs`
- - **Flag words** (docs/uapi/ §3): the inode attribute flag vocabulary

## Pins

For the pin rule (a counterfactual test, never `#[ignore]`), see AGENTS.md §3.

_Anchors:_
- `memfd`, `dmabuf` and `vcmux` are deliberate (§8 of `docs/ARCHITECTURE.md`).

## Evidence and open work

The reasoning and the measurements live in the docs above this directory; this page points at them rather than re-arguing or restating numbers.

_Anchors:_
- - **Why the code is shaped this way** — `docs/notes/`: §11.1.1 and §11.2 Step B1 (the `Inode`
- - **What is left** — `docs/ROADMAP.md`: the P3 Filesystem line, §10.5 (the ext4/virtio-blk read
- - **The edges themselves** — `docs/ARCHITECTURE.md` §2 (module graph) and §3 (what each layer

