//! t-leader-exit - the group outlives its leader, and `/proc` must say whose it
//! is.
//!
//! The report this pins (`docs/notes/03-filesystem.md` §3.42): `hx` (helix)
//! quits with `:q`, the editor closes, and the shell never prints a prompt
//! again while `^C`/`^Z` only echo. Under `strace` the run reads
//!
//! ```text
//! 2605  exit_group(0 <unfinished ...>
//! 2605  +++ exited with 0 +++
//! 2606  exit(0 <unfinished ...>        <- never completes
//! ```
//!
//! so the leader's group exit completed while a worker's `exit` did not, the
//! group never died, and the shell's child wait could not return.
//!
//! # What the kernel promises, measured on a current host
//!
//! Two facts a process's own threads depend on, and this kernel gets the pair
//! wrong together:
//!
//! * a **worker's** `exit` (Linux's `pthread_exit`, `SYS_exit`) ends that thread
//!   and returns its slot to the machine - the process keeps running on its
//!   siblings, and nothing may go on naming an id that is free;
//! * the **group's** identity survives its leader: `/proc/<worker>/status`'s
//!   `Tgid:` is the leader's pid, never the worker's own tid, for as long as any
//!   thread of the group lives - Linux keeps the `struct pid`, so the number is
//!   not something a dead task can take with it.
//!
//! A kernel that frees a worker's slot while its `tgid` still names the group
//! lets the next task to take that slot inherit the name: the group is then
//! described by a slot that belongs to a stranger, `Threads:` counts a task the
//! group never had, and every `task.tgid == tgid` scan in the scheduler walks
//! somebody else's process.
//!
//! The claims are read from `/proc` rather than from a hang, for `t-thread-join`'s
//! reason: a hang is reported by the sweep as `timeout`, not as a named failure,
//! and cannot say which half was wrong.

use mpos_user_tests::Report;

/// One `/proc/<pid>/status` field's value, as text.
fn status_field(pid: i32, field: &str) -> Option<String> {
    let text = std::fs::read_to_string(format!("/proc/{pid}/status")).ok()?;
    for line in text.lines() {
        if let Some(rest) = line.strip_prefix(field) {
            return Some(rest.trim_start_matches(':').trim().to_string());
        }
    }
    None
}

/// `/proc/<pid>/stat`'s state letter: the third field, after the parenthesised
/// name - whose own parentheses and spaces make a split on whitespace wrong.
fn stat_state(pid: i32) -> Option<char> {
    let text = std::fs::read_to_string(format!("/proc/{pid}/stat")).ok()?;
    let after = &text[text.rfind(')')? + 1..];
    after.split_whitespace().next()?.chars().next()
}

/// Sleep until `cond` or `within` elapses; answers whether it became true.
fn within(within_ms: u64, mut cond: impl FnMut() -> bool) -> bool {
    let started = std::time::Instant::now();
    while started.elapsed() < std::time::Duration::from_millis(within_ms) {
        if cond() {
            return true;
        }
        std::thread::sleep(std::time::Duration::from_millis(5));
    }
    cond()
}

