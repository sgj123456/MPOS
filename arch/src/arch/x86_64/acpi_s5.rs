//! ACPI's S5: the firmware's way off a real machine.
//!
//! On the emulator, ending the machine is a write to a debug-exit port. On a
//! real PC, `poweroff` has to ask the firmware, and the firmware's answer is
//! ACPI's S5: write the sleep type the DSDT's `\Package` names - found by
//! [`mpos_acpi::scan_s5`], host-tested - into the PM1a control register the
//! FADT names, with SLP_EN set. On a reduced-hardware machine (nearly every
//! aarch64 server, and a growing set of x86 ones) the same write goes to the
//! FADT's `SLEEP_CONTROL` register instead, because there is no SMI command
//! port to negotiate through.
//!
//! [`discover`] builds that plan once at boot, after the allocator is up -
//! the DSDT is read whole for the scan, and it can reach a few hundred
//! kilobytes, past the walker's per-table cap, so it is read directly with a
//! cap of its own. [`power_off`] writes the plan and never returns; a machine
//! whose tables describe nothing (`discover` found no FADT, or no `_S5`) is
//! a machine whose caller halts instead - an honest absence, the same rule
//! every other firmware answer here keeps.
//!
//! The write is made with interrupts masked and never returns: some
//! chipsets take a moment to cut the power, and a return from here would be
//! a kernel running on after it was told to leave.

use core::cell::RefCell;
use critical_section::Mutex;
use mpos_bootinfo::BootInfo;

/// The cap on how much DSDT the S5 scan will read. The walker's own
/// per-table cap (64 KiB) is sized for the fixed tables; a real DSDT -
/// every device method the firmware ever wrote - goes past it.
const DSDT_CAP: usize = 1024 * 1024;

/// The PM1a control register's S5 bits: the sleep type in 10..=12, the
/// enable in 13.
const PM1_SLP_EN: u32 = 1 << 13;
const PM1_SLP_TYP_SHIFT: u32 = 10;
/// The reduced-hardware SLEEP_CONTROL register's: type in 2..=4, enable in 5.
const SC_SLP_EN: u32 = 1 << 5;
const SC_SLP_TYP_SHIFT: u32 = 2;

/// The write, as the boot's tables described it.
#[derive(Clone)]
struct Plan {
    /// PM1a control, on a fixed-register machine.
    control: Option<mpos_acpi::Gas>,
    /// SLEEP_CONTROL, on a reduced-hardware one.
    sleep_control: Option<mpos_acpi::Gas>,
    /// The sleep type the DSDT's `\Package` names.
    slp_typ_a: u8,
}

static PLAN: Mutex<RefCell<Option<Plan>>> = Mutex::new(RefCell::new(None));

