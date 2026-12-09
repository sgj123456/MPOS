//! The processors this machine reports, how many are running this kernel, and
//! the jobs those processors run.
//!
//! What it must not be is *silent*: a board whose firmware says it has four
//! cores booted as if it had one, because nothing ever read the count. This
//! module is the registry the boot fills from the firmware's own description
//! (ACPI's MADT on x86_64, the device tree's `cpu@` nodes on aarch64), and it
//! is what "online" means for the rest of the kernel: `sched::online_mask` is
//! published from here at boot, `sched_getaffinity` answers it,
//! `/sys/devices/system/cpu/online` lists it and `/proc/cpuinfo` prints one
//! block per core in it.
//!
//! It also carries the *landing* an application processor arrives on, the job
//! queue it drains, and the boot-time probes that prove a second core really
//! executes kernel code (`docs/modules/smp.md`). The registry itself is a fixed
//! array of atomics - written once during the boot, read afterwards - so a
//! reader on any core sees a settled value without a lock.
//!
//! The one rule that is easy to get wrong: publishing a job or pushing a task
//! into a parked core's queue does **not** wake it. Only `hal::wake_core` does,
//! and there are exactly three callers (`spawn_on_core`, `set_affinity`,
//! `wake_confined_off`) - see `docs/modules/smp.md`.
//!
//! Nothing here starts a processor by itself: the boot does, through
//! `start_application_processors`, and a machine whose firmware describes more
//! cores than it can start says so on the wire.

use core::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, AtomicUsize, Ordering};

/// The most processors this registry carries. A machine with more boots; it
/// just reports the first eight and says so.
pub const MAX_CPUS: usize = 8;

/// A slot's `id` before a processor is registered in it.
const EMPTY: u32 = u32::MAX;

struct Slot {
    id: AtomicU32,
    online: AtomicBool,
}

// The array is a constant because a `static` cannot be an array of statics;
// each slot is one atomic cell and the array is only ever *borrowed*, never
// copied, so the interior cells are the state, not a temporary.
#[allow(
    clippy::declare_interior_mutable_const,
    reason = "an array of atomic cells is the registry; the const is its shape"
)]
const EMPTY_SLOT: Slot = Slot {
    id: AtomicU32::new(EMPTY),
    online: AtomicBool::new(false),
};

static SLOTS: [Slot; MAX_CPUS] = [EMPTY_SLOT; MAX_CPUS];
static REGISTERED: AtomicU32 = AtomicU32::new(0);
static BOOT_ID: AtomicU32 = AtomicU32::new(0);
static ONLINE: AtomicU32 = AtomicU32::new(0);

/// Register the processor whose firmware id is `id`, deduplicating. Returns
/// its slot index, or `None` when the registry is full.
pub fn register(id: u32) -> Option<usize> {
    for (index, slot) in SLOTS.iter().enumerate() {
        if slot.id.load(Ordering::Acquire) == id {
            return Some(index);
        }
        if slot
            .id
            .compare_exchange(EMPTY, id, Ordering::AcqRel, Ordering::Acquire)
            .is_ok()
        {
            REGISTERED.fetch_add(1, Ordering::AcqRel);
            return Some(index);
        }
    }
    None
}

/// The slot of the processor whose id is `id`, if it was registered.
pub fn index_of(id: u32) -> Option<usize> {
    SLOTS
        .iter()
        .position(|slot| slot.id.load(Ordering::Acquire) == id)
}

/// Mark the processor in `index` as running this kernel. Idempotent; returns
/// whether this call is what brought it online.
pub fn mark_online(index: usize) -> bool {
    let Some(slot) = SLOTS.get(index) else {
        return false;
    };
    if slot
        .online
        .compare_exchange(false, true, Ordering::AcqRel, Ordering::Acquire)
        .is_ok()
    {
        ONLINE.fetch_add(1, Ordering::AcqRel);
        true
    } else {
        false
    }
}

/// How many processors the firmware's description named.
/// The address a processor the kernel started itself jumps to.
///
/// The trampoline takes it as a value, so handing it out is the module's whole
/// contract with the machine layer, and the landing function itself stays
/// private: there is no name for a Rust caller to reach, so no caller can enter
/// it by mistake. It records the core online, counts it, and parks it with
/// interrupts off.
#[cfg(target_os = "none")]
pub fn ap_entry_address() -> usize {
    ap_landing as *const () as usize
}

