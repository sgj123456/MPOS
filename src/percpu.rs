//! Per-processor state: the block each core owns, addressed without a lookup.
//!
//! The uniprocessor model reads "which task is running" out of one global
//! (`sched::runtime::task::current`), which is correct while exactly one core
//! runs kernel code. The first thing SMP needs is the opposite shape: a block
//! **per core**, reached in constant time from inside that core, because the
//! same code runs on every processor and must not be able to read another
//! core's answer.
//!
//! **How `here()` finds the block.** Not through a per-core register yet: on
//! x86_64 this kernel's `swapgs` scratch (`gdt::EntryScratch`, kept in
//! `IA32_KERNEL_GS_BASE`) already owns GS in ring 0, and `%fs` belongs to the
//! user's TLS - so the register a per-CPU base would normally use is taken.
//! `here()` therefore indexes the table with the machine's **own** processor
//! id (`arch::processor_id`, the LAPIC's id / `MPIDR_EL1` affinity bytes), one
//! register read and no lookup structure. That read is a memory-mapped access
//! on x86_64, so the next rung - the scheduler's per-core run queue - should
//! carry the id in a per-core scratch word instead of re-reading it per
//! switch; the table, not the addressing, is what this module lands.
//!
//! **What this is not.** Attaching a block does not make the scheduler
//! multi-core. `sched`'s table is still one global behind the universal
//! critical section, and an application processor still parks in `ap_entry`;
//! `task` therefore stays [`NONE`] on every core until the scheduler's own
//! per-core run queue lands. What exists now is the *addressing*, proven
//! distinct per core at boot, so the tiers above it have somewhere to put
//! their state.

#[cfg(not(target_os = "none"))]
use core::sync::atomic::AtomicUsize;
use core::sync::atomic::{AtomicBool, AtomicU32, Ordering};

/// The most processors this table carries. A machine with more boots as if it
/// had these; `smp::MAX_CPUS` is the same number, and both are the firmware's
/// `8` ceiling for a machine this kernel claims to run.
pub const MAX_CPUS: usize = 8;

/// The `task` field's value when this processor is not running a task (the
/// boot's own flow, an interrupt, or the idle loop).
pub const NONE: u32 = u32::MAX;

/// One processor's state. Every field is atomic because the core that owns the
/// block is not necessarily the only reader - the boot processor reads another
/// core's block to report it - and the block is `static`, not borrowed.
#[repr(C)]
pub struct Cpu {
    /// The firmware's id for this processor (x86_64 APIC id, aarch64 MPIDR).
    pub id: AtomicU32,
    /// The task this processor is running, or [`NONE`].
    pub task: AtomicU32,
    /// How deep this processor is inside interrupt handlers. The scheduler's
    /// "do not switch here" bit once contexts exist.
    pub irq_depth: AtomicU32,
    /// Set by a wake aimed at this processor, cleared when it picks a task.
    pub need_resched: AtomicBool,
    /// How many tasks this processor has dispatched (the scheduler excluded):
    /// the measurement that ordinary work reaches more than one core.
    pub dispatched: AtomicU32,
}

impl Cpu {
    /// What this processor is running, or [`NONE`].
    pub fn task(&self) -> u32 {
        self.task.load(Ordering::Acquire)
    }

    /// Record what this processor is running; [`NONE`] when it runs no task.
    pub fn set_task(&self, id: u32) {
        self.task.store(id, Ordering::Release);
    }

    /// One more task dispatched here.
    pub fn bump_dispatched(&self) {
        self.dispatched.fetch_add(1, Ordering::Relaxed);
    }

    /// How many tasks this processor has dispatched.
    pub fn dispatched(&self) -> u32 {
        self.dispatched.load(Ordering::Acquire)
    }

    const fn new() -> Cpu {
        Cpu {
            id: AtomicU32::new(NONE),
            task: AtomicU32::new(NONE),
            irq_depth: AtomicU32::new(0),
            need_resched: AtomicBool::new(false),
            dispatched: AtomicU32::new(0),
        }
    }
}

// The array is a constant because a `static` cannot be an array of statics;
// each block is only ever borrowed, never copied, so the interior cells are
// the state (`smp`'s registry has the same shape and reason).
#[allow(
    clippy::declare_interior_mutable_const,
    reason = "an array of per-processor cells is the table; the const is its shape"
)]
const EMPTY: Cpu = Cpu::new();