/// A fork of this process whose **leader** leaves on the thread door while a
/// worker stays, and which answers the worker's tid through a pipe.
///
/// The leader's departure is `SYS_exit` (Linux's `pthread_exit`): the process
/// stays up on its worker and the leader becomes the zombie this kernel keeps
/// for a group whose last thread has not gone. The worker then parks, so the
/// state under test is the one the report was left in, and a parent can read it
/// before the group ends.
fn spawn_leader_leaves() -> Option<(i32, i32)> {
    let mut report = [0i32; 2];
    if unsafe { libc::pipe(report.as_mut_ptr()) } != 0 {
        return None;
    }
    let pid = unsafe { libc::fork() };
    if pid == 0 {
        unsafe { libc::close(report[0]) };
        let fd = report[1];
        let (tid_tx, tid_rx) = std::sync::mpsc::channel::<i32>();
        let _worker = std::thread::spawn(move || {
            let _ = tid_tx.send(unsafe { libc::syscall(libc::SYS_gettid) } as i32);
            // Park, not sleep: the parent reads the state while this thread is
            // still here, and a bounded sleep could end the group mid-read.
            loop {
                std::thread::sleep(std::time::Duration::from_millis(50));
            }
        });
        let tid = tid_rx
            .recv_timeout(std::time::Duration::from_secs(2))
            .unwrap_or(0);
        let word = tid.to_ne_bytes();
        unsafe { libc::write(fd, word.as_ptr().cast(), word.len()) };
        unsafe { libc::close(fd) };
        if tid == 0 {
            unsafe { libc::_exit(1) };
        }
        // The thread door: this thread only, the group lives on its worker.
        unsafe { libc::syscall(libc::SYS_exit, 0 as libc::c_long) };
        loop {
            std::thread::sleep(std::time::Duration::from_millis(50));
        }
    }
    unsafe { libc::close(report[1]) };
    let mut buf = [0u8; 4];
    let tid = match unsafe { libc::read(report[0], buf.as_mut_ptr().cast(), 4) } {
        4 => i32::from_ne_bytes(buf),
        _ => 0,
    };
    unsafe { libc::close(report[0]) };
    (tid != 0).then_some((pid, tid))
}

fn main() {
    let mut r = Report::new();

    let Some((leader, worker)) = spawn_leader_leaves() else {
        r.check(
            "a group can be made whose leader leaves and whose worker stays",
            false,
        );
        r.finish();
    };

    // The leader becomes a zombie, as Linux keeps it for a group with threads
    // left - the same claim `t-exit-group`'s B section makes, read here because
    // everything below is about the group *after* that.
    let zombie = within(2000, || stat_state(leader) == Some('Z'));
    r.check(
        "the leader that leaves under a live worker is a zombie",
        zombie,
    );

    // Claim 1: the group's identity is the leader's number, read from the
    // worker's own directory. This is the half the report's `Tgid` reading
    // showed wrong (`Tgid` answering the worker's tid, which cannot name a
    // group whose leader still holds the slot).
    let tgid = status_field(worker, "Tgid");
    r.check(
        &format!("the worker's Tgid is the leader's pid ({leader}), read {tgid:?}"),
        tgid.as_deref() == Some(leader.to_string().as_str()),
    );

    // Claim 2: the group's census still counts the zombie leader. Measured on
    // a current host: `Threads` reads **2** here - Linux's `nr_threads` counts
    // every task of the group, and a leader that left on the thread door is
    // still a task until its group ends and it is reaped. The reading was
    // written down as `1` first and the host answered `2`, which is the point
    // of measuring before asserting.
    let threads = status_field(worker, "Threads");
    r.check(
        &format!("and the group still counts the zombie leader, read {threads:?}"),
        threads.as_deref() == Some("2"),
    );

    // Claim 3: the worker is not a child the parent may collect. A thread has
    // no corpse of its own, and a wait that answered here would be reporting a
    // death nobody can own.
    let mut status = 0;
    let pressed = unsafe { libc::waitpid(worker, &mut status, libc::WNOHANG) };
    r.check(
        "the worker is nobody's child (ECHILD)",
        pressed == -1 && std::io::Error::last_os_error().raw_os_error() == Some(libc::ECHILD),
    );

    // Claim 4: the whole point of the report. The group's death answers at the
    // **leader**, once its last thread goes - so the shell's wait returns.
    //
    // The poll is bounded and the blocking wait behind it is not: a sweep has a
    // per-program budget, and a pin that blocks for ever on the broken kernel is
    // reported as `timeout` rather than as this claim. So a group that will not
    // die is answered here as a failed claim, and the program ends - which is
    // what the report's own shell could not do.
    unsafe { libc::kill(worker, libc::SIGKILL) };
    let mut status = 0;
    let mut collected = false;
    let answer = within(4000, || {
        let got = unsafe { libc::waitpid(leader, &mut status, libc::WNOHANG) };
        if got == leader {
            collected = true;
            return true;
        }
        false
    });
    r.check(
        "the group's death is collectable at the leader when its last thread goes",
        answer && collected && (libc::WIFSIGNALED(status) || libc::WIFEXITED(status)),
    );

    r.finish();
}
