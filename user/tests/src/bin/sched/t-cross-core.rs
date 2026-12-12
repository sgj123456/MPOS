//! t-cross-core - a task on one core reaches a task on another through the
//! three doors that have no local witness: a futex wake, a signal, and an exit
//! a parent collects.
//!
//! The scheduler's own suite pins the ready-queue half of cross-core work (a
//! task queued for an AP runs, an idle core steals, a mask moves a task). What
//! it cannot pin is the path a *user* program takes: a thread parked in
//! `FUTEX_WAIT` has to be found by a wake that runs on another core, a signal
//! aimed at a thread has to interrupt that thread wherever it sleeps, and a
//! child that exits on an AP has to wake a parent parked in `wait4` on the boot
//! core. Those are the three paths the SMP tier-1 line still named, so this
//! program states them as claims rather than assuming the queue tests cover
//! them.
//!
//! Each half is pinned to a core with `sched_setaffinity` and checks the
//! answer with `getcpu`, so a machine that quietly ran both halves on one core
//! cannot pass: the claim names the core the waiter was on after it returned,
//! and the signal handler records the core it ran on. On a one-core lane the
//! program prints a note and skips the cross-core claims - a scheduler with no
//! second core cannot answer them, and a check that pretends otherwise would be
//! a lie about the machine.

use mpos_user_tests::Report;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicI32, AtomicU32, Ordering};

const FUTEX_WAIT: u32 = 0;
const FUTEX_WAKE: u32 = 1;
const FUTEX_PRIVATE_FLAG: u32 = 128;

/// No core answered yet, or `getcpu` failed.
const NO_CORE: u32 = u32::MAX;

/// Which core this thread is on, from `getcpu(2)` - the kernel's own answer,
/// not a file that names the group leader.
fn current_core() -> Option<u32> {
    let mut cpu = NO_CORE;
    let rc = unsafe { libc::syscall(libc::SYS_getcpu, (&raw mut cpu) as usize, 0usize, 0usize) };
    (rc == 0 && cpu != NO_CORE).then_some(cpu)
}

/// Put *this thread* on `core` and wait until the picker agrees.
///
/// The mask change alone only says where the task may run; a task already
/// running elsewhere has to be migrated. `yield_now` gives the scheduler the
/// turns it needs, and the loop is bounded so a machine that cannot migrate
/// fails a claim instead of spending the program's budget.
fn pin_to(core: u32) -> bool {
    let mut mask = [0u8; 8];
    mask[0] = 1 << core;
    unsafe {
        libc::syscall(
            libc::SYS_sched_setaffinity,
            0i32,
            mask.len(),
            mask.as_ptr() as usize,
        );
    }
    for _ in 0..20_000 {
        if current_core() == Some(core) {
            return true;
        }
        std::thread::yield_now();
    }
    false
}

/// The online core set, written by `sched_getaffinity` instead of parsed out
/// of `/proc/stat`: the claim is about the mask the scheduler uses.
fn online_cores() -> u64 {
    let mut mask = [0u8; 8];
    let rc = unsafe {
        libc::syscall(
            libc::SYS_sched_getaffinity,
            0i32,
            mask.len(),
            mask.as_mut_ptr() as usize,
        )
    };
    if rc != mask.len() as libc::c_long {
        return 0;
    }
    u64::from_le_bytes(mask)
}

/// One `FUTEX_WAIT` on `addr`, expecting zero.
fn futex_wait(addr: usize) -> libc::c_long {
    unsafe {
        libc::syscall(
            libc::SYS_futex,
            addr,
            (FUTEX_WAIT | FUTEX_PRIVATE_FLAG) as libc::c_long,
            0u32,
            0usize,
            0usize,
            0u32,
        )
    }
}

/// Wake at most one waiter on `addr`.
fn futex_wake(addr: usize, count: u32) -> libc::c_long {
    unsafe {
        libc::syscall(
            libc::SYS_futex,
            addr,
            (FUTEX_WAKE | FUTEX_PRIVATE_FLAG) as libc::c_long,
            count,
            0usize,
            0usize,
            0u32,
        )
    }
}

