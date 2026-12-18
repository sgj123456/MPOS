//! Kernel heap: power-of-two size classes over the physical frame allocator.
//!
//! A slab per class, and each slab is just an intrusive free list - the first
//! word of a free slot points at the next one, so a class needs exactly one
//! `usize` of bookkeeping. When a class runs dry it opens a new run: a block of
//! frames from `mm::alloc_pages`, carved into slots and pushed onto the list.
//! The heap therefore has no fixed size; it grows to fit the machine.
//!
//! Classes are powers of two, which is what makes alignment free: a run starts
//! on a page boundary and every slot is a power-of-two multiple of the class
//! size away from it, so a slot is always aligned to at least its own size.
//! That covers every request whose size *and* alignment fit in a class. Anything
//! bigger - or aligned more strictly - goes straight to the frame allocator and
//! is remembered in a side table, so it can be given back later.
//!
//! Runs are never returned to the frame allocator. Doing that would mean
//! tracking which run each slot came from and whether it is completely empty,
//! and a kernel that has freed a whole run of dentry slots is about to need it
//! again. Waste is bounded by the high-water mark of each class.

use core::alloc::{GlobalAlloc, Layout};
use core::ptr;

use mpos_irq::Masked;

use super::pframe::{MAX_ORDER, PAGE_SHIFT, PAGE_SIZE, align_up};
use super::{alloc_pages, free_pages};
use core::cell::RefCell;

/// 16 bytes is the smallest class: it has to hold the free-list link.
const MIN_CLASS: usize = 4;
/// 2 KiB is the largest. Beyond this the frame allocator is cheaper than a slab,
/// since a slot that size wastes half a page on average anyway.
const MAX_CLASS: usize = 11;
const CLASSES: usize = MAX_CLASS - MIN_CLASS + 1;

/// A new run holds at least this many slots, and at least one page.
const MIN_RUN_SLOTS: usize = 32;

/// Over-sized allocations we can remember at once.
///
/// This table is not on the path an over-sized allocation normally takes. A
/// block from the frame allocator is page-aligned, and so is every alignment up
/// to a page, so `align_up` moves the pointer only for an alignment *larger*
/// than a page - and then the block start is no longer recoverable from the
/// pointer, which is the whole reason `Large` exists. For everything else
/// [`block_of`] derives the block from the layout and the table is not touched.
///
/// Keeping it that narrow matters more than the bound itself: a table is a
/// resource that runs out, and an allocator whose worst failure is "bookkeeping
/// full" fails at a moment a workload can choose. It was 128 for every
/// allocation once, and `apk add` found the ceiling - a kernel panic reading
/// `memory allocation of 8192 bytes failed` on a machine with 900 MB free.
pub(crate) const MAX_LARGE: usize = 128;

/// The block an over-sized allocation was carved from, and its order.
///
/// `None` when the pointer *is* the block: that holds for every alignment a
/// page or smaller, because the frame allocator's blocks are page-aligned and a
/// power-of-two alignment that divides a page cannot move the pointer.
fn block_of(ptr: usize, layout: Layout) -> Option<(usize, usize)> {
    (layout.align() <= PAGE_SIZE).then(|| (ptr, large_order(layout)))
}

fn class_size(class: usize) -> usize {
    1 << (class + MIN_CLASS)
}

/// The class that can satisfy `layout`, or `None` if it must go to the frame
/// allocator. Alignment is folded into the size, so a small but over-aligned
/// request gets a class big enough to guarantee the alignment.
fn class_of(layout: Layout) -> Option<usize> {
    let size = layout.size().max(layout.align()).next_power_of_two();
    let class = size.trailing_zeros() as usize;
    if class > MAX_CLASS {
        return None;
    }
    Some(class.max(MIN_CLASS) - MIN_CLASS)
}

/// Frames needed for `layout`, rounded up to a buddy order.
///
/// The extra `align - 1` pages are the slack that lets the returned pointer be
/// aligned *within* the block: the frame allocator only guarantees alignment
/// relative to its zone, not to an arbitrary power of two.
fn large_order(layout: Layout) -> usize {
    let align_pages = layout.align().div_ceil(PAGE_SIZE).max(1);
    let frames = layout.size().div_ceil(PAGE_SIZE) + align_pages - 1;
    frames.next_power_of_two().trailing_zeros() as usize
}

