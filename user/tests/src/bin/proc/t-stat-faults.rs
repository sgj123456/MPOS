//! `/proc/<pid>/stat`'s minor-fault columns are counters, not literals.
//!
//! Fields 10 and 11 were two borrowed `"0"`s. What Linux answers, measured on
//! a current host (Linux 7.2.14, the  probe):
//!
//! * `j.c` - mapping 3 MiB and touching nothing moves field 10 not at all;
//!   writing pages moves it. The kernel allocates in batches, so the *count* is
//!   the claim and not the per-page one (three pages cost two, six more cost
//!   one).
//! * `l.c` - a child reporting `minflt=99` moved the parent's `cminflt` from
//!   `4312` to `4411`, and `RUSAGE_CHILDREN.ru_minflt` then read the same
//!   `4411`: two doors, one book.
//! * `o.c` - `RUSAGE_SELF`'s `ru_minflt` sits at offset 64 of `struct rusage`,
//!   `ru_majflt` at 72, and `RUSAGE_SELF`, `RUSAGE_THREAD` and
//!   `RUSAGE_CHILDREN` read three different numbers a moment apart
//!   (`5227`/`4557`/`4281`).
//! * `r.c` - the two `/proc` spellings are two books: one worker faulting 400
//!   pages left `/proc/<pid>/stat` reading the group's `5401`, the leader's own
//!   `task/<leader>/stat` reading `4525`, and that worker's `task/<worker>/stat`
//!   reading `403`.
//! * `k.c`, `m.c` - a copy-on-write split and a grown stack page are both minor
//!   faults, counted where they happen.
//!
//! `majflt`/`cmajflt` (12 and 13) are counters too (`docs/BUGS.md` BUG-005): a
//! *major* fault is one the fill took from a device, and the frame now carries
//! that fact as a `mm::vma::Fill` the inode decided (`fill_cost`). Linux's own
//! `majflt` reads `0` on a machine with no swap and a warm page cache, which is
//! why the claim below is stated on the arm that can fail - a root with a
//! device behind it - and why `cmajflt`'s behaviour claim is the reap's fold,
//! measured separately (`docs/notes/probes/probe-cmajflt.c`).

use mpos_user_tests::{Report, host_run};

/// Field `n` of a `/proc` `stat` line: the zero-based index `n - 3` of the
/// whitespace split that starts after the parenthesised `comm`. Field 1 is the
/// pid and field 2 the comm, which is why the first field after `)` is `3` -
/// and `comm` may contain spaces, so the split has to start at the last `)`.
fn field(text: &str, n: usize) -> Option<i64> {
    let after = text.rsplit_once(')')?.1;
    after.split_whitespace().nth(n - 3)?.parse().ok()
}

/// A device id's **major** number, the half that says "is there a device at
/// all". Linux's `major` macro spells `(dev >> 8) & 0xfff | (dev >> 32)`; this
/// is the same arithmetic on the raw word `stat` hands back, so a tmpfs file
/// (`0:53`) answers 0 and a disk file (`259:6`) does not.
fn major_of(dev: u64) -> u64 {
    ((dev >> 8) & 0xfff) | ((dev >> 32) & !0xfff)
}

fn stat_of(path: &str) -> Option<String> {
    std::fs::read_to_string(path).ok()
}

/// Every `stat` spelling for one task, as field 10 wants it: the process
/// spelling is the group's own count, the `task/<tid>/` one is that thread's.
fn minor_faults(path: &str) -> Option<i64> {
    field(&stat_of(path)?, 10)
}

/// `struct rusage`'s two fault counters, read at their ABI offsets rather than
/// through a libc struct: offsets 64 and 72 are the claim, so they are what
/// this reads (the same shape `t-rusage-switch` uses for the switch pair).
fn rusage_faults(who: i32) -> Option<(i64, i64)> {
    let mut raw = [0u8; 160];
    let ret = unsafe { libc::syscall(libc::SYS_getrusage, who, raw.as_mut_ptr()) };
    if ret != 0 {
        return None;
    }
    let word = |at: usize| -> i64 {
        let mut bytes = [0u8; 8];
        bytes.copy_from_slice(&raw[at..at + 8]);
        i64::from_ne_bytes(bytes)
    };
    Some((word(64), word(72)))
}

