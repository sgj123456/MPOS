//! The local APIC: acknowledging message-signalled interrupts, and the
//! one-shot timer a sub-tick sleep is woken by.
//!
//! MSI and MSI-X interrupts bypass the 8259 entirely - the device writes to
//! the APIC's address window and the APIC raises the vector on this CPU. The
//! PIC's EOI port does nothing for them; the APIC keeps the vector in its
//! In-Service register until software writes the EOI register, and a vector
//! left in service blocks every interrupt at or below its priority from being
//! delivered.
//!
//! The APIC's page is device memory at a physical address the MSR names, so it
//! needs a mapping before anything can be written to it - [`init`] makes that
//! mapping, once, and [`eoi`] is then a single volatile store.
//!
//! ## Why the timer lives here
//!
//! The scheduler's clock is the PIT's 250 Hz rate, and the PIT is the only
//! wake-up source a machine had: a `nanosleep(1 ms)` rounded up to the next
//! 4 ms tick. The LAPIC has a count-down timer of its own, on a vector of its
//! own, and [`arm_one_shot`] programs it to raise that vector at one named
//! instant - so a wait that lands between two ticks ends when it is due. The
//! PIT stays armed as the periodic floor: if a one-shot is ever lost, the tick
//! still advances the clock and the sleeper wakes a tick late rather than never
//! (`docs/notes/` §10.7).
//!
//! Its rate is not a constant this kernel may write down. QEMU and real
//! hardware differ, TCG and KVM differ, and the counts below the divide
//! register are in an internal unit no specification ties to nanoseconds - so
//! [`calibrate`] measures it against the TSC, which the clock already measures
//! against the PIT. A machine whose LAPIC timer does not tick is answered
//! `None`, and the scheduler then keeps sleeping in ticks rather than trusting a
//! timer that never fires.

use core::sync::atomic::{AtomicU64, AtomicUsize, Ordering};

/// The `IA32_APIC_BASE` model-specific register.
const MSR_IA32_APIC_BASE: u32 = 0x1b;

/// Where the EOI register lives inside the APIC's page.
const APIC_EOI_OFFSET: usize = 0x0b0;

/// The LVT timer entry: vector in the low byte, mode in bits 17-18, mask in 16.
const APIC_LVT_TIMER: usize = 0x320;

/// The timer's count-down register and its current value.
const APIC_TIMER_INITIAL: usize = 0x380;
const APIC_TIMER_CURRENT: usize = 0x390;

/// The divide configuration: `0b1011` is divide-by-1, the finest setting.
const APIC_TIMER_DIVIDE: usize = 0x3e0;
const DIVIDE_BY_ONE: u32 = 0b1011;

/// The vector the one-shot raises: clear of the PIC's 32..47, of the
/// virtio-net MSI-X vector (0x41) and of every architecturally reserved slot.
pub const TIMER_VECTOR: u8 = 0x40;

/// The virtual address of the EOI register, once [`init`] has mapped the page.
/// Zero until then, which makes `eoi` a no-op rather than a fault.
static EOI: AtomicUsize = AtomicUsize::new(0);

/// The mapped page's own base, for the registers other than EOI.
static BASE: AtomicUsize = AtomicUsize::new(0);

/// The spurious-interrupt vector: the standard `0xFF`, and the one the LAPIC is
/// told to raise for a delivery it cannot make. It needs a handler that does
/// nothing, or enabling the APIC would turn a harmless race into a fault.
pub const SPURIOUS_VECTOR: u8 = 0xff;

/// The vector a started core is woken with.
pub const IPI_VECTOR: u8 = 0x41;

/// The APIC's software-enable register: bit 8 enables delivery, the low byte is
/// the spurious vector.
const APIC_SPURIOUS: usize = 0x0f0;

/// The task-priority register. Zero accepts every priority; a non-zero value
/// would silently drop our own vector.
const APIC_TPR: usize = 0x080;

/// The interrupt command register: two halves of one 64-bit write, the
/// destination in the high half and everything else in the low.
const APIC_ICR_LOW: usize = 0x300;
const APIC_ICR_HIGH: usize = 0x310;
/// Bit 12 of the low half: the previous delivery has not been taken yet.
const ICR_DELIVERY_PENDING: u32 = 1 << 12;

