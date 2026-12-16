//! Pipes: a byte channel with the semantics of `|`.
//!
//! A pipe is two [`PipeEnd`]s over one shared buffer. It is an anonymous inode:
//! nothing names it, and the only way to reach it is through the fd the creator
//! was handed, which is what makes it a channel rather than a file.
//!
//! The non-blocking core - [`PipeEnd::read_once`] and [`PipeEnd::write_once`] -
//! is plain code over a [`Ring`] and runs under `cargo test` on the host. The
//! blocking `Inode` impl wraps it in [`crate::sched::block_until`], which is a
//! kernel-only facility; on the host those paths panic loudly rather than spin.
//!
//! EOF and `EPIPE` fall out of the end counters. The last writer dropping makes
//! reads see end-of-stream (`Ok(0)`); the last reader dropping makes writes see
//! [`VfsError::BrokenPipe`]. Both are discovered by whoever is blocked on the
//! other end, which is why every end registers its waiters: a drop does not
//! know which task to wake, but the pipe does.

use alloc::collections::VecDeque;
use alloc::sync::Arc;
use alloc::vec::Vec;
use core::sync::atomic::{AtomicBool, AtomicU64, Ordering};

use mpos_cred::UCred;

use super::{Arrivals, Ino, Inode, Metadata, NodeKind, Ready, VfsError, VfsResult};
use crate::sched::policy::TaskId;
use crate::sync::spin::RefLock;

/// Writes up to this many bytes never split across a blocking point, which is
/// what lets two processes use a pipe as a record channel. POSIX's minimum.
pub const PIPE_BUF: usize = 4096;

/// How much a pipe buffers before writers block **when nobody has asked for
/// another size**. Sixteen pages is Linux's default pipe capacity, so a
/// pipeline holds exactly as much in flight here as it would there. (A writer
/// that needs a whole record of room parks until one frees - see
/// [`PipeEnd::wait_writable`] - so the buffer being an exact multiple of
/// [`PIPE_BUF`] is not the stall it once was.)
///
/// It is the *default* rather than the capacity: `F_SETPIPE_SZ` changes a
/// pipe's own, and Linux's `pipe-max-size` (1 MiB) is the ceiling a caller
/// without `CAP_SYS_RESOURCE` may not pass. Measured on Linux 7.3.4
/// (the gaps2.c probe): the default is 65536, a request below a
/// page reads back 4096, `4097` reads back `8192`, `1 << 20` is accepted, and
/// `1 << 30` is `EPERM` - so requests round **up** to a page and the ceiling is
/// the sysctl's number, not the socket's.
const CAPACITY: usize = 16 * PIPE_BUF;

/// The smallest buffer `F_SETPIPE_SZ` may name: one page, Linux's own floor
/// (`round_pipe_size` clamps up to `PAGE_SIZE`).
const MIN_PIPE_CAPACITY: usize = PIPE_BUF;

/// The largest this kernel will let a pipe be sized to, Linux's default
/// `pipe-max-size`. A request above it is `EPERM` for a caller without
/// `CAP_SYS_RESOURCE` - measured on the host, and the reason this is a
/// constant rather than an rlimit lookup: the sysctl is a machine-wide policy
/// this kernel keeps one value for.
const MAX_PIPE_CAPACITY: usize = 1 << 20;

/// The receive budget a socketpair's SCM_RIGHTS queue is charged against:
/// Linux's fresh `SO_RCVBUF` on one, measured `212992` on a current host
/// (`build/scmprobe/probe2.c`). This kernel accepts `SO_RCVBUF` on the unix
/// family without storing it yet, so every pair starts at the default - the
/// same number a fresh pair starts at on Linux.
const SCM_QUEUE_BUDGET: usize = 212_992;

/// What one queued handover costs before its descriptors: the receive memory
/// Linux's `sk_rmem_alloc` charges per skb (`skb->truesize`). The measured
/// ceiling is 278 one-byte messages with one descriptor each in the default
/// `SO_RCVBUF`, so 212 992 / 278 is about 766; this charges 768.
const SCM_MESSAGE_COST: usize = 768;

/// What each handed-over descriptor adds to its message's charge. Linux
/// carries the fd array inside the skb, so it is part of `truesize` too.
const SCM_FD_COST: usize = core::mem::size_of::<usize>();

fn scm_cost(files: usize) -> usize {
    SCM_MESSAGE_COST + files * SCM_FD_COST
}

/// The bytes in flight through one pipe, as a ring over a `Vec`.
///
/// The live bytes are `bytes[start..]`: the storage is taken lazily, so a pipe
/// nobody writes to costs nothing, and it is reclaimed as the reader drains -
/// when the tail catches the head both go back to zero, so the *next* write
/// starts from an empty buffer rather than from a high-water mark.
///
/// The shape it replaces was a `VecDeque<u8>` moved one byte per operation:
/// `pop_front` in a loop for a read, `extend(iter().copied())` for a write. A
/// `PIPE_BUF` round trip therefore cost 8192 deque operations where two slice
/// copies do, and `t-pipecost` measures the difference: 4096-byte units went
/// from 259 MiB/s to over a gigabyte.
///
/// The one thing that is not a slice copy is the move on a wrap. The buffer is
/// only ever written at the tail, so a `Vec` that keeps growing while reads
/// nibble at the front is exactly the wrong shape; the dead prefix is dropped
/// with one `drain` when the arrival would otherwise pass [`CAPACITY`]. That is
/// what makes this a ring rather than a log, and it costs one memmove per
/// `CAPACITY` bytes moved - the same amortized argument a real ring makes.
#[derive(Debug)]
struct Ring {
    bytes: Vec<u8>,
    start: usize,
}

impl Ring {
    const fn new() -> Ring {
        Ring {
            bytes: Vec::new(),
            start: 0,
        }
    }

    /// Bytes waiting to be read.
    fn len(&self) -> usize {
        self.bytes.len() - self.start
    }

    fn is_empty(&self) -> bool {
        self.bytes.len() == self.start
    }

    /// Forget everything, keeping the allocation. A closed FIFO's buffer is
    /// discarded when its last end goes, so the next open starts empty - see
    /// [`PipeState::discard_buffer`].
    fn clear(&mut self) {
        self.bytes.clear();
        self.start = 0;
    }

    /// Take up to `want` bytes into `buf`, answering how many were taken.
    ///
    /// The caller bounds `want` by [`Ring::len`] and by the next handover
    /// boundary; this bounds it again rather than trusting either, because a
    /// slice copy that ran past the data would read whatever the `Vec` last
    /// held there.
    fn take(&mut self, buf: &mut [u8], want: usize) -> usize {
        let n = want.min(buf.len()).min(self.len());
        buf[..n].copy_from_slice(&self.bytes[self.start..self.start + n]);
        self.start += n;
        if self.start == self.bytes.len() {
            // Fully drained. Keeping the allocation and resetting the cursor
            // is what makes the steady state allocation-free.
            self.bytes.clear();
            self.start = 0;
        }
        n
    }

    /// Copy up to `want` bytes from the front without taking them, answering
    /// how many were copied.
    ///
    /// This is the ring's half of `MSG_PEEK`: the caller looks at what a read
    /// would have handed it and the cursor does not move. The handover
    /// boundary is deliberately not applied here - a peek copies what the
    /// caller asked to see, across send boundaries, while the descriptors a
    /// send carried stay queued for the read that consumes their bytes
    /// (Linux's `MSG_PEEK` reads across skbs and attaches the first one's
    /// control data; measured in `docs/notes/probes/probe_unix_peek.c`).
    fn peek(&self, buf: &mut [u8], want: usize) -> usize {
        let n = want.min(buf.len()).min(self.len());
        buf[..n].copy_from_slice(&self.bytes[self.start..self.start + n]);
        n
    }

    /// Append the first `want` bytes of `buf`. The caller has checked that the
    /// pipe has room for them, and says how much room the pipe has: the ceiling
    /// is the pipe's own (`F_SETPIPE_SZ`), not a constant.
    fn put(&mut self, buf: &[u8], want: usize, capacity: usize) {
        let n = want.min(buf.len());
        debug_assert!(
            n <= capacity - self.len(),
            "a pipe write of {n} past a {capacity}-byte buffer holding {}",
            self.len()
        );
        if self.bytes.len() + n > capacity {
            // Room for the arrival only exists at the front, behind the bytes
            // already read. One move, and only on the pass that needed it.
            self.bytes.drain(..self.start);
            self.start = 0;
        }
        self.bytes.extend_from_slice(&buf[..n]);
    }
}

struct PipeState {
    data: Ring,
    /// This pipe's own buffer ceiling, in bytes: [`CAPACITY`] unless
    /// `F_SETPIPE_SZ` moved it. It lives here because the capacity belongs to
    /// the **pipe** - both ends see one number, and a `dup` of either shares it,
    /// which is Linux's rule (`pipe_inode_info->max_usage * PAGE_SIZE`).
    capacity: usize,
    /// SCM_RIGHTS side channel, one entry per send that carried descriptors.
    /// It lives here - beside the bytes it travels with - because the two
    /// crossed halves of a [`DuplexEnd`] share exactly this state, so a record
    /// pushed on the write side is the record the far reader pops, in order.
    /// Each entry is the set of open files to hand over; dropping one without a
    /// reader closes them, which is Linux's rule for a descriptor never taken.
    scm: VecDeque<Scm>,
    /// The queue's receive-buffer charge: the sum of its entries' [`scm_cost`],
    /// held at or under [`SCM_QUEUE_BUDGET`]. Linux bounds the same queue with
    /// `sk_rcvbuf` charged by `skb->truesize`, and a data-less `sendmsg` spammed
    /// in a loop is the door that made a bare `VecDeque` unbounded.
    scm_bytes: usize,
    /// Bytes ever written into `data`, and ever taken out of it. A stream has no
    /// message boundaries of its own, so these two counters are what gives a
    /// handover its place: the number a send finished at is the offset its
    /// descriptors belong to.
    written: u64,
    consumed: u64,
    readers: u32,
    writers: u32,
    /// Tasks blocked waiting for data or EOF. A dead task's stale entry is
    /// harmless: waking a reused id can only cause a spurious wakeup, and the
    /// woken task re-checks its own condition before doing anything.
    #[cfg_attr(not(target_os = "none"), allow(dead_code))]
    waiting_readers: Vec<TaskId>,
    #[cfg_attr(not(target_os = "none"), allow(dead_code))]
    waiting_writers: Vec<TaskId>,
    /// Tasks parked in a FIFO's **open-time rendezvous** - an `open(O_RDONLY)`
    /// with no writer, or an `open(O_WRONLY)` with no reader, on a name whose
    /// channel is nothing yet. Kept apart from the two above because the
    /// condition they wait on is the *count*, not the buffer: an arriving peer
    /// wakes them, and the one that arrived re-checks its own count. A plain
    /// pipe never fills this list.
    #[cfg_attr(not(target_os = "none"), allow(dead_code))]
    waiting_open: Vec<TaskId>,
    /// How many times each direction's readiness has **arrived**, for `epoll`'s
    /// `EPOLLET` - the count a comparison of two scans cannot stand in for when
    /// the caller drains the node between them (`docs/notes/` §3.44).
    ///
    /// A pipe's two sides do not arrive alike, and that is measured on Linux
    /// 7.3.6 (the  probe):
    ///
    /// * the **read** side arrives on **every** write, even one that lands
    ///   beside bytes nobody has taken - `c.c` writes `'b'` with `'a'` still
    ///   unread and `epoll_wait` reports `EPOLLIN` (`pipe_write` signals the
    ///   wait queue unconditionally);
    /// * the **write** side arrives only on a **full -> not-full** transition.
    ///   `j.c` fills a pipe, reads 4096 (`EPOLLOUT`), reads another 4096
    ///   (nothing), and has to refill it before a read reports again - which is
    ///   `pipe_read`'s `was_full` flag. This is the half where comparing scans
    ///   is *correct*, and it is why the two directions cannot share one count:
    ///   a single counter would fabricate a write edge on every read.
    arrivals_read: u64,
    arrivals_write: u64,
}

