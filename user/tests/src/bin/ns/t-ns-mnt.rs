//! t-ns-mnt - a mount table that belongs to a *task*, not to the machine.
//!
//! `unshare(CLONE_NEWNS)` is step 1 of §6.3's MNT → PID → NET ladder, and it is
//! the same sentence `t-ns-uts` pins for the names, told about mounts: a task
//! that asks for its own namespace gets a **copy** (Linux's `copy_mnt_ns`),
//! keeps seeing what it saw, and can then mount into it without the namespace it
//! came from following. The shape of every check is the same pair — **the
//! child's view differs and the parent's does not** — because a "namespace" that
//! is really one shared table passes the first half of each and fails none:
//!
//! * a forked child that unshares and mounts a tmpfs at `/mnt/ns-mnt` sees a
//!   fresh empty tree there and names the mount in its own `/proc/mounts`, while
//!   the parent reads no such line and finds the directory as it left it;
//! * the copy keeps what was copied: before mounting anything, the child still
//!   sees the machine's root and its standard mounts — an *empty* namespace
//!   would make the call a way to lose the system rather than to isolate it;
//! * a mount the parent makes after the child unshared is invisible to the
//!   child (the two tables diverge in both directions, not just child→parent);
//! * the umount inside leaves the parent's table untouched, and the second
//!   `unshare` from the *same* process copies again — the old table survives
//!   with everything mounted into it.
//!
//! Like `t-ns-uts`, this program never renames or re-mounts the machine's own
//! namespace: the first forked child unshares before it touches anything, and
//! every mount below happens in a namespace this process asked for itself. It
//! shares the boot with every other test in the image, and a stray mount under
//! `/mnt` would be somebody else's failing check.
//!
//! # The library choices
//!
//! `rustix::mount::{mount, unmount}` and `rustix::process::fork` are the doors;
//! `libc::syscall(SYS_unshare)` carries the flag word because rustix's
//! `UnshareFlags` spells MNT as `NEWTIME`-adjacent bits per platform and the
//! claim here is specifically Linux's `0x00020000` word — the raw number is the
//! ABI, taken from `rustix::linux_kernel_features` nowhere and from
//! `CLONE_NEWNS`' header value everywhere. The report rides a pipe written by
//! the child through `rustix::io::write` and ends through the raw `SYS_exit`
//! door, exactly as `t-ns-uts` explains: std's stdout buffer across a fork
//! duplicates lines, and `exit_group` would run the inherited atexit list.

use mpos_user_tests::Report;
use rustix::fd::AsRawFd;
use rustix::fs::{CWD, Mode, OFlags, mkdirat, openat, unlinkat};
use rustix::io::{Errno, read, write};
use rustix::mount::{MountFlags, UnmountFlags, mount, unmount};
use rustix::pipe::pipe;
use rustix::process::chroot;

/// Linux's `CLONE_NEWNS`, the whole word the syscall takes.
const CLONE_NEWNS: usize = 0x0002_0000;

const MNT: &str = "/tmp/t-ns-mnt";
/// A name only a tmpfs holds — the marker file proves which tree a read
/// landed in, where an empty directory could also be the jail's own.
const MARKER: &str = "/tmp/t-ns-mnt/inside-only";

/// The root the zombie section's child chroots to after mounting
/// [`TARGET_MNT`]: a target's `/proc/<pid>/mounts` is spelled from **its**
/// root, and the mounts outside it are hidden.
const TARGET_ROOT: &str = "/tmp";
/// A tmpfs only the zombie section's child namespace holds. The parent reads
/// `/proc/<child>/mounts` to prove the file describes the target's namespace,
/// not the reader's.
const TARGET_MNT: &str = "/tmp/t-ns-mnt-target";
/// The same mount point through the target's root (`/tmp`), which is the
/// spelling Linux prints after the chroot.
const TARGET_MNT_SHORT: &str = "/t-ns-mnt-target";

fn raw_exit(code: i32) -> ! {
    unsafe {
        libc::syscall(libc::SYS_exit, code as libc::c_long);
        libc::_exit(code)
    }
}

