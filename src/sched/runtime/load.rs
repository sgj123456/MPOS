use super::BOOT_SLOT;
use super::INIT_PID;
use super::SCHED_ID;
use super::STARTED;
use super::USER_STACK_PAGES;
use super::child_exit::write_user_of_at;
use super::child_exit::{drop_retired, task_entry};
use super::child_mm::Mm;
use super::child_signal::current_identity;
use super::procfs::current_cwd;
use super::task::{
    Identity, Layout, Redirect, SpawnError, Stack, TIMER_SLOTS, Task, Tracing, current, new_layout,
    scheduler_loop, with_table,
};
use crate::abi::default_rlimits;
use crate::hal;
use crate::hal::AddressSpace;
use crate::mm::elf::{self, Image, Source};
use crate::mm::vm::{MapError, MapFlags, Mapping};
use crate::mm::vma::{ArgBounds, ImageBounds, MappedRange, RangeFile, Vma, VmaKind, merge_ranges};
use crate::mm::{self, PAGE_SIZE, pframe};
use crate::sched::policy::{ARGS_BYTES_MAX, ARGV_MAX};
use crate::sched::policy::{Priority, TaskId};
use crate::sched::signal;
use crate::vfs::file::FdTable;
use alloc::string::String;
use alloc::sync::Arc;
use alloc::vec::Vec;
use core::sync::atomic::Ordering;

/// Twenty (type, value) pairs, `AT_NULL` included. Sixteen was the count before
/// `rseq`'s feature pair (`AT_RSEQ_FEATURE_SIZE`/`AT_RSEQ_ALIGN`) joined the
/// block - and the block must hold every entry [`auxv`] writes, or an exec
/// scribbles past the initial stack it reserved.
///
/// `auxv` writes **eighteen** pairs (thirty-six words) today, so the last two
/// words of this reservation are slack. That is the safe direction - a pair more
/// would still fit - but the margin is four words, not two: `tests::`'s
/// `auxv_writes_no_more_pairs_than_it_reserved` counts the pairs against this
/// constant so that adding a pair without raising the reservation fails a host
/// test instead of scribbling on a booted machine.
const AUXV_WORDS: usize = 40;

/// The (type, value) pairs [`auxv`] actually writes, `AT_NULL` included.
///
/// A constant rather than a count read off the function, because the failure it
/// guards is silent: one pair more than [`AUXV_WORDS`] allows and the write runs
/// off the end of the block `initial_stack_rsp` reserved, which on a booted
/// machine is a scribbled initial stack and not a failed assertion. Keeping the
/// two numbers adjacent and asserted makes adding an entry a **host** failure.
///
/// It is asserted against [`AUXV_WORDS`], not against a remembered total: the
/// doc comment above says "twenty pairs" from the era before `rseq`, and the
/// count is eighteen today - which is exactly how a reservation and its writer
/// drift apart when only one of them is edited.
const AUXV_PAIRS: usize = 19;

const _: () = assert!(
    AUXV_PAIRS * 2 <= AUXV_WORDS,
    "auxv writes more pairs than the initial stack reserved for them"
);

pub(crate) fn initial_stack_rsp(
    argv: &[String],
    env: &[String],
    exe: &str,
    stack_top: usize,
) -> Option<usize> {
    let arg_bytes: usize = argv.iter().map(|s| s.len() + 1).sum();
    let env_bytes: usize = env.iter().map(|s| s.len() + 1).sum();
    // The AT_EXECFN string: its own copy when the caller knows the path,
    // nothing extra when argv[0] can serve, a lone NUL when neither exists.
    let execfn_bytes: usize = if !exe.is_empty() {
        exe.len() + 1
    } else if argv.is_empty() {
        1
    } else {
        0
    };
    if argv.len() > ARGV_MAX || arg_bytes + env_bytes + execfn_bytes > ARGS_BYTES_MAX {
        return None;
    }
    let argc = argv.len();
    let envc = env.len();
    // argc, argv[0..argc] + NULL, envp[0..envc] + NULL, auxv.
    let words_bytes = (1 + argc + 1 + envc + 1 + AUXV_WORDS) * size_of::<usize>();
    // 16 bytes of random data for the AT_RANDOM auxv entry.
    let random_bytes = 16usize;
    let total = words_bytes + random_bytes + arg_bytes + env_bytes + execfn_bytes;
    let rsp = (stack_top - total) & !15;
    // The block has to land on the pages the loader maps. Everything below
    // them is demand-paged, and the fault that would claim one has nothing to
    // fault on yet: the program has not started. Linux bounds the block by
    // `ARG_MAX` and lets it span pages; this is the same shape at the size of
    // the stack a program starts with.
    (stack_top - rsp <= USER_STACK_PAGES * PAGE_SIZE).then_some(rsp)
}

/// Fill the initial stack page with the argument block [`initial_stack_rsp`]
/// laid out: random bytes and strings at the top, auxv, envp and argv
/// pointers and `argc` below them.
///
/// # Safety
///
/// The frame must back the pages between `loaded.stack_top` and the `user_rsp`
/// [`initial_stack_rsp`] computed from the same `argv` and `env` - the two are
/// one layout, and a block written against a different stack top lands in
/// whichever pages *that* layout mapped.
///
/// `exe` is the execution path the `AT_EXECFN` entry points at, the string a
/// libc derives `progname` from by scanning it for NUL. It must be
/// NUL-terminated somewhere in the block: an `argv`-empty spawn with no path
/// of its own falls back to an empty string, never to the random bytes, or
/// the scan walks off the stack.
pub(crate) fn write_arg_block(
    root: usize,
    user_rsp: usize,
    argv: &[String],
    env: &[String],
    exe: &str,
    loaded: &mut Loaded,
) {
    // The block is built here and copied to the user stack in one piece. It
    // may span pages - a *program* is not a pathname, and a completion helper
    // handing a subprocess a few kilobytes of script is an ordinary thing for
    // it to do - while the stack's pages are separate frames, so a writer that
    // reaches them through one page's worth of bytes can only place a block
    // that fits in one. The kernel's own memory has no such shape, and
    // [`write_user_of`] resolves a page at a time on the way across.
    //
    // The address space is named by its root rather than taken as "the
    // current one": a task being spawned is not running yet, so its stack is
    // not the stack the kernel is on.
    let total = loaded.stack_top - user_rsp;
    let mut block = alloc::vec![0u8; total];
    let base = user_rsp;

    let argc = argv.len();
    let mut off = 0usize;

    // argc
    block[off..off + 8].copy_from_slice(&(argc as u64).to_le_bytes());
    off += 8;

    // Random bytes at the very top of the stack (16 bytes, 16-byte aligned).
    let random_at = total - 16;
    let random_vaddr = base + random_at;
    // AT_RANDOM must be unique per exec: libc derives the `__stack_chk_guard`
    // (stack-smashing canary) from these bytes, so a constant here is a
    // predictable canary - the whole point of 8.3's stack protection is lost.
    // Draw them from the kernel ChaCha20 pool, freshly seeded, like `getrandom`.
    let mut random = [0u8; 16];
    crate::rand::fill(&mut random);
    block[random_at..random_at + 16].copy_from_slice(&random);

    // Strings, laid out the way Linux lays them out: `argv` first, in order,
    // then the environment, then the AT_EXECFN path - all ascending from one
    // base, so `arg_start` is `argv[0]`, `arg_end` is the byte after the last
    // argument string and is exactly `env_start`, and `env_end` is the byte
    // after the last environment string (`fs/binfmt_elf.c`'s
    // `create_elf_tables` walks `p` upward through the strings in that order,
    // recording `arg_start`/`arg_end`/`env_start`/`env_end` as it passes
    // them; measured the c.c probe, where `arg_start` is
    // `argv[0]`'s address and `env_start == arg_end`).
    //
    // The area grows *down* from the random bytes, so its base has to be
    // known before the first string is placed: the sizes are summed first and
    // the strings then written upward from `random_at - total`. Writing them
    // downward in `argv` order - which is what this did - put `argv[0]`
    // highest and the environment below it, a layout no Linux reader expects
    // and one that makes `arg_start < env_end` impossible to report honestly.
    let argv_bytes: usize = argv.iter().map(|arg| arg.len() + 1).sum();
    let env_bytes: usize = env.iter().map(|var| var.len() + 1).sum();
    // The AT_EXECFN string is the path the program was executed through when
    // the caller knew it, `argv[0]` itself when it did not, and an empty
    // string when neither exists - the block must never point the libc's
    // progname scan at unterminated data.
    let execfn_bytes = if !exe.is_empty() {
        exe.len() + 1
    } else if argc == 0 {
        1
    } else {
        0
    };
    let mut string_at = random_at - (argv_bytes + env_bytes + execfn_bytes);
    let arg_start = base + string_at;
    let mut argv0_vaddr = 0usize;
    for (i, arg) in argv.iter().enumerate() {
        block[string_at..string_at + arg.len()].copy_from_slice(arg.as_bytes());
        block[string_at + arg.len()] = 0;
        // argv[i] pointer: virtual address of the string.
        let vaddr = base + string_at;
        if i == 0 {
            argv0_vaddr = vaddr;
        }
        block[off..off + 8].copy_from_slice(&vaddr.to_le_bytes());
        off += 8;
        string_at += arg.len() + 1;
    }
    // NULL argv terminator (zero-filled block).
    off += size_of::<usize>();

    // `arg_end` is where the argument strings stop, which is where the
    // environment's begin: Linux records both from the same cursor.
    let arg_end = base + string_at;
    let env_start = arg_end;
    for var in env.iter() {
        block[string_at..string_at + var.len()].copy_from_slice(var.as_bytes());
        block[string_at + var.len()] = 0;
        let vaddr = base + string_at;
        block[off..off + 8].copy_from_slice(&vaddr.to_le_bytes());
        off += 8;
        string_at += var.len() + 1;
    }
    // NULL envp terminator (zero-filled block).
    off += size_of::<usize>();
    let env_end = base + string_at;

    let execfn_vaddr = if !exe.is_empty() {
        block[string_at..string_at + exe.len()].copy_from_slice(exe.as_bytes());
        block[string_at + exe.len()] = 0;
        let vaddr = base + string_at;
        string_at += exe.len() + 1;
        vaddr
    } else if argv0_vaddr != 0 {
        argv0_vaddr
    } else {
        block[string_at] = 0;
        let vaddr = base + string_at;
        string_at += 1;
        vaddr
    };
    // The strings must land exactly against the random bytes, with the
    // pointer words filling everything below them: [`initial_stack_rsp`] sized
    // this block from the same three string lengths, and a layout that drifted
    // from that sizing would leave a hole (wasted stack, invisible) or overlap
    // the words (a corrupt entry block, very visible). This is the one place
    // the two computations meet.
    assert_eq!(
        string_at, random_at,
        "the argument block's strings did not fill the space it sized for them"
    );

    // The four string bounds are part of what `/proc/<pid>/stat` reports, so
    // the block records them into the same value the reader takes the image
    // addresses out of - one record, one reader, no chance of reporting the
    // two halves of two different programs.
    loaded.bounds = loaded.bounds.with_strings(ArgBounds {
        arg_start,
        arg_end,
        env_start,
        env_end,
    });

    // Auxiliary vector entries.
    auxv(&mut block[off..], loaded, random_vaddr, execfn_vaddr);

    assert!(
        write_user_of_at(root, base, &block, false),
        "the argument block did not fit"
    );
}

