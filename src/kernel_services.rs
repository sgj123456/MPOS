//! The one implementation of the machine layer's hook table.
//!
//! `hal::kernel` is the seam's other direction. `arch/**` has to ask the kernel
//! whether a faulting page is one to populate, where a `svc` goes, what a line of
//! console input means, and it asks through a trait *this* crate implements - so
//! the machine layer never names `sched`, `syscall` or `mm` (`NOTES.md` §14.2).
//!
//! The table is **one** table. It used to be written twice, once in each
//! machine's boot wiring (`src/board/<arch>.rs`, then `src/main/<arch>.rs`), and
//! that duplication is what made it look
//! machine-shaped: the two impls were the same twenty-four methods with the same
//! bodies, and the only difference between them - `device_not_available` - is not
//! an architecture but a *capability*. `mpos_fpu_trap` is the capability that
//! gates the `#NM` trap, and the trait already gates the method on it, so the
//! machine that faults on the first floating-point instruction fills it in and
//! the machine that saves floating point eagerly never sees it - from one impl.
//! A machine that needs a different answer here is a machine with a different
//! *kernel*, which is the thing this seam exists to say is impossible.
//!
//! Registered by the kernel's entry (`src/main.rs::_start`) before anything that
//! can take a trap is armed on either machine: before the IDT is loaded on
//! x86_64, before the vector table on aarch64.

use crate::hal::kernel::{self, FaultKind, Kernel, MemoryStartup};
use crate::{boot, console, drivers, mm, net, sched, syscall, vfs};

/// The boot self-tests for the trap reporter's words.
///
/// A child of this module so a case can read the table directly, and behind the
/// gate every suite is behind (`--features selftest`, which only
/// `cargo xtask test` builds) - `src/board/kunit.rs` lists it with the others.
#[cfg(all(target_os = "none", feature = "selftest"))]
pub mod kunit;

/// The kernel this boot is running.
struct Services;

impl Kernel for Services {
    fn started(&self) -> bool {
        sched::started()
    }

    fn current(&self) -> usize {
        sched::current().0
    }

    fn current_comm(&self) -> [u8; 16] {
        sched::current_comm_bytes()
    }

    fn wake_core_slot(&self, slot: usize) -> bool {
        crate::smp::id_of(slot).is_some_and(crate::hal::wake_core)
    }

    fn slot_of_core(&self, id: u32) -> Option<usize> {
        crate::smp::slot_of(id)
    }

    fn tlb_shootdown(&self, mask: u64) {
        // A posted job, not an immediate `wake_core`: the far side must run the
        // flush *in its own context*, and a core that is in user mode has to
        // take an interrupt to do it at all. `src/board/flow.rs` proved the
        // machinery (job, flush, ledger) on four cores before this door used it.
        crate::smp::request_shootdown(mask);
        // Waiting is only safe where no table lock is held and this context may
        // park; everywhere else the mask is left for the outermost release.
        if crate::sched::table_borrowed()
            || !crate::sched::started()
            || !crate::hal::interrupts_enabled()
        {
            crate::smp::defer_shootdown(mask);
            return;
        }
        let deadline = crate::hal::since_boot_nanos() + 10_000_000;
        let _ = crate::sched::block_until_nanos(|| crate::smp::shootdowns_settled(mask), deadline);
    }

    fn service_pending_flush(&self) {
        // A flush this core owes; the flag is per core and the work is one
        // machine instruction, so this is called from the scheduler's turn and
        // the system call's tail rather than from an interrupt handler.
        crate::smp::service_pending_flush();
    }

    fn settle_deferred_tlb_shootdowns(&self) {
        let mask = crate::smp::take_deferred_shootdown();
        if mask == 0 {
            return;
        }
        if !crate::sched::started() || !crate::hal::interrupts_enabled() {
            crate::smp::defer_shootdown(mask);
            return;
        }
        let deadline = crate::hal::since_boot_nanos() + 10_000_000;
        let _ = crate::sched::block_until_nanos(|| crate::smp::shootdowns_settled(mask), deadline);
    }