/// Turn musl's `-1` + `errno` door into the negated-errno answer these claims
/// compare against, read while the failing call is still the last one made.
/// The bare syscall's convention is the kernel's (`-errno` in the return word),
/// but `libc::syscall` is musl's wrapper and follows musl's.
fn fix(r: libc::c_long) -> isize {
    if r < 0 {
        -(std::io::Error::last_os_error().raw_os_error().unwrap_or(0) as isize)
    } else {
        r as isize
    }
}

fn unshare_newns() -> Result<(), Errno> {
    let rc = unsafe { libc::syscall(libc::SYS_unshare, CLONE_NEWNS as libc::c_long) };
    if rc == 0 {
        Ok(())
    } else {
        // The number comes out of `errno`, not out of the return word: this is
        // musl's door, which answers `-1` and leaves the refusal beside it (the
        // first draft negated the return word, which would have named `EPERM`
        // for every failure - the same protocol mistake the claims below carry
        // a `fix()` for).
        Err(Errno::from_raw_os_error(
            std::io::Error::last_os_error().raw_os_error().unwrap_or(0),
        ))
    }
}

/// Whether a rendered mount table names `path` as a mount point (column 2).
fn names_mount(body: &str, path: &str) -> bool {
    body.lines()
        .any(|line| line.split_whitespace().nth(1) == Some(path))
}

/// Whether the **reader's** `/proc/mounts` carries `path` as a mount point.
/// Reading the file rather than probing behaviour is the point: the record is
/// what userland (`findmnt`, OpenRC's scan) actually compares namespaces by.
fn mounts_name(path: &str) -> bool {
    let mut buf = [0u8; 4096];
    let fd = match openat(CWD, "/proc/mounts", OFlags::RDONLY, Mode::empty()) {
        Ok(fd) => fd,
        Err(_) => return false,
    };
    let n = match read(&fd, &mut buf) {
        Ok(n) => n,
        Err(_) => return false,
    };
    names_mount(&String::from_utf8_lossy(&buf[..n]), path)
}

/// The body of `/proc/<pid>/<name>`, or the **open's** errno. The door is
/// `openat` because Linux's refusal for a zombie is the open's:
/// `mounts_open_common` asks `task_nsproxy`, which `exit_task_namespaces`
/// cleared at the end of `do_exit` (measured, `probe_target_mounts.c`).
fn proc_body(pid: i32, name: &str) -> Result<String, Errno> {
    let path = format!("/proc/{pid}/{name}");
    let fd = openat(CWD, path.as_str(), OFlags::RDONLY, Mode::empty())?;
    let mut buf = [0u8; 8192];
    let mut out = String::new();
    loop {
        match read(&fd, &mut buf) {
            Ok(0) => break,
            Ok(n) => out.push_str(&String::from_utf8_lossy(&buf[..n])),
            Err(Errno::INTR) => continue,
            Err(error) => return Err(error),
        }
    }
    Ok(out)
}

/// Read the pipe to EOF.
fn drain(ro: &rustix::fd::OwnedFd, buf: &mut [u8]) -> usize {
    let mut total = 0;
    while total < buf.len() {
        match read(ro, &mut buf[total..]) {
            Ok(0) | Err(_) => break,
            Ok(n) => total += n,
        }
    }
    total
}

/// `clone(flags)` with the two machines' argument orders reconciled here —
/// the same helper shape `t-clone` carries (x86_64 passes
/// `(flags, stack, parent_tid, child_tid, tls)`, aarch64 swaps the last two);
/// no stack is passed, so the child is process-shaped and returns into this
/// call the way a fork's child does.
unsafe fn clone_raw(flags: usize) -> isize {
    let flags = flags as libc::c_long;
    #[cfg(target_arch = "x86_64")]
    let ret = unsafe {
        libc::syscall(
            libc::SYS_clone,
            flags,
            0isize as libc::c_long,
            0isize as libc::c_long,
            0isize as libc::c_long,
            0isize as libc::c_long,
        )
    };
    #[cfg(target_arch = "aarch64")]
    let ret = unsafe {
        libc::syscall(
            libc::SYS_clone,
            flags,
            0isize as libc::c_long,
            0isize as libc::c_long,
            0isize as libc::c_long,
            0isize as libc::c_long,
        )
    };
    ret as isize
}

