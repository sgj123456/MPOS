//! The POSIX completion set's process half: identity, capabilities,
//! scheduling, memory advice, and the machine-level calls a libc reaches
//! for on its way through anything.
//!
//! Every handler here answers the man page's contract with the argument
//! shaping this kernel can keep: identity is one user (root) whose
//! "become root" calls are already true and whose privilege changes are
//! refused the way Linux refuses a non-root caller's; scheduling is one
//! policy (SCHED_OTHER) with the priority range the man page's table
//! spells; memory is eagerly resident, which makes the lock family's
//! promise vacuously true and the advice calls accepted.
//!
//! This module lives beside `fs` and `proc` rather than inside `proc`,
//! because it is the surface *completed* rather than the machinery: the
//! calls are table answers and validations over the scheduler's exported
//! state, and nothing here needs to build a signal frame or switch a
//! stack. `pause` and `rt_sigsuspend` are the exception that proves the
//! rule - they are a wait, and they spell it through
//! `block_until_nanos`, the same three-way wait every other blocking
//! call uses.

use alloc::vec;
use alloc::vec::Vec;

use crate::sched::WaitEnd;
use crate::syscall::{ARG_COUNT, buffer_ok, err};

/// The x86_64 page size, as the memory calls here round with it.
const PAGE_SIZE: usize = 4096;

/// Resolve the `sched_*` family's `pid` word to the task it names, or the
/// errno that refuses the word. `0` is the caller.
///
/// The word is a 64-bit register but Linux reads it as a signed 32-bit
/// `pid_t`: [`super::abi::sched_pid_verdict`] does that truncation and refuses
/// a negative result with `EINVAL` before this function ever looks at the
/// task table. A positive number is then resolved in the **caller's** pid
/// namespace, like every other pid this kernel is handed — `snapshot` takes a
/// slot, and in the init namespace the two are the same number, which is why
/// the namespace half read as correct for so long (`docs/notes/` §6.91,
/// `t-nsnumbers`). A number naming no task is `ESRCH`; those are two
/// different refusals and a caller branches on which one it got.
///
/// Seven doors share this reading — `sched_setparam`, `sched_getparam`,
/// `sched_setscheduler`, `sched_getscheduler`, `sched_rr_get_interval`,
/// `sched_setattr` and `sched_getattr`. Before the verdict lived here, a
/// userspace `-1` arrived as `0xffff_ffff` or `0xffff_ffff_ffff_ffff` and the
/// `pid < 0` check in the old `live_thread` was dead code, so every negative
/// pid fell through to `ESRCH`. Linux answers `EINVAL` for all seven
/// (the neg.c probe, `shapes.c`, `schedattr/p.c` on 7.2.14).
/// Resolve a pid that one of the `*_pid_verdict` functions has already
/// vetted: `0` is the caller, a positive number is looked up in the caller's
/// own pid namespace and a miss is `ESRCH`. The split exists because the two
/// `sched_*attr` doors have guards that must run *between* the verdict and
/// this lookup (§6.116); the simpler five doors call [`sched_target`] or
/// [`sched_buffered_target`] and never need the intermediate step.
fn sched_resolve(vetted: i32) -> Result<usize, isize> {
    if vetted == 0 {
        return Ok(crate::sched::current().0);
    }
    crate::sched::resolve_pid(vetted as i64)
        .map(|id| id.0)
        .ok_or(err::ESRCH)
}

fn sched_target(word: usize) -> Result<usize, isize> {
    sched_resolve(super::abi::sched_pid_verdict(word)?)
}

fn sched_buffered_target(word: usize, buffer: usize) -> Result<usize, isize> {
    sched_resolve(super::abi::sched_buffered_pid_verdict(word, buffer)?)
}

// ---------------------------------------------------------------------------
// Identity: one user, whose changes are true or refused
// ---------------------------------------------------------------------------

/// One word of a `setreuid`/`setresuid` call: `usize::MAX` is the id that
/// stays, spelled the way the C headers spell `-1`.
const NO_ID: usize = usize::MAX;

/// The id a stored one reads back as for the running task.
///
/// Every `getuid`-family answer goes through here, and so will every other
/// observation of an id. The stored ids on a task are in the **parent**
/// namespace's numbering (the kernel keeps one id and the namespace translates
/// it), so a task in the machine's namespace - the identity map - reads its ids
/// unchanged, and a task that has just `unshare(CLONE_NEWUSER)`'d into a
/// namespace with an empty table reads `65534` for everything until it writes
/// `/proc/self/uid_map` (§6.3).
fn shown_uid(stored: u32) -> u32 {
    crate::sched::current_user_ns().uid_to_inner(stored)
}

fn shown_gid(stored: u32) -> u32 {
    crate::sched::current_user_ns().gid_to_inner(stored)
}

/// `getuid()` — the real user id: who the process was started as, rather
/// than who it is acting as now, as the caller's user namespace shows it.
pub fn handle_getuid(_args: [usize; ARG_COUNT]) -> isize {
    shown_uid(crate::sched::current_identity().ruid) as isize
}

/// `geteuid()` — the effective user id: who privilege checks act as, and the
/// word every `setuid`-family permission rule branches on.
pub fn handle_geteuid(_args: [usize; ARG_COUNT]) -> isize {
    shown_uid(crate::sched::current_identity().euid) as isize
}

/// `getgid()` — the real group id.
pub fn handle_getgid(_args: [usize; ARG_COUNT]) -> isize {
    shown_gid(crate::sched::current_identity().rgid) as isize
}

/// `getegid()` — the effective group id.
pub fn handle_getegid(_args: [usize; ARG_COUNT]) -> isize {
    shown_gid(crate::sched::current_identity().egid) as isize
}

/// `setuid(uid)` — one id with two meanings, decided by the caller's
/// privilege: root sets the real, effective and saved ids all at once,
/// because for root the call is the whole identity change; anyone else may
/// only move the effective id to one they already hold somewhere - the real
/// or the saved - which is what lets a process that dropped its privileges
/// raise itself back.
pub fn handle_setuid(args: [usize; ARG_COUNT]) -> isize {
    identity_set_one(args[0], true)
}

/// Install the ids a `set*id` call produced.
///
/// Linux's `setresuid`/`setuid`/`setreuid` (and the group spellings) reset the
/// **filesystem** id to the new effective one *unconditionally* - measured on a
/// current host (the probe_fsuid.c probe, Linux 7.2.11): `setresuid(0,0,0)`
/// with an euid that never moved still carried a `65534` fsuid back to `0`.
/// `setgroups` deliberately does not come through here: it changes no id, and
/// Linux's `setgroups` leaves fsuid alone.
fn apply_ids(mut identity: crate::sched::Identity) {
    identity.fsuid = identity.euid;
    identity.fsgid = identity.egid;
    crate::sched::set_current_identity(identity);
}

/// `setgid(gid)` — [`handle_setuid`], spelled for groups.
pub fn handle_setgid(args: [usize; ARG_COUNT]) -> isize {
    identity_set_one(args[0], false)
}

/// The most supplementary groups a process may carry, the figure Linux
/// reports from `sysconf(_SC_NGROUPS_MAX)`.
const NGROUPS_MAX: usize = 65536;

/// `setgroups(n, list)` — install the supplementary groups, the set a
/// `:group` rule in `doas.conf` matches membership against. Only a
/// privileged process may name one: the login that assigns a user's groups
/// runs as root, and letting the launched program re-pick them would be a
/// way to gain groups it was not given. A count of zero - the "clear the
/// extras" call - needs no list at all.
pub fn handle_setgroups(args: [usize; ARG_COUNT], from_user: bool) -> isize {
    let (count, list) = (args[0], args[1]);
    if count > NGROUPS_MAX {
        return err::EINVAL;
    }
    if crate::sched::current_identity().euid != 0 {
        return err::EPERM;
    }
    let mut groups = Vec::new();
    if count > 0 {
        if list == 0 || !buffer_ok(list, count * 4, false, from_user) {
            return err::EFAULT;
        }
        groups = vec![0u32; count];
        unsafe {
            for (i, g) in groups.iter_mut().enumerate() {
                *g = ((list + i * 4) as *const u32).read_unaligned();
            }
        }
    }
    let mut identity = crate::sched::current_identity();
    identity.groups = groups;
    crate::sched::set_current_identity(identity);
    0
}

/// `getgroups(size, list)` — report the supplementary groups. A `size` of
/// zero asks for the count alone without touching the list, which is how a
/// libc probes for the buffer it needs; a list too small for the count is
/// the man page's EINVAL rather than a silent truncation.
pub fn handle_getgroups(args: [usize; ARG_COUNT], from_user: bool) -> isize {
    let (size, list) = (args[0] as isize, args[1]);
    if size < 0 {
        return err::EINVAL;
    }
    let identity = crate::sched::current_identity();
    let n = identity.groups.len();
    if size == 0 {
        return n as isize;
    }
    if (size as usize) < n {
        return err::EINVAL;
    }
    if n > 0 {
        if list == 0 || !buffer_ok(list, n * 4, true, from_user) {
            return err::EFAULT;
        }
        unsafe {
            for (i, g) in identity.groups.iter().enumerate() {
                ((list + i * 4) as *mut u32).write_unaligned(*g);
            }
        }
    }
    n as isize
}

fn identity_set_one(word: usize, uid: bool) -> isize {
    if word == NO_ID || word > u32::MAX as usize {
        return err::EINVAL;
    }
    let word = word as u32;
    let mut identity = crate::sched::current_identity();
    // Both halves of this question are about the *effective user* id, because
    // that is what capabilities follow: a set-uid program with `euid` 0 holds
    // `CAP_SETUID` and `CAP_SETGID` alike, whatever its effective group id
    // happens to be. Reading `egid` for the group half refuses the one caller
    // that matters - the set-uid helper dropping to the ids it was installed
    // to hand over, which is exactly the shape `su` and `doas` are.
    let privileged = identity.euid == 0;
    if privileged {
        if uid {
            identity.ruid = word;
            identity.euid = word;
            identity.suid = word;
        } else {
            identity.rgid = word;
            identity.egid = word;
            identity.sgid = word;
        }
    } else {
        let (real, saved) = if uid {
            (identity.ruid, identity.suid)
        } else {
            (identity.rgid, identity.sgid)
        };
        if word != real && word != saved {
            return err::EPERM;
        }
        if uid {
            identity.euid = word;
        } else {
            identity.egid = word;
        }
    }
    apply_ids(identity);
    0
}

/// `setreuid(ruid, euid)` — the real and effective ids, each -1 to stay.
/// The man page's rules: an unprivileged caller may only move an id to one
/// of the three it already holds, and a privileged one may set both freely -
/// with the saved id following the new effective one, so a root process that
/// temporarily drops its privileges can find its way back through the saved
/// id the drop left behind.
pub fn handle_setreuid(args: [usize; ARG_COUNT]) -> isize {
    identity_set_re(args, true)
}

/// `setregid(rgid, egid)` — [`handle_setreuid`], spelled for groups.
pub fn handle_setregid(args: [usize; ARG_COUNT]) -> isize {
    identity_set_re(args, false)
}

fn identity_set_re(args: [usize; ARG_COUNT], uid: bool) -> isize {
    let identity = crate::sched::current_identity();
    // Both halves of this question are about the *effective user* id, because
    // that is what capabilities follow: a set-uid program with `euid` 0 holds
    // `CAP_SETUID` and `CAP_SETGID` alike, whatever its effective group id
    // happens to be. Reading `egid` for the group half refuses the one caller
    // that matters - the set-uid helper dropping to the ids it was installed
    // to hand over, which is exactly the shape `su` and `doas` are.
    let privileged = identity.euid == 0;
    // Privileged, the saved id follows the new effective one; an
    // unprivileged caller's saved id never moves - that is the floor the
    // raise-itself-back rule stands on.
    let saved = if privileged && args[1] != NO_ID {
        args[1]
    } else {
        NO_ID
    };
    identity_set_res([args[0], args[1], saved, 0, 0, 0], uid)
}

/// `setresuid(ruid, euid, suid)` — three ids, each -1 to stay: the real,
/// the effective and the saved, all three settable in one call. Privileged
/// callers set any of the three to anything; unprivileged ones may only
/// move one to a value already among the three.
pub fn handle_setresuid(args: [usize; ARG_COUNT]) -> isize {
    identity_set_res(args, true)
}

/// `setresgid(rgid, egid, sgid)` — [`handle_setresuid`], spelled for groups.
pub fn handle_setresgid(args: [usize; ARG_COUNT]) -> isize {
    identity_set_res(args, false)
}

fn identity_set_res(args: [usize; ARG_COUNT], uid: bool) -> isize {
    let mut identity = crate::sched::current_identity();
    let held: [u32; 3] = if uid {
        [identity.ruid, identity.euid, identity.suid]
    } else {
        [identity.rgid, identity.egid, identity.sgid]
    };
    // Both halves of this question are about the *effective user* id, because
    // that is what capabilities follow: a set-uid program with `euid` 0 holds
    // `CAP_SETUID` and `CAP_SETGID` alike, whatever its effective group id
    // happens to be. Reading `egid` for the group half refuses the one caller
    // that matters - the set-uid helper dropping to the ids it was installed
    // to hand over, which is exactly the shape `su` and `doas` are.
    let privileged = identity.euid == 0;
    let mut words = held;
    for (slot, &word) in words.iter_mut().zip(args.iter()) {
        if word == NO_ID {
            continue;
        }
        if word > u32::MAX as usize {
            return err::EINVAL;
        }
        if !privileged && !held.contains(&(word as u32)) {
            return err::EPERM;
        }
        *slot = word as u32;
    }
    if uid {
        identity.ruid = words[0];
        identity.euid = words[1];
        identity.suid = words[2];
    } else {
        identity.rgid = words[0];
        identity.egid = words[1];
        identity.sgid = words[2];
    }
    apply_ids(identity);
    0
}

/// `getresuid(ruid, euid, suid)` — the real, effective and saved ids, one
/// word each, read back in that order.
pub fn handle_getresuid(args: [usize; ARG_COUNT], from_user: bool) -> isize {
    identity_words(args, from_user, true)
}

/// `getresgid(rgid, egid, sgid)` — [`handle_getresuid`], spelled for groups.
pub fn handle_getresgid(args: [usize; ARG_COUNT], from_user: bool) -> isize {
    identity_words(args, from_user, false)
}

