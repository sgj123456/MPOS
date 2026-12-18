//! The exception vector table, and what each entry does.
//!
//! `VBAR_EL1` points at a 2 KiB-aligned table of sixteen entries, 128 bytes
//! each: four exception *kinds* (synchronous, IRQ, FIQ, SError) for each of
//! four sources (current EL on SP0, current EL on SPx, lower EL in AArch64,
//! lower EL in AArch32). The CPU picks the entry itself, so which one is taken
//! is a fact about where the exception came from rather than something the
//! handler decides - which is why the table has an entry for a case this kernel
//! cannot currently produce (lower EL) instead of leaving it empty.
//!
//! Each entry is a branch to a stub outside the table. The table's entries are
//! 128 bytes apart and an entry that saved registers inline would be one
//! register away from writing into its neighbour; keeping the stubs out of the
//! table is what makes that impossible rather than unlikely.
//!
//! What is saved. The two IRQ stubs differ here, and the difference is the
//! whole point of one of them. The *kernel's* IRQ stub saves `x0..x18`, `x29`
//! and `x30`: exactly the registers a Rust callee may clobber, so preserving
//! those preserves the interrupted kernel code's architecturally-visible state.
//! `x19..x28` are callee-saved and `irq` restores them itself, because the
//! interrupted code here is the kernel's own and a Rust callee does keep them.
//! It saves the 528-byte floating-point half too, for the reason the EL0 stubs
//! give below: an exception is not a call.
//!
//! The *EL0* IRQ stub instead saves the whole `UserFrame` - all thirty-one
//! integer registers, `SP_EL0`, `ELR_EL1`, `SPSR_EL1`, the original `x0`, and
//! the 528-byte floating-point half - the same layout the EL0 sync stub builds.
//! It has to: a trap from a program is the one trap a handled signal can be
//! delivered from, and delivering one means handing the frame to the ABI layer,
//! which needs every register the interrupted program was actually using.
//! Preserving `x19..x28` "in the handler" is not the same thing - that keeps
//! what the *handler* left, not what the program had - so those ten are stored
//! at trap time like the rest. That is what makes a trap frame on this machine
//! *be* a `UserFrame` rather than merely resemble one; the cost is ten `stp`
//! pairs, 80 bytes.
//!
//! `PC` and `PSTATE` are a different matter, and the difference is *not* the
//! call rule. The CPU does not put them on the interrupted stack: it writes them
//! to `ELR_EL1` and `SPSR_EL1`, two registers this core has one each of, and
//! `eret` is what reads them back. Taking an exception from EL1 does mask IRQs,
//! so nothing *nests* - but the clock is not the only thing that can change
//! them: `irq` ends in `preempt`, a switch to another task runs that task's own
//! traps (a `svc`, a fault, a timer tick of its own), and every one of those
//! overwrites both registers for the context it interrupted. So a preempted
//! kernel context that is resumed later `eret`s to whatever the last trap on this
//! core left behind - measured: into another task's task-trampoline, which then
//! called through a scratch register and took an instruction abort on a heap
//! address. Both IRQ stubs therefore save their resume state in their own frame
//! and write it back before their `eret`; the EL0 one needs three words
//! (`SP_EL0` included, because a trap from EL0 leaves the *program's* stack
//! pointer there), the kernel's needs two.
//!
//! `SPSR_EL1`'s condition flags travel with `PSTATE` and not separately: `eret`
//! restores the whole word, so saving the pair is the whole of it.
//!
//! What is saved *additionally* for a trap from EL0 - and why. The rule above
//! is the ABI's rule for a call, and it holds only for code that agreed to be
//! called. A program did not: it is interrupted wherever it stands, so an
//! interrupt or a system call that lands on it has to give back everything it
//! was using, the *caller-saved* registers included. The integer half is
//! already there - the sync stub saves all thirty-one - but the floating-point
//! half was not, and on this machine that is a real loss rather than a
//! tidiness: this kernel is built for `aarch64-unknown-none`, whose baseline
//! includes NEON, so LLVM keeps its own values in `q0..q31`. A program's SIMD
//! state was therefore destroyed by its own `svc`, and by every timer tick that
//! landed on it. Both EL0 stubs now carry the 528 bytes (`q0..q31`, `FPCR`,
//! `FPSR` - the same shape `mpos_context_switch` moves) in their own frame.
//! The kernel's entries pay for it too, and the sentence that said they need
//! not was wrong: an exception is **not** a call, so the interrupted kernel
//! code's `q0..q31` are live across it, and the handler's own Rust - `core`'s
//! formatting and `memcpy` included - uses them. Measured 2026-12-11: the
//! synthetic ELF's `[0x400000, 0x40]` header pair was loaded into `q0`, the
//! next timer tick clobbered it, and the test stored `[0xff, 0]` into its
//! image - `sched.refused_load_returns_frames` answered "the synthetic image
//! did not parse" until the EL1 stubs saved the half as well. They still pay
//! two words for the resume state, which is a different thing and is argued
//! where it is saved (`TRAP_EL1_IRQ_STATUS_OFFSET`).
//!
//! Saving it on the trap's own stack, rather than in the task's record, is what
//! makes it survive a blocking call: a task parked in `read` is switched out and
//! back while the trap is still open, and the context switch writes the *live*
//! registers (the kernel's scratch) into the record as it goes past.

use core::arch::global_asm;
use core::sync::atomic::{AtomicBool, AtomicU64, Ordering};

use core::fmt::Write;

use super::context::{self, UserFrame};
use super::{gic, halt, pl011, timer};

/// Interrupts this machine has taken since boot - the total `/proc/stat`'s
/// `intr` line prints.
///
/// One increment per taken IRQ at [`irq`]'s entry, the one door every GIC
/// INTID passes through on this machine (timer, virtual timer, block window,
/// console, SGIs). Exceptions are not interrupts and are not counted - Linux's
/// `intr` total is the sum of its per-IRQ counters. The per-source list behind
/// the total is a named gap (`docs/ROADMAP.md`, item 213): this port keeps one
/// total, not an INTID table.
static INTERRUPTS: AtomicU64 = AtomicU64::new(0);

/// The total [`irq`] has counted. See [`crate::hal::Cpu::interrupts_taken`].
pub(crate) fn interrupts_taken() -> u64 {
    INTERRUPTS.load(Ordering::Relaxed)
}

/// The `ESR_EL1` exception class for a `svc` taken from AArch64.
///
/// `ESR_EL1.EC`, the top six bits, and the only field whose meaning does not
/// depend on the class itself - which is why it is what a handler reads first.
const EC_SVC_FROM_AARCH64: u64 = 0x15;
/// `ESR_EL1.EC` for a Data Abort taken from a lower exception level (EL0), and an
/// Instruction (prefetch) Abort from EL0 - the two page faults a running program
/// takes. `WnR`, **bit 6** of a Data Abort's ISS, says which way the access went:
/// 1 is a write. (Bit 7 is RES0 there - AArch64's ESR does not put `WnR` where
/// AArch32's `DFSR` does, and reading bit 7 answers "read" for every fault this
/// kernel takes. Measured: the write fault that killed the aarch64 test sweep is
/// `ESR 0x9200004f` - `DFSC` `0xF`, a level-3 *permission* fault on a page the
/// tables call `r--u` and `is_cow_page` calls copy-on-write, so the access can
/// only have been a write, and bit 6 is set while bit 7 is clear.)
/// `ESR_EL1.EC` for a **software step** exception taken from EL0 - what
/// `PTRACE_SINGLESTEP` asks the debug unit for. AArch64's single step is two
/// bits and both must be set: the tracee's `SPSR_EL1.SS` (armed in its saved
/// `pstate`, [`crate::hal::Contexts::STEP_BIT`]) *and* `MDSCR_EL1.SS`, the debug
/// unit's own enable, which the EL0 return path in this file arms from that
/// same flag. With only the first set nothing happens at all - measured by
/// `t-single-step` on 2026-11-21: one stop (the `SIGSTOP` that armed the walk)
/// and then the tracee ran to `exit`.
///
/// The number is `0x32`, not the `0x36` this file first guessed: the step
/// exception then fell through the EL0 fault classifier, which reported the
/// stale `far` as the fault address (`user fault at 0xfeb962297000 (ESR
/// 0xcb000022, …)` - a read/write abort never wrote FAR because no abort
/// happened) and killed the program with a `SIGSEGV` per instruction instead of
/// pausing it for the tracer. ARM's encoding is `0x32` = software step at
/// EL0, `0x33` = at EL1, beside `0x34`/`0x35` watchpoints and `0x3C` `BRK`.
const EC_SOFTWARE_STEP: u64 = 0x32;
/// `ESR_EL1.EC` for a `BRK` executed at EL0 - AArch64's twin of x86_64's
/// `int3`, and the instruction every debugger plants. Linux's answer to it is
/// `SIGTRAP`: the tracer's stop when one planted it, the program's own signal
/// otherwise. This port had no arm for the class at all, so a planted `BRK`
/// fell into the EL0 fault classifier, which reported the *stale* `FAR_EL1`
/// (`segfault at fec9df9cd000 … ESR 0xf2000000`) and killed the program with a
/// `SIGSEGV` - measured by `t-ptrace-poketext`'s first aarch64 arm, where the
/// child died on the byte its tracer had just written.
const EC_BREAKPOINT: u64 = 0x3c;
/// `ESR_EL1.EC` for an instruction the core does not know (`UDF`, and any
/// encoding it refuses as undefined). Linux's arm64 port answers it
/// `SIGILL`/`ILL_ILLOPC` with `si_addr` the instruction itself; this port had
/// no arm, so the class fell into the generic EL0 fault door below and got
/// `SIGSEGV`/`SI_KERNEL` - the same mistake the `BRK` arm was written to fix,
/// one class over.
const EC_UNKNOWN_INSN: u64 = 0x00;
/// `ESR_EL1.EC` for an illegal execution state (a `PSTATE`/`SPSR` combination
/// the core refuses). Linux folds it into the same `SIGILL` row as an unknown
/// instruction; it is listed separately because the ESR class number is
/// different and a reader looking for `0x0e` should find it named.
const EC_ILLEGAL_STATE: u64 = 0x0e;
/// `ESR_EL1.EC` for an execution breakpoint (`DBGBCR` slot fired) taken from a
/// lower exception level - 0x30, with 0x31 its same-EL twin.
const EC_HW_BREAK_LOWER: u64 = 0x30;
/// A watchpoint (`DBGWCR` slot fired, `FAR_EL1` names the accessed address)
/// taken from a lower exception level; 0x35 is the same-EL twin.
const EC_WATCH_LOWER: u64 = 0x34;
const EC_DATA_ABORT_EL0: u64 = 0x24;
const EC_INSTR_ABORT_EL0: u64 = 0x20;
/// `ESR_EL1.EC` for a Data Abort taken *without* a change of exception level -
/// the kernel's own reference to a page that is not there. The kernel reaches
/// user memory through the same tables the program does, so a syscall filling a
/// caller's buffer takes this one, exactly as the program's own write would take
/// the EL0 class above. See [`sync`] for why it is resolvable rather than fatal.
const EC_DATA_ABORT_EL1: u64 = 0x25;
/// `ESR_EL1.EC` for a trapped `MRS`/`MSR`/system instruction executed at EL0 -
/// Linux's "MSR/MRS (AArch64)".
///
/// This machine's `SCTLR_EL1` leaves `UCT` (which gates an EL0 read of
/// `CTR_EL0`) clear, and that is Linux's own setting rather than an oversight:
/// `paging::SCTLR_ENABLE` ORs only `M|C|I` onto the register the firmware left,
/// exactly as Linux's `__cpu_setup` writes its own set and nothing else, so the
/// access *traps* - and the trap is what lets the kernel answer with the value
/// the system as a whole agrees on rather than the one this CPU happens to
/// carry. `arch/arm64/kernel/traps.c` answers this class from a table of traps
/// it handles (`ctr_read_handler`, `user_cache_maint_handler`, the counter and
/// `CPUID` reads) and refuses everything else with `SIGILL`; [`el0_sys`] is that
/// table's first row here.
///
/// Measured, and the whole reason this class is handled at all: the aarch64
/// machine's weston boot died during its `llvmpipe` startup with
/// `user fault ... ESR 0x6232c061`. That ESR is `EC 0x18` with `ISS 0x32c061`: a
/// *read* (`ISS` bit 0) of `op0=3, op1=3, CRn=0, CRm=0, op2=1` - `CTR_EL0` -
/// into `Rt = x3`, i.e. `mrs x3, ctr_el0`, which is what a compiler emits as the
/// first instruction of a code flush (the builtin the C libraries spell
/// `__clear_cache`) because a flush has to know the line sizes before it can
/// stride by them.
const EC_SYS64: u64 = 0x18;

/// `exit_group`'s number on this machine, which is not the number the x86_64
/// table gives it (231, against 94 here).
///
/// Spelled out rather than taken from `crate::syscall::linux::nr` because that
/// table *is* x86_64's - the ABI's numbers are per-machine and this machine's
/// do not exist yet. It is the one call this stage's gate answers, and it
/// answers it because a program that has finished has to be able to say so.
const NR_EXIT_GROUP: u64 = 94;

/// Where the interrupted floating-point/SIMD state sits inside the EL0 *sync*
/// frame: immediately after the [`UserFrame`] the gate is handed, so the
/// register offsets `context.rs` asserts - and every reader of a `UserFrame` -
/// are unchanged by it being there.
///
/// The stubs below spell these numbers as assembly literals, which an assembler
/// cannot check against a Rust layout, so the check is here (the same shape as
/// `UserFrame`'s own offset asserts): the failure mode is a program's registers
/// read from the middle of a saved `q` register, which reads as a corrupt
/// syscall argument rather than as a layout bug.
pub const TRAP_FPU_OFFSET: usize = size_of::<UserFrame>();