/// Write the Linux auxiliary vector into `buf` as (type, value) u64 pairs.
///
/// The ids are the Linux `AT_*` numbers, so a Linux-built libc reads the
/// vector without translation: program headers for TLS setup, page size and
/// clock tick for `sysconf`, the identity fields for `getuid`-style calls,
/// and 16 random bytes at `random_vaddr` for the stack guard. `execfn` is
/// the virtual address of `argv[0]`'s string, what `AT_EXECFN` points at.
///
/// Every address in here is a *placed* one, which is the whole reason the vector
/// is written from [`Loaded`] rather than from the parsed image: `AT_PHDR` and
/// `AT_ENTRY` are how a libc and an interpreter find the program they were
/// handed, and a program moved from the addresses it was linked with is exactly
/// the case where the two differ. `AT_BASE` is the one entry a dynamically linked
/// program cannot do without - it is how the interpreter finds *itself*, since
/// nothing told it where it was put - and zero means the program is static.
fn auxv(buf: &mut [u8], loaded: &mut Loaded, random_vaddr: usize, execfn: usize) {
    let mut off = 0usize;

    // Helper: write one auxv entry (type, value) and advance.
    macro_rules! entry {
        ($typ:expr, $val:expr) => {{
            let t = $typ as u64;
            let v = $val as u64;
            buf[off..off + 8].copy_from_slice(&t.to_le_bytes());
            buf[off + 8..off + 16].copy_from_slice(&v.to_le_bytes());
            off += 16;
        }};
    }

    entry!(3, loaded.at_phdr); // AT_PHDR
    entry!(4, loaded.phent); // AT_PHENT
    entry!(5, loaded.phnum); // AT_PHNUM
    entry!(6, PAGE_SIZE); // AT_PAGESZ
    entry!(7, loaded.base); // AT_BASE (0 = no dynamic linker)
    entry!(9, loaded.at_entry); // AT_ENTRY
    // The ids are the ones the new image will run with, which after a set-uid
    // exec are not the ones the caller had. libc reads them here rather than
    // asking, and a program that found the wrong answer would take the wrong
    // path through its own privilege handling - musl's `issetugid` is this
    // entry.
    let id = current_identity();
    entry!(11, id.ruid); // AT_UID
    entry!(12, id.euid); // AT_EUID
    entry!(13, id.rgid); // AT_GID
    entry!(14, id.egid); // AT_EGID
    // `AT_HWCAP`: what this machine's CPU can do, in Linux's bit numbers.
    //
    // Both ports answer from the register that reports each bit - x86_64 from
    // `CPUID`, aarch64 from `ID_AA64PFR0_EL1`/`ID_AA64ISAR0_EL1` - and both
    // leave clear every bit whose claim this kernel cannot keep. That last half
    // is the reason this is a per-machine function rather than a constant: a
    // feature bit tells a libc which instructions it may emit, so `AVX` on a
    // kernel that does not preserve `YMM` (or `ASIMD` on a machine that would
    // not execute it) is a promise that breaks the first `memcpy` to use it.
    //
    // Measured shape on Linux 7.3.4 x86_64: `AT_HWCAP = 0x178bfbff`, an
    // all-flags word. This kernel reports the subset it can stand behind.
    entry!(16, hal::hwcap()); // AT_HWCAP
    entry!(17, 100usize); // AT_CLKTCK
    // The `rseq` feature shape this kernel serves: a libc reads these two and
    // registers an area of this size and alignment (`getauxval(27)`/`(28)` on
    // Linux). Advertising the pair is what makes glibc's own registration
    // land on the v2 area rather than the legacy one; the values match
    // `crate::sched::rseq::{FEATURE_LEN, FEATURE_ALIGN}` and Linux 7.2.11's
    // measured `auxv` (the probe.c probe).
    entry!(27, 33usize); // AT_RSEQ_FEATURE_SIZE
    entry!(28, 64usize); // AT_RSEQ_ALIGN
    // AT_SECURE: the exec raised an effective id, so libc has to take its
    // hardened path - no `LD_PRELOAD`, no `LD_LIBRARY_PATH`, sanitised locale.
    // Linux computes it the same way, as "did the ids come out different".
    let secure = id.euid != id.ruid || id.egid != id.rgid;
    entry!(23, secure as usize); // AT_SECURE
    entry!(25, random_vaddr); // AT_RANDOM
    entry!(31, execfn); // AT_EXECFN
    // `AT_MINSIGSTKSZ`: how large an alternate signal stack has to be for a
    // handler to run on it. Linux computes it per machine from the size of its
    // own `rt_sigframe` **plus its FPU state** - `0xd30` (3376) on a host with
    // XSAVE, where the XSAVE area alone is most of it.
    //
    // This kernel's frame is smaller: `SIGFRAME_BYTES = FPSTATE + FPU_BYTES`
    // (`arch/.../signal.rs`: 440 + 512) = **952 bytes**, because the FPU image
    // here is a plain 512-byte `fxsave` area and there is no XSAVE state to
    // carry. So Linux's 3376 would be copying a number whose reason does not
    // hold on this machine.
    //
    // What is reported instead is this kernel's own `sigaltstack` floor
    // (`MINSIGSTKSZ`, 2048), which is the honest conservative answer: it is
    // larger than the frame, so a libc that sizes to it cannot under-run, and
    // it is *the same number the kernel enforces*, so a program that reads the
    // vector and a program that reads `sigaltstack`'s `ENOMEM` agree.
    //
    // The two are genuinely different questions and Linux proves it: measured
    // on 7.3.4, `AT_MINSIGSTKSZ` is 3376 while `sigaltstack` accepts 2048 - the
    // report is "safe to run a handler", the floor is "smallest we take".
    entry!(51, crate::sched::signal::MINSIGSTKSZ); // AT_MINSIGSTKSZ
    entry!(0, 0usize); // AT_NULL

    // The vector the stack carries is also the vector `/proc/<pid>/auxv`
    // reports, and that is the whole promise of the file: Linux's `saved_auxv`
    // is a copy of the words `create_elf_tables` pushed, made once at `exec`
    // and never recomputed. Keeping the copy *here*, where the stack is built,
    // is what makes the two doors one answer - a second builder would be free
    // to drift (`docs/notes/` §6.136).
    loaded.auxv.clear();
    loaded.auxv.extend_from_slice(&buf[..off]);
}

/// Where the pieces of a loaded program ended up, which is what the initial
/// stack has to describe to the libc that reads it.
///
/// Every address here is a *placed* one: the image's own `entry` and `phdr_addr`
/// are offsets from where it was put, and a libc told the offset instead of the
/// address walks off the end of its own memory looking for its program headers.
/// That is the whole reason this structure exists next to [`Layout`] rather than
/// as a few more arguments - the summing happens once, here, and cannot be
/// forgotten in the four places that read them afterwards.
pub(crate) struct Loaded {
    /// The address control is transferred to. With an interpreter this is the
    /// interpreter's entry point rather than the program's: the interpreter
    /// is what finishes setting the process up, and it finds the program
    /// through `AT_ENTRY`.
    pub(crate) entry: usize,
    /// What `AT_ENTRY` says: the *program's* entry, wherever the program
    /// landed - which is not the address the process starts at when there is an
    /// interpreter, and is the same address when there is not.
    pub(crate) at_entry: usize,
    /// What `AT_PHDR` says: the program header table, wherever it landed. The
    /// libc's TLS setup reads this and walks `phnum` entries of `phent` bytes.
    pub(crate) at_phdr: usize,
    pub(crate) phnum: usize,
    pub(crate) phent: usize,
    /// The bytes [`auxv`] wrote onto the initial stack, kept so
    /// `/proc/<pid>/auxv` can report the same words without rebuilding them.
    ///
    /// Empty until the argument block is written, which is the only place the
    /// vector exists at all; a `fork` child takes its parent's copy ([`Mm`]'s
    /// `saved_auxv`), and an `exec` makes a new one.
    ///
    /// [`Mm`]: super::child_mm::Mm
    pub(crate) auxv: alloc::vec::Vec<u8>,
    /// The interpreter's load address, reported on the initial stack as
    /// `AT_BASE`. Zero when the program is static, which is what the ABI uses
    /// to mean "there is no interpreter".
    pub(crate) base: usize,
    /// The stack top this program was laid out against, repeated here so that
    /// the argument block and the pages under it agree without a third value
    /// having to be threaded between them.
    pub(crate) stack_top: usize,
    /// The first address above the image, where the heap begins.
    pub(crate) brk: usize,
    /// What the loader put where, folded into the runs `/proc/<pid>/maps`
    /// prints: the program's segments, the interpreter's, and the stack. See
    /// [`MappedRange`] for why these are not VMAs.
    ///
    /// A lazily-loaded image contributes nothing here - its segments are real
    /// VMAs, in [`Loaded::vmas`], and the eager record would print them twice.
    pub(crate) ranges: Vec<MappedRange>,
    /// The VMAs a lazily-loaded image is described by: one file-backed run per
    /// segment, one anonymous run per `.bss`, over the file the image was
    /// exec'd from. Installed into the new group's table beside the eager
    /// ranges; empty for an eager load, which fills every page it maps and has
    /// no fault to answer.
    pub(crate) vmas: Vec<Vma>,
    /// Every frame that was mapped for this process, for the reaper to give
    /// back when it exits.
    pub(crate) frames: Vec<usize>,
    /// The three addresses `/proc/<pid>/stat` fields 26-28 report, gathered
    /// here because the loader is the only place that knows them. See
    /// [`ImageBounds`] and [`Mm::start_code`] for what each means and how it
    /// was measured.
    pub(crate) bounds: ImageBounds,
}