#[derive(Clone, Copy)]
struct Large {
    /// Address handed to the caller, which may sit inside `block`.
    ptr: usize,
    /// Address the frame allocator actually gave us, and gets back on free.
    block: usize,
    order: usize,
}

/// Why an allocation was refused, carried out of [`Slab`] so the caller can say
/// it **after** the borrow is released.
///
/// This exists because the first version of these two diagnostics printed from
/// inside `alloc_large`, where `&mut Slab` is live from `KernelHeap::alloc`'s
/// `borrow_mut` - and `println!` gathers its line into a `Vec` *before* writing
/// anything, so the print allocated, re-entered `KernelHeap::alloc`, and panicked
/// on its own live borrow having emitted no bytes at all. The machine then looped
/// on that panic 762709 times (`docs/notes/` §4ae). A refusal is data; only the
/// caller that has dropped the guard may speak.
#[derive(Clone, Copy)]
pub enum Refusal {
    /// The over-sized bookkeeping table had no free entry. Only an over-aligned
    /// request can fill it, because every other block is recoverable from the
    /// pointer alone.
    LargeTableFull { size: usize, align: usize },
    /// The frame allocator could not back the request.
    NoFrames { order: usize, size: usize },
}

impl Large {
    const EMPTY: Large = Large {
        ptr: 0,
        block: 0,
        order: 0,
    };
}

#[derive(Clone, Copy)]
pub struct HeapStats {
    /// Bytes currently handed out to callers.
    pub live: usize,
    /// Bytes sitting in slab free lists, ready without touching the frame
    /// allocator.
    pub cached: usize,
    /// Bytes this heap holds in total, all of it taken from the frame allocator.
    pub mapped: usize,
}

struct Slab {
    /// Free-list head per class; 0 means the class has no free slot.
    heads: [usize; CLASSES],
    /// Free slots per class, so `cached` does not need walking the lists.
    counts: [usize; CLASSES],
    large: [Large; MAX_LARGE],
    large_count: usize,
    /// The most `large_count` has ever held. Not needed to allocate anything -
    /// it is the one number that tells a table-full failure apart from the
    /// table simply doing its job, so it costs a word that is only spent on
    /// the panic path.
    high: usize,
    live: usize,
    cached: usize,
    mapped: usize,
}

impl Slab {
    const fn empty() -> Slab {
        Slab {
            heads: [0; CLASSES],
            counts: [0; CLASSES],
            large: [Large::EMPTY; MAX_LARGE],
            large_count: 0,
            high: 0,
            live: 0,
            cached: 0,
            mapped: 0,
        }
    }

    fn alloc(&mut self, layout: Layout, refused: &mut Option<Refusal>) -> *mut u8 {
        match class_of(layout) {
            Some(class) => self.alloc_slot(class),
            None => self.alloc_large(layout, refused),
        }
    }

    fn alloc_slot(&mut self, class: usize) -> *mut u8 {
        if self.heads[class] == 0 && !self.grow(class) {
            return ptr::null_mut();
        }

        let slot = self.heads[class];
        self.heads[class] = next_of(slot);
        self.counts[class] -= 1;

        let size = class_size(class);
        self.live += size;
        self.cached -= size;
        slot as *mut u8
    }

    /// Take a new run from the frame allocator and thread it into `class`.
    fn grow(&mut self, class: usize) -> bool {
        let size = class_size(class);
        let bytes = (size * MIN_RUN_SLOTS).max(PAGE_SIZE).next_power_of_two();
        let order = (bytes >> PAGE_SHIFT).trailing_zeros() as usize;
        if order > MAX_ORDER {
            return false;
        }
        let Some(base) = alloc_pages(order) else {
            return false;
        };

        // Thread high-to-low so the list hands out ascending addresses.
        let mut next = 0;
        for index in (0..bytes / size).rev() {
            let slot = base + index * size;
            set_next(slot, next);
            next = slot;
        }

        self.heads[class] = next;
        self.counts[class] = bytes / size;
        self.mapped += bytes;
        self.cached += bytes;
        true
    }