/// The bytes one floating-point save moves: thirty-two 16-byte `q` registers,
/// then `FPCR` and `FPSR`, in the order `context.rs`'s `FpuState` holds them.
pub const TRAP_FPU_BYTES: usize = 528;

/// The interrupted call's first argument, kept beside the `UserFrame` because
/// the frame's own `x0` slot stops holding it the moment the gate writes the
/// call's *result* there.
///
/// This is Linux's `orig_x0`, and it sits in the same place relative to
/// `user_pt_regs`: `struct pt_regs` on arm64 is the ABI's register file followed
/// by the words the kernel needs and the program must not see, and this is one
/// of them. What needs it is `SA_RESTART`: a rewound call re-executes the `svc`
/// with the registers the frame saved, and the first of those is an argument
/// rather than the result the call already produced.
pub const TRAP_ORIG_X0_OFFSET: usize = TRAP_FPU_OFFSET + TRAP_FPU_BYTES;

/// The EL0 sync frame: the `UserFrame`, the floating-point state, and the
/// interrupted call's first argument.
pub const TRAP_FRAME_BYTES: usize = TRAP_ORIG_X0_OFFSET + 16;

// The EL0 *interrupt* stub has no constants of its own any more, and that is
// the point of this note: it used to build a frame of its own shape - 176 bytes
// of the registers a Rust callee may clobber, then the floating-point half, then
// the three resume words - and the difference between it and the sync stub was
// exactly the registers nobody had asked it for. `x19..x28` were missing, which
// was sound while an interrupt could only *return* to the program it
// interrupted, because `irq` preserves the callee-saved set across its own call:
// what the stub restores is what the handler left, not what the program had.
// Handing a trap frame to the ABI layer is what asks the question the old shape
// could not answer - a signal frame has to carry the program's own registers -
// so the EL0 IRQ stub now saves the same `UserFrame` the sync stub does, at the
// same offsets, and the two frames are one layout. `TRAP_FRAME_BYTES` below
// serves both, and the assert block pins that they still agree.

/// Where the *kernel's* interrupt stub keeps the resume state of the context it
/// interrupted: `ELR_EL1` then `SPSR_EL1`, after the 176 bytes it saves.
///
/// The EL0 stub above needs its three words because a program's registers are
/// not the only thing a trap from EL0 leaves in system registers; this one needs
/// its two for a reason that has nothing to do with a program at all. An
/// exception from EL1 does not put the interrupted `PC` and `PSTATE` on the
/// interrupted stack - the CPU writes them to `ELR_EL1`/`SPSR_EL1`, which are
/// *one set per core* - and this handler can be preempted: `irq` ends in
/// `preempt`, and a switch to another task runs that task's own traps, each of
/// which overwrites both registers. The `eret` at the end of the `bl irq` below
/// is what reads them back, so what it returns *to* is whatever the last trap on
/// this core happened to leave there. Measured: a task the clock preempted in
/// `check_serial_tx` resumed into the task trampoline (whose `ELR_EL1` another
/// task's own dispatch had recorded), executed its `blr x20` with that task's
/// scratch registers, and took an instruction abort at a direct-mapped heap
/// address - `EC 0x21`, `ELR_EL1 == FAR_EL1 == 0xffff800043e4f000`.
///
/// Saving them here is the whole fix, and it is deliberately the same shape as
/// the EL0 stub's: the resume state belongs to the interrupted context, and the
/// only storage whose lifetime is tied to it is its own stack.
pub const TRAP_EL1_IRQ_STATUS_OFFSET: usize = 176;

/// Where the kernel's own trap frame keeps the floating-point half. The integer
/// half ends at 176 and the resume-state pair at 192; the 528 bytes after that
/// are `q0..q31`, `FPCR` and `FPSR`, in the same order the EL0 stubs use.
pub const TRAP_EL1_FPU_OFFSET: usize = 192;

/// The kernel's interrupt frame: the 176 bytes of saved registers, the two
/// resume-state words, and the 528-byte floating-point half.
pub const TRAP_EL1_IRQ_FRAME_BYTES: usize = TRAP_EL1_FPU_OFFSET + TRAP_FPU_BYTES;

/// Where the sync stub keeps the interrupted `x19..x28`: after the call's save
/// (x0..x18 and x30, 160 bytes) and before the floating-point half.
pub const TRAP_EL1_SYNC_CALLEE_SAVED_OFFSET: usize = 160;

/// The kernel's synchronous-trap frame: the 160 bytes of the call's save, the
/// 80 bytes of `x19..x28` the fault report needs for the first fault's own
/// register set, and the same 528-byte floating-point half. The sync stub has
/// no resume state of its own (nothing on that path switches tasks).
pub const TRAP_EL1_SYNC_FRAME_BYTES: usize = 240 + TRAP_FPU_BYTES;

const _: () = {
    assert!(
        TRAP_FPU_OFFSET == 272,
        "the EL0 sync stub's floating-point offset moved"
    );
    assert!(
        TRAP_ORIG_X0_OFFSET == 800,
        "the EL0 sync stub's `orig_x0` offset moved"
    );
    assert!(
        TRAP_FRAME_BYTES == 816 && TRAP_FRAME_BYTES % 16 == 0,
        "the EL0 sync stub's frame size moved"
    );
    assert!(
        TRAP_FPU_BYTES == 528,
        "the trap frame's floating-point save area moved"
    );
    assert!(
        TRAP_EL1_IRQ_STATUS_OFFSET == 176,
        "the EL1 IRQ stub's resume-state offset moved"
    );
    assert!(
        TRAP_EL1_FPU_OFFSET == 192,
        "the EL1 IRQ stub's floating-point offset moved"
    );
    assert!(
        TRAP_EL1_IRQ_FRAME_BYTES == 720 && TRAP_EL1_IRQ_FRAME_BYTES % 16 == 0,
        "the EL1 IRQ stub's frame size moved"
    );
    assert!(
        TRAP_EL1_SYNC_CALLEE_SAVED_OFFSET == 160,
        "the EL1 sync stub's callee-saved offset moved"
    );
    assert!(
        TRAP_EL1_SYNC_FRAME_BYTES == 768 && TRAP_EL1_SYNC_FRAME_BYTES % 16 == 0,
        "the EL1 sync stub's frame size moved"
    );
};