/// Map every page of `image` into `space` at `base` - file bytes, the zero
/// tail of each segment past them - and record the frames as it goes.
///
/// `base` is the load address: the interpreter's is [`INTERP_BASE`], and a
/// position-independent program's is the address its layout drew. A fixed one
/// keeps zero, because the addresses in its own instructions are the ones it
/// expects to run at.
///
/// Two refusals, and they are different answers: a page the image's own header
/// cannot supply is [`SpawnError::NotExecutable`] (`ENOEXEC`), while the machine
/// having no frame to place it in is [`SpawnError::OutOfMemory`] (`ENOMEM`) -
/// Linux's answer when an `execve` cannot allocate, and the reason this returns
/// a `Result` rather than a `bool`: a caller that merged the two would tell a
/// perfectly good image `ENOEXEC` because the machine was busy.
fn map_image(
    space: &mut AddressSpace,
    image: &Image<'_>,
    base: usize,
    frames: &mut Vec<usize>,
    vmas: &mut Vec<Vma>,
    name: &str,
) -> Result<bool, SpawnError> {
    if lazy_layout_ok(image, base) {
        // The `unwrap` is the check `lazy_layout_ok` just made: a source that
        // answers `None` there sends the image down the eager arm below, and
        // this arm is only reached for one that answered `Some`.
        let object = image.source.page_object().expect("page_object checked");
        for segment in &image.segments {
            let vaddr = base + segment.vaddr;
            let first = pframe::align_down(vaddr, PAGE_SIZE);
            let file_end = vaddr + segment.filesz;
            let mem_end = vaddr + segment.memsz;
            let mut flags = MapFlags::READ | MapFlags::USER;
            flags.insert(segment.flags & (MapFlags::WRITE | MapFlags::EXEC));
            // The file-backed run: every page the segment carries bytes for,
            // described as a VMA over the file rather than filled. Linux's
            // `elf_map` maps exactly this span - `ELF_PAGESTART(p_vaddr)` up
            // to `ELF_PAGEALIGN(p_vaddr + p_filesz)` - and faults each page
            // in from the file on first touch.
            let file_map_end = pframe::align_up(file_end, PAGE_SIZE);
            if segment.filesz > 0 {
                vmas.push(
                    Vma::new(
                        first,
                        file_map_end,
                        flags,
                        VmaKind::Frames {
                            object: Arc::clone(&object),
                            // The file offset `first` corresponds to. The
                            // congruence check `lazy_layout_ok` made is what
                            // keeps this page-aligned: `p_offset` and
                            // `p_vaddr` agree modulo the page size, which is
                            // the ELF convention Linux's loader relies on too.
                            offset: segment.offset - (vaddr - first),
                            shared: false,
                        },
                    )
                    .named(Arc::from(name)),
                );
            }
            // `.bss`: the run of pages past the file bytes is anonymous, and
            // the fault path fills it with zeros the same way an anonymous
            // `mmap` is filled - which is Linux's `vm_brk` over
            // `ELF_PAGEALIGN(elf_bss)`.
            let bss_start = pframe::align_up(file_end, PAGE_SIZE);
            let bss_end = pframe::align_up(mem_end, PAGE_SIZE);
            if bss_end > bss_start {
                vmas.push(Vma::new(bss_start, bss_end, flags, VmaKind::Anon));
            }
            // Linux's `padzero`: when `.bss` begins **inside** the file's last
            // partial page, that page holds file bytes before the segment ends
            // and zeros after them, and one page cannot be both. Linux maps
            // the file page and then zeroes the tail into the process's own
            // copy, making it present immediately - so this page is the one
            // page of a lazy image that is read and placed right here. Leaving
            // it to the fault path would show the file's raw bytes past
            // `filesz`, which is not what the program is promised; a later
            // `MADV_DONTNEED` and retouch re-reads the raw page, which is
            // also what Linux shows after the same sequence.
            if segment.memsz > segment.filesz && !file_end.is_multiple_of(PAGE_SIZE) {
                let page = pframe::align_down(file_end, PAGE_SIZE);
                let file_at = segment.offset - (vaddr - page);
                let carried = (file_end - page).min(PAGE_SIZE);
                place_one_page(space, image.source, page, file_at, carried, flags, frames)?;
            }
        }
        return Ok(true);
    }
    map_image_eager(space, image, base, frames)?;
    Ok(false)
}

/// Whether `image` can be described as VMAs over its own file rather than
/// filled.
///
/// Four shapes refuse the lazy description and keep the eager fill, and each
/// is a fact about the image rather than a fault of the machine:
///
/// * the source has no file behind it (`page_object` is `None`) - the
///   kernel's own in-memory spawns, a script resolved into a buffer. There is
///   nothing to page from, so eager is not an approximation here, it is the
///   only honest load;
/// * the load bias is not page-aligned, so no file offset can name the page
///   a segment starts in;
/// * a segment breaks the ELF convention that `p_offset` and `p_vaddr` agree
///   modulo the page size - the convention that lets one file offset name the
///   whole mapping (and the one Linux's `elf_map` is built on). A pure-bss
///   segment that starts mid-page fails the same test, because its partial
///   first page has no file bytes to name;
/// * two segments share a page. Linux folds such a layout into one mapping;
///   this table describes them as separate runs, and overlaying one on the
///   other would silently take the first away - the same collision the eager
///   arm refuses, refused here before anything is placed.
fn lazy_layout_ok(image: &Image<'_>, base: usize) -> bool {
    if image.source.page_object().is_none() {
        return false;
    }
    segments_layable(image, base)
}

/// The geometric half of the lazy question: can every segment's page span be
/// named by a file offset and described without overlapping a neighbour?
///
/// Split from [`lazy_layout_ok`] so the host tests can pin the arithmetic on
/// its own - the source half of the question is machine-compiled (a page
/// object needs an inode), and a test that could only reach the conjunction
/// would pass on the host for the wrong reason.
fn segments_layable(image: &Image<'_>, base: usize) -> bool {
    if !base.is_multiple_of(PAGE_SIZE) {
        return false;
    }
    let mut prev_end = 0usize;
    for segment in &image.segments {
        if segment.offset % PAGE_SIZE != segment.vaddr % PAGE_SIZE {
            return false;
        }
        if segment.filesz == 0 && segment.vaddr % PAGE_SIZE != 0 {
            return false;
        }
        let start = base + segment.vaddr;
        let first = pframe::align_down(start, PAGE_SIZE);
        if first < prev_end {
            return false;
        }
        prev_end = pframe::align_up(start + segment.memsz, PAGE_SIZE);
    }
    true
}

/// The eager fill `map_image` falls back to: every page of every segment read
/// from the image's source and placed, right now.
///
/// This was the only load there was. The lazy arm above is what replaced it
/// for a file-backed image, and it stays for the sources with nothing behind
/// their bytes - and it stays honest for them: an image whose source is a
/// buffer cannot be re-read later, so the bytes must land in frames now or
/// never.
fn map_image_eager(
    space: &mut AddressSpace,
    image: &Image<'_>,
    base: usize,
    frames: &mut Vec<usize>,
) -> Result<(), SpawnError> {
    for segment in &image.segments {
        let vaddr = base + segment.vaddr;
        let first = pframe::align_down(vaddr, PAGE_SIZE);
        let limit = pframe::align_up(vaddr + segment.memsz, PAGE_SIZE);
        for page in (first..limit).step_by(PAGE_SIZE) {
            // The **user** door, not the kernel one: these are a program's own
            // pages, so a machine with nothing left to give a program answers
            // `ENOMEM` instead of spending the frames the kernel keeps to end
            // the program that used the machine up (`docs/notes/` §8.0.3).
            let Some(frame) = mm::alloc_user_frame() else {
                return Err(SpawnError::OutOfMemory);
            };
            frames.push(frame);
            // Fill through the direct map, not through the mapping: the space
            // being loaded is not the active one, and the direct map is part
            // of the shared kernel half, reachable on whatever CR3 is loaded.
            let dest = unsafe {
                core::slice::from_raw_parts_mut(mm::phys_to_virt(frame) as *mut u8, PAGE_SIZE)
            };
            dest.fill(0);
            // The slice of the file this page carries; everything beyond it up
            // to `memsz` stays zero, which is what .bss is.
            let file_end = vaddr + segment.filesz;
            let from = page.max(vaddr);
            let to = (page + PAGE_SIZE).min(file_end);
            if from < to {
                // The bytes come out of the image's source, one page at a
                // time. `read_at` answering short is a file that cannot answer
                // for the range its own header named; the caller refuses the
                // image rather than placing a page of somebody else's bytes.
                let at = segment.offset + (from - vaddr);
                let want = to - from;
                let got = image.source.read_at(at, &mut dest[from - page..to - page]);
                if got != Some(want) {
                    return Err(SpawnError::NotExecutable);
                }
            }
            let mut flags = MapFlags::READ | MapFlags::USER;
            flags.insert(segment.flags & (MapFlags::WRITE | MapFlags::EXEC));
            // The page tables this mapping may need have to grow, and growing one
            // is a frame of the *kernel's* that a process's request must not take
            // the machine down for: `docs/notes/` §8.0 names exactly this as the
            // remaining way a program kills the machine, and Linux answers
            // `ENOMEM` out of `execve` when its tables cannot be extended.
            match space.try_map(Mapping {
                virt: page,
                phys: frame,
                length: PAGE_SIZE,
                flags,
            }) {
                Ok(()) => {}
                // A collision here is a bug in the image's own segments, not a
                // request from a process: `execve` refuses an image whose
                // segments overlap rather than answering the caller's address
                // question, so it is the image that is refused.
                Err(MapError::PageTaken) => return Err(SpawnError::NotExecutable),
                Err(MapError::NoFrame) => return Err(SpawnError::OutOfMemory),
            }
        }
    }
    Ok(())
}

/// Read one page of `image` into a fresh frame and place it, zero-filling
/// whatever the file does not carry.
///
/// The two callers are the padzero page and a relocation target - the only
/// pages of a lazy image that must be present *inside* `execve`, because
/// something in the kernel writes into them before the first instruction of
/// the new program runs. The shape is the eager arm's per-page loop reduced
/// to one page: a frame from the user door, the file's slice read through the
/// direct map, the segment's own permissions, the same two refusals.
fn place_one_page(
    space: &mut AddressSpace,
    source: &dyn crate::mm::elf::Source,
    page: usize,
    file_at: usize,
    carried: usize,
    flags: MapFlags,
    frames: &mut Vec<usize>,
) -> Result<(), SpawnError> {
    let Some(frame) = mm::alloc_user_frame() else {
        return Err(SpawnError::OutOfMemory);
    };
    frames.push(frame);
    let dest =
        unsafe { core::slice::from_raw_parts_mut(mm::phys_to_virt(frame) as *mut u8, PAGE_SIZE) };
    dest.fill(0);
    if carried > 0 {
        let got = source.read_at(file_at, &mut dest[..carried]);
        if got != Some(carried) {
            return Err(SpawnError::NotExecutable);
        }
    }
    match space.try_map(Mapping {
        virt: page,
        phys: frame,
        length: PAGE_SIZE,
        flags,
    }) {
        Ok(()) => Ok(()),
        Err(MapError::PageTaken) => Err(SpawnError::NotExecutable),
        Err(MapError::NoFrame) => Err(SpawnError::OutOfMemory),
    }
}

/// Give back the frames a half-built image took, before its refusal is
/// returned.
///
/// A `Vec<usize>` of frame numbers frees nothing when it is dropped - a frame
/// leaves the allocator through [`mm::free_frames`] and nowhere else - so a load
/// that refused part-way used to keep every page it had already placed. Linux
/// has no such leak on this path, and it is not visible in the common case: an
/// `execve` that fails is rare, and the leak is only as large as the image that
/// failed. It is visible to the machine, though, because an `ENOMEM` `execve`
/// retried in a loop is exactly the shape that turns "no frames" into "no frames
/// for ever" (`docs/notes/` §8.0.3).
///
/// The pages were mapped into `space` but never handed to an `Mm`, so nothing
/// else owns them: freeing them here is the whole teardown. Order does not
/// matter - order-0 frames are independent - but the vector is cleared so a
/// caller that kept using it could not free one twice.
fn give_back_frames(frames: &mut Vec<usize>) {
    for frame in frames.drain(..) {
        mm::free_frames(frame, 0);
    }
}