fn identity_words(args: [usize; ARG_COUNT], from_user: bool, uid: bool) -> isize {
    let ptrs = [args[0], args[1], args[2]];
    // One `uid_t`/`gid_t` per pointer - Linux's `put_user` of a `kuid_t` is a
    // **four-byte** store, and this kernel used to write eight. Measured on a
    // current host (the k.c probe, 7.2.14): a canary word placed
    // immediately after each `uid_t` survives the call, so the write is exactly
    // the id and nothing more. The eight-byte store was not harmless: glibc's
    // `getresuid(&r, &e, &s)` declares three four-byte locals, so each call
    // clobbered the four bytes above them - the callers' saved pointers - and
    // chromium died in a musl allocator check (`hlt`, musl's `a_crash()`) a few
    // instructions after `getresgid`.
    for &ptr in &ptrs {
        if ptr == 0 || !buffer_ok(ptr, 4, true, from_user) {
            return err::EFAULT;
        }
    }
    let identity = crate::sched::current_identity();
    let words: [u32; 3] = if uid {
        [identity.ruid, identity.euid, identity.suid]
    } else {
        [identity.rgid, identity.egid, identity.sgid]
    };
    for (&ptr, word) in ptrs.iter().zip(words) {
        unsafe { (ptr as *mut u32).write_unaligned(word) };
    }
    0
}

/// `setfsuid(fsuid)` — the filesystem id, which decides who a **file**
/// operation acts as.
///
/// The man page's own observation is that the call answers with the *previous*
/// fsuid whether or not it took, and that is the shape measured on a current
/// host (the probe_fsuid.c probe, Linux 7.2.11): an unprivileged caller's
/// `setfsuid(0)` returns its own 65534 and leaves the id at 65534 - no
/// `EPERM`. Only `CAP_SETUID` (in the initial namespace, as
/// [`crate::cred::Credentials::capable`] asks it) moves it.
///
/// This used to be a stub that answered the euid and stored nothing - a shape
/// that looked like a getter and was a no-op, made "honest" by an old note
/// saying no file operation consulted the id. That note was already false when
/// it was written: the permission checks run on [`crate::vfs::current_caller`],
/// which now reads [`crate::sched::current_fs_owner`].
pub fn handle_setfsuid(args: [usize; ARG_COUNT]) -> isize {
    let old = crate::sched::current_identity().fsuid;
    let word = args[0] as u32;
    if word != old && crate::sched::current_credentials().capable(crate::cred::CAP_SETUID) {
        let mut identity = crate::sched::current_identity();
        identity.fsuid = word;
        crate::sched::set_current_identity(identity);
    }
    old as isize
}

/// `setfsgid(fsgid)` — [`handle_setfsuid`], spelled for groups.
pub fn handle_setfsgid(args: [usize; ARG_COUNT]) -> isize {
    let old = crate::sched::current_identity().fsgid;
    let word = args[0] as u32;
    if word != old && crate::sched::current_credentials().capable(crate::cred::CAP_SETGID) {
        let mut identity = crate::sched::current_identity();
        identity.fsgid = word;
        crate::sched::set_current_identity(identity);
    }
    old as isize
}

/// `capget(header, data)` — the capability state.
///
/// The header carries the version, and the version decides the data's
/// shape: version 1 is the 32-bit one, a single 12-byte record; versions
/// 2 and 3 are the 64-bit ones, two records. Anything else is EINVAL, the
/// refusal a kernel older than the caller's headers makes. The state
/// reported is the process's own, out of `crate::cred`: a fresh process
/// holds every capability effective and permitted with nothing inheritable,
/// and a `capset`, a full uid drop or a `PR_CAPBSET_DROP` all move it.
pub fn handle_capget(args: [usize; ARG_COUNT], from_user: bool) -> isize {
    const CAP_V1: u32 = 0x1998_0330;
    const CAP_V3: u32 = 0x2008_0522;
    const CAP_V2: u32 = 0x2007_1026;
    let (header, data) = (args[0], args[1]);
    if header == 0 || !buffer_ok(header, 8, true, from_user) {
        return err::EFAULT;
    }
    let (version, pid) = unsafe {
        (
            (header as *const u32).read_unaligned(),
            ((header + 4) as *const i32).read_unaligned(),
        )
    };
    // The header's pid names whose capabilities are asked about; 0 is the
    // caller, and a name that is not a live task is ESRCH - the state of
    // nobody. The caller's own pid is accepted too, which is the shape a
    // libc's wrapper hands over.
    // The number is the caller's namespace's: the caller's own is recognized by
    // resolving it, and any other must name a live task *there* - which is what
    // replaces the old "the number is a slot" test.
    if pid != 0
        && super::proc::pid_task(pid as isize) != Some(crate::sched::current_tgid())
        && super::proc::pid_task(pid as isize).is_none()
    {
        return err::ESRCH;
    }
    let record_bytes = match version {
        CAP_V1 => 12,
        CAP_V2 | CAP_V3 => 24,
        _ => return err::EINVAL,
    };
    // The caller learns which shape the kernel filled: the header's
    // version word is rewritten with the one the answer is in.
    unsafe { (header as *mut u32).write_unaligned(version) };
    if data == 0 {
        return 0;
    }
    if !buffer_ok(data, record_bytes, true, from_user) {
        return err::EFAULT;
    }
    let creds = crate::sched::current_credentials();
    unsafe {
        let at = |offset: usize| (data + offset) as *mut u32;
        // The caller's *stored* sets, split into the 32-bit words the ABI
        // spells them in: version 1 has one word per field, the 64-bit
        // versions two. A process on this image starts holding everything, so
        // the usual answer is still all-ones - but it is now state that
        // `capset` can lower, that a full uid drop clears, and that a dropped
        // bounding capability is absent from.
        for i in 0..record_bytes / 12 {
            let shift = i * 32;
            at(i * 12).write_unaligned((creds.effective >> shift) as u32); // effective
            at(i * 12 + 4).write_unaligned((creds.permitted >> shift) as u32); // permitted
            at(i * 12 + 8).write_unaligned((creds.inheritable >> shift) as u32); // inheritable
        }
    }
    0
}

/// `capset(header, data)` — set the capability state. The header is
/// validated (a version the kernel does not know is EINVAL, a pid that is
/// not a live task EPERM), the data read, and the sets stored - which is
/// what makes `capget` a round-trip rather than a constant. A caller that
/// does not hold `CAP_SETPCAP` is held to Linux's subset rules and refused
/// `EPERM`; one that does may set anything, exactly as `cap_capset` does.
pub fn handle_capset(args: [usize; ARG_COUNT], from_user: bool) -> isize {
    const CAP_V1: u32 = 0x1998_0330;
    const CAP_V2: u32 = 0x2007_1026;
    const CAP_V3: u32 = 0x2008_0522;
    let (header, data) = (args[0], args[1]);
    if header == 0 || !buffer_ok(header, 8, false, from_user) {
        return err::EFAULT;
    }
    let (version, pid) = unsafe {
        (
            (header as *const u32).read_unaligned(),
            ((header + 4) as *const i32).read_unaligned(),
        )
    };
    if pid != 0 && super::proc::pid_task(pid as isize) != Some(crate::sched::current_tgid()) {
        return err::EPERM;
    }
    let record_bytes = match version {
        CAP_V1 => 12,
        CAP_V2 | CAP_V3 => 24,
        _ => return err::EINVAL,
    };
    if data == 0 || !buffer_ok(data, record_bytes, false, from_user) {
        return err::EFAULT;
    }
    let mut effective = 0u64;
    let mut permitted = 0u64;
    let mut inheritable = 0u64;
    unsafe {
        let at = |offset: usize| (data + offset) as *const u32;
        for i in 0..record_bytes / 12 {
            let shift = i * 32;
            effective |= (at(i * 12).read_unaligned() as u64) << shift;
            permitted |= (at(i * 12 + 4).read_unaligned() as u64) << shift;
            inheritable |= (at(i * 12 + 8).read_unaligned() as u64) << shift;
        }
    }
    // The sets are the process's real ones now, so this call is what the
    // stored state becomes - and what `capget`, an `execve` and a uid change
    // will read afterwards. `crate::cred::Credentials::capset` holds the
    // rules, including the one that matters here: Linux asks `CAP_SETPCAP`
    // first and accepts anything from a caller that holds it.
    match crate::sched::with_current_credentials(|c| c.capset(effective, permitted, inheritable)) {
        Ok(()) => 0,
        Err(()) => err::EPERM,
    }
}

// ---------------------------------------------------------------------------
// Scheduling: one policy, and the man page's priority tables
// ---------------------------------------------------------------------------

/// `sched_setparam(pid, param)` — the scheduling parameter, which for the
/// one policy this kernel implements is the zero priority it already
/// runs at. A live task is required (ESRCH for nobody), and a priority
/// other than SCHED_OTHER's zero is EINVAL - the man page's own answer
/// for a priority outside the policy's range.
pub fn handle_sched_setparam(args: [usize; ARG_COUNT], from_user: bool) -> isize {
    let (word, param) = (args[0], args[1]);
    // The NULL-buffer guard runs before the pid lookup (§6.115). A NULL
    // param is EINVAL whether or not the pid names a task.
    if let Err(e) = sched_buffered_target(word, param) {
        return e;
    }
    if !buffer_ok(param, 4, false, from_user) {
        return err::EFAULT;
    }
    let priority = unsafe { (param as *const i32).read_unaligned() };
    if priority != 0 {
        return err::EINVAL;
    }
    0
}

/// `sched_getparam(pid, param)` — the priority the task runs at, which is
/// the policy's zero.
pub fn handle_sched_getparam(args: [usize; ARG_COUNT], from_user: bool) -> isize {
    let (word, param) = (args[0], args[1]);
    // The NULL-buffer guard runs before the pid lookup (§6.115). A NULL
    // param is EINVAL whether or not the pid names a task.
    if let Err(e) = sched_buffered_target(word, param) {
        return e;
    }
    if !buffer_ok(param, 4, true, from_user) {
        return err::EFAULT;
    }
    unsafe { (param as *mut i32).write_unaligned(0) };
    0
}

/// `sched_setscheduler(pid, policy, param)` — the policy word and the
/// priority inside it, each judged before the other.
///
/// The word is a policy number *or* a policy number with
/// `SCHED_RESET_ON_FORK` in it, and Linux masks the flag off before it reads
/// which policy that is; the priority is then judged against that policy's
/// band, and only then does the question of support arise. All three steps
/// are [`abi::sched_setscheduler_verdict`]'s, whose doc carries the
/// the d.c probe measurements: this scheduler serves
/// `SCHED_OTHER` alone, so `SCHED_BATCH`, `SCHED_IDLE`, `SCHED_EXT` and every
/// `RESET|*` word answer `EOPNOTSUPP` ("present, cannot do that") rather than
/// `EINVAL` ("that is not a policy"), while a priority outside the policy's
/// band - including `SCHED_FIFO` at 0 - answers `EINVAL`, which is what
/// Linux answers before it ever asks whether the caller may.
pub fn handle_sched_setscheduler(args: [usize; ARG_COUNT], from_user: bool) -> isize {
    let (word, policy, param) = (args[0], args[1], args[2]);
    // The NULL-buffer guard runs before the pid lookup and before the policy
    // is examined (§6.115): a NULL param is EINVAL on every policy, not
    // EFAULT for SCHED_OTHER or EOPNOTSUPP for the real-time ones.
    if let Err(e) = sched_buffered_target(word, param) {
        return e;
    }
    // A readable param is judged before the policy word: Linux copies the
    // struct first, so a bad non-NULL pointer is EFAULT on every policy.
    if !buffer_ok(param, 4, false, from_user) {
        return err::EFAULT;
    }
    let priority = unsafe { (param as *const i32).read_unaligned() };
    match super::abi::sched_setscheduler_verdict(policy, priority) {
        Ok(true) => 0,
        Ok(false) => err::EOPNOTSUPP,
        Err(e) => e,
    }
}

/// `sched_getscheduler(pid)` — the policy in force, which is SCHED_OTHER:
/// the round-robin-with-bands this kernel runs is what that name means.
pub fn handle_sched_getscheduler(args: [usize; ARG_COUNT]) -> isize {
    if let Err(e) = sched_target(args[0]) {
        return e;
    }
    0
}

/// `sched_get_priority_max(policy)` / `sched_get_priority_min(policy)` —
/// the end of a policy's band, in the table Linux spells: SCHED_OTHER, its
/// batch, idle and ext relatives and SCHED_DEADLINE all answer 0, the two
/// real-time policies span 1..99. This door reads the word raw, unlike
/// `sched_setscheduler`: the f.c probe measured
/// `priority_max(RESET|SCHED_OTHER)` as `EINVAL`, so a flag that makes a
/// policy word at the other door makes a bad word here.
pub fn handle_sched_get_priority_max(args: [usize; ARG_COUNT]) -> isize {
    super::abi::priority_bound_verdict(args[0], true)
}

pub fn handle_sched_get_priority_min(args: [usize; ARG_COUNT]) -> isize {
    super::abi::priority_bound_verdict(args[0], false)
}

/// `sched_rr_get_interval(pid, tp)` — the round-robin slice, as the
/// timespec the caller filled, or **all zeros when the target cannot run**.
///
/// This door looks like a constant and is not one. the  probe
/// measured the shapes on 7.2.14 before this kernel was touched: a child
/// blocked in `read()` (`d.c`), a child held at a `SIGSTOP` (`e.c`) and a
/// zombie not yet reaped (`d.c`) all answer `tv_nsec = 0`, while the caller
/// itself and a spinning child answer the machine's slice (2 ms there).
/// `f.c` (nice 0/19/-20), `c.c` (SCHED_BATCH/SCHED_IDLE) and `g.c` (1..9
/// runnable tasks on a pinned cpu) all leave the slice unchanged, so this is
/// a **runqueue** question and not a class, priority or load one. Upon a
/// reaped number the answer is `ESRCH`, which the pid lookup gives first.
///
/// The runnability half is the same question `/proc/<pid>/stat`'s state
/// field answers, so both read [`crate::sched::task_state`] and cannot drift
/// (§6.127). This handler answered the constant 4 ms for every target until
/// then — and the notes called the difference "this machine's timeslice tuned
/// differently from the host's", which those readings refute: zero is not a
/// small slice, it is Linux saying "not on the runqueue".
///
/// The slice value itself stays this kernel's own: one tick, `1e9 / TICK_HZ`.
pub fn handle_sched_rr_get_interval(args: [usize; ARG_COUNT], from_user: bool) -> isize {
    let (word, tp) = (args[0], args[1]);
    let target = match sched_target(word) {
        Ok(id) => id,
        Err(e) => return e,
    };
    if tp == 0 || !buffer_ok(tp, 16, true, from_user) {
        return err::EFAULT;
    }
    // `'R'` is the only letter that means "on the runqueue"; `S`, `T` and `Z`
    // are all off it. A number that no longer names a live task is `ESRCH` -
    // the same answer a reaped pid gets, and the one Linux gave in `d.c`.
    let runnable = match crate::sched::task_state(crate::sched::TaskId(target)) {
        Some(letter) => letter == 'R',
        None => return err::ESRCH,
    };
    let hz = crate::hal::TICK_HZ as u64;
    let nanos = super::abi::rr_interval_nanos(runnable, hz);
    unsafe {
        (tp as *mut i64).write_unaligned(0);
        ((tp + 8) as *mut i64).write_unaligned(nanos as i64);
    }
    0
}