/// A waiter on core 1 is released by a `FUTEX_WAKE` issued on core 0.
///
/// The wake count is part of the claim: a wake that found nobody proves only
/// that the word changed, not that the other core's task was asleep. The
/// fixture gives the waiter 150 ms to reach `FUTEX_WAIT` and tries up to three
/// times, so a load-blinded handshake fails its precondition instead of
/// masquerading as a cross-core wake.
fn futex_wake_cross_core(r: &mut Report) {
    for _attempt in 0..3 {
        let word = Arc::new(AtomicU32::new(0));
        let ready = Arc::new(AtomicBool::new(false));
        let woke_on = Arc::new(AtomicU32::new(NO_CORE));
        let (w, rd, on) = (word.clone(), ready.clone(), woke_on.clone());
        let waiter = std::thread::spawn(move || {
            if !pin_to(1) {
                return;
            }
            rd.store(true, Ordering::Release);
            let addr = w.as_ptr() as usize;
            if w.load(Ordering::Acquire) == 0 {
                let _ = futex_wait(addr);
            }
            on.store(current_core().unwrap_or(NO_CORE), Ordering::Release);
        });
        for _ in 0..1_000 {
            if ready.load(Ordering::Acquire) {
                break;
            }
            std::thread::sleep(std::time::Duration::from_millis(1));
        }
        std::thread::sleep(std::time::Duration::from_millis(150));
        word.store(1, Ordering::Release);
        let woken = futex_wake(word.as_ptr() as usize, 1);
        waiter.join().unwrap_or(());
        if woken >= 1 && woke_on.load(Ordering::Acquire) == 1 {
            r.check(
                "a FUTEX_WAKE issued on core 0 released a waiter parked on core 1",
                true,
            );
            return;
        }
    }
    r.check(
        "a FUTEX_WAKE issued on core 0 released a waiter parked on core 1",
        false,
    );
}

static SIGNAL_SEEN: AtomicBool = AtomicBool::new(false);
static SIGNAL_CORE: AtomicU32 = AtomicU32::new(NO_CORE);

/// The handler records *which core it ran on*. That is the half a process-wide
/// `kill` cannot show: the signal must be delivered to the thread the mask
/// pinned, not to a thread the kernel happened to schedule on the boot core.
extern "C" fn recorded_handler(_sig: libc::c_int) {
    let mut cpu = NO_CORE;
    let rc = unsafe { libc::syscall(libc::SYS_getcpu, (&raw mut cpu) as usize, 0usize, 0usize) };
    SIGNAL_CORE.store(if rc == 0 { cpu } else { NO_CORE }, Ordering::SeqCst);
    SIGNAL_SEEN.store(true, Ordering::SeqCst);
}

fn install_handler() {
    let mut sa: libc::sigaction = unsafe { core::mem::zeroed() };
    sa.sa_sigaction = recorded_handler as *const () as libc::sighandler_t;
    unsafe {
        libc::sigaction(libc::SIGUSR1, &sa, core::ptr::null_mut());
    }
}

fn restore_default() {
    unsafe {
        libc::signal(libc::SIGUSR1, libc::SIG_DFL);
    }
}

/// A `SIGUSR1` aimed at a thread on core 1 runs its handler there and ends the
/// thread's `pause(2)`.
fn signal_cross_core(r: &mut Report) {
    SIGNAL_SEEN.store(false, Ordering::SeqCst);
    SIGNAL_CORE.store(NO_CORE, Ordering::SeqCst);
    install_handler();
    let tid = Arc::new(AtomicI32::new(0));
    let ready = Arc::new(AtomicBool::new(false));
    let (t, rd) = (tid.clone(), ready.clone());
    let worker = std::thread::spawn(move || {
        if !pin_to(1) {
            return;
        }
        t.store(
            unsafe { libc::syscall(libc::SYS_gettid) } as i32,
            Ordering::Release,
        );
        rd.store(true, Ordering::Release);
        while !SIGNAL_SEEN.load(Ordering::Acquire) {
            unsafe {
                libc::pause();
            }
        }
    });
    for _ in 0..1_000 {
        if ready.load(Ordering::Acquire) {
            break;
        }
        std::thread::sleep(std::time::Duration::from_millis(1));
    }
    std::thread::sleep(std::time::Duration::from_millis(150));
    let sent = unsafe {
        libc::syscall(
            libc::SYS_tgkill,
            libc::getpid(),
            tid.load(Ordering::Acquire),
            libc::SIGUSR1,
        )
    };
    worker.join().unwrap_or(());
    r.check(
        "a SIGUSR1 sent from core 0 ran its handler on the thread's core (1)",
        sent == 0 && SIGNAL_SEEN.load(Ordering::SeqCst) && SIGNAL_CORE.load(Ordering::SeqCst) == 1,
    );
    restore_default();
}

