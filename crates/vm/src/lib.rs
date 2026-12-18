//! What the kernel maps, independent of how any architecture maps it.
//!
//! The page-table *format* belongs to `arch`. The *plan* - which virtual ranges
//! point at which physical ranges, with which permissions - is the same idea on
//! every architecture, so it lives here and is unit-tested on the host. A port
//! consumes a list of [`Mapping`]s and does not get to invent policy.
//!
//! A leaf crate, and the reason is the seam: [`Mapping`], [`MapFlags`],
//! [`MapError`] and [`KernelSections`] are the vocabulary `hal::Paging` and
//! `hal::AddressSpaceOps` are written in. The kernel owns what a mapping *is*
//! and the machine owns how one is made, so once the machine layer is a crate of
//! its own this vocabulary has to be below both of them (`NOTES.md` §14 S2b).
//! The page arithmetic goes with it rather than staying with the frame
//! allocator: `PAGE_SIZE` is what makes a [`Mapping`] page-granular, and a
//! caller cannot check one without it.
//!
//! What stays in the kernel is everything that *acts*: `mm` turns this plan into
//! mappings in a live address space, and `mm::pframe` decides which frame backs
//! one. Nothing here allocates a frame or touches a page table.

#![no_std]

extern crate alloc;

use alloc::vec::Vec;
use bitflags::bitflags;
use core::fmt;
use core::ops::Range;

use mpos_bootinfo::BootInfo;

pub const PAGE_SHIFT: usize = 12;
pub const PAGE_SIZE: usize = 1 << PAGE_SHIFT;

/// Which synchronous exception a machine took, in the kernel's vocabulary.
///
/// A machine knows *what happened* - an IDT vector on x86_64, an `ESR_EL1`
/// exception class on aarch64 - and that word is its own; what the ABI says
/// about it is the kernel's, so this enum is the *identification* and the
/// signal table stays in one place (`sched::signal::fault_record`).
///
/// It lives in this leaf rather than beside the fault seam because both halves
/// of that seam must name it: `arch` produces a `FaultKind` from a vector or an
/// `ESR_EL1` class, and `sched::signal` - which is host-compiled, so it cannot
/// name anything in `arch` - turns one into a signal. A leaf crate is the only
/// place both sides can reach (`NOTES.md` §14 S2b, the same reason `MapFlags`
/// is here rather than in `mm`).
///
/// It exists because the seam used to take an x86_64 vector number: the whole
/// per-vector policy in `send_fault_signal` was the literal `vector == 14`, so
/// the second machine had no way to describe its faults through the same door
/// and answered every one of them with a hardcoded `SIGSEGV` and no record at
/// all (`docs/notes/` §6.165). Naming the exception instead of numbering it is
/// what lets one table serve both machines.
///
/// The classes are the ones an ABI signal hangs off, not the ones a machine
/// happens to raise: an `#AC` and an unaligned-trapping access are the same row
/// here, and so are an `#GP` and aarch64's catch-all.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum FaultKind {
    /// An integer divide by zero: `SIGFPE`/`FPE_INTDIV`.
    Divide,
    /// A breakpoint instruction the process executed (`int3`, `brk`):
    /// `SIGTRAP`/`SI_KERNEL`, with no faulting address.
    Breakpoint,
    /// An instruction this machine cannot execute (`ud2`, an unhandled system
    /// register): `SIGILL`/`ILL_ILLOPN`.
    InvalidOpcode,
    /// A hardware watchpoint or execution breakpoint a tracer armed fired:
    /// `SIGTRAP` with `TRAP_HWBKPT` (4) and `si_addr` the address that
    /// triggered it. x86_64 reaches this through its `#DB` door, which builds
    /// the record itself; aarch64's watchpoint/breakpoint exception classes
    /// name this kind directly.
    HwBreakpoint,
    /// An access to an address no mapping permits, or that no mapping
    /// describes: `SIGSEGV`, with the code the *mapping* answers.
    Page,
    /// An unaligned access the machine was asked to check: `SIGBUS`.
    Alignment,
    /// A page **wholly past the end of the object** that was mapped: `SIGBUS`
    /// with `si_code` `BUS_ADRERR`, and `si_addr` the faulting address.
    ///
    /// This is the one row here that is not the machine's word for a trap - no
    /// vector and no `ESR_EL1` class produces it. It exists because the answer
    /// is a fact about the **object** the faulting page belongs to, which the
    /// fault path learns from `mm::vma::MappedObject` and nowhere else; giving
    /// it a row in this same table is what lets one delivery path serve it on
    /// both machines without either port growing a second copy of the signal
    /// decision.
    ///
    /// Measured on Linux 7.2.11 (the p.c/scope.c probes), and the row
    /// is *not* "a SIGBUS for a bad page" in general: a page wholly past EOF of
    /// a private **or** shared mapping of a regular file is `SIGBUS`
    /// `BUS_ADRERR` (2), and so is one of a `memfd`; a byte inside the file's
    /// last partial page but past its data reads zero with no fault at all; and
    /// a System V segment's past-end page reads zeros and refuses a write with
    /// `SIGSEGV`, which is the row `Page` already carries. The split is the
    /// object's, which is why the object answers it.
    ObjectEnd,
    /// A page **inside** the object whose read failed: `SIGBUS` with `si_code`
    /// `BUS_ADRERR`, the *same* record [`FaultKind::ObjectEnd`] carries.
    ///
    /// That equality is measured, not assumed. Linux 7.3.6, a FUSE volume
    /// whose second page answers `EIO`: a private read, a private write and a
    /// shared read all raise `SIGBUS` `si_code=2` at the page's address
    /// (`docs/notes/probes/probe-sigbus-eio.c`). `BUS_OBJERR` (3) is real in
    /// Linux's headers but is *not* the code a failed page read produces here,
    /// and this tree's own comments had argued the opposite - which is why the
    /// failed read used to be answered `SIGSEGV` (`docs/BUGS.md` BUG-001).
    ///
    /// It stays a separate kind from `ObjectEnd` even though the signal and
    /// `si_code` are the same, because the two facts are different: one says
    /// the object is shorter than the page, the other says the object is
    /// damaged. If a future `si_code` tells them apart there is one place to
    /// change, and until then a reader of the fault path is told which one
    /// happened - the difference a `dmesg` line or a `strace` cannot show.
    ReadFailed,
    /// A synchronous exception with no ABI signal of its own: `SIGSEGV`, code
    /// `SI_KERNEL`. This is the bucket a `#GP`/`#NP`/`#SS` and every class a
    /// port does not recognise land in, because a fault path that could fail to
    /// name a signal would be worse than one that reports a memory fault for a
    /// trap it does not know.
    Other,
}

