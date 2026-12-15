//! Dispatch to the machine-dependent module for the target architecture.
//!
//! This module is the machine layer's *facade*: the submodules below it are
//! private, and the only things reachable from here are the facts the wiring in
//! `main.rs` needs before a HAL call can exist - where the linker put the image,
//! the one call that turns the entry register into a running machine, and the
//! machine's own wire for the lines that must reach the host before the console
//! service exists - plus, on x86_64, whether a breakpoint trap came back and
//! the register-file table the M1 check asserts against the ABI's. Everything
//! else the kernel does with the machine goes through `crate::hal`, and
//! `cargo xtask depgraph` fails on any module but `arch`/`hal`/`main`/`lib`
//! naming this one (`NOTES.md` §11.4).
//!
//! Keeping the facade this small is the point: a new caller cannot reach
//! `arch::aarch64::pl011` by accident, because it is not public. That is
//! defence in depth behind the ratchet, not a replacement for it - the ratchet
//! catches a `crate::arch::` reference, and this catches the *name*.
//!
//! # Two machines, one facade
//!
//! The port (`NOTES.md` §9.1) adds a body rather than a branch: `arch/aarch64/`
//! is to aarch64 what `arch/x86_64/` is to x86_64, and the `#[cfg]`s here are
//! the *seam* - which of the two bodies exists for this build - not the machine
//! code itself. Every item is gated to the architecture whose module defines
//! it, so neither machine is compiled with the other's names in scope.

#[cfg(target_arch = "x86_64")]
pub(crate) mod x86_64;

/// The aarch64 machine body. Stages 1a-1e of `NOTES.md` §9.1 land in here:
/// PL011 and the entry first, then the exception vectors and GIC, then the
/// page tables and the loader's arm.
#[cfg(target_arch = "aarch64")]
pub(crate) mod aarch64;

/// The hardware id of the processor running this code.
///
/// The same numbering [`processors`] returns: the APIC id on x86_64, the MPIDR
/// affinity bytes on aarch64. A caller compares it against the firmware's list
/// to find out which entry is the one executing - the question an AP bring-up
/// has to answer about itself.
///
/// **Read without touching a device.** On x86_64 this is `CPUID`, not the
/// LAPIC's own ID register: [`x86_64::apic_id`] carries the measurement (a boot
/// that triple-faulted because the identity question reached `lapic::init`
/// from inside the clock handler). A caller of this function may be an
/// interrupt handler, so it may not map a page - and the two spellings answer
/// the same number.
pub fn processor_id() -> u32 {
    #[cfg(target_arch = "x86_64")]
    {
        x86_64::apic_id()
    }
    #[cfg(target_arch = "aarch64")]
    {
        aarch64::smp::processor_id()
    }
}

/// This core's index for the scheduler's table lock; see the machine halves.
pub fn core_index() -> u32 {
    #[cfg(target_arch = "x86_64")]
    {
        x86_64::core_index()
    }
    #[cfg(target_arch = "aarch64")]
    {
        aarch64::core_index()
    }
}

/// Plant this core's index (x86_64 plants an MSR; aarch64 needs nothing).
pub fn set_core_index(index: u32) {
    #[cfg(target_arch = "x86_64")]
    {
        x86_64::set_core_index(index)
    }
    #[cfg(target_arch = "aarch64")]
    {
        let _ = index;
        aarch64::set_core_index(index)
    }
}

/// Wake the processors other than the boot one, as far as this machine can.
///
/// Returns how many answered. x86_64 wakes each with INIT/SIPI into a real-mode
/// stub that walks it through protected mode, long mode and the kernel's own
/// page tables to `entry`, on its own stack; aarch64's equivalent is PSCI
/// `CPU_ON`, which needs a secure-monitor entry point and an identity-mapped
/// stub this port does not carry yet - so it answers zero and says so, rather
/// than reporting a wake that did not happen.
///
/// `entry` is `extern "C" fn(cpu: u64) -> !`: the kernel's landing point for a
/// processor it did not start, already in the kernel's address space.
pub fn start_application_processors(processors: &[u32], boot: u32, entry: usize) -> usize {
    #[cfg(target_arch = "x86_64")]
    {
        x86_64::smp::start(processors, boot, entry)
    }
    #[cfg(target_arch = "aarch64")]
    {
        aarch64::smp::start(processors, boot, entry)
    }
}

