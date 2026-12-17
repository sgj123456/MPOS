//! Pseudo-terminals: the `/dev/ptmx` master and the `/dev/pts/N` slaves.
//!
//! A pty is a terminal pair with a wire between them instead of a UART. One
//! end - the *master* - is not a terminal at all: it is a byte channel that a
//! program like a terminal emulator holds. The other end - the *slave* - is a
//! real terminal with a line discipline, termios and a `/dev/pts/N` name, and
//! that is where a shell does its editing. Bytes written to the master are
//! typed at the slave; bytes the slave prints are read from the master.
//!
//! This kernel holds masters itself, for its virtual consoles: `/dev/tty1`
//! through `/dev/tty6` are the slave ends of six pairs minted at boot, and
//! the console multiplexer - the thing that turns the one serial wire the
//! machine has into six terminals - reads their masters. `/dev/ptmx` is the
//! allocator for everyone else: it is one name, and every open of it mints a
//! new pair and hands back that pair's master, which is why
//! [`Inode::open_replacement`](super::Inode::open_replacement) exists at all -
//! a shared inode cannot be "a different thing each time".
//!
//! # The setup sequence the lock protects
//!
//! `posix_openpt` then `grantpt` then `unlockpt` then `open("/dev/pts/N")`.
//! A slave that is opened before `unlockpt` would be one whose owner is not
//! yet set, so opening a locked slave is `EIO` - the lock is what makes the
//! sequence mean something rather than being four calls in a hopeful order.

use alloc::collections::{BTreeMap, VecDeque};
use alloc::sync::{Arc, Weak};
use alloc::vec::Vec;
use core::sync::atomic::Ordering;

use crate::sync::spin::RefLock;

use super::devfs::NodePerms;
use super::tty::{Tty, TtyOutput};
use super::{Arrivals, Inode, Metadata, NodeKind, Ready, VfsError, VfsResult};
use crate::sched::policy::TaskId;
use crate::term::vc::VC_COUNT;

/// How many pairs may exist at once, as `/proc/sys/kernel/pty/max` reports.
/// Linux's default; the number a library reads before deciding whether it is
/// worth asking for one more.
pub const MAX: u32 = 4096;

/// How much a slave may have printed that the master has not yet taken.
///
/// The bound is what makes an unstoppable flood stoppable. Without it a program
/// writing a big file to its terminal (`bat` over a minified HTML) never blocks:
/// the bytes pile into memory, the program runs to its end and exits, and the
/// only thing left is the wire, which nothing can now interrupt or switch away
/// from. With it the writer parks once the buffer is full: it stays alive and
/// still in the foreground, so Ctrl-C reaches it, and the mux keeps carrying
/// the buffered tail out between chunks, so `^A <num>` switches on the next lap
/// rather than after the whole file has crawled over COM1.
#[cfg_attr(not(target_os = "none"), allow(dead_code))]
const TO_MASTER_MAX: usize = 64 * 1024;

/// The `tty` major and the minor a pty slave's device number starts at. Linux
/// uses 136 for `/dev/pts/*`, and 5:2 for `/dev/ptmx` itself.
const PTS_MAJOR: u32 = 136;
const PTMX_DEV_ID: (u32, u32) = (5, 2);

/// One pair.
pub struct Pty {
    number: u32,
    /// What the slave's `st_rdev` reports: `(4, n)` for a virtual console's
    /// slave, `(136, n)` for one from `/dev/ptmx`. `ttyname(3)` tells the
    /// two apart by exactly this.
    slave_dev_id: (u32, u32),
    state: RefLock<State>,
    /// The slave's terminal: its line discipline, its termios, its editing.
    /// The master has no line discipline of its own here - it is the wire.
    slave: Arc<Tty>,
    /// The numbers `stat` reports for the slave's `/dev/pts/N` name, and the
    /// ones the permission check reads.
    ///
    /// It lives on the pair rather than on [`PtySlave`] because that node is
    /// built fresh on every lookup by the devpts root - per-inode storage
    /// there would lose a `chmod`/`chown` between two `stat`s, and `login`
    /// hands a logged-in user their terminal by exactly that `chown`. A
    /// dynamic pair is born with the numbers its devpts mount published at
    /// mint time (see [`DevPtsOptions`]); a virtual console's slave is never
    /// served by this wrapper - it has a `/dev/ttyN` name of its own - so its
    /// pair carries the devtmpfs birth number for completeness.
    perm: NodePerms,
}

struct State {
    /// Bytes on their way from the slave to the master: what the slave printed,
    /// and the echo of what was typed at it.
    to_master: VecDeque<u8>,
    /// Set until `unlockpt` (`TIOCSPTLCK` with zero) clears it.
    locked: bool,
    /// Tasks blocked reading the master. A producer cannot name them, but the
    /// pair can, and a wake aimed anywhere else would miss.
    waiters: Vec<TaskId>,
    /// Tasks blocked in [`Pty::push_master_backpressure`], waiting for room in
    /// `to_master` the way the readers wait for bytes in it. `take_master`
    /// creates the room and wakes them.
    write_waiters: Vec<TaskId>,
    /// `O_NONBLOCK` on the description holding the *master*.
    ///
    /// The pair's two ends are one terminal and two descriptions, and Linux
    /// keeps one `O_NONBLOCK` per description: a supervisor that opened the
    /// master nonblocking must not thereby change what the slave's own reader
    /// sees. So the master's bit lives here, on the pair, while the slave's
    /// lives on its [`Tty`] - each end reachable by its own inode
    /// (`PtyMaster::as_pty` against `PtySlave::as_tty`), which is what lets
    /// `sync_nonblocking` put the bit where it belongs.
    master_nonblocking: bool,
}