impl PipeState {
    /// Forget the buffer, as closing the last end of a FIFO does: the bytes a
    /// gone pipeline left behind do not belong to whoever opens the name next.
    /// Linux discards a FIFO's buffer when both its read and write counts reach
    /// zero (measured, `docs/notes/probes/probe_fifo.c`), and the two offsets go with
    /// it so a queued SCM_RIGHTS record cannot survive either.
    fn discard_buffer(&mut self) {
        self.data.clear();
        self.scm.clear();
        self.scm_bytes = 0;
        self.written = 0;
        self.consumed = 0;
    }
}

/// Which directions one end of a channel is open in.
///
/// A plain pipe hands out two ends, one each way, so it only ever uses `Read`
/// and `Write`. A FIFO's `open(O_RDWR)` is the case that needs `Both`: one
/// description that is a reader *and* a writer of the same buffer, so the
/// counts it takes and gives back are two, and it is the only end whose
/// `shut_read` and `shut_write` are both real.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Role {
    Read,
    Write,
    Both,
}

impl Role {
    fn reads(self) -> bool {
        matches!(self, Role::Read | Role::Both)
    }

    fn writes(self) -> bool {
        matches!(self, Role::Write | Role::Both)
    }
}

/// One SCM_RIGHTS handover, tagged with the stream position the send that
/// carried it ended at.
///
/// Linux keeps a stream's control messages per skb and stops a `recvmsg` at the
/// skb that has one, so the descriptors arrive with the bytes they travelled
/// with. Without the offset a reader that swallowed two sends in one `read`
/// would be handed one chain and lose the other's place, which is the difference
/// between passing two sockets and passing whichever one the sender happened to
/// finish with.
struct Scm {
    end: u64,
    files: Vec<Arc<super::File>>,
    /// What this entry spends of [`SCM_QUEUE_BUDGET`], computed when it is
    /// queued so a pop returns exactly what the push charged.
    cost: usize,
}

/// One end of a pipe, as an inode. Reads and writes ignore their offset: a
/// pipe is a stream, and the cursor an fd keeps is meaningless for it.
pub struct PipeEnd {
    state: Arc<crate::sync::spin::RefLock<PipeState>>,
    /// Which directions this end is open in - what its `read`/`write` will do,
    /// which count it took on the way in, and which count its drop gives back.
    role: Role,
    /// Set when this end has left the count, by a half-close or by its own
    /// drop - whichever came first. Both have to be idempotent, since a
    /// `shutdown` can be asked for twice and the drop always follows it. Two
    /// bits rather than one, because a `Role::Both` end (a FIFO opened
    /// `O_RDWR`) leaves two counts and each may be half-closed on its own.
    closed_read: AtomicBool,
    closed_write: AtomicBool,
    /// `O_NONBLOCK`, as `pipe2(2)` is born with it and `fcntl(F_SETFL)` sets
    /// it: an operation that would wait answers `EAGAIN` instead. It lives
    /// here rather than in the descriptor, because the wait is here - testing
    /// it beside the state it would wait on is what makes the answer
    /// race-free, where a descriptor checked beforehand could have the data
    /// it saw taken by another reader before its own turn comes.
    nonblocking: AtomicBool,
    /// Whether a **partial** write cut short by the reader's close raises
    /// `SIGPIPE`. True for a pipe's and a FIFO's ends, false for a
    /// socketpair's; the measurement and why the two answer differently are
    /// on [`pair_ends`].
    partial_break_signals: bool,
    /// The node kind `stat` reports for a description of this end: `Fifo` for
    /// both an anonymous pipe and one opened through a FIFO's name, because
    /// Linux's `pipefs` inode *is* `S_IFIFO` (measured: an anonymous pipe's
    /// `st_mode` is `0o010600`, `docs/notes/probes/probe_desc_mode.c`). Naming
    /// only the FIFO here read as `S_IFREG`, and a jobserver client that asks
    /// `S_ISFIFO` of its descriptor refused a pipe that was one.
    kind: NodeKind,
    /// The permission bits `stat` reports for this end, or `0` to let the kind
    /// decide. An anonymous pipe is `0600` on Linux and a named FIFO carries
    /// its name's own word; the two cannot share one default.
    mode: u32,
    /// The inode a FIFO's end reports, so `fstat` of an opened FIFO names the
    /// node the name does. Zero for an anonymous pipe, which has none.
    ino: Ino,
}

/// POSIX's floor for record writes, held at compile time, and a buffer that is
/// a whole number of records.
const _: () = {
    assert!(PIPE_BUF >= 512);
    assert!(CAPACITY.is_multiple_of(PIPE_BUF));
};

/// A pipe: the read end and the write end of one shared buffer.
pub fn pair() -> (Arc<PipeEnd>, Arc<PipeEnd>) {
    pair_ends(true)
}

/// The two ends every channel is built from, saying whether a **partial**
/// write cut short by the reader's close raises `SIGPIPE`.
///
/// True for a pipe and a FIFO, false for the halves of a [`DuplexEnd`]
/// (`SOCK_STREAM` socketpair and AF_UNIX stream): Linux raises the signal for
/// the pipe's partial write and returns the count, but a stream's partial
/// send returns the count silently. Measured on a current host
/// (`docs/notes/probes/probe_sigpipe4.c`, Linux 7.2.11): a 200000-byte write into a
/// pipe with 5536 bytes free whose reader closes mid-call answers 57344 with
/// a handler flag set, while the same race on a `SOCK_STREAM` pair answers
/// 219264 with no signal. The zero-byte case raises for both, and that raise
/// belongs to the syscall door, where `MSG_NOSIGNAL` is visible.
fn pair_ends(partial_break_signals: bool) -> (Arc<PipeEnd>, Arc<PipeEnd>) {
    let state = Arc::new(RefLock::new(PipeState {
        data: Ring::new(),
        capacity: CAPACITY,
        scm: VecDeque::new(),
        scm_bytes: 0,
        written: 0,
        consumed: 0,
        readers: 1,
        writers: 1,
        waiting_readers: Vec::new(),
        waiting_writers: Vec::new(),
        waiting_open: Vec::new(),
        arrivals_read: 0,
        arrivals_write: 0,
    }));
    // One number for the pipe, not one per end: both ends are the same node.
    let ino = crate::vfs::next_anon_ino();
    let end = |role: Role| {
        Arc::new(PipeEnd {
            state: state.clone(),
            role,
            closed_read: AtomicBool::new(false),
            closed_write: AtomicBool::new(false),
            nonblocking: AtomicBool::new(false),
            partial_break_signals,
            kind: NodeKind::Fifo,
            mode: 0o600,
            ino,
        })
    };
    (end(Role::Read), end(Role::Write))
}

/// The channel behind a **FIFO**: one buffer that *opens* may join, rather than
/// a `pair` born with both ends already in hand.
///
/// The difference that makes it a channel and not a pipe is the rendezvous at
/// `open(2)`. A pipe's two ends exist the moment `pipe(2)` returns; a FIFO is a
/// *name* whose ends are opened one at a time, by processes that may never have
/// met, and Linux parks an `open` until the other side shows up. The counts that
/// make that possible are the same two the pipe already keeps - `readers` and
/// `writers` - which is why an end minted here is a plain [`PipeEnd`]: it takes
/// its count on the way in, gives it back on drop, and its reads and writes see
/// the same EOF and `EPIPE` a pipe's do.
pub struct Channel {
    state: Arc<crate::sync::spin::RefLock<PipeState>>,
    kind: NodeKind,
    /// The permission bits a *description* of this channel reports, or `0` to
    /// let the kind's default stand. A FIFO's word belongs to its name, which
    /// the name's own `stat` answers; the descriptor keeps the default until
    /// the node's mode is carried here too (a named divergence).
    mode: u32,
    ino: Ino,
}

impl Channel {
    /// A FIFO nobody has open: both counts start at zero, so the first `open`
    /// is the one that finds no peer and may park.
    pub fn new(kind: NodeKind, ino: Ino) -> Channel {
        Channel {
            mode: 0,
            state: Arc::new(RefLock::new(PipeState {
                data: Ring::new(),
                capacity: CAPACITY,
                scm: VecDeque::new(),
                scm_bytes: 0,
                written: 0,
                consumed: 0,
                readers: 0,
                writers: 0,
                waiting_readers: Vec::new(),
                waiting_writers: Vec::new(),
                waiting_open: Vec::new(),
                arrivals_read: 0,
                arrivals_write: 0,
            })),
            kind,
            ino,
        }
    }

    /// Open one end of the FIFO, running Linux's rendezvous.
    ///
    /// Measured on a current host through `syscall(2)` (`docs/notes/probes/probe_fifo.c`,
    /// Linux 7.2.9), and the whole shape is in `docs/uapi/` §5.2:
    /// `open(O_RDONLY)` with no writer and `open(O_WRONLY)` with no reader both
    /// **park** until a peer opens the other end; `open(O_RDWR)` does not park
    /// (it is its own peer); `O_RDONLY|O_NONBLOCK` returns at once; and
    /// `O_WRONLY|O_NONBLOCK` with no reader is **`ENXIO`**. A reader parked
    /// here counts as a reader, so the writer that arrives finds `readers > 0`
    /// and returns at once - which is how the arriving side releases the parked
    /// one rather than deadlocking behind it.
    pub fn open(&self, role: Role, nonblocking: bool) -> VfsResult<Arc<PipeEnd>> {
        // Take the count(s) first: a parked reader has to count as a reader for
        // the peer that arrives to see it, which is Linux's rule and the reason
        // the two sides do not deadlock.
        crate::sync::irq::with(|cs| {
            let mut st = self.state.borrow(cs).borrow_mut();
            if role.reads() {
                st.readers += 1;
            }
            if role.writes() {
                st.writers += 1;
            }
        });
        // A peer may already be here (the count went up), so tell anyone parked
        // to re-check; the arriving side is released by the same news.
        self.wake_open();

        match self.rendezvous(role, nonblocking) {
            Rendezvous::Ready => {}
            outcome => {
                // Give the count back and answer. `Refused` is `O_WRONLY|
                // O_NONBLOCK` with no reader (`ENXIO`); `Interrupted` is a
                // signal that ended the park, which Linux answers `EINTR` - and
                // the count has to go back or the FIFO would remember a peer
                // that never arrived. That give-back is what the rendezvous's
                // own wait is chosen for: it runs for a *fatal* signal too, so
                // this line is reached before the task dies rather than skipped
                // by a death inside the park (`Channel::rendezvous`).
                crate::sync::irq::with(|cs| {
                    let mut st = self.state.borrow(cs).borrow_mut();
                    if role.reads() {
                        st.readers -= 1;
                    }
                    if role.writes() {
                        st.writers -= 1;
                    }
                });
                return Err(match outcome {
                    Rendezvous::Interrupted => VfsError::Interrupted,
                    _ => VfsError::NoDevice,
                });
            }
        }

        Ok(Arc::new(PipeEnd {
            state: self.state.clone(),
            role,
            closed_read: AtomicBool::new(false),
            closed_write: AtomicBool::new(false),
            nonblocking: AtomicBool::new(nonblocking),
            // A FIFO is the named pipe, and Linux's `pipe_write` raises the
            // signal for its partial write exactly as an anonymous pipe's.
            partial_break_signals: true,
            kind: self.kind,
            mode: self.mode,
            ino: self.ino,
        }))
    }