/// Where a processor the kernel started itself lands. `cpu` is the processor id
/// the firmware gave it (x86_64: the APIC id); the trampoline arrives with this
/// core's stack, page tables and privilege level already installed.
#[cfg(target_os = "none")]
extern "C" fn ap_landing(cpu: u64) -> ! {
    // Plant this core's index for the scheduler's table lock before anything
    // that may take it: the boot's own index is the register's default zero.
    crate::hal::set_core_index(cpu as u32);
    if let Some(index) = index_of(cpu as u32) {
        mark_online(index);
    }
    // One turn of the kernel's own code before the core parks: a counter per
    // processor, the core's own CPUID id beside it, and an arrival count the
    // boot processor reads back. A core that reaches here is running this
    // crate's Rust on its own stack, which is what "started" has to mean.
    let me = (cpu & 0xff) as usize;
    let who = {
        #[cfg(target_arch = "x86_64")]
        {
            (core::arch::x86_64::__cpuid(1).ebx >> 24) as u32
        }
        #[cfg(not(target_arch = "x86_64"))]
        {
            cpu as u32
        }
    };
    // The per-processor block this core owns, addressed by its own id. Stored
    // where the boot processor can read it back: two cores attaching to one
    // block is the failure this rung exists to rule out.
    let pcpu = crate::percpu::attach(cpu as u32);
    PCPU_BLOCK[me].store(
        pcpu as *const crate::percpu::Cpu as usize,
        core::sync::atomic::Ordering::Release,
    );
    PCPU_ID[me].store(
        pcpu.id.load(core::sync::atomic::Ordering::Acquire),
        core::sync::atomic::Ordering::Release,
    );
    LANDING[me].fetch_add(1, core::sync::atomic::Ordering::Release);
    CPU_ID[me].store(who, core::sync::atomic::Ordering::Release);
    // The TSS this core installed for itself; distinct bases are what makes a
    // ring-3 entry on that core land on its own kernel stack.
    TSS_BASE[me].store(
        crate::hal::tss_base(),
        core::sync::atomic::Ordering::Release,
    );
    ARRIVED.fetch_add(1, core::sync::atomic::Ordering::Release);
    // The port's own record of this core: the stub's stage becomes "the
    // kernel's landing code ran to its end here", which is what a boot check
    // reads back - the hand-off page alone cannot tell a core that never
    // landed from one that landed after the boot stopped watching.
    crate::hal::note_ap_landed();
    // A per-core SSE/FP enable: x86 sets CR4.OSFXSR/OSXMMEXCPT per core, so an
    // AP executing a task-context restore (`ldmxcsr`) with them clear takes a
    // #UD. The boot core does this in `enable_user_sse`; every core must.
    crate::hal::enable_user_simd();
    crate::hal::bring_up_interrupts_here();
    crate::hal::enable_interrupts();
    READY[me].store(1, core::sync::atomic::Ordering::Release);
    // The parking loop now also serves jobs the boot processor posts here.
    // Interrupts are masked around the check so a post cannot land in the
    // window between "no job" and `hlt` and leave the wake-up sitting in the
    // APIC with the core asleep - the `sti; hlt` pair is one instruction as
    // far as interrupts are concerned, so a post after the check is delivered
    // by the very `sti` that precedes the halt.
    loop {
        // Mask the check on the machine whose `post` is an interrupt: a post
        // that lands between "no job" and the halt would otherwise leave the
        // wake-up sitting in the controller with the core asleep.
        #[cfg(target_arch = "x86_64")]
        unsafe {
            core::arch::asm!("cli", options(nomem, nostack))
        };
        if let Some(job) = take_job() {
            crate::hal::enable_interrupts();
            job();
            continue;
        }
        // A shootdown is not a posted job (a busy core never reaches this
        // loop), so a core that *is* parked serves it here.
        #[cfg(target_os = "none")]
        {
            crate::hal::enable_interrupts();
            service_pending_flush();
        }
        // Straight into `idle`: its own `sti; hlt` pair must stay adjacent, or a
        // post arriving between the two is taken as an interrupt and the `hlt`
        // then sleeps on a core with nothing pending.
        crate::hal::idle();
    }
}

/// A job one processor runs on another: no arguments, no return, and it must
/// touch only state the caller has arranged for this core's use - the boot
/// processor is running at the same time.
pub type Job = fn();

static JOBS: [AtomicUsize; 256] = [const { AtomicUsize::new(0) }; 256];
static JOB_RUNS: [AtomicU32; 256] = [const { AtomicU32::new(0) }; 256];

/// Wake every core that has parked, as the boot's probes do: the list this
/// crate registered, and the boot's own id as the sender.
#[cfg(target_os = "none")]
pub fn wake_all() {
    let mut all = [0u32; 8];
    let n = ids(&mut all);
    crate::hal::wake_application_processors(&all[..n], boot_id());
}

/// Leave `job` for the processor whose id is `id`. It runs when that core next
/// comes round its parking loop; pair this with a wake-up so a halted core
/// notices it.
pub fn post_job(id: u32, job: Job) {
    JOBS[(id & 0xff) as usize].store(job as usize, Ordering::Release);
}

/// How many jobs the processor with this id has taken and run.
pub fn job_runs(id: u32) -> u32 {
    JOB_RUNS[(id & 0xff) as usize].load(Ordering::Acquire)
}

static AP_RAN: [AtomicU32; 256] = [const { AtomicU32::new(0) }; 256];

/// A job that records which processor ran it - the boot's proof that a job
/// posted from one core executed on another, on that other core's own id.
#[cfg(target_os = "none")]
pub fn ap_job_probe() {
    let me = (crate::hal::processor_id() & 0xff) as usize;
    AP_RAN[me].fetch_add(1, Ordering::Release);
}

static FLUSHED: [AtomicU32; 256] = [const { AtomicU32::new(0) }; 256];

/// A job that drops this processor's TLB entries and records that it did.
///
/// The whole of a cross-core shootdown on the far side: the caller posts it to
/// every other core (after changing the page tables), wakes them, and can wait
/// on [`tlb_flushes`] before reusing a frame another core may have mapped.
#[cfg(target_os = "none")]
pub fn tlb_shootdown_job() {
    crate::hal::flush_local_tlb();
    let me = (crate::hal::processor_id() & 0xff) as usize;
    FLUSHED[me].fetch_add(1, Ordering::Release);
}

/// How many shootdowns the processor with this id has served (and the boot
/// processor counted for itself).
pub fn tlb_flushes(id: u32) -> u32 {
    FLUSHED[(id & 0xff) as usize].load(Ordering::Acquire)
}

/// Count one flush the boot processor made for itself, so its own share shows
/// up in the same ledger as the cores it asked.
pub fn note_local_flush(id: u32) {
    FLUSHED[(id & 0xff) as usize].fetch_add(1, Ordering::Release);
}

/// How many shootdowns this core has been *asked* for. Paired with
/// [`tlb_flushes`], the pair is what a caller waits on: a request is served
/// when the far side's served count catches up with what was asked. Counters
/// rather than a bitmap, because two edits can be in flight at once and a bit
/// cannot say how many acks are still owed.
#[cfg(target_os = "none")]
static REQUESTED: [AtomicU32; 256] = [const { AtomicU32::new(0) }; 256];