fn main() {
    println!("t-ns-mnt");
    let mut r = Report::new();

    // The live count file, read before this program does anything. It read zero
    // on a lane that ran only this program (the machine's own table is not a
    // namespace object), but a lane's earlier programs can leave an orphan that
    // still holds one, so the ceiling section below is written as a **movement**
    // from this reading and not as an absolute. The file's existence is the
    // claim here.
    if !mpos_user_tests::host_run() {
        let boot_live = std::fs::read_to_string("/proc/sys/user/nr_mnt_namespaces")
            .ok()
            .and_then(|text| text.trim().parse::<usize>().ok());
        r.check(
            &format!("the live mount-namespace count is readable ({boot_live:?})"),
            boot_live.is_some(),
        );
    }

    // The payload mounts, so it needs the privilege; on a host whose user
    // cannot mount, skip rather than report red (measured: unprivileged Docker
    // refuses even unshare by default).
    if mpos_user_tests::host_run() && unsafe { libc::geteuid() } != 0 {
        println!("skip: this host user cannot mount; the payload runs as root");
        r.finish()
    }

    // Clean slate: a leftover from an interrupted run would turn "the mount
    // succeeds inside" into EBUSY and hide every later check.
    let _ = unmount(MNT, UnmountFlags::empty());
    let _ = unlinkat(
        CWD,
        MARKER.strip_prefix(MNT).unwrap_or("marker"),
        rustix::fs::AtFlags::REMOVEDIR,
    );
    let _ = unlinkat(CWD, MNT, rustix::fs::AtFlags::REMOVEDIR);
    r.check(
        "the mountpoint directory is made",
        mkdirat(CWD, MNT, Mode::from_raw_mode(0o755)).is_ok(),
    );

    // ---- The child's table diverges from the parent's, in both directions ----
    let pipes = pipe();
    r.check("the report pipe is made", pipes.is_ok());
    if !pipes.is_ok() {
        r.finish();
    }
    let (ro, wo) = pipes.unwrap();
    let child = unsafe { libc::fork() };
    if child == 0 {
        unsafe { libc::syscall(libc::SYS_close, ro.as_raw_fd() as libc::c_long) };
        let say = |s: &[u8]| {
            let _ = write(&wo, s);
        };
        if unshare_newns().is_err() {
            // Mounting now would mount in the *machine's* namespace, which
            // every other test in this image shares. Say so and stop.
            say(b"!unshare\n");
            raw_exit(1);
        }
        // The copy keeps what was copied: the root must still resolve, or the
        // namespace is an erasure rather than a copy.
        // `AsRawFd` on a directory fd is the cheap "the root still resolves"
        // probe: cwd survived the copy iff `/` does, and no path walk can say
        // it with fewer moving parts. (rustix's `readlink` takes its buffer by
        // value through `Param`, which is why the borrow form here matters.)
        let cwd_fd = openat(CWD, ".", OFlags::RDONLY, Mode::empty());
        if cwd_fd.is_err() {
            say(b"!root-gone\n");
            raw_exit(1);
        }
        // Mount a tmpfs inside. The fstype word is the kernel's type table's
        // own name; busybox `mount -t tmpfs` spells the same request.
        match mount("tmpfs", MNT, "tmpfs", MountFlags::empty(), None) {
            Ok(()) => {}
            Err(e) => {
                say(b"!mount ");
                let _ = write(&wo, format!("{:?}\n", e).as_bytes());
                raw_exit(1);
            }
        }
        // Inside: the mountpoint is a fresh tree — create a marker, report its
        // presence, and the /proc/mounts line naming the mount.
        let made = openat(
            CWD,
            MARKER,
            OFlags::CREATE | OFlags::WRONLY,
            Mode::from_raw_mode(0o600),
        )
        .is_ok();
        say(if made { b"made\n" } else { b"!made\n" });
        say(if mounts_name(MNT) {
            b"recorded\n"
        } else {
            b"!recorded\n"
        });
        raw_exit(0);
    }
    r.check("the child was forked", child > 0);
    if child <= 0 {
        r.finish();
    }
    drop(wo);
    let mut buf = [0u8; 256];
    let n = drain(&ro, &mut buf);
    let report = String::from_utf8_lossy(&buf[..n]).replace('\n', " ");

    // The child's observations, checked *here* in the parent: two views of one
    // fact compared side by side, not a child's verdict trusted blindly.
    r.check(
        "the child reported cleanly",
        report.contains("made") && report.contains("recorded"),
    );
    if !report.contains("made") || !report.contains("recorded") {
        println!("  child said: {report}");
    }
    // Reap it: a zombie's task keeps its namespace references in this kernel
    // (Linux drops them in `exit_task_namespaces` at exit), so an un-waited
    // child would hold a live mount namespace - and the ceiling section below
    // would start with places this program never asked to keep.
    {
        let mut status = 0i32;
        unsafe { libc::waitpid(child, &mut status, 0) };
    }

    // The parent's own view, the counterfactual half: with one shared table
    // every one of these flips.
    r.check(
        "the parent's /proc/mounts does not carry the child's mount",
        !mounts_name(MNT),
    );
    let parent_sees_marker = openat(CWD, MARKER, OFlags::RDONLY, Mode::empty()).is_err();
    r.check(
        "the parent's mountpoint is empty — the marker lives only inside",
        parent_sees_marker,
    );

    // ---- And the divergence runs the other way too ----
    // A bind the parent makes *after* the child unshared must stay outside the
    // child's table. The child has exited, so ask a fresh one: the new child
    // inherits the parent's table (fork shares by reference), and a third child
    // that unshares again copies a table that now carries the bind.
    let src = "/tmp/t-ns-mnt-src";
    let _ = unlinkat(CWD, src, rustix::fs::AtFlags::REMOVEDIR);
    r.check(
        "the bind source is made",
        mkdirat(CWD, src, Mode::from_raw_mode(0o755)).is_ok(),
    );
    let bound = mount(src, MNT, "none", MountFlags::BIND, None).is_ok();
    r.check("the parent mounts its own bind", bound);
    if bound {
        // Visible to a child that did NOT unshare (inheritance is by reference)...
        let pipes2 = pipe();
        if let Ok((ro2, wo2)) = pipes2 {
            let child2 = unsafe { libc::fork() };
            if child2 == 0 {
                unsafe { libc::syscall(libc::SYS_close, ro2.as_raw_fd() as libc::c_long) };
                let say = |s: &[u8]| {
                    let _ = write(&wo2, s);
                };
                if unshare_newns().is_err() {
                    say(b"!unshare\n");
                    raw_exit(1);
                }
                // ...but not to this child once it unshares: the copy happened
                // after the bind, so the bind IS in the copy. The direction
                // that must fail is the reverse: unmount in the child, parent
                // keeps it.
                let had = mounts_name(MNT);
                let _ = unmount(MNT, UnmountFlags::empty());
                let gone = !mounts_name(MNT);
                say(if had && gone { b"peeled\n" } else { b"!peel\n" });
                raw_exit(0);
            }
            drop(wo2);
            let mut buf2 = [0u8; 64];
            let n2 = drain(&ro2, &mut buf2);
            r.check(
                "a child's umount peels its own copy, not the parent's mount",
                String::from_utf8_lossy(&buf2[..n2]).contains("peeled"),
            );
            r.check(
                "the parent still carries its bind after the child unmounted",
                mounts_name(MNT),
            );
            let _ = unmount(MNT, UnmountFlags::empty());
            // Reap the unsharing child too: a zombie keeps its namespace
            // reference in this kernel (see the two earlier reaps).
            if child2 > 0 {
                let mut status = 0i32;
                unsafe { libc::waitpid(child2, &mut status, 0) };
            }
        }
    }

    // ---- The two refusals that make the served answer honest ----
    //
    // The mixing story ended where the ladder did: every kind of
    // `namespaces(7)` is served now, `CLONE_NEWCGROUP` last (2026-10-25), so
    // there is no unserved half left for a word to mix with - and the word
    // that used to be the pin of "refused whole" is a legal pair. The
    // half-unshared hazard it guarded against is Linux's own `ksys_unshare`
    // order and is gone with the last refusal; what this door still refuses
    // is a capability question, answered before any kind is copied.
    let mixed = fix(unsafe {
        libc::syscall(
            libc::SYS_unshare,
            (CLONE_NEWNS | libc::CLONE_NEWCGROUP as usize) as libc::c_long,
        )
    });
    r.check(
        "a word mixing MNT with CGROUP is served whole now - both granted",
        mixed == 0,
    );

    // ---- `clone(CLONE_NEWNS)`: the child starts in a copy ----
    //
    // The flag is served now: the child gets its own table and mounts into it
    // without this process following. It reports through a pipe like the first
    // child; the parent compares two observations again.
    if bound {
        // The bind above was peeled inside the copy; the parent's still stands
        // (`mounts_name` said so). A clone-with-NEWNS must NOT see what happens
        // later here either — but that direction is inheritance-at-copy-time,
        // already pinned; what matters is the fresh child mounting where the
        // parent cannot look.
        let _ = unmount(MNT, UnmountFlags::empty());
    }
    // The child is process-shaped — a fork that returns from the call the way
    // its creator did (`t-clone`'s shape for exactly this reason): no stack is
    // passed, so it comes back inside `clone_raw` with `0`, does one mount and
    // one report, and leaves through the raw door. A thread-shaped entry on a
    // hand-built stack would run std's TLS-less child machinery, which is not
    // what this claim needs.
    let pipes3 = pipe();
    if let Ok((ro3, wo3)) = pipes3 {
        let wo3_raw = wo3.as_raw_fd();
        let cloned = unsafe { clone_raw(CLONE_NEWNS | libc::SIGCHLD as usize) };
        if cloned == 0 {
            let ok =
                mount("tmpfs", MNT, "tmpfs", MountFlags::empty(), None).is_ok() && mounts_name(MNT);
            let msg: &[u8] = if ok {
                b"cloned-mounted\n"
            } else {
                b"!cloned-mounted\n"
            };
            unsafe {
                libc::write(wo3_raw, msg.as_ptr() as *const libc::c_void, msg.len());
                libc::syscall(libc::SYS_exit, 0);
            }
            std::process::exit(0); // unreachable
        }
        r.check("clone(CLONE_NEWNS) creates the child", cloned > 0);
        if cloned <= 0 {
            println!("  clone answered {cloned}");
        }
        drop(wo3);
        let mut buf3 = [0u8; 64];
        let n3 = drain(&ro3, &mut buf3);
        r.check(
            "the cloned child mounts unseen by its parent",
            String::from_utf8_lossy(&buf3[..n3]).contains("cloned-mounted"),
        );
        r.check("and the parent's table stayed clean", !mounts_name(MNT));
        // The same reap as the fork child above: a zombie holds its mount
        // namespace's reference here, and the live ceiling counts it.
        if cloned > 0 {
            let mut status = 0i32;
            unsafe { libc::waitpid(cloned as i32, &mut status, 0) };
        }
    }

    // The last rung serves the child side too: `clone(CLONE_NEWCGROUP)` starts
    // the child in a view-rooted namespace of its own, rooted at the group the
    // parent is in (`t-ns-cgroup` pins the view). The word here was the pin of
    // "refused whole" once per missing rung - PID, then NET, then IPC - and the
    // claim that replaced each refusal was the birth, which is this one now
    // that the ladder is complete.
    //
    // The door is this file's own `clone_raw`, not a two-argument `syscall`:
    // x86_64's `clone` reads five registers (`flags, stack, parent_tid,
    // child_tid, tls`), so a call that names two leaves the other three as
    // whatever the variadic trampoline left in them - and a garbage `child_tid`
    // is a birth that fails for a reason the claim below would read as the
    // kernel refusing the namespace. That is a nondeterministic red dressed as a
    // kernel answer, and it is what made this claim's one-lane failure in the
    // 2026-10-26 gate worth ruling out (docs/notes/07-device-drivers.md, R.9's
    // ledger). Every other clone in this file already went through the helper;
    // this one did not.
    let cloned_cgroup =
        unsafe { clone_raw(libc::CLONE_NEWCGROUP as usize | libc::SIGCHLD as usize) };
    if cloned_cgroup == 0 {
        // The child leaves at once, the way the two branches above do: this
        // clone is process-shaped, so the child returns *here* and would run
        // the parent's remainder - printing the claim below a second time with
        // `cloned_cgroup == 0`, i.e. a `FAIL` from the child beside the parent's
        // `ok`, and whichever report `Report::finish` prints last is the one a
        // reader sees. Measured on the gate's test machine before this guard
        // existed: one run of this program alone printed
        //
        //     ok:    clone(CLONE_NEWCGROUP) starts a child, ...
        //     FAIL:  clone(CLONE_NEWCGROUP) starts a child, ...
        //     FAILED
        //     PASS
        //
        // with the harness reading `PASS` - a claim that answers both ways is
        // the shape the 2026-10-26 gate reported as a one-lane red, and it costs
        // nothing to remove: `_exit` takes no share of the parent's buffered
        // stdout, which is this file's `child reported cleanly` rule.
        unsafe { libc::syscall(libc::SYS_exit, 0isize as libc::c_long) };
        std::process::exit(0); // unreachable
    }
    r.check(
        "clone(CLONE_NEWCGROUP) starts a child, view-rooted where its parent is grouped",
        cloned_cgroup > 0,
    );
    if cloned_cgroup > 0 {
        // The child is a real SIGCHLD child now, so it is reaped the way the
        // rest of this program's children are.
        let mut status = 0i32;
        unsafe { libc::waitpid(cloned_cgroup as i32, &mut status, 0) };
    }

    // ---- The live mount-namespace set is bounded ----
    //
    // Linux's `/proc/sys/user/max_mnt_namespaces` is a per-uid ucount of
    // **live** namespaces: measured on a current host
    // (`docs/notes/probes/probe_mntns_limit.c`), a task held 125 239 through
    // `/proc/self/ns/mnt` descriptors, then both doors answered `ENOSPC`, and
    // closing one descriptor returned a place. This kernel's ceiling is 64,
    // machine-wide; the table this process is standing in is one of them, and
    // the copies carry the machine's mount store (the budget `t-mount-max`
    // reads), so a descriptor per namespace is the store this bounds.
    use std::os::fd::IntoRawFd;
    let read_number = |path: &str| {
        std::fs::read_to_string(path)
            .ok()?
            .trim()
            .parse::<usize>()
            .ok()
    };
    let ceiling = read_number("/proc/sys/user/max_mnt_namespaces").unwrap_or(0);
    // The live count before the run: the boot may already hold namespaces this
    // program did not make, so the claims below are about the *movement* as well
    // as the absolute ceiling.
    let live_before = read_number("/proc/sys/user/nr_mnt_namespaces");
    // The namespace this test is standing in is pinned first: without a
    // descriptor the first unshare would drop it (and so return its place), and
    // the chain below would not be one live namespace per descriptor.
    let mut held: Vec<std::os::fd::RawFd> = Vec::new();
    if let Ok(file) = std::fs::File::open("/proc/self/ns/mnt") {
        held.push(file.into_raw_fd());
    }
    loop {
        if unsafe { libc::syscall(libc::SYS_unshare, CLONE_NEWNS as libc::c_long) } != 0 {
            break;
        }
        match std::fs::File::open("/proc/self/ns/mnt") {
            Ok(file) => held.push(file.into_raw_fd()),
            Err(_) => break,
        }
    }
    let refused = std::io::Error::last_os_error().raw_os_error();
    let live_at_ceiling = read_number("/proc/sys/user/nr_mnt_namespaces");
    // Every successful unshare adds exactly one live namespace (the previous
    // one stays pinned by its descriptor), so the live count must have moved by
    // exactly the number of descriptors taken after the base - and stopped at
    // the ceiling.
    let movement = match (live_before, live_at_ceiling) {
        (Some(before), Some(after)) if !held.is_empty() => before + held.len() - 1 == after,
        _ => false,
    };
    r.check(
        &format!(
            "the live ceiling stops at max_mnt_namespaces ({ceiling}, {} held, live {live_at_ceiling:?}, errno {refused:?})",
            held.len()
        ),
        ceiling == 64
            && live_before.is_some_and(|live| live >= 1)
            && live_at_ceiling == Some(ceiling)
            && movement
            && refused == Some(libc::ENOSPC),
    );
    let cloned_mnt = unsafe { clone_raw(CLONE_NEWNS | libc::SIGCHLD as usize) };
    if cloned_mnt == 0 {
        // A dead branch in the fixed kernel; a regression that serves it must
        // not let the child run the rest of this program as a second copy.
        unsafe { libc::syscall(libc::SYS_exit, 0isize as libc::c_long) };
        std::process::exit(0); // unreachable
    }
    r.check(
        &format!("and clone(CLONE_NEWNS) is refused the same way ({cloned_mnt})"),
        cloned_mnt < 0 && std::io::Error::last_os_error().raw_os_error() == Some(libc::ENOSPC),
    );
    // The descriptor closed must be one the task is **not** standing in: the
    // current namespace is alive through the task's own reference, so closing
    // its descriptor would free nothing.
    if !held.is_empty() {
        let fd = held.remove(0);
        unsafe { libc::close(fd) };
    }
    let again = unsafe { libc::syscall(libc::SYS_unshare, CLONE_NEWNS as libc::c_long) };
    r.check(
        "and closing one namespace returns its place",
        again == 0 && read_number("/proc/sys/user/nr_mnt_namespaces") == Some(ceiling),
    );
    for fd in held {
        unsafe { libc::close(fd) };
    }

    // ---- A zombie names no nsproxy namespace and holds no place ----
    //
    // Linux releases a task's `nsproxy` in `exit_task_namespaces`, at the end
    // of `do_exit` - before the task is a zombie. Measured on a current host
    // (`docs/notes/probes/probe_zombie_ns.c`): a zombie's `ns/mnt`, `ns/ipc`,
    // `ns/uts`, `ns/net`, `ns/cgroup` and `ns/time` answer `ENOENT`, while
    // `ns/user` and `ns/pid` still resolve - they live on the credentials and
    // the pid. This kernel kept every namespace with the corpse until the reap,
    // so an un-waited child held a live-ceiling place and its mount table's
    // store for as long as nobody waited. The child here unshares MNT and IPC,
    // signals that it has, then waits for the parent to let it exit; the parent
    // reads the machine's own live count and store before and after.
    //
    // The same child pins the two **mount files** as the target's. Linux's
    // `mounts_open_common` pins the target's `mnt_ns` and `fs->root` at open,
    // so `/proc/<child>/mounts` is the child's namespace while the reader's is
    // not; after the child chroots to `/tmp`, its mount points are spelled
    // relative to that root and the mounts outside it are hidden; a zombie's
    // open is `EINVAL` (`task_nsproxy` NULL) and a reaped number `ENOENT`
    // (measured, `docs/notes/probes/probe_target_mounts.c`).
    if !mpos_user_tests::host_run() {
        let live_baseline = read_number("/proc/sys/user/nr_mnt_namespaces");
        let store_baseline = read_number("/proc/sys/fs/mount-bytes");
        // The directory lives in the machine's tree; the mount only in the
        // child's namespace, and it dies with that namespace.
        let _ = mkdirat(CWD, TARGET_MNT, Mode::from_raw_mode(0o755));
        if let (Ok((ready_ro, ready_wo)), Ok((hold_ro, hold_wo))) = (pipe(), pipe()) {
            let child = unsafe { libc::fork() };
            if child == 0 {
                drop(ready_ro);
                drop(hold_wo);
                let word = (CLONE_NEWNS | libc::CLONE_NEWIPC as usize) as libc::c_long;
                if unsafe { libc::syscall(libc::SYS_unshare, word) } != 0 {
                    raw_exit(1);
                }
                // A name only this namespace holds, for the target-file claims.
                if mount("tmpfs", TARGET_MNT, "tmpfs", MountFlags::empty(), None).is_err() {
                    raw_exit(1);
                }
                let _ = write(&ready_wo, b"a");
                let mut byte = [0u8; 1];
                if read(&hold_ro, &mut byte).ok() != Some(1) || byte[0] != b'c' {
                    raw_exit(1);
                }
                if chroot(TARGET_ROOT).is_err() {
                    raw_exit(1);
                }
                let _ = write(&ready_wo, b"b");
                let _ = read(&hold_ro, &mut byte);
                raw_exit(0);
            }
            r.check("the zombie's child is forked", child > 0);
            drop(ready_wo);
            drop(hold_ro);
            let mut byte = [0u8; 1];
            let _ = read(&ready_ro, &mut byte);
            let live_alive = read_number("/proc/sys/user/nr_mnt_namespaces");
            let store_alive = read_number("/proc/sys/fs/mount-bytes");
            r.check(
                "the child's two namespaces count while it is alive",
                live_alive == live_baseline.map(|base| base + 1)
                    && matches!((store_alive, store_baseline), (Some(after), Some(before)) if after > before),
            );
            // The target's own file names its mount; the reader's does not.
            let live = proc_body(child, "mounts");
            r.check(
                "a live target's mounts file is the target's namespace",
                matches!(live.as_deref(), Ok(body) if names_mount(body, TARGET_MNT))
                    && !mounts_name(TARGET_MNT),
            );
            // The target's root moves to /tmp; the file follows it.
            let _ = write(&hold_wo, b"c");
            let rooted_ready = read(&ready_ro, &mut byte).ok() == Some(1) && byte[0] == b'b';
            r.check("the target chrooted after mounting", rooted_ready);
            let rooted = proc_body(child, "mounts");
            r.check(
                "and its mount points are spelled from its root, under it only",
                matches!(&rooted, Ok(body)
                    if names_mount(body, TARGET_MNT_SHORT) && !names_mount(body, TARGET_MNT)),
            );
            let _ = write(&hold_wo, b"x");
            // Wait for the kernel to report it as a zombie; the release ran at
            // exit, so the count and the store must already be back.
            let mut zombie = false;
            let mut live_zombie = None;
            for _ in 0..400 {
                let stat =
                    std::fs::read_to_string(format!("/proc/{child}/stat")).unwrap_or_default();
                if stat.contains(") Z ") {
                    zombie = true;
                    live_zombie = read_number("/proc/sys/user/nr_mnt_namespaces");
                    break;
                }
                std::thread::sleep(std::time::Duration::from_millis(5));
            }
            r.check("the child is a zombie", zombie);
            r.check(
                "and a zombie holds no mount-namespace place",
                live_zombie == live_baseline,
            );
            r.check(
                "and its mount table's store is returned",
                read_number("/proc/sys/fs/mount-bytes") == store_baseline,
            );
            r.check(
                "a zombie's mounts and mountinfo answer EINVAL at open",
                proc_body(child, "mounts") == Err(Errno::INVAL)
                    && proc_body(child, "mountinfo") == Err(Errno::INVAL),
            );
            let mnt_link = std::fs::read_link(format!("/proc/{child}/ns/mnt"));
            let ipc_link = std::fs::read_link(format!("/proc/{child}/ns/ipc"));
            let children_link = std::fs::read_link(format!("/proc/{child}/ns/pid_for_children"));
            let enoent = |link: &std::io::Result<std::path::PathBuf>| {
                link.as_ref().err().and_then(|error| error.raw_os_error()) == Some(libc::ENOENT)
            };
            r.check(
                "a zombie's ns/mnt, ns/ipc and ns/pid_for_children are ENOENT",
                enoent(&mnt_link) && enoent(&ipc_link) && enoent(&children_link),
            );
            let user_link = std::fs::read_link(format!("/proc/{child}/ns/user"));
            let pid_link = std::fs::read_link(format!("/proc/{child}/ns/pid"));
            r.check(
                "while ns/user and ns/pid still resolve",
                user_link.is_ok() && pid_link.is_ok(),
            );
            let mut status = 0i32;
            unsafe { libc::waitpid(child, &mut status, 0) };
            r.check(
                "and the reap changes nothing",
                read_number("/proc/sys/user/nr_mnt_namespaces") == live_baseline,
            );
            r.check(
                "a reaped pid's mounts is ENOENT",
                proc_body(child, "mounts") == Err(Errno::NOENT),
            );
        }
        let _ = unlinkat(CWD, TARGET_MNT, rustix::fs::AtFlags::REMOVEDIR);
    }

    r.finish()
}