    /// Wait until this open's peer condition holds. [`Rendezvous::Ready`] means
    /// the open may return; `Refused` is the non-blocking writer with no reader
    /// (`ENXIO`); `Interrupted` is a signal (`EINTR`).
    ///
    /// The signal is *not* consumed here - the syscall gate delivers it on the
    /// way out - which is why `EINTR` is a return value rather than a death. The
    /// wait is [`block_until_interruptible_rolling_back`] rather than the plain
    /// interruptible one, and that choice is this open's whole contract: it takes
    /// a count *before* it parks, so a death inside the park would skip the
    /// give-back and leave the FIFO remembering a peer that never arrived. The
    /// rolling-back wait ends for a **fatal** signal too and leaves it pending,
    /// so the give-back runs and the death happens at the syscall gate - Linux's
    /// own order, where `fifo_open`'s `err_rd:` label is reached because
    /// `wait_event_interruptible` answers `-ERESTARTSYS` for `SIGKILL` as well.
    /// Measured on a current host before it was built
    /// (`docs/notes/probes/probe_fifo_park.c`, Linux 7.2.9): a reader parked in
    /// `open(O_RDONLY)` and killed inside the park leaves `open(O_WRONLY|
    /// O_NONBLOCK)` answering `ENXIO` (errno 6) rather than a success off a
    /// reader that is gone, and a parked *writer*'s death leaves a reader
    /// reading `0` (end of stream) rather than the `EAGAIN` a live writer owes.
    ///
    /// [`block_until_interruptible_rolling_back`]:
    ///     crate::sched::block_until_interruptible_rolling_back
    fn rendezvous(&self, role: Role, nonblocking: bool) -> Rendezvous {
        // A reader needs a writer; a writer needs a reader; `Both` is its own
        // peer, so it needs nothing.
        let ready = || {
            crate::sync::irq::with(|cs| {
                let st = self.state.borrow(cs).borrow();
                (!role.reads() || st.writers > 0) && (!role.writes() || st.readers > 0)
            })
        };
        if ready() {
            return Rendezvous::Ready;
        }
        if nonblocking {
            // A non-blocking reader with no writer succeeds (its reads will see
            // end-of-stream); a non-blocking writer with no reader is `ENXIO`.
            return if role.reads() {
                Rendezvous::Ready
            } else {
                Rendezvous::Refused
            };
        }
        #[cfg(target_os = "none")]
        {
            let id = crate::sched::current();
            crate::sync::irq::with(|cs| {
                let mut st = self.state.borrow(cs).borrow_mut();
                if !st.waiting_open.contains(&id) {
                    st.waiting_open.push(id);
                }
            });
            let end = crate::sched::block_until_interruptible_rolling_back(ready);
            crate::sync::irq::with(|cs| {
                self.state
                    .borrow(cs)
                    .borrow_mut()
                    .waiting_open
                    .retain(|&w| w != id);
            });
            match end {
                crate::sched::WaitEnd::Interrupted => Rendezvous::Interrupted,
                _ => Rendezvous::Ready,
            }
        }
        #[cfg(not(target_os = "none"))]
        {
            panic!("a FIFO's open-time rendezvous needs the kernel scheduler");
        }
    }

    /// Wake every task parked in the rendezvous: a count changed, so each one's
    /// `ready` may have gone true.
    fn wake_open(&self) {
        #[cfg(target_os = "none")]
        {
            let ids =
                crate::sync::irq::with(|cs| self.state.borrow(cs).borrow().waiting_open.clone());
            for id in ids {
                crate::sched::wake(id);
            }
        }
    }
}

/// How a FIFO's open-time rendezvous ended.
#[derive(Clone, Copy)]
enum Rendezvous {
    /// The peer condition holds (or a non-blocking reader with no writer).
    Ready,
    /// A non-blocking writer with no reader: `ENXIO`.
    Refused,
    /// A catchable signal ended the park: `EINTR`.
    Interrupted,
}

impl PipeEnd {
    /// Bytes waiting to be read.
    pub fn buffered(&self) -> usize {
        crate::sync::irq::with(|cs| self.state.borrow(cs).borrow().data.len())
    }

    /// Whether one more handover of `files` descriptors fits the queue's
    /// receive budget.
    fn scm_has_room(&self, files: usize) -> bool {
        crate::sync::irq::with(|cs| {
            let st = self.state.borrow(cs).borrow();
            st.readers == 0 || st.scm_bytes + scm_cost(files) <= SCM_QUEUE_BUDGET
        })
    }

    /// Queue one SCM_RIGHTS handover beside the bytes just written. Any end of
    /// the shared buffer can push; the peer's read half is the one that pops.
    /// `false` says the queue is at its receive budget and nothing was queued.
    pub fn push_scm(&self, fds: Vec<Arc<super::File>>) -> bool {
        crate::sync::irq::with(|cs| {
            let mut st = self.state.borrow(cs).borrow_mut();
            let cost = scm_cost(fds.len());
            if st.scm_bytes + cost > SCM_QUEUE_BUDGET {
                return false;
            }
            let end = st.written;
            st.scm_bytes += cost;
            st.scm.push_back(Scm {
                end,
                files: fds,
                cost,
            });
            true
        })
    }

    /// The oldest handover whose bytes this side has now consumed. A queue that
    /// has one but is not yet due returns `None` rather than the next one down,
    /// which is what keeps the order honest.
    pub fn take_scm(&self) -> Option<Vec<Arc<super::File>>> {
        let taken = crate::sync::irq::with(|cs| {
            let mut st = self.state.borrow(cs).borrow_mut();
            if st.scm.front().is_some_and(|s| st.consumed >= s.end) {
                let entry = st.scm.pop_front()?;
                st.scm_bytes -= entry.cost;
                return Some(entry.files);
            }
            None
        });
        if taken.is_some() {
            // A sender parked on a full handover queue now has room.
            self.wake_waiters(true);
        }
        taken
    }

    /// The oldest handover, cloned rather than taken - what a `MSG_PEEK`
    /// receive reports.
    ///
    /// Linux installs the descriptors a peeked send carried and leaves the
    /// record queued, so the same handover is delivered again to the read that
    /// consumes its bytes (measured: a peeked `SCM_RIGHTS` fd and the fd the
    /// following read returned were both live). Cloning the `Arc`s is what
    /// makes the peek's copies share the queued files' descriptions, which is
    /// Linux's own `get_file` shape rather than a fresh open.
    pub fn peek_scm(&self) -> Option<Vec<Arc<super::File>>> {
        crate::sync::irq::with(|cs| {
            self.state
                .borrow(cs)
                .borrow()
                .scm
                .front()
                .map(|s| s.files.clone())
        })
    }

    /// Whether [`take_scm`] would answer with something, without taking it.
    ///
    /// The read side needs this to tell two waits apart. A handover whose send
    /// carried *no* bytes ends where the stream already is, so it is due the
    /// moment it is queued and there will never be a byte to arrive with it -
    /// and a read that parked for that byte would park forever with the record
    /// already in hand. Asking "is one due?" is what lets the read answer with
    /// the record instead, while a handover that is *not* yet due still waits
    /// for its own bytes, in order.
    ///
    /// [`take_scm`]: PipeEnd::take_scm
    pub fn scm_due(&self) -> bool {
        crate::sync::irq::with(|cs| {
            let st = self.state.borrow(cs).borrow();
            st.scm.front().is_some_and(|s| st.consumed >= s.end)
        })
    }

    /// Set or clear `O_NONBLOCK` on this end. `pipe2` sets it on birth,
    /// `fcntl(F_SETFL)` on demand, and both write the same bit: the pipe's
    /// answer to "would you wait?" is the one thing it changes.
    pub fn set_nonblocking(&self, on: bool) {
        self.nonblocking.store(on, Ordering::Relaxed);
    }
    /// One non-blocking read. `Some(n)` with `n > 0` is data, `Some(0)` is
    /// end-of-stream, `None` is "nothing to read yet".
    pub fn read_once(&self, buf: &mut [u8]) -> VfsResult<Option<usize>> {
        Ok(crate::sync::irq::with(|cs| {
            let mut st = self.state.borrow(cs).borrow_mut();
            if st.data.is_empty() {
                if st.writers == 0 { Some(0) } else { None }
            } else {
                let was_full = st.data.len() == st.capacity;
                let mut n = buf.len().min(st.data.len());
                // Stop the read at the byte the next handover's send ended on,
                // so those descriptors come back with their own data and the
                // following read picks up the next send's.
                if let Some(first) = st.scm.front() {
                    let boundary = first.end.saturating_sub(st.consumed) as usize;
                    if boundary > 0 {
                        n = n.min(boundary);
                    }
                }
                let n = st.data.take(buf, n);
                st.consumed += n as u64;
                // The write side's edge, and it is **not** every read: Linux's
                // `pipe_read` only wakes writers when it began on a *full*
                // pipe (the j.c probe: 4096 freed from a full pipe
                // reports `EPOLLOUT`, the next 4096 reports nothing, and the
                // pipe must be refilled before a read reports again). Counting
                // every read here would wake a writer on each drain, which is
                // the false-edge storm the per-direction split exists to
                // avoid.
                if was_full {
                    st.arrivals_write += 1;
                }
                Some(n)
            }
        }))
    }

    /// Whether this end is the **writing** end - `vmsplice`'s direction
    /// question.
    ///
    /// A pipe's two ends are one `Role::Read` and one `Role::Write`, so for a
    /// plain pipe this is unambiguous. A **FIFO opened `O_RDWR`** is
    /// `Role::Both`, and Linux reads `vmsplice`'s direction from the descriptor
    /// there too - but this kernel has one role word and no separate answer, so a
    /// `Both` end is treated as the writing side, which is the direction
    /// `splice` gives it as well (its two-offsets rule refuses a pipe only when
    /// the caller passes an offset, not by role). Recorded rather than
    /// approximated: no test opens a FIFO `O_RDWR` and `vmsplice`s through it.
    pub fn role_is_write(&self) -> bool {
        self.role.writes()
    }

    /// One non-blocking peek: the bytes a read would hand back, copied into
    /// `buf` with the cursor left where it was. The three answers are
    /// [`read_once`]'s - `Some(n)` data, `Some(0)` end-of-stream, `None` "not
    /// yet" - because a caller waiting for something to look at waits on the
    /// same condition a reader does.
    ///
    /// [`read_once`]: PipeEnd::read_once
    pub fn peek_once(&self, buf: &mut [u8]) -> VfsResult<Option<usize>> {
        Ok(crate::sync::irq::with(|cs| {
            let st = self.state.borrow(cs).borrow();
            if st.data.is_empty() {
                if st.writers == 0 { Some(0) } else { None }
            } else {
                Some(st.data.peek(buf, buf.len()))
            }
        }))
    }

    /// One non-blocking write. `Some(n)` with `n > 0` is bytes stored, `None`
    /// is "no room yet". A write of at most [`PIPE_BUF`] bytes is all-or-
    /// nothing: it waits rather than landing in pieces. `Err` is `EPIPE`.
    pub fn write_once(&self, buf: &[u8]) -> VfsResult<Option<usize>> {
        crate::sync::irq::with(|cs| {
            let mut st = self.state.borrow(cs).borrow_mut();
            if st.readers == 0 {
                return Err(VfsError::BrokenPipe);
            }
            let free = st.capacity - st.data.len();
            let go = if buf.len() <= PIPE_BUF {
                free >= buf.len()
            } else {
                free > 0
            };
            if !go {
                return Ok(None);
            }
            let n = buf.len().min(free);
            let capacity = st.capacity;
            st.data.put(buf, n, capacity);
            st.written += n as u64;
            // The read side's edge: every write is one, whether or not the
            // pipe already held bytes (the c.c probe).
            st.arrivals_read += 1;
            Ok(Some(n))
        })
    }