/// Round `value` up to a multiple of `align`, which must be a power of two.
///
/// ```
/// use mpos_vm::{PAGE_SIZE, align_down, align_up};
///
/// assert_eq!(align_up(0x1234, PAGE_SIZE), 0x2000);
/// assert_eq!(align_down(0x1234, PAGE_SIZE), 0x1000);
/// // An aligned value moves nowhere:
/// assert_eq!(align_up(0x2000, PAGE_SIZE), 0x2000);
/// ```
pub const fn align_up(value: usize, align: usize) -> usize {
    (value + align - 1) & !(align - 1)
}

/// Round `value` down to a multiple of `align`, which must be a power of two.
pub const fn align_down(value: usize, align: usize) -> usize {
    value & !(align - 1)
}

bitflags! {
    /// Page permissions. A bit that is absent is a restriction: no `WRITE` means
    /// read-only, no `EXEC` means not executable, no `USER` means kernel-only.
    ///
    /// `COW` is not a hardware permission: it says the mapping is *logically*
    /// writable but has been downgraded to read-only so that `fork` can share
    /// the frame. It travels with `WRITE` rather than replacing it when a walk
    /// reports a page, because a fork has to know the difference between a page
    /// neither process may ever write - program text - and one that is merely
    /// waiting for its first write to be copied.
    #[derive(Clone, Copy, PartialEq, Eq)]
    pub struct MapFlags: u8 {
        const READ  = 1 << 0;
        const WRITE = 1 << 1;
        const EXEC  = 1 << 2;
        const USER  = 1 << 3;
        const COW   = 1 << 4;
    }
}

