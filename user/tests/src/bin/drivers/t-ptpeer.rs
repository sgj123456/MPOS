//! t-ptpeer - `TIOCGPTPEER`: open the slave end through its master.
//!
//! `posix_openpt` → `grantpt` → `unlockpt` → `open("/dev/pts/N")` has a
//! fifth spelling: `ioctl(master, TIOCGPTPEER, flags)` returns a descriptor
//! for the same pair's slave, with the flags the caller asked for. Rustix's
//! `openpty` uses it, and so does alacritty; a kernel that answers `ENOTTY`
//! makes alacritty exit with `Error: Os { code: 25, ... "Not a tty" }`
//! before it draws a window.
//!
//! Measured on Linux 7.2.14 with `docs/notes/probes/probe_ptpeer.c`: a locked
//! pair is `EIO` for an ordinary request and succeeds for `O_PATH` (no open
//! of the slave happens there); once unlocked the new descriptor answers the
//! terminal ioctls, has the requested access mode, strips `O_NOCTTY` and
//! `O_CLOEXEC` from `F_GETFL` (the latter sets `FD_CLOEXEC`), reports
//! `/dev/pts/N` through `/proc/self/fd`, does not consult the slave name's
//! permissions, a slave descriptor answers `EIO` and a non-pty descriptor
//! `ENOTTY`.

use mpos_user_tests::Report;
use std::ffi::CString;
use std::os::fd::{AsRawFd, FromRawFd, OwnedFd};
use std::os::unix::ffi::OsStrExt;

/// `TIOCGPTPEER` is `_IO('T', 0x41)` on every Linux psABI this suite runs on.
const TIOCGPTPEER: libc::c_ulong = 0x5441;