/// Apply `image`'s R_X86_64_RELATIVE relocations for a load address of `base`.
///
/// Only the program gets this treatment; an interpreter relocates itself from
/// `AT_BASE` before it does anything else, and a second pass here would be
/// doing a libc's job with a different idea of where it starts.
///
/// Both halves of the record move with the load address, and the second one is
/// easy to miss: `r_offset` says *where* to write, in the addresses the image
/// was linked with, while `r_addend` is the *pointer* to write - an address
/// too. The relocation's whole meaning is "this word is an address, and here is
/// the one it should have been", so placing the image somewhere else has to
/// move the value as well as the slot. A static-pie loaded at a bias with only
/// `r_offset` shifted ends up with a table of pointers into the layout it was
/// linked for, and the first dereference of one is a fault in the middle of the
/// program's own data.
fn apply_rela(
    space: &mut AddressSpace,
    image: &Image<'_>,
    base: usize,
    frames: &mut Vec<usize>,
) -> Result<(), SpawnError> {
    for &(offset, addend) in &image.rela {
        let addr = base + offset;
        // A lazy image's pages are not present yet, and a relocation cannot
        // wait for a fault: this is the kernel writing into the new program
        // before its first instruction, so the page is brought in here, the
        // same way the padzero page is. An eager image has every page present
        // and never reaches the arm.
        if space.phys_for_virt(addr).is_none() {
            let Some(segment) = image.segments.iter().find(|segment| {
                let start = base + segment.vaddr;
                start <= addr && addr < start + segment.memsz
            }) else {
                // A relocation pointing outside every segment was skipped
                // before (the `phys_for_virt` miss answered it) and is skipped
                // the same way now.
                continue;
            };
            let page = pframe::align_down(addr, PAGE_SIZE);
            let start = base + segment.vaddr;
            let file_at = segment.offset - (start - page);
            let carried = ((start + segment.filesz).saturating_sub(page)).min(PAGE_SIZE);
            let mut flags = MapFlags::READ | MapFlags::USER;
            flags.insert(segment.flags & (MapFlags::WRITE | MapFlags::EXEC));
            place_one_page(space, image.source, page, file_at, carried, flags, frames)?;
        }
        if let Some(phys) = space.phys_for_virt(addr) {
            let ptr = (mm::phys_to_virt(phys & !(PAGE_SIZE - 1)) + (addr % PAGE_SIZE)) as *mut u64;
            unsafe {
                ptr.write((addend + base as i64) as u64);
            }
        }
    }
    Ok(())
}

/// The interpreter an image names, as a source over the file it lives in -
/// `None` when the image names none.
///
/// A dynamically linked program does not run by itself: the kernel maps the
/// loader it names, hands over `AT_BASE`, `AT_PHDR` and `AT_ENTRY` on the
/// initial stack, and starts the loader instead of the program. Both of the
/// ways a program starts need that - the `execve` that replaces one process
/// with another, and the kernel's own spawn, which starts init and the shell
/// the milestones test with - so the lookup lives here rather than in either
/// of them.
///
/// What comes back is a [`Source`] over the interpreter's **inode**, not the
/// bytes themselves. The reader this replaces held the whole loader in one
/// buffer - `/lib/ld-musl-x86_64.so.1` is hundreds of kilobytes read into the
/// heap at every dynamic `execve`, twice for a script - and now only its
/// headers are read to parse it, while its segments map as VMAs over the file
/// and fault in like the program's own. The parsed [`Image`] borrows from the
/// boxed source, so the caller keeps the box alive for as long as it holds
/// the image. The path comes back beside it because `/proc/<pid>/maps` names
/// the interpreter's segments with it, and this is the one place that
/// resolved it.
/// What the interpreter lookup hands back: the boxed source the parsed
/// [`Image`] borrows from, and the path `/proc/<pid>/maps` names the loader's
/// segments with. A definition rather than an inline type because the pair
/// appears three lines apart and twice in the signature.
type InterpSource = (alloc::boxed::Box<dyn Source>, String);

pub(crate) fn interpreter_source(image: &Image<'_>) -> Result<Option<InterpSource>, SpawnError> {
    let Some(path) = &image.interp else {
        return Ok(None);
    };
    let path = core::str::from_utf8(path).map_err(|_| SpawnError::NotExecutable)?;
    // A missing or unreadable interpreter reads as "the file was not found":
    // the program itself was fine, and what could not be followed is the path
    // it names.
    // The loader is resolved through the *calling task's* root, not the
    // machine's: a dynamically-linked program exec'd inside a `chroot` finds its
    // `PT_INTERP` there. A boot spawn has no chroot, so `current_root` falls back
    // to the machine root and the resolution is exactly as global as it was.
    let inode = crate::vfs::resolve_opt(path, Some(current_cwd()))
        .map_err(|_| SpawnError::NoInterpreter)?;
    Ok(Some((
        alloc::boxed::Box::new(crate::vfs::InodeSource::new(inode)),
        String::from(path),
    )))
}

/// Lay out a program - and its interpreter, when it has one - in `space`, map
/// the user stack, and report where everything landed.
///
/// The interpreter is loaded first and at [`INTERP_BASE`]; the program follows
/// at `layout.bias` plus the addresses its own headers name, which is zero for a
/// fixed-address image and a drawn address for a position-independent one.
/// Nothing here tries to link the two together beyond handing over `AT_BASE`,
/// `AT_PHDR` and `AT_ENTRY` on the initial stack: resolving symbols, mapping
/// shared libraries and jumping to the program's entry is the interpreter's
/// whole purpose, and a kernel that did any of it would be guessing at a
/// contract it is not party to.
///
/// That last sentence also decides who relocates. An image with an interpreter
/// is relocated *by* it - `AT_PHDR` is enough for the loader to find the address
/// it was loaded at, which is why the value handed over is the placed one rather
/// than the linked one - so the kernel's own relocation pass runs only for a
/// static image, where nobody else will ever do the job. Doing it for both would
/// add the load bias twice to every pointer the program reads out of its own
/// data.
pub(crate) fn load_user(
    space: &mut AddressSpace,
    image: &Image<'_>,
    interp: Option<&Image<'_>>,
    layout: &Layout,
    program_name: &str,
    interp_name: Option<&str>,
    // The `rsp` this program is about to be entered with, which becomes
    // `/proc/<pid>/stat`'s `startstack` - Linux's `mm->start_stack`, set from
    // the same argument block. Passed in rather than computed here because the
    // caller is the one that filled that block, and the two must be one number.
    user_rsp: usize,
) -> Result<Loaded, SpawnError> {
    let mut frames = Vec::new();
    let mut ranges = Vec::new();
    let mut vmas = Vec::new();

    let base = match interp {
        Some(interp) => {
            let lazy = match map_image(
                space,
                interp,
                layout.interp_bias,
                &mut frames,
                &mut vmas,
                interp_name.unwrap_or(""),
            ) {
                Ok(lazy) => lazy,
                Err(refused) => {
                    give_back_frames(&mut frames);
                    return Err(refused);
                }
            };
            // A lazily-mapped image is described by its VMAs - the file-backed
            // runs carry the path and the file columns themselves - so the
            // eager range record would print every segment twice.
            if !lazy {
                segment_ranges(interp, layout.interp_bias, interp_name, &mut ranges);
            }
            layout.interp_bias
        }
        None => 0,
    };

    let main_lazy = match map_image(
        space,
        image,
        layout.bias,
        &mut frames,
        &mut vmas,
        program_name,
    ) {
        Ok(lazy) => lazy,
        Err(refused) => {
            give_back_frames(&mut frames);
            return Err(refused);
        }
    };
    if !main_lazy {
        segment_ranges(image, layout.bias, Some(program_name), &mut ranges);
    }
    if interp.is_none()
        && let Err(refused) = apply_rela(space, image, layout.bias, &mut frames)
    {
        give_back_frames(&mut frames);
        return Err(refused);
    }

    for index in 0..USER_STACK_PAGES {
        // The stack is the program's memory too, so it comes out of the same
        // door and is refused the same way.
        let Some(frame) = mm::alloc_user_frame() else {
            give_back_frames(&mut frames);
            return Err(SpawnError::OutOfMemory);
        };
        frames.push(frame);
        let dest = unsafe {
            core::slice::from_raw_parts_mut(mm::phys_to_virt(frame) as *mut u8, PAGE_SIZE)
        };
        dest.fill(0);
        let layout_error = space.try_map(Mapping {
            // Index 0 is the highest page, the one `rsp` starts in and the
            // one the argument block is written into from the top down. The
            // block may reach past it, so the pages below are mapped here
            // too - it is the *stack* the loader lays out, not one page.
            virt: layout.stack_top - (index + 1) * PAGE_SIZE,
            phys: frame,
            length: PAGE_SIZE,
            flags: MapFlags::READ | MapFlags::WRITE | MapFlags::USER,
        });
        if let Err(refused) = layout_error {
            give_back_frames(&mut frames);
            return Err(match refused {
                MapError::PageTaken => SpawnError::NotExecutable,
                MapError::NoFrame => SpawnError::OutOfMemory,
            });
        }
    }
    // The stack is one line in `/proc/<pid>/maps`, and Linux brackets its name
    // because it is not a file: `[stack]`. What is reported is the range the
    // loader mapped, which is the same thing Linux's VMA starts as - the pages
    // a program grows below it are added to the same range as it takes them
    // (`Table::grow_stack`), so the line follows the stack down.
    ranges.push(MappedRange {
        start: layout.stack_top - USER_STACK_PAGES * PAGE_SIZE,
        end: layout.stack_top,
        prot: MapFlags::READ | MapFlags::WRITE | MapFlags::USER,
        name: Some(Arc::from("[stack]")),
        sealed: false,
        locked: false,
        file: None,
    });

    // Control goes to the interpreter when there is one, and to the program
    // otherwise. The interpreter's own entry is a vaddr in a shared object,
    // so it only means anything once the base is added.
    let entry = match interp {
        Some(interp) => base + interp.entry,
        None => layout.bias + image.entry,
    };
    let brk_end = image
        .segments
        .iter()
        .map(|segment| segment.vaddr + segment.memsz)
        .max();
    // `/proc/<pid>/stat`'s `startcode` and `endcode`: the *lowest* executable
    // segment's linked address and the *highest* one's end-of-file-bytes, both
    // placed. This is `fs/binfmt_elf.c`'s own loop - `start_code` takes the
    // minimum `p_vaddr` of a `PF_X` segment and `end_code` the maximum
    // `p_vaddr + p_filesz` - and the file bytes rather than the memory bytes
    // is not an interpretation: a single `RWE` load of `FileSiz 0x640` with a
    // 1 MiB `.bss` behind it reads `endcode - startcode = 0x640`
    // (the x.c probe). A program with no executable segment (a
    // badly linked one) leaves both zero, which is what Linux's `~0UL`/`0`
    // pair degrades to once `end_code` is `0` - there is nothing to report.
    //
    // Fields 45-47 come out of the same walk, and it is deliberately the same
    // walk over *every* `PT_LOAD` rather than over the executable ones:
    // `start_data` takes the maximum `p_vaddr`, `end_data` the maximum
    // `p_vaddr + p_filesz`, and `start_brk` the page-aligned maximum
    // `p_vaddr + p_memsz`. Measured against a static binary whose loads are
    // `0x400000/0x518`, `0x401000/0x7ea3d`, `0x480000/0x344e0`,
    // `0x4b5168/0x58b0 memsz 0xb180` (the a.c probe):
    // `start_data 0x4b5168`, `end_data 0x4baa18`, `start_brk 0x4c1000` - each
    // one that rule and nothing else.
    //
    // Only the main image: Linux's `load_elf_binary` runs this over the
    // *program*'s program headers, having mapped the interpreter separately,
    // and a dynamic binary's `end_data` stays inside its own `0x...58050`
    // rather than jumping to the loader's segments
    // (the e.c probe).
    let mut start_code = usize::MAX;
    let mut end_code = 0usize;
    let mut start_data = 0usize;
    let mut end_data = 0usize;
    let mut memsz_end = 0usize;
    for segment in &image.segments {
        let start = layout.bias + segment.vaddr;
        if segment.flags.contains(MapFlags::EXEC) {
            start_code = start_code.min(start);
            end_code = end_code.max(start + segment.filesz);
        }
        start_data = start_data.max(start);
        end_data = end_data.max(start + segment.filesz);
        memsz_end = memsz_end.max(start + segment.memsz);
    }
    let bounds = ImageBounds {
        start_code: if end_code == 0 { 0 } else { start_code },
        end_code,
        start_stack: user_rsp,
        start_data,
        end_data,
        start_brk: pframe::align_up(memsz_end, PAGE_SIZE),
        ..ImageBounds::default()
    };

    Ok(Loaded {
        entry,
        at_entry: layout.bias + image.entry,
        at_phdr: layout.bias + image.phdr_addr,
        phnum: image.phnum,
        phent: image.phent,
        auxv: alloc::vec::Vec::new(),
        base,
        stack_top: layout.stack_top,
        // The heap starts on the page above the highest thing the image owns -
        // placed addresses, since a program that asked `brk` where it was and got
        // the address it was *linked* for would be told about a region that is
        // not its own.
        brk: brk_end.map_or(0, |end| pframe::align_up(layout.bias + end, PAGE_SIZE)),
        ranges: merge_ranges(ranges),
        vmas,
        frames,
        bounds,
    })
}

