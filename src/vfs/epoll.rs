//! `epoll(7)`: the interest-list I/O multiplexer.
//!
//! A poll(2) caller names every descriptor on every call; an epoll caller
//! names them once, with `epoll_ctl`, and every later `epoll_wait` reports
//! only what changed. That split is the whole of the interface, and it is
//! why musl's default multiplexer is epoll: a server with a thousand
//! descriptors pays for the thousand once, not per wakeup.
//!
//! The instance is an anonymous inode holding one *interest list* - one
//! entry per `epoll_ctl` ADD, each remembering the descriptor, the caller's
//! `data` word, and the events asked for. Readiness is not cached: a wait
//! asks each watched node what it can do right now, through the same
//! `poll_ready` poll(2) consults, so the arrival that ends a wait is the
//! same arrival a blocking read would have seen. An entry whose descriptor
//! the caller has since closed is dropped on the next look - Linux removes
//! one at close, and without a close hook in the descriptor table the next
//! look is the earliest place the fact can be acted on.
//!
//! The interest list is keyed the way Linux keys it: by the descriptor
//! *and* the open file description it named at ADD time. `dup2` a new file
//! onto the number and ADD again, and the second registration is a second
//! entry - which is also the answer Linux gives.
//!
//! Edge-triggered (`EPOLLET`) and one-shot (`EPOLLONESHOT`) entries are
//! honest here, with one documented limit: the kernel observes a watched
//! node when a wait scans it, not at the instant data arrives, so an edge
//! that arrives and leaves entirely *between* two scans is invisible - to
//! this epoll and to any poll(2) caller alike. An edge that is still there
//! at scan time is reported, and reported only once, exactly as the man
//! page words it.
//!
//! The whole module compiles on the host: the interest list is plain data
//! over the descriptor table, and every rule above is pinned there by tests
//! that drive a real `FdTable` over a real pipe.

use alloc::sync::Arc;
use alloc::vec::Vec;
use core::sync::atomic::{AtomicUsize, Ordering};

use crate::sync::spin::RefLock;

use super::file::{FdTable, File, RawFd};
use super::{Arrivals, Ino, Inode, Metadata, NodeKind, Ready, VfsError, VfsResult};

// ---------------------------------------------------------------------------
// The ABI: event bits, operations, and the machine's epoll_event layout
// ---------------------------------------------------------------------------

/// EPOLLIN: a read would not block - data is waiting, or the end of the
/// stream has arrived and a read answers 0.
pub const EPOLLIN: u32 = 0x001;
/// EPOLLPRI: exceptional (out-of-band) data. Nothing here generates any, so
/// an entry asking only for this never fires - the honest answer for a
/// condition no driver produces.
pub const EPOLLPRI: u32 = 0x002;
/// EPOLLOUT: a write would not block.
pub const EPOLLOUT: u32 = 0x004;
/// EPOLLERR: an error condition on the descriptor - on a pipe, its reading
/// side is gone. Reported whether or not the caller asked for it, which is
/// [`crate::vfs::Inode::poll_err`]'s contract.
pub const EPOLLERR: u32 = 0x008;
/// EPOLLHUP: a hang-up on the descriptor - on a pipe, its writing side is
/// gone. Reported whether or not the caller asked for it, like `EPOLLERR`,
/// and udev's `spawn_wait` is the waiter that made the distinction between
/// this and `EPOLLIN` matter: it ends on this bit alone.
pub const EPOLLHUP: u32 = 0x010;
pub const EPOLLRDNORM: u32 = 0x040;
pub const EPOLLRDBAND: u32 = 0x080;
pub const EPOLLWRNORM: u32 = 0x100;
pub const EPOLLWRBAND: u32 = 0x200;
pub const EPOLLMSG: u32 = 0x400;
/// EPOLLRDHUP: the peer shut down its writing half. A stream node here
/// cannot say so - the read end's answer is "readable", and the 0 the read
/// returns is the news - so the bit is watched and never fires.
pub const EPOLLRDHUP: u32 = 0x2000;
pub const EPOLLEXCLUSIVE: u32 = 1 << 28;
pub const EPOLLWAKEUP: u32 = 1 << 29;
pub const EPOLLONESHOT: u32 = 1 << 30;
pub const EPOLLET: u32 = 1 << 31;

/// `epoll_ctl(2)`'s three operations.
pub const EPOLL_CTL_ADD: usize = 1;
pub const EPOLL_CTL_DEL: usize = 2;
pub const EPOLL_CTL_MOD: usize = 3;

/// One `struct epoll_event`, whose layout is **the machine's** rather than one
/// number: twelve bytes with `data` at byte 4 on x86_64, sixteen with `data` at
/// byte 8 on aarch64.
///
/// The split is historical and it is Linux's own: the struct is `packed` only on
/// x86_64 (`EPOLL_PACKED` in `uapi/linux/eventpoll.h` is
/// `__attribute__((packed))` under `#if defined(__x86_64__)` and nothing
/// anywhere else), so every other machine carries the u64 at its natural
/// alignment with four bytes of padding after the u32. Every libc mirrors that
/// guard - musl's `sys/epoll.h` has the same `#ifdef __x86_64__` - which makes a
/// kernel that writes the x86_64 offsets everywhere hand the caller garbage in
/// the one field it uses to tell its descriptors apart: `data` lands four bytes
/// before the caller reads it, so the caller's low half comes from the middle of
/// the kernel's `data` and its high half from the *next* record's `events` word.
/// The machine's `struct epoll_event` is a struct ABI fact, so the numbers come
/// from `hal` (§13.2) rather than a `cfg(target_arch)` here: 12 packed bytes with
/// `data` at 4 on x86_64, 16 with `data` at 8 on aarch64. Measured before the
/// split existed: on aarch64 udev's workers dereferenced `data.ptr` values whose
/// upper 32 bits were `EPOLLIN`, three forked siblings dying identically on the
/// first `epoll_wait` after their parent's fork. The host build has no machine
/// layer, and its own layout is x86_64's, which is the value it has always
/// tested against.
#[cfg(target_os = "none")]
pub const EPOLL_EVENT_SIZE: usize = crate::hal::EPOLL_EVENT_BYTES;
#[cfg(not(target_os = "none"))]
pub const EPOLL_EVENT_SIZE: usize = 12;
#[cfg(target_os = "none")]
pub const EPOLL_EVENT_DATA: usize = crate::hal::EPOLL_EVENT_DATA;
#[cfg(not(target_os = "none"))]
pub const EPOLL_EVENT_DATA: usize = 4;

/// The largest `maxevents` a wait accepts: `INT_MAX / sizeof(struct
/// epoll_event)`, because above it the caller's own record array overflows a
/// signed `int` of bytes. Measured at the boundary on Linux 7.2.11
/// (the m probe): 178 956 970 is served, 178 956 971 is `EINVAL`.
pub const MAX_EVENTS: usize = i32::MAX as usize / EPOLL_EVENT_SIZE;

/// How much room a wait's collect buffer needs, given the caller's
/// `maxevents` - or the errno the call owes when that number is not one Linux
/// would take.
///
/// Two different bounds meet here and they are not the same question. The
/// *caller's* `maxevents` is validated against [`MAX_EVENTS`]: above it the
/// call is `EINVAL`, whatever the buffer. The *kernel's* buffer is bounded by
/// what [`Epoll::collect`] can fill instead - at most [`MAX_WATCHES`] entries -
/// so a caller asking for a billion events does not get a billion-entry `Vec`
/// built on its say-so. Before this, `maxevents` sized the allocation directly:
/// a 1 GiB user buffer is a legal 89 478 485, which asked the global allocator
/// for 2.1 GB to report at most 1024 events (`docs/notes/` §10.12).
pub fn collect_capacity(maxevents: i64) -> Result<usize, isize> {
    if maxevents <= 0 {
        return Err(crate::err::EINVAL);
    }
    let asked = maxevents as usize;
    if asked > MAX_EVENTS {
        return Err(crate::err::EINVAL);
    }
    Ok(asked.min(MAX_WATCHES))
}

/// How many descriptors one interest list may hold. Linux bounds this with
/// `/proc/sys/fs/epoll/max_user_watches` and answers ENOSPC when it is hit;
/// a list that cannot grow without bound is the same promise here, made at
/// a size that outstrips the descriptor limit itself.
pub const MAX_WATCHES: usize = 1024;

/// The machine-wide watch ceiling - Linux's `fs.epoll.max_user_watches`,
/// whose default is derived from memory. Each interest list has its own
/// [`MAX_WATCHES`] entries, but many lists can watch the same descriptors; a
/// loop that creates epoll instances and registers a thousand descriptors in
/// each is what the machine-wide number bounds. One `Entry` holds an `Arc` and
/// six scalars, so 65 536 of them are a few megabytes - and a list past it is
/// refused `ENOSPC`, Linux's own answer at this knob.
pub const DEFAULT_MAX_USER_WATCHES: usize = 65_536;

/// The live count and its ceiling. A value rather than two loose statics so a
/// host test can drive a budget it owns beside the machine's one.
struct WatchBudget {
    active: AtomicUsize,
    max: AtomicUsize,
}

impl WatchBudget {
    const fn new(max: usize) -> WatchBudget {
        WatchBudget {
            active: AtomicUsize::new(0),
            max: AtomicUsize::new(max),
        }
    }

    fn try_acquire(&self) -> bool {
        let mut current = self.active.load(Ordering::Relaxed);
        loop {
            if current >= self.max() {
                return false;
            }
            match self.active.compare_exchange_weak(
                current,
                current + 1,
                Ordering::Relaxed,
                Ordering::Relaxed,
            ) {
                Ok(_) => return true,
                Err(now) => current = now,
            }
        }
    }

    fn release(&self, count: usize) {
        if count != 0 {
            self.active.fetch_sub(count, Ordering::Relaxed);
        }
    }

    fn count(&self) -> usize {
        self.active.load(Ordering::Relaxed)
    }

    fn max(&self) -> usize {
        self.max.load(Ordering::Relaxed)
    }

    fn set_max(&self, count: usize) {
        self.max.store(count, Ordering::Relaxed);
    }
}

static USER_WATCH_BUDGET: WatchBudget = WatchBudget::new(DEFAULT_MAX_USER_WATCHES);

/// The live watch count and its ceiling, for `/proc/sys/fs/epoll/max_user_watches`.
pub fn watch_count() -> usize {
    USER_WATCH_BUDGET.count()
}

pub fn max_user_watches() -> usize {
    USER_WATCH_BUDGET.max()
}

pub fn set_max_user_watches(count: usize) {
    USER_WATCH_BUDGET.set_max(count);
}

/// One new interest-list entry, or the refusal at the machine ceiling. The
/// count includes every instance's list because that is what the heap holds.
fn watch_acquire() -> bool {
    USER_WATCH_BUDGET.try_acquire()
}

fn watch_release(count: usize) {
    USER_WATCH_BUDGET.release(count);
}

/// How deeply epoll instances may nest - one instance watching another -
/// before `epoll_ctl` answers ELOOP. The man page's number.
const MAX_NESTING: usize = 5;

