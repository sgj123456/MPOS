//! t-clear-tid-lazy - a clear-tid word in a lazily mapped file page must not
//! make the exiting task read the filesystem under the task-table lock.
//!
//! `set_tid_address(2)` and `clone(2)`'s `CLONE_CHILD_CLEARTID` name a word the
//! kernel zeroes when the thread exits. `Table::write_clear_tid` runs inside
//! `release_exited`, which is inside a `with_table` closure - and for a page
//! nobody has touched it called `populate_in`, whose frame-backed arm asks the
//! mapping's object for the page. A file's object reads the filesystem: a cache
//! miss there parks the task on the device, which a `with_table` closure must
//! never do (`docs/notes/` §6.181), and a hit takes the ext4 cache lock under
//! the task-table lock, the inversion in `docs/notes/` §3.126. The word was
//! checked by `buffer_ok`, which asks whether the mapping *permits* the write -
//! not whether the page is resident.
//!
//! The fix has two halves. The doors that name the word - `set_tid_address`,
//! `clone` and `clone3` - bring the page in with `fault_in`, where the caller is
//! in a syscall and a fault may sleep and may read the file. And the exit writer
//! itself populates only an **anonymous** page; a frame-backed page still absent
//! at the exit is left to the translation-checked store, which refuses instead
//! of faulting in ring 0.
//!
//! # The program
//!
//! The bug needs the address space to outlive the exiting task - a process
//! whose exit is its group's last drops the space before the word is written,
//! and the write is skipped - so each section forks a group: the leader names
//! the word and leaves through `SYS_exit`, the thread door, while a worker
//! thread keeps the space alive (`t-exit-group` measures that shape). The
//! worker waits for the leader's exit, reads the word out of the shared
//! address space, reports it through a pipe and ends the group.
//!
//! # The two filesystems this meets
//!
//! The word's page must be a lazy file page. Where the page is **fetched** is
//! what makes the counterfactual: the first machine's test root is the
//! initramfs (a ramfs), where the object's read is a memory copy and there is
//! no ext4 cache to take, so its pin is the second section's behaviour. The
//! second machine's root is ext4 on virtio-blk, a device whose read **parks**,
//! so the program reads the root device out of `/proc/mounts`, mounts it again,
//! lays the two files, unmounts (dropping that mount's block cache) and mounts
//! again per section. The first read of a data block is then a device read -
//! the one a `with_table` closure may not make.
//!
//! On the kernel before the fix the second machine's first section ends in the
//! scheduler's own panic (`a task switch was asked for inside a with_table
//! closure`), and the first machine's second section reads the word as zero
//! because the exit writer cleared it. With the fix the word is zero in the
//! first section, keeps the file's bytes in the second, and both groups are
//! collected.
//!
//! * **section 1** names the lazily mapped page with `set_tid_address`; the fix
//!   reads the page there, in the syscall, and the exit writes zero.
//! * **section 2** names a `PROT_NONE` reserve - a pointer the caller cannot
//!   write, which the door accepts as Linux accepts it - and the leader replaces
//!   the reserve with the file mapping afterwards. Nothing prefaulted it, so the
//!   exit writer must refuse rather than read the file under the borrow: the
//!   word keeps the file's own bytes. That refusal is the measured divergence;
//!   the machine staying up is the claim.

use mpos_user_tests::{Report, host_run};
use rustix::mount::{MountFlags, UnmountFlags, mount, unmount};
use std::os::fd::AsRawFd;

/// This program's mount point for the root device, and the directory it lays on
/// that filesystem. Both are its own: the fixture's other users in the lane
/// have theirs.
const MNT: &str = "/mnt/cleartidlazy";
const DIR: &str = "/mnt/cleartidlazy/cldir";
/// The two files the sections use, inside [`DIR`].
const NAMES: [&str; 2] = ["word1", "word2"];
/// One page, and the pattern the file carries. Section 2's word keeps the
/// first four bytes of it.
const PAGE: usize = 4096;
const FILL: u8 = 0xab;
/// The code the worker ends the group with, so the parent's wait cannot pass by
/// reporting the leader's own byte.
const CODE: i32 = 23;
/// How long the worker gives the leader's `SYS_exit` to finish before it reads
/// the word. It is a settle, not a claim: the leader leaves immediately after
/// naming the word.
const SETTLE_MS: u64 = 100;