impl Pty {
    fn new(number: u32, slave_dev_id: (u32, u32), slave_mode: u32, perm: NodePerms) -> Arc<Pty> {
        Arc::new(Pty {
            number,
            slave_dev_id,
            // The `Tty`'s own mode is the birth mode of the `/dev` node that
            // fronts it: a virtual console's slave is born the way devtmpfs
            // births `/dev/tty0`-`/dev/ttyN` (`0600`), while a dynamic pair's
            // `/dev/pts/N` numbers are the devpts mount's (`perm`, see
            // `allocate_dynamic`) and this field is only the terminal's own
            // leftover.
            slave: Arc::new(Tty::new(slave_dev_id, TtyOutput::Pty(number), slave_mode)),
            perm,
            state: RefLock::new(State {
                to_master: VecDeque::new(),
                locked: true,
                waiters: Vec::new(),
                write_waiters: Vec::new(),
                master_nonblocking: false,
            }),
        })
    }

    /// The pair's number: what `TIOCGPTN` reports, and the name the slave
    /// carries in `/dev/pts` when it came from `/dev/ptmx`.
    pub fn number(&self) -> u32 {
        self.number
    }

    /// The slave terminal - the end a shell talks to.
    pub fn slave(&self) -> &Arc<Tty> {
        &self.slave
    }

    /// The device number the master reports, as `st_rdev`.
    pub fn master_dev_id(&self) -> (u32, u32) {
        PTMX_DEV_ID
    }

    /// The device number the slave reports, as `st_rdev`.
    pub fn slave_dev_id(&self) -> (u32, u32) {
        self.slave_dev_id
    }

    fn push_master(&self, bytes: &[u8]) {
        crate::sync::irq::with(|cs| {
            self.state
                .borrow(cs)
                .borrow_mut()
                .to_master
                .extend(bytes.iter().copied());
        });
        // The master's read side moved: this is the one direction a pty counts
        // exactly like a pipe, because it *is* a pipe - bytes landed in the
        // queue a reader takes from. One bump per push, not per byte: measured,
        // two bytes in one `write` are one arrival (the y.c probe,
        // `slave write 'x' -> mIN=1` and `slave write 'y' -> mIN=1`).
        if !bytes.is_empty() {
            self.slave
                .arrivals()
                .to_master
                .fetch_add(1, Ordering::Relaxed);
        }
    }

    /// Copy as much of `bytes` as fits under [`TO_MASTER_MAX`], and report how
    /// many that was. The rest is the caller's to offer again once the master
    /// takes some - see [`push_master_backpressure`](Self::push_master_backpressure).
    #[cfg_attr(not(target_os = "none"), allow(dead_code))]
    fn push_master_bounded(&self, bytes: &[u8]) -> usize {
        let n = crate::sync::irq::with(|cs| {
            let mut state = self.state.borrow(cs).borrow_mut();
            let room = TO_MASTER_MAX.saturating_sub(state.to_master.len());
            let n = room.min(bytes.len());
            state.to_master.extend(bytes[..n].iter().copied());
            n
        });
        if n > 0 {
            self.slave
                .arrivals()
                .to_master
                .fetch_add(1, Ordering::Relaxed);
        }
        n
    }

    /// Whether `to_master` has room a blocked writer can use. The condition the
    /// back-pressure wait turns on, and what `take_master` makes true.
    #[cfg_attr(not(target_os = "none"), allow(dead_code))]
    fn master_room(&self) -> bool {
        crate::sync::irq::with(|cs| self.state.borrow(cs).borrow().to_master.len() < TO_MASTER_MAX)
    }

    /// Mirror the master description's `O_NONBLOCK` onto the pair, where its
    /// read (and a slave's write that would park) consults it.
    pub fn set_master_nonblocking(&self, on: bool) {
        crate::sync::irq::with(|cs| {
            self.state.borrow(cs).borrow_mut().master_nonblocking = on;
        });
    }

    /// Whether the master's description asked not to wait.
    #[cfg_attr(not(target_os = "none"), allow(dead_code))]
    pub fn master_nonblocking(&self) -> bool {
        crate::sync::irq::with(|cs| self.state.borrow(cs).borrow().master_nonblocking)
    }

    /// Push a slave's printed bytes, parking the writing task when the buffer
    /// is full until the master takes enough for the rest.
    ///
    /// The task-context path, and the one that holds the buffer to
    /// [`TO_MASTER_MAX`]: it is the back-pressure that keeps a flood from
    /// running ahead of the one serial wire and out of anyone's reach. Because
    /// it parks through the interruptible wait, a catchable signal ends it - a
    /// Ctrl-C kills the blocked writer rather than leaving it to be killed
    /// after it has already dumped the whole file into memory, and a program
    /// that installed a handler instead is told `EINTR` at its own write.
    /// Joining the wait list before the first attempt mirrors the console's
    /// transmit ring: room that appears between a failed push and the sleep
    /// must have someone to tell.
    ///
    /// The answer is the write's own, in three shapes: everything accepted; a
    /// *partial* count when the wait ended early (`O_NONBLOCK`, or a signal
    /// with bytes already in), which is the answer that cannot duplicate bytes
    /// if the caller retries; or the error that ended a wait that had accepted
    /// nothing - `Again` for a full buffer under `O_NONBLOCK`, `Interrupted`
    /// for a signal, the two errnos Linux gives a tty write for those two
    /// cases.
    #[cfg(target_os = "none")]
    fn push_master_backpressure(&self, bytes: &[u8], nonblocking: bool) -> VfsResult<usize> {
        let id = crate::sched::current();
        self.subscribe_writer(id);
        let mut at = 0;
        while at < bytes.len() {
            at += self.push_master_bounded(&bytes[at..]);
            // Tell the pump there is something to carry before possibly waiting
            // for it to make room; otherwise a full buffer with a sleeping
            // master is nobody waiting on anybody.
            self.wake_master_waiters();
            if at == bytes.len() {
                break;
            }
            let ended = if nonblocking {
                None
            } else {
                match crate::sched::block_until_interruptible(|| self.master_room()) {
                    crate::sched::WaitEnd::Interrupted => Some(VfsError::Interrupted),
                    crate::sched::WaitEnd::Condition | crate::sched::WaitEnd::Deadline => None,
                }
            };
            if let Some(error) = ended {
                self.unsubscribe_writer(id);
                return if at > 0 { Ok(at) } else { Err(error) };
            }
            if nonblocking {
                self.unsubscribe_writer(id);
                return if at > 0 { Ok(at) } else { Err(VfsError::Again) };
            }
        }
        self.unsubscribe_writer(id);
        Ok(at)
    }

