//! t-pty - one test for the pseudo-terminal pair, the thing a login runs on
//! when it is not on the machine's own console.
//!
//! Pinned here: opening `/dev/ptmx` mints a *new* pair and hands back its
//! master; `TIOCGPTN` on the master names the number the slave appears under
//! in `/dev/pts`; `TIOCSPTLCK` with zero is `unlockpt`, and before it a
//! master still answers. A pair is *one* terminal with two ends, so the
//! terminal ioctls answer on both - the master included, which is how a
//! supervisor that holds nothing else decides it can do job control. Bytes
//! written at the master are typed at the slave's line discipline (canonical
//! mode, so `hi\r` reads back as `hi\n`), and what the slave prints is read at
//! the master - through the output post-processing a terminal owes its
//! emulator, so a printed newline arrives as carriage return and line feed
//! rather than as the line feed that would staircase every line of it. The
//! *window* is the pair's too - `TIOCSWINSZ` on the master is what
//! `TIOCGWINSZ` on the slave reports, which is how an emulator sizes the
//! programs inside it - and a *change* to it is announced, which is the one
//! thing a full-screen program cannot notice for itself. The pair's queues are
//! pinned too: `FIONREAD` answers the *input* queue of whichever end is asked -
//! a completed canonical line at the slave, every byte in raw mode, and what
//! the slave has printed at the master.
//!
//! # The doors
//!
//! The four requests this program is about come from `libc`'s own
//! architecture table (`linux/arch/generic/mod.rs`: `TCGETS` 0x5401,
//! `TIOCGPTN` `u32_cast_ioctl(0x80045430)`, `TIOCSPTLCK` 0x40045431,
//! `TIOCSCTTY` 0x540E) - measured for both of this suite's targets, where the
//! constants' type is `Ioctl`: `c_int` on musl and `c_ulong` on gnu, which is
//! why every one of them is cast into the `c_ulong` the helper takes. The call
//! itself is `libc::syscall(SYS_ioctl)`, for `t-vt`'s reason: `libc::ioctl`'s
//! request parameter is `c_int` in the musl bindings and `c_ulong` in the gnu
//! ones, and a request is neither. The termios and window *structures* are
//! `rustix`'s (`tcgetattr`, `tcgetwinsize`, `tcsetwinsize`), so the field
//! layout and the flag spellings come from a maintained crate rather than
//! from this file's memory of them; `rustix::pty` itself is deliberately not
//! used, because the mint sequence is what this program pins and that module
//! hides every request it is made of (`posix_openpt`, `ptsname_r`).
//!
//! # The fixture, and the one claim that is this kernel's own
//!
//! Each end is opened `O_NOCTTY`, so the test process cannot acquire a
//! terminal by accident - and that is also why the session halves run in a
//! child that *does* acquire the slave, as a session leader whose controlling
//! terminal it becomes (`setsid` + open + `TIOCSCTTY`, the getty's own
//! sequence). Linux sends `SIGWINCH` to a terminal's *foreground process
//! group*, and a pair nobody has claimed has none: measured on a current host,
//! `TIOCSWINSZ` on a fresh pair's master with no session behind it runs no
//! handler at all.
//!
//! The foreground group itself is **session state**, which is what the two
//! halves of the section below pin: a pair nobody holds has none (`TIOCGPGRP`
//! on the slave is `ENOTTY`, on the master `0`, `TIOCSPGRP` is `ENOTTY`), and a
//! session that holds it keeps it whoever is reading. This kernel used to
//! answer the second half with the *reader* - `Tty::read` recorded the reading
//! task's group as the terminal's foreground - so a program that read a
//! terminal it never claimed received the typed signals and read as the
//! owner through `tcgetpgrp`. It is Linux's answer now
//! (`docs/notes/probes/probe_tty_fg.c`, `probe_tty_fg2.c`), and the claim that a
//! parked reader does not move the group is the one that failed before.
//!
//! What stays outside this program: Linux also refuses `TIOCSPGRP` from a
//! background group of an *orphaned* process group (`ENOTTY`, via
//! `tty_check_change`'s `EIO`), and sends `SIGTTOU` to a background group that
//! tries to change the terminal - measured (the same two probes: with
//! `SIGTTOU` caught an orphaned group's leader reads `ENOTTY`, with it ignored
//! the same call is served) and named in `docs/uapi/` §5.2 rather than built,
//! because this kernel has no terminal-generated `SIGTTOU` to send.
//!
//! `TIOCGPTN`'s *number* is the one claim that is this kernel's own. This
//! kernel mints pair numbers past its six virtual consoles (`src/vfs/pty.rs`
//! starts its counter at `VC_COUNT + 1`, the consoles holding 1..=6), where
//! Linux's `devpts` numbers from 0 - measured on a current host, which handed
//! back 5. The claim therefore pins this kernel's answer on the payload and
//! accepts the host's under `MPOS_ON_HOST`, printing what the host said.

use mpos_user_tests::Report;
use rustix::fd::{AsFd, AsRawFd, BorrowedFd, OwnedFd};
use rustix::fs::{Mode, OFlags, open};
use rustix::termios::{
    LocalModes, OptionalActions, SpecialCodeIndex, Winsize, tcgetattr, tcgetwinsize, tcsetattr,
    tcsetwinsize,
};
use std::ffi::CString;
use std::sync::atomic::{AtomicI32, AtomicUsize, Ordering};

/// What the `SIGWINCH` handler saw. Atomics because the handler runs on the
/// frame the kernel built, and a plain static would let the compiler keep the
/// main line's read of it in a register.
static WINCHED: AtomicUsize = AtomicUsize::new(0);
static WINCH_SIG: AtomicI32 = AtomicI32::new(0);

extern "C" fn on_winch(sig: libc::c_int, _info: *mut libc::siginfo_t, _ctx: *mut libc::c_void) {
    WINCH_SIG.store(sig, Ordering::Relaxed);
    WINCHED.fetch_add(1, Ordering::Relaxed);
}

/// The alarm's handler: it does nothing but end a wait. Every read of the pair
/// is wrapped in one, so a wire that has stopped carrying bytes is a claim that
/// fails rather than a sweep that hangs.
extern "C" fn on_alarm(_sig: libc::c_int, _info: *mut libc::siginfo_t, _ctx: *mut libc::c_void) {}

/// Arm `ITIMER_REAL` to fire once `ms` from now, or disarm it with `None`.
fn alarm(ms: Option<u64>) {
    let at = ms.unwrap_or(0);
    let next = libc::itimerval {
        it_interval: libc::timeval {
            tv_sec: 0,
            tv_usec: 0,
        },
        it_value: libc::timeval {
            tv_sec: (at / 1000) as _,
            tv_usec: ((at % 1000) * 1000) as _,
        },
    };
    let mut spent = next;
    // SAFETY: two `itimerval`s this process owns, and the one clock that
    // measures real time.
    unsafe { libc::setitimer(0, &next, &mut spent) };
}

/// One ioctl, with `errno` read immediately on failure - `t-sa-restart`'s
/// helper, for the reason its comment gives (`libc::ioctl`'s request parameter
/// is `c_int` in the musl bindings and `c_ulong` in the gnu ones, and a request
/// is neither).
fn ioctl(fd: libc::c_int, request: libc::c_ulong, arg: usize) -> (libc::c_long, i32) {
    // SAFETY: the pointer-shaped argument is whatever the caller passed, and
    // every caller here passes a buffer it owns.
    let rc = unsafe {
        libc::syscall(
            libc::SYS_ioctl,
            fd as libc::c_long,
            request as libc::c_long,
            arg,
        )
    };
    (
        rc,
        if rc < 0 {
            std::io::Error::last_os_error().raw_os_error().unwrap_or(0)
        } else {
            0
        },
    )
}