/// One entry of the interest list.
struct Entry {
    /// The descriptor number as the caller spelled it. The number and the
    /// description below identify the entry together, the way Linux's
    /// interest list keys them.
    fd: RawFd,
    /// The open file description the number named at ADD time. Holding it
    /// is what Linux does too: an entry outlives a `close` of its number
    /// only until the next look, and a `dup` of the number before then still
    /// finds the same description here.
    file: Arc<File>,
    /// The events asked for, input flags (`EPOLLET`, `EPOLLONESHOT`, ...)
    /// included.
    events: u32,
    /// The `data` word, handed back verbatim on every report.
    data: u64,
    /// What this entry last saw for `EPOLLET`: bit 0 the read condition,
    /// bit 1 the write condition. An edge is a bit that was clear and is
    /// now set; see [`Epoll::collect`] for when the record is taken.
    et_last: u8,
    /// The node's arrival counts at the last report, for a node that counts
    /// its arrivals ([`crate::vfs::Inode::poll_arrivals`]). An edge is a count
    /// that moved, which a scan of the level cannot see when the caller drained
    /// the node in between (`docs/notes/` §8.0.19, item 339).
    ///
    /// Two words because Linux's edge is per direction: a socket's send window
    /// opening moves the write side alone and must not report a read edge, and
    /// data arriving moves the read side alone and must not report a write edge
    /// (`docs/notes/` §3.44). [`Arrivals::UNSEEN`] until the first report, so a
    /// descriptor that is already ready when it is registered reports once.
    et_gen: Arrivals,
    /// `EPOLLONESHOT`: reported once, then dark until a MOD re-arms it. The
    /// man page's words - "the user must call epoll_ctl() with
    /// EPOLL_CTL_MOD to rearm" - are what makes this a flag the *entry*
    /// keeps rather than one the wait consults.
    dead: bool,
}

/// One report a wait hands back: the events that occurred, and the caller's
/// `data` word for the descriptor they occurred on.
pub struct Reported {
    pub events: u32,
    pub data: u64,
}

/// One epoll instance: an anonymous inode whose whole body is the interest
/// list. The description the descriptor table names is an `Arc<File>` over
/// this, so a `dup` of the epfd is the same instance and a `fork` hands the
/// child the same one - which is Linux's answer to both.
pub struct Epoll {
    ino: Ino,
    state: RefLock<Vec<Entry>>,
    /// The tasks parked in a wait on this instance right now.
    ///
    /// Linux's epoll wakes its waiters when a descriptor **joins** the
    /// interest list as well as when one already watched becomes ready: an
    /// `EPOLL_CTL_ADD` from another thread joins every parked wait to the
    /// new descriptor at once, and if that descriptor can be served
    /// immediately the park ends there rather than at its timeout. Without
    /// the list, a wait that began before the `ADD` never hears about the
    /// descriptor at all - measured as `rustup`'s download stalling for its
    /// whole timeout with the socket connected the entire time
    /// (`docs/notes/` §8.0.19, `t-connect-ready`).
    waiters: RefLock<Vec<crate::sched::policy::TaskId>>,
}

impl Drop for Epoll {
    /// The interest list dies with its last description, and its entries stop
    /// counting against `max_user_watches` there. An entry a `DEL` or a dead
    /// descriptor already removed is not in the list any more, so this counts
    /// exactly the live ones.
    fn drop(&mut self) {
        let entries = crate::sync::irq::with(|cs| self.state.borrow(cs).borrow().len());
        watch_release(entries);
    }
}

impl Epoll {
    /// A fresh instance with an empty interest list.
    pub fn new(ino: Ino) -> Arc<Epoll> {
        Arc::new(Epoll {
            ino,
            state: RefLock::new(Vec::new()),
            waiters: RefLock::new(Vec::new()),
        })
    }

    /// `epoll_ctl(2)`'s ADD, MOD and DEL, with the man page's errors in
    /// Linux's order of refusal:
    ///
    /// * `EBADF` - the target descriptor is not open;
    /// * `EINVAL` - the operation is not one of the three, the target is
    ///   the epfd itself, `EPOLLEXCLUSIVE` is misused (on MOD, on an entry
    ///   that had it, on an epoll target, or beside an event it may not
    ///   accompany), or a MOD's target never registered;
    /// * `EPERM` - the target is a regular file or directory, which Linux
    ///   refuses to poll through epoll at all;
    /// * `EEXIST` / `ENOENT` - ADD of a registered pair, or MOD/DEL of an
    ///   unregistered one;
    /// * `ELOOP` - this ADD would nest epoll instances too deeply or into
    ///   a circle;
    /// * `ENOSPC` - the interest list is full.
    ///
    /// `caller` is the calling process's descriptor table: it is what
    /// turns a descriptor number into a description, and what tells a
    /// live entry from one whose number has since been closed.
    pub fn ctl(
        &self,
        caller: &FdTable,
        epfd: RawFd,
        op: usize,
        fd: RawFd,
        events: u32,
        data: u64,
    ) -> Result<(), isize> {
        use crate::err;
        // The node a `DEL` takes off the list, captured inside the critical
        // section and acted on after it: the departing task's registration
        // lives on the *node*, which the interest list no longer names once
        // the entry is gone.
        let mut departed: Option<Arc<dyn Inode>> = None;

        // Entries whose number no longer names their description come out
        // first, so every question below - EEXIST, ENOENT, EPERM - is asked
        // about a list that holds only what the caller still has open,
        // which is the list Linux keeps.
        let answer = crate::sync::irq::with(|cs| {
            let mut entries = self.state.borrow(cs).borrow_mut();
            let before = entries.len();
            entries.retain(|entry| alive(caller, entry));
            watch_release(before - entries.len());

            match op {
                EPOLL_CTL_ADD => {
                    if fd == epfd {
                        return Err(err::EINVAL);
                    }
                    let file = caller.clone_at(fd).map_err(|_| err::EBADF)?;
                    // Linux's refusal set: epoll does not watch what can
                    // never make a caller wait. A regular file is always
                    // ready and a directory is not a thing anyone polls,
                    // and pretending to watch them would hand a caller
                    // spurious wakeups in both directions.
                    //
                    // The *kind* alone cannot tell a pipe or a socket from
                    // a file - all three report `NodeKind::File` - so the
                    // ones who can wait are named before the refusal lands:
                    // a pipe can block a reader, a socketpair end is the
                    // same channel in socket clothes, and an IP socket is
                    // the whole reason epoll exists.
                    //
                    // The socketpair end is the one that got left out once,
                    // and it is not a corner: `dbus-daemon`'s reload pipe is
                    // a `socketpair`, so the bus refused to start at all -
                    // `epoll_ctl` answered `EPERM` on a descriptor Linux
                    // watches without a second thought, and the daemon read
                    // that as its own internal error and exited.
                    let epollable = match file.metadata().kind {
                        NodeKind::File => {
                            file.inode().as_pipe().is_some()
                                || file.inode().as_duplex().is_some()
                                || file.inode().socket_handle() != 0
                                // A POSIX message queue reports `S_IFREG`
                                // (that is what Linux's mqueue filesystem
                                // says), and it is exactly as watchable as a
                                // pipe: `POLLIN` when a message is there and
                                // `POLLOUT` when there is room. Measured on a
                                // current host, `epoll_wait` reports a full
                                // queue's `EPOLLIN`; refusing it would be the
                                // same mistake the socketpair end was.
                                || file.inode().as_mqueue().is_some()
                        }
                        NodeKind::Dir => false,
                        _ => true,
                    };
                    if !epollable {
                        return Err(err::EPERM);
                    }
                    if events & EPOLLEXCLUSIVE != 0 {
                        // The one flag with a restricted vocabulary: the
                        // man page allows EPOLLIN, EPOLLOUT, EPOLLWAKEUP
                        // and EPOLLET beside it - EPOLLERR and EPOLLHUP
                        // ride along for free, as always - and refuses
                        // everything else.
                        const EXCLUSIVE_OK: u32 = EPOLLEXCLUSIVE
                            | EPOLLIN
                            | EPOLLOUT
                            | EPOLLWAKEUP
                            | EPOLLET
                            | EPOLLERR
                            | EPOLLHUP;
                        if events & !EXCLUSIVE_OK != 0 {
                            return Err(err::EINVAL);
                        }
                        // And it is an ADD-only flag that may not aim at
                        // an epoll instance - a herd is what it exists to
                        // prevent, and an epoll target would feed one.
                        if file.inode().as_epoll().is_some() {
                            return Err(err::EINVAL);
                        }
                    }
                    // The same pair may not register twice; a *number* that
                    // was registered, closed and reused may - it names a
                    // different description now, which is a different entry.
                    if entries
                        .iter()
                        .any(|entry| entry.fd == fd && Arc::ptr_eq(&entry.file, &file))
                    {
                        return Err(err::EEXIST);
                    }
                    if entries.len() >= MAX_WATCHES {
                        return Err(err::ENOSPC);
                    }
                    // Watching an epoll instance has to stay acyclic and
                    // shallow: a wait on this one walks what the target
                    // watches, and a circle would walk for ever.
                    if let Some(target) = file.inode().as_epoll() {
                        nesting_check(self, target)?;
                    }
                    entries.try_reserve(1).map_err(|_| err::ENOMEM)?;
                    if !watch_acquire() {
                        return Err(err::ENOSPC);
                    }
                    entries.push(Entry {
                        fd,
                        file,
                        events,
                        data,
                        // The edge detector starts dark, so a descriptor
                        // that is already ready when it is registered is
                        // reported once at the first wait that looks -
                        // which is epoll(7)'s answer to "is ADD of a ready
                        // fd an event?".
                        et_last: 0,
                        et_gen: Arrivals::UNSEEN,
                        dead: false,
                    });
                    Ok(())
                }
                EPOLL_CTL_MOD => {
                    if events & EPOLLEXCLUSIVE != 0 {
                        // ADD-only, on pain of EINVAL - the man page again.
                        return Err(err::EINVAL);
                    }
                    let entry = find_mut(&mut entries, fd).ok_or(err::ENOENT)?;
                    if entry.events & EPOLLEXCLUSIVE != 0 {
                        // An entry that was registered exclusive cannot be
                        // modified at all; the flag is a promise about who
                        // else is watching, and a MOD could break it.
                        return Err(err::EINVAL);
                    }
                    entry.events = events;
                    entry.data = data;
                    // MOD re-arms: a one-shot that has fired is live
                    // again, and the edge detector starts over.
                    entry.dead = false;
                    entry.et_last = 0;
                    entry.et_gen = Arrivals::UNSEEN;
                    Ok(())
                }
                EPOLL_CTL_DEL => {
                    let position = entries
                        .iter()
                        .position(|entry| entry.fd == fd)
                        .ok_or(err::ENOENT)?;
                    // Handed back so the caller can take the departing task
                    // off the node's wait list *after* the lock above is
                    // released - the node is gone from `entries` by then and
                    // there is no other way to name it.
                    let gone = entries.remove(position);
                    watch_release(1);
                    departed = Some(gone.file.inode());
                    Ok(())
                }
                _ => Err(err::EINVAL),
            }
        });
        // A descriptor that joins an instance somebody is already parked on
        // is that waiter's business now: it has to hear about it, on an
        // instance whose `ADD` arrived after the park began. Linux does this
        // in `ep_insert`: the watched file's wait queue takes the epoll's own
        // callback and an already-ready file wakes `ep->wq` at once. This is
        // the same rule in the shape this kernel keeps - the parked wait is
        // subscribed to the new descriptor, and an event that is true this
        // instant ends the park instead of waiting out its clock. It is what
        // made a `tokio` client's download stall for its whole timeout after
        // `epoll_ctl(ADD)` of a socket a thread was already waiting on
        // (`docs/notes/` §8.0.19).
        answer?;
        match op {
            EPOLL_CTL_ADD => self.join_parked_waiters(caller, fd),
            // A descriptor that *leaves* an instance somebody is parked on is
            // that waiter's business too, and this half was missing: the entry
            // came out of the interest list while the node's `waiters` kept the
            // task for ever, so a departed descriptor went on waking a task
            // that was no longer watching it. The symptom is not a hang but a
            // wake storm - the parked wait re-scans on every write to a node it
            // asked to forget - and it is the mirror of `ep_insert`'s rule:
            // Linux drops the epoll's callback off the file's wait queue in
            // `ep_remove`/`ep_unregister_pollwait`.
            //
            // Reconciled rather than merely unsubscribed, because one node can
            // be watched through two descriptors (two opens of one pty, say):
            // dropping the task from the node for one of them would deafen it
            // for the other. Unsubscribe-then-resubscribe rebuilds exactly the
            // set the surviving entries name, and both calls are idempotent.
            EPOLL_CTL_DEL => {
                if let Some(inode) = departed {
                    self.reconcile_parked_waiters(&inode);
                }
            }
            _ => {}
        }
        Ok(())
    }