    /// Add the running task to the writers' wait list, before it parks on room.
    #[cfg(target_os = "none")]
    fn subscribe_writer(&self, id: TaskId) {
        crate::sync::irq::with(|cs| {
            let mut state = self.state.borrow(cs).borrow_mut();
            if !state.write_waiters.contains(&id) {
                state.write_waiters.push(id);
            }
        });
    }

    /// Take the running task back off the list - the wait ended however it ended.
    #[cfg(target_os = "none")]
    fn unsubscribe_writer(&self, id: TaskId) {
        crate::sync::irq::with(|cs| {
            self.state
                .borrow(cs)
                .borrow_mut()
                .write_waiters
                .retain(|&w| w != id);
        });
    }

    /// Tell the writers that the master took some bytes and room appeared.
    fn wake_writer_waiters(&self) {
        let waiters =
            crate::sync::irq::with(|cs| self.state.borrow(cs).borrow().write_waiters.clone());
        for id in waiters {
            #[cfg(target_os = "none")]
            crate::sched::wake(id);
            #[cfg(not(target_os = "none"))]
            let _ = id;
        }
    }

    /// Wake everyone waiting on the master. Membership is the subscribers'
    /// business - `subscribe_master` and `unsubscribe_master` own it - because
    /// a waiter that is woken but keeps waiting (the mux, a blocked master
    /// read) must still be here for the next push. Consuming the list here
    /// would drop every reader after its first wake, and an output pipe that
    /// works exactly once is not a pipe.
    fn wake_master_waiters(&self) {
        let waiters = crate::sync::irq::with(|cs| self.state.borrow(cs).borrow().waiters.clone());
        for id in waiters {
            #[cfg(target_os = "none")]
            crate::sched::wake(id);
            #[cfg(not(target_os = "none"))]
            let _ = id;
        }
    }

    /// Whether the master has bytes waiting - the mux's parking condition,
    /// and `poll(2)`'s read half for a master descriptor.
    pub fn master_ready(&self) -> bool {
        crate::sync::irq::with(|cs| !self.state.borrow(cs).borrow().to_master.is_empty())
    }

    /// The bytes `FIONREAD` reports on a pty **master**: what the slave has
    /// printed and this end has not read - the `to_master` queue. Measured on
    /// the host (`docs/notes/probes/probe_ttyinq.c`, Linux 7.2.9): three bytes written
    /// to the slave answer 3 on the master.
    pub fn master_buffered(&self) -> usize {
        crate::sync::irq::with(|cs| self.state.borrow(cs).borrow().to_master.len())
    }

    /// Take up to `want` bytes the slave printed, if any.
    pub fn take_master(&self, want: usize) -> Option<Vec<u8>> {
        let taken: Option<Vec<u8>> = crate::sync::irq::with(|cs| {
            let mut state = self.state.borrow(cs).borrow_mut();
            if state.to_master.is_empty() {
                return None;
            }
            let take = state.to_master.len().min(want);
            Some(state.to_master.drain(..take).collect())
        });
        // The **slave's** write side, not the master's: the master reading is
        // the peer taking what the slave printed, and on a pty that is an
        // arrival for the writer - measured, `master read all -> sOUT=1`
        // (the y.c probe), the rule a pipe deliberately does *not*
        // follow (`p.c`: `[pipe] write (still writable) -> n=0`).
        if taken.as_ref().is_some_and(|bytes| !bytes.is_empty()) {
            self.slave
                .arrivals()
                .from_slave
                .fetch_add(1, Ordering::Relaxed);
        }
        // Room the writers parked on only exists once the master has taken it,
        // so this is where a blocked slave is told to go on.
        if taken.is_some() {
            self.wake_writer_waiters();
        }
        taken
    }

    /// Join the list `master_input` wakes when the slave has printed something.
    pub fn subscribe_master(&self, id: TaskId) {
        crate::sync::irq::with(|cs| {
            let mut state = self.state.borrow(cs).borrow_mut();
            if !state.waiters.contains(&id) {
                state.waiters.push(id);
            }
        });
    }

    pub fn unsubscribe_master(&self, id: TaskId) {
        crate::sync::irq::with(|cs| {
            self.state
                .borrow(cs)
                .borrow_mut()
                .waiters
                .retain(|&w| w != id);
        });
    }

    /// Whether the creator still holds the pair locked (`TIOCSPTLCK` set):
    /// opening the slave - by name or through `TIOCGPTPEER` - is `EIO` while
    /// it is. The `grantpt`/`unlockpt` sequence exists so a terminal emulator
    /// can set the slave's owner before any other program can open it.
    pub(crate) fn locked(&self) -> bool {
        crate::sync::irq::with(|cs| self.state.borrow(cs).borrow().locked)
    }

    /// `TIOCSPTLCK`: zero unlocks the pair, anything else locks it again.
    pub fn set_locked(&self, locked: bool) {
        crate::sync::irq::with(|cs| {
            self.state.borrow(cs).borrow_mut().locked = locked;
        });
    }