/// The processors this machine's firmware names.
///
/// One seam for both ports: the kernel asks the machine layer this question
/// and the answer comes from ACPI's MADT or the device tree, whichever this
/// build has. Only the list crosses; what the kernel does with it is
/// `crate::smp`'s (the kernel's, not this crate's) question.
pub fn processors(info: &mpos_bootinfo::BootInfo) -> alloc::vec::Vec<u32> {
    #[cfg(target_arch = "x86_64")]
    {
        x86_64::smp::processors(info)
    }
    #[cfg(target_arch = "aarch64")]
    {
        aarch64::smp::processors(info)
    }
}

/// Where the linker put each part of the kernel image, as virtual addresses,
/// on aarch64. The linker script spells the section symbols name for name like
/// the x86_64 one, so this is the same item with a different body.
#[cfg(target_arch = "aarch64")]
pub use aarch64::kernel_sections;

/// Where the linker put each part of the kernel image, as virtual addresses.
///
/// The plan in `mm::vm` says what permissions each section gets; only the
/// machine half knows their names. The boot path installs the tables from this
/// before an allocator exists, which is why it is reached directly rather than
/// through the HAL.
#[cfg(target_arch = "x86_64")]
pub use x86_64::kernel_sections;

/// Run the machine from the entry stub's hand-off register. Never returns.
///
/// The aarch64 counterpart of `_start`'s body on x86_64: the assembly stub has
/// done the one thing Rust cannot - put a stack under the frame pointer - and
/// this is where the port's own boot sequence begins.
#[cfg(target_arch = "aarch64")]
pub use aarch64::boot;

/// Run the machine from the handoff record the loader left in the entry
/// register. Never returns.
///
/// The same seam as the aarch64 export above, with the same signature and the
/// same three callbacks, which is what makes the kernel's `_start` one piece of
/// architecture-independent code: it registers the kernel services and hands the
/// machine this pointer set, and which body runs is the build's business.
#[cfg(target_arch = "x86_64")]
pub use x86_64::boot;

/// Put a formatted line on the machine's boot console, through the machine's own
/// writer rather than `crate::console`.
///
/// This is what the entry banner, the milestone checks and the panic path use, so
/// a line reaches the wire at any point in boot - before the console service is
/// brought up, and in a panic where its state may not be trustworthy. The service
/// itself (`mpos::println!`) came to this machine at stage 4a and is exercised by
/// the `milestone` `boot` runs; this low-level writer stays for the early and
/// unwinding paths.
#[cfg(target_arch = "aarch64")]
pub use aarch64::print_args;

/// Put a formatted line on the machine's wire, without the console service.
///
/// The first machine's answer to the same question, so the wiring layer's banner
/// and the panic path are one piece of code: a line that must reach the host at
/// any point in boot, including before `crate::console` exists and in a panic
/// where its state cannot be trusted. What differs between the two is only the
/// UART and its newline rule, and both are the machine's own business.
#[cfg(target_arch = "x86_64")]
pub use x86_64::print_args;

/// What this machine's CPU can do, in `AT_HWCAP`'s Linux bit numbers. Reached
/// by the kernel through `crate::hal::hwcap`, never directly: the dependency
/// graph lets only the crate root and the wiring name this module, which is the
/// rule that keeps the machine layer out of `sched`.
#[cfg(target_arch = "aarch64")]
pub use aarch64::hwcap;

/// The first machine's answer to the same question.
#[cfg(target_arch = "x86_64")]
pub use x86_64::hwcap;

/// Stop the core for good. The panic path's last act, and the bring-up halt.
#[cfg(target_arch = "aarch64")]
pub use aarch64::halt;

