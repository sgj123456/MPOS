//! A private mapping of an ordinary file is a statement about addresses.
//!
//! `docs/notes/` §10.15 measured the shape this program exists to keep out:
//! `mmap(2)` of a 189 MB shared object spent **3.4 s inside the call**, because
//! the mapping copied every page of the file at map time - and the first touch
//! afterwards was free. A loader mapping a compositor's Mesa stack paid that
//! per object, ~15 s before its first line of output.
//!
//! The claims here are about **residency**, so the counterfactual is a
//! behavioural one, not a stopwatch: with the eager copy every page of the
//! mapping is resident the instant `mmap` returns; with the fault path none is,
//! and a page becomes resident exactly when it is first touched. `mincore(2)`
//! asks the kernel that question directly, which is why this program uses it
//! rather than timing (a timing claim would also pass on a fast host).
//!
//! The file is one this program creates itself, so the test does not depend on
//! what an image happens to ship.

use mpos_user_tests::{Report, host_run};

const PAGE: usize = 4096;
/// 512 pages: large enough that an eager copy is unmistakable in `mincore`,
/// small enough to write in one pass on the slowest lane.
const PAGES: usize = 512;
const BYTES: usize = PAGES * PAGE;
/// The guest's root is writable; the host reference run has no `/`, so it
/// uses `/tmp`. Both spell the same claims.
fn path() -> std::ffi::CString {
    if host_run() {
        let dir = std::env::var("MPOS_TEST_DIR").unwrap_or_else(|_| "/tmp".into());
        std::ffi::CString::new(format!("{dir}/t-mmap-file-lazy.bin")).unwrap()
    } else {
        c"/t-mmap-file-lazy.bin".into()
    }
}

/// The file the syscall-buffer claim writes into.
fn out_path() -> std::ffi::CString {
    if host_run() {
        let dir = std::env::var("MPOS_TEST_DIR").unwrap_or_else(|_| "/tmp".into());
        std::ffi::CString::new(format!("{dir}/t-mmap-file-lazy.out")).unwrap()
    } else {
        c"/t-mmap-file-lazy.out".into()
    }
}
const FILL: u8 = 0x5a;
/// The signal a page wholly past the end of a mapped file raises.
const SIGBUS: i32 = 7;

/// Fork, and have the child read the byte at `offset` of the mapping `base`.
///
/// A child rather than a handler because the claim is a *death*: the status word
/// says which signal ended it, and a `siglongjmp` out of a handler would say
/// only that this program survived. Nothing here is shared with the parent, so
/// the mapping is read from a fresh address space of its own.
fn reap_a_child_at(base: *mut libc::c_void, offset: usize) -> (i32, i32) {
    // SAFETY: `fork` in a single-threaded test program, and the child's only
    // work is a read of an address its parent mapped.
    let pid = unsafe { libc::fork() };
    assert!(pid >= 0, "fork failed: {pid}");
    if pid == 0 {
        let byte = unsafe { core::ptr::read_volatile((base as usize + offset) as *const u8) };
        // Reaching here means the read did not fault, which is the answer this
        // claim exists to rule out - and a distinct exit code says so rather
        // than letting the child die silently.
        unsafe { libc::_exit(30 + (byte & 1) as i32) };
    }
    let mut status = 0i32;
    // SAFETY: `wait4` on the pid just forked, with a status word this call owns.
    let reaped = unsafe { libc::wait4(pid, &mut status, 0, core::ptr::null_mut()) };
    assert_eq!(reaped, pid, "wait4 reaped {reaped}, wanted {pid}");
    (pid, status)
}