global_asm!(
    r#"
    .section .text.vectors, "ax"
    .balign 2048
    .globl __aarch64_vectors
__aarch64_vectors:
    .macro ventry target
        .balign 0x80
        b \target
    .endm

    /* Current EL, SP0 - unused: this kernel runs on SPx, and entry above EL0
       never selects the zero stack. */
    ventry __vec_sync
    ventry __vec_irq
    ventry __vec_unexpected
    ventry __vec_unexpected

    /* Current EL, SPx - where the clock lands. */
    ventry __vec_sync
    ventry __vec_irq
    ventry __vec_unexpected
    ventry __vec_unexpected

    /* Lower EL, AArch64 - where a user task's system call arrives, and where
       its faults do. It is the only entry in the table that has two different
       jobs, and the stub below is the one that tells them apart. Its IRQ entry
       is separate from the kernel's own because an interrupt that lands on a
       program has to give its floating-point registers back too. */
    ventry __vec_el0_sync
    ventry __vec_el0_irq
    ventry __vec_unexpected
    ventry __vec_unexpected

    /* Lower EL, AArch32 - never, on a machine that runs no 32-bit code. */
    ventry __vec_sync
    ventry __vec_irq
    ventry __vec_unexpected
    ventry __vec_unexpected

    .text
    .balign 16
__vec_sync:
    /* A trap at EL1: the kernel's own, and almost always a bug - but not quite
       always. A data abort on a *user* address is the kernel doing what the
       program asked: `read(2)` writes into the caller's buffer through the
       caller's pages, so the first write to a page the process mapped and never
       touched, or to a page a `fork` left copy-on-write, faults here rather than
       at EL0. `sync` resolves those two and returns; anything else is fatal and
       does not come back. See it for the reasoning and for the measured fault
       that made this entry necessary.

       The save below is the call's, not the machine's: `bl` clobbers x0-x18 and
       x30, and the instruction being retried belongs to a function that may be
       holding its return address in x30 with live values either side. The
       condition flags need no saving - `eret` reloads PSTATE from `SPSR_EL1`,
       which nothing here writes. 768 bytes keeps SP 16-byte aligned.

       The 528 bytes after the call's save are the floating-point half, and the
       reason is the same one the EL0 stubs give: `sync` calls Rust, and an
       exception is not a call, so the interrupted kernel code's `q0..q31` are
       live across it and `core`'s formatting and `memcpy` use them.

       `ELR_EL1`/`SPSR_EL1` are deliberately *not* part of it, and the reason is
       the one difference between this stub and its IRQ sibling below: nothing on
       this path can switch tasks. What `sync` runs is two fault resolvers that
       allocate a frame and copy a page, and neither blocks; the IRQ stub calls
       `preempt` and is preempted by construction. A resolver taught to block -
       or a gate put behind this entry - would need the pair saved the same way,
       and the measurement that says so is on `TRAP_EL1_IRQ_STATUS_OFFSET`. */
    sub sp, sp, #768
    stp x0, x1, [sp, #0]
    stp x2, x3, [sp, #16]
    stp x4, x5, [sp, #32]
    stp x6, x7, [sp, #48]
    stp x8, x9, [sp, #64]
    stp x10, x11, [sp, #80]
    stp x12, x13, [sp, #96]
    stp x14, x15, [sp, #112]
    stp x16, x17, [sp, #128]
    str x18, [sp, #144]
    str x30, [sp, #152]
    /* The callee-saved half beside the call's save. Rust's prologues keep
       these across a call, but every frame in the handler chain uses them for
       its own values, so the fault report's live `x19..x28` are the handler's,
       not the interrupted kernel's. Keeping them here is what lets
       `synchronous` print the first fault's own register set; the frame's
       address is passed to `sync` in `x0`. */
    stp x19, x20, [sp, #160]
    stp x21, x22, [sp, #176]
    stp x23, x24, [sp, #192]
    stp x25, x26, [sp, #208]
    stp x27, x28, [sp, #224]
    /* The floating-point half. An exception does not happen at a call
       boundary, so the interrupted kernel's `q0..q31` are live, and `sync`'s
       Rust - `core`'s formatting and `memcpy` included - uses them. */
    stp q0,  q1,  [sp, #240]
    stp q2,  q3,  [sp, #272]
    stp q4,  q5,  [sp, #304]
    stp q6,  q7,  [sp, #336]
    stp q8,  q9,  [sp, #368]
    stp q10, q11, [sp, #400]
    stp q12, q13, [sp, #432]
    stp q14, q15, [sp, #464]
    stp q16, q17, [sp, #496]
    stp q18, q19, [sp, #528]
    stp q20, q21, [sp, #560]
    stp q22, q23, [sp, #592]
    stp q24, q25, [sp, #624]
    stp q26, q27, [sp, #656]
    stp q28, q29, [sp, #688]
    stp q30, q31, [sp, #720]
    mrs x9, fpcr
    mrs x10, fpsr
    str x9, [sp, #752]
    str x10, [sp, #760]
    mov x0, sp
    bl {sync}
    ldr x9, [sp, #752]
    ldr x10, [sp, #760]
    msr fpcr, x9
    msr fpsr, x10
    ldp q0,  q1,  [sp, #240]
    ldp q2,  q3,  [sp, #272]
    ldp q4,  q5,  [sp, #304]
    ldp q6,  q7,  [sp, #336]
    ldp q8,  q9,  [sp, #368]
    ldp q10, q11, [sp, #400]
    ldp q12, q13, [sp, #432]
    ldp q14, q15, [sp, #464]
    ldp q16, q17, [sp, #496]
    ldp q18, q19, [sp, #528]
    ldp q20, q21, [sp, #560]
    ldp q22, q23, [sp, #592]
    ldp q24, q25, [sp, #624]
    ldp q26, q27, [sp, #656]
    ldp q28, q29, [sp, #688]
    ldp q30, q31, [sp, #720]
    ldp x19, x20, [sp, #160]
    ldp x21, x22, [sp, #176]
    ldp x23, x24, [sp, #192]
    ldp x25, x26, [sp, #208]
    ldp x27, x28, [sp, #224]
    ldp x0, x1, [sp, #0]
    ldp x2, x3, [sp, #16]
    ldp x4, x5, [sp, #32]
    ldp x6, x7, [sp, #48]
    ldp x8, x9, [sp, #64]
    ldp x10, x11, [sp, #80]
    ldp x12, x13, [sp, #96]
    ldp x14, x15, [sp, #112]
    ldp x16, x17, [sp, #128]
    ldr x18, [sp, #144]
    ldr x30, [sp, #152]
    add sp, sp, #768
    eret
__vec_unexpected:
    b {unexpected}
    /* The kernel's own interrupt: the clock, the serial line, and whatever else
       the controller has for a core that is already at EL1. It is the stub the
       EL0 one below was copied from, and for a while that copy was the *only*
       one carrying the resume state - which is the bug the EL0 stub's own
       comment describes from the other side. Two words here, three there, and
       the reason the counts differ is `SP_EL0`: a trap from EL0 leaves the
       program's stack pointer in it, while a trap from EL1 is already using
       `SP_EL1`, which the frame below is simply built on. The frame carries
       the floating-point half as well, at `TRAP_EL1_FPU_OFFSET`: the EL0
       stub's comment says why a trap needs it, and the kernel's own code is
       interrupted without a call just the same. */
__vec_irq:
    sub sp, sp, #720
    stp x0, x1, [sp, #0]
    stp x2, x3, [sp, #16]
    stp x4, x5, [sp, #32]
    stp x6, x7, [sp, #48]
    stp x8, x9, [sp, #64]
    stp x10, x11, [sp, #80]
    stp x12, x13, [sp, #96]
    stp x14, x15, [sp, #112]
    stp x16, x17, [sp, #128]
    str x18, [sp, #144]
    stp x29, x30, [sp, #152]
    /* The interrupted context's resume state, before `irq` can be preempted into
       another task's traps. See `TRAP_EL1_IRQ_STATUS_OFFSET`: the CPU writes
       these two to registers rather than to the stack, so a switch in between
       would leave the `eret` below returning to whatever the last exception on
       this core recorded. `x9`/`x10` are free here - their own values went to
       `[sp, #64]`/`[sp, #80]` above. */
    mrs x9, elr_el1
    mrs x10, spsr_el1
    stp x9, x10, [sp, #176]
    /* The floating-point half, at `TRAP_EL1_FPU_OFFSET`. Saving it here is
       what keeps the interrupted kernel's `q0..q31` from being handed back as
       `irq`'s own scratch; measured as the synthetic ELF's `[0x400000, 0x40]`
       header pair arriving at the store as `[0xff, 0]`. */
    stp q0,  q1,  [sp, #192]
    stp q2,  q3,  [sp, #224]
    stp q4,  q5,  [sp, #256]
    stp q6,  q7,  [sp, #288]
    stp q8,  q9,  [sp, #320]
    stp q10, q11, [sp, #352]
    stp q12, q13, [sp, #384]
    stp q14, q15, [sp, #416]
    stp q16, q17, [sp, #448]
    stp q18, q19, [sp, #480]
    stp q20, q21, [sp, #512]
    stp q22, q23, [sp, #544]
    stp q24, q25, [sp, #576]
    stp q26, q27, [sp, #608]
    stp q28, q29, [sp, #640]
    stp q30, q31, [sp, #672]
    mrs x9, fpcr
    mrs x10, fpsr
    str x9, [sp, #704]
    str x10, [sp, #712]
    /* A null frame, and it means something rather than being a placeholder: this
       entry interrupted the *kernel*, so the registers in the frame above are
       the kernel's own and there is no program context to build a handler's
       frame on. `irq` takes the frame address because the EL0 entry opposite
       has one - a trap from a program is the one trap a handled signal can be
       delivered from (see the EL0 stub below) - and the kernel stub says "none"
       in the only way the two can agree on. */
    mov x0, #0
    bl {irq}
    /* Written back first, through the same two scratch registers, because the
       register restore below hands `x9` and `x10` back to the context that was
       interrupted. */
    ldp x9, x10, [sp, #176]
    msr elr_el1, x9
    msr spsr_el1, x10
    /* The floating-point half comes back before the integer restore, whose
       `x9`/`x10` slots are the interrupted context's own. */
    ldr x9, [sp, #704]
    ldr x10, [sp, #712]
    msr fpcr, x9
    msr fpsr, x10
    ldp q0,  q1,  [sp, #192]
    ldp q2,  q3,  [sp, #224]
    ldp q4,  q5,  [sp, #256]
    ldp q6,  q7,  [sp, #288]
    ldp q8,  q9,  [sp, #320]
    ldp q10, q11, [sp, #352]
    ldp q12, q13, [sp, #384]
    ldp q14, q15, [sp, #416]
    ldp q16, q17, [sp, #448]
    ldp q18, q19, [sp, #480]
    ldp q20, q21, [sp, #512]
    ldp q22, q23, [sp, #544]
    ldp q24, q25, [sp, #576]
    ldp q26, q27, [sp, #608]
    ldp q28, q29, [sp, #640]
    ldp q30, q31, [sp, #672]
    ldp x0, x1, [sp, #0]
    ldp x2, x3, [sp, #16]
    ldp x4, x5, [sp, #32]
    ldp x6, x7, [sp, #48]
    ldp x8, x9, [sp, #64]
    ldp x10, x11, [sp, #80]
    ldp x12, x13, [sp, #96]
    ldp x14, x15, [sp, #112]
    ldp x16, x17, [sp, #128]
    ldr x18, [sp, #144]
    ldp x29, x30, [sp, #152]
    add sp, sp, #720
    eret

    /* An interrupt that lands on a *program*. The frame it builds is
       `context::UserFrame` over the floating-point half - the same 816 bytes,
       at the same offsets, that the sync stub below builds - because this is
       the only IRQ entry whose frame the kernel may hand to the signal
       machinery, and that machinery reads a `UserFrame` and nothing else.

       That is the whole difference from the kernel's own IRQ stub above, and
       the reason this one is four times its size: this entry must hand the
       signal machinery a complete `UserFrame` - every integer register and the
       floating-point half - while the kernel stub keeps what its own Rust may
       clobber (`x0..x18`, `x29`, `x30`) and the same FP half. An
       interrupt on a *program* interrupts code that knows nothing of calls, so
       every integer register is the program's. The old shape here saved x0..x18, x29
       and x30 and left x19..x28 to `irq` - which does preserve them, across
       its own call, so what the restore handed back was what the *handler*
       left rather than what the program had. That was sound while an
       interrupt could only return to the context it interrupted, and it was
       sound precisely because of that. Delivering a signal from a trap is
       what asks the other question: the handler's frame is built on this
       image, so a register in it holding the handler's value is a register
       the program loses. Ten `stp` pairs cost 80 bytes; the frame is the
       sync stub's, [`TRAP_FRAME_BYTES`] rather than a second number.

       The 528 bytes after the integer half are `q0..q31`, `FPCR` and `FPSR`,
       in the order `mpos_context_switch` saves them, at [`TRAP_FPU_OFFSET`]. */
    .balign 16
__vec_el0_irq:
    sub sp, sp, #816
    stp x0, x1, [sp, #0]
    stp x2, x3, [sp, #16]
    stp x4, x5, [sp, #32]
    stp x6, x7, [sp, #48]
    stp x8, x9, [sp, #64]
    stp x10, x11, [sp, #80]
    stp x12, x13, [sp, #96]
    stp x14, x15, [sp, #112]
    stp x16, x17, [sp, #128]
    stp x18, x19, [sp, #144]
    stp x20, x21, [sp, #160]
    stp x22, x23, [sp, #176]
    stp x24, x25, [sp, #192]
    stp x26, x27, [sp, #208]
    stp x28, x29, [sp, #224]
    str x30, [sp, #240]
    /* The interrupted program's resume state. The CPU put it in `SP_EL0`,
       `ELR_EL1` and `SPSR_EL1` rather than on the stack. That was sound only
       while an IRQ always returned to the context it interrupted: the moment
       the clock can *preempt* (see [`irq`]), this task is switched out,
       another task's traps overwrite the three registers, and the `eret` below
       resumes into whatever they hold - measured: a level-3 translation fault
       at `0x221af0` in the first EL0 program the sweep ran. */
    mrs x9, sp_el0
    mrs x10, elr_el1
    mrs x11, spsr_el1
    stp x9, x10, [sp, #248]
    str x11, [sp, #264]
    stp q0,  q1,  [sp, #272]
    stp q2,  q3,  [sp, #304]
    stp q4,  q5,  [sp, #336]
    stp q6,  q7,  [sp, #368]
    stp q8,  q9,  [sp, #400]
    stp q10, q11, [sp, #432]
    stp q12, q13, [sp, #464]
    stp q14, q15, [sp, #496]
    stp q16, q17, [sp, #528]
    stp q18, q19, [sp, #560]
    stp q20, q21, [sp, #592]
    stp q22, q23, [sp, #624]
    stp q24, q25, [sp, #656]
    stp q26, q27, [sp, #688]
    stp q28, q29, [sp, #720]
    stp q30, q31, [sp, #752]
    mrs x9, fpcr
    mrs x10, fpsr
    str x9, [sp, #784]
    str x10, [sp, #792]
    /* The program's `x0`, before the handoff below overwrites the register
       with the frame's address - `TRAP_ORIG_X0_OFFSET`, the same slot the
       sync stub fills. An IRQ has no system call in flight, so nothing here
       reads it back as a call's first argument; it is filled because the
       slot is part of the layout, and a frame handed to the signal machinery
       with a stale word in it is a frame that would answer the wrong question
       if anything ever did ask. */
    str x0, [sp, #800]
    /* The frame's address, the handoff `__vec_el0_sync` makes for the same
       reason: `irq` is the only code that knows whether anything is waiting
       to be delivered, and it cannot answer from the stack pointer alone. A
       null here is the kernel stub's call, where there is no user frame and
       nothing to deliver to. */
    mov x0, sp
    bl {irq}
    /* The status words first, through `x9` - the register restore below gives
       `x9` back to the program, so this is the only window they can be used
       in (the same ordering the FP state needs, one paragraph up). A delivery
       inside `irq` rewrites all three, which is how the handler gets the
       program's `pc`, `sp` and mode. */
    /* The same question the sync stub's return asks: a frame an EL0 stub hands
       back must carry a user status word. A kernel one here means an interrupt
       was taken at EL1 into a user frame, and printing it is the only trace of
       which door built it. */
    ldr x9, [sp, #264]
    and x10, x9, #0xf
    cbz x10, 6f
    mov x0, sp
    mov x1, x9
    ldr x2, [sp, #256]
    bl {bad_user_frame}
6:
    ldr x9, [sp, #248]
    msr sp_el0, x9
    ldr x9, [sp, #256]
    msr elr_el1, x9
    ldr x9, [sp, #264]
    msr spsr_el1, x9
    /* Software step is **two** bits, and this machine's door only carries one
       of them: `SPSR_EL1.SS` asks the CPU to step, but `MDSCR_EL1.SS` decides
       whether the resulting `EC_SOFTWARE_STEP` exception is raised at all. A
       kernel that writes only `SPSR` steps once and then never again - the
       measured shape of `t-single-step` before this block existed: one stop (the
       initial `SIGSTOP`) and then the tracee ran to `exit`. The write sits here,
       in the one window where the status words are the program's own and `x10`
       is still the kernel's (`ldp x10, x11, [sp, #80]` is about to restore it). */
    tbz x9, #21, 8f
    mrs x10, mdscr_el1
    orr x10, x10, #1
    msr mdscr_el1, x10
    b 9f
8:
    mrs x10, mdscr_el1
    and x10, x10, #0xfffffffffffffffe
    msr mdscr_el1, x10
9:
    /* The floating-point half, through `x9`/`x10`, which has to come *before*
       the register restore below for the reason the sync stub records: that
       restore gives `x9` and `x10` back to the program. */
    ldp q0,  q1,  [sp, #272]
    ldp q2,  q3,  [sp, #304]
    ldp q4,  q5,  [sp, #336]
    ldp q6,  q7,  [sp, #368]
    ldp q8,  q9,  [sp, #400]
    ldp q10, q11, [sp, #432]
    ldp q12, q13, [sp, #464]
    ldp q14, q15, [sp, #496]
    ldp q16, q17, [sp, #528]
    ldp q18, q19, [sp, #560]
    ldp q20, q21, [sp, #592]
    ldp q22, q23, [sp, #624]
    ldp q24, q25, [sp, #656]
    ldp q26, q27, [sp, #688]
    ldp q28, q29, [sp, #720]
    ldp q30, q31, [sp, #752]
    ldr x9, [sp, #784]
    ldr x10, [sp, #792]
    msr fpcr, x9
    msr fpsr, x10
    ldp x0, x1, [sp, #0]
    ldp x2, x3, [sp, #16]
    ldp x4, x5, [sp, #32]
    ldp x6, x7, [sp, #48]
    ldp x8, x9, [sp, #64]
    ldp x10, x11, [sp, #80]
    ldp x12, x13, [sp, #96]
    ldp x14, x15, [sp, #112]
    ldp x16, x17, [sp, #128]
    ldp x18, x19, [sp, #144]
    ldp x20, x21, [sp, #160]
    ldp x22, x23, [sp, #176]
    ldp x24, x25, [sp, #192]
    ldp x26, x27, [sp, #208]
    ldp x28, x29, [sp, #224]
    ldr x30, [sp, #240]
    add sp, sp, #816
    eret

    /* A trap from EL0. Unlike the IRQ stub this one has to save *everything*,
       because the gate behind it can resume the program and a register it
       clobbered without putting back is a register the program loses. The 34
       words are `context::UserFrame` and nothing else: x0..x30, then the three
       status words the trap put in `SP_EL0`, `ELR_EL1` and `SPSR_EL1`, which
       are part of the same frame because a `fork`, a signal and `ptrace` all
       read them there.

       The gate answers whether to resume the program or to leave for the
       kernel, and the two exits are the two `eret`s: this one is the only place
       in the kernel where one `eret` can return to either exception level, and
       the choice is the gate's - `SPSR_EL1`'s mode field is what it writes. */
    .balign 16
__vec_el0_sync:
    sub sp, sp, #816
    stp x0, x1, [sp, #0]
    stp x2, x3, [sp, #16]
    stp x4, x5, [sp, #32]
    stp x6, x7, [sp, #48]
    stp x8, x9, [sp, #64]
    stp x10, x11, [sp, #80]
    stp x12, x13, [sp, #96]
    stp x14, x15, [sp, #112]
    stp x16, x17, [sp, #128]
    stp x18, x19, [sp, #144]
    stp x20, x21, [sp, #160]
    stp x22, x23, [sp, #176]
    stp x24, x25, [sp, #192]
    stp x26, x27, [sp, #208]
    stp x28, x29, [sp, #224]
    str x30, [sp, #240]
    mrs x9, sp_el0
    mrs x10, elr_el1
    mrs x11, spsr_el1
    stp x9, x10, [sp, #248]
    str x11, [sp, #264]

    /* And the floating-point/SIMD state the trap interrupts, in the 528 bytes
       after the `UserFrame` - the reason this stub reserves 816 and not 272.
       It is not optional on this machine the way it is on x86_64: this kernel
       is built for `aarch64-unknown-none`, whose baseline includes NEON, so
       LLVM keeps its own values in `q0..q31` and a `svc` that reached Rust
       without this would hand the program back the kernel's scratch. (`core`'s
       formatting and `memcpy` do it too, which is why building this crate
       alone with `-neon` does not help.) Saving it on the trap's own stack
       rather than in the task's record is what makes it survive a *blocking*
       call: the record is the one the context switch writes on its way past,
       and a task parked inside `read` is switched out and back while it
       waits. */
    stp q0,  q1,  [sp, #272]
    stp q2,  q3,  [sp, #304]
    stp q4,  q5,  [sp, #336]
    stp q6,  q7,  [sp, #368]
    stp q8,  q9,  [sp, #400]
    stp q10, q11, [sp, #432]
    stp q12, q13, [sp, #464]
    stp q14, q15, [sp, #496]
    stp q16, q17, [sp, #528]
    stp q18, q19, [sp, #560]
    stp q20, q21, [sp, #592]
    stp q22, q23, [sp, #624]
    stp q24, q25, [sp, #656]
    stp q26, q27, [sp, #688]
    stp q28, q29, [sp, #720]
    stp q30, q31, [sp, #752]
    mrs x9, fpcr
    mrs x10, fpsr
    str x9, [sp, #784]
    str x10, [sp, #792]

    /* The call's first argument, before the gate overwrites `x0` with the
       call's result - `TRAP_ORIG_X0_OFFSET`, and Linux's `orig_x0` in the same
       place relative to `user_pt_regs`. `SA_RESTART` is what reads it. */
    str x0, [sp, #800]

    mov x0, sp
    bl {el0_sync}
    cbnz x0, __vec_el0_leave

    /* A frame this stub hands back must be a **user** frame: its status word
       names EL0t (mode bits 0). When it does not, the trap was taken at EL1 and
       the frame is the kernel's own, so restoring it would drop the machine into
       the kernel's mode at whatever address the frame holds. The measured shape
       that needs the check: `ELR_EL1` a user address, `SPSR_EL1` a kernel word
       (mode 0101) - and the frames the builders wrote were all EL0t, so the word
       came from somewhere else. Print the frame (its ELR and status word), the
       core and the call site, then return as the frame says: a wrong frame stays
       visible instead of being quietly repaired. */
    ldr x9, [sp, #264]
    and x10, x9, #0xf
    cbz x10, 7f
    mov x0, sp
    mov x1, x9
    ldr x2, [sp, #256]
    bl {bad_user_frame}
7:

    /* The status words go back first, through a scratch register the restore
       chain below is about to overwrite from the frame - which is the only
       window in which they can be used, and the reason this block is here and
       not at the end. */
    ldr x9, [sp, #248]
    msr sp_el0, x9
    ldr x9, [sp, #256]
    msr elr_el1, x9
    ldr x9, [sp, #264]
    msr spsr_el1, x9
    /* Software step is **two** bits, and this machine's door only carries one
       of them: `SPSR_EL1.SS` asks the CPU to step, but `MDSCR_EL1.SS` decides
       whether the resulting `EC_SOFTWARE_STEP` exception is raised at all. A
       kernel that writes only `SPSR` steps once and then never again - the
       measured shape of `t-single-step` before this block existed: one stop (the
       initial `SIGSTOP`) and then the tracee ran to `exit`. The write sits here,
       in the one window where the status words are the program's own and `x10`
       is still the kernel's (`ldp x10, x11, [sp, #80]` is about to restore it). */
    tbz x9, #21, 8f
    mrs x10, mdscr_el1
    orr x10, x10, #1
    msr mdscr_el1, x10
    b 9f
8:
    mrs x10, mdscr_el1
    and x10, x10, #0xfffffffffffffffe
    msr mdscr_el1, x10
9:

    /* The floating-point half, through `x9`/`x10` - which has to come *before*
       the register restore below, because that restore gives `x9` and `x10`
       back to the program and would otherwise hand it a `FPCR` in one of them.
       Measured: with the two blocks the other way round, six of the sixteen
       sweep programs took a wild pointer (`user fault at 0x19`, an `EFAULT` from
       `recvfrom`) because a rustix asm block had kept a live value in `x9`
       across the `svc`. */
    ldp q0,  q1,  [sp, #272]
    ldp q2,  q3,  [sp, #304]
    ldp q4,  q5,  [sp, #336]
    ldp q6,  q7,  [sp, #368]
    ldp q8,  q9,  [sp, #400]
    ldp q10, q11, [sp, #432]
    ldp q12, q13, [sp, #464]
    ldp q14, q15, [sp, #496]
    ldp q16, q17, [sp, #528]
    ldp q18, q19, [sp, #560]
    ldp q20, q21, [sp, #592]
    ldp q22, q23, [sp, #624]
    ldp q24, q25, [sp, #656]
    ldp q26, q27, [sp, #688]
    ldp q28, q29, [sp, #720]
    ldp q30, q31, [sp, #752]
    ldr x9, [sp, #784]
    ldr x10, [sp, #792]
    msr fpcr, x9
    msr fpsr, x10

    ldp x0, x1, [sp, #0]
    ldp x2, x3, [sp, #16]
    ldp x4, x5, [sp, #32]
    ldp x6, x7, [sp, #48]
    ldp x8, x9, [sp, #64]
    ldp x10, x11, [sp, #80]
    ldp x12, x13, [sp, #96]
    ldp x14, x15, [sp, #112]
    ldp x16, x17, [sp, #128]
    ldp x18, x19, [sp, #144]
    ldp x20, x21, [sp, #160]
    ldp x22, x23, [sp, #176]
    ldp x24, x25, [sp, #192]
    ldp x26, x27, [sp, #208]
    ldp x28, x29, [sp, #224]
    ldr x30, [sp, #240]
    add sp, sp, #816
    eret

    /* Not asking to come back: the gate has already set `SP_EL1`, `ELR_EL1` and
       `SPSR_EL1` for the kernel, and `x0` holds the exit status it wants
       delivered - so the frame below is dead, and touching it would put the
       program's registers back over a kernel that has stopped being one. */
__vec_el0_leave:
    /* The exit branch: the gate asked not to come back, and the words below are
       the ones the Rust half set for the kernel. They are printed because this
       eret takes them from the registers - a frame the stub never restores - so
       this is the one return whose two status words no frame proves. */
    mrs x0, elr_el1
    mrs x1, spsr_el1
    bl {leaved}
    eret
    "#,
    sync = sym sync,
    irq = sym irq,
    unexpected = sym unexpected,
    el0_sync = sym el0_sync,
    bad_user_frame = sym bad_user_frame,
    leaved = sym leaved,
);

/// Whether `intid` is one of the block device's armed completion lines: the
/// mask the drivers filled as each window opened. Both sides of the store and
/// the test apply the same shift — `intid - 32`, SPI numbering in INTID space
/// — because a store at one shift and a test at another is a mask that never
/// matches, and a line that never matches is a line that storms (measured:
/// the first cut armed bit `intid` and tested bit `intid - 32`).
pub fn blk_line(intid: u32) -> bool {
    (32..96).contains(&intid)
        && super::BLK_LINES.load(core::sync::atomic::Ordering::Acquire) & (1 << (intid - 32)) != 0
}

/// Point `VBAR_EL1` at the table.
pub fn init() {
    // SAFETY: `VBAR_EL1` takes the table's address, whose low eleven bits it
    // ignores; the table is 2048-byte aligned by the `.balign` above, and `isb`
    // is what makes the new value visible before any exception can be taken.
    unsafe {
        core::arch::asm!("msr vbar_el1, {}", in(reg) table(), options(nomem, nostack));
        core::arch::asm!("isb", options(nomem, nostack));
    }
}

/// Where the table is, which is what `VBAR_EL1` holds.
pub fn table() -> u64 {
    unsafe extern "C" {
        static __aarch64_vectors: u8;
    }
    &raw const __aarch64_vectors as u64
}

/// An interrupt: ask the controller which one, dispatch, retire it.
///
/// The EOI happens after the handler's work rather than before it, because the
/// timer's line stays asserted until it has been re-armed; retiring first would
/// let the controller deliver the same interrupt again the moment it is
/// unmasked.
///
/// The clock does three things, not one, and the third is what makes this a
/// *preemptive* machine. `timer::tick` moves the counter and re-arms the
/// deadline; `charge_cpu` bills the tick to whatever held the core; and
/// `preempt` asks the scheduler whether that holder has had its slice - which is
/// how a task that never yields loses the core anyway. The first machine's
/// `timer` handler does exactly this trio (`x86_64/idt.rs`), and for a while
/// this one did only the first: nothing in the second machine's own checks
/// noticed, because they never spawned a task that refused to yield. The shared
/// check does (the kernel's `sched` suite, `preempted`), and it found it on the
/// first boot it ran here - `[0, 1, 1, 1]` where the same kernel on x86_64
/// records `[1, 1, 1, 0]`, i.e. a spinner that kept the core to itself for ever.
///
/// `in_user` comes from the interrupted state the CPU left in `SPSR_EL1`: the
/// mode field is `EL0t` (0) when the tick landed on a program, and anything else
/// means the kernel was running on its behalf. The same attribution x86_64 gets
/// from the interrupted frame's code segment.
extern "C" fn irq(frame: *mut ()) {
    // A trap on the interrupted context: the console's park rule must not park
    // on this stack (`hal::irqctx`).
    let _irq = crate::hal::irqctx::IrqContext::enter();
    INTERRUPTS.fetch_add(1, Ordering::Relaxed);
    let intid = gic::acknowledge();
    let mut ticked = false;
    // The interrupted state is in `SPSR_EL1` and the interrupted address in
    // `ELR_EL1` until this handler returns, so both facts are read once here
    // and used where they matter.
    let in_user = system_register("spsr") & 0b1111 == 0;
    let user_ip = system_register("elr") as usize;
    if intid == gic::TIMER_INTID {
        if crate::hal::core_index() == 0 {
            timer::tick();
        } else {
            timer::arm_periodic_here();
        }
        crate::hal::kernel::charge_cpu(in_user);
        ticked = true;
    } else if intid == gic::VTIMER_INTID {
        // The one-shot a sub-tick wait was armed with: no clock of its own and
        // nothing to charge - the tick above is the only thing that moves the
        // clock, and this vector's whole job is to hand the core to the
        // scheduler, whose next turn reads the clock and wakes whoever's
        // deadline it was. Disarm before the EOI, for the reason
        // `vtimer_disarm` states: a one-shot left enabled with its compare in
        // the past is a level line that never deasserts.
        timer::vtimer_disarm();
        ticked = true;
    } else if blk_line(intid) {
        // The block window's completion: the service table does the driver's
        // half - ack the transport (the level line must deassert before the
        // EOI below, or it re-asserts into a storm), then mark the mailbox.
        // The submitter is spinning unmasked on the mailbox and must NOT be
        // preempted: it does not yield mid-operation, and that is what keeps
        // the block layer's non-reentrant borrows safe. No clock and nothing
        // to charge: the tick above is the only thing that moves the clock.
        crate::hal::kernel::service_blk();
    } else if intid == gic::IPI_INTID {
        // A posted job's wake-up: no clock, nothing to charge, and no work in
        // the handler - the parking loop reads the job table on its next turn,
        // which is why the count is the whole of the handler's business.
        super::smp::note_interrupt();
    } else if intid == gic::SERIAL_INTID {
        // One line, two directions: a keystroke that arrived and a transmit
        // queue that has room are the same wire on this machine, and both are
        // answered by the one visit (see `pl011::handle_interrupt` for the order
        // they are served in, and why it matters).
        pl011::handle_interrupt();
    }
    if intid != gic::SPURIOUS {
        gic::end_of_interrupt(intid);
    }
    // Retired first, then preempted - the other machine's order and its reason:
    // once the scheduler switches away, this handler does not return until the
    // task is resumed, and a controller line left un-acknowledged would block
    // every interrupt until then.
    if ticked {
        // The second door onto a handled signal, and the one that makes a
        // program which never calls interruptible.
        //
        // The frame is the one the EL0 stub above built: every register of the
        // interrupted program, saved where the handler can read it. Handing
        // that address over is all this machine has to do - the kernel decides
        // whether there is a signal to deliver, whether this machine can lay
        // out a frame for it, and leaves it pending when it cannot, so the
        // syscall exit tries again (`hal::Kernel::deliver_at_trap`,
        // `docs/notes/` §2.13).
        //
        // Gated on the tick rather than on every interrupt, and on `in_user`
        // rather than on the frame alone: the clock is the interrupt guaranteed
        // to keep arriving while a program computes - which is the case this
        // exists for - and a trap from the kernel has no program context to
        // build a frame on (its stub passes null for exactly that reason).
        // Linux hands such a signal over at the next tick too.
        //
        // Before the preempt below, not after: a delivery rewrites this frame,
        // and if the scheduler takes the task away first, what it resumes into
        // is the frame without the handler in it.
        #[cfg(mpos_signal_frame)]
        {
            if in_user && !frame.is_null() {
                crate::hal::kernel::deliver_at_trap(frame);
            }
        }
        // An interrupt that landed on a program inside an armed restartable
        // sequence's span is the one thing the switch must not do; the address
        // is what lets the scheduler tell the two apart (`crate::sched::rseq`).
        if in_user {
            crate::hal::kernel::preempt_at(user_ip);
        } else {
            crate::hal::kernel::preempt();
        }
    }
}

fn system_register(name: &str) -> u64 {
    let value: u64;
    // SAFETY: each name below is a read-only EL1 system register; reading one
    // has no side effects. Spelled as a match rather than four copies of the
    // same asm so the `mrs` operand is a literal, which the assembler requires.
    unsafe {
        match name {
            "esr" => core::arch::asm!("mrs {}, ESR_EL1", out(reg) value, options(nomem, nostack)),
            "elr" => core::arch::asm!("mrs {}, ELR_EL1", out(reg) value, options(nomem, nostack)),
            "far" => core::arch::asm!("mrs {}, FAR_EL1", out(reg) value, options(nomem, nostack)),
            "spsr" => core::arch::asm!("mrs {}, SPSR_EL1", out(reg) value, options(nomem, nostack)),
            _ => unreachable!(),
        }
    }
    value
}

/// A synchronous exception taken at EL1, which is the kernel's own fault - and
/// the one case of it that is not a bug.
///
/// The kernel reaches user memory through the caller's own tables, so a syscall
/// that fills a user buffer - `read`, `uname`, `getrandom`, the `CLONE_CHILD_TID`
/// write - faults exactly where the program's own access would: the first write
/// to a page the process mapped and never touched, or a write to a page a `fork`
/// left copy-on-write. Refusing those would take the machine down over an
/// operation Linux performs without a second thought, which is the same reasoning
/// the x86_64 `page_fault` states where it resolves a COW split "whoever made it".
///
/// This entry only became reachable when `user_accessible` started *accepting* a
/// page the tables do not describe yet (`NOTES.md` §13.9): before that the check
/// refused every absent page, so the kernel never copied into one, so a syscall
/// could only ever touch present memory. On x86_64 the two halves landed together
/// and the fault path was always there.
///
/// Everything else is fatal and [`synchronous`] says so: an instruction abort
/// here, a data abort at a kernel address (`far` in `TTBR1`'s half - the
/// resolvers are answers about a *process's* space), or a user address no VMA
/// backs. The `rip` analogue x86_64 uses to keep a kernel bug from being
/// reported as a user fault is `far`'s half rather than the program counter's,
/// because on this machine the resolvers *are* the space's own: an address the
/// process never mapped has no VMA and is refused either way.
/// The stub's entry, with the interrupted context's resume state carried across
/// the handler: `sync_impl` can park (a `userfaultfd`-registered page waits for
/// its handler), and a switch in the middle lets another task's traps overwrite
/// `ELR_EL1`/`SPSR_EL1` - the live pair is measured to be a stale mix exactly so.
/// Re-writing both before the stub's `eret` is what makes the resume this
/// fault's own; the stub's frame is untouched, so no layout consumer moves.
extern "C" fn sync(frame: *const u64) {
    // A kernel fault is a trap; a syscall is not (it does not enter here).
    let _irq = crate::hal::irqctx::IrqContext::enter();
    let spsr: u64;
    let elr: u64;
    // SAFETY: reading and writing the two status registers has no side effect
    // beyond the resume itself, which is the point.
    unsafe {
        core::arch::asm!("mrs {}, spsr_el1", out(reg) spsr);
        core::arch::asm!("mrs {}, elr_el1", out(reg) elr);
    }
    sync_impl(frame);
    unsafe {
        core::arch::asm!("msr spsr_el1, {}", in(reg) spsr);
        core::arch::asm!("msr elr_el1, {}", in(reg) elr);
    }
}

extern "C" fn sync_impl(frame: *const u64) {
    let esr = system_register("esr");
    if esr >> 26 == EC_DATA_ABORT_EL1 {
        let addr = system_register("far") as usize;
        // `TTBR0`'s half. A kernel address is a bug to report, not a page to
        // populate - and `resolve_anon_fault` would happily walk the active
        // space for one.
        if addr >> (usize::BITS - 1) == 0 {
            let is_write = (esr >> 6) & 1 != 0;
            // The order is the EL0 entry's, and for the same reason: a write to
            // a present copy-on-write page is the split, and a page that gets
            // past it is absent, so its answer is the VMA table's.
            //
            // `OutOfMemory` is the machine's answer, not the address's - no
            // frame is left for the process's own fault - and Linux's measured
            // answer to it is the OOM kill (`docs/notes/` §8.0), not the
            // `EXCEPTION: synchronous` halt this used to reach.
            if crate::hal::kernel::started() {
                let answer = if is_write && crate::hal::kernel::resolve_cow_fault(addr) {
                    crate::hal::kernel::FaultAnswer::Resolved
                } else {
                    crate::hal::kernel::resolve_anon_fault(addr, is_write)
                };
                match answer {
                    crate::hal::kernel::FaultAnswer::Resolved => return,
                    crate::hal::kernel::FaultAnswer::Refused => {}
                    // A fact about the mapped object, not about the access: the
                    // page lies wholly past its end. At EL1 there is no process
                    // to hand a `SIGBUS` to - the kernel touching a user address
                    // is a copy loop or a bug - so this falls into the report
                    // below, which is what a kernel fault gets on this machine.
                    crate::hal::kernel::FaultAnswer::ObjectEnd => {}
                    // The other fact about the same object: the page is in it
                    // and the read failed. At EL1 there is no process to hand
                    // a `SIGBUS` to either, so it reaches the same report.
                    crate::hal::kernel::FaultAnswer::ReadFailed => {}
                    crate::hal::kernel::FaultAnswer::OutOfMemory => {
                        crate::hal::kernel::out_of_memory()
                    }
                }
            }
        }
    }
    synchronous(frame)
}

/// A synchronous exception this kernel does not handle or could not resolve.
///
/// There is nothing to return to: by the time one of these arrives the fault is
/// a fact about the machine (a bad page table, an unaligned access) or about a
/// bug, and the machine has no way back. It reports the three registers that
/// say *what* and *where* and stops, rather than letting the CPU take a second
/// fault and disappear without a word.
/// Receives the two status words `__vec_el0_leave` is about to `eret` with.
extern "C" fn leaved(elr: u64, spsr: u64) {
    crate::hal::kernel::kprintln!(
        "mpos-dbg-leave-exit: core {} slot {} elr {:#x} spsr {:#x} (mode {})",
        super::core_index(),
        crate::hal::kernel::current(),
        elr,
        spsr,
        spsr & 0xf
    );
}

/// Receives the frame `__vec_el0_sync` was about to hand back when its status
/// word does not name EL0t. A frame the stub returns must be the *program's*,
/// so a kernel word here is the machine about to drop into EL1 at an address
/// that is not a kernel entry; print it and let the return happen so the fault
/// is the reading rather than a crash the dump has to guess at.
extern "C" fn bad_user_frame(frame: *const UserFrame, spsr: u64, elr: u64) {
    let core = super::core_index();
    // SAFETY: `frame` is the stub's own frame on this core's stack, which the
    // caller is about to restore; the three fields read are the status words.
    let f = unsafe { &*frame };
    crate::hal::kernel::kprintln!(
        "mpos-dbg-badframe: core {} slot {} frame {:#x} sp {:#x} elr {:#x} spsr {:#x} (mode {})",
        core,
        crate::hal::kernel::current(),
        frame as usize,
        f.sp,
        if elr != f.pc { elr } else { f.pc },
        if spsr != f.pstate { spsr } else { f.pstate },
        spsr & 0xf
    );
}

extern "C" fn synchronous(frame: *const u64) -> ! {
    claim_the_dump();
    let esr = system_register("esr");
    let elr = system_register("elr");
    let far = system_register("far");
    let mut out = pl011::Writer;
    let _ = writeln!(out, "\nEXCEPTION: synchronous");
    // The class is the top six bits, and it is the only field whose meaning is
    // fixed across every cause; the rest depends on what the class says.
    let _ = writeln!(out, "  ESR_EL1  {esr:#018x} (EC {:#04x})", esr >> 26);
    let _ = writeln!(out, "  ELR_EL1  {elr:#018x}");
    let _ = writeln!(out, "  FAR_EL1  {far:#018x}");
    // Which core, and the status the return would have restored: the two
    // fields that separate a fault in EL1h (a kernel fault) from one in EL0t (a
    // user task), and the boot core from an application processor.
    let _ = writeln!(out, "  SPSR_EL1 {:#018x}", system_register("spsr"));
    let _ = writeln!(out, "  core     {}", super::core_index());
    saved_registers(&mut out, frame);
    // The handler's own registers, distinct from the first fault's above: a
    // chain of Rust frames preserves these by the ABI but uses them for its
    // own values, so reading them live names the reporter, not the fault.
    let _ = writeln!(out, "  handler state:");
    live_registers(&mut out);
    walked_stack(&mut out);
    halt()
}

/// The first fault's own register set, from the sync stub's saved frame.
///
/// [`live_registers`] below reads the *handler's* `x19..x30`, and the earlier
/// reading of the wild `0xff00000000` call took those for the fault's. The
/// stub's frame is the interrupted kernel's own: `x0..x18` and `x30` from the
/// call save, `x19..x28` from the callee-saved save beside it. Printing the
/// pair tells a caller that branched through a bad pointer (`x30`/`x0..x18`
/// name the site) from a context switch that resumed a bad record (`x19..x28`
/// are the restored values).
fn saved_registers(out: &mut pl011::Writer, frame: *const u64) {
    if frame.is_null() {
        let _ = writeln!(out, "  first fault: no frame");
        return;
    }
    // SAFETY: the stub passes its own live frame, thirty words long, and the
    // handler never returns to free it.
    let word = |i: usize| unsafe { *frame.add(i) };
    let _ = writeln!(out, "  first fault:");
    for i in 0..=18 {
        let _ = writeln!(out, "  x{:<2}     {:#018x}", i, word(i));
    }
    for i in 0..=9 {
        let _ = writeln!(
            out,
            "  x{:<2}     {:#018x}",
            19 + i,
            word(TRAP_EL1_SYNC_CALLEE_SAVED_OFFSET / 8 + i)
        );
    }
    let _ = writeln!(out, "  x30      {:#018x}", word(19));
}

/// One core prints a fault report; a storm's other cores stop where they are.
///
/// A storm is not hypothetical on this machine: the mask-only lane printed many
/// reports interleaved into unreadable text (2026-12-06), because every core
/// whose own fault arrived while another was printing wrote into the same UART.
/// The machine is already dead at this point, so the core that loses the claim
/// has nothing left to do but halt - and the report that wins is one report, in
/// order.
static DUMP_CLAIMED: AtomicBool = AtomicBool::new(false);

/// Whether a dying core has already claimed the report. A diagnostic print that
/// consults this stays quiet once a report is being written, so one dump reads
/// as one report instead of interleaving with another core's prints.
/// Take the right to print a fault report, and mask interrupts while holding it.
fn claim_the_dump() {
    // SAFETY: `daifset` writes the interrupt-mask field of PSTATE - a register
    // write with no memory effect - and masking is the point: an IRQ taken
    // mid-dump would print its own report inside this one.
    unsafe { core::arch::asm!("msr daifset, #0xf", options(nomem, nostack)) };
    if DUMP_CLAIMED.swap(true, Ordering::Relaxed) {
        halt()
    }
}

/// The registers a resume put in place, printed as the fault found them.
///
/// The walk says what the stack carried; these say what the *switch* restored.
/// The two disagree when a context was resumed from a torn or stale record, and
/// which side the failing value came from decides the investigation: a return
/// address of `8` read off the stack is a stack that was reused under a saved
/// context, while the same value in `x30` is a context record that was never
/// written. Callee-saved only - the callers of a trap own the rest.
fn live_registers(out: &mut pl011::Writer) {
    let mut r = [0usize; 12];
    // SAFETY: reading registers has no memory effect.
    unsafe {
        core::arch::asm!(
            "mov {0}, x19", "mov {1}, x20", "mov {2}, x21", "mov {3}, x22",
            "mov {4}, x23", "mov {5}, x24", "mov {6}, x25", "mov {7}, x26",
            "mov {8}, x27", "mov {9}, x28", "mov {10}, x29", "mov {11}, x30",
            out(reg) r[0], out(reg) r[1], out(reg) r[2], out(reg) r[3],
            out(reg) r[4], out(reg) r[5], out(reg) r[6], out(reg) r[7],
            out(reg) r[8], out(reg) r[9], out(reg) r[10], out(reg) r[11],
            options(nomem, nostack),
        );
    }
    let sp_el0: usize;
    // SAFETY: as above - a register read.
    unsafe { core::arch::asm!("mrs {}, sp_el0", out(reg) sp_el0, options(nomem, nostack)) };
    let _ = writeln!(out, "  sp_el0   {sp_el0:#018x}");
    for (i, value) in r.iter().enumerate() {
        let _ = writeln!(out, "  x{:<2}     {value:#018x}", 19 + i);
    }
}

/// How far above the faulting stack pointer the walk reads. 96 words is 768
/// bytes, which is several frames of this kernel's own code - enough to see the
/// caller chain a fault came up through - and small enough that every word it
/// touches is inside a frame that already exists.
const WALKED_WORDS: usize = 96;

/// The words above the faulting stack pointer that name the kernel's own code.
///
/// A fault report of three registers says *what* went wrong and *where*, and
/// the question that follows - "who was calling" - had no answer here: the
/// mask-only lane's death (`ELR_EL1` `0xffff80004209f000`, `ESR` EC 0x21) named
/// an address in the linear map, which is a data page rather than a function,
/// and the chain that reached it was unreadable. `x29` is not a reliable
/// yardstick: this kernel is built release, where LLVM omits frame pointers
/// wherever it can, so a chain walk would print a plausible lie.
///
/// What is reliable is the stack itself. Every return address a call left
/// behind is, by construction, inside the kernel's text range, and the range is
/// exact - `kernel_sections().text` is the linker's own boundary, the same one
/// the boot prints when it maps the image. So the walk reads a bounded window
/// of words and prints the ones that can only be return addresses. A wrong
/// guess cannot appear: a data value inside the text range is a pointer into
/// code, and printing it costs nothing but a line.
fn walked_stack(out: &mut pl011::Writer) {
    let sp: usize;
    // SAFETY: reading the stack pointer changes nothing; `nostack` says the
    // read neither pushes nor pops.
    unsafe { core::arch::asm!("mov {}, sp", out(reg) sp, options(nomem, nostack)) };
    let text = super::kernel_sections().text;
    let _ = writeln!(out, "  sp       {sp:#018x}");
    for i in 0..WALKED_WORDS {
        // SAFETY: the window starts at the faulting `sp` and climbs into frames
        // the trap's own callers built, which are mapped by definition.
        let word = unsafe { core::ptr::read_volatile((sp + i * 8) as *const usize) };
        if text.contains(&word) {
            let _ = writeln!(out, "  stack+{:#05x} {word:#018x}", i * 8);
        }
    }
}

/// FIQ or SError. Neither is enabled on this machine, so either one means an
/// interrupt was raised that nothing here asked for.
extern "C" fn unexpected() -> ! {
    claim_the_dump();
    let esr = system_register("esr");
    let elr = system_register("elr");
    let spsr = system_register("spsr");
    let mut out = pl011::Writer;
    let _ = writeln!(out, "\nEXCEPTION: FIQ or SError (neither is enabled)");
    let _ = writeln!(out, "  ESR_EL1  {esr:#018x} (EC {:#04x})", esr >> 26);
    let _ = writeln!(out, "  ELR_EL1  {elr:#018x}");
    let _ = writeln!(out, "  SPSR_EL1 {spsr:#018x}");
    halt()
}

/// A system register's encoding, packed the way Linux spells one in its
/// `sys_reg()`: `op0` in bits 14:15, `op1` in 11:13, `CRn` in 7:10, `CRm` in
/// 3:6 and `op2` in 0:2.
///
/// Every register this file names goes through it, so a constant here is
/// checkable against the architecture's own table (`CTR_EL0` is
/// `op0=3, op1=3, CRn=0, CRm=0, op2=1`) rather than against a bit pattern
/// someone hexed by hand - and the packing is not the instruction word's, it is
/// the kernel's, so it must not be confused with the `ISS` bits
/// [`sys64_register`] reads.
const fn sys_reg(op0: u32, op1: u32, crn: u32, crm: u32, op2: u32) -> u32 {
    (op0 << 14) | (op1 << 11) | (crn << 7) | (crm << 3) | op2
}

/// `CTR_EL0`, the cache type register: the register line size and the
/// cache-maintenance reach a JIT reads before it writes back the code it has
/// just made.
const SYS_CTR_EL0: u32 = sys_reg(3, 3, 0, 0, 1);

/// The five fields of the system register an [`EC_SYS64`] trap named, in the
/// architecture's own order - `(op0, op1, CRn, CRm, op2)` - decoded out of
/// `ESR_EL1`'s `ISS`.
///
/// The positions are the architecture's: for this class `ISS[21:20]` is `op0`,
/// `ISS[19:17]` is `op2`, `ISS[16:14]` is `op1`, `ISS[13:10]` is `CRn` and
/// `ISS[4:1]` is `CRm`. `op0` is read as a field rather than folded into one
/// comparison because it is also what tells the *form* of the instruction
/// apart: `0b11` is `MRS`/`MSR`, whose `ISS` bit 0 is the direction, and `0b01`
/// is the `SYS`/`SYSL` system-instruction form, where the same bit is the same
/// direction field - clear for the `SYS` spelling a `DC`/`IC` operation uses,
/// set for the `SYSL` spelling that reads a value out.
fn sys64_fields(esr: u64) -> (u32, u32, u32, u32, u32) {
    (
        ((esr >> 20) & 0x3) as u32,
        ((esr >> 14) & 0x7) as u32,
        ((esr >> 10) & 0xf) as u32,
        ((esr >> 1) & 0xf) as u32,
        ((esr >> 17) & 0x7) as u32,
    )
}

/// The system register an [`EC_SYS64`] trap named, packed by [`sys_reg`] so that
/// the comparison against a named register is an equality rather than a mask.
fn sys64_register(esr: u64) -> u32 {
    let (op0, op1, crn, crm, op2) = sys64_fields(esr);
    sys_reg(op0, op1, crn, crm, op2)
}

/// Whether an [`EC_SYS64`] trap was a *read* - `MRS`, or the `SYSL` spelling of a
/// system instruction. `ISS` bit 0; both write forms have it clear.
fn sys64_read(esr: u64) -> bool {
    esr & 1 != 0
}

/// A word for the instruction an [`EC_SYS64`] trap stopped, for a report that
/// has to say what arrived rather than only that something did. The two
/// register forms and the system-instruction form are told apart by `op0`, and
/// they are not interchangeable: a `SYS` is not an `MSR` and a report that
/// called it one would be a shape that looks like the truth.
fn sys64_form(esr: u64) -> &'static str {
    match sys64_fields(esr).0 {
        0b01 if sys64_read(esr) => "SYSL",
        0b01 => "SYS",
        0b11 if sys64_read(esr) => "MRS",
        0b11 => "MSR",
        _ => "system instruction",
    }
}

/// The register an [`EC_SYS64`] trap names: the instruction's `Rt`, `ISS[9:5]`.
/// A read puts its answer there and a `SYS` operation takes its operand from it;
/// 31 is `XZR`, which for a read answers nowhere and for an operand is zero.
fn sys64_rt(esr: u64) -> usize {
    ((esr >> 5) & 0x1f) as usize
}

/// The cache-maintenance operation an [`EC_SYS64`] trap is, when it is one: the
/// `CRm` of `SYS #3, C7, C<m>, #1`, whose other fields every member of the family
/// shares. `None` is therefore "not this family" rather than "not an
/// operation", and Linux keys its own `user_cache_maint_handler` on the same
/// `op0`/`op1`/`CRn`/`op2` shape.
fn sys64_cache_op(esr: u64) -> Option<u32> {
    let (op0, op1, crn, crm, op2) = sys64_fields(esr);
    (op0 == 0b01 && op1 == 0b011 && crn == 0b0111 && op2 == 0b001).then_some(crm)
}

/// `CTR_EL0` of this CPU, read at EL1 for the program whose EL0 read trapped.
///
/// Linux answers its `ctr_read_handler` from `arm64_ftr_reg_ctrel0`'s *user*
/// value, the sanitized form - which differs from the hardware's own only where
/// a system is heterogeneous (the `IminLine` a big.LITTLE machine has to agree
/// on) or carries one of the errata its workaround list names. This machine has
/// one CPU type and no such list, so the register's own value is the honest
/// answer rather than an approximation of it.
fn cache_type() -> u64 {
    let ctr: u64;
    // SAFETY: `CTR_EL0` is readable at EL1 with no side effects; it is the same
    // register the trapped instruction would have read had `SCTLR_EL1.UCT` let
    // it, and reading it here does not consume anything.
    unsafe {
        core::arch::asm!("mrs {}, ctr_el0", out(reg) ctr, options(nomem, nostack));
    }
    ctr
}

/// `DC CIVAC` - clean and invalidate the cache line the address names, to the
/// point of coherency.
///
/// Linux *promotes* the three clean-by-address operations a program may ask for
/// (`user_cache_maint_handler` answers `DC CVAU` and `DC CVAC` with `DC CIVAC`
/// as well): a clean to the point of unification is enough on the core that
/// wrote, and the point of coherency is what another core's fetch reads. The
/// trapped instruction is not re-executed - `SCTLR_EL1.UCI` is what stopped it,
/// and this runs the operation at an exception level that may.
fn cache_clean_invalidate(addr: usize) {
    // SAFETY: the address was checked against the running program's own tables
    // before this ran, so the translation cannot fault, and the instruction
    // reads and writes no memory - its whole effect is on caches. The program's
    // own `dsb`/`isb` are *not* gated by `UCI` and run at EL0 unchanged, so the
    // ordering of this against the caller's next fetch is its own business.
    unsafe {
        core::arch::asm!(
            "dc civac, {addr}",
            addr = in(reg) addr,
            options(nomem, nostack, preserves_flags),
        );
    }
}

/// `IC IVAU` - invalidate the instruction cache line the address names, inner
/// shareable: the operation the program asked for, issued unchanged at EL1.
fn instruction_cache_invalidate(addr: usize) {
    // SAFETY: as [`cache_clean_invalidate`]. `IC IVAU` is inner-shareable by
    // definition, so nothing is weakened by running it here.
    unsafe {
        core::arch::asm!(
            "ic ivau, {addr}",
            addr = in(reg) addr,
            options(nomem, nostack, preserves_flags),
        );
    }
}

/// Step the frame past the instruction a trap stopped, which is the one the
/// program resumes *on*: `ELR_EL1` holds the trapped instruction itself rather
/// than the one after it. (The `svc` path needs no such step - the architecture
/// already leaves `ELR_EL1` *past* a supervisor call, which is exactly the
/// asymmetry this exists for.)
fn skip(pc: &mut u64) {
    *pc += 4;
}

/// Hand `sig` to the EL0 program this trap interrupted, or end it if a handler
/// cannot be entered from here.
///
/// The second half is what this machine used to do unconditionally: every
/// refused EL0 fault ended in `die_of_fatal_signal`, so a `SIGSEGV` handler or a
/// tracer that had to see the stop never ran at all, and a program that computed
/// rather than called could not be interrupted by its own fault either
/// (`docs/notes/` §6.164 recorded x86_64's version of the same hole; §6.165 is
/// this machine's).
///
/// A trap from EL0 already has every register on the kernel stack, saved by the
/// stub that called [`el0_sync`], so the conditional frame a handler needs can be
/// laid over it here - that is `deliver_at_trap`, the same door the timer
/// interrupt uses (`docs/notes/` §2.13). When it answers `false` the signal is
/// still pending and its disposition is the default one, so the honest end is
/// the death Linux would have reached anyway.
///
/// It returns **only** when a handler's frame is installed, so every caller
/// answers the stub with `return 0`: a non-zero answer means "the frame is dead,
/// leave for the kernel", which is the opposite of what a delivery asks for.
///
/// A **traced** task is offered to its tracer first, and that offer outranks this
/// one: `fault_stop` parks the task for the stop, and when the tracer passes the
/// signal on it answers `false` so the ordinary course below runs.
fn deliver_or_die(frame: &mut UserFrame, sig: u8) {
    // **A traced task's fault is its tracer's stop before it is the program's
    // death**, and the order matters: the tracer chooses whether the signal is
    // passed on at all. This is the same offer x86_64's `rust_page_fault` and
    // `rust_trap` make (`docs/notes/07-chromium-analysis.md` §4u, §4v); it was
    // missing here, so a traced fault on this machine went straight to the
    // handler-or-death choice and a tracer never saw the stop - `t-ptrace-fault-
    // stop` failed four of its six claims on this arm with the fault arriving as
    // an exit.
    //
    // The frame is this machine's `UserFrame`, which is also what its gate frame
    // takes, so the seam's own `capture_trap_regs`/`restore_trap_regs` pair
    // serves it unchanged.
    if crate::hal::kernel::fault_stop(core::ptr::from_mut(frame).cast::<()>(), sig) {
        return;
    }
    #[cfg(mpos_signal_frame)]
    {
        if crate::hal::kernel::deliver_at_trap(core::ptr::from_mut(frame).cast::<()>()) {
            return;
        }
    }
    // The process, not this thread: Linux's fatal signal with no handler ends
    // the whole group (`docs/notes/` §6.77b).
    crate::hal::kernel::die_of_fatal_signal(sig);
}

/// What [`el0_sys`] did with a trapped system instruction.
enum Sys64Answer {
    /// The instruction is answered: the frame carries the value or the effect,
    /// and the program resumes at the instruction after it.
    Answered,
    /// The program named an address its own tables do not map. Linux answers a
    /// maintenance fault with `arm64_notify_segfault`, and so does this: a
    /// `SIGSEGV` for the address, which is all a flush that cannot happen can be
    /// told.
    Segv(usize),
    /// This kernel has no answer for the instruction: `SIGILL`, which is what
    /// Linux's `do_el0_sys` delivers when its own table falls through to
    /// `do_el0_undef`.
    Illegal,
}

/// A trap from EL0 that is a *system instruction* rather than a fault: the
/// machine's own answer to one, applied to the frame the program resumes from.
///
/// Linux's `do_el0_sys` (`arch/arm64/kernel/traps.c`) walks a table of traps, and
/// the two rows below are its first two. That is a measurement rather than a
/// reading of it: on this machine both arrive from one code flush, seconds
/// apart. `llvmpipe`'s startup on the desktop image died first on an EL0 read of
/// `CTR_EL0` - Linux's `ctr_read_handler`, the register a flush sizes itself
/// from - and with that answered, the next trap was the `DC CVAU` the same flush
/// issues with it (`user_cache_maint_handler`), measured as
/// `ESR 0x6212dc56` = `SYS #3, C7, C11, #1`. Both are `t-el0-sysreg`'s subject.
///
/// What is deliberately not here is named, because a gap in this shape arrives
/// as a `SIGILL` and not as silence: the `CNTVCT_EL0`/`CNTFRQ_EL0` and `CPUID`
/// reads Linux's table also answers; `DC ZVA`, which Linux refuses here too (it
/// is a memory write gated by `SCTLR_EL1.DZE`, and Linux's table has no row for
/// it either); and `DC CVAP`/`DC CVADP`, the point-of-persistence pair, which
/// Linux *does* answer and this kernel refuses - they need `FEAT_DPB`, and an
/// EL1 spelling of an operation the CPU does not implement is an undefined
/// instruction, which this machine answers by stopping. A refusal is the honest
/// and the safe answer there, and it is `docs/uapi/` §5.2's named gap.
fn el0_sys(esr: u64, frame: &mut UserFrame) -> Sys64Answer {
    if sys64_read(esr) && sys64_register(esr) == SYS_CTR_EL0 {
        let rt = sys64_rt(esr);
        if rt < 31 {
            frame.x[rt] = cache_type();
        }
        skip(&mut frame.pc);
        return Sys64Answer::Answered;
    }
    if let Some(op) = sys64_cache_op(esr) {
        let rt = sys64_rt(esr);
        let addr = if rt < 31 { frame.x[rt] as usize } else { 0 };
        if !super::paging::user_page_present(addr) {
            return Sys64Answer::Segv(addr);
        }
        match op {
            // `DC CVAC` (10), `DC CVAU` (11) and `DC CIVAC` (14), each promoted.
            10 | 11 | 14 => cache_clean_invalidate(addr),
            // `IC IVAU` (5).
            5 => instruction_cache_invalidate(addr),
            // `DC ZVA` (4), `DC CVAP`/`CVADP` (12/13) and anything else `CRm`
            // can hold.
            _ => return Sys64Answer::Illegal,
        }
        skip(&mut frame.pc);
        return Sys64Answer::Answered;
    }
    Sys64Answer::Illegal
}

/// A `svc` from EL0: the gate every system call on this machine comes through.
///
/// What this stage's gate answers is the kernel's own default and one call that
/// ends a program. A number nothing recognises is `-ENOSYS`, which is not a
/// placeholder: it is the same honest refusal the x86_64 dispatch's
/// `_ => ENOSYS` arm makes, and answering it *before* there is a table is right
/// for the reason that rule exists - a caller told "not here" goes down its own
/// fallback, while one told "done" stops asking.
///
/// `exit_group` it does answer, because a program that has finished has to be
/// able to say so, and because leaving is the one thing a refusal cannot
/// express. What that leaves undone is stage 6's next piece rather than
/// something this hides: choosing the next task, and giving the exiting one
/// away.
///
/// Answers zero to resume the program with the frame as the gate left it, and
/// non-zero to leave for the kernel - in which case the frame is dead, and the
/// value is the exit status [`context::leave_for_kernel`] has already arranged
/// to deliver.
extern "C" fn el0_sync(frame: *mut UserFrame) -> u64 {
    // The task's debug slots go into the CPU before any return to EL0 from here
    // too: a tracer's `SETREGSET` may have changed them while the task was
    // stopped, and this is the door every EL0 exception and system call returns
    // through. `sync_debug_regs` caches by slot, so the answer is one load when
    // nothing changed.
    crate::hal::kernel::sync_debug_regs();
    // SAFETY: the stub above passes the address of the frame it just saved, and
    // `context.rs`'s offset asserts are what make that frame a `UserFrame`.
    // Nothing else writes it while this runs, and the core is single.
    let frame = unsafe { &mut *frame };

    // The class is read first and everything else depends on it, because it is
    // the one field of `ESR_EL1` whose meaning does not depend on itself. A trap
    // from EL0 that is not an `svc` arrives in three shapes, and they are
    // answered in the order the machine is surest about: a system instruction
    // the hardware traps and this kernel can answer ([`el0_sys`]), a page fault
    // the program's own mapping can resolve, and - what is left - a fault in the
    // program, which this kernel has no way to tell it about yet, so it says so
    // and stops rather than resuming into the same fault.
    let esr = system_register("esr");
    let class = esr >> 26;
    // The page-fault half is what x86's twin `page_fault` answers - the three
    // faults that are not the program's error, which are a copy-on-write write
    // after a `fork`, a page of an anonymous mapping never yet touched, and a
    // push past the end of the mapped stack - by taking the page from the
    // allocator and letting the instruction retry. These run on aarch64
    // through the same arch-neutral resolvers (`hal::kernel`), so a real program
    // (a libc's larger stack, its thread arena, a `fork`'s COW page) can grow its
    // memory the way the 142 x86 musl tests already do. Any fault left after them
    // is the program's own error; Linux's answer is `SIGSEGV`, whose default action
    // is death - delivered here as the process exiting with `-11` through
    // `die_of_fatal_signal`, which is what the aarch64 signal-frame path would
    // end at anyway, so it is the honest answer,
    // not a stub that resumes into the same fault forever. Before `sched::started()`
    // (the bring-up EL0 probe) there is no task or VMA to resolve against, so those
    // traps stay fatal.
    if class != EC_SVC_FROM_AARCH64 {
        // Not a system call: a fault or an instruction trap on the task's own
        // stack. The guard scopes the trap rule to this block, so the `svc`
        // arm below - which may block - is not marked.
        let _irq = crate::hal::irqctx::IrqContext::enter();
        // A software step is a stop for the tracer, not a fault for the program.
        // The debug unit raises it *after* the stepped instruction, with `ELR_EL1`
        // holding the next one to execute - which is the same "the tracee is about
        // to run this" the x86_64 twin's `#DB` reports, so the frame parks as it is.
        // The frame's `SS` is cleared because `SPSR_EL1` keeps the bit the trap
        // took: a resume that did not want another step (`PTRACE_CONT`) must not
        // make one. An untraced program has no `stop` to park at, and the honest
        // answer there is to carry on - the step is the kernel's own arming, and
        // with `SS` cleared below it cannot arrive again.
        if class == EC_SOFTWARE_STEP {
            frame.pstate &= !(1 << 21);
            if crate::hal::kernel::started()
                && crate::hal::kernel::step_trap(frame as *mut UserFrame as *mut ())
            {
                return 0;
            }
            return 0;
        }
        // A `BRK` is the twin of x86_64's `int3`. A tracer-planted one is the
        // tracer's breakpoint stop, and the frame parks as it is: `ELR_EL1`
        // names the `brk` **itself** (the arm's preferred return address is the
        // instruction that trapped, so a handler can step over it), which is
        // what the measured frame showed - `pc` on the patched address, not
        // past it - and what a debugger expects: restore the instruction and
        // continue, and it re-executes. x86_64's `int3` saves the *following*
        // address instead, which is the one machine-shaped difference between
        // the two twins. A program's own `brk #0` is `SIGTRAP` to the program,
        // which is the row `FaultKind::Breakpoint` maps to.
        if class == EC_BREAKPOINT && crate::hal::kernel::started() {
            if crate::hal::kernel::tracing_self()
                && crate::hal::kernel::step_trap(frame as *mut UserFrame as *mut ())
            {
                return 0;
            }
            let sig = crate::hal::kernel::send_fault_signal(
                crate::hal::kernel::FaultKind::Breakpoint,
                0,
                frame.pc as usize,
            );
            deliver_or_die(frame, sig);
            return 0;
        }
        // A hardware breakpoint or watchpoint a tracer armed through
        // `PTRACE_SETREGSET`'s `NT_ARM_HW_BREAK`/`NT_ARM_HW_WATCH` fired. The
        // record is Linux arm64's `TRAP_HWBKPT` row: a watchpoint's `si_addr`
        // is the address in `FAR_EL1` (the access that matched `DBGWVR`), an
        // execution breakpoint's is the instruction itself. With a tracer the
        // same service the x86_64 `#DB` door calls parks the tracee and wakes
        // the tracer; without one the program is handed the signal.
        if (class == EC_HW_BREAK_LOWER
            || class == EC_HW_BREAK_LOWER + 1
            || class == EC_WATCH_LOWER
            || class == EC_WATCH_LOWER + 1)
            && crate::hal::kernel::started()
        {
            if crate::hal::kernel::tracing_self()
                && crate::hal::kernel::debug_trap(frame as *mut UserFrame as *mut ())
            {
                return 0;
            }
            let addr = if class == EC_WATCH_LOWER || class == EC_WATCH_LOWER + 1 {
                system_register("far") as usize
            } else {
                frame.pc as usize
            };
            let sig = crate::hal::kernel::send_fault_signal(
                crate::hal::kernel::FaultKind::HwBreakpoint,
                addr,
                frame.pc as usize,
            );
            deliver_or_die(frame, sig);
            return 0;
        }
        // An undefined instruction or an illegal execution state: Linux's
        // arm64 `do_undefinstr` row - `SIGILL` with `ILL_ILLOPC`, `si_addr`
        // the instruction itself. The frame is not moved: the faulting
        // address *is* the instruction, and a handler that means to continue
        // must step over it, exactly as x86_64's `#UD` child does with its
        // two bytes (`t-trap-at-trap`'s arm pins the same contract).
        if (class == EC_UNKNOWN_INSN || class == EC_ILLEGAL_STATE) && crate::hal::kernel::started()
        {
            let sig = crate::hal::kernel::send_fault_signal(
                crate::hal::kernel::FaultKind::InvalidOpcode,
                0,
                frame.pc as usize,
            );
            deliver_or_die(frame, sig);
            return 0;
        }
        // Before the scheduler the bring-up EL0 probe is the only EL0 code there
        // is, and the halt at the end of this branch says more about a trap than
        // a signal nobody could receive.
        // The machine's own answers come first, and they need no task: a trapped
        // system instruction is decoded, answered and skipped, and the scheduler
        // has nothing to do with either half.
        if class == EC_SYS64 {
            let answer = el0_sys(esr, frame);
            if let Sys64Answer::Answered = answer {
                return 0;
            }
            // Both failures are the program's own, and the report that names one
            // needs a task to name it to: before `sched::started()` the bring-up
            // EL0 probe is the only caller there is, and the halt report at the
            // end of this branch says more about a trap than either line here
            // could.
            if crate::hal::kernel::started() {
                match answer {
                    // Linux's `arm64_notify_segfault`: the flush named an
                    // address this space does not map.
                    Sys64Answer::Segv(addr) => {
                        crate::hal::kernel::kprintln!(
                            "user fault at {addr:#x}: an EL0 cache maintenance \
                             instruction named it and this space does not map it \
                             (pc {:#x}, ESR {esr:#x})",
                            frame.pc
                        );
                        // A page fault in Linux's sense - an address this space
                        // does not map - so it takes the page-fault row:
                        // `SIGSEGV` with the code the *mapping* answers, which
                        // is `SEGV_MAPERR` here because nothing describes it
                        // (`docs/notes/` §6.162, §6.165).
                        let sig = crate::hal::kernel::send_fault_signal(
                            crate::hal::kernel::FaultKind::Page,
                            addr,
                            frame.pc as usize,
                        );
                        deliver_or_die(frame, sig);
                        return 0;
                    }
                    // `SIGILL`, Linux's answer to a trap its own table has no
                    // row for (`do_el0_sys` falls through to `do_el0_undef`) -
                    // not the `SIGSEGV` a bad address gets. The register is
                    // named because it is the whole of what the report can say:
                    // there is no faulting address here, and `FAR_EL1` still
                    // holds whichever page fault came last, so printing it would
                    // be an invented answer.
                    _ => {
                        crate::hal::kernel::kprintln!(
                            "user fault: unhandled {} of system register {:#06x} \
                             at pc {:#x} (ESR {esr:#x})",
                            sys64_form(esr),
                            sys64_register(esr),
                            frame.pc
                        );
                        // `SIGILL`, and `si_addr` is the instruction itself -
                        // there is no faulting *address* here, and `FAR_EL1`
                        // still holds whichever page fault came last, so
                        // carrying it would be an invented answer. The row is
                        // the one an `#UD` takes on x86_64, which is why the
                        // kind is `InvalidOpcode` and the record's address is
                        // the saved `rip`.
                        let sig = crate::hal::kernel::send_fault_signal(
                            crate::hal::kernel::FaultKind::InvalidOpcode,
                            0,
                            frame.pc as usize,
                        );
                        deliver_or_die(frame, sig);
                        return 0;
                    }
                }
            }
        }
        if crate::hal::kernel::started() {
            let addr = system_register("far") as usize;
            let is_write = match class {
                // `WnR` is bit 6 of the Data Abort ISS. Reading bit 7 made every
                // fault look like a read, which meant `resolve_cow_fault` was
                // never reached: a `fork`/`clone` child's first write to a page
                // it shares went to SIGSEGV instead of being split.
                EC_DATA_ABORT_EL0 => (esr >> 6) & 1 != 0,
                EC_INSTR_ABORT_EL0 => false,
                _ => false,
            };
            // The fourth answer is a fact about the *object* rather than about
            // the access, and Linux's answer to it is `SIGBUS`/`BUS_ADRERR`
            // rather than the `SIGSEGV` a refusal becomes: a page wholly past
            // the end of a mapped file (`docs/notes/` §6.201, measured on
            // 7.2.11). It is carried to the delivery below in this flag because
            // everything between - the stack growth, the report, the tracer's
            // stop - is the same work for both and only the signal differs.
            let mut object_end = false;
            // The same position with a different fact: the page is in the
            // object and its read failed (`docs/BUGS.md` BUG-001). The
            // delivery below treats both as `SIGBUS`.
            let mut read_failed = false;
            if class == EC_DATA_ABORT_EL0 || class == EC_INSTR_ABORT_EL0 {
                if is_write && crate::hal::kernel::resolve_cow_fault(addr) {
                    return 0; // The COW page split; the instruction retries.
                }
                match crate::hal::kernel::resolve_anon_fault(addr, is_write) {
                    // A demand-paged anon page now backs the address.
                    crate::hal::kernel::FaultAnswer::Resolved => return 0,
                    crate::hal::kernel::FaultAnswer::Refused => {}
                    crate::hal::kernel::FaultAnswer::ObjectEnd => object_end = true,
                    crate::hal::kernel::FaultAnswer::ReadFailed => read_failed = true,
                    // The machine, not the address: no frame for this process's
                    // own page. Linux's measured answer is the OOM kill
                    // (`docs/notes/` §8.0); the `EXCEPTION: synchronous` halt
                    // below is what that used to reach.
                    crate::hal::kernel::FaultAnswer::OutOfMemory => {
                        crate::hal::kernel::out_of_memory()
                    }
                }
                if crate::hal::kernel::resolve_stack_growth(addr) {
                    return 0; // The stack grew over the faulting address.
                }
            }
            // Not resolvable: an unhandled SIGSEGV is the task's death. `sp` is
            // printed because a fault 16 bytes below it is a stack push and one
            // far from it is a wild pointer, and telling those apart from the
            // address alone is guesswork.
            // Linux's own line, in Linux's shape (`docs/notes/` §6.73). The
            // `error` column is `ESR_EL1`'s fault status field on this machine,
            // which is what Linux's arm64 port prints there too: the two
            // machines' fault words are different vocabularies and the column
            // is the machine's, not a shared code.
            crate::hal::kernel::report_user_fault(
                addr,
                frame.pc as usize,
                frame.sp as usize,
                ((esr >> 6) & 0x3f) as usize,
            );
            let mut mp: u64;
            let mut tb: u64;
            unsafe {
                core::arch::asm!("mrs {}, mpidr_el1", out(reg) mp, options(nomem, nostack));
                core::arch::asm!("mrs {}, ttbr0_el1", out(reg) tb, options(nomem, nostack));
            }
            let cc = mp & 0xff;
            let walk = super::paging::translate(addr);
            crate::hal::kernel::kprintln!(
                "user fault at {addr:#x} (ESR {esr:#x}, pc {:#x}, sp {:#x}, core {cc}, ttbr0 {tb:#x}, walk {walk:?})",
                frame.pc,
                frame.sp
            );
            // The machine's word for what happened becomes the kernel's, and
            // the kernel queues the ABI record: a data or instruction abort is a
            // page fault (`FaultKind::Page`), whose `si_code` asks whether a
            // mapping describes the address - the same question x86_64's `#PF`
            // path asks, answered by the same `sched::vma_prot_at`. Every other
            // EL0 class (an unallocated exception, a trapped `MSR`, a
            // breakpoint) has no ABI signal of its own and lands in `Other`,
            // which is `SIGSEGV`/`SI_KERNEL` - the honest bucket for a trap
            // whose meaning this port does not claim to know.
            let kind = if object_end {
                crate::hal::kernel::FaultKind::ObjectEnd
            } else if read_failed {
                crate::hal::kernel::FaultKind::ReadFailed
            } else {
                match class {
                    EC_DATA_ABORT_EL0 | EC_INSTR_ABORT_EL0 => crate::hal::kernel::FaultKind::Page,
                    _ => crate::hal::kernel::FaultKind::Other,
                }
            };
            let sig = crate::hal::kernel::send_fault_signal(kind, addr, frame.pc as usize);
            deliver_or_die(frame, sig);
            return 0;
        }
        let mut out = pl011::Writer;
        let _ = writeln!(out, "\nEXCEPTION: from EL0, and not a system call");
        let _ = writeln!(out, "  ESR_EL1  {esr:#018x} (EC {class:#04x})");
        let _ = writeln!(out, "  pc       {:#018x}", frame.pc);
        let _ = writeln!(out, "  pstate   {:#018x}", frame.pstate);
        let _ = writeln!(out, "  FAR_EL1  {:#018x}", system_register("far"));
        halt()
    }

    // `pc` is *not* moved past the `svc`, and that is the architecture's answer
    // rather than an omission: for a Supervisor Call, `ELR_EL1` already holds the
    // address of the instruction *after* it, so the frame the gate is handed
    // resumes where the program meant to carry on. Measured before it was
    // believed - the first run of this check advanced by four anyway, the trace
    // showed the trap reporting `pc` one instruction past the `svc`, and the
    // program's very next instruction was skipped as a result. A gate that
    // advanced *and* a machine that did not would run the `svc` twice.
    //
    // This is the one place the x86_64 twin is shaped differently rather than
    // merely spelled differently: there `rcx` holds the same "after" address and
    // the ABI's `SA_RESTART` rewind is what subtracts the two bytes back.

    // `x8` is the number and `x0`..`x5` the arguments on AArch64, where the
    // x86_64 this kernel was written for puts the number in `rax`.
    let number = frame.x[8];

    // Two contexts share this gate, and the difference is measured, not styled:
    // the bring-up EL0 probe (`check_el0`) enters EL0 straight from the boot code
    // *before* `sched::init`, so there is no current task; every real program
    // runs after the scheduler started and has one. `dispatch` opens on a
    // scheduler read (`current_is_seccomp_strict`), so before `sched::started()`
    // there is nothing for it to answer from - routing the probe would panic.
    // The probe is therefore served here inline: it answers `exit_group` (leaving
    // is the one thing a refusal cannot express, and the check's program ends on
    // it) and refuses every other number with `ENOSYS`. That is the same honest
    // answer the shared table's `_ => ENOSYS` gives, so the EL0 check still
    // reads `-ENOSYS` back for its unassigned number.
    if !crate::hal::kernel::started() {
        if number == NR_EXIT_GROUP {
            let code = frame.x[0];
            // SAFETY: reached only from the EL0 vector, and only a machine that
            // got here through `context::enter_user` can take a lower-EL trap at
            // all.
            unsafe { context::leave_for_kernel(code) }
        }
        frame.x[0] = mpos_err::ENOSYS as u64;
        return 0;
    }

    // A running task: defer to the kernel's own syscall table - the one dispatch
    // every machine shares. On aarch64 that answers the ported core handlers
    // (`read`/`write`/`openat`/`close`/`getpid`/`brk`/`mmap`/`exit_group`/...) and
    // every family this stage has not ported (signals, ptrace, sockets, device
    // ioctls, `execve`'s return-frame patch) falls to `dispatch`'s `_ => ENOSYS`.
    // The frame pointer travels because a few handlers take it, though the ones
    // that would *read* it as a register frame are gated off aarch64 until the
    // signal/ptrace stage lands; a handler reachable here never looks at it.
    let args = [
        frame.x[0] as usize,
        frame.x[1] as usize,
        frame.x[2] as usize,
        frame.x[3] as usize,
        frame.x[4] as usize,
        frame.x[5] as usize,
    ];
    // AArch64 returns a result in `x0` and an error as a negated errno, which is
    // already what the `err` crate's constants are - so no translation happens
    // anywhere, and the *slot* is not written here either. That is the machine's
    // answer rather than an omission: `x0` is the result slot *and* the
    // register a handler is handed its signal number in, and the delivery at
    // the end of this call rewrites the frame. `linux_dispatch` puts the result
    // where it belongs (`hal::Gate::set_result`) before any handler is entered,
    // so a write here would land on top of a handler's first argument -
    // measured: every aarch64 handler ran with `x0 = 0` until it moved.
    // SAFETY: the frame is the one this vector just saved the trap into.
    // The gate is the machine's longest unbounded masked stretch, so its span
    // is what the IF=0-stretch instrument measures (`sched::latency`): stamp
    // at entry, fold at exit. Two clock reads in the gate, no lock - and
    // neither touches `x0`, which is both the result slot and a handler's
    // first argument.
    crate::hal::kernel::note_syscall_enter();
    let _ = unsafe {
        crate::hal::kernel::dispatch_syscall(
            number,
            args,
            true,
            core::ptr::from_mut(frame).cast::<()>(),
        )
    };
    crate::hal::kernel::note_syscall_exit();
    0
}

/// Whether this core would take an interrupt right now: the `I` bit of `DAIF`,
/// clear when IRQs are enabled.
pub fn interrupts_enabled() -> bool {
    let daif: u64;
    // SAFETY: `DAIF` is a readable system register; reading it has no side
    // effects. Bit 7 is `I`.
    unsafe {
        core::arch::asm!("mrs {}, daif", out(reg) daif, options(nomem, nostack));
    }
    daif & (1 << 7) == 0
}

/// Let the core take interrupts.
pub fn enable_interrupts() {
    // SAFETY: `daifclr` with the 4-bit field `#2` clears `I` (bit 1 of the
    // field), which is the interrupt mask this kernel wants open.
    unsafe {
        core::arch::asm!("msr daifclr, #2", options(nomem, nostack));
    }
}

/// Block the core from taking interrupts: set `DAIF.I`.
pub fn disable_interrupts() {
    // SAFETY: the inverse of `enable_interrupts`'s `daifclr, #2`.
    unsafe {
        core::arch::asm!("msr daifset, #2", options(nomem, nostack));
    }
}

/// Wait for the next interrupt and return with interrupts masked - the idle path
/// a scheduler parks an exhausted core on.
///
/// The mask on the way out is the whole contract: a task woken by this must find
/// interrupts off so it does not get preempted mid-resume, and `wfi` returning is
/// not itself a guarantee one is masked off after. This is `enable; wfi; disable`
/// where x86_64's is `sti; hlt; cli`.
pub fn idle_once() {
    enable_interrupts();
    // SAFETY: `wfi` parks the core until an interrupt (or an event); it has no
    // other side effect. Interrupts stay on: the boot's poll loops continue
    // unmasked once the wait ends.
    unsafe {
        core::arch::asm!("wfi", options(nomem, nostack));
    }
}

pub fn idle() {
    enable_interrupts();
    // SAFETY: `wfi` parks the core until an interrupt (or an event); it has no
    // other side effect and is exactly what the boot's `halt` loop already uses.
    unsafe {
        core::arch::asm!("wfi", options(nomem, nostack));
    }
    disable_interrupts();
}

/// `CPACR_EL1`, read fresh - the register that decides who may use the FPU/SIMD.
pub fn cpacr() -> u64 {
    let value: u64;
    // SAFETY: `CPACR_EL1` is readable at EL1 with no side effects.
    unsafe {
        core::arch::asm!("mrs {}, cpacr_el1", out(reg) value, options(nomem, nostack));
    }
    value
}

/// Give EL0 access to the FPU/SIMD registers by setting `CPACR_EL1.FPEN` to
/// `0b11` (full access at EL1 and EL0), then an `isb` so the new permissions
/// cover the next instruction.
///
/// Without this an EL0 program's first FP instruction traps at EL1, and a user
/// program that uses `neon` - which is almost every optimized one - faults before
/// it can do anything. x86_64's twin sets `CR4.OSFXSR`/`OSXMMEXCPT` and clears
/// `CR0.TS`; the requirement ("userland expects the kernel to have turned the FPU
/// on") is the same, the register is not.
pub fn enable_user_simd() {
    const FPEN: u64 = 0b11 << 20;
    let value = cpacr() | FPEN;
    // SAFETY: writing `CPACR_EL1` back with only `FPEN` added is a plain system-
    // register write at EL1; the other fields (`ZEN`, `TTA`, ...) are preserved by
    // read-modify-write rather than clobbered. The `isb` after it is the
    // architecture's requirement for a control-register change to take effect on
    // the following instruction stream.
    unsafe {
        core::arch::asm!(
            "msr cpacr_el1, {value}",
            "isb",
            value = in(reg) value,
            options(nomem, nostack),
        );
    }
}

/// `TPIDR_EL0`, read fresh - the thread pointer an EL0 program's TLS accesses
/// resolve against, the aarch64 counterpart of x86_64's `%fs` base.
pub fn thread_pointer() -> usize {
    let value: usize;
    // SAFETY: `TPIDR_EL0` is readable at EL1 with no side effects; it is the
    // register `check_cpu`'s successor writes a sentinel into and reads back.
    unsafe {
        core::arch::asm!("mrs {}, tpidr_el0", out(reg) value, options(nomem, nostack));
    }
    value
}

/// Point the core's thread pointer at `base`, giving EL0 the base its TLS
/// relocations add to. x86_64's twin writes `IA32_FS_BASE`; the register name is
/// the machine's, which is why it reaches the scheduler as `hal::set_thread_pointer`
/// rather than as a raw `msr` in `sched`.
pub fn set_thread_pointer(base: usize) {
    // SAFETY: a plain system-register write at EL1; `TPIDR_EL0` has no
    // architectural side effect beyond becoming the value an `mrs` reads back.
    unsafe {
        core::arch::asm!("msr tpidr_el0, {base}", base = in(reg) base, options(nomem, nostack));
    }
}

/// `SP_EL1`, read fresh - the stack pointer the kernel is running on.
///
/// `sp` rather than `SP_EL0`: the kernel runs at `EL1h` (`SPSel` selects
/// `SP_EL1`), so this is the live stack and the one a report about stack use
/// wants. x86_64's twin reads `rsp`.
pub fn stack_pointer() -> usize {
    let value: usize;
    // SAFETY: reading the stack pointer has no side effects.
    unsafe {
        core::arch::asm!("mov {}, sp", out(reg) value, options(nomem, nostack));
    }
    value
}