/// An INIT request, asserted. Delivery mode 5, level-triggered assert.
pub const IPI_INIT_ASSERT: u32 = 0x000C_4500;

/// The deassert half of the broadcast INIT: delivery mode 5, trigger level,
/// level clear, destination shorthand "all excluding self" (`bits 19:18 = 11`).
pub const IPI_INIT_DEASSERT: u32 = 0x000C_8500;

/// A startup request naming the page the processor begins executing at: the
/// SIPI vector is a page number below 1 MiB, and the new core starts in real
/// mode with `CS:IP = vector << 8 : 0`.
pub fn startup_ipi(vector: u8) -> u32 {
    // Delivery mode 6, level and trigger clear: a startup interrupt is an edge
    // request, and the vector is the page the new core begins at.
    0x0000_0600 | vector as u32
}

/// Send one inter-processor interrupt to `destination`, whose low half is
/// `low`. Waits for any delivery already in flight to be taken first: the
/// register holds one request at a time, and a second write over a pending
/// one is dropped rather than queued.
pub fn send_ipi(destination: u8, low: u32) {
    init();
    let mut waited = 0u32;
    while read(APIC_ICR_LOW) & ICR_DELIVERY_PENDING != 0 {
        waited += 1;
        if waited > 1_000_000 {
            return;
        }
        core::hint::spin_loop();
    }
    write(APIC_ICR_HIGH, (destination as u32) << 24);
    write(APIC_ICR_LOW, low);
    // And wait for *this* request to be taken before the caller writes again:
    // the next write is dropped while this one is still in flight.
    let mut waited = 0u32;
    while read(APIC_ICR_LOW) & ICR_DELIVERY_PENDING != 0 {
        waited += 1;
        if waited > 1_000_000 {
            return;
        }
        core::hint::spin_loop();
    }
}

/// Timer counts per millisecond, once [`calibrate`] has measured it, and
/// [`NOT_TICKING`] when three measurements say this LAPIC's timer does not count.
///
/// Counts per *millisecond* rather than per nanosecond because the raw timer is
/// around a hundred million counts a second: counts-per-nanosecond truncates to
/// zero, and a rate kept as an integer fraction of that is a timer armed for the
/// wrong instant.
static COUNTS_PER_MS: AtomicU64 = AtomicU64::new(0);
const NOT_TICKING: u64 = u64::MAX;

/// How many measurements have failed. One failure is not evidence - a boot
/// under load can miss the window - but three are, and after the third the
/// timer is left alone rather than re-spinning every turn.
static CALIBRATION_FAILURES: AtomicU64 = AtomicU64::new(0);

/// The base the MADT named, when it named one.
///
/// The `IA32_APIC_BASE` MSR's base field is only a promise while the APIC's
/// global enable is set; before anything enables it, the firmware's own word
/// about the address - the MADT's header field, or its address-override
/// entry - is the one statement that exists. `ioapic::discover` hands it here
/// before the first arming, and [`init`] prefers it to the MSR's field.
static MADT_BASE: AtomicUsize = AtomicUsize::new(0);

/// Remember the MADT's LAPIC base. Called once at boot, before any arming.
pub fn note_base(phys: usize) {
    MADT_BASE.store(phys, Ordering::Relaxed);
}