/// `sched_setattr(pid, attr, flags)` — the extensible scheduling
/// attributes. The struct is negotiated by its own `size` field the way
/// `openat2`'s is, but the guards are Linux's and their *order* is part of
/// the answer (the q.c/r.c/s.c probes, 7.2.14, §6.116):
///
/// 1. the shared NULL-buffer/pid guard, before any lookup (§6.115);
/// 2. `flags` as a 32-bit word — non-zero is `EINVAL`, and this guard wins
///    over `ESRCH` (`flags = 1` on pid 999999 answers `EINVAL`, not `ESRCH`);
/// 3. a readable 48-byte struct, then its in-struct `size`: `0` means "use
///    the kernel's version", `0 < size < 48` and `size > PAGE_SIZE` are
///    `E2BIG`. This guard also beats the lookup (`size = 4` on pid 999999
///    answers `E2BIG`, not `ESRCH`), so it runs before step 4. The old
///    handler answered `EINVAL` for every short size and accepted sizes
///    above a page;
/// 4. the pid lookup (`ESRCH` when it names nobody);
/// 5. the in-struct policy word and priority, judged by
///    [`super::abi::sched_setattr_policy_verdict`]: `SCHED_OTHER` with the
///    zero priority and an in-range nice is the accepted shape, the other
///    policies this scheduler does not run (`1`, `2`, `3`, `5`, `7`) answer
///    `EOPNOTSUPP`, and `SCHED_DEADLINE` (6) or a word above 7 is `EINVAL`.
pub fn handle_sched_setattr(args: [usize; ARG_COUNT], from_user: bool) -> isize {
    let (word, attr, flags) = (args[0], args[1], args[2]);
    // The NULL-buffer guard runs before the pid lookup (§6.115): a NULL attr
    // is EINVAL whether or not the pid names a task.
    let pid = match super::abi::sched_buffered_pid_verdict(word, attr) {
        Ok(pid) => pid,
        Err(e) => return e,
    };
    // Then flags — Linux reads the word as a 32-bit unsigned int and refuses
    // it *before* looking the pid up, so it wins over ESRCH for pid 999999.
    if let Err(e) = super::abi::sched_attr_flags_verdict(flags) {
        return e;
    }
    if !buffer_ok(attr, super::abi::SCHED_ATTR_SIZE_V1, false, from_user) {
        return err::EFAULT;
    }
    let (size, policy, nice, priority) = unsafe {
        (
            (attr as *const u32).read_unaligned(),
            ((attr + 4) as *const u32).read_unaligned(),
            ((attr + 16) as *const i32).read_unaligned(),
            ((attr + 20) as *const u32).read_unaligned() as i32,
        )
    };
    // The in-struct size guard also beats the lookup: `q.c` measured E2BIG
    // for size 4/47/4097 on pid 999999, where an ESRCH-first handler would
    // answer ESRCH. Only after it passes do we ask who the pid names.
    if let Err(e) = super::abi::sched_setattr_size_verdict(size) {
        return e;
    }
    let target = match sched_resolve(pid) {
        Ok(target) => target,
        Err(e) => return e,
    };
    // The in-struct policy field and priority are judged as Linux judges them
    // - raw policy number, band before support (the g.c probe
    // measured `OTHER`/`BATCH`/`IDLE`/`EXT` at priority 1, `RR` at 0 and
    // `FIFO` at 100 as `EINVAL`, and `f.c` measured that this door does not
    // mask `SCHED_RESET_ON_FORK` out of the field). SCHED_OTHER then applies
    // the nice to the same per-task slot `setpriority` writes and
    // `sched_getattr` reads, so the value is real and round-trips - B5's fix
    // for `getpriority` applied to this modern door. Returning `0` while
    // dropping the nice (as this arm once did) was the §4.2
    // success-for-a-thing-not-done.
    match super::abi::sched_setattr_policy_verdict(policy as usize, priority, nice) {
        Ok(true) => {
            if crate::sched::set_nice(target, nice) {
                0
            } else {
                err::ESRCH
            }
        }
        Ok(false) => err::EOPNOTSUPP,
        Err(e) => e,
    }
}

/// `sched_getattr(pid, attr, size, flags)` — the attributes in force,
/// written into the caller's struct up to the smaller of the two sizes.
/// The answer is the 48-byte first version: SCHED_OTHER, the task's real
/// nice, priority zero, no flags.
///
/// The guards are Linux's and their order is part of the answer
/// (the q.c/r.c/s.c/order.c probes, 7.2.14, §6.116):
///
/// 1. the shared NULL-buffer/pid guard, before any lookup (§6.115);
/// 2. `size` as a 32-bit word — below 48 bytes or above `PAGE_SIZE` is
///    `EINVAL`, and this guard wins over `ESRCH` (pid 999999 with `size = 0`
///    answers `EINVAL`, `r.c`). The size comes from the *argument*, not the
///    struct: `order.c` measured a struct whose `size = 4` still served when
///    the argument was 48;
/// 3. the pid lookup (`ESRCH` when it names nobody) — it beats the `flags`
///    guard (`r.c`: pid 999999 with `flags = 1` answers `ESRCH`), the
///    opposite of `sched_setattr`'s order;
/// 4. `flags` as a 32-bit word — non-zero is `EINVAL`, but it beats the
///    `EFAULT` a bad pointer would give (`order.c`: `flags = 1`, pointer `0x1`
///    answers `EINVAL`);
/// 5. a writable 48-byte struct (`EFAULT`), then the write.
///
/// Before this the handler resolved the pid first, compared the full 64-bit
/// `size` with `< 48`, and checked `flags` before the lookup too — three
/// shapes the measurements above contradict.
pub fn handle_sched_getattr(args: [usize; ARG_COUNT], from_user: bool) -> isize {
    let (word, attr, usize_word, flags) = (args[0], args[1], args[2], args[3]);
    // The NULL-buffer guard runs before the pid lookup (§6.115): a NULL attr
    // is EINVAL whether or not the pid names a task.
    let pid = match super::abi::sched_buffered_pid_verdict(word, attr) {
        Ok(pid) => pid,
        Err(e) => return e,
    };
    // The 32-bit size guard beats the lookup, so it is asked before it.
    if let Err(e) = super::abi::sched_getattr_usize_verdict(usize_word) {
        return e;
    }
    let target = match sched_resolve(pid) {
        Ok(target) => target,
        Err(e) => return e,
    };
    // flags is after the lookup but before the copy: a nonexistent pid wins
    // ESRCH, while a bad pointer with a nonzero flags word still wins EINVAL.
    if let Err(e) = super::abi::sched_attr_flags_verdict(flags) {
        return e;
    }
    if !buffer_ok(attr, super::abi::SCHED_ATTR_SIZE_V1, true, from_user) {
        return err::EFAULT;
    }
    // Read the task's real nice from the same per-task slot `setpriority` and
    // `sched_setattr` write - not a hardcoded 0 - so a caller sees the value the
    // kernel is actually running the task at. A hardcoded 0 was the same
    // wrong-as-a-lie `getpriority` had before B5: it reported a number no matter
    // what had been set.
    let nice = crate::sched::nice_of(target).unwrap_or(0);
    unsafe {
        core::ptr::write_bytes(attr as *mut u8, 0, super::abi::SCHED_ATTR_SIZE_V1);
        (attr as *mut u32).write_unaligned(super::abi::SCHED_ATTR_SIZE_V1 as u32);
        ((attr + 4) as *mut u32).write_unaligned(0); // policy: SCHED_OTHER
        ((attr + 16) as *mut i32).write_unaligned(nice);
    }
    0
}

/// `getpriority(which, who)` — the nice value, by process, group or user.
///
/// The raw system call answers in the kernel's own 40..1 encoding - the
/// man page's C-library/kernel differences note is explicit that the
/// `20-nice` translation is the wrapper's - so a task at nice 0 answers 20.
/// Over a set (a process group, a user's processes) Linux reports the *highest
/// priority*, i.e. the lowest nice, in the set, and `ESRCH` when the set is
/// empty. Each nice is now a real per-task value that `setpriority` records, so
/// a set-then-get round-trips instead of always reading 20.
pub fn handle_getpriority(args: [usize; ARG_COUNT]) -> isize {
    const PRIO_PROCESS: usize = 0;
    const PRIO_PGRP: usize = 1;
    const PRIO_USER: usize = 2;
    let (which, who) = (args[0], args[1]);
    // Resolve the set to its live nice values; `None`/empty means no target.
    let nices: Option<alloc::vec::Vec<i32>> = match which {
        PRIO_PROCESS => {
            let pid = if who == 0 {
                crate::sched::current().0
            } else {
                match super::proc::pid_task(who as isize) {
                    Some(id) => id.0,
                    None => return err::ESRCH,
                }
            };
            crate::sched::nice_of(pid).map(|n| alloc::vec![n])
        }
        PRIO_PGRP => {
            let pgid = if who == 0 {
                crate::sched::pgid_of(crate::sched::current())
            } else {
                // A group number is the number of the task that leads it, read
                // in the caller's namespace.
                super::proc::pid_task(who as isize).and_then(crate::sched::pgid_of)
            };
            if who != 0 && pgid.is_none() {
                return err::ESRCH;
            }
            pgid.map(|g| {
                crate::sched::group_members(g)
                    .into_iter()
                    .filter_map(|id| crate::sched::nice_of(id.0))
                    .collect::<alloc::vec::Vec<i32>>()
            })
        }
        PRIO_USER => {
            let ruid = if who == 0 {
                crate::sched::current_identity().ruid
            } else {
                who as u32
            };
            let ns: alloc::vec::Vec<i32> = crate::sched::uid_members(ruid)
                .into_iter()
                .filter_map(|id| crate::sched::nice_of(id.0))
                .collect();
            if ns.is_empty() { None } else { Some(ns) }
        }
        _ => return err::EINVAL,
    };
    match nices {
        // Highest priority in the set = lowest nice; Linux's raw encoding is
        // `20 - nice`, so the lowest nice gives the largest answer.
        Some(ns) if !ns.is_empty() => 20 - *ns.iter().min().unwrap_or(&0) as isize,
        _ => err::ESRCH,
    }
}

/// May the running task give `target` a **new** nice value at all — the
/// ownership half of `setpriority`'s authority?
///
/// Linux asks this per task, from `set_one_prio` (`kernel/sys.c`):
/// `if (!uid_eq(current_euid(), task_uid(p)) && !in_egroup_p(...) &&
/// !ns_capable(CAP_SYS_NICE)) return -EPERM`. It is the same four-value
/// question `crate::cred::kill_ok` answers for signals and
/// `affinity_may_retarget` (`src/syscall/linux/abi.rs`) answers for affinity
/// masks, and it is **not** blood relation: measured on this host as uid 1000
/// with an empty `CapEff`, `setpriority(PRIO_PROCESS, <another uid-1000
/// process's pid>, 19)` answered `0` for a stranger and for this program's own
/// parent, while the same call on pid 1 answered `EPERM` — and a scan of every
/// same-uid process it could reach answered `0` for 484 of them and refused
/// only the ones holding `CAP_WAKE_ALARM`, which is the capability branch and
/// not the user one.
///
/// A task that has already exited answers `true` here rather than `EPERM`:
/// `set_nice` then refuses with `ESRCH`, which is the answer Linux gives and the
/// one the caller can act on.
fn nice_may_retarget(target: crate::sched::TaskId) -> bool {
    #[cfg(target_os = "none")]
    {
        if target == crate::sched::current_tgid() {
            return true;
        }
        let Some(them) = crate::sched::identity_of(target) else {
            return true;
        };
        let caller = crate::sched::current_identity();
        crate::cred::kill_ok(caller.ruid, caller.euid, them.ruid, them.suid)
            || crate::sched::current_credentials().capable(crate::cred::CAP_SYS_NICE)
    }
    #[cfg(not(target_os = "none"))]
    {
        let _ = target;
        true
    }
}

/// May the running task move `target` to `prio` — the *direction* half of
/// `setpriority`'s authority, and a different errno from the ownership one.
///
/// Measured, and the reason this is a second question: the two refusals are
/// **`EPERM` and `EACCES`**, not one code. A target the caller does not own is
/// `EPERM` whatever the value (`setpriority(PRIO_PROCESS, 1, 19)` = `EPERM`);
/// a target the caller *does* own but may not promote is `EACCES`, and Linux
/// reaches it through `capable(CAP_SYS_NICE)` or the target's `RLIMIT_NICE`
/// ceiling (`can_nice`). The pure rule is `crate::abi::nice_raise_allowed`:
/// lowering a task's priority (a larger or equal nice) needs nothing, while a
/// raise (a smaller nice) is admitted by the capability or when the requested
/// nice's rlimit-style value `20 - nice` is at or below `RLIMIT_NICE`'s soft
/// limit. The startup default `0/0` admits no raise for an unprivileged caller
/// (`setpriority(PRIO_PROCESS, 0, 0)` after a lowering to nice 19 answers
/// `EACCES`), and root - which alone can lift the hard row - holds the
/// capability anyway, so the ceiling only moves for a raised limit an
/// unprivileged child inherits.
///
/// That is why the test is `prio < current` rather than `prio != current`: an
/// equal value is not a raise, and Linux answers `0` for it on a task the
/// caller owns.
fn nice_may_raise(target: crate::sched::TaskId, prio: i32) -> bool {
    #[cfg(target_os = "none")]
    {
        let has_cap = crate::sched::current_credentials().capable(crate::cred::CAP_SYS_NICE);
        // A gone task is left to `set_nice`, which answers `ESRCH`; authority
        // is not what refuses it.
        let Some(current_nice) = crate::sched::nice_of(target.0) else {
            return true;
        };
        let Some(rlimit_nice) = crate::sched::nice_ceiling_of(target) else {
            return true;
        };
        crate::abi::nice_raise_allowed(has_cap, current_nice, prio, rlimit_nice)
    }
    #[cfg(not(target_os = "none"))]
    {
        let _ = (target, prio);
        true
    }
}

