//! t-exit-files - a process's descriptors are closed when it **exits**, not
//! when it is reaped.
//!
//! Pinned here, per exit(2)/pipe(7)/poll(2): the moment a process's last thread
//! leaves, every open file description it held is released - so a pipe's write
//! end it owned stops counting as a writer, and the reader at the other end is
//! told `POLLHUP`. The reap is a *later* event that only frees the slot and the
//! exit code; it is not when the descriptors go. Linux's own moment is
//! `do_exit` -> `exit_files`, which is why a parent may wait for a child's pipes
//! to close and *then* `wait` for the child.
//!
//! Why it exists: `cargo new` never returned. The parent cargo sat in
//! `poll([{fd=4},{fd=6}], 2, -1)` while the `rustfmt` it had spawned was already
//! a zombie (`state=Z`) - but the zombie's `fd 1`/`fd 2` still pointed at the
//! two pipes cargo was waiting to see close, so `writers` never reached zero,
//! `poll_hup()` stayed false, and the wait had no reason to end. The kernel's
//! own heartbeat named the shape: `gone slot 12 ... fds=3 strong=2 sharers=0` -
//! two `Arc`s pointing at the descriptor table and **not one task** naming it,
//! because the release gate asked `Arc::strong_count == 1`, and a table cloned
//! for *reading* (every `current_fds()`, `fds_of`, `pidfd_fd_table`) can be
//! above one with no owner left at all (`docs/notes/03-filesystem.md` §3.47).
//!
//! # The two shapes that put the count above one
//!
//! The gate's question - "how many `Arc`s point at this table" - is not the
//! question it meant - "does any task still name it" - and there are two ways to
//! make the two disagree, both deterministic and both pinned below:
//!
//! * **a thread group.** `clone(CLONE_FILES)` - what every libc's thread
//!   creation asks for - makes two tasks name *one* table, so its count is two
//!   while both live and stays two once both are marked exited. A group that
//!   dies together therefore released nothing at all, and this is the shape a
//!   libc's `exit_group` produces every time a threaded program ends.
//! * **a clone that never unwinds.** `epoll_wait` binds `current_fds()` to a
//!   stack local that lives across its park, and a task killed by a fatal signal
//!   while parked leaves through a `-> !` path - the frame is abandoned, the
//!   `Arc`'s destructor never runs, and the table it names is over-counted for
//!   the rest of the boot. A `SIGALRM` from the task's own `alarm` is the
//!   simplest way to die inside that park.
//!
//! Neither claim is about the *reader* of the pipe, which is why both are made
//! in the parent: the question is whether the writer's descriptors went, and a
//! `POLLHUP` is how the kernel tells anyone. A kernel that only closes them at
//! the reap is still wrong here - the reader's wait is what pays for it - and
//! both children are deliberately **not** reaped before the claim, so "closed at
//! exit" and "closed at reap" cannot be confused.
//!
//! # The migration
//!
//! No `rustix` here, and not for the usual reason: every claim needs a `fork`ed
//! child that dies in a specific way, a `pthread_create` with musl's own flags,
//! and a `poll` whose `revents` is read beside its count. The child's whole life
//! is `libc`'s - the raw doors are what let it leave through `_exit` without
//! running the parent's `Report` or its buffered stdout.
//!
//! Run as `MPOS_ON_HOST=1 ./target/x86_64-unknown-linux-gnu/debug/t-exit-files`
//! it is a reference against the host's own kernel, where both claims hold.

use mpos_user_tests::Report;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

/// `poll(2)`'s bits, from the ABI's own vocabulary - `poll.h`'s `POLLIN` is
/// `0x001` and `POLLHUP` is `0x010` on both machines.
const POLLIN: libc::c_short = 0x001;
const POLLHUP: libc::c_short = 0x010;