    /// Bytes typed at the master become input at the slave, through the
    /// slave's own line discipline - the shell sees edited lines, echo and
    /// interrupts exactly as it would on a serial terminal, because that is
    /// the code path they run through.
    #[cfg_attr(
        target_os = "none",
        allow(
            dead_code,
            reason = "the host pair tests drive it; the machine path is write_slave_backpressure"
        )
    )]
    fn write_slave(&self, bytes: &[u8]) -> usize {
        // The master's own write is its write side's arrival, whether or not it
        // was already writable - measured, `master write 'a' -> mOUT=1` on a
        // queue that had room all along (the y.c probe), where the
        // same shape on a pipe answers `n=0` (`p.c`). Bumped once the bytes
        // have landed: a write refused by a full queue did not arrive.
        let n = self.slave.write_input(bytes);
        if n > 0 {
            self.slave
                .arrivals()
                .from_master
                .fetch_add(1, Ordering::Relaxed);
        }
        n
    }

    /// Push a master's write into the slave's input, parking the writer when the
    /// terminal's input queue is full until a read takes enough for the rest.
    ///
    /// The task-context path, and the one that holds the input to
    /// [`INPUT_MAX`](crate::vfs::tty::INPUT_MAX): it is the bound that keeps a
    /// program from growing the kernel heap through a pty it never reads. The
    /// answer is the write's own in three shapes - everything accepted; a
    /// partial count when the wait ended early (`O_NONBLOCK`, or a signal with
    /// bytes already in); or the error that ended a wait that accepted nothing
    /// (`Again` for a full buffer under `O_NONBLOCK`, `Interrupted` for a
    /// signal).
    #[cfg(target_os = "none")]
    fn write_slave_backpressure(&self, bytes: &[u8], nonblocking: bool) -> VfsResult<usize> {
        let id = crate::sched::current();
        self.slave.subscribe_input_writer(id);
        let mut at = 0;
        while at < bytes.len() {
            at += self.slave.write_input(&bytes[at..]);
            if at == bytes.len() {
                break;
            }
            let ended = if nonblocking {
                None
            } else {
                match crate::sched::block_until_interruptible(|| self.slave.input_room()) {
                    crate::sched::WaitEnd::Interrupted => Some(VfsError::Interrupted),
                    crate::sched::WaitEnd::Condition | crate::sched::WaitEnd::Deadline => None,
                }
            };
            if let Some(error) = ended {
                self.slave.unsubscribe_input_writer(id);
                return if at > 0 { Ok(at) } else { Err(error) };
            }
            if nonblocking {
                self.slave.unsubscribe_input_writer(id);
                return if at > 0 { Ok(at) } else { Err(VfsError::Again) };
            }
        }
        self.slave.unsubscribe_input_writer(id);
        if at > 0 {
            self.slave
                .arrivals()
                .from_master
                .fetch_add(1, Ordering::Relaxed);
        }
        Ok(at)
    }

    /// The master's blocking read. The console multiplexer is the reader in
    /// practice: it parks here until the slave prints, then carries the bytes
    /// to the serial wire. The reader joins the wake list for the length of
    /// the read, the way [`Tty::read`] does on the slave side - and like that
    /// read, it ends with `EINTR` when a catchable signal arrives, because a
    /// terminal program that owns this end has the same timeouts aimed at it as
    /// the program on the slave end does. The master has no `VMIN`/`VTIME`
    /// clock: a master read is raw, and the queue either has a frame or does
    /// not.
    ///
    /// A master description that set `O_NONBLOCK` - which is how a supervisor
    /// with an event loop drives its pair, the same shape the slave side is
    /// opened in - takes whatever is queued and answers `EAGAIN` rather than
    /// parking. The look comes *before* the park for that reason, and it is
    /// also the safer order for the blocking case: the park re-tests the
    /// condition under the scheduler's lock, so a byte pushed between the look
    /// and the sleep has someone waiting on it either way.
    #[cfg(target_os = "none")]
    fn read_master(&self, buf: &mut [u8]) -> VfsResult<usize> {
        let id = crate::sched::current();
        self.subscribe_master(id);
        let got = loop {
            if let Some(bytes) = self.take_master(buf.len()) {
                let n = bytes.len().min(buf.len());
                buf[..n].copy_from_slice(&bytes[..n]);
                break Ok(n);
            }
            if self.master_nonblocking() {
                break Err(VfsError::Again);
            }
            match crate::sched::block_until_interruptible(|| self.master_ready()) {
                crate::sched::WaitEnd::Interrupted => break Err(VfsError::Interrupted),
                // Woken by output, or by anything else that ends a sleep: the
                // look above is what decides, and a lost race costs one pass.
                crate::sched::WaitEnd::Condition | crate::sched::WaitEnd::Deadline => {}
            }
            // Another reader won the race; there may be more coming.
        };
        self.unsubscribe_master(id);
        got
    }
}

/// The pair registry: every live pair, by number.
///
/// The entry is a **weak** handle. A pair lives exactly as long as one of its
/// own descriptors does - `posix_openpt`'s master or the `/dev/pts/N` slave -
/// and a closed pair must leave the registry, or a program that opens and
/// closes `/dev/ptmx` in a loop fills the machine with dead terminals (each
/// carrying its 64 KiB output queue and the line discipline's input buffer).
/// Linux's `/proc/sys/kernel/pty/nr` counts live pairs and falls again when the
/// last one closes; pruning on every read makes the same true here.
///
/// The virtual consoles are the exception: their pairs are the machine's for
/// its life, held in `vcs`, because a getty respawned on `/dev/ttyN` has to
/// find the terminal it left rather than a fresh one with the default termios
/// and an empty screen.
struct Registry {
    pairs: BTreeMap<u32, Weak<Pty>>,
    vcs: Vec<Arc<Pty>>,
}

impl Registry {
    const fn new() -> Registry {
        Registry {
            pairs: BTreeMap::new(),
            vcs: Vec::new(),
        }
    }

    /// Retire every entry whose pair has no descriptor left. Cheap because a
    /// dead pair is one weak upgrade and the map holds only open terminals.
    fn prune(&mut self) {
        self.pairs.retain(|_, pty| pty.strong_count() > 0);
    }

    fn get(&mut self, number: u32) -> Option<Arc<Pty>> {
        self.prune();
        self.pairs.get(&number)?.upgrade()
    }

    fn all(&mut self) -> Vec<Arc<Pty>> {
        self.prune();
        self.pairs.values().filter_map(Weak::upgrade).collect()
    }
}

static REGISTRY: RefLock<Registry> = RefLock::new(Registry::new());