/// The master of a fresh pair, its number asked of `TIOCGPTN` the way
/// `posix_openpt`'s caller does, and the pair unlocked. `O_NOCTTY` because a
/// master is never a session's terminal; the slave is where that happens.
fn mint() -> Option<(OwnedFd, u32)> {
    let master = open(c"/dev/ptmx", OFlags::RDWR | OFlags::NOCTTY, Mode::empty()).ok()?;
    let mut number: u32 = 0;
    let (rc, _) = ioctl(
        master.as_fd().as_raw_fd(),
        libc::TIOCGPTN as libc::c_ulong,
        &mut number as *mut u32 as usize,
    );
    if rc != 0 {
        return None;
    }
    let unlocked: i32 = 0;
    let (rc, _) = ioctl(
        master.as_fd().as_raw_fd(),
        libc::TIOCSPTLCK as libc::c_ulong,
        &unlocked as *const i32 as usize,
    );
    if rc != 0 {
        return None;
    }
    Some((master, number))
}

/// The number a pair's slave answers to in `/dev/pts`, spelled the way
/// `ptsname` does.
fn slave_path(number: u32) -> CString {
    CString::new(format!("/dev/pts/{number}")).expect("a path with no NUL in it")
}

/// `/proc/sys/kernel/pty/nr`: the live-pair count Linux keeps, which is the
/// one place a caller can see whether closing a pty gave the machine its
/// terminal back.
fn pty_nr() -> Option<usize> {
    std::fs::read_to_string("/proc/sys/kernel/pty/nr")
        .ok()?
        .trim()
        .parse()
        .ok()
}

/// Put `fd` into canonical or raw mode, the way `stty` does - the line
/// discipline's own switch, which is what `FIONREAD`'s answer turns on.
fn set_canon(fd: BorrowedFd<'_>, on: bool) {
    if let Ok(mut t) = tcgetattr(fd) {
        if on {
            t.local_modes.insert(LocalModes::ICANON);
        } else {
            t.local_modes.remove(LocalModes::ICANON);
        }
        let _ = tcsetattr(fd, OptionalActions::Now, &t);
    }
}

/// `FIONREAD` on `fd`: `(rc, errno, value)`.
fn fionread(fd: BorrowedFd<'_>) -> (libc::c_long, i32, i32) {
    let mut n: i32 = -1;
    let (rc, err) = ioctl(
        fd.as_raw_fd(),
        libc::FIONREAD as libc::c_ulong,
        &mut n as *mut i32 as usize,
    );
    (rc, err, n)
}

/// `FIONREAD` on `fd`, retried until it reads `want` or a short deadline
/// passes.
///
/// On the host a pty *master*'s write reaches the slave's line discipline
/// through a flip buffer that is processed asynchronously, so an immediate
/// query outruns it - measured: `slave=0` right after the write, `3` after
/// 30 ms (`docs/notes/probes/probe_ttyasync.c`). The guest is synchronous, so this
/// answers at once there and retries only on the host; a caller that wants a
/// *zero* must prove delivery another way (the echo, below).
fn fionread_want(fd: BorrowedFd<'_>, want: i32) -> i32 {
    let mut last = i32::MIN;
    for _ in 0..40 {
        let (rc, _, n) = fionread(fd);
        if rc == 0 {
            last = n;
            if n == want {
                return n;
            }
        }
        std::thread::sleep(std::time::Duration::from_millis(5));
    }
    last
}

/// Leave through `exit_group`: the code is the claim, and the child's inherited
/// copy of the parent's stdout buffer must not be flushed.
fn leave(code: i32) -> ! {
    // SAFETY: the door does not return; `_exit` is the maintained fallback.
    unsafe {
        libc::syscall(libc::SYS_exit_group, code as libc::c_long);
        libc::_exit(code)
    }
}

/// What the resize child saw, reported over a pipe: a fixed shape so the parent
/// reads one record rather than a stream it would have to parse.
#[derive(Clone, Copy, Default)]
struct ResizeReport {
    /// The child's process group, read back after `setsid`.
    pgid: i32,
    /// `tcgetattr` refused, or the handler would not install: the setup's own
    /// answer, so a failure is a claim rather than a hang.
    arm_rc: i32,
    /// `TIOCSCTTY`'s return code.
    ctty_rc: i32,
    /// The `TIOCSWINSZ` that should announce the change.
    resized: i32,
    /// How many times the handler ran.
    count: u32,
    /// The signal that ran it.
    signo: i32,
}

fn encode(report: ResizeReport) -> [u8; 24] {
    let mut out = [0u8; 24];
    for (i, word) in [
        report.pgid,
        report.arm_rc,
        report.ctty_rc,
        report.resized,
        report.count as i32,
        report.signo,
    ]
    .into_iter()
    .enumerate()
    {
        out[i * 4..i * 4 + 4].copy_from_slice(&word.to_le_bytes());
    }
    out
}

fn decode(bytes: &[u8; 24]) -> ResizeReport {
    let word = |i: usize| i32::from_le_bytes(bytes[i * 4..i * 4 + 4].try_into().unwrap());
    ResizeReport {
        pgid: word(0),
        arm_rc: word(1),
        ctty_rc: word(2),
        resized: word(3),
        count: word(4) as u32,
        signo: word(5),
    }
}

/// The resize half, in a child of its own: a session leader whose controlling
/// terminal is the slave, so that a change to the window has a foreground group
/// to reach. Nothing is shared with the parent but the inherited descriptors,
/// and the child leaves through `exit_group` without printing.
fn resize_child(
    master: BorrowedFd<'_>,
    path: &std::ffi::CStr,
    rows: u16,
    cols: u16,
) -> ResizeReport {
    let (read_end, write_end) = rustix::pipe::pipe().expect("a pipe for the child's report");
    // SAFETY: the child writes one fixed-size record to a pipe it owns and
    // exits; it touches nothing the parent will read back.
    let pid = unsafe { libc::fork() };
    if pid == 0 {
        drop(read_end);
        // A session of its own, with no controlling terminal yet: what a getty
        // does before it opens the line.
        // SAFETY: `setsid` only fails for a process that is already a group
        // leader, and this one is a fresh child of the test.
        let mut report = ResizeReport::default();
        if unsafe { libc::setsid() } >= 0 {
            report.pgid = unsafe { libc::getpgrp() };
            // SAFETY: the child opens a terminal it will hold as its own; no
            // `O_NOCTTY` is exactly the point.
            if let Ok(slave) = open(path, OFlags::RDWR, Mode::empty()) {
                let (rc, _) = ioctl(
                    slave.as_fd().as_raw_fd(),
                    libc::TIOCSCTTY as libc::c_ulong,
                    0,
                );
                report.ctty_rc = rc as i32;
                let mut act: libc::sigaction = unsafe { std::mem::zeroed() };
                act.sa_sigaction = on_winch
                    as extern "C" fn(libc::c_int, *mut libc::siginfo_t, *mut libc::c_void)
                    as usize;
                act.sa_flags = libc::SA_SIGINFO;
                // SAFETY: a fully filled `sigaction` for a number the wrapper
                // serves, and no old record wanted.
                report.arm_rc =
                    unsafe { libc::sigaction(libc::SIGWINCH, &act, std::ptr::null_mut()) };
                report.resized = tcsetwinsize(
                    master,
                    Winsize {
                        ws_row: rows,
                        ws_col: cols,
                        ws_xpixel: 0,
                        ws_ypixel: 0,
                    },
                )
                .is_ok() as i32;
                // One more syscall: the frame the signal runs on is built on
                // the way out of the call that raised it.
                // SAFETY: `getpid` reads the caller's own process id.
                unsafe { libc::syscall(libc::SYS_getpid) };
                report.count = WINCHED.load(Ordering::Relaxed) as u32;
                report.signo = WINCH_SIG.load(Ordering::Relaxed);
            }
        }
        let bytes = encode(report);
        let _ = rustix::io::write(&write_end, &bytes);
        leave(0);
    }
    drop(write_end);
    let mut bytes = [0u8; 24];
    let _ = read_record(read_end.as_fd(), &mut bytes);
    // SAFETY: the child has reported and exited; its status is not the claim,
    // the report is.
    unsafe { libc::waitpid(pid, std::ptr::null_mut(), 0) };
    decode(&bytes)
}

