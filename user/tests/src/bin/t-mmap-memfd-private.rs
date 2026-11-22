//! A private mapping of a frame-backed object is a copy, not a second name.
//!
//! `MAP_PRIVATE`'s promise is that a write through the mapping never reaches
//! the object it was mapped from. For a file the kernel pages from disk that
//! is a promise about the page cache; for a **frame-backed** object - a
//! `memfd`, a dma-buf, the framebuffer - the pages already exist in memory, so
//! a fault can install the object's own frame and quietly make the private
//! mapping a second *name* for it. Then two things that should share nothing
//! share a page: a write through the private view changes the object, and a
//! write through a shared view changes what the private view reads.
//!
//! Measured in the guest on 2026-11-22, before the fix: `p[0] = 0x66` through
//! the private view, then `s[0] = 0x77` through a shared one, and the private
//! view read `0x77` - the object's page. On real Linux the same program reads
//! the private `0x66`, and `pread` of the object still answers `0x77`. That is
//! a *silent* divergence, which is why it is pinned here rather than left to a
//! crash elsewhere: nothing fails at the call, the bytes simply are not the
//! caller's.
//!
//! The claims compare the two views against each other rather than against a
//! constant the program pre-set, so a kernel that aliases reads one value in
//! both places and a kernel that copies reads two.

use mpos_user_tests::{Report, host_run};

const PAGE: usize = 4096;
const BYTES: usize = 4 * PAGE;
const OBJECT: u8 = 0x11;
const PRIVATE: u8 = 0x66;
const LATER: u8 = 0x77;

/// `memfd_create` is a call this crate's `rustix` wrapper does not spell, so it
/// goes through `libc`'s *per-machine* syscall constant
/// (`user/tests/Cargo.toml` records why that is the allowed shape). The number
/// itself is **not** portable - x86_64 spells it 319 and aarch64 279 - and
/// writing 319 by hand is how this test first failed on the second machine with
/// `FAIL: memfd_create answered a descriptor`, which is the gate doing its job.
fn memfd_create() -> i32 {
    // SAFETY: the kernel is asked for a descriptor; the name is a static
    // NUL-terminated string and the flags are zero.
    unsafe { libc::syscall(libc::SYS_memfd_create, c"probe".as_ptr(), 0) as i32 }
}

/// One byte of a mapping, addressed by page-relative index.
///
/// The raw-pointer form is deliberate: the claims are about what a *mapping*
/// holds, so the reads go through the pointer the kernel handed back rather
/// than through a reference the compiler could assume is stable across the
/// writes underneath it.
unsafe fn peek(p: *const u8, i: usize) -> u8 {
    // SAFETY: the caller passes a mapping it made of at least `i + 1` bytes.
    unsafe { p.add(i).read() }
}

unsafe fn poke(p: *mut u8, i: usize, v: u8) {
    // SAFETY: the caller passes a writable mapping it made of at least `i + 1`
    // bytes.
    unsafe { p.add(i).write(v) }
}

fn pread_one(fd: i32, at: u64) -> u8 {
    let mut b = 0u8;
    // SAFETY: a one-byte buffer in this process, read from `fd`.
    let n = unsafe { libc::pread(fd, (&mut b as *mut u8).cast(), 1, at as libc::off_t) };
    assert_eq!(n, 1, "pread at {at} answered {n}");
    b
}

fn main() {
    let mut r = Report::new();
    if host_run() {
        // The host reference exists to keep the *expectations* honest: the
        // claims are Linux's, and a lane that cannot run them here has nothing
        // to compare the guest against.
    }

    let fd = memfd_create();
    if fd < 0 {
        r.check("memfd_create answered a descriptor", false);
        r.finish();
    }
    // SAFETY: a descriptor this process just made, and a length it accepts.
    let trunc = unsafe { libc::ftruncate(fd, BYTES as libc::off_t) };
    r.check("ftruncate set the object's length", trunc == 0);

    // One shared view, one private view, both of the same pages.
    // SAFETY: `mmap` with a NULL hint and an honest length.
    let shared = unsafe {
        libc::mmap(
            std::ptr::null_mut(),
            BYTES,
            libc::PROT_READ | libc::PROT_WRITE,
            libc::MAP_SHARED,
            fd,
            0,
        )
    };
    // SAFETY: as above.
    let private = unsafe {
        libc::mmap(
            std::ptr::null_mut(),
            BYTES,
            libc::PROT_READ | libc::PROT_WRITE,
            libc::MAP_PRIVATE,
            fd,
            0,
        )
    };
    r.check(
        "a shared and a private mapping of one memfd both exist",
        shared != libc::MAP_FAILED && private != libc::MAP_FAILED,
    );
    if shared == libc::MAP_FAILED || private == libc::MAP_FAILED {
        r.finish();
    }
    let (shared, private) = (shared.cast::<u8>(), private.cast::<u8>());

    // The object's own bytes.
    // SAFETY: both mappings are this process's, and the pages are in range.
    unsafe { shared.write_bytes(OBJECT, BYTES) };
    // SAFETY: as above.
    let seen = unsafe { peek(private, 0) };
    r.check(
        &format!("the private view starts as the object's bytes (0x{seen:02x})"),
        seen == OBJECT,
    );

    // The claim that failed before the fix: a private write must not reach the
    // object. Read the object through the descriptor, which shares no mapping.
    // SAFETY: the page is this process's private copy from here on.
    unsafe { poke(private, 0, PRIVATE) };
    let object_after_private_write = pread_one(fd, 0);
    r.check(
        &format!(
            "a private write does not reach the object (object 0x{object_after_private_write:02x})"
        ),
        object_after_private_write == OBJECT,
    );

    // ... and the other direction: a shared write after the private page was
    // written must not change what the private view reads.
    // SAFETY: both mappings are this process's.
    unsafe { poke(shared, 0, LATER) };
    // SAFETY: as above.
    let after_shared = unsafe { peek(private, 0) };
    r.check(
        &format!("a shared write does not reach the private copy (private 0x{after_shared:02x})"),
        after_shared == PRIVATE,
    );

    // The shared view is the object: that write landed there.
    let object_after_shared_write = pread_one(fd, 0);
    r.check(
        &format!("the shared write is the object's (object 0x{object_after_shared_write:02x})"),
        object_after_shared_write == LATER,
    );

    // A read-only private mapping is a copy too, and reads what the object
    // holds when the page is first touched.
    // SAFETY: as above, with PROT_READ only.
    let ro = unsafe {
        libc::mmap(
            std::ptr::null_mut(),
            PAGE,
            libc::PROT_READ,
            libc::MAP_PRIVATE,
            fd,
            0,
        )
    };
    r.check("a read-only private mapping exists", ro != libc::MAP_FAILED);
    if ro != libc::MAP_FAILED {
        // SAFETY: a one-page read-only mapping of this process.
        let b = unsafe { peek(ro.cast::<u8>(), 0) };
        r.check(
            &format!("it reads the object's bytes (0x{b:02x})"),
            b == LATER,
        );
        // SAFETY: the mapping is this process's, of the length it was made.
        unsafe { libc::munmap(ro, PAGE) };
    }

    // SAFETY: both mappings are this process's, of the length they were made.
    unsafe {
        libc::munmap(shared.cast(), BYTES);
        libc::munmap(private.cast(), BYTES);
        libc::close(fd);
    }
    r.finish();
}