/// The numbers a devpts mount publishes for the pairs minted after it.
///
/// One set for the machine, not one per mount: this kernel has a single
/// `/dev/ptmx` and one pair registry, so a mount's options are the defaults
/// `posix_openpt` uses from then on. A pair's numbers are fixed when it is
/// minted - a later mount does not repaint the pairs that already exist.
///
/// Linux 7.2.11 measured 2026-10-28 gives each devpts *mount* its own
/// instance (two mounts publishing `0600` and `0640` in one namespace, each
/// mount's own `ptmx` handing out its own numbers). It can do that because
/// `/dev/pts/ptmx` exists per instance and a caller opens the one under the
/// mount it means; this kernel's one `/dev/ptmx` has no mount to ask, so the
/// honest shape is machine-wide minting defaults, named as the divergence in
/// `docs/notes/03-filesystem.md` §3.8.
#[derive(Clone, Copy)]
pub(crate) struct DevPtsOptions {
    pub mode: u32,
    /// The owner the mount names, or `None` for "the process that mints it".
    pub uid: Option<u32>,
    pub gid: u32,
}

impl DevPtsOptions {
    /// Measured on Linux 7.2.11 with no options
    /// (the probe.py probe): a slave is born `0600`, owned
    /// by the minting euid, group 0. The `0620 root:tty` an init script's
    /// `/etc/fstab` names is the *mount's* `mode=`/`gid=`, not the default.
    pub(crate) const DEFAULT: DevPtsOptions = DevPtsOptions {
        mode: 0o600,
        uid: None,
        gid: 0,
    };
}

static DEVPTS_OPTIONS: RefLock<DevPtsOptions> = RefLock::new(DevPtsOptions::DEFAULT);

/// Apply a devpts mount's options as the machine's minting defaults.
pub(crate) fn set_devpts_options(options: DevPtsOptions) {
    crate::sync::irq::with(|cs| *DEVPTS_OPTIONS.borrow(cs).borrow_mut() = options);
}

/// The numbers the next dynamic pair is born with.
pub(crate) fn devpts_options() -> DevPtsOptions {
    crate::sync::irq::with(|cs| *DEVPTS_OPTIONS.borrow(cs).borrow())
}

/// The uid a pair is born with when its devpts mount named none: the id the
/// minting process creates files as, which is what Linux measured
/// (the probe3.py probe: a uid-1 creator's slave is
/// `uid=1`, and its own gid is ignored because the mount's `gid=` wins). This
/// is the filesystem uid the VFS already judges the process's writes by - the
/// same id every other node it creates is stamped with - rather than a second
/// notion of "who is calling" kept for ptys alone.
fn minting_uid() -> u32 {
    crate::sched::current_fs_owner().0
}

/// Mint the virtual consoles. Called once, from `tty::init`, before `/dev` is
/// built - the `ttyN` names have to have pairs behind them by the time a
/// getty looks.
pub fn init() {
    for number in 1..=VC_COUNT {
        // devtmpfs births `/dev/tty1`..`/dev/ttyN` `0600 root:root` (measured
        // on Linux 7.2.11 with no udev running; the rules then hand them to
        // group `tty` as `0620`), so the slave each one is behind is born the
        // same way.
        allocate(number, (4, number), super::devfs::BIRTH_RESTRICTED);
    }
}

/// Allocate the pair numbered `number`, or answer the one that exists.
/// Virtual consoles call this once each at boot; nothing else uses explicit
/// numbers. `slave_mode` is the birth mode of the `/dev` node the slave end
/// backs - the caller names it for the same reason [`Pty::new`] takes it.
pub(crate) fn allocate(number: u32, slave_dev_id: (u32, u32), slave_mode: u32) -> Arc<Pty> {
    crate::sync::irq::with(|cs| {
        let mut reg = REGISTRY.borrow(cs).borrow_mut();
        if let Some(pty) = reg.get(number) {
            return pty;
        }
        let pty = Pty::new(
            number,
            slave_dev_id,
            slave_mode,
            NodePerms::new(slave_mode, 0, 0),
        );
        if number <= VC_COUNT {
            reg.vcs.push(pty.clone());
        }
        reg.pairs.insert(number, Arc::downgrade(&pty));
        pty
    })
}

/// The virtual console `/dev/tty<n>` is the slave of, 1-based.
pub fn vc(index: u32) -> Arc<Pty> {
    allocate(index, (4, index), super::devfs::BIRTH_RESTRICTED)
}

/// Mint a fresh pair for a `/dev/ptmx` open. `ENOSPC` past the pool's end -
/// the same error Linux answers, and the one `posix_openpt` is specified to
/// hand back rather than a panic or a wraparound onto a live pair.
pub fn allocate_dynamic() -> VfsResult<Arc<Pty>> {
    // The numbers every pair minted from here is born with: the devpts mount
    // published them (`mode=`, `uid=`, `gid=`), and the owner is the minting
    // process's euid when the mount named none. Both are measured, not
    // invented (the probe3.py/probe4.py probes, Linux 7.2.11).
    let options = devpts_options();
    let uid = options.uid.unwrap_or_else(minting_uid);
    crate::sync::irq::with(|cs| {
        let mut reg = REGISTRY.borrow(cs).borrow_mut();
        reg.prune();
        // The lowest free number, the way Linux's pty ida recycles one. A
        // monotonic counter would exhaust the pool after `MAX` opens even
        // though every pair had been closed - the pool's numbers are live
        // names, not a sequence to spend once.
        let Some(number) = (VC_COUNT + 1..=MAX).find(|n| !reg.pairs.contains_key(n)) else {
            return Err(VfsError::NoSpace);
        };
        let perm = NodePerms::new(options.mode, uid, options.gid);
        let pty = Pty::new(number, (PTS_MAJOR, number), options.mode, perm);
        reg.pairs.insert(number, Arc::downgrade(&pty));
        Ok(pty)
    })
}

/// The pair by number, if it lives.
pub fn lookup(number: u32) -> Option<Arc<Pty>> {
    crate::sync::irq::with(|cs| REGISTRY.borrow(cs).borrow_mut().get(number))
}

/// Every live pair, in number order. The console multiplexer subscribes to
/// each new one, and `/dev/pts` lists the dynamic ones.
pub fn pairs() -> alloc::vec::Vec<Arc<Pty>> {
    crate::sync::irq::with(|cs| REGISTRY.borrow(cs).borrow_mut().all())
}

/// How many pairs are open, for `/proc/sys/kernel/pty/nr`.
pub fn open_count() -> usize {
    pairs().len()
}