    fn log_line(&self, args: core::fmt::Arguments<'_>) {
        // A `Vec` because the ring takes slices: the line is formatted once,
        // then filed. This runs on the fault path, where the allocator is the
        // one thing that can still answer - a fault handler that could not
        // allocate would have to print nothing at all.
        use core::fmt::Write as _;
        let mut line = alloc::string::String::new();
        let _ = line.write_fmt(args);
        console::log_bytes(line.as_bytes());
    }

    fn report_user_fault(&self, addr: usize, ip: usize, sp: usize, error: usize) {
        // **A report is bounded per site**, because its volume is steerable by a
        // userspace loop and nothing here may be. A handler that cannot repair its
        // page re-executes the faulting instruction, faulting for ever - Linux lets
        // that happen (the loop is the program's bug) and so does this kernel, but
        // Linux does not file an allocating log line per fault and this kernel did:
        // measured, one such loop wrote 439980 lines and used a boot's whole budget
        // (`docs/notes/07-chromium-analysis.md` §4ae). The cap and its reasoning are
        // in [`crate::sched::signal::FaultRepeats`]; the state is one site at a
        // time, under the usual lock-free-of-a-spin shape.
        static REPEATS: crate::sync::spin::RefLock<crate::sched::signal::FaultRepeats> =
            crate::sync::spin::RefLock::new(crate::sched::signal::FaultRepeats::new());
        let (comm, tid) = fault_identity();
        let repeat =
            crate::sync::irq::with(|cs| REPEATS.borrow(cs).borrow_mut().note(tid as usize, ip));
        match repeat {
            crate::sched::signal::Repeat::Report => {}
            crate::sched::signal::Repeat::Suppress => return,
            crate::sched::signal::Repeat::ReportAfter(held) => {
                // Said before the report that follows it, so a reader sees the count
                // and the change of site together. Filed as well as printed: the log
                // ring is where a program's faults are read from, and a suppression
                // count that only reached the wire would leave `/dev/kmsg` readers
                // believing the site faulted once.
                let counted = alloc::format!(
                    "{comm}[{tid}]: the same fault at {ip:016x} went unreported {held} more time(s)\n"
                );
                self.log_line(format_args!("{counted}"));
                console::print_args(format_args!("{counted}"));
            }
        }
        // Linux's `show_signal_msg`, in its measured shape
        // (`docs/notes/` §6.73): the program first, the thread in brackets,
        // then `at`/`ip`/`sp` in hex and `error` as the machine's fault word.
        //
        // The `in <module>[<offset>,<base>+<len>]` clause is Linux's own way of
        // saying *which* file the faulting instruction came from, and it names
        // the module holding the *ip* - not the one holding the faulting
        // address, which is usually a different mapping and, when the address
        // is a wild pointer, no mapping at all. A fault whose ip sits in an
        // anonymous executable page gets no clause on Linux either, so an
        // unmapped ip is the same absence rather than a second format.
        let line = match sched::mapping_span_at(ip) {
            Some((name, start, end)) => alloc::format!(
                "{comm}[{tid}]: segfault at {addr:x} ip {ip:016x} sp {sp:016x} error {error:x} \
                 in {name}[{:x},{start:x}+{:x}]",
                ip.wrapping_sub(start),
                end.saturating_sub(start)
            ),
            None => alloc::format!(
                "{comm}[{tid}]: segfault at {addr:x} ip {ip:016x} sp {sp:016x} error {error:x}"
            ),
        };
        // The newline is part of the *ring* line, not decoration: the ring
        // is a byte stream, and a line filed without it is glued to whatever
        // the next writer files - which is how a `traps:` line came to carry
        // a `segfault` line\'s address (`docs/notes/` §6.73).
        self.log_line(format_args!("{line}\n"));
        console::print_args(format_args!("{line}\n"));
    }