/// Map the local APIC's register page and remember where its registers landed.
///
/// Idempotent: the first caller maps and the rest see the stored base. The
/// mapping needs the kernel's page tables and an MMIO window, neither of which
/// the earliest boot guarantees - which is why the timer path calls this lazily
/// at its first arming rather than from the clock's own `init`.
pub fn init() {
    if BASE.load(Ordering::Relaxed) != 0 {
        return;
    }
    step_down_from_x2apic();
    let madt_base = MADT_BASE.load(Ordering::Relaxed);
    let phys = if madt_base != 0 {
        madt_base
    } else {
        ((unsafe { x86_64::registers::model_specific::Msr::new(MSR_IA32_APIC_BASE).read() })
            as usize)
            & !0xfff
    };
    let base = crate::hal::map_mmio_window(phys, 0x1000).expect("out of room for the local APIC");
    BASE.store(base, Ordering::Relaxed);
    EOI.store(base + APIC_EOI_OFFSET, Ordering::Relaxed);

    // Turn delivery on before anything is programmed into the timer. Bit 11 of
    // the base MSR is the APIC's global enable and bit 8 of the spurious-vector
    // register is its software enable; a timer armed without them counts down
    // and never raises its vector, which reads exactly like a timer that does not
    // tick - and it did, intermittently, before this was here (one boot's fifty
    // 1 ms sleeps all landed on clock ticks with every counter in this file
    // looking right, `docs/notes/` §10.7).
    let mut msr = x86_64::registers::model_specific::Msr::new(MSR_IA32_APIC_BASE);
    unsafe { msr.write(msr.read() | (1 << 11)) };
    write(APIC_TPR, 0);
    write(APIC_SPURIOUS, (1 << 8) | SPURIOUS_VECTOR as u32);
}

/// Turn this core's own delivery on, now that it runs this crate's code.
///
/// [`init`] maps the page once for the machine and returns early on every
/// later call, so the per-core half is its own door: without it a started core
/// sits with delivery off and an IPI posted to it is dropped, which reads like
/// a sender using the wrong destination.
pub fn enable_here() {
    let mut base = x86_64::registers::model_specific::Msr::new(MSR_IA32_APIC_BASE);
    let word = unsafe { base.read() };
    unsafe { base.write(word | (1 << 11)) };
    if word & MSR_APIC_BASE_EXTD != 0 {
        // x2APIC: its own MSR file (TPR 0x800, SVR 0x80f). Talking MMIO here
        // is what a core that stayed in x2APIC cannot do - the page reads zero.
        unsafe {
            x86_64::registers::model_specific::Msr::new(0x800).write(0);
            x86_64::registers::model_specific::Msr::new(MSR_X2APIC_SPURIOUS)
                .write(((1 << 8) | SPURIOUS_VECTOR as u32) as u64);
        }
        return;
    }
    write(APIC_TPR, 0);
    write(APIC_SPURIOUS, (1 << 8) | SPURIOUS_VECTOR as u32);
}

/// The `IA32_APIC_BASE` extend bit: the CPU boots in x2APIC mode, where the
/// MMIO page this module drives is not the register file at all and every
/// access through it lands on whatever the firmware left mapped there.
const MSR_APIC_BASE_EXTD: u64 = 1 << 10;
/// The x2APIC spelling of the spurious-vector register (`0x800 + 0x0f0`).
const MSR_X2APIC_SPURIOUS: u32 = 0x80f;

/// Step the APIC down from x2APIC mode, so the one register vocabulary below
/// (MMIO at the base, the xAPIC offsets) is the only one this kernel speaks.
///
/// Firmware that enables x2APIC hands the kernel a machine whose MMIO page
/// silently misbehaves - reads answer stale garbage and writes land nowhere -
/// so a kernel that assumed xAPIC fails in ways that look like anything but
/// mode confusion. The way down is the specification's: software-disable the
/// APIC first (its x2APIC spurious register's enable bit), *then* clear the
/// extend bit, and the xAPIC path re-enables delivery on its own. A CPU that
/// cannot take the step down - the rare x2APIC-only silicon - is a machine
/// this kernel does not drive; the clean failure is the mapping proving
/// useless, not a silent one.
fn step_down_from_x2apic() {
    let mut msr = x86_64::registers::model_specific::Msr::new(MSR_IA32_APIC_BASE);
    let base = unsafe { msr.read() };
    if base & MSR_APIC_BASE_EXTD == 0 {
        return;
    }
    // Software-disable through the x2APIC MSR (the MMIO spelling is not
    // live in this mode): vector only, enable bit clear.
    unsafe {
        x86_64::registers::model_specific::Msr::new(MSR_X2APIC_SPURIOUS)
            .write(SPURIOUS_VECTOR as u64);
    }
    // Clear the extend bit, keeping the global enable for the xAPIC path.
    unsafe { msr.write(base & !MSR_APIC_BASE_EXTD) };
    crate::arch::x86_64::print_args(format_args!(
        "lapic: stepped down from x2APIC mode; the registers are xAPIC MMIO again\n"
    ));
}