    fn alloc_large(&mut self, layout: Layout, refused: &mut Option<Refusal>) -> *mut u8 {
        let order = large_order(layout);
        if order > MAX_ORDER {
            return ptr::null_mut();
        }
        // Only an over-aligned request needs an entry, so only an over-aligned
        // request can find the table full - and the check comes before the
        // frames are taken, because a refusal that leaked them would be a
        // second bug.
        let over_aligned = layout.align() > PAGE_SIZE;
        if over_aligned && self.large_count == MAX_LARGE {
            // Recorded, not printed: `&mut self` is live here from the caller's
            // `borrow_mut`, and a `println!` under that borrow allocates and
            // panics (`docs/notes/` §4ae). `KernelHeap::alloc` speaks after the
            // guard is gone.
            *refused = Some(Refusal::LargeTableFull {
                size: layout.size(),
                align: layout.align(),
            });
            return ptr::null_mut();
        }
        let Some(block) = alloc_pages(order) else {
            *refused = Some(Refusal::NoFrames {
                order,
                size: layout.size(),
            });
            return ptr::null_mut();
        };

        let bytes = PAGE_SIZE << order;
        let aligned = align_up(block, layout.align());
        debug_assert!(
            aligned + layout.size() <= block + bytes,
            "aligned pointer escaped its block"
        );

        if over_aligned {
            self.large[self.large_count] = Large {
                ptr: aligned,
                block,
                order,
            };
            self.large_count += 1;
            self.high = self.high.max(self.large_count);
        }
        self.mapped += bytes;
        self.live += bytes;
        aligned as *mut u8
    }

    fn dealloc(&mut self, ptr: usize, layout: Layout) {
        if let Some(class) = class_of(layout) {
            set_next(ptr, self.heads[class]);
            self.heads[class] = ptr;
            self.counts[class] += 1;

            let size = class_size(class);
            self.live -= size;
            self.cached += size;
            return;
        }

        // The common case, and the reason the table above cannot be filled by
        // a workload: nothing was recorded, so there is nothing to look up.
        if let Some((block, order)) = block_of(ptr, layout) {
            let bytes = PAGE_SIZE << order;
            self.mapped -= bytes;
            self.live -= bytes;
            free_pages(block, order);
            return;
        }

        let index = self.large[..self.large_count]
            .iter()
            .position(|entry| entry.ptr == ptr)
            .unwrap_or_else(|| panic!("dealloc of {ptr:#x}: not a live large allocation"));

        // Swap-remove: the table is unordered and searched linearly anyway.
        let entry = self.large[index];
        self.large[index] = self.large[self.large_count - 1];
        self.large_count -= 1;

        let bytes = PAGE_SIZE << entry.order;
        self.mapped -= bytes;
        self.live -= bytes;
        free_pages(entry.block, entry.order);
    }

    fn stats(&self) -> HeapStats {
        HeapStats {
            live: self.live,
            cached: self.cached,
            mapped: self.mapped,
        }
    }
}

fn next_of(slot: usize) -> usize {
    unsafe { (slot as *const usize).read() }
}

fn set_next(slot: usize, next: usize) {
    unsafe { (slot as *mut usize).write(next) };
}

// The `SpinLock` is the cross-core exclusion; the inner `mpos_irq::Masked<RefCell<Slab>>` only
// catches a same-core re-entry (allocation inside allocation), which is a mask's job, not a lock's
// (`docs/notes/17-smp-deferral.md`'s Rule 1 shape).
pub struct KernelHeap(Masked<RefCell<Slab>>, crate::sync::spin::SpinLock<()>);

impl KernelHeap {
    pub const fn empty() -> Self {
        Self(
            Masked::new(RefCell::new(Slab::empty())),
            crate::sync::spin::SpinLock::new(()),
        )
    }

    pub fn stats(&self) -> HeapStats {
        crate::sync::irq::with(|cs| {
            let _cross = self.1.lock();
            self.0.borrow(cs).borrow().stats()
        })
    }
}

