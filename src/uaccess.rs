//! The userland-boundary primitives: validate a caller's pointer, and turn a
//! filesystem error into the errno a caller reads.
//!
//! These two helpers were the last thing that made an ABI-layer module a
//! dependency of layers that sit *below* it. `net/*` and `drivers/drm/` copy
//! bytes to and from a caller's buffer, so they must ask "is this range the
//! caller's, and - for a fill - writable?"; and they turn a `VfsError` into the
//! negative errno userland expects. Neither question is a *syscall* concern - it
//! is a question about a user pointer, identical whether the answer is reached
//! through `read`, `sendmsg` or an ioctl - yet the helpers happened to live in
//! `syscall`, so every below-`syscall` caller had to reach *up* into it. That is
//! the inversion `ARCHITECTURE.md` §11.1.5 (V-9) records, and the reason they
//! now live here at the crate root: a leaf has no dispatch table underneath it
//! to drag along, and the errno table (`crate::err`) was given the same
//! treatment for the same reason.
//!
//! The function bodies are unchanged by the move - the semantics are the
//! contract, and a refactor must not quietly edit them. `syscall` re-exports
//! them so the paths its own handlers already use keep working; new callers
//! outside the ABI layer name `crate::uaccess`.

/// Upper bound on a single read or write.
pub(crate) const MAX_IO: usize = 1 << 20;

/// Map a VFS error onto the errno [`crate::syscall::linux::dispatch`] returns.
#[cfg(target_os = "none")]
pub(crate) fn err_of(e: crate::vfs::VfsError) -> isize {
    use crate::err;
    use crate::vfs::VfsError;
    match e {
        VfsError::NoEntry => err::ENOENT,
        VfsError::NotDir => err::ENOTDIR,
        VfsError::IsDir => err::EISDIR,
        VfsError::Exists => err::EEXIST,
        VfsError::NotEmpty => err::ENOTEMPTY,
        VfsError::Busy => err::EBUSY,
        // ESRCH: a membership write named no process the table holds - the
        // cgroup tree's `cgroup.procs` move of a pid that is not there.
        VfsError::NoData => err::ENODATA,
        VfsError::NoProcess => err::ESRCH,
        VfsError::BadFd => err::EBADF,
        VfsError::NoRoot | VfsError::Invalid => err::EINVAL,
        // EIO for an address `/proc/<pid>/mem` cannot reach: the page is not
        // the target's. Linux's own number for it.
        VfsError::Unmapped => err::EIO,
        VfsError::NoMemory => err::ENOMEM,
        VfsError::NoSpace => err::ENOSPC,
        VfsError::FileTooBig => err::EFBIG,
        VfsError::BrokenPipe => err::EPIPE,
        VfsError::Unsupported => err::EOPNOTSUPP,
        // EROFS: what Linux answers a write to a filesystem mounted
        // read-only, and what userland checks for before remounting.
        VfsError::ReadOnly => err::EROFS,
        // EIO: damage the filesystem can see. Reported rather than panicked on
        // for the same reason Linux reports it - a caller can be told, and a
        // machine that stops on one bad directory entry cannot tell anyone.
        VfsError::Corrupt => err::EIO,
        // EUCLEAN: the filesystem found a state it cannot serve and did not
        // repair - a directory entry naming an inode already deleted
        // (`ext4_iget`'s "deleted inode referenced"). Measured on a current
        // host: `stat` and `unlink` of exactly that state both answer
        // `-EUCLEAN`, which tells the caller to run `fsck`; `EIO` would say a
        // transfer failed instead (`docs/notes/` §3.33).
        VfsError::Unclean => err::EUCLEAN,
        // ESTALE: a file handle named an incarnation of an inode number that
        // no longer exists - the number was reused for a different file. Not a
        // damage report (`EIO`), which would say the disk is wrong: the disk is
        // fine, the handle is old, and Linux's own answer is ESTALE.
        VfsError::Stale => err::ESTALE,
        // EXDEV: a hard link whose two ends live on different filesystems.
        VfsError::CrossDevice => err::EXDEV,
        // EAGAIN, which is also EWOULDBLOCK: they are one errno here.
        VfsError::Again => err::EWOULDBLOCK,
        // EMFILE: the descriptor allowance is spent.
        VfsError::TooManyDescriptors => err::EMFILE,
        // ENFILE: the machine-wide open-file budget is spent.
        VfsError::FileTableFull => err::ENFILE,
        // ECANCELED: a timerfd whose CANCEL_ON_SET clock was set - the
        // read that would have counted its expirations reports the undoing
        // instead, which is timerfd_create(2)'s wording of the case.
        VfsError::Canceled => err::ECANCELED,
        // ENXIO: the device's name answers nothing for this caller. `/dev/tty`
        // without a controlling terminal is the whole case - POSIX's own
        // answer, and the one a shell reads as "job control off".
        // EACCES and EPERM, the two answers a permission check gives: the
        // first says the caller's identity may not, the second says the
        // operation is refused for a reason the bits cannot express.
        VfsError::Access => err::EACCES,
        VfsError::NotPermitted => err::EPERM,
        VfsError::NoDevice => err::ENXIO,
        // ENODEV: the descriptor's access to its device was revoked by
        // `EVIOCREVOKE`. A different fact from `NoDevice` - the device is there,
        // this reader is no longer allowed to it - but the same errno, because
        // Linux's `evdev_read`/`evdev_ioctl` answer a revoked client with
        // `ENODEV` and a caller branches on the number, not the reason.
        VfsError::Revoked => err::ENODEV,
        // ENOTCONN: the door is a socket's, and no connection stands
        // behind it - Linux's read(2) answer on an unconnected socket.
        VfsError::NotConnected => err::ENOTCONN,
        // ECONNREFUSED: a connected datagram's peer is gone. Linux answers
        // that send once with ECONNREFUSED and forgets the connection.
        VfsError::ConnectionRefused => err::ECONNREFUSED,
        // EINTR: the node was about to block and a catchable signal ended the
        // wait instead, having consumed nothing. This is what lets a full-screen
        // program's own timeout (SIGALRM from `alarm`/`setitimer`) or a resize
        // (SIGWINCH) break a terminal read - the measured Linux answer, and the
        // reason `vim` stops redrawing on a kernel where a blocked read sleeps
        // through the signal instead.
        VfsError::Interrupted => err::EINTR,
    }
}