/// `setpriority(which, who, prio)` — set the nice value.
///
/// The nice is stored on the task (the scheduler's priority *bands* remain its
/// policy and a caller cannot move a task between them, so the value has no
/// weight effect here - a named sub-gap), over `PRIO_PROCESS` it targets the
/// caller (or the named process, `ESRCH` if it is gone), and over
/// `PRIO_PGRP`/`PRIO_USER` it applies to every member, `ESRCH` when the set is
/// empty.
///
/// **Authority is two separate questions with two separate errnos**, and this
/// handler used to ask neither — it answered `0` while writing a stranger's nice
/// (`docs/notes/` §6.93). [`nice_may_retarget`] is ownership and refuses
/// `EPERM`; [`nice_may_raise`] is direction and refuses `EACCES`. They are
/// ordered the way Linux orders them: an empty set is `ESRCH` before anything,
/// ownership is judged before the value, and a set is refused **whole** - one
/// member the caller may not touch makes `PRIO_PGRP`/`PRIO_USER` answer
/// `EPERM` for every member, and nothing is written. That last part is what
/// makes the check useless if it is done per member while writing: a partial
/// application is a failure shape Linux never produces.
///
/// The nice is **clamped** to `-20..=19`, not refused: Linux's `setpriority`
/// clamps (`if (niceval < MIN_NICE) niceval = MIN_NICE;`, `kernel/sys.c`), and
/// its man page lists `EINVAL` only for a `which` that is none of the three.
/// Measured on a current host, where `setpriority(PRIO_PROCESS, 0, 20)` answers
/// `0` and leaves the task at `19`, and `-21` answers `EPERM` - a *privilege*
/// refusal for the raise the clamp turns it into, which a range check running
/// first would have answered `EINVAL`. This returned `EINVAL` for both, which is
/// a refusal Linux does not make, and the one program that pinned it had written
/// `EINVAL` down too (`t-priority`, migration batch 10).
/// `ioprio_get(which, who)` — the block-I/O priority class and data.
///
/// The word is `(class << 13) | data`: three bits of class, thirteen of
/// per-class data. Measured on Linux 7.3.4
/// (the iop.c/iop2.c/iop3.c/iop5.c probes):
///
/// * `which` is one of three values — `0` is `IOPRIO_WHO_PROCESS`, `1`
///   `IOPRIO_WHO_PGRP`, `2` `IOPRIO_WHO_USER` — and **anything else is
///   `EINVAL`** (`0`, `3` and `-1` were all refused);
/// * a `who` that names nothing is `ESRCH` (`pid`, group and uid alike);
/// * `who == 0` means the caller for the process shape, and its group/user for
///   the other two;
/// * a **fresh process reads 0** — `IOPRIO_CLASS_NONE`, not best-effort — while
///   a group query answers the strongest word any member holds (see
///   [`crate::sched::strongest_ioprio`] for why "strongest" is a max over the
///   class and a *min* over the data).
///
/// Note the argument order differs from `getpriority`'s: `which` is first here
/// and `who` second, where `getpriority(which, who)` has the same shape but
/// `setpriority` puts the value third. Both match their own man pages.
pub fn handle_ioprio_get(args: [usize; ARG_COUNT]) -> isize {
    // The `IOPRIO_WHO_*` values are **1, 2, 3**, not 0, 1, 2 - measured on Linux
    // 7.3.4 (the iop6.c probe): `which=0` is `EINVAL`, `1` is the
    // process, `2` the group and `3` the user. A first draft wrote them
    // 0-based and would have answered `EINVAL` for every real caller.
    const WHO_PROCESS: usize = 1;
    const WHO_PGRP: usize = 2;
    const WHO_USER: usize = 3;
    let (which, who) = (args[0], args[1] as isize);
    match which {
        WHO_PROCESS => {
            let id = if who == 0 {
                crate::sched::current()
            } else {
                match super::proc::pid_task(who) {
                    Some(id) => id,
                    None => return err::ESRCH,
                }
            };
            match crate::sched::ioprio_of(id) {
                Some(word) => word as isize,
                None => err::ESRCH,
            }
        }
        WHO_PGRP => {
            let pgid = if who == 0 {
                crate::sched::pgid_of(crate::sched::current())
            } else {
                super::proc::pid_task(who).and_then(crate::sched::pgid_of)
            };
            let members = pgid.map(crate::sched::group_members).unwrap_or_default();
            match crate::sched::strongest_ioprio(&members) {
                Some(word) => word as isize,
                None => err::ESRCH,
            }
        }
        WHO_USER => {
            let ruid = if who == 0 {
                crate::sched::current_identity().ruid
            } else {
                who as u32
            };
            match crate::sched::strongest_ioprio(&crate::sched::uid_members(ruid)) {
                Some(word) => word as isize,
                None => err::ESRCH,
            }
        }
        _ => err::EINVAL,
    }
}

/// `ioprio_set(which, who, ioprio)` — record a block-I/O priority word.
///
/// Measured on Linux 7.3.4 (the iop.c/iop2.c/iop4.c probes):
///
/// * an unknown `which` is `EINVAL`, and a `who` naming nothing is `ESRCH`;
/// * the **class** must be one of `NONE`(0), `RT`(1), `BE`(2), `IDLE`(3), and
///   any other value is `EINVAL`;
/// * the **data is not validated against the class**: `BE/8` is *stored* and
///   reads back as `BE/8` even though best-effort nominally stops at 7, and
///   `IDLE/5` likewise. That is Linux's behaviour and it is why this door keeps
///   the word rather than a decoded pair;
/// * bits **above** the class word are `EINVAL` (`0x1_0000` was accepted by a
///   mask-and-store implementation and Linux refuses it, so the mask is a
///   refusal and not a truncation);
/// * `RT` needs `CAP_SYS_NICE` — measured, an unprivileged caller's
///   `IOPRIO_CLASS_RT` is `EPERM` — while `NONE`/`BE`/`IDLE` are served;
/// * retargeting **another user's** task needs `CAP_SYS_NICE` too, and a
///   same-uid child is served.
///
/// The class check comes before the capability, which is what makes
/// `set(…, class 7)` an `EINVAL` rather than an `EPERM` for a caller without the
/// capability.
pub fn handle_ioprio_set(args: [usize; ARG_COUNT]) -> isize {
    // See `handle_ioprio_get`: 1, 2, 3.
    const WHO_PROCESS: usize = 1;
    const WHO_PGRP: usize = 2;
    const WHO_USER: usize = 3;
    const CLASS_SHIFT: usize = 13;
    const CLASS_MASK: usize = 7;
    const CLASS_NONE: usize = 0;
    const CLASS_RT: usize = 1;
    const CLASS_BE: usize = 2;
    const CLASS_IDLE: usize = 3;

    let (which, who, word) = (args[0], args[1] as isize, args[2]);
    // **The word is truncated to sixteen bits, not refused above them.**
    // Measured on Linux 7.3.4 (the iop6.c probe, `iop7.c`):
    // `ioprio_set(…, 1 << 16)` through `1 << 19` are all **served**, and
    // `0x1_4000` stores as `0x4000` - the class and data of the low word, with
    // everything above dropped. (The example matters: `0x1c000` truncates to
    // `0xc000`, whose class is 6, so it is `EINVAL` for the *class* rule - the
    // first draft of the pin used that value and measured the wrong rule.) A
    // first draft *refused* the high bits here, on the reasoning that a mask is
    // a truncation and a truncation is a silent lie; Linux truncates, and a
    // caller that computes a word with extra bits has no fallback from `EINVAL`.
    let word = word as u16;
    let class = ((word as usize) >> CLASS_SHIFT) & CLASS_MASK;
    if !matches!(class, CLASS_NONE | CLASS_RT | CLASS_BE | CLASS_IDLE) {
        return err::EINVAL;
    }
    // `RT` is the one class with teeth, and it needs the capability whatever the
    // target is - Linux's `ioprio_set` asks `capable(CAP_SYS_NICE)` for it.
    if class == CLASS_RT && !crate::sched::current_credentials().capable(crate::cred::CAP_SYS_NICE)
    {
        return err::EPERM;
    }
    match which {
        WHO_PROCESS => {
            let id = if who == 0 {
                crate::sched::current()
            } else {
                match super::proc::pid_task(who) {
                    Some(id) => id,
                    None => return err::ESRCH,
                }
            };
            // Another user's task is `EPERM` without the capability - the same
            // question `setpriority`'s retarget rule asks, and asked after the
            // number resolves so an unknown pid stays `ESRCH`.
            if !ioprio_may_retarget(id) {
                return err::EPERM;
            }
            if crate::sched::set_ioprio(id, word) {
                0
            } else {
                err::ESRCH
            }
        }
        WHO_PGRP => {
            let pgid = if who == 0 {
                crate::sched::pgid_of(crate::sched::current())
            } else {
                super::proc::pid_task(who).and_then(crate::sched::pgid_of)
            };
            let members = pgid.map(crate::sched::group_members).unwrap_or_default();
            if members.is_empty() {
                return err::ESRCH;
            }
            if !members.iter().all(|id| ioprio_may_retarget(*id)) {
                return err::EPERM;
            }
            for id in members {
                crate::sched::set_ioprio(id, word);
            }
            0
        }
        WHO_USER => {
            let ruid = if who == 0 {
                crate::sched::current_identity().ruid
            } else {
                who as u32
            };
            let members = crate::sched::uid_members(ruid);
            if members.is_empty() {
                return err::ESRCH;
            }
            if !members.iter().all(|id| ioprio_may_retarget(*id)) {
                return err::EPERM;
            }
            for id in members {
                crate::sched::set_ioprio(id, word);
            }
            0
        }
        _ => err::EINVAL,
    }
}

/// Whether the caller may retarget `target`'s block-I/O priority.
///
/// The same question `setpriority` asks and by the same rule - the target is the
/// caller's own, or `kill_ok` says the caller may reach it, or the caller holds
/// `CAP_SYS_NICE` - because both calls move a task's position in a scheduler's
/// ordering. Measured on Linux 7.3.4 (the iop4.c probe): an
/// unprivileged caller retargets a **same-uid** child (served) and a task of
/// another user is `EPERM`.
fn ioprio_may_retarget(target: crate::sched::TaskId) -> bool {
    nice_may_retarget(target)
}

pub fn handle_setpriority(args: [usize; ARG_COUNT]) -> isize {
    const PRIO_PROCESS: usize = 0;
    const PRIO_PGRP: usize = 1;
    const PRIO_USER: usize = 2;
    let (which, who, prio) = (args[0], args[1], args[2] as isize);
    if !matches!(which, PRIO_PROCESS | PRIO_PGRP | PRIO_USER) {
        return err::EINVAL;
    }
    let prio = prio.clamp(-20, 19) as i32;
    match which {
        PRIO_PROCESS => {
            // The number is the caller's namespace's, resolved the same way the
            // sibling `getpriority` resolves it - so a set and a get through one
            // number are about one task. They were not: `set_nice` was handed
            // the raw number as a slot while `getpriority` went through
            // `pid_task`, so inside a namespace the setter wrote a stranger and
            // reported success (`docs/notes/` §6.91, `t-nsnumbers`).
            let pid = if who == 0 {
                crate::sched::current().0
            } else {
                match super::proc::pid_task(who as isize) {
                    Some(id) => id.0,
                    None => return err::ESRCH,
                }
            };
            // `set_nice` answers `false` when the process is gone (or was never
            // there), which is Linux's `ESRCH` for `setpriority(PRIO_PROCESS,
            // pid, ..)` on a pid that does not name a task.
            //
            // Authority is asked *after* the number resolves (an unknown number
            // is `ESRCH`, not `EPERM`) and *before* anything is written.
            let target = crate::sched::TaskId(pid);
            if !nice_may_retarget(target) {
                return err::EPERM;
            }
            if !nice_may_raise(target, prio) {
                return err::EACCES;
            }
            if crate::sched::set_nice(pid, prio) {
                0
            } else {
                err::ESRCH
            }
        }
        PRIO_PGRP => {
            let pgid = if who == 0 {
                crate::sched::pgid_of(crate::sched::current())
            } else {
                // The group's leader, named in the caller's namespace.
                super::proc::pid_task(who as isize).and_then(crate::sched::pgid_of)
            };
            if who != 0 && pgid.is_none() {
                return err::ESRCH;
            }
            let members = pgid.map(crate::sched::group_members).unwrap_or_default();
            if members.is_empty() {
                return err::ESRCH;
            }
            // A set is judged as a whole before a member is touched, and the
            // two questions keep their own errnos in the same order as the
            // single-process branch: membership first (`EPERM`), then the
            // direction (`EACCES`). Linux reaches this by walking the group and
            // stopping at the first task `set_one_prio` refuses, so it leaves
            // the earlier members already changed - a partial write whose extent
            // is the task list's iteration order, which is not a promise to a
            // caller. Refusing the whole set is the same answer with nothing
            // half-done (`docs/notes/` §6.93).
            if !members.iter().all(|id| nice_may_retarget(*id)) {
                return err::EPERM;
            }
            if !members.iter().all(|id| nice_may_raise(*id, prio)) {
                return err::EACCES;
            }
            for id in members {
                crate::sched::set_nice(id.0, prio);
            }
            0
        }
        _ => {
            // PRIO_USER.
            let ruid = if who == 0 {
                crate::sched::current_identity().ruid
            } else {
                who as u32
            };
            let members = crate::sched::uid_members(ruid);
            if members.is_empty() {
                return err::ESRCH;
            }
            // Same two questions, same order, same whole-set rule as
            // `PRIO_PGRP` above.
            if !members.iter().all(|id| nice_may_retarget(*id)) {
                return err::EPERM;
            }
            if !members.iter().all(|id| nice_may_raise(*id, prio)) {
                return err::EACCES;
            }
            for id in members {
                crate::sched::set_nice(id.0, prio);
            }
            0
        }
    }
}

// ---------------------------------------------------------------------------
// Memory: eager, resident, unpinned-unable - the advice family
// ---------------------------------------------------------------------------

/// `msync(addr, len, flags)` — a file mapping's pages back to the file
/// they came from. The mappings this kernel makes are private copies
/// filled at map time, so the sync is the range's own checks and the
/// success: nothing dirty exists to flush, and the EINVALs the man page
/// names — an unaligned range, SYNC beside ASYNC, an unknown bit — are
/// the whole of what a caller can find out.
pub fn handle_msync(args: [usize; ARG_COUNT]) -> isize {
    const MS_ASYNC: usize = 1;
    const MS_INVALIDATE: usize = 2;
    const MS_SYNC: usize = 4;
    let (addr, _len, flags) = (args[0], args[1], args[2]);
    if addr % PAGE_SIZE != 0 {
        return err::EINVAL;
    }
    if flags & !(MS_ASYNC | MS_INVALIDATE | MS_SYNC) != 0
        || flags & MS_SYNC != 0 && flags & MS_ASYNC != 0
    {
        return err::EINVAL;
    }
    0
}

