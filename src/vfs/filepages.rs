//! A **private** mapping of an ordinary file, populated a page at a time.
//!
//! This object lives beside the inodes it pages from rather than beside the
//! mappings that hold it, for one dependency-shaped reason: an `exec`'s lazy
//! image needs the same page source a private `mmap` uses, and the loader asks
//! the *source* of the image for that object (`mm::elf::Source::page_object`)
//! — a door the `vfs` module implements, which no module above it could
//! answer. The mapping machinery (`sched`, `mm`) takes the object erased and
//! never learns which concrete page source is behind it.
//!
//! The eager copy this replaces read the whole range inside `mmap(2)` - one
//! frame and one 4 KiB `read_at` per page - so mapping a 189 MB shared object
//! cost 3.4 s of the caller's system call (`docs/notes/` §10.15, item 176),
//! and a compositor's loader spent ~15 s inside `mmap` before it printed its
//! first line. Here the fault path calls [`crate::mm::vma::MappedObject::frame_at`]
//! for the page it needs and this object reads that page from the file then:
//! one private copy per page, and `MAP_PRIVATE`'s promise (a write never reaches
//! the file) holds because every page is this process's own frame.
//!
//! `MAP_SHARED` of a plain file keeps the eager copy: sharing without
//! writeback would alias a file this kernel cannot write back, and a write
//! that silently vanished into a frame is worse than a copy.

use alloc::sync::Arc;

/// The page source a private file mapping and a lazily-loaded program image
/// share: every page is a fresh frame read out of the inode, private to the
/// mapping that faulted it.
pub struct FilePages {
    inode: alloc::sync::Arc<dyn crate::vfs::Inode>,
    /// The filesystem device `st_dev` the mapping reports, resolved when the
    /// mapping is made.
    ///
    /// Caching it here is not an optimisation: `identity` is called from
    /// `Vma::abuts` while `Mm::vmas` is borrowed for a VMA insert, and the
    /// mount-table lookup it used to do takes the task table lock -
    /// `vma_insert` (vmas lock) -> `same_as` -> `dev_of_inode` ->
    /// `current_fs_context` (table lock) inverted the table -> vmas order the
    /// fault and procfs paths use, deadlocking the machine on two cores with
    /// the four-way lock wait. Resolving at construction keeps `identity` to
    /// two loads.
    dev: u64,
}

impl FilePages {
    /// Wrap the inode a private mapping reads from.
    ///
    /// The pin the constructor takes is what makes the laziness above safe: a
    /// page this object has not read yet may be asked for after the file was
    /// unlinked, and the filesystem may only keep the number and the blocks
    /// for it if it knows a mapping exists. `Drop` gives the claim back, and
    /// that is the only place it is given back - a `fork` shares this whole
    /// `Arc`, so five processes mapping one file still pin once.
    // A factory, not a constructor: the concrete page source is private to
    // this module, so the caller receives it erased. `Self` would have to name
    // the struct the whole point of this function is not to expose.
    #[allow(clippy::new_ret_no_self)]
    pub fn new(
        inode: alloc::sync::Arc<dyn crate::vfs::Inode>,
        dev: Option<u64>,
    ) -> Arc<dyn crate::mm::vma::MappedObject> {
        let dev = dev.unwrap_or_else(|| crate::vfs::mount::dev_of_inode(&inode));
        inode.hold_number();
        Arc::new(FilePages { inode, dev })
    }
}

impl Drop for FilePages {
    fn drop(&mut self) {
        self.inode.release_number();
    }
}

impl crate::mm::vma::MappedObject for FilePages {
    fn frame_at(&self, index: u64) -> Option<usize> {
        match self.page_at(index) {
            crate::mm::vma::PageFetch::Frame { frame, .. } => Some(frame),
            // Three non-answers are an absence as far as this method is
            // concerned; `page_at` is where the difference between them is
            // kept, and the fault path asks that one.
            crate::mm::vma::PageFetch::Absent
            | crate::mm::vma::PageFetch::BeyondEnd
            | crate::mm::vma::PageFetch::ReadFailed => None,
        }
    }