/// Signal the end of the interrupt currently in service.
///
/// A plain zero write to the register [`init`] mapped. Called from interrupt
/// handlers: nothing here locks, allocates, or can fault.
pub fn eoi() {
    let at = EOI.load(Ordering::Relaxed);
    if at != 0 {
        unsafe { (at as *mut u32).write_volatile(0) };
    }
}

fn write(offset: usize, value: u32) {
    let base = BASE.load(Ordering::Relaxed);
    if base != 0 {
        unsafe { ((base + offset) as *mut u32).write_volatile(value) };
    }
}

fn read(offset: usize) -> u32 {
    let base = BASE.load(Ordering::Relaxed);
    if base == 0 {
        0
    } else {
        unsafe { ((base + offset) as *const u32).read_volatile() }
    }
}

/// This core's APIC ID, as the local APIC itself reports it.
///
/// The I/O APIC's redirection entries carry their destination in the *physical*
/// APIC ID space, and the ID a core answers with is not a number anything may
/// assume - QEMU's is zero, real silicon has scattered them across the byte.
/// The register's ID sits in bits 24-31.
pub fn hardware_id() -> u8 {
    init();
    (read(0x020) >> 24) as u8
}

/// Measure this LAPIC timer against the clock the deadlines are written in.
///
/// The timer is started from its maximum with its interrupt masked, and both its
/// count and `since_boot_nanos` are sampled twice. The two deltas give counts per
/// nanosecond directly - in the very unit a deadline is named in, so no third
/// rate (the TSC's, the PIT's) can disagree with the timer at the moment it
/// matters. The earlier shape measured counts per TSC cycle and scaled by the
/// clock's own TSC rate; two calibrations that each drift is one more way to arm
/// the wrong instant than this needs.
///
/// The loops are bounded and both limits say "not counting": 20 ms of clock, or
/// 200 000 counts. A boot where the APIC is not delivering has already been seen
/// (§10.7) and is answered `None` rather than trusted.
fn calibrate() -> Option<u64> {
    // One-shot, masked: the calibration must not raise the vector.
    write(APIC_LVT_TIMER, TIMER_VECTOR as u32 | (1 << 16));
    write(APIC_TIMER_DIVIDE, DIVIDE_BY_ONE);
    write(APIC_TIMER_INITIAL, u32::MAX);

    let first_count = read(APIC_TIMER_CURRENT) as u64;
    let first_ns = crate::hal::since_boot_nanos();
    let (elapsed_counts, elapsed_ns) = loop {
        let now_count = read(APIC_TIMER_CURRENT) as u64;
        let now_ns = crate::hal::since_boot_nanos();
        let counts = first_count.saturating_sub(now_count);
        let ns = now_ns.wrapping_sub(first_ns);
        if counts >= 200_000 || ns >= 20_000_000 {
            break (counts, ns);
        }
    };
    // Leave the timer stopped whatever the answer; an arming re-programs it.
    write(APIC_TIMER_INITIAL, 0);
    if elapsed_counts < 4_000 || elapsed_ns == 0 {
        return None;
    }
    let per_ms = elapsed_counts.saturating_mul(1_000_000) / elapsed_ns;
    // A timer outside 1 MHz..4 GHz is not one this measurement can trust, and
    // arming from a garbage rate is worse than falling back to the tick.
    (1_000..=4_000_000).contains(&per_ms).then_some(per_ms)
}