/// A slave's printed bytes on their way to the master, from a *task*: the
/// buffer is bounded at [`TO_MASTER_MAX`] and a full one is waited on, so the
/// caller gets the write's own answer back - a partial count, `EAGAIN` or
/// `EINTR` (see [`Pty::push_master_backpressure`]).
///
/// The context is a parameter now, because the thing this used to ask,
/// `crate::hal::interrupts_enabled()`, is false in an interrupt handler *and*
/// inside every syscall - `MSR_FMASK` masks `IF` on `syscall` entry - so a
/// userland write never parked and never met the bound at all, while a kernel
/// task's did. `t-wait-eintr` measured it: a 96 KiB write to a slave whose
/// master nobody read returned 96 KiB and grew the buffer past its 64 KiB cap.
/// Only the call site knows whether it may sleep, so only the call site can
/// say.
pub fn master_input(number: u32, bytes: &[u8], nonblocking: bool) -> VfsResult<usize> {
    let Some(pty) = lookup(number) else {
        // The pair is gone: the bytes go nowhere, and pretending otherwise
        // would be a write that reports success into a closed terminal. Linux
        // answers `EIO` once a pty's master is gone, which is this.
        return Err(VfsError::Corrupt);
    };
    #[cfg(target_os = "none")]
    {
        pty.push_master_backpressure(bytes, nonblocking)
    }
    // The host has no scheduler to park in; the pair tests drive `Pty`'s own
    // methods and read the bytes back out of the queue. Nothing can fill
    // there, so `O_NONBLOCK` has nothing to answer.
    #[cfg(not(target_os = "none"))]
    {
        let _ = nonblocking;
        pty.push_master(bytes);
        pty.wake_master_waiters();
        Ok(bytes.len())
    }
}

/// The same push from an **interrupt context** - the echo of a byte that has
/// just arrived, running in the handler that carried it - where nothing may
/// park: the bytes go straight onto the wire and the bound is not consulted,
/// because the alternative is sleeping inside an interrupt.
pub fn master_input_interrupt(number: u32, bytes: &[u8]) -> usize {
    let Some(pty) = lookup(number) else {
        return bytes.len();
    };
    pty.push_master(bytes);
    pty.wake_master_waiters();
    bytes.len()
}

/// The `/dev/ptmx` node: one name, no fixed device. Opening it mints a pair
/// and hands back the master, which is the whole of what this inode does -
/// reading or writing *it* would be a caller that never opened the master,
/// and Linux answers that the same way: no read, no write, just the open.
pub struct Ptmx;

/// `/dev/ptmx` is one shared inode, and its mode is one shared record:
/// `chmod` on the name sticks for every later open, the way Linux's single
/// misc node behaves (see `devfs::NodePerms`).
static PTMX_PERMS: super::devfs::NodePerms =
    super::devfs::NodePerms::new(super::devfs::BIRTH_TTYAUX, 0, 0);

impl Inode for Ptmx {
    fn keeps_modes(&self) -> bool {
        PTMX_PERMS.keeps()
    }

    fn mode(&self) -> u32 {
        PTMX_PERMS.mode()
    }

    fn set_mode(&self, mode: u32) {
        PTMX_PERMS.set_mode(mode);
    }

    fn owner(&self) -> (u32, u32) {
        PTMX_PERMS.owner()
    }

    fn set_owner(&self, uid: u32, gid: u32) {
        PTMX_PERMS.set_owner(uid, gid);
    }

    fn atime(&self) -> u64 {
        PTMX_PERMS.atime()
    }

    fn mtime(&self) -> u64 {
        PTMX_PERMS.mtime()
    }

    fn set_times(&self, atime: u64, mtime: u64) -> VfsResult<()> {
        PTMX_PERMS.set_times(atime, mtime);
        Ok(())
    }

    /// The pty multiplexer has no position either: `lseek` is `ESPIPE`.
    fn seekable(&self) -> bool {
        false
    }

    fn metadata(&self) -> Metadata {
        Metadata {
            ino: 0,
            kind: NodeKind::CharDev,
            size: 0,
        }
    }

    fn rdev(&self) -> Option<(u32, u32)> {
        Some(PTMX_DEV_ID)
    }

    fn open_replacement(&self, _flags: usize) -> VfsResult<Option<Arc<dyn Inode>>> {
        let pty = allocate_dynamic()?;
        Ok(Some(Arc::new(PtyMaster { pty })))
    }
}

/// A pair's master: a byte channel, not a terminal. What is written here is
/// typed at the slave; what the slave prints is read here. `isatty` on it is
/// false, which is the difference between the two ends that the man pages
/// keep coming back to.
pub struct PtyMaster {
    pub(crate) pty: Arc<Pty>,
}

impl Inode for PtyMaster {
    /// A pty is a terminal: no position, so `lseek` is `ESPIPE`.
    fn seekable(&self) -> bool {
        false
    }

    fn metadata(&self) -> Metadata {
        Metadata {
            ino: 0,
            kind: NodeKind::CharDev,
            size: 0,
        }
    }

    fn as_pty(&self) -> Option<&Pty> {
        Some(&self.pty)
    }

    /// `FIONREAD` on a pty master reports what the slave has printed and this
    /// end has not read - measured on the host (`docs/notes/probes/probe_ttyinq.c`:
    /// three bytes written to the slave answer 3 here). Not the slave's input
    /// queue, which is what the master's `as_tty` face would otherwise lend it.
    fn fionread(&self) -> Option<VfsResult<usize>> {
        Some(Ok(self.pty.master_buffered()))
    }

    /// The master answers the terminal ioctls, as it does on Linux: a pty pair
    /// is *one* terminal with two ends, so its termios, its window size and
    /// its foreground process group belong to the pair rather than to an end.
    ///
    /// This is load-bearing for every program that drives a pty. A supervisor
    /// holds the master and nothing else - it has no other descriptor to ask -
    /// so it decides whether it can do job control at all by asking *this*
    /// end: `sudo` calls `isatty`/`TCGETS` on the master, and a master that
    /// says `ENOTTY` makes it skip the `tcsetpgrp` that would put the command
    /// it started in the foreground. The command's shell then finds itself in
    /// the background of its own terminal, stops itself, and waits forever for
    /// a parent that has already decided the terminal is not a terminal.
    fn as_tty(&self) -> Option<&Tty> {
        Some(self.pty.slave().as_ref())
    }

