//! The processors the firmware's MADT names.
//!
//! Only the list leaves this module: which of them this kernel runs, and what
//! to do about the rest, is [`crate::smp`]'s question. The MADT is the one
//! description of the machine's own CPUs on x86_64 - the ACPI namespace's
//! `_MAT` objects say the same thing in a form that needs the AML interpreter,
//! which this kernel does not carry - and the enabled flag is the firmware's
//! own "this one may be started".

use alloc::vec::Vec;
use mpos_bootinfo::BootInfo;

/// A started processor's answer: it stores this in its own cookie word.
const COOKIE: u16 = 0x5A5A;
/// Where the per-processor cookie words sit inside the trampoline page.
const COOKIE_BASE: usize = 0x100;

/// A delay with no scheduler under it: `devices()` runs before one exists.
fn spin_nanos(nanos: u64) {
    let start = crate::hal::since_boot_nanos();
    while crate::hal::since_boot_nanos().wrapping_sub(start) < nanos {
        core::hint::spin_loop();
    }
}

/// Wake every processor the firmware lists except the boot processor, and
/// leave each one parked in real mode with interrupts off.
///
/// This is the first rung of tier 1's AP bring-up, not the last: what it
/// proves is the part nothing below it can - that an INIT/SIPI pair actually
/// reaches each core, and that a page below 1 MiB can carry the stub a new
/// core begins executing. **The processor does not enter the kernel**: it
/// writes one cookie and halts, in 16-bit real mode with paging off, so it
/// owns no stack, no context and no scheduler state. Giving it long mode, a
/// stack and a place to run is the next slice.
///
/// The stub is hand-assembled because it is the only code in this kernel that
/// must be 16-bit and position-independent within a page:
///
/// ```text
///  FA              cli
///  31 C0           xor ax, ax
///  8E D8           mov ds, ax
///  B8 seg          mov ax, seg            ; the page's own paragraph
///  8E C0           mov es, ax
///  B8 5A 5A        mov ax, 0x5A5A
///  26 A3 off       mov [es:off], ax       ; this processor's cookie
///  F4              hlt
///  EB FE           jmp $-2                ; a wake with no interrupt falls back
/// ```
pub fn start(processors: &[u32], boot: u32) -> usize {
    let others = processors.iter().filter(|id| **id != boot).count();
    if others == 0 {
        return 0;
    }
    let Some(page) = crate::hal::kernel::alloc_frames(0) else {
        super::print_args(format_args!("smp: no frame for a startup trampoline\n"));
        return 0;
    };
    // A real-mode fetch reaches the first megabyte only, so the stub's page
    // must live there; a frame anywhere else cannot be reached by a SIPI.
    if page >= 0x10_0000 || page & 0xfff != 0 {
        crate::hal::kernel::free_frames(page, 0);
        super::print_args(format_args!(
            "smp: no page below 1 MiB for a startup trampoline; {} processor(s) stay parked\n",
            others
        ));
        return 0;
    }
    let vector = (page >> 12) as u8;
    let segment = (page >> 4) as u16;
    let at = crate::hal::phys_to_virt(page) as *mut u8;
    unsafe { core::ptr::write_bytes(at.add(COOKIE_BASE), 0, 64) };

    let mut arrived = 0usize;
    for (n, id) in processors.iter().filter(|id| **id != boot).enumerate() {
        let offset = (COOKIE_BASE + n * 2) as u16;
        let code: [u8; 20] = [
            0xFA,
            0x31,
            0xC0,
            0x8E,
            0xD8,
            0xB8,
            segment as u8,
            (segment >> 8) as u8,
            0x8E,
            0xC0,
            0xB8,
            0x5A,
            0x5A,
            0x26,
            0xA3,
            offset as u8,
            (offset >> 8) as u8,
            0xF4,
            0xEB,
            0xFE,
        ];
        unsafe { core::ptr::copy_nonoverlapping(code.as_ptr(), at, code.len()) };
        super::lapic::send_ipi(*id as u8, super::lapic::IPI_INIT_ASSERT);
        spin_nanos(10_000_000);
        super::lapic::send_ipi(*id as u8, super::lapic::startup_ipi(vector));
        spin_nanos(200_000);
        super::lapic::send_ipi(*id as u8, super::lapic::startup_ipi(vector));
        let deadline = crate::hal::since_boot_nanos().saturating_add(200_000_000);
        loop {
            let cookie =
                unsafe { core::ptr::read_volatile(at.add(COOKIE_BASE + n * 2) as *const u16) };
            if cookie == COOKIE {
                arrived += 1;
                break;
            }
            if crate::hal::since_boot_nanos() >= deadline {
                super::print_args(format_args!(
                    "smp: processor {} did not answer its startup interrupt\n",
                    id
                ));
                break;
            }
            core::hint::spin_loop();
        }
    }
    super::print_args(format_args!(
        "smp: {} of {} application processor(s) started and parked in real mode (tier 1's next slice gives them long mode)\n",
        arrived, others
    ));
    arrived
}

/// Every processor the machine's MADT marks enabled, in table order.
///
/// The boot processor is first: the MADT lists the processor the firmware is
/// running on as its first enabled entry on this machine's firmware, and the
/// kernel's registry treats entry 0 as "the one that reached `_start`".
pub fn processors(info: &BootInfo) -> Vec<u32> {
    let Some(table) = super::acpi::find_table(info, mpos_acpi::MADT_SIGNATURE) else {
        return Vec::new();
    };
    let Some(madt) = mpos_acpi::parse_madt(table) else {
        return Vec::new();
    };
    madt.lapics
        .iter()
        .filter(|lapic| lapic.flags & mpos_acpi::MADT_LAPIC_ENABLED != 0)
        .map(|lapic| lapic.apic_id)
        .collect()
}