impl MapFlags {
    /// The four bits that are real page permissions. `COW` is deliberately not
    /// among them: a walk of the hardware bits reports what the CPU enforces,
    /// and a copy-on-write page is enforced as read-only whether or not it will
    /// later be copied. Callers that need the state ask for it by name.
    ///
    /// ```
    /// use mpos_vm::MapFlags;
    ///
    /// // COW is deliberately outside PERM: a hardware walk reports what the CPU
    /// // enforces, and a COW page is enforced as read-only.
    /// assert!(!MapFlags::PERM.contains(MapFlags::COW));
    /// let cow = MapFlags::READ | MapFlags::WRITE | MapFlags::COW;
    /// assert_eq!(cow.intersection(MapFlags::PERM), MapFlags::READ | MapFlags::WRITE);
    /// ```
    pub const PERM: MapFlags = MapFlags::READ
        .union(MapFlags::WRITE)
        .union(MapFlags::EXEC)
        .union(MapFlags::USER);
}

impl fmt::Debug for MapFlags {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        for (flag, letter) in [
            (MapFlags::READ, 'r'),
            (MapFlags::WRITE, 'w'),
            (MapFlags::EXEC, 'x'),
        ] {
            write!(f, "{}", if self.contains(flag) { letter } else { '-' })?;
        }
        if self.contains(MapFlags::USER) {
            write!(f, "u")?;
        }
        if self.contains(MapFlags::COW) {
            write!(f, "c")?;
        }
        Ok(())
    }
}

/// One page-granular region of the virtual address space and what backs it.
#[derive(Clone, Copy, PartialEq, Eq)]
pub struct Mapping {
    pub virt: usize,
    pub phys: usize,
    pub length: usize,
    pub flags: MapFlags,
}

impl Mapping {
    pub fn end(&self) -> usize {
        self.virt + self.length
    }

    /// A mapping covers its half-open range `[virt, end)`: the first page is
    /// inside, the byte at `end()` belongs to whatever comes next.
    pub fn covers(&self, virt: usize) -> bool {
        self.virt <= virt && virt < self.end()
    }

    /// Physical address this mapping gives `virt`, which it must cover.
    pub fn phys_of(&self, virt: usize) -> usize {
        self.phys + (virt - self.virt)
    }

    pub fn is_page_granular(&self) -> bool {
        self.virt.is_multiple_of(PAGE_SIZE)
            && self.phys.is_multiple_of(PAGE_SIZE)
            && self.length.is_multiple_of(PAGE_SIZE)
    }
}

impl fmt::Debug for Mapping {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(
            f,
            "[{:016x}..{:016x}) -> {:016x} {:?}",
            self.virt,
            self.end(),
            self.phys,
            self.flags
        )
    }
}

/// Why a request to map one page was not carried out.
///
/// The two answers are different facts about different things, and a caller has
/// to be able to tell them apart: **`PageTaken`** is about the *address* (the
/// caller asked for one something else already answers to), while **`NoFrame`**
/// is about the *machine* (the page tables grew a level and the frame allocator
/// had nothing to give). Collapsing them was a real defect, not a tidiness
/// question: `mmap` answered `EEXIST` for a machine that was out of frames
/// (`docs/notes/` §8.0), so the caller retried an address that was free on a
/// machine that had no memory, and the path that would have answered `ENOMEM`
/// never ran.
///
/// It lives beside [`Mapping`]/[`MapFlags`] rather than in the machine layer
/// because it is part of what a mapping operation *is*, so the HAL's paging
/// trait can name the error without speaking x86.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MapError {
    /// A page at that address was already spoken for. The kernel's own plan
    /// asserts on that instead (see `AddressSpace::map`): a collision there is a
    /// bug in the plan, while one here is an ordinary request from a process.
    PageTaken,
    /// Mapping the page needed an intermediate page-table frame and the machine
    /// had none. The kernel's own plan panics on that instead, because a kernel
    /// that cannot build its tables has nothing left to answer with; a
    /// process's request is answerable, so it is answered.
    NoFrame,
}

/// Where the linker put the kernel image, as virtual addresses. The architecture
/// port fills this in from its linker symbols.
#[derive(Clone, Debug)]
pub struct KernelSections {
    /// Executable code.
    pub text: Range<usize>,
    /// Constants.
    pub rodata: Range<usize>,
    /// Writable data and BSS, up to the end of the image.
    pub data: Range<usize>,
}