/// What the foreground child saw: one word per answer, because the question is
/// session state and every row has to come from inside a session that holds the
/// terminal. The parent reads one fixed record rather than a stream.
#[derive(Clone, Copy, Default)]
struct ForegroundReport {
    /// The child's own group, read back after `setsid`.
    pgid: i32,
    /// `TIOCSCTTY`'s return code.
    ctty_rc: i32,
    /// `TIOCGPGRP` on the slave once the session holds it.
    after_ctty: i32,
    /// The four refusals, asked while the leader is still the foreground.
    zero_rc: i32,
    negative_rc: i32,
    unknown_rc: i32,
    foreign_rc: i32,
    /// Their errnos, in the same order.
    zero_errno: i32,
    negative_errno: i32,
    unknown_errno: i32,
    foreign_errno: i32,
    /// `TIOCGPGRP` after the four - they moved nothing.
    final_group: i32,
    /// The group of the child the one allowed move names, its return code, and
    /// the answer the terminal leaves behind.
    kid: i32,
    to_kid_rc: i32,
    after_move: i32,
}

impl ForegroundReport {
    fn words(self) -> [i32; 15] {
        [
            self.pgid,
            self.ctty_rc,
            self.after_ctty,
            self.zero_rc,
            self.negative_rc,
            self.unknown_rc,
            self.foreign_rc,
            self.zero_errno,
            self.negative_errno,
            self.unknown_errno,
            self.foreign_errno,
            self.final_group,
            self.kid,
            self.to_kid_rc,
            self.after_move,
        ]
    }

    fn from_words(w: &[i32; 15]) -> Self {
        Self {
            pgid: w[0],
            ctty_rc: w[1],
            after_ctty: w[2],
            zero_rc: w[3],
            negative_rc: w[4],
            unknown_rc: w[5],
            foreign_rc: w[6],
            zero_errno: w[7],
            negative_errno: w[8],
            unknown_errno: w[9],
            foreign_errno: w[10],
            final_group: w[11],
            kid: w[12],
            to_kid_rc: w[13],
            after_move: w[14],
        }
    }
}

/// `TIOCGPGRP` on `fd`: `(rc, errno, the group it answered)`.
fn getpgrp(fd: libc::c_int) -> (libc::c_long, i32, i32) {
    let mut group: i32 = -1;
    let (rc, errno) = ioctl(
        fd,
        libc::TIOCGPGRP as libc::c_ulong,
        &mut group as *mut i32 as usize,
    );
    (rc, errno, group)
}

/// `TIOCSPGRP` on `fd`, naming `group`: `(rc, errno)`.
fn setpgrp_ioctl(fd: libc::c_int, group: i32) -> (libc::c_long, i32) {
    ioctl(
        fd,
        libc::TIOCSPGRP as libc::c_ulong,
        &group as *const i32 as usize,
    )
}

/// The foreground half, in a child of its own that is the getty: a session
/// leader whose controlling terminal is the slave.
///
/// The order matters and is the measurement's: the four refusals are asked
/// while the leader still holds the foreground, and the one move that succeeds
/// comes last - so every row is a shape Linux answers the same way from the
/// same position, and none of them is the background rule this kernel does not
/// implement.
fn foreground_child(path: &std::ffi::CStr, parent_pgid: i32) -> ForegroundReport {
    let (read_end, write_end) = rustix::pipe::pipe().expect("a pipe for the child's report");
    // SAFETY: the child writes one fixed-size record to a pipe it owns and
    // exits; it touches nothing the parent will read back.
    let pid = unsafe { libc::fork() };
    if pid == 0 {
        drop(read_end);
        let mut report = ForegroundReport::default();
        // SAFETY: `setsid` only fails for a process that is already a group
        // leader, and this one is a fresh child of the test.
        if unsafe { libc::setsid() } >= 0 {
            report.pgid = unsafe { libc::getpgrp() };
            if let Ok(slave) = open(path, OFlags::RDWR, Mode::empty()) {
                let raw = slave.as_fd().as_raw_fd();
                let (rc, _) = ioctl(raw, libc::TIOCSCTTY as libc::c_ulong, 0);
                report.ctty_rc = rc as i32;
                let (_, _, group) = getpgrp(raw);
                report.after_ctty = group;

                // The four refusals, from the foreground group.
                let (rc, errno) = setpgrp_ioctl(raw, 0);
                report.zero_rc = rc as i32;
                report.zero_errno = errno;
                let (rc, errno) = setpgrp_ioctl(raw, -1);
                report.negative_rc = rc as i32;
                report.negative_errno = errno;
                let (rc, errno) = setpgrp_ioctl(raw, 999_999);
                report.unknown_rc = rc as i32;
                report.unknown_errno = errno;
                // The test process is in another session: no terminal of this
                // one may be handed its group.
                let (rc, errno) = setpgrp_ioctl(raw, parent_pgid);
                report.foreign_rc = rc as i32;
                report.foreign_errno = errno;
                let (_, _, group) = getpgrp(raw);
                report.final_group = group;

                // And the move that is allowed: a child of this session, in a
                // group of its own. It never reads - a background read is
                // `SIGTTIN`'s business, which is named and not built here.
                let kid = unsafe { libc::fork() };
                if kid == 0 {
                    // SAFETY: `setpgid` on the child's own pid, into a group it
                    // makes; `pause` parks it until the leader kills it.
                    unsafe { libc::setpgid(0, 0) };
                    unsafe { libc::pause() };
                    leave(0);
                }
                // SAFETY: `setpgid` on a child of this process, into the group
                // that child just made; a refused call is what the claim reads.
                unsafe { libc::setpgid(kid, kid) };
                report.kid = kid;
                let (rc, _) = setpgrp_ioctl(raw, kid);
                report.to_kid_rc = rc as i32;
                let (_, _, group) = getpgrp(raw);
                report.after_move = group;
                // SAFETY: the child is parked and this one can end it.
                unsafe { libc::kill(kid, libc::SIGKILL) };
                unsafe { libc::waitpid(kid, std::ptr::null_mut(), 0) };
            }
        }
        let mut bytes = [0u8; 60];
        for (i, word) in report.words().into_iter().enumerate() {
            bytes[i * 4..i * 4 + 4].copy_from_slice(&word.to_le_bytes());
        }
        let _ = rustix::io::write(&write_end, &bytes);
        leave(0);
    }
    drop(write_end);
    let mut bytes = [0u8; 60];
    let _ = read_record(read_end.as_fd(), &mut bytes);
    // SAFETY: the child has reported and exited; its status is not the claim.
    unsafe { libc::waitpid(pid, std::ptr::null_mut(), 0) };
    let mut words = [0i32; 15];
    for (i, word) in words.iter_mut().enumerate() {
        *word = i32::from_le_bytes(bytes[i * 4..i * 4 + 4].try_into().unwrap());
    }
    ForegroundReport::from_words(&words)
}

/// Who the terminal belongs to after a process in *another session* has read
/// it.
///
/// This is the claim the old kernel failed: `Tty::read` recorded the reading
/// task's group as the terminal's foreground, so a program that read a
/// terminal it never claimed became its owner - it received the typed signals
/// and `tcgetpgrp` named it. Linux's answer is that reading is not claiming:
/// the group stays where the session put it.
///
/// The reader is this, the test process - which is in the harness's session and
/// whose controlling terminal is not this pair - so it is on the right side of
/// Linux's `SIGTTIN` rule: a reader in a *background group of the terminal's own
/// session* is stopped there rather than served (`docs/uapi/` §5.2 names that,
/// and this kernel has no such signal to send).
#[derive(Clone, Copy, Default)]
struct ReaderReport {
    /// The group the claiming child's session put on the terminal.
    claimed: i32,
    /// What the outsider's `read` of the slave answered.
    served: i32,
    /// The group the terminal reports afterwards.
    after: i32,
}

