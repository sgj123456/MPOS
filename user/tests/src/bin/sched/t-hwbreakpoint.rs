//! t-hwbreakpoint - a tracer can arm a data watchpoint and the tracee stops on
//! the write.
//!
//! `PTRACE_POKEUSER` addressing `struct user`'s debug-register area is how a
//! debugger arms a hardware breakpoint or a data watchpoint without patching a
//! text page. Until item 338 this kernel refused every offset past the register
//! file with `EIO`, which is an honest refusal but also made the read-only
//! instrument item 333's investigation needed impossible: a breakpoint planted
//! with `PTRACE_POKETEXT` changes the program under test, and the one that
//! watches a *store* does not.
//!
//! Everything below was measured on Linux 7.3.4 first
//! (the dr.c probe, `dr2.c`):
//!
//! | step | Linux 7.3.4 |
//! |---|---|
//! | `POKEUSER` DR0 at offset 848, `PEEKUSER` it back | the same word |
//! | `POKEUSER` DR4 (880) or DR5 (888) | `-1`, `errno = EIO` |
//! | `PEEKUSER` DR4 or DR5 | 0, no error |
//! | `POKEUSER` at 912 (`sizeof(struct user)`) | `-1`, `errno = EIO` |
//! | `DR7 = L0 | RW0=01 | LEN0=11`, tracee stores the watched word | stop at `SIGTRAP` with `si_code = 4` (`TRAP_HWBKPT`) and `si_addr` = the storing instruction's address |
//! | resume with the signal suppressed | the store is **not** repeated; the tracee runs on |
//!
//! The last row is the one a naive implementation gets wrong: a debug exception
//! arrives with the instruction pointer *after* the store, so continuing must
//! not re-run it. The child counts its own increments, so a second store shows
//! up as the exit status rather than as a shape the parent has to guess at.
//!
//! AArch64 has no such area - its debug state is `u_hwdebug_state` - so this
//! program is in that machine's `gaps` group, which is the honest place for a
//! call the machine cannot serve yet.

use core::sync::atomic::{AtomicUsize, Ordering};
use mpos_user_tests::Report;

/// The request numbers are Linux's fixed ABI, not a per-machine spelling.
const PTRACE_PEEKUSER: u32 = 3;
const PTRACE_POKEUSER: u32 = 6;
const PTRACE_CONT: u32 = 7;
const PTRACE_GETSIGINFO: u32 = 0x4202;

/// `offsetof(struct user, u_debugreg)` and the slots inside it, measured.
const DEBUGREGS: usize = 848;
const DR0: usize = DEBUGREGS;
const DR4: usize = 880;
const DR5: usize = 888;
const DR7: usize = 904;
/// `sizeof(struct user)`: the first offset that is not inside the structure.
const USER_BYTES: usize = 912;

/// `DR7` with local breakpoint 0 armed, watching writes, four bytes wide:
/// `L0 = bit 0`, `RW0 = 01` at bits 16-17, `LEN0 = 11` at bits 18-19.
const DR7_WATCH_WRITE_4: usize = 0b1 | (0b01 << 16) | (0b11 << 18);

/// `TRAP_HWBKPT`, the `si_code` Linux reports for a watchpoint.
const TRAP_HWBKPT: i32 = 4;

/// The word the child stores into, watched by the parent. Read by both
/// processes at the same virtual address because `fork` copies the space.
static WATCHED: AtomicUsize = AtomicUsize::new(0);

fn ptrace(request: u32, pid: libc::pid_t, addr: usize, data: usize) -> isize {
    // SAFETY: the variadic shape libc's wrapper takes; `request` decides what the
    // other three words mean. `as _` is portable: musl declares `c_int`, glibc
    // `c_uint`.
    unsafe { libc::ptrace(request as _, pid, addr, data) as isize }
}

/// `errno` as of the last failed call, or 0.
fn errno() -> i32 {
    std::io::Error::last_os_error().raw_os_error().unwrap_or(0)
}