/// Arm the console's interrupt and let the console queue into it. See
/// `aarch64::enable_console_interrupts`: the PL011 is this machine's own
/// console rather than a driver above it, so the wiring asks here rather than
/// naming `drivers::serial` as the x86_64 arm does.
#[cfg(target_arch = "aarch64")]
pub use aarch64::enable_console_interrupts;

/// Hand the console over to its own interrupts, on the first machine.
///
/// The same call the second machine exports under the same name, and deliberately
/// the same name: what the wiring layer is asking - "the console may use its
/// transmitter's interrupt from here" - has one answer per machine and no
/// architecture in the question. Before this the wiring named `drivers::serial`
/// directly, which was the last thing outside `arch` that had to know which
/// UART this machine has.
#[cfg(target_arch = "x86_64")]
pub use x86_64::enable_console_interrupts;

/// How many `#BP` traps have been caught, for the M1 milestone check.
///
/// A milestone instrument rather than a machine capability: it counts, and
/// `main.rs` asserts on the count to prove the IDT is loaded and returning.
#[cfg(target_arch = "x86_64")]
pub use x86_64::idt::breakpoints_caught;

/// Whether a legacy IRQ line is programmed level-triggered, for the console
/// check that COM1's line is: an edge line a pasted burst outran is a console
/// that never hears again (`x86_64::pic::set_level_triggered`).
#[cfg(target_arch = "x86_64")]
pub use x86_64::pic::line_is_level_triggered;

/// The Linux register-file field order, as this machine writes it out, for the
/// M1 check that it agrees with `syscall/linux/abi.rs` (see
/// `arch/x86_64/context.rs` for why the two tables are duplicated).
#[cfg(target_arch = "x86_64")]
pub use x86_64::context::{ABI_REG_COUNT, ABI_REG_INDEX};

/// Turn this core's own interrupt delivery on (a started core's landing).
pub fn bring_up_interrupts_here() {
    #[cfg(target_arch = "aarch64")]
    {
        // This core's own redistributor and CPU interface: the distributor was
        // programmed once by the boot processor, and nothing below it is shared.
        aarch64::gic::init_core();
        aarch64::vectors::init();
    }
    #[cfg(target_arch = "x86_64")]
    {
        x86_64::gdt::load_here();
        // Its own TSS descriptor, and the syscall MSRs that name its own entry
        // scratch: both are per-core state a started processor needs before it
        // can take a trap or return to ring 3.
        x86_64::gdt::install_tss_here();
        x86_64::syscall::init();
        x86_64::idt::load_here();
        x86_64::lapic::enable_here();
    }
}

/// This core's TSS base address, for a boot probe to compare across cores.
pub fn tss_base() -> usize {
    #[cfg(target_arch = "x86_64")]
    {
        x86_64::gdt::tss_base()
    }
    #[cfg(target_arch = "aarch64")]
    {
        0
    }
}

/// Drop this processor's TLB entries for the address space it is running in.
///
/// The machine's whole-TLB invalidate: `CR3` reload on x86_64, `tlbi vmalle1`
/// on aarch64. A cross-core shootdown runs this on every core and waits for
/// the acks (`smp::tlb_shootdown_job`).
/// Bytes a freshly bootstrapped task's trampoline occupies just below its
/// stack top, on this machine.
///
/// A task entered by *calling* its entry point (a core's scheduler) keeps that
/// trampoline live until its first context switch, so the interrupt stack of
/// such a task must start below it.
pub fn bootstrap_bytes() -> usize {
    #[cfg(target_arch = "x86_64")]
    {
        x86_64::context::BOOTSTRAP_BYTES
    }
    #[cfg(target_arch = "aarch64")]
    {
        aarch64::context::BOOTSTRAP_BYTES
    }
}

pub fn flush_local_tlb() {
    #[cfg(target_arch = "x86_64")]
    {
        unsafe {
            let root: u64;
            core::arch::asm!("mov {}, cr3", out(reg) root, options(nostack, nomem));
            core::arch::asm!("mov cr3, {}", in(reg) root, options(nostack, nomem));
        }
    }
    #[cfg(target_arch = "aarch64")]
    {
        unsafe {
            core::arch::asm!("tlbi vmalle1", "dsb ish", "isb", options(nostack, nomem));
        }
    }
}