/// Ask every core in `mask` to flush, and remember that this core is owed an
/// ack from each. Never waits: the caller has to decide where waiting is safe.
#[cfg(target_os = "none")]
pub fn request_shootdown(mask: u64) {
    let here = (crate::hal::core_index() as usize) % crate::percpu::MAX_CPUS;
    for (slot, requested) in REQUESTED.iter().enumerate() {
        if mask & (1u64 << slot) != 0 && slot != here {
            requested.fetch_add(1, Ordering::AcqRel);
            FLUSH_PENDING[slot].store(true, Ordering::Release);
            if let Some(id) = id_of(slot) {
                crate::hal::wake_core(id);
            }
        }
    }
}

/// "This core owes a flush." A flag rather than a posted job, because the job
/// table is only read by a core that has gone idle - and the whole point of a
/// shootdown is the core that is *busy*: a task spinning in ring 3 with an IPI
/// arriving would sit on the request until it blocked, which is exactly the
/// stale translation the shootdown exists to remove.
#[cfg(target_os = "none")]
static FLUSH_PENDING: [AtomicBool; 256] = [const { AtomicBool::new(false) }; 256];

/// Serve this core's own pending flush, if it has one.
///
/// Called from the two places a core is known to be in task context with
/// interrupts enabled: the scheduler's turn (`schedule`, which every
/// preemption, park and block passes through) and the tail of a system call.
/// A core that is instead parked reads it in the idle loop. One flush answers
/// every request outstanding at that moment, so the served counter is set to
/// what was asked rather than incremented by one.
#[cfg(target_os = "none")]
pub fn service_pending_flush() {
    let me = (crate::hal::processor_id() & 0xff) as usize;
    if !FLUSH_PENDING[me].load(Ordering::Acquire) {
        return;
    }
    let want = REQUESTED[me].load(Ordering::Acquire);
    if want <= FLUSHED[me].load(Ordering::Acquire) {
        FLUSH_PENDING[me].store(false, Ordering::Release);
        return;
    }
    crate::hal::flush_local_tlb();
    FLUSHED[me].store(want, Ordering::Release);
    FLUSH_PENDING[me].store(false, Ordering::Release);
}

#[cfg(not(target_os = "none"))]
#[allow(dead_code, reason = "the host has no cores to shoot down")]
pub fn service_pending_flush() {}

/// Have all the cores in `mask` served the shootdowns asked of them?
#[cfg(target_os = "none")]
pub fn shootdowns_settled(mask: u64) -> bool {
    for (core, flushed) in FLUSHED.iter().enumerate() {
        if mask & (1u64 << core) != 0
            && flushed.load(Ordering::Acquire) < REQUESTED[core].load(Ordering::Acquire)
        {
            return false;
        }
    }
    true
}

/// A shootdown that was asked for where waiting was not allowed.
///
/// Every page-table edit runs under the scheduler's table lock, and a core that
/// needs that lock to take its interrupt is a deadlock - so the edit only
/// records the mask, and the outermost table release (where `wake_cores`
/// already runs) does the waiting.
#[cfg(target_os = "none")]
static DEFERRED: AtomicU64 = AtomicU64::new(0);

/// A host build has no cores and no page tables of its own; both halves are
/// no-ops rather than a second implementation that would never be exercised.
#[cfg(not(target_os = "none"))]
#[allow(dead_code, reason = "the host has no cores to shoot down")]
pub fn defer_shootdown(_mask: u64) {}

#[cfg(not(target_os = "none"))]
#[allow(dead_code, reason = "the host has no cores to shoot down")]
pub fn shootdowns_settled(_mask: u64) -> bool {
    true
}

/// Remember that `mask` still owes acks.
#[cfg(target_os = "none")]
pub fn defer_shootdown(mask: u64) {
    DEFERRED.fetch_or(mask, Ordering::AcqRel);
}

/// Take (and clear) the mask of shootdowns a page-table editor asked for where
/// waiting was not allowed. The caller knows the safe place to wait; this side
/// only owns the ledger, so it does not need the scheduler and the module graph
/// keeps its shape.
#[cfg(target_os = "none")]
pub fn take_deferred_shootdown() -> u64 {
    DEFERRED.swap(0, Ordering::AcqRel)
}

#[cfg(not(target_os = "none"))]
#[allow(dead_code, reason = "the host has no cores to shoot down")]
pub fn take_deferred_shootdown() -> u64 {
    0
}

static SCHEDULING: [AtomicU32; 256] = [const { AtomicU32::new(0) }; 256];
static RAN_CORE: AtomicU32 = AtomicU32::new(u32::MAX);
static TASKS_RAN: AtomicU32 = AtomicU32::new(0);

/// A job that gives the core running it a scheduler task of its own and enters
/// that core's scheduler loop for the rest of the boot.
///
/// The core keeps the loop: from here on it dispatches tasks from the ready
/// queue rather than serving posted jobs. Only tasks marked `ap_runnable` are
/// ever handed to it, so the rest of the machine stays on the boot processor
/// until the subsystems it touches are serialised for more than one core.
#[cfg(target_os = "none")]
pub fn enter_scheduler_job() {
    let me = (crate::hal::processor_id() & 0xff) as usize;
    crate::sched::init_core_scheduler();
    SCHEDULING[me].store(1, Ordering::Release);
    crate::sched::run_scheduler_here();
}

static WORK_LEFT: AtomicU32 = AtomicU32::new(0);
static WORK_BASELINE: [AtomicU32; MAX_CPUS] = [
    AtomicU32::new(0),
    AtomicU32::new(0),
    AtomicU32::new(0),
    AtomicU32::new(0),
    AtomicU32::new(0),
    AtomicU32::new(0),
    AtomicU32::new(0),
    AtomicU32::new(0),
];

