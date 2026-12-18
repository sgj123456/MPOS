//! Kernel memory management: physical frames first, then everything built on them.
//!
//! The ordering matters. The kernel heap, page tables and task stacks are all
//! clients of the frame allocator, so `init` brings that up and nothing else: the
//! heap needs no setup of its own, it takes frames on demand.

pub mod elf;
/// The number a System V IPC object is known by: slot plus generation, shared
/// by the three families because `ipcs` and a stale id both read it.
pub mod ipc_id;
pub mod pframe;
/// System V shared memory: the segment table and the frames behind it.
pub mod sysv_shm;
pub mod vm;
pub mod vma;

#[cfg(target_os = "none")]
pub mod heap;

/// This module's suite for a test build: the allocators' own checks, written as a
/// child so they read this module's state rather than through doors added for
/// them (`docs/NOTES.md` §15.20). One `pub const SUITE`, listed by the wiring
/// layer's harness (`src/board/kunit.rs`).
#[cfg(all(target_os = "none", feature = "selftest"))]
pub mod kunit;

pub use pframe::{Buddy, MAX_ORDER, PAGE_SHIFT, PAGE_SIZE, Pmm};
pub use vm::{KernelSections, MapFlags, Mapping};
pub use vma::{ArgBounds, ImageBounds, VmBook, Vma, VmaKind, VmaTable, vm_book};

#[cfg(target_os = "none")]
use crate::boot::BootInfo;

/// Run `f` with the frame allocator held for this core alone.
///
/// [`Cell`] is the resource's own lock: it masks this core's interrupts for the
/// length of the closure and takes the cross-core lock beside it, and the
/// closure is the *only* way to the value. That last part is the fix's whole
/// point - a bare `PMM.borrow(cs).borrow()` was reachable from four callers and
/// aliased the allocator's `&mut` on another core (`RefCell already borrowed`,
/// measured on the four-core lane); a `Cell` has no borrow to reach for.
///
/// # `R5` order
///
/// [`Cell`] takes the mask and then the cross-core lock in that order, and
/// releases both before the closure returns: this door never parks.
#[cfg(target_os = "none")]
fn with_pmm<R>(f: impl FnOnce(&mut Pmm) -> R) -> R {
    CELL.with_mut(f)
}

/// [`with_pmm`] for a reader: the same two locks, a shared view.
///
/// A read still needs the cross-core lock: the allocator mutates `Buddy`'s free
/// lists through `with_pmm`, so a reader holding only this core's interrupt mask
/// aliases a writer on another core. Read-only does not mean lock-free unless
/// the field is an atomic, and these are not.
#[cfg(target_os = "none")]
fn with_pmm_read<R>(f: impl FnOnce(&Pmm) -> R) -> R {
    CELL.with(f)
}

/// The frame allocator, behind [`with_pmm`] and [`with_pmm_read`].
///
/// Private, and a [`Cell`] rather than a `Mutex<RefCell<..>>`: the two together
/// are what make "read it without the cross-core lock" unspellable rather than
/// merely discouraged.
#[cfg(target_os = "none")]
static CELL: crate::sync::spin::Locked<Pmm> = crate::sync::spin::Locked::new(Pmm::empty());

// The direct map the bootloader built lives in `hal` (`crate::hal::phys_to_virt`
// and friends), because the machine layer's own page-table code needs it and
// `arch` cannot name `mm` after it becomes a crate of its own. This module keeps
// no second copy: `init` hands the record's offset to `hal`, and the three
// helpers below are forwards.

#[cfg(target_os = "none")]
#[global_allocator]
static ALLOCATOR: heap::KernelHeap = heap::KernelHeap::empty();