/// `mincore(addr, len, vec)` — which pages of a range are resident, one
/// byte each. The answer comes from the page tables, so a range that is
/// mapped but whose pages have never been touched reads as *not* resident -
/// which is the truth, and the point: with anonymous demand paging a
/// mapping is an address space, and the pages behind it appear on use. The
/// questions the caller is really asking are whether the range is mapped at
/// all (an unmapped page is `ENOMEM`, the man page's own answer) and whether
/// the vec is large enough.
///
/// A **file** mapping diverges here, and the reason is named rather than
/// hidden: Linux answers page-cache residency, which is why a fresh mapping of
/// a cached file reads resident and the same mapping after
/// `POSIX_FADV_DONTNEED` reads not - measured on 7.3.6
/// (`docs/notes/probes/probe-mincore.c`). This kernel keeps no page cache (the
/// block cache is the filesystem's, not an evictable mapping store), so the
/// only residency it can observe is the mapping's own PTE and a page it has
/// not faulted yet is "not resident" whatever the file's blocks say. Same
/// missing object as `docs/BUGS.md` BUG-006 and BUG-111; what a caller loses is
/// the ability to *prove* a page is cold, which is a fixture's loss, not a
/// program's.
pub fn handle_mincore(args: [usize; ARG_COUNT], from_user: bool) -> isize {
    let (addr, len, vec) = (args[0], args[1], args[2]);
    if addr % PAGE_SIZE != 0 {
        return err::EINVAL;
    }
    let pages = len.div_ceil(PAGE_SIZE);
    if pages > 0 && (vec == 0 || !buffer_ok(vec, pages, true, from_user)) {
        return err::EFAULT;
    }
    for i in 0..pages {
        let page = addr + i * PAGE_SIZE;
        // A hole in the range is ENOMEM: nothing claims the address.
        if !crate::sched::user_mapped(page) {
            return err::ENOMEM;
        }
        // Resident means a frame is there *now*; a lazily-mapped page that has
        // not been touched is mapped and not resident, and saying so is the
        // whole of what this call is for.
        let resident = crate::sched::user_frame_at(page).is_some() as u8;
        unsafe { (vec as *mut u8).add(i).write_unaligned(resident) };
    }
    0
}

/// `mlock(addr, len)` — pin a range into memory.
///
/// Measured against a current host (the *.c probe, Linux 7.2.14)
/// because almost none of the shape is guessable:
///
/// * an **unaligned** `addr` is not refused - Linux rounds the range out to
///   whole pages (`mlock(mapped + 1, 1)` is `0` and charges 4 kB);
/// * `RLIMIT_MEMLOCK` is enforced, and the pages already locked inside the
///   range are subtracted first, so locking a range twice does not charge it
///   twice;
/// * a range with **no mapping at all** under it is `ENOMEM`, exactly like a
///   range with a hole in the middle - the answer is about coverage, not about
///   "the start was below something";
/// * `RLIMIT_MEMLOCK` of 0 without `CAP_IPC_LOCK` is `EPERM`, and that check
///   comes *first*: `mlock(unmapped, 1)` with the limit at 0 is `EPERM`.
///
/// `len == 0` still rounds up (`mlock(unmapped + 1, 0)` is `ENOMEM`), which is
/// why the alignment happens before the empty check.
pub fn handle_mlock(args: [usize; ARG_COUNT]) -> isize {
    lock_range(args[0], args[1])
}

/// `munlock(addr, len)` — the unpinning half. Its address checks are the
/// pinning half's, but it asks for **no** capability and consults no limit:
/// measured, `munlock` with `RLIMIT_MEMLOCK` at 0 is `0`, and so is an
/// `munlock` of a range that was never locked.
pub fn handle_munlock(args: [usize; ARG_COUNT]) -> isize {
    let (start, end) = match lock_bounds(args[0], args[1]) {
        Ok(bounds) => bounds,
        Err(e) => return e,
    };
    if start >= end {
        return 0;
    }
    if let Err(e) = lock_coverage(start, end) {
        return e;
    }
    crate::sched::set_locked(start, end, false);
    0
}

/// Round `addr..addr + len` out to the pages it touches.
///
/// Linux does `start &= PAGE_MASK; len = PAGE_ALIGN(len + offset_in_page(start))`
/// and then treats a zero-length result as an empty range, which is why
/// `mlock(page_aligned, SIZE_MAX)` is `0`: the rounding wraps to nothing rather
/// than being an overflow error.
fn lock_bounds(addr: usize, len: usize) -> Result<(usize, usize), isize> {
    let offset = addr % PAGE_SIZE;
    let start = addr - offset;
    let Some(rounded) = len.checked_add(offset) else {
        return Err(err::ENOMEM);
    };
    let Some(len) = rounded.checked_add(PAGE_SIZE - 1) else {
        return Err(err::ENOMEM);
    };
    let len = len & !(PAGE_SIZE - 1);
    let Some(end) = start.checked_add(len) else {
        return Err(err::ENOMEM);
    };
    if end < start {
        return Err(err::ENOMEM);
    }
    Ok((start, end))
}

/// Whether every page of `start..end` has a description under it.
///
/// Both descriptions count, because both are what a page can be mapped by in
/// this kernel. A hole anywhere in the range - including the entire range - is
/// `ENOMEM`.
fn lock_coverage(start: usize, end: usize) -> Result<(), isize> {
    let mut page = start;
    while page < end {
        if !crate::sched::user_mapped(page) {
            return Err(err::ENOMEM);
        }
        page += PAGE_SIZE;
    }
    Ok(())
}

/// `do_mlock`'s limit test, which is the half a reader would skip: the pages
/// already locked **inside the range** come off the count before the limit is
/// compared, so re-locking a range past the limit is still `0`.
fn lock_admits(start: usize, end: usize) -> bool {
    if crate::sched::current_credentials().capable(crate::cred::CAP_IPC_LOCK) {
        return true;
    }
    let limit = match crate::sched::current_rlimit(crate::abi::RLIMIT_MEMLOCK) {
        Some(limit) if limit.cur != crate::abi::RLIM_INFINITY => limit.cur as usize,
        _ => 8 * 1024 * 1024,
    };
    let lock_limit = limit / PAGE_SIZE;
    let wanted = (end - start).div_ceil(PAGE_SIZE);
    let mut locked = crate::sched::locked_pages() + wanted;
    if locked > lock_limit {
        locked -= crate::sched::locked_within(start, end);
    }
    locked <= lock_limit
}

fn lock_range(addr: usize, len: usize) -> isize {
    // `can_do_mlock()` first, before a single address is looked at: measured,
    // `mlock(unmapped, 1)` with the limit at 0 is `EPERM` and not `ENOMEM`.
    if !crate::sched::current_credentials().capable(crate::cred::CAP_IPC_LOCK) {
        let limit = crate::sched::current_rlimit(crate::abi::RLIMIT_MEMLOCK);
        if limit.is_some_and(|limit| limit.cur == 0) {
            return err::EPERM;
        }
    }
    let (start, end) = match lock_bounds(addr, len) {
        Ok(bounds) => bounds,
        Err(e) => return e,
    };
    if start >= end {
        return 0;
    }
    if let Err(e) = lock_coverage(start, end) {
        return e;
    }
    if !lock_admits(start, end) {
        return err::ENOMEM;
    }
    crate::sched::set_locked(start, end, true);
    0
}

/// `mlock2(addr, len, flags)` — the flag-taking form. The one flag bit is
/// `MLOCK_ONFAULT`, and Linux's value for it is **1**, not `0x10`: measured,
/// `mlock2(addr, page, 1)` is `0` and `mlock2(addr, page, 0x10)` is `EINVAL`.
/// `MCL_ONFAULT`'s `4` belongs to a different argument.
pub fn handle_mlock2(args: [usize; ARG_COUNT]) -> isize {
    const MLOCK_ONFAULT: usize = 0x1;
    if args[2] & !MLOCK_ONFAULT != 0 {
        return err::EINVAL;
    }
    lock_range(args[0], args[1])
}

/// `mlockall(flags)` — pin the whole address space.
///
/// The flags word is judged with three rules measured on a current host: an
/// **empty** word is `EINVAL` (unlike most of this ABI, "do nothing" is not a
/// valid request), a bit outside `MCL_CURRENT|MCL_FUTURE|MCL_ONFAULT` is
/// `EINVAL`, and `MCL_ONFAULT` **on its own** is `EINVAL` too - it says *how*
/// to lock and not *what*.
///
/// `MCL_CURRENT` then has to fit under `RLIMIT_MEMLOCK` measured against the
/// whole address space, which is why a small limit refuses it while
/// `MCL_FUTURE` alone still succeeds (measured: a 4 KiB limit makes
/// `mlockall(MCL_CURRENT)` `ENOMEM` and `mlockall(MCL_FUTURE)` `0`).
/// `MCL_FUTURE`'s promise is kept on every mapping made afterwards, and after
/// `munlockall` it stops being made at all.
pub fn handle_mlockall(args: [usize; ARG_COUNT]) -> isize {
    const MCL_CURRENT: usize = 1;
    const MCL_FUTURE: usize = 2;
    const MCL_ONFAULT: usize = 4;
    let flags = args[0];
    if flags == 0 || flags & !(MCL_CURRENT | MCL_FUTURE | MCL_ONFAULT) != 0 || flags == MCL_ONFAULT
    {
        return err::EINVAL;
    }
    if !crate::sched::current_credentials().capable(crate::cred::CAP_IPC_LOCK) {
        let limit = crate::sched::current_rlimit(crate::abi::RLIMIT_MEMLOCK);
        if limit.is_some_and(|limit| limit.cur == 0) {
            return err::EPERM;
        }
    }
    if flags & MCL_CURRENT != 0 && !mlockall_admits() {
        return err::ENOMEM;
    }
    if flags & MCL_CURRENT != 0 {
        crate::sched::lock_current();
    }
    if flags & MCL_FUTURE != 0 {
        crate::sched::set_lock_future(true);
    }
    0
}

/// Whether `mlockall(MCL_CURRENT)`'s whole address space fits: Linux compares
/// `mm->total_vm` against the limit, so it is the *mapped* pages that are
/// counted and never the resident ones.
fn mlockall_admits() -> bool {
    if crate::sched::current_credentials().capable(crate::cred::CAP_IPC_LOCK) {
        return true;
    }
    let limit = match crate::sched::current_rlimit(crate::abi::RLIMIT_MEMLOCK) {
        Some(limit) if limit.cur != crate::abi::RLIM_INFINITY => limit.cur as usize,
        _ => 8 * 1024 * 1024,
    };
    crate::sched::mapped_pages() * PAGE_SIZE <= limit
}

/// `munlockall()` — unpin everything and drop the `MCL_FUTURE` promise.
pub fn handle_munlockall(_args: [usize; ARG_COUNT]) -> isize {
    crate::sched::unlock_all();
    0
}

// ---------------------------------------------------------------------------
// The machine: its persona, its processors, its clock, its namespaces
// ---------------------------------------------------------------------------

/// `personality(persona)` — the process's execution-environment word.
/// This kernel has exactly one persona — the default one, `PER_LINUX` —
/// and no ASLR to toggle or emulation layout to switch, so the query
/// (`0xffffffff`) answers 0 and a set of the default answers with the
/// previous one; anything else is the man page's EINVAL, the refusal for
/// a persona this kernel does not have.
pub fn handle_personality(args: [usize; ARG_COUNT]) -> isize {
    // The word in force comes from its one owner, which
    // `/proc/<pid>/personality` reads too: two doors over one fact answer from
    // one place or they drift.
    let in_force = crate::sched::personality_of(crate::sched::current_pid_number() as usize)
        .unwrap_or(0) as isize;
    match args[0] {
        0xffff_ffff => in_force, // the query
        0 if in_force == 0 => 0, // the default itself: already in force
        _ => err::EINVAL,
    }
}

/// `vhangup()` — virtually hang up the controlling terminal.
///
/// Linux hangs up `current->signal->tty` and answers `0`; when the caller has
/// no controlling terminal, `SYSCALL_DEFINE0(vhangup)` answers `-ENOTTY` — there
/// is no terminal to hang up, and the success a caller who has none is not owed.
/// That is the case a daemonised or headless caller (and every `t-*` program the
/// self-test runs, none of which has acquired a terminal with `TIOCSCTTY`)
/// reaches, so it is answered with the honest `ENOTTY` rather than a `0` that
/// claims a hang-up this call never performed.
///
/// When a controlling terminal *does* exist this answers `EOPNOTSUPP`, not the
/// `0` Linux would give after hanging the terminal up: the kernel keeps the
/// controlling-terminal bookkeeping (`TIOCSCTTY` records one, `Task::ctty` holds
/// it) but has no tty-layer operation that re-initialises the terminal and turns
/// already-open descriptors into `EIO`. Returning the success anyway would be
/// the §4.2 "silently did the thing you didn't do" this batch exists to remove;
/// a refusal tells a logout/getty the truth - it then tears the terminal down by
/// closing its own descriptors, which is what it does next regardless. The
/// hang-up itself is `NOTES.md` §12.2 B4, a tty-layer feature. This branch is
/// reached only by a caller that has acquired a terminal, which no headless
/// self-test program does, so it is not gate-exercised - but a fake `0` is not
/// made honest by being untested.
pub fn handle_vhangup(_args: [usize; ARG_COUNT]) -> isize {
    // The capability gate Linux puts first: without `CAP_SYS_TTY_CONFIG` the
    // answer is `EPERM`, reached before the no-terminal `ENOTTY` the man page
    // spends its words on (host-measured, `NOTES.md` §15.11 batch 32).
    if !crate::sched::current_credentials().has_effective(crate::cred::CAP_SYS_TTY_CONFIG) {
        return err::EPERM;
    }
    match crate::sched::controlling_tty_of_current() {
        None => err::ENOTTY,
        Some(_) => err::EOPNOTSUPP,
    }
}