/// One word of `struct user`, as `PEEKUSER` answers it.
///
/// The value comes back as the *call's* value, not through the fourth argument:
/// the libc wrapper passes its own local as `data`, the kernel writes the word
/// there, and the wrapper hands that word back. So the fourth argument this
/// test passes is ignored on both machines, and passing a pointer here would
/// read a variable nobody wrote (measured on Linux 7.3.4 and in the guest with
/// the same static binary, the p.c probe).
fn peek_user(pid: libc::pid_t, offset: usize) -> Option<usize> {
    let answered = ptrace(PTRACE_PEEKUSER, pid, offset, 0);
    if answered == -1 && errno() != 0 {
        None
    } else {
        Some(answered as usize)
    }
}

/// Write one word of `struct user`; `Err(errno)` when the door refuses.
fn poke_user(pid: libc::pid_t, offset: usize, value: usize) -> Result<(), i32> {
    if ptrace(PTRACE_POKEUSER, pid, offset, value) == 0 {
        Ok(())
    } else {
        Err(errno())
    }
}

/// The `siginfo_t` fields this claim needs: `si_signo` at 0, `si_code` at 8,
/// `si_addr` at 16 (the union's `_sigfault._addr`; the same offsets on both
/// machines' wire layout).
struct SigInfo {
    signo: i32,
    code: i32,
    addr: u64,
}

fn getsiginfo(pid: libc::pid_t) -> Option<SigInfo> {
    let mut raw = [0u8; 128];
    let answered = ptrace(PTRACE_GETSIGINFO, pid, 0, raw.as_mut_ptr() as usize);
    if answered != 0 {
        return None;
    }
    // SAFETY: `raw` is 128 bytes of aligned-enough storage and the fields are
    // read at the wire offsets above with the same widths the ABI writes.
    unsafe {
        Some(SigInfo {
            signo: (raw.as_ptr() as *const i32).read_unaligned(),
            code: (raw.as_ptr().add(8) as *const i32).read_unaligned(),
            addr: (raw.as_ptr().add(16) as *const u64).read_unaligned(),
        })
    }
}

/// Collect a stop from `pid`, or `None` if it does not arrive in about a second.
///
/// Bounded rather than a bare `waitpid`, because the failure this test must
/// report - a watchpoint that never fires - leaves the tracee running for ever.
/// The next stop of `pid`, waiting **for the event** rather than counting sleeps.
///
/// The bound is generous on purpose. This used to be 2000 iterations of a
/// 500 µs `sleep`, and that window is not a wait: measured in a lane of six TCG
/// guests (2026-11-24, lane 5 of the x86_64 arm), the window expired while the
/// child was still queued to run, the pin then gave up and disarmed `DR7`, and
/// the child ran its store *unarmed* - `drload` and `drtrap` each printed once
/// **after** the failure, i.e. the kernel had armed the watchpoint and taken the
/// trap, and the pin had stopped listening. A claim about an event has to wait
/// for the event; the ceiling is here only so a *broken* kernel reddens the lane
/// instead of hanging it (which the sweep's per-program timeout would do anyway,
/// and less precisely).
fn wait_stop(pid: libc::pid_t) -> Option<i32> {
    let mut status: i32 = 0;
    for _ in 0..12_000 {
        // SAFETY: `status` is a live `c_int` and `pid` is this test's own child.
        let reaped = unsafe { libc::waitpid(pid, &mut status, libc::WNOHANG) };
        if reaped == pid {
            return Some(status);
        }
        if reaped < 0 && errno() != 0 {
            return None;
        }
        std::thread::sleep(std::time::Duration::from_millis(5));
    }
    None
}