/// Give this core its own periodic preemption timer, where the machine has one.
///
/// The PIT's interrupt reaches one core; a started application processor has
/// to preempt from its own local APIC timer instead, and the tick counter stays
/// the PIT's alone (this arms preemption, not timekeeping).
pub fn start_periodic_timer(period_ms: u32) {
    #[cfg(target_arch = "x86_64")]
    {
        x86_64::lapic::start_periodic_here(period_ms);
    }
    #[cfg(target_arch = "aarch64")]
    {
        // This core's own comparator, at the tick rate the boot measured: the
        // second machine's slice boundary belongs to the core it interrupts.
        let _ = period_ms;
        aarch64::timer::arm_periodic_here();
    }
}

/// The first machine has no PL011 to stall; the probe is the second machine's.
#[cfg(all(target_arch = "aarch64", feature = "selftest"))]
pub fn console_test_stall(on: bool) {
    aarch64::pl011::test_stall(on);
}

/// Bytes the PL011's polled write has dropped at the stalled-wire bound.
#[cfg(all(target_arch = "aarch64", feature = "selftest"))]
pub fn console_dropped_bytes() -> u64 {
    aarch64::pl011::dropped_bytes()
}

/// One byte through the polled PL011 write, for the stalled-wire probe.
#[cfg(all(target_arch = "aarch64", feature = "selftest"))]
pub fn console_probe_byte(byte: u8) {
    aarch64::pl011::write_byte(byte);
}

/// Measure this machine's local-APIC timer rate, once, on the boot core.
///
/// A machine-wide measurement: every core's LAPIC counts at the same rate, and
/// an application processor must not make it itself (it has no clock before its
/// scheduler runs). The boot processor calls this before it wakes any core to
/// arm its own timer.
pub fn ensure_timer_calibrated() -> u64 {
    #[cfg(target_arch = "x86_64")]
    {
        x86_64::lapic::ensure_calibrated()
    }
    #[cfg(target_arch = "aarch64")]
    {
        0
    }
}

/// Wake the core whose id is `id`, for a task that was queued for it.
///
/// `false` where the machine cannot name that core, so a caller can tell "sent"
/// from "there is no such core here" rather than reporting a wake-up it did not
/// make.
pub fn wake_core(id: u32) -> bool {
    #[cfg(target_arch = "x86_64")]
    {
        x86_64::smp::wake_core(id)
    }
    #[cfg(not(target_arch = "x86_64"))]
    {
        aarch64::smp::wake_core(id)
    }
}

pub fn wake_application_processors(processors: &[u32], boot: u32) -> usize {
    #[cfg(target_arch = "x86_64")]
    {
        x86_64::smp::wake_all(processors, boot)
    }
    #[cfg(not(target_arch = "x86_64"))]
    {
        aarch64::smp::wake_all(processors, boot)
    }
}

/// Wake-ups the core with this id has answered.
pub fn work_count(id: u32) -> u32 {
    #[cfg(target_arch = "x86_64")]
    {
        x86_64::smp::work_count(id)
    }
    #[cfg(not(target_arch = "x86_64"))]
    {
        aarch64::smp::work_count(id)
    }
}

/// What the bring-up of the core with this id reached, as the port recorded it.
///
/// `0` is "the firmware's hand-off page was never written", `5` is "the
/// kernel's landing code ran to its end on that core". The numbers between are
/// the stub's own stations, so a core that stops halfway names where.
pub fn ap_reached(id: u32) -> u32 {
    #[cfg(target_arch = "x86_64")]
    {
        let _ = id;
        0
    }
    #[cfg(not(target_arch = "x86_64"))]
    {
        aarch64::smp::reached(id)
    }
}

/// Say that the kernel's landing code has run to its end on the calling core.
pub fn note_ap_landed() {
    #[cfg(target_arch = "x86_64")]
    {}
    #[cfg(not(target_arch = "x86_64"))]
    {
        aarch64::smp::note_landed()
    }
}