/// Print the heap's own last words, then let the caller panic exactly as before.
///
/// One-shot on purpose: the console path is written not to allocate, but if it
/// ever did, this would be a recursion into the allocator that just failed -
/// so a second entry answers nothing and lets the panic come.
#[cfg(target_os = "none")]
/// Name the ask the machine just refused, with the figures that say which way the
/// heap was arranged when it refused (`docs/notes/` §8.0.6).
///
/// [`note_exhausted`] says the heap is out; this says *what* was being asked for
/// when it was, and how much room the machine still thought it had. A refusal that
/// does not reproduce from one boot to the next can only be named by these numbers:
/// the size says which class (a slab run, a `MAX_LARGE` entry, or a caller's own
/// `Vec`), and the frames say whether the page allocator had already given up.
#[cfg(target_os = "none")]
fn note_ask(size: usize) {
    use core::sync::atomic::{AtomicBool, Ordering};
    static ASKED: AtomicBool = AtomicBool::new(false);
    if ASKED.swap(true, Ordering::Relaxed) {
        return;
    }
    let stats = crate::mm::frame_stats();
    let mut buffer = [0u8; 96];
    let (len, _) = crate::mm::Line::new(&mut buffer)
        .text(b"mpos: allocation asked for ")
        .dec(size)
        .text(b" bytes, frames free ")
        .dec(stats.free)
        .text(b"\n")
        .finish();
    crate::console::write_bytes(&buffer[..len]);
}

fn note_exhausted(size: usize) {
    use core::sync::atomic::{AtomicBool, Ordering};
    static REPORTING: AtomicBool = AtomicBool::new(false);
    if REPORTING.swap(true, Ordering::Relaxed) {
        return;
    }
    let mut line = [0u8; 96];
    let n = super::exhaustion_line(size, &mut line);
    crate::console::write_bytes(&line[..n]);
}

/// Says why an allocation was refused, **after** the heap borrow that refused it
/// has been released - the half of the fix `docs/notes/` §4ae is about.
///
/// The line is built by [`super::large_table_full_line`] /
/// [`super::no_frames_line`] into a stack buffer and written through
/// `console::write_bytes`, which allocates nothing: this runs on the allocator's
/// own failure path, where one allocation is the difference between a message
/// and a second, silent panic on an already-held borrow.
///
/// Unlike [`note_exhausted`] this is **not** one-shot. The old prints fired every
/// time they were reached, and a boot that hits the table limit repeatedly (as a
/// program with many over-aligned requests does) would lose the count if the
/// second and later refusals went unspoken.
#[cfg(target_os = "none")]
fn say_refused(reason: Refusal) {
    let mut line = [0u8; 96];
    let n = match reason {
        Refusal::LargeTableFull { size, align } => {
            super::large_table_full_line(size, align, MAX_LARGE, &mut line)
        }
        Refusal::NoFrames { order, size } => super::no_frames_line(order, size, &mut line),
    };
    crate::console::write_bytes(&line[..n]);
}

unsafe impl GlobalAlloc for KernelHeap {
    unsafe fn alloc(&self, layout: Layout) -> *mut u8 {
        let mut refused = None;
        let ptr = crate::sync::irq::with(|cs| {
            let _cross = self.1.lock();
            self.0.borrow(cs).borrow_mut().alloc(layout, &mut refused)
        });
        // **Outside** the borrow: the line is gathered by hand and written
        // through the byte door, because a `println!` here would allocate and
        // re-enter this very function while the `RefCell` is still borrowed
        // (`docs/notes/` §4ae - the loop that finding came from).
        if let Some(reason) = refused {
            #[cfg(target_os = "none")]
            say_refused(reason);
        }
        if ptr.is_null() {
            #[cfg(target_os = "none")]
            note_ask(layout.size());
            note_exhausted(layout.size());
            return ptr;
        }
        ptr
    }

    unsafe fn dealloc(&self, ptr: *mut u8, layout: Layout) {
        crate::sync::irq::with(|cs| {
            let _cross = self.1.lock();
            self.0.borrow(cs).borrow_mut().dealloc(ptr as usize, layout)
        })
    }
}