/// The end of the road for an allocation request that could not be served.
///
/// Rust calls this when a `GlobalAlloc::alloc` answered null and the caller had
/// no way to be told - `handle_alloc_error`, whose default body panics and
/// therefore ends the machine with `KERNEL PANIC: memory allocation of N bytes
/// failed` (`docs/notes/` §8.0.2 is where that line was measured). The panic is
/// not wrong about the *fact*; it is wrong about who should pay. This handler
/// says the same thing in one line, through a door that does not allocate, and
/// then stops the machine deliberately instead of unwinding a panic nobody can
/// catch (`panic = "abort"`).
///
/// It does **not** try to end the process that asked, and
/// [`crate::kernel_services`]'s impl is where that decision and its reasons
/// live: the handler runs at whatever depth the failing allocation was made, and
/// the task-exit paths need a task table that may be borrowed right where the
/// failure happened.
///
/// This is the honesty half of the gap, not the fix. Making a request the
/// *kernel* can refuse is what makes it survivable, and §8.0.5 names the rest:
/// the user-facing growth paths answer `ENOMEM` where they can, and the ones
/// that cannot still end the machine - but they now say why in one named line
/// instead of a panic's.
///
/// `#[alloc_error_handler]` is a nightly-only library feature (hence
/// `#![feature(alloc_error_handler)]` in `src/lib.rs`), and the host build has
/// std's own handler and must not define a second one — hence the gate.
#[cfg(target_os = "none")]
#[alloc_error_handler]
fn allocation_failed(layout: core::alloc::Layout) -> ! {
    crate::hal::kernel::allocation_failed(layout.size(), layout.align())
}

// The per-BAR MMIO window allocator used to live here. It is the *machine's*
// answer to `hal::Paging::map_mmio_window` - "a PCIe BAR has no fixed address,
// so give it a fresh kernel-half mapping and remember where the next one goes"
// - and it moved to `arch/x86_64/mmio.rs` with the rest of that machine's page
// table code. What is left at this seam is one name, `hal::map_mmio_window`,
// which a driver calls and does not have to know which of the two mechanisms
// answers it.

#[cfg(target_os = "none")]
pub fn phys_to_virt(phys: usize) -> usize {
    crate::hal::phys_to_virt(phys)
}

/// The offset [`phys_to_virt`] adds, for callers that need it directly rather
/// than the address it produces.
#[cfg(target_os = "none")]
pub fn hhdm_offset() -> usize {
    crate::hal::direct_map_offset()
}

#[cfg(target_os = "none")]
pub fn virt_to_phys(virt: usize) -> usize {
    crate::hal::virt_to_phys(virt)
}

/// Allocate `2^order` contiguous physical frames, aligned to their own size.
/// A single-page allocation comes back with a reference count of one, already
/// recorded by the zone that handed it out.
#[cfg(target_os = "none")]
pub fn alloc_frames(order: usize) -> Option<usize> {
    with_pmm(|pmm| pmm.alloc(order)).inspect(|&phys| {
        // An order-N block begins on a multiple of its own size in physical
        // memory; an answer that does not is the allocator breaking the one
        // thing its callers size their ranges by. Measured on x86_64 while
        // chasing `t-ptrace-attach`: `alloc_frames(1) answered 0x83000`, and
        // the stack under the zeroed timer frame began 0x2000 into its own
        // 32 KiB block (`docs/notes/` §8.0.25).
        assert!(
            order == 0 || phys.is_multiple_of(PAGE_SIZE << order),
            "alloc_frames({order}) answered {phys:#x}, not an order block's base"
        );
    })
}

/// Allocate the single frame a process's demand paging needs, or say the machine
/// has none to give it.
///
/// `None` here is a fact the fault path answers with the OOM kill rather than
/// `SIGSEGV` (`docs/notes/` §8.0), so the frames it refuses to hand out are the
/// kernel's own reserve: [`pframe::USER_FRAME_RESERVE`], spent while the process
/// that used the machine up is being ended.
#[cfg(target_os = "none")]
pub fn alloc_user_frame() -> Option<usize> {
    with_pmm(|pmm| pmm.alloc_for_user())
}