/// Give **this** core a periodic timer of its own, so it can preempt a task
/// that never blocks.
///
/// The machine's scheduling clock is the PIT, whose interrupt is routed to one
/// core only; an application processor therefore never sees a tick and a task
/// spinning on it is never interrupted. Each core's local APIC has a timer of
/// its own, and this arms it in periodic mode on the scheduler's vector. The
/// tick *count* is not touched here - `timer::tick` is the PIT's alone, and a
/// second counter beside it would run the clock fast - so this is preemption
/// without timekeeping, which is what a second core needs.
///
/// `period_ms` is a floor: the counter is calibrated in counts per millisecond
/// by [`arm_one_shot`]'s first arming, which the boot core performs before any
/// application processor reaches its scheduler.
pub fn start_periodic_here(period_ms: u32) {
    init();
    let per_ms = COUNTS_PER_MS.load(Ordering::Relaxed);
    // The measurement belongs to the boot core, made once by
    // [`ensure_calibrated`] before any application processor arms its timer.
    // A core that calibrates here has no clock to measure against on some
    // machines and dies of a null fetch before its first turn - measured
    // 2026-12-04, `docs/notes/` §15.52.
    if per_ms == 0 || per_ms == NOT_TICKING {
        return;
    }
    let cycles = per_ms.saturating_mul(period_ms as u64).min(u32::MAX as u64) as u32;
    write(APIC_TIMER_DIVIDE, DIVIDE_BY_ONE);
    // Periodic (bit 17 set), unmasked, on the scheduler's vector.
    write(APIC_LVT_TIMER, TIMER_VECTOR as u32 | (1 << 17));
    write(APIC_TIMER_INITIAL, cycles.max(1));
}

/// Measure this LAPIC's timer rate, once, on the boot core.
///
/// Called by the boot processor before it wakes any application processor to
/// arm its own timer. `COUNTS_PER_MS` is a machine-wide static, so one
/// measurement serves every core - and it must be the *boot* core's: an
/// application processor that calibrates before its scheduler runs has no
/// usable clock and faults (measured 2026-12-04).
pub fn ensure_calibrated() -> u64 {
    init();
    let had = COUNTS_PER_MS.load(Ordering::Relaxed);
    if had != 0 {
        return had;
    }
    match calibrate() {
        Some(measured) => {
            COUNTS_PER_MS.store(measured, Ordering::Relaxed);
            measured
        }
        None => {
            CALIBRATION_FAILURES.fetch_add(1, Ordering::Relaxed);
            0
        }
    }
}

/// Arm the one-shot at `deadline_ns`, or stop it when `None`.
///
/// Called from the scheduler's turn with interrupts off. The first call is also
/// where the page is mapped and the rate measured. A measurement that fails is
/// retried on later turns - a single miss is not proof - and after three the
/// timer is remembered as [`NOT_TICKING`], so a machine without one pays for a
/// bounded number of spins and then sleeps in ticks.
pub fn arm_one_shot(deadline_ns: Option<u64>) {
    init();
    let Some(deadline_ns) = deadline_ns else {
        write(APIC_TIMER_INITIAL, 0);
        return;
    };
    let mut per_ms = COUNTS_PER_MS.load(Ordering::Relaxed);
    if per_ms == 0 {
        per_ms = match calibrate() {
            Some(per_ms) => {
                COUNTS_PER_MS.store(per_ms, Ordering::Relaxed);
                per_ms
            }
            None => {
                let failures = CALIBRATION_FAILURES.fetch_add(1, Ordering::Relaxed) + 1;
                if failures >= 3 {
                    COUNTS_PER_MS.store(NOT_TICKING, Ordering::Relaxed);
                }
                return;
            }
        };
    }
    if per_ms == NOT_TICKING {
        return;
    }

    let now = crate::hal::since_boot_nanos();
    // A deadline already reached gets the shortest interval the timer accepts:
    // the next scheduling turn would wake the task anyway, and a zero initial
    // count would stop the timer instead of raising it.
    let wait_ns = deadline_ns.saturating_sub(now).max(1);
    let cycles = wait_ns
        .saturating_mul(per_ms)
        .wrapping_div(1_000_000)
        .min(u32::MAX as u64) as u32;
    write(APIC_TIMER_DIVIDE, DIVIDE_BY_ONE);
    // One-shot (bit 17 clear), unmasked: the vector is the scheduler's.
    write(APIC_LVT_TIMER, TIMER_VECTOR as u32);
    write(APIC_TIMER_INITIAL, cycles.max(1));
}