fn ioctl(fd: libc::c_int, request: libc::c_ulong, arg: usize) -> (libc::c_long, i32) {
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

fn open_path(path: &str, flags: i32) -> Option<OwnedFd> {
    let c = CString::new(path).ok()?;
    let fd = unsafe { libc::open(c.as_ptr(), flags) };
    (fd >= 0).then(|| unsafe { OwnedFd::from_raw_fd(fd) })
}

fn main() {
    println!("t-ptpeer");
    let mut r = Report::new();

    let Some(master) = open_path("/dev/ptmx", libc::O_RDWR | libc::O_NOCTTY) else {
        r.check("/dev/ptmx opens", false);
        r.finish();
    };
    let mut number: u32 = 0;
    let (rc, _) = ioctl(
        master.as_raw_fd(),
        libc::TIOCGPTN as libc::c_ulong,
        &mut number as *mut u32 as usize,
    );
    r.check("TIOCGPTN names the pair", rc == 0);

    // A freshly minted pair is locked until `unlockpt` clears TIOCSPTLCK.
    let (rc, err) = ioctl(
        master.as_raw_fd(),
        TIOCGPTPEER,
        (libc::O_RDWR | libc::O_NOCTTY) as usize,
    );
    r.check(
        &format!("a locked pair refuses TIOCGPTPEER with EIO (rc={rc}, errno={err})"),
        rc == -1 && err == libc::EIO,
    );
    let (rc, err) = ioctl(master.as_raw_fd(), TIOCGPTPEER, libc::O_PATH as usize);
    r.check(
        &format!("a locked pair still serves TIOCGPTPEER O_PATH (rc={rc}, errno={err})"),
        rc >= 0,
    );
    if rc >= 0 {
        drop(unsafe { OwnedFd::from_raw_fd(rc as libc::c_int) });
    }

    let unlocked: i32 = 0;
    let (rc, _) = ioctl(
        master.as_raw_fd(),
        libc::TIOCSPTLCK as libc::c_ulong,
        &unlocked as *const i32 as usize,
    );
    r.check("TIOCSPTLCK zero unlocks the pair", rc == 0);

    let flags = libc::O_RDWR | libc::O_NOCTTY | libc::O_CLOEXEC;
    let (rc, err) = ioctl(master.as_raw_fd(), TIOCGPTPEER, flags as usize);
    r.check(
        &format!("TIOCGPTPEER opens the slave (rc={rc}, errno={err})"),
        rc >= 0,
    );
    if rc >= 0 {
        let peer = unsafe { OwnedFd::from_raw_fd(rc as libc::c_int) };
        let fl = unsafe { libc::fcntl(peer.as_raw_fd(), libc::F_GETFL) };
        let fdfl = unsafe { libc::fcntl(peer.as_raw_fd(), libc::F_GETFD) };
        r.check(
            &format!("the peer has O_RDWR and no O_NOCTTY in F_GETFL (F_GETFL={fl:#x})"),
            fl & libc::O_ACCMODE == libc::O_RDWR && fl & libc::O_NOCTTY == 0,
        );
        r.check(
            &format!("the peer's O_CLOEXEC is FD_CLOEXEC (F_GETFD={fdfl:#x})"),
            fdfl & libc::FD_CLOEXEC != 0,
        );
        let mut tios = [0u8; 64];
        let (tc, terr) = ioctl(
            peer.as_raw_fd(),
            libc::TCGETS as libc::c_ulong,
            tios.as_mut_ptr() as usize,
        );
        r.check(
            &format!("the peer is a terminal - TCGETS succeeds (rc={tc}, errno={terr})"),
            tc == 0,
        );
        let link = std::fs::read_link(format!("/proc/self/fd/{}", peer.as_raw_fd()));
        let want = format!("/dev/pts/{number}");
        r.check(
            &format!("/proc/self/fd names the peer {want} (got {link:?})"),
            link.as_ref()
                .is_ok_and(|p| p.as_os_str().as_bytes() == want.as_bytes()),
        );
        // The peer is the same wire as the pair's slave: typing at the master
        // reaches this descriptor through the line discipline.
        let typed = b"hi\r";
        let wrote = unsafe { libc::write(master.as_raw_fd(), typed.as_ptr().cast(), typed.len()) };
        let mut buf = [0u8; 16];
        let got = unsafe { libc::read(peer.as_raw_fd(), buf.as_mut_ptr().cast(), buf.len()) };
        r.check(
            &format!("the peer reads what is typed at the master (wrote {wrote}, read {got})"),
            wrote == typed.len() as isize && got == 3 && &buf[..3] == b"hi\n",
        );

        // The slave name's permissions are not consulted through the pair:
        // chmod 000 on /dev/pts/N still opens through TIOCGPTPEER.
        let path = CString::new(want.clone()).unwrap();
        let chmod_rc = unsafe { libc::chmod(path.as_ptr(), 0) };
        let (rc2, err2) = ioctl(master.as_raw_fd(), TIOCGPTPEER, libc::O_RDWR as usize);
        r.check(
            &format!(
                "chmod 000 does not stop TIOCGPTPEER (chmod={chmod_rc}, rc={rc2}, errno={err2})"
            ),
            chmod_rc == 0 && rc2 >= 0,
        );
        if rc2 >= 0 {
            drop(unsafe { OwnedFd::from_raw_fd(rc2 as libc::c_int) });
        }
        unsafe { libc::chmod(path.as_ptr(), libc::S_IRUSR | libc::S_IWUSR) };

        // Asking the slave descriptor itself is EIO; that is what the host
        // answers, and it is not the ENOTTY a non-pty descriptor earns.
        if let Some(slave) = open_path(&want, libc::O_RDWR | libc::O_NOCTTY) {
            let (rc3, err3) = ioctl(slave.as_raw_fd(), TIOCGPTPEER, libc::O_RDWR as usize);
            r.check(
                &format!("TIOCGPTPEER on a slave descriptor is EIO (rc={rc3}, errno={err3})"),
                rc3 == -1 && err3 == libc::EIO,
            );
        } else {
            r.check("the slave path opens", false);
        }
    } else {
        r.check("the peer descriptor is available", false);
        r.check("the peer is a terminal", false);
        r.check("the peer path reads back", false);
        r.check("the peer carries the master's bytes", false);
        r.check("chmod 000 does not stop TIOCGPTPEER", false);
        r.check("TIOCGPTPEER on a slave descriptor is EIO", false);
    }

    let mut pipe_fds = [0 as libc::c_int; 2];
    let made = unsafe { libc::pipe(pipe_fds.as_mut_ptr()) } == 0;
    if made {
        let (rc, err) = ioctl(pipe_fds[0], TIOCGPTPEER, libc::O_RDWR as usize);
        r.check(
            &format!("TIOCGPTPEER on a pipe is ENOTTY (rc={rc}, errno={err})"),
            rc == -1 && err == libc::ENOTTY,
        );
        let gone = pipe_fds[0];
        unsafe {
            libc::close(pipe_fds[0]);
            libc::close(pipe_fds[1]);
        }
        let (rc, err) = ioctl(gone, TIOCGPTPEER, libc::O_RDWR as usize);
        r.check(
            &format!("TIOCGPTPEER on a closed fd is EBADF (rc={rc}, errno={err})"),
            rc == -1 && err == libc::EBADF,
        );
    } else {
        r.check("a pipe opens for the non-pty case", false);
        r.check("TIOCGPTPEER on a closed fd is EBADF", false);
    }

    drop(master);
    r.finish()
}