    fn report_user_trap(&self, vector: u8, ip: usize, sp: usize, error: usize) {
        // The `traps:` shape, which carries no `at <address>` because the
        // machine did not name one: a ring-3 `hlt` or a `#UD` is a trap the
        // process took, not an address it touched. Printing a borrowed address
        // beside it would report a page that had nothing to do with the fault.
        //
        // The fault's **name comes from the vector**, which is the machine's
        // own word for what happened and the only thing the trap frame carries
        // that identifies it ([`trap_name`]). This line said "general
        // protection fault" for every trap until 2026-11-14 - six vectors share
        // this door (`#DE`, `#UD`, `#SS`, `#NP`, `#AC`, `#GP`) and the first of
        // them to reach it was usually `#UD`, musl's `a_crash` after it has
        // found the heap corrupted. A line that names the wrong trap is worse
        // than no line: it sent two separate diagnoses of a chromium fault
        // looking for a protection fault that was never raised
        // (`docs/notes/` §6.158).
        let (comm, tid) = fault_identity();
        let trap = trap_name(vector);
        // **Which module raised it**, in the same clause `segfault` uses. Added
        // 2026-11-17 because the chromium `#BP` investigation could not answer
        // it from outside: an exec image is pre-populated private anonymous
        // memory here, so `/proc/<pid>/maps` prints file offset 0 for every
        // segment and a reader cannot recover the instruction's offset into the
        // file from the mapping. The kernel can - it is the one that laid the
        // image - and the offset it prints is the one a disassembler needs.
        let line = match sched::mapping_span_at(ip) {
            Some((module, start, end)) => alloc::format!(
                "traps: {comm}[{tid}] {trap} ip:{ip:x} sp:{sp:x} error:{error:x} \
                 in {module}[{:x},{start:x}+{:x}]",
                ip.wrapping_sub(start),
                end.saturating_sub(start)
            ),
            None => {
                alloc::format!("traps: {comm}[{tid}] {trap} ip:{ip:x} sp:{sp:x} error:{error:x}")
            }
        };
        // The newline is part of the *ring* line, not decoration: the ring
        // is a byte stream, and a line filed without it is glued to whatever
        // the next writer files - which is how a `traps:` line came to carry
        // a `segfault` line\'s address (`docs/notes/` §6.73).
        self.log_line(format_args!("{line}\n"));
        console::print_args(format_args!("{line}\n"));
    }

    fn signal_for_kind(&self, kind: FaultKind) -> u8 {
        // The vocabulary owns the table, not this impl: the numbers are ABI
        // facts a host unit test pins, and the machine only asks the seam after
        // reading its own word into a kind (`docs/notes/` §6.165).
        sched::signal::signal_for_kind(kind)
    }