/// Record what one image's segments occupy, at the load address they were
/// placed at, so `/proc/<pid>/maps` can report them.
///
/// The page granularity and the permission word are `map_image`'s own: it
/// aligns each segment out to whole pages and maps them `READ | USER` plus
/// whatever the segment asked for. Anything else here would report a range
/// that is not the range a program can reach.
fn segment_ranges(
    image: &Image<'_>,
    base: usize,
    name: Option<&str>,
    ranges: &mut Vec<MappedRange>,
) {
    // The file the image was read from, when there is one. `None` for a spawn
    // whose source is the bytes themselves (a script's buffer, a host test's
    // slice), and then every column stays zero.
    let source = image.source.identity();
    for segment in &image.segments {
        let vaddr = base + segment.vaddr;
        let mut prot = MapFlags::READ | MapFlags::USER;
        prot.insert(segment.flags & (MapFlags::WRITE | MapFlags::EXEC));
        let start = pframe::align_down(vaddr, PAGE_SIZE);
        let end = pframe::align_up(vaddr + segment.memsz, PAGE_SIZE);
        // An empty name is no name: a kernel-started task's `exe` is empty
        // (there is no path it was run by), and a maps line with an empty
        // column is not the shape a reader parses.
        let named = name.filter(|name| !name.is_empty()).map(Arc::from);
        let file = source.map(|(dev, inode)| RangeFile {
            // The offset column is the *file* offset this range starts at, and
            // the page alignment is Linux's own: the range begins at the
            // segment's `p_offset` rounded down to the page the segment starts
            // in, which is what `p_vaddr - p_offset` being page-aligned makes
            // the two alignments the same number.
            offset: (segment.offset as u64).saturating_sub((vaddr - start) as u64),
            dev,
            inode,
        });
        // Linux splits a segment's tail: the file bytes and the zero-filled
        // `.bss` behind them are **two lines**, the second with `00:00 0` and
        // no name (the probe6.c probe - a segment with `FileSiz
        // 0x290` and `MemSiz 0x1002b0` prints `rw-p 00003000 dev:ino <path>`
        // then `rw-p 00000000 00:00 0 ` for the megabyte of zeros). Reporting
        // one line for both would claim the whole range is the file's, and a
        // reader that trusts it preads file bytes for `.bss` pages.
        let file_end = pframe::align_up(vaddr + segment.filesz, PAGE_SIZE).min(end);
        ranges.push(MappedRange {
            start,
            end: file_end.max(start),
            prot,
            name: named.clone(),
            sealed: false,
            locked: false,
            file,
        });
        if file_end < end {
            ranges.push(MappedRange {
                start: file_end,
                end,
                prot,
                // The anonymous tail carries **no name**: Linux's line is
                // blank there, because the pages are not the file's.
                name: None,
                sealed: false,
                locked: false,
                file: None,
            });
        }
    }
}
// The bytes and argv of the program a spawn actually runs.
pub fn resolve_script(
    bytes: Vec<u8>,
    mut argv: Vec<String>,
    start: Option<alloc::sync::Arc<dyn crate::vfs::Inode>>,
    exec_path: &str,
) -> Result<(Vec<u8>, Vec<String>), SpawnError> {
    let mut bytes = bytes;
    // The path the file in `bytes` was reached by - `execve`'s own argument for
    // the first file, and each interpreter's name for the next. A script is
    // handed to its interpreter by *this* path, not by the name the caller
    // chose for argv[0]: a `PATH` search finds `/usr/bin/mkfontdir` while the
    // shell still calls it through argv as plain `mkfontdir`, and an
    // interpreter told to open `mkfontdir` looks for it in the working
    // directory and fails on a file that is really elsewhere.
    let mut script_path = String::from(exec_path);
    let mut hops = 0;
    while let Some((interp, argument)) = crate::binfmt::shebang(&bytes) {
        hops += 1;
        if hops > crate::binfmt::SHEBANG_HOPS_MAX {
            // A chain of interpreters that leads back into itself.
            return Err(SpawnError::Loop);
        }
        // The interpreter is the new argv[0]; the resolved path stands in for
        // the name the script was invoked by, and the caller's own arguments
        // follow it.
        let mut rewritten: Vec<String> = Vec::with_capacity(argv.len() + 2);
        rewritten.push(interp.clone());
        if let Some(argument) = argument {
            rewritten.push(argument);
        }
        rewritten.push(core::mem::take(&mut script_path));
        rewritten.extend(argv.iter().skip(1).cloned());
        argv = rewritten;
        script_path = interp.clone();
        let read = match start.as_ref() {
            Some(dir) => crate::vfs::read_file_opt(&script_path, Some(dir.clone())),
            None => crate::vfs::read_file(&script_path),
        };
        bytes = read.map_err(|_| SpawnError::NoInterpreter)?;
    }
    Ok((bytes, argv))
}

pub fn spawn_init(bytes: &[u8], argv: &[String], env: &[String]) -> Result<TaskId, SpawnError> {
    let path = argv.first().cloned().unwrap_or_default();
    // The kernel's own first spawn resolves a shebang against the *machine's*
    // tree, not a task's. `resolve_at` jails an absolute path to
    // `process_root()`, and before init exists that is the boot task's - empty,
    // so it falls back to the global root, which is right for x86_64 (initramfs
    // root, no switch) but stale on this machine: pid 1 is resolved after the
    // root switch has replaced the global root, and a `#!/bin/sh` init would
    // look for its interpreter in the ramfs the switch has just deleted
    // (`/oldroot` in the kernel-pivot era `NOTES.md` §13.3 records) - `NoEntry`,
    // and an init that cannot be spawned ends the machine. The explicit start is
    // the switched tree itself.
    let start = if current() == TaskId(BOOT_SLOT) {
        Some(crate::vfs::global().root_inode())
    } else {
        None
    };
    let (bytes, argv) = resolve_script(bytes.to_vec(), argv.to_vec(), start, &path)?;
    let id = try_spawn_init(&bytes, &argv, env)?;
    assert_eq!(id, INIT_PID, "init did not land on pid 1");
    Ok(id)
}

