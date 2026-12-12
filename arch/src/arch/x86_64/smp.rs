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

/// A delay with no scheduler under it: `devices()` runs before one exists.
fn spin_nanos(nanos: u64) {
    let start = crate::hal::since_boot_nanos();
    while crate::hal::since_boot_nanos().wrapping_sub(start) < nanos {
        core::hint::spin_loop();
    }
}

core::arch::global_asm!(
    r#"
.section .rodata
.balign 16
.globl mpos_ap_stub_start
mpos_ap_stub_start:
    .code16
    jmp mpos_ap_stub_code
/* The data block sits at fixed page offsets, so the instructions below can
   name them with literals: a memory operand cannot subtract two symbols, and
   this page must not move when the code after it grows. */
.balign 16
mpos_ap_stub_gdtptr:
    .word 31
    .long 0
mpos_ap_stub_cr3:
    .long 0
mpos_ap_stub_stack:
    .quad 0
mpos_ap_stub_entry:
    .quad 0
mpos_ap_stub_cpu:
    .long 0
mpos_ap_stub_cookie:
    .long 0
.balign 8
mpos_ap_stub_gdt:
    .quad 0x0000000000000000
    .quad 0x00CF9A000000FFFF
    .quad 0x00CF92000000FFFF
    .quad 0x00AF9A000000FFFF
.balign 16
.space 32
mpos_ap_stub_code:
    .code16
    cli
    xor ax, ax
    mov ss, ax
mpos_ap_stub_seg_insn:
    mov ax, 0x1d00
    mov ds, ax
    mov bx, 0x2e
    mov word ptr [bx], 2
    mov bx, 0x10
    lgdt [bx]
mpos_ap_stub_page_insn:
    mov ebx, 0x00100000
    mov eax, cr0
    or eax, 1
    mov cr0, eax
    .byte 0xEA
    .word mpos_ap_stub_pm32 - mpos_ap_stub_start
    .word 0x08
    .code32
mpos_ap_stub_pm32:
    mov ax, 0x10
    mov ds, ax
    mov es, ax
    mov ss, ax
    mov eax, [ebx + 22]
    mov cr3, eax
    mov eax, cr4
    or eax, 0x20
    mov cr4, eax
    mov ecx, 0xC0000080
    rdmsr
    bts eax, 8
    bts eax, 11
    wrmsr
    mov eax, cr0
    bts eax, 31
    // Write protection, as the boot core's `Paging::install` sets it: without
    // it a ring-0 write ignores a read-only leaf, and the kernel's own writes
    // to a copy-on-write page (CLONE_CHILD_SETTID, a signal frame) land in the
    // frame the other process still maps (`docs/notes/` §17, `t-clone`).
    bts eax, 16
    mov cr0, eax
    .byte 0xEA
mpos_ap_stub_lm64_off:
    .long 0
    .word 0x18
    .code64
mpos_ap_stub_lm64:
    mov rsp, [rbx + 26]
    mov dword ptr [rbx + 46], 1
    mov edi, [rbx + 42]
    mov rax, [rbx + 34]
    call rax
2:
    cli
    hlt
    jmp 2b
.globl mpos_ap_stub_end
mpos_ap_stub_end:
.section .text
"#
);

unsafe extern "C" {
    static mpos_ap_stub_start: u8;
    static mpos_ap_stub_end: u8;
    static mpos_ap_stub_page_insn: u8;
    static mpos_ap_stub_seg_insn: u8;
    static mpos_ap_stub_gdtptr: u8;
    static mpos_ap_stub_cr3: u8;
    static mpos_ap_stub_stack: u8;
    static mpos_ap_stub_entry: u8;
    static mpos_ap_stub_cpu: u8;
    static mpos_ap_stub_cookie: u8;
    static mpos_ap_stub_lm64: u8;
    static mpos_ap_stub_lm64_off: u8;
    static mpos_ap_stub_gdt: u8;
    static mpos_ap_stub_code: u8;
}

fn stub_off(label: *const u8) -> usize {
    let base = core::ptr::addr_of!(mpos_ap_stub_start) as usize;
    label as usize - base
}

/// Wake-ups each core has answered, keyed by its APIC id.
static WORK: [core::sync::atomic::AtomicU32; 256] =
    [const { core::sync::atomic::AtomicU32::new(0) }; 256];

pub fn note_interrupt() {
    WORK[super::lapic::hardware_id() as usize].fetch_add(1, core::sync::atomic::Ordering::Release);
}