fn outsider_reader(master: BorrowedFd<'_>, path: &std::ffi::CStr) -> ReaderReport {
    let (read_end, write_end) = rustix::pipe::pipe().expect("a pipe for the claimer's report");
    // SAFETY: the child writes one word to a pipe it owns and parks; it exits
    // only when this process kills it.
    let pid = unsafe { libc::fork() };
    if pid == 0 {
        drop(read_end);
        let mut claimed: i32 = -1;
        // SAFETY: `setsid` only fails for a process that is already a leader.
        if unsafe { libc::setsid() } >= 0 {
            if let Ok(slave) = open(path, OFlags::RDWR, Mode::empty()) {
                ioctl(
                    slave.as_fd().as_raw_fd(),
                    libc::TIOCSCTTY as libc::c_ulong,
                    0,
                );
                let (_, _, group) = getpgrp(slave.as_fd().as_raw_fd());
                claimed = group;
            }
        }
        let _ = rustix::io::write(&write_end, &claimed.to_le_bytes());
        // SAFETY: parked until the parent kills it; the parent owns the
        // sequence, so the terminal cannot lose its session mid-measurement.
        unsafe { libc::pause() };
        leave(0);
    }
    drop(write_end);
    let mut word = [0u8; 4];
    let _ = read_record(read_end.as_fd(), &mut word);
    let claimed = i32::from_le_bytes(word);
    // A line is queued first, so the read below completes instead of parking:
    // the claim is about who the terminal names, not about a blocking call.
    let mut report = ReaderReport {
        claimed,
        served: -1,
        after: -1,
    };
    if let Ok(slave) = open(path, OFlags::RDWR | OFlags::NOCTTY, Mode::empty()) {
        let _ = rustix::io::write(&master, b"y\n");
        let mut byte = [0u8; 1];
        if let Ok(n) = rustix::io::read(&slave, &mut byte) {
            report.served = n as i32;
        }
        let (_, _, group) = getpgrp(master.as_raw_fd());
        report.after = group;
    }
    // SAFETY: the child is parked and this process can end it.
    unsafe { libc::kill(pid, libc::SIGKILL) };
    unsafe { libc::waitpid(pid, std::ptr::null_mut(), 0) };
    report
}

/// Fill `buf` from `fd`, or as much as arrives before the writer closes.
///
/// A bare `read` here is a race with the child's exit: this process is parked in
/// the read when the child's own death delivers a signal to it, and an
/// interrupted read is not an empty record. Measured the hard way - the record
/// came back as fifteen zeroes under the old kernel and as fifteen answers under
/// the new one, which looked like a kernel difference and was this loop.
fn read_record(fd: BorrowedFd<'_>, buf: &mut [u8]) -> usize {
    let mut filled = 0;
    while filled < buf.len() {
        match rustix::io::read(fd, &mut buf[filled..]) {
            Ok(0) => break,
            Ok(n) => filled += n,
            Err(e) if e == rustix::io::Errno::INTR => continue,
            Err(_) => break,
        }
    }
    filled
}

// ---------------------------------------------------------------------------
// TIOCNOTTY: giving the terminal back
// ---------------------------------------------------------------------------

/// The signals a hangup delivered, in the order they arrived, and a count of
/// each. Atomics of their own because the handler is what writes them - a
/// plain static would let the main line's read of it sit in a register.
static NOTTY_HUP: AtomicI32 = AtomicI32::new(0);
static NOTTY_CONT: AtomicI32 = AtomicI32::new(0);
extern "C" fn on_hup(_sig: libc::c_int, _info: *mut libc::siginfo_t, _ctx: *mut libc::c_void) {
    NOTTY_HUP.fetch_add(1, Ordering::SeqCst);
}

extern "C" fn on_cont(_sig: libc::c_int, _info: *mut libc::siginfo_t, _ctx: *mut libc::c_void) {
    NOTTY_CONT.fetch_add(1, Ordering::SeqCst);
}

/// Catch `SIGHUP` and `SIGCONT` - the two a hangup delivers, and the default of
/// the first is to die, so a process that wants to *report* one has to catch it.
fn arm_hangup_handlers() -> i32 {
    let mut act: libc::sigaction = unsafe { std::mem::zeroed() };
    act.sa_sigaction =
        on_hup as extern "C" fn(libc::c_int, *mut libc::siginfo_t, *mut libc::c_void) as usize;
    act.sa_flags = libc::SA_SIGINFO;
    // SAFETY: a fully filled `sigaction` for two numbers the wrapper serves,
    // and no old record wanted.
    let hup = unsafe { libc::sigaction(libc::SIGHUP, &act, std::ptr::null_mut()) };
    act.sa_sigaction =
        on_cont as extern "C" fn(libc::c_int, *mut libc::siginfo_t, *mut libc::c_void) as usize;
    let cont = unsafe { libc::sigaction(libc::SIGCONT, &act, std::ptr::null_mut()) };
    (hup == 0 && cont == 0) as i32
}

/// `/dev/tty` as this process would open it: `(rc, errno)` with `rc` the
/// descriptor on success. The one question that says whether the caller still
/// has a controlling terminal.
fn dev_tty() -> (i32, i32) {
    match open("/dev/tty", OFlags::RDWR, Mode::empty()) {
        Ok(fd) => {
            drop(fd);
            (1, 0)
        }
        Err(e) => (-1, e.raw_os_error()),
    }
}

/// What the getty saw when it gave the terminal back.
#[derive(Clone, Copy, Default)]
struct NottyLeader {
    /// `TIOCSCTTY`'s return code.
    ctty_rc: i32,
    /// `TIOCNOTTY` asked through the *master*: a different terminal.
    master_rc: i32,
    master_errno: i32,
    /// `/dev/tty` after that refusal - the claim it refused to touch is whole.
    claim_survived: i32,
    /// The move that puts the job in front, and the call under test.
    spgrp_rc: i32,
    notty_rc: i32,
    /// What each side heard: the caller is *not* in the foreground group.
    caller_hup: i32,
    caller_cont: i32,
    kid_hup: i32,
    kid_cont: i32,
    /// `TIOCGPGRP` on the same descriptor afterwards.
    pgrp_rc: i32,
    pgrp_errno: i32,
    /// `/dev/tty` afterwards, and a second `TIOCNOTTY`.
    devtty_rc: i32,
    devtty_errno: i32,
    second_rc: i32,
    second_errno: i32,
    /// A byte written to the slave after the call: the pair is still a
    /// terminal, not a hung-up line.
    write_rc: i32,
}

const NOTTY_WORDS: usize = 17;

impl NottyLeader {
    fn words(self) -> [i32; NOTTY_WORDS] {
        [
            self.ctty_rc,
            self.master_rc,
            self.master_errno,
            self.claim_survived,
            self.spgrp_rc,
            self.notty_rc,
            self.caller_hup,
            self.caller_cont,
            self.kid_hup,
            self.kid_cont,
            self.pgrp_rc,
            self.pgrp_errno,
            self.devtty_rc,
            self.devtty_errno,
            self.second_rc,
            self.second_errno,
            self.write_rc,
        ]
    }

    fn from_words(w: &[i32; NOTTY_WORDS]) -> Self {
        Self {
            ctty_rc: w[0],
            master_rc: w[1],
            master_errno: w[2],
            claim_survived: w[3],
            spgrp_rc: w[4],
            notty_rc: w[5],
            caller_hup: w[6],
            caller_cont: w[7],
            kid_hup: w[8],
            kid_cont: w[9],
            pgrp_rc: w[10],
            pgrp_errno: w[11],
            devtty_rc: w[12],
            devtty_errno: w[13],
            second_rc: w[14],
            second_errno: w[15],
            write_rc: w[16],
        }
    }
}

fn read_words<const N: usize>(fd: BorrowedFd<'_>) -> [i32; N] {
    let mut bytes = [0u8; 128];
    let bytes = &mut bytes[..N * 4];
    let _ = read_record(fd, bytes);
    let mut words = [0i32; N];
    for (i, word) in words.iter_mut().enumerate() {
        *word = i32::from_le_bytes(bytes[i * 4..i * 4 + 4].try_into().unwrap());
    }
    words
}

fn write_words<const N: usize>(fd: BorrowedFd<'_>, words: [i32; N]) {
    let mut bytes = [0u8; 128];
    for (i, word) in words.into_iter().enumerate() {
        bytes[i * 4..i * 4 + 4].copy_from_slice(&word.to_le_bytes());
    }
    let _ = rustix::io::write(fd, &bytes[..N * 4]);
}