/// Every mapping a kernel address space needs, in installation order.
///
/// The plan is a set of disjoint page-granular ranges: an architecture port can
/// install it entry by entry without ever meeting a page it already mapped.
pub fn kernel_mappings(info: &BootInfo, sections: &KernelSections) -> Vec<Mapping> {
    // The direct map covers *all* physical memory, not just the allocatable
    // parts: the bootloader's stack, its page tables and the framebuffer all have
    // to stay reachable while we are still running on them.
    let direct = MapFlags::READ | MapFlags::WRITE;
    let mut mappings = Vec::new();
    for region in info.regions() {
        let start = align_down(region.base, PAGE_SIZE);
        let end = align_up(region.end(), PAGE_SIZE);
        if end > start {
            mappings.push(Mapping {
                virt: info.phys_to_virt(start),
                phys: start,
                length: end - start,
                flags: direct,
            });
        }
    }

    // Rounding outward makes neighbouring regions collide on any page they share,
    // so fold each entry into its predecessor once the list is ordered. They
    // cannot disagree: every direct-map entry has the same flags, and the virtual
    // address is a fixed offset from the physical one, so a merged run still
    // translates one page to exactly one frame.
    mappings.sort_unstable_by_key(|m| m.virt);
    let mut runs: Vec<Mapping> = Vec::with_capacity(mappings.len());
    for mapping in mappings {
        match runs.last_mut() {
            Some(last) if mapping.virt <= last.end() => {
                last.length = last.end().max(mapping.end()) - last.virt;
            }
            _ => runs.push(mapping),
        }
    }

    // Then the kernel image at its own virtual base, one mapping per section so
    // that nothing ends up both writable and executable. Page-aligning text pulls
    // in the ELF headers, which share its first page.
    let image = [
        (&sections.text, MapFlags::READ | MapFlags::EXEC),
        (&sections.rodata, MapFlags::READ),
        (&sections.data, MapFlags::READ | MapFlags::WRITE),
    ];
    for (range, flags) in image {
        let start = align_down(range.start, PAGE_SIZE);
        let end = align_up(range.end, PAGE_SIZE);
        if end > start {
            runs.push(Mapping {
                virt: start,
                phys: image_phys(info, start),
                length: end - start,
                flags,
            });
        }
    }

    runs
}

/// Physical address of a kernel-image virtual address. The image is loaded
/// contiguously, so the two bases differ by a constant.
fn image_phys(info: &BootInfo, virt: usize) -> usize {
    virt - info.kernel_virt_base + info.kernel_phys_base
}

#[cfg(test)]
mod tests {
    use super::*;
    use mpos_bootinfo::{MAX_MEM_REGIONS, MemKind, MemRegion};

    const HHDM: usize = 0xffff_8000_0000_0000;
    const IMAGE_VIRT: usize = 0xffff_ffff_8000_0000;
    const IMAGE_PHYS: usize = 0x0000_0000_0100_0000;

    /// A memory map shaped like the one QEMU produces, including two regions that
    /// share a page so the direct map has to cope with rounding them outward.
    fn boot_info() -> BootInfo {
        let mut info = BootInfo {
            hhdm_offset: HHDM,
            kernel_phys_base: IMAGE_PHYS,
            kernel_virt_base: IMAGE_VIRT,
            bootloader_name: "host-test",
            bootloader_version: "0",
            initramfs: None,
            cmdline: "",
            // The host has no loader, so no boot stack and no canary to point
            // at. Zero is how the handoff spells "the loader planted none".
            boot_stack_base: 0,
            // And no firmware to publish a device tree, nor an ACPI root
            // pointer for one to be found through.
            dtb: None,
            rsdp_phys: 0,
            framebuffer: None,
            regions: [MemRegion {
                base: 0,
                length: 0,
                kind: MemKind::Reserved,
            }; MAX_MEM_REGIONS],
            region_count: 0,
        };

        let regions = [
            (0x1000, 0x51000, MemKind::BootloaderReclaimable),
            (0x52000, 0x9f800, MemKind::Usable),
            (0x9f800, 0xa0000, MemKind::Reserved),
            (IMAGE_PHYS, IMAGE_PHYS + 0x29000, MemKind::KernelAndModules),
        ];
        for (base, end, kind) in regions {
            info.regions[info.region_count] = MemRegion {
                base,
                length: end - base,
                kind,
            };
            info.region_count += 1;
        }
        info
    }