/// Where this boot's test files can live.
enum Surface {
    /// The root is an ext4 filesystem on a block device: mount it again, lay the
    /// files on that mount and remount per section, so every section starts with
    /// an empty block cache. This is the parking-device reading.
    Remountable(String),
    /// The root is memory (the initramfs), where a private file page's read is a
    /// copy and there is nothing to remount. The files live at `/`.
    Memory,
}

fn surface() -> Surface {
    let mounts = std::fs::read_to_string("/proc/mounts").unwrap_or_default();
    for line in mounts.lines() {
        let mut fields = line.split_whitespace();
        let (Some(dev), Some(point), Some(fstype)) = (fields.next(), fields.next(), fields.next())
        else {
            continue;
        };
        if point == "/" && fstype == "ext4" && dev.starts_with("/dev/") {
            return Surface::Remountable(dev.to_string());
        }
    }
    Surface::Memory
}

impl Surface {
    fn path(&self, name: &str) -> String {
        match self {
            Surface::Remountable(_) => format!("{DIR}/{name}"),
            Surface::Memory => format!("/t-clear-tid-lazy-{name}"),
        }
    }

    /// Mount the filesystem the section reads from, with a cold block cache
    /// where a remount is possible.
    fn enter(&self) -> bool {
        match self {
            Surface::Remountable(dev) => {
                let _ = unmount(MNT, UnmountFlags::empty());
                mount(dev.as_str(), MNT, "ext4", MountFlags::empty(), None).is_ok()
            }
            Surface::Memory => true,
        }
    }

    fn leave(&self) {
        if matches!(self, Surface::Remountable(_)) {
            let _ = unmount(MNT, UnmountFlags::empty());
        }
    }

    /// Lay a page of [`FILL`] and force it towards the device. A ramfs has no
    /// fsync to ask, and its bytes are already where a read finds them.
    fn lay(&self, name: &str) -> std::io::Result<()> {
        let path = self.path(name);
        std::fs::write(&path, [FILL; PAGE])?;
        let _ = std::fs::File::open(path)?.sync_all();
        Ok(())
    }
}