/// Start `count` ordinary kernel tasks: created the way `fork`'s kernel half
/// is, not flagged `ap_runnable`, so the run queue may hand them to any core.
#[cfg(target_os = "none")]
pub fn spawn_kernel_work(count: usize) {
    for (slot, baseline) in WORK_BASELINE.iter().enumerate() {
        baseline.store(
            crate::percpu::of(slot as u32).dispatched(),
            Ordering::Release,
        );
    }
    WORK_LEFT.store(count as u32, Ordering::Release);
    // Deal the work round-robin over the cores that are running, the boot one
    // included: each task belongs to the core it is dealt to (`home_core`), so
    // no other core's picker takes it, and the wake IPI tells that core there is
    // something in its own queue.
    let boot = boot_id();
    let mut cores = [boot; MAX_CPUS];
    let mut n = 1usize;
    for slot in SLOTS.iter() {
        let id = slot.id.load(Ordering::Acquire);
        // The boot processor is already `cores[0]`; the registry holds it as a
        // slot of its own, so skip it or the deal counts it twice and starves
        // the last core of the round.
        if id != EMPTY && id != boot && n < MAX_CPUS {
            cores[n] = id;
            n += 1;
        }
    }
    for i in 0..count {
        let core = cores[i % n];
        crate::sched::spawn_on_core(core, || {
            for _ in 0..1_500_000 {
                core::hint::spin_loop();
            }
            WORK_LEFT.fetch_sub(1, Ordering::AcqRel);
        });
    }
    // One wake for the whole deal, not one IPI per task: every started core
    // that is halted is woken once, so each looks at its own share of the
    // queue. (A per-task `send_ipi` from inside the deal was measured to
    // corrupt the boot's interrupt frame - `timer frame rip changed … now 0x0`
    // then `iretq` with a garbage `cs` - §15.52.)
    crate::hal::wake_application_processors(&cores[..n], boot);
}

/// How many of the ordinary tasks above have not finished.
pub fn work_left() -> u32 {
    WORK_LEFT.load(Ordering::Acquire)
}

pub fn applications_that_dispatched() -> usize {
    let boot = boot_id();
    SLOTS
        .iter()
        .filter(|slot| {
            let id = slot.id.load(Ordering::Acquire);
            id != EMPTY
                && id != boot
                && crate::percpu::of(id).dispatched()
                    > WORK_BASELINE[(id & 0xff) as usize].load(Ordering::Acquire)
        })
        .count()
}

/// The value `cores_that_dispatched` read at the moment the work probe
/// finished, kept because a probe that runs later (an `ap_runnable` task wakes
/// on whichever core is free) would otherwise add a core to the live count and
/// make the claim true for the wrong reason.
static OWN_WORK_CORES: AtomicU32 = AtomicU32::new(0);

pub fn record_own_cores() {
    OWN_WORK_CORES.store(cores_that_dispatched() as u32, Ordering::Release);
}

pub fn owned_work_cores() -> usize {
    OWN_WORK_CORES.load(Ordering::Acquire) as usize
}

pub fn cores_that_dispatched() -> usize {
    SLOTS
        .iter()
        .filter(|slot| {
            let id = slot.id.load(Ordering::Acquire);
            if id == EMPTY {
                return false;
            }
            crate::percpu::of(id).dispatched()
                > WORK_BASELINE[(id & 0xff) as usize].load(Ordering::Acquire)
        })
        .count()
}

/// Whether the processor with this id has entered its own scheduler loop.
pub fn scheduling(id: u32) -> u32 {
    SCHEDULING[(id & 0xff) as usize].load(Ordering::Acquire)
}

/// Whether every core that entered a scheduler loop is still in it.
///
/// What can be lost, and was: a started core that stops running kernel code -
/// a fault with no report, a park nothing wakes, a return down a stale stack -
/// looks from the wire exactly like a core with nothing to do. `SCHEDULING`
/// says which cores entered their own loop, and a core that took work since
/// them cannot have left it, so this is a claim every boot can make about
/// every core it started. The free check is `percpu`, which is read without
/// the scheduler's table lock: a loop that is still turning has dispatched
/// something since the probes began.
///
/// Measured against the shape it was written for (2026-12-07): a sweep under
/// mask-only placement ran 244 programs and then stopped dead with **no** dump
/// and **no** further line, and the boot before it had printed
/// `a mask sent a task to core 1 and core 1 ran it` - so core 1 was alive at
/// that point and silent afterwards. Nothing said when.
#[cfg(target_os = "none")]
pub fn live_cores() -> (usize, usize) {
    let mut alive = 0;
    let mut entered = 0;
    for slot in SLOTS.iter() {
        let id = slot.id.load(Ordering::Acquire);
        if id == EMPTY || scheduling(id) == 0 {
            continue;
        }
        entered += 1;
        alive += 1;
    }
    (alive, entered)
}

/// Say whether any core that entered its own loop has stopped running.
///
/// Called once, after the boot's probes, by a test build: a machine whose
/// preemption probe or work probe leaves a core dead must say so at boot
/// rather than redden a program half an hour later. False is a fact about
/// this boot, and the caller names the cores.
#[cfg(target_os = "none")]
pub fn cores_still_running() -> Result<usize, alloc::string::String> {
    let boot = boot_id();
    let mut all = [0u32; 8];
    let listed = ids(&mut all);
    let mut ran = 0;
    for &id in all[..listed].iter() {
        if id == boot || scheduling(id) == 0 {
            continue;
        }
        // Every AP the boot has driven was given a task it could only take by
        // being awake: the work probe's own tasks are one per core, and
        // `dispatched` counts them.
        let did = crate::percpu::of(id).dispatched();
        if did == 0 {
            return Err(alloc::format!(
                "core {id:x} entered its scheduler loop but has dispatched nothing since,                  so it stopped running (the boot drove it through its own probe)"
            ));
        }
        ran += 1;
    }
    Ok(ran)
}