    /// [`write_once`](Self::write_once) that can also queue the `SCM_RIGHTS`
    /// handover of the `sendmsg` this write belongs to, in the **same** state
    /// update.
    ///
    /// The two must be one update: a reader on another core can take the byte
    /// the moment the bytes are queued, and an `send_scm` call after
    /// `write_once` returned was a window in which the reader saw the data and
    /// no descriptors - `t-prime`'s child then imported whatever fd 0 happened
    /// to be and answered `EINVAL` (`docs/notes/` §17). `fds` are attached when
    /// this write completes the caller's buffer, which is where Linux attaches
    /// them; a non-blocking caller that lands only a prefix is told so by
    /// `nonblock` and attaches them there, because that prefix is the whole
    /// message it is sending.
    pub fn write_once_scm(
        &self,
        buf: &[u8],
        fds: &mut Option<alloc::vec::Vec<Arc<super::File>>>,
        nonblock: bool,
    ) -> VfsResult<Option<usize>> {
        crate::sync::irq::with(|cs| {
            let mut st = self.state.borrow(cs).borrow_mut();
            if st.readers == 0 {
                return Err(VfsError::BrokenPipe);
            }
            let free = st.capacity - st.data.len();
            let go = if buf.len() <= PIPE_BUF {
                free >= buf.len()
            } else {
                free > 0
            };
            if !go {
                return Ok(None);
            }
            let n = buf.len().min(free);
            // The descriptors attach to the chunk that completes the message
            // (or to a non-blocking prefix, which is the whole message it will
            // send). Ask the receive budget *before* the bytes land: a write
            // whose handover was refused must not leave a byte behind that the
            // caller's retry would send twice.
            let attach = (n == buf.len() || (nonblock && n > 0)) && fds.is_some();
            let cost = fds.as_ref().map_or(0, |f| scm_cost(f.len()));
            if attach && st.scm_bytes + cost > SCM_QUEUE_BUDGET {
                return Err(VfsError::Again);
            }
            let capacity = st.capacity;
            st.data.put(buf, n, capacity);
            st.written += n as u64;
            st.arrivals_read += 1;
            if attach && let Some(f) = fds.take() {
                let end = st.written;
                st.scm_bytes += cost;
                st.scm.push_back(Scm {
                    end,
                    files: f,
                    cost,
                });
            }
            Ok(Some(n))
        })
    }

    /// A partial write whose reader's close cut it short still raises
    /// `SIGPIPE` on a pipe, though the call answers the bytes that landed.
    /// The flag says whether this end is one - [`pair_ends`] has the
    /// measurement and the stream half that stays silent.
    fn signal_broken_partial(&self) {
        if !self.partial_break_signals {
            return;
        }
        #[cfg(target_os = "none")]
        crate::sched::raise_sigpipe();
    }

    /// Register the running task, block until the read side could move, then
    /// unregister. Registration lives outside `block_until` because a drop -
    /// which is the event most likely to end the wait - knows the pipe's
    /// waiters, not the scheduler's sleepers.
    ///
    /// The wait is the interruptible one, so a catchable signal aimed at the
    /// reader ends it with `VfsError::Interrupted` and nothing consumed. That
    /// is what a shell's own read of a pipe needs: its child's death or its own
    /// `SIGALRM` has to be able to bring it back to look at its loop again,
    /// rather than being slept through until the far end writes.
    #[cfg(target_os = "none")]
    fn wait_readable(&self) -> VfsResult<()> {
        let id = crate::sched::current();
        crate::sync::irq::with(|cs| {
            let mut st = self.state.borrow(cs).borrow_mut();
            if !st.waiting_readers.contains(&id) {
                st.waiting_readers.push(id);
            }
        });
        let end = crate::sched::block_until_interruptible(|| self.readable_or_ended());
        crate::sync::irq::with(|cs| {
            self.state
                .borrow(cs)
                .borrow_mut()
                .waiting_readers
                .retain(|&w| w != id);
        });
        match end {
            crate::sched::WaitEnd::Interrupted => Err(VfsError::Interrupted),
            _ => Ok(()),
        }
    }

    #[cfg(target_os = "none")]
    fn wait_writable(&self, need: usize) -> VfsResult<()> {
        let id = crate::sched::current();
        crate::sync::irq::with(|cs| {
            let mut st = self.state.borrow(cs).borrow_mut();
            if !st.waiting_writers.contains(&id) {
                st.waiting_writers.push(id);
            }
        });
        let end = crate::sched::block_until_interruptible(|| self.writable_or_broken(need));
        crate::sync::irq::with(|cs| {
            self.state
                .borrow(cs)
                .borrow_mut()
                .waiting_writers
                .retain(|&w| w != id);
        });
        match end {
            crate::sched::WaitEnd::Interrupted => Err(VfsError::Interrupted),
            _ => Ok(()),
        }
    }

    /// Park until one handover of `files` descriptors fits the receive queue -
    /// the wait a blocking `sendmsg` makes when its descriptors are ready but
    /// the queue is at `sk_rcvbuf`. The condition re-checks the queue and the
    /// reader count: a reader that goes away turns the next write into `EPIPE`.
    #[cfg(target_os = "none")]
    fn wait_scm_room(&self, files: usize) -> VfsResult<()> {
        let id = crate::sched::current();
        crate::sync::irq::with(|cs| {
            let mut st = self.state.borrow(cs).borrow_mut();
            if !st.waiting_writers.contains(&id) {
                st.waiting_writers.push(id);
            }
        });
        let end = crate::sched::block_until_interruptible(|| self.scm_has_room(files));
        crate::sync::irq::with(|cs| {
            self.state
                .borrow(cs)
                .borrow_mut()
                .waiting_writers
                .retain(|&w| w != id);
        });
        match end {
            crate::sched::WaitEnd::Interrupted => Err(VfsError::Interrupted),
            _ => Ok(()),
        }
    }

    #[cfg(not(target_os = "none"))]
    fn wait_readable(&self) -> VfsResult<()> {
        panic!("blocking pipe reads need the kernel scheduler; test read_once instead");
    }

    #[cfg(not(target_os = "none"))]
    fn wait_writable(&self, _need: usize) -> VfsResult<()> {
        panic!("blocking pipe writes need the kernel scheduler; test write_once instead");
    }

    #[cfg(not(target_os = "none"))]
    fn wait_scm_room(&self, _files: usize) -> VfsResult<()> {
        panic!("blocking SCM handovers need the kernel scheduler; test write_with_scm instead");
    }

    #[cfg_attr(not(target_os = "none"), allow(dead_code))]
    fn readable_or_ended(&self) -> bool {
        crate::sync::irq::with(|cs| {
            let st = self.state.borrow(cs).borrow();
            !st.data.is_empty() || st.writers == 0
        })
    }

    /// Whether the writer asking for `need` bytes can move: the far end is gone
    /// (so the next write is `EPIPE`, and the wait must end to report it), or
    /// This pipe's buffer ceiling in bytes - `F_GETPIPE_SZ`'s answer, read off
    /// the state both ends share.
    pub fn capacity(&self) -> usize {
        crate::sync::irq::with(|cs| self.state.borrow(cs).borrow().capacity)
    }

    /// Set this pipe's buffer ceiling and answer what it landed at, or `None`
    /// when the request is outside what a caller without `CAP_SYS_RESOURCE` may
    /// ask for. Linux rounds **up** to a page, refuses below a page, and refuses
    /// above `pipe-max-size` with `EPERM`; the rounding and the two bounds are
    /// measured (the gaps2.c probe: `4097` -> `8192`, `0`/`1` ->
    /// `4096`, `1 << 20` accepted, `1 << 30` -> `EPERM`).
    ///
    /// A shrink is honoured **only down to what is already buffered**: measured
    /// on Linux 7.3.4 (the shrink.c probe), a pipe holding
    /// 32768 bytes refused `F_SETPIPE_SZ(4096)` with **`EBUSY`** and kept
    /// `65536`, and the reader then drained all 32768. That is `pipe_set_size`'s
    /// own rule (`if (size < pipe->nrbufs) return -EBUSY`), and it is why this
    /// answers `Err` rather than clamping: the honest answer is a refusal, not a
    /// capacity that is smaller than what the pipe is already holding.
    ///
    /// The three answers are therefore `Ok(now)`, `Err(EPERM)` past the ceiling
    /// and `Err(EBUSY)` below what is queued.
    pub fn set_capacity(&self, bytes: usize) -> Result<usize, VfsError> {
        if bytes == 0 {
            return Err(VfsError::Invalid);
        }
        let rounded = bytes.div_ceil(MIN_PIPE_CAPACITY) * MIN_PIPE_CAPACITY;
        if rounded > MAX_PIPE_CAPACITY {
            return Err(VfsError::NotPermitted);
        }
        crate::sync::irq::with(|cs| {
            let mut st = self.state.borrow(cs).borrow_mut();
            if rounded < st.data.len() {
                return Err(VfsError::Busy);
            }
            st.capacity = rounded;
            Ok(rounded)
        })
    }

    /// there is room for the whole request. The second half has to match what
    /// [`write_once`](Self::write_once) actually admits - a record-sized write
    /// is all-or-nothing and wants `need` free, not merely one free byte - or a
    /// writer with a partial line waiting for room would be woken, find the
    /// write still refused, and spin instead of sleeping.
    #[cfg_attr(not(target_os = "none"), allow(dead_code))]
    fn writable_or_broken(&self, need: usize) -> bool {
        crate::sync::irq::with(|cs| {
            let st = self.state.borrow(cs).borrow();
            st.readers == 0 || st.capacity - st.data.len() >= need
        })
    }

    /// Half-close: this end stops being a writer without releasing the buffer,
    /// so the far end's reads drain what is already there and then see
    /// end-of-stream. That is what a half-close is for - telling the peer that
    /// no more is coming, while leaving the other direction alone.
    ///
    /// Idempotent: the count may only drop once, and the [`Drop`] that follows
    /// must not drop it again.
    pub fn shut_write(&self) {
        if self.role.writes() && !self.closed_write.swap(true, Ordering::Relaxed) {
            crate::sync::irq::with(|cs| {
                let mut st = self.state.borrow(cs).borrow_mut();
                st.writers -= 1;
                if st.readers == 0 && st.writers == 0 {
                    st.discard_buffer();
                }
            });
            self.wake_all();
        }
    }

    /// Half-close the other direction: this end's reads report end-of-stream,
    /// and the peer's writes fail the way a write to a closed pipe does.
    pub fn shut_read(&self) {
        if self.role.reads() && !self.closed_read.swap(true, Ordering::Relaxed) {
            crate::sync::irq::with(|cs| {
                let mut st = self.state.borrow(cs).borrow_mut();
                st.readers -= 1;
                if st.readers == 0 && st.writers == 0 {
                    st.discard_buffer();
                }
            });
            self.wake_all();
        }
    }

    /// Wake the waiters on the other side. `reading` is the side that just
    /// made progress: a reader freed room (wake writers), a writer added data
    /// (wake readers). A no-op on the host, where nothing ever sleeps.
    fn wake_waiters(&self, reading: bool) {
        #[cfg(target_os = "none")]
        {
            let ids = crate::sync::irq::with(|cs| {
                let st = self.state.borrow(cs).borrow();
                if reading {
                    st.waiting_writers.clone()
                } else {
                    st.waiting_readers.clone()
                }
            });
            for id in ids {
                crate::sched::wake(id);
            }
        }
        #[cfg(not(target_os = "none"))]
        let _ = reading;
    }

    fn wake_all(&self) {
        self.wake_waiters(true);
        self.wake_waiters(false);
        // A count changed, so anyone parked in a FIFO's open-time rendezvous has
        // to re-check whether their peer is here now.
        #[cfg(target_os = "none")]
        {
            let ids =
                crate::sync::irq::with(|cs| self.state.borrow(cs).borrow().waiting_open.clone());
            for id in ids {
                crate::sched::wake(id);
            }
        }
    }
}

impl Drop for PipeEnd {
    fn drop(&mut self) {
        let mut changed = false;
        crate::sync::irq::with(|cs| {
            let mut st = self.state.borrow(cs).borrow_mut();
            if self.role.reads() && !self.closed_read.swap(true, Ordering::Relaxed) {
                st.readers -= 1;
                changed = true;
            }
            if self.role.writes() && !self.closed_write.swap(true, Ordering::Relaxed) {
                st.writers -= 1;
                changed = true;
            }
            // The last end of a FIFO going takes the buffer with it, so the next
            // open of the name starts empty rather than reading a dead
            // pipeline's leftovers. A pipe's ends never both reach zero here -
            // its two counts fall together only when the whole pipe is gone -
            // so the rule is a no-op for one.
            if st.readers == 0 && st.writers == 0 {
                st.discard_buffer();
            }
        });
        if changed {
            // Counts changed, so EOF/EPIPE may have become true for the other
            // end - and an open parked in the rendezvous may now have a peer.
            self.wake_all();
        }
    }
}