    /// Tell the tasks already parked on this instance about a descriptor that
    /// has just joined it, and wake them when it is ready this instant.
    ///
    /// The `EPOLL_CTL_ADD` half of the wake rule, split out only because the
    /// lock discipline differs: the caller holds the instance's state and this
    /// takes the waiter list, then the descriptor table, in that order. It runs
    /// after the entry exists, so a `poll_ready_client` here sees the new
    /// descriptor through the same door a scan does.
    fn join_parked_waiters(&self, caller: &FdTable, fd: i32) {
        let waiters = crate::sync::irq::with(|cs| self.waiters.borrow(cs).borrow().clone());
        let Ok(file) = caller.clone_at(fd) else {
            return;
        };
        if waiters.is_empty() {
            return;
        }
        let ofd = file.ofd();
        let inode = file.inode();
        let ready = inode.poll_ready_client(ofd);
        let hot = ready.read || ready.write || inode.poll_hup() || inode.poll_err();
        for id in waiters {
            inode.poll_subscribe_client(ofd, id);
            if hot {
                wake_parked(id);
            }
        }
    }

    /// One scan of the interest list: report every entry whose descriptor
    /// can do something right now, filling `out` up to its capacity.
    ///
    /// The scan is also the bookkeeping pass, which is what makes the
    /// edge-triggered and one-shot answers honest:
    ///
    /// * an `EPOLLET` entry records what it saw - ready or not - so the
    ///   next scan reports a condition that *arrived* rather than one that
    ///   merely persisted. A report that could not be delivered because
    ///   `out` is full consumes nothing: the edge stays armed, and the next
    ///   wait hands it over, which is Linux's "undelivered events stay on
    ///   the ready list";
    /// * an `EPOLLONESHOT` entry goes dark once reported, until a MOD.
    ///
    /// Entries whose descriptor the caller has closed are dropped here, as
    /// Linux drops them at close.
    pub fn collect(&self, caller: &FdTable, out: &mut Vec<Reported>) {
        out.clear();
        crate::sync::irq::with(|cs| {
            let mut entries = self.state.borrow(cs).borrow_mut();
            let before = entries.len();
            entries.retain(|entry| alive(caller, entry));
            watch_release(before - entries.len());
            let capacity = out.capacity();
            for entry in entries.iter_mut() {
                // As the description that registered the interest, not as
                // whoever is calling: a node whose readiness is per-client
                // (an evdev node with a grab on it) has to answer about the
                // descriptor that is being waited on.
                let inode = entry.file.inode();
                let ready = inode.poll_ready_client(entry.file.ofd());
                let arrivals = inode.poll_arrivals();
                let bits = report(entry, ready, inode.poll_hup(), inode.poll_err(), arrivals);
                if bits != 0 && out.len() < capacity {
                    out.push(Reported {
                        events: bits,
                        data: entry.data,
                    });
                    if entry.events & EPOLLET != 0 {
                        match arrivals {
                            Some(counts) => entry.et_gen = counts,
                            None => entry.et_last = ready_bits(ready),
                        }
                    }
                    if entry.events & EPOLLONESHOT != 0 {
                        entry.dead = true;
                    }
                } else if entry.events & EPOLLET != 0 && bits == 0 && arrivals.is_none() {
                    // No edge *now*, but the condition may have dipped
                    // since the last scan and a dip is what re-arms the
                    // detector: record what is true this instant.
                    entry.et_last = ready_bits(ready);
                }
            }
        });
    }

    /// Rebuild the parked tasks' registrations from the interest list as it
    /// stands now - the `EPOLL_CTL_DEL` half of [`Self::join_parked_waiters`].
    ///
    /// Each parked task is dropped from every node and then re-registered on
    /// the entries that survived, which is the only shape that is right when
    /// one node is watched twice: a plain `poll_unsubscribe` would take the
    /// task off a node another entry still wants it on.
    fn reconcile_parked_waiters(&self, departed: &Arc<dyn Inode>) {
        crate::sync::irq::with(|cs| {
            let waiters = self.waiters.borrow(cs).borrow().clone();
            let entries = self.state.borrow(cs).borrow();
            for id in waiters {
                // The departed node is not in `entries` any more, so it is
                // named separately. Then every surviving entry puts the task
                // back, because one node can be watched through two
                // descriptors and the plain unsubscribe above would deafen it
                // for the other.
                departed.poll_unsubscribe(id);
                for entry in entries.iter() {
                    entry
                        .file
                        .inode()
                        .poll_subscribe_client(entry.file.ofd(), id);
                }
            }
        });
    }

    /// Register `id` with every watched node, so a wait sleeps the way
    /// `poll(2)`'s does: the arrival that ends it is the node's own wakeup
    /// call, not the next clock tick. The counterpart takes every
    /// registration back when the wait is over, whatever it answered.
    pub fn subscribe_waits(&self, id: crate::sched::policy::TaskId) {
        crate::sync::irq::with(|cs| {
            {
                let mut waiters = self.waiters.borrow(cs).borrow_mut();
                if !waiters.contains(&id) {
                    waiters.push(id);
                }
            }
            for entry in self.state.borrow(cs).borrow().iter() {
                entry
                    .file
                    .inode()
                    .poll_subscribe_client(entry.file.ofd(), id);
            }
        });
    }

    /// The counterpart of [`Self::subscribe_waits`]: a wait that ended -
    /// in events, in a timeout, in an interruption - no longer wants to
    /// hear from the nodes it was watching.
    pub fn unsubscribe_waits(&self, id: crate::sched::policy::TaskId) {
        crate::sync::irq::with(|cs| {
            self.waiters.borrow(cs).borrow_mut().retain(|w| *w != id);
            for entry in self.state.borrow(cs).borrow().iter() {
                entry.file.inode().poll_unsubscribe(id);
            }
        });
    }

    /// Whether any watched descriptor's readiness arrives with no wake behind
    /// it, so a park on this instance must re-ask once a tick - the floor
    /// `poll(2)` keeps under every timeout (see `Inode::ready_without_waker`).
    pub fn needs_tick(&self) -> bool {
        crate::sync::irq::with(|cs| {
            self.state
                .borrow(cs)
                .borrow()
                .iter()
                .any(|entry| entry.file.inode().ready_without_waker())
        })
    }

    /// Whether any watched descriptor could report right now - the answer
    /// `poll` on the epfd itself wants, and the answer a wait's first look
    /// gives before it sleeps.
    ///
    /// Deliberately *without* the caller's table: `poll_ready` may be asked
    /// by a process that did not build this list (a shared epfd across a
    /// fork), and the honest answer there is one that never depends on
    /// someone else's descriptors. A stale entry can only make this answer
    /// spuriously true, and a spurious wakeup is the one lie `poll(2)`
    /// permits itself.
    pub fn any_ready(&self) -> bool {
        crate::sync::irq::with(|cs| {
            self.state.borrow(cs).borrow().iter().any(|entry| {
                if entry.dead {
                    return false;
                }
                let inode = entry.file.inode();
                report(
                    entry,
                    inode.poll_ready_client(entry.file.ofd()),
                    inode.poll_hup(),
                    inode.poll_err(),
                    inode.poll_arrivals(),
                ) != 0
            })
        })
    }
}

/// Wake a task parked on this instance.
///
/// The scheduler's own `wake` exists only in the machine build; the host build
/// compiles this state machine to test its bookkeeping, where there is no task
/// to wake. The `EPOLL_CTL_ADD` join is still exercised there for the
/// subscription it makes, which is the part the state machine owns.
#[cfg(target_os = "none")]
fn wake_parked(id: crate::sched::policy::TaskId) {
    crate::sched::wake(id);
}

#[cfg(not(target_os = "none"))]
fn wake_parked(id: crate::sched::policy::TaskId) {
    let _ = id;
}

/// Whether `entry` is still the description its number names. A number
/// closed, or reused for something else, ends the entry - the fact Linux
/// acts on at close time, acted on here at the next look.
fn alive(caller: &FdTable, entry: &Entry) -> bool {
    caller
        .clone_at(entry.fd)
        .is_ok_and(|file| Arc::ptr_eq(&file, &entry.file))
}

/// The entry `fd` names, if the list holds one.
fn find_mut(entries: &mut [Entry], fd: RawFd) -> Option<&mut Entry> {
    entries.iter_mut().find(|entry| entry.fd == fd)
}

/// Pack a node's readiness into the two bits the edge detector keeps.
fn ready_bits(ready: Ready) -> u8 {
    (ready.read as u8) | (ready.write as u8) << 1
}