/// `getcpu(cpu, node, tcache)` — which processor and NUMA node the caller
/// runs on. One core, so both answers are the number zero; `tcache` is the
/// parameter the man page retires, and Linux never reads it (`tcache` at
/// address `1` answers `0` both when the two output pointers are readable and
/// when they are NULL: the p.c probe).
///
/// **The two output pointers are two separate `put_user`s, and the errors are
/// or'ed together** — a bad `node` does not stop the kernel writing `cpu`, and
/// a bad `cpu` does not stop it writing `node`. Measured on the host
/// (the r.c probe, both buffers reset to a sentinel before the
/// call):
///
/// ```text
/// (good,BAD) ret=-1 errno=14 cpu=0x0000000b node=0xbbbbbbbb  -> cpu WRITTEN
/// (BAD,good) ret=-1 errno=14 cpu=0xaaaaaaaa node=0x00000000  -> node WRITTEN
/// ```
///
/// and with both unreadable both stay untouched (`(BAD,BAD)` is `EFAULT`).
/// `(NULL, …)` is not an error at all — "tell me only the half I asked for" is
/// a legal query, and `(NULL,NULL)` answers `0` (`q.c`). This used to check
/// both pointers before writing either, which made the *good* half of a
/// half-bad call silently not happen — a caller that keeps the CPU it read
/// would have kept a stale number with no way to know.
pub fn handle_getcpu(args: [usize; ARG_COUNT], from_user: bool) -> isize {
    let (cpu, node) = (args[0], args[1]);
    // The two writes are independent, in Linux's order (`cpu` first), and a
    // refusal on one does not cancel the other — so the answer is the or of
    // the two verdicts, not the first failure.
    let mut failed = false;
    for ptr in [cpu, node] {
        if ptr == 0 {
            continue;
        }
        if !buffer_ok(ptr, 4, true, from_user) {
            failed = true;
            continue;
        }
        // `cpu` is the core that ran the caller, `node` is 0 - no machine model
        // here has a NUMA node, and Linux answers 0 for a machine with one node
        // rather than refusing the half it has nothing to say about. The core
        // is read from the machine (`hal::core_index`), not written as a zero:
        // a literal 0 was the boot core's answer on a uniprocessor and is a lie
        // the moment `qemu.cpus` names more than one - `sched_getaffinity`
        // beside it already placed a task on core 1 while this door told the
        // same caller it was on core 0, and `/proc/<pid>/stat`'s field 39 read
        // the third answer. Two doors over one question must read one record
        // (`docs/notes/` §6.100's rule, measured here as the pin's own red).
        let value = if ptr == cpu {
            crate::hal::core_index() % crate::percpu::MAX_CPUS as u32
        } else {
            0
        };
        unsafe { (ptr as *mut u32).write_unaligned(value) };
    }
    if failed { err::EFAULT } else { 0 }
}

/// Move the wall clock's anchor so it reads `epoch_ns` now: the free-running
/// counter keeps running, the epoch it is measured from moves, and the
/// timers that asked to hear about a set are told.
///
/// The subtraction is the *same* base every reader adds
/// ([`crate::vfs::now_seconds`]): anchoring against the tick counter instead
/// left a `settimeofday` off by every tick the machine had missed - the
/// divergence `/proc/stat`'s `btime` and `t-procstat` were red on, in a
/// second place. The anchor is kept in **nanoseconds**, so a
/// `settimeofday`'s microseconds and a `clock_settime`'s nanoseconds land
/// exactly rather than being dropped to the second.
fn set_wall_clock(epoch_ns: u64) {
    let anchor_ns = epoch_ns.saturating_sub(crate::hal::since_boot_nanos());
    crate::hal::set_boot_epoch_nanos(anchor_ns);
    // A settled clock moves the wall-absolute POSIX timers with it (Linux's
    // `clock_was_set`), and the timerfds follow the same rule: their
    // wall-absolute deadlines are re-derived from the anchors they were
    // converted under, and the ones that asked to hear about the set are
    // told. A relative arm, wall clocks included, is untouched - it runs on
    // the monotonic clock on both kernels (`§6.97`).
    crate::sched::wake_wall_sleepers();
    crate::sched::retime_wall_timers();
    crate::vfs::timerfd::clock_was_set();
}

/// `settimeofday(tv, tz)` — set the wall clock. The validation is the man
/// page's own — a negative `tv_sec`, a `tv_usec` outside a second's
/// worth, is EINVAL — and the timezone pointer is accepted and not acted
/// on, which is what Linux itself does with it.
pub fn handle_settimeofday(args: [usize; ARG_COUNT], from_user: bool) -> isize {
    let (tv, _tz) = (args[0], args[1]);
    if tv == 0 {
        return 0;
    }
    if !buffer_ok(tv, 16, false, from_user) {
        return err::EFAULT;
    }
    let (sec, usec) = unsafe {
        (
            (tv as *const i64).read_unaligned(),
            ((tv + 8) as *const i64).read_unaligned(),
        )
    };
    if sec < 0 || !(0..1_000_000).contains(&usec) {
        return err::EINVAL;
    }
    set_wall_clock(
        (sec as u64)
            .saturating_mul(1_000_000_000)
            .saturating_add((usec as u64).saturating_mul(1_000)),
    );
    0
}

/// `clock_settime(clk_id, tp)` — the clock-setting spelling, where only
/// the wall clock family is settable: the man page's EINVAL for a clock
/// that cannot be set is what every monotonic name gets, and the two
/// realtime ones land on the same anchor `settimeofday` moves.
pub fn handle_clock_settime(args: [usize; ARG_COUNT], from_user: bool) -> isize {
    const CLOCK_REALTIME: usize = 0;
    const CLOCK_REALTIME_ALARM: usize = 8;
    let (clk, tp) = (args[0], args[1]);
    if !matches!(clk, CLOCK_REALTIME | CLOCK_REALTIME_ALARM) {
        return err::EINVAL;
    }
    if tp == 0 || !buffer_ok(tp, 16, false, from_user) {
        return err::EFAULT;
    }
    let (sec, nsec) = unsafe {
        (
            (tp as *const i64).read_unaligned(),
            ((tp + 8) as *const i64).read_unaligned(),
        )
    };
    if sec < 0 || !(0..1_000_000_000).contains(&nsec) {
        return err::EINVAL;
    }
    set_wall_clock(
        (sec as u64)
            .saturating_mul(1_000_000_000)
            .saturating_add(nsec as u64),
    );
    0
}

/// `unshare(flags)` — leave namespaces.
///
/// **Seven kinds are served**, each with its own pin: the names
/// (`CLONE_NEWUTS`, whose whole effect is that the caller gets a *copy* of what
/// it was reading - `t-ns-uts` holds both halves, that the child's view differs
/// *and* that the parent's does not), the mount table (`CLONE_NEWNS`,
/// `t-ns-mnt`, the same pair), the **numbers** (`CLONE_NEWPID`, where the caller
/// keeps its own and its *children* move - `t-ns-pid`), the **wire**
/// (`CLONE_NEWNET`, where the caller itself moves and its open sockets come
/// along - `t-ns-net`), the **clocks** (`CLONE_NEWTIME`, the second kind
/// whose only moved slot is the children's - `t-ns-time`) and the **IPC
/// objects** (`CLONE_NEWIPC`, where the caller moves and the four tables it
/// resolves numbers through are the new namespace's - `t-ns-ipc`, measured
/// first: the numbers restart at 0, an id from the namespace left behind is
/// `EINVAL`, and all four families move together, §6.16). CGROUP is the one
/// kind still answering `EOPNOTSUPP`, because a namespace with nothing behind it
/// isolates nothing - it waits on the cgroup tree it would hold; each kind's
/// reason and the order they were built in are the plan's §6.3.
///
/// The flag word itself is argued with in `abi::unshare_verdict`, which is where
/// the three refusals live: an unrecognised bit is `EINVAL` *ahead* of
/// everything (measured — `CLONE_PIDFD|CLONE_NEWNS` is `EINVAL` on a real
/// kernel, not the namespace's `EPERM`); an unserved namespace is
/// `EOPNOTSUPP` **for the whole word**, so nothing is unshared; and a served one
/// asked for without `CAP_SYS_ADMIN` is `EPERM`. The whole-word refusal is a
/// deliberate divergence from Linux's `ksys_unshare`, which unshares as it walks
/// the word and can leave a caller halfway with nothing saying so.
///
/// The thread-group flags are Linux's now, measured rather than recalled
/// (`docs/notes/probes/probe_unshare_flags.c`, host 7.2.9, one child per flag). For a
/// caller with no other thread to split from all six answer `0`, and two of them
/// *split* the caller's slot: `CLONE_FS` copies the process's filesystem context
/// (Linux's `copy_fs_struct`, so a `chdir` from here moves only this task) and
/// `CLONE_FILES` copies the descriptor table (Linux's `copy_files`, so a `close`
/// here no longer closes the number for a sibling). `CLONE_SYSVSEM` is accepted
/// and is nothing to do - there is no SysV semaphore undo list here to split.
/// The remaining three are refused `EINVAL` as soon as a sibling exists, which
/// is Linux's own answer and the reason it gives: the address space or the
/// handler table really is shared, so "unshare it for me alone" is not a request
/// the call can honour. That refusal is decided in `abi::unshare_verdict`, ahead
/// of the namespace work, as Linux's `check_unshare_flags` is.
///
/// One more gap rides with the call rather than the namespace:
/// `clone(CLONE_NEWUTS)` — the *child* getting the copy — is still `EINVAL` from
/// `validate_clone_flags`, which refuses namespace bits wholesale. Serving it is
/// a separate decision (where in `copy_process`'s order the copy happens, and
/// what `CLONE_NEWUTS|CLONE_THREAD` means for a group that shares an address
/// space) and it wants its own measurement, so it is named here rather than
/// half-built.
pub fn handle_unshare(args: [usize; ARG_COUNT]) -> isize {
    // `CAP_SYS_ADMIN` is the gate on every privileged namespace kind, asked
    // of the caller's *effective capability set* - the question the credential
    // model exists to answer, not the crude `euid == 0` it replaced (a caller
    // that has dropped the capability is refused like Linux's, whatever its
    // identity says).
    let privileged = crate::sched::current_credentials().has_effective(crate::cred::CAP_SYS_ADMIN);
    // The sibling fact is read here rather than in the leaf: it is scheduler
    // state, and the verdict is a pure function of it (which is how the host
    // tests argue with all four refusals without a task table).
    let has_siblings = crate::sched::thread_group_has_siblings();
    match super::abi::unshare_verdict(args[0], privileged, has_siblings) {
        Err(e) => e,
        Ok(bits) => {
            // The one kind with a precondition, and it is asked **first**:
            // Linux's `copy_pid_ns` refuses the whole word rather than moving
            // part of it, so a caller that has already made a pid namespace
            // hears `EINVAL` and finds every other bit of its word unmoved too.
            // The rule itself and its measurement are
            // [`crate::sched::may_mint_pid_ns`]'s.
            if bits & crate::syscall::linux::nr::CLONE_NEWPID != 0
                && !crate::sched::may_mint_pid_ns()
            {
                return crate::err::EINVAL;
            }
            // Both namespace budgets are taken before any kind has moved, so a
            // refusal leaves every namespace untouched. USER is first because
            // its ceiling is the one an unprivileged caller can reach, and its
            // refusal is `ENOSPC` - the errno Linux answered at the same
            // ceiling through both doors (measured, probe_userns_limit.c). NET
            // keeps `ENOMEM`, the answer §8.0.32 measured for its own budget.
            let wants_user = bits & crate::syscall::linux::nr::CLONE_NEWUSER != 0;
            if wants_user && !crate::vfs::ns::reserve_user_namespace() {
                return crate::err::ENOSPC;
            }
            // The network stack's registry is the one namespace whose stack is
            // never freed, so its place is taken before any kind has moved: a
            // refusal answers `ENOMEM` with the caller's namespaces untouched.
            // A word that also asked for USER gives that place back - a refusal
            // of its network half must not spend a user-namespace place.
            if bits & crate::syscall::linux::nr::CLONE_NEWNET != 0
                && !crate::net::reserve_namespace()
            {
                if wants_user {
                    crate::vfs::ns::release_user_namespace();
                }
                return crate::err::ENOMEM;
            }
            // The IPC namespace's ceiling is a **live** count - Linux's ucount
            // is live, measured by `probe_ipcns_limit.c`: closing one namespace
            // descriptor returned a place for the next unshare. Its place is
            // taken here too, because the IPC arm runs after USER and NET and a
            // refusal must leave every kind unmoved. It is the last reservation;
            // if it refuses, the places USER and NET took are given back, so a
            // refused word spends nothing.
            let wants_ipc = bits & crate::syscall::linux::nr::CLONE_NEWIPC != 0;
            if wants_ipc && !crate::vfs::ns::reserve_ipc_namespace() {
                if bits & crate::syscall::linux::nr::CLONE_NEWNET != 0 {
                    crate::net::release_namespace();
                }
                if wants_user {
                    crate::vfs::ns::release_user_namespace();
                }
                return crate::err::ENOSPC;
            }
            // The mount namespace's copy is the heaviest allocation the word can
            // ask for - it carries every mount record the caller's table holds -
            // and it also takes a place in the machine's live mount-namespace
            // set. Both are asked here, **before any kind moves**, so a refusal
            // leaves every namespace as it was. The copy is made now and given
            // its owner after USER moves (`set_mnt_table`): the owner has to be
            // the *new* user namespace, which is Linux's order, and that is why
            // the copy is in two halves.
            let mut mnt_copy = None;
            if bits & crate::syscall::linux::nr::CLONE_NEWNS != 0 {
                let current = crate::sched::current_mount_table();
                let copied = match current {
                    Some(table) => table.copy_unowned(),
                    None => crate::vfs::mount::machine_table().copy_unowned(),
                };
                match copied {
                    Ok(table) => mnt_copy = Some(table),
                    Err(refusal) => {
                        // Give back every place this word reserved.
                        if wants_ipc {
                            crate::vfs::ns::release_ipc_namespace();
                        }
                        if bits & crate::syscall::linux::nr::CLONE_NEWNET != 0 {
                            crate::net::release_namespace();
                        }
                        if wants_user {
                            crate::vfs::ns::release_user_namespace();
                        }
                        return match refusal {
                            crate::vfs::mount::CopyRefusal::Namespaces => crate::err::ENOSPC,
                            crate::vfs::mount::CopyRefusal::Memory => crate::err::ENOMEM,
                        };
                    }
                }
            }
            if wants_user {
                // **The caller moves into a fresh, empty user namespace** - the
                // shape NET above has, and the one kind whose creation asks for no
                // capability at all (making one *is* the grant). It moves `bits`
                // out of the way of the kinds below by being first, which mirrors
                // Linux's own order (`create_new_namespaces` builds the user
                // namespace before the rest). The maps start empty, so the caller
                // reads the overflow id for everything until it writes
                // `/proc/self/uid_map` (§6.3).
                crate::sched::unshare_user();
            }
            if bits & crate::syscall::linux::nr::CLONE_NEWUTS != 0 {
                crate::sched::unshare_uts();
            }
            if let Some(table) = mnt_copy {
                // The caller moves to the copy reserved above (Linux's
                // `copy_mnt_ns` → `unshare_mnt_ns`): what it mounts or unmounts
                // from here is visible to its own future children only, never
                // to the namespace it came from. Its siblings keep the old
                // table — the same per-task rule as UTS above, and `t-ns-mnt`
                // holds both halves of the divergence. Adopting here, after
                // USER moved, is what makes the copy belong to the *new* user
                // namespace (`setns` asks it for CAP_SYS_ADMIN).
                crate::sched::set_mnt_table(table);
            }
            if bits & crate::syscall::linux::nr::CLONE_NEWPID != 0 {
                // The caller's *children* move into the new namespace: the
                // first of them will be 1 there, and the caller keeps the
                // number it had. See `sched::unshare_pid` for why the two are
                // different fields.
                crate::sched::unshare_pid();
            }
            if bits & crate::syscall::linux::nr::CLONE_NEWNET != 0 {
                // The caller **moves** into a fresh namespace, which is Linux's
                // rule for this kind and the opposite of PID's: its address and
                // route tables, its port space and its *future* sockets are the
                // new stack's. Its existing sockets come with it, because each
                // one remembers the stack it was made in (`net`'s `HOMES`) - so a
                // connection opened before the call goes on working.
                // The stack is made by the caller, so it belongs to the user
                // namespace the caller stands in - which after a
                // `unshare(CLONE_NEWUSER|CLONE_NEWNET)` is the *new* one,
                // because USER is served first (Linux's order, and the reason
                // `AF_PACKET` is served inside such a namespace and refused in
                // a bare one).
                crate::sched::set_net_ns(Some(crate::net::mint_reserved_namespace(
                    crate::sched::current_user_ns(),
                )));
            }
            if wants_ipc {
                // The caller **moves**, like NET above and unlike PID: the
                // numbers it has open stop resolving (`EINVAL`, measured) and the
                // next object it makes is the new namespace's, numbered from 0
                // again. There is no state to carry across, which is why this is
                // the shortest arm here - the four tables key themselves by
                // whatever `current_ipc_ns` answers, and the answer changed.
                // The live ceiling's place was reserved above, before USER moved.
                crate::sched::unshare_ipc_reserved();
            }
            if bits & crate::syscall::linux::nr::CLONE_NEWCGROUP != 0 {
                // The caller **moves**, like IPC: the namespace's whole state is
                // the view-root, and the view changes with it - the group the
                // caller is in renders as `/` from here, the groups above it
                // disappear from `/proc/<pid>/cgroup`, and writes still reach
                // the real files underneath (`crate::vfs::cgroupfs` renders
                // and resolves the view; the tree itself is one).
                crate::sched::unshare_cgroup();
            }
            if bits & crate::syscall::linux::nr::CLONE_NEWTIME != 0 {
                // The caller's *children* move into a fresh, empty namespace,
                // and the caller does **not** - the same asymmetry PID above
                // has, and the same field pair carries it. The offsets are not
                // set here: they are written to `/proc/self/timens_offsets`
                // afterwards, which is the only moment they can be (the first
                // task in the namespace freezes them), and which is why a
                // caller's sequence is unshare, write, fork.
                crate::sched::unshare_time();
            }
            if bits & crate::syscall::linux::nr::CLONE_FS != 0 {
                crate::sched::unshare_fs();
            }
            if bits & crate::syscall::linux::nr::CLONE_FILES != 0 {
                crate::sched::unshare_files();
            }
            if bits & crate::syscall::linux::nr::CLONE_SYSVSEM != 0 {
                // The undo list is split, carrying the records the caller
                // already had: measured on a current host, a process that
                // records `+1` with `SEM_UNDO`, unshares and exits has the
                // adjustment applied (`docs/notes/` §6.14). Before this it was
                // accepted as a no-op for want of a list to split.
                crate::sched::sysv_sem::unshare_undo();
            }
            0
        }
    }
}