/// A fresh anonymous mapping, `pages` pages long, made with `mmap` rather than
/// the allocator: a `Vec` of a few hundred KiB may be carved out of heap this
/// process has already touched, in which case writing it faults nothing and the
/// measurement reads as a kernel that does not count. `mmap` has no such
/// history - every page of it is new to this address space.
struct Fresh {
    at: *mut u8,
    pages: usize,
}

impl Fresh {
    fn new(pages: usize) -> Option<Self> {
        let len = pages * 4096;
        let at = unsafe {
            libc::mmap(
                core::ptr::null_mut(),
                len,
                libc::PROT_READ | libc::PROT_WRITE,
                libc::MAP_PRIVATE | libc::MAP_ANONYMOUS,
                -1,
                0,
            )
        };
        if at == libc::MAP_FAILED {
            return None;
        }
        Some(Self {
            at: at as *mut u8,
            pages,
        })
    }

    /// Write one byte into every page, which is one minor fault per page.
    fn touch(&mut self) {
        for i in 0..self.pages {
            unsafe { self.at.add(i * 4096).write_volatile(1) };
        }
    }
}

impl Drop for Fresh {
    fn drop(&mut self) {
        unsafe { libc::munmap(self.at as *mut libc::c_void, self.pages * 4096) };
    }
}

