// Linux x86_64 syscall numbers: the values musl/glibc emit when an
// x86_64 binary calls `syscall(N, ...)`. `src/syscall/linux/nr.rs` selects
// this table on every target except aarch64, which uses `nr_aarch64.rs`.


pub const READ: u64 = 0;
pub const WRITE: u64 = 1;
pub const OPEN: u64 = 2;
pub const CLOSE: u64 = 3;
pub const STAT: u64 = 4;
pub const FSTAT: u64 = 5;
pub const LSTAT: u64 = 6;
pub const POLL: u64 = 7;
pub const LSEEK: u64 = 8;
pub const MMAP: u64 = 9;
pub const MPROTECT: u64 = 10;
pub const MREMAP: u64 = 25;
pub const MUNMAP: u64 = 11;
pub const MSEAL: u64 = 462;
pub const BRK: u64 = 12;
pub const RT_SIGACTION: u64 = 13;
pub const RT_SIGPROCMASK: u64 = 14;
pub const RT_SIGRETURN: u64 = 15;
pub const IOCTL: u64 = 16;
pub const READV: u64 = 19;
pub const WRITEV: u64 = 20;
pub const ACCESS: u64 = 21;
pub const PIPE: u64 = 22;
pub const DUP: u64 = 32;
pub const DUP2: u64 = 33;
pub const NANOSLEEP: u64 = 35;
pub const GETPID: u64 = 39;
pub const CLONE: u64 = 56;
pub const FORK: u64 = 57;
pub const VFORK: u64 = 58;
pub const EXECVE: u64 = 59;
/// `execveat(2)`: `execve` with a dirfd and `AT_EMPTY_PATH`. Since Linux 3.19,
/// and the call musl's `fexecve` is built from.
pub const EXECVEAT: u64 = 322;
/// `ioprio_set(2)`: the block-I/O priority word. Part of the block layer's ABI -
/// `ionice(1)` is the caller everybody has, and the pairing with
/// `ioprio_get` is what lets a program read back what it set before Linux 4.13
/// added `IOPRIO_CLASS_NONE`'s implicit form. Never declared here until
/// item 311, so the dispatch answered `ENOSYS`.
pub const IOPRIO_SET: u64 = 251;
/// `ioprio_get(2)`: see [`IOPRIO_SET`].
pub const IOPRIO_GET: u64 = 252;
/// `tee(2)`: duplicate a pipe's contents into another pipe without consuming
/// them. The pair to `splice` - a caller that wants a stream both read and
/// forwarded. Never declared here until item 312, so the dispatch answered
/// `ENOSYS`.
pub const TEE: u64 = 276;
/// `rt_tgsigqueueinfo(2)`: queue a signal with a payload at **one thread**.
/// The sibling of `rt_sigqueueinfo` (129), which names a process - and the
/// difference is not just the target: the two-argument pair is checked against
/// each other, so a tgid and a tid from different groups is `ESRCH`. Never
/// declared here until item 316, so the dispatch answered `ENOSYS`.
pub const RT_TGSIGQUEUEINFO: u64 = 297;
/// The legacy **POSIX AIO** family (Linux's own, not the glibc thread pool):
/// `io_setup`, `io_destroy`, `io_submit`, `io_getevents`, `io_cancel`.
///
/// It is *not* `io_uring`: that is a ring of shared memory (number 425, served
/// since item 115), and this is a context handle plus `iocb` pointers. A kernel
/// may serve either, both or neither; all five were undeclared here until item
/// 317, so a libaio caller heard `ENOSYS` from the first of them.
pub const IO_SETUP: u64 = 206;
pub const IO_DESTROY: u64 = 207;
pub const IO_GETEVENTS: u64 = 208;
pub const IO_SUBMIT: u64 = 209;
pub const IO_CANCEL: u64 = 210;
/// The `io_getevents` spelling with no `sigset_t` argument. Distinct because
/// the older glibc emitted it and because its register shape differs by one.
pub const IO_PGETEVENTS: u64 = 333;
/// `vmsplice(2)`: graft user memory into a pipe, or drain a pipe into user
/// memory. The last of item 310's four census calls. Never declared here until
/// item 313, so the dispatch answered `ENOSYS`.
pub const VMSPLICE: u64 = 278;
pub const EXIT: u64 = 60;
pub const WAIT4: u64 = 61;
pub const KILL: u64 = 62;
pub const UNAME: u64 = 63;
pub const FCNTL: u64 = 72;
pub const SELECT: u64 = 23;
pub const GETITIMER: u64 = 36;
pub const ALARM: u64 = 37;
pub const SETITIMER: u64 = 38;
pub const FLOCK: u64 = 73;
pub const TRUNCATE: u64 = 76;
pub const FTRUNCATE: u64 = 77;
pub const GETCWD: u64 = 79;
pub const CHDIR: u64 = 80;
pub const FCHDIR: u64 = 81;
/// The legacy path calls - `rename(2)`, `mkdir(2)`, `unlink(2)` - are what
/// musl/glibc call for the plain names; each is its `*at` equivalent at
/// `AT_FDCWD`, which the dispatch reshapes.
pub const RENAME: u64 = 82;
pub const MKDIR: u64 = 83;
/// `rmdir(2)` - remove an empty directory. Not `unlink` with a flag: a
/// directory that still holds something has to be refused, and Linux keeps
/// the two operations apart so that it can be.
pub const RMDIR: u64 = 84;
pub const UNLINK: u64 = 87;
pub const RENAMEAT: u64 = 264;
pub const MKDIRAT: u64 = 258;
pub const UNLINKAT: u64 = 263;
pub const READLINKAT: u64 = 267;
pub const READLINK: u64 = 89;
pub const SYMLINK: u64 = 88;
pub const SYMLINKAT: u64 = 266;
pub const GETTIMEOFDAY: u64 = 96;
pub const SET_ROBUST_LIST: u64 = 273;
pub const GETUID: u64 = 102;
pub const GETGID: u64 = 104;
pub const SETUID: u64 = 105;
pub const SETGID: u64 = 106;
pub const GETEUID: u64 = 107;
pub const GETEGID: u64 = 108;
// There is no `seteuid` in the x86_64 table: 109 is `setpgid`, and a libc
// implements `seteuid` with `setresuid(-1, euid, -1)`. An earlier version of
// this file gave the number to `seteuid` anyway, which nothing noticed while
// both answered `EPERM` - and which collided the moment process groups were
// added.
pub const GETPPID: u64 = 110;
/// Process groups: the set a terminal's interrupt is aimed at, and the thing
/// a shell needs before it will run jobs at all.
pub const SETPGID: u64 = 109;
pub const GETPGRP: u64 = 111;
pub const SETSID: u64 = 112;
pub const GETPGID: u64 = 121;
/// `getsid(2)`: which session a process belongs to. This kernel keeps no
/// sessions - a process's group leader stands in, which is the answer a libc
/// `setsid()` reads back to check its own work.
pub const GETSID: u64 = 124;
/// `setgroups(2)`: the supplementary groups, kept per process on the
/// identity and reported by `getgroups(2)` - the set a `:group` rule in
/// `doas.conf` matches against, and what login's `initgroups` installs.
pub const SETGROUPS: u64 = 116;
pub const GETGROUPS: u64 = 115;
pub const GETDENTS64: u64 = 217;
/// `getdents(2)` — the **legacy** directory reader, number 78. Its records have
/// no `d_type` and its header is one byte shorter than `getdents64`'s, so the two
/// are not spellings of one call: a program built against an old glibc calls this
/// one, and a caller reading its buffer with `struct dirent64` reads the name one
/// byte early. Never declared here until item 318.
pub const GETDENTS: u64 = 78;
/// `kcmp(2)` — compare two processes' kernel resources by identity.
///
/// Its answer is **not** an errno-shaped `0`-for-success: a successful call
/// returns the pointer comparison's result, one of `0`/`1`/`2`/`3`, so a caller
/// reads it as an ordering rather than as a verdict. Never declared here until
/// item 319, so the dispatch answered `ENOSYS` - and `checkpoint/restore` tools
/// and `criu` are the callers that ask.
pub const KCMP: u64 = 312;
/// `sendfile(out, in, offset, count)`: copy bytes between descriptors in the
/// kernel. Something in the init path asks for it once.
pub const SENDFILE: u64 = 40;
/// `umask(mask)`: the file-creation mask, stored and reported.
pub const UMASK: u64 = 95;
/// `rt_sigtimedwait(set, info, timeout, sigsetsize)`: wait for one signal out
/// of a set and consume it without running any handler. Busybox init's main
/// loop parks here.
pub const RT_SIGTIMEDWAIT: u64 = 128;
/// `reboot(cmd)`: init asks the machine to stop, and toggles the
/// ctrl-alt-del policy at start-up.
pub const REBOOT: u64 = 169;
/// `sethostname(name, len)`: what `/bin/hostname -F /etc/hostname` calls
/// during init's sysinit. There is one machine and no network identity to
/// keep distinct, so the name is accepted and remembered nowhere.
pub const SETHOSTNAME: u64 = 170;
/// `sync()`: flush dirty pages. A no-op here - every write already landed -
/// but init's shutdown path calls it and should not hear ENOSYS.
pub const SYNC: u64 = 162;
// --- sockets ---
// The whole family, in x86_64 order. mpos speaks AF_INET only: musl's DNS
// resolver works over UDP (syslog's AF_UNIX probe is answered EAFNOSUPPORT,
// which is how it falls back to the console), and apk talks plain HTTP over
// TCP, so stream and datagram sockets are the whole story.
pub const SOCKET: u64 = 41;
pub const CONNECT: u64 = 42;
pub const ACCEPT: u64 = 43;
pub const SENDTO: u64 = 44;
pub const RECVFROM: u64 = 45;
pub const SENDMSG: u64 = 46;
pub const RECVMSG: u64 = 47;
pub const SHUTDOWN: u64 = 48;
pub const BIND: u64 = 49;
pub const LISTEN: u64 = 50;
pub const GETSOCKNAME: u64 = 51;
pub const GETPEERNAME: u64 = 52;
pub const SOCKETPAIR: u64 = 53;
pub const SETSOCKOPT: u64 = 54;
pub const GETSOCKOPT: u64 = 55;
pub const GETTID: u64 = 186;
pub const TKILL: u64 = 200;
pub const FUTEX: u64 = 202;