/// `setns(fd, nstype)` — join a namespace a descriptor names.
///
/// A namespace is named by a descriptor now, because `/proc/<pid>/ns/<kind>` is
/// openable: the link's own inode carries the namespace and this call joins
/// *that object* rather than copying the caller's, so the caller and every
/// process already in the namespace see each other's mounts and names from here
/// on. That is the whole difference from `unshare`, which copies.
///
/// The order of the questions is the one a real kernel answers in, measured
/// (the probe is `docs/notes/probes/probe_setns.c`, host 7.2.9):
///
/// 1. a number that names no descriptor is `EBADF`;
/// 2. a descriptor that is not a namespace — a pipe, a plain file, a directory
///    — is `EINVAL`, which is Linux's "not a namespace" answer (`-22` for each
///    of the three);
/// 3. the flag word is checked *next*, and everything but zero or exactly this
///    descriptor's kind is `EINVAL`: a sibling's bit, two bits at once and a
///    word that is no namespace bit all answer `-22` (see
///    `abi::setns_verdict` for the four measurements);
/// 4. **then** the capability. The probe was an unprivileged caller, and its
///    call with the *matching* bit was refused `EPERM` while the mismatched
///    ones were refused `EINVAL` — which is what fixes this order rather than
///    the other one. `CAP_SYS_ADMIN` is asked of the caller's *effective set*,
///    the same gate and the same question `unshare` asks.
///
/// A kind this kernel does not have is not reachable at all: `/proc/<pid>/ns`
/// has no entry for it, so no descriptor for one can exist and no branch here
/// has to answer for it. That absence *is* the refusal, and it is the same one a
/// real kernel gives a machine built without the namespace.
pub fn handle_setns(args: [usize; ARG_COUNT]) -> isize {
    let file = match crate::sched::current_fds().clone_at(args[0] as i32) {
        Ok(file) => file,
        Err(_) => return err::EBADF,
    };
    let Some(namespace) = file.inode().as_namespace() else {
        return err::EINVAL;
    };
    if let Err(e) = super::abi::setns_verdict(namespace.kind(), args[1]) {
        return e;
    }
    // `ns_capable(ns->user_ns, CAP_SYS_ADMIN)`: the namespace being **joined**,
    // not the caller's own. Measured on a current host
    // (`docs/notes/probes/probe_ns_owner.c`): a caller inside a bare user namespace is
    // `EPERM` joining the mount namespace it is standing in - which is the shape
    // that pins the order, since the same call from the machine's own namespace
    // is the no-op `0` - and served joining one made inside its own.
    if !crate::sched::ns_capable_of(&namespace.owner(), crate::cred::CAP_SYS_ADMIN) {
        return err::EPERM;
    }
    match namespace {
        // Joining a cgroup namespace moves the caller into *that* namespace:
        // `/proc/<pid>/cgroup` renders from its root from here on, and the
        // number it reports is the descriptor's namespace's own - not one
        // looked up by the root. The tree it writes through is still the
        // machine's one hierarchy.
        crate::vfs::ns::Namespace::Cgroup(ns) => crate::sched::setns_cgroup(ns),
        crate::vfs::ns::Namespace::Mount(table) => crate::sched::setns_mnt(table),
        // Joining a namespace: the caller moves into *that* stack, and its
        // existing sockets keep working against the ones they were made in -
        // which is what `HOMES` buys, and why this is a join by reference
        // (Linux's `switch_task_namespaces`) rather than a copy.
        crate::vfs::ns::Namespace::Net(id) => crate::sched::set_net_ns(Some(id)),
        // Joining an IPC namespace moves the caller into *it*: the objects that
        // namespace holds are the ones the caller can name from here, and its
        // numbers are its own from 0 (measured, §6.16).
        crate::vfs::ns::Namespace::Ipc(ns) => crate::sched::set_ipc_ns(ns),
        crate::vfs::ns::Namespace::Pid(pidns) => crate::sched::setns_pid(pidns),
        crate::vfs::ns::Namespace::Uts(uts) => crate::sched::setns_uts(uts),
        // Joining a time namespace replaces the caller's `time_ns_for_children`
        // and nothing else: the caller goes on reading the clocks it was reading
        // and its next child wakes up in the namespace the descriptor named.
        // Measured - the same shape as `unshare` for this kind, and the one
        // asymmetry `setns` has against `/proc/<pid>/ns/pid`, where the
        // descriptor answers the *own* slot instead.
        crate::vfs::ns::Namespace::Time(ns) => crate::sched::setns_time(ns),
        // Joining a user namespace moves the caller into it, and both measured
        // halves live below this line: joining the one the caller is *already*
        // in is `EINVAL` rather than the no-op `0` every other kind gives (the
        // scheduler answers that, since only it can compare two namespace
        // objects), and a namespace whose owner the caller has no
        // `CAP_SYS_ADMIN` over is out of reach - which here reduces to the
        // capability this function already asked for above.
        crate::vfs::ns::Namespace::User(ns) => {
            if let Err(e) = crate::sched::setns_user(ns) {
                return e;
            }
        }
    }
    0
}

/// `seccomp(op, flags, args)` — the secure-computing mode. Strict mode is
/// honoured: it latches the thread to the four-call allow-list (`read`,
/// `write`, `exit`, `sigreturn`) enforced at dispatch, irreversible for the
/// thread's life. Filter mode installs a classic-BPF program
/// (`SECCOMP_SET_MODE_FILTER`), whose evaluation and eight actions are
/// `src/seccomp.rs` and the gate above.
///
/// `SECCOMP_GET_ACTION_AVAIL` answers **the truth about which of those eight
/// this kernel implements**, which is the whole point of the call existing: it
/// is asked before a filter relies on an action, precisely because Linux kills
/// the process on one it does not know. An "is this available?" that answered
/// no for everything was a request not to be asked, and a program told no falls
/// back; the risk was never answering no, it was answering yes.
pub fn handle_seccomp(args: [usize; ARG_COUNT], from_user: bool) -> isize {
    const SET_MODE_STRICT: usize = 0;
    const SET_MODE_FILTER: usize = 1;
    const GET_ACTION_AVAIL: usize = 2;
    match args[0] {
        // Strict mode is the whole filter Linux started with: the thread may
        // make only `read`, `write`, `exit` and `sigreturn` from here on and
        // dies on anything else. It takes no flags and no filter argument, so
        // anything else in those slots is a caller mistake, and once latched it
        // cannot be cleared - it survives exec and is inherited across fork.
        SET_MODE_STRICT => {
            if args[1] != 0 || args[2] != 0 {
                return err::EINVAL;
            }
            crate::sched::set_seccomp_strict();
            0
        }
        SET_MODE_FILTER => super::abi::install_seccomp_filter(args[2], args[1], from_user),
        // The three answers the probe has, all measured: `EOPNOTSUPP` for an
        // action this kernel does not implement (Linux's own refusal, and not
        // `EINVAL`, which is reserved for an operand that is wrong), `EINVAL`
        // for a `flags` it would have to ignore, and `EFAULT` for a pointer it
        // cannot read. The order is the operands' own order - a caller that got
        // both wrong hears about the flag, which is the answer it can act on.
        GET_ACTION_AVAIL => {
            if args[1] != 0 {
                return err::EINVAL;
            }
            // `write = false`: this is a read of the caller's word. The pointer
            // must be readable rather than writable, and asking for write
            // permission here would fail a caller that put its action in
            // read-only memory - which is what `const`-declared data is.
            if args[2] == 0 || !buffer_ok(args[2], 4, false, from_user) {
                return err::EFAULT;
            }
            let asked = unsafe { (args[2] as *const u32).read_unaligned() };
            if !crate::seccomp::supported(asked) {
                return err::EOPNOTSUPP;
            }
            // Linux leaves the caller's word alone - the return value is what
            // carries the answer, and there is nothing useful to write back.
            0
        }
        _ => err::EINVAL,
    }
}

/// `setdomainname(name, len)` — name the domain. The storage is the hostname's
/// twin: one fact, one home, so the call that sets it and the readers that
/// report it cannot disagree. The length bound is the `utsname` field's, as
/// `sethostname`'s is.
///
/// Like the hostname it names the running task's *namespace*, so a caller that
/// unshared first names only its own. And like the hostname it used to be
/// stored somewhere nothing read: `uname` reported the literal `(none)` and
/// `/proc/sys/kernel/domainname` hardcoded the same string while dropping every
/// write, so this call had no observable effect through any door. Both readers
/// go through the namespace now (the plan's §6.3 has the whole account).
pub fn handle_setdomainname(args: [usize; ARG_COUNT]) -> isize {
    let (ptr, len) = (args[0], args[1]);
    // The same `CAP_SYS_ADMIN` gate, in the same place: measured on a real
    // kernel as a non-root caller, `setdomainname(NULL, 100)` answers `EPERM`,
    // so the capability is decided before the length and the pointer just as it
    // is for `sethostname`.
    if crate::sched::current_identity().euid != 0 {
        return err::EPERM;
    }
    if len > 64 {
        return err::EINVAL;
    }
    let mut bytes = [0u8; 64];
    if !crate::sched::read_user(ptr, &mut bytes[..len]) {
        return err::EFAULT;
    }
    let Ok(name) = core::str::from_utf8(&bytes[..len]) else {
        return err::EINVAL;
    };
    crate::sched::current_uts().set_domainname(name);
    0
}

// ---------------------------------------------------------------------------
// The signals a process aims at itself or one thread of another
// ---------------------------------------------------------------------------

/// `rt_sigpending(set, sigsetsize)` — which signals have arrived and are
/// waiting, as a mask. The pending set is not the blocked set: a signal can
/// be both (arrived, and held back from delivery), and the man page's
/// contract is that this answers about the arrivals alone.
///
/// The answer goes out in the wire's `sigset_t` (signal *n* in bit *n-1*), the
/// same conversion `rt_sigprocmask` takes its sets in through: the kernel's own
/// arithmetic names signal *n* by bit *n*, and a caller reading the kernel's
/// spelling would see every signal one place off.
pub fn handle_rt_sigpending(args: [usize; ARG_COUNT], from_user: bool) -> isize {
    let (set, sigsetsize) = (args[0], args[1]);
    if sigsetsize != 8 {
        return err::EINVAL;
    }
    if set == 0 || !buffer_ok(set, 8, true, from_user) {
        return err::EFAULT;
    }
    let pending = crate::sched::signal::to_wire(crate::sched::current_pending());
    unsafe { (set as *mut u64).write_unaligned(pending) };
    0
}

