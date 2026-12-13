//! `/proc`: the kernel's own facts, spelled as files.
//!
//! Nothing here is storage. Every read runs a generator that asks the kernel
//! what is true *now* - which is the whole point of the filesystem: a program
//! that wants to know how long the machine has been up, or what is mounted
//! where, reads a file for it, and the answer is current by construction.
//!
//! It is also the filesystem OpenRC's `procfs` service mounts first, and the
//! one half of userland (`mountinfo`, `ps`, anything reading `/proc/self`)
//! quietly assumes is there. A missing `/proc/mounts` is not one service
//! failing; it is every tool that asks "what is mounted" being told nothing.
//!
//! Half of this tree is *not* fixed. `/proc/<pid>` exists because a process
//! does, `/proc/<pid>/fd/3` because a descriptor does, and `/proc/self` is a
//! different directory depending on who reads it. Those directories are built
//! on demand and answered by asking the scheduler, so a listing of `/proc` is
//! a list of the processes running at that moment rather than a shape decided
//! when the filesystem was mounted.

use alloc::borrow::Cow;
use alloc::boxed::Box;
use alloc::collections::BTreeMap;
use alloc::string::String;
use alloc::sync::Arc;
use alloc::vec::Vec;
use core::sync::atomic::{AtomicU64, Ordering};

use crate::sync::spin::RefLock;

use super::{FileSystem, Ino, Inode, Metadata, NodeKind, VfsError, VfsResult};
use crate::mm::vm::MapFlags;

/// What a generated file reads back as: a function of the moment.
///
/// `None` is not "empty", it is "the thing this file reports no longer
/// exists" - a process that exited between the listing that named it and the
/// read that opened it. That is `ENOENT` and not a zero-byte file, because a
/// `ps` that read an empty `/proc/57/stat` would print a process with no name
/// and no parent rather than skipping one that has already gone.
/// What a generated file's body is.
///
/// Bytes rather than `String`, because not every file here is text:
/// `/proc/<pid>/auxv` is a sequence of native-endian `u64` pairs, and a value
/// like `0x0000_0080` puts bytes in it that are not valid UTF-8, so a `String`
/// could not carry the file at all. Every other generator hands text, which
/// converts without a copy (`String::into_bytes`), so only that one node knows
/// the difference (`docs/notes/` §6.136).
type Generator = Box<dyn Fn() -> Option<alloc::vec::Vec<u8>> + Send + Sync>;

/// The generator of a node whose body is **as large as something a program
/// steers**: `/proc/<pid>/maps`, `smaps`, `numa_maps` - one line per mapping of
/// the process being described, so a program that maps twenty thousand ranges
/// and reads its own file asks the kernel to build a megabyte of text.
///
/// These are the generators that answer the machine's refusal instead of
/// letting the heap end it. Measured (`docs/notes/` §8.0.5): a program holding
/// ~20 000 mappings read its own `maps`, the renderer grew one `String` past
/// 600 KiB, the doubling asked for 1 245 184 bytes with no frames left, and the
/// machine stopped on `mpos: allocation failed: 1245184 bytes aligned 8`. Linux
/// never builds the file at all - `seq_file` renders one record at a time into a
/// `PAGE_SIZE` buffer - so the honest answer here is the one its own `seq_read`
/// gives when even that fails: `ENOMEM`.
type LargeGenerator = Box<dyn Fn() -> VfsResult<alloc::vec::Vec<u8>> + Send + Sync>;

/// What a generated file's own **open** answers, for the files Linux's
/// `proc_reg_open` gives a `proc_open` that does real work: `/proc/<pid>/auxv`
/// and `/proc/<pid>/environ` grab the task's address space there (`mm_access`),
/// which is where the two refusals come from - `ESRCH` for a task whose memory
/// is gone and `ENOENT` for a number that names nothing
/// (the z.c probe, and `s.c` for the stranger whose `EACCES` the
/// permission word answers first).
///
/// The body is captured here too, not only checked: Linux's open holds the
/// address space it grabbed, so the descriptor keeps serving after the task
/// dies (the q.c probe: 16 bytes while live, 352 more after the
/// child was killed and reaped).
type Capture = Box<dyn Fn() -> VfsResult<alloc::sync::Arc<alloc::vec::Vec<u8>>> + Send + Sync>;

/// The generator of a node whose body is text and always was: `/proc/sys`'s
/// knobs and the links, neither of which has a binary member.
type TextGenerator = Box<dyn Fn() -> Option<String> + Send + Sync>;

/// What a writable generated file does with a write: how `sysctl -w` and
/// OpenRC's `hostname` service name the system.
type Writer = Box<dyn Fn(&str) -> VfsResult<()> + Send + Sync>;

/// A directory's fixed children: each entry with the kind it was added with.
type Entries = RefLock<BTreeMap<String, (Arc<dyn Inode>, NodeKind)>>;

/// One generated file. Its size is its content's, recomputed on every
/// `stat` - a file whose contents are "how long has the machine been up"
/// does not have a size that stays still, and pretending otherwise is the
/// kind of lie a `cp` trips over.
/// The owner a node of a described process inherits.
///
/// Linux's procfs makes `/proc/<pid>` and everything it lists carry the ids of
/// the process (`mpos_cred::task_dump_owner`, measured on a current host:
/// the powner*.c probe), and takes them back to root's for a
/// process that has made itself un-dumpable - except the directories that name
/// the process, which keep its ids whatever it did. A node is therefore born
/// with no owner and told one when the directory that listed it knows the
/// process; until then it is root's, which is what a node outside `/<pid>`
/// is.
struct Inherited {
    owner: RefLock<(u32, u32)>,
}

impl Inherited {
    fn new() -> Inherited {
        Inherited {
            owner: RefLock::new((0, 0)),
        }
    }

    fn get(&self) -> (u32, u32) {
        crate::sync::irq::with(|cs| *self.owner.borrow(cs).borrow())
    }

    fn set(&self, owner: (u32, u32)) {
        crate::sync::irq::with(|cs| *self.owner.borrow(cs).borrow_mut() = owner);
    }
}

struct ProcFile {
    ino: Ino,
    /// The owner this node inherits from the process it describes.
    owner: Inherited,
    generate: Generator,
    /// The body captured by this file's own `open`, when the file is one whose
    /// open is a real step rather than a formality ([`Capture`]). `None` for
    /// every ordinary generated file, whose body is rendered on each read.
    capture: Option<Capture>,
    /// See [`LargeGenerator`]: `Some` for the files whose length is the number
    /// of the calling process's mappings, `None` for the ones whose body is
    /// fixed. A node is one or the other, never both.
    large: Option<LargeGenerator>,
    /// The permission bits Linux gives *this* file, when they are not the
    /// read-only default every generated file here carries. Zero means that
    /// default, which is what every file but `/proc/<pid>/environ` reports.
    mode: u32,
    /// The file's own `st_size`, when the answer is known before the file is
    /// read. Zero means the default: Linux reports no size for a file whose
    /// contents are generated on the read, because the length is not known
    /// until it is asked for and asking is the work.
    size: u64,
    /// The process this file describes, when access to it is the *ptrace*
    /// question rather than the word's: `maps`/`smaps` report `0444` and still
    /// refuse another user with `EACCES`, because Linux runs
    /// `ptrace_may_access` on them (the p.c probe, measured).
    describes: Option<usize>,
    /// The body this instance last rendered, kept so a read that arrives in
    /// several chunks cannot splice two snapshots together. Held as the `Vec`
    /// the renderer produced rather than as an `Arc<[u8]>`: converting between
    /// the two copies the whole body, and for `maps` that copy is the difference
    /// between one megabyte and two on a machine that has run out.
    ///
    /// A generated file's content is not fixed: `/proc/<pid>/maps` is a
    /// different file once the process maps another page, and a reader that
    /// hands the kernel a small buffer first - `File::read_to_end` in std starts
    /// at 32 bytes and doubles - gets its offsets applied to *different* text
    /// each time. Measured on a guest: `t-maps` read its own `maps` while its
    /// buffer growth mapped a page, and the file came back with one `rw-s` span
    /// printed twice, an unnamed inode-`0` line above the named one
    /// (`docs/notes/` §6.68). Linux materialises a seq_file once per open for
    /// exactly this reason; here the snapshot is refreshed when a read starts at
    /// offset zero (a fresh open) and reused by the chunks that follow.
    rendered: RefLock<Option<Arc<alloc::vec::Vec<u8>>>>,
}

impl Inode for ProcFile {
    /// `maps`/`smaps` describe the process, so Linux's `ptrace_may_access`
    /// answers for them; every other generated file is its own word's business.
    fn describes_task(&self) -> Option<usize> {
        self.describes
    }

    /// The file's own `open`, for the two nodes whose open is a real step:
    /// `/proc/<pid>/auxv` and `/proc/<pid>/environ` grab a task's address space
    /// here, which is where Linux's `ESRCH` for a dead task comes from, and the
    /// bytes they grabbed are what the descriptor goes on serving ([`Capture`],
    /// [`memory_file`]).
    ///
    /// Asked by the open handler *after* the shape, the permission word and the
    /// flags have answered, because that is Linux's order: `open("/proc/<root>
    /// zombie>/auxv")` as a stranger is `EACCES`, not `ESRCH` (measured,
    /// the s.c probe).
    fn open_check(&self) -> VfsResult<()> {
        let Some(capture) = &self.capture else {
            return Ok(());
        };
        let bytes = capture()?;
        crate::sync::irq::with(|cs| {
            *self.rendered.borrow(cs).borrow_mut() = Some(bytes);
        });
        Ok(())
    }

    /// A generated **read-only** file has no writer, and Linux's open asks the
    /// *method* rather than the permission: `proc_reg_open` refuses
    /// `FMODE_WRITE` when the inode is not writable, so root's
    /// `open("/proc/self/personality", O_WRONLY)` is `EACCES` - not a descriptor
    /// whose first `write` then fails.
    ///
    /// Measured: the host answered `EACCES(13)` where this kernel used to hand
    /// back a descriptor and answer `EOPNOTSUPP(95)` on the write
    /// (`t-proc-words`, which had to be fixed rather than taught to accept the
    /// wrong errno). The writable generated files are [`ProcCtl`], which keeps
    /// the default `true`. This is `nothing-writable`'s rule (item 146) applied
    /// to the whole generated half of the tree.
    fn has_write_method(&self) -> bool {
        false
    }

    /// procfs reports a word and keeps none, and Linux answers access by that
    /// word: `0400` `maps`/`environ` is the owner's, `0444` `status` is
    /// everyone's, `0500` `fd` is search-only (`Inode::mode_polices_access`).
    fn mode_polices_access(&self) -> bool {
        true
    }

    fn owner(&self) -> (u32, u32) {
        self.owner.get()
    }

    fn adopt_process(&self, ids: crate::cred::Ids, dumpable: u8) {
        self.owner.set(crate::cred::task_dump_owner(ids, dumpable));
    }

    /// The timestamps are accepted and dropped: Linux answers `0` for the
    /// three `utimensat(2)` shapes on this node (the p2.c probe,
    /// 2026-10-30), so the store that cannot keep them is not a refusal.
    fn set_times(&self, _atime: u64, _mtime: u64) -> VfsResult<()> {
        Ok(())
    }

    fn refuses_mode_change(&self) -> bool {
        // Nothing here can be written into a node's bits - Linux's procfs
        // has no `setattr` either, and answers `EPERM` to root for the
        // same call (`docs/notes/` §3.17, item 138).
        true
    }

    fn metadata(&self) -> Metadata {
        // Size zero, as Linux reports for the files it generates: the answer
        // is not known until it is asked for, and asking is the work. A
        // generator that ran here would run during every directory listing -
        // and /proc/mounts' generator walks the tree, which walks /proc. The
        // one file whose length *is* known when the tree is built says so
        // instead: `/proc/cmdline` is the command line the machine booted
        // with, and Linux reports its length (measured on a current host: 86
        // bytes, the file's own content including its newline).
        Metadata {
            ino: self.ino,
            kind: NodeKind::File,
            size: self.size,
        }
    }

    fn mode(&self) -> u32 {
        if self.mode == 0 {
            PROC_RO_FILE_MODE
        } else {
            self.mode
        }
    }

    fn read_at(&self, offset: u64, buf: &mut [u8]) -> VfsResult<usize> {
        // A read that starts at zero is a new file: re-render, so a second open
        // (or a re-read from the beginning) sees the process as it is now. Any
        // other offset continues whichever snapshot this instance already
        // produced - the one thing a chunked reader must be able to rely on.
        //
        // A file whose body its *open* captured is the exception: that body is
        // the descriptor's for its whole life (Linux's open holds the address
        // space it grabbed), and re-asking would hand a read that arrived after
        // the task died something the open never promised.
        let mut content = if offset == 0 && self.capture.is_none() {
            None
        } else {
            crate::sync::irq::with(|cs| self.rendered.borrow(cs).borrow().clone())
        };
        let content = match content.take() {
            Some(text) => text,
            None => {
                let body = match &self.large {
                    Some(generate) => generate()?,
                    None => (self.generate)().ok_or(VfsError::NoEntry)?,
                };
                let fresh: Arc<alloc::vec::Vec<u8>> = Arc::new(body);
                crate::sync::irq::with(|cs| {
                    *self.rendered.borrow(cs).borrow_mut() = Some(Arc::clone(&fresh));
                });
                fresh
            }
        };
        let bytes: &[u8] = content.as_slice();
        let start = offset.min(bytes.len() as u64) as usize;
        let end = (start + buf.len()).min(bytes.len());
        buf[..end - start].copy_from_slice(&bytes[start..end]);
        Ok(end - start)
    }

    // No `write_at`: the default answers `Unsupported`, and that is the
    // correct answer for everything here except the sysctls, which carry
    // their own.
}

/// `/proc/<pid>/pagemap`: one 64-bit word per page of the task's address space,
/// saying what the page tables have behind that page.
///
/// The shape is Linux's, measured before it was written down
/// (the p.c/q.c/s.c probes, Linux 7.2.14, item 269): `0400` and
/// `st_size` **0**; the offset is a byte offset into a file of 8-byte words, so
/// a read that is not a whole number of words - or that starts anywhere but a
/// word boundary - is `EINVAL(22)`, while a read past the top of the address
/// space is a plain end-of-file (`0` bytes, no error). The bits a word carries:
/// `1 << 63` present, `1 << 56` exclusively mapped, `1 << 61` a file page or a
/// shared anonymous page, `1 << 55` soft-dirty, bits 0..54 the physical frame
/// number.
///
/// Three of those are *derived* facts here rather than counters, and each is
/// the honest version of what this kernel can answer:
///
/// - the **frame number is always 0**, which is exactly what Linux shows an
///   unprivileged reader (`CAP_SYS_ADMIN`'s frame numbers are not served, and
///   naming the frame a page of another process sits in is a capability, not a
///   reading);
/// - **soft-dirty is always set inside a VMA**, because nothing in this kernel
///   has ever cleared a reference - which is Linux's state before the first
///   `/proc/<pid>/clear_refs` write; the cleared state is a named gap, not a
///   silently zeroed bit (the p.c probe, where an untouched page of
///   a touched mapping reads `0x0080_0000_0000_0000`, soft-dirty alone);
/// - **exclusive** is a model: there is no page mapcount here, a private page
///   is this address space's own copy (the kernel copies rather than sharing),
///   and a `MAP_SHARED` mapping is the only thing two processes share - so
///   "present and not shared" is what "exclusively mapped" can honestly mean.
///
/// And one gap is deliberate: an address outside every VMA reads **all zero**
/// (measured at `vaddr 0`, where Linux answers `0x0`), not "soft-dirty" - the
/// two answers come from different questions and Linux's own host agrees.
///
/// The permission order is Linux's too, and it is why this node leans on
/// [`Inode::describes_task`] rather than checking at the open: a stranger
/// opening a dead task's pagemap is `EACCES`, not `ESRCH` (the s.c probe),
/// so the ptrace gate must answer before the address space is even asked about.
#[cfg(target_os = "none")]
struct PageMap {
    ino: Ino,
    /// The owner this node inherits from the process it describes.
    owner: Inherited,
    /// The task whose address space the words describe.
    pid: usize,
}

/// The `/proc/<pid>/pagemap` node for one task, under the thread's name and the
/// process's, the way Linux binds it: the words are the group's `mm`, so both
/// names read one address space.
#[cfg(target_os = "none")]
fn pagemap_file(pid: usize) -> Arc<dyn Inode> {
    Arc::new(PageMap {
        ino: next_ino(),
        owner: Inherited::new(),
        pid,
    })
}

/// Linux's pagemap bits, from the mapping `fs/proc/task_mmu.c` documents and
/// measured on the pages themselves: present, exclusively mapped, a file page
/// or a shared anonymous page, and soft-dirty.
// The four bit constants and the two pure helpers around them are read by the
// machine's `read_at`, and by the host unit tests that pin the arithmetic. The
// host build itself has no caller, so it would report them dead - the shape
// `src/vfs/pipe.rs`'s machine-only fields already use.
#[cfg_attr(not(target_os = "none"), allow(dead_code))]
const PAGEMAP_SOFT_DIRTY: u64 = 1 << 55;
#[cfg_attr(not(target_os = "none"), allow(dead_code))]
const PAGEMAP_EXCLUSIVE: u64 = 1 << 56;
#[cfg_attr(not(target_os = "none"), allow(dead_code))]
const PAGEMAP_FILE_OR_SHARED_ANON: u64 = 1 << 61;
#[cfg_attr(not(target_os = "none"), allow(dead_code))]
const PAGEMAP_PRESENT: u64 = 1 << 63;

/// Which pages one read of `/proc/<pid>/pagemap` covers: the index of the first
/// page, and how many whole words it may answer.
///
/// Linux's own file is a byte stream of 8-byte words with no length: the offset
/// is a *byte* offset even though the caller thinks in page indices, so a read
/// that is not word-aligned is `EINVAL(22)` rather than a short read (measured:
/// `pread(fd, &u64, 8, page * 8 + 1)` is `-1 EINVAL`, and `pread(fd, buf, 4, …)`
/// is too). Past the top of the address space there is no word to answer, and
/// the emptiness is an end-of-file - the measured `0` bytes at `1 << 40` and
/// `(1 << 46) * 8` - not an error. A read that starts inside the space and runs
/// past its top answers the words it has.
#[cfg_attr(not(target_os = "none"), allow(dead_code))]
fn pagemap_span(offset: usize, len: usize, limit: usize) -> VfsResult<(usize, usize)> {
    if offset % 8 != 0 || len % 8 != 0 {
        return Err(VfsError::Invalid);
    }
    let first = offset / 8;
    let top = limit / crate::mm::pframe::PAGE_SIZE;
    if first >= top {
        return Ok((first, 0));
    }
    Ok((first, (len / 8).min(top - first)))
}

/// The word `/proc/<pid>/pagemap` reports for one page, given the four facts
/// this kernel can establish about it.
///
/// `inside` is "some VMA maps this address", and it is load-bearing: a page
/// outside every mapping reads `0`, while a page inside one that has no frame
/// reads soft-dirty alone (both measured, the p.c probe). The other
/// three are only meaningful for a page that has a frame.
#[cfg_attr(not(target_os = "none"), allow(dead_code))]
fn pagemap_entry(present: bool, inside: bool, file: bool, shared: bool) -> u64 {
    if !inside {
        return 0;
    }
    let mut word = PAGEMAP_SOFT_DIRTY;
    if present {
        word |= PAGEMAP_PRESENT;
        if !shared {
            // A private page is this address space's own copy: no mapcount,
            // but the kernel copies rather than shares, so "not shared" is
            // what "exclusively mapped" honestly is here.
            word |= PAGEMAP_EXCLUSIVE;
        }
        if file {
            word |= PAGEMAP_FILE_OR_SHARED_ANON;
        }
    }
    word
}

/// The whole answer for one address: which VMA describes it, whether it has a
/// frame, and therefore which word it reads.
///
/// The classification is [`address_facts`] - the same walk `mem` uses, because
/// both files ask the same question of the same structure - and the frame
/// question is one page-table walk per page ([`crate::sched::page_present`],
/// which re-enters the table so a walk over 262144 pages does not hold
/// interrupts off).
#[cfg(target_os = "none")]
fn pagemap_word(facts: &crate::sched::MapFacts, pid: usize, vaddr: usize) -> u64 {
    let described = address_facts(facts, vaddr);
    if !described.inside {
        return 0;
    }
    let present = crate::sched::page_present(pid, vaddr);
    pagemap_entry(present, described.inside, described.file, described.shared)
}

#[cfg(target_os = "none")]
impl Inode for PageMap {
    /// The words describe a task's address space, so the ptrace gate answers
    /// for this node exactly as it does for `maps`: a stranger who may not
    /// inspect the task is `EACCES` (the s.c probe).
    fn describes_task(&self) -> Option<usize> {
        Some(self.pid)
    }

    /// Linux's `pagemap_open` -> `proc_mem_open` -> `mm_access`: the address
    /// space is taken at the open, and a task that no longer has one is
    /// `ESRCH(3)` while a number that names nothing is `ENOENT(2)` (both
    /// measured, the p.c probe and `s.c`).
    ///
    /// The permission word has already answered by the time this runs, which is
    /// Linux's order: the stranger's refusal is `EACCES`, even for a zombie
    /// (the s.c probe).
    fn open_check(&self) -> VfsResult<()> {
        match crate::sched::address_space_of(crate::sched::TaskId(self.pid)) {
            crate::sched::TaskMemory::Bytes(_) => Ok(()),
            crate::sched::TaskMemory::NoMemory => Err(VfsError::NoProcess),
            crate::sched::TaskMemory::NoTask => Err(VfsError::NoEntry),
        }
    }

    /// A read-only file has no writer, and Linux answers access by the method
    /// rather than by the permission (item 146's rule): `open(…, O_WRONLY)` on
    /// it is `EACCES`, not a descriptor whose write then fails.
    fn has_write_method(&self) -> bool {
        false
    }

    fn mode_polices_access(&self) -> bool {
        true
    }

    fn owner(&self) -> (u32, u32) {
        self.owner.get()
    }

    fn adopt_process(&self, ids: crate::cred::Ids, dumpable: u8) {
        self.owner.set(crate::cred::task_dump_owner(ids, dumpable));
    }

    /// The timestamps are accepted and dropped, as on every generated node here
    /// (Linux answers `0` for the three `utimensat(2)` shapes, item 138).
    fn set_times(&self, _atime: u64, _mtime: u64) -> VfsResult<()> {
        Ok(())
    }

    fn refuses_mode_change(&self) -> bool {
        true
    }

    fn metadata(&self) -> Metadata {
        // `st_size` 0, which is Linux's: the number of words is the address
        // space's business and the file is a stream of them (measured,
        // the p.c probe).
        Metadata {
            ino: self.ino,
            kind: NodeKind::File,
            size: 0,
        }
    }

    /// `0400`, Linux's word for the file, and the reason a stranger cannot read
    /// it even without the ptrace question.
    fn mode(&self) -> u32 {
        0o400
    }

    fn read_at(&self, offset: u64, buf: &mut [u8]) -> VfsResult<usize> {
        let (first, count) = pagemap_span(offset as usize, buf.len(), crate::mm::elf::USER_LIMIT)?;
        if count == 0 {
            // Past the top of the address space: end of file, not a refusal.
            return Ok(0);
        }
        let Some(facts) = crate::sched::map_facts(self.pid) else {
            // The task died between the open and this read. Linux's open holds
            // the `mm`, so its descriptor keeps serving; this one holds none,
            // and answering a stale body would be worse than saying so
            // (`docs/notes/` §6.150's named gap).
            return Err(VfsError::NoEntry);
        };
        let mut written = 0;
        for index in first..first + count {
            let word = pagemap_word(&facts, self.pid, index * crate::mm::pframe::PAGE_SIZE);
            buf[written..written + 8].copy_from_slice(&word.to_le_bytes());
            written += 8;
        }
        Ok(written)
    }
}

/// The `/proc/<pid>/mem` node: the target's address space as one byte stream,
/// addressed by **virtual address**.
///
/// Linux's shape was measured before this was written (the n.c probe,
/// 7.2.14): the offset *is* the address and needs no alignment; a page no VMA
/// covers is `EIO(5)`, at `vaddr 0` and at the top of the user half alike; a
/// transfer that runs off the end of a mapping answers the bytes it had (a read
/// of 16 running into a hole answered `8`, a write of 8 across one answered
/// `4`); a `PROT_READ` page takes a write and a `PROT_NONE` page takes both,
/// which is Linux's `FOLL_FORCE` and the reason
/// [`crate::sched::populate_forced_page_at`] exists; a descriptor opened for
/// reading alone answers `EBADF(9)` to a write, which the fd layer already says
/// before the node is asked; and the open is the same ladder as `pagemap`'s -
/// the ptrace question first (`EACCES`, even for a zombie), then the address
/// space (`ESRCH(3)` for one that is gone, `ENOENT(2)` for a number that names
/// nothing).
///
/// Writing is not a plain store: a page a `fork` still shares has to be broken
/// first (Linux's `FOLL_FORCE|FOLL_WRITE` does), or the bytes would land in the
/// frame the other process still maps. [`crate::sched::break_cow_at`] is that
/// step, and it is why [`crate::sched::write_user_of`] - which deliberately does
/// not break one - is not enough on its own.
///
/// The one thing the descriptor does **not** do that Linux's does is hold the
/// `mm`: a target that dies after the open leaves this node with nothing to read
/// and it answers `ESRCH`, where Linux's open file keeps serving. That is the
/// same named gap `pagemap` carries (`docs/notes/` §6.150), not a new one.
#[cfg(target_os = "none")]
struct ProcessMem {
    ino: Ino,
    /// The owner this node inherits from the process it describes.
    owner: Inherited,
    /// The task whose address space the stream addresses.
    pid: usize,
}

/// The `/proc/<pid>/mem` node for one task, under both of its names, the way
/// Linux binds it: both names address the group's `mm`.
#[cfg(target_os = "none")]
fn process_mem_file(pid: usize) -> Arc<dyn Inode> {
    Arc::new(ProcessMem {
        ino: next_ino(),
        owner: Inherited::new(),
        pid,
    })
}

/// Where one `read`/`write` of `/proc/<pid>/mem` starts, in the address space it
/// names.
///
/// The file's offset **is** a virtual address, so the fd layer's rules are the
/// address's: a negative `loff_t` is `EINVAL(22)` before this node is reached
/// (measured: `pread(fd, …, -8)`), and an address at or above the machine's user
/// limit is `EIO(5)` - the same answer a page in no VMA gives, and what Linux
/// answers at `1 << 47` (the n.c probe).
#[cfg_attr(not(target_os = "none"), allow(dead_code))]
fn mem_address(offset: u64, limit: usize) -> VfsResult<usize> {
    if offset & (1 << 63) != 0 {
        return Err(VfsError::Invalid);
    }
    let addr = offset as usize;
    if addr >= limit {
        return Err(VfsError::Unmapped);
    }
    Ok(addr)
}

/// What the describing ranges say about one address: whether a mapping covers
/// it, whether that mapping is a file's, and whether more than this process can
/// see it.
///
/// One walk, because `pagemap` and `mem` ask the same question of the same
/// structure - the table `maps`/`smaps` read
/// ([`crate::sched::map_facts`]) - and two copies of it would drift.
#[cfg(target_os = "none")]
#[derive(Clone, Copy)]
struct AddressFacts {
    inside: bool,
    file: bool,
    shared: bool,
}

#[cfg(target_os = "none")]
fn address_facts(facts: &crate::sched::MapFacts, vaddr: usize) -> AddressFacts {
    use crate::mm::vma::VmaKind;
    let mut answer = AddressFacts {
        inside: false,
        file: false,
        shared: false,
    };
    for vma in facts.vmas.iter() {
        if vaddr >= vma.start && vaddr < vma.end {
            answer.inside = true;
            if let VmaKind::Frames {
                shared: is_shared, ..
            } = &vma.kind
            {
                answer.file = true;
                answer.shared = *is_shared;
            }
            return answer;
        }
    }
    // The eager ranges are a file's bytes read into this process's own frames,
    // so they are file pages - except the stack, which is the process's own
    // memory and reads as anonymous (`MappedRange` has no `[stack]` bit; the
    // name is the shipped way `vm_book` tells them apart, `src/mm/vma.rs`).
    for range in &facts.eager {
        if vaddr >= range.start && vaddr < range.end {
            answer.inside = true;
            answer.file = range.name.as_deref() != Some("[stack]");
            return answer;
        }
    }
    // The program break is a range of its own in the table, and it is anonymous.
    answer.inside = facts
        .heap
        .is_some_and(|(start, end)| vaddr >= start && vaddr < end);
    answer
}

/// The address a transfer starts at, the describing ranges it is classified
/// against, and the space root the copy reaches - the preamble both halves
/// share.
#[cfg(target_os = "none")]
fn mem_start(pid: usize, offset: u64) -> VfsResult<(usize, crate::sched::MapFacts, usize)> {
    let addr = mem_address(offset, crate::mm::elf::USER_LIMIT)?;
    let Some(facts) = crate::sched::map_facts(pid) else {
        // The descriptor holds no `mm`, so a task that died since the open has
        // no address space left; the open's own ladder is what says so.
        return Err(VfsError::NoProcess);
    };
    let Some(root) = crate::sched::space_root_of(crate::sched::TaskId(pid)) else {
        return Err(VfsError::NoProcess);
    };
    Ok((addr, facts, root))
}

/// Read from the target's address space, a page at a time.
///
/// Linux's `mem_rw`: a page that cannot be served **ends** the transfer rather
/// than failing it once something has crossed - which is what makes the measured
/// short read at a hole come out right, while a transfer whose *first* page
/// cannot be served is `EIO(5)`.
///
/// The copy is [`crate::sched::read_user_forced_of`], which asks the page tables
/// what frame is behind the address and not what the target may do with it -
/// `FOLL_FORCE`: a `PROT_NONE` page answers a read of zeros, measured.
#[cfg(target_os = "none")]
fn mem_read(pid: usize, offset: u64, buf: &mut [u8]) -> VfsResult<usize> {
    if buf.is_empty() {
        return Ok(0);
    }
    let (mut addr, facts, root) = mem_start(pid, offset)?;
    let page_size = crate::mm::pframe::PAGE_SIZE;
    let mut done = 0;
    while done < buf.len() {
        let page = addr & !(page_size - 1);
        let chunk = core::cmp::min(page + page_size - addr, buf.len() - done);
        // A page no mapping covers ends the transfer here, before the copy asks
        // the tables for it: the address filter is also what keeps the forced
        // walk on the target's own side of `USER_LIMIT`.
        if !address_facts(&facts, addr).inside
            || !crate::sched::read_user_forced_of(root, addr, &mut buf[done..done + chunk])
        {
            break;
        }
        done += chunk;
        addr += chunk;
    }
    if done == 0 {
        return Err(VfsError::Unmapped);
    }
    Ok(done)
}

/// Write into the target's address space, a page at a time: [`mem_read`]'s other
/// half, with one step the read does not need.
///
/// A page a `fork` still shares has to get its own frame before the bytes land,
/// or the process that still maps it would see them too; Linux's
/// `FOLL_FORCE|FOLL_WRITE` breaks it the same way. The break is
/// [`crate::sched::break_cow_at`], because [`crate::sched::write_user_of`]'s own
/// doc records that it deliberately does not break one - `strace` only reads.
#[cfg(target_os = "none")]
fn mem_write(pid: usize, offset: u64, buf: &[u8]) -> VfsResult<usize> {
    if buf.is_empty() {
        return Ok(0);
    }
    let (mut addr, facts, root) = mem_start(pid, offset)?;
    let page_size = crate::mm::pframe::PAGE_SIZE;
    let mut done = 0;
    while done < buf.len() {
        let page = addr & !(page_size - 1);
        let chunk = core::cmp::min(page + page_size - addr, buf.len() - done);
        if !address_facts(&facts, addr).inside {
            break;
        }
        if crate::sched::page_present(pid, page) {
            crate::sched::break_cow_at(root, page);
        }
        if !crate::sched::write_user_forced_of(root, addr, &buf[done..done + chunk]) {
            break;
        }
        done += chunk;
        addr += chunk;
    }
    if done == 0 {
        return Err(VfsError::Unmapped);
    }
    Ok(done)
}

#[cfg(target_os = "none")]
impl Inode for ProcessMem {
    /// The stream is the task's address space, so the ptrace question answers
    /// for this node first, exactly as for `maps` and `pagemap`: a stranger is
    /// `EACCES` (the p.c probe).
    fn describes_task(&self) -> Option<usize> {
        Some(self.pid)
    }

    fn open_check(&self) -> VfsResult<()> {
        match crate::sched::address_space_of(crate::sched::TaskId(self.pid)) {
            crate::sched::TaskMemory::Bytes(_) => Ok(()),
            crate::sched::TaskMemory::NoMemory => Err(VfsError::NoProcess),
            crate::sched::TaskMemory::NoTask => Err(VfsError::NoEntry),
        }
    }

    /// Linux's byte stream is writable, so the file has a write method - and
    /// the open decides which direction a descriptor got, which is where the
    /// measured `EBADF` for a write through a read-only descriptor comes from.
    fn has_write_method(&self) -> bool {
        true
    }

    fn mode_polices_access(&self) -> bool {
        true
    }

    fn owner(&self) -> (u32, u32) {
        self.owner.get()
    }

    fn adopt_process(&self, ids: crate::cred::Ids, dumpable: u8) {
        self.owner.set(crate::cred::task_dump_owner(ids, dumpable));
    }

    fn set_times(&self, _atime: u64, _mtime: u64) -> VfsResult<()> {
        Ok(())
    }

    fn refuses_mode_change(&self) -> bool {
        true
    }

    fn metadata(&self) -> Metadata {
        // `st_size` 0, which is Linux's: the file is as long as the address
        // space, and `fstat` reports none of it (measured,
        // the n.c probe).
        Metadata {
            ino: self.ino,
            kind: NodeKind::File,
            size: 0,
        }
    }

    /// `0600`, Linux's word for the file - the owner's, so a stranger is
    /// refused by the bits as well as by the ptrace question.
    fn mode(&self) -> u32 {
        0o600
    }

    fn read_at(&self, offset: u64, buf: &mut [u8]) -> VfsResult<usize> {
        mem_read(self.pid, offset, buf)
    }

    fn write_at(&self, offset: u64, buf: &[u8]) -> VfsResult<usize> {
        mem_write(self.pid, offset, buf)
    }
}

/// A generated file whose contents can be replaced by writing them.
///
/// This is what makes `/proc/sys/kernel/hostname` a sysctl rather than a
/// read-only fact: `sysctl -w` and OpenRC's `hostname` service both set the
/// system's name by writing the file, and a file that refused the write would
/// leave the reader to conclude the write had not taken.
struct ProcCtl {
    ino: Ino,
    /// The owner this node inherits from the process it describes.
    owner: Inherited,
    read: TextGenerator,
    write: Writer,
}

impl Inode for ProcCtl {
    /// procfs reports a word and keeps none, and Linux answers access by that
    /// word: `0400` `maps`/`environ` is the owner's, `0444` `status` is
    /// everyone's, `0500` `fd` is search-only (`Inode::mode_polices_access`).
    fn mode_polices_access(&self) -> bool {
        true
    }

    fn owner(&self) -> (u32, u32) {
        self.owner.get()
    }

    fn adopt_process(&self, ids: crate::cred::Ids, dumpable: u8) {
        self.owner.set(crate::cred::task_dump_owner(ids, dumpable));
    }

    /// The timestamps are accepted and dropped: Linux answers `0` for the
    /// three `utimensat(2)` shapes on this node (the p2.c probe,
    /// 2026-10-30), so the store that cannot keep them is not a refusal.
    fn set_times(&self, _atime: u64, _mtime: u64) -> VfsResult<()> {
        Ok(())
    }

    /// A `/proc/sys` file has no `setattr` operation, so `chown(2)` on it is
    /// `EPERM` for root as well - measured, and separate from the timestamps
    /// it accepts (the p1.c probe).
    fn refuses_owner_change(&self) -> bool {
        true
    }

    fn refuses_mode_change(&self) -> bool {
        // Nothing here can be written into a node's bits - Linux's procfs
        // has no `setattr` either, and answers `EPERM` to root for the
        // same call (`docs/notes/` §3.17, item 138).
        true
    }

    fn metadata(&self) -> Metadata {
        Metadata {
            ino: self.ino,
            kind: NodeKind::File,
            size: 0,
        }
    }

    fn mode(&self) -> u32 {
        PROC_RW_FILE_MODE
    }

    fn read_at(&self, offset: u64, buf: &mut [u8]) -> VfsResult<usize> {
        let content = (self.read)().ok_or(VfsError::NoEntry)?;
        let bytes = content.as_bytes();
        let start = offset.min(bytes.len() as u64) as usize;
        let end = (start + buf.len()).min(bytes.len());
        buf[..end - start].copy_from_slice(&bytes[start..end]);
        Ok(end - start)
    }

    fn write_at(&self, _offset: u64, buf: &[u8]) -> VfsResult<usize> {
        // The word this node reports is `0644` owned by root, and procfs keeps
        // no mode of its own for the access check to read (`keeps_modes`
        // answers false, so `may_as` refuses nothing) - a decorative `0644`
        // would make every knob one `nobody` can move. So the rule the word
        // states is applied here, and Linux's answer for an ordinary user's
        // write to such a file is `EACCES`: its `/proc/sys` inodes carry the
        // same word and refuse the `open(O_WRONLY)` itself with it (measured
        // on a current host, `docs/notes/` §10.11a). The refusal lives on the
        // write rather than the open because the open is the filesystem's
        // question, and this filesystem answers "not policed" to it.
        crate::vfs::may_by_mode(
            crate::vfs::current_caller(),
            PROC_RW_FILE_MODE,
            (0, 0),
            crate::vfs::W_OK,
        )?;
        // Trailing newlines are how every tool writes these: `sysctl -w`
        // writes the value and a newline, and a hostname with one inside it
        // would then be a hostname `hostname` prints with a line break.
        let text = core::str::from_utf8(buf).map_err(|_| VfsError::Invalid)?;
        (self.write)(text.trim_end_matches(['\n', '\r']))?;
        Ok(buf.len())
    }
}

/// A link whose target is a fact rather than a stored string.
///
/// `/proc/<pid>/exe` names the image the process came from and
/// `/proc/<pid>/cwd` the directory it is in, and both are answers about a
/// process that can go away. `None` is `ENOENT`: a link to a process that is
/// no longer there names nothing.
struct ProcLink {
    ino: Ino,
    /// The owner this node inherits from the process it describes.
    owner: Inherited,
    target: TextGenerator,
    /// The process whose descriptor this link is a second name for.
    pid: usize,
    /// The descriptor this link is a second name for, when it is one: every
    /// name under `/proc/<pid>/fd` is, and opening one has to open the
    /// descriptor rather than the link.
    fd: Option<usize>,
    /// The namespace this link names, when it names one: every name under
    /// `/proc/<pid>/ns` is. The second kind of payload a link can carry, and
    /// asked for the same way - the walk must not splice this link either,
    /// because its target is a report (`mnt:[<id>]`) rather than a path.
    ns: Option<(usize, crate::vfs::ns::Entry)>,
    /// The `st_size` of a link that is **not** a descriptor's second name.
    ///
    /// Linux's `proc_symlink(name, parent, target)` stores the text and sets the
    /// inode's size to its length *at build time*, so the number follows the
    /// text that was registered rather than the text `readlink` later answers -
    /// and the two are not the same thing for a name whose answer depends on who
    /// reads it. Measured on a current host
    /// (`docs/notes/probes/probe_proc_self_links.c`): `/proc/self` and
    /// `/proc/thread-self` are **0**, because they were registered with an empty
    /// target whatever number they hand back, while `/proc/mounts` is **11** -
    /// the length of `self/mounts`, the only target in this tree that was
    /// registered as a path. `exe`, `cwd`, `root` and `ns/*` are 0 too.
    registered: u64,
}

impl Inode for ProcLink {
    /// procfs reports a word and keeps none, and Linux answers access by that
    /// word: `0400` `maps`/`environ` is the owner's, `0444` `status` is
    /// everyone's, `0500` `fd` is search-only (`Inode::mode_polices_access`).
    fn mode_polices_access(&self) -> bool {
        true
    }

    fn owner(&self) -> (u32, u32) {
        self.owner.get()
    }

    fn adopt_process(&self, ids: crate::cred::Ids, dumpable: u8) {
        self.owner.set(crate::cred::task_dump_owner(ids, dumpable));
    }

    /// The timestamps are accepted and dropped: Linux answers `0` for the
    /// three `utimensat(2)` shapes on this node (the p2.c probe,
    /// 2026-10-30), so the store that cannot keep them is not a refusal.
    fn set_times(&self, _atime: u64, _mtime: u64) -> VfsResult<()> {
        Ok(())
    }

    fn refuses_mode_change(&self) -> bool {
        // Nothing here can be written into a node's bits - Linux's procfs
        // has no `setattr` either, and answers `EPERM` to root for the
        // same call (`docs/notes/` §3.17, item 138).
        true
    }

    fn metadata(&self) -> Metadata {
        Metadata {
            ino: self.ino,
            kind: NodeKind::Symlink,
            // The size Linux gives this link's own `stat`, not the length of
            // the text `readlink` answers: measured on a current host, an
            // `/proc/<pid>/fd/<N>` link is **64 bytes** whatever it names - a
            // 9-byte `/dev/null` entry, a pathless socket's `socket:[…]` and a
            // 33-byte `exe`-style target alike. A link that is not a descriptor's
            // second name reports what its name was *registered* with, which is
            // zero for every live target here and the text's own length for the
            // one fixed one (`/proc/mounts`).
            size: if self.fd.is_some() {
                FD_LINK_SIZE
            } else {
                self.registered
            },
        }
    }

    fn mode(&self) -> u32 {
        // The link's own permission bits, which is the half `stat` never sees:
        // `stat` follows the name to the file (item 24's whole point) and
        // `lstat` stops here. Linux gives a descriptor's second name the
        // direction the descriptor was opened in and every other magic link
        // `0777` (measured, `docs/notes/probes/probe_proclink_mode.c`).
        match self.fd {
            Some(fd) => {
                fd_link_mode(fd_access(self.pid, fd).unwrap_or(crate::vfs::file::ACC_RDONLY))
            }
            None => 0o777,
        }
    }

    fn readlink(&self) -> VfsResult<String> {
        (self.target)().ok_or(VfsError::NoEntry)
    }

    fn as_fd(&self) -> Option<usize> {
        // Another process's descriptor is not ours to clone: opening
        // `/proc/<other>/fd/3` from here must not hand back *our* fd 3. The
        // shared-position door opens only for the caller's own group.
        #[cfg(target_os = "none")]
        if crate::sched::current_tgid().0 != self.pid {
            return None;
        }
        self.fd
    }

    /// The other process's descriptor, as the file it holds.
    ///
    /// [`Self::as_fd`] answers only for the caller's own group, because a
    /// descriptor *number* is only meaningful in the table it came from. This
    /// door asks a different question - what the link names - and answers with
    /// the inode, so `stat("/proc/<other>/fd/N")` reports the file rather than
    /// `ENOENT` (Linux's own resolution, measured in the p2.c probe).
    /// The process this link describes: a descriptor's second name and a
    /// namespace's name both answer *about* that process, and Linux asks
    /// `ptrace_may_access` before it answers either (measured: a dropped
    /// process's `fd/0` and `ns/net` are `EACCES` to another user through
    /// `readlink`). The `exe`/`cwd`/`root` links name a process too and are the
    /// same rule; they are built by a helper that carries no pid yet, so the
    /// claim below stops at the two that do (`docs/notes/` §3.24).
    fn describes_task(&self) -> Option<usize> {
        if self.fd.is_some() || self.ns.is_some() {
            Some(self.pid)
        } else {
            None
        }
    }

    fn as_fd_inode(&self) -> Option<Arc<dyn Inode>> {
        let fd = self.fd?;
        #[cfg(target_os = "none")]
        {
            if crate::sched::current_tgid().0 == self.pid {
                return None;
            }
            crate::sched::descriptor_inode_of(self.pid, fd)
        }
        #[cfg(not(target_os = "none"))]
        {
            let _ = fd;
            None
        }
    }

    fn as_namespace(&self) -> Option<crate::vfs::ns::Namespace> {
        // Asked when the object is wanted, and answered with the namespace the
        // process is in *at that instant*: a process that unshared a moment ago
        // is in a different namespace now, and a link that answered with what
        // it was built from would be naming the one the process left. `None`
        // when the process is gone - the same answer `readlink` gives, one
        // instant later. What the walk then hands on is a
        // [`crate::vfs::ns::NsFile`] holding *this* answer, so the pinning is
        // the resolution's and not this method's: the link stays live, the
        // descriptor it was opened through does not.
        let (pid, entry) = self.ns?;
        namespace_of(pid, entry)
    }

    fn read_at(&self, _offset: u64, _buf: &mut [u8]) -> VfsResult<usize> {
        // A namespace is not bytes, and Linux says so with `EINVAL` rather than
        // by returning zero: measured on a current host, `read` on an opened
        // `/proc/self/ns/mnt` answers `-1`/`EINVAL` (errno 22). A descriptor's
        // second name is a different answer - it *is* a file descriptor, and
        // the opener clones it rather than reading the link - so this applies
        // only to the namespace payload.
        if self.ns.is_some() {
            return Err(VfsError::Invalid);
        }
        Err(VfsError::Unsupported)
    }

    fn seekable(&self) -> bool {
        // `lseek` on a namespace descriptor is `ESPIPE`, measured with the same
        // probe. A descriptor's second name keeps the seekability of the
        // descriptor it clones, so the answer is the namespace's alone.
        self.ns.is_none()
    }
}

/// Names a directory has that are not in its table, because they come and go
/// while the machine runs: one per process, one per open descriptor, one per
/// thread.
///
/// A table cannot hold them - it would have to be rebuilt on every fork,
/// every `open` and every exit - so the directory asks, at each lookup and
/// each listing, what exists now. Everything a name means here is a question
/// about live state, and the answer has to be given at the moment it is asked.
trait Dynamic: Send + Sync {
    /// The names that exist right now, with the kind each is listed as, in
    /// the order they should be listed. The kind is part of the answer
    /// because `getdents` reports one: an entry under `/proc/<pid>/fd` is a
    /// symlink, and a tool told it was a directory would try to walk into it.
    fn names(&self) -> Vec<(String, NodeKind)>;
    /// The node one of those names names, or `None` if it went away between
    /// [`names`](Self::names) and here - which is the ordinary case when a
    /// process exits while a tool is walking `/proc`.
    fn node(&self, name: &str) -> Option<Arc<dyn Inode>>;
}

/// A directory of generated files and other directories, by name.
struct ProcDir {
    ino: Ino,
    /// The owner this directory inherits from the process it names.
    owner: Inherited,
    /// The process this directory names, kept so the nodes it lists can be
    /// told the same ids as they are handed out.
    process: RefLock<Option<(crate::cred::Ids, u8)>>,
    /// Each entry with its kind, recorded as it is added: a listing must not
    /// have to ask a node what it is, because asking a generated file is what
    /// generates it.
    entries: Entries,
    /// The children that are not in `entries` because they are not fixed.
    dynamic: Option<Arc<dyn Dynamic>>,
    /// The permission bits Linux gives *this* directory, when they are not the
    /// tree's own (`0555`). Zero means the tree's, which is what every proc
    /// directory but `/proc/<pid>/fd` and `/proc/<pid>/ns` reports here.
    mode: u32,
    /// Whether the directory's own size is the number of entries it lists,
    /// which is Linux's rule for `/proc/<pid>/fd` alone (`st_size` there is
    /// the descriptor count) and no other directory in this tree.
    size_is_count: bool,
    /// Whether this directory *mirrors* something outside the tree - a process
    /// (`/proc/<pid>`) - rather than listing the tree's own names. Linux's
    /// pid directory has no `setattr`, so `chown(2)` and the three
    /// `utimensat(2)` shapes are `EPERM` there whatever the caller holds
    /// (the p1.c probe/`p2.c`); every directory this tree makes for
    /// itself accepts the timestamps and drops them. The distinction is a flag
    /// rather than "has generated children", because `/proc` itself has those
    /// and is not a mirror.
    mirror: bool,
    /// What `st_nlink` answers here: see [`Links`].
    links: Links,
}

/// What a proc directory answers for `st_nlink`.
///
/// Three rules, each measured on Linux 7.3.4 (`docs/notes/` §4aa). They are a
/// field rather than something derived from the tree's shape because two
/// directories with the same shape answer differently - `/proc/bus` reports
/// `2 + its one subdirectory` while `/proc/sys` reports `1` however many it
/// holds - so the rule is a property of the directory, not of its contents.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Links {
    /// Two (`.` and `..`) plus one per real subdirectory listed. This is the
    /// rule for every directory in this tree whose number was measured:
    /// `/proc/<pid>` (`2 + 7 = 9`), `/proc/<pid>/task` (`2 + tasks`, so `3`
    /// for a single-threaded process and `n + 3` for one with `n` extra
    /// threads), `/proc/<pid>/task/<tid>` (`2 + 5 = 7`), `/proc/bus`
    /// (`2 + 1 = 4`), and the empty ones (`/proc/<pid>/fd`, `/ns` = `2`).
    ///
    /// The `task` directory falling out of the *same* rule as the rest is the
    /// finding that mattered: Chromium asks `fstatat(2)` for `self/task/` and
    /// treats `st_nlink <= 2` as "a task directory with no tasks" - an
    /// impossible kernel - then crashes with its own `IMMEDIATE_CRASH`. This
    /// kernel answered the flat `2` any untracked directory gets, so every
    /// zygote died on startup (`docs/notes/` §4aa; the crash site is
    /// `0xbc070a0` in `build/imgout/chromium.bin`).
    Children,
    /// One, whatever the directory holds. `/proc/sys` and every directory
    /// beneath it: measured `1` for `sys`, `sys/kernel`, `sys/kernel/random`,
    /// `sys/kernel/pty`, `sys/net`, `sys/net/ipv4`, `sys/net/ipv4/conf`,
    /// `sys/net/ipv4/conf/all`, `sys/fs` and `sys/vm` alike, while `sysvipc`
    /// beside them follows [`Links::Children`].
    One,
    /// This tree does not answer here: it keeps the trait's `0`, which the
    /// `stat` writer reads as the kind's own fallback (a directory's two).
    /// `/proc` itself is the one such directory. Linux derives its count from
    /// the whole process table (measured `405 -> 408` when three `sleep`
    /// children were started, and back when they were reaped), and no formula
    /// fitted the rest of it (`2 + direct subdirs` = 16, `2 + recursive dirs`
    /// = 339, `2 + direct dirs + their own surplus` = 125, against a measured
    /// 400). It is not on Chromium's path, and a guessed number there would be
    /// worse than the honest fallback, so it is named as a gap in
    /// `docs/notes/` §4aa rather than approximated.
    Untracked,
}

impl ProcDir {
    fn new(dynamic: Option<Arc<dyn Dynamic>>) -> Arc<ProcDir> {
        ProcDir::own(dynamic, 0, false)
    }

    /// A directory whose own metadata is Linux's rather than the tree's
    /// default: its permission bits, and whether its size is the number of
    /// entries it lists.
    /// A directory that mirrors a process: see [`ProcDir::mirror`].
    fn mirroring() -> Arc<ProcDir> {
        let mut node = ProcDir::own(None, 0, false);
        if let Some(dir) = Arc::get_mut(&mut node) {
            dir.mirror = true;
        }
        node
    }

    fn own(dynamic: Option<Arc<dyn Dynamic>>, mode: u32, size_is_count: bool) -> Arc<ProcDir> {
        Arc::new(ProcDir {
            ino: next_ino(),
            entries: RefLock::new(BTreeMap::new()),
            dynamic,
            mode,
            size_is_count,
            mirror: false,
            links: Links::Children,
            owner: Inherited::new(),
            process: RefLock::new(None),
        })
    }

    fn add(&self, name: &str, kind: NodeKind, node: Arc<dyn Inode>) {
        crate::sync::irq::with(|cs| {
            self.entries
                .borrow(cs)
                .borrow_mut()
                .insert(String::from(name), (node, kind));
        });
    }
}

impl Inode for ProcDir {
    /// procfs reports a word and keeps none, and Linux answers access by that
    /// word: `0400` `maps`/`environ` is the owner's, `0444` `status` is
    /// everyone's, `0500` `fd` is search-only (`Inode::mode_polices_access`).
    fn mode_polices_access(&self) -> bool {
        true
    }

    fn owner(&self) -> (u32, u32) {
        self.owner.get()
    }

    fn adopt_process(&self, ids: crate::cred::Ids, dumpable: u8) {
        // The directory that names a process keeps its ids whatever the
        // process's dumpability, and everything it lists follows the
        // dumpability alone (measured: a setuid-dropped child's own pid
        // directory answered `1000` while its `status` and `fd` had gone back
        // to root's - `mpos_cred::task_dump_owner`).
        let owner = if self.mirror {
            crate::cred::process_dir_owner(ids)
        } else {
            crate::cred::task_dump_owner(ids, dumpable)
        };
        self.owner.set(owner);
        crate::sync::irq::with(|cs| *self.process.borrow(cs).borrow_mut() = Some((ids, dumpable)));
    }

    /// A pid directory mirrors a process, and Linux's has no `setattr`:
    /// `chown(2)` and all three `utimensat(2)` shapes are `EPERM` for root too
    /// (the p1.c probe/`p2.c`). Every other procfs directory
    /// accepts the timestamps and drops them.
    fn refuses_owner_change(&self) -> bool {
        self.mirror
    }

    fn refuses_times_change(&self) -> bool {
        self.mirror
    }

    fn set_times(&self, _atime: u64, _mtime: u64) -> VfsResult<()> {
        Ok(())
    }

    fn refuses_mode_change(&self) -> bool {
        // Nothing here can be written into a node's bits - Linux's procfs
        // has no `setattr` either, and answers `EPERM` to root for the
        // same call (`docs/notes/` §3.17, item 138).
        true
    }

    /// What Linux answers for `st_nlink`, by the rule this directory was made
    /// with: see [`Links`]. Measured rather than derived from the tree, because
    /// two directories of the same shape disagree - `/proc/bus` is `2 + its one
    /// subdirectory` and `/proc/sys` is `1` however many it holds.
    ///
    /// This is the number Chromium's zygote reads: it stats `self/task/` and
    /// treats `<= 2` as a task directory with no tasks, which is impossible, so
    /// it crashes on purpose. Answering the trait's `0` (the fallback any
    /// untracked directory gets) made every zygote die at startup
    /// (`docs/notes/` §4aa).
    fn nlink(&self) -> Option<u64> {
        Some(match self.links {
            Links::Children => {
                2 + self
                    .read_dir()
                    .map(|listed| {
                        listed
                            .iter()
                            .filter(|(_, kind)| *kind == NodeKind::Dir)
                            .count() as u64
                    })
                    .unwrap_or(0)
            }
            Links::One => 1,
            // The trait's own "this filesystem does not track the count",
            // which the `stat` writer turns into the kind's convention.
            Links::Untracked => return None,
        })
    }

    fn metadata(&self) -> Metadata {
        Metadata {
            ino: self.ino,
            kind: NodeKind::Dir,
            // Linux gives a directory its own size only where the number of
            // things it holds is the whole of what it is - measured for
            // `/proc/<pid>/fd` alone (3 descriptors answer 3, 23 answer 23,
            // and a hole is a *number* rather than a span, so fds 0 and 200
            // with one more open answer 3): every other proc directory reports
            // zero, and the tree's own permission word rather than the kind's.
            size: if self.size_is_count {
                self.read_dir()
                    .map(|listed| listed.len() as u64)
                    .unwrap_or(0)
            } else {
                0
            },
        }
    }

    fn mode(&self) -> u32 {
        if self.mode == 0 {
            PROC_DIR_MODE
        } else {
            self.mode
        }
    }

    fn lookup(&self, name: &str) -> VfsResult<Arc<dyn Inode>> {
        let fixed = crate::sync::irq::with(|cs| {
            self.entries
                .borrow(cs)
                .borrow()
                .get(name)
                .map(|(node, _kind)| node.clone())
        });
        let child = match (fixed, &self.dynamic) {
            (Some(node), _) => Ok(node),
            (None, Some(live)) => live.node(name).ok_or(VfsError::NoEntry),
            (None, None) => Err(VfsError::NoEntry),
        }?;
        // A node made on the demand of this directory's name inherits the
        // process this directory names - the fd and ns directories, a task's
        // own directory, the entries of either. Doing it on the way out is what
        // makes the walk find them owned even though they were built after the
        // process directory was.
        if let Some((ids, dumpable)) =
            crate::sync::irq::with(|cs| *self.process.borrow(cs).borrow())
        {
            child.adopt_process(ids, dumpable);
        }
        Ok(child)
    }

    fn read_dir(&self) -> VfsResult<Vec<(String, NodeKind)>> {
        let mut listed: Vec<(String, NodeKind)> = crate::sync::irq::with(|cs| {
            self.entries
                .borrow(cs)
                .borrow()
                .iter()
                .map(|(name, (_node, kind))| (name.clone(), *kind))
                .collect()
        });
        if let Some(live) = &self.dynamic {
            for (name, kind) in live.names() {
                // A live name that is also a fixed one - `self` beside the
                // pid directories - is listed once, by whoever holds it.
                let already = crate::sync::irq::with(|cs| {
                    self.entries.borrow(cs).borrow().contains_key(&name)
                });
                if !already {
                    listed.push((name, kind));
                }
            }
        }
        // Sorted, as Linux lists them: a `ps` that walks /proc in directory
        // order sees processes in pid order rather than in whatever order the
        // task table happens to hold them.
        listed.sort_by(|(a, _), (b, _)| a.cmp(b));
        Ok(listed)
    }
}

/// Inode numbers, shared by the whole filesystem rather than kept per mount.
///
/// `/proc`'s nodes are made on demand - a directory per process, built when
/// the name is looked up and thrown away when nothing names it - so there is
/// no fixed set to count and no instance to keep the count on.
static NEXT_INO: AtomicU64 = AtomicU64::new(1);

fn next_ino() -> Ino {
    NEXT_INO.fetch_add(1, Ordering::Relaxed)
}

/// A file that always has an answer.
fn file(generate: impl Fn() -> String + Send + Sync + 'static) -> Arc<dyn Inode> {
    Arc::new(ProcFile {
        ino: next_ino(),
        owner: Inherited::new(),
        generate: Box::new(move || Some(generate().into_bytes())),
        capture: None,
        mode: 0,
        size: 0,
        describes: None,
        large: None,
        rendered: RefLock::new(None),
    })
}

/// The body of `/proc/cpuinfo`.
///
/// Its *shape* is the machine's rather than the kernel's, and the two renderings
/// do not overlap: Linux on x86 reports `model name`/`vendor_id`, while on ARM64
/// it reports `CPU implementer`/`CPU part` and leaves the reader to map the part
/// to a core name. A reader picks its parser from the machine it runs on -
/// `fastfetch`'s `detectCPUOthers` has no row for `model name` at all, so an
/// x86-shaped file answers "Unknown CPU" on the second machine. The id fields
/// are read from `MIDR_EL1` rather than invented, so the name a reader derives
/// is the core the machine is actually running on.
///
/// One block per CPU the machine brought up, because the *count* is what a
/// reader takes from this file: `lscpu` and `nproc`-shaped tools count
/// `processor` lines, and a four-core guest that printed one block described a
/// machine a quarter of its size. Linux prints one block per **online** CPU, in
/// CPU order, each with its own `processor` number - the set is
/// `smp::online_mask`, the same one `/sys/devices/system/cpu/online` lists and
/// `sched_getaffinity` answers.
///
/// The identification fields are read from the running core's registers, which
/// is the only core this code can read them on, and repeated for each block.
/// That is true of every homogeneous machine - Linux prints identical blocks
/// for identical cores - and it is the honest limit of what one core can
/// observe: a machine with mismatched cores would be described by its boot
/// core here, and the alternative (leaving the other blocks out) describes a
/// machine with one core, which is worse.
#[cfg(target_arch = "aarch64")]
fn cpuinfo_text() -> String {
    let midr: u64;
    let pfr0: u64;
    let isar0: u64;
    // SAFETY: the `MIDR_EL1` and `ID_AA64*` identification registers are
    // readable at EL1 with no side effects, and EL1 is the only level this
    // kernel runs at.
    unsafe {
        core::arch::asm!("mrs {}, midr_el1", out(reg) midr, options(nomem, nostack));
        core::arch::asm!("mrs {}, id_aa64pfr0_el1", out(reg) pfr0, options(nomem, nostack));
        core::arch::asm!("mrs {}, id_aa64isar0_el1", out(reg) isar0, options(nomem, nostack));
    }
    let implementer = (midr >> 24) & 0xff;
    let variant = (midr >> 20) & 0xf;
    let part = (midr >> 4) & 0xfff;
    let revision = midr & 0xf;

    // `Features` is derived from the same registers Linux reads rather than
    // written out: a core that lacks a block must not be told it has one.
    let mut features = String::new();
    if pfr0 & 0xf != 0xf {
        features.push_str("fp ");
    }
    if (pfr0 >> 4) & 0xf != 0xf {
        features.push_str("asimd ");
    }
    let aes = (isar0 >> 4) & 0xf;
    if aes != 0 {
        features.push_str("aes ");
    }
    if aes >= 0b0010 {
        features.push_str("pmull ");
    }
    if (isar0 >> 8) & 0xf != 0 {
        features.push_str("sha1 ");
    }
    if (isar0 >> 12) & 0xf != 0 {
        features.push_str("sha2 ");
    }
    if (isar0 >> 16) & 0xf != 0 {
        features.push_str("crc32 ");
    }
    let features = features.trim_end();

    let mut out = String::new();
    for cpu in online_cpus() {
        let _ = core::fmt::Write::write_fmt(
            &mut out,
            format_args!(
                "processor\t: {cpu}\n\
                 Features\t: {features}\n\
                 CPU implementer\t: {implementer:#04x}\n\
                 CPU architecture: 8\n\
                 CPU variant\t: 0x{variant:x}\n\
                 CPU part\t: 0x{part:03x}\n\
                 CPU revision\t: {revision}\n\
                 \n"
            ),
        );
    }
    out
}

/// The CPUs this file prints a block for: the machine's online set, in CPU
/// order, and `[0]` when the registry is empty (a host build, where there is no
/// machine to ask - the file still has to render one block so its shape is
/// testable).
fn online_cpus() -> alloc::vec::Vec<u32> {
    let mut ids = [0u32; crate::percpu::MAX_CPUS];
    let n = crate::smp::ids(&mut ids);
    if n == 0 {
        return alloc::vec![0];
    }
    let mut out = alloc::vec::Vec::with_capacity(n);
    for &id in &ids[..n] {
        out.push(id);
    }
    out.sort_unstable();
    out
}

/// `/proc/cpuinfo` on a machine that is not AArch64. See the AArch64 twin above
/// for why the shape belongs to the machine, and for why there is one block per
/// online CPU rather than one block for the machine.
#[cfg(not(target_arch = "aarch64"))]
fn cpuinfo_text() -> String {
    let mut out = String::new();
    for cpu in online_cpus() {
        let _ = core::fmt::Write::write_fmt(
            &mut out,
            format_args!(
                "processor\t: {cpu}\ncpu family\t: x86_64\nmodel name\t: {} x86_64 processor\n\n",
                env!("CARGO_PKG_NAME")
            ),
        );
    }
    out
}

/// A file whose access is the **ptrace** question about `slot`, and whose body
/// is proportional to that process's mappings ([`LargeGenerator`]).
///
/// The body is rendered on each read from offset zero, as every generated file
/// here is; what differs is that a render the machine cannot afford answers
/// `ENOMEM` to the reader instead of ending the machine.
fn task_body_file(
    slot: usize,
    generate: impl Fn() -> VfsResult<alloc::vec::Vec<u8>> + Send + Sync + 'static,
) -> Arc<dyn Inode> {
    Arc::new(ProcFile {
        ino: next_ino(),
        owner: Inherited::new(),
        generate: Box::new(|| None),
        large: Some(Box::new(generate)),
        capture: None,
        mode: 0,
        size: 0,
        describes: Some(slot),
        rendered: RefLock::new(None),
    })
}

/// [`task_body_file`] for a file whose access is the word's own rather than the
/// ptrace question (`numa_maps`).
fn maybe_body_file(
    generate: impl Fn() -> VfsResult<alloc::vec::Vec<u8>> + Send + Sync + 'static,
) -> Arc<dyn Inode> {
    Arc::new(ProcFile {
        ino: next_ino(),
        owner: Inherited::new(),
        generate: Box::new(|| None),
        large: Some(Box::new(generate)),
        capture: None,
        mode: 0,
        size: 0,
        describes: None,
        rendered: RefLock::new(None),
    })
}

fn maybe_file(generate: impl Fn() -> Option<String> + Send + Sync + 'static) -> Arc<dyn Inode> {
    Arc::new(ProcFile {
        ino: next_ino(),
        owner: Inherited::new(),
        generate: Box::new(move || generate().map(alloc::string::String::into_bytes)),
        capture: None,
        mode: 0,
        size: 0,
        describes: None,
        large: None,
        rendered: RefLock::new(None),
    })
}

/// [`maybe_file`] whose own permission word is `0400`, for the two files Linux
/// narrows that way.
///
/// `/proc/<pid>/io` is the second one: it reports another process's activity -
/// which files it touched and how much - so it belongs to its owner exactly as
/// `environ` does. Measured on a current host (the perm.c probe,
/// Linux 7.2.14): `/proc/1/io` read by uid 1000 answers `EACCES`. `environ` is
/// the first, and it now carries a [`Capture`] of its own; the two differ only
/// in the generator they carry.
fn owner_file(generate: impl Fn() -> Option<String> + Send + Sync + 'static) -> Arc<dyn Inode> {
    Arc::new(ProcFile {
        ino: next_ino(),
        owner: Inherited::new(),
        generate: Box::new(move || generate().map(alloc::string::String::into_bytes)),
        capture: None,
        mode: 0o400,
        size: 0,
        describes: None,
        large: None,
        rendered: RefLock::new(None),
    })
}

/// A generated file whose body is a task's **memory**: its own `open` captures
/// the answer, and the two refusals are the open's.
///
/// `/proc/<pid>/auxv` and `/proc/<pid>/environ` are the files of this shape,
/// and Linux gives both a `proc_open` that does real work: it calls
/// `mm_access`, which is why a zombie's `auxv` and `environ` refuse with
/// `ESRCH` while `statm` and `status` - which only name the process - still
/// answer (the z.c probe, Linux 7.2.14; a reaped number is
/// `ENOENT` for both). The permission word answers first: a stranger's open of
/// a root-owned zombie is `EACCES`, not `ESRCH` (`.../s.c`, measured under
/// `sudo`), which is why this node is asked *after* the word rather than in
/// `open_replacement`, the door that runs before it.
///
/// The captured body is the descriptor's for its whole life, as Linux's open
/// holds the address space it grabbed (`.../q.c`: 16 bytes read while live,
/// 352 more after the child was killed and reaped). A second open re-captures,
/// which is the same bytes: an executed image's vector and an environment
/// block do not change between two opens of a live task.
///
/// `0400` is the word, because the vector carries the ids the process was
/// executed with and the environment can carry secrets.
fn memory_file(
    capture: impl Fn() -> crate::sched::TaskMemory + Send + Sync + 'static,
) -> Arc<dyn Inode> {
    let capture = Arc::new(capture);
    let render = Arc::clone(&capture);
    Arc::new(ProcFile {
        ino: next_ino(),
        owner: Inherited::new(),
        generate: Box::new(move || match render() {
            crate::sched::TaskMemory::Bytes(bytes) => Some(bytes),
            _ => None,
        }),
        capture: Some(Box::new(move || match capture() {
            crate::sched::TaskMemory::Bytes(bytes) => Ok(Arc::new(bytes)),
            crate::sched::TaskMemory::NoMemory => Err(VfsError::NoProcess),
            crate::sched::TaskMemory::NoTask => Err(VfsError::NoEntry),
        })),
        mode: 0o400,
        size: 0,
        describes: None,
        large: None,
        rendered: RefLock::new(None),
    })
}

/// A file gated on the process's address space, whose body is a
/// [`LargeGenerator`] so a render the machine cannot afford reaches the reader
/// as `ENOMEM`.
///
/// The gate is the measured half: Linux refuses `/proc/<pid>/smaps_rollup`'s
/// open with `ESRCH` for a task whose address space is gone and with `ENOENT`
/// for a number that names nothing (the t.c probe, Linux
/// 7.2.14), while its neighbour `numa_maps` opens and reads nothing. The rollup
/// is a *sum* of the mappings, so a zombie's header (`Rss: 0 kB`, and so on)
/// would tell a reader the process still exists with no memory instead of that
/// it has died. The body is captured at open, so a chunked reader still sees one
/// snapshot (`docs/notes/` §6.68).
fn memory_body_file(
    pid: usize,
    generate: impl Fn() -> VfsResult<alloc::vec::Vec<u8>> + Send + Sync + 'static,
) -> Arc<dyn Inode> {
    let render = Arc::new(generate);
    let text = Arc::clone(&render);
    let gate = Arc::new(
        move || -> VfsResult<alloc::sync::Arc<alloc::vec::Vec<u8>>> {
            match crate::sched::address_space_of(crate::sched::TaskId(pid)) {
                crate::sched::TaskMemory::Bytes(_) => text().map(alloc::sync::Arc::new),
                crate::sched::TaskMemory::NoMemory => Err(VfsError::NoProcess),
                crate::sched::TaskMemory::NoTask => Err(VfsError::NoEntry),
            }
        },
    );
    let read_gate = Arc::clone(&gate);
    Arc::new(ProcFile {
        ino: next_ino(),
        owner: Inherited::new(),
        generate: Box::new(|| None),
        large: Some(Box::new(move || {
            read_gate().map(alloc::sync::Arc::unwrap_or_clone)
        })),
        capture: Some(Box::new(move || gate())),
        mode: 0,
        size: 0,
        describes: None,
        rendered: RefLock::new(None),
    })
}

/// A file whose length is known when the tree is built rather than when it is
/// read.
///
/// `/proc/cmdline` is the one node of that shape: the command line the machine
/// booted with cannot change, so its length is a fact the node can report -
/// and Linux reports it (a current host answers 86 for its own, which is the
/// file's whole content including its newline). Every other generated file
/// leaves the size at zero, because a generator that ran to measure it would
/// run during every directory listing.
fn file_of_size(
    size: u64,
    generate: impl Fn() -> String + Send + Sync + 'static,
) -> Arc<dyn Inode> {
    Arc::new(ProcFile {
        ino: next_ino(),
        owner: Inherited::new(),
        generate: Box::new(move || Some(generate().into_bytes())),
        capture: None,
        mode: 0,
        size,
        describes: None,
        large: None,
        rendered: RefLock::new(None),
    })
}

/// A writable file, for the handful of facts that are set by writing them.
fn ctl(
    read: impl Fn() -> String + Send + Sync + 'static,
    write: impl Fn(&str) -> VfsResult<()> + Send + Sync + 'static,
) -> Arc<dyn Inode> {
    Arc::new(ProcCtl {
        ino: next_ino(),
        owner: Inherited::new(),
        read: Box::new(move || Some(read())),
        write: Box::new(write),
    })
}

/// Parse one `/proc/sys` decimal count.
///
/// Linux's own refusals, measured (the r.c probe, 7.2.14): `abc`,
/// `-1` and `2147483648` each answer `EINVAL` and leave the value alone, while
/// `0` is a legal count. The text a tool writes carries a trailing newline,
/// which `trim` takes off - `sysctl -w` and `echo` both end there.
fn sysctl_count(text: &str) -> VfsResult<usize> {
    let value = text.trim();
    if value.is_empty() || !value.bytes().all(|b| b.is_ascii_digit()) {
        return Err(VfsError::Invalid);
    }
    let count: usize = value.parse().map_err(|_| VfsError::Invalid)?;
    if count > i32::MAX as usize {
        return Err(VfsError::Invalid);
    }
    Ok(count)
}

/// A sysctl knob whose value the kernel reports but does not enforce.
///
/// Each of these is a real Linux default, honestly labelled: the read answers
/// what Linux would answer, and a write is accepted and ignored - the same
/// deal `domainname` makes. This is not `sysctl -a` shrugging; a key that
/// does not exist here is a key the kernel refuses (ENOENT on a plain open,
/// EOPNOTSUPP when `sysctl -w` asks `open(O_CREAT)` to invent it), and a
/// stub is a knob whose *policy* this kernel has no machinery to act on.
/// Writing one changes what the next read says, not how the kernel behaves.
fn stub(value: &'static str) -> Arc<dyn Inode> {
    ctl(move || alloc::format!("{}\n", value), |_| Ok(()))
}

/// A link to something that can go away.
fn link(target: impl Fn() -> Option<String> + Send + Sync + 'static) -> Arc<dyn Inode> {
    Arc::new(ProcLink {
        ino: next_ino(),
        owner: Inherited::new(),
        target: Box::new(target),
        pid: 0,
        fd: None,
        ns: None,
        registered: 0,
    })
}

/// A link whose target is a **fixed path**, made the way Linux makes one.
///
/// `proc_symlink(name, parent, target)` stores the text and sets `st_size` to its
/// length, so this link reports 11 where a live target reports 0 - measured, and
/// the reason `/proc/mounts`' size is 11 while `/proc/self`'s is 0
/// (`docs/notes/probes/probe_proc_self_links.c`).
fn fixed_link(target: &'static str) -> Arc<dyn Inode> {
    Arc::new(ProcLink {
        ino: next_ino(),
        owner: Inherited::new(),
        target: Box::new(move || Some(alloc::string::String::from(target))),
        pid: 0,
        fd: None,
        ns: None,
        registered: target.len() as u64,
    })
}

/// A link that is also a descriptor's second name, as every entry in
/// `/proc/<pid>/fd` is.
fn fd_link(
    pid: usize,
    fd: usize,
    target: impl Fn() -> Option<String> + Send + Sync + 'static,
) -> Arc<dyn Inode> {
    Arc::new(ProcLink {
        ino: next_ino(),
        owner: Inherited::new(),
        target: Box::new(target),
        pid,
        fd: Some(fd),
        ns: None,
        registered: 0,
    })
}

/// A directory of fixed entries.
fn dir() -> Arc<ProcDir> {
    ProcDir::new(None)
}

/// A directory of fixed entries that answers `st_nlink` the way `/proc/sys`
/// and everything beneath it does: `1`, whatever it holds. See [`Links::One`].
fn sys_dir() -> Arc<ProcDir> {
    let mut node = ProcDir::new(None);
    if let Some(dir) = Arc::get_mut(&mut node) {
        dir.links = Links::One;
    }
    node
}

// ---------------------------------------------------------------------------
// /proc/net/{tcp,udp} - the socket table.
//
// The rows are resolved to plain byte fields (`NetRow`) before they reach the
// formatter, so the byte-order and layout of the `/proc/net` text - the part a
// tool like `ss` parses - is unit-testable here without a live network stack;
// only collecting the rows touches smoltcp, and that is the target-only half.
// ---------------------------------------------------------------------------

/// One listening or connected socket, already reduced to the numbers the text
/// format needs: IPv4 octets and port for the two ends, the numeric TCP state
/// (0 for UDP), and the inode the descriptor answers with.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct NetRow {
    pub local: ([u8; 4], u16),
    pub remote: ([u8; 4], u16),
    pub state: u8,
    pub uid: u32,
    pub inode: u64,
}

/// An IPv4 address as `/proc/net` prints it: the octets packed into a u32 read
/// little-endian, so `127.0.0.1` is `0100007F`.
fn net_ip_word(octets: &[u8; 4]) -> u32 {
    (octets[0] as u32)
        | (octets[1] as u32) << 8
        | (octets[2] as u32) << 16
        | (octets[3] as u32) << 24
}

/// Render the socket rows in the `/proc/net/tcp` shape.
fn format_net(rows: &[NetRow]) -> String {
    let mut out = String::from(
        "  sl  local_address rem_address   st tx_queue rx_queue tr tm->when retrnsmt   uid  timeout inode\n",
    );
    for (i, r) in rows.iter().enumerate() {
        out.push_str(&alloc::format!(
            "  {:2}: {:08X}:{:04X} {:08X}:{:04X} {:02X} {:08X}:{:08X} 00:00000000 00000000 {:>7} 0 {:>8} 1 0 0 0\n",
            i,
            net_ip_word(&r.local.0),
            r.local.1,
            net_ip_word(&r.remote.0),
            r.remote.1,
            r.state,
            0u32,
            0u32,
            r.uid,
            r.inode,
        ));
    }
    out
}

/// The live rows for one protocol. Host builds have no stack, so they are
/// empty - the `/proc/net` files then show just the header.
fn net_rows(tcp: bool) -> Vec<NetRow> {
    #[cfg(target_os = "none")]
    {
        crate::net::collect_net_sockets(tcp)
    }
    #[cfg(not(target_os = "none"))]
    {
        let _ = tcp;
        Vec::new()
    }
}

/// Render `/proc/net/route` for a statically-configured interface: the default
/// route (destination `0.0.0.0` via `gw`, `RTF_UP|RTF_GATEWAY`) and the
/// directly-reachable /24 link route. `fastfetch`'s LocalIp and `ip route`
/// parse this text to name the default interface, so it is a real requirement,
/// not decoration. Addresses are the little-endian `%08X` form the file uses.
fn format_route_table(local: &[u8; 4], gw: &[u8; 4]) -> String {
    let network = [local[0], local[1], local[2], 0];
    alloc::format!(
        "Iface\tDestination\tGateway \tFlags\tRefCnt\tUse\tMetric\tMask\t\tMTU\tWindow\tIRTT\n\
         eth0\t{:08X}\t{:08X}\t0003\t0\t0\t0\t{:08X}\t0\t0\t0\n\
         eth0\t{:08X}\t{:08X}\t0001\t0\t0\t0\t{:08X}\t0\t0\t0\n",
        0u32,
        net_ip_word(gw),
        0u32,
        net_ip_word(&network),
        0u32,
        net_ip_word(&[255, 255, 255, 0]),
    )
}

/// The `/proc/net/route` text. Host builds have no stack, so they report the
/// same static configuration the kernel boots with.
fn route_table_text() -> String {
    #[cfg(target_os = "none")]
    {
        format_route_table(&crate::net::LOCAL_IP, &crate::net::GATEWAY_IP)
    }
    #[cfg(not(target_os = "none"))]
    {
        format_route_table(&[10, 0, 2, 15], &[10, 0, 2, 2])
    }
}

/// `/proc/net/dev`: every interface and its frame counters, in Linux's column
/// layout.
///
/// The file is the canonical door for what §10.4's instrument counts - rx/tx
/// packets and bytes per interface - which is why this kernel puts the numbers
/// here rather than behind a private protocol: an ordinary boot answers them,
/// no boot word arms them, and a reader that parses by position (`ifconfig`,
/// `ss -i`, procps' own tools) finds every standard column where Linux puts
/// it. The one divergence is named in [`net_dev_row`]: two words appended past
/// the last standard column, which a positional reader never reaches.
///
/// Both header lines are copied byte for byte from what Linux prints -
/// measured on the host 2026-10-11, and pinned as literals by the test beside
/// [`net_dev_row`] - because the file is parsed by *position*: the column line
/// is where readers find each field, and a program that reads it is not asked
/// to be forgiving. Two header lines, then one row per interface.
fn net_dev_text() -> String {
    let mut out = String::from(
        "Inter-|   Receive                                                |  Transmit\n\
         \x20face |bytes    packets errs drop fifo frame compressed multicast|bytes    packets errs drop fifo colls carrier compressed\n",
    );
    for row in net_dev_rows() {
        out.push_str(&net_dev_row(&row));
    }
    out
}

/// One `/proc/net/dev` row, rendered from a [`NetDevRow`].
///
/// Split from [`net_dev_text`] so the host test hands it hand-built numbers and
/// checks the columns byte for byte - the same shape `partitions_text` uses,
/// and for the same reason: the rendering is the contract, and a machine that
/// has no stack cannot be the only witness to it.
fn net_dev_row(row: &NetDevRow) -> String {
    // The widths below are *measured*, not guessed: real Linux (host,
    // 2026-10-11) right-aligns every value into a fixed advance - the name in
    // six columns plus its colon and one space, then rx bytes/packets at 8,
    // errs/drop/fifo at 5, frame at 6, compressed at 11, multicast at 10, tx
    // bytes at 9, tx packets at 8, errs/drop/fifo at 5, colls at 6, carrier at
    // 8, compressed at 11. A field wider than its column pushes only itself
    // (`%llu` has no truncation), which is what the host's own rows show for a
    // ten-digit byte count - and the test beside this function pins both the
    // aligned shape and that overflow case.
    //
    // The zeros are honest: this kernel's seam does not count errors, drops,
    // fifos or collisions - a frame either crosses or does not - and zero is
    // what Linux itself reports for a driver that keeps no such counter.
    //
    // The two appended words are this kernel's own, *after* the last standard
    // column: `mtu` because `ip -s link` reads the link's current MTU and this
    // kernel's is settable (`ip link set eth0 mtu N`), and `pool=<hits>:<misses>`
    // because §10.4's instrument state has no Linux column to live in — inventing
    // one *inside* the table would shift every reader's positions, which is the
    // wrong-shape answer, while extra words at the tail are invisible to a
    // parser that stops at `compressed`. Divergence disclosed here, in
    // `docs/uapi/`, and read by `t-netstats`.
    alloc::format!(
        "{:>6}: {:>7} {:>7} {:>4} {:>4} {:>4} {:>5} {:>10} {:>9} {:>8} {:>7} {:>4} {:>4} {:>4} {:>5} {:>7} {:>10} mtu {mtu} pool={hits}:{misses}\n",
        row.name,
        row.rx_bytes,
        row.rx_packets,
        0u64,
        0u64,
        0u64,
        0u64,
        0u64,
        0u64,
        row.tx_bytes,
        row.tx_packets,
        0u64,
        0u64,
        0u64,
        0u64,
        0u64,
        0u64,
        mtu = row.mtu,
        hits = row.pool_hits,
        misses = row.pool_misses,
    )
}

/// A `/proc/net/dev` row as plain numbers, so the renderer is testable without
/// a stack and the collector stays a translation layer.
pub(crate) struct NetDevRow {
    pub name: &'static str,
    pub rx_bytes: u64,
    pub rx_packets: u64,
    pub tx_bytes: u64,
    pub tx_packets: u64,
    pub mtu: usize,
    pub pool_hits: u64,
    pub pool_misses: u64,
}

/// The rows, from the seam's counters on the machine.
///
/// The same two-body rule as [`net_rows`], but with nothing to stub on the
/// host: the *renderer*'s claims are pinned against hand-built [`NetDevRow`]
/// values by the tests below, and a host build has no seam to count - so the
/// empty answer here is the honest one, not a fixture dressed up as data. The
/// stats type lives in `crate::net::pool`, inside the machine-gated stack - the
/// host build never names it, only its own [`NetDevRow`] twin.
fn net_dev_rows() -> Vec<NetDevRow> {
    #[cfg(target_os = "none")]
    {
        crate::net::net_dev_rows()
            .into_iter()
            .map(Into::into)
            .collect()
    }
    #[cfg(not(target_os = "none"))]
    Vec::new()
}

#[cfg(target_os = "none")]
impl From<crate::net::pool::NetDevStats> for NetDevRow {
    fn from(s: crate::net::pool::NetDevStats) -> NetDevRow {
        NetDevRow {
            name: s.name,
            rx_bytes: s.rx_bytes,
            rx_packets: s.rx_packets,
            tx_bytes: s.tx_bytes,
            tx_packets: s.tx_packets,
            mtu: s.mtu,
            pool_hits: s.pool_hits,
            pool_misses: s.pool_misses,
        }
    }
}

// ---------------------------------------------------------------------------
// The questions /proc asks the scheduler.
//
// Host builds have no scheduler, and this filesystem is compiled into them so
// its shapes are unit-testable - so each of these answers emptily there
// rather than failing to compile. A /proc with no processes is what a machine
// that has not started any would report.
// ---------------------------------------------------------------------------

#[cfg(target_os = "none")]
fn current_pid() -> usize {
    crate::sched::current_tgid().0
}

#[cfg(not(target_os = "none"))]
fn current_pid() -> usize {
    1
}

/// The number the **reader** sees for a task, given the slot it lives in.
///
/// `/proc` is one tree that two readers can walk into two different answers,
/// because a pid namespace gives one task two numbers. The rule is the whole
/// feature in one line - *the number is the reader's* - and it is applied at
/// the two funnels below (which names a directory has, and which directory a
/// name resolves to) plus at every place this file *prints* an id, so that a
/// `/proc/<pid>/status` and the directory it came from cannot disagree.
///
/// Falls back to the slot for a task the reader's namespace does not contain,
/// which cannot happen for a task the reader just found in its own tree: the
/// fallback is here so a disagreement answers a number rather than stopping the
/// machine.
fn reader_number(slot: usize) -> usize {
    crate::sched::pid_number_of(crate::sched::TaskId(slot)).map_or(slot, |n| n as usize)
}

/// The `NSpid`-style chain of numbers for a slot - every level of the task's own
/// namespace chain, outermost first, tab-separated, which is what `status`'s
/// `NStgid`/`NSpid`/`NSpgid` carry.
///
/// Deliberately not [`reader_number`]: the *reader's* number is what `Pid:`/`Tgid:`
/// answer, while these fields list the task "in each of the PID namespaces of
/// which it is a member", so the same file line reads the same for every reader.
/// See `sched::pid_numbers_of` for the shape and its measurement.
fn number_chain(slot: usize) -> String {
    let mut out = String::new();
    for n in crate::sched::pid_numbers_of(crate::sched::TaskId(slot)) {
        if !out.is_empty() {
            out.push('\t');
        }
        out.push_str(&alloc::format!("{n}"));
    }
    if out.is_empty() {
        // Nothing answers for that id any more - a session leader the task
        // outlived, or a task that exited between the snapshot and this render.
        // The number itself is what Linux keeps in that case (an id outlives the
        // process it named), and it is the same fallback [`reader_number`] makes.
        out.push_str(&alloc::format!("{slot}"));
    }
    out
}

/// The slot a number written by the **reader** names, if it names a live task
/// at all - the inverse of [`reader_number`], and where a number from another
/// namespace stops being a name.
fn reader_task(number: usize) -> Option<usize> {
    crate::sched::resolve_pid(number as i64).map(|id| id.0)
}

/// Every process id, in the order the task table holds them. Threads are left
/// out: a process *is* its leader's id, and listing a thread's tid beside it
/// would be two names for one process.
#[cfg(target_os = "none")]
fn process_ids() -> Vec<usize> {
    crate::sched::snapshots()
        .into_iter()
        .filter(|task| task.pid == task.tid)
        .map(|task| reader_number(task.pid))
        .collect()
}

#[cfg(not(target_os = "none"))]
fn process_ids() -> Vec<usize> {
    Vec::new()
}

/// Whether a task this tree still holds has a tid that names a directory.
///
/// Linux unhooks a task from the namespace it was numbered in **at its exit**,
/// unless it leads its thread group - `__unhash_process` asks
/// `thread_group_leader`, which is `pid == tgid`. That one clause is why a dead
/// *process* keeps its `/proc/<pid>` until it is reaped (a `ps` reads a
/// zombie's record, and item 63's pin reads a zombie's byte through it) while a
/// dead *thread*'s tid names nothing at all. Measured on a current host
/// (`docs/notes/probes/probe_tid_dir.c`, Linux 7.2.11): a thread that returns from its
/// start routine - joined or not, and in the same instant - is gone from
/// `/proc/<pid>/task`, and `/proc/<tid>` is `ENOENT`, with its leader still
/// listed beside it.
///
/// The question is asked of the *state letter* because that is what a snapshot
/// carries: `snapshot_of` writes `Z` for `exited` and nothing else does.
///
/// This kernel keeps a dead thread's slot until the slot is reused (its retired
/// record is what holds it), which is a fact about the task table rather than
/// about `/proc` - so the clause is applied at the two funnels that *name* a
/// task ([`process_dir`] and [`thread_ids`]) instead of being left to the
/// table's own liveness.
fn tid_has_a_directory(state: char, tid: usize, pid: usize) -> bool {
    !(state == 'Z' && tid != pid)
}

/// The ids of every thread in the process `pid`, leader included - and, like
/// Linux's own listing, the *live* ones: a thread that has left takes its tid
/// out of the group with it ([`tid_has_a_directory`]).
#[cfg(target_os = "none")]
fn thread_ids(pid: usize) -> Vec<usize> {
    crate::sched::thread_snapshots(pid)
        .into_iter()
        .filter(|task| tid_has_a_directory(task.state, task.tid, task.pid))
        .map(|task| task.tid)
        .collect()
}

#[cfg(not(target_os = "none"))]
fn thread_ids(_pid: usize) -> Vec<usize> {
    Vec::new()
}

/// The children a task's `children` file lists: the tasks **that task**
/// forked.
///
/// Keyed on the *forking task* and not on the process, which is Linux's own
/// link (`real_parent`) and the whole of what item 64's residual named.
/// Measured on a current host (`docs/notes/probes/probe_children_owner.c`, Linux
/// 7.2.11, a live thread of a live group): a child forked by a **non-leader
/// thread** is listed under `/proc/<pid>/task/<tid>/children` alone - the
/// group's file held the leader's own child and not the thread's, and the
/// thread's file the other way round, in the same instant.
///
/// Two clauses belong to the file rather than to the link:
///
///   * a **thread is not a child**: a `CLONE_THREAD` task goes on no
///     `children` list at all (Linux's `copy_process` asks
///     `thread_group_leader`), which is why the filter wants a leader - and
///     it is measured: the leader's file listed its forked child while a
///     `pthread_create`d thread of the same group stood beside it, nowhere on
///     the list.
///   * a **corpse stays**: a task that has exited but has not been reaped is
///     still its parent's child, and leaves the list at the reap rather than at
///     the exit (measured: an unreaped child that had exited was listed beside
///     the live ones, and the reading after its `waitpid` no longer carried it).
fn child_slots(tasks: &[Process], slot: usize) -> Vec<usize> {
    let mut ids: Vec<usize> = tasks
        .iter()
        .filter(|task| task.pid == task.tid && task.parent == Some(slot))
        .map(|task| task.pid)
        .collect();
    ids.sort_unstable();
    ids
}

/// The children of the task in `slot`, as `children` reports them - the rule
/// above over the live task table.
#[cfg(target_os = "none")]
fn child_ids(slot: usize) -> Vec<usize> {
    child_slots(&crate::sched::snapshots(), slot)
}

#[cfg(not(target_os = "none"))]
fn child_ids(_slot: usize) -> Vec<usize> {
    Vec::new()
}

/// The descriptor numbers `pid` has open.
/// The descriptor numbers `pid` has open - what `/proc/<pid>/fd` lists.
///
/// The numbers only, deliberately: naming a descriptor is a search of the
/// filesystem tree, and this is a *listing*, which a tree search is itself
/// made of. Asking for a name here would put the search inside its own
/// listing - `/proc/<pid>/fd` again, one stack deeper, without end - so a
/// name is computed where one is actually wanted, by `readlink` on an entry.
#[cfg(target_os = "none")]
fn fd_numbers(pid: usize) -> Vec<String> {
    crate::sched::descriptor_numbers(pid)
        .into_iter()
        .map(|fd| alloc::format!("{fd}"))
        .collect()
}

#[cfg(not(target_os = "none"))]
fn fd_numbers(_pid: usize) -> Vec<String> {
    Vec::new()
}

/// What the descriptor `fd` of `pid` is reported as: the path it was opened
/// by, or the anonymous spelling a pipe or a socket falls back to. `None`
/// only when the descriptor is not open.
#[cfg(target_os = "none")]
fn fd_target(pid: usize, fd: usize) -> Option<String> {
    crate::sched::descriptors_of(pid)
        .into_iter()
        .find(|(number, _name)| *number == fd)
        .map(|(_number, name)| name)
}

#[cfg(not(target_os = "none"))]
fn fd_target(_pid: usize, _fd: usize) -> Option<String> {
    None
}

/// The permission bits a proc directory reports about itself.
///
/// Not the kind's `0755`. Measured whole on a current host
/// (`docs/notes/probes/probe_proc_node_modes.c`, Linux 7.2.9, `lstat` through
/// `syscall(2)`, over every path this tree builds): `/proc`, `/proc/sys`,
/// `/proc/sys/kernel`, `/proc/net`, `/proc/bus`, `/proc/bus/pci`, every
/// `/proc/<pid>` and `/proc/<pid>/task` answer `0555` - a reader of the tree
/// may look inside it and may not write to it, and the `w` bit is absent from
/// all three triads. The two directories whose own word is narrower are the
/// two named where they are built: `/proc/<pid>/fd` (`0500`) and
/// `/proc/<pid>/ns` (`0511`).
const PROC_DIR_MODE: u32 = 0o555;

/// The permission bits a generated file that cannot be written reports.
///
/// Linux creates a proc file with `S_IRUGO` when it names no mode of its own,
/// and that is most of them: measured on a current host, `/proc/version`,
/// `/proc/meminfo`, `/proc/self/status`, `/proc/net/tcp` and
/// `/proc/sys/kernel/random/poolsize` all answer `0444` where this kernel
/// reported its kind's `0644`. The word follows the node's *shape* here - a
/// file nothing can write is `0444` - which is why the handful of files Linux
/// made writable and this kernel did not (`/proc/sys/kernel/pid_max`,
/// `/proc/<pid>/comm`, ...) report the read-only word: the file refuses the
/// write, and the word says so (`docs/uapi/` §5.2).
const PROC_RO_FILE_MODE: u32 = 0o444;

/// The permission bits a file that can be read *and* written reports: the
/// sysctls, the map files, and the process's own `/proc/bus/pci/<bus>/<dev>`
/// configuration space.
///
/// `0644` is Linux's word for every one of them - measured on a current host
/// for `/proc/sys/kernel/hostname`, `/proc/sys/fs/protected_hardlinks`,
/// `/proc/<pid>/oom_score_adj`, `/proc/<pid>/uid_map`, `/proc/net/ipv4/...`
/// and `/proc/bus/pci/00/00.0`, each of which this kernel builds as a
/// `ProcCtl` or a `ProcConfig`.
const PROC_RW_FILE_MODE: u32 = 0o644;

/// The size an `/proc/<pid>/fd/<N>` link reports about itself.
///
/// 64 on Linux, for every descriptor and whatever it names - measured on a
/// current host with `docs/notes/probes/probe_proclink_mode.c` (`lstat` through
/// `syscall(2)`, Linux 7.2.9): the read-only link to a 9-byte `/dev/null`, the
/// `O_RDWR` one, and one whose target is a pathless socket all answer 64, while
/// `readlink` answers the target's *text* and the same call on `exe`/`cwd`/
/// `root` answers 0. It is procfs's own constant rather than a property of the
/// file the descriptor holds, which is why it lives here and not on the
/// description.
const FD_LINK_SIZE: u64 = 64;

/// The permission bits an `/proc/<pid>/fd/<N>` link reports about itself, from
/// the direction its descriptor was opened in.
///
/// Measured on a current host (`docs/notes/probes/probe_proclink_mode.c`, `lstat`
/// through `syscall(2)`, one descriptor per direction): `0500` read-only,
/// `0300` write-only, `0700` both - the two halves are *bits*, so a descriptor
/// opened both ways carries both - and `0` for one opened with neither, which is
/// what an `O_PATH` descriptor reports. This kernel has no `O_PATH` (its `open`
/// drops the bit and serves the open it was asked for), so the zero case is
/// named in `docs/uapi/` §5.2 rather than reachable here.
///
/// A descriptor that is not open answers the read half. That is a default
/// rather than a measurement: by the time a caller could see it the name is
/// `ENOENT`, because the entry is minted per lookup from the descriptor list.
fn fd_link_mode(access: u32) -> u32 {
    use crate::vfs::file::{ACC_RDONLY, ACC_WRONLY};
    match access {
        ACC_WRONLY => 0o300,
        ACC_RDONLY => 0o500,
        _ => 0o700,
    }
}

/// The direction the descriptor `fd` of `pid` was opened in, or `None` when it
/// is not open.
#[cfg(target_os = "none")]
fn fd_access(pid: usize, fd: usize) -> Option<u32> {
    crate::sched::descriptor_access(pid, fd)
}

/// The host build has no task table, so no descriptor has a direction; the
/// shape tests that reach here get the read-only word.
#[cfg(not(target_os = "none"))]
fn fd_access(_pid: usize, _fd: usize) -> Option<u32> {
    None
}

/// The facts about a process that the files below are built from.
#[cfg(target_os = "none")]
pub type Process = crate::sched::TaskSnapshot;

/// The same shape on a build with no scheduler.
///
/// It carries the fields because the generators below are compiled on the host
/// too - that is what makes their file shapes testable - and every one of them
/// answers `None` there, since none of them ever finds a process.
#[cfg(not(target_os = "none"))]
pub struct Process {
    pub comm: String,
    pub exe: String,
    pub argv: alloc::sync::Arc<Vec<String>>,
    pub env: alloc::sync::Arc<Vec<String>>,
    pub cwd: String,
    pub state: char,
    pub pid: usize,
    pub tid: usize,
    pub parent: Option<usize>,
    pub ppid: usize,
    pub pgid: usize,
    pub session: usize,
    pub threads: usize,
    pub rss_pages: usize,
    /// See [`crate::sched::TaskSnapshot::virtual_pages`] - the pages the
    /// group's address space has mapped, for `stat`'s `vsize` and `statm`'s
    /// first field. Distinct from `rss_pages`, which counts what is present.
    pub virtual_pages: usize,
    /// See [`crate::sched::TaskSnapshot::nice`] - the mirror carries the field
    /// because the *generators* are compiled here too, which is what makes the
    /// file's shape host-testable.
    pub nice: i32,
    pub exit_signal: u8,
    /// See [`crate::sched::TaskSnapshot::cpu`] - the mirror carries the field
    /// because the *generators* are compiled here too, which is what makes the
    /// file's shape host-testable.
    pub cpu: (u64, u64, u64, u64),
    /// See [`crate::sched::TaskSnapshot::cpu_own`].
    pub cpu_own: (u64, u64),
    /// See [`crate::sched::TaskSnapshot::switches`] - this thread's context
    /// switches, the two `/proc/<pid>/status` lines.
    pub switches: (u64, u64),
    /// See [`crate::sched::TaskSnapshot::start_nanos`] - when the task came
    /// into being, for `stat`'s field 22.
    pub start_nanos: u64,
    /// See [`crate::sched::TaskSnapshot::umask`] - `status`'s `Umask:` line.
    pub umask: u32,
    /// See [`crate::sched::TaskSnapshot::no_new_privs`].
    pub no_new_privs: bool,
    /// See [`crate::sched::TaskSnapshot::seccomp_mode`] and
    /// [`crate::sched::TaskSnapshot::seccomp_filters`].
    pub seccomp_mode: u8,
    pub seccomp_filters: usize,
    /// See [`crate::sched::TaskSnapshot::groups`] - `status`'s `Groups:` line.
    pub groups: alloc::vec::Vec<u32>,
    /// See [`crate::sched::TaskSnapshot::peak_pages`] and `hwm_frames` - the two
    /// high-water marks `status` prints as `VmPeak` and `VmHWM`.
    pub peak_pages: usize,
    pub hwm_frames: usize,
    /// See [`crate::sched::TaskSnapshot::cap_inheritable`] and its siblings.
    pub cap_inheritable: u64,
    pub cap_permitted: u64,
    pub cap_effective: u64,
    pub cap_bounding: u64,
    /// See [`crate::sched::TaskSnapshot::pending`] - `/proc/<pid>/stat`'s
    /// field 31.
    pub pending: u64,
    /// See [`crate::sched::TaskSnapshot::blocked`] - field 32.
    pub blocked: u64,
    /// See [`crate::sched::TaskSnapshot::ignored`] - field 33.
    pub ignored: u64,
    /// See [`crate::sched::TaskSnapshot::caught`] - field 34.
    pub caught: u64,
    /// See [`crate::sched::TaskSnapshot::fd_slots`] - `status`'s `FDSize:`.
    pub fd_slots: usize,
    /// See [`crate::sched::TaskSnapshot::sig_queued`] - `SigQ:`'s numerator.
    pub sig_queued: u64,
    /// See [`crate::sched::TaskSnapshot::sig_pending_limit`] - `SigQ:`'s
    /// denominator.
    pub sig_pending_limit: u64,
    /// See [`crate::sched::TaskSnapshot::rsslim`] - `stat`'s field 25.
    pub rsslim: u64,
    /// See [`crate::sched::TaskSnapshot::exit_code`] - `stat`'s field 52.
    pub exit_code: i32,
    /// See [`crate::sched::TaskSnapshot::image`] - `stat`'s fields 26-28 and
    /// the addresses `VmExe`/`VmLib` are split at.
    pub image: crate::mm::ImageBounds,
    /// See [`crate::sched::TaskSnapshot::books`] - `(exec_vm, stack_vm,
    /// data_vm)`, the three page books behind `VmExe`/`VmLib`/`VmStk`/`VmData`.
    pub books: (usize, usize, usize),
    /// See [`crate::sched::TaskSnapshot::rss_split`] - `(anon, file, shmem)`
    /// pages, behind `RssAnon`/`RssFile`/`RssShmem` and `statm`'s third field.
    pub rss_split: (usize, usize, usize),
    /// See [`crate::sched::TaskSnapshot::locked_pages`] - the pages pinned by
    /// `mlock`, which `VmLck` prints in kilobytes.
    pub locked_pages: usize,
    /// See [`crate::sched::TaskSnapshot::tty_nr`] - `stat`'s field 7, the
    /// controlling terminal's encoded device id, or `0`.
    pub tty_nr: u32,
    /// See [`crate::sched::TaskSnapshot::terminal_foreground`] - `stat`'s field
    /// 8 as the foreground group's **slot**, or `None` for no terminal.
    pub terminal_foreground: Option<usize>,
    /// See [`crate::sched::TaskSnapshot::timers`] - the group's POSIX timers,
    /// four lines each in `/proc/<pid>/timers`, newest number first.
    pub timers: alloc::vec::Vec<crate::abi::TimerLine>,
    /// See [`crate::sched::TaskSnapshot::minflt`] - `stat`'s field 10, the
    /// group's own minor faults.
    pub minflt: u64,
    /// See [`crate::sched::TaskSnapshot::cminflt`] - field 11, the same count
    /// for the children this group has collected.
    pub cminflt: u64,
    /// See [`crate::sched::TaskSnapshot::minflt_own`] - field 10 of the
    /// `task/<tid>/` spelling, this thread's own count.
    pub minflt_own: u64,
    /// See [`crate::sched::TaskSnapshot::flags`] - `stat`'s field 9, the
    /// task-state bitmask.
    pub flags: u32,
}

/// One process, by pid. `None` when nothing answers to it.
#[cfg(target_os = "none")]
fn task(pid: usize) -> Option<Process> {
    crate::sched::snapshot(pid)
}

#[cfg(not(target_os = "none"))]
fn task(_pid: usize) -> Option<Process> {
    None
}

// ---------------------------------------------------------------------------
// /proc/<pid>: the files a process is described by.
// ---------------------------------------------------------------------------

/// `/proc/<pid>/stat`'s field 38, `exit_signal`: the signal this task's death
/// reports, as Linux prints it.
///
/// Linux stores the byte `clone` carried on the task, rewrites that byte to
/// **`-1`** for a task created with `CLONE_THREAD` (its `copy_process`: a
/// thread never notifies anyone of its death), and prints what it stored - so
/// the field is a *signed* word carrying a number no signal byte can. Measured
/// whole on a current host first (`docs/notes/probes/probe_exit_signal_field.c`, Linux
/// 7.2.11), the byte the only variable: a `fork`'s child reports `17`, a raw
/// `clone(0)` child `0`, a `clone(SIGTERM)` child `15` (its own number, which
/// is what makes this a report rather than a constant), a **thread** `-1`
/// through both `/proc/<pid>/task/<tid>/stat` and the tid's own
/// `/proc/<tid>/stat`, the *leader* of a threaded process its own `17`, and a
/// zombie keeps the byte it died with. The file is `stat` and not `status`:
/// `/proc/<pid>/status` has no such line at all on Linux, which the same run
/// measured and which corrects the name `docs/ROADMAP.md` and `docs/uapi/` §5.2
/// carried for this field (`docs/uapi/` §5.1 item 63 is the landing).
///
/// This kernel's threads **store** `SIGCHLD` instead of `-1`, deliberately: the
/// one place a thread does leave a record is its group's `Retired`, and a
/// `wait` that named that slot must not read it as a "clone" child's (the
/// creation site in `sched::runtime::child_exit` says so in full). So the
/// report is derived from the task's own shape rather than read off the stored
/// byte, and the caller asks that shape the way Linux does: a task whose id is
/// not its group's is a thread, which is Linux's own `p->pid != p->tgid`.
/// `wchan`'s number: the wait the task last slept in. The host build has no
/// task table and nothing there sleeps in a kernel park, so it answers the `0`
/// that means "nothing to name" - the same split `vfs::ext4`'s `claim_park`
/// takes, and for the same reason: the field's *shape* is host-testable and the
/// number is the machine's.
/// `/proc/<pid>/wchan`'s whole content: the wait the task is in **now**.
///
/// The word comes from [`crate::sched::wchan`], which is host-compiled and
/// carries the measurements; this function is only the machine's half, for the
/// same reason [`wchan_of`] is: the host build has no task table and nothing
/// there sleeps in a kernel park.
///
/// Two shapes it keeps deliberately:
///
/// * **No newline.** Linux's file is the word and nothing else - measured
///   (the w.c probe), where `read` of the whole file answers 14
///   bytes for `anon_pipe_read` and 1 for `0`. That is the one place this file
///   differs from `/proc/<pid>/comm`, which does end in a newline.
/// * **`None` only for a task that is gone**, so the read answers `ENOENT` for
///   a collected pid. A task the caller may not inspect is *not* `None`: Linux
///   answers `0` there rather than refusing (the perm3.c probe), and
///   that distinction is the one thing a naive "ptrace gate" would get wrong.
fn wchan_text(tid: usize) -> Option<String> {
    #[cfg(target_os = "none")]
    {
        let wait = crate::sched::task_wait(crate::sched::TaskId(tid))?;
        Some(alloc::string::String::from(
            crate::sched::wchan::wchan_word(wait),
        ))
    }
    #[cfg(not(target_os = "none"))]
    {
        let _ = tid;
        None
    }
}

/// `/proc/<pid>/stack`: the kernel stack's return-address candidates, or
/// `ENOENT` when the task is gone, a zombie, or not ours to inspect.
///
/// The authority is the same `ptrace_may_access` question `maps`/`smaps` ask
/// (`crate::sched::may_inspect`), because a kernel stack is memory the process
/// did not choose to publish. The frames are the machine's text-range words in
/// the task's own kernel stack ([`crate::sched::stack_trace_text`], whose note
/// says why a scan rather than a frame-pointer walk); Linux prints `[<0>]`
/// before each frame and a kernel without kallsyms prints the raw address after
/// it, which is the honest shape this machine can produce - there are no
/// symbols in a stripped image to name.
fn stack_text(slot: usize) -> Option<String> {
    #[cfg(target_os = "none")]
    {
        if crate::sched::may_inspect(crate::sched::TaskId(slot)) != Some(true) {
            return None;
        }
        crate::sched::stack_trace_text(crate::sched::TaskId(slot), 64)
    }
    #[cfg(not(target_os = "none"))]
    {
        let _ = slot;
        None
    }
}

/// `/proc/<pid>/io`'s seven lines, rendered from the counters.
///
/// A pure function so the shape is pinned by a host test - the numbers come from
/// a task table the host does not have, but the *format* is this file's whole
/// contract and is checkable anywhere. Measured on a current host (Linux 7.2.14,
/// the shape.c probe), byte for byte:
///
/// ```text
/// rchar: 2026894
/// wchar: 23323
/// syscr: 772
/// syscw: 58
/// read_bytes: 0
/// write_bytes: 24576
/// cancelled_write_bytes: 0
/// ```
///
/// Seven lines, `name: value`, one space after the colon, a newline after every
/// line including the last, and no padding or alignment - the numbers are plain
/// decimal and the names are exactly these.
///
/// The last three are **zero here, and that is a named gap rather than an
/// answer**: they count bytes that actually reached or came from a device
/// (`read_bytes`/`write_bytes`) and writes that were cancelled before they did
/// (`cancelled_write_bytes`). This kernel's ext4 cache knows a fill from a hit,
/// but nothing counts *device-layer* bytes per task, so a number would be
/// invented. Linux's own measurement (the storage.c probe): a cold
/// 4 KiB read moved `read_bytes` by 4096, a second read of the same file moved it
/// again, and `read(/dev/zero)` moved `rchar` by 8528 while `read_bytes` stayed
/// put. See `docs/notes/` §6.135.
fn io_text(rchar: u64, wchar: u64, syscr: u64, syscw: u64) -> alloc::string::String {
    alloc::format!(
        "rchar: {rchar}\n\
         wchar: {wchar}\n\
         syscr: {syscr}\n\
         syscw: {syscw}\n\
         read_bytes: 0\n\
         write_bytes: 0\n\
         cancelled_write_bytes: 0\n"
    )
}

/// The `io` file's body for one task, or `None` when it is not there.
///
/// Two readings, one per spelling: `/proc/<pid>/io` is the **group's** totals and
/// `/proc/<pid>/task/<tid>/io` is that thread's own - measured on a current host
/// (the shape.c probe): a process whose worker had read 352402 bytes
/// read `rchar: 2026894` in its own file and `352402` in the worker's.
fn io_body(slot: usize, whole: bool) -> Option<alloc::string::String> {
    #[cfg(target_os = "none")]
    {
        let id = crate::sched::TaskId(slot);
        let (rchar, wchar, syscr, syscw) = if whole {
            crate::sched::io_of_group(id)?
        } else {
            crate::sched::io_of(id)?
        };
        Some(io_text(rchar, wchar, syscr, syscw))
    }
    #[cfg(not(target_os = "none"))]
    {
        let _ = (slot, whole);
        None
    }
}

/// The body of `/proc/<pid>/timers`: four lines per POSIX timer, newest number
/// first.
///
/// Linux writes, per timer (`kernel/time/posix-timers.c`'s `proc_timers_show`,
/// read off a 7.2.14 host in the  probe):
///
/// ```text
/// ID: 2
/// signal: 12/0000000000000000
/// notify: signal/tid.17626
/// ClockID: -6
/// ```
///
/// - the `ID` is the number `timer_create` answered with, and the ids are listed
///   **descending** (five creates then a delete printed `5, 4, 3, 2, 0`);
/// - `signal:` is `signo/sigval` with the value in sixteen hex digits;
/// - `notify:` is `none|signal|thread` and then the subject as `pid.<n>` for the
///   first two and `tid.<n>` for the third, named in the **reader's** pid
///   namespace - which is why the subject arrives as a task id and is translated
///   here;
/// - `ClockID:` is `timer->it_clock`, the caller's id for a wall clock and the
///   kernel's encoded form for a CPU clock ([`crate::abi::timer_clock_word`]).
///
/// The file is empty (zero bytes, not a blank line) for a process with no
/// timers, and `itimer`s do not appear in it at all - measured: `setitimer` on
/// `ITIMER_REAL` and `ITIMER_VIRTUAL` left the three POSIX lines unchanged.
fn timers_text(lines: &[crate::abi::TimerLine], translate: impl Fn(usize) -> usize) -> String {
    let mut body = alloc::string::String::new();
    for line in lines {
        // Measured: a `SIGEV_THREAD_ID` timer reads `signal/tid.N`, not
        // `thread/...` - the word before the slash names the *notification
        // mechanism*, and a thread-directed timer still notifies by signal; the
        // slash's suffix is what says the subject is a thread.
        let (what, prefix) = match line.kind {
            crate::abi::TIMER_NOTIFY_NONE => ("none", "pid"),
            crate::abi::TIMER_NOTIFY_SIGNAL => ("signal", "pid"),
            _ => ("signal", "tid"),
        };
        let subject = translate(line.subject as usize);
        body.push_str(&alloc::format!(
            "ID: {id}\nsignal: {signo}/{value}\nnotify: {what}/{prefix}.{subject}\nClockID: {clock}\n",
            id = line.id,
            signo = line.signo,
            value = hex16(line.value),
            what = what,
            prefix = prefix,
            subject = subject,
            clock = line.clock_word,
        ));
    }
    body
}

/// A `sigval` as Linux's `%px` writes it: sixteen lowercase hex digits, no
/// `0x`, zero padded.
fn hex16(value: u64) -> alloc::string::String {
    alloc::format!("{value:016x}")
}

/// The `timers` file's body for one process, or `None` when it is not there.
///
/// `None` covers both shapes Linux distinguishes: a number that names nothing,
/// and a task that has exited - measured on the host, a zombie's
/// `/proc/<pid>/timers` is `ENOENT` (its `signal_struct` is gone with the
/// address space), which the file has no second answer for (§6.137).
fn timers_body(slot: usize) -> Option<alloc::string::String> {
    #[cfg(target_os = "none")]
    {
        let lines = crate::sched::timer_lines(crate::sched::TaskId(slot))?;
        Some(timers_text(&lines, reader_number))
    }
    #[cfg(not(target_os = "none"))]
    {
        let _ = slot;
        None
    }
}

/// The bytes of `/proc/<pid>/auxv`: the auxiliary vector the loader pushed
/// onto this process's initial stack, terminator included.
///
/// Not reformatted and not rebuilt: the file is a read of the copy the address
/// space keeps (Linux's `mm->saved_auxv`), which is the only way a reader can
/// trust it. A process that changed its ids after `exec` still reads the ids
/// the vector a task's memory file reports, in the three cases Linux's own
/// opening of the file distinguishes ([`crate::sched::TaskMemory`]).
///
/// It is a function of the open, not of the read: `/proc/<pid>/auxv` grabs the
/// address space when it is opened (`mm_access`), so a zombie's is `ESRCH` and a
/// reaped number's is `ENOENT` rather than a read that fails. Measured on a
/// current host (the z.c probe, Linux 7.2.14): open of a live
/// child's `auxv` succeeds and reads 368 bytes; the same child as a zombie is
/// `-1 errno=3`; after the parent reaps, `-1 errno=2`.
fn auxv_memory(tid: usize) -> crate::sched::TaskMemory {
    #[cfg(target_os = "none")]
    {
        crate::sched::saved_auxv_of(crate::sched::TaskId(tid))
    }
    #[cfg(not(target_os = "none"))]
    {
        let _ = tid;
        crate::sched::TaskMemory::NoTask
    }
}

/// the environment block a task's memory file reports, in the same three cases.
///
/// Same door, same rule: the block lives in the address space the zombie no
/// longer has. This kernel used to hand a zombie's 14 bytes out - the guest
/// probe in `docs/notes/` §6.136's row shows it - which is the over-serving
/// item 268 closed.
///
/// The file is not decoration, and the boot that lacked it says so. OpenRC's
/// `init.sh` decides whether `/proc` still needs mounting by reading *this*
/// file twice under two different values of a variable it sets on the command
/// line - `VAR=a md5sum /proc/self/environ` against `VAR=b md5sum ...` - and
/// treating two *different* digests as proof that a live procfs is already
/// there (identical digests mean the path is stale cruft in the root
/// filesystem, which is the case the test exists to catch). With the name
/// absent, `[ -e /proc/self/environ ]` fails, so the check never runs, OpenRC
/// concludes "not mounted" and mounts over the procfs our disk `/init` had
/// already mounted: `mount: mounting proc on /proc failed: Resource busy`,
/// with the `/proc` service reporting `[ !! ]` on the Alpine boot.
fn environ_memory(pid: usize) -> crate::sched::TaskMemory {
    #[cfg(target_os = "none")]
    {
        crate::sched::environment_of(crate::sched::TaskId(pid))
    }
    #[cfg(not(target_os = "none"))]
    {
        let _ = pid;
        crate::sched::TaskMemory::NoTask
    }
}

fn wchan_of(tid: usize) -> u8 {
    #[cfg(target_os = "none")]
    return crate::sched::park_site(tid);
    #[cfg(not(target_os = "none"))]
    {
        let _ = tid;
        0
    }
}

fn exit_signal_field(exit_signal: u8, is_thread: bool) -> i32 {
    if is_thread {
        -1
    } else {
        i32::from(exit_signal)
    }
}

/// The one line `/proc/<pid>/stat` is, in Linux's own field order.
///
/// Fifty-two fields, because that is what the file is: a `ps` reads field 4
/// for the parent and field 3 for the state, and a tool that stops reading
/// after the ones it wants still lands on the right ones. Fields this kernel
/// does not account - page faults - are zero, which is what a machine that
/// never counted them would honestly report. CPU is *not* one of them: the
/// timer interrupt charges every task, and fields 14-17 carry those numbers
/// scaled to the `USER_HZ` ticks a reader expects (see `user_hz_ticks`).
///
/// `whole` is Linux's own flag, and it picks **whose** CPU fields 14 and 15
/// report: set for `/proc/<pid>/stat` and for a thread's `/proc/<tid>/stat`
/// (the *group's* total), clear only for `/proc/<pid>/task/<tid>/stat` (that
/// thread's own). The two spellings reach this function with the same two
/// numbers, so the difference cannot be read off the arguments - it is the
/// caller that knows which file it is building. Measured on a current host
/// (the s8.c probe, Linux 7.2.14): `/proc/<pid>/stat`'s field 14
/// answered `66` while the reading thread's own CPU was `0.030 s` of `0.667 s`.
/// A kernel tick count as `USER_HZ` ticks, the unit `/proc/<pid>/stat`'s CPU
/// fields are in on Linux.
///
/// `USER_HZ` is 100 on every Linux that exists (it is ABI, not a setting),
/// while this kernel's timer runs at [`crate::hal::TICK_HZ`] - so the scaling
/// is a multiply and a divide, the same shape `handle_times` and `write_rusage`
/// use to answer microseconds. Truncating rather than rounding is Linux's own
/// choice: the fields count completed ticks.
/// Fields 14-17 of `/proc/<pid>/stat`, in `USER_HZ` ticks: which pair fields
/// 14 and 15 carry is Linux's `whole` flag ([`stat_line`] explains it), while
/// 16 and 17 are the group's children either way - the child totals sit in the
/// group's `signal_struct` on Linux, not on the task.
fn cpu_fields(task: &Process, whole: bool) -> (u64, u64, u64, u64) {
    let own = if whole {
        (task.cpu.0, task.cpu.1)
    } else {
        task.cpu_own
    };
    (
        user_hz_ticks(own.0),
        user_hz_ticks(own.1),
        user_hz_ticks(task.cpu.2),
        user_hz_ticks(task.cpu.3),
    )
}

fn user_hz_ticks(ticks: u64) -> u64 {
    #[cfg(target_os = "none")]
    let hz = crate::hal::TICK_HZ as u64;
    // The host build has no timer at all: nothing it generates counts ticks,
    // so the divisor only has to be the machine's for the *shape* the host
    // tests assert (`0` stays `0`, and a tick cannot round to zero by accident).
    #[cfg(not(target_os = "none"))]
    let hz = 250u64;
    ticks * 100 / hz
}

/// `/proc/<pid>/stat`'s field 39, on the machine: the core the task last
/// entered on. A task
/// that has never run reports 0, the processor a caller on the boot core sees.
#[cfg(target_os = "none")]
fn processor_field(last: u32) -> usize {
    if last == u32::MAX {
        0
    } else {
        (last as usize) % crate::percpu::MAX_CPUS
    }
}

/// Field 39: the machine's snapshot carries the core the task last entered
/// on; the host's `Process` has no scheduler behind it and answers the boot
/// core, which is where every host test runs anyway.
fn processor_of(task: &Process) -> usize {
    #[cfg(target_os = "none")]
    {
        processor_field(task.last_core)
    }
    #[cfg(not(target_os = "none"))]
    {
        let _ = task;
        0
    }
}

fn stat_line(pid: usize, tid: usize, whole: bool) -> Option<String> {
    let task = task(tid)?;
    Some(stat_text(&stat_fields(&task, tid, whole), pid))
}

/// `stat`'s fifty-two fields, as the words they are printed as.
///
/// Split out from [`stat_line`] because the host cannot call that function at
/// all - it reads a task through the machine's snapshot, and there is no
/// `/proc` on the host to read - so every field this file got wrong was a field
/// no host test could reach. This function takes the record instead, which a
/// host test can make, and `stat_text` joins it: between them the whole
/// rendering is testable, and what stays untested is only the lookup.
fn stat_fields(task: &Process, tid: usize, whole: bool) -> [alloc::borrow::Cow<'_, str>; 52] {
    let (utime, stime, cutime, cstime) = cpu_fields(task, whole);
    let shown = if tid == task.pid { task.pid } else { tid };
    let shown = reader_number(shown);
    [
        Cow::Owned(alloc::format!("{}", shown)),
        Cow::Owned(alloc::format!("({})", task.comm)),
        Cow::Owned(alloc::format!("{}", task.state)),
        Cow::Owned(alloc::format!("{}", reader_number(task.ppid))),
        Cow::Owned(alloc::format!("{}", reader_number(task.pgid))),
        // session: the session this task is in, as its leader's number. This
        // used to print `pgid` on the reasoning that no `setsid` had ever been
        // served - which stopped being true long before this field was fixed,
        // and a session leader whose two numbers differ was answered wrong
        // (§6.129).
        Cow::Owned(alloc::format!("{}", reader_number(task.session))),
        // tty_nr: the controlling terminal's encoded device id, `0` when the
        // task has acquired none. The encoding is `abi::tty_nr`'s, not a
        // number this file may invent - measured, a `pts/1` that reads
        // `st_rdev=0x8801` has to appear as `34817` (§6.129).
        Cow::Owned(alloc::format!("{}", task.tty_nr)),
        // tpgid: the group the terminal would interrupt, in the reader's
        // numbers, or `-1` for a task with no terminal. It is the terminal's
        // answer, not this task's own group: two tasks on one line print the
        // same number and different `pgrp` (§6.129).
        Cow::Owned(match task.terminal_foreground {
            Some(group) => alloc::format!("{}", reader_number(group)),
            None => alloc::string::String::from("-1"),
        }),
        // The task-state bitmask, built in the leaf from facts `sched` already
        // keeps: forked-not-yet-execed, dead, died of a signal, that signal
        // dumped, and this kernel's randomized layout. Linux's word here is
        // real state and reads `0x400000` for a plain process, so a literal
        // `0` was wrong for every live task (§6.131).
        Cow::Owned(alloc::format!("{}", task.flags)), // flags
        // minflt: the group's own for `/proc/<pid>/stat`, this thread's for the
        // `task/<tid>/` spelling - `utime`'s split, for `utime`'s reason. A
        // single-threaded process reads the same number from both; only a
        // reader with a sibling can tell them apart (`statflags/r.c`).
        Cow::Owned(alloc::format!(
            "{}",
            if whole { task.minflt } else { task.minflt_own }
        )), // minflt
        Cow::Owned(alloc::format!("{}", task.cminflt)), // cminflt
        // majflt/cmajflt stay zero: a major fault is one the kernel answered by
        // reading the device, and `MappedObject::frame_at` answers only "the
        // frame is here". Splitting the two would be a guess, so the fields
        // wait for a signal that says which arm brought the page in - the
        // named gap §6.130 records. Linux's own `majflt` is zero on a machine
        // with no swap and a warm page cache, so no fixture could tell a
        // correct zero from this one either.
        Cow::Borrowed("0"), // majflt
        Cow::Borrowed("0"), // cmajflt
        // utime/stime: the group's CPU for `/proc/<pid>/stat`, this thread's
        // for the `task/<tid>/` spelling - and always the group's children in
        // cutime/cstime, because the child totals live in the group.
        Cow::Owned(alloc::format!("{utime}")),
        Cow::Owned(alloc::format!("{stime}")),
        Cow::Owned(alloc::format!("{cutime}")),
        Cow::Owned(alloc::format!("{cstime}")),
        // priority/nice: one number twice, the way Linux reports it - the
        // stored nice and its `20 + nice` encoding. Measured on a current host
        // (the n.c probe): nice 19 reads `39`/`19`.
        Cow::Owned(alloc::format!("{}", 20 + task.nice)),
        Cow::Owned(alloc::format!("{}", task.nice)),
        Cow::Owned(alloc::format!("{}", task.threads)),
        Cow::Borrowed("0"), // itrealvalue
        // starttime: when this task came into being, in `USER_HZ` ticks since
        // boot - the unit `sysconf(_SC_CLK_TCK)` names (100), not this kernel's
        // `TICK_HZ` (250). Measured on a current host
        // (the p.c probe, Linux 7.2.14): two children created a
        // second apart read `6343185` and `6343194`, and `ps` makes an age of it
        // by subtracting the field from the boot time it read elsewhere. Printing
        // `0` claimed every process started with the machine, which is the shape
        // `docs/notes/` §6.104 records.
        Cow::Owned(alloc::format!("{}", starttime_ticks(task))),
        // vsize: the pages the address space has *mapped*, in bytes. Not the
        // resident set - a mapping nobody has touched still holds addresses,
        // which is what this field is a claim about. Measured on a current
        // host (the p.c probe, Linux 7.2.14): mapping 4 MiB and
        // touching none of it moved `vsize` from `258048` to `4452352` while
        // the resident count stayed at 24 pages (`docs/notes/` §6.103).
        Cow::Owned(alloc::format!("{}", vsize_bytes(task))),
        Cow::Owned(alloc::format!("{}", task.rss_pages)), // rss
        // rsslim (field 25): the task's `RLIMIT_RSS` soft limit as Linux's bare
        // `u64` word. Measured (the q.c probe, Linux 7.2.14):
        // infinity reads `18446744073709551615`, a 4 MiB soft limit reads
        // `4194304`. The literal `0` this replaces claimed no process had ever
        // been given a resident-set ceiling, and a reader comparing field 25
        // to `getrlimit(RLIMIT_RSS)` saw a disagreement (`docs/notes/` §6.111).
        Cow::Owned(rsslim_word(task.rsslim)),
        // startcode, endcode and startstack: the three addresses of the
        // program image, recorded when it was loaded (§6.117). Linux's
        // `startcode` is the *lowest* executable segment's linked address and
        // `endcode` the *highest* one's end of file bytes - not of memory
        // bytes: a single `RWE` load with `FileSiz 0x640` and a 1 MiB `.bss`
        // reads `endcode - startcode = 0x640`
        // (the x.c probe). `startstack` is the `rsp` the
        // program was entered with, not the `[stack]` VMA's boundary and not
        // the current one (the start.S probe). A forked child
        // inherits all three (`inherit2.c`); an `exec` replaces them; a
        // zombie, having no address space, reads `0` for all three
        // (the z.c probe).
        Cow::Owned(address_word(task.image.start_code)),
        Cow::Owned(address_word(task.image.end_code)),
        Cow::Owned(address_word(task.image.start_stack)),
        // kstkesp and kstkeip stay literal zeros, which is Linux's own answer
        // on every architecture this kernel targets: they are `esp`/`eip`,
        // registers an x86_64 or aarch64 machine does not have, so Linux's
        // `do_task_stat` leaves both `0` there (the a.c probe
        // read them as `0` on a current host).
        Cow::Borrowed("0"),
        Cow::Borrowed("0"),
        // The four signal words: this task's pending and blocked sets, then
        // the group's two disposition sets. All four are `signal::Pending`
        // (a `u64`, signal n in bit n-1), which is the shape Linux prints -
        // measured, the p.c probe, `docs/notes/` §6.102.
        Cow::Owned(alloc::format!("{}", task.pending)), // signal
        Cow::Owned(alloc::format!("{}", task.blocked)), // blocked
        Cow::Owned(alloc::format!("{}", task.ignored)), // sigignore
        Cow::Owned(alloc::format!("{}", task.caught)),  // sigcatch
        // wchan: which wait the task last slept in, as a number the way
        // Linux's field is one (an address there). 0 is "never parked"; the
        // values name `sched::task::PARK_SITES`' entries, so a stuck task can
        // say which park holds it without a debugger.
        Cow::Owned(alloc::format!("{}", wchan_of(task.tid))),
        Cow::Borrowed("0"), // nswap
        Cow::Borrowed("0"), // cnswap
        // exit_signal: this task's own byte, and `-1` where it is a thread -
        // see `exit_signal_field` for the measurement and for why the report is
        // derived rather than read off the stored byte.
        Cow::Owned(alloc::format!(
            "{}",
            exit_signal_field(task.exit_signal, task.tid != task.pid)
        )),
        Cow::Owned(alloc::format!("{}", processor_of(task))), // processor
        Cow::Borrowed("0"),                                   // rt_priority
        Cow::Borrowed("0"),                                   // policy
        Cow::Borrowed("0"),                                   // delayacct_blkio_ticks
        Cow::Borrowed("0"),                                   // guest_time
        Cow::Borrowed("0"),                                   // cguest_time
        // Fields 45-51: where the image was loaded and where its entry block's
        // strings sit, all recorded at load. Linux writes them from
        // `fs/binfmt_elf.c`'s program-header walk once per `exec` and prints
        // them back unchanged - the a.c probe, where a
        // `malloc(1 MiB)` moves none of the seven. A zombie has no `mm` and
        // reads seven zeros (the z.c probe), which is what
        // `ImageBounds::default` already carries by the time it gets here.
        Cow::Owned(address_word(task.image.start_data)),
        Cow::Owned(address_word(task.image.end_data)),
        Cow::Owned(address_word(task.image.start_brk)),
        Cow::Owned(address_word(task.image.arg_start)),
        Cow::Owned(address_word(task.image.arg_end)),
        Cow::Owned(address_word(task.image.env_start)),
        Cow::Owned(address_word(task.image.env_end)),
        // exit_code (field 52): the encoded wait status of this task's death,
        // computed once by `retired_status` from the `Retired` record. A live
        // task has no record and reads `0`, which is also what Linux reads for
        // a leader whose group has not died yet. The `Cow::Owned` is the whole
        // fix: a borrowed `"0"` reported every zombie as exited cleanly (§6.112).
        Cow::Owned(exit_code_word(task.exit_code)),
    ]
}

/// Join [`stat_fields`] the way Linux's `do_task_stat` does: one space between
/// fields and one newline at the end. `pid` is unused on the `/proc/<pid>`
/// spelling because the file is already named for it; it is carried so the
/// thread spelling can ask for a tid that is not the process's own.
fn stat_text(fields: &[alloc::borrow::Cow<'_, str>; 52], pid: usize) -> String {
    let mut out = String::new();
    for (index, field) in fields.iter().enumerate() {
        if index > 0 {
            out.push(' ');
        }
        out.push_str(field);
    }
    out.push('\n');
    let _ = pid;
    out
}

/// `stat`'s field 23, `vsize`: the pages the address space has mapped, in the
/// bytes a reader subtracts. One function so the two files that report this
/// number report the same one.
fn vsize_bytes(task: &Process) -> usize {
    task.virtual_pages * 4096
}

/// `stat`'s `starttime` (field 22): the moment the task came into being, in the
/// `USER_HZ` ticks Linux counts it in.
///
/// `USER_HZ` is 100 - the number `sysconf(_SC_CLK_TCK)` reports and the one a
/// reader divides by - so the nanosecond record is truncated to centiseconds.
/// This is the same unit `vfs::procfs`'s `btime` and `ps`'s arithmetic meet in:
/// measured on a current host (the p.c probe, Linux 7.2.14), a
/// child created one second after another read a `starttime` one hundred ticks
/// larger, and the machine's own field put the reading process's age at
/// `0.090 s` against a `uptime` of `63431.94 s` (`docs/notes/` §6.104).
///
/// The truncation is Linux's: `nsec_to_clock_t` divides and keeps the floor, so
/// a task created `9_999_999` ns into a centisecond reads the same tick as one
/// created at its start.
fn starttime_ticks(task: &Process) -> u64 {
    task.start_nanos / (1_000_000_000 / 100)
}

/// The span the image's executable segments cover, in pages - the number both
/// `statm`'s fourth field and `status`'s `VmExe:` line are computed from.
///
/// Linux's `task_statm` and `task_mem` write the same expression and then
/// disagree about it in one place: `task_mem` clamps it to the executable
/// book (`text = min(text, exec_vm << PAGE_SHIFT)`), `task_statm` does not
/// (`*text = (PAGE_ALIGN(mm->end_code) - (mm->start_code & PAGE_MASK)) >>
/// PAGE_SHIFT`). Measured on one `mm` (the far.c probe, a
/// custom linker script putting two one-page `PT_LOAD`s at `0x400000` and
/// `0x900000`, Linux 7.2.14): `statm` reads `text` 1281 pages while the same
/// process's `VmExe:` reads `16 kB`. A kernel printing one number in both
/// places cannot answer either question - the clamp is the whole difference
/// between a span and a book's size.
fn text_span_pages(bounds: crate::mm::ImageBounds) -> usize {
    const PAGE: usize = 4096;
    let start = bounds.start_code & !(PAGE - 1);
    let end = bounds.end_code.div_ceil(PAGE) * PAGE;
    end.saturating_sub(start) / PAGE
}

/// The seven fields of `statm`, in the units and with the books Linux fills
/// them from.
///
/// `size`, `resident`, `text` and `data` come from `task_statm`
/// (`fs/proc/task_mmu.c`), and `lib` and `dt` are the two Linux prints as
/// literal zeros. `shared` is the resident set's file-backed and shared half:
/// Linux's third field is `MM_FILEPAGES + MM_SHMEMPAGES`, which on this kernel
/// is `rss_split`'s file + shmem pages. It used to print `0` under a named gap
/// (`docs/uapi/` Item 232); the split is now folded from the describing ranges
/// by [`rss_split`], and the generator fills `task.rss_split` before calling
/// here. Measured on Linux 7.2.14 (the s.c probe): at every
/// step `shared == (RssFile_kB + RssShmem_kB)/4` and `resident == VmRSS/4`
/// exactly, so the two files are two units over one resident set.
///
/// Three of these are **not** what `status` prints beside them, and the
/// difference is Linux's own, measured on one `mm` at one instant
/// (the d.c probe, Linux 7.2.14):
///
/// * `data` is `data_vm + stack_vm` - the stack's pages are inside this field
///   and outside `VmData:`. At rest the file reads `84` pages and equals
///   `VmData/4 + VmStk/4` exactly (`51 + 33`); a one-megabyte stack frame
///   moves it to `310` (`51 + 259`) while `VmData` does not move at all.
/// * `text` is the unclamped span, so it is the reader that can still answer
///   for an image whose executable segments are far apart (`far.c`: 1281
///   pages here, `16 kB` in `VmExe:`).
/// * `shared` counts file and shmem resident pages; `status`'s `RssFile:` /
///   `RssShmem:` print the same two numbers in kilobytes, and `RssAnon:` is
///   the remainder of `VmRSS`.
///
/// The residual the split does **not** reproduce: Linux moves a private file
/// page from `RssFile` to `RssAnon` when the process copy-on-writes it, a
/// per-page fact. This kernel has no page cache - a private file mapping's
/// `frame_at` always allocates a fresh private frame and copies the bytes - so
/// the split is a model over the describing ranges, not a per-page truth, and
/// such a page stays `RssFile` here (`docs/notes/` §6.147).
///
/// A zombie is seven zeros because `task_statm` is only reachable through an
/// `mm` and a zombie has none (the z.c probe: `0 0 0 0 0 0 0`).
fn statm_text(task: &Process) -> alloc::string::String {
    if task.state == 'Z' {
        return alloc::string::String::from("0 0 0 0 0 0 0\n");
    }
    let (_, stack_pages, data_pages) = task.books;
    let shared = task.rss_split.1 + task.rss_split.2;
    alloc::format!(
        "{} {} {} {} 0 {} 0\n",
        task.virtual_pages,
        task.rss_pages,
        shared,
        text_span_pages(task.image),
        data_pages + stack_pages
    )
}

/// `stat`'s field 25, `rsslim`: the task's `RLIMIT_RSS` soft limit, as the bare
/// `u64` word Linux prints. A literal `0` claimed no process had ever been
/// given a resident-set ceiling; the honest answer starts at the full twenty
/// digits of `u64::MAX` and moves with `setrlimit` (the q.c probe,
/// Linux 7.2.14: `18446744073709551615` -> `4194304` -> back). Kept as a pure
/// function of the row because `stat_line` reads `Process` through a machine
/// snapshot (`task()` is `None` on the host), so the rendering itself is the
/// part a host test can hold to a counterfactual.
fn rsslim_word(limit: u64) -> alloc::string::String {
    alloc::format!("{limit}")
}

/// `stat`'s fields 26-28: one absolute address of the program image as the
/// decimal word Linux prints.
///
/// Pure so the host can pin the rendering apart from the recording - the
/// numbers themselves come from the loader through
/// [`crate::mm::ImageBounds`], and what this owns is that a value is printed
/// in full. Linux prints these with `%lu` off the `mm`'s own fields, so a
/// 64-bit address has all its digits and a zero is `0`
/// (the report.c probe parses them back and compares against
/// `p_vaddr`).
fn address_word(address: usize) -> alloc::string::String {
    alloc::format!("{address}")
}

/// `stat`'s field 52, `exit_code`: the encoded `wait(2)` status of the task's
/// death, or `0` while it is live. The word itself comes from the leaf's
/// `crate::abi::wait_status` through the sched snapshot; this function only
/// renders it, so the host can hold the rendering to a counterfactual (the
/// same reason `rsslim_word` is a pure function). Measured on Linux 7.2.14
/// (the q.c probe): `exit(42)` reads `10752`, `SIGTERM` `15`,
/// `SIGKILL` `9`, a core-dumping `SIGSEGV` `139` - every one the same word
/// `waitpid` answers. A borrowed `"0"` failed all four (§6.112).
fn exit_code_word(status: i32) -> alloc::string::String {
    alloc::format!("{status}")
}

/// `/proc/<pid>/statm`: the same memory numbers as `stat`, in pages, as
/// seven fields - total, resident, shared, text, library, data, dirty.
///
/// Two of the seven are the kernel's to answer and are: `total` is the pages
/// the address space has mapped (the same number `stat`'s `vsize` prints in
/// bytes) and `resident` the pages that are present (the same number `stat`'s
/// `rss` prints). Measured on a current host (the p.c probe, Linux
/// 7.2.14): mapping 4 MiB and touching none of it moved `total` from `63` to
/// `1087` while `resident` stayed `24`, and touching it moved `resident` to
/// `1048` with `total` unchanged - the two questions a reader of this file
/// asks, which is why printing the resident count twice answered neither.
///
/// `shared` is the resident set's file-backed and shared half, folded by
/// [`rss_split`] from the describing ranges and filled into the snapshot here,
/// *outside* the task-table lock (the fold walks one `phys_for_virt` per
/// resident page). `library` is zero on Linux itself and `dirty` is still a
/// named gap - no dirty-page book exists - so those two print `0` the way a
/// machine with none of them would honestly report. `data` used to print the
/// resident count, which is not that question at all; a number that looked
/// plausible is worse here than an honest zero, because `ps_mem` and `smem`
/// fold these fields into a total (`docs/ROADMAP.md`, `docs/uapi/` Item 232).
/// A zombie keeps the seven zeros: its address space is gone, so no fold runs.
fn statm_line(pid: usize) -> Option<String> {
    let mut process = task(pid)?;
    if process.state != 'Z' {
        process.rss_split = rss_split(pid, process.rss_pages);
    }
    Some(statm_text(&process))
}

/// The column a mapping's name starts in, on Linux.
///
/// Measured, not recalled: over process images with 12- and 16-digit addresses
/// and with inodes of several widths, every named line of `/proc/self/maps` on
/// Linux 7.2.7 puts its first name byte at offset 73, and an unnamed line ends
/// after the single space that would have preceded one. That is `seq_pad`'s
/// fixed column, and it is what makes the file readable by `awk '{print $6}'`
/// whatever the address width.
const MAPS_NAME_COLUMN: usize = 73;

/// What a mapping's *caller* may do with it - the permission both files'
/// permission column and `smaps`' `VmFlags` `rd`/`wr`/`ex` words are about.
///
/// A VMA's `READ` bit is "this range is present", not "the caller may read it":
/// `mmap` and `mprotect` both record `READ` and add the `USER` bit only when the
/// caller asked for a non-empty protection (`syscall::linux::proc`'s two
/// conversions). `USER` is what makes a page reachable from ring 3 - it is the
/// first thing `Vma::permits` asks, and every mapping the loader, the stack
/// installer or an ordinary `mmap` makes sets it.
///
/// So the report is the grant, and the difference is one a reader acts on:
/// printed from the internal bit, a `PROT_NONE` reservation read `r--p` where
/// Linux prints `---p` (measured over a two-page reservation and a
/// `PROT_NONE`/`rw-p`/`PROT_NONE` span, the probe_maps_prot.c probe), and a
/// tool that decided it could read the range on that word would take the fault
/// Linux's own answer tells it not to try.
fn granted(prot: MapFlags) -> MapFlags {
    if prot.contains(MapFlags::USER) {
        prot & (MapFlags::READ | MapFlags::WRITE | MapFlags::EXEC)
    } else {
        MapFlags::empty()
    }
}

/// One line of `/proc/<pid>/maps`, with every field already resolved.
///
/// The fields are resolved *before* the formatting because the two halves
/// belong on different sides of the host boundary: this struct and
/// [`format_maps`] are the ABI, and they are compiled for the host so a unit
/// test can pin the exact bytes. Gathering them asks the scheduler and the
/// inode layer, which only exist on the machine.
pub struct MapLine {
    pub start: usize,
    pub end: usize,
    /// The permissions *granted* to the caller, as [`granted`] resolves them,
    /// which is what Linux's four permission characters name.
    pub prot: MapFlags,
    /// `MAP_SHARED`, which is the fourth permission character.
    pub shared: bool,
    /// Byte offset into the backing object.
    pub offset: u64,
    /// The st_dev pair to print. Both zero for a mapping with no file behind
    /// it, and for a file on this kernel - `stat` reports zero there too, so
    /// the two agree rather than disagreeing.
    pub dev: (u32, u32),
    pub inode: u64,
    /// What goes in the last column, or `None` for a blank one.
    pub name: Option<alloc::sync::Arc<str>>,
}

/// Render `/proc/<pid>/maps`: one line per mapping, in address order.
///
/// Linux's layout exactly - `start-end perms offset dev inode name` - because
/// the file is parsed rather than read: `pmap`, `lsof`-style tools and every
/// crash reporter split it on whitespace and index into it.
///
/// ```
/// use mpos::vfs::procfs::{MapLine, format_maps};
/// use mpos_vm::MapFlags;
///
/// let line = MapLine {
///     start: 0x55_5555_4000,
///     end: 0x55_5555_8000,
///     prot: MapFlags::READ | MapFlags::EXEC,
///     shared: false,
///     offset: 0x1000,
///     dev: (0x08, 0x01),
///     inode: 12345,
///     name: Some("/bin/sh".into()),
/// };
/// let text = format_maps(&[line]).expect("the machine can afford one record");
/// assert!(text.starts_with("5555554000-5555558000 r-xp 00001000 08:01 12345 "));
/// // The name column starts at a fixed offset, which is what a parser indexes.
/// assert_eq!(text.find("/bin/sh"), Some(73));
/// assert!(text.ends_with('\n'));
/// ```
pub fn format_maps(lines: &[MapLine]) -> VfsResult<String> {
    format_map_lines(lines.iter())
}

/// The body of [`format_maps`] and of every `smaps` record's header.
///
/// An iterator of borrows rather than a slice, so the file that *owns* its
/// records (`smaps`, whose field lines are rendered from the same records) does
/// not clone them to print their headers.
/// A procfs body under construction that asks the machine for room before it
/// grows.
///
/// This is the one appender for the files whose length is the number of the
/// calling process's mappings. Before each append it asks the machine for that
/// many bytes - `String::try_reserve`, which reports the frame allocator's
/// refusal rather than aborting - and a file whose body cannot be built answers
/// `ENOMEM` to its reader.
///
/// The `room` is the machine in production (`usize::MAX`: `try_reserve` is the
/// judge) and a budget in a host test, because a host test cannot make the
/// allocator refuse on purpose. Both say the same thing to this type - *this
/// much cannot be had* - which is what makes the refusal testable without
/// running a machine out of memory.
struct Body {
    text: String,
    room: usize,
}

impl Body {
    fn new() -> Self {
        Self {
            text: String::new(),
            room: usize::MAX,
        }
    }

    /// The shape a host test builds with a budget it can exceed.
    fn within(room: usize) -> Self {
        Self {
            text: String::new(),
            room,
        }
    }

    fn push(&mut self, more: &str) -> VfsResult<()> {
        if self.text.len().saturating_add(more.len()) > self.room {
            return Err(VfsError::NoMemory);
        }
        self.text
            .try_reserve(more.len())
            .map_err(|_| VfsError::NoMemory)?;
        self.text.push_str(more);
        Ok(())
    }

    fn finish(self) -> String {
        self.text
    }
}

/// A renderer writes its fields through `write_fmt` when the line carries
/// numbers; every piece still goes through [`Body::push`], so the refusal is
/// `ENOMEM` and the body never grows past what the machine can afford.
impl core::fmt::Write for Body {
    fn write_str(&mut self, more: &str) -> core::fmt::Result {
        self.push(more).map_err(|_| core::fmt::Error)
    }
}

/// The widest numeric prefix a `maps` record can carry, in bytes.
///
/// Two 16-digit addresses, four permission characters, a 16-digit offset, a
/// five-character device, a 20-digit inode and the spaces between them: 83.
/// The buffer is a little larger so a change in one column cannot silently
/// overflow into a wrong line.
const PREFIX_MAX: usize = 96;

/// The numeric columns of one `maps` record, laid out into a stack buffer.
///
/// No allocation, so a line costs the body's growth and nothing else. The
/// previous shape built this in a `format!` with a `collect::<String>()` for the
/// permission word beside it: two temporaries per line, which on a
/// twenty-thousand-mapping file is forty thousand allocations that can each end
/// the machine (`docs/notes/` §8.0.5).
struct Prefix {
    bytes: [u8; PREFIX_MAX],
    len: usize,
}

impl core::fmt::Write for Prefix {
    fn write_str(&mut self, text: &str) -> core::fmt::Result {
        let end = self.len + text.len();
        if end > self.bytes.len() {
            return Err(core::fmt::Error);
        }
        self.bytes[self.len..end].copy_from_slice(text.as_bytes());
        self.len = end;
        Ok(())
    }
}

/// One record's numeric columns, padded to the name column when it has a name.
///
/// An unnamed mapping is the prefix and the space that would have preceded a
/// name - *not* a line padded out to the name column with nothing in it, which
/// is what Linux prints and what a reader splitting on whitespace can tell apart
/// from a name of spaces.
fn write_map_prefix(line: &MapLine, prefix: &mut Prefix) {
    let perms = [
        if line.prot.contains(MapFlags::READ) {
            b'r'
        } else {
            b'-'
        },
        if line.prot.contains(MapFlags::WRITE) {
            b'w'
        } else {
            b'-'
        },
        if line.prot.contains(MapFlags::EXEC) {
            b'x'
        } else {
            b'-'
        },
        if line.shared { b's' } else { b'p' },
    ];
    let word = core::str::from_utf8(&perms).expect("the permission word is ascii");
    prefix.len = 0;
    // `%08lx` with a 64-bit value: eight digits at least, and every digit a
    // full-width address needs - which is why a line's address field is 12 or 16
    // characters long rather than fixed.
    core::fmt::write(
        prefix,
        format_args!(
            "{:08x}-{:08x} {} {:08x} {:02x}:{:02x} {} ",
            line.start, line.end, word, line.offset, line.dev.0, line.dev.1, line.inode
        ),
    )
    .expect("the numeric columns of a maps record fit in the stack buffer");
    if line.name.is_some() {
        while prefix.len < MAPS_NAME_COLUMN {
            prefix.bytes[prefix.len] = b' ';
            prefix.len += 1;
        }
    }
}

/// Render one `maps` record into `out`, asking for room first.
fn write_map_line(line: &MapLine, out: &mut Body) -> VfsResult<()> {
    let mut prefix = Prefix {
        bytes: [0; PREFIX_MAX],
        len: 0,
    };
    write_map_prefix(line, &mut prefix);
    let columns = core::str::from_utf8(&prefix.bytes[..prefix.len]).expect("ascii columns");
    out.push(columns)?;
    if let Some(name) = &line.name {
        out.push(name)?;
    }
    out.push("\n")
}

/// The body of [`format_maps`]: one line per mapping, in address order.
fn format_map_lines<'a>(lines: impl Iterator<Item = &'a MapLine>) -> VfsResult<String> {
    format_map_lines_within(lines, usize::MAX)
}

/// [`format_map_lines`] with the body's room named, so a host test can hand it a
/// budget the machine would have refused.
fn format_map_lines_within<'a>(
    lines: impl Iterator<Item = &'a MapLine>,
    room: usize,
) -> VfsResult<String> {
    let mut out = Body::within(room);
    for line in lines {
        write_map_line(line, &mut out)?;
    }
    Ok(out.finish())
}

/// One record of `/proc/<pid>/smaps`: the [`MapLine`] both files' headers are,
/// plus the two facts only this file's field lines need.
///
/// The fields are resolved before the formatting for the reason `MapLine`'s
/// are: [`format_smaps`] is the ABI and is compiled for the host, while
/// gathering them asks the page tables, which only exist on the machine.
pub struct SmapsLine {
    pub map: MapLine,
    /// Resident pages of the range, counted from the page tables - the same
    /// fact `mincore` reads, per mapping instead of per caller's buffer.
    pub rss_pages: usize,
    /// Whether the pages belong to this address space alone: true for a range
    /// with no object behind it (an anonymous VMA, or a file the kernel read
    /// in), false for one whose pages a `memfd`/dma-buf/device owns and this
    /// mapping only aliases.
    ///
    /// This is Linux's `Anonymous` question - "is the page's content held
    /// anywhere but here" - and it is answered by the mapping's *kind* rather
    /// than by a count, because this kernel keeps no mapcount. Measured on a
    /// current host: a shared anonymous mapping and a `memfd`'s are both 0 kB
    /// anonymous (their page belongs to the object), a forked private anon page
    /// is 4 kB (`probe_smaps_shapes.c`).
    pub anonymous: bool,
    /// Whether `mlock` has pinned this range - Linux's `VM_LOCKED`, which
    /// `Locked:` reports as the range's own size in kilobytes.
    ///
    /// It is a per-mapping *bit*, not a residency figure: measured
    /// (the onf.c probe), 8 pages locked with `mlock2(...,
    /// MLOCK_ONFAULT)` read `Locked: 32 kB` before a single one is touched.
    pub locked: bool,
}

/// Render `/proc/<pid>/smaps`: for each mapping, the `maps` line, then Linux's
/// field lines.
///
/// The field set, its order and its layout are Linux's `show_smap` exactly -
/// twenty-four `label: value` lines and a `VmFlags` word list, in the order
/// measured on a current host (`docs/notes/probes/probe_smaps.c`), with every value
/// right-aligned so that it ends in column 24 whatever its width. A parser that
/// reads this file as a map (one `name -> value` per record) is the whole
/// reason the layout is not this kernel's own.
///
/// What is not Linux's, and is named in `docs/uapi/` §5.2 with the measurement
/// beside it, is where three of the accounting numbers come from. This kernel
/// keeps no mapcount, no dirty bit and no page cache, so Linux's four
/// shared/private buckets and its proportional set size are not derivable; the
/// rule this file applies instead is one sentence - **every resident page is
/// this mapping's own, and it is dirty** - which makes `Pss`, `Pss_Dirty` and
/// `Private_Dirty` all `Rss`, and `Shared_*`/`Private_Clean` zero. It is the
/// only rule this kernel's model can state: a page becomes resident because
/// this address space faulted it in (`mm`'s demand paging), a private frame is
/// nobody else's until a `fork` shares it, and whether anything wrote a file
/// copy is not recorded anywhere.
///
/// The remaining lines are zero because the thing behind them does not exist
/// here: no KSM, no huge pages, no soft-dirty tracking's `THPeligible` page, no
/// pkeys and no swap. `Locked:` is real: it is the range's size when `mlock`
/// has pinned it, which is a bit on the mapping rather than a residency
/// figure (the onf.c probe).
///
/// ```
/// use mpos::vfs::procfs::{MapLine, SmapsLine, format_smaps};
/// use mpos_vm::MapFlags;
///
/// let line = SmapsLine {
///     map: MapLine {
///         start: 0x7f_0000_0000,
///         end: 0x7f_0000_4000,
///         prot: MapFlags::READ | MapFlags::WRITE,
///         shared: false,
///         offset: 0,
///         dev: (0, 0),
///         inode: 0,
///         name: None,
///     },
///     rss_pages: 1,
///     anonymous: true,
///     locked: false,
/// };
/// let text = format_smaps(&[line]).expect("the machine can afford one record");
/// assert!(text.starts_with("7f00000000-7f00004000 rw-p 00000000 00:00 0 \nSize:"));
/// assert!(text.contains("\nSize:                 16 kB\n"));
/// assert!(text.contains("\nRss:                   4 kB\n"));
/// assert!(text.contains("\nPrivate_Dirty:         4 kB\n"));
/// assert!(text.contains("\nAnonymous:             4 kB\n"));
/// assert!(text.ends_with("VmFlags: rd wr mr mw me \n"));
/// ```
pub fn format_smaps(lines: &[SmapsLine]) -> VfsResult<String> {
    let mut out = Body::new();
    for line in lines {
        write_map_line(&line.map, &mut out)?;
        let rss_kb = line.rss_pages as u64 * PAGE_KB;
        // The range's length in kilobytes, the way Linux's `show_smap` computes
        // it - `(vm_end - vm_start) / 1024`, not a page count times the frame
        // size, because a range need not be a whole number of frames.
        let size_kb = (line.map.end - line.map.start) as u64 / 1024;
        smaps_kb(&mut out, "Size:", size_kb)?;
        smaps_kb(&mut out, "KernelPageSize:", PAGE_KB)?;
        smaps_kb(&mut out, "MMUPageSize:", PAGE_KB)?;
        smaps_kb(&mut out, "Rss:", rss_kb)?;
        smaps_kb(&mut out, "Pss:", rss_kb)?;
        smaps_kb(&mut out, "Pss_Dirty:", rss_kb)?;
        smaps_kb(&mut out, "Shared_Clean:", 0)?;
        smaps_kb(&mut out, "Shared_Dirty:", 0)?;
        smaps_kb(&mut out, "Private_Clean:", 0)?;
        smaps_kb(&mut out, "Private_Dirty:", rss_kb)?;
        smaps_kb(&mut out, "Referenced:", rss_kb)?;
        smaps_kb(
            &mut out,
            "Anonymous:",
            if line.anonymous { rss_kb } else { 0 },
        )?;
        for absent in [
            "KSM:",
            "LazyFree:",
            "AnonHugePages:",
            "ShmemPmdMapped:",
            "FilePmdMapped:",
            "Shared_Hugetlb:",
            "Private_Hugetlb:",
            "Swap:",
            "SwapPss:",
        ] {
            smaps_kb(&mut out, absent, 0)?;
        }
        // `Locked:` is the range's size, not its resident set: `mlock` pins the
        // whole mapping whether or not a page of it has been faulted in.
        smaps_kb(&mut out, "Locked:", if line.locked { size_kb } else { 0 })?;
        // These two are numbers rather than "kB" counts - `THPeligible` a flag
        // and `ProtectionKey` a pkey - and Linux prints them without a unit.
        smaps_number(&mut out, "THPeligible:", 0)?;
        smaps_number(&mut out, "ProtectionKey:", 0)?;
        // Linux writes the label, a space, and then every word *followed* by a
        // space - so the line ends in one ("VmFlags: rd mr mw me \n"), which is
        // the shape a reader splitting on spaces sees.
        out.push("VmFlags: ")?;
        for word in vma_flags(&line.map) {
            out.push(word)?;
            out.push(" ")?;
        }
        out.push("\n")?;
    }
    Ok(out.finish())
}

/// The frame size in kilobytes, for the three lines that report it.
///
/// Both machines' frames are 4096 bytes (`mpos_vm`'s `PAGE_SIZE`, which is the
/// one definition), and the renderer is compiled for the host as well as for
/// the machine, so the number comes from that leaf crate rather than from the
/// port.
const PAGE_KB: u64 = (crate::mm::pframe::PAGE_SIZE / 1024) as u64;

/// One `label: value kB` line, laid out the way Linux's `seq_printf` lays it
/// out: the label padded to sixteen columns and the number ending in column 24.
///
/// Measured rather than assumed (`probe_smaps.c`): `Size:` prints `8` and
/// `136` with both ending in the same column, which is what makes the file
/// readable by a fixed-column reader.
fn smaps_kb(out: &mut Body, label: &str, kb: u64) -> VfsResult<()> {
    out.push(&alloc::format!("{label:<16}{kb:>8} kB\n"))
}

/// The same layout for the two lines Linux prints a bare number on.
fn smaps_number(out: &mut Body, label: &str, value: u64) -> VfsResult<()> {
    out.push(&alloc::format!("{label:<16}{value:>8}\n"))
}

/// The `VmFlags` words this kernel can stand behind, in Linux's order.
///
/// Linux's vocabulary is its `vm_flags` bitset's, and most of it describes
/// features this kernel does not have (huge pages, soft-dirty, pkeys, mlock,
/// accounting, write-notify). What is printed here is the subset whose
/// condition this kernel really meets, each with its reason:
///
/// * `rd`/`wr`/`ex` are the mapping's *protection* as the caller was granted it
///   (`granted` resolves the VMA's "present" bit into the grant), which is the
///   permission Linux's `VM_READ`/`VM_WRITE`/`VM_EXEC` also describe;
/// * `sh` is `MAP_SHARED`, which is the same bit `/proc/<pid>/maps` prints as
///   the fourth permission character;
/// * `mr`/`mw`/`me` are Linux's `VM_MAY*` - what the mapping *could* be given -
///   and they are unconditional here because `mprotect` asks no may-question:
///   any mapping this kernel has can be given any protection (measured against
///   this kernel's `VmaTable::set_prot`, which has no may-check to fail). A
///   `PROT_NONE` guard page therefore prints `mr mw me` exactly as Linux's does;
/// * `ms` is `VM_MAYSHARE`, which is the same sharing bit for the same reason
///   as `sh`: nothing here can turn a private mapping shared or the reverse.
///
/// The words that are *absent* are the named half of this file's divergence
/// (`docs/uapi/` §5.2): `sd` (soft-dirty) would claim a state nothing here
/// records, `ac` (accounted) an overcommit accounting that does not exist, and
/// `lo` (locked) a lock `mlock` does not take.
fn vma_flags(line: &MapLine) -> alloc::vec::Vec<&'static str> {
    let mut words = alloc::vec::Vec::new();
    if line.prot.contains(MapFlags::READ) {
        words.push("rd");
    }
    if line.prot.contains(MapFlags::WRITE) {
        words.push("wr");
    }
    if line.prot.contains(MapFlags::EXEC) {
        words.push("ex");
    }
    if line.shared {
        words.push("sh");
    }
    words.push("mr");
    words.push("mw");
    words.push("me");
    if line.shared {
        words.push("ms");
    }
    words
}

/// Render `/proc/<pid>/numa_maps`: one line per mapping - the policy, the name,
/// and the page counts per node.
///
/// Linux's line is `<start> <policy>[ file=<path>| heap| stack] anon=N dirty=N
/// mapped=N mapmax=N active=N N<node>=N kernelpagesize_kB=4`, and every one of
/// those was measured on a current host before this file was written
/// (`docs/notes/probes/probe_numamaps.c`, `probe_numamaps2.c`, Linux 7.2.11, one node).
/// What the measurement says, and what this kernel can stand behind:
///
/// * **the address is the start alone** - no `-end`, unlike a `maps` line - and
///   it is followed by the policy word, which is `default` for every mapping
///   here because `set_mempolicy`/`mbind` are not served and `default` is the
///   policy a task has when it never asked for one;
/// * **the name is `file=<path>` when a path is known, `heap` for the heap, and
///   nothing at all otherwise** - `[vdso]` and `[vvar_vclock]` print no name on
///   Linux either, measured; a space in the path is `\040` and a tab `\011`
///   (`seq_file_path`'s octal escape, measured with a path carrying both);
/// * **a range with no resident page prints the policy and the name and nothing
///   else** (measured: an untouched mapping, and a read-only anonymous one whose
///   read fault Linux satisfied with the shared zero page);
/// * **`anon=` and `dirty=` are the whole count** - every resident page here is
///   this mapping's own and dirty, which is the same rule `smaps` applies
///   (`format_smaps`) for the same reason: no mapcount, no dirty bit, no page
///   cache. Linux prints `anon=N` only for a range whose pages are anonymous and
///   `dirty=N` for any dirty ones, which is what this kernel's own two kinds map
///   onto;
/// * **`active=0`** - the count is the pages on Linux's active LRU list and this
///   kernel keeps no LRU, so the number it can state is zero, and Linux prints
///   the field whenever that count differs from the total, which is every range
///   that holds a page;
/// * **`N0=` is the node's count** and there is one node, so it is the resident
///   count; `kernelpagesize_kB` is the frame size, 4 kB on both machines.
///
/// Two of Linux's fields are **not** printed, and both are named rather than
/// guessed: `mapped=` (Linux prints it where its `anon`+`file` counts do not add
/// up to the total - a clean file-backed range - and this kernel cannot tell a
/// clean page from a written one) and `mapmax=` (the highest mapcount of any page
/// in the range, and there is no mapcount - the same fact `smaps`' `Pss` names).
/// Linux's `stack` word is absent too: this kernel names the heap and not the
/// stack, so the stack's range prints no name where Linux prints `stack`.
///
/// ```
/// use mpos::vfs::procfs::{MapLine, SmapsLine, format_numa_maps};
/// use mpos_vm::MapFlags;
///
/// let anon = SmapsLine {
///     map: MapLine {
///         start: 0x7f_0000_0000,
///         end: 0x7f_0000_4000,
///         prot: MapFlags::READ | MapFlags::WRITE,
///         shared: false,
///         offset: 0,
///         dev: (0, 0),
///         inode: 0,
///         name: None,
///     },
///     rss_pages: 2,
///     anonymous: true,
///     locked: false,
/// };
/// let untouched = SmapsLine {
///     map: MapLine {
///         start: 0x55_5555_4000,
///         end: 0x55_5555_8000,
///         prot: MapFlags::READ,
///         shared: false,
///         offset: 0,
///         dev: (0, 0),
///         inode: 7,
///         name: Some("/bin/sh".into()),
///     },
///     rss_pages: 0,
///     anonymous: false,
///     locked: false,
/// };
/// let text = format_numa_maps(&[anon, untouched])
///     .expect("the machine can afford two records");
/// assert_eq!(text.lines().next().unwrap(),
///            "7f00000000 default anon=2 dirty=2 active=0 N0=2 kernelpagesize_kB=4");
/// // A range with no resident page says the name and the policy, and no number.
/// assert_eq!(text.lines().nth(1).unwrap(), "5555554000 default file=/bin/sh");
/// ```
pub fn format_numa_maps(lines: &[SmapsLine]) -> VfsResult<String> {
    let mut out = Body::new();
    for line in lines {
        // `%08lx`: eight digits at least, and every digit the address needs.
        out.push(&alloc::format!("{:08x} default", line.map.start))?;
        match line.map.name.as_deref() {
            // The heap's spelling is a word of its own, not a path - measured.
            Some("[heap]") => out.push(" heap")?,
            Some(path) if path.starts_with('/') => {
                out.push(" file=")?;
                push_escaped_path(&mut out, path)?;
            }
            // A name that is not a path (`[vdso]`, `[vvar]`) is not printed at
            // all, which is what Linux prints for those too.
            _ => {}
        }
        let pages = line.rss_pages;
        if pages > 0 {
            if line.anonymous {
                out.push(&alloc::format!(" anon={pages}"))?;
            }
            out.push(&alloc::format!(" dirty={pages}"))?;
            out.push(" active=0")?;
            out.push(&alloc::format!(" N0={pages}"))?;
            out.push(" kernelpagesize_kB=4")?;
        }
        out.push("\n")?;
    }
    Ok(out.finish())
}

/// A path with the four characters `seq_file_path` escapes written as `\NNN`.
///
/// Measured rather than taken from the header: a path carrying a space comes
/// back `a\040b`, one carrying a tab `a\011b`, and a backslash is left alone.
fn push_escaped_path(out: &mut Body, path: &str) -> VfsResult<()> {
    for ch in path.chars() {
        match ch {
            ' ' => out.push("\\040")?,
            '\t' => out.push("\\011")?,
            '\n' => out.push("\\012")?,
            other => {
                let mut one = [0u8; 4];
                out.push(other.encode_utf8(&mut one))?;
            }
        }
    }
    Ok(())
}

/// Render `/proc/<pid>/smaps_rollup`: one record for the whole address space.
///
/// The same accounting `smaps` prints, summed, under a header that is the
/// *bounds* of the space rather than one mapping's - `<first start>-<last end>
/// ---p 00000000 00:00 0` and then `[rollup]` in the name column, at the same
/// column a `maps` line names its mapping (73, measured). It exists because
/// `smaps` costs a walk of every mapping and a reader that only wants the total
/// Android's low-memory killer, a compositor asking what its clients hold -
/// was reading the whole file to add it up.
///
/// Its field list is `smaps`' with three taken out and three put in (measured on
/// a current host, `docs/notes/probes/probe_rollup.c`): out go the three that belong to
/// one mapping (`Size`, `KernelPageSize`, `MMUPageSize`) and the three that are
/// per-mapping flags (`THPeligible`, `ProtectionKey`, `VmFlags`); in come
/// `Pss_Anon`, `Pss_File` and `Pss_Shmem`, the split of the proportional set
/// size. Twenty-two lines, in Linux's order, in `smaps`' layout.
///
/// The numbers are the sums of the same numbers `smaps` prints, and they are
/// therefore this kernel's own answers to the same three questions
/// (`format_smaps` carries the measurement): `Pss` and `Pss_Dirty` are `Rss`,
/// the four shared/private buckets collapse into `Private_Dirty`, and
/// `Referenced` is `Rss`. Of the three that `smaps` has no room for, `Pss_Anon`
/// is the sum over the ranges that are anonymous and `Pss_File` the sum over the
/// rest - which is the one split this kernel *can* make, since it is the
/// question `Anonymous` already answers - and `Pss_Shmem` is **zero**, because a
/// `memfd`'s pages are an object's here and Linux's shmem/file distinction is a
/// distinction about its page cache. That is named rather than approximated.
///
/// ```
/// use mpos::vfs::procfs::{MapLine, SmapsLine, format_smaps_rollup};
/// use mpos_vm::MapFlags;
///
/// let line = |start: usize, end: usize, pages: usize, anonymous: bool| SmapsLine {
///     map: MapLine {
///         start, end,
///         prot: MapFlags::READ | MapFlags::WRITE,
///         shared: false, offset: 0, dev: (0, 0), inode: 0, name: None,
///     },
///     rss_pages: pages,
///     anonymous,
///     locked: false,
/// };
/// let text = format_smaps_rollup(&[
///     line(0x1000, 0x2000, 1, true),
///     line(0x2000, 0x3000, 2, false),
/// ])
/// .expect("the machine can afford one record");
/// // The header is the bounds of the whole space, not one mapping's.
/// assert!(text.starts_with("00001000-00003000 ---p 00000000 00:00 0 "));
/// assert_eq!(text.find("[rollup]"), Some(73));
/// assert!(text.contains("\nRss:                  12 kB\n"));
/// assert!(text.contains("\nPss_Anon:              4 kB\n"));
/// assert!(text.contains("\nPss_File:              8 kB\n"));
/// // The three per-mapping lines are gone, and so are the three flags.
/// assert!(!text.contains("Size:"));
/// assert!(!text.contains("THPeligible:"));
/// assert!(!text.contains("VmFlags:"));
/// ```
pub fn format_smaps_rollup(lines: &[SmapsLine]) -> VfsResult<String> {
    let mut out = Body::new();
    // The header is the space's bounds: the first range's start and the last
    // one's end, which is what Linux prints (measured against `maps`' own first
    // and last line). An address space with no mapping at all has no bounds,
    // and Linux answers the empty string for one.
    if let (Some(first), Some(last)) = (lines.first(), lines.last()) {
        let header = MapLine {
            start: first.map.start,
            end: last.map.end,
            prot: MapFlags::empty(),
            shared: false,
            offset: 0,
            dev: (0, 0),
            inode: 0,
            name: Some(alloc::sync::Arc::from("[rollup]")),
        };
        write_map_line(&header, &mut out)?;
    }

    let mut rss_kb = 0u64;
    let mut anon_kb = 0u64;
    let mut file_kb = 0u64;
    for line in lines {
        let kb = line.rss_pages as u64 * PAGE_KB;
        rss_kb += kb;
        if line.anonymous {
            anon_kb += kb;
        } else {
            file_kb += kb;
        }
    }
    smaps_kb(&mut out, "Rss:", rss_kb)?;
    smaps_kb(&mut out, "Pss:", rss_kb)?;
    smaps_kb(&mut out, "Pss_Dirty:", rss_kb)?;
    smaps_kb(&mut out, "Pss_Anon:", anon_kb)?;
    smaps_kb(&mut out, "Pss_File:", file_kb)?;
    smaps_kb(&mut out, "Pss_Shmem:", 0)?;
    smaps_kb(&mut out, "Shared_Clean:", 0)?;
    smaps_kb(&mut out, "Shared_Dirty:", 0)?;
    smaps_kb(&mut out, "Private_Clean:", 0)?;
    smaps_kb(&mut out, "Private_Dirty:", rss_kb)?;
    smaps_kb(&mut out, "Referenced:", rss_kb)?;
    smaps_kb(&mut out, "Anonymous:", anon_kb)?;
    for absent in [
        "KSM:",
        "LazyFree:",
        "AnonHugePages:",
        "ShmemPmdMapped:",
        "FilePmdMapped:",
        "Shared_Hugetlb:",
        "Private_Hugetlb:",
        "Swap:",
        "SwapPss:",
        "Locked:",
    ] {
        smaps_kb(&mut out, absent, 0)?;
    }
    Ok(out.finish())
}

/// Every range of `pid`'s address space, as both `maps` and `smaps` report it.
///
/// Three sources, because the address space is recorded in three places: the
/// VMA table holds what `mmap`, `mprotect` and `brk` put there, the loader's
/// recorded ranges hold what `execve` and a private file mapping filled in
/// eagerly (neither leaves a VMA - see [`crate::mm::vma::MappedRange`]), and the
/// program break is what names the heap.
///
/// The residency a [`SmapsLine`] carries is left at zero here: `maps` does not
/// report it, and counting it is one page-table walk per mapped page, so the
/// caller that wants it asks for it.
///
/// What this cannot report, and does not pretend to: a mapping's `offset` and
/// `inode` when the pages are a *copy* of a file rather than the file's own
/// pages. This kernel reads such a file in rather than paging it, so there is
/// no object left to name - the mapping gets the file's name and zeroes for the
/// two columns, and `docs/notes/` §7.4 records the gap.
#[cfg(target_os = "none")]
fn mapping_lines(pid: usize) -> VfsResult<Vec<SmapsLine>> {
    let meta = crate::sched::map_facts_meta(pid).ok_or(VfsError::NoEntry)?;
    // A zombie's address space is gone, and every file that describes it reads
    // nothing rather than describing a memory the process no longer has:
    // measured, Linux's `maps` and `smaps` open a zombie successfully and read
    // 0 bytes (the z.c probe, Linux 7.2.14 - 512 while the child
    // lived, 0 once it exited), and `cmdline` the same. `maps` is not `ENOENT`
    // there: the process still exists, it is the memory that does not.
    if meta.exited {
        return Ok(Vec::new());
    }

    // `[heap]` is a reporting convention rather than a mapping's own name, so
    // it is applied here, by range: Linux prints it for the break's VMA, and
    // the break's VMA here is an ordinary anonymous one (see `sched::brk`).
    /// `[heap]` is a reporting convention rather than a mapping's own name, so
    /// it is applied here, by range: Linux prints it for the break's VMA, and
    /// the break's VMA here is an ordinary anonymous one (see `sched::brk`).
    fn heap_name_range(
        start: usize,
        end: usize,
        heap: Option<(usize, usize)>,
    ) -> Option<alloc::sync::Arc<str>> {
        let (low, high) = heap?;
        (start >= low && end <= high).then(|| alloc::sync::Arc::from("[heap]"))
    }

    let mut lines: Vec<SmapsLine> = Vec::new();
    // The table's length is the process's mapping count, which the process
    // steers: 20 000 kept-apart mappings make a body near 1.4 MB, and a heap
    // whose next doubling step is 2.4 MB cannot serve it (measured,
    // `docs/notes/` §8.0.6, the squeeze.c probe). Asking for
    // the whole count up front turns that into one refusal the reader can act
    // on, instead of a `Vec` that doubles until the allocator ends the machine.
    // The table is copied field by field under its own lock and formatted
    // here, after that lock is gone: the questions a file mapping's object has
    // to answer (`identity`, `name_is_gone`) reach the filesystem, and a
    // filesystem read parks on a block transfer (`docs/notes/` §10.5). Asking
    // them under the lock was a machine panic: "a task switch was asked for
    // inside a `with_table` closure" (§6.181), measured with a plain
    // `grep /proc/<pid>/maps`.
    let copied = crate::sched::vma_copy(pid).ok_or(VfsError::NoEntry)?;
    lines
        .try_reserve(copied.len() + meta.eager.len())
        .map_err(|_| VfsError::NoMemory)?;
    for vma in &copied {
        let (offset, dev, inode, shared) = match &vma.object {
            None => (0, (0, 0), 0, false),
            Some(object) => {
                let (dev, inode) = object.identity();
                (vma.offset, dev, inode, vma.shared)
            }
        };
        let name = match &vma.name {
            Some(name) => {
                let gone = vma
                    .object
                    .as_ref()
                    .is_some_and(|object| object.name_is_gone());
                Some(if gone {
                    alloc::sync::Arc::from(alloc::format!("{name} (deleted)"))
                } else {
                    alloc::sync::Arc::clone(name)
                })
            }
            None => heap_name_range(vma.start, vma.end, meta.heap),
        };
        lines.push(SmapsLine {
            map: MapLine {
                start: vma.start,
                end: vma.end,
                prot: granted(vma.prot),
                shared,
                offset,
                dev,
                inode,
                name,
            },
            rss_pages: 0,
            anonymous: vma.object.is_none(),
            locked: vma.locked,
        });
    }
    for range in &meta.eager {
        lines.push(SmapsLine {
            map: MapLine {
                start: range.start,
                end: range.end,
                prot: granted(range.prot),
                // Eagerly-filled ranges are a private copy or an image: `private`,
                // which is what Linux prints for both.
                shared: false,
                // A private copy of a file still reports the file: these
                // columns say where the bytes came from, not whether the
                // kernel can page them back. A range with no file behind it -
                // the stack, an image's anonymous tail - keeps the zero
                // triple, which is what Linux prints for `[stack]` and for a
                // `bss` tail as well.
                offset: range.file.map_or(0, |file| file.offset),
                dev: range.file.map_or((0, 0), |file| file.dev),
                inode: range.file.map_or(0, |file| file.inode),
                name: range.name.as_deref().map(alloc::sync::Arc::from),
            },
            rss_pages: 0,
            // An eager range is a file's bytes read into this process's own
            // frames, with nothing of the file left behind: the pages are
            // nobody else's, which is the question `Anonymous` asks.
            anonymous: true,
            locked: range.locked,
        });
    }

    lines.sort_by_key(|line| (line.map.start, line.map.end));
    Ok(lines)
}

/// `/proc/<pid>/maps`: every range of the address space, one line each.
#[cfg(target_os = "none")]
fn maps_of(pid: usize) -> VfsResult<alloc::vec::Vec<u8>> {
    let lines = mapping_lines(pid)?;
    Ok(format_map_lines(lines.iter().map(|line| &line.map))?.into_bytes())
}

/// `/proc/<pid>/smaps`: the same records with per-mapping accounting.
///
/// `maps` with a field block under each line, which is Linux's file and the one
/// every memory-reporting tool reads (`smem`, `ps_mem`, and a compositor asking
/// how much of its client's buffer is resident). The header of each record is
/// the `maps` line byte for byte - measured on a current host over a process
/// whose mappings cover every shape (`probe_smaps_shapes.c`: 34 of 34 records
/// agreed) - so a reader may compare the two files.
///
/// The residency is counted page by page in `sched::resident_pages`, which is
/// the only way it can be counted here: this kernel's resident set *is* the page
/// tables.
/// The records with their residency counted - what the three files that are
/// `maps` plus accounting all read.
///
/// Counting is one page-table walk per mapped page, which is why `maps` does not
/// do it: `numa_maps` and the two `smaps` spellings are the only callers.
#[cfg(target_os = "none")]
fn resident_lines(pid: usize) -> VfsResult<Vec<SmapsLine>> {
    let mut lines = mapping_lines(pid)?;
    for line in lines.iter_mut() {
        line.rss_pages = crate::sched::resident_pages(pid, line.map.start, line.map.end);
    }
    Ok(lines)
}

#[cfg(target_os = "none")]
fn smaps_of(pid: usize) -> VfsResult<alloc::vec::Vec<u8>> {
    let lines = resident_lines(pid)?;
    Ok(format_smaps(&lines)?.into_bytes())
}

/// `/proc/<pid>/numa_maps`: the policy and the per-node counts, one line per
/// mapping. The counts are the same residency `smaps` reports; see
/// [`format_numa_maps`] for what is and is not Linux's.
#[cfg(target_os = "none")]
fn numa_maps_of(pid: usize) -> VfsResult<alloc::vec::Vec<u8>> {
    let lines = resident_lines(pid)?;
    Ok(format_numa_maps(&lines)?.into_bytes())
}

/// `/proc/<pid>/smaps_rollup`: one record for the whole address space, for the
/// reader that wants the total and not the walk. See [`format_smaps_rollup`].
#[cfg(target_os = "none")]
fn smaps_rollup_of(pid: usize) -> VfsResult<alloc::vec::Vec<u8>> {
    let lines = resident_lines(pid)?;
    Ok(format_smaps_rollup(&lines)?.into_bytes())
}

#[cfg(not(target_os = "none"))]
fn maps_of(_pid: usize) -> VfsResult<alloc::vec::Vec<u8>> {
    Err(VfsError::NoEntry)
}

#[cfg(not(target_os = "none"))]
fn smaps_of(_pid: usize) -> VfsResult<alloc::vec::Vec<u8>> {
    Err(VfsError::NoEntry)
}

#[cfg(not(target_os = "none"))]
fn numa_maps_of(_pid: usize) -> VfsResult<alloc::vec::Vec<u8>> {
    Err(VfsError::NoEntry)
}

#[cfg(not(target_os = "none"))]
fn smaps_rollup_of(_pid: usize) -> VfsResult<alloc::vec::Vec<u8>> {
    Err(VfsError::NoEntry)
}

/// `/proc/<pid>/cmdline`: the argument vector, NUL-separated, with a NUL
/// after the last one.
///
/// Empty - not absent - for a process that was started without one, which is
/// what Linux reports for a kernel thread and what makes `ps` fall back to the
/// name in brackets rather than print a blank command.
fn cmdline_of(pid: usize) -> Option<String> {
    let task = task(pid)?;
    // A dead task's command line is empty rather than stale: Linux reads 0
    // bytes from a zombie's `cmdline` while the open succeeds
    // (the z.c probe, Linux 7.2.14, 21 bytes while the child
    // lived and 0 once it exited), because the words it pointed at lived in
    // the address space `exit_mm` released.
    if task.state == 'Z' || task.state == 'X' {
        return Some(String::new());
    }
    let mut out = String::new();
    for arg in task.argv.iter() {
        out.push_str(arg);
        out.push('\0');
    }
    Some(out)
}

/// `/proc/<pid>/status`: the same facts `stat` carries, in the long form a
/// human or a `top` reads.
///
/// `slot` is the task the file is about, and the two id lines are the pair
/// Linux prints rather than one number twice: `Tgid` is the *group's* and
/// `Pid` is the *task's*, so a thread's own directory reports the tid where its
/// leader's reports the pid. Measured on a current host
/// (`docs/notes/probes/probe_tid_dir.c`, Linux 7.2.11) for a live thread of a live
/// group: `Tgid 16084 / Pid 16085 / NStgid 16084 / NSpid 16085 / NSpgid 16082 /
/// NSsid 16075`, with the `NS*` chains running the same way - `NStgid` the
/// leader's chain and `NSpid` the task's. `Name` is the task's own `comm`,
/// which a thread may have set for itself (`PR_SET_NAME`: the probe's thread
/// says `wdthread` where its leader says `probe_tid_dir`), and `Threads` is the
/// group's either way. A leader is the case where the two ids coincide, which
/// is why this was invisible through `/proc/<pid>` alone.
/// Render a signal mask the way `/proc/<pid>/status` prints it: sixteen
/// lowercase hex digits, zero padded, the bit for signal `n` at `n - 1`.
///
/// Measured on a current host (the t.c probe, Linux 7.2.14): with
/// `SIGUSR1` (10), `SIGINT` (2) and `SIGILL` (4) blocked the line read
/// `SigBlk:\t000000000000020a` - lowercase, padded, and `2`, `4` and `10`
/// where the bits of `1`, `3` and `9` sit. A host can test this without a
/// machine because it is text, not state.
fn mask_word(mask: u64) -> alloc::string::String {
    alloc::format!("{mask:016x}")
}

/// The `Umask:` word: four **octal** digits with a leading zero, which is what
/// Linux prints (`0022` for a shell's default, `0077` after `umask(077)` -
/// the p.c probe). Hex here would read as a plausible mask and be
/// the wrong number; decimal would be ambiguously short.
fn umask_word(umask: u32) -> alloc::string::String {
    alloc::format!("{:04o}", umask & 0o777)
}

/// The pid `/proc/<pid>/status`'s `TracerPid:` line names: the task that has
/// `slot` attached, in the *reader's* numbers (`reader_number`, the same door
/// `Pid:` goes through, so the two lines of one file cannot disagree), or `0`
/// when nobody is tracing it - which is Linux's answer too, and the answer a
/// file must give rather than being absent.
#[cfg(target_os = "none")]
fn tracer_number(slot: usize) -> usize {
    match crate::sched::tracer_of(crate::sched::TaskId(slot)) {
        Some(tracer) => reader_number(tracer.0),
        None => 0,
    }
}

/// The host's stand-in: there is no task table to ask, so nobody is traced.
#[cfg(not(target_os = "none"))]
fn tracer_number(_slot: usize) -> usize {
    0
}

/// The `Groups:` word: every gid followed by one space, which is Linux's own
/// rendering (the g.c probe: `953 966 992 998 1000 ` - note the
/// space after the last one) and empty for an identity with no supplementary
/// groups, which is the state a fresh root process is in.
fn groups_line(groups: &[u32]) -> alloc::string::String {
    let mut line = alloc::string::String::new();
    for gid in groups {
        use alloc::fmt::Write as _;
        let _ = write!(line, "{gid} ");
    }
    line
}

/// One page count as the kilobytes every `Vm*` line of `status` prints.
fn vm_kilobytes(pages: usize) -> usize {
    pages * 4096 / 1024
}

/// A `Vm*` count in Linux's `%8lu` field: right-aligned in eight characters,
/// so a zero reads `       0` and `6432` reads `    6432`. Measured with
/// `cat -A /proc/self/status` on Linux 7.2.14; the three `Rss*` lines use it
/// because their values are real counts now, not literal zeros.
fn vm_count(kb: usize) -> alloc::string::String {
    alloc::format!("{kb:>8}")
}

/// The four page counts `status`'s `Vm` lines are made from.
struct VmFacts {
    /// Right now: the address space (`VmSize`) and what is resident (`VmRSS`).
    virtual_pages: usize,
    rss_pages: usize,
    /// Ever: the largest address space (`VmPeak`) and the largest resident set
    /// (`VmHWM`). Both are recorded where their tables grow, so neither can be
    /// recomputed from the two current numbers.
    peak_pages: usize,
    hwm_frames: usize,
}

/// The four lines, in Linux's order and kilobytes. Each high-water mark is the
/// greater of its recorded peak and the current count: the record lives on the
/// mutation, while the current count can be momentarily ahead of it if a read
/// lands between a mapping being made and the record being taken.
///
/// This is the whole distinction §6.109 is about. `status_of` used to compute
/// all four from `rss_pages` alone, so a 4 MiB mapping nobody had touched moved
/// none of them and unmapping a touched one made the peaks "unhappen".
fn vm_lines(facts: VmFacts) -> (usize, usize, usize, usize) {
    let size_kb = vm_kilobytes(facts.virtual_pages);
    let peak_kb = vm_kilobytes(facts.peak_pages.max(facts.virtual_pages));
    let rss_kb = vm_kilobytes(facts.rss_pages);
    let hwm_kb = vm_kilobytes(facts.hwm_frames.max(facts.rss_pages));
    (peak_kb, size_kb, hwm_kb, rss_kb)
}

/// The resident set split into `(anonymous, file, shmem)` **pages**, folded
/// from the two tables that describe the address space.
///
/// The frames table holds physical frame numbers and nothing about what backs
/// a page, so a split cannot be read off it. What *can* answer is the pair of
/// describing structures `crate::sched::map_facts` snapshots: a `Vma` says
/// `VmaKind::Anon` or `VmaKind::Frames { object, .. }`, and the object says
/// `is_shmem()`; an eagerly-mapped `MappedRange` is a program image segment or
/// a `MAP_SHARED` file copy (file-backed), except the `[stack]` range, whose
/// pages are anonymous. Counting the *resident* pages of each such range (the
/// same [`crate::sched::resident_pages`] walk `smaps` pays for) gives file and
/// shmem; anonymous is the remainder.
///
/// Kept as a recount rather than a counter for the same reason `vm_books` is:
/// two tables describe one address space and a counter would need a mutation
/// at every `own`/`disown`/`replace` site. It runs **outside** the task-table
/// critical section - `status_of`/`statm_line` call it after `snapshot_of` -
/// and `resident_pages` re-enters `with_table` once per page so interrupts
/// stay on across a gigabyte-sized walk (AGENTS.md §3 rule 5).
///
/// Linux's three values sum to `VmRSS` exactly (the q.c probe),
/// so the fold *makes* that true by construction: `shared` is capped at
/// `rss_pages`, file is capped at `shared`, shmem is the rest of `shared`, and
/// anon is `rss_pages - shared`. One frame described by two ranges - a shared
/// mapping seen twice - therefore cannot make the three over-report.
///
/// The residual this cannot reproduce: Linux moves a private file page from
/// `RssFile` to `RssAnon` on a copy-on-write, page by page. This kernel has no
/// page cache (`FilePages::frame_at` always allocates a private frame and
/// copies the bytes), so the split is a model over ranges, not a per-page
/// truth; such a page stays `RssFile` here (`docs/notes/` §6.147).
fn rss_split(pid: usize, rss_pages: usize) -> (usize, usize, usize) {
    #[cfg(not(target_os = "none"))]
    {
        // The describing structures live behind `runtime`, which is a
        // bare-metal tree; a host build has no address space to walk. The
        // rendering pins set `rss_split` on `Process` directly.
        let _ = pid;
        (rss_pages, 0, 0)
    }
    #[cfg(target_os = "none")]
    {
        use crate::mm::vma::VmaKind;
        let Some(facts) = crate::sched::map_facts(pid) else {
            return (rss_pages, 0, 0);
        };
        let (mut file, mut shmem) = (0usize, 0usize);
        for vma in facts.vmas.iter() {
            match &vma.kind {
                // Anonymous, brk and stack VMAs: the remainder, not counted.
                VmaKind::Anon => {}
                VmaKind::Frames { object, .. } => {
                    let n = crate::sched::resident_pages(pid, vma.start, vma.end);
                    if object.is_shmem() {
                        shmem += n;
                    } else {
                        file += n;
                    }
                }
            }
        }
        for range in &facts.eager {
            // The `[stack]` eager range is anonymous, exactly the name
            // `vm_book` uses to recognise it. Program image segments and
            // MAP_SHARED file copies are file-backed.
            if range.name.as_deref() == Some("[stack]") {
                continue;
            }
            file += crate::sched::resident_pages(pid, range.start, range.end);
        }
        let shared = (file + shmem).min(rss_pages);
        let file = file.min(shared);
        let shmem = shared - file;
        (rss_pages - shared, file, shmem)
    }
}

/// How `status` splits the executable book into `VmExe` and `VmLib`: the
/// program's own text against every other executable mapping, in kilobytes.
///
/// The split is Linux's own, from `fs/proc/task_mmu.c`'s `task_mem`:
///
/// ```text
/// text = PAGE_ALIGN(mm->end_code) - (mm->start_code & PAGE_MASK);
/// text = min(text, mm->exec_vm << PAGE_SHIFT);
/// lib  = (mm->exec_vm << PAGE_SHIFT) - text;
/// ```
///
/// Read literally, that says `VmExe` is the height of the one interval that
/// *spans* the program's text - from the page its first executable segment
/// starts in to the page its last one ends in - and `VmLib` is whatever else
/// is executable. Not the sum of the executable segments' page counts, which
/// the measurements distinguish: two one-page executable segments 1 MiB apart
/// report `VmExe: 16 kB` (`exec_vm` is those two pages, but the span is 257
/// pages, so `min` clamps `text` to the whole book and `VmLib` is 0), while
/// the same two segments placed adjacently report `VmExe: 8 kB` and `VmLib:
/// 8 kB` (the  probe - the `two`/`twos` probes and the `A`/`B`/
/// `C`/`D` pairs).
///
/// The clamp is why the arithmetic is safe for an image whose segments are
/// scattered: `text` can be larger than the book it is carved out of, and
/// Linux lowers it to the book rather than reporting a negative `VmLib`.
fn text_and_lib_kb(bounds: crate::mm::ImageBounds, exec_pages: usize) -> (usize, usize) {
    const PAGE: usize = 4096;
    let exec_bytes = exec_pages * PAGE;
    if exec_bytes == 0 {
        return (0, 0);
    }
    // `PAGE_ALIGN(end_code) - (start_code & PAGE_MASK)`, the same span
    // `statm`'s fourth field prints, clamped here to the executable book
    // because this line divides one book between the image and its libraries.
    let text = (text_span_pages(bounds) * PAGE).min(exec_bytes);
    let lib = exec_bytes - text;
    (text / 1024, lib / 1024)
}

/// `FDSize:` is the descriptor table's high-water slot count rounded up to a
/// power of two, floored at one machine word's worth of bits (64).
///
/// Measured on Linux 7.2.14 (the formula.c probe, `boundary2.c`) by
/// holding `/proc/self/status` open on fd 3 and `dup`ing to each boundary: 64
/// slots still report 64, the 65th slot reports 128, the 129th 256, the 257th
/// 512 and the 513th 1024; a `dup2` to 1000 reports 1024. It is the same rule
/// `FdTable::select_clamp` already answers for `select`, and it never shrinks,
/// because `close` frees a slot without truncating the vector.
///
/// A constant `FDSize:\t64` is indistinguishable from the truth only while the
/// reader has opened fewer than 65 descriptors - the first `dup` past that is
/// the fact this line owes a caller.
fn fd_size(slots: usize) -> usize {
    slots.next_power_of_two().max(64)
}

/// `SigQ:`'s two numbers: the user's queued real-time records over the task's
/// own `RLIMIT_SIGPENDING` soft limit.
///
/// The numerator is **not** this task's queue: Linux's count is the user's,
/// shared across that user's tasks and signal numbers (`user_struct::sigpending`,
/// the sigq3.c probe - a child's two new records raised the parent's
/// `SigQ` too). The denominator is the task being read: lowering its own limit
/// moved `6/125239` to `6/3` while the six records stayed queued, so a numerator
/// above the denominator is a real answer, not an error to clamp
/// (the sigq.c probe). `status_of` used to print `0/64` - a numerator
/// that never moved and a denominator that was never this task's limit.
fn sigq_line(queued: u64, limit: u64) -> alloc::string::String {
    alloc::format!("{queued}/{limit}")
}

/// `status`'s block of `Vm*`/`Rss*` lines - or the empty string for a zombie.
///
/// Linux reaches `task_mem` only through an `mm` that still exists, so a
/// `state=Z` task's `status` has `State:` followed by `Threads:` and no mapping
/// line at all (the z.c probe, Linux 7.2.14). Printing
/// `VmSize: 0 kB` instead would answer a different question - "the address
/// space is empty" rather than "there is no address space".
///
/// Order and spacing are Linux's literally, tabs included: a reader that
/// greps `^VmSize:` or splits on `\t` is reading a format, and the whole job
/// of this file is to answer in that format. The unit is always kB, and the
/// lines whose count this kernel does not keep print `0` rather than an
/// estimate:
///
/// * `VmLck`/`VmPin` need a mlock/pin accounting `mlock` does not keep.
/// * `VmPTE` needs a page-table byte count; `VmSwap` needs swap.
///
/// The three `Rss*` lines used to be a named gap: `RssAnon` printed the whole
/// resident set and `RssFile`/`RssShmem` a literal `0`, because the frames
/// table records physical frame numbers and nothing about what backs a page.
/// They now read `task.rss_split` (anon/file/shmem **pages**), which
/// [`rss_split`] folds from the VMA and eager-range tables; `status_of` fills
/// that field before calling here. Linux's three sum to `VmRSS` exactly
/// (the q.c probe), so the fold makes anon the remainder and
/// caps file+shmem at the resident count - the one claim that cannot be wrong
/// is the sum. The residual is the per-page CoW move (a private file page
/// Linux sends from `RssFile` to `RssAnon` when written), which this kernel
/// cannot reproduce without a page cache; a mapping-based split is a model
/// over ranges, not a per-page truth (`docs/notes/` §6.147).
///
/// `rss_kb` stays a parameter because `VmRSS` and the split are two views of
/// one number; the three split values are read off `task` rather than passed,
/// so this function's argument count does not grow into clippy's ratchet.
#[allow(clippy::too_many_arguments)]
fn vm_block(
    task: &Process,
    peak_kb: usize,
    size_kb: usize,
    hwm_kb: usize,
    rss_kb: usize,
    exe_kb: usize,
    lib_kb: usize,
    data_kb: usize,
    stack_kb: usize,
    locked_kb: usize,
) -> alloc::string::String {
    if task.state == 'Z' {
        return alloc::string::String::new();
    }
    let anon_kb = vm_kilobytes(task.rss_split.0);
    let file_kb = vm_kilobytes(task.rss_split.1);
    let shmem_kb = vm_kilobytes(task.rss_split.2);
    // Linux prints these counts with `%8lu kB`, so a value's leading spaces
    // depend on its width. The literal-zero lines below keep the eight-space
    // zero (`       0`) that `cat -A` reads; the three split lines are built
    // by `vm_count` so a 4-digit value like `6432` reads `    6432`, not `6432`.
    let anon = vm_count(anon_kb);
    let file = vm_count(file_kb);
    let shmem = vm_count(shmem_kb);
    alloc::format!(
        "VmPeak:\t   {peak_kb} kB\n\
         VmSize:\t   {size_kb} kB\n\
         VmLck:\t   {locked_kb} kB\n\
         VmPin:\t       0 kB\n\
         VmHWM:\t   {hwm_kb} kB\n\
         VmRSS:\t   {rss_kb} kB\n\
         RssAnon:\t{anon} kB\n\
         RssFile:\t{file} kB\n\
         RssShmem:\t{shmem} kB\n\
         VmData:\t   {data_kb} kB\n\
         VmStk:\t   {stack_kb} kB\n\
         VmExe:\t   {exe_kb} kB\n\
         VmLib:\t   {lib_kb} kB\n\
         VmPTE:\t       0 kB\n\
         VmSwap:\t       0 kB\n\
         HugetlbPages:\t       0 kB\n"
    )
}

/// The two affinity lines `/proc/<pid>/status` prints, and the two NUMA ones.
///
/// Four lines that used to be the literals `1`/`0`, and the promise they make
/// is the same one `sched_getaffinity` keeps: a reader that asks which CPUs
/// this task may run on gets the mask the *scheduler* would use, not a
/// constant. `crashpad` and `nproc`-shaped readers take the list form and
/// size a thread pool from it; told `0` on a four-core machine they start one
/// worker, and told `1` in hex where the machine has four cores they count one
/// bit and agree - so a literal here is not a cosmetic divergence, it is the
/// machine reporting a smaller size than it has (measured 2026-12-04: `nproc`
/// said 1 on a four-core guest, and the same constant is why).
///
/// `Mems_allowed` stays `1`/`0`: this kernel has one NUMA node and no notion
/// of a second, so the node mask is a one-bit set and printing it from a
/// constant is the whole truth about it. What it must not do is print the
/// *CPU* mask there, which is what a shared helper would eventually do.
///
/// The mask is read for the task the file names, not for the caller: Linux's
/// `cpus_allowed` is per-task, and a task that called `sched_setaffinity`
/// reads its own narrow mask back here as surely as through the syscall.
#[cfg(target_os = "none")]
fn affinity_lines(slot: usize) -> (String, String) {
    let mask = crate::sched::affinity_of(crate::sched::TaskId(slot));
    let bits = crate::smp::cpu_mask_bits();
    (
        crate::smp::cpu_mask_hex(mask, bits),
        crate::smp::cpu_list(mask),
    )
}

/// A host build has no task table and no machine, so the two affinity lines
/// describe the fixture's own single-CPU world: one bit, spelled the way a
/// one-CPU machine spells it (`1`/`0`). The shape tests below check the
/// *rendering* of a mask, which is [`crate::smp::cpu_mask_hex`]'s job and is
/// pinned by its own unit tests; here the fixture has no mask to render.
#[cfg(not(target_os = "none"))]
fn affinity_lines(_slot: usize) -> (String, String) {
    (
        alloc::string::String::from("1"),
        alloc::string::String::from("0"),
    )
}

fn status_of(slot: usize) -> Option<String> {
    let mut task = task(slot)?;
    // The split walks one `phys_for_virt` per resident page, so it runs here,
    // after the snapshot, rather than inside `snapshot_of`'s table lock. A
    // zombie has released its address space; its `status` has no Vm block at
    // all and its `statm` is seven zeros, so no fold is due for it.
    if task.state != 'Z' {
        task.rss_split = rss_split(slot, task.rss_pages);
    }
    let leader = task.pid;
    // Four different facts, which one number used to pretend to be: the address
    // space (`VmSize`), its high water (`VmPeak`), what is present (`VmRSS`) and
    // the high water of that (`VmHWM`). Measured on Linux 7.2.14
    // (the u.c probe): a 4 MiB private anonymous mapping raises
    // `VmSize` and `VmPeak` to 4344 kB while `VmRSS` stays 88 kB; touching it
    // raises `VmRSS`/`VmHWM` to 4184 kB and leaves the sizes alone; unmapping it
    // drops `VmSize` back to 248 kB while `VmPeak` keeps 4344 kB.
    let (peak_kb, size_kb, hwm_kb, rss_kb) = vm_lines(VmFacts {
        virtual_pages: task.virtual_pages,
        rss_pages: task.rss_pages,
        peak_pages: task.peak_pages,
        hwm_frames: task.hwm_frames,
    });
    let fd_size_value = fd_size(task.fd_slots);
    let sig_q = sigq_line(task.sig_queued, task.sig_pending_limit);
    // `VmData`/`VmStk`/`VmExe`/`VmLib` are built from the three page books the
    // VMA and eager tables classify into (the  probe measured
    // each rule on Linux 7.2.14) and the one interval the image's text spans,
    // which splits the executable book. The `Rss*` lines are a *different*
    // question - what backs each resident page - and come from `rss_split`'s
    // recount above, not from these books.
    let (exec_pages, stack_pages, data_pages) = task.books;
    let (exe_kb, lib_kb) = text_and_lib_kb(task.image, exec_pages);
    let data_kb = vm_kilobytes(data_pages);
    let stack_kb = vm_kilobytes(stack_pages);
    // `VmLck` is the pinned-page count `RLIMIT_MEMLOCK` bounds, not a resident
    // set: measured (the acct.c probe), 8 locked pages of untouched
    // anonymous memory read `VmLck 32 kB` before anything is touched.
    let locked_kb = vm_kilobytes(task.locked_pages);
    // Linux prints no `Vm*` line at all for a zombie: the address space is
    // gone, and `task_mem` is only reached through an `mm` that still exists
    // (the z.c probe - a `state=Z` child's `/proc/<pid>/status`
    // has `State:` and `Threads:` and nothing between them). Printing
    // `VmSize: 0 kB` would be a different answer to the same question: "the
    // address space is empty" rather than "there is no address space".
    let vm = vm_block(
        &task, peak_kb, size_kb, hwm_kb, rss_kb, exe_kb, lib_kb, data_kb, stack_kb, locked_kb,
    );
    let state_name = match task.state {
        'R' => "running",
        'S' => "sleeping",
        'Z' => "zombie",
        _ => "unknown",
    };
    // The four ids Linux prints on each line: real, effective, saved, and the
    // filesystem one a file operation acts as.
    #[cfg(target_os = "none")]
    let (uid_line, gid_line) = match crate::sched::identity_of(crate::sched::TaskId(slot)) {
        Some(ids) => (
            alloc::format!("{}\t{}\t{}\t{}", ids.ruid, ids.euid, ids.suid, ids.fsuid),
            alloc::format!("{}\t{}\t{}\t{}", ids.rgid, ids.egid, ids.sgid, ids.fsgid),
        ),
        None => (alloc::string::String::new(), alloc::string::String::new()),
    };
    #[cfg(not(target_os = "none"))]
    let (uid_line, gid_line) = (alloc::string::String::new(), alloc::string::String::new());
    // `ShdPnd` is the group's pending set; this kernel keeps one per task and a
    // process-directed signal lands on the leader (§6.78b), so the leader's set
    // is what the shared word reports for every member.
    #[cfg(target_os = "none")]
    let leader_pending = crate::sched::snapshot(leader).map_or(task.pending, |s| s.pending);
    #[cfg(not(target_os = "none"))]
    let leader_pending = task.pending;
    // The mask this task may run on, and the one NUMA node it may allocate
    // from, in Linux's two spellings each (see [`affinity_lines`]).
    let (cpus_allowed, cpus_allowed_list) = affinity_lines(slot);
    Some(alloc::format!(
        "Name:\t{name}\n\
         Umask:\t{umask}\n\
         State:\t{state} ({state_name})\n\
         Tgid:\t{tgid}\n\
         Ngid:\t0\n\
         Pid:\t{pid}\n\
         PPid:\t{ppid}\n\
         TracerPid:\t{tracer_pid}\n\
         Uid:\t{uid_line}\n\
         Gid:\t{gid_line}\n\
         FDSize:\t{fd_size_value}\n\
         Groups:\t{groups}\n\
         NStgid:\t{nstgid}\n\
         NSpid:\t{nspid}\n\
         NSpgid:\t{nspgid}\n\
         NSsid:\t{nssid}\n\
         {vm_block}\
         CoreDumping:\t0\n\
         Threads:\t{threads}\n\
         SigQ:\t{sig_q}\n\
         SigPnd:\t{sig_pnd}\n\
         ShdPnd:\t{sig_shd_pnd}\n\
         SigBlk:\t{sig_blk}\n\
         SigIgn:\t{sig_ign}\n\
         SigCgt:\t{sig_cgt}\n\
         CapInh:\t{cap_inh}\n\
         CapPrm:\t{cap_prm}\n\
         CapEff:\t{cap_eff}\n\
         CapBnd:\t{cap_bnd}\n\
         CapAmb:\t{cap_amb}\n\
         NoNewPrivs:\t{no_new_privs}\n\
         Seccomp:\t{seccomp_mode}\n\
         Seccomp_filters:\t{seccomp_filters}\n\
         Cpus_allowed:\t{cpus_allowed}\n\
         Cpus_allowed_list:\t{cpus_allowed_list}\n\
         Mems_allowed:\t1\n\
         Mems_allowed_list:\t0\n\
         voluntary_ctxt_switches:\t{voluntary}\n\
         nonvoluntary_ctxt_switches:\t{nonvoluntary}\n",
        name = task.comm,
        uid_line = uid_line,
        gid_line = gid_line,
        state = task.state,
        tgid = reader_number(leader),
        pid = reader_number(slot),
        ppid = reader_number(task.ppid),
        // The `NS*` fields are the *chain* the task is known by rather than the
        // reader's one number: `4231` for a task of the machine's namespace, and
        // `4231\t1` for one a namespace in - Linux's leftmost entry is the
        // namespace the procfs was mounted in, and this procfs is the machine's.
        // `NStgid` chains the *group* and `NSpid` the task, exactly as the
        // reader's pair above does.
        nstgid = number_chain(leader),
        nspid = number_chain(slot),
        nspgid = number_chain(task.pgid),
        // The session's chain rather than a hard `0`: Linux carries the session
        // id in each namespace too, and a task in no session has the leader id 0,
        // whose chain is the one zero this prints.
        nssid = number_chain(task.session),
        threads = task.threads,
        // The four mask words and the two switch lines, off the same snapshot
        // `stat` renders its field 31-34 words from (§6.102) and off this
        // thread's own switch pair (§6.105, §6.106). Linux prints the masks as
        // sixteen lowercase hex digits, and splits the dispositions into two
        // words that never share a bit: `SigIgn` is what a task ignores and
        // `SigCgt` what it has a handler for.
        vm_block = vm,
        sig_pnd = mask_word(task.pending),
        sig_shd_pnd = mask_word(leader_pending),
        sig_blk = mask_word(task.blocked),
        sig_ign = mask_word(task.ignored),
        sig_cgt = mask_word(task.caught),
        voluntary = task.switches.0,
        nonvoluntary = task.switches.1,
        // `Umask:` is four **octal** digits, not hex and not decimal: Linux
        // prints `0022` for the shell's default and `0077` after `umask(077)`
        // (the p.c probe).
        umask = umask_word(task.umask),
        tracer_pid = tracer_number(slot),
        // The five capability words are sixteen lowercase hex digits, off the
        // credential model's own masks - the same words its `capable`/
        // `has_effective` questions read, so a task that dropped its identity
        // prints the sets it holds rather than a constant.
        //
        // `CapAmb` is the ambient set, which this kernel does not implement
        // (`PR_CAP_AMBIENT`'s raises are refused), so zero is the honest word
        // rather than a claimed one.
        groups = groups_line(&task.groups),
        cap_inh = mask_word(task.cap_inheritable),
        cap_prm = mask_word(task.cap_permitted),
        cap_eff = mask_word(task.cap_effective),
        cap_bnd = mask_word(task.cap_bounding),
        cap_amb = mask_word(0),
        no_new_privs = u8::from(task.no_new_privs),
        seccomp_mode = task.seccomp_mode,
        seccomp_filters = task.seccomp_filters,
        cpus_allowed = cpus_allowed,
        cpus_allowed_list = cpus_allowed_list,
    ))
}

/// `/proc/<pid>/task/<tid>/children`: the children **this task** forked, space
/// separated, as `pstree` reads it to walk the tree without scanning /proc.
///
/// The file belongs to the *thread* set, so it is reached through `task/` and
/// nowhere else: measured on a current host
/// (`docs/notes/probes/probe_children_owner.c`, Linux 7.2.11), `/proc/<pid>/children`
/// and `/proc/<tid>/children` are both `ENOENT` even for a task that has
/// children - `children` is one of the names Linux's `tid_base_stuff` carries
/// and `base_stuff` does not - which is why [`process_dir`] adds none, and why
/// the tid's own directory ([`process_dir`]'s set) has none either.
///
/// The text is Linux's exactly, byte for byte: `<pid> ` per child and
/// **nothing at all** for a task that has forked nobody. Measured in the same
/// run: two children answered `"42205 42206 "` - each id followed by a space -
/// one child `"42208 "`, and a childless task a **zero-byte** file rather than
/// a blank line.
fn children_of(slot: usize) -> Option<String> {
    // The gate is the *task's* own, the same clause its directory answers
    // ([`tid_has_a_directory`]) rather than the leader's `pid_exists`: a thread
    // that has exited takes its tid's directory with it (item 64), so its
    // `children` file has to leave with it too - and a zombie *process* keeps
    // both, which is the half `wait` reads a record out of.
    let this = task(slot)?;
    if !tid_has_a_directory(this.state, this.tid, this.pid) {
        return None;
    }
    let mut out = String::new();
    for id in child_ids(slot) {
        out.push_str(&alloc::format!("{} ", reader_number(id)));
    }
    Some(out)
}

/// `/proc/<pid>/limits`: the `RLIMIT_*` table `setrlimit` writes, rendered the
/// way Linux does - a header, then one named row per resource with the soft
/// and hard ceilings, `unlimited` for `RLIM_INFINITY`. `ulimit` reads it.
#[cfg(target_os = "none")]
fn limits_of_pid(pid: usize) -> Option<String> {
    let rl = crate::sched::rlimits_of(pid)?;
    let table: &[(&str, &str)] = &[
        ("Max cpu time", "seconds"),
        ("Max file size", "bytes"),
        ("Max data size", "bytes"),
        ("Max stack size", "bytes"),
        ("Max core file size", "bytes"),
        ("Max resident set", "bytes"),
        ("Max processes", "processes"),
        ("Max open files", "files"),
        ("Max locked memory", "bytes"),
        ("Max address space", "bytes"),
        ("Max file locks", "locks"),
        ("Max pending signals", "signals"),
        ("Max msgqueue size", "bytes"),
        ("Max nice priority", ""),
        ("Max realtime priority", ""),
        ("Max realtime timeout", "us"),
    ];
    let fmt = |v: u64| -> String {
        if v == u64::MAX {
            String::from("unlimited")
        } else {
            alloc::format!("{}", v)
        }
    };
    let mut out = String::from(
        "Limit                     Soft Limit           Hard Limit           Units     \n",
    );
    for (i, (name, unit)) in table.iter().enumerate() {
        let r = rl.get(i)?;
        out.push_str(&alloc::format!(
            "{:<26} {:<20} {:<20} {}\n",
            name,
            fmt(r.cur),
            fmt(r.max),
            unit
        ));
    }
    Some(out)
}

/// `/proc/<pid>/task/<tid>`: one thread's directory, and a *narrower* set than
/// the tid's own `/proc/<tid>` answers with.
///
/// The same files a process has, named for the thread, plus `children` - the
/// one name this set carries and the *process* set does not, which is Linux's
/// own split (`base_stuff` against `tid_base_stuff`) rather than a statement
/// about whose children they are. It is the *thread's* list, and its doc
/// carries the measurement: a child forked by a non-leader thread is listed
/// here and on the leader's file nowhere. Measured whole on a current host
/// (`docs/notes/probes/probe_tid_dir.c`, `docs/notes/probes/probe_children_owner.c`, Linux
/// 7.2.11): the `task/` spelling carries `children` where `/proc/<tid>` does
/// not, and the other way round lacks `autogroup`, `coredump_filter`,
/// `map_files`, `mountstats`, `task`, `timens_offsets`, `timers` and
/// `timerslack_ns`. Which is why the tid's own directory is not built here:
/// [`process_dir`] is that set.
fn thread_dir(pid: usize, tid: usize) -> Arc<dyn Inode> {
    // A thread's directory names a process too - `/proc/<pid>/task/<tid>` is
    // the same kind of name `/proc/<pid>` is - so it is a mirroring directory:
    // it keeps the task's ids whatever its dumpability, and refuses the
    // attribute doors the way a pid directory does.
    let node = ProcDir::mirroring();
    node.add(
        "stat",
        NodeKind::File,
        maybe_file(move || stat_line(pid, tid, false)),
    );
    node.add(
        "comm",
        NodeKind::File,
        maybe_file(move || Some(alloc::format!("{}\n", task(tid)?.comm))),
    );
    node.add(
        "cmdline",
        NodeKind::File,
        maybe_file(move || cmdline_of(tid)),
    );
    // Same file as the process's, under the thread's own name - a thread
    // shares its process's environment, and Linux answers it here too, with
    // the same `0400`.
    node.add(
        "environ",
        NodeKind::File,
        memory_file(move || environ_memory(tid)),
    );
    node.add("status", NodeKind::File, maybe_file(move || status_of(tid)));
    // The wait *this thread* is in, by the thread's own name - the one file
    // whose answer is per-thread rather than per-group. Measured
    // (the threaded.c probe, Linux 7.2.14): with a worker blocked
    // in a pipe read and the leader running, `/proc/<pid>/wchan` and
    // `/proc/<pid>/task/<leader>/wchan` both read `0` while
    // `/proc/<pid>/task/<worker>/wchan` reads `anon_pipe_read`.
    node.add("wchan", NodeKind::File, maybe_file(move || wchan_text(tid)));
    // The kernel stack's frames, at the thread's name too: Linux binds
    // `/proc/<pid>/task/<tid>/stack`, and it is the thread's own stack.
    node.add("stack", NodeKind::File, owner_file(move || stack_text(tid)));
    // The bytes and calls *this thread* moved - the per-thread spelling, where
    // `/proc/<pid>/io` is the group's. Measured (the shape.c probe,
    // Linux 7.2.14): a process whose worker had read 352402 bytes read
    // `rchar: 2026894` in its own file and `352402` here.
    node.add(
        "io",
        NodeKind::File,
        owner_file(move || io_body(tid, false)),
    );
    // The vector this thread was handed, under the thread's own name. Linux
    // answers it here with the same bytes as the process's: the vector lives
    // on the shared `mm`, so every thread of a group reads one copy
    // (the q.c probe).
    node.add(
        "auxv",
        NodeKind::File,
        memory_file(move || auxv_memory(tid)),
    );
    // The address space's own words, under the thread's name too: Linux binds
    // this file in a task directory as well as a process one, and both read the
    // group's `mm` (measured: `/proc/self/task/<tid>/pagemap` exists, `0400`,
    // `st_size` 0 - the same node, the p.c probe for the file's
    // own shape).
    #[cfg(target_os = "none")]
    node.add("pagemap", NodeKind::File, pagemap_file(tid));
    // `/proc/<pid>/mem`, the same address space as one writable byte stream:
    // Linux's sibling of `pagemap`, and the file a debugger actually trades
    // bytes through. Both of this task's names are one descriptor shape - the
    // group's `mm` - and the open's refusals are `pagemap`'s ladder with the
    // permission word first, measured on the host (the p.c probe).
    #[cfg(target_os = "none")]
    node.add("mem", NodeKind::File, process_mem_file(tid));
    node.add(
        "children",
        NodeKind::File,
        maybe_file(move || children_of(tid)),
    );
    // The process's control-group membership, the v2 rendering - one line,
    // `0::<path>`, because the hierarchy has no controllers to name. It is
    // the cgroup tree's answer, asked per task: a thread of a moved group
    // reports it here the same moment its leader does.
    node.add(
        "cgroup",
        NodeKind::File,
        maybe_file(move || crate::vfs::cgroupfs::cgroup_line(tid)),
    );
    // The descriptors are the process's, and Linux gives a thread directory
    // its own way to reach them (`/proc/<pid>/task/<tid>/fd`) - measured on a
    // current host, where a thread's `fd` directory answers `0500` and its
    // names are the group's descriptors (the p2.c probe). The
    // directory is the process's, asked for through the thread's name.
    node.add("fd", NodeKind::Dir, descriptor_dir(pid));
    // The descriptors' *state*, one file per number - Linux gives a thread
    // directory this spelling too, and it is the same set of descriptors the
    // `fd` beside it lists, asked for through the thread's name (`/proc/self/
    // task/<tid>/fdinfo/<n>` answered for a live thread, measured).
    node.add("fdinfo", NodeKind::Dir, fdinfo_dir(pid));
    // Likewise the namespaces: `/proc/<pid>/task/<tid>/ns` is `0511` and its
    // names are the namespaces the process is in.
    node.add(
        "ns",
        NodeKind::Dir,
        ProcDir::own(Some(Arc::new(Namespaces { pid })), 0o511, false),
    );

    // A thread sees the mounts of its process unless it unshared a namespace
    // itself, and it asks at its own name (`/proc/thread-self/mountinfo` is
    // where a threaded program looks). The subject is the **thread's** task,
    // which is Linux's per-task `nsproxy`; `mount_body_file` renders it.
    node.add("mounts", NodeKind::File, mount_body_file(tid, false));
    node.add("mountinfo", NodeKind::File, mount_body_file(tid, true));
    if let Some((ids, dumpable)) = inherited_ids(tid) {
        node.adopt_process(ids, dumpable);
    }
    node
}

/// The range Linux's **deprecated** `oom_adj` takes: -17 through 15, the old
/// fifteen-step scale `oom_score_adj` replaced.
///
/// The two ends are asymmetric on purpose and the asymmetry is the whole
/// compatibility story: `15` is "kill me first" and maps to `oom_score_adj`
/// `1000`, while `-17` is the *special* "never kill me" that maps to the floor
/// `-1000` rather than through the same multiplication (`-17 * 1000 / 15` would
/// be `-1133`, outside the modern scale). Measured on Linux 7.2.14
/// (the oomadj.c probe): `oom_adj` read `3` where
/// `oom_score_adj` read `200` (`200 * 15 / 1000`), a write of `15` moved the
/// modern word to `1000`, and a write of `-17` from an unprivileged process was
/// `EACCES` - the floor's own `CAP_SYS_RESOURCE` rule, which the modern file
/// applies too.
const OOM_ADJ_MIN: i32 = -17;
const OOM_ADJ_MAX: i32 = 15;

/// The `oom_score_adj` an `oom_adj` value means.
///
/// The scale change is a multiply-and-divide in the middle and a special case
/// at each end: `-17` is the disable sentinel (`OOM_SCORE_ADJ_MIN`) and every
/// other value is `adj * 1000 / 15` in integer arithmetic, which is why `15`
/// lands exactly on `1000` and `3` on `200`. Linux's own conversion is the same
/// two lines, and the round trip is exact only at the ends - `200` reads back as
/// `3`, not as whatever `200` came from.
fn oom_score_adj_from_adj(adj: i32) -> i32 {
    if adj == OOM_ADJ_MIN {
        OOM_SCORE_ADJ_MIN
    } else {
        adj * OOM_SCORE_ADJ_MAX / OOM_ADJ_MAX
    }
}

/// The `oom_adj` an `oom_score_adj` value reads back as: the inverse
/// conversion, with `-1000` reading as the `-17` sentinel it stands for.
fn oom_adj_from_score_adj(score: i32) -> i32 {
    if score == OOM_SCORE_ADJ_MIN {
        OOM_ADJ_MIN
    } else {
        score * OOM_ADJ_MAX / OOM_SCORE_ADJ_MAX
    }
}

/// The range Linux lets `oom_score_adj` take - `OOM_SCORE_ADJ_MIN` and
/// `OOM_SCORE_ADJ_MAX`, the two ends of the scale the OOM killer scores on.
const OOM_SCORE_ADJ_MIN: i32 = -1000;
const OOM_SCORE_ADJ_MAX: i32 = 1000;

/// `/proc/<pid>/oom_score_adj`: the score adjustment itself, with the floor
/// Linux's `oom_score_adj_write` keeps beside it.
///
/// Three answers a caller can tell apart, and each is Linux's: a value that is
/// not a number or is outside the scale is `EINVAL` - `kstrtoint` refuses both
/// and the man page says the range outright. A process that has gone is
/// `ENOENT`, which is why the read is a generator that can fail rather than a
/// string: a write that races an exit has to report the vanished file, not
/// quietly succeed. And going below the floor the process has already been
/// given needs `CAP_SYS_RESOURCE`; this kernel has no capability set, so uid 0
/// is the reading of it - the same rule every other DAC check here already
/// applies, and a non-root writer hears `EACCES`.
#[cfg(target_os = "none")]
fn oom_score_adj_ctl(pid: usize) -> Arc<dyn Inode> {
    Arc::new(ProcCtl {
        ino: next_ino(),
        owner: Inherited::new(),
        read: Box::new(move || {
            crate::sched::oom_score_adj_of(pid).map(|(value, _)| alloc::format!("{value}\n"))
        }),
        write: Box::new(move |text: &str| {
            let Ok(value) = text.parse::<i32>() else {
                return Err(VfsError::Invalid);
            };
            if !(OOM_SCORE_ADJ_MIN..=OOM_SCORE_ADJ_MAX).contains(&value) {
                return Err(VfsError::Invalid);
            }
            let Some((_, floor)) = crate::sched::oom_score_adj_of(pid) else {
                return Err(VfsError::NoEntry);
            };
            if value < floor && crate::sched::current_owner().0 != 0 {
                return Err(VfsError::Access);
            }
            if !crate::sched::set_oom_score_adj(pid, value) {
                return Err(VfsError::NoEntry);
            }
            Ok(())
        }),
    })
}

/// `/proc/<pid>/oom_adj`: the **deprecated** fifteen-step scale, a view of the
/// modern word and a write that converts.
///
/// It is not a second store. Linux keeps one `oom_score_adj` and renders this
/// file from it, and a process that writes this one moves that one - measured
/// on Linux 7.2.14 (the oomadj.c probe): `oom_score_adj` 200
/// reads here as `3` (`200 * 15 / 1000`), a write of `15` moved the modern word
/// to `1000`, and `write 200` to the modern file made this one read `3` again.
/// Keeping two stores would let them disagree the moment either is written, so
/// this file has no state of its own and [`oom_score_adj_from_adj`] /
/// [`oom_adj_from_score_adj`] are the whole of it.
///
/// Three refusals, each measured in the same run: a value outside `-17..=15` is
/// `EINVAL` (`16`, `-18` and `abc` all answered it), and a write that would take
/// the process below the floor it already has is `EACCES` for a caller without
/// the capability - which is `-17` from an unprivileged process, because the
/// sentinel is the floor. That authority rule is the modern file's, reused
/// rather than restated: it is one `oom_score_adj` either way.
#[cfg(target_os = "none")]
fn oom_adj_ctl(pid: usize) -> Arc<dyn Inode> {
    Arc::new(ProcCtl {
        ino: next_ino(),
        owner: Inherited::new(),
        read: Box::new(move || {
            crate::sched::oom_score_adj_of(pid)
                .map(|(score, _)| alloc::format!("{}\n", oom_adj_from_score_adj(score)))
        }),
        write: Box::new(move |text: &str| {
            let Ok(adj) = text.parse::<i32>() else {
                return Err(VfsError::Invalid);
            };
            if !(OOM_ADJ_MIN..=OOM_ADJ_MAX).contains(&adj) {
                return Err(VfsError::Invalid);
            }
            let score = oom_score_adj_from_adj(adj);
            let Some((_, floor)) = crate::sched::oom_score_adj_of(pid) else {
                return Err(VfsError::NoEntry);
            };
            if score < floor && crate::sched::current_owner().0 != 0 {
                return Err(VfsError::Access);
            }
            if !crate::sched::set_oom_score_adj(pid, score) {
                return Err(VfsError::NoEntry);
            }
            Ok(())
        }),
    })
}

/// Linux's OOM badness, as the scale `/proc/<pid>/oom_score` prints it: the
/// task's resident set as a proportion of the machine, in thousandths, plus its
/// `oom_score_adj`, clamped to `0..=1000`.
///
/// **This is a view, not a number this kernel can match byte for byte.** The
/// formula's two inputs are Linux's `get_mm_rss` and `totalram_pages +
/// total_swap_pages`, and neither is this kernel's: the numerator here is the
/// resident-page count `/proc/<pid>/statm` already prints (a frame count, with
/// no swap and no page-table term - this kernel has neither), and the
/// denominator is the frame total the page allocator manages, which is what
/// `/proc/meminfo` reports and not what a Linux host calls `totalram_pages`.
/// So the *absolute* score is this machine's own arithmetic, and the honest
/// claim is the shape of it, which the host measurement below confirms and the
/// pin tests as relations.
///
/// Measured on the host first (the m.c probe, Linux 7.2.14):
/// the body is a bare decimal plus one newline (`800\n`, no padding, width =
/// digits), the mode is `0444` and a write-open is `EACCES`, another process's
/// file is readable (pid 1 included), a reaped pid is `ENOENT`, a larger
/// `oom_score_adj` reads a larger score, and 256 MiB more resident moved it
/// `800 -> 804` at a fixed adjustment. The host's number is **not** this
/// formula and cannot be reproduced: at a fixed small RSS it read `800` at
/// `oom_score_adj` 200 and `1333` at `1000` (a step of two thirds of the
/// adjustment, and above the scale's top, where Linux clamps at 1000). A
/// fabricated `800` here would be worse than the relation, so the relation is
/// what is served and what is pinned.
fn oom_score_from(rss_pages: usize, total_pages: usize, adj: i32) -> i32 {
    // The proportion in thousandths is Linux's normalisation, and the
    // adjustment is added on the same scale afterwards. `u64` because a wide
    // resident set times a thousand does not fit a 32-bit word on a machine
    // whose frame total is a million pages.
    let proportion = if total_pages == 0 {
        0
    } else {
        (rss_pages as u64 * 1000 / total_pages as u64) as i64
    };
    (proportion + adj as i64).clamp(0, OOM_SCORE_ADJ_MAX as i64) as i32
}

/// The page-frame total `/proc/<pid>/oom_score` divides by - the same number
/// `/proc/meminfo` prints as `MemTotal`, from the allocator itself.
#[cfg(target_os = "none")]
fn total_pages() -> usize {
    crate::mm::frame_stats().total
}

/// `/proc/<pid>/oom_score`: the OOM killer's badness for this task, as a view
/// of the resident set and the one `oom_score_adj` word.
///
/// It is a [`maybe_file`] and therefore `0444` and read-only, which is Linux's
/// word and refusal (measured: `open(O_WRONLY)` answered `EACCES`). Nothing is
/// stored: the two inputs belong to the task, and a second copy of the score
/// would be a number that could disagree with the adjustment it was computed
/// from the moment either moved.
#[cfg(target_os = "none")]
fn oom_score_file(pid: usize) -> Arc<dyn Inode> {
    maybe_file(move || {
        let task = task(pid)?;
        let (adj, _) = crate::sched::oom_score_adj_of(pid)?;
        Some(alloc::format!(
            "{}\n",
            oom_score_from(task.rss_pages, total_pages(), adj)
        ))
    })
}

/// `/proc/<pid>/syscall`: the call a task is inside, or the word `running`.
///
/// The file `strace -p` and every "what is this process stuck in" tool reads,
/// and the one place a tasks's *current* syscall is visible from outside it:
/// `PTRACE_GET_SYSCALL_INFO` needs the caller to be the tracer and the tracee to
/// be stopped, while this door needs neither.
///
/// Measured whole on Linux 7.2.14 (the p.c probe), four shapes:
///
/// ```text
/// in a call     0 0x3 0x7ffe7e3c2360 0x1ff 0x0 0x0 0x0 0x7ffe7e3c2340 0x7ff78a911b0d
/// in ring 3     running
/// a zombie      -1 0x0 0x0
/// gone          ENOENT
/// ```
///
/// Three details the shapes carry. The number is **decimal** and the eight that
/// follow are **hex with a `0x` prefix** - the number, the six arguments, then
/// the user stack pointer and the instruction pointer, single-spaced. A task in
/// ring 3 answers the word `running`, and there is no newline-only case to
/// confuse it with. A dead task answers three fields, not nine: `-1` in the
/// number slot and zeros for the two registers, which is what a task with no
/// saved frame has to say.
///
/// The record it renders is [`crate::sched::syscall_frame_of`], captured at
/// dispatch entry and cleared when the dispatch returns - so a task parked
/// *inside* a handler keeps it, which is the case the file exists for.
///
/// `0400`: the mode is the word's own, and Linux runs `ptrace_may_access` before
/// it answers, which is why a process nobody may inspect is `EACCES` rather than
/// a line (the `describes_task` gate every ptrace-shaped proc file here uses).
#[cfg(target_os = "none")]
fn syscall_file(pid: usize, slot: usize) -> Arc<dyn Inode> {
    Arc::new(ProcFile {
        ino: next_ino(),
        owner: Inherited::new(),
        generate: Box::new(move || {
            let snapshot = task(slot)?;
            // A task that has exited answers Linux's three-field form: there is
            // no frame left to describe, and `-1` is the number no syscall has.
            if snapshot.state == 'Z' || snapshot.state == 'X' {
                return Some(alloc::string::String::from("-1 0x0 0x0\n").into_bytes());
            }
            match crate::sched::syscall_frame_of(pid) {
                Some(frame) => {
                    let mut out = alloc::format!("{}", frame.nr);
                    for arg in frame.args {
                        out.push_str(&alloc::format!(" {arg:#x}"));
                    }
                    out.push_str(&alloc::format!(" {:#x} {:#x}\n", frame.sp, frame.pc));
                    Some(out.into_bytes())
                }
                // In ring 3, and that is the whole answer - not an empty file
                // and not a number.
                None => Some(alloc::string::String::from("running\n").into_bytes()),
            }
        }),
        capture: None,
        mode: 0o400,
        size: 0,
        describes: Some(pid),
        large: None,
        rendered: RefLock::new(None),
    })
}

/// `/proc/<pid>/personality`: the execution-environment word `personality(2)`
/// reports, as eight lowercase hex digits.
///
/// Measured on Linux 7.2.14 (the pers.c probe): `00000000`
/// for the default persona, `00040000` once `personality(ADDR_NO_RANDOMIZE)`
/// was set - eight digits, zero-padded, lowercase - at `0400`, and read-only
/// (`open(O_WRONLY)` answered `EACCES`). The same run read another process's
/// file and got its word, so this is not the owner-only `0400` of a *ptrace*
/// file; the mode is the word's own.
///
/// **One owner for the word.** It is [`crate::sched::personality_of`], which is
/// the same function `personality(2)`'s handler answers from, so the two doors
/// cannot disagree about the persona in force - and both say the same thing
/// today because this kernel has exactly one (`PER_LINUX`, word `0`) and
/// refuses any other. A proc file answered from a constant of its own would be
/// the shape `docs/notes/` §6.101 records: a field formatted from a default
/// that happens to match today's usual case.
#[cfg(target_os = "none")]
fn personality_file(pid: usize) -> Arc<dyn Inode> {
    Arc::new(ProcFile {
        ino: next_ino(),
        owner: Inherited::new(),
        generate: Box::new(move || {
            crate::sched::personality_of(pid)
                .map(|word| alloc::format!("{word:08x}\n").into_bytes())
        }),
        capture: None,
        mode: 0o400,
        size: 0,
        describes: None,
        large: None,
        rendered: RefLock::new(None),
    })
}

/// `/proc/<pid>/timens_offsets`: the offsets the process's **children** will
/// read their monotonic clocks through.
///
/// The file is the *children's* namespace's and not the process's own, which is
/// the whole reason it is useful: `unshare(CLONE_NEWTIME)` does not move the
/// caller, so a program that wants its children in a namespace with a different
/// clock has exactly one moment to say by how much - after the unshare and
/// before the fork - and this is the door it says it through. Measured on a real
/// kernel (7.2): the file of a task that has never unshared belongs to the
/// machine's namespace, reads two zero lines, and refuses the write with
/// `EACCES`, because `init` is in that namespace and its offsets are therefore
/// already frozen.
///
/// Three answers a caller can tell apart, and each is Linux's:
///
/// * **`EACCES`** for a writer that is not root. The measured file is `0644`
///   `root:root`, so the mode is the gate and not a capability - which with one
///   user namespace reads as "the owner must be 0". The same reading
///   [`oom_score_adj_ctl`] applies to its own `CAP_SYS_RESOURCE` floor, and the
///   same divergence rides with it: procfs here has no permission bits to check
///   at `open`, so a non-root opener gets its descriptor and hears the refusal
///   from the write rather than from the open.
/// * **`EACCES`** again once anything is in the namespace, which is the freeze
///   [`crate::timens::TimeNs::write_offsets`] keeps. That is a *different*
///   EACCES from the one above and Linux spells both the same way.
/// * **`EINVAL`** for text the grammar does not accept, and `ENOENT` for a
///   process that has gone - which is why the read can fail rather than handing
///   back a string, exactly as `oom_score_adj` reads.
#[cfg(target_os = "none")]
fn timens_offsets_ctl(pid: usize) -> Arc<dyn Inode> {
    /// The slot this file reads and writes: the `ForChildren` one, by the same
    /// name `/proc/<pid>/ns/time_for_children` lists.
    const SLOT: crate::vfs::ns::Entry = crate::vfs::ns::Entry {
        kind: crate::vfs::ns::Kind::Time,
        slot: crate::vfs::ns::Slot::ForChildren,
    };
    /// The namespace, asked of the live task rather than recorded when the file
    /// was built - a `unshare` a moment ago has to be visible to the next read.
    fn ns(pid: usize) -> Option<Arc<crate::timens::TimeNs>> {
        match crate::sched::ns_of(pid, SLOT) {
            Some(crate::vfs::ns::Namespace::Time(ns)) => Some(ns),
            _ => None,
        }
    }
    Arc::new(ProcCtl {
        ino: next_ino(),
        owner: Inherited::new(),
        read: Box::new(move || ns(pid).map(|ns| ns.offsets_text())),
        write: Box::new(move |text: &str| {
            let Some(ns) = ns(pid) else {
                return Err(VfsError::NoEntry);
            };
            if crate::sched::current_owner().0 != 0 {
                return Err(VfsError::Access);
            }
            // The two refusals the leaf can answer are both `EACCES` or
            // `EINVAL`, and `VfsError` carries exactly one of each: a frozen
            // namespace and a bad grammar are the file's two ways to say no.
            ns.write_offsets(text).map_err(|e| {
                if e == crate::err::EACCES {
                    VfsError::Access
                } else {
                    VfsError::Invalid
                }
            })
        }),
    })
}

/// The user namespace a `/proc/<pid>/uid_map`-style file belongs to.
///
/// Asked of the live task like [`timens_offsets_ctl`]'s, so a `unshare` a moment
/// ago is visible to the next read, and a task that has gone answers `None`.
#[cfg(target_os = "none")]
fn user_ns_of(pid: usize) -> Option<Arc<crate::userns::UserNs>> {
    /// The one slot the kind has: a user namespace moves its caller, so there is
    /// no `user_for_children` spelling for the file to be about.
    const SLOT: crate::vfs::ns::Entry = crate::vfs::ns::Entry {
        kind: crate::vfs::ns::Kind::User,
        slot: crate::vfs::ns::Slot::Own,
    };
    match crate::sched::ns_of(pid, SLOT) {
        Some(crate::vfs::ns::Namespace::User(ns)) => Some(ns),
        _ => None,
    }
}

/// The leaf's three refusals, as the two a `VfsError` can carry.
///
/// The map files answer `EPERM` for a second write or an id the writer does not
/// own, `EINVAL` for text the grammar refuses, and `EACCES` when the gid map is
/// written before `setgroups=deny`. All three are the leaf's; this only names
/// them.
#[cfg(target_os = "none")]
fn map_errno(result: Result<(), isize>) -> Result<(), VfsError> {
    result.map_err(|e| {
        if e == crate::err::EINVAL {
            VfsError::Invalid
        } else if e == crate::err::EACCES {
            VfsError::Access
        } else {
            VfsError::NotPermitted
        }
    })
}

/// `/proc/<pid>/uid_map` and `/proc/<pid>/gid_map`: the table one side's ids are
/// translated through.
///
/// One builder for both because they are the same file with two names and two
/// capabilities behind them - `CAP_SETUID` and `CAP_SETGID` in the *parent*
/// namespace, which is what decides whether the writer gets the one-line rule or
/// the free one. The writer's own stored id is passed to the leaf, because that
/// is the only id an unprivileged writer may name on the outside (§6.3), and it
/// is the stored id and not the shown one: the outside column is the parent
/// namespace's numbering, which is what the identity holds.
#[cfg(target_os = "none")]
fn uid_map_ctl(pid: usize) -> Arc<dyn Inode> {
    map_ctl(pid, true)
}

#[cfg(target_os = "none")]
fn gid_map_ctl(pid: usize) -> Arc<dyn Inode> {
    map_ctl(pid, false)
}

#[cfg(target_os = "none")]
fn map_ctl(pid: usize, uid: bool) -> Arc<dyn Inode> {
    Arc::new(ProcCtl {
        ino: next_ino(),
        owner: Inherited::new(),
        read: Box::new(move || {
            user_ns_of(pid).map(|ns| {
                if uid {
                    ns.uid_map_text()
                } else {
                    ns.gid_map_text()
                }
            })
        }),
        write: Box::new(move |text: &str| {
            let Some(ns) = user_ns_of(pid) else {
                return Err(VfsError::NoEntry);
            };
            let creds = crate::sched::current_credentials();
            let privileged = if uid {
                creds.has_effective(crate::cred::CAP_SETUID)
            } else {
                creds.has_effective(crate::cred::CAP_SETGID)
            };
            let writer = crate::sched::current_identity().euid;
            let result = if uid {
                ns.write_uid_map(text, privileged, writer)
            } else {
                ns.write_gid_map(text, privileged, writer)
            };
            map_errno(result)
        }),
    })
}

/// `/proc/<pid>/setgroups`: whether the members may call `setgroups(2)`.
///
/// The file an unprivileged gid-map writer has to turn to `deny` first, which is
/// why the gate here is *not* "root only": a process may always write its own,
/// and that is exactly the dance `newgidmap` performs - the child denies its own
/// supplementary groups, then the privileged helper writes the map. Anyone else
/// needs to be root. A real kernel reaches the same two answers through the
/// ptrace access check on `/proc/<pid>`; this kernel has the process's own
/// number to compare, which is the same question asked of a smaller table.
#[cfg(target_os = "none")]
fn setgroups_ctl(pid: usize) -> Arc<dyn Inode> {
    Arc::new(ProcCtl {
        ino: next_ino(),
        owner: Inherited::new(),
        read: Box::new(move || {
            user_ns_of(pid).map(|ns| alloc::string::String::from(ns.setgroups_text()))
        }),
        write: Box::new(move |text: &str| {
            let Some(ns) = user_ns_of(pid) else {
                return Err(VfsError::NoEntry);
            };
            let mine = crate::sched::current().0 == pid;
            if !mine && crate::sched::current_owner().0 != 0 {
                return Err(VfsError::Access);
            }
            map_errno(ns.write_setgroups(text))
        }),
    })
}

/// `/proc/<pid>`: the directory a task is described by - a process at its
/// leader's number, and a **thread** at its tid, which Linux serves the same
/// file set under.
///
/// Built when the name is looked up and thrown away when the next lookup
/// finds the process gone - a process's `/proc` entry is not a thing the
/// filesystem keeps, it is a view of the task table, and a view kept after the
/// process left would be a directory of files all answering nothing.
///
/// The tid spelling is `/proc/<tid>`, and it is what a debugger reads: measured
/// on a current host under `strace`, `gdb -p <tid>` opens `/proc/<tid>/status`
/// outright, while `ps -eLf` reaches threads the other way - 306 opens of the
/// *relative* name `task` beside not one absolute `/proc/<pid>/task/<tid>`
/// path. So both spellings have a program behind them and neither is a
/// convenience.
/// The ids a process's procfs nodes inherit, and whether the process may be
/// inspected at all - the two answers `mpos_cred::task_dump_owner` turns on.
#[cfg(target_os = "none")]
fn inherited_ids(slot: usize) -> Option<(crate::cred::Ids, u8)> {
    let ids = crate::sched::identity_of(crate::sched::TaskId(slot))?;
    let dumpable = crate::sched::credentials_of(crate::sched::TaskId(slot))
        .map_or(crate::cred::SUID_DUMP_DISABLE, |creds| creds.dumpable);
    Some((
        crate::cred::Ids {
            ruid: ids.ruid,
            euid: ids.euid,
            suid: ids.suid,
            rgid: ids.rgid,
            egid: ids.egid,
            sgid: ids.sgid,
        },
        dumpable,
    ))
}

#[cfg(not(target_os = "none"))]
fn inherited_ids(_slot: usize) -> Option<(crate::cred::Ids, u8)> {
    None
}

fn process_dir(slot: usize) -> Option<Arc<dyn Inode>> {
    // A tid names a **thread**, and a thread is a task this tree may describe -
    // which `process_ids` (the *listing*'s filter, which asks for a leader) is
    // not, and which the leader's old `pid_exists` gate could not answer at
    // all. So the gate is the table's own: is there a user task in this slot at
    // all? `leader` is the group's, and it is what
    // the names whose Linux owner is the *thread group* are asked of - `task`
    // (one listing for the group) and `limits`/`oom_score_adj` (Linux keeps
    // both in the group's `signal_struct`). Everything else is the *task's* and
    // is asked of `slot`, which is what Linux does even where the two answers
    // agree by construction: `maps`, `fd` and `ns` name the task's own
    // structures, and a thread that unshared one is the case that tells them
    // apart. Measured whole on a current host first
    // (`docs/notes/probes/probe_tid_dir.c`, Linux 7.2.11, a live thread of a live
    // group): `/proc/<tid>` carries the *process* file set - its names are the
    // leader's exactly - while `/proc/<pid>/task/<tid>` is the narrower
    // *thread* set, which is `children` against eight process-only names
    // (`autogroup`, `coredump_filter`, `map_files`, `mountstats`, `task`,
    // `timens_offsets`, `timers`, `timerslack_ns`). That is why the tid's
    // directory is built here and not by [`thread_dir`], which is the `task/`
    // spelling's set.
    let this = task(slot)?;
    if !tid_has_a_directory(this.state, this.tid, this.pid) {
        return None;
    }
    let leader = this.pid;
    let node = ProcDir::mirroring();

    node.add(
        "stat",
        NodeKind::File,
        maybe_file(move || stat_line(leader, slot, true)),
    );
    node.add(
        "statm",
        NodeKind::File,
        maybe_file(move || statm_line(slot)),
    );
    // The group's byte and call counters - `/proc/<pid>/io`'s seven lines. The
    // three device-layer lines are a named gap and print zero rather than a
    // number nothing counts ([`io_text`] carries the measurement).
    node.add(
        "io",
        NodeKind::File,
        owner_file(move || io_body(slot, true)),
    );
    // The wait *this thread* is in now - `stat`'s field 35 is the same task's
    // *last* park, and the two are different answers on purpose
    // ([`wchan_text`] carries the measurement). The tid's own directory gets
    // it too, because Linux answers it there: a thread's wait is the thread's.
    node.add(
        "wchan",
        NodeKind::File,
        maybe_file(move || wchan_text(slot)),
    );
    // The kernel stack's return-address candidates, `0400` and behind the
    // ptrace rule - a kernel stack is not a file the process published.
    node.add(
        "stack",
        NodeKind::File,
        owner_file(move || stack_text(slot)),
    );
    // What the program was handed when it was executed, in the bytes its
    // initial stack carries - the same copy a `fork` child inherits and an
    // `exec` replaces. `0400`, like Linux's, and `st_size` 0 because the
    // length is only known when the file is read ([`memory_file`], whose `0400`
    // is the same word Linux gives the file).
    node.add(
        "auxv",
        NodeKind::File,
        memory_file(move || auxv_memory(slot)),
    );
    // One 64-bit word per page of the address space, `0400`, `st_size` 0 - the
    // shape measured on the host (the p.c/q.c/s.c probes). It is the
    // group's `mm`, so this node and the thread's are two names for one answer.
    #[cfg(target_os = "none")]
    node.add("pagemap", NodeKind::File, pagemap_file(slot));
    // The group's address space as a writable byte stream; see the thread
    // directory's `mem` for the measured shape.
    #[cfg(target_os = "none")]
    node.add("mem", NodeKind::File, process_mem_file(slot));
    // The process's POSIX timers, four lines each, newest number first -
    // `0444` because Linux's `proc_pid_timers` is `S_IRUGO`, and *not* offered
    // per thread: measured on the host, `/proc/<pid>/task/<tid>/timers` and
    // `/proc/thread-self/timers` are both `ENOENT` while `/proc/<pid>/timers`
    // answers, because the timers hang off `signal_struct` rather than an
    // `mm` or a task (§6.137).
    node.add(
        "timers",
        NodeKind::File,
        maybe_file(move || timers_body(slot)),
    );
    node.add(
        "maps",
        NodeKind::File,
        task_body_file(slot, move || maps_of(slot)),
    );
    // `smaps` is `maps` with a field block under each line, and its records'
    // headers *are* the `maps` lines - which is what lets a reader compare the
    // two files, and what `t-smaps` pins.
    node.add(
        "smaps",
        NodeKind::File,
        task_body_file(slot, move || smaps_of(slot)),
    );
    // The other two spellings of the same accounting, so that a reader asking
    // for one of them by name finds it: `numa_maps` (one line per mapping) and
    // `smaps_rollup` (one record for the whole space). Both read the same
    // records `smaps` does, in the same order.
    node.add(
        "numa_maps",
        NodeKind::File,
        maybe_body_file(move || numa_maps_of(slot)),
    );
    node.add(
        "smaps_rollup",
        NodeKind::File,
        memory_body_file(slot, move || smaps_rollup_of(slot)),
    );
    // The mount table, in both spellings, under *every* process rather than
    // once at the top of `/proc`.
    //
    // Linux keeps these two per mount namespace, so their home is the process,
    // and the subject is the **target**: a parent reading `/proc/<child>/mounts`
    // gets the child's namespace (measured, `probe_target_mounts.c`), which is
    // what lets a tool compare two namespaces by path rather than by syscall.
    // The answer has to be at this name because `/proc/self/mountinfo` is the
    // path a program actually opens; `/proc/mounts` is what a shell reads by
    // hand, and the same two files under `/proc/self` are what `libmount`, and
    // therefore `mount`, `findmnt`, `lsblk` and `df`, read.
    node.add("mounts", NodeKind::File, mount_body_file(slot, false));
    node.add("mountinfo", NodeKind::File, mount_body_file(slot, true));
    #[cfg(target_os = "none")]
    node.add(
        "limits",
        NodeKind::File,
        maybe_file(move || limits_of_pid(leader)),
    );
    node.add(
        "comm",
        NodeKind::File,
        maybe_file(move || Some(alloc::format!("{}\n", task(slot)?.comm))),
    );
    node.add(
        "cmdline",
        NodeKind::File,
        maybe_file(move || cmdline_of(slot)),
    );
    // The environment beside the command line, because they are one block on
    // one stack and a program that reads the second usually reads the first.
    //
    // Its own permission word is `0400` rather than the read-only default
    // (measured on a current host: `/proc/<pid>/environ` answers `0400`, and
    // `/proc/<pid>/cmdline` beside it `0444`): an environment can carry
    // secrets, so Linux gives this node the owner's read and nothing else.
    node.add(
        "environ",
        NodeKind::File,
        memory_file(move || environ_memory(slot)),
    );
    node.add(
        "status",
        NodeKind::File,
        maybe_file(move || status_of(slot)),
    );
    // The process's control-group membership - the same per-task answer the
    // thread directory carries, because a group move lands on every thread
    // at once and both spellings report it (`/proc/<pid>/cgroup` is what
    // `systemd-cgls` and a container runtime read first).
    node.add(
        "cgroup",
        NodeKind::File,
        maybe_file(move || crate::vfs::cgroupfs::cgroup_line(slot)),
    );
    // `/proc/<pid>/oom_score_adj` - the OOM-killer's score adjustment, which
    // `udevd`'s workers push down on every boot so the device database is not
    // the first thing killed. Linux keeps a *pair* here: the value, and the
    // most protective value ever written, which nothing may go below without
    // `CAP_SYS_RESOURCE` - so a process cannot be talked back into the line by
    // something it runs later. Both are stored on the process and read back
    // from it; that is the whole of what this kernel does with them, since
    // there is no killer to score. A missing name is what made those workers
    // hear `EOPNOTSUPP`: their `fopen(..., "w")` is an `open(O_CREAT)`, and
    // procfs invents no file to answer it.
    #[cfg(target_os = "none")]
    node.add("oom_score_adj", NodeKind::File, oom_score_adj_ctl(leader));
    // `/proc/<pid>/oom_score` - the badness the adjustment above is added to,
    // and the file a monitor or a supervisor reads before it decides whom to
    // spare. It is not a second store: it is computed on each read from the
    // resident pages the kernel already counts and that one adjustment word,
    // so it cannot drift from either.
    #[cfg(target_os = "none")]
    node.add("oom_score", NodeKind::File, oom_score_file(leader));
    // The **deprecated** fifteen-step scale, a view of the word above and a
    // write that converts into it - Linux keeps one adjustment and two names,
    // which is why this file has no store of its own.
    #[cfg(target_os = "none")]
    node.add("oom_adj", NodeKind::File, oom_adj_ctl(leader));
    // The execution-environment word, `0400` and read-only, asked of the same
    // owner `personality(2)` answers from.
    #[cfg(target_os = "none")]
    node.add("personality", NodeKind::File, personality_file(slot));
    // The call this task is inside right now - `strace -p`'s question.
    #[cfg(target_os = "none")]
    node.add("syscall", NodeKind::File, syscall_file(leader, slot));
    // `/proc/<pid>/timens_offsets` - the clocks this process's children will
    // read, and the one door a `unshare(CLONE_NEWTIME)` has for saying by how
    // much. Named the way a real kernel names it, because the tools that write
    // it (`nsenter`, a container runtime setting up a restored snapshot) look
    // for exactly this path.
    #[cfg(target_os = "none")]
    node.add("timens_offsets", NodeKind::File, timens_offsets_ctl(slot));
    // The three files a user namespace is set up through. Linux keeps them
    // beside one another and in this order, and the tools that write them
    // (`newuidmap`/`newgidmap`, and every container runtime that does the work
    // itself) look for exactly these paths.
    #[cfg(target_os = "none")]
    node.add("uid_map", NodeKind::File, uid_map_ctl(slot));
    #[cfg(target_os = "none")]
    node.add("gid_map", NodeKind::File, gid_map_ctl(slot));
    #[cfg(target_os = "none")]
    node.add("setgroups", NodeKind::File, setgroups_ctl(slot));
    // The image and the working directory, as links: `readlink` is the only
    // way to ask for them, and their targets are facts about a process, not
    // bytes a file holds.
    node.add(
        "exe",
        NodeKind::Symlink,
        link(move || {
            let exe = task(slot)?.exe;
            if exe.is_empty() { None } else { Some(exe) }
        }),
    );
    node.add(
        "cwd",
        NodeKind::Symlink,
        link(move || Some(task(slot)?.cwd)),
    );
    node.add("root", NodeKind::Symlink, link(|| Some(String::from("/"))));

    // `/proc/<pid>/task`: one directory per thread, the leader among them -
    // and the *group's* list, which is why a tid's own directory lists what
    // its leader's does rather than one entry.
    let tasks = ProcDir::new(Some(Arc::new(Threads { pid: leader })));
    node.add("task", NodeKind::Dir, tasks);

    // `/proc/<pid>/fd`: one link per open descriptor, whose target is the
    // path it was opened by.
    node.add("fd", NodeKind::Dir, descriptor_dir(slot));

    // `/proc/<pid>/fdinfo`: one file per open descriptor, carrying its
    // position, flags, mount and inode - the state the link beside it cannot
    // report. Both are built of the process's descriptor set; only this one's
    // entries are files rather than links.
    node.add("fdinfo", NodeKind::Dir, fdinfo_dir(slot));

    // `/proc/<pid>/ns`: one link per namespace the process is in, naming the
    // namespace the way `readlink` reports it and handing `setns` the object
    // when it is opened.
    //
    // `0511` rather than the tree's `0555`, which is Linux's own word for this
    // one directory (measured on a current host): the names may be *reached*
    // - `setns` opens one - but the directory does not list what is in it.
    let namespaces = ProcDir::own(Some(Arc::new(Namespaces { pid: slot })), 0o511, false);
    node.add("ns", NodeKind::Dir, namespaces);

    // The directory carries the described process's ids, and everything it
    // lists inherits them on the way out of `lookup` - Linux's rule, measured
    // (`mpos_cred::task_dump_owner`).
    if let Some((ids, dumpable)) = inherited_ids(slot) {
        node.adopt_process(ids, dumpable);
    }
    Some(node)
}

/// The threads of one process, as `/proc/<pid>/task` names them.
struct Threads {
    pid: usize,
}

impl Dynamic for Threads {
    fn names(&self) -> Vec<(String, NodeKind)> {
        thread_ids(self.pid)
            .into_iter()
            .map(|tid| (alloc::format!("{}", reader_number(tid)), NodeKind::Dir))
            .collect()
    }

    fn node(&self, name: &str) -> Option<Arc<dyn Inode>> {
        // A tid is namespaced exactly as a pid is, so the number is read in the
        // reader's namespace and the directory it names is the thread's.
        let tid = reader_task(name.parse::<usize>().ok()?)?;
        if !thread_ids(self.pid).contains(&tid) {
            return None;
        }
        Some(thread_dir(self.pid, tid))
    }
}

/// The open descriptors of one process, as `/proc/<pid>/fd` names them.
struct Descriptors {
    pid: usize,
}

/// `/proc/<pid>/fd`, built with the metadata Linux gives that directory rather
/// than the kind's default.
///
/// It is the one proc directory whose own mode and size are about its contents:
/// measured on a current host (`docs/notes/probes/probe_proclink_mode.c`), `lstat`
/// answers `S_IFDIR | 0500` - not the `0555` every other proc directory carries
/// And a size that is the number of descriptors it lists, so opening another
/// descriptor moves it by one and closing one moves it back. A listing tool
/// that filters or colours by the mode reads that `0500`, and a `du`-shaped
/// reader of `st_size` reads the count.
fn descriptor_dir(pid: usize) -> Arc<ProcDir> {
    ProcDir::own(Some(Arc::new(Descriptors { pid })), 0o500, true)
}

impl Dynamic for Descriptors {
    fn names(&self) -> Vec<(String, NodeKind)> {
        fd_numbers(self.pid)
            .into_iter()
            .map(|name| (name, NodeKind::Symlink))
            .collect()
    }

    fn node(&self, name: &str) -> Option<Arc<dyn Inode>> {
        let fd = name.parse::<usize>().ok()?;
        if !crate::sched::descriptor_numbers(self.pid).contains(&fd) {
            return None;
        }
        // The target is looked up when `readlink` asks for it, not here. This
        // runs for every entry of a `/proc/<pid>/fd` listing - which a tree
        // search performs on its way past - and naming the descriptor is a
        // tree search itself. Resolving it eagerly is what made the two call
        // each other until the kernel stack ran out.
        let pid = self.pid;
        Some(fd_link(pid, fd, move || fd_target(pid, fd)))
    }
}

/// `/proc/<pid>/fdinfo`: one generated file per open descriptor, named by the
/// descriptor's number.
///
/// A *different* directory from `/proc/<pid>/fd`, not a longer spelling of it,
/// and the difference is the whole reason both exist: `fd`'s entries are magic
/// **symlinks** whose `readlink` names the file, while these are regular
/// **files** whose body reports the descriptor's state - the one place a
/// program can ask "where is this descriptor positioned, and what flags does it
/// carry" about a descriptor that belongs to *another* process. `F_GETFL` only
/// answers for a descriptor the asking process holds, which is exactly the case
/// a debugger, `lsof` or a supervisor does not have.
///
/// Linux's two directories have measured, different words: `/proc/<pid>/fd` is
/// `0500` and a symlink per descriptor, `/proc/<pid>/fdinfo` is `0555` with a
/// `0444` file per descriptor (the edge.c probe, Linux 7.2.14).
/// The same `0500`-style narrowing would be wrong here - a caller that may not
/// read a descriptor's name may still read its state, which is what makes the
/// file useful from outside - so this directory carries the tree's own `0555`
/// and its files the read-only word every generated file here reports. Its
/// `st_size` is **zero** where `/proc/<pid>/fd`'s is the entry count: measured
/// (the size.c probe), the `fd` directory's size moved `3 -> 6 ->
/// 3` as three descriptors were opened and closed while `fdinfo`'s stayed `0`
/// throughout, so the count-is-size rule is that one directory's and not this
/// one's.
fn fdinfo_dir(pid: usize) -> Arc<ProcDir> {
    ProcDir::own(Some(Arc::new(FdInfos { pid })), 0, false)
}

struct FdInfos {
    pid: usize,
}

impl Dynamic for FdInfos {
    fn names(&self) -> Vec<(String, NodeKind)> {
        fd_numbers(self.pid)
            .into_iter()
            .map(|name| (name, NodeKind::File))
            .collect()
    }

    fn node(&self, name: &str) -> Option<Arc<dyn Inode>> {
        // The name must be the descriptor *number*, in Linux's spelling: the
        // one decimal form with no leading zeros. Measured on Linux 7.2.14
        // (the edge.c probe): `abc`, `-1`, `00`, ` 3`, `3x`,
        // `0x10` and `4294967296` are all `ENOENT` from this directory, so a
        // name that is merely *parseable* as a number is not enough - `00`
        // parses to 0 and Linux still refuses it. The test is therefore
        // "re-rendering the number gives this name back", which is the same
        // rule `fd_numbers` produces the names by.
        let fd = name.parse::<usize>().ok()?;
        if alloc::format!("{fd}") != *name {
            return None;
        }
        if !crate::sched::descriptor_numbers(self.pid).contains(&fd) {
            return None;
        }
        let pid = self.pid;
        Some(maybe_file(move || fdinfo_body(pid, fd)))
    }
}

/// The body of `/proc/<pid>/fdinfo/<fd>`: the four lines every descriptor has,
/// then whatever its kind adds.
///
/// The four are [`crate::vfs::fdinfo::generic_lines`], and where each number
/// comes from is the whole of this function's job:
///
/// * `pos` is the description's position (`File::pos`), the number `lseek`
///   reports and a read advances.
/// * `flags` is `F_GETFL`'s word - [`crate::vfs::File::open_flags`] - and the
///   `cloexec` half is read off the *descriptor*, not the description, because
///   that is where `FD_CLOEXEC` lives: it is per-fd, so `dup` gives the copy
///   without it, which is exactly what Linux's own `fdinfo` shows.
/// * `mnt_id` is the **reused 32-bit** id `/proc/self/mountinfo` prints in its
///   first column, and for an anonymous node it is the kind's pseudo id -
///   `anon_inodefs`'s `19`, `pipefs`'s `18`, `sockfs`'s `12`, or `memfd`'s
///   `0` - because those filesystems have no mount in the table to look up
///   (measured: none of the four ids appears in `mountinfo`).
/// * `ino` is the inode's own number, the same one `fstat` reports as
///   `st_ino`.
///
/// `None` is the descriptor having gone away between the listing that named it
/// and the read - the same `ENOENT` a `/proc/<pid>/fd` link answers, and the
/// reason this is a generator rather than a fixed body.
#[cfg(target_os = "none")]
fn fdinfo_body(pid: usize, fd: usize) -> Option<String> {
    let file = crate::sched::descriptor_file_of(pid, fd)?;
    let cloexec = crate::sched::descriptor_flags_of(pid, fd)
        .map(|flags| flags & crate::vfs::file::FD_CLOEXEC != 0)
        .unwrap_or(false);
    let meta = file.metadata();
    let mnt_id = match crate::vfs::fdinfo::pseudo_mount_id(&file) {
        Some(id) => id,
        // A named node's mount is the deepest attachment covering it, which is
        // the same record `statmount(STATMOUNT_BY_FD)` and `mountinfo` report.
        None => crate::vfs::mount::mount_id_containing(&file.inode()).unwrap_or(0),
    };
    let mut body =
        crate::vfs::fdinfo::generic_lines(file.pos(), file.open_flags(), cloexec, mnt_id, meta.ino);
    if let Some(extra) = file.inode().fdinfo_lines() {
        body.push_str(&extra);
    }
    Some(body)
}

#[cfg(not(target_os = "none"))]
fn fdinfo_body(_pid: usize, _fd: usize) -> Option<String> {
    None
}

/// One process's namespace, for the two readers that need the object rather
/// than its text. Two bodies for the reason [`task`] has two: the namespace
/// slots live in the scheduler's task table, which only exists on a machine
/// with tasks.
#[cfg(target_os = "none")]
fn namespace_of(pid: usize, entry: crate::vfs::ns::Entry) -> Option<crate::vfs::ns::Namespace> {
    crate::sched::ns_of(pid, entry)
}

#[cfg(not(target_os = "none"))]
fn namespace_of(_pid: usize, _entry: crate::vfs::ns::Entry) -> Option<crate::vfs::ns::Namespace> {
    None
}

/// A link that names a *namespace*: every entry under `/proc/<pid>/ns`.
///
/// The same shape [`fd_link`] has and for the same reason - the walk must hand
/// the link back rather than splice it - with a namespace where the descriptor
/// was. `readlink` answers the fact (`mnt:[<id>]`, measured: that is what a real
/// kernel's `readlink` prints), and `as_namespace` answers the object `setns`
/// joins. Both are asked of the *live* process, so a link opened after its
/// process unshared names the namespace it is in now.
fn ns_link(pid: usize, entry: crate::vfs::ns::Entry) -> Arc<dyn Inode> {
    Arc::new(ProcLink {
        ino: next_ino(),
        owner: Inherited::new(),
        target: Box::new(move || namespace_of(pid, entry).map(|ns| ns.link_text())),
        pid,
        fd: None,
        ns: Some((pid, entry)),
        registered: 0,
    })
}

/// The namespaces of one process, as `/proc/<pid>/ns` lists them.
///
/// The kinds this kernel has, and *only* those: a machine built without a
/// namespace has no entry for it either (a real kernel without `CONFIG_TIME_NS`
/// answers `ENOENT` for `/proc/self/ns/time`), so a reader sees the names this
/// machine can actually isolate and is told nothing it cannot check. That list
/// is now the whole of `namespaces(7)`'s eight - `cgroup` landed last, with
/// the tree it views (`src/vfs/cgroupfs.rs`) - and a name that is not one of
/// them is `ENOENT` from the directory, `setns` never seeing a descriptor for
/// a namespace that does not exist.
///
/// The list is of [`crate::vfs::ns::Entry`]s rather than kinds because two kinds
/// have two names each: `pid`/`pid_for_children` and `time`/`time_for_children`
/// are the same kind's two slots, which is what lets a reader see where its
/// *children* would be born as well as where it is.
struct Namespaces {
    pid: usize,
}

impl Dynamic for Namespaces {
    fn names(&self) -> Vec<(String, NodeKind)> {
        crate::vfs::ns::Entry::ALL
            .iter()
            .map(|entry| (String::from(entry.name()), NodeKind::Symlink))
            .collect()
    }

    fn node(&self, name: &str) -> Option<Arc<dyn Inode>> {
        let entry = crate::vfs::ns::Entry::of_name(name)?;
        Some(ns_link(self.pid, entry))
    }
}

/// The processes themselves, as `/proc` names them - a *listing* that holds
/// leaders alone beside a *lookup* that answers a tid too.
///
/// A name is looked up as a number and answered only when a task answers to
/// that number: `/proc` holds a great many names that are not pids
/// (`mounts`, `uptime`, `self`), and a file that claimed every number was a
/// process would turn `mounts` into a directory and break the first tool that
/// asked for it.
///
/// The two halves are deliberately different questions, and Linux's are too
/// (measured: `readdir /proc` on a current host, 367 entries with the live
/// thread's tid **absent** and its leader listed). A listing that carried every
/// thread would make `ps -e` count a process once per thread; a lookup that
/// refused a tid would make `/proc/<tid>/status` - the path `gdb -p <tid>`
/// reads - `ENOENT`, which is the gap this directory closes.
struct Processes;

impl Dynamic for Processes {
    fn names(&self) -> Vec<(String, NodeKind)> {
        process_ids()
            .into_iter()
            .map(|pid| (alloc::format!("{pid}"), NodeKind::Dir))
            .collect()
    }

    fn node(&self, name: &str) -> Option<Arc<dyn Inode>> {
        // The number in the *reader's* namespace, turned back into the task it
        // names there: `/proc/1` inside a namespace is that namespace's first
        // child, and the same path outside names the machine's init. A number
        // the reader's namespace does not contain is not a directory at all -
        // and a number that names a *thread* of a group it does contain is one,
        // which is the whole of what the tid spelling adds.
        let number = name.parse::<usize>().ok()?;
        process_dir(reader_task(number)?)
    }
}

/// `/proc/bus/pci`: the PCI bus, as the kernel found it.
///
/// This is pciutils' second access method - `linux-proc`, tried when the sysfs
/// tree is not there - and it is the one `setpci` reaches for after it too. A
/// kernel without it is a kernel whose `lspci` fails outright the moment `/sys`
/// is not mounted, so the tree is built from the same snapshot `/sys` is:
/// [`crate::pci::devices`] answers both, and the two cannot disagree about
/// which devices exist.
///
/// Two halves, which are the two things the reader needs. `devices` is one
/// line per function - its identity, its resources and the driver bound to it
/// - and `<bus>/<dev>.<func>` is the function's own configuration space.
fn pci_dir() -> Arc<ProcDir> {
    let pci = ProcDir::new(Some(Arc::new(PciBuses)));
    pci.add("devices", NodeKind::File, file(pci_devices_text));
    pci
}

/// `/proc/bus/pci/devices`, the way Linux's `show_device` prints it.
fn pci_devices_text() -> String {
    let mut out = String::new();
    for device in crate::pci::devices() {
        out.push_str(&device.devices_line());
    }
    out
}

/// The bus directories under `/proc/bus/pci`, one per bus that has a device.
///
/// Dynamic for the same reason `/proc/<pid>` is: which buses exist is the
/// enumeration's answer, not a shape decided when the filesystem was mounted.
/// Linux creates them as it scans the bus, at boot; here they are made when
/// they are asked for, out of the same snapshot.
struct PciBuses;

impl Dynamic for PciBuses {
    fn names(&self) -> Vec<(String, NodeKind)> {
        let mut seen: Vec<String> = Vec::new();
        for device in crate::pci::devices() {
            let name = device.proc_dir();
            if !seen.contains(&name) {
                seen.push(name);
            }
        }
        seen.into_iter().map(|name| (name, NodeKind::Dir)).collect()
    }

    fn node(&self, name: &str) -> Option<Arc<dyn Inode>> {
        let bus = dir();
        let mut any = false;
        for device in crate::pci::devices() {
            if device.proc_dir() != name {
                continue;
            }
            any = true;
            bus.add(
                &device.proc_name(),
                NodeKind::File,
                Arc::new(ProcConfig {
                    ino: next_ino(),
                    bus: device.bus,
                    dev: device.dev,
                    func: device.func,
                    size: device.cfg_size,
                }),
            );
        }
        any.then_some(bus)
    }
}

/// One function's configuration space, as a file.
///
/// `pread` and `pwrite` reach the device itself rather than a snapshot, so
/// what a reader sees is the live registers and what `setpci` writes really
/// does change the device - which is the whole point of the file existing.
///
/// As long as the function's own `cfg_size`, the same as the `config`
/// attribute in `/sys`: 256 bytes for a conventional function, 4096 when the
/// device answered for its extended space.
struct ProcConfig {
    ino: Ino,
    bus: u8,
    dev: u8,
    func: u8,
    size: u64,
}

impl Inode for ProcConfig {
    /// procfs reports a word and keeps none, and Linux answers access by that
    /// word: `0400` `maps`/`environ` is the owner's, `0444` `status` is
    /// everyone's, `0500` `fd` is search-only (`Inode::mode_polices_access`).
    fn mode_polices_access(&self) -> bool {
        true
    }

    fn refuses_mode_change(&self) -> bool {
        // Nothing here can be written into a node's bits - Linux's procfs
        // has no `setattr` either, and answers `EPERM` to root for the
        // same call (`docs/notes/` §3.17, item 138).
        true
    }

    fn metadata(&self) -> Metadata {
        Metadata {
            ino: self.ino,
            kind: NodeKind::File,
            size: self.size,
        }
    }

    fn mode(&self) -> u32 {
        // Measured on a current host: `/proc/bus/pci/00/00.0` answers `0644` -
        // the configuration space is read by anyone and written by whoever may
        // touch the device, which is the read-write file's own word.
        PROC_RW_FILE_MODE
    }

    #[cfg(all(target_os = "none", mpos_pci_config))]
    fn read_at(&self, offset: u64, buf: &mut [u8]) -> VfsResult<usize> {
        Ok(crate::drivers::pci::config_read(
            self.bus, self.dev, self.func, self.size, offset, buf,
        ))
    }

    #[cfg(all(target_os = "none", mpos_pci_config))]
    fn write_at(&self, offset: u64, buf: &[u8]) -> VfsResult<usize> {
        Ok(crate::drivers::pci::config_write(
            self.bus, self.dev, self.func, self.size, offset, buf,
        ))
    }
}

/// `/proc/uptime`'s two numbers, each split the way the file spells them:
/// whole seconds and centiseconds. The first is the machine's uptime from the
/// **free-running** counter - the same base `clock_gettime` and `btime` use, so
/// `btime == now - uptime` holds to the second the file prints; the second is
/// the time the CPU spent idle, from the same `sched::cpustat` counters
/// `/proc/stat` reads, and those count *ticks*, so that column keeps the tick
/// domain it is charged in. Linux sums idle across CPUs, so on this
/// uniprocessor the one idle counter is the whole sum. The host (where these
/// generators are unit-tested) has no ticks, and reports zeros.
///
/// The first column used to be the tick counter too, which made `btime` and
/// `now - uptime` two clocks the moment a masked window swallowed a tick
/// (`t-procstat`: twelve seconds apart on the x86_64 arm, 2026-12-06).
#[cfg(target_os = "none")]
fn uptime() -> (u64, u64, u64, u64) {
    let hz = crate::hal::TICK_HZ as u64;
    let elapsed = crate::hal::since_boot_nanos();
    let idle = crate::sched::cpustat::counters().idle;
    (
        elapsed / 1_000_000_000,
        (elapsed % 1_000_000_000) / 10_000_000,
        idle / hz,
        (idle % hz) * 100 / hz,
    )
}

#[cfg(not(target_os = "none"))]
fn uptime() -> (u64, u64, u64, u64) {
    (0, 0, 0, 0)
}

/// Render `/proc/uptime`'s two columns in Linux's `%lu.%02lu` shape.
///
/// The zero-padding is load-bearing, not cosmetic: Linux prints a fraction of
/// four centiseconds as `04`, and a caller that parses the file with `atof`
/// reads an un-padded `S.4` as `S + 0.4 s` instead of `S + 0.04 s` - a
/// 360 ms error on that one read. `t-starttime` builds a bracket out of two
/// such readings, and a 360 ms error on each of its short endpoints showed up
/// as its `150 ticks inside 1860 ms` red; §6.126 has the arithmetic and the
/// correction of §6.108/§6.125's earlier "TCG contention" diagnosis. The
/// second column is the idle counter for the same reason: a literal `0.0`
/// claims a number the kernel actually keeps, which `AGENTS.md` §3 forbids.
fn uptime_line(secs: u64, centis: u64, idle_secs: u64, idle_centis: u64) -> alloc::string::String {
    alloc::format!("{secs}.{centis:02} {idle_secs}.{idle_centis:02}\n")
}

/// Free and total page frames. Host builds have no allocator; their
/// /proc/meminfo reads as zeros, which is what a machine with no memory
/// management would say.
#[cfg(target_os = "none")]
fn meminfo_kb() -> (u64, u64) {
    let stats = crate::mm::frame_stats();
    let (total, free) = (stats.total, stats.free);
    let kb = |frames: usize| (frames as u64) * 4096 / 1024;
    (kb(total), kb(free))
}

#[cfg(not(target_os = "none"))]
fn meminfo_kb() -> (u64, u64) {
    (0, 0)
}

/// `/proc/meminfo`'s text: the keys its Linux readers require, each in Linux's
/// own line and column.
///
/// The consumers parse by **key**, not by line number, and one of them decides
/// an install here. `sys-info` 0.9.0 (`lib.rs`'s `mem_info`) - which
/// `effective-limits` 0.5.5 calls for its memory limit, and therefore what
/// `rustup` asks before it unpacks a toolchain - opens this file and *requires*
/// `MemTotal`, `MemFree`, `Buffers`, `Cached`, `MemAvailable` (or
/// `SReclaimable` + `Shmem`), `SwapTotal` and `SwapFree`; a missing key is its
/// `Error::Unknown`, which `effective-limits` reports as `sysinfo failure` and
/// `rustup` logs as `can't determine memory limit: sysinfo failure` before
/// falling back to a two-chunk unpack budget (§8.0.22). The three-line file this
/// kernel printed until 2026-11-24 answered `MemTotal`/`MemFree`/`MemAvailable`
/// and therefore failed that parse at `Buffers`, not at any read: the open and
/// the read both succeeded.
///
/// Four of the added keys name memory this kernel does not have: there is no
/// block-device buffer cache and no swap, so `Buffers`, `SwapTotal`, `SwapFree`
/// and `SwapCached` are zero rather than a plausible number. `Cached` is zero
/// for the subtler reason. The ext4 driver's block cache does hold file data,
/// but it is bounded, driver-owned and **not reclaimable**, while Linux's
/// `Cached` is the page cache the VM can take back under pressure - counting it
/// here would make `free` subtract memory the machine cannot actually give up.
/// `MemAvailable` is `MemFree` for the same reason: there is no reclaimable
/// cache to add to it.
///
/// The lines this machine keeps no counter for are **omitted**, not printed as
/// zero - `Active`/`Inactive`/`Slab`/`PageTables` and the rest say nothing
/// about a kernel with no page-cache LRU, no slab walker and no page-table
/// accounting, and a zero there would be a number no one counted. Linux itself
/// answers a feature that is out of the build by its absence.
///
/// Columns: a label padded to 16 and the number right-aligned in 8, then `kB`.
/// Parsers split on whitespace, but Linux's own columns are what a reader
/// (`free` prints them side by side) lines up against, and the widths cost
/// nothing to keep.
fn meminfo_text(total_kb: u64, free_kb: u64) -> String {
    use core::fmt::Write as _;

    let mut out = String::new();
    for (label, kb) in [
        ("MemTotal:", total_kb),
        ("MemFree:", free_kb),
        ("MemAvailable:", free_kb),
        ("Buffers:", 0),
        ("Cached:", 0),
        ("SwapCached:", 0),
        ("SwapTotal:", 0),
        ("SwapFree:", 0),
    ] {
        // The write cannot fail: `String` is the only target.
        let _ = writeln!(out, "{label:<16}{kb:>8} kB");
    }
    out
}

/// One `/proc/partitions` row, in Linux's column widths.
///
/// `#blocks` counts 1024-byte blocks - half the 512-byte sectors the block
/// layer works in - and the columns are fixed-width because the programs that
/// read this file parse by column.
fn partition_row(name: &str, major: u32, minor: u32, sectors: u64) -> String {
    alloc::format!("{major:4} {minor:4} {:10} {name}\n", sectors / 2)
}

/// `/proc/partitions`: every disk this machine has and its partitions, one per
/// line.
///
/// The names, the numbers *and* the sizes come from
/// [`crate::uevent::Numbering`] - the same table `/dev` nodes are minted from
/// and `/sys/class/block/*/dev` prints - so the three cannot name the same
/// partition differently, and this file does not have to go back to the storage
/// to find out how big anything is.
///
/// Its existence is load-bearing in a way a missing file usually is not.
/// `fdisk -l` opens it before it does anything else, and an `ENOENT` there
/// leaves it holding a null `FILE *` that it passes straight to stdio: the
/// symptom is a page fault inside the libc's stream lock, on an address a few
/// hundred bytes into the program's own read-only image, which says nothing at
/// all about the missing file.
fn partitions() -> String {
    partitions_text(&crate::uevent::Numbering::of_this_machine())
}

/// [`partitions`] over a numbering, so the rendering can be checked without a
/// machine that has disks: the kernel hands it the table it built from the
/// disks it really brought up, and a host test hands it one it wrote down.
fn partitions_text(numbering: &crate::uevent::Numbering) -> String {
    let mut out = String::from("major minor  #blocks  name\n\n");
    for entry in numbering.devices.iter() {
        out.push_str(&partition_row(
            &entry.name,
            entry.major,
            entry.minor,
            entry.sectors,
        ));
    }
    out
}

// ---------------------------------------------------------------------------
// What is mounted where, in the shape each reader of it expects.
// ---------------------------------------------------------------------------

/// One `/proc/diskstats` row, in Linux's measured columns.
///
/// The widths are measured, not guessed: real Linux (host, 2026-10-30) prints
/// `%4u %7u %s` for major, minor and name, then the seventeen counters of the
/// last twenty fields separated by single spaces. A reader that parses this file
/// (`iostat`, `node_exporter`) walks the *fields*, so the order is the contract
/// and the widths are only for humans.
///
/// What this kernel cannot say is printed as zero rather than invented: nothing
/// here merges two requests into one (fields 5 and 9), nothing discards (15-18),
/// and the weighted I/O time (14) is the plain I/O time because there is no
/// queue to weight by. Each is Linux's own zero for a device without that
/// facility, and `docs/notes/` §4.7 names the divergence.
fn diskstats_row(dev: &crate::blk::DeviceStats) -> String {
    let c = &dev.counters;
    alloc::format!(
        "{major:4} {minor:7} {name} {reads} 0 {sectors_read} {ms_reading} {writes} 0 {sectors_written} {ms_writing} {in_flight} {ms_doing_io} {weighted} 0 0 0 0 {flushes} {ms_flushing}\n",
        major = dev.major,
        minor = dev.minor,
        name = dev.name,
        reads = c.reads,
        sectors_read = c.sectors_read,
        ms_reading = c.ms_reading,
        writes = c.writes,
        sectors_written = c.sectors_written,
        ms_writing = c.ms_writing,
        in_flight = c.in_flight,
        ms_doing_io = c.ms_doing_io,
        weighted = c.ms_doing_io,
        flushes = c.flushes,
        ms_flushing = c.ms_flushing,
    )
}

/// `/proc/diskstats` over a table of devices, so the rendering can be pinned on
/// the host where there is no disk to count.
fn diskstats_text(devices: &[crate::blk::DeviceStats]) -> String {
    let mut out = String::new();
    for dev in devices {
        out.push_str(&diskstats_row(dev));
    }
    out
}

/// `/proc/diskstats`: every block device this machine counts, one per line.
///
/// The counters are taken at one moment each; a caller comparing two reads sees
/// the I/O that happened between them, which is the whole use of the file. The
/// names, majors and minors come from the same table `/proc/partitions` and
/// `/sys/class/block` are built from (`crate::uevent::Numbering`), so the three
/// cannot disagree about which device a line is.
fn diskstats() -> String {
    diskstats_text(&crate::blk::stats())
}

/// A mount point as the target's root spells it: `/proc/<pid>/mounts` prints
/// mounts relative to the root Linux pinned at open, and hides the ones
/// outside it.
///
/// Returned as a shape rather than a `String` because the file's body is
/// user-steered (a namespace's table can be filled), so the renderer appends
/// the pieces through [`Body`] and asks the machine for room.
enum ShownPath<'a> {
    /// The record's path verbatim: the target's root is the namespace's root.
    Verbatim(&'a str),
    /// The target's root is itself a mount point, which Linux prints as `/`.
    Root,
    /// A mount under the target's root: `/`, then the path from the root.
    Under(&'a str),
}

/// How `path` prints when the target's absolute paths begin at `root`, or
/// `None` when the mount is outside the root and Linux's `seq_path_root`
/// cannot name it.
///
/// Measured in `docs/notes/probes/probe_target_mounts.c`: a child that mounted
/// a tmpfs and then `chroot`ed to `/tmp` had 183 bytes of `mounts` - the one
/// mount under its root, spelled `/mp_target_mounts_…` - where the same child
/// before the chroot had 2734 bytes naming the full path. The parent (root
/// `/`) gets every path verbatim, which is the ordinary case.
fn visible_path<'a>(path: &'a str, root: &str) -> Option<ShownPath<'a>> {
    if root == "/" {
        return Some(ShownPath::Verbatim(path));
    }
    if path == root {
        return Some(ShownPath::Root);
    }
    path.strip_prefix(root)
        .and_then(|rest| rest.strip_prefix('/'))
        .map(ShownPath::Under)
}

/// Append a visible mount point to a body.
fn push_shown(body: &mut Body, shown: ShownPath<'_>) -> VfsResult<()> {
    match shown {
        ShownPath::Verbatim(path) => body.push(path),
        ShownPath::Root => body.push("/"),
        ShownPath::Under(suffix) => {
            body.push("/")?;
            body.push(suffix)
        }
    }
}

/// `/proc/<pid>/mounts`: the **target's** mount table in `fstab`'s six columns
/// - source, mount point, type, options, dump, pass.
///
/// The fourth column is the one that matters: `ro` says a write here will be
/// refused, and userland reads it to decide whether to remount. The last two
/// are `dump`'s and `fsck`'s and are zero for everything here, as they are on
/// Linux for every filesystem no dump or fsck would ever be pointed at.
///
/// The table is the target's, through `sched::mount_subject`, and the root is
/// the target's too: this is what makes a mount namespace observable at all
/// (`findmnt`, OpenRC's scan compare two namespaces through this file), and
/// what makes a chrooted target's file its own view rather than the
/// namespace's. Measured on a current host (`probe_target_mounts.c`): the
/// reader's file does not name the child's tmpfs, the child's does, and after
/// the child chroots the mount is spelled relative to its new root.
fn mounts_lines(records: &[crate::vfs::mount::MountRecord], root: &str) -> VfsResult<String> {
    mounts_lines_within(records, root, usize::MAX)
}

/// [`mounts_lines`] with a budget a host test can exceed, the shape
/// [`Body::within`] gives every fallible renderer here.
fn mounts_lines_within(
    records: &[crate::vfs::mount::MountRecord],
    root: &str,
    room: usize,
) -> VfsResult<String> {
    let mut body = Body::within(room);
    for record in records {
        let Some(shown) = visible_path(&record.path, root) else {
            continue;
        };
        body.push(if record.source.is_empty() {
            "none"
        } else {
            &record.source
        })?;
        body.push(" ")?;
        push_shown(&mut body, shown)?;
        body.push(" ")?;
        body.push(&record.fstype)?;
        body.push(" ")?;
        body.push(&record.options)?;
        body.push(" 0 0\n")?;
    }
    Ok(body.finish())
}

/// `/proc/<pid>/mountinfo`: the target's mount table with its identities
/// attached.
///
/// A *different file* from `/proc/<pid>/mounts`, not a longer spelling of it,
/// and the difference is what it is for. `mounts` is a list of what is mounted
/// where; mountinfo is that plus the three numbers a caller needs to
/// *correlate* the list with the rest of the machine - a unique id per mount,
/// the id of the mount it hangs under, and the `maj:min` of the device it
/// lives on. The last is the one that gets used: it is how a tool that has a
/// block device in its hand (`/sys/class/block/vda2`, say) finds out where
/// that device is mounted, and `lsblk`'s MOUNTPOINTS column, `findmnt`, `df`
/// and systemd's mount units are all that correlation.
///
/// The format is `proc(5)`'s, ten fields and a separator:
///
/// ```text
/// id parent maj:min root mountpoint options [optional...] - fstype source super-options
/// ```
///
/// `root` is always `/` here: this kernel mounts whole filesystems and has no
/// subtree mounts, so a mount's root *is* the filesystem's root. The optional
/// fields between the options and the `-` carry propagation and idmapping
/// information (`shared:`, `master:`, `uid_map`), none of which this kernel
/// has: a mount belongs to one namespace and shares with nothing, and an empty
/// list is what Linux prints for a mount that shares with nothing either.
///
/// The mount point is the target's spelling ([`visible_path`]), but the
/// `parent` field is not recomputed after a mount outside the root is hidden:
/// Linux prints the id of a parent its reader cannot see, and the measurement
/// above shows exactly that (`331 328`, with `328` absent from the file).
fn mountinfo_lines(records: &[crate::vfs::mount::MountRecord], root: &str) -> VfsResult<String> {
    mountinfo_lines_within(records, root, usize::MAX)
}

/// [`mountinfo_lines`] with a budget a host test can exceed.
fn mountinfo_lines_within(
    records: &[crate::vfs::mount::MountRecord],
    root: &str,
    room: usize,
) -> VfsResult<String> {
    let mut body = Body::within(room);
    for record in records {
        let Some(shown) = visible_path(&record.path, root) else {
            continue;
        };
        // The device column, in the `maj:min` spelling every reader decodes -
        // the same two numbers `/sys/class/block/<name>/dev` publishes and
        // `stat`'s `st_dev` packs, which is the point: a reader that has one of
        // the three can compare it against this column directly.
        core::fmt::Write::write_fmt(
            &mut body,
            format_args!(
                "{} {} {}:{} / ",
                record.mount_id,
                record.parent_id,
                crate::uevent::major_of(record.dev),
                crate::uevent::minor_of(record.dev)
            ),
        )
        .map_err(|_| VfsError::NoMemory)?;
        push_shown(&mut body, shown)?;
        // The superblock options are the write promise, and they say the same
        // thing the per-mount column does only because a mount here has no
        // per-mount flag the filesystem does not also have.
        let super_options = if record.options.starts_with("ro") {
            "ro"
        } else {
            "rw"
        };
        core::fmt::Write::write_fmt(
            &mut body,
            format_args!(
                " {} - {} {} {}\n",
                record.options,
                record.fstype,
                if record.source.is_empty() {
                    "none"
                } else {
                    &record.source
                },
                super_options
            ),
        )
        .map_err(|_| VfsError::NoMemory)?;
    }
    Ok(body.finish())
}

/// The body of `/proc/<pid>/mounts` or `mountinfo` for the process in `slot`.
///
/// The subject is resolved once, here: `NoEntry` (a reaped number) and
/// `Invalid` (a zombie) are the open's answers, and the table's records and the
/// target's root spelling are rendered together so the two files cannot
/// describe different namespaces.
fn render_mounts(slot: usize, mountinfo: bool) -> VfsResult<Vec<u8>> {
    let subject = crate::sched::mount_subject(slot)?;
    // A root `path_of` cannot name (a tree past its walk's bound, or a
    // directory no longer in the table) falls back to the namespace spelling:
    // showing every mount absolutely is what this file did before it knew the
    // target, and it is the honest answer when the root cannot be located.
    let root = match &subject.root {
        Some(root) => subject
            .table
            .path_of(root)
            .unwrap_or_else(|| String::from("/")),
        None => String::from("/"),
    };
    let records = subject.table.mount_records();
    let text = if mountinfo {
        mountinfo_lines(&records, &root)?
    } else {
        mounts_lines(&records, &root)?
    };
    Ok(text.into_bytes())
}

/// `/proc/<pid>/mounts` or `mountinfo`: a body rendered from the **target's**
/// mount namespace, captured at open.
///
/// The capture is the faithful half, not an optimization. Linux's
/// `mounts_open_common` takes the target's `mnt_ns` and `fs->root` at **open**,
/// so a zombie's open is the `EINVAL` (`task_nsproxy` is NULL after
/// `exit_task_namespaces`) and a descriptor opened before the target died goes
/// on describing the namespace it pinned. Rendering per read would move the
/// `EINVAL` to the first read and would resolve the slot number again - a name
/// that can be recycled, the §6.90 shape. The body is also a
/// [`LargeGenerator`], so a render the machine cannot afford is `ENOMEM`
/// instead of the allocator ending the machine: the list is one line per
/// mount, and a program can fill its namespace's table ([`crate::vfs::mount`]'s
/// machine budget).
fn mount_body_file(slot: usize, mountinfo: bool) -> Arc<dyn Inode> {
    let render = Arc::new(move || render_mounts(slot, mountinfo));
    let at_open = Arc::clone(&render);
    let on_read = Arc::clone(&render);
    Arc::new(ProcFile {
        ino: next_ino(),
        owner: Inherited::new(),
        generate: Box::new(|| None),
        large: Some(Box::new(move || on_read())),
        capture: Some(Box::new(move || at_open().map(Arc::new))),
        mode: 0,
        size: 0,
        describes: None,
        rendered: RefLock::new(None),
    })
}

// ---------------------------------------------------------------------------
// The name of this machine, as the caller's namespace spells it.
// ---------------------------------------------------------------------------
/// The name the *caller's* namespace calls itself - `uname(2)`'s `nodename`,
/// `hostname(1)`'s answer, and the contents of `/proc/sys/kernel/hostname`.
///
/// The pair of names used to be kept here as one process-wide value, which was
/// "one fact, one home" only for as long as there was one UTS namespace - and
/// there is more than one the moment a program calls
/// `unshare(CLONE_NEWUTS)`. They live in `crate::uts` now, one object per
/// namespace, and these four functions ask the *running task* which one it is
/// in. That is what makes the door that writes the file and the door that reads
/// it talk about the same namespace, which is the whole of what
/// `/proc/sys/kernel/hostname` means.
pub fn hostname() -> String {
    crate::sched::current_uts().nodename()
}

/// Give the caller's namespace a name. `sethostname(2)` spells it through here,
/// and so does a write to `/proc/sys/kernel/hostname` - one fact, two doors, one
/// namespace behind both.
pub fn set_hostname(name: &str) {
    crate::sched::current_uts().set_nodename(name);
}

/// The domain the caller's namespace belongs to: `(none)` until somebody names
/// it, which is what Linux reports for a machine nobody named. Read by
/// `uname(2)` and by `/proc/sys/kernel/domainname`.
pub fn domainname() -> String {
    crate::sched::current_uts().domainname()
}

/// The header `/proc/sysvipc/shm` starts with, measured character for
/// character on a current host: the column widths are the kernel's, and a reader
/// that splits a line counts them.
const SYSVIPC_SHM_HEADER: &str = "       key      shmid perms                  size  cpid  lpid nattch   uid   gid  cuid  cgid      atime      dtime      ctime                   rss                  swap\n";

/// `/proc/sysvipc/shm`: one line per segment, in the kernel's `ipcs` layout.
///
/// `perms` is the mode word in octal (so a locked segment reads `2600`), `size`
/// is the size asked for rather than the page-rounded mapping, `nattch` is the
/// attachment count folded out of every address space, and `rss` is the pages
/// that have a frame. The last two columns - the rss and the swap count - are 22
/// wide because they are counters, not sizes.
pub fn sysvipc_shm_text() -> String {
    let mut out = String::from(SYSVIPC_SHM_HEADER);
    for segment in crate::mm::sysv_shm::all(crate::sched::current_ipc_ns()) {
        let perm = segment.perm();
        let times = segment.times();
        let attachments = crate::sched::shm_attachment_count(segment.id());
        out.push_str(&alloc::format!(
            "{:10}{:11}{:6o}{:22}{:6}{:6}{:7}{:6}{:6}{:6}{:6}{:11}{:11}{:11}{:22}{:22}\n",
            perm.key,
            perm.id,
            perm.mode,
            perm.size,
            perm.cpid,
            times.lpid,
            attachments,
            perm.uid,
            perm.gid,
            perm.cuid,
            perm.cgid,
            times.atime,
            times.dtime,
            times.ctime,
            segment.resident_pages(),
            0,
        ));
    }
    out
}

/// The header `/proc/sysvipc/sem` starts with, measured off a current host in
/// the same way the segment table's was - the widths are the kernel's, and the
/// `perms` column carries its own leading space (six wide, not five plus one).
const SYSVIPC_SEM_HEADER: &str =
    "       key      semid perms      nsems   uid   gid  cuid  cgid      otime      ctime\n";

/// `/proc/sysvipc/sem`: one line per set, in the kernel's `ipcs` layout.
///
/// The key is decimal and 10 wide, `perms` is the mode word in octal, `nsems` is
/// 11 wide, the four ids are 6 each, and the two clocks are 11 each -
/// `sem_otime` then `sem_ctime`, zero until something has operated on the set.
pub fn sysvipc_sem_text() -> String {
    let mut out = String::from(SYSVIPC_SEM_HEADER);
    for set in crate::sched::sysv_sem::all(crate::sched::current_ipc_ns()) {
        let perm = set.perm();
        let (otime, ctime) = set.times();
        out.push_str(&alloc::format!(
            "{:10}{:11}{:6o}{:11}{:6}{:6}{:6}{:6}{:11}{:11}\n",
            perm.key,
            perm.id,
            perm.mode,
            perm.nsems,
            perm.uid,
            perm.gid,
            perm.cuid,
            perm.cgid,
            otime,
            ctime,
        ));
    }
    out
}

/// The header `/proc/sysvipc/msg` starts with, measured character for
/// character on a current host - the widths are the kernel's, and `ipcs`
/// splits a line on them.
const SYSVIPC_MSG_HEADER: &str = "       key      msqid perms      cbytes       qnum lspid lrpid   uid   gid  cuid  cgid      stime      rtime      ctime\n";

/// `/proc/sysvipc/msg`: one line per queue, in the kernel's `ipcs` layout.
///
/// The columns are the `msqid64_ds` counters - bytes queued, messages queued -
/// the two pids, and the three clocks, `stime` (last send) through `ctime`.
pub fn sysvipc_msg_text() -> String {
    let mut out = String::from(SYSVIPC_MSG_HEADER);
    for queue in crate::sched::sysv_msg::all(crate::sched::current_ipc_ns()) {
        let perm = queue.perm();
        let (cbytes, qnum, _qbytes, lspid, lrpid, stime, rtime, ctime) = queue.stats();
        out.push_str(&alloc::format!(
            "{:10}{:11}{:6o}{:12}{:11}{:6}{:6}{:6}{:6}{:6}{:6}{:11}{:11}{:11}\n",
            perm.key,
            perm.id,
            perm.mode,
            cbytes,
            qnum,
            lspid,
            lrpid,
            perm.uid,
            perm.gid,
            perm.cuid,
            perm.cgid,
            stime,
            rtime,
            ctime,
        ));
    }
    out
}

/// Name the caller's namespace's domain. `setdomainname(2)` lands here, and so
/// does a write to `/proc/sys/kernel/domainname`.
pub fn set_domainname(name: &str) {
    crate::sched::current_uts().set_domainname(name);
}

/// The filesystem itself.
pub struct ProcFs {
    root: Arc<ProcDir>,
}

impl ProcFs {
    pub fn new() -> Arc<ProcFs> {
        // `/proc` itself is the one directory whose `st_nlink` this tree does
        // not answer: Linux derives it from the process table *and* from
        // something else no measurement fitted (`docs/notes/` §4aa), so it
        // keeps the trait's fallback rather than a guessed number.
        let mut root = ProcDir::new(Some(Arc::new(Processes)));
        if let Some(dir) = Arc::get_mut(&mut root) {
            dir.links = Links::Untracked;
        }
        let fs = Arc::new(ProcFs { root });
        fs.build();
        fs
    }

    /// The tree. Each file's generator is written where its content is
    /// decided, so the file and the fact it reports stay next to each other.
    fn build(&self) {
        // What is mounted where: the only record of it that userland can
        // read, and the thing `mountinfo` and `mount -a` stand on. Linux makes
        // this name a **link** to the per-process file (`self/mounts`) and this
        // is a link to the same place, so a reader arrives at one file by either
        // spelling - and the file it arrives at is the one `libmount` opens.
        self.root
            .add("mounts", NodeKind::Symlink, fixed_link("self/mounts"));
        // Which filesystem types a mount(2) may name. The `nodev` mark is
        // not decoration: a caller mounting a *device* - busybox's mount,
        // probing for the type it was not told - tries the unmarked entries
        // and only those, and a pseudo-filesystem without the mark would be
        // tried first and mounted over the device's data.
        self.root.add(
            "filesystems",
            NodeKind::File,
            file(|| {
                let mut out = String::new();
                for (name, nodev) in [
                    ("sysfs", true),
                    ("rootfs", true),
                    ("proc", true),
                    ("devtmpfs", true),
                    ("devpts", true),
                    ("tmpfs", true),
                    ("ramfs", true),
                    ("ext2", false),
                    ("ext3", false),
                    ("ext4", false),
                ] {
                    if nodev {
                        out.push_str("nodev\t");
                    }
                    out.push_str(name);
                    out.push('\n');
                }
                out
            }),
        );
        self.root.add(
            "uptime",
            NodeKind::File,
            file(|| {
                let (secs, centis, idle_secs, idle_centis) = uptime();
                uptime_line(secs, centis, idle_secs, idle_centis)
            }),
        );
        self.root.add(
            "meminfo",
            NodeKind::File,
            file(|| {
                let (total, free) = meminfo_kb();
                meminfo_text(total, free)
            }),
        );
        self.root.add("cpuinfo", NodeKind::File, file(cpuinfo_text));
        self.root.add(
            "version",
            NodeKind::File,
            file(|| {
                alloc::format!(
                    "{} version {} \n",
                    env!("CARGO_PKG_NAME"),
                    env!("CARGO_PKG_VERSION")
                )
            }),
        );
        // The command line the machine was booted with. An initramfs's init
        // reads it to learn `root=`, which is how it knows what to mount.
        //
        // Its own `st_size` is that command line's length, which is Linux's
        // answer for this one file (`/proc/<pid>/cmdline` beside it reports
        // zero): the text cannot change after the boot, so the length is known
        // when the tree is built rather than when the file is read.
        let cmdline = alloc::format!("{}\n", crate::boot::cmdline());
        let cmdline_len = cmdline.len() as u64;
        self.root.add(
            "cmdline",
            NodeKind::File,
            file_of_size(cmdline_len, move || cmdline.clone()),
        );
        self.root.add(
            "loadavg",
            NodeKind::File,
            file(|| {
                // The last field is the most recent pid, which a shell uses
                // to pick a number for a job. Ours comes from the same place
                // a pid comes from, so it agrees with what `ps` lists.
                let newest = process_ids().into_iter().max().unwrap_or(1);
                // The three averages and the runnable count are the kernel's
                // own now, not the `0.00 0.00 0.00 1/n` this file printed while
                // `docs/uapi/03-flag-vocabularies.md` called it served. One
                // `avenrun` feeds both this file and `sysinfo.loads`, the way
                // Linux's `loadavg_proc_show` and `do_sysinfo` share
                // `get_avenrun` - measured on the host
                // (the p.c probe) as `1.94` beside
                // `loads[0] = 127456`, one fixed-point value printed two ways
                // (`docs/notes/` §6.98).
                let [one, five, fifteen] = crate::sched::loadavg::AVENRUN.get();
                let (one_int, one_frac) = crate::sched::loadavg::hundredths(one);
                let (five_int, five_frac) = crate::sched::loadavg::hundredths(five);
                let (fifteen_int, fifteen_frac) = crate::sched::loadavg::hundredths(fifteen);
                alloc::format!(
                    "{one_int}.{one_frac:02} {five_int}.{five_frac:02} {fifteen_int}.{fifteen_frac:02} {}/{} {}\n",
                    runnable_count(),
                    thread_count(),
                    newest
                )
            }),
        );
        self.root
            .add("partitions", NodeKind::File, file(partitions));
        // `/proc/diskstats`: what each block device has done. Its readers
        // (`iostat`, `node_exporter`) parse the fields, and the file is also the
        // only way a session can watch the disk's in-flight count — the counter
        // pair landed in `feat(blk)` and had no user-space door until this one.
        self.root.add("diskstats", NodeKind::File, file(diskstats));
        // `/proc/modules`: what is loaded here, which is nothing.
        //
        // Not a stub. This kernel has no loadable modules - every driver is
        // compiled into the image - and an empty file is how that fact is said
        // in the shape the reader expects. `lsmod` prints its header and no rows,
        // exactly as it does on a Linux built with no modules; an *absent* file
        // is an error the caller has to special-case instead, which is what it
        // was. Nor is a file that says "cannot tell you" better: the difference
        // between "none" and "unknown" is the whole value of the file.
        self.root.add("modules", NodeKind::File, file(String::new));
        // `/proc/stat`: the machine's counters, and not a stand-in for them.
        //
        // This file used to print the machine's **uptime in seconds** as the
        // `cpu` line's user field, with `intr 0` and `ctxt 0` below it and no
        // `btime`, `processes`, `procs_running` or `procs_blocked` line at all.
        // Every reader of this file (`vmstat`, `top`, `sar`, every exporter)
        // takes those fields as counters and does arithmetic on the deltas, so
        // a minute of uptime read back as ten thousand times the CPU time the
        // machine had spent, and the missing lines were a reader's parse error.
        // The shape below is Linux's, measured on the host (the s.c probe, `§6.100`): ten `cpu` columns, one `cpuN` line per CPU, `ctxt`,
        // `btime`, `processes`, `procs_running`, `procs_blocked`.
        //
        // Five of those ten columns are what this kernel actually counts
        // (user, nice, system, idle, iowait - `sched::cpustat`); the rest are
        // printed as zero because the dimensions themselves are not accounted
        // here, which the module header states and `docs/ROADMAP.md` names as a
        // gap. The `intr` line carries the machine's **total**, counted at each
        // hardware-IRQ entry (`hal::interrupts_taken`); its per-source tail is
        // absent rather than a list of zeros, because this kernel counts a
        // total and not a vector table - and a zero list there would claim no
        // interrupt had ever been taken, the one kind of lie `AGENTS.md` §3
        // forbids.
        // `cpuN` lines: one per core the machine brought up, which is what
        // `nproc --all` and `os.cpu_count()` count. Their fields are the core's
        // own ticks (`sched::cpustat` charges the core that took the tick), and
        // the aggregate line is the sum of them - so a monitor that adds the
        // per-core lines back up lands on the `cpu` line, as on Linux.
        self.root.add(
            "stat",
            NodeKind::File,
            file(|| {
                let counters = crate::sched::cpustat::counters();
                let cpu = alloc::format!(
                    "{} {} {} {} {} 0 0 0 0 0",
                    counters.user,
                    counters.nice,
                    counters.system,
                    counters.idle,
                    counters.iowait
                );
                let mut per_core = alloc::string::String::new();
                let mut cores = [0u32; crate::percpu::MAX_CPUS];
                let n = crate::smp::ids(&mut cores);
                for &core in &cores[..n] {
                    let (user, nice, system, idle, iowait) =
                        crate::sched::cpustat::core_ticks(core as usize);
                    let _ = core::fmt::Write::write_fmt(
                        &mut per_core,
                        format_args!(
                            "cpu{core} {user} {nice} {system} {idle} {iowait} 0 0 0 0 0\n"
                        ),
                    );
                }
                #[cfg(target_os = "none")]
                let interrupts = crate::hal::interrupts_taken();
                // The host has no kernel interrupts to count: the file is
                // rendered for its unit tests, and there is no machine under
                // them. Zero is what "none taken" honestly is there.
                #[cfg(not(target_os = "none"))]
                let interrupts = 0u64;
                alloc::format!(
                    "cpu  {cpu}\n{per_core}intr {}\nctxt {}\nbtime {}\nprocesses {}\nprocs_running {}\nprocs_blocked {}\n",
                    interrupts,
                    counters.switches,
                    boot_seconds(),
                    counters.tasks,
                    runnable_count(),
                    blocked_count(),
                )
            }),
        );
        // Every device the kernel has registered, split the way a reader of
        // `/proc/devices` expects: character devices first, then block. It is
        // what a `ls -l /dev` cross-references a device number against, and
        // what tells a tool whether a major number is a char device or a disk.
        self.root.add(
            "devices",
            NodeKind::File,
            file(|| {
                let mut out = String::from("Character devices:\n");
                for (name, major) in [("mem", 1u32), ("tty", 4), ("ttyS", 4), ("misc", 10)] {
                    out.push_str(&alloc::format!("{major} {name}\n"));
                }
                out.push_str("\nBlock devices:\n");
                out.push_str("254 virtblk\n");
                out
            }),
        );

        // `/proc/sys`: the knobs. `sysctl -a` walks this tree, and OpenRC's
        // `sysctl` service writes into it at boot - a tree that is absent is
        // a service that fails on every entry in /etc/sysctl.conf, not one
        // that quietly does nothing.
        let sys = sys_dir();
        let kernel = sys_dir();
        // The three `uname` answers that live here rather than in /proc: a
        // program asking what it is running on reads these, and they have to
        // agree with what `uname(2)` said or the two disagree about the
        // machine.
        kernel.add("ostype", NodeKind::File, file(|| String::from("Linux\n")));
        kernel.add(
            "osrelease",
            NodeKind::File,
            file(|| alloc::format!("{}\n", env!("CARGO_PKG_VERSION"))),
        );
        kernel.add(
            "version",
            NodeKind::File,
            file(|| String::from("#1 SMP PREEMPT mpos\n")),
        );
        kernel.add(
            "hostname",
            NodeKind::File,
            // Read back with the newline every sibling sysctl ends in, and
            // written under the same 64-byte cap `sethostname(2)` enforces:
            // one fact, two doors, one rule - a name the file accepted and
            // `uname` then truncated would be two facts wearing one label.
            ctl(
                || alloc::format!("{}\n", hostname()),
                |name| {
                    // On Linux this write is gated by the file's own mode
                    // (`/proc/sys/kernel/*` is 0644), and procfs here keeps no
                    // modes to *enforce* - it reports each node's own word
                    // (this file's is 0644, matching Linux's) but polices
                    // nothing, so the capability the adjacent syscall checks is
                    // checked here too, and a non-root writer is refused by the
                    // door as well as by `sethostname(2)`.
                    // `EACCES` is Linux's answer for this door, and it is what
                    // `VfsError::Access` carries. `current_owner` is the
                    // effective id, which is the one a capability is about.
                    if crate::sched::current_owner().0 != 0 {
                        return Err(VfsError::Access);
                    }
                    if name.len() > 64 {
                        return Err(VfsError::Invalid);
                    }
                    set_hostname(name);
                    Ok(())
                },
            ),
        );
        kernel.add(
            "domainname",
            NodeKind::File,
            // The hostname's twin, and under the same rule: the file reports
            // what `uname` reports, and a write is the same 64-byte-capped set
            // `setdomainname(2)` performs. It used to hardcode `(none)` on the
            // read *and* drop the write, which left `setdomainname(2)` with no
            // observable effect through any door at all - the call stored a name
            // nothing could see.
            ctl(
                || alloc::format!("{}\n", domainname()),
                |name| {
                    // The hostname's rule, for the hostname's reason.
                    if crate::sched::current_owner().0 != 0 {
                        return Err(VfsError::Access);
                    }
                    if name.len() > 64 {
                        return Err(VfsError::Invalid);
                    }
                    set_domainname(name);
                    Ok(())
                },
            ),
        );
        kernel.add(
            "pid_max",
            NodeKind::File,
            file(|| alloc::format!("{}\n", max_pids())),
        );
        kernel.add(
            "threads-max",
            NodeKind::File,
            file(|| alloc::format!("{}\n", max_pids())),
        );
        kernel.add(
            "ngroups_max",
            NodeKind::File,
            file(|| String::from("65536\n")),
        );
        // The knobs OpenRC's sysctl service writes on every boot. Neither
        // policy has machinery behind it here - no panic-timeout and no bpf
        // syscall at all - so each answers its Linux default and accepts the
        // write; see `stub`.
        kernel.add("panic", NodeKind::File, stub("0"));
        kernel.add("unprivileged_bpf_disabled", NodeKind::File, stub("2"));
        kernel.add("random", NodeKind::Dir, random_dir());
        kernel.add("pty", NodeKind::Dir, pty_dir());
        sys.add("kernel", NodeKind::Dir, kernel);
        // `/proc/sys/fs`: the two hardening link guards. mpos's path
        // resolution does not follow symlinks in the sticky-world-writable
        // sense these knobs toggle, so the defaults are reported and writes
        // accepted, but nothing re-checks on the kernel's side.
        let fs_knobs = sys_dir();
        fs_knobs.add("protected_hardlinks", NodeKind::File, stub("1"));
        fs_knobs.add("protected_symlinks", NodeKind::File, stub("1"));
        // `/proc/sys/fs/mount-max`: the per-namespace mount ceiling the table
        // enforces, Linux's own name and default (100 000). A write below what
        // is already mounted keeps those mounts and refuses the next with
        // `ENOSPC`, which is the answer Linux's bug reports name.
        fs_knobs.add(
            "mount-max",
            NodeKind::File,
            ctl(
                || alloc::format!("{}\n", crate::vfs::mount::mount_max()),
                |text: &str| sysctl_count(text).map(crate::vfs::mount::set_mount_max),
            ),
        );
        // `/proc/sys/fs/mount-max-bytes`: the **machine's** mount-record store.
        // `mount-max` bounds one namespace and every namespace has a table, so
        // this is the number the per-namespace one multiplies into; a record is
        // charged its size and its names, and a copy charges every record it
        // carries. The file may lower the ceiling to make the bound testable
        // and tighten it for an operator; a write above the built-in bound is
        // refused, because raising it re-opens the allocation path the bound
        // exists to close. A named divergence: Linux has no machine-wide mount
        // ceiling and relies on its OOM killer.
        fs_knobs.add(
            "mount-max-bytes",
            NodeKind::File,
            ctl(
                || alloc::format!("{}\n", crate::vfs::mount::mount_budget_ceiling()),
                |text: &str| {
                    let value = sysctl_count(text)?;
                    if crate::vfs::mount::set_mount_budget_ceiling(value) {
                        Ok(())
                    } else {
                        Err(VfsError::Invalid)
                    }
                },
            ),
        );
        // `mount-bytes`: how much of the machine's mount store is live - the
        // read-only companion `file-nr` is to `file-max`, so a reader (and the
        // pin) can see a mount's charge added and an unmount's returned without
        // knowing the record's size.
        fs_knobs.add(
            "mount-bytes",
            NodeKind::File,
            file(|| alloc::format!("{}\n", crate::vfs::mount::mount_budget_used())),
        );
        // `/proc/sys/fs/file-max`: the machine-wide live-description ceiling,
        // Linux's own knob. `file-nr` is its read-only companion: Linux's
        // three fields are allocated, the number of unused-but-allocated
        // handles (zero here, because a description is built only when an
        // open takes one), and the ceiling.
        fs_knobs.add(
            "file-max",
            NodeKind::File,
            ctl(
                || alloc::format!("{}\n", crate::vfs::file::file_max()),
                |text: &str| sysctl_count(text).map(crate::vfs::file::set_file_max),
            ),
        );
        fs_knobs.add(
            "file-nr",
            NodeKind::File,
            file(|| {
                alloc::format!(
                    "{} 0 {}\n",
                    crate::vfs::file::open_file_count(),
                    crate::vfs::file::file_max()
                )
            }),
        );
        // `/proc/sys/fs/epoll/max_user_watches`: the machine-wide interest-list
        // ceiling. Linux derives its default from memory; this kernel's is a
        // fixed 65 536 entries, because each one is a kernel-heap `Arc` plus
        // scalars and the heap answers pressure by stopping.
        fs_knobs.add("epoll", NodeKind::Dir, {
            let epoll = sys_dir();
            epoll.add(
                "max_user_watches",
                NodeKind::File,
                ctl(
                    || alloc::format!("{}\n", crate::vfs::epoll::max_user_watches()),
                    |text: &str| sysctl_count(text).map(crate::vfs::epoll::set_max_user_watches),
                ),
            );
            epoll
        });
        // `/proc/sys/fs/mqueue/queues_max`: Linux's ceiling on live POSIX
        // message queues. `msg_max` and `msgsize_max` remain named constants
        // in `mqueue` rather than files (the module header records why); this
        // one is the store's count, so it is the knob that must move when the
        // store is full.
        fs_knobs.add("mqueue", NodeKind::Dir, {
            let mqueue = sys_dir();
            mqueue.add(
                "queues_max",
                NodeKind::File,
                ctl(
                    || alloc::format!("{}\n", crate::vfs::mqueue::queues_max()),
                    |text: &str| sysctl_count(text).map(crate::vfs::mqueue::set_queues_max),
                ),
            );
            mqueue
        });
        // `/proc/sys/fs/inotify`: the three ceilings the `inotify` code
        // itself enforces, unlike the stubs above - the queue's cap, the
        // instance cap and the watch cap all read these numbers, so a write
        // changes what the next allocation answers. Measured on a current
        // host (the r.c probe, Linux 7.2.14): root's write is
        // accepted (`EACCES` for anyone else, the file is `0644`), `abc`,
        // `-1` and `2147483648` are each `EINVAL` with the value untouched,
        // and `max_user_watches = 3` makes the next `inotify_add_watch`
        // answer `ENOSPC` while `max_user_instances = 1` makes the next
        // `inotify_init1` answer `EMFILE`. `0` is accepted and means "none at
        // all", which is why the enforcement compares `>=`. One divergence is
        // named rather than hidden: Linux counts watches per *user*, this
        // kernel per descriptor, because the machine has one user.
        fs_knobs.add("inotify", NodeKind::Dir, {
            let inotify = sys_dir();
            inotify.add(
                "max_queued_events",
                NodeKind::File,
                ctl(
                    || alloc::format!("{}\n", crate::vfs::inotify::max_queued_events()),
                    |text| sysctl_count(text).map(crate::vfs::inotify::set_max_queued_events),
                ),
            );
            inotify.add(
                "max_user_instances",
                NodeKind::File,
                ctl(
                    || alloc::format!("{}\n", crate::vfs::inotify::max_instances()),
                    |text| sysctl_count(text).map(crate::vfs::inotify::set_max_instances),
                ),
            );
            inotify.add(
                "max_user_watches",
                NodeKind::File,
                ctl(
                    || alloc::format!("{}\n", crate::vfs::inotify::max_watches()),
                    |text| sysctl_count(text).map(crate::vfs::inotify::set_max_watches),
                ),
            );
            inotify
        });
        sys.add("fs", NodeKind::Dir, fs_knobs);
        // `/proc/sys/user`: Linux's per-user namespace ceilings. This kernel
        // has one user, so these files are the machine's ceilings rather than a
        // uid's - a named divergence. `max_user_namespaces` counts creations
        // (the object's last drop is a leaf crate's, so a successful creation
        // is never returned) and defaults to 1024; `max_net_namespaces` is the
        // registry's own ceiling and defaults to 64 rather than Linux's 0
        // ("unlimited"), because both stores are ones this kernel must bound.
        // `max_ipc_namespaces` and `max_mnt_namespaces` are the counts of
        // **live** namespace objects, defaulting to 64 each: Linux's own
        // ucounts are live too (measured through both doors and by closing a
        // descriptor), but its defaults are memory-derived and far past what
        // this kernel's per-namespace tables and mount records can hold.
        let user = sys_dir();
        user.add(
            "max_user_namespaces",
            NodeKind::File,
            ctl(
                || alloc::format!("{}\n", crate::vfs::ns::user_namespace_max()),
                |text: &str| sysctl_count(text).map(crate::vfs::ns::set_user_namespace_max),
            ),
        );
        user.add(
            "max_net_namespaces",
            NodeKind::File,
            ctl(
                || alloc::format!("{}\n", crate::vfs::ns::net_namespace_max()),
                |text: &str| sysctl_count(text).map(crate::vfs::ns::set_net_namespace_max),
            ),
        );
        user.add(
            "max_ipc_namespaces",
            NodeKind::File,
            ctl(
                || alloc::format!("{}\n", crate::vfs::ns::ipc_namespace_max()),
                |text: &str| sysctl_count(text).map(crate::vfs::ns::set_ipc_namespace_max),
            ),
        );
        user.add(
            "max_mnt_namespaces",
            NodeKind::File,
            ctl(
                || alloc::format!("{}\n", crate::vfs::ns::mnt_namespace_max()),
                |text: &str| sysctl_count(text).map(crate::vfs::ns::set_mnt_namespace_max),
            ),
        );
        // The live count, as `file-nr` is to `file-max` - and a named
        // divergence, because Linux's `/proc/sys/user` lists only ceilings. A
        // monitor (and the ceiling's pin) needs to see that the number the
        // ceiling governs is a live set: a closed descriptor returns a place,
        // and a task's exit returns every place it held.
        user.add(
            "nr_mnt_namespaces",
            NodeKind::File,
            file(|| alloc::format!("{}\n", crate::vfs::ns::mnt_namespace_count())),
        );
        sys.add("user", NodeKind::Dir, user);
        // `/proc/sys/vm`: the one knob in this tree whose number the kernel
        // *asks*. `max_map_count` is the ceiling the `mmap` handler reads
        // (`vma_count_reached`), so a write here changes what the next `mmap`
        // answers - measured on Linux 7.2.11 first (the p2.c probe):
        // root-only (an unprivileged open for write is `EACCES`, 13), `0` and
        // any number up to `INT_MAX` accepted, `abc`/`-1`/`2147483648` each
        // `EINVAL` with the value untouched, and a write *below* the count a
        // process already holds leaving those mappings alive. Nothing else
        // under `/proc/sys/vm` exists here yet, and an absent file answers
        // `ENOENT` - which is what Linux's own answer is for a knob a kernel
        // does not carry.
        let vm = sys_dir();
        vm.add(
            "max_map_count",
            NodeKind::File,
            ctl(
                || alloc::format!("{}\n", crate::mm::vma::max_map_count()),
                |text: &str| {
                    let value = text.trim();
                    if value.is_empty() || !value.bytes().all(|b| b.is_ascii_digit()) {
                        return Err(VfsError::Invalid);
                    }
                    let count: usize = value.parse().map_err(|_| VfsError::Invalid)?;
                    if count > i32::MAX as usize {
                        return Err(VfsError::Invalid);
                    }
                    crate::mm::vma::set_max_map_count(count);
                    Ok(())
                },
            ),
        );
        sys.add("vm", NodeKind::Dir, vm);
        // `/proc/sys/net`: the per-protocol and per-interface knobs. The
        // network stack here is smoltcp with no sysctl surface, so every one
        // of these is a `stub` - the Linux default as the answer, the write
        // accepted, and no packet ever consults it.
        sys.add("net", NodeKind::Dir, sysnet_dir());
        self.root.add("sys", NodeKind::Dir, sys);

        // `/proc/net`: the socket table `ss`/`netstat` read. `tcp` lists the
        // TCP endpoints (with their state byte), `udp` the datagram ones; both
        // resolve through the registry into the `NetRow` shape the formatter
        // turns into the kernel's `local_address:port rem_address:port` text.
        let net = dir();
        net.add("tcp", NodeKind::File, file(|| format_net(&net_rows(true))));
        net.add("udp", NodeKind::File, file(|| format_net(&net_rows(false))));
        net.add("route", NodeKind::File, file(route_table_text));
        // The per-interface counters. §10.4's instrument reads through this
        // door - Linux's own one, so no private protocol was needed for it.
        net.add("dev", NodeKind::File, file(net_dev_text));
        self.root.add("net", NodeKind::Dir, net);

        // `/proc/sysvipc/shm`: the segment table `ipcs` renders, in the kernel's
        // own column layout. Measured off a current host - the header line and
        // every column's width, including the two 22-wide right-hand counters -
        // because a reader splits the line rather than parsing names
        // (`docs/notes/probes/probe_shm_perm.c`; `docs/notes/` §6.13).
        let sysvipc = dir();
        sysvipc.add("shm", NodeKind::File, file(sysvipc_shm_text));
        sysvipc.add("sem", NodeKind::File, file(sysvipc_sem_text));
        sysvipc.add("msg", NodeKind::File, file(sysvipc_msg_text));
        self.root.add("sysvipc", NodeKind::Dir, sysvipc);

        // `/proc/bus/pci`: pciutils' fallback access method, and the one
        // `setpci` writes through. It reads the same device snapshot the
        // sysfs tree is built from, so the two describe one machine.
        self.root.add("bus", NodeKind::Dir, {
            let bus = dir();
            bus.add("pci", NodeKind::Dir, pci_dir());
            bus
        });

        // `/proc/self`: whichever process is reading, which is not knowable
        // when the tree is built - and the shape Linux answers it with is a
        // **link** to that process's number, not a directory that mirrors it.
        // The number is the one this tree *names* the reader by
        // ([`reader_number`], the rule the pid namespace made "the reader's"),
        // so the link and the directory it leads to cannot disagree; a process
        // that has gone answers `NoEntry` from the follow, which is the same
        // thing `ls -l /proc/self` says on Linux for a pid that no longer
        // exists.
        self.root.add(
            "self",
            NodeKind::Symlink,
            link(|| Some(alloc::format!("{}", reader_number(current_pid())))),
        );
        // `/proc/thread-self` is the same idea for the calling *thread*, and
        // exists because a threaded program asking about itself gets a tid,
        // not a pid - `pthread_self` and `gettid` agree with each other and
        // with this, and not with `getpid`.
        self.root.add(
            "thread-self",
            NodeKind::Symlink,
            link(|| {
                Some(alloc::format!(
                    "{}/task/{}",
                    reader_number(current_pid()),
                    reader_number(current_tid())
                ))
            }),
        );
    }
}

/// `/proc/sys/kernel/pty`: how many pseudo-terminals there can be and how
/// many are open.
///
/// `max` is what a library reads before deciding whether it can open another
/// pty; `nr` is how many it thinks are in use. This kernel's devpts has no
/// limit of its own, so `max` reports the number of task slots - the real
/// ceiling, since a pty is driven by whoever opened it - and `nr` counts the
/// descriptors devpts has handed out.
fn pty_dir() -> Arc<ProcDir> {
    let pty = sys_dir();
    pty.add(
        "max",
        NodeKind::File,
        file(|| alloc::format!("{}\n", max_pids())),
    );
    pty.add(
        "nr",
        NodeKind::File,
        file(|| {
            let open = crate::vfs::devpts::open_count();
            alloc::format!("{open}\n")
        }),
    );
    pty
}

/// `/proc/sys/kernel/random`: what entropy tools ask the pool about.
///
/// This kernel has no pool - one ChaCha20 stream, always ready - so these
/// answer in the units the readers expect: `poolsize` in bits (the file
/// Linux 5.18 removed, kept because the seedrng in this image reads it if
/// present and nothing if not), `urandom_min_res_cov` as the creditable
/// fraction, and `boot_id` as one UUID per boot.
fn random_dir() -> Arc<ProcDir> {
    let random = sys_dir();
    random.add("poolsize", NodeKind::File, file(|| String::from("4096\n")));
    random.add(
        "urandom_min_res_cov",
        NodeKind::File,
        file(|| String::from("64\n")),
    );
    random.add("boot_id", NodeKind::File, file(boot_id));
    random
}

/// The one UUID this boot gets, made on first read and never re-rolled:
/// tools correlate events across a boot by it, so two reads of one boot that
/// disagree would be worse than a fixed string. Version-4 layout, random
/// body from the kernel's own stream.
fn boot_id() -> String {
    crate::sync::irq::with(|cs| {
        let mut slot = BOOT_ID.borrow(cs).borrow_mut();
        if slot.is_none() {
            let mut b = [0u8; 16];
            crate::rand::fill(&mut b);
            b[6] = (b[6] & 0x0f) | 0x40;
            b[8] = (b[8] & 0x3f) | 0x80;
            let hex = |bytes: &[u8]| -> String {
                let mut s = String::new();
                for byte in bytes {
                    s.push_str(&alloc::format!("{:02x}", byte));
                }
                s
            };
            *slot = Some(alloc::format!(
                "{}-{}-{}-{}-{}\n",
                hex(&b[0..4]),
                hex(&b[4..6]),
                hex(&b[6..8]),
                hex(&b[8..10]),
                hex(&b[10..16])
            ));
        }
        slot.clone().unwrap_or_default()
    })
}

static BOOT_ID: RefLock<Option<String>> = RefLock::new(None);

/// `/proc/sys/net`: the protocol knobs OpenRC's `/etc/sysctl.conf` writes.
///
/// Two trees per family (`ipv4`, `ipv6`), each with its per-interface `conf`
/// directories - `all` and `default` are the two every distro's sysctl.conf
/// addresses. The values are Linux's shipped defaults and the writes are
/// accepted and ignored (`stub`); smoltcp consults none of them, and neither
/// does anything else here.
fn sysnet_dir() -> Arc<ProcDir> {
    fn conf_dir(keys: &[(&str, &'static str)]) -> Arc<ProcDir> {
        let conf = sys_dir();
        for iface in ["all", "default"] {
            let entry = sys_dir();
            for (name, value) in keys {
                entry.add(name, NodeKind::File, stub(value));
            }
            conf.add(iface, NodeKind::Dir, entry);
        }
        conf
    }

    let net = sys_dir();
    let ipv4 = sys_dir();
    ipv4.add("tcp_syncookies", NodeKind::File, stub("1"));
    ipv4.add("tcp_rfc1337", NodeKind::File, stub("0"));
    // Linux's default is the empty range `1 0` - no group may ping.
    ipv4.add("ping_group_range", NodeKind::File, stub("1 0"));
    ipv4.add(
        "conf",
        NodeKind::Dir,
        conf_dir(&[
            ("rp_filter", "0"),
            ("accept_redirects", "1"),
            ("secure_redirects", "1"),
            ("accept_source_route", "0"),
        ]),
    );
    let ipv6 = sys_dir();
    ipv6.add(
        "conf",
        NodeKind::Dir,
        conf_dir(&[
            ("accept_redirects", "1"),
            ("accept_source_route", "0"),
            ("use_tempaddr", "0"),
        ]),
    );
    net.add("ipv4", NodeKind::Dir, ipv4);
    net.add("ipv6", NodeKind::Dir, ipv6);
    net
}

/// The largest pid there can be: the task table's size, which is where pids
/// come from and therefore the number a tool checking "can there be another
/// one" is actually asking about.
#[cfg(target_os = "none")]
fn max_pids() -> usize {
    crate::sched::MAX_TASKS
}

#[cfg(not(target_os = "none"))]
fn max_pids() -> usize {
    64
}

/// How many threads there are, for `/proc/loadavg`'s "R/n" field.
///
/// Linux's denominator is `nr_threads`, not the process count: the numerator
/// beside it is `nr_running`, which counts threads too, so a process with three
/// busy threads shows `3/n` where `n` is the machine's threads and not its
/// processes. This kernel used to print `1/{processes}` while calling the file
/// served (`docs/notes/` §6.98).
#[cfg(target_os = "none")]
fn thread_count() -> usize {
    crate::sched::task_count()
}

#[cfg(not(target_os = "none"))]
fn thread_count() -> usize {
    1
}

/// How many tasks could run right now, for `/proc/loadavg`'s fourth field.
///
/// Linux's `nr_running`; the denominator beside it is `nr_threads`, which this
/// kernel spells [`process_count`]. The host build has one caller and nothing
/// else, so one is its answer - the same number a machine prints when it has
/// nothing else to run.
#[cfg(target_os = "none")]
fn runnable_count() -> usize {
    crate::sched::runnable_count()
}

#[cfg(not(target_os = "none"))]
fn runnable_count() -> usize {
    1
}

/// The boot instant in epoch seconds, for `/proc/stat`'s `btime`.
///
/// Linux's `btime` is "when the machine booted", and this kernel's wall clock is
/// exactly that anchor plus the ticks since (`hal::boot_epoch` +
/// `ticks / TICK_HZ`), so the anchor itself is the answer - measured on the host
/// as `now - uptime` rounded to the second (`btime=1793942878`, `now=1793998793`,
/// `uptime=55915.27`, `§6.100`). A host build has no RTC, so it says zero, the
/// same answer it gives for uptime.
#[cfg(target_os = "none")]
fn boot_seconds() -> u64 {
    crate::hal::boot_epoch()
}

#[cfg(not(target_os = "none"))]
fn boot_seconds() -> u64 {
    0
}

/// How many tasks are blocked in an uninterruptible wait, for `/proc/stat`'s
/// `procs_blocked` - Linux's `nr_uninterruptible`. The host build's one-process
/// fiction blocks nothing.
#[cfg(target_os = "none")]
fn blocked_count() -> usize {
    crate::sched::blocked_count()
}

#[cfg(not(target_os = "none"))]
fn blocked_count() -> usize {
    0
}

/// The calling thread's id, for `/proc/thread-self`.
#[cfg(target_os = "none")]
fn current_tid() -> usize {
    crate::sched::current().0
}

#[cfg(not(target_os = "none"))]
fn current_tid() -> usize {
    1
}

impl FileSystem for ProcFs {
    fn root(&self) -> Arc<dyn Inode> {
        self.root.clone()
    }

    fn name(&self) -> &'static str {
        "proc"
    }
}

#[cfg(test)]
mod tests {
    use super::{oom_adj_from_score_adj, oom_score_adj_from_adj, oom_score_from};

    /// The two `oom_adj` conversions, against Linux 7.2.14's measured round
    /// trips (the oomadj.c probe).
    ///
    /// Three facts, each a line of the measurement: `oom_score_adj` 200 reads
    /// back as `oom_adj` 3 (`200 * 15 / 1000`); a write of `15` lands on `1000`
    /// exactly (`15 * 1000 / 15`); and `-17` is the **sentinel**, mapping to the
    /// floor `-1000` rather than through the multiplication - which would give
    /// `-1133`, a number the modern scale does not have. A renderer that treated
    /// the ends like the middle would print `-17` only for `-1000` by accident
    /// and a nonsense `oom_adj` for every other floor value.
    #[test]
    fn the_oom_adj_conversions_are_linuxs_measured_round_trips() {
        assert_eq!(oom_adj_from_score_adj(200), 3);
        assert_eq!(oom_score_adj_from_adj(15), 1000);
        // The sentinel pair, both directions.
        assert_eq!(oom_score_adj_from_adj(-17), -1000);
        assert_eq!(oom_adj_from_score_adj(-1000), -17);
        // The rest of the scale is the plain multiply, truncating as C does.
        assert_eq!(oom_score_adj_from_adj(-1), -66);
        assert_eq!(oom_adj_from_score_adj(-66), -0);
        assert_eq!(oom_score_adj_from_adj(0), 0);
        // A value the modern file can hold but the old scale cannot represent
        // exactly reads back to the nearest step, never as a sentinel.
        assert_eq!(oom_adj_from_score_adj(999), 14);
    }

    /// `/proc/<pid>/oom_score` is the resident proportion plus the adjustment,
    /// and the relations are the claim rather than any absolute number.
    ///
    /// Measured on the host first (the m.c probe, Linux 7.2.14):
    /// the file reads a decimal plus one newline, is `0444`, refuses a
    /// write-open with `EACCES`, reads `800` at `oom_score_adj` 200 and `1333`
    /// at `1000` at a fixed small resident set (a step of two thirds of the
    /// adjustment, and past the top of the scale), and `800 -> 804` when 256
    /// MiB more became resident. Two of those are the host's own arithmetic and
    /// cannot be this kernel's: its total is machine-sized, and it has no swap
    /// or page-table term. What both can keep is the shape pinned here - the
    /// thousandths proportion, the adjustment added on the same scale by
    /// exactly itself where nothing clamps, a larger resident set scoring
    /// higher, and the two ends at `0` and `1000`.
    #[test]
    fn the_oom_score_is_the_resident_proportion_plus_the_adjustment() {
        // A machine of 1000 pages, so the proportion is the resident count in
        // thousandths and the arithmetic is visible.
        assert_eq!(oom_score_from(0, 1000, 0), 0);
        assert_eq!(oom_score_from(500, 1000, 0), 500);
        assert_eq!(oom_score_from(1000, 1000, 0), 1000);

        // The adjustment moves the score by exactly itself wherever the result
        // stays inside the scale - the relation the host's measurement could
        // not give (its step was two thirds of the adjustment).
        for rss in [0usize, 7, 250, 600, 900] {
            for adj in [-400, -1, 0, 1, 400] {
                let want = (oom_score_from(rss, 1000, 0) + adj).clamp(0, 1000);
                assert_eq!(oom_score_from(rss, 1000, adj), want, "rss {rss}, adj {adj}");
            }
        }

        // A larger resident set scores higher...
        assert!(oom_score_from(600, 1000, 0) > oom_score_from(100, 1000, 0));
        // ...and the scale's ends are Linux's clamp.
        assert_eq!(oom_score_from(900, 1000, -1000), 0);
        assert_eq!(oom_score_from(900, 1000, 1000), 1000);
        // A machine whose allocator has counted no frames yet must not divide
        // by zero: the proportion is nothing and the adjustment still reads.
        assert_eq!(oom_score_from(500, 0, 250), 250);
    }

    /// A generated file read in chunks stays one snapshot.
    ///
    /// The file is not a constant: `/proc/<pid>/maps` grows when the process
    /// maps a page, and std's `read_to_end` starts with a 32-byte buffer, so an
    /// implementation that re-rendered on every `read_at` applied the next
    /// chunk's offset to different text. Measured on a guest: one `rw-s` span
    /// printed twice in the file's own output (`docs/notes/` §6.68). A read
    /// from zero is a fresh open and re-renders; the chunks after it do not.
    #[test]
    fn a_chunked_read_of_a_generated_file_keeps_one_snapshot() {
        let calls = Arc::new(AtomicU64::new(0));
        let counter = Arc::clone(&calls);
        let node = file(move || {
            if counter.fetch_add(1, Ordering::SeqCst) == 0 {
                String::from("AAAA\n")
            } else {
                String::from("AAAA\nBBBB\n")
            }
        });

        let mut head = [0u8; 5];
        assert_eq!(node.read_at(0, &mut head).unwrap(), 5);
        assert_eq!(&head, b"AAAA\n");

        // The second chunk continues the snapshot the first read produced, not
        // the longer file the generator would answer if asked again.
        let mut tail = [0u8; 16];
        assert_eq!(node.read_at(5, &mut tail).unwrap(), 0);
        assert_eq!(calls.load(Ordering::SeqCst), 1);

        // Reading from zero again is a fresh open and sees the new content.
        let mut again = [0u8; 16];
        let read = node.read_at(0, &mut again).unwrap();
        assert_eq!(&again[..read], b"AAAA\nBBBB\n");
    }

    /// A generated file whose body is not text is served byte for byte.
    ///
    /// `/proc/<pid>/auxv` is the one node of that shape: its body is the
    /// native-endian `(u64, u64)` pairs the initial stack carries, and a value
    /// with a byte like `0x80` in it is not valid UTF-8, so a text generator
    /// could not carry the file at all (`docs/notes/` §6.136). This asserts the
    /// node's own plumbing rather than a formatting rule: the bytes come out as
    /// they went in, the mode is Linux's `0400`, and the size it reports is the
    /// zero a generated file reports.
    #[test]
    fn a_file_whose_body_is_not_text_is_served_byte_for_byte() {
        let body = alloc::vec![0x80u8, 0x00, 0xff, 0xfe, 0x7f, 0x00, 0x00, 0x00];
        let node = memory_file({
            let body = body.clone();
            move || crate::sched::TaskMemory::Bytes(body.clone())
        });
        assert_eq!(node.mode(), 0o400);
        assert_eq!(node.metadata().size, 0);

        let mut head = [0u8; 4];
        assert_eq!(node.read_at(0, &mut head).unwrap(), 4);
        assert_eq!(&head, &body[..4]);

        // A chunk that starts past zero continues the snapshot the first read
        // made - the same rule every generated file here follows.
        let mut tail = [0u8; 8];
        assert_eq!(node.read_at(4, &mut tail).unwrap(), 4);
        assert_eq!(&tail[..4], &body[4..]);

        // And past the end is a short read of nothing, not a panic.
        let mut beyond = [0u8; 4];
        assert_eq!(node.read_at(16, &mut beyond).unwrap(), 0);
    }

    /// `/proc/diskstats`' columns, byte for byte: the widths are Linux's
    /// measured ones and the field order is what a parser walks, so a rendering
    /// that drifts is a file whose readers silently mis-read every number after
    /// the drift. The device has done one 1024-byte read (`2` sectors) and one
    /// write, and the columns that are always zero here are asserted zero.
    #[test]
    fn the_diskstats_row_is_linuxs_twenty_fields() {
        let dev = crate::blk::DeviceStats {
            name: String::from("vda"),
            major: 254,
            minor: 0,
            counters: crate::blk::Counters {
                reads: 7,
                sectors_read: 16,
                ms_reading: 3,
                writes: 5,
                sectors_written: 8,
                ms_writing: 4,
                in_flight: 1,
                ms_doing_io: 7,
                flushes: 2,
                ms_flushing: 1,
            },
        };
        let text = super::diskstats_text(&[dev]);
        assert_eq!(
            text,
            " 254       0 vda 7 0 16 3 5 0 8 4 1 7 7 0 0 0 0 2 1\n"
        );
        assert_eq!(text.split_whitespace().count(), 20);
    }

    /// `/proc/uptime`'s two columns are Linux's `%lu.%02lu` shape, byte for
    /// byte. The zero-padding is the whole point: a fraction of four
    /// centiseconds printed as `S.4` is parsed by `atof` as `S + 0.4 s`, not
    /// Linux's `S.04` (`S + 0.04 s`). §6.126 measures the 360 ms error that
    /// mis-read put into `t-starttime`'s bracket, and the old rendering also
    /// printed a literal `0.0` for the idle column this kernel actually
    /// counts. Both columns, every boundary of the two-digit fraction, and the
    /// trailing newline are pinned here rather than in a booted machine: the
    /// widths are a rendering fact, and this function is host-compiled.
    #[test]
    fn the_timers_file_is_linuxs_four_lines_with_the_subject_translated() {
        use crate::abi::{TIMER_NOTIFY_NONE, TIMER_NOTIFY_SIGNAL, TIMER_NOTIFY_THREAD, TimerLine};
        let lines = [
            TimerLine {
                id: 5,
                signo: 0,
                value: 0,
                kind: TIMER_NOTIFY_NONE,
                subject: 7,
                clock_word: 1,
            },
            TimerLine {
                id: 4,
                signo: 34,
                value: 0,
                kind: TIMER_NOTIFY_SIGNAL,
                subject: 7,
                clock_word: -6,
            },
            TimerLine {
                id: 0,
                signo: 10,
                value: 0xdead,
                kind: TIMER_NOTIFY_SIGNAL,
                subject: 7,
                clock_word: 0,
            },
            TimerLine {
                id: 9,
                signo: 12,
                value: 0,
                kind: TIMER_NOTIFY_THREAD,
                subject: 11,
                clock_word: 1,
            },
        ];
        // The reader's namespace maps slots to its own numbers: 7 is its pid 1.
        let text = timers_text(&lines, |slot| if slot == 7 { 1 } else { 1000 + slot });
        assert_eq!(
            text,
            "ID: 5\n\
             signal: 0/0000000000000000\n\
             notify: none/pid.1\n\
             ClockID: 1\n\
             ID: 4\n\
             signal: 34/0000000000000000\n\
             notify: signal/pid.1\n\
             ClockID: -6\n\
             ID: 0\n\
             signal: 10/000000000000dead\n\
             notify: signal/pid.1\n\
             ClockID: 0\n\
             ID: 9\n\
             signal: 12/0000000000000000\n\
             notify: signal/tid.1011\n\
             ClockID: 1\n"
        );
        // A process with no timers reads an *empty* file, not a blank line.
        assert_eq!(timers_text(&[], |slot| slot), "");
    }

    #[test]
    fn uptime_is_two_zero_padded_columns_and_a_real_idle_number() {
        assert_eq!(super::uptime_line(5, 4, 304616, 14), "5.04 304616.14\n");
        assert_eq!(super::uptime_line(5, 40, 304616, 14), "5.40 304616.14\n");
        // The fraction's low end is the case the old `{centis}` lost: 4 and 0
        // are one digit in decimal, and both must still occupy two columns.
        assert_eq!(super::uptime_line(0, 0, 0, 0), "0.00 0.00\n");
        assert_eq!(super::uptime_line(9, 9, 9, 9), "9.09 9.09\n");
        // The high end must not grow a third digit, and 99 centiseconds is the
        // last value a `TICK_HZ` division can produce before the second rolls.
        assert_eq!(super::uptime_line(1, 99, 2, 99), "1.99 2.99\n");
        let text = super::uptime_line(7, 7, 8, 8);
        let mut columns = text.trim_end().split_whitespace();
        let up = columns.next().unwrap();
        let idle = columns.next().unwrap();
        assert!(columns.next().is_none());
        assert_eq!(up.split_once('.').unwrap().1.len(), 2);
        assert_eq!(idle.split_once('.').unwrap().1.len(), 2);
        assert!(text.ends_with('\n'));
    }

    use super::*;

    /// The renderers answer `VfsResult`, because a body whose size a program
    /// steers has to be able to carry the machine's refusal. The fixtures below
    /// are a handful of lines, so a test that is about the *text* unwraps that
    /// answer once here instead of at every call site.
    fn format_maps(lines: &[MapLine]) -> String {
        crate::vfs::procfs::format_maps(lines).expect("a fixture's body fits in the machine")
    }

    fn format_smaps(lines: &[SmapsLine]) -> String {
        crate::vfs::procfs::format_smaps(lines).expect("a fixture's body fits in the machine")
    }

    fn format_numa_maps(lines: &[SmapsLine]) -> String {
        crate::vfs::procfs::format_numa_maps(lines).expect("a fixture's body fits in the machine")
    }

    fn format_smaps_rollup(lines: &[SmapsLine]) -> String {
        crate::vfs::procfs::format_smaps_rollup(lines)
            .expect("a fixture's body fits in the machine")
    }

    /// `/proc/<pid>/fd/<N>`'s own permission bits come from the direction its
    /// descriptor was opened in, and the three directions are the three words
    /// measured on a current host (`docs/notes/probes/probe_proclink_mode.c`).
    #[test]
    fn an_fd_links_own_mode_is_the_direction_it_was_opened_in() {
        use crate::vfs::file::{ACC_RDONLY, ACC_RDWR, ACC_WRONLY};
        assert_eq!(fd_link_mode(ACC_RDONLY), 0o500);
        assert_eq!(fd_link_mode(ACC_WRONLY), 0o300);
        assert_eq!(fd_link_mode(ACC_RDWR), 0o700);
        // The two halves are bits, so the both-ways word is their union rather
        // than a third value - the shape a socketpair's end reports.
        assert_eq!(fd_link_mode(ACC_RDONLY) | fd_link_mode(ACC_WRONLY), 0o700);
    }

    /// `/proc/<pid>/stat`'s field 38 is the signal this task's death reports,
    /// and a **thread**'s is `-1` - a number no signal byte can carry, and the
    /// reason the field is signed. Measured whole on a current host
    /// (`docs/notes/probes/probe_exit_signal_field.c`, Linux 7.2.11): `17` for a
    /// `fork`'s child, `0` for a raw `clone(0)` child, `15` for a
    /// `clone(SIGTERM)` child, `-1` for a thread, and the leader of a threaded
    /// process keeps its own byte.
    ///
    /// The `-1` is the *rendering*'s and not the storage's here, because this
    /// kernel's threads store `SIGCHLD` on purpose (its group's `Retired` must
    /// not be readable as a "clone" child's) - which is what makes the rule
    /// worth a test that needs no machine under it.
    #[test]
    fn a_tasks_exit_signal_field_is_its_byte_or_minus_one_for_a_thread() {
        assert_eq!(exit_signal_field(17, false), 17, "a fork's child");
        assert_eq!(exit_signal_field(0, false), 0, "a clone(0) child");
        assert_eq!(exit_signal_field(15, false), 15, "a clone(SIGTERM) child");
        assert_eq!(
            exit_signal_field(17, true),
            -1,
            "a thread, whatever byte its creation passed"
        );
        assert_eq!(exit_signal_field(0, true), -1);
    }

    /// `/proc/<pid>/stat`'s CPU fields carry the numbers the timer interrupt
    /// charged, and *which* numbers fields 14 and 15 carry is Linux's `whole`
    /// flag: the group's for `/proc/<pid>/stat` and a thread's `/proc/<tid>/stat`,
    /// this thread's own only for `/proc/<pid>/task/<tid>/stat`. Measured on a
    /// current host (the s8.c probe, Linux 7.2.14): field 14
    /// answered `66` USER_HZ ticks (`0.667 s`, the whole group) while the
    /// reading thread's own `RUSAGE_THREAD` was `0.030 s`.
    ///
    /// The kernel's clock is `TICK_HZ` and the field's unit is the ABI's
    /// `USER_HZ` (100), so the scaling is part of the rule and is asserted
    /// here: a raw tick count in field 14 would be a number no `ps` can read.
    #[test]
    fn the_cpu_fields_report_the_group_or_the_thread_as_whole_says() {
        let mut p = process(7, 7, None, 0, 'R');
        // 250 ticks of group user time, 100 of group system, 50/25 of children,
        // and the thread's own pair is different from every one of them.
        p.cpu = (250, 100, 50, 25);
        p.cpu_own = (25, 0);
        assert_eq!(cpu_fields(&p, true), (100, 40, 20, 10));
        assert_eq!(
            cpu_fields(&p, false),
            (10, 0, 20, 10),
            "a thread's own pair, with the group's children beside it"
        );
        // A count below one USER_HZ tick is zero, not rounded up into one -
        // Linux counts completed ticks.
        p.cpu = (2, 0, 0, 0);
        assert_eq!(cpu_fields(&p, true).0, 0);
    }

    /// `vsize` is the address space a process has *mapped*, not the pages it
    /// has touched, and `statm` prints the same two numbers in pages.
    ///
    /// Measured on a current host (the p.c probe, Linux 7.2.14):
    /// mapping 4 MiB with `MAP_ANONYMOUS|MAP_PRIVATE` and touching none of it
    /// moved `/proc/self/statm`'s total from `63` to `1087` while `resident`
    /// stayed `24`; touching it moved `resident` to `1048` with `total`
    /// unchanged. A kernel that formatted `vsize` from the resident count
    /// answered neither question - the number moved only when a page became
    /// present, which is the other field's job.
    ///
    /// The two files are asserted together because they must not disagree:
    /// `stat`'s field 23 is `statm`'s first field times the page size.
    #[test]
    fn the_four_vm_lines_are_four_different_books() {
        // §6.109: `status_of` used to print one number (`rss_pages`, in kB) as
        // all four lines. Four deliberately distinct inputs here - a process
        // that mapped 1024 pages, once held 2048, now has 128 resident and once
        // held 256 - must give four different answers, in Linux's order.
        let facts = VmFacts {
            virtual_pages: 1024,
            rss_pages: 128,
            peak_pages: 2048,
            hwm_frames: 256,
        };
        assert_eq!(vm_lines(facts), (8192, 4096, 1024, 512));

        // After an unmap the two current counts fall back while the two peaks
        // stay: that separation is the fact a single current count cannot
        // answer, and it is what the machine pin asserts on real mappings.
        let after = VmFacts {
            virtual_pages: 128,
            rss_pages: 32,
            peak_pages: 2048,
            hwm_frames: 256,
        };
        assert_eq!(vm_lines(after), (8192, 512, 1024, 128));
    }

    #[test]
    fn a_group_list_is_gids_separated_by_one_space_each() {
        // Measured on a host (the g.c probe): `Groups:\t953 966
        // 992 998 1000 ` - a space after every number, the last included.
        assert_eq!(groups_line(&[]), "");
        assert_eq!(groups_line(&[10]), "10 ");
        assert_eq!(groups_line(&[10, 20, 30]), "10 20 30 ");
    }

    #[test]
    fn a_umask_is_four_octal_digits() {
        // Measured on a host (the p.c probe): `0022` at the
        // default, `0077` after `umask(077)`. Octal, zero padded to four - the
        // kind of notation a field's contract includes and a plausible-looking
        // alternative (hex `0x22` -> `0022`, dec `34`) gets wrong.
        assert_eq!(umask_word(0o022), "0022");
        assert_eq!(umask_word(0o077), "0077");
        assert_eq!(umask_word(0o777), "0777");
        assert_eq!(umask_word(0), "0000");
    }

    #[test]
    fn a_signal_mask_is_sixteen_lowercase_hex_digits() {
        // Measured on a host: `SIGUSR1 | SIGINT | SIGILL` blocked is
        // `000000000000020a` in `/proc/self/status` (the t.c probe).
        assert_eq!(mask_word(0), "0000000000000000");
        assert_eq!(mask_word(0x20a), "000000000000020a");
        // `SIGTERM` is 15, so its bit is `1 << 14` - the pad and the position
        // are what a reader decodes.
        assert_eq!(mask_word(1 << 14), mask_word(0x4000));
        // Uppercase would be a different file: Linux prints lowercase, and a
        // reader that compares the line to its own `%016lx` formatting would
        // silently disagree.
        assert!(mask_word(0xabc).chars().all(|c| !c.is_ascii_uppercase()));
        assert_eq!(mask_word(0xabc).len(), 16);
    }

    #[test]
    fn fd_size_grows_by_the_slot_high_water_and_sigq_keeps_two_books() {
        // §6.110: `FDSize:\t64` and `SigQ:\t0/64` were constants. These two
        // pure functions are the whole rendering rule `status_of` uses, and the
        // inputs are deliberately distinct: a constant in either position
        // answers every one of these the same and fails the assertion.
        assert_eq!(fd_size(0), 64, "a fresh table is floored at 64");
        assert_eq!(fd_size(3), 64, "the standard three descriptors");
        assert_eq!(fd_size(64), 64, "a full first word is still 64");
        assert_eq!(fd_size(65), 128, "the 65th slot doubles it");
        assert_eq!(fd_size(129), 256);
        assert_eq!(fd_size(257), 512);
        assert_eq!(fd_size(513), 1024);
        assert_eq!(fd_size(1001), 1024, "a dup2 to 1000 is still 1024");
        // The two numbers are separate books: swapping them changes the line,
        // and a numerator above the denominator is a real answer after a limit
        // is lowered underneath already-queued signals.
        assert_eq!(sigq_line(0, 16), "0/16");
        assert_eq!(sigq_line(6, 16), "6/16");
        assert_eq!(sigq_line(6, 3), "6/3");
        assert_ne!(sigq_line(3, 16), sigq_line(16, 3));
    }

    #[test]
    fn rsslim_is_the_u64_row_not_a_literal_zero() {
        // §6.111: `stat`'s field 25 was the borrowed `"0"`. These are the three
        // readings the q.c probe took on Linux 7.2.14, and a
        // constant answers all three the same - so this fails without the fix.
        let infinity = crate::abi::RLIM_INFINITY;
        assert_eq!(rsslim_word(infinity), "18446744073709551615");
        assert_eq!(rsslim_word(4 * 1024 * 1024), "4194304");
        assert_eq!(rsslim_word(8 * 1024 * 1024), "8388608");
        assert_ne!(rsslim_word(0), rsslim_word(infinity));
        // A fixture's default is the infinity word, not zero: the host mirror
        // must not invent a ceiling the real row does not have.
        assert_eq!(
            rsslim_word(process(7, 7, None, 0, 'R').rsslim),
            "18446744073709551615"
        );
    }

    #[test]
    fn exit_code_is_the_encoded_status_not_a_literal_zero() {
        // §6.112: `stat`'s field 52 was the borrowed `"0"`. These are the four
        // readings the q.c probe took on Linux 7.2.14, and a
        // constant answers all four the same - so this fails without the fix.
        assert_eq!(exit_code_word(0), "0");
        assert_eq!(exit_code_word(crate::abi::wait_status(42, false)), "10752");
        assert_eq!(exit_code_word(crate::abi::wait_status(-15, false)), "15");
        assert_eq!(exit_code_word(crate::abi::wait_status(-9, false)), "9");
        assert_eq!(exit_code_word(crate::abi::wait_status(-11, true)), "139");
        // The core-dump bit is part of the word, not a separate column: the
        // same `SIGSEGV` without `dumped` is a plain kill.
        assert_eq!(exit_code_word(crate::abi::wait_status(-11, false)), "11");
        assert_ne!(
            exit_code_word(crate::abi::wait_status(-11, true)),
            exit_code_word(crate::abi::wait_status(-11, false))
        );
        // A live fixture has no death and reads `0`, like every live process.
        assert_eq!(exit_code_word(process(7, 7, None, 0, 'R').exit_code), "0");
    }

    /// §6.129: fields 6, 7 and 8 were a `pgid` copy and two borrowed literals
    /// (`"0"`, `"-1"`). The readings this pins are the b.c probe on
    /// Linux 7.2.14, and every one of them is a number a constant cannot be.
    #[test]
    fn stat_prints_the_session_the_encoded_terminal_and_its_foreground() {
        let fields_of = |p: &Process| -> alloc::vec::Vec<alloc::string::String> {
            let line = stat_text(&stat_fields(p, p.tid, true), p.pid);
            line.split(' ')
                .skip(2)
                .map(alloc::string::String::from)
                .collect()
        };

        // No controlling terminal: `0` and `-1`, and a session that is this
        // process's own group (the shell that never unshared).
        let mut p = process(7, 7, None, 0, 'R');
        p.session = 7;
        let f = fields_of(&p);
        assert_eq!(f[5 - 3], "7", "pgrp, field 5");
        assert_eq!(f[6 - 3], "7", "session, field 6");
        assert_eq!(f[7 - 3], "0", "tty_nr, field 7");
        assert_eq!(f[8 - 3], "-1", "tpgid, field 8");

        // A session leader on `/dev/pts/1`: session and group are its own id,
        // the terminal is `34817` (`st_rdev` `0x8801` recoded), and the
        // foreground is its own group.
        let mut leader = process(9, 9, None, 0, 'R');
        leader.session = 9;
        leader.tty_nr = crate::abi::tty_nr(Some((136, 1)));
        leader.terminal_foreground = Some(9);
        let f = fields_of(&leader);
        assert_eq!(f[6 - 3], "9", "session is the leader's own id");
        assert_eq!(f[7 - 3], "34817", "tty_nr is the recoded device id");
        assert_eq!(f[8 - 3], "9", "tpgid");

        // Its grandchild: a *different* group and the *same* session, terminal
        // and foreground - the whole point of the field being the terminal's.
        // `10` is in the same session `9`, group `11`.
        let mut grandchild = process(11, 11, Some(9), 9, 'S');
        grandchild.session = 9;
        grandchild.tty_nr = crate::abi::tty_nr(Some((136, 1)));
        grandchild.terminal_foreground = Some(11);
        let f = fields_of(&grandchild);
        assert_eq!(f[5 - 3], "11", "its own group");
        assert_eq!(f[6 - 3], "9", "but the leader's session");
        assert_eq!(f[7 - 3], "34817", "the same terminal");
        assert_eq!(f[8 - 3], "11", "and the foreground, which moved to it");

        // A task still in the leader's session whose terminal is the console:
        // `(4, 64)` has a minor under `0x100`, so the recoding is just
        // `major << 8 | minor` - the third term only bites past 255.
        let mut console = process(12, 12, None, 0, 'R');
        console.session = 12;
        console.tty_nr = crate::abi::tty_nr(Some((4, 64)));
        console.terminal_foreground = Some(12);
        let f = fields_of(&console);
        assert_eq!(f[7 - 3], "1088", "the console's encoded id");
    }

    /// §6.130: `stat`'s fields 10 and 11 were two borrowed `"0"`s. What this
    /// pins is the rendering and the split a constant cannot have: field 10 is
    /// the group's own count on the process spelling and this thread's on the
    /// `task/<tid>/` one, while field 11 is always the group's children.
    ///
    /// Linux's numbers are the r.c probe: one worker faulting
    /// 400 pages read the group's `5401` from `/proc/<pid>/stat`, the leader's
    /// own `4525` from `task/<leader>`, and the worker's `403` from
    /// `task/<worker>`. So a group of two threads has three different answers
    /// for one column, and which one a caller gets is the spelling it used -
    /// exactly the rule `utime` already follows (`cpu_fields`).
    #[test]
    fn stat_prints_the_groups_minor_faults_and_the_threads_own() {
        let fields_of = |p: &Process, whole: bool| -> alloc::vec::Vec<alloc::string::String> {
            let line = stat_text(&stat_fields(p, p.tid, whole), p.pid);
            line.split(' ')
                .skip(2)
                .map(alloc::string::String::from)
                .collect()
        };

        // A process that has faulted nothing: the literal this replaced and a
        // real zero are the same string, which is why the fixture below is the
        // one that pins anything.
        let quiet = process(7, 7, None, 0, 'R');
        let f = fields_of(&quiet, true);
        assert_eq!(f[10 - 3], "0", "minflt, field 10");
        assert_eq!(f[11 - 3], "0", "cminflt, field 11");
        assert_eq!(f[12 - 3], "0", "majflt, field 12 - the named gap");
        assert_eq!(f[13 - 3], "0", "cmajflt, field 13");

        // A leader with a faulting worker beside it: the group's count is the
        // process spelling's, the leader's own is the thread spelling's, and a
        // child's faults are filed separately.
        let mut leader = process(9, 9, None, 0, 'R');
        leader.minflt = 5401;
        leader.minflt_own = 4525;
        leader.cminflt = 4411;
        let group = fields_of(&leader, true);
        assert_eq!(group[10 - 3], "5401", "the process spelling is the group's");
        assert_eq!(group[11 - 3], "4411", "the children's, field 11");
        let thread = fields_of(&leader, false);
        assert_eq!(
            thread[10 - 3],
            "4525",
            "the task/<tid>/ spelling is this thread's own"
        );
        assert_eq!(
            thread[11 - 3],
            "4411",
            "but cminflt belongs to the group either way"
        );

        // The `task/<tid>/` spelling of a *worker* facet: field 10 is its own
        // count and the group's stays where it was. Two threads, one group, and
        // three answers for one column is the whole claim.
        let mut worker = process(10, 10, Some(9), 9, 'R');
        worker.minflt = 5401;
        worker.minflt_own = 403;
        let own = fields_of(&worker, false);
        assert_eq!(own[10 - 3], "403", "the worker's own");
        let as_group = fields_of(&worker, true);
        assert_eq!(as_group[10 - 3], "5401", "the same group it shares");
    }

    /// §6.131: `stat`'s field 9 was a borrowed `"0"`. What this pins is that
    /// the column is a number the kernel computes from task state, and that the
    /// two facts a reader branches on - "forked and not yet `exec`ed" and "this
    /// task is over" - reach the file.
    ///
    /// Linux's words are the flags2.c probe and `flags3.c`
    /// (7.2.14), read twice, with ASLR on and under `setarch -R`: a plain
    /// process is `0x400000`/`0x0`, a `fork` child that has not `exec`ed is
    /// `0x400040`/`0x40`, and a corpse is `0x40804c`/`0x804c`. The layout half
    /// is the machine's, so what is asserted here is the word this kernel
    /// builds, not a constant a different machine would spell differently.
    #[test]
    fn stat_prints_the_task_state_bitmask_not_a_literal_zero() {
        let fields_of = |p: &Process| -> alloc::vec::Vec<alloc::string::String> {
            let line = stat_text(&stat_fields(p, p.tid, true), p.pid);
            line.split(' ')
                .skip(2)
                .map(alloc::string::String::from)
                .collect()
        };

        // The fixture is a quiet process on a layout-drawing machine, which is
        // Linux's `0x400000`: not zero, and that is the whole defect.
        let plain = process(7, 7, None, 0, 'R');
        let f = fields_of(&plain);
        assert_eq!(f[9 - 3], "4194304", "flags, field 9 (0x400000)");
        assert_ne!(f[9 - 3], "0", "the literal this replaced");

        // A forked child that has not exec'd: the bit goes on, and comes off
        // again for a task that has exec'd - which is the field's only
        // state-dependent bit this kernel can answer.
        let mut forked = process(8, 8, Some(1), 1, 'R');
        forked.flags = crate::abi::stat_flags(true, false, false, false, true);
        assert_eq!(
            fields_of(&forked)[9 - 3],
            "4194368",
            "0x400040: forked, not yet execed"
        );

        // A corpse: the death bits, and no `PF_SIGNALED` because it returned.
        let mut corpse = process(9, 9, None, 0, 'Z');
        corpse.flags = crate::abi::stat_flags(true, true, false, false, true);
        assert_eq!(fields_of(&corpse)[9 - 3], "4227148", "0x40804c, a zombie");

        // And a stop is **not** a death: the word keeps the fork bit and gains
        // nothing, which is the claim a kernel that called any non-running
        // task dead would fail.
        let mut stopped = process(10, 10, None, 0, 'T');
        stopped.flags = crate::abi::stat_flags(true, false, false, false, true);
        assert_eq!(
            fields_of(&stopped)[9 - 3],
            "4194368",
            "a SIGSTOPped task reads its live word"
        );
    }

    /// §6.117: `stat`'s fields 26-28 were three borrowed `"0"`s. The addresses
    /// themselves are the loader's, so what this pins is the rendering and the
    /// three facts a constant cannot have: a loaded image reports its own
    /// addresses, a forked child reports the same three, and a zombie reports
    /// zeros.
    #[test]
    fn stat_prints_the_images_addresses_and_a_zombies_zeros() {
        let mut p = process(7, 7, None, 0, 'R');
        p.image = crate::mm::ImageBounds {
            start_code: 0x55a3_e90f_c000,
            end_code: 0x55a3_e90f_c4f5,
            start_stack: 0x7ffc_8266_d990,
            ..crate::mm::ImageBounds::default()
        };
        let line = stat_text(&stat_fields(&p, p.tid, true), p.pid);
        let fields: alloc::vec::Vec<&str> = line.split(' ').skip(2).collect();
        // `fields[0]` is `stat`'s field 3, so field N is `fields[N - 3]`.
        assert_eq!(fields[26 - 3], "94162478153728", "startcode, field 26");
        assert_eq!(fields[27 - 3], "94162478154997", "endcode, field 27");
        assert_eq!(fields[28 - 3], "140722496264592", "startstack, field 28");
        // `kstkesp`/`kstkeip` stay literal zeros: they are registers neither
        // target has, and Linux answers `0` on both (the a.c probe).
        assert_eq!(fields[29 - 3], "0", "kstkesp, field 29");
        assert_eq!(fields[30 - 3], "0", "kstkeip, field 30");
        // A zombie has no address space, so all three are zero - the same
        // reading Linux gave an uncollected one (the z.c probe).
        let mut zombie = process(8, 8, None, 7, 'Z');
        zombie.image = crate::mm::ImageBounds::default();
        let line = stat_text(&stat_fields(&zombie, zombie.tid, true), zombie.pid);
        let fields: alloc::vec::Vec<&str> = line.split(' ').skip(2).collect();
        assert_eq!(fields[26 - 3], "0");
        assert_eq!(fields[27 - 3], "0");
        assert_eq!(fields[28 - 3], "0");
    }

    /// The `VmExe`/`VmLib` split, against the five probes that distinguish the
    /// two candidate rules (the  probe). The rule is Linux's
    /// `task_mem`: the span of the image's text, clamped to the executable
    /// book, with the rest of the book as `VmLib`.
    #[test]
    fn vmaxe_is_the_span_of_the_images_text_not_a_sum_of_its_segments() {
        // B: one executable page at 0x400000, plus the vdso's two pages as the
        // only other executable mapping. `VmExe 4`, `VmLib 8`.
        let bounds = crate::mm::ImageBounds {
            start_code: 0x40_0000,
            end_code: 0x40_053f,
            start_stack: 0,
            ..crate::mm::ImageBounds::default()
        };
        assert_eq!(text_and_lib_kb(bounds, 3), (4, 8));
        // A: two adjacent executable pages at 0x400000 - one VMA once ld has
        // merged them, two segments before. `VmExe 8`, `VmLib 8`.
        let bounds = crate::mm::ImageBounds {
            start_code: 0x40_0000,
            end_code: 0x40_2000,
            start_stack: 0,
            ..crate::mm::ImageBounds::default()
        };
        assert_eq!(text_and_lib_kb(bounds, 4), (8, 8));
        // D: one page at 0x400000 and two at 0x500000. The book is three pages
        // but the span is twenty, so the clamp decides: `VmExe 20`, `VmLib 0`.
        let bounds = crate::mm::ImageBounds {
            start_code: 0x40_0000,
            end_code: 0x50_2000,
            start_stack: 0,
            ..crate::mm::ImageBounds::default()
        };
        assert_eq!(text_and_lib_kb(bounds, 5), (20, 0));
        // C is the same rule with a six-page second segment: `VmExe 36`.
        let bounds = crate::mm::ImageBounds {
            start_code: 0x40_0000,
            end_code: 0x50_6000,
            start_stack: 0,
            ..crate::mm::ImageBounds::default()
        };
        assert_eq!(text_and_lib_kb(bounds, 9), (36, 0));
        // The `twos` probe: two *one-page* segments 1 MiB apart report 16 kB,
        // which is the measurement that rules out "sum the segment pages" - two
        // pages would be 8 kB.
        let bounds = crate::mm::ImageBounds {
            start_code: 0x40_0000,
            end_code: 0x50_000a,
            start_stack: 0,
            ..crate::mm::ImageBounds::default()
        };
        assert_eq!(text_and_lib_kb(bounds, 4), (16, 0));
        // A task with no executable mapping at all: no book, so no split.
        assert_eq!(
            text_and_lib_kb(crate::mm::ImageBounds::default(), 0),
            (0, 0)
        );
        // The real shape the machine sees: a page-aligned first segment and a
        // text of a few hundred bytes still reports the page it lives in.
        let bounds = crate::mm::ImageBounds {
            start_code: 0x401_000,
            end_code: 0x401_4f5,
            start_stack: 0,
            ..crate::mm::ImageBounds::default()
        };
        assert_eq!(text_and_lib_kb(bounds, 1), (4, 0));
    }

    /// `statm`'s seven fields are the books Linux fills them from - and the
    /// three places they deliberately disagree with `status` beside them.
    #[test]
    fn statm_prints_the_books_linux_fills_not_the_resident_count() {
        let mut task = process(8, 8, None, 7, 'R');
        task.virtual_pages = 744;
        task.rss_pages = 462;
        // The `d.c` shape: 51 pages of `VmData`, 33 of `VmStk`, one of `VmExe`.
        task.books = (1, 33, 51);
        task.image = crate::mm::ImageBounds {
            start_code: 0x40_0000,
            end_code: 0x40_053f,
            start_stack: 0,
            ..crate::mm::ImageBounds::default()
        };
        // `data` is the stack's book *plus* the data book (84), which is what
        // `d.c` reads at rest - not `VmData`'s 51 on its own.
        assert_eq!(statm_text(&task), "744 462 0 1 0 84 0\n");
        // A stack frame is inside `data` and outside `VmData`: +226 pages of
        // stack is +226 of `data` with the data book untouched (`d.c` reads
        // `310 = 51 + 259`).
        task.books = (1, 259, 51);
        assert_eq!(statm_text(&task), "744 462 0 1 0 310 0\n");
        // The span, unclamped: `far.c`'s two one-page segments 1 MiB apart are
        // 1281 pages here while the same `mm`'s `VmExe:` reads 16 kB.
        task.image = crate::mm::ImageBounds {
            start_code: 0x40_0000,
            end_code: 0x90_000a,
            start_stack: 0,
            ..crate::mm::ImageBounds::default()
        };
        task.books = (2, 33, 1);
        assert_eq!(text_span_pages(task.image), 1281);
        assert_eq!(statm_text(&task), "744 462 0 1281 0 34 0\n");
        // ... and the clamped reader of the very same bounds answers 16 kB,
        // which is the measurement that keeps the two doors apart.
        assert_eq!(text_and_lib_kb(task.image, 4), (16, 0));
        // A zombie has no `mm`, so it has no books to print.
        let zombie = process(9, 9, None, 7, 'Z');
        assert_eq!(statm_text(&zombie), "0 0 0 0 0 0 0\n");
    }

    /// A zombie's `status` carries no `Vm*` line at all - not one reading
    /// zero. Linux reaches `task_mem` only through an `mm` that still exists,
    /// and a zombie has none (the z.c probe).
    #[test]
    fn a_zombies_status_has_no_vm_line() {
        let zombie = process(8, 8, None, 7, 'Z');
        assert_eq!(
            vm_block(&zombie, 1, 2, 3, 4, 5, 6, 7, 8, 9),
            "",
            "a zombie has no address space to report, not an empty one"
        );
        // A live process does print the block, so the absence above is the
        // zombie's answer and not a block the renderer never produces.
        let live = process(7, 7, None, 0, 'R');
        let block = vm_block(&live, 100, 200, 300, 400, 5, 6, 7, 8, 9);
        assert!(block.contains("VmSize:\t   200 kB\n"), "{block}");
        assert!(block.contains("VmRSS:\t   400 kB\n"), "{block}");
        assert!(block.contains("VmData:\t   7 kB\n"), "{block}");
        assert!(block.contains("VmStk:\t   8 kB\n"), "{block}");
        assert!(block.contains("VmExe:\t   5 kB\n"), "{block}");
        assert!(block.contains("VmLib:\t   6 kB\n"), "{block}");
        // `VmLck` is a real count now - it is the `locked_kb` argument, which
        // `status_of` fills from the group's `mm->locked_vm` (item 233). This
        // test passes 9 for it, so the line has to read 9 and not zero.
        assert!(block.contains("VmLck:\t   9 kB\n"), "{block}");
        // The lines whose count this kernel does not keep say `0` and nothing
        // else - an estimate there would be indistinguishable from a count.
        for zero in ["VmPin:", "RssFile:", "RssShmem:", "VmPTE:", "VmSwap:"] {
            assert!(
                block.contains(&alloc::format!("{zero}\t       0 kB\n")),
                "{zero} must still read 0: {block}"
            );
        }
    }

    /// The three `Rss*` lines and `statm`'s third field are *read from the
    /// split*, not invented from `VmRSS` and not literals. A snapshot whose
    /// split says (100, 50, 10) **pages** must print 400/200/40 kB and a
    /// `shared` of 60 pages. The old renderer printed the whole resident set
    /// as `RssAnon` (`VmRSS`), a literal `0` for the other two lines, and `0`
    /// for `statm`'s third field - so every claim here is a counterfactual
    /// against it, and none can pass with a hardcoded whole/0/0 split.
    #[test]
    fn the_rss_lines_and_statm_shared_are_read_from_the_split() {
        let mut task = process(7, 7, None, 0, 'R');
        task.virtual_pages = 744;
        task.rss_pages = 160; // 160 pages = 640 kB
        task.rss_split = (100, 50, 10); // anon, file, shmem - sums to the 160
        task.books = (1, 33, 51);
        // `vm_kilobytes(100+50+10) == 640`: the fold makes anon the remainder
        // so the three always add back up to `VmRSS` by construction.
        assert_eq!(vm_kilobytes(100 + 50 + 10), 640);

        let block = vm_block(&task, 640, 2976, 640, 640, 5, 6, 7, 8, 9);
        // Read each count back out, so the test does not depend on the number
        // of leading spaces - but also pin Linux's `%8lu` right-alignment once.
        let value = |key: &str| -> usize {
            block
                .lines()
                .find(|line| line.starts_with(key))
                .and_then(|line| line.split_whitespace().nth(1))
                .and_then(|number| number.parse().ok())
                .unwrap_or(usize::MAX)
        };
        assert_eq!(value("RssAnon:"), 400, "{block}");
        assert_eq!(value("RssFile:"), 200, "{block}");
        assert_eq!(value("RssShmem:"), 40, "{block}");
        assert!(
            block.contains("RssAnon:\t     400 kB\n"),
            "a 3-digit count is right-aligned in eight columns: {block}"
        );

        // `statm`'s third field is file+shmem in pages, not a literal zero.
        let line = statm_text(&task);
        let shared: usize = line.split_whitespace().nth(2).unwrap().parse().unwrap();
        assert_eq!(shared, 60, "{line}");
        // A zombie never reaches the fold and keeps seven zeros.
        let zombie = process(9, 9, None, 7, 'Z');
        assert_eq!(statm_text(&zombie), "0 0 0 0 0 0 0\n");
    }

    #[test]
    fn vsize_counts_address_space_and_rss_counts_what_is_behind_it() {
        let mut p = process(7, 7, None, 0, 'R');
        p.virtual_pages = 1087;
        p.rss_pages = 24;
        assert_eq!(vsize_bytes(&p), 1087 * 4096, "field 23, in bytes");
        assert_eq!(
            statm_text(&p),
            "1087 24 0 0 0 0 0\n",
            "statm: total, resident, and the five fields this kernel does not count"
        );
    }

    /// `starttime` is the creation instant in `USER_HZ` ticks, truncated the way
    /// `nsec_to_clock_t` truncates - not the boot, and not sub-centisecond.
    ///
    /// The two numbers are what separate this from a literal `0`: a process a
    /// second and a bit into the boot reads a tick count, and two processes a
    /// second apart read counts a hundred ticks apart (measured,
    /// the p.c probe; `docs/notes/` §6.104).
    #[test]
    fn starttime_is_the_creation_instant_in_user_hz_ticks() {
        let mut earlier = process(7, 7, None, 0, 'R');
        earlier.start_nanos = 1_234_000_000;
        assert_eq!(
            starttime_ticks(&earlier),
            123,
            "1.234 s is 123 centiseconds"
        );
        earlier.start_nanos = 12_345_000_000;
        assert_eq!(
            starttime_ticks(&earlier),
            1234,
            "the floor, not a rounded 1235"
        );
        let mut just_born = process(8, 8, None, 0, 'R');
        just_born.start_nanos = 9_999_999;
        assert_eq!(
            starttime_ticks(&just_born),
            0,
            "a task created inside the first centisecond is at tick 0, as Linux floors it"
        );
    }

    /// A dead task keeps its directory only when it leads the group - Linux's
    /// `__unhash_process`, and the clause that lets a tid's directory be served
    /// at all without serving one for a thread that has left.
    ///
    /// Measured whole on a current host (`docs/notes/probes/probe_tid_dir.c`, Linux
    /// 7.2.11): a thread that returned from its start routine - joined or not -
    /// is out of `/proc/<pid>/task` and `/proc/<tid>` is `ENOENT`, while the
    /// zombie *process* of item 63's pin still answers its own `stat`.
    ///
    /// Like its neighbour above, this is a rule about what the *tree* says and
    /// not about what the table holds, which is why it needs no machine under
    /// it: this kernel's dead thread does stay in the table until its slot is
    /// reused.
    #[test]
    fn a_dead_threads_tid_names_nothing_and_a_zombie_leaders_does() {
        assert!(tid_has_a_directory('R', 42, 42), "a running leader");
        assert!(tid_has_a_directory('S', 42, 42), "a sleeping leader");
        assert!(tid_has_a_directory('Z', 42, 42), "a zombie *process*");
        assert!(tid_has_a_directory('S', 42, 41), "a live thread");
        assert!(
            tid_has_a_directory('T', 42, 41),
            "a stopped thread is a task"
        );
        assert!(
            !tid_has_a_directory('Z', 42, 41),
            "a thread that has exited has no tid of its own any more"
        );
    }

    /// The three names Linux answers as **links** are links here, with the two
    /// sizes it reports for them - measured on a current host
    /// (`docs/notes/probes/probe_proc_self_links.c`): a live target is registered with
    /// an empty text and so reports `st_size` **0** even though `readlink`
    /// answers several bytes, where a fixed target reports **11**, the length of
    /// `self/mounts`.
    #[test]
    fn the_three_names_linux_makes_links_are_links() {
        let live = link(|| Some(String::from("1234")));
        assert_eq!(live.metadata().kind, NodeKind::Symlink);
        assert_eq!(live.mode(), 0o777);
        assert_eq!(live.metadata().size, 0, "a live target is registered empty");
        assert_eq!(live.readlink().as_deref(), Ok("1234"));

        let fixed = fixed_link("self/mounts");
        assert_eq!(fixed.metadata().kind, NodeKind::Symlink);
        assert_eq!(fixed.mode(), 0o777);
        assert_eq!(
            fixed.metadata().size,
            "self/mounts".len() as u64,
            "a fixed target's size is the text it was registered with"
        );
        assert_eq!(fixed.readlink().as_deref(), Ok("self/mounts"));

        // A link to a process that is gone is `ENOENT`, which is what
        // `/proc/self` says on Linux after the process it named is reaped.
        assert_eq!(link(|| None).readlink().err(), Some(VfsError::NoEntry));
    }

    /// `/proc/self` and `/proc/thread-self` answer the reader's *number*, and
    /// the number is the one this tree names that reader by - the rule the pid
    /// namespace made "the reader's" ([`reader_number`]) - so the link and the
    /// directory it leads to cannot disagree. The second name is the first
    /// name's, plus its own thread's, which is the shape Linux's
    /// `<pid>/task/<tid>` has.
    #[test]
    fn the_self_names_name_the_reader() {
        let fs = ProcFs::new();
        let root = fs.root();

        let self_link = root.lookup("self").expect("a self name");
        assert_eq!(self_link.metadata().kind, NodeKind::Symlink);
        let number = self_link.readlink().expect("a live target");
        assert!(
            number.chars().all(|c| c.is_ascii_digit()),
            "the target is the reader's number: {number}"
        );
        assert_eq!(
            number,
            alloc::format!("{}", reader_number(current_pid())),
            "and it is the number this tree names the reader by"
        );

        let thread = root
            .lookup("thread-self")
            .expect("a thread-self name")
            .readlink()
            .expect("a live target");
        let want = alloc::format!(
            "{}/task/{}",
            reader_number(current_pid()),
            reader_number(current_tid())
        );
        assert_eq!(thread, want);
        assert!(
            thread.starts_with(&alloc::format!("{number}/task/")),
            "the thread's name begins with the process's: {thread}"
        );

        let mounts = root.lookup("mounts").expect("a mounts name");
        assert_eq!(mounts.metadata().kind, NodeKind::Symlink);
        assert_eq!(mounts.metadata().size, "self/mounts".len() as u64);
        assert_eq!(mounts.readlink().as_deref(), Ok("self/mounts"));
    }

    /// The word a procfs node reports about itself is its own shape's, not the
    /// kind's default, and the three nodes whose word is narrower than their
    /// shape say so - each measured on a current host
    /// (`docs/notes/probes/probe_proc_node_modes.c`).
    #[test]
    /// A `procfs` file is generated per read, so it has no pages to map -
    /// Linux answers `mmap` of one with `ENODEV` (measured: `/proc/self/stat`,
    /// `/proc/self/maps` and `/sys/kernel/notes` are all `-1 ENODEV`).
    ///
    /// The counterfactual is a mapping whose pages nothing can fill: the fault
    /// that first touched it is refused, and the program dies of a SIGSEGV
    /// inside a mapping `mmap` reported as successful.
    #[test]
    fn a_generated_file_is_not_mappable() {
        assert!(
            !file(|| String::new()).mappable(),
            "nothing is stored to map"
        );
        assert!(
            !maybe_file(|| None).mappable(),
            "nor is the same node the other way around"
        );
    }

    /// The word a node reports is a promise about who may touch it, so the
    /// tree's own words are pinned here rather than left to the kind's
    /// defaults.
    ///
    /// This function sat without its `#[test]` attribute from 2b4693a
    /// (2026-10-17) until 2026-11-18: the compiler called it dead and the suite
    /// never ran it, so the three words it asserts had no pin at all while the
    /// commit that added it claimed one.
    #[test]
    fn a_proc_nodes_own_mode_follows_its_shape() {
        // A directory in the tree is `0555`, not the kind's `0755`; the two
        // whose own word is narrower are `/proc/<pid>/fd` and
        // `/proc/<pid>/ns`.
        assert_eq!(ProcDir::new(None).mode(), PROC_DIR_MODE);
        assert_eq!(ProcDir::own(None, 0o500, true).mode(), 0o500);
        assert_eq!(ProcDir::own(None, 0o511, false).mode(), 0o511);
        // A generated file nothing can write is `0444`; a `ProcCtl` and the
        // configuration-space window are `0644`; and the environment is
        // `0400`, which is the one node whose word is its own.
        assert_eq!(file(|| String::new()).mode(), PROC_RO_FILE_MODE);
        assert_eq!(maybe_file(|| None).mode(), PROC_RO_FILE_MODE);
        assert_eq!(
            memory_file(|| crate::sched::TaskMemory::NoTask).mode(),
            0o400
        );
        // `/proc/<pid>/io` is the other 0400 file, and for the same reason: it
        // reports another process's activity. Measured (the perm.c probe):
        // `/proc/1/io` read by uid 1000 is `EACCES`.
        assert_eq!(owner_file(|| None).mode(), 0o400);
    }

    /// `st_nlink` is the one number in `/proc` that a program reads as a *fact
    /// about the tree's shape*, and the tree was answering the flat `2` every
    /// untracked directory gets. Chromium's zygote dies of it: it stats
    /// `self/task/` and crashes on purpose when the answer is `<= 2`, because a
    /// task directory with no tasks is an impossible kernel (`docs/notes/`
    /// §4aa; the crash site is `0xbc070a0` in `build/imgout/chromium.bin`).
    ///
    /// The host build is enough to pin two of the three rules - `thread_ids`
    /// answers an empty `Vec` here, so the `task/` count it feeds is the guest's
    /// claim, not this one. What these assertions hold is the *rule*: `2 +` the
    /// real subdirectories, and `/proc/sys`'s constant `1` - which is why both
    /// are stated as movements (a file must not move it, a directory must) and
    /// not as constants a wrong implementation could still stumble onto.
    #[test]
    fn a_proc_directories_nlink_counts_its_subdirectories() {
        let links = |node: &Arc<ProcDir>| node.nlink();

        // Empty: the two names every directory has.
        assert_eq!(links(&dir()), Some(2), "an empty directory is `.' and `..'");

        // A file is not a link into a directory; a subdirectory is.
        let children = dir();
        children.add("stat", NodeKind::File, file(|| String::new()));
        assert_eq!(links(&children), Some(2), "a file moves no link count");
        children.add("task", NodeKind::Dir, dir());
        assert_eq!(links(&children), Some(3), "one subdirectory is one link");
        children.add("fd", NodeKind::Dir, dir());
        children.add("ns", NodeKind::Dir, dir());
        assert_eq!(
            links(&children),
            Some(5),
            "three subdirectories, three links"
        );

        // `/proc/sys` and everything beneath it answers `1` whatever it holds -
        // a rule of its own, and the one the tree had wrong in the *other*
        // direction (it said `2` where Linux says `1`).
        let sys = sys_dir();
        assert_eq!(links(&sys), Some(1), "`/proc/sys` is one link");
        sys.add("kernel", NodeKind::Dir, sys_dir());
        sys.add("ostype", NodeKind::File, file(|| String::new()));
        assert_eq!(links(&sys), Some(1), "and stays one however much it holds");

        // The two rules are a property of the directory, not of its shape:
        // these have the same one subdirectory and answer differently.
        let ordinary = dir();
        ordinary.add("kernel", NodeKind::Dir, dir());
        assert_eq!(links(&ordinary), Some(3));
        assert_eq!(links(&sys), Some(1));

        // `/proc` itself keeps the trait's "not tracked here", which the `stat`
        // writer reads as the kind's fallback: its count is derived from the
        // process table *and* from something no measurement fitted, so it is a
        // named gap rather than a guess (`docs/notes/` §4aa).
        let mut root = ProcDir::new(None);
        Arc::get_mut(&mut root).unwrap().links = Links::Untracked;
        root.add("1", NodeKind::Dir, dir());
        root.add("sys", NodeKind::Dir, sys_dir());
        assert_eq!(
            links(&root),
            None,
            "the root says it does not track, rather than a number it invented"
        );
    }

    /// The memory files' own `open` is where Linux's two refusals come from, and
    /// where the body the descriptor will serve is captured. Both halves are
    /// pure, so they are pinned here; the measurement behind them is on a current
    /// host (the z.c/q.c/s.c probes, Linux 7.2.14) and on the guest
    /// (the oneshot-procdead-cf2.log/oneshot-procdead-cf3.log probes).
    #[test]
    fn a_memory_files_open_carries_the_two_refusals_and_the_body() {
        use crate::sched::TaskMemory;
        use crate::vfs::VfsError;

        // A task that exists with no address space, and a number that names
        // nothing: two refusals, two errnos (`NoProcess` is ESRCH, `NoEntry` is
        // ENOENT). The split is the whole point - Linux answers `ESRCH` for a
        // zombie's auxv and `ENOENT` for a number it has already collected.
        let zombie = memory_file(|| TaskMemory::NoMemory);
        assert_eq!(zombie.open_check().err(), Some(VfsError::NoProcess));
        let collected = memory_file(|| TaskMemory::NoTask);
        assert_eq!(collected.open_check().err(), Some(VfsError::NoEntry));

        // The bytes the open captured belong to the descriptor: a read from zero
        // must not ask again, so the node's second answer - the task has died -
        // cannot take them away. Counterfactually, a node that renders on the
        // read answers the death instead: the guest held 0 of 288 bytes.
        let questions = core::sync::atomic::AtomicUsize::new(0);
        let captured = memory_file(move || {
            if questions.fetch_add(1, core::sync::atomic::Ordering::Relaxed) == 0 {
                TaskMemory::Bytes(alloc::vec::Vec::from(&b"auxv bytes"[..]))
            } else {
                TaskMemory::NoMemory
            }
        });
        assert_eq!(captured.open_check(), Ok(()));
        let mut buf = [0u8; 32];
        let n = captured
            .read_at(0, &mut buf)
            .expect("the captured body reads");
        assert_eq!(&buf[..n], b"auxv bytes");
        assert_eq!(
            captured.read_at(n as u64, &mut buf).expect("the end of it"),
            0,
            "and the body ends where the capture said it does"
        );
        // A second open asks again, and this time the task is gone: refused, as
        // Linux's own `open` would be.
        assert_eq!(captured.open_check().err(), Some(VfsError::NoProcess));
    }

    /// The seven lines are the file's whole contract, so they are pinned here byte
    /// for byte against a reading taken on a current host
    /// (the shape.c probe, Linux 7.2.14):
    ///
    /// ```text
    /// rchar: 2026894
    /// wchar: 23323
    /// syscr: 772
    /// syscw: 58
    /// read_bytes: 0
    /// write_bytes: 24576
    /// cancelled_write_bytes: 0
    /// ```
    ///
    /// The last three are zero on purpose - this kernel counts no device-layer
    /// bytes per task, which is §6.135's named gap - so a test that only checked
    /// "seven lines exist" would pass for a file that printed the wrong three
    /// numbers. This asserts the whole body instead.
    #[test]
    fn the_io_file_is_linuxs_seven_lines() {
        let body = io_text(2026894, 23323, 772, 58);
        assert_eq!(
            body,
            "rchar: 2026894\n\
         wchar: 23323\n\
         syscr: 772\n\
         syscw: 58\n\
         read_bytes: 0\n\
         write_bytes: 0\n\
         cancelled_write_bytes: 0\n"
        );
        assert_eq!(body.lines().count(), 7);
        // Every line ends in a newline, the last one included, and the separator is
        // one space after a colon - not a tab, not padding.
        assert!(body.ends_with('\n'));
        for line in body.lines() {
            let (name, value) = line.split_once(": ").expect("`name: value`");
            assert!(!name.contains(' '), "the name carries no space: {name:?}");
            assert!(
                value.parse::<u64>().is_ok(),
                "the value is decimal: {value:?}"
            );
        }
        // And a zero reading is seven zeros, not an empty file: a task that has
        // moved nothing still has an io file.
        assert_eq!(io_text(0, 0, 0, 0).lines().count(), 7);
        assert!(io_text(0, 0, 0, 0).contains("rchar: 0\n"));
        assert_eq!(
            ctl(|| String::new(), |_| Ok(())).mode(),
            PROC_RW_FILE_MODE,
            "a sysctl is read-write"
        );
        // The size is zero for a file whose contents are generated, and the
        // node's own where it is known before the read.
        assert_eq!(file(|| String::new()).metadata().size, 0);
        assert_eq!(
            file_of_size(9, || String::from("nine byt\n"))
                .metadata()
                .size,
            9
        );
    }

    /// `/proc/net/tcp` is parsed by fixed column positions, so its address byte
    /// order (`127.0.0.1` -> `0100007F`) and the state byte must be exact.
    #[test]
    fn the_net_table_prints_addresses_and_state_as_linux_does() {
        let rows = [NetRow {
            local: ([127, 0, 0, 1], 8080),
            remote: ([10, 0, 2, 15], 443),
            state: 1,
            uid: 0,
            inode: 42,
        }];
        let text = format_net(&rows);
        let head = text.lines().next().unwrap();
        assert!(
            head.starts_with("  sl  local_address rem_address"),
            "{head}"
        );
        let row = text.lines().nth(1).unwrap();
        // local 127.0.0.1:8080 = 0100007F:1F90, remote 10.0.2.15:443 = 0F02000A:01BB.
        assert!(row.contains("0100007F:1F90"), "{row}");
        assert!(row.contains("0F02000A:01BB"), "{row}");
        // state ESTABLISHED (1) and the inode appear.
        assert!(row.contains(" 01 ") && row.contains(" 42 "), "{row}");
        // No rows -> just the header line.
        assert_eq!(format_net(&[]).lines().count(), 1);
    }

    /// `/proc/net/route` is what `fastfetch`'s LocalIp (and `ip route`) parse to
    /// name the default interface; the first tab-field is the iface and the
    /// destination `00000000` line is the default route.
    #[test]
    fn the_route_table_names_the_default_interface_and_gateway() {
        let text = format_route_table(&[10, 0, 2, 15], &[10, 0, 2, 2]);
        let mut lines = text.lines();
        assert!(
            lines
                .next()
                .unwrap()
                .starts_with("Iface\tDestination\tGateway")
        );
        // Default route: destination 00000000, gateway 10.0.2.2 -> 0202000A.
        let def = lines.next().unwrap();
        assert!(def.starts_with("eth0\t00000000\t0202000A\t0003"), "{def}");
        // Link route: the /24 network 10.0.2.0 -> 0002000A, mask 00FFFFFF.
        let link = lines.next().unwrap();
        assert!(link.starts_with("eth0\t0002000A\t00000000\t0001"), "{link}");
        assert!(link.ends_with("00FFFFFF\t0\t0\t0"), "{link}");
    }

    /// The shapes below are copied from what Linux prints, because that is
    /// the only specification these files have: they are parsed by column
    /// width, and a program that reads them is not asked to be forgiving.
    #[test]
    fn a_partition_row_has_linuxs_column_widths() {
        // ` 254        0   20971520 vda` - a 20 GiB disk, major 254 minor 0.
        assert_eq!(
            partition_row("vda", 254, 0, 20_971_520 * 2),
            " 254    0   20971520 vda\n"
        );
        // ` 254        3     131072 vda3` - a 64 MiB partition.
        assert_eq!(
            partition_row("vda3", 254, 3, 131_072 * 2),
            " 254    3     131072 vda3\n"
        );
    }

    /// `/proc/net/dev`'s row shape, byte for byte against what real Linux
    /// prints (host, 2026-10-11): the six-wide right-aligned name and its
    /// colon, then sixteen right-justified counters at their measured widths.
    /// The two strings below are copied from the host's own file - a short
    /// counter row and one whose ten-digit byte count overflows its column and
    /// pushes only itself - so this test is the measurement, not a restatement
    /// of the format string.
    ///
    /// The counterfactual is §10.4's instrument read wrong: a renderer that
    /// shifted any column, or left the counters unaligned, would still let
    /// `t-netstats` find *a* number on the line while breaking every reader
    /// that parses by position - which is the whole reason the file exists.
    #[test]
    fn a_net_dev_row_has_linuxs_column_widths() {
        let row = |name, rx_bytes, rx_packets, tx_bytes, tx_packets| NetDevRow {
            name,
            rx_bytes,
            rx_packets,
            tx_bytes,
            tx_packets,
            mtu: 1500,
            pool_hits: 0,
            pool_misses: 0,
        };
        // The host's `lo:` row verbatim (its counters replaced with the same
        // numbers on both sides, as this kernel reports no drops).
        let expected = "    lo:  102781    1346    0    0    0     0          0         0   102781    1346    0    0    0     0       0          0";
        let mut got = net_dev_row(&row("lo", 102_781, 1_346, 102_781, 1_346));
        // Strip the appended words before comparing to Linux's line; they are
        // claimed separately below.
        got.truncate(expected.len() + 1);
        assert_eq!(got.trim_end(), expected, "the standard columns drifted");
        // A ten-digit byte count overflows its column and pushes only itself,
        // exactly as the host's wlan0 row does.
        let big = net_dev_row(&row(
            "wlan0",
            558_747_477,
            1_615_726,
            3_399_828_847,
            2_768_186,
        ));
        assert!(
            big.starts_with(
                " wlan0: 558747477 1615726    0    0    0     0          0         0 3399828847 2768186    0    0    0     0       0          0"
            ),
            "{big}"
        );
        // The appended words, named once each: the settable MTU and the pool's
        // pair, after the last standard column.
        let eth = net_dev_row(&NetDevRow {
            name: "eth0",
            rx_bytes: 7,
            rx_packets: 1,
            tx_bytes: 9,
            tx_packets: 2,
            mtu: 1500,
            pool_hits: 41,
            pool_misses: 3,
        });
        assert!(eth.ends_with("mtu 1500 pool=41:3\n"), "{eth}");
    }

    /// Every disk this machine has, each under its own major and with its own
    /// size - and the size comes out of the table rather than being read back
    /// from the storage, which is what makes `/proc/partitions`, `/dev` and
    /// `/sys/class/block` three renderings of one table instead of three
    /// readers of a disk.
    ///
    /// The counterfactual is the second disk: while the numbering was "the
    /// boot disk and its partitions" there was one size in this file, and a
    /// renderer that used it for everything would show the SATA disk as the
    /// size of the virtio one.
    /// `/proc/modules` exists, and reads as nothing at all.
    ///
    /// The counterfactual is the report that started this: `lsmod` printed
    /// `/proc/modules: No such file or directory` and exited 1. With the file
    /// there and empty it prints its header and no rows and exits 0, which is
    /// what it does on a Linux with no modules - and a file that existed but
    /// said "unknown" would be the wrong answer in a way `lsmod` could not
    /// report, since it has no vocabulary for one.
    #[test]
    fn modules_is_present_and_empty() {
        let fs = ProcFs::new();
        let modules = fs.root().lookup("modules").expect("/proc/modules");
        assert_eq!(modules.metadata().kind, NodeKind::File);
        let mut buf = [0u8; 16];
        assert_eq!(modules.read_at(0, &mut buf).expect("a read"), 0);
    }

    /// `mountinfo` is parsed by field position and by nothing else, so the
    /// position of every field is the whole of its contract.
    ///
    /// The measurement behind the shape: busybox 1.38's `lsblk` - which is what
    /// this image's `/bin/lsblk` is - was run on the host against a mockup of
    /// this tree and a file rendered by this function, and it printed the device
    /// table *with* its `MOUNTPOINTS` column, matching the mount to the disk by
    /// the third field alone. Take that field away, or put the attachment
    /// counter there as the kernel used to, and the column comes out blank.
    #[test]
    fn mountinfo_prints_the_fields_proc_5_lists_in_the_order_it_lists_them() {
        let records = [
            crate::vfs::mount::MountRecord {
                mount_id: 1,
                parent_id: 1,
                dev: crate::uevent::makedev(0, 1),
                source: String::from("rootfs"),
                path: String::from("/"),
                fstype: String::from("ramfs"),
                options: String::from("rw"),
            },
            crate::vfs::mount::MountRecord {
                mount_id: 2,
                parent_id: 1,
                dev: crate::uevent::makedev(254, 2),
                source: String::from("/dev/vda2"),
                path: String::from("/sysroot"),
                fstype: String::from("ext4"),
                options: String::from("rw"),
            },
            crate::vfs::mount::MountRecord {
                mount_id: 3,
                parent_id: 2,
                dev: crate::uevent::makedev(0, 2),
                source: String::from("proc"),
                path: String::from("/sysroot/proc"),
                fstype: String::from("proc"),
                options: String::from("ro,bind"),
            },
        ];
        let rendered = mountinfo_lines(&records, "/").expect("a machine can afford three lines");
        let lines: Vec<&str> = rendered.lines().collect();
        assert_eq!(lines.len(), 3, "one line per mount");

        let fields: Vec<&str> = lines[1].split(' ').map(|f| f).collect();
        assert_eq!(fields[0], "2", "field 1: the mount's own id");
        assert_eq!(fields[1], "1", "field 2: the mount it hangs under");
        assert_eq!(fields[2], "254:2", "field 3: the device, as maj:min");
        assert_eq!(fields[3], "/", "field 4: the root of the mount in the fs");
        assert_eq!(fields[4], "/sysroot", "field 5: where it is mounted");
        assert_eq!(fields[5], "rw", "field 6: the per-mount options");
        assert_eq!(fields[6], "-", "field 7: the separator, nothing optional");
        assert_eq!(fields[7], "ext4", "field 8: the type");
        assert_eq!(fields[8], "/dev/vda2", "field 9: the source");
        assert_eq!(fields[9], "rw", "field 10: the superblock options");
        assert_eq!(fields.len(), 10, "and nothing else - ten fields, no more");

        // The root hangs under itself, which is how Linux reports the root of a
        // namespace, and a pseudo-filesystem's device is anonymous rather than
        // absent: 0:1, not the `0:0` that means "no device".
        assert_eq!(lines[0].split(' ').nth(1), Some("1"), "the root's parent");
        assert_eq!(lines[0].split(' ').nth(2), Some("0:1"));
        assert_eq!(lines[2].split(' ').nth(2), Some("0:2"));
        // A read-only mount says so, and says it in both columns - the third
        // mount is a bind, so the per-mount options carry both facts.
        assert_eq!(lines[2].split(' ').nth(5), Some("ro,bind"));
        assert_eq!(lines[2].split(' ').last(), Some("ro"));
    }

    /// The target's root is the spelling both mount files use: Linux prints a
    /// chrooted target's mount points relative to it and hides the mounts
    /// outside it. Measured in `docs/notes/probes/probe_target_mounts.c`:
    /// the same child's `mounts` was 2734 bytes before `chroot("/tmp")` and
    /// 183 after, one line naming `/mp_target_mounts_…` instead of the
    /// namespace's full path and every other mount gone.
    ///
    /// The parent ids are *not* recomputed after the hiding: Linux prints an
    /// id its reader cannot resolve (the measurement's `331 328`, with `328`
    /// absent from the file), so the second line below still names mount `2`,
    /// which is hidden. Recomputing parentage would be a different file.
    #[test]
    fn a_mount_table_is_spelled_from_the_targets_root() {
        let record = |mount_id: u64, parent_id: u64, source: &str, path: &str, fstype: &str| {
            crate::vfs::mount::MountRecord {
                mount_id,
                parent_id,
                dev: crate::uevent::makedev(0, mount_id as u32),
                source: String::from(source),
                path: String::from(path),
                fstype: String::from(fstype),
                options: String::from("rw"),
            }
        };
        let records = [
            record(1, 1, "rootfs", "/", "ramfs"),
            record(2, 1, "tmpfs", "/tmp", "tmpfs"),
            record(3, 2, "tmpfs", "/tmp/mnt", "tmpfs"),
            record(4, 1, "proc", "/proc", "proc"),
        ];
        assert_eq!(
            mounts_lines(&records, "/tmp").expect("four records fit a machine"),
            "tmpfs / tmpfs rw 0 0\ntmpfs /mnt tmpfs rw 0 0\n",
            "the root's own mount prints /, a mount under it prints the suffix, \
             and the two outside it are hidden"
        );

        let info = mountinfo_lines(&records, "/tmp").expect("four records fit a machine");
        let lines: Vec<&str> = info.lines().collect();
        assert_eq!(lines.len(), 2, "the same two mounts, hidden the same way");
        assert_eq!(
            lines[0].split(' ').nth(4),
            Some("/"),
            "the root mount's point"
        );
        assert_eq!(
            lines[1].split(' ').nth(1),
            Some("2"),
            "a hidden parent's id"
        );
        assert_eq!(
            lines[1].split(' ').nth(4),
            Some("/mnt"),
            "the suffix spelling"
        );

        // And root `/` is the verbatim spelling ordinary processes get.
        assert_eq!(
            mounts_lines(&records, "/").expect("four records fit a machine"),
            "rootfs / ramfs rw 0 0\ntmpfs /tmp tmpfs rw 0 0\n\
             tmpfs /tmp/mnt tmpfs rw 0 0\nproc /proc proc rw 0 0\n",
        );
    }

    /// A mount file's body is one line per mount, and a program can fill its
    /// namespace's table; the renderers ask the machine for room before every
    /// append, so a body the machine cannot afford is `ENOMEM` rather than an
    /// allocator failure that ends the machine (`maps`' rule, §8.0.5).
    #[test]
    fn a_mount_body_the_machine_cannot_afford_is_refused_not_truncated() {
        let records = [crate::vfs::mount::MountRecord {
            mount_id: 1,
            parent_id: 1,
            dev: crate::uevent::makedev(0, 1),
            source: String::from("rootfs"),
            path: String::from("/"),
            fstype: String::from("ramfs"),
            options: String::from("rw"),
        }];
        let exact = mounts_lines(&records, "/").expect("one record fits a machine");
        assert_eq!(
            mounts_lines_within(&records, "/", exact.len()),
            Ok(exact.clone())
        );
        assert_eq!(
            mounts_lines_within(&records, "/", exact.len() - 1),
            Err(VfsError::NoMemory),
            "a body one byte short of its room is ENOMEM, not a shorter file"
        );

        let exact = mountinfo_lines(&records, "/").expect("one record fits a machine");
        assert_eq!(
            mountinfo_lines_within(&records, "/", exact.len()),
            Ok(exact.clone())
        );
        assert_eq!(
            mountinfo_lines_within(&records, "/", exact.len() - 1),
            Err(VfsError::NoMemory),
            "and the other spelling refuses at the same bound"
        );
    }

    #[test]
    fn partitions_lists_every_disk_the_machine_has() {
        use crate::uevent::BlockEntry;
        let numbering = crate::uevent::Numbering {
            devices: alloc::vec![
                BlockEntry {
                    name: String::from("vda"),
                    major: 254,
                    minor: 0,
                    whole: true,
                    devpath: "/devices/virtio/block",
                    sectors: 20_971_520,
                },
                BlockEntry {
                    name: String::from("vda1"),
                    major: 254,
                    minor: 1,
                    whole: false,
                    devpath: "/devices/virtio/block",
                    sectors: 262_144,
                },
                BlockEntry {
                    name: String::from("sda"),
                    major: 8,
                    minor: 0,
                    whole: true,
                    devpath: "/devices/ahci/block",
                    sectors: 4_194_304,
                },
            ],
        };
        let text = partitions_text(&numbering);
        let mut lines = text.lines();
        assert_eq!(lines.next().unwrap(), "major minor  #blocks  name");
        assert_eq!(lines.next().unwrap(), "");
        assert!(text.contains(" 10485760 vda\n"), "{text}");
        assert!(text.contains(" 131072 vda1\n"), "{text}");
        assert!(text.contains(" 2097152 sda\n"), "{text}");
        // Each name under the major its own driver gave it, which is how a
        // program tells the two disks apart without asking either driver.
        assert!(text.contains("   8    0 "), "{text}");
    }

    /// A machine with no block device still gets the header and its blank
    /// line: the tools that read this file read the columns after it, not the
    /// file's emptiness.
    #[test]
    fn a_machine_with_no_disk_still_has_the_header() {
        let text = partitions();
        assert!(
            text.starts_with("major minor  #blocks  name\n\n"),
            "{text:?}"
        );
    }

    /// What a render the machine cannot afford does: it answers `ENOMEM`, and it
    /// answers it *before* the body grows, so a reader is told "not now" rather
    /// than handed a truncated file.
    ///
    /// The room is the machine's frame allocator in production. A host test
    /// cannot make `try_reserve` fail on purpose, so the same judgement is
    /// reachable through `format_map_lines_within`'s budget: both say "this much
    /// cannot be had", which is the only thing the renderer asks about the
    /// machine. The counterfactual is the missing budget check - without it the
    /// short-room call below would answer a body one byte shorter and pass.
    #[test]
    fn a_body_the_machine_cannot_afford_is_refused_not_truncated() {
        let lines = [MapLine {
            start: 0x7f7986_e00000,
            end: 0x7f7987_3f4000,
            prot: MapFlags::READ | MapFlags::USER,
            shared: false,
            offset: 0,
            dev: (0x103, 0x03),
            inode: 15_656_790,
            name: Some(alloc::sync::Arc::from("/usr/lib/locale/locale-archive")),
        }];
        let exact = format_map_lines(lines.iter()).expect("one record fits a machine");
        assert_eq!(
            format_map_lines_within(lines.iter(), exact.len()),
            Ok(exact.clone())
        );
        assert_eq!(
            format_map_lines_within(lines.iter(), exact.len() - 1),
            Err(VfsError::NoMemory),
            "a body one byte short of its room is ENOMEM, not a shorter file"
        );
    }

    /// The node whose body is a program's mapping table renders through its
    /// [`LargeGenerator`], and that generator's refusal is the reader's: this is
    /// the half that makes the body fallible at all, so `maps` can answer
    /// `ENOMEM` instead of letting the heap end the machine.
    ///
    /// Without the `large` field the same node answers `NoEntry` (its `generate`
    /// is the empty one), which is what the first assertion quotes.
    #[test]
    fn a_generated_file_carries_its_body_generators_refusal_to_the_reader() {
        let file = ProcFile {
            ino: next_ino(),
            owner: Inherited::new(),
            generate: Box::new(|| None),
            large: Some(Box::new(|| Err(VfsError::NoMemory))),
            capture: None,
            mode: 0,
            size: 0,
            describes: None,
            rendered: RefLock::new(None),
        };
        let mut buf = [0u8; 8];
        assert_eq!(
            file.read_at(0, &mut buf),
            Err(VfsError::NoMemory),
            "the generator's refusal is the reader's errno"
        );

        let served = ProcFile {
            ino: next_ino(),
            owner: Inherited::new(),
            generate: Box::new(|| None),
            large: Some(Box::new(|| Ok(String::from("large\n").into_bytes()))),
            capture: None,
            mode: 0,
            size: 0,
            describes: None,
            rendered: RefLock::new(None),
        };
        assert_eq!(served.read_at(0, &mut buf), Ok(6));
        assert_eq!(&buf[..6], b"large\n");
        // The snapshot is held, so a second read serves the same body.
        assert_eq!(served.read_at(0, &mut buf), Ok(6));
    }

    /// The named-line shape, pinned against a line Linux actually printed: the
    /// two are byte for byte the same, which is the only specification
    /// `/proc/<pid>/maps` has.
    #[test]
    fn a_named_mapping_lands_in_the_column_linux_prints_it_in() {
        let text = format_maps(&[MapLine {
            start: 0x7f7986_e00000,
            end: 0x7f7987_3f4000,
            prot: MapFlags::READ | MapFlags::USER,
            shared: false,
            offset: 0,
            dev: (0x103, 0x03),
            inode: 15_656_790,
            name: Some(alloc::sync::Arc::from("/usr/lib/locale/locale-archive")),
        }]);
        assert!(
            text.starts_with("7f7986e00000-7f79873f4000 r--p 00000000 103:03 15656790"),
            "{text:?}"
        );
        assert_eq!(
            text.find('/'),
            Some(MAPS_NAME_COLUMN),
            "the name starts where Linux starts it"
        );
        assert!(
            text.ends_with("/usr/lib/locale/locale-archive\n"),
            "{text:?}"
        );
        // Everything between the inode and the name is the padding, and the
        // padding is spaces - a tab there would break a reader that counts.
        let prefix = "7f7986e00000-7f79873f4000 r--p 00000000 103:03 15656790".len();
        assert!(
            text[prefix..MAPS_NAME_COLUMN].bytes().all(|b| b == b' '),
            "the name column is reached with spaces: {:?}",
            &text[prefix..MAPS_NAME_COLUMN]
        );
    }

    /// The permission column is the *grant*, not the bit this kernel records
    /// "the range is present" in: a mapping nobody may touch prints `---p`,
    /// which is the line Linux prints for the same reservation (measured,
    /// the probe_maps_prot.c probe: `7f9132fd1000-7f9132fd3000 ---p
    /// 00000000 00:00 0`).
    ///
    /// The counterfactual is the shape this replaced: printed from the internal
    /// `READ` bit, a `PROT_NONE` reservation read `r--p`, and a tool that
    /// branches on that column would try to read a range whose every access
    /// takes a fault - the divergence `t-maps` pins.
    #[test]
    fn a_permission_column_is_the_grant_and_not_the_present_bit() {
        let user = MapFlags::USER;
        assert_eq!(granted(user | MapFlags::READ), MapFlags::READ);
        assert_eq!(
            granted(user | MapFlags::READ | MapFlags::WRITE),
            MapFlags::READ | MapFlags::WRITE
        );
        assert_eq!(
            granted(user | MapFlags::READ | MapFlags::EXEC),
            MapFlags::READ | MapFlags::EXEC
        );
        assert_eq!(
            granted(MapFlags::READ),
            MapFlags::empty(),
            "PROT_NONE is present and grants nothing"
        );
        assert_eq!(
            granted(MapFlags::READ | MapFlags::WRITE | MapFlags::COW),
            MapFlags::empty(),
            "the copy-on-write bit is not a permission either"
        );
        let text = format_maps(&[MapLine {
            start: 0x7f91_32fd_1000,
            end: 0x7f91_32fd_3000,
            prot: granted(MapFlags::READ),
            shared: false,
            offset: 0,
            dev: (0, 0),
            inode: 0,
            name: None,
        }]);
        assert_eq!(text, "7f9132fd1000-7f9132fd3000 ---p 00000000 00:00 0 \n");
    }

    /// One whole `smaps` record, byte for byte against the record real Linux
    /// printed for the same shape (host, 2026-10-18: a private anonymous
    /// mapping of two pages with one of them resident, `docs/notes/probes/probe_smaps.c`).
    ///
    /// Every line, the order of them and the column each number ends in are the
    /// file's whole contract: its readers are parsers (`smem`, `ps_mem`, and
    /// everything that asks how much of a compositor's buffer is resident), so a
    /// missing or renamed line is the difference between this kernel's memory
    /// being visible and it not being there.
    ///
    /// The one line that is *not* Linux's own is `VmFlags`, and what it leaves
    /// out are the two words this kernel cannot stand behind: `ac` (this mapping
    /// is overcommit-accounted) and `sd` (soft-dirty tracking, a state nothing
    /// here records). Both are named in `docs/uapi/` §5.2 with Linux's own line
    /// beside them; the words that remain are `vma_flags`' documented rule.
    #[test]
    fn a_smaps_record_has_linuxs_lines_in_linuxs_order() {
        let text = format_smaps(&[SmapsLine {
            map: MapLine {
                start: 0x7f_3ab9_6ca000,
                end: 0x7f_3ab9_6cc000,
                prot: MapFlags::READ | MapFlags::WRITE,
                shared: false,
                offset: 0,
                dev: (0, 0),
                inode: 0,
                name: None,
            },
            rss_pages: 1,
            anonymous: true,
            locked: false,
        }]);
        assert_eq!(
            text,
            concat!(
                "7f3ab96ca000-7f3ab96cc000 rw-p 00000000 00:00 0 \n",
                "Size:                  8 kB\n",
                "KernelPageSize:        4 kB\n",
                "MMUPageSize:           4 kB\n",
                "Rss:                   4 kB\n",
                "Pss:                   4 kB\n",
                "Pss_Dirty:             4 kB\n",
                "Shared_Clean:          0 kB\n",
                "Shared_Dirty:          0 kB\n",
                "Private_Clean:         0 kB\n",
                "Private_Dirty:         4 kB\n",
                "Referenced:            4 kB\n",
                "Anonymous:             4 kB\n",
                "KSM:                   0 kB\n",
                "LazyFree:              0 kB\n",
                "AnonHugePages:         0 kB\n",
                "ShmemPmdMapped:        0 kB\n",
                "FilePmdMapped:         0 kB\n",
                "Shared_Hugetlb:        0 kB\n",
                "Private_Hugetlb:       0 kB\n",
                "Swap:                  0 kB\n",
                "SwapPss:               0 kB\n",
                "Locked:                0 kB\n",
                "THPeligible:           0\n",
                "ProtectionKey:         0\n",
                "VmFlags: rd wr mr mw me \n",
            ),
            "the record's lines are Linux's, in Linux's order"
        );
    }

    /// A value wider than one digit ends in the *same* column, which is the
    /// half of the layout a test with one-digit numbers cannot see: Linux
    /// prints `8` and `1516` with both ending in column 24, and a reader that
    /// splits the file on whitespace still finds the number in the same field.
    #[test]
    fn a_wider_value_keeps_the_column_linux_puts_it_in() {
        // The two lines are copied from the host's own file (`probe_smaps.out`,
        // the `[heap]` record and a library record).
        let one = "Size:                136 kB";
        let four = "Size:               1516 kB";
        assert_eq!(one.len(), 27);
        assert_eq!(four.len(), 27);
        let line = |start, end| SmapsLine {
            map: MapLine {
                start,
                end,
                prot: MapFlags::READ | MapFlags::WRITE,
                shared: false,
                offset: 0,
                dev: (0, 0),
                inode: 0,
                name: None,
            },
            rss_pages: 0,
            anonymous: true,
            locked: false,
        };
        let text = format_smaps(&[line(0x55f4_db03_6000, 0x55f4_db05_8000)]);
        assert!(text.contains(one), "{text:?}");
        let text = format_smaps(&[line(0x7f42_7140_0000, 0x7f42_7157_b000)]);
        assert!(text.contains(four), "{text:?}");
    }

    /// Nothing resident is every number zero - including `Anonymous`, whose
    /// subject is the *kind* of page rather than how many there are: a mapping
    /// whose pages have never arrived is mapped, and unmaterialised.
    #[test]
    fn a_record_with_nothing_resident_is_all_zeroes() {
        let text = format_smaps(&[SmapsLine {
            map: MapLine {
                start: 0x7f_0000_0000,
                end: 0x7f_0002_0000,
                prot: MapFlags::READ,
                shared: false,
                offset: 0,
                dev: (0, 0),
                inode: 0,
                name: None,
            },
            rss_pages: 0,
            anonymous: true,
            locked: false,
        }]);
        // Size is the mapping's own length; every accounting line is zero.
        assert!(text.contains("Size:                128 kB\n"), "{text:?}");
        for zero in [
            "Rss:",
            "Pss:",
            "Pss_Dirty:",
            "Shared_Clean:",
            "Shared_Dirty:",
            "Private_Clean:",
            "Private_Dirty:",
            "Referenced:",
            "Anonymous:",
            "Swap:",
            "Locked:",
        ] {
            let needle = alloc::format!("{zero:<16}{:>8} kB\n", 0);
            assert!(text.contains(&needle), "{zero} is zero in {text:?}");
        }
    }

    /// The `VmFlags` words this kernel prints, per shape, against Linux's own
    /// (measured, `probe_smaps.out`): a guard page prints `mr mw me` because
    /// `mprotect` may grant any protection, a shared mapping adds `sh` and `ms`,
    /// and an executable one adds `ex` - and the trailing space before the
    /// newline is Linux's, because each word is written followed by one.
    #[test]
    fn the_flags_are_the_words_this_kernel_can_stand_behind() {
        let flags = |prot, shared| {
            vma_flags(&MapLine {
                start: 0,
                end: 4096,
                prot,
                shared,
                offset: 0,
                dev: (0, 0),
                inode: 0,
                name: None,
            })
            .join(" ")
        };
        assert_eq!(
            flags(MapFlags::READ | MapFlags::WRITE, false),
            "rd wr mr mw me"
        );
        assert_eq!(
            flags(MapFlags::READ | MapFlags::EXEC, false),
            "rd ex mr mw me"
        );
        assert_eq!(flags(MapFlags::USER, true), "sh mr mw me ms");
        assert_eq!(
            flags(MapFlags::READ | MapFlags::WRITE | MapFlags::USER, true),
            "rd wr sh mr mw me ms"
        );
    }

    /// An unnamed mapping is the prefix and the space a name would have
    /// followed - *not* a line padded out to the name column with nothing in
    /// it, which is what Linux prints and what a reader splitting on
    /// whitespace can tell apart from a name of spaces.
    #[test]
    fn an_unnamed_mapping_ends_after_the_space_no_name_followed() {
        let text = format_maps(&[MapLine {
            start: 0x7f7987_61b000,
            end: 0x7f7987_623000,
            prot: MapFlags::READ | MapFlags::WRITE | MapFlags::USER,
            shared: false,
            offset: 0,
            dev: (0, 0),
            inode: 0,
            name: None,
        }]);
        assert_eq!(text, "7f798761b000-7f7987623000 rw-p 00000000 00:00 0 \n");
        assert!(text.len() < MAPS_NAME_COLUMN);
    }

    /// The fourth permission character is the *shared* bit, and the other
    /// three are the mapping's own bits - a `PROT_NONE` range prints `---p`
    /// rather than a plausible-looking `r`, because it is not readable.
    #[test]
    fn the_permission_word_spells_the_mapping_out() {
        let word = |prot: MapFlags, shared: bool| {
            let text = format_maps(&[MapLine {
                start: 0x1000,
                end: 0x2000,
                prot,
                shared,
                offset: 0,
                dev: (0, 0),
                inode: 0,
                name: None,
            }]);
            // `00001000-00002000 r--p ...`: 8 + 1 + 8 + 1 bytes before the
            // permission word.
            String::from(&text[18..22])
        };
        assert_eq!(word(MapFlags::READ | MapFlags::USER, false), "r--p");
        assert_eq!(
            word(MapFlags::READ | MapFlags::WRITE | MapFlags::USER, true),
            "rw-s"
        );
        assert_eq!(
            word(MapFlags::READ | MapFlags::EXEC | MapFlags::USER, false),
            "r-xp"
        );
        assert_eq!(word(MapFlags::empty(), false), "---p");
    }

    /// Read a whole generated file, the way `cat` does.
    fn read(node: &Arc<dyn Inode>) -> String {
        let mut out = Vec::new();
        let mut buf = [0u8; 256];
        loop {
            let n = node.read_at(out.len() as u64, &mut buf).expect("a read");
            if n == 0 {
                break;
            }
            out.extend_from_slice(&buf[..n]);
        }
        String::from_utf8(out).expect("utf-8")
    }

    #[test]
    fn the_bus_tree_lists_the_functions_the_kernel_found() {
        // The device list is global, so this test takes its turn with the
        // others that publish one.
        let _lock = crate::pci::test_lock::take();
        let mut disk = crate::pci::Device::fixture(0, 3, 0);
        disk.driver = Some("virtio-pci");
        let mut bridge = crate::pci::Device::fixture(0, 1, 2);
        bridge.header_type = 0x01;
        bridge.bridge = Some(0x01);
        let behind = crate::pci::Device::fixture(1, 0, 0);
        crate::pci::publish(alloc::vec![disk, bridge, behind]);

        let fs = ProcFs::new();
        let pci = fs
            .root()
            .lookup("bus")
            .unwrap()
            .lookup("pci")
            .expect("the fallback pciutils' second access method needs");

        // `devices`: one line per function, and every line the seventeen
        // numbers pciutils' parser insists on.
        let devices = read(&pci.lookup("devices").unwrap());
        let lines: Vec<&str> = devices.lines().collect();
        assert_eq!(lines.len(), 3);
        assert!(
            lines[0].starts_with("0018\t1af41001\tb\t"),
            "{:?}",
            lines[0]
        );
        assert!(lines[0].ends_with("\tvirtio-pci"), "{:?}", lines[0]);
        assert!(
            lines[2].starts_with("0100\t1af41001\tb\t"),
            "{:?}",
            lines[2]
        );
        assert!(lines[2].ends_with('\t'), "an unclaimed device names nobody");

        // The bus directories, one per bus that has a device, each holding
        // the functions on it under Linux's `<dev>.<func>` names. They sit
        // beside `devices`, which is the other thing the directory holds.
        let mut buses: Vec<String> = Vec::new();
        for (name, kind) in pci.read_dir().unwrap() {
            match kind {
                NodeKind::File => assert_eq!(name, "devices"),
                NodeKind::Dir => buses.push(name),
                other => panic!("{name} is a {other:?}"),
            }
        }
        buses.sort();
        assert_eq!(buses, alloc::vec![String::from("00"), String::from("01")]);

        let bus0 = pci.lookup("00").unwrap();
        let mut names: Vec<String> = bus0
            .read_dir()
            .unwrap()
            .into_iter()
            .map(|(name, kind)| {
                assert_eq!(kind, NodeKind::File);
                name
            })
            .collect();
        names.sort();
        assert_eq!(
            names,
            alloc::vec![String::from("01.2"), String::from("03.0")]
        );
        assert!(pci.lookup("01").unwrap().lookup("00.0").is_ok());
        // A bus that is not there names nothing rather than an empty
        // directory: a listing must not invent one.
        assert!(pci.lookup("ff").is_err());

        // Each function's file is its configuration space - 256 bytes of it,
        // the most mechanism 1 can address.
        let config = bus0.lookup("03.0").unwrap();
        assert_eq!(config.metadata().kind, NodeKind::File);
        assert_eq!(config.metadata().size, 256);

        crate::pci::publish(Vec::new());
    }

    /// A `numa_maps` line is the start alone - no `-end`, unlike `maps` - and
    /// the counts are the resident pages and nothing else: `anon` only for a
    /// range whose pages are the mapping's own, `dirty` always (the rule
    /// `smaps` applies), `active=0` because there is no LRU to be active on,
    /// and `N0` the resident count because there is one node. All measured on
    /// a current host first (`docs/notes/probes/probe_numamaps2.c`, Linux 7.2.11):
    /// `7f9092bdf000 default anon=1 dirty=1 active=0 N0=1 kernelpagesize_kB=4`.
    #[test]
    fn a_numa_maps_line_is_the_start_the_policy_and_the_resident_count() {
        let line = |start, pages, anonymous, name| SmapsLine {
            map: MapLine {
                start,
                end: start + 0x4000,
                prot: MapFlags::READ | MapFlags::WRITE | MapFlags::USER,
                shared: false,
                offset: 0,
                dev: (0, 0),
                inode: 0,
                name,
            },
            rss_pages: pages,
            anonymous,
            locked: false,
        };
        let text = format_numa_maps(&[
            line(0x7f90_92bd_f000, 1, true, None),
            line(
                0x7f90_92bb_5000,
                1,
                false,
                Some(alloc::sync::Arc::from("/bin/sh")),
            ),
            line(
                0x7f90_92ba_9000,
                0,
                false,
                Some(alloc::sync::Arc::from("/bin/sh")),
            ),
            line(
                0x55_5555_4000,
                3,
                true,
                Some(alloc::sync::Arc::from("[heap]")),
            ),
            line(
                0x7f90_92b0_0000,
                2,
                true,
                Some(alloc::sync::Arc::from("[vdso]")),
            ),
        ]);
        let lines: Vec<&str> = text.lines().collect();
        assert_eq!(
            lines[0],
            "7f9092bdf000 default anon=1 dirty=1 active=0 N0=1 kernelpagesize_kB=4"
        );
        assert_eq!(
            lines[1],
            "7f9092bb5000 default file=/bin/sh dirty=1 active=0 N0=1 kernelpagesize_kB=4"
        );
        // A range with nothing resident says the name and the policy, and no
        // number at all - which is what the host printed for an untouched
        // mapping of a file it could still name.
        assert_eq!(lines[2], "7f9092ba9000 default file=/bin/sh");
        assert_eq!(
            lines[3],
            "5555554000 default heap anon=3 dirty=3 active=0 N0=3 kernelpagesize_kB=4"
        );
        // A name that is not a path is not printed: `[vdso]` carries no
        // `file=` on Linux either.
        assert_eq!(
            lines[4],
            "7f9092b00000 default anon=2 dirty=2 active=0 N0=2 kernelpagesize_kB=4"
        );
    }

    /// A path's space and tab are written `\040` and `\011` - measured, with a
    /// path carrying both - because a `numa_maps` line is whitespace-separated
    /// and a name that broke it would break the count a reader is after.
    #[test]
    fn a_numa_maps_path_escapes_what_would_break_the_line() {
        let text = format_numa_maps(&[SmapsLine {
            map: MapLine {
                start: 0x1000,
                end: 0x2000,
                prot: MapFlags::READ | MapFlags::USER,
                shared: true,
                offset: 0,
                dev: (0, 0),
                inode: 0,
                name: Some(alloc::sync::Arc::from("/tmp/a b\tc.bin")),
            },
            rss_pages: 1,
            anonymous: false,
            locked: false,
        }]);
        assert!(
            text.starts_with("00001000 default file=/tmp/a\\040b\\011c.bin"),
            "{text:?}"
        );
    }

    /// `smaps_rollup` is the *bounds* of the address space under a `[rollup]`
    /// name, then the twenty-two field lines that survive the summing: the
    /// three per-mapping sizes and the three per-mapping flags drop out, and
    /// the three `Pss_*` that only a total can carry come in. Measured on a
    /// current host (`docs/notes/probes/probe_rollup.c`).
    #[test]
    fn the_rollup_is_one_record_for_the_whole_space() {
        let line = |start, end, pages, anonymous| SmapsLine {
            map: MapLine {
                start,
                end,
                prot: MapFlags::READ | MapFlags::WRITE | MapFlags::USER,
                shared: false,
                offset: 0,
                dev: (0, 0),
                inode: 0,
                name: None,
            },
            rss_pages: pages,
            anonymous,
            locked: false,
        };
        let text = format_smaps_rollup(&[
            line(0x0000_1000, 0x0000_2000, 1, true),
            line(0x0000_2000, 0x0000_3000, 2, false),
        ]);
        let mut lines = text.lines();
        let header = lines.next().expect("a header");
        assert_eq!(
            header,
            "00001000-00003000 ---p 00000000 00:00 0                                  [rollup]"
        );
        // The name is in the same column a `maps` line names its mapping,
        // which is what lets one parser read both.
        assert_eq!(header.find("[rollup]"), Some(MAPS_NAME_COLUMN));

        let keys: Vec<&str> = lines
            .filter_map(|l| l.split_once(':').map(|(k, _)| k))
            .collect();
        assert_eq!(
            keys,
            alloc::vec![
                "Rss",
                "Pss",
                "Pss_Dirty",
                "Pss_Anon",
                "Pss_File",
                "Pss_Shmem",
                "Shared_Clean",
                "Shared_Dirty",
                "Private_Clean",
                "Private_Dirty",
                "Referenced",
                "Anonymous",
                "KSM",
                "LazyFree",
                "AnonHugePages",
                "ShmemPmdMapped",
                "FilePmdMapped",
                "Shared_Hugetlb",
                "Private_Hugetlb",
                "Swap",
                "SwapPss",
                "Locked",
            ]
        );
        // The numbers are the sums of the same numbers `smaps` prints: 12 kB
        // resident in all, 4 of it anonymous and 8 of it an object's.
        assert!(text.contains("Rss:                  12 kB\n"), "{text:?}");
        assert!(text.contains("Pss_Anon:              4 kB\n"), "{text:?}");
        assert!(text.contains("Pss_File:              8 kB\n"), "{text:?}");
        assert!(text.contains("Anonymous:             4 kB\n"), "{text:?}");
        assert!(text.contains("Private_Dirty:        12 kB\n"), "{text:?}");
    }

    /// One process record for the test below: the fields the rule reads, and
    /// the defaults the rest of the file never asks a fixture for.
    ///
    /// `group` is what the record's `pid` carries (the thread group leader's
    /// id) while `ppid` is the **group of the task that forked it** - the two
    /// numbers this item keeps apart, so a fixture that set one from the other
    /// would hide the rule it is a fixture for. The host's `Process` is the
    /// same shape the machine's snapshot is, which is the point of the mirror.
    fn process(
        group: usize,
        tid: usize,
        parent: Option<usize>,
        ppid: usize,
        state: char,
    ) -> Process {
        Process {
            comm: alloc::string::String::from("t"),
            exe: alloc::string::String::new(),
            argv: Default::default(),
            env: Default::default(),
            cwd: alloc::string::String::from("/"),
            state,
            pid: group,
            tid,
            parent,
            ppid,
            pgid: group,
            session: 0,
            threads: 1,
            rss_pages: 0,
            virtual_pages: 0,
            nice: 0,
            exit_signal: 17,
            cpu: (0, 0, 0, 0),
            cpu_own: (0, 0),
            switches: (0, 0),
            start_nanos: 0,
            umask: 0o022,
            no_new_privs: false,
            seccomp_mode: 0,
            seccomp_filters: 0,
            cap_inheritable: 0,
            cap_permitted: 0,
            cap_effective: 0,
            cap_bounding: 0,
            groups: alloc::vec::Vec::new(),
            peak_pages: 0,
            hwm_frames: 0,
            pending: 0,
            blocked: 0,
            ignored: 0,
            caught: 0,
            fd_slots: 0,
            sig_queued: 0,
            sig_pending_limit: 0,
            // An ordinary process's field 25 is the infinity word; a test that
            // wants a finite one sets `rsslim` itself (§6.111's host test does).
            rsslim: crate::abi::RLIM_INFINITY,
            // No death has been recorded for a freshly made task: field 52 is
            // the zero Linux reads for every live process (§6.112).
            exit_code: 0,
            // A fixture has no program image and no mappings: the three
            // addresses are zero and the three books empty. A test that wants
            // a loaded image sets both itself (§6.117's host tests do).
            image: crate::mm::ImageBounds::default(),
            books: (0, 0, 0),
            rss_split: (0, 0, 0),
            locked_pages: 0,
            // No controlling terminal: field 7 is the zero and field 8 the
            // `-1` Linux prints for a process that has acquired none. A test
            // that wants a terminal sets both itself (§6.129's host test does).
            tty_nr: 0,
            terminal_foreground: None,
            timers: alloc::vec::Vec::new(),
            minflt: 0,
            cminflt: 0,
            minflt_own: 0,
            // A quiet, exec'd, single-threaded process on a machine that draws
            // its layouts: Linux reads `0x400000` for exactly this shape
            // (the flags2.c probe), and a test that wants a
            // corpse or a forked child sets the field itself (§6.131).
            flags: crate::abi::stat_flags(false, false, false, false, true),
        }
    }

    /// A task's `children` file lists the children **it** forked - by the link
    /// and not by the group - which is item 64's residual and the rule one
    /// probe settled. Measured on a current host
    /// (`docs/notes/probes/probe_children_owner.c`, Linux 7.2.11): a child forked by a
    /// non-leader thread was listed under that thread's `task/<tid>/children`
    /// alone, while the leader's file carried the leader's own child.
    ///
    /// The two other clauses are the file's: a **thread** goes on no list (the
    /// measurement's `pthread_create`d thread was on neither file), and a
    /// **corpse stays** until it is reaped - `Z` is what the exit writes, so the
    /// state letter is the only thing telling the two apart from a live child.
    #[test]
    fn a_children_file_lists_the_children_the_task_itself_forked() {
        // The leader 40 (nobody forked it); a thread 41 of that group, whose
        // own parent is the leader; a child the leader forked 42; a child the
        // *thread* forked 43 - whose `parent` is the thread 41 while its `ppid`
        // is the group 40, which is the whole point; and 42's own child 44, a
        // corpse.
        let table = alloc::vec![
            process(40, 40, None, 0, 'S'),
            process(40, 41, Some(40), 40, 'S'),
            process(42, 42, Some(40), 40, 'S'),
            process(43, 43, Some(41), 40, 'S'),
            process(44, 44, Some(42), 42, 'Z'),
        ];
        assert_eq!(
            child_slots(&table, 40),
            alloc::vec![42],
            "the leader's own child, and not the thread's nor the thread itself"
        );
        assert_eq!(
            child_slots(&table, 41),
            alloc::vec![43],
            "the forking thread's own child"
        );
        assert_eq!(child_slots(&table, 42), alloc::vec![44], "a corpse stays");
        assert_eq!(
            child_slots(&table, 43),
            alloc::vec![],
            "and a task that forked nobody has an empty list"
        );
        // The filter is the *link*: a task whose parent is nobody is on no
        // file, and asking for a slot nobody holds answers nothing.
        assert_eq!(child_slots(&table, 44), alloc::vec![]);
        assert_eq!(child_slots(&table, 99), alloc::vec![]);
    }

    /// `/proc/<pid>/pagemap` answers 8-byte words or refuses the read, and the
    /// offset is a **byte** offset even though a caller thinks in page indices.
    ///
    /// Measured on Linux 7.2.14 (the q.c probe): a `pread` of 8 bytes
    /// at `page * 8` answers a word; the same read at `page * 8 + 1` is
    /// `EINVAL(22)`; a 4-byte buffer is `EINVAL(22)` too. Past the top of the
    /// address space (`limit / PAGE_SIZE` words) there is nothing to answer, and
    /// that emptiness is an end-of-file - the measured `0` bytes at `1 << 40` -
    /// while a read that starts inside the space and runs past its top answers
    /// the words it has.
    /// A `/proc/sys` count is digits and nothing else, with `INT_MAX` as its
    /// ceiling - measured on a current host (the r.c probe,
    /// Linux 7.2.14): `abc`, `-1` and `2147483648` are each `EINVAL` with the
    /// value untouched, `0` is a legal count, and the text a tool writes ends
    /// in a newline.
    #[test]
    fn a_sysctl_count_is_digits_and_no_more() {
        assert_eq!(super::sysctl_count("16384\n"), Ok(16384));
        assert_eq!(super::sysctl_count("0\n"), Ok(0));
        assert_eq!(super::sysctl_count(" 524288 "), Ok(524288));
        assert_eq!(
            super::sysctl_count(&alloc::format!("{}\n", i32::MAX as usize)),
            Ok(i32::MAX as usize)
        );
        for bad in ["abc\n", "-1\n", "2147483648\n", "\n", "", "1_0\n"] {
            assert_eq!(
                super::sysctl_count(bad),
                Err(VfsError::Invalid),
                "{bad:?} is not a count"
            );
        }
    }

    #[test]
    fn a_pagemap_read_is_whole_words_or_refused() {
        use super::pagemap_span;
        use crate::vfs::VfsError;
        let limit = 4 * crate::mm::pframe::PAGE_SIZE;
        assert_eq!(pagemap_span(0, 8, limit), Ok((0, 1)), "one word, one page");
        assert_eq!(
            pagemap_span(8, 16, limit),
            Ok((1, 2)),
            "the offset counts bytes, the answer counts pages"
        );
        assert_eq!(
            pagemap_span(1, 8, limit),
            Err(VfsError::Invalid),
            "an unaligned offset is not a short read"
        );
        assert_eq!(pagemap_span(0, 4, limit), Err(VfsError::Invalid));
        assert_eq!(
            pagemap_span(4 * 8, 8, limit),
            Ok((4, 0)),
            "at the top of the address space: end of file, not an error"
        );
        assert_eq!(pagemap_span(6 * 8, 8, limit), Ok((6, 0)));
        assert_eq!(
            pagemap_span(3 * 8, 3 * 8, limit),
            Ok((3, 1)),
            "a read that starts inside the space answers the words that are there"
        );
        assert_eq!(pagemap_span(0, 0, limit), Ok((0, 0)));
    }

    /// What the word means, against the values measured on Linux 7.2.14's own
    /// pages (the p.c probe, an unprivileged reader, so the frame
    /// number is zeroed by the kernel on both sides):
    ///
    /// - a touched private anonymous page reads `0x8180_0000_0000_0000`
    ///   (present, exclusive, soft-dirty);
    /// - an untouched page of that same mapping reads `0x0080_0000_0000_0000`
    ///   (inside a VMA, soft-dirty alone);
    /// - a touched private **file** page reads `0xa180_0000_0000_0000` (also
    ///   file-page);
    /// - a touched `MAP_SHARED|MAP_ANONYMOUS` page reads file-page **without**
    ///   exclusive, because two processes own it;
    /// The offset of `/proc/<pid>/mem` **is** a virtual address, and the two
    /// refusals are split the way Linux splits them.
    ///
    /// A negative `loff_t` never reaches this function - the fd layer answers
    /// `EINVAL(22)` first (measured: `pread(fd, …, -8)`) - so the guard on the
    /// top bit is the same answer arriving by the only door left open to it. An
    /// address at or above the user limit is `EIO(5)`, which is Linux's answer
    /// at `1 << 47` as surely as at a hole inside a mapping
    /// (the n.c probe). Everything below it is asked about, and
    /// address `0` is included: what Linux refuses there, it refuses from the
    /// page walk - `EIO` for a page no VMA covers - not from the offset check.
    #[test]
    fn a_mem_offset_is_an_address_or_a_refusal() {
        use super::mem_address;
        use crate::vfs::VfsError;
        let limit = crate::mm::elf::USER_LIMIT;
        assert_eq!(mem_address(0, limit).ok(), Some(0));
        assert_eq!(mem_address(0x4000, limit).ok(), Some(0x4000));
        assert_eq!(mem_address((limit - 1) as u64, limit).ok(), Some(limit - 1));
        assert_eq!(
            mem_address(limit as u64, limit).err(),
            Some(VfsError::Unmapped),
            "an address at the top of the user half is EIO, not a short read"
        );
        assert_eq!(
            mem_address((1u64 << 48) + 0x1000, limit).err(),
            Some(VfsError::Unmapped),
            "and so is anything past it"
        );
        assert_eq!(
            mem_address(u64::MAX - 0xfff, limit).err(),
            Some(VfsError::Invalid),
            "a negative loff_t reaches the node as its top bit set"
        );
    }

    /// - an address outside every VMA reads `0` - measured at `vaddr 0`, where
    ///   Linux answers all-zero, soft-dirty included.
    ///
    /// A word built the other way round (soft-dirty only when a frame exists,
    /// or exclusive whenever present) passes one of these and fails its
    /// neighbour, which is what makes the table a pin and not a courtesy.
    #[test]
    fn a_pagemap_word_names_the_facts_it_can_answer() {
        use super::{
            PAGEMAP_EXCLUSIVE, PAGEMAP_FILE_OR_SHARED_ANON, PAGEMAP_PRESENT, PAGEMAP_SOFT_DIRTY,
            pagemap_entry,
        };
        assert_eq!(
            pagemap_entry(false, false, false, false),
            0,
            "outside every VMA the page belongs to nobody"
        );
        assert_eq!(
            pagemap_entry(false, true, false, false),
            PAGEMAP_SOFT_DIRTY,
            "inside a VMA with no frame: soft-dirty alone"
        );
        assert_eq!(
            pagemap_entry(true, true, false, false),
            PAGEMAP_PRESENT | PAGEMAP_EXCLUSIVE | PAGEMAP_SOFT_DIRTY,
            "a touched private anonymous page, the host's 0x8180_…"
        );
        assert_eq!(
            pagemap_entry(true, true, true, false),
            PAGEMAP_PRESENT | PAGEMAP_EXCLUSIVE | PAGEMAP_FILE_OR_SHARED_ANON | PAGEMAP_SOFT_DIRTY,
            "a touched private file page, the host's 0xa180_…"
        );
        assert_eq!(
            pagemap_entry(true, true, true, true),
            PAGEMAP_PRESENT | PAGEMAP_FILE_OR_SHARED_ANON | PAGEMAP_SOFT_DIRTY,
            "a shared page is a file-like page and is not exclusively mapped"
        );
        assert_eq!(
            pagemap_entry(true, true, false, true),
            PAGEMAP_PRESENT | PAGEMAP_SOFT_DIRTY,
            "sharing removes exclusive, nothing else"
        );
        assert_eq!(
            PAGEMAP_PRESENT | PAGEMAP_EXCLUSIVE | PAGEMAP_SOFT_DIRTY,
            0x8180_0000_0000_0000,
            "the measured value itself, not only the names"
        );
        assert_eq!(
            PAGEMAP_PRESENT | PAGEMAP_EXCLUSIVE | PAGEMAP_FILE_OR_SHARED_ANON | PAGEMAP_SOFT_DIRTY,
            0xa180_0000_0000_0000
        );
    }

    /// `/proc/meminfo` carries the keys its Linux consumers require, in
    /// Linux's order, and the fields that name memory this machine does not
    /// have read zero.
    ///
    /// The counterfactual is the failure that produced this test: `sys-info`
    /// 0.9.0's `mem_info()` reads `/proc/meminfo`, parses it into a map and
    /// then *requires* `MemTotal`, `MemFree`, `Buffers`, `Cached`,
    /// `MemAvailable` (or `SReclaimable` + `Shmem`), `SwapTotal` and
    /// `SwapFree`; a missing key is `Error::Unknown`. `effective-limits`
    /// 0.5.5/0.7.0 wraps every `sys_info::Error` as its `SysInfo` variant,
    /// whose `Display` is `sysinfo failure`, and `rustup`'s
    /// `diskio::unpack_ram` logs that as `can't determine memory limit: …`
    /// (`docs/notes/` §8.0.22, item 344). The file this kernel printed until
    /// 2026-11-24 had three keys and failed that parse at `Buffers`; this test
    /// fails the same way if any required key disappears, and it also pins the
    /// zeros so a future "plausible" number cannot quietly replace one.
    #[test]
    fn meminfo_carries_the_keys_linux_consumers_require() {
        use super::meminfo_text;

        let total = 523_776u64;
        let free = 261_120u64;
        let text = meminfo_text(total, free);

        let mut keys = alloc::vec::Vec::new();
        let mut kb = alloc::vec::Vec::new();
        for line in text.lines() {
            let mut fields = line.split_whitespace();
            keys.push(fields.next().expect("every line has a label"));
            kb.push(
                fields
                    .next()
                    .expect("every line has a number")
                    .parse::<u64>()
                    .expect("the number is a decimal"),
            );
            assert_eq!(fields.next(), Some("kB"), "{line:?}");
            assert_eq!(fields.next(), None, "{line:?}: nothing past the unit");
        }

        // Linux's order, with the lines this machine cannot answer left out
        // rather than printed as zeros. `SwapCached` sits between `Cached` and
        // the swap totals, as it does on Linux.
        assert_eq!(
            keys,
            [
                "MemTotal:",
                "MemFree:",
                "MemAvailable:",
                "Buffers:",
                "Cached:",
                "SwapCached:",
                "SwapTotal:",
                "SwapFree:",
            ]
        );
        assert_eq!(kb[0], total);
        assert_eq!(kb[1], free);
        // No reclaimable page cache exists here, so the available figure is the
        // free-frames figure itself.
        assert_eq!(kb[2], free);
        // No buffer cache, no swap, and no swap cache.
        assert_eq!(&kb[3..], &[0, 0, 0, 0, 0]);
    }
}