/// The futex operations this kernel speaks. The operation is the low seven
/// bits of the `op` argument; the rest carries flags like
/// `FUTEX_PRIVATE_FLAG`, which say which table to look in - and this kernel
/// has exactly one.
pub const FUTEX_WAIT: usize = 0;
pub const FUTEX_WAKE: usize = 1;
/// The legacy handing-on pair, as *operation words* (not the 456 syscall
/// number below): `REQUEUE` moves a word's sleepers to another word and
/// `CMP_REQUEUE` does it only if the source still holds the value the caller
/// names in the sixth argument. A libc's `pthread_cond_broadcast` is these.
pub const FUTEX_REQUEUE_OP: usize = 3;
pub const FUTEX_CMP_REQUEUE_OP: usize = 4;
/// The priority-inheritance trio. The number is the same on both machines:
/// the futex operations are a table, not a per-architecture ABI.
pub const FUTEX_LOCK_PI: usize = 6;
pub const FUTEX_UNLOCK_PI: usize = 7;
pub const FUTEX_TRYLOCK_PI: usize = 8;
pub const FUTEX_WAIT_BITSET: usize = 9;
pub const FUTEX_WAKE_BITSET: usize = 10;
pub const FUTEX_PRIVATE_FLAG: usize = 128;
/// The flag that renames a futex timeout's clock from monotonic to realtime.
/// This kernel reads every clock off one tick counter, so the flag changes
/// only the *spelling* of the deadline - see `futex_deadline` - never the
/// table it waits in.
pub const FUTEX_CLOCK_REALTIME: usize = 256;
/// `futex_waitv(2)` (449): wait on several futex words at once and be
/// woken by whichever one a waker names. Added after the number tables
/// converged, so it is 449 on both machines.
pub const FUTEX_WAITV: u64 = 449;
/// `futex_wake(2)` (454): the futex2 wake - one word, a bitset, a count.
pub const FUTEX2_WAKE: u64 = 454;
/// `futex_wait(2)` (455): the futex2 wait - one word, a value, a bitset.
pub const FUTEX2_WAIT: u64 = 455;
pub const FUTEX_REQUEUE: u64 = 456;
pub const SCHED_SETAFFINITY: u64 = 203;
pub const SCHED_GETAFFINITY: u64 = 204;
pub const SET_TID_ADDRESS: u64 = 218;
/// The POSIX interval timer family, `timer_create(2)`: create, arm, read,
/// count overruns, delete - five consecutive numbers, as the x86_64 table
/// spells them. A libc reaches for these through `timer_create` for any
/// program that asks for a timeout callback; musl's `SIGEV_THREAD` spelling
/// is a helper thread woken by a `SIGEV_THREAD_ID` timer targeting it with
/// `SIGRTMIN`, which is the shape `handle_timer_create` answers.
pub const TIMER_CREATE: u64 = 222;
pub const TIMER_SETTIME: u64 = 223;
pub const TIMER_GETTIME: u64 = 224;
pub const TIMER_GETOVERRUN: u64 = 225;
pub const TIMER_DELETE: u64 = 226;
pub const CLOCK_GETTIME: u64 = 228;
pub const CLOCK_NANOSLEEP: u64 = 230;
pub const EXIT_GROUP: u64 = 231;
pub const OPENAT: u64 = 257;
pub const NEWFSTATAT: u64 = 262;
pub const FACCESSAT: u64 = 269;
pub const DUP3: u64 = 292;
pub const PIPE2: u64 = 293;
pub const PRLIMIT64: u64 = 302;
pub const RENAMEAT2: u64 = 316;
pub const GETRANDOM: u64 = 318;
pub const STATX: u64 = 332;
pub const RSEQ: u64 = 334;
pub const ARCH_PRCTL: u64 = 158;
/// `prctl(2)`: the miscellaneous process-control call. `mdev` and friends
/// call it for `PR_SET_NAME`; the options that touch privileges this kernel
/// does not model are answered with success, which is what a caller checking
/// the exit status wants.
pub const PRCTL: u64 = 157;
pub const SIGALTSTACK: u64 = 131;
pub const STATFS: u64 = 137;
pub const FSTATFS: u64 = 138;
pub const SYSINFO: u64 = 99;
pub const UTIMENSAT: u64 = 280;
pub const UTIMES: u64 = 235;
pub const MADVISE: u64 = 28;
// The System V shared-memory family. The three families' numbers are adjacent
// on x86_64 (`shmget` 29 through `shmctl` 31, with `shmdt` separated at 67
// because `obsolete` calls were reused in between) and contiguous on the
// asm-generic ABI (194 through 197) - the split is why the two tables are whole
// files rather than one list.
pub const SHMGET: u64 = 29;
pub const SHMAT: u64 = 30;
pub const SHMCTL: u64 = 31;
pub const SHMDT: u64 = 67;
// The System V semaphore family: 64 through 66 in the block the three original
// SysV families share, and `semtimedop` far away at 220 because it was added
// years later.
pub const SEMGET: u64 = 64;
pub const SEMOP: u64 = 65;
pub const SEMCTL: u64 = 66;
pub const SEMTIMEDOP: u64 = 220;
// The System V message-queue family, in the same block: 68 through 71, and
// contiguous on the asm-generic ABI too (186..=189, in a different order -
// `msgctl` before `msgrcv` before `msgsnd` there).
pub const MSGGET: u64 = 68;
pub const MSGSND: u64 = 69;
pub const MSGRCV: u64 = 70;
pub const MSGCTL: u64 = 71;
pub const PPOLL: u64 = 271;
pub const SCHED_YIELD: u64 = 24; // sched_yield(2)
pub const CLEANUP_AFTER_KTHREAD: u64 = 999;