/// Return frames allocated by [`alloc_frames`] with the same order.
/// For order-0 (single page) allocations, the reference count is decremented
/// first; the frame is only returned to the buddy allocator when no owners
/// remain.
/// Where a frame was last handed back, as the call site that did it.
///
/// A double free is a page two paths both believed they owned, and the *first*
/// release is the one that can say which path it was: by the time the second
/// arrives the frame sits on a free list and nothing in it remembers who put it
/// there. Measured 2026-12-07: the panic named the frame, its state and the
/// core, and the release that put it on the list had happened an unknown number
/// of turns earlier - so the report could not be acted on.
///
/// So every release through [`free_frames`] records its own call site, keyed by
/// frame number in a fixed table. `core::panic::Location::caller()` is a
/// compile-time constant per call site, so this costs three stores per release
/// and no allocation; the file name is a `&'static str` in the image, which is
/// why only its pointer is kept.
#[cfg(target_os = "none")]
const FREE_SITES: usize = 8192;
#[cfg(target_os = "none")]
static FREE_SITE_FILE: [core::sync::atomic::AtomicUsize; FREE_SITES] =
    [const { core::sync::atomic::AtomicUsize::new(0) }; FREE_SITES];
#[cfg(target_os = "none")]
static FREE_SITE_LINE: [core::sync::atomic::AtomicUsize; FREE_SITES] =
    [const { core::sync::atomic::AtomicUsize::new(0) }; FREE_SITES];

/// Record that `phys` was released from `site`.
///
/// Called **after** the release is known to be legitimate, never before: the
/// record exists to name the *first* release when a second arrives, so a write
/// made on the way in would overwrite the very history the panic needs and
/// report the second call site as though it were the earlier one. That is not
/// hypothetical - measured 2026-12-07, the report named
/// `child_mm.rs:246` (the frame's own `release_user_frames`) as the earlier
/// owner of a frame whose double free was noticed somewhere else entirely.
/// How many times one group has taken the same frame, and from where.
///
/// A frame's reference count and the number of times it appears in its group's
/// `frames` list are **the same number**: a fresh frame starts at one, and every
/// claim of an object page takes a reference (`clone_frame_ref`) and pushes one
/// entry. The reaper's loop therefore releases exactly as many references as the
/// list holds. A second entry with no second reference is the double free
/// itself, and it is provable at the moment it is *created*, which is what this
/// table is for: at the reaper the page is already gone and the report can only
/// name the symptom.
///
/// Measured 2026-12-07: a full mask-only sweep died of `double free of
/// 0x419ea000` after 222 programs, and every `own` call site read as balanced by
/// hand, so the question "which call site took a second entry without a second
/// reference" had no answer that reading the source could give.
///
/// A slot that names another frame is a **collision, not a history**: it is
/// cleared rather than compared, so the guard can only miss a duplicate, never
/// invent one. `note_free` clears the slot as well, so a frame recycled after a
/// legitimate release starts at zero rather than inheriting its last life's
/// count.
#[cfg(target_os = "none")]
const OWN_SITES: usize = 4096;
#[cfg(target_os = "none")]
static OWN_TAG: [core::sync::atomic::AtomicUsize; OWN_SITES] =
    [const { core::sync::atomic::AtomicUsize::new(0) }; OWN_SITES];
#[cfg(target_os = "none")]
static OWN_COUNT: [core::sync::atomic::AtomicU32; OWN_SITES] =
    [const { core::sync::atomic::AtomicU32::new(0) }; OWN_SITES];
#[cfg(target_os = "none")]
static OWN_SITE_FILE: [core::sync::atomic::AtomicUsize; OWN_SITES] =
    [const { core::sync::atomic::AtomicUsize::new(0) }; OWN_SITES];
#[cfg(target_os = "none")]
static OWN_SITE_LINE: [core::sync::atomic::AtomicUsize; OWN_SITES] =
    [const { core::sync::atomic::AtomicUsize::new(0) }; OWN_SITES];