    fn trap_name(&self, vector: u8) -> &'static str {
        // The table is [`trap_name`]'s - the same one `traps:` lines are named
        // from - so a ring-0 panic and a ring-3 report cannot disagree about
        // what vector 6 is called.
        trap_name(vector)
    }

    fn fault_kind_of_vector(&self, vector: u8) -> FaultKind {
        // One reading of a vector, in the vocabulary's module: the signals, the
        // `si_code`s and this classification are one table, and a machine that
        // grew its own copy would be the second table this seam exists to
        // prevent (`docs/notes/` §6.165).
        sched::signal::fault_kind_of_vector(vector)
    }

    fn send_fault_signal(&self, kind: FaultKind, addr: usize, rip: usize) -> u8 {
        // One table, one record, one door. `send_signal` would queue a
        // SI_USER record with a pid at `si_addr`'s offset; the fault's own
        // `si_code`/`si_addr` are the payload a handler is given, and the
        // vocabulary keeps the measured map host-testable.
        //
        // A page fault's code is the **mapping's** answer, not the page-table
        // error word's (`docs/notes/` §6.162): Linux says `SEGV_ACCERR` when a
        // mapping describes the address and refused the access, and
        // `SEGV_MAPERR` only when nothing describes it. The CPU's `P` bit
        // answers a different question - a `PROT_NONE` page has no present
        // entry, so that reading called Linux's most common self-repair case
        // "nothing to repair". Asking needs a task, and a fault path cannot
        // assume one: the boot's own EL0 check takes faults with no tenant
        // behind it (`in_task`, `docs/notes/` §2.13), and there the answer is
        // "no mapping describes it" because no space does either.
        //
        // The kind, not a vector, says when to ask: on aarch64 the machine has
        // no vector at all and names the class from its `ESR_EL1` code, and
        // both machines must reach this one question (`docs/notes/` §6.165).
        let mapped =
            kind == FaultKind::Page && sched::in_task() && sched::vma_prot_at(addr).is_some();
        let (sig, info) = sched::signal::fault_record(kind, addr, rip, mapped);
        sched::send_signal_info(sched::current(), sig, info);
        sig
    }

    fn current_stack_range(&self) -> Option<(usize, usize)> {
        sched::current_stack_range()
    }

    fn resolve_cow_fault(&self, virt: usize) -> bool {
        sched::resolve_cow_fault(virt)
    }

    fn vma_prot_at(&self, virt: usize) -> Option<mpos_vm::MapFlags> {
        sched::vma_prot_at(virt)
    }

    fn vma_kind_at(&self, virt: usize) -> Option<&'static str> {
        sched::vma_kind_at(virt)
    }

    fn mapping_name_at(&self, addr: usize) -> Option<alloc::string::String> {
        sched::mapping_name_at(addr)
    }

    fn resolve_anon_fault(&self, virt: usize, write: bool) -> crate::hal::kernel::FaultAnswer {
        sched::resolve_anon_fault(virt, write)
    }

    fn resolve_stack_growth(&self, addr: usize) -> bool {
        sched::resolve_stack_growth(addr)
    }

    fn kernel_lazy_accessible(&self, virt: usize, write: bool) -> bool {
        sched::kernel_lazy_accessible(virt, write)
    }

    fn send_signal(&self, sig: u8) -> bool {
        sched::send_signal(sched::current(), sig)
    }

    fn disposition_is_default(&self, sig: u8) -> bool {
        sched::current_disposition(sig).is_default()
    }

    fn exit(&self, code: isize) -> ! {
        sched::exit(code)
    }

    fn die_of_fatal_signal(&self, sig: u8) -> ! {
        sched::die_of_fatal_signal(sig)
    }

    fn out_of_memory(&self) -> ! {
        sched::out_of_memory()
    }

    fn allocation_failed(&self, size: usize, align: usize) -> ! {
        // **One** line, built without the allocator, because the allocator is
        // what just failed (`docs/notes/` §8.0.5). `note_exhausted` in
        // `mm::heap` may already have spoken about the heap's own refusal; this
        // says the thing the caller cannot be told - Rust's allocator contract
        // has no channel for "no", so the machine has to do something, and what
        // it does is stop and say so.
        let mut line = [0u8; 128];
        let n = mm::allocation_failed_line(size, align, &mut line);
        console::write_bytes(&line[..n]);

        // **Why this does not try to end a process**, which is the first thing
        // anyone asks of an out-of-memory handler here:
        //
        // The handler runs at whatever depth the failing allocation was made -
        // inside a `with_table` borrow, inside a filesystem's own borrow, inside
        // the scheduler, inside an interrupt that took a lock a preempted task
        // holds. Ending a task needs the task table, and `schedule` refuses to
        // switch inside a live `&mut Table` *by design* (`docs/notes/` §6.181,
        // the fault that resolved its own page inside a borrow) - so the kill
        // shape would turn this death into a second, different panic on a table
        // that is already borrowed, or into a deadline the machine cannot meet.
        //
        // The shape that *does* kill a process is right next door and is not
        // this one: a fault the machine cannot get a frame for reaches
        // `out_of_memory` from the fault path, where the context is known and
        // the address space about to be released is what pays for the exit
        // (§8.0.1). This handler cannot know that context, so it does the one
        // thing that is always safe: say what failed, and stop.
        //
        // The real fix for the gap this leaves is not in this function. It is
        // making the user-facing growth paths answer `ENOMEM` instead of asking
        // the infallible allocator - fallible collections end to end, which
        // §8.0.5 names as the remainder.
        crate::hal::halt()
    }

    fn signal_death(&self, comm: &[u8], tid: usize, tgid: usize, sig: u8) {
        let mut buffer = [0u8; 128];
        let len = crate::sched::signal::died_of_signal_line(comm, tid, tgid, sig, &mut buffer);
        crate::console::write_bytes(&buffer[..len]);
    }

    fn preempt(&self) {
        sched::preempt()
    }

    fn preempt_at(&self, ip: usize) {
        sched::preempt_at(ip)
    }

    fn charge_cpu(&self, in_user: bool) {
        sched::charge_cpu(in_user)
    }

    fn note_irq_enter(&self) {
        crate::sched::irqctx::enter()
    }

    fn note_irq_exit(&self) {
        crate::sched::irqctx::leave()
    }

    fn note_syscall_enter(&self) {
        sched::latency::note_syscall_enter();
        // Beside the span, not inside it: the span is a pair of clock readings
        // and says nothing until the call returns, so a gate that never returns
        // leaves the instrument looking at a quiet machine. This word is what a
        // hang reads (which core, which task, which call, how long ago), and it
        // takes no lock - `docs/notes/` §15.54's four-core stop had no reading
        // of this shape and could not be attributed.
        sched::latency::note_gate_entered(
            crate::percpu::here()
                .id
                .load(core::sync::atomic::Ordering::Relaxed) as usize,
            sched::current().0 as u32,
            sched::last_syscall(sched::current().0),
        )
    }

    fn note_syscall_exit(&self) {
        sched::latency::note_syscall_exit()
    }

    fn tracing_self(&self) -> bool {
        sched::has_tracer(sched::current())
    }

    fn fault_stop(&self, frame: *mut (), sig: u8) -> bool {
        // The same conversion `step_trap` makes: the machine's `TrapRegs` is not
        // the ABI register file, and the door that knows the difference is the
        // one the signal path already uses.
        let mut regs = [0u64; crate::hal::ABI_REG_COUNT];
        // SAFETY: `frame` is the block the stub pushed; `regs` is the
        // `ABI_REG_COUNT`-word file the door writes.
        if !unsafe { crate::hal::capture_trap_regs(frame, 0, &mut regs) } {
            return false;
        }
        if sched::fault_stop(&mut regs, sig) {
            // SAFETY: the same block, still the live trap frame.
            unsafe { crate::hal::restore_trap_regs(frame, &regs) };
            return true;
        }
        false
    }

    fn step_trap(&self, frame: *mut ()) -> bool {
        // The machine's `TrapRegs` block is **not** the ABI register file: its
        // word 15 is `rip` where `uregs` keeps `orig_rax`, and it has no
        // `origs` at all. So the conversion is the machine's own door rather
        // than a cast, exactly as the signal path does it.
        let mut regs = [0u64; crate::hal::ABI_REG_COUNT];
        // SAFETY: `frame` is the block the stub pushed, and `out` is the
        // `ABI_REG_COUNT`-word file the door writes.
        if !unsafe { crate::hal::capture_trap_regs(frame, 0, &mut regs) } {
            return false;
        }
        if sched::step_trap(&mut regs) {
            // The stop rewrites the registers the task resumes with, so the
            // block the trap frame carries is the one to put them back into.
            // SAFETY: the same block, still the live trap frame.
            unsafe { crate::hal::restore_trap_regs(frame, &regs) };
            return true;
        }
        false
    }

    fn sync_debug_regs(&self) {
        sched::sync_debug_regs();
    }

    fn debug_trap(&self, regs: *mut ()) -> bool {
        // The machine's trap block is not the ABI register file, so the same
        // conversion `step_trap` uses carries the instruction pointer into the
        // stop - and that pointer is this stop's `si_addr`, the measured shape
        // of Linux's `TRAP_HWBKPT` record (the dr2.c probe).
        // The machine names the instruction the trap came from: the ABI's
        // register file has the same word, but asking the machine keeps this
        // layer from spelling a register index (which the module graph forbids
        // the scheduler, and which is the machine's to know anyway).
        let ip = unsafe { crate::hal::trap_ip(regs) };
        let mut file = [0u64; crate::hal::ABI_REG_COUNT];
        // SAFETY: `regs` is the block the stub pushed, and `file` is the
        // `ABI_REG_COUNT`-word register file the door writes.
        if !unsafe { crate::hal::capture_trap_regs(regs, 0, &mut file) } {
            return false;
        }
        let answered = sched::hw_breakpoint_trap(&mut file, ip);
        // SAFETY: as above, in the other direction and with the same block.
        unsafe { crate::hal::restore_trap_regs(regs, &file) };
        answered
    }

    #[cfg(mpos_signal_frame)]
    fn deliver_at_trap(&self, frame: *mut ()) -> bool {
        // Through the syscall layer rather than straight to the scheduler: what
        // a delivery *does* - which signal, which stack, which mask, how the
        // frame is written - is that layer's policy, and it is one function
        // shared with the syscall-exit door so the two cannot drift. The
        // scheduler's part (the table walk that takes a pending signal, and the
        // block mask it installs) is reached from there, which is the direction
        // that edge already runs.
        syscall::linux::deliver_at_trap(frame)
    }

    /// The register buffer the last trap delivery captured. See
    /// [`Kernel::trap_delivery`]: a diagnostic for the ring-0 `#PF` report,
    /// written by `deliver_at_trap` on every ring-3 tick.
    fn trap_delivery(&self) -> Option<(usize, usize, usize)> {
        sched::delivery::last()
    }

    /// The console service, which is where a `println!` on this kernel already
    /// lands - so a machine's fault report reads the same as any other line, and
    /// reaches whichever console the boot has pointed at.
    fn print_line(&self, args: core::fmt::Arguments<'_>) {
        console::print_args(args);
        let text = alloc::fmt::format(args);
        // The machine's own report, on request: `echo state > /proc/sysrq-trigger`
        // (and the console mux's `^A s`, which is what a person watching a
        // stall has). Nothing else in this kernel can say which core is still
        // running, and a stop with no panic and no fault - the four-core sweep
        // that ended after 244 programs with `RUN` as its last line - has no
        // other way to be read (`docs/notes/` §15.54). Trimmed rather than
        // matched exactly, because the console's own paths add a newline and
        // the file's writer may too.
        let name = text.trim();
        if name == "state" || name == "t" {
            crate::hal::kernel::print_line(format_args!("{}", sched::machine_state()));
        }
    }

    fn force_serial(&self) {
        console::force_serial()
    }

    fn planted_trap_ip(&self) -> usize {
        sched::delivery::planted_ip()
    }

    fn planted_trap_sp(&self) -> usize {
        sched::delivery::planted_sp()
    }

    fn route_console_input(&self, byte: u8) {
        vfs::vcmux::route_input(byte)
    }

    fn service_network(&self) {
        net::irq_service()
    }

    fn service_blk(&self) {
        // The machine's own completion path: an MSI controller's single mailbox
        // (the first machine's PCI device), or the per-device line table the
        // MMIO transport registers against (the second machine's windows).
        #[cfg(mpos_msi)]
        drivers::virtio::blk_irq::complete_irq();
        #[cfg(not(mpos_msi))]
        drivers::virtio::mmio::complete_irq();
    }

    fn service_ps2(&self) {
        // The i8042's keyboard line, on the machine whose board has the
        // controller pair; the module is compiled out where there is none.
        #[cfg(target_arch = "x86_64")]
        drivers::ps2::service_irq();
    }

    fn set_cmdline(&self, cmdline: &'static str) {
        boot::set_cmdline(cmdline)
    }

    unsafe fn boot_info(&self, handoff: *const mpos_bootinfo::Handoff) -> mpos_bootinfo::BootInfo {
        // SAFETY: the caller's contract, passed through unchanged.
        unsafe { boot::handoff::collect(handoff) }
    }

    unsafe fn start_memory(&self, info: &mpos_bootinfo::BootInfo) -> MemoryStartup {
        // SAFETY: the caller's contract, passed through unchanged.
        let stats = unsafe { mm::init(info) };
        MemoryStartup {
            zones: stats.zones,
            total: stats.total,
        }
    }

    fn alloc_frames(&self, order: usize) -> Option<usize> {
        mm::alloc_frames(order)
    }

    fn free_frames(&self, phys: usize, order: usize) {
        mm::free_frames(phys, order)
    }

    fn frames_free(&self) -> usize {
        mm::frame_stats().free
    }

    fn wake(&self, task: usize) {
        // The scheduler answers whether the task was actually parked; the hook
        // table's contract is "make it runnable", and the one caller - the
        // console's transmit ring - has nothing to do with the answer. Dropped
        // here rather than widened into the trait, which would be a scheduler
        // fact leaking through a seam that exists to hide them.
        let _ = sched::wake(sched::TaskId(task));
    }

    /// The `#NM` trap, on a machine that has one: the FPU is left trapped and
    /// faults on the first floating-point instruction, so the handler has to be
    /// able to hand it over. Gated on `mpos_fpu_trap` like the hook itself - the
    /// machine that has no such trap declares no such capability, so the method
    /// does not exist for it rather than being a stub it must fake
    /// (`NOTES.md` §14.2).
    #[cfg(mpos_fpu_trap)]
    fn device_not_available(&self) {
        sched::device_not_available()
    }

    unsafe fn dispatch_syscall(
        &self,
        nr: u64,
        args: [usize; 6],
        from_user: bool,
        frame: *mut (),
    ) -> isize {
        // SAFETY: the caller's contract, passed through unchanged: `frame` is
        // null or the gate's own frame for the calling task.
        unsafe { syscall::linux_dispatch(nr, args, from_user, frame) }
    }
}

