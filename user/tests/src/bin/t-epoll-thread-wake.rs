//! t-epoll-thread-wake - one thread's `eventfd` write wakes another thread
//! parked in `epoll_wait`, without a clock tick.
//!
//! Pinned here, per epoll(7)/eventfd(2): an `epoll_wait` whose interest list
//! holds an `eventfd` is woken by a **write to that eventfd from another
//! thread**. This is the whole point of the pair, and it is the shape every
//! async runtime's shutdown handshake is built on: the runtime's main thread
//! writes a waker, and the worker parked in `epoll_wait(-1)` wakes to learn it
//! should stop.
//!
//! Why it exists: in the guest, `hx`'s TUI closed cleanly (the terminal was
//! restored) but the process never exited - its two `tokio-runtime-w` threads
//! stayed parked, the leader in `futex` and the worker in `epoll_pwait` with a
//! park count that barely moved, so the shell's `wait4` never returned and the
//! prompt never came back (`docs/notes/03-filesystem.md` §3.45). A worker
//! parked on `epoll_wait(-1)` that a same-process `eventfd` write does not wake
//! is exactly that freeze, and nothing in the suite combined the two calls
//! before this.
//!
//! # Why the claims are counts and not elapsed time
//!
//! A guest under TCG is slow and a busy host is slower, so a claim about
//! milliseconds reddens for reasons that have nothing to do with the kernel.
//! What is being pinned is not "fast", it is **"the wake happened at all"**:
//! the parked thread must return *before* the wait's own generous deadline, and
//! a wait that only ends at its deadline is the defect. So the wait's timeout
//! is long (5 s) and the write arrives early (200 ms); a kernel that never
//! wakes the parker answers 0 at 5 s, which is a verdict, not a timing
//! reading. The same shape `t-poll-idle` uses for its involuntary-switch count.

use mpos_user_tests::Report;
use std::os::fd::{AsRawFd, FromRawFd, OwnedFd};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

/// `struct epoll_event` in the kernel's own shape. The x86_64 ABI packs it to
/// twelve bytes and aarch64 does not, so the record is built at the alignment
/// the machine uses rather than assumed.
#[cfg(target_arch = "x86_64")]
#[repr(C, packed)]
#[derive(Clone, Copy)]
struct EpollEvent {
    events: u32,
    data: u64,
}

#[cfg(not(target_arch = "x86_64"))]
#[repr(C)]
#[derive(Clone, Copy)]
struct EpollEvent {
    events: u32,
    data: u64,
}

const EPOLL_CTL_ADD: i32 = 1;
const EPOLLIN: u32 = 1;

fn last_errno() -> i32 {
    std::io::Error::last_os_error().raw_os_error().unwrap_or(0)
}

fn epoll_create1() -> Result<OwnedFd, i32> {
    let r = unsafe { libc::syscall(libc::SYS_epoll_create1, 0 as libc::c_long) };
    if r < 0 {
        Err(last_errno())
    } else {
        Ok(unsafe { OwnedFd::from_raw_fd(r as i32) })
    }
}

fn epoll_ctl_add(epfd: i32, fd: i32) -> Result<(), i32> {
    let ev = EpollEvent {
        events: EPOLLIN,
        data: 0x1234_5678_9abc_def0,
    };
    let r = unsafe {
        libc::syscall(
            libc::SYS_epoll_ctl,
            epfd as libc::c_long,
            EPOLL_CTL_ADD as libc::c_long,
            fd as libc::c_long,
            &ev as *const EpollEvent as libc::c_long,
        )
    };
    if r < 0 { Err(last_errno()) } else { Ok(()) }
}