impl Inode for PipeEnd {
    fn as_pipe(&self) -> Option<&PipeEnd> {
        Some(self)
    }

    /// A pipe's descriptor is named after its inode, which is what makes
    /// `readlink /proc/self/fd/<n>` answer `pipe:[N]` and lets a tool pair a
    /// pipe's two ends. The default name is found by searching the tree, and a
    /// pipe is in no tree, so it has to say so itself.
    fn fd_name(&self) -> Option<alloc::string::String> {
        Some(alloc::format!("pipe:[{}]", self.ino))
    }

    /// `FIONREAD` on a pipe reports its queued bytes, and it is the *same*
    /// buffer both ends count: a write end answers what its peer could read,
    /// measured on the host (`docs/notes/probes/probe_fionread.c`, Linux 7.2.9).
    fn fionread(&self) -> Option<VfsResult<usize>> {
        Some(Ok(self.buffered()))
    }

    /// A pipe has no position: `lseek(2)` on one is `ESPIPE`, which is how a
    /// reader learns it cannot push back the bytes it over-read.
    fn seekable(&self) -> bool {
        false
    }

    /// `pipe_poll`'s rule: a read is ready while bytes are *waiting*, and the
    /// end of the stream is not a read condition at all - it is the hang-up
    /// below. Keeping the two apart is what lets a waiter end on either, and
    /// one waiter in particular has to: udev's `spawn_wait` reads its child's
    /// pipe with epoll and takes only `EPOLLHUP` as "the program is done", so
    /// an end-of-stream reported as `EPOLLIN` alone leaves it reading 0 in a
    /// loop until its event timeout expires.
    fn poll_ready(&self) -> Ready {
        crate::sync::irq::with(|cs| {
            let st = self.state.borrow(cs).borrow();
            Ready {
                read: !st.data.is_empty(),
                // Room for something, or a write that is about to fail: with no
                // readers left, a write answers EPIPE rather than waiting.
                write: st.readers == 0 || st.data.len() < st.capacity,
            }
        })
    }

    /// The stream's writing side is gone: every reader's next read drains what
    /// is buffered and then answers 0. Read off the same counter
    /// [`Self::poll_ready`] reads, so the two answers cannot disagree.
    fn poll_hup(&self) -> bool {
        crate::sync::irq::with(|cs| self.state.borrow(cs).borrow().writers == 0)
    }

    /// The stream's reading side is gone: a write answers `EPIPE`. That is
    /// `EPOLLERR` on a pipe, and the pair with [`Self::poll_hup`] completes
    /// `pipe_poll`'s two conditions.
    fn poll_err(&self) -> bool {
        crate::sync::irq::with(|cs| self.state.borrow(cs).borrow().readers == 0)
    }

    fn poll_arrivals(&self) -> Option<Arrivals> {
        Some(crate::sync::irq::with(|cs| {
            let st = self.state.borrow(cs).borrow();
            Arrivals {
                read: st.arrivals_read,
                write: st.arrivals_write,
            }
        }))
    }

    fn poll_subscribe(&self, id: TaskId) {
        crate::sync::irq::with(|cs| {
            let mut st = self.state.borrow(cs).borrow_mut();
            if self.role.writes() && !st.waiting_writers.contains(&id) {
                st.waiting_writers.push(id);
            }
            if self.role.reads() && !st.waiting_readers.contains(&id) {
                st.waiting_readers.push(id);
            }
        });
    }

    fn poll_unsubscribe(&self, id: TaskId) {
        crate::sync::irq::with(|cs| {
            let mut st = self.state.borrow(cs).borrow_mut();
            st.waiting_writers.retain(|&w| w != id);
            st.waiting_readers.retain(|&w| w != id);
        });
    }

    fn metadata(&self) -> Metadata {
        Metadata {
            ino: self.ino,
            kind: self.kind,
            size: self.buffered() as u64,
        }
    }

    /// The permission bits `stat` reports for this end. An anonymous pipe is
    /// `0600` on Linux; a FIFO's ends defer to the mode its name carries
    /// (`0`), which the name's own `stat` answers.
    fn mode(&self) -> u32 {
        self.mode
    }

    fn read_at(&self, _offset: u64, buf: &mut [u8]) -> VfsResult<usize> {
        if buf.is_empty() {
            return Ok(0);
        }
        loop {
            match self.read_once(buf)? {
                Some(n) => {
                    if n > 0 {
                        // Room freed for a blocked writer.
                        self.wake_waiters(true);
                    }
                    return Ok(n);
                }
                None => {
                    // Nothing to take, and a writer still alive - which an
                    // O_NONBLOCK reader asked not to wait for. EAGAIN, not a
                    // park: a self-pipe's reader only reads when something
                    // was signalled, and parking it on the first empty read
                    // is how a program with an event loop freezes.
                    if self.nonblocking.load(Ordering::Relaxed) {
                        return Err(VfsError::Again);
                    }
                    // Everything below the flag is a wait, and this one is a
                    // wait a catchable signal may end - with nothing consumed,
                    // which is what `EINTR` promises on this door.
                    self.wait_readable()?;
                }
            }
        }
    }

    fn write_at(&self, _offset: u64, buf: &[u8]) -> VfsResult<usize> {
        if buf.is_empty() {
            return Ok(0);
        }
        let mut done = 0;
        while done < buf.len() {
            let step = match self.write_once(&buf[done..]) {
                Ok(step) => step,
                Err(e) => {
                    // The reader left. Bytes already landed make this a
                    // partial write, and Linux answers their count rather
                    // than an error - though a pipe's break still raises
                    // `SIGPIPE`, where a stream's stays silent (`pair_ends`
                    // has the measurement). With nothing landed the error
                    // goes up: the syscall door raises the signal there,
                    // because `MSG_NOSIGNAL` is visible only it.
                    if done > 0 {
                        self.signal_broken_partial();
                        return Ok(done);
                    }
                    return Err(e);
                }
            };
            match step {
                Some(n) => {
                    done += n;
                    // Data arrived for a blocked reader.
                    self.wake_waiters(false);
                }
                None => {
                    // No room - which an O_NONBLOCK writer asked to hear as
                    // EAGAIN. Bytes already landed are reported first: a
                    // nonblocking write answers with what it managed and
                    // leaves the rest to the caller, which is Linux's
                    // spelling of the same rule.
                    if self.nonblocking.load(Ordering::Relaxed) {
                        if done > 0 {
                            return Ok(done);
                        }
                        return Err(VfsError::Again);
                    }
                    // Park until there is room for what `write_once` would
                    // actually accept: a record-sized write wants the whole
                    // record free (it is all-or-nothing), while a longer one
                    // only wants a single byte to make progress in pieces.
                    //
                    // A signal may end this wait, and the answer is then the
                    // bytes that already landed rather than `EINTR`: a partial
                    // write is a legal answer on this door, and it is the only
                    // one that cannot duplicate them if the caller retries what
                    // it was told did not land.
                    let rest = buf.len() - done;
                    let need = if rest <= PIPE_BUF { rest } else { 1 };
                    if let Err(e) = self.wait_writable(need) {
                        if done > 0 {
                            return Ok(done);
                        }
                        return Err(e);
                    }
                }
            }
        }
        Ok(done)
    }
}

/// One end of a `socketpair`: a connected, bidirectional byte stream.
///
/// A Unix-domain socket and a pipe are the same object seen from two angles -
/// an anonymous inode that moves bytes and reports end-of-stream when the far
/// end closes - so this is built from [`pair`] rather than beside it: two
/// buffers, one per direction, cut in half and crossed so each end reads what
/// the other writes. What a pipe cannot express is a descriptor that is *both*
/// ends at once, which is exactly what this adds.
///
/// It is not a socket in the network sense: there is no address, no
/// connection, and nothing in `net`'s registry knows it exists. What it does
/// carry is the credentials of whoever made it, because `getsockopt` on a
/// `socketpair` end answers them on Linux and the callers of a pair - a
/// compositor and the children it launches - ask exactly that question.
pub struct DuplexEnd {
    read: Arc<PipeEnd>,
    write: Arc<PipeEnd>,
    /// The credentials of the process that made the pair - which is what each
    /// end's peer is, since the far half came into being in that process. This
    /// is `getsockopt(SO_PEERCRED)`'s answer, and the reason a pair carries
    /// credentials at all: a compositor hands one half to a child it launched
    /// and asks the other half who its client is.
    peer: UCred,
    /// `SO_PASSCRED`: whether a read should attach the peer's credentials.
    passcred: AtomicBool,
    /// `SO_RCVTIMEO`/`SO_SNDTIMEO` as `struct timeval`'s two fields - the
    /// bound a blocking read or write on this end honours, `{0, 0}` meaning
    /// none.
    ///
    /// A socketpair is two `DuplexEnd`s sharing nothing but the pipe halves, so
    /// each end carries its own pair - Linux's per-socket rule. The fields are
    /// atomics for the same reason `passcred` is: each end is read and written
    /// from whichever task holds its descriptor.
    rcvtimeo_bits: AtomicU64,
    sndtimeo_bits: AtomicU64,
}

impl DuplexEnd {
    /// The two ends of one connected pair, made by a process whose
    /// credentials are `creator` - the words `SO_PEERCRED` answers with, or
    /// all zero when the caller has no process behind the pair. The pid in it
    /// is the **number** its maker was given, captured here rather than looked
    /// up at a later read, so it still names that process after it has exited
    /// (`mpos_cred::UCred`, `docs/notes/` §6.121).
    pub fn pair(creator: UCred) -> (Arc<DuplexEnd>, Arc<DuplexEnd>) {
        // Two one-way links. `a_write` feeds `b_read`, and `b_write` feeds
        // `a_read`, so each end's read half is the other's write half. The
        // halves are stream ends, not pipes: a partial write they cut short
        // returns its count without a signal (measured, [`pair_ends`]).
        let (a_read, b_write) = pair_ends(false);
        let (b_read, a_write) = pair_ends(false);
        let end = |read: Arc<PipeEnd>, write: Arc<PipeEnd>| {
            Arc::new(DuplexEnd {
                read,
                write,
                peer: creator,
                passcred: AtomicBool::new(false),
                // `{0, 0}` packed: Linux's "no bound".
                rcvtimeo_bits: AtomicU64::new(0),
                sndtimeo_bits: AtomicU64::new(0),
            })
        };
        let a = end(a_read, a_write);
        let b = end(b_read, b_write);
        (a, b)
    }

    /// `SO_PEERCRED`: the pid, uid and gid of the process that created the
    /// pair, which Linux reports as the peer's credentials on both ends.
    pub fn peer_cred(&self) -> UCred {
        self.peer
    }

    /// `SO_PASSCRED` as read.
    pub fn passcred(&self) -> bool {
        self.passcred.load(Ordering::Relaxed)
    }

    /// `SO_RCVTIMEO` as the pair it was set to.
    pub fn rcvtimeo(&self) -> (i32, i32) {
        let bits = self.rcvtimeo_bits.load(Ordering::Relaxed);
        (bits as u32 as i32, (bits >> 32) as u32 as i32)
    }

    /// Set `SO_RCVTIMEO` - the bound a blocking read on this end honours.
    pub fn set_rcvtimeo(&self, tv: (i32, i32)) {
        let bits = (tv.0 as u32 as u64) | ((tv.1 as u32 as u64) << 32);
        self.rcvtimeo_bits.store(bits, Ordering::Relaxed);
    }

    /// `SO_SNDTIMEO` as the pair it was set to.
    pub fn sndtimeo(&self) -> (i32, i32) {
        let bits = self.sndtimeo_bits.load(Ordering::Relaxed);
        (bits as u32 as i32, (bits >> 32) as u32 as i32)
    }