/// The session leader's half: it holds the slave, a job of its own session
/// stands in front of the terminal, and then it gives the terminal back.
///
/// The job is what makes the signal's recipient a claim: the caller is in a
/// group of its own (`setsid`), so anything it heard would be its own - and on
/// Linux it hears nothing while the foreground group hears both.
fn notty_leader(master: BorrowedFd<'_>, path: &std::ffi::CStr) -> NottyLeader {
    let (read_end, write_end) = rustix::pipe::pipe().expect("a pipe for the getty's report");
    // SAFETY: the child writes one fixed-size record to a pipe it owns and
    // exits; it touches nothing the parent will read back.
    let pid = unsafe { libc::fork() };
    if pid == 0 {
        drop(read_end);
        let mut report = NottyLeader::default();
        // SAFETY: `setsid` only fails for a process that is already a group
        // leader, and this one is a fresh child of the test.
        if unsafe { libc::setsid() } >= 0 {
            // SAFETY: the child opens a terminal it will hold as its own.
            if let Ok(slave) = open(path, OFlags::RDWR, Mode::empty()) {
                let raw = slave.as_fd().as_raw_fd();
                let (rc, _) = ioctl(raw, libc::TIOCSCTTY as libc::c_ulong, 0);
                report.ctty_rc = rc as i32;
                let _ = arm_hangup_handlers();
                // The master end is a different terminal: the same pair, but
                // not the name the session bound.
                let (rc, errno) = ioctl(master.as_raw_fd(), libc::TIOCNOTTY as libc::c_ulong, 0);
                report.master_rc = rc as i32;
                report.master_errno = errno;
                let (held, _) = dev_tty();
                report.claim_survived = held;

                // A job of this session in a group of its own, made the
                // foreground - `tcsetpgrp`'s ordinary shape.
                let (kid_read, kid_write) =
                    rustix::pipe::pipe().expect("a pipe for the job's report");
                let kid = unsafe { libc::fork() };
                if kid == 0 {
                    drop(kid_read);
                    // SAFETY: `setpgid` on the child's own pid, into a group
                    // it makes.
                    unsafe { libc::setpgid(0, 0) };
                    let me = unsafe { libc::getpgrp() };
                    write_words(kid_write.as_fd(), [me]);
                    // Long enough for the parent's `TIOCSPGRP` - which itself
                    // sends this group a `SIGCONT` - to have gone out before
                    // the handlers exist, so the sequence below is the
                    // *hangup's* and nothing else.
                    std::thread::sleep(std::time::Duration::from_millis(80));
                    if arm_hangup_handlers() != 1 {
                        leave(1);
                    }
                    write_words(kid_write.as_fd(), [1]);
                    // Wait until both have landed. The claim is the *set* - a
                    // job left on a line being taken away hears the hangup and
                    // a resume - and not their order: measured on a current
                    // host, the pair arrives as `SIGCONT` and then `SIGHUP`,
                    // both from the one call (`docs/notes/probes/probe_tty_notty.c`'s
                    // sixth scenario, where the group was already in front so
                    // no `tcsetpgrp` could have sent the `SIGCONT`). Bounded,
                    // so a kernel that sends neither fails instead of hanging.
                    let deadline =
                        std::time::Instant::now() + std::time::Duration::from_millis(400);
                    while std::time::Instant::now() < deadline
                        && (NOTTY_HUP.load(Ordering::SeqCst) == 0
                            || NOTTY_CONT.load(Ordering::SeqCst) == 0)
                    {
                        std::thread::sleep(std::time::Duration::from_millis(2));
                    }
                    write_words(
                        kid_write.as_fd(),
                        [
                            NOTTY_HUP.load(Ordering::SeqCst),
                            NOTTY_CONT.load(Ordering::SeqCst),
                        ],
                    );
                    leave(0);
                }
                drop(kid_write);
                let kid_pgid = read_words::<1>(kid_read.as_fd())[0];
                // SAFETY: `setpgid` on a child of this process, into the group
                // that child just made; a refused call is reported by the
                // claim on the terminal, not here.
                unsafe { libc::setpgid(kid, kid_pgid) };
                report.spgrp_rc = setpgrp_ioctl(raw, kid_pgid).0 as i32;
                // The job arms its handlers only after the move above, so what
                // it counts is the hangup's signals and not the `SIGCONT` that
                // move sent.
                let _armed = read_words::<1>(kid_read.as_fd())[0];
                if report.spgrp_rc == 0 {
                    report.notty_rc = ioctl(raw, libc::TIOCNOTTY as libc::c_ulong, 0).0 as i32;
                    // The signals are delivered on the way out of a syscall, so
                    // one more call is what lets this process observe its own.
                    // SAFETY: `getpid` reads the caller's own process id.
                    unsafe { libc::syscall(libc::SYS_getpid) };
                    report.caller_hup = NOTTY_HUP.load(Ordering::SeqCst);
                    report.caller_cont = NOTTY_CONT.load(Ordering::SeqCst);

                    let (rc, errno, _) = getpgrp(raw);
                    report.pgrp_rc = rc as i32;
                    report.pgrp_errno = errno;
                    let (held, held_errno) = dev_tty();
                    report.devtty_rc = held;
                    report.devtty_errno = held_errno;
                    let (rc, errno) = ioctl(raw, libc::TIOCNOTTY as libc::c_ulong, 0);
                    report.second_rc = rc as i32;
                    report.second_errno = errno;
                    report.write_rc = rustix::io::write(slave.as_fd(), b"x")
                        .map(|n| n as i32)
                        .unwrap_or(-1);
                }
                let heard = read_words::<2>(kid_read.as_fd());
                report.kid_hup = heard[0];
                report.kid_cont = heard[1];
                // SAFETY: the job has reported and exited; its status is not
                // the claim.
                unsafe { libc::waitpid(kid, std::ptr::null_mut(), 0) };
            }
        }
        write_words(write_end.as_fd(), report.words());
        leave(0);
    }
    drop(write_end);
    let words = read_words::<NOTTY_WORDS>(read_end.as_fd());
    // SAFETY: the child has reported and exited; its status is not the claim.
    unsafe { libc::waitpid(pid, std::ptr::null_mut(), 0) };
    NottyLeader::from_words(&words)
}

/// What a *member* of the session saw: it holds the same terminal, it is not
/// the leader, and its call is the one that clears only its own record.
#[derive(Clone, Copy, Default)]
struct NottyMember {
    /// `/dev/tty` in the member before the call, and after it.
    before_rc: i32,
    after_rc: i32,
    after_errno: i32,
    /// The member's `TIOCNOTTY`.
    notty_rc: i32,
    /// And the leader, still holding: `/dev/tty` and the group the terminal
    /// names.
    leader_rc: i32,
    leader_group: i32,
}

const MEMBER_WORDS: usize = 6;

impl NottyMember {
    fn words(self) -> [i32; MEMBER_WORDS] {
        [
            self.before_rc,
            self.after_rc,
            self.after_errno,
            self.notty_rc,
            self.leader_rc,
            self.leader_group,
        ]
    }

    fn from_words(w: &[i32; MEMBER_WORDS]) -> Self {
        Self {
            before_rc: w[0],
            after_rc: w[1],
            after_errno: w[2],
            notty_rc: w[3],
            leader_rc: w[4],
            leader_group: w[5],
        }
    }
}

fn notty_member(path: &std::ffi::CStr) -> NottyMember {
    let (read_end, write_end) = rustix::pipe::pipe().expect("a pipe for the session's report");
    // SAFETY: the child writes one fixed-size record to a pipe it owns and
    // exits; it touches nothing the parent will read back.
    let pid = unsafe { libc::fork() };
    if pid == 0 {
        drop(read_end);
        let mut report = NottyMember::default();
        // SAFETY: `setsid` only fails for a process that is already a group
        // leader, and this one is a fresh child of the test.
        if unsafe { libc::setsid() } >= 0 {
            // SAFETY: the child opens a terminal it will hold as its own.
            if let Ok(slave) = open(path, OFlags::RDWR, Mode::empty()) {
                let raw = slave.as_fd().as_raw_fd();
                ioctl(raw, libc::TIOCSCTTY as libc::c_ulong, 0);
                let (kid_read, kid_write) =
                    rustix::pipe::pipe().expect("a pipe for the member's report");
                let member = unsafe { libc::fork() };
                if member == 0 {
                    drop(kid_read);
                    let (before, _) = dev_tty();
                    let (rc, _) = ioctl(raw, libc::TIOCNOTTY as libc::c_ulong, 0);
                    let (after, after_errno) = dev_tty();
                    write_words(kid_write.as_fd(), [before, after, after_errno, rc as i32]);
                    leave(0);
                }
                drop(kid_write);
                let heard = read_words::<4>(kid_read.as_fd());
                report.before_rc = heard[0];
                report.after_rc = heard[1];
                report.after_errno = heard[2];
                report.notty_rc = heard[3];
                // SAFETY: the member has reported and exited; its status is
                // not the claim.
                unsafe { libc::waitpid(member, std::ptr::null_mut(), 0) };
                let (held, _) = dev_tty();
                report.leader_rc = held;
                let (_, _, group) = getpgrp(raw);
                report.leader_group = group;
            }
        }
        write_words(write_end.as_fd(), report.words());
        leave(0);
    }
    drop(write_end);
    let words = read_words::<MEMBER_WORDS>(read_end.as_fd());
    // SAFETY: the child has reported and exited; its status is not the claim.
    unsafe { libc::waitpid(pid, std::ptr::null_mut(), 0) };
    NottyMember::from_words(&words)
}