/// What a trap vector **is**, as a word for the report line.
///
/// The IDT names its entries by number, and the number is the only fact about a
/// trap the frame preserves - `#DE` and `#GP` and `#UD` all arrive with the same
/// shape (an `InterruptStackFrame`, an error code that is often zero), so the
/// name has to come from the vector the machine dispatched through. Six of them
/// share one reporting door on x86_64, and the door said "general protection
/// fault" for all six until 2026-11-14: a chromium crash that was really an
/// `#UD` in musl's `a_crash` (`0f 0b` after the heap was found corrupted, the
/// instruction *after* the `ud2`) was reported as a protection fault, and two
/// separate readings of that log went looking for the wrong fault
/// (`docs/notes/` §6.158).
///
/// The words are this kernel's own, not Linux's: Linux prints a `traps:` line
/// whose wording per vector could not be measured on the machine that made this
/// change (its kernel log is unreadable without `CAP_SYSLOG`,
/// the u.c probe), and a diagnostic that *claims* to be Linux's
/// while being recalled is the failure mode the report itself exists to avoid.
/// What a reader needs is which exception happened and where, and that is what
/// this states.
///
/// A vector with no row answers `"trap"`: an unknown vector is a machine state
/// this kernel's IDT does not install, so naming it is honest rather than
/// inventing a word for it - and it keeps the table total, because the reporter
/// must never be able to fail on the fault path.
pub fn trap_name(vector: u8) -> &'static str {
    match vector {
        // x86_64's vectors, in the IDT's numbering (`arch/src/arch/x86_64/idt.rs`).
        0 => "divide error",
        1 => "debug",
        3 => "breakpoint",
        4 => "overflow",
        5 => "bounds",
        6 => "invalid opcode",
        7 => "device not available",
        8 => "double fault",
        10 => "invalid TSS",
        11 => "segment not present",
        12 => "stack-segment fault",
        13 => "general protection fault",
        14 => "page fault",
        16 => "x87 floating-point exception",
        17 => "alignment check",
        18 => "machine check",
        19 => "SIMD floating-point exception",
        20 => "virtualization exception",
        21 => "control protection exception",
        _ => "trap",
    }
}

