//! t-poll-idle - a `poll` whose descriptors all have wakers must sleep, not
//! tick.
//!
//! The report this pins (`docs/notes/03-filesystem.md` §3.43): run `hx` (helix)
//! in a guest, leave it, and the shell never comes back - and while it waits it
//! burns a core. Read on the machine: the shell sat in `ppoll` with `parks`
//! climbing ~200 a second, and each park lasted almost exactly one clock tick
//! (`park_ns=4 020 000` of a 4 ms tick) while the terminal it watched reported
//! `read=0` - nothing typed, and nothing wrong.
//!
//! That is the shape of the defect: `poll_wait` floored **every** wait at one
//! tick, whether or not the descriptors it watched could announce their own
//! readiness. The floor exists for the nodes that cannot - a `timerfd`, an
//! `eventfd`, a signalfd - whose readiness nobody can push. A tty can
//! (`tty::poll_subscribe` registers the waiter and `receive_byte` wakes it), so
//! an interactive shell's `poll(stdin, -1)` was a 250 Hz timer that could never
//! stay asleep.
//!
//! # What is claimed, and why it is a count rather than a clock
//!
//! A wall clock is not a usable claim here: it moves with the host's load, and a
//! test that fails when the machine is busy is not saying anything about the
//! kernel. The question is instead **how many times the wait came back**, which
//! this program reads from `/proc/<pid>/stat`'s field 42 (`nivcsw`, the
//! involuntary switches) of a child that does nothing but poll its own tty-less
//! stdin. A wait that ticks 250 times a second accumulates switches; one that
//! sleeps does not.
//!
//! A pipe is the descriptor used, not a tty, because a test's stdin is not a
//! terminal in the sweep and the claim must hold either way: a pipe has a waker,
//! so it is the same question - "does a wait with wakers stay asleep".

use mpos_user_tests::Report;
use std::io::Write;

/// How long the child is asked to wait, and how many involuntary switches a
/// *sleeping* wait may pick up in that time.
///
/// A 4 ms tick over one second is 250 polls if the wait cannot stay asleep. The
/// bound is a fifth of that, which leaves room for real wakeups (a signal, a
/// scheduling turn) without admitting the timer.
const WAIT_MS: u64 = 1000;
const SWITCHES_ALLOWED: u64 = 50;

/// `/proc/<pid>/stat`'s field 42 - `nivcsw`, the involuntary context switches.
///
/// The name field is `(comm)` and may contain spaces and parentheses, so the
/// fields are counted from after the **last** `)`, which is what every parser of
/// this file does and what makes field 42 reachable at all.
fn nivcsw(pid: i32) -> Option<u64> {
    let text = std::fs::read_to_string(format!("/proc/{pid}/stat")).ok()?;
    let after = text.rsplit_once(')')?.1;
    // `after` starts with the space before field 3, so field `n` is index `n-3`.
    after.split_whitespace().nth(42 - 3)?.parse().ok()
}

fn main() {
    let mut r = Report::new();

    let mut report = [0i32; 2];
    if unsafe { libc::pipe(report.as_mut_ptr()) } != 0 {
        r.check("a pipe can be made", false);
        r.finish();
    }
    let pid = unsafe { libc::fork() };
    if pid == 0 {
        unsafe { libc::close(report[0]) };
        let rd = report[1];
        // The child: poll a pipe with nothing in it and nothing writing, for a
        // whole second. Every waiter here has a waker (a pipe's write end
        // wakes it), so the wait must be one sleep.
        let mut pfd = libc::pollfd {
            fd: rd,
            events: libc::POLLIN,
            revents: 0,
        };
        let before = nivcsw(unsafe { libc::getpid() }).unwrap_or(0);
        let started = std::time::Instant::now();
        let answer = unsafe { libc::poll(&mut pfd, 1, WAIT_MS as libc::c_int) };
        let elapsed = started.elapsed().as_millis() as u64;
        let after = nivcsw(unsafe { libc::getpid() }).unwrap_or(0);
        let mut out = [0u8; 48];
        let n = format!("{answer} {} {}", after.saturating_sub(before), elapsed);
        let take = n.len().min(out.len());
        out[..take].copy_from_slice(&n.as_bytes()[..take]);
        unsafe { libc::write(report[1], out.as_ptr().cast(), take) };
        unsafe { libc::_exit(0) };
    }
    unsafe { libc::close(report[1]) };
    let mut buf = [0u8; 48];
    let got = unsafe { libc::read(report[0], buf.as_mut_ptr().cast(), buf.len()) };
    unsafe { libc::close(report[0]) };
    let mut status = 0;
    unsafe { libc::waitpid(pid, &mut status, 0) };

    let text = String::from_utf8_lossy(&buf[..got.max(0) as usize])
        .trim()
        .to_string();
    let mut parts = text.split_whitespace();
    let answer: i32 = parts.next().and_then(|v| v.parse().ok()).unwrap_or(-99);
    let switches: u64 = parts
        .next()
        .and_then(|v| v.parse().ok())
        .unwrap_or(u64::MAX);
    let elapsed: u64 = parts.next().and_then(|v| v.parse().ok()).unwrap_or(0);

    // Claim 1: the call is a timeout, not an event. A zero here would mean the
    // pipe reported readable, which is a different bug and would make the
    // switch count meaningless.
    r.check(
        &format!("a poll with nothing to read times out (answered {answer})"),
        answer == 0,
    );
    // Claim 2: it waited the whole second rather than returning early.
    r.check(
        &format!("and it waited its timeout ({elapsed} ms of {WAIT_MS})"),
        elapsed + 50 >= WAIT_MS,
    );
    // Claim 3: the whole point. A wait that ticks once a tick accumulates a
    // quarter of a thousand switches; one that sleeps does not.
    r.check(
        &format!(
            "and it slept rather than ticking ({switches} involuntary switches, bound {SWITCHES_ALLOWED})"
        ),
        switches <= SWITCHES_ALLOWED,
    );

    let _ = std::io::stdout().flush();
    r.finish();
}