/// [`spawn_init`] without the pid assertion, so the loader can be exercised
/// before the slot layout is taken as given.
pub fn try_spawn_init(bytes: &[u8], argv: &[String], env: &[String]) -> Result<TaskId, SpawnError> {
    assert!(
        STARTED.load(Ordering::Relaxed),
        "spawn_init() was called before sched::init()"
    );
    let source = crate::mm::elf::Bytes(bytes);
    let image = elf::parse(&source).ok_or(SpawnError::NotExecutable)?;
    // Whether init has an interpreter depends on which init it is. The kernel
    // used to start its own program, statically linked, when the initramfs was
    // the root and no filesystem was up to read a loader from. The machine now
    // hands over to the root filesystem's init - and on this userland that is
    // a link to busybox, which is dynamically linked. Both cases are the same
    // call: an image that names no interpreter reads none.
    let interp_file = interpreter_source(&image)?;
    let interp = match &interp_file {
        Some((source, _)) => Some(elf::parse(&**source).ok_or(SpawnError::NoInterpreter)?),
        None => None,
    };
    let interp_name = interp_file.as_ref().map(|(_, path)| path.as_str());
    // The interpreter first, because the layout has to know about it: the two
    // are stacked against each other rather than drawn independently, so that no
    // draw can drop one on top of the other.
    let layout = new_layout(&image, interp.as_ref());
    let user_rsp =
        initial_stack_rsp(argv, env, "", layout.stack_top).ok_or(SpawnError::ArgsTooBig)?;

    with_table(|t| {
        let slot = INIT_PID.0;
        assert!(
            t.tasks[slot].is_none(),
            "init's slot {slot} is already taken"
        );
        drop_retired(INIT_PID);
        // The machine's init is a member of the machine's own pid namespace
        // like every process after it, and it is the **first** registration
        // there - which is what makes it pid 1. It used to need no registration
        // at all, because that namespace numbered by slot; now that the numbers
        // are its own (see `crates/pidns`, §6.121), a task that is not
        // registered has no number, and an init without one would leave number
        // 1 to be handed to its first child.
        super::adopt_pid(INIT_PID, &super::root_ns());
        let stack = Stack::new();
        let mut space = AddressSpace::new();
        let mut loaded = load_user(
            &mut space,
            &image,
            interp.as_ref(),
            &layout,
            "",
            interp_name,
            user_rsp,
        )?;
        write_arg_block(space.root(), user_rsp, argv, env, "", &mut loaded);

        let root = space.root();

        // Safety: as in `create`, the stack was just allocated and nothing else
        // can reach it, so the bootstrap state below its top is ours to write.
        let context = unsafe { hal::bootstrap(stack.top(), task_entry, slot, true) };

        t.tasks[slot] = Some(Task {
            context,
            cpu_user: core::sync::atomic::AtomicU64::new(0),
            cpu_system: core::sync::atomic::AtomicU64::new(0),
            cpu_sleep_target: None,
            wall_sleep: None,
            rchar: core::sync::atomic::AtomicU64::new(0),
            wchar: core::sync::atomic::AtomicU64::new(0),
            syscr: core::sync::atomic::AtomicU64::new(0),
            syscw: core::sync::atomic::AtomicU64::new(0),
            nvcsw: core::sync::atomic::AtomicU64::new(0),
            minflt: core::sync::atomic::AtomicU64::new(0),
            majflt: core::sync::atomic::AtomicU64::new(0),
            nivcsw: core::sync::atomic::AtomicU64::new(0),
            start_nanos: crate::hal::since_boot_nanos(),
            // A fresh process starts with no semaphore adjustments: the list is
            // per-process and is *not* inherited by a plain `fork` (measured,
            // `docs/notes/` §6.14); a `clone(CLONE_SYSVSEM)` child shares the
            // parent's and gets it copied in by the clone path afterwards.
            sem_undo: None,
            fpu_live: false,
            priority: Priority::NORMAL,
            stack: Some(stack),
            exited: false,
            group_exit: None,
            ap_runnable: false,
            home_core: super::my_core(),
            last_core: u32::MAX,
            affinity: u64::MAX,
            body: None,
            space: Some(space),
            user: true,
            left_group: false,
            mm: {
                let mm = Mm::with_image(
                    TaskId(slot),
                    root,
                    loaded.frames,
                    loaded.ranges,
                    loaded.bounds,
                    loaded.vmas,
                );
                // The same words the loader just pushed onto this program's
                // stack, kept so `/proc/<pid>/auxv` reports them rather than
                // rebuilding a second vector (`docs/notes/` §6.136).
                mm.set_saved_auxv(loaded.auxv.clone());
                mm
            },
            clear_tid: None,
            // A fresh image has registered no robust list; the libc's startup
            // calls `set_robust_list` once it is running.
            robust_head: core::sync::atomic::AtomicUsize::new(0),
            released: false,
            tgid: TaskId(slot),
            user_entry: Some((loaded.entry, user_rsp)),
            user_resume: None,
            signals: 0,
            siginfo: [signal::SigInfo::ZERO; signal::SIGINFO_SLOTS],
            rtq: signal::RtQueue::new(),
            blocked: 0,
            saved_blocked: 0,
            temporary_blocked: false,
            dispositions: signal::SignalHand::new(signal::Actions::default()),
            alt_stack: None,
            fds: Arc::new(FdTable::with_standard(crate::vfs::tty::global())),
            fs: crate::sched::FsStruct::new(crate::abi::DEFAULT_UMASK),
            fs_ns: None,
            parent: None,
            // Init is nobody's child, so its own kind is unobservable; it is
            // what a `fork` child looks like, which is what its own are.
            exit_signal: signal::SIGCHLD,
            // init leads the first process group, so a command started
            // before any job control exists still has a group to land in.
            pgid: INIT_PID,
            // ...and the first session, of which it is the leader: getty's
            // `setsid` splits away from it, and the orphan test reads the
            // difference between init's session and a getty's.
            session: INIT_PID,
            ctty: None,
            // Init starts as root, like everything the kernel itself spawns.
            identity: Identity::default(),
            // ...and in the machine's own namespace, the one a boot begins in.
            // The machine's one UTS namespace (`crates/uts`'s `init` keeps the
            // first). The id is minted here because the pool is the kernel's;
            // only the first call's is worn, and a number nothing wears is the
            // price of a leaf that cannot mint its own.
            uts: crate::uts::init(crate::vfs::ns::mint()),
            // The machine's own PID namespace: the one a boot begins in, whose
            // numbers are the ones it allocates above (the slot is not the
            // number). This is the field pair every task starts with.
            pid_ns: super::root_ns(),
            pid_ns_children: super::root_ns(),
            // The machine's own time namespace, in both slots, the same way:
            // the first program the kernel starts reads the machine's clocks
            // and its children would be born under them.
            time_ns: crate::vfs::ns::machine_time_ns(),
            time_ns_children: crate::vfs::ns::machine_time_ns(),
            // The machine's own user namespace, the identity map: `init` reads
            // every id as the number it is stored under.
            user_ns: crate::vfs::ns::machine_user_ns(),
            cgroup_ns: None,
            // The machine's own network namespace, which is `None`: every socket
            // call resolves to the stack the boot built.
            net_ns: None,
            // And the machine's own IPC namespace: pid 1's tables are the
            // machine's until it unshares.
            ipc_ns: None,
            pdeathsig: 0,
            subreaper: false,
            no_new_privs: false,
            rlimits: default_rlimits(),
            seccomp_strict: false,
            seccomp_filters: Vec::new(),
            oom_score_adj: 0,
            oom_score_adj_min: 0,
            syscall: None,
            nice: 0,
            ioprio: 0,
            brk_base: loaded.brk,
            brk_pages: 0,
            mmap_cursor: layout.mmap_top,
            stack_top: loaded.stack_top,
            exe: alloc::string::String::new(),
            // The one record of how init was started: `/proc/1/cmdline` and
            // `ps` both read it back, and an empty one reads as a process
            // that has no name at all.
            argv: alloc::sync::Arc::new(argv.to_vec()),
            // Init's environment, likewise the one record: `/proc/1/environ`
            // is what a service manager asks before deciding whether it was
            // started with the variables it expects.
            env: alloc::sync::Arc::new(env.to_vec()),
            child_tid: 0,
            tls: 0,
            itimers: [None; 3],
            timers: [None; TIMER_SLOTS],
            next_timer_id: 0,
            trace: Tracing::default(),
        });
        t.publish_tenant(slot);
        t.queue_ready(INIT_PID, Priority::NORMAL);
        Ok(INIT_PID)
    })
}

/// [`spawn_user`] with arguments and a parent: the process form the `spawn`
/// syscall uses. `argv` is the full argument vector, `argv[0]` being the
/// program name as POSIX frames it - it does not have to match `bytes`' path.
/// `env` is the environment vector, laid out on the child's stack the way the
/// Linux ABI does: `envp` follows the argv NULL, and is what a libc's
/// `environ` and Rust's `env::var` read through. `exe` is the path `bytes`
/// was read from, and is what `/proc/self/exe`
/// reads through; spawn sites that know it pass it, kernel-internal starts
/// that have no name for their image pass an empty string.
///
/// The parent link is what `wait` needs: when the task exits, its parent is
/// woken and reads the exit code.
pub fn try_spawn_user(
    bytes: &[u8],
    priority: Priority,
    parent: TaskId,
    argv: &[String],
    env: &[String],
    redirects: &[Redirect],
    exe: &str,
) -> Result<TaskId, SpawnError> {
    assert!(
        STARTED.load(Ordering::Relaxed),
        "spawn_user() was called before sched::init()"
    );
    let source = crate::mm::elf::Bytes(bytes);
    let image = elf::parse(&source).ok_or(SpawnError::NotExecutable)?;
    // The interpreter, found the same way `execve` finds it. This used to pass
    // none, on the assumption that only `execve` starts dynamic programs -
    // which held only while every program the kernel started itself was static.
    // Alpine's userland is dynamically linked, so the shell the milestones hand
    // the machine to is one of them, and a dynamic program started at its own
    // entry point runs before its relocations are applied: the first call
    // through the GOT jumps to nothing.
    let interp_file = interpreter_source(&image)?;
    let interp = match &interp_file {
        Some((source, _)) => Some(elf::parse(&**source).ok_or(SpawnError::NoInterpreter)?),
        None => None,
    };
    let interp_name = interp_file.as_ref().map(|(_, path)| path.as_str());
    let layout = new_layout(&image, interp.as_ref());
    let user_rsp =
        initial_stack_rsp(argv, env, exe, layout.stack_top).ok_or(SpawnError::ArgsTooBig)?;

    with_table(|t| {
        let slot = t.alloc_slot().ok_or(SpawnError::NoSlot)?;
        drop_retired(TaskId(slot));
        // Its namespace is where its starter's children go, by reference, and
        // it is registered there and at every level above - which is what lets
        // the starter `wait` for it and find it in `/proc` under its own
        // number. In a machine that never unshares this is the init namespace
        // and the call is the identity.
        let child_pid_ns = alloc::sync::Arc::clone(&t.task(parent).pid_ns_children);
        super::adopt_pid(TaskId(slot), &child_pid_ns);
        // ...and the clocks the same way: the program is born in the namespace
        // its starter was pointing its children at, in both slots, and sealing
        // it is the freeze that stops the offsets being written from here on.
        let child_time_ns = alloc::sync::Arc::clone(&t.task(parent).time_ns_children);
        child_time_ns.freeze();
        let stack = Stack::new();
        let mut space = AddressSpace::new();
        let mut loaded = load_user(
            &mut space,
            &image,
            interp.as_ref(),
            &layout,
            exe,
            interp_name,
            user_rsp,
        )?;
        // Read before the space moves into the task: a thread switches to
        // this root, and the group is what remembers it.
        let root = space.root();

        // The argument block is written last, into the stack this task will
        // land on. It is placed from its *top* down - the strings grow
        // towards the program's entry point - and it may span pages, so the
        // write resolves the stack's frames as it crosses them rather than
        // assuming the block lives in one.
        write_arg_block(space.root(), user_rsp, argv, env, exe, &mut loaded);

        // Safety: as in `create`, the stack was just allocated and nothing else
        // can reach it, so the bootstrap state below its top is ours to write.
        let context = unsafe { hal::bootstrap(stack.top(), task_entry, slot, true) };

        // A process's descriptors are its own from the first instruction: the
        // standard three over the console, and nothing of anyone else's - not
        // even the starter's, which is why a pipe end has to be handed over
        // explicitly. What it closes is then its business, not the shell's.
        let fds = Arc::new(FdTable::with_standard(crate::vfs::tty::global()));
        // The child's table is fresh, so it inherits no descriptor the starter
        // happened to be holding - a pipe's write end in the starter's own
        // table, say. That is what makes a pipeline's end-of-file arrive: the
        // reader sees the writers close because nobody else ever had one.
        for &(from, to) in redirects {
            let file = match t.task(parent).fds.clone_at(from) {
                Ok(file) => file,
                Err(_) => return Err(SpawnError::BadFd),
            };
            fds.install_at(file, to).map_err(|_| SpawnError::BadFd)?;
        }

        t.tasks[slot] = Some(Task {
            context,
            cpu_user: core::sync::atomic::AtomicU64::new(0),
            cpu_system: core::sync::atomic::AtomicU64::new(0),
            cpu_sleep_target: None,
            wall_sleep: None,
            rchar: core::sync::atomic::AtomicU64::new(0),
            wchar: core::sync::atomic::AtomicU64::new(0),
            syscr: core::sync::atomic::AtomicU64::new(0),
            syscw: core::sync::atomic::AtomicU64::new(0),
            nvcsw: core::sync::atomic::AtomicU64::new(0),
            minflt: core::sync::atomic::AtomicU64::new(0),
            majflt: core::sync::atomic::AtomicU64::new(0),
            nivcsw: core::sync::atomic::AtomicU64::new(0),
            start_nanos: crate::hal::since_boot_nanos(),
            // A fresh process starts with no semaphore adjustments: the list is
            // per-process and is *not* inherited by a plain `fork` (measured,
            // `docs/notes/` §6.14); a `clone(CLONE_SYSVSEM)` child shares the
            // parent's and gets it copied in by the clone path afterwards.
            sem_undo: None,
            fpu_live: false,
            priority,
            stack: Some(stack),
            exited: false,
            group_exit: None,
            ap_runnable: false,
            home_core: super::my_core(),
            last_core: u32::MAX,
            affinity: u64::MAX,
            body: None,
            space: Some(space),
            user: true,
            left_group: false,
            mm: {
                let mm = Mm::with_image(
                    TaskId(slot),
                    root,
                    loaded.frames,
                    loaded.ranges,
                    loaded.bounds,
                    loaded.vmas,
                );
                // The same words the loader just pushed onto this program's
                // stack, kept so `/proc/<pid>/auxv` reports them rather than
                // rebuilding a second vector (`docs/notes/` §6.136).
                mm.set_saved_auxv(loaded.auxv.clone());
                mm
            },
            clear_tid: None,
            // A fresh image has registered no robust list; the libc's startup
            // calls `set_robust_list` once it is running.
            robust_head: core::sync::atomic::AtomicUsize::new(0),
            released: false,
            tgid: TaskId(slot),
            user_entry: Some((loaded.entry, user_rsp)),
            user_resume: None,
            signals: 0,
            siginfo: [signal::SigInfo::ZERO; signal::SIGINFO_SLOTS],
            rtq: signal::RtQueue::new(),
            blocked: 0,
            saved_blocked: 0,
            temporary_blocked: false,
            dispositions: signal::SignalHand::new(signal::Actions::default()),
            alt_stack: None,
            fds,
            // A new program, not a thread: it gets its own handle copied from
            // the starter's, so what it `chdir`s to does not move the process
            // that launched it.
            fs: t.task(parent).fs.copy(),
            fs_ns: t.task(parent).fs_ns.clone(),
            parent: Some(parent),
            // A program the kernel starts is collected by `wait` the way a
            // `fork` child is, so it is born to report `SIGCHLD`.
            exit_signal: signal::SIGCHLD,
            pgid: t.task(parent).pgid,
            session: t.task(parent).session,
            ctty: t.task(parent).ctty,
            identity: t.task(parent).identity.clone(),
            // Inherited, not copied: a program the kernel starts shares the
            // namespace of whatever started it until it unshares, which is the
            // rule `fork` follows for the same reason.
            uts: Arc::clone(&t.task(parent).uts),
            pid_ns: alloc::sync::Arc::clone(&child_pid_ns),
            pid_ns_children: child_pid_ns,
            time_ns: alloc::sync::Arc::clone(&child_time_ns),
            time_ns_children: child_time_ns,
            // A user namespace has no children's slot, so there is one value to
            // inherit rather than two: the child reads its ids through the
            // namespace of whatever started it until it unshares.
            user_ns: alloc::sync::Arc::clone(&t.task(parent).user_ns),
            cgroup_ns: None,
            // The starter's network namespace, by reference: a program the kernel
            // starts shares the stack of whatever started it, which is the rule
            // `fork` follows.
            net_ns: t.task(parent).net_ns,
            // The starter's IPC namespace, by reference: the objects a program
            // is started with are the tables it was started from, which is the
            // rule `fork` follows too.
            ipc_ns: t.task(parent).ipc_ns.clone(),
            // `execve` keeps the setting - measured - so the new image starts
            // with whatever the process had asked for.
            pdeathsig: t.task(parent).pdeathsig,
            // ...and the subreaper flag too: measured, `execve` preserves it.
            subreaper: t.task(parent).subreaper,
            // `no_new_privs` is one-way and survives `exec` - the whole point of
            // it is that the image cannot have its rights back.
            no_new_privs: t.task(parent).no_new_privs,
            oom_score_adj: t.task(parent).oom_score_adj,
            oom_score_adj_min: t.task(parent).oom_score_adj_min,
            syscall: None,
            nice: t.task(parent).nice,
            ioprio: t.task(parent).ioprio,
            rlimits: t.task(parent).rlimits,
            seccomp_strict: t.task(parent).seccomp_strict,
            // A filter is inherited, not shared: the child gets its own copy of
            // the list, so a filter installed *after* the fork does not appear
            // in the child, and the parent cannot add to the child's.
            seccomp_filters: t.task(parent).seccomp_filters.clone(),
            brk_base: loaded.brk,
            brk_pages: 0,
            mmap_cursor: layout.mmap_top,
            stack_top: loaded.stack_top,
            exe: alloc::string::String::from(exe),
            argv: alloc::sync::Arc::new(argv.to_vec()),
            env: alloc::sync::Arc::new(env.to_vec()),
            child_tid: 0,
            tls: 0,
            itimers: [None; 3],
            timers: [None; TIMER_SLOTS],
            next_timer_id: 0,
            trace: Tracing::default(),
        });
        t.publish_tenant(slot);
        let id = TaskId(slot);
        t.queue_ready(id, priority);
        // A parent waiting for a child wakes here, in the same critical
        // section that made the condition true.
        if t.tasks.get(parent.0).and_then(Option::as_ref).is_some() {
            t.sched.wake(parent);
        }
        // The console's interrupt belongs to the program now, not to the shell
        // that started it: a shell which has spawned a command is waiting, and
        // a Ctrl-C while it waits is aimed at the command.
        let tty = crate::vfs::tty::global();
        // A new task joins the foreground as part of its group, which is the
        // group it inherited - so for the ordinary case this changes nothing
        // and only records that the group is the thing that matters.
        if tty.is_foreground(parent) {
            let pgid = t.task(id).pgid;
            tty.set_foreground(Some(pgid));
        }
        Ok(id)
    })
}