/// Record that a group has taken `phys` again, from `site`.
///
/// Called from [`Mm::own`](crate::sched::Mm::own) - the one door that adds an
/// entry to a group's list of frames to return. The check runs only when a slot
/// already names this frame, so an ordinary fault pays one relaxed load; the
/// reference count is read (and the machine-wide allocator lock taken) only on
/// the duplicate path, which is the one under investigation.
#[cfg(target_os = "none")]
pub fn note_own(phys: usize, site: &'static core::panic::Location<'static>) {
    let index = (phys >> 12) % OWN_SITES;
    if OWN_TAG[index].load(core::sync::atomic::Ordering::Relaxed) != phys {
        OWN_TAG[index].store(phys, core::sync::atomic::Ordering::Relaxed);
        OWN_COUNT[index].store(0, core::sync::atomic::Ordering::Relaxed);
    }
    let count = OWN_COUNT[index].fetch_add(1, core::sync::atomic::Ordering::Relaxed) + 1;
    OWN_SITE_FILE[index].store(
        site.file().as_ptr() as usize,
        core::sync::atomic::Ordering::Relaxed,
    );
    OWN_SITE_LINE[index].store(site.line() as usize, core::sync::atomic::Ordering::Relaxed);
    if count < 2 {
        return;
    }
    let refs = frame_refcount(phys);
    if count > refs {
        panic!(
            "frame {phys:#x} owned {count} times but held {refs} time(s); \
             the last owner recorded itself at {} and the last release at {}",
            own_history(phys),
            frame_history(phys),
        );
    }
}

/// Forget what `note_own` knew about `phys`: the group no longer holds it.
#[cfg(target_os = "none")]
pub fn forget_own(phys: usize) {
    let index = (phys >> 12) % OWN_SITES;
    if OWN_TAG[index].load(core::sync::atomic::Ordering::Relaxed) == phys {
        OWN_COUNT[index].store(0, core::sync::atomic::Ordering::Relaxed);
    }
}

/// The site that last took `phys`, as `file:line`, or `"never recorded"`.
#[cfg(target_os = "none")]
pub fn own_history(phys: usize) -> alloc::string::String {
    let index = (phys >> 12) % OWN_SITES;
    if OWN_TAG[index].load(core::sync::atomic::Ordering::Relaxed) != phys {
        return alloc::string::String::from("never recorded");
    }
    site_name(
        OWN_SITE_FILE[index].load(core::sync::atomic::Ordering::Relaxed),
        OWN_SITE_LINE[index].load(core::sync::atomic::Ordering::Relaxed),
    )
}

/// Render a recorded `file:line` pair, or the honest answer when nothing was
/// recorded.
#[cfg(target_os = "none")]
fn site_name(file: usize, line: usize) -> alloc::string::String {
    if file == 0 {
        return alloc::string::String::from("never recorded");
    }
    // SAFETY: `file` is the pointer of a `&'static str`'s bytes stored from a
    // call site's `Location`, and the string lives in the image for as long as
    // the kernel runs.
    let name = unsafe {
        let ptr = file as *const u8;
        let mut len = 0usize;
        while *ptr.add(len) != 0 {
            len += 1;
        }
        core::str::from_utf8_unchecked(core::slice::from_raw_parts(ptr, len))
    };
    alloc::format!("{name}:{line}")
}

#[cfg(target_os = "none")]
fn note_free(phys: usize, site: &'static core::panic::Location<'static>) {
    // The frame is the allocator's again, so whatever a group owned before is
    // no longer a fact about it: a recycled frame must not inherit its last
    // life's count.
    forget_own(phys);
    let index = (phys >> 12) % FREE_SITES;
    FREE_SITE_FILE[index].store(
        site.file().as_ptr() as usize,
        core::sync::atomic::Ordering::Relaxed,
    );
    FREE_SITE_LINE[index].store(site.line() as usize, core::sync::atomic::Ordering::Relaxed);
}

/// The site that last released `phys`, as `file:line`, or `"never recorded"`.
#[cfg(target_os = "none")]
pub fn frame_history(phys: usize) -> alloc::string::String {
    let index = (phys >> 12) % FREE_SITES;
    site_name(
        FREE_SITE_FILE[index].load(core::sync::atomic::Ordering::Relaxed),
        FREE_SITE_LINE[index].load(core::sync::atomic::Ordering::Relaxed),
    )
}

