//! The Linux ABI's pure half: the argument shapes, flag values, struct
//! layouts and encodings the syscall handlers spell, gathered where the
//! host build can compile them.
//!
//! The handlers in [`fs`] and [`proc`] need a scheduler, a page table and a
//! console under them, so they exist only on the machine - which used to
//! leave the *contract* they implement untested: the syscall numbers, the
//! `st_mode` format bits, the `WEXITSTATUS` field position, the `EINVAL`
//! ordering of a `clone` flag word. Everything here is that contract, as
//! the man pages spell it, and nothing here touches machine state - the
//! same rule `lib.rs` draws for the host-tested half of the kernel. The
//! handlers call these items rather than restating them, so a test that
//! passes here is about the code that runs, not about a copy of it.
//!
//! One writing rule for everything here that touches a caller's buffer: the
//! pointer arrives from ring 3 and no bit of the ABI promises its alignment,
//! so every word-sized access is the unaligned form. `write_volatile`'s
//! precondition is alignment, not permission - and in a debug build the
//! precondition is *checked*, which is how a stack buffer in a unit test
//! caught the first draft spelling these as plain volatile writes. The
//! machine's x86_64 does unaligned word accesses natively; the unaligned
//! form costs nothing there and is honest everywhere.

use alloc::string::String;

use crate::syscall::{buffer_ok, err};
use crate::vfs::{Metadata, NodeKind};

// ---------------------------------------------------------------------------
// dirfd-led path shapes: openat(2) and its *at relatives
// ---------------------------------------------------------------------------

/// `openat`'s magic dirfd: the path is relative to the caller's cwd.
pub(super) const AT_FDCWD: i32 = -100;
/// `AT_SYMLINK_NOFOLLOW`: name the link itself, not what it points at.
pub(super) const AT_SYMLINK_NOFOLLOW: usize = 0x100;
/// `AT_EACCESS`: ask the `access` question about the **effective** ids rather
/// than the real ones - "may I" rather than "could the user who invoked me".
/// It is the whole reason a setuid program can ask about somebody else
/// without dropping its own privileges first.
pub(super) const AT_EACCESS: usize = 0x200;
/// `AT_SYMLINK_FOLLOW`: `linkat`'s opposite number - the source is the file
/// the name leads to, not the name. It is the flag that gives a file with no
/// name of its own one: `apk` writes its repository index through
/// `O_TMPFILE` and links the result in by way of `/proc/self/fd/N`, and
/// without the flag that path is a link to a name on procfs rather than to
/// the file, which is EXDEV and a re-fetch.
pub(super) const AT_SYMLINK_FOLLOW: usize = 0x400;
/// `fstatat` by descriptor: an empty path names the dirfd itself.
pub(super) const AT_EMPTY_PATH: usize = 0x1000;
/// `unlinkat`'s spelling of `rmdir`: the flag says which of the two
/// operations the caller means, it is not an optimisation.
pub(super) const AT_REMOVEDIR: usize = 0x200;
/// `statx`'s `AT_NO_AUTOMOUNT`: don't trigger an automount on the final
/// component. This kernel has no automounting, so it is a legal no-op.
pub(crate) const AT_NO_AUTOMOUNT: usize = 0x800;
/// The `statx` synchronisation-type bits (`AT_STATX_FORCE_SYNC` 0x2000 and
/// `AT_STATX_DONT_SYNC` 0x4000; `AS_STAT` is the zero, the default). A single
/// non-networked filesystem cannot honour or violate a cache sync, so these
/// bits are accepted as no-ops - but they are still *legal* and must not be
/// rejected.
pub(crate) const AT_STATX_SYNC_TYPE: usize = 0x6000;

/// Whether a `statx` flag word is inside Linux's vocabulary. `AT_SYMLINK_NOFOLLOW`
/// and `AT_EMPTY_PATH` are honoured by the handler; `AT_NO_AUTOMOUNT` and the
/// sync-type bits are accepted as no-ops (one non-networked filesystem has
/// nothing to automount or sync). A bit outside the set is `EINVAL`. Measured on
/// a current host: the accepted set is exactly `{0x100, 0x800, 0x1000, 0x2000,
/// 0x4000}`; `0x10000` and `0x100000` answer `EINVAL`.
pub(crate) fn statx_flags_are_known(flags: usize) -> bool {
    flags & !(AT_SYMLINK_NOFOLLOW | AT_NO_AUTOMOUNT | AT_EMPTY_PATH | AT_STATX_SYNC_TYPE) == 0
}

// ---------------------------------------------------------------------------
// open(2) flag bits
// ---------------------------------------------------------------------------

/// O_CREAT: make the named file when it is not there already. With O_EXCL
/// it refuses instead of replacing; on its own it opens whatever is there.
pub(super) const O_CREAT: usize = 0o100;
/// `O_EXCL`: with `O_CREAT`, refuse a name that is already there rather than
/// opening it.
///
/// The value is `0o200`, and it is worth spelling out because it sat at
/// `0o400` here for a while - which is `O_NOCTTY`'s number. Nothing noticed
/// until `busybox syslogd` opened `/var/log/messages` with
/// `O_WRONLY|O_CREAT|O_NOCTTY|O_APPEND|O_NONBLOCK`: the kernel read the
/// `O_NOCTTY` bit as `O_EXCL`, the file existed, and the answer was `EEXIST`
/// - so the log file was never written and every message went to the console
///   instead.
pub(super) const O_EXCL: usize = 0o200;
/// `O_TRUNC`: an existing file is emptied as part of the open. Without it a
/// writer that reopens a name it wrote before keeps whatever tail was longer
/// than what it writes now - the new bytes followed by the old ones, with
/// nothing reporting it.
pub(super) const O_TRUNC: usize = 0o1000;
pub(super) const O_CLOEXEC: usize = 0o200_0000;
/// The access request is the low two bits, and it is a request the open is
/// judged against, not a hint it files away: a directory named by an open
/// asking to write is EISDIR before anything else happens. The values are
/// O_RDONLY (0), O_WRONLY (1) and O_RDWR (2) - which is why O_RDONLY is
/// invisible to a test for the other two, and why `F_GETFL` can answer it
/// only as the absence of them both.
pub(super) const O_ACCMODE: usize = 0o3;
/// The three values that field takes, named so a `match` can tell them
/// apart. `O_RDONLY` is zero, so it can only ever be the absence of the
/// other two - which is why the handlers below spell it as the fallback arm
/// rather than testing for it.
pub(super) const O_WRONLY: usize = 1;
pub(super) const O_RDWR: usize = 2;
/// **Three of the open flags have different *numbers* on the two machines**,
/// and the numbers here are the machine's, not a shared table.
///
/// `arch/arm64/include/uapi/asm/fcntl.h` does not take the generic numbers for
/// four flags - it defines `O_DIRECTORY`, `O_NOFOLLOW`, `O_DIRECT` and
/// `O_LARGEFILE` *before* including `asm-generic/fcntl.h` (whose definitions are
/// `#ifndef`-guarded), so arm64's values differ from x86_64's:
///
/// | flag | x86_64 | arm64 |
/// |---|---|---|
/// | `O_DIRECTORY` | `0x10000` | `0x4000` |
/// | `O_NOFOLLOW`  | `0x20000` | `0x8000` |
/// | `O_DIRECT`    | `0x4000`  | `0x10000` |
/// | `O_LARGEFILE` | `0`       | `0x20000` |
///
/// This kernel carried one table, x86_64's, so on aarch64 it read a *different
/// flag from the one the caller set* - and the overlap is not hypothetical: the
/// arm64 `O_LARGEFILE` (`0x20000`) is the x86_64 `O_NOFOLLOW`, so an open that
/// merely said "large file" was answered `ELOOP` on any symbolic link. That is
/// what the machine's first real userland hit, and it could not have been found
/// by reasoning: musl's `open()` adds `O_LARGEFILE` to *every* open, so the
/// symptom was `openrc` refusing to start its syslog service with
/// `Error loading shared library libcap.so.2: Symbolic link loop` - the loader
/// opening a *versioned symlink* (`libcap.so.2 -> libcap.so.2.78`), which is a
/// `stat`-visible regular file's link and nothing anyone would call a loop. The
/// values are pinned on both machines by `user/tests/src/bin/fs/t-open-flags.rs`,
/// which drives `libc`'s own constants through this kernel: before this split it
/// failed on aarch64 and passed on x86_64.
///
/// `O_LARGEFILE` itself is deliberately not defined: the kernel ignores it
/// (a 64-bit `off_t` is the only one there is), which is what Linux does too -
/// what matters is that ignoring it does not mean *mistaking* it for
/// `O_NOFOLLOW`.
#[cfg(target_arch = "aarch64")]
pub(super) const O_DIRECTORY: usize = 0o40000;
/// See [`O_DIRECTORY`] above: arm64's `asm/fcntl.h` gives this flag a different
/// bit from the generic table.
#[cfg(target_arch = "aarch64")]
pub(super) const O_NOFOLLOW: usize = 0o100000;
/// O_DIRECTORY is a demand about the name, not a hint: the name must
/// already be a directory, and a file under it is ENOTDIR rather than a
/// descriptor the caller will read what it believes are entries out of.
#[cfg(not(target_arch = "aarch64"))]
pub(super) const O_DIRECTORY: usize = 0o20_0000;
/// The `__O_TMPFILE` half of the pair userspace spells O_TMPFILE. With
/// O_DIRECTORY over it, the pair asks for an inode no name holds - written
/// whole, then `linkat`ed into the tree when it is finished. The bit is
/// spelled out on its own because the open handler must tell the pair from
/// O_DIRECTORY alone, which is a legal flag meaning something else, and
/// because Linux reads the pairing - the bit without the flag - as EINVAL
/// before it reads anything else.
///
/// The `__O_TMPFILE` *bit* is the same on both machines (`0o20000000`); only its
/// companion, `O_DIRECTORY`, moves, which is why the composite userspace spells
/// `O_TMPFILE` is `0x410000` on x86_64 and `0x404000` on arm64.
pub(super) const O_TMPFILE: usize = 0o2000_0000;
/// `O_NOFOLLOW`: if the final path component is a symbolic link, the open
/// fails with `ELOOP` rather than following it. Intermediate components are
/// still followed, so this is a guarantee about the *last* name only - the one
/// a caller uses to refuse opening something a symlink points at (the classic
/// `/tmp` world-writable-dir defence). Measured on the host:
/// `open(symlink, O_NOFOLLOW)` is `ELOOP`, `open(regular, O_NOFOLLOW)`
/// succeeds. This kernel consumes the bit at the open and stores nothing, so it
/// never shows back in *this* kernel's `F_GETFL` value - but that is not the
/// bit's nature, and the difference was measured: on the host, `open(regular,
/// O_NOFOLLOW)` followed by `fcntl(F_GETFL)` reports the bit back (`0x28000`,
/// beside `O_LARGEFILE`). What Linux's word carries and this one does not is
/// named in `docs/uapi/` §5.2.
#[cfg(not(target_arch = "aarch64"))]
pub(super) const O_NOFOLLOW: usize = 0o40_0000;

// ---------------------------------------------------------------------------
// fcntl(2) commands and descriptor flags
// ---------------------------------------------------------------------------

pub(super) const F_DUPFD: usize = 0;
pub(super) const F_GETFD: usize = 1;
pub(super) const F_SETFD: usize = 2;
pub(super) const F_GETFL: usize = 3;
pub(super) const F_SETFL: usize = 4;
pub(super) const F_GETLK: usize = 5;
pub(super) const F_SETLK: usize = 6;
pub(super) const F_SETLKW: usize = 7;
/// The open-file-description twin of `F_GETLK`/`F_SETLK`/`F_SETLKW`: the same
/// byte-range record lock over the same conflict domain (an OFD lock refuses a
/// POSIX one and the reverse, measured), but owned by the **open file
/// description** rather than the process, so two independent `open()`s of one
/// file in one process contend while a `dup` shares.
///
/// The numbering is `36..=38`, straight after the commands above, and
/// `F_OFD_GETLK` reports `l_pid = -1` for the conflicting lock - there is no
/// process to name, which is why Linux's `locks_translate_pid` returns `-1`
/// before it translates. All measured on the host (`docs/notes/probes/probe_ofd.c`).
pub(super) const F_OFD_GETLK: usize = 36;
pub(super) const F_OFD_SETLK: usize = 37;
pub(super) const F_OFD_SETLKW: usize = 38;
/// `F_DUPFD` that flags the *new* descriptor `FD_CLOEXEC` in one call - what a
/// modern libc asks for instead of the `F_DUPFD` + `F_SETFD` pair (`musl`
/// reaches for it on every pipe-protected spawn). It does not sit with the
/// commands above: the kernel numbers the Linux-specific ones from
/// `F_LINUX_SPECIFIC_BASE` (1024), and this is the seventh of those.
///
/// ⚠️ Its value is load-bearing in a way the others' are not. `fs::fcntl`
/// matches on this *name*, and a name that is not in scope in a `match`
/// pattern is not a missing constant - it is a fresh **binding**, which
/// matches every value. That is a catch-all in disguise: every `fcntl` command
/// silently answered by the `dup` arm, and the only complaint is an
/// `unreachable_patterns` warning on the arms *below* it, which a build that
/// greps for `error` never shows. Hence the test that pins the value.
pub(super) const F_DUPFD_CLOEXEC: usize = 1030;
/// `F_SETOWN`/`F_GETOWN`: the `SIGIO` recipient a description carries, and the
/// pair Linux numbers `8`/`9` - inside the *portable* block rather than the
/// Linux-specific one, which is why they are not with the `1030`s above.
///
/// `F_SETOWN` takes a signed word: a **positive** number is a pid and a
/// **negative** one is a process group (`-pgrp`), and `F_GETOWN` reports the
/// stored target. Measured on Linux 7.3.4
/// (the gaps2.c probe): a fresh descriptor reads `0`, setting
/// it to `getpid()` reads back that pid, and setting it to `-getpgrp()` or to
/// `0`/`-1` reads back **0** - the group case is reported as 0 rather than as
/// its absolute value, so a reader cannot recover the sign from `F_GETOWN`.
/// A pid that names no process is `ESRCH` (measured: `99999` and `-99999` both
/// answer `ESRCH`, so the existence check runs for both shapes).
pub(super) const F_GETOWN: usize = 9;
/// See [`F_GETOWN`].
pub(super) const F_SETOWN: usize = 8;
/// `F_GETPIPE_SZ`/`F_SETPIPE_SZ`: the pipe buffer's capacity in bytes, which
/// Linux reports rounded up to a page and makes settable within
/// `/proc/sys/fs/pipe-max-size`. Numbers 1032/1031 in the Linux-specific block
/// (`F_LINUX_SPECIFIC_BASE + 8` and `+ 7`). Measured on Linux 7.3.4
/// (the gaps2.c probe): the default is 65536, a request below a
/// page reads back 4096, `4097` reads back `8192`, and a request past
/// `pipe-max-size` is `EPERM` - while a regular file, an `O_PATH` descriptor
/// and any non-pipe answer `EBADF`.
pub(super) const F_GETPIPE_SZ: usize = 1032;
/// See [`F_GETPIPE_SZ`].
pub(super) const F_SETPIPE_SZ: usize = 1031;
/// The one descriptor flag: the descriptor must not survive the next execve.
pub(super) const FD_CLOEXEC: u32 = 1;

// ---------------------------------------------------------------------------
// poll(2) / select(2)
// ---------------------------------------------------------------------------

/// One `struct pollfd` on x86_64: `fd`, `events`, then `revents`.
pub(super) const POLLFD_SIZE: usize = 8;
/// Where `revents` sits inside a `struct pollfd`.
pub(super) const POLLFD_REVENTS: usize = 6;
/// Where `events` sits inside a `struct pollfd`.
pub(super) const POLLFD_EVENTS: usize = 4;
/// What a caller may ask `poll` to watch for, and what it is told happened.
pub(super) const POLLIN: i16 = 0x001;
pub(super) const POLLOUT: i16 = 0x004;
/// `POLLERR` and `POLLHUP`: the node's peer is gone. They are not askable -
/// `poll` sets them on a descriptor whatever `events` said, which is why they
/// are reported beside the mask rather than filtered through it.
pub(super) const POLLERR: i16 = 0x008;
pub(super) const POLLHUP: i16 = 0x010;
/// `POLLNVAL`: the descriptor is not open. Counting it is what stops a
/// caller waiting on a closed fd from sleeping forever.
pub(super) const POLLNVAL: i16 = 0x020;

/// The ABI's ceiling on a descriptor number in an `fd_set`. Linux answers
/// `EINVAL` for anything past it, and so does this.
#[allow(dead_code)]
pub(super) const FD_SETSIZE: usize = 1024;

// ---------------------------------------------------------------------------
// mmap(2) / mprotect(2) / mremap(2) flag bits
// ---------------------------------------------------------------------------

pub(super) const MAP_SHARED: usize = 0x01;
pub(super) const MAP_FIXED: usize = 0x10;
pub(super) const MAP_ANONYMOUS: usize = 0x20;
/// `MAP_FIXED_NOREPLACE` (since Linux 4.17): the address is mandatory like
/// `MAP_FIXED`, but an occupied range is refused with `EEXIST` instead of being
/// replaced. The caller is asking "this address or fail", which the plain
/// no-`MAP_FIXED` hint cannot say.
pub(super) const MAP_FIXED_NOREPLACE: usize = 0x10_0000;
/// `MAP_HUGETLB`: back the mapping with huge pages. This kernel has no huge-page
/// pool, so the honest answer is the one Linux gives when the reserve is not
/// available - `ENOMEM` - never a silent 4 KiB mapping that pretends otherwise.
pub(super) const MAP_HUGETLB: usize = 0x4_0000;
/// `MAP_LOCKED` (`0x2000`) - "pin what you are about to map", the `mmap(2)`
/// spelling of `mlock`. Measured on Linux 7.2.14 (the mapl2.c probe):
/// the mapping succeeds and `VmLck` grows by its size, and a request that would
/// exceed `RLIMIT_MEMLOCK` fails with `EAGAIN` - not `ENOMEM`, which is what
/// `mlock` itself answers for the same overrun.
pub(super) const MAP_LOCKED: usize = 0x2000;
/// `mprotect`'s protection bits. Readable (0x1) is what a present page is,
/// which is why only the other two are named here.
pub(super) const PROT_WRITE: usize = 0x2;
pub(super) const PROT_EXEC: usize = 0x4;
/// `mremap`'s flag bits: the move may go somewhere else, and the caller named
/// where.
pub(super) const MREMAP_MAYMOVE: usize = 0x1;
pub(super) const MREMAP_FIXED: usize = 0x2;

/// `madvise(2)`'s advice numbers. Only the one this kernel acts on is named;
/// the rest are the recognised no-ops the handler accepts without effect, and
/// spelling a number here for one of those would suggest it did something.
///
/// `MADV_DONTNEED` is the one whose contract is about the pages rather than
/// about a hint: after it, later accesses "will see a zero-filled page" for a
/// private anonymous range, and the pages of a shared one are taken from the
/// object behind it. Both are now answerable, because a mapping is an address
/// space and the next touch refills it.
pub(super) const MADV_DONTNEED: usize = 4;
/// `MADV_FREE` (`8`) — "the pages may be reclaimed, the contents stay". This
/// kernel answers it as a hint (§5.2) except for one refusal `mseal(2)` added:
/// on a sealed, read-only anonymous page Linux answers `EPERM`, measured
/// (the probe4.c probe, `probe6.c`).
pub(super) const MADV_FREE: usize = 8;

/// Whether `advice` is one of the values `madvise(2)`'s vocabulary knows, and
/// so one the handler may answer at all. Linux's `madvise` rejects an advice
/// it does not recognise with `EINVAL`; a kernel that answers `0` for a number
/// no one gave it is the §4.2 success-for-a-thing-not-done, and the one shape a
/// probing caller cannot tell from a real acceptance. The set below is the
/// measured one — probed on a current host (`madvise` on a mapped anonymous
/// page, advice `0..=110`), which returns `0` for exactly these and `EINVAL`
/// for the gaps `5`, `6`, `7` (the deleted `MADV_*` numbers), `9`
/// (`MADV_REMOVE`, which faults on an anonymous range) and everything above
/// the recognised block except `102`/`103`. Of these only `MADV_DONTNEED`
/// (`4`) carries a promise this kernel keeps with work; the rest are best-effort
/// hints whose acceptance is truthful, and the handler gives `4` its page-drop.
pub(crate) fn madvise_advice_is_known(advice: usize) -> bool {
    matches!(advice, 0..=4 | 8 | 10..=24 | 102 | 103)
}

/// Linux's `MAX_RW_COUNT` — the longest single `read`/`write`, and the ceiling
/// an imported iovec is clamped to. It is `INT_MAX & PAGE_MASK`, so a word the
/// caller wrote as a length can never name more than it, and `process_madvise`
/// counts what it served after that clamp rather than after the caller's
/// number (measured: an iovec of `0x8000_0000` over one lazy 3 GiB VMA answers
/// `0x7fff_f000` bytes, the probe7.c probe, Linux 7.2.11).
pub(super) const MAX_RW_COUNT: usize = 0x7fff_f000;

/// `process_madvise(2)`'s advice vocabulary for **another** process's address
/// space. It is far smaller than `madvise(2)`'s, and the difference is
/// deliberate on Linux's side: only an advice that cannot lose data is allowed
/// at a process the caller is not, and the rest are `EINVAL`.
///
/// The set below is the measured one (Linux 7.2.11, `docs/notes/probes/probe_process_madvise.c`
/// and `probe3.c`): a same-uid child is `EPERM` for exactly these four and
/// `EINVAL` for every other advice including `MADV_DONTNEED` — the privilege
/// gate runs *after* this one, which is why `DONTNEED` refuses `EINVAL` rather
/// than `EPERM` on an unprivileged caller. `MADV_COLLAPSE` (`25`) is in the
/// vocabulary and still cannot be served here, because collapsing a range into
/// a huge page is a promise this kernel has no enormous-page pool to keep:
/// the handler answers `EOPNOTSUPP` for it rather than a silent success.
pub(crate) fn process_madvise_advice_is_served(advice: usize) -> bool {
    matches!(
        advice,
        MADV_WILLNEED | MADV_COLD | MADV_PAGEOUT | MADV_COLLAPSE
    )
}

/// The page-fault-adjacent advices `process_madvise(2)` admits across a process
/// boundary: the ones whose failure mode is "nothing happened".
pub(super) const MADV_WILLNEED: usize = 3;
pub(super) const MADV_COLD: usize = 20;
pub(super) const MADV_PAGEOUT: usize = 21;
pub(super) const MADV_COLLAPSE: usize = 25;

/// What importing one `process_madvise(2)` iovec does before any range is acted
/// on: the length clamp and the address-space check, in the order Linux's
/// `rw_copy_check_uvector` applies them.
///
/// The order is the measured one, and it is what makes the refusal classes
/// distinguishable (the probe6.c probe, Linux 7.2.11):
///
/// * the length is read as a **signed** `ssize_t`, so a word above `SSIZE_MAX`
///   is a negative length — `EINVAL` — even though the same bits written as
///   `size_t` are merely absurd. `SIZE_MAX` and `SSIZE_MAX+1` both answer
///   `EINVAL`; `SSIZE_MAX` itself is accepted and then clamped;
/// * the clamp comes next, which is why `0xffff_ffff` and `0x8000_0000` are
///   *served* (as `MAX_RW_COUNT` bytes) rather than refused: the caller asked
///   for at most 4 GiB and Linux gives it the largest length a single transfer
///   can name;
/// * the address check is last, after the clamp, so `access_ok` asks about the
///   length that will actually be walked. `TASK_SIZE_MAX` is inclusive at its
///   top byte — the page just below the machine's user-space end is `EFAULT`
///   (`0x7fff_ffff_f000` on x86_64, one page under `USER_LIMIT`), and the whole
///   user address space above it is too.
///
/// The whole array is validated through here before the pidfd is even looked at
/// (measured: a bad iovec beside pidfd `-1` answers `EFAULT`, and "one good
/// iovec then one past the address space" answers `EFAULT` rather than a
/// partial success), which is why the handler makes this pass first and repeats
/// it as it serves each range.
pub(crate) fn process_madvise_import(
    base: usize,
    len: usize,
    task_size_max: usize,
) -> Result<usize, isize> {
    if (len as isize) < 0 {
        return Err(err::EINVAL);
    }
    let len = len.min(MAX_RW_COUNT);
    // `task_size_max - len` cannot underflow: the comparison before it is the
    // guard, and it is spelled this way because `TASK_SIZE_MAX` is Linux's
    // inclusive top *byte*, not an exclusive end.
    if len > task_size_max || base > task_size_max - len {
        return Err(err::EFAULT);
    }
    Ok(len)
}

// ---------------------------------------------------------------------------
// eventfd(2) flag bits
// ---------------------------------------------------------------------------

pub(super) const EFD_SEMAPHORE: usize = 1;
pub(super) const EFD_NONBLOCK: usize = 0x800;

// ---------------------------------------------------------------------------
// Path normalization - the shape chdir(2) remembers and getcwd(2) owes
// ---------------------------------------------------------------------------

/// The normalized absolute path `path` names, relative components resolved
/// against `base`. `.` drops out, `..` pops one component, repeated slashes
/// collapse — the shape `getcwd` owes and `chdir` remembers.
pub(super) fn normalize_path(path: &str, base: &str) -> String {
    let joined = if path.starts_with('/') {
        String::from(path)
    } else if base.ends_with('/') {
        alloc::format!("{base}{path}")
    } else {
        alloc::format!("{base}/{path}")
    };
    let mut parts: alloc::vec::Vec<&str> = alloc::vec::Vec::new();
    for component in joined.split('/') {
        match component {
            "" | "." => {}
            ".." => {
                parts.pop();
            }
            other => parts.push(other),
        }
    }
    if parts.is_empty() {
        return String::from("/");
    }
    let mut out = String::new();
    for part in parts {
        out.push('/');
        out.push_str(part);
    }
    out
}

// ---------------------------------------------------------------------------
// st_mode: the format bits are a type tag, the low bits are permissions
// ---------------------------------------------------------------------------

/// The mode bits `struct stat` and `struct statx` carry for a node.
pub(crate) fn mode_of(meta: &Metadata, stored: Option<u32>) -> u32 {
    // The format bits follow the kind - `st_mode`'s top nibble is a type
    // tag, not a permission. The permission bits are the filesystem's own
    // when it stores them (ext2 does, and OpenRC's `test -x` gate lives on
    // them); a filesystem without them gets the kind's default, which keeps
    // directories traversable and devices usable.
    //
    // `None` is "this filesystem has nothing to say", which is a different
    // answer from a stored `0` and has to be: a file whose mode *is* `0000` -
    // `chmod 000`, or a `mknod` asked for mode 0 - reports no permission bits
    // at all on Linux, and this used to report the kind's default for it,
    // because the stored word was passed as a bare `u32` and `0` was read as
    // "unset". The caller is what tells the two apart, with
    // [`Inode::keeps_modes`](crate::vfs::Inode::keeps_modes) - the same
    // question the permission checks ask - so the door passes `None` only for a
    // filesystem that keeps no modes at all. Measured on a current host: a
    // `mknodat(S_IFREG, 0)` node answers `st_mode` `0o100000`, and a file whose
    // filesystem keeps no modes answers its kind's default (a tmpfs file born
    // by `mknod` with mode 0 is `S_IFREG` with no permission bits).
    let format = match meta.kind {
        NodeKind::File => 0o100_000,
        NodeKind::Dir => 0o040_000,
        NodeKind::CharDev => 0o020_000,
        NodeKind::BlockDev => 0o060_000,
        NodeKind::Symlink => 0o120_000,
        NodeKind::Socket => 0o140_000,
        NodeKind::Fifo => 0o010_000,
        // An anonymous inode has no file type: measured, a pidfd answers
        // `st_mode` `0700`, not `S_IFCHR|0700` (`docs/notes/probes/probe_pidfd6.c`).
        NodeKind::Anon { .. } => 0,
    };
    match stored {
        Some(stored) => format | (stored & 0o7777),
        None => match meta.kind {
            NodeKind::File => 0o100_644,     // regular file rw-r--r--
            NodeKind::Dir => 0o040_755,      // directory rwxr-xr-x
            NodeKind::CharDev => 0o020_666,  // character device rw-rw-rw-
            NodeKind::BlockDev => 0o060_660, // block device brw-rw----
            NodeKind::Symlink => 0o120_777,  // symbolic link rwxrwxrwx
            NodeKind::Socket => 0o140_755,   // socket srwxr-xr-x until chmod
            NodeKind::Fifo => 0o010_644,     // FIFO prw-r--r--
            // The anonymous family's own mode: Linux's is `0600` for the
            // descriptor families and `0700` for a pidfd, measured
            // (`docs/notes/probes/probe_anon_fd_stat.c`), so the inode carries it.
            NodeKind::Anon { mode } => mode,
        },
    }
}

// ---------------------------------------------------------------------------
// semctl(2): the `semid64_ds` of the calling machine's ABI
// ---------------------------------------------------------------------------

/// `struct semid64_ds`'s size and the offsets of the three fields past its perm
/// record - and the two machines **disagree**, which is why these are per-port
/// constants and not one table.
///
/// x86_64's `asm/sembuf.h` pads each clock with an unused word; aarch64 uses the
/// asm-generic record, which does not. Both put `sem_otime` at 48 and the
/// `ipc64_perm` at 0..48, and then they part:
///
/// ```text
///                 x86_64        aarch64
/// sem_otime       48            48
/// sem_ctime       64            56
/// sem_nsems       80            64
/// sizeof          104           88
/// ```
///
/// Measured off this host's headers *and* off the kernel's own writes (a
/// `semctl(IPC_STAT)` into a 128-byte buffer, dumped word by word:
/// `docs/notes/probes/probe_sem_stat.c`). Getting it wrong is not a tidy-up: writing
/// the x86_64 104 on aarch64 puts sixteen bytes past the caller's record, and
/// reading aarch64's 88 on x86_64 reads a clock as `sem_nsems` - this kernel's
/// first `semctl` draft did exactly that, and its own probe printed
/// `nsems=1792746339`. The `struct stat` precedent is [`STAT_BYTES`], the same
/// mistake at a different door.
#[cfg(target_arch = "aarch64")]
pub(crate) const SEMID_DS_BYTES: usize = 88;
#[cfg(not(target_arch = "aarch64"))]
pub(crate) const SEMID_DS_BYTES: usize = 104;
#[cfg(target_arch = "aarch64")]
pub(crate) const SEMID_DS_CTIME: usize = 56;
#[cfg(not(target_arch = "aarch64"))]
pub(crate) const SEMID_DS_CTIME: usize = 64;
#[cfg(target_arch = "aarch64")]
pub(crate) const SEMID_DS_NSEMS: usize = 64;
#[cfg(not(target_arch = "aarch64"))]
pub(crate) const SEMID_DS_NSEMS: usize = 80;

/// `sem_otime`'s offset, which the two machines share.
pub(crate) const SEMID_DS_OTIME: usize = 48;

/// `struct ipc64_perm`'s fields inside `semid64_ds`, shared by both machines -
/// the perm record itself is the same 48 bytes the segment table writes.
pub(crate) const IPC_PERM_UID: usize = 4;
pub(crate) const IPC_PERM_GID: usize = 8;
pub(crate) const IPC_PERM_CUID: usize = 12;
pub(crate) const IPC_PERM_CGID: usize = 16;
pub(crate) const IPC_PERM_MODE: usize = 20;
pub(crate) const IPC_PERM_SEQ: usize = 24;

/// `struct sembuf`: `unsigned short sem_num; short sem_op; short sem_flg` - six
/// bytes, and the one record in this family the two machines spell identically.
pub(crate) const SEMBUF_BYTES: usize = 6;

/// `struct seminfo`: ten `int`s, the record `IPC_INFO`/`SEM_INFO` fill.
pub(crate) const SEMINFO_BYTES: usize = 40;

// stat(2): the `struct stat` of the calling machine's ABI
// ---------------------------------------------------------------------------

/// The ABI's own `struct stat` size, in bytes: 144 on x86_64, 128 on aarch64.
///
/// This is a length about the *caller*, not about this writer, and getting it
/// wrong is not a tidiness problem: the bytes past the struct's end are somebody
/// else's memory. Measured, and the reason this constant exists - writing the
/// x86_64 144 on aarch64 put sixteen bytes past every `stat` the kernel was
/// handed, and a non-empty `std::fs::remove_dir_all` died of it with `pc 0` and
/// `lr 0` (`ESR 0x82000006`, a translation fault at address 0: a return through
/// a zeroed link register).
///
/// What those bytes land on is the caller's to decide. A program that makes the
/// syscall itself keeps the buffer in its own frame; a libc's
/// `stat`/`lstat`/`fstat` do not hand the kernel the caller's buffer at all -
/// musl's wrapper makes the syscall into a `struct stat` of its own and copies
/// the fields out, which is how it stays correct where the two layouts differ -
/// so the overflow is the libc's frame to survive, and most calls do. The one
/// that did not was `fdopendir`'s.
///
/// aarch64's struct is the smaller one because its three clocks are 16-byte
/// `timespec`s ending at 120 where x86_64's are three 8-byte pairs ending at 96.
/// The field writes below are the two ABIs' own orders.
#[cfg(target_arch = "aarch64")]
const STAT_BYTES: usize = 128;
#[cfg(not(target_arch = "aarch64"))]
const STAT_BYTES: usize = 144;

/// The three clocks `struct stat` and `struct statx` report. A filesystem that
/// keeps them separately (ext2) hands back three distinct values; one that
/// keeps none reports the epoch, and one that keeps a single clock reports it
/// for all three.
#[derive(Clone, Copy, Debug, Default)]
pub(crate) struct StatTimes {
    pub atime: u64,
    pub mtime: u64,
    pub ctime: u64,
}

/// The hard-link count `stat` reports for a node whose filesystem does not
/// track one (`nlink()` answered `None`): a directory has the two names POSIX
/// gives it - `.` and the entry in its parent - and everything else has the one
/// it was created under.
///
/// A filesystem that *does* track the count answers `Some`, and that answer is
/// reported as it stands - `Some(0)` included. The zero is the deleted-inode
/// state a directory entry can still name, and folding it into the "untracked"
/// convention is what made such a file read as a healthy one-link file
/// (`docs/notes/` §3.33).
pub(crate) fn nlink_of(meta: &Metadata, tracked: Option<u64>) -> u64 {
    if let Some(tracked) = tracked {
        tracked
    } else if meta.kind == NodeKind::Dir {
        2
    } else {
        1
    }
}

// ---------------------------------------------------------------------------
// device numbers: the word `st_rdev` carries, and `mknod(2)`'s `dev` argument
// ---------------------------------------------------------------------------

/// Pack a device number the way Linux's `st_rdev` packs it: the minor's low
/// eight bits at 0..8, twelve bits of major at 8..20, and the minor's high
/// twelve bits at 12..32 - Linux's `new_encode_dev`, and the inverse of
/// [`new_decode_dev`].
///
/// Measured on a current host through `syscall(2)`
/// (`docs/notes/probes/probe_mknod_rdev.c`, Linux 7.2.11, on a tmpfs and on ext4
/// alike): `mknod(path, S_IFCHR|0666, makedev(136, 300))` reports
/// `st_rdev` `0x0010882c` and reads back as `136:300`; `4095:1048575` - the
/// whole field - reports `0xffffffff`; and a *block* node's `254:70000`
/// reports `0x1110fe70`. `statx` carries the same pair unencoded in
/// `stx_rdev_major`/`stx_rdev_minor`, which is why those two need no rule.
///
/// The packing this replaced kept the minor's low byte alone, so every device
/// whose minor carries a high part answered with a number belonging to a
/// *different* device - a pts above 255, and anything else with a wide minor.
pub(crate) fn new_encode_dev(dev: Option<(u32, u32)>) -> u64 {
    match dev {
        Some((major, minor)) => {
            ((minor & 0xff) | ((major & 0xfff) << 8) | ((minor & !0xff) << 12)) as u64
        }
        None => 0,
    }
}

/// Unpack `mknod(2)`'s `dev` argument into the pair it names - Linux's
/// `new_decode_dev`, asked of the argument's **low 32 bits**, which are the
/// whole of the uapi's `unsigned dev`.
///
/// Measured beside the encoding above: a `dev` whose upper word is set
/// (`0x0000010300000103`) leaves a node reporting `1:3`, so the high half is
/// not part of the number - it is the register's, not the argument's.
pub(crate) fn new_decode_dev(dev: usize) -> (u32, u32) {
    let word = dev as u32;
    let major = (word & 0x000f_ff00) >> 8;
    let minor = (word & 0xff) | ((word >> 12) & 0x000f_ff00);
    (major, minor)
}

// The arguments are the ABI's own: each one is a field of the struct this
// call copies in or out, and a bundling type would be a private dialect where
// the uapi has a flat list (AGENTS.md §3, "No private dialects").
#[allow(clippy::too_many_arguments)]
/// Write the calling ABI's `struct stat` for `meta` - [`STAT_BYTES`] bytes of
/// it, and not one byte more.
///
/// The field offsets are the ABI, so they are spelled as the byte offsets of
/// the struct rather than as indices into a `u64` view - an off-by-one word
/// here is invisible to every caller that only reads `st_mode`, and silently
/// answers "empty file" to the ones that ask for `st_size`. The *length* is the
/// ABI's too, and for the same reason: the zero-fill below covers the fields no
/// branch writes (aarch64's `__unused4`/`__unused5`) and stops at the struct's
/// end, because whatever the caller parked past it is the caller's.
pub(crate) fn write_stat(
    buf: usize,
    meta: &Metadata,
    dev: u64,
    rdev: Option<(u32, u32)>,
    stored: Option<u32>,
    nlink: Option<u64>,
    owner: (u32, u32),
    times: StatTimes,
) -> isize {
    if !buffer_ok(buf, STAT_BYTES, true, true) {
        return err::EFAULT;
    }
    let nlink = nlink_of(meta, nlink);
    let size = meta.size;
    let blocks: u64 = size.div_ceil(512);
    // `st_rdev`: Linux's `new_encode_dev`, whose rule and measurement
    // [`new_encode_dev`] carries. Anything else puts a minor's high part where
    // a caller reads another device's number.
    let packed_rdev = new_encode_dev(rdev);

    unsafe {
        core::ptr::write_bytes(buf as *mut u8, 0, STAT_BYTES);
        let at = |offset: usize| (buf + offset) as *mut u8;
        // st_dev names the *filesystem*, not the file: two files on one
        // filesystem share it, and a file on another has its own. That is
        // exactly the comparison `switch_root` makes before it deletes the
        // old root, and the one `df` makes to group what it reports.
        (at(0) as *mut u64).write_unaligned(dev);
        (at(8) as *mut u64).write_unaligned(meta.ino); // st_ino
        // The x86_64 `struct stat` and Linux's aarch64 (asm-generic) one place
        // their fields at different offsets and widths - x86_64's `st_nlink` is
        // an 8-byte word before a 4-byte `st_mode`, while aarch64's `st_mode`
        // sits at 16 as a 4-byte field with a 4-byte `st_nlink` at 20, and the
        // rest shift accordingly. Writing the x86 layout on aarch64 hands every
        // `stat`-reading program another field's value where it looks for the
        // file's mode/type (a regular file came back reporting `st_mode == 1`,
        // the `st_nlink`), so the type and permission bits are read wrong. The
        // two blocks below are the two ABIs' field orders.
        #[cfg(not(target_arch = "aarch64"))]
        {
            (at(16) as *mut u64).write_unaligned(nlink); // st_nlink
            (at(24) as *mut u32).write_unaligned(mode_of(meta, stored)); // st_mode
            (at(28) as *mut u32).write_unaligned(owner.0); // st_uid
            (at(32) as *mut u32).write_unaligned(owner.1); // st_gid
            (at(40) as *mut u64).write_unaligned(packed_rdev); // st_rdev
            (at(48) as *mut u64).write_unaligned(size); // st_size
            (at(56) as *mut u64).write_unaligned(512); // st_blksize
            (at(64) as *mut u64).write_unaligned(blocks); // st_blocks
        }
        #[cfg(target_arch = "aarch64")]
        {
            (at(16) as *mut u32).write_unaligned(mode_of(meta, stored)); // st_mode
            (at(20) as *mut u32).write_unaligned(nlink as u32); // st_nlink (4-byte)
            (at(24) as *mut u32).write_unaligned(owner.0); // st_uid
            (at(28) as *mut u32).write_unaligned(owner.1); // st_gid
            (at(32) as *mut u64).write_unaligned(packed_rdev); // st_rdev
            (at(48) as *mut u64).write_unaligned(size); // st_size (offset shared with x86_64)
            (at(40) as *mut u64).write_unaligned(0u64); // the aarch64 pad before st_size
            (at(56) as *mut u32).write_unaligned(512u32); // st_blksize (4-byte)
            (at(64) as *mut u64).write_unaligned(blocks); // st_blocks
        }
        // The three clocks, at the three offsets *both* ABIs use: each is a
        // 16-byte `struct timespec` whose seconds are at 72, 88 and 104, with the
        // nanosecond halves at 80, 96 and 112 left zero (this kernel's
        // filesystems keep whole seconds). The widths around them are what the
        // two branches above disagree about - these three they do not, and
        // writing them as three adjacent seconds instead put the mtime where
        // x86_64's `st_atime_nsec` belongs and the ctime where its `st_mtime`
        // does, so a program reading either clock read the next one along.
        // `t-statx-agree` is what asks for them back.
        (at(72) as *mut i64).write_unaligned(times.atime as i64); // st_atime
        (at(88) as *mut i64).write_unaligned(times.mtime as i64); // st_mtime
        (at(104) as *mut i64).write_unaligned(times.ctime as i64); // st_ctime
    }
    0
}

// ---------------------------------------------------------------------------
// statfs(2): the 120-byte struct statfs of the x86_64 ABI
// ---------------------------------------------------------------------------

/// The superblock magic of a mounted filesystem name, as Linux defines the
/// field. A caller that switches roots reads exactly this field - answering
/// "ext2" for a ramfs is what made `switch_root` refuse to switch.
pub(crate) fn fstype_magic(name: &str) -> u64 {
    match name {
        "ramfs" => 0x858458F6,
        // tmpfs and the devfs built over it are the same kind of tree here.
        "tmpfs" | "devfs" | "devtmpfs" => 0x01021994,
        "proc" => 0x00009FA0,
        "sysfs" => 0x62656572,
        "ext2" | "ext3" | "ext4" => 0x0000EF53,
        _ => 0,
    }
}

/// Encode a `dev_t` the way Linux's `f_fsid` carries one.
///
/// This is Linux's `new_encode_dev` from `include/linux/kdev_t.h`, spelled
/// here rather than approximated: a `dev_t` is twelve bits of major inside the
/// low word plus minor scattered across it, and the kernel packs the pair into
/// 30 bits before widening it to 64. A filesystem with a UUID does not use it
/// at all - modern Linux hashes the UUID into `f_fsid` instead - but a
/// pseudo-filesystem does, which is the whole of what this kernel mounts, and
/// measured on a current host (`docs/notes/probes/probe_fsid.c`, Linux 7.2.11):
/// procfs's `f_fsid` is exactly `0x18`, its `st_dev`'s encoding, while ext4's,
/// tmpfs's and sysfs's are UUID hashes no predicate could predict. That is why
/// what gets pinned is the *structure* and not a value - see item 89/90.
pub(crate) fn encode_fsid(dev: u64) -> u64 {
    let major = ((dev >> 8) & 0xfff) | ((dev >> 32) & !0xfff);
    let minor = (dev & 0xff) | ((dev >> 12) & !0xff);
    (minor & 0xff) | ((major & 0xfff) << 8) | ((minor & !0xff) << 12) | ((major & !0xfff) << 32)
}

// The arguments are the ABI's own: each one is a field of the struct this
// call copies in or out, and a bundling type would be a private dialect where
// the uapi has a flat list (AGENTS.md §3, "No private dialects").
#[allow(clippy::too_many_arguments)]
/// Write the 120-byte Linux x86_64 `struct statfs`: `f_type`, one word per
/// counter, and the eight bytes of `f_fsid` at offset 56 - two `u32`s whose
/// low half comes first.
///
/// `fsid` is the filesystem's identity and not a number a caller asked for:
/// Linux answers it from the superblock, non-zero for every filesystem alive
/// and equal for every name one instance serves. Zeroing it - which is what
/// this field did until §5.1's item 90 - leaves two different mounts looking
/// like one to anything that compares them, which is the comparison
/// `statfs(2)`'s own man page offers `f_fsid` for. Measured on a current host
/// (`probe_fsid.c`): every row's `f_fsid` is non-zero, `/` and `/proc` differ,
/// and `statfs(path)` and `fstatfs(fd)` agree on it.
pub(crate) fn write_statfs(
    buf: usize,
    magic: u64,
    fsid: u64,
    bsize: u64,
    blocks: u64,
    bfree: u64,
    files: u64,
    ffree: u64,
) -> isize {
    if !buffer_ok(buf, 120, true, true) {
        return err::EFAULT;
    }
    unsafe {
        core::ptr::write_bytes(buf as *mut u8, 0, 120);
        let at = |offset: usize| (buf + offset) as *mut u8;
        (at(0) as *mut u64).write_unaligned(magic); // f_type
        (at(8) as *mut u64).write_unaligned(bsize); // f_bsize
        (at(16) as *mut u64).write_unaligned(blocks); // f_blocks
        (at(24) as *mut u64).write_unaligned(bfree); // f_bfree
        (at(32) as *mut u64).write_unaligned(bfree); // f_bavail
        (at(40) as *mut u64).write_unaligned(files); // f_files
        (at(48) as *mut u64).write_unaligned(ffree); // f_ffree
        (at(56) as *mut u32).write_unaligned(fsid as u32); // f_fsid.val[0]
        (at(60) as *mut u32).write_unaligned((fsid >> 32) as u32); // f_fsid.val[1]
        (at(64) as *mut u64).write_unaligned(255); // f_namelen
        // f_frsize (72), f_flags (80) and the four spares stay 0.
    }
    0
}

// ---------------------------------------------------------------------------
// statx(2): the 256-byte struct statx userland reads
// ---------------------------------------------------------------------------

/// `STATX_BASIC_STATS`: every bit a `stat(2)`-shaped answer fills.
pub(super) const STATX_BASIC_STATS: u32 = 0x7ff;
/// `sizeof(struct statx)`: 256 bytes, the same layout on every machine.
///
/// This is the *written* length, not a head. Linux zeroes the struct and copies
/// the whole of it out, so a field the mask does not claim - or one this kernel
/// has nothing to put in - reads as zero rather than as whatever the caller left
/// in the buffer. This used to be 152, "through `stx_mnt_id`", which left the
/// caller's own bytes in the tail.
pub(super) const STATX_SIZE: usize = 256;

// The arguments are the ABI's own: each one is a field of the struct this
// call copies in or out, and a bundling type would be a private dialect where
// the uapi has a flat list (AGENTS.md §3, "No private dialects").
#[allow(clippy::too_many_arguments)]
/// Write `struct statx` for `meta`, reporting the `STATX_BASIC_STATS` bits
/// of `mask` as filled and everything else as absent.
///
/// The offsets are Linux's, and they are worth stating because they are neither
/// `struct stat`'s order nor adjacent: the four 16-byte timestamps sit at 64
/// (`stx_atime`), 80 (`stx_btime`), 96 (`stx_ctime`) and 112 (`stx_mtime`) -
/// measured on the host against a file whose three clocks differ - with
/// `stx_rdev_major`/`minor` after them at 128/132 and the device the file is on
/// at 136/140.
///
/// That last pair is `struct stat`'s `st_dev` split into `maj:min`, which is the
/// shape `/proc/self/mountinfo` reports it in and the inverse of this kernel's
/// `uevent::makedev`. A `statx` caller and a `stat` caller have to see the same
/// device for the same file, or a tool that groups files by device - `find
/// -xdev`, `rm`'s "same filesystem?" test, `df`'s - gets an answer that depends
/// on which call it made.
///
/// The nanosecond halves stay zero (no filesystem here keeps sub-second clocks)
/// and `stx_blksize` is 512, the block size this kernel's `struct stat`
/// reports - both named in `docs/uapi/` rather than implied.
pub(crate) fn write_statx(
    buf: usize,
    mask: u32,
    meta: &Metadata,
    dev: u64,
    stored: Option<u32>,
    rdev: Option<(u32, u32)>,
    nlink: Option<u64>,
    owner: (u32, u32),
    times: StatTimes,
) -> isize {
    if !buffer_ok(buf, STATX_SIZE, true, true) {
        return err::EFAULT;
    }
    let nlink = nlink_of(meta, nlink);
    unsafe {
        core::ptr::write_bytes(buf as *mut u8, 0, STATX_SIZE);
        let at = |offset: usize| (buf + offset) as *mut u8;
        (at(0) as *mut u32).write_unaligned(mask & STATX_BASIC_STATS); // stx_mask
        (at(4) as *mut u32).write_unaligned(512); // stx_blksize
        (at(16) as *mut u32).write_unaligned(nlink as u32); // stx_nlink
        (at(20) as *mut u32).write_unaligned(owner.0); // stx_uid
        (at(24) as *mut u32).write_unaligned(owner.1); // stx_gid
        (at(28) as *mut u16).write_unaligned(mode_of(meta, stored) as u16); // stx_mode
        (at(32) as *mut u64).write_unaligned(meta.ino); // stx_ino
        (at(40) as *mut u64).write_unaligned(meta.size); // stx_size
        (at(48) as *mut u64).write_unaligned(meta.size.div_ceil(512)); // stx_blocks
        // The three clocks, each at Linux's own slot with a zero nanosecond half
        // (ext2's on-disk inode has no sub-second clock). `stx_btime` at 80 is
        // left zero and `STATX_BASIC_STATS` does not claim one: a birth time is
        // not something this kernel records, and a mask bit would be a claim it
        // cannot back.
        (at(64) as *mut i64).write_unaligned(times.atime as i64); // stx_atime
        (at(96) as *mut i64).write_unaligned(times.ctime as i64); // stx_ctime
        (at(112) as *mut i64).write_unaligned(times.mtime as i64); // stx_mtime
        if let Some((major, minor)) = rdev {
            (at(128) as *mut u32).write_unaligned(major); // stx_rdev_major
            (at(132) as *mut u32).write_unaligned(minor); // stx_rdev_minor
        }
        (at(136) as *mut u32).write_unaligned(crate::uevent::major_of(dev)); // stx_dev_major
        (at(140) as *mut u32).write_unaligned(crate::uevent::minor_of(dev)); // stx_dev_minor
    }
    0
}

// ---------------------------------------------------------------------------
// getdents64(2): the record format
// ---------------------------------------------------------------------------

/// The `d_type` byte a node kind becomes, in the `DT_*` numbering.
pub(crate) fn dt_type_of(kind: NodeKind) -> u8 {
    match kind {
        NodeKind::File => 8,     // DT_REG
        NodeKind::Dir => 4,      // DT_DIR
        NodeKind::CharDev => 2,  // DT_CHR
        NodeKind::BlockDev => 6, // DT_BLK
        NodeKind::Symlink => 10, // DT_LNK
        NodeKind::Socket => 12,  // DT_SOCK
        NodeKind::Fifo => 1,     // DT_FIFO
        // An anonymous inode is never a directory entry, so this byte is
        // unreachable in practice; DT_UNKNOWN is the honest answer if a
        // filesystem ever asks.
        NodeKind::Anon { .. } => 0,
    }
}

/// The `d_off` a listing reports for its **last** entry: `0x7fff_ffff`.
///
/// It is the one position no later entry can hold, so the next call on the
/// same descriptor answers zero records and the loop ends. Measured on Linux
/// 7.3.4 (the gd2.c probe): the last record of a directory
/// carries `d_off=2147483647` on both doors, whatever the directory's size.
// Both getdents doors live on the machine build only, so the host lib has no
// reader for it; the allow is at the site with that reason, like
// `reclen_of_legacy`'s.
#[cfg_attr(not(target_os = "none"), allow(dead_code))]
pub(crate) const DIRENT_LAST_OFF: u64 = 0x7fff_ffff;

/// The `d_reclen` a name occupies: the 19-byte header plus the name and its
/// NUL, rounded up to the 8-byte alignment the format demands.
pub(crate) fn reclen_of(name_len: usize) -> usize {
    (19 + name_len + 1 + 7) & !7
}

/// The `getdents(2)` record length — the **legacy** door, whose header has no
/// `d_type` byte and whose `d_ino`/`d_off` are `unsigned long` (eight bytes each
/// on the two machines here).
///
/// Measured on Linux 7.3.4 (the gd.c probe): the header is 24
/// bytes before the name — `d_ino` 0..8, `d_off` 8..16, `d_reclen` 16..18, and
/// the name at 18 — so a one-character name needs 24 bytes in the record and the
/// whole thing rounds to 8. That is one byte *shorter* than [`reclen_of`]'s
/// header (19) and the name starts one byte earlier, which is the whole
/// difference between the two doors' records.
// Its one caller is `handle_getdents`, which exists only on a machine build, so
// the host lib has no use for it and the host **unit test below is the only host
// reference**. Rust counts a `#[cfg(test)]` call as a use only when the test
// build is what is being linted, and the gate lints the plain lib too - so the
// allow is on the item with the reason here rather than a raised ceiling.
#[cfg_attr(not(target_os = "none"), allow(dead_code))]
pub(crate) fn reclen_of_legacy(name_len: usize) -> usize {
    (18 + name_len + 1 + 7) & !7
}

// ---------------------------------------------------------------------------
// lseek(2): whence arithmetic
// ---------------------------------------------------------------------------

/// The position `lseek(fd, offset, whence)` asks for, or `None` for a
/// `whence` that is not one of the three - or a result that would land
/// before byte 0, which is `EINVAL` rather than wrapping.
pub(crate) fn lseek_target(cur: i64, size: i64, offset: i64, whence: i32) -> Option<i64> {
    let new_pos = match whence {
        0 => Some(offset),             // SEEK_SET
        1 => cur.checked_add(offset),  // SEEK_CUR
        2 => size.checked_add(offset), // SEEK_END
        _ => None,
    };
    match new_pos {
        Some(pos) if pos >= 0 => Some(pos),
        _ => None,
    }
}

// ---------------------------------------------------------------------------
// mknod(2): the S_IFMT field of the mode picks the node's kind
// ---------------------------------------------------------------------------

/// The `S_IFMT` values `mknod` will look at **before it looks at the name** -
/// Linux's `may_mknod`.
///
/// The order is measured, not read: on a current host through `syscall(2)`
/// (`docs/notes/probes/probe_mknod.c`, Linux 7.2.9) `S_IFDIR` is `EPERM` and an
/// uncreatable type (`S_IFLNK`) is `EINVAL` while the *name* is still an empty
/// string - which names nothing and would be `ENOENT` had the type been asked
/// second - and the same two answers come back over a name that already exists
/// (where the field's creatable values answer `EEXIST`). So this is the first
/// question the call asks, and the five types it makes plus a plain mode (which
/// Linux translates to a regular file) pass it.
///
/// The legacy `mknod` needs no separate answer: Linux's is
/// `do_mknodat(AT_FDCWD, …)`, so every rule here is that call's.
pub(crate) fn mknod_type_is_creatable(mode: usize) -> Result<(), isize> {
    match mode & 0o170000 {
        0 | 0o100000 | 0o010000 | 0o020000 | 0o060000 | 0o140000 => Ok(()),
        0o040000 => Err(err::EPERM),
        // `S_IFLNK`, which has `symlink(2)` of its own, and the field's
        // remaining value, which nothing names.
        _ => Err(err::EINVAL),
    }
}

/// The node kind a `mknod` mode names, asked once the name and its existence
/// are settled - the position Linux asks for `CAP_MKNOD` in (`EPERM` for a
/// device node an unprivileged caller asks for, measured *after* `EEXIST`).
///
/// The `S_IFMT` field's cre***atable values all answer here: measured on a
/// current host through `syscall(2)` (`docs/notes/probes/probe_mknod.c`, Linux 7.2.9),
/// `S_IFREG` and a plain mode (including `0`) create a **regular file**,
/// `S_IFSOCK` a **socket node** (`0`, unprivileged - a kind this kernel already
/// has, since devfs mints socket names and `bind` owns them), and
/// `S_IFCHR`/`S_IFBLK` a device node (which Linux gates on `CAP_MKNOD` - the
/// gate is [`mknod_needs_capability`]'s, and the doors ask it below this).
/// The umask applies to the permission half beside it: `S_IFREG|0666` under a
/// `022` mask leaves `0644`.
///
/// **`S_IFIFO` makes a FIFO** - a node whose `open(2)` runs a rendezvous and
/// whose reads and writes are a pipe's, rather than the regular file this call
/// used to make (which read end-of-file at once, a shape the caller cannot tell
/// from an empty channel). `docs/uapi/` §5.2 carries the whole measured
/// contract and `vfs::pipe::Channel` the machinery. It is asked *after* the
/// name and its existence, so `mknodat(existing, S_IFIFO)` is the `EEXIST`
/// Linux answers for a type it serves (asked above, before this).
pub(crate) fn mknod_kind(mode: usize) -> Result<NodeKind, isize> {
    match mode & 0o170000 {
        0 | 0o100000 => Ok(NodeKind::File),
        0o020000 => Ok(NodeKind::CharDev),
        0o060000 => Ok(NodeKind::BlockDev),
        0o140000 => Ok(NodeKind::Socket),
        0o010000 => Ok(NodeKind::Fifo),
        // The two values `mknod_type_is_creatable` refuses first, and no third.
        _ => Err(err::EINVAL),
    }
}

/// Whether a `mknod(2)` of this `mode` - with this `dev` - asks for
/// `CAP_MKNOD`: Linux's `vfs_mknod` question, and the only capability `mknod`
/// asks for at all.
///
/// Measured on a current host through `syscall(2)` as an **unprivileged**
/// caller (`docs/notes/probes/probe_mknod_cap.c`, Linux 7.2.9): `S_IFCHR` and
/// `S_IFBLK` are `EPERM`, and every other creatable type is served - `S_IFREG`,
/// `S_IFIFO` and `S_IFSOCK` make their node for a caller holding not one
/// capability, so the gate is a *device* node's rather than a create's.
///
/// One device node is excepted, and the exception is Linux's own spelling of
/// an overlayfs *whiteout*: a **character** node whose `dev` is `0`. Measured
/// beside the rest - `mknod(S_IFCHR|0600, 0)` answered `0` (and `stat` read the
/// node back as a character device with `rdev 0:0`) where `makedev(0, 1)`,
/// `makedev(1, 0)` and a *block* node with the same `0` were all `EPERM`. The
/// comparison is on the low 32 bits, which are the whole of the uapi's `dev`
/// argument (`unsigned` in Linux's `do_mknodat`, whatever the register's upper
/// half happens to hold).
///
/// This is Linux's *question*, not its position: both `mknod` doors in
/// `fs/file.rs` ask it after the name, the name's existence and the
/// directory's own writability, and each names that order where it asks.
pub(crate) fn mknod_needs_capability(mode: usize, dev: usize) -> bool {
    match mode & 0o170000 {
        0o060000 => true,            // S_IFBLK, whose `dev` is never a whiteout
        0o020000 => dev as u32 != 0, // S_IFCHR, except the whiteout's `0`
        _ => false,                  // every other creatable type
    }
}

// ---------------------------------------------------------------------------
// wait(2): the status word
// ---------------------------------------------------------------------------

// The wait-status word is one definition in the `abi` leaf, because
// `/proc/<pid>/stat`'s field 52 (`src/sched/runtime/child_exit.rs`) reads the
// same word `wait4` writes here. Its doc comment - the Linux measurements, the
// `dumped`/`WCOREDUMP` rule and why the signal is negated inside the kernel -
// lives beside that definition; the test below still reaches it through
// `use super::*` and is the encoding's pin.
pub(crate) use mpos_abi::wait_status;

// ---------------------------------------------------------------------------
// ptrace(2): the request numbers, the options, and the shapes it reports
// ---------------------------------------------------------------------------

/// `ptrace(2)`'s request numbers, x86_64 column.
///
/// The low ones are the original pair-per-operation set and the `0x4200`s are
/// the ones added later; both numbers are what a libc passes and neither is
/// negotiable. Only the subset a tracer actually reaches is named here - the
/// kernel answers `EIO` for the rest, which is Linux's answer for a request it
/// does not know.
pub(crate) const PTRACE_TRACEME: usize = 0;
pub(crate) const PTRACE_PEEKTEXT: usize = 1;
pub(crate) const PTRACE_PEEKDATA: usize = 2;
pub(crate) const PTRACE_PEEKUSER: usize = 3;
pub(crate) const PTRACE_POKETEXT: usize = 4;
pub(crate) const PTRACE_POKEDATA: usize = 5;
pub(crate) const PTRACE_POKEUSER: usize = 6;
pub(crate) const PTRACE_CONT: usize = 7;
pub(crate) const PTRACE_KILL: usize = 8;
pub(crate) const PTRACE_SINGLESTEP: usize = 9;
pub(crate) const PTRACE_GETREGS: usize = 12;
pub(crate) const PTRACE_SETREGS: usize = 13;
pub(crate) const PTRACE_GETFPREGS: usize = 14;
pub(crate) const PTRACE_SETFPREGS: usize = 15;
pub(crate) const PTRACE_ATTACH: usize = 16;
/// The modern attach pair, and why it is a **different call** rather than an
/// alias of `ATTACH`: measured on Linux 7.3.4
/// (the s.c probe), `PTRACE_SEIZE` attaches **without stopping**
/// the tracee (`waitpid(WNOHANG)` still answers 0 afterwards) and
/// `PTRACE_INTERRUPT` then asks for a stop, which arrives as **`SIGTRAP`**,
/// not the `SIGSTOP` a `PTRACE_ATTACH` produces. Crashpad (Chromium's crash
/// handler) probes with this pair before falling back, so `EIO` here is what
/// makes it conclude it cannot inspect a process.
///
/// The options word is taken at seize time, and a bit this kernel does not
/// know is `EIO` rather than `SETOPTIONS`' `EINVAL` (measured,
/// the p.c probe: `SEIZE(child, 0x200)` reads `EIO` 5).
#[cfg_attr(not(target_os = "none"), allow(dead_code))]
pub(crate) const PTRACE_SEIZE: usize = 0x4206;
/// See [`PTRACE_SEIZE`]: stop a **seized** tracee now. Its stop is `SIGTRAP`
/// carrying `PTRACE_EVENT_STOP` (measured: `status >> 8 == 0x8005`).
///
/// The two refusals are two questions, measured in the same probe: a target
/// with no tracer is `ESRCH`, while one that was merely `ATTACH`ed is `EIO` -
/// the request only means something for the seized pair.
#[cfg_attr(not(target_os = "none"), allow(dead_code))]
pub(crate) const PTRACE_INTERRUPT: usize = 0x4207;
/// See [`PTRACE_SEIZE`]: leave a seized tracee stopped in its group stop and
/// tell the tracer about the *next* stop instead of resuming it.
///
/// Measured on Linux 7.3.4 (the l1.c/l2.c/l3.c/l4.c probes):
///
/// - served only for a tracee sitting in a **group stop of a seized tracee** —
///   `EIO` for one merely `ATTACH`ed, for a tracee stopped by `INTERRUPT`
///   rather than by a stop signal, and for one that is running;
/// - the tracer is not told the state changed: nothing is reported by the
///   `LISTEN` itself, and `/proc/<pid>/stat` reads `t` both before and after;
/// - `SIGCONT` **ends** the listen and the tracer is told with
///   `status >> 8 == 0x8005` (an event stop) while the tracee runs again;
/// - `SIGKILL` takes the tracee as it does in any stop, `WIFSIGNALED` 9.
#[cfg_attr(not(target_os = "none"), allow(dead_code))]
pub(crate) const PTRACE_LISTEN: usize = 0x4208;
pub(crate) const PTRACE_DETACH: usize = 17;
pub(crate) const PTRACE_SYSCALL: usize = 24;
pub(crate) const PTRACE_SETOPTIONS: usize = 0x4200;
pub(crate) const PTRACE_GETEVENTMSG: usize = 0x4201;
pub(crate) const PTRACE_GETSIGINFO: usize = 0x4202;
pub(crate) const PTRACE_SETSIGINFO: usize = 0x4203;
pub(crate) const PTRACE_GETREGSET: usize = 0x4204;
pub(crate) const PTRACE_SETREGSET: usize = 0x4205;
pub(crate) const PTRACE_GET_SYSCALL_INFO: usize = 0x420E;

// The `PTRACE_O_*`/`PTRACE_EVENT_*` protocol words and `SYSCALL_TRAP` live in
// the arch-neutral leaf (`crate::abi`), beside the `clone` flags: they carry
// the same number on both machines, and `sched`'s stop block reads them without
// naming this module - which is what took the `sched -> syscall` edge to 0
// (`NOTES.md` §13). Only the option bits are named here, because only they have
// a reader on both machines (the mask below); the event words are read by the
// scheduler and by the tests here.
//
// The *request numbers* above deliberately do not move: `PTRACE_GETREGS` and
// its three siblings exist only on the x86_64 column and fill the x86_64
// `user_regs_struct`, so they are architecture, not protocol.
pub(crate) use crate::abi::{
    PTRACE_O_EXITKILL, PTRACE_O_TRACECLONE, PTRACE_O_TRACEEXEC, PTRACE_O_TRACEEXIT,
    PTRACE_O_TRACEFORK, PTRACE_O_TRACESECCOMP, PTRACE_O_TRACESYSGOOD, PTRACE_O_TRACEVFORK,
    PTRACE_O_TRACEVFORKDONE,
};

/// The `PTRACE_O_*` bits this kernel accepts in `PTRACE_SETOPTIONS`, and the
/// mask its handler checks a request against.
///
/// A request naming a bit outside this set is `EINVAL` rather than a shrug: a
/// tracer whose option was silently dropped waits for a stop that never comes,
/// which is the worst kind of wrong answer. `TRACEVFORKDONE` and `TRACEEXIT` are
/// accepted and never reported - being told nothing is better than being refused
/// (`crate::abi::unwatched_events`). `TRACESECCOMP` *is* reported now: a
/// `SECCOMP_RET_TRACE` decision raises the `PTRACE_EVENT_SECCOMP` stop.
///
/// It lives here rather than inline in the handler so that the rule is
/// host-compiled and tested, and so these names have a reader on every machine
/// rather than only on the one whose `ptrace` handler is built.
pub(crate) const PTRACE_OPTIONS_KNOWN: usize = PTRACE_O_TRACESYSGOOD
    | PTRACE_O_TRACEFORK
    | PTRACE_O_TRACEVFORK
    | PTRACE_O_TRACECLONE
    | PTRACE_O_TRACEEXEC
    | PTRACE_O_TRACEVFORKDONE
    | PTRACE_O_TRACEEXIT
    | PTRACE_O_TRACESECCOMP
    | PTRACE_O_EXITKILL;

/// `NT_PRSTATUS`, the register-set a `PTRACE_GETREGSET` asks for by name.
pub(crate) const NT_PRSTATUS: usize = 1;
/// `NT_PRFPREG`, the second register set a `PTRACE_GETREGSET` names: the x87/SSE
/// state. Linux serves it, and a crash handler wants it. This kernel refused it
/// with `EIO` - the answer for a request it does not know - which is what made
/// crashpad's ptrace path fail twelve times on the Chromium run
/// (`docs/notes/07-chromium-analysis.md`).
#[cfg_attr(not(target_os = "none"), allow(dead_code))]
pub(crate) const NT_PRFPREG: usize = 2;

/// The `wait(2)` option bits a tracer passes, beyond `WNOHANG`.
///
/// `__WALL` is the one `strace` waits with: it is documented as Linux-only and
/// "do not use", and every tracer uses it anyway, because it is the only way
/// to wait for a child that was not created with `SIGCHLD` as its exit signal.
pub(crate) const WNOHANG: usize = 0x0000_0001;
pub(crate) const WUNTRACED: usize = 0x0000_0002;
pub(crate) const WCONTINUED: usize = 0x0000_0008;
pub(crate) const __WNOTHREAD: usize = 0x2000_0000;
pub(crate) const __WALL: usize = 0x4000_0000;
pub(crate) const __WCLONE: usize = 0x8000_0000;

/// The status word `WIFSTOPPED` decodes: `0x7f` in the low byte, the signal
/// that caused the stop in bits 15:8, and a `PTRACE_EVENT_*` in bits 23:16.
///
/// The three fields share the word because the macros read it that way -
/// `WSTOPSIG(w)` is `(w >> 8) & 0xff` and `WIFSTOPPED(w)` is
/// `(w & 0xff) == 0x7f` - and a `ptrace` event is expressed as a `SIGTRAP`
/// whose high byte carries the event number. Writing the fields anywhere else
/// produces a status the libc decodes into a plausible, wrong answer.
pub(crate) fn stop_status(sig: u8, event: u32) -> i32 {
    0x7f | ((sig as i32) << 8) | ((event as i32) << 16)
}

/// The status word `WIFCONTINUED` decodes: all ones.
pub(crate) const CONTINUED_STATUS: i32 = 0xffff;

/// The register file `PTRACE_GETREGS` fills, x86_64 column: `struct
/// user_regs_struct`.
///
/// The order is the ABI's, not a choice: the structure is what `strace` and
/// `gdb` read `rip`, `rsp` and `orig_rax` out of by offset, and a field in
/// the wrong slot is a debugger looking at the wrong register.
///
/// The machine keeps its own copy of this table (`arch/x86_64/context.rs`, bare
/// metal only); [`uregs_by_name`] is what lets the boot prove the two agree.
#[cfg(not(target_arch = "aarch64"))]
pub(crate) mod uregs {
    pub const R15: usize = 0;
    pub const R14: usize = 1;
    pub const R13: usize = 2;
    pub const R12: usize = 3;
    pub const RBP: usize = 4;
    pub const RBX: usize = 5;
    pub const R11: usize = 6;
    pub const R10: usize = 7;
    pub const R9: usize = 8;
    pub const R8: usize = 9;
    pub const RAX: usize = 10;
    pub const RCX: usize = 11;
    pub const RDX: usize = 12;
    pub const RSI: usize = 13;
    pub const RDI: usize = 14;
    pub const ORIG_RAX: usize = 15;
    pub const RIP: usize = 16;
    pub const CS: usize = 17;
    pub const EFLAGS: usize = 18;
    pub const RSP: usize = 19;
    pub const SS: usize = 20;
    pub const FS_BASE: usize = 21;
    pub const GS_BASE: usize = 22;
    pub const DS: usize = 23;
    pub const ES: usize = 24;
    pub const FS: usize = 25;
    pub const GS: usize = 26;
    pub const COUNT: usize = 27;
    pub const BYTES: usize = COUNT * 8;

    /// The syscall number a tracer reads and rewrites to redirect a call:
    /// `orig_rax`, the field Linux's own `syscall_get_nr` answers with.
    ///
    /// On this machine the number and the result share `rax` until the call
    /// runs - `syscall` leaves the number there and the gate patches the result
    /// over it - which is why [`RESULT`] *also* reads as the number at a
    /// syscall-entry stop (see `hal::Gate::syscall_entry_result_slot`). A
    /// tracer rewriting the call names this slot, not that one.
    pub const NUMBER: usize = ORIG_RAX;

    /// The syscall's result: the slot a tracer rewrites to make a call return
    /// something else, and the one `PTRACE_GET_SYSCALL_INFO` reads an exit
    /// stop's return value out of.
    pub const RESULT: usize = RAX;
    /// The address of the instruction the task runs next.
    pub const IP: usize = RIP;
    /// The task's stack pointer.
    pub const STACK: usize = RSP;
}

/// The register file `PTRACE_GETREGS` fills, aarch64 column: `struct
/// user_pt_regs`.
///
/// Thirty-one `x` registers, then `sp`, `pc` and `pstate` - which is the trap
/// frame this machine's vector saves, field for field, so
/// `hal::Contexts::ABI_REG_COUNT` is 34 here and the conversion between the
/// frame and this structure is an identity rather than a rearrangement.
///
/// Named at this end for the same reason the x86_64 column is: the ptrace
/// *handler* is compiled for whatever machine it is built for and reads slots
/// by role, and this table is what says which slot a role names. The array is
/// positional and the ABI calls its elements `x0`..`x30`, so only the ends of
/// the numbered run are worth spelling; the three named registers after it are
/// not optional, because `pc` and `sp` are what the two role names below need.
#[cfg(target_arch = "aarch64")]
pub(crate) mod uregs {
    pub const X0: usize = 0;
    pub const X8: usize = 8;
    pub const X30: usize = 30;
    pub const SP: usize = 31;
    pub const PC: usize = 32;
    pub const PSTATE: usize = 33;
    pub const COUNT: usize = 34;
    pub const BYTES: usize = COUNT * 8;

    /// The syscall number a tracer reads and rewrites to redirect a call:
    /// `x8`, the register this ABI passes the number in.
    ///
    /// Its own slot rather than a role the result register plays - on this
    /// machine the number and the result are different registers (`x8` and
    /// `x0`), which is the whole reason `hal::Gate::syscall_entry_result_slot`
    /// has to ask the machine instead of writing `nr` into the result slot.
    pub const NUMBER: usize = X8;

    /// The syscall's result. `x0` here rather than a dedicated register: this
    /// ABI returns in the first argument register, and `PTRACE_SETREGS`'s idea
    /// of "make the call answer something else" is the same word the trap gate
    /// reads its result out of.
    pub const RESULT: usize = X0;
    /// The address of the instruction the task runs next.
    pub const IP: usize = PC;
    /// The task's stack pointer.
    pub const STACK: usize = SP;
}

/// The ABI's register-file size, for the boot check that the machine's copy of
/// the field order agrees with this one. See
/// [`uregs_by_name`](self::uregs_by_name) for why the two are duplicated.
///
/// x86_64's alone, like [`uregs_by_name`]: the check that reads both is that
/// machine's, because that is the machine whose field order is a *choice*
/// (`user_regs_struct` is not the trap frame). On aarch64 the structure and the
/// frame are the same 34 words in the same order, and what keeps that true is
/// the offset/size assertion in `arch/aarch64/context.rs` rather than a
/// comparison against a second table.
#[cfg(not(target_arch = "aarch64"))]
pub const UREGS_COUNT: usize = uregs::COUNT;

/// The index `name` occupies in `user_regs_struct`, for the boot check in
/// `main.rs`: the machine's own copy of this table (`arch/x86_64/context.rs`)
/// is asserted against it on every boot.
///
/// The two tables cannot share a definition - this one is host-compiled (its
/// tests are host tests) and the machine's is bare-metal only - so the check is
/// what keeps them from drifting, rather than a claim that duplication is free.
#[cfg(not(target_arch = "aarch64"))]
pub fn uregs_by_name(name: &str) -> Option<usize> {
    Some(match name {
        "R15" => uregs::R15,
        "R14" => uregs::R14,
        "R13" => uregs::R13,
        "R12" => uregs::R12,
        "RBP" => uregs::RBP,
        "RBX" => uregs::RBX,
        "R11" => uregs::R11,
        "R10" => uregs::R10,
        "R9" => uregs::R9,
        "R8" => uregs::R8,
        "RAX" => uregs::RAX,
        "RCX" => uregs::RCX,
        "RDX" => uregs::RDX,
        "RSI" => uregs::RSI,
        "RDI" => uregs::RDI,
        "ORIG_RAX" => uregs::ORIG_RAX,
        "RIP" => uregs::RIP,
        "CS" => uregs::CS,
        "EFLAGS" => uregs::EFLAGS,
        "RSP" => uregs::RSP,
        "SS" => uregs::SS,
        "FS_BASE" => uregs::FS_BASE,
        "GS_BASE" => uregs::GS_BASE,
        "DS" => uregs::DS,
        "ES" => uregs::ES,
        "FS" => uregs::FS,
        "GS" => uregs::GS,
        _ => return None,
    })
}

/// Copy a register file out to the tracer's buffer, in `user_regs_struct`'s
/// order. The caller has already checked the buffer is writable.
pub(crate) fn write_user_regs(at: usize, regs: &[u64; uregs::COUNT]) {
    for (slot, value) in regs.iter().enumerate() {
        unsafe { ((at + slot * 8) as *mut u64).write_unaligned(*value) };
    }
}

/// Read a register file back from the tracer's buffer. The caller has already
/// checked the buffer is readable.
pub(crate) fn read_user_regs(at: usize) -> [u64; uregs::COUNT] {
    let mut regs = [0u64; uregs::COUNT];
    for (slot, value) in regs.iter_mut().enumerate() {
        *value = unsafe { ((at + slot * 8) as *const u64).read_unaligned() };
    }
    regs
}

/// `sizeof(struct user_fpregs_struct)` on x86_64 - the floating-point register
/// file `PTRACE_GETFPREGS` and `PTRACE_SETFPREGS` move.
///
/// It is 512 rather than "some sensible size" because on this architecture the
/// structure *is* the `fxsave` image - the x87 control/status/tag words, the
/// eight x87 registers, `MXCSR` and the sixteen XMM registers, in the order the
/// instruction writes them. That is what lets a tracer's buffer be filled
/// straight from, and stored straight into, the block a task carries.
#[cfg(not(target_arch = "aarch64"))]
pub(crate) const FPREGS_BYTES: usize = 512;

/// `sizeof(struct user_fpsimd_state)` on aarch64 - the same file by another
/// name.
///
/// ```text
///    0  __uint128_t vregs[32]   512 bytes: the 32 SIMD/FP registers
///  512  __u32 fpsr
///  516  __u32 fpcr
///  520  __u32 __reserved[2]
/// ```
///
/// The size is the *same* 528 the context switch moves, which is why the buffer
/// can be one size on both sides of the conversion - but the tail is not the
/// same: the switch's block keeps `FPCR` first (`arch/aarch64/context.rs`
/// writes it at 512 and `FPSR` at 520), while this structure keeps `FPSR`
/// first and then two reserved words. So the conversion below is a copy of the
/// 512 register bytes and a *swap* of the pair, not a copy of the whole block -
/// the same relationship the signal frame already has with the switch's block
/// (`arch/aarch64/signal.rs`'s `preserve_fpsimd`/`restore_fpsimd`, written for
/// the identical reason).
#[cfg(target_arch = "aarch64")]
pub(crate) const FPREGS_BYTES: usize = 528;

/// Where the two named registers sit in the block the context switch moves.
#[cfg(target_arch = "aarch64")]
const FPCR_IN_SAVED: usize = 512;
#[cfg(target_arch = "aarch64")]
const FPSR_IN_SAVED: usize = 520;
/// And where they sit in the ABI's structure.
#[cfg(target_arch = "aarch64")]
const FPSR_IN_ABI: usize = 512;
#[cfg(target_arch = "aarch64")]
const FPCR_IN_ABI: usize = 516;
/// The ABI's two `__u32 __reserved` words, which are padding and have no
/// counterpart in the block the switch moves.
#[cfg(target_arch = "aarch64")]
const FPREGS_ABI_TAIL: usize = FPCR_IN_ABI + 4;

/// The floating-point image, for a tracer to read. Word at a time and unaligned
/// for the same reason the register file is: the buffer belongs to the tracer,
/// and its alignment is whatever the tracer chose.
pub(crate) fn write_user_fpregs(at: usize, bytes: &[u8; FPREGS_BYTES], moved: usize) {
    // `chunks_exact` and not `as_chunks`: the remainder matters here - a byte
    // string whose length is not a whole number of words must still have its
    // body consumed, and `as_chunks` would drop it silently.
    #[allow(clippy::chunks_exact_to_as_chunks)]
    #[cfg(not(target_arch = "aarch64"))]
    for (word, chunk) in bytes.chunks_exact(8).enumerate() {
        if word * 8 >= moved {
            break;
        }
        let value = u64::from_le_bytes(chunk.try_into().unwrap());
        unsafe { ((at + word * 8) as *mut u64).write_unaligned(value) };
    }
    #[cfg(target_arch = "aarch64")]
    {
        // The registers themselves are the same 512 bytes in the same order on
        // both sides - `vregs[i]` and `q[i]` are one register under two names.
        for (word, chunk) in bytes[..512].chunks_exact(8).enumerate() {
            if word * 8 >= moved {
                break;
            }
            let value = u64::from_le_bytes(chunk.try_into().unwrap());
            unsafe { ((at + word * 8) as *mut u64).write_unaligned(value) };
        }
        // The pair at the end is not, and neither is the tail: the structure
        // has `fpcr` after `fpsr` and eight bytes of reserved after both, so
        // the words the caller's buffer already held there must be cleared
        // rather than left as a copy of the switch's block.
        let fpcr = u32::from_le_bytes(bytes[FPCR_IN_SAVED..FPCR_IN_SAVED + 4].try_into().unwrap());
        let fpsr = u32::from_le_bytes(bytes[FPSR_IN_SAVED..FPSR_IN_SAVED + 4].try_into().unwrap());
        unsafe {
            ((at + FPSR_IN_ABI) as *mut u32).write_unaligned(fpsr);
            ((at + FPCR_IN_ABI) as *mut u32).write_unaligned(fpcr);
            core::ptr::write_bytes(
                (at + FPREGS_ABI_TAIL) as *mut u8,
                0,
                FPREGS_BYTES - FPREGS_ABI_TAIL,
            );
        }
    }
}

/// And the reading half. The caller has checked the buffer is readable.
pub(crate) fn read_user_fpregs(at: usize) -> [u8; FPREGS_BYTES] {
    let mut bytes = [0u8; FPREGS_BYTES];
    #[cfg(not(target_arch = "aarch64"))]
    // The loop names the word position to compute the source address; the
    // slice is the ABI's fixed 512-byte width, and `as_chunks_mut` would
    // only reshape the same walk.
    #[allow(clippy::chunks_exact_to_as_chunks)]
    for (word, chunk) in bytes.chunks_exact_mut(8).enumerate() {
        let value = unsafe { ((at + word * 8) as *const u64).read_unaligned() };
        chunk.copy_from_slice(&value.to_le_bytes());
    }
    #[cfg(target_arch = "aarch64")]
    {
        // The first 512 bytes are the FPREG words (a whole number of them);
        // the tail is handled below, so the chunked walk covers exactly the
        // words and nothing else.
        #[allow(clippy::chunks_exact_to_as_chunks)]
        for (word, chunk) in bytes[..512].chunks_exact_mut(8).enumerate() {
            let value = unsafe { ((at + word * 8) as *const u64).read_unaligned() };
            chunk.copy_from_slice(&value.to_le_bytes());
        }
        // Back into the switch's order, where `FPCR` comes first. The eight
        // reserved bytes are not read at all: they are the ABI's padding, and
        // the block has nothing for them to mean.
        let fpsr = unsafe { ((at + FPSR_IN_ABI) as *const u32).read_unaligned() };
        let fpcr = unsafe { ((at + FPCR_IN_ABI) as *const u32).read_unaligned() };
        bytes[FPCR_IN_SAVED..FPCR_IN_SAVED + 4].copy_from_slice(&fpcr.to_le_bytes());
        bytes[FPSR_IN_SAVED..FPSR_IN_SAVED + 4].copy_from_slice(&fpsr.to_le_bytes());
    }
    bytes
}

/// `struct ptrace_syscall_info`: what `PTRACE_GET_SYSCALL_INFO` reports about
/// the syscall a tracee stopped at.
///
/// ```text
///   0  __u8  op                  1 = entry, 2 = exit
///   1  __u8  pad[3]
///   4  __u32 arch                AUDIT_ARCH_* (the machine's, [`AUDIT_ARCH`])
///   8  __u64 instruction_pointer
///  16  __u64 stack_pointer
///  24  union {
///        entry: { __u64 nr; __u64 args[6]; }   56 bytes
///        exit:  { __s64 rval; __u8 is_error; } 16 bytes, padded
///      }
/// ```
///
/// The union is why the *buffer* is 80 bytes and not 24: the largest member
/// decides how much a caller with room for everything may receive. It is **not**
/// how much every stop answers: Linux returns the size up to the end of the
/// union member this stop uses, which is why the three constants below are what
/// a tracer compares the call's return value against, and why a buffer of 80
/// bytes is still the right size to hand it.
pub(crate) const SYSCALL_INFO_BYTES: usize = 80;

/// What `PTRACE_GET_SYSCALL_INFO` reports as *available* at each stop kind:
/// `offsetofend` of `arch` (24), `entry.args` (80) and `exit.is_error` (33) in
/// the structure above.
///
/// Linux returns this number and truncates the copy to the caller's buffer; a
/// short buffer is not an error (`man 2 ptrace`: "the output data is
/// truncated"). A kernel that answered the whole 80 at a signal stop made a
/// tracer that compares against `strace`'s `NONE` size refuse the answer; that
/// is the deviation the pin below names.
pub(crate) const SYSCALL_INFO_NONE_BYTES: usize = 24;
pub(crate) const SYSCALL_INFO_ENTRY_BYTES: usize = 80;
pub(crate) const SYSCALL_INFO_EXIT_BYTES: usize = 33;
/// `PTRACE_SYSCALL_INFO_NONE`: the operation byte at a stop that is not a
/// syscall boundary. A tracer reads it to tell "here are the arguments" from
/// "there are no arguments to show you".
pub(crate) const SYSCALL_INFO_NONE: u8 = 0;
pub(crate) const SYSCALL_INFO_ENTRY: u8 = 1;
pub(crate) const SYSCALL_INFO_EXIT: u8 = 2;
/// `AUDIT_ARCH_X86_64` / `AUDIT_ARCH_AARCH64` - what `syscall_get_arch()`
/// answers on the machine, and what the `arch` field of the structure carries.
///
/// It is the machine's, not a constant of the protocol: a tracer reads it to
/// decide whether the syscall numbers in front of it are its own, and `strace`
/// refuses a `GET_SYSCALL_INFO` answer whose `arch` is not the one it was built
/// for. Both values are `EM_* | __AUDIT_ARCH_64BIT | __AUDIT_ARCH_LE` out of
/// `linux/audit.h` - `EM_X86_64` is 62 and `EM_AARCH64` is 183.
#[cfg(not(target_arch = "aarch64"))]
pub(crate) const AUDIT_ARCH: u32 = 0xC000_003E;
#[cfg(target_arch = "aarch64")]
pub(crate) const AUDIT_ARCH: u32 = 0xC000_00B7;

/// Write the `struct ptrace_syscall_info` describing a syscall boundary.
///
/// `nr`, `args`, `ip` and `sp` describe the *entry*; at an exit stop the only
/// field with anything new to say is the return value, and the entry half is
/// still written because the full 80-byte record is what this fills and
/// leaving it untouched would hand back whatever was there before. The caller
/// copies only as much of this record as the stop kind reports - the lengths
/// are [`SYSCALL_INFO_NONE_BYTES`], [`SYSCALL_INFO_ENTRY_BYTES`] and
/// [`SYSCALL_INFO_EXIT_BYTES`] - because Linux's return value is the size the
/// stop *has*, not the size the caller asked for.
pub(crate) fn write_syscall_info(
    at: usize,
    entry: bool,
    nr: u64,
    args: &[u64; 6],
    ip: u64,
    sp: u64,
    ret: isize,
) {
    unsafe {
        core::ptr::write_bytes(at as *mut u8, 0, SYSCALL_INFO_BYTES);
        (at as *mut u8).write_unaligned(if entry {
            SYSCALL_INFO_ENTRY
        } else {
            SYSCALL_INFO_EXIT
        });
        ((at + 4) as *mut u32).write_unaligned(AUDIT_ARCH);
        ((at + 8) as *mut u64).write_unaligned(ip);
        ((at + 16) as *mut u64).write_unaligned(sp);
        if entry {
            ((at + 24) as *mut u64).write_unaligned(nr);
            for (slot, value) in args.iter().enumerate() {
                ((at + 32 + slot * 8) as *mut u64).write_unaligned(*value);
            }
        } else {
            ((at + 24) as *mut i64).write_unaligned(ret as i64);
            // `IS_ERR_VALUE`: a return in the last 4095 slots below zero is an
            // errno, not a result. The boundary is what every libc uses, and
            // the caller reads `is_error` to decide whether to negate it.
            let is_error = (-4095..0).contains(&ret);
            ((at + 32) as *mut u8).write_unaligned(is_error as u8);
        }
    }
}

// ---------------------------------------------------------------------------
// waitid(2): the siginfo_t an exit arrives as
// ---------------------------------------------------------------------------

/// `sizeof(siginfo_t)`: 128 bytes, the whole struct on x86_64.
pub(super) const SIGINFO_BYTES: usize = 128;
const SIGCHLD: i32 = 17;

// The `CLD_*` vocabulary and the `(si_code, si_status)` pair an exit code
// becomes are the **leaf crate's** now (`crate::abi`), and the reason is the
// second reader: the scheduler queues this same record as the parent's
// `SIGCHLD` when the parent wants the signal, so a child's death has to be
// spelled the same way on both sides of the seam. That crate's own header says
// why a fact both halves need lives there; this module re-exports rather than
// redefines, exactly as it does for the `clone(2)` bits above.
pub use crate::abi::exit_chld;
pub use crate::abi::{CLD_CONTINUED, CLD_DUMPED, CLD_EXITED, CLD_KILLED, CLD_STOPPED, CLD_TRAPPED};

/// Write the `siginfo_t` describing a collected child: `SIGCHLD` as the signo,
/// the caller's `CLD_*` code and status in theirs, and the pid where `si_pid`
/// lives.
///
/// The three event classes share one record and differ only in those two words
/// (measured on a current host: a stop is `CLD_STOPPED` or `CLD_TRAPPED` with
/// the stopping signal, a resume is `CLD_CONTINUED` with `SIGCONT`), so the
/// code is the caller's to choose and this writes it verbatim.
///
/// `si_uid` is the child's real user id, and the caller hands it in because no
/// single accessor can answer for both paths: a *stop* or a *resume* names a
/// child that is still in the task table (`sched::identity_of`), while a
/// *death* outlives its slot and carries the uid on the record it came from
/// (`WaitEvent::Exited`). Linux fills it for every event class - `task_uid`
/// is `cred->uid`, the real id rather than the effective one, and measured on
/// a current host, `CLD_EXITED`, `CLD_STOPPED`, `CLD_TRACED` and
/// `CLD_CONTINUED` all carry it - while a call that faces no event at all is a
/// cleared record instead. This kernel answered a zero here until `docs/uapi/`
/// §5.1 item 23.
///
/// `si_utime`/`si_stime` are deliberately **not** filled here, and that is
/// Linux's answer rather than an omission: `struct waitid_info` has no such
/// field, the syscall writes exactly the six words above, and it leaves the
/// caller's other bytes alone. So a caller initialising its buffer to zero reads
/// zero through this door - measured (`docs/notes/probes/probe_sigchld_cputime.c`, Linux
/// 7.2.9: `waitid` answers `0`/`0` for a child that burned 100 ms, where the same
/// death through a `SIGCHLD` record is `si_utime` 9). A `SIGCHLD` *record* carries
/// the CPU (`signal::SigInfo::child`); `waitid` does not.
///
/// # Six words, in Linux's order, and no clear
///
/// Linux's `do_waitid` writes six `int`s one `put_user` at a time -
/// `si_signo`, `si_errno`, `si_code`, `si_pid`, `si_uid`, `si_status` - and
/// touches nothing else in the 128 bytes; `__pad0` at 12 and everything from 28
/// on stay whatever the caller left there. This function does the same, which
/// costs it a page check per word: the check is *per word* rather than for the
/// record, and that is measurable, not cosmetic
/// (`docs/notes/probes/probe_waitid_record.c`, Linux 7.2.9). A record whose second half
/// is unmapped but whose six words all land is **accepted** (scenario X: `0`,
/// record written), and a record whose *third* word straddles the boundary is
/// `EFAULT` with the two words before it already written (scenario AG:
/// `si_signo` 17, `si_errno` 0, `si_code` untouched). A whole-record check
/// answers both of those the other way round.
///
/// The return is "every word landed": `false` is the caller's `EFAULT`.
/// `docs/uapi/` §5.1 item 51.
pub(crate) fn write_waitid_info(
    infop: usize,
    pid: u32,
    uid: u32,
    si_code: i32,
    status: i32,
    from_user: bool,
) -> bool {
    put_siginfo_word(infop, SI_SIGNO, SIGCHLD, from_user)
        && put_siginfo_word(infop, SI_ERRNO, 0, from_user)
        && put_siginfo_word(infop, SI_CODE, si_code, from_user)
        && put_siginfo_word(infop, SI_PID, pid as i32, from_user)
        && put_siginfo_word(infop, SI_UID, uid as i32, from_user)
        && put_siginfo_word(infop, SI_STATUS, status, from_user)
}

/// The same six words, all zero: the record a `waitid` leaves when it has no
/// event to describe - a refusal, an interrupted wait, or `WNOHANG` with nothing
/// yet - and `si_signo` included, because Linux's `signo` is zero unless the
/// wait reported something.
pub(crate) fn write_waitid_empty(infop: usize, from_user: bool) -> bool {
    put_siginfo_word(infop, SI_SIGNO, 0, from_user)
        && put_siginfo_word(infop, SI_ERRNO, 0, from_user)
        && put_siginfo_word(infop, SI_CODE, 0, from_user)
        && put_siginfo_word(infop, SI_PID, 0, from_user)
        && put_siginfo_word(infop, SI_UID, 0, from_user)
        && put_siginfo_word(infop, SI_STATUS, 0, from_user)
}

// The six offsets `waitid` writes, and the gap it leaves: `si_signo`,
// `si_errno` and `si_code` open the record, `__pad0` at 12 is padding no store
// reaches, and the `_sigchld` arm of the union holds the three that follow.
const SI_SIGNO: usize = 0;
const SI_ERRNO: usize = 4;
const SI_CODE: usize = 8;
const SI_PID: usize = 16;
const SI_UID: usize = 20;
const SI_STATUS: usize = 24;

/// One word of the record, at one offset, refused rather than faulting when the
/// caller's page is not writable - the per-word half of the note above.
fn put_siginfo_word(infop: usize, offset: usize, value: i32, from_user: bool) -> bool {
    let at = infop + offset;
    if !crate::uaccess::buffer_ok(at, 4, true, from_user) {
        return false;
    }
    unsafe { (at as *mut i32).write_unaligned(value) };
    true
}

// ---------------------------------------------------------------------------
// clone(2): the flag word
// ---------------------------------------------------------------------------

/// Validate a `clone` flag word the way Linux does, before anything is
/// created. Returns `(exit_signal, flags)` with the low byte split off.
///
/// The low byte of the flag word is not a flag: it is the *signal* the
/// parent should be sent when the child exits, which is why a word like
/// `CLONE_VM|CLONE_VFORK|SIGCHLD` - exactly what a libc's `posix_spawn`
/// passes - has a plain signal number mixed into it.
pub(crate) fn validate_clone_flags(
    flags: usize,
    parent_tid: usize,
    child_tid: usize,
) -> Result<(usize, usize), isize> {
    const CSIGNAL: usize = 0x0000_00ff;
    let exit_signal = flags & CSIGNAL;
    let flags = flags & !CSIGNAL;

    // The bits this kernel understands. `CLONE_DETACHED` and `CLONE_UNTRACED`
    // are accepted and ignored exactly as Linux ignores them: both are
    // historical no-ops, and musl's `pthread_create` sends the first one in
    // every thread's flag word - refusing it refuses every pthread in the
    // system. Anything else is a request from a kernel newer than this one.
    const KNOWN: usize = crate::syscall::linux::nr::CLONE_VM
        | crate::syscall::linux::nr::CLONE_FS
        | crate::syscall::linux::nr::CLONE_FILES
        | crate::syscall::linux::nr::CLONE_SIGHAND
        | crate::syscall::linux::nr::CLONE_VFORK
        | crate::syscall::linux::nr::CLONE_PARENT
        | crate::syscall::linux::nr::CLONE_THREAD
        | crate::syscall::linux::nr::CLONE_SYSVSEM
        | crate::syscall::linux::nr::CLONE_SETTLS
        | crate::syscall::linux::nr::CLONE_PARENT_SETTID
        | crate::syscall::linux::nr::CLONE_CHILD_CLEARTID
        | crate::syscall::linux::nr::CLONE_CHILD_SETTID
        | crate::syscall::linux::nr::CLONE_DETACHED
        | crate::syscall::linux::nr::CLONE_UNTRACED
        // The namespace kinds are *known* here and *decided elsewhere*: a
        // `CLONE_NEW*` is a real flag whose answer is the scheduler's
        // (`crate::abi::clone_namespace_verdict` — is this kind served at all,
        // and is the caller allowed one), not a bit from a newer kernel. An
        // earlier revision left them out of this mask, which made every
        // namespace flag `EINVAL` before the scheduler could answer: the
        // `t-clone` claims about the served kind and the three refusals were
        // unreachable, and the verdict was code no word could reach. The
        // distinction this file keeps is between a bit *nobody* knows
        // (`EINVAL`) and a real request this kernel cannot honour
        // (`EOPNOTSUPP`, from the verdict).
        //
        // `CLONE_NEWTIME` is part of the vocabulary above and is still refused
        // here, by the signal-byte rule below rather than by this mask: it sits
        // at 0x80, inside the byte that carries the exit signal, so the mask
        // strips it and the signal check sees 128. That is Linux's own
        // arrangement (`clone` has no `CLONE_NEWTIME`; `unshare` does).
        // `CLONE_INTO_CGROUP` is `clone3`'s bit alone: `clone(2)` has no
        // cgroup descriptor argument to pass with it, and Linux **accepts and
        // ignores** it there rather than refusing the word (measured,
        // `docs/notes/probes/probe_clone3_cgroup.c`: a `clone(2)` whose flag word
        // carries the bit starts an ordinary child, placed where its parent
        // is grouped). Refusing it would be an `EINVAL` Linux does not answer;
        // the bit means something only through [`clone3_verdict`].
        | crate::syscall::linux::nr::CLONE_INTO_CGROUP
        | crate::syscall::linux::nr::CLONE_NAMESPACES;
    if flags & !KNOWN != 0 {
        return Err(err::EINVAL);
    }
    // A signal number that names nothing is not a request to deliver anything;
    // Linux refuses it rather than hiding a caller's mistake behind a working
    // call.
    if exit_signal > 31 {
        return Err(err::EINVAL);
    }
    // The dependency chain Linux enforces: a thread shares its creator's
    // signal handlers and address space, and a signal-handler table can only
    // be shared by processes that also share memory.
    if flags & crate::syscall::linux::nr::CLONE_THREAD != 0
        && (flags & crate::syscall::linux::nr::CLONE_SIGHAND == 0
            || flags & crate::syscall::linux::nr::CLONE_VM == 0)
    {
        return Err(err::EINVAL);
    }
    if flags & crate::syscall::linux::nr::CLONE_SIGHAND != 0
        && flags & crate::syscall::linux::nr::CLONE_VM == 0
    {
        return Err(err::EINVAL);
    }
    // A tid must land somewhere; a flag that asks for the write without a
    // place to put it is refused rather than ignored.
    if flags & crate::syscall::linux::nr::CLONE_PARENT_SETTID != 0 && parent_tid == 0 {
        return Err(err::EINVAL);
    }
    if flags
        & (crate::syscall::linux::nr::CLONE_CHILD_SETTID
            | crate::syscall::linux::nr::CLONE_CHILD_CLEARTID)
        != 0
        && child_tid == 0
    {
        return Err(err::EINVAL);
    }
    // Both tid pointers, when present, must be writable in the caller.
    if flags & crate::syscall::linux::nr::CLONE_PARENT_SETTID != 0
        && !buffer_ok(parent_tid, 4, true, true)
    {
        return Err(err::EFAULT);
    }
    if flags
        & (crate::syscall::linux::nr::CLONE_CHILD_SETTID
            | crate::syscall::linux::nr::CLONE_CHILD_CLEARTID)
        != 0
        && !buffer_ok(child_tid, 4, true, true)
    {
        return Err(err::EFAULT);
    }
    Ok((exit_signal, flags))
}

// ---------------------------------------------------------------------------
// clone3(2): the argument struct
// ---------------------------------------------------------------------------

/// The three sizes `struct clone_args` has had, as the uapi defines them:
/// `VER0` is the eight-word prefix, `VER1` adds `set_tid`/`set_tid_size`, and
/// `VER2` adds `cgroup`. A caller's `size` says how much of it it wrote, and the
/// split is Linux's `copy_struct_from_user`: a `size` below `VER0` is `EINVAL`
/// ("that is not a `clone_args` at all"), the words between the caller's `size`
/// and `VER2` read as zero, and a `size` past `VER2` is allowed only while every
/// byte past `VER2` is zero - otherwise `E2BIG` ("your struct has fields this
/// kernel has never heard of"). Measured on Linux 7.2.11
/// (the probe_clone3.c/probe_clone3c.c/probe_clone3d.c probes): sizes 64..=128 with a zero tail start a
/// child, `size = 8` is `EINVAL`, and a nonzero byte at 100 is `E2BIG`.
pub const CLONE_ARGS_SIZE_VER0: usize = 64;
pub const CLONE_ARGS_SIZE_VER1: usize = 80;
pub const CLONE_ARGS_SIZE_VER2: usize = 88;

/// `struct clone_args`: eleven `__aligned_u64`s in the uapi's order. The handler
/// that read them assembles one; [`clone3_verdict`] is a pure function of it, so
/// every rule below is a host test rather than a boot.
#[derive(Clone, Copy, Default, PartialEq, Eq, Debug)]
pub struct CloneArgs {
    pub flags: u64,
    pub pidfd: u64,
    pub child_tid: u64,
    pub parent_tid: u64,
    pub exit_signal: u64,
    pub stack: u64,
    pub stack_size: u64,
    pub tls: u64,
    pub set_tid: u64,
    pub set_tid_size: u64,
    pub cgroup: u64,
}

impl CloneArgs {
    /// The eleven words out of the struct's own bytes, little-endian. Both
    /// machines are little-endian, and the uapi's `__aligned_u64` means the
    /// caller's padding is a word rather than a byte, so this is the whole
    /// decoding story.
    pub fn from_bytes(bytes: &[u8; CLONE_ARGS_SIZE_VER2]) -> CloneArgs {
        let word = |at: usize| u64::from_le_bytes(bytes[at..at + 8].try_into().unwrap());
        CloneArgs {
            flags: word(0),
            pidfd: word(8),
            child_tid: word(16),
            parent_tid: word(24),
            exit_signal: word(32),
            stack: word(40),
            stack_size: word(48),
            tls: word(56),
            set_tid: word(64),
            set_tid_size: word(72),
            cgroup: word(80),
        }
    }
}

/// How much of the argument struct a caller's `size` asks the kernel to read:
/// `min(size, VER2)` bytes, or `EINVAL` for a `size` too small to be a
/// `clone_args` at all. The `EINVAL` comes *before* the pointer is looked at,
/// measured (`docs/notes/probes/probe_clone3g.c`: a bogus pointer with `size = 8` is
/// `EINVAL`, with `size = 64` it is `EFAULT`).
pub fn clone3_read_len(size: usize) -> Result<usize, isize> {
    if size < CLONE_ARGS_SIZE_VER0 {
        return Err(err::EINVAL);
    }
    Ok(size.min(CLONE_ARGS_SIZE_VER2))
}

/// The bytes past `VER2`, which a caller with a larger `size` must have left
/// zero: `true` when it did, `false` when one of them carries a field this
/// kernel has never heard of (`E2BIG`). `byte(at)` reads the caller's byte at
/// an offset from `VER2`.
pub fn clone3_tail_is_zero(size: usize, byte: impl Fn(usize) -> u8) -> bool {
    size <= CLONE_ARGS_SIZE_VER2 || (CLONE_ARGS_SIZE_VER2..size).all(|at| byte(at) == 0)
}

/// What a `clone_args` asks for, once every rule Linux checks has passed. The
/// handler turns this into a [`crate::sched::CloneRequest`], computes the child
/// stack and, when `CLONE_PIDFD` is set, writes a descriptor at `pidfd`.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct Clone3Plan {
    /// The flag word, minus nothing: `clone3` carries its exit signal in a field
    /// of its own, so unlike `clone(2)` there is no low byte to split off.
    pub flags: usize,
    pub exit_signal: u8,
    /// Where the child's stack pointer starts, or `0` to inherit the caller's -
    /// `clone3`'s own rule, which is *not* `clone(2)`'s: the struct's `stack` is
    /// the **base** of the new stack and the kernel adds `stack_size` to it
    /// (measured, and the mistake a first probe made by passing the top).
    pub child_stack: usize,
    /// Where the child's tid is written in the *caller's* memory, when
    /// `CLONE_PARENT_SETTID` is set. Unlike `clone(2)`, `clone3` does not
    /// require it, and a write that faults is ignored rather than reported.
    pub parent_tid: usize,
    pub child_tid: usize,
    pub tls: usize,
    /// The user address the new pidfd goes to, when `CLONE_PIDFD` is set.
    pub pidfd: usize,
    /// The descriptor naming the group the child is to be born in, when
    /// `CLONE_INTO_CGROUP` is set. Resolving it needs the caller's file table,
    /// which is the *handler's* (and only the machine's), so the word travels
    /// here and the handler answers what it names.
    pub cgroup: usize,
}

/// Decide what a `clone3` argument struct asks for, before anything is created.
///
/// The measurements behind each rule are the probe_clone3.c/probe_clone3b.c/probe_clone3c.c/probe_clone3d.c/probe_clone3e.c/probe_clone3f.c/probe_clone3g.c probes
/// on Linux 7.2.11, one call per case:
///
/// * `CLONE_CHILD_SETTID` **is** a `clone3` flag, and unlike `clone(2)` it needs
///   no pointer: with a real `child_tid`, with none, and beside `CLONE_VM` it
///   starts a child (measured). The bit Linux does reject here is
///   **`CLONE_DETACHED`** (`0x00400000`), which `clone(2)` still accepts as its
///   historical no-op - so it stays *known* to this kernel's vocabulary and is
///   refused by *this* door, `EINVAL`, which is why the mask below leaves it out
///   while `validate_clone_flags` keeps it. (The first draft of this rule said
///   the opposite and for the wrong bit: the C probe's `CLONE_CHILD_SETTID` was
///   spelled `0x400000`, so it measured `CLONE_DETACHED`'s answer under the
///   other flag's name - caught by the pin's own host run.)
/// * `CLONE_SIGHAND` without `CLONE_VM`, and `CLONE_THREAD` without both, are
///   `EINVAL` - `clone`'s own dependency chain, because a handler table cannot
///   be shared by tasks that do not share memory.
/// * `CLONE_PIDFD` with `pidfd = 0` is `EFAULT` (the write is what fails). With
///   `CLONE_PARENT_SETTID` beside it the two writes may not share a destination:
///   `pidfd == parent_tid` is `EINVAL`, and different destinations (a zero
///   `parent_tid` among them) are served - measured, and the reason the first
///   draft's unconditional refusal was wrong.
/// * `CLONE_INTO_CGROUP` **is** served, and it is the one bit whose answer is
///   not in this file alone: the flag says the child is born in the group a
///   descriptor names, so the *handler* resolves the descriptor (the caller's
///   file table is there) and answers `EBADF`/`ENOENT`/`EACCES` for it -
///   [`crate::vfs::cgroupfs::clone_target`] carries the measurement. The two
///   rules that are the flag word's are here: **beside `CLONE_THREAD` it is
///   `EOPNOTSUPP`** - a thread joins its group's cgroup, so there is no
///   target to choose (measured: both a different group and the caller's own
///   answer `EOPNOTSUPP`) - and the descriptor is looked at *after* every
///   field rule below, which is the measured order (a bad descriptor beside
///   `exit_signal` 99 is `EINVAL`, not `EBADF`).
/// * `CLONE_CLEAR_SIGHAND` resets the child's handler table to `SIG_DFL`,
///   where the same child without it inherits the parent's dispositions -
///   Linux's `copy_sig` rule, measured on a current host
///   (`docs/notes/probes/probe_sig_inherit.c`, Linux 7.2.11): a `SIGUSR1` handler
///   installed before the call ran in the plain child and read back `SIG_DFL`
///   with this bit. It is `EINVAL` beside `CLONE_SIGHAND` (Linux's own pair
///   rule, measured in the same probe), which also refuses it beside
///   `CLONE_THREAD`, whose dependency chain needs `CLONE_SIGHAND`.
/// * `set_tid`/`set_tid_size` must be both set or both zero. One set alone, or
///   a size above one, is `EINVAL`; a single well-formed entry needs the child
///   to land in a **new** pid namespace, so it is `EINVAL` without `CLONE_NEWPID`
///   and `EOPNOTSUPP` with it - this kernel has no ordered `set_tid` support,
///   and saying so is the honest refusal rather than a silently ignored field.
/// * `exit_signal` above `SIGRTMAX` (64) is `EINVAL`; 0 and every number up to
///   64 start a child.
/// * `stack` and `stack_size` must both be set or both zero. When both are set
///   the child starts at `stack + stack_size`; when both are zero it inherits
///   the caller's stack pointer, which is how a fork-shaped `clone3` works.
/// * An unknown flag bit is `EINVAL`, this kernel's designed divergence from
///   Linux's "no check at all" (§6's clone-flag note); the bits this kernel
///   knows are `clone`'s vocabulary plus `CLONE_PIDFD`,
///   `CLONE_CLEAR_SIGHAND` and `CLONE_INTO_CGROUP`, minus `CLONE_DETACHED`.
pub fn clone3_verdict(args: &CloneArgs) -> Result<Clone3Plan, isize> {
    use crate::syscall::linux::nr as n;

    const KNOWN: usize = n::CLONE_VM
        | n::CLONE_FS
        | n::CLONE_FILES
        | n::CLONE_SIGHAND
        | n::CLONE_VFORK
        | n::CLONE_PARENT
        | n::CLONE_THREAD
        | n::CLONE_SYSVSEM
        | n::CLONE_SETTLS
        | n::CLONE_PARENT_SETTID
        | n::CLONE_CHILD_CLEARTID
        | n::CLONE_CHILD_SETTID
        | n::CLONE_UNTRACED
        | n::CLONE_PIDFD
        | n::CLONE_CLEAR_SIGHAND
        | n::CLONE_INTO_CGROUP
        | n::CLONE_NAMESPACES;

    let flags = args.flags as usize;
    // `CLONE_DETACHED` is `clone(2)`'s historical no-op and no part of this
    // door's vocabulary, so leaving it out of the mask above already answers
    // `EINVAL`; the unknown-bit check is the rule, and this is why.
    if flags & !KNOWN != 0 {
        return Err(err::EINVAL);
    }
    if flags & n::CLONE_SIGHAND != 0 && flags & n::CLONE_VM == 0 {
        return Err(err::EINVAL);
    }
    if flags & n::CLONE_THREAD != 0 && (flags & n::CLONE_SIGHAND == 0 || flags & n::CLONE_VM == 0) {
        return Err(err::EINVAL);
    }
    // `CLONE_INTO_CGROUP` names a group for a *process*: a thread joins its
    // group's cgroup and cannot be given another one, which Linux answers
    // `EOPNOTSUPP` for - measured with a target that differs from the
    // caller's group and with one that does not, both refused
    // (`docs/notes/probes/probe_clone3_cgroup.c`, Linux 7.2.11). The descriptor
    // itself is resolved by the handler, after every field rule below.
    if flags & n::CLONE_INTO_CGROUP != 0 && flags & n::CLONE_THREAD != 0 {
        return Err(err::EOPNOTSUPP);
    }
    // Linux's `clone3` check: clearing the table and sharing it are opposite
    // requests. Measured on a current host: `CLEAR|SIGHAND` is `EINVAL`, with
    // `CLONE_VM` beside them or without (`docs/notes/probes/probe_sig_inherit.c`).
    if flags & n::CLONE_CLEAR_SIGHAND != 0 && flags & n::CLONE_SIGHAND != 0 {
        return Err(err::EINVAL);
    }
    if flags & n::CLONE_PIDFD != 0 {
        if args.pidfd == 0 {
            return Err(err::EFAULT);
        }
        // Two writes to one address is the request being impossible; two
        // *different* addresses are fine, which is what Linux checks.
        if flags & n::CLONE_PARENT_SETTID != 0 && args.pidfd == args.parent_tid {
            return Err(err::EINVAL);
        }
    }
    // The pair rule first, then what a well-formed one asks for.
    if (args.set_tid == 0) != (args.set_tid_size == 0) || args.set_tid_size > 1 {
        return Err(err::EINVAL);
    }
    if args.set_tid_size == 1 {
        return if flags & n::CLONE_NEWPID != 0 {
            Err(err::EOPNOTSUPP)
        } else {
            Err(err::EINVAL)
        };
    }
    if args.exit_signal > 64 {
        return Err(err::EINVAL);
    }
    let (stack, stack_size) = (args.stack as usize, args.stack_size as usize);
    if (stack == 0) != (stack_size == 0) {
        return Err(err::EINVAL);
    }
    Ok(Clone3Plan {
        flags,
        exit_signal: args.exit_signal as u8,
        child_stack: if stack == 0 {
            0
        } else {
            stack.wrapping_add(stack_size)
        },
        parent_tid: args.parent_tid as usize,
        child_tid: args.child_tid as usize,
        tls: args.tls as usize,
        pidfd: args.pidfd as usize,
        cgroup: args.cgroup as usize,
    })
}

// ---------------------------------------------------------------------------
// unshare(2): the flag word
// ---------------------------------------------------------------------------

/// Decide what `unshare(flags)` does to the caller, from its word, its
/// privilege and whether it has a sibling, before anything is touched.
///
/// The answer is the word the handler has to act on: the namespace bits it will
/// copy, plus `CLONE_FS`/`CLONE_FILES`, which it splits by copying the caller's
/// own slot. Answering with the *served* word is also what keeps the atomicity
/// below: a refusal happens before any step runs, and a bit that is nothing to
/// do is simply not in the answer rather than being acted on as a no-op.
///
/// The four refusals, in the order Linux decides them:
///
/// * A bit that is neither a namespace nor something `unshare` can split off is
///   `EINVAL`. An invalid bit outranks a namespace beside it - measured on this
///   host's kernel, `CLONE_PIDFD|CLONE_NEWNS` answers `EINVAL` and not the
///   namespace's `EPERM` - which is why the unknown-bit test comes first.
/// * A bit whose resource really *is* shared with a sibling is `EINVAL` too, and
///   Linux's `check_unshare_flags` decides this before any namespace work:
///   `CLONE_VM`, `CLONE_SIGHAND` and `CLONE_THREAD` cannot be split off the
///   caller alone while the group has another member (measured, 7.2.9: `0`
///   alone, `EINVAL` with a sibling). `CLONE_FS` and `CLONE_FILES` are *not*
///   among these - Linux serves them by copying the caller's slot, and so does
///   this.
/// * A namespace this kernel does not *serve* is `EOPNOTSUPP`, and nothing is
///   unshared. `EOPNOTSUPP` rather than `EPERM`, even for a caller that has the
///   privilege: this is not a permissions answer, it is "this machine has one of
///   those and no way to make a second", and a caller told `EPERM` would go
///   looking for a capability that does not help.
/// * A namespace that *is* served, asked for by a caller without
///   `CAP_SYS_ADMIN` - the gate Linux puts on every privileged kind - is
///   `EPERM`.
pub(crate) fn unshare_verdict(
    flags: usize,
    privileged: bool,
    has_siblings: bool,
) -> Result<usize, isize> {
    use crate::syscall::linux::nr as n;

    /// What `unshare` can split off from a *thread group*: the address space,
    /// the fs info, the descriptor table, the signal handlers, the group itself
    /// and the SysV semaphore undo list.
    ///
    /// Three of the six are split by working the caller's own slot and three are
    /// refused while a sibling exists - see the trio below. For a caller with no
    /// other thread to split from, Linux answers `0` for every one of them
    /// (measured, one child per flag: `CLONE_VM`, `CLONE_FS`, `CLONE_FILES`,
    /// `CLONE_SIGHAND`, `CLONE_THREAD` and `CLONE_SYSVSEM`), and this kernel
    /// serves `CLONE_FS` and `CLONE_FILES` on that answer.
    const SEPARABLE: usize = n::CLONE_VM
        | n::CLONE_FS
        | n::CLONE_FILES
        | n::CLONE_SIGHAND
        | n::CLONE_THREAD
        | n::CLONE_SYSVSEM;

    /// The namespace kinds this kernel can isolate observably. Seven now — the
    /// names, the mount table (`t-ns-mnt` holds MNT's "child differs *and* the
    /// parent does not"), the **numbers** (`t-ns-pid`, which holds the same
    /// pair for a pid: the child's `getpid` is 1 and `/proc/1` is that child,
    /// while the parent's number is unchanged), the **wire** (`t-ns-net`), the
    /// **clocks** (`t-ns-time`, where the pair is the caller's own reading
    /// unmoved and its child's reading offset), the **ids** (`t-ns-user`,
    /// where the pair is the caller's `getuid` reading the overflow id in a fresh
    /// empty namespace and the id it mapped once the table is written) and the
    /// **IPC objects** (`t-ns-ipc`: a queue made before the call is invisible
    /// inside and its number answers `EINVAL`, while a private one made inside is
    /// invisible outside). The build order and the reason for it are the plan's
    /// §6.3; IPC is the seventh rung. The **cgroup** rung is the eighth: the
    /// view-root becomes the group the caller is in, and
    /// `/proc/<pid>/cgroup` renders the path from *there* (`t-ns-cgroup`).
    ///
    /// NET is in the word but has no `EOPNOTSUPP` left to carry: the caller
    /// asks for a fresh namespace here and [`handle_unshare`] mints one.
    const SERVED: usize = n::CLONE_NEWUTS
        | n::CLONE_NEWNS
        | n::CLONE_NEWPID
        | n::CLONE_NEWNET
        | n::CLONE_NEWTIME
        | n::CLONE_NEWUSER
        | n::CLONE_NEWIPC
        | n::CLONE_NEWCGROUP;

    // `CAP_SYS_ADMIN` is the gate on every privileged namespace kind, asked
    // of the caller's *effective capability set* — the question the credential
    // model exists to answer, not the crude `euid == 0` it replaced (a caller
    // that has dropped the capability is refused like Linux's, whatever its
    // identity says).
    if flags & !(n::CLONE_NAMESPACES | SEPARABLE) != 0 {
        return Err(err::EINVAL);
    }
    // The three a *sibling* makes impossible, and Linux's `check_unshare_flags`
    // runs before any of the namespace work below: with a thread in the group
    // the address space or the handler table is really shared, so "unshare it
    // for me alone" is `EINVAL` rather than a flag to grant. Measured on a
    // current host (7.2.9), one child per flag, alone and with a live thread:
    // `CLONE_VM`, `CLONE_SIGHAND` and `CLONE_THREAD` are `0` alone and `EINVAL`
    // with a sibling, every time. The other three are served in both cases -
    // `CLONE_FS` and `CLONE_FILES` by copying the caller's slot, which is what
    // `unshare` is for.
    if has_siblings && flags & (n::CLONE_VM | n::CLONE_SIGHAND | n::CLONE_THREAD) != 0 {
        return Err(err::EINVAL);
    }
    let asked = flags & n::CLONE_NAMESPACES;
    // The privilege first, then what can be served — Linux's own order
    // (`check_unshare_flags` consults `ns_capable` before the kinds exist to
    // copy). A caller without `CAP_SYS_ADMIN` gets the permission answer for
    // *any* namespace word, even one this kernel would refuse on capability
    // grounds anyway; measuring it is what pinned the direction.
    //
    // **`CLONE_NEWUSER` is the one kind the gate does not cover**, and it is
    // measured: on this developer's Linux an *unprivileged* caller's
    // `unshare(CLONE_NEWUSER)` answers `0` (`probe-userns2.c`). Making a user
    // namespace does not need a capability because it *is* the grant - inside it
    // the caller holds the full set, which is the whole point of the kind. So the
    // capability is asked of the other kinds and of a word that carries one of
    // them alongside `NEWUSER`.
    let gated = asked & !n::CLONE_NEWUSER;
    if gated != 0 && !privileged {
        return Err(err::EPERM);
    }
    if asked & !SERVED != 0 {
        return Err(err::EOPNOTSUPP);
    }
    // What the handler has to act on: the namespace kinds it copies, and the two
    // thread-group resources it splits. The other four separable bits are
    // accepted and are nothing to do - `CLONE_VM`/`CLONE_SIGHAND`/`CLONE_THREAD`
    // only reach here with no sibling to split from, and there is no SysV
    // semaphore undo list here for `CLONE_SYSVSEM` to split.
    Ok(flags & (n::CLONE_NAMESPACES | n::CLONE_FS | n::CLONE_FILES))
}

// The clone-side namespace verdict lives in the `abi` **leaf** now —
// `crate::abi::clone_namespace_verdict` — because its reader is the scheduler
// (`sched::clone` decides before it creates anything), and a `sched → syscall`
// edge is exactly the V-* class Phase 11 keeps at zero. The words it consults
// (`CLONE_NEW*`) are defined there, so the rule has one home. There is no
// re-export here: the syscall layer's clone handler never consulted it (the
// scheduler answers for both `fork` and `clone`), and an import nothing reads
// is a warning on every bare-metal build.

// ---------------------------------------------------------------------------
// setns(2): the flag word
// ---------------------------------------------------------------------------

/// What `setns(fd, nstype)` makes of its second argument, given what the
/// descriptor named.
///
/// Three measured answers from one host (7.2.9), all `EINVAL` and all *before*
/// the capability is asked - the probe was an unprivileged caller whose call
/// with the *matching* bit was refused `EPERM` at the next step, which is what
/// fixes the order:
///
/// * a different namespace bit (`/proc/self/ns/mnt`'s descriptor with
///   `CLONE_NEWUTS`) answers `-22`, not `EPERM`;
/// * two bits at once (`CLONE_NEWNS|CLONE_NEWUTS`) answers `-22` for both a
///   mount and a UTS descriptor - the call joins one namespace, so a word
///   naming two is not a request it can honour;
/// * a word that is not a namespace bit at all (`0x10000000`) answers `-22`.
///
/// Zero is the one word that always passes: `setns(fd, 0)` means "whatever this
/// descriptor names", and what makes that safe is the descriptor's own kind,
/// which the caller here already has.
pub(crate) fn setns_verdict(
    kind: crate::vfs::ns::Kind,
    nstype: usize,
) -> Result<crate::vfs::ns::Kind, isize> {
    if nstype == 0 || nstype == kind.flag() {
        return Ok(kind);
    }
    Err(err::EINVAL)
}

// ---------------------------------------------------------------------------
// reboot(2): the magic cmd words
// ---------------------------------------------------------------------------

/// The `cmd` words of `reboot(2)`, Linux x86_64. They are magic numbers, not
/// flag bits, and each is its own sentence.
pub(super) const RB_DISABLE_CAD: usize = 0x0000_0000;
pub(super) const RB_ENABLE_CAD: usize = 0x89ab_cdef;
pub(super) const RB_AUTOBOOT: usize = 0x0123_4567;
pub(super) const RB_HALT_SYSTEM: usize = 0xcdef_0123;
pub(super) const RB_POWER_OFF: usize = 0x4321_fedc;

/// What a `reboot` cmd asks of the machine: a policy word to accept, a stop
/// word to end it with, or something no kernel should be told.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(crate) enum RebootCmd {
    /// ctrl-alt-del's disposition: recorded nowhere, answered with success.
    Policy,
    /// One of the three stop words: the machine goes down.
    Stop,
    Unknown,
}

pub(crate) fn reboot_classify(cmd: usize) -> RebootCmd {
    match cmd {
        RB_DISABLE_CAD | RB_ENABLE_CAD => RebootCmd::Policy,
        RB_AUTOBOOT | RB_HALT_SYSTEM | RB_POWER_OFF => RebootCmd::Stop,
        _ => RebootCmd::Unknown,
    }
}

/// The two words that have to come before `cmd`, as `reboot(2)` declares them:
/// `reboot(int magic, int magic2, int cmd, void *arg)`. The command word is
/// the **third** argument, not the first - a handler that classified `args[0]`
/// classified `LINUX_REBOOT_MAGIC1` and answered `EINVAL`, which is why
/// `poweroff -f` said "Invalid argument" and never ended the machine.
pub(super) const RB_MAGIC1: usize = 0xfee1_dead;
pub(super) const RB_MAGIC2: usize = 0x2812_1969;
/// The two older `magic2` values Linux still accepts, from before the
/// constants were renamed: `LINUX_REBOOT_MAGIC2A` and `LINUX_REBOOT_MAGIC2B`.
const RB_MAGIC2A: usize = 0x2011_2000;
const RB_MAGIC2B: usize = 0x0511_1996;

/// Read `reboot`'s arguments the way the man page orders them: the magic
/// words first, since a call that does not name them is refused before its
/// command is even looked at, then the command itself.
///
/// **Each word is read as the 32 bits Linux narrows it to.** Linux's entry
/// point is `reboot(int magic1, int magic2, unsigned int cmd, void *arg)`, and
/// those parameter types are the contract: on a 64-bit machine the trap hands
/// the kernel 64-bit registers and the kernel truncates each one before
/// comparing it. That is not a detail a caller can avoid having an opinion
/// about, because it is the *libc's* prototype that decides what lands in the
/// register - musl declares `reboot(int type)` and supplies the magics itself,
/// so every command word at or above `2^31` arrives **sign-extended**:
/// `0x89abcdef` reaches the kernel as `0xffffffff89abcdef`. Comparing the full
/// word read that extension as a different command, and the answer was `EINVAL`
/// where Linux serves it. Measured: `reboot(LINUX_REBOOT_CMD_CAD_ON)` answered
/// `EINVAL` on both machines while `CAD_OFF` (zero, which no extension changes)
/// was served - and `CAD_ON`, `ENABLE_CAD` and `HALT_SYSTEM` are three of the
/// five words, so busybox `init`'s shutdown half and `halt -f` were among the
/// callers being refused. `t-reboot-libc` is the pin.
///
/// `Ok(RebootCmd::Unknown)` is a call that named the magic and asked for
/// something no kernel knows: that is `EINVAL` too, and it is the one a
/// program sees when *it* passes a bad word rather than when we mislaid one.
pub(crate) fn reboot_command(args: [usize; crate::syscall::ARG_COUNT]) -> Result<RebootCmd, isize> {
    let (magic1, magic2, cmd) = (args[0] as u32, args[1] as u32, args[2] as u32);
    if magic1 != RB_MAGIC1 as u32 {
        return Err(err::EINVAL);
    }
    if magic2 != RB_MAGIC2 as u32 && magic2 != RB_MAGIC2A as u32 && magic2 != RB_MAGIC2B as u32 {
        return Err(err::EINVAL);
    }
    match reboot_classify(cmd as usize) {
        RebootCmd::Unknown => Err(err::EINVAL),
        other => Ok(other),
    }
}

// ---------------------------------------------------------------------------
// The timespec-carrying calls: one validation per man page
// ---------------------------------------------------------------------------

/// Linux's `KTIME_SEC_MAX`: the whole seconds `i64::MAX` nanoseconds can name
/// (about 292 years). `timespec64_valid`/`timeval_valid` refuse anything past
/// it, and so do the doors below - a larger second is not "a long wait", it is
/// an argument the kernel's own time type cannot hold.
const KTIME_SEC_MAX: i64 = i64::MAX / 1_000_000_000;

/// Linux's `timespec64_valid`: a non-negative second, no larger than
/// [`KTIME_SEC_MAX`], and a sub-second field in `[0, 1e9)`.
///
/// One rule for `nanosleep`, `clock_nanosleep`, `ppoll` and `timer_settime`,
/// because Linux has one (`timespec64_valid`). It lives here so no door can get
/// half of it: the second used to be read as `u64`, so a negative `tv_sec`
/// became ~2^64 seconds - an endless park instead of `EINVAL` (measured
/// 2026-10-27: `clock_nanosleep(-1 s)` slept until a signal).
fn timespec_valid(sec: i64, nsec: i64) -> bool {
    (0..=KTIME_SEC_MAX).contains(&sec) && (0..1_000_000_000).contains(&nsec)
}

/// Linux's `timeval_valid`: the same second rule, with a sub-second field in
/// microseconds.
fn timeval_valid(sec: i64, usec: i64) -> bool {
    (0..=KTIME_SEC_MAX).contains(&sec) && (0..1_000_000).contains(&usec)
}

/// The millisecond duration `nanosleep`'s `struct timespec` names, with the
/// man page's validation: `tv_nsec` must stay below a second. The sub-second
/// field truncates - a request that names no whole milliseconds is a request
/// to sleep no measurable time.
pub(crate) fn nanosleep_ms(sec: i64, nsec: i64) -> Result<u64, isize> {
    if !timespec_valid(sec, nsec) {
        return Err(err::EINVAL);
    }
    Ok((sec as u64)
        .saturating_mul(1000)
        .saturating_add((nsec as u64) / 1_000_000))
}

/// The millisecond duration a `ppoll` timeout names. `nsec` must stay below
/// a second, and the sub-second field rounds *up*: a caller that asked for
/// one nanosecond must not get a zero-millisecond wait, or a poll that
/// expects "at least until then" returns early.
pub(crate) fn ppoll_ms(sec: i64, nsec: i64) -> Result<u64, isize> {
    if !timespec_valid(sec, nsec) {
        return Err(err::EINVAL);
    }
    Ok((sec as u64)
        .saturating_mul(1000)
        .saturating_add((nsec as u64).div_ceil(1_000_000)))
}

/// The millisecond duration a `select`/`pselect6` timeout names. `timespec`
/// picks the shape: `pselect6` hands a `struct timespec` (nanoseconds),
/// `select` a `struct timeval` (microseconds).
///
/// The two shapes disagree about an out-of-unit sub-second field, and the
/// difference is measured rather than read off a man page (the  probe
/// `t2.c`, `t3.c`, `t6.c`, Linux 7.2.11):
///
/// * `pselect6` **refuses** `tv_nsec` outside `0..=999_999_999` - `EINVAL`,
///   as the man page says.
/// * `select` **folds** a `tv_usec` of a million or more into the seconds and
///   sleeps that long: `{0, 2_000_000}` parks for 2.002 s and `{0, 4_000_000}`
///   for 4.004 s. It is not an error, and there is no upper bound either - a
///   `tv_sec` of `LLONG_MAX` and a `tv_usec` of 1e18 are both accepted (each
///   interrupted by `alarm(1)` rather than refused).
/// * Both refuse a **negative** field with `EINVAL` - a `tv_sec` of -1 and a
///   `tv_usec` of -1 alike.
///
/// A duration past what a `u64` of milliseconds can hold is saturated rather
/// than wrapped: `LLONG_MAX` seconds is "longer than the machine will live",
/// and wrapping it would turn an eternity into an instant.
pub(crate) fn select_timeout_ms(sec: i64, frac: i64, timespec: bool) -> Result<u64, isize> {
    if sec < 0 || frac < 0 {
        return Err(err::EINVAL);
    }
    if timespec && frac > 999_999_999 {
        return Err(err::EINVAL);
    }
    // `select`'s over-unit microseconds become seconds; the remainder is what
    // the millisecond fold sees.
    let (sec, frac) = if timespec {
        (sec as u64, frac as u64)
    } else {
        (
            (sec as u64).saturating_add((frac as u64) / 1_000_000),
            (frac as u64) % 1_000_000,
        )
    };
    let unit = if timespec { 1_000_000 } else { 1_000 };
    Ok(sec.saturating_mul(1000).saturating_add(frac.div_ceil(unit)))
}

/// The `(value, interval)` milliseconds a `setitimer`'s `struct itimerval`
/// names, validated the way the man page words it: each `tv_usec` must stay
/// below a second's worth. A zero value is the "disarm" answer the caller
/// decides on, not an error.
pub(crate) fn itimerval_ms(
    vsec: i64,
    vusec: i64,
    isec: i64,
    iusec: i64,
) -> Result<(u64, u64), isize> {
    if !timeval_valid(vsec, vusec) || !timeval_valid(isec, iusec) {
        return Err(err::EINVAL);
    }
    let value_ms = (vsec as u64)
        .saturating_mul(1000)
        .saturating_add((vusec as u64).div_ceil(1000));
    let interval_ms = (isec as u64)
        .saturating_mul(1000)
        .saturating_add((iusec as u64).div_ceil(1000));
    Ok((value_ms, interval_ms))
}

/// One `struct timespec` of a `timer_settime`'s `struct itimerspec`, as a tick
/// count: validated the way Linux validates it and rounded *up*, so a timer
/// armed for "half a tick from now" fires one tick from now rather than
/// immediately - the same never-early rule the other timeout conversions here
/// keep.
///
/// A negative `tv_sec`, a `tv_nsec` outside `[0, 1e9)`, or a second past
/// [`KTIME_SEC_MAX`] is Linux's `EINVAL`; within the valid range the tick fold
/// saturates rather than wraps, so no accumulator can overflow.
pub(crate) fn timespec_ticks(sec: i64, nsec: i64, hz: u64) -> Result<u64, isize> {
    if !timespec_valid(sec, nsec) {
        return Err(err::EINVAL);
    }
    let ticks = (sec as u64).saturating_mul(hz);
    let nanos_per_tick = 1_000_000_000 / hz;
    Ok(ticks.saturating_add((nsec as u64).div_ceil(nanos_per_tick)))
}

// ---------------------------------------------------------------------------
// The waits a signal restarts: SA_RESTART's per-syscall set
// ---------------------------------------------------------------------------

/// Whether an interrupted call of number `nr` is one Linux runs again when the
/// signal that interrupted it was installed with `SA_RESTART`.
///
/// `SA_RESTART` is not one rule but two, and this is the half that is decided
/// per syscall rather than per disposition. Measured on Linux 7.2 (2026-10-01,
/// a terminal read interrupted by a 100 ms `SIGALRM` whose handler had
/// `SA_RESTART`, with the byte it was waiting for written at 400 ms):
///
/// | call | with `SA_RESTART` | so |
/// |---|---|---|
/// | `read(2)` on a terminal | the handler runs at 100 ms, the call returns the byte at 400 ms | restarted: the caller never sees `EINTR` |
/// | `poll(2)`, `nanosleep(2)`, `epoll_wait(2)` | `-1/EINTR` at 100 ms | never restarted, whatever the disposition says |
///
/// The never-restarted list is `signal(7)`'s and is the reason this is an
/// allow-list rather than "everything except those": a rewind re-executes the
/// call with the caller's original arguments, so a call that must not be run
/// twice - or one where a second run could not tell it was a second run - is
/// wrong to include even if it never returns `EINTR` today.
///
/// `ioctl(2)` is not one verdict but a verdict *per request*, so it stays out of
/// this list entirely and is decided instead by `ioctl_restartable` below - which
/// rewinds the requests whose Linux driver returns `-ERESTARTSYS` and lets the
/// rest answer `EINTR`, exactly as Linux does. `wait4(2)`/`waitid(2)` are
/// restartable on Linux (measured on 7.2.7: a caught non-`SA_RESTART` signal
/// ends the wait with `EINTR`, and `SA_RESTART` restarts it), and this kernel now
/// makes their child-event park interruptible (`block_until_on_interruptible`,
/// §2.5), so they are listed.
pub(crate) fn restartable(nr: u64) -> bool {
    use crate::syscall::linux::nr;
    matches!(
        nr,
        // The read and write families, which is where the measurement above
        // came from: every one of them ends a wait with `EINTR` here.
        nr::READ
            | nr::WRITE
            | nr::PREAD64
            | nr::PWRITE64
            | nr::READV
            | nr::WRITEV
            | nr::PREADV
            | nr::PWRITEV
            | nr::PREADV2
            | nr::PWRITEV2
            // The socket families. Linux's one exception - a socket with
            // `SO_RCVTIMEO`/`SO_SNDTIMEO` set is never restarted - cannot
            // arise, because neither option changes a wait here.
            | nr::ACCEPT
            | nr::ACCEPT4
            | nr::CONNECT
            | nr::SENDTO
            | nr::RECVFROM
            | nr::SENDMSG
            | nr::RECVMSG
            | nr::SENDMMSG
            | nr::RECVMMSG
            // The two locking families and the futex: all three are waits a
            // signal ends, and all three are idempotent to re-issue.
            | nr::FUTEX
            | nr::FCNTL
            | nr::FLOCK
            // `wait4`/`waitid`: a catchable signal now ends the child-event park
            // with `EINTR` (§2.5), and Linux restarts both on `SA_RESTART` - measured.
            | nr::WAIT4
            | nr::WAITID
    )
}

/// Whether an interrupted `ioctl(2)` of this exact request word is one Linux
/// runs again when the signal that ended it was installed with `SA_RESTART`.
///
/// `restartable` decides per syscall number, and `ioctl` is the one call whose
/// verdict is per *request*: the driver's own return code is what decides, and
/// `-ERESTARTSYS` - the errno the syscall layer rewinds on `SA_RESTART` and
/// turns into `EINTR` otherwise - is what makes a request restartable. Most
/// requests are not; the ones here are the two DRM sync-object waits, whose
/// Linux driver (`drm_syncobj.c`) parks on the fence and returns
/// `-ERESTARTSYS` when a signal ends the wait. This kernel's own
/// park already answers `EINTR` for exactly these two (`syncobj_park` returns
/// `-4` on an interrupted wait and every other blocking request is
/// fatal-only), so the rewind decision reduces to naming the same two requests.
///
/// The two are `_IOW`-shaped words with the family byte `'d'` at bits 8..15 and
/// the command number in the low byte: `DRM_IOCTL_SYNCOBJ_WAIT` is `0xc3` and
/// `DRM_IOCTL_SYNCOBJ_TIMELINE_WAIT` is `0xca` (their constants in
/// `src/drivers/drm/`). The test is the same `_IOC` family filter
/// `family_nr` applies - magic byte and command only, never the direction or
/// size bits, which no restartability rule looks at.
pub(crate) fn ioctl_restartable(request: u32) -> bool {
    (request >> 8) & 0xff == b'd' as u32 && matches!(request & 0xff, 0xc3 | 0xca)
}

// ---------------------------------------------------------------------------
// prctl(2): the option this kernel models
// ---------------------------------------------------------------------------

/// Install one `SECCOMP_MODE_FILTER` program on the calling thread.
///
/// One implementation for the two doors Linux puts on the same operation -
/// `prctl(PR_SET_SECCOMP, SECCOMP_MODE_FILTER)` here and `seccomp(2)`'s
/// `SECCOMP_SET_MODE_FILTER` in `posix` - because a caller must not be able to
/// reach a different set of checks through each. It lives on this side of the
/// gate because `posix` is compiled only for the machine while this is compiled
/// for both, and the install path is exactly what a host test can argue with:
/// the validation is arithmetic over the caller's bytes.
///
/// The program is copied out of the caller's address space and validated *in
/// full* before anything is stored: a filter that was half-installed would be
/// worse than one that was refused, because by then the thread has been told it
/// is confined.
pub(super) fn install_seccomp_filter(prog_ptr: usize, flags: usize, from_user: bool) -> isize {
    // No flag is supported. `SECCOMP_FILTER_FLAG_TSYNC` would have to hand the
    // filter to every thread of the group - a decision about `clone` this
    // kernel has not made - and an unknown flag must be *refused* rather than
    // ignored: a caller that asked for one and did not get it believes
    // something about its own threads that is not true.
    if flags != 0 {
        return err::EINVAL;
    }
    // Linux lets a privileged caller install a filter, or anyone who has first
    // given up the right to gain privileges (`PR_SET_NO_NEW_PRIVS`) - and the
    // *confinement* is what makes the second safe: a filter a caller can walk
    // out of by exec'ing a setuid program would not be one. Both halves are
    // measured: a non-root caller without the flag is `EACCES` (the answer this
    // door gave for every non-root caller before the flag existed), and with it
    // the same call installs the filter (`t-seccomp` walks the pair from a
    // dropped child). A host build has no identities to ask and its harness is
    // root by construction - the same reason `current_owner` answers root there.
    #[cfg(target_os = "none")]
    if crate::sched::current_identity().ruid != 0 && !crate::sched::current_no_new_privs() {
        return err::EACCES;
    }
    // `struct sock_fprog`: a `u16` length, two bytes of padding, then the
    // pointer to the instructions.
    const PROG_BYTES: usize = 16;
    // The null check is not redundant with `buffer_ok`: this kernel's version
    // validates the range against the caller's own mappings, so address zero
    // fails it - but a host build has no mappings to ask and answers "fine" to
    // everything, and a program that then *read* address zero would fault the
    // harness. Every user-pointer reader here spells the guard out for exactly
    // that reason.
    if prog_ptr == 0 || !buffer_ok(prog_ptr, PROG_BYTES, false, from_user) {
        return err::EFAULT;
    }
    let len = unsafe { (prog_ptr as *const u16).read_unaligned() } as usize;
    let insns = unsafe { ((prog_ptr + 8) as *const u64).read_unaligned() } as usize;
    let Some(bytes) = len.checked_mul(8) else {
        return err::EINVAL;
    };
    if insns == 0 || !buffer_ok(insns, bytes, false, from_user) {
        return err::EFAULT;
    }
    // Safety: the range was just checked against the caller's own mappings, so
    // the bytes are readable - and they are read once, here, rather than
    // re-read per syscall on the fast path the filter then runs on.
    let raw = unsafe { core::slice::from_raw_parts(insns as *const u8, bytes) };
    match crate::seccomp::Program::parse(raw) {
        Ok(program) => {
            crate::sched::set_seccomp_filter(program);
            0
        }
        // Every way a program can be wrong is `EINVAL` - Linux's answer for a
        // malformed filter, and the one errno a caller cannot read as
        // "installed".
        Err(_) => err::EINVAL,
    }
}

/// `prctl(option, ...)` — the miscellaneous process-control call.
///
/// The name pair is what userland actually exercises here, and it round-trips:
/// `PR_SET_NAME` (15) stores the caller's bytes in the group's `comm` slot and
/// `PR_GET_NAME` (16) hands them back — or, when no one has set one, the image
/// basename `comm_of` derives, which is what Linux reports too. The seccomp
/// pair answers and latches what `seccomp(2)` does. Every other option - the
/// privilege, dump-core and endianness flags, the capability bounding set - is
/// refused with `EINVAL`, exactly as Linux's `prctl` default arm (kernel/sys.c):
/// an option this kernel does not model is not silently reported as done. An
/// option is accepted only once MPOS backs it with real state, never with an
/// empty `0` (§4.2). The gate that boots the whole initramfs is the evidence
/// that no running program relies on one of these being a silent no-op.
pub(crate) fn handle_prctl(args: [usize; crate::syscall::ARG_COUNT]) -> isize {
    const PR_SET_NAME: usize = 15;
    const PR_GET_SECCOMP: usize = 21;
    const PR_SET_SECCOMP: usize = 22;
    const PR_GET_NAME: usize = 16;
    // The dumpable flag and the two capability options whose state lives in
    // `crate::cred`. Unlike the options below, these are backed by real state
    // that something *reads*: `ptrace_may_access` asks the dumpable flag, and
    // `execve` re-derives the sets from the bounding one - which is what makes
    // them honest rather than a stored value nothing consults.
    // The parent-death signal pair. `PR_SET_PDEATHSIG` is 1 and the getter 2,
    // and unlike the boundary pairs below the *signal* word is the whole
    // argument: measured on a current host, 0 clears it, anything up to `_NSIG`
    // (64) is accepted - `SIGKILL` and `SIGSTOP` included, so nothing filters
    // them - and -1 or 100 are `EINVAL` with the previous value kept.
    // `PR_GET_PDEATHSIG` writes the number through the pointer and answers
    // `EFAULT` for a null one.
    /// `PR_SET_VMA`: a compound option whose second word is the sub-operation,
    /// and `PR_SET_VMA_ANON_NAME` the only one that exists. The number is the
    /// four-character word `'SVMA'` read as an `int`, which is why it looks
    /// nothing like the rest of the table.
    const PR_SET_VMA: usize = 0x5356_4d41;
    const PR_SET_VMA_ANON_NAME: usize = 0;
    /// `ANON_VMA_NAME_MAX_LEN`: a name of this length or longer is `EINVAL`
    /// (measured: 80 characters refused, 79 accepted), which is why the loop
    /// below reads at most this many bytes and refuses when none of them is NUL.
    const ANON_NAME_MAX: usize = 80;
    // The child-subreaper pair: whether this *process* adopts an orphaned
    // descendant instead of letting init have it. Measured on a current host:
    // the setter takes any `int` and stores a boolean (`7` reads back as `1`),
    // the getter writes an `int` through the pointer (`EFAULT` for a null one),
    // and the flag is **not inherited by `fork`** but is kept across `exec`.
    /// `PR_SET_NO_NEW_PRIVS`: the one-way promise that this task will not gain
    /// privileges through `execve`, and (the half this kernel reads) that it may
    /// install a seccomp filter without `CAP_SYS_ADMIN`. Measured: the setter
    /// takes exactly `(1, 0, 0, 0)`; `2`, a non-zero later argument and a
    /// clearing `0` are all `EINVAL`. The getter answers the flag as its return
    /// value and refuses a call whose unused arguments are not zero.
    /// `PR_GET_TID_ADDRESS`: where `clone(CLONE_CHILD_CLEARTID)`'s word lives.
    /// Measured: the address arrives through the pointer (a `clone` child reads
    /// back exactly the `child_tid` its creator passed), a pointer that cannot be
    /// written is `EFAULT`, and any argument past the second is ignored.
    const PR_GET_TID_ADDRESS: usize = 40;
    const PR_SET_NO_NEW_PRIVS: usize = 38;
    const PR_GET_NO_NEW_PRIVS: usize = 39;
    const PR_SET_CHILD_SUBREAPER: usize = 36;
    const PR_GET_CHILD_SUBREAPER: usize = 37;
    const PR_SET_PDEATHSIG: usize = 1;
    const PR_GET_PDEATHSIG: usize = 2;
    /// `_NSIG`: the highest signal number Linux's `valid_signal` accepts.
    const NSIG: usize = 64;
    const PR_SET_DUMPABLE: usize = 4;
    const PR_GET_DUMPABLE: usize = 3;
    const PR_SET_KEEPCAPS: usize = 8;
    // Linux's `PR_GET_KEEPCAPS` is 7, not 9: `linux/prctl.h` puts `PR_GET_FPEMU`
    // at 9, and on this machine 9 is not an option anyone serves. The pair used
    // to be written down as 8/9 - the shape a reader expects from "the getter is
    // the setter plus one" - and the no-std suite had the same 9 in `lin.rs`, so
    // the two agreed on a number no Linux program sends. A caller using the real
    // `PR_GET_KEEPCAPS` was refused `EINVAL`. `rustix::thread::get_keep_capabilities`
    // sends 7 and is what the migrated test now reaches for.
    const PR_GET_KEEPCAPS: usize = 7;
    const PR_CAPBSET_READ: usize = 23;
    const PR_CAPBSET_DROP: usize = 24;
    // `TASK_COMM_LEN`: the fixed slot both name options speak of.
    const NAME_LEN: usize = 16;
    const SECCOMP_MODE_STRICT: usize = 1;
    const SECCOMP_MODE_FILTER: usize = 2;
    match args[0] {
        // Linux reads at most `TASK_COMM_LEN` bytes of the caller's string,
        // stores what fits and forces the last byte to NUL: a name that runs the
        // full sixteen without a terminator is *truncated and accepted*, not
        // refused (measured: sixteen `'a'` with a non-NUL seventeenth answers `0`,
        // and `PR_GET_NAME` then reads back fifteen characters). The arm used to
        // answer `EFAULT` there, which sends a program that named itself sixteen
        // bytes long down a fallback it would not take on Linux. A name that ends
        // inside the slot is unaffected: the copy stops at its NUL and the tail
        // stays zero.
        PR_SET_NAME => {
            let buf = args[1];
            if buf == 0 || !buffer_ok(buf, 1, false, true) {
                return err::EFAULT;
            }
            let mut name = [0u8; NAME_LEN];
            let mut i = 0;
            while i < NAME_LEN {
                // Revalidate only at a page crossing: within one page the first
                // validated byte stands for all of them, exactly as the path
                // reader assumes, and a contiguous scan reaches every boundary
                // address on its way in. A name whose bytes run off the mapping
                // faults there instead of reading unbacked memory.
                if (buf + i) & 0xfff == 0 && !buffer_ok(buf + i, 1, false, true) {
                    return err::EFAULT;
                }
                let byte = unsafe { ((buf + i) as *const u8).read_unaligned() };
                if byte == 0 {
                    break;
                }
                name[i] = byte;
                i += 1;
            }
            // Whether the loop ended at a NUL or at the slot's edge, the last
            // byte is forced to zero: that is the truncation, and it is why no
            // length bookkeeping is needed below.
            name[NAME_LEN - 1] = 0;
            crate::sched::set_current_comm(&name);
            0
        }
        PR_GET_NAME => {
            let buf = args[1];
            if buf == 0 || !buffer_ok(buf, NAME_LEN, true, true) {
                return err::EFAULT;
            }
            // The group's `comm` verbatim: the `PR_SET_NAME` bytes if one was
            // set, else the derived basename — the name Linux reads back, not
            // the sixteen zeroes that used to stand for "we have no name".
            let name = crate::sched::current_comm_bytes();
            unsafe { core::ptr::copy_nonoverlapping(name.as_ptr(), buf as *mut u8, NAME_LEN) };
            0
        }
        // The seccomp pair is the older spelling of what the `seccomp(2)`
        // syscall does. `PR_GET_SECCOMP` answers 0 while unconfined, 1
        // (`SECCOMP_MODE_STRICT`) once latched and 2 (`SECCOMP_MODE_FILTER`)
        // once a program is installed - and a thread cannot be in both at
        // once, because strict mode would have killed the `prctl` that tried
        // to add a filter.
        PR_GET_SECCOMP => {
            if crate::sched::has_seccomp_filter() {
                2
            } else {
                crate::sched::current_is_seccomp_strict() as isize
            }
        }
        PR_SET_SECCOMP => match args[1] {
            SECCOMP_MODE_STRICT => {
                crate::sched::set_seccomp_strict();
                0
            }
            // The same operation `seccomp(2)` performs, through the other
            // door: it takes no flags here, because the legacy spelling has
            // nowhere to put them.
            SECCOMP_MODE_FILTER => install_seccomp_filter(args[2], 0, true),
            _ => err::EINVAL,
        },
        // The dumpable flag: whether a stranger may inspect this process's
        // memory. `PTRACE_ATTACH` and `process_vm_readv`/`writev` consult it
        // through `crate::cred::ptrace_may_access`, so setting it here changes
        // what those calls will do - which is the difference between this
        // option and the ones the catch-all below still refuses.
        //
        // Measured: Linux accepts only 0 (`SUID_DUMP_DISABLE`) and 1
        // (`SUID_DUMP_USER`). 2 is the kernel's own `SUID_DUMP_ROOT` and is
        // *not* settable through this door - 2, 3 and -1 are all `EINVAL`.
        PR_SET_DUMPABLE => match args[1] {
            0 | 1 => {
                let value = args[1] as u8;
                crate::sched::with_current_credentials(|c| c.dumpable = value);
                0
            }
            _ => err::EINVAL,
        },
        PR_GET_DUMPABLE => crate::sched::current_credentials().dumpable as isize,
        // `PR_SET_VMA` names an anonymous mapping - what Mesa and Chrome tag
        // their arenas with, and the last prctl option this kernel had state
        // for. Measured whole on a current host
        // (`docs/notes/probes/probe_vma_name.c`): a sub-operation other than
        // `PR_SET_VMA_ANON_NAME` and a misaligned start are `EINVAL`; `len == 0`
        // is accepted and does nothing; a range nothing is mapped in is
        // **`ENOMEM`**; a range a *file* mapping sits in is **`EBADF`**; a name
        // of 80 bytes or more is `EINVAL`; a null or empty name is accepted (an
        // empty one prints as `[anon:]`), and a null *pointer* clears the name.
        PR_SET_VMA => {
            if args[1] != PR_SET_VMA_ANON_NAME {
                return err::EINVAL;
            }
            let start = args[2];
            let len = args[3];
            if start & 0xfff != 0 {
                return err::EINVAL;
            }
            if len == 0 {
                return 0;
            }
            let name = match args[4] {
                0 => None,
                bytes => {
                    let mut text = alloc::vec::Vec::new();
                    let mut i = 0;
                    let mut ended = false;
                    while i < ANON_NAME_MAX {
                        if (bytes + i) & 0xfff == 0 && !buffer_ok(bytes + i, 1, false, true) {
                            return err::EFAULT;
                        }
                        let byte = unsafe { ((bytes + i) as *const u8).read_unaligned() };
                        if byte == 0 {
                            ended = true;
                            break;
                        }
                        text.push(byte);
                        i += 1;
                    }
                    // No NUL inside the maximum: Linux's `strndup_user` refuses
                    // the string rather than truncating it.
                    if !ended {
                        return err::EINVAL;
                    }
                    match core::str::from_utf8(&text) {
                        Ok(text) => Some(alloc::sync::Arc::from(
                            alloc::format!("[anon:{text}]").as_str(),
                        )),
                        Err(_) => return err::EINVAL,
                    }
                }
            };
            match crate::sched::name_user_range(start, len, name) {
                Ok(()) => 0,
                Err(e) => e,
            }
        }
        PR_GET_TID_ADDRESS => {
            let buf = args[1];
            if buf == 0 || !buffer_ok(buf, core::mem::size_of::<usize>(), true, true) {
                return err::EFAULT;
            }
            unsafe { (buf as *mut usize).write_unaligned(crate::sched::current_tid_address()) };
            0
        }
        PR_SET_NO_NEW_PRIVS => {
            // Exactly one, and nothing beside it: Linux's own check, and the
            // reason `0` cannot clear the flag.
            if args[1] != 1 || args[2] != 0 || args[3] != 0 || args[4] != 0 {
                return err::EINVAL;
            }
            crate::sched::set_no_new_privs();
            0
        }
        PR_GET_NO_NEW_PRIVS => {
            if args[1] != 0 || args[2] != 0 || args[3] != 0 || args[4] != 0 {
                return err::EINVAL;
            }
            crate::sched::current_no_new_privs() as isize
        }
        PR_SET_CHILD_SUBREAPER => {
            crate::sched::set_child_subreaper(args[1] != 0);
            0
        }
        PR_GET_CHILD_SUBREAPER => {
            let buf = args[1];
            if buf == 0 || !buffer_ok(buf, 4, true, true) {
                return err::EFAULT;
            }
            unsafe {
                (buf as *mut u32).write_unaligned(crate::sched::current_child_subreaper() as u32)
            };
            0
        }
        PR_SET_PDEATHSIG => {
            if args[1] > NSIG {
                return err::EINVAL;
            }
            crate::sched::set_pdeathsig(args[1] as u32);
            0
        }
        PR_GET_PDEATHSIG => {
            let buf = args[1];
            if buf == 0 || !buffer_ok(buf, 4, true, true) {
                return err::EFAULT;
            }
            unsafe { (buf as *mut u32).write_unaligned(crate::sched::current_pdeathsig()) };
            0
        }
        // `KEEPCAPS`: whether a full uid drop keeps the *permitted* capability
        // set. Measured accepted values are 0 and 1; 2 is `EINVAL`. The bit is
        // read by `Credentials::on_identity_change`, so it is not a stored
        // no-op: dropping all three uids keeps the capabilities with it set and
        // clears them without it.
        PR_SET_KEEPCAPS => match args[1] {
            0 | 1 => {
                let on = args[1] != 0;
                crate::sched::with_current_credentials(|c| c.keepcaps = on);
                0
            }
            _ => err::EINVAL,
        },
        PR_GET_KEEPCAPS => crate::sched::current_credentials().keepcaps as isize,
        // The capability bounding set. Measured: `PR_CAPBSET_READ` answers 1 or
        // 0 for 0..=40 and `EINVAL` past that, and `PR_CAPBSET_DROP` asks the
        // capability *before* the range - an unprivileged `DROP(100)` is
        // `EPERM` while root's is `EINVAL`. `capbset_drop` keeps that order, so
        // the range is not checked here; the *read* has no capability to ask,
        // so its range check is local.
        PR_CAPBSET_READ => {
            if args[1] > crate::cred::CAP_LAST_CAP as usize {
                return err::EINVAL;
            }
            crate::sched::current_credentials().has_bounding(args[1] as u32) as isize
        }
        PR_CAPBSET_DROP => {
            match crate::sched::with_current_credentials(|c| c.capbset_drop(args[1] as u64)) {
                Ok(()) => 0,
                Err(crate::cred::CapErr::Perm) => err::EPERM,
                Err(crate::cred::CapErr::Invalid) => err::EINVAL,
            }
        }
        // Every option not named above is refused with `EINVAL`, exactly as
        // Linux's `prctl` `default:` arm (kernel/sys.c). Returning `0` here -
        // the old catch-all - was the §4.2 "success for a thing not done" this
        // batch exists to remove: a caller of `PR_SET_PDEATHSIG`,
        // `PR_SET_NO_NEW_PRIVS` and friends was told the kernel had done
        // something it had not. `EINVAL` sends it down the same fallback Linux
        // gives an option this kernel does not model; a specific option is only
        // accepted once MPOS backs it with real state (as the name, seccomp,
        // dumpable and bounding pairs above are), never with an empty success.
        _ => err::EINVAL,
    }
}

// ---------------------------------------------------------------------------
// umask(2): the creation mask
// ---------------------------------------------------------------------------

/// `umask(mask)` — set the creation mask, and report what it was.
///
/// The mask is the process's, not the machine's: it is inherited across
/// `fork` and preserved by `exec`, so a program that narrows its own must not
/// narrow what its neighbours may create. Only the low twelve bits are kept,
/// because those are the bits a mode has.
pub(crate) fn handle_umask(args: [usize; crate::syscall::ARG_COUNT]) -> isize {
    let old = crate::sched::current_umask();
    crate::sched::set_current_umask(args[0] as u32 & 0o777);
    old as isize
}

// ---------------------------------------------------------------------------
// getrandom(2)
// ---------------------------------------------------------------------------

/// `getrandom(buf, len, flags)` — fill `buf` with random bytes.
///
/// The same stream `/dev/urandom` reads from. `GRND_NONBLOCK`, `GRND_RANDOM`
/// and `GRND_AUTOCONF` are accepted and ignored: there is one generator, it is
/// always ready, and it never blocks - which is the behaviour all three flags
/// are asking about, so none of them can be violated. The flag *word*, though,
/// is a closed set: a bit outside the three Linux refuses with `EINVAL`
/// (measured on the host: `0x100` is rejected, and the flags are checked before
/// the zero-length short-circuit), and a caller that handed one here used a
/// spelling this kernel was never asked to honour. Silently filling the buffer
/// regardless of the flag word - which the old handler did, discarding `flags`
/// entirely - was a §4.2 accept-and-drop.
pub(crate) fn handle_getrandom(args: [usize; crate::syscall::ARG_COUNT], from_user: bool) -> isize {
    const GRND_NONBLOCK: usize = 0x1;
    const GRND_RANDOM: usize = 0x2;
    const GRND_AUTOCONF: usize = 0x4;
    const KNOWN: usize = GRND_NONBLOCK | GRND_RANDOM | GRND_AUTOCONF;
    let (buf, len, flags) = (args[0], args[1], args[2]);
    if flags & !KNOWN != 0 {
        return err::EINVAL;
    }
    if len == 0 {
        return 0;
    }
    if !buffer_ok(buf, len, true, from_user) {
        return err::EFAULT;
    }
    // Filled straight into the caller's buffer: a kernel buffer here would be
    // a heap allocation per call for a request that is usually 32 bytes.
    let out = unsafe { core::slice::from_raw_parts_mut(buf as *mut u8, len) };
    crate::rand::fill(out);
    len as isize
}

// ---------------------------------------------------------------------------
// The rlimit family: getrlimit(2) / setrlimit(2) / prlimit64(2)
// ---------------------------------------------------------------------------

/// `RLIM_NLIMITS`: the resource table's length. A number past it is
/// `EINVAL`, the errno Linux uses for one it has no row for.
// The resource-limit model lives in the `abi` leaf, so the scheduler's exec path
// can budget a task's rlimits without an edge up into this layer. Re-exported
// here because the `getrlimit`/`setrlimit` handlers and `rlimit_pair` below speak
// the same `Rlimit`/`RLIM_*` vocabulary, and one table beats two.
pub use mpos_abi::{
    RLIM_INFINITY, RLIM_NLIMITS, Rlimit, default_rlimits, rlimit_admit, rusage_maxrss,
};

/// The `(rlim_cur, rlim_max)` pair a resource reports. The numbers are the
/// defaults a static musl binary needs to start: an 8 MiB stack, a generous
/// descriptor ceiling, and infinity for the rest.
pub(crate) fn rlimit_pair(resource: usize) -> (u64, u64) {
    let r = default_rlimits()[resource.min(RLIM_NLIMITS - 1)];
    (r.cur, r.max)
}

/// The current process's stored limit for `resource`, as a `(cur, max)` pair.
/// On the kernel it comes from the task's own table; a host build has no
/// table, so it reads the startup defaults - which is what a test wants.
fn current_pair(resource: usize) -> (u64, u64) {
    #[cfg(target_os = "none")]
    if let Some(r) = crate::sched::current_rlimit(resource) {
        return (r.cur, r.max);
    }
    #[cfg(not(target_os = "none"))]
    let _ = resource;
    rlimit_pair(resource)
}

/// Write the `struct rlimit64 { rlim_cur, rlim_max }` pair into `out`.
fn rlimit_of(resource: usize, out: usize, from_user: bool) -> isize {
    if resource >= RLIM_NLIMITS {
        return err::EINVAL;
    }
    if out == 0 {
        return 0;
    }
    if !buffer_ok(out, 16, true, from_user) {
        return err::EFAULT;
    }
    let (cur, max) = current_pair(resource);
    unsafe {
        (out as *mut u64).write_unaligned(cur);
        ((out + 8) as *mut u64).write_unaligned(max);
    }
    0
}

/// Apply a new soft/hard pair to the current process's `resource`, or report
/// the errno Linux would. A host build has no table, so a set is a no-op.
fn set_current(resource: usize, cur: u64, max: u64) -> isize {
    #[cfg(target_os = "none")]
    {
        let is_root = crate::sched::current_owner().0 == 0;
        let new = Rlimit { cur, max };
        match crate::sched::set_current_rlimit(resource, new, is_root) {
            Ok(()) => 0,
            Err(e) => e,
        }
    }
    #[cfg(not(target_os = "none"))]
    {
        let _ = (resource, cur, max);
        0
    }
}

/// `prlimit64(pid, resource, new_limit, old_limit)` — get/set one limit of a
/// process. `pid` 0 (or the caller's own) acts on the current process with the
/// full rule; another pid can be read (its stored table) but not written here,
/// which answers a cross-process set with `EPERM` rather than pretending.
pub(crate) fn handle_prlimit64(args: [usize; crate::syscall::ARG_COUNT], from_user: bool) -> isize {
    let (pid, resource, new_ptr, old_ptr) = (args[0], args[1], args[2], args[3]);
    if resource >= RLIM_NLIMITS {
        return err::EINVAL;
    }
    if old_ptr != 0 && !buffer_ok(old_ptr, 16, true, from_user) {
        return err::EFAULT;
    }
    let new = if new_ptr != 0 {
        if !buffer_ok(new_ptr, 16, false, from_user) {
            return err::EFAULT;
        }
        Some((
            unsafe { (new_ptr as *const u64).read_unaligned() },
            unsafe { ((new_ptr + 8) as *const u64).read_unaligned() },
        ))
    } else {
        None
    };

    // The number is read in the caller's namespace, like every other pid this
    // kernel is handed: inside a namespace `getpid()` answers 1, so a caller
    // asking about *itself* - `get_robust_list(getpid(), ..)`,
    // `fgetaffinity(getpid(), ..)` - has to have that 1 resolved back to the
    // slot rather than compared against one.
    #[cfg(target_os = "none")]
    let is_self =
        pid == 0 || crate::sched::resolve_pid(pid as i64) == Some(crate::sched::current_tgid());
    // A host build has no processes, so every request is the current one.
    #[cfg(not(target_os = "none"))]
    let is_self = true;
    if !is_self {
        // Reading another process: the number is the caller's namespace's, and
        // it must name a task there before it can name a table. Resolving it is
        // the whole difference: `rlimits_of` takes a **slot**, and in the init
        // namespace a number and a slot are the same integer, so passing the
        // raw number looked right on every machine that never unshared and
        // answered about an unrelated task inside a namespace (`docs/notes/`
        // §6.91, `t-nsnumbers`: `prlimit64(2)` returned a stranger's
        // `1024/1048576` while the task named 2 had `123/456`).
        let table = crate::sched::resolve_pid(pid as i64).and_then(|id| rlimits_of_pid(id.0));
        let Some(table) = table else {
            return err::ESRCH;
        };
        if new.is_some() {
            return err::EPERM;
        }
        let r = table[resource];
        if old_ptr != 0 {
            unsafe {
                (old_ptr as *mut u64).write_unaligned(r.cur);
                ((old_ptr + 8) as *mut u64).write_unaligned(r.max);
            }
        }
        return 0;
    }
    if let Some((ncur, nmax)) = new {
        let code = set_current(resource, ncur, nmax);
        if code != 0 {
            return code;
        }
    }
    if old_ptr != 0 {
        let (cur, max) = current_pair(resource);
        unsafe {
            (old_ptr as *mut u64).write_unaligned(cur);
            ((old_ptr + 8) as *mut u64).write_unaligned(max);
        }
    }
    0
}

/// Look up another process's stored table (a host build has none).
fn rlimits_of_pid(pid: usize) -> Option<[Rlimit; RLIM_NLIMITS]> {
    #[cfg(target_os = "none")]
    {
        crate::sched::rlimits_of(pid)
    }
    #[cfg(not(target_os = "none"))]
    {
        let _ = pid;
        None
    }
}

/// `getrlimit(resource, rlim)` — read one resource limit.
pub(crate) fn handle_getrlimit(args: [usize; crate::syscall::ARG_COUNT], from_user: bool) -> isize {
    rlimit_of(args[0], args[1], from_user)
}

/// `setrlimit(resource, rlim)` — set one resource limit on the current
/// process. Out-of-range is `EINVAL`, an unwritable pointer `EFAULT`, and a
/// change the caller's privilege will not allow is `EPERM`.
pub(crate) fn handle_setrlimit(args: [usize; crate::syscall::ARG_COUNT], from_user: bool) -> isize {
    let (resource, rlim) = (args[0], args[1]);
    if resource >= RLIM_NLIMITS {
        return err::EINVAL;
    }
    if rlim == 0 {
        return err::EFAULT;
    }
    if !buffer_ok(rlim, 16, false, from_user) {
        return err::EFAULT;
    }
    let cur = unsafe { (rlim as *const u64).read_unaligned() };
    let max = unsafe { ((rlim + 8) as *const u64).read_unaligned() };
    set_current(resource, cur, max)
}

// ---------------------------------------------------------------------------
// sched_setaffinity(2) / sched_getaffinity(2)
// ---------------------------------------------------------------------------

/// Which task an affinity call names, in the caller's own namespace.
///
/// The argument is Linux's `pid_t`, which arrives in a `usize`: `0` is the
/// caller, a positive number is resolved through
/// [`crate::sched::resolve_pid`] - the same door every other pid-taking call
/// goes through, so a number that names no live task (a collected child, a
/// stranger's, `-1`, which is *not* "the caller" here even though `wait4`
/// gives that number a different meaning) is `None`.
///
/// Nothing about *which* task comes back is used: the mask's answer is
/// [`crate::sched::affinity_of`]'s, and this door only needs the question a
/// caller can see - whether the number named anything at all - which is the
/// half this kernel used to skip entirely. (It read "this machine schedules
/// on one CPU, so every task's affinity is the same one bit", which stopped
/// being true when the second core started taking ordinary tasks.)
fn affinity_target(pid: usize) -> Option<()> {
    if pid == 0 {
        return Some(());
    }
    crate::sched::resolve_pid(pid as i64).map(|_| ())
}

/// May the caller move the task `pid` names onto a different CPU?
///
/// The setter is the half of this family that carries authority; the getter
/// carries none at all. Measured on the host as uid 1000 with an empty
/// `CapEff` (the s.c probe, `t.c`, `v.c`, musl static):
///
/// * a task with **another uid** is `EPERM` - pid 1 as uid 1000, every time,
///   whatever the mask and the length;
/// * a task with the **same uid** is served, blood relation or not: this
///   file's own parent shell and a stranger's child both answered `0`;
/// * the getter never asks: `sched_getaffinity(1, …)` answered a full mask
///   for root's task as uid 1000.
///
/// The uid comparison is [`crate::cred::kill_ok`]'s - the sender's real or
/// effective id against the target's real or saved one - because that is
/// Linux's own "same creds" test and the one this kernel already uses for
/// signals. Otherwise the caller needs `CAP_SYS_NICE`, the capability
/// `process_madvise(2)` also asks for.
///
/// Two answers are deliberately "allowed": a number the ESRCH arm has already
/// refused, and a task that exited between the two table reads. Neither can
/// be observed by the caller, because the earlier refusal is the answer it
/// gets.
#[cfg(target_os = "none")]
fn affinity_may_retarget(pid: usize) -> bool {
    let Some(target) = crate::sched::resolve_pid(pid as i64) else {
        return true;
    };
    if target == crate::sched::current_tgid() {
        return true;
    }
    let Some(them) = crate::sched::identity_of(target) else {
        return true;
    };
    let caller = crate::sched::current_identity();
    if crate::cred::kill_ok(caller.ruid, caller.euid, them.ruid, them.suid) {
        return true;
    }
    crate::sched::current_credentials().capable(crate::cred::CAP_SYS_NICE)
}

/// A host build has no task table, so every number names the one process and
/// the question folds to the caller retargeting itself - which Linux serves.
/// The same absence [`crate::sched::may_inspect`]'s stand-in describes.
#[cfg(not(target_os = "none"))]
fn affinity_may_retarget(_pid: usize) -> bool {
    true
}

/// `sched_getaffinity(pid, len, mask)` — which CPUs the caller may run on.
///
/// The mask names every core this machine brought up (or the mask the task
/// expressed), and the answer is the byte count Linux returns: the words a
/// caller scans for bits. Three rules come straight from
/// the host's own answers (the q2.c probe, `r3.c`):
///
/// * `len` must be a whole number of words - `12` is `EINVAL` while `8` and
///   `16` succeed - and that judgement happens **before** the pid is looked
///   at, so a nonsense number with a bad length answers `EINVAL`, not
///   `ESRCH`.
/// * a number that names no live task is `ESRCH`, a collected child included.
/// * the caller's buffer is touched **only** for the words actually filled:
///   Linux filled 8 bytes of a 16-byte mask and left the rest at whatever the
///   caller had there (measured: `0xAA` bytes stayed `0xAA`). This handler
///   used to zero the tail, which is a write the caller never asked for.
pub(crate) fn handle_sched_getaffinity(args: [usize; crate::syscall::ARG_COUNT]) -> isize {
    let (pid, len, mask) = (args[0], args[1], args[2]);
    let word = core::mem::size_of::<u64>();
    if len < word || len % word != 0 {
        return err::EINVAL;
    }
    if affinity_target(pid).is_none() {
        return err::ESRCH;
    }
    if !buffer_ok(mask, len, true, true) {
        return err::EFAULT;
    }
    // The mask names **every core this machine brought up**, which is the
    // answer `nproc` reads: Linux's `nproc` counts the bits of
    // `sched_getaffinity`, so a one-bit mask made a four-core guest print `1`
    // (measured 2026-12-04). Linux fills all 64 bytes of a caller's `cpu_set_t`
    // and answers 64 on a 16-core host; this kernel fills the one word it has
    // cores for and answers 8, and zeroes the rest of whatever buffer the
    // caller gave (`t-sched-getaffinity`).
    // ...unless the task expressed a mask of its own, which is what a setter
    // call is for: the two doors read the same field (`sched::affinity_of`), so
    // a caller cannot write one mask and read the machine's.
    #[cfg(target_os = "none")]
    let bits = {
        let target = if pid == 0 {
            Some(crate::sched::current())
        } else {
            crate::sched::resolve_pid(pid as i64)
        };
        target.map_or_else(crate::smp::online_mask, crate::sched::affinity_of)
    };
    #[cfg(not(target_os = "none"))]
    let bits = {
        let _ = pid;
        crate::smp::online_mask()
    };
    unsafe {
        // Zero only the word this machine fills: Linux left the rest of a
        // caller's longer buffer untouched (measured, `r3.c`), and writing a
        // zero there would be a write nobody asked for.
        core::ptr::write_bytes(mask as *mut u8, 0, word.min(len));
        (mask as *mut u64).write_unaligned(bits);
    }
    word as isize
}

/// `sched_setaffinity(pid, len, mask)` - pin a task to the CPUs named in
/// `mask`. This machine has one, so the only acceptable request is one that
/// keeps it; anything else asks for a machine that is not here.
///
/// The order of the three refusals is not symmetric with the getter's, and
/// that is measured, not chosen (the r4.c probe):
///
/// * the mask is copied **first**, so a NULL with a usable length is `EFAULT`
///   even for a number that names nothing (`set(bad, 8, NULL)` is `EFAULT`).
///   A length of zero copies nothing - Linux's `copy_from_user` never
///   dereferences when asked for no bytes - so the same nonsense number with
///   `len` 0 falls through to `ESRCH` (`set(bad, 0, NULL)` is `ESRCH`).
/// * then the number is resolved: a collected child, a stranger's number and
///   `-1` are all `ESRCH`.
/// * then the authority [`affinity_may_retarget`] describes: another user's
///   task is `EPERM` unless the caller holds `CAP_SYS_NICE`. That check sits
///   **before** the mask is judged, which is measured, not chosen
///   (the t.c probe): a caller without the capability reads
///   `EPERM` for a mask that names no CPU, so it cannot probe the machine's
///   CPUs one refusal at a time.
/// * then the mask has to name a CPU this machine has. Any length from one
///   byte up is enough to say so - this handler used to insist on a whole
///   word, which refused a request Linux honours.
pub(crate) fn handle_sched_setaffinity(args: [usize; crate::syscall::ARG_COUNT]) -> isize {
    let (pid, len, mask) = (args[0], args[1], args[2]);
    if len > 0 && !buffer_ok(mask, len, false, true) {
        return err::EFAULT;
    }
    if affinity_target(pid).is_none() {
        return err::ESRCH;
    }
    // Authority comes after the copy and after the number, and before the
    // mask is judged - measured (the t.c probe): as uid 1000,
    // `set(root's task, 0, mem)` and `set(root's task, 8, empty)` are both
    // `EPERM`, so a caller cannot tell a malformed mask from a refused one
    // until it is allowed to make the request at all.
    if !affinity_may_retarget(pid) {
        return err::EPERM;
    }
    // The request has to name at least one core this machine has. A request
    // shorter than a word still carries the low cores, so only as many bytes as
    // the caller gave are read, whatever `len` is.
    //
    // The mask is remembered: `sched::set_affinity` expresses it on the task,
    // and the picker's one question becomes `may_run_on`, which the mask
    // answers alone once expressed - so a task that names another core is
    // picked up there (`t-sched-getaffinity` reads the core back out of
    // `/proc/<pid>/stat`, and `a_mask_naming_two_cores_is_honoured_by_the_one_with_room`
    // pins it on the boot's four cores). A task that never expressed a mask
    // still belongs to the core it was born on: `may_run_within`'s `home_core`
    // arm is a deliberate stopgap, kept after a four-core boot measured the
    // online-set answer stopping before `login` (2026-12-09), and `may_run_on`'s
    // comment names the doors still to shut before the Linux answer can stand.
    let mut named = 0u64;
    let bytes = len.min(core::mem::size_of::<u64>());
    unsafe {
        core::ptr::copy_nonoverlapping(mask as *const u8, (&raw mut named) as *mut u8, bytes);
    }
    if named & crate::smp::online_mask() == 0 {
        return err::EINVAL;
    }
    #[cfg(target_os = "none")]
    {
        let target = if pid == 0 {
            Some(crate::sched::current())
        } else {
            crate::sched::resolve_pid(pid as i64)
        };
        if let Some(target) = target {
            crate::sched::set_affinity(target, named & crate::smp::online_mask());
        }
    }
    #[cfg(not(target_os = "none"))]
    let _ = named;
    0
}

// ---------------------------------------------------------------------------
// The registration calls a libc's startup makes and this kernel files away
// ---------------------------------------------------------------------------

/// `set_robust_list(head, len)` — register the robust-futex list head.
///
/// The head is filed away so `get_robust_list` can read it back, and Linux pins
/// the size to `sizeof(struct robust_list_head)` = 24, rejecting anything else.
/// The exit walk `set` arms on Linux runs in `release_exited`
/// (`sched::futex::walk_robust_list`, `docs/notes/` §6.215) - the six rows it
/// decides, from "mark with `OWNER_DIED`" through "wake and store nothing".
pub(crate) fn handle_set_robust_list(args: [usize; crate::syscall::ARG_COUNT]) -> isize {
    let (head, len) = (args[0], args[1]);
    if len != 24 {
        return err::EINVAL;
    }
    crate::sched::set_robust_head(head);
    0
}

/// `get_robust_list(pid, head, len)` — the read half of the robust-futex list.
///
/// Answers the head `set_robust_list` registered (and the size Linux pins, 24).
/// The head is **per task** (`Task.robust_head`'s comment): a libc registers one
/// list per thread, so `pid` names whichever thread's list is wanted. `0`
/// names the caller's group leader (Linux's `get_robust_list(0)`), and any
/// other number is resolved in the caller's namespace - a sibling's tid is
/// served, and a number that names no live task answers `ESRCH`, the same way
/// `prlimit64` treats one it will not reach.
pub(crate) fn handle_get_robust_list(args: [usize; crate::syscall::ARG_COUNT]) -> isize {
    let (pid, head_out, len_out) = (args[0] as i32, args[1], args[2]);
    #[cfg(not(target_os = "none"))]
    let _ = pid;
    // The number is read in the caller's namespace, like every other pid this
    // kernel is handed: inside a namespace `getpid()` answers 1, so a caller
    // asking about *itself* - `get_robust_list(getpid(), ..)`,
    // `fgetaffinity(getpid(), ..)` - has to have that 1 resolved back to the
    // slot rather than compared against one.
    //
    // **The number is resolved, not compared.** It used to be asked "is this
    // my tgid?" only, so a sibling thread's tid - the case the per-task head
    // exists for - answered `ESRCH`, and a worker naming its *leader* was handed
    // the *caller's* head (`docs/BUGS.md` BUG-002). Every pid-taking door
    // resolves through `resolve_pid`; this one now does too.
    #[cfg(target_os = "none")]
    let target = {
        if pid == 0 {
            Some(crate::sched::current_tgid())
        } else {
            crate::sched::resolve_pid(pid as i64)
        }
    };
    // A host build has no processes, so every request is the current one.
    #[cfg(not(target_os = "none"))]
    let target: Option<crate::sched::TaskId> = None;
    // The host branch above reads no head through it: every request is the
    // current one and the head is `sched::robust_head()`'s.
    #[cfg(not(target_os = "none"))]
    let _ = &target;
    // Both output pointers must name somewhere to write. `buffer_ok` does not
    // refuse null on its own (the machine build's user-range check passes a
    // null, which is not a user address), so - like `PR_GET_NAME` - the null is
    // caught explicitly before anything is written through it.
    if head_out == 0
        || len_out == 0
        || !buffer_ok(head_out, 8, true, true)
        || !buffer_ok(len_out, 8, true, true)
    {
        return err::EFAULT;
    }
    #[cfg(target_os = "none")]
    let head = match target.and_then(crate::sched::robust_head_of) {
        Some(head) => head,
        None => return err::ESRCH,
    };
    #[cfg(not(target_os = "none"))]
    let head = crate::sched::robust_head();
    unsafe {
        (head_out as *mut usize).write_unaligned(head);
        // `sizeof(struct robust_list_head)` - what Linux writes back as `len`.
        (len_out as *mut usize).write_unaligned(24);
    }
    0
}

/// `membarrier(2)`: the promise one thread makes to the others.
///
/// The command word is a set of bits with two halves that mean different
/// things. A `REGISTER_*` command is a *declaration* - the process says it will
/// use the matching barrier, which is what lets a kernel commit to the cost of
/// one up front - and the barrier commands are the barrier itself. `QUERY` is a
/// third thing again: it asks which of the rest this kernel supports, and is
/// the only command a caller may use before registering anything.
pub(super) const MEMBARRIER_CMD_QUERY: usize = 0;
pub(super) const MEMBARRIER_CMD_GLOBAL: usize = 1 << 0;
pub(super) const MEMBARRIER_CMD_GLOBAL_EXPEDITED: usize = 1 << 1;
pub(super) const MEMBARRIER_CMD_REGISTER_GLOBAL_EXPEDITED: usize = 1 << 2;
pub(super) const MEMBARRIER_CMD_PRIVATE_EXPEDITED: usize = 1 << 3;
pub(super) const MEMBARRIER_CMD_REGISTER_PRIVATE_EXPEDITED: usize = 1 << 4;

/// The one flag the `flags` word carries: "the `cpu_id` argument is a CPU to
/// act on, not padding".
pub(super) const MEMBARRIER_CMD_FLAG_CPU: usize = 1;

/// Which commands this kernel answers yes to.
///
/// `QUERY` reports this word and the handler below is driven by it, so what is
/// advertised and what is accepted cannot drift apart. That coupling matters
/// more here than in most places: a caller told "no" is *expected* to fall back
/// to a slower mechanism, while a caller told yes and given nothing has lost the
/// guarantee it asked for without being told.
///
/// Two of Linux's commands are deliberately absent. `..._SYNC_CORE` asks that
/// every thread of the process execute a *core serializing* instruction - the
/// promise a just-in-time compiler needs after writing code another thread may
/// already be running - and this kernel has no way to make an arbitrary thread
/// execute one. `..._RSEQ` asks for a barrier over per-thread `rseq` state this
/// kernel does not carry at all. Both are answers that would be plausible and
/// wrong, which is the kind this kernel has paid for before.
const MEMBARRIER_SUPPORTED: usize = MEMBARRIER_CMD_GLOBAL
    | MEMBARRIER_CMD_GLOBAL_EXPEDITED
    | MEMBARRIER_CMD_REGISTER_GLOBAL_EXPEDITED
    | MEMBARRIER_CMD_PRIVATE_EXPEDITED
    | MEMBARRIER_CMD_REGISTER_PRIVATE_EXPEDITED;

/// Decode the `flags` and `cpu_id` pair: which processor the call names, if any.
///
/// A `cpu_id` that arrives without the flag that makes it meaningful is a
/// caller bug, and Linux answers it with `EINVAL` rather than quietly ignoring
/// it - which is the right way round, because a caller that meant to name a
/// processor and silently got all of them has asked for something weaker than
/// it thinks.
fn membarrier_target(flags: usize, cpu_id: usize) -> Result<Option<usize>, isize> {
    match flags {
        0 => Ok(None),
        MEMBARRIER_CMD_FLAG_CPU => {
            // One processor, numbered zero. Any other number names something
            // that is not there, which is `EINVAL` on Linux as well.
            if cpu_id == 0 {
                Ok(Some(0))
            } else {
                Err(err::EINVAL)
            }
        }
        _ => Err(err::EINVAL),
    }
}

/// `membarrier(cmd, flags, cpu_id)` - "before this returns, the threads I name
/// have each executed a memory barrier".
///
/// The promise is about *other processors*, and this machine has one. While a
/// thread runs, no thread of the process is running anywhere else, so every
/// store any of them has made is already visible to the caller: x86 orders a
/// store before any later load from the same processor, and the scheduler's own
/// switch is a serializing event besides. So the barrier is a `fence`, which is
/// what the architecture asks for and all that is left for this call to do.
///
/// That reasoning is the whole implementation, and it is also the one thing
/// that stops being true if this kernel ever brings up a second processor: an
/// *expedited* barrier would then have to interrupt each of them and have it
/// execute the fence on the caller's behalf, and [`MEMBARRIER_SUPPORTED`] is
/// where that day would have to be answered for too.
///
/// The registration half is bookkeeping rather than machinery, and it is kept
/// honest rather than waved through: Linux answers an unregistered private or
/// global *expedited* barrier with `EPERM`, and a caller that finds out here has
/// a bug it can see instead of a guarantee it does not have.
pub(crate) fn handle_membarrier(args: [usize; crate::syscall::ARG_COUNT]) -> isize {
    let (command, flags, cpu_id) = (args[0], args[1], args[2]);

    if command == MEMBARRIER_CMD_QUERY {
        // QUERY names no processor even when the flag is set: it is a question
        // about this kernel, not an instruction to it.
        return if flags == 0 {
            MEMBARRIER_SUPPORTED as isize
        } else {
            err::EINVAL
        };
    }

    // One command, not a set of them, and one this kernel knows. A word with a
    // bit outside `SUPPORTED` is a command from a newer kernel; a word with two
    // of our own bits is two commands in one, which Linux refuses too.
    if command & !MEMBARRIER_SUPPORTED != 0 || !command.is_power_of_two() {
        return err::EINVAL;
    }
    let target = match membarrier_target(flags, cpu_id) {
        Ok(target) => target,
        Err(e) => return e,
    };
    // Only the global expedited barrier takes a processor to act on - the
    // others are about *this process's* threads, which are wherever they are.
    if target.is_some() && command != MEMBARRIER_CMD_GLOBAL_EXPEDITED {
        return err::EINVAL;
    }

    let registered = crate::sched::membarrier_registrations();
    match command {
        MEMBARRIER_CMD_REGISTER_GLOBAL_EXPEDITED => {
            crate::sched::register_membarrier(MEMBARRIER_CMD_GLOBAL_EXPEDITED);
            0
        }
        MEMBARRIER_CMD_REGISTER_PRIVATE_EXPEDITED => {
            crate::sched::register_membarrier(MEMBARRIER_CMD_PRIVATE_EXPEDITED);
            0
        }
        // The deprecated `GLOBAL` names no registration: it predates them, and
        // it was the only barrier there was, so every caller is assumed to want
        // it. Its modern spelling is the expedited one above, which does check.
        MEMBARRIER_CMD_GLOBAL => barrier(),
        MEMBARRIER_CMD_GLOBAL_EXPEDITED if registered & MEMBARRIER_CMD_GLOBAL_EXPEDITED != 0 => {
            barrier()
        }
        MEMBARRIER_CMD_PRIVATE_EXPEDITED if registered & MEMBARRIER_CMD_PRIVATE_EXPEDITED != 0 => {
            barrier()
        }
        MEMBARRIER_CMD_GLOBAL_EXPEDITED | MEMBARRIER_CMD_PRIVATE_EXPEDITED => err::EPERM,
        _ => err::EINVAL,
    }
}

/// The barrier itself, and the reason the comment above is short: on one
/// processor there is nothing for it to do but order *this* thread's memory
/// accesses, which is what a sequentially consistent fence is.
fn barrier() -> isize {
    core::sync::atomic::fence(core::sync::atomic::Ordering::SeqCst);
    0
}

// ---------------------------------------------------------------------------
// The ENOSYS flood control: one line per missing call, not one per attempt
// ---------------------------------------------------------------------------

/// One bit per syscall number, set the first time the call answers ENOSYS.
/// Four words cover 0..=255, which is every number this kernel answers to;
/// anything above that is not a call it has ever been asked for, and
/// reporting it every time would be a log flood rather than a signal.
static MISSING_CALLS: [core::sync::atomic::AtomicU64; 4] =
    [const { core::sync::atomic::AtomicU64::new(0) }; 4];

/// Record that `nr` answered ENOSYS, answering `true` the first time only.
///
/// Two ways to get here, and the log does not distinguish them because a
/// caller cannot: a number with no handler at all, and a handler that
/// refuses what it was asked. Both are a program being told this kernel will
/// not do that, which is worth saying once and not once per call: a libc in
/// a startup loop asks for the same thing dozens of times.
pub(crate) fn mark_missing(nr: u64) -> bool {
    use core::sync::atomic::Ordering;
    let Some(word) = MISSING_CALLS.get((nr / 64) as usize) else {
        return false;
    };
    let mask = 1u64 << (nr % 64);
    word.fetch_or(mask, Ordering::Relaxed) & mask == 0
}

/// One bit per syscall number, set the first time the call answers EOPNOTSUPP.
/// Its own table, because a number can legitimately answer both - ENOSYS for a
/// spelling this kernel has no handler for and EOPNOTSUPP for an option it
/// refuses - and one table shared between them would report whichever came
/// first and then go quiet about the other.
static UNSUPPORTED_CALLS: [core::sync::atomic::AtomicU64; 4] =
    [const { core::sync::atomic::AtomicU64::new(0) }; 4];

/// Record that `nr` answered EOPNOTSUPP, answering `true` the first time only.
pub(crate) fn mark_unsupported(nr: u64) -> bool {
    use core::sync::atomic::Ordering;
    let Some(word) = UNSUPPORTED_CALLS.get((nr / 64) as usize) else {
        return false;
    };
    let mask = 1u64 << (nr % 64);
    word.fetch_or(mask, Ordering::Relaxed) & mask == 0
}

/// The same, for the *operations* of one call rather than calls.
///
/// A futex operation arrives inside a system call this kernel implements, so it
/// has no number of its own to be reported under. Two words cover 0..=127, which
/// is every operation the command's low seven bits can name; the flags above
/// them - `FUTEX_PRIVATE_FLAG`, `FUTEX_CLOCK_REALTIME` - are not part of what is
/// being asked for and are folded off before the report, so one operation is one
/// line however it was spelled.
static MISSING_FUTEX_OPS: [core::sync::atomic::AtomicU64; 2] =
    [const { core::sync::atomic::AtomicU64::new(0) }; 2];

/// Record that futex operation `op` answered ENOSYS, true the first time only.
pub(crate) fn mark_missing_futex_op(op: usize) -> bool {
    use core::sync::atomic::Ordering;
    let op = op & 0x7f;
    let Some(word) = MISSING_FUTEX_OPS.get(op / 64) else {
        return false;
    };
    let mask = 1u64 << (op % 64);
    word.fetch_or(mask, Ordering::Relaxed) & mask == 0
}

// ---------------------------------------------------------------------------
// The futex2 pair's words (`futex_wake(2)`, `futex_wait(2)`)
// ---------------------------------------------------------------------------

/// `futex_wake(2)`/`futex_wait(2)` share one flag word: the futex word's size in
/// its low two bits and the private-table bit above them. Only a `u32` word is
/// served - and Linux 7.2 serves only that too, measured: `SIZE_U16`, `SIZE_U64`
/// and a size-bit combination all answer `EINVAL` for these two calls (where
/// `futex_waitv(2)` accepts `SIZE_U32` alone).
pub(super) const FUTEX2_SIZE_MASK: usize = 0x03;
pub(super) const FUTEX2_SIZE_U32: usize = 0x02;
pub(super) const FUTEX2_PRIVATE: usize = 0x80;
/// The bits that name NUMA's doubled word and the memory-policy word after it.
/// Measured: Linux 7.2 serves both spellings. This kernel has no node or policy
/// to name - its wait table is keyed by user address, and the second word of a
/// NUMA futex names a node - so they are refused with `EOPNOTSUPP` rather than
/// answered from the first word alone (a named divergence, `docs/notes/` §6.34).
pub(super) const FUTEX2_NUMA: usize = 0x04;
pub(super) const FUTEX2_MPOL: usize = 0x08;

/// The flag word both futex2 calls carry, checked in the order the measurement
/// separates: an unknown bit is a malformed call (`EINVAL`), a size this kernel
/// cannot slice is Linux's own `EINVAL`, and a node or policy word is a shape
/// this kernel cannot make true (`EOPNOTSUPP`).
pub(super) fn futex2_word_flags(flags: usize) -> Result<(), isize> {
    if flags & !(FUTEX2_SIZE_MASK | FUTEX2_PRIVATE | FUTEX2_NUMA | FUTEX2_MPOL) != 0 {
        return Err(crate::err::EINVAL);
    }
    if flags & FUTEX2_SIZE_MASK != FUTEX2_SIZE_U32 {
        return Err(crate::err::EINVAL);
    }
    if flags & (FUTEX2_NUMA | FUTEX2_MPOL) != 0 {
        return Err(crate::err::EOPNOTSUPP);
    }
    Ok(())
}

/// The `mask` argument both futex2 calls carry: it is a bitset over the futex
/// word, so wider than thirty-two bits is `EINVAL` and empty is `EINVAL` -
/// measured for both calls, and the reason `futex_wake(2)` of `~0UL` (as a
/// 64-bit mask) is refused where `~0u` is the "every bit" spelling.
pub(super) fn futex2_bitset(mask: usize) -> Result<u32, isize> {
    if mask > u32::MAX as usize {
        return Err(crate::err::EINVAL);
    }
    let bits = mask as u32;
    if bits == 0 {
        return Err(crate::err::EINVAL);
    }
    Ok(bits)
}

// ---------------------------------------------------------------------------
// The entropy-pool family (`'R'`-typed requests), for `/dev/random` and
// `/dev/urandom`
// ---------------------------------------------------------------------------
//
// The words are recomputed from `linux/random.h`'s own `_IOR`/`_IOW` spellings
// in `entropy_tests` below, because a request is only right to the *whole*
// word: `RNDADDENTROPY` is `_IOW('R', 0x03, int [2])` = 0x4008_5203, and
// dispatching the family on its command byte alone puts that credit in the arm
// that answers for a drain - which is how OpenRC's seedrng came to be told
// `EOPNOTSUPP` for the one ioctl it sends. Linux's `random_fops_ioctl` switches
// on the full word too, measured on 7.2.7: `_IOW('R', 0x03, int)` - the same
// command with the header's `int [2]` narrowed to `int` - is `EINVAL`, not a
// credit, and so is `_IOWR('R', 0x03, int [2])`.
//
// `RNDGETPOOL` is recorded as a word and nothing else. The header still names
// it, the kernel stopped answering it, and an unrecognised `'R'` number is
// `EINVAL` *before* any capability question (measured, unprivileged:
// `RNDGETPOOL` → `EINVAL` while `RNDZAPENTCNT` → `EPERM`).

/// `_IOR('R', 0x00, int)`: entropy available in the pool, in bits.
pub const RNDGETENTCNT: u32 = 0x8004_5200;
/// `_IOW('R', 0x01, int)`: credit this many bits to the pool's count.
pub const RNDADDTOENTCNT: u32 = 0x4004_5201;
/// `_IOR('R', 0x02, int [2])`: the pool's contents. Removed from the kernel,
/// so `EINVAL` here as it is there - but named, because a header a binary was
/// compiled against is part of what that binary may ask for.
pub const RNDGETPOOL: u32 = 0x8008_5202;
/// `_IOW('R', 0x03, int [2])`: credit the seed bytes of a `struct
/// rand_pool_info`. The request OpenRC's seedrng sends on every boot.
pub const RNDADDENTROPY: u32 = 0x4008_5203;
/// `_IO('R', 0x04)`: drop the pool's entropy count to zero.
pub const RNDZAPENTCNT: u32 = 0x0000_5204;
/// `_IO('R', 0x06)`: clear the pool's contents.
pub const RNDCLEARPOOL: u32 = 0x0000_5206;
/// `_IO('R', 0x07)`: reseed the CRNG from the input pool.
pub const RNDRESEEDCRNG: u32 = 0x0000_5207;

/// The size of the `struct rand_pool_info` header `RNDADDENTROPY` reads: the
/// two ints its command word's size field names, ahead of the seed bytes.
pub const RND_POOL_INFO_SIZE: usize = 2 * core::mem::size_of::<i32>();

/// What a credit's `struct rand_pool_info` header answers, in Linux's order.
///
/// `Ok(len)` is how many seed bytes the caller declares after the two ints;
/// the handler still has to prove that stretch is reachable, because measured
/// on Linux 7.2.7 a declared 65536 with nothing behind the header is `EFAULT`.
/// `Err(errno)` is the header's own refusal.
///
/// The order is measured rather than assumed: a negative count is `EINVAL`
/// even when the size is *also* unusable (`{-1, -1}` and `{-1, 65536}` are both
/// `EINVAL`), while a good count with a bad size is `EFAULT`. A credit of zero
/// seed bytes, or of zero entropy, is accepted - and so is a 1 MiB one, so this
/// refuses nothing for being merely large.
pub fn rnd_pool_seed_len(count: i32, size: i32) -> Result<usize, isize> {
    if count < 0 {
        return Err(err::EINVAL);
    }
    usize::try_from(size).map_err(|_| err::EFAULT)
}

// ---------------------------------------------------------------------------
// The OSS dsp family (`'P'`-typed requests), for `/dev/dsp`
// ---------------------------------------------------------------------------
//
// The request words were read off this machine's `linux/soundcard.h`, which
// spells them with the `_SIO`/`_SIOR`/`_SIOWR` macros - aliases of the
// standard `_IOC` layout (`dir << 30 | size << 16 | type << 8 | nr`) - so the
// magic byte the words carry is `'P'`, not the `'M'` a BSD port once used.
// A binary compiled against that header asks with exactly these numbers, and
// the whole point of the family is that the *writer* owns the parameters:
// rate, channels and format are negotiated here, not chosen at boot.

/// `_SIO('P', 0)`: drop whatever the stream holds.
pub const SNDCTL_DSP_RESET: u32 = 0x0000_5000;
/// `_SIO('P', 1)`: wait for held audio to play out.
pub const SNDCTL_DSP_SYNC: u32 = 0x0000_5001;
/// `_SIOWR('P', 2, int)`: get/set the sample rate, in Hz.
pub const SNDCTL_DSP_SPEED: u32 = 0xC004_5002;
/// `_SIOWR('P', 3, int)`: set 0 = mono, 1 = stereo; the answer is what was set.
pub const SNDCTL_DSP_STEREO: u32 = 0xC004_5003;
/// `_SIOWR('P', 4, int)`: the current fragment (block) size in bytes.
pub const SNDCTL_DSP_GETBLKSIZE: u32 = 0xC004_5004;
/// `_SIOWR('P', 5, int)`: select one `AFMT_*` format; the answer is the one
/// the device runs, or 0 for none of them.
pub const SNDCTL_DSP_SETFMT: u32 = 0xC004_5005;
/// `_SIOWR('P', 6, int)`: get/set the channel count.
pub const SNDCTL_DSP_CHANNELS: u32 = 0xC004_5006;
/// `_SIO('P', 8)`: kick a held output - a no-op where writes go straight out.
pub const SNDCTL_DSP_POST: u32 = 0x0000_5008;
/// `_SIOWR('P', 9, int)`: subdivide the fragments. Unimplemented: EINVAL.
pub const SNDCTL_DSP_SUBDIVIDE: u32 = 0xC004_5009;
/// `_SIOWR('P', 10, int)`: `fragsize | fragcount << 16`. Unimplemented: EINVAL.
pub const SNDCTL_DSP_SETFRAGMENT: u32 = 0xC004_500A;
/// `_SIOR('P', 11, int)`: the mask of formats this device speaks.
pub const SNDCTL_DSP_GETFMTS: u32 = 0x8004_500B;
/// `_SIOR('P', 12, audio_buf_info)`: free space on the output side.
pub const SNDCTL_DSP_GETOSPACE: u32 = 0x8010_500C;
/// `_SIOR('P', 13, audio_buf_info)`: free space on the input side - which
/// this device's stream does not have, and says so with an empty one.
pub const SNDCTL_DSP_GETISPACE: u32 = 0x8010_500D;
/// `_SIO('P', 14)`: turn non-blocking writes on. Unimplemented: EINVAL -
/// the write here blocks *inside* the device hand-off, and no flag on the
/// descriptor changes that; accepting the word while writes went on blocking
/// would be the false answer this kernel's rules forbid.
pub const SNDCTL_DSP_NONBLOCK: u32 = 0x0000_500E;

/// `AFMT_S16_LE`, the one format this device's writers are promised.
pub const AFMT_S16_LE: u32 = 0x0000_0010;

/// The size of `struct audio_buf_info`: four host-order `int`s - fragments,
/// fragstotal, fragsize, bytes.
pub const AUDIO_BUF_INFO_SIZE: usize = 16;

/// The rate to hand a device that was asked for `requested` Hz and supports
/// the listed ones - the rounding OSS does rather than refusing, and the
/// caller is answered with what was *settled on*, which is the same contract.
/// `None` when the device offers nothing to round to.
///
/// ```
/// use mpos::syscall::linux::abi::oss_round_rate;
///
/// let rates = [8000u32, 11_025, 16_000, 22_050, 44_100, 48_000];
/// // The distance is relative, not absolute: a request for 44.1 kHz lands on
/// // 44.1 kHz exactly, and one for 40 kHz goes to 44.1 rather than to the
/// // numerically nearer 48 - a linear minimum would always answer 48000 here.
/// assert_eq!(oss_round_rate(44_100, &rates), Some(44_100));
/// assert_eq!(oss_round_rate(40_000, &rates), Some(44_100));
/// assert_eq!(oss_round_rate(9_000, &rates), Some(8_000));
/// assert_eq!(oss_round_rate(44_100, &[]), None);
/// ```
pub fn oss_round_rate(requested: u32, supported: &[u32]) -> Option<u32> {
    /// Relative distance, in thousandths: 8 kHz away from 44.1 kHz and 48 kHz
    /// away from 44.1 kHz are not the same complaint, and a linear-absolute
    /// minimum would always answer a 44100 request with 48000 - the rounding
    /// the measured device does not make.
    fn rel(a: u32, b: u32) -> u64 {
        let (hi, lo) = if a >= b { (a, b) } else { (b, a) };
        if lo == 0 {
            return u64::MAX;
        }
        (hi - lo) as u64 * 1000 / lo as u64
    }
    supported
        .iter()
        .min_by_key(|rate| rel(**rate, requested))
        .copied()
}

// ---------------------------------------------------------------------------
// Tests: every item above, against the man page that specifies it
// ---------------------------------------------------------------------------

/// The order `clone` takes its last two arguments in, reconciled to the one
/// order the handler reasons in.
///
/// Linux's raw `clone` is the syscall whose argument list is *not* the same on
/// every machine, and the difference has a name in the kernel: `CLONE_BACKWARDS`.
/// x86-64's `sys_clone` is `(flags, stack, parent_tid, child_tid, tls)`; arm64's
/// is `(flags, stack, parent_tid, tls, child_tid)`, and glibc's arm64 `__clone`
/// carries the comment saying so ("X0:flags, x1:newsp, x2:parenttidptr,
/// x3:newtls, x4:childtid") - it moves `tls` from the C argument's `x5` into the
/// syscall's `x3`. So a libc on the second machine sends the thread pointer in
/// the fourth slot, and the handler must be handed the word the other way round.
///
/// This is not a wrong number when it is missing, it is a *thread that does not
/// work*: with the two words swapped, `CLONE_SETTLS` gives the child a thread
/// pointer that is really the address of its tid word, and
/// `CLONE_CHILD_SETTID`/`CLEARTID` park the tid at the TLS base. Measured on the
/// second machine before this existed: `t-clone`'s `CLONE_CHILD_SETTID` claim
/// was refused `EINVAL` (there was no tid pointer where the handler looked), the
/// musl thread it then made faulted at `pc 0x3` on its way out - its exit path
/// walked a TLS block that was never one - and the sweep never reached its end,
/// because the word `pthread_join` waits on was never woken.
///
/// The first machine needs no swap - its order *is* the one the handler speaks -
/// so the gate is `target_arch = "aarch64"` and not a table of machines.
pub(super) fn clone_arguments(args: [usize; 6]) -> [usize; 6] {
    #[cfg(target_arch = "aarch64")]
    {
        let mut swapped = args;
        swapped.swap(3, 4);
        swapped
    }
    #[cfg(not(target_arch = "aarch64"))]
    {
        args
    }
}

/// The position and the advice word of a `preadv2`/`pwritev2` call, read the
/// way *this* machine's ABI spells them.
///
/// The two machines do not agree on the shape, and the difference is the
/// 32-bit `off_t` x86_64 carries for its own historical reasons: there the
/// position arrives as two halves (`pos_l`, `pos_h`) and the advice word is
/// the *sixth* argument, while asm-generic - aarch64 - passes the whole
/// 64-bit position as the fourth and the advice word fifth
/// (`preadv2(fd, iov, iovcnt, pos, flags)`, which is what musl emits on
/// arm64). Reading one shape on both machines is wrong on one of them: the
/// generic read on x86_64 takes the high half of the position for the flags
/// and truncates the position to its low 32 bits, so a negative position
/// becomes a huge positive one, the cursor spelling (`-1`) is not
/// recognised, and every advice bit in the sixth slot is invisible - the
/// seven claims `t-preadv2` makes about exactly those words.
#[cfg(target_arch = "x86_64")]
pub(super) fn position_and_flags(args: [usize; 6]) -> (i64, usize) {
    (position_offset(args), args[5])
}

/// The asm-generic reading: see [`position_and_flags`]'s note on the two
/// machines.
#[cfg(not(target_arch = "x86_64"))]
pub(super) fn position_and_flags(args: [usize; 6]) -> (i64, usize) {
    (position_offset(args), args[4])
}

/// The position a `preadv`/`pwritev`/`preadv2`/`pwritev2` call names, which
/// is the half of the argument shape the four calls share - only the advice
/// word on the end differs between the `*v2` pair and the plain one, so the
/// reading of the position lives here once.
///
/// x86_64 splits the 64-bit position across two 32-bit words (`pos_l` then
/// `pos_h`) and asm-generic passes it whole; `-1` arrives as `0xffff_ffff`
/// in each half there, and the all-ones pair *is* the offset the cursor
/// spelling means, so the halves have to be rejoined before anything asks
/// whether the position is negative.
#[cfg(target_arch = "x86_64")]
pub(super) fn position_offset(args: [usize; 6]) -> i64 {
    (args[3] as u32 as u64 | (args[4] as u64) << 32) as i64
}

/// The asm-generic position: one 64-bit argument, with the fourth slot left
/// to `flags` where the `*v2` calls have one.
#[cfg(not(target_arch = "x86_64"))]
pub(super) fn position_offset(args: [usize; 6]) -> i64 {
    args[3] as i64
}

// ---------------------------------------------------------------------------
// sched_*(2): the pid word the seven doors share
// ---------------------------------------------------------------------------

/// The `pid` argument of the whole `sched_*` family, read the way Linux reads
/// it: a signed 32-bit `pid_t`, not the 64-bit register word the handler is
/// handed.
///
/// Seven doors share the reading — `sched_setparam`, `sched_getparam`,
/// `sched_setscheduler`, `sched_getscheduler`, `sched_rr_get_interval`,
/// `sched_setattr` and `sched_getattr`. Linux reads the first argument into a
/// `pid_t` before it decides anything, so a word that is negative *after the
/// 32-bit truncation* is refused `EINVAL`, while the same low bits in a wider
/// word are not: the w.c probe measured on 7.2.14 that
/// `sched_getparam(-1)` is `-22`, `sched_getparam(0xffff_ffff)` is `-22`,
/// `sched_getparam(0x1_0000_0000)` is `0` (the high bits are dropped, so it is
/// self), and `sched_getparam(0x1_0000_0001)` is `1`. A number that names no
/// task is `ESRCH` instead, and `0` names the caller.
///
/// Before this the handlers read `args[0] as isize` on the full 64-bit word:
/// a userspace `-1` became `0xffff_ffff` or `0xffff_ffff_ffff_ffff`, i.e. a
/// large *positive* number, so `pid < 0` was dead code and every negative pid
/// fell through to `resolve_pid`'s `ESRCH`. That is the wrong errno, and the
/// shape a caller branches on (`kill(-1, …)` means "every process I may
/// signal", but a negative pid in `sched_*` is simply an invalid argument).
/// `[`err::EINVAL`]` rather than `[`err::ESRCH`]` is the whole distinction.
///
/// This is the contract only: it does not consult the task table. The handler
/// turns `Ok(0)` into the current task and resolves a positive number in the
/// caller's own pid namespace, answering `ESRCH` when that resolution fails.
pub(crate) fn sched_pid_verdict(word: usize) -> Result<i32, isize> {
    let pid = word as i32;
    if pid < 0 {
        return Err(err::EINVAL);
    }
    Ok(pid)
}

/// The shared **first** guard of the five `sched_*` doors that take a
/// userspace struct — `sched_getparam`, `sched_setparam`,
/// `sched_setscheduler`, `sched_getattr` and `sched_setattr`. Linux checks
/// the buffer and the 32-bit pid together, before it ever looks the pid up:
/// `if (!uattr || pid < 0) return -EINVAL;`. A NULL buffer is therefore
/// `EINVAL` even when the pid names nobody — the guard wins over the
/// `ESRCH` a failed `find_process_by_pid` would give.
///
/// the matrix.c probe measured all five doors on 7.2.14:
/// `NULL + self` and `NULL + pid 999999` are `EINVAL`(22) on every door,
/// while a well-formed buffer gives success on self and `ESRCH`(3) for
/// 999999. `edges.c` adds that a bad *non-NULL* pointer is still `EFAULT`
/// and that the guard runs before the policy is examined
/// (`sched_setscheduler(0, SCHED_FIFO, NULL)` is `EINVAL`, not `EOPNOTSUPP`).
/// `sched_rr_get_interval` is the deliberate exception: it has no such
/// guard, so its pid lookup comes first (`rr_get_interval(0, NULL)` is
/// `EFAULT`, `rr_get_interval(999999, NULL)` is `ESRCH`) — §6.114 kept that
/// order and uses [`sched_pid_verdict`] directly.
///
/// This is the contract only: it does not consult the task table. The
/// handler resolves `Ok(0)` to the caller and a positive pid through
/// `resolve_pid`, answering `ESRCH` when that fails. The `size`/`flags`
/// guards of the two `sched_*attr` doors have their own, different order:
/// they landed as the [`sched_getattr_usize_verdict`],
/// [`sched_attr_flags_verdict`] and [`sched_setattr_size_verdict`] verdicts in
/// §6.116. This one intent is the buffer-before-pid precedence all five share.
pub(crate) fn sched_buffered_pid_verdict(word: usize, buffer: usize) -> Result<i32, isize> {
    let pid = sched_pid_verdict(word)?;
    if buffer == 0 {
        return Err(err::EINVAL);
    }
    Ok(pid)
}

/// `sched_rr_get_interval`'s answer: the round-robin slice, or **zero**.
///
/// This door looks like a constant and is not one. the  probe
/// measured all four shapes on 7.2.14 before this kernel was touched:
///
/// * a task that is **not on the runqueue** answers a `timespec` of all
///   zeros — a child blocked in `read()` (`d.c`), a child held at a `SIGSTOP`
///   (`e.c`), and a zombie not yet reaped (`d.c`) all read `tv_nsec = 0`,
///   while the caller itself and a spinning child read `2000000` (2 ms).
/// * `which` does not matter: `d.c`'s four children differ only in state, and
///   `f.c` shows nice 0/19/-20 and `c.c` shows SCHED_BATCH/SCHED_IDLE all
///   still answering the slice, so this is a runqueue question and not a
///   class one. `g.c` pins the process to cpu 0 and counts 1..9 runnable
///   tasks with no change, so it is not a function of queue length either.
/// * a reaped number is `ESRCH` (`d.c`, after the wait), which the pid lookup
///   already answers before this is ever consulted.
///
/// The distinction is load-bearing because zero is not "a very small slice":
/// a caller that reads zero concludes the target is not runnable, which is
/// exactly what Linux told it. This kernel answered the same constant 4 ms
/// for every target until §6.127 — the docs called the difference "this
/// machine's timeslice tuned differently", which the readings above refute.
///
/// `hz` is the machine's `TICK_HZ`, so the served value stays this kernel's
/// own slice (one tick); only the runnability half is Linux's rule.
pub(crate) fn rr_interval_nanos(runnable: bool, hz: u64) -> u64 {
    if runnable { 1_000_000_000 / hz } else { 0 }
}

/// The first `sched_attr` version's size in bytes. Both `sched_getattr`'s
/// `usize` argument and `sched_setattr`'s in-struct `size` are measured
/// against it; a caller that offers less cannot be served the fields this
/// kernel writes, and Linux refuses it rather than writing a short struct.
pub(crate) const SCHED_ATTR_SIZE_V1: usize = 48;

/// `sched_getattr`'s `usize` word, read as Linux's 32-bit `unsigned int`.
///
/// the q.c/r.c/s.c probes measured on 7.2.14 that this
/// guard runs **before** the pid is looked up: `usize = 0, 1, 4, 47` and
/// `4097` answer `EINVAL`(22) for self, for pid 999999 (which would otherwise
/// be `ESRCH`) and for a negative pid alike, while `48, 56, 4096` let the
/// lookup happen (self succeeds, 999999 answers `ESRCH`). The upper bound is
/// `PAGE_SIZE`, not an invented ceiling: `4096` is served, `4097` refused.
/// `2^32 + 48` is served and `2^32 + 0` refused, so the word is truncated to
/// 32 bits first — the same `unsigned int` rule `s.c` measured for `flags`.
///
/// Before this, `handle_sched_getattr` compared the full 64-bit `usize` with
/// `< 48` **after** it had already resolved the pid: pid 999999 with
/// `usize = 0` answered `ESRCH`, and `usize = 4097` was served as if it were
/// a legal size. Both are wrong shapes, and the first is the one a caller
/// branches on. `EINVAL` here is the whole distinction from `ESRCH`.
pub(crate) fn sched_getattr_usize_verdict(word: usize) -> Result<u32, isize> {
    let size = word as u32;
    if size < SCHED_ATTR_SIZE_V1 as u32 || size > crate::mm::pframe::PAGE_SIZE as u32 {
        return Err(err::EINVAL);
    }
    Ok(size)
}

/// A `sched_*attr` door's `flags` word, read as Linux's 32-bit `unsigned int`.
///
/// Any non-zero word is `EINVAL`. the s.c probe measured
/// `flags = 2^32` served (it truncates to zero) and `2^32 + 1` refused, so the
/// truncation is part of the promise. Where this verdict sits in the handler
/// is *not* part of it: `sched_getattr` checks it after the pid lookup
/// (`flags = 1` on pid 999999 answers `ESRCH`, `r.c`), while `sched_setattr`
/// checks it before (`flags = 1` on 999999 answers `EINVAL`, `q.c`). The two
/// doors share the verdict and differ only in where they call it.
pub(crate) fn sched_attr_flags_verdict(word: usize) -> Result<(), isize> {
    if word as u32 != 0 {
        return Err(err::EINVAL);
    }
    Ok(())
}

/// `sched_setattr`'s in-struct `size` field, once the 48-byte struct is
/// readable. Zero means "use the kernel's own version" and is served; a
/// positive size below the first version's 48 bytes, or above `PAGE_SIZE`, is
/// `E2BIG` — not `EINVAL`, and not the `ESRCH` a failed pid lookup would
/// give. the q.c probe measured `size = 4, 47, 4097`
/// as errno 7 (`Argument list too long`, `r.c`) on *both* self and pid
/// 999999, so this guard too runs before the lookup; `0, 48, 56, 4096` let
/// it happen. Before this, `handle_sched_setattr` answered `EINVAL` for every
/// `size < 48` and accepted `size > 4096` — two wrong refusals where Linux
/// gives one success and one different errno.
pub(crate) fn sched_setattr_size_verdict(size: u32) -> Result<(), isize> {
    if size == 0 {
        return Ok(());
    }
    if size < SCHED_ATTR_SIZE_V1 as u32 || size > crate::mm::pframe::PAGE_SIZE as u32 {
        return Err(err::E2BIG);
    }
    Ok(())
}

/// `SCHED_RESET_ON_FORK`: the one flag a caller may OR into
/// `sched_setscheduler`'s policy word. It is not a policy number - Linux masks
/// it off the word before it reads which policy that is - and at the modern
/// `sched_setattr` door the same behaviour travels in the struct's
/// `sched_flags` word, *not* in its policy field: the f.c probe
/// measured `policy = RESET|SCHED_OTHER` refused with `EINVAL` there.
pub(crate) const SCHED_RESET_ON_FORK: u32 = 0x4000_0000;

/// The scheduling policy a number names. The set is Linux's `valid_policy()`:
/// `0, 1, 2, 3, 5, 6, 7`. The holes are not typos - 4 is unused, 6 is
/// `SCHED_DEADLINE`, and 7 is `SCHED_EXT`, the extensible class that this
/// kernel's own 7.2.14 reference host serves (the e.c probe:
/// `sched_get_priority_max(7) = 0`, while `policy 8` and `0x10000000` are
/// `EINVAL` on every door).
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(crate) enum Policy {
    Other,
    Fifo,
    Rr,
    Batch,
    Idle,
    Deadline,
    Ext,
}

/// Reads a policy number with no flag handling - the reading
/// `sched_get_priority_max`/`_min` and `sched_setattr` do.
fn policy_number(word: usize) -> Result<Policy, isize> {
    Ok(match word as u32 {
        0 => Policy::Other,
        1 => Policy::Fifo,
        2 => Policy::Rr,
        3 => Policy::Batch,
        5 => Policy::Idle,
        6 => Policy::Deadline,
        7 => Policy::Ext,
        _ => return Err(err::EINVAL),
    })
}

/// `sched_setscheduler`'s reading of its policy word: the
/// `SCHED_RESET_ON_FORK` bit comes off first, so `RESET|SCHED_OTHER` is a
/// policy word and `RESET|8` still is not. the d.c probe
/// measured both (`RESET|OTHER` and `RESET|7` are served, `0x10000000` is
/// `EINVAL`), and `f.c` measured that `sched_get_priority_max(RESET|0)` is
/// `EINVAL`: this door masks the flag, its sibling switches on the raw word,
/// so the mask belongs to the door rather than to the number.
pub(crate) fn scheduler_policy(word: usize) -> Result<(Policy, bool), isize> {
    let word = word as u32;
    let flagged = word & SCHED_RESET_ON_FORK != 0;
    Ok((
        policy_number((word & !SCHED_RESET_ON_FORK) as usize)?,
        flagged,
    ))
}

/// The priority band a policy's tasks may name: `1..=99` for the two
/// real-time policies, `0..=0` for everything else - `SCHED_DEADLINE`
/// included, because `d.c` measured `sched_get_priority_max` answering 0 for
/// it even though `sched_setscheduler` refuses the policy itself.
pub(crate) fn policy_band(policy: Policy) -> (i32, i32) {
    match policy {
        Policy::Fifo | Policy::Rr => (1, 99),
        _ => (0, 0),
    }
}

/// What `sched_setscheduler` owes the policy word and the priority it read:
/// `Ok(true)` serve it, `Ok(false)` refuse it with `EOPNOTSUPP` because the
/// word names a policy this scheduler does not run, `Err` for a word or a
/// priority that is not a request at all.
///
/// The order is the one the d.c probe measured, one `fork`
/// per case: the word first (`policy 8` is `EINVAL` whatever the priority),
/// then the policy's own band (`SCHED_FIFO` at 0 and at 100 are both
/// `EINVAL`, where 10 gets as far as authority and answers `EPERM`), and only
/// then whether this kernel can serve it. So a priority outside the band is a
/// bad argument, not a statement about support - and the policy a caller can
/// name but this kernel cannot run is a statement about support, not a bad
/// argument. Before §6.122 the handler answered `EINVAL` for `SCHED_BATCH`,
/// `SCHED_IDLE`, `SCHED_EXT` and every `RESET|*` word (telling a caller its
/// correct word was not a policy) and answered `EOPNOTSUPP` for `SCHED_FIFO`
/// at priority 0 (telling it the argument was fine when Linux refuses it).
pub(crate) fn sched_setscheduler_verdict(word: usize, priority: i32) -> Result<bool, isize> {
    let (policy, flagged) = scheduler_policy(word)?;
    // Deadline is a policy number whose band this door answers 0 for, and
    // this door refuses the policy outright: Linux routes deadline through
    // `sched_setattr`, so `DEADLINE` and `RESET|DEADLINE` are `EINVAL`.
    if policy == Policy::Deadline {
        return Err(err::EINVAL);
    }
    let (min, max) = policy_band(policy);
    if !(min..=max).contains(&priority) {
        return Err(err::EINVAL);
    }
    // The one policy this scheduler is - and only without the reset flag. A
    // request to reset a forked child's policy is one this kernel would have
    // to remember and cannot, so it is a refusal with a name rather than a
    // zero that drops it.
    Ok(policy == Policy::Other && !flagged)
}

/// What `sched_setattr` owes the in-struct policy word, priority and nice:
/// `Ok(true)` apply the nice, `Ok(false)` `EOPNOTSUPP`, `Err` `EINVAL`.
///
/// This door reads its policy field *raw* - no reset-flag masking, because
/// the flag travels in `sched_flags` here (the f.c probe:
/// `RESET|OTHER` is `EINVAL` at this door while `sched_setscheduler` serves
/// the same word) - and it judges the band the same way (`g.c`:
/// `OTHER`/`BATCH`/`IDLE`/`EXT` with priority 1, `RR` at 0 and `FIFO` at 100
/// are all `EINVAL`). Before this the handler never read the priority at all,
/// so `sched_setattr(SCHED_OTHER, priority 1)` was served with the priority
/// silently dropped, and policy 7 was refused with `EINVAL` rather than the
/// `EOPNOTSUPP` a policy number that exists deserves.
pub(crate) fn sched_setattr_policy_verdict(
    policy: usize,
    priority: i32,
    nice: i32,
) -> Result<bool, isize> {
    let policy = policy_number(policy)?;
    if policy == Policy::Deadline {
        return Err(err::EINVAL);
    }
    let (min, max) = policy_band(policy);
    if !(min..=max).contains(&priority) {
        return Err(err::EINVAL);
    }
    if policy != Policy::Other {
        return Ok(false);
    }
    if !(-20..=19).contains(&nice) {
        return Err(err::EINVAL);
    }
    Ok(true)
}

/// The number `sched_get_priority_max`/`_min` answers for a policy word: the
/// end of its band, or `EINVAL` for a word that is not a policy number. The
/// word is read raw here (`RESET|0` is `EINVAL`, `f.c`), where
/// `sched_setscheduler` masks the flag off first.
pub(crate) fn priority_bound_verdict(policy: usize, max: bool) -> isize {
    match policy_number(policy) {
        Ok(policy) => {
            let (min, upper) = policy_band(policy);
            if max { upper as isize } else { min as isize }
        }
        Err(e) => e,
    }
}

// ---------------------------------------------------------------------------
// timer_settime's flags: one meaningful bit, read as Linux's `unsigned int`
// ---------------------------------------------------------------------------

/// `timer_settime`'s `flags` word, read the way Linux reads it: a 32-bit
/// `unsigned int` whose only named bit is `TIMER_ABSTIME` (1). Every other bit
/// is **ignored**, not refused - measured on the host
/// (the final.c probe, 7.2.14): `flags = 0, 2, 4, 6, 8,
/// 0x7ffffffe, -2, 2^32, 2^32|2` all arm the timer and answer 0, while
/// `2^32|1` is truncated to `TIMER_ABSTIME` and interpreted as an absolute
/// deadline. A word with a bit the kernel does not know is not an invalid
/// argument; asking for one is how a caller discovers that.
///
/// The answer is whether bit 0 was asked for. That bit used to be refused
/// (`EINVAL`, a named gap: one monotonic clock and no absolute domain); it is
/// served now on both clock families a timer can name - the monotonic pair's
/// instant is the tick counter itself, and the wall clock's instant converts
/// through the boot epoch and is re-derived when the clock is set, which is
/// Linux's `clock_was_set`. Only the CPU clocks' absolute arms are refused
/// (their instants are on their own counters), by the timer's own arm door
/// rather than by a flags verdict that could not see the clock (`§6.97`,
/// `§6.124`).
pub(crate) fn timer_settime_absolute(word: usize) -> bool {
    (word as u32) & 1 != 0
}

/// `readv`/`writev`'s `iovcnt` is a 32-bit `int`, and the range Linux accepts
/// is `0..=1024` (`UIO_MAXIOV`).
///
/// Three separate facts make this a function rather than an `if`: the register
/// carries a `usize`, so a caller's `-1` arrives as `usize::MAX` and a plain
/// `> 1024` test would call it too large rather than negative - the same
/// `EINVAL` either way, but only by accident; the bound is inclusive of a
/// thousand and twenty-four; and the answer is **the count**, because every
/// caller that has one has to use it afterwards. Measured on a current host
/// (Linux 7.2.14, the v.c/x.c probes): `readv(mut, one, 1025)`
/// and `readv(mut, one, -1)` are both `EINVAL`, while `readv(-1, one, -1)` is
/// `EBADF` - the descriptor answers before the count, which is why this is
/// asked *after* the mode in both doors.
pub(crate) fn iov_count_verdict(count: usize) -> Result<usize, isize> {
    const MAX_IOV: i32 = 1024;
    let n = count as i32;
    if !(0..=MAX_IOV).contains(&n) {
        return Err(err::EINVAL);
    }
    Ok(n as usize)
}

/// `readahead(2)`'s two range words are signed, and both must be non-negative.
///
/// That is the whole of the call's range law, and it is narrower than it looks:
/// the count is **not** capped at `MAX_READAHEAD` (131072 bytes) - Linux answers
/// 0 for a million, a gigabyte, a terabyte and `i64::MAX` alike - it is only
/// *signedness* that is judged. A caller passing `~0UL` reaches this kernel as
/// `usize::MAX` and reaches Linux as `-1`, and both refuse it, but for the
/// second time by way of the sign: `2^63` written as an unsigned count is
/// `EINVAL` while `2^63 - 1` is accepted, which is only possible if the word is
/// read as an `i64`. Measured on a current host (Linux 7.2.14,
/// the p.c/q.c/r.c/t.c probes): `readahead(regular, 0, i64::MAX) = 0`,
/// `readahead(regular, 0, 2^63) = EINVAL`, `readahead(regular, -1, 0) = EINVAL`
/// (a negative offset is refused even with nothing to read), and
/// `readahead(regular, 0, 131073) = 0`.
pub(crate) fn readahead_range_verdict(offset: i64, count: i64) -> Result<(), isize> {
    if offset < 0 || count < 0 {
        return Err(err::EINVAL);
    }
    Ok(())
}

/// `fadvise64(2)`'s range is judged by the same law as `readahead`'s: both
/// words signed, both non-negative, and a wrapping sum **accepted**.
///
/// The call is a hint, which is why "everything is a hint, so nothing is
/// refused" survived: the range is still a range, and Linux refuses one that
/// runs backwards. Measured on a current host (Linux 7.2.14,
/// the g.c/i.c probes): `fadvise(regular, -1, 0)`, `(0, -1)`,
/// `(-1, -1)` and `(-4096, 4096)` are all `EINVAL`, while `(0, 0)`,
/// `(0, i64::MAX)`, `(i64::MAX, 0)` and `(2^62, i64::MAX)` are all 0 - so this
/// door, like `readahead`, lets its range wrap and unlike `sync_file_range` does
/// not check the sum.
pub(crate) fn fadvise_range_verdict(offset: i64, len: i64) -> Result<(), isize> {
    if offset < 0 || len < 0 {
        return Err(err::EINVAL);
    }
    Ok(())
}
/// The flag word `name_to_handle_at(2)` accepts.
///
/// Measured on a current host (Linux 7.2.14, the v.c probe),
/// one bit at a time through a descriptor nothing is open on - so the flag
/// question is answered before the descriptor ever is:
///
/// ```text
/// 0                  = 0
/// AT_SYMLINK_FOLLOW  = 0      (0x400)
/// AT_HANDLE_FID      = 0      (0x200)
/// AT_EMPTY_PATH      = 0      (0x1000)
/// AT_SYMLINK_NOFOLLOW= EINVAL (0x100)
/// AT_NO_AUTOMOUNT    = EINVAL (0x800)
/// ```
///
/// `0x200` is the one to read twice: it is `AT_REMOVEDIR` in the family that
/// removes things, and `AT_HANDLE_FID` here - the flag that asks for a
/// non-decodable fid. The two calls read the same bit through different
/// vocabularies, which is why this is a verdict of its own rather than a use
/// of a shared `AT_*` mask.
pub(crate) fn name_to_handle_at_flags_verdict(flags: usize) -> Result<(), isize> {
    const AT_HANDLE_FID: u32 = 0x200;
    const AT_SYMLINK_FOLLOW: u32 = 0x400;
    const AT_EMPTY_PATH: u32 = 0x1000;
    const ACCEPTED: u32 = AT_HANDLE_FID | AT_SYMLINK_FOLLOW | AT_EMPTY_PATH;
    if flags as u32 & !ACCEPTED != 0 {
        return Err(err::EINVAL);
    }
    Ok(())
}

/// `fadvise64(2)`'s `advice` is a 32-bit `int` with a closed vocabulary of six.
///
/// `POSIX_FADV_NORMAL`(0) through `POSIX_FADV_NOREUSE`(5) are the words Linux
/// knows; anything else is `EINVAL`, including the sign-extended `-1`. The width
/// matters as it does for every other word this kernel reads: a caller's
/// `0x1_0000_0003` is `NORMAL` after the truncation Linux performs and was
/// `EINVAL` before it (Linux 7.2.14, the f.c/j.c probes:
/// `advice=0x100000003` is 0 and `advice=0x100000006` is `EINVAL`).
pub(crate) fn fadvise_advice_verdict(word: usize) -> Result<(), isize> {
    if word as u32 > 5 {
        return Err(err::EINVAL);
    }
    Ok(())
}

/// `sync_file_range(2)`'s range is signed **and** must not overflow.
///
/// The same two words `readahead` takes, judged by a stricter law: both must be
/// non-negative, and `offset + nbytes` must fit an `i64`. That last clause is
/// the one place the two doors disagree, and the disagreement is measurable:
/// `readahead(regular, 2^62, i64::MAX) = 0` while
/// `sync_file_range(regular, 2^62, 2^62) = EINVAL` (Linux 7.2.14,
/// the t.c/y.c probes). `sync_file_range(regular, 0, i64::MAX)` is
/// still 0, and so is `(i64::MAX, 0)`: it is the *sum* that may not wrap, not
/// either word.
///
/// A negative range is `EINVAL` here too - and that is worth stating because a
/// first probe of this door reported otherwise. The probe passed `-1` through
/// `syscall(2)`'s variable arguments as an `int`, so the register held
/// `0x0000_0000_ffff_ffff` rather than `-1` and the kernel was reading a
/// positive 4294967295: the reading said "negative offsets are accepted" and the
/// truth was a probe that never sent one. Passing the words as `long` gives the
/// table this function encodes (the w.c/x.c probes).
pub(crate) fn sync_file_range_range_verdict(offset: i64, nbytes: i64) -> Result<(), isize> {
    if offset < 0 || nbytes < 0 || offset.checked_add(nbytes).is_none() {
        return Err(err::EINVAL);
    }
    Ok(())
}

/// `sync_file_range(2)`'s `flags` word: three bits, and every other bit refused.
///
/// `SYNC_FILE_RANGE_WAIT_BEFORE` (1), `..._WRITE` (2) and `..._WAIT_AFTER` (4)
/// are the vocabulary; Linux's `generic_write_sync` family ignores all three on
/// a filesystem whose writes already reached the medium, but a word carrying
/// bit 8 or the sign bit is `EINVAL` before the file is looked at - measured on
/// a current host (Linux 7.2.14, the p.c/r.c/s.c probes):
/// `flags = 0|1|2|4|7` all answer 0, `flags = 8|0x10|0x18|~0` all answer
/// `EINVAL`, and `(pipe, flags=8)` answers `EINVAL` where `(pipe, flags=0)`
/// answers `ESPIPE` - the flag word is judged before the file's own answer,
/// which is why this is asked *before* the node's kind in `handle_sync_file_range`.
pub(crate) fn sync_file_range_flags_verdict(word: usize) -> Result<(), isize> {
    const VALID: u32 = 1 | 2 | 4;
    let flags = word as u32;
    if flags & !VALID != 0 {
        return Err(err::EINVAL);
    }
    Ok(())
}

/// `setitimer`/`getitimer`'s `which` is a 32-bit `int`, not the `usize` the
/// syscall register carries. Linux's `do_setitimer` takes it into an `int`, so
/// a caller whose word has anything above bit 31 is really naming the low
/// 32 bits: the width.c probe measured `which = 2^32` arming
/// `ITIMER_REAL` (`rc=0`, `getitimer` then reads `armed=yes it_value=9.999976`),
/// `which = 2^32 + 3` answering `EINVAL(22)`, `getitimer(2^32) = 0`, and the
/// sign-extended `-1` (`0xffff_ffff_ffff_ffff`) answering `EINVAL`. The three
/// clocks are `REAL = 0`, `VIRTUAL = 1`, `PROF = 2`; a truncated word outside
/// `0..=2` is the door's `EINVAL`.
///
/// Before §6.125 both handlers compared the whole register with
/// `which > ITIMER_PROF`, so `2^32` was refused where Linux armed a timer, and
/// `itimer_swap` would have indexed `task.itimers[which]` with the untruncated
/// word - a panic rather than an errno. The verdict is pure and host-reachable
/// (the bare-metal `proc` cannot be host-compiled), with the literal `0..=2`
/// rather than `crate::sched::ITIMER_*`: those constants are exported only for
/// `target_os = "none"`.
pub(crate) fn itimer_which_verdict(word: usize) -> Result<usize, isize> {
    let which = word as u32 as i32;
    if (0..=2).contains(&which) {
        Ok(which as usize)
    } else {
        Err(err::EINVAL)
    }
}

/// The clock word `/proc/<pid>/timers` prints for a timer, given the clock id
/// its creator spelled.
///
/// The wall clocks print the number the caller passed: Linux's `proc_timers_show`
/// renders `timer->it_clock`, and for `CLOCK_REALTIME`/`MONOTONIC`/`BOOTTIME`/`TAI`
/// that member *is* the caller's id (measured: `ClockID: 0`, `1`, `7`, `11`,
/// the t.c probe on the host, 7.2.14).
///
/// A CPU clock is the exception, and it is not our invention: Linux encodes the
/// clock as `(~pid << 3) | which` with `pid` zero meaning "the creating process",
/// so `CLOCK_PROCESS_CPUTIME_ID` (which this kernel accepts since §6.123) prints
/// **-6** — `(0xFFFFFFFF << 3) | 2` truncated to `int`. Reported as measured
/// rather than translated back to `2`, because a caller that reads the file is
/// reading the kernel's own record of the timer, and a tidied-up number would be
/// a different promise from the one Linux makes.
/// `struct user`'s debug-register area, and the two slots the CPU cannot serve.
///
/// Linux's `PTRACE_PEEKUSER`/`POKEUSER` offsets are byte offsets into `struct
/// user`, and this is the part of that structure past the register file:
/// `offsetof(struct user, u_debugreg)` is **848** and `sizeof(struct user)` is
/// **912**, with `DR0..DR3` at 848/856/864/872, `DR4`/`DR5` at 880/888 (a CPU
/// does not decode that pair - Linux refuses a write and answers a zero read),
/// `DR6` at 896 and `DR7` at 904. Every number is measured on 7.3.4
/// (the dr2.c probe).
#[cfg(not(target_arch = "aarch64"))]
// The door that reads these is reachable only from the machine build, so a host
// lib counts them as unused - the same shape every other ABI constant here has.
#[allow(dead_code)]
pub(crate) mod debugregs {
    /// Byte offset of `DR0` inside `struct user`.
    pub const OFFSET: usize = 848;
    /// How many 8-byte slots the area holds: `DR0..DR7`.
    pub const COUNT: usize = 8;
    /// One past the last byte, i.e. `sizeof(struct user)`; anything at or past
    /// it is not an offset into the structure at all.
    pub const BYTES: usize = OFFSET + COUNT * 8;
    /// The first slot the CPU does not decode.
    pub const DR4: usize = 880;
    /// The second slot the CPU does not decode.
    pub const DR5: usize = 888;
    /// This machine has the area.
    pub const SUPPORTED: bool = true;
}

/// AArch64's debug state is `u_hwdebug_state` (per-slot `dbgbvr`/`dbgbcr`/…),
/// not this table, and its `PTRACE_PEEKUSER` half would be a different set of
/// offsets altogether - so the area is a named gap here and the door answers
/// `EIO` exactly as it did before (`docs/ROADMAP.md` item 338).
#[cfg(target_arch = "aarch64")]
pub(crate) mod debugregs {
    /// The same x86_64 offsets, named only so the shared door's shape compiles:
    /// this machine never reaches them, because [`SUPPORTED`] is false and the
    /// door answers `EIO` before it reads one.
    pub const OFFSET: usize = 848;
    pub const COUNT: usize = 8;
    pub const BYTES: usize = OFFSET + COUNT * 8;

    /// `NT_ARM_HW_BREAK` / `NT_ARM_HW_WATCH`: the note types this machine's
    /// `PTRACE_GETREGSET`/`SETREGSET` takes for its `u_hwdebug_state` slots.
    /// The numbers are Linux arm64's (`include/uapi/linux/elf.h`).
    pub const NT_ARM_HW_BREAK: usize = 0x402;
    pub const NT_ARM_HW_WATCH: usize = 0x403;
    /// `struct user_hwdebug_state`: a `dbg_info` word, a pad word, then sixteen
    /// 16-byte slots `{ u64 addr; u32 ctrl; u32 pad; }`.
    pub const HWDEBUG_BYTES: usize = 8 + 16 * 16;
    /// The slots this kernel implements (`DBGBVR0..3`/`DBGWVR0..3`; QEMU's
    /// virt machine reports four of each).
    pub const HWDEBUG_SLOTS: u32 = 4;
    pub const DR4: usize = 880;
    pub const DR5: usize = 888;
    /// This machine has no debug-register area.
    pub const SUPPORTED: bool = false;
}

/// The debug registers as the eight words the offsets above index.
///
/// `DR4`/`DR5` are reported as zero: they are not registers the kernel carries,
/// and Linux's response to a read of them is a zero, not an error.
#[cfg(target_os = "none")]
pub(crate) fn debugreg_words(regs: &crate::hal::DebugRegs) -> [u64; 8] {
    [
        regs.address[0],
        regs.address[1],
        regs.address[2],
        regs.address[3],
        0,
        0,
        regs.status,
        regs.control,
    ]
}

/// The other direction: store one word by slot. `false` for a slot the kernel
/// does not carry (`DR4`/`DR5`), which the caller turns into Linux's `EIO`.
#[cfg(target_os = "none")]
pub(crate) fn debugreg_set(regs: &mut crate::hal::DebugRegs, slot: usize, value: u64) -> bool {
    match slot {
        0..=3 => regs.address[slot] = value,
        6 => regs.status = value,
        7 => regs.control = value,
        _ => return false,
    }
    true
}

pub(crate) fn timer_clock_word(clock_id: i32) -> i32 {
    /// `CLOCK_PROCESS_CPUTIME_ID`, the one CPU clock a timer can be built on here.
    const CLOCK_PROCESS_CPUTIME_ID: i32 = 2;
    /// `(~0 << 3) | CPUCLOCK_SCHED`, `CPUCLOCK_SCHED` being 2.
    const ENCODED_PROCESS_CPUCLOCK: i32 = -6;
    if clock_id == CLOCK_PROCESS_CPUTIME_ID {
        ENCODED_PROCESS_CPUCLOCK
    } else {
        clock_id
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    // The protocol words themselves are the leaf's (`crate::abi`); named here
    // so the assertions below read them exactly as the handlers would.
    use crate::abi::{
        PTRACE_EVENT_CLONE, PTRACE_EVENT_EXEC, PTRACE_EVENT_FORK, PTRACE_EVENT_NONE,
        PTRACE_EVENT_SECCOMP, PTRACE_EVENT_VFORK, SYSCALL_TRAP, unwatched_events,
    };
    use crate::vfs::NodeKind;

    fn meta(kind: NodeKind, ino: u64, size: u64) -> Metadata {
        Metadata { ino, kind, size }
    }

    /// `path_resolution(7)`: `.` is silent, `..` pops one component,
    /// repeated slashes collapse, and a result of nothing is `/`.
    #[test]
    fn normalize_path_resolves_dot_components_per_path_resolution() {
        assert_eq!(normalize_path("etc/motd", "/"), "/etc/motd");
        assert_eq!(normalize_path("./etc/motd", "/initrd"), "/initrd/etc/motd");
        assert_eq!(
            normalize_path("../etc/motd", "/initrd/mnt"),
            "/initrd/etc/motd"
        );
        // `..` above the base pops what is there, one component at a time.
        assert_eq!(normalize_path("../../..", "/a/b/c"), "/");
        // Repeated and trailing slashes collapse; an empty path is the root.
        assert_eq!(normalize_path("a//b///c", "/"), "/a/b/c");
        assert_eq!(normalize_path("", "/"), "/");
        assert_eq!(normalize_path(".", "/"), "/");
        assert_eq!(normalize_path("/", "/initrd"), "/");
        // Absolute paths ignore the base entirely.
        assert_eq!(
            normalize_path("/etc/passwd", "/somewhere/else"),
            "/etc/passwd"
        );
        // A base with a trailing slash does not gain a second one.
        assert_eq!(normalize_path("etc", "/initrd/"), "/initrd/etc");
    }

    /// `stat(2)`/`inode(7)`: the `S_IFMT` field is a type tag, the low
    /// twelve bits are permissions from the filesystem when it has them and
    /// the kind's default when it does not.
    #[test]
    fn mode_of_tags_the_kind_and_honours_stored_permissions() {
        // Format bits per inode(7): S_IFREG, S_IFDIR, S_IFCHR, S_IFBLK, S_IFLNK.
        assert_eq!(mode_of(&meta(NodeKind::File, 1, 0), None), 0o100_644);
        assert_eq!(mode_of(&meta(NodeKind::Dir, 1, 0), None), 0o040_755);
        assert_eq!(mode_of(&meta(NodeKind::CharDev, 1, 0), None), 0o020_666);
        assert_eq!(mode_of(&meta(NodeKind::BlockDev, 1, 0), None), 0o060_660);
        assert_eq!(mode_of(&meta(NodeKind::Symlink, 1, 0), None), 0o120_777);
        // An anonymous inode has no format bits at all: a pidfd's `st_mode`
        // is permission bits alone, `0700`, not `S_IFCHR|0700` (measured,
        // `docs/notes/probes/probe_pidfd6.c`).
        assert_eq!(
            mode_of(&meta(NodeKind::Anon { mode: 0o700 }, 1, 0), None),
            0o700
        );
        assert_eq!(
            mode_of(&meta(NodeKind::Anon { mode: 0o600 }, 1, 0), None),
            0o600
        );

        // Stored permission bits replace the defaults, setuid included. In
        // the stat(2) spelling a setuid regular file is `104755`: the type
        // nibble stays `10` and the stored low byte keeps its setuid bit.
        assert_eq!(mode_of(&meta(NodeKind::File, 1, 0), Some(0o755)), 0o100_755);
        assert_eq!(
            mode_of(&meta(NodeKind::File, 1, 0), Some(0o4755)),
            0o104_755
        );
        // The format field of a stored mode does not leak through: only the
        // permission nibble is kept.
        assert_eq!(
            mode_of(&meta(NodeKind::Dir, 1, 0), Some(0o100_700)),
            0o040_700
        );
    }

    /// `stat(2)`: the x86_64 `struct stat` field offsets - st_dev at 0,
    /// st_ino at 8, st_nlink at 16, st_mode at 24, st_rdev at 40, st_size
    /// at 48, st_blksize at 56, st_blocks at 64, and the three
    /// `st_atime`/`st_atime_nsec` pairs at 72/80, 88/96 and 104/112 - and 144
    /// bytes in all.
    ///
    /// The clocks are three *distinct* values on purpose, and this is the one
    /// place they can be told apart: a filesystem here stamps a file's atime,
    /// mtime and ctime from one clock, so a guest reading them back cannot see
    /// which slot holds which. Written as three adjacent seconds instead (72,
    /// 80, 88) - which is how this test used to assert them - the mtime lands in
    /// `st_atime_nsec`, the ctime in `st_mtime`, and `st_ctime` reads zero.
    #[test]
    fn write_stat_lays_out_struct_stat_at_the_x86_64_offsets() {
        let mut buf = [0u8; 144];
        let written = write_stat(
            buf.as_mut_ptr() as usize,
            &meta(NodeKind::File, 0x1234, 257),
            0x8,          // st_dev: a filesystem id
            Some((4, 3)), // st_rdev: /dev/ttyS-style 4:3? no - a char dev
            Some(0o640),
            // A hard-linked file: three names reach the inode, and the
            // filesystem kept three distinct clocks for it.
            Some(3),
            // And an owner, so the test can say where st_uid and st_gid land
            // rather than trusting two fields nobody had written yet.
            (1000, 100),
            StatTimes {
                atime: 1_700_000_400,
                mtime: 1_700_000_123,
                ctime: 1_700_000_200,
            },
        );
        assert_eq!(written, 0);
        let word = |at: usize| u64::from_le_bytes(buf[at..at + 8].try_into().unwrap());
        assert_eq!(word(0), 0x8); // st_dev
        assert_eq!(word(8), 0x1234); // st_ino
        assert_eq!(word(16), 3); // st_nlink: the count the filesystem reported
        let dword = |at: usize| u32::from_le_bytes(buf[at..at + 4].try_into().unwrap());
        assert_eq!(dword(28), 1000); // st_uid
        assert_eq!(dword(32), 100); // st_gid
        assert_eq!(
            u32::from_le_bytes(buf[24..28].try_into().unwrap()),
            0o100_640
        ); // st_mode
        assert_eq!(word(40), (4u64 << 8) | 3); // st_rdev, makedev-packed
        assert_eq!(word(48), 257); // st_size
        assert_eq!(word(56), 512); // st_blksize
        assert_eq!(word(64), 1); // st_blocks: ceil(257/512)
        // Each clock carries its own value in the seconds half of a 16-byte
        // `timespec`, with the halves between them - the nanosecond slots - left
        // zero. The spacing is the point: a pair written 8 bytes early is still
        // "three times in the buffer", and a program reading any of them reads
        // its neighbour.
        assert_eq!(word(72), 1_700_000_400); // st_atime
        assert_eq!(word(80), 0); // st_atime_nsec: whole seconds, so zero
        assert_eq!(word(88), 1_700_000_123); // st_mtime
        assert_eq!(word(96), 0); // st_mtime_nsec
        assert_eq!(word(104), 1_700_000_200); // st_ctime
        assert_eq!(word(112), 0); // st_ctime_nsec

        // An untracked count (a filesystem that stores no `i_links_count`)
        // falls back to the kind's convention: two names for a directory, the
        // one it was created under for a file.
        let mut dbuf = [0u8; 144];
        assert_eq!(
            write_stat(
                dbuf.as_mut_ptr() as usize,
                &meta(NodeKind::Dir, 9, 4096),
                0,
                None,
                None,
                None,   // nlink untracked
                (0, 0), // and no owner: root's, which is the default
                StatTimes {
                    atime: 0,
                    mtime: 1_700_000_123,
                    ctime: 0
                },
            ),
            0
        );
        assert_eq!(u64::from_le_bytes(dbuf[16..24].try_into().unwrap()), 2);
        // A count the filesystem *does* track is reported as it stands, even
        // when it is zero: that is the deleted-inode state a directory entry
        // can still name, and folding it into the untracked convention made it
        // read as a healthy one-link file (`docs/notes/` §3.33).
        assert_eq!(nlink_of(&meta(NodeKind::File, 1, 0), Some(0)), 0);
        // Zero permissions stored fall back to the kind's defaults, so a
        // directory statts traversable.
        assert_eq!(
            u32::from_le_bytes(dbuf[24..28].try_into().unwrap()),
            0o040_755
        );
    }

    /// `statfs(2)`: `f_type` carries the superblock magic the filesystem
    /// reports on Linux - the field `switch_root` branches on - and the
    /// counters sit one word apart from `f_bsize` on.
    #[test]
    fn write_statfs_reports_the_superblock_magic_per_filesystem() {
        assert_eq!(fstype_magic("ext2"), 0x0000EF53);
        assert_eq!(fstype_magic("ext3"), 0x0000EF53);
        assert_eq!(fstype_magic("ext4"), 0x0000EF53);
        assert_eq!(fstype_magic("proc"), 0x00009FA0); // PROC_SUPER_MAGIC
        assert_eq!(fstype_magic("sysfs"), 0x62656572); // SYSFS_MAGIC
        assert_eq!(fstype_magic("ramfs"), 0x858458F6); // RAMFS_MAGIC
        assert_eq!(fstype_magic("tmpfs"), 0x01021994); // TMPFS_MAGIC
        assert_eq!(fstype_magic("devfs"), 0x01021994);
        assert_eq!(fstype_magic("devtmpfs"), 0x01021994);
        assert_eq!(fstype_magic("iso9660"), 0); // not spoken: absent

        let mut buf = [0u8; 120];
        let fsid = 0x1234_5678_9ABC_DEF0;
        assert_eq!(
            write_statfs(
                buf.as_mut_ptr() as usize,
                0x0000EF53,
                fsid,
                4096,
                100,
                60,
                7,
                5
            ),
            0
        );
        let word = |at: usize| u64::from_le_bytes(buf[at..at + 8].try_into().unwrap());
        assert_eq!(word(0), 0xEF53); // f_type
        assert_eq!(word(8), 4096); // f_bsize
        assert_eq!(word(16), 100); // f_blocks
        assert_eq!(word(24), 60); // f_bfree
        assert_eq!(word(32), 60); // f_bavail: no root-reserved pool, same as bfree
        assert_eq!(word(40), 7); // f_files
        assert_eq!(word(48), 5); // f_ffree
        // Two `u32`s, low half first: the eight bytes read as the whole number
        // only because both machines are little-endian, which is why each half
        // is written rather than one `u64` store.
        assert_eq!(
            u32::from_le_bytes(buf[56..60].try_into().unwrap()),
            0x9ABC_DEF0
        );
        assert_eq!(
            u32::from_le_bytes(buf[60..64].try_into().unwrap()),
            0x1234_5678
        );
        assert_eq!(word(56), fsid);
        assert_eq!(word(64), 255); // f_namelen
        // f_frsize and the rest stay zero; a zero frsize reads as bsize.
        assert!(buf[72..].iter().all(|&b| b == 0));
    }

    /// `f_fsid`'s source is Linux's `new_encode_dev`, and the one row a host
    /// lets this be read against rather than guessed: procfs has no UUID, so
    /// Linux answers it from the superblock's device - measured
    /// (`docs/notes/probes/probe_fsid.c`, Linux 7.2.11) as `f_fsid == 0x18` for a
    /// procfs whose `st_dev` is `0x18`. Every other filesystem there answered
    /// a UUID hash instead, which is why no value beyond this one is claimed.
    #[test]
    fn encode_fsid_is_linuxs_device_encoding() {
        // A `dev_t` Linux built from `MKDEV(major, minor)`.
        let makedev = |major: u32, minor: u32| {
            (((major & 0xfff) << 8) | (minor & 0xff) | ((minor & !0xff) << 12)) as u64
        };
        // The host's own procfs, both halves of the measurement.
        assert_eq!(encode_fsid(makedev(0, 24)), 0x18);
        // A whole device one minor up: MKDEV(0, 25) is sysfs's own st_dev.
        assert_eq!(encode_fsid(makedev(0, 25)), 0x19);
        // Real device numbers, including the host's block device: for anything
        // inside twelve bits of major and eight of minor the encoding is a
        // widening, not a re-arrangement, which is why procfs's own row reads
        // as the number it already was.
        assert_eq!(encode_fsid(makedev(1, 0)), 0x0100);
        assert_eq!(encode_fsid(makedev(259, 3)), 0x1_0303);
        // Nothing at all stays nothing, which is what makes "zero" a claim: a
        // filesystem with no device behind it cannot borrow another's identity.
        assert_eq!(encode_fsid(0), 0);
    }

    /// `statx(2)`: Linux's `struct statx` offsets - the four 16-byte timestamps
    /// at 64/80/96/112, `stx_rdev_*` after them at 128/132, the device the file
    /// is on at 136/140 - with the whole 256-byte struct written and unasked
    /// fields absent from the mask.
    ///
    /// The three clocks are three *distinct* values on purpose: this is the one
    /// place they can be told apart. A filesystem here stamps a file's atime,
    /// mtime and ctime from one clock, so a guest reading them back cannot see
    /// which slot holds which - which is how `stx_atime` came to be written 32
    /// bytes from where Linux puts it and `stx_rdev_*` another 56.
    #[test]
    fn write_statx_reports_only_the_basic_stats_the_mask_asked_for() {
        // Full of a pattern rather than zeroed, so a byte the kernel leaves
        // alone is visible: the struct is the kernel's to write, all 256 of it.
        let mut buf = [0x5a_u8; 256];
        // Major and minor both non-zero, so a split that swapped them fails.
        let dev = crate::uevent::makedev(254, 3);
        assert_eq!(
            write_statx(
                buf.as_mut_ptr() as usize,
                0x7ff,
                &meta(NodeKind::File, 77, 1024),
                dev,
                None,
                Some((1, 9)),
                // A tracked count and three distinct clocks, as ext2 reports.
                Some(5),
                (0, 0),
                StatTimes {
                    atime: 1_700_000_400,
                    mtime: 1_700_000_123,
                    ctime: 1_700_000_200,
                },
            ),
            0
        );
        let word = |at: usize| u64::from_le_bytes(buf[at..at + 8].try_into().unwrap());
        let dword = |at: usize| u32::from_le_bytes(buf[at..at + 4].try_into().unwrap());
        assert_eq!(dword(0), 0x7ff); // stx_mask
        assert_eq!(dword(4), 512); // stx_blksize
        assert_eq!(dword(16), 5); // stx_nlink
        assert_eq!(
            u16::from_le_bytes(buf[28..30].try_into().unwrap()),
            0o100_644
        ); // stx_mode
        assert_eq!(word(32), 77); // stx_ino
        assert_eq!(word(40), 1024); // stx_size
        assert_eq!(word(48), 2); // stx_blocks: ceil(1024/512)
        assert_eq!(word(64), 1_700_000_400); // stx_atime
        assert_eq!(word(80), 0); // stx_btime: not recorded, and not claimed
        assert_eq!(word(96), 1_700_000_200); // stx_ctime
        assert_eq!(word(112), 1_700_000_123); // stx_mtime
        assert_eq!(dword(128), 1); // stx_rdev_major
        assert_eq!(dword(132), 9); // stx_rdev_minor
        assert_eq!(dword(136), 254); // stx_dev_major
        assert_eq!(dword(140), 3); // stx_dev_minor
        assert!(
            buf[56..64].iter().all(|&b| b == 0) && buf[144..].iter().all(|&b| b == 0),
            "a byte this kernel does not fill kept the caller's pattern: {:?}",
            &buf[144..160]
        );

        // A mask wider than the basic stats is trimmed: only what is filled
        // is reported, so a caller does not read absent fields as present.
        let mut buf2 = [0x5a_u8; 256];
        assert_eq!(
            write_statx(
                buf2.as_mut_ptr() as usize,
                0xfff,
                &meta(NodeKind::Dir, 1, 0),
                dev,
                None,
                None,
                None, // untracked -> the directory's two names
                (0, 0),
                StatTimes::default(),
            ),
            0
        );
        let dword2 = |at: usize| u32::from_le_bytes(buf2[at..at + 4].try_into().unwrap());
        assert_eq!(dword2(0), 0x7ff);
        assert_eq!(dword2(16), 2);
        assert_eq!(dword2(128), 0); // no rdev: the pair stays zero
    }

    /// `getdents64(2)`: `d_type` in the `DT_*` numbering, `d_reclen` the
    /// 8-aligned span of header plus name plus NUL.
    #[test]
    fn getdents_records_match_the_linux_directory_format() {
        assert_eq!(dt_type_of(NodeKind::File), 8); // DT_REG
        assert_eq!(dt_type_of(NodeKind::Dir), 4); // DT_DIR
        assert_eq!(dt_type_of(NodeKind::CharDev), 2); // DT_CHR
        assert_eq!(dt_type_of(NodeKind::BlockDev), 6); // DT_BLK
        assert_eq!(dt_type_of(NodeKind::Symlink), 10); // DT_LNK
        // An anonymous inode has no directory entry to describe; if a
        // filesystem ever asks, `DT_UNKNOWN` is the honest byte rather than
        // borrowing a type the node does not have.
        assert_eq!(dt_type_of(NodeKind::Anon { mode: 0o700 }), 0); // DT_UNKNOWN

        // Header (19) + name + NUL, padded to 8: "foo" spans 24 bytes.
        assert_eq!(reclen_of(3), 24);
        // A name that exactly fills an 8-multiple must not gain padding.
        assert_eq!(reclen_of(4), 24);
        assert_eq!(reclen_of(5), 32);
        // The one-byte name: 19 + 1 + 1 -> 24.
        assert_eq!(reclen_of(1), 24);
    }

    /// The **legacy** `getdents` record: the same name in one byte less of
    /// header, because it carries no `d_type`.
    ///
    /// The measurement (the gd2.c probe) walked one directory
    /// through both doors and the `alpha` record was 32 bytes in each - but that
    /// name is four characters, so both layouts round to the same multiple. The
    /// difference shows in the **name's start**, not only in the length: 18
    /// against 19. These cases pick names where the rounding *diverges* as well,
    /// which is what makes the pair a contract rather than a coincidence of one
    /// fixture.
    #[test]
    fn the_legacy_directory_record_has_a_shorter_header_than_its_twin() {
        // Header 18 + name + NUL, padded to 8.
        assert_eq!(reclen_of_legacy(1), 24);
        // The divergence: `reclen_of(5)` is 32 because 19 + 5 + 1 = 25 rounds
        // up, while the legacy 18 + 5 + 1 = 24 already fits.
        assert_eq!(reclen_of(5), 32);
        assert_eq!(reclen_of_legacy(5), 24);
        // And a name long enough to cross the same boundary in both.
        assert_eq!(reclen_of_legacy(6), 32);
        assert_eq!(reclen_of(6), 32);
        // Across name lengths the legacy record is **never longer** and is
        // sometimes shorter - the one-byte-shorter header only changes the
        // rounded length where it crosses an 8-byte boundary. A claim that it is
        // always shorter is wrong (they are equal at most lengths), which is why
        // the pair above names the lengths where it matters.
        for len in 1..40usize {
            assert!(
                reclen_of_legacy(len) <= reclen_of(len),
                "len {len}: legacy {} twin {}",
                reclen_of_legacy(len),
                reclen_of(len)
            );
            assert_eq!(reclen_of_legacy(len) % 8, 0);
        }
    }

    /// `lseek(2)`: SEEK_SET/CUR/END name the position three ways, an
    /// unknown whence and a position before byte 0 are `EINVAL`.
    #[test]
    fn lseek_whence_arithmetic_refuses_out_of_range_results() {
        assert_eq!(lseek_target(100, 500, 10, 0), Some(10)); // SEEK_SET
        assert_eq!(lseek_target(100, 500, -40, 1), Some(60)); // SEEK_CUR
        assert_eq!(lseek_target(100, 500, -40, 2), Some(460)); // SEEK_END
        // Before byte 0: refused, not wrapped.
        assert_eq!(lseek_target(100, 500, -101, 1), None);
        assert_eq!(lseek_target(100, 500, -501, 2), None);
        // The only three whence values exist.
        assert_eq!(lseek_target(100, 500, 0, 3), None);
        assert_eq!(lseek_target(100, 500, 0, -1), None);
    }

    /// The socket vocabulary, pinned against `<linux/stat.h>` and
    /// `<dirent.h>`: `st_mode`'s type tag, its default permission when the
    /// filesystem stored none, and the directory-entry type that lets
    /// `ls -F` mark the name. `mknod` still refuses S_IFSOCK on purpose -
    /// only `bind(2)` plants a socket node - and that refusal is pinned
    /// beside this test.
    #[test]
    fn a_socket_reports_its_kind_in_every_door() {
        use crate::vfs::{Metadata, NodeKind};
        let meta = Metadata {
            ino: 7,
            kind: NodeKind::Socket,
            size: 0,
        };
        assert_eq!(mode_of(&meta, None) & 0o170_000, 0o140_000, "S_IFSOCK");
        assert_eq!(mode_of(&meta, None), 0o140_755, "srwxr-xr-x by default");
        assert_eq!(
            mode_of(&meta, Some(0o700)),
            0o140_700,
            "a stored mode keeps the tag"
        );
        // And a stored `0000` is *zero*, not "unset": the two are different
        // answers, and only the caller's `keeps_modes` can tell them apart.
        assert_eq!(mode_of(&meta, Some(0)), 0o140_000);
        assert_eq!(dt_type_of(NodeKind::Socket), 12, "DT_SOCK");
    }

    /// `mknod(2)`: the `S_IFMT` field picks the kind, and Linux's answer for
    /// each of the field's eight values is a measurement rather than a reading
    /// (`docs/notes/probes/probe_mknod.c`) - a plain mode and `S_IFREG` make a regular
    /// file, a socket node is made, a directory is `EPERM` and a link `EINVAL`
    /// **before the name is looked at all**, and a FIFO is the channel node
    /// `docs/uapi/` §5.1 item 26 built.
    #[test]
    fn mknod_mode_field_picks_the_node_kind() {
        // The five types the call makes, plus a mode with no type at all.
        assert_eq!(mknod_kind(0o020_666), Ok(NodeKind::CharDev)); // S_IFCHR
        assert_eq!(mknod_kind(0o060_660), Ok(NodeKind::BlockDev)); // S_IFBLK
        assert_eq!(mknod_kind(0o140_644), Ok(NodeKind::Socket)); // S_IFSOCK
        assert_eq!(mknod_kind(0o100_644), Ok(NodeKind::File)); // S_IFREG
        assert_eq!(mknod_kind(0o644), Ok(NodeKind::File));
        assert_eq!(mknod_kind(0), Ok(NodeKind::File));
        // The one kind this kernel has no node for.
        assert_eq!(mknod_kind(0o010_644), Ok(NodeKind::Fifo)); // S_IFIFO
        // And the two the *type* check refuses before the name is asked - the
        // order `t-at-empty-name` pins from the other side, with the type that
        // passes it.
        assert_eq!(mknod_type_is_creatable(0o040_755), Err(crate::err::EPERM)); // S_IFDIR
        assert_eq!(mknod_type_is_creatable(0o120_777), Err(crate::err::EINVAL)); // S_IFLNK
        assert_eq!(mknod_type_is_creatable(0o010_644), Ok(())); // S_IFIFO passes
        assert_eq!(mknod_type_is_creatable(0), Ok(()));
        assert_eq!(mknod_type_is_creatable(0o140_644), Ok(()));

        // And *who* may make which of them: only the two device types ask for
        // `CAP_MKNOD`, and the character node whose `dev` is `0` does not (a
        // whiteout, which Linux serves unprivileged - measured in
        // `docs/notes/probes/probe_mknod_cap.c` beside the rest).
        assert!(mknod_needs_capability(0o020_666, 0x0103)); // S_IFCHR
        assert!(mknod_needs_capability(0o060_660, 0x0700)); // S_IFBLK
        assert!(!mknod_needs_capability(0o020_666, 0)); // the whiteout's `dev`
        assert!(mknod_needs_capability(0o060_660, 0)); // ...which a block node is not
        assert!(!mknod_needs_capability(0o100_644, 0)); // S_IFREG
        assert!(!mknod_needs_capability(0o010_644, 0)); // S_IFIFO
        assert!(!mknod_needs_capability(0o140_644, 0)); // S_IFSOCK
        assert!(!mknod_needs_capability(0, 0)); // a plain mode
    }

    /// The number a device node carries: `mknod(2)`'s `dev` argument is a
    /// **word**, not a pair, and the pair it names comes out of it by
    /// Linux's `new_decode_dev` - which is what makes a minor above eight
    /// bits reachable at all.
    ///
    /// Every row below is a node made and read back on a current host
    /// (`docs/notes/probes/probe_mknod_rdev.c`, Linux 7.2.11) rather than a
    /// rearrangement of the arithmetic: the word is what `stat` reported for
    /// exactly that `mknod`, on a tmpfs and on ext4 alike.
    #[test]
    fn a_mknod_dev_argument_is_the_word_the_pair_encodes() {
        // (pair the caller meant, the word `mknod` was given and `st_rdev`
        // reported back verbatim)
        let measured: [((u32, u32), u32); 6] = [
            ((0, 0), 0x0000_0000),          // the overlayfs whiteout
            ((1, 3), 0x0000_0103),          // /dev/null's own number
            ((136, 300), 0x0010_882c),      // a pts above 255: the minor's high part
            ((226, 128), 0x0000_e280),      // renderD128
            ((4095, 1048575), 0xffff_ffff), // the whole field
            ((254, 70000), 0x1110_fe70),    // a block node whose minor needs three bytes
        ];
        for (pair, word) in measured {
            assert_eq!(new_decode_dev(word as usize), pair, "decode {word:#010x}");
            assert_eq!(new_encode_dev(Some(pair)), word as u64, "encode {pair:?}");
        }
        // A node with no number at all reports zero, which is every kind that
        // is not a device - `stat` of a regular file has no number to name.
        assert_eq!(new_encode_dev(None), 0);
        // The argument is `unsigned`: only its low half is the number. Measured
        // beside the rest - `0x0000010300000103` left the node reporting `1:3`.
        assert_eq!(new_decode_dev(0x0000_0103_0000_0103usize), (1, 3));
        // And the encode is the decode's inverse for any word at all, because
        // the two halves - twelve bits of major, twenty of minor - are the
        // whole of what a `u32` can say.
        for word in [0u32, 1, 0xff, 0x100, 0x0f_ff_ff, 0x8000_0000, u32::MAX] {
            assert_eq!(
                new_encode_dev(Some(new_decode_dev(word as usize))),
                word as u64
            );
        }
    }

    /// `wait(2)`: a normal exit puts its code in bits 15:8 (WEXITSTATUS),
    /// a death by signal puts the signal in bits 6:0 (WTERMSIG).
    #[test]
    fn wait_status_encodes_exits_the_wmacros_decode_them() {
        // Exit code 3: WIFEXITED true, WEXITSTATUS 3.
        let s = wait_status(3, false);
        assert_eq!(s, 3 << 8);
        assert_eq!(s & 0x7f, 0, "WIFEXITED requires the low 7 bits clear");
        assert_eq!((s >> 8) & 0xff, 3);

        // Killed by SIGKILL (mpos records it as -9): WIFSIGNALED, WTERMSIG 9.
        let s = wait_status(-9, false);
        assert_eq!(s & 0x7f, 9);
        assert_ne!(s & 0x7f, 0);

        // Exit codes carry only their low byte, as WEXITSTATUS reads them.
        assert_eq!(wait_status(256, false), 0);
        assert_eq!(wait_status(257, false), 1 << 8);

        // `WCOREDUMP` (bit 0x80) is the death path's classification, not a core
        // file written: for a dumpable child the coredumping signals set it
        // where `SIGKILL` and `SIGTERM` do not, and a `SIGSEGV` death's low bits
        // still read back as 11 under the mask's `& 0x7f`. Measured on a current
        // host with `docs/notes/probes/probe_coredump_signals.c`, RLIMIT_CORE 0
        // throughout; the dumpable half with `docs/notes/probes/probe_wcore_dumpable.c`.
        assert_eq!(
            wait_status(-11, true) & 0x80,
            0x80,
            "SIGSEGV is a core dump"
        );
        assert_eq!(wait_status(-11, true) & 0x7f, 11);
        assert_eq!(wait_status(-6, true) & 0x80, 0x80, "SIGABRT is a core dump");
        // A non-coredumping signal's death carries `dumped` false from the
        // death path, so the bit stays clear.
        assert_eq!(wait_status(-9, false) & 0x80, 0, "SIGKILL is not");
        assert_eq!(wait_status(-15, false) & 0x80, 0, "SIGTERM is not");
        assert_eq!(wait_status(-1, false) & 0x80, 0, "SIGHUP is not");
        // And the dumpable gate: the *same* signal is a plain kill when the
        // death path says the process was not dumpable.
        assert_eq!(wait_status(-11, false) & 0x80, 0);
        assert_eq!(wait_status(-11, false) & 0x7f, 11);
        // An ordinary exit never carries it, whatever the code - and `dumped`
        // is ignored for one.
        for code in [0isize, 7, 255] {
            assert_eq!(
                wait_status(code, false) & 0x80,
                0,
                "WCOREDUMP must stay clear for the exit {code}"
            );
            assert_eq!(wait_status(code, true) & 0x80, 0);
        }
    }

    /// `waitid(2)`: the siginfo_t fields `si_signo`, `si_code`, `si_pid`,
    /// `si_uid` and `si_status` at their struct offsets, with the CLD_* code
    /// distinguishing an exit from a kill.
    #[test]
    fn waitid_info_reports_the_child_the_siginfo_way() {
        let mut buf = [0u8; 128];
        let (code, status) = exit_chld(7, false);
        assert!(write_waitid_info(
            buf.as_mut_ptr() as usize,
            42,
            1000,
            code,
            status,
            false
        ));
        let word = |at: usize| i32::from_le_bytes(buf[at..at + 4].try_into().unwrap());
        assert_eq!(word(0), 17); // si_signo: SIGCHLD
        assert_eq!(word(8), 1); // si_code: CLD_EXITED
        assert_eq!(word(16), 42); // si_pid
        assert_eq!(word(20), 1000); // si_uid: the child's real uid
        assert_eq!(word(24), 7); // si_status: the exit code

        // Killed: the status is the signal number, the code says so.
        let mut buf2 = [0u8; 128];
        let (code, status) = exit_chld(-15, false);
        assert!(write_waitid_info(
            buf2.as_mut_ptr() as usize,
            5,
            0,
            code,
            status,
            false
        ));
        let word2 = |at: usize| i32::from_le_bytes(buf2[at..at + 4].try_into().unwrap());
        assert_eq!(word2(8), 2); // CLD_KILLED
        assert_eq!(word2(20), 0); // a root child's uid is zero, and is written
        assert_eq!(word2(24), 15);

        // The third code: a core-dumping signal is `CLD_DUMPED`, and `si_status`
        // is still the signal's number - the same slot an exit spells a code in.
        let mut buf3 = [0u8; 128];
        let (code, status) = exit_chld(-11, true);
        assert!(write_waitid_info(
            buf3.as_mut_ptr() as usize,
            6,
            0,
            code,
            status,
            false
        ));
        let word3 = |at: usize| i32::from_le_bytes(buf3[at..at + 4].try_into().unwrap());
        assert_eq!(word3(8), 3); // CLD_DUMPED
        assert_eq!(word3(24), 11); // si_status: SIGSEGV
    }

    /// The record is six words and nothing else: a caller that seeded its buffer
    /// reads its own bytes back from every other offset, including `__pad0` at
    /// 12 and the whole tail from 28 on. Linux writes exactly this much, and the
    /// difference is visible - a caller can tell "the kernel cleared my buffer"
    /// from "the kernel filled six fields" (measured,
    /// `docs/notes/probes/probe_waitid_record.c` scenarios S and AG, Linux 7.2.9).
    #[test]
    fn waitid_info_leaves_the_bytes_it_does_not_own() {
        let mut buf = [0xAAu8; 128];
        let (code, status) = exit_chld(7, false);
        assert!(write_waitid_info(
            buf.as_mut_ptr() as usize,
            42,
            1000,
            code,
            status,
            false
        ));
        // The five words it writes, plus `si_errno` which it zeroes.
        for (at, want) in [
            (0usize, 17i32),
            (4, 0),
            (8, 1),
            (16, 42),
            (20, 1000),
            (24, 7),
        ] {
            let got = i32::from_le_bytes(buf[at..at + 4].try_into().unwrap());
            assert_eq!(got, want, "word at {at}");
        }
        // `__pad0` and everything from `si_status`'s end on: the caller's.
        assert_eq!(buf[12..16], [0xAA; 4], "si_* pad at 12 is not a field");
        assert!(
            buf[28..].iter().all(|&b| b == 0xAA),
            "the tail of the record is the caller's own memory"
        );

        // The no-event shape is the same six words, all zero - the difference
        // between a refusal and a report is in the words, not in the reach.
        let mut empty = [0xAAu8; 128];
        assert!(write_waitid_empty(empty.as_mut_ptr() as usize, false));
        for at in [0usize, 4, 8, 16, 20, 24] {
            let got = i32::from_le_bytes(empty[at..at + 4].try_into().unwrap());
            assert_eq!(got, 0, "word at {at}");
        }
        assert_eq!(empty[12..16], [0xAA; 4]);
        assert!(empty[28..].iter().all(|&b| b == 0xAA));
    }

    /// The two event classes that are not a death, and the word each writes.
    ///
    /// These are the codes measured out of a current host's kernel (`waitid`
    /// on a stopped child, on a traced child's stop, and after a `SIGCONT`),
    /// so the pair below is the ABI rather than this kernel's preference.
    #[test]
    fn waitid_info_spells_a_stop_and_a_resume_too() {
        let word =
            |buf: &[u8; 128], at: usize| i32::from_le_bytes(buf[at..at + 4].try_into().unwrap());

        // A `WSTOPPED` record: the stopping signal is the status, and the
        // child's uid rides beside its number.
        let mut stopped = [0u8; 128];
        let _ = write_waitid_info(
            stopped.as_mut_ptr() as usize,
            9,
            1000,
            CLD_STOPPED,
            19,
            false,
        );
        assert_eq!(word(&stopped, 0), 17);
        assert_eq!(word(&stopped, 8), 5);
        assert_eq!(word(&stopped, 16), 9);
        assert_eq!(word(&stopped, 20), 1000);
        assert_eq!(word(&stopped, 24), 19);

        // The same shape under a tracer is a different code, not a different
        // record - which is why the handler chooses and this writes verbatim.
        let mut trapped = [0u8; 128];
        let _ = write_waitid_info(
            trapped.as_mut_ptr() as usize,
            9,
            1000,
            CLD_TRAPPED,
            19,
            false,
        );
        assert_eq!(word(&trapped, 8), 4);

        // A resume: `SIGCONT` (18) is the status.
        let mut resumed = [0u8; 128];
        let _ = write_waitid_info(
            resumed.as_mut_ptr() as usize,
            9,
            1000,
            CLD_CONTINUED,
            18,
            false,
        );
        assert_eq!(word(&resumed, 8), 6);
        assert_eq!(word(&resumed, 20), 1000);
        assert_eq!(word(&resumed, 24), 18);
    }

    /// `clone(2)`: the flag word's low byte is an exit signal, unknown bits
    /// are refused, the THREAD/SIGHAND/VM chain is enforced, and a tid flag
    /// without a tid pointer is refused.
    #[test]
    fn clone_flags_are_validated_in_linuxs_order() {
        use crate::syscall::linux::nr as n;

        // Plain fork: zero flags, no exit signal.
        assert_eq!(validate_clone_flags(0, 0, 0), Ok((0, 0)));

        // posix_spawn's word: SIGCHLD (17) in the low byte rides along with
        // the flags, and the rest of the word is what gets checked.
        let word = n::CLONE_VM | n::CLONE_VFORK | 17;
        assert_eq!(
            validate_clone_flags(word, 0, 0),
            Ok((17, n::CLONE_VM | n::CLONE_VFORK))
        );

        // A signal byte past the real-time signals is refused.
        assert_eq!(
            validate_clone_flags(64, 0, 0),
            Err(crate::syscall::err::EINVAL)
        );

        // A bit *nobody* knows is refused before anything is created. Every bit
        // below 2^32 is either the exit signal or one of Linux's own flags -
        // `CLONE_NEWNS` among them, which this mask carries so the scheduler can
        // answer it (below) - so the unknown bit named here is above every
        // vocabulary either kernel defines. Measured on the host: Linux has no
        // such check at all and starts the child (`docs/notes/probes/probe_clone_unknown.c`).
        assert_eq!(
            validate_clone_flags(n::CLONE_VM | (1 << 44), 0, 0),
            Err(crate::syscall::err::EINVAL)
        );

        // A namespace kind is *known* here and *decided* by the scheduler's
        // verdict (leaf `mpos-abi`, `clone_namespace_verdict`): the word has to
        // arrive with the bit still in it, or the refusal cannot name what is
        // missing (`EOPNOTSUPP`) instead of reading a real flag as a bit from a
        // newer kernel. Both halves are pinned - this one for arrival, the
        // leaf's own test for the answer.
        assert_eq!(
            validate_clone_flags(17 | n::CLONE_NEWNS, 0, 0),
            Ok((17, n::CLONE_NEWNS))
        );
        assert_eq!(
            validate_clone_flags(17 | n::CLONE_NEWPID, 0, 0),
            Ok((17, n::CLONE_NEWPID))
        );
        // `CLONE_NEWTIME` is part of that vocabulary and still never reaches the
        // verdict: it sits at 0x80, inside the byte the exit signal spends, so
        // the mask above strips it and the signal check refuses 128. Linux's own
        // arrangement - `clone` has no `CLONE_NEWTIME`, `unshare` does.
        assert_eq!(
            validate_clone_flags(n::CLONE_NEWTIME, 0, 0),
            Err(crate::syscall::err::EINVAL)
        );

        // The dependency chain: THREAD implies SIGHAND implies VM.
        assert_eq!(
            validate_clone_flags(n::CLONE_THREAD, 0, 0),
            Err(crate::syscall::err::EINVAL)
        );
        assert_eq!(
            validate_clone_flags(n::CLONE_THREAD | n::CLONE_SIGHAND, 0, 0),
            Err(crate::syscall::err::EINVAL)
        );
        assert_eq!(
            validate_clone_flags(n::CLONE_THREAD | n::CLONE_VM, 0, 0),
            Err(crate::syscall::err::EINVAL)
        );
        assert_eq!(
            validate_clone_flags(n::CLONE_THREAD | n::CLONE_SIGHAND | n::CLONE_VM, 0, 0),
            Ok((0, n::CLONE_THREAD | n::CLONE_SIGHAND | n::CLONE_VM))
        );
        assert_eq!(
            validate_clone_flags(n::CLONE_SIGHAND, 0, 0),
            Err(crate::syscall::err::EINVAL)
        );

        // A tid flag without a place to put the tid is refused.
        assert_eq!(
            validate_clone_flags(n::CLONE_PARENT_SETTID, 0, 0),
            Err(crate::syscall::err::EINVAL)
        );
        assert_eq!(
            validate_clone_flags(n::CLONE_CHILD_SETTID, 0, 0),
            Err(crate::syscall::err::EINVAL)
        );
        assert_eq!(
            validate_clone_flags(n::CLONE_CHILD_CLEARTID, 0, 0),
            Err(crate::syscall::err::EINVAL)
        );
        assert_eq!(
            validate_clone_flags(n::CLONE_PARENT_SETTID, 0x1000, 0),
            Ok((0, n::CLONE_PARENT_SETTID))
        );
        assert_eq!(
            validate_clone_flags(n::CLONE_CHILD_SETTID, 0, 0x1000),
            Ok((0, n::CLONE_CHILD_SETTID))
        );

        // The historical no-ops musl still sends are accepted, not refused.
        assert_eq!(
            validate_clone_flags(n::CLONE_DETACHED | n::CLONE_UNTRACED | n::CLONE_FILES, 0, 0),
            Ok((0, n::CLONE_DETACHED | n::CLONE_UNTRACED | n::CLONE_FILES))
        );
    }

    /// `clone3(2)`: the struct's size rules and every call the verdict refuses.
    /// One measured case per line on Linux 7.2.11
    /// (the probe_clone3.c/probe_clone3b.c/probe_clone3c.c/probe_clone3d.c/probe_clone3e.c/probe_clone3f.c/probe_clone3g.c probes), because `clone3` is not
    /// `clone` with a struct: it rejects `CLONE_DETACHED`, which `clone(2)` keeps
    /// as a no-op; it does not require the tid pointers, and its `stack` is the *base* of the new
    /// stack rather than the top `clone(2)` names.
    #[test]
    fn clone3_args_are_validated_in_linuxs_order() {
        use crate::syscall::err;
        use crate::syscall::linux::nr as n;

        // The size split is `copy_struct_from_user`: a size too small to be a
        // `clone_args` is EINVAL *before* the pointer is looked at, a larger one
        // reads up to VER2, and clear bytes past VER2 are required.
        assert_eq!(clone3_read_len(0), Err(err::EINVAL));
        assert_eq!(clone3_read_len(63), Err(err::EINVAL));
        assert_eq!(clone3_read_len(CLONE_ARGS_SIZE_VER0), Ok(64));
        assert_eq!(clone3_read_len(CLONE_ARGS_SIZE_VER2), Ok(88));
        assert_eq!(clone3_read_len(256), Ok(88));
        assert!(clone3_tail_is_zero(CLONE_ARGS_SIZE_VER2, |_| 1));
        assert!(clone3_tail_is_zero(96, |_| 0));
        assert!(!clone3_tail_is_zero(96, |at| u8::from(at == 90)));

        // The eleven words decode from the struct's own bytes.
        let mut bytes = [0u8; CLONE_ARGS_SIZE_VER2];
        bytes[..8].copy_from_slice(&0x100u64.to_le_bytes());
        bytes[32..40].copy_from_slice(&64u64.to_le_bytes());
        let decoded = CloneArgs::from_bytes(&bytes);
        assert_eq!(decoded.flags, 0x100);
        assert_eq!(decoded.exit_signal, 64);

        let with = |flags: usize, pidfd: u64| CloneArgs {
            flags: flags as u64,
            pidfd,
            ..Default::default()
        };

        // A bare `clone3` with no stack is the fork shape and is served; a
        // half-set stack pair is refused, and both set means the child starts
        // at `stack + stack_size`.
        assert_eq!(clone3_verdict(&with(0, 0)).map(|p| p.child_stack), Ok(0));
        let stacked = CloneArgs {
            stack: 0x1000,
            stack_size: 0x2000,
            ..Default::default()
        };
        assert_eq!(clone3_verdict(&stacked).map(|p| p.child_stack), Ok(0x3000));
        assert_eq!(
            clone3_verdict(&CloneArgs {
                stack: 0x1000,
                ..Default::default()
            }),
            Err(err::EINVAL)
        );
        assert_eq!(
            clone3_verdict(&CloneArgs {
                stack_size: 0x1000,
                ..Default::default()
            }),
            Err(err::EINVAL)
        );

        // The exit signal is a field of its own here, 0 through SIGRTMAX.
        assert!(
            clone3_verdict(&CloneArgs {
                exit_signal: 64,
                ..Default::default()
            })
            .is_ok()
        );
        assert_eq!(
            clone3_verdict(&CloneArgs {
                exit_signal: 65,
                ..Default::default()
            }),
            Err(err::EINVAL)
        );

        // `CLONE_CHILD_SETTID` is a clone3 flag; `CLONE_DETACHED` is not.
        assert!(clone3_verdict(&with(n::CLONE_CHILD_SETTID, 0)).is_ok());
        assert!(clone3_verdict(&with(n::CLONE_CHILD_SETTID | n::CLONE_VM, 0)).is_ok());
        assert_eq!(
            clone3_verdict(&with(n::CLONE_DETACHED, 0)),
            Err(err::EINVAL)
        );
        // Unknown bits stay this kernel's designed EINVAL.
        assert_eq!(
            clone3_verdict(&with(n::CLONE_VM | (1 << 44), 0)),
            Err(err::EINVAL)
        );
        // The same dependency chain `clone(2)` enforces.
        assert_eq!(clone3_verdict(&with(n::CLONE_SIGHAND, 0)), Err(err::EINVAL));
        assert!(clone3_verdict(&with(n::CLONE_VM | n::CLONE_SIGHAND, 0)).is_ok());
        assert_eq!(
            clone3_verdict(&with(n::CLONE_THREAD | n::CLONE_VM, 0)),
            Err(err::EINVAL)
        );
        assert!(clone3_verdict(&with(n::CLONE_THREAD | n::CLONE_VM | n::CLONE_SIGHAND, 0)).is_ok());

        // `CLONE_PIDFD`: the field is required and the tid write is exclusive.
        assert_eq!(clone3_verdict(&with(n::CLONE_PIDFD, 0)), Err(err::EFAULT));
        let pidfd = with(n::CLONE_PIDFD, 0x1000);
        assert_eq!(clone3_verdict(&pidfd).map(|p| p.pidfd), Ok(0x1000));
        // The two writes may not share a destination.
        assert_eq!(
            clone3_verdict(&CloneArgs {
                flags: (n::CLONE_PIDFD | n::CLONE_PARENT_SETTID) as u64,
                pidfd: 0x1000,
                parent_tid: 0x1000,
                ..Default::default()
            }),
            Err(err::EINVAL)
        );
        assert!(
            clone3_verdict(&CloneArgs {
                flags: (n::CLONE_PIDFD | n::CLONE_PARENT_SETTID) as u64,
                pidfd: 0x1000,
                parent_tid: 0x2000,
                ..Default::default()
            })
            .is_ok()
        );
        // Unlike `clone(2)`, a set `CLONE_PARENT_SETTID` needs no pointer, and
        // `CLONE_CHILD_CLEARTID` needs none either.
        assert!(clone3_verdict(&with(n::CLONE_PARENT_SETTID, 0)).is_ok());
        assert!(clone3_verdict(&with(n::CLONE_PARENT_SETTID | n::CLONE_VM, 0)).is_ok());
        assert!(clone3_verdict(&with(n::CLONE_CHILD_CLEARTID | n::CLONE_VM, 0)).is_ok());

        // `CLONE_INTO_CGROUP` is the flag word's own answer only as far as
        // `EOPNOTSUPP` beside a thread: the descriptor is the handler's
        // question, and the plan carries the word for it.
        let into = CloneArgs {
            flags: n::CLONE_INTO_CGROUP as u64,
            cgroup: 7,
            ..Default::default()
        };
        assert_eq!(clone3_verdict(&into).map(|p| p.cgroup), Ok(7));
        assert_eq!(
            clone3_verdict(&CloneArgs {
                flags: (n::CLONE_INTO_CGROUP | n::CLONE_THREAD | n::CLONE_VM | n::CLONE_SIGHAND)
                    as u64,
                cgroup: 7,
                ..Default::default()
            }),
            Err(err::EOPNOTSUPP),
            "measured: a thread joins its group's cgroup, so there is no target"
        );

        // `set_tid`: the pair rule, the size bound, and the one well-formed
        // entry - which needs a new pid namespace and this kernel's own answer.
        let set_tid = |p: u64, size: u64, flags: usize| CloneArgs {
            flags: flags as u64,
            set_tid: p,
            set_tid_size: size,
            ..Default::default()
        };
        assert!(clone3_verdict(&set_tid(0, 0, 0)).is_ok());
        assert_eq!(clone3_verdict(&set_tid(1, 0, 0)), Err(err::EINVAL));
        assert_eq!(clone3_verdict(&set_tid(0, 1, 0)), Err(err::EINVAL));
        assert_eq!(clone3_verdict(&set_tid(0x1000, 1, 0)), Err(err::EINVAL));
        assert_eq!(
            clone3_verdict(&set_tid(0x1000, 1, n::CLONE_NEWPID)),
            Err(err::EOPNOTSUPP)
        );
        assert_eq!(clone3_verdict(&set_tid(0x1000, 100, 0)), Err(err::EINVAL));

        // `CLONE_CLEAR_SIGHAND` is served now that a plain child inherits its
        // parent's table: it asks the child path for the `exec`-shaped one
        // instead. Beside `CLONE_SIGHAND` it is Linux's measured `EINVAL` -
        // clearing and sharing one table are opposite requests.
        assert!(clone3_verdict(&with(n::CLONE_CLEAR_SIGHAND, 0)).is_ok());
        assert_eq!(
            clone3_verdict(&with(
                n::CLONE_CLEAR_SIGHAND | n::CLONE_SIGHAND | n::CLONE_VM,
                0
            )),
            Err(err::EINVAL)
        );
    }

    /// `unshare(2)`: which words are granted, which are refused and why, and -
    /// the half a caller cannot recover from - that a refusal decides before
    /// anything is unshared.
    ///
    /// Every row below is a line of the plan's §6.3 record, and the two that
    /// changed this pass are the ones worth reading: `CLONE_NEWUTS` used to be
    /// `EOPNOTSUPP` for everybody and is now served, and the *word* that mixes a
    /// served namespace with an unserved one is refused whole rather than
    /// half-applied.
    #[test]
    fn setns_takes_zero_or_its_own_kind_and_refuses_the_rest_with_einval() {
        // The measured set, in one place: 0 is "whatever the descriptor names",
        // the descriptor's own bit is the request, and everything else - a
        // sibling kind's bit, two of them, or a word that is no namespace bit -
        // is EINVAL rather than the capability's EPERM (which is the next
        // question a host answers for the *matching* bit).
        assert_eq!(
            setns_verdict(crate::vfs::ns::Kind::Mount, 0),
            Ok(crate::vfs::ns::Kind::Mount)
        );
        assert_eq!(
            setns_verdict(
                crate::vfs::ns::Kind::Mount,
                crate::vfs::ns::Kind::Mount.flag()
            ),
            Ok(crate::vfs::ns::Kind::Mount)
        );
        assert_eq!(
            setns_verdict(crate::vfs::ns::Kind::Uts, crate::vfs::ns::Kind::Uts.flag()),
            Ok(crate::vfs::ns::Kind::Uts)
        );
        assert_eq!(
            setns_verdict(
                crate::vfs::ns::Kind::Mount,
                crate::vfs::ns::Kind::Uts.flag()
            ),
            Err(crate::syscall::err::EINVAL)
        );
        assert_eq!(
            setns_verdict(
                crate::vfs::ns::Kind::Mount,
                crate::vfs::ns::Kind::Mount.flag() | crate::vfs::ns::Kind::Uts.flag()
            ),
            Err(crate::syscall::err::EINVAL)
        );
        assert_eq!(
            setns_verdict(crate::vfs::ns::Kind::Uts, 0x1000_0000),
            Err(crate::syscall::err::EINVAL)
        );
        assert_eq!(
            setns_verdict(
                crate::vfs::ns::Kind::Uts,
                crate::syscall::linux::nr::CLONE_NEWPID
            ),
            Err(crate::syscall::err::EINVAL)
        );
    }

    #[test]
    fn unshare_grants_only_what_it_can_copy_and_refuses_the_rest_whole() {
        use crate::syscall::err;
        use crate::syscall::linux::nr as n;

        // Nothing asked, nothing done - and this is Linux's answer too.
        assert_eq!(unshare_verdict(0, true, false), Ok(0));
        assert_eq!(unshare_verdict(0, false, false), Ok(0));

        // The three served namespaces — the names, the mount table and the
        // numbers (§6.3's ladder): each granted with the privilege, refused
        // without it, and the verdict names the bits so the handler copies
        // exactly what was granted.
        assert_eq!(
            unshare_verdict(n::CLONE_NEWUTS, true, false),
            Ok(n::CLONE_NEWUTS)
        );
        assert_eq!(
            unshare_verdict(n::CLONE_NEWUTS, false, false),
            Err(err::EPERM)
        );
        assert_eq!(
            unshare_verdict(n::CLONE_NEWNS, true, false),
            Ok(n::CLONE_NEWNS)
        );
        assert_eq!(
            unshare_verdict(n::CLONE_NEWNS, false, false),
            Err(err::EPERM)
        );
        // The third rung: `unshare(CLONE_NEWPID)` renumbers the caller's
        // children. Granting it is `Ok` with the bit, and the *handler* is what
        // decides that only the children move (`sched::unshare_pid`).
        assert_eq!(
            unshare_verdict(n::CLONE_NEWPID, true, false),
            Ok(n::CLONE_NEWPID)
        );
        assert_eq!(
            unshare_verdict(n::CLONE_NEWPID, false, false),
            Err(err::EPERM)
        );
        assert_eq!(
            unshare_verdict(
                n::CLONE_NEWUTS | n::CLONE_NEWNS | n::CLONE_NEWPID,
                true,
                false
            ),
            Ok(n::CLONE_NEWUTS | n::CLONE_NEWNS | n::CLONE_NEWPID)
        );
        // The fourth rung: `unshare(CLONE_NEWNET)` moves the *caller* into a new
        // stack — Linux's rule for this kind, and the opposite of PID's — which
        // the handler does with `sched::set_net_ns`. A task that takes one keeps
        // its sockets, because each remembers the stack it was made in.
        assert_eq!(
            unshare_verdict(n::CLONE_NEWNET, true, false),
            Ok(n::CLONE_NEWNET)
        );
        assert_eq!(
            unshare_verdict(n::CLONE_NEWNET, false, false),
            Err(err::EPERM)
        );
        // A *gated* kind asked by an unprivileged caller answers `EPERM`, not
        // `EOPNOTSUPP` — Linux's order, measured, and the reason the two checks
        // sit in this sequence above. IPC is gated like the rest, so the answer
        // stayed the same when it graduated from unserved to served; what moved
        // is the reason, and the privileged arm below.
        assert_eq!(
            unshare_verdict(n::CLONE_NEWIPC, false, false),
            Err(err::EPERM)
        );
        // Both at once answers both: nothing about one gates the other.
        assert_eq!(
            unshare_verdict(n::CLONE_NEWUTS | n::CLONE_NEWNS, true, false),
            Ok(n::CLONE_NEWUTS | n::CLONE_NEWNS)
        );

        // The sixth rung: `unshare(CLONE_NEWUSER)`, and **the bit that needs no
        // capability** - the one place the privilege gate does not reach, because
        // making a user namespace *is* the grant. Measured: an unprivileged
        // caller's `unshare(CLONE_NEWUSER)` answers `0` (§6.3). That is why the
        // word is `Ok` for a caller with no `CAP_SYS_ADMIN` as well as for root.
        assert_eq!(
            unshare_verdict(n::CLONE_NEWUSER, true, false),
            Ok(n::CLONE_NEWUSER)
        );
        assert_eq!(
            unshare_verdict(n::CLONE_NEWUSER, false, false),
            Ok(n::CLONE_NEWUSER),
            "the one kind the capability gate does not cover"
        );
        // ...but a word mixing it with a gated kind still needs the capability
        // for the gated half, so the whole word is refused.
        assert_eq!(
            unshare_verdict(n::CLONE_NEWUSER | n::CLONE_NEWUTS, false, false),
            Err(err::EPERM)
        );

        // The seventh rung: `unshare(CLONE_NEWIPC)`. Gated like the rest (the
        // arm above pins the unprivileged answer), and served for a privileged
        // caller - the shape every kind but USER has.
        assert_eq!(
            unshare_verdict(n::CLONE_NEWIPC, true, false),
            Ok(n::CLONE_NEWIPC)
        );

        // The whole served set is one word, too: nothing about any of the seven
        // gates another.
        let all_seven = n::CLONE_NEWUTS
            | n::CLONE_NEWNS
            | n::CLONE_NEWPID
            | n::CLONE_NEWNET
            | n::CLONE_NEWTIME
            | n::CLONE_NEWUSER
            | n::CLONE_NEWIPC;
        assert_eq!(
            unshare_verdict(n::CLONE_NEWTIME, true, false),
            Ok(n::CLONE_NEWTIME)
        );
        assert_eq!(unshare_verdict(all_seven, true, false), Ok(all_seven));

        // The served set is now the whole of `namespaces(7)`'s eight: CGROUP
        // was the last rung, and it graduated with the tree it views
        // (`src/vfs/cgroupfs.rs`, 2026-10-25). PID, NET, TIME, USER and IPC
        // left this list when they were built - the shape §6.3 records over
        // and over: a test that hardcodes the served set goes red the moment
        // the set grows, and the *expectation* moves with the measurement,
        // never the other way round. CGROUP's own graduation is pinned
        // beside the kind's: `unshare(CLONE_NEWCGROUP)` answers `0` for a
        // privileged caller and `EPERM` without the capability, in Linux's
        // order.
        assert_eq!(
            unshare_verdict(n::CLONE_NEWCGROUP, true, false),
            Ok(n::CLONE_NEWCGROUP)
        );
        assert_eq!(
            unshare_verdict(n::CLONE_NEWCGROUP, false, false),
            Err(err::EPERM),
            "the privilege is consulted before the kind is — Linux's order"
        );

        // The pair that graduated: two served kinds together, both back.
        assert_eq!(
            unshare_verdict(n::CLONE_NEWIPC | n::CLONE_NEWPID, true, false),
            Ok(n::CLONE_NEWIPC | n::CLONE_NEWPID)
        );
        // And the newest kind alongside an older one: both granted.
        assert_eq!(
            unshare_verdict(n::CLONE_NEWPID | n::CLONE_NEWCGROUP, true, false),
            Ok(n::CLONE_NEWPID | n::CLONE_NEWCGROUP)
        );

        // The thread-group flags on a single-threaded caller: every one of them
        // is Linux's `0` (measured), and the two this kernel *splits* are named
        // back so the handler copies exactly those slots. The other four are
        // nothing to do and come back as no bits at all - which is what keeps a
        // no-op from being acted on.
        assert_eq!(unshare_verdict(n::CLONE_THREAD, true, false), Ok(0));
        assert_eq!(
            unshare_verdict(n::CLONE_VM | n::CLONE_FS | n::CLONE_FILES, false, false),
            Ok(n::CLONE_FS | n::CLONE_FILES)
        );
        assert_eq!(unshare_verdict(n::CLONE_SYSVSEM, true, false), Ok(0));
        assert_eq!(
            unshare_verdict(n::CLONE_NEWUTS | n::CLONE_FILES, true, false),
            Ok(n::CLONE_NEWUTS | n::CLONE_FILES)
        );

        // A bit that is neither is `EINVAL`, and it outranks a namespace beside
        // it - measured on a real kernel, where `CLONE_PIDFD|CLONE_NEWNS` is
        // `EINVAL` rather than the namespace's `EPERM`.
        assert_eq!(unshare_verdict(0x1, true, false), Err(err::EINVAL));
        assert_eq!(
            unshare_verdict(n::CLONE_SETTLS, true, false),
            Err(err::EINVAL)
        );
        assert_eq!(
            unshare_verdict(n::CLONE_NEWNS | 0x1000, true, false),
            Err(err::EINVAL)
        );
        assert_eq!(
            unshare_verdict(n::CLONE_NEWUTS | 0x1000, true, false),
            Err(err::EINVAL),
            "an invalid bit is decided before a grant"
        );
    }

    /// The three thread-group flags a *sibling* makes impossible, and the three
    /// it does not - Linux's `check_unshare_flags`, measured on a current host
    /// (7.2.9) one child per flag, alone and with a live thread.
    ///
    /// The measurement is the whole rule, and it is asymmetric in a way a
    /// recalled answer gets wrong: `CLONE_FS` and `CLONE_FILES` are *served*
    /// with a sibling (Linux copies the caller's slot, and so does this kernel),
    /// while `CLONE_VM`, `CLONE_SIGHAND` and `CLONE_THREAD` are refused `EINVAL`
    /// because the address space or the handler table really is shared. A test
    /// that swept all six together would pin the wrong thing twice over.
    #[test]
    fn a_sibling_makes_only_the_unsplittable_flags_einval() {
        use crate::syscall::err;
        use crate::syscall::linux::nr as n;

        for bit in [n::CLONE_VM, n::CLONE_SIGHAND, n::CLONE_THREAD] {
            assert_eq!(
                unshare_verdict(bit, true, false),
                Ok(0),
                "{bit:#x} was refused with no sibling to split from"
            );
            assert_eq!(
                unshare_verdict(bit, true, true),
                Err(err::EINVAL),
                "{bit:#x} was granted to a caller with a sibling"
            );
        }
        // The three that are served either way, and still named back for the two
        // the handler has to split.
        assert_eq!(
            unshare_verdict(n::CLONE_FS | n::CLONE_FILES, true, true),
            Ok(n::CLONE_FS | n::CLONE_FILES)
        );
        assert_eq!(unshare_verdict(n::CLONE_SYSVSEM, true, true), Ok(0));

        // A sibling says nothing about a namespace: the two questions are
        // independent, and Linux's own order puts the `EINVAL` above the
        // privilege check - so a mixed word from an unprivileged caller with a
        // sibling is `EINVAL` and not the namespace's `EPERM`.
        assert_eq!(
            unshare_verdict(n::CLONE_NEWUTS, true, true),
            Ok(n::CLONE_NEWUTS)
        );
        assert_eq!(
            unshare_verdict(n::CLONE_THREAD | n::CLONE_NEWPID, false, true),
            Err(err::EINVAL),
            "the sibling refusal is decided before the privilege, as Linux's is"
        );
    }

    /// `reboot(2)`: the five magic words, and nothing else.
    #[test]
    fn reboot_commands_are_the_five_magic_words() {
        // The values are the ABI - not flag bits, each its own sentence.
        assert_eq!(RB_DISABLE_CAD, 0x0000_0000);
        assert_eq!(RB_ENABLE_CAD, 0x89ab_cdef);
        assert_eq!(RB_AUTOBOOT, 0x0123_4567);
        assert_eq!(RB_HALT_SYSTEM, 0xcdef_0123);
        assert_eq!(RB_POWER_OFF, 0x4321_fedc);

        assert_eq!(reboot_classify(RB_DISABLE_CAD), RebootCmd::Policy);
        assert_eq!(reboot_classify(RB_ENABLE_CAD), RebootCmd::Policy);
        assert_eq!(reboot_classify(RB_AUTOBOOT), RebootCmd::Stop);
        assert_eq!(reboot_classify(RB_HALT_SYSTEM), RebootCmd::Stop);
        assert_eq!(reboot_classify(RB_POWER_OFF), RebootCmd::Stop);
        assert_eq!(reboot_classify(0xdead_beef), RebootCmd::Unknown);
    }

    /// `reboot(2)` takes `magic, magic2, cmd, arg`, so the command word is the
    /// **third** argument. `poweroff -f` sends the magics musl wraps around the
    /// command, and a handler that classified `args[0]` read `LINUX_REBOOT_MAGIC1`
    /// instead - answered `EINVAL`, printed "Invalid argument", and left the
    /// machine (and every test run after it) hanging.
    #[test]
    fn reboot_reads_its_command_from_the_third_argument() {
        let call = |magic: usize, magic2: usize, cmd: usize| [magic, magic2, cmd, 0, 0, 0];

        assert_eq!(
            reboot_command(call(RB_MAGIC1, RB_MAGIC2, RB_POWER_OFF)),
            Ok(RebootCmd::Stop)
        );
        assert_eq!(
            reboot_command(call(RB_MAGIC1, RB_MAGIC2, RB_HALT_SYSTEM)),
            Ok(RebootCmd::Stop)
        );
        assert_eq!(
            reboot_command(call(RB_MAGIC1, RB_MAGIC2, RB_ENABLE_CAD)),
            Ok(RebootCmd::Policy)
        );
        // The magic words come first: a call that does not name them is
        // refused before its command is looked at, which is how the shape
        // above gets noticed instead of silently classifying the wrong word.
        assert_eq!(
            reboot_command(call(RB_POWER_OFF, RB_MAGIC2, RB_POWER_OFF)),
            Err(err::EINVAL)
        );
        assert_eq!(
            reboot_command(call(RB_MAGIC1, 0, RB_POWER_OFF)),
            Err(err::EINVAL)
        );
        // A magic-named call asking for something no kernel knows.
        assert_eq!(
            reboot_command(call(RB_MAGIC1, RB_MAGIC2, 0xdead_beef)),
            Err(err::EINVAL)
        );
        // The two older `magic2` values Linux still accepts.
        assert_eq!(
            reboot_command(call(RB_MAGIC1, 0x2011_2000, RB_AUTOBOOT)),
            Ok(RebootCmd::Stop)
        );
        assert_eq!(
            reboot_command(call(RB_MAGIC1, 0x0511_1996, RB_AUTOBOOT)),
            Ok(RebootCmd::Stop)
        );
    }

    /// `reboot(2)`'s words are 32 bits wide, because Linux's own entry point
    /// declares them that way: `reboot(int magic1, int magic2, unsigned int
    /// cmd, void *arg)`. A 64-bit trap hands the kernel 64-bit registers, and
    /// what the *libc* puts in them is decided by its prototype - musl's is
    /// `reboot(int type)`, so every word at or above `2^31` arrives
    /// sign-extended. Reading the full word turned that extension into a
    /// different command: measured on both machines, `CAD_OFF` (zero) was
    /// served and `CAD_ON` (`0x89abcdef`) was `EINVAL`, which is half of what
    /// busybox `init` asks for and all of what `halt -f` asks for.
    #[test]
    fn reboot_reads_its_words_as_linux_narrows_them() {
        let call = |magic: usize, magic2: usize, cmd: usize| [magic, magic2, cmd, 0, 0, 0];
        /// A word above `2^31` as a libc's `int` parameter lands in the
        /// register: the low 32 bits, sign-extended.
        fn as_a_signed_int_reaches(word: usize) -> usize {
            (word as u32 as i32 as i64) as usize
        }

        // The extension is real for the three words that have it - otherwise
        // this test would pass on an implementation that narrows nothing.
        for word in [RB_ENABLE_CAD, RB_HALT_SYSTEM] {
            assert_ne!(
                as_a_signed_int_reaches(word),
                word,
                "word {word:#x} is above 2^31, so its sign extension differs"
            );
        }

        assert_eq!(
            reboot_command(call(
                RB_MAGIC1,
                RB_MAGIC2,
                as_a_signed_int_reaches(RB_ENABLE_CAD)
            )),
            Ok(RebootCmd::Policy)
        );
        assert_eq!(
            reboot_command(call(
                RB_MAGIC1,
                RB_MAGIC2,
                as_a_signed_int_reaches(RB_HALT_SYSTEM)
            )),
            Ok(RebootCmd::Stop)
        );
        // `poweroff -f`'s word is below `2^31`, so it arrives unextended and
        // must keep working - the narrowing must not break the common case.
        assert_eq!(
            reboot_command(call(RB_MAGIC1, RB_MAGIC2, RB_POWER_OFF)),
            Ok(RebootCmd::Stop)
        );
        // The magic words are narrowed the same way: a caller that passes them
        // through an `int` reaches the same classification.
        assert_eq!(
            reboot_command(call(
                as_a_signed_int_reaches(RB_MAGIC1),
                as_a_signed_int_reaches(RB_MAGIC2),
                RB_AUTOBOOT
            )),
            Ok(RebootCmd::Stop)
        );
        // A word nobody knows is still `EINVAL`, extension or not.
        assert_eq!(
            reboot_command(call(
                RB_MAGIC1,
                RB_MAGIC2,
                as_a_signed_int_reaches(0xdead_beef)
            )),
            Err(err::EINVAL)
        );
    }

    /// `nanosleep(2)`: `tv_nsec` below a billion, sub-second truncation.
    #[test]
    fn nanosleep_validates_nsec_and_truncates_the_subsecond() {
        assert_eq!(nanosleep_ms(0, 0), Ok(0));
        assert_eq!(nanosleep_ms(2, 0), Ok(2000));
        // 999_999 ns is no whole millisecond: the request truncates.
        assert_eq!(nanosleep_ms(1, 999_999), Ok(1000));
        assert_eq!(nanosleep_ms(1, 1_500_000), Ok(1001));
        // The one field the man page validates.
        assert_eq!(
            nanosleep_ms(0, 1_000_000_000),
            Err(crate::syscall::err::EINVAL)
        );
        // Linux's `timespec64_valid`: a negative second is EINVAL, not a
        // wrap into ~2^64 seconds (the endless park this used to be), and so
        // is a second the kernel's time type cannot name.
        assert_eq!(nanosleep_ms(-1, 0), Err(crate::syscall::err::EINVAL));
        assert_eq!(nanosleep_ms(0, -1), Err(crate::syscall::err::EINVAL));
        assert_eq!(
            nanosleep_ms(KTIME_SEC_MAX + 1, 0),
            Err(crate::syscall::err::EINVAL)
        );
        assert_eq!(
            nanosleep_ms(KTIME_SEC_MAX, 0),
            Ok(KTIME_SEC_MAX as u64 * 1000)
        );
    }

    /// `ppoll(2)`: like `nanosleep`'s validation, but the sub-second field
    /// rounds up - a timeout is a lower bound on the wait.
    #[test]
    fn ppoll_validates_nsec_and_rounds_the_subsecond_up() {
        assert_eq!(ppoll_ms(0, 0), Ok(0));
        assert_eq!(ppoll_ms(1, 500_000_000), Ok(1500));
        // One nanosecond is still a wait: div_ceil, not truncation.
        assert_eq!(ppoll_ms(1, 1), Ok(1001));
        assert_eq!(ppoll_ms(0, 999_999_999), Ok(1000));
        assert_eq!(ppoll_ms(1, 1_000_000_000), Err(crate::syscall::err::EINVAL));
        // The same `timespec64_valid` rule as `nanosleep`: a negative second
        // is EINVAL rather than an endless poll.
        assert_eq!(ppoll_ms(-1, 0), Err(crate::syscall::err::EINVAL));
        assert_eq!(
            ppoll_ms(KTIME_SEC_MAX + 1, 0),
            Err(crate::syscall::err::EINVAL)
        );
    }

    /// `timer_settime(2)`: a `struct timespec` to ticks at the machine's
    /// 250 Hz, validated like Linux's and rounded up - an armed timer must
    /// never fire before the duration its caller named has passed.
    #[test]
    fn a_timer_timespec_validates_and_rounds_up_to_whole_ticks() {
        // The PIT's rate, spelled here rather than read from `arch` because
        // this module is host-compiled and `arch` is not; the machine-side
        // callers pass `arch::timer::TICK_HZ`, which is this number.
        const HZ: u64 = 250;
        // Zero is the disarm spelling, not an error - the caller decides.
        assert_eq!(timespec_ticks(0, 0, HZ), Ok(0));
        // A whole second is exactly HZ ticks.
        assert_eq!(timespec_ticks(2, 0, HZ), Ok(2 * HZ));
        // 50 ms at 250 Hz is 12.5 ticks: the answer is 13, never 12, because
        // 12 ticks would fire half a millisecond early. vim arms 50 ms
        // timeouts and a timer that fires early is one that never times out.
        assert_eq!(timespec_ticks(0, 50_000_000, HZ), Ok(13));
        // 4 ms is exactly one tick; 4 ms minus one nanosecond is still two -
        // rounding up is the whole point.
        assert_eq!(timespec_ticks(0, 4_000_000, HZ), Ok(1));
        assert_eq!(timespec_ticks(0, 3_999_999, HZ), Ok(1));
        // The man page's EINVALs: a negative second, a nanosecond at or past
        // a billion, a negative nanosecond.
        assert_eq!(timespec_ticks(-1, 0, HZ), Err(crate::syscall::err::EINVAL));
        assert_eq!(
            timespec_ticks(0, 1_000_000_000, HZ),
            Err(crate::syscall::err::EINVAL)
        );
        assert_eq!(timespec_ticks(0, -1, HZ), Err(crate::syscall::err::EINVAL));
        // A second past `KTIME_SEC_MAX` is EINVAL, as Linux's
        // `timespec64_valid` refuses it; within it, the tick fold saturates.
        assert_eq!(
            timespec_ticks(i64::MAX, 999_999_999, HZ),
            Err(crate::syscall::err::EINVAL)
        );
        assert_eq!(
            timespec_ticks(KTIME_SEC_MAX + 1, 0, HZ),
            Err(crate::syscall::err::EINVAL)
        );
        assert_eq!(
            timespec_ticks(KTIME_SEC_MAX, 0, HZ),
            Ok((KTIME_SEC_MAX as u64).saturating_mul(HZ))
        );
    }

    /// `select(2)`/`pselect6(2)`: the two shapes disagree about a sub-second
    /// field that does not fit its own unit, and both were measured on Linux
    /// 7.2.11 rather than taken from a man page (the t2.c probe,
    /// `t3.c`, `t6.c`).
    #[test]
    fn select_timeouts_are_validated_against_their_own_unit() {
        // pselect6 hands a timespec: nanoseconds, and a full second's worth is
        // the first refusal (`EINVAL`).
        assert_eq!(select_timeout_ms(2, 999_999_999, true), Ok(3000));
        assert_eq!(select_timeout_ms(0, 1, true), Ok(1));
        assert_eq!(
            select_timeout_ms(1, 1_000_000_000, true),
            Err(crate::syscall::err::EINVAL)
        );
        // select hands a timeval: microseconds, and an over-unit field is
        // **folded into the seconds** rather than refused - `{0, 2_000_000}`
        // parks for 2.002 s on Linux, and `{1, 1_000_000}` is two seconds.
        assert_eq!(select_timeout_ms(1, 500, false), Ok(1001));
        assert_eq!(select_timeout_ms(1, 1_000_000, false), Ok(2000));
        assert_eq!(select_timeout_ms(1, 999_999, false), Ok(2000));
        assert_eq!(select_timeout_ms(0, 2_000_000, false), Ok(2000));
        assert_eq!(select_timeout_ms(0, 4_000_000, false), Ok(4000));
        // Both refuse a negative field: Linux answers `EINVAL` for a negative
        // `tv_sec` and for a negative `tv_usec`.
        assert_eq!(
            select_timeout_ms(-1, 0, false),
            Err(crate::syscall::err::EINVAL)
        );
        assert_eq!(
            select_timeout_ms(0, -1, false),
            Err(crate::syscall::err::EINVAL)
        );
        assert_eq!(
            select_timeout_ms(0, -1, true),
            Err(crate::syscall::err::EINVAL)
        );
        // There is no upper bound: Linux accepts `LLONG_MAX` seconds and a
        // `tv_usec` of 1e18, and the wait is simply unreachable. Saturate
        // rather than wrap, or an eternity becomes an instant.
        assert_eq!(select_timeout_ms(i64::MAX, 0, false), Ok(u64::MAX));
        assert_eq!(select_timeout_ms(1 << 43, 0, true), Ok((1 << 43) * 1000));
        assert_eq!(
            select_timeout_ms((1 << 43) - 1, 0, false),
            Ok(((1 << 43) - 1) * 1000)
        );
    }

    /// `setitimer(2)`: each `tv_usec` must stay below a second's worth; a
    /// zero `it_value` is the disarm spelling, not an error.
    #[test]
    fn itimerval_fields_are_validated_per_field() {
        assert_eq!(itimerval_ms(1, 500_000, 0, 0), Ok((1500, 0)));
        assert_eq!(itimerval_ms(0, 999_999, 2, 1), Ok((1000, 2001)));
        assert_eq!(
            itimerval_ms(0, 1_000_000, 0, 0),
            Err(crate::syscall::err::EINVAL)
        );
        assert_eq!(
            itimerval_ms(0, 0, 0, 1_000_000),
            Err(crate::syscall::err::EINVAL)
        );
        // A zero timer is how a caller disarms: a valid (0, 0) answer.
        assert_eq!(itimerval_ms(0, 0, 0, 0), Ok((0, 0)));
        // The same `timeval_valid` rule: a negative second is EINVAL, not a
        // wrap into an almost-endless timer.
        assert_eq!(itimerval_ms(-1, 0, 0, 0), Err(crate::syscall::err::EINVAL));
        assert_eq!(
            itimerval_ms(0, 0, KTIME_SEC_MAX + 1, 0),
            Err(crate::syscall::err::EINVAL)
        );
    }

    /// `prctl(2)`: the name pair round-trips through the `comm` slot - a name
    /// `PR_SET_NAME` stores is what `PR_GET_NAME` hands back; a null faults for
    /// both, an unterminated name is refused, and an unmodelled option is still
    /// accepted rather than refused.
    #[test]
    fn prctl_stores_and_reports_the_process_name() {
        const PR_SET_NAME: usize = 15;
        const PR_GET_NAME: usize = 16;

        // A terminated name copies in and reads back verbatim, NUL-padded.
        let mut src = [0u8; 16];
        src[..6].copy_from_slice(b"worker");
        assert_eq!(
            handle_prctl([PR_SET_NAME, src.as_ptr() as usize, 0, 0, 0, 0]),
            0
        );

        let mut buf = [0xABu8; 16];
        assert_eq!(
            handle_prctl([PR_GET_NAME, buf.as_mut_ptr() as usize, 0, 0, 0, 0]),
            0
        );
        assert_eq!(&buf[..6], b"worker", "the name round-trips");
        assert_eq!(buf[6], 0, "the slot past the name is the terminator");

        // A null buffer faults in either direction.
        assert_eq!(handle_prctl([PR_GET_NAME, 0, 0, 0, 0, 0]), err::EFAULT);
        assert_eq!(handle_prctl([PR_SET_NAME, 0, 0, 0, 0, 0]), err::EFAULT);

        // A name with no NUL inside the sixteen-byte slot is *truncated and
        // accepted*, not refused: measured on Linux, sixteen `'a'` with a non-NUL
        // seventeenth answers `0` and `PR_GET_NAME` then reads back fifteen
        // characters. The arm used to answer `EFAULT`, which sends a caller that
        // named itself sixteen bytes long down a fallback it would not take on
        // Linux.
        let long = [b'x'; 17];
        assert_eq!(
            handle_prctl([PR_SET_NAME, long.as_ptr() as usize, 0, 0, 0, 0]),
            0,
            "an unterminated-in-slot name is accepted"
        );
        let mut buf = [0xABu8; 16];
        assert_eq!(
            handle_prctl([PR_GET_NAME, buf.as_mut_ptr() as usize, 0, 0, 0, 0]),
            0
        );
        assert_eq!(
            &buf[..15],
            &[b'x'; 15],
            "fifteen characters survive the cut"
        );
        assert_eq!(buf[15], 0, "and the slot's last byte is the terminator");

        // An option this kernel does not model is refused with `EINVAL`, the
        // way Linux's `prctl` default arm answers a number it does not know -
        // never the old accepted-and-dropped `0` that claimed a thing it did not do.
        assert_eq!(
            handle_prctl([0x1337, 0, 0, 0, 0, 0]),
            crate::syscall::err::EINVAL
        );
    }

    /// The `PR_SET_SECCOMP` / `PR_GET_SECCOMP` pair latches strict mode the
    /// same one-way way the `seccomp(2)` syscall does, and refuses a filter
    /// mode asked for with no program to install.
    #[test]
    fn prctl_seccomp_latches_strict_and_refuses_a_filter_with_no_program() {
        const PR_GET_SECCOMP: usize = 21;
        const PR_SET_SECCOMP: usize = 22;
        const STRICT: usize = 1;
        const FILTER: usize = 2;

        // Asking to enter the filter mode with no program to install is refused
        // rather than ignored: a caller that believes it installed a BPF program
        // must not be left thinking it is confined. What it is refused *with*
        // is a bad-pointer error rather than "unsupported" - the mode exists now,
        // and the interpreter behind it is argued with in `seccomp`'s tests.
        //
        // A real install is deliberately not done here: the host harness keeps
        // one filter list for the whole test binary, so a filter installed by
        // this test would change the answer every later test in the binary reads
        // back from `PR_GET_SECCOMP`.
        assert_eq!(
            handle_prctl([PR_SET_SECCOMP, FILTER, 0, 0, 0, 0]),
            crate::syscall::err::EFAULT
        );

        // Strict mode takes, the read-back says so, and it stays said - the
        // latch has no off switch.
        assert_eq!(handle_prctl([PR_SET_SECCOMP, STRICT, 0, 0, 0, 0]), 0);
        assert_eq!(handle_prctl([PR_GET_SECCOMP, 0, 0, 0, 0, 0]), 1);
        assert_eq!(handle_prctl([PR_GET_SECCOMP, 0, 0, 0, 0, 0]), 1);
    }

    /// `umask(2)`: the previous mask is the answer, and only the low
    /// nine permission bits of the request are kept.
    #[test]
    fn umask_reports_the_previous_mask_and_keeps_nine_bits() {
        // Init's own call, against the 0o022 the kernel starts with.
        assert_eq!(handle_umask([0o022, 0, 0, 0, 0, 0]), 0o022);
        assert_eq!(handle_umask([0o027, 0, 0, 0, 0, 0]), 0o022);
        assert_eq!(handle_umask([0, 0, 0, 0, 0, 0]), 0o027);
        // Bits above the permission word do not exist in a mask: measured on
        // Linux 7.2.11, `umask(017777)` stores 0777.
        assert_eq!(handle_umask([0o7777, 0, 0, 0, 0, 0]), 0);
        assert_eq!(handle_umask([0o17777, 0, 0, 0, 0, 0]), 0o777);
        // Leave the conventional 0o022 in place for whoever reads next.
        handle_umask([0o022, 0, 0, 0, 0, 0]);
    }

    /// `getrandom(2)`: the full length is the answer, zero asks for
    /// nothing, and two draws differ - the one property the generator owes.
    #[test]
    fn getrandom_fills_the_buffer_and_answers_its_length() {
        let mut a = [0u8; 64];
        let mut b = [0u8; 64];
        let args = [a.as_mut_ptr() as usize, 64, 0, 0, 0, 0];
        assert_eq!(handle_getrandom(args, false), 64);
        let args = [b.as_mut_ptr() as usize, 64, 0, 0, 0, 0];
        assert_eq!(handle_getrandom(args, false), 64);
        assert_ne!(a, b, "two draws of 64 bytes must differ");
        assert!(a.iter().any(|&x| x != 0));

        // A zero length asks for nothing and costs nothing.
        assert_eq!(
            handle_getrandom([a.as_mut_ptr() as usize, 0, 0, 0, 0, 0], false),
            0
        );
        // GRND_RANDOM / GRND_NONBLOCK change nothing: the generator is
        // always ready and never blocks, which is what both ask about.
        let args = [a.as_mut_ptr() as usize, 8, 1 | 2, 0, 0, 0];
        assert_eq!(handle_getrandom(args, false), 8);
        // The flag word is a closed set: a bit outside {NONBLOCK, RANDOM,
        // AUTOCONF} is EINVAL, checked before the zero-length short-circuit.
        // Both counterfactual - the old handler discarded `flags`.
        assert_eq!(
            handle_getrandom([a.as_mut_ptr() as usize, 8, 0x100, 0, 0, 0], false),
            err::EINVAL,
            "an unknown GRND_* bit is EINVAL"
        );
        assert_eq!(
            handle_getrandom([a.as_mut_ptr() as usize, 0, 0x100, 0, 0, 0], false),
            err::EINVAL,
            "flags are checked before the len==0 short-circuit"
        );
        // The new GRND_AUTOCONF bit is accepted (measured on the host).
        assert_eq!(
            handle_getrandom([a.as_mut_ptr() as usize, 8, 4, 0, 0, 0], false),
            8,
            "GRND_AUTOCONF is a known bit and is accepted"
        );
    }

    /// `getrlimit(2)`/`prlimit64(2)`: the resources a static binary reads -
    /// an 8 MiB stack, a descriptor ceiling, a process ceiling, the queued-signal
    /// bound, infinity for the rest - written as the `rlim_cur, rlim_max` pair
    /// the struct spells, with `EINVAL` past the table.
    #[test]
    fn rlimits_report_the_startup_defaults_and_refuse_unknown_rows() {
        let mut buf;
        let pair = |resource: usize, out: usize| {
            let args = [0, resource, 0, out, 0, 0];
            (
                handle_prlimit64(args, false),
                handle_getrlimit([resource, out, 0, 0, 0, 0], false),
            )
        };
        let words = |b: &[u8]| {
            (
                u64::from_le_bytes(b[0..8].try_into().unwrap()),
                u64::from_le_bytes(b[8..16].try_into().unwrap()),
            )
        };

        // RLIMIT_STACK (3): 8 MiB, hard and soft.
        buf = [0u8; 16];
        assert_eq!(pair(3, buf.as_mut_ptr() as usize), (0, 0));
        assert_eq!(words(&buf), (8 * 1024 * 1024, 8 * 1024 * 1024));
        // RLIMIT_NOFILE (7): 1024 soft, MAX_NOFILE hard.
        buf = [0u8; 16];
        assert_eq!(pair(7, buf.as_mut_ptr() as usize), (0, 0));
        assert_eq!(words(&buf), (1024, crate::abi::MAX_NOFILE));
        // RLIMIT_NPROC (6): 4096 both ways.
        buf = [0u8; 16];
        assert_eq!(pair(6, buf.as_mut_ptr() as usize), (0, 0));
        assert_eq!(words(&buf), (4096, 4096));
        // RLIMIT_SIGPENDING (11): the queued real-time records one user may
        // hold. The bound is real here - the records live in a fixed per-task
        // ring - and this is the row a caller's `sigqueue` meets, so it reads
        // the ring's size rather than infinity.
        buf = [0u8; 16];
        assert_eq!(pair(11, buf.as_mut_ptr() as usize), (0, 0));
        assert_eq!(
            words(&buf),
            (
                crate::sched::signal::RT_QUEUE_LEN as u64,
                crate::sched::signal::RT_QUEUE_LEN as u64
            )
        );
        // An unlisted resource reports RLIM_INFINITY both ways.
        buf = [0u8; 16];
        assert_eq!(pair(0, buf.as_mut_ptr() as usize), (0, 0));
        assert_eq!(words(&buf), (u64::MAX, u64::MAX));
        buf = [0u8; 16];
        assert_eq!(pair(15, buf.as_mut_ptr() as usize), (0, 0));
        assert_eq!(words(&buf), (u64::MAX, u64::MAX));

        // Past the table: EINVAL, before any pointer is touched.
        assert_eq!(
            handle_prlimit64([0, 16, 0, buf.as_mut_ptr() as usize, 0, 0], false),
            crate::syscall::err::EINVAL
        );
        assert_eq!(
            handle_getrlimit([16, buf.as_mut_ptr() as usize, 0, 0, 0, 0], false),
            crate::syscall::err::EINVAL
        );

        // A null out-pointer is "not interested", not an error.
        assert_eq!(handle_prlimit64([0, 3, 0, 0, 0, 0], false), 0);
        assert_eq!(handle_getrlimit([3, 0, 0, 0, 0, 0], false), 0);

        // setrlimit rejects an unknown resource first, then a null `rlim`
        // (EFAULT, since a real set dereferences it); the storage lives in the
        // task table, so a host build accepts an in-range set and changes
        // nothing.
        assert_eq!(
            handle_setrlimit([16, 0, 0, 0, 0, 0], false),
            crate::syscall::err::EINVAL
        );
        assert_eq!(
            handle_setrlimit([3, 0, 0, 0, 0, 0], false),
            crate::syscall::err::EFAULT
        );
    }

    /// The `setrlimit` rule, on its own: soft may not exceed hard, and only
    /// root may lift a hard ceiling - lowering is always allowed.
    #[test]
    fn setrlimit_admits_by_privilege() {
        let e_einval = crate::syscall::err::EINVAL;
        let e_eperm = crate::syscall::err::EPERM;
        // Soft above hard is EINVAL, root or not.
        assert_eq!(
            rlimit_admit(
                Rlimit { cur: 10, max: 20 },
                Rlimit { cur: 30, max: 20 },
                true
            )
            .err(),
            Some(e_einval)
        );
        // An unprivileged process may not raise the hard limit...
        assert_eq!(
            rlimit_admit(
                Rlimit { cur: 10, max: 20 },
                Rlimit { cur: 10, max: 40 },
                false
            )
            .err(),
            Some(e_eperm)
        );
        // ...but root may, and anyone may lower it or hold it.
        assert!(
            rlimit_admit(
                Rlimit { cur: 10, max: 20 },
                Rlimit { cur: 10, max: 40 },
                true
            )
            .is_ok()
        );
        assert!(
            rlimit_admit(
                Rlimit { cur: 10, max: 20 },
                Rlimit { cur: 5, max: 10 },
                false
            )
            .is_ok()
        );
        assert!(
            rlimit_admit(
                Rlimit { cur: 20, max: 20 },
                Rlimit { cur: 20, max: 20 },
                false
            )
            .is_ok()
        );
        // The startup table: an 8 MiB stack, and a 1024/MAX_NOFILE descriptor
        // ceiling at RLIMIT_NOFILE's own number (7).
        let d = default_rlimits();
        assert_eq!((d[3].cur, d[3].max), (8 * 1024 * 1024, 8 * 1024 * 1024));
        assert_eq!((d[7].cur, d[7].max), (1024, crate::abi::MAX_NOFILE));
        assert_eq!((d[0].cur, d[0].max), (u64::MAX, u64::MAX));
    }

    /// `RLIMIT_NICE`'s reading half: `can_nice` admits an unprivileged raise
    /// only within the ceiling, and lowering priority is always free. The
    /// vectors are the measured Linux ones (`docs/notes/` §6.94); the end-to-end
    /// guest pin is `t-nice-authority`'s raised-limit section.
    #[test]
    fn nice_raise_reads_the_rlimit_ceiling() {
        // CAP_SYS_NICE raises anything; lowering priority needs no authority.
        assert!(crate::abi::nice_raise_allowed(true, 0, -20, 0));
        assert!(crate::abi::nice_raise_allowed(false, 0, 19, 0));
        assert!(crate::abi::nice_raise_allowed(false, 5, 5, 0));
        // Default RLIMIT_NICE=0: an unprivileged raise is the EACCES direction.
        assert!(!crate::abi::nice_raise_allowed(false, 19, 0, 0));
        assert!(!crate::abi::nice_raise_allowed(false, 0, -5, 0));
        // A raised ceiling admits within it (nice -5 -> rlim 25 <= 25) ...
        assert!(crate::abi::nice_raise_allowed(false, 19, -5, 25));
        assert!(crate::abi::nice_raise_allowed(false, 0, -5, 25));
        // ... and refuses past it (nice -10 -> rlim 30 > 25).
        assert!(!crate::abi::nice_raise_allowed(false, -5, -10, 25));
        // RLIM_INFINITY admits the whole nice range.
        assert!(crate::abi::nice_raise_allowed(
            false,
            0,
            -20,
            crate::abi::RLIM_INFINITY
        ));
    }

    /// `sched_setaffinity(2)`/`sched_getaffinity(2)`: one CPU, so the mask
    /// is bit 0 and the only acceptable pin keeps it; the get half answers
    /// the byte count Linux returns.
    ///
    /// The three length rules here were measured on the host
    /// (the q2.c probe, `r3.c`) rather than assumed, and the two
    /// that used to be the other way round are called out where they sit: a
    /// **short** mask is fine for the setter (Linux reads only the bytes it
    /// was given - `set(len 1, bit 0)` is `0`), while the **getter** needs a
    /// whole number of words and writes only the words it fills, leaving the
    /// rest of the caller's buffer as it was.
    #[test]
    fn affinity_masks_name_every_core_the_machine_brought_up() {
        // The registry is a module global other tests also fill, so this one
        // owns it for the length of the case - and installs four processors, so
        // "every core" is a number the test chose rather than whatever a
        // neighbour left behind.
        let _held = crate::sched::test_lock::take();
        crate::smp::reset();
        crate::smp::install(&[0, 1, 2, 3], 0);
        let mut mask = [0u8; 8];
        // Get: every online core named, byte count is the answer.
        assert_eq!(
            handle_sched_getaffinity([0, 8, mask.as_mut_ptr() as usize, 0, 0, 0]),
            8
        );
        assert_eq!(u64::from_le_bytes(mask), 0b1111);

        // The getter's length is whole words: 4 is short, 12 is not a whole
        // number of them. Both are EINVAL, and both are judged before the pid.
        assert_eq!(
            handle_sched_getaffinity([0, 4, mask.as_mut_ptr() as usize, 0, 0, 0]),
            crate::syscall::err::EINVAL
        );
        assert_eq!(
            handle_sched_getaffinity([0, 12, mask.as_mut_ptr() as usize, 0, 0, 0]),
            crate::syscall::err::EINVAL
        );

        // The setter takes any length from one byte up, because it only reads
        // what the caller gave: this is the request Linux honours (measured
        // `0`, not `EINVAL`) and the one this kernel used to refuse.
        let mut short = [1u8, 0, 0, 0];
        assert_eq!(
            handle_sched_setaffinity([0, 4, short.as_mut_ptr() as usize, 0, 0, 0]),
            0
        );
        let one = [1u8];
        assert_eq!(
            handle_sched_setaffinity([0, 1, one.as_ptr() as usize, 0, 0, 0]),
            0
        );

        // A mask that names no CPU is refused whatever its length.
        let empty = [0u8; 8];
        assert_eq!(
            handle_sched_setaffinity([0, 8, empty.as_ptr() as usize, 0, 0, 0]),
            crate::syscall::err::EINVAL
        );
        assert_eq!(
            handle_sched_setaffinity([0, 0, empty.as_ptr() as usize, 0, 0, 0]),
            crate::syscall::err::EINVAL
        );

        // Set: keeping CPU 0 is fine; asking for a machine that is not here
        // is refused.
        let keep = 1u64.to_le_bytes();
        assert_eq!(
            handle_sched_setaffinity([0, 8, keep.as_ptr() as usize, 0, 0, 0]),
            0
        );
        // A mask that names a core this machine does not have is refused, and
        // one that names any of the four it does is served.
        let elsewhere = (1u64 << 7).to_le_bytes();
        assert_eq!(
            handle_sched_setaffinity([0, 8, elsewhere.as_ptr() as usize, 0, 0, 0]),
            crate::syscall::err::EINVAL
        );
        let core_two = 0b0100u64.to_le_bytes();
        assert_eq!(
            handle_sched_setaffinity([0, 8, core_two.as_ptr() as usize, 0, 0, 0]),
            0
        );

        // A long mask is filled up to the words this machine has and **left
        // alone** after that: Linux wrote 8 bytes into a 16-byte buffer and
        // the other 8 kept the caller's `0xAA` (measured, `r3.c`), so zeroing
        // them here would be a write the caller never asked for.
        let mut long = [0xAAu8; 16];
        assert_eq!(
            handle_sched_getaffinity([0, 16, long.as_mut_ptr() as usize, 0, 0, 0]),
            8
        );
        assert_eq!(u64::from_le_bytes(long[0..8].try_into().unwrap()), 0b1111);
        assert!(long[8..].iter().all(|&b| b == 0xAA));

        // A number that names no live task is ESRCH in both directions, and
        // `-1` is not "the caller" (Linux answers ESRCH for it, measured).
        //
        // Only the machine build can show this: the host stand-in for
        // `resolve_pid` has no task table and answers "yes" for every
        // positive number (it is the identity a never-unshared namespace
        // gives), so a host run cannot tell a resolved number from an
        // unresolved one. That is the stand-in's contract, not a gap in the
        // claim - `t-affinity-rules` is the pin that runs it on the machine.
        if cfg!(target_os = "none") {
            assert_eq!(
                handle_sched_getaffinity([0x7FFF_FFFF, 8, mask.as_mut_ptr() as usize, 0, 0, 0]),
                crate::syscall::err::ESRCH
            );
            assert_eq!(
                handle_sched_setaffinity([0x7FFF_FFFF, 8, keep.as_ptr() as usize, 0, 0, 0]),
                crate::syscall::err::ESRCH
            );
            assert_eq!(
                handle_sched_getaffinity([usize::MAX, 8, mask.as_mut_ptr() as usize, 0, 0, 0]),
                crate::syscall::err::ESRCH
            );
        }
    }

    /// The registration calls a libc's startup makes: `set_robust_list` pins its
    /// length to 24 and its head round-trips through `get_robust_list`. The
    /// robust pair is the point: a `set` that filed nothing and a `get` that only
    /// ever answered `ENOSYS` could not round-trip, so the read half returning
    /// what the write half stored is the contract this pins. (`rseq` is not here
    /// on purpose: the kernel carries no registration for it and the dispatch
    /// answers `ENOSYS`, so there is no handler to unit-test - `t-rseq` pins that
    /// refusal at the syscall boundary.)
    #[test]
    fn startup_registrations_check_their_abi_sizes() {
        assert_eq!(handle_set_robust_list([0x1000, 24, 0, 0, 0, 0]), 0);
        assert_eq!(
            handle_set_robust_list([0x1000, 32, 0, 0, 0, 0]),
            crate::syscall::err::EINVAL
        );

        // The head `set` filed comes back through `get`, with Linux's pinned
        // `sizeof(struct robust_list_head)` = 24 as the length.
        let mut head_out = 0usize;
        let mut len_out = 0usize;
        assert_eq!(
            handle_get_robust_list([
                0,
                &raw mut head_out as usize,
                &raw mut len_out as usize,
                0,
                0,
                0,
            ]),
            0
        );
        assert_eq!(head_out, 0x1000, "the registered head reads back");
        assert_eq!(len_out, 24, "get reports the list head's size");

        // Null output pointers are EFAULT, not a silent answer.
        assert_eq!(
            handle_get_robust_list([0, 0, 0, 0, 0, 0]),
            crate::syscall::err::EFAULT
        );
    }

    /// `membarrier(2)`: what `QUERY` advertises and what the handler accepts are
    /// one word, so these checks are really about the *refusals* - the commands
    /// that are named in Linux's ABI, are plausible, and would be promises this
    /// kernel cannot keep.
    #[test]
    fn membarrier_advertises_exactly_what_it_accepts() {
        let query = handle_membarrier([MEMBARRIER_CMD_QUERY, 0, 0, 0, 0, 0]);
        assert_eq!(query as usize, MEMBARRIER_SUPPORTED);
        // QUERY names no processor, so flags are not its business.
        assert_eq!(
            handle_membarrier([MEMBARRIER_CMD_QUERY, MEMBARRIER_CMD_FLAG_CPU, 0, 0, 0, 0]),
            err::EINVAL
        );

        // Every advertised command is answered, registration ones included -
        // which is the part that used to be refused, and the part musl's
        // `pthread_create` actually asks for.
        assert_eq!(
            handle_membarrier([MEMBARRIER_CMD_REGISTER_PRIVATE_EXPEDITED, 0, 0, 0, 0, 0]),
            0
        );
        assert_eq!(
            handle_membarrier([MEMBARRIER_CMD_REGISTER_GLOBAL_EXPEDITED, 0, 0, 0, 0, 0]),
            0
        );
        assert_eq!(handle_membarrier([MEMBARRIER_CMD_GLOBAL, 0, 0, 0, 0, 0]), 0);

        // The two commands named in the ABI and deliberately not advertised:
        // `SYNC_CORE` (32) and `RSEQ` (128), with their registrations.
        for command in [32usize, 64, 128, 256] {
            assert_eq!(
                handle_membarrier([command, 0, 0, 0, 0, 0]),
                err::EINVAL,
                "command {command}"
            );
            assert_eq!(
                query as usize & command,
                0,
                "command {command} must not be advertised"
            );
        }

        // A command word is one command: two of our own bits is two at once.
        assert_eq!(
            handle_membarrier([
                MEMBARRIER_CMD_GLOBAL | MEMBARRIER_CMD_PRIVATE_EXPEDITED,
                0,
                0,
                0,
                0,
                0
            ]),
            err::EINVAL
        );
    }

    /// An expedited barrier this process never registered for is `EPERM`, not a
    /// shrug: the caller asked for a guarantee and has not done the bookkeeping
    /// that buys it. The host has nothing registered, so both arms are here.
    #[test]
    fn membarrier_refuses_an_unregistered_expedited_barrier() {
        assert_eq!(
            handle_membarrier([MEMBARRIER_CMD_PRIVATE_EXPEDITED, 0, 0, 0, 0, 0]),
            err::EPERM
        );
        assert_eq!(
            handle_membarrier([MEMBARRIER_CMD_GLOBAL_EXPEDITED, 0, 0, 0, 0, 0]),
            err::EPERM
        );
    }

    /// `MEMBARRIER_CMD_FLAG_CPU` makes the third argument meaningful, and only
    /// the global expedited barrier takes a processor to act on.
    #[test]
    fn membarrier_only_lets_the_global_barrier_name_a_cpu() {
        // The machine has one processor, numbered zero.
        assert_eq!(
            handle_membarrier([
                MEMBARRIER_CMD_GLOBAL_EXPEDITED,
                MEMBARRIER_CMD_FLAG_CPU,
                0,
                0,
                0,
                0
            ]),
            err::EPERM, // named correctly, but this process registered nothing
        );
        // A processor that is not there, and a private barrier that has no
        // business naming one at all.
        assert_eq!(
            handle_membarrier([
                MEMBARRIER_CMD_GLOBAL_EXPEDITED,
                MEMBARRIER_CMD_FLAG_CPU,
                1,
                0,
                0,
                0
            ]),
            err::EINVAL
        );
        assert_eq!(
            handle_membarrier([MEMBARRIER_CMD_GLOBAL, MEMBARRIER_CMD_FLAG_CPU, 0, 0, 0, 0]),
            err::EINVAL
        );
        // A flag word nobody defined.
        assert_eq!(
            handle_membarrier([MEMBARRIER_CMD_GLOBAL, 1 << 8, 0, 0, 0, 0]),
            err::EINVAL
        );
    }

    /// A missing call is reported once: the second attempt and every one
    /// after it stay quiet, and a number past the table is never reported
    /// at all - there is no word to set a bit in.
    #[test]
    fn enosys_is_recorded_once_and_out_of_range_never() {
        // A number inside the four-word table that no other test touches.
        let nr = 250u64;
        assert!(mark_missing(nr), "the first ENOSYS is reported");
        assert!(!mark_missing(nr), "the second is a duplicate");
        assert!(!mark_missing(nr), "and so is every one after");

        // Past the four-word table: no report, ever, and no panic.
        assert!(!mark_missing(256));
        assert!(!mark_missing(500));
        assert!(!mark_missing(1 << 40));
        assert!(!mark_missing(u64::MAX));

        // Distinct numbers are reported independently.
        assert!(
            mark_missing(251),
            "a different number is its own first report"
        );
    }

    /// The flag-bit and structure constants of this module are the ABI, not
    /// a choice: each one is the value the man page or the kernel headers
    /// spell - **this machine's** headers, because three of them differ
    /// between the two (see `O_DIRECTORY`'s note).
    #[test]
    fn abi_flag_bits_match_the_man_pages() {
        // open(2). The values asserted are this *build's*, so a host build
        // checks x86_64's table and the aarch64 build would check arm64's; the
        // per-arch arms are written out rather than compared to a constant so
        // that a wrong number is a failing assertion and not a tautology.
        assert_eq!(O_CREAT, 0o100);
        assert_eq!(O_EXCL, 0o200);
        assert_eq!(O_TRUNC, 0o1000);
        assert_eq!(O_CLOEXEC, 0o200_0000);
        assert_eq!(O_ACCMODE, 0o3);
        assert_eq!(O_TMPFILE, 0o2000_0000);
        #[cfg(not(target_arch = "aarch64"))]
        {
            assert_eq!(O_DIRECTORY, 0o20_0000);
            assert_eq!(O_NOFOLLOW, 0o40_0000);
            assert_eq!(O_TMPFILE | O_DIRECTORY, 0x410000);
        }
        #[cfg(target_arch = "aarch64")]
        {
            assert_eq!(O_DIRECTORY, 0o40000);
            assert_eq!(O_NOFOLLOW, 0o100000);
            assert_eq!(O_TMPFILE | O_DIRECTORY, 0x404000);
            // The overlap that made this a real bug rather than a tidy one:
            // arm64's `O_LARGEFILE` is the generic table's `O_NOFOLLOW` bit, so
            // reading one table on the other machine turned every large-file
            // open under a symbolic link into `ELOOP`.
            assert_ne!(O_NOFOLLOW, 0o20000);
        }
        // fcntl(2)
        for (cmd, value) in [
            (F_DUPFD, 0),
            (F_GETFD, 1),
            (F_SETFD, 2),
            (F_GETFL, 3),
            (F_SETFL, 4),
            (F_GETLK, 5),
            (F_SETLK, 6),
            (F_SETLKW, 7),
            // The open-file-description twins, `36..=38` - straight after the
            // process-owned three, which is where `fcntl.h` puts them.
            (F_OFD_GETLK, 36),
            (F_OFD_SETLK, 37),
            (F_OFD_SETLKW, 38),
            // The `SIGIO` recipient pair sits in the *portable* block, 8/9 -
            // not with the Linux-specific commands below, and the difference
            // matters because these two are the pair a caller can spell without
            // any Linux-only header.
            (F_SETOWN, 8),
            (F_GETOWN, 9),
            // The pipe-sizing pair is Linux-specific, `F_LINUX_SPECIFIC_BASE`
            // (1024) + 7 and + 8.
            (F_SETPIPE_SZ, 1031),
            (F_GETPIPE_SZ, 1032),
        ] {
            assert_eq!(cmd, value);
        }
        // The Linux-specific block starts at 1024, and this is its seventh.
        assert_eq!(F_DUPFD_CLOEXEC, 1024 + 6);
        assert_eq!(F_DUPFD_CLOEXEC, 1030);
        assert_eq!(FD_CLOEXEC, 1);
        // fcntl(2)'s AT_* and *at relatives
        assert_eq!(AT_FDCWD, -100);
        assert_eq!(AT_SYMLINK_NOFOLLOW, 0x100);
        assert_eq!(AT_SYMLINK_FOLLOW, 0x400);
        assert_eq!(AT_EMPTY_PATH, 0x1000);
        assert_eq!(AT_REMOVEDIR, 0x200);
        // poll(2)
        assert_eq!(POLLIN, 0x001);
        assert_eq!(POLLOUT, 0x004);
        assert_eq!(POLLERR, 0x008);
        assert_eq!(POLLHUP, 0x010);
        assert_eq!(POLLNVAL, 0x020);
        assert_eq!(POLLFD_SIZE, 8);
        assert_eq!(POLLFD_EVENTS, 4);
        assert_eq!(POLLFD_REVENTS, 6);
        assert_eq!(FD_SETSIZE, 1024);
        // mmap(2)/mprotect(2)/mremap(2)
        assert_eq!(MAP_SHARED, 0x01);
        assert_eq!(MAP_FIXED, 0x10);
        assert_eq!(MAP_ANONYMOUS, 0x20);
        assert_eq!(PROT_WRITE, 0x2);
        assert_eq!(PROT_EXEC, 0x4);
        assert_eq!(MREMAP_MAYMOVE, 0x1);
        assert_eq!(MREMAP_FIXED, 0x2);
        assert_eq!(MADV_DONTNEED, 4);
        // eventfd(2)
        assert_eq!(EFD_SEMAPHORE, 1);
        assert_eq!(EFD_NONBLOCK, 0x800);
        // statx(2)
        assert_eq!(STATX_BASIC_STATS, 0x7ff);
        // `sizeof(struct statx)`, which Linux fills whole - not a head of it.
        assert_eq!(STATX_SIZE, 256);
        assert_eq!(SIGINFO_BYTES, 128);
        assert_eq!(RLIM_NLIMITS, 16);
        assert_eq!(RLIM_INFINITY, u64::MAX);
    }

    /// `madvise`'s advice vocabulary is a closed set: Linux answers `EINVAL`
    /// for a number it does not name. The predicate below is what the handler
    /// gates on, so a garbage advice can no longer be answered with a silent
    /// success. The counterfactual is the deleted/absent numbers the real host
    /// refuses — `5`, `6`, `7` (the retired `MADV_*`), `9` (`MADV_REMOVE`, which
    /// faults on an anonymous range), and a value past the block like `9999` —
    /// all `false`, against the recognised hints (`0..=4`, `8`, `10..=24`) all
    /// `true`.
    #[test]
    fn madvise_advice_gate_matches_linux_known_set() {
        // The recognised hints and the one that does work (DONTNEED = 4).
        for a in [0usize, 1, 2, 3, 4, 8, 10, 11, 14, 21, 23, 24, 102, 103] {
            assert!(madvise_advice_is_known(a), "advice {a} is a known value");
        }
        // The retired/absent numbers Linux rejects with EINVAL.
        for a in [5usize, 6, 7, 9, 25, 26, 50, 99, 100, 101, 104, 9999] {
            assert!(
                !madvise_advice_is_known(a),
                "advice {a} is not a known value"
            );
        }
    }

    /// `process_madvise`'s import predicate, replayed from the measured host
    /// table (the probe6.c probe, Linux 7.2.11). Every row here is a call
    /// the real kernel answered, so the counterfactual is the observable one:
    /// without the signed-length check a `SIZE_MAX` iovec would be clamped and
    /// served; without the clamp the same word would be refused `EINVAL`; and
    /// without the address check the page under `TASK_SIZE_MAX` would be
    /// walked instead of refused.
    #[test]
    fn process_madvise_import_matches_linux_refusal_order() {
        // `TASK_SIZE_MAX` on x86_64: the inclusive top byte of user space,
        // one page below `USER_LIMIT`.
        const LIMIT: usize = 0x7fff_ffff_f000;
        // A length above `SSIZE_MAX` is a negative `ssize_t`: EINVAL.
        assert_eq!(
            process_madvise_import(0x1000, usize::MAX, LIMIT),
            Err(err::EINVAL)
        );
        assert_eq!(
            process_madvise_import(0x1000, 0x8000_0000_0000_0000, LIMIT),
            Err(err::EINVAL)
        );
        assert_eq!(
            process_madvise_import(0x1000, 0x8000_0000_0000_0001, LIMIT),
            Err(err::EINVAL)
        );
        // A length at or below `SSIZE_MAX` is accepted, then clamped to
        // MAX_RW_COUNT - which is why the absurd words are *served* (and the
        // served byte count is the clamp, not the caller's number).
        for len in [
            0x7fff_ffff_ffff_ffffusize,
            0x7fff_f000,
            0x7fff_f001,
            0x8000_0000,
            0xffff_ffff,
            0x1_0000_0000,
        ] {
            assert_eq!(process_madvise_import(0x1000, len, LIMIT), Ok(MAX_RW_COUNT));
            assert_eq!(
                process_madvise_import(0x5000_0000_0000, len, LIMIT),
                Ok(MAX_RW_COUNT)
            );
        }
        // An ordinary length is left alone, including a page-crossing one.
        assert_eq!(process_madvise_import(0x1000, 0x1800, LIMIT), Ok(0x1800));
        assert_eq!(process_madvise_import(0x1000, 0, LIMIT), Ok(0));
        // The address check is inclusive at the top: the last page below the
        // limit is fine, the limit itself and everything above it is EFAULT.
        assert_eq!(
            process_madvise_import(0x7fff_ffff_e000, 0x1000, LIMIT),
            Ok(0x1000)
        );
        assert_eq!(
            process_madvise_import(0x7fff_ffff_e000, 0x1001, LIMIT),
            Err(err::EFAULT)
        );
        assert_eq!(
            process_madvise_import(LIMIT, 0x1000, LIMIT),
            Err(err::EFAULT)
        );
        assert_eq!(
            process_madvise_import(0x8000_0000_0000, 0x1000, LIMIT),
            Err(err::EFAULT)
        );
        assert_eq!(
            process_madvise_import(0x8000_0000_0000, 0, LIMIT),
            Err(err::EFAULT)
        );
        // A base near `USIZE_MAX` is EFAULT rather than an overflowed EINVAL:
        // `access_ok` subtracts the length and never wraps.
        assert_eq!(
            process_madvise_import(0xffff_ffff_ffff_f000, 0x1000, LIMIT),
            Err(err::EFAULT)
        );
        assert_eq!(
            process_madvise_import(0xffff_ffff_ffff_f000, 0x2000, LIMIT),
            Err(err::EFAULT)
        );
        // The same base *with a clamped length* is still past the space.
        assert_eq!(
            process_madvise_import(0xffff_ffff_ffff_f000, 0xffff_ffff, LIMIT),
            Err(err::EFAULT)
        );
    }

    /// `process_madvise`'s cross-process vocabulary is a closed set of four,
    /// and it is not `madvise`'s (`docs/notes/probes/probe_process_madvise.c`,
    /// `probe3.c`): a same-uid child answered `EPERM` for exactly these and
    /// `EINVAL` for every other advice, `MADV_DONTNEED` included. The handler
    /// gates on this predicate before it asks for `CAP_SYS_NICE`, which is the
    /// order the same probes measured.
    #[test]
    fn process_madvise_advice_gate_is_linux_cross_set() {
        assert_eq!(MADV_WILLNEED, 3);
        assert_eq!(MADV_COLD, 20);
        assert_eq!(MADV_PAGEOUT, 21);
        assert_eq!(MADV_COLLAPSE, 25);
        assert_eq!(MAX_RW_COUNT, 0x7fff_f000);
        for a in [3usize, 20, 21, 25] {
            assert!(process_madvise_advice_is_served(a), "advice {a} crosses");
        }
        for a in [
            0usize,
            1,
            2,
            4,
            5,
            6,
            7,
            8,
            9,
            10,
            11,
            12,
            13,
            14,
            15,
            16,
            17,
            18,
            19,
            22,
            23,
            24,
            26,
            27,
            30,
            31,
            100,
            101,
            102,
            103,
            104,
            110,
            200,
            usize::MAX,
        ] {
            assert!(
                !process_madvise_advice_is_served(a),
                "advice {a} stays home"
            );
        }
    }

    /// `statx`'s flag word is a closed set, the same discipline. The handler
    /// gated `_ => EINVAL`-style now on this predicate; the counterfactual is
    /// the unknown bits the old handler discarded. Measured on the host:
    /// `{0x100, 0x800, 0x1000, 0x2000, 0x4000}` (and any combination of them)
    /// are accepted; `0x10000` and `0x100000` are `EINVAL`.
    #[test]
    fn statx_flag_gate_matches_linux_known_set() {
        // The recognised bits, singly and combined.
        for f in [
            0usize,
            0x100,
            0x800,
            0x1000,
            0x2000,
            0x4000,
            0x100 | 0x800,
            0x1000 | 0x4000,
        ] {
            assert!(statx_flags_are_known(f), "flag {f:#x} is a known value");
        }
        // A bit outside the set is not.
        for f in [0x10000usize, 0x100000, 0x200, 0x400, 0x80, 0x100 | 0x10000] {
            assert!(
                !statx_flags_are_known(f),
                "flag {f:#x} is not a known value"
            );
        }
    }

    /// The `ptrace` request numbers, against the ptrace(2) man page's x86_64
    /// column. These are worse than most to get wrong: a `TRACEME` that lands
    /// on `PEEKTEXT` reads the tracer's own memory instead of handing the
    /// child over, and nothing reports it - the tracer just never sees a stop.
    #[test]
    fn ptrace_requests_and_options_match_the_man_page() {
        assert_eq!(PTRACE_TRACEME, 0);
        assert_eq!(PTRACE_PEEKTEXT, 1);
        assert_eq!(PTRACE_PEEKDATA, 2);
        assert_eq!(PTRACE_PEEKUSER, 3);
        assert_eq!(PTRACE_POKETEXT, 4);
        assert_eq!(PTRACE_POKEDATA, 5);
        assert_eq!(PTRACE_POKEUSER, 6);
        assert_eq!(PTRACE_CONT, 7);
        assert_eq!(PTRACE_KILL, 8);
        assert_eq!(PTRACE_SINGLESTEP, 9);
        assert_eq!(PTRACE_GETREGS, 12);
        assert_eq!(PTRACE_SETREGS, 13);
        assert_eq!(PTRACE_ATTACH, 16);
        assert_eq!(PTRACE_DETACH, 17);
        assert_eq!(PTRACE_SYSCALL, 24);
        assert_eq!(PTRACE_SETOPTIONS, 0x4200);
        assert_eq!(PTRACE_GETEVENTMSG, 0x4201);
        assert_eq!(PTRACE_GETSIGINFO, 0x4202);
        assert_eq!(PTRACE_GETREGSET, 0x4204);
        assert_eq!(PTRACE_SETREGSET, 0x4205);
        // The modern attach pair, `0x4206`/`0x4207`, and the listener option
        // beside them. Pinned here rather than only in the guest pin because the
        // **numbers** are the ABI: a request word one off is a different call,
        // and this table is where they are written down.
        assert_eq!(PTRACE_SEIZE, 0x4206);
        assert_eq!(PTRACE_INTERRUPT, 0x4207);
        assert_eq!(PTRACE_LISTEN, 0x4208);
        assert_eq!(PTRACE_GET_SYSCALL_INFO, 0x420E);
        assert_eq!(PTRACE_O_TRACESYSGOOD, 1);
        assert_eq!(PTRACE_O_TRACEEXEC, 0x10);
        assert_eq!(PTRACE_O_TRACESECCOMP, 0x80);
        assert_eq!(PTRACE_O_EXITKILL, 0x0010_0000);
        // The mask `PTRACE_SETOPTIONS` admits a request against: every option
        // bit this kernel names, and nothing else. A bit missing here is a
        // tracer refused an option it asked for; a bit extra is one accepted
        // into silence - both worse than a straight answer.
        assert_eq!(PTRACE_OPTIONS_KNOWN, 0x0010_00ff);
        assert_eq!(PTRACE_EVENT_EXEC, 4);
        assert_eq!(PTRACE_EVENT_SECCOMP, 7);
        // The fork family, and the last two this kernel names but never raises.
        // Pinned for the same reason as the rest: a tracer's switch on these
        // numbers is written against them, and a wrong one there is a stop read
        // as the wrong kind.
        assert_eq!(PTRACE_EVENT_FORK, 1);
        assert_eq!(PTRACE_EVENT_VFORK, 2);
        assert_eq!(PTRACE_EVENT_CLONE, 3);
        assert_eq!(unwatched_events::VFORK_DONE, 5);
        assert_eq!(unwatched_events::EXIT, 6);
        assert_eq!(NT_PRSTATUS, 1);
        assert_eq!(SYSCALL_TRAP, 0x80);
        // The wait(2) options a tracer passes.
        assert_eq!(WNOHANG, 1);
        assert_eq!(WUNTRACED, 2);
        assert_eq!(WCONTINUED, 8);
        assert_eq!(__WALL, 0x4000_0000);
        assert_eq!(__WCLONE, 0x8000_0000);
    }

    /// The stop word, decoded the way the libc decodes it. Writing the three
    /// fields anywhere but where `WSTOPSIG` and `WIFSTOPPED` look produces a
    /// status a tracer reads as a plausible, wrong answer - the failure mode
    /// this kernel has already met once, in the exit-status word.
    #[test]
    fn stop_status_is_readable_by_the_w_macros() {
        // A plain syscall stop: SIGTRAP with TRACESYSGOOD's bit, no event.
        let word = stop_status(5 | SYSCALL_TRAP, PTRACE_EVENT_NONE);
        assert_eq!(word & 0xff, 0x7f, "WIFSTOPPED");
        assert_eq!((word >> 8) & 0xff, 0x85, "WSTOPSIG carries the 0x80");
        assert_eq!(word >> 16, 0);

        // An exec event: the event number in the high byte, WSTOPSIG SIGTRAP.
        let word = stop_status(5, PTRACE_EVENT_EXEC);
        assert_eq!(word & 0xff, 0x7f);
        assert_eq!((word >> 8) & 0xff, 5);
        assert_eq!(word >> 16, PTRACE_EVENT_EXEC as i32);

        // A signal-delivery stop reports the signal itself.
        let word = stop_status(17, PTRACE_EVENT_NONE);
        assert_eq!((word >> 8) & 0xff, 17);
        assert_eq!(CONTINUED_STATUS, 0xffff);
    }

    /// `struct user_regs_struct`'s offsets. `strace` reads `rip`, `rsp` and
    /// `orig_rax` out of these by index; a field one slot over is a tracer
    /// reporting on a register nothing touched.
    #[test]
    fn user_regs_struct_field_order_is_the_abis() {
        use uregs::*;
        // The first ten are the caller-saved general registers in the order
        // ptrace(2) lists them.
        assert_eq!((R15, R14, R13, R12, RBP, RBX), (0, 1, 2, 3, 4, 5));
        assert_eq!((R11, R10, R9, R8), (6, 7, 8, 9));
        assert_eq!((RAX, RCX, RDX, RSI, RDI), (10, 11, 12, 13, 14));
        assert_eq!(ORIG_RAX, 15);
        assert_eq!((RIP, CS, EFLAGS, RSP, SS), (16, 17, 18, 19, 20));
        assert_eq!((FS_BASE, GS_BASE, DS, ES, FS, GS), (21, 22, 23, 24, 25, 26));
        assert_eq!(COUNT, 27);
        assert_eq!(BYTES, 216);

        // A round trip through the two accessors has to be the identity, and
        // the buffer is not guaranteed aligned - the same rule the rest of
        // this module follows.
        let mut buffer = [0u8; BYTES + 1];
        let base = buffer.as_mut_ptr() as usize + 1;
        let mut regs = [0u64; COUNT];
        for (slot, value) in regs.iter_mut().enumerate() {
            *value = 0x1000 + slot as u64;
        }
        write_user_regs(base, &regs);
        assert_eq!(read_user_regs(base), regs);
        assert_eq!(read_user_regs(base)[RIP], 0x1000 + RIP as u64);
    }

    /// `struct ptrace_syscall_info`: the size, and where the two shapes put
    /// their fields. `strace` decides whether a stop was an entry or an exit
    /// from `op` alone, and reads the syscall number and its arguments from
    /// the entry half - so both have to be exactly where the header says.
    #[test]
    fn ptrace_syscall_info_has_the_layout_the_header_declares() {
        assert_eq!(SYSCALL_INFO_BYTES, 80);
        // The machine's own arch word - `AUDIT_ARCH_X86_64` is what this test
        // binary was built for, and the value `strace` reads to decide whether
        // the numbers in front of it are its own.
        assert_eq!(AUDIT_ARCH, 0xC000_003E);

        let mut buffer = [0u8; SYSCALL_INFO_BYTES + 3];
        let base = buffer.as_mut_ptr() as usize + 3;

        // An entry stop: op, arch, ip, sp, nr and six arguments.
        write_syscall_info(
            base,
            true,
            59, // execve
            &[1, 2, 3, 4, 5, 6],
            0xdead_beef,
            0x7fff_0000,
            0,
        );
        assert_eq!(buffer[3], SYSCALL_INFO_ENTRY);
        assert_eq!(
            u32::from_le_bytes(buffer[3 + 4..3 + 8].try_into().unwrap()),
            AUDIT_ARCH
        );
        assert_eq!(
            u64::from_le_bytes(buffer[3 + 8..3 + 16].try_into().unwrap()),
            0xdead_beef
        );
        assert_eq!(
            u64::from_le_bytes(buffer[3 + 16..3 + 24].try_into().unwrap()),
            0x7fff_0000
        );
        assert_eq!(
            u64::from_le_bytes(buffer[3 + 24..3 + 32].try_into().unwrap()),
            59
        );
        assert_eq!(
            u64::from_le_bytes(buffer[3 + 32..3 + 40].try_into().unwrap()),
            1
        );
        assert_eq!(
            u64::from_le_bytes(buffer[3 + 72..3 + 80].try_into().unwrap()),
            6
        );

        // An exit stop reuses the same bytes: the return value where the
        // entry shape keeps the number, and the error flag beside it.
        write_syscall_info(base, false, 59, &[0; 6], 0xbeef, 0x1000, -14);
        assert_eq!(buffer[3], SYSCALL_INFO_EXIT);
        assert_eq!(
            i64::from_le_bytes(buffer[3 + 24..3 + 32].try_into().unwrap()),
            -14
        );
        assert_eq!(buffer[3 + 32], 1, "EFAULT is an error");
        // A result at the very edge of the errno range is still an error, and
        // one below it is a legitimate (if odd) value.
        write_syscall_info(base, false, 0, &[0; 6], 0, 0, -4095);
        assert_eq!(buffer[3 + 32], 1);
        write_syscall_info(base, false, 0, &[0; 6], 0, 0, -4096);
        assert_eq!(buffer[3 + 32], 0);
        write_syscall_info(base, false, 0, &[0; 6], 0, 0, 7);
        assert_eq!(buffer[3 + 32], 0);
    }
}

/// The OSS request words, recomputed from the `_IOC` layout they are spelled
/// with in `linux/soundcard.h` - the header on a real machine that says these
/// are what a compiled binary sends.
#[cfg(test)]
mod oss_tests {
    use super::*;

    const fn ioc(dir: u32, size: u32, type_: u8, nr: u8) -> u32 {
        (dir << 30) | (size << 16) | ((type_ as u32) << 8) | nr as u32
    }

    #[test]
    fn the_dsp_request_words_are_the_soundcard_ones() {
        assert_eq!(SNDCTL_DSP_RESET, ioc(0, 0, b'P', 0));
        assert_eq!(SNDCTL_DSP_SYNC, ioc(0, 0, b'P', 1));
        assert_eq!(SNDCTL_DSP_SPEED, ioc(3, 4, b'P', 2));
        assert_eq!(SNDCTL_DSP_STEREO, ioc(3, 4, b'P', 3));
        assert_eq!(SNDCTL_DSP_GETBLKSIZE, ioc(3, 4, b'P', 4));
        assert_eq!(SNDCTL_DSP_SETFMT, ioc(3, 4, b'P', 5));
        assert_eq!(SNDCTL_DSP_CHANNELS, ioc(3, 4, b'P', 6));
        assert_eq!(SNDCTL_DSP_POST, ioc(0, 0, b'P', 8));
        assert_eq!(SNDCTL_DSP_SUBDIVIDE, ioc(3, 4, b'P', 9));
        assert_eq!(SNDCTL_DSP_SETFRAGMENT, ioc(3, 4, b'P', 10));
        assert_eq!(SNDCTL_DSP_GETFMTS, ioc(2, 4, b'P', 11));
        assert_eq!(SNDCTL_DSP_GETOSPACE, ioc(2, 16, b'P', 12));
        assert_eq!(SNDCTL_DSP_GETISPACE, ioc(2, 16, b'P', 13));
        assert_eq!(SNDCTL_DSP_NONBLOCK, ioc(0, 0, b'P', 14));
        assert_eq!(AUDIO_BUF_INFO_SIZE, 16);
        // The numbers themselves, as the header's expansion gives them: a
        // regression here changes which word reaches which device family.
        assert_eq!(SNDCTL_DSP_SPEED, 0xC004_5002);
        assert_eq!(SNDCTL_DSP_GETOSPACE, 0x8010_500C);
    }

    #[test]
    fn a_requested_rate_rounds_to_the_nearest_the_device_has() {
        // Measured against the rounding `snd-pcm-oss` reports back: 44100 onto
        // a device that has it is 44100; onto one that does not, it is the
        // closest - by relative distance, so 48000 answers here and not some
        // lower rate that is further in percent.
        assert_eq!(oss_round_rate(44100, &[44100, 48000, 96000]), Some(44100));
        assert_eq!(oss_round_rate(44100, &[8000, 22050, 48000]), Some(48000));
        assert_eq!(oss_round_rate(10000, &[8000, 11025]), Some(11025));
        assert_eq!(oss_round_rate(0, &[8000]), Some(8000));
        assert_eq!(oss_round_rate(44100, &[]), None);
    }
}

/// The entropy family's words, recomputed from the `_IOR`/`_IOW` spellings
/// `linux/random.h` gives them, and the credit header's measured decisions.
#[cfg(test)]
mod entropy_tests {
    use super::*;

    const fn ioc(dir: u32, size: u32, type_: u8, nr: u8) -> u32 {
        (dir << 30) | (size << 16) | ((type_ as u32) << 8) | nr as u32
    }

    #[test]
    fn the_entropy_request_words_are_random_h_ones() {
        assert_eq!(RNDGETENTCNT, ioc(2, 4, b'R', 0x00));
        assert_eq!(RNDADDTOENTCNT, ioc(1, 4, b'R', 0x01));
        assert_eq!(RNDGETPOOL, ioc(2, 8, b'R', 0x02));
        assert_eq!(RNDADDENTROPY, ioc(1, 8, b'R', 0x03));
        assert_eq!(RNDZAPENTCNT, ioc(0, 0, b'R', 0x04));
        assert_eq!(RNDCLEARPOOL, ioc(0, 0, b'R', 0x06));
        assert_eq!(RNDRESEEDCRNG, ioc(0, 0, b'R', 0x07));
        assert_eq!(RND_POOL_INFO_SIZE, 8);
        // The words themselves, because the dispatch is on the whole of them:
        // 0x4008_5203 is the request OpenRC's seedrng sends, and the command
        // byte it shares with no other 'R' number is why keying on that byte
        // alone answered a credit as a drain.
        assert_eq!(RNDADDENTROPY, 0x4008_5203);
        assert_eq!(RNDGETENTCNT, 0x8004_5200);
        assert_ne!(RNDADDENTROPY, ioc(1, 4, b'R', 0x03));
        assert_ne!(RNDADDENTROPY, ioc(3, 8, b'R', 0x03));
    }

    #[test]
    fn a_credit_header_is_answered_in_linux_s_order() {
        // Every line here is the answer real Linux (7.2.7, `/dev/urandom`,
        // root) gave; the two that pin the *order* are the ones where both
        // ints are bad, and the count's refusal is what comes back.
        assert_eq!(rnd_pool_seed_len(8, 8), Ok(8));
        assert_eq!(rnd_pool_seed_len(8, 0), Ok(0));
        assert_eq!(rnd_pool_seed_len(0, 8), Ok(8));
        assert_eq!(rnd_pool_seed_len(2147483647, 8), Ok(8));
        assert_eq!(rnd_pool_seed_len(8, 1 << 20), Ok(1 << 20));
        assert_eq!(rnd_pool_seed_len(-1, -1), Err(err::EINVAL));
        assert_eq!(rnd_pool_seed_len(-1, 65536), Err(err::EINVAL));
        assert_eq!(rnd_pool_seed_len(8, -1), Err(err::EFAULT));
    }

    /// `SA_RESTART`'s per-syscall half: which interrupted calls Linux runs
    /// again, and which come back `EINTR` however the disposition is set.
    ///
    /// The never-restarted numbers are `signal(7)`'s list, narrowed to the
    /// calls this kernel routes; a number the kernel answers `ENOSYS` to is
    /// not restarted either, for the plain reason that it cannot have been
    /// interrupted in a wait. The test is a table because the failure mode
    /// this pins is a one-word one: a call that *looks* like it belongs (a
    /// `poll` beside a `read`, an `epoll_wait` beside an `accept`) and moves
    /// from one side to the other.
    #[test]
    fn only_the_calls_linux_restarts_are_restarted() {
        use crate::syscall::linux::nr;

        // The measured pair: a `read` is restarted, and the multiplexers and
        // sleeps that sit in the same loop are not.
        assert!(restartable(nr::READ));
        assert!(restartable(nr::WRITE));
        for call in [
            nr::PREAD64,
            nr::PWRITE64,
            nr::READV,
            nr::WRITEV,
            nr::PREADV,
            nr::PWRITEV,
            nr::PREADV2,
            nr::PWRITEV2,
            nr::ACCEPT,
            nr::ACCEPT4,
            nr::CONNECT,
            nr::SENDTO,
            nr::RECVFROM,
            nr::SENDMSG,
            nr::RECVMSG,
            nr::SENDMMSG,
            nr::RECVMMSG,
            nr::FUTEX,
            nr::FCNTL,
            nr::FLOCK,
        ] {
            assert!(restartable(call), "call {call} is restarted on Linux");
        }

        for call in [
            nr::POLL,
            nr::PPOLL,
            nr::SELECT,
            nr::PSELECT6,
            nr::EPOLL_WAIT,
            nr::EPOLL_PWAIT,
            nr::EPOLL_PWAIT2,
            nr::NANOSLEEP,
            nr::CLOCK_NANOSLEEP,
            nr::PAUSE,
            nr::RT_SIGSUSPEND,
            nr::RT_SIGTIMEDWAIT,
        ] {
            assert!(
                !restartable(call),
                "call {call} answers EINTR under SA_RESTART too"
            );
        }

        // `ioctl` is decided per request, not per syscall number, so it stays
        // out of *this* allow-list; `ioctl_restartable` is the other axis.
        assert!(!restartable(nr::IOCTL));
        // `wait4`/`waitid` moved *into* the allow-list this pass: their park is
        // now interruptible (`block_until_on_interruptible`, §2.5), and a real
        // Linux restarts them on `SA_RESTART` — measured on 7.2.7 (caught
        // non-`SA_RESTART` signal → `EINTR`; `SA_RESTART` → the wait restarts).
        // The prior `!restartable(WAIT4)` pinned the *old* wrong shape.
        assert!(restartable(nr::WAIT4));
        assert!(restartable(nr::WAITID));
    }

    /// The per-request half of the `ioctl` restart verdict. The two DRM
    /// sync-object waits are rewound on `SA_RESTART`; every other request - a
    /// `'d'`-family command that is not a wait, a foreign family whose command
    /// number happens to look like a wait, and the `EINTR`-free waits alike - is
    /// not. The predicate reads the `_IOC` type byte and command only, so the
    /// direction and size bits must not move the answer.
    #[test]
    fn only_the_ewinding_drm_waits_are_restartable_ioctls() {
        // `_IOC(dir, type, nr, size)`; the exact bits Linux does *not* use here.
        const fn ioc(dir: u32, ty: u8, nr: u8, size: u32) -> u32 {
            (dir << 30) | (size << 16) | ((ty as u32) << 8) | nr as u32
        }
        // The two waits, spelled as the `_IOW` words libdrm actually builds.
        assert!(
            ioctl_restartable(ioc(1, b'd', 0xc3, 40)),
            "SYNCOBJ_WAIT rewinds"
        );
        assert!(
            ioctl_restartable(ioc(1, b'd', 0xca, 48)),
            "SYNCOBJ_TIMELINE_WAIT rewinds"
        );
        // Direction and size are not part of the rule: bare words with the same
        // type and command answer the same way.
        assert!(ioctl_restartable((('d' as u32) << 8) | 0xc3));

        // A `'d'`-family command that is not a wait (SYNCOBJ_SIGNAL) is not.
        assert!(!ioctl_restartable(ioc(1, b'd', 0xc5, 16)));
        // A foreign family whose command number collides with a wait's low byte:
        // the type byte decides, exactly as the `KDSKBMODE`/evdev lesson says.
        assert!(!ioctl_restartable(ioc(0, b'V', 0xc3, 0)));
        assert!(!ioctl_restartable(ioc(0, b'K', 0xca, 0)));
        // And an unrelated request of any kind is never rewound.
        assert!(!ioctl_restartable(ioc(2, b'F', 0x21, 4)));
    }
}

/// §10.5's disk-counter protocol: the `uname(2)` payload, rendered from the
/// block layer's live counters.
///
/// Lives in this module because its whole behaviour is table answers - read a
/// registry, format rows - and that is where AGENTS.md's recipe #4 puts what a
/// host test must reach: the same door `t-diskbench` reads on a booted machine
/// is exercised here against registered mock devices, which is the pin the
/// instrument's *shape* (magic word, row grammar, per-disk naming) carries
/// before any QEMU runs. `proc::handle_uname` calls it when the caller's
/// namespace is armed; the armed boot itself is `board::flow`'s decision, made
/// from the command line, and the two halves are pinned equal by xtask's
/// `the_diskstat_word_matches_the_kernels_constant`.
pub(crate) fn diskstat_uts_fields() -> (String, String) {
    let release = alloc::format!("{:#x}", crate::abi::DISKSTAT_OSRELEASE_MAGIC);
    let mut version = String::from("#1 ");
    for (name, reads, writes) in crate::blk::io_stats() {
        version.push_str(&alloc::format!("{name}:{reads}:{writes},"));
    }
    (release, version)
}

#[cfg(test)]
mod diskstat_tests {
    use super::*;
    use alloc::sync::Arc;

    /// A device that answers with zeros and remembers nothing: the fixture is
    /// the registry, not the storage.
    struct Zeros;

    impl crate::blk::BlockDev for Zeros {
        fn capacity_sectors(&self) -> u64 {
            2048
        }
        fn read_at(&self, _offset: u64, buf: &mut [u8]) {
            for b in buf.iter_mut() {
                *b = 0;
            }
        }
        fn write_at(&self, _offset: u64, _buf: &[u8]) {}
    }

    /// The protocol's shape, end to end through the real registry: every
    /// registered disk gets exactly one `<name>:<reads>:<writes>` row under a
    /// `#1 ` prefix, `release` answers the magic word, and a read issued after
    /// registration shows up in the next rendering - the rows are live, not a
    /// snapshot taken at mount.
    ///
    /// The counterfactual is the instrument's failure mode without this pin: a
    /// renderer that named no disk, or counted bytes instead of calls, or froze
    /// its rows at registration time would still let `t-diskbench` print a
    /// plausible `DISKSTAT` line - and the sweep's cold/warm claims are only
    /// evidence if the door they come through is the one being measured.
    #[test]
    fn the_rows_name_every_registered_disk_and_track_live_reads() {
        crate::blk::add_disk("dstat-da", 8, "/devices/test/block", Arc::new(Zeros), || 0);
        let (release, version) = diskstat_uts_fields();
        assert_eq!(release, "0x6d706f7300000001");
        // A fresh registry may hold disks another test registered first; the
        // claim is about *this* disk's row and the prefix, not the count.
        assert!(version.starts_with("#1 "), "{version}");
        let before = crate::blk::io_stats()
            .into_iter()
            .find(|(name, _, _)| name == "dstat-da")
            .expect("the registered disk names itself");
        assert_eq!(before.1, 0, "a fresh disk starts at zero reads");

        crate::blk::disks()
            .iter()
            .find(|disk| disk.name == "dstat-da")
            .expect("the disk lists itself")
            .dev
            .read_at(0, &mut [0u8; 512]);

        let after = crate::blk::io_stats()
            .into_iter()
            .find(|(name, _, _)| name == "dstat-da")
            .expect("still there");
        assert_eq!(after.1, 1, "one call, one read counted");
        let (_, version) = diskstat_uts_fields();
        assert!(
            version.contains("dstat-da:1:0,"),
            "the live count renders into the row: {version}"
        );
    }

    /// `futex_wake(2)`/`futex_wait(2)`'s flag word: measured on Linux 7.2.11,
    /// only `SIZE_U32` (alone or with `PRIVATE`) waits and every other size
    /// spelling is `EINVAL`; the node and policy words Linux serves are a shape
    /// this kernel cannot make true, so they are refused as unsupported rather
    /// than folded into the first word.
    #[test]
    fn a_futex2_word_is_thirty_two_bits_and_private_or_nothing_else() {
        assert!(futex2_word_flags(FUTEX2_SIZE_U32).is_ok());
        assert!(futex2_word_flags(FUTEX2_SIZE_U32 | FUTEX2_PRIVATE).is_ok());
        // No size bit at all, a sixteen- or sixty-four-bit word, and a size-bit
        // combination: Linux's own EINVAL for these two calls.
        assert_eq!(futex2_word_flags(0), Err(-22));
        assert_eq!(futex2_word_flags(0x01), Err(-22));
        assert_eq!(futex2_word_flags(0x03), Err(-22));
        // A bit this kernel does not know is a malformed call.
        assert_eq!(futex2_word_flags(FUTEX2_SIZE_U32 | 0x100), Err(-22));
        // Words Linux serves and this kernel cannot.
        assert_eq!(futex2_word_flags(FUTEX2_SIZE_U32 | FUTEX2_NUMA), Err(-95));
        assert_eq!(futex2_word_flags(FUTEX2_SIZE_U32 | FUTEX2_MPOL), Err(-95));
    }

    /// The bitset: thirty-two bits wide and never empty - measured on both
    /// calls (`mask` of `~0UL` is `EINVAL`, `~0u` is "every bit").
    #[test]
    fn a_futex2_bitset_is_a_u32_and_never_empty() {
        assert_eq!(futex2_bitset(0x2), Ok(0x2));
        assert_eq!(futex2_bitset(u32::MAX as usize), Ok(u32::MAX));
        assert_eq!(futex2_bitset(0), Err(-22));
        assert_eq!(futex2_bitset(u32::MAX as usize + 1), Err(-22));
        assert_eq!(futex2_bitset(usize::MAX), Err(-22));
    }

    /// `sched_*`'s `pid` is a 32-bit `pid_t`, and a negative one is `EINVAL`
    /// rather than the `ESRCH` a failed number lookup would give. The words
    /// below are the ones the w.c probe measured on 7.2.14:
    /// the low 32 bits decide, so `2^32` is self and `2^32-1` is `-1`.
    ///
    /// This is a real counterfactual: the pre-fix reading (`word as isize`)
    /// turns `-1` into a large positive number and answers `ESRCH` for every
    /// one of the negative words, so those three assertions fail without the
    /// truncation-and-refusal rule.
    #[test]
    fn a_sched_pid_is_a_signed_32_bit_word_and_negative_is_einval() {
        // Words that are negative after the truncation: refused EINVAL.
        assert_eq!(sched_pid_verdict((-1i32) as u32 as usize), Err(err::EINVAL));
        assert_eq!(sched_pid_verdict((-2i32) as u32 as usize), Err(err::EINVAL));
        assert_eq!(
            sched_pid_verdict(i32::MIN as u32 as usize),
            Err(err::EINVAL)
        );
        assert_eq!(sched_pid_verdict(0xffff_ffff_ffff_ffff), Err(err::EINVAL));

        // Zero is the caller, a positive number is handed to the resolver.
        assert_eq!(sched_pid_verdict(0), Ok(0));
        assert_eq!(sched_pid_verdict(1), Ok(1));
        assert_eq!(sched_pid_verdict(999_999), Ok(999_999));

        // The high bits are dropped: 2^32 is self, 2^32-1 is -1, 2^32+1 is 1.
        assert_eq!(sched_pid_verdict(0x1_0000_0000), Ok(0));
        assert_eq!(sched_pid_verdict(0x1_0000_0001), Ok(1));
        assert_eq!(sched_pid_verdict(0xffff_ffff), Err(err::EINVAL));
    }

    /// The five buffered `sched_*` doors check a NULL buffer together with
    /// the pid, *before* the pid is looked up. the matrix.c probe measured `NULL + self` and `NULL + pid 999999` as EINVAL(22)
    /// on all five doors on 7.2.14; a well-formed buffer leaves self as
    /// success and 999999 as the resolver's ESRCH.
    ///
    /// This is a real counterfactual: an implementation that only runs
    /// `sched_pid_verdict` and skips the buffer check returns `Ok(0)` /
    /// `Ok(999999)` for the NULL-buffer rows, so the two `Err(EINVAL)`
    /// assertions below fail. The `NULL + nobody` row is the ordering claim
    /// — EINVAL must win over the ESRCH a failed pid lookup would give.
    #[test]
    fn a_sched_null_buffer_is_einval_before_the_pid_is_looked_up() {
        let buf = 0x1000usize; // any non-NULL, well-formed user pointer
        // NULL buffer: EINVAL regardless of what the pid would resolve to.
        assert_eq!(sched_buffered_pid_verdict(0, 0), Err(err::EINVAL));
        assert_eq!(sched_buffered_pid_verdict(999_999, 0), Err(err::EINVAL));
        assert_eq!(
            sched_buffered_pid_verdict((-1i32) as u32 as usize, 0),
            Err(err::EINVAL)
        );
        // The 32-bit truncation still applies: 2^32 + NULL is EINVAL too.
        assert_eq!(
            sched_buffered_pid_verdict(0x1_0000_0000, 0),
            Err(err::EINVAL)
        );

        // A valid buffer hands the pid to the resolver unchanged.
        assert_eq!(sched_buffered_pid_verdict(0, buf), Ok(0));
        assert_eq!(sched_buffered_pid_verdict(999_999, buf), Ok(999_999));
        // A negative (truncated) pid is still EINVAL with a valid buffer.
        assert_eq!(
            sched_buffered_pid_verdict(0xffff_ffff, buf),
            Err(err::EINVAL)
        );
    }

    /// `sched_getattr`'s `usize` is a 32-bit word, refused with `EINVAL` both
    /// below the 48-byte first version and above `PAGE_SIZE`, and the guard
    /// wins over a failed pid lookup. the q.c/r.c/s.c probes
    /// measured `0/1/4/47/4097 → EINVAL` and `48/56/4096 → served` on 7.2.14,
    /// with `2^32+48` served and `2^32+0` refused. A `< 48` check on the full
    /// 64-bit word would serve `4097` and `2^32+48`; an `ESRCH`-first handler
    /// would give pid 999999 the wrong errno for the small sizes.
    #[test]
    fn a_sched_getattr_usize_is_a_32_bit_word_bounded_by_page_size() {
        for word in [0usize, 1, 4, 47, 4097] {
            assert_eq!(
                sched_getattr_usize_verdict(word),
                Err(err::EINVAL),
                "usize {word}"
            );
        }
        for word in [48usize, 56, 4096] {
            assert_eq!(
                sched_getattr_usize_verdict(word),
                Ok(word as u32),
                "usize {word}"
            );
        }
        // The high bits are dropped before either bound is applied.
        assert_eq!(sched_getattr_usize_verdict(0x1_0000_0000 + 48), Ok(48));
        assert_eq!(sched_getattr_usize_verdict(0x1_0000_0000), Err(err::EINVAL));
    }

    /// A `sched_*attr` door's `flags` is a 32-bit word: only zero is served.
    /// the s.c probe measured `2^32` served (it truncates
    /// to zero) and `2^32+1`/`2` refused. An untruncated `word != 0` check
    /// would refuse `2^32`.
    #[test]
    fn a_sched_attr_flags_word_is_a_32_bit_zero() {
        assert_eq!(sched_attr_flags_verdict(0), Ok(()));
        assert_eq!(sched_attr_flags_verdict(0x1_0000_0000), Ok(()));
        assert_eq!(sched_attr_flags_verdict(1), Err(err::EINVAL));
        assert_eq!(sched_attr_flags_verdict(0x1_0000_0001), Err(err::EINVAL));
        assert_eq!(sched_attr_flags_verdict(usize::MAX), Err(err::EINVAL));
    }

    /// `sched_setattr`'s in-struct `size`: zero is the kernel default and is
    /// served, a positive size below 48 or above `PAGE_SIZE` is `E2BIG` (not
    /// `EINVAL`), and 48/56/4096 are served. the q.c probe measured errno 7 (`Argument list too long`, `r.c`) for 4/47/4097
    /// on self and pid 999999 alike — the guard beats the lookup. The old
    /// handler's `size < 48 → EINVAL` fails every row here but 48/56.
    #[test]
    fn a_sched_setattr_size_zero_is_default_and_short_or_over_page_is_e2big() {
        assert_eq!(sched_setattr_size_verdict(0), Ok(()));
        assert_eq!(sched_setattr_size_verdict(48), Ok(()));
        assert_eq!(sched_setattr_size_verdict(56), Ok(()));
        assert_eq!(sched_setattr_size_verdict(4096), Ok(()));
        for size in [1u32, 4, 47, 4097, u32::MAX] {
            assert_eq!(
                sched_setattr_size_verdict(size),
                Err(err::E2BIG),
                "size {size}"
            );
        }
    }
    /// The policy word is a policy number with an optional flag, and which
    /// door masks the flag is part of the promise: `sched_setscheduler` does
    /// (`RESET|OTHER` is served), the priority table does not
    /// (`priority_max(RESET|OTHER)` is `EINVAL`). the statpolicy probe
    /// measured both on 7.2.14.
    #[test]
    fn the_policy_word_is_masked_by_the_door_and_not_by_the_number() {
        assert_eq!(scheduler_policy(0), Ok((Policy::Other, false)));
        assert_eq!(
            scheduler_policy(SCHED_RESET_ON_FORK as usize),
            Ok((Policy::Other, true))
        );
        assert_eq!(
            scheduler_policy((SCHED_RESET_ON_FORK | 7) as usize),
            Ok((Policy::Ext, true))
        );
        assert_eq!(scheduler_policy(3), Ok((Policy::Batch, false)));
        assert_eq!(scheduler_policy(4), Err(err::EINVAL));
        assert_eq!(scheduler_policy(8), Err(err::EINVAL));
        assert_eq!(scheduler_policy(0x1000_0000), Err(err::EINVAL));
        // The sibling door reads the raw word.
        assert_eq!(priority_bound_verdict(7, true), 0);
        assert_eq!(priority_bound_verdict(6, true), 0);
        assert_eq!(
            priority_bound_verdict(SCHED_RESET_ON_FORK as usize, true),
            err::EINVAL
        );
        assert_eq!(priority_bound_verdict(8, false), err::EINVAL);
        assert_eq!(priority_bound_verdict(1, true), 99);
        assert_eq!(priority_bound_verdict(1, false), 1);
    }

    /// The door's three judgements in Linux's order: word, then band, then
    /// whether this scheduler can serve the policy. `d.c` measured every row.
    #[test]
    fn the_scheduler_door_judges_the_band_before_it_judges_support() {
        assert_eq!(sched_setscheduler_verdict(0, 0), Ok(true));
        assert_eq!(sched_setscheduler_verdict(3, 0), Ok(false));
        assert_eq!(sched_setscheduler_verdict(5, 0), Ok(false));
        assert_eq!(sched_setscheduler_verdict(7, 0), Ok(false));
        assert_eq!(
            sched_setscheduler_verdict(SCHED_RESET_ON_FORK as usize, 0),
            Ok(false)
        );
        // The band is a bad argument, whatever the policy could do.
        assert_eq!(sched_setscheduler_verdict(1, 0), Err(err::EINVAL));
        assert_eq!(sched_setscheduler_verdict(1, 100), Err(err::EINVAL));
        assert_eq!(sched_setscheduler_verdict(2, 0), Err(err::EINVAL));
        assert_eq!(sched_setscheduler_verdict(3, 1), Err(err::EINVAL));
        assert_eq!(sched_setscheduler_verdict(0, 1), Err(err::EINVAL));
        // A valid band gets as far as support.
        assert_eq!(sched_setscheduler_verdict(1, 10), Ok(false));
        assert_eq!(sched_setscheduler_verdict(2, 50), Ok(false));
        // Deadline has its own door, and words that are not policies never
        // reach the band at all.
        assert_eq!(sched_setscheduler_verdict(6, 0), Err(err::EINVAL));
        assert_eq!(
            sched_setscheduler_verdict((SCHED_RESET_ON_FORK | 6) as usize, 0),
            Err(err::EINVAL)
        );
        assert_eq!(sched_setscheduler_verdict(8, 0), Err(err::EINVAL));
    }

    /// The modern door reads its policy field raw and judges the band, which
    /// it used not to read at all: `f.c`/`g.c` measured every row.
    #[test]
    fn the_attribute_door_reads_the_policy_field_without_the_flag() {
        assert_eq!(sched_setattr_policy_verdict(0, 0, 0), Ok(true));
        assert_eq!(sched_setattr_policy_verdict(0, 0, 5), Ok(true));
        assert_eq!(sched_setattr_policy_verdict(1, 10, 0), Ok(false));
        assert_eq!(sched_setattr_policy_verdict(3, 0, 0), Ok(false));
        assert_eq!(sched_setattr_policy_verdict(5, 0, 0), Ok(false));
        assert_eq!(sched_setattr_policy_verdict(7, 0, 0), Ok(false));
        // The band, at both ends and in the middle.
        assert_eq!(sched_setattr_policy_verdict(0, 1, 0), Err(err::EINVAL));
        assert_eq!(sched_setattr_policy_verdict(3, 1, 0), Err(err::EINVAL));
        assert_eq!(sched_setattr_policy_verdict(7, 1, 0), Err(err::EINVAL));
        assert_eq!(sched_setattr_policy_verdict(2, 0, 0), Err(err::EINVAL));
        assert_eq!(sched_setattr_policy_verdict(1, 100, 0), Err(err::EINVAL));
        // Raw, so the flag this door carries elsewhere is not a policy here.
        assert_eq!(
            sched_setattr_policy_verdict(SCHED_RESET_ON_FORK as usize, 0, 0),
            Err(err::EINVAL)
        );
        // Deadline and words above it.
        assert_eq!(sched_setattr_policy_verdict(6, 0, 0), Err(err::EINVAL));
        assert_eq!(sched_setattr_policy_verdict(8, 0, 0), Err(err::EINVAL));
        // The nice is the last judgement, and only OTHER carries one.
        assert_eq!(sched_setattr_policy_verdict(0, 0, 20), Err(err::EINVAL));
        assert_eq!(sched_setattr_policy_verdict(0, 0, -21), Err(err::EINVAL));
    }

    /// `timer_settime`'s flags word: a 32-bit `unsigned int` whose only named
    /// bit is `TIMER_ABSTIME`. The host measured `final.c` arming the timer for
    /// every word here except the ABSTIME ones, and `2^32` truncating to 0 —
    /// `readv`/`writev`'s count is Linux's `int` and Linux's `UIO_MAXIOV`:
    /// `1024` is the last count that is a count, and a register holding `-1`
    /// is negative rather than enormous (the v.c/x.c probes).
    #[test]
    fn an_iov_count_is_an_int_up_to_unixs_own_bound() {
        assert_eq!(iov_count_verdict(0), Ok(0));
        assert_eq!(iov_count_verdict(1), Ok(1));
        assert_eq!(iov_count_verdict(1024), Ok(1024));
        assert_eq!(iov_count_verdict(1025), Err(err::EINVAL));
        assert_eq!(iov_count_verdict(usize::MAX), Err(err::EINVAL));
        assert_eq!(iov_count_verdict(0x1_0000_0000), Ok(0));
        assert_eq!(iov_count_verdict(0x1_0000_0401), Err(err::EINVAL));
    }

    /// `readahead`'s range words are signed, and only their sign is judged:
    /// a count of a terabyte is a promise, a negative one is a refusal.
    #[test]
    fn readahead_judges_the_sign_of_its_range_and_nothing_else() {
        assert_eq!(readahead_range_verdict(0, 4096), Ok(()));
        assert_eq!(readahead_range_verdict(0, 0), Ok(()));
        assert_eq!(readahead_range_verdict(0, 131_073), Ok(()));
        assert_eq!(readahead_range_verdict(0, i64::MAX), Ok(()));
        assert_eq!(readahead_range_verdict(1 << 62, i64::MAX), Ok(()));
        // `2^63` written as an unsigned count arrives here as a negative `i64`.
        assert_eq!(readahead_range_verdict(0, i64::MIN), Err(err::EINVAL));
        assert_eq!(readahead_range_verdict(-1, 0), Err(err::EINVAL));
        assert_eq!(readahead_range_verdict(-1, 4096), Err(err::EINVAL));
    }

    /// The two neighbouring doors judge their range differently, and only one
    /// of them refuses a sum that wraps.
    #[test]
    fn readahead_lets_its_range_wrap_and_sync_file_range_refuses_to() {
        // readahead: sign only.
        assert_eq!(readahead_range_verdict(1 << 62, i64::MAX), Ok(()));
        // sync_file_range: sign, then the sum.
        assert_eq!(
            sync_file_range_range_verdict(1 << 62, i64::MAX),
            Err(err::EINVAL)
        );
        assert_eq!(
            sync_file_range_range_verdict(1 << 62, 1 << 62),
            Err(err::EINVAL)
        );
        assert_eq!(sync_file_range_range_verdict(i64::MAX, 0), Ok(()));
        assert_eq!(sync_file_range_range_verdict(0, i64::MAX), Ok(()));
        assert_eq!(sync_file_range_range_verdict(0, 4096), Ok(()));
        assert_eq!(sync_file_range_range_verdict(-1, 4096), Err(err::EINVAL));
        assert_eq!(sync_file_range_range_verdict(0, -1), Err(err::EINVAL));
    }

    /// `fadvise64`'s two words: the advice is a closed 32-bit vocabulary, the
    /// range is signed and a wrapping sum is fine.
    #[test]
    fn fadvise_has_six_advices_and_a_signed_range_that_may_wrap() {
        for advice in 0usize..=5 {
            assert_eq!(fadvise_advice_verdict(advice), Ok(()));
        }
        for advice in [6usize, 7, 0xffff_ffff, 0x1_0000_0006] {
            assert_eq!(fadvise_advice_verdict(advice), Err(err::EINVAL));
        }
        // The top half of the register is not part of the `int` Linux reads.
        assert_eq!(fadvise_advice_verdict(0x1_0000_0003), Ok(()));
        assert_eq!(fadvise_range_verdict(0, 4096), Ok(()));
        assert_eq!(fadvise_range_verdict(0, 0), Ok(()));
        assert_eq!(fadvise_range_verdict(1 << 62, i64::MAX), Ok(()));
        assert_eq!(fadvise_range_verdict(-1, 0), Err(err::EINVAL));
        assert_eq!(fadvise_range_verdict(0, -1), Err(err::EINVAL));
        assert_eq!(fadvise_range_verdict(-4096, 4096), Err(err::EINVAL));
    }

    #[test]
    fn name_to_handle_at_takes_three_bits_and_refuses_the_rest() {
        for accepted in [0, 0x200, 0x400, 0x1000, 0x600, 0x1400, 0x1600] {
            assert_eq!(
                name_to_handle_at_flags_verdict(accepted),
                Ok(()),
                "{accepted:#x}"
            );
        }
        // The `int` Linux reads is the low half of the register, so the top
        // half is not a refusal: `0x1_0000_0000` is the flag word 0.
        assert_eq!(name_to_handle_at_flags_verdict(0x1_0000_0000), Ok(()));
        for refused in [0x100, 0x800, 0x2000, 0xffff_ffff, 0x1_0000_0100] {
            assert_eq!(
                name_to_handle_at_flags_verdict(refused),
                Err(err::EINVAL),
                "{refused:#x}"
            );
        }
    }

    /// `sync_file_range`'s flag word is three bits wide: 1, 2 and 4 are the
    /// vocabulary, `8` and every bit above it is `EINVAL`.
    #[test]
    fn sync_file_range_has_three_flag_bits_and_refuses_the_rest() {
        for word in [0usize, 1, 2, 3, 4, 5, 6, 7] {
            assert_eq!(sync_file_range_flags_verdict(word), Ok(()));
        }
        for word in [8usize, 0x10, 0x18, 0x7fff_fff8, 0x8000_0000] {
            assert_eq!(sync_file_range_flags_verdict(word), Err(err::EINVAL));
        }
        // A word wider than 32 bits is read as the `unsigned int` Linux reads.
        assert_eq!(sync_file_range_flags_verdict(0x1_0000_0000), Ok(()));
        assert_eq!(sync_file_range_flags_verdict(0x1_0000_0001), Ok(()));
    }

    /// before §6.124 the door refused all but `flags = 0`.
    #[test]
    fn timer_settime_flags_read_one_bit_and_ignore_the_rest() {
        assert!(!timer_settime_absolute(0));
        assert!(!timer_settime_absolute(2));
        assert!(!timer_settime_absolute(4));
        assert!(!timer_settime_absolute(6));
        assert!(!timer_settime_absolute(8));
        assert!(!timer_settime_absolute(0x7fff_fffe));
        assert!(!timer_settime_absolute(0xffff_fffe));
        // The word is 32-bit: a bit above the truncation point is ignored.
        assert!(!timer_settime_absolute(0x1_0000_0002));
        // Bit 0 is the meaningful one, from the low 32 bits.
        assert!(timer_settime_absolute(1));
        assert!(timer_settime_absolute(3));
        assert!(timer_settime_absolute(0xffff_ffff));
        assert!(timer_settime_absolute(0x1_0000_0001));
    }

    /// `setitimer`/`getitimer`'s `which` is an `int`: the low 32 bits name the
    /// clock, and every word the host's `width.c`/`final.c` passed above bit 31
    /// behaved exactly as the truncated word does. Before §6.125 the two
    /// handlers compared the whole `usize` register, so `2^32` was an `EINVAL`
    /// where Linux armed `ITIMER_REAL`, and a large word reached `itimer_swap`
    /// and indexed past the three-slot array.
    #[test]
    fn itimer_which_is_the_low_32_bits_of_the_register() {
        // The three clocks, spelled as the register would carry them.
        assert_eq!(itimer_which_verdict(0), Ok(0));
        assert_eq!(itimer_which_verdict(1), Ok(1));
        assert_eq!(itimer_which_verdict(2), Ok(2));
        // `2^32`, `2^32 + 1`, `2^32 + 2` truncate back to the three clocks:
        // the host armed a REAL timer for the first of these and read it back.
        assert_eq!(itimer_which_verdict(0x1_0000_0000), Ok(0));
        assert_eq!(itimer_which_verdict(0x1_0000_0001), Ok(1));
        assert_eq!(itimer_which_verdict(0x1_0000_0002), Ok(2));
        // Anything else - a plain 3, a truncated 3, a sign-extended -1, or all
        // bits set - is EINVAL, not an out-of-bounds index.
        assert_eq!(itimer_which_verdict(3), Err(err::EINVAL));
        assert_eq!(itimer_which_verdict(0x1_0000_0003), Err(err::EINVAL));
        assert_eq!(itimer_which_verdict(usize::MAX), Err(err::EINVAL));
        assert_eq!(itimer_which_verdict(0xffff_ffff), Err(err::EINVAL));
    }

    /// The two halves of §6.127 as one table: a runqueue answer is the
    /// machine's slice, and every other answer is zero — not a small slice.
    ///
    /// The readings this encodes (the d.c/e.c probes) are 2 ms
    /// for a runnable target and 0 for a blocked, stopped or zombie one, on a
    /// host whose HZ makes its own slice 2 ms. The value is the machine's;
    /// only "zero or not" is a contract, which is why this test asks both
    /// halves against a `hz` the test chooses rather than a constant.
    #[test]
    fn a_runqueue_answer_is_the_slice_and_everything_else_is_zero() {
        // One tick at 250 Hz, the rate both machines run their timer at.
        assert_eq!(rr_interval_nanos(true, 250), 4_000_000);
        // Off the runqueue: blocked, held at a stop, or a zombie. All zero.
        assert_eq!(rr_interval_nanos(false, 250), 0);
        // The value follows `hz` rather than a baked-in milliseconds figure -
        // a second machine with a different tick still answers its own slice.
        assert_eq!(rr_interval_nanos(true, 1000), 1_000_000);
        assert_eq!(rr_interval_nanos(true, 100), 10_000_000);
        // And zero is zero at every rate: this half must not scale.
        assert_eq!(rr_interval_nanos(false, 1000), 0);
        assert_eq!(rr_interval_nanos(false, 100), 0);
    }

    #[test]
    fn a_wall_timer_prints_the_clock_it_was_built_on_and_a_cpu_one_prints_the_encoded_word() {
        for wall in [0, 1, 7, 11] {
            assert_eq!(timer_clock_word(wall), wall);
        }
        assert_eq!(timer_clock_word(2), -6);
    }
}
