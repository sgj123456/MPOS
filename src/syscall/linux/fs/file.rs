//! Linux-ABI file handlers: the path-carrying calls in Linux argument shapes.
//!
//! Linux passes paths as NUL-terminated strings - one pointer, no length
//! word - and many calls lead with a dirfd the path is relative to. That is
//! a different register layout from the mpos ABI's `(ptr, len)` pairs, so
//! these handlers decode the Linux shapes and speak to the VFS directly;
//! the mpos handlers in [`crate::syscall::fs`] keep their own callers.

use super::sync_nonblocking;
use alloc::string::String;
use alloc::sync::Arc;
use alloc::vec::Vec;

use crate::syscall::linux::abi;
// The flag words and helpers the handlers below spell by name; the values
// and their tests live in `abi`.
use crate::syscall::linux::abi::{
    AT_EMPTY_PATH, AT_FDCWD, AT_REMOVEDIR, AT_SYMLINK_NOFOLLOW, EFD_NONBLOCK, EFD_SEMAPHORE,
    F_DUPFD, F_DUPFD_CLOEXEC, F_GETFD, F_GETFL, F_GETLK, F_GETOWN, F_GETPIPE_SZ, F_OFD_GETLK,
    F_OFD_SETLK, F_OFD_SETLKW, F_SETFD, F_SETFL, F_SETLK, F_SETLKW, F_SETOWN, F_SETPIPE_SZ,
    FD_CLOEXEC, O_ACCMODE, O_CLOEXEC, O_CREAT, O_DIRECTORY, O_EXCL, O_NOFOLLOW, O_RDWR, O_TMPFILE,
    O_TRUNC, O_WRONLY, POLLERR, POLLFD_EVENTS, POLLFD_REVENTS, POLLFD_SIZE, POLLHUP, POLLIN,
    POLLNVAL, POLLOUT, StatTimes, normalize_path, write_stat,
};
use crate::syscall::{ARG_COUNT, MAX_IO, buffer_ok, cstr_arg, err, err_of};
use crate::vfs::file::O_PATH;
use crate::vfs::{FileSystem, Inode, NodeKind, R_OK, VfsResult, W_OK, X_OK};
// The concrete node types these handlers drive: the devices, and the socket
// families whose syscalls live here. Naming one is the *syscall* layer's job -
// it is the layer that knows which request belongs to which device - and it is
// exactly what the VFS stopped doing: `Inode` carries no method per device type
// any more, so a caller asks the node for its concrete type through
// `dyn Inode::as_any` instead (`NOTES.md` §11.2 Step B1, V-1). Gated with the
// modules they come from, which the host build does not compile.
// `drivers` is a machine module, and its node types are named here so the
// syscall layer can hand a device its own side effects (an evdev client's read
// position, a seat grab released on close, a uinput device unmade with its
// description). The hardware those types reach is on both machines now - the
// second one's input registry and GPU came up with its port - so the gate is
// `target_os = "none"` alone: the host build still cannot compile `drivers`.
#[cfg(target_os = "none")]
use crate::drivers::drm::DrmCard;
#[cfg(target_os = "none")]
use crate::drivers::uinput::Uinput;
#[cfg(target_os = "none")]
use crate::drivers::virtio::input::EvdevNode;

/// The owner an inode reports as, translated through the *reading* task's user
/// namespace: an id is stored once, in the parent namespace's numbering, and
/// every observation of it is mapped at the boundary (§6.3, USER - a mapping is
/// a translation, not a rename).
///
/// The translation belongs here rather than in `vfs` because it is the *reader*
/// that is being rendered: `Inode::owner()` is the stored id and stays the
/// stored id, since every permission check compares it against the caller's
/// stored identity (`vfs::may_as`, the sticky-bit rule in `may_remove`), and a
/// `vfs` that translated its own answers would refuse the wrong callers. The
/// boundary the map applies at is the ABI write, and `stat`, `fstat`,
/// `fstatat` and `statx` all render the stored id through here. A task that
/// never unshares reads its own ids back unmoved, because the machine's map is
/// the identity.
fn observed_owner(owner: (u32, u32)) -> (u32, u32) {
    let ns = crate::sched::current_user_ns();
    (ns.uid_to_inner(owner.0), ns.gid_to_inner(owner.1))
}

/// The stored permission word to report for `inode`, or `None` when the
/// filesystem has nothing to say and the kind's default is the honest answer.
///
/// The two cases a bare `u32` collapses are different facts, and only the inode
/// can tell them apart: a filesystem that *keeps* modes reports what it holds,
/// **including `0000`** (a file `chmod`ed to no bits, or one `mknod` was asked
/// for mode 0), where a filesystem that keeps none answers its kind's default
/// so directories stay traversable and devices usable. This asks
/// [`Inode::keeps_modes`](crate::vfs::Inode::keeps_modes) - the same question
/// the permission checks ask, which is why the *enforcement* was right while
/// the *report* was not: measured on a current host, a `mknodat(S_IFREG, 0)`
/// node answers `st_mode` `0o100000` and a `chmod 000` file answers the same,
/// where this kernel answered `0o100644` for both, because the stored word went
/// to `abi::mode_of` as a bare `u32` and `0` read as "nobody said". A nonzero
/// stored word is passed through as before, so a filesystem whose `mode()`
/// answers something without claiming to keep modes is unaffected.
fn reported_mode(inode: &Arc<dyn Inode>) -> Option<u32> {
    let stored = inode.mode();
    (stored != 0 || inode.keeps_modes()).then_some(stored)
}

/// The file a `linkat` source name leads to, with `AT_SYMLINK_FOLLOW`.
///
/// That is now the same walk every other following door uses: the resolver
/// denotes a *descriptor's* second name - `/proc/<pid>/fd/N` and the
/// `/dev/std*` links into it - as the file the descriptor holds, so following
/// the source is resolving it (see `crate::vfs::file::descriptor_inode`). The
/// flag still *means* something here, because the no-follow resolution beside
/// it stops at the link, and the two answers differ exactly as they do for any
/// other link.
fn followed_link(path: &str, base: Arc<dyn Inode>) -> VfsResult<Arc<dyn Inode>> {
    crate::vfs::resolve_at(path, base)
}

/// The inode a dirfd-led name resolves from: the descriptor's directory, or the
/// caller's cwd for `AT_FDCWD` - and the cwd *without looking at the descriptor
/// at all* when the name is absolute.
///
/// Linux asks the name's first character before it touches the dirfd. Measured
/// on a current host (`docs/notes/probes/probe_at_dirfd.c`, Linux 7.2.9), every member
/// of the family - `openat`, `openat2`, `newfstatat`, `statx`, `faccessat`,
/// `faccessat2`, `readlinkat`, `utimensat`, `futimesat`, `mkdirat`, `unlinkat`,
/// `symlinkat`, `renameat`, `renameat2`, `linkat` (both of its dirfds),
/// `fchmodat`, `fchmodat2`, `fchownat` and `mknodat` - serves an absolute name
/// through a descriptor nothing is open on,
/// and the descriptor's *kind* is not a question either: one open on a regular
/// file serves an absolute name too, where a relative name through that same
/// descriptor is `ENOTDIR` and through a closed one `EBADF`. Resolving the dirfd
/// first, whatever the name looked like, answered `EBADF` to a caller holding a
/// stale descriptor with an absolute path - a fallback Linux never makes such a
/// caller take - and the same difference was reachable through every one of
/// those calls, because they all came through one `base_of`.
///
/// Reading the name first is the rule and not an implementation detail, because
/// it is where the other half of Linux's order comes from: the name is copied in
/// `getname()` before `path_init()` looks at the descriptor, so a name the
/// kernel cannot read at all - a bad pointer, or a null one - is `EFAULT` rather
/// than the descriptor's `EBADF` (measured for every member above). Callers
/// therefore read their name *before* they ask this question.
///
/// The cwd this answers for an absolute name is never dereferenced: an absolute
/// name begins at the caller's root and the resolver ignores the start it is
/// handed, which is what makes passing the cwd here enough.
///
/// **An empty name is refused here too**, and for the same reason: it is a
/// question the *name* answers, so it comes before the descriptor is asked
/// anything - neither whether it is open nor what kind it is. Measured for all
/// nineteen doors (`docs/notes/probes/probe_at_dirfd.c`), an empty name answers
/// `ENOENT` through a closed dirfd, one open on a regular file *and* one open on
/// a directory, where the relative name beside it answers `EBADF`, `ENOTDIR` and
/// the walk's `ENOENT` respectively. This kernel reached the descriptor first,
/// so an empty name was `EBADF` or `ENOTDIR` - answers about the descriptor
/// where Linux's is about the name. `readlinkat` is the one caller that must not
/// come through here with an empty name and says so in its own comment: Linux
/// consults *its* descriptor first and only then refuses the name.
pub(crate) fn base_for(
    dirfd: i32,
    path: &str,
    cwd: &Arc<dyn Inode>,
) -> Result<Arc<dyn Inode>, isize> {
    if path.is_empty() {
        return Err(err::ENOENT);
    }
    if path.starts_with('/') || dirfd == abi::AT_FDCWD {
        return Ok(cwd.clone());
    }
    let file = crate::sched::current_fds()
        .clone_at(dirfd)
        .map_err(err_of)?;
    if file.metadata().kind != NodeKind::Dir {
        return Err(err::ENOTDIR);
    }
    Ok(file.inode())
}

/// The mode a newly created node gets: what the caller asked for, less the
/// process's file-creation mask. Every create masks - that is the whole of
/// what `umask` does - and the twelve bits are all a mode has.
fn masked_mode(mode: u32) -> u32 {
    mode & !crate::sched::current_umask() & 0o7777
}

/// `open`/`openat` shared tail: open the path, and on a miss with `O_CREAT`
/// make the file first, then open it.
fn open_linux(path: &str, flags: usize, mode: u32, base: Arc<dyn Inode>) -> isize {
    // O_TMPFILE - the bit over O_DIRECTORY - asks for an inode no name holds:
    // the caller writes it whole and `linkat`s it into the tree when it is
    // done, so a file is never seen half-written. `apk` refreshes a repository
    // index this way against its cache directory, and without it every `apk
    // add` fell back to a named temporary - the `APKINDEX.*.tmp.N` left behind
    // in `/var/cache/apk` was that fallback's fingerprint, and an index that
    // never landed under its real name is one that gets fetched again.
    //
    // The pairing is read the way Linux reads it: the bit without the flag is
    // not a spelling anyone meant. A filesystem that cannot keep an inode out
    // of the tree answers EOPNOTSUPP, which is what a caller with a fallback
    // is listening for.
    if flags & O_TMPFILE != 0 {
        if flags & O_DIRECTORY == 0 {
            return err::EINVAL;
        }
        // The directory the file is born into is what the name resolves to -
        // `openat(dirfd, ".")` names the directory itself.
        let dir = match crate::vfs::resolve_opt(path, Some(base)) {
            Ok(dir) => dir,
            Err(e) => return err_of(e),
        };
        // An unnamed inode is still an entry being made in this directory, so
        // the directory's bits decide - and they are asked before it exists,
        // so a refused create leaves nothing behind.
        if let Err(e) = crate::vfs::may_create_in(&dir) {
            return err_of(e);
        }
        let file = match if mode & 0o7777 != 0 {
            dir.create_tmpfile_with_mode(masked_mode(mode))
        } else {
            dir.create_tmpfile()
        } {
            Ok(file) => file,
            Err(e) => return err_of(e),
        };
        // The mode is the file's, as it is for any create - an unnamed inode
        // is made the same way and linked in later, and a caller with no name
        // to `chmod` afterwards has no second chance to say 04755. Package
        // extraction is that caller: apk unpacks a file through `O_TMPFILE`
        // and links it in, so a mode dropped here is a setuid helper that
        // arrives as 0644 and refuses to run.
        let fd = match crate::vfs::open_inode(file) {
            Ok(fd) => fd,
            Err(e) => return err_of(e),
        };
        // Nothing to truncate and no name to label: only `O_CLOEXEC` applies,
        // and it says the same thing here it says on any other open.
        if flags & O_CLOEXEC != 0 {
            let _ = crate::sched::current_fds().fd_flags_set(fd, crate::vfs::file::FD_CLOEXEC);
        }
        return fd as isize;
    }
    // Resolved before the base moves into `open_opt`, and used only if what
    // comes back is a directory.
    let label = recoverable_path(path, &base);
    // The access the flags ask for, in the bit set the triads use. `O_RDONLY`
    // is zero, so the access bits are a three-way choice rather than a flag:
    // reading, writing, or both. `O_TRUNC` is a write whatever the access bits
    // say - a file emptied by a caller who asked only to read it is the
    // combination Linux answers EACCES for.
    //
    // **`O_PATH` asks for nothing at all**, and that is the load-bearing half
    // of the flag rather than a courtesy: the descriptor exists so a caller may
    // hold a *name* it has no right to open, which is what `openat2`-style and
    // `/proc`-style doors are built on. Measured on Linux 7.3.4
    // (the opening2.c/shadow.c probes): as uid 1000,
    // `open("/etc/shadow", O_RDONLY)` is `EACCES` (mode `0600`, owned by
    // `nobody`) while `open("/etc/shadow", O_PATH)` is **served** - and the
    // descriptor it returns answers `EBADF` from `read`, `mmap` and `fsync`,
    // `fstat` reporting the real `0600`. The same holds for a file the caller
    // owns opened `0000`: `O_RDONLY` refuses, `O_PATH` does not. Linux reaches
    // it in `build_open_flags`, which sets `acc_mode = 0` for `O_PATH` and
    // looks at `MAY_OPEN` alone; the *parent directory's* search permission is
    // still asked, and still refused (measured: a `0000` directory's file is
    // `EACCES` under `O_PATH` too).
    //
    // This kernel asked `R_OK` before, so an `O_PATH` open of an unreadable
    // file was refused - the flag kept a caller out of a descriptor Linux hands
    // it, and the refusal looked like a permission bug in the *program* rather
    // than a divergence here. The pairing is deliberate: the same `O_PATH`
    // descriptor must then be refused by every door that would touch the bytes,
    // which is what the `is_path_only` checks below and in `File::pre_read`
    // are for.
    let path_only = flags & O_PATH as usize != 0;
    let want = if path_only {
        0
    } else {
        let mut want = match flags & O_ACCMODE {
            O_WRONLY => W_OK,
            O_RDWR => R_OK | W_OK,
            _ => R_OK,
        };
        if flags & O_TRUNC != 0 {
            want |= W_OK;
        }
        want
    };
    // Whether this open is what brought the name into being. Linux does not
    // check a mode against the caller who just asked for it: that is what
    // makes `open(name, O_CREAT | O_WRONLY, 0)` succeed and a second open of
    // the same name fail.
    let mut created = false;
    // O_EXCL refuses to open a name that is already there, whatever it names.
    if flags & O_CREAT != 0
        && !path_only
        && flags & O_EXCL != 0
        && crate::vfs::resolve_opt(path, Some(base.clone())).is_ok()
    {
        return err::EEXIST;
    }
    // O_NOFOLLOW: the caller asked that the open not traverse a symbolic link
    // at the final component. Resolve the path without following its last name
    // - a *walk*, so a mount covering that name is crossed exactly as it is
    // without the flag, which is Linux's answer for `lstat` and for this door
    // alike (measured, `docs/notes/probes/probe_mountpoint_doors.c`: `open(mount
    // point, O_NOFOLLOW)` succeeds and reads the mounted root) - and if what it
    // lands on is a link, ELOOP (measured on the host:
    // open(symlink, O_NOFOLLOW) is ELOOP, open(regular, O_NOFOLLOW) succeeds,
    // and intermediate links are still followed). The old handler defined no
    // O_NOFOLLOW at all, so the bit was silently dropped and the open followed
    // the very link the caller said to stop at - the classic `/tmp` defence,
    // and a §4.2 accept-and-drop with security meaning.
    //
    // **Unless `O_PATH` is there**, and that exception is the whole reason
    // `O_PATH|O_NOFOLLOW` exists: it is how a caller opens the *link itself*
    // rather than its target - the pair `readlink` has, for the `/proc`-style
    // doors that need a descriptor on a link. Measured on Linux 7.3.4
    // (the combos.c probe):
    //
    //     O_RDONLY|O_NOFOLLOW      -> ELOOP (40)
    //     O_PATH|O_NOFOLLOW        -> served, and `fstat` says S_ISLNK
    //     O_PATH                   -> served, the *target*
    //     O_DIRECTORY|O_NOFOLLOW   -> ENOTDIR (20), the kind asked first
    if flags & O_NOFOLLOW != 0
        && let Ok(inode) = crate::vfs::resolve_no_follow_at(path, base.clone())
        && inode.metadata().kind == NodeKind::Symlink
    {
        // `O_PATH|O_NOFOLLOW` is the one combination that opens the **link**
        // rather than refusing: it is how a caller holds a descriptor on a link
        // itself (measured, the combos.c probe: served, and `fstat`
        // says `S_ISLNK`). Every other combination is `ELOOP`, except that
        // `O_DIRECTORY` asks the kind first and answers `ENOTDIR` - a link is
        // not a directory - which is why the bit is tested before the refusal.
        // `O_DIRECTORY` is judged **first**, and it is a kind question rather
        // than a link one: a symlink is not a directory, so the answer is
        // `ENOTDIR` (20) and not the `ELOOP` the flag pair would give. Measured
        // (`combos.c`): `O_DIRECTORY|O_NOFOLLOW` on a link is `ENOTDIR`.
        if flags & O_DIRECTORY != 0 {
            return err::ENOTDIR;
        }
        if flags & O_PATH as usize == 0 {
            return err::ELOOP;
        }
        return match crate::vfs::open_inode(inode) {
            Ok(fd) => {
                if let Ok(file) = crate::sched::current_fds().clone_at(fd) {
                    file.set_born(flags as u32);
                    file.set_status(flags as u32);
                }
                fd as isize
            }
            Err(e) => err_of(e),
        };
    }
    let opened = match crate::vfs::open_opt(path, Some(base.clone()), flags) {
        Ok(fd) => Ok(fd),
        // **Not under `O_PATH`**, where the create flag is folded away and a
        // missing name is simply `ENOENT`: measured, Linux 7.3.4
        // (the opening2.c probe) - `open(missing, O_PATH|O_CREAT)`
        // answers `ENOENT` **and creates nothing**, while this kernel made the
        // file and returned a descriptor. A flag that exists so a caller can
        // name a thing without acting on it must not be the thing that brings
        // the name into being.
        Err(crate::vfs::VfsError::NoEntry) if flags & O_CREAT != 0 && !path_only => {
            // O_EXCL names an existing file EEXIST; a missing directory, no
            // space: the create error is the answer, not a retry.
            //
            // A new name is a write to the directory and finding where it goes
            // is a search, so the parent's bits are asked first - and a refusal
            // here is a create that leaves nothing behind.
            if let Ok((parent, _)) = crate::vfs::split_parent(path)
                && let Ok(dir) = crate::vfs::resolve_opt(parent, Some(base.clone()))
                && let Err(e) = crate::vfs::may_create_in(&dir)
            {
                return err_of(e);
            }
            let parent_for_news = match crate::vfs::split_parent(path) {
                Ok((parent, name)) => crate::vfs::resolve_opt(parent, Some(base.clone()))
                    .ok()
                    .map(|dir| (dir, alloc::string::String::from(name))),
                Err(_) => None,
            };
            if let Err(e) = if mode & 0o7777 != 0 {
                crate::vfs::create_file_opt_with_mode(path, Some(base.clone()), masked_mode(mode))
                    .map(|_| ())
            } else {
                crate::vfs::create_file_opt(path, Some(base.clone())).map(|_| ())
            } {
                return err_of(e);
            }
            created = true;
            if let Some((dir, name)) = parent_for_news {
                // `create_file_opt` makes a file, so this name's create event
                // carries no `IN_ISDIR` - and the bit has to come from the
                // child rather than from the directory the name landed in.
                crate::vfs::inotify::emit_child(&dir, crate::vfs::inotify::IN_CREATE, &name, false);
            }
            crate::vfs::open_opt(path, Some(base), flags)
        }
        Err(e) => Err(e),
    };
    match opened {
        Ok(fd) => {
            // The refusals the name earns once it resolves, the ones Linux's
            // may_open makes: a directory opened for writing - the access
            // bits, since O_RDONLY is zero - or with O_TRUNC, a write with
            // the serial number filed off, is EISDIR; and O_DIRECTORY over
            // anything but a directory is ENOTDIR. O_CREAT is *not* refused:
            // on a directory that already exists it is the ordinary
            // "ensure this is here" idiom, and Linux opens it. Saying yes
            // hands back a descriptor whose first real use fails with an
            // errno the caller has no way to connect to the open that
            // succeeded. The refused descriptor is closed on the way out: a
            // refusal that leaks the fd it refused would be a second bug
            // answering the first.
            if let Ok(file) = crate::sched::current_fds().clone_at(fd) {
                let dir = file.metadata().kind == NodeKind::Dir;
                if dir && (flags & O_ACCMODE != 0 || flags & O_TRUNC != 0) {
                    let _ = crate::sched::current_fds().close(fd);
                    return err::EISDIR;
                }
                if flags & O_DIRECTORY != 0 && !dir {
                    let _ = crate::sched::current_fds().close(fd);
                    return err::ENOTDIR;
                }
                // The permission check is last of the refusals, so the shape
                // errors above keep their errno, and it is skipped for a name
                // this very open created.
                if !created && want != 0 {
                    let inode = file.inode();
                    if let Err(e) = crate::vfs::may_access(&inode, want) {
                        let _ = crate::sched::current_fds().close(fd);
                        return err_of(e);
                    }
                    // A node with no write operation refuses a write-mode
                    // open whoever the caller is: Linux's `do_dentry_open`
                    // asks the method, and root's `open(O_WRONLY)` of a
                    // read-only sysfs attribute is `EACCES` there while its
                    // `O_WRONLY` of a `0444` regular file is a descriptor
                    // (measured, the q.c probe; `docs/notes/`
                    // §3.25). The word was asked a line above; this is the
                    // other half of what an open for writing needs.
                    if want & W_OK != 0 && !inode.has_write_method() {
                        let _ = crate::sched::current_fds().close(fd);
                        return err::EACCES;
                    }
                    // Then the inode's own flags, and only for an open that
                    // means to write. `chattr(1)` is precise about both: an
                    // immutable file "cannot be opened in write mode", and an
                    // append-only one "can only be opened in append mode for
                    // writing". That is why the refusal is *here*, at the open,
                    // rather than left to the write - a caller that opens a file
                    // it may not write to should hear so before it starts.
                    //
                    // The write path asks the same questions again, and that is
                    // not redundant: a flag can be set on a file somebody is
                    // already holding open, and the flag is a fact about the
                    // file rather than about the description Linux's
                    // `rw_verify_area` exists for the same reason.
                    if want & W_OK != 0 {
                        if crate::vfs::is_immutable(&inode) {
                            let _ = crate::sched::current_fds().close(fd);
                            return err::EPERM;
                        }
                        if crate::vfs::is_append_only(&inode)
                            && flags & crate::vfs::file::O_APPEND as usize == 0
                        {
                            let _ = crate::sched::current_fds().close(fd);
                            return err::EPERM;
                        }
                    }
                }
                // `O_NOATIME` is the one promise a stranger may not ask for:
                // Linux's `do_dentry_open` refuses it unless the caller owns
                // the file or holds `CAP_FOWNER`. It is asked after
                // `may_open`'s shape and access refusals - `open(dir,
                // O_WRONLY|O_NOATIME)` is `EISDIR`, not `EPERM` - and the
                // measurement is `docs/notes/probes/probe_atime.c`: a 65534 child's
                // open of a root file is `EPERM`, the owner's is 0.
                if flags & crate::vfs::file::O_NOATIME as usize != 0 {
                    let inode = file.inode();
                    if inode.owner().0 != crate::sched::current_fs_owner().0
                        && !crate::sched::current_credentials().capable(crate::cred::CAP_FOWNER)
                    {
                        let _ = crate::sched::current_fds().close(fd);
                        return err::EPERM;
                    }
                }
                // The node's own last word, once the shape, the word and the
                // flags have answered: Linux's `proc_reg_open` calls the file's
                // own `open`, and `/proc/<pid>/auxv` and `/proc/<pid>/environ`
                // grab the task's address space there (`mm_access`). That is
                // where a zombie's `ESRCH` comes from - and why the refusal is
                // here and not in `open_replacement`, which runs before the
                // permission word and would answer a stranger `ESRCH` where
                // Linux answers `EACCES` (the s.c probe).
                if let Err(e) = file.inode().open_check() {
                    let _ = crate::sched::current_fds().close(fd);
                    return err_of(e);
                }
            }
            // Where this description lives, recorded for the `st_dev` both
            // doors report. The label is the path it was opened by, and the
            // filesystem that serves a path is decided by the mount table, so
            // this is the one moment the answer is free. Without it `fstat`
            // had to guess from the inode, and an inode does not name its
            // filesystem - see `File::dev`.
            if let Some(path) = label.as_deref()
                && let Ok(file) = crate::sched::current_fds().clone_at(fd)
            {
                file.set_dev(crate::vfs::mount::dev_of_path(&absolute(path)));
            }
            // A directory description remembers the path it was opened by, so
            // a later `fchdir` can give the cwd a name `getcwd` reads back. A
            // character device remembers too: libc's `ttyname` names the tty
            // by reading `/proc/self/fd/<n>`, and a nameless descriptor reads
            // back as nothing at all. So does an ordinary file, for the same
            // door and one more: Linux's `maps` names a file mapping by the
            // path the descriptor was opened by, and the search-by-inode
            // fallback `display_name` does cannot answer for a file whose name
            // was taken away - measured on a guest, a private mapping of a
            // regular file printed a blank name column where Linux prints the
            // path (`docs/notes/` §6.68).
            if let Some(label) = label
                && let Ok(file) = crate::sched::current_fds().clone_at(fd)
                && matches!(
                    file.metadata().kind,
                    crate::vfs::NodeKind::Dir
                        | crate::vfs::NodeKind::CharDev
                        | crate::vfs::NodeKind::File
                )
            {
                file.set_label(label);
            }
            // The flag word this open is going to report, which for an
            // `O_PATH` one is Linux's **folded** word: `build_open_flags`
            // does `flags &= O_DIRECTORY | O_NOFOLLOW | O_PATH` and
            // `acc_mode = 0`, so an open asked for with
            // `O_PATH|O_APPEND|O_NONBLOCK|O_SYNC|O_TRUNC|O_NOFOLLOW`
            // answers `F_GETFL = 0x220000` - `O_PATH|O_NOFOLLOW` only
            // (measured, Linux 7.3.4, the fold.c probe).
            // This kernel reported the whole word plus the access bits
            // (`0x208001` for `O_PATH|O_WRONLY`, measured on the guest), so
            // `F_GETFL` claimed an `O_PATH` descriptor was writable: the
            // same inversion as asking the file's mode at the open, and the
            // half that made `may_write` answer yes.
            //
            // Computed once here, before the two description calls below that
            // both want it (the access mode and the flag word), and outside
            // their `if let` arms because it reads only the local flag word.
            //
            // The fold is here rather than in `File::set_born` because the
            // bits it keeps are the *machine's* `O_DIRECTORY` and
            // `O_NOFOLLOW` numbers, and `vfs` cannot name `abi`.
            let recorded = if path_only {
                (flags as u32) & (O_PATH | O_DIRECTORY as u32 | O_NOFOLLOW as u32)
            } else {
                flags as u32
            };
            // The close events need the access mode from the moment it is
            // still only the open's flags: the description keeps it, and the
            // `IN_OPEN` report rides the same clone.
            if let Ok(file) = crate::sched::current_fds().clone_at(fd) {
                file.mark_opened_for(!path_only && flags & O_ACCMODE != 0);
                // A descriptor that never opened the file has no access mode to
                // record: Linux's `acc_mode = 0` means `read`/`write` see no
                // `FMODE_READ`/`FMODE_WRITE` at all. `O_PATH` is `0o1000_0000`
                // here, so the access bits of the *word* survive the fold and
                // would otherwise be stored as `ACC_RDWR` for
                // `O_PATH|O_RDWR`.
                file.set_access(if path_only {
                    0
                } else {
                    (flags & O_ACCMODE) as u32
                });
                crate::vfs::inotify::emit(&file.inode(), crate::vfs::inotify::IN_OPEN, "");
                crate::vfs::fanotify::notice_open(&file.inode());
                // An evdev client's read position starts here, at the
                // description that will do the reading: Linux hands a client
                // its own event buffer at `open`, so an event that arrives
                // before the first read is still that client's to read.
                #[cfg(target_os = "none")]
                if let Some(ev) = file.inode().as_any().downcast_ref::<EvdevNode>() {
                    ev.opened(file.ofd());
                }
            }
            // `O_CLOEXEC` is part of the open flags, not a property of the file:
            // it says the descriptor must not survive the next `execve`. Left
            // unrecorded, an inherited descriptor keeps a pipe or a lock open
            // past the exec that was meant to end it.
            if flags & O_CLOEXEC != 0 {
                let _ = crate::sched::current_fds().fd_flags_set(fd, crate::vfs::file::FD_CLOEXEC);
            }
            // The half of the open's flag word that outlives the open and is
            // the caller's to change later: `O_APPEND`, `O_NONBLOCK` and
            // `O_NOATIME` (the members of `SETFL_MASK`). Storing it here is
            // what makes `O_APPEND` bite at all - a description that never
            // learned it writes at its cursor, which for a fresh open is the
            // start of the file, so a log writer overwrites the beginning of
            // its own log instead of appending - and what lets a later
            // `F_SETFL` clear an `O_NOATIME` the open carried, as Linux does.
            // `set_status` keeps only those bits, and the access mode is
            // already recorded in the field `F_GETFL` composes its word from.
            if let Ok(file) = crate::sched::current_fds().clone_at(fd) {
                file.set_status(recorded);
                // And the other half of the word: everything the caller asked
                // for that the open answered without spending it -
                // `O_DIRECTORY`, `O_NOFOLLOW`, `O_PATH`, `O_SYNC` and the rest
                // of `O_*`, which Linux's `F_GETFL` reports back because its
                // `filp->f_flags` kept them. Without this a caller that
                // compares the word against what it opened with sees a
                // disagreement on Linux's answer for every one of them
                // (`docs/uapi/` §5.2 carried it as a gap; item 49 closes it).
                //
                // `recorded` rather than `flags`: for an `O_PATH` open it is
                // Linux's folded word, and storing `O_APPEND`/`O_NONBLOCK` on a
                // descriptor that opened nothing is how `F_GETFL` came to
                // advertise status bits the flag word had already dropped.
                file.set_born(recorded);
                // What landed is the masked word. `O_NONBLOCK` has to reach the
                // node that does the blocking; `O_NOATIME` has no node to sync
                // with - [`File::read`] reads the effective word itself.
                sync_nonblocking(&file, file.status());
            }
            // `O_TRUNC` empties an existing file as part of the open, which is
            // what a writer that reopens a name is promising: what it writes
            // now is the whole file. Without it, `wget -O page.html` over a
            // longer page leaves the new page followed by the old one's tail.
            //
            // **Not under `O_PATH`**: the word is folded away first (see
            // `recorded` above), so `open(O_PATH|O_TRUNC)` on a 10-byte file
            // leaves all 10 bytes - measured, Linux 7.3.4
            // (the fold.c probe: the size is unchanged after the
            // call, with `F_GETFL` reporting no `O_TRUNC`). Here the truncate
            // ran anyway, which turned a descriptor that only names the file
            // into an operation on its contents - the same inversion as the
            // `O_PATH|O_WRONLY` write authority below.
            //
            // A truncate that the file's own flags refuse follows the *open*
            // out of here rather than being swallowed: `O_TRUNC` on an
            // immutable file is `EPERM` in Linux, and a kernel that opened the
            // file and quietly left it whole would be answering the wrong
            // question in the only way a caller cannot see.
            if flags & O_TRUNC != 0
                && !path_only
                && let Ok(file) = crate::sched::current_fds().clone_at(fd)
            {
                let inode = file.inode();
                if inode.metadata().kind == crate::vfs::NodeKind::File {
                    if let Err(e) = crate::vfs::may_alter(&inode) {
                        let _ = crate::vfs::close(fd);
                        return err_of(e);
                    }
                    // `O_TRUNC` is a resize, and Linux's `do_open` reaches the
                    // same `do_truncate` for it - measured, opening a `4755`
                    // file with it stores `0755`.
                    let _ = inode.truncate(0);
                    crate::vfs::remove_privs(&inode);
                }
            }
            fd as isize
        }
        Err(e) => err_of(e),
    }
}

/// The absolute path `path` names, when this is an open whose spelling can be
/// recovered: an absolute path, or a relative one taken against the cwd. A
/// relative path resolved against some other directory descriptor names a file
/// the walk from `/` would have to search for, so it is left unnamed and
/// `fchdir` falls back to searching.
fn recoverable_path(path: &str, base: &Arc<dyn Inode>) -> Option<alloc::string::String> {
    if path.starts_with('/') {
        Some(normalize_path(path, "/"))
    } else if Arc::ptr_eq(base, &crate::sched::current_cwd()) {
        Some(normalize_path(path, &crate::sched::current_cwd_path()))
    } else {
        None
    }
}

/// `open(path, flags, mode)` - the mode is ignored, as for every open here:
/// opens are read/write-capable and nothing is inherited across an exec that
/// does not happen.
pub fn open(args: [usize; ARG_COUNT], cwd: &Arc<dyn Inode>) -> isize {
    let path = match cstr_arg(args[0], true) {
        Ok(path) => path,
        Err(e) => return e,
    };
    open_linux(&path, args[1], args[2] as u32, cwd.clone())
}

/// `openat(dirfd, path, flags, mode)`.
pub fn openat(args: [usize; ARG_COUNT], cwd: &Arc<dyn Inode>) -> isize {
    // The name is read before the descriptor is looked at, because `base_for`
    // needs it and because that is Linux's own order - see its comment.
    let path = match cstr_arg(args[1], true) {
        Ok(path) => path,
        Err(e) => return e,
    };
    let base = match base_for(args[0] as i32, &path, cwd) {
        Ok(base) => base,
        Err(e) => return e,
    };
    open_linux(&path, args[2], args[3] as u32, base)
}

/// `stat(path, buf)` and `lstat(path, buf)`: the pre-`*at` spellings, which are
/// `fstatat` at the caller's cwd. `lstat` is the one that names the link rather
/// than what it points at.
pub fn stat_legacy(nr: u64, args: [usize; ARG_COUNT], cwd: &Arc<dyn Inode>) -> isize {
    let flags = if nr == crate::syscall::linux::nr::LSTAT {
        AT_SYMLINK_NOFOLLOW
    } else {
        0
    };
    newfstatat([AT_FDCWD as usize, args[0], args[1], flags, 0, 0], cwd)
}

/// `fstat(fd, buf)` - the fd's description, not a path, is what is statted.
pub fn fstat(args: [usize; ARG_COUNT]) -> isize {
    let (fd, buf) = (args[0] as i32, args[1]);
    let (meta, dev, rdev, stored, nlink, owner, times) =
        match crate::sched::current_fds().clone_at(fd) {
            Ok(file) => {
                let inode = file.inode();
                // The filesystem a descriptor belongs to is the one the path it
                // was opened through is served by - the same answer `stat` by
                // path gives, which is what libc's `ttyname` compares the two
                // sides of, and what a lock-and-verify caller needs to agree. A
                // descriptor with no path of its own falls back to the
                // mount-table lookup, and a nameless one to the root.
                let dev = match file.dev() {
                    Some(dev) => dev,
                    None => match file.label() {
                        Some(path) => crate::vfs::mount::dev_of_path(&path),
                        None => crate::vfs::mount::dev_of_inode(&inode),
                    },
                };
                (
                    file.metadata(),
                    dev,
                    inode.rdev(),
                    reported_mode(&inode),
                    inode.nlink(),
                    inode.owner(),
                    StatTimes {
                        atime: inode.atime(),
                        mtime: inode.mtime(),
                        ctime: inode.ctime(),
                    },
                )
            }
            Err(e) => return err_of(e),
        };
    write_stat(
        buf,
        &meta,
        dev,
        rdev,
        stored,
        nlink,
        observed_owner(owner),
        times,
    )
}

/// `flock(fd, operation)` - the advisory whole-file lock `apk` takes on its
/// database before it will touch it.
///
/// Owned by the **open file description**, not the process, which is Linux's
/// rule and the one that makes `flock` usable for the `apk` database lock: two
/// independent `open()`s of one file in *one* process contend with each other,
/// while a `dup`ed descriptor shares the lock its original was given. So the
/// owner below is the description's identity, and only `release_description`
/// knows which locks die with it.
pub fn flock(args: [usize; ARG_COUNT]) -> isize {
    let file = match crate::sched::current_fds().clone_at(args[0] as i32) {
        Ok(file) => file,
        Err(e) => return err_of(e),
    };
    let op = args[1] as i32;
    const LOCK_SH: i32 = 1;
    const LOCK_EX: i32 = 2;
    const LOCK_NB: i32 = 4;
    const LOCK_UN: i32 = 8;
    if op & !(LOCK_SH | LOCK_EX | LOCK_NB | LOCK_UN) != 0 {
        return err::EINVAL;
    }
    // Exactly one of SH/EX/UN selects the operation; a request for both lock
    // kinds, or for none, is the `EINVAL` the man page spells.
    let kind = match op & (LOCK_SH | LOCK_EX | LOCK_UN) {
        LOCK_SH => Some(crate::vfs::locks::LockKind::Read),
        LOCK_EX => Some(crate::vfs::locks::LockKind::Write),
        LOCK_UN => None,
        _ => return err::EINVAL,
    };
    // An `O_PATH` descriptor takes no lock: the lock belongs to the *open file*
    // and an `O_PATH` one never opened the file. Measured on Linux 7.3.4
    // (the order3.c probe): `flock(O_PATH, LOCK_SH)` is `EBADF`,
    // and the `EINVAL` for a bad operation outranks it (`flock(O_PATH, 0x99)` is
    // `EINVAL`) - which is why this sits *after* the word's validation and not
    // before it. On the guest this kernel **granted the lock**: `flock(O_PATH,
    // LOCK_EX|LOCK_NB)` answered 0, and a second `flock(LOCK_EX|LOCK_NB)` on an
    // ordinary descriptor of the same file then answered `EAGAIN` - a
    // name-only descriptor holding a lock `apk`'s database lock can be taken
    // through.
    if file.is_path_only() {
        return err::EBADF;
    }
    #[cfg(target_os = "none")]
    {
        let inode = file.inode();
        let dev = crate::vfs::mount::fs_id_of_inode(&inode);
        let ino = file.metadata().ino;
        // The description, not the caller: `dup` shares an `Arc<File>`, so the
        // same pointer *is* the same open file description, and two `open()`s
        // of one file are two pointers however few processes are involved.
        let ofd = Arc::as_ptr(&file) as u64;
        let pid = crate::sched::current_tgid().0 as u32;
        // A whole-file lock covers `[0, infinity)`, in the `Whole` class that
        // never interacts with an `fcntl` record lock, and it blocks unless
        // `LOCK_NB` was asked for.
        lock_take(
            dev,
            ino,
            ofd,
            pid,
            crate::vfs::locks::LockClass::Whole,
            kind,
            0,
            crate::vfs::locks::INF,
            op & LOCK_NB == 0,
            false,
        )
    }
    #[cfg(not(target_os = "none"))]
    {
        let _ = kind;
        0
    }
}

/// `ftruncate(fd, length)` - the resize `wget` asks of its output before it
/// writes and `apk`'s fetcher asks of its temp file after it does.
///
/// The resize is real, and has to be: a shorter file keeps no tail. A writer
/// that only overwrites from the front - and `O_TRUNC` that only forgets to
/// matter - leaves the new bytes followed by whatever the old file had that
/// the new one does not, which is a corrupt file nothing complains about.
pub fn ftruncate(args: [usize; ARG_COUNT]) -> isize {
    let length = args[1] as isize;
    if length < 0 {
        return err::EINVAL;
    }
    let file = match crate::sched::current_fds().clone_at(args[0] as i32) {
        Ok(file) => file,
        Err(e) => return err_of(e),
    };
    // `O_PATH` **first**, and that order is the whole finding: this door judged
    // its length argument before it looked at the descriptor, so
    // `ftruncate(O_PATH_fd, 0)` answered `EINVAL` (a legal length refused for
    // the wrong reason) where Linux answers `EBADF`. Measured raw on 7.3.4
    // (the t.c probe): every descriptor-taking door refuses
    // `EBADF` for an `O_PATH` descriptor, and `EBADF` outranks the argument.
    if file.is_path_only() {
        return err::EBADF;
    }
    // Linux refuses to resize anything but a regular file, and `EINVAL` is
    // what a caller reads as "this descriptor is not that": a pipe, a
    // terminal, a socket. A pipe's inode reports [`NodeKind::File`] - the
    // vocabulary's only word for an unnamed channel, and the word `epoll`'s
    // pollable test reads it by - so the pipe is asked about separately, or the
    // refusal comes from the node's default `truncate` as `EOPNOTSUPP`.
    // Measured on the host (`docs/notes/probes/probe_fsize.c`): `ftruncate` answers
    // `EINVAL` on *both* ends of a pipe - the read end through the write-mode
    // check below, and the write end because a pipe's inode has no `setattr`
    // for the resize to reach.
    if file.metadata().kind != NodeKind::File || file.inode().as_pipe().is_some() {
        return err::EINVAL;
    }
    // `ftruncate` is a write, so a descriptor opened read-only is refused - and
    // the file is left whole. Measured on the host: `ftruncate` on an
    // `O_RDONLY` fd answers `EINVAL` and the size is unchanged, while an
    // `O_WRONLY` fd truncates happily (`0`, size follows) - so the rule is
    // "may it write?", which is `File::may_write`, not `check_writable`: this
    // call's own errno is `EINVAL` where the `write(2)` door owes `EBADF`. A
    // descriptor that never carried a path `open` (a socket, a pipe, an
    // anonymous buffer) holds the permissive default and is unaffected - and it
    // fails the file check above anyway.
    if !file.may_write() {
        return err::EINVAL;
    }
    // The inode's own flags, after the descriptor's: `chattr +i` on a file
    // somebody is already holding open still refuses the truncate, and
    // `chattr +a` refuses it too - which is the one place the two flags do not
    // differ, because cutting a file back is the operation `a` exists to
    // prevent.
    if let Err(e) = crate::vfs::may_alter(&file.inode()) {
        return err_of(e);
    }
    match file.inode().truncate(length as u64) {
        Ok(()) => {
            // A resize is a change to the bytes, whichever way it goes - down
            // or up - so the set-id bits go with it (`docs/notes/probes/probe_suid_write.c`:
            // both directions of `ftruncate` on a `4755` file store `0755`).
            crate::vfs::remove_privs(&file.inode());
            crate::vfs::inotify::emit(&file.inode(), crate::vfs::inotify::IN_MODIFY, "");
            crate::vfs::fanotify::notice_modify(&file.inode());
            0
        }
        Err(e) => err_of(e),
    }
}

/// `truncate(path, length)` - `ftruncate` by name instead of descriptor.
pub fn truncate(args: [usize; ARG_COUNT], cwd: &Arc<dyn Inode>) -> isize {
    let length = args[1] as isize;
    if length < 0 {
        return err::EINVAL;
    }
    let path = match cstr_arg(args[0], true) {
        Ok(path) => path,
        Err(e) => return e,
    };
    let inode = match crate::vfs::resolve_opt(&path, Some(cwd.clone())) {
        Ok(inode) => inode,
        Err(e) => return err_of(e),
    };
    // Only a regular file has a size to set, and Linux's two answers for what
    // is not one are the ones `setattr_prepare` gives: a directory is `EISDIR`,
    // and anything else that is not a regular file is `EINVAL` - measured
    // through `syscall(2)` on the host (`docs/notes/probes/probe_fsize.c`), where
    // `/tmp` answers `EISDIR` and `/dev/null` answers `EINVAL`. The question is
    // asked here rather than left to the node, because the node's default
    // `truncate` answers `EOPNOTSUPP` - the refusing shape `src/vfs/ext4/`'s own
    // inode already gets right for its tree (`Dir` is `IsDir`, everything else
    // that is not a file is `Invalid`), and this door is the one that reaches
    // every other filesystem's nodes.
    // A pipe reports `NodeKind::File` too - the vocabulary's only word for an
    // unnamed channel - so it is asked beside the kind, exactly as `ftruncate`
    // asks it (§5.1 item 22). The path spelling answers Linux's `EINVAL` for
    // *both* of a pipe's ends, measured through `syscall(2)` on a current host
    // (`docs/notes/probes/probe_fdlink.c`, where the name is a pipe's own
    // `/proc/self/fd/<N>` as well as a `mknod`'d FIFO in `docs/notes/probes/probe_fsize.c`),
    // and this door is the one that reaches it now that the walk denotes a
    // descriptor's second name as the file behind it.
    match inode.metadata().kind {
        NodeKind::File if inode.as_pipe().is_none() => {}
        NodeKind::Dir => return err::EISDIR,
        _ => return err::EINVAL,
    }
    // Emptying a file is a write to it, whatever the caller's descriptor
    // situation: Linux asks for write permission here, and `truncate` on a
    // file the caller may only read is EACCES rather than a silent success.
    if let Err(e) = crate::vfs::may_access(&inode, crate::vfs::W_OK) {
        return err_of(e);
    }
    if let Err(e) = crate::vfs::may_alter(&inode) {
        return err_of(e);
    }
    match inode.truncate(length as u64) {
        Ok(()) => {
            // The same door as `ftruncate`'s, reached by name rather than by
            // descriptor: the resize costs the file its set-id bits.
            crate::vfs::remove_privs(&inode);
            crate::vfs::inotify::emit(&inode, crate::vfs::inotify::IN_MODIFY, "");
            crate::vfs::fanotify::notice_modify(&inode);
            0
        }
        Err(e) => err_of(e),
    }
}

/// `fstatfs(fd, buf)` - filesystem facts for whatever `fd` is open on. The
/// filesystem is the one the descriptor was *opened on*, keyed by the device
/// number the open recorded, which is what makes this door and `statfs` on the
/// same path one answer: a descriptor carries no path, and an inode does not
/// name the filesystem it sits in, so a file inside a mount would otherwise
/// report the root. Measured on a current host (`docs/notes/probes/probe_fstatfs.c`,
/// Linux 7.2.11), and every shape agrees there.
pub fn fstatfs(args: [usize; ARG_COUNT]) -> isize {
    let file = match crate::sched::current_fds().clone_at(args[0] as i32) {
        Ok(f) => f,
        Err(e) => return err_of(e),
    };
    // The descriptor's own device number when the open recorded one; the
    // inode-identity walks stay for a descriptor no path made (a pipe end, a
    // socket, an anonymous inode) - those really are on the root filesystem,
    // which is what the fallback names.
    // The *device number* answers three fields at once, and it is the same
    // number `fstat`'s `st_dev` reports - `f_fsid` is its Linux encoding
    // (`abi::encode_fsid`), not a second identity this door invents. A
    // descriptor no path made keeps the inode walk, which names the root.
    let (fsid, fstype, stats) = match file.dev() {
        Some(dev) => (
            abi::encode_fsid(dev),
            crate::vfs::mount::fstype_of_dev(dev),
            crate::vfs::mount::fs_stats_of_dev(dev),
        ),
        None => {
            let inode = file.inode().clone();
            (
                abi::encode_fsid(crate::vfs::mount::dev_of_inode(&inode)),
                crate::vfs::mount::fstype_of_inode(&inode),
                crate::vfs::mount::fs_stats_of_inode(&inode),
            )
        }
    };
    write_statfs(args[1], &fstype, fsid, stats)
}

/// `statfs(path, buf)` - the path spelling of `fstatfs`, and the one that
/// carries real information: the deepest mountpoint prefixing the path is
/// the filesystem that serves it.
pub fn statfs(args: [usize; ARG_COUNT], cwd: &Arc<dyn Inode>) -> isize {
    let path = match cstr_arg(args[0], true) {
        Ok(path) => path,
        Err(e) => return e,
    };
    match crate::vfs::resolve_opt(&path, Some(cwd.clone())) {
        Ok(_) => {
            let abs = absolute(&path);
            let stats = crate::vfs::mount::fs_stats_of_path(&abs);
            let (_id, fstype) = crate::vfs::mount::fs_of_path(&abs);
            // The same number `stat` on this path gives as `st_dev`, encoded
            // the same way - so the two doors cannot disagree about which
            // filesystem answered.
            let fsid = abi::encode_fsid(crate::vfs::mount::dev_of_path(&abs));
            write_statfs(args[1], &fstype, fsid, stats)
        }
        Err(e) => err_of(e),
    }
}

/// The absolute, normalized spelling of a path a syscall was handed, for the
/// filesystem lookup: `st_dev` and `statfs`'s type both key on the path, and
/// `.` names whatever the caller's cwd is.
fn absolute(path: &str) -> alloc::string::String {
    if path.starts_with('/') {
        crate::vfs::path::normalize(path)
    } else {
        let cwd = crate::sched::current_cwd_path();
        crate::vfs::path::normalize(&alloc::format!("{}/{}", cwd.trim_end_matches('/'), path))
    }
}

/// `newfstatat(dirfd, path, buf, flags)` - stat by path, relative to `dirfd`.
pub fn newfstatat(args: [usize; ARG_COUNT], cwd: &Arc<dyn Inode>) -> isize {
    let (dirfd, path_ptr, buf, flags) = (args[0] as i32, args[1], args[2], args[3]);
    let path = match cstr_arg(path_ptr, true) {
        Ok(path) => path,
        Err(e) => return e,
    };
    // AT_EMPTY_PATH is the fstatat spelling of "stat the descriptor".
    if path.is_empty() {
        if flags & AT_EMPTY_PATH == 0 {
            return err::ENOENT;
        }
        let (meta, dev, rdev, stored, nlink, owner, times) =
            match crate::sched::current_fds().clone_at(dirfd) {
                Ok(file) => {
                    let inode = file.inode();
                    let dev = match file.dev() {
                        Some(dev) => dev,
                        None => match file.label() {
                            Some(path) => crate::vfs::mount::dev_of_path(&path),
                            None => crate::vfs::mount::dev_of_inode(&inode),
                        },
                    };
                    (
                        file.metadata(),
                        dev,
                        inode.rdev(),
                        reported_mode(&inode),
                        inode.nlink(),
                        inode.owner(),
                        StatTimes {
                            atime: inode.atime(),
                            mtime: inode.mtime(),
                            ctime: inode.ctime(),
                        },
                    )
                }
                Err(e) => return err_of(e),
            };
        return write_stat(
            buf,
            &meta,
            dev,
            rdev,
            stored,
            nlink,
            observed_owner(owner),
            times,
        );
    }
    let base = match base_for(dirfd, &path, cwd) {
        Ok(base) => base,
        Err(e) => return e,
    };
    // `lstat` is the one call that wants the link and not its target, so it
    // walks to the parent and looks the name up there - a resolver that
    // followed links would hand back the very thing it was told not to.
    let (meta, rdev, stored, nlink, owner, times) = if flags & AT_SYMLINK_NOFOLLOW != 0 {
        match crate::vfs::resolve_no_follow_at(&path, base) {
            Ok(inode) => (
                inode.metadata(),
                inode.rdev(),
                reported_mode(&inode),
                inode.nlink(),
                inode.owner(),
                StatTimes {
                    atime: inode.atime(),
                    mtime: inode.mtime(),
                    ctime: inode.ctime(),
                },
            ),
            Err(e) => return err_of(e),
        }
    } else {
        match crate::vfs::resolve_opt(&path, Some(base)) {
            Ok(inode) => (
                inode.metadata(),
                inode.rdev(),
                reported_mode(&inode),
                inode.nlink(),
                inode.owner(),
                StatTimes {
                    atime: inode.atime(),
                    mtime: inode.mtime(),
                    ctime: inode.ctime(),
                },
            ),
            Err(e) => return err_of(e),
        }
    };
    let dev = crate::vfs::mount::dev_of_path(&absolute(&path));
    write_stat(
        buf,
        &meta,
        dev,
        rdev,
        stored,
        nlink,
        observed_owner(owner),
        times,
    )
}

/// `statx(dirfd, path, flags, mask, buf)` - the extended stat uutils calls.
///
/// Every `STATX_BASIC_STATS` bit the caller asked for is filled; timestamps
/// are not, and the mask says so. The struct is zeroed through `stx_mnt_id`
/// (152 bytes) first, so fields the caller did not ask about read as absent.
pub fn statx(args: [usize; ARG_COUNT], cwd: &Arc<dyn Inode>) -> isize {
    let (dirfd, path_ptr, flags, mask, buf) =
        (args[0] as i32, args[1], args[2], args[3] as u32, args[4]);
    // A flag word outside Linux's statx vocabulary is EINVAL, and
    // `AT_SYMLINK_NOFOLLOW` is honoured, not ignored: the old handler discarded
    // it (`_flags`) and always resolved the link, so an `lstat`-style statx
    // (which `ls -l`, `stat` and uutils reach for) reported the *target's*
    // metadata while claiming success - a success with data describing the wrong
    // node, the §4.2 wrong-shape answer. `fstatat` already split here; statx now
    // does the same.
    if !abi::statx_flags_are_known(flags) {
        return err::EINVAL;
    }
    let path = match cstr_arg(path_ptr, true) {
        Ok(path) => path,
        Err(e) => return e,
    };
    // An empty path names the descriptor, but only when the caller said so:
    // Linux requires AT_EMPTY_PATH and answers ENOENT for the unannounced form.
    let (meta, dev, rdev, stored, nlink, owner, times) = if path.is_empty() {
        if flags & AT_EMPTY_PATH == 0 {
            return err::ENOENT;
        }
        match crate::sched::current_fds().clone_at(dirfd) {
            Ok(file) => {
                let inode = file.inode();
                // The same ladder `fstat`/`fstatat` climb for `st_dev`: a
                // descriptor that knows its device says so, one carrying a path
                // is looked up by it, and one with neither is the root's.
                let dev = match file.dev() {
                    Some(dev) => dev,
                    None => match file.label() {
                        Some(path) => crate::vfs::mount::dev_of_path(&path),
                        None => crate::vfs::mount::dev_of_inode(&inode),
                    },
                };
                (
                    file.metadata(),
                    dev,
                    inode.rdev(),
                    reported_mode(&inode),
                    inode.nlink(),
                    inode.owner(),
                    StatTimes {
                        atime: inode.atime(),
                        mtime: inode.mtime(),
                        ctime: inode.ctime(),
                    },
                )
            }
            Err(e) => return err_of(e),
        }
    } else {
        let base = match base_for(dirfd, &path, cwd) {
            Ok(base) => base,
            Err(e) => return e,
        };
        // `AT_SYMLINK_NOFOLLOW` asks for the link, not its target: take the same
        // parent-and-name no-follow walk `fstatat`'s `lstat` uses, rather than
        // the following resolver.
        let resolved = if flags & AT_SYMLINK_NOFOLLOW != 0 {
            crate::vfs::resolve_no_follow_at(&path, base)
        } else {
            crate::vfs::resolve_opt(&path, Some(base))
        };
        // `stx_dev_major`/`minor` is the same `st_dev` `stat` answers with, so
        // it is looked up the same way - by the path, against the table of
        // mounts - and `statx` therefore agrees with `newfstatat` about a file
        // reached by a `dirfd` exactly as far as `newfstatat` agrees with
        // `stat`. Sharing that limit is the point: two answers to one question
        // that disagree are worse than two that are both approximate.
        let dev = crate::vfs::mount::dev_of_path(&absolute(&path));
        match resolved {
            Ok(inode) => (
                inode.metadata(),
                dev,
                inode.rdev(),
                reported_mode(&inode),
                inode.nlink(),
                inode.owner(),
                StatTimes {
                    atime: inode.atime(),
                    mtime: inode.mtime(),
                    ctime: inode.ctime(),
                },
            ),
            Err(e) => return err_of(e),
        }
    };

    // The byte layout - the zeroed struct, its field offsets, the
    // `STATX_BASIC_STATS` mask answer - is the ABI, and lives in `abi` where the
    // host tests can walk it field by field. This side only resolves what the
    // struct says.
    abi::write_statx(
        buf,
        mask,
        &meta,
        dev,
        stored,
        rdev,
        nlink,
        observed_owner(owner),
        times,
    )
}

/// The `access` question, for all three spellings: may the process whose ids
/// are `me` do `mode` to `inode`?
///
/// `mode` is the `R_OK`/`W_OK`/`X_OK` bit set, and `F_OK` - zero - asks only
/// that the name is there, which resolving it has already answered. `me` is
/// the identity to ask about: the **real** ids for `access(2)`, and either
/// pair for the `faccessat` family, which is what `AT_EACCESS` selects.
fn access_check(inode: &Arc<dyn Inode>, mode: usize, me: (u32, u32)) -> isize {
    if mode & !(R_OK as usize | W_OK as usize | X_OK as usize) != 0 {
        return err::EINVAL;
    }
    if mode == 0 {
        return 0;
    }
    // The ids are the door's (`access(2)`'s real pair, or the effective one
    // under `AT_EACCESS`), and the capabilities are the caller's current ones
    // either way - Linux's `capable()` reads `current_cred()` whatever ids the
    // door chose, which is [`crate::vfs::caller_as`]'s whole reason.
    match crate::vfs::may_as(crate::vfs::caller_as(me.0, me.1), inode, mode as u32) {
        Ok(()) => 0,
        Err(e) => err_of(e),
    }
}

/// The identity an `access` call asks about: the effective pair when
/// `AT_EACCESS` is set, the real one otherwise.
fn access_ids(flags: usize) -> (u32, u32) {
    if flags & abi::AT_EACCESS != 0 {
        crate::sched::current_owner()
    } else {
        crate::sched::current_real_owner()
    }
}

/// `access(path, mode)` - may the caller reach `path` for `mode`?
///
/// The ids asked about are the **real** ones, not the effective ones: this is
/// the call a setuid program makes to find out what the user who invoked it
/// could do, and answering with its own raised privileges would make the
/// question meaningless.
pub fn access(args: [usize; ARG_COUNT], cwd: &Arc<dyn Inode>) -> isize {
    let path = match cstr_arg(args[0], true) {
        Ok(path) => path,
        Err(e) => return e,
    };
    match crate::vfs::resolve_opt(&path, Some(cwd.clone())) {
        Ok(inode) => access_check(&inode, args[1], crate::sched::current_real_owner()),
        Err(e) => err_of(e),
    }
}

/// `faccessat(dirfd, path, mode, flags)` - the dirfd form of access.
pub fn faccessat(args: [usize; ARG_COUNT], cwd: &Arc<dyn Inode>) -> isize {
    let path = match cstr_arg(args[1], true) {
        Ok(path) => path,
        Err(e) => return e,
    };
    let base = match base_for(args[0] as i32, &path, cwd) {
        Ok(base) => base,
        Err(e) => return e,
    };
    match crate::vfs::resolve_opt(&path, Some(base)) {
        Ok(inode) => access_check(&inode, args[2], access_ids(args[3])),
        Err(e) => err_of(e),
    }
}

// ---------------------------------------------------------------------------
// extended attributes
// ---------------------------------------------------------------------------

/// The inode a descriptor names, for the `f*` xattr spellings. The descriptor
/// only has to be open; the attribute's target is then the file it holds, and an
/// `O_RDONLY` descriptor is as good as a writable one (measured: the fd forms
/// answer on both, because the call names the file rather than its contents).
///
/// Linux answers `EBADF` for these calls over an `O_PATH` descriptor, and
/// since item 297 this kernel makes one - so the rule is owed rather than
/// vacuously satisfied. The check below is the one line all four `f*xattr`
/// doors share; `t-open-path` drives each of them raw (`fgetxattr`,
/// `flistxattr`, `fsetxattr`, `fremovexattr`), because a helper's check is a
/// promise about every caller of it, not a claim about one door.
fn xattr_inode_of_fd(fd: i32) -> Result<Arc<dyn Inode>, isize> {
    let file = crate::sched::current_fds().clone_at(fd).map_err(err_of)?;
    // One refusal here covers all four `f*` xattr doors, because they all reach
    // the file through this helper: an `O_PATH` descriptor names the file and
    // does not open it, so `fgetxattr`/`fsetxattr`/`flistxattr`/`fremovexattr`
    // are each `EBADF` (measured raw on Linux 7.3.4
    // (the t.c probe), where this kernel served all four).
    if file.is_path_only() {
        return Err(err::EBADF);
    }
    Ok(file.inode())
}

/// The node a path names, checked the way the xattr layer reaches it: the
/// `l`-forms act on a final symlink rather than its target, so they resolve
/// without following. Whether the caller follows is the only difference.
fn xattr_lookup(path: &str, cwd: &Arc<dyn Inode>, follow: bool) -> Result<Arc<dyn Inode>, isize> {
    let resolved = if follow {
        crate::vfs::resolve_opt(path, Some(cwd.clone()))
    } else {
        crate::vfs::resolve_no_follow_at(path, cwd.clone())
    };
    resolved.map_err(err_of)
}

/// An attribute name, read with the budget Linux's xattr layer gives it: 255
/// bytes, and anything longer is `ERANGE` rather than the `ENAMETOOLONG` a
/// *path* gets.
///
/// The difference is measured, not guessed: a 256-byte name answered `ERANGE`
/// on Linux, and the name is checked before the path is walked, so the read has
/// to succeed far enough to be judged (a plain [`cstr_arg`] would stop the
/// answer at its own 255-byte path limit and report the wrong errno).
fn xattr_name(ptr: usize) -> Result<alloc::string::String, isize> {
    crate::syscall::cstr_limit(ptr, true, crate::vfs::xattr::NAME_MAX).map_err(|e| {
        if e == err::ENAMETOOLONG {
            err::ERANGE
        } else {
            e
        }
    })
}

/// Whether a node of this kind keeps `user.*` attributes at all.
///
/// Measured: a regular file, a directory and a unix socket take them, while a
/// FIFO, a device node and a symlink answer `EPERM` on `set` and `ENODATA`/`0`
/// on `get`/`list`. The rule is the generic layer's - it is the same on every
/// filesystem - so it is decided here, before the filesystem is asked. That is
/// also why a ramfs FIFO, which keeps no store at all, still answers `EPERM`
/// rather than `EOPNOTSUPP`.
fn kind_takes_user_xattrs(kind: NodeKind) -> bool {
    matches!(kind, NodeKind::File | NodeKind::Dir | NodeKind::Socket)
}

/// Which of the three name-taking shapes an `*xattr` call is, for the arguments
/// that only some of them carry.
///
/// The three forms of one call differ only in how the target is reached - by
/// path, by path without following a final link, or by descriptor - so they
/// answer the same shape and share one handler per form.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Xattr {
    /// `getxattr` and its `l`/`f` forms: a name, then a buffer the store fills.
    Get,
    /// `setxattr` and its `l`/`f` forms: a value of `size` bytes, and the flags
    /// word saying how it may land.
    Set,
    /// `removexattr` and its `l`/`f` forms: the name, and nothing else.
    Remove,
}

impl Xattr {
    fn of(nr: u64) -> Xattr {
        use crate::syscall::linux::nr;
        match nr {
            nr::SETXATTR | nr::LSETXATTR | nr::FSETXATTR => Xattr::Set,
            nr::REMOVEXATTR | nr::LREMOVEXATTR | nr::FREMOVEXATTR => Xattr::Remove,
            _ => Xattr::Get,
        }
    }
}

/// The errno a name or store refusal is answered with. The vocabulary lives in
/// `vfs::xattr` so the store and the handlers refuse in the same words.
fn xattr_errno(e: crate::vfs::xattr::Error) -> isize {
    use crate::vfs::xattr::Error;
    match e {
        Error::Range => err::ERANGE,
        Error::Invalid => err::EINVAL,
        Error::Unsupported => err::EOPNOTSUPP,
        Error::NotPermitted => err::EPERM,
        Error::NoData => err::ENODATA,
        Error::Exists => err::EEXIST,
        Error::TooBig => err::E2BIG,
        // The mount's room. Linux's tmpfs does not spend `size=` on attributes
        // (measured, `docs/notes/` §3.20), so this is this kernel's own bound;
        // `ENOSPC` is the number a tmpfs answers when its size is reached, so a
        // caller that treats one number as "the filesystem is full" sees the
        // same thing on both doors.
        Error::NoSpace => err::ENOSPC,
    }
}

/// The checks that need neither the target nor its store: the flags word, the
/// value's size, and the name's place in the vocabulary. The name's namespace
/// comes back, because it decides what the target is asked for next.
///
/// The order is the measured one: an undefined flags bit answered `EINVAL` for
/// a path that would have answered `ENOENT`, the 64 KiB value cap answered
/// `E2BIG` before the pointer was looked at, and the empty name answered
/// `ERANGE` before the walk (`getxattr("/nope", "")` was `ERANGE`, not
/// `ENOENT`). `XATTR_CREATE` and `XATTR_REPLACE` together are *not* an error
/// in Linux - they combine into "must exist and must not exist", so the answer
/// follows the attribute's existence (`EEXIST` when it is there, `ENODATA`
/// when it is not), which is why the store, not this check, applies them.
fn xattr_checks(
    op: Xattr,
    name: &str,
    args: &[usize; ARG_COUNT],
) -> Result<crate::vfs::xattr::Namespace, isize> {
    use crate::vfs::xattr;
    if op == Xattr::Set {
        if let Err(e) = xattr::check_flags(args[4] as u32) {
            return Err(xattr_errno(e));
        }
        // The value's cap is the store's, not the filesystem's: one fixed
        // Linux number, and it is decided before the pointer is read.
        if args[3] > xattr::VALUE_MAX {
            return Err(err::E2BIG);
        }
    }
    xattr::classify(name).map_err(xattr_errno)
}

/// The refusals a resolved target is asked for, in the order the measured
/// answers put them: the namespace first, then the kind, then whether the
/// node's filesystem keeps a store at all.
fn xattr_answer(
    op: Xattr,
    ns: crate::vfs::xattr::Namespace,
    inode: &Arc<dyn Inode>,
    name: &str,
    args: [usize; ARG_COUNT],
) -> isize {
    use crate::vfs::xattr::{Namespace, XattrOps};
    if ns != Namespace::User {
        // `system.*` is what Linux answers `EOPNOTSUPP` for when no filesystem
        // has a handler for it, and this kernel keeps no namespace but
        // `user.*`. `security.*` and `trusted.*` are refused with the same
        // errno because the properties they carry - an LSM's labels, an
        // attribute only root can see - have nothing here to keep them
        // honest; the divergence is named in `docs/notes/` §3.15.
        return err::EOPNOTSUPP;
    }
    if !kind_takes_user_xattrs(inode.metadata().kind) {
        return match op {
            Xattr::Get => err::ENODATA,
            Xattr::Set | Xattr::Remove => err::EPERM,
        };
    }
    let Some(store) = inode.xattr_store() else {
        // The filesystem keeps no store: Linux's answer for a filesystem with
        // no xattr support, and the reason the call is wired to a handler at
        // all. Before it was, the number fell through to `ENOSYS`, which a
        // caller reads as "this kernel has no such call" and may handle far
        // more bluntly than one unsupported filesystem.
        return err::EOPNOTSUPP;
    };
    match op {
        Xattr::Get => xattr_get(&store, name, args[2], args[3]),
        Xattr::Set => xattr_set(&store, name, args[2], args[3], args[4]),
        Xattr::Remove => match store.remove(name) {
            Ok(()) => 0,
            Err(e) => xattr_errno(e),
        },
    }
}

/// `getxattr`'s body: the size-probe protocol and the buffer.
///
/// A zero size asks how long the value is and touches no buffer (measured: the
/// pointer may be anything, `(void*)1` included); a positive one must fit the
/// value or be `ERANGE`, and a pointer this kernel cannot write is `EFAULT`.
/// The store's own answers come first, which is Linux's order too: a missing
/// attribute is `ENODATA` whatever the buffer, and there is no cap on the size
/// this direction may name (`getxattr` with a 70000-byte buffer is not
/// `E2BIG`; only `setxattr`'s value is capped).
fn xattr_get(
    vault: &dyn crate::vfs::xattr::XattrOps,
    name: &str,
    buf: usize,
    size: usize,
) -> isize {
    let mut slot: Option<&mut [u8]> = None;
    if size != 0 {
        if !buffer_ok(buf, size, true, true) {
            return err::EFAULT;
        }
        slot = Some(unsafe { core::slice::from_raw_parts_mut(buf as *mut u8, size) });
    }
    match vault.get(name, slot) {
        Ok(n) => n as isize,
        Err(e) => xattr_errno(e),
    }
}

/// `setxattr`'s body: copy the value, then hand it to the store with its flags
/// word. Empty is a value (measured: a zero-length attribute reads back as
/// length 0), so only a non-zero size reads the pointer.
fn xattr_set(
    vault: &dyn crate::vfs::xattr::XattrOps,
    name: &str,
    value: usize,
    size: usize,
    flags: usize,
) -> isize {
    let bytes: &[u8] = if size == 0 {
        &[]
    } else {
        if !buffer_ok(value, size, false, true) {
            return err::EFAULT;
        }
        unsafe { core::slice::from_raw_parts(value as *const u8, size) }
    };
    match vault.set(name, bytes, flags as u32) {
        Ok(()) => 0,
        Err(e) => xattr_errno(e),
    }
}

/// `listxattr`'s body. The names are NUL-terminated and laid end to end, with
/// no trailing separator; the size-probe protocol is the get call's (a zero
/// size returns the total and ignores the pointer). A node that keeps no names
/// lists nothing and writes nothing, so a FIFO answers 0 and leaves the buffer
/// alone - unlike `get`, which answers `ENODATA` there.
fn xattr_list(inode: &Arc<dyn Inode>, buf: usize, size: usize) -> isize {
    use crate::vfs::xattr::XattrOps;
    if !kind_takes_user_xattrs(inode.metadata().kind) {
        return 0;
    }
    let Some(store) = inode.xattr_store() else {
        return err::EOPNOTSUPP;
    };
    let mut slot: Option<&mut [u8]> = None;
    if size != 0 {
        if !buffer_ok(buf, size, true, true) {
            return err::EFAULT;
        }
        slot = Some(unsafe { core::slice::from_raw_parts_mut(buf as *mut u8, size) });
    }
    match store.list(slot) {
        Ok(n) => n as isize,
        Err(e) => xattr_errno(e),
    }
}

/// `getxattr`/`setxattr`/`removexattr` and their `l`-prefixed forms. The three
/// take a path then an attribute name in the first two slots; `follow` is the
/// difference between a call and its `l` form.
pub fn xattr_path(nr: u64, args: [usize; ARG_COUNT], cwd: &Arc<dyn Inode>, follow: bool) -> isize {
    let op = Xattr::of(nr);
    let path = match cstr_arg(args[0], true) {
        Ok(path) => path,
        Err(e) => return e,
    };
    let name = match xattr_name(args[1]) {
        Ok(name) => name,
        Err(e) => return e,
    };
    let ns = match xattr_checks(op, &name, &args) {
        Ok(ns) => ns,
        Err(e) => return e,
    };
    let inode = match xattr_lookup(&path, cwd, follow) {
        Ok(inode) => inode,
        Err(e) => return e,
    };
    xattr_answer(op, ns, &inode, &name, args)
}

/// `fgetxattr`/`fsetxattr`/`fremovexattr`: the descriptor form. A bad descriptor
/// is `EBADF` before the name is even looked at, as the descriptor table check
/// happens first.
pub fn xattr_fd(nr: u64, args: [usize; ARG_COUNT]) -> isize {
    let op = Xattr::of(nr);
    let inode = match xattr_inode_of_fd(args[0] as i32) {
        Ok(inode) => inode,
        Err(e) => return e,
    };
    let name = match xattr_name(args[1]) {
        Ok(name) => name,
        Err(e) => return e,
    };
    let ns = match xattr_checks(op, &name, &args) {
        Ok(ns) => ns,
        Err(e) => return e,
    };
    xattr_answer(op, ns, &inode, &name, args)
}

/// `listxattr`/`llistxattr`: path, then a buffer to fill - no name argument.
pub fn xattr_list_path(args: [usize; ARG_COUNT], cwd: &Arc<dyn Inode>, follow: bool) -> isize {
    let path = match cstr_arg(args[0], true) {
        Ok(path) => path,
        Err(e) => return e,
    };
    let inode = match xattr_lookup(&path, cwd, follow) {
        Ok(inode) => inode,
        Err(e) => return e,
    };
    xattr_list(&inode, args[1], args[2])
}

/// `flistxattr`: the descriptor form of the list call.
pub fn xattr_list_fd(args: [usize; ARG_COUNT]) -> isize {
    let inode = match xattr_inode_of_fd(args[0] as i32) {
        Ok(inode) => inode,
        Err(e) => return e,
    };
    xattr_list(&inode, args[1], args[2])
}
/// Wall-clock seconds, the value `UTIME_NOW` resolves to - the same sum
/// `gettimeofday` reports (the boot epoch plus elapsed ticks).
fn wall_now() -> u64 {
    crate::vfs::now_seconds()
}

/// `struct timespec` as `utimensat` reads it: seconds, nanoseconds.
#[repr(C)]
struct Utimespec {
    sec: i64,
    nsec: i64,
}

/// The two `tv_nsec` sentinels that are not a clock value at all: use the
/// current time, or leave that clock as it is. Their values are the ABI's.
const UTIME_NOW: i64 = (1 << 30) - 1;
const UTIME_OMIT: i64 = (1 << 30) - 2;

/// Which of Linux's timestamps questions a call is asking.
///
/// The three handlers below take their clocks in three different structs, and
/// what the permission check turns on is not the struct but the *shape* of the
/// request: a null pointer means both clocks to `now`, and Linux spells that
/// `ATTR_TOUCH`; a pointer means at least one clock named, which is
/// `ATTR_TIMES_SET` - and the two are asked of different questions, so a
/// caller that may write a file somebody else owns may still not name a time
/// for it.
///
/// Measured whole on a current host (the probe_capable_scope.sh own probe,
/// as a root caller with its capabilities dropped one at a time, against files
/// that belong to uid 1000):
///
/// ```text
///                                       whole set  -CAP_FOWNER  -FOWNER,-DAC_OVERRIDE
/// utimensat(NULL) on another's 0600          0          0            EACCES
/// utimensat(NULL) on another's 0666          0          0               0
/// utimensat({NOW, NOW}) on 0600/0666         0          0         EACCES / 0
/// utimensat({NOW, OMIT}) on either           0        EPERM           EPERM
/// utimensat({explicit, explicit}) on either  0        EPERM           EPERM
/// utimensat({OMIT, OMIT}) on either          0          0               0
/// ```
///
/// So three things: the `now` form accepts **write permission** (the third
/// column's `0666` row is `0` with no capability at all, and its refusal is
/// `EACCES` - the bits' answer), the named form does not (both its rows are
/// `EPERM` whatever the bits say), and a call that names nothing but
/// `UTIME_OMIT` changes nothing and is asked nothing. One clock named and one
/// omitted takes the named form's answer, so it is the pointer that decides
/// rather than the values.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum TimesShape {
    /// A null pointer: both clocks to now - Linux's `ATTR_TOUCH`.
    BothToNow,
    /// A pointer, and something to set - Linux's `ATTR_TIMES_SET`.
    Setting,
    /// A pointer naming `UTIME_OMIT` for both clocks: nothing to ask.
    Nothing,
}

/// The permission half of the three timestamp handlers' shared tail, asked in
/// whichever of its two shapes the call is: the caller's standing on the node.
///
/// The node's own flags are [`crate::vfs::may_modify`]'s question, asked beside
/// this one rather than inside it - an immutable inode refuses the clocks with
/// `EPERM` whatever the caller's standing is, which is the answer `chattr(1)`
/// shows, and the one this kernel gave before either question existed.
fn may_set_times(inode: &Arc<dyn Inode>, shape: TimesShape) -> Result<(), isize> {
    let caller = crate::vfs::current_caller();
    match shape {
        TimesShape::Nothing => Ok(()),
        TimesShape::BothToNow => crate::vfs::may_touch(caller, inode),
        TimesShape::Setting => crate::vfs::may_setattr(caller, inode),
    }
    .map_err(err_of)
}

/// The tail all three timestamps handlers share: the node's flags, the
/// caller's standing on it, and the store.
///
/// It really is one tail now - `utimensat`, `futimesat` and `utime` differ
/// only in which struct they read the clocks out of and in which sentinels
/// that struct can carry, so the two questions every one of them asks live here
/// rather than in three copies that can drift apart.
fn store_times(inode: &Arc<dyn Inode>, atime: u64, mtime: u64, shape: TimesShape) -> isize {
    // The clocks are metadata, so an immutable inode refuses them.
    if let Err(e) = crate::vfs::may_modify(inode) {
        return err_of(e);
    }
    // A node whose timestamps are a mirror of something else refuses the
    // request outright, and it refuses it for root too - `/proc/<pid>` is the
    // case Linux measured (the p2.c probe). It is asked before the
    // caller's standing, because this is the node's answer and not a verdict
    // about who is asking.
    if inode.refuses_times_change() {
        return err::EPERM;
    }
    if let Err(e) = may_set_times(inode, shape) {
        return e;
    }
    match inode.set_times(atime, mtime) {
        Ok(()) => {
            crate::vfs::inotify::emit(inode, crate::vfs::inotify::IN_ATTRIB, "");
            crate::vfs::fanotify::notice_attrib(inode);
            0
        }
        Err(e) => err_of(e),
    }
}

/// One clock's new value from a `timespec`, resolving the sentinels: `keep` is
/// what the node holds now (`UTIME_OMIT`), and a plain value is its seconds.
/// A nanosecond field that is neither in range nor a sentinel is refused with
/// `None`, which the caller turns into `EINVAL`.
fn resolve_time(ts: &Utimespec, keep: u64, now: u64) -> Option<u64> {
    match ts.nsec {
        UTIME_NOW => Some(now),
        UTIME_OMIT => Some(keep),
        n if (0..1_000_000_000).contains(&n) => Some(ts.sec as u64),
        _ => None,
    }
}

/// `utimensat(dirfd, pathname, times, flags)`.
///
/// The timestamps are now kept, on a filesystem that has somewhere to put them
/// (ext2 is; the default `set_times` refuses). `touch` is the everyday user. The
/// branch that matters is the one `futimens` speaks: `utimensat(fd, NULL, times,
/// 0)` names no path at all - the descriptor *is* the file - and busybox `touch`
/// opens its target and then futimens it, so a NULL path with a plain-file fd is
/// the everyday shape, not a corner. A null `times` sets both clocks to now; the
/// `UTIME_NOW` / `UTIME_OMIT` sentinels resolve per clock.
///
/// Linux names that same request in a *second* spelling, an empty name together
/// with `AT_EMPTY_PATH`, and this door serves both (measured on a current host,
/// `docs/notes/probes/probe_at_dirfd.c`: `utimensat(fd, "", NULL, AT_EMPTY_PATH)`
/// answers `0` for a descriptor the caller owns and `EBADF` for one nothing is
/// open on, exactly as the NULL form does). The flag beside a name that is
/// really there is inert - the name answers it - and an empty name *without* the
/// flag is the name's own refusal, which `base_for` gives.
///
/// Who may is *two* questions rather than one, and which applies is the shape
/// of the request rather than the values in it ([`TimesShape`]): write
/// permission buys the null-pointer form and not a pair of named times, and a
/// pair of `UTIME_OMIT`s asks nothing at all.
pub fn utimensat(args: [usize; ARG_COUNT], cwd: &Arc<dyn Inode>) -> isize {
    let (dirfd, path_ptr, times_ptr, flags) = (args[0] as i32, args[1], args[2], args[3]);
    if flags & !(AT_SYMLINK_NOFOLLOW | AT_EMPTY_PATH) != 0 {
        return err::EINVAL;
    }
    // Read the name once, and let its *absence* be a word about the route rather
    // than a second reading of the pointer: the descriptor is the target when
    // there is no name (`futimens`'s spelling) and when the caller gave an empty
    // one and said `AT_EMPTY_PATH`. Everything else resolves by name - the empty
    // name it did *not* mark included, whose answer is `base_for`'s.
    let path = if path_ptr == 0 {
        None
    } else {
        match cstr_arg(path_ptr, true) {
            Ok(path) => Some(path),
            Err(e) => return e,
        }
    };
    let inode: Arc<dyn Inode> = match path {
        Some(name) if !name.is_empty() || flags & AT_EMPTY_PATH == 0 => {
            let base = match base_for(dirfd, &name, cwd) {
                Ok(base) => base,
                Err(e) => return e,
            };
            let resolved = if flags & AT_SYMLINK_NOFOLLOW != 0 {
                crate::vfs::resolve_no_follow_at(&name, base)
            } else {
                crate::vfs::resolve_opt(&name, Some(base))
            };
            match resolved {
                Ok(inode) => inode,
                Err(e) => return err_of(e),
            }
        }
        _ => match crate::sched::current_fds().clone_at(dirfd) {
            Ok(file) => file.inode(),
            Err(e) => return err_of(e),
        },
    };

    // The two clocks. A null `times` means "now, both"; otherwise read the
    // pair, refusing an unreadable pointer and an out-of-range nanosecond. The
    // *shape* of the request is read off the same words, because the permission
    // question turns on it ([`TimesShape`]): the pointer is what separates
    // "now" from "this value", and a pair of `UTIME_OMIT`s is neither.
    let (atime, mtime, shape) = if times_ptr == 0 {
        let now = wall_now();
        (now, now, TimesShape::BothToNow)
    } else {
        if !buffer_ok(times_ptr, 32, false, true) {
            return err::EFAULT;
        }
        let pair = unsafe { &*(times_ptr as *const [Utimespec; 2]) };
        let nothing = pair[0].nsec == UTIME_OMIT && pair[1].nsec == UTIME_OMIT;
        let now = wall_now();
        match (
            resolve_time(&pair[0], inode.atime(), now),
            resolve_time(&pair[1], inode.mtime(), now),
        ) {
            (Some(a), Some(m)) => (
                a,
                m,
                if nothing {
                    TimesShape::Nothing
                } else {
                    TimesShape::Setting
                },
            ),
            _ => return err::EINVAL,
        }
    };

    store_times(&inode, atime, mtime, shape)
}

/// `chdir(path)`.
///
/// Relative components are normalized against the task's cwd *path* and then
/// resolved absolutely: `..` above the cwd needs the way the cwd was named,
/// which the inode walk alone cannot answer (it has no parent edges).
pub fn chdir(args: [usize; ARG_COUNT]) -> isize {
    let path = match cstr_arg(args[0], true) {
        Ok(path) => path,
        Err(e) => return e,
    };
    // An empty path names nothing. It has to be refused here, before the
    // normalization: joining `""` onto the cwd yields the cwd itself, so
    // `chdir("")` used to *succeed* on the directory it was already in. Linux
    // answers ENOENT for a path that names no file, and a tracer's startup
    // probe is written around that - it calls `chdir("")` and expects -ENOENT,
    // and the `0` this kernel handed back told it that syscall results could
    // not be trusted here at all.
    if path.is_empty() {
        return err::ENOENT;
    }
    let canonical = normalize_path(&path, &crate::sched::current_cwd_path());
    match crate::vfs::resolve(&canonical) {
        Ok(dir) if dir.metadata().kind == NodeKind::Dir => {
            // Entering a directory is the execute bit's job, the same as
            // walking through one: Linux refuses `chdir` without it, and a
            // kernel that allowed it would let a caller sit in a directory it
            // cannot then read a single name out of.
            if let Err(e) = crate::vfs::may_search(&dir) {
                return err_of(e);
            }
            adopt_cwd(dir, canonical);
            0
        }
        Ok(_) => err::ENOTDIR,
        Err(e) => err_of(e),
    }
}

/// `unlinkat(dirfd, path, flags)` - `AT_REMOVEDIR` picks which operation this
/// is: with the flag it is `rmdir`, without it `unlink`. The body below routes
/// the two separately; an earlier note here called the flag "accepted and
/// ignored", which was untrue the moment the rmdir/unlink split landed.
pub fn unlinkat(args: [usize; ARG_COUNT], cwd: &Arc<dyn Inode>) -> isize {
    // Linux rejects a flag bit that is not `AT_REMOVEDIR` with `EINVAL` before
    // it resolves anything (measured: `unlinkat(fd, path, 0x1000)` is `EINVAL`
    // and leaves the file in place). Routing only on the `AT_REMOVEDIR` bit
    // silently accepted every other flag and removed the name anyway - a
    // promise-shaped answer a caller could not detect, and the wrong *shape* of
    // one (it deletes where Linux declines). The check is first, the way Linux
    // words it.
    if args[2] & !AT_REMOVEDIR != 0 {
        return err::EINVAL;
    }
    // `AT_REMOVEDIR` is `unlinkat` spelling `rmdir`: the flag is not an
    // optimisation, it is how the caller says which of the two operations it
    // means, and getting it wrong either removes a directory that still holds
    // something or refuses a plain file.
    let path = match cstr_arg(args[1], true) {
        Ok(path) => path,
        Err(e) => return e,
    };
    let base = match base_for(args[0] as i32, &path, cwd) {
        Ok(base) => base,
        Err(e) => return e,
    };
    // The news wants the inode while it still has a name: resolve the
    // target and its parent before the removal (a failed lookup simply
    // means no news), remove, then tell the directory `IN_DELETE` and the
    // dying inode's watchers their loss.
    let news = match crate::vfs::split_parent(&path) {
        Ok((parent_path, name)) => {
            let child = crate::vfs::resolve_opt(&path, Some(base.clone())).ok();
            let parent = crate::vfs::resolve_opt(parent_path, Some(base.clone())).ok();
            child
                .zip(parent)
                .map(|(child, parent)| (parent, alloc::string::String::from(name), child))
        }
        Err(_) => None,
    };
    let outcome = if args[2] & AT_REMOVEDIR != 0 {
        crate::vfs::rmdir_opt(&path, Some(base))
    } else {
        crate::vfs::unlink_opt(&path, Some(base))
    };
    match outcome {
        Ok(()) => {
            if let Some((parent, name, child)) = news {
                // A socket's name going is also its binding's last day:
                // no connect may reach the listener by this path again
                // (the listener itself lives on by its descriptors, and a
                // still-open fd may even re-... - no: it cannot rebind;
                // only the *name* retires. `unix::unbind_node` is a
                // no-op for every other kind.
                //
                // Not machine-gated: this file is bare-metal only and `net` is
                // compiled wherever it is, so the question is whether the name's
                // kind is a socket, not which machine is running.
                if child.metadata().kind == crate::vfs::NodeKind::Socket {
                    crate::net::unix::unbind_node(&child);
                }
                // The victim's own kind decides `IN_ISDIR`, not the
                // directory's: the name that left is the event's subject.
                crate::vfs::inotify::emit_child(
                    &parent,
                    crate::vfs::inotify::IN_DELETE,
                    &name,
                    child.metadata().kind == crate::vfs::NodeKind::Dir,
                );
                crate::vfs::inotify::notify_deleted(&child);
            }
            0
        }
        Err(e) => err_of(e),
    }
}

/// `rmdir(path)` - remove an empty directory by name.
///
/// A separate call from `unlink` because a directory is a different thing to
/// take apart: it must be empty, and the kernel has to say so rather than
/// quietly taking what was underneath with it.
pub fn rmdir(args: [usize; ARG_COUNT], cwd: &Arc<dyn Inode>) -> isize {
    let path = match cstr_arg(args[0], true) {
        Ok(path) => path,
        Err(e) => return e,
    };
    // Same news shape as `unlinkat`: the dying directory and its parent
    // are looked up while the name still exists, and reported after the
    // removal succeeds.
    let news = match crate::vfs::split_parent(&path) {
        Ok((parent_path, name)) => {
            let child = crate::vfs::resolve_opt(&path, Some(cwd.clone())).ok();
            let parent = crate::vfs::resolve_opt(parent_path, Some(cwd.clone())).ok();
            child
                .zip(parent)
                .map(|(child, parent)| (parent, alloc::string::String::from(name), child))
        }
        Err(_) => None,
    };
    match crate::vfs::rmdir_opt(&path, Some(cwd.clone())) {
        Ok(()) => {
            if let Some((parent, name, child)) = news {
                // The removed directory is the subject, so `IN_ISDIR` comes
                // from it - which for `rmdir` is always set, but the question
                // is asked of the child rather than assumed.
                crate::vfs::inotify::emit_child(
                    &parent,
                    crate::vfs::inotify::IN_DELETE,
                    &name,
                    child.metadata().kind == crate::vfs::NodeKind::Dir,
                );
                crate::vfs::inotify::notify_deleted(&child);
            }
            0
        }
        Err(e) => err_of(e),
    }
}

/// `mkdirat(dirfd, path, mode)` - mode is ignored.
pub fn mkdirat(args: [usize; ARG_COUNT], cwd: &Arc<dyn Inode>) -> isize {
    let path = match cstr_arg(args[1], true) {
        Ok(path) => path,
        Err(e) => return e,
    };
    let base = match base_for(args[0] as i32, &path, cwd) {
        Ok(base) => base,
        Err(e) => return e,
    };
    // A name that is already taken is `EEXIST`, whatever kind of thing holds
    // it - and the names that are always taken are exactly the ones a
    // parent/name split cannot express: `/`, `.` and `..`. Checking here is
    // what makes `mkdir -p` work, and its absence was not a small thing:
    // `-p` creates a path by walking *up* it and stopping at the first
    // ancestor that is already there, so an `EINVAL` where an `EEXIST`
    // belonged sent it all the way to `mkdir("/")` and aborted the whole
    // command with "can't create directory '/'". The question is about the
    // *name*, so it is asked of the directory that holds it rather than by
    // walking it - a name a mount covers is still a taken name, and Linux
    // answers `EEXIST` for it just the same (measured,
    // `docs/notes/probes/probe_mountpoint_doors.c`); [`resolve_entry_at`] is that
    // question and [`resolve_no_follow_at`] is the other one.
    if crate::vfs::resolve_entry_at(&path, base.clone()).is_ok() {
        return err::EEXIST;
    }
    let (parent, name) = match crate::vfs::split_parent(&path) {
        Ok(p) => p,
        Err(e) => return err_of(e),
    };
    let parent = match crate::vfs::resolve_opt(parent, Some(base)) {
        Ok(d) => d,
        Err(e) => return err_of(e),
    };
    // A new name is a write to the directory and finding where it goes is a
    // search, so the parent's bits are asked before the directory exists.
    if let Err(e) = crate::vfs::may_create_in(&parent) {
        return err_of(e);
    }
    match parent.create_with_mode(name, NodeKind::Dir, None, masked_mode(args[2] as u32)) {
        Ok(created) => {
            let is_dir = created.metadata().kind == crate::vfs::NodeKind::Dir;
            crate::vfs::inotify::emit_child(&parent, crate::vfs::inotify::IN_CREATE, name, is_dir);
            let _ = created;
            0
        }
        Err(e) => err_of(e),
    }
}

/// `renameat2(olddirfd, oldpath, newdirfd, newpath, flags)`.
///
/// `RENAME_NOREPLACE` refuses a name that is already taken; `RENAME_EXCHANGE`
/// swaps the two names in place, and `RENAME_WHITEOUT` moves one and leaves the
/// overlayfs node behind it. Both filesystems here serve the whiteout where
/// they can store the node's number, and a type that cannot answers
/// `EOPNOTSUPP` - what "requires support from the underlying filesystem"
/// means.
pub fn renameat2(args: [usize; ARG_COUNT], cwd: &Arc<dyn Inode>) -> isize {
    const RENAME_NOREPLACE: usize = 0x1;
    const RENAME_EXCHANGE: usize = 0x2;
    const RENAME_WHITEOUT: usize = 0x4;

    let flags = args[4];
    // The pair rules, measured on Linux 7.3.4 (the rex.c/rex2.c/wout.c/wflags.c probes): `EXCHANGE` may not be combined with **either**
    // of the others (`EXCHANGE|NOREPLACE` and `EXCHANGE|WHITEOUT` are `EINVAL`,
    // and so is all three), but **`WHITEOUT|NOREPLACE` is legal** and answers
    // `EEXIST` when the target is taken - it is one operation with two rules
    // rather than two operations. A first draft refused that pair too, on the
    // assumption that the flags partition; the probe that settled it had to
    // clear its fixtures between cases, because a leftover target made the
    // first reading look like `EINVAL`.
    if flags & !(RENAME_NOREPLACE | RENAME_EXCHANGE | RENAME_WHITEOUT) != 0
        || (flags & RENAME_EXCHANGE != 0 && flags & (RENAME_NOREPLACE | RENAME_WHITEOUT) != 0)
    {
        return err::EINVAL;
    }
    // Both names are read before either *descriptor* is looked at, which is this
    // call's shape rather than `linkat`'s: measured on a current host, a missing
    // old name beside a bad new dirfd is that descriptor's EBADF. The two
    // *pointers* come first of all, and that is the half that makes a name the
    // kernel cannot read EFAULT even with a bad dirfd on either side.
    let old_path = match cstr_arg(args[1], true) {
        Ok(path) => path,
        Err(e) => return e,
    };
    let new_path = match cstr_arg(args[3], true) {
        Ok(path) => path,
        Err(e) => return e,
    };
    let old_base = match base_for(args[0] as i32, &old_path, cwd) {
        Ok(base) => base,
        Err(e) => return e,
    };
    let new_base = match base_for(args[2] as i32, &new_path, cwd) {
        Ok(base) => base,
        Err(e) => return e,
    };
    // Renaming a name onto itself is a no-op - and it has to be said so
    // *before* the copy path runs, because that path unlinks the taken name
    // on the way to recreating it, and with one shared dentry that unlink
    // takes the file's only name with it.
    if alloc::sync::Arc::ptr_eq(&old_base, &new_base) && old_path == new_path {
        return 0;
    }
    // No atomic rename primitive underneath: the old name's body is copied
    // to the new one and the old name dropped. A crash in between leaves
    // both names, never none.
    //
    // The old name is looked up *without following it*. A rename moves the
    // name, whatever kind of node holds - and apk's commits rename symlinks
    // wholesale: a package's `.so` link is laid down under a temp name and
    // renamed to its real one, with the link's target typically still under
    // its own temp name at that moment. Resolving the old path would follow
    // the link and go looking for the target by its real name - ENOENT for
    // every `apk add` that ships a symlink - and where the target did exist,
    // the copy would drag its whole body over what should have stayed a
    // link, which is how the tree got corrupted the first time this was
    // driven by apk.
    let (old_dir, old_name) = match old_path.rsplit_once('/') {
        Some((parent, name)) => {
            let parent = if parent.is_empty() { "/" } else { parent };
            match crate::vfs::resolve_opt(parent, Some(old_base.clone())) {
                Ok(d) => (d, alloc::string::String::from(name)),
                Err(e) => return err_of(e),
            }
        }
        None => (old_base.clone(), old_path.clone()),
    };
    let old_inode = match old_dir.lookup(&old_name) {
        Ok(ino) => ino,
        Err(e) => return err_of(e),
    };

    // Where the new name goes. A path with a slash names its own parent; a
    // bare name has none, and the directory it is created in is the one the
    // caller pointed at - `newdirfd`, or the cwd when that is `AT_FDCWD`.
    // Treating a bare name as rooted at `/` is what put apk's fetched index in
    // the root directory: `renameat(dfd, "INDEX.part", dfd, "INDEX")` created
    // `/INDEX` instead of `/var/cache/apk/INDEX`, and the next `apk update`
    // could not find the index it had already downloaded.
    let (dir, name) = match new_path.rsplit_once('/') {
        Some((parent, name)) => {
            let parent = if parent.is_empty() { "/" } else { parent };
            match crate::vfs::resolve_opt(parent, Some(new_base.clone())) {
                Ok(d) => (d, alloc::string::String::from(name)),
                Err(e) => return err_of(e),
            }
        }
        None => (new_base.clone(), new_path.clone()),
    };
    // What already holds the new name, if anything - the entry this rename
    // would replace. Asked of the directory that holds the name rather than by
    // walking it, which is the same question every make-or-remove asks.
    let existing = dir.lookup(&name).ok();

    // **`RENAME_WHITEOUT`** moves the name and leaves a whiteout behind it - a
    // character device with device number `0`, which is how overlayfs records
    // "this name was deleted from the lower layer". Measured on Linux 7.3.4
    // (the wout2.c probe): the node reads `mode 0000`,
    // `S_ISCHR`, `rdev 0`; the move is an ordinary rename otherwise (a taken
    // target is replaced, a missing one created); a **directory** may be
    // whited out and its tree travels.
    //
    // It is the one arm whose *filesystem* question is load-bearing: the man
    // page says the flag "requires support from the underlying filesystem",
    // and here that split is real - ramfs keeps `i_rdev` and can make the node,
    // ext4 has nowhere to put one (`Inode::create` refuses a device node there
    // for exactly that reason). So the refusal a filesystem without the support
    // gives is `EOPNOTSUPP`, which is the honest errno for "this filesystem
    // cannot" rather than `EINVAL`'s "you asked wrongly".
    if flags & RENAME_WHITEOUT != 0 {
        // A whiteout is a node this directory must be able to create, so the
        // create rule governs the name it lands in, and the old name is leaving
        // so the remove rule governs that - the same two questions every other
        // shape asks.
        if let Err(e) = crate::vfs::may_remove(&old_dir, &old_inode) {
            return err_of(e);
        }
        if let Err(e) = crate::vfs::may_create_in(&dir) {
            return err_of(e);
        }
        // Both names must be in one directory: measured, a cross-directory
        // whiteout is `EXDEV` - the whiteout lands where the old name was, so
        // the two ends are one directory's business.
        if !Arc::ptr_eq(&old_dir, &dir) {
            return err::EXDEV;
        }
        // `WHITEOUT|NOREPLACE` is one operation under two rules: measured, a
        // taken target answers `EEXIST` and nothing moves, exactly as the
        // plain rename beside it does with that flag.
        if existing.is_some() && flags & RENAME_NOREPLACE != 0 {
            return err::EEXIST;
        }
        // A taken target is replaced, as a plain rename replaces it.
        if existing.is_some()
            && let Err(e) = dir.rmdir(&name)
        {
            // A **file** target is not `rmdir`'s to take; unlink it.
            if e != crate::vfs::VfsError::NotDir {
                return err_of(e);
            }
            if let Err(e) = dir.unlink(&name) {
                return err_of(e);
            }
        }
        if let Err(e) = old_dir.whiteout_rename(&old_name, &name) {
            return err_of(e);
        }
        // The name moved and a new node appeared where it was, so a watcher
        // hears the move and then the create - which is what the two records
        // are, together.
        crate::vfs::inotify::emit_move(&old_dir, &old_name, &dir, &name, &old_inode);
        return 0;
    }

    // **`RENAME_EXCHANGE` swaps the two names**, and its rules are its own.
    // Measured on Linux 7.3.4 (the rex.c probe, `rex2.c`):
    //
    //   * **both names must exist** - `EXCHANGE` onto a missing one is
    //     `ENOENT` where a plain rename would create it;
    //   * the two may be **different kinds** - a file and a directory swap
    //     happily, and each subtree follows its new parent;
    //   * `EXCHANGE|NOREPLACE` and `EXCHANGE|WHITEOUT` are `EINVAL`;
    //   * exchanging a name with itself is 0 (the no-op above already
    //     answered it for one directory, and this catches the same inode
    //     reached by two names).
    //
    // It is handled *here*, before the type rules, because those rules exist to
    // answer "may this kind replace that kind" - and an exchange replaces
    // neither, it swaps. Asking `EISDIR` for a file-onto-directory exchange
    // would be the plain rename's answer to a different question.
    if flags & RENAME_EXCHANGE != 0 {
        let Some(second) = existing else {
            return err::ENOENT;
        };
        // Nothing moves when both names reach one node, and the answer is 0.
        if Arc::ptr_eq(&old_inode, &second) {
            return 0;
        }
        // **The two names may be in two directories**, and that is measured
        // rather than assumed: Linux 7.3.4 (the rex3.c probe,
        // `rex5.c`) serves `renameat2(p/f, q/g, EXCHANGE)` across two
        // directories, both files and whole directory subtrees - and each
        // exchanged directory keeps the `..` it already had, because **both
        // names stay where they were** and only the inode each points at
        // changes. So there is no parent to move and no subtree to follow,
        // which is exactly why a plain cross-directory *rename* is one
        // question (a name travels) and this is another (no name travels).
        //
        // A first draft answered `EXDEV` here on the reasoning that the two
        // parents would each have to learn what the other lost. They do not
        // have to learn anything: nothing left either directory.
        //
        // Both ends' names are being given up and given, so both ask the remove
        // rule and each destination directory asks the create rule.
        for (dir_holding, subject) in [(&old_dir, &old_inode), (&dir, &second)] {
            if let Err(e) = crate::vfs::may_remove(dir_holding, subject) {
                return err_of(e);
            }
        }
        for dir_holding in [&old_dir, &dir] {
            if let Err(e) = crate::vfs::may_create_in(dir_holding) {
                return err_of(e);
            }
        }
        // An exchange cannot put a directory inside itself either - a
        // directory and one of its own ancestors swapping names would leave
        // the ancestor's subtree hanging off its own descendant. The reach is
        // the same question a rename's `EINVAL` asks.
        for (subject, other_name_dir) in [(&old_inode, &dir), (&second, &old_dir)] {
            if subject.metadata().kind == NodeKind::Dir
                && crate::vfs::subtree_contains(subject, other_name_dir)
            {
                return err::EINVAL;
            }
        }
        // Two directories, so the swap is two `exchange_children` calls when the
        // names are apart - each directory trades its own name for a foreign
        // inode, and there is no single method that spans two.
        if Arc::ptr_eq(&old_dir, &dir) {
            if let Err(e) = old_dir.exchange_children(&old_name, &name) {
                return err_of(e);
            }
        } else {
            if let Err(e) = old_dir.exchange_with(&old_name, &dir, &name) {
                return err_of(e);
            }
        }
        // Two names changed owners, so two `IN_MOVED_*` pairs are owed - each
        // with its own cookie, because a reader joins a from/to pair by it and
        // one cookie for both would tell it the wrong thing.
        crate::vfs::inotify::emit_move(&old_dir, &old_name, &dir, &name, &second);
        crate::vfs::inotify::emit_move(&dir, &name, &old_dir, &old_name, &old_inode);
        return 0;
    }

    // Both names are resolved before either rule is asked, because the *shapes*
    // come first and they need both of them: renaming a file onto a directory
    // is `EISDIR` and a directory onto a file is `ENOTDIR`, and each of those
    // beats the mount refusal and the permission check. Measured on a current
    // host (`docs/notes/probes/probe_mountpoint_doors.c` §5): `rename(file, mounted
    // dir)` answers `EISDIR` where `rename(dir, mounted dir)` answers `EBUSY`,
    // and `rename(mounted dir, file)` answers `ENOTDIR` where
    // `rename(mounted dir, dir)` answers `EBUSY` - so the type is asked first
    // and the mount point second.
    if let Some(target) = &existing {
        let old_is_dir = old_inode.metadata().kind == NodeKind::Dir;
        let new_is_dir = target.metadata().kind == NodeKind::Dir;
        if !old_is_dir && new_is_dir {
            return err::EISDIR;
        }
        if old_is_dir && !new_is_dir {
            return err::ENOTDIR;
        }
    }

    // Two names for one node: Linux returns 0 and moves nothing (its own
    // `vfs_rename` compares the inodes), and a copy path would unlink the
    // target name and leave the other hard link pointing at a body no name
    // reaches. `NOREPLACE` still refuses, because the name is taken.
    if let Some(target) = &existing
        && Arc::ptr_eq(&old_inode, target)
    {
        if flags & RENAME_NOREPLACE != 0 {
            return err::EEXIST;
        }
        return 0;
    }

    // Renaming takes the old name out of its directory, so the rule that
    // governs `unlink` governs this too: without it, a rename is a way around
    // the permission check - and a rename is what `mv` is. It is also where the
    // old end's mount point is refused (`may_remove` asks the same question an
    // `unlink` does, for the same reason).
    if let Err(e) = crate::vfs::may_remove(&old_dir, &old_inode) {
        return err_of(e);
    }

    // The new name is an entry being made in `dir`, so the directory's bits
    // decide - the same rule a create follows. Without it a rename is a way to
    // put a name somewhere the caller could not have created one.
    if let Err(e) = crate::vfs::may_create_in(&dir) {
        return err_of(e);
    }
    // And the new end's mount point, refused for the reason Linux refuses it:
    // the filesystem mounted on that name is not this call's to lift. It is
    // asked *after* the two rules above, which is Linux's order and the one an
    // unprivileged caller can see - `rename(mounted, x)` in a directory it may
    // not write is `EACCES` and not `EBUSY` (measured, same probe §9). Without
    // this the name went, the mounted filesystem was orphaned, and the table
    // kept an entry whose mount point no longer had a name.
    if let Some(target) = &existing
        && crate::vfs::is_mount_point(target)
    {
        return err::EBUSY;
    }

    // What `create` owes the caller when the name is taken: the name is
    // replaced, whatever kind of node holds - unless NOREPLACE protected it.
    // Replacing by unlink-and-create is what keeps a link from being written
    // in place of the link it points at.
    macro_rules! claim_name {
        ($make:expr) => {{
            match $make {
                Ok(inode) => inode,
                Err(crate::vfs::VfsError::Exists) => {
                    if flags & RENAME_NOREPLACE != 0 {
                        return err::EEXIST;
                    }
                    match dir.unlink(&name) {
                        Ok(()) => {}
                        Err(e) => return err_of(e),
                    }
                    match $make {
                        Ok(inode) => inode,
                        Err(e) => return err_of(e),
                    }
                }
                Err(e) => return err_of(e),
            }
        }};
    }

    // Two names on different filesystem instances: Linux answers `EXDEV`,
    // measured 7.3.4 - a regular file the copy *could* carry is still refused,
    // because the refusal is about the pair of names, not about what a copy
    // would lose. Only a pair whose identity both sides can name is refused;
    // an unknown filesystem keeps the copy path (`different_filesystem`
    // returns `None`), which is the same safe split as the entry door's.
    if old_dir
        .different_filesystem(&dir)
        .or_else(|| dir.different_filesystem(&old_dir))
        == Some(true)
    {
        return err::EXDEV;
    }

    match old_inode.metadata().kind {
        // The old name is a link: the new name becomes the same link. Its
        // target text travels verbatim, relative targets and all.
        NodeKind::Symlink => {
            // A same-filesystem rename moves the name, not the node (§3.97).
            if old_dir.same_filesystem(&dir) {
                if existing.is_some() && flags & RENAME_NOREPLACE != 0 {
                    return err::EEXIST;
                }
                return match old_dir.rename_child(&old_name, &dir, &name, existing.as_ref()) {
                    Ok(()) => {
                        crate::vfs::inotify::emit_move(
                            &old_dir, &old_name, &dir, &name, &old_inode,
                        );
                        if let Some(victim) = &existing {
                            crate::vfs::inotify::notify_deleted(victim);
                        }
                        0
                    }
                    Err(e) => err_of(e),
                };
            }
            let target = match old_inode.readlink() {
                Ok(t) => t,
                Err(e) => return err_of(e),
            };
            let link = claim_name!(dir.symlink(&name, &target));
            // The same rule a file's copy follows: the name moves and the node
            // keeps its owner. A link's mode is consulted by nothing, so only
            // the owner has to be carried across.
            let (uid, gid) = old_inode.owner();
            link.set_owner(uid, gid);
        }
        // A regular file: copy the bytes, then drop the old name.
        NodeKind::File => {
            // A same-filesystem rename moves the name, not the body (§3.97):
            // the inode, its hard links, its extended attributes and its mode
            // all survive, where the copy below gives the name a new inode.
            if old_dir.same_filesystem(&dir) {
                if existing.is_some() && flags & RENAME_NOREPLACE != 0 {
                    return err::EEXIST;
                }
                return match old_dir.rename_child(&old_name, &dir, &name, existing.as_ref()) {
                    Ok(()) => {
                        crate::vfs::inotify::emit_move(
                            &old_dir, &old_name, &dir, &name, &old_inode,
                        );
                        if let Some(victim) = &existing {
                            crate::vfs::inotify::notify_deleted(victim);
                        }
                        0
                    }
                    Err(e) => err_of(e),
                };
            }
            let inode = claim_name!(dir.create(&name, NodeKind::File, None));
            // The copy is the kernel moving bytes between two names of the
            // same file, not a write anyone made: `write_at` stands outside
            // the `File::write` IN_MODIFY chokepoint on purpose. Copy in
            // bounded chunks - there is no atomic rename under this
            // filesystem, so a rename is a copy, but buffering the whole body
            // would OOM the kernel on a large file, and `apk` renames every
            // package member into place (a 128 MiB `Vec` from a big one is
            // what took the machine down).
            let mut chunk = alloc::vec![0u8; 65536];
            let mut off: u64 = 0;
            loop {
                let n = match old_inode.read_at(off, &mut chunk) {
                    Ok(n) => n,
                    Err(e) => return err_of(e),
                };
                if n == 0 {
                    break;
                }
                if inode.write_at(off, &chunk[..n]).is_err() {
                    return err::ENOSPC;
                }
                off += n as u64;
            }
            // A rename moves the *name*; the node keeps everything that was its
            // own. There is no atomic rename underneath this filesystem, so the
            // body lands in a freshly created inode, and that inode has to be
            // handed back the mode and the owner the old one carried. Without
            // this, every rename of a regular file resets it to the
            // filesystem's default - 0644, and owned by whoever did the
            // renaming - which is exactly how a package install turns every
            // extracted binary into a plain readable file: `apk` writes each
            // member through `O_TMPFILE`, gives it a temporary name, and
            // renames it into place, so surviving the rename is the whole of
            // how a mode, a setuid bit or an owner reaches its final name.
            if old_inode.keeps_modes() {
                inode.set_mode(old_inode.mode());
            }
            let (uid, gid) = old_inode.owner();
            inode.set_owner(uid, gid);
        }
        // A directory moves by a filesystem operation of its own, because its
        // *contents* record where it lives: every child holds a `..` that must
        // follow, and moving the name alone leaves a tree that does not close
        // (`docs/notes/` §6.186). The rules that do not need the nodes were
        // asked above - both name edges, both directories' permissions, the
        // mount refusal - and the ones that do are here: the destination must be
        // empty of contents, and the destination must not be inside the subtree
        // being moved.
        NodeKind::Dir => {
            // Measured on Linux 7.3.4 (the rename_dir2.c probe):
            // a directory onto a **non-empty** directory is `ENOTEMPTY` and
            // nothing moves; onto an empty one it is served and the source's
            // inode takes the name.
            if let Some(target) = &existing {
                // `existing` is a directory here - the kind rules above refused
                // every other combination - so the only question is whether it
                // has contents.
                match target.dir_is_empty() {
                    Ok(true) => {}
                    Ok(false) => return err::ENOTEMPTY,
                    Err(e) => return err_of(e),
                }
            }
            // Renaming a directory into its own subtree would detach the
            // subtree from the tree it hangs from: measured, `rename(a, a/b/x)`
            // is `EINVAL` however deep the target, and `rename(a, a)` - the
            // no-op the equality check above already answered - is 0.
            if crate::vfs::subtree_contains(&old_inode, &dir) {
                return err::EINVAL;
            }
            // An **empty directory already holding the new name is replaced**,
            // not refused: measured on Linux 7.3.4
            // (the rename_dir2.c probe), `rename(src, dst)` over
            // an empty `dst` is served, `dst`'s old inode goes, and the name now
            // reaches `src`'s inode. The emptiness was checked above, so taking
            // that name away here is `rmdir`'s job and the `ENOTEMPTY` case
            // cannot reach this line.
            //
            // This has to happen *here* rather than inside the filesystem
            // method: on ramfs the destination's name is one `BTreeMap` key
            // (`Exists` if it is there), and on ext4 a dirent (`Exists` too), so
            // the replace is the caller's decision in both.
            if existing.is_some()
                && let Err(e) = dir.rmdir(&name)
            {
                return err_of(e);
            }
            if let Err(e) = old_dir.rename_dir_into(&old_name, &dir, &name) {
                return err_of(e);
            }
            // A handled directory keeps its identity across the move, so the
            // one name it lost and the one it gained are one inode's news: the
            // reports below are the move's, and nothing watches a "new inode"
            // that was never made.
            crate::vfs::inotify::emit_move(&old_dir, &old_name, &dir, &name, &old_inode);
            // The source directory lost a name, so its own count falls; the
            // destination gained one. Both are the filesystem's accounting, and
            // `rename_dir_into` did it - nothing here writes the counts a
            // second time.
            return 0;
        }
        _ => return err::EISDIR,
    }

    let _ = old_dir.unlink(&old_name);
    // The move's news: `IN_MOVED_FROM` on the old directory and
    // `IN_MOVED_TO` on the new share one cookie so a reader joins the
    // pair, and the inode that travelled says `IN_MOVE_SELF` to its own
    // watchers. The old name is gone and the new one stands for a fresh
    // inode (this kernel's rename copies), so the moved report names both
    // sides as it should - and for a regular file the inode that
    // "travelled" is that fresh one, which is why the old name's watchers
    // hear `IN_DELETE_SELF` below rather than a `IN_MOVE_SELF` they could
    // follow.
    crate::vfs::inotify::emit_move(
        &old_dir,
        &old_name,
        &dir,
        &name,
        &inode_for_news(&old_inode, &dir, &name),
    );
    crate::vfs::inotify::notify_deleted(&old_inode);
    // The name this rename replaced is gone. `claim_name!` unlinked it on the
    // way to creating the new one - replacing by unlink-and-create is what
    // keeps a link from being written in place of the link it points at - and
    // that unlink is not the one above: the victim is a *different* inode,
    // nothing was told its watchers, and their registrations stayed in the
    // table for ever keyed on an inode no name reached. Measured on a current
    // host (`docs/notes/probes/probe_inotify_rename.c`, Linux 7.2.14): the watch on the
    // replaced file hears `IN_DELETE_SELF` then retires with `IN_IGNORED`,
    // and a later `inotify_rm_watch` of it is `EINVAL`; the watched directory
    // hears only the moved pair - never an `IN_DELETE` for the victim.
    if let Some(victim) = &existing {
        crate::vfs::inotify::notify_deleted(victim);
    }
    0
}

/// The inode a finished rename stands for: the body copy's fresh node for
/// a regular file (looked up again under the new name), the old node's
/// own identity for the kinds renamed in place. The identity is what the
/// `IN_MOVE_SELF` watcher compares, and reporting the old number keeps
/// that event tied to the watch that asked.
fn inode_for_news(old_inode: &Arc<dyn Inode>, dir: &Arc<dyn Inode>, name: &str) -> Arc<dyn Inode> {
    if old_inode.metadata().kind == crate::vfs::NodeKind::File {
        dir.lookup(name).unwrap_or_else(|_| old_inode.clone())
    } else {
        old_inode.clone()
    }
}

/// `readlink(path, buf, size)` - what a symlink points at, and on mpos that
/// is exactly one name: `/proc/self/exe`, the image the process came from.
pub fn readlink(args: [usize; ARG_COUNT], cwd: &Arc<dyn Inode>) -> isize {
    let (buf, size) = (args[1], args[2]);
    if size == 0 {
        return err::EINVAL;
    }
    let path = match cstr_arg(args[0], true) {
        Ok(path) => path,
        Err(e) => return e,
    };
    readlink_named(&path, buf, size, cwd)
}

/// The tail both `readlink` and `readlinkat` end at: the name is already read,
/// and `readlinkat` has already answered the two questions its descriptor and
/// its name can be asked on their own.
///
/// The buffer is checked here rather than in either door, which is also where
/// Linux checks it: `do_readlinkat` refuses a non-positive `bufsiz` (the
/// `EINVAL` above) before it looks at anything else, and the buffer itself is
/// only touched once a link has been found. Both spellings answer `EFAULT` for
/// an unreadable buffer, so the move is invisible to a caller - but the name's
/// and the descriptor's answers come first, which is the order `base_for`'s
/// comment is about.
fn readlink_named(path: &str, buf: usize, size: usize, base: &Arc<dyn Inode>) -> isize {
    if !buffer_ok(buf, size, true, true) {
        return err::EFAULT;
    }
    let target: String = if path == "/proc/self/exe" {
        crate::sched::current_exe()
    } else if let Some(rest) = path.strip_prefix("/proc/self/fd/") {
        // The descriptor's own path: what libc's `ttyname` reads to name the
        // tty a login session is on. The fd must be one of the caller's, and
        // the answer is the name it was opened by - or the anonymous spelling
        // (`pipe:[ino]`) for a descriptor that has no path anywhere.
        let fd: i32 = match rest.parse() {
            Ok(n) => n,
            Err(_) => return err::ENOENT,
        };
        match crate::sched::current_fds().clone_at(fd) {
            Ok(file) => file.display_name(),
            Err(e) => return err_of(e),
        }
    } else {
        // The link, not what it points at: a resolver that followed it would
        // answer EINVAL for every link and the target for nothing.
        match crate::vfs::resolve_no_follow_at(path, base.clone()) {
            Ok(node) => {
                // A link that describes a process is answered only to a caller
                // that may inspect it: Linux runs `ptrace_may_access` here, so
                // a dropped process's `fd/<N>` or `ns/<kind>` is `EACCES` to
                // another user even though the link's own word is `0777`
                // (the p.c probe, `docs/notes/` §3.24).
                if let Some(pid) = node.describes_task()
                    && crate::sched::may_inspect(crate::sched::TaskId(pid)) == Some(false)
                {
                    return err::EACCES;
                }
                match node.readlink() {
                    Ok(target) => target,
                    Err(e) => return err_of(e),
                }
            }
            Err(e) => return err_of(e),
        }
    };
    let n = target.len().min(size);
    unsafe {
        core::ptr::copy_nonoverlapping(target.as_ptr(), buf as *mut u8, n);
    }
    n as isize
}

/// `readlinkat(dirfd, path, buf, bufsiz)` - the dirfd form of `readlink`.
///
/// The arguments shift by one: the dirfd sits in `args[0]` and the path in
/// `args[1]`, so the plain `readlink` layout would read the dirfd number as
/// the path and answer ENOENT for every caller.
///
/// `bufsiz` and the name are read here rather than in `readlink_named` so that
/// the descriptor is the *third* question asked, which is where Linux asks it:
/// an empty name with a dirfd nothing is open on is this call's one member whose
/// answer is `EBADF` rather than `ENOENT`, because `do_readlinkat` has no
/// empty-name check to place before the walk.
///
/// That is also why the empty name is answered here instead of in `base_for`,
/// which refuses it for every other door: Linux consults *this* door's
/// descriptor first (`EBADF` when it is not open) and then refuses the name, so
/// the answer is `ENOENT` once the descriptor is open *whatever* it is - a
/// regular file included, where `base_for`'s kind check would answer `ENOTDIR`
/// and Linux does not (measured; `docs/notes/probes/probe_at_dirfd.c`). Each of the
/// three shapes is pinned in `t-at-empty-name`.
pub fn readlinkat(args: [usize; ARG_COUNT], cwd: &Arc<dyn Inode>) -> isize {
    let (buf, size) = (args[2], args[3]);
    if size == 0 {
        return err::EINVAL;
    }
    let path = match cstr_arg(args[1], true) {
        Ok(path) => path,
        Err(e) => return e,
    };
    // The name first, then this door's descriptor - only *whether* it is open,
    // not what it names - and then the empty name's own answer.
    if path.is_empty() {
        if args[0] as i32 != abi::AT_FDCWD
            && let Err(e) = crate::sched::current_fds().clone_at(args[0] as i32)
        {
            return err_of(e);
        }
        return err::ENOENT;
    }
    let base = match base_for(args[0] as i32, &path, cwd) {
        Ok(base) => base,
        Err(e) => return e,
    };
    readlink_named(&path, buf, size, &base)
}

/// `symlink(target, linkpath)` — name a link that stands for `target`.
///
/// The target is stored, not checked: a link may point at a path that does not
/// exist yet, and POSIX says making one is still allowed. What is an error is
/// the name already being taken, or the filesystem refusing to hold a link.
pub fn symlink(args: [usize; ARG_COUNT], cwd: &Arc<dyn Inode>) -> isize {
    // The target is a whole path, not one component: Linux's limit is
    // `PATH_MAX - 1` = 4095, measured (the t.c probe: 4095
    // succeeds, 4096 is `ENAMETOOLONG`). `cstr_arg`'s 255 is the *name* cap and
    // belongs to `args[1]` below.
    let target = match crate::syscall::cstr_limit(args[0], true, crate::syscall::MAX_SYMLINK_TARGET)
    {
        Ok(target) => target,
        Err(e) => return e,
    };
    let path = match cstr_arg(args[1], true) {
        Ok(path) => path,
        Err(e) => return e,
    };
    symlink_named(&target, &path, cwd)
}

/// The tail `symlink` and `symlinkat` share: the target and the link's name are
/// both already read, and the caller has already asked which directory the name
/// lands in. Nothing below depends on which door it came through.
fn symlink_named(target: &str, path: &str, base: &Arc<dyn Inode>) -> isize {
    // The parent, not the name: the name is what this call is about to make,
    // so it must *not* be there, and asking the tree for it would only
    // discover that. Splitting it off is also what keeps a link from being
    // written in place of the link it points at.
    let (parent_path, name) = match crate::vfs::split_parent(path) {
        Ok(p) => p,
        Err(e) => return err_of(e),
    };
    let parent = match crate::vfs::resolve_opt(parent_path, Some(base.clone())) {
        Ok(parent) => parent,
        Err(e) => return err_of(e),
    };
    // A link is a new name in this directory, so the directory's bits decide
    // whether it may be made - the same rule a create follows.
    if let Err(e) = crate::vfs::may_create_in(&parent) {
        return err_of(e);
    }
    match parent.symlink(name, target) {
        Ok(_) => {
            // The new name is a symlink, so its create event is never an
            // `IN_ISDIR` one.
            crate::vfs::inotify::emit_child(&parent, crate::vfs::inotify::IN_CREATE, name, false);
            0
        }
        Err(e) => err_of(e),
    }
}

/// `symlinkat(target, newdirfd, linkpath)` - the dirfd form of `symlink`.
///
/// The dirfd names where the link lands: `AT_FDCWD` means the caller's
/// directory, anything else is a directory descriptor apk keeps open across
/// the whole extraction of a package.
///
/// Both strings are read before the descriptor is looked at - the *target*
/// first, which is Linux's order for this call (`getname(oldname)` before
/// `getname(newname)`) and the reason an unreadable target pointer is `EFAULT`
/// rather than a bad dirfd's `EBADF`.
pub fn symlinkat(args: [usize; ARG_COUNT], cwd: &Arc<dyn Inode>) -> isize {
    // The same bound as `symlink`, and for the same reason: the target is a
    // whole path (`PATH_MAX - 1`), not one 255-byte component.
    //
    // That the two doors each needed it is what the gate found and a hand probe
    // could not: which door a libc *calls* is the libc's business, so a fix to
    // one of a pair is a fix to whichever half that libc happens to use -
    // glibc's `symlink` goes through `symlinkat`, musl's issues `symlink`
    // directly, and the x86_64 arm was the one that looked green.
    let target = match crate::syscall::cstr_limit(args[0], true, crate::syscall::MAX_SYMLINK_TARGET)
    {
        Ok(target) => target,
        Err(e) => return e,
    };
    let path = match cstr_arg(args[2], true) {
        Ok(path) => path,
        Err(e) => return e,
    };
    let base = match base_for(args[1] as i32, &path, cwd) {
        Ok(base) => base,
        Err(e) => return e,
    };
    symlink_named(&target, &path, &base)
}

/// `mount(source, target, fstype, flags, data)`.
///
/// The filesystem types are the ones this kernel has. A block-backed type
/// resolves its source through the tree - `/dev/vda3` is a node, and the node
/// knows which storage it is - which is the mechanism that lets userland
/// decide what gets mounted where, instead of the kernel's boot code deciding
/// for it.
///
/// Not implemented, and said so rather than silently accepted: read-only
/// mounts. `MS_RDONLY` names a property of the filesystem underneath, and
/// this kernel's writers have no read-only mode to consult; a caller asking
/// for one gets `EOPNOTSUPP` rather than a writable mount that claims to be
/// read-only.
pub fn handle_mount(args: [usize; ARG_COUNT], cwd: &Arc<dyn Inode>) -> isize {
    const MS_RDONLY: usize = 0x1;

    let source = match cstr_arg(args[0], true) {
        Ok(s) => s,
        Err(e) => return e,
    };
    let target = match cstr_arg(args[1], true) {
        Ok(t) => t,
        Err(e) => return e,
    };
    let fstype = cstr_arg(args[2], true).unwrap_or_default();
    // `mount(2)`'s fifth word is the option string, and each filesystem type
    // decides what it means. A NULL pointer is Linux's "no options", not the
    // `EFAULT` every other string argument answers, so it is tested before the
    // bounded read rather than through it.
    let data = if args[4] == 0 {
        alloc::string::String::new()
    } else {
        match cstr_arg(args[4], true) {
            Ok(data) => data,
            Err(e) => return e,
        }
    };

    // Read-only is honoured, not recorded and ignored: the filesystem is told,
    // and refuses writes from then on. This is what an initramfs relies on
    // while it checks a root it has not mounted writable yet.
    let read_only = args[3] & MS_RDONLY != 0;

    // `mount -o remount,...`: no new filesystem, just new flags on one that is
    // already mounted. `rw` is spelled by the *absence* of MS_RDONLY, which is
    // why this is a replacement rather than a change.
    const MS_REMOUNT: usize = 0x20;
    if args[3] & MS_REMOUNT != 0 {
        return match crate::vfs::mount::remount(&target, Some(cwd.clone()), read_only) {
            Ok(()) => 0,
            Err(e) => err_of(e),
        };
    }

    // `mount --bind`: the source is a tree already mounted somewhere, and the
    // target gets it as a second name. Checked before the type dispatch, as
    // Linux checks it: busybox spells the fstype `none` for a bind, and a
    // bind never builds a filesystem - the type word is not consulted at all.
    const MS_BIND: usize = 0x1000;
    const MS_REC: usize = 0x4000;
    if args[3] & MS_BIND != 0 {
        // MS_REC promises the subtree's *other* mounts come along too; this
        // kernel's bind aliases one directory tree, so answering success to a
        // recursive bind would silently mount less than was asked. Refused
        // rather than pretended - nothing in this image's boot uses it.
        if args[3] & MS_REC != 0 {
            return err::EOPNOTSUPP;
        }
        return match crate::vfs::mount::bind_mount(&source, &target, Some(cwd.clone()), read_only) {
            Ok(()) => 0,
            Err(e) => err_of(e),
        };
    }

    // `mount(2)`'s MS_MOVE: the filesystem mounted at the source moves to the
    // target, and a target of `/` is what `switch_root` asks for - the new
    // root becomes the filesystem, and the initramfs it came from goes away.
    // No new filesystem is built for a move, so this comes before the type
    // dispatch: `switch_root` passes no type at all.
    const MS_MOVE: usize = 0x2000;
    if args[3] & MS_MOVE != 0 {
        let src = match crate::vfs::resolve_opt(&source, Some(cwd.clone())) {
            Ok(s) => s,
            Err(e) => return err_of(e),
        };
        // A move onto `/` is not a re-homing - nothing can be "the directory
        // under /" when / is the tree the move puts there. That spelling is
        // what `switch_root` uses to make the tree it stands in the root: the
        // mount carrying it is promoted, the table it leaves behind is
        // dropped, and the caller's cwd follows, because the names it was
        // using resolved through a tree that is no longer mounted anywhere.
        if target.trim_end_matches('/').is_empty() {
            return match crate::vfs::mount::move_root(&src) {
                Ok(()) => {
                    if let Ok(root) = crate::vfs::resolve("/") {
                        crate::sched::set_cwd(root);
                        crate::sched::set_cwd_path(alloc::string::String::from("/"));
                    }
                    0
                }
                Err(e) => err_of(e),
            };
        }
        // The ordinary move: one mount, re-homed, everything else untouched.
        let at = match crate::vfs::resolve_opt(&target, Some(cwd.clone())) {
            Ok(at) => at,
            Err(e) => return err_of(e),
        };
        match crate::vfs::mount::move_mount(&src, &at) {
            Ok(()) => 0,
            Err(e) => err_of(e),
        }
    } else {
        mount_new(&source, &target, &fstype, read_only, &data, cwd)
    }
}

/// The filesystem a type name builds, without a place to put it: the half
/// `mount(2)` and `fsconfig(2)`'s `FSCONFIG_CMD_CREATE` share.
///
/// `source` and `data` are the strings the caller gave - a device path, a 9p
/// tag, the type's own name, and the comma-joined option word - and the
/// returned device number is the one `stat` will report as `st_dev` for
/// everything under the mount. A type this kernel does not speak answers
/// `ENODEV`, which is what a caller walking a list of types expects.
fn build_filesystem(
    fstype: &str,
    source: &str,
    data: &str,
    cwd: &Arc<dyn Inode>,
) -> Result<(alloc::sync::Arc<dyn crate::vfs::FileSystem>, Option<u64>), isize> {
    let mut source_dev: Option<u64> = None;

    let fs: alloc::sync::Arc<dyn crate::vfs::FileSystem> = match fstype {
        // The block types. The source names a device node; the node knows
        // which storage it stands for.
        "ext2" | "ext3" | "ext4" => {
            if source.is_empty() {
                return Err(err::ENOENT);
            }
            let dev_node = match crate::vfs::resolve_opt(source, Some(cwd.clone())) {
                Ok(node) => node,
                Err(e) => return Err(err_of(e)),
            };
            let Some(dev) = dev_node.as_block() else {
                return Err(err::ENOTBLK);
            };
            // A block node's own `st_rdev`, which is its identity in the
            // numbering `/sys/class/block`, `/dev` and a `add` event all agree
            // on. Taking it from the node rather than re-deriving it from the
            // source string means a caller that reached the same device by
            // another name - a bind, a different `/dev` entry - still mounts
            // it under the device's own number.
            source_dev = dev_node
                .rdev()
                .map(|(major, minor)| crate::uevent::makedev(major, minor));
            match crate::vfs::ext4::Ext4Fs::mount(dev) {
                Ok(fs) => alloc::sync::Arc::new(fs) as alloc::sync::Arc<dyn crate::vfs::FileSystem>,
                Err(_) => return Err(err::EINVAL),
            }
        }
        // The kernel's own trees, by name. Both machines have these now: a real
        // init mounts `/proc` and `/sys` on either one (Alpine's openrc does it
        // on every boot), and the filesystems themselves build for both, with
        // their machine-specific leaves behind capability flags. The gate that
        // used to be here named the architecture for a *deferral*, and the
        // deferral is over - an arm that answered `ENODEV` for a filesystem the
        // kernel has is the "wrong shape" answer these are supposed to avoid.
        "proc" => crate::vfs::procfs::ProcFs::new(),
        "sysfs" => crate::vfs::sysfs::SysFs::new(),
        // The cgroup2 tree: one hierarchy for the machine, whatever mounts
        // name it - a second `mount -t cgroup2` binds the same tree, which
        // is Linux's own rule for the single writable hierarchy.
        "cgroup2" => crate::vfs::cgroupfs::CgroupFs::new(),
        // A host share, served over 9p: the *source* is the mount tag the
        // host exported the share under - `mount -t 9p hostshare /mnt`
        // opens the device QEMU was told `-virtfs ...,mount_tag=hostshare`
        // for. An empty source takes the only share the bus has, which is
        // the same call the boot's own mount makes. Both machines have the
        // device now (`NOTES.md` §13.29), so the arm is the filesystem's
        // rather than one machine's.
        "9p" => match crate::vfs::p9::mount(source) {
            Ok(fs) => fs,
            Err(e) => return Err(err_of(e)),
        },
        "devtmpfs" | "devfs" => crate::drivers::devices::standard_devfs(),
        // The only type whose option string this kernel reads today. Every
        // other arm ignores it - a named gap rather than a silent claim, and
        // the reason the word is threaded through here instead of parsed in
        // `handle_mount`: a filesystem's options are its own to interpret.
        "devpts" => {
            if let Err(e) = crate::vfs::devpts::apply_mount_options(data) {
                return Err(err_of(e));
            }
            crate::vfs::devpts::DevPts::new()
        }
        "tmpfs" | "ramfs" => {
            // The mount's numbers are its option string's, as Linux's tmpfs
            // takes them (`size=`, `nr_inodes=`): a `size=1M` mount is a
            // megabyte of room, not a mount that silently ignored the word -
            // measured, `docs/notes/` §3.18.
            let fs = crate::vfs::ramfs::RamFs::from_mount_options(data).map_err(err_of)?;
            // A tmpfs root starts out `S_IRWXUGO | S_ISVTX` - 01777 - and that
            // default is the whole of what `/tmp` is: writable by everyone,
            // with each name removable only by its own owner. It is not
            // decoration. A root that kept no mode at all is one whose
            // permissions are never checked, sticky bit included, so without
            // this the rule the bit exists for simply does not run - which is
            // how any user could delete any other user's files out of `/tmp`.
            if fstype == "tmpfs" {
                fs.root().set_mode(0o1777);
            }
            fs
        }
        // A type this kernel does not speak. ENODEV is what Linux answers, and
        // it is the answer a caller walks a list of types on.
        _ => return Err(err::ENODEV),
    };
    Ok((fs, source_dev))
}

/// The mount half of `mount(2)`: build the filesystem the type names and
/// hang it on the target.
fn mount_new(
    source: &str,
    target: &str,
    fstype: &str,
    read_only: bool,
    data: &str,
    cwd: &Arc<dyn Inode>,
) -> isize {
    // MS_NOSUID, MS_NODEV, MS_NOEXEC and MS_NOATIME are accepted and mean
    // nothing here: there is no setuid bit to honour, no device to refuse and
    // no attribute to leave unstamped. Accepting a flag that has no meaning is
    // not the same as lying about one that does.

    // The mountpoint must already be there and must be a directory, as Linux
    // requires: mounting does not invent directories.
    let at = match crate::vfs::resolve_opt(target, Some(cwd.clone())) {
        Ok(at) => at,
        Err(e) => return err_of(e),
    };
    if at.metadata().kind != NodeKind::Dir {
        return err::ENOTDIR;
    }

    // The device the source named, when it named one: this is the number
    // `stat` will report as `st_dev` for everything under the new mount, and
    // the reason it is decided *here* rather than in the VFS is that this is
    // where the source stopped being a string and became a device - Linux's
    // own `lookup_bdev`, in the same place. A type whose source is a name
    // rather than a path ("proc", "tmpfs", a 9p tag) leaves it `None` and gets
    // an anonymous number, which is what Linux gives a pseudo-filesystem.
    let (fs, source_dev) = match build_filesystem(fstype, source, data, cwd) {
        Ok(built) => built,
        Err(error) => return error,
    };

    match crate::vfs::mount::mount_at_opt(
        target,
        Some(cwd.clone()),
        fs,
        fstype,
        source,
        read_only,
        source_dev,
    ) {
        Ok(()) => 0,
        Err(e) => err_of(e),
    }
}

/// `umount2(target, flags)`.
///
/// `MNT_FORCE` and `MNT_DETACH` both land on the same immediate detach, which
/// is what this kernel's unmount is: there is no in-flight I/O to force and no
/// lazy expiry to schedule, so the flags name distinctions that do not exist
/// here and are accepted as no-ops.
pub fn handle_umount2(args: [usize; ARG_COUNT], cwd: &Arc<dyn Inode>) -> isize {
    const MNT_FORCE: usize = 0x1;
    const MNT_DETACH: usize = 0x2;
    let _ = (MNT_FORCE, MNT_DETACH);

    let target = match cstr_arg(args[0], true) {
        Ok(t) => t,
        Err(e) => return e,
    };
    match crate::vfs::mount::unmount_opt(&target, Some(cwd.clone())) {
        Ok(()) => 0,
        Err(e) => err_of(e),
    }
}

/// The inode a descriptor holds, for the `AT_EMPTY_PATH` halves of the mount
/// API. A descriptor is not a path: `EMPTY_PATH` means "the file this
/// descriptor holds", and a bad number is `EBADF`, not a name to resolve.
fn fd_inode(dirfd: i32) -> Result<Arc<dyn Inode>, isize> {
    match crate::sched::current_fds().clone_at(dirfd) {
        Ok(file) => Ok(file.inode()),
        Err(error) => Err(err_of(error)),
    }
}

/// The directory a path names *as a mountpoint*, and the mount recorded over it
/// when there is one.
///
/// A mount API call attaches mounts by name, so resolving a path all the way
/// answers the mounted tree - and that inode is not what the mount table
/// recorded as the mountpoint. The pair matters twice: `open_tree(2)` needs the
/// mount's root as the descriptor's subject, and `move_mount(2)` must meet the
/// directory the name stands for so its "already carries a mount" check asks
/// the right inode.
// The return is a *pair* of inode handles - the mount's root and the directory
// the name stands for - and a `type` alias would hide which is which at every
// call site, which is the whole question this function answers.
#[allow(clippy::type_complexity)]
fn mountpoint_of_path(
    dirfd: i32,
    path: &str,
    cwd: &Arc<dyn Inode>,
) -> Result<(Arc<dyn Inode>, Option<Arc<dyn Inode>>), isize> {
    let start = base_for(dirfd, path, cwd)?;
    let table = crate::vfs::mount::caller_table();
    let point = table
        .mountpoint_at(path, Some(start.clone()))
        .map_err(err_of)?;
    if !table.is_mount_point(&point) {
        return Ok((point, None));
    }
    match crate::vfs::mount::resolve_at(path, start) {
        Ok(root) => Ok((point, Some(root))),
        Err(error) => Err(err_of(error)),
    }
}

/// The mount a descriptor names, unwrapped: a descriptor `open_tree(2)` handed
/// out answers with the mount's own root inode, and a second `open_tree` of it
/// must see through that veil rather than stack one.
fn mount_root_of(
    inode: &Arc<dyn Inode>,
) -> Option<(Arc<dyn Inode>, alloc::string::String, bool, bool)> {
    inode.as_mount_fd().map(|mount| {
        (
            mount.root(),
            alloc::string::String::from(mount.source_path()),
            mount.read_only(),
            mount.attachable(),
        )
    })
}

/// `open_tree(2)`: the descriptor a mount is named by — a reference, or a
/// detached copy when `OPEN_TREE_CLONE` asks for one, which `move_mount(2)` can
/// then attach somewhere else.
///
/// The descriptor is an `O_PATH` subject and behaves like one: `fstat` answers
/// the mount's own root (a directory), `readlink /proc/self/fd/N` answers `/`
/// for a detached copy and the mounted path for a reference, and `read(2)`
/// answers `EBADF` because there is no byte stream behind it. The flags are the
/// host's measured vocabulary (the probe.c probe): the clone bit,
/// `O_CLOEXEC`, `AT_SYMLINK_NOFOLLOW`, `AT_NO_AUTOMOUNT`, `AT_EMPTY_PATH` and
/// `AT_RECURSIVE` are accepted, anything else is `EINVAL`, and `AT_RECURSIVE`
/// without `OPEN_TREE_CLONE` is `EINVAL` too.
pub fn handle_open_tree(args: [usize; ARG_COUNT], cwd: &Arc<dyn Inode>) -> isize {
    const OPEN_TREE_CLONE: usize = 0x1;
    const AT_RECURSIVE: usize = 0x8000;
    let dirfd = args[0] as i32;
    let path = match cstr_arg(args[1], true) {
        Ok(path) => path,
        Err(error) => return error,
    };
    let flags = args[2];
    let allowed = OPEN_TREE_CLONE
        | abi::O_CLOEXEC
        | abi::AT_SYMLINK_NOFOLLOW
        | abi::AT_NO_AUTOMOUNT
        | abi::AT_EMPTY_PATH
        | AT_RECURSIVE;
    if flags & !allowed != 0 {
        return err::EINVAL;
    }
    let clone = flags & OPEN_TREE_CLONE != 0;
    if flags & AT_RECURSIVE != 0 && !clone {
        return err::EINVAL;
    }
    let table = crate::vfs::mount::caller_table();
    let (root, source_path, read_only, attachable) = if path.is_empty() {
        if flags & abi::AT_EMPTY_PATH == 0 {
            return err::ENOENT;
        }
        let inode = match fd_inode(dirfd) {
            Ok(inode) => inode,
            Err(error) => return error,
        };
        match mount_root_of(&inode) {
            Some((root, source_path, read_only, attachable)) => {
                (root, source_path, read_only, attachable)
            }
            None => {
                let source_path = table
                    .path_of(&inode)
                    .unwrap_or_else(|| alloc::string::String::from("/"));
                let read_only = table.read_only_of(&inode);
                let attachable = clone || table.holds_mount(&inode);
                (inode, source_path, read_only, attachable)
            }
        }
    } else {
        // A path names a *mountpoint*, not the tree currently covering it:
        // resolving all the way answers the mounted root, and "is this name a
        // mount?" is a question about the directory the name stands for.
        let (point, mounted) = match mountpoint_of_path(dirfd, &path, cwd) {
            Ok(pair) => pair,
            Err(error) => return error,
        };
        let source_path = table
            .path_of(&point)
            .unwrap_or_else(|| alloc::string::String::from("/"));
        let read_only = table.read_only_of(&point);
        let is_mount = mounted.is_some();
        let root = match mounted {
            Some(root) => root,
            None => point,
        };
        (root, source_path, read_only, clone || is_mount)
    };
    let display = if clone {
        alloc::string::String::from("/")
    } else {
        source_path.clone()
    };
    let inode: Arc<dyn Inode> =
        crate::vfs::mountfd::MountFd::new(root, display, source_path, attachable, read_only);
    let fd = match crate::vfs::open_inode(inode) {
        Ok(fd) => fd,
        Err(error) => return err_of(error),
    };
    if flags & abi::O_CLOEXEC != 0 {
        let _ = crate::sched::current_fds().fd_flags_set(fd, crate::vfs::file::FD_CLOEXEC);
    }
    fd as isize
}

/// `move_mount(2)`: attach a mount somewhere else — the detached copy a clone
/// descriptor names (a bind, keeping the copy alive), or the mount a path names,
/// which moves.
///
/// The flag word is exactly Linux's six names, measured with the stray bits
/// (`0x80`, `0x100`, `0x1000`, `0x8000`, `0x80000004`) answering `EINVAL`. A
/// source that is not a mount point is `EINVAL`; a target that already carries a
/// mount is `EINVAL`; an empty path needs its `*_EMPTY_PATH` bit or is `ENOENT`.
pub fn handle_move_mount(args: [usize; ARG_COUNT], cwd: &Arc<dyn Inode>) -> isize {
    const MOVE_MOUNT_F_SYMLINKS: usize = 0x1;
    const MOVE_MOUNT_F_AUTOMOUNTS: usize = 0x2;
    const MOVE_MOUNT_F_EMPTY_PATH: usize = 0x4;
    const MOVE_MOUNT_T_SYMLINKS: usize = 0x10;
    const MOVE_MOUNT_T_AUTOMOUNTS: usize = 0x20;
    const MOVE_MOUNT_T_EMPTY_PATH: usize = 0x40;
    let from_dfd = args[0] as i32;
    let to_dfd = args[2] as i32;
    let flags = args[4];
    let from_path = match cstr_arg(args[1], true) {
        Ok(path) => path,
        Err(error) => return error,
    };
    let to_path = match cstr_arg(args[3], true) {
        Ok(path) => path,
        Err(error) => return error,
    };
    let allowed = MOVE_MOUNT_F_SYMLINKS
        | MOVE_MOUNT_F_AUTOMOUNTS
        | MOVE_MOUNT_F_EMPTY_PATH
        | MOVE_MOUNT_T_SYMLINKS
        | MOVE_MOUNT_T_AUTOMOUNTS
        | MOVE_MOUNT_T_EMPTY_PATH;
    if flags & !allowed != 0 {
        return err::EINVAL;
    }
    let table = crate::vfs::mount::caller_table();
    // A descriptor may hold a *never-mounted* filesystem (`fsmount`'s): attaching
    // that is making the mount rather than binding a second name for one, so the
    // filesystem itself is carried through to the attach below.
    let mut fresh: Option<crate::vfs::mountfd::FreshMount> = None;
    // The source: a path naming a mount, or a descriptor holding one.
    let (source, source_path, source_read_only, attachable, from_fd) =
        if flags & MOVE_MOUNT_F_EMPTY_PATH != 0 && from_path.is_empty() {
            let inode = match fd_inode(from_dfd) {
                Ok(inode) => inode,
                Err(error) => return error,
            };
            if let Some(mount) = inode.as_mount_fd()
                && let Some(filesystem) = mount.fresh_mount()
            {
                fresh = Some(crate::vfs::mountfd::FreshMount::new(
                    filesystem.fs.clone(),
                    filesystem.fstype.clone(),
                    filesystem.source.clone(),
                    filesystem.read_only,
                ));
                (
                    filesystem.fs.root(),
                    filesystem.source.clone(),
                    filesystem.read_only,
                    true,
                    true,
                )
            } else {
                match mount_root_of(&inode) {
                    Some((root, source_path, read_only, attachable)) => {
                        (root, source_path, read_only, attachable, true)
                    }
                    None => {
                        let source_path = table
                            .path_of(&inode)
                            .unwrap_or_else(|| alloc::string::String::from("/"));
                        let attachable = table.holds_mount(&inode);
                        let read_only = table.read_only_of(&inode);
                        (inode, source_path, read_only, attachable, true)
                    }
                }
            }
        } else {
            let (point, mounted) = match mountpoint_of_path(from_dfd, &from_path, cwd) {
                Ok(pair) => pair,
                Err(error) => return error,
            };
            let source_path = table
                .path_of(&point)
                .unwrap_or_else(|| alloc::string::String::from("/"));
            let read_only = table.read_only_of(&point);
            let is_mount = mounted.is_some();
            // A move relocates the *mount*, and the table files it under the
            // mounted root - so the move names the root even though `path_of`
            // and "is this a mount?" were asked of the directory the name
            // stands for.
            let source = match mounted {
                Some(root) => root,
                None => point,
            };
            (source, source_path, read_only, is_mount, false)
        };
    if !attachable {
        return err::EINVAL;
    }
    // The target.
    let at = if !to_path.is_empty() {
        match mountpoint_of_path(to_dfd, &to_path, cwd) {
            Ok((point, _)) => point,
            Err(error) => return error,
        }
    } else if flags & MOVE_MOUNT_T_EMPTY_PATH != 0 {
        match fd_inode(to_dfd) {
            Ok(inode) => inode,
            Err(error) => return error,
        }
    } else {
        return err::ENOENT;
    };
    let at = match at.as_mount_fd() {
        Some(mount) => mount.root(),
        None => at,
    };
    let result = if let Some(filesystem) = fresh {
        // The first mount of that filesystem: no path serves it yet, so this is
        // `mount(2)`'s attach with the object already built - the same table
        // entry, and the same refusal when the target already carries a mount.
        table.mount_at(
            at.clone(),
            filesystem.fs,
            &filesystem.fstype,
            &filesystem.source,
            filesystem.read_only || source_read_only,
            None,
        )
    } else if from_fd {
        table.bind_mount(at.clone(), source.clone(), &source_path, source_read_only)
    } else {
        table.move_mount(&source, &at)
    };
    match result {
        Ok(()) => 0,
        // Measured: `move_mount(2)` answers a target that already carries a
        // mount with `EINVAL`, where `mount(2)`'s bind says `EBUSY`. The
        // difference is which call the caller used, so the refusal follows it.
        Err(crate::vfs::VfsError::Busy) => err::EINVAL,
        Err(error) => err_of(error),
    }
}

/// The type names `fsopen(2)` accepts: exactly the types `build_filesystem`
/// can build. A name outside this list is `ENODEV` at `fsopen` time - measured
/// on Linux 7.2.11 for `"nonexistentfs"` - which is the answer a caller
/// walking a list of types expects.
fn known_filesystem(name: &str) -> bool {
    matches!(
        name,
        "ext2"
            | "ext3"
            | "ext4"
            | "proc"
            | "sysfs"
            | "cgroup2"
            | "9p"
            | "devtmpfs"
            | "devfs"
            | "devpts"
            | "tmpfs"
            | "ramfs"
    )
}

/// The option keys a type actually reads, which is the whole of what
/// `fsconfig(2)` may accept for it.
///
/// This is deliberately shorter than Linux's lists: the door must refuse an
/// option this kernel does not honour rather than accept it into a data string
/// nothing parses. `source` is every type's (Linux accepts it for a
/// pseudo-filesystem and ignores it, and so does `mount(2)` here), and devpts
/// reads `mode`/`uid`/`gid` through `apply_mount_options` - the one filesystem
/// in this kernel whose options are not decoration.
///
/// **`tmpfs`'s two numbers are read.** `size=`/`nr_inodes=` go through
/// `ramfs::usage_from_options`, so a mount whose string names its room keeps
/// that room (`ENOSPC` at either, pinned by `t-tmpfs-limits` and
/// `t-fsmount`); `mode=`/`uid=`/`gid=` are Linux's other tmpfs keys, accepted
/// and not stored (`docs/notes/` §3.18 names that divergence). The doc here
/// used to call `size=` a named gap while the code beside it accepted the key
/// and `usage_from_options` parsed it - `docs/BUGS.md` BUG-024.
fn option_key_accepted(fstype: &str, key: &str) -> bool {
    match fstype {
        // The keys each type's own mount path reads. `source` is every type's
        // (Linux accepts and ignores it for a pseudo-filesystem, and so does
        // this kernel's `mount(2)`); a type that reads nothing else refuses the
        // rest with `EINVAL`, Linux's answer for a key its type does not know.
        "devpts" => matches!(key, "source" | "mode" | "uid" | "gid"),
        // tmpfs's room is its option string's (`docs/notes/` §3.18): the two
        // numbers are read, and `mode`/`uid`/`gid` are Linux's other tmpfs keys,
        // accepted here and not stored.
        "tmpfs" | "ramfs" => matches!(
            key,
            "source" | "size" | "nr_inodes" | "mode" | "uid" | "gid"
        ),
        _ => key == "source",
    }
}

/// `fsopen(2)`: name a filesystem type and get the context its options are
/// spoken into, before anything exists to mount.
///
/// The descriptor answers `ENODATA` to `read(2)`, `EINVAL` to `write(2)` and
/// `ESPIPE` to a seek - measured on Linux 7.2.11. Nothing is built yet: a
/// context that is closed without a `FSCONFIG_CMD_CREATE` costs no filesystem,
/// which is the difference this call makes to `mount(2)`.
pub fn handle_fsopen(args: [usize; ARG_COUNT]) -> isize {
    use crate::vfs::fscontext;
    let flags = args[1] as u32;
    // `FSOPEN_CLOEXEC` is the only bit the word carries: `0x8000_0000` and
    // every other stray bit answer `EINVAL`, measured.
    if flags & !fscontext::FSOPEN_CLOEXEC != 0 {
        return err::EINVAL;
    }
    let fstype = match cstr_arg(args[0], true) {
        Ok(name) => name,
        Err(error) => return error,
    };
    if !known_filesystem(&fstype) {
        return err::ENODEV;
    }
    let context = fscontext::FsContext::new(fstype);
    let fd = match crate::vfs::open_inode(context) {
        Ok(fd) => fd,
        Err(error) => return err_of(error),
    };
    if flags & fscontext::FSOPEN_CLOEXEC != 0 {
        let _ = crate::sched::current_fds().fd_flags_set(fd, crate::vfs::file::FD_CLOEXEC);
    }
    fd as isize
}

/// `fsconfig(2)`: speak one option into a context, or ask it to create the
/// filesystem.
///
/// The state machine is Linux's and was measured before it was written: an
/// option after `FSCONFIG_CMD_CREATE` is `EBUSY`, a second creation is
/// `EBUSY`, a creation with an option no type reads is `EINVAL`, and a
/// command number past Linux's eight is `EOPNOTSUPP`. `fsconfig` on a *mount*
/// descriptor (what `open_tree` or `fsmount` hands out) is `EBADF` - a
/// descriptor that is not a context is not a context.
pub fn handle_fsconfig(args: [usize; ARG_COUNT], cwd: &Arc<dyn Inode>) -> isize {
    use crate::vfs::fscontext;
    let inode = match fd_inode(args[0] as i32) {
        Ok(inode) => inode,
        Err(error) => return error,
    };
    let Some(context) = inode.as_fs_context() else {
        return err::EBADF;
    };
    let command = args[1] as u32;
    match command {
        fscontext::FSCONFIG_SET_FLAG => {
            let key = match cstr_arg(args[2], true) {
                Ok(key) => key,
                Err(error) => return error,
            };
            if !option_key_accepted(context.fstype(), &key) {
                return err::EINVAL;
            }
            match context.set_flag(&key) {
                Ok(()) => 0,
                Err(error) => err_of(error),
            }
        }
        fscontext::FSCONFIG_SET_STRING => {
            // A string option is a key and a value; a null value is `EINVAL`,
            // measured (a flag-shaped option has its own command).
            let key = match cstr_arg(args[2], true) {
                Ok(key) => key,
                Err(error) => return error,
            };
            if args[3] == 0 {
                return err::EINVAL;
            }
            let value = match cstr_arg(args[3], true) {
                Ok(value) => value,
                Err(error) => return error,
            };
            if !option_key_accepted(context.fstype(), &key) {
                return err::EINVAL;
            }
            // A value the type would refuse is refused here, where Linux refuses
            // it: `mount(8)`'s error for a bad `size=` is `fsconfig() failed:
            // tmpfs: Bad value for 'size'` (`docs/notes/` §3.18).
            if !crate::vfs::ramfs::option_value_is_valid(&key, &value) {
                return err::EINVAL;
            }
            match context.set_option(&key, &value) {
                Ok(()) => 0,
                Err(error) => err_of(error),
            }
        }
        // The three object-shaped option commands (`SET_BINARY`, `SET_PATH`,
        // `SET_PATH_EMPTY`) and `SET_FD` have no taker here: no filesystem in
        // this kernel takes an option by descriptor, path or byte blob, and
        // Linux's answer for a type with no handler for one is `EINVAL`
        // (measured for `SET_BINARY` on a tmpfs context). They are refused by
        // name in `docs/notes/` §3.16 rather than recorded.
        fscontext::FSCONFIG_SET_BINARY
        | fscontext::FSCONFIG_SET_PATH
        | fscontext::FSCONFIG_SET_PATH_EMPTY
        | fscontext::FSCONFIG_SET_FD => err::EINVAL,
        fscontext::FSCONFIG_CMD_CREATE | fscontext::FSCONFIG_CMD_CREATE_EXCL => {
            if context.is_created() {
                return err::EBUSY;
            }
            let source = context.source();
            let data = context.data();
            let fstype = alloc::string::String::from(context.fstype());
            let fs = match build_filesystem(&fstype, &source, &data, cwd) {
                Ok((fs, _dev)) => fs,
                Err(error) => return error,
            };
            match context.create(fs) {
                Ok(()) => 0,
                Err(error) => err_of(error),
            }
        }
        // `CMD_RECONFIGURE` names a filesystem that can be reconfigured, and
        // none here can: measured on Linux, a tmpfs context answers `EINVAL`
        // to a reconfiguration that carries an option too.
        fscontext::FSCONFIG_CMD_RECONFIGURE => err::EINVAL,
        // A command number this kernel does not know: measured `EOPNOTSUPP`
        // (95) on Linux for a number past its own eight.
        _ => err::EOPNOTSUPP,
    }
}

/// `fsmount(2)`: turn a created context into a mount descriptor - a
/// filesystem that exists and is attached nowhere, which `move_mount` is what
/// attaches.
///
/// Measured on Linux 7.2.11: the second argument carries `FSMOUNT_CLOEXEC`
/// and/or `FSMOUNT_NAMESPACE` and nothing else (a stray bit is `EINVAL`), and
/// the *mount attributes* are the third argument (`MOUNT_ATTR_RDONLY` and
/// friends - `MOUNT_ATTR_IDMAP` is `EINVAL` without idmapped mounts). Before
/// `FSCONFIG_CMD_CREATE` this is `EINVAL`; a second `fsmount` from one context
/// is `EBUSY`. The descriptor it answers is a mount, not a file: `read(2)` is
/// `EBADF`, and `fstat` reports the root directory.
pub fn handle_fsmount(args: [usize; ARG_COUNT]) -> isize {
    use crate::vfs::fscontext;
    use crate::vfs::mountfd::{FreshMount, MountFd};
    const MOUNT_ATTR_RDONLY: u32 = 0x0000_0001;
    const MOUNT_ATTR_NOSUID: u32 = 0x0000_0002;
    const MOUNT_ATTR_NODEV: u32 = 0x0000_0004;
    const MOUNT_ATTR_NOEXEC: u32 = 0x0000_0008;
    const MOUNT_ATTR_NOATIME: u32 = 0x0000_0010;
    const MOUNT_ATTR_STRICTATIME: u32 = 0x0000_0020;
    const MOUNT_ATTR_NODIRATIME: u32 = 0x0000_0080;
    let flags = args[1] as u32;
    let attributes = args[2] as u32;
    let inode = match fd_inode(args[0] as i32) {
        Ok(inode) => inode,
        Err(error) => return error,
    };
    let Some(context) = inode.as_fs_context() else {
        return err::EBADF;
    };
    if flags & !(fscontext::FSMOUNT_CLOEXEC | fscontext::FSMOUNT_NAMESPACE) != 0 {
        return err::EINVAL;
    }
    // The attributes a mount can carry here. `read-only` is the one this
    // table acts on; the other four are the flag-shaped promises `mount(2)`
    // already accepts and does not apply (there is no setuid bit to honour, no
    // device to refuse, no attribute to leave unstamped), and accepting them
    // is not the same as refusing them. `MOUNT_ATTR_IDMAP` is `EINVAL`:
    // idmapped mounts do not exist in this kernel, which is Linux's own answer
    // for a machine without them.
    const KNOWN_ATTRIBUTES: u32 = MOUNT_ATTR_RDONLY
        | MOUNT_ATTR_NOSUID
        | MOUNT_ATTR_NODEV
        | MOUNT_ATTR_NOEXEC
        | MOUNT_ATTR_NOATIME
        | MOUNT_ATTR_STRICTATIME
        | MOUNT_ATTR_NODIRATIME;
    if attributes & !KNOWN_ATTRIBUTES != 0 {
        return err::EINVAL;
    }
    // `take_for_mount` answers the two measured refusals: `EINVAL` before a
    // creation, `EBUSY` after this context already made a mount.
    let fs = match context.take_for_mount() {
        Ok(fs) => fs,
        Err(error) => return err_of(error),
    };
    let fstype = alloc::string::String::from(context.fstype());
    let source = context.source();
    let read_only = attributes & MOUNT_ATTR_RDONLY != 0;
    let mount = MountFd::fresh(
        FreshMount::new(fs, fstype, source, read_only),
        alloc::string::String::from("/"),
    );
    let fd = match crate::vfs::open_inode(mount) {
        Ok(fd) => fd,
        Err(error) => return err_of(error),
    };
    if flags & fscontext::FSMOUNT_CLOEXEC != 0 {
        let _ = crate::sched::current_fds().fd_flags_set(fd, crate::vfs::file::FD_CLOEXEC);
    }
    fd as isize
}

/// `mount_setattr(2)`: change a mount's attributes, or everything below it.
///
/// The structure's size is checked first (`0`/`24` → `EINVAL`, `40` → `E2BIG`,
/// all measured), then the two words are applied: the read-only bit through the
/// table's remount, the attributes this kernel has no per-mount storage for
/// (`NOSUID`, `NODEV`, `NOEXEC`, `NODIRATIME`, `NOIDMAP`) as `EOPNOTSUPP`
/// rather than a promise it cannot keep, and the bits Linux itself refuses here
/// (`NOATIME`, `STRICTATIME`, `IDMAP`, anything unknown) as `EINVAL`.
pub fn handle_mount_setattr(args: [usize; ARG_COUNT], cwd: &Arc<dyn Inode>) -> isize {
    const MOUNT_ATTR_RDONLY: u64 = 0x0000_0001;
    const MOUNT_ATTR_NOSUID: u64 = 0x0000_0002;
    const MOUNT_ATTR_NODEV: u64 = 0x0000_0004;
    const MOUNT_ATTR_NOEXEC: u64 = 0x0000_0008;
    const MOUNT_ATTR_NOATIME: u64 = 0x0000_0010;
    const MOUNT_ATTR_STRICTATIME: u64 = 0x0000_0020;
    const MOUNT_ATTR_NODIRATIME: u64 = 0x0000_0080;
    const MOUNT_ATTR_IDMAP: u64 = 0x0010_0000;
    const MOUNT_ATTR_NOIDMAP: u64 = 0x0020_0000;
    const AT_RECURSIVE: usize = 0x8000;
    // The structure is `__u64 attr_set; __u64 attr_clr; __u64 propagation;
    // __u32 userns_fd; __u32 pad;` - 32 bytes on both machines.
    const ATTR_BYTES: usize = 32;
    let dirfd = args[0] as i32;
    let path = match cstr_arg(args[1], true) {
        Ok(path) => path,
        Err(error) => return error,
    };
    let flags = args[2];
    let attr_ptr = args[3];
    let attr_size = args[4];
    if attr_size < ATTR_BYTES {
        return err::EINVAL;
    }
    if attr_size > ATTR_BYTES {
        return err::E2BIG;
    }
    let allowed =
        abi::AT_SYMLINK_NOFOLLOW | abi::AT_NO_AUTOMOUNT | abi::AT_EMPTY_PATH | AT_RECURSIVE;
    if flags & !allowed != 0 {
        return err::EINVAL;
    }
    if !crate::uaccess::buffer_ok(attr_ptr, ATTR_BYTES, true, true) {
        return err::EFAULT;
    }
    let mut attr = [0u8; ATTR_BYTES];
    if !crate::sched::read_user(attr_ptr, &mut attr) {
        return err::EFAULT;
    }
    let word = |at: usize| u64::from_le_bytes(attr[at..at + 8].try_into().expect("eight bytes"));
    let (set, clear, propagation) = (word(0), word(8), word(16));
    let userns_fd = u32::from_le_bytes(attr[24..28].try_into().expect("four bytes"));
    if propagation != 0 {
        return err::EOPNOTSUPP;
    }
    if userns_fd != 0 {
        return err::EOPNOTSUPP;
    }
    let known = MOUNT_ATTR_RDONLY
        | MOUNT_ATTR_NOSUID
        | MOUNT_ATTR_NODEV
        | MOUNT_ATTR_NOEXEC
        | MOUNT_ATTR_NOATIME
        | MOUNT_ATTR_STRICTATIME
        | MOUNT_ATTR_NODIRATIME
        | MOUNT_ATTR_IDMAP
        | MOUNT_ATTR_NOIDMAP;
    if (set | clear) & !known != 0 {
        return err::EINVAL;
    }
    if (set | clear) & (MOUNT_ATTR_NOATIME | MOUNT_ATTR_STRICTATIME | MOUNT_ATTR_IDMAP) != 0 {
        return err::EINVAL;
    }
    if (set | clear)
        & (MOUNT_ATTR_NOSUID
            | MOUNT_ATTR_NODEV
            | MOUNT_ATTR_NOEXEC
            | MOUNT_ATTR_NODIRATIME
            | MOUNT_ATTR_NOIDMAP)
        != 0
    {
        return err::EOPNOTSUPP;
    }
    let target = if path.is_empty() {
        if flags & abi::AT_EMPTY_PATH == 0 {
            return err::ENOENT;
        }
        match fd_inode(dirfd) {
            Ok(inode) => inode,
            Err(error) => return error,
        }
    } else {
        match mountpoint_of_path(dirfd, &path, cwd) {
            Ok((point, _)) => point,
            Err(error) => return error,
        }
    };

    let table = crate::vfs::mount::caller_table();
    let target = match target.as_mount_fd() {
        Some(mount) => mount.root(),
        None => target,
    };
    if !table.holds_mount(&target) {
        return err::EINVAL;
    }
    let recursive = flags & AT_RECURSIVE != 0;
    let mut result = Ok(());
    for (bit, read_only) in [(MOUNT_ATTR_RDONLY, true), (u64::MAX, false)] {
        let applies = if bit == u64::MAX {
            clear & MOUNT_ATTR_RDONLY != 0
        } else {
            set & bit != 0
        };
        if !applies {
            continue;
        }
        let step = if recursive {
            table.remount_below(&target, read_only)
        } else {
            table.remount(&target, read_only)
        };
        if let Err(error) = step {
            result = Err(error);
            break;
        }
    }
    match result {
        Ok(()) => 0,
        Err(error) => err_of(error),
    }
}

/// Read a `struct mnt_id_req` the caller named, in the version it named.
///
/// The struct is versioned by its own first word: a caller says how many bytes
/// it is passing (24 or 32, the two versions Linux 7.2.11 accepts - 20 and 40
/// were `EINVAL`, measured), and the rest is read only as far as that word
/// says. So the size comes back before anything else is trusted: a 40-byte
/// struct sent by a caller that thinks this kernel knows version 2 must not
/// have bytes read out of it.
fn mount_id_req(ptr: usize) -> Result<crate::vfs::mountstat::MntIdReq, isize> {
    use crate::vfs::mountstat;
    if !buffer_ok(ptr, 4, false, true) {
        return Err(crate::err::EFAULT);
    }
    let mut head = [0u8; 4];
    if !crate::sched::read_user(ptr, &mut head) {
        return Err(crate::err::EFAULT);
    }
    let size = u32::from_le_bytes(head);
    if size != mountstat::MNT_ID_REQ_VER0 && size != mountstat::MNT_ID_REQ_VER1 {
        return Err(crate::err::EINVAL);
    }
    let mut bytes = [0u8; mountstat::MNT_ID_REQ_VER1 as usize];
    let size = size as usize;
    if !buffer_ok(ptr, size, false, true) || !crate::sched::read_user(ptr, &mut bytes[..size]) {
        return Err(crate::err::EFAULT);
    }
    mountstat::MntIdReq::parse(&bytes).ok_or(crate::err::EINVAL)
}

/// `statmount(2)` - what one mount is, in Linux's `struct statmount`.
///
/// The measurement behind the shape is in [`crate::vfs::mountstat`]'s header;
/// the parts this handler owns are the pointer rules, which Linux pinned:
/// `bufsize=0` answers 0 having written nothing, a short buffer is truncated
/// with `size` saying how much *was* written, and only a requested **string**
/// field that does not fit turns the call into `EOVERFLOW`.
pub fn handle_statmount(args: [usize; ARG_COUNT], _cwd: &Arc<dyn Inode>) -> isize {
    use crate::vfs::mountstat;
    let (req_ptr, buf, buf_size, flags) = (args[0], args[1], args[2], args[3] as u64);
    if flags & !mountstat::STATMOUNT_BY_FD != 0 {
        return crate::err::EINVAL;
    }
    let req = match mount_id_req(req_ptr) {
        Ok(req) => req,
        Err(error) => return error,
    };
    let table = crate::vfs::mount::caller_table();
    let record = if req.by_fd(flags) {
        // The descriptor form: the request names the mount by an fd on it, and
        // everything else in the struct must be zero (bad combinations were
        // `EINVAL` on Linux).
        if req.mnt_id != 0 || req.mnt_ns_id != 0 || req.fd == 0 {
            return crate::err::EINVAL;
        }
        let inode = match fd_inode(req.fd as i32) {
            Ok(inode) => inode,
            Err(error) => return error,
        };
        match table.record_containing(&inode) {
            Some(record) => record,
            None => return crate::err::EINVAL,
        }
    } else {
        if req.mnt_ns_id != 0 {
            // A foreign namespace: this kernel has one table per namespace but
            // no way for a caller to name another one here, so the honest
            // answer is "present, not supported" rather than the id of the
            // caller's own table.
            return crate::err::EOPNOTSUPP;
        }
        if req.mnt_id == 0 {
            return crate::err::EINVAL;
        }
        match table.record_of_id(req.mnt_id) {
            Some(record) => record,
            None => return crate::err::EINVAL,
        }
    };
    let rendered = mountstat::statmount(&record, table.ns_id(), req.param);
    if buf_size == 0 {
        return 0;
    }
    let total = rendered.bytes.len();
    // Measured on Linux: the fixed part is truncated when it does not fit
    // (`bufsize = 16` with only `SB_BASIC` asked answered 0 and `size = 16`),
    // but a *string* that was asked for and no longer fits is `EOVERFLOW`
    // (`bufsize = sizeof` with `MNT_POINT` asked). A fixed part too small to
    // hold a requested string is the same refusal, not a silent short read.
    let wants_string = req.param
        & (mountstat::MNT_ROOT
            | mountstat::MNT_POINT
            | mountstat::FS_TYPE
            | mountstat::SB_SOURCE
            | mountstat::FS_SUBTYPE
            | mountstat::MNT_OPTS)
        != 0;
    let copy_len = if buf_size >= total {
        total
    } else if wants_string {
        return crate::err::EOVERFLOW;
    } else {
        buf_size
    };
    let mut bytes = rendered.bytes;
    // `size` is what was written, so a truncated answer says so (Linux answered
    // `size=16` to `bufsize=16`).
    bytes[..4].copy_from_slice(&(copy_len as u32).to_le_bytes());
    if !buffer_ok(buf, copy_len, true, true) || !crate::sched::write_user(buf, &bytes[..copy_len]) {
        return crate::err::EFAULT;
    }
    0
}

/// `listmount(2)` - the mounts of this namespace, in tree order.
///
/// `param` is where a previous call stopped: Linux resumed *after* the id it
/// named (measured: `param=ids[2]` answered `ids[3]`), and a small `nr` is a
/// short answer rather than an error. Order is the record's own tree walk; see
/// [`crate::vfs::mountstat::order`].
pub fn handle_listmount(args: [usize; ARG_COUNT], _cwd: &Arc<dyn Inode>) -> isize {
    use crate::vfs::mountstat;
    let (req_ptr, ids_ptr, room, flags) = (args[0], args[1], args[2], args[3] as u64);
    if flags & !mountstat::LISTMOUNT_REVERSE != 0 {
        return crate::err::EINVAL;
    }
    let req = match mount_id_req(req_ptr) {
        Ok(req) => req,
        Err(error) => return error,
    };
    // Listing one mount's subtree is not a request Linux serves either: the
    // table's answer is the namespace's mounts in tree order (measured).
    if req.mnt_id != mountstat::LSMT_ROOT {
        return crate::err::EINVAL;
    }
    if req.mnt_ns_id != 0 {
        return crate::err::EOPNOTSUPP;
    }
    if room == 0 {
        return 0;
    }
    let table = crate::vfs::mount::caller_table();
    let walk = mountstat::order(&table.mount_records());
    let reverse = flags & mountstat::LISTMOUNT_REVERSE != 0;
    let Some(start) = mountstat::resume(&walk, req.param, reverse) else {
        return crate::err::EINVAL;
    };
    let ids = mountstat::slice(&walk, start, room, reverse);
    let mut bytes = alloc::vec::Vec::with_capacity(ids.len() * 8);
    for id in &ids {
        bytes.extend_from_slice(&id.to_le_bytes());
    }
    if !buffer_ok(ids_ptr, bytes.len(), true, true) || !crate::sched::write_user(ids_ptr, &bytes) {
        return crate::err::EFAULT;
    }
    ids.len() as isize
}

/// `pivot_root(new_root, put_old)` - replace the root, parking the old one.
///
/// This is the call an initramfs exists to make: it mounts the real root
/// somewhere, moves the root to it, and from then on the machine lives on the
/// filesystem it was built to run. The old root is parked at `put_old`, which
/// is what lets the caller detach it and give its memory back.
pub fn handle_pivot_root(args: [usize; ARG_COUNT], cwd: &Arc<dyn Inode>) -> isize {
    let _ = cwd;
    let new_root = match cstr_arg(args[0], true) {
        Ok(p) => p,
        Err(e) => return e,
    };
    let put_old = match cstr_arg(args[1], true) {
        Ok(p) => p,
        Err(e) => return e,
    };
    match crate::vfs::pivot_root(&new_root, &put_old) {
        Ok(()) => {
            // The caller's cwd named a directory in the tree that just stopped
            // being the root. Everything it reaches for from here on - `exec`,
            // relative paths, `getcwd` - has to answer in the new one.
            if let Ok(root) = crate::vfs::resolve("/") {
                crate::sched::set_cwd(root);
                crate::sched::set_cwd_path(alloc::string::String::from("/"));
            }
            0
        }
        Err(e) => err_of(e),
    }
}

/// `eventfd(initval, flags)` - a counter a process can wait on.
///
/// One thread writes a number to it, another's `poll(2)` wakes: that is the
/// entire contract, and it is what a program with a worker uses instead of a
/// pipe.
pub fn handle_eventfd(args: [usize; ARG_COUNT]) -> isize {
    let flags = args[1];
    // `eventfd2`'s three flags are `EFD_SEMAPHORE`, `EFD_CLOEXEC` (`== O_CLOEXEC`)
    // and `EFD_NONBLOCK` (`== O_NONBLOCK`). Any other bit is `EINVAL`, refused
    // before anything else - the way Linux checks the flag word first. Silently
    // accepting an unknown bit and then ignoring it would tell the caller it got
    // the descriptor it asked for when it did not (the same §4.2 shape `signalfd`
    // had before its flag word was validated).
    if flags & !(EFD_SEMAPHORE | EFD_NONBLOCK | O_CLOEXEC) != 0 {
        return err::EINVAL;
    }
    let nonblocking = flags & EFD_NONBLOCK != 0;
    // `EFD_SEMAPHORE` is **served**, and it changes the node rather than the
    // door: a read takes one instead of the whole counter, and a write that
    // would pass the ceiling is `EAGAIN` rather than saturating. Measured whole
    // on 7.3.4 (the sem.c/sem2.c probes, `docs/notes/` §6.176).
    let semaphore = flags & EFD_SEMAPHORE != 0;
    let fd = match crate::vfs::open_inode(crate::vfs::eventfd::EventFd::with_semaphore(
        next_anon_ino(),
        args[0] as u32 as u64,
        nonblocking,
        semaphore,
    )) {
        Ok(fd) => fd,
        Err(e) => return err_of(e),
    };
    if flags & O_CLOEXEC != 0 {
        // `EFD_CLOEXEC` is not cosmetic: without it the descriptor leaks across
        // `exec`, the same leak `SFD_CLOEXEC` closed.
        let _ = crate::sched::current_fds().fd_flags_set(fd, crate::vfs::file::FD_CLOEXEC);
    }
    if nonblocking && let Ok(file) = crate::sched::current_fds().clone_at(fd) {
        file.set_status(crate::vfs::file::O_NONBLOCK);
    }
    fd as isize
}

/// `memfd_create(name, flags)` - an anonymous shared buffer, as a descriptor.
///
/// The buffer is a `Memfd` inode that owns its pages, so a `wl_shm` pool can
/// be built here, mapped, drawn into, and handed to a compositor over
/// `SCM_RIGHTS` with the mapping still shared. The name is cosmetic (it only
/// ever reaches `/proc`); a slash in it is `EINVAL`, as Linux's `mfd_validate_name`
/// answers, and `MFD_CLOEXEC` marks the descriptor close-on-exec like
/// `open(O_CLOEXEC)`.
#[cfg(target_os = "none")]
pub fn handle_memfd_create(args: [usize; ARG_COUNT], from_user: bool) -> isize {
    const NAME_MAX: usize = 255;
    // The `MFD_*` vocabulary, measured on a current host: `MFD_CLOEXEC`/
    // `MFD_ALLOW_SEALING` are honoured here, `MFD_HUGETLB` and its size bits
    // (`MFD_HUGE_MASK << MFD_HUGE_SHIFT`) are real Linux flags, and a bit
    // outside that set - or a size bit without `MFD_HUGETLB` beside it - is
    // `EINVAL`. This kernel has no hugepage backing, so `MFD_HUGETLB` is
    // refused with `EOPNOTSUPP` rather than quietly returning an ordinary memfd
    // the caller believes is huge-backed: a success that promises pages this
    // machine cannot hand over is exactly the §4.2 lie the flag audit removes.
    const MFD_HUGETLB: usize = 0o004;
    const MFD_HUGE_SHIFT: usize = 26;
    const MFD_HUGE_MASK: usize = 0x3f;
    const MFD_HUGE_BITS: usize = MFD_HUGE_MASK << MFD_HUGE_SHIFT;
    const MFD_KNOWN: usize = crate::vfs::memfd::MFD_CLOEXEC
        | crate::vfs::memfd::MFD_ALLOW_SEALING
        | MFD_HUGETLB
        | MFD_HUGE_BITS;
    let flags = args[1];
    if flags & !MFD_KNOWN != 0 || (flags & MFD_HUGE_BITS != 0 && flags & MFD_HUGETLB == 0) {
        return err::EINVAL;
    }
    if flags & MFD_HUGETLB != 0 {
        return err::EOPNOTSUPP;
    }
    let name = match crate::syscall::cstr_arg(args[0], from_user) {
        Ok(name) => name,
        Err(e) => return e,
    };
    if name.len() >= NAME_MAX || name.as_bytes().contains(&b'/') {
        return err::EINVAL;
    }
    let fd = match crate::vfs::open_inode(crate::vfs::memfd::Memfd::new(next_anon_ino(), flags)) {
        Ok(fd) => fd,
        Err(e) => return err_of(e),
    };
    // The name is not only validated, it is kept - as Linux keeps it, in the
    // one spelling both of the readers of it expect: `readlink
    // /proc/self/fd/<n>` and the last column of `/proc/<pid>/maps` each answer
    // `/memfd:<name> (deleted)` on Linux, the `(deleted)` because a memfd has
    // no name in any directory to be found under. Measured on Linux 7.2.7,
    // including the empty name (`memfd_create("", 0)` reports `/memfd:
    // (deleted)`); this used to discard the name, which left a `wl_shm` pool's
    // mapping with a blank column where a compositor's log would say which
    // buffer it was.
    if let Ok(file) = crate::sched::current_fds().clone_at(fd) {
        file.set_label(alloc::format!("/memfd:{name} (deleted)"));
    }
    if flags & crate::vfs::memfd::MFD_CLOEXEC != 0 {
        let _ = crate::sched::current_fds().fd_flags_set(fd, crate::vfs::file::FD_CLOEXEC);
    }
    fd as isize
}

/// `signalfd(fd, mask, flags)` - signals as a descriptor.
///
/// The mask is read, converted from the wire's `sigset_t` (signal *n* in bit
/// *n-1*) into the kernel's own spelling, and kept: the descriptor reports the
/// signals that are both blocked by the reading task and named there, which is
/// `signalfd(2)`'s contract and the whole reason a compositor's `SIGTERM` can
/// be noticed at all.
///
/// `flags` sits in the fourth slot of the `signalfd4` ABI musl makes; the
/// plain number routes a zero here, because the original spelling has no
/// flags at all - reading `args[2]` for it would take the mask *size* for a
/// flag word and drop the caller's nonblock silently.
pub fn handle_signalfd(args: [usize; ARG_COUNT], flags: usize, from_user: bool) -> isize {
    const SFD_NONBLOCK: usize = 0x800;
    const SFD_CLOEXEC: usize = 0x80000;
    if flags & !(SFD_NONBLOCK | SFD_CLOEXEC) != 0 {
        // `signalfd4` has only these two bits. A word with anything else set is
        // refused rather than silently accepted - the same shape `timerfd` and
        // the other `*_create(2)` calls give, and the honest answer for a caller
        // that asked for a flag this descriptor has no meaning for.
        return err::EINVAL;
    }
    if !crate::syscall::buffer_ok(args[1], 8, false, from_user) {
        return err::EFAULT;
    }
    let wire = unsafe { (args[1] as *const u64).read_unaligned() };
    let mask = crate::sched::signal::from_wire(wire);
    let nonblock = flags & SFD_NONBLOCK != 0;
    let fd = match crate::vfs::open_inode(crate::vfs::signalfd::SignalFd::new(
        next_anon_ino(),
        mask,
        nonblock,
    )) {
        Ok(fd) => fd,
        Err(e) => return err_of(e),
    };
    if flags & SFD_CLOEXEC != 0 {
        // `SFD_CLOEXEC` is not cosmetic: without it the descriptor leaks across
        // `exec`, which is exactly what a compositor that installs a signalfd
        // and then runs a helper would not want.
        let _ = crate::sched::current_fds().fd_flags_set(fd, crate::vfs::file::FD_CLOEXEC);
    }
    if nonblock && let Ok(file) = crate::sched::current_fds().clone_at(fd) {
        file.set_status(crate::vfs::file::O_NONBLOCK);
    }
    fd as isize
}

/// A number for a descriptor that has no name to be numbered by.
///
/// One counter for the kernel's unnamed nodes, and it lives in the vfs layer
/// because a pipe needs one too: `readlink /proc/self/fd/<n>` has to answer
/// `pipe:[N]`, and every pipe used to report inode 0 - so two plumbers in one
/// process were indistinguishable to a tool that pairs a pipe's ends by inode.
///
/// The next inode number for a node with no filesystem behind it: an eventfd, a
/// memfd, and the unnamed object a `MAP_SHARED|MAP_ANONYMOUS` mapping is. One
/// counter for all three, because the number's only job is to be distinct from
/// every other anonymous node's - `fstat` reports it and the DRM identity table
/// keys on it.
pub fn next_anon_ino() -> crate::vfs::Ino {
    crate::vfs::next_anon_ino()
}

/// `chroot(path)` - make `path` the calling task's root, not the machine's.
///
/// Linux's `chroot` re-homes the process, not the namespace: the root it moves is
/// the caller's own view, and a `..` at that root stays there. `switch_root` uses
/// this and still works unchanged because it is pid 1 - every process that comes
/// after inherits the new root on `fork`, so the whole userspace tree sees it
/// without the machine root ever moving. The kernel keeps the caller's cwd inside
/// the new root as a convenience (Linux leaves `cwd` alone; a process with a stale
/// cwd outside the root can still walk back to it - `t-chroot` pins that this
/// implementation is the confined case, and a named divergence that it does not
/// mimic Linux's unconfined one).
pub fn handle_chroot(args: [usize; ARG_COUNT], cwd: &Arc<dyn Inode>) -> isize {
    // `CAP_SYS_CHROOT` first, as Linux asks it - before the path is even
    // looked at (a root-less caller answers `EPERM` whatever the path names).
    if !crate::sched::current_credentials().has_effective(crate::cred::CAP_SYS_CHROOT) {
        return err::EPERM;
    }
    let path = match cstr_arg(args[0], true) {
        Ok(p) => p,
        Err(e) => return e,
    };
    match crate::vfs::mount::chroot_target(&path, cwd) {
        Ok(inode) => {
            crate::sched::set_root(inode.clone());
            crate::sched::set_cwd(inode);
            crate::sched::set_cwd_path(alloc::string::String::from("/"));
            0
        }
        Err(e) => err_of(e),
    }
}

/// `fcntl(fd, cmd, arg)` - descriptor flags are stored, the rest is a stub.
///
/// `F_GETFD`/`F_SETFD` round-trip through the fd table: startup code probes
/// them and reads back what it wrote. `F_GETFL` answers the description's open
/// word - the access mode it was made under, OR'd with the flags it carries -
/// and `F_SETFL` replaces only the bits Linux lets a caller change, so the
/// mode survives it. A command Linux has no meaning for answers `EINVAL`, not
/// success.
///
/// `F_GETLK`/`F_SETLK`/`F_SETLKW` are permissive stubs: this kernel has one
/// user and, in practice, one locker at a time, so every lock is granted and
/// every unlock is a no-op. `apk` and other tools that use `fcntl` record
/// locking need these to succeed rather than return `EINVAL`.
pub fn fcntl(args: [usize; ARG_COUNT]) -> isize {
    let (fd, cmd, arg) = (args[0] as i32, args[1], args[2]);
    match cmd {
        // `dup` with a floor rather than a free-for-all: the new descriptor is
        // the lowest free one at or above `arg`. A shell's redirection is built
        // on this - busybox moves stdout out of the way with
        // `fcntl(1, F_DUPFD, 10)` before pointing fd 1 at a file, so that the
        // descriptors it is about to reuse cannot collide with the saved copy.
        F_DUPFD => {
            let file = match crate::sched::current_fds().clone_at(fd) {
                Ok(file) => file,
                Err(e) => return err_of(e),
            };
            let fds = crate::sched::current_fds();
            match fds.install_at_least(file, arg as i32) {
                Ok(new) => new as isize,
                Err(e) => err_of(e),
            }
        }
        // The CLOEXEC-marked twin of `F_DUPFD`: the same copy with the new
        // descriptor flagged for the exec, which is what a modern libc asks
        // for by default (`musl` reaches for it on every pipe-protected
        // spawn). EINVAL for a negative floor, the same rule F_DUPFD has.
        F_DUPFD_CLOEXEC => {
            if (arg as isize) < 0 {
                return err::EINVAL;
            }
            let file = match crate::sched::current_fds().clone_at(fd) {
                Ok(file) => file,
                Err(e) => return err_of(e),
            };
            let fds = crate::sched::current_fds();
            match fds.install_at_least(file, arg as i32) {
                Ok(new) => {
                    let _ = fds.fd_flags_set(new, FD_CLOEXEC);
                    new as isize
                }
                Err(e) => err_of(e),
            }
        }
        F_GETFD => match crate::sched::current_fds().fd_flags_get(fd) {
            Ok(flags) => flags as isize,
            Err(e) => err_of(e),
        },
        // POSIX stores the descriptor's flag word; Linux's `set_close_on_exec`
        // reads `arg & FD_CLOEXEC`, so a word with other bits in it is *masked*
        // to the one bit it names and succeeds. Measured on a current host
        // through the raw syscall: `F_SETFD(1, 0xFFFFFFFF)` answers 0 and
        // `F_GETFD` then reads 1, while `F_SETFD(1, 0xFFFFFFFE)` answers 0 and
        // clears it. This arm answered `EINVAL` for such a word until migration
        // batch 11, which is a shape a caller that builds the word from a
        // variable cannot recover from the way the ABI's answer lets it -
        // `t-fcntl` pins both halves now.
        F_SETFD => match crate::sched::current_fds().fd_flags_set(fd, (arg as u32) & FD_CLOEXEC) {
            Ok(()) => 0,
            Err(e) => err_of(e),
        },
        // `F_GETFL` reports the description's open word: the access mode it was
        // made under, OR'd with the status flags it carries. The flags are
        // where `O_NONBLOCK` lives, which a DNS resolver reads back to know how
        // its sockets will behave, and the mode is the half glibc's streams ask
        // for (`F_GETFL & O_ACCMODE`) to learn which way one is open. Measured
        // on a current host: an `O_WRONLY` descriptor answers `1`, a pipe's
        // write end answers `1` where its read end answers `0`, and a socket
        // answers `2` - the word belongs to the description, not to the file.
        F_GETFL => match crate::sched::current_fds().clone_at(fd) {
            Ok(file) => file.open_flags() as isize,
            Err(e) => err_of(e),
        },
        F_SETFL => match crate::sched::current_fds().clone_at(fd) {
            Ok(file) => {
                // An `O_PATH` descriptor takes no `F_SETFL`: it does not open the
                // file, so there is no status word to change. Measured raw on
                // Linux 7.3.4 (the t.c probe): `F_GETFD`, `F_GETFL`,
                // `F_SETFD` and `F_DUPFD*` are **served** on one, and `F_SETFL`,
                // the lock family and `F_GETOWN`/`F_SETOWN` all answer `EBADF`.
                if file.is_path_only() {
                    return err::EBADF;
                }
                // Linux's `setfl` guards the one edge that can *add* O_NOATIME:
                // a fresh 0->1 set by a caller that is neither the file's owner
                // nor holds CAP_FOWNER is EPERM, and the refusal stores none of
                // the word (a combined `O_NOATIME|O_NONBLOCK` leaves neither
                // bit). Re-affirming an already-set bit (1->1) and clearing it
                // (1->0) are both served. Measured on Linux 7.2.14
                // (the r.c/t.c/u.c probes); the open's own guard above
                // asks the same ownership question before any read. The edge is
                // a pure host-tested function so this bare-metal door cannot
                // drift from what the pin checks.
                if crate::vfs::file::setfl_fresh_noatime(arg as u32, file.open_flags()) {
                    let inode = file.inode();
                    if inode.owner().0 != crate::sched::current_fs_owner().0
                        && !crate::sched::current_credentials().capable(crate::cred::CAP_FOWNER)
                    {
                        return err::EPERM;
                    }
                }
                // Only the bits Linux lets a caller change are replaced - the
                // access mode is not one of them, which is why a caller that
                // asks for `O_NONBLOCK` alone does not lose it (`File::set_status`
                // carries the measurement).
                file.set_status(arg as u32);
                // The one stored flag with teeth is O_NONBLOCK, and on a pipe
                // the behaviour lives in the inode: sync the bit, so a
                // `fcntl(F_SETFL, O_NONBLOCK)` on a plain pipe() reads and
                // writes exactly as one born through `pipe2(O_NONBLOCK)`
                // would. An eventfd keeps its own copy for the same reason -
                // its reader blocks on an empty counter, and a caller that
                // flips the flag after the fact expects the flip to bite.
                sync_nonblocking(&file, arg as u32);
                0
            }
            Err(e) => err_of(e),
        },
        // POSIX record locking, and its open-file-description twin. The range
        // math, the conflict rule and the split-on-relock all live in
        // `vfs::locks`, host-tested; this resolves the caller's `struct flock`
        // against the descriptor's file and applies it. `F_SETLK` refuses a
        // blocked request with `EAGAIN`; `F_SETLKW` would block, and - since
        // there is no wake-on-unlock yet - it records the grant instead of
        // spinning, so a blocking caller never hangs. The `F_OFD_*` commands
        // are the same call with the open file description as the owner.
        F_GETLK | F_SETLK | F_SETLKW | F_OFD_GETLK | F_OFD_SETLK | F_OFD_SETLKW => {
            // One refusal covers all six, because they are one arm: an `O_PATH`
            // descriptor takes no lock command at all - measured raw on Linux
            // 7.3.4 (the t.c probe: `F_SETLK`/`F_GETLK`/
            // `F_OFD_SETLK` on one are each `EBADF`). The check sits here rather
            // than in `record_lock` so the door's own answer stays the table's.
            match crate::sched::current_fds().clone_at(fd) {
                Ok(file) if file.is_path_only() => err::EBADF,
                Ok(_) => record_lock(fd, cmd, arg),
                Err(e) => err_of(e),
            }
        }
        // memfd sealing: only a memfd has a seal state, and only under
        // `MFD_ALLOW_SEALING` can it be added to. The commands are the
        // `F_ADD_SEALS`/`F_GET_SEALS` a wl_shm pool uses to freeze its size.
        #[cfg(target_os = "none")]
        crate::vfs::memfd::F_ADD_SEALS => match crate::sched::current_fds().clone_at(fd) {
            Ok(file) => match file.inode().as_memfd() {
                Some(m) => match m.add_seals(arg as u32) {
                    Ok(()) => 0,
                    Err(e) => err_of(e),
                },
                None => err::EINVAL,
            },
            Err(e) => err_of(e),
        },
        #[cfg(target_os = "none")]
        crate::vfs::memfd::F_GET_SEALS => match crate::sched::current_fds().clone_at(fd) {
            Ok(file) => match file.inode().as_memfd() {
                Some(m) => m.seals() as isize,
                None => err::EINVAL,
            },
            Err(e) => err_of(e),
        },
        // `F_GETOWN`/`F_SETOWN`: the `SIGIO` recipient a description carries.
        // The state is the description's own (`File::f_owner`), so a `dup`
        // shares it and a second `open` does not - measured, and the reason the
        // field exists at all rather than a per-process slot.
        //
        // `F_SETOWN` validates the **target**, and the two shapes are one rule
        // with one errno: measured on Linux 7.3.4
        // (the gaps2.c probe), `99999` and `-99999` both answer
        // `ESRCH`, so the existence check runs whichever sign the caller used.
        // What is *stored* is what `F_GETOWN` reports rather than the argument:
        // a negative group target and the `0`/`-1` spellings all read back 0
        // (set to `-getpgrp()`, `0` or `-1`, `F_GETOWN` answered 0 on that
        // host), so storing the argument would make `F_GETOWN` name a group by
        // its number - a target no delivery door here could reach.
        //
        // An `O_PATH` descriptor is `EBADF` from both, like the lock family
        // beside them: measured in the same run, and it is the same question
        // ("is there an open file behind this description").
        F_GETOWN => match crate::sched::current_fds().clone_at(fd) {
            Ok(file) if file.is_path_only() => err::EBADF,
            Ok(file) => file.f_owner() as isize,
            Err(e) => err_of(e),
        },
        F_SETOWN => match crate::sched::current_fds().clone_at(fd) {
            Ok(file) if file.is_path_only() => err::EBADF,
            Ok(file) => {
                // A positive number names a process, a negative one a group;
                // both are `u32` magnitudes for the existence question, and the
                // kernel's pid namespace is where they are resolved - the same
                // `pid_task` the pid-taking doors use (`docs/notes/` §6.91).
                let target = arg as i32;
                if target != 0 && target != -1 {
                    let number = target.unsigned_abs();
                    if super::super::proc::pid_task(number.min(i32::MAX as u32) as isize).is_none()
                    {
                        return err::ESRCH;
                    }
                }
                file.set_f_owner(target);
                0
            }
            Err(e) => err_of(e),
        },
        // `F_GETPIPE_SZ`/`F_SETPIPE_SZ`: a pipe's buffer ceiling. Measured on
        // Linux 7.3.4 (the gaps2.c probe): a regular file, an
        // `O_PATH` descriptor and anything that is not a pipe answer `EBADF`
        // (not `EINVAL`), and the pair is `1032`/`1031` - Linux-specific block.
        F_GETPIPE_SZ => match crate::sched::current_fds().clone_at(fd) {
            Ok(file) => match file.inode().as_pipe() {
                Some(pipe) => pipe.capacity() as isize,
                None => err::EBADF,
            },
            Err(e) => err_of(e),
        },
        F_SETPIPE_SZ => match crate::sched::current_fds().clone_at(fd) {
            Ok(file) => match file.inode().as_pipe() {
                // The three answers are the capacity setter's own (see
                // `PipeEnd::set_capacity`): the new size, `EPERM` past
                // `pipe-max-size` without `CAP_SYS_RESOURCE`, and **`EBUSY`**
                // when the request is below what the pipe already holds -
                // measured, a pipe buffering 32768 bytes refuses a shrink to
                // 4096 with `EBUSY` and keeps its old capacity
                // (the shrink.c probe).
                Some(pipe) => match pipe.set_capacity(arg) {
                    Ok(now) => now as isize,
                    Err(e) => err_of(e),
                },
                None => err::EBADF,
            },
            Err(e) => err_of(e),
        },
        _ => err::EINVAL,
    }
}

/// The `struct flock` byte offsets on x86_64: `l_type` (i16) and `l_whence`
/// (i16) share the first word, then `l_start`, `l_len` (i64 each) and `l_pid`
/// (i32) follow at the ABI's padding. The struct is 32 bytes.
mod flock_off {
    pub const TYPE: usize = 0;
    pub const WHENCE: usize = 2;
    pub const START: usize = 8;
    pub const LEN: usize = 16;
    pub const PID: usize = 24;
    pub const BYTES: usize = 32;
}

/// Take or drop a lock in `class` over `[lo, hi)`, the one path `F_SETLK`,
/// `F_SETLKW` and `flock(2)` share. `block` false refuses a conflict with
/// `EAGAIN`; `block` true parks until the range frees, the caller acquires it,
/// or a signal interrupts with `EINTR` (`set_or_arm` takes the lock or registers
/// a waiter atomically, and `block_until_nanos` re-checks the condition under
/// the scheduler's own lock before parking, so a release is never missed). A
/// `kind` of `None` is an unlock.
///
/// The arguments are the lock request itself - device, inode, owner, pid,
/// class, kind and the byte range - which the two callers below already hold
/// as separate values, plus `block`, which is the one thing `F_SETLKW` adds
/// to `F_SETLK`, and `ofd`, which records whether an `F_OFD_*` request is what
/// is being taken.
#[allow(clippy::too_many_arguments)]
#[cfg(target_os = "none")]
fn lock_take(
    dev: u64,
    ino: u64,
    owner: u64,
    pid: u32,
    class: crate::vfs::locks::LockClass,
    kind: Option<crate::vfs::locks::LockKind>,
    lo: i64,
    hi: i64,
    block: bool,
    ofd: bool,
) -> isize {
    use crate::vfs::locks;
    if !block {
        return match locks::set(dev, ino, owner, pid, class, kind, lo, hi, ofd) {
            Ok(()) => 0,
            // A conflicting holder is "try again later"; a full machine table
            // is Linux's own `ENOLCK`, and it is not a condition a blocking
            // caller could wait out, so the two are separate answers.
            Err(locks::SetError::Conflict(_)) => err::EAGAIN,
            Err(locks::SetError::NoSpace) => err::ENOLCK,
        };
    }
    let me = crate::sched::current().0;
    loop {
        match locks::set_or_arm(dev, ino, owner, pid, class, me, kind, lo, hi, ofd) {
            locks::ArmOutcome::Acquired => {
                locks::disarm(me);
                return 0;
            }
            // The table is full: no lock will appear to wake this caller, so
            // parking would be a sleep nothing ends.
            locks::ArmOutcome::NoSpace => {
                locks::disarm(me);
                return err::ENOLCK;
            }
            locks::ArmOutcome::Blocked => {}
        }
        match crate::sched::block_until_nanos(
            || locks::is_free(dev, ino, owner, class, kind, lo, hi),
            u64::MAX,
        ) {
            crate::sched::WaitEnd::Condition => continue,
            crate::sched::WaitEnd::Interrupted => {
                locks::disarm(me);
                return err::EINTR;
            }
            crate::sched::WaitEnd::Deadline => unreachable!("no timeout"),
        }
    }
}

/// What `F_GETLK` reports as `l_pid` for a lock held by task `owner`: the
/// holder's number **where the caller stands**, or 0 when it has none there.
///
/// The rule every pid-crossing call in this kernel follows, and Linux's
/// `locks_translate_pid` asking `pid_nr_ns(holder, reader's namespace)` for
/// exactly it. All three cases measured on the host
/// (`docs/notes/probes/probe_getlk.c`; `docs/notes/` §6.3):
///
/// * a reader in the holder's namespace is handed the holder's number there - a
///   task inside a namespace reading the init's lock sees `1`, not the init's
///   machine slot;
/// * a reader *outside* it is handed the holder's number out there;
/// * a reader whose namespace has no number for the holder at all is handed
///   **0**, which is what `pid_nr_ns` answers for a task it cannot see - the
///   holder is outside the reader's namespace, so there is no number to give.
///
/// The lock table stores a task id as the owner, and this is the one place that
/// becomes a pid the caller can act on - which is what the field is for: a
/// program gets `l_pid` to know *which* process is in its way.
fn holder_pid_in(owner: u64) -> i32 {
    crate::sched::pid_number_of(crate::sched::TaskId(owner as usize)).map_or(0, |n| n as i32)
}

/// One `fcntl` locking command against `fd`: `F_GETLK` reports the first
/// conflicting lock, `F_SETLK`/`F_SETLKW` take or drop one, and the `F_OFD_*`
/// trio is the same with the open file description as the owner rather than the
/// thread group. `arg` is a user `struct flock *`; for the `SET` commands the
/// fields are read, and a conflict is the holder's pid (returned as `EAGAIN`).
#[cfg(target_os = "none")]
fn record_lock(fd: i32, cmd: usize, arg: usize) -> isize {
    use crate::vfs::locks::{self, F_RDLCK, F_WRLCK, LockClass};
    let file = match crate::sched::current_fds().clone_at(fd) {
        Ok(file) => file,
        Err(e) => return err_of(e),
    };
    if arg == 0
        || !crate::syscall::buffer_ok(
            arg,
            flock_off::BYTES,
            matches!(cmd, abi::F_GETLK | abi::F_OFD_GETLK),
            true,
        )
    {
        return err::EFAULT;
    }
    let read_i16 = |off: usize| unsafe { ((arg + off) as *const i16).read_unaligned() };
    let read_i64 = |off: usize| unsafe { ((arg + off) as *const i64).read_unaligned() };
    let l_type = read_i16(flock_off::TYPE);
    let l_whence = read_i16(flock_off::WHENCE);
    let l_start = read_i64(flock_off::START);
    let l_len = read_i64(flock_off::LEN);

    let meta = file.metadata();
    let inode = file.inode();
    let dev = crate::vfs::mount::fs_id_of_inode(&inode);
    let ino = meta.ino;
    let size = meta.size as i64;
    // A POSIX record lock is the *process's*: one thread group's second request
    // on a range it already holds replaces the first rather than deadlocking on
    // it, and `pid` (the same value here) is what `F_GETLK` reports as `l_pid`.
    // An `F_OFD_*` request is the third ownership model: the same record class
    // and conflict domain, but owned by the open file description like a
    // `flock`, so its `owner` is the description's identity and no pid can name
    // it - `F_OFD_GETLK` hands back `-1` for exactly that reason.
    let ofd = matches!(cmd, abi::F_OFD_GETLK | abi::F_OFD_SETLK | abi::F_OFD_SETLKW);
    let owner = if ofd {
        file.ofd()
    } else {
        crate::sched::current_tgid().0 as u64
    };
    let pid = crate::sched::current_tgid().0 as u32;

    let (lo, hi) = match locks::resolve_range(l_whence, l_start, l_len, size, file.pos() as i64) {
        Some(r) => r,
        None => return err::EINVAL,
    };

    match cmd {
        abi::F_GETLK | abi::F_OFD_GETLK => {
            // Ask as the requested kind; a lock the caller would take is
            // reported back with the holder's kind, range and pid, or cleared
            // to `F_UNLCK` when nothing is in the way.
            let kind = if l_type == F_WRLCK {
                locks::LockKind::Write
            } else {
                locks::LockKind::Read
            };
            let write_i16 =
                |off: usize, v: i16| unsafe { ((arg + off) as *mut i16).write_unaligned(v) };
            let write_i64 =
                |off: usize, v: i64| unsafe { ((arg + off) as *mut i64).write_unaligned(v) };
            match locks::query(dev, ino, owner, LockClass::Record, kind, lo, hi) {
                Some(held) => {
                    write_i16(
                        flock_off::TYPE,
                        match held.kind {
                            locks::LockKind::Write => F_WRLCK,
                            locks::LockKind::Read => F_RDLCK,
                        },
                    );
                    write_i64(flock_off::START, held.start);
                    write_i64(
                        flock_off::LEN,
                        if held.end == locks::INF {
                            0
                        } else {
                            held.end - held.start
                        },
                    );
                    // An OFD holder has no process to name, so Linux answers
                    // `-1` before it ever translates a pid - measured on the
                    // host (`docs/notes/probes/probe_ofd.c`, case B).
                    let reported = if held.ofd {
                        -1
                    } else {
                        holder_pid_in(held.owner)
                    };
                    unsafe { ((arg + flock_off::PID) as *mut i32).write_unaligned(reported) };
                }
                None => write_i16(flock_off::TYPE, 2), // F_UNLCK
            }
            0
        }
        F_SETLK | F_SETLKW | abi::F_OFD_SETLK | abi::F_OFD_SETLKW => {
            // An `F_UNLCK` drops the range, the others take it; `F_SETLK` is
            // the non-blocking spelling and `F_SETLKW` waits for the range. The
            // `OFD` pair is the same call with the description as owner.
            let kind = match l_type {
                F_RDLCK => Some(locks::LockKind::Read),
                F_WRLCK => Some(locks::LockKind::Write),
                2 => None, // F_UNLCK
                _ => return err::EINVAL,
            };
            lock_take(
                dev,
                ino,
                owner,
                pid,
                LockClass::Record,
                kind,
                lo,
                hi,
                matches!(cmd, abi::F_SETLKW | abi::F_OFD_SETLKW),
                ofd,
            )
        }
        _ => err::EINVAL,
    }
}

#[cfg(not(target_os = "none"))]
fn record_lock(_fd: i32, _cmd: usize, _arg: usize) -> isize {
    err::EINVAL
}

// The `struct pollfd` layout (its size, where `events` and `revents` sit)
// and the event bits live in `abi`, where the host tests pin the byte
// offsets against the x86_64 ABI.

/// Wait for any of `nfds` descriptors to be ready.
///
/// This is the call a real shell is built on: `ash` polls stdin with an
/// infinite timeout and reads what the poll says arrived. A `poll` that always
/// answers "nothing, and stop asking" is not a slow `poll`, it is a shell that
/// decides its terminal hung up and exits at the first prompt - which is
/// exactly what happened before this existed.
///
/// Readiness comes from the node itself, since only it knows: a pipe is
/// readable while it holds data, and the loss of its writer is the hang-up
/// beside that rather than a way of *being* readable - the distinction Linux's
/// `pipe_poll` draws, and the one a waiter that "ends on hang-up or nothing"
/// depends on. Waiting is done through the node's own wakeup list, so the
/// arrival that ends the wait is the same arrival that would have ended a
/// blocking read.
///
/// `poll` and `ppoll` are the same wait in different clocks, and the difference
/// is not cosmetic: `poll`'s timeout is a millisecond count and a negative one
/// means "forever", while `ppoll`'s is a `struct timespec *` and a null one
/// means the same. Read a pointer as a count and the wait is measured in
/// centuries - which is exactly the hang this split fixes, because `ppoll` is
/// the call rustix makes and therefore the call every Rust program here makes.
pub fn poll(args: [usize; ARG_COUNT]) -> isize {
    let timeout_ms = args[2] as i64;
    let deadline = (timeout_ms >= 0).then(|| deadline_in_ns(timeout_ms as u64));
    poll_wait(args, deadline)
}

/// The temporary signal mask a `pwait`-family call names, or `None` when the
/// pointer is null. `sigmask` is a wire `sigset_t` (eight bytes on both
/// machines); `sigsetsize` is checked only when a mask is named, which is
/// Linux's `set_user_sigmask` shape and lets a caller with no mask pass zero.
fn wait_sigmask(
    sigmask: usize,
    sigsetsize: usize,
    from_user: bool,
) -> Result<Option<crate::sched::signal::Pending>, isize> {
    if sigmask == 0 {
        return Ok(None);
    }
    if sigsetsize != 8 {
        return Err(err::EINVAL);
    }
    if !buffer_ok(sigmask, 8, false, from_user) {
        return Err(err::EFAULT);
    }
    let wire = unsafe { (sigmask as *const u64).read_unaligned() };
    Ok(Some(crate::sched::signal::from_wire(wire)))
}

/// Run a wait under a temporary signal mask, for the `ppoll`/`epoll_pwait`/
/// `rt_sigsuspend` family. The caller passes whether its wait ended on a
/// deliverable signal (`EINTR`): that path leaves the mask installed for the
/// syscall gate, whose signal delivery restores the saved mask through the
/// handler frame (and whose trailing `restore_temporary_blocked` cleans up if
/// no handler ran); every ordinary return restores it here.
fn with_wait_mask(
    mask: Option<crate::sched::signal::Pending>,
    wait: impl FnOnce() -> isize,
) -> isize {
    if let Some(mask) = mask {
        crate::sched::set_temporary_blocked(mask);
        let ret = wait();
        if ret != err::EINTR {
            crate::sched::restore_temporary_blocked();
        }
        ret
    } else {
        wait()
    }
}

/// `ppoll(fds, nfds, timeout, sigmask, sigsetsize)`.
///
/// The signal mask is a temporary replacement for the caller's blocked set
/// for the duration of the wait, as Linux's `set_user_sigmask` does; a signal
/// it unblocks ends the wait with `EINTR` and runs its handler before the
/// syscall returns, with the original mask restored afterwards.
pub fn ppoll(args: [usize; ARG_COUNT], from_user: bool) -> isize {
    let mask = match wait_sigmask(args[3], args[4], from_user) {
        Ok(mask) => mask,
        Err(e) => return e,
    };
    let deadline = match ppoll_deadline(args[2], from_user) {
        Ok(deadline) => deadline,
        Err(e) => return e,
    };
    with_wait_mask(mask, || poll_wait(args, deadline))
}

/// The instant a `ppoll` timeout names. `Ok(None)` is "wait forever", which is
/// what a null pointer asks for.
fn ppoll_deadline(tsp: usize, from_user: bool) -> Result<Option<u64>, isize> {
    if tsp == 0 {
        return Ok(None);
    }
    if !buffer_ok(tsp, 16, false, from_user) {
        return Err(err::EFAULT);
    }
    let (sec, nsec) = unsafe {
        let at = |offset: usize| (tsp + offset) as *const i64;
        (at(0).read_unaligned(), at(8).read_unaligned())
    };
    // The `tv_nsec < 1s` check and the round-*up* to milliseconds are the
    // man page's contract, spelled in `abi`: a caller that asked for one
    // nanosecond must not get a zero-millisecond wait. The deadline further
    // out than the tick count can name saturates rather than wrapping into
    // the past - Linux clamps the same way.
    let ms = abi::ppoll_ms(sec, nsec)?;
    Ok(Some(deadline_in_ns(ms)))
}

/// `ms` from now, in nanoseconds of the clock the wait parks against.
///
/// A timeout is a duration, and this is the one conversion it takes: the
/// deadline the caller named and the instant the park compares against have to
/// be readings of *one* clock. Building them from the tick counter instead put
/// every wait one masked window apart from its own expiry check, which is the
/// self-locking spin the aarch64 sweep froze in (2026-10-24, `docs/notes/`
/// §6.23).
fn deadline_in_ns(ms: u64) -> u64 {
    crate::hal::since_boot_nanos().saturating_add(ms.saturating_mul(1_000_000))
}

/// A node kind as a number, for the spin report (the numbers are this file's own
/// vocabulary, not an ABI).
#[cfg(target_os = "none")]
fn node_kind_code(kind: crate::vfs::NodeKind) -> u8 {
    match kind {
        crate::vfs::NodeKind::File => 0,
        crate::vfs::NodeKind::Dir => 1,
        crate::vfs::NodeKind::Symlink => 2,
        crate::vfs::NodeKind::CharDev => 3,
        crate::vfs::NodeKind::BlockDev => 4,
        crate::vfs::NodeKind::Fifo => 5,
        crate::vfs::NodeKind::Socket => 6,
        crate::vfs::NodeKind::Anon { .. } => 7,
    }
}

/// Say one line when a task is told the same descriptor is ready, over and over.
///
/// `poll`'s default readiness is `Ready::ALL` - a node that never blocks is
/// always ready - so a caller that polls such a descriptor and does not consume
/// what it is told is a spin, not a wait: the desktop boot's remaining stall is
/// `openrc-run` polling its own stdin with no timeout while nothing makes progress
/// (`docs/notes/` §7 R.9). The line carries what the distinction needs: the fd,
/// its kind, the events asked for, and the readiness actually reported - an
/// always-ready file reads `read=true`, an unconsumed hang-up reads `hup=true`.
#[cfg(target_os = "none")]
fn note_poll_spin(
    me: crate::sched::policy::TaskId,
    fds: usize,
    nodes: &[Option<PollWatch>],
    nfds: usize,
) {
    use core::sync::atomic::{AtomicBool, AtomicI32, AtomicU16, Ordering};
    static LAST_FD: [AtomicI32; 64] = [const { AtomicI32::new(-2) }; 64];
    static RUN: [AtomicU16; 64] = [const { AtomicU16::new(0) }; 64];
    static SPOKEN: [AtomicBool; 64] = [const { AtomicBool::new(false) }; 64];
    if nfds == 0 || me.0 >= 64 {
        return;
    }
    let fd = unsafe { (fds as *const i32).read_unaligned() };
    let previous = LAST_FD[me.0].load(Ordering::Relaxed);
    if previous != fd {
        LAST_FD[me.0].store(fd, Ordering::Relaxed);
        RUN[me.0].store(1, Ordering::Relaxed);
        return;
    }
    let run = RUN[me.0].fetch_add(1, Ordering::Relaxed) + 1;
    // The run is counted per *first descriptor*, so a caller polling two of them
    // reaches 100 whether or not the first is what keeps answering. The mask
    // below says which one is, and it is computed before this decision so a
    // multi-descriptor wait is reported only when **every** entry it names comes
    // back not-ready - the shape that cannot be an event loop.
    if run != 100 || SPOKEN[me.0].swap(true, Ordering::Relaxed) {
        return;
    }
    let events = unsafe { ((fds + POLLFD_EVENTS) as *const i16).read_unaligned() };
    let (kind, read, write, hup, err, ino, size, fs) =
        match nodes.first().and_then(|watch| watch.as_ref()) {
            Some(watch) => {
                let node = watch.node.as_ref();
                let ready = node.poll_ready_client(watch.ofd);
                let meta = node.metadata();
                (
                    node_kind_code(meta.kind),
                    ready.read,
                    ready.write,
                    node.poll_hup(),
                    node.poll_err(),
                    meta.ino,
                    meta.size,
                    crate::vfs::mount::fs_id_of_inode(&watch.node),
                )
            }
            None => (u8::MAX, false, false, false, false, 0, 0, 0),
        };
    // The descriptor's *identity* is what the reading needs: the kernel's answer
    // ("always ready") is Linux's for a regular file, so which node fd 0 names
    // decides whether the caller's loop is its own bug or a node this tree is
    // serving as the wrong kind (`docs/notes/` §7 R.9).
    // And *who* is spinning: the slot alone can be reused, and the reading that
    // matters is which process polls a file on stdin (`docs/notes/` §7 R.9).
    //
    // `nfds`/`nodes` are carried because `fd` and the node fields are taken from
    // different places - `fd` off the caller's first record, the kind/ino/size off
    // the first *resolved* node - and those two agree only for a one-descriptor
    // poll. A caller that polls several at once (openrc waits with `pipe2`/`poll`
    // beside a `sigprocmask`) could otherwise be read as if the node described were
    // the one `fd` names, which is the difference between "the caller spins on its
    // own stdin" and "the caller spins on a pipe it owns" - and only the first of
    // those is the bug this instrument was built for.
    let exe = crate::sched::current_exe();
    let before = crate::sched::prev_syscall(me.0);
    // **Which descriptor is actually ready**, because the fields above describe
    // only the first one and that is not enough to tell a spin from an event
    // loop. A caller polling two descriptors can be woken by the second every
    // time and be perfectly correct; the same caller woken by the first, with
    // `read=false`, is spinning. Without this line the reading was ambiguous
    // whenever `nfds > 1` - the comment above says so, and the chromium run of
    // 2026-11-17 showed exactly that shape: `fd=12 events=0x1 ... nodes=2`
    // with no way to see which of the two had answered.
    //
    // `ready_mask` is one hex digit per descriptor, `0` for "not ready" and the
    // revents bits otherwise, so `ready=0c` reads as "the second is ready".
    let mut ready_mask: u64 = 0;
    for index in 0..nfds.min(16) {
        let at = fds + index * POLLFD_SIZE;
        let fd = unsafe { (at as *const i32).read_unaligned() };
        let events = unsafe { ((at + POLLFD_EVENTS) as *const i16).read_unaligned() };
        let bits = match nodes.get(index).and_then(|w| w.as_ref()) {
            Some(watch) if fd >= 0 => {
                let ready = watch.node.poll_ready_client(watch.ofd);
                let mut b: u64 = 0;
                if events & POLLIN != 0 && ready.read {
                    b |= POLLIN as u64;
                }
                if events & POLLOUT != 0 && ready.write {
                    b |= POLLOUT as u64;
                }
                if watch.node.poll_hup() {
                    b |= POLLHUP as u64;
                }
                if watch.node.poll_err() {
                    b |= POLLERR as u64;
                }
                b
            }
            _ => 0,
        };
        ready_mask |= (bits & 0xf) << (index * 4);
    }
    // The two positional arguments are **named** rather than left `{}`: this
    // call had three arguments for two `{}`s and the wrong two first, so every
    // line it ever printed read `exe=1 … nodes=/usr/lib/…` - the slot number
    // where the executable belonged and the path where the resolved-node count
    // did. A reader chasing a spin was told the wrong process was spinning and
    // that one descriptor had resolved when the count was never printed at all
    // (the chromium runs of 2026-11-17).
    crate::hal::kernel::print_line(format_args!(
        "mpos: poll spin slot={slot} exe={exe} before={before} fd={fd} events={events:#x} nfds={nfds} nodes={resolved} ready={ready_mask:x} kind={kind} ino={ino} size={size} fs={fs} read={read} write={write} hup={hup} err={err}\n",
        slot = me.0,
        resolved = nodes.iter().filter(|n| n.is_some()).count(),
    ));
}

/// The wait [`poll`] and [`ppoll`] are both made of, with the timeout already
/// turned into the instant it names.
fn poll_wait(args: [usize; ARG_COUNT], deadline: Option<u64>) -> isize {
    let (fds, nfds) = (args[0], args[1]);
    // A wait names no more descriptors than it could ever hold: Linux measures
    // the ceiling as `RLIMIT_NOFILE` and refuses past it with `EINVAL`, and it
    // answers that *before* it looks at the array at all - a second argument
    // one past the limit is `EINVAL` even when the array is an unmapped
    // address (the l7.c probe: unmapped + over the limit ->
    // `EINVAL`, unmapped + within it -> `EFAULT`). The count is the *only*
    // thing this refusal reads, so it is checked before any byte of the
    // caller's memory, which is also why it cannot be spelled as a size.
    if nfds > crate::sched::current_fds().nofile() {
        return err::EINVAL;
    }
    let len = match nfds.checked_mul(POLLFD_SIZE) {
        Some(len) => len,
        None => return err::EINVAL,
    };
    // An `nfds` of zero is a *wait*, not a no-op: Linux's `poll(NULL, 0, ms)`
    // sleeps for the timeout (measured on a current host,
    // the probe_poll0.c probe: `100.1 ms` for a 100 ms timeout) and
    // `ppoll(NULL, 0, NULL)` never returns without a signal. That second shape
    // is not academic - **`pause()` is that call on arm64**, where musl builds it
    // as `ppoll(NULL, 0, NULL, NULL, 0)` (measured: `llvm-objdump` of musl's
    // `pause.lo` for `aarch64-unknown-linux-musl` shows syscall 73 with every
    // argument zero) - so answering zero at once is a `pause()` that returns
    // immediately and a program idling that way spinning.
    //
    // The array is validated one entry at a time, as it is read, never as one
    // range: a range is a *size*, and a size the caller chooses is not how
    // Linux measures this call. Measured on the host: a wait at the descriptor
    // limit with every entry reachable is served (the s.c probe,
    // 524288 entries, 4 MiB of array), while a hole anywhere the wait has to
    // read is `EFAULT` when it reaches it (the l6.c probe). A
    // whole-range check made the first shape impossible above `MAX_IO` (one
    // mebibyte is 131072 entries, a quarter of that host's own limit) - the
    // same defect `epoll_wait` carried until `eaef723`.
    let _ = len;

    let me = crate::sched::current();
    // Ask every node to wake us before the first check: one that becomes ready
    // between the check and the sleep must not be missed. A descriptor the
    // table does not name has no node, and is reported POLLNVAL - counting it
    // is what stops a caller waiting on a closed fd from sleeping forever. A
    // negative fd is not a closed one but a placeholder, and is skipped rather
    // than reported: the check below zero-answers it, so it never counts.
    // Grown entry by entry as they are validated, never sized by the count
    // asked for: a wait that faults at its third entry allocates three slots,
    // and a legal maximum allocates only what the caller's own descriptor
    // ceiling already allows it to hold.
    let mut nodes: Vec<Option<PollWatch>> = Vec::new();
    for index in 0..nfds {
        let at = fds + index * POLLFD_SIZE;
        if !buffer_ok(at, POLLFD_SIZE, true, true) {
            for watch in nodes.iter().flatten() {
                watch.node.poll_unsubscribe(me);
            }
            return err::EFAULT;
        }
        let fd = unsafe { (at as *const i32).read_unaligned() };
        let watch = crate::sched::current_fds()
            .clone_at(fd)
            .ok()
            .map(|file| PollWatch {
                ofd: file.ofd(),
                node: file.inode(),
            });
        if let Some(watch) = &watch {
            watch.node.poll_subscribe_client(watch.ofd, me);
        }
        nodes.push(watch);
    }

    let ready: isize = loop {
        let count = check_ready(fds, &nodes);
        if count > 0 {
            #[cfg(target_os = "none")]
            note_poll_spin(me, fds, &nodes, nfds);
            break count as isize;
        }
        let expired = deadline.is_some_and(|end| crate::hal::since_boot_nanos() >= end);
        if expired {
            break 0;
        }
        // A pending signal ends the wait: this is an *interruptible* wait, and
        // the gate delivers the signal on the way out, where a register file
        // exists to build a handler's frame on. Without this the signal is
        // never seen here at all - the wait runs to its own deadline, and a
        // wait that has none never ends. `ping` is the shape it matters for: a
        // reply ends the wait, and the next request is sent when the wait
        // times out or a signal arrives.
        if crate::sched::has_deliverable_signal() {
            break -1;
        }
        // One *interruptible* park instead of a plain tick sleep. The nodes
        // were asked to wake us above, and the ones that can - pipes, ttys,
        // unix and now network sockets - do; a wake re-runs the readiness
        // query below and ends the park the moment any watched descriptor
        // has something. The clock only bounds the wait for the nodes that
        // have no waker behind them - a netlink uevent socket, a signalfd,
        // an eventfd - whose readiness nobody can announce, so one tick's
        // worth of nanoseconds at a time is what keeps such a wait from
        // sleeping forever (`nlplug-findfs` parks exactly that way, with no
        // timeout). The floor is named on the same clock the deadline is -
        // `since_boot_nanos`, not the tick counter - because a floor one
        // clock apart from the deadline it bounds is how this loop once spun
        // forever with the clock interrupt pinned behind its own mask
        // (`docs/notes/` §6.23). The condition is read-only: it reports, and
        // the loop's own `check_ready` above fills the caller's `revents`
        // once.
        // The clock bounds this wait **only** for descriptors whose readiness
        // arrives with no wake behind it - a `timerfd`, an `eventfd`, a
        // signalfd - because those are the ones nothing can announce. A wait
        // whose every node has a waker is the ordinary `poll` shape: it sleeps
        // until the wake or its own timeout.
        //
        // It used to be floored at one tick unconditionally, which turns an
        // interactive shell's `poll(stdin, -1)` into a 250 Hz timer: `stdin`
        // is a tty with a real waker (`tty::poll_subscribe`), so nothing was
        // being missed - the wait simply could not stay asleep, and a shell
        // that should be idle burnt a core asking a question it had already
        // answered (`docs/notes/03-filesystem.md` §3.43).
        let needs_tick = (0..nfds).any(|index| {
            nodes
                .get(index)
                .and_then(|watch| watch.as_ref())
                .is_some_and(|watch| watch.node.ready_without_waker())
        });
        let next = crate::hal::since_boot_nanos().saturating_add(crate::hal::ns_per_tick());
        let floor = if needs_tick {
            deadline.map_or(next, |end| end.min(next))
        } else {
            deadline.unwrap_or(u64::MAX)
        };
        let any_ready = || {
            (0..nfds).any(|index| {
                let at = fds + index * POLLFD_SIZE;
                // The same skip `check_ready` makes, and for the same reason:
                // a placeholder entry answers "not ready", so a wait whose
                // only other descriptors are quiet has to keep waiting.
                // Reading it as a dead one instead answers *ready* forever -
                // `check_ready` reports nothing, the park returns at once, and
                // the loop never sleeps: `apk add` parks on
                // `poll({9},{11},{-1}, -1)` for its trigger's pipes and the
                // whole machine spins at that one call.
                let fd = unsafe { (at as *const i32).read_unaligned() };
                if fd < 0 {
                    return false;
                }
                let events = unsafe { ((at + POLLFD_EVENTS) as *const i16).read_unaligned() };
                let Some(watch) = &nodes[index] else {
                    // A dead fd has POLLNVAL waiting for the caller: the
                    // wait ends so the report can be made.
                    return true;
                };
                let ready = watch.node.poll_ready_client(watch.ofd);
                // The hang-up and error conditions count as an arrival even
                // when the caller asked for neither: Linux reports them to
                // every waiter, and a wait that slept through one would sleep
                // past the only report there will ever be.
                let node = watch.node.as_ref();
                let forced = node.poll_hup() || node.poll_err();
                forced
                    || (events & POLLIN != 0 && ready.read)
                    || (events & POLLOUT != 0 && ready.write)
            })
        };
        if matches!(
            crate::sched::block_until_nanos(any_ready, floor),
            crate::sched::WaitEnd::Interrupted
        ) {
            break -1;
        }
    };

    for watch in nodes.iter().flatten() {
        watch.node.poll_unsubscribe(me);
    }
    if ready < 0 {
        return err::EINTR;
    }
    ready
}

/// One descriptor a wait is watching: the node, and the open file description
/// that named it.
///
/// The description travels beside the node because a node whose readiness
/// depends on *which* client is asking - an evdev node with a grab on it - cannot
/// answer from the node alone. `poll` and `select` are the two paths that ask
/// this way; `epoll` keeps the same pairing in its own interest entries.
struct PollWatch {
    node: Arc<dyn Inode>,
    ofd: u64,
}

/// Fill in \`revents\` for every entry and answer how many have something.
fn check_ready(fds: usize, nodes: &[Option<PollWatch>]) -> usize {
    let mut count = 0;
    for (index, watch) in nodes.iter().enumerate() {
        let at = fds + index * POLLFD_SIZE;
        let fd = unsafe { (at as *const i32).read_unaligned() };
        let events = unsafe { ((at + POLLFD_EVENTS) as *const i16).read_unaligned() };
        // A negative `fd` names no descriptor *on purpose*: poll(2) skips
        // the entry whole - `events` ignored, `revents` zeroed, the entry
        // never counted as ready. Answering POLLNVAL instead would report
        // the slot as ready, and callers keep such slots beside real ones:
        // musl's resolver polls the TCP-fallback slots it holds at -1 next
        // to its UDP socket, so a "ready" answer turns its wait into a spin
        // that only the timeout ends, with the name it asked for unanswered
        // - which busybox prints as `bad address`.
        let revents = if fd < 0 {
            0
        } else {
            match watch {
                None => POLLNVAL,
                Some(watch) => {
                    let node = watch.node.as_ref();
                    let ready = node.poll_ready_client(watch.ofd);
                    let mut bits = 0;
                    if events & POLLIN != 0 && ready.read {
                        bits |= POLLIN;
                    }
                    if events & POLLOUT != 0 && ready.write {
                        bits |= POLLOUT;
                    }
                    // Outside the caller's interest on purpose - `poll` in the
                    // kernel reports them whether or not `events` asked, which
                    // is what tells a waiter that its peer has gone.
                    if node.poll_hup() {
                        bits |= POLLHUP;
                    }
                    if node.poll_err() {
                        bits |= POLLERR;
                    }
                    bits
                }
            }
        };
        unsafe { ((at + POLLFD_REVENTS) as *mut i16).write_unaligned(revents) };
        if revents != 0 {
            count += 1;
        }
    }
    count
}

// ---------------------------------------------------------------------------
// select: the fd_set-bitmap spelling of poll
// ---------------------------------------------------------------------------

// The ABI's ceiling on a descriptor number in an `fd_set` - `FD_SETSIZE`,
// 1024 - is pinned in `abi` with the rest of the flag words. Linux answers
// `EINVAL` for anything past it, and so does the check below.

/// One descriptor a `select` caller asked about: which fd, what it is, and
/// which of the caller's sets it appeared in.
struct SelectWatch {
    fd: i32,
    node: Option<Arc<dyn Inode>>,
    /// The description that named it, for the nodes whose readiness depends on
    /// which client is asking - the same pairing [`PollWatch`] carries.
    ofd: u64,
    want_read: bool,
    want_write: bool,
}

/// What one watched descriptor can do right now, mapped through the caller's
/// interest. `poll_ready` is the same source `poll` consults.
///
/// The hang-up and error conditions are not part of that interest and are not
/// filtered by it: Linux's `select` counts a descriptor as ready when the
/// condition mask carries `EPOLLHUP` or `EPOLLERR`, in the read set and (for
/// the error alone) in the write set. A `select` that skipped them would leave
/// a caller parked on a peer that has already gone - the one case where no
/// further event is coming to wake it.
fn watch_ready(watch: &SelectWatch) -> (bool, bool) {
    let Some(node) = &watch.node else {
        return (false, false);
    };
    let ready = node.poll_ready_client(watch.ofd);
    let hup = node.poll_hup();
    let err = node.poll_err();
    (
        watch.want_read && (ready.read || hup || err),
        watch.want_write && (ready.write || err),
    )
}

/// `select(nfds, readfds, writefds, exceptfds, timeout)`.
///
/// musl calls straight into this on x86_64 - there is no separate "new"
/// select number as there was on i386 - and `apk`'s downloader parks every
/// fetch in it, which is what made this worth having. The fd_set bitmaps are
/// read into a watch list, the wait is poll's loop with different plumbing,
/// and the caller's sets are rewritten with the ready bits before the count
/// comes back.
///
/// The except set is validated and cleared but never answered: it reports
/// out-of-band data, and nothing here generates any.
/// `pselect6(2)` — `select` with a nanosecond timeout and a signal mask.
///
/// The sixth argument points at `{ sigmask, sigsetsize }` (the kernel ABI;
/// musl and glibc both hide the pair behind their wrapper). The mask replaces
/// the caller's blocked set for the duration of the wait, so an unblocked
/// handled signal ends it with `EINTR` and runs its handler before returning,
/// exactly as `epoll_pwait` and `ppoll` do.
pub fn pselect6(args: [usize; ARG_COUNT], from_user: bool) -> isize {
    let mask = match pselect6_mask(args[5], from_user) {
        Ok(mask) => mask,
        Err(e) => return e,
    };
    with_wait_mask(mask, || select_inner(args, true))
}

/// The `{ sigmask, sigsetsize }` pair `pselect6`'s sixth argument names.
fn pselect6_mask(
    pair: usize,
    from_user: bool,
) -> Result<Option<crate::sched::signal::Pending>, isize> {
    if pair == 0 {
        return Ok(None);
    }
    if !buffer_ok(pair, 16, false, from_user) {
        return Err(err::EFAULT);
    }
    let (sigmask, sigsetsize) = unsafe {
        let at = |offset: usize| ((pair + offset) as *const u64).read_unaligned();
        (at(0) as usize, at(8) as usize)
    };
    wait_sigmask(sigmask, sigsetsize, from_user)
}

/// `select(2)` — the microsecond-timeout original.
pub fn select(args: [usize; ARG_COUNT]) -> isize {
    select_inner(args, false)
}

/// The whole of `select`, with `timespec` selecting which shape `args[4]`
/// points at: `pselect6` hands a `timespec` (nanoseconds), `select` a
/// `timeval` (microseconds). Everything else - the sets, the wait, the
/// write-back - is one behaviour, so they share it rather than repeat it.
fn select_inner(args: [usize; ARG_COUNT], timespec: bool) -> isize {
    let (nfds_arg, readfds, writefds, exceptfds, tvp) =
        (args[0], args[1], args[2], args[3], args[4]);

    // The timeout is judged before the descriptor count and before the sets.
    // Measured on 7.2.11 (the t11.c probe, `t12.c`): `nfds = -1` with
    // an unmapped timeval is `EFAULT` (the pointer fault wins), and `nfds = -1`
    // with a `tv_sec` of -1 is `EINVAL` (the value wins over the count); only a
    // negative count with a *valid* timeout answers `EINVAL` for the count.
    let deadline = if tvp == 0 {
        None
    } else {
        if !buffer_ok(tvp, 16, true, true) {
            return err::EFAULT;
        }
        // Both shapes lead with seconds and follow with a sub-second field:
        // microseconds for `select`, nanoseconds for `pselect6`. The unit rules
        // - and the fact that the two shapes disagree about an over-unit
        // fraction - are spelled once in `abi`.
        let (sec, frac) = unsafe {
            let at = |offset: usize| (tvp + offset) as *const i64;
            (at(0).read_unaligned(), at(8).read_unaligned())
        };
        let ms = match abi::select_timeout_ms(sec, frac, timespec) {
            Ok(ms) => ms,
            Err(e) => return e,
        };
        Some(deadline_in_ns(ms))
    };

    if (nfds_arg as i64) < 0 {
        return err::EINVAL;
    }

    // The count is **not** refused for being past `FD_SETSIZE` - that is a
    // libc constant, not a kernel limit. Linux clamps it to the descriptor
    // table's capacity and ignores everything above (`FdTable::select_clamp`
    // carries the measurement); a caller naming a hundred million descriptors
    // is served, and only the bytes below the clamp are read or written.
    let nfds = nfds_arg.min(crate::sched::current_fds().select_clamp());

    // One word per 64 descriptors, rounded up.
    let set_bytes = nfds.div_ceil(64) * 8;
    for set in [readfds, writefds, exceptfds] {
        if set != 0 && !buffer_ok(set, set_bytes, true, true) {
            return err::EFAULT;
        }
    }
    /// Read bit `fd` of a caller's set. `None` (no set) reads as clear.
    fn bit(set: usize, fd: usize) -> bool {
        if set == 0 {
            return false;
        }
        unsafe {
            let word = ((set + (fd / 64) * 8) as *const u64).read_unaligned();
            word >> (fd % 64) & 1 == 1
        }
    }

    let mut watches: Vec<SelectWatch> = Vec::new();
    for fd in 0..nfds {
        let (r, w, e) = (bit(readfds, fd), bit(writefds, fd), bit(exceptfds, fd));
        if !r && !w && !e {
            continue;
        }
        // Unlike poll, which reports a dead fd as POLLNVAL, select answers
        // EBADF for the whole call - the shape every caller's error path
        // actually expects.
        let Ok(file) = crate::sched::current_fds().clone_at(fd as i32) else {
            return err::EBADF;
        };
        watches.push(SelectWatch {
            fd: fd as i32,
            node: Some(file.inode()),
            ofd: file.ofd(),
            want_read: r,
            want_write: w,
        });
    }

    // Ask every node to wake us before the first check, as poll does: a
    // descriptor that turns ready between the check and the sleep must not
    // be missed.
    let me = crate::sched::current();
    for watch in &watches {
        if let Some(node) = &watch.node {
            node.poll_subscribe_client(watch.ofd, me);
        }
    }

    // Readiness as of the last check, kept beside the watches so the
    // write-back does not have to ask the nodes twice.
    let mut ready: Vec<(bool, bool)> = watches.iter().map(watch_ready).collect();
    let count = loop {
        let count: isize = ready.iter().filter(|(r, w)| *r || *w).count() as isize;
        if count > 0 {
            break count;
        }
        if deadline.is_some_and(|end| crate::hal::since_boot_nanos() >= end) {
            break 0;
        }
        // The same interruptible-wait rule as `poll`: a pending signal ends
        // this wait, and the gate delivers it on the way out.
        if crate::sched::has_deliverable_signal() {
            break -1;
        }
        // Nothing could wake a wait with no descriptors and no clock: answer
        // zero rather than park the task forever.
        if deadline.is_none() && watches.is_empty() {
            break 0;
        }
        // An interruptible park, bounded by the next tick - the same shape
        // as poll's wait. A wake from a subscribed node (pipes, ttys, unix
        // and, since the stack grew its wake list, network sockets) re-runs
        // the readiness query and ends the park the moment anything watched
        // has something; the tick is the bound for the descriptors whose
        // readiness nobody can announce - netlink, signalfd, eventfd.
        // `watch_ready` only reads; the recorded readiness is refreshed from
        // it once the park ends, for the write-back below.
        let next = crate::hal::since_boot_nanos().saturating_add(crate::hal::ns_per_tick());
        let floor = deadline.map_or(next, |end| end.min(next));
        let any_ready = || {
            watches
                .iter()
                .any(|watch| matches!(watch_ready(watch), (true, _) | (_, true)))
        };
        if let crate::sched::WaitEnd::Interrupted =
            crate::sched::block_until_nanos(any_ready, floor)
        {
            break -1;
        }
        ready = watches.iter().map(watch_ready).collect();
    };

    for watch in &watches {
        if let Some(node) = &watch.node {
            node.poll_unsubscribe(me);
        }
    }
    if count < 0 {
        // A signal ends the wait. The sets stay exactly as they arrived -
        // Linux leaves the interest untouched, garbage bytes past the clamp
        // included (measured the t17.c probe) - but the **time left
        // is rewritten anyway**, so a caller looping on `select` can see how
        // much of its timeout the signal ate (`{3,0}` interrupted at 1 s
        // answers `{1, 999934}`). Refusing to answer an event kind that has
        // not arrived is the honest shape: `EINTR`, with the clock updated.
        write_time_left(tvp, deadline, timespec);
        return err::EINTR;
    }

    // Rewrite the caller's sets with only the ready bits, as select's
    // contract demands - the sets arrive as interest and leave as result.
    for set in [readfds, writefds, exceptfds] {
        if set != 0 {
            unsafe {
                core::ptr::write_bytes(set as *mut u8, 0, set_bytes);
            }
        }
    }
    if count > 0 {
        for (watch, (r, w)) in watches.iter().zip(ready.iter()) {
            let mark = |set: usize, fd: usize| {
                if set != 0 {
                    unsafe {
                        let at = (set + (fd / 64) * 8) as *mut u64;
                        at.write_unaligned(at.read_unaligned() | 1u64 << (fd % 64));
                    }
                }
            };
            if *r {
                mark(readfds, watch.fd as usize);
            }
            if *w {
                mark(writefds, watch.fd as usize);
            }
            // exceptfds never gets bits: nothing here generates OOB data.
        }
    }

    // Linux reports the time that was left, and callers that loop on a
    // timeout compare it with zero to see whether they timed out.
    write_time_left(tvp, deadline, timespec);
    count
}

/// Write the timeout's remainder back in the caller's own shape: a
/// `struct timeval` (seconds, microseconds) for `select`, a `struct timespec`
/// (seconds, nanoseconds) for `pselect6`. Both are two 64-bit fields on both
/// machines.
///
/// The sub-second unit is the whole reason this is one function and not two
/// lines: writing microseconds into a `timespec` is off by a factor of a
/// thousand, and a `pselect6` caller that loops on the remainder would then
/// believe a nanosecond-scale wait had finished 999 999 times too early.
/// Measured on 7.2.11 (the t18.c probe): `pselect6` interrupted at
/// 1 s answers `{1, 999948210}` - nanoseconds, not microseconds.
fn write_time_left(tvp: usize, deadline: Option<u64>, timespec: bool) {
    if tvp == 0 {
        return;
    }
    let remaining_ns = match deadline {
        None => 0,
        Some(end) => {
            let now = crate::hal::since_boot_nanos();
            end.saturating_sub(now)
        }
    };
    let sub = if timespec {
        remaining_ns % 1_000_000_000
    } else {
        (remaining_ns % 1_000_000_000) / 1_000
    };
    unsafe {
        let at = |offset: usize| (tvp + offset) as *mut u64;
        at(0).write_unaligned(remaining_ns / 1_000_000_000);
        at(8).write_unaligned(sub);
    }
}

// The `struct stat` writer lives in `abi`: the field offsets *and the length*
// are the ABI's - 144 bytes on x86_64, 128 on aarch64 - and both are pinned
// where they live (host tests for the offsets, `t-stat-buffer` for the length
// on each machine). An off-by-one word is invisible to every caller that only
// reads `st_mode`, and silently answers "empty file" to the ones that ask for
// `st_size`; a length too long is worse, because the bytes past the struct
// belong to whoever handed the buffer over.

/// Write the 120-byte Linux x86_64 `struct statfs` for the filesystem `name`
/// spells. Same rule as `stat`: the offsets are the ABI, and every
/// field is a word except the two-`u32` `f_fsid`. The magic comes from
/// `abi::fstype_magic` - `switch_root` reads `f_type` to decide
/// whether the root it stands in is an initramfs, and answering "ext2" for a
/// ramfs is what made it refuse to switch.
///
/// The block counts are real for a filesystem that reports them (ext2, from
/// its superblock and group descriptors) and "memory-sized" for the kernel's
/// own trees. A filesystem with neither - and one that reports zero total
/// blocks - is what `df` filters out, exactly as Linux's own does. The byte
/// writing itself is `abi::write_statfs`, tested on the host; the PMM fallback
/// below is the only part that has to stay machine-side.
fn write_statfs(buf: usize, name: &str, fsid: u64, stats: Option<crate::vfs::FsStats>) -> isize {
    let magic = abi::fstype_magic(name);
    // Memory-backed trees are as big as the frame allocator; a filesystem
    // with its own accounting answers with those numbers instead.
    let (bsize, blocks, bfree, files, ffree) = if let Some(s) = stats {
        (s.bsize, s.blocks, s.bfree, s.files, s.ffree)
    } else {
        let memory_backed = matches!(name, "ramfs" | "tmpfs" | "devfs" | "devtmpfs");
        if memory_backed {
            let stats = crate::mm::frame_stats();
            (
                4096u64,
                (stats.total * 4) as u64,
                (stats.free * 4) as u64,
                0u64,
                0u64,
            )
        } else {
            (4096, 0, 0, 0, 0)
        }
    };
    abi::write_statfs(buf, magic, fsid, bsize, blocks, bfree, files, ffree)
}

// ---------------------------------------------------------------------------
// File-descriptor calls: the syscalls whose argument is an fd, not a path.
// These are the same shape every libc hands its wrappers: (fd, ...) and
// nothing more.
// ---------------------------------------------------------------------------

/// The socket leg of `read`/`readv`: `recvfrom` with empty source slots is
/// exactly `read`'s contract on a socket. Gated on the `mpos_net` capability
/// rather than on a machine: a build that declares no network stack has no
/// descriptor that can report a socket handle, so this helper's body is never
/// reached there and `ENOTTY` is the honest answer - while on a machine that
/// *does* declare one the routing is the same as every other socket call's.
#[cfg(mpos_net)]
fn socket_read(args: [usize; ARG_COUNT], from_user: bool) -> isize {
    crate::net::socket::handle_recvfrom(args, from_user)
}
#[cfg(not(mpos_net))]
fn socket_read(_args: [usize; ARG_COUNT], _from_user: bool) -> isize {
    err::ENOTTY
}

/// The socket leg of `write`/`writev`: `sendto` with no destination is exactly
/// `write`'s contract on a connected socket. Same capability gate and same
/// honest `ENOTTY` for the build that has no stack as [`socket_read`].
#[cfg(mpos_net)]
fn socket_write(args: [usize; ARG_COUNT], from_user: bool) -> isize {
    crate::net::socket::handle_sendto(args, from_user)
}
#[cfg(not(mpos_net))]
fn socket_write(_args: [usize; ARG_COUNT], _from_user: bool) -> isize {
    err::ENOTTY
}

/// Report `IN_ACCESS` for a descriptor whose read moved bytes.
///
/// Linux calls `fsnotify_access` once per successful read-family or copy
/// call, so this sits at the doors and not inside `vfs::read` - a two-iovec
/// `readv` is one read of the file and reports one record, and the kernel's
/// own readers (`read_file`, the `execve` ELF load) reach `File::read`
/// without reporting at all. The file description is looked up rather than
/// threaded in because the watchers key on the inode's `(dev, ino)` and the
/// doors carry a number.
pub(crate) fn notice_access(fd: i32) {
    if let Ok(file) = crate::sched::current_fds().clone_at(fd) {
        crate::vfs::inotify::emit_access(&file.inode());
        crate::vfs::fanotify::notice_access(&file.inode());
    }
}

/// Report `IN_MODIFY` for a descriptor whose write moved bytes - the write-side
/// twin of [`notice_access`], and the same shape for the same reason: Linux's
/// `fsnotify_modify` is once per successful write-family or copy call, so a
/// door that writes chunk by chunk (a vectored write, a copy) writes through
/// [`crate::vfs::write_quiet`] and says the one event here when it is done.
/// The scalar `write`/`pwrite` doors reach `File::write`, which reports on its
/// own, so they do not call this.
pub(crate) fn notice_modify(fd: i32) {
    if let Ok(file) = crate::sched::current_fds().clone_at(fd) {
        crate::vfs::inotify::emit_write(&file.inode());
        crate::vfs::fanotify::notice_modify(&file.inode());
    }
}

/// How much of one stream request this kernel carries in a single call.
///
/// Linux caps a `read`/`write` at `MAX_RW_COUNT` (~2 GiB) and answers a **short
/// count**; it never refuses a legal count with `EINVAL`. This kernel's bound is
/// one [`MAX_IO`] window - the worst-case rule's limit on one kernel copy - and
/// the shape is the same: clamp what one call carries, and let the caller's own
/// loop finish the rest (`docs/uapi/` §3).
fn stream_len(len: usize) -> usize {
    len.min(MAX_IO)
}

/// `read(2)` — read up to `buf.len()` bytes from `fd` into `buf`.
pub fn handle_read(args: [usize; ARG_COUNT], from_user: bool) -> isize {
    let (fd, buf) = (args[0], args[1]);
    let len = stream_len(args[2]);
    // The descriptor and the node come first, the buffer last: Linux asks
    // "is this a readable description of something that can be read" before it
    // asks "can I write to the caller's bytes". Measured on a current host
    // (Linux 7.2.14, the o.c probe): `read(-1, BAD, 8)` is
    // `EBADF` and `read(dir, BAD, 8)` is `EISDIR`, where this door used to
    // answer `EFAULT` to both - the divergence `docs/notes/` §6.133 records.
    if let Err(e) = crate::vfs::pre_read(fd as i32) {
        return err_of(e);
    }
    // A socket descriptor reads like a file to `read(2)` - the same call,
    // routed to the stack. `recvfrom` with null source slots is exactly the
    // semantics `read` has on a socket.
    let is_socket = crate::sched::current_fds()
        .clone_at(fd as i32)
        .map(|file| file.inode().socket_handle() != 0)
        .unwrap_or(false);
    let answer = if is_socket {
        socket_read([fd, buf, len, 0, 0, 0], from_user)
    } else if len == 0 {
        // A zero-length read is a success for a description that can read at
        // all, and the buffer is not looked at: `read(mut, BAD, 0)` is 0 on the
        // host (the z.c probe).
        match crate::vfs::read(fd as i32, &mut []) {
            Ok(_) => 0,
            Err(e) => err_of(e),
        }
    } else if !buffer_ok(buf, len, true, from_user) {
        err::EFAULT
    } else {
        crate::uaccess::fault_in(buf, len, true, from_user);
        let bytes = unsafe { core::slice::from_raw_parts_mut(buf as *mut u8, len) };
        match crate::vfs::read(fd as i32, bytes) {
            Ok(n) => {
                if n > 0 {
                    notice_access(fd as i32);
                }
                n as isize
            }
            Err(e) => err_of(e),
        }
    };
    // `/proc/<pid>/io`: the call is counted here, past the descriptor check and
    // wherever the answer landed, with the *return value* as the byte count -
    // `read(dir)` is `EISDIR` and still one call, `read(-1)` is `EBADF` and no
    // call at all (the charge3.c probe).
    crate::sched::charge_io(true, answer.max(0) as u64);
    answer
}

/// Raise the `SIGPIPE` a write-family door owes when it answers `EPIPE`.
///
/// Linux raises it **inside** the call, so a handler runs before the caller's
/// next instruction, and `MSG_NOSIGNAL` is a send's only suppression. The
/// measured exception is a `SOCK_SEQPACKET` AF_UNIX send, whose `EPIPE` arrives
/// with no signal at all (`docs/notes/probes/probe_sigpipe2.c`, Linux 7.2.11) - the
/// door passes both facts: `suppressed` is its flags word, `fd` is how it asks
/// the socket. A partial write raises nothing here: the count is the answer,
/// and a pipe's own break has already raised inside the VFS (`pipe::pair_ends`).
#[cfg(target_os = "none")]
pub(crate) fn raise_sigpipe(fd: i32, suppressed: bool) {
    if suppressed {
        return;
    }
    #[cfg(mpos_net)]
    if let Ok(file) = crate::sched::current_fds().clone_at(fd)
        && file
            .inode()
            .as_any()
            .downcast_ref::<crate::net::unix::UnixSock>()
            .is_some_and(|sock| sock.silent_broken_pipe())
    {
        return;
    }
    #[cfg(not(mpos_net))]
    let _ = fd;
    crate::sched::raise_sigpipe();
}

/// Host builds compile the doors but carry no task table; a host unit test
/// drives the VFS directly and never reaches one.
#[cfg(not(target_os = "none"))]
pub(crate) fn raise_sigpipe(_fd: i32, _suppressed: bool) {}

/// `write(2)` — write `buf` to `fd`.
pub fn handle_write(args: [usize; ARG_COUNT], from_user: bool) -> isize {
    let (fd, buf) = (args[0], args[1]);
    let len = stream_len(args[2]);
    // The write half of the same order, and the same measurement: `write(-1,
    // BAD, 8)` is `EBADF` and `write(dir, one, 8)` is `EBADF` before the
    // buffer is ever looked at (the o.c/z2.c probes).
    if let Err(e) = crate::vfs::pre_write(fd as i32) {
        return err_of(e);
    }
    // The write half of the socket split: `sendto` with no destination,
    // which for a connected socket is the whole of `write`'s contract.
    let is_socket = crate::sched::current_fds()
        .clone_at(fd as i32)
        .map(|file| file.inode().socket_handle() != 0)
        .unwrap_or(false);
    let answer = if is_socket {
        socket_write([fd, buf, len, 0, 0, 0], from_user)
    } else if len == 0 {
        match crate::vfs::write(fd as i32, &[]) {
            Ok(_) => 0,
            Err(e) => err_of(e),
        }
    } else if !buffer_ok(buf, len, false, from_user) {
        err::EFAULT
    } else {
        crate::uaccess::fault_in(buf, len, false, from_user);
        let bytes = unsafe { core::slice::from_raw_parts(buf as *const u8, len) };
        match crate::vfs::write(fd as i32, bytes) {
            Ok(n) => n as isize,
            Err(crate::vfs::VfsError::BrokenPipe) => {
                // `write(2)` carries no flags word, so nothing can suppress the
                // signal a broken pipe or stream owes (`MSG_NOSIGNAL` is a
                // send's).
                raise_sigpipe(fd as i32, false);
                err::EPIPE
            }
            Err(e) => err_of(e),
        }
    };
    // The write half of the io charge, for `handle_read`'s reason.
    crate::sched::charge_io(false, answer.max(0) as u64);
    answer
}

/// `close(2)` — close `fd`.
/// `close(2)` — close `fd`.
///
/// A socket whose last descriptor this was comes down with it: the
/// description is lifted out of the table first, and only a sole surviving
/// reference - this close being the last one - tears the channel down.
pub fn handle_close(args: [usize; ARG_COUNT]) -> isize {
    close_one(args[0] as i32)
}

/// Release one descriptor, with every teardown a close owes.
///
/// Split out of `handle_close` so `close_range(2)` closes a span through
/// exactly this path rather than through a second, thinner one: a socket, an
/// inotify instance, a fanotify group, a DRM master, an evdev grab and the
/// description's own locks all die at their last descriptor, and a range close
/// that skipped them would leave a socket's port bound and a compositor's
/// screen claimed by a process that had closed the number.
fn close_one(fd: i32) -> isize {
    let file = match crate::sched::current_fds().clone_at(fd) {
        Ok(file) => file,
        Err(e) => return err_of(e),
    };
    // POSIX drops every one of the process's record locks on a file the moment
    // it closes any descriptor to it - the behaviour that surprises people, and
    // the reason the lock is keyed by the file and the owner, not the fd.
    #[cfg(target_os = "none")]
    {
        // An evdev seat grab dies with its descriptor, the way a `flock` does -
        // which is what lets a compositor that was killed (or a test that closed
        // the device) leave the keyboard claimable instead of grabbing it from
        // beyond its own grave.
        #[cfg(target_os = "none")]
        if let Some(ev) = file.inode().as_any().downcast_ref::<EvdevNode>() {
            ev.set_grab(false, file.ofd());
        }
        let inode = file.inode();
        crate::vfs::locks::release_on_close(
            crate::vfs::mount::fs_id_of_inode(&inode),
            file.metadata().ino,
            crate::sched::current_tgid().0 as u32,
        );
    }
    match crate::vfs::close(fd) {
        Ok(()) => {}
        Err(e) => return err_of(e),
    }
    // A socket whose last descriptor this was comes down with it - and that is
    // not a tidiness question on any machine: a socket left in the stack's set
    // keeps its local port, so the *next* program to ask for that port is
    // refused. Measured on the second machine when this was still gated to
    // x86_64: `t-socket` bound 34567 and exited, `t-tcp`'s bind of the same port
    // answered EADDRINUSE on a machine that had just booted.
    crate::net::socket::close_last_socket(&file);
    crate::vfs::inotify::close_last(&file);
    crate::vfs::fanotify::close_last(&file);
    // The evdev client's read position dies with the description too - and it
    // is asked *after* the close, where "last" is knowable: a `dup` is the same
    // reader and has to keep its place, so only the descriptor that took the
    // final reference forgets it.
    #[cfg(target_os = "none")]
    if Arc::strong_count(&file) == 1 {
        if let Some(ev) = file.inode().as_any().downcast_ref::<EvdevNode>() {
            ev.forget(file.ofd());
        }
        // And the device a `/dev/uinput` description made goes with it - the
        // node out of `/dev/input`, its readers told the stream has ended.
        if let Some(ui) = file.inode().as_any().downcast_ref::<Uinput>() {
            ui.forget(file.ofd());
        }
        // The DRM master belongs to the open file description, so it dies with
        // the last reference to it: a compositor that is killed - or a test that
        // simply closes the card - must not leave the machine holding a screen
        // nobody can drive. Asked after the close, for the same reason as the
        // read position above.
        if file.inode().as_any().downcast_ref::<DrmCard>().is_some() {
            crate::drivers::drm::master_closed(file.ofd());
        }
        // The keyboard's mode goes back with the session that wrote it, so a
        // `K_OFF` left behind by a process that is gone cannot strand a respawned
        // getty with no keys to read.
        //
        // The console's `VT_PROCESS` promise deliberately does *not* go back here,
        // which is the opposite of what this hook used to do. A promise belongs to
        // the process that wrote `VT_SETMODE`, and the process that writes it
        // closes the descriptor on purpose - seatd's `vt_open` sets the mode and
        // `close(ttyfd)`s before the compositor it serves has the screen - so
        // clearing a promise at a close unmakes the claim in the same breath it is
        // made, and the text console is back to racing the compositor for one
        // scanout. Linux notices a dead keeper where the signal is actually owed
        // (`kill_pid` failing, then `reset_vc`); so does this kernel - see
        // `crate::vfs::vcmux::abandon` for the whole of the reasoning.
        if let Some(tty) = file.inode().as_tty()
            && let Some(vc) = tty.vc_number()
        {
            crate::vfs::vcmux::abandon(vc);
        }
        // The description's *own* locks - its `flock` and its `F_OFD_*` record
        // locks - die here and not in the `release_on_close` above, because
        // they belong to the description rather than to the process: Linux
        // releases them when the last descriptor referring to the description
        // closes, so closing one of several `dup`s leaves them in force
        // (measured on a current host: `flock(a, LOCK_EX)`, `close(dup_of_a)`,
        // then a fresh `open()` still answers `EWOULDBLOCK` - `docs/notes/`
        // §15.16, `user/tests/src/bin/fs/t-filelock.rs`). Asked after the close,
        // where "last" is knowable, exactly like the evdev read position and
        // the DRM master above.
        let inode = file.inode();
        crate::vfs::locks::release_description(
            crate::vfs::mount::fs_id_of_inode(&inode),
            file.metadata().ino,
            file.ofd(),
        );
    }
    0
}

/// `close_range(2)` — close, or mark close-on-exec, a span of descriptors.
///
/// Measured on Linux 7.2.11 (the probe.c probe, `probe2.c`):
///
/// | call | Linux |
/// |---|---|
/// | `close_range(3, 4, 0)` with 3 and 4 open | `0`, both closed, 5 untouched |
/// | `close_range(10, 5, 0)` | `EINVAL` (first past last) |
/// | `close_range(3, ~0, 0)` | `0`, every descriptor from 3 up closed |
/// | `close_range(e, f, CLOSE_RANGE_CLOEXEC)` | `0`, both still open and both `FD_CLOEXEC` |
/// | `close_range(g, g, CLOSE_RANGE_UNSHARE)` | `0`, `g` closed, and the parent's own copy stays open after a `fork` |
/// | `close_range(900, 910, CLOEXEC)` on free slots | `0` - a free slot is not an error and creates nothing |
/// | `close_range(3, 4, 8)` | `EINVAL` (a flag bit that is not one of the two) |
/// | `close_range(10, 5, 8)` | `EINVAL` (both are wrong; the measurement cannot say which is checked first) |
///
/// The two flags are both served, and the reason is that each is a real
/// behaviour rather than a spelling: `CLOSE_RANGE_CLOEXEC` is how a program
/// marks a span before `execve` without losing it in the call that sets it up,
/// and `CLOSE_RANGE_UNSHARE` is what makes the range close *this* process's
/// descriptors without closing a sibling thread's - this kernel shares one
/// `FdTable` across a thread group exactly as Linux does, so the unshare is
/// `crate::sched::unshare_files()`, the same copy `unshare(CLONE_FILES)` makes.
///
/// A closed descriptor goes through [`close_one`], not through a bare table
/// `close`: the teardown a close owes (a socket's port, an inotify instance, a
/// fanotify group, a DRM master, a description's locks) is the same teardown
/// whether the number was named by `close(2)` or by a span.
pub fn handle_close_range(args: [usize; ARG_COUNT]) -> isize {
    let first = args[0];
    let last = args[1];
    let flags = args[2];
    const CLOSE_RANGE_UNSHARE: usize = 1 << 1;
    const CLOSE_RANGE_CLOEXEC: usize = 1 << 2;
    if flags & !(CLOSE_RANGE_UNSHARE | CLOSE_RANGE_CLOEXEC) != 0 {
        return err::EINVAL;
    }
    if first > last {
        return err::EINVAL;
    }
    // `last` is a `u32` in the ABI and is very often `UINT_MAX` - "everything
    // from here up". Walking that literally is four billion iterations for a
    // process holding twenty descriptors, so the span is clamped to the slots
    // the table actually has (and to `u32::MAX` first, so a wider `usize` from
    // a caller cannot make the clamp itself meaningless).
    let table = crate::sched::current_fds();
    let last = last
        .min(u32::MAX as usize)
        .min(table.slot_count().saturating_sub(1));
    if flags & CLOSE_RANGE_UNSHARE != 0 {
        crate::sched::unshare_files();
    }
    if first > last {
        return 0; // an empty span: nothing to mark and nothing to close
    }
    if flags & CLOSE_RANGE_CLOEXEC != 0 {
        table.cloexec_span(first, last, abi::FD_CLOEXEC);
        return 0;
    }
    // Each number is closed through the ordinary path, one at a time: the
    // teardown is per description, and a range close that skipped it would
    // leave a socket's port bound. A free slot in the span is not an error -
    // the argument is a range, not a list of descriptors that must exist - so
    // `close_one`'s `EBADF` is the one answer this loop swallows.
    for fd in first..=last {
        let _ = close_one(fd as i32);
    }
    0
}

/// `lseek(fd, offset, whence)` — move the file position.
///
/// `whence` is `SEEK_SET` (0), `SEEK_CUR` (1), `SEEK_END` (2). Anything
/// else, or a position that would land before byte 0, is `EINVAL` rather
/// than wrapping — the same refusal the man page spells out.
pub fn handle_lseek(args: [usize; ARG_COUNT]) -> isize {
    let (fd, offset, whence) = (args[0] as i32, args[1] as i64, args[2] as i32);
    let file = match crate::sched::current_fds().clone_at(fd) {
        Ok(f) => f,
        Err(e) => return err_of(e),
    };
    // A pipe, a socket or a terminal has no position to move, and Linux says
    // so with ESPIPE. Answering with a number instead is worse than useless:
    // a caller that pushes back bytes it did not want - which is how a
    // buffered reader un-reads the tail of a chunk - is told the push-back
    // worked and then drops them.
    if !file.inode().seekable() {
        return err::ESPIPE;
    }
    let cur = file.pos() as i64;
    let size = file.metadata().size as i64;
    // The whence arithmetic and the "before byte 0 is EINVAL" rule are the
    // man page's contract, spelled in `abi`.
    match abi::lseek_target(cur, size, offset, whence) {
        Some(pos) => {
            file.set_pos(pos as u64);
            pos as isize
        }
        None => err::EINVAL,
    }
}

/// `getdents64(fd, buf, len)` — Linux directory listing format.
pub fn handle_getdents64(args: [usize; ARG_COUNT], from_user: bool) -> isize {
    let (fd, buf, buf_len) = (args[0] as i32, args[1], args[2]);
    if !buffer_ok(buf, buf_len, true, from_user) {
        return err::EFAULT;
    }

    let file = match crate::sched::current_fds().clone_at(fd) {
        Ok(f) => f,
        Err(e) => return err_of(e),
    };
    // A directory read through an `O_PATH` descriptor is `EBADF` - the
    // descriptor names the directory and does not open it (measured raw,
    // the fin.c probe).
    if file.is_path_only() {
        return err::EBADF;
    }
    // The listing carries each entry's own position, not its ordinal: a
    // caller that unlinks the entry it was just handed (every recursive
    // delete does) must not have the entry that moves into the freed slot
    // skipped. The trait's note has the argument; ext4 uses the record's
    // byte offset, Linux's own `d_off`.
    let entries = match file.inode().read_dir_positioned() {
        Ok(e) => e,
        Err(e) => return err_of(e),
    };
    let start = file.pos();
    let first = entries.partition_point(|(at, _, _)| *at < start);
    if first >= entries.len() {
        return 0;
    }

    // Linux getdents64 format:
    //   u64 d_ino, u64 d_off, u16 d_reclen, u8 d_type, u8 d_name[NUL] (8-aligned).
    // The `d_reclen` rounding and the `DT_*` numbering are the format's
    // contract, spelled in `abi` and pinned there by host tests.
    let mut offset = 0usize;
    for (idx, (_at, name, kind)) in entries.iter().enumerate().skip(first) {
        let reclen = abi::reclen_of(name.len());
        if offset + reclen > buf_len {
            if offset == 0 {
                return err::EINVAL;
            }
            break;
        }
        let d_type = abi::dt_type_of(*kind);
        // The position this record hands back is the **next** entry's, and the
        // last record hands back the one value that ends the walk - so the
        // descriptor's cursor always names a place in the directory, never
        // "somewhere between two records".
        let next = entries
            .get(idx + 1)
            .map(|(at, _, _)| *at)
            .unwrap_or(abi::DIRENT_LAST_OFF);
        unsafe {
            let base = (buf + offset) as *mut u8;
            (base as *mut u64).write_unaligned(idx as u64 + 1);
            ((base.add(8)) as *mut u64).write_unaligned(next);
            ((base.add(16)) as *mut u16).write_unaligned(reclen as u16);
            base.add(18).write_unaligned(d_type);
            let name_bytes = name.as_bytes();
            core::ptr::copy_nonoverlapping(name_bytes.as_ptr(), base.add(19), name_bytes.len());
            base.add(19 + name_bytes.len()).write_unaligned(0);
        }
        offset += reclen;
        file.set_pos(next);
    }
    offset as isize
}

/// `getdents(fd, buf, count)` — the **legacy** directory reader, number 78.
///
/// The twin of [`handle_getdents64`], and the pair is why this is a separate
/// door rather than an arm on that one: **the records differ**, and a difference
/// of one byte in a header is the kind that reads as a wrong name rather than as
/// a wrong call.
///
/// Measured on Linux 7.3.4 (the gd.c/gd2.c probes), the same
/// directory through both doors:
///
/// ```text
/// getdents    ino=7 off=1 reclen=24 name='.'
///             ino=1 off=3 reclen=24 name='..'
///             ino=8 off=2147483647 reclen=32 name='alpha'
/// getdents64  ino=7 off=1 reclen=24 type=4 name='.'
///             ...
///             ino=8 off=2147483647 reclen=32 type=8 name='alpha'
/// ```
///
/// The offsets and the record lengths agree *here* because every name is short
/// enough to round to the same 8-byte boundary; what differs is the layout —
/// **24 bytes of header and no `d_type`**, against `getdents64`'s 19 and a
/// `d_type` byte — and the name therefore starts at 18 rather than 19. For a
/// name whose length crosses the alignment boundary the two doors' `d_reclen`
/// differ too, which is why [`crate::syscall::linux::abi::reclen_of_legacy`]
/// exists beside `reclen_of`.
///
/// The rest is shared with the twin by **reuse rather than restatement** - the
/// `O_PATH` refusal (`EBADF`), the directory read, the position and the
/// short-buffer rule - because two copies of a directory walk is how two doors
/// come to disagree about a position. Measured refusals, identical on both
/// doors: a regular file or a bad descriptor is `EBADF`, a `NULL` buffer is
/// `EFAULT`, a `count` too small for one record is `EINVAL`, and the position is
/// the **descriptor's** so an `lseek` rewinds what the next call returns.
pub fn handle_getdents(args: [usize; ARG_COUNT], from_user: bool) -> isize {
    let (fd, buf, buf_len) = (args[0] as i32, args[1], args[2]);
    // **The descriptor is judged before the buffer**, and the order is measured
    // (the gd4.c probe): `getdents(-1, NULL, 64)` is `EBADF`,
    // not `EFAULT`, and a good descriptor with a `NULL` buffer is the `EFAULT`.
    // A first draft checked the buffer first, so a bad descriptor with a bad
    // buffer answered about the buffer - the class of defect the sibling
    // `readv`/`writev` order notes record, and the same tell: two wrong
    // arguments and Linux has a fixed opinion about which.
    let file = match crate::sched::current_fds().clone_at(fd) {
        Ok(f) => f,
        Err(e) => return err_of(e),
    };
    if !buffer_ok(buf, buf_len, true, from_user) {
        return err::EFAULT;
    }
    // The same `O_PATH` rule as the twin: the descriptor names the directory and
    // does not open it.
    if file.is_path_only() {
        return err::EBADF;
    }
    // The same positioned walk as the 64-bit twin, and for the same reason:
    // this door is what `ls`, `rm` and `find` on a musl system actually call
    // through `readdir`, and an ordinal position drops entries the caller
    // deletes as it goes.
    let entries = match file.inode().read_dir_positioned() {
        Ok(e) => e,
        Err(e) => return err_of(e),
    };
    let start = file.pos();
    let first = entries.partition_point(|(at, _, _)| *at < start);
    if first >= entries.len() {
        return 0;
    }
    // Linux's legacy record: u64 d_ino, u64 d_off, u16 d_reclen, then the name
    // NUL-terminated and 8-aligned. No `d_type`, which is the byte the 64-bit
    // record added - so a caller that reads this buffer as `struct dirent64`
    // reads its name starting one byte late.
    let mut offset = 0usize;
    for (idx, (_at, name, _kind)) in entries.iter().enumerate().skip(first) {
        let reclen = abi::reclen_of_legacy(name.len());
        if offset + reclen > buf_len {
            if offset == 0 {
                return err::EINVAL;
            }
            break;
        }
        let next = entries
            .get(idx + 1)
            .map(|(at, _, _)| *at)
            .unwrap_or(abi::DIRENT_LAST_OFF);
        unsafe {
            let base = (buf + offset) as *mut u8;
            (base as *mut u64).write_unaligned(idx as u64 + 1);
            ((base.add(8)) as *mut u64).write_unaligned(next);
            ((base.add(16)) as *mut u16).write_unaligned(reclen as u16);
            let name_bytes = name.as_bytes();
            core::ptr::copy_nonoverlapping(name_bytes.as_ptr(), base.add(18), name_bytes.len());
            base.add(18 + name_bytes.len()).write_unaligned(0);
        }
        offset += reclen;
        file.set_pos(next);
    }
    offset as isize
}

/// `dup(oldfd)` — duplicate onto the lowest free fd.
pub fn handle_dup(args: [usize; ARG_COUNT]) -> isize {
    let old = args[0] as i32;
    let file = match crate::sched::current_fds().clone_at(old) {
        Ok(f) => f,
        Err(e) => return err_of(e),
    };
    match crate::sched::current_fds().install(file) {
        Ok(fd) => fd as isize,
        Err(e) => err_of(e),
    }
}

/// `dup2(oldfd, newfd)` — make `newfd` name what `oldfd` names.
pub fn handle_dup2(args: [usize; ARG_COUNT]) -> isize {
    let (old, new) = (args[0] as i32, args[1] as i32);
    if new < 0 {
        return err::EBADF;
    }
    match crate::vfs::dup2(old, new) {
        Ok(fd) => fd as isize,
        Err(e) => err_of(e),
    }
}

/// `dup3(oldfd, newfd, flags)` — `dup2` with `O_CLOEXEC`.
///
/// `old == new` is `EINVAL`, the only flag accepted is `O_CLOEXEC`, anything
/// else is `EINVAL`.
pub fn handle_dup3(args: [usize; ARG_COUNT]) -> isize {
    const O_CLOEXEC: i32 = 0o200_0000;
    let (old, new, flags) = (args[0] as i32, args[1] as i32, args[2] as i32);
    if old == new || flags & !O_CLOEXEC != 0 {
        return err::EINVAL;
    }
    let file = match crate::sched::current_fds().clone_at(old) {
        Ok(f) => f,
        Err(e) => return err_of(e),
    };
    match crate::sched::current_fds().install_at(file, new) {
        Ok(()) => {
            // `install_at` clears the number's `FD_CLOEXEC` - which is what
            // `dup2` owes (`docs/notes/` §6.175: measured, `dup2` clears it) -
            // so the flag this call exists for has to be set here, after the
            // install. The doc above claimed this door carried `O_CLOEXEC` and
            // it did not: `handle_dup3` accepted the flag, dispatched on it for
            // `old == new`'s `EINVAL`, and never installed it, so a caller
            // asking for close-on-exec got a plain descriptor and leaked it
            // across `execve`.
            // The **descriptor** flag, not the `open` one: the table stores
            // and `F_GETFD` reports `FD_CLOEXEC` (1), while `dup3`'s argument is
            // `O_CLOEXEC` (0x80000) - the same promise in two different flag
            // spaces, which is exactly the confusion that made the first fix
            // store the wrong word and `F_GETFD` report `0x80000` where Linux
            // answers `0x1`.
            if flags & O_CLOEXEC != 0
                && let Err(e) =
                    crate::sched::current_fds().fd_flags_set(new, crate::vfs::file::FD_CLOEXEC)
            {
                return err_of(e);
            }
            new as isize
        }
        Err(e) => err_of(e),
    }
}

/// `pipe(fds)` — write `[read_end, write_end]` into `fds`.
pub fn handle_pipe(args: [usize; ARG_COUNT], from_user: bool) -> isize {
    const O_CLOEXEC: u32 = 0o200_0000_u32;
    const O_NONBLOCK: u32 = crate::vfs::file::O_NONBLOCK;
    // `pipe(2)` is `pipe2(2)` with a zero flag word; the two flags that exist
    // both belong to the ends rather than the numbers. `O_CLOEXEC`, because a
    // pipe that outlives the `execve` it was made for never reports
    // end-of-stream to whoever is reading it - which is exactly how
    // `posix_spawn` learns whether the exec worked. `O_NONBLOCK`, because it
    // is the birth state a self-pipe wants: a program with an event loop -
    // sudo's signal channel is the one that was dying here - reads its pipe
    // only when something was signalled, and a pipe born blocking parks it on
    // the first empty read instead. Anything else in the word is `EINVAL`,
    // the answer Linux gives a flag combination it cannot serve.
    let out = args[0];
    let flags = args[1] as u32;
    if flags & !(O_CLOEXEC | O_NONBLOCK) != 0 {
        return err::EINVAL;
    }
    if out == 0 || !buffer_ok(out, 2 * core::mem::size_of::<i32>(), true, from_user) {
        return err::EFAULT;
    }
    let (read_end, write_end) = crate::vfs::pipe::pair();
    let nonblocking = flags & O_NONBLOCK != 0;
    read_end.set_nonblocking(nonblocking);
    write_end.set_nonblocking(nonblocking);
    let fd0 = match crate::vfs::file::open_inode(read_end) {
        Ok(fd) => fd,
        Err(e) => return err_of(e),
    };
    let fd1 = match crate::vfs::file::open_inode(write_end) {
        Ok(fd) => fd,
        Err(e) => {
            // The read end landed but the write end could not: hand the first
            // back so a failed `pipe` leaves no descriptor behind.
            let _ = crate::vfs::close(fd0);
            return err_of(e);
        }
    };
    let fds = [fd0, fd1];
    // A pipe's two ends are the one description whose direction the kernel
    // mints rather than the caller's open: measured on a current host,
    // `fcntl(F_GETFL)` reports the read end as `O_RDONLY` and the write end as
    // `O_WRONLY`, and the same asymmetry is what makes `write` on the read end
    // and `read` on the write end answer `EBADF` there.
    {
        let table = crate::sched::current_fds();
        for (fd, mode) in [
            (fd0, crate::vfs::file::ACC_RDONLY),
            (fd1, crate::vfs::file::ACC_WRONLY),
        ] {
            if let Ok(file) = table.clone_at(fd) {
                file.set_access(mode);
            }
        }
    }
    if flags & O_CLOEXEC != 0 {
        let table = crate::sched::current_fds();
        for fd in fds {
            let _ = table.fd_flags_set(fd, crate::vfs::file::FD_CLOEXEC);
        }
    }
    if nonblocking {
        // The status word is what `fcntl(F_GETFL)` reads back, and a caller
        // asking how the pipe will behave has to be told.
        let table = crate::sched::current_fds();
        for fd in fds {
            if let Ok(file) = table.clone_at(fd) {
                file.set_status(O_NONBLOCK);
            }
        }
    }
    unsafe {
        let slot = out as *mut i32;
        slot.write(fds[0]);
        slot.add(1).write(fds[1]);
    }
    0
}

/// `getcwd(buf, size)` — write the cwd's path into the buffer.
///
/// The path is the one [`adopt_cwd`] derived from the directory - Linux's
/// canonical answer - or the spelling `chdir`/`fchdir` was handed when the
/// tree could not name the cwd ([`MountTable::path_of`]'s `None`).
///
/// One case the derivation does not reach, measured on the host
/// (`docs/notes/probes/probe_getcwd.c`): a cwd removed underneath the caller answers
/// `ENOENT` there, because its dentry chain no longer reaches the root, where
/// this kernel - which keeps no parent edge to notice the disconnect from -
/// still answers the name the directory had. Named in `docs/uapi/` §5.2 rather
/// than faked.
///
/// [`MountTable::path_of`]: crate::vfs::mount::MountTable::path_of
pub fn handle_getcwd(args: [usize; ARG_COUNT], from_user: bool) -> isize {
    let (buf, size) = (args[0], args[1]);
    if !buffer_ok(buf, size, true, from_user) {
        return err::EFAULT;
    }
    let path = crate::sched::current_cwd_path();
    if path.len() + 1 > size {
        return err::ERANGE;
    }
    unsafe {
        core::ptr::copy_nonoverlapping(path.as_ptr(), buf as *mut u8, path.len());
        *((buf + path.len()) as *mut u8) = 0;
    }
    buf as isize
}

/// `fchdir(fd)` — change cwd to the directory the descriptor names.
pub fn handle_fchdir(args: [usize; ARG_COUNT]) -> isize {
    let fd = args[0] as i32;
    let file = match crate::sched::current_fds().clone_at(fd) {
        Ok(f) => f,
        Err(e) => return err_of(e),
    };
    if file.metadata().kind != crate::vfs::NodeKind::Dir {
        return err::ENOTDIR;
    }
    let inode = file.inode();
    // The directory's own name is what `adopt_cwd` derives; the name the
    // description was opened by is only the *fallback*, for a node the
    // caller's tree cannot name - an inherited descriptor, or one opened
    // before names were recorded at all.
    let fallback = file
        .label()
        .unwrap_or_else(|| alloc::string::String::from("/"));
    adopt_cwd(inode, fallback);
    0
}

/// `writev(fd, iov, iovcnt)` — scatter write.
pub fn handle_writev(args: [usize; ARG_COUNT], from_user: bool) -> isize {
    let fd = args[0] as i32;
    let n = writev_inner(args, from_user);
    // `/proc/<pid>/io` counts a vectored call once, not once per iovec -
    // measured (the charge3.c probe): a two-iovec `readv` moved
    // `syscr` by one and `rchar` by the four bytes it returned. This is also the
    // body `pwritev`/`pwritev2` run through, so all three are charged once.
    crate::sched::charge_io(false, n.max(0) as u64);
    // One `IN_MODIFY` for the whole call, not one per iovec: Linux reports a
    // write, and a vectored write is one however many iovecs carried it
    // (measured, `docs/notes/probes/probe_inotify_modify.c` - a two-iovec `writev`
    // answers one record). This is also the body `pwritev`/`pwritev2` run
    // through, so all three get it once, and the inner writes run through
    // `write_quiet` so they do not each report their own.
    if n > 0 {
        notice_modify(fd);
    }
    n
}

fn writev_inner(args: [usize; ARG_COUNT], from_user: bool) -> isize {
    let (fd, iov_ptr, iov_cnt) = (args[0] as i32, args[1], args[2]);
    // Linux's order for the vectored doors, measured on a current host (Linux
    // 7.2.14, the v.c/x.c/z2.c probes): the *description* first
    // (`writev(ro, BAD, 1)` and `writev(-1, one, 1025)` are both `EBADF`), then
    // the count (`writev(mut, BAD, 1025)` is `EINVAL` - the count is judged
    // before the array it describes), then the array itself
    // (`writev(mut, BAD, 1)` is `EFAULT`), and only then each iovec's buffer.
    //
    // The count is an `int` on the wire, so a value that is negative when read
    // as one is `EINVAL` - but only after the descriptor has answered, which is
    // why `writev(-1, one, -1)` is `EBADF` rather than `EINVAL`.
    if let Err(e) = crate::vfs::pre_write_mode(fd) {
        return err_of(e);
    }
    let iov_cnt = match abi::iov_count_verdict(iov_cnt) {
        Ok(n) => n,
        Err(e) => return e,
    };
    let iov_size = 16;
    if !buffer_ok(iov_ptr, iov_cnt * iov_size, false, from_user) {
        return err::EFAULT;
    }

    // A socket has no VFS write behind it, and musl's stdio hands every
    // buffered flush to `writev` - without this split a socket's stdio
    // answers ENOSYS and every libc program that talks through FILE* dies
    // on its first send. TCP is a byte stream, so sending the iovecs one
    // by one lands the same bytes in the same order one vectored send
    // would.
    let is_socket = crate::sched::current_fds()
        .clone_at(fd)
        .map(|file| file.inode().socket_handle() != 0)
        .unwrap_or(false);

    let mut total: isize = 0;
    for i in 0..iov_cnt {
        let base = iov_ptr + i * iov_size;
        let (ptr, len): (usize, usize) = unsafe {
            (
                (base as *const usize).read(),
                ((base + 8) as *const usize).read(),
            )
        };
        // An iovec past the per-call window is a short transfer too: clamp it and
        // let the caller continue with the next one (Linux's `MAX_RW_COUNT`
        // shape, not a refusal).
        let len = stream_len(len);
        if len == 0 {
            continue;
        }
        if !buffer_ok(ptr, len, false, from_user) {
            return err::EFAULT;
        }
        crate::uaccess::fault_in(ptr, len, false, from_user);
        if is_socket {
            let sent = socket_write([fd as usize, ptr, len, 0, 0, 0], from_user);
            if sent < 0 {
                if total > 0 {
                    return total;
                }
                return sent;
            }
            total += sent;
            if (sent as usize) < len {
                return total;
            }
            continue;
        }
        let bytes = unsafe { core::slice::from_raw_parts(ptr as *const u8, len) };
        match crate::vfs::write_quiet(fd, bytes) {
            Ok(n) => total += n as isize,
            Err(e) => {
                if total > 0 {
                    return total;
                }
                if e == crate::vfs::VfsError::BrokenPipe {
                    raise_sigpipe(fd, false);
                }
                return err_of(e);
            }
        }
    }
    total
}

/// `readv(fd, iov, iovcnt)` — scatter read.
pub fn handle_readv(args: [usize; ARG_COUNT], from_user: bool) -> isize {
    let fd = args[0] as i32;
    let n = readv_inner(args, from_user);
    // The read half of the `handle_writev` charge, and the same measurement.
    crate::sched::charge_io(true, n.max(0) as u64);
    // One `IN_ACCESS` for the whole call, not one per iovec: Linux reports a
    // read, and a vectored read is one (measured, `docs/notes/probes/probe_inotify_access.c`
    // scenario L - two full iovecs still answer one record). This is also the
    // body `preadv`/`preadv2` run through, so all three get it once.
    if n > 0 {
        notice_access(fd);
    }
    n
}

fn readv_inner(args: [usize; ARG_COUNT], from_user: bool) -> isize {
    let (fd, iov_ptr, iov_cnt) = (args[0] as i32, args[1], args[2]);
    // The read half of `writev_inner`'s order, and the same measurement:
    // `readv(-1, one, 1025)` is `EBADF`, `readv(mut, BAD, 1025)` is `EINVAL`,
    // `readv(mut, BAD, 1)` is `EFAULT`, and only a good array reaches the kind
    // (`readv(dir, BAD, 1)` is `EFAULT` where `readv(dir, one, 1)` is `EISDIR`).
    if let Err(e) = crate::vfs::pre_read_mode(fd) {
        return err_of(e);
    }
    let iov_cnt = match abi::iov_count_verdict(iov_cnt) {
        Ok(n) => n,
        Err(e) => return e,
    };
    let iov_size = 16;
    if !buffer_ok(iov_ptr, iov_cnt * iov_size, false, from_user) {
        return err::EFAULT;
    }

    // The read twin of the writev split below it: musl's stdio issues every
    // fill as a readv - an internal buffer plus the caller's own - and a
    // socket answers through the stack, not the VFS. The stack hands out
    // one contiguous run per recv, so the first buffer with room takes it;
    // stopping early with a short count is also what a kernel readv does.
    let is_socket = crate::sched::current_fds()
        .clone_at(fd)
        .map(|file| file.inode().socket_handle() != 0)
        .unwrap_or(false);

    let mut total: isize = 0;
    for i in 0..iov_cnt {
        let base = iov_ptr + i * iov_size;
        let (ptr, len): (usize, usize) = unsafe {
            (
                (base as *const usize).read(),
                ((base + 8) as *const usize).read(),
            )
        };
        // The same short-transfer clamp as `writev`: one iovec larger than the
        // per-call window is carried in part, not refused.
        let len = stream_len(len);
        if len == 0 {
            continue;
        }
        if !buffer_ok(ptr, len, true, from_user) {
            return err::EFAULT;
        }
        crate::uaccess::fault_in(ptr, len, true, from_user);
        if is_socket {
            let got = socket_read([fd as usize, ptr, len, 0, 0, 0], from_user);
            if got < 0 {
                if total > 0 {
                    return total;
                }
                return got;
            }
            total += got;
            if (got as usize) < len {
                break;
            }
            continue;
        }
        let bytes = unsafe { core::slice::from_raw_parts_mut(ptr as *mut u8, len) };
        match crate::vfs::read(fd, bytes) {
            Ok(n) => {
                total += n as isize;
                if n < len {
                    break;
                }
            }
            Err(e) => {
                if total > 0 {
                    return total;
                }
                return err_of(e);
            }
        }
    }
    total
}

/// Record the cwd inode + the name `getcwd` reads back.
///
/// The name is derived from the *directory*, not kept from the argument the
/// caller spelled, because that is Linux's answer: `getcwd(2)` walks the dentry
/// chain and reports the canonical path, so `chdir("/x/link")` through a link to
/// `/y/real` reads back `/y/real` there - and a later `..` climbs from the
/// target's parent, not from the link's. Measured whole on a current host
/// (`docs/notes/probes/probe_getcwd.c`, Linux 7.2.9): a link at the end or in the
/// middle of the argument, a descriptor's `/proc/self/fd/N` name, and a
/// `fchdir` through a symlinked descriptor all canonicalise; a `..` taken after
/// a link that crosses to another parent lands on the *target's* parent; a name
/// with `./` and a trailing `..` folds; and a cwd removed underneath the caller
/// makes `getcwd` answer `ENOENT` (a case this kernel still approximates, see
/// the arm in `handle_getcwd`).
///
/// The search is [`MountTable::path_of`] - the bounded walk from the caller's
/// root that `/proc/mounts` already uses - and it can answer a *different* name
/// for a directory the tree reaches several ways, or `None` for a node the
/// caller's tree cannot name (a cwd deeper than its visit budget, a mount's root
/// reached from outside). `fallback` is the caller's own spelling for that case,
/// so the answer is never worse than the string the argument named. It is also
/// what `fchdir` used to search for itself; doing it here is the one place the
/// cwd is written, so the two doors can no longer disagree.
///
/// [`MountTable::path_of`]: crate::vfs::mount::MountTable::path_of
fn adopt_cwd(dir: Arc<dyn Inode>, fallback: alloc::string::String) {
    let path = crate::vfs::mount::caller_table()
        .path_of(&dir)
        .unwrap_or(fallback);
    crate::sched::set_cwd(dir);
    crate::sched::set_cwd_path(path);
}

// ---------------------------------------------------------------------------
// The calls an ordinary libc reaches for
// ---------------------------------------------------------------------------

/// Run `body` with `fd`'s position moved to `offset`, and put the position
/// back whatever happens.
///
/// The offset read/write pair is `read`/`write` at a position the caller
/// names instead of the one the descriptor carries - which is why it does
/// not disturb that position: a `pread` between two `read`s must leave the
/// second one where the first left off. Restoring on every path, error
/// included, is the whole of the promise.
fn at_position<R>(fd: i32, offset: i64, body: impl FnOnce() -> R) -> R {
    let file = crate::sched::current_fds().clone_at(fd);
    let saved = file.as_ref().map(|f| f.pos()).ok();
    if let (Ok(file), Ok(offset)) = (&file, u64::try_from(offset)) {
        file.set_pos(offset);
    }
    let result = body();
    if let (Ok(file), Some(pos)) = (&file, saved) {
        file.set_pos(pos);
    }
    result
}

/// `pread64(fd, buf, count, offset)` — read at a position without moving it.
pub fn handle_pread64(args: [usize; ARG_COUNT], from_user: bool) -> isize {
    let (fd, buf, offset) = (args[0] as i32, args[1], args[3] as i64);
    // A negative offset is not a position; `EOVERFLOW`-shaped nonsense is
    // still just `EINVAL` to the caller that wrote it.
    if offset < 0 {
        return err::EINVAL;
    }
    let len = stream_len(args[2]);
    // The offset is judged first (above), then the description, and only then
    // the caller's buffer: `pread64(ro, BAD, 8, 0)` is `EFAULT` but
    // `pread64(-1, BAD, 8, 0)` is `EBADF` and `pread64(ro, BAD, 8, -1)` is
    // `EINVAL` (the p.c/y.c probes).
    if let Err(e) = crate::vfs::pre_read(fd) {
        return err_of(e);
    }
    if !buffer_ok(buf, len, true, from_user) {
        return err::EFAULT;
    }
    crate::uaccess::fault_in(buf, len, true, from_user);
    let answer = at_position(fd, offset, || {
        let bytes = unsafe { core::slice::from_raw_parts_mut(buf as *mut u8, len) };
        match crate::vfs::read(fd, bytes) {
            Ok(n) => {
                if n > 0 {
                    notice_access(fd);
                }
                n as isize
            }
            Err(e) => err_of(e),
        }
    });
    // The at-position pair is charged here rather than in `handle_read` because
    // it does not run through it: same charge, same place in the order.
    crate::sched::charge_io(true, answer.max(0) as u64);
    answer
}

/// `pwrite64(fd, buf, count, offset)` — write at a position without moving it.
pub fn handle_pwrite64(args: [usize; ARG_COUNT], from_user: bool) -> isize {
    let (fd, buf, offset) = (args[0] as i32, args[1], args[3] as i64);
    if offset < 0 {
        return err::EINVAL;
    }
    let len = stream_len(args[2]);
    // Same three questions as `handle_pread64`, in the same order and for the
    // same measurement: `pwrite64(ro, BAD, 8, 0)` is `EBADF` where
    // `pwrite64(mut, BAD, 8, 0)` copies and answers 8
    // (the p.c/copy.c probes).
    if let Err(e) = crate::vfs::pre_write(fd) {
        return err_of(e);
    }
    if !buffer_ok(buf, len, false, from_user) {
        return err::EFAULT;
    }
    crate::uaccess::fault_in(buf, len, false, from_user);
    let answer = at_position(fd, offset, || {
        let bytes = unsafe { core::slice::from_raw_parts(buf as *const u8, len) };
        match crate::vfs::write(fd, bytes) {
            Ok(n) => n as isize,
            Err(e) => err_of(e),
        }
    });
    crate::sched::charge_io(false, answer.max(0) as u64);
    answer
}

/// `preadv(fd, iov, iovcnt, offset)` / `pwritev`: the vectored pair at a
/// position. Same position discipline as the scalar pair, same loop as
/// `readv`/`writev` - the offset is the only thing added.
///
/// The offset arrives already read, because the two machines spell it
/// differently and the reading is [`position_offset`]'s job: passing the raw
/// arguments down to the closure is right (the loop needs `iov`/`iovcnt`),
/// but reading the *position* from them here would read one machine's shape
/// on both.
fn io_at_position(
    fd: i32,
    offset: i64,
    args: [usize; ARG_COUNT],
    from_user: bool,
    writing: bool,
) -> isize {
    if offset < 0 {
        return err::EINVAL;
    }
    // The offset, then the description's mode; the `iovcnt`, the array and each
    // iovec follow inside `readv`/`writev`, which is Linux's order too - and
    // the kind is asked only inside the transfer, which is why
    // `readv(dir, BAD, 1)` is `EFAULT` rather than `EISDIR`
    // (the w.c/x.c probes).
    let mode = if writing {
        crate::vfs::pre_write_mode(fd)
    } else {
        crate::vfs::pre_read_mode(fd)
    };
    if let Err(e) = mode {
        return err_of(e);
    }
    at_position(fd, offset, || {
        if writing {
            handle_writev(args, from_user)
        } else {
            handle_readv(args, from_user)
        }
    })
}

/// `preadv(2)` — vectored read at a position.
pub fn handle_preadv(args: [usize; ARG_COUNT], from_user: bool) -> isize {
    io_at_position(
        args[0] as i32,
        abi::position_offset(args),
        args,
        from_user,
        false,
    )
}

/// `pwritev(2)` — vectored write at a position.
pub fn handle_pwritev(args: [usize; ARG_COUNT], from_user: bool) -> isize {
    io_at_position(
        args[0] as i32,
        abi::position_offset(args),
        args,
        from_user,
        true,
    )
}

/// `fsync(fd)` / `fdatasync(fd)` — flush a descriptor to its storage.
///
/// The call's first half is the argument question Linux answers: `EINVAL` for
/// a descriptor bound to something that cannot be synchronized, which is a
/// pipe, a terminal or a socket. The second half is the flush itself, and it
/// stopped being a formality when `ext4` began write-back caching: a write
/// lands in the block cache and reaches the device on a later pass, so the
/// kernel's "your bytes are on the medium" only becomes true when the node's
/// [`Inode::sync`] has run (`docs/notes/` §3.37). Every other node kind here
/// keeps its bytes where the caller put them and answers the default.
pub fn handle_fsync(args: [usize; ARG_COUNT]) -> isize {
    let fd = args[0] as i32;
    let file = match crate::sched::current_fds().clone_at(fd) {
        Ok(f) => f,
        Err(e) => return err_of(e),
    };
    // An `O_PATH` descriptor has nothing to flush: it never opened the file.
    // `EBADF`, and it comes before the kind question - measured, Linux 7.3.4
    // (the order6.c probe): `fsync(O_PATH)` is `EBADF` while
    // `fsync(pipe)` is the `EINVAL` below, so the two refusals are one door's
    // two questions in Linux's order. Here the flag was never asked, so a
    // name-only descriptor of a regular file heard **0** - "your bytes reached
    // the disk" for a file this descriptor was never allowed to write.
    if file.is_path_only() {
        return err::EBADF;
    }
    // A byte channel is asked about by *name* rather than by kind, because the
    // kind cannot answer for it: a pipe and a `socketpair` end report `File`,
    // the filesystem's vocabulary having no word for "anonymous byte channel"
    // (see `pipe.rs`). Reading the kind alone therefore answered `fsync` on a
    // pipe with 0 where Linux answers EINVAL - and the two families whose
    // `kind` lies are exactly the two `as_*` below.
    let inode = file.inode();
    if inode.as_pipe().is_some() || inode.as_duplex().is_some() {
        return err::EINVAL;
    }
    match file.metadata().kind {
        NodeKind::File | NodeKind::Dir | NodeKind::Symlink | NodeKind::BlockDev => {
            match inode.sync() {
                Ok(()) => 0,
                Err(e) => err_of(e),
            }
        }
        // Nothing to flush behind a character door, and nothing behind a
        // socket's or an anonymous inode's either - Linux answers EINVAL for
        // all three. A pty is a character device; an eventfd, a timerfd, an
        // epoll, an inotify, a signalfd and a pidfd are the type-less anon
        // kind, whose `st_mode` is permission bits alone.
        NodeKind::CharDev | NodeKind::Socket | NodeKind::Fifo | NodeKind::Anon { .. } => {
            err::EINVAL
        }
    }
}

/// The mode a `chmod` is allowed to store, or the errno that refuses it.
///
/// Two rules, both Linux's, and neither of them is "is the caller root". Only
/// the owner of a node - or a caller holding `CAP_FOWNER` - may change its
/// mode: the bits are the owner's to set, and letting anyone rewrite them is
/// letting anyone hand themselves the file. And a caller changing a node whose
/// group is not one of theirs loses the set-group-id bit, *owner or not*:
/// that bit says "run me as this group", so a caller outside the group has no
/// standing to grant it, and what stands in for the group is `CAP_FSETID`
/// rather than an id - which is exactly the hole a `chmod g+s` on somebody
/// else's file would otherwise open.
///
/// Both rules were measured on a current host
/// (the probe_capable_scope.sh own probe, one capability dropped at a time
/// from a root caller against fixtures that belong to uid 1000): with
/// `CAP_FOWNER` gone the `chmod` of another user's file is `EPERM` and the
/// `chmod` of the caller's own is served, and with `CAP_FSETID` gone
/// `chmod 2755` on the caller's own file stores **`0755`** - the call succeeds
/// and the group is dropped, because uid 0 is not a standing to grant a group
/// the caller is not in.
fn chmod_mode(inode: &Arc<dyn Inode>, mode: u32) -> Result<u32, isize> {
    // The inode's own flags first, and before the caller's identity: the bits
    // *are* the node's metadata, and `chattr +i` protects them whatever the
    // caller's uid is - `chattr(1)`'s "most of the metadata cannot be
    // modified". `CAP_LINUX_IMMUTABLE` is what clears the flag, not a way
    // around it, so there is no carve-out here either. One check, in the one
    // function all four `chmod` handlers reach.
    if crate::vfs::is_immutable(inode) {
        return Err(err::EPERM);
    }
    // A node whose filesystem can give it no attributes is `EPERM` before the
    // caller is even looked at: Linux's procfs has no `setattr` operation, so
    // its answer is about the node and not about standing - root reads the same
    // `EPERM` an ordinary user does (measured 2026-10-30, the p1.c probe; root's `chmod` on a sysfs directory there is `0`, which
    // is why this asks the inode and not the filesystem). `docs/notes/` §3.17,
    // item 138.
    if inode.refuses_mode_change() {
        return Err(err::EPERM);
    }
    let caller = crate::vfs::current_caller();
    if crate::vfs::may_setattr(caller, inode).is_err() {
        return Err(err::EPERM);
    }
    let mut mode = mode & 0o7777;
    if !crate::vfs::in_group_or_capable(caller, inode.owner().1) {
        mode &= !crate::vfs::S_ISGID;
    }
    Ok(mode)
}

/// `chmod(2)` / `fchmod(2)` — set permission bits.
///
/// Two rules decide who may, both Linux's, and they live in [`chmod_mode`]:
/// the owner of the node - or a caller holding `CAP_FOWNER` - is who may
/// rewrite its bits, and a caller changing a node whose group is not one of
/// theirs does not get to keep the set-group-id bit, `CAP_FSETID` being what
/// stands in for the group. The bits are *stored*,
/// not merely accepted: it is how a package install marks its setuid helpers
/// and its scripts, and a kernel that forgets them hands back a tree where
/// `doas` says "not installed setuid" and every service script fails
/// `test -x`.
pub fn handle_chmod(args: [usize; ARG_COUNT], cwd: &Arc<dyn Inode>) -> isize {
    let (path, mode) = (args[0], args[1] as u32);
    let path = match cstr_arg(path, true) {
        Ok(p) => p,
        Err(e) => return e,
    };
    match crate::vfs::resolve_opt(&path, Some(cwd.clone())) {
        Ok(inode) => match chmod_mode(&inode, mode) {
            Ok(mode) => {
                inode.set_mode(mode);
                crate::vfs::inotify::emit(&inode, crate::vfs::inotify::IN_ATTRIB, "");
                crate::vfs::fanotify::notice_attrib(&inode);
                0
            }
            Err(e) => e,
        },
        Err(e) => err_of(e),
    }
}

/// `fchmod(2)` — the same, by descriptor.
pub fn handle_fchmod(args: [usize; ARG_COUNT]) -> isize {
    match crate::sched::current_fds().clone_at(args[0] as i32) {
        Ok(file) => {
            // `fchmod` over an `O_PATH` descriptor is `EBADF`: the descriptor
            // does not open the file, so it may not change its mode. Measured
            // with the **raw** door on Linux 7.3.4
            // (the fin.c probe) - and the raw door is the only
            // one that measures it, because musl's `fchmod()` falls back to
            // `fchmodat(AT_FDCWD, "/proc/self/fd/N")`, which Linux *does* serve.
            if file.is_path_only() {
                return err::EBADF;
            }
            let inode = file.inode();
            match chmod_mode(&inode, args[1] as u32) {
                Ok(mode) => {
                    inode.set_mode(mode);
                    crate::vfs::inotify::emit(&inode, crate::vfs::inotify::IN_ATTRIB, "");
                    crate::vfs::fanotify::notice_attrib(&inode);
                    0
                }
                Err(e) => e,
            }
        }
        Err(e) => err_of(e),
    }
}

/// `chown(2)` / `fchown(2)` — set owner and group. One user, no groups:
/// the call is accepted for anything that exists, as `chmod` is.
/// The ids a `chown`-family call names, applied to what the node has now.
///
/// `-1` is the family's "leave this one alone", which is why the caller's word
/// is read as signed before it is believed; a caller that means root passes a
/// plain zero. The ids are stored rather than noted and dropped: an unpacked
/// package's files belong to whoever the archive says, and a kernel that
/// answers every `ls -l` with root:root cannot tell one user's work from
/// another's.
/// The owner a `chown` is allowed to store, or the errno that refuses it.
///
/// Linux's rules, and the asymmetry is the point. Changing the **owner** needs
/// privilege: the uid is the identity a file's permissions are measured
/// against, so naming somebody else is handing them the file, and what holds
/// that privilege is `CAP_CHOWN` - *not* the uid `0` that used to stand in for
/// it. Changing the **group** needs less - the file's owner may do it, but only
/// to a group they are themselves in, because the group is what a set-group-id
/// file runs with and naming a group you are not in would be granting yourself
/// its authority; `CAP_CHOWN` may name any group.
///
/// The ids being *the ones the node already holds* is not a standing either,
/// and that is the half the id-shaped rule got wrong. Measured
/// (the probe_capable_scope.sh own probe): a caller that owns neither an
/// unchanging call - `chown(2)` naming the owner the file already has, or
/// `chgrp(2)` naming its existing group - is `EPERM`, because it is still
/// naming an owner it has no standing over, while the file's own owner naming
/// *itself* is served with every capability gone. Nothing named at all
/// (`chown(path, -1, -1)`) asks nothing: neither attribute is set, so Linux
/// runs neither arm of this rule and answers `0` even to a caller holding
/// nothing.
///
/// A `-1` means "leave this one alone", which is how a caller changes one id
/// without having to know the other.
fn chown_allowed(inode: &Arc<dyn Inode>, uid_arg: i32, gid_arg: i32) -> Result<(u32, u32), isize> {
    let current = inode.owner();
    let caller = crate::vfs::current_caller();
    let mine = caller.uid == current.0;

    let uid = if uid_arg == -1 {
        current.0
    } else {
        uid_arg as u32
    };
    let gid = if gid_arg == -1 {
        current.1
    } else {
        gid_arg as u32
    };

    // The uid arm: the node's own owner naming the id it already has, or
    // `CAP_CHOWN`. A caller that is not the owner is refused even when the id
    // it names is the one already there.
    if uid_arg != -1 && !(caller.overrides.chown || (mine && uid == current.0)) {
        return Err(err::EPERM);
    }
    // The gid arm: the same owner, naming one of their own groups or the group
    // the node already has, or `CAP_CHOWN`.
    if gid_arg != -1
        && !(caller.overrides.chown
            || (mine && (gid == current.1 || crate::sched::current_groups().contains(&gid))))
    {
        return Err(err::EPERM);
    }
    Ok((uid, gid))
}

/// Store a new owner for `inode`, applying the rules above and dropping the
/// set-uid and set-group-id bits when an unprivileged caller is the one
/// changing it.
///
/// Those two bits are the authority the file runs with. A caller who could
/// rewrite who a file belongs to *and* keep them would be choosing its own
/// privileges, which is the whole of what the rule prevents.
///
/// It is not, however, a rule about the *caller*, which is what this kernel
/// wrote down (`uid != 0`). Measured whole on a current host
/// (`docs/notes/probes/probe_chown_bits.c`, a root caller with one capability dropped
/// at a time against fixtures carrying both bits):
///
/// ```text
///                                            whole set  -FSETID  -CHOWN  -FOWNER
/// chown(0,-1)  6755 own group (no change)      0755      0755     0755    0755
/// chown(-1,0)  6755 own group (no change)      0755      0755     0755    0755
/// chown(-1,-1) 6755 (nothing named at all)     0755      0755     0755    0755
/// chown(0,-1)  6644 (sgid, no group-x)         2644      2644     2644    2644
/// chown(0,-1)  4644 (suid, no exec)            0644      0644     0644    0644
/// chown(0,-1)  6755 directory                  6755      6755     6755    6755
/// ```
///
/// Four things, none of them a capability's. Naming an id is not required -
/// `chown(-1,-1)` takes the bits away too - and neither is *changing* one, so
/// the test is not "did the owner move". The set-uid bit goes whatever else is
/// true, even on a file with no execute bit at all. The set-group-id bit goes
/// only where the group may execute, because without it the bit is a locking
/// mark rather than an authority. And a directory keeps both, since neither
/// means an authority there.
fn chown_apply(inode: &Arc<dyn Inode>, uid_arg: i32, gid_arg: i32) -> isize {
    // The same refusal as `chmod`, and for the same reason: the owner is
    // metadata, and an immutable inode's metadata is what the flag protects.
    // One check for all four `chown` handlers, which reach this through
    // `handle_chown`, `handle_fchown`, `handle_fchownat` and `handle_lchown`.
    if crate::vfs::is_immutable(inode) {
        return err::EPERM;
    }
    // The second node-shaped refusal, measured in the same run as the
    // timestamps': a `/proc/sys` file and a `/proc/<pid>` directory answer
    // `EPERM` to `chown(2)` for root as well, because neither has a `setattr`.
    if inode.refuses_owner_change() {
        return err::EPERM;
    }
    let (uid, gid) = match chown_allowed(inode, uid_arg, gid_arg) {
        Ok(ids) => ids,
        Err(e) => return e,
    };
    inode.set_owner(uid, gid);
    crate::vfs::inotify::emit(inode, crate::vfs::inotify::IN_ATTRIB, "");
    crate::vfs::fanotify::notice_attrib(inode);
    // What the chown takes away - see the function's table. Nothing here asks
    // the caller's ids or its capabilities, because the measurement says no
    // caller's does: the two bits go for root holding the whole set as they do
    // for anybody else, and for a call that named nothing as for one that moved
    // an id. The one thing that spares the set-group-id bit is the absence of
    // group execute, and the one thing that spares both is being a directory.
    if inode.keeps_modes() && inode.metadata().kind != crate::vfs::NodeKind::Dir {
        // The two clauses are [`crate::vfs::without_set_id`]'s, which the
        // write path asks too: the set-uid bit always, the set-group-id bit
        // only where the group may execute.
        let mode = inode.mode();
        let next = crate::vfs::without_set_id(mode);
        if next != mode {
            inode.set_mode(next);
        }
    }
    0
}

pub fn handle_chown(args: [usize; ARG_COUNT], cwd: &Arc<dyn Inode>) -> isize {
    let path = match cstr_arg(args[0], true) {
        Ok(p) => p,
        Err(e) => return e,
    };
    match crate::vfs::resolve_opt(&path, Some(cwd.clone())) {
        Ok(inode) => chown_apply(&inode, args[1] as i32, args[2] as i32),
        Err(e) => err_of(e),
    }
}

/// `fchown(2)` — the same, by descriptor.
pub fn handle_fchown(args: [usize; ARG_COUNT]) -> isize {
    match crate::sched::current_fds().clone_at(args[0] as i32) {
        Ok(file) => {
            // `fchown` over an `O_PATH` descriptor is `EBADF`, the same rule as
            // `fchmod` (measured raw, the t.c probe); this
            // kernel answered 0 and changed the owner.
            if file.is_path_only() {
                return err::EBADF;
            }
            let inode = file.inode();
            chown_apply(&inode, args[1] as i32, args[2] as i32)
        }
        Err(e) => err_of(e),
    }
}

/// `fchownat(dirfd, path, uid, gid, flags)` — the path form, and the only one
/// this architecture has: there is no `lchown` syscall, so this is what musl's
/// `lchown` becomes.
///
/// The flag is the reason the call exists here at all. `AT_SYMLINK_NOFOLLOW` is
/// what makes it able to name a *link* rather than what it points at, which is
/// the whole difference between `chown` and `lchown` - and a file that is not
/// there is still an error, because the caller is naming something.
pub fn handle_fchownat(args: [usize; ARG_COUNT], cwd: &Arc<dyn Inode>) -> isize {
    let path = match cstr_arg(args[1], true) {
        Ok(path) => path,
        Err(e) => return e,
    };
    // `AT_EMPTY_PATH` with an empty name is the `fchown`-by-descriptor spelling:
    // set the owner of whatever the fd holds, not of a path. This is how `apk`
    // gives an `O_TMPFILE` file its owner before naming it, and without it the
    // empty name resolves to nothing and the preserve fails.
    //
    // An empty name is answered before the dirfd is looked at, which is Linux's
    // order for this call: under `AT_EMPTY_PATH` the descriptor *is* the target,
    // and without it the name is the whole request.
    if path.is_empty() {
        if args[4] & AT_EMPTY_PATH == 0 {
            return err::ENOENT;
        }
        return match crate::sched::current_fds().clone_at(args[0] as i32) {
            Ok(file) => chown_apply(&file.inode(), args[2] as i32, args[3] as i32),
            Err(e) => err_of(e),
        };
    }
    let base = match base_for(args[0] as i32, &path, cwd) {
        Ok(base) => base,
        Err(e) => return e,
    };
    let found = if args[4] & AT_SYMLINK_NOFOLLOW != 0 {
        crate::vfs::resolve_no_follow_at(&path, base)
    } else {
        crate::vfs::resolve_opt(&path, Some(base))
    };
    // The name is resolved first, because a caller that named something wrong
    // has to hear about it rather than be told the owner was set.
    match found {
        Ok(inode) => chown_apply(&inode, args[2] as i32, args[3] as i32),
        Err(e) => err_of(e),
    }
}

/// `lchown(path, uid, gid)` — the owner of the link itself.
///
/// This is `fchownat` with the one flag that makes it name the link rather than
/// what it points at, which is the whole of what `lchown` is. A tool unpacking
/// an archive sets the owner of every member, and a link is a member like any
/// other.
pub fn handle_lchown(args: [usize; ARG_COUNT], cwd: &Arc<dyn Inode>) -> isize {
    handle_fchownat(
        [
            AT_FDCWD as usize,
            args[0],
            args[1],
            args[2],
            AT_SYMLINK_NOFOLLOW,
            0,
        ],
        cwd,
    )
}

/// `linkat(olddirfd, oldpath, newdirfd, newpath, flags)` — a second name
/// for one inode.
///
/// The VFS has no link count: every node has one name, and `unlink` drops
/// the node with it. Linux answers `EPERM` when the filesystem does not
/// support hard links, which is exactly this, so a caller's fallback -
/// copy the file - is what it would do on a filesystem that cannot link.
pub fn handle_linkat(args: [usize; ARG_COUNT], cwd: &Arc<dyn Inode>) -> isize {
    // This is the family's one door that asks its two names *in sequence*: the
    // old name, its descriptor and its walk all come before the new name is read
    // at all. Measured on a current host, the four combinations say so - a
    // missing old name is ENOENT with *any* new-side answer (a bad new dirfd,
    // which alone would be EBADF, and an unreadable new pointer, which alone
    // would be EFAULT), while a resolvable old name beside a bad new dirfd is
    // that descriptor's EBADF and beside an unreadable new pointer is EFAULT.
    // Linux's sequence for this call is the same (`filename_lookup` of the old
    // name before `getname` of the new one); `renameat2` below is the family's
    // other shape, reading both names before it resolves either.
    // The flag word first, as Linux validates it: an unknown bit is `EINVAL`
    // whatever the names say. Measured (the gaps.c probe):
    // `linkat(fd, "", …, 0x40000000)` is `EINVAL`, not `ENOENT`.
    const LINKAT_FLAGS: usize = abi::AT_SYMLINK_FOLLOW | AT_EMPTY_PATH;
    if args[4] & !LINKAT_FLAGS != 0 {
        return err::EINVAL;
    }
    let old_path = match cstr_arg(args[1], true) {
        Ok(p) => p,
        Err(e) => return e,
    };
    // **`AT_EMPTY_PATH` names the descriptor itself as the source**, and it is
    // the one door that gives a file with no name of its own one: `apk` writes
    // its repository index through `O_TMPFILE` and links it in this way, and
    // `shm_open`-style and `/proc`-style authors do the same. Measured on Linux
    // 7.3.4 (the p.c/q2.c/gaps.c probes):
    //
    //   * served for an `O_PATH` descriptor **and** for an ordinary one, and
    //     for a `memfd`/`O_TMPFILE` inode that no name reaches;
    //   * a **non-empty** name beside the flag is `ENOTDIR` (`20`) - the flag
    //     says the name is empty, so a caller that gave one is describing a
    //     directory walk that its own source is not;
    //   * without the flag an empty name is `ENOENT`;
    //   * `AT_SYMLINK_FOLLOW` may be combined with it;
    //   * `linkat(-1, "", …, AT_EMPTY_PATH)` is `EBADF` (the descriptor is
    //     looked up before the name is judged empty).
    //
    // The `CAP_DAC_READ_SEARCH` requirement the man page states is **not**
    // observed on a file the caller owns (measured: uid 1000 linking its own
    // file answers 0), so this door asks what Linux's `vfs_link` asks - the
    // destination directory's write permission and the inode's own flags -
    // rather than a capability the measurement does not support.
    let descriptor_source = args[4] & AT_EMPTY_PATH != 0;
    if descriptor_source && !old_path.is_empty() {
        return err::ENOTDIR;
    }
    if descriptor_source {
        let file = match crate::sched::current_fds().clone_at(args[0] as i32) {
            Ok(file) => file,
            Err(e) => return err_of(e),
        };
        let new_path = match cstr_arg(args[3], true) {
            Ok(p) => p,
            Err(e) => return e,
        };
        let new_base = match base_for(args[2] as i32, &new_path, cwd) {
            Ok(base) => base,
            Err(e) => return e,
        };
        return link_descriptor_into(&file, &new_path, new_base);
    }
    let old_base = match base_for(args[0] as i32, &old_path, cwd) {
        Ok(base) => base,
        Err(e) => return e,
    };
    // The old name has to exist as a path for the request to be a request:
    // a link to a missing file is ENOENT, not EPERM.
    let old = match crate::vfs::resolve_no_follow_at(&old_path, old_base.clone()) {
        Ok(inode) => inode,
        Err(e) => return err_of(e),
    };
    // `AT_SYMLINK_FOLLOW` says the source is the *file* the name leads to
    // rather than the name. Without it a link to a link is what was asked
    // for, which is the same reading `AT_SYMLINK_NOFOLLOW` gives every other
    // call. With it a stored link is resolved again following it, and a
    // descriptor's second name under `/proc` resolves to the file that
    // descriptor holds - the walk denotes it, exactly as it does for `stat`
    // and the rest (see `crate::vfs::file::descriptor_inode`). That is how a
    // file with no name of its own gets one, which is what `apk` does with the
    // repository index it wrote through `O_TMPFILE`.
    let followed = if args[4] & abi::AT_SYMLINK_FOLLOW != 0 {
        match followed_link(&old_path, old_base.clone()) {
            Ok(inode) => Some(inode),
            Err(e) => return err_of(e),
        }
    } else {
        None
    };
    let new_path = match cstr_arg(args[3], true) {
        Ok(p) => p,
        Err(e) => return e,
    };
    let new_base = match base_for(args[2] as i32, &new_path, cwd) {
        Ok(base) => base,
        Err(e) => return e,
    };
    let via_descriptor = followed.is_some() && old.as_fd().is_some();
    let old = followed.unwrap_or(old);
    let (parent_path, name) = match crate::vfs::split_parent(&new_path) {
        Ok(p) => p,
        Err(e) => return err_of(e),
    };
    // The destination's absolute path, composed from **its own** dirfd.
    // `absolute(parent_path)` was wrong for a relative new name: it uses the
    // calling directory, where the name is relative to `newdirfd`. Measured on
    // the guest (the diagnostic that found this read
    // `parent_path="." source=/tmp/probe-link-dirfd/src =4 dest="/" =0`):
    // `linkat(dirfd, "src", dirfd, "hard")` composes the source from the dirfd
    // and the destination from the cwd, so one link inside one filesystem
    // answered `EXDEV` - and the absolute-path spelling, where both resolve to
    // the same string, was the only one `t-link` ever asked. This is item 298's
    // bug one door over, in the shape its own comment beside this code
    // describes for the *source*.
    let destination_path = match crate::vfs::mount::caller_table().path_of(&new_base) {
        Some(base_path) if !new_path.starts_with('/') => crate::vfs::path::normalize(
            &alloc::format!("{}/{}", base_path.trim_end_matches('/'), new_path),
        ),
        _ => absolute(&new_path),
    };
    let parent = match crate::vfs::resolve_opt(parent_path, Some(new_base)) {
        Ok(parent) => parent,
        Err(e) => return err_of(e),
    };
    // A name edge belongs to the filesystem that keeps the directory. An old
    // inode served by a different filesystem cannot be reached by one of this
    // one's edges, which is `link(2)`'s EXDEV - the caller's cue to copy.
    //
    // The source is asked for its filesystem in whichever way it can answer.
    // While the source is still a *name*, the deepest mountpoint over each
    // path is the answer - the rule `st_dev` uses, and the only one that also
    // places a node *inside* a mount, which no inode of its own can
    // (`/proc/mounts` is procfs, and only its path says so). Followed through
    // a descriptor it is not a name any more: `/proc/self/fd/7` names procfs
    // while standing for a file on the root filesystem, so the file is asked
    // instead, by the same identity test `fstatfs` uses on a descriptor.
    //
    // The identity test is the weaker of the two for a node inside a mount
    // that is not the mount's own root - such an inode cannot say which
    // filesystem it belongs to, and the answer falls back to the root's - and
    // it can therefore refuse a link that would have worked. A refusal is the
    // safe direction: EXDEV's meaning is "copy instead", which is what the
    // caller does, and the alternative is a directory entry naming an inode
    // the filesystem does not own.
    //
    // Whose table it is asked of is not a detail: `fs_serving_inode_of` asks the
    // *caller's*, because a task with mounts of its own is resolving in a tree
    // the machine's table does not describe. Asked of the machine's, this check
    // compares two nodes of a tree the caller is not in and answers about them.
    let same_filesystem = if via_descriptor {
        match (
            crate::vfs::fs_serving_inode_of(&old),
            crate::vfs::fs_serving_inode_of(&parent),
        ) {
            (Some(a), Some(b)) => Arc::ptr_eq(&a, &b),
            _ => false,
        }
    } else {
        // The source's base is its **dirfd**, not the calling directory:
        // `absolute()` uses cwd, which is right only for `AT_FDCWD`, so a
        // `linkat(dirfd, "file", AT_FDCWD, "/x")` compared `/cwd/file` against
        // `/x` and answered `EXDEV` for a link inside one filesystem
        // (the l2.c probe: Linux serves it; the same call with
        // *both* sides on the dirfd worked here, which is what named the bug).
        //
        // Resolving the dirfd to a **path** and composing is what keeps the
        // primary test the path test it was: `fs_serving_inode_of` alone only
        // places a node *at* a mountpoint root, so asking it about a file
        // inside a mount answers `None` and the comparison would fail - which is
        // exactly the regression the first attempt at this fix caused on
        // `t-link` and `t-fsflags`.
        // `path_of` cannot name a directory that no path reaches - and an
        // `O_PATH` dirfd's inode is exactly that, because the walk is the only
        // thing that would have given it one. Falling back to the **cwd** there
        // was the bug: it composed a plausible path in the wrong tree, and
        // `linkat(O_PATH_dirfd, "file", …, "hard")` answered `EXDEV` on the
        // guest while the same call with an absolute path was served
        // (the dirfd.c probe and the guest's own
        // `probe-link-dirfd`: `errno=18` on the dirfd spelling, 0 on the
        // absolute one - and `t-link` had never asked, because every one of its
        // claims passes `CWD` with an absolute name).
        //
        // So the fallback is the inode question, which is the one that cannot
        // be fooled by a wrong path: both the source inode and the destination
        // directory, asked for the filesystem serving them. It places a node
        // only at a mount's root, so a path is still preferred when there is
        // one - the composition below stays the primary test.
        match crate::vfs::mount::caller_table().path_of(&old_base) {
            Some(base_path) => {
                let source_path = if old_path.starts_with('/') {
                    crate::vfs::path::normalize(&old_path)
                } else {
                    crate::vfs::path::normalize(&alloc::format!(
                        "{}/{}",
                        base_path.trim_end_matches('/'),
                        old_path
                    ))
                };
                crate::vfs::mount::fs_of_path(&source_path).0
                    == crate::vfs::mount::fs_of_path(&destination_path).0
            }
            // No name for the dirfd: ask the inodes. A file inside a mount that
            // is not its root cannot answer, and the honest reading there is
            // "one filesystem" - `parent` was reached by a real walk, and the
            // source is a child of the same directory in every case this door
            // serves. Refusing instead would turn an unanswerable question into
            // a refusal, which is the worse direction here: EXDEV means "copy
            // instead" and gets the caller a slow but correct result, while a
            // wrong EXDEV on the same filesystem is a link that never happens.
            None => match (
                crate::vfs::fs_serving_inode_of(&old),
                crate::vfs::fs_serving_inode_of(&parent),
            ) {
                (Some(a), Some(b)) => Arc::ptr_eq(&a, &b),
                _ => true,
            },
        }
    };
    if !same_filesystem {
        return err::EXDEV;
    }
    // Linux's `may_linkat`, before the link is made: a second name for an
    // immutable or append-only inode is refused, and the caller hears it as
    // `EPERM`. It is *this* side of the check that matters - the destination
    // directory's own flags are `may_create_in`'s business, and it was asked
    // above.
    if let Err(e) = crate::vfs::may_alter(&old) {
        return err_of(e);
    }
    match parent.link(name, &old) {
        Ok(()) => {
            // A second name is a new entry in the destination directory -
            // the create event belongs to it, and `IN_ISDIR` describes the
            // inode the name now points at rather than the directory, with
            // the watched inode's own `IN_ATTRIB`-style news left to a later
            // hook family.
            crate::vfs::inotify::emit_child(
                &parent,
                crate::vfs::inotify::IN_CREATE,
                name,
                old.metadata().kind == crate::vfs::NodeKind::Dir,
            );
            0
        }
        Err(e) => err_of(e),
    }
}

/// The destination half of `linkat`'s `AT_EMPTY_PATH` arm: give the inode a
/// **second name** through the destination directory.
///
/// Split out rather than inlined because the door's ordinary path already runs
/// thirteen questions before it links - the EXDEV comparison, `may_alter`, the
/// create event - and this door owes the same ones with a source it already
/// holds, so the alternative to a helper is a second copy of them that will
/// drift. What it does *not* repeat is the source lookup: the descriptor is the
/// source, which is the entire point of the flag.
///
/// The EXDEV rule is asked the way the descriptor-owned one is asked in the
/// sibling arm (`fs_serving_inode_of`, both sides), because a descriptor has no
/// source *path* to compose: the same reason that arm's `via_descriptor` branch
/// exists.
fn link_descriptor_into(
    source: &Arc<crate::vfs::File>,
    new_path: &str,
    new_base: Arc<dyn Inode>,
) -> isize {
    let source_inode = source.inode();
    let (parent_path, name) = match crate::vfs::split_parent(new_path) {
        Ok(p) => p,
        Err(e) => return err_of(e),
    };
    let parent = match crate::vfs::resolve_opt(parent_path, Some(new_base)) {
        Ok(parent) => parent,
        Err(e) => return err_of(e),
    };
    // A name in the destination directory is a write to it, and finding where
    // it goes is a search - the same two bits `may_create_in` asks everywhere.
    if let Err(e) = crate::vfs::may_create_in(&parent) {
        return err_of(e);
    }
    // A second name belongs to the filesystem that keeps the directory, and the
    // source's is asked by whatever can answer: **its recorded path first**,
    // because a path is the only thing that places a node *inside* a mount.
    //
    // The first version of this asked `fs_serving_inode_of` on both inodes, on
    // the reading that the sibling arm's `via_descriptor` branch does - and
    // every link came back `EXDEV` on the guest. The reason is the one item
    // 298's first attempt paid for: `MountTable::fs_serving_inode` only matches
    // an inode that *is* a mount's root and otherwise falls back to `root_fs`,
    // so a plain file and a plain directory answered "the root filesystem"
    // through two separately-built `Arc`s and `Arc::ptr_eq` said no. A node
    // inside a mount cannot say which filesystem it belongs to; a path can.
    //
    // A descriptor that was never opened by a path (an `O_TMPFILE`, a `memfd`)
    // has no name to compare *and* nothing to lose: it is on the filesystem its
    // root was made under, so the inode question is the only one available and
    // its answer is accepted rather than turned into a refusal - refusing there
    // would break the one caller shape this door exists for.
    let same_filesystem = match source.label() {
        Some(path) => {
            crate::vfs::mount::fs_of_path(&path).0
                == crate::vfs::mount::fs_of_path(&absolute(parent_path)).0
        }
        None => match (
            crate::vfs::fs_serving_inode_of(&source_inode),
            crate::vfs::fs_serving_inode_of(&parent),
        ) {
            (Some(a), Some(b)) => Arc::ptr_eq(&a, &b),
            _ => true,
        },
    };
    if !same_filesystem {
        return err::EXDEV;
    }
    let source = &source_inode;
    // Linux's `may_linkat`: a second name for an immutable or append-only inode
    // is `EPERM`, before the entry is made.
    if let Err(e) = crate::vfs::may_alter(source) {
        return err_of(e);
    }
    match parent.link(name, source) {
        Ok(()) => {
            crate::vfs::inotify::emit_child(
                &parent,
                crate::vfs::inotify::IN_CREATE,
                name,
                source.metadata().kind == crate::vfs::NodeKind::Dir,
            );
            0
        }
        Err(e) => err_of(e),
    }
}

/// `fadvise64(fd, offset, len, advice)` — a hint about coming access.
///
/// Nothing here reads ahead or caches evictable pages, so a *recognised* advice
/// is answered 0 and does nothing, which is what Linux does with an advice it
/// does not act on. What the door still owes is its three refusals, and the order
/// between them - measured on a current host (Linux 7.2.14,
/// the f.c/g.c/h.c/i.c/j.c probes):
///
/// * a descriptor that is not open is `EBADF`, and it outranks everything else
///   (`(999, advice=6)` is `EBADF`, not `EINVAL`);
/// * a **pipe** is `ESPIPE`, and that outranks both the range and the advice:
///   `(pipe, advice=6)` and `(pipe, -1, 4096, 3)` are `ESPIPE` where the same
///   pipe with a good advice and a good range is `ESPIPE` too. Only a pipe: a
///   socket, a `socketpair`, a character device and a directory all answer 0,
///   so this is `as_pipe()` and not `as_duplex()`;
/// * then the range: a negative `offset` or `len` is `EINVAL`, and a sum that
///   wraps is accepted (see [`crate::syscall::linux::abi::fadvise_range_verdict`]);
/// * then the advice: the six words `0..=5`, with the register read as the
///   32-bit `int` Linux reads.
///
/// Three separate shapes used to be wrong here at once. The old door answered a
/// pipe's `EINVAL` before it looked at the kind, so `(pipe, advice=6)` was
/// `EINVAL` where Linux answers `ESPIPE`; it did not look at the range at all,
/// so `(-1, 4096)` was a success; and it compared the whole `usize`, so a
/// caller's `0x1_0000_0003` - `POSIX_FADV_NORMAL` after Linux's truncation - was
/// refused. Each is a claim in `t-range-advice`.
pub fn handle_fadvise64(args: [usize; ARG_COUNT]) -> isize {
    let file = match crate::sched::current_fds().clone_at(args[0] as i32) {
        Ok(file) => file,
        Err(e) => return err_of(e),
    };
    // An `O_PATH` descriptor first: this door answered 0 for one, i.e. told the
    // caller its advice had been taken about a file it never opened. Measured
    // raw on 7.3.4 (the t.c probe).
    if file.is_path_only() {
        return err::EBADF;
    }
    // A pipe has no byte range to give advice about, and Linux says so before it
    // judges either the range or the advice.
    if file.inode().as_pipe().is_some() {
        return err::ESPIPE;
    }
    if let Err(e) = abi::fadvise_range_verdict(args[1] as i64, args[2] as i64) {
        return e;
    }
    if let Err(e) = abi::fadvise_advice_verdict(args[3]) {
        return e;
    }
    0
}

// ---------------------------------------------------------------------------
// epoll: the interest-list multiplexer (epoll_create(2), epoll_ctl(2),
// epoll_wait(2)). The interest list itself is `vfs::epoll`; this is the
// argument-shaping half - flag validation in the man page's order, the
// packed event record, and the three ways a wait can end.
// ---------------------------------------------------------------------------

/// `EPOLL_CLOEXEC`: the one flag `epoll_create1` takes. Its value is
/// `O_CLOEXEC` under the other name, as the header spells it.
const EPOLL_CLOEXEC: usize = 0o200_0000;

/// `epoll_create(size)` — the original spelling, whose size argument has
/// been ignored since Linux 2.6.8 but must still be positive: the man page
/// keeps the check even after losing the meaning.
pub fn handle_epoll_create(args: [usize; ARG_COUNT]) -> isize {
    if args[0] as i64 <= 0 {
        return err::EINVAL;
    }
    epoll_create(0)
}

/// `epoll_create1(flags)` — the same instance, the modern flag word.
pub fn handle_epoll_create1(args: [usize; ARG_COUNT]) -> isize {
    if args[0] & !EPOLL_CLOEXEC != 0 {
        return err::EINVAL;
    }
    epoll_create(args[0])
}

/// The shared half of both creations: the instance, and the descriptor
/// carrying the close-on-exec flag that belongs to the number, not to the
/// instance.
fn epoll_create(flags: usize) -> isize {
    let fd = match crate::vfs::open_inode(crate::vfs::epoll::Epoll::new(next_anon_ino())) {
        Ok(fd) => fd,
        Err(e) => return err_of(e),
    };
    if flags & EPOLL_CLOEXEC != 0 {
        let _ = crate::sched::current_fds().fd_flags_set(fd, crate::vfs::file::FD_CLOEXEC);
    }
    fd as isize
}

/// `epoll_ctl(epfd, op, fd, event)` — add, change or drop one entry of the
/// interest list.
///
/// The refusal order is the man page's: an operation outside the three
/// answers EINVAL before a descriptor is looked at; a number that is not
/// open answers EBADF; an open number that is not an epoll answers EINVAL -
/// the line between "the number is bad" and "the thing it names is the wrong
/// kind".
pub fn handle_epoll_ctl(args: [usize; ARG_COUNT], from_user: bool) -> isize {
    let (epfd, op, fd, event) = (args[0] as i32, args[1], args[2] as i32, args[3]);
    if !matches!(
        op,
        crate::vfs::epoll::EPOLL_CTL_ADD
            | crate::vfs::epoll::EPOLL_CTL_MOD
            | crate::vfs::epoll::EPOLL_CTL_DEL
    ) {
        return err::EINVAL;
    }
    let file = match crate::sched::current_fds().clone_at(epfd) {
        Ok(file) => file,
        Err(e) => return err_of(e),
    };
    let inode = file.inode();
    let Some(instance) = inode.as_epoll() else {
        return err::EINVAL;
    };
    // DEL ignores the event pointer altogether - it may be NULL. ADD and
    // MOD read it, and the record is packed: the caller's data word sits at
    // byte 4, not 8, which is the one thing a word-aligned read would get
    // silently wrong.
    let (events, data) = if op == crate::vfs::epoll::EPOLL_CTL_DEL {
        (0, 0)
    } else {
        if !buffer_ok(event, crate::vfs::epoll::EPOLL_EVENT_SIZE, false, from_user) {
            return err::EFAULT;
        }
        unsafe {
            (
                (event as *const u32).read_unaligned(),
                ((event + crate::vfs::epoll::EPOLL_EVENT_DATA) as *const u64).read_unaligned(),
            )
        }
    };
    match instance.ctl(&crate::sched::current_fds(), epfd, op, fd, events, data) {
        Ok(_) => 0,
        Err(e) => e,
    }
}

/// The wait `epoll_wait`, `epoll_pwait` and `epoll_pwait2` are all made
/// of: the interest list scanned, the ready entries written out in the
/// packed twelve-byte record, and the three ways out - events, the clock,
/// a signal - that `block_until_nanos` already spells. The table is
/// taken once, before the wait: the condition runs inside the scheduler's
/// own borrow of it, where taking it again is not a thing.
fn epoll_wait(args: [usize; ARG_COUNT], deadline: Option<u64>, from_user: bool) -> isize {
    let (epfd, events, maxevents) = (args[0] as i32, args[1], args[2] as i64);
    // The caller's number is validated against Linux's ceiling and the kernel's
    // own buffer is sized by what `collect` can fill - two bounds, and
    // `collect_capacity` is where they meet (`docs/notes/` §10.12).
    let capacity = match crate::vfs::epoll::collect_capacity(maxevents) {
        Ok(capacity) => capacity,
        Err(e) => return e,
    };
    let maxevents = maxevents as usize;
    let file = match crate::sched::current_fds().clone_at(epfd) {
        Ok(file) => file,
        Err(e) => return err_of(e),
    };
    let inode = file.inode();
    let Some(instance) = inode.as_epoll() else {
        return err::EINVAL;
    };
    // The caller's array is *not* validated up front, and that is Linux's
    // shape rather than an omission: only the records actually written need to
    // be addressable. Measured (the d probe): a one-record buffer
    // announced as `maxevents=64` answers 0 when nothing is ready and 1 when one
    // event is - a kernel checking `maxevents * 12` bytes first answers EFAULT
    // to both, which is what this did. So the check moved to the write loop
    // below, one record at a time.
    let _ = maxevents;

    let fds = crate::sched::current_fds();
    // The collected reports live in a cell: the wait's condition is called
    // by the scheduler as an `Fn`, and a cell is how a condition keeps
    // state without claiming to be anything but a read.
    let out_cell = core::cell::RefCell::new(alloc::vec::Vec::with_capacity(capacity));
    let me = crate::sched::current();
    instance.subscribe_waits(me);
    // A watched node whose readiness cannot be announced - a `timerfd` the
    // clock will fire - needs the park to re-ask, and `poll(2)` has always
    // kept a one-tick floor under every timeout for exactly that class.
    // `epoll_wait` used to park until its own deadline instead, so a task
    // waiting on a `timerfd` slept through the expiration it was waiting for
    // (`docs/notes/` §3.13).
    let needs_tick = instance.needs_tick();
    // The park's answer is the loop's value: every path either breaks with it
    // or parks again, so there is no initial value to write - a placeholder
    // would be a value a reader has to check is impossible.
    let answer = loop {
        let tick = crate::hal::since_boot_nanos().saturating_add(crate::hal::ns_per_tick());
        let park = match (needs_tick, deadline) {
            (true, Some(end)) => end.min(tick),
            (true, None) => tick,
            (false, Some(end)) => end,
            (false, None) => u64::MAX,
        };
        let answer = crate::sched::block_until_nanos(
            || {
                let mut out = out_cell.borrow_mut();
                instance.collect(&fds, &mut out);
                !out.is_empty()
            },
            park,
        );
        if !matches!(answer, crate::sched::WaitEnd::Deadline) {
            break answer;
        }
        // A floor tick that found nothing is not the caller's timeout.
        if deadline.is_some_and(|end| crate::hal::since_boot_nanos() >= end) {
            break answer;
        }
    };
    instance.unsubscribe_waits(me);
    let out = out_cell.into_inner();

    match answer {
        crate::sched::WaitEnd::Interrupted => return err::EINTR,
        crate::sched::WaitEnd::Deadline => return 0,
        crate::sched::WaitEnd::Condition => {}
    }
    // One record at a time, checked as it is written - the lazy shape measured
    // above. A record the caller did not map is EFAULT, the same answer the
    // up-front check gave, but only for the entries that exist.
    for (index, report) in out.iter().enumerate() {
        let at = events + index * crate::vfs::epoll::EPOLL_EVENT_SIZE;
        if !buffer_ok(at, crate::vfs::epoll::EPOLL_EVENT_SIZE, true, from_user) {
            return err::EFAULT;
        }
        unsafe {
            (at as *mut u32).write_unaligned(report.events);
            ((at + crate::vfs::epoll::EPOLL_EVENT_DATA) as *mut u64).write_unaligned(report.data);
        }
    }
    out.len() as isize
}

/// `epoll_wait(epfd, events, maxevents, timeout)` — the timeout is a
/// millisecond count, and the two special values are a signed integer's
/// ends: -1 waits for ever, 0 answers what is ready right now.
pub fn handle_epoll_wait(args: [usize; ARG_COUNT], from_user: bool) -> isize {
    let timeout = args[3] as i64;
    let deadline = (timeout >= 0).then(|| deadline_in_ns(timeout as u64));
    epoll_wait(args, deadline, from_user)
}

/// `epoll_pwait(epfd, events, maxevents, timeout, sigmask, sigsetsize)` —
/// the wait with a signal mask swapped in for the duration. Foot and every
/// other epoll-based event loop rely on the swap to unblock its installed
/// signal handlers while it sleeps; without it a blocked `SIGCHLD` stayed
/// pending for ever and the terminal never saw its child exit.
pub fn handle_epoll_pwait(args: [usize; ARG_COUNT], from_user: bool) -> isize {
    let mask = match wait_sigmask(args[4], args[5], from_user) {
        Ok(mask) => mask,
        Err(e) => return e,
    };
    with_wait_mask(mask, || handle_epoll_wait(args, from_user))
}

/// `epoll_pwait2(epfd, events, maxevents, timeout, sigmask, sigsetsize)` -
/// the nanosecond spelling of the pwait pair. The timeout is a
/// `struct timespec *`, NULL naming the endless wait; the mask size is the
/// ABI's eight bytes, and anything else is EINVAL before a thing is read.
pub fn handle_epoll_pwait2(args: [usize; ARG_COUNT], from_user: bool) -> isize {
    let mask = match wait_sigmask(args[4], args[5], from_user) {
        Ok(mask) => mask,
        Err(e) => return e,
    };
    let deadline = match ppoll_deadline(args[3], from_user) {
        Ok(deadline) => deadline,
        Err(e) => return e,
    };
    with_wait_mask(mask, || epoll_wait(args, deadline, from_user))
}

// ---------------------------------------------------------------------------
// timerfd: the timer that reports through a descriptor (timerfd_create(2)).
// The state machine is `vfs::timerfd`; this is the argument-shaping half,
// including the timespec arithmetic the tick clock measures in.
// ---------------------------------------------------------------------------

/// `timerfd_create(clockid, flags)`.
pub fn handle_timerfd_create(args: [usize; ARG_COUNT]) -> isize {
    let (clockid, flags) = (args[0], args[1]);
    if !crate::vfs::timerfd::clock_ok(clockid) {
        return err::EINVAL;
    }
    if flags & !(crate::vfs::timerfd::TFD_CLOEXEC | crate::vfs::timerfd::TFD_NONBLOCK) != 0 {
        return err::EINVAL;
    }
    // The alarm pair is `CAP_WAKE_ALARM`'s. Measured on the host as an
    // unprivileged caller (the cns-probe's `tfd.c`): `timerfd_create(8)` and
    // `(9)` answer `EPERM`, and a bad flags word answers `EINVAL` first - the
    // order above. The initial credentials hold the bit, so a root caller is
    // served, as on Linux; the timer itself behaves as its base clock (there is
    // no suspend for an alarm to reach through).
    let alarm = matches!(
        clockid,
        crate::vfs::timerfd::CLOCK_REALTIME_ALARM | crate::vfs::timerfd::CLOCK_BOOTTIME_ALARM
    );
    if alarm && !crate::sched::current_credentials().capable(crate::cred::CAP_WAKE_ALARM) {
        return err::EPERM;
    }
    let fd = match crate::vfs::open_inode(crate::vfs::timerfd::TimerFd::new(
        next_anon_ino(),
        clockid,
        flags & crate::vfs::timerfd::TFD_NONBLOCK != 0,
    )) {
        Ok(fd) => fd,
        Err(e) => return err_of(e),
    };
    if flags & crate::vfs::timerfd::TFD_CLOEXEC != 0 {
        let _ = crate::sched::current_fds().fd_flags_set(fd, crate::vfs::file::FD_CLOEXEC);
    }
    if flags & crate::vfs::timerfd::TFD_NONBLOCK != 0
        && let Ok(file) = crate::sched::current_fds().clone_at(fd)
    {
        // The status word is set as well, so a `fcntl(F_GETFL)` caller
        // reads back the nonblocking it asked for - the same bookkeeping
        // `signalfd4` keeps.
        file.set_status(crate::vfs::file::O_NONBLOCK);
    }
    fd as isize
}

/// `inotify_init1(flags)` — a fresh event queue. The flags are the `O_`
/// pair under other names and the refusal of anything else is the man
/// page's; the queue itself lives in `src/vfs/inotify.rs`.
/// `eventfd(count)` — the **legacy** door, number 284, with no flag word.
///
/// The second argument is not part of the call: Linux's `SYSCALL_DEFINE1(eventfd,
/// unsigned int, count)` takes one word, and whatever a caller puts in the second
/// register is ignored rather than validated. Measured on Linux 7.3.4
/// (the legacy.c/legacy2.c probes): `eventfd(0, 0x7ffff)` is
/// served and the descriptor comes back with `F_GETFL` `O_RDWR` and **no**
/// `FD_CLOEXEC` and no non-blocking behaviour, where `eventfd2(0, 0x99)` is
/// `EINVAL` for the same word.
///
/// That asymmetry is the whole reason this is a separate handler instead of an
/// arm on `handle_eventfd`: the modern door **must** refuse an unknown bit
/// (`docs/notes/` §6.176 measured it), and this one must not look at the word at
/// all. Serving it by passing the flags through would give a legacy caller a
/// descriptor whose `F_GETFL` disagrees with Linux's for the same call.
pub fn handle_eventfd_legacy(args: [usize; ARG_COUNT]) -> isize {
    // `args[1]` is deliberately not read: see the doc comment.
    handle_eventfd([args[0], 0, 0, 0, 0, 0])
}

/// `inotify_init()` — the **legacy** door, number 253, with no flags.
///
/// Measured on Linux 7.3.4 (the legacy.c probe): the descriptor
/// comes back with `F_GETFL` 0 (`O_RDONLY`) and `FD_CLOEXEC` **clear**, where
/// `inotify_init1(IN_CLOEXEC)` sets it. So this is `inotify_init1(0)` and nothing
/// more — but it is a separate door because on aarch64 neither it nor `eventfd`
/// has a number at all (the asm-generic table never had the legacy spellings), so
/// the dispatch arm exists for one machine only and its number is a value no
/// aarch64 caller can pass.
pub fn handle_inotify_init(_args: [usize; ARG_COUNT]) -> isize {
    handle_inotify_init1([0, 0, 0, 0, 0, 0])
}

pub fn handle_inotify_init1(args: [usize; ARG_COUNT]) -> isize {
    let flags = args[0];
    if flags & !(crate::vfs::inotify::IN_CLOEXEC | crate::vfs::inotify::IN_NONBLOCK) != 0 {
        return err::EINVAL;
    }
    let Some(instance) = crate::vfs::inotify::InotifyInstance::try_new(
        next_anon_ino(),
        flags & crate::vfs::inotify::IN_NONBLOCK != 0,
    ) else {
        // The system-wide instance cap, answered with Linux's errno.
        return err::EMFILE;
    };
    let fd = match crate::vfs::open_inode(instance) {
        Ok(fd) => fd,
        Err(e) => return err_of(e),
    };
    // An inotify queue is readable and nothing else, and Linux says so in the
    // word a caller can read back: measured on a current host,
    // `fcntl(F_GETFL)` on this descriptor answers `O_RDONLY` (0) where a
    // `timerfd`, an `eventfd`, a `signalfd`, an `epoll` and a socket all answer
    // `O_RDWR` (2). The description is what carries the direction here.
    if let Ok(file) = crate::sched::current_fds().clone_at(fd) {
        file.set_access(crate::vfs::file::ACC_RDONLY);
    }
    if flags & crate::vfs::inotify::IN_CLOEXEC != 0 {
        let _ = crate::sched::current_fds().fd_flags_set(fd, crate::vfs::file::FD_CLOEXEC);
    }
    if flags & crate::vfs::inotify::IN_NONBLOCK != 0
        && let Ok(file) = crate::sched::current_fds().clone_at(fd)
    {
        file.set_status(crate::vfs::file::O_NONBLOCK);
    }
    fd as isize
}

/// `fanotify_init(flags, event_f_flags)` — a fresh notification group.
///
/// Linux asks `CAP_SYS_ADMIN` for this call, and the measurement is what makes
/// the shape non-negotiable: an ordinary user is refused `EPERM` before a flag
/// word is looked at, and so is a process that is uid 0 inside a user
/// namespace - the capability in the *initial* namespace is what the call
/// wants. This kernel has one authority class that stands for it, uid 0, the
/// same spelling the keyring's privileged test takes (`sched::keys`).
///
/// The order after the privilege test is Linux's, measured on a real-root
/// Linux 7.2.11 (the fanotify_probe.c probe): a bit outside the
/// uapi's words is `EINVAL`; the content classes, the `FAN_REPORT_*` shapes,
/// `FAN_ENABLE_AUDIT` and the two `FAN_UNLIMITED_*` limits are shapes this
/// kernel does not serve, and each is refused `EOPNOTSUPP` by name rather than
/// answered as if it were the notification class.
pub fn handle_fanotify_init(args: [usize; ARG_COUNT]) -> isize {
    if crate::sched::current_fs_owner().0 != 0 {
        return err::EPERM;
    }
    let flags = args[0] as u32;
    let event_f_flags = args[1] as u32;
    let nonblock = match crate::vfs::fanotify::init_accepts(flags) {
        Ok(nonblock) => nonblock,
        Err(crate::vfs::VfsError::Unsupported) => return err::EOPNOTSUPP,
        Err(_) => return err::EINVAL,
    };
    if crate::vfs::fanotify::event_flags_accepts(event_f_flags).is_err() {
        return err::EINVAL;
    }
    let event_cloexec = event_f_flags & abi::O_CLOEXEC as u32 != 0;
    let Some(group) = crate::vfs::fanotify::group_new(nonblock, event_cloexec) else {
        // The system-wide group cap, answered with the descriptor-table's own
        // refusal - the shape `inotify_init1` uses for its cap.
        return err::EMFILE;
    };
    let inode: alloc::sync::Arc<dyn crate::vfs::Inode> = group;
    let fd = match crate::vfs::open_inode(inode) {
        Ok(fd) => fd,
        Err(e) => return err_of(e),
    };
    // Measured: `fcntl(F_GETFL)` on a fanotify group answers `O_RDWR` (2),
    // where an inotify queue answers `O_RDONLY` - the group fd is both the
    // reader and, for the content classes, the responder. This kernel serves
    // the reading half, and still reports the word Linux reports.
    if let Ok(file) = crate::sched::current_fds().clone_at(fd) {
        file.set_access(crate::vfs::file::ACC_RDWR);
    }
    if flags & crate::vfs::fanotify::FAN_CLOEXEC != 0 {
        let _ = crate::sched::current_fds().fd_flags_set(fd, crate::vfs::file::FD_CLOEXEC);
    }
    if nonblock && let Ok(file) = crate::sched::current_fds().clone_at(fd) {
        file.set_status(crate::vfs::file::O_NONBLOCK);
    }
    fd as isize
}

/// `fanotify_mark(fanotify_fd, flags, mask, dirfd, pathname)` — put one mark in
/// a group, or take one out.
///
/// The object is either the `dirfd` descriptor itself (a NULL name is Linux's
/// "that descriptor is the object", measured: a NULL name beside `dirfd = -1`
/// is `EBADF`) or the name resolved from it. `FAN_MARK_INODE` is the only mark
/// type this kernel serves; the mount and filesystem scopes are refused
/// `EOPNOTSUPP` by name, because the tree here has no inode-to-mount ancestry
/// to answer "is this object in that mount" without guessing.
pub fn handle_fanotify_mark(args: [usize; ARG_COUNT], cwd: &Arc<dyn Inode>) -> isize {
    let fd = args[0] as i32;
    let flags = args[1] as u32;
    let mask = args[2] as u64;
    let dirfd = args[3] as i32;
    let name = args[4];
    let file = match crate::sched::current_fds().clone_at(fd) {
        Ok(file) => file,
        Err(e) => return err_of(e),
    };
    let inode = file.inode();
    let Some(group) = inode.as_fanotify() else {
        return err::EBADF;
    };
    if mask > u32::MAX as u64 {
        return err::EINVAL;
    }
    let mask = mask as u32;
    match crate::vfs::fanotify::mark_flags_accepts(flags) {
        Ok(()) => {}
        Err(crate::vfs::VfsError::Unsupported) => return err::EOPNOTSUPP,
        Err(_) => return err::EINVAL,
    }
    if flags & crate::vfs::fanotify::FAN_MARK_FLUSH != 0 {
        crate::vfs::fanotify::mark_flush(group);
        return 0;
    }
    let target = if name == 0 {
        let file = match crate::sched::current_fds().clone_at(dirfd) {
            Ok(file) => file,
            Err(e) => return err_of(e),
        };
        file.inode()
    } else {
        let path = match cstr_arg(name, true) {
            Ok(path) => path,
            Err(e) => return e,
        };
        let base = match base_for(dirfd, &path, cwd) {
            Ok(base) => base,
            Err(e) => return e,
        };
        match crate::vfs::resolve_at(&path, base) {
            Ok(inode) => inode,
            Err(e) => return err_of(e),
        }
    };
    match crate::vfs::fanotify::mark_mask_accepts(mask) {
        Ok(()) => {}
        Err(crate::vfs::VfsError::Unsupported) => return err::EOPNOTSUPP,
        Err(_) => return err::EINVAL,
    }
    if flags & crate::vfs::fanotify::FAN_MARK_ONLYDIR != 0
        && target.metadata().kind != crate::vfs::NodeKind::Dir
    {
        return err::ENOTDIR;
    }
    let key = crate::vfs::inotify::key_of(&target);
    if flags & crate::vfs::fanotify::FAN_MARK_ADD != 0 {
        match crate::vfs::fanotify::mark_add(group, key, mask) {
            Ok(()) => 0,
            Err(e) => err_of(e),
        }
    } else {
        // `FAN_MARK_REMOVE`: an object with no mark is `ENOENT` (the shape
        // `fanotify_mark`'s man page names, and the one the inotify sibling's
        // refusal in this file answers the same way).
        match crate::vfs::fanotify::mark_remove(group, key, mask) {
            Some(()) => 0,
            None => err::ENOENT,
        }
    }
}

/// `inotify_add_watch(fd, pathname, mask)` — watch one inode.
///
/// The mask's rules are the man page's, in order: unknown bits are
/// `EINVAL`, and the two merge flags that contradict each other
/// (`IN_MASK_ADD` with `IN_MASK_CREATE`) are `EINVAL` together. The path is
/// resolved from the caller's cwd - this call has no dirfd to ask - and
/// `IN_ONLYDIR` refuses anything that is not a directory with `EINVAL`,
/// which is also Linux's answer. The dedup, merge and cap decisions live
/// in [`crate::vfs::inotify::add_watch`]; this half only translates them
/// into errno numbers and a watch descriptor.
pub fn handle_inotify_add_watch(args: [usize; ARG_COUNT], cwd: &Arc<dyn Inode>) -> isize {
    use crate::vfs::inotify::{self, AddOutcome};
    // Linux's argument order is (fd, pathname, mask) - the pointer is the
    // second word, the mask the third, and reading them the other way made
    // a path pointer look like an impossible mask.
    let (fd, path_ptr) = (args[0] as i32, args[1]);
    let in_mask = args[2] as u32;
    if in_mask & !inotify::IN_ON_ALL_EVENTS != 0
        || in_mask & (inotify::IN_MASK_ADD | inotify::IN_MASK_CREATE)
            == (inotify::IN_MASK_ADD | inotify::IN_MASK_CREATE)
    {
        return err::EINVAL;
    }
    let Ok(file) = crate::sched::current_fds().clone_at(fd) else {
        return err::EBADF;
    };
    let node = file.inode();
    if node.as_inotify().is_none() {
        return err::EINVAL;
    }
    let path = match cstr_arg(path_ptr, true) {
        Ok(path) => path,
        Err(e) => return e,
    };
    let watched = match crate::vfs::resolve_opt(&path, Some(cwd.clone())) {
        Ok(node) => node,
        Err(e) => return err_of(e),
    };
    // Read the kind once: `IN_ONLYDIR` refuses a non-directory with it, and the
    // watch records it so a later self-event needs no inode read at all - the
    // close path runs where a device read would park a task that is never
    // scheduled again (`docs/notes/` §7 R.9).
    let is_dir = watched.metadata().kind == crate::vfs::NodeKind::Dir;
    if in_mask & inotify::IN_ONLYDIR != 0 && !is_dir {
        return err::EINVAL;
    }
    let owner = node.metadata().ino;
    match inotify::add_watch(&node, owner, inotify::key_of(&watched), in_mask, is_dir) {
        AddOutcome::New(wd) | AddOutcome::Replaced(wd) | AddOutcome::Exists(wd) => wd as isize,
        AddOutcome::NoSpace => err::ENOSPC,
        AddOutcome::NotAnInstance => err::EINVAL,
    }
}

/// `inotify_rm_watch(fd, wd)` — drop one watch. The wd belongs to the
/// instance behind the descriptor; an unknown wd is the man page's
/// `EINVAL`, and the watch's death is reported to the queue as
/// `IN_IGNORED` - the record that lets `inotifywait -m` stop printing a
/// watch it no longer has.
pub fn handle_inotify_rm_watch(args: [usize; ARG_COUNT]) -> isize {
    let (fd, wd) = (args[0] as i32, args[1] as i32);
    let Ok(file) = crate::sched::current_fds().clone_at(fd) else {
        return err::EBADF;
    };
    let node = file.inode();
    let Some(instance) = node.as_inotify() else {
        return err::EINVAL;
    };
    if crate::vfs::inotify::remove_watch(instance, node.metadata().ino, wd) {
        0
    } else {
        err::EINVAL
    }
}

/// `timerfd_settime(fd, flags, new_value, old_value)` — arm, re-arm or
/// disarm the timer.
///
/// The flag vocabulary is small and its one rule is strict: the
/// cancel-on-set flag is only a word beside an absolute arm of the wall
/// clock, because only that arm can be invalidated by somebody setting the
/// clock underneath it.
pub fn handle_timerfd_settime(args: [usize; ARG_COUNT], from_user: bool) -> isize {
    let (fd, flags, new_value, old_value) = (args[0] as i32, args[1], args[2], args[3]);
    let file = match crate::sched::current_fds().clone_at(fd) {
        Ok(file) => file,
        Err(e) => return err_of(e),
    };
    let inode = file.inode();
    let Some(timer) = inode.as_timerfd() else {
        return err::EINVAL;
    };
    if flags
        & !(crate::vfs::timerfd::TFD_TIMER_ABSTIME | crate::vfs::timerfd::TFD_TIMER_CANCEL_ON_SET)
        != 0
    {
        return err::EINVAL;
    }
    let cancel_on_set = flags & crate::vfs::timerfd::TFD_TIMER_CANCEL_ON_SET != 0;
    let on_wall_clock = matches!(
        timer.clockid(),
        crate::vfs::timerfd::CLOCK_REALTIME | crate::vfs::timerfd::CLOCK_REALTIME_ALARM
    );
    if cancel_on_set && (flags & crate::vfs::timerfd::TFD_TIMER_ABSTIME == 0 || !on_wall_clock) {
        return err::EINVAL;
    }
    if new_value == 0
        || !buffer_ok(
            new_value,
            crate::vfs::timerfd::ITIMERSPEC_SIZE,
            false,
            from_user,
        )
    {
        return err::EFAULT;
    }
    // `struct itimerspec`: the interval first, the initial value second -
    // the reverse of `struct itimerval`, which is the thing a guess here
    // would hand back wrong. Each half is a `struct timespec`, seconds
    // then nanoseconds.
    let (interval, initial) = unsafe {
        let word = |offset: usize| (new_value + offset) as *const u64;
        (
            (word(0).read_unaligned(), word(8).read_unaligned()),
            (
                word(crate::vfs::timerfd::ITIMERSPEC_VALUE).read_unaligned(),
                word(crate::vfs::timerfd::ITIMERSPEC_VALUE + 8).read_unaligned(),
            ),
        )
    };
    let hz = crate::hal::TICK_HZ as u64;
    let interval_ticks = match crate::vfs::timerfd::ticks_of_timespec(interval.0, interval.1, hz) {
        Ok(ticks) => ticks,
        Err(e) => return e,
    };
    let now = crate::hal::ticks();
    // The anchor an **absolute wall** arm's deadline is a reading under: the
    // clock-set walk re-derives the deadline from it (`vfs::timerfd::clock_was_set`),
    // so a backward set pushes the timer out and a forward one past it
    // coalesces the expirations. A relative arm and a monotonic absolute one
    // carry no anchor and are untouched by a set.
    let mut wall_anchor = None;
    let deadline = if initial.0 == 0 && initial.1 == 0 {
        // The man page's disarm: a zero `it_value` is the whole spelling.
        None
    } else {
        // The value as this clock reads it, in ticks. A relative arm
        // counts from now; an absolute one names a point the clock has
        // either reached (the deadline is due) or has not.
        let at = match crate::vfs::timerfd::ticks_of_timespec(initial.0, initial.1, hz) {
            Ok(ticks) => ticks,
            Err(e) => return e,
        };
        if flags & crate::vfs::timerfd::TFD_TIMER_ABSTIME == 0 {
            Some(now.saturating_add(at))
        } else if on_wall_clock {
            // This state machine paces itself on the tick counter, so a
            // point named on the wall clock converts to ticks past the RTC
            // anchor - and one already past is a deadline of zero, which
            // the state machine counts the next time it looks. The readings
            // around it no longer share this base (`vfs::now_seconds` rides
            // the free-running counter, §13.16), so a tick the counter
            // missed can only make such a deadline *late*, never a reading
            // disagree with another. The anchor rides with the deadline so
            // a later set can move it (`§6.97`).
            let anchor = crate::hal::boot_epoch_nanos();
            wall_anchor = Some(anchor);
            let instant_ns = initial
                .0
                .saturating_mul(1_000_000_000)
                .saturating_add(initial.1);
            Some(mpos_abi::wall_instant_ticks(instant_ns, anchor, hz))
        } else {
            // The monotonic clock *is* the tick count: an absolute point
            // on it is already the number this state machine keeps.
            Some(at)
        }
    };
    let old = timer.set(
        now,
        deadline,
        wall_anchor,
        interval_ticks,
        cancel_on_set,
        flags,
    );
    if old_value != 0 {
        write_itimerspec(old_value, old, from_user);
    }
    0
}

/// `timerfd_gettime(fd, curr_value)` — what is left of the current span
/// and the interval between spans. A disarmed timer reports zeros for both.
pub fn handle_timerfd_gettime(args: [usize; ARG_COUNT], from_user: bool) -> isize {
    let (fd, curr) = (args[0] as i32, args[1]);
    let file = match crate::sched::current_fds().clone_at(fd) {
        Ok(file) => file,
        Err(e) => return err_of(e),
    };
    let inode = file.inode();
    let Some(timer) = inode.as_timerfd() else {
        return err::EINVAL;
    };
    if !buffer_ok(curr, crate::vfs::timerfd::ITIMERSPEC_SIZE, true, from_user) {
        return err::EFAULT;
    }
    write_itimerspec(curr, timer.snapshot(crate::hal::ticks()), from_user);
    0
}

/// Write the `struct itimerspec` a timer reports: interval first, then the
/// time left, each a `struct timespec` in the tick clock's own resolution.
/// `None` is the disarmed spelling, zeros throughout.
fn write_itimerspec(buf: usize, snapshot: Option<(u64, u64)>, from_user: bool) {
    if !buffer_ok(buf, crate::vfs::timerfd::ITIMERSPEC_SIZE, true, from_user) {
        return;
    }
    let hz = crate::hal::TICK_HZ as u64;
    let (remaining, interval) = snapshot.unwrap_or((0, 0));
    let (rsec, rnsec) = crate::vfs::timerfd::timespec_of_ticks(remaining, hz);
    let (isec, insec) = crate::vfs::timerfd::timespec_of_ticks(interval, hz);
    unsafe {
        let word = |offset: usize| (buf + offset) as *mut u64;
        word(0).write_unaligned(isec);
        word(8).write_unaligned(insec);
        word(crate::vfs::timerfd::ITIMERSPEC_VALUE).write_unaligned(rsec);
        word(crate::vfs::timerfd::ITIMERSPEC_VALUE + 8).write_unaligned(rnsec);
    }
}

// ---------------------------------------------------------------------------
// fallocate(2): arrange a file's storage before writing it
// ---------------------------------------------------------------------------

/// `fallocate(fd, mode, offset, len)` — lay out the storage of a byte
/// range ahead of the writes that fill it.
///
/// The default operation is real here: extending the file to the range's
/// end is what "the space is allocated" means on this kernel, and the
/// zero-filled extension `truncate(2)` gives is the contract the man page
/// spells — the size grows, and the new range reads as zeros.
/// `FALLOC_FL_KEEP_SIZE` is accepted and remembered nowhere: the write
/// that later fills the range allocates as it goes, so the promise the
/// flag makes — that writes into the range succeed — holds without it.
/// The operations that reshape or free an *interior* range are refused
/// with the errno Linux gives for a filesystem without the feature,
/// which is the honest answer from one that cannot undo a byte in place.
pub fn handle_fallocate(args: [usize; ARG_COUNT]) -> isize {
    const FALLOC_FL_KEEP_SIZE: usize = 0x01;
    const FALLOC_FL_PUNCH_HOLE: usize = 0x02;
    const FALLOC_FL_NO_HIDE_STALE: usize = 0x04;
    const FALLOC_FL_COLLAPSE_RANGE: usize = 0x08;
    const FALLOC_FL_ZERO_RANGE: usize = 0x10;
    const FALLOC_FL_INSERT_RANGE: usize = 0x20;
    const FALLOC_FL_UNSHARE_RANGE: usize = 0x40;
    const FALLOC_FL_WRITE_ZEROES: usize = 0x80;
    const RESHAPERS: usize = FALLOC_FL_PUNCH_HOLE
        | FALLOC_FL_COLLAPSE_RANGE
        | FALLOC_FL_ZERO_RANGE
        | FALLOC_FL_INSERT_RANGE
        | FALLOC_FL_WRITE_ZEROES;

    let (fd, mode, offset, len) = (args[0] as i32, args[1], args[2] as i64, args[3] as i64);
    // The descriptor is looked up first, so a missing one is `EBADF` before
    // anything else - and an **`O_PATH`** one is `EBADF` here, *before* the
    // range: measured on Linux 7.3.4 (the fa2.c probe),
    // `fallocate(O_PATH_fd, 0, -1, 4096)` is `EBADF` while the same bad offset
    // on an `O_RDONLY` descriptor is the `EINVAL` below. Every `O_PATH` shape in
    // that matrix (a bad offset, an unknown mode bit, a reshaper) answered
    // `EBADF`, so the flag is judged ahead of all of them.
    //
    // On the guest this door **wrote**: `fallocate(O_PATH|O_WRONLY_fd, 0, 0,
    // 4096)` answered 0 and grew the file from 10 bytes to 4096. The access bits
    // of an `O_PATH` word are no longer recorded (see `open_linux`'s `recorded`),
    // so `may_write` below would refuse it anyway - but the order matters,
    // because a bad range would otherwise be answered `EINVAL` for a descriptor
    // Linux refuses outright.
    let file = match crate::sched::current_fds().clone_at(fd) {
        Ok(file) => file,
        Err(e) => return err_of(e),
    };
    if file.is_path_only() {
        return err::EBADF;
    }
    if offset < 0 || len <= 0 {
        return err::EINVAL;
    }
    if mode & !(FALLOC_FL_KEEP_SIZE | FALLOC_FL_NO_HIDE_STALE | FALLOC_FL_UNSHARE_RANGE | RESHAPERS)
        != 0
    {
        // Bits outside the operation vocabulary: EOPNOTSUPP, the way Linux
        // answers a mode word from a kernel newer than it.
        return err::EOPNOTSUPP;
    }
    if mode & RESHAPERS != 0 {
        // A punch without KEEP_SIZE beside it is EINVAL before the
        // refusal for the operation itself - the man page's own pair of
        // sentences, in its own order.
        if mode & FALLOC_FL_PUNCH_HOLE != 0 && mode & FALLOC_FL_KEEP_SIZE == 0 {
            return err::EINVAL;
        }
        return err::EOPNOTSUPP;
    }
    // `fallocate` is a write to the file's block range, so a descriptor not
    // opened for writing is refused `EBADF` before the range is examined
    // (measured on the host: `fallocate(O_RDONLY)` is `EBADF` and nothing
    // changes) - the same write-mode demand `ftruncate` now makes and the
    // general "operations that write require a writable descriptor" rule.
    //
    // **Not before the range**, though: measured (`fa2.c`), an `O_RDONLY`
    // descriptor with `offset = -1` is `EINVAL`, so the range is judged first
    // and the write mode second. The `O_PATH` refusal above is the exception,
    // and it is Linux's too - a descriptor that never opened the file has no
    // *range* to be wrong about.
    if !file.may_write() {
        return err::EBADF;
    }
    // Then the file's own immutable flag - the one `chattr` bit Linux gates
    // this door on: an `i` file refuses the allocation with `EPERM` and changes
    // nothing, where an `a` file is *served*, because a range that grows the
    // file is an append and Linux does not refuse the interior case either
    // (measured, `docs/notes/probes/probe_fallocate_mode.c` J, I and K, on a
    // descriptor opened *before* the flag was set, since `open(O_RDWR)` is
    // itself `EPERM` afterwards). That is [`crate::vfs::may_modify`] and not
    // [`crate::vfs::may_alter`]: the latter would refuse an append-only file,
    // and Linux does not.
    if let Err(e) = crate::vfs::may_modify(&file.inode()) {
        return err_of(e);
    }
    match file.metadata().kind {
        // A pipe's metadata answers `File` - the vocabulary's only word for an
        // unnamed channel - and it is told apart here by the node, because its
        // answer is *not* the `ENODEV` below: measured on the host
        // (`docs/notes/probes/probe_fsize.c`), a writable pipe end answers `ESPIPE`
        // where a socket, an anon-inode descriptor and a character device all
        // answer `ENODEV`. The unwritable end never reaches this match - the
        // write-mode check above answers `EBADF`, which is Linux's own order.
        NodeKind::File if file.inode().as_pipe().is_some() => return err::ESPIPE,
        NodeKind::File => {}
        NodeKind::Dir => return err::EISDIR,
        // A FIFO is a channel, not storage: Linux answers `ESPIPE` for a
        // `fallocate` on one (measured, `docs/notes/probes/probe_fifo.c`), the same
        // refusal a pipe's writable end gets one arm above.
        NodeKind::Fifo => return err::ESPIPE,
        // A socket, an anon-inode descriptor, a character device: no byte range
        // to lay out. The man page's ENODEV line about descriptors that are
        // neither files nor directories lands here.
        _ => return err::ENODEV,
    }
    // A range past the end of what an offset can name is EFBIG, the
    // "beyond the maximum file size" of the error list, rather than a
    // wrap into a small file.
    let end = match offset.checked_add(len) {
        Some(end) => end,
        None => return err::EFBIG,
    };
    if mode & FALLOC_FL_KEEP_SIZE == 0 && end as u64 > file.metadata().size {
        return match file.inode().truncate(end as u64) {
            Ok(()) => {
                fallocate_modified(&file.inode());
                0
            }
            Err(e) => err_of(e),
        };
    }
    // Nothing about the length changes here, and the call is still a write:
    // Linux's `vfs_fallocate` ends every successful path in `file_modified`,
    // so a `KEEP_SIZE` allocation and a range already inside the file cost the
    // set-id bits and stamp the clocks exactly as a growing one does
    // (`docs/notes/probes/probe_fallocate_mode.c` B, D and E - a `4755` file stores
    // `0755` in all three, with `mtime` moved off the value `utimensat` had
    // pinned).
    fallocate_modified(&file.inode());
    0
}

/// What a successful `fallocate` does to the file besides laying out blocks:
/// Linux's `file_modified`, in its order.
///
/// Three things, and each was measured rather than assumed
/// (`docs/notes/probes/probe_fallocate_mode.c`, Linux 7.2.9, ext4 and tmpfs agreeing):
///
/// * the set-id bits go, and `CAP_FSETID` is the only thing that spares them -
///   a root caller keeps `4755` where the same call as an ordinary user stores
///   `0755` (A against H). This is [`crate::vfs::remove_privs`], the same rule
///   a write and both `truncate` doors follow;
/// * `mtime` moves, on every successful call and on none of the refused ones
///   (J: an immutable file's `EPERM` leaves the pinned `mtime` where it was),
///   and `ctime` rides with it - which is `set_times`' own promise here;
/// * `IN_MODIFY` is reported, the event a write emits.
///
/// A caller that only preallocates still changed the file: the bits say who
/// may run it and the clock says when it last changed, so "nothing was
/// written" is not a defence either of them accepts.
fn fallocate_modified(inode: &Arc<dyn crate::vfs::Inode>) {
    crate::vfs::remove_privs(inode);
    // The atime is not this call's business - a read is - so it is carried
    // through as it stands, exactly as Linux's `file_update_time` does.
    let _ = inode.set_times(inode.atime(), wall_now());
    crate::vfs::inotify::emit(inode, crate::vfs::inotify::IN_MODIFY, "");
}

// ---------------------------------------------------------------------------
// copy_file_range(2): the kernel-made copy
// ---------------------------------------------------------------------------

/// `copy_file_range(in, off_in, out, off_out, len, flags)` — copy between
/// two files without the caller's buffers in the middle.
///
/// Both descriptors must name regular files, the one EINVAL the man page
/// is explicit about; a copy across a mount is EXDEV, the same refusal
/// `link(2)` gives a cross-filesystem name, because it is the same rule -
/// a byte range belongs to the storage that serves it. The offsets are
/// in-out `loff_t *`s; a NULL one means the descriptor's own cursor, and
/// that cursor is what the copy moves.
pub fn handle_copy_file_range(args: [usize; ARG_COUNT], from_user: bool) -> isize {
    let (in_fd, off_in, out_fd, off_out, len, flags) = (
        args[0] as i32,
        args[1],
        args[2] as i32,
        args[3],
        args[4],
        args[5],
    );
    // **The two descriptors come first**, before the flags word and before the
    // length. Measured on Linux 7.3.4 (the order7.c probe):
    // `copy_file_range(999, …, flags=1)` is `EBADF` and
    // `copy_file_range(999, …, len=0)` is `EBADF`, while the same two words with
    // two good descriptors are `EINVAL` and `0`. This door judged its arguments
    // first, so a caller that handed it a bad descriptor heard about its flag
    // word instead - and an `O_PATH` descriptor, which must be refused, was
    // reached *after* both short-circuits and **copied 16 bytes** through a
    // descriptor that only names the file (measured on the guest).
    let fds = crate::sched::current_fds();
    let input = match fds.clone_at(in_fd) {
        Ok(file) => file,
        Err(e) => return err_of(e),
    };
    let output = match fds.clone_at(out_fd) {
        Ok(file) => file,
        Err(e) => return err_of(e),
    };
    // Then the two halves of `f_mode`: the source must be readable and the
    // destination writable. Measured on Linux 7.3.4
    // (the order7.c/order9.c probes): `EBADF` for a write-only
    // source and for a read-only destination, and `EBADF` for `O_PATH` on
    // either side **before** the flags word is judged - `copy_file_range(…,
    // flags=1)` over an `O_PATH` descriptor answers `EBADF`, where two ordinary
    // descriptors with the same flag answer `EINVAL`. This kernel judged flags
    // first and never asked the mode at all, so a name-only descriptor reached
    // the copy and **moved 16 bytes** (measured on the guest).
    if input.check_readable().is_err() || output.check_writable().is_err() {
        return err::EBADF;
    }
    if flags != 0 {
        return err::EINVAL;
    }
    // Then the kinds, **before** the zero length: a pipe asked for a zero-byte
    // copy is `EINVAL`, not `0` (measured, `order9.c`). Directories are their
    // own answer, `EISDIR`, rather than the general "not a regular file"
    // `EINVAL` - measured in the same run, both directions.
    for file in [&input, &output] {
        // A pipe is an anonymous channel, not a file: its read has no
        // position, and a read that would block must not be mistaken for
        // seekable storage. `copy_file_range` refuses it with EINVAL - and
        // the kind check alone cannot do that, because a pipe's metadata
        // answers `File`, the filesystem's only word for an unnamed channel.
        if file.metadata().kind == NodeKind::Dir {
            return err::EISDIR;
        }
        if file.inode().as_pipe().is_some() || file.metadata().kind != NodeKind::File {
            return err::EINVAL;
        }
    }
    if len == 0 {
        return 0;
    }
    // The positions: a caller's word when there is one, the descriptor's
    // own cursor when there is not. A negative word is not a position.
    let in_start = match splice_position(&input, off_in, from_user) {
        Ok(pos) => pos,
        Err(e) => return e,
    };
    let out_start = match splice_position(&output, off_out, from_user) {
        Ok(pos) => pos,
        Err(e) => return e,
    };
    // The man page's overlap refusal: one file, ranges that collide - the
    // one way a copy could corrupt what it is copying.
    if alloc::sync::Arc::ptr_eq(&input.inode(), &output.inode()) {
        let (a, b) = (in_start, in_start.saturating_add(len as u64));
        let (c, d) = (out_start, out_start.saturating_add(len as u64));
        if a < d && c < b {
            return err::EINVAL;
        }
    }
    // EXDEV across mounts, decided the way `st_dev` decides it: the
    // deepest mountpoint over each descriptor's label, and the labels
    // both descriptors were opened by.
    let (in_dev, _) = crate::vfs::mount::fs_of_path(
        &input
            .label()
            .unwrap_or_else(|| alloc::string::String::from("/")),
    );
    let (out_dev, _) = crate::vfs::mount::fs_of_path(
        &output
            .label()
            .unwrap_or_else(|| alloc::string::String::from("/")),
    );
    if in_dev != out_dev {
        return err::EXDEV;
    }

    let mut pos_in = in_start;
    let mut pos_out = out_start;
    let mut chunk = [0u8; 4096];
    let mut copied = 0usize;
    while copied < len {
        let want = (len - copied).min(chunk.len());
        let n = match input.inode().read_at(pos_in, &mut chunk[..want]) {
            Ok(n) => n,
            Err(e) => {
                if copied > 0 {
                    break;
                }
                return err_of(e);
            }
        };
        if n == 0 {
            break;
        }
        let w = match output.inode().write_at(pos_out, &chunk[..n]) {
            Ok(w) => w,
            Err(e) => {
                if copied > 0 {
                    break;
                }
                return err_of(e);
            }
        };
        if w == 0 {
            break;
        }
        pos_in += w as u64;
        pos_out += w as u64;
        copied += w;
    }
    // Each side's position goes home: through the caller's word when it
    // named one, into the descriptor's cursor when it did not.
    splice_finish(&input, off_in, pos_in, from_user);
    splice_finish(&output, off_out, pos_out, from_user);
    // The source was read, so a watcher on it hears `IN_ACCESS` - one record
    // per call, as Linux's `vfs_copy_file_range` reports it.
    if copied > 0 {
        notice_access(in_fd);
        // And the destination was written, so a watcher on it hears
        // `IN_MODIFY`, also one per call however many chunks the copy took -
        // measured, `docs/notes/probes/probe_inotify_modify.c` scenario N. Emitted
        // here because the copy writes through `Inode::write_at` and never
        // reaches `File::write`, the write doors' reporter.
        notice_modify(out_fd);
    }
    copied as isize
}

/// Where one side of a kernel copy starts: the caller's `loff_t` when
/// there is one, the descriptor's own cursor when there is not.
fn splice_position(
    file: &Arc<crate::vfs::File>,
    off: usize,
    from_user: bool,
) -> Result<u64, isize> {
    if off != 0 {
        if !buffer_ok(off, 8, false, from_user) {
            return Err(err::EFAULT);
        }
        let at = unsafe { (off as *const u64).read_unaligned() } as i64;
        if at < 0 {
            return Err(err::EINVAL);
        }
        Ok(at as u64)
    } else {
        Ok(file.pos())
    }
}

/// The tail of one side of a kernel copy: the new position written back
/// through the caller's word, or into the descriptor's cursor when the
/// position was the descriptor's own.
fn splice_finish(file: &Arc<crate::vfs::File>, off: usize, pos: u64, from_user: bool) {
    if off != 0 {
        if buffer_ok(off, 8, true, from_user) {
            unsafe { (off as *mut u64).write_unaligned(pos) };
        }
    } else {
        file.set_pos(pos);
    }
}

// ---------------------------------------------------------------------------
// preadv2(2) / pwritev2(2): the vectored pair with the RWF_* advice words
// ---------------------------------------------------------------------------

/// `preadv2(fd, iov, iovcnt, offset, flags)` — the vectored read at a
/// position, with the advice word. `pwritev2` is the same with the write's
/// verb.
///
/// The advice bits this kernel cannot act on are accepted — its writes
/// already reach storage, and its reads never wait for a device — and the
/// one bit it cannot honour at all, `RWF_ATOMIC`, is refused the way Linux
/// refuses it from a filesystem without atomic-write support. A flag
/// outside the vocabulary is EOPNOTSUPP, the man page's own spelling.
/// `offset` of -1 is the position-carrying form: the descriptor's own
/// cursor, moved by the call, exactly as the un-at `readv`/`writev` move
/// it. `RWF_APPEND` is a per-write O_APPEND: the end of the file,
/// wherever the offset named.
pub fn handle_preadv2(args: [usize; ARG_COUNT], from_user: bool) -> isize {
    vectored_at_position(args, from_user, false)
}

/// `pwritev2(fd, iov, iovcnt, offset, flags)` — see [`handle_preadv2`].
pub fn handle_pwritev2(args: [usize; ARG_COUNT], from_user: bool) -> isize {
    vectored_at_position(args, from_user, true)
}

fn vectored_at_position(args: [usize; ARG_COUNT], from_user: bool, writing: bool) -> isize {
    const RWF_HIPRI: usize = 0x1;
    const RWF_DSYNC: usize = 0x2;
    const RWF_SYNC: usize = 0x4;
    const RWF_NOWAIT: usize = 0x8;
    const RWF_APPEND: usize = 0x10;
    const RWF_NOAPPEND: usize = 0x20;
    const RWF_ATOMIC: usize = 0x40;
    const RWF_DONTCACHE: usize = 0x80;
    const KNOWN: usize = RWF_HIPRI
        | RWF_DSYNC
        | RWF_SYNC
        | RWF_NOWAIT
        | RWF_APPEND
        | RWF_NOAPPEND
        | RWF_ATOMIC
        | RWF_DONTCACHE;

    let (fd, (offset, flags)) = (args[0] as i32, abi::position_and_flags(args));
    if flags & !KNOWN != 0 || flags & RWF_ATOMIC != 0 {
        // Unknown advice is the man page's EOPNOTSUPP; ATOMIC is known but
        // asks for a torn-write guarantee no storage here can make.
        return err::EOPNOTSUPP;
    }
    if !crate::sched::current_fds().clone_at(fd).is_ok() {
        return err::EBADF;
    }
    if writing && flags & RWF_APPEND != 0 {
        // The append the flag spells: the end of the file is the position,
        // whatever the offset argument said.
        let size = crate::sched::current_fds()
            .clone_at(fd)
            .map(|file| file.metadata().size as i64)
            .unwrap_or(0);
        return at_position(fd, size, || handle_writev(args, from_user));
    }
    if offset == -1 {
        // The cursor-carrying spelling: no position discipline at all, the
        // plain `readv`/`writev` behaviour.
        return if writing {
            handle_writev(args, from_user)
        } else {
            handle_readv(args, from_user)
        };
    }
    io_at_position(fd, offset, args, from_user, writing)
}

// ---------------------------------------------------------------------------
// openat2(2), faccessat2(2): the extensible forms
// ---------------------------------------------------------------------------

/// `openat2(dirfd, path, how, size)` — `openat` with the extensible
/// argument struct.
///
/// The struct is three words — flags, mode, resolve — and the size word
/// is how a kernel and a caller from different eras agree on which fields
/// exist: smaller than any known version is EINVAL, larger is E2BIG, the
/// man page's own split between "your struct is too old to be real" and
/// "your struct has fields this kernel has never heard of". The resolve
/// flags this kernel's resolver cannot keep are refused EOPNOTSUPP —
/// they are promises about the *walk*, and a walk that cannot keep one
/// says so rather than pretending. `RESOLVE_CACHED` is accepted: nothing
/// here caches, which makes every walk a cached one.
pub fn handle_openat2(args: [usize; ARG_COUNT], cwd: &Arc<dyn Inode>, from_user: bool) -> isize {
    const OPEN_HOW_SIZE: usize = 24;
    const RESOLVE_NO_XDEV: usize = 0x01;
    const RESOLVE_NO_MAGICLINKS: usize = 0x02;
    const RESOLVE_NO_SYMLINKS: usize = 0x04;
    const RESOLVE_BENEATH: usize = 0x08;
    const RESOLVE_IN_ROOT: usize = 0x10;
    const RESOLVE_CACHED: usize = 0x20;

    let (dirfd, path_ptr, how, size) = (args[0] as i32, args[1], args[2], args[3]);
    if size < OPEN_HOW_SIZE {
        return err::EINVAL;
    }
    if !buffer_ok(how, OPEN_HOW_SIZE, false, from_user) {
        return err::EFAULT;
    }
    // Linux's `copy_struct_from_user`: a `size` past the known struct is
    // forward-compatible while its extra bytes are zero, and `E2BIG` only when
    // one carries a field this kernel has never heard of. Measured on Linux
    // 7.2.11: size 25 with byte 24 zero opens the file; a nonzero byte 24 is
    // `E2BIG`. The tail is bounded by one `MAX_IO` window (the worst-case rule);
    // a caller that sent more padding than that is refused as a struct larger
    // than this kernel will read whole.
    if size > OPEN_HOW_SIZE {
        let tail = size - OPEN_HOW_SIZE;
        if tail > MAX_IO {
            return err::E2BIG;
        }
        if !buffer_ok(how + OPEN_HOW_SIZE, tail, false, from_user) {
            return err::EFAULT;
        }
        for at in 0..tail {
            if unsafe { *((how + OPEN_HOW_SIZE + at) as *const u8) } != 0 {
                return err::E2BIG;
            }
        }
    }
    // The three words are `__u64`s in the struct; the flag vocabulary
    // below them is the `usize` every other open call here speaks.
    let (flags, mode, resolve) = unsafe {
        (
            (how as *const u64).read_unaligned() as usize,
            ((how + 8) as *const u64).read_unaligned() as usize,
            ((how + 16) as *const u64).read_unaligned() as usize,
        )
    };
    if resolve
        & !(RESOLVE_NO_XDEV
            | RESOLVE_NO_MAGICLINKS
            | RESOLVE_NO_SYMLINKS
            | RESOLVE_BENEATH
            | RESOLVE_IN_ROOT
            | RESOLVE_CACHED)
        != 0
    {
        return err::EINVAL;
    }
    if resolve & !RESOLVE_CACHED != 0 {
        return err::EOPNOTSUPP;
    }
    // The mode is a create's business alone, the man page's own EINVAL.
    if mode != 0 && flags & (abi::O_CREAT | abi::O_TMPFILE) == 0 {
        return err::EINVAL;
    }
    let path = match cstr_arg(path_ptr, true) {
        Ok(path) => path,
        Err(e) => return e,
    };
    let base = match base_for(dirfd, &path, cwd) {
        Ok(base) => base,
        Err(e) => return e,
    };
    open_linux(&path, flags, mode as u32, base)
}

/// `faccessat2(dirfd, path, mode, flags)` — the access check with the
/// flags the original could not take.
///
/// `AT_EACCESS` is accepted and indistinguishable: the real and effective
/// IDs are one ID here, so the two questions the flag distinguishes have
/// one answer. `AT_SYMLINK_NOFOLLOW` names the link itself and is honoured
/// the way `lstat`'s is. `AT_EMPTY_PATH` with an empty name asks about the
/// *descriptor* rather than a name (Linux 5.8 added it, and the measurement
/// agrees: `faccessat2(fd, "", F_OK, AT_EMPTY_PATH)` answers `0` for a
/// descriptor the caller owns and `EBADF` for one nothing is open on, while
/// the same flag beside a name that is really there is inert). The mode is
/// validated the way `access(2)` validates it — anything outside
/// F_OK/R_OK/W_OK/X_OK is EINVAL — and `X_OK` answers from the mode bits the
/// filesystem stores, the only bits this kernel keeps: a directory traverses,
/// a script with its bit clear does not, which is the question a shell's
/// `test -x` is asking.
pub fn handle_faccessat2(args: [usize; ARG_COUNT], cwd: &Arc<dyn Inode>) -> isize {
    let (dirfd, path_ptr, mode, flags) = (args[0] as i32, args[1], args[2], args[3]);
    if mode & !(R_OK as usize | W_OK as usize | X_OK as usize) != 0 {
        return err::EINVAL;
    }
    if flags & !(abi::AT_SYMLINK_NOFOLLOW | abi::AT_EACCESS | AT_EMPTY_PATH) != 0 {
        return err::EINVAL;
    }
    let path = match cstr_arg(path_ptr, true) {
        Ok(path) => path,
        Err(e) => return e,
    };
    // The descriptor *is* the target under `AT_EMPTY_PATH`, and only there: the
    // question is then the one the path route asks of the inode it resolved,
    // with the same identity the flags select. An empty name the caller did not
    // mark falls through to `base_for`, whose answer for it is the name's own.
    if path.is_empty() && flags & AT_EMPTY_PATH != 0 {
        return match crate::sched::current_fds().clone_at(dirfd) {
            Ok(file) => access_check(&file.inode(), mode, access_ids(flags)),
            Err(e) => err_of(e),
        };
    }
    let base = match base_for(dirfd, &path, cwd) {
        Ok(base) => base,
        Err(e) => return e,
    };
    let found = if flags & abi::AT_SYMLINK_NOFOLLOW != 0 {
        crate::vfs::resolve_no_follow_at(&path, base)
    } else {
        crate::vfs::resolve_opt(&path, Some(base))
    };
    match found {
        Ok(inode) => access_check(&inode, mode, access_ids(flags)),
        Err(e) => err_of(e),
    }
}

/// `fchmodat(dirfd, path, mode)` — the permission bits, relative to a dirfd.
///
/// The syscall takes three arguments and no flags word: what a caller wants
/// from one (`AT_SYMLINK_NOFOLLOW`, `AT_EMPTY_PATH`) goes through
/// [`handle_fchmodat2`] instead - musl and glibc both refuse those flags
/// before the kernel is ever reached, so the fourth register here holds
/// nothing a caller meant to say, and is not read.
pub fn handle_fchmodat(args: [usize; ARG_COUNT], cwd: &Arc<dyn Inode>) -> isize {
    let path = match cstr_arg(args[1], true) {
        Ok(path) => path,
        Err(e) => return e,
    };
    let base = match base_for(args[0] as i32, &path, cwd) {
        Ok(base) => base,
        Err(e) => return e,
    };
    match crate::vfs::resolve_opt(&path, Some(base)) {
        Ok(inode) => match chmod_mode(&inode, args[2] as u32) {
            Ok(mode) => {
                inode.set_mode(mode);
                crate::vfs::inotify::emit(&inode, crate::vfs::inotify::IN_ATTRIB, "");
                crate::vfs::fanotify::notice_attrib(&inode);
                0
            }
            Err(e) => e,
        },
        Err(e) => err_of(e),
    }
}

/// `fchmodat2(dirfd, path, mode, flags)` — the permission bits, relative to a
/// dirfd, with the flags word the old call never had (Linux 6.6 added the
/// call for exactly this).
///
/// `AT_SYMLINK_NOFOLLOW` names the link itself rather than what it points
/// at, and a link has no mode of its own, so one is answered `EOPNOTSUPP` -
/// while any other file is chmod'ed as asked. `AT_EMPTY_PATH` with an empty
/// name is `fchmod` by descriptor - how an installer marks a not-yet-linked
/// `O_TMPFILE` setuid before it has a name at all.
///
/// This is the call `apk` makes for every setuid or set-group-id file it
/// unpacks (`fs_fsys.c` reaches for it under `AT_SYMLINK_NOFOLLOW`), which
/// is why it exists here: without it, every package install warned
/// "failed to preserve <file>: permission" over exactly those files and
/// dropped their special bits.
pub fn handle_fchmodat2(args: [usize; ARG_COUNT], cwd: &Arc<dyn Inode>) -> isize {
    let flags = args[3];
    if flags & !(abi::AT_SYMLINK_NOFOLLOW | abi::AT_EMPTY_PATH) != 0 {
        return err::EINVAL;
    }
    let path = match cstr_arg(args[1], true) {
        Ok(path) => path,
        Err(e) => return e,
    };
    // An empty name with `AT_EMPTY_PATH` is the descriptor, not the tree.
    if path.is_empty() {
        if flags & abi::AT_EMPTY_PATH == 0 {
            return err::ENOENT;
        }
        let inode = match crate::sched::current_fds().clone_at(args[0] as i32) {
            Ok(file) => file.inode(),
            Err(e) => return err_of(e),
        };
        return match chmod_mode(&inode, args[2] as u32) {
            Ok(mode) => {
                inode.set_mode(mode);
                crate::vfs::inotify::emit(&inode, crate::vfs::inotify::IN_ATTRIB, "");
                crate::vfs::fanotify::notice_attrib(&inode);
                0
            }
            Err(e) => e,
        };
    }
    let base = match base_for(args[0] as i32, &path, cwd) {
        Ok(base) => base,
        Err(e) => return e,
    };
    let resolved = if flags & abi::AT_SYMLINK_NOFOLLOW != 0 {
        crate::vfs::resolve_no_follow_at(&path, base)
    } else {
        crate::vfs::resolve_opt(&path, Some(base))
    };
    let inode = match resolved {
        Ok(inode) => inode,
        Err(e) => return err_of(e),
    };
    // The flag can name a link; a link carries no permission bits of its
    // own, so there is nothing to change - the answer Linux gives.
    if inode.metadata().kind == NodeKind::Symlink {
        return err::EOPNOTSUPP;
    }
    match chmod_mode(&inode, args[2] as u32) {
        Ok(mode) => {
            inode.set_mode(mode);
            crate::vfs::inotify::emit(&inode, crate::vfs::inotify::IN_ATTRIB, "");
            crate::vfs::fanotify::notice_attrib(&inode);
            0
        }
        Err(e) => e,
    }
}

// ---------------------------------------------------------------------------
// The *at relatives and the legacy spellings this table has numbers for
// ---------------------------------------------------------------------------

/// `mknodat(dirfd, path, mode, dev)` — create a node, relative to a
/// dirfd. `mknod` is this at the caller's cwd.
///
/// `mknod` for a *device* node writes the pair its `dev` argument encodes into
/// the node's own `i_rdev`, and `st_rdev` reads that pair back out - which is
/// what makes a node *that* device: `/dev/null` reports `rdev 1:3`, the number
/// its own creation passed (measured on a current host). The pair is kept whole
/// rather than as the argument's word, because the two disagree for every minor
/// that does not fit in eight bits - see [`abi::new_encode_dev`], whose rules and
/// measurement this door shares.
///
/// What the number does **not** buy here is the device: no driver answers to any
/// number `mknod` can be given, because this kernel's devices are objects a
/// driver published under a name rather than entries in a table keyed by that
/// word (`/dev/null` *is* the null device; a node made here stands in front of
/// nothing). So `stat` reporting the number is honest and `open(2)` of the node
/// is Linux's own `ENXIO` for a number nobody owns - the pair of answers
/// `docs/uapi/` §5.1 item 71 claims, both measured before either was written.
pub fn handle_mknodat(args: [usize; ARG_COUNT], cwd: &Arc<dyn Inode>) -> isize {
    // The type is the first question, before the name is copied and before the
    // dirfd is looked at - Linux's `may_mknod`, measured through `syscall(2)`
    // (`docs/notes/probes/probe_mknod.c`, Linux 7.2.9): `S_IFDIR` answers `EPERM` and
    // an uncreatable type `EINVAL` even with an *empty* name, which names
    // nothing and would be `ENOENT` had the type been asked second, and the
    // same two come back over a name that already exists. `t-at-empty-name`
    // pins the other side of that order with `S_IFIFO`: the type passes this
    // check and the empty name is the next question, so `ENOENT` still wins.
    if let Err(e) = abi::mknod_type_is_creatable(args[2]) {
        return e;
    }
    let path = match cstr_arg(args[1], true) {
        Ok(path) => path,
        Err(e) => return e,
    };
    let base = match base_for(args[0] as i32, &path, cwd) {
        Ok(base) => base,
        Err(e) => return e,
    };
    let (parent, name) = match crate::vfs::split_parent(&path) {
        Ok(split) => split,
        Err(e) => return err_of(e),
    };
    let parent = match crate::vfs::resolve_opt(parent, Some(base)) {
        Ok(dir) => dir,
        Err(e) => return err_of(e),
    };
    // A name that is already there is `EEXIST` — measured on a current host,
    // through `syscall(2)` (`docs/notes/probes/probe_mknod.c`): over a node of the same
    // type, over one of a *different* type (including a type this kernel
    // refuses, which Linux serves), over a *dangling link* (the question is
    // about the name, so it is asked of the directory that holds it), and
    // through this spelling and the legacy `mknod` alike. This door answered `0`
    // and called the caller's intent its own ("the caller wanted the node, not
    // the call"), which is a success where Linux refuses.
    if crate::vfs::resolve_entry_at(name, parent.clone()).is_ok() {
        return err::EEXIST;
    }
    // The parent's bits decide whether a name may be made here, and the mode
    // arrives masked like every other create's. Linux asks this *after* the
    // existence check (`may_create` does both, in that order), and before the
    // device-node capability - measured: a device node in a directory the
    // caller may not write is `EACCES`, and one in a directory it may write is
    // `EPERM` for want of `CAP_MKNOD`.
    if let Err(e) = crate::vfs::may_create_in(&parent) {
        return err_of(e);
    }
    // The kind, once the name and its existence are settled: the position
    // `mknod_kind` answers `S_IFIFO` in (a FIFO, so the `EEXIST` above is what
    // a second `mknodat(S_IFIFO)` over its own node answers - Linux's answer
    // for a type it serves).
    let kind = match abi::mknod_kind(args[2]) {
        Ok(kind) => kind,
        Err(e) => return e,
    };
    // Linux's `CAP_MKNOD`, the position the comment above reserved for it and
    // the last question this call has: only a *device* node asks, and the
    // namespace that answers is the **initial** one - `capable()`, not the
    // caller's own. Measured as an unprivileged caller on a current host
    // (`docs/notes/probes/probe_mknod_cap.c`, Linux 7.2.9): a character or block node
    // is `EPERM`, a `S_IFREG`/`S_IFIFO`/`S_IFSOCK` node is served, the character
    // node whose `dev` is `0` (an overlayfs whiteout) is served too, and every
    // refusal above comes first - `EEXIST`, `EACCES` in a directory the caller
    // may not write, `ENOENT` for a path that is not there. Measured again from
    // inside a user namespace (`docs/notes/probes/probe_capable_scope.sh`): the
    // device-node refusal survives the namespace's capability grant, which is
    // what makes this the initial-namespace question and not the caller's.
    if abi::mknod_needs_capability(args[2], args[3])
        && !crate::sched::current_credentials().capable(crate::cred::CAP_MKNOD)
    {
        return err::EPERM;
    }
    // The number rides with the kind - `i_rdev` is written from the same
    // argument the capability question read, and only the low 32 bits of it
    // are the number (see the `mknodat` door above, whose measurement this
    // shares). Both doors are `do_mknodat`, so they are one answer written
    // twice rather than two.
    let rdev = match kind {
        crate::vfs::NodeKind::CharDev | crate::vfs::NodeKind::BlockDev => {
            Some(abi::new_decode_dev(args[3]))
        }
        _ => None,
    };
    match parent.create_with_mode(name, kind, rdev, masked_mode(args[2] as u32)) {
        Ok(created) => {
            let is_dir = created.metadata().kind == crate::vfs::NodeKind::Dir;
            crate::vfs::inotify::emit_child(&parent, crate::vfs::inotify::IN_CREATE, name, is_dir);
            let _ = created;
            0
        }
        Err(e) => err_of(e),
    }
}

/// `futimesat(dirfd, path, tv)` — the timestamps call with the dirfd the
/// future took.
///
/// A NULL `path` names the descriptor itself — the `futimens` shape — and
/// requires a real one, not `AT_FDCWD`. Timestamps are not kept, so the
/// answer is the resolution's; the `timeval`s are still validated,
/// because a caller that names a usec past a second has made a request
/// nobody would recognise as the one it meant.
pub fn handle_futimesat(args: [usize; ARG_COUNT], cwd: &Arc<dyn Inode>, from_user: bool) -> isize {
    let (dirfd, path_ptr, tvp) = (args[0] as i32, args[1], args[2]);
    let inode: Arc<dyn Inode> = if path_ptr == 0 {
        if dirfd == abi::AT_FDCWD {
            return err::EINVAL;
        }
        match crate::sched::current_fds().clone_at(dirfd) {
            Ok(file) => file.inode(),
            Err(e) => return err_of(e),
        }
    } else {
        let path = match cstr_arg(path_ptr, true) {
            Ok(path) => path,
            Err(e) => return e,
        };
        let base = match base_for(dirfd, &path, cwd) {
            Ok(base) => base,
            Err(e) => return e,
        };
        match crate::vfs::resolve_opt(&path, Some(base)) {
            Ok(inode) => inode,
            Err(e) => return err_of(e),
        }
    };
    // `futimesat` carries `struct timeval times[2]`; the microseconds are
    // validated but dropped, since an inode clock is whole seconds. A null
    // `tvp` means "now, both" - and it is also the `ATTR_TOUCH` shape of the
    // permission question, where a non-null pair names times and is
    // `ATTR_TIMES_SET` ([`TimesShape`], and `utimes`' specs have no sentinel to
    // name nothing with).
    let (atime, mtime, shape) = if tvp == 0 {
        let now = wall_now();
        (now, now, TimesShape::BothToNow)
    } else {
        if !buffer_ok(tvp, 32, false, from_user) {
            return err::EFAULT;
        }
        let (a_usec, m_usec) = unsafe {
            (
                ((tvp + 8) as *const u64).read_unaligned(),
                ((tvp + 24) as *const u64).read_unaligned(),
            )
        };
        if a_usec >= 1_000_000 || m_usec >= 1_000_000 {
            return err::EINVAL;
        }
        (
            unsafe { (tvp as *const i64).read_unaligned() } as u64,
            unsafe { ((tvp + 16) as *const i64).read_unaligned() } as u64,
            TimesShape::Setting,
        )
    };
    store_times(&inode, atime, mtime, shape)
}

/// `creat(path, mode)` — open, spelled the way the 1970s spelled it:
/// create-or-truncate, for writing. The mode is advisory exactly as
/// `open`'s is, and the file it names is the one `open` would make.
pub fn handle_creat(args: [usize; ARG_COUNT], cwd: &Arc<dyn Inode>) -> isize {
    let path = match cstr_arg(args[0], true) {
        Ok(path) => path,
        Err(e) => return e,
    };
    // O_WRONLY (1) of the access bits: the write-only the name promises.
    open_linux(
        &path,
        abi::O_CREAT | abi::O_TRUNC | 1,
        args[1] as u32,
        cwd.clone(),
    )
}

/// `utime(path, times)` — the seconds-only spelling of the timestamps
/// call. NULL `times` means now; the `utimbuf` the pointer names is two
/// `time_t`s, access time then modification time. Both spellings land on
/// [`store_times`], which is where the clocks are kept and where the two
/// questions a timestamps call asks live.
pub fn handle_utime(args: [usize; ARG_COUNT], cwd: &Arc<dyn Inode>, from_user: bool) -> isize {
    let (path_ptr, times) = (args[0], args[1]);
    if times != 0 && !buffer_ok(times, 16, false, from_user) {
        return err::EFAULT;
    }
    let path = match cstr_arg(path_ptr, true) {
        Ok(path) => path,
        Err(e) => return e,
    };
    let inode = match crate::vfs::resolve_opt(&path, Some(cwd.clone())) {
        Ok(inode) => inode,
        Err(e) => return err_of(e),
    };
    // `struct utimbuf { time_t actime; time_t modtime; }`; a null pointer sets
    // both clocks to now, exactly as `utime(path, NULL)` says - and it is the
    // two shapes of the permission question: "now" is `ATTR_TOUCH` and a pair
    // of values is `ATTR_TIMES_SET` ([`TimesShape`]). A `time_t` has no room
    // for `UTIME_OMIT`, so this spelling can never name nothing.
    let (atime, mtime, shape) = if times == 0 {
        let now = wall_now();
        (now, now, TimesShape::BothToNow)
    } else {
        (
            unsafe { (times as *const i64).read_unaligned() } as u64,
            unsafe { ((times + 8) as *const i64).read_unaligned() } as u64,
            TimesShape::Setting,
        )
    };
    store_times(&inode, atime, mtime, shape)
}

// ---------------------------------------------------------------------------
// splice(2), readahead(2), syncfs(2), syslog(2)
// ---------------------------------------------------------------------------

/// `splice(fd_in, off_in, fd_out, off_out, len, flags)` — move bytes
/// between a pipe and anything else, without a caller's buffer in the
/// middle.
///
/// One of the two descriptors must be a pipe, the man page's own rule,
/// and a pipe takes no offset: its data is a stream, and the cursor the
/// descriptor keeps is the only position it has — asking for one by
/// pointer is EINVAL. The move itself is a chunked copy through the
/// kernel; the flags are the advice bits the man page lists, accepted
/// for the same reason `poll` accepts its nonblocking one: the
/// descriptor's own flags are what govern.
/// `vmsplice(fd, iov, nr_segs, flags)` — move bytes between user memory and a
/// pipe.
///
/// The last of item 310's four census calls, and the only one whose contract is
/// about *memory*: the man page describes it as grafting pages into a pipe so a
/// later `splice` can move them without a copy. Measured on Linux 7.3.4
/// (the vms1.c/vms2.c/vms3.c probes):
///
/// * on a pipe's **write** end, the iovecs' bytes land in the pipe
///   (`vmsplice(p[1], "HELLO")` then a `read` yields `HELLO`);
/// * on a pipe's **read** end it **drains into the iovecs** (`vmsplice(p[0],
///   iov)` returns 5 and fills the buffer with `ABCDE`) - which is what the
///   implementation does however the man page is read, and the measurement is
///   the authority here;
/// * a **regular file** is `EBADF` on either side, and a missing descriptor is
///   `EBADF`;
/// * `nr_segs == 0` is 0; more than `IOV_MAX` (1024) is `EINVAL`; an unknown
///   flag bit is `EINVAL`; `SPLICE_F_GIFT` is **served** and has no additional
///   requirement (a stack buffer is fine);
/// * a **zero-length** iovec is skipped, so an array of them answers 0 - and a
///   `NULL` base with `len == 0` is served, because nothing is read from it;
/// * an unreadable/unwritable iovec base is `EFAULT`.
///
/// **The copy is a copy here.** Linux can graft the caller's pages into the pipe
/// so that a following `splice` moves them without touching the bytes;
/// `SPLICE_F_GIFT` additionally promises the caller will never write them again.
/// This kernel's pipes hold bytes rather than page references, so both shapes
/// copy - which makes `GIFT` accepted-and-ignored (the same shape `tee`'s
/// `SPLICE_F_MOVE` is) and is why the `EFAULT` question is asked *before* the
/// transfer rather than after: a page that cannot be read at all must be refused
/// even though nothing would have been shared.
pub fn handle_vmsplice(args: [usize; ARG_COUNT], from_user: bool) -> isize {
    const SPLICE_F_MOVE: usize = 0x01;
    const SPLICE_F_NONBLOCK: usize = 0x02;
    const SPLICE_F_MORE: usize = 0x04;
    const SPLICE_F_GIFT: usize = 0x08;

    let (fd, iov_ptr, nr_segs, flags) = (args[0] as i32, args[1], args[2], args[3]);
    let file = match crate::sched::current_fds().clone_at(fd) {
        Ok(file) => file,
        Err(e) => return err_of(e),
    };
    // The descriptor must be a pipe end, and the answer is `EBADF` on either
    // side - measured: a regular file is `EBADF` whether it is named as the
    // source or the sink.
    let inode = file.inode();
    let Some(pipe) = inode.as_pipe() else {
        return err::EBADF;
    };
    if flags & !(SPLICE_F_MOVE | SPLICE_F_NONBLOCK | SPLICE_F_MORE | SPLICE_F_GIFT) != 0 {
        return err::EINVAL;
    }
    let nr_segs = match abi::iov_count_verdict(nr_segs) {
        Ok(n) => n,
        Err(e) => return e,
    };
    // Which direction: a read end drains into the iovecs, a write end fills.
    // The role is the pipe's, not the caller's word, and it is what makes the
    // two halves below one door.
    let writing = pipe.role_is_write();
    if writing && file.check_writable().is_err() {
        return err::EBADF;
    }
    if !writing && file.check_readable().is_err() {
        return err::EBADF;
    }
    let iov_size = 16;
    if nr_segs != 0 && !buffer_ok(iov_ptr, nr_segs * iov_size, false, from_user) {
        return err::EFAULT;
    }
    let mut total = 0usize;
    for i in 0..nr_segs {
        let base = iov_ptr + i * iov_size;
        let (ptr, len): (usize, usize) = unsafe {
            (
                (base as *const usize).read_unaligned(),
                ((base + 8) as *const usize).read_unaligned(),
            )
        };
        let len = stream_len(len);
        if len == 0 {
            continue;
        }
        // The direction decides which side of the pointer this call may touch,
        // and the check is `buffer_ok`'s - the same one `readv`/`writev` use.
        let readable = !writing;
        if !buffer_ok(ptr, len, readable, from_user) {
            return err::EFAULT;
        }
        if writing {
            let bytes = unsafe { core::slice::from_raw_parts(ptr as *const u8, len) };
            match pipe.write_once(bytes) {
                Ok(Some(n)) => {
                    total += n;
                    if n < len {
                        break;
                    }
                }
                Ok(None) => {
                    if total > 0 {
                        break;
                    }
                    return err::EAGAIN;
                }
                Err(crate::vfs::VfsError::BrokenPipe) => {
                    if total > 0 {
                        break;
                    }
                    return err::EPIPE;
                }
                Err(e) => {
                    if total > 0 {
                        break;
                    }
                    return err_of(e);
                }
            }
        } else {
            let bytes = unsafe { core::slice::from_raw_parts_mut(ptr as *mut u8, len) };
            match pipe.read_once(bytes) {
                Ok(Some(n)) => {
                    total += n;
                    if n < len {
                        break;
                    }
                }
                // Nothing to drain and a writer still open: a blocking call
                // would park, which this door answers as `EAGAIN` for the same
                // reason `tee` does - the park belongs to the pipe's own wait.
                Ok(None) => {
                    if total > 0 {
                        break;
                    }
                    return err::EAGAIN;
                }
                Err(e) => {
                    if total > 0 {
                        break;
                    }
                    return err_of(e);
                }
            }
        }
    }
    total as isize
}

/// `io_setup(nr_events, &ctx)` — create a legacy POSIX AIO context.
///
/// The handle is written through the caller's pointer and is what every other
/// door in the family is given. Measured on Linux 7.3.4
/// (the aio.c/aio2.c probes): `io_setup(0, …)` is `EINVAL`, a
/// `NULL` pointer is `EFAULT`, and an absurd `nr_events` is `EINVAL` too.
///
/// **This is not `io_uring`.** That is a ring of shared memory (number 425,
/// served since item 115); this is a context handle, and the two families are
/// unrelated despite the shared prefix.
pub fn handle_io_setup(args: [usize; ARG_COUNT], from_user: bool) -> isize {
    let (nr_events, ctx_ptr) = (args[0], args[1]);
    if ctx_ptr == 0 || !buffer_ok(ctx_ptr, 8, true, from_user) {
        return err::EFAULT;
    }
    // Linux caps the request at a small multiple of `aio-max-nr` and answers
    // `EINVAL` for anything past it; the same numbers here are a bound on a
    // user-steered allocation, which §8.0 requires.
    if nr_events == 0 || nr_events > 0x1000 {
        return err::EINVAL;
    }
    match crate::vfs::aio::setup(nr_events, crate::sched::current_tgid().0) {
        Ok(id) => {
            unsafe { (ctx_ptr as *mut u64).write_unaligned(id) };
            0
        }
        Err(e) => err_of(e),
    }
}

/// `io_destroy(ctx)` — drop a context and its uncollected completions.
///
/// Measured: a handle that names no context is `EINVAL`, and destroying the same
/// handle twice is `EINVAL` the second time. Zero is never a live handle - the
/// counter starts at one - so a caller's uninitialized `aio_context_t` is
/// refused rather than honoured.
pub fn handle_io_destroy(args: [usize; ARG_COUNT]) -> isize {
    if crate::vfs::aio::destroy(args[0] as u64) {
        0
    } else {
        err::EINVAL
    }
}

/// `io_submit(ctx, nr, iocbs)` — submit `nr` requests.
///
/// Each `iocb` is executed **inside this call** and its completion queued (the
/// module header gives that scope and why it is still a real completion queue).
/// The door validates in Linux's order, measured
/// (the aio2.c probe): the context, then the array, then each
/// `iocb` in turn - a bad descriptor is that `iocb`'s `EBADF`, an unknown
/// opcode is `EINVAL` (opcode 99), and **a failure part-way leaves the earlier
/// requests done**, which is what Linux's answer of "the count submitted" means.
pub fn handle_io_submit(args: [usize; ARG_COUNT], from_user: bool) -> isize {
    let (ctx, nr, iocbs) = (args[0], args[1], args[2]);
    let Some(context) = crate::vfs::aio::context(ctx as u64) else {
        return err::EINVAL;
    };
    if nr > crate::vfs::aio::max_submit() {
        return err::EINVAL;
    }
    if nr == 0 {
        return 0;
    }
    if !buffer_ok(iocbs, nr * 8, false, from_user) {
        return err::EFAULT;
    }
    let mut submitted = 0isize;
    for index in 0..nr {
        let slot = iocbs + index * 8;
        let iocb_ptr = unsafe { (slot as *const usize).read_unaligned() };
        if iocb_ptr == 0 || !buffer_ok(iocb_ptr, crate::vfs::aio::IOCB_BYTES, false, from_user) {
            return if submitted > 0 {
                submitted
            } else {
                err::EFAULT
            };
        }
        if !context.has_room() {
            return if submitted > 0 {
                submitted
            } else {
                err::EAGAIN
            };
        }
        match submit_one(context.as_ref(), iocb_ptr, from_user) {
            Ok(()) => submitted += 1,
            Err(e) => {
                // A failure part-way answers the count already submitted, which
                // is Linux's contract for a batch.
                if submitted > 0 {
                    return submitted;
                }
                return e;
            }
        }
    }
    submitted
}

/// Execute one `iocb` and queue its completion.
fn submit_one(
    context: &crate::vfs::aio::AioContext,
    iocb_ptr: usize,
    from_user: bool,
) -> Result<(), isize> {
    use crate::vfs::aio;
    let read = |off: usize| unsafe { ((iocb_ptr + off) as *const u64).read_unaligned() };
    let data = read(0);
    // The offsets are **measured**, not read off the header's field order:
    // `aio_key` and `aio_rw_flags` share the word at 8 on a little-endian
    // machine, so `aio_lio_opcode` sits at **16** and `aio_fildes` at **20**,
    // not at 8 and 16. A first draft used the field order and read the opcode
    // out of `aio_rw_flags`, which made every `iocb` an unknown opcode
    // (the aio2.c probe's `offsetof` run is the reference:
    // data 0, key 8, rw_flags 12, opcode 16, reqprio 18, fildes 20, buf 24,
    // nbytes 32, offset 40, and the struct is 64 bytes).
    let opcode = unsafe { ((iocb_ptr + 16) as *const u16).read_unaligned() };
    let fildes = unsafe { ((iocb_ptr + 20) as *const i32).read_unaligned() };
    let buf = read(24);
    let nbytes = read(32);
    let offset = read(40) as i64;
    let iocb = aio::Iocb {
        data,
        opcode,
        fildes,
        buf,
        nbytes,
        offset,
    };
    // The operation is the caller's `iocb`, and the *result* is what the event's
    // `res` carries: a byte count on success, a negated errno on failure - both
    // are what Linux puts there, and it is why an `io_submit` that fails a
    // descriptor still queues an event rather than refusing the call.
    let res: i64 = match iocb.opcode {
        aio::IOCB_CMD_PREAD | aio::IOCB_CMD_PWRITE => {
            let len = stream_len(iocb.nbytes as usize);
            if len == 0 {
                0
            } else {
                let writable = iocb.opcode == aio::IOCB_CMD_PREAD;
                if !buffer_ok(iocb.buf as usize, len, writable, from_user) {
                    let _ = context.push(aio::Event {
                        data: iocb.data,
                        obj: iocb_ptr as u64,
                        res: -(err::EFAULT as i64),
                        res2: 0,
                    });
                    return Ok(());
                }
                // **A bad descriptor fails the `io_submit` itself.** Measured
                // (the aio4.c probe): `io_submit` with
                // `aio_fildes = 9999` answers `-1`/`EBADF` and queues no event -
                // a first draft queued a completion carrying `-EBADF` in `res`,
                // which is the shape for a request that *failed after being
                // accepted*, not for one the call refused. The distinction
                // matters to a caller: an event means "the request ran", so a
                // refusal dressed as an event tells it work happened.
                let file = match crate::sched::current_fds().clone_at(iocb.fildes) {
                    Ok(file) => file,
                    Err(e) => return Err(err_of(e)),
                };
                let ptr = iocb.buf as usize;
                let bytes = unsafe { core::slice::from_raw_parts_mut(ptr as *mut u8, len) };
                let answer = if writable {
                    file.inode().read_at(iocb.offset.max(0) as u64, bytes)
                } else {
                    let src = unsafe { core::slice::from_raw_parts(ptr as *const u8, len) };
                    file.inode().write_at(iocb.offset.max(0) as u64, src)
                };
                match answer {
                    Ok(n) => n as i64,
                    Err(e) => -(err_of(e) as i64),
                }
            }
        }
        // **Every other opcode is `EINVAL`, and the measurement is why this
        // list is shorter than the header suggests.** Linux 7.3.4 on this host
        // serves `PREAD` and `PWRITE` (and `PREADV` given a real iovec); it
        // answers `EINVAL` for `FSYNC`, `FDSYNC`, `POLL` and `NOOP`
        // (the aio3.c probe). A first draft served `FSYNC`,
        // `FDSYNC` and `NOOP` because their names suggest work a synchronous
        // kernel can do - and that would have been a *success* for calls Linux
        // refuses, which is the one thing `AGENTS.md` §3.2 forbids. The two
        // served opcodes are the two measured to be served.
        _ => return Err(err::EINVAL),
    };
    context
        .push(aio::Event {
            data: iocb.data,
            obj: iocb_ptr as u64,
            res,
            res2: 0,
        })
        .map_err(|_| err::EAGAIN)
}

/// `io_getevents(ctx, min_nr, nr, events, timeout)` — drain completions.
///
/// Measured (`aio2.c`): the answer is how many were taken, a `min_nr` larger
/// than what is queued still returns what *is* queued (a zero timeout), and a
/// handle naming no context is `EINVAL`.
///
/// The timeout is accepted and not waited on: this context's completions are
/// never deferred, so there is nothing to wait *for* - anything submitted has
/// already completed. A caller that asked for more than is queued gets a short
/// answer, which is Linux's own behaviour at a zero timeout.
pub fn handle_io_getevents(args: [usize; ARG_COUNT], from_user: bool) -> isize {
    let (ctx, _min_nr, nr, events) = (args[0], args[1], args[2], args[3]);
    let Some(context) = crate::vfs::aio::context(ctx as u64) else {
        return err::EINVAL;
    };
    if nr > 0x1000 {
        return err::EINVAL;
    }
    if nr == 0 {
        return 0;
    }
    if events == 0
        || !buffer_ok(
            events,
            nr * crate::vfs::aio::IO_EVENT_BYTES,
            true,
            from_user,
        )
    {
        return err::EFAULT;
    }
    let mut out = alloc::vec::Vec::new();
    let n = context.drain(nr, &mut out);
    for (index, event) in out.iter().enumerate() {
        let at = events + index * crate::vfs::aio::IO_EVENT_BYTES;
        unsafe {
            (at as *mut u64).write_unaligned(event.data);
            ((at + 8) as *mut u64).write_unaligned(event.obj);
            ((at + 16) as *mut i64).write_unaligned(event.res);
            ((at + 24) as *mut i64).write_unaligned(event.res2);
        }
    }
    n as isize
}

/// `tee(fd_in, fd_out, len, flags)` — copy a pipe's bytes into another pipe
/// **without consuming the source**.
///
/// The pair to [`handle_splice`]: a caller that wants one stream both read
/// locally and forwarded reaches for this rather than reading and writing.
/// Measured on Linux 7.3.4 (the tee1.c/tee2.c probes):
///
/// * both descriptors must be **pipes** — `len` bytes are duplicated, the
///   source is left intact and the destination gains a copy;
/// * the **input** is judged first: `tee(pipe, file)` is `EINVAL`, while
///   `tee(file, pipe)` is `EBADF` (the file cannot be a source for a call whose
///   whole point is a pipe's buffer), and `tee(file, file)` is `EBADF` on the
///   input;
/// * a missing descriptor is `EBADF` on whichever side is missing;
/// * the flag word is validated **before** the length: an unknown bit is
///   `EINVAL` even at `len == 0`;
/// * a legitimate `len == 0` answers 0;
/// * the flag vocabulary is `splice`'s — `SPLICE_F_MOVE`, `SPLICE_F_NONBLOCK`,
///   `SPLICE_F_MORE`, `SPLICE_F_GIFT` — and `NONBLOCK`/`MOVE` are both served.
///
/// The transfer itself is a **peek then a write**, which is exactly the
/// contract: nothing is taken from the source, and what the destination gets is
/// what a read *would* have handed back. `peek_once` answers the same three
/// shapes a read does (`Some(n)`, `Some(0)` for end-of-stream, `None` for "not
/// yet"), so a `tee` whose source is empty parks the way a read would - and the
/// `SPLICE_F_NONBLOCK` flag is what a caller uses to ask for `EAGAIN` instead.
pub fn handle_tee(args: [usize; ARG_COUNT], from_user: bool) -> isize {
    use crate::vfs::file::O_NONBLOCK;
    const SPLICE_F_MOVE: usize = 0x01;
    const SPLICE_F_NONBLOCK: usize = 0x02;
    const SPLICE_F_MORE: usize = 0x04;
    const SPLICE_F_GIFT: usize = 0x08;
    // `tee` reads no user pointer: its two ends are both descriptors.
    let _ = from_user;

    let (in_fd, out_fd, len, flags) = (args[0] as i32, args[1] as i32, args[2], args[3]);
    let fds = crate::sched::current_fds();
    let input = match fds.clone_at(in_fd) {
        Ok(file) => file,
        Err(e) => return err_of(e),
    };
    let output = match fds.clone_at(out_fd) {
        Ok(file) => file,
        Err(e) => return err_of(e),
    };
    // **Both mode questions come before both pipe questions**, and the
    // measurement is what says so (the tee3.c probe):
    //
    //     tee(RDWR file, pipe)    EINVAL   source readable, but not a pipe
    //     tee(WRONLY file, pipe)  EBADF    source not readable
    //     tee(pipe, RDWR file)    EINVAL   destination writable, but not a pipe
    //     tee(pipe, RDONLY file)  EBADF    destination not writable
    //     tee(pipe, WRONLY file)  EINVAL   destination writable, but not a pipe
    //
    // A draft that asked the source's mode, then the flags, then both pipe
    // questions, then the destination's mode got `tee(pipe, RDONLY file)` wrong:
    // it answered `EINVAL` for a descriptor the call should refuse as unopenable
    // for writing. The mode is the descriptor's own state and the pipe question
    // is about the node; the state is judged first, as `splice` beside it does.
    if input.check_readable().is_err() {
        return err::EBADF;
    }
    if output.check_writable().is_err() {
        return err::EBADF;
    }
    // Then the flag word, then the length - measured: `tee(bad flag, len 0)` is
    // `EINVAL`, so the word is judged even when the call would transfer nothing.
    if flags & !(SPLICE_F_MOVE | SPLICE_F_NONBLOCK | SPLICE_F_MORE | SPLICE_F_GIFT) != 0 {
        return err::EINVAL;
    }
    // Then the two pipe questions: a non-pipe on either side is `EINVAL`.
    let in_inode = input.inode();
    let in_pipe = match in_inode.as_pipe() {
        Some(pipe) => pipe,
        None => return err::EINVAL,
    };
    let out_inode = output.inode();
    let out_pipe = match out_inode.as_pipe() {
        Some(pipe) => pipe,
        None => return err::EINVAL,
    };
    if len == 0 {
        return 0;
    }
    // One peek, bounded by the request and by a buffer this stack owns. A tee of
    // a very large length is a loop, not an allocation: the caller's `len` is a
    // count of bytes and the kernel copies through a fixed scratch.
    let mut chunk = [0u8; 4096];
    let want = len.min(chunk.len());
    let peeked = match in_pipe.peek_once(&mut chunk[..want]) {
        // `Some(0)` is end-of-stream - the source's writer is gone - and reaches
        // the `peeked == 0` branch below with the same answer a `None` does.
        Ok(Some(n)) => n,
        Ok(None) => 0,
        Err(e) => {
            if let crate::vfs::VfsError::BrokenPipe = e {
                return err::EBADF;
            }
            return err_of(e);
        }
    };
    if peeked == 0 {
        // A non-blocking source with nothing to give is `EAGAIN`, which is what
        // `SPLICE_F_NONBLOCK` (or the descriptor's own `O_NONBLOCK`) asks for.
        let nonblock = flags & SPLICE_F_NONBLOCK != 0 || input.status() & O_NONBLOCK != 0;
        return if nonblock { err::EAGAIN } else { 0 };
    }
    match out_pipe.write_once(&chunk[..peeked]) {
        // No room in the destination's buffer: a blocking call would park here,
        // and this kernel's answer to a full pipe is `EAGAIN` on the non-blocking
        // path and a park on the other - the park belongs to the pipe's own wait,
        // which this door reaches through `write_once`'s refusal rather than
        // through a second copy of it.
        Ok(None) => err::EAGAIN,
        Ok(Some(n)) => n as isize,
        Err(crate::vfs::VfsError::BrokenPipe) => err::EPIPE,
        Err(e) => err_of(e),
    }
}

pub fn handle_splice(args: [usize; ARG_COUNT], from_user: bool) -> isize {
    const SPLICE_F_MOVE: usize = 0x01;
    const SPLICE_F_NONBLOCK: usize = 0x02;
    const SPLICE_F_MORE: usize = 0x04;
    const SPLICE_F_GIFT: usize = 0x08;

    let (in_fd, off_in, out_fd, off_out, len, flags) = (
        args[0] as i32,
        args[1],
        args[2] as i32,
        args[3],
        args[4],
        args[5],
    );
    if flags & !(SPLICE_F_MOVE | SPLICE_F_NONBLOCK | SPLICE_F_MORE | SPLICE_F_GIFT) != 0 {
        return err::EINVAL;
    }
    if len == 0 {
        return 0;
    }
    let fds = crate::sched::current_fds();
    let input = match fds.clone_at(in_fd) {
        Ok(file) => file,
        Err(e) => return err_of(e),
    };
    let output = match fds.clone_at(out_fd) {
        Ok(file) => file,
        Err(e) => return err_of(e),
    };
    // The two halves of `f_mode`, **before** the pipe question: measured on
    // Linux 7.3.4 (the order10.c probe), `splice` with two
    // ordinary files and a write-only input answers `EBADF` rather than the
    // `EINVAL` two non-pipe ends earn - so the mode is judged first, and the
    // answer a name-only descriptor gets is `EBADF` on either side. This door
    // read the inode directly (`Inode::read_at`/`write_at`, below) and asked
    // neither question, so on the guest `splice(O_PATH_fd -> pipe)` **moved 3
    // bytes** out of a file it was only allowed to name.
    if input.check_readable().is_err() || output.check_writable().is_err() {
        return err::EBADF;
    }
    let in_is_pipe = input.inode().as_pipe().is_some();
    let out_is_pipe = output.inode().as_pipe().is_some();
    if !in_is_pipe && !out_is_pipe {
        return err::EINVAL;
    }
    if in_is_pipe && off_in != 0 || out_is_pipe && off_out != 0 {
        return err::EINVAL;
    }

    let mut pos_in = match splice_position(&input, off_in, from_user) {
        Ok(pos) => pos,
        Err(e) => return e,
    };
    let mut pos_out = match splice_position(&output, off_out, from_user) {
        Ok(pos) => pos,
        Err(e) => return e,
    };
    let mut chunk = [0u8; 4096];
    let mut moved = 0usize;
    while moved < len {
        let want = (len - moved).min(chunk.len());
        let n = match input.inode().read_at(pos_in, &mut chunk[..want]) {
            Ok(n) => n,
            Err(e) => {
                if moved > 0 {
                    break;
                }
                return err_of(e);
            }
        };
        if n == 0 {
            break;
        }
        let w = match output.inode().write_at(pos_out, &chunk[..n]) {
            Ok(w) => w,
            Err(e) => {
                if moved > 0 {
                    break;
                }
                // A broken pipe on the output side is EPIPE *and* SIGPIPE -
                // measured on a current host (`docs/notes/probes/probe_sigpipe3.c`,
                // Linux 7.2.11: `splice` to a readerless pipe answers -1/EPIPE
                // with the handler run). A partial move that a later break
                // cut short is the pipe's own raise (`pipe::pair_ends`).
                if e == crate::vfs::VfsError::BrokenPipe {
                    raise_sigpipe(out_fd, false);
                }
                return err_of(e);
            }
        };
        if w == 0 {
            break;
        }
        pos_in += w as u64;
        pos_out += w as u64;
        moved += w;
    }
    splice_finish(&input, off_in, pos_in, from_user);
    splice_finish(&output, off_out, pos_out, from_user);
    // A file on the *input* side was read, so a watcher on it hears
    // `IN_ACCESS`; a file on the *output* side was written, so a watcher on it
    // hears `IN_MODIFY` - one record per call either way. At most one side is
    // a file, because a splice needs a pipe on one end (two pipes is the
    // pipe-to-pipe move, which reports nothing). Measured both directions in
    // `docs/notes/probes/probe_inotify_access.c` scenarios K and M, and the write
    // side again in `docs/notes/probes/probe_inotify_modify.c` scenario P. The write
    // goes through `Inode::write_at`, below `File::write`'s reporter, so the
    // one `IN_MODIFY` is said here.
    if moved > 0 {
        if !in_is_pipe {
            notice_access(in_fd);
        }
        if !out_is_pipe {
            notice_modify(out_fd);
        }
    }
    moved as isize
}

/// `readahead(fd, offset, count)` — a promise that the range is coming.
///
/// Nothing here reads lazily, so there is nothing to pull in early. That makes
/// the call pure admission, which is exactly why its admission had to be the
/// measured one: it used to be "the descriptor exists, therefore 0", and that
/// answered a write-only descriptor, a directory, a pipe and a character device
/// all with the same 0 Linux uses for a file it will really read. Measured on a
/// current host (Linux 7.2.14, the p.c/q.c/r.c/t.c/u.c probes):
///
/// * `readahead(write-only regular fd) = EBADF`, and it stays `EBADF` when the
///   offset is also bad - the mode is asked first;
/// * `readahead(dir)`, `readahead(pipe)`, `readahead(/dev/null)`,
///   `readahead(/dev/zero)` and `readahead(socket)` are all `EINVAL`: only a
///   regular file has a page cache to fill;
/// * `readahead(regular, -1, 4096) = EINVAL` and `count = 2^63 = EINVAL`, while
///   `i64::MAX` is accepted - see [`crate::syscall::linux::abi::readahead_range_verdict`];
/// * `readahead(999, -1, 4096) = EBADF`, so the descriptor is asked before the
///   range.
///
/// An `O_PATH` descriptor is `EBADF` on Linux as well; every `f*` door that
/// takes one asks [`crate::vfs::File::is_path_only`] before it acts
/// (`readahead`, `sync_file_range` and `fadvise64` below included).
pub fn handle_readahead(args: [usize; ARG_COUNT]) -> isize {
    let file = match crate::sched::current_fds().clone_at(args[0] as i32) {
        Ok(f) => f,
        Err(e) => return err_of(e),
    };
    if file.check_readable().is_err() {
        return err::EBADF;
    }
    // A pipe and a `socketpair` end report `NodeKind::File` - the filesystem's
    // vocabulary has no word for "anonymous byte channel" (`fsync` carries the
    // same note) - so the kind alone would let both through as regular files.
    let inode = file.inode();
    if inode.as_pipe().is_some() || inode.as_duplex().is_some() {
        return err::EINVAL;
    }
    if file.metadata().kind != NodeKind::File {
        return err::EINVAL;
    }
    if let Err(e) = abi::readahead_range_verdict(args[1] as i64, args[2] as i64) {
        return e;
    }
    0
}

/// `sync_file_range(fd, offset, nbytes, flags)` — flush a byte range.
///
/// Every write this kernel makes reaches its medium before the call returns, so
/// like `fsync` the flush is empty and the call is its admission. It was not
/// dispatched at all, which meant `ENOSYS` for a call Linux has answered since
/// 2.6.17, and a caller that gets `ENOSYS` there has no fallback: the whole
/// point of the call is that the caller does not have to wait for the data.
///
/// Linux's order, measured on a current host (Linux 7.2.14,
/// the p.c/q.c/r.c/s.c/u.c/v.c probes):
///
/// * a missing descriptor is `EBADF`, and `(999, flags=8)` is `EBADF` rather
///   than `EINVAL` - the descriptor comes first;
/// * then the flag word: `1|2|4` are the vocabulary and any other bit is
///   `EINVAL`, which `(pipe, flags=8) = EINVAL` proves is judged *before* the
///   descriptor's kind (the same pipe with `flags=0` answers `ESPIPE`);
/// * then the kind: a node with nothing behind it turns the call into `ESPIPE` -
///   a pipe, a socket, a character device and an anonymous inode all measure
///   `ESPIPE(29)` - while a regular file, a directory and a block device answer
///   0;
/// * a negative `offset` or `nbytes` is `EINVAL`, and so is a range whose sum
///   wraps an `i64` - `(2^62, 2^62)` is refused while `(0, i64::MAX)` and
///   `(i64::MAX, 0)` are served. That is the one place this call is stricter
///   than `readahead`, which accepts a wrapping sum.
///
/// A read-only descriptor is served, not refused: `sync_file_range` on an
/// `O_RDONLY` file answers 0, so nothing here asks about the mode. An **`O_PATH`**
/// one is `EBADF` though, and the placement is measured: Linux asks it
/// **before** the flag word and before the range - `(O_PATH, flags=8)` is
/// `EBADF` where `(O_RDONLY, flags=8)` is the `EINVAL` in
/// the order6.c probe. Here the descriptor was looked up and
/// then both verdicts ran, so a name-only descriptor with a bad flag word heard
/// `EINVAL` and a legal call heard **0** for a flush of a file it never opened.
pub fn handle_sync_file_range(args: [usize; ARG_COUNT]) -> isize {
    let file = match crate::sched::current_fds().clone_at(args[0] as i32) {
        Ok(f) => f,
        Err(e) => return err_of(e),
    };
    if file.is_path_only() {
        return err::EBADF;
    }
    if let Err(e) = abi::sync_file_range_range_verdict(args[1] as i64, args[2] as i64) {
        return e;
    }
    if let Err(e) = abi::sync_file_range_flags_verdict(args[3]) {
        return e;
    }
    // `NodeKind::File` is what a pipe and a `socketpair` end report, so the
    // kind cannot answer for them; `ESPIPE` is Linux's word for "nothing here
    // to flush" and these are the two families whose kind lies.
    let inode = file.inode();
    if inode.as_pipe().is_some() || inode.as_duplex().is_some() {
        return err::ESPIPE;
    }
    match file.metadata().kind {
        NodeKind::File | NodeKind::Dir | NodeKind::BlockDev => 0,
        NodeKind::CharDev | NodeKind::Socket | NodeKind::Fifo | NodeKind::Anon { .. } => {
            err::ESPIPE
        }
        // A symlink cannot be held open here without the traversal the open
        // already did, so its descriptor is the target's kind.
        NodeKind::Symlink => err::ESPIPE,
    }
}

/// `name_to_handle_at(dirfd, path, handle, mount_id, flags)` — the path-to-handle
/// half of the pair Linux's backup tools use to survive a rename.
///
/// No filesystem here can name an object by a handle: this kernel issues none
/// and keeps no decode table, so the honest answer for a served call is
/// `EOPNOTSUPP` — and that is exactly what Linux answers on a filesystem
/// without export operations. Measured on a current host (Linux 7.2.14,
/// the p.c/q.c/r.c/t.c/u.c/v.c probes):
///
/// * `procfs`, which has none, answers `EOPNOTSUPP(95)` for **every** buffer
///   size (0, 1 and 128 bytes measured) and leaves the caller's `handle_bytes`
///   exactly as it sent it, where `tmpfs`, which does export, answers
///   `EOVERFLOW(75)` and writes back the size it needs. The size question is
///   only reachable on a filesystem that can answer it, so this door never
///   asks it — it must not invent an `EOVERFLOW` for a size it has none of;
/// * the flag word is judged before the descriptor: `0x100` and `0x800` are
///   `EINVAL` even through a `dirfd` nothing is open on (`999, flags=0x100`
///   measured `22`, not `9`);
/// * then the name: `EBADF` for a bad `dirfd`, `EFAULT` for a null or
///   unreadable one, `ENOENT` for a name nothing answers to;
/// * and then the refusal, **before either output pointer is looked at**: on
///   `procfs` a null `handle`, a null `mount_id` and a pointer at `1` all
///   answer `EOPNOTSUPP`, where on `tmpfs` the same three are `EFAULT`. A
///   filesystem that has no handle to give never writes one, so it never
///   validates the place the caller wanted it put - the pointer is only a
///   question for a filesystem that can answer it. (The name still comes
///   first: `/no/such` with a null `handle` is `ENOENT`, not `EOPNOTSUPP`.)
///
/// `ENOSYS` was the wrong answer here, and worse than useless: it tells a
/// backup tool that the kernel predates the call, where `EOPNOTSUPP` tells it
/// the truth the tool already knows how to handle — this filesystem cannot
/// name handles, so fall back to walking paths. The two answers lead the same
/// caller down different roads.
pub fn handle_name_to_handle_at(args: [usize; ARG_COUNT], _from_user: bool) -> isize {
    let (dirfd, path_ptr, handle, mount_id, flags) =
        (args[0] as i32, args[1], args[2], args[3], args[4]);
    if let Err(e) = abi::name_to_handle_at_flags_verdict(flags) {
        return e;
    }
    let path = match cstr_arg(path_ptr, true) {
        Ok(path) => path,
        Err(e) => return e,
    };
    let cwd = crate::sched::current_cwd();
    let base = match base_for(dirfd, &path, &cwd) {
        Ok(base) => base,
        Err(e) => return e,
    };
    if let Err(e) = crate::vfs::resolve_opt(&path, Some(base)) {
        return err_of(e);
    }
    // Neither output pointer is touched: a filesystem with no handle to give
    // does not validate where one would go (measured - a null `handle`, a null
    // `mount_id` and `(handle = 1)` all answer `EOPNOTSUPP` on `procfs`, and
    // all three are `EFAULT` on `tmpfs`, where the write is about to happen).
    let _ = (handle, mount_id);
    err::EOPNOTSUPP
}

/// `open_by_handle_at(mount_fd, handle, flags)` — the other half, and the one
/// that cannot be served at all: a handle is a thing this kernel never issues,
/// so there is nothing a caller could have been handed to open.
///
/// The order before that answer is Linux's, measured on a current host
/// (Linux 7.2.14, the p.c/q.c/s.c probes):
///
/// * a handle whose `handle_bytes` is 0 is `EINVAL`, before the privilege and
///   before the mount descriptor;
/// * then the privilege: `CAP_DAC_READ_SEARCH` is the capability that opens by
///   handle, and without it every shape answers `EPERM(1)` — measured for a
///   valid tmpfs handle and for two fabricated ones, and a root inside a user
///   namespace is refused as well, so the check is against the initial
///   namespace rather than the caller's;
/// * then the mount descriptor: `EBADF` for one nothing is open on.
///
/// With the capability, Linux's answer for a handle its filesystem cannot
/// decode is `ESTALE(116)`; this kernel answers `EOPNOTSUPP`. That divergence
/// is deliberate and recorded (`docs/notes/` §6.140): the decode path is
/// unreachable here because no handle exists to decode, and `ESTALE` would
/// claim a staleness this kernel never observed.
pub fn handle_open_by_handle_at(args: [usize; ARG_COUNT], from_user: bool) -> isize {
    let (mount_fd, handle) = (args[0] as i32, args[1]);
    if handle == 0 || !buffer_ok(handle, 4, false, from_user) {
        return err::EFAULT;
    }
    // The caller's own `handle_bytes`: Linux reads it before it asks anything
    // else, including the capability.
    let bytes = unsafe { (handle as *const u32).read_unaligned() };
    if bytes == 0 {
        return err::EINVAL;
    }
    if !crate::sched::current_credentials().capable(crate::cred::CAP_DAC_READ_SEARCH) {
        return err::EPERM;
    }
    if let Err(e) = crate::sched::current_fds().clone_at(mount_fd) {
        return err_of(e);
    }
    err::EOPNOTSUPP
}

/// `syncfs(fd)` — flush the filesystem one descriptor belongs to. Every
/// write here already reached its storage — ramfs and ext2 write through —
/// so the flush is empty; the call still owes the descriptor check, and there
/// are **two** of them.
///
/// Measured on Linux 7.3.4 (the gaps.c probe): a missing
/// descriptor is `EBADF`, an **`O_PATH`** one is `EBADF` too, and a **pipe** is
/// **served with 0**. The last row is the surprise and it is why the check
/// cannot be "is this a file": Linux's `syncfs` is
/// `fdget(fd)` then `sync_filesystem(file_inode(file)->i_sb)`, and a pipe's
/// file has an `i_sb` — so it answers 0 for something with nothing to flush.
/// An `O_PATH` descriptor is refused by `fdget` itself, which is the whole rule.
pub fn handle_syncfs(args: [usize; ARG_COUNT]) -> isize {
    let file = match crate::sched::current_fds().clone_at(args[0] as i32) {
        Ok(file) => file,
        Err(e) => return err_of(e),
    };
    if file.is_path_only() {
        return err::EBADF;
    }
    // The flush itself: a node that has storage behind it names the filesystem
    // to ask. A pipe, a socket and an anonymous inode have none - Linux answers
    // 0 for them because the `i_sb` they borrow is the anonymous one, and
    // flushing it is a no-op - so the kinds whose `st_mode` denies storage are
    // the ones that skip the question. Before the cache held edits this arm was
    // a bare `0` for every kind, which was the same sentence as `sync(2)`'s
    // (`docs/notes/` §3.37).
    match file.metadata().kind {
        NodeKind::File | NodeKind::Dir | NodeKind::Symlink | NodeKind::BlockDev => {
            if let Some(fs) = crate::vfs::mount::global().fs_serving_inode(&file.inode()) {
                fs.sync();
            }
            0
        }
        NodeKind::CharDev | NodeKind::Socket | NodeKind::Fifo | NodeKind::Anon { .. } => 0,
    }
}

/// `syslog(type, buf, len)` — the kernel log, `klogctl`'s door.
///
/// The types are numbers; the man page says so itself. The reads are the
/// heart of it: type 2 takes what is there and it is gone — the one a
/// `klogd` parks in, waiting for the kernel to speak; type 3 reads the
/// tail without consuming, the one `dmesg` makes; type 4 reads and then
/// empties. Clearing (5) empties; the counters (9, 10) are the numbers a
/// reader sizes itself by. The console-loglevel games (0, 1, 6, 7, 8)
/// are accepted: this kernel has one loglevel — everything — and one
/// user.
pub fn handle_syslog(args: [usize; ARG_COUNT], from_user: bool) -> isize {
    // The capability gate Linux puts *before everything*: a caller without
    // `CAP_SYSLOG` answers `EPERM` even for a type it would otherwise refuse
    // (host-measured: the container's unknown type 99 came back `EPERM`, not
    // `EINVAL`, `NOTES.md` §15.11 batch 29). The check is first for exactly
    // that ordering, and the namespace it asks is the **initial** one - measured
    // (`docs/notes/probes/probe_capable_scope.sh`): a user-namespace root, holding the
    // whole set in its own namespace, is still refused the ring's size.
    if !crate::sched::current_credentials().capable(crate::cred::CAP_SYSLOG) {
        return err::EPERM;
    }
    const READ: usize = 2;
    const READ_ALL: usize = 3;
    const READ_CLEAR: usize = 4;
    const CLEAR: usize = 5;
    const CONSOLE_LEVEL: usize = 8;
    const SIZE_UNREAD: usize = 9;
    const SIZE_BUFFER: usize = 10;

    let (kind, bufp, len) = (args[0], args[1], args[2] as i64);
    match kind {
        // Open, close, console off and on: bookkeeping for a loglevel
        // this kernel does not keep.
        0 | 1 | 6 | 7 => 0,
        CONSOLE_LEVEL => {
            if !(1..=8).contains(&len) {
                return err::EINVAL;
            }
            0
        }
        READ => {
            if bufp == 0 || len < 0 {
                return err::EINVAL;
            }
            if !buffer_ok(bufp, len as usize, true, from_user) {
                return err::EFAULT;
            }
            // The destructive read waits until there is something to
            // take, and a signal that would run a handler is a way out of
            // the wait the man page spells EINTR. The cell is how a
            // condition hands a whole read back out of an `Fn`.
            let taken_cell = core::cell::RefCell::new(alloc::vec::Vec::new());
            let answer = crate::sched::block_until_nanos(
                || {
                    *taken_cell.borrow_mut() = crate::console::dmesg_take(len as usize);
                    !taken_cell.borrow().is_empty()
                },
                u64::MAX,
            );
            match answer {
                crate::sched::WaitEnd::Interrupted => return err::EINTR,
                crate::sched::WaitEnd::Deadline => return 0,
                crate::sched::WaitEnd::Condition => {}
            }
            let taken = taken_cell.into_inner();
            unsafe {
                core::ptr::copy_nonoverlapping(taken.as_ptr(), bufp as *mut u8, taken.len());
            }
            taken.len() as isize
        }
        READ_ALL | READ_CLEAR => {
            if bufp == 0 || len < 0 {
                return err::EINVAL;
            }
            if !buffer_ok(bufp, len as usize, true, from_user) {
                return err::EFAULT;
            }
            let log = crate::console::dmesg_snapshot();
            let n = log.len().min(len as usize);
            let start = log.len() - n;
            unsafe { core::ptr::copy_nonoverlapping(log[start..].as_ptr(), bufp as *mut u8, n) };
            if kind == READ_CLEAR {
                crate::console::dmesg_clear();
            }
            n as isize
        }
        CLEAR => {
            crate::console::dmesg_clear();
            0
        }
        SIZE_UNREAD => crate::console::dmesg_snapshot().len() as isize,
        SIZE_BUFFER => crate::console::dmesg_capacity() as isize,
        _ => err::EINVAL,
    }
}
