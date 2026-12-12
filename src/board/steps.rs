//! The five steps with an ordering contract, beside the flow that calls them.
//!
//! [`super::flow`] is one sequence on every machine - the console service, the
//! device probe, and the kernel's own boot - so this module is not a set of
//! steps two machines pick from: it is the steps the one sequence runs, each of
//! them carrying an order that has to hold and that used to be written down once
//! per machine body (which is why they are functions rather than inline calls):
//!
//! 1. the scheduler adopts the running boot context as task 0, before anything
//!    spawns or blocks ([`start_scheduler`]);
//! 2. the standard file table goes over the tty table and a ramfs becomes `/`,
//!    before any check opens a path ([`mount_ramfs_root`]);
//! 3. the boot archive is unpacked into that root ([`unpack`]);
//! 4. the console mux goes up *before* the receiver is armed, so a keystroke
//!    cannot arrive with no session to belong to ([`arm_console`]);
//! 5. `/init` is loaded and lands on pid 1 - and something must be pid 1 or the
//!    boot has not handed the machine over at all ([`hand_to_init`]).
//!
//! Two more are here for the same reason rather than for an order of their own:
//! [`bring_up_net`] is the stack over whatever adapter the probe published, and
//! [`register_exit_hooks`] is the one list of what a dying process's descriptors
//! own. Both are written once because writing them per machine is how the two
//! came to claim different network setups and different cleanup for the same
//! descriptors (`NOTES.md` §13.4).
//!
//! What is *not* here any more is the kernel's own mounting of anything but the
//! bootstrap root: `/dev`, the host share and the disk were steps of this module
//! until the mount moved to whoever owns the tree it lands on, which is the early
//! userland (`assets/initramfs/core/init`, `NOTES.md` §15.6).
//!
//! # Why the steps are here and not in the library
//!
//! [`arm_console`] is half machine wiring: `vcmux::init` is the kernel's, but
//! arming the receiver is `crate::arch::enable_console_interrupts`, and the
//! kernel's own modules may not reach for the machine layer - `xtask depgraph`
//! enforces that `only main/lib may reach the machine layer directly`
//! (`ARCHITECTURE.md` §2, and the allow-list at `xtask/src/depgraph.rs`'s
//! `ARCH_EXEMPT`). It names the wiring as the thing that "starts it
//! (`arch::boot`), **arms its console interrupts** and reads its breakpoint
//! counter" - this is that arming.
//!
//! The library's `boot` module was the first home tried and it is the wrong one
//! for a second reason: the steps below need `crate::sched` and `crate::vfs`,
//! and `vfs` already names `boot` once (it reads the command line for
//! `/proc/cmdline`), so `boot` reaching back would close the graph's ninth mutual
//! pair. Putting them in the wiring crate - which sits above both, and is the
//! layer allowed to name the machine at all - adds no edge the ratchet can see
//! and no cycle (`NOTES.md` §14.9).

use alloc::string::String;
use alloc::vec;

use mpos::{arch, sched, vfs};

/// The scheduler adopts the running context - the boot stack - as task 0 and
/// installs its loop.
///
/// Must come before any spawn, and before anything that asks `sched::started()`:
/// the syscall gate answers differently before this call than after it, which is
/// what lets the machine layer's pre-scheduler probe take traps while `/init`'s
/// own calls route into the shared dispatch table.
pub fn start_scheduler() {
    sched::init();
    mpos::println!(
        "scheduler up: {} slots, running task {:?}",
        sched::MAX_TASKS,
        sched::current()
    );
}