pub fn init() {
    assert!(
        !STARTED.load(Ordering::Relaxed),
        "the scheduler is already running"
    );

    with_table(|t| {
        t.tasks[BOOT_SLOT] = Some(Task::adopted());
        t.publish_tenant(BOOT_SLOT);
        t.set_cur(TaskId(BOOT_SLOT));

        // The scheduler is a task like any other except that its body never
        // returns and it is entered by switching to it rather than by being
        // picked. It starts with interrupts off and stays that way: the only
        // place it enables them is the idle halt.
        //
        // Its slot is named rather than allocated, because it must never take
        // the slot init is going to be born in.
        let id = t.create_at(SCHED_ID.0, scheduler_loop, Priority::CRITICAL, false);
        assert_eq!(
            id, SCHED_ID,
            "the scheduler did not land in its reserved slot"
        );
    });

    STARTED.store(true, Ordering::Relaxed);
}

/// Start a new task running `body` at `priority`. It runs the next time the
/// scheduler gets a turn, not before this returns.
/// Give **this** core its own scheduler task and make it the core's current
/// tenant - the door an AP calls before it runs [`run_scheduler_here`].
pub(crate) fn init_core_scheduler() -> TaskId {
    with_table(|t| t.init_core_scheduler())
}

/// Run this core's scheduler forever.
///
/// Called by a core that has just made its scheduler task (see
/// [`init_core_scheduler`]). It does not return: the loop only leaves this
/// frame when a task it dispatched yields, by resuming the context its first
/// switch saved.
pub(crate) fn run_scheduler_here() {
    // The AP's own clock is armed on its **idle** turns (see `scheduler_loop`),
    // never here: a tick delivered between this call and the loop's first turn
    // would preempt a core that has not yet published its own scheduler as the
    // running task.
    scheduler_loop()
}

pub fn spawn_ap_runnable(body: impl FnOnce() + 'static) -> TaskId {
    assert!(
        STARTED.load(Ordering::Relaxed),
        "spawn_ap_runnable() was called before sched::init()"
    );
    with_table(|t| {
        let id = t.create(body, Priority::NORMAL, true);
        t.task_mut(id).ap_runnable = true;
        t.task_mut(id).home_core = u32::MAX;
        t.queue_ready(id, Priority::NORMAL);
        id
    })
}

/// Start `body` as a task that belongs to `core`: no other core's picker will
/// take it, and when it is armed this returns having already asked `core` to
/// come and look. The one door that places work on a named processor.
pub(crate) fn spawn_on_core(core: u32, body: impl FnOnce() + 'static) -> TaskId {
    assert!(
        STARTED.load(Ordering::Relaxed),
        "spawn_on_core() was called before sched::init()"
    );
    let id = with_table(|t| {
        let id = t.create(body, Priority::NORMAL, true);
        // The mask is expressed here, not just `home_core`: a task born with
        // `u64::MAX` is one that "never expressed a mask", which the picker
        // answers with `home_core` (`policy::may_run_within`), and this door's
        // promise is the opposite - "no other core's picker will take it". A
        // core this machine does not have cannot be named by the membership
        // bit, so then the task belongs to every core it has: the caller's
        // request is answered rather than swallowed.
        #[cfg(target_os = "none")]
        let slot = crate::hal::kernel::slot_of_core(core)
            .unwrap_or(core as usize % crate::percpu::MAX_CPUS);
        #[cfg(not(target_os = "none"))]
        let slot = core as usize % crate::percpu::MAX_CPUS;
        let named = 1u64 << slot;
        t.task_mut(id).home_core = core;
        t.task_mut(id).affinity = if super::online_mask() & named == 0 {
            super::online_mask()
        } else {
            named
        };
        t.queue_ready(id, Priority::NORMAL);
        id
    });
    // The queue is not a door into a parked core: it is asleep in `idle_once`,
    // and nothing between `push_ready` and here brings it back. One wake, for
    // the queue's new head only - a wake per task was measured to land in
    // another core's interrupt frame on this machine's first core.
    #[cfg(target_os = "none")]
    let slot =
        crate::hal::kernel::slot_of_core(core).unwrap_or(core as usize % crate::percpu::MAX_CPUS);
    #[cfg(not(target_os = "none"))]
    let slot = core as usize % crate::percpu::MAX_CPUS;
    if slot != super::my_core() as usize % crate::percpu::MAX_CPUS {
        let _ = crate::hal::wake_core(core);
    }
    id
}

/// Start `body` with `mask` **already expressed**: the task is queued under the
/// mask, so no picker ever sees it without one.
///
/// `spawn` followed by `set_affinity` has a window in which a tick runs the task
/// on the core it was born on, and the selftest's placement case then measures
/// when the syscall arrived rather than where the task is allowed to run. This
/// door is the same shape `spawn_on_core` uses for a single core.
#[cfg(feature = "selftest")]
pub(crate) fn spawn_masked(body: impl FnOnce() + 'static, priority: Priority, mask: u64) -> TaskId {
    assert!(
        STARTED.load(Ordering::Relaxed),
        "spawn_masked() was called before sched::init()"
    );
    let mask = if mask == 0 {
        super::online_mask()
    } else {
        mask
    };
    let id = with_table(|t| {
        let id = t.create(body, priority, true);
        t.task_mut(id).affinity = mask;
        t.queue_ready(id, priority);
        id
    });
    // A parked core is not looking at the queue; the mask naming it is a wake.
    #[cfg(target_os = "none")]
    for core in 0..crate::percpu::MAX_CPUS {
        if mask & (1u64 << core) != 0 && core != super::my_core() as usize % crate::percpu::MAX_CPUS
        {
            let _ = crate::hal::wake_core(core as u32);
        }
    }
    id
}

pub fn spawn(body: impl FnOnce() + 'static, priority: Priority) -> TaskId {
    assert!(
        STARTED.load(Ordering::Relaxed),
        "spawn() was called before sched::init()"
    );
    with_table(|t| {
        let id = t.create(body, priority, true);
        t.queue_ready(id, priority);
        id
    })
}

/// Start a task in ring 3, running the ELF64 image `bytes` at `priority`.
///
/// The image is parsed first, then its pages and a stack are mapped into a
/// fresh address space, so the task's first dispatch goes straight to user
/// mode. The program runs the next time the scheduler gets a turn, not before
/// this returns.
///
/// Nothing about the image is trusted past [`elf::parse`]: a segment that
/// reaches into the kernel half is refused there, and every page placed here comes from frames this code allocates, never from the file's claims.
pub fn spawn_user(bytes: &[u8], priority: Priority) -> TaskId {
    try_spawn_user(bytes, priority, current(), &[], &[], &[], "")
        .expect("spawn_user: not an ELF64 executable mpos can load")
}