pub fn work_count(id: u32) -> u32 {
    WORK[(id & 0xff) as usize].load(core::sync::atomic::Ordering::Acquire)
}

/// Wake one core with the posted-work vector.
pub fn wake_core(id: u32) -> bool {
    if id == super::lapic::hardware_id() as u32 {
        return false;
    }
    super::lapic::send_ipi(id as u8, super::lapic::IPI_VECTOR as u32);
    true
}

pub fn wake_all(processors: &[u32], boot: u32) -> usize {
    let mut sent = 0;
    for &id in processors {
        if id == boot {
            continue;
        }
        super::lapic::send_ipi(id as u8, super::lapic::IPI_VECTOR as u32);
        sent += 1;
    }
    sent
}

/// The assembly above addresses its data block with literal offsets (a memory
/// operand cannot subtract two symbols), so the layout is a contract: if a
/// field moves, the stub reads the wrong word. These are checked once, on the
/// machine, before a core is woken.
fn check_stub_layout() {
    assert_eq!(stub_off(core::ptr::addr_of!(mpos_ap_stub_gdtptr)), 16);
    assert_eq!(stub_off(core::ptr::addr_of!(mpos_ap_stub_cr3)), 22);
    assert_eq!(stub_off(core::ptr::addr_of!(mpos_ap_stub_stack)), 26);
    assert_eq!(stub_off(core::ptr::addr_of!(mpos_ap_stub_entry)), 34);
    assert_eq!(stub_off(core::ptr::addr_of!(mpos_ap_stub_cpu)), 42);
    assert_eq!(stub_off(core::ptr::addr_of!(mpos_ap_stub_cookie)), 46);
    assert_eq!(stub_off(core::ptr::addr_of!(mpos_ap_stub_gdt)), 56);
    assert_eq!(stub_off(core::ptr::addr_of!(mpos_ap_stub_seg_insn)), 0x85);
    assert_eq!(stub_off(core::ptr::addr_of!(mpos_ap_stub_code)), 128);
}

fn write_at(page: usize, offset: usize, bytes: &[u8]) {
    let at = (crate::hal::phys_to_virt(page) + offset) as *mut u8;
    unsafe { core::ptr::copy_nonoverlapping(bytes.as_ptr(), at, bytes.len()) };
}

/// Wake every processor the firmware lists except the boot processor and give
/// each one long mode, its own stack, and a kernel function to run.
///
/// The stub is the only code in this kernel that must be 16-bit and
/// position-independent inside one page: a SIPI drops a core into real mode at
/// `vector << 12`, with paging off and no GDT of ours. It sets a flat GDT,
/// turns on PAE/LME/NXE and the kernel's own CR3, then jumps into 64-bit code
/// at the *same page mapped at the same address* (the one identity mapping
/// `paging::map_identity_exec` leaves behind), loads this processor's stack out
/// of HHDM and calls `entry(id)`. From that call on the processor is running
/// kernel Rust; the function marks it online and parks it, so what is proved
/// is that every core can reach kernel code on its own stack - the remaining
/// tier-1 work is giving the parked core work, not waking it.
///
/// # Safety
///
/// `entry` must be a `extern "C" fn(u64) -> !` in the kernel's own address
/// space that runs with interrupts off, takes no locks a parked task could
/// hold, and never returns.
/// Pages per application processor's own stack, as a power of two: 16 KiB, the
/// same size a task's stack gets.
const AP_STACK_ORDER: usize = 2;
const AP_STACK_BYTES: usize = mpos_vm::PAGE_SIZE << AP_STACK_ORDER;