#[cfg(target_os = "none")]
#[track_caller]
pub fn free_frames(phys: usize, order: usize) {
    // The record is written only once this call is known to hand the frame
    // back for real - see `note_free`'s own note. Every early return below
    // (a pinned page, a page another owner still holds) is a release that did
    // *not* happen, and recording it would erase the history of the one that
    // did.
    let site = core::panic::Location::caller();
    // The same invariant from the other side: a release names the block's own
    // base. An interior frame handed to the allocator poisons the free list,
    // and the next order-N allocation returns a block whose "top" is another
    // owner's memory (`docs/notes/` §8.0.25).
    assert!(
        order == 0 || phys.is_multiple_of(PAGE_SIZE << order),
        "free_frames({phys:#x}, {order}) is not the order block's base"
    );
    // A pinned range is never handed back, whatever path asks. The pages in
    // one belong to a device the kernel cannot reclaim: the GPU's
    // framebuffer, whose DMA pages userland maps directly, so that a
    // `munmap`, a fork's copy-on-write, or a process exit freeing "its" page
    // would recycle memory the device is still drawing the screen out of.
    // The frame's reference count is left alone on this path - the count
    // only arbitrates between *owners*, and a pinned page has exactly one
    // that never lets go.
    if is_pinned(phys) {
        return;
    }
    if order == 0 {
        let should_free = with_pmm(|pmm| pmm.free_frame_ref(phys));
        if !should_free {
            return;
        }
    }
    // Recorded **after** the allocator accepted the block, so the history a
    // double-free report reads is always the last release that really
    // happened. A write before `free` would be overwritten by the very call
    // that is about to panic - the record would name the second release as
    // though it were the first, which is the one thing this table exists to
    // prevent.
    with_pmm(|pmm| pmm.free(phys, order));
    note_free(phys, site);
}

/// Physical ranges that must never reach the free lists, because a device
/// owns them for the machine's life - set by [`pin_frames`], consulted by
/// [`free_frames`]. One frame buffer is the whole registry today; a `Vec`
/// because a second device with a user-mapped DMA region would be a second
/// entry, not a redesign.
#[cfg(target_os = "none")]
static PINNED: crate::sync::spin::Locked<alloc::vec::Vec<(usize, usize)>> =
    crate::sync::spin::Locked::new(alloc::vec::Vec::new());

/// Mark `phys..phys + len` as device-owned for good: the allocator will
/// refuse the range no matter who asks to free it or through which path.
#[cfg(target_os = "none")]
pub fn pin_frames(phys: usize, len: usize) {
    PINNED.with_mut(|pinned| {
        pinned.push((
            phys,
            phys.checked_add(len).expect("a pinned range does not wrap"),
        ));
    });
}

/// Release a range [`pin_frames`] marked: the frames are the allocator's
/// again, exactly as they were before the pin.
///
/// The one caller is a display resize, which rebuilds the GPU's scanout at the
/// size the host now wants and returns the block the old one lived in
/// (`drivers::video::render`). It exists because the *address of the screen*
/// changes: pinning a framebuffer for the machine's life is right while there
/// is exactly one framebuffer, and wrong once the host can ask for another
/// one - a window drag sends a resize per event, and a pin per resize would
/// strand a screenful of frames each time.
///
/// Only the exact range is dropped, so a caller cannot unpin something it did
/// not pin; nothing else guards the call because there is one pin site and one
/// unpin site, and the geometry both use travels with the framebuffer.
#[cfg(target_os = "none")]
pub fn unpin_frames(phys: usize, len: usize) {
    let end = phys.checked_add(len).expect("a pinned range does not wrap");
    PINNED.with_mut(|pinned| {
        pinned.retain(|&(start, stop)| !(start == phys && stop == end));
    });
}

/// Whether `phys` lies inside a pinned range. The check is a small walk of a
/// tiny list - it only runs on the free path of an order-0 page, and the
/// answer it protects is a screen's worth of DMA memory.
#[cfg(target_os = "none")]
fn is_pinned(phys: usize) -> bool {
    PINNED.with(|pinned| {
        pinned
            .iter()
            .any(|&(start, end)| phys >= start && phys < end)
    })
}

/// The reference count of a single page. Returns 0 for untracked pages.
#[cfg(target_os = "none")]
pub fn frame_refcount(phys: usize) -> u32 {
    with_pmm(|pmm| pmm.refcount(phys))
}

/// Increment the reference count of a single page (fork shares a frame).
#[cfg(target_os = "none")]
pub fn clone_frame_ref(phys: usize) -> u32 {
    with_pmm(|pmm| pmm.clone_frame_ref(phys))
}