    /// Set `SO_SNDTIMEO` - the bound a blocking write on this end honours.
    pub fn set_sndtimeo(&self, tv: (i32, i32)) {
        let bits = (tv.0 as u32 as u64) | ((tv.1 as u32 as u64) << 32);
        self.sndtimeo_bits.store(bits, Ordering::Relaxed);
    }

    /// `SO_PASSCRED` as set.
    pub fn set_passcred(&self, on: bool) {
        self.passcred.store(on, Ordering::Relaxed);
    }

    /// Half-close the writing direction. The far end's next read drains what
    /// is buffered and then reports end-of-stream, which is the whole point of
    /// a half-close: the peer is told no more is coming without the reader's
    /// own direction going anywhere.
    pub fn shut_write(&self) {
        self.write.shut_write();
    }

    /// Half-close the reading direction: this end's reads report
    /// end-of-stream from now on, and the peer's writes fail as they would to
    /// a closed pipe.
    pub fn shut_read(&self) {
        self.read.shut_read();
    }

    /// Queue an SCM_RIGHTS handover for the peer to pick up on its next read.
    /// It rides the writing direction, which is the buffer the peer reads.
    /// `false` says the receive queue is at its budget.
    pub fn send_scm(&self, fds: Vec<Arc<super::File>>) -> bool {
        self.write.push_scm(fds)
    }

    /// Write bytes and queue their `SCM_RIGHTS` descriptors **together**, so a
    /// reader on another core cannot take the bytes before the handover lands
    /// (see [`PipeEnd::write_once_scm`]).
    ///
    /// A blocking call loops over the room the writer has, stopping at the
    /// chunk that carries the descriptors; a non-blocking one answers what it
    /// landed with `EAGAIN` when nothing fitted, which is Linux's partial-send
    /// shape. `fds` is consumed only if a chunk was written; an error leaves
    /// them to the caller's cleanup, which closes them as an unsent handover.
    pub fn write_with_scm(
        &self,
        buf: &[u8],
        fds: alloc::vec::Vec<Arc<super::File>>,
        nonblock: bool,
    ) -> VfsResult<usize> {
        let mut done = 0usize;
        let mut fds = Some(fds);
        if buf.is_empty() {
            let Some(f) = fds.take() else {
                return Ok(0);
            };
            let count = f.len();
            if !nonblock && !self.write.scm_has_room(count) {
                self.write.wait_scm_room(count)?;
            }
            if !self.write.push_scm(f) {
                return Err(VfsError::Again);
            }
            return Ok(0);
        }
        while done < buf.len() {
            // A message with descriptors has to fit the receive queue before
            // any of its bytes land: a byte written ahead of a refused
            // handover would be sent twice when the caller retries.
            if let Some(f) = fds.as_ref()
                && !self.write.scm_has_room(f.len())
            {
                if nonblock {
                    if done == 0 {
                        return Err(VfsError::Again);
                    }
                    break;
                }
                if let Err(e) = self.write.wait_scm_room(f.len()) {
                    if done > 0 {
                        if let Some(f) = fds.take() {
                            let _ = self.write.push_scm(f);
                        }
                        return Ok(done);
                    }
                    return Err(e);
                }
                continue;
            }
            let step = match self.write.write_once_scm(&buf[done..], &mut fds, nonblock) {
                Ok(step) => step,
                // Another writer took the last room between the check and
                // the write; a blocking sender waits for the reader again.
                Err(VfsError::Again) if !nonblock => continue,
                Err(e) => return Err(e),
            };
            match step {
                Some(n) => {
                    done += n;
                    // Data arrived for a blocked reader - the wake `write_at`
                    // sends after every successful step, and the half without
                    // which the reader parked in `recvmsg` slept through the
                    // whole handover.
                    self.write.wake_waiters(false);
                    // A non-blocking send answers the prefix it landed; the
                    // descriptors were attached to that prefix's last byte.
                    if nonblock && done < buf.len() {
                        break;
                    }
                }
                None => {
                    if nonblock {
                        if done == 0 {
                            return Err(VfsError::Again);
                        }
                        break;
                    }
                    if let Err(e) = self.write.wait_writable(1) {
                        // A partial send is a legal answer, and the
                        // descriptors belong to the bytes that did land: a
                        // caller that retries what it thinks failed would
                        // otherwise queue the handover twice.
                        if done > 0 {
                            if let Some(f) = fds.take() {
                                self.write.push_scm(f);
                            }
                            return Ok(done);
                        }
                        return Err(e);
                    }
                }
            }
        }
        Ok(done)
    }

    /// Take the handover the peer queued for this end, if any.
    pub fn take_scm(&self) -> Option<Vec<Arc<super::File>>> {
        self.read.take_scm()
    }

    /// The handover a peek would report, cloned rather than taken. See
    /// [`PipeEnd::peek_scm`].
    pub fn peek_scm(&self) -> Option<Vec<Arc<super::File>>> {
        self.read.peek_scm()
    }

    /// Look at the bytes a read would hand back, without taking them. See
    /// [`PipeEnd::peek_once`].
    pub fn peek(&self, buf: &mut [u8]) -> VfsResult<Option<usize>> {
        self.read.peek_once(buf)
    }

    /// Whether a handover is waiting to be taken, without taking it. See
    /// [`PipeEnd::scm_due`].
    pub fn scm_due(&self) -> bool {
        self.read.scm_due()
    }
}

impl Inode for DuplexEnd {
    /// A socketpair is not a pipe and Linux does not answer it like one: the
    /// read half keeps `EPOLLIN` when the peer has gone - `unix_poll` sets
    /// `EPOLLIN` and `EPOLLHUP` together once the peer closed - where a pipe
    /// drops the read condition and reports the hang-up alone. Both readings
    /// are honest here (a read does answer 0 either way); the socket's is the
    /// tolerant one, and it is what the socketpair's own callers were written
    /// against, so the pipe's news is added *beside* it rather than replacing
    /// it.
    fn poll_ready(&self) -> Ready {
        Ready {
            read: self.read.poll_ready().read || self.read.poll_hup(),
            write: self.write.poll_ready().write,
        }
    }

    /// The peer is gone altogether: nobody is writing into this end and nobody
    /// is reading what it writes. A *half*-close is only the first of those,
    /// and Linux calls it something else again - `EPOLLRDHUP` with `EPOLLIN`,
    /// not a hang-up - so the two directions have to agree before this is true.
    fn poll_hup(&self) -> bool {
        self.read.poll_hup() && self.write.poll_err()
    }

    /// Never: a socket has error conditions (a pending `sk_err`), but a peer
    /// that has simply gone is the hang-up above, not one of them.
    fn poll_err(&self) -> bool {
        false
    }

    /// Neither half of a socketpair is seekable, for the same reason a pipe
    /// is not.
    fn seekable(&self) -> bool {
        false
    }

    /// The two halves keep their own counts - a socketpair is two one-way
    /// links, so this end's *read* count lives in its read half and its
    /// *write* count in its write half. Folding them into one number is what
    /// let a peer draining its send window report an `EPOLLIN` edge that never
    /// happened (the l.c probe, `docs/notes/` §3.44).
    fn poll_arrivals(&self) -> Option<Arrivals> {
        let read = self.read.poll_arrivals()?;
        let write = self.write.poll_arrivals()?;
        Some(Arrivals {
            read: read.read,
            write: write.write,
        })
    }

    fn poll_subscribe(&self, id: TaskId) {
        // Both halves, on purpose: a waiter wants to hear about data arriving
        // *and* about room appearing, and each half knows which of those its
        // own waiters are after.
        self.read.poll_subscribe(id);
        self.write.poll_subscribe(id);
    }

    fn poll_unsubscribe(&self, id: TaskId) {
        self.read.poll_unsubscribe(id);
        self.write.poll_unsubscribe(id);
    }

    fn as_duplex(&self) -> Option<&DuplexEnd> {
        Some(self)
    }

    /// `FIONREAD` on a `SOCK_STREAM` socketpair end reports the bytes queued in
    /// its *receive* half - what the peer has written and this end has not read.
    /// Measured on the host (`probe_fionread2.c`: 3 + 4 written answers 7, the
    /// whole stream rather than the first write). The writer's own end has an
    /// empty queue and answers 0.
    fn fionread(&self) -> Option<VfsResult<usize>> {
        Some(Ok(self.read.buffered()))
    }

    fn metadata(&self) -> Metadata {
        // A stream socket has no size, and nothing but the ends holds it. The
        // kind is `Socket`, which is what Linux reports for *any* socket
        // descriptor - measured: a `socketpair` end's `st_mode` is `0o140777`
        // (`docs/notes/probes/probe_desc_mode.c`). `File` here was the same
        // mistake the anonymous pipe made, and for the same reason: the
        // filesystem's vocabulary has a word for it.
        Metadata {
            ino: 0,
            kind: NodeKind::Socket,
            size: 0,
        }
    }

    /// Linux's socket mode for a descriptor: `S_IFSOCK|0777`, the word
    /// `unix_bind` puts on a socket's inode. A *name* a socket is bound to
    /// carries the umask's answer (`0777 & ~umask`, measured `0o140755`), which
    /// is `mode_of`'s `Socket` default and stays with the name.
    fn mode(&self) -> u32 {
        0o777
    }

    fn read_at(&self, offset: u64, buf: &mut [u8]) -> VfsResult<usize> {
        self.read.read_at(offset, buf)
    }

    fn write_at(&self, offset: u64, buf: &[u8]) -> VfsResult<usize> {
        self.write.write_at(offset, buf)
    }
}

#[cfg(all(test, not(target_os = "none")))]
mod tests {
    use alloc::sync::Arc;
    use alloc::vec;

    use super::{CAPACITY, Channel, DuplexEnd, PIPE_BUF, Role, pair};
    use mpos_cred::UCred;

    use crate::vfs::{File, Inode, NodeKind, VfsError};

    /// Every pipe is a node of its own: a distinct inode number, and a
    /// descriptor name built from it.
    ///
    /// The counterfactual is what the guest measured before this: `pipe:[0]`
    /// for every pipe and `anon:[0]` for a half whose role is not a duplex, so
    /// two pipes in one process could not be told apart and no tool could pair
    /// a pipe's ends.
    #[test]
    fn every_pipe_is_numbered_and_names_itself() {
        let (read, write) = pair();
        let (read2, _write2) = pair();

        let ino = read.metadata().ino;
        assert_ne!(ino, 0, "a pipe reported inode zero");
        assert_ne!(
            ino,
            read2.metadata().ino,
            "two pipes reported one inode number"
        );
        // Both ends of one pipe are the *same* node: that is what lets a tool
        // pair them, and it is why the number is the pipe's rather than the
        // descriptor's (`docs/notes/` §6.200 measures the same rule for fds).
        assert_eq!(
            read.metadata().ino,
            write.metadata().ino,
            "the two ends of one pipe reported different inode numbers"
        );
        assert_eq!(
            read.fd_name(),
            Some(alloc::format!("pipe:[{ino}]")),
            "a pipe did not name itself"
        );
        assert_eq!(write.fd_name(), read.fd_name());
    }

    /// What `stat` reports a pipe's type and mode as - the pair a jobserver
    /// client reads as `S_ISFIFO(fstat(fd).st_mode)`.
    ///
    /// Measured on the host (`docs/notes/probes/probe_desc_mode.c`): an
    /// anonymous pipe is `S_IFIFO|0600`, and a FIFO's *description* defers to
    /// the word its name carries, so its end reports none of its own. The
    /// counterfactual is the guest's own reading before this: `st_mode`
    /// `0o100644` - a regular file - for a pipe that was one.
    #[test]
    fn a_pipe_is_a_fifo_with_the_missing_permissions() {
        let (read, write) = pair();
        for end in [&read, &write] {
            assert_eq!(end.metadata().kind, NodeKind::Fifo, "a pipe is S_IFIFO");
            assert_eq!(end.mode(), 0o600, "a pipe is 0600");
            // Reported without being *kept*: a pipe has no chmod, and saying it
            // keeps modes would put every read and write through `may_as`.
            assert!(!end.keeps_modes(), "a pipe must not police its own modes");
        }
        // A named FIFO's end has the name's word, not the pipe's.
        let ch = Channel::new(NodeKind::Fifo, 9);
        let end = ch.open(Role::Read, true).unwrap();
        assert_eq!(end.metadata().kind, NodeKind::Fifo);
        assert_eq!(end.mode(), 0, "a FIFO's end defers to its name");
    }