/// The events `entry` owes a wait that looks right now: the conditions the
/// caller asked for that hold, level-triggered unless the entry asked for
/// edges, and nothing at all for a one-shot that has already fired.
///
/// `hup` and `err` are the node's own answers to `poll_hup`/`poll_err`, and
/// they are *not* filtered through the caller's interest: Linux reports
/// `EPOLLHUP` and `EPOLLERR` to every waiter that registered the descriptor,
/// asked for or not. A wait that wants them must have them, because they are
/// often the only report there will ever be again - and one waiter reads only
/// them: udev's `spawn_wait` ends on `EPOLLHUP`, so a pipe whose writer has
/// exited has to say so in this word rather than by staying readable.
fn report(entry: &Entry, ready: Ready, hup: bool, err: bool, arrivals: Option<Arrivals>) -> u32 {
    if entry.dead {
        return 0;
    }
    // What the caller asked to hear about. EPOLLIN and EPOLLRDNORM are one
    // condition in two spellings, as are EPOLLOUT and EPOLLWRNORM, so either
    // spelling alone arms the report; which of them comes *back* is decided
    // below, from what this caller named.
    let wants_read = entry.events & (EPOLLIN | EPOLLRDNORM) != 0;
    let wants_write = entry.events & (EPOLLOUT | EPOLLWRNORM) != 0;

    let (read, write) = if entry.events & EPOLLET != 0 {
        // An edge is an **arrival**, not a condition that was absent at the
        // last scan and is present at this one: a caller that drains the node
        // between two scans never shows a scan the absent state, and a scan
        // comparison then suppresses the next arrival for ever (measured on a
        // TLS download, `docs/notes/` §8.0.19, item 339). A node that counts
        // its arrivals is therefore read through that count; one that does
        // not keeps the scan comparison it can afford.
        //
        // Each direction compares **its own** count. Linux's edge is per
        // direction and every part of that is measured (`docs/notes` §3.44):
        // a socket's peer draining its send window moves the write side only
        // and reports nothing for `EPOLLIN|EPOLLET` (the l.c probe),
        // and data arriving moves the read side only and reports nothing for
        // `EPOLLOUT|EPOLLET` (`g.c`).
        if let Some(counts) = arrivals {
            (
                wants_read && ready.read && counts.read != entry.et_gen.read,
                wants_write && ready.write && counts.write != entry.et_gen.write,
            )
        } else {
            (
                wants_read && ready.read && entry.et_last & 1 == 0,
                wants_write && ready.write && entry.et_last & 2 == 0,
            )
        }
    } else {
        (wants_read && ready.read, wants_write && ready.write)
    };

    // Which of the two spellings comes back is decided by what *this* caller
    // named, and the reason is measured. `weston-desktop-shell` registers its
    // timerfd for `EPOLLIN` alone and refuses to dispatch an event carrying
    // anything else:
    //
    //     unexpected timerfd events 41          (the value is hex: 0x41)
    //
    // A report that always set `EPOLLRDNORM` beside `EPOLLIN` therefore had
    // the shell's timer never fire and the desktop never come up - which is
    // also why the compositor's cursor buffers were still empty when the
    // kernel uploaded them. Linux answers `revents & interest` out of the
    // file's own poll mask, so a caller that asked for `EPOLLIN` gets
    // `EPOLLIN`, and one that asked for `EPOLLRDNORM` gets that bit; the two
    // are one condition in two spellings only in the sense that either arms
    // the report, never in the sense that both go out together.
    let mut bits = 0;
    if read {
        if entry.events & EPOLLIN != 0 {
            bits |= EPOLLIN;
        }
        if entry.events & EPOLLRDNORM != 0 {
            bits |= EPOLLRDNORM;
        }
    }
    if write {
        if entry.events & EPOLLOUT != 0 {
            bits |= EPOLLOUT;
        }
        if entry.events & EPOLLWRNORM != 0 {
            bits |= EPOLLWRNORM;
        }
    }
    // The two that are nobody's request to make, and are level conditions
    // rather than edges whatever the entry asked for: a hang-up is a fact
    // about the descriptor, not a transition in it.
    if hup {
        bits |= EPOLLHUP;
    }
    if err {
        bits |= EPOLLERR;
    }
    bits
}

/// One `tfd:` line of `/proc/<pid>/fdinfo/<epfd>`, rendered from the six facts
/// an interest-list entry holds.
///
/// The format is Linux's `ep_show_fdinfo`, and every width and radix in it was
/// measured on Linux 7.2.14 (the pertype.c probe, an epoll over two
/// pipe ends) rather than read off a man page:
///
/// ```text
/// tfd:       10 events:       1c data:               2a  pos:0 ino:57687 sdev:10
/// tfd:        9 events: 80000019 data:             aabb  pos:0 ino:57687 sdev:10
/// ```
///
/// Five details in those bytes are easy to get wrong, which is why this is a
/// function of its arguments - the rendering half - and the walk below only
/// answers where the numbers come from:
///
/// * `tfd` is the descriptor number the caller spelled at `epoll_ctl`, which is
///   the number a later `epoll_wait` reports back; it is **not** a number in the
///   asking process's table, and it is right-aligned in eight columns.
/// * `events` is the stored interest word verbatim - the input flags (`EPOLLET`,
///   `EPOLLONESHOT`, ...) included, because that is what Linux prints from
///   `epi->event.events` - in hex, right-aligned in eight.
/// * `data` is the caller's `u64` verbatim, in hex, right-aligned in sixteen.
/// * the gap between the `data` field and `pos:` is **two** spaces, not one:
///   Linux's `seq_printf` is two adjacent literals, one ending and the next
///   beginning with a space. A single space there is a difference no reader of
///   the file notices until a diff.
/// * `pos` is decimal where `ino` and `sdev` are hex - and the measured numbers
///   make a radix slip visible in the bytes: `ino:57687` is `0x57687` = 358023
///   decimal and `sdev:10` is `0x10` = 16 decimal.
fn tfd_line(
    fd: RawFd,
    events: u32,
    data: u64,
    pos: u64,
    ino: u64,
    sdev: u64,
) -> alloc::string::String {
    alloc::format!(
        "tfd: {fd:8} events: {events:8x} data: {data:16x}  pos:{pos} ino:{ino:x} sdev:{sdev:x}\n"
    )
}

/// `epoll_ctl(2)`'s ELOOP: would adding `target` under `self` make a
/// circle, or a chain of epoll instances deeper than the man page's five?
///
/// The walk follows interest lists, instance by instance, and stops on
/// either finding `self` - a circle, however it got there - or running out
/// of depth. It never borrows `self`'s list: the circle is discovered
/// *before* descending into the instance that closes it.
fn nesting_check(this: &Epoll, target: &Epoll) -> Result<(), isize> {
    fn walk(this: &Epoll, ep: &Epoll, depth: usize) -> Result<(), isize> {
        if core::ptr::eq(ep, this) {
            // The instance being registered is already among this one's
            // ancestors: a circle, not a nest.
            return Err(crate::err::ELOOP);
        }
        if depth == 0 {
            return Err(crate::err::ELOOP);
        }
        let nested = crate::sync::irq::with(|cs| {
            ep.state
                .borrow(cs)
                .borrow()
                .iter()
                .filter_map(|entry| {
                    entry.file.inode().as_epoll().map(|ep| {
                        // Reborrow-free identity: the entry holds an Arc to
                        // the inode; `as_epoll` lends the Epoll inside it, and
                        // the walk only needs the pointer.
                        ep as *const Epoll
                    })
                })
                .collect::<Vec<_>>()
        });
        for ep in nested {
            // Safety in numbers only: each pointer came from an Arc the
            // interest list itself holds, and the list is borrowed for the
            // walk's duration.
            walk(this, unsafe { &*ep }, depth - 1)?;
        }
        Ok(())
    }
    walk(this, target, MAX_NESTING)
}

impl Inode for Epoll {
    /// An epoll set has no position: `lseek(2)` on one is `ESPIPE`.
    fn seekable(&self) -> bool {
        false
    }

    fn metadata(&self) -> Metadata {
        Metadata {
            ino: 0x7000_0000 + self.ino,
            kind: NodeKind::Anon { mode: 0o600 },
            size: 0,
        }
    }

    /// Linux's name for the descriptor in `/proc/<pid>/fd` (measured,
    /// `docs/notes/probes/probe_anon_fd_stat.c`). The spelling is `eventpoll`, the
    /// subsystem's own name, not `epoll`.
    fn fd_name(&self) -> Option<alloc::string::String> {
        Some(alloc::string::String::from("anon_inode:[eventpoll]"))
    }

    /// The `tfd:` lines Linux's epoll `show_fdinfo` adds after the generic
    /// four - one per watched description, in the order the interest list
    /// holds them.
    ///
    /// [`tfd_line`] carries the measured bytes, their widths and their radixes;
    /// this method answers only *where each number comes from*, and the answer
    /// is the watched description rather than the epfd. Every entry holds the
    /// `Arc<File>` its descriptor named at ADD time, which is the same open
    /// file description a `dup` or an `exec` keeps alive, so the `pos`/`ino`/
    /// `sdev` reported here are the ones that description has now, exactly as
    /// Linux's `epi->ffd.file` gives it.
    ///
    /// `sdev` is decided the way `fstat(2)` decides the same question for the
    /// same descriptor: the device the open recorded (`File::dev`), else the
    /// one the recorded label's path names, else the mount-table fallback for
    /// the inode. Two doors agreeing is the point - a tool that reads `fdinfo`
    /// and `fstat` for one descriptor and compares the filesystem number must
    /// not be told there are two.
    ///
    /// Two divergences are named rather than papered over:
    ///
    /// * **`sdev`'s number space.** Linux prints `i_sb->s_dev`, the
    ///   superblock's raw device number - `(major << 20) | minor` for a
    ///   device-backed filesystem - while this kernel records and prints
    ///   `st_dev`, the `makedev` word `stat(2)` reports. The two are the same
    ///   number for a major-0 pseudo-filesystem when its minor fits the low
    ///   byte, which is every filesystem this kernel mounts without a disk
    ///   behind it (`mount::next_anon_dev` mints them as `makedev(0, minor)`);
    ///   they are different for a device-backed mount - `254:0` reads `fe00`
    ///   here and `fe00000` in Linux's line. The value printed is the one the
    ///   description holds, because `st_dev` is the number this kernel keeps
    ///   and re-encoding it into the superblock's private form would be a
    ///   second rule for a field a reader only compares against `stat`.
    /// * **an anonymous target has no recorded device.** A pipe end, an
    ///   `eventfd`, a socket - most of what epoll exists to watch - was never
    ///   opened by a path, so `File::dev()` is `None` and the fallback answers
    ///   the root filesystem's number. Linux prints the *pseudo-filesystem's*
    ///   own superblock device there: the measured `sdev:10` above is
    ///   `pipefs`'s anonymous one, because both targets were pipe ends. The
    ///   fallback is at least the number `fstat` gives the same description, so
    ///   the two doors still agree; it is named because it is not the number
    ///   Linux's line would carry.
    ///
    /// The order is the list's own - the order the `epoll_ctl` ADDs arrived -
    /// and Linux's is not: it walks a red-black tree keyed by the watched
    /// `(file, fd)` pair, which is why the two measured lines above come out
    /// `10` before `9` although `9` was registered first. No tool may depend on
    /// either order; a caller that must identify a watch reads `tfd`.
    ///
    /// One more honesty: an entry whose descriptor was closed is reaped at the
    /// *next* epoll operation, not at the close (the descriptor table has no
    /// close hook), so a descriptor closed since the last `epoll_wait` can
    /// still produce a line. Linux removes the entry at close.
    ///
    /// The block is bounded like the list it renders: at most [`MAX_WATCHES`]
    /// lines, so a user can steer the allocation volume only as far as the
    /// interest list's own cap. `Some("")` for an empty list - the kind has a
    /// block, it is just empty, which is what Linux's `seq_file` answers for an
    /// epoll watching nothing.
    fn fdinfo_lines(&self) -> Option<alloc::string::String> {
        let mut text = alloc::string::String::new();
        crate::sync::irq::with(|cs| {
            for entry in self.state.borrow(cs).borrow().iter() {
                let inode = entry.file.inode();
                let dev = match entry.file.dev() {
                    Some(dev) => dev,
                    None => match entry.file.label() {
                        Some(path) => crate::vfs::mount::dev_of_path(&path),
                        None => crate::vfs::mount::dev_of_inode(&inode),
                    },
                };
                text.push_str(&tfd_line(
                    entry.fd,
                    entry.events,
                    entry.data,
                    entry.file.pos(),
                    inode.number(),
                    dev,
                ));
            }
        });
        Some(text)
    }