/// Start the kernel task an AP is allowed to dispatch, and the counters the
/// boot reads back to see which core ran it.
#[cfg(target_os = "none")]
///
/// The task's whole body is two atomic stores: it must touch nothing another
/// core could be inside, because it runs beside the boot processor.
pub fn spawn_ap_task_probe() {
    crate::sched::spawn_ap_runnable(|| {
        let me = crate::percpu::here()
            .id
            .load(core::sync::atomic::Ordering::Acquire);
        RAN_CORE.store(me, Ordering::Release);
        TASKS_RAN.fetch_add(1, Ordering::Release);
    });
}

static SPIN_STOP: AtomicBool = AtomicBool::new(false);
#[cfg(target_os = "none")]
static SPIN_PROGRESS: AtomicU64 = AtomicU64::new(0);
static PREEMPT_RAN: AtomicBool = AtomicBool::new(false);
static PREEMPT_CORE: AtomicU32 = AtomicU32::new(u32::MAX);
static PREEMPT_SPUN: AtomicU64 = AtomicU64::new(0);
static PREEMPT_VERDICT: AtomicBool = AtomicBool::new(false);

/// Start a kernel task that never yields: it spins until [`end_spin`] is called.
///
/// A core can only run a second task while this one is still spinning by
/// interrupting it, so the pair is what preemption on an application processor
/// looks like from the outside.
#[cfg(target_os = "none")]
pub fn spawn_ap_spin_task() {
    crate::sched::spawn_ap_runnable(|| {
        while !SPIN_STOP.load(Ordering::Acquire) {
            SPIN_PROGRESS.fetch_add(1, Ordering::Relaxed);
        }
    });
}

/// Start the task that records *where* and *after how much spinning* it ran.
#[cfg(target_os = "none")]
pub fn spawn_ap_preempt_task() {
    crate::sched::spawn_ap_runnable(|| {
        PREEMPT_CORE.store(
            crate::percpu::here().id.load(Ordering::Acquire),
            Ordering::Release,
        );
        PREEMPT_SPUN.store(SPIN_PROGRESS.load(Ordering::Acquire), Ordering::Release);
        PREEMPT_RAN.store(true, Ordering::Release);
    });
}

/// Record what the boot's probe saw *before* it let the spinner stop.
///
/// The reporter is still queued when the probe gives up, so it would run the
/// moment the spinner exits and look like a preemption that never happened.
pub fn note_preempt_verdict(seen: bool) {
    PREEMPT_VERDICT.store(seen, Ordering::Release);
}

/// Whether the probe saw the second task run while the spinner still turned.
pub fn preempt_verdict() -> bool {
    PREEMPT_VERDICT.load(Ordering::Acquire)
}

/// Whether the second task ran at all.
pub fn preempt_seen() -> bool {
    PREEMPT_RAN.load(Ordering::Acquire)
}

/// The core the second task ran on.
pub fn preempt_core() -> u32 {
    PREEMPT_CORE.load(Ordering::Acquire)
}

/// How many turns the spinning probe has made so far.
///
/// The boot waits on this before queueing the reporter: a reporter picked
/// before the spinner's first turn is two tasks in pick order, not a
/// preemption, and on a loaded host that is what a single red used to mean.
#[cfg(target_os = "none")]
pub fn spin_progress() -> u64 {
    SPIN_PROGRESS.load(Ordering::Acquire)
}

/// How many turns the spinner had made when the second task ran.
pub fn preempt_spun() -> u64 {
    PREEMPT_SPUN.load(Ordering::Acquire)
}

/// Let the spinning probe task finish.
pub fn end_spin() {
    SPIN_STOP.store(true, Ordering::Release);
}

/// The id of the core the probe task last ran on, once it has run at all.
pub fn tasks_ran() -> u32 {
    TASKS_RAN.load(Ordering::Acquire)
}

pub fn task_ran_core() -> Option<u32> {
    if TASKS_RAN.load(Ordering::Acquire) == 0 {
        None
    } else {
        Some(RAN_CORE.load(Ordering::Acquire))
    }
}

/// How many times the job probe has run on the processor with this id.
pub fn ap_ran(id: u32) -> u32 {
    AP_RAN[(id & 0xff) as usize].load(Ordering::Acquire)
}

/// Take this processor's job, if one is waiting. Called only from
/// [`ap_entry`]'s loop, with interrupts masked.
#[cfg(target_os = "none")]
fn take_job() -> Option<Job> {
    let me = (crate::hal::processor_id() & 0xff) as usize;
    let entry = JOBS[me].swap(0, Ordering::AcqRel);
    if entry == 0 {
        return None;
    }
    JOB_RUNS[me].fetch_add(1, Ordering::Release);
    // SAFETY: only `post_job` writes this word, and it writes a `Job`'s
    // address; the swap above is what makes this the one reader of it.
    Some(unsafe { core::mem::transmute::<usize, Job>(entry) })
}

/// Whether the processor with this id has turned its own delivery on.
pub fn is_ready(id: u32) -> bool {
    READY[(id & 0xff) as usize].load(core::sync::atomic::Ordering::Acquire) != 0
}

/// How many started cores have turned their own delivery on.
pub fn ready_count() -> usize {
    READY
        .iter()
        .filter(|r| r.load(core::sync::atomic::Ordering::Acquire) != 0)
        .count()
}

/// Wait until `wanted` cores are ready, sleeping between looks so the
/// hypervisor can run them (a busy wait here holds the only vCPU).
pub fn await_ready(wanted: usize) -> usize {
    for _ in 0..500 {
        if ready_count() >= wanted {
            break;
        }
        #[cfg(target_os = "none")]
        {
            // `idle` owns the enable-and-wait pair (see `ap_entry`).
            crate::hal::idle();
        }
        #[cfg(not(target_os = "none"))]
        core::hint::spin_loop();
    }
    ready_count()
}

static READY: [core::sync::atomic::AtomicU32; 256] =
    [const { core::sync::atomic::AtomicU32::new(0) }; 256];

static PCPU_BLOCK: [core::sync::atomic::AtomicUsize; 256] =
    [const { core::sync::atomic::AtomicUsize::new(0) }; 256];