/// Hand every started core its own scheduler, and prove one dispatches a task.
///
/// Runs after [`start_scheduler`] because both halves need a built table: a
/// core's scheduler task is created in it, and the probe task is queued in it.
/// The probe task is `ap_runnable` - the only kind an AP may pick - so this
/// reads the ready queue on another core without moving the rest of the boot
/// off the boot processor. A machine whose APs never started does nothing
/// here, and so does the second machine: its APs park in `ap_entry` until a
/// scheduler loop of their own is wired (docs/notes/13-machine-seam.md 13.16).
#[cfg(target_os = "none")]
pub fn smp_scheduler_probe() {
    // The LAPIC timer rate is measured once, here, on the boot core, before any
    // application processor arms its own: a core that calibrates before its
    // scheduler runs has no clock and dies of a null fetch (2026-12-04). The
    // value is machine-wide, and an idle core arms from it on its first idle
    // turn - which this probe's polls give it before any spinning task exists.
    // The measurement is a bounded spin beside other cores, so a busy host can
    // miss it; a boot that answered `0` would leave every core without a timer
    // and report the absence as "nothing preempted", which is a different
    // finding. Three tries, as the scheduler's own arming does.
    let mut per_ms = mpos::hal::ensure_timer_calibrated();
    let mut tries = 0;
    while per_ms == 0 && tries < 3 {
        mpos::hal::idle_once();
        per_ms = mpos::hal::ensure_timer_calibrated();
        tries += 1;
    }
    mpos::println!("smp: local-APIC timer measured at {per_ms} counts/ms (tries {tries})");
    let boot = mpos::smp::boot_id();
    let mut all = [0u32; 8];
    let listed = mpos::smp::ids(&mut all);
    let ids = &all[..listed];
    let ready = mpos::smp::ready_count();
    if ready == 0 {
        return;
    }
    for &id in ids.iter().filter(|&&id| id != boot) {
        mpos::smp::post_job(id, mpos::smp::enter_scheduler_job);
    }
    mpos::hal::wake_application_processors(ids, boot);
    let mut inside = 1usize;
    for _ in 0..2000 {
        inside = 1 + ids
            .iter()
            .filter(|&&id| id != boot && mpos::smp::scheduling(id) != 0)
            .count();
        if inside > ready {
            break;
        }
        mpos::hal::idle_once();
    }

    mpos::println!(
        "smp: {inside} of {} core(s) entered their own scheduler loop",
        ready + 1
    );
    mpos::smp::spawn_ap_task_probe();
    // A core that entered its loop is halted in it (nothing wakes it: it has no
    // timer of its own yet), so the task queued after it entered waits until an
    // IPI brings the core round the loop again.
    mpos::hal::wake_application_processors(ids, boot);
    let mut core = None;
    for _ in 0..2000 {
        core = mpos::smp::task_ran_core();
        if core.is_some() {
            break;
        }
        mpos::hal::idle_once();
    }
    match core {
        Some(id) => mpos::println!(
            "smp: a kernel task was dispatched on core id {id:x} (the boot processor is {boot:x})"
        ),
        None => mpos::println!("smp: no started core dispatched the probe task"),
    }
}

/// Ask one application processor to interrupt a task that never yields.
///
/// The spinner and the reporter are both queued for application processors, and
/// only **one** processor is woken, so both must be picked by that one core;
/// the reporter can only run while the spinner is still turning if that core
/// took its own timer interrupt. `preempt_spun` is how many turns the spinner
/// had made at that instant, which is what makes the reading a proof and not a
/// coincidence: a reporter that ran *first* records zero.
#[cfg(target_os = "none")]
pub fn smp_preempt_probe() {
    let boot = mpos::smp::boot_id();
    let mut all = [0u32; 8];
    let listed = mpos::smp::ids(&mut all);
    let others: alloc::vec::Vec<u32> = all[..listed]
        .iter()
        .copied()
        .filter(|&id| id != boot && mpos::smp::scheduling(id) != 0)
        .collect();
    let Some(&core) = others.last() else {
        return;
    };
    mpos::smp::spawn_ap_spin_task();
    // Exactly one core is woken: the other application processors stay halted,
    // so neither queued task can be run anywhere else.
    mpos::hal::wake_application_processors(&[core], boot);
    // Wait until the spinner is demonstrably turning before the reporter is
    // queued. A reporter picked *first* is two tasks in pick order and not a
    // preemption - the reading `preempt_spun` exists to refuse - and on a
    // loaded host that ordering used to redden this case. The proof is not
    // weakened: a spinner that never turned ends the wait with no reporter.
    let start = mpos::hal::since_boot_nanos();
    while mpos::smp::spin_progress() == 0 {
        if mpos::hal::since_boot_nanos() - start > 100_000_000 {
            break;
        }
        core::hint::spin_loop();
    }
    mpos::smp::spawn_ap_preempt_task();
    mpos::hal::wake_application_processors(&[core], boot);
    let mut spins = 0u64;
    while !mpos::smp::preempt_seen() && spins < 400_000_000 {
        core::hint::spin_loop();
        spins += 1;
    }
    let verdict = mpos::smp::preempt_seen();
    mpos::smp::note_preempt_verdict(verdict);
    mpos::smp::end_spin();
    // A task this probe queued is the probe's to finish: when no core picked it
    // up above (the verdict is false), wake every application processor once
    // more and let the queue drain, so the task leaves through its own exit
    // rather than sitting behind every later start-up step for ever.
    if !verdict {
        mpos::hal::wake_application_processors(&all[..listed], boot);
        let _ = mpos::sched::block_until_nanos(
            mpos::smp::preempt_seen,
            mpos::hal::since_boot_nanos() + 500_000_000,
        );
    }
    if verdict {
        let ran = mpos::smp::preempt_core();
        let spun = mpos::smp::preempt_spun();
        mpos::println!(
            "smp: core {ran:x} preempted a spinning task so a second one ran (spun {spun} turns first)"
        );
    } else {
        mpos::println!("smp: no core preempted a spinning task within the bound");
    }
}