    /// The answer `poll` on the epfd itself reads: readable when something
    /// in the list could report, never writable - nobody writes to an
    /// epoll, and a writable answer would invite a caller to try.
    fn poll_ready(&self) -> Ready {
        Ready {
            read: self.any_ready(),
            write: false,
        }
    }

    /// A read from the epfd itself. Linux refuses one with EINVAL, and so
    /// does this: the events are *collected* by `epoll_wait`, and a caller
    /// that read them as bytes would get a struct layout it never asked to
    /// parse.
    fn read_at(&self, _offset: u64, _buf: &mut [u8]) -> VfsResult<usize> {
        Err(VfsError::Invalid)
    }

    fn write_at(&self, _offset: u64, _buf: &[u8]) -> VfsResult<usize> {
        Err(VfsError::Invalid)
    }

    fn as_epoll(&self) -> Option<&Epoll> {
        Some(self)
    }
}

#[cfg(all(test, not(target_os = "none")))]
mod tests {
    use super::{
        EPOLL_CTL_ADD, EPOLL_CTL_DEL, EPOLL_CTL_MOD, EPOLL_EVENT_DATA, EPOLL_EVENT_SIZE, EPOLLERR,
        EPOLLET, EPOLLEXCLUSIVE, EPOLLHUP, EPOLLIN, EPOLLMSG, EPOLLONESHOT, EPOLLOUT, EPOLLPRI,
        EPOLLRDBAND, EPOLLRDHUP, EPOLLRDNORM, EPOLLWAKEUP, EPOLLWRBAND, EPOLLWRNORM, Epoll,
        MAX_EVENTS, MAX_WATCHES, WatchBudget, collect_capacity, tfd_line,
    };
    use alloc::sync::Arc;
    use alloc::vec::Vec;

    use crate::err;
    use crate::vfs::file::{FdTable, File};
    use crate::vfs::pipe::{self, DuplexEnd};
    use crate::vfs::ramfs::RamFs;
    use crate::vfs::{FileSystem, Ino, Inode, Metadata, NodeKind};

    #[test]
    fn a_watch_budget_refuses_at_its_ceiling_and_forgives_a_release() {
        let budget = WatchBudget::new(2);
        assert!(budget.try_acquire());
        assert!(budget.try_acquire());
        assert_eq!(budget.count(), 2);
        assert!(
            !budget.try_acquire(),
            "the third entry is past a ceiling of two"
        );
        budget.release(1);
        assert!(
            budget.try_acquire(),
            "a release makes room for the next ADD"
        );
        budget.set_max(0);
        assert!(!budget.try_acquire(), "the sysctl can lower the ceiling");
    }

    /// A table with a fresh epoll instance installed, handing back the
    /// table, the instance and its descriptor number.
    fn epoll_fd() -> (FdTable, Arc<Epoll>, i32) {
        let table = FdTable::new();
        let epoll = Epoll::new(7);
        let fd = table.install(Arc::new(File::new(epoll.clone()))).unwrap();
        assert_eq!(fd, 0, "the epfd is the table's first descriptor");
        (table, epoll, fd)
    }

    /// Install a node in `table` and hand back its number.
    fn watch(table: &FdTable, node: Arc<dyn Inode>) -> i32 {
        table.install(Arc::new(File::new(node))).unwrap()
    }

    /// A watched node that answers a chosen inode number and calls itself a
    /// socket, so `epoll_ctl`'s "can this descriptor ever make a caller wait"
    /// gate lets it in.
    ///
    /// A real pipe end would answer this kernel's inode number, and the point
    /// of the test below is Linux's bytes: the two measured lines carry
    /// `ino:57687` on device `10`, so those two facts are test inputs here -
    /// the inode number through [`Inode::metadata`], the device through
    /// [`File::set_dev`] on the description, which is exactly where the line
    /// says they come from.
    struct Target {
        ino: Ino,
    }

    impl Inode for Target {
        fn metadata(&self) -> Metadata {
            Metadata {
                ino: self.ino,
                kind: NodeKind::File,
                size: 0,
            }
        }

        /// One of the four proofs `epoll_ctl` accepts; the cheapest for a node
        /// that is never polled - `fdinfo_lines` never asks this.
        fn socket_handle(&self) -> usize {
            1
        }
    }

    /// Install a [`Target`] with a chosen inode number and recorded device.
    fn install_target(table: &FdTable, ino: u64, dev: u64) -> i32 {
        let file = Arc::new(File::new(Arc::new(Target { ino })));
        file.set_dev(dev);
        table.install(file).unwrap()
    }

    /// The ABI is not a choice: every bit and offset is the value the
    /// headers spell, pinned here so a typo reads as a red test rather than
    /// as an `EPOLLIN` that means something else.
    #[test]
    fn epoll_bits_and_layout_match_the_headers() {
        assert_eq!(EPOLLIN, 0x001);
        assert_eq!(EPOLLPRI, 0x002);
        assert_eq!(EPOLLOUT, 0x004);
        assert_eq!(EPOLLERR, 0x008);
        assert_eq!(EPOLLHUP, 0x010);
        assert_eq!(EPOLLRDNORM, 0x040);
        assert_eq!(EPOLLRDBAND, 0x080);
        assert_eq!(EPOLLWRNORM, 0x100);
        assert_eq!(EPOLLWRBAND, 0x200);
        assert_eq!(EPOLLMSG, 0x400);
        assert_eq!(EPOLLRDHUP, 0x2000);
        assert_eq!(EPOLLEXCLUSIVE, 1 << 28);
        assert_eq!(EPOLLWAKEUP, 1 << 29);
        assert_eq!(EPOLLONESHOT, 1 << 30);
        assert_eq!(EPOLLET, 1 << 31);
        assert_eq!(EPOLL_CTL_ADD, 1);
        assert_eq!(EPOLL_CTL_DEL, 2);
        assert_eq!(EPOLL_CTL_MOD, 3);
        // The host build is x86_64 and has no machine layer, so this is the
        // one layout it can assert; the aarch64 half - sixteen bytes, `data` at
        // 8 - is pinned on that machine by `t-epoll`'s own record.
        #[cfg(not(target_os = "none"))]
        {
            assert_eq!(EPOLL_EVENT_SIZE, 12);
            assert_eq!(EPOLL_EVENT_DATA, 4);
        }
        assert_eq!(MAX_WATCHES, 1024);
    }

    /// `epoll_ctl(2)`: the three operations and the four ordinary refusals,
    /// against a pipe the test can fill and drain.
    #[test]
    fn ctl_adds_modifies_and_deletes_with_the_man_pages_errors() {
        let (table, ep, epfd) = epoll_fd();
        let (read_end, _write_end) = pipe::pair();
        let rfd = watch(&table, read_end);

        // ADD, then the EEXIST the second ADD of the same pair owes.
        assert_eq!(
            ep.ctl(&table, epfd, EPOLL_CTL_ADD, rfd, EPOLLIN, 42),
            Ok(())
        );
        assert_eq!(
            ep.ctl(&table, epfd, EPOLL_CTL_ADD, rfd, EPOLLIN, 42),
            Err(err::EEXIST)
        );

        // MOD of an unregistered number, and DEL of one: ENOENT.
        assert_eq!(
            ep.ctl(&table, epfd, EPOLL_CTL_MOD, rfd + 3, EPOLLIN, 0),
            Err(err::ENOENT)
        );
        assert_eq!(
            ep.ctl(&table, epfd, EPOLL_CTL_DEL, rfd + 3, 0, 0),
            Err(err::ENOENT)
        );

        // An operation outside the three: EINVAL.
        assert_eq!(ep.ctl(&table, epfd, 0, rfd, EPOLLIN, 0), Err(err::EINVAL));

        // The epfd watching itself: EINVAL, by number, before anything else.
        assert_eq!(
            ep.ctl(&table, epfd, EPOLL_CTL_ADD, epfd, EPOLLIN, 0),
            Err(err::EINVAL)
        );

        // A target that is not open: EBADF.
        assert_eq!(
            ep.ctl(&table, epfd, EPOLL_CTL_ADD, 99, EPOLLIN, 0),
            Err(err::EBADF)
        );

        // MOD and DEL of the registered pair succeed.
        assert_eq!(
            ep.ctl(&table, epfd, EPOLL_CTL_MOD, rfd, EPOLLOUT, 7),
            Ok(())
        );
        assert_eq!(ep.ctl(&table, epfd, EPOLL_CTL_DEL, rfd, 0, 0), Ok(()));
        assert_eq!(
            ep.ctl(&table, epfd, EPOLL_CTL_DEL, rfd, 0, 0),
            Err(err::ENOENT)
        );
    }

    /// `epoll_ctl(2)`: EPERM for the two kinds Linux refuses to watch at
    /// all - a regular file, which can never make a reader wait, and a
    /// directory, which nobody polls.
    #[test]
    fn ctl_refuses_files_and_directories_like_linux() {
        let (table, ep, epfd) = epoll_fd();
        let root = RamFs::new().root();
        let ffd = watch(&table, root.create("f", NodeKind::File, None).unwrap());
        let dfd = watch(&table, root.create("d", NodeKind::Dir, None).unwrap());

        assert_eq!(
            ep.ctl(&table, epfd, EPOLL_CTL_ADD, ffd, EPOLLIN, 0),
            Err(err::EPERM)
        );
        assert_eq!(
            ep.ctl(&table, epfd, EPOLL_CTL_ADD, dfd, EPOLLIN, 0),
            Err(err::EPERM)
        );
    }

    /// The two anonymous channels that are `NodeKind::File` and still
    /// watchable: a pipe end and a `socketpair` end. The second is the one
    /// that was refused as a file, and the cost was a daemon - `dbus-daemon`
    /// builds its reload pipe with `socketpair(2)`, so the bus would not
    /// start.
    #[test]
    fn ctl_accepts_the_channels_that_are_file_kinded() {
        let (table, ep, epfd) = epoll_fd();
        let (read_end, _write_end) = pipe::pair();
        let pfd = watch(&table, read_end);
        let (a, _b) = pipe::DuplexEnd::pair(mpos_cred::UCred::default());
        let sfd = watch(&table, a);

        assert_eq!(ep.ctl(&table, epfd, EPOLL_CTL_ADD, pfd, EPOLLIN, 0), Ok(()));
        assert_eq!(ep.ctl(&table, epfd, EPOLL_CTL_ADD, sfd, EPOLLIN, 0), Ok(()));
    }

    /// `epoll_ctl(2)`: EPOLLEXCLUSIVE is ADD-only, MOD refuses it twice -
    /// spoken and carried - and an epoll target refuses it outright.
    #[test]
    fn exclusive_is_add_only_with_a_short_vocabulary() {
        let (table, ep, epfd) = epoll_fd();
        let (read_end, _w) = pipe::pair();
        let rfd = watch(&table, read_end);

        // Beside an event it may not accompany.
        assert_eq!(
            ep.ctl(
                &table,
                epfd,
                EPOLL_CTL_ADD,
                rfd,
                EPOLLEXCLUSIVE | EPOLLONESHOT,
                0
            ),
            Err(err::EINVAL)
        );
        // The four it may, on ADD: accepted, and MOD then refuses the flag.
        assert_eq!(
            ep.ctl(
                &table,
                epfd,
                EPOLL_CTL_ADD,
                rfd,
                EPOLLEXCLUSIVE | EPOLLIN | EPOLLET,
                0
            ),
            Ok(())
        );
        assert_eq!(
            ep.ctl(
                &table,
                epfd,
                EPOLL_CTL_MOD,
                rfd,
                EPOLLEXCLUSIVE | EPOLLIN,
                0
            ),
            Err(err::EINVAL)
        );
        // And MOD of an entry that *has* it: refused as well.
        assert_eq!(
            ep.ctl(&table, epfd, EPOLL_CTL_MOD, rfd, EPOLLIN, 0),
            Err(err::EINVAL)
        );

        // Aimed at an epoll instance: EINVAL, herd or no herd.
        let e2 = Epoll::new(8);
        let e2fd = watch(&table, e2);
        assert_eq!(
            ep.ctl(
                &table,
                epfd,
                EPOLL_CTL_ADD,
                e2fd,
                EPOLLEXCLUSIVE | EPOLLIN,
                0
            ),
            Err(err::EINVAL)
        );
    }