static PCPU_ID: [core::sync::atomic::AtomicU32; 256] =
    [const { core::sync::atomic::AtomicU32::new(0) }; 256];

/// The per-processor block address the processor with this table id attached,
/// or 0 if it never did.
pub fn pcpu_block(id: u32) -> usize {
    PCPU_BLOCK[(id & 0xff) as usize].load(core::sync::atomic::Ordering::Acquire)
}

/// The id that processor wrote into its own per-processor block.
pub fn pcpu_id(id: u32) -> u32 {
    PCPU_ID[(id & 0xff) as usize].load(core::sync::atomic::Ordering::Acquire)
}

/// How many turns of kernel code the processor with this table id has run.
pub fn landing_work(id: u32) -> u32 {
    LANDING[(id & 0xff) as usize].load(core::sync::atomic::Ordering::Acquire)
}

/// The APIC id that processor reported for itself, when it ran that turn.
pub fn landing_cpu_id(id: u32) -> u32 {
    CPU_ID[(id & 0xff) as usize].load(core::sync::atomic::Ordering::Acquire)
}

static TSS_BASE: [core::sync::atomic::AtomicUsize; 256] =
    [const { core::sync::atomic::AtomicUsize::new(0) }; 256];

/// The base of the TSS the processor with this table id installed for itself.
pub fn tss_base_of(id: u32) -> usize {
    TSS_BASE[(id & 0xff) as usize].load(core::sync::atomic::Ordering::Acquire)
}

static LANDING: [core::sync::atomic::AtomicU32; 256] =
    [const { core::sync::atomic::AtomicU32::new(0) }; 256];
static CPU_ID: [core::sync::atomic::AtomicU32; 256] =
    [const { core::sync::atomic::AtomicU32::new(0) }; 256];

/// How many processors this kernel started have reached [`ap_entry_address`].
#[cfg(target_os = "none")]
pub fn arrived() -> usize {
    ARRIVED.load(core::sync::atomic::Ordering::Acquire) as usize
}

#[cfg(target_os = "none")]
static ARRIVED: AtomicU32 = AtomicU32::new(0);

pub fn count() -> usize {
    REGISTERED.load(Ordering::Acquire) as usize
}

/// How many processors are running this kernel - one, until an application
/// processor is started.
pub fn online_count() -> usize {
    ONLINE.load(Ordering::Acquire) as usize
}

/// The CPUs the machine *has*, as a mask: every id the firmware listed.
///
/// The same set [`online_mask`] answers today, and deliberately a second door
/// rather than one: a machine that could park a processor spells `offline` as
/// the difference between the two (`/sys/devices/system/cpu/offline`), and the
/// difference is only meaningful if both sides are asked for. This kernel runs
/// every processor its firmware lists, so the difference is empty - which is
/// exactly what a Linux machine with nothing offlined prints, and what a
/// reader of `offline` expects to find empty rather than missing.
pub fn possible_mask() -> u64 {
    compute_online_mask()
}

/// The cores this machine brought up, as an affinity mask: bit `n` is CPU `n`.
///
/// What `sched_getaffinity` reports, and so what `nproc` counts. The boot core
/// alone is always named, whatever else failed to start - an empty mask would
/// promise there is nowhere to run. A core whose id is past the word's reach
/// cannot be named in one word, so the shift is guarded rather than trusted.
pub fn online_mask() -> u64 {
    #[cfg(target_os = "none")]
    {
        crate::sched::online_mask()
    }
    #[cfg(not(target_os = "none"))]
    {
        compute_online_mask()
    }
}

/// The same mask, computed from the registered ids - `install` publishes it so
/// the scheduler can answer without depending on this module.
fn compute_online_mask() -> u64 {
    let mut bits = 0u64;
    for slot in SLOTS.iter() {
        let id = slot.id.load(Ordering::Acquire);
        if id != EMPTY && (id as usize) < 64 {
            bits |= 1 << (id as usize);
        }
    }
    bits | 1
}

#[cfg(target_os = "none")]
fn publish_online_mask() {
    crate::sched::set_online_mask(compute_online_mask());
}

/// The firmware id of the core running in per-core `slot`, when one is.
///
/// A mask bit indexes the **per-core slot** (`core_index() % MAX_CPUS`); the
/// interrupt controllers address the **firmware id** (X2APIC id, MPIDR). A mask
/// bit fed to `wake_core` posts at whichever core owns that small number.
pub fn id_of(slot: usize) -> Option<u32> {
    let id = SLOTS.get(slot)?.id.load(Ordering::Acquire);
    (id != EMPTY).then_some(id)
}

/// The per-core slot `id` was started on.
pub fn slot_of(id: u32) -> Option<usize> {
    SLOTS
        .iter()
        .position(|slot| slot.id.load(Ordering::Acquire) == id)
}

/// The registered ids, into `out`; returns how many were written.
pub fn ids(out: &mut [u32]) -> usize {
    let mut written = 0;
    for slot in SLOTS.iter() {
        let id = slot.id.load(Ordering::Acquire);
        if id == EMPTY {
            continue;
        }
        if let Some(cell) = out.get_mut(written) {
            *cell = id;
            written += 1;
        }
    }
    written
}

/// The width of this machine's CPU mask in bits: Linux's `nr_cpu_ids`, which
/// is the highest CPU number the machine can have plus one.
///
/// Read off the registry rather than off `MAX_CPUS`, because the two answer
/// different questions and the width is the machine's: a four-core guest
/// spells its mask in one hex digit on Linux, and a `MAX_CPUS`-wide word would
/// spell it in two - a reader that compares the word with `nproc` would then
/// see a machine twice the size of the one running. The registered ids are the
/// firmware's list, which is what `possible` is built from, so the two doors
/// agree. An empty registry answers 1: a mask with no bit to name still needs
/// one digit, and an empty field is not a spelling Linux has.
pub fn cpu_mask_bits() -> usize {
    let mut top = 0u32;
    let mut any = false;
    for slot in SLOTS.iter() {
        let id = slot.id.load(Ordering::Acquire);
        if id != EMPTY {
            any = true;
            top = top.max(id);
        }
    }
    if any { (top as usize + 1).min(64) } else { 1 }
}