// --- the calls a real libc reaches for that were missing -------------------
//
// Each number below is the x86_64 one from the syscall table. The list is
// what an ordinary static musl binary asks for across a `apk update`: the
// offset read/write pair, the metadata setters, the wall clock, `waitid` and
// the resource reports. They are here because the answer to each used to be
// ENOSYS, which turns a program's ordinary control flow into an error path.
pub const PREAD64: u64 = 17;
pub const PWRITE64: u64 = 18;
pub const PREADV: u64 = 295;
pub const PWRITEV: u64 = 296;
/// `fsync(2)` / `fdatasync(2)`: flush a descriptor's dirty data.
pub const FSYNC: u64 = 74;
pub const FDATASYNC: u64 = 75;
pub const CHMOD: u64 = 90;
pub const FCHMOD: u64 = 91;
pub const CHOWN: u64 = 92;
pub const FCHOWN: u64 = 93;
/// `fchownat(2)` - the *at form of the owner change, with the flag that says
/// whether the *link* or its target is meant.
pub const FCHOWNAT: u64 = 260;
/// `lchown(2)` - the owner of the *link*, not of what it points at. A tool
/// unpacking an archive sets both, and reaches for this one first: x86_64 has
/// this as a syscall of its own, and busybox calls it directly.
pub const LCHOWN: u64 = 94;
/// `mknod(2)`: create a filesystem node. mpos has no device nodes.
pub const MKNOD: u64 = 133;
/// `mount(2)`: put a filesystem on a directory. This is the call that hands
/// the mount table to userland - the kernel builds none of /proc, /sys, /dev
/// or /run on its own any more, because a system whose own init cannot mount
/// its directories is a system with a kernel doing init's job.
pub const MOUNT: u64 = 165;
/// `umount2(2)`: take one down. The lazy and force flags are accepted and
/// mean the same thing here as an immediate detach, which is what this
/// kernel's unmount already is.
pub const UMOUNT2: u64 = 166;
/// `pivot_root(2)`: move the root to `new_root`, parking the old one at
/// `put_old`. This is the call an initramfs makes to hand the machine over.
/// (155, not 160-166's neighbourhood: those are setrlimit and the mount pair.)
pub const PIVOT_ROOT: u64 = 155;
/// `chroot(2)`: change what `/` means. `switch_root` uses it after moving the
/// root, to drop the process - and here, the namespace - out of the initramfs.
pub const CHROOT: u64 = 161;
// The extended-attribute family (188-199), every operation in the three
// spellings: by path, by path without following a final symlink (`l`-prefixed,
// operating on the link itself), and by descriptor (`f`-prefixed). None of this
// kernel's filesystems store xattrs, so all of them answer `EOPNOTSUPP` once
// their target resolves - see the handlers in `fs`.
pub const SETXATTR: u64 = 188;
pub const LSETXATTR: u64 = 189;
pub const FSETXATTR: u64 = 190;
pub const GETXATTR: u64 = 191;
pub const LGETXATTR: u64 = 192;
pub const FGETXATTR: u64 = 193;
pub const LISTXATTR: u64 = 194;
pub const LLISTXATTR: u64 = 195;
pub const FLISTXATTR: u64 = 196;
pub const REMOVEXATTR: u64 = 197;
pub const LREMOVEXATTR: u64 = 198;
pub const FREMOVEXATTR: u64 = 199;
/// `signalfd(2)`: a descriptor that reports signals - child exits here.
pub const SIGNALFD: u64 = 282;
/// `signalfd4(2)`: the signalfd spelling musl actually makes. The original
/// `signalfd` number answers on x86_64 too, but every libc in use goes
/// through the `4` form, flags and all - a caller whose descriptor never
/// existed polls a `POLLNVAL` hole and spins.
pub const SIGNALFD4: u64 = 289;
/// `eventfd(2)`: a counter a process can wait on. The number is the
/// `eventfd2` spelling - the flags-taking form every libc makes.
/// `eventfd(2)` — the **legacy** form, number 284. It takes the initial counter
/// *only*: the flag word is not part of the call, and Linux **ignores** whatever
/// the caller passes in that second argument (measured: `0x7ffff` is served and
/// leaves the descriptor with plain `O_RDWR`, where `eventfd2` refuses `0x99`
/// with `EINVAL`). A libc picks `eventfd2` when it wants flags and this one
/// otherwise, so a binary built against an older glibc calls it.
pub const EVENTFD: u64 = 284;
/// `eventfd2(2)` — the flag-taking form. What "eventfd" means in the modern ABI.
pub const EVENTFD2: u64 = 290;
/// `memfd_create(2)`: an anonymous shared buffer, the descriptor a Wayland
/// `wl_shm` pool is made from.
pub const MEMFD_CREATE: u64 = 319;
/// The POSIX message-queue family: `mq_open` and its five siblings. It is the
/// prerequisite the IPC namespace waits on (`docs/notes/` §6.3/§6.12).
pub const MQ_OPEN: u64 = 240;
pub const MQ_UNLINK: u64 = 241;
pub const MQ_TIMEDSEND: u64 = 242;
pub const MQ_TIMEDRECEIVE: u64 = 243;
pub const MQ_NOTIFY: u64 = 244;
pub const MQ_GETSETATTR: u64 = 245;
/// `link(2)` / `linkat(2)`: a second name for an inode.
pub const LINK: u64 = 86;
pub const LINKAT: u64 = 265;
/// `time(2)`: seconds since the epoch, the original spelling of the clock.
pub const TIME: u64 = 201;
/// `times(2)`: this process's CPU time, in clock ticks.
pub const TIMES: u64 = 100;
/// `ptrace(2)`: one task observing and steering another. This is the whole of
/// what a debugger, a tracer or an `strace` is built on.
pub const PTRACE: u64 = 101;
/// `process_vm_readv(2)` / `process_vm_writev(2)`: bulk cross-process memory
/// access, named by iovec pairs rather than one word per call.
pub const PROCESS_VM_READV: u64 = 310;
pub const PROCESS_VM_WRITEV: u64 = 311;
/// `getrusage(2)`: resource use for self or for reaped children.
pub const GETRUSAGE: u64 = 98;
/// `clock_getres(2)`: the resolution a clock can actually deliver.
pub const CLOCK_GETRES: u64 = 229;
/// `waitid(2)`: the modern wait - one child, named by id type, with an
/// `siginfo_t` instead of a bare status word.
pub const WAITID: u64 = 247;
/// The legacy rlimit pair; `prlimit64` is the one musl prefers, but old
/// binaries and busybox applets still ask by these numbers.
pub const GETRLIMIT: u64 = 97;
pub const SETRLIMIT: u64 = 160;
/// `pselect6(2)`: `select` with a signal mask and a nanosecond timeout.
pub const PSELECT6: u64 = 270;
/// `fadvise64(2)`: a hint about future access. This kernel prefetches nothing,
/// so a *recognised* advice is accepted and ignored (best-effort, no observable
/// promise) - but the vocabulary is closed: an advice past `NOREUSE`, an
/// unopened descriptor and a pipe are refused with `EINVAL`/`EBADF`/`ESPIPE`,
/// exactly as Linux answers them (measured). See `handle_fadvise64`.
pub const FADVISE64: u64 = 221;
/// `get_robust_list(2)`: the read half of the robust-futex list. The head
/// `set_robust_list` filed is handed back, and the exit-time walk that releases
/// held futexes is `release_exited`'s (`docs/notes/` §6.215).
pub const GET_ROBUST_LIST: u64 = 274;
/// `membarrier(2)`: a memory barrier across the machine. Single core, so
/// the barrier is what a compiler fence already gives.
pub const MEMBARRIER: u64 = 324;