/// Test-only door onto the frame-return path of a refused load.
///
/// `load_user` is private to this module, and a `sched::kunit` case is a sibling
/// rather than a child of it, so the case cannot call the real function. This
/// door runs the same call for it and returns what the case needs to see: the
/// refusal and the frame count across it. The image is built below rather than
/// read from a file, because the refusal being pinned is a *short read* - a file
/// on disk that claims more bytes than it holds is refused by `elf::parse`
/// before a frame is taken (`src/mm/elf.rs`'s own check), so no real file can
/// reach the path this checks.
///
/// A `Source` whose `read_at` answers `None` for one page lets the loader place
/// an earlier segment's page, then fail on the second one: the frames taken for
/// the first are the ones a refusal must give back. This is the deterministic
/// half of the fix; the `OutOfMemory` half panics on the kernel before the fix
/// and cannot be named as a case there (`docs/notes/` §8.0.3).
#[cfg(feature = "selftest")]
pub fn refused_load_returns_frames() -> Result<(), String> {
    use crate::mm::elf::Source;
    use crate::mm::{frame_stats, heap_stats};

    // The ELF identity constants are private imports in `elf.rs`, so a caller
    // names their numbers here the way that module's own tests do
    // (`src/mm/elf.rs`'s `const EM_AARCH64: u16 = 183`).
    const EM_X86_64: u16 = 62;
    const EM_AARCH64: u16 = 183;
    const ET_EXEC: u16 = 2;

    /// A file of two page-sized segments whose second page cannot be read.
    /// The bytes hold a valid ELF64 header and two phdrs; what `read_at`
    /// actually answers is decided by `FailingSource`, not by the array.
    struct FailingSource {
        bytes: Vec<u8>,
        /// File offset of the page whose read must fail, after the first page
        /// has already been placed and its frame taken.
        fail_at: usize,
    }

    impl Source for FailingSource {
        fn len(&self) -> usize {
            self.bytes.len()
        }

        fn read_at(&self, offset: usize, buf: &mut [u8]) -> Option<usize> {
            if offset <= self.fail_at && self.fail_at < offset + buf.len() {
                return None;
            }
            let end = offset.checked_add(buf.len())?;
            let src = self.bytes.get(offset..end)?;
            buf.copy_from_slice(src);
            Some(buf.len())
        }
    }

    const PHDR_SIZE: usize = 56;
    const PH_LOAD: u32 = 1;
    let image_base = 0x40_0000usize;
    // Two segments, each one page of file bytes at a distinct virtual page.
    // The second's file bytes sit at PAGE_SIZE, which FailingSource refuses.
    let mut bytes = alloc::vec![0u8; 2 * PAGE_SIZE];
    bytes[0..4].copy_from_slice(&[0x7f, b'E', b'L', b'F']);
    bytes[4] = 2; // ELFCLASS64
    bytes[5] = 1; // ELFDATA2LSB
    bytes[6] = 1; // EV_CURRENT
    bytes[16..18].copy_from_slice(&ET_EXEC.to_le_bytes());
    let machine = if cfg!(target_arch = "x86_64") {
        EM_X86_64
    } else {
        EM_AARCH64
    };
    bytes[18..20].copy_from_slice(&machine.to_le_bytes());
    bytes[24..32].copy_from_slice(&(image_base as u64).to_le_bytes()); // e_entry
    bytes[32..40].copy_from_slice(&64u64.to_le_bytes()); // e_phoff
    bytes[54..56].copy_from_slice(&(PHDR_SIZE as u16).to_le_bytes());
    bytes[56..58].copy_from_slice(&2u16.to_le_bytes()); // e_phnum
    for (index, (vaddr, offset)) in [(image_base, 0usize), (image_base + PAGE_SIZE, PAGE_SIZE)]
        .into_iter()
        .enumerate()
    {
        let ph = 64 + index * PHDR_SIZE;
        bytes[ph..ph + 4].copy_from_slice(&PH_LOAD.to_le_bytes());
        bytes[ph + 4..ph + 8].copy_from_slice(&5u32.to_le_bytes()); // PF_R | PF_X
        bytes[ph + 8..ph + 16].copy_from_slice(&(offset as u64).to_le_bytes());
        bytes[ph + 16..ph + 24].copy_from_slice(&(vaddr as u64).to_le_bytes());
        bytes[ph + 32..ph + 40].copy_from_slice(&(PAGE_SIZE as u64).to_le_bytes()); // filesz
        bytes[ph + 40..ph + 48].copy_from_slice(&(PAGE_SIZE as u64).to_le_bytes()); // memsz
    }
    let source = FailingSource {
        bytes,
        fail_at: PAGE_SIZE,
    };
    let image =
        elf::parse(&source).ok_or_else(|| String::from("the synthetic image did not parse"))?;

    let before = (frame_stats().free, heap_stats().mapped);
    let outcome = {
        let mut space = AddressSpace::new();
        let layout = Layout {
            bias: 0,
            interp_bias: 0,
            stack_top: super::USER_STACK_TOP,
            mmap_top: crate::mm::elf::MMAP_BASE,
        };
        load_user(
            &mut space,
            &image,
            None,
            &layout,
            "refused-load-probe",
            None,
            0,
        )
        .map(|_| ())
    };
    let after = (frame_stats().free, heap_stats().mapped);

    // Print nothing between the two readings: console output grows the log
    // ring's VecDeque, which moves the allocator's free count under us. The
    // parse and the image's own vectors grow the heap, so the frames the heap
    // took for them are not a leak from the load; subtract that growth the way
    // `sched::kunit`'s `stacks_returned` does.
    use crate::case_check;
    case_check!(
        outcome == Err(SpawnError::NotExecutable),
        "a short source read was not refused as ENOEXEC: {outcome:?}"
    );
    let heap_growth = (after.1 - before.1) / PAGE_SIZE;
    let frames_lost = before.0 - after.0;
    case_check!(
        frames_lost == heap_growth,
        "a refused load leaked frames: {frames_lost} frames consumed, \
         {heap_growth} of them the heap's own growth"
    );
    Ok(())
}

/// Test-only door onto the lazy-description rules.
///
/// The same shape [`refused_load_returns_frames`] uses: the check belongs to
/// this module's private function, a `sched::kunit` case is a sibling that
/// cannot call it, and the synthetic image is built here because the claims
/// are about *geometry* - layouts no linker emits, which no real file carries.
///
/// The counterfactuals are the four refusals: an offset that disagrees with
/// its vaddr modulo the page size, two segments sharing a page, a pure-bss
/// segment starting mid-page, and a bias that is not page-aligned. Each one
/// mapped lazily would place an image the fault path cannot answer for.
#[cfg(feature = "selftest")]
pub fn lazy_layout_rules() -> Result<(), String> {
    use crate::case_check;

    const PHDR_SIZE: usize = 56;
    const PH_LOAD: u32 = 1;
    const EM_X86_64: u16 = 62;
    const EM_AARCH64: u16 = 183;
    const ET_EXEC: u16 = 2;
    const IMAGE_BASE: usize = 0x40_0000;

    /// Assemble a `PT_LOAD`-per-entry ELF64 with each segment's
    /// `(vaddr, file offset, filesz, memsz)` given directly.
    fn elf_with(segments: &[(usize, usize, usize, usize)]) -> alloc::vec::Vec<u8> {
        let mut bytes = alloc::vec![0u8; 2 * PAGE_SIZE];
        bytes[0..4].copy_from_slice(&[0x7f, b'E', b'L', b'F']);
        bytes[4] = 2;
        bytes[5] = 1;
        bytes[6] = 1;
        bytes[16..18].copy_from_slice(&ET_EXEC.to_le_bytes());
        let machine = if cfg!(target_arch = "x86_64") {
            EM_X86_64
        } else {
            EM_AARCH64
        };
        bytes[18..20].copy_from_slice(&machine.to_le_bytes());
        bytes[24..32].copy_from_slice(&(IMAGE_BASE as u64).to_le_bytes());
        bytes[32..40].copy_from_slice(&64u64.to_le_bytes());
        bytes[54..56].copy_from_slice(&(PHDR_SIZE as u16).to_le_bytes());
        bytes[56..58].copy_from_slice(&(segments.len() as u16).to_le_bytes());
        for (index, &(vaddr, offset, filesz, memsz)) in segments.iter().enumerate() {
            let ph = 64 + index * PHDR_SIZE;
            bytes[ph..ph + 4].copy_from_slice(&PH_LOAD.to_le_bytes());
            bytes[ph + 4..ph + 8].copy_from_slice(&5u32.to_le_bytes());
            bytes[ph + 8..ph + 16].copy_from_slice(&(offset as u64).to_le_bytes());
            bytes[ph + 16..ph + 24].copy_from_slice(&(vaddr as u64).to_le_bytes());
            bytes[ph + 32..ph + 40].copy_from_slice(&(filesz as u64).to_le_bytes());
            bytes[ph + 40..ph + 48].copy_from_slice(&(memsz as u64).to_le_bytes());
        }
        bytes
    }

    /// `Some(layable)` for a layout that parses, `None` for one `elf::parse`
    /// refuses first. The distinction matters because a `Result` return keeps
    /// the case alive: `expect` here would panic and end the machine, and
    /// `panic = "abort"` hides every case after it.
    fn layable(segments: &[(usize, usize, usize, usize)]) -> Result<bool, alloc::string::String> {
        let bytes = elf_with(segments);
        let Some(image) = elf::parse(&bytes) else {
            return Err(alloc::format!(
                "the synthetic image did not parse: {segments:?}"
            ));
        };
        Ok(segments_layable(&image, 0))
    }

    let congruent = layable(&[
        (IMAGE_BASE, 0, PAGE_SIZE, PAGE_SIZE),
        (
            IMAGE_BASE + PAGE_SIZE,
            PAGE_SIZE,
            PAGE_SIZE,
            PAGE_SIZE + 0x100,
        ),
    ]);
    case_check!(
        congruent == Ok(true),
        "a congruent, page-separated layout refused the lazy description: {congruent:?}"
    );
    // The incongruent offset stays *inside the file*: `elf::parse` refuses a
    // segment whose bytes run past the end before the geometry is ever asked,
    // and a refusal there would be the parse's answer, not the lazy rule's.
    let incongruent = layable(&[(IMAGE_BASE, 0x10, PAGE_SIZE, PAGE_SIZE)]);
    case_check!(
        incongruent == Ok(false),
        "an offset incongruent with its vaddr was not refused: {incongruent:?}"
    );
    let sharing = layable(&[
        (IMAGE_BASE, 0, PAGE_SIZE, PAGE_SIZE + 0x800),
        (IMAGE_BASE + PAGE_SIZE + 0x400, PAGE_SIZE, 0x400, 0x400),
    ]);
    case_check!(
        sharing == Ok(false),
        "two segments sharing a page were not refused: {sharing:?}"
    );
    let bss_only = layable(&[
        (IMAGE_BASE, 0, PAGE_SIZE, PAGE_SIZE),
        (IMAGE_BASE + PAGE_SIZE + 0x10, PAGE_SIZE, 0, 0x1000),
    ]);
    case_check!(
        bss_only == Ok(false),
        "a bss-only segment past a page boundary was not refused: {bss_only:?}"
    );
    let bytes = elf_with(&[(IMAGE_BASE, 0, PAGE_SIZE, PAGE_SIZE)]);
    let Some(image) = elf::parse(&bytes) else {
        return Err(String::from("the bias probe's image did not parse"));
    };
    case_check!(
        !segments_layable(&image, 0x1234),
        "a non-page-aligned bias was not refused"
    );
    Ok(())
}