/// `tgkill(tgid, tid, sig)` — a signal to one thread, named by its group
/// and itself. Both names are checked, in the man page's order: a thread
/// that does not exist is ESRCH, and a live thread whose group is not
/// the one named is ESRCH too — the caller named a process the thread
/// does not belong to.
///
/// The thread half resolves through [`crate::sched::named_thread`], not a
/// bare slot: a dead leader's number still names its group (Linux answers 0 and
/// delivers nothing), while a dead worker's number is nobody's - measured on a
/// current host before this was written
/// (`docs/notes/probes/probe_kill_leaderless.c`, Linux 7.2.11, `docs/notes/` §6.77e).
pub fn handle_tgkill(args: [usize; ARG_COUNT]) -> isize {
    let (tgid, tid, sig) = (args[0] as isize, args[1] as isize, args[2]);
    if sig > crate::sched::signal::MAX_SIGNAL as usize {
        return err::EINVAL;
    }
    // Both names are read in the caller's namespace: the thread's own number
    // and the group it must belong to. Resolving each first is what makes a
    // number from another namespace `ESRCH` rather than a signal to whichever
    // task wears that slot.
    let (Some(tid), Some(tgid)) = (
        crate::sched::named_thread(tid as u32),
        super::proc::pid_task(tgid),
    ) else {
        return err::ESRCH;
    };
    // The group the named thread belongs to, which the second name has to be:
    // a thread of another group is a process the caller did not name.
    let Some(leader) = crate::sched::thread_group_of(tid.slot()) else {
        return err::ESRCH;
    };
    if leader != tgid {
        return err::ESRCH;
    }
    if !crate::sched::may_signal(sig as u8, tid.slot()) {
        return err::EPERM;
    }
    match tid {
        crate::sched::Named::Gone(_) => 0,
        crate::sched::Named::Thread(target) => {
            // `SI_TKILL`, not `SI_USER`: the code names which door raised the
            // signal, and a receiver reads it. Measured on 7.3.4
            // (the t4.c probe): `tgkill(self)` and `tkill(self)`
            // arrive as -6 while `kill(self)` is 0. This kernel answered 0 for
            // all of them, so a receiver could not tell the doors apart.
            if crate::sched::send_signal_tkill(target, sig as u8) {
                0
            } else {
                err::ESRCH
            }
        }
    }
}

/// `rt_sigqueueinfo(tgid, sig, uinfo)` — `kill` with a `siginfo_t`
/// attached. The rules are the man page's: the siginfo must be readable,
/// and a caller signalling *another* process may not forge the codes the
/// kernel itself uses — `si_code` at or above zero is SI_USER's ground, and
/// `SI_TKILL` is the one negative code reserved the same way; both are
/// `EPERM`. Every other negative code is the caller's own and travels
/// verbatim, together with the record's `si_pid`/`si_uid`/`si_errno` and its
/// `si_value` word — measured on a current host, the probe_qinfo.c probe,
/// where `-1`, `-2`, `-7`, `-8` and `-100` all arrive unchanged and the two
/// identity words the caller wrote are not overwritten.
///
/// It is also the door that reports a full queue: when the target's user holds
/// `RLIMIT_SIGPENDING` real-time records already, this is `EAGAIN` where
/// `kill` would drop the copy and answer 0. The same signal is *delivered* by
/// both doors — what differs is only whether the caller hears that it was not.
pub fn handle_rt_sigqueueinfo(args: [usize; ARG_COUNT], from_user: bool) -> isize {
    const SIGINFO_BYTES: usize = 128;
    let (tgid, sig, uinfo) = (args[0] as isize, args[1], args[2]);
    if sig > crate::sched::signal::MAX_SIGNAL as usize {
        return err::EINVAL;
    }
    if uinfo == 0 || !buffer_ok(uinfo, SIGINFO_BYTES, false, from_user) {
        return err::EFAULT;
    }
    let si_errno = unsafe { ((uinfo + 4) as *const i32).read_unaligned() };
    let si_code = unsafe { ((uinfo + 8) as *const i32).read_unaligned() };
    // A process number, like `kill`'s positive arm: the same resolution rule,
    // so a group whose leader has exited still answers for its live worker
    // rather than `ESRCH` (`docs/notes/` §6.77e).
    let target = crate::sched::named_process(tgid as u32);
    // `si_code` at or above zero is the kernel's own ground, and `SI_TKILL` is
    // the one negative code a caller may not forge either: both are `EPERM`
    // when the target is somebody else. Measured on a current host
    // (the probe_qinfo.c probe, Linux 7.2.11): -1, -2, -7, -8 and -100 are
    // accepted; 0, +1 and -6 are `EPERM`.
    if target.map(crate::sched::Named::slot) != Some(crate::sched::current_tgid())
        && (si_code >= 0 || si_code == crate::sched::signal::SI_TKILL)
    {
        return err::EPERM;
    }
    let Some(target) = target else {
        return err::ESRCH;
    };
    // The uid/capability rule the `kill` family asks, in the same place: after
    // the code check (which is about what the record says) and before the send.
    // Measured on a current host: a caller outside the target's ids and without
    // `CAP_KILL` in its namespace is `EPERM` here exactly as it is at `kill`.
    if !crate::sched::may_signal(sig as u8, target.slot()) {
        return err::EPERM;
    }
    let Some(target) = (match target {
        // The thread the copy is put on is `process_signal_target`'s question,
        // not this door's: an `rt_sigqueueinfo` names a **process**, and a
        // process-directed copy goes to a thread that may take it - asking a
        // leader that blocks the signal would queue the record where nobody
        // reads it while a parked sibling waits (`docs/notes/` §2.12).
        crate::sched::Named::Thread(id) => Some(crate::sched::thread_group_of(id).unwrap_or(id)),
        // Nothing left to take a copy: Linux answers 0 for a number that is
        // still owned, and queues nothing.
        crate::sched::Named::Gone(_) => None,
    }) else {
        return 0;
    };
    // The caller's record is the contract, not the sender's identity: Linux
    // copies `si_pid`, `si_uid`, `si_errno` and `si_value` verbatim (measured,
    // the probe_qinfo.c probe: 4242/4242 and the value arrive unchanged, and
    // every accepted code keeps its own number). The old door overwrote the
    // first two with the sender and collapsed every non-`SI_QUEUE` code to
    // `SI_USER`, which is a different record than the one the caller wrote.
    let (pid, uid, value) = unsafe {
        (
            ((uinfo + 16) as *const i32).read_unaligned(),
            ((uinfo + 20) as *const i32).read_unaligned(),
            ((uinfo + 24) as *const u64).read_unaligned(),
        )
    };
    let info = crate::sched::signal::SigInfo::signed(sig as u8, si_errno, si_code, pid, uid, value);
    match crate::sched::send_signal_process_info(target, sig as u8, info) {
        crate::sched::Sent::NoTask => err::ESRCH,
        // Linux's `send_sigqueue` answer when the target's queued-signal
        // budget (`RLIMIT_SIGPENDING`) is full. This is the door that reports
        // it; `kill`/`tgkill` drop the copy and answer 0 (measured,
        // `docs/notes/probes/probe_sigpending.c`).
        crate::sched::Sent::QueueFull => err::EAGAIN,
        crate::sched::Sent::Taken => 0,
    }
}

/// `rt_tgsigqueueinfo(tgid, tid, sig, uinfo)` — queue a signal with a payload at
/// **one thread**.
///
/// The sibling of [`handle_rt_sigqueueinfo`], and the pair is why both exist:
/// that door names a **process** and lets the group pick a thread that may take
/// the copy, this one names the thread and nobody else may. Measured on Linux
/// 7.3.4 (the tgsq.c/tgsq2.c/tgsq3.c/tgsq4.c/tgsq5.c probes):
///
/// * the target pair is **checked against itself**: `tgid` must be `tid`'s own
///   thread-group, and a pair from two groups is `ESRCH` - even when both
///   numbers name live tasks (`(self tgid, other's tid)`, `(1, self tid)`);
/// * `tgid <= 0` or `tid <= 0` is `EINVAL`, and a number naming nothing is
///   `ESRCH`;
/// * `sig == 0` is **served and queues nothing** (a existence probe, like
///   `kill`'s signal-0);
/// * `sig > 64` is `EINVAL` and a NULL/unreadable `uinfo` is `EFAULT`;
/// * **the record is the caller's**: `si_signo` in the buffer is *ignored* in
///   favour of the `sig` argument (a mismatch delivers the argument's signal),
///   while `si_code`, `si_errno`, `si_pid`, `si_uid` and `si_value` are copied
///   verbatim - every code value is accepted, `0x1234`, `SI_USER` and negative
///   kernel-range ones alike.
///
/// The last two rows are shared with the sibling door and read from it rather
/// than restated: the code/authority rules, the record copy and the send are
/// **the same code**, because a second copy is how two doors come to disagree
/// about a signal.
pub fn handle_rt_tgsigqueueinfo(args: [usize; ARG_COUNT], from_user: bool) -> isize {
    const SIGINFO_BYTES: usize = 128;
    let (tgid, tid, sig, uinfo) = (args[0] as isize, args[1] as isize, args[2], args[3]);
    // Both numbers name tasks, so a non-positive one is a malformed request
    // rather than a missing task - measured, `(0, self)` and `(-1, self)` are
    // `EINVAL` where a positive number that names nothing is `ESRCH`.
    if tgid <= 0 || tid <= 0 {
        return err::EINVAL;
    }
    if sig > crate::sched::signal::MAX_SIGNAL as usize {
        return err::EINVAL;
    }
    if uinfo == 0 || !buffer_ok(uinfo, SIGINFO_BYTES, false, from_user) {
        return err::EFAULT;
    }
    // The two numbers must describe **one** thread: a tid and a tgid from
    // different groups is `ESRCH` (measured). Asked before the record is read,
    // because the pair not describing one task is a malformed request about a
    // target rather than a bad `siginfo`.
    let Some(target) = crate::sched::named_thread(tid as u32) else {
        return err::ESRCH;
    };
    // `tgid` must name **that thread's own group**. Asked by resolving both
    // numbers the way every pid-crossing door resolves them (§6.91), then
    // comparing the group's identity: a tid from one process beside a tgid from
    // another is `ESRCH`, measured, and it is the pair disagreeing rather than
    // either number being absent.
    let Some(group) = crate::sched::thread_group_of(target.slot()) else {
        return err::ESRCH;
    };
    let Some(named_group) = crate::sched::named_process(tgid as u32) else {
        return err::ESRCH;
    };
    // A `Gone` group has no thread to compare against, and answers 0 like the
    // sibling door's zombie arm: the record has nowhere to go but the number is
    // still owned. Anything else must be the same group.
    match named_group {
        crate::sched::Named::Gone(_) => return 0,
        crate::sched::Named::Thread(id) => {
            if crate::sched::thread_group_of(id) != Some(group) {
                return err::ESRCH;
            }
        }
    }
    let si_errno = unsafe { ((uinfo + 4) as *const i32).read_unaligned() };
    let si_code = unsafe { ((uinfo + 8) as *const i32).read_unaligned() };
    // The code/authority rule is the sibling's, and it is asked here rather than
    // duplicated: a code at or above zero, or `SI_TKILL`, is the kernel's own
    // ground and cannot be forged for a task that is not the caller's.
    if target.slot() != crate::sched::current_tgid()
        && (si_code >= 0 || si_code == crate::sched::signal::SI_TKILL)
    {
        return err::EPERM;
    }
    if !crate::sched::may_signal(sig as u8, target.slot()) {
        return err::EPERM;
    }
    // **The difference from the sibling is here**: the copy goes on the named
    // thread's own pending set, not on the group's with a thread chosen for it.
    // That is the whole content of the call - a caller that named a thread gets
    // that thread or an errno, never a sibling.
    let (pid, uid, value) = unsafe {
        (
            ((uinfo + 16) as *const i32).read_unaligned(),
            ((uinfo + 20) as *const i32).read_unaligned(),
            ((uinfo + 24) as *const u64).read_unaligned(),
        )
    };
    // `si_signo` in the record is **not** the sender's to choose: the argument
    // wins (measured - a record whose `si_signo` says SIGUSR2 beside
    // `sig = SIGUSR1` delivers SIGUSR1). That is also what `kill`-style probes
    // rely on: signal 0 delivers nothing at all.
    let info = crate::sched::signal::SigInfo::signed(sig as u8, si_errno, si_code, pid, uid, value);
    if sig == 0 {
        // An existence check: the pair resolved, the authority held, and
        // nothing is queued.
        return 0;
    }
    match crate::sched::send_signal_info(target.slot(), sig as u8, info) {
        crate::sched::Sent::NoTask => err::ESRCH,
        crate::sched::Sent::QueueFull => err::EAGAIN,
        crate::sched::Sent::Taken => 0,
    }
}

/// `rt_sigsuspend(mask, sigsetsize)` — swap the signal mask and wait for
/// a signal the new mask lets through.
///
/// The wait is `block_until_nanos`'s: a signal that would run a
/// handler ends it as `Interrupted`, without consuming the signal, so
/// the gate delivers the handler on the way out of this very call —
/// which is the man page's contract, that the handler runs *before* the
/// EINTR the call answers with. The old mask goes back either way, as
/// the mask a handler's `rt_sigreturn` restores is the frame's own copy.
pub fn handle_rt_sigsuspend(args: [usize; ARG_COUNT], from_user: bool) -> isize {
    let (mask_ptr, sigsetsize) = (args[0], args[1]);
    if sigsetsize != 8 {
        return err::EINVAL;
    }
    if mask_ptr == 0 || !buffer_ok(mask_ptr, 8, false, from_user) {
        return err::EFAULT;
    }
    let wanted =
        crate::sched::signal::from_wire(unsafe { (mask_ptr as *const u64).read_unaligned() });
    // The two the kernel keeps for itself cannot be waited *in* either.
    let reserved = crate::sched::signal::bit(crate::sched::signal::SIGKILL)
        | crate::sched::signal::bit(crate::sched::signal::SIGSTOP);
    crate::sched::set_temporary_blocked(wanted & !reserved);

    let answer = crate::sched::block_until_nanos(|| false, u64::MAX);
    // On the interrupt path leave the temporary mask for the syscall gate:
    // its signal delivery needs the signal unblocked to build the handler
    // frame, and restores the saved mask for the handler's entry and return.
    if !matches!(answer, WaitEnd::Interrupted) {
        crate::sched::restore_temporary_blocked();
    }
    match answer {
        WaitEnd::Interrupted => err::EINTR,
        _ => err::EINTR,
    }
}

/// `pause()` — wait for a signal that would run a handler. The only way
/// out is one: `block_until_nanos`'s condition never holds and its
/// clock never runs out, so the `Interrupted` the waiter ends on is the
/// signal's own arrival, and the EINTR the call answers with is the one
/// the man page says a caught signal turns into.
pub fn handle_pause() -> isize {
    loop {
        match crate::sched::block_until_nanos(|| false, u64::MAX) {
            WaitEnd::Interrupted => return err::EINTR,
            _ => continue,
        }
    }
}