/// Bring every page of a caller's buffer into the page tables before a
/// filesystem copies into or out of it.
///
/// [`buffer_ok`] answers whether the **mapping** permits the access; it does
/// not make a lazy page resident (its page-table walk falls back to the VMA
/// table for a page that has not been touched). A copy that faults under the
/// ext4 cache lock takes the scheduler's task-table lock in the fault path,
/// and a table holder that enters ext4 takes the cache lock - the inversion
/// measured on a four-core boot (`docs/notes/` §3.124). Touching one byte per
/// page here, outside every lock, resolves the page (and, for `write`, its
/// copy-on-write break) where a fault is safe. The value written back is the
/// one read, so the probe changes no byte; that read-modify-write is the same
/// shape Linux's `fault_in_pages_writeable` uses, and a caller that writes its
/// own buffer concurrently with the call is racing itself, not the kernel.
#[cfg(target_os = "none")]
pub(crate) fn fault_in(buf: usize, len: usize, write: bool, from_user: bool) {
    if !from_user || len == 0 {
        return;
    }
    // User pages are the ABI's 4 KiB on both machines (`mpos_vm::PAGE_SIZE`);
    // the walk only needs to touch once per page, and a larger stride would
    // touch fewer pages, never more.
    let end = buf.saturating_add(len);
    let mut at = buf & !(mpos_vm::PAGE_SIZE - 1);
    while at < end {
        // SAFETY: the range passed `buffer_ok`, which checked the mapping's
        // permission through the page tables and the VMA table; this only
        // resolves the residency that check did not force. Reading a byte of
        // the caller's own buffer, then putting the same byte back for a
        // kernel write, is a touch and not a modification.
        let p = at as *mut u8;
        let value = unsafe { core::ptr::read_volatile(p) };
        if write {
            unsafe { core::ptr::write_volatile(p, value) };
        }
        at += mpos_vm::PAGE_SIZE;
    }
}

/// The host build has no page tables and no caller's memory: its tests hand
/// real buffers and pass `from_user = false` where the distinction matters,
/// so a probe here would dereference an address the test made up.
#[cfg(not(target_os = "none"))]
#[allow(dead_code)] // the syscall handlers that call it are machine-only
pub(crate) fn fault_in(_buf: usize, _len: usize, _write: bool, _from_user: bool) {}

/// Validate a user buffer: length within bounds and pages accessible.
///
/// This is the kernel's first trust boundary - every `read`/`write`/`ioctl`
/// argument arrives here - which is why the one invariant that can be checked
/// for free lives at it. A length above [`MAX_IO`] is a program asking for
/// something no call may do, and answering `false` is correct; an address whose
/// sum with its length wraps the address space is the same refusal. The
/// invariant is on the *pair*, because each half alone is legal and a caller
/// whose arithmetic wrapped has handed a range that is not the one it meant.
#[mpos_contracts::debug_invariant(
    buf.checked_add(len).is_some(),
    "a user buffer's address plus its length must not wrap the address space"
)]
pub(crate) fn buffer_ok(buf: usize, len: usize, write: bool, from_user: bool) -> bool {
    len <= MAX_IO && (!from_user || user_accessible(buf, len, write))
}

/// The page-walk half of [`buffer_ok`]: is the range mapped and, for a read
/// performed by the kernel on the caller's behalf, writable?
///
/// On the machine this is the page table's answer. The host build has no
/// page tables - the tests that reach this layer hand it real memory and
/// call with `from_user = false` where the distinction matters - so the stub
/// answers "accessible" and the length bound above stays the real gate.
#[cfg(target_os = "none")]
fn user_accessible(buf: usize, len: usize, write: bool) -> bool {
    crate::hal::user_accessible(buf, len, write)
}

#[cfg(not(target_os = "none"))]
fn user_accessible(_buf: usize, _len: usize, _write: bool) -> bool {
    true
}