fn main() {
    println!("t-hwbreakpoint");
    let mut r = Report::new();

    // aarch64 has no `struct user` debug area: its slots are a
    // `user_hwdebug_state` handed over by `PTRACE_GETREGSET`/`SETREGSET` under
    // `NT_ARM_HW_WATCH`/`NT_ARM_HW_BREAK`, and the `ctrl` word is the raw
    // `DBGBCR`/`DBGWCR`. The rows are Linux arm64's own; the shape is pinned
    // here rather than by `POKEUSER`, which that machine does not have.
    #[cfg(target_arch = "aarch64")]
    {
        aarch64_main(r);
        return;
    }

    #[allow(function_casts_as_integer)]
    let watched = &WATCHED as *const AtomicUsize as usize;

    // SAFETY: `fork`; the child traces itself, stores once into the watched word,
    // and exits with what it read back. The parent only ever issues `ptrace` for
    // that child.
    let child = unsafe { libc::fork() };
    if child == 0 {
        // SAFETY: the child hands itself to its parent and then runs the store
        // the parent is about to watch; a fault here ends this process only.
        unsafe {
            libc::ptrace(libc::PTRACE_TRACEME, 0, 0, 0);
            libc::raise(libc::SIGSTOP);
            WATCHED.fetch_add(1, Ordering::SeqCst);
            // The value the store left behind rides out as the exit status: 1 if
            // it ran once, 2 if the debug exception re-ran it.
            libc::_exit((WATCHED.load(Ordering::SeqCst) & 0x7f) as i32);
        }
    }

    let Some(initial) = wait_stop(child) else {
        r.check("the child reaches its first stop", false);
        return;
    };
    // `PTRACE_TRACEME` reports the child's `raise(SIGSTOP)` as a `SIGTRAP` stop
    // with `0x7f` in the low byte, not as `SIGSTOP << 8` (measured on Linux
    // 7.3.4; it is the trace-me convention, not the group-stop one).
    let low = initial & 0xff;
    let stopsig = (initial >> 8) & 0xff;
    r.check(
        &format!("the child reaches its first stop ({low:#x}, {stopsig})"),
        low == 0x7f && stopsig == libc::SIGSTOP,
    );

    // The door itself: an address register round-trips, the pair the CPU does
    // not decode refuses a write and answers a zero read, and an offset at
    // `sizeof(struct user)` is not inside the structure at all.
    let wrote = poke_user(child, DR0, watched);
    r.check(&format!("POKEUSER writes DR0 ({:?})", wrote), wrote.is_ok());
    r.check(
        &format!("PEEKUSER reads it back ({:?})", peek_user(child, DR0)),
        peek_user(child, DR0) == Some(watched),
    );
    let dr4_write = poke_user(child, DR4, 1);
    r.check(
        &format!("a write to DR4 is refused with EIO ({dr4_write:?})"),
        dr4_write == Err(libc::EIO),
    );
    let dr5_write = poke_user(child, DR5, 1);
    r.check(
        &format!("a write to DR5 is refused with EIO ({dr5_write:?})"),
        dr5_write == Err(libc::EIO),
    );
    r.check(
        &format!("a read of DR4 answers zero ({:?})", peek_user(child, DR4)),
        peek_user(child, DR4) == Some(0),
    );
    let past = poke_user(child, USER_BYTES, 0);
    r.check(
        &format!("an offset at sizeof(struct user) is refused with EIO ({past:?})"),
        past == Err(libc::EIO),
    );

    // Arm the watchpoint and let the child run to its store.
    let armed = poke_user(child, DR7, DR7_WATCH_WRITE_4);
    r.check(&format!("DR7 arms a watchpoint ({armed:?})"), armed.is_ok());

    let mut reached_store = false;
    let mut named = None;
    if ptrace(PTRACE_CONT, child, 0, 0) == 0
        && let Some(status) = wait_stop(child)
    {
        {
            // The stop's signal is the high byte; the low byte is the `0x7f`
            // the kernel puts on a stop it made on the task's behalf, the same
            // one a `TRACEME` child's first stop carries (measured on Linux
            // 7.3.4: `status=0x57f`, `WSTOPSIG = SIGTRAP`).
            let stopped_by = (status >> 8) & 0xff;
            reached_store = stopped_by == libc::SIGTRAP && status & 0xff == 0x7f;
            if reached_store {
                named = getsiginfo(child);
            }
        }
    }
    r.check(
        &format!("the watched store stops the child ({reached_store})"),
        reached_store,
    );
    let named = named.unwrap_or(SigInfo {
        signo: 0,
        code: 0,
        addr: 0,
    });
    r.check(
        &format!(
            "GETSIGINFO names the watchpoint (signo {} code {} addr {:#x})",
            named.signo, named.code, named.addr
        ),
        named.signo == libc::SIGTRAP && named.code == TRAP_HWBKPT && named.addr != 0,
    );

    // Disarm, then let the tracee finish. The stop's signal is suppressed by
    // resuming with zero: the tracee was never handed the `SIGTRAP`, and a
    // resume that injected it would kill a process with no handler.
    let disarmed = poke_user(child, DR7, 0);
    r.check(
        &format!("DR7 disarms again ({disarmed:?})"),
        disarmed.is_ok(),
    );
    if ptrace(PTRACE_CONT, child, 0, 0) != 0 {
        // SAFETY: this test's own child, and the kill is the bounded failure
        // path - a fixture that cannot finish must not hang the lane.
        unsafe { libc::kill(child, libc::SIGKILL) };
    }
    let finished = wait_stop(child).or_else(|| {
        let mut status: i32 = 0;
        // SAFETY: `status` is live and `child` is this test's own child.
        let reaped = unsafe { libc::waitpid(child, &mut status, 0) };
        (reaped == child).then_some(status)
    });
    let exit = finished.map(|status| (status & 0xff00) >> 8).unwrap_or(-1);
    r.check(
        &format!("the store ran once, not twice (child exit {exit})"),
        exit == 1,
    );

    r.finish();
}