/// Put ordinary kernel tasks - created the way a fork child's kernel half is,
/// not flagged for any particular core - on the shared run queue and see how
/// many processors pick them up.
///
/// The boot processor is the one running this function, so it dispatches none
/// of them while it spins here: every core that shows up in the count is a
/// processor that reached into the one run queue and took work of its own.
#[cfg(target_os = "none")]
pub fn smp_work_probe() {
    let boot = mpos::smp::boot_id();
    let mut all = [0u32; 8];
    let listed = mpos::smp::ids(&mut all);
    let ids = &all[..listed];
    let ready = mpos::smp::ready_count();
    if ready == 0 {
        return;
    }
    // One task per core, dealt round-robin, so every core has work of its own
    // and none waits on another's.
    mpos::smp::spawn_kernel_work(ready + 1);
    mpos::hal::wake_application_processors(ids, boot);
    // Block the boot task rather than spinning: the scheduler's own turn is
    // where a finished task's stack is released, and a boot processor that
    // hogs itself here would leave every one of them held.
    for _ in 0..4000 {
        if mpos::smp::work_left() == 0 {
            break;
        }
        mpos::sched::sleep_ticks(1);
    }
    let left = mpos::smp::work_left();
    mpos::smp::record_own_cores();
    let cores = mpos::smp::owned_work_cores();
    mpos::println!(
        "smp: ordinary kernel tasks were dispatched on {cores} of {} core(s) ({left} left)",
        ready + 1
    );
    // Whether the cores survived that work at all: a core whose task died where
    // it should have exited stops answering, and the answer here says so before
    // the rest of the boot blames the wrong subsystem.
    let before = mpos::smp::tasks_ran();
    mpos::smp::spawn_ap_task_probe();
    mpos::hal::wake_application_processors(ids, boot);
    for _ in 0..4000 {
        if mpos::smp::tasks_ran() > before {
            break;
        }
        mpos::sched::sleep_ticks(1);
    }
    let alive = if mpos::smp::tasks_ran() > before {
        1
    } else {
        0
    };
    mpos::println!(
        "smp: {alive} extra task(s) picked up after ordinary work on the application processors"
    );
}

/// A progress line for a machine that has stopped without saying why.
///
/// One line every second and a quarter, and a fuller one when nothing has
/// entered a syscall for a long while. It exists because a stop with **no panic
/// and no fault** has no instrument at all: the panic path never runs, so the
/// one report that would name a core, a slot and a syscall never prints.
/// Measured twice on 2026-12-07 - a four-core lane under mask-only placement ran
/// 244 programs and then stopped dead with `=== RUN` as its last byte, and
/// neither run could say whether a task was spinning or a core had left its
/// loop.
///
/// A test build only: a production boot must not print this, and the gate is the
/// same `selftest` feature that puts the suites in the image.
#[cfg(all(target_os = "none", feature = "selftest"))]
pub fn arm_progress_heartbeat() {
    const QUIET_LIMIT: u64 = 8_000;
    // Every fourth beat prints the fuller state even when a live core keeps
    // `quiet_ms` small: that metric is the **minimum** syscall age over cores,
    // so one program still issuing calls can hide a lane whose other cores are
    // stopped - the ambiguity the four-core `t-thread-join` stalls were read
    // with.
    static BEATS: core::sync::atomic::AtomicU64 = core::sync::atomic::AtomicU64::new(0);
    mpos::sched::runtime_spawn_report(|| {
        loop {
            mpos::sched::sleep_ticks(250);
            let quiet = mpos::sched::latency::quiet_ms();
            let (turns, since_turn) = mpos::sched::latency::turn_record();
            // The machine's own readings beside the scheduler's: a stalled lane
            // whose tick counter races the wall clock (a storm) reads here, and
            // so does one where neither moves.
            let ticks = mpos::hal::ticks();
            let wall = mpos::hal::since_boot_nanos() / 1_000_000;
            let intr = mpos::hal::interrupts_taken();
            let beat = BEATS.fetch_add(1, core::sync::atomic::Ordering::Relaxed);
            if quiet > QUIET_LIMIT || beat % 4 == 3 {
                mpos::println!(
                    "mpos: quiet for {quiet}ms, {turns} scheduler turn(s), last {since_turn}ms ago, \
                     ticks {ticks}, wall {wall}ms, intr {intr}"
                );
                mpos::println!("{}", mpos::sched::runtime_machine_state());
                mpos::println!("mpos:   {}", mpos::sched::runtime_task_states());
                for id in 0..mpos::percpu::MAX_CPUS as u32 {
                    let cpu = mpos::percpu::of(id);
                    let named = cpu.id.load(core::sync::atomic::Ordering::Acquire);
                    if named == id {
                        mpos::println!(
                            "mpos:   core {named:x} task={} dispatched={}",
                            cpu.task.load(core::sync::atomic::Ordering::Acquire),
                            cpu.dispatched()
                        );
                    }
                }
            } else {
                mpos::println!(
                    "mpos: alive, quiet for {quiet}ms, {turns} turn(s), last {since_turn}ms ago, \
                     ticks {ticks}, wall {wall}ms, intr {intr}"
                );
            }
        }
    });
}