// --- the POSIX completion set ----------------------------------------------
//
// The calls below are the ones a Linux table has numbers for and this
// kernel did not answer: the epoll and timerfd subsystems, the *at
// relatives and modern forms of the file calls, and the classic POSIX
// set - identity, scheduling, signals, memory advice - that a libc probes
// on its way through anything. Every number is the x86_64 one; every one
// is pinned in the tests below against the kernel's table.

/// `epoll_create(2)`: the original spelling. The size argument is ignored
/// (and has been since Linux 2.6.8) but must be positive.
pub const EPOLL_CREATE: u64 = 213;
/// `epoll_create1(2)`: the flag-taking spelling every libc makes.
pub const EPOLL_CREATE1: u64 = 291;
/// `epoll_ctl(2)`: add, change or drop one entry of an interest list.
pub const EPOLL_CTL: u64 = 233;
/// `epoll_wait(2)`: collect the events of an interest list.
pub const EPOLL_WAIT: u64 = 232;
/// `epoll_pwait(2)`: the wait with a signal mask swapped in.
pub const EPOLL_PWAIT: u64 = 281;
/// `epoll_pwait2(2)`: the pwait pair's nanosecond-timeout spelling.
pub const EPOLL_PWAIT2: u64 = 441;
/// The `io_uring` family, three consecutive numbers on both machines.
pub const IO_URING_SETUP: u64 = 425;
pub const IO_URING_ENTER: u64 = 426;
pub const IO_URING_REGISTER: u64 = 427;
/// `userfaultfd(2)`: a process's own page faults, forwarded to it through a
/// descriptor. The number differs from the second machine's (asm-generic puts
/// it at 282), so it is one of the family's two-number cases.
pub const USERFAULTFD: u64 = 323;
/// `timerfd_create(2)`: a timer that reports its expirations through a
/// descriptor - the wait `systemd`'s timer units and every poll loop with
/// a deadline are built on.
pub const TIMERFD_CREATE: u64 = 283;
/// `inotify_init1(2)`: an event queue for filesystem news, with the flag
/// spelling. `mdev`/`udev`, `dbus` and every config re-reader start here.
/// `inotify_init(2)` — the **legacy** form, number 253, with no flags at all.
/// Measured: the descriptor comes back with `F_GETFL` 0 and no `FD_CLOEXEC`,
/// where `inotify_init1(IN_CLOEXEC)` sets it.
pub const INOTIFY_INIT: u64 = 253;
/// `inotify_init1(2)` — the flag-taking form.
pub const INOTIFY_INIT1: u64 = 294;
/// `inotify_add_watch(2)`: watch one inode for the events a mask names.
pub const INOTIFY_ADD_WATCH: u64 = 254;
/// `inotify_rm_watch(2)`: drop one watch by its descriptor.
pub const INOTIFY_RM_WATCH: u64 = 255;
/// `timerfd_settime(2)`: arm, re-arm or disarm one.
pub const TIMERFD_SETTIME: u64 = 286;
/// `timerfd_gettime(2)`: what is left of the current span, and the interval.
pub const TIMERFD_GETTIME: u64 = 287;
/// `fallocate(2)`: arrange a file's storage before writing it.
pub const FALLOCATE: u64 = 285;
/// `copy_file_range(2)`: a copy the kernel makes without the caller's
/// buffers in the middle.
pub const COPY_FILE_RANGE: u64 = 326;
/// `preadv2(2)` / `pwritev2(2)`: the vectored pair at a position, with
/// the RWF_* advice words.
pub const PREADV2: u64 = 327;
pub const PWRITEV2: u64 = 328;
/// `openat2(2)`: openat with the extensible `struct open_how`.
pub const OPENAT2: u64 = 437;
/// `faccessat2(2)`: the access check with the flags the original could
/// not take.
pub const FACCESSAT2: u64 = 439;
/// `process_madvise(2)`: `madvise(2)` at the address space a pidfd names.
pub const PROCESS_MADVISE: u64 = 440;
/// `creat(2)`: open, spelled the way the 1970s spelled it.
pub const CREAT: u64 = 85;
/// `utime(2)`: the seconds-only spelling of the timestamps call.
pub const UTIME: u64 = 132;
/// `fchmodat(2)`: the permission bits, relative to a dirfd.
pub const FCHMODAT: u64 = 268;
/// `fchmodat2(2)`: the same call with a flags word (`AT_SYMLINK_NOFOLLOW`,
/// `AT_EMPTY_PATH`). Linux 6.6 added it, and apk-tools reaches for it on
/// every setuid or set-group-id file it unpacks.
pub const FCHMODAT2: u64 = 452;
/// `mknodat(2)`: create a node, relative to a dirfd.
pub const MKNODAT: u64 = 259;
/// `futimesat(2)`: the timestamps call with the dirfd the future took.
pub const FUTIMESAT: u64 = 261;
/// `readahead(2)`: a promise that the range is coming.
pub const READAHEAD: u64 = 187;
/// `sync_file_range(2)`: flush a byte range of one descriptor. Linux numbers
/// it 84 on the asm-generic table, where the same number also spells
/// `sync_file_range2` for machines whose 64-bit arguments must be aligned;
/// on a 64-bit machine the plain order `(fd, offset, nbytes, flags)` is it.
pub const SYNC_FILE_RANGE: u64 = 277;
/// `splice(2)`: move bytes between a pipe and anything else.
pub const SPLICE: u64 = 275;
/// `syncfs(2)`: flush the filesystem one descriptor belongs to.
pub const SYNCFS: u64 = 306;
/// `syslog(2)` / `klogctl(3)`: the kernel log ring, `dmesg`'s and a
/// `klogd`'s door.
pub const SYSLOG: u64 = 103;
/// `setdomainname(2)`: the name `uname -n`'s neighbour reports.
pub const SETDOMAINNAME: u64 = 171;
/// `setreuid(2)` / `setregid(2)`: the real-and-effective pair, where -1
/// names the id that stays.
pub const SETREUID: u64 = 113;
pub const SETREGID: u64 = 114;
/// `setresuid(2)` / `getresuid(2)` and the gid pair: the real, effective
/// and saved ids, three words in and three out.
pub const SETRESUID: u64 = 117;
pub const GETRESUID: u64 = 118;
pub const SETRESGID: u64 = 119;
pub const GETRESGID: u64 = 120;
/// `setfsuid(2)` / `setfsgid(2)`: the filesystem ids. The answer is
/// always the previous one, successful or not - the man page's own
/// observation, and the only shape a caller can probe with.
pub const SETFSUID: u64 = 122;
pub const SETFSGID: u64 = 123;
/// `capget(2)` / `capset(2)`: the capability state.
pub const CAPGET: u64 = 125;
pub const CAPSET: u64 = 126;
/// `rt_sigpending(2)`: which signals are waiting.
pub const RT_SIGPENDING: u64 = 127;
/// `rt_sigqueueinfo(2)`: `kill` with a `siginfo_t` attached.
pub const RT_SIGQUEUEINFO: u64 = 129;
/// `pidfd_send_signal(2)`: signal the process a pidfd names.
pub const PIDFD_SEND_SIGNAL: u64 = 424;
/// `pidfd_open(2)`: a descriptor for a process, stable across pid reuse.
pub const PIDFD_OPEN: u64 = 434;
/// `clone3(2)`: `clone` with an extensible argument struct, and the only door
/// `CLONE_PIDFD` is spelled through.
pub const CLONE3: u64 = 435;
/// `pidfd_getfd(2)`: duplicate one of another process's descriptors.
pub const PIDFD_GETFD: u64 = 438;
/// `rt_sigsuspend(2)`: swap the mask and wait for a signal outside it.
pub const RT_SIGSUSPEND: u64 = 130;
/// `pause(2)`: the original "wait for a signal" - a sleep that only a
/// delivery ends.
pub const PAUSE: u64 = 34;
/// `tgkill(2)`: a signal to one thread, named by its group and itself.
pub const TGKILL: u64 = 234;
/// `personality(2)`: the process's execution environment word. The only
/// value this kernel has is the default one.
pub const PERSONALITY: u64 = 135;
/// `getpriority(2)` / `setpriority(2)`: the nice value, by process,
/// group or user.
pub const GETPRIORITY: u64 = 140;
pub const SETPRIORITY: u64 = 141;
/// The `sched_(get|set)(param|scheduler)` family: the scheduling policy
/// and its parameter, where this kernel has one policy and the zero
/// parameter it takes.
pub const SCHED_SETPARAM: u64 = 142;
pub const SCHED_GETPARAM: u64 = 143;
pub const SCHED_SETSCHEDULER: u64 = 144;
pub const SCHED_GETSCHEDULER: u64 = 145;
/// `sched_get_priority_max(2)` / `sched_get_priority_min(2)`: the
/// priority range a policy's band allows.
pub const SCHED_GET_PRIORITY_MAX: u64 = 146;
pub const SCHED_GET_PRIORITY_MIN: u64 = 147;
/// `sched_rr_get_interval(2)`: the round-robin slice, as a timespec.
pub const SCHED_RR_GET_INTERVAL: u64 = 148;
/// `sched_setattr(2)` / `sched_getattr(2)`: the extensible scheduling
/// attributes - the EDF/DEADLINE-shaped successor to the family above.
pub const SCHED_SETATTR: u64 = 314;
pub const SCHED_GETATTR: u64 = 315;
/// `msync(2)`: a file mapping's pages back to the file they came from.
/// The mappings here are private copies made at map time, so the sync is
/// the range check and nothing more.
pub const MSYNC: u64 = 26;
/// `mincore(2)`: which pages of a range are resident. Everything this
/// kernel maps is resident - it reads file pages in eagerly - so the
/// answer is a vec of ones and a success.
pub const MINCORE: u64 = 27;
/// The `mlock(2)` family: pages pinned into memory. Nothing here pages
/// out, so every page is already pinned and the calls are their
/// validations and a success.
pub const MLOCK: u64 = 149;
pub const MUNLOCK: u64 = 150;
pub const MLOCKALL: u64 = 151;
pub const MUNLOCKALL: u64 = 152;
/// `mlock2(2)`: the mlock pair's flag-taking form.
pub const MLOCK2: u64 = 325;
/// `vhangup(2)`: virtually hang up the controlling terminal. There is no
/// controlling-terminal bookkeeping to hang up.
pub const VHANGUP: u64 = 153;
/// `getcpu(2)`: which processor and node the caller runs on.
pub const GETCPU: u64 = 309;
/// `settimeofday(2)` / `clock_settime(2)`: set the wall clock.
pub const SETTIMEOFDAY: u64 = 164;
pub const CLOCK_SETTIME: u64 = 227;
/// `unshare(2)` / `setns(2)`: enter and leave namespaces. This kernel
/// has one of each.
pub const UNSHARE: u64 = 272;
pub const SETNS: u64 = 308;
/// `seccomp(2)`: the secure-computing mode.
pub const SECCOMP: u64 = 317;
/// `accept4(2)`: accept with flags. The flag-less original is 43.
pub const ACCEPT4: u64 = 288;
/// `sendmmsg(2)` / `recvmmsg(2)`: the multiple-message socket pair.
pub const SENDMMSG: u64 = 307;
pub const RECVMMSG: u64 = 299;