/// What the two callers *without* the terminal saw, in a process that is in no
/// session of its own: a plain process with no controlling terminal, and a
/// session leader that never claimed one.
fn notty_strangers(path: &std::ffi::CStr) -> [i32; 4] {
    let (read_end, write_end) = rustix::pipe::pipe().expect("a pipe for the strangers' report");
    // SAFETY: the child writes one fixed-size record to a pipe it owns and
    // exits; it touches nothing the parent will read back.
    let pid = unsafe { libc::fork() };
    if pid == 0 {
        drop(read_end);
        let mut words = [0i32; 4];
        // SAFETY: an open of the slave that deliberately does not claim it.
        if let Ok(slave) = open(path, OFlags::RDWR | OFlags::NOCTTY, Mode::empty()) {
            let (rc, errno) = ioctl(
                slave.as_fd().as_raw_fd(),
                libc::TIOCNOTTY as libc::c_ulong,
                0,
            );
            words[0] = rc as i32;
            words[1] = errno;
        }
        // And a leader of a session that never took a terminal.
        // SAFETY: `setsid` only fails for a process that is already a group
        // leader, and this one is a fresh child of the test.
        if unsafe { libc::setsid() } >= 0 {
            if let Ok(slave) = open(path, OFlags::RDWR | OFlags::NOCTTY, Mode::empty()) {
                let (rc, errno) = ioctl(
                    slave.as_fd().as_raw_fd(),
                    libc::TIOCNOTTY as libc::c_ulong,
                    0,
                );
                words[2] = rc as i32;
                words[3] = errno;
            }
        }
        write_words(write_end.as_fd(), words);
        leave(0);
    }
    drop(write_end);
    let words = read_words::<4>(read_end.as_fd());
    // SAFETY: the child has reported and exited; its status is not the claim.
    unsafe { libc::waitpid(pid, std::ptr::null_mut(), 0) };
    words
}