    fn rdev(&self) -> Option<(u32, u32)> {
        Some(self.pty.master_dev_id())
    }

    fn poll_ready(&self) -> Ready {
        Ready {
            read: self.pty.master_ready(),
            write: self.pty.slave().input_room(),
        }
    }

    /// The master's two counters, and they are *not* the slave's - the pair is
    /// one terminal but the two ends' write sides move for different reasons,
    /// which is the whole measured point (`docs/notes/` §3.44).
    ///
    /// * read: bytes entering `to_master` - the slave printing, or its echo.
    /// * write: this end's own `write`, and the slave reading what was typed
    ///   at it. Not "room appeared": a pty master is writable until the queue
    ///   fills, and the queue is `TO_MASTER_MAX` bytes deep, so a
    ///   full-to-not-full test would report almost nothing. Measured: `master
    ///   write 'a' -> mOUT=1`, `slave read all -> mOUT=1`, `slave write 'x' ->
    ///   mOUT=0` (the y.c probe).
    fn poll_arrivals(&self) -> Option<Arrivals> {
        let shared = self.pty.slave().arrivals();
        Some(Arrivals {
            read: shared.to_master.load(Ordering::Relaxed),
            write: shared.from_master.load(Ordering::Relaxed),
        })
    }

    fn poll_subscribe(&self, id: TaskId) {
        self.pty.subscribe_master(id);
    }

    fn poll_unsubscribe(&self, id: TaskId) {
        self.pty.unsubscribe_master(id);
    }

    fn read_at(&self, _offset: u64, buf: &mut [u8]) -> VfsResult<usize> {
        if buf.is_empty() {
            return Ok(0);
        }
        #[cfg(target_os = "none")]
        return self.pty.read_master(buf);
        // On the host there is no scheduler to park in; the tests drive the
        // pair through `Pty`'s own methods instead.
        #[cfg(not(target_os = "none"))]
        return Ok(self
            .pty
            .take_master(buf.len())
            .map(|bytes| {
                let n = bytes.len().min(buf.len());
                buf[..n].copy_from_slice(&bytes[..n]);
                n
            })
            .unwrap_or(0));
    }

    fn write_at(&self, _offset: u64, buf: &[u8]) -> VfsResult<usize> {
        #[cfg(target_os = "none")]
        return self
            .pty
            .write_slave_backpressure(buf, self.pty.master_nonblocking());
        #[cfg(not(target_os = "none"))]
        return Ok(self.pty.write_slave(buf));
    }
}

/// A dynamic pair's slave as `/dev/pts/N` serves it: the real terminal, with
/// a check in front of the open - a pair still locked by its creator refuses
/// its slave with `EIO`, which is the `grantpt`/`unlockpt` dance's whole
/// point. The virtual consoles are never locked after boot and are registered
/// as their bare [`Tty`]s, without this wrapper.
pub struct PtySlave {
    pty: Arc<Pty>,
}

impl PtySlave {
    pub fn new(pty: Arc<Pty>) -> Arc<PtySlave> {
        Arc::new(PtySlave { pty })
    }
}

impl Inode for PtySlave {
    /// A pty is a terminal: no position, so `lseek` is `ESPIPE`.
    fn seekable(&self) -> bool {
        false
    }

    fn metadata(&self) -> Metadata {
        let mut meta = self.pty.slave().metadata();
        meta.ino = self.pty.number() as u64;
        meta
    }

    fn as_tty(&self) -> Option<&Tty> {
        Some(self.pty.slave())
    }

    /// `FIONREAD` on a pty slave reports the slave terminal's input queue - the
    /// same answer its `as_tty` node gives, since the slave *is* a terminal.
    fn fionread(&self) -> Option<VfsResult<usize>> {
        Some(Ok(self.pty.slave().readable_bytes()))
    }

    fn rdev(&self) -> Option<(u32, u32)> {
        Some(self.pty.slave_dev_id())
    }

    /// The numbers this name advertises are the pair's: what the devpts mount
    /// published when the pair was minted, and whatever `chmod`/`chown` has
    /// written since. `login` hands a terminal to the user who logged in on it
    /// with exactly that `fchown`, so the write side has to land somewhere the
    /// next lookup will find - the pair, not this short-lived node.
    fn keeps_modes(&self) -> bool {
        self.pty.perm.keeps()
    }

    fn mode(&self) -> u32 {
        self.pty.perm.mode()
    }

    fn set_mode(&self, mode: u32) {
        self.pty.perm.set_mode(mode);
    }

    fn owner(&self) -> (u32, u32) {
        self.pty.perm.owner()
    }

    fn set_owner(&self, uid: u32, gid: u32) {
        self.pty.perm.set_owner(uid, gid);
    }

    fn open_replacement(&self, _flags: usize) -> VfsResult<Option<Arc<dyn Inode>>> {
        if self.pty.locked() {
            return Err(VfsError::Corrupt);
        }
        Ok(None)
    }

    fn poll_ready(&self) -> Ready {
        self.pty.slave().poll_ready()
    }

    /// The slave *is* the terminal, so its counters are the terminal's - the
    /// line discipline's read arrivals and the program's own writes.
    fn poll_arrivals(&self) -> Option<Arrivals> {
        self.pty.slave().poll_arrivals()
    }

    fn poll_subscribe(&self, id: TaskId) {
        self.pty.slave().poll_subscribe(id);
    }

    fn poll_unsubscribe(&self, id: TaskId) {
        self.pty.slave().poll_unsubscribe(id);
    }

    fn read_at(&self, offset: u64, buf: &mut [u8]) -> VfsResult<usize> {
        self.pty.slave().read_at(offset, buf)
    }

    fn write_at(&self, offset: u64, buf: &[u8]) -> VfsResult<usize> {
        self.pty.slave().write_at(offset, buf)
    }
}

#[cfg(all(test, not(target_os = "none")))]
mod tests {
    use alloc::sync::Arc;
    use alloc::vec::Vec;