/// Decrement the reference count. Returns `true` when the frame should be
/// freed back to the buddy allocator (refcount hit 0).
#[cfg(target_os = "none")]
pub fn free_frame_ref(phys: usize) -> bool {
    with_pmm(|pmm| pmm.free_frame_ref(phys))
}

/// [`alloc_frames`], returned at the address the kernel can actually use.
#[cfg(target_os = "none")]
pub fn alloc_pages(order: usize) -> Option<usize> {
    alloc_frames(order).map(phys_to_virt)
}

/// Return a block allocated by [`alloc_pages`].
#[cfg(target_os = "none")]
#[track_caller]
pub fn free_pages(virt: usize, order: usize) {
    free_frames(virt_to_phys(virt), order)
}

#[cfg(target_os = "none")]
pub fn frame_stats() -> FrameStats {
    with_pmm_read(|pmm| FrameStats {
        zones: pmm.zone_count(),
        free: pmm.free_frames(),
        total: pmm.total_frames(),
    })
}

#[cfg(target_os = "none")]
#[derive(Clone, Copy)]
pub struct FrameStats {
    pub zones: usize,
    pub free: usize,
    pub total: usize,
}

#[cfg(target_os = "none")]
pub fn heap_stats() -> heap::HeapStats {
    ALLOCATOR.stats()
}

/// Bring up physical memory. The heap needs no setup: it takes pages from here
/// on demand, so it is usable the moment this returns.
///
/// # Safety
///
/// `info` must describe live memory mapped at `info.hhdm_offset`.
#[cfg(target_os = "none")]
pub unsafe fn init(info: &BootInfo) -> FrameStats {
    crate::hal::set_direct_map_offset(info.hhdm_offset);
    with_pmm(|pmm| unsafe { pmm.init(info) });

    let stats = frame_stats();
    assert!(
        stats.total > 0,
        "the boot memory map contains no usable memory"
    );
    stats
}

/// Builds an allocator diagnostic into a buffer the caller owns.
///
/// The allocator's own failure lines cannot use `println!`, and the reason is
/// sharper than "the heap is out": [`crate::console::print_args`] gathers a line
/// into a `Vec` before writing any of it, so a print reached *while the heap's
/// `RefCell` is borrowed* allocates, re-enters `KernelHeap::alloc`, and panics on
/// the borrow - **before the first byte of the message exists**. That is how a
/// boot came to loop 762709 times on `RefCell already borrowed` and never say
/// why (`docs/notes/` §4ae). Everything printed from inside the allocator
/// therefore goes through this type into a stack buffer, and this type never
/// allocates: it writes text, decimal and hex by hand.
///
/// A line longer than the caller's buffer is truncated on a byte boundary and
/// [`Line::finish`] reports it, so a caller can say "there was more" rather than
/// pretend the line ended.
pub struct Line<'a> {
    into: &'a mut [u8],
    n: usize,
    overflowed: bool,
}

impl<'a> Line<'a> {
    pub fn new(into: &'a mut [u8]) -> Self {
        Self {
            into,
            n: 0,
            overflowed: false,
        }
    }

    fn byte(&mut self, b: u8) {
        if self.n < self.into.len() {
            self.into[self.n] = b;
            self.n += 1;
        } else {
            self.overflowed = true;
        }
    }

    /// Appends, handing the line on so a diagnostic reads as one expression.
    pub fn text(mut self, bytes: &[u8]) -> Self {
        for &b in bytes {
            self.byte(b);
        }
        self
    }

    /// Decimal, the way a size is worth reading.
    pub fn dec(mut self, value: usize) -> Self {
        let mut digits = [0u8; 20];
        let mut count = 0;
        let mut left = value;
        if left == 0 {
            digits[0] = b'0';
            count = 1;
        }
        while left > 0 {
            digits[count] = b'0' + (left % 10) as u8;
            count += 1;
            left /= 10;
        }
        for i in (0..count).rev() {
            self.byte(digits[i]);
        }
        self
    }