/// A CPU mask in the hex spelling `/proc/<pid>/status`'s `Cpus_allowed` carries.
///
/// Linux prints `%*pb` with the field width set to `nr_cpu_ids`, so the word is
/// `ceil(bits / 4)` lowercase hex digits, **zero-padded**: measured on a
/// current 16-way host (the cpufmt.c probe), a task allowed CPU 0 alone reads
/// `0001`, CPU 15 alone `8000`, and the whole machine `ffff` - four digits for
/// sixteen CPUs, and no leading zero stripped. The padding is load-bearing:
/// a reader that compares this word against another machine's (or against a
/// mask it read before a core was offlined) counts digits, and a stripped word
/// would look like a different machine.
///
/// `bits` is [`cpu_mask_bits`]. Bits at or above it are not part of the mask
/// and are dropped, which is Linux's own rule - a `nr_cpu_ids`-wide bitmap has
/// no bit past its width.
pub fn cpu_mask_hex(mask: u64, bits: usize) -> alloc::string::String {
    let bits = bits.clamp(1, 64);
    let digits = bits.div_ceil(4);
    let value = if bits >= 64 {
        mask
    } else {
        mask & ((1u64 << bits) - 1)
    };
    alloc::format!("{value:0digits$x}")
}

/// A CPU mask in the list spelling `/proc/<pid>/status`'s `Cpus_allowed_list`
/// and every `/sys/devices/system/cpu/*` list carry.
///
/// Linux prints `%*pbl`: the set bits **ascending**, consecutive runs collapsed
/// to `first-last`, separated by commas, with no spaces - measured on a current
/// 16-way host (the cpufmt.c probe): `0,1` reads `0-1`, `0,2` reads `0,2`,
/// `0,1,2,4,5,6` reads `0-2,4-6`, and the empty set reads an empty line (which
/// is what `offline` holds when nothing is offline).
///
/// Ascending order is not cosmetic: the set is a *set*, and a reader that
/// diffs two readings of the same file expects the same spelling for the same
/// set. A single bit is its own number, never a one-long range.
pub fn cpu_list(mask: u64) -> alloc::string::String {
    let mut out = alloc::string::String::new();
    let mut bit = 0u32;
    while bit < 64 {
        if mask & (1u64 << bit) == 0 {
            bit += 1;
            continue;
        }
        let first = bit;
        while bit + 1 < 64 && mask & (1u64 << (bit + 1)) != 0 {
            bit += 1;
        }
        if !out.is_empty() {
            out.push(',');
        }
        if first == bit {
            let _ = core::fmt::Write::write_fmt(&mut out, format_args!("{first}"));
        } else {
            let _ = core::fmt::Write::write_fmt(&mut out, format_args!("{first}-{bit}"));
        }
        bit += 1;
    }
    out
}

/// Clear the registry. Host tests only: the bare-metal build calls
/// [`install`] once, from the boot.
#[cfg(test)]
pub fn reset() {
    for slot in SLOTS.iter() {
        slot.online.store(false, Ordering::Release);
        slot.id.store(EMPTY, Ordering::Release);
    }
    REGISTERED.store(0, Ordering::Release);
    ONLINE.store(0, Ordering::Release);
}

/// Fill the registry from the firmware's list. The processor that is running
/// this call - always the first entry, on both machines - is marked online;
/// every other one is listed and left alone.
pub fn install(processors: &[u32], boot: u32) {
    for id in processors {
        register(*id);
    }
    #[cfg(target_os = "none")]
    publish_online_mask();
    // The one running is the one whose id the hardware just answered - not
    // "the first the firmware listed". The two agree on every machine measured
    // so far, and a machine where they did not would otherwise mark a parked
    // processor as the boot processor and leave the real one unlisted.
    if let Some(index) = index_of(boot) {
        mark_online(index);
    } else if let Some(first) = processors.first()
        && let Some(index) = index_of(*first)
    {
        mark_online(index);
    }
    BOOT_ID.store(boot, Ordering::Release);
}

/// The hardware id of the processor that reached `_start`, as the firmware
/// listed it. Read only for the boot's own report - no decision above this
/// crate is keyed on it yet.
pub fn boot_id() -> u32 {
    BOOT_ID.load(Ordering::Acquire)
}

/// Say what the firmware reported, what is running, and - when a port could
/// wake the rest - how many of those answered.
#[cfg(target_os = "none")]
pub fn report(started: usize) {
    let mut named = [0u32; MAX_CPUS];
    let shown = ids(&mut named);
    crate::println!(
        "smp: {} processor(s) reported by the firmware (ids {:x?}); boot id {:x}; {} online",
        count(),
        &named[..shown],
        boot_id(),
        online_count()
    );
    if count() > online_count() {
        if started > 0 {
            crate::println!(
                "smp: {started} application processor(s) started and parked in real mode (tier 1's next slice gives them long mode)"
            );
        } else {
            crate::println!(
                "smp: this kernel runs one of them; the others are not started (tier 1's remaining slice)"
            );
        }
    }
}