/// One `BTreeMap` node's worth of room, which is what a new VMA description
/// actually asks the allocator for: at B = 6 a node holds at most 11 entries, so
/// 11 x (8-byte key + 72-byte `Vma`) + four child pointers + a length is 920
/// bytes, and this asks for 1024 so the allocator's own metadata fits
/// (`docs/notes/` §8.0.6).
pub(crate) const DESCRIPTION_NODE_BYTES: usize = 1024;

/// A block of heap taken so a caller can be sure the room it is about to need
/// is really there, released when the reservation is dropped.
///
/// This exists because a `BTreeMap` insert cannot hand back the node it failed
/// to get: the only place this kernel can make Linux's "try the description
/// allocation" an honest promise is *before* the insert, where a refusal can
/// still become `-ENOMEM` (`docs/notes/` §8.0.6).
///
/// **Two slots, because a split is the worst case.** [`VmaTable::split_out`]
/// takes a description out and put *two* back at most - the halves either side
/// of the hole - so the door that will split reserves for two where the door
/// that adds a fresh run reserves for one. The bound is arithmetic, not a
/// guess: a range has two ends, and clipping a description at both of them is
/// the most one description can become.
pub struct DescriptionRoom {
    first: *mut u8,
    /// The second slot, or null when only one was asked for.
    second: *mut u8,
}

impl DescriptionRoom {
    const LAYOUT: core::alloc::Layout = core::alloc::Layout::new::<[u8; DESCRIPTION_NODE_BYTES]>();
}

impl Drop for DescriptionRoom {
    fn drop(&mut self) {
        // SAFETY: each non-null slot came from `alloc::alloc::alloc` with
        // `Self::LAYOUT` in `description_rooms`, and this is the only place
        // either is freed - the reservation owns both, and nothing else may
        // name them.
        unsafe {
            if !self.first.is_null() {
                alloc::alloc::dealloc(self.first, Self::LAYOUT);
            }
            if !self.second.is_null() {
                alloc::alloc::dealloc(self.second, Self::LAYOUT);
            }
        }
    }
}

/// Take a node's worth of room, or answer `None` when the machine cannot serve
/// one more description right now.
pub(crate) fn description_room() -> Option<DescriptionRoom> {
    description_rooms(1)
}

/// Take the room for `nodes` new descriptions - one for an add, **two for a
/// split** - or answer `None` when the machine cannot serve it right now.
///
/// A **split** is why this takes a count: `munmap`, `mprotect`, `mlock` and
/// `mremap` go through [`VmaTable::split_out`], which takes a description out
/// and puts up to two back. Those doors reserved nothing at all until
/// `docs/BUGS.md` BUG-013's second half, so a table that could not get a node
/// reached the infallible allocator and stopped the machine - which is the
/// one answer Linux never gives (`mprotect` a page at `max_map_count` succeeds,
/// measured: `docs/notes/probes/probe-split-limit.c`).
///
/// The count is capped at two and a larger request is a **programming error**,
/// not a refusal: a caller that believes it will insert three descriptions has
/// mis-read the split, and answering `None` would turn that into an `ENOMEM`
/// nobody could explain.
pub(crate) fn description_rooms(nodes: usize) -> Option<DescriptionRoom> {
    assert!(
        nodes <= 2,
        "a split inserts at most two descriptions ({nodes} asked)"
    );
    let layout = DescriptionRoom::LAYOUT;
    // SAFETY: `alloc` answers a null pointer rather than aborting on failure -
    // that null IS the answer this function reports.
    let first = unsafe { alloc::alloc::alloc(layout) };
    if first.is_null() {
        return None;
    }
    let second = if nodes == 2 {
        // SAFETY: as above. A second slot that cannot be had releases the
        // first, because a reservation is all-or-nothing: half a reservation
        // is a promise the caller cannot keep.
        let block = unsafe { alloc::alloc::alloc(layout) };
        if block.is_null() {
            unsafe { alloc::alloc::dealloc(first, layout) };
            return None;
        }
        block
    } else {
        core::ptr::null_mut()
    };
    Some(DescriptionRoom { first, second })
}