    /// Hex with a `0x` prefix - an order, an alignment, an address.
    pub fn hex(mut self, value: usize) -> Self {
        const DIGITS: &[u8; 16] = b"0123456789abcdef";
        self = self.text(b"0x");
        let mut started = false;
        for shift in (0..core::mem::size_of::<usize>() * 8).step_by(4).rev() {
            let nibble = (value >> shift) & 0xf;
            if nibble != 0 || started || shift == 0 {
                started = true;
                let digit = DIGITS[nibble];
                self.byte(digit);
            }
        }
        self
    }

    /// The line's length, and whether the buffer cut it short.
    pub fn finish(self) -> (usize, bool) {
        (self.n, self.overflowed)
    }
}

/// The line the machine prints when the kernel heap cannot serve a request,
/// before the caller's own panic ends it. **Not allocating itself**, on purpose:
/// this runs when the allocator has nothing, so a `format!` here would ask the
/// failed allocator again. Pure text, so it lives on the host side and is tested
/// there (`docs/notes/` §8.0.2 says why the answer is a line and not a kill).
pub fn exhaustion_line(size: usize, into: &mut [u8]) -> usize {
    let (n, _) = Line::new(into)
        .text(b"mpos: heap exhausted: ")
        .dec(size)
        .text(b" bytes (the machine stops here; docs/notes/ 8.0.2)\n")
        .finish();
    n
}

/// The line for a request that was refused because the over-sized table is
/// full. `docs/notes/` §4ae: it may only be printed **after** the heap borrow
/// that refused it has been released.
pub fn large_table_full_line(size: usize, align: usize, cap: usize, into: &mut [u8]) -> usize {
    let (n, _) = Line::new(into)
        .text(b"heap: large table full (")
        .dec(cap)
        .text(b" entries), ")
        .dec(size)
        .text(b" bytes aligned ")
        .dec(align)
        .text(b"\n")
        .finish();
    n
}

/// The line the machine prints when an allocation request could not be served at
/// all - the last words of `#[alloc_error_handler]`.
///
/// **Not allocating itself**: the handler runs *because* the allocator has
/// nothing left, so a `format!` here would ask the failed allocator again. The
/// shape is [`exhaustion_line`]'s, and it exists separately because the two say
/// different things: `exhaustion_line` is the heap's own report that a request
/// came back null, while this one is the end of the road - Rust's allocator
/// contract gives the caller no channel to hear "no", so the machine is saying
/// what the running task cannot be told (`docs/notes/` §8.0.5).
///
/// Pure text, so it lives on the host side and is tested there beside the other
/// three.
pub fn allocation_failed_line(size: usize, align: usize, into: &mut [u8]) -> usize {
    let (n, _) = Line::new(into)
        .text(b"mpos: allocation failed: ")
        .dec(size)
        .text(b" bytes aligned ")
        .dec(align)
        .text(b" (the machine stops here; docs/notes/ 8.0.5)\n")
        .finish();
    n
}

/// The line for a request the frame allocator could not back.
pub fn no_frames_line(order: usize, size: usize, into: &mut [u8]) -> usize {
    let (n, _) = Line::new(into)
        .text(b"heap: no frames left for order ")
        .dec(order)
        .text(b" (")
        .dec(size)
        .text(b" bytes requested)\n")
        .finish();
    n
}

#[cfg(test)]
mod exhaustion_tests {
    use super::{allocation_failed_line, exhaustion_line, large_table_full_line, no_frames_line};

    /// The death line names the request and never allocates: a heap that has
    /// nothing left may not grow a string to say so.
    #[test]
    fn the_heaps_last_line_names_the_request() {
        let mut buf = [0u8; 96];
        let n = exhaustion_line(4096, &mut buf);
        assert_eq!(
            &buf[..n],
            b"mpos: heap exhausted: 4096 bytes (the machine stops here; docs/notes/ 8.0.2)\n"
        );
        for (size, digits) in [
            (0usize, "0"),
            (1, "1"),
            (999, "999"),
            (123_456_789, "123456789"),
        ] {
            let n = exhaustion_line(size, &mut buf);
            let mut want = [0u8; 96];
            let pfx = b"mpos: heap exhausted: ";
            let sfx = b" bytes (the machine stops here; docs/notes/ 8.0.2)\n";
            let mut k = 0;
            for &b in pfx {
                want[k] = b;
                k += 1;
            }
            for b in digits.as_bytes() {
                want[k] = *b;
                k += 1;
            }
            for &b in sfx {
                want[k] = b;
                k += 1;
            }
            assert_eq!(&buf[..n], &want[..k], "size {size}");
        }
    }