/// `epoll_wait` with a millisecond timeout, answering `Ok(reports)` or the
/// errno. The count is the caller's own `maxevents`, which is one record.
fn epoll_wait(epfd: i32, timeout_ms: i32) -> Result<usize, i32> {
    let mut events = [EpollEvent { events: 0, data: 0 }; 1];
    #[cfg(target_arch = "x86_64")]
    let r = unsafe {
        libc::syscall(
            libc::SYS_epoll_wait,
            epfd as libc::c_long,
            events.as_mut_ptr() as libc::c_long,
            1 as libc::c_long,
            timeout_ms as libc::c_long,
        )
    };
    #[cfg(not(target_arch = "x86_64"))]
    let r = unsafe {
        libc::syscall(
            libc::SYS_epoll_pwait,
            epfd as libc::c_long,
            events.as_mut_ptr() as libc::c_long,
            1 as libc::c_long,
            timeout_ms as libc::c_long,
            0 as libc::c_long,
        )
    };
    if r < 0 {
        Err(last_errno())
    } else {
        Ok(r as usize)
    }
}

/// How long the parked thread is willing to wait. Generous on purpose: the
/// claim is that the write wakes it, so a kernel that only answers at the
/// deadline must not look like a slow wake.
const WAIT_MS: i32 = 5000;
/// How long the writer waits before writing, so the reader is certainly
/// parked when the write lands.
const WRITE_AFTER: Duration = Duration::from_millis(200);

fn main() {
    let mut report = Report::new();
    println!("t-epoll-thread-wake");

    let epfd = match epoll_create1() {
        Ok(fd) => fd,
        Err(e) => {
            report.check(
                &format!("epoll_create1(0) makes an instance (errno {e})"),
                false,
            );
            report.finish();
        }
    };
    report.check("epoll_create1(0) makes an instance", true);

    let ev = match rustix::event::eventfd(0, rustix::event::EventfdFlags::empty()) {
        Ok(fd) => fd,
        Err(e) => {
            report.check(&format!("eventfd(0, 0) makes a counter ({e})"), false);
            report.finish();
        }
    };
    report.check("eventfd(0, 0) makes a counter", true);

    let added = epoll_ctl_add(epfd.as_raw_fd(), ev.as_raw_fd());
    report.check(
        &format!("EPOLL_CTL_ADD of the eventfd answers 0 ({added:?})"),
        added.is_ok(),
    );

    // A flag the writer sets before it writes, so a failure can say whether the
    // write itself happened. The write is what must produce the wake; the flag
    // only distinguishes "the writer never ran" from "the writer ran and the
    // parker did not hear it".
    let wrote = Arc::new(AtomicBool::new(false));
    let writer_flag = Arc::clone(&wrote);
    let writer_fd = unsafe { OwnedFd::from_raw_fd(libc::dup(ev.as_raw_fd())) };
    let writer = std::thread::spawn(move || {
        std::thread::sleep(WRITE_AFTER);
        let one: u64 = 1;
        let n = unsafe {
            libc::write(
                writer_fd.as_raw_fd(),
                &one as *const u64 as *const libc::c_void,
                core::mem::size_of::<u64>(),
            )
        };
        if n == core::mem::size_of::<u64>() as isize {
            writer_flag.store(true, Ordering::SeqCst);
        }
        n
    });

    // Park with a long deadline: only the write can end this early.
    let started = Instant::now();
    let answer = epoll_wait(epfd.as_raw_fd(), WAIT_MS);
    let elapsed = started.elapsed();
    let written = writer.join().unwrap_or(-1);
    let did_write = wrote.load(Ordering::SeqCst);

    report.check(
        &format!("the writer thread wrote 8 bytes to the eventfd ({written})"),
        did_write,
    );
    match answer {
        Ok(count) => {
            report.check(
                &format!("epoll_wait reported the eventfd's readiness ({count} record)"),
                count == 1,
            );
            // The verdict: a wake arrives long before the deadline. A park that
            // only ends at WAIT_MS is the freeze this pins, so the bound is a
            // fraction of the wait and not a millisecond figure of its own.
            report.check(
                &format!(
                    "and it woke on the write, not at the {WAIT_MS} ms deadline \
                     ({} ms)",
                    elapsed.as_millis()
                ),
                elapsed < Duration::from_millis(WAIT_MS as u64 / 2),
            );
        }
        Err(e) => {
            report.check(
                &format!("epoll_wait reported the eventfd's readiness (errno {e})"),
                false,
            );
            report.check("and it woke on the write, not at the deadline", false);
        }
    }

    report.finish();
}