pub fn start(processors: &[u32], boot: u32, entry: usize) -> usize {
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
    check_stub_layout();
    let stub = core::ptr::addr_of!(mpos_ap_stub_start);
    let stub_end = core::ptr::addr_of!(mpos_ap_stub_end);
    let length = stub_off(stub_end);
    let gdt = crate::hal::phys_to_virt(page) as *mut u8;
    unsafe { core::ptr::copy_nonoverlapping(stub, gdt, length) };
    // The one self-address the stub has to be told.
    write_at(
        page,
        stub_off(core::ptr::addr_of!(mpos_ap_stub_page_insn)) + 2,
        &(page as u32).to_le_bytes(),
    );
    write_at(
        page,
        stub_off(core::ptr::addr_of!(mpos_ap_stub_gdtptr)) + 2,
        &((page + stub_off(core::ptr::addr_of!(mpos_ap_stub_gdt))) as u32).to_le_bytes(),
    );
    // The real-mode entry segment: DS := page >> 4, so the stub reaches its own
    // page with a 16-bit offset.
    write_at(
        page,
        stub_off(core::ptr::addr_of!(mpos_ap_stub_seg_insn)) + 1,
        &((page >> 4) as u16).to_le_bytes(),
    );
    // The protected-mode code segment keeps the page as its base: with paging
    // still off, the far jump that turns PE on carries a 16-bit offset, and an
    // offset alone cannot reach a page above 64 KiB.
    let code32 = stub_off(core::ptr::addr_of!(mpos_ap_stub_gdt)) + 8;
    write_at(
        page,
        code32 + 2,
        &[
            (page & 0xff) as u8,
            ((page >> 8) & 0xff) as u8,
            ((page >> 16) & 0xff) as u8,
        ],
    );
    write_at(page, code32 + 7, &[0u8]);
    write_at(
        page,
        stub_off(core::ptr::addr_of!(mpos_ap_stub_lm64_off)),
        &((page + stub_off(core::ptr::addr_of!(mpos_ap_stub_lm64))) as u32).to_le_bytes(),
    );
    write_at(
        page,
        stub_off(core::ptr::addr_of!(mpos_ap_stub_cr3)),
        &(super::paging::kernel_root() as u32).to_le_bytes(),
    );
    super::print_args(format_args!("smp: trampoline page {:#x}\n", page));
    super::paging::map_identity_exec(page);
    let hhdm = crate::hal::direct_map_offset();
    let vector = (page >> 12) as u8;

    // One INIT for every application processor, then a startup request to each
    // in turn (Intel MP 1.4 step B.4.3, and the shape a per-core INIT cannot
    // replace: an INIT delivered to one core in the loop left the cores already
    // started deaf to every later interrupt - measured, 1 of 3 answered, with
    // their heartbeat counters frozen). Assert the level, wait the spec's 10 ms,
    // deassert it, then the SIPIs below.
    super::lapic::send_ipi(0, super::lapic::IPI_INIT_ASSERT);
    spin_nanos(10_000_000);
    super::lapic::send_ipi(0, super::lapic::IPI_INIT_DEASSERT);
    spin_nanos(2_000_000);

    let mut arrived = 0usize;
    for id in processors.iter().filter(|id| **id != boot) {
        // A task-sized stack, not one page: the core parks on this stack, then
        // runs its scheduler loop on it until the first switch hands it a
        // task's. One page was enough to reach the park and not enough to hold
        // the scheduler's own call chain, which is how an application
        // processor died of a null fetch inside the panic printer instead of
        // reporting the overflow (`docs/notes/` §15.52).
        let Some(stack) = crate::hal::kernel::alloc_frames(AP_STACK_ORDER) else {
            break;
        };
        super::print_args(format_args!(
            "smp: bootstrap stack for {id} at {:#x}..{:#x}\n",
            stack,
            stack + AP_STACK_BYTES
        ));
        write_at(
            page,
            stub_off(core::ptr::addr_of!(mpos_ap_stub_stack)),
            &((hhdm + stack + AP_STACK_BYTES) as u64).to_le_bytes(),
        );
        write_at(
            page,
            stub_off(core::ptr::addr_of!(mpos_ap_stub_entry)),
            &(entry as u64).to_le_bytes(),
        );
        write_at(
            page,
            stub_off(core::ptr::addr_of!(mpos_ap_stub_cpu)),
            &id.to_le_bytes(),
        );
        write_at(
            page,
            stub_off(core::ptr::addr_of!(mpos_ap_stub_cookie)),
            &0u32.to_le_bytes(),
        );
        super::lapic::send_ipi(*id as u8, super::lapic::startup_ipi(vector));
        spin_nanos(200_000);
        super::lapic::send_ipi(*id as u8, super::lapic::startup_ipi(vector));
        let mut seen = 0u32;
        let mut spins = 0u64;
        while spins < 200_000_000 {
            seen = unsafe {
                core::ptr::read_volatile(
                    (crate::hal::phys_to_virt(page)
                        + stub_off(core::ptr::addr_of!(mpos_ap_stub_cookie)))
                        as *const u32,
                )
            };
            if seen == 1 {
                arrived += 1;
                break;
            }
            spins += 1;
            core::hint::spin_loop();
        }
        if seen != 1 {
            super::print_args(format_args!(
                "smp: processor {} did not reach the kernel entry (cookie {})\n",
                id, seen
            ));
        }
    }
    super::print_args(format_args!(
        "smp: {} of {} application processor(s) running in long mode on their own stacks and parked\n",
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