    /// The two allocator diagnostics the heap used to print *through the
    /// console* - which cost it a `Vec`, and with it a re-entry into the borrow
    /// that was already held. They are text now, and they land in the caller's
    /// buffer with no allocator in the way (`docs/notes/` §4ae).
    #[test]
    fn the_allocators_refusals_are_text_not_prints() {
        let mut buf = [0u8; 96];
        let n = large_table_full_line(8192, 64 * 1024, 128, &mut buf);
        assert_eq!(
            &buf[..n],
            b"heap: large table full (128 entries), 8192 bytes aligned 65536\n"
        );
        let n = no_frames_line(3, 32768, &mut buf);
        assert_eq!(
            &buf[..n],
            b"heap: no frames left for order 3 (32768 bytes requested)\n"
        );
    }

    /// The allocator's last words name the request that could not be served, in
    /// the same buffer-and-no-allocator shape as the heap's own refusals.
    ///
    /// This line is the end of the road rather than a refusal: Rust's allocator
    /// contract gives a caller no channel to hear "no", so the handler that
    /// reaches this line has to end something. What it must *not* do is ask the
    /// failed allocator for a string to say so.
    #[test]
    fn the_alloc_error_handlers_line_names_the_request() {
        let mut buf = [0u8; 128];
        let n = allocation_failed_line(3072, 8, &mut buf);
        assert_eq!(
            &buf[..n],
            b"mpos: allocation failed: 3072 bytes aligned 8 (the machine stops here; \
              docs/notes/ 8.0.5)\n"
        );
    }

    /// A line that does not fit says so rather than silently ending: a truncated
    /// diagnostic that reads as complete is how a wrong number gets believed.
    #[test]
    fn a_line_that_does_not_fit_reports_it() {
        let mut small = [0u8; 8];
        let (n, cut) = super::Line::new(&mut small)
            .text(b"heap: large table full")
            .finish();
        assert_eq!(n, 8);
        assert!(cut, "a truncated line must report that it was cut");

        let mut roomy = [0u8; 96];
        let (n, cut) = super::Line::new(&mut roomy).dec(12345).finish();
        assert_eq!(&roomy[..n], b"12345");
        assert!(!cut);
    }

    /// Hex is the form the allocator's own numbers are read in, and `0x0` must
    /// be one digit rather than sixteen.
    #[test]
    fn hex_leads_with_0x_and_drops_leading_zeros() {
        let mut buf = [0u8; 32];
        let (n, _) = super::Line::new(&mut buf).hex(0).finish();
        assert_eq!(&buf[..n], b"0x0");
        let (n, _) = super::Line::new(&mut buf).hex(0x1234_abcd).finish();
        assert_eq!(&buf[..n], b"0x1234abcd");
        let (n, _) = super::Line::new(&mut buf).hex(0xf).finish();
        assert_eq!(&buf[..n], b"0xf");
    }
}

/// Take room for one VMA description, or `None` when the machine cannot serve
/// one more of them right now (`docs/notes/` §8.0.6).
#[cfg(target_os = "none")]
pub(crate) fn description_room() -> Option<heap::DescriptionRoom> {
    heap::description_room()
}

/// Take room for `nodes` descriptions - one for an add, **two for a split** -
/// or `None` when the machine cannot serve it right now.
///
/// The two-node case is what made this a defect rather than a nicety:
/// `munmap`/`mprotect`/`mlock` cut a run in two at most, and the halves either
/// side need their own nodes while the one they replace is taken out. Those
/// doors reserved none of them until `docs/BUGS.md` BUG-013's second half.
#[cfg(target_os = "none")]
pub(crate) fn description_rooms(nodes: usize) -> Option<heap::DescriptionRoom> {
    heap::description_rooms(nodes)
}