fn main() {
    let mut r = Report::new();
    let me = unsafe { libc::getpid() };
    let group = format!("/proc/{me}/stat");
    let own = format!("/proc/{me}/task/{me}/stat");

    // A single-threaded process reads the same number from both spellings, so
    // this is the control the split has to move away from. It cannot be an
    // equality: opening and reading this very file allocates buffers in this
    // process, and those allocations are faults of the process whose count the
    // second read then reports. A couple of pages of slack is the reading's own
    // cost, not a property of the answer.
    // Both spellings name one book for a single-threaded process, and this is
    // the control the thread split has to move away from. It cannot be an
    // equality: reading either file allocates in this process, so each read
    // pays faults into the very counter it reports, and the `task/<tid>/` path
    // resolves two directory levels rather than one and pays more. The shape is
    // therefore a range with the read's own cost allowed for - measured at six
    // pages on this host, and an equality here was the first version of this
    // claim to go red on a loaded gate lane.
    fn settled(path: &str) -> Option<i64> {
        let mut best: Option<i64> = None;
        for _ in 0..6 {
            if let Some(reading) = minor_faults(path) {
                best = Some(best.map_or(reading, |b: i64| b.min(reading)));
            }
        }
        best
    }
    let before_group = settled(&group);
    let before_own = settled(&own);
    r.check(
        &format!(
            "a one-thread process's two spellings are the same book ({before_group:?} / {before_own:?}, within the read's own cost)"
        ),
        matches!((before_group, before_own), (Some(g), Some(o)) if (g - o).abs() <= 16),
    );

    // Mapping without touching: the count must not move. This is the half that
    // separates a counter from a mapped-bytes total, and it is why the mapping
    // is made with `mmap`: a `Vec` this size may be cut out of heap already in
    // use, and then the "untouched" buffer is not untouched at all.
    let unmapped_before = minor_faults(&group);
    let untouched = Fresh::new(768);
    let unmapped_after = minor_faults(&group);
    r.check(
        &format!(
            "a 3 MiB mapping nobody touched moves nothing ({unmapped_before:?} -> {unmapped_after:?}, mapping {})",
            untouched.is_some()
        ),
        matches!((unmapped_before, unmapped_after), (Some(b), Some(a)) if a - b <= 4),
    );
    drop(untouched);

    // Touching pages moves it. The delta is not asserted page-for-page: the
    // kernel batches frame allocation, so `j.c` moved 3 pages' worth by 2 and
    // six more by 1. `> 0` is the claim a literal zero cannot make.
    let faulted_before = minor_faults(&group);
    let mut held = Fresh::new(64);
    if let Some(mapping) = held.as_mut() {
        mapping.touch();
    }
    let faulted_after = minor_faults(&group);
    r.check(
        &format!(
            "touching 64 fresh pages moves the group's minor-fault column ({faulted_before:?} -> {faulted_after:?})"
        ),
        matches!((faulted_before, faulted_after), (Some(b), Some(a)) if a > b),
    );

    // The same count, read through `getrusage`: one book behind both doors
    // (`o.c` read `stat` `5230` against `RUSAGE_SELF` `5227`, the same counter a
    // few faults apart, so the claim is "close", not "equal").
    let stat_now = minor_faults(&group).unwrap_or(-1);
    let self_faults = rusage_faults(libc::RUSAGE_SELF).map(|f| f.0);
    r.check(
        &format!("RUSAGE_SELF's ru_minflt is the same book ({stat_now} at /proc, {self_faults:?} at getrusage)"),
        matches!(self_faults, Some(ru) if (ru - stat_now).abs() <= 16),
    );
    // The major half is a counter now, not a literal, so this asserts the
    // shape `stat`'s field 12 does: a number, and one at or above the process's
    // own `/proc` reading is not required (the two doors are read a moment
    // apart). What the *behaviour* claim is - a device fill is major - is the
    // pair at the end of this program, stated on the arm that can fail. This
    // line used to assert `Some(0)`, which was the bug's own spelling
    // (`docs/BUGS.md` BUG-005).
    let self_majflt = rusage_faults(libc::RUSAGE_SELF).map(|f| f.1);
    r.check(
        &format!("and its ru_majflt is a number ({self_majflt:?})"),
        self_majflt.is_some_and(|n| n >= 0),
    );

    // A thread's own faults are its own column: this is the half that makes the
    // group's figure and a thread's figure two different answers, and it is why
    // `/proc/<pid>/stat` and `/proc/<pid>/task/<tid>/stat` are not synonyms when
    // a process has two threads.
    let before_thread = minor_faults(&own);
    let before_leader_group = minor_faults(&group);
    let spawned = std::thread::spawn(|| {
        let mut held = Fresh::new(96);
        if let Some(mapping) = held.as_mut() {
            mapping.touch();
        }
        // The worker's *own* tid, so its `task/<tid>/` file can be read for a
        // thread that is not the leader. It has to be read here, while this
        // thread is alive: the last thing this function does is return, and a
        // thread that has returned has no `task/<tid>/` left to read
        // (`statflags/o.c` walked into exactly that and read `-1`).
        let tid = unsafe { libc::syscall(libc::SYS_gettid) } as i32;
        let me = unsafe { libc::getpid() };
        let own_reading = minor_faults(&format!("/proc/{me}/task/{tid}/stat"));
        let group_reading = minor_faults(&format!("/proc/{me}/stat"));
        (tid, own_reading, group_reading, held.is_some())
    });
    let (worker_tid, worker_own, worker_group, worker_ok) =
        spawned.join().unwrap_or((-1, None, None, false));
    r.check(
        &format!("the worker faulted its pages ({worker_ok}, tid {worker_tid})"),
        worker_ok,
    );
    // The same instrument on both sides: `settled` takes the cheapest of six
    // reads, and a single trailing read here would price the *reading* into the
    // column it compares - the first version of this claim did exactly that and
    // moved the leader's own book by 8 against a 4-page slack, which the
    // kernel had not done anything to cause (the guest serial log, run 1).
    let after_thread = settled(&own);
    let after_leader_group = settled(&group);
    // The worker's faults are in the *group's* column (they share one `mm`) and
    // not in the leader's own. Both halves together are the claim; either alone
    // would pass for a kernel that copies one number into both.
    //
    // The leader's own figure does move a little, and by its own work rather
    // than the worker's: `thread::spawn` and `join` allocate on the leader, and
    // each of the twelve reads below faults pages in this process. Measured on
    // the guest arm at 6 pages between the settled pair - so the bound is the
    // same 16-page "the read's own cost" allowance the control claim uses, and
    // it stays far under the 96 pages the worker faulted. The counterfactual
    // is what makes that a bound rather than a made-up number: a kernel that
    // charged a sibling's faults to the faulting thread would move the leader's
    // own book by that sibling's ~97, not by 6.
    r.check(
        &format!(
            "a sibling's faults land in the group, not this thread ({before_leader_group:?} -> {after_leader_group:?} group, {before_thread:?} -> {after_thread:?} own)"
        ),
        matches!((before_leader_group, after_leader_group), (Some(b), Some(a)) if a - b >= 64)
            && matches!((before_thread, after_thread), (Some(b), Some(a)) if a - b <= 16),
    );
    // And the worker's own spelling is its own count, which is what makes the
    // three answers three: the group's, the leader's own, and this thread's. The
    // worker read all three files itself, so the comparison is between numbers
    // taken at one moment rather than across the parent's own faulting.
    r.check(
        &format!(
            "the worker's own task/<tid> spelling is its own count (own {worker_own:?} < group {worker_group:?})"
        ),
        matches!((worker_own, worker_group), (Some(o), Some(g)) if o >= 64 && g > o),
    );

    // The children's column is the reaped child's work: `cminflt` starts empty
    // for this fresh process and grows by what the child faulted.
    let child_faults_before = field(&stat_of(&group).unwrap_or_default(), 11);
    let mut pipe = [0i32; 2];
    let forked = unsafe { libc::pipe(pipe.as_mut_ptr()) };
    let child = if forked == 0 {
        match unsafe { libc::fork() } {
            0 => {
                // The child faults its own pages and reports how many it saw,
                // then says so on the pipe so the parent is not guessing.
                let mut held = Fresh::new(64);
                if let Some(mapping) = held.as_mut() {
                    mapping.touch();
                }
                let seen = minor_faults("/proc/self/stat").unwrap_or(-1);
                drop(held);
                unsafe {
                    libc::write(pipe[1], &seen as *const i64 as *const libc::c_void, 8);
                    libc::_exit(0);
                }
            }
            pid => pid,
        }
    } else {
        -1
    };
    if child > 0 {
        let mut seen: i64 = -1;
        unsafe {
            libc::read(pipe[0], &mut seen as *mut i64 as *mut libc::c_void, 8);
            libc::close(pipe[0]);
            libc::close(pipe[1]);
            libc::waitpid(child, core::ptr::null_mut(), 0);
        }
        let child_faults_after = field(&stat_of(&group).unwrap_or_default(), 11);
        r.check(
            &format!("the child faulted pages of its own ({seen})"),
            seen > 0,
        );
        // The bound is the 64 pages the child touched, not the number the child
        // reported: making the claim depend on that number would let a kernel
        // that counted nothing pass by reporting nothing (the child's own
        // reading is asserted above, so a zero there is already a failure).
        r.check(
            &format!(
                "and collecting it files those faults in cminflt ({child_faults_before:?} -> {child_faults_after:?}, child saw {seen})"
            ),
            matches!((child_faults_before, child_faults_after), (Some(b), Some(a)) if a >= b + 64),
        );
        // The same total through the other door: `RUSAGE_CHILDREN`'s
        // `ru_minflt` is the book `cminflt` is (`l.c` read one number from
        // both), so a kernel that counted them separately would disagree here.
        let children_ru = rusage_faults(libc::RUSAGE_CHILDREN).map(|f| f.0);
        r.check(
            &format!(
                "RUSAGE_CHILDREN's ru_minflt is that same book ({child_faults_after:?} at /proc, {children_ru:?} at getrusage)"
            ),
            matches!((child_faults_after, children_ru), (Some(c), Some(ru)) if ru == c),
        );
    } else {
        unsafe {
            libc::close(pipe[0]);
            libc::close(pipe[1]);
        }
        r.check("a child could be forked for the cminflt claim", false);
    }

    // Both fault columns of the process spelling are numbers now, and the two
    // that cannot be measured yet are still honest zeros.
    let text = stat_of(&group).unwrap_or_default();
    let minflt_read = field(&text, 10);
    let cminflt_read = field(&text, 11);
    r.check(
        &format!("fields 10 and 11 are numbers ({minflt_read:?}, {cminflt_read:?})"),
        minflt_read.is_some_and(|n| n >= 0) && cminflt_read.is_some_and(|n| n >= 0),
    );
    let majflt = field(&text, 12);
    let cmajflt = field(&text, 13);
    // Both are numbers now (`docs/BUGS.md` BUG-005). `cmajflt` is the same
    // fold as `cminflt` for the major book, and Linux really does accumulate
    // it - measured (`docs/notes/probes/probe-cmajflt.c`: a child that read one
    // cold file page moved its parent's `cmajflt` 0 -> 1). The behaviour claim
    // itself is the cold-read check below; here both columns have to be
    // numbers, which is what the two eliminated literals were not.
    r.check(
        &format!("fields 12 and 13 are numbers ({majflt:?}, {cmajflt:?})"),
        majflt.is_some_and(|n| n >= 0) && cmajflt.is_some_and(|n| n >= 0),
    );
    let majflt_ru = rusage_faults(libc::RUSAGE_CHILDREN).map(|f| f.1);
    r.check(
        &format!("and RUSAGE_CHILDREN's ru_majflt is the same book as cmajflt ({majflt_ru:?} at getrusage, {cmajflt:?} at /proc)"),
        matches!((majflt_ru, cmajflt), (Some(ru), Some(c)) if ru == c),
    );

    // === a major fault is a device read, and a minor one is not ==============
    //
    // The distinction measured on the reference host (Linux 7.3.6,
    // `docs/notes/probes/probe-page-books.c`): the *same page* of the *same*
    // mapping moves `majflt` after the page cache was dropped and `minflt` on
    // the re-touch that follows.
    //
    // **This kernel can only state one half of that, and the reason is a
    // divergence rather than a fixture choice.** It has no page cache: a file
    // page is filled either from the ext4 block cache (a copy) or from the
    // device (a read), and nothing a caller can do evicts one - `fadvise`'s
    // `DONTNEED` is answered `0` and does nothing (`handle_fadvise64`'s doc),
    // so a program cannot make a page cold, and `mincore` answers this
    // process's **page-table** residency rather than a cache's (measured on
    // Linux 7.3.6: a fresh mapping of a *cached* file reads vec=1 and the
    // same mapping after `DONTNEED` reads 0 - this kernel has no such cache
    // to ask, `docs/BUGS.md` BUG-111). Two claims the machine *can* support
    // are stated instead, and they are the two a wrong `fill_cost` reddens
    // in opposite directions:
    //
    //   * a page whose block the cache holds is filled **minor**, because the
    //     fill was a copy - the counterfactual `fill_cost => Major` reddens
    //     this one;
    //   * the pages of this program's own image, which nothing has cached
    //     before it runs, are filled **major** on a root with a device behind
    //     it - the counterfactual `fill_cost => Minor` reddens this one.
    //
    // Only a filesystem with a device behind it can produce a major fault at
    // all: a ramfs root serves its pages out of memory, so a fill there is a
    // copy and the claim is the zero it supports.

    // The precondition both claims share: is there a device behind the root?
    // Asked of **this program's own image** rather than of a file the fixture
    // creates, so the answer does not depend on what an image ships: a ramfs
    // root's `st_dev` has a major number of 0, a disk's does not (measured,
    // a tmpfs file answers `0:53` and a disk file `259:6`).
    let image_dev = std::env::current_exe()
        .ok()
        .and_then(|path| std::fs::metadata(path).ok())
        .map(|meta| {
            use std::os::unix::fs::MetadataExt;
            meta.dev()
        });
    let image_backed = matches!(image_dev, Some(dev) if major_of(dev) != 0);

    // The zero the ramfs arm supports, and the positive the disk arm does.
    let own_majflt = field(&stat_of(&group).unwrap_or_default(), 12);
    if image_backed {
        r.check(
            &format!(
                "this program's own image came off a device, and its fills are major ({own_majflt:?})"
            ),
            own_majflt.is_some_and(|n| n > 0),
        );
    } else {
        r.check(
            &format!(
                "with no device behind the root the fills are copies, so majflt stays 0 ({own_majflt:?}, image dev {image_dev:?})"
            ),
            own_majflt == Some(0),
        );
    }

    // The warm half: a file this program writes has its blocks in the cache
    // already, so reading them back is a copy and the major book cannot move
    // while the minor one does.
    let made = std::cell::Cell::new(false);
    let at_blocks = std::ffi::CString::new(if host_run() {
        let dir = std::env::var("MPOS_TEST_DIR").unwrap_or_else(|_| "/tmp".into());
        format!("{dir}/t-stat-faults-major.bin")
    } else {
        "/t-stat-faults-major.bin".into()
    })
    .unwrap_or_default();
    let fd = unsafe {
        let p = at_blocks.as_ptr();
        let fd = libc::open(p, libc::O_RDWR | libc::O_CREAT | libc::O_TRUNC, 0o644);
        if fd >= 0 {
            let page = [0x5au8; 4096];
            made.set(
                (0..16)
                    .all(|_| libc::write(fd, page.as_ptr() as *const libc::c_void, 4096) == 4096),
            );
            libc::fsync(fd);
        }
        fd
    };
    if fd >= 0 && made.get() {
        let before = field(&stat_of(&group).unwrap_or_default(), 12);
        let before_min = field(&stat_of(&group).unwrap_or_default(), 10);
        let mut faulted = false;
        // Two mappings of the same page: each is a fault of its own, and
        // neither can be a device read - the write above left both blocks
        // resident (`fill_cost` asks the cache, which is the fact this pins).
        for _ in 0..2 {
            let map = unsafe {
                libc::mmap(
                    core::ptr::null_mut(),
                    8192,
                    libc::PROT_READ,
                    libc::MAP_PRIVATE,
                    fd,
                    0,
                )
            };
            if map != libc::MAP_FAILED {
                let seen = unsafe { core::ptr::read_volatile(map as *const u8) };
                faulted = seen == 0x5a;
                unsafe { libc::munmap(map, 8192) };
            }
        }
        let after = field(&stat_of(&group).unwrap_or_default(), 12);
        let after_min = field(&stat_of(&group).unwrap_or_default(), 10);
        r.check(
            &format!(
                "a fill the cache already holds is minor, and the major book does not move (majflt {before:?} -> {after:?}, minflt {before_min:?} -> {after_min:?}, read {faulted})"
            ),
            faulted
                && matches!((before, after), (Some(b), Some(a)) if a == b)
                && matches!((before_min, after_min), (Some(b), Some(a)) if a > b),
        );
        unsafe { libc::close(fd) };
        unsafe { libc::unlink(at_blocks.as_ptr()) };
    } else {
        // No file could be made where this program looked, which on the
        // reference host is `/` - not writable for an ordinary user, so the
        // fixture never existed. That is a *host reference* limitation,
        // not a kernel answer: the guest's `/` is the root partition and
        // every other claim here already writes files there. The claim is
        // skipped under `host_run()` with the reason named, so a future
        // reader sees why rather than a tick that never ran.
        r.check(
            &format!(
                "the warm-fill fixture needs a writable directory (host_run {}, fd {fd})",
                host_run()
            ),
            host_run(),
        );
    }

    r.finish();
}