// `clone(2)` flag bits. These live in the `abi` leaf now, so the scheduler's
// fork path can read them without an edge up into this layer; they are re-exported
// here because the `clone`/`unshare` handlers speak them as `nr::CLONE_*`, and one
// table (in `crates/abi`) is shared rather than copied. The values and the
// `CLONE_NEWTIME`-is-not-high-half subtlety are documented and pinned at their
// source.

/// `add_key(2)`, `request_key(2)` and `keyctl(2)`: the kernel keyring's three
/// calls. The store is `sched::keys`'s; these are the numbers.
pub const ADD_KEY: u64 = 248;
pub const REQUEST_KEY: u64 = 249;
pub const KEYCTL: u64 = 250;

/// `fanotify_init(2)` and `fanotify_mark(2)`: the notification class's two
/// calls. The queue and the mark table are `vfs::fanotify`'s; these are the
/// numbers, on the numbers this machine uses.
pub const FANOTIFY_INIT: u64 = 300;
pub const FANOTIFY_MARK: u64 = 301;

/// `close_range(2)`: 436 on both machines - the call landed after the number
/// tables converged, so unlike `userfaultfd` there is no second number.
pub const CLOSE_RANGE: u64 = 436;

/// `name_to_handle_at(2)`/`open_by_handle_at(2)` - naming an object by a
/// filesystem-issued handle instead of by a name. These are the old
/// per-machine numbers (303/304 here, 264/265 on aarch64) because the pair
/// landed before the two number tables converged; both are checked against
/// the musl tables rather than assumed from one machine.
pub const NAME_TO_HANDLE_AT: u64 = 303;
pub const OPEN_BY_HANDLE_AT: u64 = 304;