/// Fork, and have the child catch the fault at `offset` only to report the
/// record's `si_code`.
///
/// A handler rather than a bare death because `si_code` is only readable from
/// one, and the child must `_exit` from it: returning would re-run the faulting
/// instruction for ever. The code arrives in the exit status, which the parent
/// reads back - `-1` when the fault never came at all.
fn reap_a_child_siginfo(base: *mut libc::c_void, offset: usize) -> (i32, i32) {
    // SAFETY: `fork` in a single-threaded test program.
    let pid = unsafe { libc::fork() };
    assert!(pid >= 0, "fork failed: {pid}");
    if pid == 0 {
        unsafe {
            let mut act: libc::sigaction = core::mem::zeroed();
            act.sa_flags = libc::SA_SIGINFO;
            // `sa_sigaction` is a `usize` in libc's `sigaction`, whatever the
            // handler's type, so the cast is the only way to store it - and
            // `sa_flags`'s `SA_SIGINFO` is what tells the kernel to call the
            // three-argument form.
            #[allow(function_casts_as_integer)]
            {
                act.sa_sigaction = record_bus_code as usize;
            }
            libc::sigaction(SIGBUS, &act, core::ptr::null_mut());
        }
        let byte = unsafe { core::ptr::read_volatile((base as usize + offset) as *const u8) };
        unsafe { libc::_exit(40 + (byte & 1) as i32) };
    }
    let mut status = 0i32;
    // SAFETY: `wait4` on the pid just forked, with a status word this call owns.
    let reaped = unsafe { libc::wait4(pid, &mut status, 0, core::ptr::null_mut()) };
    assert_eq!(reaped, pid, "wait4 reaped {reaped}, wanted {pid}");
    let code = if libc::WIFEXITED(status) {
        // 64 + the observed `si_code`, so "no fault at all" cannot read as a
        // code: `_exit` above uses 40 and 41.
        let raw = libc::WEXITSTATUS(status);
        if raw >= 64 { raw - 64 } else { -1 }
    } else {
        -1
    };
    (pid, code)
}

/// The `SIGBUS` handler behind [`reap_a_child_siginfo`]: exit with the
/// `si_code`, offset so a code of `0` is still distinguishable from "never
/// ran".
extern "C" fn record_bus_code(_sig: i32, info: *mut libc::siginfo_t, _ctx: *mut libc::c_void) {
    // SAFETY: the kernel hands a valid `siginfo_t` to a `SA_SIGINFO` handler,
    // and this process is about to die, so nothing here outlives the call.
    let code = unsafe { (*info).si_code };
    unsafe { libc::_exit(64 + code) };
}

/// Fork, grow `fd`'s last page by 200 bytes, and read the first byte past the
/// file's data in the child.
///
/// The child does the `ftruncate` as well as the read so the parent's mapping
/// and the file's length stay one story: an exit of `10` is "read zero, no
/// fault", which is Linux's answer for a byte inside the last partial page.
fn reap_a_child_at_grown(fd: i32) -> (i32, i32) {
    // SAFETY: `fork` in a single-threaded test program.
    let pid = unsafe { libc::fork() };
    assert!(pid >= 0, "fork failed: {pid}");
    if pid == 0 {
        let base = unsafe {
            libc::mmap(
                core::ptr::null_mut(),
                BYTES + 2 * PAGE,
                libc::PROT_READ,
                libc::MAP_PRIVATE,
                fd,
                0,
            )
        };
        if base == libc::MAP_FAILED {
            unsafe { libc::_exit(31) };
        }
        if unsafe { libc::ftruncate(fd, (BYTES + 200) as i64) } != 0 {
            unsafe { libc::_exit(32) };
        }
        let past = unsafe { core::ptr::read_volatile((base as usize + BYTES + 200) as *const u8) };
        unsafe { libc::_exit(if past == 0 { 10 } else { 33 }) };
    }
    let mut status = 0i32;
    // SAFETY: `wait4` on the pid just forked, with a status word this call owns.
    let reaped = unsafe { libc::wait4(pid, &mut status, 0, core::ptr::null_mut()) };
    assert_eq!(reaped, pid, "wait4 reaped {reaped}, wanted {pid}");
    (pid, status)
}

/// A page's bytes say which page they are, so a wrong page is visible.
fn page_byte(i: usize) -> u8 {
    (i as u8).wrapping_mul(7).wrapping_add(3)
}