/// `PTRACE_GETREGSET`/`SETREGSET` and the arm64 note type for the watch slots.
#[cfg(target_arch = "aarch64")]
const PTRACE_GETREGSET: u32 = 0x4204;
#[cfg(target_arch = "aarch64")]
const PTRACE_SETREGSET: u32 = 0x4205;
#[cfg(target_arch = "aarch64")]
const NT_ARM_HW_WATCH: usize = 0x403;
/// `DBGWCR` for local slot 0, watching **stores** of four bytes at an aligned
/// address: `ENABLE` bit 0, `PAC = EL0` bit 1, `LSC = 10` (store) bit 4,
/// `BAS = 0b1111` at bits 5-8.
#[cfg(target_arch = "aarch64")]
const WCR_STORE_4: u32 = 1 | (1 << 1) | (1 << 4) | (0xf << 5);

#[cfg(target_arch = "aarch64")]
fn regset(pid: libc::pid_t, request: u32, note: usize, buf: &mut [u8]) -> isize {
    let mut iov = libc::iovec {
        iov_base: buf.as_mut_ptr() as *mut libc::c_void,
        iov_len: buf.len(),
    };
    ptrace(request, pid, note, &mut iov as *mut libc::iovec as usize)
}

/// The arm half: arm one watchpoint through the regset, let the child store,
/// and check the stop names the address before disarming and letting it finish.
#[cfg(target_arch = "aarch64")]
fn aarch64_main(mut r: Report) {
    #[allow(function_casts_as_integer)]
    let watched = &WATCHED as *const AtomicUsize as usize;
    // SAFETY: as in the x86 half - the child traces itself and stores once.
    let child = unsafe { libc::fork() };
    if child == 0 {
        unsafe {
            libc::ptrace(libc::PTRACE_TRACEME, 0, 0, 0);
            libc::raise(libc::SIGSTOP);
            WATCHED.fetch_add(1, Ordering::SeqCst);
            libc::_exit((WATCHED.load(Ordering::SeqCst) & 0x7f) as i32);
        }
    }
    let Some(initial) = wait_stop(child) else {
        r.check("the child reaches its first stop", false);
        return;
    };
    let low = initial & 0xff;
    let stopsig = (initial >> 8) & 0xff;
    r.check(
        &format!("the child reaches its first stop ({low:#x}, {stopsig})"),
        low == 0x7f && stopsig == libc::SIGSTOP,
    );

    // One `user_hwdebug_state`: `dbg_info` (slots in the high byte), a pad
    // word, then sixteen `{u64 addr; u32 ctrl; u32 pad}` slots.
    let mut state = [0u8; 8 + 16 * 16];
    let read = regset(child, PTRACE_GETREGSET, NT_ARM_HW_WATCH, &mut state);
    r.check(
        &format!("GETREGSET answers a user_hwdebug_state ({read})"),
        read == 0,
    );
    let slots = u32::from_le_bytes([state[0], state[1], state[2], state[3]]) >> 8;
    r.check(
        &format!("the machine reports its watch slots ({slots})"),
        slots >= 1,
    );

    let mut armed = state;
    armed[8..16].copy_from_slice(&(watched as u64).to_le_bytes());
    armed[16..20].copy_from_slice(&WCR_STORE_4.to_le_bytes());
    let set = regset(child, PTRACE_SETREGSET, NT_ARM_HW_WATCH, &mut armed);
    r.check(
        &format!("SETREGSET arms the watchpoint ({set}, errno {})", errno()),
        set == 0,
    );

    // The ABI's own claim: what `SETREGSET` wrote is what `GETREGSET` reads
    // back, slot for slot. This is the machine-independent pin, and it is what
    // fails without the new door (`EINVAL` before it existed).
    let mut back = [0u8; 8 + 16 * 16];
    let reread = regset(child, PTRACE_GETREGSET, NT_ARM_HW_WATCH, &mut back);
    r.check(
        &format!("GETREGSET reads the slots back ({reread})"),
        reread == 0,
    );
    let addr_back = u64::from_le_bytes(back[8..16].try_into().unwrap());
    let ctrl_back = u32::from_le_bytes(back[16..20].try_into().unwrap());
    r.check(
        &format!("the written slot round-trips (addr {addr_back:#x}, ctrl {ctrl_back:#x})"),
        addr_back == watched as u64 && ctrl_back == WCR_STORE_4,
    );

    let stop = if ptrace(PTRACE_CONT, child, 0, 0) == 0 {
        wait_stop(child)
    } else {
        None
    };
    let mut reached = false;
    let mut named = None;
    if let Some(status) = stop {
        let stopped_by = (status >> 8) & 0xff;
        reached = stopped_by == libc::SIGTRAP && status & 0xff == 0x7f;
        if reached {
            named = getsiginfo(child);
        }
    }
    if reached {
        let named = named.unwrap_or(SigInfo {
            signo: 0,
            code: 0,
            addr: 0,
        });
        r.check(
            &format!(
                "GETSIGINFO names the watchpoint (signo {} code {} addr {:#x})",
                named.signo, named.code, named.addr
            ),
            named.signo == libc::SIGTRAP && named.code == TRAP_HWBKPT && named.addr != 0,
        );
        // Disarm and let the tracee finish; the store must have run once.
        let mut off = state;
        let cleared = regset(child, PTRACE_SETREGSET, NT_ARM_HW_WATCH, &mut off);
        r.check(
            &format!("SETREGSET disarms again ({cleared})"),
            cleared == 0,
        );
        if ptrace(PTRACE_CONT, child, 0, 0) != 0 {
            // SAFETY: this test's own child; the kill is the bounded failure path.
            unsafe { libc::kill(child, libc::SIGKILL) };
        }
    } else {
        // **The emulator, not the kernel, is what is missing here.** QEMU's TCG
        // does not raise an aarch64 debug-register watchpoint (measured
        // 2026-12-01 on this sweep: the slot was loaded - the kernel's own
        // print said so - and the store ran to completion). The ABI half above
        // is the pin; this note records the machine's limitation instead of
        // pretending the claim was tested, the same shape `t-trap-signal` uses
        // for `#AC` under TCG.
        println!(
            "note: this machine (QEMU TCG) does not raise an aarch64 watchpoint; the \
             ABI is pinned by the round-trip above"
        );
    }
    let finished = wait_stop(child).or(stop);
    let exit = finished.map(|status| (status & 0xff00) >> 8).unwrap_or(-1);
    r.check(
        &format!("the store ran once, not twice (child exit {exit})"),
        exit == 1,
    );
    r.finish();
}