static CPUS: [Cpu; MAX_CPUS] = [EMPTY; MAX_CPUS];

/// How many processors have been attached, for the boot's report.
static ATTACHED: AtomicU32 = AtomicU32::new(0);

/// On a host build there is no `gs`/`tpidr` the test can install into, so
/// "this processor's block" is a fixed index the test may set. The host suite
/// is the pin for the table's arithmetic, not for the machine's addressing.
#[cfg(not(target_os = "none"))]
static HOST_INDEX: AtomicUsize = AtomicUsize::new(usize::MAX);

/// The block for processor `id`, initialised (idempotent).
///
/// `id` names the firmware's processor id; the slot is `id % MAX_CPUS`, which
/// is a bijection for the ids a machine this size reports and a boot-time
/// mistake (two ids folding onto one slot) the registry already refuses.
pub fn init(id: u32) -> &'static Cpu {
    let cpu = &CPUS[(id as usize) % MAX_CPUS];
    cpu.id.store(id, Ordering::Release);
    cpu.task.store(NONE, Ordering::Release);
    cpu.irq_depth.store(0, Ordering::Release);
    cpu.need_resched.store(false, Ordering::Release);
    ATTACHED.fetch_add(1, Ordering::AcqRel);
    cpu
}

/// Make `cpu` this processor's block. On bare metal this writes the machine
/// register `here()` reads; on a host build it only records the index.
pub fn install(cpu: &'static Cpu) {
    #[cfg(target_os = "none")]
    {
        // No machine register is written: `here()` indexes by the processor's
        // own id, so "installing" is the block's initialisation alone.
        let _ = cpu;
    }
    #[cfg(not(target_os = "none"))]
    {
        HOST_INDEX.store(
            (cpu.id.load(Ordering::Acquire) as usize) % MAX_CPUS,
            Ordering::Release,
        );
        let _ = cpu;
    }
}

/// Attach processor `id`: initialise its block and install it here.
pub fn attach(id: u32) -> &'static Cpu {
    let cpu = init(id);
    install(cpu);
    cpu
}

/// This processor's block. One load on bare metal; on the host, the block the
/// last `install` named.
pub fn here() -> &'static Cpu {
    #[cfg(target_os = "none")]
    {
        of(crate::hal::processor_id())
    }
    #[cfg(not(target_os = "none"))]
    {
        let index = HOST_INDEX.load(Ordering::Acquire);
        assert!(index != usize::MAX, "percpu::here() before install()");
        &CPUS[index]
    }
}

/// How many processors have attached a block.
pub fn attached() -> u32 {
    ATTACHED.load(Ordering::Acquire)
}

/// The block for `id` without installing it - for a reader on another core.
pub fn of(id: u32) -> &'static Cpu {
    &CPUS[(id as usize) % MAX_CPUS]
}

/// The id in each slot, for a reader that has to walk the table rather than
/// name a processor.
pub fn slot_ids() -> [u32; MAX_CPUS] {
    let mut ids = [0u32; MAX_CPUS];
    for (slot, cpu) in CPUS.iter().enumerate() {
        ids[slot] = cpu.id.load(Ordering::Acquire);
    }
    ids
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn two_processors_get_different_blocks() {
        let a = init(1);
        let b = init(2);
        assert_ne!(a as *const Cpu, b as *const Cpu);
        assert_eq!(a.id.load(Ordering::Acquire), 1);
        assert_eq!(b.id.load(Ordering::Acquire), 2);
    }

    #[test]
    fn install_names_the_block_here_returns() {
        let cpu = init(0);
        install(cpu);
        assert_eq!(here() as *const Cpu, cpu as *const Cpu);
        assert_eq!(here().id.load(Ordering::Acquire), 0);
    }

    #[test]
    fn a_task_slot_starts_empty() {
        let cpu = init(0);
        assert_eq!(cpu.task.load(Ordering::Acquire), NONE);
        assert_eq!(cpu.irq_depth.load(Ordering::Acquire), 0);
        assert!(!cpu.need_resched.load(Ordering::Acquire));
    }
}
