//! t-userns-max - `/proc/sys/user/max_user_namespaces` is the ceiling the next
//! user namespace is judged against.
//!
//! A user namespace is a refcounted object, but every `unshare(CLONE_NEWUSER)`
//! makes the next one from the namespace the caller stands in, and the object
//! holds its parent: one task looping the call grows a chain as long as it
//! runs, and the chain lives in the kernel heap. Linux bounds the same loop
//! with its per-uid ucount ceiling; measured with the ceiling at 2, a fresh uid
//! is served two through `unshare` and two through `clone`, and the next is
//! **`ENOSPC`** on both doors (`docs/notes/probes/probe_userns_limit.c`). This
//! kernel carries Linux's path and errno, machine-wide rather than per-uid (it
//! has one user) and counting creations rather than live namespaces (the
//! object's last drop belongs to a leaf crate).
//!
//! The program lowers the ceiling to one and forks a child that calls
//! `unshare(CLONE_NEWUSER)` until refused - the child must be the one that
//! moves, because after the first success the caller stands in an empty user
//! namespace and can no longer write the knob. The parent restores the number
//! and a second child must be accepted, so the knob is a live ceiling rather
//! than a latch.

use mpos_user_tests::Report;

const MAX_FILE: &str = "/proc/sys/user/max_user_namespaces";

fn last_errno() -> i32 {
    std::io::Error::last_os_error().raw_os_error().unwrap_or(0)
}

fn read_max() -> Option<usize> {
    std::fs::read_to_string(MAX_FILE).ok()?.trim().parse().ok()
}

fn write_max(count: usize) -> bool {
    std::fs::write(MAX_FILE, format!("{count}\n")).is_ok()
}

/// Run `body` in a child and hand its two answers back through a pipe: how many
/// user namespaces it made, and the errno of the first refusal (0 if none).
fn child_makes_user_namespaces(limit: usize) -> (usize, i32) {
    let mut fds = [0i32; 2];
    if unsafe { libc::pipe(fds.as_mut_ptr()) } != 0 {
        return (0, last_errno());
    }
    let pid = unsafe { libc::fork() };
    if pid < 0 {
        return (0, last_errno());
    }
    if pid == 0 {
        unsafe { libc::close(fds[0]) };
        let mut made = 0usize;
        let mut refusal = 0i32;
        for _ in 0..limit {
            if unsafe { libc::unshare(libc::CLONE_NEWUSER) } == 0 {
                made += 1;
            } else {
                refusal = last_errno();
                break;
            }
        }
        let words = [made as i32, refusal];
        unsafe {
            libc::write(
                fds[1],
                words.as_ptr().cast::<libc::c_void>(),
                core::mem::size_of_val(&words),
            )
        };
        unsafe { libc::_exit(0) };
    }
    unsafe { libc::close(fds[1]) };
    let mut words = [0i32; 2];
    let got = unsafe {
        libc::read(
            fds[0],
            words.as_mut_ptr().cast::<libc::c_void>(),
            core::mem::size_of_val(&words),
        )
    };
    unsafe { libc::close(fds[0]) };
    let mut status = 0;
    unsafe { libc::waitpid(pid, &mut status, 0) };
    if got != core::mem::size_of_val(&words) as isize {
        return (0, last_errno());
    }
    (words[0] as usize, words[1])
}

/// One child, one `unshare(CLONE_NEWUSER)`: accepted or refused.
fn one_user_namespace() -> bool {
    let mut fds = [0i32; 2];
    if unsafe { libc::pipe(fds.as_mut_ptr()) } != 0 {
        return false;
    }
    let pid = unsafe { libc::fork() };
    if pid < 0 {
        return false;
    }
    if pid == 0 {
        unsafe { libc::close(fds[0]) };
        let answer = unsafe { libc::unshare(libc::CLONE_NEWUSER) };
        unsafe {
            libc::write(fds[1], answer.to_ne_bytes().as_ptr().cast(), 4);
            libc::_exit(0);
        }
    }
    unsafe { libc::close(fds[1]) };
    let mut answer = -1i32;
    let got = unsafe { libc::read(fds[0], (&mut answer as *mut i32).cast(), 4) };
    unsafe { libc::close(fds[0]) };
    let mut status = 0;
    unsafe { libc::waitpid(pid, &mut status, 0) };
    got == 4 && answer == 0
}

/// The other door: one `clone(CLONE_NEWUSER)` child, reporting the errno the
/// call answered with (0 when the child was made and reaped).
fn clone_user_namespace() -> i32 {
    let pid = unsafe {
        libc::syscall(
            libc::SYS_clone,
            (libc::CLONE_NEWUSER | libc::SIGCHLD) as usize,
            0usize,
            0usize,
            0usize,
            0usize,
        )
    };
    if pid < 0 {
        return last_errno();
    }
    if pid == 0 {
        unsafe { libc::_exit(0) };
    }
    let mut status = 0;
    unsafe { libc::waitpid(pid as i32, &mut status, 0) };
    0
}

fn main() {
    println!("t-userns-max");
    let mut r = Report::new();

    // Making a user namespace asks for no capability at all, so this program is
    // meaningful as an ordinary user too; the *knob* is root's.
    if unsafe { libc::geteuid() } != 0 {
        println!("note: not root; the user-namespace ceiling is written by root");
        r.check("the user-namespace ceiling needs a privileged caller", true);
        r.finish();
    }

    let original = read_max();
    r.check(
        "max_user_namespaces reports a decimal ceiling",
        original.is_some_and(|count| count > 0),
    );
    let Some(original) = original else {
        r.finish();
    };

    let lowered = write_max(1);
    r.check("max_user_namespaces can be lowered", lowered);
    if !lowered {
        r.finish();
    }

    // A ceiling already spent by earlier tests makes zero successes just as
    // valid as one; the refusal and the errno are the claim.
    let (made, refusal) = child_makes_user_namespaces(8);
    r.check(
        &format!("the next user namespace is refused with ENOSPC (got {refusal}, made {made})"),
        refusal == libc::ENOSPC,
    );
    r.check(
        &format!("a ceiling of one made at most one user namespace (made {made})"),
        made <= 1,
    );
    // The same allowance covers `clone`'s door: Linux refused the third live
    // namespace to a fresh uid through either call with ENOSPC, and a child
    // made here is charged whether or not it exits at once.
    let cloned = clone_user_namespace();
    r.check(
        &format!("clone(CLONE_NEWUSER) is refused at the same ceiling (got {cloned})"),
        cloned == libc::ENOSPC,
    );

    let restored = write_max(original);
    r.check("the original max_user_namespaces is restored", restored);
    r.check(
        "the restored ceiling accepts the next user namespace",
        restored && one_user_namespace(),
    );

    r.finish();
}