    /// The wait's level-triggered answer: an entry reports for as long as
    /// its condition holds, carrying the caller's data word verbatim, and a
    /// condition nobody asked for is not reported.
    #[test]
    fn a_level_entry_reports_while_the_condition_holds() {
        let (table, ep, epfd) = epoll_fd();
        let (read_end, write_end) = pipe::pair();
        let rfd = watch(&table, read_end.clone());
        let _wfd = watch(&table, write_end.clone());
        assert_eq!(
            ep.ctl(&table, epfd, EPOLL_CTL_ADD, rfd, EPOLLIN, 0xfeed),
            Ok(())
        );

        let mut out = Vec::with_capacity(4);
        ep.collect(&table, &mut out);
        assert!(out.is_empty(), "an empty pipe is not readable");

        write_end.write_at(0, b"hi").unwrap();
        ep.collect(&table, &mut out);
        assert_eq!(out.len(), 1);
        // `EPOLLIN`, and not the `EPOLLIN | EPOLLRDNORM` this used to answer:
        // Linux reports `revents & interest`, so a caller that asked for
        // `EPOLLIN` gets `EPOLLIN`. The extra bit was not decoration -
        // `weston-desktop-shell` registers its timerfd for `EPOLLIN` and
        // refuses to dispatch a report carrying anything else, printing
        // `unexpected timerfd events 41` and never finishing its startup.
        assert_eq!(out[0].events, EPOLLIN);
        assert_eq!(out[0].data, 0xfeed);

        // The other spelling of the same condition is delivered to whoever
        // named it, and to nobody else.
        assert_eq!(
            ep.ctl(&table, epfd, EPOLL_CTL_MOD, rfd, EPOLLRDNORM, 0xfeed),
            Ok(())
        );
        ep.collect(&table, &mut out);
        assert_eq!(out.len(), 1);
        assert_eq!(out[0].events, EPOLLRDNORM);
        assert_eq!(
            ep.ctl(&table, epfd, EPOLL_CTL_MOD, rfd, EPOLLIN, 0xfeed),
            Ok(())
        );

        // Still readable: level-triggered reports it again.
        ep.collect(&table, &mut out);
        assert_eq!(out.len(), 1);

        // Drained: not readable, so nothing reports.
        let mut buf = [0u8; 2];
        read_end.read_at(0, &mut buf).unwrap();
        ep.collect(&table, &mut out);
        assert!(out.is_empty());
    }

    /// `EPOLLET`: a condition reports once when it arrives, not again while
    /// it persists, and a dip between scans is what re-arms the detector.
    #[test]
    fn an_edge_reports_once_until_the_condition_dips() {
        let (table, ep, epfd) = epoll_fd();
        let (read_end, write_end) = pipe::pair();
        let rfd = watch(&table, read_end.clone());
        let _wfd = watch(&table, write_end.clone());
        assert_eq!(
            ep.ctl(&table, epfd, EPOLL_CTL_ADD, rfd, EPOLLIN | EPOLLET, 1),
            Ok(())
        );

        let mut out = Vec::with_capacity(4);
        // Already-ready-at-ADD is an edge the first scan reports.
        write_end.write_at(0, b"a").unwrap();
        ep.collect(&table, &mut out);
        assert_eq!(out.len(), 1, "the first edge reports");

        ep.collect(&table, &mut out);
        assert!(out.is_empty(), "a persistent condition is not an edge");

        // Drained, and filled again: both scans see a change, so the
        // refill is a new edge.
        let mut buf = [0u8; 1];
        read_end.read_at(0, &mut buf).unwrap();
        ep.collect(&table, &mut out);
        assert!(out.is_empty(), "the drain itself is not an edge");
        write_end.write_at(0, b"b").unwrap();
        ep.collect(&table, &mut out);
        assert_eq!(out.len(), 1, "the refill is a new edge");
    }

    /// An `EPOLLET` edge is an **arrival**, and each direction has its own.
    ///
    /// Every claim here is a measurement on Linux 7.3.6
    /// (the  probe), and each one is a case the old shape got
    /// wrong - first by comparing scans, then by counting both directions in
    /// one number:
    ///
    /// * a write onto an **eventfd whose counter is already non-zero** is an
    ///   `EPOLLIN` edge, because the condition never dips and a scan
    ///   comparison therefore sees nothing to report (`a.c`). This is the
    ///   shape a `tokio` runtime parks in, and the reason `hx` could not be
    ///   quit;
    /// * a write onto a **pipe that is already non-empty** is an `EPOLLIN`
    ///   edge too (`c.c`);
    /// * a **read from an eventfd** is an `EPOLLOUT` edge every time, not
    ///   only the read that empties it (`m.c`);
    /// * a **read from a pipe** is an `EPOLLOUT` edge only when it begins on
    ///   a *full* pipe (`j.c`);
    /// * a write onto an eventfd is **not** an `EPOLLOUT` edge (`d.c`) -
    ///   which one shared counter could not say, since that same write has to
    ///   move the read count.
    #[test]
    fn an_edge_is_an_arrival_per_direction() {
        // The read side of an eventfd: every write arrives, drained or not.
        let (table, ep, epfd) = epoll_fd();
        let fd = crate::vfs::eventfd::EventFd::new(1, 0, true);
        let efd = watch(&table, fd.clone());
        assert_eq!(
            ep.ctl(&table, epfd, EPOLL_CTL_ADD, efd, EPOLLIN | EPOLLET, 1),
            Ok(())
        );
        let mut out = Vec::with_capacity(4);

        // Nothing written yet: no edge.
        ep.collect(&table, &mut out);
        assert!(out.is_empty());

        // A write, then a second write **without draining** - and both are
        // edges. The second is the one a scan comparison loses.
        fd.write_at(0, &1u64.to_ne_bytes()).unwrap();
        ep.collect(&table, &mut out);
        assert_eq!(out.len(), 1, "the first write is an edge");
        out.clear();

        ep.collect(&table, &mut out);
        assert!(out.is_empty(), "a held condition is not an edge");

        fd.write_at(0, &1u64.to_ne_bytes()).unwrap();
        ep.collect(&table, &mut out);
        assert_eq!(
            out.len(),
            1,
            "a write onto a non-zero eventfd is still an arrival (etfd/a.c)"
        );
    }

    /// The write side of an eventfd, and the contrast with a pipe: a read is
    /// an arrival on the eventfd every time, and on a pipe only when it began
    /// full. Both measured (`m.c`, `j.c`).
    #[test]
    fn a_write_edge_follows_each_nodes_own_rule() {
        let (table, ep, epfd) = epoll_fd();
        let fd = crate::vfs::eventfd::EventFd::with_semaphore(1, 3, true, true);
        let sfd = watch(&table, fd.clone());
        assert_eq!(
            ep.ctl(&table, epfd, EPOLL_CTL_ADD, sfd, EPOLLOUT | EPOLLET, 1),
            Ok(())
        );
        let mut out = Vec::with_capacity(4);
        // A fresh eventfd is writable, so ADD of it is already an edge.
        ep.collect(&table, &mut out);
        assert_eq!(out.len(), 1, "a writable eventfd reports at the first scan");
        out.clear();

        // Each semaphore read is a write-side arrival: 3 -> 2, then 2 -> 1.
        // Linux reports `EPOLLOUT` for both (`etfd/m.c`), where a pipe frees
        // its writers only on a read that begins full.
        for _ in 0..2 {
            let mut buf = [0u8; 8];
            fd.read_at(0, &mut buf).unwrap();
            ep.collect(&table, &mut out);
            assert_eq!(
                out.len(),
                1,
                "every eventfd read is a write-side arrival (etfd/m.c)"
            );
            out.clear();
        }
    }

    /// A pipe's write side is the half where comparing scans is **right**:
    /// the condition really does dip, and Linux reports only the
    /// full -> not-full transition (`etfd/j.c`). A count that moved on every
    /// read would fabricate an edge here.
    #[test]
    fn a_pipes_write_edge_is_the_full_to_not_full_transition() {
        let (table, ep, epfd) = epoll_fd();
        let (read_end, write_end) = pipe::pair();
        let rfd = watch(&table, read_end.clone());
        let _wfd = watch(&table, write_end.clone());
        assert_eq!(
            ep.ctl(&table, epfd, EPOLL_CTL_ADD, rfd, EPOLLOUT | EPOLLET, 1),
            Ok(())
        );
        let mut out = Vec::with_capacity(4);
        // An empty pipe has room: the first scan reports.
        ep.collect(&table, &mut out);
        assert_eq!(out.len(), 1);
        out.clear();

        // Fill it to the brim, which clears the condition - and that dip is
        // what arms the detector for the next transition. `write_once` answers
        // `None` rather than parking once there is no room, which is what
        // makes this a measurement instead of a wait.
        let chunk = alloc::vec![0u8; pipe::PIPE_BUF];
        while matches!(write_end.write_once(&chunk), Ok(Some(_))) {}
        ep.collect(&table, &mut out);
        assert!(out.is_empty(), "a full pipe has no room to report");

        // The first read that begins full frees room: an edge.
        let mut buf = alloc::vec![0u8; pipe::PIPE_BUF];
        assert!(matches!(read_end.read_once(&mut buf), Ok(Some(n)) if n > 0));
        ep.collect(&table, &mut out);
        assert_eq!(out.len(), 1, "full -> not-full is the edge (etfd/j.c)");
        out.clear();

        // A second read that begins *not* full is not an arrival, though it
        // frees just as much room.
        assert!(matches!(read_end.read_once(&mut buf), Ok(Some(n)) if n > 0));
        ep.collect(&table, &mut out);
        assert!(
            out.is_empty(),
            "a read that begins not-full is not a write edge (etfd/j.c)"
        );

        // And a **write** is not a write-side arrival at all, even though it
        // is the read side's edge. This is the claim that separates two
        // counters from one: a shared count moves here and fabricates an
        // `EPOLLOUT` the caller never asked for (`etfd/k.c`, `d.c`).
        write_end.write_once(b"c").unwrap();
        ep.collect(&table, &mut out);
        assert!(
            out.is_empty(),
            "a write is the read side's edge, not the write side's (etfd/k.c)"
        );
    }