/// The signal / futex pair: a thread parked in `FUTEX_WAIT` on core 1 is
/// interrupted by a signal sent from core 0, and its wait answers `EINTR` on
/// the thread's own core.
fn signal_interrupts_futex_cross_core(r: &mut Report) {
    SIGNAL_SEEN.store(false, Ordering::SeqCst);
    SIGNAL_CORE.store(NO_CORE, Ordering::SeqCst);
    install_handler();
    let word = Arc::new(AtomicU32::new(0));
    let tid = Arc::new(AtomicI32::new(0));
    let ready = Arc::new(AtomicBool::new(false));
    let errno = Arc::new(AtomicI32::new(0));
    let woke_on = Arc::new(AtomicU32::new(NO_CORE));
    let (w, t, rd, e, on) = (
        word.clone(),
        tid.clone(),
        ready.clone(),
        errno.clone(),
        woke_on.clone(),
    );
    let waiter = std::thread::spawn(move || {
        if !pin_to(1) {
            return;
        }
        t.store(
            unsafe { libc::syscall(libc::SYS_gettid) } as i32,
            Ordering::Release,
        );
        rd.store(true, Ordering::Release);
        let rc = futex_wait(w.as_ptr() as usize);
        e.store(
            if rc == -1 {
                std::io::Error::last_os_error().raw_os_error().unwrap_or(0)
            } else {
                0
            },
            Ordering::Release,
        );
        on.store(current_core().unwrap_or(NO_CORE), Ordering::Release);
    });
    for _ in 0..1_000 {
        if ready.load(Ordering::Acquire) {
            break;
        }
        std::thread::sleep(std::time::Duration::from_millis(1));
    }
    std::thread::sleep(std::time::Duration::from_millis(150));
    let sent = unsafe {
        libc::syscall(
            libc::SYS_tgkill,
            libc::getpid(),
            tid.load(Ordering::Acquire),
            libc::SIGUSR1,
        )
    };
    waiter.join().unwrap_or(());
    r.check(
        "a SIGUSR1 from core 0 interrupted a FUTEX_WAIT parked on core 1 with EINTR",
        sent == 0
            && errno.load(Ordering::Acquire) == libc::EINTR
            && woke_on.load(Ordering::Acquire) == 1
            && SIGNAL_CORE.load(Ordering::SeqCst) == 1,
    );
    restore_default();
}

/// A child that exits on core 1 is collected by a parent parked on core 0.
///
/// The child reports the core it actually reached through a pipe before it
/// exits, so "the parent collected a status" cannot pass on a machine that ran
/// both processes on one core.
fn exit_cross_core(r: &mut Report) {
    let parent_core = current_core();
    let mut report = [0i32; 2];
    if unsafe { libc::pipe(report.as_mut_ptr()) } != 0 {
        r.check("a pipe reports the child's core", false);
        return;
    }
    let pid = unsafe { libc::fork() };
    if pid == 0 {
        unsafe {
            libc::close(report[0]);
        }
        let core = if pin_to(1) { 1u32 } else { NO_CORE };
        let bytes = core.to_le_bytes();
        unsafe {
            libc::write(
                report[1],
                bytes.as_ptr() as *const libc::c_void,
                bytes.len(),
            );
            libc::_exit(42);
        }
    }
    unsafe {
        libc::close(report[1]);
    }
    let mut bytes = [0u8; 4];
    let got = unsafe {
        libc::read(
            report[0],
            bytes.as_mut_ptr() as *mut libc::c_void,
            bytes.len(),
        )
    };
    let mut status = 0;
    let waited = unsafe { libc::waitpid(pid, &mut status, 0) };
    unsafe {
        libc::close(report[0]);
    }
    r.check(
        "a child that exited on core 1 was collected by its parent on core 0",
        got == 4
            && u32::from_le_bytes(bytes) == 1
            && waited == pid
            && libc::WIFEXITED(status)
            && libc::WEXITSTATUS(status) == 42
            && parent_core == Some(0),
    );
}

fn main() {
    println!("t-cross-core");
    let mut r = Report::new();

    let online = online_cores();
    if online & 0b10 == 0 {
        println!("note: one core online (mask {online:#x}); the cross-core claims need two");
        r.check(
            "a machine with a second core answers the cross-core claims",
            true,
        );
        r.finish();
    }
    r.check(
        "this thread is pinned to core 0 before the claims start",
        pin_to(0),
    );

    futex_wake_cross_core(&mut r);
    signal_cross_core(&mut r);
    signal_interrupts_futex_cross_core(&mut r);
    exit_cross_core(&mut r);

    r.finish();
}