    /// A file knows its own length, so it is one of the objects that can tell a
    /// page past its end (`SIGBUS`) from a read that failed (`SIGSEGV`).
    ///
    /// Measured on Linux 7.2.11 (the p.c/scope.c probes), and the two
    /// halves are both needed: a page **wholly** past EOF raises `SIGBUS` with
    /// `si_code` `BUS_ADRERR`, for a private *and* a shared mapping, read or
    /// write; a byte **inside** the file's last partial page but past its data
    /// reads zero with no fault at all. The second half is why a short read is
    /// not an error here - only starting the page at or past the length is.
    fn page_at(&self, index: u64) -> crate::mm::vma::PageFetch {
        // The length is asked for once and before any frame is spent: a page
        // past the end costs nothing this way, which matters because refusing
        // is the common case for a program that walks a mapping's tail.
        let len = self.inode.metadata().size;
        let Some(start) = (index as usize).checked_mul(crate::mm::pframe::PAGE_SIZE) else {
            return crate::mm::vma::PageFetch::BeyondEnd;
        };
        if start as u64 >= len {
            return crate::mm::vma::PageFetch::BeyondEnd;
        }
        // What this fill costs is the inode's answer, taken **before** the
        // read consumes the cache hit it describes: after the read every block
        // is resident by construction and the question would answer minor for
        // every page (`docs/BUGS.md` BUG-005).
        let fill = self.inode.fill_cost(start as u64);
        let Some(frame) = crate::mm::alloc_user_frame() else {
            return crate::mm::vma::PageFetch::Absent;
        };
        // A page past the end of the file keeps the zeros a short read leaves,
        // which is POSIX's promise for the tail of a mapping.
        let dest = unsafe {
            core::slice::from_raw_parts_mut(
                crate::mm::phys_to_virt(frame) as *mut u8,
                crate::mm::pframe::PAGE_SIZE,
            )
        };
        dest.fill(0);
        let mut done = 0;
        while done < dest.len() {
            // Which fact the read produced is `mm::vma::classify_read`'s, so
            // the one place that decides what a `0` and an `Err` mean is
            // host-compiled and has a test (`a_failed_read_is_the_bus_error_and
            // _a_short_one_is_not`). The result is held rather than re-read:
            // one read is one transfer.
            let result = self.inode.read_at((start + done) as u64, &mut dest[done..]);
            match crate::mm::vma::classify_read(result) {
                crate::mm::vma::PageRead::Bytes(n) => done += n,
                crate::mm::vma::PageRead::Short => break,
                // A read that fails is the object's own fault report, not the
                // process's: Linux raises `SIGBUS` for it, at the page's
                // address, with `si_code` `BUS_ADRERR` (2) - measured on
                // Linux 7.3.6 with a FUSE volume whose second page answers
                // `EIO`, for a private read, a private write and a shared read
                // alike (`docs/notes/probes/probe-sigbus-eio.c`). The
                // `BUS_OBJERR` this comment used to argue for is not what that
                // measurement shows, and the belief in it was why this case
                // fell through to `SIGSEGV`; the frame goes back and the fault
                // path is told which fact it got (`docs/BUGS.md` BUG-001).
                crate::mm::vma::PageRead::Failed => {
                    crate::mm::free_frames(frame, 0);
                    return crate::mm::vma::PageFetch::ReadFailed;
                }
            }
        }
        crate::mm::vma::PageFetch::Frame { frame, fill }
    }

    /// The filesystem device and inode number, which is what `/proc/<pid>/maps`
    /// prints and what `stat`'s `st_dev` reports.
    ///
    /// **This is the function that made every private file mapping print
    /// `00:00`** - the same defect `vfs::MappedInode::identity` had, in the other
    /// object a file mapping can be built from. `rdev()` is the device a *device
    /// node* names and `(0, 0)` for every ordinary file, so the device column was
    /// zero for every file on every filesystem; Chromium's crash handler built a
    /// module's layout from that column and read the wrong bytes
    /// (`docs/notes/07-chromium-analysis.md`, finding C).
    ///
    /// The answer comes from the **mount table**, the same door `fstat` uses, so
    /// the two files agree by construction.
    fn identity(&self) -> ((u32, u32), u64) {
        // A device node's own `rdev` still wins: that is the device *it* names.
        if let Some(rdev) = self.inode.rdev() {
            return (rdev, self.inode.metadata().ino);
        }
        let packed = self.dev;
        (
            (
                crate::uevent::major_of(packed),
                crate::uevent::minor_of(packed),
            ),
            self.inode.metadata().ino,
        )
    }

    fn name_is_gone(&self) -> bool {
        self.inode.name_is_gone()
    }

    /// A private file mapping's pages come from the filesystem, so a syscall
    /// validating a buffer may bring one in - which is what keeps `write(2)`
    /// on a page this process has not touched yet from answering `EFAULT`.
    fn lazy_populatable(&self) -> bool {
        true
    }
}