    /// The read side of a pipe is the **opposite** rule from its write side,
    /// and it is the same node: a write onto a pipe that is already non-empty
    /// is an `EPOLLIN` edge (`etfd/c.c`), where the write side only counts a
    /// full -> not-full dip. One counter for both directions cannot serve
    /// both, which is what this pins.
    #[test]
    fn a_pipes_read_edge_is_every_write() {
        let (table, ep, epfd) = epoll_fd();
        let (read_end, write_end) = pipe::pair();
        let rfd = watch(&table, read_end.clone());
        let _wfd = watch(&table, write_end.clone());
        assert_eq!(
            ep.ctl(&table, epfd, EPOLL_CTL_ADD, rfd, EPOLLIN | EPOLLET, 1),
            Ok(())
        );
        let mut out = Vec::with_capacity(4);
        ep.collect(&table, &mut out);
        assert!(out.is_empty(), "an empty pipe is not readable");

        write_end.write_once(b"a").unwrap();
        ep.collect(&table, &mut out);
        assert_eq!(out.len(), 1, "the first write is an edge");
        out.clear();

        ep.collect(&table, &mut out);
        assert!(out.is_empty(), "a held condition is not an edge");

        // Not drained in between: the pipe is still readable, and the write
        // is still an arrival.
        write_end.write_once(b"b").unwrap();
        ep.collect(&table, &mut out);
        assert_eq!(
            out.len(),
            1,
            "a write onto a non-empty pipe is an arrival (etfd/c.c)"
        );
    }

    /// `EPOLL_CTL_DEL` takes the departing task off the **watched node**.
    ///
    /// The entry left the interest list and the node's `waiters` kept the task
    /// for ever, so a descriptor a caller had forgotten went on waking it: not
    /// a hang, a wake storm. The claim is read off the node, not off the
    /// instance - the instance's list is the one that was already right.
    ///
    /// The second half is why `DEL` *reconciles* instead of unsubscribing: one
    /// node watched through two descriptors must keep the task for the one that
    /// stays, and a plain `poll_unsubscribe` would deafen it.
    #[test]
    fn a_delete_takes_the_task_off_the_node_it_left() {
        let (table, ep, epfd) = epoll_fd();
        let node = crate::vfs::eventfd::EventFd::new(1, 0, true);
        let first = watch(&table, node.clone());
        assert_eq!(
            ep.ctl(&table, epfd, EPOLL_CTL_ADD, first, EPOLLIN, 0),
            Ok(())
        );

        let me = crate::sched::policy::TaskId(7);
        ep.subscribe_waits(me);
        assert_eq!(node.waiter_count(), 1, "the park registered the task");

        assert_eq!(ep.ctl(&table, epfd, EPOLL_CTL_DEL, first, 0, 0), Ok(()));
        assert_eq!(
            node.waiter_count(),
            0,
            "a departed task is off the node it asked to forget"
        );

        // The same node through two descriptors, both watched: deleting one
        // must keep the task registered, because the surviving entry still
        // wants it. This is the case a plain `poll_unsubscribe` breaks.
        let first = watch(&table, node.clone());
        let second = watch(&table, node.clone());
        assert_eq!(
            ep.ctl(&table, epfd, EPOLL_CTL_ADD, first, EPOLLIN, 0),
            Ok(())
        );
        assert_eq!(
            ep.ctl(&table, epfd, EPOLL_CTL_ADD, second, EPOLLIN, 0),
            Ok(())
        );
        ep.subscribe_waits(me);
        assert_eq!(node.waiter_count(), 1, "registered once, not twice");
        assert_eq!(ep.ctl(&table, epfd, EPOLL_CTL_DEL, first, 0, 0), Ok(()));
        assert_eq!(
            node.waiter_count(),
            1,
            "one node watched twice keeps the task when one entry goes"
        );

        // And the last entry going takes it off for good.
        assert_eq!(ep.ctl(&table, epfd, EPOLL_CTL_DEL, second, 0, 0), Ok(()));
        assert_eq!(node.waiter_count(), 0);
    }

    /// A terminal's edge is an **arrival**, on each end and in each direction,
    /// and the four rules are different from a pipe's - measured on Linux
    /// 7.3.6 (the y.c probe, the canonical half) and pinned here as
    /// one table:
    ///
    /// | action | master read | master write | slave read | slave write |
    /// |---|---|---|---|---|
    /// | a master `write` | yes (the echo) | yes | no (canonical holds it) | no |
    /// | a slave `write` | yes | no | no | yes |
    /// | the slave `read`s | no | yes | no | no |
    /// | the master `read`s | no | no | no | yes |
    ///
    /// The two rows a single counter would get wrong are the interesting ones.
    /// A master write that only *echoes* moves the master's read side but not
    /// the slave's write side - the terminal talking is not the program talking
    /// - while a slave write moves its own write side and not the master's. And
    /// unlike a pipe, a peer's read is a write-side arrival here (`p.c` puts the
    /// two nodes side by side in one process: `[pipe] write -> n=0` against
    /// `[pty] write -> n=1`), because a pty's write side is not a
    /// full-to-not-full transition - it is "my peer consumed what I sent".
    ///
    /// The scan comparison this replaced was blind to every one of these: the
    /// condition ("the master is writable", "the slave is readable") holds
    /// across all four rows, so only the first arrival of a session was ever
    /// reported.
    #[test]
    fn a_terminals_edge_is_an_arrival_per_end_and_per_direction() {
        let (table, ep, epfd) = epoll_fd();
        let pty = crate::vfs::pty::allocate(950, (136, 950), 0o666);
        let master: Arc<dyn Inode> = Arc::new(crate::vfs::pty::PtyMaster { pty: pty.clone() });
        let slave: Arc<dyn Inode> = crate::vfs::pty::PtySlave::new(pty.clone());
        let mfd = watch(&table, master.clone());
        let sfd = watch(&table, slave);
        for (fd, events) in [(mfd, EPOLLIN | EPOLLET), (sfd, EPOLLOUT | EPOLLET)] {
            assert_eq!(
                ep.ctl(&table, epfd, EPOLL_CTL_ADD, fd, events, fd as u64),
                Ok(())
            );
        }
        let mut out = Vec::with_capacity(4);

        // `ADD` of a descriptor that is already ready reports once - `epoll(7)`'s
        // own answer, and the reason `Arrivals::UNSEEN` exists. Take those two
        // reports out of the way so every count below is about an *action*.
        ep.collect(&table, &mut out);
        assert_eq!(out.len(), 1, "the slave is writable at ADD time");
        assert_eq!(out[0].data, sfd as u64);
        out.clear();
        ep.collect(&table, &mut out);
        assert!(out.is_empty(), "and quiet until something happens");

        // A master write: the slave's discipline echoes it, so the master's
        // read side moves. Canonical mode holds the byte, so the slave has
        // nothing to read, and the echo is not the slave program's output.
        master.write_at(0, b"a").unwrap();
        ep.collect(&table, &mut out);
        assert_eq!(out.len(), 1, "the echo is the master's read edge");
        assert_eq!(out[0].data, mfd as u64);
        out.clear();

        // The slave writing is its own write-side arrival, and the master's
        // read side too: those bytes land in the queue the master reads. It is
        // *not* the master's write side, which is what a single counter would
        // get wrong (`y.c`: `slave write 'x' -> mOUT=0 mIN=1 sOUT=1`).
        pty.slave().write_at(0, b"x").unwrap();
        ep.collect(&table, &mut out);
        assert_eq!(
            out.len(),
            2,
            "the slave's write edge, and the master's read one"
        );
        assert!(out.iter().any(|r| r.data == sfd as u64), "the slave wrote");
        assert!(
            out.iter().any(|r| r.data == mfd as u64),
            "bytes reached the master"
        );
        out.clear();

        // The master taking those bytes is the slave's *next* write-side
        // arrival - the pty rule a pipe does not follow.
        pty.take_master(16);
        ep.collect(&table, &mut out);
        assert_eq!(out.len(), 1, "a peer's read is a write edge on a pty");
        assert_eq!(out[0].data, sfd as u64);
    }

    /// `EPOLLONESHOT`: reported once, then dark - even though the condition
    /// holds - until a MOD re-arms it.
    #[test]
    fn a_oneshot_reports_once_until_rearmed() {
        let (table, ep, epfd) = epoll_fd();
        let (read_end, write_end) = pipe::pair();
        let rfd = watch(&table, read_end);
        let _wfd = watch(&table, write_end.clone());
        assert_eq!(
            ep.ctl(&table, epfd, EPOLL_CTL_ADD, rfd, EPOLLIN | EPOLLONESHOT, 3),
            Ok(())
        );

        write_end.write_at(0, b"x").unwrap();
        let mut out = Vec::with_capacity(4);
        ep.collect(&table, &mut out);
        assert_eq!(out.len(), 1);
        ep.collect(&table, &mut out);
        assert!(out.is_empty(), "the one shot has been spent");

        // MOD re-arms - the man page's rule - and the still-present
        // condition reports again.
        assert_eq!(
            ep.ctl(&table, epfd, EPOLL_CTL_MOD, rfd, EPOLLIN | EPOLLONESHOT, 3),
            Ok(())
        );
        ep.collect(&table, &mut out);
        assert_eq!(out.len(), 1);
    }

    /// Closing a descriptor ends its entry: the next scan reports nothing
    /// for it, and the operations that name it answer ENOENT - the shape
    /// Linux's close-time removal gives a caller that asks afterwards.
    #[test]
    fn closing_a_watched_descriptor_reaps_its_entry() {
        let (table, ep, epfd) = epoll_fd();
        let (read_end, write_end) = pipe::pair();
        let rfd = watch(&table, read_end);
        let _wfd = watch(&table, write_end.clone());
        assert_eq!(ep.ctl(&table, epfd, EPOLL_CTL_ADD, rfd, EPOLLIN, 0), Ok(()));
        write_end.write_at(0, b"z").unwrap();
        assert!(ep.any_ready());

        table.close(rfd).unwrap();
        let mut out = Vec::with_capacity(4);
        ep.collect(&table, &mut out);
        assert!(out.is_empty(), "a closed fd reports nothing");
        assert_eq!(
            ep.ctl(&table, epfd, EPOLL_CTL_MOD, rfd, EPOLLIN, 0),
            Err(err::ENOENT)
        );

        // A number reused for a different description is a different entry:
        // ADD succeeds where the old entry sat.
        let (other_read, _other_write) = pipe::pair();
        assert_eq!(rfd, watch(&table, other_read));
        assert_eq!(ep.ctl(&table, epfd, EPOLL_CTL_ADD, rfd, EPOLLIN, 0), Ok(()));
    }

    /// The epfd's own `poll` answer: readable when something in the list
    /// could report, and not writable - which is also what a *nested*
    /// epoll's wait sees when it watches this one.
    #[test]
    fn the_epfd_itself_polls_readable_when_a_watch_is_ready() {
        let (table, ep, epfd) = epoll_fd();
        let epoll_node = ep.clone() as Arc<dyn Inode>;
        assert!(!epoll_node.poll_ready().read);

        let (read_end, write_end) = pipe::pair();
        let rfd = watch(&table, read_end);
        let _wfd = watch(&table, write_end.clone());
        assert_eq!(ep.ctl(&table, epfd, EPOLL_CTL_ADD, rfd, EPOLLIN, 0), Ok(()));

        write_end.write_at(0, b"!").unwrap();
        assert!(epoll_node.poll_ready().read);
        assert!(!epoll_node.poll_ready().write);
    }