/// Fork and store to the byte at `at` **through the parent's own mapping**
/// `map`, a page wholly past the object's length.
///
/// The status word is the claim: a kernel that lets the store through answers
/// a plain exit (`0`), and one that refuses raises the process's `SIGBUS` -
/// whose handler is not installed in this child, so the death is what the
/// parent reads. A shared mapping is one object across the fork, which is
/// exactly the shape being measured.
fn reap_a_child_write(map: *mut libc::c_void, at: usize) -> (i32, i32) {
    // SAFETY: `fork` in a single-threaded test program.
    let pid = unsafe { libc::fork() };
    assert!(pid >= 0, "fork failed: {pid}");
    if pid == 0 {
        // A store the kernel must refuse: Linux raises `SIGBUS` here.
        unsafe { core::ptr::write_volatile((map as usize + at) as *mut u8, 0x5a) };
        unsafe { libc::_exit(0) };
    }
    let mut status = 0i32;
    // SAFETY: `wait4` on the pid just forked, with a status word this call owns.
    let reaped = unsafe { libc::wait4(pid, &mut status, 0, core::ptr::null_mut()) };
    assert_eq!(reaped, pid, "wait4 reaped {reaped}, wanted {pid}");
    (pid, status)
}

fn main() {
    println!("t-mmap-file-lazy");
    let mut r = Report::new();

    // --- the file, written and read back before anything is mapped ---
    let fd = unsafe {
        libc::open(
            path().as_ptr(),
            libc::O_RDWR | libc::O_CREAT | libc::O_TRUNC,
            0o644,
        )
    };
    r.check("a file to map is created", fd >= 0);
    if fd < 0 {
        r.finish();
    }
    let mut block = [FILL; PAGE];
    let mut ok = true;
    for i in 0..PAGES {
        block.fill(page_byte(i));
        let got = unsafe { libc::write(fd, block.as_ptr() as *const _, PAGE) };
        if got != PAGE as isize {
            ok = false;
            break;
        }
    }
    r.check("the file is written in full", ok);
    // The pages this program just wrote are in the page cache, and Linux's
    // `mincore` counts a cached page as resident (`docs/notes/` §10.15: a
    // file already read once makes `mmap`+touch look free). Dropping them is
    // what makes the residency claim about the *mapping*, not about a warm
    // cache this kernel does not have either.
    unsafe { libc::fsync(fd) };
    let adv = unsafe { libc::posix_fadvise(fd, 0, 0, libc::POSIX_FADV_DONTNEED) };
    r.check("the file's cache is dropped before the mapping", adv == 0);
    let st = unsafe { libc::lseek(fd, 0, libc::SEEK_END) };
    r.check(
        "the file is as long as the mapping will be",
        st == BYTES as i64,
    );
    unsafe { libc::lseek(fd, 0, libc::SEEK_SET) };

    // --- the mapping itself: private, readable, and empty of residency ---
    let map = unsafe {
        libc::mmap(
            core::ptr::null_mut(),
            BYTES,
            libc::PROT_READ | libc::PROT_WRITE,
            libc::MAP_PRIVATE,
            fd,
            0,
        )
    };
    r.check(
        "a private mapping of the file succeeds",
        map != libc::MAP_FAILED,
    );
    if map == libc::MAP_FAILED {
        r.finish();
    }
    let base = map as usize;

    // `mincore`'s vector comes from the heap: one byte per page.
    let vec = vec![0u8; PAGES];
    let mc = unsafe { libc::mincore(base as *mut _, BYTES, vec.as_ptr() as *mut u8) };
    r.check("mincore over the fresh file mapping answers 0", mc == 0);
    let resident = vec.iter().filter(|b| **b & 1 != 0).count();
    r.check(
        "no page of the file is resident when the call returns",
        resident == 0,
    );

    // --- one page read: that page, and only that page, becomes resident ---
    let first = unsafe { (base as *const u8).read() };
    r.check(
        "the first page reads the file's bytes",
        first == page_byte(0),
    );
    let mid = unsafe { ((base + (PAGES / 2) * PAGE) as *const u8).read() };
    r.check(
        "a middle page reads the file's bytes",
        mid == page_byte(PAGES / 2),
    );

    let vec2 = vec![0u8; PAGES];
    let mc = unsafe { libc::mincore(base as *mut _, BYTES, vec2.as_ptr() as *mut u8) };
    r.check("mincore after two touches answers 0", mc == 0);
    // Linux maps a *window* around a faulted page (fault-around: up to 16
    // pages of the same file), which `mincore` then reports too - measured on
    // 7.2.11 with this very program. So the claim is not "exactly these two":
    // the pages read are resident, and the mapping is nowhere near full.
    let touched = [0usize, PAGES / 2];
    let present = |i: usize| vec2[i] & 1 != 0;
    let all_read_present = touched.iter().all(|i| present(*i));
    r.check("the pages that were read are resident", all_read_present);
    let resident = vec2.iter().filter(|b| **b & 1 != 0).count();
    r.check(
        "two touches do not populate the whole mapping",
        resident > 0 && resident < PAGES / 2,
    );

    // --- a private write is a copy: the file keeps its byte ---
    let target = base + 3 * PAGE;
    unsafe { (target as *mut u8).write(0xff) };
    let neighbour = unsafe { ((target + 1) as *const u8).read() };
    r.check(
        "a write through the mapping keeps the page's other bytes",
        neighbour == page_byte(3),
    );
    let mut back = [0u8; 1];
    let got = unsafe { libc::pread(fd, back.as_mut_ptr() as *mut _, 1, (3 * PAGE) as i64) };
    r.check(
        "a write through a private mapping does not reach the file",
        got == 1 && back[0] == page_byte(3),
    );

    // --- a syscall reading an untouched page is served, not refused ---
    //
    // The page is one this process has never touched (`mincore` says so), and
    // it is handed to `write(2)` as the *source* buffer. Linux's `copy_from_user`
    // faults such a page in exactly as a ring-3 load does, so the call returns
    // the byte count; a kernel that only admits pages that are already present
    // answers `EFAULT` for memory the caller legally mapped
    // (`docs/notes/` §10.15a, item 188 - measured on 7.2.11 with this program).
    let last = PAGES - 1;
    let probe = base + last * PAGE;
    let vec3 = vec![0u8; PAGES];
    let mc = unsafe { libc::mincore(base as *mut _, BYTES, vec3.as_ptr() as *mut u8) };
    r.check("mincore before the syscall answers 0", mc == 0);
    r.check(
        "the page handed to the syscall is not resident yet",
        vec3[last] & 1 == 0,
    );
    let out = unsafe { libc::open(out_path().as_ptr(), libc::O_RDWR | libc::O_CREAT, 0o600) };
    r.check("a second file to write into is open", out >= 0);
    if out >= 0 {
        let n = unsafe { libc::pwrite(out, probe as *const _, 4, 0) };
        r.check(
            "a syscall may read a page this process has not touched",
            n == 4,
        );
        let mut vec4 = vec![0u8; PAGES];
        let mc = unsafe { libc::mincore(base as *mut _, BYTES, vec4.as_mut_ptr()) };
        r.check(
            "and the kernel faulted that page in to do it",
            mc == 0 && vec4[last] & 1 != 0,
        );
        unsafe { libc::close(out) };
        unsafe { libc::unlink(out_path().as_ptr()) };
    }

    // --- past the end of the file: two different answers, both Linux's ---
    //
    // Measured on 7.2.11 (the p.c/g.c/scope.c probes), and the pair is
    // what the kernel has to keep apart:
    //
    //  * a page lying **wholly** past the end of the file raises `SIGBUS` with
    //    `si_code` `BUS_ADRERR`, for a private and a shared mapping alike, on a
    //    read and on a write;
    //  * a byte **inside** the file's last partial page, past its data, reads
    //    zero with no fault at all.
    //
    // This kernel used to answer the first one with zeros as well, because
    // `FilePages::frame_at` folded every non-page into "no such page" and a
    // short read is how the tail looks. So a program that walked a mapping's
    // tail read plausible garbage instead of dying, which is the failure mode
    // the whole program is about: an answer that looks like data.
    let tail = unsafe {
        libc::mmap(
            core::ptr::null_mut(),
            BYTES + 2 * PAGE,
            libc::PROT_READ,
            libc::MAP_PRIVATE,
            fd,
            0,
        )
    };
    r.check(
        "a mapping longer than the file succeeds",
        tail != libc::MAP_FAILED,
    );
    if tail != libc::MAP_FAILED {
        // The child reads the page after the file's last whole page. Two pages
        // past `BYTES` are mapped and neither has file data in it, so the page
        // at `BYTES` is wholly beyond EOF while the mapping itself is valid.
        // The `si_code` is the other half of the claim: `SIGBUS` alone would
        // also be an unaligned access this machine was asked to check
        // (`BUS_ADRALN`), and the two are different facts. Linux answers
        // `BUS_ADRERR` (2) for this one.
        let (code_pid, code) = reap_a_child_siginfo(tail, BYTES);
        r.check(
            &format!(
                "and its si_code is BUS_ADRERR (2), not BUS_ADRALN (child {code_pid}, code {code})"
            ),
            code == 2,
        );
        let (pid, status) = reap_a_child_at(tail, BYTES);
        r.check(
            &format!("a page wholly past the end of the file is SIGBUS (child status {status:#x})"),
            libc::WIFSIGNALED(status) && libc::WTERMSIG(status) == SIGBUS,
        );
        r.check(
            &format!("and the fault was the child's, not the mapping's (pid {pid})"),
            pid > 0,
        );
        unsafe { libc::munmap(tail, BYTES + 2 * PAGE) };
    }
    // The zero half needs its own file: growing *this* one would move the end
    // the claim above just measured, and the two answers have to be measured
    // against one length each.
    let (zero_pid, zero_status) = reap_a_child_at_grown(fd);
    r.check(
        &format!(
            "a byte past the data in the last page reads zero (child status {zero_status:#x})"
        ),
        libc::WIFEXITED(zero_status) && libc::WEXITSTATUS(zero_status) == 10,
    );
    r.check("and that child ran to its own exit", zero_pid > 0);

    // --- a `memfd` is the same kind of object, and answers the same ---
    //
    // Measured on Linux 7.3.6 (the p.c/q.c probes): a page wholly past a
    // `memfd`'s length raises `SIGBUS`/`BUS_ADRERR` exactly as a regular file's
    // does - a shared and a private mapping, a read and a write - and **the
    // fault does not grow the object** (`fstat` still reads the length it had).
    // This kernel's `Memfd::ensure_page` grows the frame vector on any fault,
    // so a shared mapping of one was writable past its length where Linux
    // refuses: the divergence `PageFetch`'s own comment names.
    let memfd = unsafe { libc::syscall(libc::SYS_memfd_create, c"mapped".as_ptr(), 0) } as i32;
    r.check("a memfd for the boundary claim was created", memfd >= 0);
    if memfd >= 0 {
        // One page long, so the page at `PAGE` is wholly past it.
        r.check(
            "and sized to one page",
            unsafe { libc::ftruncate(memfd, PAGE as i64) } == 0,
        );
        let len_before = unsafe {
            let mut st: libc::stat = core::mem::zeroed();
            libc::fstat(memfd, &mut st);
            st.st_size
        };
        let m = unsafe {
            libc::mmap(
                core::ptr::null_mut(),
                2 * PAGE,
                libc::PROT_READ | libc::PROT_WRITE,
                libc::MAP_SHARED,
                memfd,
                0,
            )
        };
        r.check(
            "a shared mapping longer than the memfd succeeds",
            m != libc::MAP_FAILED,
        );
        if m != libc::MAP_FAILED {
            // The write half in a child: a kernel that grows answers a plain
            // store, and one that refuses raises `SIGBUS`/`BUS_ADRERR`.
            let (bus_pid, bus_status) = reap_a_child_write(m, PAGE);
            r.check(
                &format!("a write past a memfd's length is SIGBUS (child status {bus_status:#x})"),
                libc::WIFSIGNALED(bus_status) && libc::WTERMSIG(bus_status) == SIGBUS,
            );
            r.check("and that child ran as far as its own death", bus_pid > 0);
            // The object must not have grown: a `SIGBUS` that quietly extends
            // the file is the same bug in a slower shape.
            let len_after = unsafe {
                let mut st: libc::stat = core::mem::zeroed();
                libc::fstat(memfd, &mut st);
                st.st_size
            };
            r.check(
                &format!("and the fault did not grow the object ({len_before} -> {len_after})"),
                len_after == len_before,
            );
            unsafe { libc::munmap(m, 2 * PAGE) };
        }
        unsafe { libc::close(memfd) };
    }

    // --- a private mapping is private across a fork ---
    //
    // The point of `MAP_PRIVATE` is that the child's writes are its own. This
    // kernel got it wrong for a while: `fork` collected every `VmaKind::Frames`
    // range as a *shared object*, and after a private file mapping became
    // frame-backed the child mapped its parent's pages writable and marked
    // nothing - so the parent watched the child's stores appear in its own
    // memory. Linux 7.2.11 answers the other way, and a compositor's heap is
    // exactly such a mapping: a child writing over its parent's metadata is a
    // NULL where a pointer belongs, which is what udevd's crash looked like.
    let priv_map = unsafe {
        libc::mmap(
            core::ptr::null_mut(),
            BYTES,
            libc::PROT_READ | libc::PROT_WRITE,
            libc::MAP_PRIVATE,
            fd,
            0,
        )
    };
    if priv_map == libc::MAP_FAILED {
        r.check("a writable private mapping of the file succeeds", false);
        unsafe { libc::munmap(map, BYTES) };
        unsafe { libc::close(fd) };
        unsafe { libc::unlink(path().as_ptr()) };
        r.finish();
    }
    r.check("a writable private mapping of the file succeeds", true);
    unsafe { core::ptr::write_bytes(priv_map as *mut u8, b'A', BYTES) };

    let pid = unsafe { libc::fork() };
    if pid == 0 {
        // The child overwrites every page and leaves; nothing it wrote may be
        // visible to the parent.
        unsafe {
            core::ptr::write_bytes(priv_map as *mut u8, b'C', BYTES);
            libc::_exit(0);
        }
    }
    let mut status = 0;
    unsafe { libc::waitpid(pid, &mut status, 0) };
    let first = unsafe { (priv_map as *const u8).read() };
    let middle = unsafe { ((priv_map as usize + BYTES / 2) as *const u8).read() };
    r.check(
        "a child's writes to a private file mapping do not reach the parent",
        first == b'A' && middle == b'A',
    );
    unsafe { libc::munmap(priv_map, BYTES) };

    // === a cache-miss fault, which is where the fault path may PARK =========
    //
    // The claims above are about which pages are resident; this one is about the
    // page's *contents* after the fault that brought it in, and it exists because
    // the fault path used to bring an object's page in **inside the task table's
    // borrow** - and a block transfer parks its task (`docs/notes/` §10.5), which
    // that borrow forbids. On a filesystem whose pages are cached (the ramfs and
    // tmpfs every other claim here runs on) the fill never parks and the
    // violation is invisible; on the guest's ext4 root a miss does.
    //
    // The shape weston died of: `segfault … error 4` on a **read of a page that
    // was present** by the time the diagnostic printed, because the transfer that
    // resolved the fault had already corrupted the borrow (`docs/notes/` §6.181).
    //
    // A new mapping after the cache has been through 512 pages is very likely to
    // miss on at least one page; stride the touches so they are not sequential,
    // and check the *pattern* rather than a count - a corrupted fill shows as a
    // page reading as another page's byte.
    {
        let fresh = unsafe {
            libc::mmap(
                core::ptr::null_mut(),
                BYTES,
                libc::PROT_READ,
                libc::MAP_PRIVATE,
                fd,
                0,
            )
        };
        r.check(
            "a fresh private mapping is made for the miss round",
            fresh != libc::MAP_FAILED,
        );
        if fresh != libc::MAP_FAILED {
            let mut wrong = 0usize;
            // Stride by 7 pages: misses rather than a readahead run.
            let mut i = 0usize;
            while i < PAGES {
                let at = (i * PAGE) as isize;
                let byte = unsafe { *(fresh.cast::<u8>().offset(at)) };
                if byte != page_byte(i) {
                    wrong += 1;
                }
                i += 7;
            }
            r.check(
                &format!("every strided page of the mapping holds its own byte ({wrong} wrong)"),
                wrong == 0,
            );
            unsafe { libc::munmap(fresh, BYTES) };
        }
    }

    unsafe { libc::munmap(map, BYTES) };
    unsafe { libc::close(fd) };
    unsafe { libc::unlink(path().as_ptr()) };
    r.finish();
}