    /// A socketpair's end is a socket - `S_IFSOCK|0777`, which is what Linux
    /// reports for any socket descriptor (`unix_bind` puts that word on the
    /// inode; a bound *name* carries the umask's answer, `0o140755`).
    #[test]
    fn a_socketpair_end_is_a_socket() {
        let (a, _b) = DuplexEnd::pair(UCred::default());
        assert_eq!(a.metadata().kind, NodeKind::Socket, "a socket is S_IFSOCK");
        assert_eq!(a.mode(), 0o777, "a socket descriptor is 0777");
    }

    #[test]
    fn a_socketpair_carries_bytes_both_ways() {
        let (a, b) = DuplexEnd::pair(UCred::default());
        let mut buf = [0u8; 8];

        assert_eq!(a.write_at(0, b"ping").unwrap(), 4);
        assert_eq!(b.read_at(0, &mut buf).unwrap(), 4);
        assert_eq!(&buf[..4], b"ping");

        // The other direction runs over the other buffer, so a reply cannot
        // be read back as an echo of what was just written.
        assert_eq!(b.write_at(0, b"pong").unwrap(), 4);
        assert_eq!(a.read_at(0, &mut buf).unwrap(), 4);
        assert_eq!(&buf[..4], b"pong");
    }

    #[test]
    fn an_scm_handover_rides_only_the_direction_it_was_sent_on() {
        let (a, b) = DuplexEnd::pair(UCred::default());
        // Two distinct open files, handed over in order on a's write side.
        let f1 = Arc::new(File::new(DuplexEnd::pair(UCred::default()).0));
        let f2 = Arc::new(File::new(DuplexEnd::pair(UCred::default()).0));
        let p1 = Arc::as_ptr(&f1);
        let p2 = Arc::as_ptr(&f2);

        // Before anything is sent, neither side owes the other a handover.
        assert!(a.take_scm().is_none());
        assert!(b.take_scm().is_none());

        a.send_scm(vec![f1, f2]);

        // The handover left on a's write direction, so it is not readable back
        // on a's own (inbound) side - only the peer pops what was sent to it.
        assert!(a.take_scm().is_none(), "a's send is not echoed to a");
        let got = b.take_scm().expect("the handover arrives on b");
        assert_eq!(got.len(), 2, "both descriptors ride one message");
        assert_eq!(Arc::as_ptr(&got[0]), p1, "in the order they were queued");
        assert_eq!(Arc::as_ptr(&got[1]), p2);
    }

    /// The SCM queue is charged against Linux's default socketpair
    /// `SO_RCVBUF`: 212 992 bytes at 776 bytes per one-descriptor message is
    /// 274 entries, which is the number the Linux probe measured (278 at its
    /// 766-byte skb charge). A sender past it is refused `EAGAIN`, and a read
    /// that takes one handover makes room for the next.
    #[test]
    fn the_handover_queue_stops_at_its_receive_budget() {
        let (a, b) = DuplexEnd::pair(UCred::default());
        let f = Arc::new(File::new(DuplexEnd::pair(UCred::default()).0));
        let mut accepted = 0;
        while a.write_with_scm(b"x", vec![Arc::clone(&f)], true).is_ok() {
            accepted += 1;
            assert!(accepted < 10_000, "the handover queue never refused");
        }
        assert!(
            (200..=300).contains(&accepted),
            "accepted {accepted} messages"
        );
        assert!(
            matches!(
                a.write_with_scm(b"x", vec![Arc::clone(&f)], true),
                Err(VfsError::Again)
            ),
            "the refusal is EAGAIN, not a broken pipe"
        );

        let mut buf = [0u8; 1];
        assert_eq!(b.read_at(0, &mut buf).unwrap(), 1);
        assert!(b.take_scm().is_some(), "the first handover is delivered");
        assert!(
            a.write_with_scm(b"y", vec![Arc::clone(&f)], true).is_ok(),
            "the read returned room to the queue"
        );
    }

    /// A data-less `sendmsg` is this kernel's recorded divergence from Linux
    /// (it delivers the handover instead of dropping it), and it is the shape a
    /// loop can send without spending any pipe buffer - so it is charged the
    /// same per-message cost and stopped at the same budget.
    #[test]
    fn a_data_less_handover_spends_the_same_budget() {
        let (a, b) = DuplexEnd::pair(UCred::default());
        let f = Arc::new(File::new(DuplexEnd::pair(UCred::default()).0));
        let mut accepted = 0;
        while a.send_scm(vec![Arc::clone(&f)]) {
            accepted += 1;
            assert!(accepted < 10_000, "the handover queue never refused");
        }
        assert!(
            (200..=300).contains(&accepted),
            "accepted {accepted} messages"
        );
        assert!(
            b.take_scm().is_some(),
            "a data-less handover is due at once"
        );
        assert!(a.send_scm(vec![Arc::clone(&f)]), "the read made room");
    }

    #[test]
    fn a_peek_shows_the_front_without_taking_it() {
        let (a, b) = DuplexEnd::pair(UCred::default());
        let mut buf = [0u8; 8];

        assert_eq!(a.write_at(0, b"abcdefghij").unwrap(), 10);
        // The look is repeatable, copies only what the caller asked for, and
        // leaves every byte where the read will find it.
        assert_eq!(b.peek(&mut buf[..4]).unwrap(), Some(4));
        assert_eq!(&buf[..4], b"abcd");
        assert_eq!(b.peek(&mut buf[..4]).unwrap(), Some(4));
        assert_eq!(&buf[..4], b"abcd");

        // A peek of the whole stream answers the whole stream and still takes
        // nothing.
        let mut all = [0u8; 16];
        assert_eq!(b.peek(&mut all).unwrap(), Some(10));
        assert_eq!(&all[..10], b"abcdefghij");
        assert_eq!(b.read_at(0, &mut buf).unwrap(), 8);
        assert_eq!(&buf[..8], b"abcdefgh");
        assert_eq!(b.read_at(0, &mut buf).unwrap(), 2);
        assert_eq!(&buf[..2], b"ij");

        // Empty with a writer: "nothing yet"; empty with no writer: EOF.
        assert_eq!(b.peek(&mut buf).unwrap(), None);
        drop(a);
        assert_eq!(b.peek(&mut buf).unwrap(), Some(0));
    }

    #[test]
    fn bytes_and_their_handover_are_queued_by_one_call() {
        let (a, b) = DuplexEnd::pair(UCred::default());
        let f = Arc::new(File::new(DuplexEnd::pair(UCred::default()).0));
        let want = Arc::as_ptr(&f);

        // One call carries the bytes and the descriptors; a caller that has to
        // pair `write` with `send_scm` leaves a window a reader on another core
        // can take the byte in (`docs/notes/` §17, `t-prime`).
        assert_eq!(a.write_with_scm(b"xy", vec![f], false).unwrap(), 2);
        assert!(
            b.peek_scm().is_some(),
            "the handover is queued with the bytes, before the read"
        );
        let mut buf = [0u8; 2];
        assert_eq!(b.read_at(0, &mut buf).unwrap(), 2);
        assert_eq!(&buf, b"xy");
        let taken = b.take_scm().expect("the handover is due with its bytes");
        assert_eq!(Arc::as_ptr(&taken[0]), want, "the same file");
    }

    #[test]
    fn a_peeked_handover_is_delivered_again_to_the_read() {
        let (a, b) = DuplexEnd::pair(UCred::default());
        let f = Arc::new(File::new(DuplexEnd::pair(UCred::default()).0));
        let want = Arc::as_ptr(&f);
        a.write_at(0, b"x").unwrap();
        a.send_scm(vec![f]);

        // `MSG_PEEK` reports the queued record and the queue keeps it; Linux
        // installs a copy of each descriptor and the read installs another.
        let peeked = b.peek_scm().expect("the handover is visible to a peek");
        assert_eq!(peeked.len(), 1);
        assert_eq!(
            Arc::as_ptr(&peeked[0]),
            want,
            "the same file, not a new one"
        );
        assert!(
            !b.scm_due(),
            "the record becomes due when its bytes are consumed"
        );
        drop(peeked);

        let mut buf = [0u8; 1];
        assert_eq!(b.read_at(0, &mut buf).unwrap(), 1);
        let taken = b.take_scm().expect("the read still gets the record");
        assert_eq!(Arc::as_ptr(&taken[0]), want);
        assert!(b.take_scm().is_none(), "and only once");
    }

    #[test]
    fn half_closing_a_socketpair_leaves_the_other_direction_running() {
        let (a, b) = DuplexEnd::pair(UCred::default());
        a.write_at(0, b"last").unwrap();
        a.shut_write();

        // What was already in flight is still delivered, and only then does
        // the far end hear that nothing more is coming.
        let mut buf = [0u8; 8];
        assert_eq!(b.read_at(0, &mut buf).unwrap(), 4);
        assert_eq!(&buf[..4], b"last");
        assert_eq!(b.read_at(0, &mut buf).unwrap(), 0, "EOF");

        // b's own direction is untouched, which is the point of a half-close.
        assert_eq!(b.write_at(0, b"still here").unwrap(), 10);
        assert_eq!(a.read_at(0, &mut buf).unwrap(), 8); // buf is 8 bytes
    }

    #[test]
    fn shutting_down_twice_is_harmless() {
        let (a, _b) = DuplexEnd::pair(UCred::default());
        a.shut_write();
        // The second call must not take the end out of the writer count again,
        // and the drop that follows must not take it out a third time: an
        // underflow here would be reported as a panic on a `u32`.
        a.shut_write();
        drop(a);
    }

    #[test]
    fn a_shut_down_reader_makes_the_peer_write_fail() {
        let (a, b) = DuplexEnd::pair(UCred::default());
        a.shut_read();
        assert_eq!(b.write_at(0, b"nobody").err(), Some(VfsError::BrokenPipe));
    }

    #[test]
    fn dropping_one_end_ends_the_stream_the_way_a_pipe_does() {
        let (a, b) = DuplexEnd::pair(UCred::default());
        drop(b);
        let mut buf = [0u8; 4];
        assert_eq!(a.read_at(0, &mut buf).unwrap(), 0, "the far end is gone");
        assert_eq!(a.write_at(0, b"gone").err(), Some(VfsError::BrokenPipe));
    }

    #[test]
    fn a_pipe_carries_bytes_from_writer_to_reader() {
        let (read_end, write_end) = pair();

        assert_eq!(write_end.write_at(0, b"hello").unwrap(), 5);
        assert_eq!(read_end.metadata().size, 5);

        let mut buf = [0u8; 8];
        assert_eq!(read_end.read_at(0, &mut buf).unwrap(), 5);
        assert_eq!(&buf[..5], b"hello");
        // The writer is still alive, so an empty pipe is a wait, not an EOF.
        assert_eq!(read_end.read_once(&mut buf).unwrap(), None);
    }

    #[test]
    fn a_write_at_most_pipe_buf_never_splits() {
        let (read_end, write_end) = pair();

        // Fill until fewer than PIPE_BUF bytes of room are left.
        let big = vec![0u8; CAPACITY - PIPE_BUF + 1];
        assert_eq!(write_end.write_at(0, &big).unwrap(), big.len());

        // There is room, but not for a record this size: the write waits.
        assert_eq!(write_end.write_once(&vec![1u8; PIPE_BUF]).unwrap(), None);
        // A smaller record still lands in the same room.
        assert_eq!(write_end.write_once(&[2u8; 16]).unwrap(), Some(16));
        // And the reader sees both parts in order.
        let mut buf = vec![0u8; CAPACITY];
        assert_eq!(read_end.read_at(0, &mut buf).unwrap(), big.len() + 16);
        assert_eq!(&buf[big.len()..big.len() + 16], &[2u8; 16]);
    }