    /// `epoll_ctl(2)`'s ELOOP: an epoll may watch an epoll, but not itself
    /// - not by dup, and not around a circle of others.
    #[test]
    fn nesting_is_bounded_and_circles_are_refused() {
        // A dup of the epfd, at another number, still names this instance:
        // ADDing it is a circle, and the answer is ELOOP.
        let (table, ep, epfd) = epoll_fd();
        let dup = table.install(table.clone_at(epfd).unwrap()).unwrap();
        assert_eq!(
            ep.ctl(&table, epfd, EPOLL_CTL_ADD, dup, EPOLLIN, 0),
            Err(err::ELOOP)
        );

        // A chain of six, each watching the next: the *first* of them is
        // five watchers deep, and adding it to a fresh instance walks
        // past the man page's allowance.
        let chain = FdTable::new();
        let deep = build_chain(&chain, 6);
        let (t, root, root_fd) = epoll_fd();
        let chain_head_fd = watch(&t, deep);
        assert_eq!(
            root.ctl(&t, root_fd, EPOLL_CTL_ADD, chain_head_fd, EPOLLIN, 0),
            Err(err::ELOOP)
        );

        // Five links is the allowance, and the first of a five-link
        // chain is accepted.
        let (t2, shallow, shallow_fd) = epoll_fd();
        let within = build_chain(&t2, 5);
        let head2_fd = watch(&t2, within);
        assert_eq!(
            shallow.ctl(&t2, shallow_fd, EPOLL_CTL_ADD, head2_fd, EPOLLIN, 0),
            Ok(())
        );
    }

    /// `EPOLLHUP`: a node's hang-up reaches a wait that never asked for it,
    /// and once the pipe is drained it is the *whole* of the report. Both
    /// halves matter to the same caller - udev's `spawn_wait` reads the
    /// child's pipe with epoll, treats a read of 0 as "ask again" and ends
    /// the wait on `EPOLLHUP` alone, so a pipe that stayed readable at
    /// end-of-stream left the device manager parked until its event timeout
    /// expired, two minutes into a boot, with every `ID_INPUT` tag unwritten.
    #[test]
    fn a_hang_up_reaches_a_wait_that_asked_for_something_else() {
        let (table, ep, epfd) = epoll_fd();
        let (read_end, write_end) = pipe::pair();
        let rfd = watch(&table, read_end.clone());
        assert_eq!(ep.ctl(&table, epfd, EPOLL_CTL_ADD, rfd, EPOLLIN, 9), Ok(()));

        let mut out = Vec::with_capacity(4);

        // Data with the writer still there: readable, and not hung up.
        write_end.write_at(0, b"done\n").unwrap();
        ep.collect(&table, &mut out);
        assert_eq!(out.len(), 1);
        // The caller asked for `EPOLLIN`, so that is the bit it gets - see
        // `a_level_entry_reports_while_the_condition_holds`.
        assert_eq!(out[0].events, EPOLLIN);

        // The writer exits: `EPOLLIN|EPOLLHUP`, Linux's answer for a pipe
        // with data and no writing side.
        drop(write_end);
        ep.collect(&table, &mut out);
        assert_eq!(out.len(), 1);
        assert!(out[0].events & EPOLLHUP != 0, "the hang-up arrives unasked");
        assert!(out[0].events & EPOLLIN != 0, "and the byte is still there");

        // Drained: the hang-up alone is left, and it is still a report.
        let mut buf = [0u8; 5];
        assert_eq!(read_end.read_at(0, &mut buf).unwrap(), 5);
        ep.collect(&table, &mut out);
        assert_eq!(out.len(), 1);
        assert_eq!(out[0].events, EPOLLHUP);
        assert_eq!(out[0].data, 9, "the caller's word comes back with it");
    }

    /// A socketpair tells the same story the other way round: the peer's
    /// departure is a hang-up *and* a readable answer, which is `unix_poll`'s
    /// pair of bits rather than `pipe_poll`'s one.
    #[test]
    fn a_socketpair_reports_readable_and_hung_up() {
        let (table, ep, epfd) = epoll_fd();
        let (a, b) = DuplexEnd::pair(mpos_cred::UCred::default());
        let afd = watch(&table, a.clone());
        assert_eq!(ep.ctl(&table, epfd, EPOLL_CTL_ADD, afd, EPOLLIN, 0), Ok(()));

        let mut out = Vec::with_capacity(4);
        ep.collect(&table, &mut out);
        assert!(out.is_empty(), "a live peer reports nothing");

        drop(b);
        ep.collect(&table, &mut out);
        assert_eq!(out.len(), 1);
        // `EPOLLIN` because that is what the caller asked for, and
        // `EPOLLHUP` because a hang-up is a fact about the descriptor rather
        // than somebody's request - see
        // `a_level_entry_reports_while_the_condition_holds`.
        assert_eq!(out[0].events, EPOLLIN | EPOLLHUP);
    }

    /// `count` epoll instances, each installed in `table` and each watching
    /// the next, handing back the first - the one that therefore sits
    /// `count - 1` watchers deep.
    fn build_chain(table: &FdTable, count: usize) -> Arc<Epoll> {
        let mut first: Option<Arc<Epoll>> = None;
        let mut last: Option<Arc<Epoll>> = None;
        let mut last_fd = 0;
        for i in 0..count {
            let node = Epoll::new((100 + i) as u64);
            let fd = watch(table, node.clone());
            if let Some(p) = last {
                assert_eq!(p.ctl(table, last_fd, EPOLL_CTL_ADD, fd, EPOLLIN, 0), Ok(()));
            } else {
                first = Some(node.clone());
            }
            last = Some(node);
            last_fd = fd;
        }
        first.expect("count is at least one")
    }

    /// The two bounds a `maxevents` meets are different questions, and the
    /// expensive one is the kernel's own buffer. Linux refuses above
    /// `INT_MAX / sizeof(struct epoll_event)` - measured at the boundary: 178
    /// 956 970 served, 178 956 971 `EINVAL` (the m probe) - while
    /// this kernel used to size its collect buffer from the number itself, so a
    /// 1 GiB user buffer (a legal 89 478 485 records) bought a 2.1 GB `Vec` to
    /// report at most `MAX_WATCHES` entries.
    #[test]
    fn a_waits_collect_buffer_is_sized_by_what_can_be_filled_not_by_what_was_asked() {
        assert_eq!(MAX_EVENTS, 178_956_970, "INT_MAX / 12");

        // Linux's boundary, both sides: the number is the caller's, so past it
        // the call is refused however small the buffer would have been.
        assert_eq!(collect_capacity(MAX_EVENTS as i64), Ok(MAX_WATCHES));
        assert_eq!(collect_capacity(MAX_EVENTS as i64 + 1), Err(err::EINVAL));
        assert_eq!(collect_capacity(i32::MAX as i64), Err(err::EINVAL));

        // Zero and negative are not "no events", they are a refused request.
        assert_eq!(collect_capacity(0), Err(err::EINVAL));
        assert_eq!(collect_capacity(-1), Err(err::EINVAL));

        // Below the interest list's ceiling the answer is the caller's own
        // number: a wait for 4 events collects into 4 slots, no more.
        assert_eq!(collect_capacity(1), Ok(1));
        assert_eq!(collect_capacity(4), Ok(4));
        assert_eq!(collect_capacity(MAX_WATCHES as i64), Ok(MAX_WATCHES));

        // Above it, the buffer stays at what `collect` can actually push - the
        // whole point: this is the allocation, not the answer.
        for asked in [MAX_WATCHES as i64 + 1, 89_478_485, MAX_EVENTS as i64] {
            assert_eq!(collect_capacity(asked), Ok(MAX_WATCHES));
        }
    }

    /// The `tfd:` line is Linux's measured bytes, width for width and radix for
    /// radix.
    ///
    /// Both strings are the ground truth from the pertype.c probe
    /// (Linux 7.2.14, an epoll over two pipe ends), with the values that
    /// produced them: descriptor 10 with events `0x1c` and data `0x2a`,
    /// descriptor 9 with events `0x80000019` and data `0xaabb`, both watching
    /// inode `0x57687` on device `0x10`. A width or a radix off by one fails
    /// here rather than in a tool's parser: `ino` and `sdev` would read
    /// `358023` and `16` in decimal, and `events:` would carry one space too
    /// many if its field were wider than eight.
    #[test]
    fn the_tfd_line_is_linuxs_measured_bytes() {
        assert_eq!(
            tfd_line(10, 0x1c, 0x2a, 0, 0x57687, 0x10),
            "tfd:       10 events:       1c data:               2a  pos:0 ino:57687 sdev:10\n"
        );
        assert_eq!(
            tfd_line(9, 0x8000_0019, 0xaabb, 0, 0x57687, 0x10),
            "tfd:        9 events: 80000019 data:             aabb  pos:0 ino:57687 sdev:10\n"
        );
        // `pos` is decimal like Linux's `%lli`, not hex: a `{:x}` slip there is
        // invisible while every target sits at 0, which every pipe does.
        assert_eq!(
            tfd_line(3, 1, 0, (1 << 32) + 17, 0, 0),
            "tfd:        3 events:        1 data:                0  pos:4294967313 ino:0 sdev:0\n"
        );
    }

    /// The block is one line per entry, in the interest list's order, rendered
    /// off the target description the entry has held since ADD - and `Some("")`
    /// for an empty list, because the kind has a block, just an empty one.
    ///
    /// The descriptors are padded up to the measured numbers (`9` and `10`) so
    /// the bytes asserted are the measured block itself; the padding files are
    /// never watched, never polled and never read - they exist for their
    /// numbers alone.
    #[test]
    fn the_interest_list_renders_the_measured_block_in_list_order() {
        let (table, ep, epfd) = epoll_fd();
        for _ in 0..8 {
            let _ = table
                .install(Arc::new(File::new(Arc::new(Target { ino: 1 }))))
                .unwrap();
        }
        let first = install_target(&table, 0x57687, 0x10);
        let second = install_target(&table, 0x57687, 0x10);
        assert_eq!((first, second), (9, 10), "the measured descriptors");

        assert_eq!(
            ep.fdinfo_lines(),
            Some(alloc::string::String::new()),
            "an empty interest list is an empty block, not no opinion"
        );

        // Added in the measured order - 10 first - so the list's order is the
        // measured one. The `tfd` numbers are the numbers the caller spelled at
        // ADD, never numbers in the asking process's table.
        assert_eq!(
            ep.ctl(&table, epfd, EPOLL_CTL_ADD, second, 0x1c, 0x2a),
            Ok(())
        );
        assert_eq!(
            ep.ctl(&table, epfd, EPOLL_CTL_ADD, first, 0x8000_0019, 0xaabb),
            Ok(())
        );
        assert_eq!(
            ep.fdinfo_lines().unwrap(),
            concat!(
                "tfd:       10 events:       1c data:               2a  pos:0 ino:57687 sdev:10\n",
                "tfd:        9 events: 80000019 data:             aabb  pos:0 ino:57687 sdev:10\n",
            )
        );

        // The position is the *description's*, read on each ask: advancing it
        // moves the line, which is what a reader watching a shared offset
        // expects.
        table.clone_at(first).unwrap().set_pos(17);
        assert!(
            ep.fdinfo_lines()
                .unwrap()
                .ends_with("pos:17 ino:57687 sdev:10\n"),
            "the line follows the target description's position"
        );
    }
}