/// The program name and the thread id a fault report puts in front of its line.
///
/// The pair is Linux's `comm[tid]`, and both halves are already the kernel's own
/// answers: `current_comm_bytes` is what `PR_GET_NAME` and `/proc/<pid>/comm`
/// serve, and `current_pid_number` is the thread id `gettid(2)` answers - the
/// number of the *thread* that took the fault, not of its group, because a
/// thread is what dies.
///
/// The name is truncated at the first NUL (`comm` is 16 bytes, NUL-padded) and
/// anything that is not printable becomes `?`: a `comm` may hold any bytes a
/// program wrote with `PR_SET_NAME`, and a report that one of them could steer
/// A newline, an escape sequence - would corrupt the very line an operator is
/// reading.
fn fault_identity() -> (alloc::string::String, u32) {
    let raw = sched::current_comm_bytes();
    let mut name = alloc::string::String::new();
    for &b in raw.iter() {
        if b == 0 {
            break;
        }
        if (0x20..0x7f).contains(&b) {
            name.push(b as char);
        } else {
            name.push('?');
        }
    }
    if name.is_empty() {
        name.push('?');
    }
    (name, sched::current_pid_number())
}

/// The one value [`register`] hands over.
///
/// A `static` rather than a temporary because the hook table stores a
/// `&'static dyn Kernel`: the table outlives the entry function that registers
/// it, and the value it points at has to live exactly as long as the kernel.
static SERVICES: Services = Services;

/// Register the hook table, once, from the machine's entry.
pub fn register() {
    kernel::register(&SERVICES);
}