    #[test]
    fn a_write_bigger_than_the_pipe_makes_progress_in_pieces() {
        let (read_end, write_end) = pair();

        let big = vec![7u8; CAPACITY + 1];
        assert_eq!(write_end.write_once(&big).unwrap(), Some(CAPACITY));
        // Full, and the write is unrecord-sized: nothing more fits.
        assert_eq!(write_end.write_once(&[8u8; 4]).unwrap(), None);

        let mut buf = vec![0u8; CAPACITY];
        assert_eq!(read_end.read_at(0, &mut buf).unwrap(), CAPACITY);
        assert!(buf.iter().all(|&b| b == 7));
        // The freed room takes the rest, but only as much as fits.
        assert_eq!(write_end.write_once(&big[CAPACITY..]).unwrap(), Some(1));
    }

    #[test]
    fn dropping_the_writer_ends_the_stream() {
        let (read_end, write_end) = pair();
        write_end.write_at(0, b"last").unwrap();
        drop(write_end);

        // Buffered data survives the writer; EOF comes after it drains.
        let mut buf = [0u8; 8];
        assert_eq!(read_end.read_at(0, &mut buf).unwrap(), 4);
        assert_eq!(&buf[..4], b"last");
        assert_eq!(read_end.read_at(0, &mut buf).unwrap(), 0, "EOF");
        assert_eq!(read_end.read_at(0, &mut buf).unwrap(), 0, "EOF is sticky");
    }

    #[test]
    fn a_writer_parks_for_a_whole_record_not_mere_room() {
        // The regression: `write_once` admits a record-sized write only with a
        // full record free, so the condition a blocked writer sleeps on must
        // agree. If it woke on `any` room instead, a writer waiting on a
        // partial line would be woken, refused again, and spin at 100% CPU
        // rather than sleeping until the reader makes real room.
        let (read_end, write_end) = pair();

        // Fill all but 1000 bytes: there is room, but not a whole record's.
        write_end.write_at(0, &vec![7u8; CAPACITY - 1000]).unwrap();
        assert!(
            !write_end.writable_or_broken(PIPE_BUF),
            "a record must wait"
        );
        assert!(write_end.writable_or_broken(1), "one byte can go through");

        // Draining the pipe down frees a whole record's worth, so the parked
        // record write can finally proceed.
        let mut all = vec![0u8; CAPACITY];
        assert_eq!(read_end.read_at(0, &mut all).unwrap(), CAPACITY - 1000);
        assert!(write_end.writable_or_broken(PIPE_BUF), "a record fits now");

        // A vanished reader outranks the room question: the wait must end so the
        // writer learns about `EPIPE`, even with no space at all.
        let (read_end, write_end) = pair();
        write_end.write_at(0, &vec![7u8; CAPACITY]).unwrap();
        assert!(!write_end.writable_or_broken(1));
        drop(read_end);
        assert!(write_end.writable_or_broken(PIPE_BUF), "broken beats full");
    }

    #[test]
    fn writing_with_no_reader_is_broken_pipe() {
        let (read_end, write_end) = pair();
        drop(read_end);

        assert_eq!(
            write_end.write_at(0, b"nobody listening").err(),
            Some(VfsError::BrokenPipe)
        );
        // Draining first does not help: the reader is gone for good.
        let (read_end, write_end) = pair();
        write_end.write_at(0, b"hi").unwrap();
        drop(read_end);
        assert_eq!(write_end.write_once(b"!").err(), Some(VfsError::BrokenPipe));
    }

    #[test]
    fn a_nonblocking_end_answers_eagain_rather_than_waiting() {
        let (read_end, write_end) = pair();
        read_end.set_nonblocking(true);

        // Empty with a writer alive: EAGAIN, not a wait (which would panic
        // on the host - the wait needs a scheduler - and park the caller
        // forever on the machine).
        let mut buf = [0u8; 4];
        assert_eq!(read_end.read_at(0, &mut buf).err(), Some(VfsError::Again));

        // Buffered data still reads back: the flag changes what a *wait*
        // is, not what a read takes.
        assert_eq!(write_end.write_at(0, b"data").unwrap(), 4);
        assert_eq!(read_end.read_at(0, &mut buf).unwrap(), 4);
        assert_eq!(&buf[..4], b"data");

        // A full pipe answers a writer the same way: fill to capacity, and
        // one more write is EAGAIN rather than a park.
        write_end.set_nonblocking(true);
        let big = vec![0u8; CAPACITY];
        assert_eq!(write_end.write_at(0, &big).unwrap(), CAPACITY);
        assert_eq!(write_end.write_at(0, b"more").err(), Some(VfsError::Again));

        // Draining lets writes through again: the EAGAIN was about the
        // state, not the pipe's lifetime.
        let mut sink = vec![0u8; CAPACITY];
        assert_eq!(read_end.read_at(0, &mut sink).unwrap(), CAPACITY);
        assert_eq!(write_end.write_at(0, b"done").unwrap(), 4);

        // EOF outranks the flag: with the writer gone, the drain reads the
        // last bytes and then answers 0, exactly as a blocking one would.
        write_end.shut_write();
        assert_eq!(read_end.read_at(0, &mut buf).unwrap(), 4);
        assert_eq!(read_end.read_at(0, &mut buf).unwrap(), 0, "EOF");
    }

    #[test]
    fn zero_sized_operations_do_nothing() {
        let (read_end, write_end) = pair();
        assert_eq!(read_end.read_at(0, &mut []).unwrap(), 0);
        assert_eq!(write_end.write_at(0, b"").unwrap(), 0);
    }

    /// A FIFO's rendezvous, at the one place the host can drive it without
    /// blocking: the *non-blocking* doors. A non-blocking writer with no reader
    /// is refused (`ENXIO`) rather than parked, and a non-blocking reader with
    /// no writer opens (its reads will see end-of-stream) - both measured on a
    /// current host in `docs/notes/probes/probe_fifo.c`, and the shape the whole
    /// rendezvous turns on.
    #[test]
    fn a_fifo_channel_refuses_a_lonely_nonblocking_writer() {
        let ch = Channel::new(NodeKind::Fifo, 7);

        // No reader anywhere: a non-blocking writer hears ENXIO, and taking the
        // count is rolled back so the FIFO remembers no writer either.
        assert_eq!(ch.open(Role::Write, true).err(), Some(VfsError::NoDevice));
        // Which the next reader proves: it opens (its own non-blocking reader
        // path) and reads end-of-stream, not the EAGAIN a live writer would give.
        let rd = ch.open(Role::Read, true).unwrap();
        let mut buf = [0u8; 4];
        assert_eq!(rd.read_once(&mut buf).unwrap(), Some(0), "no writer at all");
    }

    /// The reader parks first (non-blocking, so it returns), and the writer that
    /// arrives finds it - the property that keeps the two sides from deadlocking.
    /// The writer's open is *blocking* and returns at once, because the parked
    /// reader already counts as a reader.
    #[test]
    fn a_fifo_channel_pairs_a_reader_and_a_writer() {
        let ch = Channel::new(NodeKind::Fifo, 9);
        let rd = ch.open(Role::Read, true).unwrap();
        // Blocking, and it must *return* - the reader is already counted.
        let wr = ch.open(Role::Write, false).unwrap();

        assert_eq!(wr.write_at(0, b"hey").unwrap(), 3);
        let mut buf = [0u8; 8];
        assert_eq!(rd.read_at(0, &mut buf).unwrap(), 3);
        assert_eq!(&buf[..3], b"hey");
    }

    /// `O_RDWR` is one description that is both ends, so it is its own peer and
    /// never waits - and its `metadata` reports the FIFO, not an anonymous pipe.
    #[test]
    fn a_fifo_open_readwrite_is_its_own_peer() {
        let ch = Channel::new(NodeKind::Fifo, 11);
        let both = ch.open(Role::Both, false).unwrap();

        assert_eq!(both.metadata().kind, NodeKind::Fifo);
        assert_eq!(both.metadata().ino, 11);
        assert!(!both.seekable(), "a FIFO is ESPIPE");
        // It writes to, and reads back from, the one buffer.
        assert_eq!(both.write_at(0, b"round").unwrap(), 5);
        let mut buf = [0u8; 8];
        assert_eq!(both.read_at(0, &mut buf).unwrap(), 5);
        assert_eq!(&buf[..5], b"round");
    }

    /// The buffer is discarded when both counts reach zero - the reader here
    /// closes while the writer still holds it (so nothing is discarded), and the
    /// writer's close takes both to zero and drops the two unread bytes.
    #[test]
    fn closing_a_fifos_last_two_ends_discards_the_buffer() {
        let ch = Channel::new(NodeKind::Fifo, 13);
        let rd = ch.open(Role::Read, true).unwrap();
        let wr = ch.open(Role::Write, true).unwrap();
        assert_eq!(wr.write_at(0, b"xy").unwrap(), 2);

        // Reader gone, writer alive: the bytes stay for whoever is left, which
        // is nobody - but the buffer is not discarded yet.
        drop(rd);
        assert_eq!(wr.metadata().size, 2, "not discarded while a writer lives");
        // The last end goes: both counts are zero, and the buffer with them.
        drop(wr);

        let fresh = ch.open(Role::Read, true).unwrap();
        assert_eq!(fresh.metadata().size, 0, "the next open starts empty");
        let mut buf = [0u8; 4];
        assert_eq!(fresh.read_once(&mut buf).unwrap(), Some(0));
    }

    /// `pipe_poll`'s two conditions, and the one that is easy to get wrong:
    /// the end of the stream is a *hang-up*, not another way of being
    /// readable. A waiter that ends on `EPOLLHUP` alone - udev's
    /// `spawn_wait`, whose epoll loop takes a read's 0 as "ask again" and
    /// the hang-up as "done" - can only finish while the two stay apart.
    #[test]
    fn end_of_stream_is_a_hang_up_and_not_a_read_condition() {
        let (read_end, write_end) = pair();

        // A writer still attached and nothing buffered: neither condition.
        assert!(!read_end.poll_ready().read);
        assert!(!read_end.poll_hup());
        assert!(!read_end.poll_err());

        // Bytes waiting: readable, and not hung up.
        write_end.write_at(0, b"x").unwrap();
        assert!(read_end.poll_ready().read);
        assert!(!read_end.poll_hup());

        // The writer goes, with the byte still unread: both, as Linux
        // reports both.
        drop(write_end);
        assert!(read_end.poll_ready().read);
        assert!(read_end.poll_hup());

        // Drained: the read condition is gone and the hang-up is what is
        // left. This is the state the udev waiter has to be able to see.
        let mut buf = [0u8; 1];
        assert_eq!(read_end.read_at(0, &mut buf).unwrap(), 1);
        assert!(!read_end.poll_ready().read);
        assert!(read_end.poll_hup());
        assert!(!read_end.poll_err(), "this end is the reader, and it lives");
    }

    /// The other half of the same rule, plus the socketpair's difference: a
    /// write end whose readers are gone reports the *error* condition, and a
    /// socketpair keeps its peer-closed news readable as well (`unix_poll`
    /// sets `EPOLLIN` and `EPOLLHUP` together, where a pipe does not).
    #[test]
    fn a_lost_reader_is_an_error_and_a_socketpair_stays_readable() {
        let (read_end, write_end) = pair();
        assert!(!write_end.poll_err());
        assert!(!write_end.poll_hup(), "the writer counts itself");
        drop(read_end);
        assert!(write_end.poll_err(), "nobody left to write to");
        assert!(
            write_end.poll_ready().write,
            "a write answers EPIPE, not a wait"
        );

        let (a, b) = DuplexEnd::pair(UCred::default());
        drop(b);
        assert!(a.poll_hup(), "the peer closed, both directions with it");
        assert!(
            !a.poll_err(),
            "and a socket calls that a hang-up, not an error"
        );
        assert!(
            a.poll_ready().read,
            "a unix socket answers end-of-stream as readable too"
        );
    }
}