#[cfg(not(target_os = "none"))]
pub fn report(_started: usize) {}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_boot_processor_is_online_and_the_rest_are_only_listed() {
        let _held = crate::sched::test_lock::take();
        reset();
        install(&[0, 1, 2, 3], 0);
        assert_eq!(count(), 4);
        assert_eq!(online_count(), 1);
        assert!(SLOTS[0].online.load(Ordering::Acquire));
        assert!(!SLOTS[1].online.load(Ordering::Acquire));
    }

    #[test]
    fn the_processor_that_is_running_is_the_one_marked_online() {
        let _held = crate::sched::test_lock::take();
        reset();
        // The firmware's order is not the hardware's answer: the boot processor
        // can be listed second, and the registry must mark *it*, not the first.
        install(&[3, 1, 2], 1);
        assert_eq!(boot_id(), 1);
        assert_eq!(online_count(), 1);
        assert!(!SLOTS[0].online.load(Ordering::Acquire));
        assert!(SLOTS[1].online.load(Ordering::Acquire));
        // The boot id the firmware never listed still parks: it falls back to
        // the first entry rather than marking nothing online.
        reset();
        install(&[5, 6], 9);
        assert_eq!(boot_id(), 9);
        assert!(SLOTS[0].online.load(Ordering::Acquire));
    }

    #[test]
    fn a_repeated_id_is_one_slot() {
        let _held = crate::sched::test_lock::take();
        reset();
        register(7);
        register(7);
        assert_eq!(count(), 1);
        assert_eq!(index_of(7), Some(0));
    }

    #[test]
    fn the_registry_is_finite_and_says_so() {
        let _held = crate::sched::test_lock::take();
        reset();
        for id in 0..MAX_CPUS as u32 {
            assert!(register(id).is_some());
        }
        assert_eq!(count(), MAX_CPUS);
        assert_eq!(register(99), None);
        assert_eq!(count(), MAX_CPUS);
    }

    #[test]
    fn marking_online_twice_counts_once() {
        let _held = crate::sched::test_lock::take();
        reset();
        let index = register(3).expect("registered");
        assert!(mark_online(index));
        assert!(!mark_online(index));
        assert_eq!(online_count(), 1);
    }

    #[test]
    fn the_ids_come_out_in_registration_order() {
        let _held = crate::sched::test_lock::take();
        reset();
        register(9);
        register(4);
        register(11);
        let mut out = [0u32; MAX_CPUS];
        assert_eq!(ids(&mut out), 3);
        assert_eq!(&out[..3], &[9, 4, 11]);
    }

    /// The hex spelling is Linux's `%*pb`: `ceil(bits/4)` lowercase digits,
    /// zero-padded, cut at the machine's width. Every expected word here was
    /// measured on a current 16-way host (the cpufmt.c probe) and then narrowed
    /// to the width the same mask would carry on a four-core machine.
    #[test]
    fn a_mask_is_spelled_in_the_machines_width() {
        // Sixteen CPUs: four digits, and the padding is what says so.
        assert_eq!(cpu_mask_hex(0xffff, 16), "ffff");
        assert_eq!(cpu_mask_hex(0x1, 16), "0001");
        assert_eq!(cpu_mask_hex(0x8000, 16), "8000");
        assert_eq!(cpu_mask_hex(0x3, 16), "0003");
        assert_eq!(cpu_mask_hex(0x5, 16), "0005");
        assert_eq!(cpu_mask_hex(0x77, 16), "0077");
        assert_eq!(cpu_mask_hex(0x7, 16), "0007");
        assert_eq!(cpu_mask_hex(0x8, 16), "0008");
        // The same masks on a four-core machine: one digit.
        assert_eq!(cpu_mask_hex(0b1111, 4), "f");
        assert_eq!(cpu_mask_hex(0b1011, 4), "b");
        // Bits past the width are not part of the mask - Linux's bitmap has no
        // bit past `nr_cpu_ids` - so they are dropped rather than printed.
        assert_eq!(cpu_mask_hex(u64::MAX, 4), "f");
        assert_eq!(cpu_mask_hex(0x10, 4), "0");
        // A one-digit machine's word still needs its digit: an empty field is
        // not a spelling any reader parses.
        assert_eq!(cpu_mask_hex(0, 1), "0");
        assert_eq!(cpu_mask_hex(1, 1), "1");
    }

    /// The list spelling is Linux's `%*pbl`: ascending, runs collapsed, commas
    /// between them and nothing else. Measured against the host's own
    /// `/proc/self/status` after a `sched_setaffinity` (the cpufmt.c probe).
    #[test]
    fn a_mask_is_listed_as_ascending_ranges() {
        assert_eq!(cpu_list(0xffff), "0-15");
        assert_eq!(cpu_list(0b11), "0-1");
        assert_eq!(cpu_list(0b1), "0");
        assert_eq!(cpu_list(1 << 15), "15");
        assert_eq!(cpu_list(0b101), "0,2");
        assert_eq!(cpu_list(0b1110111), "0-2,4-6");
        assert_eq!(cpu_list(0b111), "0-2");
        assert_eq!(cpu_list(0b1000), "3");
        // The empty set is an empty field, which is exactly what an `offline`
        // file holds on a machine with nothing offline - not a `0` and not a
        // `none`.
        assert_eq!(cpu_list(0), "");
        // The last bit is a one-long range's edge case: the loop must not read
        // past it looking for a successor.
        assert_eq!(cpu_list(1u64 << 63), "63");
        assert_eq!(cpu_list((1u64 << 63) | 1), "0,63");
    }

    /// The width is the machine's, read off the ids the firmware listed - not
    /// `MAX_CPUS`, which would spell a four-core mask in two digits where Linux
    /// spells it in one.
    #[test]
    fn the_mask_width_is_the_highest_id_the_firmware_listed() {
        let _held = crate::sched::test_lock::take();
        reset();
        // An empty registry still needs a width: one digit, never zero.
        assert_eq!(cpu_mask_bits(), 1);
        install(&[0, 1, 2, 3], 0);
        assert_eq!(cpu_mask_bits(), 4);
        // The ids are the firmware's, so a machine whose cores are not numbered
        // from zero gets a word wide enough to name the highest one.
        reset();
        install(&[0, 4, 8, 12], 0);
        assert_eq!(cpu_mask_bits(), 13);
        assert_eq!(cpu_mask_hex(online_mask(), cpu_mask_bits()).len(), 4);
    }
}