/// Run one section and answer `(word the worker read, exit status the parent
/// collected - or -1 when nothing was collected)`.
///
/// `fixed_after_naming` switches the leader's second act: when set, the word is
/// named on a `PROT_NONE` reserve that the leader then replaces with the file
/// mapping; when clear, the word is named on the lazy file mapping itself.
fn run_section(surface: &Surface, name: &str, fixed_after_naming: bool) -> (u32, i32) {
    if !surface.enter() {
        return (0, -1);
    }
    let source = std::fs::File::open(surface.path(name)).expect("the section's file opens");
    let fd_of_file = source.as_raw_fd();
    // The address the word lives at. Section 1 maps the file there; section 2
    // reserves it `PROT_NONE` and the leader replaces the reserve later.
    let map = if fixed_after_naming {
        unsafe {
            libc::mmap(
                std::ptr::null_mut(),
                PAGE,
                libc::PROT_NONE,
                libc::MAP_PRIVATE | libc::MAP_ANONYMOUS,
                -1,
                0,
            )
        }
    } else {
        unsafe {
            libc::mmap(
                std::ptr::null_mut(),
                PAGE,
                libc::PROT_READ | libc::PROT_WRITE,
                libc::MAP_PRIVATE,
                fd_of_file,
                0,
            )
        }
    };
    if map == libc::MAP_FAILED {
        return (0, -1);
    }
    let at = map as usize;

    let mut report = [0i32; 2];
    if unsafe { libc::pipe(report.as_mut_ptr()) } != 0 {
        return (0, -1);
    }
    let pid = unsafe { libc::fork() };
    if pid == 0 {
        // The child: a worker keeps the address space alive while the leader -
        // the group's first thread - leaves through the thread door.
        unsafe { libc::close(report[0]) };
        let out = report[1];
        std::thread::spawn(move || {
            std::thread::sleep(std::time::Duration::from_millis(SETTLE_MS));
            // The leader has left; the word it named is in the space this
            // worker still runs on.
            let word = unsafe { std::ptr::read_volatile(at as *const u32) };
            unsafe { libc::write(out, (&word as *const u32).cast(), 4) };
            unsafe { libc::syscall(libc::SYS_exit_group, CODE as libc::c_long) };
            loop {
                core::hint::spin_loop();
            }
        });
        if fixed_after_naming {
            // Named while the range is not writable: no door can prefault it.
            unsafe { libc::syscall(libc::SYS_set_tid_address, at as libc::c_long) };
            // Now the page the word names becomes a lazy file page.
            unsafe {
                libc::mmap(
                    at as *mut libc::c_void,
                    PAGE,
                    libc::PROT_READ | libc::PROT_WRITE,
                    libc::MAP_PRIVATE | libc::MAP_FIXED,
                    fd_of_file,
                    0,
                );
            }
        } else {
            unsafe { libc::syscall(libc::SYS_set_tid_address, at as libc::c_long) };
        }
        // The thread door: the leader leaves, the worker keeps the group and
        // its address space. The kernel writes the clear-tid word here.
        unsafe { libc::syscall(libc::SYS_exit, 0 as libc::c_long) };
        loop {
            core::hint::spin_loop();
        }
    }
    unsafe { libc::close(report[1]) };
    let mut poll = libc::pollfd {
        fd: report[0],
        events: libc::POLLIN,
        revents: 0,
    };
    let mut word: u32 = 0;
    if unsafe { libc::poll(&mut poll, 1, 10_000) } > 0 {
        unsafe { libc::read(report[0], (&mut word as *mut u32).cast(), 4) };
    }
    unsafe { libc::close(report[0]) };

    let mut status = 0i32;
    let got = unsafe { libc::waitpid(pid, &mut status, 0) };
    let code = if got == pid && libc::WIFEXITED(status) {
        libc::WEXITSTATUS(status)
    } else {
        -1
    };
    unsafe {
        libc::munmap(map, PAGE);
    }
    drop(source);
    surface.leave();
    (word, code)
}

fn main() {
    if host_run() {
        println!("t-clear-tid-lazy: host run, no root filesystem to lay a file on");
        return;
    }
    let mut r = Report::new();

    let surface = surface();
    match &surface {
        Surface::Remountable(dev) => println!("  the root is ext4 on {dev}; sections remount it"),
        Surface::Memory => println!("  the root is memory; the sections use it directly"),
    }
    std::fs::create_dir_all(MNT).ok();
    // Lay both files through one mount; the sections then remount (or not).
    let laid = surface.enter()
        && std::fs::create_dir_all(DIR).is_ok()
        && NAMES.iter().all(|name| surface.lay(name).is_ok());
    surface.leave();
    r.check("the section files are laid and synced", laid);
    if !laid {
        r.finish();
    }

    // Section 1: the word's page is lazy when the leader names it. On a
    // remountable root the read that matters is the first one after the mount.
    let (word, code) = run_section(&surface, NAMES[0], false);
    r.check(
        &format!("a lazily mapped clear-tid word is zero after its thread leaves ({word:#x})"),
        word == 0,
    );
    r.check(
        &format!("the leader's death is collected with the worker's code ({code})"),
        code == CODE,
    );

    // Section 2: the word was named before its page was writable, so no door
    // could prefault it. The exit writer refuses to read the filesystem under
    // the table borrow; the word keeps the file's bytes.
    let (word, code) = run_section(&surface, NAMES[1], true);
    let pattern = u32::from_ne_bytes([FILL; 4]);
    r.check(
        &format!("a word named before its page was writable keeps the file's bytes ({word:#x})"),
        word == pattern,
    );
    r.check(
        &format!("section 2's leader is collected with the worker's code ({code})"),
        code == CODE,
    );

    // Remove the files through the same mount they were made by, so the lane's
    // root is as it was.
    if surface.enter() {
        let _ = std::fs::remove_dir_all(DIR);
        surface.leave();
    }

    r.finish();
}