/// The boot task's filesystem: the standard file table over the tty table, and a
/// ramfs as `/`.
///
/// The ramfs is the bootstrap root and the *only* tree this kernel establishes -
/// it is Linux's rootfs, and the real root arrives later, mounted and promoted by
/// the initramfs's own `/init` (`assets/initramfs/core/init`). What is fixed here
/// is the *order*: the tty table exists before the standard file table is built
/// over it (the console tty is what the table's entries are made from), and `/`
/// exists before anything resolves a path through it - the archive's unpack, and
/// the `/init` the machine is handed to.
pub fn mount_ramfs_root() {
    vfs::file::init_standard(vfs::tty::init());
    // The instance, not a borrow of it: the root slot has to be able to answer
    // which filesystem serves a node (`Vfs::mount_root` says what that costs).
    let root = vfs::ramfs::RamFs::new();
    vfs::mount_root(root);
}

/// Unpack the boot archive into the root.
///
/// The bytes come from the boot record, which is the loader's business; the tree
/// they land in is the ramfs above. A boot with no archive is a boot whose whole
/// userland is on the disk its own init mounts, and the flow says so rather than
/// calling this.
pub fn unpack(archive: &[u8]) {
    let members =
        vfs::tar::unpack_into(vfs::global(), archive).expect("the boot archive was broken");
    mpos::println!("initramfs: {members} members unpacked");
}

/// Arm the console's own interrupts and give the wire to the console mux.
///
/// The order *inside* this function is the contract, and it is the reason it is
/// one function rather than two calls at two call sites: the mux goes up first,
/// so that from the moment the receiver can deliver a byte the byte belongs to
/// the *active virtual console* rather than to the console tty. A receiver armed
/// before the mux delivers its first keystroke to a tty whose session is not the
/// one the machine is showing (`NOTES.md` §13.16).
///
/// It is called from the one flow, before the handoff and before the stack: from
/// here the console stops polling its receiver and starts queueing into a ring an
/// interrupt drains, so the writer has to be queueing before a program on the
/// other end of the wire reads anything, and the receiver's bytes have to have a
/// session to belong to.
pub fn arm_console() {
    vfs::vcmux::init();
    arch::enable_console_interrupts();
}

/// Hand the machine's network adapter to the one stack, and start its service.
///
/// The device is the one the probe published (`drivers::virtio::probe`), whichever
/// transport it answered on, and everything above the device is one copy: the same
/// `net::init` builds eth0 and smoltcp's loopback over whatever `NetDevice` it is
/// handed, and the same `spawn_service` starts the task that keeps a connection
/// moving while its owner is blocked. The line below is the *stack's*
/// configuration rather than a machine's, because QEMU's user-mode network answers
/// the same address on either.
///
/// The device is passed in rather than looked up here: a caller with no adapter
/// says so in its own line and the socket calls answer `ENETDOWN`.
pub fn bring_up_net(dev: alloc::sync::Arc<dyn mpos::drivers::virtio::NetDevice>) {
    let mac = dev.mac();
    mpos::net::init(dev);
    mpos::net::spawn_service();
    mpos::println!(
        "net: virtio-net up at 10.0.2.15/24, gateway 10.0.2.2, MAC \
         {:02x}:{:02x}:{:02x}:{:02x}:{:02x}:{:02x}",
        mac[0],
        mac[1],
        mac[2],
        mac[3],
        mac[4],
        mac[5]
    );
}