    /// Sections laid out the way the linker script lays them out: page-aligned
    /// boundaries, text starting one header's worth of bytes into the image.
    fn sections() -> KernelSections {
        KernelSections {
            text: IMAGE_VIRT + 0x190..IMAGE_VIRT + 0x4000,
            rodata: IMAGE_VIRT + 0x4000..IMAGE_VIRT + 0x6000,
            data: IMAGE_VIRT + 0x6000..IMAGE_VIRT + 0x29000,
        }
    }

    #[test]
    fn every_mapping_is_page_granular() {
        for mapping in kernel_mappings(&boot_info(), &sections()) {
            assert!(
                mapping.is_page_granular(),
                "{mapping:?} is not page-aligned on all three fields"
            );
            assert!(mapping.length > 0, "{mapping:?} is empty");
        }
    }

    #[test]
    fn nothing_is_both_writable_and_executable() {
        for mapping in kernel_mappings(&boot_info(), &sections()) {
            assert!(
                !mapping.flags.contains(MapFlags::WRITE | MapFlags::EXEC),
                "{mapping:?} violates W^X"
            );
            assert!(
                !mapping.flags.contains(MapFlags::USER),
                "{mapping:?} is reachable from user mode"
            );
        }
    }

    #[test]
    fn no_two_entries_cover_the_same_page() {
        let info = boot_info();
        let mappings = kernel_mappings(&info, &sections());

        // Two regions share a page, so the direct map really did have to merge
        // something; without this the loop below could pass by never overlapping.
        let rounded: Vec<(usize, usize)> = info
            .regions()
            .iter()
            .map(|r| (align_down(r.base, PAGE_SIZE), align_up(r.end(), PAGE_SIZE)))
            .collect();
        let shared = rounded.iter().enumerate().any(|(i, &(start, end))| {
            rounded[i + 1..]
                .iter()
                .any(|&(other, other_end)| start < other_end && other < end)
        });
        assert!(shared, "the memory map no longer shares a page");

        for (i, a) in mappings.iter().enumerate() {
            for b in &mappings[i + 1..] {
                assert!(
                    a.end() <= b.virt || b.end() <= a.virt,
                    "{a:?} and {b:?} overlap"
                );
            }
        }
    }

    #[test]
    fn the_kernel_image_is_mapped_with_per_section_permissions() {
        let mappings = kernel_mappings(&boot_info(), &sections());
        let sections = sections();

        let at = |virt: usize| {
            *mappings
                .iter()
                .find(|m| m.covers(virt))
                .unwrap_or_else(|| panic!("nothing maps {virt:#x}"))
        };

        // Text shares its first page with the ELF headers, so the mapping starts
        // at the image base rather than at __text_start.
        let text = at(sections.text.start);
        assert_eq!(text.virt, IMAGE_VIRT);
        assert_eq!(text.phys, IMAGE_PHYS);
        assert_eq!(text.flags, MapFlags::READ | MapFlags::EXEC);

        assert_eq!(at(sections.rodata.start).flags, MapFlags::READ);

        let data = at(sections.data.start);
        assert_eq!(data.flags, MapFlags::READ | MapFlags::WRITE);
        assert_eq!(data.end(), IMAGE_VIRT + 0x29000);

        // The image is loaded contiguously, so every mapping keeps that offset.
        for mapping in mappings.iter().filter(|m| m.virt >= IMAGE_VIRT) {
            assert_eq!(mapping.virt - IMAGE_VIRT, mapping.phys - IMAGE_PHYS);
        }
    }

    #[test]
    fn the_direct_map_covers_all_physical_memory() {
        let info = boot_info();
        let mappings = kernel_mappings(&info, &sections());

        // Reserved and bootloader memory must be reachable too: the bootloader's
        // stack lives there and we are still running on it.
        for region in info.regions() {
            let page = align_down(region.base, PAGE_SIZE);
            let mapping = mappings
                .iter()
                .find(|m| m.covers(info.phys_to_virt(page)))
                .unwrap_or_else(|| panic!("nothing maps region {region:?}"));
            assert_eq!(mapping.flags, MapFlags::READ | MapFlags::WRITE);
            assert_eq!(mapping.phys_of(info.phys_to_virt(page)), page);
        }
    }
}
