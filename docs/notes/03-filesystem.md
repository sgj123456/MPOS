# §3 Phase 3: Filesystem Enhancements (Medium Priority)

Part of the split `docs/notes/` evidence library — routing for every `§N.M` pointer is in
[index.md](index.md). Section numbers are unchanged from the original `NOTES.md`.

## Phase 3: Filesystem Enhancements (Medium Priority)

### 3.1 Hard Links — **DONE**

`linkat` creates a real second name (ext4 adds a dirent and bumps `i_links_count`;
ramfs shares the `Arc<dyn Inode>`), `unlink` decrements and frees only at zero,
and `stat`/`statx` now report the true `st_nlink` (ext4 via `Inode::nlink()`,
other kinds falling back to the `.`/`..` convention).

**Changes**:
- Add `link_count()` and `add_link()` / `rm_link()` to `Inode` trait
- ext2/ext4: implement `i_links_count` in on-disk inode, decrement on unlink, free when zero
- ramfs: share `Arc<dyn Inode>` across directory entries
- Test: `ln file1 file2 && echo test >> file2 && cat file1` shows same content

### 3.2 File Locking (fcntl F_SETLK) — **DONE**

POSIX record locks are real: a global table keyed by `(dev, ino)`, each entry
`{owner, pid, class, kind, [start,end), ofd}`, in `src/vfs/locks.rs` (the range
math, conflict rule and split-on-relock are host-tested). Both lock families live in
that one table but never see each other - a `class` of `Record` (`fcntl`
`F_SETLK`/`F_GETLK`/`F_SETLKW`) and `Whole` (`flock`) conflict only within the
class, as Linux defines the two to be independent. `F_SETLK` takes or drops a
byte range and refuses a blocked request with `EAGAIN`; `F_GETLK` reports the
first conflicting lock (its kind, range and holder pid) or clears to `F_UNLCK`;
`F_SETLKW` blocks and wakes on release. `flock(LOCK_SH|LOCK_EX|LOCK_UN)` covers
the whole file (`[0, infinity)`), shared/exclusive arbitration identical to the
record locks, and blocks unless `LOCK_NB`. A holder that dies is pruned on the
next grant/query.

`owner` is deliberately *not* the same thing in the two classes, because Linux
draws the line in two places: a record lock is owned by the thread group, a
`flock` by the open file description (the `Arc<File>` the fd table shares, so a
`dup` shares the lock and a second `open()` does not). The two owners are
released by two different events, and the close path asks both: `drop_on_close`
takes the process's POSIX record locks on **any** close of a descriptor to the
file (the rule that surprises people), and `drop_with_description` takes the
description's own - its `flock` and its `F_OFD_*` lock - on the close of the
**last** descriptor referring to it, which the close path knows from the
description's reference count after the descriptor is gone. The second half is
Linux's since 2026-10-16 (§15.16 carried the divergence and its measurement
first, and `t-filelock` now pins the rule: a fresh `open()` still finds each
class in the way after a `dup`'s close). `t-filelock`
(`user/abitest/src/bin/t-filelock.rs` before S6 batch 11) pins both, with the
contending-second-`open` and the sharing-`dup` cases side by side.

**The third ownership model, `F_OFD_*`, is a record lock the description owns.**
Linux numbers the open-file-description twins `36..=38`, straight after
`F_GETLK`/`F_SETLK`/`F_SETLKW`, and they are the same byte-range request in the
*same conflict domain* - an OFD lock refuses a POSIX one and the reverse - but
their owner is the open file description rather than the thread group, so two
independent `open()`s of one file inside one process contend while a `dup`
shares. Every clause was measured on the host before the shape was written
(`docs/notes/probes/probe_ofd.c`): the independent second `open()` answers
`EWOULDBLOCK`, the `dup` takes it, a POSIX lock through the second description is
refused by the OFD holder, and `F_OFD_GETLK` reports `l_pid = -1` - there is no
process to name, which is exactly why Linux's `locks_translate_pid` returns `-1`
before it ever translates. The implementation is one `ofd` flag on the lock
entry (the owner is `File::ofd()`, the same description identity `flock` keys on)
and one arm each in the `record_lock` set and query paths; `F_OFD_GETLK` is
`F_GETLK` minus the translation. Pinned by `t-filelock`'s nine new claims on both
machines.

The `F_OFD_*` lock shares the `flock`'s release rule rather than needing one of
its own: both are the description's, so both go with the **last** descriptor
(`drop_with_description`, the same call the close path makes for the `flock`) -
case D of `docs/notes/probes/probe_ofd.c` is the measurement (an OFD lock survives
`close(dup)` on a real host), and `t-filelock` pins it beside the `flock`'s.

**Gate.** x86_64 `=== SUMMARY pass=173 fail=0 (173 built)` with `mpos-kunit 32
passed, 0 failed` and exit 33; aarch64 `=== SUMMARY pass=172 fail=0`, the same 32
cases, exit 0. The program counts did not move - the new verdicts are nine more
`ok:` lines inside `t-filelock`, whose `flock`/POSIX half is unchanged. The
host-side lock test `an_ofd_lock_is_a_record_lock_owned_by_the_description`
lands with the `ofd` flag; clippy reports nothing on either bare-metal target or
the host lib, and `cargo xtask depgraph` is within the ratchet with no edge
added.

**Gate, 2026-10-16 (the release rule).** x86_64 `=== SUMMARY pass=175 fail=0
(175 built)` with `mpos-kunit 32 passed, 0 failed` and exit 33; aarch64
`=== SUMMARY pass=174 fail=0`, the same 32 cases. The program counts did not
move again - `t-filelock` is 26 `ok:` lines on both machines, byte-identical -
and three host unit tests land with the two pure release functions
(`a_close_takes_the_processs_record_locks_and_no_more`,
`the_last_close_takes_the_descriptions_own_locks`,
`the_two_closes_divide_the_table_between_them`). The counterfactual is exact:
with the description's release moved back to any close, `t-filelock` is the
sweep's one red and the two new claims are precisely the two that fail.

*Not a gap:* `read`/`write` do not consult the lock table, which is what Linux
does. These are **advisory** locks: nothing refuses a `read` that walks over
another process's `F_WRLCK`. Linux's mandatory mode is a per-file opt-in -
setgid with the group-exec bit cleared, on a mount that allows it - and is
documented as broken and deprecated; adopting it here would be a divergence
rather than a completion. What the two families *are* used for here is
cooperation: `apk` and `fish` take the locks, and callers that hold one refuse
the other.

### 3.3 File Timestamps — **DONE** (ext4; ramfs legacy calls remain)

`utimensat`/`futimens` now store the access and modification clocks on ext4
(`Inode::set_times`), stamping `ctime` to the current time as the metadata
change it is; `stat`/`statx` report the three clocks separately (ext4 keeps
`i_atime`/`i_mtime`/`i_ctime` on disk) instead of collapsing them to mtime.
`open`/`write`/`truncate` bump mtime/ctime; a fresh inode is created with all
three set.

**The access clock landed on 2026-10-27**, closing this section's last named
"not bumped" gap. It took three facts that a single "update atime on read" would
have got wrong, and each was measured on a current host first
(`docs/notes/probes/probe_atime.c`, Linux 7.2.11; the uid-drop half in a container's
root):

* **`relatime` compares `<=`, not `<`, and it asks mtime as well as ctime.** A
  freshly created file - three equal clocks - *does* move its atime on the first
  read. The old `ext4` body used `atime < ctime` and never asked mtime, so a new
  file's first read left the clock alone;
* **`/tmp` is a tmpfs and tmpfs is `strictatime`**, not relatime: even an atime
  `utimensat` wrote into the *future* is pulled back to the read's moment. An
  ext4 mount leaves that future value standing. The two filesystems really
  answer differently, so they spell their own rule;
* **`O_NOATIME` is a promise a stranger may not ask for.** It suppresses the
  update, and an open that asks for it without owning the file or holding
  `CAP_FOWNER` is `EPERM` - at the *open*, after `may_open`'s `EISDIR`/access
  refusals, which is Linux's `do_dentry_open` order.

**The landing** moved the update out of `ext4::read_at`, where it could not see
a description, into `File::read` - the one door `read`, `pread`, `readv` and
`preadv` all come through - behind a new `Inode::touch_atime`. The default is
`Ok(())` (a virtual node invents no clock); `ext4` spells relatime over its
on-disk `i_atime`, and `RamFile` spells strictatime over three in-memory clocks.
The ramfs regular file now keeps atime/mtime/ctime apart; its directory,
symlink, socket and device nodes still fold atime into mtime, which is named
below. `O_NOATIME` is a `File`-carried open flag (`O_NOATIME`, the same number
on both machines) and the owner/`CAP_FOWNER` question is asked once at
`open_opt`. `vfs::now_seconds` is the one clock both drivers stamp with.

**Pin**: the new **`t-atime`**, 7 claims on both machines (the host's own Linux
first, `MPOS_ON_HOST=1`): a fresh file's first read moves atime; a read moves
nothing else; an older atime moves; a *future* one is pulled back (strictatime);
`O_NOATIME` leaves it; the plain description beside it still moves it; and a
65534 stranger's `open(O_NOATIME)` is `EPERM`. The relatime half - "a future
atime stands, a second read moves nothing, a day-old one moves" - is pinned by
the rewritten `vfs::ext4::tests::relatime_moves_atime_only_when_something_has_happened`,
because the sweep machine has no disk to read an ext4 file from.

**Counterfactuals, both run**: with `File::read`'s call deleted, x86_64
`pass=212 fail=1`, exactly the three moving claims red; with the `O_NOATIME`
flag ignored and the open's authority check deleted, exactly the two
`O_NOATIME` claims red. The controls (mtime/ctime unchanged) stay green in both.

**Gate**: x86_64 `pass=213 fail=0`, aarch64 `pass=212 fail=0`, `mpos-kunit 34
passed, 0 failed` on both; host suite 640; `test-host` 201/227.

ramfs/tmpfs's directory, symlink, socket and device nodes still keep one clock -
stamped at creation and by writes, truncates and directory-entry changes - which
is what stopped OpenRC's deptree freshness check from reading every `/run` file
as 1970. The legacy `utime` and `futimesat` now store
through the same `Inode::set_times` path. devtmpfs's device nodes keep them
too, both of the kinds it publishes - the node the filesystem makes around a
driver, and the block node, which was the one a boot's own refusal named -
along with every other node holding a `NodePerms` (the console tty,
`/dev/tty0`, the controlling-tty alias, `/dev/ptmx`, the DRM card, `/dev/fb0`,
`/dev/uinput`, the evdev nodes). A node reports zero until something stamps it:
Linux's devtmpfs stamps one at creation, and there is no mount-time number here
to give a node that arrives when its driver registers it. What stayed outside
longest was devfs's own directories, symlinks and socket names, which hold no
`NodePerms`; they now keep both clocks in a `Clocks` of their own, the refusal a
desktop still showed having come from that pass, and the trait's default became
`EPERM` rather than `EOPNOTSUPP`, which is the only refusal Linux gives this
call (docs/uapi/ §5.1 item 13, §15.32, §15.35).

**Changes**:
- Add `atime`, `mtime`, `ctime` fields to `Inode` trait (or a `Metadata` struct)
- ext2/ext4: store in `i_atime`, `i_mtime`, `i_ctime` on disk
- ramfs: store in `RamInode` behind mutex
- `stat` returns real timestamps
- `open`/`write`/`read`/`mkdir`/`unlink` update mtime/ctime

### 3.4 Permission and Ownership Model — **DONE** (fully Linux-aligned)

`chmod`/`chown` store real values and every access path enforces Linux's model:
- ext4 persists `i_uid`/`i_gid`/`i_mode` (read into `Inode::mode`/`owner`, written by `set_owner`/`set_mode`); ramfs keeps them in memory.
- `stat`/`fstat` return the stored uid/gid/mode.
- `open()`/`truncate` and the create/remove/`link`/`rename` paths call `vfs::may_access` → `may_as(current_owner, ..)`: root (euid 0) gets Linux's `CAP_DAC_OVERRIDE` — every check passes **except** execute on a non-directory with no x-bit for anyone (so even root gets `EACCES` running a `0644` file, and `access(X_OK)` on one is `EACCES`); otherwise the owner/group/other `rwx` triads gate `R_OK`/`W_OK`/`X_OK`, with the group triad matched against the effective gid **and the supplementary groups**, exactly like Linux.
- Directory **search** (`may_search`, `X_OK` on each path component) is enforced during resolution (`mount.rs`, `open`), not just on the final node.
- The sticky bit gates name removal; `access`/`faccessat` use real ids unless `AT_EACCESS`; `setuid`/`setgid` execution and `chmod`'s clearing of those bits by a non-owner follow Linux.
- A filesystem that keeps no modes (`keeps_modes() == false`) is not policed, so invented permissions never refuse.
- **devfs nodes keep modes and owners now.** Before this a `chmod` on any device
  node answered success and stored nothing — udev's `MODE=`/`GROUP=` rules were
  logs, and `stat` showed a number no check ever read. Every `/dev` inode class
  (the generic stream node, the ttys, the DRM card and its leases, evdev,
  `uinput`, `fb0`, `ptmx`) carries a `devfs::NodePerms` and answers
  `keeps_modes() == true`, so the triads below decide what the device really
  means.
- **They are born with devtmpfs's own numbers now, measured.** A udev-free boot
  of the host's devtmpfs (a static init under QEMU, host kernel `7.2.11-arch1-1`)
  enumerated 131 nodes; all but nine are `0600 root:root`. The wide ones are the
  stream family — `/dev/null` (1:3), `zero` (1:5), `full` (1:7), `random` (1:8),
  `urandom` (1:9) — and the tty auxiliary pair `/dev/tty` (5:0), `/dev/ptmx`
  (5:2), all `0666 root:root`; `/dev/kmsg` (1:11) and `/dev/autofs` (10:235) are
  `0644 root:root`. Everything else is `0600`: the console tty (5:1), `tty0`
  (4:0), `ttyS0` (4:64), the DRM card, evdev, `uinput`, `rtc0`, the block devices,
  `mem`, `port`. `src/vfs/devfs.rs` stamps that table — `birth_mode(name)` names
  the eight wide classes and answers `0600` for an unknown one, the block class
  births `0600`, and each driver names its own class (`DrmCard` and its leases,
  `uinput`, `FbDev`, `EvdevNode`) rather than trusting the generic node. The
  direction of the default is the measurement's, not a preference: a node born
  too tight is what udev widens, one born too wide is wrong in every boot that
  runs no udev at all.
- **The image's half is what its own udev makes of that.** The Alpine image runs
  eudev (`assets/configs/rootfs.toml`; libinput only takes devices udev tagged
  `ID_INPUT=1`), so a real boot re-widens what it recognises. Measured on the
  built image ten seconds into udev's work (`stat` through a `/etc/local.d`
  script): `null|zero|full|random|urandom|tty|ptmx` `0666 root:root`; `kmsg`
  `0644`; `console|tty0|tty1|ttyS0|uinput|rtc0` `0600 root:root`; `card0` `0660
  root:video`; `renderD128` `0666 root:video`; `vda|vda1|vda2` `0660 root:disk`.
  The classes the image's rules reach are widened the way a devtmpfs boot's are;
  the console/tty family, `uinput` and `rtc0` keep the kernel's number because no
  rule of this image's `50-udev-default.rules` reached them — so its group
  ownership for the tty class is not applied and `tty0` is not widened to Linux's
  `0620 tty`. The kernel does no group-name resolution; that is udev's half, and
  the split the note used to name as a remainder is what this now measures.
- **Pinned** by `t-dev-birth` (new, both machines): the seven `0666` classes,
  `kmsg` at `0644`, `0600 root:root` for `console/tty0/tty1/rtc0`, the first of
  `ttyS0`/`ttyAMA0`, the drm card and render node, `fb0`, evdev, `uinput`,
  `hwrng`, `hvc`/`hvc0`, `dsp`/`rtc`, and the block node — each claim skipped,
  not failed, on a machine without the device. No claim is made for `/dev/pts/N`:
  devpts `mode=`/`gid=` mount options are not applied here (a named remainder,
  not folded into this item) - devpts's `mode=`/`gid=` options and the minting
  owner are §3.8's question (item 111). `t-dsp`'s chmod cases now widen deliberately to
  `0666` and restore `0600` — chmod still stores, and the birth number is
  separate from it.
- Host-tested: `a_triad_decides_who_may_do_what` (incl. supplementary groups), `root_passes_everything_but_execute_on_a_file_nobody_made_runnable`, `may_as_answers_for_the_node_and_the_identity_it_is_given`, `the_birth_table_is_the_measured_one`, `a_node_is_born_with_devtmpfs_s_mode_for_its_class`.
- **Counterfactual** (the table reduced to one `0666`, which is the pre-item body):
  x86_64 gate `pass=215 fail=1 (216 built)`, `t-dev-birth` red on sixteen claims —
  `console`, `tty0`, `tty1`, `rtc0`, `ttyS0`, `card0`, `renderD128`, `fb0`,
  `event0`, `uinput`, `hwrng`, `hvc0`, `hvc`, `dsp`, `rtc`, `vda`, each read as
  `(is 0666 0:0)`. Restoring the table brings the arm back to `pass=216 fail=0`
  and `pass=215 fail=0` on aarch64 (the documented EL0 boot flake intervenes on
  some runs; killed and re-run, per `AGENTS.md`'s trap table).

### 3.5 /proc Enhancements — **DONE**

procfs also carries the top-level `uptime`, `loadavg`, `cpuinfo`, `version`,
`filesystems`, `partitions`, `devices`, `stat` and the `/proc/sys` knob tree
(`kernel.ostype/osrelease/hostname/pid_max/...`), per-pid `statm` and `limits`,
and `/proc/net/tcp` + `/proc/net/udp` - the live socket table `ss`/`netstat`
read. The `/proc/net` rows come from `net::collect_net_sockets` walking the
registry under the stack lock (local/remote endpoints, the numeric TCP state,
inode) and a pure `format_net` renders Linux's exact column layout (address as
little-endian hex, `:port`, state byte) - the formatter is host-tested
(`the_net_table_prints_addresses_and_state_as_linux_does`).

### 3.6 A descriptor's filesystem is the one it was opened on — **DONE** (2026-10-21)

`fstatfs(2)` used to name a filesystem by the *inode*: a mount's own root inode
named that mount, and everything else fell through to the root filesystem - so
every regular file, every directory below a mountpoint and every `/proc/<pid>/`
file reported `/`'s identity, while `statfs(2)` on the same path reported the
mount that serves it. Two doors, one file, two answers; `df` read a mounted
filesystem's free space as the root's.

The fix keys the answer by the **device number the descriptor recorded at
open** (`File::dev`, the same record `fstat`'s `st_dev` has been answered from),
so a descriptor and a path can no longer disagree: `MountTable::point_of_dev`
walks `mount_points` - the very table `serving_point` reads forward - for the
record carrying that number, choosing the deepest mountpoint among records that
share one (the same longest-prefix choice the forward walk makes, which is what
keeps the two directions one rule rather than two), and `MountTable::fs_of_dev`
hands back the instance and the type from that one record so `f_blocks` and
`f_type` cannot come from two mounts. Descriptors no path made - a pipe end, a
socket, an anonymous inode - keep the inode-identity fallback, which really is
the root filesystem.

**Measured on a current host first** (`docs/notes/probes/probe_fstatfs.c`, Linux
7.2.11): `/` and `/etc/hostname` both answer the host's ext4, `/proc` and
`/proc/self/status` both answer procfs, `/dev/shm` and a file written inside it
both answer tmpfs, and `fstatfs(fd) == statfs(path)` in every row - Linux asks
the vfsmount the open took, and nothing about the inode enters into it.

**Pinned** by `t-statfs` (24 -> 26 claims, `ok:` for `ok:` identical on both
machines, green on the host's own Linux first). The `/tmp` scratch-file claims
this item *started* with were dropped: the first machine mounts a ramfs at
`/tmp` over a ramfs root, so those claims were green in the counterfactual too -
a pin answered alike either way carries no information, and the claims that
remain compare the mountpoint's descriptor with the one for a file inside it,
which catches the old answer on either machine. Counterfactual (the inode-based
body restored): x86_64 `pass=204 fail=1 (205 built)`, the one red program
`t-statfs` with exactly those three claims red. Full record: `docs/uapi/`
§5.1 item 89.

---

### 3.7 `f_fsid` is the filesystem's identity, and it is no longer zero — **DONE** (2026-10-21)

`statfs(2)`'s `f_fsid` was the one field this kernel cleared: every mount
answered zero. `f_type` names the *kind* of filesystem, so two ramfs mounts and
two ext4 mounts look identical under it; `f_fsid` is the per-*instance* answer
Linux's man page offers for exactly that comparison, and zeroing it made every
filesystem look like the same filesystem to anything that compared them.

**Measured whole on a current host first** (`docs/notes/probes/probe_fsid.c`, Linux
7.2.11): `sizeof(struct statfs)` is 120 with `f_fsid` at offset 56, and every
row is non-zero; `fstatfs(fd)` equals `statfs(path)` in every row. The values
split two ways, and that split is the whole design constraint: `/proc` answers
`0x18` — exactly its own `st_dev` put through Linux's `new_encode_dev` — while
`/`, `/sys` and `/tmp` answer 64-bit values that are UUID hashes, different on
every machine and every boot. **Nothing here can pin a value**; what can be
pinned is the structure every row shares.

**The landing** gives the field one source rather than a second identity:
`abi::encode_fsid` spells `new_encode_dev` (`include/linux/kdev_t.h`, verified
against a C program before being trusted — `check_encode.c`), and
both doors feed it the device number they *already* report as `st_dev` — the
descriptor's recorded `File::dev` for `fstatfs`, `mount::dev_of_path` for
`statfs`. So `f_fsid` and `st_dev` cannot disagree about which filesystem
answered, and the two doors cannot disagree with each other.

**Pinned** by `t-statfs` (26 -> 36 claims, `ok:` for `ok:` byte-identical on
both machines, green on the host's own Linux first): three raw reads into a
caller-owned 120-byte buffer (neither wrapper exposes the field —
`rustix::fs::StatFs.f_fsid` is a private `Fsid`), the root's `f_fsid` non-zero,
procfs's non-zero, two names one instance serves agreeing, two live mounts
differing, and `fstatfs` on a descriptor agreeing with `statfs` on its path.
The three raw *reads* are claims of their own, so the block cannot be skipped
silently. Counterfactual (the field left cleared again, which is the pre-item
body): the host unit test `write_statfs_reports_the_superblock_magic…`
reddened first, stopping the gate before QEMU; with that assertion restored to
its pre-item form so the guest arm could run, x86_64 `pass=204 fail=1 (205
built)` and `t-statfs` had exactly three claims red — both "reports a non-zero
`f_fsid`" and "two mounts that are both alive report different ones". The two
*equality* claims stayed green there by construction: zero equals zero. They
are not the discriminating pins and are not claimed to be — what they catch is
a half-fix, one door given an identity and the other still cleared.

Also fixed while here: the `EBADF` claim minted its descriptor number by
opening and closing a file of its own instead of borrowing fd 99, which was
open in the caller's table the first time this ran under a live shell, and made
the claim fail on the host while passing in the guest.

Full record: `docs/uapi/` §5.1 item 90.

---

### 3.8 A pty slave is born with its devpts mount's numbers — **DONE** (2026-10-28)

**Why**. An Alpine image's init mounts devpts with `-o mode=0620,gid=5`, and
`login` hands the terminal over with a `chown` on the slave. This kernel's
`mount(2)` never read its fifth argument at all, so every `/dev/pts/N` reported
`0666 0:0`: `PtySlave` implemented neither `mode()` nor `keeps_modes()`, and
`reported_mode` therefore fell through to the char-device kind default
(`0o020_666`). The number a terminal program reads in `stat` was a lie with a
plausible face, and the hand-over could not narrow it.

**Measured first** — Linux 7.2.11, probes under `unshare -Urm` with two ids
mapped (`probe.py/probe2.py/probe3.py/probe4.py`):

| mount | slave `stat` |
|---|---|
| no options | `0600 0:0` — the kernel's own default, *not* `0620` |
| `mode=0620,ptmxmode=0666` | `ptmx 0666`, slave `0620 0:0` |
| `mode=0640,gid=1`, creator uid 1 gid 1 | `0640 1:1` |
| the same mount, creator uid 1 gid **0** | `0640 1:1` — the creator's gid is ignored, `gid=` wins |
| `uid=1`, creator root | `uid=1` — `uid=` overrides the minting euid, whose value is otherwise the default |
| `nonsense=1` | the mount fails, rc 32 (`EINVAL`) |

Two more readings shaped the design. **Each mount is its own instance by
default**: two mounts in one namespace with `0600` and `0640` handed out those
numbers from their own `ptmx`, without `newinstance`. And the host's own
`/dev/pts/0` is `600 mp:tty` — its `mountinfo` line is
`devpts devpts rw,gid=5,mode=600,ptmxmode=000`, the uid being whoever minted.

**The divergence, named rather than hidden.** Linux can give each mount its own
instance because `/dev/pts/ptmx` exists under each mount and a caller opens the
one it means. This kernel has **one** `/dev/ptmx` and one pair registry, so a
mount's options are the machine's minting defaults from then on, and a pair's
numbers are fixed when it is minted — a later mount does not repaint the pairs
that already exist. `newinstance` (already the effective behaviour), `ptmxmode=`
(no `/dev/pts/ptmx` node to apply it to) and `max=` (no accounting to bound) are
therefore refused `EOPNOTSUPP` rather than accepted and dropped; an option the
kernel does not know is `EINVAL`, as Linux measured. Options handed to any other
filesystem type are still ignored — a named, pre-existing gap, unchanged here.

**Landed.** `src/vfs/pty.rs` carries `DevPtsOptions { mode, uid: Option<u32>,
gid }` with the measured `DEFAULT { 0o600, None, 0 }`, one machine-wide
`DEVPTS_OPTIONS` behind it, and `minting_uid()` = `sched::current_fs_owner().0`
— the filesystem uid every node the process creates is stamped with, which is
the id the measurement says a slave takes. The permission store lives on the
**pair** (`Pty::perm`), not on a slave node: `PtySlave` is constructed fresh per
lookup, so a mode or owner kept there would be lost between two `stat`s, while
`login`'s `chown` has to stick. `PtySlave` forwards
`keeps_modes/mode/set_mode/owner/set_owner` to `Pty::perm`, which is also what
makes `stat` report the mount's number instead of the kind default.
`allocate_dynamic` mints each new pair with `options.mode` and
`NodePerms::new(options.mode, options.uid.unwrap_or_else(minting_uid), options.gid)`.

`src/vfs/devpts.rs` gains `apply_mount_options(data)`: comma-split fields,
`mode=` parsed octal and masked `0o7777`, `uid=`/`gid=` decimal,
`newinstance`/`ptmxmode=`/`max=` → `Unsupported`, anything else → `Invalid`, and
the result published as the machine's minting defaults (starting from `DEFAULT`
each mount, so a no-option mount resets them). `handle_mount` in
`src/syscall/linux/fs/file.rs` now reads its fifth argument — a NULL pointer is
Linux's "no options", not the `EFAULT` every other string argument answers — and
`mount_new` takes it; only the `"devpts"` arm interprets it, because a
filesystem's options are its own to interpret.

**Pinned** by `t-devpts` (new, both machines): an option-less mount births
`0600 0:0`; `mode=0640,gid=5` births `0640 0:5`; `mode=0620` births `0620 0:0`;
the mount's own root view agrees; a pair born under the first mount still reads
its own numbers after two later mounts; a `chown` moves the owner and leaves the
mode; `nonsense=1` and `mode=zz` are `EINVAL`; `newinstance`, `ptmxmode=0666`
and `max=2` are `EOPNOTSUPP`; mounting devpts on a regular file is `ENOTDIR`.
Host tests `a_mount_publishes_the_numbers_its_options_name`,
`an_option_this_kernel_cannot_make_true_is_refused` and
`a_dynamic_pair_is_born_with_the_mounts_numbers` pin the parse table, the
refusals and the pair's ownership. The listing test now judges the console's
absence by *device* (major 4) rather than by the name `1`: the first
dynamically minted pair legitimately holds that number, and the old assertion
would redden on a test-order accident rather than on a regression.

**Counterfactual** — the pre-item pair body (minted `0o666` with no mount
numbers, `// TEMP-CF`): x86_64 `pass=217 fail=1 (218 built)`,
`self-test: 1 test(s) did not pass`, and `t-devpts` red on exactly five claims,
each `(is 0666 …)` — the option-less default, `mode=0640,gid=5`, `mode=0620`,
"the first pair, after two later mounts", and the mode half of the chown claim.
Restored: **x86_64 `pass=218 fail=0`** (8.64 s stage 2, `mpos-kunit 34 passed`),
**aarch64 `pass=217 fail=0`** (22.71 s, `mpos-kunit 34 passed`), host suite
647 passed.

Full record: `docs/uapi/` §5.1 item 111.

### 3.9 `fanotify_init`/`fanotify_mark` — the notification class — **DONE** (2026-10-28)

**Why**: the second file-event family a Linux userland reaches for. inotify
answers "what happened on this inode" per process; fanotify answers the same
question for a whole group descriptor, and its content classes add an
antivirus-shaped "may I?" round trip that needs a reply record. The
notification class is the half the tree can serve honestly now: records on a
group descriptor, marks on one object each, the measured wire shape and the
measured flag tables. The content/pre-content classes and their permission
events are refused `EOPNOTSUPP` by name — a permission handler that cannot
answer must not pretend the file was allowed.

**The measurement had to be taken as real root.** `fanotify_init` asks
`CAP_SYS_ADMIN` in the *initial* user namespace: an ordinary user is `EPERM`
before a flag word is read, and so is uid 0 inside `unshare -Ur` (both
measured). So the host kernel was booted in QEMU with a throwaway initramfs
whose `/init` is the probe (a real-root Linux 7.2.11, PID 1), and the same
probe then booted on the MPOS image to record the baseline — every call there
`ENOSYS`, which is what this item replaces.

| Question | Linux 7.2.11, real root |
|---|---|
| `init(0,0)` | fd 3; `F_GETFD=0`, `F_GETFL=0x2` (`O_RDWR`) |
| `FAN_CLOEXEC` / `FAN_NONBLOCK` | accepted; the descriptor carries both |
| `FAN_CLASS_CONTENT` / `PRE_CONTENT` | accepted |
| `FAN_REPORT_TID` (0x100) | accepted |
| `FAN_REPORT_NAME` (0x800) | `EINVAL` |
| `FAN_ENABLE_AUDIT` (0x40), `FAN_UNLIMITED_*` (0x30) | accepted |
| `event_f_flags` = 0, `O_RDWR`, `O_WRONLY`, `O_APPEND`, `O_CLOEXEC`, `O_NOATIME`, `O_CLOEXEC\|O_NONBLOCK` | all accepted |
| `ADD\|INODE` of `FAN_OPEN` by path | 0, and the same again 0 |
| mask 0, unknown mask bit, `ADD\|REMOVE`, permission mask on a notification group | `EINVAL` |
| `ADD\|MOUNT`, `ADD\|FILESYSTEM`, `FLUSH` | `0` |
| `ADD\|INODE` with `dirfd=-1` and a NULL name | `EBADF` |
| a record | 24 bytes: `event_len` 24, `vers` 3, `metadata_len` 24, `mask`, `fd`, `pid` |
| a child opening the marked file | `mask=0x20` (`FAN_OPEN`), `fd` a fresh description, `pid` = the **child's** pid |
| a 4-byte buffer / `read(NULL,0)` | `EINVAL`, and the record survives the short read |
| `REMOVE` by path after an fd-based add | `ENOENT` (no mark for that path's object) |

**What landed** — `src/vfs/fanotify.rs` (the uapi vocabulary, one
`FanotifyGroup` per descriptor with its queue, marks and waiters, the flag/mask
validators, the 24-byte record writer, the emit path over live groups, and the
`Inode` implementation whose read packs whole records and parks for news);
hooks beside the inotify ones (`open`, `exec`'s `FAN_OPEN_EXEC`, the three
read/write/attrib doors, the close path and the exit hook, registered in
`src/board/steps.rs`); `handle_fanotify_init`/`handle_fanotify_mark` in
`src/syscall/linux/fs/file.rs`; numbers `300`/`301` x86_64 and `262`/`263`
aarch64 with the two dispatch arms. The privilege test is uid 0, the same
authority proxy the keyring uses.

**Named divergences**, each a refusal rather than an approximation:

- The content and pre-content classes (and with them every `*_PERM` event and
  the reply record a caller writes back) are `EOPNOTSUPP`; Linux serves them.
- Every `FAN_REPORT_*` shape and `FAN_ENABLE_AUDIT` are `EOPNOTSUPP` — Linux
  accepts `FAN_REPORT_TID`/`FAN_REPORT_NAME`-less shapes, and answers `EINVAL`
  for some combinations. This kernel has one record shape; naming the refusal
  is the honest half.
- `FAN_UNLIMITED_QUEUE`/`FAN_UNLIMITED_MARKS` are `EOPNOTSUPP`: the queue is
  capped at 16 384 records and the mark table at 4 096 per group, so accepting
  "never drop, never cap" would promise more than the bound keeps (a full
  queue reports one `FAN_Q_OVERFLOW` record instead of dropping silently).
- `FAN_MARK_MOUNT`/`FAN_MARK_FILESYSTEM` marks and the `IGNORED_*` shapes are
  `EOPNOTSUPP`: this tree has no inode-to-mount ancestry to match a mount mark
  against, and inventing one would mis-answer "is this object in that mount".
- `event_f_flags`' open-status bits are accepted as measured but not applied:
  a notification event's descriptor is this kernel's own read-only open of the
  object, so `O_WRONLY` there does not make it write-open.
- Removing a mark answers `ENOENT` when the object has none — the measured
  answer; `FAN_MARK_ONLYDIR` on a non-directory is `ENOTDIR` (the man page's
  answer; not measured, named here as such).
- The content classes' "no reply means allow" fallback is absent because the
  classes themselves are refused; a `write` on a group descriptor is `EINVAL`
  (the notification class has no response record to carry).

**Pinned** by `t-fanotify` (both machines; the gate's programs run as root,
which is what makes the served shapes reachable): the init descriptor's
`F_GETFL`/`F_GETFD` words, `FAN_CLOEXEC`/`FAN_NONBLOCK`, the accepted
`event_f_flags` set, the `EINVAL`/`EOPNOTSUPP` flag and mask tables, a
mark by path and by `dirfd`, `EBADF` for a non-group descriptor and a bad
`dirfd`, a child's open record (24 bytes, `mask=0x20`, `pid` = the child),
the short-buffer and `read(NULL,0)` `EINVAL`s with the record surviving the
short read, no event after `REMOVE` (`ENOENT` for the second removal),
`FAN_MODIFY`/`FAN_CLOSE_WRITE` from a write, `FAN_ACCESS`/`FAN_CLOSE_NOWRITE`
from a read-open, `FAN_ATTRIB` from a chmod, `FAN_OPEN_EXEC` from an exec, and
`EPERM` for a plain host user (the host run's one measurable half). Host tests
in `src/vfs/fanotify.rs` pin the flag/mask tables, the record layout and the
queue cap.

**Gate**: x86_64 `pass=221 fail=0`, aarch64 `pass=220 fail=0` (after the
documented `t-posix getpriority` flake re-run), `mpos-kunit 34 passed` both,
host suite 665 passed. `t-enosys` no longer probes the pair — its pin is
`t-fanotify` now — and the syscall table's refused block keeps only
`userfaultfd`, the three `io_uring` numbers and `rseq`.

Full record: `docs/uapi/` §5.1 item 114.

**Counterfactual** — both dispatch arms removed: x86_64 `pass=220 fail=1`,
only `t-fanotify` red (it panics because `fanotify_init` answers `ENOSYS`);
every other program stays green.

Full record: `docs/uapi/` §5.1 item 114.

### 3.10 `close_range(2)` — a span of descriptors, closed or marked — **DONE (2026-10-28)**

**Why**: a program that starts a child with exactly three descriptors - a
shell, a supervisor, anything that has inherited a dozen fds it does not want
to pass on - has two options: `close` every number in a loop (which is what
`busybox` and glibc's `posix_spawn` fall back to), or `close_range(2)`, which
does the loop in the kernel where the range can be validated once and the
teardown can happen under one walk. The call had no dispatch arm, so it fell
to `_ => ENOSYS` and every caller took the fallback loop.

**Measured first**, on Linux 7.2.11 (`probe.c`,
`probe2.c`; no root needed - unlike `fanotify_init` and `userfaultfd`, this
call asks no capability):

| call | Linux |
|---|---|
| `close_range(3, 4, 0)` with 3 and 4 open | `0`; 3 and 4 closed, 2 and 5 untouched |
| `close_range(10, 5, 0)` | `EINVAL` |
| `close_range(3, ~0, 0)` | `0`; every number from 3 up closed |
| `close_range(e, f, CLOSE_RANGE_CLOEXEC)` | `0`; both still **open**, both `FD_CLOEXEC`, and a descriptor outside the span unflagged |
| `close_range(900, 910, CLOEXEC)` over free slots | `0` - a free slot is not an error and creates nothing |
| `close_range(g, g, CLOSE_RANGE_UNSHARE)` | `0`; `g` closed |
| a **sibling thread**'s `close_range(fd, fd, 0)` | the process's number is closed - a thread group shares one table |
| a **forked child**'s `close_range(k, k, UNSHARE)` | `0` in the child, and the **parent's** `k` stays open |
| `close_range(3, 4, 8)` | `EINVAL` (a flag bit that is neither) |
| `close_range(10, 5, 8)` | `EINVAL` - two reasons at once, so the measurement does not say which is checked first |

**Landed shape.** `handle_close_range` in `src/syscall/linux/fs/file.rs`:

- the two flag bits are the only ones accepted (`EINVAL` otherwise), then
  `first <= last` (`EINVAL`), then the span is clamped to
  `FdTable::slot_count()` - the ABI's `last` is a `u32` and `~0` walked
  literally is four billion iterations for a process holding twenty
  descriptors;
- `CLOSE_RANGE_UNSHARE` calls `crate::sched::unshare_files()`, which is the
  same `FdTable::duplicate()` `unshare(CLONE_FILES)` makes - so the numbering
  becomes the caller's while the open file *descriptions* stay shared, which is
  the distinction that makes the flag worth having;
- `CLOSE_RANGE_CLOEXEC` goes through the new `FdTable::cloexec_span`, which
  marks only the slots that hold a descriptor;
- otherwise each number is closed through **`close_one`** - the body
  `handle_close` was split into, so a span close owes exactly what a single
  close owes: a socket's last descriptor takes its port down, an inotify
  instance and a fanotify group and a DRM master and an evdev grab and the
  description's own `flock`/`OFD` locks all die at their last reference. A
  second, thinner close path for ranges is the shape that would leave a port
  bound and a screen claimed by a process that had closed the number.

`FdTable` gained three methods (`slot_count`, `close_span`, `cloexec_span`),
pinned by three host tests: a span lifts every number it covers and no other,
a marked span keeps its descriptors open and creates none, and a span spelled
`u32::MAX` lifts exactly the table's slots.

**Named divergence.** Linux's own check order between the flag word and
`first > last` is not separated by the measurement (both are wrong in the same
call), and this kernel checks the flags first. Both answers are `EINVAL`, so no
caller can tell them apart - named rather than silently assumed.

**Pinned** by `t-close-range` (16 claims on both machines), whose thread and
fork claims are why it uses threads at all: without a sibling there is nothing
to share with, and `UNSHARE` would look like a no-op whether or not it did
anything. The same binary passes 16/16 under `MPOS_ON_HOST=1` against Linux -
the reference direction, which is what says the expectations are Linux's.

Full record: `docs/uapi/` §5.1 item 117.

### 3.11 The mount API's attachment half — **DONE (2026-10-28, partial)**

Linux's `mount(2)` grew a family beside it: `open_tree(2)` (428) hands back a
descriptor for a tree, `move_mount(2)` (429) attaches one tree somewhere else,
and `mount_setattr(2)` (442) changes a mounted tree's attributes. This kernel
answered all three `ENOSYS`, so a program holding a mount *handle* rather than a
path (a container runtime copying a root, a service adjusting its own mount)
had no move.

**Measured on Linux 7.2.11 first**, as uid 0 inside a user+mount namespace
(`probe2.c/probe3.c/probe4.c`; musl's headers carry none of these
constants, so the probe writes them down):

`open_tree`: `0` and `OPEN_TREE_CLONE` both give an fd whose `fstat` says
`040755` and whose `F_GETFL` is `O_PATH`; `OPEN_TREE_CLOEXEC` marks it;
`CLONE|AT_RECURSIVE` and `CLONE|AT_NO_AUTOMOUNT` are accepted; `AT_RECURSIVE`
without the clone bit is `EINVAL`; unknown flags (`0x20000000`, `0x40000000`)
are `EINVAL`; a missing path is `ENOENT`, a NULL path `EFAULT`; an empty name
needs `AT_EMPTY_PATH` (else `ENOENT`). The descriptors differ in what
`/proc/self/fd` shows: a clone's link is `/`, a reference's link is the mounted
path.

`move_mount`: the flag mask is exactly the six `MOVE_MOUNT_*` bits; `F_EMPTY_PATH`
with a clone fd attaches it (the target then shows the source's inode), with a
non-clone fd of a non-mount answers `EINVAL`, with a non-clone fd **of a
mountpoint** answers 0; a path source moves a real mount and moving it back
works; a source that is not a mount is `EINVAL`; a target missing is `ENOENT`;
a target already carrying a mount is `EINVAL`.

`mount_setattr`: the structure size must be 32 (24 is `EINVAL`, 40 is `E2BIG`,
NULL with 32 is `EFAULT`); on a tmpfs mountpoint `attr_set` of
`RDO`/`NOSUID`/`NODEV`/`NOEXEC`/`NODIRATIME`/`NOIDMAP` is accepted while
`NOATIME`/`STRICTATIME`/`IDMAP` and bits outside the vocabulary are `EINVAL`;
the same bit in both `attr_set` and `attr_clr` is accepted; `AT_RECURSIVE`
and the four `*_AUTOMOUNTS`-style paths are accepted, unknown flag bits are
`EINVAL`; the target must be a mountpoint or arrive through `AT_EMPTY_PATH`.

**Served, in that shape.** `src/vfs/mountfd.rs` is the descriptor object
(`MountFd { root, display, source_path, attachable, read_only }`, an `Inode`
that answers the mount's own metadata, names itself with the path or `/`,
and answers `EBADF` to a read/write — an `O_PATH` subject is not a byte
stream). The three handlers live in `src/syscall/linux/fs/file.rs`
(`handle_open_tree`, `handle_move_mount`, `handle_mount_setattr`), with
`mountpoint_of_path` asking the table for the **mountpoint** rather than the
crossed tree, `mount_root_of` unwrapping a descriptor so a second `open_tree`
does not stack veils, and `MountTable::{read_only_of, holds_mount,
remount_below}` carrying the two facts a descriptor cannot: which mount it
belongs to (a target arrives as the point or as the covered root) and whether
the span below a mount is recursive.

**The read-only promise is refused rather than recorded**: a mount that says
`ro` while its filesystem goes on accepting writes is a lie, so
`mount_at`/`remount`/`bind_mount` now check `fs.read_only()` after asking the
filesystem to become read-only and answer `EOPNOTSUPP` when it did not.
`ext4` keeps that promise; `ramfs` (and so `tmpfs`) never had a read-only state
to keep, which means `mount -o ro` / `remount,ro` on a tmpfs now answers
`EOPNOTSUPP` where it used to answer 0 and stay writable. That is a behaviour
change, and it is the honest direction: `mount_setattr`'s `RDO` is the same
call on the same filesystems.

**Named divergences** (each a refusal, never a wrong answer): the superblock
quartet `fsopen`/`fsconfig`/`fsmount`/`fspick` (430–433) stays `ENOSYS` — this
kernel mounts a `FileSystem` object directly and has no `fs_context` or
superblock for those four to name; `NOSUID`/`NODEV`/`NOEXEC`/`NODIRATIME`/
`NOIDMAP` answer `EOPNOTSUPP` (Linux serves them; there is no per-mount storage
for them here); `propagation` and `userns_fd` answer `EOPNOTSUPP` (this kernel
has no mount propagation and no idmapped mounts).

**Pinned** by `t-mount-api` (new, both machines; the host run skips — an
ordinary user is refused all three with `EPERM`, which the pin prints). Its
claims are the measured table above plus this kernel's two refusals. Gates:
x86_64 `all 228 user tests passed`, aarch64 `all 227` (`mpos-kunit 34 passed`
both, host suite 687); the counterfactual (the three dispatch arms removed)
`CF-EXIT=1`, `pass=227 fail=1 (228 built)` with only `t-mount-api` red.

Full record: `docs/uapi/` §5.1 item 122.

### 3.12 An eventfd's pollers are woken by its write — **DONE (2026-10-29)**

The display frontier found this one sideways: a compositor that looked frozen
for thirteen seconds after it started, and whose whole startup appeared at once
when a signal interrupted its wait (the user's "Ctrl-C 时界面先正常出现"). The
kernel's own presentation path had been measured correct; the missing piece was
that a wake never reached the parked task.

**Measured in the guest first** (`wakeup.c`, a musl-static
probe, two threads): one thread writes `1` to an `eventfd` after 300 ms while the
main thread sits in an `epoll_wait` with no timeout of its own; the wait returned
at its **3000 ms timeout**, not at the write. The same shape on a pipe answered
in **0 ms** and on a `socketpair` in **1 ms**. A second round on the same
descriptor answered at once, because the counter was already above zero — the
lost wake is only visible on the first cross-thread event.

**The cause**: an `Inode` that is not always ready must register a poller in
`poll_subscribe` (the door `epoll_wait`/`poll`/`select` come through), and
`src/vfs/pipe.rs` does (`waiting_readers`/`waiting_writers`). `EventFd` kept its
own `waiters` list for the blocking `read_at`→`wait_nonzero` path only, and its
write woke that list — so a thread parked in `epoll_wait` was on no list at all
and only woke at its timeout. `src/vfs/eventfd.rs` now implements
`poll_subscribe`/`poll_unsubscribe` over the same list, so the existing write
wake reaches every waiter, blocking reader and poller alike.

**Why it mattered beyond one call**: `async-io` and `zbus` wake their event loop
with an eventfd, so a compositor's main thread parked in `epoll_pwait` looked
frozen while its other threads finished work nobody could act on. On the same
image after the fix, `niri` creates its `wl_output` during startup, presents two
client frames (resources `0x4` and `0x11`) and exits cleanly on `SIGINT`
(`N31-RC 0`); on the unfixed kernel it never exited (no `RC`, no `quitting due
to receiving signal SIGINT`, seatd never saw a disconnect).

**Pinned** by `t-eventfd` (both machines): an eventfd watched by an `epoll`, a
thread writing after 100 ms, and the wait required to report the event **before
its own 1500 ms budget** — so a lost wake fails the claim instead of passing
slowly. Host Linux is the reference (`MPOS_ON_HOST=1` 4 claims ok). The
counterfactual was measured in both directions on probe images: the new claim on
the unfixed kernel `FAIL: an eventfd write wakes an epoll park at once, not at
its timeout`, and on the fixed kernel `PASS`. Gates on the fixed tree: x86_64
`all 229 user tests passed`, aarch64 `all 228` (`mpos-kunit 34 passed` both,
stage 1 `1178 tests, 0 failed`).

**The survey this fix left open, and its measurement**: `timerfd` and
`signalfd` also keep no `poll_subscribe` list, so the question was whether a
park on one of them has a door. Measured with `tickwake.c`
(two cases in one guest probe): a `timerfd` armed for 150 ms and watched by
`epoll_wait(…, 3000)` answered at **3000 ms** — the timeout, not the
expiration — while a `signalfd` with a blocked `SIGUSR1` queued 100 ms in
answered in **0 ms**. So the signal machinery already wakes a park, and only
the clock's own arrival had nobody behind it. That half is §3.13.

### 3.13 A timerfd's expiration reaches an `epoll_wait` park — **DONE (2026-10-29)**

`poll(2)` has always kept a one-tick floor under every timeout
(`src/syscall/linux/fs/file.rs`'s `poll_wait`: `next = since_boot_nanos() +
ns_per_tick()`, the floor named on the same clock as the deadline for §6.23's
reason). `epoll_wait` did not: it parked to the caller's deadline alone, so a
wait whose only watched descriptor was a `timerfd` slept through the expiration
it was waiting for.

**Measured** (`tickwake.c`, musl-static, two cases in one
guest boot): a `timerfd_create(CLOCK_MONOTONIC)` armed for 150 ms and watched by
`epoll_wait(ep, &ev, 1, 3000)` reported `epoll_wait=1 events=0x1` after
**3000 ms** on the kernel before this change — the wait ended at its timeout and
only then noticed the timer. After the floor it reports the same event after
**153 ms**. The second case in the same probe — a `signalfd` with a blocked
`SIGUSR1` queued 100 ms in by a thread — answered in **0 ms on both kernels**, so
it needs no floor: the signal machinery wakes the park (which is also why §3.12's
compositor still saw `SIGINT`).

**The door the floor is hung from**: `Inode::ready_without_waker()` (default
`false`; `TimerFd` answers `true` — the clock's arrival is nobody's call to
announce), `Epoll::needs_tick()` (any watched descriptor answering it, asked once
per wait), and `epoll_wait`'s loop: with a floor, the park's deadline is
`min(caller deadline, now + ns_per_tick)`, and a floor tick that found nothing is
**not** the caller's timeout — it re-asks, and only the caller's own deadline
ends the wait with 0. Without such a descriptor the park is unchanged
(`u64::MAX` for an infinite wait).

**Pinned** by `t-timerfd` (both machines, its new epoll section, 6 claims): a
monotonic timerfd exists, an epoll instance watches it, it is in the interest
list, armed for 100 ms, **the expiration wakes the park inside a second**, and
the report is `EPOLLIN`. Host Linux is the reference (`MPOS_ON_HOST=1`, 6/6 ok).
The counterfactual was measured in both directions on probe images with the pin
binary injected: the pre-fix kernel `FAIL: the expiration wakes the park inside a
second` (it returned at its 2000 ms timeout), the fixed kernel passes the whole
section.

Full record: `docs/uapi/` §5.1 item 125.

### 3.14 `statmount(2)` and `listmount(2)` — the mount table describing itself — **DONE (2026-10-29)**

`open_tree`/`move_mount` (§3.11) give a program a mount *handle*; these two give
it the namespace's *inventory*. `statmount(2)` (457) answers one mount's
identity and settings into a 512-byte struct plus a string area, and
`listmount(2)` (458) walks the namespace's mounts as ids. Both answered `ENOSYS`
here, so `findmnt`-style tools and every container runtime that maps a mount set
had no way to read this kernel's table - the very table the mount family was
already reading through paths.

**Measured on Linux 7.2.11 first**, as uid 0 inside a user+mount namespace
(`probe.c`, `probe2.c`; both calls want `CAP_SYS_ADMIN`,
an ordinary user gets `EPERM`):

`listmount`: `LSMT_ROOT` (`u64::MAX`) walks the namespace in tree order, root
first then depth-first; `param` resumes **after** the id given (`param = ids[2]`
answered `ids[3]`, `param = last` answered 0); `LISTMOUNT_REVERSE` walks
backwards; a small `nr` is a short answer of exactly that many ids, `nr = 0`
writes nothing and answers 0, `nr` past the end answers the rest; any flag
outside the vocabulary, `mnt_id != LSMT_ROOT`, and `req.size = 20` are `EINVAL`;
a null id buffer is `EFAULT`; 36 mounts in that namespace.

`statmount`: `struct statmount` is 512 bytes followed by the string area, and a
string field is an **offset into that area**, offset 0 being the empty string -
a mount whose root is the filesystem's root reports `mnt_root` as `""` that way.
`mnt_id` must be the **unique** id (`statx`'s `STATX_MNT_ID_UNIQUE`,
`listmount`'s output): the reused 32-bit `/proc/*/fdinfo` number was `EINVAL`.
The fd form (`flags = STATMOUNT_BY_FD`) names a mount by a descriptor *on* it
and then the struct's `mnt_id`/`mnt_ns_id` must be zero; without the flag the
same struct is `EINVAL`. `mask` reports the fields **written**, not the fields
asked: bit 31 and `0xffffffff` both answered 0 with the mask carrying nothing
unknown, and `supported_mask` said what the kernel could produce. A full answer
on a tmpfs was 581 bytes, `mask 0x12fb`, `supported_mask 0x7fff`, `sb_magic
0x1021994`, `mnt_propagation 0x40000` (private), point at offset 1 (`"/tmp\0"`).
`bufsize` shorter than the fixed part is **truncated**, not refused
(`bufsize = 16` answered 0 with `size = 16` and `mask = SB_BASIC`), while a
requested *string* with no room in the area after the struct is `EOVERFLOW`
(`bufsize = sizeof` with `MNT_POINT` asked, 75); `bufsize = 0` answers 0 having
written nothing.

**Served, in that shape.** `src/vfs/mountstat.rs` is host-compiled and pure: the
two request versions (24 and 32 bytes, by their own first word, 20 and 40
refused), the mask vocabulary, `sb_magic` for the filesystems this kernel
mounts, and the renderer that writes Linux's exact offsets and one NUL-first
string area. `MountTable::record_of_id` answers a record by the table's own
attachment id (which **is** the unique id here - the table never reuses one, so
the id `statmount` names is the id `listmount` walked), and
`MountTable::record_containing` answers the mount a descriptor is on (the
longest `mountpoint_covers` prefix of its path), which is the fd form's answer.
The handlers in `src/syscall/linux/fs/file.rs` (`handle_statmount`,
`handle_listmount`) fill the struct, apply the two measured refusals
(`EOVERFLOW` only for a requested string that no longer fits, truncation
otherwise), and write the id array.

**Named divergences.** The mask is honest about what this kernel does not have:
`MNT_OPTS`, the option arrays, `mnt_root` for a bind, and the uid/gid maps are
never set (Linux answered `mask = 0` for the maps too), and `supported_mask`
names the six fields that are always renderable (`MNT_BASIC`, `MNT_POINT`,
`FS_TYPE`, `MNT_NS_ID`, `SB_SOURCE`, `SUPPORTED_MASK`). The old numbering
(`mnt_id_old`/`mnt_parent_id_old`) is left zero because this kernel has no
reused, fdinfo-visible id space. `mnt_attr` reports `MOUNT_ATTR_RDONLY` exactly
when the mount records read-only and 0 otherwise (§3.11's promise: a mount that
records read-only is one its filesystem honours), propagation is always
`MS_PRIVATE` (this kernel has one mount namespace per process and no shared
peer group), and a foreign `mnt_ns_id` is `EOPNOTSUPP` - a namespace id this
caller cannot name rather than a lie about the caller's own table.

**Pin**: `user/tests/src/bin/fs/t-statmount.rs` - the request versions, the mask
the kernel writes, the string offsets (including the empty root), the unique id
and its parent, the tmpfs magic, the stable nonzero namespace id, the
unknown-bit answer, truncation vs `EOVERFLOW` vs zero-length, the id/flags
refusals, the descriptor form, and `listmount`'s tree order / resume / reverse /
short answers / `EINVAL`s / `EFAULT`, ending with the unmount taking the mount
out of both calls. It skips on the host (an ordinary user is `EPERM`) and runs
on both machines.

Gate: `cargo xtask test` - x86_64 `pass=230 fail=0 (230 built)`, aarch64
`pass=229 fail=0 (229 built)`, `mpos-kunit 34 passed, 0 failed` on every lane;
counterfactual with the two dispatch arms removed: only `t-statmount` red.

Full record: `docs/uapi/` §5.1 item 129.

### 3.15 The extended-attribute family keeps a store on the memory filesystems — **DONE (2026-10-30)**

The family (188–199: `setxattr`/`getxattr`/`listxattr`/`removexattr` and their
`l`/`f` forms) was wired to the argument checks and then answered
`EOPNOTSUPP` — the honest report for a filesystem with no xattr support, and
the reason `fastfetch`-style probing callers stopped seeing `ENOSYS`. But it
was the *whole* answer, and it is the wrong one for the filesystems this kernel
actually keeps in memory: `ramfs`/`tmpfs` are where Linux stores `user.*`
attributes, so a caller asking a tmpfs for an attribute must be told whether the
name is set, not that the medium cannot hold one.

**Measured on Linux 7.2.11 first** (`probe*.c`, copied to
`probe_xattr*.c`; uid 1000, a tmpfs file under `/dev/shm`, with an
ext4 file beside it for the comparison):

| question | measured answer |
|---|---|
| `setxattr("user.a", "v1", 2, 0)` on a tmpfs file, dir, unix socket | `0` on all three |
| `getxattr(name, ptr, 0)` | the value's length; the pointer is never read (a `(void*)1` probe answers the same) |
| a buffer one byte short | `ERANGE` |
| an attribute nobody set | `ENODATA` (61) |
| `XATTR_CREATE` on an existing attribute | `EEXIST` (17) |
| `XATTR_REPLACE` on a missing one | `ENODATA` |
| **both bits together** | **not `EINVAL`** — the existence rules apply, so `EEXIST` when it is there and `ENODATA` when it is not (the man page's "contradictory pair is `EINVAL`" is wrong) |
| a bit outside the vocabulary (`0x4`, `0x8`) | `EINVAL`, decided **before** the path is walked |
| value 65536 bytes / 65537 / 70000 | `0` / `E2BIG` (7) / `E2BIG` — and `E2BIG` is decided before the pointer is looked at |
| value pointer this kernel cannot read | `EFAULT` |
| empty value (size 0) | a value: set `0`, the length probe `0` |
| name 256 bytes / empty name / a bare prefix (`"user."`) | `ERANGE` / `ERANGE` / `EINVAL`, all before the path is walked |
| `listxattr` | names end to end, **each NUL-terminated** (one attribute of six bytes lists as seven), no trailing separator beyond that; probe = exact size, one byte short = `ERANGE`, size 0 ignores the pointer |
| `getxattr`/`listxattr` with a 70000-byte buffer | served — there is no size cap in this direction; only `setxattr`'s value is capped |
| `user.*` on a FIFO, a device node, a symlink via `l` | set `EPERM` (1); get `ENODATA`; list `0` |
| `user.*` on a directory, regular file, unix socket | set `0`; get/list carry the names |
| the following form through a symlink | reaches the target |
| `f*` forms over `O_RDONLY` and directory descriptors | served; an `O_PATH` descriptor is `EBADF` |
| `system.foo`, `foo.bar` | `EOPNOTSUPP` (95) — Linux's "no handler for this namespace" answer |
| `security.foo`, `trusted.foo` | stored by root, `EPERM` for uid 1000 (tmpfs keeps both, because it has LSM hooks and per-caller visibility) |
| ext4, `user.*` | same answers as the tmpfs for `user.*`; `security.`/`trusted.` `EPERM` for uid 1000 |

**Served, in that shape.** `src/vfs/xattr.rs` is the store and it is
host-compiled: `Vault` is one `critical_section::Mutex<RefCell<Vec<Entry>>>` per
inode, `classify` is the name/namespace check, `check_flags` the flags word, and
the module's eleven host tests pin the round trip, both probes, `ERANGE`,
`ENODATA`, the two flags bits, the 64 KiB edge and the empty value. `Inode`
grew one door, `fn xattr_vault(&self) -> Option<&Vault>` (default `None`), which
`RamFile`, `RamDir` and `RamSocket` answer with their own store; `RamFifo`,
`RamDev` and `RamSymlink` keep the default because the generic layer's per-kind
rule refuses them before any store is asked.

The handlers in `src/syscall/linux/fs/file.rs` were rewritten to the measured
precedence: `setxattr`'s flags word, then the value's size, then the name
(`ERANGE`/`EINVAL`), then the path, then the namespace, then the kind, then
whether the filesystem keeps a store, then the pointer. Three savings fall out
of that order: a bad flags word or name never pays for a walk (measured: the
same calls answer `EINVAL`/`ERANGE` on a path that does not exist), and a
filesystem with no store (`ext4`, `procfs`, `devfs`) preserves the old
`EOPNOTSUPP` for a request whose arguments are sound — so the two contracts
compose instead of one replacing the other.

**Named divergences.** (1) Only `user.*` is kept: Linux's tmpfs stores
`security.*` (world-readable) and `trusted.*` (root-only), and this kernel has
neither an LSM nor per-caller visibility to keep those properties honest, so
both answer `EOPNOTSUPP` — Linux's own answer for a namespace with no handler.
(2) `open(O_PATH)` is not a descriptor shape this kernel makes (the flag is
carried through `F_GETFL` like any other), so Linux's `EBADF`-over-`O_PATH` rule
has nothing to catch; the pin therefore does not claim it. (3) A *negative*
value pointer with a size of 0 is not read — the empty value is stored, so a
`setxattr` with `(void*)1, 0` succeeds where a filesystem without a store
answered its own refusal. (4) Nothing here charges an attribute to a mount's
usage: the precedent is `RamFs`'s directory entries, which are uncharged too.

**Pin**: `user/tests/src/bin/fs/t-xattr.rs`, rewritten from the refusal pin to the
new contract (44 claims): the store and its probes, both flags bits and their
measured non-`EINVAL` combination, the 64 KiB edge, every name refusal and its
precedence over the walk, the list encoding, the per-kind refusals, the fd
forms, procfs's `EOPNOTSUPP`, and a `mount -t tmpfs` whose file stores
`user.*` too. Its host branch carries the same claims against real Linux with
the three named divergences accepted there (`ours_or_linux`), so the program
measures Linux's shape rather than this kernel's special case.
x86_64 `all 231 user tests passed` (29.32 s, `mpos-kunit 34 passed`), aarch64
`all 230 user tests passed` (25.41 s, `mpos-kunit 34 passed`).
Counterfactual — `xattr_vault` answering `None` for every inode — is
`pass=230 fail=1` (231 built): `t-xattr` alone, 15 of its 44 claims red — every
one of them a store claim — while the flags, name and namespace refusals stayed
green, which is the shape the old pin had.

Files: `crates/err` (`ENODATA`), `src/vfs/xattr.rs` (new), `src/vfs/mod.rs`
(`xattr_vault`), `src/vfs/ramfs.rs` (three stores), `src/syscall/linux/fs/file.rs`
(the handlers), `user/tests/src/bin/fs/t-xattr.rs`, and the uapi/roadmap rows.
### 3.16 The mount API's superblock half — **DONE (2026-10-30)**

The mount family landed in two halves. The *attachment* half (`open_tree`,
`move_mount`, `mount_setattr`, item 122, §3.11) and the introspection pair
(`statmount`/`listmount`, item 129, §3.14) were already served; the *superblock*
half - `fsopen`/`fsconfig`/`fsmount`, the three calls that name a filesystem and
speak its options *before* there is a place to put it - answered `ENOSYS`, with
the note that "this kernel mounts a `FileSystem` object directly and has no
`fs_context` for those four to name".

That note was true of the code and wrong as a conclusion. `mount(2)` here
already builds the object and hangs it on a target in one function
(`mount_new`'s type match plus `MountTable::mount_at`); what it had no *door*
for was the middle state - a filesystem that exists and is attached nowhere. So
the item is the same model with the two ends cut apart, not a second model.

**Measured on Linux 7.2.11 first** (`p1.c/p2.c/p3.c/p4.c/p5.c`, built
`gcc -O1 -static`, run through `sudo -n unshare -m --propagation private`:
`fsopen` wants `CAP_SYS_ADMIN`, so an ordinary user's first answer is `EPERM`
and the reference needs the mount namespace; the probes are archived as
`probe_mntapi*.c`):

| call | Linux's answer |
|---|---|
| `fsopen("tmpfs", 0)` | a descriptor; `/proc/self/fd/N` → `anon_inode:[fscontext]`, `fstat` = 0-byte `0600` file, `fcntl(F_GETFL)` → `O_RDWR` |
| `read(2)` / `write(2)` on that context | `ENODATA` (61) / `EINVAL` (22); `pread`/`lseek` → `ESPIPE` (29) |
| `fsopen("nonexistentfs", 0)` | `ENODEV` (19) |
| `fsopen(..., 0x1)` / `(..., 0x8000_0000)` | accepted (`FSOPEN_CLOEXEC`, and the flag is *set*) / `EINVAL` |
| `fsconfig(SET_STRING, "size", "1M")` on a tmpfs context | 0 (tmpfs reads it) |
| `fsconfig(SET_STRING, unknown key)` / `SET_STRING` with a null value | `EINVAL` / `EINVAL` |
| `fsconfig(SET_BINARY)` / `SET_FLAG("size")` | `EINVAL` / `EINVAL` |
| `fsconfig(command 9)` | `EOPNOTSUPP` (95) |
| `fsconfig(CMD_CREATE)`, then any `SET_*` or a second `CREATE` | 0, then `EBUSY` (16) |
| `fsconfig(CMD_RECONFIGURE)` with an option, on a created tmpfs context | `EINVAL` |
| `fsmount` before `CMD_CREATE` / a second `fsmount` from one context | `EINVAL` / `EBUSY` |
| `fsmount`'s flag word | only `FSMOUNT_CLOEXEC` 0x1 and `FSMOUNT_NAMESPACE` 0x2; anything else `EINVAL` |
| `fsmount`'s *third* argument (mount attributes) | `RDONLY`/`NOSUID`/`NODEV`/`NOEXEC`/`NODIRATIME` accepted; `MOUNT_ATTR_IDMAP` `EINVAL` (no idmapped mounts) |
| the descriptor `fsmount` answers | `fstat` = the root directory (`041777` for tmpfs), `read(2)` = `EBADF` (9), `fsconfig` on it = `EBADF` |
| `move_mount(desc, "", …, MOVE_MOUNT_F_EMPTY_PATH)` | 0, and the name then answers the new filesystem's `st_dev` |
| `fspick(path)` on a mount point / a non-mount | a descriptor / `EINVAL`; `fsmount` of it `EBUSY`; `fsconfig(CMD_RECONFIGURE)` with nothing → 0 |
| `fsopen("ext4")`, `SET_STRING("source","/dev/null")`, `CMD_CREATE` | 0, then `ENOTBLK` (15) |

**What landed.** `fsopen`(430) names one of the twelve types `build_filesystem`
can build and answers a `FsContext` descriptor (`src/vfs/fscontext.rs`); the
descriptor reports a 0-byte file, `read(2)` is `ENODATA` and `write(2)` `EINVAL`
- the shape Linux gives it. `fsconfig`(431) speaks one `(key, value)` into the
context and `FSCONFIG_CMD_CREATE` builds the `FileSystem` through the *same*
factory `mount(2)` uses (the match was extracted out of `mount_new` into
`build_filesystem`, so the two doors cannot drift). `fsmount`(432) spends the
context once and answers a mount descriptor (`MountFd::fresh`) that carries the
never-mounted filesystem, its type, its source and its read-only bit;
`move_mount` then attaches it with `MountTable::mount_at` - a *first* mount, not
a bind, because `bind_mount` requires a source already served by a mounted
filesystem, which is exactly what this object is not. `fspick`(433) stays a
`ENOSYS` gap: what it picks a mount *for* is reconfiguration, and no filesystem
in this kernel can be reconfigured (Linux's own tmpfs answers `EINVAL` to a
reconfiguration that carries an option).

The state machine is the measured one and lives in the object rather than in
the syscall layer: an option after the creation is `EBUSY`, a second creation
`EBUSY`, `fsmount` before the creation `EINVAL`, a second `fsmount` `EBUSY`, and
a context closed before creation costs nothing (nothing was built).

**Two named divergences, and one that is not.** (1) An option this kernel does
not read is refused `EINVAL` rather than recorded into a data string nothing
parses - so a tmpfs `size=` was `EINVAL` where Linux accepts it until item 139
made the two numbers real (`§3.18`). That was
`mount(2)`'s own existing silence about the option made explicit; accepting it
would be the "returning success for something not implemented" rule 2 forbids,
and the alternative (implementing a tmpfs size budget through this door) is a
filesystem option the tmpfs does not take today. (2) No filesystem here takes
an option by descriptor, path or byte blob, so `SET_FD`/`SET_PATH`/
`SET_PATH_EMPTY`/`SET_BINARY` are `EINVAL` by name (Linux's own answer for a
type with no handler for the command). (3) Not a divergence but a fix found on
the way: a mount descriptor's `read(2)` used to be `EISDIR`, because its `fstat`
reports the root directory and the directory rule answered before the
descriptor could; Linux answers `EBADF` there (measured for both the `fsmount`
descriptor and the `open_tree` clone this kernel already served), so `Inode`
gained `refuses_file_io()` and the read door asks it before the kind. The same
answer now comes from both descriptors.

**Pin**: `user/tests/src/bin/fs/t-fsmount.rs` (21 claims - the context's shape, the
state machine's refusals, the descriptor's directory/`EBADF` shape, the attach
and the device the attached name answers). Its claims were first run *as a
reference against real Linux as root* (`sudo -n`, no `MPOS_ON_HOST`): every
claim agreed except the deliberate `size=` refusal, which was the point of it then (`item 139`
made that claim Linux's: `an option tmpfs reads moves its room`).
`t-mount-api`'s old quartet claim changed with the behaviour - it now asserts
the trio is served and `fspick` is still `ENOSYS`.

**Gates**: x86_64 `all 234 user tests passed`, `mpos-kunit 34 passed, 0 failed`;
aarch64 `all 233 user tests passed`, `mpos-kunit 34 passed, 0 failed`
(`fsmount-gate4.log`, `fsmount-gate-a1.log`). **Counterfactual**, two of them, and the first attempt is worth recording:
disabling `move_mount`'s fresh-attach branch (`fresh.filter(|_| false)`, which
falls back to the bind path) left the whole sweep **green** - a bind of the new
filesystem through an empty source name also resolves, so that branch is not
what the attach claim measures. The two stubs that do discriminate:
(1) the three dispatch arms put back to `ENOSYS` → `t-mount-api`'s `fsopen`
claim and `t-fsmount`'s first claims red, and the sweep reports 2 of 234
(`fsmount-cf2.log`); (2) `refuses_file_io()` skipped in the read
door → exactly one claim red, `read(2) on a mount descriptor is EBADF (is
-21)`, everything else green (`fsmount-cfb.log`) - the fix half
is pinned as sharply as the feature half.

Files: `src/vfs/fscontext.rs` (new), `src/vfs/mountfd.rs` (`FreshMount`, the
no-byte-stream door), `src/vfs/file.rs` (the read door asks it first),
`src/vfs/mod.rs` (`NoData`, `as_fs_context`, `refuses_file_io`), `src/uaccess.rs`
(`ENODATA`), `src/syscall/linux/fs/file.rs` (`build_filesystem` extracted, three
handlers, `move_mount`'s fresh branch), both `nr_*.rs` (430-432),
`user/tests/src/bin/fs/t-fsmount.rs` (new pin), `user/tests/src/bin/fs/t-mount-api.rs`
(the quartet claim), and the uapi/roadmap rows.

### 3.17 A node with no attributes refuses the change, it does not accept it — **DONE** (2026-10-30)

Item 137 named this divergence and deliberately did not widen its own fix: `chmod` on
a procfs node answered `0` here where Linux answers `EPERM`. The tempting rule — "a
filesystem that keeps no modes refuses `chmod`" — fails its own measurement, because
sysfs keeps no modes either and answers differently depending on who asks.

**Measured first** (Linux 7.2.11, `p1.c`, once as uid 1000
and once as root; every door in the `chmod` family, then `chown` and `utimensat`):

| target | uid 1000 | root |
|---|---|---|
| `chmod` / `fchmod` / `fchmodat(fd, "", AT_EMPTY_PATH)` on `/proc/self/status` | **EPERM** | **EPERM** |
| the same three on `/proc/sys/vm/max_map_count` | **EPERM** | **EPERM** |
| the same three on `/proc/self` (a directory) | **EPERM** | **EPERM** |
| the same three on `/sys/kernel`, `/sys/fs/cgroup` | EPERM | **0** |
| the same three on `/dev/null`, `/tmp` | EPERM (not the owner) | **0** |
| `chown(self)` / `fchown` / `utimensat` on `/proc/self/status` | 0 / 0 / 0 | 0 / 0 / 0 |
| the same three on `/proc/sys/vm/max_map_count` | EPERM / EPERM / EPERM | EPERM / EPERM / **0** |

The reading that matters: `EPERM` on procfs is **the node's answer, not a permission
verdict** — root reads the same `EPERM` an ordinary user does, because procfs's inodes
have no `setattr` operation at all. On sysfs the `EPERM` an ordinary user gets is the
ordinary owner/capability rule, and root's `0` there is the same question answered the
other way. Two questions, one of which this item can answer honestly and the other of
which it must leave named.

**Landed**: `Inode::refuses_mode_change()` — default `false`, and the question is asked
of the **inode** rather than the filesystem precisely because sysfs and procfs disagree
while both keeping no modes. procfs's five inode types (`ProcFile`, `ProcCtl`,
`ProcLink`, `ProcDir`, `ProcConfig`) answer `true`; `chmod_mode` (`src/syscall/linux/
fs/file.rs`) asks it immediately after the immutable check and **before** `may_setattr`,
so all four doors (`chmod`, `fchmod`, `fchmodat`, `fchmodat2`) answer `EPERM` without
ever consulting the caller — which is what makes root's answer the same as a user's.

**Pin**: `t-proc-modes` grows eleven claims, in the place that program is about: the
`EPERM` of `chmod` on `/proc/self/status` and `/proc/sys/vm/max_map_count`, the word
each reports afterwards (an answer of `0` that writes nothing is the shape this pins
against), `fchmod` and the `AT_EMPTY_PATH` spelling through a descriptor, and a tmpfs
control that the same call *is* accepted on a filesystem that keeps bits — so a blanket
refusal fails this program rather than passing it. All green on a current host first
(`MPOS_ON_HOST=1` against Linux 7.2.11), then on both machines.

**Gates**: x86_64 `all 236 user tests passed` / `mpos-kunit 34 passed, 0 failed`
(verdict `pass=236 fail=0`, `X-EXIT=0`, `attr-gate2.log`); aarch64 `all 235 user tests passed` / `mpos-kunit 34 passed` (`A-EXIT=0`, total 31.71 s, `attr-gate-a4.log`; the first two aarch64 attempts failed on stage 1 alone - the documented host-suite load flake, 706 tests green standalone - and one more on the documented console-RX kunit flake, `arch.console_receive` + `ipc.tty`; the re-run quoted above).

**Counterfactual**: the funnel's answer disabled (`if false && inode.refuses_mode_change()`) -> `t-proc-modes` alone red, `pass=235 fail=1` of 236, with exactly the four `EPERM` claims red - `chmod on /proc/self/status is EPERM … (got 0)`, `chmod on /proc/sys/vm/max_map_count is EPERM … (got 0)`, `fchmod on a proc file's descriptor is EPERM (got 0)`, `the AT_EMPTY_PATH spelling is EPERM too (got 0)` - while the two word claims and the tmpfs control stayed green, which is the point of claiming the control (`attr-cf.log`).

**What stayed named here** (closed by §3.19, item 140): `chown` and `utimensat` on a
procfs node answered `0` at this point; the two doors' refusals are the node's answer
rather than a store, and §3.19 landed them. sysfs's own `chmod` half — root's is `0`
and an ordinary user's is `EPERM` there, where this kernel answers `0` to both and
stores nothing — stays named in `docs/uapi/` §5.2.

**A lesson about the instrument.** The probe above ran its matrix as root, and the
matrix included `chmod("/tmp", 0640)`. It did what it was told: the development host's
`/tmp` lost its sticky bit and its `1777` for the length of a turn, and every command
the harness spawned failed in its own temporary directory before it could start. An
instrument that changes the machine it runs on is aimed at a path it created under
``, never at a directory the machine shares with everything else.

### 3.18 A memory filesystem's room is a number in its option string — **DONE** (2026-10-30)

`/tmp`'s byte budget (§8.0, `t-fill-ramfs`) was a fixed quarter of the machine and
nothing else: a mount could not be told how much room it had, and the number of
*names* it could hold was not a number at all. That second half is the same hole the
first one closed, one door over — a directory of empty files charges the mount no
bytes and costs one inode of kernel heap each, so a `create` loop asked the heap for
memory through a path with no bound on it, and the answer to a heap with nothing left
is a panic. Linux's tmpfs has both words in its option string and answers `ENOSPC` at
either.

**Measured first** (Linux 7.2.11; `mount(8)` is the instrument because it drives the
new mount API, so its errors are `fsconfig()`'s):

| option | measured |
|---|---|
| default | `df` shows **16 GiB** of a 32 GiB machine (half of memory); `df -i` shows 4 014 765 inodes (half the pages) |
| `size=1M` | `statfs` = 256 4 KiB blocks; sixteen 64 KiB writes landed, the seventeenth is **`ENOSPC`**, and the file is exactly 1 048 576 bytes |
| `size=4k`, `size=2m`, `size=1G`, `size=50%` | all move the number (`4k` → 4 096 bytes, `50%` → 16 444 481 536) |
| `size=0` | accepted: a mount with no room |
| `size=abc`, `size=-1` | refused, and the refusal names the call: `fsconfig() failed: tmpfs: Bad value for 'size'` |
| `nr_inodes=8` | the root counts: `df -i` shows 8 total, 7 free; the eighth name is **`ENOSPC`**; an `unlink` makes room for one more; a directory, symlink and FIFO are names too |
| `nr_inodes=0` | accepted, and behaves as "no number given" (the default) |
| `frobnicate=1` | refused: `tmpfs: Unknown parameter 'frobnicate'.` |

**Landed**: `Usage` carries a second ledger (`inodes`/`inode_limit`) beside its bytes,
charged before a node is built and given back when the last reference to the node
goes — which is Linux's shape (`shmem_free_inode` runs on eviction, not on `unlink`,
so an unlinked-but-open file is still counted) and is what keeps an `open`+`unlink`
loop from hiding its inodes from the ledger. Every inode type in the filesystem holds
the mount's `Arc<Usage>` and releases on `Drop`; the mount's own root is charged too,
because Linux counts it (a `nr_inodes=8` mount held the root plus seven names). The
default inode ceiling is **half the machine's pages**, Linux's default, and each charge
also asks `machine_has_room` for the node's few hundred bytes so a create loop cannot
take the last frame — the byte ledger's own argument, made for metadata.

`usage_from_options` parses the option string with Linux's `memparse` spellings (`k`,
`M`, `GiB`, …), `size=N%` as a share of physical memory, and `size=0` as a room of
zero; `nr_inodes=0` is the default. `mode=`, `uid=` and `gid=` are accepted and not
stored (this kernel's tmpfs root is `01777` because that is what `/tmp` is, and a
mount's ids are whoever created it — a named divergence). An unknown key, a bare
word, or a value that is not a number is `EINVAL`; a value is refused **at the
`fsconfig` call that carries it**, which is where Linux refuses it, not later at
creation.

Both doors pass the string: `mount(2)`'s `data` argument (which used to be ignored
for tmpfs) and `fsconfig(2)`'s recorded options (whose key gate now admits tmpfs's
six). That last one closes the divergence item 135 wrote down — "a tmpfs `size=` is
`EINVAL` here where Linux accepts it" — and `t-fsmount`'s claim moved with it from
"an option no filesystem reads" to "an option tmpfs reads moves its room" plus "a
size that is not a number is `EINVAL`".

**Pin**: `t-tmpfs-limits` (new). Claims: a `size=64k` mount takes exactly 64 KiB and
the next write is `ENOSPC`; an `nr_inodes=8` mount holds its root plus seven names
and the eighth is `ENOSPC`; a name removed makes room for one more; a directory is a
name the ceiling counts; `size=abc`/`size=-1`/`frobnicate=1` are `EINVAL`; and a mount
with no options is the default room. Its privileged claims are checked as a reference
against real Linux first (as root: every claim `ok:`), and skip with one passing note
on a host run without privilege.

**Host tests**: `the_option_string_names_the_mounts_room` (1 MiB / 4k / 2MiB / 50% /
0 / `nr_inodes=0` = default / six refusals) and
`a_name_past_the_inode_budget_is_enospc_and_one_given_back_fits` (a four-inode mount
holds root plus three, `ENOSPC` on the fourth, `unlink` frees one, a hard link is
*not* charged — another name for the same inode).

**Gates**: x86_64 `all 237 user tests passed` / `mpos-kunit 34 passed, 0 failed` (verdict `pass=237 fail=0`, `X-EXIT=0`, `tmpfs-gate4.log`); aarch64 `all 236 user tests passed` / `mpos-kunit 34 passed` (`A-EXIT=0`, `tmpfs-gate-a1.log`).

**Counterfactual**: the tmpfs arm back to `RamFs::new()` (the option string ignored, as it was before this item) -> `t-tmpfs-limits` alone red, `1 of 237`, with exactly its five discriminating claims red - `a size=64k mount takes exactly its 64 KiB and then answers ENOSPC`, `an nr_inodes=8 mount holds its root plus seven names, then ENOSPC`, and the three `mount refuses … with EINVAL` claims (an ignored option is accepted by definition) - while the control claims stayed green (`tmpfs-cf.log`).

**What the item does not claim.** The default *byte* ceiling is still a quarter of
memory rather than Linux's half, for the reason `Usage`'s doc gives (no swap, and the
page cache is the kernel heap here); and `nr_inodes`' ceiling counts nodes, not the
names their directories hold, so a mount can hold fewer names than inodes would
suggest when a name is shared by `link(2)` — Linux counts the inode once there too,
which is why a hard link is not charged.

### 3.19 A node that keeps no owner and no clocks refuses or drops, as Linux does — **DONE** (2026-10-30)

Item 138 gave a `chmod` on a procfs/sysfs node its refusal (`EPERM`, the node's own
answer, for root too) and named the other two attribute doors as still open: `chown(2)`
and `utimensat(2)` answered `0` everywhere, because this tree keeps no owner and no
timestamps to write. Linux has three different answers there, and which one a node
gives is a property of the node rather than of the caller.

**Measured on Linux 7.2.11 first** (`p1.c` for `chown`, `p2.c` for
the three `utimensat` shapes; run twice, as uid 1000 and as root; `status` = `EPERM`,
`denied` = `EACCES`):

| node (mode) | `chown(self)` | times "now" | times explicit | times null |
|---|---|---|---|---|
| `/proc/sys/vm/max_map_count` (`0644` root) | root **`EPERM`** / user `EPERM` | root `0` / user `denied` | root `0` / user `EPERM` | root `0` / user `denied` |
| `/proc/self` pid directory (`0555`) | **`EPERM`** for both | `EPERM` for both | `EPERM` both | `EPERM` both |
| `/proc/self/status` (`0444`, owned by the reader) | `0` both | `0` both | `0` both | `0` both |
| `/proc/uptime` (`0444` root) | `0` root / `EPERM` user | `0` / `denied` | `0` / `EPERM` | `0` / `denied` |
| `/sys/kernel` directory (`0755` root) | `0` root / `EPERM` user | `0` / `denied` | `0` / `EPERM` | `0` / `denied` |
| `/dev/null` (`020666` root) | `0` root / `EPERM` user | `0` / `0` | `0` / `EPERM` | `0` / `0` |
| a tmpfs file owned by the caller | `0` both | `0` both | `0` both | `0` both |

Three readings, and they are the design:

* a `/proc/sys` file **refuses the owner** (its inode has no `setattr`, so root reads
  what a user reads) and **drops the timestamps** (all three shapes are `0` to root);
* a pid directory **refuses both** - it mirrors a process, and Linux's mirror has no
  `setattr` either;
* everything else - a sysfs directory, a `/proc` file, a device node - **drops both**,
  and who may ask is the ordinary question on top: an ordinary user's timestamps on a
  `0444` node are `EACCES` for the "now" shapes and `EPERM` for an explicit pair
  (`setattr_prepare`'s two arms), and on a `0666` device node the "now" shape is `0`
  because write permission stands in for ownership.

This kernel before the change (measured by the temporary `t-proc-attrs-diag`, run in
the sweep and deleted again): `chown` `0` on every node including the two Linux refuses,
and `utimensat` **`EPERM`** on every node but `/dev/null`, because the node's default
`set_times` is a refusal and nothing overrode it.

**Landed.** Two trait doors beside item 138's `refuses_mode_change`:
`Inode::refuses_owner_change()` and `Inode::refuses_times_change()`, asked by their
handlers *before* the caller's standing because each is the node's answer. On procfs:
true for the owner on `ProcCtl` and on the mirroring pid directory, true for the times
on the mirroring directory only, and `set_times` answering `Ok(())` (accepted, dropped)
on the node types that accept it - `ProcFile`, `ProcCtl`, `ProcLink`, `ProcDir`. On
sysfs all five node types accept the timestamps the same way. The mirror is a flag on
`ProcDir` (`mirroring()`, set by `process_dir`) rather than "the directory has generated
children": `/proc` itself has those and Linux does not report it as a pid directory.
`may_touch` gained the rule the item needed: for a node that *reports* a mode without
*keeping* one, the write-permission arm asks the reported word (`may_by_mode`) instead
of `may_as`'s "not policed", which is what makes an ordinary user's `0444` answer
`EACCES` rather than `0`. `may_setattr` needed no change - it asks ownership, and the
reported owner is root's.

**Pin**: `user/tests/src/bin/proc/t-proc-modes.rs` grew an `owner_and_time_doors` half - the
sysctl's three time shapes and its refused `chown`, the pid directory's four `EPERM`s, a
proc file's accepted `chown`, and six claims from a child that dropped to uid 65534
(its `EACCES`/`EPERM` split on the sysctl, its device-node pair). The whole program was
run as root against real Linux first and answered every claim `ok:`.

**Gates**: x86_64 `pass=237 fail=0` / `mpos-kunit 34 passed` (`attr2-gate2.log`, `X-EXIT=0`); aarch64 `all 236 user tests passed` / kunit 34 (`verdict pass=236 fail=0`, `A-EXIT=0`, `attr2-gate-a1.log`).

**Counterfactuals**, both run on x86_64:

* the two refusal doors answering `false` - `t-proc-modes` alone red, `1 of 237`, with
  exactly three claims red (`chown on a /proc/sys file is EPERM even for root (got 0)`,
  `the pid directory refuses the three timestamps shapes with EPERM (got 0/0/0)`,
  `and it refuses chown with EPERM for root too (got 0)`), the drops staying green
  (`attr2-cfa.log`);
* `may_touch` back to the mode-less "not policed" answer - exactly two claims red, the
  child's "now" and null shapes on the `0444` sysctl (`bits 3a`), while its explicit-pair
  and `chown` claims stayed green because those are the ownership arm's
  (`attr2-cfb.log`).

**What stays named.** Per-process ownership: Linux's `/proc/<pid>` nodes are owned by
the process they describe, so a non-root caller's `chown(self)`/`utimensat` on
`/proc/self/status` is `0` there; this tree reports every procfs node as root's and
keeps no dynamic owner, so the same caller reads the root-owned file's answers
(`EPERM`/`EACCES`). That is an ownership model, not an answer, and it is the same
"reported, not kept" shape as item 137's mode. `chown` on a sysfs node answers `0` and
stores nothing - Linux's kernfs does store what root names, so a later `stat` differs
from this kernel's; named, not claimed.

### 3.20 A mount's room covers the attributes its inodes keep — **DONE** (2026-10-30)

R.8's last open door was the one item 132 wrote down as a divergence: a `RamFs`
charged file *contents* to a mount's room, and nothing else. An extended
attribute is kernel heap (a `String` name and a `Vec` value per attribute), so a
caller who set attributes in a loop grew the kernel heap with no mount budget in
the way — a `size=64k` tmpfs could hold a gigabyte of `user.*` values.

**Measured on Linux 7.2.11 first** (`p.c`, uid 0, a tmpfs
mounted `size=1M`): forty 64 KiB attributes (**2 621 440 bytes**) all answered
`0` on the same file, and one 64 KiB *data* write on that file still fit. So a
tmpfs's `size=` is a page-cache budget: attributes are the filesystem's metadata
and are not counted against it. Linux bounds them where it bounds any kernel
allocation — the allocator's answer, and under pressure the OOM killer, not
`ENOSPC`.

**Landed**: a store's bytes are charged to the filesystem's room through
`vfs::xattr::Budget` (`charge`/`release`). `RamFs` implements it with its own
`Usage`, so a node's vault (`Vault::with_budget`) charges a new attribute's name
plus value, a replacement's difference, and releases on remove, replacement and
the inode's own drop (`Vault::drop` gives back everything still held). A refused
charge is `ENOSPC` (`xattr::Error::NoSpace`) — the number a tmpfs already answers
when its size is reached, so a caller that treats one errno as "the filesystem is
full" sees the same thing on both of its doors. This kernel's `size=` therefore
means *everything this mount keeps*, where Linux's means *page cache*: a named
divergence in the direction the worst-case rule requires, and the reason it is
recorded here rather than claimed against Linux.

Named residual: **directory entries are still uncharged** — one name in a
`RamDir` is a `String`, so the same argument applies to names, and the fix is
the same shape. It is left named because the accounting has to agree with
`t-tmpfs-limits`' existing "a `size=64k` mount takes exactly its 64 KiB" claim,
which counts data only (as Linux's `size=` does), and that reconciliation is its
own measured item.

Pins: `src/vfs/xattr.rs`'s three host tests (a counting room: charge, replacement
difference, drop releasing) and `src/vfs/ramfs.rs`'s
`a_mounts_room_covers_the_attributes_its_inodes_keep` (a 64 KiB mount holds two
22 KiB attributes, refuses the third, and takes the third after one is given
back). `user/tests/src/bin/fs/t-xattr.rs` carries the same claims on the guest
(`a size=64k mount holds two 22 KiB attributes`, `a mount's size= covers the
attributes it keeps, so the third is ENOSPC`, `an attribute given back is room
for the next one`); a host run skips them because Linux accepts all three, which
is the divergence itself.

Gates: x86_64 `X-EXIT=0`, aarch64 `A-EXIT=0`. Counterfactual: with the vault
built by `Vault::new()` instead of `Vault::with_budget(...)`, `t-xattr`'s third
claim answers `FAIL: a mount's size= covers the attributes it keeps, so the third
is ENOSPC` while the other two stay green — the claim is the budget's, not the
mount's.

### 3.21 A mount's room covers the names it holds — **DONE** (2026-10-30)

§3.20 closed the attribute door and left this one named: a directory entry is a
`String` on the kernel heap, and nothing charged it to the mount, so a caller
creating names in a loop could grow the heap past any `size=` — the same
worst-case shape as the attributes, one door over.

**Measured on Linux 7.2.11 first** (`p.c`, root, a tmpfs
mounted `size=65536`): ten thousand empty files with ten-byte names — about
100 kB of name bytes on a mount whose number is 64 kB — were all created, and
the mount still worked. A tmpfs's `size=` is page cache; names are dentries and
answer to the allocator. So this again is this kernel's own bound, not Linux's,
and the divergence is named rather than claimed against it.

**Landed**: every place a name enters a directory charges its length to the
mount's room (`Usage::charge_name`), and every place one leaves gives it back
(`release_name`): `create` (release again when the name turns out taken),
`symlink` (the name *and* the path it points at — both are bytes the mount
keeps), `link` (a second edge is a second name), `unlink`/`rmdir` (release after
the removal succeeded). A refused charge is `ENOSPC`, the same number the data
and attribute doors answer.

**The one existing claim this had to reconcile**: `t-tmpfs-limits`'s "a
`size=64k` mount takes exactly its 64 KiB and then answers ENOSPC" counted data
only, as Linux's `size=` does. A file's name is now part of that 64 KiB, so the
fill names its own file (`fill`, four bytes) and the claim became "holds its
name plus the rest of its 64 KiB" — `65 536 - 4` bytes land, the next one is
`ENOSPC`. That is the honest reading of this kernel's `size=` now, and the
reconciliation is the reason the item was named rather than folded into §3.20.

Host tests: `a_mounts_room_covers_the_names_it_holds` (a 8-byte mount: `abcdef`
fits, `ghij` is refused, the name given back makes room, a hard link takes room
again, a symlink asks for its target's path too) and the ledger test's numbers
now count the name (`3001` for a three-thousand-byte file called `a`).
`t-tmpfs-limits` carries the reconciled claim on the guest.

Gates: x86_64 `pass=238`, aarch64 `all 237`, both `mpos-kunit 35 passed`.
Counterfactual: `Usage::charge_name` answering `true` without charging →
`t-tmpfs-limits` alone red, exactly `a size=64k mount holds its name plus the
rest of its 64 KiB, then answers ENOSPC`, because the data alone then fits.

### 3.22 A pid directory names the process it describes — **DONE** (2026-10-30)

The pid tree reported root's ownership for every node it made, which is what a
`stat /proc/<pid>` of any program's directory answered. Linux does not: the
nodes describing a process belong to that process.

**Measured first** (Linux 7.2.11, `powner.c`, `powner2.c`
and `powner3.c`, as uid 1000 and as root). A plain process (uid 1000, dumpable
1) hands its ids to everything; a child that changed its ids (`setuid(65534)`,
which clears the dumpable flag) keeps them **only on the names**:

| node | mode | plain uid-1000 process | `setuid`-dropped child (dumpable 0) |
|---|---|---|---|
| `/proc/<pid>` | `0555` | 1000/1000 | **65534/65534** |
| `/proc/<pid>/task/<tid>` | `0555` | 1000/1000 | **65534/65534** |
| `/proc/<pid>/status` | `0444` | 1000/1000 | **0/0** |
| `/proc/<pid>/fd` | `0500` | 1000/1000 | **0/0** |
| `/proc/<pid>/ns` | `0511` | 1000/1000 | **0/0** |
| `/proc/<pid>/cwd`, `/proc/<pid>/root` (links) | `0777` | 1000/1000 | 1000/1000 |

A root process answers `(0, 0)` everywhere, so the two rules below are only
distinguishable on a process that changed its ids - the same shape as item
140's two attribute doors, and the reason this pin needs a child fixture rather
than a claim about the sweep's own root identity.

The two rules:
- the directory that **names** a process carries the process's `euid`/`egid`,
  whatever its `dumpable` flag says;
- everything **inside** it follows the `dumpable` flag, which a changed `euid`
  clears (`Credentials::on_identity_change`, `crates/cred/src/lib.rs`) - so the
  same process's `status` and `fd` answer root.

**Landed.** `mpos_cred::process_dir_owner` and `mpos_cred::task_dump_owner`
(pure, host-tested against the table above, in the crate the rules belong to),
one new default door `Inode::adopt_process(ids, dumpable)`, and in procfs an
`Inherited` cell per node plus, on a `ProcDir`, the process it names. The
adoption happens in `ProcDir::lookup`: a node built on demand *after* the
process directory was made (the `fd` directory, the `ns` directory, a task's
directory, and each of their entries) is handed the process on the way out, so
the rule is one funnel rather than a constructor argument threaded through every
builder. `/proc/<pid>/task/<tid>` is a mirroring directory now too - it names a
thread the way `/proc/<pid>` names a process - which also gives it the attribute
refusals item 138 gave the pid directory. `status` prints its `Uid:`/`Gid:`
lines from the task's identity (real, effective, saved, filesystem) instead of
four zeroes.

**Pin**: `user/tests/src/bin/proc/t-proc-owner.rs`, seven claims, with the child
fixture staying alive on its stdin while the parent inspects `/proc/<pid>`. Its
first version had the child exit before the parent looked, and every ownership
claim failed against Linux for the trivial reason that the pid was gone - the
fixture now keeps the process alive until the parent is done. Reference run:
against real Linux 7.2.11 as root, all seven `ok:`.

**Gates**: x86_64 `verdict pass=240 fail=0` (25.73 s), aarch64 `all 239 user
tests passed` (25.84 s, `-35.9%`); both `mpos-kunit 35 passed`.

**Counterfactuals**, one per half of the rule:
1. the two `adopt_process` calls dropped (from `process_dir` and
   `thread_dir`) -> `t-proc-owner` alone red, exactly `the process's directory
   names the user it runs as` and `its thread directory carries the same ids`;
2. the `dumpable` flag ignored (every node handed `process_dir_owner`'s answer)
   -> exactly `a file inside it is root's, because the process made itself
   un-dumpable` and `the fd directory follows the dumpability, not the name` red,
   the other five green.

**Named divergences.** Linux's exemption for the naming directory is a predicate
in its own source; this kernel states the same set of rows structurally ("a
directory that mirrors a process") and pins the measured table.

### 3.22a The links and the thread's own trees, and a foreign descriptor followed — **DONE** (2026-10-30)

The ownership rule above stops at names; this section is what came after it,
and it found two shapes missing rather than two rules wrong.

**Measured first** (`p2.c`, Linux 7.2.11, run as uid 1000
and as root; `lstat` and `stat` asked separately). A plain process owns
everything in its own entry — `/proc/<pid>` `0555`, `fd` `0500`, `fd/0` link
`0500`, `ns` `0511`, `ns/net` `0777`, `exe` `0777`, `status` `0444`, all
uid 1000. A `setuid`-dropped process (`dumpable == 0`) still owns the two
directories that *name* it — `/proc/<pid>` and `/proc/<pid>/task/<tid>`, uid
65534 — and everything else answers **root**: `fd` `0500`, `fd/0` link `0500`,
`ns` `0511`, `ns/net` `0777`, `exe` `0777`, `status` `0444`, and
`/proc/<pid>/task/<tid>/fd/0` the same. So the two rules are exactly the two
functions of §3.22, one applied per node.

**Landed.** `t-proc-owner` gained seven claims for those nodes (the link's own
`lstat`, because a descriptor's *target* has an identity of its own), and
`/proc/<pid>/task/<tid>` gained the two subtrees Linux has there and this tree
did not: `fd` (`0500`, the process's descriptor table — a thread shares it) and
`ns` (`0511`, the same namespace objects), both inheriting down the `lookup`
funnel like every other child.

The second finding is a following question rather than an ownership one:
`stat("/proc/<other>/fd/0")` used to answer `ENOENT`, because the walk's magic
link door is [`Inode::as_fd`], whose answer is a descriptor **number** — only
meaningful in the caller's own table, so it refuses another process's link.
Linux follows that link to the very file the process holds
(`p2.c`: `stat` reports the pipe's `S_IFIFO`, `lstat` the
link). The fix adds the second payload door, [`Inode::as_fd_inode`] — the link
answers with the **inode** for a foreign descriptor (from
`sched::descriptor_inode_of`, the sibling of the `descriptor_access` that
already answered `fd/<N>`'s own word), and the walk pushes it the same way it
pushes the own-descriptor arm. `/proc/self/fd/<N>` is unchanged: its `as_fd`
answer still works, and the inode door is what a *foreign* name needed.

**Pin**: `t-proc-owner`'s new claim compares the *kind* `stat` of the link
answers with the kind the child's own `fstat(0)` reports — the descriptor the
child inherits belongs to the harness, so naming one would pin the harness
rather than the rule. Reference run against Linux as root: `got Some(4096)`
(`S_IFIFO`), `PASS`.

**Gates**: x86_64 `verdict pass=240 fail=0` (23.72 s), aarch64 `pass=239
fail=0` (43.52 s), both `mpos-kunit 35 passed, 0 failed`.

**Counterfactual**: the `as_fd_inode` arm removed from the walk ->
`t-proc-owner` alone red on exactly `a foreign descriptor's second name is the
file it holds (got None)`, the other thirteen claims green.

**Named residual**: what is still not policed is *who may read* another
process's tree — Linux's `ptrace_may_access`, which a `dumpable` flag and a uid
answer together. This kernel's uid answers ownership and permission but not
access: a process can read a sibling's `/proc/<pid>/status` it does not own.
Recorded in `docs/uapi/` §5.1's process-tree item.

### 3.23 sysfs reports its word and keeps it — **DONE** (2026-10-30)

sysfs reported a word and kept nothing: every node answered its kind's constant,
a directory answered `0` and left the rendering to the stat door, and
`keeps_modes()` was `false` - so `may_as` said "not policed" and an ordinary user
reached a write descriptor on a `0444` attribute while a root `chmod` answered
`0` and stored nothing.

**Measured first** (Linux 7.2.11, `p.c`, `p2.c`, `p3.c`,
as uid 1000 *and* root): `/sys` is `0555`, a directory under it `0755`, a
read-only attribute `0444` and a writable one `0644`. Root's
`chmod 0700 /sys/kernel` answers `0` and `stat` then reports `0700` - the word is
stored on the inode, so **the next process sees it** - while an ordinary user's
is `EPERM` (1) and leaves the word alone. The descriptor door (`fchmod` of an
attribute's fd) takes the same path. And `open` of a `0444` attribute `O_WRONLY`
is `EACCES` (13) **for root too**: the attribute has no write method, so the
refusal is the node's answer and not a permission-bit question. `O_RDONLY`
answers a descriptor for both callers.

**Landed.** Each sysfs node carries its word in an `AtomicU32` initialised with
the kind's constant; `keeps_modes()` is `true`, so `may_as` polices the word like
any other filesystem's, and `set_mode` stores what a permitted `chmod`/`fchmod`
writes (masked to the `07777` triads, as `chmod(2)` masks). `SysDir::new` now
passes `0755` instead of `0`: a directory used to report `0` because the stat
door rendered the kind's default, but `mode()` is the word a permission check
reads, and a `0` there is the `0000` no `chmod` can set. The one directory with
its own word, `/sys`, still passes `0555` through `SysDir::own`.

**Pin.** `t-proc-modes`'s `sysfs_modes` half (11 claims): root's `chmod` on a
directory is `0` *and* the word stat then reports is the one it wrote; root's
`fchmod` of an attribute's fd is `0` and the word moves; a child that dropped to
uid 65534 gets `EPERM` for the `chmod`, `EACCES` for the write descriptor and a
descriptor for the read one; and the directory's word is still root's afterwards.
Every word the claims move is put back, so the tree is unchanged when the run
ends. The attribute is whichever one the machine publishes (this tree's
`/sys/kernel/ostype`, Linux's `uevent_seqnum`), so the pin's reference run is
real Linux as root - all claims `ok:` there.

**Gates**: x86_64 `verdict pass=240 fail=0` (20.80 s), aarch64 `pass=239 fail=0`
(53.06 s; the TCG arm's spread, not a cost of this change - the policing is one
atomic load per open); both `mpos-kunit 35 passed`; host unit tests 716.

**Counterfactual**: `set_mode` accepting and dropping the word (`let _ = mode`)
-> exactly the two store claims red, `and the word it wrote is the one stat
reports` (got `0755`) and `and the word moves with it` (got `0444`), with the
`chmod`/`fchmod` answers still `0` - the shape this item pins against.

**Named divergence, closed since.** Root's `open(O_WRONLY)` on a read-only
attribute answered a descriptor here, where Linux refuses the `open` itself
(`EACCES`) - closed by §3.25, the method door: the refusal is Linux's
`do_dentry_open` and not a permission verdict. The word lives on the node and
Linux keeps it on the inode - same lifetime, same visibility.

### 3.24 A node that describes a process is read by a caller that may inspect it — **DONE** (2026-10-30)

`/proc/<pid>/maps` reports `0444`, and an ordinary user cannot read another
user's. That is not a contradiction in Linux's file mode; it is a second rule on
top of it, and the mode is not the one that decides. Measured first, because the
answer looks like a permission verdict and is not one.

**Linux 7.2.11** (`p.c`, a reader at uid 1000 over a
plain root child and over a child that dropped to uid 65 534; and the same
probe run as root):

| door | root target, reader uid 1000 | reader root |
|---|---|---|
| `/proc/<pid>` `opendir` | ok (54 entries) | ok |
| `status` / `cmdline` / `stat` read | ok | ok |
| `maps` read | `EACCES` (13) | ok |
| `environ` read | `EACCES` | ok |
| `fd` `opendir` | `EACCES` | ok |
| `fd/0` `readlink` | `EACCES` | ok |
| `exe` `readlink` | `EACCES` | ok |
| `ns/net` `readlink` | `EACCES` | ok |

`maps` is `0444` and `smaps` `0444`; `environ` is `0400`. So the refusal on
`maps` cannot be its word. The rule behind it is `ptrace_may_access`: a caller
may read what a process's *memory* files say when the two share a uid and the
target is dumpable. One measurement makes that concrete and is worth writing
down because it looks like a contradiction: a process that **reached** uid 1000
through `setuid(2)` is refused a root process's `maps`, while a process started
*as* uid 1000 (`sudo -n -u '#1000'`) is allowed it — the transition is what
`ptrace_may_access` reads, not the id. This kernel implements the rule the probe
drives: `shares_uid` over the four id pairs of the caller against the target's
credentials, plus `target dumpable != SUID_DUMP_DISABLE`
(`crates/cred/src/lib.rs`'s `ptrace_may_access`), which is also what
`sched::may_inspect` answers.

**The shape, as landed.** Two doors on `Inode` name the fact, and one funnel
uses it:

- `fn mode_polices_access(&self) -> bool` — the word this node reports *is* the
  verdict for reading/writing/searching it, because the filesystem keeps no
  modes and no handler does the check. procfs answers `true` on the descriptors
  and euid; the sysfs half is item 144's (`keeps_modes`).
- `fn describes_task(&self) -> Option<usize>` — the process a node answers
  *about*: a `ProcFile` built by `task_file(slot, generate)` (`maps`, `smaps`),
  an `fd`/`ns` link, and the `fd` directory. `readlink_named` and the walk ask
  it before the node's own answer.
- `may_access` runs `sched::may_inspect(TaskId(pid)) == Some(false)` first and
  answers `EACCES` before the mode check; `None` (the task is gone) falls
  through, which is exactly what `t-ns-time` measures for a dead process's
  namespace link.
- `readlink`'s check is `== Some(false)`, not `!= Some(true)`: the first attempt
  used the second and turned a dead process's `ns/time` link into `EACCES`
  (`t-ns-time` went red on exactly that claim) — the difference between "the
  machine refuses" and "the machine has nothing to ask".

**The pin** is `user/tests/src/bin/proc/t-proc-access.rs`, 8 claims: another uid
reader is refused `maps` (`EACCES`), is *allowed* `status`/`cmdline`/`stat`,
is refused the `fd` directory and its entries, `exe` and `ns/net` (readlink),
while root reads `maps` and lists `fd`. Its host branch prints the reference
verdicts for a root process and a dropped child.

**Named divergences, plainly.** (1) The reader's own credential *transition* is
not modelled here: `may_inspect` answers on ids and dumpability, so a process
started as uid 1000 reads a root process's `maps` on Linux and is refused here
(the probe's own shape is the one the pin drives, and the measurement above
records why the two differ). (2) `pagemap`/`mem`/`auxv` were not served at the time
(the state this measurement records - `auxv` was built later, `pagemap` by item
269 / §6.150, `mem` still has no node), so their verdicts were moot. (3) `/proc/<pid>/environ` is refused by its `0400`
word, which this tree already policed, not by the ptrace rule — same errno, a
different door.

**Gates.** x86_64 `verdict pass=241 fail=0`, `mpos-kunit 35 passed`
(`access-gate1.log`, `X-EXIT=0`); aarch64 `verdict pass=240
fail=0`, `mpos-kunit 35 passed` (`access-gate-a3.log`,
`A-EXIT=0`) — after two runs whose lane 1 hit the documented EL0 flake onset
(`EXCEPTION: synchronous ESR_EL1 0x96000047` at `FAR_EL1
0xffffffff802ff000`, before any user program, with the lane then hanging at the
dump; killed that lane's QEMU and re-ran).

**Counterfactual.** With `sched::may_inspect` answering `Some(true)` for every
live process (the pre-item behaviour: nothing asked it), the gate went to
`pass=239 fail=2`: `t-proc-access`'s `its maps is still the owner's alone` red —
the claim that is *not* also enforced by a mode — and `t-pidfd` red, because
`pidfd_open`/`pidfd_send_signal` ask the same predicate. The `fd` directory and
the links stayed green under the stub, which is itself a measurement: those
refusals are carried by their `0500`/`0700` words, so only the `0444` file needed
the second rule.

### 3.25 An open for writing asks the method, not only the word — **DONE** (2026-10-31)

Item144 left one sentence named: root's `open(O_WRONLY)` on a read-only sysfs
attribute answered a descriptor here, where Linux refuses the open itself. It
looked like a permission question and is not one - the word says `0444` to
everyone equally, root's permission override passes it, and Linux still says
`EACCES`. The rule is Linux's `do_dentry_open`: a write-mode open asks whether
the node **has** a write method, and kernfs's read-only attributes do not.

**Measured first** (`q.c`, Linux 7.2.11, uid 1000 and root):

| node | word | `O_WRONLY` as uid 1000 | `O_WRONLY` as root |
|---|---|---|---|
| `/sys/kernel/uevent_seqnum` | 0444 | `EACCES` | **`EACCES`** |
| `/sys/devices/system/cpu/online` | 0444 | `EACCES` | **`EACCES`** |
| `/sys/kernel/vmcoreinfo` | 0444 | `EACCES` | **`EACCES`** |
| `/sys/class/net/lo/address` | 0444 | `EACCES` | **`EACCES`** |
| `/sys/class/net/lo/mtu` | 0644 (writable) | `EACCES` | descriptor |
| `/proc/version` | 0444 | `EACCES` | descriptor |
| `/proc/self/environ` | 0400 | `EACCES` | descriptor |
| a `0444` regular file | 0444 | `EACCES` | descriptor |
| `/sys/kernel` (directory) | 0555 | `EISDIR` (21) | `EISDIR` |

Two lines carry the whole design. Root on a read-only **sysfs** attribute is
refused, so the rule cannot be the mode (root overrides 0644/0444 on a regular
file and gets a descriptor — last-but-one row). Root on a read-only **procfs**
file is *not* refused, because procfs's file operations carry a write wrapper
that fails later at the write; only kernfs asks the method at the open. And a
directory's `EISDIR` still comes first, root included.

**Landed.** One door and one refusal:

- `Inode::has_write_method() -> bool` (default `true`), documented as "the word
  is a permission, the method is what an open for writing needs". `SysFile`
  answers `false` — a value kernfs renders and nothing sets, whatever `chmod`
  later puts in the word.
- `open_linux` refuses a `want & W_OK` open of such a node with `EACCES` after
  `may_access` and before the immutable/append-only checks — the same place
  Linux's `do_dentry_open` runs it — closing the descriptor on the way out,
  exactly as the other refusals there do.

**Pin.** `t-proc-modes`'s `sysfs_modes` half gained four claims, run as root
(the sweep is root): root's `O_WRONLY` on the read-only attribute is `EACCES`
and `O_RDWR` likewise, while `O_RDONLY` is a descriptor; and the contrast that
keeps the rule honest — root's `O_WRONLY` of a `0444` **regular** file is a
descriptor, so the claim is about the method and not the mode. Reference run
against real Linux as root (`sudo -n`): all four `ok:`, `PASS`.

**Gates**: x86_64 `verdict pass=241 fail=0`, `mpos-kunit 35 passed`
(`wopen-gate1.log`, `X-EXIT=0`); aarch64
`verdict pass=240 fail=0`, `mpos-kunit 35 passed`
(`wopen-gate-a1.log`, `A-EXIT=0`).

**Counterfactual**: the refusal's condition made permanently false (the
pre-item behaviour) -> `1 of 241`, `t-proc-modes` alone, red on exactly
`root's write-open of a read-only attribute is EACCES (got 3, errno 1)` and
`and O_RDWR is refused the same way (got 4, errno 1)`; the unprivileged half
stayed green, which is the point — a mode-only kernel refuses the user and hands
root a descriptor.

### 3.26 The `relatime` test was order-dependent, so stage 1 was green by luck — **FIXED** (2026-11-04)

The gate's stage 1 kept going red on `vfs::ext4::tests::relatime_moves_atime_only_when_something_has_happened`
and nowhere else, and the reading written down twice (here and in §6.77c) called it an "unexplained
concurrency transient" because the standalone rerun of the gate's own cargo command was always green.
That reading was wrong, and the measurement that replaces it is unambiguous:

```
$ .../mpos-faf2fc10fb146839 relatime_moves_atime_only_when_something_has_happened --test-threads=1
test result: FAILED. 0 passed; 1 failed; 0 ignored; 0 measured; 725 filtered out
$ .../mpos-faf2fc10fb146839 vfs::ext4::tests:: --test-threads=1
test result: FAILED. 55 passed; 1 failed; 0 ignored; 0 measured; 670 filtered out
$ cargo test -p mpos --lib --target x86_64-unknown-linux-gnu
test result: ok. 726 passed; 0 failed      (12 runs in a row, and 3 more under load)
```

**It fails every time it runs alone and passes only behind ~700 neighbours.** The mechanism is the
host clock. `src/vfs/ext4/inode.rs` answers `now()` from a real clock on the machine and from a
process-global counter on the host:

```rust
#[cfg(not(target_os = "none"))]
pub(crate) fn now() -> u32 {
    static HOST_NOW: AtomicU32 = AtomicU32::new(1_700_000_000);
    HOST_NOW.fetch_add(1, Ordering::Relaxed)
}
```

The test created a file (three draws), invented `first` from its own stamps, wrote 9 bytes (which
stamps `mtime`/`ctime` from `now()`), and then asked for `touch_atime(first + 20)` and asserted
`atime() > first`. `touch_atime` (`src/vfs/ext4/mod.rs:1419`) moves the clock only when

```rust
data.atime <= data.mtime || data.atime <= data.ctime || stamp.saturating_sub(data.atime) >= DAY
```

and in isolation `first + 20` outran every mtime a three-draw write could produce, so none of the
three clauses fired, `touch_atime` did nothing, and the assert `a read after a write moves the clock
again` fired. In the full suite ~700 other tests had advanced `HOST_NOW` far enough that the write's
own stamps were ahead of `first`, and the test passed. Two days of gate reds were this, and the
concurrency story was a coincidence of *when* the ext4 module happened to be scheduled.

Same shape as the two AGENTS.md §5 entries that were already written down (the `rand` generator and
the devpts option tests): **a module global read or written by parallel tests**.

**The fix** makes the claim true at any position in the run by asking the write for its own clocks
instead of inventing one:

```rust
file.write_at(0, b"payload").unwrap();
let written = file.mtime().max(file.ctime());
assert!(written >= born, "the write moved the metadata clocks");
file.set_times(born, written).unwrap();
file.touch_atime(written + 1).unwrap();
assert_eq!(file.atime(), written + 1, "a read after a write moves the clock again");
```

`set_times(born, written)` is the load-bearing half: without it the atime is still ahead of the
write's clocks, so the rule's `atime <= mtime` clause is unreachable and the same assert fails at a
different line (measured: a first attempt that only moved the stamp ahead of the write still failed
at `src/vfs/ext4/mod.rs:2605`).

**Pinned by the existing test, counterfactually.** Alone before the fix: `FAILED. 0 passed; 1 failed`,
ten runs out of ten. Alone after: `ok. 1 passed`, five runs out of five. The module filter went from
`55 passed; 1 failed` to `56 passed; 0 failed`, and the full suite stayed `726 passed; 0 failed` on
four consecutive runs.

**Rule for the next test that reads a clock:** a test asserting a *relationship* between two stamps
must derive both from what the code produced, never from numbers the test itself made up — the host
clock is a counter whose position depends on how many other tests ran first.

### 3.27 A stale membership entry left its slot in *no* group, so the second cgrouped program in a boot was missing from the root — **FIXED** (2026-11-04)

AGENTS.md §5 had carried this as an **observed flake, not a diagnosis**: `cargo xtask test` going red on
`t-cgroupfs`'s `mkdir grp: Os { code: 17, kind: AlreadyExists }` (`=== FAIL t-cgroupfs exit=134`), twice,
both times re-running green. The isolated shape was fine — `t-cgroupfs` alone on a fresh boot passed three
times over — which is exactly the reading that kept it a flake. What settled it was running the program
**twice in one boot** (`cg-boot.sh` boots the same OVMF/QEMU wiring as
`one-test-boot.sh` with an `/init` that runs `/bin/t-cgroupfs` twice, `cg-init.sh`):

```
=== first exit=0
FAIL:  the root's cgroup.procs lists this program
=== second exit=1
```

Every claim passed on the second run except that one, and it is the first membership claim in the program.
The `EEXIST` the gate reported is a *later* symptom of the same thing: the program leaves its group behind
when an earlier claim has already failed in a way that skips its cleanup.

**The rule was written down and not implemented.** `src/vfs/cgroupfs.rs`'s header says what a stale entry
means: "The generation beside the node is the slot's tenant when the write was made: a lookup whose
generation has moved on is a stale entry for a reused pid, and reads as *root*". `group_of` implements it
(the generation is a **guard** on the arm, so a moved-on entry falls to `_ => the_tree()`), and `members_of`
did not:

```rust
Some((tenant, at)) => tasks::generation_of(tid) == Some(*tenant) && Arc::ptr_eq(at, node),
None => node.is_root,
```

A stale entry therefore compared false for **every** node — the tenant belonged to no group at all, so it
was missing from the root's `cgroup.procs` (and from every group's). The tree is one machine-wide hierarchy
(`static TREE`) that outlives every program that mounts it, and memberships are keyed by the task **slot**
with the slot's generation stored beside them; `TaskTable::alloc_slot` (`src/sched/runtime/task.rs:2153`)
bumps that generation on every allocation, so the first program to exit a cgroup hands its slot to the next
one as a stale entry. That is why it took a *second* run in the same boot to see it: the gate's lanes each
boot fresh, and two cgroup programs sharing a lane is the shape that makes the slot get reused.

**The fix** puts the generation back where it belongs — in the match arm, as a guard:

```rust
Some((tenant, at)) if tasks::generation_of(tid) == Some(*tenant) => Arc::ptr_eq(at, node),
_ => node.is_root,
```

which is the same shape `group_of` already had. The two readers can no longer disagree about what a stale
entry means.

**Pinned, twice over.**

1. The two-run boot: before, `=== second exit=1` with the claim above red; after, `=== first exit=0` and
   `=== second exit=0`.
2. Two claims added to `t-cgroupfs` (so the gate itself runs the shape from now on): "a forked child moves
   itself into the group" and "a slot a cgrouped task left behind still reads as root for its new tenant"
   — the second forks a child into `grp`, waits for it, then forks again so the new leader takes the slot
   the cgrouped child released, and asks whether the root's `cgroup.procs` lists it. Counterfactual on a
   single boot with the old arm restored (`src/vfs/cgroupfs.rs` backed up, both kernel and loader rebuilt):
   `FAIL:  a slot a cgrouped task left behind still reads as root for its new tenant`, `FAILED`,
   `=== t-cgroupfs exit=1`; with the fix, both `ok:` and `=== t-cgroupfs exit=0`.

**Rule:** when two readers of the same map are documented to agree, the *shape* of the agreement is part of
the rule — a generation test folded into the arm's body with `&&` answers a third thing (neither this node
nor any other) that nobody wrote down.

### 3.28 The cgroup tree outlives its mounts, so a program's groups are still there for the next program (LANDED 2026-11-04)

Two programs in the sweep each make a group called `grp`. They got away with it until a lane happened to
place them next to each other, and then `t-cgroupfs` died of `mkdir grp: Os { code: 17, kind:
AlreadyExists }` with its first six claims green — a shape that reads like a stale dentry in the kernel
and was recorded as one in `AGENTS.md` §5 for two days.

**Measured, in the order that fails.** `ns-then-cg-init.sh` boots once and runs
`/bin/t-ns-cgroup` then `/bin/t-cgroupfs`, which is what a lane does when the two land together:

```
--- before the fix
=== ns exit=0
=== first exit=134        <- t-cgroupfs's create_dir(grp) answered EEXIST
--- after
ok:    the groups this program made are gone from the machine's tree
=== ns exit=0
=== first exit=0
=== second exit=0
```

**Why the group survives.** `src/vfs/cgroupfs.rs` keeps **one** machine-wide hierarchy
(`static TREE: Mutex<RefCell<Option<Arc<CgDir>>>>`, `the_tree()`), and a mount is a view of it, not a
copy. `t-ns-cgroup` unmounted its own mount and moved itself back to the root, which leaves the tree
empty of *members* — but `grp` and `grp/sub` are still children of the root, and the next mount is a view
of the same tree. Linux answers the same way: `cgroup2`'s root is refcounted and only destroyed when its
last mount is gone **and it has no children**, so a child keeps the group visible to the next mount. The
kernel is not wrong here; the program's tail comment was. It said "leave the tree as it was found" and
did half of it.

**The fix** is in `user/tests/src/bin/ns/t-ns-cgroup.rs`'s tail: after moving itself back to the root,
`std::fs::remove_dir` the two groups it made, then assert the **state** the kernel reports rather than the
two calls' returns —

```rust
let _ = std::fs::remove_dir(format!("{AT}/grp/sub"));
let _ = std::fs::remove_dir(format!("{AT}/grp"));
r.check(
    "the groups this program made are gone from the machine's tree",
    !std::path::Path::new(&format!("{AT}/grp/sub")).exists()
        && !std::path::Path::new(&format!("{AT}/grp")).exists(),
);
```

**Counterfactual** (the two `remove_dir` lines deleted, program rebuilt, same two-program boot):
`FAIL:  the groups this program made are gone from the machine's tree`, `=== ns exit=1`, and the
downstream `=== first exit=134` — the collision back in the same shape.

**Rule:** a hierarchy that is the machine's is shared by every mount of it, so "unmount" is not how a test
gives its groups back. A program that makes a group removes it, and the claim for that is the tree's
state, not the call's answer.

### 3.29 An inode's indirect-block word is disk data too, and nothing vetted it — **FOUND BY RUNNING A FUZZER** (2026-11-12)

`fuzz_targets/ext4_image.rs` did not compile for a month (§1.4's lesson in its own shape, and the
reason `fuzz/` had no gate step). Brought back to building and then actually **run**, the target died
at `-runs=400`, 6 times out of 6:

```
thread '<unnamed>' panicked at src/vfs/ext4/mod.rs:739:
ext2 block 1869902697 is past the end of the filesystem (128 blocks)
```

That line is `read_bytes`' own net, `debug_assert!(self.block_is_live(block), …)`, whose comment
claims the invariant "the somewhere that knows what to do has already had its chance". The measured
call chain says otherwise:

```
Ext4Ino::read_at      (src/vfs/ext4/mod.rs:1793)
  bmap_lookup         (src/vfs/ext4/mapping.rs:36)
    block_map_lookup  (src/vfs/ext4/mapping.rs:95)
      ptr_at          (src/vfs/ext4/mapping.rs:14)
        read_bytes    (src/vfs/ext4/mod.rs:739)   <- the net fires here
```

**The mechanism.** `ptr_at(block, i)` had two jobs and only did one. It vetted its **result** —
`(value != 0 && self.block_is_live(value as u64)).then_some(value as u64)` — and `bmap_lookup`
filtered once more on the way out. But its **argument**, the block it reads the pointer *out of*, is
`d.block[12]` / `d.block[13]` taken verbatim from the on-disk inode. That word is a 32-bit number in
an image nobody validated: 1869902697 on a filesystem 128 blocks wide. A map entry is a number the
caller may report as a hole; the block the entry lives *in* is a read the caller never asked for and
cannot express a refusal for. Vetting the value one level down is vetted too late.

**Why nothing in a boot ever saw it.** In a release build `debug_assert!` compiles out, `read_bytes`
fills the caller's buffer with zeros, `le32` answers 0, `ptr_at` answers `None` and `bmap_lookup`
answers "hole" — the same answer a sparse file gives. The kernel survives the input by accident of
the fallback it already had, which is *why* the invariant was written down as true: every reading
taken through it looked right. A dev-profile fuzz run is the first instrument that asks the question
the net asks.

**Fix, in the one place the number is consumed** (`ptr_at`, src/vfs/ext4/mapping.rs):

```rust
if !self.block_is_live(block) {
    return None;
}
```

Release behaviour is unchanged — `None` either way — so no boot reading moves; what changes is that
the invariant `read_bytes` asserts is now true of every caller, which is what makes a
`debug_assertions` build of the kernel a legitimate gate subject.

**The same defect one level over, fixed in the same pass.** `ensure_slot(indirect, i, allocated)`
(src/vfs/ext4/mapping.rs) took the same `d.block[12]`/`d.block[13]` word and asked for a *writable*
slot in it. `put_ptr` to a block the volume lacks is dropped by `update_block`'s own vet — so the
write reported success while changing no pointer, and the caller kept a block number nothing
recorded. It now begins:

```rust
if !self.block_is_live(indirect) {
    return Err(VfsError::Corrupt);
}
```

The **read** path answers `None` (a hole, which is what a caller of a read can act on) and the
**write** path answers `Corrupt` (which is what a caller of a write can act on). Two doors over one
bad number, two honest refusals — the shape AGENTS.md §3 rule 2 asks for, rather than one answer
reused because it was nearer.

**Counterfactuals, both directions, both measured.** With the fix, the saved crashing corpus runs
clean 6/6 (and 3/3 from a cold `CARGO_TARGET_DIR`, with the binary's mtime confirmed newer than the
source it came from). Without it — the file restored byte-identically from `` — 2/2
runs exit 77 with `ext2 block 1869902697 is past`. The pin
`an_indirect_block_past_the_volume_reads_as_a_hole` (src/vfs/ext4/mod.rs, `mod tests`) seeds inode 11
with `i_block[12] = 5000` on a 128-block image and asserts a 1 KiB read at offset 12 KiB answers 1024
zero bytes: **without** the fix it panics with exactly the fuzzer's message, **with** it the whole
host suite is 793 passed / 0 failed.

**Lessons, in the order they cost time.**

1. *Compiling is not coverage.* These targets had been broken for a month and, once repaired, one of
   them found a real invariant violation on its first four hundred runs. The repair was cheap; the
   reason it was needed for a month is that nothing built the workspace (§1.4).
2. *A fallback is not a vet.* `read_bytes`' zero-fill made the kernel correct in release while the
   invariant above it was false. The check that finds this class is the one that asks the invariant,
   not the one that asks the output — and a `debug_assertions` build is that check.
3. *A net that fires tells you the number is unvetted somewhere upstream; it does not tell you where.*
   The backtrace named `read_bytes`; the defect was two frames up in `ptr_at`, and the same word had a
   second consumer (`ensure_slot`) that no crash had reached yet. Fix the **number's** journey, then
   walk every other reader of that word.

### 3.30 `/proc/sys/fs/inotify`: the three ceilings are policy, and a write moves them (item 275, LANDED 2026-11-14)

**The report.** Chromium on the disk image logged `Failed to read
/proc/sys/fs/inotify/max_user_watches` and carried on; the path did not exist. Linux answers three
files there, and programs read them before deciding how many watches they may afford.

**Measured on the host first** (`r.c`, Linux 7.2.14):

| probe | answer |
|---|---|
| `max_user_watches`, `max_user_instances`, `max_queued_events`, mode | `0644` - root writes, anyone else `EACCES` at **open** |
| this host's values | `524288`, `1024`, `16384` (tuned; the kernel defaults are `8192`, `128`, `16384`) |
| write `abc`, `-1`, `2147483648` (as root) | `EINVAL`, value untouched |
| write `0` | accepted - and it means *none at all* |
| `max_user_watches = 3`, then `inotify_add_watch` | first allocations succeed, the next answers `ENOSPC` |
| `max_user_instances = 1`, then `inotify_init1` | the next descriptor answers `EMFILE` |

**What was wrong here.** The three numbers existed only as `const`s in `src/vfs/inotify.rs`
(`MAX_QUEUED_EVENTS = 16384`, `MAX_INSTANCES = 128`, `MAX_WATCHES = 8192` - Linux's defaults), which
the queue's `push`, the instance's `try_new` and the watch's `add` compared against. Correct numbers,
no door: nothing could read them and nothing could raise them.

**What landed.** The three constants became policy: `DEFAULT_MAX_*` (unchanged values) behind
`AtomicUsize` cells with `max_queued_events()`/`set_max_queued_events()` and the same pair for the
other two, and the three enforcement sites read the accessors rather than the constants. `/proc/sys/fs`
grew an `inotify` directory whose three files report the live value and accept a write; the parse is
the same one `/proc/sys/vm/max_map_count` uses, factored out as `sysctl_count` (digits only, at most
`INT_MAX`, trailing newline trimmed), so the `EINVAL` shapes are shared rather than re-derived.

**The accounting behind it**: Linux counts these per **user**; this kernel counts them whole-system
(the watch cap reads the one `REGISTRY`, and the instance cap a `LIVE_INSTANCES` counter), which is
the same figure on a machine with one user. That also means the ceiling is the *system's*: raising it
raises it for every descriptor, and a lane's earlier programs may already hold watches when a later
one lowers it - which is why the pin's claim says "at most two taken, then `ENOSPC`" rather than
"exactly two".

**The pin.** `user/tests/src/bin/fs/t-inotify-limits.rs`, 14 claims: on both machines each file answers a
positive count; on the host an unprivileged write is `EACCES` even for a good number (the open is
refused before any parse); on the machine `abc`/`-1` are `EINVAL` with the value untouched, the watch
ceiling can be lowered to 2 so that exactly two watches are taken and the third is `ENOSPC`, the
queue ceiling moves to 32 and back, and `max_user_instances = 1` makes the next `inotify_init1`
`EMFILE` - each ceiling restored at the end. Host `MPOS_ON_HOST=1`: 6/6 PASS. Guest:
14/14 PASS (`serial.log`).

**Counterfactual** (`oneshot-inolimits-cf.log`): with the accessors answered from the
constants and the setters made no-ops - i.e. stubs - exactly four red: `root can lower the watch
ceiling`, `the lowered ceiling bites: two watches taken, the third is ENOSPC`, `the lowered instance
ceiling bites: the second descriptor is EMFILE`, and `the queue ceiling can be moved and put back`.
The three reads and the two `EINVAL` refusals stayed green, which is what makes the other four the
claims that measure policy rather than reporting.

**The gate.** `build/gate-inolimits2.log`, exit 0: stage 1 `1322 host unit tests, 0 failed`
(56.96 s); x86_64 `pass=315 fail=0` with `mpos-kunit 35 passed, 0 failed`; aarch64 `pass=314 fail=0`
with the same 35/0; lint ratcheted, both workspaces rustfmt's shape, the fuzz workspace's 23 targets
built; `t-inotify-limits` 0 ms on x86_64 and 203 ms on aarch64. The sweep before it
(`build/gate-inolimits.log`) reddened the x86_64 lane on one claim - "the lowered ceiling bites:
two watches taken, the third is ENOSPC" - because the cap is whole-system and that lane's earlier
programs already held watches, so the *first* add was the refused one. The claim now says "at most
two taken, then `ENOSPC`", which holds either way and still separates a ceiling that bites from a
stub (`oneshot-inolimits-cf.log`'s four reds are unchanged).

**What this does not do.** `max_queued_events`' cap is enforced per descriptor, which is Linux's own
shape; nothing else under `/proc/sys/fs/inotify` exists in Linux either. The per-user watch
accounting above stays a named gap.

### 3.31 `/sys/devices/system/cpu`: the four lists crashpad reads (item 277, LANDED 2026-11-14)

Chromium's crash handler gave up on this tree before the guest could show why:

```
[1114/063645.828192:ERROR:third_party/crashpad/crashpad/util/file/file_io_posix.cc:145]
open /sys/devices/system/cpu/online: No such file or directory (2)
```

crashpad opens `online` to size its thread list; without it the handler falls back to guessing, and
the rest of its report is the noise that follows (`no module mappings`, `ptrace: I/O error (5)`
twenty times). The file is not optional in a procfs/sysfs a modern program can live with: libc's
`sysconf(_SC_NPROCESSORS_ONLN)` and every thread-pool sized from it read the same list.

**Measured on a current host first** (7.2.14): all four attributes are `0444`; `online`, `present`
and `possible` hold a Linux CPU list (`0-15` on this 16-way machine, i.e. runs of numbers separated
by commas, ranges written `first-last`, one trailing newline); `offline` is **empty** (`"\n"`), and
it exists even so - a reader that parses it gets an empty list rather than `ENOENT`. The class
directory itself is `0755`, and each CPU has a `cpuN` directory beside the lists.

**What landed**: `/sys/devices/system` and `/sys/devices/system/cpu` in the tree, with the four
attributes as fixed read-only files. The value is this machine's: the scheduler is **uniprocessor by
design** (which is why `/proc/stat` prints `cpu` and `cpu0` for the same figure), so `online`,
`present` and `possible` hold `0` and `offline` is empty - nothing can be offlined when the one CPU
is the one running. The shape is a list, so a reader that parses one is ready for a machine that
ever ran more.

**Pins**: a host unit test walks the built tree (`the_cpu_class_names_the_one_cpu_this_machine_runs`)
and asserts the directory, the four contents and the `0444` word; `user/tests/src/bin/drivers/t-sysfs-cpu.rs`
(14 claims) checks the same **in the guest**, plus that `/proc/stat`'s `cpu0` line agrees with the
list - the two doors are the same fact read twice. `MPOS_ON_HOST=1` runs the shape claims against
the host's own list (a parseable non-empty list, `0444`, every online CPU also present and
possible) and prints a note that the values are the host's.

**Counterfactual**: with the class removed from the tree, the unit test reds and the guest pin
reddens **12** claims (every CPU claim) and ends `FAILED` - then the crashpad line comes back.

**Gate** `build/gate-sysfscpu.log` exit 0: stage 1 **1326** host tests, 0 failed (51.41 s); x86_64 `pass=317 fail=0`; aarch64 `pass=316 fail=0`; `mpos-kunit 35 passed, 0 failed` per arm; lint ratcheted, formatting clean in both workspaces, fuzz 23 targets; `t-sysfs-cpu` green on both arms (0 ms / 272 ms).

**What this does not do.** No `cpuN` directories (no `topology/`, `cpufreq/`, `cpuidle/`, `cache/`,
`uevent` per CPU), no `isolated`/`nohz_full`/`smt` lists, and no hotplug: this kernel cannot online
or offline anything, so the lists are the machine's and never change. A program that walks
`cpu0..cpuN` for per-CPU attributes will find only the lists.

### 3.32 The write contract before any write-back: what a crash may lose, and what it may not

Item 342's measurement is that one `create` costs six block writes and therefore
1.3 ms, and that the fix has to be a dirty-block cache (or a journal) rather than a
wider request (`docs/notes/10-performance.md` §10.7b). A cache defers writes across
syscall boundaries, which is a *crash*-semantics change, so this section records the
contract first - it is the design note the change must be written against, not a
description of code that exists. (The counting instrument later measured **seven**,
the new inode's record written twice; that extra write was folded into one
`write_new_inode` edit on 2026-11-24, so six is again both the walk's prediction and
the measured count - `docs/notes/10-performance.md` §10.7b.)

**What this filesystem does today** is write-through: each of the six blocks reaches
the device inside the syscall that dirtied it (`update_block` -> the block layer ->
the device, one transfer each). The consequence is what the notes already record: a
process killed mid-write leaves whatever *prefix* of those writes landed, and the
tree can then answer `EIO` to an `unlink` whose blocks are half-freed or name a
directory entry whose inode header never arrived (§8.0.20, measured and
non-reproducible across boots - the state, not the calls).

**The order that must survive any deferral.** Linux's ext4 without a journal (ext2's
rule) is: *allocate, then link, then account*; and the free side is the mirror -
*unlink, then free, then account*. Stated as what a crash may leave:

1. **A block or inode marked used but referenced by nothing is a leak, not damage.**
   Free counts and bitmaps can therefore be deferred and **corrected at mount** (a
   bitmap walk with the counts deriving from it, which Linux's `ext4_check_blockref`
   does). Deferring (2)/(3) of the six is safe *provided* mount recomputes them.
2. **A referenced block marked free is damage** - the next allocation hands it out
   twice. So a free (`unlink`'s `free_blocks_of`, `free_inode`) must reach the
   bitmap *before* the reference that names it can go away in the same order
   reversed: the name is removed first, then the blocks are freed. Today's
   `unlink` does exactly that.
3. **A directory entry naming an inode whose header never arrived is damage**; an
   inode written with no entry naming it is a leak. So the entry is written **last**
   on create, first on remove - which the six-write order already follows (4 and 5
   before 6's parent stamp is not needed for this; 5 is the link).

**What is therefore in scope for the cache, and what is not.** In scope: the inode
table, the block bitmap, the inode bitmap, the group descriptor and the superblock -
the blocks whose loss is a *leak* by (1). Not in scope: the directory data block
(the link), which stays write-through until there is a journal, and the data blocks
themselves, which are already ordinary writes. And a named gap remains either way:
without a journal, a crash between a data write and its directory entry loses the
data and leaks its blocks (Linux without a journal loses the same and repairs it at
`fsck`, which this machine has no equivalent of) - so the honest promise is
**"no referenced block is ever marked free, and free counts are correct again after
the next mount"**, not "no space is ever lost".

**What a pin has to say, when the code lands.** Not "it is faster": the host suite
can count the block writes a `create` issues against its RAM device (the same
instrument the measurement used), and the count going from six to one or two is the
claim; on the machine the two tables of §10.7b are the before/after. A crash test is
the harder half and is named rather than promised here: a host test can simulate it
by dropping the cache unflushed and remounting the image, and asserting (a) every
referenced block is still marked used and (b) the free counts equal a bitmap walk.

### 3.33 A dirent naming a deleted inode is `EUCLEAN`, and `stat` was hiding the state (2026-11-24, item 346)

A guest `stat` of a file reported it healthy (`Size: 17`, `Links: 1`) and `rm`
of the same path answered `I/O error`. The image says what the file is: on
disk, inode 9786 has **`Links: 0`** and the `bk` directory still names it
(`debugfs: stat <9786>`; the extent is one block, the size 17, the timestamps
the run's). That is the state a killed writer leaves - the directory entry is
written, the inode's link count has already been dropped, and there is no
journal to put the two back together - and it is reachable by path, so both
doors have to answer honestly.

**Linux measured first**, on a 32 MiB ext4 image with one file's `links_count`
set to 0 under its directory entry (`debugfs -w -R 'sif <13> links_count 0'`):

```
newfstatat(AT_FDCWD, ".../f", ..., AT_SYMLINK_NOFOLLOW) = -1 EUCLEAN (Structure needs cleaning)
unlinkat(AT_FDCWD, ".../f", 0)                          = -1 EUCLEAN (Structure needs cleaning)
```

`ext4_iget` refuses the inode itself - "deleted inode referenced" - so every
path door refuses before describing the file. `EUCLEAN` (117) is deliberately
not `EIO`: a caller reads the first as "the filesystem needs `fsck`" and the
second as a failed transfer.

**Two defects on this side, and they hid each other.**

1. **`stat` folded a tracked zero into the "untracked" convention.**
   `Inode::nlink` answered `0` both for "this filesystem keeps no `i_links_count`"
   and for "the count is zero", and `nlink_of` turned that `0` into the kind's
   convention - one name for a file. So the damage was invisible: `stat` said
   `Links: 1` for an inode the disk says has none. The trait now answers
   `Option<u64>` (`None` = untracked, `Some(0)` = deleted), and `nlink_of`
   reports a tracked count as it stands. That also fixes `fstat` of an
   unlinked-but-open file, which used to report one name where Linux reports
   zero.
2. **The refusal was `EIO`, and only `unlink` made it.** The check existed at
   the bottom of `unlink` (`data.links == 0` → `Corrupt` → `EIO`), so `stat`
   served a description first. `ext4`'s `lookup` now refuses the same state -
   which is where Linux's `ext4_iget` refuses it - with a new
   `VfsError::Unclean` mapped to `EUCLEAN`, and `unlink`'s own pre-check uses
   the same variant. Every door that resolves the name (`stat`, `open`,
   `unlink`, `rename`) hears "Structure needs cleaning"; `getdents` still lists
   the name, as Linux's does.

**Pinned twice.** `vfs::ext4::tests::a_dirent_naming_a_deleted_inode_is_refused_as_unclean`
creates a file, writes its link count to 0 under the entry, and asserts
`lookup` and `unlink` are `Unclean` while the handle's `nlink()` is `Some(0)`;
`abi`'s stat test asserts `nlink_of(meta, Some(0)) == 0` so the deleted state
cannot be folded away again. The tests that reported a count through
`nlink()` were moved to `Some`, and the ones that mean "untracked" (a pidfd,
procfs's `/proc` root) to `None`.

**What this does not fix.** The file cannot be removed - on Linux either; the
tree is inconsistent and the remedy is `fsck`, or not creating the state in
the first place. The latter is item 342's write ordering and journal: this
section makes the state *reportable*, and the earlier §8.0.20 entry that called
`EIO` "the honest answer" is corrected by the measurement above.

### 3.34 Two writers of one block could land in the wrong order, and a dirent came back (2026-11-25, item 347)

A guest's `rm -rf .rustup/` answered `Data consistency error` for four entries,
and the image says why: each is a dirent whose inode has `Links: 0`, and one is
not even the kind it was - `toolchains/stable-x86_64-unknown-linux-musl` is
named by a directory-inode's entry but on disk is a **5324-byte regular file**,
while `tmp/*_dir/bk` are 4096-byte directories with `Links: 0`. A valid inode
(mode, size, times, extent all present) whose count is zero is the state
`unlink` writes for a **file**; a directory's count is never written to zero by
any door here. The only way a name can stand over such an inode is **inode
number reuse**: the name's inode was freed, its number handed to a later file,
and the name was never removed.

**The race, and why write-through did not close it.** `update_block` edited the
cache page under a borrow, copied it out, released the cache, and wrote the copy
to the device. Two tasks updating the **same block** (the same directory block
under a parallel `rustup`) each copied the page with their own edit; the device
transfers finish in **scheduling order**, not edit order, so the **older** copy
can land last and put back a dirent the newer writer removed. The inode behind
that resurrected name had by then been unlinked, its number reused by the next
create, and - if that one was also unlinked - read back as `Links: 0`. A `fill`
racing a write has the mirror-image effect: it loads the old disk bytes into the
cache over the fresh edit. The comment that used to sit in `update_block` called
the window one "two writers of the same block were racing across anyway"; for a
directory block it is not benign, it is a resurrected name.

**The fix.** The cache already had a claim word for a transfer in flight
(`loading`, the buffer lock a second asker of a block parks on). A write now
takes that same claim for the whole read-modify-write: `begin_write(at, me)`
marks the slot before the edit, the edit and copy-out run under it, the device
call runs with the slot still claimed, and `end_write(at)` clears it and wakes
the slot's waiters. Consequences, all of them the point:

- a **second writer** of the block cannot edit or copy until the first's bytes
  are on the device, so copies reach it in edit order;
- a **reader** that would fill the block parks in `ensure_block`'s existing
  `loading` check instead of loading the old bytes over the edit;
- eviction cannot drop a claimed slot (`victim` skips it), so the edit's page
  stays the one the device write describes.

Claims are tracked as a list of `(slot, owner)`, not one pair: two tasks may be
writing two **different** blocks at once, and the give-back a dead owner needs
(`forget_abandoned`) is per claim. The claim is released on every path,
including the one where the caller's edit declines to modify the block.

**Pinned** by `vfs::ext4::cache::tests::a_write_claim_locks_the_block_until_it_ends`:
a claimed block is not a hit, a second `begin_write` is refused, and the slot's
waiter is handed back by the end. The ext4 suite (131 tests) is green with the
claim in the write path.

**What this does not do, named.** It does not repair a tree that already has
such names - those are damage and `e2fsck` is the remedy (it removed the four
entries on this image). What it removes is the *source*: a parallel workload can
no longer resurrect a name it removed.

### 3.35 A large directory could not be renamed, because the reach check walked the tree (2026-11-25, item 348)

`rustup` failed installing a component with

```
could not rename 'component' file from '…/rust-docs/share/doc/rust/html' to
'…/share/doc/rust/html': Invalid argument (os error 22)
```

The rename itself was fine - both names were on one ext4, the destination did
not exist, the source was a directory. What answered `EINVAL` was the reach
check in `renameat2` that refuses moving a directory into its own subtree:
`subtree_contains(ancestor, node)` walked the **source tree downward** (a BFS of
every directory below it) and, at `VISITS_MAX = 512`, gave up by answering
**true** - "too deep to answer, refuse the move". Rust's documentation tree has
more than a thousand directories, so a legal rename was refused by a bound that
had nothing to do with the question.

Linux asks the opposite direction: `is_subdir`/`d_ancestor` walk **up** from the
destination's parent through `..`, comparing dentries, so the cost is the depth
of the destination and the source's size never enters. The check here does the
same: from `node`, `lookup("..")` until the ancestor is reached (true) or a
directory answers itself as its own parent (the root, false). `..` is the name
edge every filesystem here keeps, and the inode cache returns one handle per
incarnation, so `Arc::ptr_eq` is the dentry comparison. A chain deeper than 4096
still refuses, which no path this kernel can serve reaches.

**Pinned** by `t-rename-big`: it builds a directory with **513** subdirectories
(one past the old visit bound, so a downward walk visits the root plus 512
children and crosses it) and renames it beside itself. Before, that was
`EINVAL`; now both names answer as one tree. The test runs on both machines in
the default sweep.

**One format has no `..` to follow.** `RamFs`'s directories are their entries
and nothing else - no `.`/`..` names are stored - so the upward walk has no edge
to take, and `/tmp` in the guest is exactly that filesystem. The check therefore
falls back to the downward walk only when `lookup("..")` answers nothing; the
fallback keeps a bound, but at **65536** directories rather than 512, so neither
the 513-directory pin nor an ordinary install meets it. Two host tests pin the
two routes: `vfs::ext4::tests::the_reach_check_follows_the_destinations_parent_chain`
(up through `..`) and
`vfs::ramfs::tests::the_reach_check_works_without_dotdot_entries` (down through
the entries).

### 3.36 A directory read that deletes as it goes lost every name it skipped, and that is why `rustup` could not unpack — **FIXED** (2026-11-25, item 349)

`rustup` on the guest ended a toolchain install with

```
error: failed to extract package: IO receiver for '/root/.rustup/tmp/…/
  rust-std-x86_64-unknown-linux-musl/lib/rustlib/x86_64-unknown-linux-musl/
  lib/libcore-365456375c1afd0f.rmeta' disconnected MiB … doc/rust/html'
```

and the same partial tree could not be removed: `rustup toolchain uninstall
stable-x86_64-unknown-linux-musl` answered `could not remove 'install'
directory: '/root/.rustup/toolchains/stable-x86_64-unknown-linux-musl':
Directory not empty (os error 39)`, and a manual `rm -rf` over the tree printed
**57** `rm: can't remove '…': Directory not empty` lines and no other error.
A single `rm -v index.html` inside one of those directories worked, so `unlink`
was not the problem: `rmdir` judged the directory empty, and rm had never been
told the names that were still there.

**Measured in the guest** (`build/g3-console.log`, the same 4 GiB image, the
same `rm -rf`):

| directory | result |
|---|---|
| 10 empty files | `RC=0`, the directory is gone |
| **3000** empty files | `rm: can't remove '/root/t2': Directory not empty`, `RC=1`, leftovers `f100`, `f1000`, `f1001`, … |

The boundary is not the directory's size but the number of `getdents` calls it
takes: one call's worth of names fits in any caller's buffer, and the defect
only bites when the caller comes back for a second batch.

**The mechanism.** `handle_getdents64` (`src/syscall/linux/fs/file.rs`) read the
whole listing again on every call and used `file.pos()` as an **ordinal index**
into it:

```rust
let entries = file.inode().read_dir()?;
let start = file.pos() as usize;
for (idx, (name, kind)) in entries.iter().enumerate().skip(start) { … file.set_pos((idx + 1) as u64) }
```

`rm -rf` reads one record, unlinks it, then reads on from the position it was
handed. Unlinking the record the caller just consumed moves every later entry
one ordinal earlier, so resuming at the old ordinal **skips the entry that moved
into the freed slot**. The ENOTEMPTY was honest: those names were never
reported. `handle_getdents` (the legacy door) had the identical shape.

Linux's position is a **cookie that addresses the directory data**, not a count
of what preceded it: ext4's `d_off` is the byte offset of the next dirent, so
deleting elsewhere leaves it pointing at a real entry. That is exactly why
`rm -rf` works there.

**The fix.** The `Inode` trait gains

```rust
fn read_dir_positioned(&self) -> VfsResult<Vec<(u64, String, NodeKind)>>
```

whose default keeps the ordinal (documented as correct only for a filesystem
that never renumbers while it is read), and the two doors that need the
property override it:

* **ext4** answers the record's byte offset in the directory's logical block
  stream (`dir_entries_positioned`, walking each block with `dir_walk_at`), the
  same number Linux's ext4 writes;
* **RamFs** (`/`, `/tmp`) answers the child's **inode number** and lists the
  directory sorted by it. A name is that map's order key, but a name is not a
  number; the inode number comes from one monotonic counter, so a deletion
  leaves every survivor's cookie where it was and a later creation sorts after
  the cursor instead of in front of it.

Both getdents handlers now take the positioned listing, skip records whose
cookie is below the descriptor's position, write the **next** record's cookie as
`d_off` (`0x7fff_ffff` for the last, Linux's own end marker) and store that
same number back in the descriptor.

**Pinned** three ways:

* `vfs::ext4::tests::read_dir_positioned_cookies_are_record_offsets_that_survive_a_deletion`
  — the first two cookies are 0 and 12, the rest ascend, and every survivor's
  cookie is unchanged after the first name is unlinked;
* `t-readdir-delete` (default sweep, both machines) — fills a directory with
  **300** names, walks it with a **512-byte** raw `getdents64` buffer and
  unlinks each name as it is reported, then requires the directory to be
  removable; then does the same to a 1200-name directory through
  `std::fs::remove_dir_all`, the caller rustup uses. On the old kernel the
  walk reports fewer names and the `rmdir` answers ENOTEMPTY;
* the guest measurement itself, re-run on the patched kernel: the 3000-file
  `rm -rf` answers `RC=0` and the directory is gone.

**The remaining gap is named.** `devfs`, `devpts`, `procfs`, `cgroupfs`,
`sysfs` and the 9p client keep the trait's ordinal default: the first five are
read-mostly namespaces where a reader cannot unlink what it lists, so the
ordinal is honest for them today. **9p is not** — a share is a filesystem a
user's program can delete from, so a delete-during-read there still skips
entries; making the 9p client report the server's own `d_off` is the work that
closes it, and it is not done in this commit.

**Gate, 2026-11-25**: stage 1 1380 / 0; x86_64 `pass=358 fail=0`, `mpos-kunit
47 passed, 0 failed`; aarch64 `pass=352 fail=0`, `mpos-kunit 46 passed, 0
failed`; exit 0. Clippy within the ratchet (162/168/393/271/3/1), fmt clean.
The aarch64 arm needed `TMPDIR` pointed somewhere writable in this sandbox:
QEMU's `snapshot=on` overlay defaults to `/var/tmp`, which is read-only here,
and the lane QEMU then exits before booting without a serial line at all.

## §3.38 A write-back block cache measured 2.6-5x, then was reverted on a power-loss probe (item 351)

**What was built.** `src/vfs/ext4/cache.rs` held edited blocks in the cache
until a watermark (`DIRTY_WATERMARK = 256`, one MiB), with `take_dirty` /
`end_flush` handing the bytes to the device outside every borrow, `victim` and
`begin_run` skipping a dirty way instead of reusing it, and `Inode::sync` +
`sync(2)`/`syncfs(2)` flushing (the write-through kernel's `SYNC` arm was a
literal `0`). The point was measured first: a create cost seven device writes
and 28.1 KiB (`query-blockstats`, 1000 empty files: `wr_operations +7022`,
`wr_bytes +28764112`), a 4 KiB block write about six writes and 24.6 KiB, at
approximately 0.39 ms per device write under TCG.

**What it bought, on the x86_64 guest (whole seconds).**

| operation | write-through | write-back |
|---|---|---|
| create 1000 / 2000 / 4000 empty files | 1 / 4 / 11 | 1 / 1 / 5 |
| `rm -rf` 1000 / 2000 / 4000 | 2 / 3 / 6 | 0 / 1 / 2 |
| `dd` 20 MB (+ `sync`) | 5 | 1-2 |
| untar 2000 files | 9 | 5 |
| `rm -rf` that tree | 3 | 0-1 |

**Why it was reverted** (`66cb1a1` landed, `5189d75` reverted it): after the
benchmark above, quitting QEMU without a final `sync` left the next boot unable
to log in, and `/etc/shadow` read as NUL bytes. The inode was **intact**
(`stat <379>` byte-identical to the pristine image, extent `(0):311982`), and
`testb 311982` said the block was still marked in use, but the block's bytes
were zeros. `e2fsck -fn` then named a duplicate claim: inode 379 and inode
13099 - the bench's own 20 MB file - both claim block 311982. The group 9
bitmap tells the rest: 8132 bits cleared, 18 set, while the group descriptor
only counted 6820 frees (a drift of 1312), against a pristine group that had 18
free blocks. So the allocator was handed a bitmap in which a used block read as
free - a page of the bitmap that no longer agreed with the device - and
`alloc_block`'s "a freshly allocated block reads as zeros" then wrote zeros over
another file's record.

**Hypothesis, not yet proven.** The dirty-skip has a hole: a fill or a run that
was decided before a slot became dirty can still land its bytes on top of an
edit (the descriptor's rolled-back count is the same shape), and the bitmap page
then serves a stale bit. The asymmetry is measurable: a `fill` over a dirty slot
would restore `loading` bytes, and `victim`'s skip only guards the choice, not
the scatter.

**Control measurements (the same night).** Two boots were run from a rebuilt
*pristine* p2 (`build/clean.img` = the image's own root partition, shadow's
inode 379 at block 311982, the same 392 MiB free), through the same
`bench2.sh`, each ending in a hard `quit` with no final `sync`.
The **write-through** kernel (the reverted tree rebuilt, with the §3.36 getdents
fix) came through with `/etc/shadow` intact, inode 379 byte-identical to the
pristine image (ctime 16:51, extent `(0):311982`), `debugfs -R "testb 311982"`
answering *marked in use*, and no duplicate-claim line in `e2fsck -fn` (only the
install-time damage the image already carried: the `9739`/`9740` directory
entries, the bitmap diffs and group 1's free count). The **guarded write-back**
kernel (the guarded write-back, now merged) survived *two* consecutive benchmark runs
in one boot: shadow intact, the same inode, the block still in use, and zero
duplicate-claim lines.

**The guard, and what it does not yet prove.** `begin_run` now skips a block
whose resident copy is under a **flush** claim (`loading && dirty`), for the same
reason it already skipped a ready dirty one: the claimed bytes are the cache's
authoritative copy, and a second way for the block would put the old device image
beside them, where a later edit can land on the stale copy and be flushed back
over the newer block. The pin is
`vfs::ext4::cache::tests::a_run_does_not_place_a_block_a_flush_has_claimed`
(without the guard the run takes a victim way for the flushing block and the
test's `places()[1] == NO_WAY` fails). What has *not* been done is the corridor
that produced the original damage - a durability probe, a poweroff, a reboot and
then a benchmark in the same image - so the guard is evidence-backed but the
corruption is not yet shown fixed, and the write-back cache stays off `main`
until it is.
=======
**Re-landed 2026-11-26.** `begin_run` now answers `NO_WAY` for a block whose
resident copy is under a **flush** claim (`loading && dirty`), the same case as a
ready dirty one: the claimed bytes are the cache's authoritative copy, and a
second way for the block would put the old device image beside them, where a
later edit lands and is flushed back over the newer block - the descriptor's
rolled-back count is that shape. Pin:
`vfs::ext4::cache::tests::a_run_does_not_place_a_block_a_flush_has_claimed`
(without the guard the run takes a victim way for the flushing block and the
test's `places()[1] == NO_WAY` fails). The corridor that produced the original
damage - the durability probe with `sync`, a hard `quit`, a reboot,
`bench2.sh` and `race.sh` (a writer loop, a reader loop
over the same file and a `tar cf | tar xf` pipeline), then a hard `quit` - now
comes through with `/etc/shadow` valid, inode 379 byte-identical to the pristine
image (ctime 16:51, `(0):311982`), block 311982 *marked in use* and its first
bytes the real records. The gate on the branch: stage 1 1382 tests, 0 failed;
x86_64 `pass=358 fail=0` and `mpos-kunit 47`; aarch64 `pass=352 fail=0` and
`mpos-kunit 46`. The write-through control and the guarded re-land both survived
the same benchmark and poweroff, so the guard is the difference the evidence
supports. The concurrent pressure was ended by the hard poweroff it was meant to
survive (a writer loop, a reader loop over the same file and a `tar cf | tar xf`
pipeline, for the better part of an hour), and `e2fsck -fn` on that clean p2
reports **no duplicate claim** - the same instrument that named block 311982 when
the first landing corrupted. The shipped image cannot add to that evidence: its
own p2 already carries thousands of pre-existing duplicate claims (3919 in one
extract, 3316 in another, the count moving with where `e2fsck` aborts) from the
user's interrupted `rustup` install, so its fsck counts say nothing about any
later run; what it can say - `/etc/shadow` still reading its records and its data
block still allocated - it said after the pressure.

**Re-landed 2026-11-26.** `begin_run` now answers `NO_WAY` for a block whose
resident copy is under a **flush** claim (`loading && dirty`), the same case as a
ready dirty one: the claimed bytes are the cache's authoritative copy, and a
second way for the block would put the old device image beside them, where a
later edit lands and is flushed back over the newer block - the descriptor's
rolled-back count is that shape. Pin:
`vfs::ext4::cache::tests::a_run_does_not_place_a_block_a_flush_has_claimed`
(without the guard the run takes a victim way for the flushing block and the
test's `places()[1] == NO_WAY` fails). The corridor that produced the original
damage - the durability probe with `sync`, a hard `quit`, a reboot,
`bench2.sh` and `race.sh` (a writer loop, a reader loop
over the same file and a `tar cf | tar xf` pipeline), then a hard `quit` - now
comes through with `/etc/shadow` valid, inode 379 byte-identical to the pristine
image (ctime 16:51, `(0):311982`), block 311982 *marked in use* and its first
bytes the real records. The gate on the branch: stage 1 1382 tests, 0 failed;
x86_64 `pass=358 fail=0` and `mpos-kunit 47`; aarch64 `pass=352 fail=0` and
`mpos-kunit 46`. The write-through control and the guarded re-land both survived
the same benchmark and poweroff, so the guard is the difference the evidence
supports. The concurrent pressure was ended by the hard poweroff it was meant to
survive (a writer loop, a reader loop over the same file and a `tar cf | tar xf`
pipeline, for the better part of an hour), and `e2fsck -fn` on that clean p2
reports **no duplicate claim** - the same instrument that named block 311982 when
the first landing corrupted. The shipped image cannot add to that evidence: its
own p2 already carries thousands of pre-existing duplicate claims (3919 in one
extract, 3316 in another, the count moving with where `e2fsck` aborts) from the
user's interrupted `rustup` install, so its fsck counts say nothing about any
later run; what it can say - `/etc/shadow` still reading its records and its data
block still allocated - it said after the pressure.

## §3.39 A flush asked for by a miss took whatever the scan reached, not what blocked it (item 352)

The write-back cache made the write benchmark 2.6-5x faster, but the *concurrent*
workload it exists for - a writer rewriting a tree while a reader walks it back,
which is `rustup`'s unpack-then-read shape - stayed slow: `race2.sh`
(60 rounds of a 64-block rewrite, two reads of it, and a `tar cf | tar xf` of 40
files) did not finish within a ten-minute window on either build, while the
write-only benchmark takes 18-20 s.

The code path says why. `begin_run` refuses a span when any of its cache sets
holds a dirty way (and, since the §3.38 guard, a dirty way out with a flush
claim); `ensure_run` answered that refusal with `self.flush_dirty(64)`, and
`flush_dirty` asks `Cache::take_dirty`, which is *"the first `limit` dirty slots
in slot order"* - not the slots whose sets blocked the run. One miss in one set
could therefore claim and write up to sixty-four unrelated blocks, and the retry
could do it again. Flushing is not free: each block is one `write_at`, the same
0.39 ms the §3.37 measurement recorded per device write, so a read of a block
that shared a set with dirt could push megabytes of write-back to the device.

The fix asks the question the door asked:

* `Cache::take_dirty_blocking(first, width, me)` claims only the dirty slots
  whose blocks share a cache set with `first..first+width` - exactly the set of
  blocks `begin_fill`/`begin_run` refused for, and bounded by `RUN_BLOCKS * ways`.
* `Core::flush_blocking(first, width)` writes those claims out with the same
  shape `flush_dirty` uses (copy out under the lock, one `write_at` outside it,
  `end_flush` under a fresh borrow).
* Both `Step::NeedsFlush` arms (single-block fill and run) call it. A zero answer
  means the blocking dirty block is already out with another flush claim, so the
  caller parks on that claim (`SET_WAIT`, `set_in_flight`) rather than flushing
  around it - the same rule §3.38 put in the run door.

The pin is `vfs::ext4::cache::tests::a_blocking_flush_takes_only_the_sets_it_was_asked_about`:
five dirty blocks at 20, 21, 100, 1000 and 2000, a flush for the span 20..22
claims exactly `{20, 21}`, and the other three are still dirty afterwards. The
counterfactual is the shape of the old call: `take_dirty(64, …)` returns the
slots its scan reaches first, i.e. up to all five, which is the amplification
the test names.

**What this entry does not claim**: a measured guest speedup. The race remained
a poor timing instrument - it did not finish a 60-round run inside the window on
either build, RIP sampling through QMP showed the guest executing rather than
parked (samples landed in `deliver_signal`, `handle_rt_suspend` and the syscall
path), and the host was carrying other load, so a wall-clock comparison would
have been a load reading. The mechanism and the pin are the evidence here; the
isolating workload (write a dirty span, then read one uncached block whose set
collides with it) is the measurement still owed.

Gate after the fix (`build/gate-flushspan.out`, `TMPDIR=$PWD/build/tmp`): exit 0,
stage 1 **1383 tests 0 failed**, x86_64 `pass=358 fail=0` with `mpos-kunit 47`,
aarch64 `pass=352 fail=0` with `mpos-kunit 46`; total 139.16 s against the
previous green run's 96.80 s, which was taken with nothing else running - a load
reading, not a verdict.

## §3.40 A claim's give-back released the claim and left its waiters asleep (item 353)

**What was reported.** `rustup default stable` inside the guest, installing a
toolchain with rustup's own concurrency, freezes the whole machine with a
probability - the same command comes through on some boots and leaves a console
that answers nothing on others. Nothing here reproduced that freeze; what
follows is what the ext4 cache's claim path said when the report was read against
it, and the two defects that reading found. Both are on paths a rustup install
exercises hard: it forks and reaps children (its own tokio workers `SIGKILL` a
stuck `rustc` proxy - measured, `docs/notes/08-security-hardening.md` §8.0), it
rewrites and re-reads one tree from several threads, and the guest's own
`exit_group` teardown does filesystem work.

**Defect 1: a give-back handed the claim back to nobody.** `Cache::forget_abandoned`
is the door that answers "this claim's holder is gone" (`docs/notes/` §7 R.9
built it after a dead task's fill queued a dozen udev workers behind it). It
cleared the scratch flags, the owners and the ways the claims marked `loading`,
answered `true`, and returned nothing else - while every other end of a claim
(`end_fill`, `end_run`, `end_write`, `end_flush`) *drains* `claim_waiters` and the
claimed slots' own waiter lists and hands them to the caller, which wakes them
outside every lock. The seven call sites - `begin_fill` and `begin_write` in the
cache, and the five filesystem doors in `mod.rs` - discarded even the `bool`.

That is a permanent hang by construction rather than a slow recovery: a task
parked on one of those waits is in `block_until_uninterruptible_armed`, whose
sleep deadline is `u64::MAX`, and the condition it sleeps on became **true** the
moment the claim went back - so nothing will ever look at it again. The two lists
are also the ones the heartbeat counts (`claim registrations` vs `handed-back`),
which is why R.9's instrument would have shown the imbalance without naming it.

**Defect 2: the owner was a slot number, and a slot is a number the table
reuses.** `holder_alive` asked `sched::task_alive(TaskId)` - the *slot*. The
table hands a freed slot to the next tenant (`Table::alloc_slot`), so:

* the holder died and its slot was reused: the record reads **alive**, the claim
  is never given back, and every later reader of that block or set parks for ever
  (the shape R.9 read as `fill-owner=slot 6 ... (no slot 6 in the live table)`
  from the other side);
* the holder died and the slot is still empty: the claim is given back to
  whoever is there next - the safe direction, and the one that was happening.

`AGENTS.md` §5 states the rule for pids and pidfds (`docs/notes/` §6.90) and the
tree already has the worked answer: `TimerClock`'s `Thread` arm carries
`(thread, generation)` because "a slot is recycled: the creator's number would
name a stranger after its death".

**What landed.** One record type for claim ownership - `cache::ClaimOwner
{ slot, generation }`, taken from `sched::current`/`current_generation` at every
claim door and compared through a new `sched::slot_tenant(id) -> Option<(u64,
bool)>` (the slot's current generation and whether its tenant still runs) - and
one list for a give-back's waiters: `Cache::released`, filled by `reclaim` and
drained by `take_released` at the five doors, which wake them after the borrow.
The four claim ends prepend `released` as well, so a give-back's wake cannot be
left waiting behind a claim nobody ends. `reclaim` takes the liveness question as
a parameter, because the host build's `holder_alive` answers "alive" for
everything and the rule would otherwise be unpinnable off the machine.

Two adjacent shapes came out of the same reading and are fixed with it:

* `flush_all` looped `while dirty_len() > 0 { flush_dirty(DIRTY_WATERMARK) }` -
  an unbounded hot loop when every dirty slot is under somebody else's claim
  (which, with defect 2, was permanent). A pass that claims nothing now ends the
  walk: a dirty slot that cannot be claimed is one another task's flush has, and
  spinning on a one-core guest is a machine that has stopped.
* the heartbeat's own mirrors (`fill-busy`, `fill-owner`, `run-busy`,
  `run-owner`) were written only by the take/end paths, so after a give-back the
  instrument went on printing a claim nobody held - the reading R.9's whole
  investigation stood on. `mirror_from(&cache)` rewrites all four from the cache
  whenever a give-back fires.

**Pins, and their counterfactuals - measured, not argued.**

* `vfs::ext4::cache::tests::a_claim_given_back_hands_its_waiters_back` - a fill
  claim and a write claim whose holder is gone, each with a waiter on the slot
  and one on the scratch. With the give-back's two `append`s removed (the shape
  that was there), it answers `left: [TaskId(10)]` against
  `[TaskId(9), TaskId(10)]`: the slot's waiter was never handed back.
* `vfs::ext4::cache::tests::a_claim_belongs_to_the_tenant_that_took_it_not_to_its_slot`
  - with `still_holds` reduced to its `alive` half (the slot-only answer), the
  reuse claim fails: `a reuse of the slot was read as the claim's owner`.

**What is *not* proven, and the measurement that would close it.** That this is
*the* freeze the report describes. The next reading is one boot of a
`--features heartbeat` kernel (`Cargo.toml`'s switch; the loader re-embedded over
it, `AGENTS.md` §5's trap) running the same `rustup default stable` under the
same network: a stall then names its own shape - `registrations` vs `handed-back`
apart, a slot parked at site 7/8/9 with its condition already true, or
`fill-busy=true` beside an `exited` holder - and any of those three is this
family of defect. The end-to-end pin the reclaim still owes (R.9 owes it too) is
a boot self-test: a task that dies holding a fill claim must leave the cache
usable to the next asker. The hard half of that pin is making the death
*deterministic*: a transfer parks in the one wait a fatal signal cannot end, so a
task cannot be killed mid-transfer from the outside at all, and the tree's answer
in the block layer is a **test-only door**
(`drivers::virtio::selftest_submit_and_abandon`, driven by the boot's drain
suite) rather than a real death. An ext4 twin of that door - abandon a fill claim
whose recorded owner the table no longer has - is the pin to write next.

**Gate** (`build/gate-claimwake2.out`, `TMPDIR=$PWD/build/tmp`, exit **0**):
stage 1 **1385 tests, 0 failed**; x86_64 `pass=358 fail=0` with
`mpos-kunit 47 passed, 0 failed` and exit 33; aarch64 `pass=352 fail=0` with
`mpos-kunit 46 passed, 0 failed`, ending on `=== END`. `cargo xtask clippy` is
within the ratchet (no lint appeared, no count grew) and `cargo xtask depgraph`
reports no new edge: `vfs/ext4` already depended on `sched`.

## §3.41 A refused run flushed one span and waited on another, and the machine stopped (item 354)

**What was reported.** `rustup default stable` inside the guest freezes the whole
machine, sometimes. This time it was reproduced, diagnosed and fixed - the first
time one of this workload's stalls has been read end to end, and the reading is
worth the length: the freeze is not a queue of parked tasks, it is a **spin with
interrupts off**, and the loop that spins asks two questions about two different
spans.

**First the image could not boot at all** (`docs/notes/` §3.40's repairs were
already in the tree, the image was the user's own): the initramfs's `fsck` on `/`
answered `File /var/lib/seedrng/seed.credit has 1 multiply-claimed block(s),
shared with /root/.rustup/tmp/…/cargo/bin/cargo` → `UNEXPECTED INCONSISTENCY;
RUN fsck MANUALLY` → `rc: Aborting!` and the runlevel never finished. A copy of
the image was kept (`build/tmp/image-before-fsck.img`) and `e2fsck -fy` on the
root partition repaired **21** things (`fsck-before.out`): the one
duplicate claim was cloned, one `i_blocks` count, ~17 narrower extent trees and
the group/inode counters. That is the §3.38 family showing on a live image, and
it is why the first probes ran against a machine that never reached its
runlevel.

**The reproduction.** QEMU q35/KVM, the image as `-drive
…,snapshot=on` (the guest's writes go to an overlay, so every boot starts from
the same tree), `-serial file:build/probe/serial.log`, and one script injected at
`/etc/local.d/zz-rustup-probe.start` - the same shape this tree has used for
desktop probes since §7.9b:

    export RUSTUP_DIST_SERVER=https://rsproxy.cn RUSTUP_UPDATE_ROOT=https://rsproxy.cn/rustup
    exec >/dev/console 2>&1        # openrc keeps a service's stdout off the wire
    rm -rf /root/.rustup
    rustup default stable

The kernel is the `--features heartbeat` build (`Cargo.toml`'s switch), whose
table prints every five seconds. The script is the probe's own mouth: the first
attempt ran without the `exec` line and its `MPOS-PROBE` markers never reached
the wire, which left the heartbeat as the only voice.

**The freeze, twice, in the same shape** (`serial-stall1.log`,
`serial-stall2.log`/`-stall3.log`): within one to three minutes of `rustup
default stable` the log **stops dead** while QEMU stays at 99.7 % of a core. The
last table before the silence reads

    mpos: heartbeat age=0ms fill-owner=slot 27/pid 835 alive=true exited=false
      fill-busy=true run-busy=false blk-busy=true blk-waiter=slot 27
      blk submits=65777 retires=65776 -- live slots:
    mpos:   claim registrations=17749 handed-back=17748
    mpos:   wakes calls=118474 hits=112479 misses=5995 claim-hits=17753 claim-misses=1
      fill=33421/33420(out=1 age=2ms slot=27 syscall=82) run=1360/1360(out=0)
    mpos:   slot 27 pid 835 name=tokio-rt-worker park 4 syscall 82 parks=29433
    mpos:   slot 30 pid 838 name=tokio-rt-worker park 8 (ext4_scratch_wait)
      syscall 82 parks=34499  <-- running

`syscall 82` is `rename` on x86_64, slot 27 holds the fill scratch and the block
mailbox, slot 30 waits for that scratch - and **no heartbeat follows**. That last
line is the decisive one: the heartbeat is fired from the tick, so silence means
the CPU stopped taking interrupts while it kept executing. A parked-task queue
would have gone on printing the table for ever; a device transfer that is never
retired (R.9's shape, and the `submits`/`retires` pair above is one apart) parks
its waiter but leaves the machine's own clock running. This is neither: it is a
ring-0 loop with interrupts masked for most of every turn.

**The loop, named.** Under KVM the vCPU can be sampled without touching the
guest: QMP's `info registers` a few times, then, once a match was suspected,
`gdb` over `-s` to read the stack. Six samples all landed inside
`0xffffffff801c71f1` - `0xffffffff8000_0000` is `KERNEL_VIRT_BASE`, so offset
`0x1c71f1` - and walking the stack words named the chain:

    Ext4Ino::read_at (mod.rs:2490)
      → read_run (mod.rs:1013) → ensure_run (mod.rs:921)
        → flush_blocking (mod.rs:1210) → take_dirty_blocking (cache.rs:891)

with `Cache::forget_abandoned → holder_alive → sched::slot_tenant → with_table` on
the same stack. **The symbolization has to be done against the kernel that ran**:
this tree builds `strip = true` and links the kernel as a PIE at vaddr 0, so a
release binary carries no names at all, and the first attempt - addr2line against
a *differently laid out* build - confidently named `handle_move_mount` for a
`rename`. What worked was booting `CARGO_PROFILE_RELEASE_STRIP=false
CARGO_PROFILE_RELEASE_DEBUG=2 … --features heartbeat` through the loader
(rebuilding the loader after `rm -rf target/x86_64-unknown-uefi/release/build/mpos-boot`,
`AGENTS.md` §5's trap), so the addresses and the .debug_info come from one
compilation.

**The mechanism, and it is two questions about two spans.**

* `ensure_run` is refused by `begin_run` and asks `span_blocked_by_dirty(block,
  cache::RUN_BLOCKS)` - **sixteen** blocks wide - to choose the `NeedsFlush` arm.
* The flush it then runs is `flush_blocking(block, width)` with the **run's own**
  width, and `take_dirty_blocking` claims only the dirty slots whose blocks are
  in *that* span's cache sets.
* So a dirty way inside the sixteen and outside the width takes the flush arm for
  a block the flush will never touch: `flush_blocking` answers **0**.
* The arm's fallback then parks on `!set_in_flight(block)` - the **head block's
  own set** - and that set is idle (the dirty way is eight sets further on, the
  claim that refused the run is two), so `block_until_uninterruptible_armed`
  returns at its first check, the loop re-derives, and the same two answers come
  back. Every turn takes and drops a critical section, so the tick is starved:
  the machine stops printing and burns a core, which is exactly what the log and
  the CPU reading show.

**The fix.** One door answers the refusal - `Cache::run_refusal(first, width) ->
RunRefusal::{Flush, Wait}` - and it is asked with the run's own width;
`span_blocked_by_dirty` is called with that width; and both the flush arm's and
the `WaitSet` arm's park sleep on the new `Cache::span_in_flight(block, width)` -
any way of *any* set of the span - instead of the head block's set alone. The
door exists so the call site cannot ask one question wide and act on another: the
width is the door's argument, and the pin is a test of the door.

**Pins, with the counterfactuals measured.**

* `vfs::ext4::cache::tests::a_run_waits_on_the_span_it_was_refused_for` - a dirty
  way at 108 and an in-flight fill at 101, with the run at 100 four blocks wide:
  `run_refusal(100, 4)` must be `Wait`, while the sixteen-block window does see
  the dirty way and the head block's own set carries no claim. Counterfactual
  measured: widening `run_refusal`'s window back to `RUN_BLOCKS` reddens it
  ("the run's own span took the flush arm for a block outside it").
* The machine-level counterfactual is the freeze itself: the same image, the same
  probe script and the same mirror, on the fixed kernel, ran **25 minutes** with
  the heartbeat table never missing a beat and every counter balanced -
  `blk submits=962838 retires=962838`, `claim registrations=41243
  handed-back=41243`, `fill=470741/470741(out=0)`, `run=8411/8411(out=0)`
  (`serial-fixed-25min.log`) - where the two pre-fix boots stopped at
  65 777 and ≈41 000 transfers.

**What the fixed run then showed is a different stall, and it is not the freeze.**
rustup printed `info: downloading 6 components` and its tokio threads sat in
`epoll`/`futex` (`park 2`, syscalls 281/202) while the block counters stopped
moving - no progress for twenty minutes, with the machine itself alive (299
heartbeats, the console answering, nothing parked in the cache). The mirror is
not the cause: fetching that exact component from this host answers **8.6 MB/s**
(the redirect lands on `lf3-static.rsproxy.cn`, 110 MB). And QEMU held **no**
host socket for the guest at the time, so the connection the download needs was
not open - a guest-network or rustup-side wait with no deadline, and the next
thing to read. It is recorded here rather than folded into the freeze because the
machine's behaviour separates them cleanly: a stall of one program leaves the
heartbeat printing, and this one did.

**Gate** (`build/gate-span.out`, `TMPDIR=$PWD/build/tmp`, exit **0**): stage 1
**1386 tests, 0 failed**; x86_64 `pass=358 fail=0` with `mpos-kunit 47 passed,
0 failed`; aarch64 `pass=352 fail=0` with `mpos-kunit 46 passed, 0 failed`.
`cargo xtask clippy` within the ratchet, `cargo fmt --check` clean.

### The stall after the fix: the guest stack is fine, the route was not (§3.41, corrected)

§3.41 called the remaining `downloading 6 components` wait "a different stall, and
the next reading". It has now been read four times, and the honest answer is the
opposite of the one the first reading expected - **the guest is not the slow
part**.

**Probe 2** (`serial-probe2.start`, the §3.41 recipe plus
`RUSTUP_LOG=debug`): a `wget` of one component, then `rustup default stable`.
Measured (`serial-probe2.log`, 266 heartbeats, never missing a beat):
the transfer took `real 4m 29.97s` for 110 MB ≈ **0.41 MB/s**; 23 091 h2 `Data`
frames and 430 `WindowUpdate`s (~27.5 MB drained) over eighteen minutes; and every
counter the freeze investigation built is **balanced** - `submits=971148
retires=971148`, `claim registrations=30521 handed-back=30521`,
`fill=480257/480257(out=0)`, `run=8443/8443(out=0)` - with QEMU holding one
`ESTAB` socket to `:443` the whole time. So: a slow transfer, not the §3.41 spin.

**Then the first explanation was measured and died.** The next probes compared
`wget -O - | wc -c` against `wget -O /dev/null`, and the first run made the pipe
look 15× worse (110 MB in **11m 58s** ≈ 0.15 MB/s through a pipe, against
**47.89 s** ≈ 2.3 MB/s to `/dev/null`). That reading suggested a pipe/copy cost in
this kernel. The control that settled it is the same two shapes **in the reverse
order** on the same image, minutes later (`serial.log`, `MPOS-ORD`):

| run | shape | 110 MB in | MB/s |
|---|---|---|---|
| probe 2 | `-O /dev/null` | 269.97 s | **0.41** |
| net probe 1 | `wget \| wc`, first | 718.00 s | **0.15** |
| net probe 1 | `-O /dev/null`, second | 47.89 s | **2.30** |
| order control | `-O /dev/null`, **first** | 11.37 s | **9.67** |
| order control | `wget \| wc`, **second** | 10.17 s | **10.81** |

Both shapes reach **~10 MB/s - host speed** (the same object off the same
redirect from this host answers 8.6 MB/s) when the route is behaving, and the pipe
is not slower than `/dev/null` by anything that survives the reversal. The pipe
itself was measured directly too, with no network at all (`dd` into `cat`, the
`MPOS-PIPEPROBE` run): 256 MiB at 4 KiB a write took **0.30 s**, at 16 KiB **0.17 s**,
and `dd | wc -c` **1.05 s** - 85-1500 MB/s, i.e. no pipe cost worth explaining a
15× gap. `ping 10.0.2.2` answers `min/avg/max = 0.166/0.251/0.342 ms` (the slirp
gateway, RTT is not the issue), and the guest `dd if=/dev/zero of=/dev/null bs=64k
count=49152` does 3 GiB in **0.13 s** (no `/dev/null` sink cost either).

**What the numbers say instead.** The spread is 0.15 → 10.8 MB/s across runs of
the *same* object from the *same* mirror, and it does not follow the shape: it
follows **when** the run happened. The mirror is a redirect to a CDN
(`lf3-static.rsproxy.cn`), this host reached it at 8.6 MB/s in one minute and the
guest at 0.15 MB/s in another, and nothing in the guest's stack, block layer or
scheduler separates those two readings (all of which stayed balanced and beating
throughout). So the record that item 355 first carried - "the guest moves
0.4 MB/s" - was a measurement of the route during those minutes, not of the guest,
which is exactly the shape `AGENTS.md` §5's "a recorded measurement is about the
machine that made it" warns about; the correction is this table.

**What this means for the report, and what is still owed.** A toolchain install
downloading ~700 MB at 0.15 MB/s is over an hour of console that looks frozen, and
at 10 MB/s it is a minute; that range is the network's, not the kernel's. The
kernel's own part is now measured on both sides of what mattered: no spin (§3.41),
no claim leak (§3.40), and throughput at host speed when the route allows it. What
is still not explained is the *variance* - whether the guest's 0.15 MB/s minutes
were a congested CDN edge (most likely, given the host's own 8.6 MB/s reading is
one sample too) or a retransmit-heavy path the guest handles worse than a Linux
host would. The separating reading is per-minute `/proc/net/dev` frame counters
beside the wall clock on a run that *is* slow, looking for retransmission-shaped
bursts; it is a `docs/notes/10-performance.md` matter and is not claimed here.

## §3.42 `hx` quits and the shell never comes back - and the group was counted by the wrong rule

**Reported.** `apk add helix`, run `hx`, `:q` - the editor closes and the shell
never prints a prompt again; `^C` and `^Z` only echo `^C`/`^Z`. Measured in a
guest with the heartbeat kernel, one probe script, and the serial line driven
interactively (QEMU `-serial pty`, a small raw driver that logs both directions),
because after `hx` runs the terminal is in raw mode and **input goes to the
process that set it** - the shell cannot be the instrument.

**The readings, in the order they narrowed it.**

| # | reading | what it says |
|---|---|---|
| 1 | `/proc/<pid>/status` for every task, every 5 s | after `:q` the shell is `state=S` and its wchan is the child wait; the editor's leader is **gone** and one `tokio-runtime-w` thread is still alive |
| 2 | the surviving thread's `Tgid` | **its own tid**, `Threads: 2` - the group is described as having two threads while one of them is the dead leader |
| 3 | `strace -f -o /tmp/hx.trace hx`, then `:q` | `2605 exit_group(0)` → `+++ exited with 0 +++`; `2606 exit(0` → **`<unfinished ...>`** and nothing more, ever |
| 4 | `stty -a` on the console | `Not a tty` **from the probe's own view**, and the console stayed raw: typed commands are echoed by the terminal driver but never reach the shell |

So there are two defects and one of them explains the report exactly:

1. **A thread's `exit` does not return.** `exit` is `schedule(|t| {...})` and
   ends `unreachable!("an exited task is never picked again")`. A task that
   calls it marks itself `exited = true`, so `next_turn`'s picker skips it (it
   is in the ready queue, set `exited`, and `_ => continue`), and the
   `unreachable!` is never reached - but **neither is any code after the
   `schedule` call**, because `schedule` switched the stack away and this task
   is never picked again. In `exit` that is harmless by construction: nothing
   follows. The measurable half is that the syscall's trace line never closes and
   the thread's resources are never released as a *thread*: with a group that is
   not yet dead, `group_dead` is false, so no `Retired` record is written, and the
   slot waits for `reap`'s `named[slot] > 1` rule and the leader's own slot.

2. **The leader's death is not reaped, and the thread group's owner lookup then
   reads a dead slot.** `reap` frees a slot only when `exit_code_pending` is
   false **and** `named[slot] <= 1`; `named` counts `task.mm.leader()` and
   `task.tgid`. With the leader gone and the worker alive the leader's slot is
   named twice, so the leader is kept as a zombie - correct, that is
   `delay_group_leader` - **but `named` is counted in *slots* and the counts are
   keyed by `task.tgid`, which for the surviving worker is its own slot**: the
   worker reports `Tgid` = itself (reading 2), so the leader's slot is named by
   nobody and the worker's `tgid`-keyed entry is incremented against a slot that
   is a *thread*, not a group. The group's identity has been lost between the two
   facts: `Task::tgid` is set from `parent.tgid` when a thread is created, and
   `Mm::leader` is the group's - the pair disagrees after the leader exits because
   the leader's `exit` never re-points the survivor.

**Why this is the freeze the report describes.** `strace` in reading 3 proves the
editor's thread called `exit(0)` and the kernel never completed it; `sh` is
parked in `block_until_uninterruptible` on a child whose group never dies, so the
prompt cannot come back; the terminal is left in the raw mode `hx` set (it
captured `ISIG` so `^C`/`^Z` are bytes to a process that is gone, not signals),
which is why the keys only echo. The two are one event from the shell's side and
two defects from the kernel's.

**The pin, measured before the fix (`user/tests/src/bin/t-leader-exit`).** A
`t-*` program, because a hang is reported by the sweep as `timeout` rather than
as a named failure (`t-thread-join`'s rule): fork a child whose **leader** leaves
on the thread door (`SYS_exit`) while a worker stays, and read four claims from
`/proc`. On this host (Linux 7.x) all four hold; on this kernel the third was
red:

| # | claim | host | kernel before |
|---|---|---|---|
| 1 | the leader under a live worker is a zombie | ok | ok |
| 2 | the worker's `Tgid` is the leader's pid | ok | ok |
| 3 | the group still counts the zombie leader (`Threads: 2`) | ok | **`1`** |
| 4 | the worker is nobody's child (`ECHILD`) | ok | ok |

Claim 3 was written down as "`Threads` counts one" first, and the host answered
**2** - a leader that left on the thread door is still a task of the group until
the group ends and it is collected. That correction is the measurement: this
kernel had been filtering `Threads` on `!task.exited`, so it dropped exactly the
task whose slot the group's identity lives in.

**The fix, and why it is that word.** `Threads` is counted from the table, and the
filter was "still running" where Linux's `nr_threads` is "still a member". A
zombie is a member - it holds the group's slot, its pid and its corpse - and so
is a thread an `exec` has ended, until that exec returns. Neither of the two
cheap words answers it: `!exited` drops the zombie leader (Linux counts it), and
"released" drops it too, because a zombie gives its resources back at its exit
while its slot, its identity and its corpse stay. So the task carries the fact
itself - `Task::left_group`, set at exactly the two places a task leaves its
group (`exit`'s thread door, and `end_group_siblings`, which is Linux's
`de_thread` unlinking the siblings an exec ends) - and `Threads` counts members
(`src/sched/runtime/procfs.rs`'s `threads`). Measured after the fix: claim 3
answers `2`, and the four claims pass on the machine.

**Two wrong turns, recorded because they are the shape of this kind of bug.**

1. The first version filtered on `!task.released` and the pin still read `1`:
   `released` means "the resources are gone", which happens to a zombie at its
   exit, so it is not the membership question at all.
2. The second version had `end_group_siblings` free its siblings' *slots* (a new
   `Table::release_exited_slot`). That is closer to what `de_thread` does, but it
   broke `t-exit-group` with `KERNEL PANIC: there is no task 7` - the walk that
   hands a dead group's children to a live thread looks them up **by slot**, and
   a slot freed before the group's own exit path runs is a panic where a lookup
   was expected. The membership *word* costs nothing and breaks nothing; freeing
   a slot from inside a walk that still reads the table does.

**The gate, and the machine.** `build/gate-hx4.out`, exit **0**: stage 1 1386
tests 0 failed; x86_64 `pass=359 fail=0` with `mpos-kunit 47`; aarch64
`pass=353 fail=0` with `mpos-kunit 46`; clippy within the ratchet, fmt clean. And
on the fixed kernel in a guest: `hx`, `:q!`, then `echo STILLBACK` is echoed
**and executed** - the shell is back, which is the claim the report was about.

**And the report itself, on the fixed kernel.** The same image, the same probe
recipe as the readings above: `root`, `hx`, `:q!`, then `echo SHELLBACK` and
`echo STILLBACK`. Both are echoed **and executed** - the shell's prompt is back,
which is the claim the user's report was about. Before the fix the same sequence
left the console in raw mode with the shell parked for ever.

**What is still open, and it is not this report.** A worker's `exit` still returns
through `schedule(...)`/`unreachable!`, so nothing after it runs - the slot is
reclaimed by `reap` once the group's last thread goes, which is the path the pin
now covers. Whether a *worker's* slot should be given back at its own exit rather
than at the group's death is the remaining question, and the `named[]`/`tgid`
disagreement it hides is not yet exercised by any claim: claim 3 measures the
symptom that mattered (the group being described by the wrong census), not those
bookkeeping rules. `t-thread-join` and `t-clone-exit` cover the neighbouring
shapes.

## §3.43 `hx` quits and the shell burns a core: `poll` floored every wait at one tick

**Reported.** `apk add helix`, run `hx`, `:q` - the shell never prints a prompt
again, `^C`/`^Z` only echo, and the machine stays busy.

**What it is not.** Four earlier readings in this library's history pointed at the
thread group, and each was measured and dropped: the `exit` path completes
(`DIAGX enter` / `DIAGX cb` pair up, `group_dead=1`, the `Retired` record is
written), a worker's `Tgid` is its leader's while the leader lives, and
`epoll_wait`'s `collect()` is not losing events. The shell's own last syscall is
**271 = `ppoll`**, not `wait4`.

**The reading that found it.** The heartbeat's per-slot `parks` counter, sampled
three times six seconds apart:

```
mpos:   slot 11 pid 835 name=/bin/sh park 2 (block_until_nanos) syscall 271 parks=25101
mpos:   slot 11 pid 835 name=/bin/sh park 2 (block_until_nanos) syscall 271 parks=26293
mpos:   slot 11 pid 835 name=/bin/sh park 2 (block_until_nanos) syscall 271 parks=27482
```

**~200 a second**, on a shell that has nothing to do. A temporary line in
`poll_wait` printed what each park actually cost and what it watched:

```
mpos: DIAGP spin me=11 nfds=1 park_ns=4023539
mpos: DIAGP   fd=0 ev=0x1 kind=3(tty) read=0 write=1 hup=0 err=0 no_waker=0
```

`park_ns` is **4.02 ms** of a 4 ms tick - the park came back the instant its floor
expired, every time - and `fd=0` is the shell's own stdin, a tty, with
`no_waker=0`: a descriptor that **has** a waker (`tty::poll_subscribe` registers
the waiter and `receive_byte` wakes it).

**The defect.** `poll_wait` floored *every* wait at one tick:

```rust
let floor = deadline.map_or(next, |end| end.min(next));
```

That floor is right for the nodes that cannot announce their own readiness -
`timerfd`, `eventfd`, a signalfd - and the comment above it says so. Applied to a
descriptor that *can*, it turns an idle wait into a 250 Hz timer: the wait can
never stay asleep, so an interactive shell asks a question it has already answered
200 times a second, forever.

**The fix.** Ask the question the floor exists for:

```rust
let needs_tick = (0..nfds).any(|index| {
    nodes.get(index).and_then(|w| w.as_ref())
        .is_some_and(|w| w.node.ready_without_waker())
});
let floor = if needs_tick {
    deadline.map_or(next, |end| end.min(next))
} else {
    deadline.unwrap_or(u64::MAX)
};
```

`Inode::ready_without_waker` is the trait's own answer to exactly this - it
defaults to `false` and `timerfd` overrides it to `true` - so the wait now sleeps
for ever (or to its own deadline) when every node it watches can push, and falls
back to the tick only when one cannot.

**Counterfactual, measured on the machine, same image and same probe recipe.**

| kernel | `sh`'s `parks` over 18 s |
|---|---|
| before (unconditional floor) | `7664 -> 8902 -> 11376` (**~200/s, climbing**) |
| after (floor only for no-waker nodes) | `147 -> 147 -> 147` (**stopped**) |

And with the shell asleep again, `hx` -> `:q` -> `echo RETRY` prints `RETRY` and
the `mpos:~#` prompt comes back (`t-poll-idle`'s own claim is the same property
without a terminal: a `poll` on a pipe, nothing to read, must spend its wait in
one sleep - counted as `/proc/<pid>/stat`'s `nivcsw`, so the claim is a count
rather than a clock, and it passes on a current host).

**Pinned by** `t-poll-idle` (both machines, default sweep): three claims - the
call times out, it waits its whole timeout, and it takes at most 50 involuntary
context switches in a second where a ticking wait would take 250.

**The measurement infrastructure this needed, recorded because it cost the most.**
Three separate faults made several earlier "readings" in this file come from a
kernel that was not the one just built: `boot/build.rs` decides whether to embed
the kernel by the kernel *file's* mtime, so a `cargo build` that re-links nothing
leaves a stale payload; a `cp` into the ESP with no `sync` and no md5 comparison
silently kept the old `BOOTX64.EFI`; and a probe script that ran
`pgrep -x qemu-system-x86` then started its own QEMU killed the child it had just
spawned. The rule that came out of it: **a boot reading is worth nothing until
the running kernel proves which build it is** - a marker string printed at boot
(`KERNELMARK-ABCDEF`) and an md5 of the loader in the image against the one just
built, both checked before the first measurement.

## §3.44 `EPOLLET` is an arrival per direction, and one count cannot say it (item 358)

**The defect.** §3.43 left `hx`'s shell responsive again, but the editor's own
shutdown still did not finish: `:q` closes the editor and the shell's prompt came
back only because the shell was asleep, not because the runtime exited. The
reading that named this one is the same heartbeat counter - a `tokio-rt-worker`
parked in `epoll_pwait` with `parks=104`, **frozen** at every sample from line
1447 to 2137 while its leader sat in `futex(202)` on a word nobody ever cleared.

That shape is a `tokio` shutdown: the runtime's driver waits for a readiness
event on an `eventfd` it uses as a self-pipe, and the worker that is supposed to
signal it writes the counter. Both were in their syscalls, so the wake was never
delivered - an `EPOLLET` entry that had already reported and then never again.

**The old rule.** `EPOLLET` was decided by comparing *scans*: an entry kept the
last ready-bit word it had reported (`et_last`) and reported again only when a
scan saw a different word. §8.0.19 had already replaced the bit comparison with a
"generation" count for sockets, because a caller that drains a socket between two
scans was never told about the next arrival. That was half the fix: the counter
was **one number for both directions**, so the write side's edge and the read
side's edge were the same number, and a node that moved it for one side
fabricated an edge on the other.

**The measurements.** Linux 7.3.6-arch1-1, ``, one program per
question, each reporting the `epoll_wait` return count for a named event mask:

| program | shape | Linux's answer |
|---|---|---|
| `a.c` | `eventfd IN\|ET`, write while the counter is already non-zero | reports **every** write |
| `b.c` | `eventfd IN\|ET`, drain and refill **between** waits | `n=1` - the dip and rise are invisible to a scan |
| `c.c` | pipe `IN\|ET`, write while already non-empty | reports **every** write |
| `d.c` | `eventfd IN\|ET`, a partial read | does **not** re-report `EPOLLIN` |
| `e.c` | `eventfd IN\|ET`, drain+write between waits (the `hx` shape) | `n=1` |
| `h.c` | `eventfd OUT\|ET` write, then read | write: `n=0`; read: `n=1` |
| `h.c` | pipe `OUT\|ET`, filled, then freed 4096 twice | `n=0`, `n=1`, `n=0` |
| `j.c` | pipe `OUT\|ET`, write side | fires only on **full -> not-full** |
| `k.c` | pipe `OUT\|ET` dip-and-rise | write side `n=0`, read side `n=1` |
| `l.c` | socket `IN\|ET`, peer frees send window | `n=0` |
| `m.c` | semaphore `eventfd OUT\|ET`, read 3 -> 2 -> 1 -> 0 | `EPOLLOUT` on **every** read |
| `g.c` | TCP `OUT\|ET`, read arrival | does **not** re-report `EPOLLOUT` |

The table says two things at once. `EPOLLET` is **wake-driven**, not
scan-compared: a condition that never dips still produces an edge on every
arrival (`a.c`, `c.c`, `m.c`), which is exactly the `hx` case `b.c`/`e.c` spells
out. And the two directions have **different** arrival rules on the *same* node -
an eventfd's write side counts every read (`m.c`), a pipe's counts only the read
that begins full (`j.c`), and a socket's two sides are independent (`g.c`,
`l.c`). One counter for both directions cannot serve any of those three.

**The fix.** `Inode::poll_generation() -> u64` is now
`poll_arrivals() -> Option<Arrivals>`, where

```rust
pub struct Arrivals { pub read: u64, pub write: u64 }
```

with `Arrivals::NONE` for "nothing has arrived" and `Arrivals::UNSEEN =
{u64::MAX, u64::MAX}` for "this entry has never reported" - so a descriptor that
is already ready at `ADD` reports once, which is `epoll(7)`'s own rule. Each
direction compares **its own** counter (`report()`), and a node that answers
`None` keeps the old scan comparison, so the trait's default is still the
conservative one.

Counting happens **where the node wakes its pollers**, which is what makes the
count an arrival rather than a state:

- **`eventfd`**: `arrivals_read` moves on every `write_at`, `arrivals_write` on
  every `read_at`. A counter born non-zero seeds `arrivals_read = 1`
  (`with_semaphore`), because it is readable at the first wait.
- **`pipe`**: `arrivals_read` moves on every `write_once`; `arrivals_write` moves
  only when the read began on a **full** buffer (`was_full`), which is `j.c`'s
  rule. `DuplexEnd` folds the two ends' counters.
- **socket** (`src/net/mod.rs`): the single `seen`/`arrived` pair split into
  `seen_read`/`seen_write` and `arrived_read`/`arrived_write`, and
  `arrival_number` split into `read_arrival_number` (`recv_queue << 16 | state <<
  4`) and `write_arrival_number` (`state << 4 | can_send`) so `can_send` no
  longer moves the read side.

**The `EPOLL_CTL_DEL` half, found on the way.** `ctl`'s `DEL` arm removed the
interest entry and left the departing task in the watched node's `waiters` list
for ever - the mirror of `ep_insert`'s join, which the `ADD` arm does and `DEL`
never undid. Linux drops the epoll's callback in `ep_remove`. The symptom is not a
hang but a wake storm: the parked wait re-scans on every write to a node it asked
to forget. It is now reconciled rather than merely unsubscribed, because one node
can be watched through two descriptors (two opens of one pty) and a plain
unsubscribe would deafen the task for the other. Pinned by
`a_delete_takes_the_task_off_the_node_it_left`, whose claim is read off the
**node's** waiter count (a test-only accessor) rather than the instance's own
list - the instance's list was already right, so a claim made there would pass
without the fix. Its counterfactual is the old arm: `left: 1, right: 0`.

**Pinned by** four host tests in `src/vfs/epoll.rs`, each a row of the table
above: `an_edge_is_an_arrival_per_direction` (`a.c`), `a_pipes_read_edge_is_every_write`
(`c.c`), `a_write_edge_follows_each_nodes_own_rule` (`m.c`), and
`a_pipes_write_edge_is_the_full_to_not_full_transition` (`j.c`, `k.c`). **Both
counterfactuals were run**, and the second is the one that matters:

- with `eventfd::poll_arrivals` answering `None` (the old scan comparison), the
  two eventfd tests fail and the pipe tests pass - which is right, because a pipe
  *does* dip;
- with the pipe's two counters **folded into one** (`read = write =
  arrivals_read + arrivals_write`), the pipe write-side test fails on `k.c`'s
  claim - "a write is the read side's edge, not the write side's" - and the
  read-side test still passes. A single counter would have looked correct on
  every claim but that one.

**Counterfactual, measured on the machine.** Same image, same probe recipe
(a scratch harness that starts QEMU as its own child, reads the pty out of
QEMU's own log and replays a scripted keystroke list into it, with the heartbeat
kernel verified by its md5 in the ESP before the first reading), `hx` opened on a
file and `:q` typed:

| reading | before (scan comparison) | after (`Arrivals`) |
|---|---|---|
| the `tokio-runtime-w` in `epoll_pwait` | `parks=104`, **frozen** for 700 heartbeat lines | `232 -> 234`, **advancing** |
| the worker in `futex` | `parks` frozen | `13 -> 14` |
| `sh`'s syscall after `:q` | stuck in `wait4` (61) | `ppoll` (271) - the prompt |
| the runtime's threads | never exit | gone from the heartbeat |

The decisive line is the shell's own: `slot 11 pid 837 name=/bin/sh ...
syscall 61 parks=211` (waiting for its child) becomes `syscall 271 parks=212`
(the prompt's `ppoll`), and the next thing typed - `echo STILLBACK-$((1+1))` -
prints `STILLBACK-2`. Under the old rule that same shell stayed in `wait4` for
ever, which is the report this whole thread of work started from.

### §3.44a A terminal's arrival rule, measured (``, item 358)

§3.44 left `pty` and `tty` answering `None`, because no measurement said what a
terminal's arrival was. It has now been asked, on Linux 7.3.6-arch1-1, with a
harness that had to be rebuilt twice before its readings could be trusted.

**The harness, and why the first three tables were wrong.** `y.c` runs four
edge-triggered epoll sets - master `EPOLLIN`/`EPOLLOUT`, slave
`EPOLLIN`/`EPOLLOUT` - and every step is *clear → act → settle → look*:
`clear()` sleeps `SETTLE` (80 ms) then drains all four, `look()` asks all four,
prints, then drains. The three earlier attempts failed on one mistake each, and
they are worth writing down because each produced a plausible table:

* `t.c` asked and drained **the same four epfds** in one helper, so the drain
  after a step ate the next step's events - `u.c` then read `master write 'a'
  -> sOUT=0` against `k.c`'s `1`, the contradiction that started the rebuild.
* `v.c` drained *before* asking, so the measurement was of what had not yet
  arrived.
* `x.c` fixed the ordering but let `eat()` (the read that empties a queue) run
  between steps, so state from step N leaked into step N+1.

The rule the final harness states: **the read that empties a queue is an action
like any other and belongs in a step of its own**, and the epfds that are asked
must be the epfds that are not drained until after the print.

**The measured table** (canonical `ECHO=1 ICANON=1`, `y.c`; every cell is
"did this direction's arrival count move"):

| step | mOUT | mIN | sOUT | sIN |
|---|---|---|---|---|
| fresh (ADD) | 0 | 0 | 0 | 0 |
| master write `a` | 1 | 1 | 0 | 0 |
| master write `b` | 1 | 1 | 0 | 0 |
| master read all | 0 | 0 | 1 | 0 |
| master write `\n` | 1 | 1 | 0 | 1 |
| slave read all | 1 | 0 | 0 | 0 |
| slave write `x` | 0 | 1 | 1 | 0 |
| slave write `y` | 0 | 1 | 1 | 0 |
| master read all | 0 | 0 | 1 | 0 |
| slave read all | 0 | 0 | 0 | 0 |
| nothing | 0 | 0 | 0 | 0 |

Raw mode (`ECHO=0 ICANON=0`) differs in exactly one place, and it is the one
canonical mode hides: a byte is readable on the slave **as it arrives**, so
`master write 'a' -> sIN=1` where canonical answered `0`. Everything else -
the echo moving `mIN`, a slave write moving `mIN` and `sOUT` but not `mOUT`, a
peer's read moving the writer's side - is identical.

**The model.**

| direction | arrival is |
|---|---|
| master read | a push into `to_master` - the slave printing **or its echo** |
| master write | this end's own `write`, **and** the slave reading what was typed |
| slave read | the discipline's readable content growing (raw: each byte; canonical: each completed line; an `EOF`; an answer) |
| slave write | the slave's own `write`, **and** the master taking those bytes |

Two rows separate this from a pipe, and both were measured side by side in one
process (`p.c`) rather than argued:

* **a write is a write-side arrival on a pty, and is not on a pipe.** `[pty]
  write (queue has room) -> n=1`; `[pipe] write (still writable) -> n=0`.
* **a peer's read is a write-side arrival on a pty, and is not on a pipe.**
  `[pty] peer read -> n=1`; the pipe's write side only counts a full → not-full
  dip (`etfd/j.c`, §3.44).

So a pty's write side is not a watermark at all: it is "my peer consumed what I
sent, or I sent something". The scan comparison was structurally blind to it -
`master_ready()`/`has_ready()` hold across both of those rows, so only a
session's first arrival was ever reported, which is precisely the shape of a
full-screen program that redraws once and then waits for ever.

**The echo is the terminal talking, not the program.** A master write that the
discipline echoes moves `mIN` (the bytes reached the queue the master reads) and
leaves `sOUT` at `0`. That is why `TtyArrivals::from_slave` is bumped in
`write_out` only for `Wire::Task`: a terminal that counted its own echo as the
program's output would report a write-side edge on every keystroke, which is
exactly the busy loop the old scan avoided by reporting too little.

**Still a divergence, and named.** mpos's `TO_MASTER_MAX` is `64 * 1024`; the
host's measured capacity was `20480` bytes, and the slave's was *unstable*
between `11776` and `15360` across runs (`j.c`, `g.c`). The number is not copied
because it is not one - Linux's is whatever the tty buffer allocator hands out -
but the divergence is real and this paragraph is its record: a program that
writes `64 KiB` to a pty master without reading gets further here than there.

**The counterfactuals**, each reverting one arm and running the pin:

| reverted | pin's red |
|---|---|
| the peer-read bump in `take_master` | `a peer's read is a write edge on a pty` (left 0, right 1) |
| the `Wire::Task` guard on `from_slave` | `the echo is the master's read edge` (left 2, right 1) |
| the per-line bump, counted per byte | `a completed line is one arrival` (left 3, right 1) |
| the `eof = true` bump | `an EOF is an arrival (pty/m.c)` (left 0, right 1) |

**Where the counters live.** Not on either end. Every one of the four moves on
the *other* end's action, so they are one `TtyArrivals` block shared by the pair
through `Arc`, with three relaxed atomics: a count is not a structure that has
to agree with anything at the same instant, and the bumps come from every
context there is - an interrupt (the echo of a keystroke), a task's `write(2)`,
the console multiplexer draining a master. The slave's **read** side is the one
that is not there: what counts as readable is the line discipline's own
question, so it is `LineDiscipline::arrivals_read()` inside that lock, bumped
where the bytes are produced (`raw`, `complete_line`, a non-empty `flush`, the
`eof` branch, a non-empty `answer`) and deliberately **not** in `take`.

**The machine counterfactual, and what it settles.** The pins above are host
tests, and a host test of this shape proves the arms agree with each other; it
cannot prove the shape a real program dies of. So the same kernel was booted
twice from the installed image, once with both `poll_arrivals` arms answering
`None` (the state §3.44 left them in) and once with the counters, and a static
`tty6` probe on the serial console asked one question: read **one** byte per
wake, so a later keystroke arrives onto a queue that is still non-empty.

The script sent `ab` together, then `c`, then `q`, each two seconds apart.

| kernel | arrivals | wakes |
|---|---|---|
| both arms `None` (pre-fix) | `a` `b` `c` `q` | **1** - the first only; `b`, `c` and `q` were never reported and the program sat in `epoll_wait` for the rest of the run |
| counters (post-fix) | `a` `b` `c` `q` | **4**, in order, `q` included |

The pre-fix run is the editor freeze in miniature: one keystroke is served, the
program redraws and waits, and every later keystroke is invisible. The
scan comparison is true in both cases - the terminal *is* readable - which is
exactly why it cannot be the edge. This is the counterfactual the host pins
cannot make, because it needs a real line discipline being fed by a real serial
port: the guest's own `QEMU` keystrokes, arriving at the driver in interrupt
context, with a userspace program that is asleep when they land.


## §3.45 An unreadable package database is unknown contents, not a broken image (item 359)

`cargo xtask run --mode terminal` refused to boot with

```
Failed to read build/.../lib/apk/db/installed
stream did not contain valid UTF-8
```

while `cargo xtask rootfs` alone succeeded on the same tree. The difference is
the *path*, not the image: a plain `rootfs` formats the partition and installs
from scratch, so it never reads the database it is about to replace; `run`
takes the incremental path, which reads the installed set to compute a
difference, and there the read is fatal.

The database really was corrupt - `od -c` showed x86_64 machine code where
`P:` package records belong, left by an earlier `e2fsck -fy` that "repaired" a
directory into sharing a block with a file. So the reader was right to fail.
What was wrong is what the failure *meant*: "I cannot read the installed set"
is not "this image is unusable", it is "the contents are unknown", and unknown
contents can be served by a full install. Two different facts, one error.

`installed_names_in` answers `Result<Option<Vec<String>>>` now, so they are two
values: `Ok(None)` is an unreadable database, `Err` is a real I/O fault.
`apply_package_delta` bails with the `--force-full` hint, and `build_rootfs`
upgrades to a full install on its own rather than making a user discover a flag
they cannot know about.

Two neighbours, found by reading the code the failure pointed at:
`install_base` clears `lib/apk/db` before `apk`, because `--initdb` does not
ignore a corrupt database it is pointed at - it fails on the file it was told
to create; and `create_user` asks `account_exists`, which reads `/etc/passwd`,
instead of chrooting into the guest to ask, which also means a cross-arch
install no longer needs the guest's userland to answer a question about a file.

**Machine measurement.** `cargo xtask rootfs --force-full` on the image that
failed: `OK: 653.6 MiB in 356 packages`, exit 0, and then `e2fsck -fn` over
partition 2 reports **zero** errors (before it, the same check aborted at pass 2
with `目录 inode 8973，块 #1，偏移量 120：目录已损坏` -
`/usr/share/helix/runtime/themes`, an `apk add helix` directory whose second
block held a zero-length `rec_len` header where `starlight.toml`'s neighbour
should be). The full install rebuilt the whole tree, so the older damage went
with it; that the damage came from the earlier hand-run `e2fsck -fy` rather than
from this kernel's writer is what the zero-error recheck after a clean install
says.

And the original report, re-run: `cargo xtask run --mode terminal` boots to
`mpos login:`. Pinned by the xtask unit tests (`cargo test -p mpos-xtask`: 163
pass), which assert the `Ok(None)`/`Err` split and that a full install clears
the database first.

## §3.46 A saturated ring's occupancy cannot count arrivals, so a fast transfer lost its edges (item 360)

`rustup default stable` with concurrent component downloads moved zero bytes a
second in the guest, and the program was not frozen - `Ctrl+C` interrupted it at
once. Two probes ruled out the wire and the concurrency before this one was
written: `two.c` moved 200 MiB per connection at 27 MB/s and `many.c` moved
1.2 GB over six connections at 66 MB/s, both through `poll(2)`, both with zero
stalls, both against a **host-local** server (`serve.py` on
`10.0.2.2:8000`, chosen because the mirror moved 0.15 -> 10.8 MB/s between runs
and a rate that falls could not then be attributed to the guest).

The variable is the **wait door**. The same workload - six connections, three
threads, one `epoll` set each, keep-alive, `recv` to `EAGAIN` after every edge -
through three doors:

| wait door | throughput | stalls |
|---|---|---|
| `poll(2)` (level) | 66 MB/s | 0 |
| `epoll` level-triggered | 52 MB/s | 0 |
| `epoll` + `EPOLLET` | periodic freeze, ~3 s of every 6 s | every 6 s |

So it is `EPOLLET` alone. `epoll_wait` woke on its **own timeout every time**:
`wakes` grew at exactly 2/s per thread (the 500 ms timeout), i.e. parked tasks
were never woken by a network arrival. And the decisive instrument: after a
`epoll_wait` that returned 0, `ioctl(FIONREAD)` on each socket - **`MISSED=814`**,
814 timeouts where a socket had bytes readable. A level-triggered door would
have reported every one of them.

**The mechanism.** `read_arrival_number` was

```text
((sock.recv_queue() as u64) << 16) | ((sock.state() as u64) << 4)
```

`recv_queue()` is the receive ring's **occupancy** - a *level*. `record_arrivals`
runs after each `service()` poll (every 4 ms, `src/net/mod.rs`) and bumps
`arrived_read` when the number **differs** from `seen_read`. With
`TCP_RX_BYTES = 64 * 1024` and a transfer at 52 MB/s, the ring is refilled four
or more times per interval, so **every sample lands on the same saturated
65536**: no change, no arrival counted, the edge never fires. Occasional dips in
occupancy fired one edge, which is the ~5.5 MB delivered every few seconds.
Level-triggered never reads this counter, which is why it was clean.

Three readings corroborate it: level-triggered 52 MB/s with zero stalls; ET's
`wakes == timeouts` exactly; and `MISSED=814`.

**The fix.** Cumulative bytes received = bytes the application has taken out +
the current occupancy:

```text
((read_bytes + sock.recv_queue() as u64) << 4) | (sock.state() as u64)
```

Draining moves one term up and the other down, so the sum stands still; an
arrival moves only the occupancy, so the sum can only grow. It is therefore
monotonic, which `record_arrivals` needs because it counts a change in *either*
direction. `Channel::Tcp` carries `read_bytes: Cell<u64>`, bumped in `tcp_recv`
after `dequeue_stream` on the non-`peek` path (`MSG_PEEK` takes nothing and moves
neither). The shift moved `<<16` -> `<<4` because `tcp::State` has eleven values
(4 bits suffice); a socket would need 2^60 bytes to lose anything.

**The write side is deliberately not changed.** `can_send()` is a boolean level
too, but `EPOLLOUT`'s edge is "became writable" - a state transition - and a
missed one is harmless, because the caller retries a write it knows it wants.
`EPOLLIN`'s is fatal: the caller never learns data is there. `can_send()` stays a
sample.

**Machine counterfactual, decisive.** The same probe (`et.c`, six
connections, three threads, `EPOLLET`, keep-alive), before and after:

| | before | after |
|---|---|---|
| `MISSED` | **814** | **0** |
| `timeouts` | every wake | **0** |
| throughput | froze ~3 s of every 6 s | **52 MB/s steady, zero `STALL`** |

**Why the pin is a boot self-test and not a `t-*` program.** Two other shapes
were tried and both were *measured* useless, which is what this section exists to
record:

* `t-epoll-socket-edge` (a loopback server, a writer thread saturating the ring,
  a reader parking in `epoll_wait`) **passed on the unfixed kernel**. A userspace
  race over a 64 KiB ring under TCG cannot make an occupancy sample land on the
  same number twice. A first version that drained to `EAGAIN` each round passed
  trivially - a drain takes the occupancy to zero and the empty window is a
  change the old counter *does* see. A second version that took small bites and
  left the ring full **failed on real Linux** (11 of 12 rounds), because Linux
  reports no edge when nothing new arrives and the writer is blocked. So the
  program pinned nothing in either direction and was deleted (§3 rule 4).
* A `#[cfg(test)]` module in `src/net` would never run: `crate::net` is compiled
  only for `target_os = "none"` (`src/lib.rs:246`), the trap `xtask`'s
  dead-host-test check exists to catch.

The property the fix *is*, though, is arithmetic, and arithmetic is
deterministic. `read_number(read_bytes, queued, state)` is that arithmetic with
the socket left out, and `src/net/kunit.rs` pins three cases on it:

* `a_drain_and_a_refill_of_a_full_ring_is_an_arrival` - the three instants of a
  saturated transfer (full, drained 4 KiB, refilled). The occupancy is the same
  at the first and the last, which is *why* a level sample cannot count it; the
  drain alone does not move the number; the refill does.
* `a_drain_alone_is_not_an_arrival` - a full drain with nothing after it moves
  nothing, which is what keeps the fix from being "count every poll".
* `the_read_number_never_goes_backwards` - a 64-step interleaved transfer never
  lowers the number, which `record_arrivals` needs because it counts a change in
  either direction as one arrival.

**Counterfactual, on the machine.** With `read_number` reverted to
`(queued << 4) | state` and the rest untouched, all three cases fail and say so
precisely:

```text
net.a_drain_and_a_refill_of_a_full_ring_is_an_arrival FAILED:
  a drain of 4096 bytes moved the read number from 1048580 to 983044;
  draining is not an arrival
net.a_drain_alone_is_not_an_arrival FAILED:
  a full drain with nothing arriving moved the read number from 1048580 to 4;
  only an arrival may move it
net.the_read_number_never_goes_backwards FAILED:
  step 1 (read 1024, queued 3072) took the read number from 65540 down to 49156
```

Restored, all three are `OK` and the boot's own line moves from `42 passed, 8
failed` to `45 passed, 5 failed` (the five are the probe machine's absent
devices, not this change). The gate's own run: x86_64 `mpos-kunit 50 passed, 0
failed`, aarch64 `49 passed, 0 failed` - three more than the 47/46 before it.

## §3.47 A descriptor table was closed at the reap, not at the exit, so a zombie held a pipe open (item 361)

`cargo new hello` created its project and then never returned. The parent `cargo`
sat in

```text
poll([{fd=4, events=POLLIN}, {fd=6, events=POLLIN}], 2, -1)
```

with a timeout of `0xffffffffffffffff` - no deadline, so only the pipes could end
it - while the `rustfmt` child it had spawned was already a **zombie**
(`state=Z`). The zombie's `fd 1` and `fd 2` still pointed at `pipe:[542]` and
`pipe:[543]`, which are the two pipes cargo was waiting to see close: `writers`
never reached zero, `poll_hup()` stayed false, and the wait had no reason to end.
`Ctrl+C` reached the parent (it was not frozen - it was parked correctly), which
is what said the fault was the *condition*, not the park.

Linux closes a process's descriptors in `do_exit` -> `exit_files`, which is
**before** the task becomes a zombie; the reap only frees the slot and the exit
status. So "the pipe's write end is gone" is true the moment the last thread
leaves, and a reader waiting for `POLLHUP` must be told then. This kernel did it
in `Table::release_exited`, gated on

```text
if Arc::strong_count(&task.fds) == 1 {
```

**The gate asked the wrong question.** `Arc<FdTable>` is cloned for *reading* as
well as for *owning*: `current_fds()` clones the table to look one descriptor up,
and `fds_of` and `pidfd_fd_table` hand one out for `kcmp` and `pidfd_getfd`. Such
a clone says nothing about who owns the table, so a table with **no task naming
it** can be over-counted indefinitely. And because `released = true` is set
unconditionally just above the gate, there was no second attempt: one failed test
leaked the table for the rest of the boot.

**The instrument that named it.** A `heartbeat` build printing the release
candidates' counts caught the exact shape:

```text
gone slot 12 exe=/usr/bin/rustfmt released=false retired=false fds=3 strong=2 sharers=0
```

`sharers=0` - no live task named the table - while `strong=2` refused it. The
extra `Arc` was made **before** `exit()` was entered (an `exitentry` print at the
top of `exit()` already read `strong=2`), which ruled out the exit path itself and
pointed at a stack local that lives across a park.

**Two shapes put the count above one, both deterministic** and both pinned by
`t-exit-files`:

* **A thread group.** `clone(CLONE_FILES)` - what every libc's `pthread_create`
  asks for - makes two tasks name one table (`Arc::clone` in `spawn_copy` and in
  the thread shape of `spawn`). Both are marked exited by the same `exit_group`
  and both `Arc`s are task slots, so the count is two with **no** task naming it.
  This is the shape a threaded program produces every time it ends.
* **A clone that never unwinds.** `epoll_wait` binds `current_fds()` to a local
  that lives across its park; a task killed by a fatal signal while parked leaves
  through `die_of_fatal_signal`'s `-> !` path, so the frame is abandoned and the
  `Arc`'s destructor never runs. The table is over-counted for the rest of the
  boot. A `SIGALRM` from the task's own `alarm(2)` is the simplest way to die
  inside that park.

**The fix** asks the question that was meant: does any **live** task still name
this table? A pre-pass over the due slots **counts** the *running* tasks whose
`Arc::as_ptr` matches (`!cand.exited` - a member already on its way out is not a
user, and of a `CLONE_FILES` group the last one out is the one that closes the
table; counting the others would make every member skip). The gate is then

```text
let last_user = share_count == 0
    && Arc::as_ptr(&task.fds) != Arc::as_ptr(&crate::vfs::file::kernel_fds());
```

**It is a counter and not a bitmask, and the first draft was a bitmask.**
`MAX_TASKS` is 256 (`src/sched/runtime/task.rs:43`), so a `u64` word per slot
(`mask |= 1u64 << other`) wraps at slot 64 and makes two different tables look
like one - the exact class of aliasing this whole change exists to end. The
counter is also what the lint wanted: the bitmask's `let mut mask = 0u64;` in a
loop had opened `clippy::slow_vector_initialization`'s neighbour, and the `Vec`
initialised through `alloc::vec![0; n]` is the shape that does not.

Linux asks this of `files->count`, which only a `task_struct` holds, and its
`atomic_dec_and_test` is true for the last one; this is that count. The kernel's
own table is refused **by name** now rather than by count - every kernel task
starts on it, and emptying it would close the console out from under all the
others. That refusal used to fall out of the static's own reference happening to
keep the `Arc` count above one, which is a rule enforced by accident.

**Machine counterfactual, decisive.** The same installed image, the same program
(`t-exit-files`, statically linked against musl), two kernels
differing only in this gate:

| | unfixed | fixed |
|---|---|---|
| `a thread group's exit closes the descriptors it held` | **FAIL** | ok |
| `a task killed inside a park still closes its descriptors` | **FAIL** | ok |
| verdict | `FAILED` | `PASS` |

and the original report, `cargo new hello`, returns.

**Why the pin is a `t-*` program and not a host test.** The `Table` and the
runtime modules are `#[cfg(target_os = "none")]` only; a `#[cfg(test)]` module
there would never run (the trap `xtask`'s dead-host-test check exists to catch),
and the host has no fd-table release path to construct one on. The claim is about
what a *process exit* does to another process's `poll`, which needs two real
processes - so the pin forks. Both children are deliberately **not** reaped
before their claim is made, so "closed at exit" and "closed at reap" cannot be
confused; the reaping is a separate later claim.

## §3.48 An open description did not hold its number, so a write after `rename` was `ESTALE` (item 365)

`cargo r` in a fresh `cargo new hello` failed:

```text
error: failed to write file /root/hello/target/debug/incremental/hello-1rvtu4ewy68z4/
s-hojxrxsw0s-0mon9dc-working/dep-graph.part.bin: Stale file handle (os error 116)
```

`ESTALE` is `errno` 116, and this driver has exactly one producer of it:
`Ext4Ino::data()` refuses a handle whose `(ino, generation)` no longer names the
live incarnation. `generation` moves in exactly one place - `Core::alloc_inode`
via `bump_generation` - so an `ESTALE` on a write **necessarily** means the
number was freed and handed out again between the `open` and the write.

That is a shape Linux does not have, and the reason is the orphan list. When a
file's last name goes, `ext4_unlink` does not free the inode if `i_count > 0`: it
puts the inode on the superblock's orphan list, `ext4_orphan_add`, and
`ext4_free_inode` waits for the last open description to close. Measured on this
host, real ext4 (`p.c`): a victim `ino=4855984`, opened,
then `unlink`ed, was **not** handed out through 5000 subsequent `create`s, and the
descriptor still read its 4 bytes and wrote 10 more with `errno=0`.

This driver had the machinery and only half of it wired. `pin_number`/
`unpin_number` counted holders, `mark_orphaned` noted a number whose last name
went while it was still held, `drain_ready` freed it from a task-context
allocator call - and the **only** caller of `pin_number` was `mmap`
(`Ext4Ino::pin_mapping`, now `hold_number`), through `FilePages`. An open
descriptor held nothing. `docs/uapi/05-work-list.md` item 185 admitted the gap in
as many words: "An ext4 orphan list keeps the number from being recycled while a
description is open ... mpos never built the open-descriptor half".

The gap is reachable through `rename`, because `renameat2` is a copy and a delete
here, not an atomic primitive: `claim_name!` in `src/syscall/linux/fs/file.rs`
`unlink`s the destination and re-`create`s it, and the file body is copied in
64 KiB chunks. Cargo's incremental writer does exactly that -
`dep-graph.part.bin` written, renamed over `dep-graph.bin`, the next part file
written in the same directory - so the number it had just released came straight
back, and the next write through the descriptor it still held was `ESTALE`.

### The fix

A description is the unit `i_count` counts, so the claim belongs on `File`:
`File::new` calls `inode.hold_number()`, and a new `impl Drop for File` calls
`release_number()`. That is `dup`/`fork`-correct without extra work, because a
duplicated descriptor shares the whole `Arc<File>` - five descriptors on one file
hold the number once, and a second `open` of the same file is a second
description, which holds it twice. `pin_number`/`unpin_number` were already a
**counter**, so the first of two holders releasing does not unpin the second.

`rmdir` was fixed to match `unlink`: it freed the child unconditionally, and a
directory can be held too (`open(O_DIRECTORY)`, a working directory).

`link` had to learn the other half. A number whose last name went while a
description held it is in `orphaned`; giving it a name back has to cancel that
(`unnote_orphaned`, Linux's `ext4_orphan_del` in `ext4_link`), or the last
holder's `Drop` frees an inode a directory entry still names, and the next
`create` hands the number to a second file while the entry keeps pointing at the
first. This case was reachable before through `mmap`; making descriptors hold
numbers widened it to `linkat(AT_EMPTY_PATH)`, which is how `apk` links in a file
it wrote through `O_TMPFILE` (`t-link`'s subject).

### Pins, each with its counterfactual

Three host tests in `src/vfs/ext4/mod.rs`, each measured red on the unfixed code:

- `an_open_descriptor_keeps_its_number_out_of_the_allocator` - with `File::new`'s
  `hold_number()` removed, the first of eight `create`s answers the held number
  (`left: 11, right: 11`).
- `an_unlinked_file_keeps_its_bytes_while_a_description_holds_it` - the file is
  readable **and writable** through a description after its name went.
- `a_relinked_number_is_not_freed_when_its_holder_goes` - with
  `unnote_orphaned` removed, a live name's number is handed to a second file
  (`left: 11, right: 11`).

Two existing tests changed rather than being worked around, and the reason is
worth recording: `a_recycled_inode_number_refuses_the_old_handle` and
`an_unlinked_file_keeps_its_bytes_while_the_number_is_its_own` both asserted that
a **bare** `Arc<dyn Inode>` keeps reading its bytes after `unlink`. A bare handle
is a host-test shape with no Linux analogue - nothing counts it - so under the
correct rule it is a freed inode and reads 0. The first test's real subject is
the generation gate (nothing holds the number, so it is recycled at once, which
is why it is now documented as the gate's test); the second was renamed to
`..._while_a_description_holds_it` and holds a real description, which is the
contract that matters.

## §3.49 A released inode left its record claiming its blocks, so e2fsck found duplicate blocks (item 366)

The same guest image failed a filesystem check: `e2fsck -fn` exit **12**,
`Filesystem state: not clean with errors`, **26 inodes sharing blocks** in two
groups (`build/e2fsck-full.log`). Group B is the legible one: live `/root/hello`
(inode 1416) and a dead twin (1495) both named block 97638; `icheck` showed the
block belongs to 1416, and `dd` of it showed a valid directory block - hello's
own content. The twin's record said `Type: directory, Size 4096, Links: 2,
EXTENTS (0):97638, dtime 0`.

The cause is `free_inode`, which freed the blocks, cleared the bitmap bit and
wrote **nothing**. Freeing a block tells the allocator it may hand it out again;
it does not tell the inode record, which still carried `i_size`, `i_links_count`
and every block pointer. So the next owner legitimately claimed the block while a
record nothing could reach still claimed it too, and a check walks the **inode
table**, not the reachable tree.

Linux's `ext4_free_inode` writes the record, measured here on real ext4
(`freeino`, `debugfs stat` plus a raw 128-byte read via `dd` before
and after `unlink`, inode 4855994): `i_size` 5000 -> 0, `i_links_count` 1 -> 0,
`i_blocks` 10 -> 0, the extent tree zeroed (`eh_entries` -> 0), `i_dtime` stamped
with the release; mode (`0x81a4`), uid/gid, flags and `atime`/`mtime` **kept**.
It is not a memset - a check still names the record by its mode and times.

`free_inode` now writes that shape: `size`, `links`, `blocks` and all fifteen
`block[]` words zeroed, `dtime = now()`, the rest preserved, and `write_inode`
re-runs `inode_csum` over the changed bytes. `i_dtime` also became a field of
`InodeData` rather than a word the parser skipped: `store` rewrites all 112
parsed bytes on every metadata edit, so a field the struct does not carry is one
every write **erases** - which is why live inodes answered `dtime 0` too, one of
e2fsck's other complaints.

Pin: `a_released_inode_stops_claiming_its_blocks`, which reads the raw on-disk
words through `inode_word` and asserts size/blocks/links/block-array all zero,
`dtime` non-zero, and mode/atime unchanged. Counterfactual: with the write
removed, `i_size` is still 4096.

### The two defects were independent

Worth stating because the symptoms arrived together: the duplicate blocks were
**not** the `ESTALE` cause. Blocks were legitimately reallocated (the stale record
was unreachable), and `ESTALE` came from the generation gate alone. Each was
measured and fixed on its own.

## §3.50 The ext4 format is a crate, and the crate is what a tool can use (item 367)

Twelve thousand lines of ext4 sat in `src/vfs/ext4/`, and most of them had
nothing to do with the kernel. Measured before the split: of twelve modules,
**nine named no `crate::` path at all** - `alloc csum dirent dx extent hash
inode mapping super util` were `use super::*` and nothing else - and of those
nine, six needed no `Core`: `csum dir_* extent hash superblock inode util`
parsed and wrote bytes and asked for nothing.

That is the shape a leaf crate is for, and this tree already had the rule
(`crates/` = downward-only, host-testable). What it did not have was the split,
and the cost was visible in the test count: those 47 tests ran inside the
kernel's `#[cfg(test)]` module, where nothing but `cargo test -p mpos` could
reach them, and a fuzz target had to go through a mount to feed a parser.

### What moved and what stayed

**Moved** (`mpos-ext4`, 2,246 lines before documentation):

| Module | Subject |
|---|---|
| `superblock` | the superblock, its feature negotiation and group descriptors |
| `inode` | one record: parse, store, classify from `i_mode` |
| `extent` | the run list a modern inode maps its blocks with |
| `dirent` | the entry list inside a directory block |
| `hash` | the half-MD4 directory hash |
| `csum` | crc32c and the metadata seed |
| `util` | little-endian words at an offset |

**Stayed**: `mod.rs`, `cache.rs`, `alloc.rs`, `dir.rs`, `dx.rs`, `mapping.rs` -
the driver. Every one of those needs a device, a lock, a block cache or a
scheduler, and the line is exactly that: *a format reads and writes bytes; a
driver decides which bytes are live*.

`super.rs` became `superblock.rs` in the crate because `super` is a Rust
keyword and a `mod` declaration cannot bind it - the kernel had been reaching
the file through `#[path = "super.rs"] mod super_block;`, and a published crate
does not get to keep a name that only works behind an attribute.

### The two judgement calls

**The clock became a parameter.** [`InodeData::store`] writes `atime`/`ctime`/
`mtime`/`dtime`, so something must supply them - and the old code did it with
`#[cfg(target_os = "none")]`/`#[cfg(not(...))]` pairs calling
`hal::boot_epoch()` on the machine and a test counter on the host. A `static`
clock in a library is a decision its dependents cannot override, and a `#[cfg]`
on the *target OS* inside a format crate is the crate knowing something it
should not. It is now `Clock` - a plain function pointer, because there is
nothing to be generic about - and the kernel passes its own `now()`.

**`NodeKind` was not shared.** An inode's `i_mode` type bits *do*
classify it, so the crate has its own four-variant `NodeKind`. The VFS's is a
different enum: it carries a `Socket`, a `BlockDev` and an inline anon fd, none
of which `i_mode` describes. A `From` impl would claim the conversion is total
and obvious when it is neither, so the driver has a named `vfs_kind()` whose
`Other` arm states what this volume can and cannot produce.

### The pins

- **47 unit tests moved with the code** and still pass (the kernel's suite went
  866 → 819, which is exactly 47 - a split that loses a test shows up as a
  count, not as a silence).
- **A doctest**, which is new: the crate's front page example builds a minimal
  superblock and reads its block size, so a published page that no longer
  compiles fails `cargo test`.
- **`#![deny(missing_docs)]`**: 67 public items had no doc comment. All 67
  have one now, which is what "publishable" costs and what it buys - `cargo doc`
  produces a page a stranger can read rather than a wall of bare names.
- **`fuzz/Cargo.toml` depends on the crate directly**, so a future target can
  feed the parsers without a mount in front of them.

The kernel is one caller and the crate boundary is invisible behind
re-exports (`crate::vfs::ext4::InodeData` still resolves), so no kernel change
followed from the move beyond the bridge above.

## §3.51 ext4 keeps a device node's number, in both encodings (item 372)

The ext4 half of `mknod` used to refuse a device node outright: `InodeData`
carried no `i_rdev`, so the driver answered `EOPNOTSUPP` rather than write a
number it had nowhere to put. That was an honest refusal, but it left the
second machine's ext4 root unable to hold a `/dev`-shaped tree, and a whiteout
on it was `EOPNOTSUPP` for the same reason.

**Measured first, not guessed** (`build/rdev-probe`, a real `mke2fs -t ext4`
image read back with `debugfs -R stat` and raw bytes at the inode's `i_block`;
the rows are also in `docs/notes/probes/probe_mknod_rdev.c` against Linux
7.2.11): ext4 stores `i_rdev` in two shapes, selected by whether the pair fits
in the old form's eight-plus-eight bits.

| node | `i_block[0]` | `i_block[1]` | Linux reads back |
|---|---|---|---|
| `c 1 3` | `0x0103` | `0` | `1:3` (old encoding) |
| `b 8 1` | `0x0801` | `0` | `8:1` (old encoding) |
| `c 136 300` | `0` | `0x0010882c` | `136:300` (new encoding) |
| `c 4095 1048575` | `0` | `0xffffffff` | the whole field |

A reader that used only the first word answered `136:44` for the pts and
`0:0` for the wide node — *other devices* — which is why both words are
decoded, not one word with a bit test. `S_IFBLK` was also misclassified: the
format's `kind()` folded it into the same `Other` as a character device, so a
block node presented as a character one. `vfs_kind` now reads the mode's type
bits beside the format enum and separates the two.

**What landed:** `InodeData` carries `rdev: Option<(u32, u32)>`, decoded from
the two words on parse and written back in the chosen encoding on store; the
parsed `block[]` is zero in those two slots so a metadata rewrite cannot turn
a device's number into a block pointer. `new_inode` takes the pair and stamps
the right `i_mode`, `create` accepts `CharDev`/`BlockDev` with a number, and
`Ext4Ino::rdev()` answers it. The three crate-level tests pin the exact words
against the measured rows (including the counterfactual that a regular file's
first pointer is *not* a number), and one driver test creates four nodes,
reads them back, remounts, and reads them from the disk again.

**Pins:** `t-mknod` gained a section that makes its device nodes on `/`
rather than `/tmp` — ramfs on the first machine, ext4 on the second — and
asserts the number and the kind for the old char, the wide char and the old
block pair. On the pre-fix ext4 all three fail at the door; on the pre-fix
ramfs they pass, which is why the path is the discriminator.

**Gate:** `build/gate-rdev2.log` exit 0 — stage 1 **1420 tests, 0 failed** (up
four: three format tests, one driver test); x86_64 `pass=362 fail=0` with kunit
50/0; aarch64 `pass=356 fail=0` with kunit 49/0; clippy within the ratchet,
`fmt --check` clean in both workspaces.

**Still named:** this gives a device node a *number*, not a driver behind it —
opening one with no device registered still answers `ENXIO` (§15.87). The
format still refuses external-journal, encrypted, casefold, verity, bigalloc
and inline-data volumes, has no journal/xattrs of its own, and maintains an
htree no deeper than one intermediate level: `i_rdev` closes one named gap,
not the filesystem.

## §3.52 The ext4 in-inode xattr layout, measured before wiring it (2026-11-28)

The next named ext4 gap after §3.51 is extended attributes: this kernel's
`Inode` trait answers `xattr_vault()` with an in-memory `Vault`, which is the
right store for ramfs but cannot persist an attribute on a disk. Ext4 keeps
small attributes in the inode's extra area, so the two questions that must be
answered before any trait changes are *where* the bytes go and *what* a value
read back looks like. Both are measured here, not derived from a header.

**Instrument:** `docs/notes/probes/probe-ext4-xattr.sh` makes an 8 MiB
`mke2fs -t ext4 -b 1024 -I 256` image, sets one `user.test=hello` with
`setfattr`, and decodes inode 12's extra area straight off the disk. Its output
on this host (e2fsprogs 1.47.4):

```
i_extra_isize=32 h_magic=0xea020000
entry: name_len=4 name_index=1 value_offs=0x54 value_size=5
name=b'test' value=b'hello'
```

The raw words matter more than the summary. At inode offset 128 sits
`i_extra_isize=32`; the xattr area starts at `128+32=160` with the four-byte
magic `02 ea 00 00`. The first `ext4_xattr_entry` is sixteen bytes of
`name_len`, `name_index`, `e_value_offs`, `e_value_block`, `e_value_size`, a
hash word, then the padded name; here `4 / 1 / 0x54 / 0 / 5`, name `test`. The
value is *not* stored after the entry: it lives near the tail of the 256-byte
inode, at `entry_start + e_value_offs = 164 + 84 = 248`, where the five bytes
`hello` are. In-inode values are packed from the end backwards, which is why
an implementation cannot append and must recompute the offset on every set.
`name_index=1` is `user.*`, the namespace this kernel serves; the magic and the
value's placement are the part a driver has to get byte-exact for a Linux mount
to see the same attribute.

**What this measurement decides, and what it does not.** It rules out the
obvious shortcut: a persistent ext4 xattr store cannot borrow ramfs's `Vault`
interface (`get`/`set` over an in-memory map), because the value's offset moves
with the inode's tail and every edit must rewrite the record and its checksum
in one block update. The `Inode` trait's `xattr_vault() -> Option<&Vault>`
therefore has to become a by-value interface for a disk-backed filesystem, and
that change crosses `vfs`, `syscall/linux/fs/file.rs`, `ramfs` and `ext4` — a
module-graph change that `docs/ARCHITECTURE.md` must record first (AGENTS.md
§3 rule 5). It also has to keep the generic layer's answers (the name
vocabulary, the two size probes, the flags' existence rules) unchanged: those
were measured in §3.15 and are not ext4's to redefine.

**Still open, named rather than approximated:** no persistent `Vault`
implementation exists yet, so ext4 still answers `EOPNOTSUPP` to every xattr
call; the in-inode *external* form (a value too large for the extra area, an
xattr block with its own magic and refcount), the `metadata_csum` interaction
(the inode checksum covers the extra area), and the trait redesign are all
work this measurement sets up but does not perform. This section is the
design record that lets that work start without guessing the bytes.

### §3.52a And the store that writes it (item 373)

The measurement in §3.52 is now a working store. The one-interface change it
called for landed first: `Inode::xattr_vault() -> Option<&Vault>` became
`Inode::xattr_store() -> Option<XattrStore>`, an enum over the in-memory `Vault`
(ramfs, tmpfs) and a disk-backed `XattrOps` (ext4). Both halves answer the same
four operations, so `syscall/linux/fs/file.rs` still applies the generic name,
flag and kind rules once and never branches on filesystem; the design boundary
was recorded in `docs/ARCHITECTURE.md` §3 before the code moved.

The format work sits in the new `crates/ext4::xattr`: a reader that walks the
measured magic and 16-byte entries, and a writer that re-packs values from the
inode's tail (a set cannot append) and refuses when they no longer fit. The
driver's `Ext4Xattrs` re-reads the whole record on every operation and writes it
back in one `edit_inode_xattrs` block update that recomputes the inode checksum
from the resulting bytes — the reason a borrowed heap `Vault` could never
serve a disk inode. `i_extra_isize` is claimed on the first set the way Linux
claims a 256-byte inode's 32-byte extra area.

**Pins.** Five format tests pin the measured record and the writer's
round-trip, including a refused oversized value. One driver test sets, probes,
buffers, lists, removes and then remounts — a store that only kept bytes in
memory answers `ENODATA` after the remount. `t-xattr` gained a section whose
fixture lives at `/` rather than `/tmp`: ramfs on the first sweep, ext4 on the
second, so the pre-fix ext4 reddens while everything else stays green.

**Counterfactual.** Before the store, every ext4 xattr call answered
`EOPNOTSUPP`; the new `/`-rooted claims fail there with `EOPNOTSUPP` on set and
`ENODATA` on get. The remount test fails a memory-only implementation.

**Gate:** `build/gate-xattr4.log` exit 0 — stage 1 **1427 tests, 0 failed**;
x86_64 `pass=362 fail=0`, kunit 50/0; aarch64 `pass=356 fail=0`, kunit 49/0;
clippy within the ratchet, depgraph 8/8, both fmt workspaces clean.

**Named, not approximated:** values too large for the inode's extra area
answered `ENOSPC` until §3.52b wrote the external block (and its checksum and
entry hashes); the journal, deep htree, encryption, casefold, verity,
bigalloc and compression gaps from item 372 stand unchanged.

### §3.52b The external xattr block, and the base a value is stored against
(item 374)

A value that no longer fits the inode's extra area has one more place to live:
a block of its own, named by `i_file_acl` (inode offset 104, high half at 118 -
one word past `INODE_PARSED = 112`, so it survives a record rewrite only if the
record carries it). The instrument is
`docs/notes/probes/probe-ext4-xattr.sh`, rewritten to need **no root, no loop
device and no mount**: `mke2fs` makes the image, `debugfs -w -R "write ..."` and
`-R "ea_set -f ..."` put the file and attribute on it, and a python helper walks
superblock -> group descriptor -> inode table to print the bytes. Section A
measures the in-inode area, B the block, C a 128-byte inode, D referees all
three with `e2fsck -fn`, and the optional second argument referees an image the
kernel driver wrote.

**The base was wrong, and the probe found it.** `e_value_offs` in an inode is
relative to `IFIRST` - the first entry, `128 + i_extra_isize + 4` - **not** to
the entry's own start. Measured on an 8 MiB, 256-byte-inode image with
`user.hello=hello` and `user.second=longervalue`: `i_extra_isize=32`,
`h_magic=0xea020000`, IFIRST=164; entry@164 (`hello`, len 5) has
`value_offs=0x54` and its value is at `164+0x54=248`; entry@188 (`second`,
len 6) has `value_offs=0x48` and its value is at `164+0x48=236` - while
`188+0x48=260` is past the 256-byte record, i.e. empty. The pre-fix reader and
writer both used the entry base, so the store round-tripped its own bytes and
decoded a real `debugfs`-written inode wrongly from the second entry onward; a
round-trip test alone could never have caught it. That is why the pin is a
**measured record** (two entries, the measured `0x54`/`0x48` and the bytes each
base resolves to), not a round trip.

**The block.** 1024-byte block, measured on a 16 MiB image whose 300-byte
`user.big` was written by `debugfs`: header is 32 bytes - magic `0xea020000`@0,
`h_refcount`@4=1, `h_blocks`@8=1, `h_hash`@12=0, `h_checksum`@16, three
reserved words after it; entries begin at 32 with the same 16-byte
`ext4_xattr_entry` and a four-zero-byte terminator; values are packed from the
**end of the block backwards** in 4-byte-rounded slots, and `e_value_offs` is
relative to **offset 0 of the block** (measured: the 300-byte value at 724,
`0x2d4`, in a 1024-byte block). So the same field has two bases, and which one
applies is decided by whether the entry sits in an inode or in a block - a
constant in neither.

**Two integrity fields the Linux read path ignores and `e2fsck` does not.**
- `h_checksum` is a block checksum with **the block number as a 64-bit LE
  value** in the seed: `crc32c(crc32c(csum_seed, block_nr_u64), block)` over
  the whole block with `h_checksum` zeroed (then restored), where `csum_seed`
  is `s_checksum_seed` (sb+624) or `crc32c_of(uuid)`. Measured: seed
  `0x730e2250`, block 1173 -> `0x6d3e2ee6`, which the probe reproduces. A
  32-bit block number does not match - the field is the `ext4_fsblk_t` width,
  not the on-disk u32.
- `e_hash`: an in-inode entry may carry 0 (what `debugfs` writes and `e2fsck`
  accepts), but in an **external block** `e2fsck -fn` rejects a zero - our
  first driver-written image read perfectly through `debugfs` and still failed
  the referee with `Inode 12 中的扩展属性含有一个无效的 hash (0)`. `debugfs`-
  written control blocks carry `0x41204141` for a 100-byte value of `'A'` and
  `0x62` for a 30-word value of `'B'`. No searched formula matched, so the
  answer came out of the library: `ext2fs_ext_attr_hash_entry` at `0x1e1d0` of
  `/usr/lib/libext2fs.so` is `h = rol(h,5) ^ name_byte` for each of
  `e_name_len` unsigned bytes, then `h = rol(h,16) ^ word` for each LE u32 of
  the value (the tail zero-padded; and it returns the name-only hash when the
  entry names an inode block). `ext2fs_ext_attr_block_rehash` at `0x1e2e0`
  folds `h_hash = rol(h_hash,16) ^ e_hash` but stores 0 the moment any entry's
  hash is 0 - which is why a refcount-1 block leaves `h_hash` 0. Arithmetic
  check: `rol16(0x61) ^ 0x41414141 = 0x41204141`; the 30 even `'B'` words
  rotate back to `0x62`.

**128-byte inodes.** The smallest inode has no `i_extra_isize` field at all,
and its checksum is the **low half only** (`i_checksum_lo`@124): bytes 130..132
of the record are the next inode's checksum. The inode checksum helper now
guards on `rec.len() >= 130` before touching the high half, the extra-isize
claim is guarded by `len > 128`, and the same guard protects the high-half
restore. Such an inode can still carry `user.*`: the store fits nothing in it,
so every attribute goes to one block - measured on a `-I 128` image, both
`user.big` (300) and `user.small` (2) in block 661, `e2fsck -fn` clean.

**Accounting.** `i_blocks`@28 counts filesystem blocks in 512-byte sectors; the
external block is part of the file. Allocating it adds
`block_size / 512` sectors, and moving the attributes back into the inode
subtracts that many and frees the block **after** the inode edit, so a crash
between the two leaves a leaked block, never a stale `i_file_acl`.

**Pins.** `crates/ext4/src/xattr.rs`: the measured in-inode record (the
`0x54`/`0x48` claim above), an external-block round trip that also pins both
measured `e_hash` values, a store too large for one block refused, and an
entry naming an inode block not decoded as bytes. `crates/ext4/src/csum.rs`: a
rebuild of the measured block reproducing `0xacd7c138` for the probe-B vector.
Driver: `an_attribute_too_large_for_the_inode_moves_to_a_block_and_survives_remount`
(checks `file_acl != 0`, a second in-inode attribute joining the block, and
shrinking freeing it - then remounts), plus two env-gated tests that take a
real `mke2fs` image: the reader against a `debugfs`-written one, and the writer
whose output `e2fsck -fn` and `debugfs ea_list`/`ea_get` referee. `t-xattr`'s
`/`-rooted section now sets a 300-byte `user.big` (external block on ext4,
`Vault` on ramfs), and on an ext4 root - decided by `statfs`'s magic, 0xEF53 -
claims a 60000-byte `user.huge` is `ENOSPC` and reads `ENODATA`, while the
in-memory root keeps it.

**Gate** `build/gate-xattr6.log` exit 0 (run with `TMPDIR` inside the
workspace: the aarch64 sweep medium's QEMU `snapshot=on` overlay defaults to
this sandbox's read-only `/var/tmp`): stage 1 **1435** host tests, 0 failed
(56.05 s); x86_64 `pass=362 fail=0` with `mpos-kunit 50 passed, 0 failed`;
aarch64 `pass=356 fail=0` with `mpos-kunit 49 passed, 0 failed` (that arm ends
on `=== END` rather than the debug exit); lint ratcheted, dependency graph
unmoved, formatting clean in both workspaces, fuzz workspace 23 targets built;
`t-xattr` green on both arms, its ext4-root branch running the external-block
and `ENOSPC` claims where only ramfs served before.

**Counterfactual.** Before this item a 300-byte set was `ENOSPC`, so the driver
test and the `t-xattr` ext4 branch redden; the measured-record pin reddens a
reader that uses the entry base (second value comes back empty); a zero
`e_hash` passes `debugfs` and reddens `e2fsck`; the 128-byte-inode cases
previously wrote the high checksum into the neighbouring record.

**Named, not approximated:** an attribute set that does not fit **one** block
answers `ENOSPC` - and that is Linux's own answer, not a shortcut:
`h_blocks > 1` is not a valid format (§3.52e). Large values stored in a hidden
inode were `ENOSPC` here when this section was written and landed in item 375
(§3.52c); a shared block (`h_refcount > 1`) is read (the reader ignores
`h_hash`, only a writer must respect the count) and released by its count in
item 376 (§3.52d). The two block updates (block bytes, then the inode) are not
journaled; the journal, deep htree, encryption, casefold, verity, bigalloc and
compression gaps from item 372 stand unchanged.

### §3.52c  An ext4 attribute larger than a block lives in an inode of its own

**Measured, and the instrument.** `debugfs` cannot produce this shape: its
`ea_set` truncates a 60000-byte value to one block whatever the features say.
The reference library can, and a two-dozen-line C program over
`ext2fs_xattr_set` is the instrument the probe script compiles
(`docs/notes/probes/probe-ext4-xattr.sh`, section F): on a 32 MiB
`mke2fs -b 1024 -I 256 -O ^has_journal,ea_inode` image with a file at inode
12, setting `user.huge` to 60000 bytes of 0x5a stores the value outside the
inode. `libext2fs` externalizes when the value does not fit the block's
remaining room, not at `block_size`: measured, 1000 bytes (block 1024, whose
32-byte header and entry leave about 972) got a hidden inode, while 601 and
300 stayed inline.

**The parent's record.** `i_file_acl` is 0 and `i_blocks`@28 counts the file's
own data plus the hidden inode's sectors - measured 2 for a 3-byte file plus
118 for the hidden inode's 59 1 KiB blocks = 120, and `e2fsck -fn`'s only
complaint about the library's image was exactly that (`Inode 12 的 i_blocks 为
2，应为 120`). The entry at IFIRST+4 carries `name_len=4`, `name_index=1`,
`e_value_offs=0`, `e_value_inum=13`, `e_value_size=60000` and a nonzero
`e_hash`.

**The hidden inode.** Mode `0100600`, flags `0x00280000` (`EXT4_EA_INODE_FL`
`0x00200000` | `EXT4_EXTENTS_FL` `0x00080000`), size = value length, links 1,
the data itself in extents, and three words that are the format's:
`i_atime`@8 is the value's CRC-32C (`crc32c(csum_seed, value)`, the raw
streaming primitive), `i_ctime`@12 is 0, and `i_version`@36 is 1 (the
format's refcount word; `ext2fs_get_ea_inode_ref` reads it with the high half
of `i_ctime`). The inode is unshared: one value, one inode, refcount 1.

**The entry's hash.** For an entry that names an inode the hash is the name
fold (`rol5` per byte, xor) then one value step of `rol16 ^ inode hash`, i.e.
`rol16(name_hash) ^ crc32c(seed, value)`. Disassembling
`ext2fs_ext_attr_hash_entry3`@0x1fc50 in `libext2fs.so` confirms it reads the
inode's `i_atime` (via `ext2fs_get_ea_inode_hash`, which is
`mov 0x8(%rdi),%eax`) rather than hashing bytes. Measured vectors: seed
`0x05a0b900` over 60000 bytes of `0x5a` -> `0x7986f58c` (the stored atime),
seed `0x0f9d2ab7` over 1000 bytes of `0x5a` -> `0x7714d392`; a stored entry
for name `huge` reading `0x6df90198` is `rol16(0x0035d885) ^ 0xb57c01ad`,
where `0x0035d885` is the name fold and `0xb57c01ad` the inode's atime.
In-inode entries stay at hash 0 (what `debugfs` writes and `e2fsck` accepts);
only external-block entries and inode-backed entries carry one.

**The checksum, once more.** The hidden inode's own checksum is the ordinary
inode checksum: the measured patch script recomputed the raw `crc32c` chain
(two little-endian words, then the record with bytes 124..126 and 130..132
zeroed) and turned the library image's accounting complaint into
`e2fsck -fn: clean`; the same chain under an inverted/framed CRC was the one
reading `e2fsck` rejected (`inode 校验和与 inode 不符`).

**Implementation.** `crates/ext4::csum::ea_inode_hash`, and in
`crates/ext4::xattr` an `Attr` that is either inline bytes or
`inode: Some(n)` + `value_len` + the carried hash, with `entry_hash_for_inode`
and header-only entries in both stores. `Core::create_ea_inode` allocates an
inode, initializes its extent root the way `dir.rs::new_inode` does (a zeroed
root is corrupt, not empty), writes the value through the ordinary data path,
then stamps atime/ctime/version in one record update; `read_ea_inode` reads
through the inode handle - whose read moves no timestamps, so the hash
survives - and verifies the stored CRC; `store_xattrs` externalizes a value
only when it cannot stay in the inode's area or in one block, reuses an inum
entry whose length and hash still match, nets the parent's `i_blocks` in the
same record edit that sets or clears `i_file_acl`, and frees a hidden inode
only after the parent's record is safe. On a volume without `ea_inode` an
oversized set is still honestly `ENOSPC`; the guest's own root image is built
without the feature (`^has_journal,^metadata_csum` plus mkfs' default set,
measured with `dumpe2fs -h`), which is why `t-xattr`'s ext4-root branch keeps
claiming `ENOSPC` for 60000 bytes.

**Pins.** `crates/ext4/src/xattr.rs`: the two measured hash vectors, the
measured inum entry decoded as a reference, an inode-backed entry
round-tripping through a record, and one sharing a block with an inline value.
Driver: `a_value_no_block_holds_lives_in_a_hidden_inode_and_moves_back` - a
2000-byte value becomes a hidden inode and charges the parent 4 sectors, a
300-byte value joins it in an external block, a remount reads both, shrinking
frees the inode and decays the parent, and removing the block value returns
the rest; the fixture's superblock advertises `ea_inode`. Env-gated, against
real images: the reader on the library's 60000-byte image, and the writer on a
fresh `-O ea_inode` image refereed by `e2fsck -fn` and `debugfs ea_get` (2055
bytes byte-exact, `File ACL: 0`, `Blockcount: 6`, hidden inode `0600` /
`0x280000` / `Version 1` / atime the CRC). Probe script section F is the
measurement these numbers come from.

**Gate** `build/gate-xattr8.log` exit 0: stage 1 1441/0 (56.8 s), x86_64
`pass=362 fail=0` (kunit 50/0), aarch64 `pass=356 fail=0` (kunit 49/0, ended on
`=== END`), clippy within ratchet (every arm recorded, none grown), depgraph
unmoved, both fmt workspaces clean, fuzz 23 targets built (11 corpus, 12 smoke).
The aarch64 arm needs `TMPDIR` in the tree: its sweep medium's `snapshot=on`
overlay otherwise hits the read-only `/var/tmp` of this sandbox.

**Counterfactual.** Without externalization a 2000-byte set is `ENOSPC`;
without the parent accounting `e2fsck` reddens with the measured
`i_blocks ... should be 120`; a zeroed extent root on the hidden inode makes
its first write `Corrupt` (this was the first failing driver test); an
inverted CRC fails the `e2fsck` referee.

**Named, not approximated.** Shared EA inodes and `h_refcount > 1` (one value
reference-counted from several inodes) are not written: every large value gets
its own inode at refcount 1. `h_blocks > 1` is not a format to implement
(§3.52e); journaling of the parent, block and inode updates (a crash between
them may leak a block or a hidden inode, never a stale pointer - the window
and its `e2fsck` verdicts are measured in §3.53), and the deep-htree/crypto
gaps stand.

## §3.52d Shared xattr storage, and giving storage back on delete

Items 373-375 built the three places an ext4 inode may keep `user.*` bytes:
the extra area, one external block named by `i_file_acl`, and a hidden
`EA_INODE` inode for a value no block holds. Two holes survived that work, and
this item closes both. Both were found by review and then measured, not
designed from a sentence:

1. **Deleting the inode leaked its attribute storage.** `free_inode`
   (`src/vfs/ext4/alloc.rs`) freed the data blocks `free_blocks_of` knows
   about, zeroed `i_size`/`i_blocks` and cleared the inode bitmap bit. The
   external block and the hidden inodes are named by fields
   (`i_file_acl`, an entry's `e_value_inum`) that `free_blocks_of` never
   visits, so a delete left them allocated with nothing naming them.
2. **A shared block or inode was freed unconditionally.** `store_xattrs`
   rewrote the old block in place and released old hidden inodes without
   reading their reference counts. On an image another ext4 made, a block or
   an EA inode can be shared, and freeing it would take storage still
   referenced by a live inode.

Neither is visible in this kernel's own images: this kernel only ever writes
count 1. Both need a writer to read a count it did not write, which is why the
measurement is a manufactured image and not a comment.

**Where the two counts live** (measured by disassembling libext2fs 1.47.4,
then confirmed by `e2fsck -fn`). A hidden attribute inode's count is 64 bits in
two words that are timestamps on an ordinary inode:
`ext2fs_get_ea_inode_ref` @`0x1e350` is
`mov 0xc(%rdi),%eax; mov 0x24(%rdi),%edx; shl $0x20,%rax; or %rdx,%rax` -
`((u32)i_ctime << 32) | (u32)osd1/i_version`, with the setter writing those
same halves. A freshly written EA inode therefore reads 1 (`i_ctime` 0,
`i_version` 1, which is what item 375 writes). An xattr block's count is the
`u32` at block offset 4 (`h_refcount`), after the magic.

**The manufactured images** (probe script section G; it needs only libext2fs,
no root, no loop device). libext2fs itself does **not** share: two files set to
the same 60000-byte value get two hidden inodes (14 and 15, both
`e_hash=0xc7b815da`), and two files set to the same 300-byte value get two
blocks (1174 and 1175). So the script manufactures each share by hand: free
the second inode (its data block bitmap bits, its inode bit, the group and
superblock counts; zero the record), retarget the second file's entry to the
first inode and set the first inode's count to 2 (`i_ctime` 0, `i_version` 2),
and charge both parents 120 sectors; for the block shape, retarget the second
file's `i_file_acl` and set the shared header's `h_refcount` to 2. `e2fsck -fn`
then accepts **both** images cleanly: a count of 2 with exactly two entries is
the format's sharing, and `e2fsck` counts a shared block in **each** inode's
`i_blocks` - sharing does not exempt the charge.

**What was built.** The crate owns the words: `xattr::inode_ref` /
`set_inode_ref` (the two halves) and `xattr::block_refcount` /
`set_block_refcount` (`h_refcount`), each with the measured vectors in its
tests. The driver owns the decision:

- `release_ea_inode(ino)` drops one count (`set_inode_ref`, one record update,
  checksum included), and frees the inode only at count 1; a count of 0 is not
  a state this kernel writes, so it is left as a leak rather than trusted into
  a free.
- `release_xattr_block(block)` decrements `h_refcount` in place (recomputing
  the block checksum on a checksummed volume) and frees the block only at
  count 1.
- `xattr_storage_of(ino)` reads the storage an inode names from its record and
  its block (both entry lists, deduplicated, filtered to exclude the inode
  itself). `free_inode` captures that **before** zeroing the record and
  releases it **after** the zeroed record is written: a crash between the two
  leaks storage, it never leaves an inode naming freed storage - the order
  items 374/375 already keep.
- `store_xattrs` releases old storage through those doors instead of freeing
  it. A block whose count is above 1 is **not** rewritten in place: the set
  gets a fresh block, the parent's charge stays the same (it counted the old
  block before and the new one after), and the old block is handed back after
  the record no longer names it. Moving a set back into the inode decays the
  old block's charge and releases it the same way. Failure paths still free
  only storage the call created.
- Read paths do not consult counts at all: a shared block or EA inode reads
  exactly like a private one, which is why a Linux image was readable before
  this item and still is.

**Pins.** Crate: the measured count words (fresh 1, shared 2, a count past
2^32 split across both halves, a block's `h_refcount`). Driver:
`deleting_a_file_gives_its_attribute_storage_back` (delete gives the block,
the hidden inode and its data blocks back to the bitmaps, and the disk's own
free counts end where they started),
`a_shared_hidden_inode_is_released_by_its_count` (remove from one file ->
count 1, the other still reads 60000 bytes; remove from the last -> inode
free) and `a_shared_block_is_released_by_its_count` (set on a shared block
allocates a fresh block, the other file still reads its 300 bytes, the old
count drops to 1, the last remove frees the block) - the last two env-gated on
fresh copies of the manufactured images, refereed by `e2fsck -fn` (rc 0 after
the driver's edits). The writer referee test now also creates a file, sets a
300-byte attribute on it and unlinks it, so the reference tools check the
bitmaps, counts and descriptor after a delete.

**Gate** `build/gate-xattr9.log` exit 0: stage 1 1445/0 (56.1 s), x86_64
`pass=362 fail=0` (kunit 50/0), aarch64 `pass=356 fail=0` (kunit 49/0, ended on
`=== END`), clippy within ratchet (every arm recorded, none grown), depgraph
unmoved, both fmt workspaces clean, the fuzz workspace builds. The aarch64 arm
needs `TMPDIR` in the tree for the reason §3.52c records.

**Counterfactual.** Both holes were measured by reverting one branch each:
freeing a shared hidden inode unconditionally makes
`a_shared_hidden_inode_is_released_by_its_count` fail with `left: 0, right: 1`
(the inode is gone, its record reads count 0); dropping the release from
`free_inode` makes `deleting_a_file_gives_its_attribute_storage_back` fail with
`left: (109, 18), right: (110, 18)` - the block never came back. On the
`e2fsck` side the first image stayed un-flushed in the failing test, so the
pin is the assertion, and the passing path's referee is `e2fsck -fn` rc 0.

**Named, not approximated.** Sharing is *read and released*, not *created*:
this kernel never deduplicates two equal values into one block or inode, so it
only ever writes count 1. `h_blocks > 1` is not a format to implement
(§3.52e); the journal, deep htree and the crypto gaps stand; a crash between
the record write and the releases leaks storage rather than corrupting the
tree (§3.53).

## §3.52e `h_blocks` is a count of one: escaping a block is `ENOSPC`

Items 374, 375 and 376 each named "`h_blocks > 1`" as a gap, as if a set
spanning several xattr blocks were a format still to write. It is not a
format, and the measurement came before the (non-)work - probe script section
H, e2fsprogs only, no root and no loop device:

- On `truncate -s 64M` + `mke2fs -q -t ext4 -b 1024 -I 256 -O
  ^has_journal,^metadata_csum`, file `f` = inode 12: libext2fs'
  `ext2fs_xattr_set` accepts three `300`-byte attributes (block `4386`,
  header magic `0xea020000`, refcount 1, **`h_blocks` 1**, `e2fsck -fn`
  clean) and refuses the fourth with **`EXT2_ET_EA_NO_SPACE`
  (errcode 2133571491)**. It does not grow a second block; its other answer,
  on a volume with `ea_inode`, is the hidden inode of §3.52c.
- A copy with the header's `h_blocks` patched to `2` is rejected by
  `e2fsck -fn`: `扩展属性块 4386 的 h_blocks > 1。清除？否` ("xattr block 4386
  has `h_blocks > 1`"), rc 4. The only valid value is one - `h_blocks` is the
  format's "number of blocks used by this xattr", and for as long as Linux
  and e2fsprogs have written it, it is always one.

So the honest answer for a set that does not fit one block is `ENOSPC`, which
this kernel already gives (and `t-xattr`'s ext4-root branch pins for 60000
bytes); the named gap described a format Linux does not have, not work left.
Nothing in the writer changed.

**Pins.** The driver test
`a_set_no_single_block_holds_is_refused_rather_than_chained`: three 300-byte
attributes fill the block (`h_blocks == 1`), the fourth set is `ENOSPC`, the
stored set still reads but the refused name is `ENODATA`, the list is
unchanged, and the block header still says one (no chain appeared). The
crate's external-block round trip already asserts the written header's
`h_blocks` is one, and the probe's section H is the measurement behind this
section.

**Gate** `build/gate-xattr10.log` exit 0: stage 1 1446/0 (51.8 s), x86_64
`pass=362 fail=0` (kunit 50/0), aarch64 `pass=356 fail=0` (kunit 49/0, ended on
`=== END`), clippy within ratchet, depgraph unmoved, both fmt workspaces
clean. The aarch64 arm needs `TMPDIR` in the tree for the reason §3.52c
records.

**Named, not approximated.** Nothing new: `EA_INODE` sharing/deduplication,
the journal, deep htree and the crypto gaps stand untouched by this section.

## §3.53 The crash window between the metadata updates, measured (item 378)

The ext4 store is not journaled. Every disk-backed attribute operation is
several block updates, and the order they are issued in is the only thing
between a crash and a filesystem e2fsck can repair without losing an
attribute. This section measures what a crash *within* that sequence actually
leaves, with `docs/notes/probes/probe-ext4-xattr.sh` section I: each state is
manufactured by hand from a clean image (a driver-clean block attribute, and a
libext2fs image whose parent was charged), then handed to `e2fsck -fn`.

**The order the store issues.** A set that needs new storage writes that
storage first (a block, or a hidden inode plus its data blocks), then makes
one inode-record edit name it, and only after that release edit's success
frees storage the set no longer uses. The record edit is the commit point: it
is a single block write, so it is either wholly before or wholly after the
`e2fsck` run's view. Two shapes follow:

- *storage allocated, nothing names it* (a crash before the record edit):
  measured on the block shape, `块位图的差异： -1173` (block bitmap difference,
  `-1173`) and `rc=4`; on the hidden-inode shape, `Inode 12 中的扩展属性含有
  一个无效的大小值 (60000)` (invalid size), `i_blocks 为 120，应为 2` and
  `普通文件系统 inode 13 被设置了 EA_INODE 标志` (`rc=4`). e2fsck's repair is
  to clear the unreferenced bitmap bits and the unattached inode: **space is
  lost, no attribute is lost.**
- *a name for storage that is not there* (a crash after the record edit but
  before the storage write - the order the store never issues): measured on
  the block shape, `Inode 12 有一个损坏的扩展属性块 1300`, `读取扩展属性块
  1300 时出错（扩展属性块的头部有误）`, `rc=12`. e2fsck must clear the
  attribute to repair that, i.e. this shape loses user data. On the hidden
  inode shape: `无效的大小值` plus `块位图的差异： -(2329--2387)` and `rc=4`.

With the parent charged and the record edit landed, the hidden-inode shape
`ea.img.charged` is `clean` (that is item 375's own ordering). So the store's
order converts a would-be data-losing state into a space-leaking one; it does
not make a crash invisible. **A crash between the updates still leaves an
e2fsck-visible filesystem**, and there is no mount-time replay to hide it:
this is exactly the piece a journal would supply (redo of the committed
record edit and revoke/free of the storage written before it, replayed before
the filesystem is exposed).

**What the journal milestone needs, named.** (a) transaction boundaries around
each multi-block store (the inode arm's record edit is already one block; the
block and hidden-inode arms are two or three); (b) a journal block format,
commit record and replay pass (redo + revoke) inside `crates/ext4`; (c) replay
before the driver exposes a writable mount, with `RECOVER` read-only refusal
kept for images this kernel cannot replay; (d) a barrier between the data
writes and the commit record - `crates/blk` exposes `flush()`
(`crates/blk/src/lib.rs:304`, `part.rs:77`) but the ext4 dirty-block cache
issues its own write-back, so an ordering contract there is the first missing
piece; (e) crash injection in the test harness (QEMU kill at an injected
write count), because the states above are currently manufactured by hand in
the probe rather than produced by a crash. Atomic rename needs the same
transaction layer (its two directory edits are separate today, `ROADMAP` item
~3656), and orphan-file processing belongs to replay as well.

**Pins.** Probe section I is the instrument: it manufactures both shapes for
both stores and prints the `e2fsck` verdict for each. Nothing in the kernel is
pinned by it - there is no kernel change here - and that is the honest state
until a transaction layer exists.

**Gate** `build/gate-xattr11.log` exit 0: stage 1 1446/0 (37.1 s), x86_64
`pass=362 fail=0` (kunit 50/0, exit 33), aarch64 `pass=356 fail=0` (kunit 49/0,
lanes ended on `=== END`), clippy within ratchet (every arm recorded, none
grown), the depgraph ratchet test ok, both fmt workspaces clean, fuzz 23
targets built (11 corpus, 12 smoke). The aarch64 arm needs `TMPDIR` in the
tree (its sweep medium's `snapshot=on` overlay otherwise hits the read-only
`/var/tmp` of this sandbox).

**Named, not approximated.** The journal itself (format, commit, replay,
barrier), crash injection in the gate, atomic rename across the two directory
edits, and orphan-file processing in place of the current read-only refusal
when `ORPHAN_PRESENT` is set. The deep-htree and crypto feature bits stand.

## §3.54 The durable order of a metadata update is a barrier (item 379)

§3.53 measured what a crash leaves *given* the store's order, and took that
order from the code: block or hidden-inode bytes first, then the one inode
record that names them, then the release of the storage the old record named.
That is the order of the **cache edits**. It was not the order of the medium,
and the gap between the two is what this item measures and closes.

**The instrument.** A `BlockDev` wrapper in the driver tests (`CrashingDev`)
counts `write_at` calls and silently drops every write after a chosen count -
a power loss at that write. The bytes that did land stay readable, so the test
remounts the frozen image with the ordinary in-memory device. Two shapes are
swept: a 300-byte value (the external block arm) and a 2000-byte value (the
hidden-inode arm), each against a durable baseline whose `user.small` holds
`old`. For every crash point of the operation the remount must find the file
and read `old` or the new value; an unreadable attribute is the failure.

**What it measured before this item.** A `set` issued **0** device writes at
the call: both the storage edit and the record edit stayed in the dirty-block
cache, and a *later* write-back pass wrote them together. That pass hands the
device its claims in cache-slot scan order, not in edit order, so the record
can reach the medium before the block it names. The sweep's counterfactual
says exactly that: emptying the barrier makes both shapes fail at one crash
point with `crash after 4 of 5 writes left the attribute unreadable: NoData` -
the record landed, its block did not. §3.53's "a crash loses space, not data"
was therefore a statement about the cache's order only; on the medium the
data-losing shape was reachable.

**The barrier.** `Core::barrier` is `flush_all()` then `dev.flush()`: the first
writes every dirty block back, the second asks the device to make its own cache
durable (`BlockDev::flush`, whose `false` answer - a device with no cache
concept - leaves the synchronous `write_at` program order as the guarantee, so
the answer is deliberately ignored). `store_xattrs` says it at the three
points that define the order: after the new storage is written and before the
record names it; in the block arm between the block write and the record edit;
after the record edit and before the old storage is released. With the barrier
the same set issues **5** device writes at the call in the external-block shape
and **8** in the hidden-inode shape (measured), and the sweep is green at every
crash point in both - old value or new, never unreadable, mount
always succeeds.

**Cost, measured.** Five (block shape) or eight (hidden-inode shape) immediate
device writes per `setxattr`, where the call previously issued none (its writes happened at the next pass). The
barrier's flush is `flush_all`, i.e. every dirty block, so its cost is the
cache's whole dirty set rather than this operation's two or three blocks; a
narrower barrier that flushes only the blocks the operation touched is named
below, and the journal will replace these three points with one commit record.

**Pins.** `a_crash_never_leaves_a_record_naming_storage_that_did_not_land`
(`src/vfs/ext4/mod.rs` tests) sweeps both shapes at every write; it fails with
`NoData` at the fourth of five writes when the barrier is emptied, which is
the counterfactual.

**Gate** `build/gate-xattr12.log` exit 0: stage 1 `1447/0` (55.4 s), x86_64 `pass=362 fail=0` (kunit 50/0), aarch64 `pass=356 fail=0` (kunit 49/0), clippy every arm recorded (mpos none 0/0, aarch64 11/11, --lib 342/342, user-tests 270/270, xtask 3/3, boot 1/1), the depgraph ratchet test ok, both fmt workspaces rustfmt's own shape, fuzz 23 targets (11 corpus, 12 smoke).

**Named, not approximated.** The journal itself (format, commit record,
replay), crash injection in the gate beyond this one test, atomic rename,
orphan-file processing, a barrier narrowed to the operation's own blocks, and
the deep-htree/crypto feature bits.

### 3.55 `fsync` includes the device's write cache (item 380)

Item 379 made the store's order explicit with a barrier at each commit point:
`flush_all()` hands the cache's dirty blocks to the device, and
`BlockDev::flush()` then asks the device to make its **own** cache durable. The
two doors that publish a durability promise had not moved with it:
`Ext4Ino::sync` (`fsync`/`fdatasync`) and `Ext4Fs::sync` (`sync`/`syncfs`)
called `flush_all()` alone. On a device with a write-back cache, `fsync` then
returned success with every byte still in the device's cache, and a power loss
took the file's contents **and** the directory entry that names it.

Measured with a device that models exactly that cache (`CachedDev` in the
driver tests): `write_at` buffers bytes and applies them to the medium only on
`flush()`, and `read_at` overlays the buffer so the mounted filesystem reads its
own unflushed writes. Create a file, write 3000 bytes, `fsync`, then abandon the
mount - a power loss, so no unmount and no later write-back:

* before this change the remount had no `sync` file at all -
  `the name is on the medium: NoEntry`. The creation, the data and the
  directory entry were all still in the device's cache: the door had drained
  the block cache into a device that caches writes, which is not the same
  promise.
* after it the remount finds the name, reads the 3000 bytes back byte for byte,
  and the device's flush counter is 1. The door now says `Core::barrier`.

Both doors changed, because both publish the promise: `fsync` for the file's
data and the metadata its name needs (Linux's own line, the note on
`Ext4Ino::sync`), `sync`/`syncfs` for the whole filesystem. Either one that
stops at the transport is promising something the medium does not have.

**Pins.** `fsync_makes_the_write_back_reach_the_medium` in the driver tests
(the instrument above; the counterfactual is `the name is on the medium:
NoEntry` with the pre-380 door, measured by reverting both doors to
`flush_all`). The other half - the block cache reaching the transport at all -
is `docs/notes/` §3.37's measurement and item 378's pins; this is the layer
below it.

**Gate** `build/gate-xattr13.log` exit 0: stage 1 `1448/0` (51.1 s), x86_64 `pass=362 fail=0` (kunit 50/0), aarch64 `pass=356 fail=0` (kunit 49/0), clippy every arm at its recorded count, the depgraph ratchet test ok, both fmt workspaces rustfmt's own shape, fuzz 23 targets (11 corpus, 12 smoke).

**Named.** This closes the door's promise, not the crash *classes*: the ordering
between two metadata updates is item 379's, and a device that answers `false`
to `BlockDev::flush` has no cache to promise, which the barrier records rather
than pretends. The journal is what replaces the three barriers of a set with
one commit record; atomic rename, orphan-file processing, deep htree/largedir,
and the encryption/casefold/verity/bigalloc/compression bits stand.

## §3.56 The jbd2 journal's start, measured (item 381)

Item 378 measured what a crash between the store's two metadata updates leaves,
and item 379 gave the store a barrier so that the updates at least land in the
order it edits them. Both say the same thing in their "named" tails: the journal
is what replaces a set's three commit points with one. Before any of it can be
designed, the journal's own start has to be measured - where it lives, what it
looks like before it is written, and what the superblock's `RECOVER` flag
promises a reader.

**Instrument.** `docs/notes/probes/probe-ext4-journal.sh`, e2fsprogs plus
python3 only - no root, no loop device, no mount. `mke2fs -q -F -t ext4
-b 1024 -I 256 -O has_journal,^metadata_csum` on a 64M image, a second image
with mke2fs' default features, `dumpe2fs`, `debugfs -R "stat <8>"`,
`debugfs -R "dump <8>"` and a big-endian decode of the dumped bytes. It is the
same rule as every other measurement here: the number beside the claim, and a
script that reproduces it. What it cannot produce is a *transaction* - a journal
with a descriptor/tag/commit block in it - because `debugfs`' writes bypass the
journal and this sandbox cannot mount Linux. That is the named blocker at the
end of this section.

**The journal is inode 8, an ordinary extent-mapped file.** Measured on the
`^metadata_csum` image: `Inode: 8 Type: regular Mode: 0600 Flags: 0x80000`,
`Size: 4194304`, `Links: 1`, `Blockcount: 8192` (sectors), extra inode fields 32,
`EXTENTS: (0-4095):16385-20480` - four megabytes of journal in 4096 contiguous
one-kilobyte blocks. `dumpe2fs -h` prints the same size as `Total journal
size: 4096k` / `Total journal blocks: 4096`, and names the inode: `Journal
inode: 8`, `Journal backup: inode blocks`.

**Block 0 of that file is the jbd2 superblock, big-endian.** Measured fields:
magic `0xc03b3998`; `blocktype 4` (superblock v2); `sequence0` 0; `blocksize`
1024; `maxlen` 4096; `first` 1 (block 0 holds the superblock, logging starts at
block 1); `sequence` 1; `start` 0; `errno` 0; `feature_compat` 0, `incompat` 0,
`ro_compat` 0; the uuid is the filesystem's own; `nr_users` 1; `dynsuper` 0;
`checksum_type` 0 and `checksum` 0. The image made with mke2fs' default features
(`metadata_csum` on) has the same journal superblock - `Journal features:
(none)` - so **mke2fs leaves journal checksums off**, and `start 0` is the
journalled equivalent of item 379's "nothing is in flight": no transaction is
pending.

**`RECOVER` promises a replay, and a read-only reader must skip it.** A copy of
the image with the filesystem superblock's `INCOMPAT_RECOVER` bit (`1 << 2`, at
sb+96; measured 0x2c2 -> 0x2c6) set answers differently to the two e2fsck
modes:

- `e2fsck -fn`: `警告：跳过日志恢复流程，因为正在进行只读的文件系统检查。`
  - the read-only check does not replay; it only refuses to pretend the medium
  is clean.
- `e2fsck -fy`: `...: 正在恢复日志` - it replays, exits 0, clears `RECOVER`
  (incompat back to 0x2c2), and bumps the journal superblock's `sequence`
  1 -> 2 while `start` stays 0. Block 1 of the journal is zeros. A following
  `e2fsck -fn` is clean.

This is the measurement behind the driver's existing answer to `RECOVER`:
`Super::parse` already sets `must_read_only` for `incompat & INCOMPAT_RECOVER`,
which is exactly the read-only e2fsck's rule. A writable mount needs the replay
first; the replay is what changes the superblock and the journal sequence, not a
read that leaves the medium alone.

**The orphan file is a real feature bit and a real number.** mke2fs 1.47 turns
`orphan_file` on by default, `dumpe2fs` prints `Orphan file inode: 12`, and the
number lives in the filesystem superblock at **sb+640 (0x280)**
(`s_orphan_file_inum`), measured 12 by diffing the superblock bytes of an
`orphan_file` image against a `-O ^orphan_file` one. `orphan_file` is a compat
bit, so it is safe to mount; `ORPHAN_PRESENT` is a ro_compat bit, and a volume
carrying it is already read-only here for the same reason `RECOVER` is. Its
cleanup is journal work: the file is a list of inodes to release, replayed on
the writable mount the driver does not perform yet.

**Pins.** The probe script is the pin: it prints every number above and its
`e2fsck -fn` tail is the clean verdict. No kernel behaviour is pinned by this
section, because the kernel does not act on a journal yet.

**Gate** `build/gate-xattr14.log` exit 0: stage 1 1448/0 (38.7 s), x86_64 pass=362 fail=0 (kunit 50/0), aarch64 pass=356 fail=0 (kunit 49/0), clippy every arm at its recorded count, the depgraph ratchet test ok, both fmt workspaces rustfmt's own shape, fuzz 23 targets (11 corpus, 12 smoke).

**Named, not approximated.** The transaction format is **not measured**: a
journal with a descriptor, tag and commit block cannot be produced with
e2fsprogs alone (`debugfs` does not journal its writes) and this sandbox has no
Linux mount to crash. A journal writer, a replay and the orphan-file cleanup are
therefore blocked on that instrument, not on effort - and until they exist the
driver's `RECOVER` -> read-only answer stays the honest one. The named gaps this
item leaves behind are exactly the ones item 380's tail listed: the journal
itself (format, commit, replay), atomic rename (its crash atomicity is the
journal's), orphan-file processing, deep htree/largedir, and the
encryption/casefold/verity/bigalloc/compression bits.

## §3.57 The inode checksum borrows only its checksum fields

Item 381's review found the last write-side checksum defect of the ext4 line: the
crate's `csum::inode_csum` zeroed **four** bytes before folding, `i_checksum_lo`
(124..126) and the reserved word behind it (126..128). The ext4 inode layout
borrows only the fields that hold the checksum: `l_i_checksum_lo` at 124..126
and `l_i_checksum_hi` at 130..132, with `l_i_reserved` between them folded as
stored. The two folds agree on every inode whose reserved word is zero - which
is every inode `mke2fs` or Linux writes in practice, and why a self-test could
not see it - and disagree on any inode where it is not.

**Measured** (`docs/notes/probes/probe-ext4-inode-csum.sh`; e2fsprogs alone, no
root, no loop, no mount). A 16 MiB `mke2fs -q -F -t ext4 -b 1024 -I 256 -O
^has_journal` image (features include `metadata_csum`; `metadata_csum_seed`
`0x4cb8f8b5`), file `f` = inode 12 whose checksum e2fsprogs wrote is
`0x865dcd21`. Replace its reserved word with `a5a5` and ask the reference tool
which fold it accepts:

| fold | bytes borrowed | value | `e2fsck -fn` |
|---|---|---|---|
| as stored | 124..126, 130..132 | `0x0d4ba4b3` | clean |
| reserved too | also 126..128 | `0x865dcd21` | `Inode 12 通过检验，但其校验和与 inode 不符。修复？否` (rc 4) |

The borrowed fold is exactly the checksum of the record with the reserved word
zero - the number e2fsprogs had written before the patch, and the reason the
defect is invisible on ordinary images. The as-stored fold is the one the format
defines. A second image (`build/cprobe/two.img`, reserved `a5a5`, stored
`(0x1285, 0x5e40)`) is the unit vector.

**Consequence, and what caught it.** Before the fix, every metadata write to an
inode whose reserved word was not zero - a `setxattr`, an allocation - recomputed
that inode's checksum with the borrowed fold, so the written record answered a
checksum `e2fsck` rejects: the kernel wrote a shape the reference tools refuse.
Nothing in this kernel noticed, because **the ext4 reader does not verify inode
checksums at all** - a corrupt inode record is read as if its bytes were what the
inode says. That is §3.57's named gap, not something this item closes.

**Implementation.** `inode_csum` saves and restores only `lo0`/`lo1` and
`h0`/`h1`, zeroes 124..126 (and 130..132 when the record is long enough to carry
the high half), and folds the record as stored. The driver's two inode-rewriting
paths (`edit_inode_record`, `write_inode_record`) both call it, so the fix covers
the xattr store, creation and data writes at once.

**Pins, and what would fail without the fix.**

* `crates/ext4/src/csum.rs::an_inode_with_a_nonzero_reserved_word_folds_it_as_stored`
  embeds a real 256-byte inode whose reserved word is `a5a5` and asserts
  `inode_csum(0xdc94_34b7, 12, 0, &mut rec) == (0x1285, 0x5e40)`; it also pins
  that the four-byte fold would answer `0xd5567b17`, and that the reserved word
  survives the call.
* the existing `each_checksum_is_the_documented_fold_chain` now zeroes only the
  checksum fields in its expectation.
* `src/vfs/ext4/mod.rs::an_inode_with_a_nonzero_reserved_word_keeps_a_checksum_e2fsprogs_accepts`
  (`MPOS_EXT4_RESERVED_IMG`) sets one attribute on that image through the driver,
  then asserts in-process that the stored checksum equals the *as-stored* fold and
  differs from the *borrowed* one; the external referee is `e2fsck -fn` on the
  same file, which is clean with the fix (`ea_list f` -> `user.reserved (300)`).

**Counterfactual.** Splicing HEAD's four-byte `inode_csum` back in keeps the env
test's mount and set green but fails its assertion - `left: (34043, 13339),
right: (60777, 48909)`, the stored and as-stored halves - and `e2fsck -fn` on the
same image answers `Inode 12 通过检验，但其校验和与 inode 不符。修复？否` with
`文件系统上仍有错误`.

**Gate.** Gate `build/gate-xattr16.log` exit 0: stage 1 1450/0 (37.6 s), x86_64 `pass=362 fail=0` (kunit 50/0, exit 33), aarch64 `pass=356 fail=0` (kunit 49/0, lanes ended on `=== END`), clippy every arm at its recorded count, the depgraph ratchet test ok, both fmt workspaces rustfmt's own shape, fuzz 23 targets (11 corpus, 12 smoke) - second run, after the first had `t-clock-getres`' fixed 1 ms band between two clock reads red on the x86_64 arm under six-lane load (`1438656 ns apart`; that arm alone was green - §6.97's fixed-band class, left as its own item).

**Named, not approximated.** The reader's missing checksum verification (above);
`l_i_reserved` is folded as stored, so a future inode shape that gives those two
bytes a meaning must revisit this; the checksum family otherwise stands where
§3.52b left it. The journal (format/commit/replay), atomic rename, orphan
cleanup, deep htree/largedir and the crypto/bigalloc bits stand.

## §3.58 A journal transaction can be manufactured, and replayed (item 383)

The journal's start was measured in §3.56 with `e2fsprogs` alone: inode 8, an
ordinary extent file, a big-endian jbd2 superblock in its first block, `s_start`
0 on a clean volume, `RECOVER` as the filesystem's own bit. What was missing was
a *transaction* - and `e2fsprogs` will not write one (`debugfs journal_write`
writes only a commit block), while this sandbox has no Linux to mount. The
instrument is therefore hand construction plus e2fsprogs as the referee:
`docs/notes/probes/probe-ext4-journal.sh` builds the shapes below byte by byte,
lets `debugfs -R "logdump -a"` walk them (the format parser) and `e2fsck -fy`
replay them (the format verdict). Image: `mke2fs -q -F -t ext4 -b 1024 -I 256
-O ^metadata_csum` on 32M; file `g` = inode 13; journal inode 8 = physical blocks
16385..20480 (contiguous here, but the probe finds the first block, it does not
assume it).

**The journal superblock.** All fields big-endian: `s_sequence`@24, `s_start`@28,
`s_feature_compat`@36, `s_feature_incompat`@40, `s_feature_ro_compat`@44 (and
`s_checksum_type`@80 / `s_checksum`@84, corrected in this item from an earlier
72/76 reading). A fresh `mke2fs` journal reads `s_start=0`, `s_sequence=1`,
`incompat=0x0`; setting the *filesystem's* `RECOVER` bit is what makes a probe
transaction eligible for the replay experiment.

**The tag size is the journal superblock's own feature word, not the
filesystem's.** With `s_feature_incompat = 0` a `journal_block_tag_t` is **8
bytes**: `t_blocknr` be32, `t_checksum` be16 (0 when journal checksums are off),
`t_flags` be16 - the checksum word sits *before* flags. A 16-byte uuid follows a
tag unless that tag's flags carry `SAME_UUID` (`0x2`); `LAST_TAG` is `0x8`. The
first attempt of this probe put flags where the checksum goes, and `logdump`
immediately read the following tags as garbage (`FS block 4289027157 ... flags
0x939`) - the field order is measured, not assumed. Declaring the journal's own
`64BIT` (**bit `0x2`** - §3.116 corrects an earlier `0x8` reading) switches it to a
 12-byte wide tag, measured and replayed in §3.116.

**A hand-built transaction replays exactly.** Descriptor at journal block 1
(`h_magic=0xc03b3998`, `h_blocktype=1`, `h_sequence=1`), one tag
`(blocknr, flags=LAST_TAG, uuid)`, its data block at journal block 2, the commit
at block 3 (`type 2, sequence 1`). `logdump` prints `FS block ... logged at
journal block 2 (flags 0x8)` and `Found expected sequence 1, type 2 (commit
block) at block 3`; `e2fsck -fy` prints `正在恢复日志`, the target block becomes
the logged bytes, the filesystem's `RECOVER` bit clears, and the journal
superblock ends `sequence 1 -> 3, start 0`. A descriptor with **two tags** -
the second `flags = 0x2|0x8` (`SAME_UUID|LAST_TAG`), therefore no uuid - and its
two data blocks at journal blocks 2 and 3 (commit at 4) replays both target
blocks the same way. Two sequential transactions (`seq 1` at 1-3, `seq 2` at 4-6)
are both applied, and the journal superblock again reads `sequence 1 -> 3`: the
**advance rule is not derived** from these readings (named open).

**ESCAPE (`0x1`)** marks a data block whose first word must be the journal magic.
At rest that word is zero; replay writes `0xc03b3998` into it. Measured with
`flags = ESCAPE|LAST_TAG` (`0x9`): a data block whose first word is zero comes
back as `0xc03b3998` followed by its payload. A payload that already begins with
the magic in the data block also comes back unchanged - the magic word is
restored either way.

**Revoke (`type 5`)** is a 12-byte header plus `r_count` be32 at offset 12 (the
bytes the table occupies) and its records from offset 16. The record size follows
the *filesystem's* 64BIT feature, not the journal's: on this 64-bit filesystem
records are **8 bytes** (`high` be32 then `low` be32). Read 4 bytes at a time on
the same image and e2fsprogs prints one absurd `Revoke FS block 10127532886327`
where it should print 2358 and 2359 - which is exactly what a probe that ignored
the feature would write. Revoke must sit **before** the commit of its own
transaction: placed after the commit, `logdump` answers `Found sequence 1 (not 2)
at block 4: end of journal` and `e2fsck` hangs.

**Two referee limitations, named rather than hidden.** (1) `e2fsck -fy` did not
terminate within 20-30 s on any hand-built transaction carrying a revoke table,
even with correct 8-byte records and a benign target; a timeout is a limit of the
hand-built state, not a format verdict, so revoke's body is measured by
`logdump`'s parse only, and its *replay effect* is unnamed. (2) A journal
superblock claiming `0x8` (`journal_checksum_v2`, no real checksums) is rejected
outright: `日志超级块已损坏。` (rc 12), while `0x0`, `0x2`, `0x4` are accepted.
The names were later read off `dumpe2fs -h` (§3.116): `0x2` is `journal_64bit`
(not `0x8`, which is checksum_v2), and a `0x2` journal takes the 12-byte wide
tag, measured and replayed there. So the **64-bit journal tag shape is now
measured**, but any journal checksum family stays unmeasured and refused; the
journals `mke2fs` creates declare no features (8-byte tags). A read-only
check never replays at all: `e2fsck -fn` prints `警告：跳过日志恢复流程，因为正在
进行只读的文件系统检查。`, so a read-only mount sees the checkpoint state - which
is exactly what this kernel's read-only mount of a `has_journal` volume does
today.

**Consequence for the missing code.** The replay reader now has measured shapes
for: superblock start/sequence; 8-byte tags with `SAME_UUID`/`LAST_TAG`; data
blocks in tag order; `ESCAPE`; commit sequence matching; revoke placement and
record width; and the trigger (`s_start != 0`, independent of `RECOVER`). A
writer emits the same shapes in reverse. What stays named: the 64-bit tag,
journal checksums, revoke's replay effect, the sequence-advance and
multi-transaction wraparound rules, and orphan-file processing (whose inode
number is `s_orphan_file_inum`@640, measured in §3.56). The kernel still does
not replay or write a journal, so a `has_journal` volume remains read-only; this
item measures the shape that missing code must speak, it does not build it.

**Pins.** The probe script itself: it manufactures the transactions, prints
`logdump`'s walk, replays with `e2fsck -fy`, prints the resulting filesystem bit,
the target block and the journal superblock, and ends `rc=0` only if every
printed verdict held (the probe's whole output is the pin, as sections A-I are).
No kernel code changed in this item.

**Gate.** Gate `build/gate-xattr18.log` exit 0: stage 1 1450/0 (35.7 s), x86_64 `pass=362 fail=0` (kunit 50/0, exit 33), aarch64 `pass=356 fail=0` (kunit 49/0, lanes ended on `=== END`), clippy every arm at its recorded count, the depgraph ratchet test ok, both fmt workspaces clean, fuzz 23 targets (11 corpus, 12 smoke).

**Named, not approximated.** 64-bit journal tags (refused by the reference
tools here), journal checksum families, revoke's replay effect (referee did not
terminate), the sequence-advance rule, multi-transaction wraparound, and
orphan-file processing. The journal itself - writer, commit, replay in the
driver - is still absent; atomic rename and orphan cleanup remain blocked behind
it; deep htree/largedir and the crypto/bigalloc bits stand where §3.57 left
them.

**§3.59** **Inline bodies live in the inode record: served, and a volume that carries them mounts read-only** (item 384).

`inline_data` was a refused incompat bit (`INCOMPAT_REFUSED`'s `(1 << 15)`), so a volume carrying it did not mount at all. Measured first, with e2fsprogs only (`debugfs` and a raw decode; `docs/notes/probes/probe-ext4-inline.sh`), on a `mke2fs -q -F -t ext4 -b 1024 -I 256 -O inline_data,^has_journal,^metadata_csum` image:

* a small regular file keeps its bytes in the inode record itself: mode `100644`, flags `0x10000000` (`FS_INLINE_DATA_FL`), `i_blocks` 0, and the first **60** bytes in `i_block`; a `system.data` entry (name index 7, name `data`, `e_value_size` 0) marks the shape. Sizes 3/30/70/100/**120** measured: 70 splits `i_block[0..60]` then the remaining 10 bytes as the `system.data` value (`e_value_offs=0x50`, value at `IFIRST(164)+0x50=244`); 120 splits 60 + 60 (value at 196..256, `e_value_size=60`). A **150**-byte file is *not* inline - flags `0x80000` (extents), two blocks: past the 60 + in-inode-room ceiling ext4 converts the file to extents.
* a small directory keeps a **`be32` parent inode number** at record byte 40 and its dirents from byte 44, inside an `i_size` that counts the 4 parent bytes (`d` with entries `a`,`b`: size 60, 4 + 12 + 44). There are **no `.` or `..` entries on disk** - `debugfs ls` shows them, so the reader must synthesize both from the inode number and the parent word; the same zero-length `system.data` marker rides on an inline directory. Twelve entries outgrow the 60 bytes and convert to an extents directory (flags `0x80000`, size 1024, one block).
* a fast symlink (target in `i_block`, no inline flag) is the shape the driver already served; an *inline-flagged* symlink could not be produced by `debugfs symlink` and is named unmeasured.

Implementation: `crates/ext4` accepts the bit (`INCOMPAT_SUPPORTED` gains it, `INCOMPAT_REFUSED` loses it) and carries `has_inline_data`; `inode.rs` serves the bodies (`inline_body`, `inline_data`, `inline_dir_parent`, `inline_dir_body`) and `xattr::system_data` finds the tail entry (refusing an inum-backed one); the driver's `read_at` reads an inline file's bytes from the record without a block map, `lookup` answers `.`/`..`/real entries from the body, and `read_dir_positioned` synthesizes the two dot entries with cookies 0 and 1, real entries at `4 + byte offset` (byte offsets, not ordinals, so a kept entry keeps its cookie across a deletion elsewhere - the same rule the block walk uses). The write side is **not** implemented: growing an inline body converts the inode to extents, and a directory past the 60 bytes converts too, so a volume carrying the feature mounts **read-only** (`must_read_only` includes `has_inline_data`) rather than approximating a rewrite this driver does not have.

Pins: three measured records as crate test vectors (the 3-byte file, the 70-byte split, the directory with no dot entries; `dir_find` and walk offsets checked); a driver test that patches the `format_ext4` fixture into an inline file and directory, mounts it read-only, reads `inl` from the record, lists `.`/`..`/`a`/`b`, and resolves `a`; and an env test against the real `mke2fs -O inline_data` image (`MPOS_EXT4_INLINE_IMG`: `f`=inl, `v70`=70×0x4b, `v120`=120×0x41 split across `i_block` and `system.data`, the inline dir, and the block-backed dir `big` still listing and resolving).

**Counterfactuals.** Refusing the bit again (put `(1 << 15)` back in `INCOMPAT_REFUSED`) makes the driver test panic in `mounted()`: `"ext4 carries features this driver refuses rather than misreads"`. Disabling the `read_at` inline branch (`if false && flags & FS_INLINE_DATA_FL`) makes it fail `the bytes come from i_block, not a block  left: [0, 0, 0]  right: [105, 110, 108]` - the block map answers zeros for a body that is not in a block.

**Gate** `build/gate-xattr19.log` exit 0: stage 1 1455/0 (50.19 s), x86_64 `pass=362 fail=0` (kunit 50/0), aarch64 `pass=356 fail=0` (kunit 49/0, lanes ended on `=== END`), clippy every arm at its recorded count, depgraph ratchet test ok, both fmt workspaces clean, fuzz 23 targets (11 corpus, 12 smoke).

**Named, not approximated.** The inline write paths (grow an inline file past its room => convert to extents; grow an inline directory past 60 bytes => convert to an extents directory; freeing the `system.data` entry) are absent, so the feature's volumes mount read-only. An inline-flagged symlink is unmeasured. An inline body whose tail lives in an external xattr block (`e_value_block` non-zero) was never produced by `mke2fs` and is refused (`system_data` returns `None`), as is an inum-backed marker. The directory readdir cookies for inline bodies are this driver's choice (0, 1, 4+offset), not Linux's `d_off` values; they are stable within this kernel. Journal writer/replay (§3.58's shapes), orphan cleanup, atomic rename, deep htree growth, encryption/casefold/verity/bigalloc/compression, inode-checksum verification on read, and on-write EA de-duplication still stand.

## 3.60 The journal's blocks parse, and the replay pass is still absent

§3.58 measured what a transaction *is*: a descriptor whose 8-byte tags name the
filesystem blocks, the data blocks that follow in tag order, an optional revoke
table before the commit, and a commit block whose transaction number is the
promise that the writes above it may land. This section records the first half
of the reader - `crates/ext4/src/journal.rs`, a format module with no device in
it.

* **`Super::parse`** reads the journal superblock's big-endian words:
  `s_maxlen`@16, `s_first`@20, `s_sequence`@24, `s_start`@28,
  `s_feature_incompat`@40 and `s_checksum_type`@80. `s_start` is the first block
  to replay, and `s_sequence` the transaction replay expects next; both are what
  a checkpoint advances, and the measured replay of a one-transaction log leaves
  `s_start = 0` with `s_sequence` two ahead of the value written with the
  transaction (§3.58: `1 -> 3`). The `+2` is measured, not derived, so the
  driver will stamp the journal from what it did and the rule is named.
* **`descriptor`** walks the measured narrow tag - `t_blocknr` be32,
  `t_checksum` be16, `t_flags` be16 - and the 16-byte uuid that follows unless
  the tag sets `SAME_UUID` (0x2); it stops after `LAST_TAG` (0x8) and exposes
  `ESCAPE` (0x1) as `Tag::escaped()` for the replay pass, which must write the
  magic word back into an escaped data block. A tag naming block 0, one that
  runs past the block, a wrong magic/type and a tag carrying another volume's
  uuid are all refused.
* **`commit`** returns the transaction number a commit block names (replay may
  only apply a transaction whose commit was found - the crash window §3.53
  measured is exactly the descriptor/data-without-commit case); **`revoke`**
  reads the table's byte count at offset 12 and its records from offset 16, in
  the width the *filesystem's* 64BIT feature dictates (8 bytes wide, 4 narrow -
  measured through `logdump`: the same table read the other way folded two block
  numbers into one).
* **`kind`** answers the (type, transaction) pair every jbd2 block starts with,
  and **`Mount`** reads the filesystem's own little-endian compat/incompat words
  so the mount can tell `has_journal` from `RECOVER`.
* **Refused, not guessed:** a journal superblock declaring `INCOMPAT_64BIT`
  (12-byte tags) or the checksum features, impossible bounds (`s_first` or
  `s_start` past `s_maxlen`), a malformed revoke count. Both are named as
  unmeasured rather than approximated.

**Pins.** Twelve unit tests in `crates/ext4/src/journal.rs` hold the measured
shapes (single and two-tag descriptors, `SAME_UUID`, `ESCAPE`/`LAST_TAG`,
descriptor-from-another-volume, malformed revoke widths, journal superblock
bounds and unmeasured features). The `ext4_image` fuzz target now feeds the
first eight kilobytes of an arbitrary image through `Super::parse`, `kind`,
`commit`, `descriptor` and both revoke widths before it attempts a mount, so
these parsers have the same untrusted-bytes door as every other format reader.

**Gate** `build/gate-xattr20.log` exit 0: stage 1 1467/0 (62.05 s), x86_64 `pass=362 fail=0` (kunit 50/0), aarch64 `pass=356 fail=0` (kunit 49/0), clippy within ratchet, depgraph unmoved, both fmt workspaces clean, fuzz 23 targets (11 corpus, 12 smoke).

**Named, not approximated.** The replay pass itself - walking the log, applying
only committed transactions, suppressing blocks a revoke table names, restoring
escaped blocks, and checkpointing `s_start`/`s_sequence` - is not written, and
until it is, a `has_journal` volume still mounts read-only (the
`ext4: volume has a journal; mounted read-only until the journal is maintained`
notice in `Core::mount`). The writer side, 64-bit-tag and checksummed journals, the orphan
file, with its cleanup, atomic rename, deep htree growth, encryption/casefold/
verity/bigalloc/compression, inode-checksum verification on read and on-write EA
de-duplication all still stand.

## 3.61 The journal is replayed at mount (item 386)

Item 385 left the parsers in place and named the replay pass. The instrument is
`build/replay/img.img`: `truncate -s 32M`, `mke2fs -q -F -t ext4 -b 1024 -I 256
-O ^metadata_csum`, a file `g` written with `debugfs -w -R "write old.txt g"`
(12 bytes, `old-content\n`), and one transaction crafted with the shapes §3.58
measured: the journal inode 8 maps physical blocks 16385-20480, its superblock
says `s_maxlen 4096, s_first 1, s_sequence 1, s_start 1`, the descriptor at log
block 1 carries `tag(2360, LAST|uuid)`, log block 2 holds `REPLAYED-BY-MPOS\n`,
and log block 3 is the commit. The filesystem superblock advertises `RECOVER`
(`incompat` `0x2c6`). `debugfs -R "logdump -a"` reads all three blocks, so the
log is a shape e2fsprogs itself accepts.

**What the mount does.** `Core::mount` reads inode 8's record, walks its
extent tree block by block (`extent_lookup`), caps the log at 64 MiB, and
parses block 0 with `journal::Super::parse`. `s_start == 0` is the clean case -
nothing to replay. Otherwise `journal::plan` walks the log: a descriptor's tags
name the data blocks that follow it in tag order, zero or more revoke tables are
collected, a commit whose sequence matches closes the transaction, and only then
do its writes and revokes count; a revoke table suppresses every write it names
in the committed set; an escaped data block is replayed with the jbd2 magic
restored. A truncated tail transaction is dropped (that is the crash window
§3.53), a sequence mismatch is refused, and a log that claims a transaction but
yields none is refused rather than replayed as "nothing" - the first fixture
attempt walked a corrupt descriptor as end-of-log and mounted writable with no
writes, which is the defect this refusal pins.

The writes go through `update_block` (so a cached copy is updated with the
device), then `flush_all` and the device's flush make them durable, then the
journal's own block 0 is checkpointed: `s_start = 0`, `s_sequence =
s_sequence + 2` (measured; the derivation of the `+2` is not, and is named). The
filesystem superblock's `RECOVER` bit is cleared and, on a `metadata_csum`
volume, its checksum recomputed in the same block update. Only then is the
volume handed out: writable, unless it also carries `inline_data` (whose
conversion this driver does not write) or a superblock checksum the mount could
not trust. A replay that fails sets `recovery_failed`, which `set_read_only`
keeps across `remount,rw` - only a fresh mount retries the log.

**Measured verdicts.** Before the mount: `debugfs -R "cat g"` is
`old-content`. After the driver's mount replayed the image: `g` reads 12 bytes
`REPLAYED-BY-` (the file's size, not the log block's full payload), the
filesystem `incompat` is `0x2c2` (`RECOVER` cleared), the journal superblock
reads `s_start 0, s_sequence 3`, `debugfs -R "logdump -a"` prints `Journal
starts at block 0, transaction 3`, and `e2fsck -fn` on the driver-replayed image
exits **0** clean. Mounting the same bytes without the replay pass (the
pre-item-386 driver) leaves the volume read-only and `g` still `old-content`.

**Pins.** Crate: the plan/apply tests incl. `a_committed_transaction_plans_its_write`,
`a_revoke_table_suppresses_the_write_it_names`,
`a_transaction_without_its_commit_writes_nothing`, and the measured
`a_dirty_log_that_yields_no_transaction_is_refused`. Driver: the fixture tests
`a_committed_journal_is_replayed_when_the_volume_mounts` and
`a_journal_whose_log_cannot_be_replayed_stays_read_only`; the env test
`a_dirty_journal_image_is_replayed_at_mount` (`MPOS_EXT4_JOURNAL_IMG`), refereed
by the `e2fsck -fn` above.

**Gate** `build/gate-xattr21.log` exit 0: stage 1 1476/0 (80.0 s), x86_64 `pass=362 fail=0` (kunit 50/0), aarch64 `pass=356 fail=0` (kunit 49/0), clippy within ratchet, depgraph unmoved, both fmt workspaces clean, fuzz 23 targets (11 corpus, 12 smoke).

**Named, not approximated.** The **writer** is absent: this driver's own
metadata writes are not journaled, so a crash between two of them still leaves
the shapes §3.53 measured (the replay pass only consumes a journal somebody
else wrote). Journal checksums and 64-bit-tag journals are parsed-and-refused
§3.60. The orphan file and its cleanup, atomic rename (which is the journal's
crash atomicity), deep htree growth, encryption/casefold/verity/bigalloc/
compression, inode-checksum verification on read and on-write EA de-duplication
stand.

## 3.62 The write-back batch is one journal transaction (item 387)

**Instrument.** `Core::flush_dirty`/`flush_blocking` hand their claimed batch to
`write_back`; with a journal and not inside the journal's own path, the batch
becomes one committed transaction: `journal::descriptor_block` lays out the
descriptor, the batch's blocks are the log's data blocks, `journal::commit_block`
follows, the journal superblock then names the transaction (`s_start = s_first`,
`s_sequence`), and only after that do the home blocks reach the device. The log
is declared clean only once they have. The journal inode's shape is read once at
mount (`journal_meta`) because the batch's own claims can include the inode-table
block that carries that record - re-reading it inside the write path would park
on a claim only the writing task can end.

**Measured on the fixture.** A clean eight-block journal at inode 8 reads
`s_sequence 1, s_start 0`; one `setxattr` + `flush_all` leaves `s_start 0` and
`s_sequence 2` - one transaction, checkpointed. Disabling the writer (forcing
the direct path) leaves `s_sequence 1`: the log was never opened.

**Measured on a real image** (`mke2fs -q -F -t ext4 -b 1024 -I 256 -O ea_inode`,
so journal + `ea_inode` + `metadata_csum` are all on): the driver's environment
test creates `xbig`/`xsmall`/`xea`/`xdel`, sets a 300-byte attribute, a
2055-byte one (hidden inode), and unlinks `xdel`. Afterwards `debugfs -R
"ea_list xbig"` is `user.big (300)`, `ea_list xea` is `user.ea (2055)`,
`ea_get` answers the 2055-byte `i % 251` pattern byte for byte, `debugfs -R
"logdump -a"` prints `Journal starts at block 0, transaction 10`, and
`e2fsck -fn` exits **0** clean - so the reference tools accept both the journal
the writer left and every home block it applied.

**Crash pins.** `a_crash_on_a_journaled_write_leaves_the_old_or_new_state`
sweeps every device-write count of a journaled `setxattr` (old or new value, no
unreadable state). `a_crash_on_a_journaled_create_leaves_it_absent_or_complete`
does the same for a create + set: the name is either absent (the log was not
committed) or present with a readable inode, and the later attribute set is
either there or the old (absent) value - because it is its own transaction. Both
are pins of the order, not of a tuned count: the sweep derives the count from a
clean run.

**Gate** `build/gate-xattr22.log` exit 0: stage 1 1479/0 (140.9 s), x86_64 `pass=362 fail=0` (kunit 50/0), aarch64 `pass=356 fail=0` (kunit 49/0, lanes ended on `=== END`), clippy every arm recorded, depgraph ratchet test ok, both workspaces are rustfmt's own shape, fuzz 23 targets (11 corpus, 12 smoke).

**Named, not approximated.** A batch that does not fit the log's free range
(`count + 2 > maxlen - first`) falls back to direct writes - the crash window
§3.53 measures returns for that batch, and a writer that splits a batch across
transactions is not written. The writer does not set the filesystem's `RECOVER`
bit while a transaction is in flight (a crash leaves a clean superblock with a
dirty journal, which this mount still replays - what a foreign consumer of these
images would do is unmeasured). Journal checksums and 64-bit-tag journals are
refused §3.60; journal space is not reserved against a replay start (every
transaction is checkpointed before the next opens, so the log is empty at the
start of each); the orphan file, atomic rename, deep htree growth, the crypto
family and inode-checksum verification on read stand.

## 3.63 A write-back batch larger than the log is committed in chunks (item 388)

§3.62 named the gap: a batch whose claims did not fit the journal's free range
fell back to direct device writes, so §3.53's crash window returned for it. The
fixture journal measures the shape: eight 1 KiB log blocks with `s_first = 1`
give a capacity of `maxlen - first - 2 = 5` payload blocks per transaction (the
descriptor and the commit take the other two).

The writer now commits chunks. `Core::journal_claims` reads the (checkpointed)
journal superblock afresh before each chunk, takes at most `journal_capacity`
claims, and `journal_transaction` commits exactly those: descriptor, data
blocks, commit, the log named with `s_start = first`/`s_sequence = sequence`, the
cache drained and the device flushed (the commit point), the home blocks written
and flushed again, then the checkpoint `s_start = 0`/`s_sequence = sequence + 1`.
`write_back` sends only the remainder that no chunk could hold to
`write_claims`, so the direct path now covers just the tail of an oversized
batch.

Measured on the fixture (`format_ext4()` + the eight-block log at inode 8, the
inode's extent leaf pointing at physical 100..107): the existing small
create+set batch already exceeds five blocks - it is three transactions, and
the log's `s_sequence` goes `1 -> 4`. A 6000-byte `user.big` becomes a hidden
inode with six data blocks plus its record, seven claims in one batch: the
storage batch is committed as `5 + 2` payload blocks and the parent's own edit
as a further transaction, measured `s_start = 0` and `s_sequence 4 -> 8` across
the set. Counterfactual: restoring the one-shot writer makes the same test fail
`a storage batch of seven blocks plus the parent's own transaction is committed
in several chunks (before 2, after 3)` - the oversize batch went direct and only
the parent's transaction opened.

Pins: `a_batch_that_exceeds_one_transaction_is_committed_in_chunks` (the
sequence and the whole 6000 bytes read back after a remount) and
`a_crash_on_a_chunked_batch_leaves_the_old_or_new_value` (a `CrashingDev` sweep
over every device write of the set: every remount yields either `b"old"` or the
whole 6000-byte value, never a partial one - the hidden inode's size and CRC
refuse data that did not all land). The pre-existing journaled-write test's
`sequence == 2` assertion became `> 1` because that batch is chunked too.

**Gate** `build/gate-xattr24.log` exit 0: stage 1 1484/0 (36.1 s), x86_64 `pass=362 fail=0` (kunit 52/0), aarch64 `pass=356 fail=0` (kunit 51/0), clippy within ratchet, depgraph unmoved, both fmt workspaces clean, fuzz 23 targets (11 corpus, 12 smoke). The first full run (`build/gate-xattr23.log`) was red only on `t-thread-join timeout=120s` (a 120 s stall in a six-lane sweep); the same arm re-run alone is green (`build/gate-xattr23-x86.log`: `pass=362 fail=0`) and this run is green.

**Named, not approximated.** A chunk boundary is not an operation boundary: a
crash between two chunks leaves the earlier chunks applied, which is the same
class of state as a direct subset write (§3.53), so atomic rename and
whole-operation transactions remain absent; the log is not enlarged, so an
oversized batch's tail is still written direct; the journal's own checksum and
64-bit tag features are still refused (§3.60); journal space is not reserved
against a replay start (each chunk checkpoints before the next opens); and on a
real image the split was not refereed - it needs a batch larger than the
journal's free range, which is more than 4 MB of metadata on the 32 MiB test
image, so the fixture journal is the instrument. The orphan file, atomic rename,
deep htree growth, the crypto family and inode-checksum verification on read
stand.

### 3.64 An inode whose checksum disagrees is refused, not described (2026-11-29, item 389)

§3.57 closed the write half of the inode checksum: the fold borrowed only its
two checksum fields, so a metadata write on an inode with a nonzero
`l_i_reserved` word produced the number e2fsprogs accepts. It left the read
half named: **nothing in the driver verifies an inode checksum when it reads
one**. A record whose bytes no longer match its number, generation and seed
was parsed as if the bytes were what the inode says - the "nearest number"
shape this driver's other defects had, except here the caller is handed a
*file*.

**Measured first**, with `docs/notes/probes/probe-ext4-inode-csum.sh` (e2fsprogs
and python3, no root/loop/mount). A 16 MiB, 1 KiB-block, 256-byte-inode volume
with metadata_csum (the default), one 6-byte file `f` in inode 12:
`i_checksum_lo` at 124 = the low half of debugfs's `Inode checksum`, the extra
area at 160 with `i_extra_isize = 32`, seed `0x48dea015` (this run's UUID).
Two copies, one bit flipped in one field each:

* inode 12's `i_checksum_lo` -> `e2fsck -fn` rc 4,
  `Inode 12 通过检验，但其校验和与 inode 不符。修复？否`;
* the first directory block's trailer checksum -> rc 4,
  `目录 inode 2，块 #0：目录通过了检查，但校验和错误。修复？否`;
* the untouched image -> rc 0.

So the format's own checker treats both as damage. The error the kernel should
answer was already measured: §3.33 records Linux answering
`-1 EUCLEAN (Structure needs cleaning)` for an inode `ext4_iget` refuses, and
argues EUCLEAN is deliberately not EIO (a caller reads the first as "run fsck",
the second as a failed transfer). `VfsError::Corrupt` maps to EIO here
(`src/uaccess.rs`); the refusal is `VfsError::Unclean` -> EUCLEAN.

**Implementation.** `crates/ext4/src/csum.rs` gained
`inode_checksum_matches(record, seed, ino)`: generation from offset 100, the
fold recomputed over a copy with the checksum fields zeroed, compared to
`i_checksum_lo` at 124 and - only when the record is at least 130 bytes and
`i_extra_isize >= 4` - `i_checksum_hi` at 130. A 128-byte inode carries the low
half only and has no `i_extra_isize` field, so the high half is never read
there. The driver's `Core::read_inode_checked(ino)` answers the record's
`InodeData` or `Unclean`, and the doors that describe a file to a caller go
through it: `Ext4Ino::data()` (so `metadata`, `read_at`, `read_dir`, ...) and
`lookup`'s two child checks (the `links == 0` refusals of §3.33, inline and
block paths). The writer paths keep the unchecked `read_inode` - they own the
record they are about to rewrite.

**Pins.** The crate test `a_record_matches_its_own_checksum_until_a_covered_byte_changes`
(stamped record accepted; a content byte, another inode number, another
generation all disagree; a 128-byte record's low half alone). The env test
`an_inode_whose_checksum_disagrees_is_refused`
(`MPOS_EXT4_CSUM_OK_IMG` / `MPOS_EXT4_CSUM_BAD_IMG`, both printed by the probe
script): the clean image's `f` reads `hi\n`, the one-bit copy's `lookup("f")`
answers `Unclean`. A fixture that turns `metadata_csum` on after it was built
must stamp its records (`stamp_inode_checksums` in the tests), because a fresh
mount now verifies them; `a_checksummed_volume_writes_and_leaves_its_checksums_true`
does that.

**Counterfactual.** With `read_inode_checked`'s check removed (`if true { return
Ok(self.read_inode(ino)); }`) the env test panics
`a record whose checksum disagrees must not be served` at
`src/vfs/ext4/mod.rs:8338` - the damaged record is described again.

**Gate** `build/gate-xattr25.log` exit 0: stage 1 1486/0 (53.1 s), x86_64 `pass=362 fail=0` (kunit 52/0), aarch64 `pass=356 fail=0` (kunit 51/0), clippy within ratchet, depgraph unmoved, both fmt workspaces clean, fuzz 23 targets (11 corpus, 12 smoke).

**Named, not approximated.** The directory block's checksum is verified since
§3.65; extent blocks, block bitmaps and the orphan file are still unverified;
xattr blocks have been verified since item 374. The guest roots do not carry `metadata_csum`, so this
door is inert on a normal boot. A read that disagrees refuses on the first
visit rather than caching the refusal per inode. The journal's own checksum
feature is still refused outright (§3.60).

### 3.65 The directory block's checksum is verified on read (2026-11-29, item 390)

§3.64 measured both metadata checksums and wired only the inode half: flipping
one bit of a leaf directory block's trailer checksum makes `e2fsck -fn` answer
rc 4 with `目录 inode 2，块 #0：目录通过了检查，但校验和错误。修复？否`, while
the untouched image is clean. The readers could not check it because
`dir_lookup`/`dir_entries`/`dir_entries_positioned` walked blocks from an
`InodeData` alone - the fold needs the directory's **inode number** and
generation, which only the caller has.

**Implementation.** `Core::dir_page(dir_ino, dir, block)` reads one leaf page
and, on a `metadata_csum` volume, folds it with
`csum::dir_checksum_matches(page, seed, dir_ino, dir.generation)` - the stored
word is the trailer's last four octets, the covered bytes are everything
before the twelve-byte fake entry (`dir_csum`) - and answers
`VfsError::Unclean` when they disagree; `EUCLEAN` is §3.33's measured choice,
not `EIO`. The three readers take `dir_ino` now and pass `self.ino` (or, in a
cross-directory rename, `dst.ino`). A page whose trailing entries reach into
the trailer is what a block without one looks like, so such a page is refused
as a mismatch - on `metadata_csum` the format says the trailer is there.

The fixture helper `stamp_inode_checksums` had to become honest about this too:
for a volume given the feature after it was built, it now shortens the root
leaf's last entry to end at `block_size - 12` and writes the twelve-byte tail
with its fold, because `a_checksummed_volume_writes_and_leaves_its_checksums_true`
verifies a fresh mount.

**Pins.** Crate: `a_directory_page_matches_its_own_trailer_until_a_byte_changes`
(stamped page accepted; a covered byte, another inode, another generation
disagree). Driver: `a_directory_whose_checksum_disagrees_is_refused` on the
fixture (one bit in the stored word - the entries still parse, so only the
checksum door distinguishes it: `read_dir` and a `lookup` through the page both
`Unclean`) and `a_directory_whose_checksum_disagrees_is_refused_on_a_real_image`
(`MPOS_EXT4_CSUM_DIR_IMG`, printed by the probe: the clean image's root lists,
the one-bit copy's `read_dir` is refused).

**Counterfactual.** With the check disabled, both tests panic
`a page whose checksum disagrees must not be walked`
(`src/vfs/ext4/mod.rs:7651` and `:7693`).

**Gate** `build/gate-xattr27.log` exit 0: stage 1 **1489** host tests, 0 failed (56.6 s); x86_64 `pass=362 fail=0` (kunit 52/0, exit 33); aarch64 `pass=356 fail=0` (kunit 51/0, lanes ended on `=== END`); clippy every arm recorded, depgraph ratchet test ok, both fmt workspaces rustfmt's own shape, fuzz 23 targets (11 corpus, 12 smoke).

**Named, not approximated.** Block bitmaps and the orphan file are still
unverified (extent blocks are verified since §3.66); an inline directory's body has no block checksum of its
own (the inode fold covers the record that carries it); the guest roots do not
carry `metadata_csum`, so this door is inert on a normal boot; the journal's
own checksum feature stays refused (§3.60); the reader does not cache a
refusal per inode, so a damaged page is re-folded on each visit.

### 3.66 An extent-tree block whose checksum disagrees is refused (2026-11-29, item 391)

The inode residue covers the record that carries the extent root, and §3.65
covers a directory leaf; the blocks an **index entry** names carry a trailer of
their own. Measured on `build/xprobe-ex/ext.img` (16M, `mke2fs -q -F -t ext4
-b 1024 -I 256 -O ^has_journal`, `debugfs write f` then a 160 KiB `big` and
seven `debugfs punch` gaps so the mapping outgrows the inode's four-entry root):

- superblock seed `0x2dd9f98e`; inode 13's root record has header `magic
  0xf30a, entries 1, max 4, depth 1` and its one index entry (logical 3) names
  **leaf block 1174**; that leaf has `entries 7` and the stored word
  `0x8d2b7e00`;
- `ext_csum(seed, ino, generation, leaf[..1020])` reproduces it exactly, i.e.
  the fold is the inode chain and then every octet before the twelve-byte
  trailer's last four (measured vector in `crates/ext4/src/csum.rs`'s test);
- `e2fsck -fn` on the clean image is **rc 0**; flipping one bit of the stored
  word answers **rc 4** with `Inode 13 extent 块通过了检查，但其校验和与
  extent 不符` plus the parenthetical `（逻辑块 27，物理块 1215，长度 133）`.

**The reader.** `csum::ext_checksum_matches(node, seed, ino, gen)` compares the
trailer word with `ext_csum`. `Core::extent_tree_ok(ino, &InodeData)` walks the
external nodes (the root is inside the record and covered by the inode residue):
each child block is loaded, folded with the owning inode's number and
generation, and the walk is bounded at `MAX_EXTENT_NODES = 4096` blocks - a tree
this wide is either enormous or hostile. `Ext4Ino::data()` refuses a volume
whose tree disagrees with `VfsError::Unclean` (`EUCLEAN`, §3.33's measured
answer, not `EIO`), so every file, directory and xattr door over that inode sees
the refusal instead of a hole; `Core::journal_shape` checks inode 8's tree too,
so a damaged journal volume mounts read-only rather than replaying through it.

**Pins.** A crate fold test (own node accepted; a covered byte, another inode
or another generation refused); a fixture gate test whose inode 11 root is
patched into the measured depth-1 shape and whose leaf word is one bit off
(`read_at` of the sound tree reads `hello world`, the damaged one is
`Unclean`); an env referee on the probe images (`MPOS_EXT4_EXT_OK_IMG`,
`MPOS_EXT4_EXT_BAD_IMG`, both printed by `probe-ext4-inode-csum.sh`), where the
clean image reads `big` and the one-bit copy is refused. Counterfactual
measured with `extent_tree_ok` short-circuited to `true`: the gate test panics
`a tree whose block checksum disagrees must not be walked` and the env test the
same at `src/vfs/ext4/mod.rs:7815`.

**Gate** `build/gate-xattr28.log` exit 0: stage 1 **1492** host tests, 0 failed (62.4 s); x86_64 `pass=362 fail=0` (kunit 52/0, exit 33); aarch64 `pass=356 fail=0` (kunit 51/0, lanes ended on `=== END`); clippy every arm recorded, depgraph ratchet test ok, both fmt workspaces rustfmt's own shape, fuzz 23 targets (11 corpus, 12 smoke).

**Named, not approximated.** The inode bitmap's checksum was unverified until
item 392 (§3.67; the block bitmap's half has been checked in the mount's
descriptor walk); the orphan file's checksums have no reader to guard yet
(§3.64/§3.65 named it); an inline directory has no block trailer; the guest
root images carry no `metadata_csum`, so this door is inert on a normal boot;
the tree is re-read and re-folded on each `data()`, which is a cache-warm
cost named rather than measured as a budget; a block bitmap's own free counts
are cross-checked since item 393 (§3.68).

### 3.67 The inode bitmap's checksum is verified at mount (2026-11-29, item 392)

The mount already walked the group descriptor table and verified each
descriptor's own checksum and the **block** bitmap's half of the bitmap pair
(`ext4 block bitmap checksum does not match`); the second half - the inode
bitmap's - was never read. Measured on `build/xprobe-bmap/bmap.img` (16M,
`mke2fs -q -F -t ext4 -b 1024 -I 256 -O ^has_journal`, file `f`):

- group 0's bitmaps are blocks **130** (block) and **132** (inode);
  `inodes_per_group` is 2048, so the inode fold covers `2048 / 8 = 256` bytes
  of block 132 and not the whole block; the stored halves are the descriptor's
  `bg_inode_bitmap_csum_lo` (@26) and `_hi` (@58, present when `desc_size >=
  64`);
- `crc32c(csum_seed, inode_bitmap[..256])` reproduces the stored word
  (`0x10ae19d0` in the probe's run; the vector moves with the volume's UUID
  seed, so the script prints stored/computed side by side);
- `e2fsck -fn` on the clean image is **rc 0**; flipping one bit of the inode
  bitmap answers **rc 4** with `Inode 位图的差异： +1`, `组 #0 的可用 inode 计数
  错误 (2036, counted=2037)` and `Inode 位图的差异：组 0 inode 位图与校验和不符。
  已忽略.` (read-only e2fsck reports it and refuses to repair).

**The reader.** `Core::verify_group_descriptors` now reads the inode bitmap
block and folds the same `inodes_per_group / 8` bytes that
`refresh_group_csums` stamps, for both the `metadata_csum` (crc32c over
`csum_seed`) and the older `GDT_CSUM` (crc16 over uuid+group) spellings; a
stored half of zero means "not written" and passes, a non-zero half that
disagrees refuses the mount with `ext4 inode bitmap checksum does not match`,
exactly as its block sibling does. The refusal matters because the allocator
trusts that bitmap: without it a rotted free-inode bitmap can hand out an inode
the bitmap already calls taken, which is two files sharing one inode record -
the corruption class AGENTS' worst-case rule exists for.

**Pins.** A gate fixture test (metadata_csum on, the descriptor's inode halves
zeroed by the fixture, then set to a wrong non-zero word) where the sound
fixture mounts and the wrong half answers that exact message; an env referee
(`MPOS_EXT4_FS_OK_IMG` mounts and lists, `MPOS_EXT4_IMAP_BAD_IMG` is refused at
mount), both printed by `probe-ext4-inode-csum.sh` with e2fsck's own verdicts.
Counterfactuals measured with the new check disabled: the gate test panics
`an inode bitmap that disagrees must not mount` and the env test the same at
`src/vfs/ext4/mod.rs:7907`.

**Gate** `build/gate-xattr29.log` exit 0: stage 1 **1494** host tests, 0 failed (61.2 s); x86_64 `pass=362 fail=0` (kunit 52/0, exit 33); aarch64 `pass=356 fail=0` (kunit 51/0, lanes ended on `=== END`); clippy every arm recorded, depgraph ratchet test ok, both fmt workspaces rustfmt's own shape, fuzz 23 targets (11 corpus, 12 smoke).

**Named, not approximated.** The bitmap's **contents** are still trusted
against the descriptor's free counts - this verifies the bytes are the bytes
the descriptor was stamped with, not that their popcount is `bg_free_*`
(e2fsck cross-checks that; a count disagreement is still a mount the driver
accepts); the `GDT_CSUM` variant's fold length mirrors the writer, which predates
this item and is not re-measured here; the orphan file's own bitmaps have no
reader yet (§3.64/§3.65 named the orphan file); the guest root images carry no
`metadata_csum`, so the door is inert on a normal boot; the journal's
checksum feature stays refused (§3.60).

## §3.68 The descriptor's free counts are cross-checked against their bitmaps (item 393)

§3.67 left this named: the descriptor walk verified the two bitmap *checksums*
but still trusted the two free *counts* the same descriptor carries. A count
one off is exactly what a crash between a bitmap block and the descriptor
block leaves on an unjournaled volume - the allocator then answers `ENOSPC`
on an empty group, or hands out a bit the map already calls taken.

Measured with e2fsprogs on a 16M `mke2fs -b 1024 -I 256 -O ^has_journal`
image (metadata_csum on: incompat `0x22c2`, checksum seed `0xe79226e6`): the
superblock's block 1024 region and group 0's descriptor at 2048, bitmaps at
blocks 130 and 132, `blocks_per_group` 8192, `inodes_per_group` 2048.
- Clean image: `e2fsck -fn` rc 0.
- Group 0 free-inode count `2036 -> 2037` (descriptor `@14`), descriptor
  checksum recomputed so only the count is wrong: `e2fsck -fn` rc 4,
  `组 #0 的可用 inode 计数错误 (2037, counted=2036)。`
- Group 0 free-block count `7020 -> 7021` (descriptor `@12`), descriptor
  checksum recomputed: rc 4, `组 #0 的可用块计数错误 (7021, counted=7020)。`
The counts are in the descriptor's plain `u16` fields (`@12`/`@14`, high half
`@44`/`@46` when the volume is 64-bit) and do not depend on which checksum
feature the volume promises.

**Implementation.** `crates/ext4/src/util.rs` grew `bits_set(bytes, bits)` -
the one bits of the first `bits` bits, in the bitmaps' little-endian order,
with a unit test (`a_bitmap_counts_only_the_bits_it_is_asked_about`). The
mount's descriptor walk now checks each bitmap's count against the bits it
just read, in the group descriptor's unit:
- blocks: `valid = min(blocks_per_group, blocks_count - first)` where
  `first = first_data_block + group * blocks_per_group`, and the promise is
  `free_blocks == valid - bits_set(bitmap, valid)`. A last group's bitmap has
  bits past the volume; those are not asked about.
- inodes: `valid = min(inodes_per_group, inodes_count - group * inodes_per_group)`
  and `free_inodes == valid - bits_set(inode_bitmap, valid)`.
A disagreement refuses the mount with `ext4 block bitmap disagrees with the
descriptor's free-block count` or `ext4 inode bitmap disagrees with the
descriptor's free-inode count` - the same class as the descriptor's own
checksum: the table lies about the space it describes.

The check is anchored on the volume's promise, not the descriptor alone: it
runs when that bitmap's checksum word is filled (nonzero), i.e. on a volume
that asks to be trusted from its own folded bytes; a zero half means "not
written yet" exactly as it does for the checksum, and the lazy/legacy form is
exempt. The fixture had to become honest for the pin: `stamp_bitmap_sums`
writes the two bitmap checksum halves a `metadata_csum` fixture would carry,
and the two count-test fixtures add a wrong count on top.

**Pins.** Gate test `a_volume_whose_free_counts_disagree_with_its_bitmaps_is_
refused`: a checksummed fixture with a sound bitmap mounts, the same fixture
with `free_inodes` one high refuses with the inode message, and with
`free_blocks` one high with the block message. Real-image referee
`a_volume_whose_free_counts_disagree_with_its_bitmaps_is_refused_on_a_real_
image` (`MPOS_EXT4_COUNT_OK_IMG`, `MPOS_EXT4_COUNT_BAD_INO_IMG`,
`MPOS_EXT4_COUNT_BAD_BLK_IMG`): the probe script builds the metadata_csum
image, patches each count, recomputes the descriptor checksum, and prints both
`e2fsck -fn` verdicts; the clean image mounts and the two corrupted ones are
refused with their messages. `bits_set` has its own unit pin.

**Counterfactual.** With the two count checks short-circuited (`if false &&
...`), the gate test panics `a descriptor whose count disagrees must not
mount` at `src/vfs/ext4/mod.rs:7980`, and the env test panics `a count that
disagrees must not mount` at `:8036`; sources restored afterwards.

**Gate** `build/gate-xattr30.log` exit 0: stage 1 **1497** host tests, 0 failed (54.8 s); x86_64 `pass=362 fail=0` (kunit 52/0, exit 33); aarch64 `pass=356 fail=0` (kunit 51/0, lanes ended on `=== END`); clippy every arm recorded, depgraph unmoved, both fmt workspaces rustfmt's own shape, fuzz 23 targets (11 corpus, 12 smoke).

**Named, not approximated.** A volume with no checksum feature at all gets no
mount-time count cross-check (nothing in it promises its bitmaps, and the
writer is its only count author - e2fsck still checks it offline); the
superblock's own total free counts are not cross-checked against the groups,
only each descriptor's; trailing bits of a last group are ignored by
construction; bigalloc's cluster counts remain refused; the orphan file's own
space accounting has no reader; and atomic rename/operation boundaries,
64-bit/checksummed journals, deep htree and the crypto family remain the
standing named gaps (§3.58, §3.66, §3.67).

### 3.69 The superblock's own free totals are advisory (item 394)

`e2fsprogs` prints a correction for the superblock's `s_free_blocks_count` /
`s_free_inodes_count` and exits **zero**. On a 16M `mke2fs -b 1024 -I 256 -O
^has_journal` metadata_csum image (seed `0xe79226e6`, superblock totals 15082
blocks / 4084 inodes, superblock checksum `0x8c1e0d68`), patching either total
one high and recomputing the superblock checksum gives

    $ e2fsck -fn sbad_ino.img ; echo $?
    可用 inode 计数错误 (4085, counted=4084)。
    0

    $ e2fsck -fn sbad_blk.img ; echo $?
    可用块计数错误 (15083, counted=15082)。
    0

Even a hundred-off inode total (`4184` against `4084`) leaves rc 0. This is the
opposite of a *group descriptor's* count, which is a verdict (item 393: rc 4,
`组 #0 的可用 inode 计数错误`). The probe script prints all four images and
their verdicts (`docs/notes/probes/probe-ext4-inode-csum.sh`, the section after
"a group's free counts against its bitmaps").

So the group descriptors are the authority and the superblock's totals are a
derived convenience: a driver that reported from them, or refused the mount
over them, would be stricter than the reference tools and would lie about a
volume `e2fsck` calls clean. This driver already does the right thing on both
halves - `Ext4Fs::statfs` sums `Group::free_blocks` / `Group::free_inodes`
(each of which the mount has just cross-checked against its bitmap when that
bitmap carries a checksum), and every allocation goes through `bump_free` on a
descriptor - so the item lands as a **measured non-gap**, with a pin that
would fail if the report ever started reading the totals:

- the fixture test `a_superblock_total_that_disagrees_with_its_groups_does_not_change_the_report`
  patches both totals one high and asserts `statfs` still reports the
  descriptors' sum, then creates a file and asserts the report falls by one;
- the real-image half `..._on_a_real_image` mounts the clean image and the two
  patched copies (`MPOS_EXT4_TOTAL_OK_IMG`, `_BAD_INO_IMG`, `_BAD_BLK_IMG`,
  all built by the probe script) and requires the same report from all three,
  plus the same one-inode movement on a create.

Counterfactual, measured by temporarily reporting the superblock's words from
`statfs`: the fixture test panics `left: (113, 21) right: (112, 20)` at
`src/vfs/ext4/mod.rs:8066`, and the real-image test `left: (15082, 4085) right:
(15082, 4084)` at `:8100`.

**Named, not approximated**: this driver does not *repair* a stored total (a
mount is not a writer of the superblock's convenience words); a volume with no
checksum feature still gets no mount-time bitmap/count cross-check at all
(§3.68); the superblock's totals are otherwise unconsumed, so a wrong one has
no effect beyond what this pin states; the journal, orphan file, operation
boundaries, 64-bit journals, bigalloc, deep htree and the crypto family stand
as named in the items above.

**Gate** `build/gate-xattr31.log` exit 0: stage 1 **1499** host tests, 0 failed (54.1 s); x86_64 `pass=362 fail=0` (kunit 52/0, exit 33); aarch64 `pass=356 fail=0` (kunit 51/0, lanes ended on `=== END`); clippy within ratchet, depgraph unmoved, both fmt workspaces rustfmt's own shape, fuzz 23 targets (11 corpus, 12 smoke).

### 3.70 The orphan file is a cleanup job, not a refusal (item 395)

The classic orphan list (`s_last_orphan`, inode 11) is not what modern volumes
keep: `mke2fs` gives them an **orphan file** (`compat` bit 12, inode 12 by
default at `s_orphan_file_inum`, byte 640) and marks it dirty with
`ro_compat` `orphan_present` (bit 16) when an inode was unlinked while still
open and the machine went down. Item 392's neighbour list had `orphan_present`
as a *refused* feature, so such a volume could not be mounted at all - the
mount would have called a volume `e2fsck` repairs in a second a stranger.

Measured shape (16M `mke2fs -O orphan_file`, 1K blocks / 256-byte inodes,
`metadata_csum` on, seed `0x03ca0147`): inode 12 is an extent-mapped regular
file of 32 blocks (`EXTENTS (0-31):1172-1203`), every block an array of 32-bit
inode numbers followed by an eight-byte tail - `EXT4_ORPHAN_BLOCK_MAGIC
0x0b10ca04` then a CRC-32C. The checksum is the volume seed, the orphan file's
inode number, its generation, the block number as a little-endian 64-bit word,
then the 1016 entry bytes: recomputing it over the library's all-zero block
gives the stored `0xe1105af6`. A crafted volume whose block names inode 13
(generation 0, block 1172, entry bytes `[13, 0...]`) gets `0x12124034` - the
word `e2fsck -fy` accepts before it prints `正在清除孤立的 inode 13 (...)`.
After that run the entry is zero, inode 13 keeps its mode but has `links 0`,
`size 0`, `blocks 0` and a deletion time, the file keeps its size, and
`orphan_present` is clear; a following `e2fsck -fn` is rc 0.

(The first craft failed `e2fsck -fy` with rc 9 because patching inode 13's link
count without recomputing its *inode* checksum left the volume lying about
itself: `ext2fs_read_inode_full: inode 校验和与 inode 不符`. The referee's
order is the same one this driver's writer uses.)

So the driver treats the feature as work: `Super` now carries
`orphan_file_ino` / `orphan_present`; `ROCOMPAT_ORPHAN_PRESENT` moved from
the refused set to the supported one; the mount, **after** any journal replay,
runs `Core::clean_orphan_file` - read each block through the extent tree,
require the magic and the volume's CRC, free every inode it names through the
ordinary `free_inode` (which also gives its xattr storage back, item 376),
reject an entry that names a live inode (that is a contradiction, not a stale
record), clear each block's entries with a fresh tail, and clear
`orphan_present` (recomputing the superblock checksum) last, then barrier. A
crash mid-way leaves a smaller, still-true job for the next mount. A cleanup
that cannot finish sets a sticky `orphan_failed`, keeps the volume read-only
and prints the notice under `target_os = "none"` - the shape a failed journal
replay takes (§3.61).

Pins: `crates/ext4/src/orphan.rs` (measured all-zero and one-entry vectors;
`clear` reproduces `0xe1105af6`; wrong magic/checksum refused; the no-checksum
volume accepts on the magic alone); the fixture test
`an_orphan_file_is_released_at_mount_and_its_bit_cleared` (inode 10 crafted
orphan-shaped, one entry; mount is writable, inode 10 has `links/size/blocks`
zero and a deletion time, the entry is zero, `orphan_present` is clear, and a
second mount has nothing left to do); the real-image referee
`..._on_a_real_image` (`MPOS_EXT4_ORPHAN_IMG`, built and refereed by the probe
script: the crafted volume's `e2fsck -fy` releases the same inode, the driver
mounts a fresh copy writable, clears the entry and the bit, and `e2fsck -fn`
on the mounted image exits 0). Counterfactual, measured by making the mount
skip the cleanup: the fixture test panics `the entry is cleared  left: 10,
right: 0` at `src/vfs/ext4/mod.rs:8205`.

**Named, not approximated**: the classic `s_last_orphan` list (inode 11) is
not processed - `mke2fs` writes the file form on current layouts, and a volume
carrying the old chain is refused by its absence as before; an orphan entry
whose inode is still linked refuses the cleanup rather than guessing; the
orphan file's own blocks are kept (as `e2fsck` leaves them, not truncated
away); and the standing gaps - operation boundaries/atomic rename,
64-bit/checksummed journals, bigalloc, deep htree, the crypto family, EA
sharing - remain (§3.58, §3.66, §3.69).

**Gate** `build/gate-xattr32.log` exit 0: stage 1 1505/0 (54.74 s), x86_64 `pass=362 fail=0` (kunit 52/0), aarch64 `pass=356 fail=0` (kunit 51/0, ended on `=== END`), clippy within ratchet, depgraph unmoved, both fmt workspaces clean, fuzz 23 targets (11 corpus, 12 smoke).


## §3.71 The classic orphan list is released at mount (item 396)

Item 395 released the *orphan file*; the older shape of the same job is one
word in the superblock and a chain through the inodes themselves. `s_last_orphan`
sits at superblock byte **232** (right after `s_journal_dev`; the header's
`/*0e0*/ s_journal_inum` / `s_journal_dev` / `s_last_orphan` run is 4-byte
aligned there, and a craft written at the wrong offset is what taught the
offset: at 188 the word lands in `s_hash_seed`, e2fsck then reports
`发现了曾属于损坏的孤立链表的 inode` and `-fy` cannot make a clean volume);
each inode on the list keeps its mode, has `i_links_count` zero, and stores the
**next** orphan's number in `i_dtime`; zero ends the chain.

Measured with e2fsprogs on a 16M `mke2fs -b 1024 -I 256 -O
^has_journal,^metadata_csum,^orphan_file` image (`build/xprobe-last/c3.img`):
two hand-built entries (13 -> 14, 14 -> 0, both `0100644`, links 0, size 0) and
`s_last_orphan = 13` make `e2fsck -fy` exit 0, printing

```
正在清除孤立的 inode 13 (uid=0, gid=0, mode=0100644, size=0)
正在清除孤立的 inode 14 (uid=0, gid=0, mode=0100644, size=0)
```

after which `s_last_orphan` is 0 and both inodes are freed (mode kept, links /
size / blocks zero, `i_dtime` set to the cleanup time); a following
`e2fsck -fn` exits 0. A read-only `e2fsck -fn` on the same dirty volume exits 4
with `Inode 13 位于孤立的 inode 列表中。已忽略.` and `已删除 inode 14 的删除
时间为零` - read-only cannot fix the chain, so the referee for the driver is,
as in §3.70, a `-fn` run **after** the mount.

The mount now does the same, after the orphan file (the order Linux's own
cleanup runs in): walk from `s_last_orphan`, bounded by a visited set and the
volume's inode count, refuse a chain that loops, leaves the volume, names a
live inode, or names a never-used inode, free each orphan through `free_inode`
(its xattr storage too), then clear the superblock word (recomputing the
superblock checksum when `metadata_csum` is on) and barrier. A cleanup that
cannot finish is sticky read-only through the same `orphan_failed` bit item 395
added.

Pins: `Super` gained `last_orphan` (parsed at byte 232) with a fixture test
that builds the two-inode chain in `format_ext4` and asserts the head word is
cleared and both inodes freed (twice: a second mount finds nothing to do); a
real-image referee (`MPOS_EXT4_LAST_ORPHAN_IMG`, crafted by
`docs/notes/probes/probe-ext4-inode-csum.sh`) whose mounted copy `e2fsck -fn`
calls clean; the probe prints the `-fy` referee's two cleanup lines, the
post-state (`s_last_orphan 0`, both links 0 with dtime set) and the pin path.

Counterfactual (skip the cleanup): the fixture test dies
`s_last_orphan is cleared  left: 9, right: 0` at `src/vfs/ext4/mod.rs:8318`;
the pre-fix shape is the reference tool's own read-only refusal, which is what
a volume would keep saying instead of becoming usable again.

Named, not approximated: an orphan chain crossing a `metadata_csum` volume is
covered (the word and inode checksums are recomputed on the way out), but the
chain is walked in one pass with no `EXT4_ORPHAN_LIST` per-inode flag check
beyond links/mode, `s_last_orphan` is not validated against the orphan-file
feature's own records, and the standing gaps - operation boundaries/atomic
rename, 64-bit/checksummed journals, bigalloc, deep htree, the crypto family,
EA sharing - remain (§3.58, §3.70).

**Gate** `build/gate-xattr34.log` exit 0: stage 1 1507/0 (37.88 s), x86_64 `pass=362 fail=0` (kunit 52/0), aarch64 `pass=356 fail=0` (kunit 51/0, ended on `=== END`), clippy within ratchet, depgraph unmoved, both fmt workspaces clean, fuzz 23 targets (11 corpus, 12 smoke). The first full run (`build/gate-xattr33.log`) was red on one documented `t-ns-pid` hang (`timeout=120s` after `the first child is pid 1 to itself`, lane 5); the x86_64 arm alone then ran green (`build/gate-xattr33-x86.log`, pass=362/0, stage 1 1507/0), and the re-run of the whole gate was clean.

## §3.72 A bigalloc volume mounts read-only, and its units are clusters (item 397)

`bigalloc` is a `RO_COMPAT` feature (bit 9) that had been in the refused set
since the first feature table: it changes what a block bitmap bit *is*. The
measurement (`build/xprobe-bigalloc/`, and the probe script's new bigalloc
section) on a 32M image made by
`mke2fs -q -F -t ext4 -b 1024 -C 16384 -O bigalloc,^has_journal`:

| field | value | unit |
|---|---|---|
| block size | 1024 | bytes |
| cluster size | 16384 | bytes (`s_log_cluster_size` @28 = 4) |
| blocks per group | 131072 | blocks |
| clusters per group | 8192 | clusters |
| `s_first_data_block` | **0** | blocks (clusters start at block 0) |
| block bitmap block | 18 | one bit per **cluster** (1024 bytes = 8192 bits) |
| descriptor `free_blocks` @12 | 2008 | **clusters** (the popcount's complement) |
| superblock `free_blocks` @12 | 32128 | **blocks** (= 2008 x 16) |

Two format facts followed from that and cost a mount each:

- **The superblock's block does not come from `s_first_data_block`.** The
  superblock is always at byte 1024, which is block 1 on a 1 KiB filesystem
  and block 0 on the larger ones; a `bigalloc` 1 KiB volume reports
  `s_first_data_block = 0` while its superblock is still in block 1 and its
  group descriptors in block 2. Deriving the superblock's position from
  `s_first_data_block` put the descriptor table on the superblock's own
  bytes (read back as pointers like `562949953423360`), so `sb_block` and
  `sb_off` are now `1024 / block_size` and `1024 % block_size`, and the
  descriptor block is `sb_block + 1 + offset / block_size` in the three
  places that read it (`Super::parse`, `Core::group`, the mount's verifier).
- **The group's "eight units per KiB" rule is in units, not blocks.** The
  standard group is 8 * block_size allocation units: blocks normally,
  clusters here (131072 blocks = 8192 clusters x 16). The check now divides
  by `blocks_per_cluster()` and refuses a group count that is not a whole
  number of clusters with `ext4 clusters-per-group is not the standard
  eight per KiB`.

The feature is accepted (`ROCOMPAT_BIGALLOC` moved into the supported set),
`Super` carries `log_cluster_size` and `blocks_per_cluster()`, and the mount
is **read-only**: every allocation path here reserves blocks while this
volume's bitmaps and descriptor counts are clusters, so a write would charge
the wrong map. The file data itself is unaffected - extents name blocks and
`block_is_live` compares block numbers - so files read through the extent
tree exactly as on an ordinary volume. The verifier is cluster-aware: the
bitmap's checksum folds `clusters_per_group / 8` bytes (smaller than the
page), and the free-count cross-check counts valid clusters
(`ceil(valid_blocks / ratio)`) against the descriptor's cluster count, with
its own message. `statfs` multiplies the descriptor's cluster count by the
ratio, so a report is in blocks - the unit `f_blocks`/`f_bfree` carry in
both this kernel's door and the reference tools (measured: 2008 clusters on
the descriptor and 32128 blocks in the superblock are the same free space).

Pins: `a_bigalloc_volume_mounts_read_only_and_reports_blocks` converts the
128-block fixture to two-block clusters (block bitmap rewritten as eight
used clusters, descriptor 56 clusters, superblock 112 blocks, every
`metadata_csum` field stamped) and asserts read-only, the seeded file's
bytes, and `statfs` `bfree == 112`; its real-image half
(`MPOS_EXT4_BIGALLOC_IMG`) does the same on the `mke2fs` image, with
`bfree == 32128`. The probe script builds that image and prints the
descriptor/bitmap/superblock units beside `e2fsck -fn: rc=0`, extending the
pin line. Counterfactual: with the unit arithmetic forced back to blocks
(`let ratio = 1`), both pins fail at mount with
`ext4 block bitmap disagrees with the descriptor's free-block count` - the
volume that reads today would have been refused, and the code that reads it
is the cluster branch.

Named, not approximated: writes on a bigalloc volume (a cluster allocator,
one bitmap bit covering several blocks, and `i_blocks` accounting in
clusters of the file's own unit); bigalloc on 4 KiB blocks and cluster sizes
other than the measured 16 KiB; sparse/dense group edge cases beyond the
measured last group; and the standing gaps (operation boundaries/atomic
rename, 64-bit/checksummed journals, deep htree, the crypto family, EA
sharing) remain (§3.71).

**Gate** `build/gate-xattr35.log` exit 0: stage 1 1509/0 (58.59 s), x86_64 `pass=362 fail=0` (kunit 52/0), aarch64 `pass=356 fail=0` (kunit 51/0, ended on `=== END`), clippy within ratchet, depgraph unmoved, both fmt workspaces clean, fuzz 23 targets (11 corpus, 12 smoke).

## §3.73 A depth-2 extent tree is read (item 398)

A file written often enough leaves its inode naming an **index** block rather
than extents: the root's `eh_depth` is 2, its single entry gives a leaf block,
and that leaf gives the data. The reader has always followed `eh_depth`
(`extent_lookup` loops on `ext_index`/`ext_load` until depth 0); what was
missing was a shape to pin it against, and a real image is the only honest
source.

**Measured** on `mke2fs -q -F -t ext4 -b 1024 -I 256 -O ^has_journal` (32M),
with a 2 MiB file whose even 1 KiB blocks are `0xab` and odd blocks are zero,
then 1024 `debugfs punch f <n> <n>` calls on the odd blocks: the inode's root
comes out magic `0xf30a`, one index entry, **`eh_depth` 2**, naming block 2666;
`debugfs stat` reports 8.3 % non-contiguous and `e2fsck -fn` exits 0. The
driver read the whole 2 MiB byte-for-byte through the two levels.

**Implementation**: none was needed. `extent_lookup` walks index nodes at any
depth up to `EXTENT_MAX_DEPTH` (5); `extent_tree_ok` (item 391) stack-walks
every node, so on a checksummed volume the index blocks are verified too; and
`ext_ensure_node` inserts and splits at any level, so the writer can build the
same shape.

**Pins**: the fixture test `a_depth_two_extent_tree_is_read_through_its_index`
patches inode 11's root into depth 2 (one index naming block 60, two leaves
naming the two data blocks) and reads `b"hello world"` through it; the real
image test `a_deep_extent_tree_is_read` (`MPOS_EXT4_D2_IMG`) reads all 2 MiB and
compares every block; the probe script builds the image and prints its depth,
its index entry and `e2fsck -fn: rc=0`.

**Counterfactual**: `if depth > 1 { return None }` in `extent_lookup` makes the
fixture pin answer eleven zero bytes (`left: [0, ...]`, `right: "hello world"`)
- the pin measures the second level, not an accident of layout.

**Gate** `build/gate-xattr36.log` exit 0: stage 1 1511/0 (54.07 s), x86_64 `pass=362 fail=0` (kunit 52/0), aarch64 `pass=356 fail=0` (kunit 51/0, ended on `=== END`), clippy within ratchet, depgraph unmoved, both fmt workspaces clean, fuzz 23 targets (11 corpus, 12 smoke).

**Named, not approximated**: growing a tree to depth 2 was not exercised - the
writer's split path supports it, but the fixture's allocator hands out adjacent
blocks that merge into one extent, so a depth-2 write needs a fragmented
allocator before it can be pinned; trees beyond `EXTENT_MAX_DEPTH` are refused
by the reader rather than walked; and the standing gaps (operation
boundaries/atomic rename, 64-bit/checksummed journals, deep htree, the crypto
family, EA sharing) remain (§3.72).

## §3.74 A full root splits, and the tree grows to depth 2 (item 399)

A tree gets deeper by exactly one path: the root runs out of entries, its
entries move into a fresh block, and the root becomes an index over two
children (`ext_grow_root`). Item 398 measured *reading* a depth-2 tree on a
real image; this is the *writing* half, pinned where a real allocator cannot
produce it.

**Why the fixture**: a real image's allocator hands out adjacent blocks, and
the writer merges physically adjacent runs into one extent, so hundreds of
writes become one extent and no split ever happens. The pin therefore crafts
the precondition directly: inode 13 is a file whose root (`eh_depth` 1) holds
**four** index entries - the most a 60-byte `i_block` can - each naming a leaf
holding all **84** entries a 1 KiB leaf block can. Writing logical block
`4*84` inserts an extent just past the last leaf: the leaf is full, splits;
the root is full, splits; `ext_grow_root` runs.

**Measured on the fixture** (all 84-entry leaves and index entries verified by
the assertions): the write succeeds, the inode's root becomes `eh_depth` 2
with two entries, the header keeps its `0xf30a` magic, and reading the written
logical block returns the bytes just written. The fixtures' free-block bitmap,
counts and inode bitmap are left as the format fixture had them; the crafted
tree itself is not checksummed because the fixture is not a `metadata_csum`
volume.

**Counterfactual**: `if depth + 1 > 1` in `ext_grow_root` (instead of
`EXTENT_MAX_DEPTH`) refuses the same write with `FileTooBig` at
`src/vfs/ext4/mod.rs:7543` - the pin measures the root split, not an accident
of the crafted leaves.

**Gate** `build/gate-xattr38.log` exit 0: stage 1 1512/0 (38.79 s), x86_64 `pass=362 fail=0` (kunit 52/0), aarch64 `pass=356 fail=0` (kunit 51/0, ended on `=== END`), clippy within ratchet, depgraph unmoved, both fmt workspaces clean, fuzz 23 targets (11 corpus, 12 smoke). The first run (`build/gate-xattr37.log`) was red only on `t-thread-join timeout=120s` in the aarch64 arm - the same six-lane stall recorded in §3.63, whose arm re-runs have been green; the run below is green.

**Named, not approximated**: the same growth was not exercised against a real
image: doing so needs an image whose allocator has been fragmented by hand
(mark alternate blocks used, then write ~340 blocks through the driver) so
that the root can fill; item 398's probe shows the read half of an unjournaled
`debugfs`-fragmented image, and a writer-side real-image referee remains a
named gap. Trees past `EXTENT_MAX_DEPTH` (5) are refused with `FileTooBig`;
the standing gaps (operation boundaries/atomic rename, 64-bit/checksummed
journals, deep htree, the crypto family, EA sharing) remain (§3.73).


## 3.75 Sharing one hidden inode between attributes (item 400)

**What was measured, and why sharing is a cache question.** The *format* can
carry one value in one inode named by two entries - §3.52d measured that
shape: the inode's count lives in the two words `i_ctime` (high half) and
`i_version` (low half), and an `e2fsck -fn` accepts a hidden inode named by
two attributes at count 2, charging each parent the inode's data sectors in
its own `i_blocks`. What the format does **not** carry is an index from a
value's bytes to the inode that already holds them. Linux keeps that index in
memory (the `s_ea_inode_cache` its policy comments name); a mount can only do
the same. So this item is not "a new format field": it is the same policy the
reference kernel has, over storage the format already had.

**What the mount now does.** `Core::ea_inodes` is a bounded map from a
value's CRC-32C to the number of a hidden inode this mount has seen. It is
learned in two places that already compute that CRC: `read_ea_inode` (a
verified read - the `attrs()` door reads every value it returns, so a list,
a get or a read-modify-write of one file seeds the index) and
`create_ea_inode` (the inode this mount made). When `store_xattrs` is about to
create an inode for a value, it first asks the index; a candidate is used only
if (a) no entry in this call already names it, (b) it still holds exactly
these bytes (`read_ea_inode` re-checks the inode's size and its `i_atime` CRC,
and the bytes are compared), and (c) its count can be written. A candidate
that fails any test is skipped, and a fresh inode is made. The second entry's
`e_value_inum` then names the first inode and its count moves to 2
(`borrow_ea_inode` writes the count in the same single-record edit the other
metadata writes use).

**The old-reference transfer.** The tricky case is a value that moves from one
attribute to another in the same call: the borrowed inode was also named by
the record the commit is replacing. After the commit, an inode that is both
still named and was borrowed in this call has one extra reference to give
back, so it is released once there (`borrowed.contains(&ea)` in the old-inode
release loop) - otherwise the old entry's reference would be leaked. This is
why the count, not the byte comparison, is what the release side has to
track.

**Failure paths.** A borrowed inode is released (count decremented) on every
failure path exactly like a created one is freed; a share never survives a
failed commit, and a crash between the borrow and the commit leaves a count
that is one too high - a leak e2fsck reports, never a dangling name (§3.52d).

**Pins.** The fixture test `an_identical_value_is_shared_by_one_hidden_inode`
sets one 2000-byte value on two files: the second entry names the first
inode (not a new one), the count is 2, both parents carry the same `i_blocks`,
removing one attribute leaves count 1 and the other value readable
byte-for-byte, and removing the last frees the inode (`size/links/blocks ==
0`). The writer env test extended with `xs1`/`xs2` writes the same shape on a
real `mke2fs -O ea_inode` image, and the referee runs: `e2fsck -fn` clean,
`debugfs ea_list xs1`/`xs2` both print `user.same (2500)`, the probe prints
that pair in its `=== E` section. Counterfactual: with the index lookup
replaced by `None::<u32>`, the fixture test fails
`an identical value shares the hidden inode it already lives in  left: 16
right: 15` - two inodes for one value.

**Gate.** `build/gate-xattr39.log` exit 0: stage 1 1513/0 (54.89 s), x86_64
`pass=362 fail=0` (kunit 52/0), aarch64 `pass=356 fail=0` (kunit 51/0), clippy
within ratchet, depgraph unmoved, both fmt workspaces clean, fuzz 23 targets
(11 corpus, 12 smoke).

**Named, not approximated.** The index is per-mount and bounded
(`MAX_CACHED_EA_INODES` = 64): after a remount a duplicate value is shared only
be if something read the first file's value (or listed it) first; a volume
that is only written never shares beyond the inodes this mount made. There is
no on-disk index to do better without inventing a field Linux does not have.
A value that appears twice in one call is not shared with itself (the
same-call exclusion above). The standing gaps (operation boundaries/atomic
rename, 64-bit/checksummed journals, deep htree, the crypto family, bigalloc
writes) remain (§3.73, §3.74).


## 3.76 A block size is the superblock's word (item 401)

**What was measured.** ext4 logs its block size at superblock byte 24 as
`log2(blocksize / 1024)`: `0` for 1 KiB, `1` for 2 KiB, `2` for 4 KiB, and the
twin fragment word at 28 must repeat it without bigalloc. A `mke2fs -q -F -t
ext4 -b 4096 -I 256 -O ^has_journal,ea_inode` image on 64M therefore has
`Block size: 4096`, `Inode size: 256`, its superblock still starting at **byte
1024 inside block 0**, and every other position (group descriptor table,
bitmaps, inode table, an external xattr block, the journal's blocks) measured
in 4 KiB blocks. `e2fsck -fn` is clean.

**Why this needed a pin rather than a fix.** The arithmetic was already
derived: `Core::block_size()` is `1024 << sb.log_block_size`, `sb_block`/
`sb_off` are derived from it (item 397 had to fix the group descriptor's
position when that derivation was wrong), and `block_units` divides the
block's sectors out of its unit. But nothing in the default sweep used a
block size other than 1 KiB, so a future edit could hardcode `1024` in one
place and pass every test. The pin closes that hole.

**Pins.** Crate test `a_block_size_is_derived_from_the_superblock_word`: a
minimal superblock with `log_block_size` 2 parses to `block_size() == 4096`,
`blocks_per_cluster() == 1`, `sb_off == 1024`, `sb_block == 0`; 1 gives 2048;
3 is refused with `ext2 block size above 4096 is unsupported` (the group's
eight-units-per-KiB rule is set to match - 32768 blocks per group at 4 KiB).
Env test `a_four_kilobyte_volume_reads_its_file` (`MPOS_EXT4_B4K_IMG`): the
probe's 4 KiB image mounts, `block_size()` is 4096, and file `f` reads `hi\n`.
The probe's new `=== J` section makes the image (64M, `^has_journal,ea_inode`),
prints the block/inode sizes and the `log_block_size` word, and runs
`e2fsck -fn` (clean) - and handing the same path to `MPOS_EXT4_XATTR_OUT`
exercises the writer at this block size: the writer env test's external block,
hidden inode, four-KiB-value and shared-value paths all ran, and `e2fsck -fn`
stayed clean on the resulting image (`build/b4k/ref.img`); the probe's `=== E`
referee on it rc 0.

**Journal at 4 KiB.** A `mke2fs -b 4096 -O ea_inode` (journal on) image was
driven through the same writer env test: `e2fsck -fn` rc 0 and `debugfs
logdump -a` printed `Journal starts at block 0, transaction 14` - the writer's
transaction, at this block size.

**Counterfactuals.** Hardcoding `Super::block_size()` to 1024 fails the crate
test with `left: 1024 right: 4096`; hardcoding `Core::block_size()` to 1024
fails the env test with `the block size follows the superblock  left: 1024
right: 4096` - the pins name the derivation, not the constant.

**Gate.** `build/gate-xattr40.log` exit 0: stage 1 1515/0 (50.87 s), x86_64
`pass=362 fail=0` (kunit 52/0), aarch64 `pass=356 fail=0` (kunit 51/0), clippy
within ratchet, depgraph unmoved, both fmt workspaces clean, fuzz 23 targets
(11 corpus, 12 smoke).

**Named, not approximated.** The default sweep still builds 1 KiB fixtures and
the 4 KiB volume is an env image; 2 KiB is parsed and its arithmetic pinned but
no image is exercised; an 8 KiB log word is refused, and a 64 KiB block is
rejected by e2fsprogs on this host before the driver sees it. The 4 KiB volume
was not exercised through `inline_data`, bigalloc or a dirty journal replay -
those features are separately gated and are recorded as standing gaps
(operation boundaries/atomic rename, 64-bit/checksummed journals, deep htree,
the crypto family, bigalloc writes).

**§3.77 The other block sizes, and the features whose numbers move with them (item 402).** Item 401
measured one 4 KiB volume and named what it left: 2 KiB parsed but not exercised, and 4 KiB never
combined with `inline_data` or `bigalloc`. Measured here, e2fsprogs only (`build/xattr-probe-k`,
probe `=== K`):

| image | recipe | measured |
|---|---|---|
| 2 KiB blocks | `truncate -s 64M`, `mke2fs -q -F -t ext4 -b 2048 -I 256 -O ^has_journal,ea_inode`, `debugfs write p2k.txt f` | `Block size: 2048`, `Inode size: 256`, `e2fsck -fn` rc 0 |
| 4 KiB + `inline_data` | `mke2fs -q -F -t ext4 -b 4096 -I 256 -O inline_data,^has_journal,^metadata_csum`; `small` = 20 bytes, `tiny` = 1 byte, `mkdir d` | `small` flags **0x10000000**, `Size: 20`; `e2fsck -fn` rc 0 |
| 4 KiB + `bigalloc` | `mke2fs -q -F -t ext4 -b 4096 -C 65536 -O bigalloc,^has_journal` on 128M | `Block size: 4096`, `Cluster size: 65536`, clusters/group 32768 (eight units per KiB again), `Free blocks: 32528`, `e2fsck -fn` rc 0 |

What this pins, and why the three are one item rather than three: every number the driver derives
comes from the superblock's own words, and the matrix is where two of them interact - `block_size`
(the log word) and `blocks_per_cluster` (the bigalloc log word) - while the inline body is deliberately
block-size free (its 60 bytes are the inode record's `i_block`, the rest is the `system.data` value,
§3.59), so a block size anywhere in that path would show up as a wrong body rather than a wrong offset.

Pins: the env tests `a_two_kilobyte_volume_reads_its_file` (`MPOS_EXT4_B2K_IMG`; `block_size() ==
2048`, `f` == `two-kilo blocks\n`), `a_four_kilobyte_inline_data_volume_reads_inline_files`
(`MPOS_EXT4_B4K_INLINE_IMG`; read-only, `small` == `inline on four-kilo\n`, `tiny` == `x`, dir `d`
lists `.`/`..`), and `a_four_kilobyte_bigalloc_volume_mounts_read_only` (`MPOS_EXT4_B4K_BIGALLOC_IMG`;
read-only, `blocks_per_cluster() == 16`, `statfs.bsize == 4096`, `bfree == 32528`, `f` reads whole).
The probe makes all three images and prints the pins; the 4 KiB ones hand the same image to
`MPOS_EXT4_XATTR_OUT` as the writer referee - the 2 KiB image accepts the whole writer (external
block, hidden inode, value of two blocks, shared value) and `e2fsck -fn` stays clean on both.

Counterfactual for the combination (the two-derivation ones are item 401 and item 397's): disabling
the inline-record branch in `Ext4Ino::read_at` (`if false && data.flags & FS_INLINE_DATA_FL != 0`)
makes the 4 KiB inline test panic `the inline body` (the block-map path answers zeros for the
unallocated blocks); source restored from `build/mod.rs.item402`.

**Gate.** `build/gate-xattr41.log` exit 0: stage 1 1518/0 (49.84 s), x86_64 pass=362 fail=0
(kunit 52/0), aarch64 pass=356 fail=0 (kunit 51/0), clippy within ratchet, depgraph unmoved, both
fmt workspaces clean, fuzz 23 targets (11 corpus, 12 smoke).

**Named, not approximated.** The sweep's own fixtures stay 1 KiB (these three are env images, as the
4 KiB one has been since item 401); 4 KiB with a dirty-journal replay is still not exercised (the
journal-at-4-K run above was a clean volume); a 64 KiB block size is rejected by e2fsprogs on this
host and 8 KiB is refused by the parse; bigalloc **writes** and operation boundaries / atomic rename,
64-bit or checksummed journals, deep htree growth, and the crypto family remain named gaps.

**§3.78 A dirty journal on a 4 KiB-block volume is replayed at mount (item 403).** Item 401
crossed the block size with a *clean* journal; this item crosses it with a log holding one committed
transaction. The instrument is a hand-crafted image (`build/csum-probe12`, probe `=== L`): a 128 MiB
`mke2fs -q -F -t ext4 -b 4096 -I 256 -O ^metadata_csum` volume, `debugfs write` of a **sixteen-byte**
file onto inode 13 (mke2fs' `orphan_file` takes inode 12, so `f` is 13, and the first craft replayed
into the orphan file's block before that was noticed), then a descriptor/data/commit transaction
written at 4 KiB offsets: the journal inode's extents are `(0,10,23) (10,15,34) (25,4071,2098)`, its
superblock is at physical block 23, and the transaction sits at log blocks 1/2/3 with `s_start = 1`
and the filesystem's `RECOVER` bit set. e2fsprogs replays it (`e2fsck -fy` prints `正在恢复日志`, rc 0,
the target block holds `REPLAYED-AT-4K!`).

The driver then replays it at mount: `f` reads the sixteen replayed bytes, `s_start` is checkpointed
to 0, `s_sequence` moves 1 -> 3 (the measured +2), the volume is writable, and `e2fsck -fn` on the
same image after the mount is **rc 0**. The counterfactual (the replay call answered `Ok(())`
without running) makes the env test panic with the old content still in place -
`left: [79, 76, 68, ...] (OLD-CONTENT-4K!...) right: [82, 69, 80, ...] (REPLAYED-AT-4K!...)`.

Two measurement bugs were paid for and are worth carrying: `debugfs write` leaves the image one byte
short (`134217727` for a 128 MiB image) and at 4 KiB that reads as `设备的物理大小是 32767 块` - every
craft now `truncate`s the image after the write; and a data payload pasted into a `bytearray[0:16]`
slice that is only **fifteen** bytes shortens the whole image by one, which the first crafts did
(the probe's original file was `hi\n`, three bytes, so the replay then changed only three bytes and
the inode's size was never the replayed length - the craft now writes a sixteen-byte original and a
sixteen-byte replay).

Pins: `an_image_the_probe_crafted_replays_at_mount` is the env test
`a_dirty_journal_on_a_four_kilobyte_volume_is_replayed_at_mount` (`MPOS_EXT4_JOURNAL4K_IMG`); the
probe's `=== L` section prints the craft, `e2fsck -fy` on a copy, the replayed content and the pin,
and the referee line to run after a mount. **Gate.** `build/gate-xattr42.log` exit 0: stage 1
1519/0 (49.74 s), x86_64 pass=362 fail=0 (kunit 52/0), aarch64 pass=356 fail=0 (kunit 51/0),
clippy within ratchet, depgraph unmoved, both fmt workspaces clean, fuzz 23 targets (11 corpus,
12 smoke).

**Named, not approximated.** The journal's own superblock is still 8-byte-tag/narrow; 64-bit and
checksummed journals, bigalloc writings, operation boundaries / atomic rename, deep htree growth and
the crypto family remain named gaps.

**§3.79 The legacy `uninit_bg` descriptor fold is measured, and one promise it makes (item 404).**
`GDT_CSUM` (the `uninit_bg` layout) is the older spelling of group-descriptor integrity, and it
carries a *16-bit* checksum plus a promise a `metadata_csum` volume does not have to keep in the same
way: `bg_itable_unused` says how many inodes at the end of the group's table were never written.
Three measured defects came out of mounting a clean `mke2fs -O uninit_bg,^metadata_csum,^has_journal`
image (probe `=== the 16-bit fold` section, `build/csum-probe14`):

- **The fold skips its field.** The word is `crc16(crc16(crc16(~0, uuid), group_le32), desc[..30])` -
  the two checksum octets are not folded in as zeros. Measured against libext2fs' `ext2fs_crc16` on a
  clean image: group 0 with uuid `3f63bf46 950545cb 84fb59ce ee6d5296` and descriptor
  `82000000 86000000 8a000000 6817f407 02000400 00000000 00000000 f4073e99` stores `0x993e`, which
  is the prefix fold; folding the zeroed field answers `0x0ad0`. The driver's `gdt_csum16` did the
  latter, so it refused a volume e2fsck calls clean.
- **A 64-byte descriptor folds its tail too.** On `-O uninit_bg,64bit,^metadata_csum` the same fold
  continues over `desc[32..64]`: group 0's prefix alone answers `0x262b`, and with the tail
  `0xc576` - the word mke2fs wrote.
- **`bg_itable_unused` is a promise the allocator must move.** The reader's verifier now accepted the
  volume, and the first write exposed the second half: taking inode 13 from a group whose descriptor
  promised 2036 virgin tail slots left the count alone, and e2fsck reported
  `组描述符 0 中的未使用 inode 数 2036 为无效值` and `项 "xbig" 引用了 inode 13，但该 inode 位于组 0
  的未使用的 inode 区`. `push_itable_high_water` began with `if !self.sb.has_64bit { return; }`, but
  the field exists on every `uninit_bg` layout - a u16 at offset 28 even in a 32-byte descriptor. It
  now runs for `has_64bit || has_gdt_csum || has_metadata_csum`, and a mount leaves the image with
  `itable_unused` 2036 -> 2028 and `free_inodes` 2036 -> 2029 for the eight inodes the run allocated,
  `e2fsck -fn` **rc 0**.

Pins: two crate vectors (the 32-byte prefix fold and the 64-byte prefix+tail fold, `0x993e`, `0x262b`
-> `0xc576`); fixture `stamp_gdt_csums` so the 16-bit layout's descriptors are honest, with
`a_legacy_uninit_bg_volume_moves_its_itable_unused` (create inode 13, the word 20 -> 19) and
`a_volume_whose_descriptor_fold_disagrees_is_refused`; env pins `a_legacy_uninit_bg_image_mounts_and_moves_its_tail`
(`MPOS_EXT4_GDT_IMG`) and `..._whose_fold_disagrees_is_refused` (`MPOS_EXT4_GDT_BAD_IMG`).

Counterfactuals: restoring the zeroed-field fold answers `0x0ad0` instead of `0x993e` (crate test
`left: 2768 right: 39230`); restoring `if !has_64bit { return; }` makes the env test panic
`taking an inode moved the count` (the descriptor stays at 2036).

**Gate.** `build/gate-xattr43.log` exit 0: stage 1 1525/0 (51.26 s), x86_64 pass=362
fail=0 (kunit 52/0), aarch64 pass=356 fail=0 (kunit 51/0), clippy within ratchet, depgraph
unmoved, both fmt workspaces clean, fuzz 23 targets (11 corpus, 12 smoke).

**Named, not approximated.** `metadata_csum`'s 32-bit path is unchanged (it zeroes the field, measured
earlier); bitmap checksums under `uninit_bg` are not a field this layout carries, so a 16-bit bitmap
pair is not verified; inline-data/bigalloc/dirty-journal combinations, operation boundaries, deep
htree growth and the crypto family remain named gaps.

### 3.80 The crash between a rename's two directory writes, measured (item 405)

A rename's durability claim is not that each write is durable; it is that a
crash leaves **one name**, never zero and never two. The store's send-off is
still a write-back batch (§3.37, §3.54), and a batch is only as atomic as the
transactions it becomes (§3.62, §3.63): a flush that intervenes between the
two directory-block edits splits them, and then either order is reachable.
What each order leaves is measured here, because the fix needs to know what
the wrong states look like - the probes build them by hand on a volume
without a journal.

| crafted state | what it means | `e2fsck -fn` |
|---|---|---|
| `build/torn/c.img`: `d1/f` and `d2/f` both name inode 12, `i_links_count = 1` | the new name's block landed, the old name's did not | rc 4, `Inode 12 的引用计数为 1，应为 2。修复？否` - the count, not the tree |
| `build/torn/b.img`: no directory names inode 12, `i_links_count = 1`, `dtime = 0` | the old name's block landed, the new name's did not | rc 4, `独立的 inode 12。连接到 /lost+found？否` - recovery means lost+found |

Both are built with `mke2fs -O ^metadata_csum,^has_journal,^64bit`, `debugfs
write`/`mkdir`/`ln`/`unlink`, and the probe's own `mkdir`/`ln`; the `ln`
command does not move the inode's link count, which is exactly the torn shape
(a rename's directory edit does not touch the inode a regular file rename
moves). The probe section `== §M` prints both verdicts and the two pins.

Why this is a *named* item and not an implementation: making a rename one
transaction is a **design change**, not a bug fix. The store's unit today is
the write-back batch, which any task's next edit, a fill's watermark pass, or
an `fsync` can trigger; giving one syscall operation one transaction needs (a)
a way to defer the send-off while an operation runs, (b) a claim set that is
the operation's, not whatever else is dirty, and (c) a rule for an operation
whose claims do not fit the log's free range (refuse before editing, rather
than split silently). The measurement above is the counterfactual those rules
have to answer - the state this item leaves is the honest one: a torn rename
is e2fsck-visible and the volume still mounts, and the journaled order fixes
the two-block case only when both blocks end up in one transaction.

Pins survive without a driver change: the two env tests read exactly the
states above (`MPOS_EXT4_TORN_BOTH_IMG`, `MPOS_EXT4_TORN_LOST_IMG`), so the
day the operation-scoped transaction lands, the same images must produce one
name instead of two and must stop being readable states at all.

**Gate.** `build/gate-xattr44.log` exit 0: stage 1 1527/0 (51.21 s), x86_64 pass=362 fail=0 (kunit 52/0), aarch64 pass=356 fail=0 (kunit 51/0), clippy within ratchet, depgraph unmoved, both fmt workspaces clean, fuzz 23 targets (11 corpus, 12 smoke).

**Named, not approximated.** Operation-scoped transactions (defer the
send-off, the operation's own claim set, a pre-flight refusal for an operation
between the log's bounds); the same boundary for `unlink`+`link` pairs in
`renameat2`'s flags path; transaction limits on the journal's used range;
64-bit/checksummed journals; deep htree growth; crypto family.

### 3.81 A damaged orphan block is not cleaned, and the volume mounts read-only (item 406)

The orphan file's per-block checksum (§3.70) is not decoration: it is how a
mount tells "the entries in this block are the ones the writer put there" from
"this block is torn". Nothing released the entries of a damaged block
before this item was stated as a rule, so the corruption test is a pin on the
door that already exists (`mpos_ext4::orphan::inodes` with the metadata_csum
seed) and on the mount's answer when it fails.

Measured (`build/csum-probe16/orphan-bad.img`: the §3.70 crafted volume with
**only** its orphan block's stored checksum low byte flipped - entries
untouched):

- `e2fsck -fy` rc 1, `孤立文件 (inode 12) 块 0 含有错误的校验和。已终止孤立文件恢复。`
  then `孤立文件 (inode 12) 块 0 未标记为没有问题。` - e2fsprogs stops the
  recovery rather than trust a single entry;
- this driver's mount: `clean_orphan_file` refuses the block (`the orphan file
  has a block that is not well formed`), the mount falls to the sticky
  read-only answer (`ext4: orphan-file cleanup failed; mounted read-only`),
  and the block is left untouched for `e2fsck -fy` to arbitrate.

The counterfactual is the seed: with `orphan::inodes(.., None, ..)` the magic
check passes, the entry is released, the volume mounts writable - which is
exactly the silent trust this refuses. Measured as the env test failing
`a cleanup that cannot finish is not a volume to write to`.

**Pins.** Gate-free env test
`a_damaged_orphan_file_mounts_read_only_and_leaves_its_inodes_alone`
(`MPOS_EXT4_ORPHAN_BAD_IMG`: read-only, inode 13's dtime still 0, the entry
still nonzero). Probe section `== a damaged orphan block terminates both
e2fsck's recovery and the mount's ==` builds it from the §3.70 volume and
prints e2fsprogs' verdict; `build/csum-probe16` rc 0.

**Gate.** `build/gate-xattr45.log` exit 0: stage 1 1528/0 (51.66 s), x86_64 pass=362 fail=0 (kunit 52/0), aarch64 pass=356 fail=0 (kunit 51/0), clippy within ratchet, depgraph unmoved, both fmt workspaces clean, fuzz 23 targets (11 corpus, 12 smoke).

**Named, not approximated.** The orphan file's own extent tree is checksummed
(item 391) and its blocks are checksummed here; the classic list has no
checksum by design (`i_dtime` chain, §3.71); a volume whose orphan file is
not readable at all falls to the same read-only answer by construction.
Operation boundaries (§3.80; the rename became one operation in §3.82, the
other paths are still several batches), 64-bit/checksummed journals, bigalloc
writes, deep htree growth, crypto family remain.


### 3.82 A rename is one journal transaction, and what the pin found on the way (item 407)

**What the operation is.** A cross-directory rename edits four metadata
places: the new parent's directory block (the name appears), the child's first
block (`..` moves), the old parent's directory block (the name leaves) and the
two parents' inode records (links). Until this item each of those went through
`update_block` and reached the device in whatever write-back pass came next, so
§3.80's torn state was reachable. Now `Ext4Ino::rename_dir_into` opens an
*operation*: `Core::begin_operation` starts recording the blocks metadata edits
touch (`Core::edits`), `update_block` defers the watermark flush while an
operation is open, and `Core::end_operation` claims exactly those blocks out of
the cache (`Cache::claim_dirty_blocks`), writes them as **one** committed
journal transaction (`journal_transaction`, the shape §3.58 measured) and gives
the claims back with nothing changed if the log cannot hold them
(`Self::journal_capacity`) - a failed operation is refused, not chunked. The
crash sweep over the whole operation then finds exactly one of the two names at
every one of the device's writes.

**The pin found three defects, all measured against the reference tools.** The
first crash sweep failed at write 8 of 12 with **both** names present. The
journal held the committed transaction (`log(seq=3, start=1)`) and one home
block had landed; the mount replayed nothing because `journal::plan` walked on
past the transaction into a **stale commit block of the previous cycle**
(sequence 2 where 4 was expected) and answered "this log cannot be replayed",
so the volume stayed read-only with one home block applied - two names. A
sequence that is not the expected one is the log's *end*, not corruption: the
walk now stops there (`break` instead of `None`), the committed transaction
replays, and the applied home block is rewritten idempotently. Crate pin
`a_stale_commit_beyond_the_committed_transaction_ends_the_walk`: a log
`[superblock(seq 3, start 1), descriptor(3, tag 4417), data, commit(3),
commit(2)]` plans one transaction, one write, and `next_sequence = 4`.

The real-image referee (a 32 MiB `mke2fs -O ea_inode` image, the driver
creating `xd1`/`xd2`/`xs` and renaming `xs` into `xd2`) then had `e2fsck -fn`
rc 4: `目录 inode 23 中的第二个项 "^V^@" (inode=21) 应为 ".."` - inode 23 is
the moved child, 21 the old parent. `dirent::rewrite_dirent_inode` wrote the
new number at **`at + 8`**, which is the name's first byte (a dirent is: inode
u32 @0, rec_len u16 @4, name_len u8 @6, file_type u8 @7, name @8), so `..`
kept its old number and its name became garbage. The writer is the only caller,
which is why nothing else had caught it; the fixture's rename test only looked
at the two parents. Fixed to `at`, pinned by
`a_rewritten_number_lands_in_the_entry_not_on_its_name`.

With the name fixed, the same referee still answered `组 #0 的目录计数错误 (2,
counted=5)`: `bg_used_dirs_count` never moved when the driver created a
directory. The field is the descriptor's u16 at **offset 16** (not the
checksum/unused words at 24/26/28, whose nearby offsets are easy to confuse
with it - writing the count there breaks the inode bitmap's checksum half), and
its movement is covered by the descriptor's own checksum. `bump_used_dirs`
moves it with `refresh_group_csums`, `new_inode` calls it `+1` for `Dir` and
`free_inode` `-1` when the released record was a directory. After both fixes
`e2fsck -fn` on the driver-renamed image is **rc 0**, and inode 23's `..`
reads 22.

**Counterfactuals.** The crash sweep with the operation disabled (the
per-batch path of §3.63) puts both names back at write 8 of 12 - the state this
item exists to make impossible. With `rewrite_dirent_inode` restored to
`at + 8` the dirent pin fails on the name; with the direction-bump removed the
suite's free path leaves the count one too high.

**Pins.** crate: the stale-tail plan vector and the dirent offset vector;
driver: `a_rename_is_one_journal_transaction` (the log advances one sequence
for the whole rename, remount shows the new name and not the old) and
`a_crash_in_a_rename_leaves_one_name_never_two` (every `CrashingDev` point);
real image: the writer env test now renames a directory too, and the probe's
`e2fsck` referee reads the moved child's `..`.

**Gate.** `build/gate-xattr46.log` exit 0: stage 1 1532/0 (50.97 s), x86_64
pass=362 fail=0 (kunit 52/0), aarch64 pass=356 fail=0 (kunit 51/0), clippy
within ratchet, depgraph unmoved, both fmt workspaces clean, fuzz 23 targets
(11 corpus, 12 smoke).

**Named, not approximated.** Only `rename_dir_into` is an operation so far:
file rename/link/unlink/truncate/create still reach the device in several
batches (their crash windows are not wrapped - the same §3.80 shape), and an
operation larger than the log's free range is refused rather than split.
Journal wraparound, 64-bit/checksummed journals, bigalloc writes, deep htree
growth and the crypto family remain.


### 3.83 A hard link and an unlink are each one journal transaction (item 408)

**Two-place edits.** A hard link writes two metadata places - the directory
block naming the inode and the inode's own `i_links_count` - and an unlink
writes the same two in the other direction (and, for the last name, the inode
bitmap, the block bitmap, the group descriptor and the superblock as well,
through `free_inode`). Item 407 wrapped a rename's edits in one operation;
this item wraps these calls the same way, and the measurement is what argues
for it: with the operation off, a `link` or `unlink` returns having written
**zero** journal transactions - the log stays at `(sequence 2, start 0)` - and
the later write-back pass commits whatever slots its scan order finds, so a
name and its count can reach the medium in different transactions. With the
operation on, `(sequence, start)` advances by exactly one before the call
returns and is checkpointed to `start = 0`.

**What those two places promise.** A crash sweep (`CrashingDev`, every device
write point) is run over three cases and each is asserted as an invariant of
the frozen image:

- a link: the new name is present **iff** the count is two - never a name
  whose count is still one, never a count of two with the name missing;
- removing one of two names: the surviving name's count is one **iff** the
  removed name is gone - never a surviving name carrying the removed name's
  count (the `e2fsck` shape `引用计数为 2，应为 1`);
- removing the last name: the name is gone and the record is released
  (no links, no blocks) or the name is still there with its bytes - never a
  name for an inode the allocator has already handed back.

**The fixture's log had to grow.** The eight-block fixture log holds five
payload blocks; a last-name unlink touches seven (directory block, the parent's
record, the child's record, the inode bitmap, the block bitmap, the group
descriptor, the superblock), so `roomy_journaled_volume` uses a twenty-block
log at the same first block. A log too small for an operation still completes
- `end_operation` hands its claims back and the ordinary write-back path
applies the edits - so the guarantee is per-operation only for operations the
log can hold; that is the named limit, not a silent split.

**Pins and counterfactuals.** Driver tests
`a_hard_link_is_one_journal_transaction`, `an_unlink_is_one_journal_transaction`
and `a_last_name_unlink_is_one_journal_transaction` assert the sequence
advance and the resulting names/counts across a remount; the three crash sweeps
assert the invariants above. The discriminating counterfactual is measured by
leaving the operation calls out: the sequence assertions fail with
`before (2, 0), after (2, 0)` - the call returned before any transaction
existed. The crash sweeps pass with the operation off as well (the operation's
deferral keeps the edits in one write-back pass; the operation's actual promise
is the *order* and the single sequence), so they are consistency pins, not the
counterfactual.

**Gate.** `build/gate-xattr47.log` exit 0: stage 1 1537/0 (55.88 s), x86_64
pass=362 fail=0 (kunit 52/0), aarch64 pass=356 fail=0 (kunit 51/0), clippy
within ratchet, depgraph unmoved, both fmt workspaces clean, fuzz 23 targets
(11 corpus, 12 smoke).

**Named, not approximated.** `create`, `rmdir` and `create_tmpfile` are not
operations yet (a create's name, inode record and bitmap still reach the medium
in separate batches), the syscall-level file rename is a copy+link+unlink
sequence rather than one filesystem operation, and an operation larger than the
log's free range falls back to the ordinary batch. Journal wraparound,
64-bit/checksummed journals, bigalloc writes, deep htree growth and the crypto
family remain.

### 3.84 A create is one journal transaction (item 409)

**Instrument.** `mke2fs -q -F -t ext4 -b 1024 -I 256 -O ^has_journal,^metadata_csum`
on a 16 MiB file, `debugfs -w -R "write f.txt f"`, then two hand-built states
(checker: `e2fsck -fn` on copies):

| state (one device-write window of a create) | `e2fsck -fn` |
|---|---|
| directory entry names an inode whose record was never written | rc 4 - `位于 / (2) 的项 "f" 含有已删除或未使用的 inode 12。清除？否` and `位于 / (2) 的项 "f" 含有错误的文件类型（1，应为 0）。` |
| an inode allocated (bitmap bit, valid empty extent root, links 1) with no name | rc 4 - `独立的零长度 inode 13。清除？否`, `独立的 inode 13。连接到 /lost+found？否`, `Inode 位图的差异： +13` |

The first is the shape the promise forbids, the second is what a lost allocation
looks like: both are checker-visible, so the transaction has to cover the record,
the bitmaps and the name together.

**Measured ordering.** On `roomy_journaled_volume` (a 20-block fixture log), with
the operation on, `create("nf")` advances the journal **once** (`before (1,0)`,
`after (2,0)`) and checkpoints `start = 0`; the body written afterwards is its own
transaction at the next flush. With the operation calls removed the same create
leaves the log at `before (1,0)`/`after (1,0)`: the syscall returns having written
**zero** durable transactions and a later write-back pass picks whichever slots
its cache scan reaches first.

**Implementation.** `Ext4Ino::create` wraps `new_inode` (record, inode bitmap,
block bitmap, group/superblock counts, the child's first block), the parent's
`links += 1` for a directory, `dir_add` and `write_inode(parent)` in
`begin_operation()`/`end_operation()`; an error inside frees the fresh inode
**before** the transaction closes, so a failure leaves neither name nor allocation.
`begin_operation` is inert on a volume with no journal (measured in §3.37: a
create there stays cache-held for 0 device writes until the flush - the existing
`a_create_costs_this_many_device_writes` and `sync_hands_the_cache_to_the_device`
pins keep that contract), and `end_operation` refuses (`false`) rather than
pretending atomicity when the edit set does not fit the log's free range.

**Pins.** `a_create_is_one_journal_transaction` (sequence advance and remount
read-back) and `a_crash_in_a_create_leaves_the_name_and_its_inode_together` (every
device write point of `CrashingDev`: the name is present **iff** inode 13 is an
allocated record - the two checker shapes above are exactly "present & no record"
and "record & no name"). Counterfactual: with the operation removed the sequence
assertion fails `before (1, 0), after (1, 0)`; the crash sweep passes either way
(the cache-flush pass groups the edits of one operation into one transaction
incidentally), so it is recorded as a consistency pin, not the discriminator.

**Gate.** `build/gate-xattr48.log` exit 0: stage 1 1539/0 (52.59 s), x86_64 pass=362 fail=0
(kunit 52/0), aarch64 pass=356 fail=0 (kunit 51/0), clippy within ratchet,
depgraph unmoved, both fmt workspaces clean, fuzz 23 targets.

**Named, not approximated.** `create_tmpfile` became an operation in §3.86
(the directory side of each is the same class: a dir entry, two parent records and
an inode the unlink half frees); the syscall-level file rename is copy+link+unlink
rather than one filesystem operation; an operation the log cannot hold falls back
to the ordinary batch; journal wraparound/64-bit/checksummed journals, bigalloc
writes, deep htree growth and the crypto family remain.

### 3.85 An rmdir is one journal transaction (item 410)

**Instrument.** `mke2fs -q -F -t ext4 -b 1024 -I 256 -O ^has_journal,^metadata_csum`
on 16 MiB, `debugfs -w -R "mkdir d"` (root directory block 1158, child inode 12,
child block 1172), then two hand-built states of one device-write window of an
rmdir; checker is `e2fsck -fn` on copies:

| state | `e2fsck -fn` |
|---|---|
| name gone, child still allocated (parent count not moved) | rc 4 - `未被连接的目录 inode 12（之前位于 /???）`, `连接到 /lost+found？否`, `... (12) 中的 ".." 为 / (2)，应为 <NULL inode> (0)。`, `Inode 12 的引用计数为 2，应为 1。` |
| name alive, child's record and bitmaps already freed | rc 4 - `位于 / (2) 的项 "d" 含有已删除或未使用的 inode 12`, `含有错误的文件类型（2，应为 0）。`, `Inode 2 的引用计数为 4，应为 3。`, block/bitmap and group free-count differences |

**Measured ordering.** On `roomy_journaled_volume`, with the operation on,
`rmdir("rd")` advances the journal once (`before (2,0)`, `after (3,0)`) and
checkpoints; without the operation the call returns with the log still at
`before (2,0)` - zero durable transactions, the parent's directory block, the
parent's count, the child's record, the child's block and both bitmaps left for a
later write-back pass.

**Implementation.** `Ext4Ino::rmdir` wraps `dir_remove`, the parent's
`links -= 1` + record write, and the child's release (`free_inode`, or
`mark_orphaned` when a descriptor still names it) in
`begin_operation()`/`end_operation()`. The validation (kind, emptiness) stays
before the pair, so a refusal still leaves the directory exactly as it was; every
edit after that point is a removal, and a crash inside the pair is replayed whole
or not at all.

**Pins.** `an_rmdir_is_one_journal_transaction` (sequence advance, the parent's
count before/after, the child's record released, remount `NoEntry`) and
`a_crash_in_an_rmdir_leaves_the_name_and_the_inode_together` (every device-write
point: the name is present iff inode 13 is an allocated record, and a surviving
name still lists exactly `.` and `..`). Counterfactual: with the operation removed
the sequence assertion fails `before (2, 0), after (2, 0)`; the crash sweep passes
either way (the cache pass groups one operation's slots incidentally), so it is a
consistency pin, not the discriminator.

**Gate.** `build/gate-xattr49.log` exit 0: stage 1 1541/0 (50.14 s), x86_64 pass=362 fail=0
(kunit 52/0), aarch64 pass=356 fail=0 (kunit 51/0), clippy within ratchet,
depgraph unmoved, both fmt workspaces clean, fuzz 23 targets.

**Named, not approximated.** `create_tmpfile` is still not an operation (it makes
an inode with no name by design, so its window is the inode and its bitmaps, not a
directory entry); the syscall-level file rename is copy+link+unlink rather than
one filesystem operation; an operation the log cannot hold falls back to the
ordinary batch; journal wraparound/64-bit/checksummed journals, bigalloc writes,
deep htree growth and the crypto family remain.

### 3.86 An O_TMPFILE inode is one journal transaction (item 411)

**Measured shape.** An `O_TMPFILE` inode is unnamed by design: the checker-visible
state a half-made one leaves is a record the bitmaps do not know is taken (`独立的
inode 13` in the §3.84 table) or a bitmap bit for a record nobody wrote (the
`含有已删除或未使用的 inode` shape). Neither is repairable to the caller's intent -
one leaks an inode, the other hands out a number again - so the record, its bitmap
bit and the group/superblock counts must move together.

**Measured ordering.** On `roomy_journaled_volume`, with the operation on,
`create_tmpfile()` advances the journal once (`before (1,0)`, `after (2,0)`) and
checkpoints; with the operation calls removed it leaves the log at
`before (1,0)` - zero durable transactions at the call.

**Implementation.** `Ext4Ino::create_tmpfile` wraps `new_inode`, `links = 0` and
the record write in `begin_operation`/`end_operation`. It has no directory entry
to edit, so the pair covers exactly the allocation: record, inode bitmap, block
bitmap (the empty extent root allocates nothing) and the group/superblock counts.
An error inside closes the pair before returning, and `new_inode`'s own failure
path allocates nothing, so a failed call leaves no bit and no record.

**Pins.** `a_create_tmpfile_is_one_journal_transaction` (sequence advance, the
record comes back with `links == 0` and a mode after remount) and
`a_crash_in_a_create_tmpfile_leaves_it_whole_or_absent` (every device-write point:
the record is allocated **iff** the inode bitmap's bit is set, and an allocated
record keeps `links == 0`). Counterfactual: with the operation removed the
sequence assertion fails `before (1, 0), after (1, 0)`; the crash sweep passes
either way (the cache pass groups the allocation's slots incidentally), so it is a
consistency pin, not the discriminator.

**Gate.** `build/gate-xattr50.log` exit 0: stage 1 1543/0 (50.94 s), x86_64 pass=362
fail=0 (kunit 52/0), aarch64 pass=356 fail=0 (kunit 51/0), clippy within ratchet,
depgraph unmoved, both fmt workspaces clean, fuzz 23 targets.

**Named, not approximated.** The operation boundary now covers `create`, `link`,
`unlink`, `rmdir`, `rename` and `create_tmpfile`; `symlink` is not one yet (it
writes the inode, its target bytes and the name in separate batches); the syscall-level file rename is still
copy+link+unlink rather than one filesystem operation; `create_tmpfile`'s inode is
deliberately unnamed so a crash leaves a recoverable `独立的 inode` (Linux leaves
the same shape for an unlinked-but-open file); an operation the log cannot hold
falls back to the ordinary batch; journal wraparound/64-bit/checksummed journals,
bigalloc writes, deep htree growth and the crypto family remain.

### 3.87 A symlink is one journal transaction (item 412)

**Measured shape.** A symlink writes the link inode's record (and, for a target
too long for the block-pointer area, one data block) and the directory entry that
names it. Its torn states are the two §3.84 classes: a record with no name reads
`独立的零长度 inode 13` / `独立的 inode 13。连接到 /lost+found？否`, a name whose
record was not written reads `含有已删除或未使用的 inode` - both checker-visible,
neither repairable to the caller's intent.

**Measured ordering.** On `roomy_journaled_volume`, with the operation on,
`symlink("ln", "target/one")` advances the journal once (`before (1,0)`,
`after (2,0)`) and checkpoints; with the operation calls removed the log stays at
`before (1,0)` - zero durable transactions at the call.

**Implementation.** `Ext4Ino::symlink` wraps `new_inode`, the target write (fast
form in `i_block`, or `bmap_ensure` + `write_bytes` for a long target) and
`dir_add` + the parent's record write in `begin_operation`/`end_operation`; an
error inside frees the fresh inode before the pair closes, so a failed symlink
leaves no name and no allocation.

**Pins.** `a_symlink_is_one_journal_transaction` (sequence advance; remount's
`readlink` answers the target) and
`a_crash_in_a_symlink_leaves_the_name_and_its_inode_together` (every device-write
point: the name is present iff inode 13 is an allocated record, and a present link
still reads its target). Counterfactual: with the operation removed the sequence
assertion fails `before (1, 0), after (1, 0)`; the crash sweep passes either way
and is recorded as a consistency pin.

**Gate.** `build/gate-xattr51.log` exit 0: stage 1 1545/0 (52.47 s), x86_64 pass=362
fail=0 (kunit 52/0), aarch64 pass=356 fail=0 (kunit 51/0), clippy within ratchet,
depgraph unmoved, both fmt workspaces clean, fuzz 23 targets.

**Named, not approximated.** The operation boundary now covers `create`, `link`,
`unlink`, `rmdir`, `rename`, `create_tmpfile` and `symlink`; the syscall-level
file rename is still copy+link+unlink rather than one filesystem operation; an
operation the log cannot hold falls back to the ordinary batch; journal
wraparound/64-bit/checksummed journals, bigalloc writes, deep htree growth and the
crypto family remain.

### 3.88 The journal is a ring, and a wrapped transaction replays (item 413)

**Measured with e2fsprogs.** 32 MiB `mke2fs -q -F -t ext4 -b 1024 -I 256
-O ^metadata_csum` (journal inode 8, 4096 log blocks at physical 16385), file `f`
(inode 12) whose data block is 2360. One hand-built transaction with its
descriptor on the **last** log block: `s_maxlen` 4096, `s_first` 1, `s_sequence`
3, `s_start` **4095**, descriptor on log block 4095 naming FS block 2360, its data
on log block **1**, its commit on log block **2**, fs `RECOVER` set. `e2fsck -fy`
prints `正在恢复日志`, exits 0, and `debugfs cat f` reads
`NEW-WRAP-CONTENT` - so the log is a ring from `first` to `maxlen - 1`, and a
transaction's blocks continue at `first` after the end. A read-only `e2fsck -fn`
on the same craft skips replay (the §3.70 rule), so the referee is `-fy` on a copy.

**Measured against this driver.** Before the fix, `journal::plan` advanced `at`
with `at += 1` and stopped at `maxlen`, so the wrapped log yielded no transaction:
the mount answered `None` for a log that *did* hold a committed one and stayed
read-only (`a replayed journal means writes` in the pin). With the ring walk the
same fixture replays: the file reads the log's bytes, `s_start` is checkpointed to
0 and `s_sequence` to `sequence + 2`, and `e2fsck -fn` on the mounted image is
rc 0.

**Implementation.** `journal::plan` now advances through a small ring cursor
(`at + 1 >= maxlen -> first`) and bounds the walk by one turn of the ring
(`steps > maxlen`), so a log can be read from any start without wrapping twice.
Every block-kind step (descriptor, its data blocks, revoke tables, commit) uses
the same cursor, so a transaction may wrap between any two of its blocks.

**Pins.** Crate `a_transaction_that_wraps_past_the_logs_end_is_replayed` (maxlen 6,
start 5, descriptor on block 5, data on 1, commit on 2 -> one transaction, one
write, `next_sequence 4`); fixture
`a_transaction_that_wraps_past_the_logs_end_is_replayed` (four-block fixture log,
start 3, descriptor on 3, data on 1, commit on 2 -> `hello` reads
`wrapped-log`, journal checkpointed); env
`a_wrapped_transaction_on_a_real_image_is_replayed` (`MPOS_EXT4_WRAP_IMG` from
probe section O: writable mount, `f` reads `NEW-WRAP-CONTENT`, start 0, then
`e2fsck -fn` rc 0). Counterfactual: restoring the linear `at + 1` walk makes the
fixture pin fail at `a replayed journal means writes` - the wrapped transaction is
not found and the volume is mounted read-only.

**Gate.** `build/gate-xattr52.log` exit 0: stage 1 1547/0 (52.24 s), x86_64 pass=362
fail=0 (kunit 52/0), aarch64 pass=356 fail=0 (kunit 51/0), clippy within ratchet,
depgraph unmoved, both fmt workspaces clean, fuzz 23 targets.

**Named, not approximated.** The **writer** never wraps: each batch starts at
`first`, is flushed and checkpointed to `s_start = 0` before the next, so it never
reuses a log block around the end (the reader accepts what a Linux jbd2 leaves);
a wrapped log whose sequence runs past `u32::MAX` is not measured; journal
64-bit tags/checksums, bigalloc writes, deep htree growth and the crypto family
remain.

## §3.89 A `bigalloc` volume takes writes, and the allocation unit is the cluster (item 414)

Item 397 mounted these volumes read-only because the allocator reserved blocks
while the bitmap and the descriptor count clusters. The write half is now there;
what made it possible was measuring the units the reference tools use, and what
it revealed was a second bug in code item 397 had only half-taught.

**Measured (probe §P, `mke2fs -b 1024 -C 16384 -O bigalloc`).** On a 15-byte
file: `i_blocks` **32** sectors - the whole 16 KiB cluster, not the one block the
file uses - and an extent `logical 0, len 1 block, start 624`, where 624 = 39×16
is cluster-aligned. `debugfs write` cannot allocate a multi-block bigalloc file
at all (the inode ends at `Blockcount 0`, no extents); `debugfs fallocate f 1024
20000` can, and on that file: `i_blocks 38016` (1188 clusters × 32), extents
`logical 0, len 1, start 624` and `logical 1024, len 18977 (unwritten), start
1648` (cluster 103, aligned). So: `ee_block`/`ee_len` keep their normal units
(logical/physical **blocks**), the extent's start block is cluster-aligned, and
`i_blocks` charges the unit. The uninit bit `0x8000` in `ee_len` is fallocate's,
which this writer never makes.

**Implementation.** `block_units` costs `ratio × block_size/512` sectors
(`ratio` when the inode is huge-file); `alloc_block` reads a cluster bit, zeroes
all `ratio` blocks and moves the descriptor by one cluster while the superblock
moves by `ratio` blocks (new `bump_free_units` carries the two deltas);
`free_block` maps every block of a cluster to one bit and takes the unit back
once - a second block of the same cluster finds the bit clear and changes
nothing; and the extent writer's new `next_leaf_block` hands out `prev + 1`
without charging when the previous block is still inside an allocated cluster,
so a sequential write ends as one aligned run. The cluster offset is measured
from `s_first_data_block`, not from absolute block 0: a 1 KiB bigalloc volume
reports `s_first_data_block = 0` while the fixture keeps 1, and `block % ratio`
called that fixture's first block a cluster's last.

**Defect found by the real-image referee.** `bump_free` and
`push_itable_high_water` still derived the descriptor block from
`s_first_data_block + 1`; on a real bigalloc volume that is the block holding the
superblock. The first env write left `statfs` unchanged (the edit was landing in
block 1) while the mounted image was not yet flushed; fixed to
`s_sb_block + 1 + at/block_size`, after which the counts move and `e2fsck -fn` on
the mounted image is **rc 0**.

**Pins.** Fixture `a_bigalloc_volume_writes_in_clusters_and_reports_blocks`: a
4000-byte write takes two clusters (blocks 17..20), `i_blocks 8`, `bfree` 112 ->
108, one four-block extent at 17, and the file reads back after remount. Env
`a_bigalloc_image_writes_and_reads_through_blocks` (`MPOS_EXT4_BIGALLOC_IMG`):
a 30000-byte write takes two clusters, `i_blocks 64`, the report falls by 32
blocks, the image is flushed, and `e2fsck -fn` on it is rc 0. Counterfactual:
with cluster-local reuse disabled the fixture charges `i_blocks 16` where two
clusters should cost 8 (`left: 16 right: 8`).

**Gate** `build/gate-xattr53.log` exit 0: stage 1 **1547 tests, 0 failed
(144.76 s)**, x86_64 `pass=362 fail=0` (kunit 52/0), aarch64 `pass=356 fail=0`
(kunit 51/0), clippy every arm within the ratchet, depgraph unmoved, both fmt
workspaces clean, fuzz 23 targets (11 corpus, 12 smoke).

**Named, not approximated:** the block-map path on a bigalloc volume is not
written (only extent-mapped inodes exist in practice); `fallocate`'s unwritten
runs read as zeros and are initialised by the blocks a write covers (§3.90);
the write path is exercised at both 1 KiB (§3.89) and 4 KiB (§3.91); journal
wraparound, deep htree growth and the crypto family remain.

## §3.90 An unwritten run reads as zeros, and a write initialises only its blocks (item 415)

**The gap.** `fallocate(2)` and Linux's own delayed allocation mark a run of
allocated blocks *unwritten*: the run's `ee_len` carries the top bit, the blocks
hold arbitrary bytes, and every read of them is zeros. This driver's reader
already had that half (`Core::extent_lookup` answers `None` for an unwritten
entry, and `read_at` fills a hole), but its *writer* treated the entry as a
written run the moment one byte landed in it: the conversion rewrote the whole
`ee_len` as a plain length, so one byte at the run's start made the other blocks
publish whatever the disk held - the block's last owner's data. The conversion
also never zeroed the block it was initialising, so a one-byte write to the
middle of a block left the old bytes at the block's tail.

**Measured.** `docs/notes/probes/probe-ext4-inode-csum.sh` §Q builds the shape
with e2fsprogs alone: `debugfs -w -R "fallocate f 1024 20000"` on a 1 KiB
`bigalloc` image gives `f` extents `[0,1,624]` and `[1024,18977 (unwritten),
1648]`; the probe sets the file's size to `1052672` (`1 MiB + 4096`) and fills
blocks 1648..1663 with `0xa5`, then `e2fsck -fn` answers rc 0 - the bytes are
stale data, not corruption.

Before the fix, on the fixture: a read of the run answers zeros (the reader is
right), then `write_at(0, b"X")` rewrote the entry as an eight-block written run and
rereading block 1 answered `0xa5` (the other seven blocks of the run). After: the block the write covered reads
`X` followed by zeros, a remount reads the same, and the *other* blocks of the
run still read zeros. On the real image the same write leaves block 1648 as
`59 00 00 00` while block 1649 still holds `0xa5` (an unwritten block's bytes
are the medium's business; only the reads promise zeros), and `e2fsck -fn`
answers rc 0.

**The shape.** `mapping.rs`'s conversion now: zeroes the block first
(`update_block` with `page.fill(0)`, so a partial write cannot leave the old
tail), then splits the entry into the still-unwritten head, the now-written
block, and the still-unwritten tail, with the unwritten lengths written back
through `ext_raw_len(len, true)` - never as a plain length - and a new
`Core::ext_remove` for the case where the block was the run's only one. A
written run that ends exactly where the block begins absorbs it (the sequential
shape a fallocate-then-write file produces). A full leaf node has no room for
both remainders; that fallback writes the rest of the run as *written* zeros,
which is the one shape this driver cannot represent without a tree split (named).

**Pins.** `a_write_into_an_unwritten_extent_does_not_publish_its_old_bytes`
(fixture: zeros before the write, `X + zeros` after, zeros for the rest of the
run, a fresh mount reads the same; the old shape fails it twice - without the
zeroing the block's tail keeps `0xa5`, with the whole-run rewrite every other
block publishes it), `an_unwritten_run_on_an_image_is_initialised_by_the_write`
(real image with the stale bytes above; `MPOS_EXT4_UNWRITTEN_IMG`), probe §Q.
The journal path needs nothing new: the conversion is an ordinary write batch,
so the zeroed block and the extent record are one transaction (§3.62).

**Gate** `build/gate-xattr55.log`: exit 0 - stage 1 `1549 tests, 0 failed`
(54.88 s), x86_64 `pass=362 fail=0` (kunit `52 passed, 0 failed`), aarch64
`pass=356 fail=0` (kunit `51 passed, 0 failed`), clippy every arm recorded
(0/0, 11/11, 342/342, 270/270, 3/3, 1/1), depgraph within the ratchet, both
workspaces rustfmt's own shape, fuzz 23 targets (11 corpus, 12 smoke). An
earlier run of the same tree (`build/gate-xattr54.log`) failed on x86_64 alone:
lane 5's `/init` died (`trap 13` in `ld-musl`, `INIT_EXITED`, no summary) and the
lane hit its 900 s bound - the documented init-death family
(`docs/notes/16-init-boot-race.md`), with the arm re-run green at `pass=362
fail=0` before the clean full run above.

**Named after it.** The full-leaf fallback writes zeros rather than splitting
the tree; a 4 KiB `bigalloc` write path is still unexercised; the block-map path
never had unwritten runs; deep htree growth and the crypto family remain.

## §3.91 A 4 KiB `bigalloc` volume's writes are the same derivation, in clusters (item 416)

**Why it needed a turn.** §3.89 gave the allocator a cluster unit and exercised
it on the 1 KiB probe image (`-b 1024 -C 16384`, ratio 16); §3.77 measured a
4 KiB-block `bigalloc` volume but only *read* it, because at that time the
feature still forced the volume read-only. Everything the write path needs -
`blocks_per_cluster()`, a bitmap bit per cluster, `bump_free_units`, the
cluster-relative reuse in `mapping::next_leaf_block`, the descriptor block from
`sb_block + 1 + at / block_size` - is derived from the superblock's two size
words, so the question was whether the derivation actually carries a 4 KiB
block, not whether a second code path was needed. It carries it; the turn's
product is the pins and the corrected records, not a code change.

**The reference shape (probe `=== K`).** `-b 4096 -C 65536 -O bigalloc`:
block 4096, cluster 65536, blocks per group 524288, clusters per group 32768,
`first_data_block` 0, `Free blocks` 32528 (= 2033 clusters) with the journal
off; `debugfs`'s `write f` leaves inode 12 at `Blockcount: 128` (one 64 KiB
unit = 16 blocks x 8 sectors) and `EXTENTS: (0):224`, i.e. 224 = 14 x 16, a
cluster-aligned start. With the journal on (default `-O bigalloc`), `Free
blocks` is 28400 and the journal inode is 8. `e2fsck -fn` is clean on both. The
probe prints pins `MPOS_EXT4_B4K_BIGALLOC_IMG` and, new here,
`MPOS_EXT4_B4K_BIGALLOC_J_IMG`.

**Measured through the driver.** `a_four_kilobyte_bigalloc_volume_writes_in_clusters`
(journal-off image): `block_size` 4096, ratio 16, mount writable, `statfs.bfree`
32528; a 70000-byte file is `i_blocks` 256 (two clusters) with an extent start
divisible by 16, and the report falls by 32; the `unlink` gives the 32 back
(32528); a 3000-byte xattr becomes an external block (one cluster, 32512 after
the flush); the remount reads the value. The final image is
`Free blocks 32512`, `e2fsck -fn` rc 0.
`a_four_kilobyte_bigalloc_journaled_volume_writes_in_clusters` (journal-on
image, `MPOS_EXT4_B4K_BIGALLOC_J_IMG`): `bfree` starts at 28400, the log is
empty (`s_start` 0, `s_sequence` 1); the same 70000-byte write takes 32 blocks
of cluster units and the 3000-byte xattr 16 more, the remount reads both, and
the journal ends `s_start` 0, `s_sequence` 4 - three committed transactions
(create + write, then the attribute), each checkpointed. `e2fsck -fn` rc 0.
Both tests need a fresh image per run (they create `grow`), like the other env
pins.

**Counterfactuals.** (1) `Super::blocks_per_cluster()` forced to 1 - the ratio
the whole path derives from - makes even the mount refuse:
`the test image mounts: "ext2 blocks-per-group is not the standard eight per
KiB"`. (2) Keeping the ratio but disabling 4 KiB cluster reuse in
`mapping::next_leaf_block` (`&& self.block_size() != 4096`) makes the
70000-byte write allocate a cluster per block:
`two sixty-four-kibibyte clusters, in 512-byte sectors  left: 2560  right: 256`.
Both restored from `build/superblock.rs.item416` / `build/mapping.rs.item416`.

**The records corrected.** §3.72's paragraph in `docs/ARCHITECTURE.md` still
said "A `bigalloc` volume mounts read-only ... keeps the volume read-only
because every allocation path here reserves blocks" - true when §3.72 landed,
overtaken by §3.89; it now says the mount takes writes and names §3.89/§3.91.
The matrix doc comment above the block-size pins called the 4 KiB bigalloc
image read-only; it now names the write pin.

**Gate** `build/gate-xattr56.log`: exit 0 - stage 1 `1550 tests, 0 failed`
(134.57 s), x86_64 `pass=362 fail=0` (kunit `52 passed, 0 failed`), aarch64
`pass=356 fail=0` (kunit `51 passed, 0 failed`), clippy every arm recorded
(0/0, 11/11, 342/342, 270/270, 3/3, 1/1), the depgraph ratchet test ok, both
workspaces rustfmt's own shape, fuzz 23 targets (11 corpus, 12 smoke).

**Named, not approximated.** The block-map path on a bigalloc volume is still
unwritten (only extent-mapped inodes exist in practice); 2 KiB `bigalloc` and
cluster sizes other than 16 blocks are unmeasured; journal wraparound on a 4 KiB
bigalloc volume, deep htree growth and the crypto family remain.

## §3.92 An indexed directory's limit is the word on disk, and an insert enters the tree (item 417)

**Why it needed a turn.** The htree walker has always compared the limit word
an index block records against what the format should hold, and refused the
tree when the two disagreed. It compared against a number one lower than the
format's: `dx_root_limit`/`dx_node_limit` subtracted an "eight-byte tail",
while `debugfs htree_dump` on a real 1 KiB image prints **124** for the root
and **127** for an intermediate block. Every real indexed directory therefore
looked foreign, `dx_probe` answered `Err`, and every insert took
`dir_add_fallback` - a linear append that leaves the index naming the old set
of leaves. `dir_lookup` stays linear (it walks leaf blocks and skips the fake
dirent), so nothing was *unreadable*; what broke is that a directory with an
index stopped maintaining it, and the one-level split path could never run.

**The reference shape (probe `probe-ext4-htree.sh`, `=== R`).** 128 MiB, 1 KiB
blocks, `-O dir_index,^has_journal,^metadata_csum,^orphan_file,^ea_inode`,
`mkdir d`, nine thousand one-byte names written with `debugfs`, then
`e2fsck -fyD` builds the index (debugfs's `write` does not). `htree_dump d`
reports `Indirect levels: 1`, root `count 2, limit 124`, entries to blocks 175
and 176; every node prints `limit 127`; `e2fsck -fn` rc 0. A smaller tree
(3000 names) stops at `Indirect levels: 0` with 58 leaves. A second-level tree
would need roughly 124 x 127 x ~50 names, so a real `largedir` image is not
producible at any testable size here - the depth bound is raised on the format
(`largedir`'s `indirect_levels` 2) and the walker's loop already descends any
number of levels, but no image measures level two (named below).

**Measured through the driver.** `an_indexed_directory_is_probed_against_the_limit_the_format_records`
(`MPOS_EXT4_HTREE_IMG`): inode 12 is the probe's directory; `dx_probe(dir,
0xffffffff)` answers `Ok` (it answered `Err` before this turn), the root page's
`dx_limit` is 124, the walk starts at logical block 0, the leaf it names is a
block the inode maps, and `d.lookup("f00042")` resolves.
`a_name_added_to_an_indexed_directory_is_written_into_the_leaf_the_index_names`
(`MPOS_EXT4_HTREE_RW_IMG`, a fresh copy): the hash of `zzz-indexed-name`
probes to one leaf before the create and to the **same** leaf after, that leaf
contains the new dirent, and `lookup` finds it. `e2fsck -fn` on the
driver-written image is rc 0 and `htree_dump` still shows `Indirect levels: 1`
with the same two root entries.

**Counterfactual.** Restoring the old subtraction (`- 8` in both limits,
`build/dx.rs.item417`) makes the probe test fail at
`the index is walked, not treated as foreign` and the insert test at
`the index is walked: ()` - the linear fallback the turn removes.

**Depth.** `HTREE_MAX_LEVELS` is 2 (a `largedir` tree's bound) and the unit
test pins that `DxRoot::parse` accepts `indirect_levels` 2 and still refuses 3;
the walk and the insert's two-level split (leaf into node, node into root) are
the same code the one-level tree runs. What is *not* implemented is growing a
one-level tree one level deeper when the root itself is full - that is
`dir_add_indexed`'s `VfsError::NoSpace`, unchanged, and it is the named gap
below rather than a stub.

**Gate** `build/gate-xattr57.log`: exit 0 - stage 1 `1552 tests, 0 failed`
(65.26 s), x86_64 `pass=362 fail=0` (kunit `52 passed, 0 failed`), aarch64
`pass=356 fail=0` (kunit `51 passed, 0 failed`), clippy every arm recorded
(0/0, 11/11, 342/342, 270/270, 3/3, 1/1), the depgraph ratchet test ok, both
workspaces rustfmt's own shape, fuzz 23 targets (11 corpus, 12 smoke).

**Named, not approximated.** No real depth-2 (`largedir`) image: the format is
accepted and the walker bounded, but level two is unmeasured because it needs
millions of names (a hand-crafted wrap of the depth-1 image was not accepted by
`e2fsck`, which discards an index it cannot validate - the root's new interior
block has to be mapped by the inode's extent tree and its extent tail ordered
after the last leaf, which a fixture builder has to do inside the driver).
Root growth from depth 1 to 2 is not implemented (a full root answers `NoSpace`
as Linux does without `largedir`). `dx_split_node` remains limited to one
intermediate level, and the block-map path, 2 KiB bigalloc, other cluster
sizes, journal 64-bit/checksummed, and the crypto family remain.

## §3.93 A bigalloc volume's cluster unit at other sizes (item 418)

Item 414 measured the unit at 1 KiB blocks and 16 KiB clusters (§3.89), item
416 the same derivation at 4 KiB blocks and 64 KiB clusters (§3.91). The unit
is `1 << (s_log_cluster_size - s_log_block_size)`, so the two other corners
that a caller can meet are a **small block** (2 KiB blocks, 16 KiB clusters,
ratio 8) and a **large cluster** (4 KiB blocks, 1 MiB clusters, ratio 256).
Neither needs code: `blocks_per_cluster()` reads both superblock words,
`alloc_block` takes one bitmap bit and zeroes all `ratio` blocks, and
`mapping::next_leaf_block` reuses `previous + 1` while the unit has room.

Measured with e2fsprogs, probe `probe-ext4-xattr.sh` section **M** (128 MiB
images, `^has_journal`):

| image | block | cluster | ratio | free blocks | `debugfs write` |
|---|---|---|---|---|---|
| `b2k.img` | 2048 | 16384 | 8 | 64440 | `Blockcount: 32` (one 16 KiB unit) |
| `b4k256.img` | 4096 | 1048576 | 256 | 31488 | `Blockcount: 2048` (one 1 MiB unit) |

Both `e2fsck -fn` rc 0. The two pins take the images through the driver:
`a_two_kilobyte_bigalloc_volume_writes_in_clusters` (ratio 8) writes 40000
bytes -> `i_blocks` **96** sectors (three 16 KiB clusters), extent start
divisible by 8, `bfree` -24 blocks, read back, `unlink` returns all three;
`a_large_cluster_bigalloc_volume_writes_in_clusters` (ratio 256) writes
100000 bytes -> `i_blocks` **2048** sectors (one 1 MiB cluster), start
divisible by 256, `bfree` -256 blocks, read back. Counterfactual: disabling
the intra-cluster reuse (`if false && at + 1 < ratio`) makes the 2 KiB pin
allocate a cluster per block - `assertion left == right failed: three 16 KiB
clusters, in 512-byte sectors left: 704 right: 96`. Both driver-written
images are `e2fsck -fn` rc 0 (with `flush_all` before the referee - a first
reading that skipped the flush saw the bitmap charging clusters the inode
record had not committed yet, `块位图的差异`, which is the batch window, not a
leak).

**Gate** `build/gate-xattr58.log`: exit 0 - stage 1 `1554 tests, 0 failed`
(67.09 s), x86_64 `pass=362 fail=0` (kunit `52 passed, 0 failed`), aarch64
`pass=356 fail=0` (kunit `51 passed, 0 failed`), clippy every arm recorded
(0/0, 11/11, 342/342, 270/270, 3/3, 1/1), the depgraph ratchet test ok, both
workspaces rustfmt's own shape, fuzz 23 targets (11 corpus, 12 smoke).

**Named, not approximated.** Cluster sizes outside 8/16/256 blocks, journal
wraparound on a large-cluster volume, deep htree growth, journal
64-bit/checksummed, and the crypto family remain. **A `bigalloc` volume cannot
be block-mapped at all** - `mke2fs -O bigalloc,^extent` answers `无法在缺乏
extent 特性的情况下支持 bigalloc 特性` - so "the block-map path on a bigalloc
volume" was a named gap with no volume shape behind it; the block map is
measured on a non-bigalloc image instead (§3.94).

## §3.94 A block-mapped volume reads and writes through indirect blocks (item 419)

A volume without the `extents` feature is a **block map**: the fifteen 32-bit
words of `i_block` are twelve direct pointers, then one single-indirect, one
double-indirect and one triple-indirect pointer, and every inode - a directory
included - is addressed that way. This driver has carried both halves since
§3.89's shape (`bmap_lookup`/`bmap_ensure` choose by the inode's extent bit,
`block_map_lookup`/`block_map_ensure` walk the three levels), but no image had
ever made it run: every fixture this suite built was extent-mapped.

Measured with e2fsprogs, probe `probe-ext4-xattr.sh` section **N** (64 MiB, 1
KiB blocks, `mke2fs -O ^extent,^has_journal,^metadata_csum,^64bit,^flex_bg,
^orphan_file,^ea_inode,^dir_index,^large_file`): an inode on that volume prints
`Flags: 0x0` (the extent bit clear), and a 1 200 000-byte deterministic file
(`(i*7+3) & 0xff`) lands as

```
(0-11):787-798, (IND):799, (12-267):800-1055, (DIND):1056, (IND):1057,
(268-523):1058-1313, (IND):1314, (524-779):1315-1570, (IND):1571,
(780-1035):1572-1827, (IND):1828, (1036-1171):1829-1964   TOTAL: 1178
```

- twelve direct blocks, then the single-indirect block's 256, then the
  double-indirect block fanning out into four more indirect blocks - with
  `e2fsck -fn` rc 0.

The pin, `a_block_mapped_volume_reads_and_writes_through_indirect_blocks`
(`MPOS_EXT4_BMAP_IMG`), reads all 1 200 000 bytes back byte-exact (so the direct,
single- and double-indirect paths are each exercised), writes 4096 bytes at
offset 300 000 (inside the double-indirect region), appends 4096 bytes past the
end (so the allocator's double-indirect path runs), rereads 1 204 096 bytes
matching, and `e2fsck -fn` on the driver-written image is rc 0. Counterfactual:
forcing `block_map_lookup`'s double-indirect branch to `None` makes the read
fail at the first block past the single-indirect range (the assertion prints
the vector, all zeros where the pattern should be).

**Named, not approximated.** Block-mapped files with `huge_file` size
semantics and the syscall-level rename remain; the **triple**-indirect level is
measured in §3.95.

## §3.95 A block map's triple-indirect level (item 420)

A block map's fourth level is `i_block[14]`, the triple-indirect pointer: the
first logical block it can name is `12 + 256 + 65 536 = 65 804` (~64.3 MiB at
1 KiB blocks). The driver's `block_map_lookup`/`block_map_ensure` stopped at the
double-indirect level and answered `FileTooBig` beyond it, which was a real
limit rather than a shape - a 70 MB file on such a volume is ordinary.

Measured with e2fsprogs, probe `probe-ext4-xattr.sh` section **O** (100 MiB,
1 KiB blocks, `-O ^extent,^has_journal,^metadata_csum,^64bit,^flex_bg,
^orphan_file,^ea_inode,^dir_index,^large_file`): a 70 000 000-byte
deterministic file (`(i*11+5) & 0xff`) lands with a `(TIND)` word and, under
it, `(DIND)`/`(IND)`/leaves - `(65548-65803):…, (TIND):71813, (DIND):71814,
(IND):71815, (65804-66059):71816-72071, …` - `TOTAL: 68630`, `e2fsck -fn`
rc 0.

Both halves changed: `block_map_lookup` descends `block[14] -> mid -> leaf`
with `rest = l - direct - per_block - per_block*per_block`, and
`block_map_ensure` allocates the three levels through `ensure_slot` under the
same live-block vet. The pin,
`a_block_map_reaches_the_triple_indirect_level` (`MPOS_EXT4_BMAP3_IMG`), reads
all 70 000 000 bytes and asserts the bytes past logical 65 804 first (the part
only `(TIND)` can serve), then the whole file; it writes 4096 bytes at offset
67 584 000 (inside the triple range), appends 4096 bytes past the end (so the
triple-indirect allocator runs), rereads 70 004 096 matching, and `e2fsck -fn`
on the driver-written image is rc 0. Counterfactual: restoring the double-only
bound (`false && l < …`) makes the read fail - the assertion prints the vector,
zeros where the pattern should be.

**Named, not approximated.** Block maps past the triple level do not exist
(four levels are the format's whole height); the `huge_file` unit on such an
inode is measured in §3.96, and the syscall-level rename remains.

## §3.96 A `huge_file` inode counts its `i_blocks` in filesystem blocks (item 421)

Everywhere in ext2/ext4 `i_blocks` is counted in 512-byte sectors - except on
an inode carrying `i_flags & 0x40000` (the `huge_file` bit), where the same
quantity is counted in **filesystem blocks**. The driver has carried that unit
in `block_units(flags)` since the xattr accounting work (§3.89's note), but no
image had ever made an inode with the flag reach the write path, so the unit was
unmeasured.

Measured with e2fsprogs, probe `probe-ext4-xattr.sh` section **P** (32 MiB,
4 KiB blocks, block-mapped, `-O ^extent,...`): a one-block file prints
`Blockcount: 8`; setting the flag makes e2fsck answer `Inode 12 的 i_blocks 为
8，应为 1。修复？否` - the same `8` is eight sectors or eight blocks, and the
flag says which - and after `blocks 1` the volume is clean. That is the
referee's statement of the unit.

The pin, `a_huge_file_inode_counts_its_blocks_in_filesystem_blocks`
(`MPOS_EXT4_HUGE_IMG`), reads the 39-byte file, writes 4096 more bytes through
the block map (one new 4 KiB block), flushes, and reads inode 12's record back:
`i_blocks` is **2** - one block before, one more - not 9 (sectors) and not 16
(a cluster-shaped mistake). `e2fsck -fn` on the driver-written image is rc 0.
Counterfactual: making `block_units` ignore the flag makes the pin report
`left: 9 right: 2`.

**Named, not approximated.** Files whose size needs the high word (past 4 GiB)
are parsed by `InodeData` (the high half at 108) but no fixture exercises a
multi-gigabyte file, and the syscall-level rename remains.

**Gate** `build/gate-xattr62.log`: exit 0 (two lanes, `MPOS_TEST_LANES=2`) - stage 1 `1557 tests, 0 failed` (115.96 s), x86_64 `pass=362 fail=0` (kunit `52 passed, 0 failed`), aarch64 `pass=356 fail=0` (kunit `51 passed, 0 failed`), clippy every arm recorded (0/0, 11/11, 342/342, 270/270, 3/3, 1/1), the depgraph ratchet test ok, both workspaces rustfmt's own shape, fuzz 23 targets (11 corpus, 12 smoke).

**Gate** `build/gate-xattr61.log`: exit 0 (with the lane count forced to two, `MPOS_TEST_LANES=2`) - stage 1 `1556 tests, 0 failed` (98.16 s), x86_64 `pass=362 fail=0` (kunit `52 passed, 0 failed`), aarch64 `pass=356 fail=0` (kunit `51 passed, 0 failed`), clippy every arm recorded (0/0, 11/11, 342/342, 270/270, 3/3, 1/1), the depgraph ratchet test ok, both workspaces rustfmt's own shape, fuzz 23 targets (11 corpus, 12 smoke). The first run (`build/gate-xattr60.log`) failed only on the kernel's own `sched.alternating` (`two tasks at the same priority did not take turns: [0, 1, 0, 1, 0, 0, 0, 1, 1, 1]`, 51/1) - the documented single-core host-contention reading (`docs/notes/12-abi-truthfulness.md` §12.4a); both the x86_64 arm alone at two lanes and this gate are green.

**Gate** `build/gate-xattr59.log`: exit 0 - stage 1 `1555 tests, 0 failed` (86.36 s), x86_64 `pass=362 fail=0` (kunit `52 passed, 0 failed`), aarch64 `pass=356 fail=0` (kunit `51 passed, 0 failed`), clippy every arm recorded (0/0, 11/11, 342/342, 270/270, 3/3, 1/1), the depgraph ratchet test ok, both workspaces rustfmt's own shape, fuzz 23 targets (11 corpus, 12 smoke).

## §3.97 A same-filesystem rename moves the entry, not the body (item 422)

`rename(2)` of a regular file or a symlink was the syscall layer's copy path:
create a new inode under the new name, copy the bytes in 64 KiB chunks, then
unlink the old name. Every directory's rename has been one transaction since
§3.82, so the two halves disagreed - a directory kept its inode, a file did
not. What the copy loses is not cosmetic: **every other hard link keeps
pointing at the body that was left behind**, the new name is a new inode with a
new number, the mode and owner have to be re-applied by hand, every extended
attribute is dropped, and a crash between the copy and the unlink leaves two
bodies where Linux leaves one name moved.

Measured on the guest with `same_filesystem` forced to answer no (the copy
path), `t-rename`'s claims: `FAIL: and keeps its inode number (before 1506,
after 1507)` and `FAIL: and both names still reach one body (nlink 1)` - the
source's two names had become one, and the moved name was a stranger. With the
entry move both claims hold (`ok:` on the same program).

The door is the filesystem's: `Inode::rename_child(name, to, to_name, replaced)`
defaults to `Unsupported` (a caller that hears the refusal keeps its copy path),
and `Inode::same_filesystem(other)` answers whether the two names are on one
instance. `Ext4Ino` moves the dirent through `dir_add`/`dir_remove` inside
`begin_operation`/`end_operation` (one journal transaction, §3.82's boundary),
removes a replaced non-directory's name in the same operation and decrements
its link count, and compares the two inodes' `Arc<Core>`. `RamDir` moves the
`BTreeMap` entry, the same `Arc` throughout, and compares the shared `Usage`.
The syscall layer asks `same_filesystem` before the copy, and also returns 0
without moving when the two names already reach one inode (Linux's own
`vfs_rename` short-circuit; `NOREPLACE` still answers `EEXIST`, because the
name is taken).

The pins: `a_same_filesystem_rename_moves_the_entry_not_the_body` (host, ext4:
inode number, body and `user.k` all survive the move; counterfactual - the
default `Unsupported` body restored - answers `left: Err(Unsupported)
right: Ok(())`), and `t-rename`'s "a file with another hard link renames / and
keeps its inode number / and both names still reach one body / and the other
name still reads the body".

A rename whose two names are on **different** filesystems is §3.98's refusal
(`EXDEV`); the copy path remains only for a pair whose identity neither side
can name. A rename of a file onto itself through two names of one inode is the
short-circuit above; a directory's is the earlier pointer-equality answer.

**Gate** `build/gate-xattr63.log`: exit 0 (two lanes, `MPOS_TEST_LANES=2`) - stage 1 `1558 tests, 0 failed` (100.98 s), x86_64 `pass=362 fail=0` (kunit `52 passed, 0 failed`), aarch64 `pass=356 fail=0` (kunit `51 passed, 0 failed`), clippy every arm recorded (0/0, 11/11, 342/342, 270/270, 3/3, 1/1), the depgraph ratchet test ok, both workspaces rustfmt's own shape, fuzz 23 targets (11 corpus, 12 smoke)..


## §3.98 A rename between two filesystems refuses with `EXDEV` (item 423)

§3.97 gave the syscall layer a same-filesystem entry move, but its
`same_filesystem` answer has only two values and one of them is the default:
"no" means *either* "two different filesystems" *or* "this implementation has
not thought about identity", and both kept the copy path. So a rename between
two known mounts still copied - measured with the refusal removed, `t-rename`
prints `FAIL: a rename between two filesystems answers EXDEV (Ok(()))` - while
Linux answers `EXDEV`. The refusal is not about what the copy loses: on
Linux 7.3.4 a rename of a *regular file* across two mounts is `EXDEV` too,
although the copy could carry it.

The format needs a third answer, so `Inode::different_filesystem(other) ->
Option<bool>` asks it: `Some(true)` only when both sides are known instances
of the same volume, `Some(false)` when they are, and `None` when either side is
unknown - and `None` keeps the copy, the same safe split `rename_child` uses.
`RamDir` answers by `Arc::ptr_eq(Usage)` (two `tmpfs` mounts are two
instances), `Ext4Ino` by `Arc::ptr_eq(Core)`, and each answers `Some(true)` for
the other kind. The syscall layer asks both directions (`old.or_else(new)`)
before the kind arms, so either side naming the pair is enough.

Measured on the guest (a tmpfs mounted over a directory of the ramfs root, so
the pair crosses a real mount boundary):

- `a rename between two filesystems answers EXDEV (Err(Os { code: 18, kind:
  CrossesDevices }))`
- `and the source is still in its own filesystem`
- `and the new name was not made`
- `a rename inside the mount still moves the entry`

The counterfactual is the first line: with the guard disabled (`if false &&
...`), the same rename answers `Ok(())` and the source is gone. Host pins:
`two_mounts_are_two_filesystems` (two `RamFs`, both directions, and one mount's
two directories answer `Some(false)`) and
`a_ramfs_directory_is_a_different_filesystem` (ext4 vs ramfs, both directions;
two ext4 directories are one volume).

**Named, not approximated.** A pair of synthetic trees that do not implement
`different_filesystem` still takes the copy path; answering for them is a
question per filesystem, and no shipped one is known to be served by a copy.
`renameat2(EXCHANGE)` crosses the same guard, so it answers `EXDEV` too when
both sides name their instances.

**Gate** `build/gate-xattr64.log`: `build/gate-xattr64.log`: exit 0 (two lanes, `MPOS_TEST_LANES=2`) - stage 1 `1560 tests, 0 failed` (123.71 s), x86_64 `pass=362 fail=0` (kunit `52 passed, 0 failed`), aarch64 `pass=356 fail=0` (kunit `51 passed, 0 failed`), clippy every arm recorded (0/0, 11/11, 342/342, 270/270, 3/3, 1/1), the depgraph ratchet test ok, both workspaces rustfmt's own shape, fuzz 23 targets (11 corpus, 12 smoke)..

## §3.99 A write may move a file's size past 4 GiB (item 424)

A regular file's size is two on-disk words: `i_size` at byte 4 and
`i_size_high` at 108 (the word ext2 calls `i_dir_acl`). The driver has parsed
both since the first ext4 commit, and `InodeData::store` wrote the high half
back only for regular files - so `stat` of a 5 GiB file was already right and
`truncate` growing past 4 GiB already moved the word. What was not: a **write**
whose bytes reach past `u32::MAX`. The write path carried

    if offset + buf.len() as u64 > u32::MAX as u64 { return Err(FileTooBig); }

a false ceiling inherited from a size stored in one word - the extent tree's
logical index is 32 bits of *blocks* (4 TiB at 1 KiB), not of bytes, and a
block map's own ceiling is lower and is `bmap_ensure`'s answer. Measured
against that guard, the pin's first write answers
`left: Err(FileTooBig) right: Ok(4096)`; the guard now checks the *format*
ceiling, `end > (u32::MAX + 1) * block_size`, and an overflow of
`offset + len` is the only other refusal.

The instrument (probe `probe-ext4-xattr.sh` section Q) is a 64 MiB image of
1 KiB blocks holding a one-block file whose size `debugfs set_inode_field`
sets to **5 GiB**; e2fsck accepts it because the file is sparse, and prints
`Size: 5368709120`, `Blockcount: 2`. The pin
`a_file_larger_than_four_gibibytes_is_read_and_written_sparsely`
(`MPOS_EXT4_BIG_IMG`) then walks the shape a caller meets:

- `metadata.size` is 5 GiB, not 0: the high word is read as part of the size;
- a read at 3 GiB - past the medium's end - answers 1024 zeros (a hole);
- a 4096-byte write at 5 GiB + 1024 is accepted, moves the size to
  5 GiB + 5120 (read back whole) and the bytes read back;
- reading at 5 GiB still answers zeros: the gap the write skipped;
- `truncate(6 GiB)` writes the high word without touching a block, and the
  tail reads as a hole;
- after a flush and a remount the size is still 6 GiB and the written bytes
  are still there;
- `e2fsck -fn` on the driver-written image: **rc 0**, `debugfs stat f` says
  `Size: 6442450944`, `Blockcount: 10` (five 1 KiB blocks in sectors).

**Named, not approximated.** The extent ceiling is not reachable with a
fixture this size: a file at 4 TiB is `FileTooBig` at
`(u32::MAX + 1) * block_size` - the tree's logical index, named rather than
tested. A block map's lower ceiling stays `bmap_ensure`'s `FileTooBig`. The
`huge_file` unit (§3.96) is a different question and still counts `i_blocks`,
not the size.

**Gate** `build/gate-xattr65.log`: `build/gate-xattr65.log`: exit 0 (two lanes) - stage 1 **1561 tests, 0 failed** (121.01 s), x86_64 **pass=362 fail=0** (kunit 52/0), aarch64 **pass=356 fail=0** (kunit 51/0), clippy every arm within the ratchet (0/0, 11/11, 342/342, 270/270, 3/3, 1/1), depgraph unmoved, both workspaces are rustfmt's own shape, fuzz 23 targets (11 corpus, 12 smoke)..

## §3.100 A directory index two levels deep is walked (item 425)

An indexed directory's root records `indirect_levels`; the format's `largedir`
incompat bit (0x4000) is what lets that number reach 2, and the driver has
carried `HTREE_MAX_LEVELS = 2` since item 417 (it fixed the limit words that
had made every real tree look foreign). No *image* had ever been two levels
deep, though: e2fsck builds one-level indexes itself, and a two-level one
needs roughly 124 x 127 x ~50 entries, so the second level was only ever
exercised against the bound, not against a tree e2fsck accepts.

The instrument is probe `probe-ext4-htree.sh` section **S**: it takes the
9 000-name one-level image, moves the root's (one) node entry down into a new
interior node, leaves the root naming that node, adds one logical block to the
directory's extent tree, sets `largedir`, and updates the block bitmap and
counts (bit index `(block - s_first_data_block) % blocks_per_group`, the
off-by-one that first drew `块位图的差异： +17934 -17935`). e2fsck then accepts
the shape - `e2fsck -fn` **rc 0**, `htree_dump d` prints `Indirect levels: 2`,
root count 1 naming logical 177, the node two children 175/176, `Size:
182272`, `Blockcount: 360`.

The pins (`MPOS_EXT4_HTREE2_IMG` / `MPOS_EXT4_HTREE2_RW_IMG`):

- `a_directory_index_two_levels_deep_is_walked` walks both halves: hashes for
  `f00042` and `f08999` pass through `DxPath.node` (an interior frame), the
  frame's limit word reads **127**, the second level's children resolve, and
  both names look up.
- `a_name_added_to_a_two_level_index_is_written_into_its_leaf` creates
  `zz-depth-two`, then re-probes: the leaf the index names holds the entry,
  the name resolves, the leaf is a mapped block, and after `flush_all` the
  image is referee-clean - `e2fsck -fn` rc 0, `htree_dump` still
  `Indirect levels: 2`, and `debugfs ls -l /d` lists the new name (the first
  run missed it because the test had not flushed the cache to the file).

**Counterfactual**: with `HTREE_MAX_LEVELS` back at 1 both pins panic at the
root parse (`an htree root`) - the bound is what turns a real two-level root
into a walkable index; the image itself is e2fsck-clean either way.

**Named, not approximated.** The third level is not in the format (`largedir`
stops at two); a root whose single node is full leaves `dir_add_indexed` with
no node to split into (`NoSpace`) - the growth from one level to two is still
not implemented, and the insert measured here goes into an existing leaf, not
through a split. A read-only `largedir` volume is all that is claimed.

**Gate** `build/gate-xattr66.log`: exit 0 (two lanes) - stage 1 **1563 tests, 0 failed** (117.28 s), x86_64 **pass=362 fail=0** (kunit 52/0), aarch64 **pass=356 fail=0** (kunit 51/0), clippy every arm within the ratchet (0/0, 11/11, 342/342, 270/270, 3/3, 1/1), depgraph unmoved, both workspaces are rustfmt's own shape, fuzz 23 targets (11 corpus, 12 smoke)..

### 3.101 An indexed directory on a `metadata_csum` volume (item 426)

The index's limit words are a promise about the block's **tail**, and
`metadata_csum` spends eight of those bytes on the index's own checksum. The
driver had carried item 417's measured `124`/`127` (a `^metadata_csum` image)
and a real checksummed index therefore looked foreign: `dx_probe` refused it,
every lookup fell back to the linear walk, and the linear walk applies the
*leaf* fold to every logical block - an index block answers `Unclean`
(`dir_checksum_matches`, item 390). So on a `metadata_csum` volume an indexed
directory's lookups were refused outright, and the insert path never walked the
tree.

The instrument is probe `probe-ext4-htree.sh`'s metadata_csum section: 128 MiB,
1 KiB blocks, `-I 256`, `dir_index,^has_journal` (metadata_csum on by default),
9000 names under `d`, `e2fsck -fyD` builds the index, `e2fsck -fn` rc 0.
`dumpe2fs` answers checksum type crc32c; the dump prints root `count 2`,
**`limit 123`**, node `limit 126`, and the block's last eight bytes are
`dt_reserved` + `dt_checksum` (stored `0xc7b18c2a` here). The dx fold was
brute-forced and **not** reproduced (`0x9b47b97a` for the kernel-shaped chain
against `0xc7b18c2a` stored), so index blocks are read and never
checksum-verified - a named gap, not an assumed rule.

The fix is two-sided. `csum_tail(has_metadata_csum)` is 8 or 0;
`dx_root_limit(block_size, info_length, tail)` and
`dx_node_limit(block_size, tail)` subtract it (so 123 and 126 on this volume),
`dx_probe` compares the on-disk words against the same bound and
`dx_split_node` writes it. And indexed directories are **read through the
index**: `dir_lookup` hashes the name (`dx_hash_name` with the root's
hash_version and the superblock's seed/unsigned words), `dx_probe`s to the
leaf's logical block, maps it with `bmap_lookup` and reads that one leaf
through `dir_page`; `dir_entries_positioned` enumerates the root's own `.`/`..`
first, then every leaf `dx_collect_leaves` names in index order, each with
cookie `logical * block_size + at`. A probe that fails falls back to the
linear walk, which on a checksummed volume answers the same honest `Unclean`.

Measured pins (`MPOS_EXT4_HTREE_CSUM_IMG` / `_RW_IMG`):
`a_name_added_to_a_metadata_csum_index_lands_in_its_leaf` creates
`zz-meta-csum` (9003 entries), then 6000 splitters to force leaf splits,
re-reads 15003 entries, flushes and remounts; after the test `e2fsck -fn` on
the written copy is **rc 0** and `htree_dump` still prints `Indirect levels: 1`
with the root's count grown. Counterfactuals, both measured:
`csum_tail` forced to 0 -> `create: Unclean` (the old limits make the probe
foreign, so the fallback meets the index block's leaf fold);
the indexed `dir_lookup` branch disabled -> also `create: Unclean`.

Named: the dx-tail fold was unmeasured here (item 431 measured and now checks
it, §3.106), so at the time an index block was never verified
and a damaged index was only caught when a leaf it names disagreed; block-uninit
groups remain (item 427 did the inode half); split at a two-level tree and the
one-to-two growth are still `NoSpace`.

**Gate** `build/gate-xattr67.log`: exit 0 (two lanes) - stage 1 **1564 tests, 0 failed** (119.67 s), x86_64 **pass=362 fail=0** (kunit 52/0), aarch64 **pass=356 fail=0** (kunit 51/0), clippy every arm within the ratchet (0/0, 11/11, 342/342, 270/270, 3/3, 1/1), depgraph unmoved, both workspaces are rustfmt's own shape, fuzz 23 targets (11 corpus, 12 smoke).

### 3.102 The first inode from a virgin group lays the group down (item 427)

`mke2fs` leaves most groups' inode tables and bitmaps **uninitialized**
(`bg_flags & BG_INODE_UNINIT`, bit 0) and records the whole group free; the
first allocation from such a group is what turns its descriptor into a normal
one. This driver took the bit and left the flag set, so a name pointing at that
inode described a table the descriptor still called virgin - e2fsck:
`位于 /d (12) 的项 "zz-meta-1462" 引用了组 5 中的 inode 10476，但该组被设置了
_INODE_UNINIT 标志。` plus `含有已删除或未使用的 inode ... 清除？否`, **rc 4**.
It only surfaces past the groups `mke2fs` happened to touch, which is why item
426's 6000-name split test found it.

The instrument is the same probe image pair (128 MiB, 9000 names fill groups
0-4, the next inode comes from a virgin group 5): `dumpe2fs`/`debugfs` show
groups 5+ with `free inodes 2048` and the flag set, groups 0-4 initialized.

`init_inode_group(g)` is the whole laying down: zero the inode bitmap's
`inodes_per_group.div_ceil(8)` bytes, **fill the rest of the bitmap block with
0xff** (e2fsck's `Inode 位图末尾的填充值未设置` was the only warning left after
the flag fix), zero the inode table's `inodes_per_group * inode_size` bytes
when `BG_INODE_ZEROED` is absent, clear `BG_INODE_UNINIT` and set
`BG_INODE_ZEROED` in the descriptor (`bg_flags`@18), and re-stamp the
descriptor's checksums through `refresh_group_csums`. `alloc_inode` calls it
before scanning a group whose `free_inodes` is non-zero and whose flag says
virgin; the descriptor's free count already says `inodes_per_group`, so the
ordinary `-1` keeps it right.

Pin (`MPOS_EXT4_UNINIT_IMG`)
`a_write_that_crosses_into_an_uninitialized_inode_group_lays_it_down`: finds
the first virgin group, fills every free inode of the groups before it through
`create`, takes one more, then asserts the flag is clear, the count is
`inodes_per_group - 1`, the bitmap's first bit is set, every padding bit past
`inodes_per_group` is 1, and a remount resolves the last name. Counterfactual
(the `init_inode_group` call negated): the pin fails `left: 1 right: 0` at
"the group that served the allocation is no longer virgin", and `e2fsck -fn` on
that written copy is **rc 4** (`独立的零长度 inode ...` for the records written
into a group the descriptor still calls virgin).

Named: block-uninit groups (`BG_BLOCK_UNINIT`, bit 1) are not laid down by this
code, so a block allocation from one is still a named gap.

**Gate** `build/gate-xattr67.log`: exit 0 (two lanes) - stage 1 **1564 tests, 0 failed** (119.67 s), x86_64 **pass=362 fail=0** (kunit 52/0), aarch64 **pass=356 fail=0** (kunit 51/0), clippy every arm within the ratchet (0/0, 11/11, 342/342, 270/270, 3/3, 1/1), depgraph unmoved, both workspaces are rustfmt's own shape, fuzz 23 targets (11 corpus, 12 smoke).

### 3.103 A block bitmap the tool left uninitialized (item 428)

`mke2fs` with lazy initialization leaves most groups' **block** bitmaps
uninitialized too (`bg_flags & BG_BLOCK_UNINIT`, bit 1) and records every block
of the group as free - the bitmap on disk is a run of zero bytes. The
allocator's scan (`alloc_block`) takes the first clear bit; on a virgin group
that is **the group's own bitmap block** (this section's probe: group 2 of a
128 MiB 1 KiB image, `bg_block_bitmap 16385`; the first bit is clear), so a data
write zeroes the bitmap that says which blocks are used, and the next
allocation reuses it. e2fsck sees the group's metadata as data, and the file
written there is intact only until another write lands.

The group layout is known and was measured from `mke2fs` images before the
fix, on both kinds of group:

| group kind | bits set by the tool | free count in its descriptor |
|---|---|---|
| no flex, no backup (2, 4, 6, ...) | 514 = bitmap + inode bitmap + 512 inode-table blocks (`2048 * 256 / 1024`) | `8192 - 514 = 7678` |
| backup (`0`, `1`, powers of 3/5/7) | 772 = superblock + `ceil(groups * desc_size / block_size)` descriptor blocks + `s_reserved_gdt_blocks` (256) + 514 | `772` of those counted as used |
| last group (15) | 515 = 514 + the padding bit past the volume's last block (`8191`) | `8191 - 514 = 7677` |
| `flex_bg` member (512 MiB image, flex 16) | 0 - the leader (group 0/16/...) hosts all members' bitmaps/tables; member `free 8192` | nothing to exclude |

The descriptor's count is already net of the group's **own local** metadata
(`8192 - 514` above), which is why the common case moves no count when the
bitmap is laid down; the cases where the range holds other metadata (a flex
leader's overflow, a backup group's superblock and descriptor reserve) are what
the fix counts as a delta.

`init_block_group(g)` does the laying down: it takes the group's block range
`[first_data_block + g*blocks_per_group, +count)` where the last group's `count`
is what is left of `s_blocks_count`; marks the group's own `bg_block_bitmap`,
`bg_inode_bitmap` and `bg_inode_table..+itable`; walks the `flex_bg` members
whose descriptors place metadata inside the range; adds the superblock block,
`ceil(groups*desc_size/block_size)` descriptor blocks and
`s_reserved_gdt_blocks` when the group carries a backup (group 0, 1, or a power
of 3/5/7 with `sparse_super`, every group without it); sets every bit past the
group's last block as padding; writes the bitmap; clears `BG_BLOCK_UNINIT` in
the descriptor (`bg_flags`@18) and re-stamps the descriptor's checksums; and
moves the free counts only by `used - own`, i.e. by what the descriptor had not
already excluded. `alloc_block` calls it before scanning a group whose flag is
set. `bigalloc` groups are left alone and named below: a bitmap bit there is a
**cluster**, and the block-based marking above would write a bitmap whose bits
mean something else - the honest answer is to skip the group (and report
`NoSpace` if it was the last one).

Pin (`MPOS_EXT4_BLOCK_UNINIT_IMG`, probe section R builds the image)
`a_write_that_crosses_into_an_uninitialized_group_lays_its_bitmap_down`: finds
the first virgin block group, writes `(free blocks before it + 1) * 1024` bytes
so the last block comes from that group, then asserts the flag is clear, the
block the file's last extent names is `first + group*blocks_per_group + 514`
(the first data block, not the group's bitmap), the free count moved by one and
not by 515, the bitmap's first 64 bytes are `0xff`, its last two of the 514 bits
are set with the crossing bit next, and the fill reads back after a remount.
The written image `e2fsck -fn` is **rc 0** (`24614/131072 blocks`).
Counterfactual (`init_block_group` call negated): the pin fails `left: 2
right: 0` at "the group that served the allocation is no longer virgin", and
`e2fsck -fn` on that copy answers the same `********** 警告` block differences.

Named: `bigalloc` volumes' virgin groups (the bitmap unit is a cluster);
`flex_bg` leaders that are themselves virgin (the measured images initialize
every leader, so the leader path is exercised only by the walk over members,
not by a real leader); `BG_BLOCK_UNINIT` groups whose descriptor was written by
another tool with a count this driver's rule does not reproduce.

**Gate** `build/gate-xattr68b.log`: exit 0 (two lanes) - stage 1 **1565 tests, 0 failed** (106.33 s), x86_64 **pass=362 fail=0** (kunit 52/0), aarch64 **pass=356 fail=0** (kunit 51/0), clippy every arm within the ratchet (0/0, 11/11, 342/342, 270/270, 3/3, 1/1), depgraph unmoved, both workspaces are rustfmt's own shape, fuzz 23 targets (11 corpus, 12 smoke). The first run of this gate (`build/gate-xattr68.log`) was red on x86_64 only: `mpos-kunit 51 passed, 1 failed` - the documented `sched.alternating` single-core contention reading (`two tasks at the same priority did not take turns: [0, 0, 1, 0, 0, 1, 0, 1, 1, 1]`, `docs/notes/` §12.4a); the re-run was green on both arms.

### 3.104 A full index node one level below the root splits into its parent (item 429)

A two-level htree's leaf split has one more frame to consult than a one-level
tree's: the leaf's parent normally takes the new sibling, but when that parent
is full, the split must lift - halve the parent node and file the new node in
the frame that names nodes. Item 425 named that path unimplemented and item 426
added the checksummed limits; this section is the measurement and the pin for
the split itself.

Instrument: `docs/notes/probes/probe-ext4-htree.sh` section S builds
`htree2.img` - 128 MiB, 1 KiB blocks, a 9 000-name directory index built by
`e2fsck -fyD`, its root node wrapped by one python-written interior node named
by the root, `indirect_levels = 2`, `largedir` set. The clean shape:
directory `d` `Size: 182272`, `Blockcount: 360`, `e2fsck -fn` rc 0; root
`count 1`, `limit 124`, entry 0 naming logical **177**; node 177 `count 2`
(children 175 and 176); node 175 full (`limit 127`, `count 127`), node 176
`count 47`.

What the tree records, measured from that clean image before touching the
driver: **an index entry's hash is the minimum of the subtree it names**, not
the maximum. Node 177's entry for node 176 reads `0xbbcc38d0`, which is exactly
`debugfs -R "dx_hash -h 1 f03980"` - the hash of the *first* name of leaf 128,
the first leaf node 176 names. Node 175's entry 126 reads `0xba47f5f4` = the
hash of the first name of its leaf 127. A first cut of the split treated the
entries as maxima (rewriting the old one down to the lower half's last hash);
`e2fsck -fn` answered `HTREE目录 inode 12 中发现问题：块 #2 含有错误的最小 hash
值` through block 12 - every leaf whose parent entry had been rewritten - which
is the tell that its value must equal the block's minimum.

The fix, in `src/vfs/ext4/dx.rs`:

- `DxPath` carries every frame the probe walked (`frames: Vec<DxFrame>`), not a
  single `Option<DxFrame>`. The `Option` was the shape of a one-level tree; on
  a `largedir` tree the frame that names leaves is the last one, and the one
  the leaf split was bookkeeping into was the second - a leaf page read as a
  node (`limit 12390` from dirent bytes) and the index dropped.
- `dir_add_indexed` probes, tries the leaf's parent, and when it is full walks
  up the frames the probe kept: each full frame's split is lifted into the
  frame above it (`dx_split_node(frame_above, frame)`), then `continue`
  re-probes. The pin exercises one lift - a full leaf parent into the spine
  node. A lift into the root (`frames[0]`, its `entries_at` is the root's)
  would fire when the spine fills and the root still has a slot; that needs
  127 node children, so it is named, not pinned. `NoSpace` is answered only
  when the root itself is full - the ENOSPC Linux's "directory index full"
  gives, because a third level is not in the format.
- `dx_split_node` halves the node by count (`icount1 = icount / 2`), writes the
  new node with an 8-byte fake dirent, count/limit at 8/10/12, entries from 16,
  and inserts the parent's entry with the hash of the **first moved entry**
  (the new node's minimum). The entry that named the old node is left alone:
  its subtree's minimum - its first leaf's first name - did not move.
- `dx_split_leaf` no longer rewrites the parent entry either: the lower half
  keeps the original first entry, so its minimum is unchanged, and the new
  leaf's entry is keyed by `hash2`, the first hash that moved (plus one when
  equal hashes straddle the split, which marks a continuing leaf).

Pin `a_full_node_below_the_root_splits_into_its_parent` (`MPOS_EXT4_HTREE2_RW_IMG`,
a fresh copy of `htree2.img` per run): 8 000 creates `zz00000..zz07999`. It
asserts the root stays two levels deep with `count 1` and its own limit 124 (a
node records 127); the spine node 177 grows `2 -> 5` entries with ascending
hashes; every child node records the node limit 127 and count 64/64/65/94; each
spine hash equals `dx_hash_name` of the first dirent of the first leaf its
child names; `read_dir` lists 17 002 names; a remount reads all of them and the
names in both halves resolve. The directory grows `Size: 366592`, `Blockcount:
720`, and the written image `e2fsck -fn` is **rc 0** (`17012/32768 files,
19147/131072 blocks`); `htree_dump` still prints `Indirect levels: 2`.

Counterfactual (the lift replaced by `return Err(VfsError::NoSpace)`): the pin
fails at `a create zz00786: NoSpace` - the tree stops at its first full leaf
parent instead of splitting it, exactly the behaviour item 425 named.

Named: the **lift into the root** and the **one-to-two-level growth** (both
fire only when the spine fills: 127 node children; with ~35 names per leaf
split that is ~270 000 names, so no pin - the growth itself is §3.109, which
pins it on a crafted full root); a third level (not in the format); the
`dx_tail` fold (item 426: unmeasured, so index pages are walked without being
checksum-verified); a two-level index on a `metadata_csum` volume (the limits
would be 123/126 with `csum_tail(true)`; the walk and split path are the same,
but no image exercised it).

**Gate** `build/gate-xattr69b.log` exit 0 at two lanes: stage 1 1567/0 (105.92 s), x86_64 `pass=362 fail=0` (kunit 52/0), aarch64 `pass=356 fail=0` (kunit 51/0), clippy every arm recorded (0/0, 11/11, 342/342, 270/270, 3/3, 1/1), depgraph ratchet tests ok, both workspaces are rustfmt's own shape, fuzz 23 targets (11 corpus, 12 smoke). The first full run (`build/gate-xattr69.log`) was red only on `t-thread-join timeout=120s` in the x86_64 arm - the multi-lane stall recorded in §3.63 and §3.74, whose arm re-runs have been green; `build/gate-xattr69-x86.log` is `pass=362 fail=0` (stage 1 1567/0, 47.48 s) and this run is green.

### 3.105 A two-level index on a `metadata_csum` volume is walked and split (item 430)

Item 429 exercised the second level on a **`^metadata_csum`** image, and item
426 the one-level index on a **`metadata_csum`** one. §3.104 named the
combination as unmeasured for a reason: it is unreachable from names alone.
`metadata_csum` lowers the root's limit to 123 and a node's to 126 (the eight
tail bytes), so 9 000 names produce only `count 2` at the root (already the
image §3.101 uses), and reaching 127 node children needs ~270 000 names. The
image was therefore wrapped by hand, as §S wrapped the one-level tree.

Instrument: `probe-ext4-htree.sh` §3.105, starting from §3.101's
`metacsum.img` (128 MiB, 1 KiB blocks, 256-byte inodes, 9 000 names in `d`,
e2fsck-built index, `e2fsck -fn` clean). The script's python heredoc appends
one block to the directory's last contiguous extent (`len 37 -> 38`; adding an
extent entry instead draws `Inode 12 extent 的尾部超出了允许的值`, and under
`-fy` a truncation), allocates free block 17 938 (group 2), writes a new
interior node at **logical 180** holding the old root's two entries, leaves the
root as `count 1, limit 123, indirect_levels 2`, sets `largedir`
(`s_feature_incompat` bit 0x4000; without it e2fsck answers `根结点无效`), and
restamps every checksum it touched: the superblock (`crc32c(!0, sb[..1020])`
at 1020), the group descriptor, the block bitmap, the directory's extent block
and inode record. The checksum seed is `le32(sb + 624)` - the field the grown
rev-1 superblock carries, not byte 264 as a stale comment here said - and the
python `crc32c` (reflected 0x82F63B78, no final xor) reproduces every stored
value in the clean image first.

Result: `build/xprobe-htree/d2c/mc2.img`, root `count 1 / limit 123 / levels
2`, spine `limit 126`, directory `Size` 184320 -> 185344, `e2fsck -fn` rc 0
(`9013/32768 files, 18971/131072 blocks`), `htree_dump` `Indirect levels: 2`.

Pins (all on fresh copies, all absent-by-default env vars):

- `a_metadata_csum_index_is_walked_to_its_leaves` (`MPOS_EXT4_HTREE_CSUM_IMG`)
  restores the §3.101 walk pin **item 426's commit lost** while keeping the
  claim in §3.101's record: item 426's commit landed the pin in the same commit
  as §3.101 and item 427's `76cd1d6` dropped the test (found with
  `git log -S`), so the record described a pin that was not in the tree. It
  asserts one level, the root's limit 123 computed with `csum_tail(true)` and
  the node's 126, names `f0042`/`f8999` resolving, and 9002 entries.
- `a_two_level_index_on_a_metadata_csum_volume_is_walked`
  (`MPOS_EXT4_HTREE_CSUM2_IMG`): levels 2, root count 1, spine limit 126, both
  halves' names resolve, 9002 entries.
- `a_split_toward_a_two_level_metadata_csum_index_stamps_its_tails`
  (`MPOS_EXT4_HTREE_CSUM2_RW_IMG`): 8 000 creates `zz00000..zz0007999` fill hash
  leaves; the spine grows past its two children, every record stays keyed by
  the subtree minimum, the root stays `count 1` two levels deep, `read_dir`
  17 002, remount reads; the written image is `e2fsck -fn` rc 0
  (`17013/32768 files, 19181/131072 blocks`) and `htree_dump` still prints
  `Indirect levels: 2` with the grown spine entries (`0x2bf5f9cc`, `0x5a25c07e`,
  `0x87718fde`, `0xb612aee2`).

The split needed no code change: item 429's `frames` walk and item 426's
tail-aware limits/stamping already carry a checksummed interior node - the
8-byte `dx_tail` is written by `stamp_dx_tail` from the limit the node records.
That is exactly what this item had to prove, because both halves were only
tested on trees where the other half's condition was absent.

Counterfactual (`csum_tail` forced to 0): the walk pin asserts
`left: 124 right: 123` - the root's own limit tells the driver the index spends
eight bytes on a checksum, and a driver that does not know that refuses every
real metadata_csum index (the shape item 426 fixed one level down).

Named: the **one-to-two-level growth** (still needs 127 node children, ~270 000
names - no pin), the `dx_tail` fold itself (measured and checked by item 431,
§3.106), and the `largedir` flag on a
one-level image (a root with levels 0 but the feature set is not refused - no
claim either way).

**Gate** `build/gate-xattr70.log` exit 0 at two lanes: stage 1 **1570 tests, 0 failed (122.48 s)**, x86_64 `pass=362 fail=0` (kunit 52/0), aarch64 `pass=356 fail=0` (kunit 51/0), clippy every arm recorded (0/0, 11/11, 342/342, 270/270, 3/3, 1/1), depgraph ratchet tests ok, both workspaces are rustfmt's own shape, fuzz 23 targets (11 corpus, 12 smoke).

### 3.106 A directory index's tail is checked before it names a leaf (item 431)

The `dx_tail` fold was named unmeasured twice - by §3.101 (item 426) and by
§3.105's named list - because a brute force over the real root had produced
`0x9b47b97a` against a stored `0xc7b18c2a`. The brute force was wrong, not the
belief: the fold is `crc32c` seeded with `s_checksum_seed` (byte 624 of the
grown superblock), then the directory's inode number, then its generation, then
exactly `entries_at + count * 8` bytes of the page - the header and the used
entries, a spare slot beyond the last entry is **not** folded - then the tail's
four `dt_reserved` bytes, then one zero word. The stored answer is the last four
bytes of the index region. Measured: on probe §3.101's one-level image the root
(stored `0xfe9daa2f`) and its node (limit 126) reproduce; on §3.105's two-level
image the root (stored `0x71e5590d`) and all three interior nodes reproduce -
`probe-ext4-htree.sh` §3.106 prints `index tails: 4 checked, 0 disagree`. The
driver's own stamps (`stamp_dx_tail`, §3.101) verify too, which is the check
that matters for a split written a moment ago. After the split pins the driver's
written copies are still clean to e2fsck - `15014/32768` files for the one-level
image and `17013/32768` for the two-level one, `e2fsck -fn` rc 0 on both.

The driver carried the fold nowhere: `dx_probe` read every node with
`read_bytes` and compared only the limit words, so an index whose checksum
disagreed with its entries would be walked as if true. New private
`Core::dx_tail_ok(page, entries_at, dir_ino, dir_gen)` answers true without
`metadata_csum` (no tail to check), refuses when the computed tail or the
entries do not fit the page, and otherwise folds with `csum::dx_csum` exactly as
above. It runs on the root (`dx_root`, inside `dx_probe`) and on every node
(`dx_probe`'s walk) and every page `dx_collect_leaves` reads for a listing. The
signatures gained `dir_ino` (`dx_probe`, `dx_root`, `dx_leaf_for_name`,
`dx_leaf_blocks`, `dx_collect_leaves`), since the fold seeds from the inode; the
callers in `dir.rs` and the four probe calls in the tests already had it.

Pin `a_directory_index_whose_tail_disagrees_is_refused`
(`MPOS_EXT4_HTREE_CSUM_BAD_IMG`, a clean copy of §3.101's image): the clean
index resolves `f0042`, the test then flips one bit of the root's stored
checksum through the cache and the same lookup must answer
`Err(VfsError::Unclean)` - not `NoEntry`, not a walk. Counterfactual
(`dx_tail_ok` forced `true`, restored from `build/dx.rs.item431`): the pin
panics `a checksummed index with a wrong tail is not walked`. A listing
(`dir_entries_positioned`) goes through `dx_collect_leaves` and refuses the same
way, so a damaged index cannot be enumerated either.

Named: the fold is verified for an index that `metadata_csum` covers; a
one-level `^metadata_csum` image has no tail and is not checked (nothing to
check); the leaf fold remains its own rule; a corrupted index is refused with
`EUCLEAN` rather than repaired; the one-to-two-level growth stays named in
§3.104; the crypto family, cluster sizes beyond 8/16/256, large-cluster journal
wrap and syscall-level rename remain named.

**Gate** `build/gate-xattr72.log` exit 0 at two lanes: stage 1 **1571 tests, 0 failed (122.05 s)**, x86_64 `pass=362 fail=0` (kunit 52/0), aarch64 `pass=356 fail=0` (kunit 51/0), clippy every arm recorded (0/0, 11/11, 342/342, 270/270, 3/3, 1/1), depgraph ratchet tests ok, both workspaces are rustfmt's own shape, fuzz 23 targets (11 corpus, 12 smoke).

### 3.107 A bigalloc volume's virgin group is laid down in clusters (item 432)

§3.103 implemented `GROUP_BLOCK_UNINIT` in the bitmap's unit - blocks - and
named the case its unit was wrong for: a `bigalloc` bitmap counts clusters, so
`alloc_block` **skipped** such a group rather than write bits meaning something
else. On a real volume that is not a corner: `mke2fs -b 1024 -C 16384` (1 KiB
blocks, 16 KiB clusters, `^has_journal` this time) leaves a 1 GiB volume's
groups 2 and 6 `flags 0x7` (`_BLOCK_UNINIT | _INODE_UNINIT |
_INODE_ZEROED`), and the descriptor's free count for them is already net of the
clusters the group's own metadata touches: **8063 = 8192 - 129**, where the
block bitmap and the inode bitmap sit in the group's first cluster and the
2048-block inode table spans 128 more. (The backup groups 1, 3, 5 and 7 are
`0x5` with 8047 clusters free, and group 0 is `0x4` with 8044.) So the unit a
virgin bitmap needs is exactly the unit item 414's allocator already counts -
the initialisation was the only block-shaped piece left.

`Core::init_block_group` now computes the mask in the unit the bitmap counts:
`ratio = blocks_per_cluster`, one bit per cluster (`units[unit - g *
clusters_per_group]` for every marked block, `unit = (block - first) / ratio`),
padding bits past `ceil(count / ratio)` clusters, and no descriptor-count delta -
the free count was already net of exactly those clusters (a flex member marks
nothing, because its metadata lives in the leader's range). `alloc_block` no
longer skips a bigalloc group; it initialises it like any other and then scans
the cluster bits.

The fixture is the probe's (section T,
`MPOS_EXT4_BIGALLOC_UNINIT_IMG`): the free counts of groups 0 and 1 are read
from the image, a random file fills all but eight clusters of that sum
(`debugfs write`), leaving group 1 with seven clusters and group 2 virgin -
`e2fsck -fn` rc 0. Pin
`a_bigalloc_volume_lays_a_virgin_groups_bitmap_down_in_clusters`: the first
write takes group 1's seven clusters (a fresh file's 7 x 16 KiB extent needs no
extra index block), so the next write has nowhere to go but group 2; it must
come from group 2's range (`262145..393216`), clear `_BLOCK_UNINIT` and leave the
descriptor at **8062** clusters (one taken from 8063). Measured on the written
copy: group 2's bitmap **130 bits set** (129 metadata clusters + the one
allocated), `e2fsck -fn` **rc 0** (`14/65536 files, 275312/1048576 blocks`), and
a remount reads the byte back. Counterfactual (`alloc_block`'s old
`if has_bigalloc { continue }` reinstated, restored from
`build/alloc.rs.item432`): the pin fails with the first allocation coming from
group 3 (`395536`) - a writer that skips the virgin group silently loses the
first-fit order the format's allocator is expected to follow.

Named: a virgin **flex leader** (its bitmap covers every member's metadata; a
normal `mke2fs` initialises leaders, so no pin - a hand-built one is the next
fixture); a **backup group** that is virgin (never produced by `mke2fs`, whose
backups are `0x5`); cluster sizes outside the measured 8/16/256 ratios; and the
journal on a 1 KiB/16 KiB bigalloc volume (journal blocks are ordinary
allocations and the fixture keeps the journal off).

**Gate** `build/gate-xattr73.log` exit 0 at two lanes: stage 1 **1572 tests, 0 failed (124.02 s)**, x86_64 `pass=362 fail=0` (kunit 52/0), aarch64 `pass=356 fail=0` (kunit 51/0), clippy every arm recorded (0/0, 11/11, 342/342, 270/270, 3/3, 1/1), depgraph ratchet tests ok, both workspaces are rustfmt's own shape, fuzz 23 targets (11 corpus, 12 smoke).

### 3.108 The cluster ratio is the format's, up to 256 MiB (item 436)

§3.107 named "cluster ratios outside the measured set" as the gap it left, and
§3.89/§3.92 had measured 8, 16 and 256 blocks per cluster. The parser carried a
guard that said the same thing in code: `s_log_cluster_size > log_block_size + 8`
was refused with `ext4 carries a cluster size its block size cannot form`, i.e.
a cluster over 256 **blocks**. That bound was never the format's. Measured with
e2fsprogs 1.47 (`mke2fs -b 1024 -C <bytes> -O bigalloc,^has_journal`): 512 KiB,
1 MiB and 8 MiB clusters all build; 256 MiB gets past `mke2fs`'s validation and
fails only when it tries to allocate `/lost+found`; 1 GiB answers `无效的簇大小`.
The word is a power of two (`cluster = 1024 << word`) and ext4's ceiling is
256 MiB, so the honest bound is `log_cluster_size > 18`; the block-size
comparison (`<= log_block_size` refused) stays, because a cluster smaller than
a block is not a cluster.

The allocator needed no change - §3.107's mask and §3.89's `block_units` are
already computed from `blocks_per_cluster()`, whatever it is - so the work here
is the bound, the measurement, and the pins that say the arithmetic holds at
the edges:

| ratio | cluster | volume | `i_blocks` after a 30000-byte write | free blocks moved | e2fsck |
|---|---|---|---|---|---|
| 2 | 2 KiB | 32 MiB | 8 sectors (15 units of 2) | 30 | rc 0 |
| 32 | 32 KiB | 32 MiB | 64 sectors | 480 | rc 0 |
| 128 | 128 KiB | 32 MiB | 256 sectors | 1 920 | rc 0 |
| 512 | 512 KiB | 32 MiB | 1 024 sectors | 7 680 | rc 0 |
| 1024 | 1 MiB | 512 MiB | 2 048 sectors | 15 360 | rc 0 |
| 8192 | 8 MiB | 512 MiB | 16 384 sectors | 122 880 | rc 0 |

The numbers are what the formula says they must be: 30 000 bytes is 30 blocks,
`units = ceil(30 / ratio)`, `i_blocks = units * ratio * 2` sectors and the free
count falls by `units * ratio` blocks. The pin is
`a_bigalloc_image_at_any_cluster_ratio_writes_and_reads`
(`MPOS_EXT4_BIGALLOC_RATIO_IMG`): it reads `blocks_per_cluster()` from the
image's own superblock, writes 30 000 bytes through the driver, checks
`i_blocks` and `statfs().bfree` against those formulas, and `flush_all`s; the
probe section in `probe-ext4-xattr.sh` builds one image per ratio and the
e2fsck column above is `e2fsck -fn` on the driver-written copy. **The
counterfactual** is the old guard: on the 512-ratio image the mount itself
fails with `the test image mounts: ext4 carries a cluster size its block size
cannot form` - the pin never reaches the write.

Named: a 256 MiB cluster was not exercised here (e2fsprogs cannot populate a
volume at that ratio on this image size; §3.110 closes it on an 8 GiB one); the
ratio enters `i_blocks` in sectors, so a huge-file inode still charges one
cluster, the §3.89 shape. `docs/notes/03-filesystem.md` §3.107's named list now
points here.

**Gate** `build/gate-ratios.log` exit 0 at two lanes: stage 1 **1576 tests, 0 failed**, x86_64 `pass=363 fail=0` (kunit 53/0), aarch64 `pass=361 fail=0` (kunit 52/0).

### 3.109 A full one-level index root grows a second level (item 437)

§3.104 closed the split of a full *node* into its parent, and its named list
kept the growth of the root itself open: a directory whose one-level root is
full answered `NoSpace`. This item is that growth.

**The shape.** A one-level index's root holds the `dx_countlimit` pair at
32, the first leaf's block word at 36 and `count` (hash, block) pairs from
40; when `count == limit` (123 on a `metadata_csum` volume, measured in
§3.101) there is no slot for a sibling. The split deals those entries into
two fresh interior nodes - each with the node limit 126, the first child's
block word at 12 where the count/limit pair lives, and the rest from 16 -
and rewrites the root as two entries: an alias entry 0 naming the first node
and a real entry 1 naming the second with the hash the entry at `half`
carried (an index entry names its child's **minimum** hash, §3.104). The
root's `indirect_levels` byte grows by one and both it and the two nodes get
their `dx_tail` restamped.

**What the bug was.** The first cut mutated the caller's root page and never
wrote it back, so the next `dx_probe` re-read the old root (still one level,
still full) and split again - measured on the real `create` path: one 240-
byte name made **60 581 loop passes and 121 163 allocations** until the
volume ran out and the descriptors read zero free. So the "allocator zeroed
the group descriptors" this item started from was not a `bump_free_units`
bug at all: the allocator had simply handed out every block, and the next
pass had nothing left. The write-back is now part of the split (the root's
physical block is a parameter), and both growth sites re-read the root page
before using it - a page parsed before the loop would be stale after an
earlier growth. A second defect in the same function: clearing the root's
entry area from `at` also zeroed its **limit/count** words, so even a
persisted root failed the probe's `dx_limit == dx_root_limit` test; the
clear now starts at `at + 4` and the pair is written back explicitly.

**Pins and referee.** The fixture is the root directory *itself* full: 369
names of 245 bytes (three per 1 KiB leaf, exactly 123 leaves) written with
`debugfs -w -f`, then `e2fsck -fyD` builds the one-level root - `htree_dump`
reports `Indirect levels: 0`, count 123, limit 123, and `e2fsck -fn` is
clean. The pin `a_full_one_level_root_grows_a_second_level`
(`MPOS_EXT4_ROOTFULL_IMG`) creates 380 long names; the written image is
`e2fsck -fn` clean (`760/32768 files, 10167/131072 blocks`) and
`htree_dump` then reports `Indirect levels: 1`, count 4, limit 123. The
probe section in `probe-ext4-htree.sh` builds the fixture and prints the
variable. **The counterfactual** is the shape this replaced - the growth
refused with `NoSpace`: the pin stops at `create 0: NoSpace`.

Named: a root that fills all 123 node slots needed for a *further* growth is
not reachable with this fixture (it would take ~270 000 names); a third
level is not in the format; and the growth is only exercised with 1 KiB
blocks and `metadata_csum` (the tail arithmetic is the one measured in
§3.101).

**Gate** `build/gate-rootfull.log` exit 0 at two lanes: stage 1
**1577 tests, 0 failed**, x86_64 `pass=363 fail=0` (kunit 53/0), aarch64
`pass=361 fail=0` (kunit 52/0).

### 3.110 The 256 MiB cluster works; the group shape is the tool's choice (item 438)

§3.108 stopped at the word: it widened the superblock guard to ext4's own
ceiling (`log_cluster_size > 18` refused) but its named list still said a
256 MiB cluster "was not exercised (e2fsprogs cannot populate a volume at that
ratio here)". That was a measurement of too small an image, not of the
format: on an 8 GiB volume `mke2fs -b 1024 -C 268435456` forms the volume
cleanly (32 clusters, `e2fsck -fn` rc 0), and the driver writes and reads it.

Two guards had encoded the tool's usual answer as if it were the format's.

**The group shape.** The parser demanded exactly eight *units* per KiB
(`blocks_per_group / blocks_per_cluster == 8 * block_size`). At the 256 MiB
ceiling `mke2fs` asks for eight units per KiB but cannot place 8192 clusters
in the group it sized, so it steps down in whole eights: measured
`Clusters per group: 8184` with `Blocks per group: 2 145 386 496` (= 8184 x
262 144). A group is a **whole number of units, at most eight per KiB** - the
exact count is the tool's, not the format's. The check now accepts any count
that is a whole number of units, at least 8 and at most `8 * block_size`,
and still refuses a non-multiple or an over-large group; the message says so.

**The bitmap checksum's length.** `refresh_group_csums` folded the whole
1 KiB bitmap block into the group's `bg_block_bitmap_csum`, but the map is
one bit per unit rounded up: `ceil(units / 8)` bytes, which is 1023 at 8184
units. e2fsprogs folds only the live bytes, so the driver's stamp on a
stepped-down group drew `块位图的差异：组 0 块位图与校验和不符。已忽略`. The
fold now uses the live length (and still the whole block on the standard
eight-per-KiB group, so no other volume's stamp moves).

**Pins and numbers.** `a_bigalloc_image_at_any_cluster_ratio_writes_and_reads`
(`MPOS_EXT4_BIGALLOC_RATIO_IMG`) now also runs on a 256 MiB-cluster image; on
the 8 GiB probe image: a 30 000-byte write is one cluster, `i_blocks`
524 288 sectors (`1 x 262 144 x 2`), `statfs().bfree` falls **262 144** blocks
(one cluster; 7 077 888 -> 6 815 744 on the written copy), and `e2fsck -fn` is
rc 0. Probe section builds the 8 GiB image beside the other ratios (its
`SZ` case is the only difference). Counterfactual: the old group guard refused
the mount (`ext4 clusters-per-group is not the standard eight per KiB`), and
the old bitmap fold left the volume with the `块位图...校验和不符` complaint.

Named: the group step-down is measured only at the 256 MiB ceiling (the other
ratios' images have a full 8192-unit group); the inode table / flex layouts at
this ratio are not exercised (the image has one group, no flex); and a
cluster this large makes every write charge 256 MiB of volume even for one
byte, which is the format's cost, not the driver's.

**Gate** `build/gate-c256.log` exit 0 at two lanes: stage 1 **1578 tests, 0 failed**, x86_64 `pass=363 fail=0` (kunit 53/0), aarch64 `pass=361 fail=0` (kunit 52/0).

### 3.111 A virgin backup group is laid down without stealing its count (item 439)

§3.104's named list left "a virgin backup group" open: the layout is the same
inode/bitmap/table shape, but a backup group's superblock copy sits in its
range, and that copy's cost is already in the descriptor.

**Measured** on a 32 MiB, 1 KiB-block image (`mke2fs -b 1024 -I 256
-O ^has_journal,^orphan_file,dir_index`, four groups, `flex_bg` on by
default): group 1's descriptor says **free 7935 of 8192**, i.e. it already
excludes its **257** blocks (superblock copy 1, descriptor copy 1,
`reserved_gdt_blocks` 255). The group's own bitmaps and inode table are not in
its range at all - `flex_bg` packs every group's bitmap and table into group
0 (`bb 258/259/260/261`, `it 266/778/1290/1802`), so `own` counted **zero**
blocks for group 1. `init_block_group`'s delta is `used - own`, so laying the
group down computed `257 - 0 = 257` and took those 257 blocks twice: the
descriptor free fell from 7935 to 7678, and every later e2fsck said the count
disagreed with the map.

**The fix**, in `src/vfs/ext4/alloc.rs::init_block_group`: the backup branch
already marks `start`, `start + 1 + b` for `desc_blocks + reserved_gdt`; those
blocks are now added to `own` too (clamped to the group's range). `own` is
"the part the descriptor has *already* excluded", so a backup group's `used`
and `own` agree and `delta` is zero.

**The mount check had to learn the same distinction.** `Core::mount`'s
descriptor-versus-bitmap count check (and the bitmap's checksum check) now
skips a group whose `bg_flags` still says `_BLOCK_UNINIT`: that group's map is
zeros **by definition** while its descriptor already netted the local metadata
out, so checking either promise reads the layout that is not in use
(`ext4 block bitmap disagrees with the descriptor's free-block count` was the
refusal a legitimately virgin group drew).

**Pin and numbers.** `a_virgin_backup_group_is_laid_down_without_stealing_its_free_count`
(`MPOS_EXT4_BACKUP_UNINIT_IMG`): the crafted image marks group 1
`_BLOCK_UNINIT` on an otherwise clean 32 MiB volume; group 0's 5865 free
blocks are filled, one block spills into group 1. Asserts the group is a
backup (its first block's superblock magic), that its descriptor free was
7935 = 8192 - 257, that the flag clears, that the count is **7934**
(8192 - 257 - 1 - one block taken, not 257), that the bitmap marks exactly the
257 metadata bits + the block taken, and that a remount sees the file.
Counterfactual (the backup copy not counted in `own`): the same pin reads
**7677** where it wants 7934. `e2fsck -fn` on the written copy: rc 0
(`12/8192 files`), group 1 flags `0x5` free 7934. Probe section builds the
image (and prints groups 0-3).

Named: a virgin **flex leader** (where the members' metadata would land in the
leader's own range) is still unmeasured; a virgin backup group on a volume
with `has_64bit` counters or `resize_inode` absent (reserved GDT 0) is not
exercised; and the mount-time skip trusts `_BLOCK_UNINIT` the way e2fsprogs
does, so a descriptor that sets the flag on an initialized map is a corrupt
volume this driver will then not notice until the first allocation.

**Gate** `build/gate-bbk.log` exit 0 at two lanes: stage 1 **1579 tests, 0 failed**, x86_64 `pass=363 fail=0` (kunit 53/0), aarch64 `pass=361 fail=0` (kunit 52/0).

### 3.112 A virgin flex leader is not a state a valid volume can have (item 440)

§3.111's named list left "a virgin flex leader" open. It is closed as
**impossible**, and the arithmetic is defensive.

With `flex_bg`, a flex's first group hosts every member's bitmap and inode
table. Its own inode table is therefore inside its own range; marking the
leader `_BLOCK_UNINIT` while those blocks are in use contradicts the map, and
`e2fsck` refuses the image: `组 8 块已被使用，但组被标记为 BLOCK_UNINIT`
(measured on a constructed 256 MiB `-G 8` image whose leader 8 was zeroed and
flagged). `mke2fs` always initializes a flex leader for exactly that reason.

The driver's `init_block_group` had the same blind spot the backup group did
(§3.111): it marked every member's metadata inside the leader's range but
counted only the leader's own 514 blocks in `own`, so a constructed virgin
leader's delta would have been `4112 - 514 = 3598` and the free count would
have fallen to **482** instead of staying 4080. The flex loop now counts the
other members' blocks in `own` - the leader's descriptor already excludes them
(measured free 4080 of 8192), so `used == own` and the delta is zero.

The pin `a_virgin_flex_leader_is_laid_down_without_stealing_its_members_copies`
(`MPOS_EXT4_FLEX_UNINIT_IMG`) mounts the constructed image, calls
`init_block_group` on the leader, and asserts the flag clears, the count stays
**4080**, and exactly the 4112 metadata bits are marked. Counterfactual: 482.
It is an **arithmetic pin on a refused state**, not a contract; the probe
section prints the e2fsck refusal beside it so nobody reads the image as
valid. Named: nothing further - a valid volume cannot reach this path, and the
code cannot be made to fail on it without lying about the descriptor.

**Gate** `build/gate-fl.log` exit 0 at two lanes: stage 1 **1580 tests, 0 failed**, x86_64 `pass=363 fail=0` (kunit 53/0), aarch64 `pass=361 fail=0` (kunit 52/0).

### 3.113 A wrapped transaction on a bigalloc volume is replayed (item 441)

§3.107's named list left "journal wraparound on a large-cluster volume" open.
Closed as a **coverage pin**: the ring is per log *block*, and the cluster unit
enters only the allocation of the home blocks, so no driver change was needed -
but the combination had never been measured.

**Measured** on a 32 MiB, 1 KiB-block, 16 KiB-cluster image
(`mke2fs -b 1024 -C 16384 -O bigalloc,^metadata_csum`): the journal is inode
8's 4096 blocks at fs blocks **624..4719**; a transaction crafted with its
descriptor on the **last** log block (4095), its data on log block 1 and its
commit on block 2, `s_start = 4095`, `RECOVER` set, is replayed by `e2fsck -fy`
(`正在恢复日志`) and `f` reads back the new body; the resulting image is
`e2fsck -fn` clean.

**The pins.** `a_wrapped_transaction_on_a_bigalloc_volume_is_replayed`
(`MPOS_EXT4_WRAP_BA_IMG`) mounts that image - the log replays before the mount
is handed out, the file reads `NEW-WRAP-CONTENT`, `s_start` checkpoints to 0 -
then creates and writes a 20 000-byte file through the driver, flushes, and
remounts; `i_blocks` charges **64** sectors (two 16 KiB clusters), the log
superblock's sequence advances, and `e2fsck -fn` on the written copy is rc 0.
**Counterfactual** (the ring walk made linear): the same pin fails with the
file still reading `OLD-CONTENT-WRAP` - the descriptor on the last log block is
never followed. Probe section U crafts and replays the image.

Named: a large-cluster volume whose journal itself was made with
`metadata_csum` (the checksummed-journal feature is still refused), and a wrap
on a volume where the log's free range is smaller than one cluster's worth of
home blocks (journal capacity is counted in blocks; the chunker would split).

**Gate** `build/gate-jba.log` exit 0 at two lanes: stage 1 **1581 tests, 0 failed**, x86_64 `pass=363 fail=0` (kunit 53/0), aarch64 `pass=361 fail=0` (kunit 52/0).

## §3.114 An inline body is written in place, and grows into blocks (item 442)

§3.59 read the `inline_data` layout and stopped at the write side: every write
that made an inline file or directory grow would have had to convert the inode,
so the driver mounted such volumes read-only. That conversion is now written,
in two halves chosen by whether the new body fits the 60 bytes `i_block` itself
holds.

**In place.** While both the old and the new length are at most 60, the bytes
live entirely in the record: the driver patches `i_block`'s fifteen words and
rewrites the inode. Measured: a 30-byte `v30` overwritten with ten `x` bytes
keeps its remaining twenty bytes and reads back exactly that.

**Conversion, regular file.** A body longer than 60 bytes - either the old one,
whose tail sits in the `system.data` attribute, or the new one, which would need
one - is read whole through `inode::inline_data`, its mapping reset to an extent
tree, its flag changed from `INLINE_DATA` to `EXTENTS`, the bytes written through
the ordinary `bmap_ensure` loop block by block, and the tail entry removed. The
removal is the xattr store rebuilding the in-inode area from the `user.*`
entries alone: `system.data` has the SYSTEM name index and is not among them, so
it is dropped rather than carried forward as something else. Measured on the
probe image: `v70` (70 bytes, a tail) grown to 200 becomes flags `0x80000`,
`Size: 200`, `Blockcount: 2`, and the written image is `e2fsck -fn` clean.

**Conversion, directory.** A directory's inline body is `[parent u32][dirents]`
and has no `.`/`..` on disk, so the destination block is built by `dir_init`
(which writes them) and each stored dirent is re-inserted with `dir_try_insert` -
the format's own rec_len and file type, not this function's guesses. The
mapping is reset and the flag cleared **before** `bmap_ensure` runs, because an
inline inode's first 60 bytes are data and the block path would read them as a
pointer table (the first cut refused with `Corrupt` for exactly that). Measured:
`d` (holding `a` and `b`) becomes flags `0x80000`, `Size: 1024`, and the file
created inside it is still there after a remount.

The volume is therefore no longer forced read-only: `Super::must_read_only` and
`Core::set_read_only` no longer name `has_inline_data`; what is still refused is
a superblock checksum that cannot be trusted or a log that could not be
replayed. A new empty directory is made in block form by the driver's own
create, which is a valid ext4 directory; the inline form is what e2fsprogs
writes for a small directory on a Linux mount, and reading it - and converting
it on first mutation - is what this half provides.

**Pin.** `an_inline_body_is_written_in_place_and_converted_when_it_grows`
(`MPOS_EXT4_INLINE_RW_IMG`, a copy of `probe-ext4-inline.sh`'s image with
`^metadata_csum`): overwrites `v30` in place, grows `v70` to 200 bytes, truncates
`v30` past the record (conversion) and `v120` down to 40 bytes (the tail is
dropped), creates a file inside the inline `d` (converting it) and one in the
block-backed root, flushes, and reads them all back from a fresh mount of the
same device. The
written copy is `e2fsck -fn` rc 0 (`22/4096 files`, `1305/16384 blocks`).
Counterfactual: with the inline branch disabled, the first overwrite answers
`Corrupt` (the block path cannot read an inline inode's `i_block` as an extent
root).

**Named.** (The first and third were closed by §3.115: the `system.data` writer
now keeps a body up to **128** bytes inline, and the checksummed volume is
pinned. Left open:) A directory whose stored dirents would not fit one block
after conversion is refused (the inline form's own ceiling makes that
unreachable today).

**Gate** `build/gate-inline-write.log` exit 0 at two lanes: stage 1 **1582 tests, 0 failed**, x86_64 `pass=363 fail=0` (kunit 53/0), aarch64 `pass=361 fail=0` (kunit 52/0).

## §3.115 An inline body's tail is written, so the record's own room is used (item 443)

§3.114 closed the write path but named its own ceiling: a body past the 60 bytes
`i_block` holds converted to blocks even though `system.data` leaves up to 68
more bytes in a 256-byte inode record - because nothing wrote that tail. It is
written now.

**The store carries the tail.** `xattr::Attributes` gained `system_data:
Option<Vec<u8>>` beside its `user.*` entries. `from_record` captures the
`system.data` value; `store_into` appends it as a SYSTEM-index entry named
`data` (4-byte name, `e_value_offs` relative to IFIRST, `e_hash` 0 - the
measured in-inode shape), packing its value below the `user.*` values;
`store_into_block` refuses a set that carries one (the system namespace is never
an external block's business). The overlap check now reserves the four-byte
terminator word (`value_cursor < start + header_size + 4`), so the terminator
write cannot land on the first byte of a value.

**The capacity is measured, not assumed.** `xattr::inline_tail_capacity(record)`
returns the tail bytes a record can hold: `value_floor - (start + header_size +
4)` floored to four, where `value_floor` is the lowest in-inode `user.*` value
(the record's end when there is none). Measured on a fresh 256-byte record
(`i_extra_isize` 32): **68** tail bytes, i.e. a **128-byte** body; one 8-byte
`user.note` shrinks it to **40**. The probe agrees: a 120-byte file keeps a
60-byte tail at `value_offs 0x20`, and 129 bytes is the first size that converts.

**The writer.** `Core::inline_capacity(ino)` is 60 plus that room;
`Core::set_inline_tail(ino, tail)` lays the tail (or clears it) through
`edit_inode_xattrs` under one inode-checksum recompute. `write_at` and `truncate`
take the inline branch whenever the **whole** resulting body fits the capacity -
patch `i_block`, then set or clear the tail - and convert only past it.
`store_xattrs` threads `system_data` through both its trial and final passes, so
a `setxattr` neither drops the body nor asks a block to hold it.

**Pins.** The crate's `xattr::write_tests` gained four: 68 bytes fits, 69 is
refused (`false`, never a truncated tail), a user value takes room (40), a block
refuses a system tail. The driver pin
`an_inline_body_is_written_in_place_and_converted_when_it_grows`
(`MPOS_EXT4_INLINE_RW_IMG`) now grows `v30` from 30 to 100 bytes and asserts the
record stays inline (`flags 0x10000000`, `i_blocks 0`, tail 40), then to 200 and
asserts it converts (`flags 0x80000`, no tail). A new
`an_inline_body_stays_inline_on_a_checksummed_volume`
(`MPOS_EXT4_INLINE_CSUM_IMG`, probe section E builds the `metadata_csum`
writable copy) writes the same 100-byte body, asserts it stayed inline, flushes,
and reads it back from a fresh mount - which also exercises `read_inode_checked`,
so a wrong checksum restamp would answer `EUCLEAN`. Both written copies are
`e2fsck -fn` rc 0: `rw.img` `22/4096 files`, `rwc.img` `16/4096 files`.
Counterfactual: with `set_inline_tail` reduced to clearing, the 100-byte write
converts (`flags 0x80000`) as before.

**Example.** `crates/ext4/examples/inline.rs`: `cargo run -p mpos-ext4 --example
inline` runs a self-contained 100-byte split (head into `i_block`, 40-byte tail
through `store_into`, read back with `inline_data`, capacities 128 and
100-with-a-user-value); with `-- <image> <ino>` it reads one inode out of a real
image - superblock, group descriptor (32- and 64-byte), inode table - and prints
its kind, size, flags and the head/tail body. Verified on the probe image
(`v100`: 60+40, `v120`: 60+60) and on a 64-bit `metadata_csum` 4 KiB-block image.

**Named.** A 128-byte inode has no xattr area, so a tail has nowhere to go and
the body converts past 60, as before. An inline directory still converts on
first mutation (its body is not a `system.data` tail). The tail writer refuses
cleanly when the room is short, but no path shrinks a `user.*` set to make room
for a growing body - it converts instead.

**Verification.** Host unit suite `cargo test -p mpos --lib --target
x86_64-unknown-linux-gnu`: **927 passed, 0 failed**. Crate suite `cargo test -p
mpos-ext4 --lib`: **110 passed, 0 failed**. Integration (both probe images,
driver-written): `2 passed`; `e2fsck -fn` rc 0 on both written copies.
`cargo xtask clippy` exit 0 (within the ratchet); both fmt workspaces clean. The
kernel sweep was not run for this item: the change is host-tested driver code
and the request was to verify outside the kernel.

## §3.116 The journal's own feature bits are named, and the 64-bit tag is replayed (item 444)

**The names were read off e2fsprogs, and three constants were wrong.** `dumpe2fs
-h` prints the name of every `s_feature_incompat` bit set on the journal
superblock (`Journal features:`), and the probe now loops bits 1,2,4,8,16,32 to
print each. Measured (e2fsprogs 1.47.4):

| bit | `dumpe2fs -h` name |
|---|---|
| `0x01` | `journal_incompat_revoke` |
| `0x02` | **`journal_64bit`** |
| `0x04` | `journal_async_commit` |
| `0x08` | `journal_checksum_v2` |
| `0x10` | `journal_checksum_v3` |
| `0x20` | `FEATURE_I5` (fast commit) |

§3.58 had read `64BIT` as `0x8` and the checksum features as `0x2`/`0x4` - two
bits off, so the crate's `INCOMPAT_64BIT`, `INCOMPAT_CHECKSUM_V2`/`_V3` were all
wrong. The consequence was real: a journal declaring `0x10` (`checksum_v3`) was
**accepted** and then misparsed, where §3.58 thought it was accepting a 64-bit
journal. The probe's old `t4` also labelled `0x8` "64BIT"; it is corrected to
"`0x8` = checksum_v2, no checksums => corrupt".

**The wide tag is 12 bytes, measured.** A journal declaring `0x2` widens each
`journal_block_tag_t` from 8 to **12 bytes**: `t_blocknr` be32, `t_checksum`
be16, `t_flags` be16, then `t_blocknr_high` be32 (the low first, the high last);
the 16-byte uuid still follows unless `SAME_UUID`. The probe crafts one (12-byte
tag, `LAST_TAG`) on a `has_journal` image and hands it to `e2fsck -fy`: `logdump`
prints `FS block 1204 logged at journal block 2 (flags 0x8)` and `Found expected
sequence 1, type 2 (commit block) at block 3`, and `e2fsck` prints `正在恢复日志`
and replays the logged bytes. So the tag shape is measured, not guessed.

**What landed.** `crates/ext4/src/journal.rs`: the six `INCOMPAT_*` constants and
`COMPAT_CHECKSUM` carry the measured values; `UNMEASURED_INCOMPAT` is
`ASYNC_COMMIT|CHECKSUM_V2|CHECKSUM_V3|FAST_COMMIT` (64BIT excluded now that it is
read). `Super::parse` refuses any `UNMEASURED_INCOMPAT` bit, any `COMPAT_CHECKSUM`
bit, or a nonzero `checksum_type`; `Super::wide_tags()` reads the 64BIT bit. New
`descriptor_tags(block, uuid, wide_tags)` reads 12-byte tags when wide and 8
otherwise; `plan` chooses the width from the journal superblock's own feature
word (the *revoke* record width still comes from the filesystem's 64BIT, per
§3.58). `descriptor()` stays a narrow wrapper, so the fuzz target and the old
pins are unchanged.

**Counterfactual.** Reading a 12-byte-tag descriptor as narrow shifts every tag
by 4 bytes: the pin `a_widened_tag_reads_a_block_above_the_thirty_two_bit_line`
reads the same bytes both ways and the narrow walk drops the high word (block
`0x102` instead of `0x102_0000_0000`), and on a real two-tag descriptor the
commit would not be found - a crashed 64BIT volume would be left read-only
rather than replayed. The driver pin
`a_committed_64bit_journal_is_replayed_when_the_volume_mounts` proves the wide
path lands the committed write (`wide-tags!!`) with the volume writable.

**Still refused, named not hidden.** Journal checksums (`checksum_v2`/`_v3`,
`async_commit`, fast commit) and any nonzero `s_checksum_type` are refused: this
`e2fsprogs` will not enable journal checksums (`tune2fs`/`mke2fs` decline), so a
checksummed journal cannot be brought into existence here to measure against -
unmeasured, therefore refused rather than replayed blind.

**Verification.** Crate suite `cargo test -p mpos-ext4 --lib`: **113 passed**
(four new pins replacing the one feature-mask test). Driver host test
`a_committed_64bit_journal_is_replayed_when_the_volume_mounts` passes. Probe
`docs/notes/probes/probe-ext4-journal.sh` §V prints the bit table and replays
the crafted 64-bit-tag transaction (e2fsck `正在恢复日志`, content replaced).


## §3.117 The format crate is shown usable without a kernel: an `ls` over an image (item 445)

The crate's README promises three callers — the driver, a fuzz target, and "a
tool that inspects an image without mounting it" — and only the first two were
demonstrated. `crates/ext4/examples/ls.rs` is the third made concrete: a `std`
example that lists a directory of an image with no block device and no mount,
resolving superblock → group descriptor → inode table itself and following the
inode's mapping to its data blocks.

**What it exercises of the public format code, honestly.** `Super::parse` gives
the block size and the descriptor size; the descriptor's `inode_table` low word
(and its high word when `desc_size > 0x28`) places the record; `InodeData::parse`
classifies it. Data blocks come from the extent tree (`ext_root`, `ext_entries`,
`ext_depth`, and a depth recursion over `ext_index` down to `ext_leaf`, skipping
`ext_len`'s unwritten runs) or, for a block-mapped inode, the twelve direct
pointers and one singly-indirect block. Every data block is handed to
`dirent::dir_walk`, and an inline directory to `inline_dir_body`. The example
does **not** walk the htree: an index's node bytes hide in the slack of fake
dirents (inode 0) that `dir_walk` skips, so walking every data block enumerates
the leaves — the crate's own `INODE_INDEX_FL` doc says reads are immune for the
same reason.

**Measured against e2fsprogs.** `docs/notes/probes/probe-ext4-ls.sh` builds the
images and prints `debugfs -R "ls -l <dir>"` beside the example's own listing:

- a small tree — `/` = `.`, `..`, `lost+found`, `d`, `one.txt`; `/d` =
  `.`, `..`, `alpha.txt`, `beta.txt`, `link` (a symlink, listed as `l`) — matches
  `debugfs` entry-for-entry, inode numbers and all;
- a directory of 300 files rebuilt by `e2fsck -fD` into a real two-level htree
  (`Flags: 0x81000`, `Size: 16384`, sixteen data blocks holding `dx_root`, an
  index node and the leaves) is listed as **302 entries** (300 files + `.` +
  `..`) by both `debugfs` and the example, so the "walk every data block"
  argument holds where the index actually stands;
- both images are `e2fsck -fn` clean (`318/4096 files`).

**Named, not hidden.** A path component `..` is taken from the on-disk entries,
not climbed, so the example walks absolute paths from inode 2 and refuses a
literal `..` (nothing in a listing needs the climb). A sparse directory leaf
would be printed at its physical position rather than its logical gap, because
the walk sorts extents by logical block but does not synthesize holes — a
directory is never sparse today. The block-map arm is only constructible, since
every `mke2fs` directory is extent-mapped; it is there because an old ext2 image
is a legitimate input. The example and the probe are `std`; they build with
`--target x86_64-unknown-linux-gnu` (the workspace pins the bare-metal target).

**Verification.** `cargo build -p mpos-ext4 --target x86_64-unknown-linux-gnu
--example ls` clean; the probe above prints matching listings and clean images.

## §3.118 A `meta_bg` volume's descriptor table is read through its meta block groups (item 446)

`meta_bg` (`s_feature_incompat` bit 4) was on the refused list: the descriptor
table is not one contiguous run after the superblock, so a reader that assumes
`block = superblock+1 + index*desc_size / block_size` finds a bitmap where a
descriptor should be. It is now served **read-only** - refusing an entire
mountable volume was the stronger answer than the format requires.

**The layout, measured.** `probe-ext4-metabg.sh` builds a 300000-block volume
(37 groups, 8192 blocks/group, 1 KiB blocks, 64-byte descriptors) with
`-O ^resize_inode,meta_bg`. 64-byte descriptors on a 1 KiB block are **16 per
block**, so a meta group is 16 groups; `dumpe2fs` names each group's governing
descriptor and the three places the table lives:

| groups | governing descriptor block |
|---|---|
| 0..15 | 2 (the block after the superblock) |
| 16..31 | 131073 (the first block of group 16) |
| 32..36 | 262145 (the first block of group 32) |

Group 27's descriptor is at 131073; the contiguous formula would read block 3
(a bitmap). `Super::group_desc_loc(group) -> (block, offset)` is that
arithmetic in one place - `first block of the meta group's first group`
(`sb_block+1` for group 0, `first_data_block + first_group*blocks_per_group`
otherwise), byte `(group % per_block) * desc_size` - and the driver's descriptor
reader, its checksum verifier, its write-back of a descriptor, and the
`examples/ls.rs` image walker all call it, so an image that one reads the others
read the same way.

**Read-only, and why.** A writable mount would also have to lay the **backup**
descriptor copies the format scatters - `dumpe2fs` lists copies at 122881,
139265, 253953, 262145 and 270337 on this image - and `init_block_group`'s
backup marking assumes the old contiguous table. `Super::parse` therefore
sets `must_read_only` when the bit is on, so a `meta_bg` volume mounts read-only
instead of being refused outright; writing it is the next step.

**Verification.** `e2fsck -fn` calls the image clean; `examples/ls.rs` lists `/`
as 4404 lines, matching `debugfs -R "ls -l /"` line-for-line. Pins: the crate
`superblock::tests::a_meta_bg_table_puts_a_descriptor_in_its_meta_groups_first_block`
(group 0/31 in block 2, 32/33 in block 262145, and a plain volume still
contiguous), and the driver
`a_meta_bg_table_is_read_through_its_meta_groups` (`MPOS_EXT4_METABG_IMG`;
`f04399` is inode 4411, group 27, found through block 131073 which the assertion
shows is **not** the contiguous block 3; the mount is read-only).

**Named.** Writing a `meta_bg` volume (the scattered backup copies); and a
volume with `s_first_meta_bg > 0`, where the first meta groups keep the old
shape and only later ones move - `group_desc_loc` handles the mix, but this
tool's `mke2fs` writes `first_meta_bg = 0`, so no image exercises the boundary.

## §3.119 A small inline directory edits its own record (item 447)

Item 442 converted an inline directory to a block-backed one on the **first**
mutation - `inline_dir_to_extents` rebuilt the body into a page and cleared the
flag on every add, remove or rename. That is correct but wasteful: a directory
whose entries still fit the sixty bytes `i_block` holds does not need a block,
and e2fsprogs does not give it one. The probe's `d` (from `debugfs -R "mkdir d"`
then two writes) is inline with `Flags 0x10000000`, `Blockcount 0`, `Size 60`,
holding `a` (rec_len 12) and `b` (rec_len 44, its 12 used bytes leaving 32 of
slack) - so the format and the reference tools keep several names in the record.

**The body.** `[parent u32][ext4_dir_entry_2 …]`: a four-byte parent number, then
dirents whose last `rec_len` reaches the end; `i_size` counts the parent word
(`size = 4 + sum(rec_len)`), and neither `.` nor `..` is stored. The driver's
readers strip the parent word (`inode::inline_dir_body`); the writers patch the
60-byte `i_block` in place (`store_inline_dir_body` packs it back into the
fifteen words and sets `i_size`/`i_blocks`).

**The edits.** `dir_add`, `dir_remove`, `rewrite_entry` and `set_dir_parent`
gained inline branches: an insert first reuses an emptied entry (inode 0) with
room, else carves the slack out of an existing one (`rec_len` split into `used`
plus a new entry), else appends while the body stays within 60 bytes - and only
when it does not fit calls `inline_dir_to_extents`. A removal zeroes the entry's
inode number in place; a rename rewrites the four bytes it points at; a `..`
rewrite sets the body's first word. One gap surfaced only under the test: the
block `lookup` had an inline branch, but `unlink` resolves the name through
`Core::dir_lookup`, which did **not** - so an inline unlink answered `NoEntry`.
`dir_lookup` gained the same branch, and every core caller (unlink, rename) now
sees the entries VFS `lookup` already did.

**Verification.** `probe-ext4-inline.sh` section F copies the image to
`rd.img`; the pin `an_inline_directory_keeps_its_entries_in_place`
(`MPOS_EXT4_INLINE_DIR_IMG`, on its own copy) creates `newf`, asserts `d` stays
inline (`flags 0x10000000`, `i_blocks 0`, `size <= 60`, listing `a`/`b`/`newf`),
then unlinks `a` and asserts it stays inline with `b`/`newf` left. After
`flush_all`, `e2fsck -fn build/inline-probe/rd.img.dirtest` is rc 0 and `debugfs
ls -l d` shows `a`'s inode zeroed with the other two present.

**Named.** A name that does not fit the 60-byte body still converts, and the
converted directory takes the ordinary block/htree path; a directory has no
`system.data` tail, so unlike a file (item 443) it cannot use the record's extra
room.

## §3.120 A `sparse_super2` volume keeps its backups where the superblock names them

`sparse_super2` was refused outright (`COMPAT_SUPPORTED` did not list it, so
`Super::parse` answered "does not know about"), and it is not where its name
suggests: it is a **compat** bit (`0x200`, bit 9), not an ro_compat one, and
`mke2fs` sets it *together* with `sparse_super`. A reader that tested only
`sparse_super` would leave the copies in the powers of 3, 5 and 7 (`3, 5, 6,
7 …`) and miss the real ones.

**Measured** on a 64 MiB, 1 KiB-block image (`mke2fs -O
sparse_super2,^has_journal`, eight groups): `compat = 0x238` (both
`resize_inode`/`dir_index`/`ext_attr` and `sparse_super2`), `ro_compat = 0x46b`,
and `s_backup_bgs` (superblock bytes `0x24C`/`0x250`) = **1, 7**. A raw magic
scan (a superblock copy's `0xEF53` at each group's start block `+56`) finds
copies **only at groups 0, 1 and 7**; groups 2-6 carry no copy. So
`sparse_super2` overrides the sparse rule: backups are group 0 and the two
named groups, nothing else.

**The change.** `Super` gained `has_sparse_super2` (from `compat & 0x200`) and
`backup_bgs: [u32; 2]` (bytes `0x24C`/`0x250`); the bit moved from
`COMPAT_REFUSED` to `COMPAT_SUPPORTED`. The backup predicate is now one method (moved onto `Super::is_backup_group` in
§3.121), which `init_block_group` calls: `sparse_super2` wins when set (`g == 0 || g == backup_bgs[0] || g ==
backup_bgs[1]`), else `!has_sparse_super` means every group, else the
powers-of-3/5/7 rule. Because the bit is supported rather than refused, such a
volume mounts and writes.

**Verification.** `probe-ext4-sparse-super2.sh` builds the image, prints the
features, `s_backup_bgs`, the raw group/magic scan, a clean `e2fsck -fn`, and a
writable copy. The pin
`a_sparse_super2_volume_lays_its_backups_where_the_superblock_names_them`
(`MPOS_EXT4_SP2_IMG`) asserts `has_sparse_super2`, `backup_bgs == [1,7]`, and
that `is_backup_group` yields exactly `{0,1,7}`; then it writes ~8.4 MiB
(`blocks_per_group * block + 4096`), which spills out of group 1's ~7.9 MiB of
free space into group 2 - a group the old sparse rule would have called a
backup - reads the bytes back and `flush_all`s. `e2fsck -fn` on the written
copy is rc 0 (`12/16384 files`, `13097/65536 blocks`), i.e. group 2's bitmap was
laid down as an ordinary group with no unmarked copy for fsck to find.

**Named.** Writing a `sparse_super2` volume relies on the backup marking being
right; a volume whose `s_backup_bgs` names a group past the last, or a mix of
the two sparse rules in one image, is not exercised (`mke2fs` writes the pair
together). The same code path serves the copy's reserved GDT as before.

## §3.121 The backup rule is one method on `Super`, and an `info` example reads an image

Which groups carry a metadata copy was decided in the allocator
(`Core::is_backup_group`, §3.120), but it is a property of the *format* - the
superblock's feature bits and `s_backup_bgs` - not of allocation. A second
caller needed it: the `info` example, which prints a per-group table the way
`dumpe2fs` does. Rather than copy the two-shape rule into an example (where it
could drift from the allocator's), it moved to `superblock::Super::is_backup_group
(group) -> bool`, and `Core::is_backup_group` now delegates. One question, one
answer, asked from both the write path and an image reader.

**The example.** `crates/ext4/examples/info.rs` (`cargo run -p mpos-ext4
--example info -- <image>`) prints the superblock's own words (name, UUID,
decoded features, state, block/inode geometry, whether it mounts writable), the
group count, the backup-group list, and a per-group table - first/last block,
the descriptor's free block/inode counts (high halves when the descriptor is 64
bytes), whether the group is a backup, and its `bg_flags`. It reads descriptors
through `Super::group_desc_loc` (§3.118) and decodes them the way the driver's
`Core::group` does, so a `meta_bg` or `sparse_super2` image is summarised
correctly with no kernel.

**Verification.** `probe-ext4-info.sh` builds three images whose layouts
deliberately differ - a plain one (no sparse bit, every group a copy), a
`sparse_super2` one (copies at 0, 1, 7), and a `meta_bg` one with 37 groups
(scattered descriptors) - and for each asserts the example's group count, total
free blocks vs `dumpe2fs -h`, and `Backup groups:` list vs a raw magic scan
(copies carry `0xEF53` at their group's start `+56`). All three agree
(`groups=4/8/37`, backup lists `{0,1,2,3}` / `{0,1,7}` / `{0,1,3,5,7,9,25,27}`).
The crate test `a_backup_group_is_named_by_the_sparse_rule_the_superblock_carries`
pins the rule on synthetic superblocks: no bit means every group, `sparse_super`
gives 0/1 and the powers of 3, 5 and 7, and `sparse_super2` (set beside it)
gives only 0 and its two named groups.

**Named.** The example decodes the descriptor itself (the crate still has no
`Group` parser); it prints `bg_flags` as hex rather than naming each bit beyond
the three the crate defines; and it does not read file contents (that is `ls`
and `inline`).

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

## §3.123 `setsockopt(SO_ATTACH_FILTER)` is accepted and not run — the udev monitor a compositor could not bind

**Measured 2026-12-04, in the guest.** `weston` 16 with the libinput backend went
`initializing drm backend` → `using /dev/dri/card0` → `GL renderer: virgl` →
`udev: failed to bind the udev monitor` → `failed to create input devices` →
`fatal: failed to create compositor backend`, then died of `SIGSEGV` inside
`libgallium` while unwinding that failed start.

**The chain, one call at a time.** The same `libudev.so.1` reached through
`ctypes` answers everything the monitor needs - `udev_new()` non-null,
`udev_monitor_new_from_netlink()` non-null, `enable_receiving()` `0`, `fd 3` - and
the same calls with `udev_monitor_filter_add_match_subsystem_devtype(mon, "input",
NULL)` inserted first return `enable_receiving() == -92`. `92` is
`ENOPROTOOPT`: libudev applies the collected subsystem filter as a **kernel BPF
program** (`setsockopt(SO_ATTACH_FILTER)`) on the way into
`udev_monitor_enable_receiving`, and this kernel's `uevent::option_named` fell
through to `_ => ENOPROTOOPT` for option 26 (`src/uevent.rs:534`). A monitor that
cannot attach its filter is reported as unbound, so libinput creates no seat, so
the compositor has no backend. `user/tests/src/bin/net/t-uevent-monitor.rs` had
passed for months because it never added a filter - the refusal lived one option
away from the five it did check.

**The fix.** `src/net/socket.rs` accepts `SO_ATTACH_FILTER` (26) and
`SO_DETACH_FILTER` (27) on a device-event socket and runs neither: there is no
BPF here, so the subscriber receives **every** device event and its own userspace
filter narrows the superset. That is a named gap, and a strictly better answer
than a refusal that hides every input device. The attach still validates the
`struct sock_fprog` header (`len` readable, `EFAULT` otherwise), so a bad pointer
is still a bad pointer.

**The counterfactual** is the measurement itself: with the accept in place,
`weston` exits `0` twice in a row, logs
`associating input device event0..event3 with output Virtual-1` and
`Output 'Virtual-1' enabled with head(s) Virtual-1`, and the `libgallium`
`SIGSEGV` disappears with it - the crash was the teardown of the failed start, not
a renderer defect. The pin checks the option itself, one claim, so a regression
reddens the probe rather than a compositor.