/// How long the reader waits for a `POLLHUP` that is owed to it. Wide enough
/// that a loaded TCG lane cannot be the reason it did not arrive, and bounded so
/// a kernel that never closes the pipe reddens the claim instead of hanging the
/// lane: the whole point is that the wait *ends*, so a claim that could block
/// forever would turn this program into a timeout rather than a failure.
const PATIENCE_MS: libc::c_int = 5_000;

/// How long the group shape's leader waits for its sibling to be born before it
/// ends the group. The sibling announces itself through [`SIBLING_UP`], so this
/// is only the outer bound on a machine whose thread creation is slower than
/// anything this runs on.
const SIBLING_WAIT: Duration = Duration::from_secs(5);

/// Set by the group shape's sibling once it is running, so the leader ends the
/// group with the sibling *certainly* in it. Without it the leader could `_exit`
/// before the sibling existed, leaving one task naming the table - a shape the
/// old gate served, which would make the claim pass for the wrong reason.
static SIBLING_UP: AtomicBool = AtomicBool::new(false);

fn pipe_pair() -> (i32, i32) {
    let mut fds = [0i32; 2];
    let rc = unsafe { libc::pipe(fds.as_mut_ptr()) };
    assert_eq!(rc, 0, "a pipe is a door this machine opens");
    (fds[0], fds[1])
}

fn close(fd: i32) {
    unsafe {
        libc::close(fd);
    }
}

/// `poll(fd, POLLIN, timeout_ms)` - the reader's whole question, answered as the
/// raw count plus the `revents` the kernel filled in.
fn poll_read(fd: i32, timeout_ms: libc::c_int) -> (isize, libc::c_short) {
    let mut pfd = libc::pollfd {
        fd,
        events: POLLIN,
        revents: 0,
    };
    let n = unsafe { libc::poll(&mut pfd, 1, timeout_ms) };
    (n as isize, pfd.revents)
}

/// The *machine's* `struct epoll_event`: twelve bytes with `data` at 4 on
/// x86_64 and sixteen with `data` at 8 on aarch64, because Linux packs the
/// record on the first machine only (`EPOLL_PACKED`). Copied from `t-epoll`,
/// which measures the layout itself.
#[cfg(target_arch = "x86_64")]
#[repr(C, packed(4))]
#[derive(Clone, Copy)]
struct Ev {
    events: u32,
    data: u64,
}
#[cfg(target_arch = "aarch64")]
#[repr(C)]
#[derive(Clone, Copy)]
struct Ev {
    events: u32,
    data: u64,
}

fn last_errno() -> i32 {
    std::io::Error::last_os_error().raw_os_error().unwrap_or(0)
}

/// `epoll_create1(0)`: an interest list with nothing on it, which is the whole
/// point - the wait below has nothing to be ready about and can only be ended by
/// a signal.
fn epoll_create1() -> i32 {
    let r = unsafe { libc::syscall(libc::SYS_epoll_create1, 0 as libc::c_long) };
    if r < 0 { -last_errno() } else { r as i32 }
}

/// `epoll_wait(epfd, events, 1, -1)`, with no deadline at all. On the second
/// machine this is `epoll_pwait` with a null signal mask, arm64's only spelling
/// of the wait (`nr_aarch64.rs`: `EPOLL_WAIT = 64029; // no arm64 number`).
fn epoll_wait_forever(epfd: i32) -> isize {
    let mut events = [Ev { events: 0, data: 0 }; 1];
    #[cfg(target_arch = "x86_64")]
    let r = unsafe {
        libc::syscall(
            libc::SYS_epoll_wait,
            epfd as libc::c_long,
            events.as_mut_ptr() as libc::c_long,
            1 as libc::c_long,
            -1 as libc::c_long,
        )
    };
    #[cfg(target_arch = "aarch64")]
    let r = unsafe {
        libc::syscall(
            libc::SYS_epoll_pwait,
            epfd as libc::c_long,
            events.as_mut_ptr() as libc::c_long,
            1 as libc::c_long,
            -1 as libc::c_long,
            0 as libc::c_long,
            0 as libc::c_long,
        )
    };
    if r < 0 {
        -last_errno() as isize
    } else {
        r as isize
    }
}