/// Read the FADT and the DSDT, and build the plan `power_off` writes.
///
/// A machine whose tables name no S5 - or carry no FADT at all - leaves the
/// plan empty, which is what makes [`power_off`] answer `false` and the
/// caller keep its halt. The one boot line says which.
pub fn discover(info: &BootInfo) {
    let Some(table) = super::acpi::find_table(info, mpos_acpi::FADT_SIGNATURE) else {
        return;
    };
    let Some(fadt) = mpos_acpi::parse_fadt(table) else {
        return;
    };
    // The sleep types are the DSDT's `\Package`'s elements, found by the
    // scan - an AML interpreter is a subsystem, and this is the one question
    // worth asking of it.
    let s5 = super::acpi::read_table(info, fadt.dsdt, DSDT_CAP).and_then(mpos_acpi::scan_s5);
    let Some(s5) = s5 else {
        crate::arch::x86_64::print_args(format_args!(
            "acpi: the DSDT names no S5 package; poweroff will halt\n"
        ));
        return;
    };
    let plan = if fadt.hw_reduced() {
        Plan {
            control: None,
            sleep_control: fadt.sleep_control,
            slp_typ_a: s5.slp_typ_a,
        }
    } else {
        // A fixed-register machine's S5 write is the PM1a control's; a FADT
        // that names no control is one whose S5 cannot be written, and the
        // plan stays empty for the log and the halt to name.
        match fadt.pm1a_control {
            Some(control) => Plan {
                control: Some(control),
                sleep_control: None,
                slp_typ_a: s5.slp_typ_a,
            },
            None => {
                crate::arch::x86_64::print_args(format_args!(
                    "acpi: the FADT names no PM1a control; poweroff will halt\n"
                ));
                return;
            }
        }
    };
    match (&plan.control, &plan.sleep_control) {
        (Some(control), _) => crate::arch::x86_64::print_args(format_args!(
            "acpi: S5 via PM1a control at {:#x}, slp_typ {}\n",
            control.address, plan.slp_typ_a
        )),
        (None, Some(sleep_control)) => crate::arch::x86_64::print_args(format_args!(
            "acpi: S5 via SLEEP_CONTROL at {:#x}, slp_typ {} (reduced hardware)\n",
            sleep_control.address, plan.slp_typ_a
        )),
        (None, None) => {
            crate::arch::x86_64::print_args(format_args!(
                "acpi: the FADT names no way to sleep; poweroff will halt\n"
            ));
            return;
        }
    }
    critical_section::with(|cs| *PLAN.borrow(cs).borrow_mut() = Some(plan));
}

/// Write the S5 sleep, and never return.
///
/// `false` is a machine the boot could not plan for - no FADT, no `_S5`, no
/// register to write - and the caller halts. `true` is never returned: the
/// write was made, and the machine is on its way down.
pub fn power_off() -> bool {
    let plan = critical_section::with(|cs| PLAN.borrow(cs).borrow().clone());
    let Some(plan) = plan else {
        return false;
    };
    critical_section::with(|_| {
        if let Some(control) = &plan.control {
            let value = ((plan.slp_typ_a as u32 & 0x7) << PM1_SLP_TYP_SHIFT) | PM1_SLP_EN;
            write_register(control, value);
        } else if let Some(sleep_control) = &plan.sleep_control {
            let value = ((plan.slp_typ_a as u32 & 0x7) << SC_SLP_TYP_SHIFT) | SC_SLP_EN;
            write_register(sleep_control, value);
        }
        // The write is out; whatever the chipset does now, this kernel has
        // nowhere to come back to. Sleep until the power does.
        loop {
            x86_64::instructions::hlt();
        }
    });
    // The closure above diverges; this line exists for the type.
    unreachable!("the S5 write does not come back")
}

/// Write a fixed register the Generic Address Structure names - through the
/// port pair for an I/O-space register, through a mapped window for a
/// memory-space one, at the width the structure declares.
fn write_register(gas: &mpos_acpi::Gas, value: u32) {
    match gas.address_space {
        mpos_acpi::GAS_SYSTEM_IO => {
            let port = gas.address as u16;
            if gas.bit_width <= 16 {
                // SAFETY: the firmware named this port as the machine's fixed
                // register file; a 16-bit write is what the width asks for.
                unsafe { x86_64::instructions::port::Port::new(port).write(value as u16) };
            } else {
                // SAFETY: as above, at the register's own width.
                unsafe { x86_64::instructions::port::Port::new(port).write(value) };
            }
        }
        mpos_acpi::GAS_SYSTEM_MEMORY => {
            // The reduced-hardware machines' registers are memory-mapped, and
            // the mapping exists by the time anything can ask for an S5: the
            // allocator and the kernel tables are long since up.
            let base = crate::hal::map_mmio_window(gas.address as usize, 0x1000)
                .expect("out of room for the ACPI sleep register");
            // SAFETY: the window is the register file the firmware named,
            // mapped as device memory; the width is the GAS's own.
            let at = (base + (gas.bit_offset / 8) as usize) as *mut u32;
            unsafe { at.write_volatile(value) };
        }
        _ => {}
    }
}