    use super::{Ptmx, PtyMaster, PtySlave, allocate, lookup, pairs, vc};
    use crate::vfs::Inode;
    use crate::vfs::termios::{ONLCR, OPOST};

    fn drain_master(pty: &super::Pty) -> Vec<u8> {
        let mut out = Vec::new();
        while let Some(bytes) = pty.take_master(4096) {
            out.extend_from_slice(&bytes);
        }
        out
    }

    #[test]
    fn a_slave_line_arrives_whole_at_the_master() {
        let pty = allocate(900, (136, 900), 0o666);
        // A shell writes a line through its slave's write path; the master
        // reads back those bytes with the newline a *terminal* owes its reader:
        // `ONLCR` is on in the default termios, so the program's `LF` leaves as
        // `CR LF`. A bare `LF` would move the emulator's cursor down without
        // returning it, and every line after the first would start in the
        // column the last one ended in - the staircase weston-terminal showed.
        assert_eq!(pty.slave().write_at(0, b"echo hi\n").unwrap(), 8);
        assert_eq!(&drain_master(&pty), b"echo hi\r\n");

        // The other direction: bytes typed at the master are typed at the
        // slave's line discipline. What the master sees back is the *echo* -
        // the completed line itself is the slave's readers' to take, exactly
        // as it would be from a serial terminal.
        for &b in b"ls\r" {
            pty.slave().receive_byte(b);
        }
        assert_eq!(&drain_master(&pty), b"ls\r\n");
        let mut buf = [0u8; 8];
        let n = pty.slave().take_now(&mut buf).unwrap();
        // Input is a different road from output: the reader gets the line with
        // one newline, because the carriage return Enter sends was translated
        // *in* (`ICRNL`) and never became a character of its own.
        assert_eq!(&buf[..n], b"ls\n");
    }

    #[test]
    fn a_program_may_turn_the_newline_translation_off() {
        let pty = allocate(904, (136, 904), 0o666);
        // A full-screen program puts its terminal in raw mode and draws every
        // cell itself: it must get out exactly what it wrote, cursor control
        // included, with nothing rewritten behind its back.
        let mut tio = pty.slave().termios();
        tio.oflag &= !(OPOST | ONLCR);
        pty.slave().set_termios(tio);
        assert_eq!(pty.slave().write_at(0, b"line\n").unwrap(), 5);
        assert_eq!(&drain_master(&pty), b"line\n");
    }

    #[test]
    fn a_read_takes_what_there_is_and_reports_readiness() {
        let pty = allocate(901, (136, 901), 0o666);
        assert!(!pty.master_ready(), "nothing printed yet");
        pty.slave().write_at(0, b"abc").unwrap();
        assert!(pty.master_ready());
        assert_eq!(pty.take_master(2).unwrap(), b"ab".to_vec());
        assert!(pty.master_ready(), "one byte left");
        assert_eq!(pty.take_master(8).unwrap(), b"c".to_vec());
        assert!(!pty.master_ready());
        assert_eq!(pty.take_master(8), None);
    }

    #[test]
    fn the_lock_refuses_the_slave_until_it_is_cleared() {
        let pty = allocate(902, (136, 902), 0o666);
        let slave = PtySlave::new(pty.clone());
        // Locked as minted: `grantpt`'s job is to clear this.
        assert!(pty.locked());
        assert_eq!(
            slave.open_replacement(0).err(),
            Some(crate::vfs::VfsError::Corrupt)
        );
        pty.set_locked(false);
        assert!(slave.open_replacement(0).unwrap().is_none());
    }

    #[test]
    fn opening_ptmx_mints_a_fresh_pair_each_time() {
        // Two opens held at once cannot share a pair. The *global* count is
        // not the fixture: a reclaiming registry moves it in both directions,
        // and these tests run beside each other, so the property is the two
        // distinct numbers - not a delta.
        let a = Ptmx.open_replacement(0).unwrap().unwrap();
        let b = Ptmx.open_replacement(0).unwrap().unwrap();

        let (a, b) = (a.as_pty().unwrap().number(), b.as_pty().unwrap().number());
        assert!(a != b, "two opens cannot share a pair");

        // The slaves the numbers name are findable, for `/dev/pts`.
        assert!(lookup(a).is_some() && lookup(b).is_some());
        assert!(pairs().iter().any(|p| p.number() == a));
    }

    #[test]
    fn a_closed_pair_leaves_the_registry() {
        let pty = allocate(905, (136, 905), 0o666);
        assert!(lookup(905).is_some(), "a live pair is listed");
        // The last descriptor is the pair's whole life: the registry holds
        // only a weak handle, so this drop retires the entry. A strong map
        // here would keep the terminal - and its 64 KiB output queue - for
        // the rest of the boot, which is what `/proc/sys/kernel/pty/nr`
        // would show growing on every open/close round.
        drop(pty);
        assert!(
            lookup(905).is_none(),
            "a pair whose last owner closed is not live"
        );
        assert!(!pairs().iter().any(|p| p.number() == 905));
    }

    #[test]
    fn a_virtual_console_outlives_its_opener() {
        let first = vc(1);
        let address = Arc::as_ptr(&first);
        drop(first);
        let again = vc(1);
        assert!(
            core::ptr::eq(address, Arc::as_ptr(&again)),
            "a virtual console's terminal is the machine's, not its opener's"
        );
    }

    #[test]
    fn the_master_is_a_terminal_too_and_carries_the_pair() {
        let pty = allocate(903, (136, 903), 0o666);
        let master = PtyMaster { pty: pty.clone() };
        // Both ends are the terminal: a supervisor holds only the master, so
        // `isatty` on it is how it decides whether it can do job control. It
        // still reports its own `st_rdev`, which is what `ttyname` tells the
        // ends apart by.
        let as_tty = master.as_tty().expect("isatty(master) is true");
        assert!(
            core::ptr::eq(as_tty, pty.slave().as_ref()),
            "one terminal, two ends"
        );
        assert_eq!(master.as_pty().map(|p| p.number()), Some(903));
        assert_eq!(master.rdev(), Some((5, 2)));
    }
}