/// Tell the scheduler's exit path what a dying process's descriptors own.
///
/// One list for both machines, in the order the resources have to be released
/// in, because the registry runs hooks in registration order: record locks first
/// (they are keyed by `(device, inode)` and the inode is reached through a
/// descriptor), then the state keyed by the open file description - the socket,
/// the inotify watch, the evdev reader position, and the uinput device a program
/// made for itself. Each hook runs before the batch is dropped, while the
/// reference counts still say which description is really the last one.
///
/// The socket hook is the one whose absence has a measurement on the *second*
/// machine, and it is why this list is a shared step rather than a machine's
/// courtesy: with the stack live and the hook unregistered, `t-tcp`'s bind of
/// 34567 answered `EADDRINUSE` on a machine that had just booted, because a
/// socket a dying process left in the stack's set keeps its local port reserved
/// for ever (`NOTES.md` §13.4). A machine whose adapter never probed still has
/// `AF_UNIX` and `AF_VSOCK` sockets, so the hook belongs to the descriptor and
/// not to the device.
///
/// The `FD_CLOEXEC` registry is the `execve` counterpart, and it is deliberately
/// shorter: only the two whose reader position is keyed by an address the fresh
/// image reuses - the evdev node and the uinput device - are told when the
/// process *lives on*, while locks, the socket and the inotify watch have their
/// own close-time handling and stay exit-only. Same hooks, registered into the
/// second list, so `sched` never names `drivers` for the cloexec pass.
///
/// The two input hooks are gated on the capability that describes them
/// (`mpos_input_registry`: "this machine has an evdev registry - and therefore
/// somewhere for a created uinput device to land"), rather than on an
/// architecture, so a port that grows the input stack gets them by declaring the
/// capability and nothing here moves. The other four are every machine's: locks,
/// watch state, the card's DRM master and the socket are each keyed by the open
/// file description, and the socket hook's absence has the measurement above.
pub fn register_exit_hooks() {
    sched::exit::register(mpos::vfs::locks::release_on_process_exit);
    sched::exit::register(mpos::net::socket::close_sockets_at_exit);
    sched::exit::register(mpos::vfs::inotify::close_at_exit);
    sched::exit::register(mpos::vfs::fanotify::close_at_exit);
    // The card's per-description state - the master, the client-capability set,
    // the framebuffers - is released by the `close(2)` hook, which a process
    // that simply returns never runs. Without this the DRM state outlives the
    // process that made it, and a later description handed the same `ofd`
    // address inherits it (`drivers::drm::close_at_exit` says so in full).
    sched::exit::register(mpos::drivers::drm::close_at_exit);
    #[cfg(mpos_input_registry)]
    {
        sched::exit::register(mpos::drivers::virtio::input::close_at_exit);
        sched::exit::register(mpos::drivers::uinput::close_at_exit);
        sched::exit::register_cloexec(mpos::drivers::virtio::input::close_at_exit);
        sched::exit::register_cloexec(mpos::drivers::uinput::close_at_exit);
    }
}

/// Load `/init` and put it on pid 1.
///
/// The path is read through the VFS, so it is whatever `/` resolves to when this
/// is called: the bootstrap ramfs on a machine that unpacks, the disk on a
/// machine that has switched root. What the two machines agree on - and what
/// this asserts rather than trusts - is that the first program the scheduler
/// starts *is* pid 1. A boot that put the machine's init anywhere else has not
/// handed the machine over, and the failure belongs here rather than as a
/// subtle wrongness discovered by the first `getpid` a program makes.
///
/// Returns the pid (always [`sched::INIT_PID`]) so the caller can wait on it -
/// which is where the caller's own policy starts, because what "init is up"
/// means is the machine's answer: x86_64's init forks a shell and the boot waits
/// for a child to exist, aarch64's runs a program that exits and the boot waits
/// for it to leave.
pub fn hand_to_init() -> sched::TaskId {
    let image = vfs::read_file("/init").expect("the root carries /init");
    let argv = vec![String::from("/init")];
    let pid = sched::spawn_init(&image, &argv, &[]).expect("the init image loaded");
    assert_eq!(pid, sched::INIT_PID, "the first process must be pid 1");
    pid
}