fn main() {
    println!("t-exit-files");
    let mut r = Report::new();

    // ---- shape 1: a thread group's last thread out closes the table -------
    //
    // The child `fork`s (so its table is its own, count one), spawns a sibling
    // through `pthread_create` - which is `clone(CLONE_FILES)`, taking the count
    // to two - and then ends the group with `_exit`. Both tasks are marked
    // exited by the same `exit_group`, and **no task** names the table any more;
    // the two `Arc`s are the two task slots. The old gate read that as "still
    // owned" and left the write end open.
    let (rd, wr) = pipe_pair();
    let group_pid = unsafe { libc::fork() };
    if group_pid == 0 {
        // The child. Its stdout is the parent's buffer, so nothing here prints:
        // `_exit` is what leaves without flushing it.
        close(rd);
        let sibling = std::thread::spawn(|| {
            SIBLING_UP.store(true, Ordering::SeqCst);
            // Park until the leader's `_exit` ends the group. Long enough that
            // the leader is always the one that ends it.
            std::thread::sleep(Duration::from_secs(60));
        });
        let deadline = std::time::Instant::now() + SIBLING_WAIT;
        while !SIBLING_UP.load(Ordering::SeqCst) && std::time::Instant::now() < deadline {
            std::thread::sleep(Duration::from_millis(10));
        }
        // Whether the sibling came up is the parent's claim to make, not this
        // branch's: it reads the same word through the shared address space.
        drop(sibling);
        unsafe { libc::_exit(0) };
    }
    close(wr);
    r.check("the group shape's fork succeeds", group_pid > 0);

    let (n, revents) = poll_read(rd, PATIENCE_MS);
    r.check(
        "a thread group's exit closes the descriptors it held",
        n == 1 && revents & POLLHUP != 0,
    );

    let mut status: libc::c_int = 0;
    let reaped = unsafe { libc::waitpid(group_pid, &mut status, 0) };
    r.check("the group shape's child is reaped", reaped == group_pid);
    close(rd);

    // ---- shape 2: a clone abandoned by a death inside a park --------------
    //
    // The child `fork`s (count one), binds `current_fds()` to a local that lives
    // across `epoll_wait`'s park (count two), and is killed by its own
    // `SIGALRM` while parked. `die_of_fatal_signal` leaves through a `-> !`
    // path, so the local's `Arc` is never dropped - and the table it names is
    // still the child's only owner. `epoll_wait` is the door that holds such a
    // clone today; the claim is about the release, not about that function.
    let (rd2, wr2) = pipe_pair();
    let park_pid = unsafe { libc::fork() };
    if park_pid == 0 {
        close(rd2);
        let epfd = epoll_create1();
        if epfd < 0 {
            unsafe { libc::_exit(1) };
        }
        // One second is far more than reaching the park takes, and the wait
        // itself has no deadline, so the signal is the only way out.
        unsafe { libc::alarm(1) };
        epoll_wait_forever(epfd);
        // Only reached if the alarm did not end the wait - which is itself a
        // failure, and the parent's poll will say so.
        unsafe { libc::_exit(2) };
    }
    close(wr2);
    r.check("the park shape's fork succeeds", park_pid > 0);

    let (n2, revents2) = poll_read(rd2, PATIENCE_MS);
    r.check(
        "a task killed inside a park still closes its descriptors",
        n2 == 1 && revents2 & POLLHUP != 0,
    );

    let mut status2: libc::c_int = 0;
    let reaped2 = unsafe { libc::waitpid(park_pid, &mut status2, 0) };
    r.check("the park shape's child is reaped", reaped2 == park_pid);
    r.check(
        "and it died of the alarm it armed",
        libc::WIFSIGNALED(status2) && libc::WTERMSIG(status2) == libc::SIGALRM,
    );
    close(rd2);

    r.finish();
}