fn main() {
    println!("t-pty");
    let mut r = Report::new();
    let mut act: libc::sigaction = unsafe { std::mem::zeroed() };
    act.sa_sigaction = on_alarm as extern "C" fn(_, _, _) as usize;
    act.sa_flags = libc::SA_SIGINFO;
    // SAFETY: a fully filled `sigaction` for a number the wrapper serves.
    unsafe { libc::sigaction(libc::SIGALRM, &act, std::ptr::null_mut()) };

    let Some((master, number)) = mint() else {
        r.check(
            "/dev/ptmx opens and TIOCGPTN answers its pair's number",
            false,
        );
        r.finish();
    };

    // This kernel's minting order, not Linux's: see the note at the top.
    let past_the_consoles = number > 6;
    if !past_the_consoles {
        println!(
            "note: TIOCGPTN answered {number} - Linux's devpts numbers from 0, \
             where this kernel mints past its six virtual consoles"
        );
    }
    r.check(
        "the pair number is past the virtual consoles",
        past_the_consoles || mpos_user_tests::host_run(),
    );

    let path = slave_path(number);
    let slave = open(
        path.as_c_str(),
        OFlags::RDWR | OFlags::NOCTTY,
        Mode::empty(),
    );
    r.check("/dev/pts/N opens", slave.is_ok());
    let Some(slave) = slave.ok() else {
        r.finish();
    };

    // Both ends answer the terminal ioctls, as they do on Linux: a pty pair
    // is one terminal with two ends, so one termios belongs to the pair. A
    // supervisor holds only the master, and `isatty`/`TCGETS` on it is how it
    // decides whether it can do job control at all - `sudo` skipping its
    // `tcsetpgrp` on an `ENOTTY` master is a command left stopped forever.
    let master_termios = tcgetattr(&master);
    r.check("TCGETS on the master succeeds", master_termios.is_ok());
    let slave_termios = tcgetattr(&slave);
    r.check("TCGETS on the slave succeeds", slave_termios.is_ok());
    let one_terminal = match (&master_termios, &slave_termios) {
        (Ok(m), Ok(s)) => {
            m.local_modes == s.local_modes
                && m.special_codes[SpecialCodeIndex::VMIN]
                    == s.special_codes[SpecialCodeIndex::VMIN]
                && m.special_codes[SpecialCodeIndex::VTIME]
                    == s.special_codes[SpecialCodeIndex::VTIME]
        }
        _ => false,
    };
    if !one_terminal {
        // Diagnostic: the raw 36 bytes each end answers, word by word.
        for (name, fd) in [("master", &master), ("slave", &slave)] {
            let mut buf = [0xAAu8; 64];
            let (rc, err) = ioctl(
                fd.as_fd().as_raw_fd(),
                libc::TCGETS as libc::c_ulong,
                &mut buf as *mut [u8; 64] as usize,
            );
            println!(
                "note: TCGETS on the {name}: rc={rc} errno={err} words=[{:#010x}, {:#010x}, {:#010x}, {:#010x}] line={} cc={:?}",
                u32::from_le_bytes(buf[0..4].try_into().unwrap()),
                u32::from_le_bytes(buf[4..8].try_into().unwrap()),
                u32::from_le_bytes(buf[8..12].try_into().unwrap()),
                u32::from_le_bytes(buf[12..16].try_into().unwrap()),
                buf[16],
                &buf[17..36],
            );
        }
    }
    r.check("the two ends report one terminal", one_terminal);

    // The *window* is the pair's as well, and both ends read the same one:
    // this is how a terminal emulator tells the programs inside it how big
    // their window is - it sets the size on the master, they read it on the
    // slave - and a pair nobody has sized answers *nothing*: zero rows and zero
    // columns. That is the measured Linux answer (Emacs' own `getwinsize`
    // printing `0 columns 0 rows` is the report that pinned it,
    // `debbugs.gnu.org/24608`): a program answered `0` *knows* it was told
    // nothing and falls back the order its own documentation names, whereas a
    // guessed `25x80` takes that fallback away and hands it a window the real
    // one does not have.
    let unsized_pair = tcgetwinsize(&slave);
    r.check("TIOCGWINSZ on the slave succeeds", unsized_pair.is_ok());
    r.check(
        "an unsized pair answers no window",
        unsized_pair.is_ok_and(|ws| (ws.ws_row, ws.ws_col) == (0, 0)),
    );
    let sized = Winsize {
        ws_row: 30,
        ws_col: 100,
        ws_xpixel: 0,
        ws_ypixel: 0,
    };
    r.check(
        "TIOCSWINSZ on the master succeeds",
        tcsetwinsize(&master, sized).is_ok(),
    );
    let read_back = tcgetwinsize(&slave);
    r.check("TIOCGWINSZ after the set succeeds", read_back.is_ok());
    r.check(
        "the size set on the master is the slave's window",
        read_back.is_ok_and(|ws| (ws.ws_row, ws.ws_col) == (30, 100)),
    );

    // Master to slave: what is typed is what the line discipline hands the
    // reader, canonical mode and ICRNL included.
    let mut line = [0u8; 16];
    r.check(
        "the master write is taken whole",
        rustix::io::write(&master, b"hi\r") == Ok(3),
    );
    alarm(Some(400));
    let got = rustix::io::read(&slave, &mut line);
    alarm(None);
    r.check("the slave read is a whole line", got == Ok(3));
    r.check(
        "CR became LF on the way through",
        got == Ok(3) && &line[..3] == b"hi\n",
    );

    // Slave to master: what the slave prints is what the master reads. The
    // echo of the typed line is in the master's queue ahead of it, so that
    // goes down the drain first. It is four bytes and not three: the echo of
    // Enter is a line feed, and the terminal driver owes a *terminal* a
    // carriage return with it (`ONLCR`, on in the default termios) - a bare
    // line feed would leave the emulator's cursor where the line ended and
    // every line after it would start one column further right.
    let mut echo = [0u8; 16];
    alarm(Some(400));
    let got = rustix::io::read(&master, &mut echo);
    alarm(None);
    r.check("the typed line's echo reached the master", got == Ok(4));
    r.check(
        "the echo of Enter carries carriage return and line feed",
        got == Ok(4) && &echo[..4] == b"hi\r\n",
    );
    let mut printed = [0u8; 16];
    r.check(
        "the slave write is taken whole",
        rustix::io::write(&slave, b"out\n") == Ok(4),
    );
    alarm(Some(400));
    let got = rustix::io::read(&master, &mut printed);
    alarm(None);
    r.check("the master read sees the slave's bytes", got == Ok(5));
    r.check(
        "the printed newline arrives as carriage return and line feed",
        got == Ok(5) && &printed[..5] == b"out\r\n",
    );

    // The foreground group is *session state*, and these are its two halves.
    //
    // First, a pair nobody holds: it has no foreground to report and none to
    // hand anywhere. Measured on a current host (`docs/notes/probes/probe_tty_fg.c`,
    // Linux 7.2.11), the *slave* answers `ENOTTY` while the *master* answers
    // `0` - Linux asks the controlling-terminal question of the slave end only,
    // because a supervisor that holds nothing but the master has no other way
    // to learn whether it can do job control at all.
    let (rc, errno, _) = getpgrp(slave.as_fd().as_raw_fd());
    r.check(
        "a pair nobody holds has no foreground group to report",
        rc != 0 && errno == libc::ENOTTY,
    );
    let (rc, _, group) = getpgrp(master.as_fd().as_raw_fd());
    r.check(
        "and its master answers zero rather than refusing",
        rc == 0 && group == 0,
    );
    // SAFETY: `getpgrp` reads the caller's own group.
    let own = unsafe { libc::getpgrp() };
    let (rc, errno) = setpgrp_ioctl(slave.as_fd().as_raw_fd(), own);
    r.check(
        "handing a group to a pair nobody holds is ENOTTY",
        rc != 0 && errno == libc::ENOTTY,
    );
    let (rc, _, group) = getpgrp(master.as_fd().as_raw_fd());
    r.check(
        "and the refused hand left no group behind",
        rc == 0 && group == 0,
    );

    // SIGWINCH: a *change* to the window is announced. The signal goes to the
    // terminal's foreground group - which is a session leader's own group once
    // the slave is its controlling terminal, the getty's arrangement described
    // at the top of this file.
    let report = resize_child(master.as_fd(), path.as_c_str(), 40, 120);
    r.check(
        "the child is a session leader in a group of its own",
        report.pgid > 0,
    );
    r.check("a SIGWINCH handler installs", report.arm_rc == 0);
    r.check(
        "TIOCSCTTY made the slave the child's terminal",
        report.ctty_rc == 0,
    );
    r.check("a second TIOCSWINSZ succeeds", report.resized == 1);
    // The frame is built on the way out of the syscall that raised the signal,
    // so the child's extra syscall is what lets it count.
    r.check("the resize ran the handler exactly once", report.count == 1);
    r.check(
        "the signal that arrived is SIGWINCH",
        report.signo == libc::SIGWINCH,
    );

    // Second: the session that holds it. `TIOCSCTTY` is what puts a group
    // there (`__proc_set_tty`), and nothing else does - in particular not a
    // read. The child parks a reader in a group of its own and asks again: the
    // answer is still the leader's group, which is the whole difference between
    // session state and "whoever is reading".
    let report = foreground_child(path.as_c_str(), own);
    r.check(
        "the getty child is a session leader in a group of its own",
        report.pgid > 0 && report.pgid == report.after_ctty,
    );
    r.check("claiming the terminal succeeded", report.ctty_rc == 0);
    r.check(
        "the group a session claims the terminal with is its own",
        report.after_ctty == report.pgid && report.pgid > 0,
    );
    r.check(
        "a group number that names nothing is ESRCH",
        report.zero_rc == -1 && report.zero_errno == libc::ESRCH,
    );
    r.check(
        "a group number past the last process is ESRCH too",
        report.unknown_rc == -1 && report.unknown_errno == libc::ESRCH,
    );
    r.check(
        "a negative group number is EINVAL",
        report.negative_rc == -1 && report.negative_errno == libc::EINVAL,
    );
    r.check(
        "a group in another session is EPERM",
        report.foreign_rc == -1 && report.foreign_errno == libc::EPERM,
    );
    r.check(
        "the four refusals moved nothing",
        report.final_group == report.pgid,
    );
    r.check(
        "the move to a group of the same session is served",
        report.to_kid_rc == 0,
    );
    r.check(
        "and the terminal answers the group it was handed",
        report.after_move == report.kid,
    );

    // Third: reading is not claiming. A process in another session - this one -
    // reads the slave, and the group the owning session put there is still the
    // answer afterwards. The old kernel made the reader the owner here.
    let reader = outsider_reader(master.as_fd(), path.as_c_str());
    r.check(
        "the claiming child's group is what the terminal names",
        reader.claimed > 0 && reader.claimed != own,
    );
    r.check(
        "a process in another session reads the slave",
        reader.served == 1,
    );
    r.check(
        "and reading it does not make the reader the foreground group",
        reader.after == reader.claimed,
    );

    // Fourth: giving the terminal back is the session's act, and only the
    // session's. The getty holds the slave, a job of its own session stands in
    // front of the terminal, and the call that gives it back is measured on
    // every side at once - the pair's own state, both processes' signals, and
    // the two doors that name the terminal.
    let gave_back = notty_leader(master.as_fd(), path.as_c_str());
    r.check(
        "the getty's TIOCSCTTY succeeded before it gave the line back",
        gave_back.ctty_rc == 0,
    );
    r.check(
        "the master end is not the terminal a session gives back",
        gave_back.master_rc == -1 && gave_back.master_errno == libc::ENOTTY,
    );
    r.check(
        "and that refusal left the claim whole",
        gave_back.claim_survived == 1,
    );
    r.check(
        "the job was put in front of the terminal",
        gave_back.spgrp_rc == 0,
    );
    r.check(
        "a session leader's TIOCNOTTY is served",
        gave_back.notty_rc == 0,
    );
    r.check(
        "the caller, standing outside the foreground group, hears nothing",
        gave_back.caller_hup == 0 && gave_back.caller_cont == 0,
    );
    // The pair goes to the *group*: the hangup, and the resume with it. Their
    // order is not the claim - measured on a current host the two arrive as
    // `SIGCONT` and then `SIGHUP`, both from the one call.
    r.check(
        "the foreground group hears the hangup and a SIGCONT with it",
        gave_back.kid_hup >= 1 && gave_back.kid_cont >= 1,
    );
    r.check(
        "the terminal has no foreground group to report afterwards",
        gave_back.pgrp_rc == -1 && gave_back.pgrp_errno == libc::ENOTTY,
    );
    r.check(
        "/dev/tty no longer opens for the caller",
        gave_back.devtty_rc == -1 && gave_back.devtty_errno == libc::ENXIO,
    );
    r.check(
        "a second TIOCNOTTY is ENOTTY",
        gave_back.second_rc == -1 && gave_back.second_errno == libc::ENOTTY,
    );
    // Giving the terminal back is not hanging it up: measured on a host, a
    // `read` answers `EAGAIN` (not `EIO`) and a `write` still lands.
    r.check(
        "and the pair is still a terminal - a write lands",
        gave_back.write_rc == 1,
    );

    // A member of the session, holding the same terminal: its call clears only
    // its own record, and the session keeps the line.
    let member = notty_member(path.as_c_str());
    r.check(
        "a member of the session holds /dev/tty before its TIOCNOTTY",
        member.before_rc == 1,
    );
    r.check("and its TIOCNOTTY is served", member.notty_rc == 0);
    r.check(
        "the member's own /dev/tty stops opening",
        member.after_rc == -1 && member.after_errno == libc::ENXIO,
    );
    r.check(
        "while the session keeps the line: the leader's /dev/tty still opens",
        member.leader_rc == 1,
    );
    r.check(
        "and the terminal still names the leader's group",
        member.leader_group > 0,
    );

    // Nobody to give anything back: no controlling terminal at all, and a
    // session leader that never claimed one.
    let strangers = notty_strangers(path.as_c_str());
    r.check(
        "TIOCNOTTY with no controlling terminal is ENOTTY",
        strangers[0] == -1 && strangers[1] == libc::ENOTTY,
    );
    r.check(
        "and a session leader that never claimed one is ENOTTY too",
        strangers[2] == -1 && strangers[3] == libc::ENOTTY,
    );

    // FIONREAD on a pty. A pair is one terminal and the request answers the
    // *input* queue of whichever end it is asked of, measured on the host
    // (`docs/notes/probes/probe_ttyinq.c`, Linux 7.2.9) - which corrects a claim this
    // tree carried that a terminal answers `0`. On the **slave** a *completed*
    // canonical line counts and the line still being typed does not, while in
    // raw mode every byte counts; on the **master** it is what the slave has
    // printed. Each case mints a fresh pair, because the line discipline's
    // buffer is exactly the state under test and the sections above have filled
    // it.
    let fresh_pair = || -> Option<(OwnedFd, OwnedFd)> {
        let (m, n) = mint()?;
        let s = open(
            slave_path(n).as_c_str(),
            OFlags::RDWR | OFlags::NOCTTY,
            Mode::empty(),
        )
        .ok()?;
        Some((m, s))
    };
    match fresh_pair() {
        Some((m, s)) => {
            set_canon(s.as_fd(), true);
            rustix::io::write(&m, b"hi").expect("type an incomplete canonical line");
            // Prove the line discipline has seen the bytes before believing the
            // slave's 0: the echo of the two characters lands on the master, and
            // it is the same delivery pass. Otherwise a 0 here would only mean
            // "not yet" - which is exactly the host's race.
            let echoed = fionread_want(m.as_fd(), 2);
            r.check(
                "the incomplete line's echo reaches the master (2)",
                echoed == 2,
            );
            let (_, _, n) = fionread(s.as_fd());
            r.check(
                "FIONREAD excludes the incomplete canonical line ('hi' answers 0)",
                n == 0,
            );
            rustix::io::write(&m, b"\n").expect("finish the line");
            r.check(
                "a completed canonical line counts ('hi\\n' answers 3)",
                fionread_want(s.as_fd(), 3) == 3,
            );
        }
        None => r.check("a fresh pty pair is minted for the canonical case", false),
    }
    match fresh_pair() {
        Some((m, s)) => {
            set_canon(s.as_fd(), true);
            rustix::io::write(&m, b"ab\ncd\n").expect("type two complete lines");
            r.check(
                "two completed canonical lines report 6",
                fionread_want(s.as_fd(), 6) == 6,
            );
        }
        None => r.check("a fresh pty pair is minted for the two-line case", false),
    }
    match fresh_pair() {
        Some((m, s)) => {
            set_canon(s.as_fd(), false);
            rustix::io::write(&m, b"hello").expect("type five raw bytes");
            r.check(
                "in raw mode every typed byte counts ('hello' answers 5)",
                fionread_want(s.as_fd(), 5) == 5,
            );
            let mut two = [0u8; 2];
            alarm(Some(400));
            let got = rustix::io::read(&s, &mut two);
            alarm(None);
            r.check("the two-byte raw read takes two", got == Ok(2));
            r.check(
                "after the read the remaining three count",
                fionread_want(s.as_fd(), 3) == 3,
            );
        }
        None => r.check("a fresh pty pair is minted for the raw case", false),
    }
    match fresh_pair() {
        Some((m, s)) => {
            rustix::io::write(&s, b"out").expect("print three bytes at the slave");
            r.check(
                "FIONREAD on the master reports what the slave printed (3)",
                fionread_want(m.as_fd(), 3) == 3,
            );
        }
        None => r.check("a fresh pty pair is minted for the master case", false),
    }
    // A full input queue stops the writer; it does not grow the kernel heap.
    // Linux's raw-mode pty stops a non-blocking master at 20480 bytes with
    // EAGAIN (probe_pty_input.c), and this kernel holds the same ceiling.
    match fresh_pair() {
        Some((m, s)) => {
            set_canon(s.as_fd(), false);
            let flags = unsafe { libc::fcntl(m.as_raw_fd(), libc::F_GETFL) };
            unsafe { libc::fcntl(m.as_raw_fd(), libc::F_SETFL, flags | libc::O_NONBLOCK) };
            let chunk = [b'x'; 1024];
            let mut wrote = 0usize;
            let mut last = 0i32;
            loop {
                let n = unsafe { libc::write(m.as_raw_fd(), chunk.as_ptr().cast(), chunk.len()) };
                if n > 0 {
                    wrote += n as usize;
                    if wrote > (1 << 20) {
                        break;
                    }
                } else {
                    last = std::io::Error::last_os_error().raw_os_error().unwrap_or(0);
                    break;
                }
            }
            r.check(
                &format!(
                    "a non-blocking pty write stops at the input ceiling (wrote {wrote}, errno {last})"
                ),
                last == libc::EAGAIN && wrote <= 64 * 1024,
            );
            let mut buf = [0u8; 4096];
            let got = unsafe { libc::read(s.as_raw_fd(), buf.as_mut_ptr().cast(), buf.len()) };
            r.check("a full pty's slave still reads its bounded buffer", got > 0);
            let again = unsafe { libc::write(m.as_raw_fd(), chunk.as_ptr().cast(), chunk.len()) };
            r.check("the drained pty master is writable again", again > 0);
        }
        None => r.check("a fresh pty pair is minted for the input-bound case", false),
    }

    // A blocking master write larger than the input queue completes as the
    // slave drains it: the writer must be woken again after every partial pass,
    // not only after the first. The one-shot wake left the second wait with no
    // subscriber, so a 64 KiB write hung the terminal for ever.
    match fresh_pair() {
        Some((m, s)) => {
            set_canon(s.as_fd(), false);
            let slave_raw = s.as_raw_fd();
            let reader = std::thread::spawn(move || {
                let _keep_open = s;
                let mut buf = [0u8; 256];
                let mut total = 0usize;
                while total < 64 * 1024 {
                    let n = unsafe { libc::read(slave_raw, buf.as_mut_ptr().cast(), buf.len()) };
                    if n <= 0 {
                        break;
                    }
                    total += n as usize;
                    std::thread::sleep(std::time::Duration::from_millis(1));
                }
                total
            });
            let payload = vec![b'z'; 64 * 1024];
            let n = unsafe { libc::write(m.as_raw_fd(), payload.as_ptr().cast(), payload.len()) };
            let err = if n < 0 {
                std::io::Error::last_os_error().raw_os_error().unwrap_or(0)
            } else {
                0
            };
            let read_back = reader.join().unwrap_or(0);
            r.check(
                &format!(
                    "a blocking 64 KiB master write completes as the slave drains (wrote {n}, errno {err}, read {read_back})"
                ),
                n == 64 * 1024 && read_back == 64 * 1024,
            );
        }
        None => r.check(
            "a fresh pty pair is minted for the blocking writer case",
            false,
        ),
    }

    // A closed pair is *gone*, not merely forgotten by its opener. Linux's
    // `/proc/sys/kernel/pty/nr` counts live pairs and falls again on the last
    // close; a registry of strong handles would keep every terminal - and its
    // 64 KiB output queue - for the rest of the boot, so a program could
    // exhaust the machine's heap by opening and closing `/dev/ptmx` in a loop.
    let before = pty_nr();
    let mut made = 0usize;
    for _ in 0..8 {
        let Some((pair, _)) = mint() else { break };
        drop(pair);
        made += 1;
    }
    let after = pty_nr();
    r.check(
        &format!(
            "a closed pty pair returns /proc/sys/kernel/pty/nr (before {before:?}, after {after:?}, made {made})"
        ),
        made == 8 && before.is_some() && after == before,
    );

    drop(slave);
    drop(master);
    r.finish()
}