/// The mount API's attachment half: `open_tree(2)`, `move_mount(2)` and
/// `mount_setattr(2)`. Same numbers on both machines - these landed after the
/// number tables converged.
pub const OPEN_TREE: u64 = 428;
pub const MOVE_MOUNT: u64 = 429;
/// The superblock half: `fsopen(2)`, `fsconfig(2)` and `fsmount(2)` - the
/// three that make a filesystem before `move_mount` attaches it. `fspick(2)`
/// (433) is the one number of the family still answering `ENOSYS`: what it
/// picks a mount *for* is reconfiguration, and no filesystem in this kernel
/// can be reconfigured (`FSCONFIG_CMD_RECONFIGURE` is `EINVAL`, Linux's own
/// answer for a tmpfs context), so it is a named gap in `docs/ROADMAP.md`
/// rather than a number that answers a door to nothing.
pub const FSOPEN: u64 = 430;
pub const FSCONFIG: u64 = 431;
pub const FSMOUNT: u64 = 432;
pub const MOUNT_SETATTR: u64 = 442;

// The mount introspection pair (`statmount(2)`/`listmount(2)`): what the table
// can say about a mount *after* the attachment half (`open_tree` and friends).
// Measured on Linux 7.2.11 - the numbers are the same on both machines, as the
// whole modern mount family is.
pub const STATMOUNT: u64 = 457;
pub const LISTMOUNT: u64 = 458;
