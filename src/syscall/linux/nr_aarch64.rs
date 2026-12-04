// Linux aarch64 (`asm-generic`) syscall numbers.
//
// arm64 uses the asm-generic ABI, a *different* numbering than x86_64
// and a different set: no legacy `open`/`stat`/`poll`/`select`/`fork`,
// only their `*at`/`ppoll`/`pselect6`/`clone` forms. The numbers here
// are the values musl/glibc emit when an aarch64 binary calls
// `syscall(N, ...)`; taken from the resolved arm64 ABI table.
//
// A name with no arm64 number is given a distinct sentinel far above any
// real one. The dispatch arm that names it is present but can never be
// matched, because no aarch64 libc emits that legacy call - the same
// handler is reached through the modern form's own number. The sentinel
// is a compile convenience, not an addressable syscall.

pub const READ: u64 = 63; // 0 on x86_64
pub const WRITE: u64 = 64; // 1 on x86_64
pub const OPEN: u64 = 64000; // no arm64 number; unreachable on aarch64
pub const CLOSE: u64 = 57; // 3 on x86_64
pub const STAT: u64 = 64001; // no arm64 number; unreachable on aarch64
pub const FSTAT: u64 = 80; // 5 on x86_64
pub const LSTAT: u64 = 64002; // no arm64 number; unreachable on aarch64
pub const POLL: u64 = 64003; // no arm64 number; unreachable on aarch64
pub const LSEEK: u64 = 62; // 8 on x86_64
pub const MMAP: u64 = 222; // 9 on x86_64
pub const MPROTECT: u64 = 226; // 10 on x86_64
pub const MREMAP: u64 = 216; // 25 on x86_64
pub const MUNMAP: u64 = 215; // 11 on x86_64
pub const MSEAL: u64 = 462; // 462 on x86_64
pub const BRK: u64 = 214; // 12 on x86_64
pub const RT_SIGACTION: u64 = 134; // 13 on x86_64
pub const RT_SIGPROCMASK: u64 = 135; // 14 on x86_64
pub const RT_SIGRETURN: u64 = 139; // 15 on x86_64
pub const IOCTL: u64 = 29; // 16 on x86_64
pub const READV: u64 = 65; // 19 on x86_64
pub const WRITEV: u64 = 66; // 20 on x86_64
pub const ACCESS: u64 = 64004; // no arm64 number; unreachable on aarch64
pub const PIPE: u64 = 64005; // no arm64 number; unreachable on aarch64
pub const DUP: u64 = 23; // 32 on x86_64
pub const DUP2: u64 = 64006; // no arm64 number; unreachable on aarch64
pub const NANOSLEEP: u64 = 101; // 35 on x86_64
pub const GETPID: u64 = 172; // 39 on x86_64
pub const CLONE: u64 = 220; // 56 on x86_64
pub const FORK: u64 = 64007; // no arm64 number; unreachable on aarch64
pub const VFORK: u64 = 64008; // no arm64 number; unreachable on aarch64
pub const EXECVE: u64 = 221;
/// See the x86_64 table: the same call, its own number.
pub const EXECVEAT: u64 = 281;
/// See the x86_64 table: the same calls, their own numbers.
pub const IOPRIO_SET: u64 = 30;
pub const IOPRIO_GET: u64 = 31;
/// See the x86_64 table: the same call, its own number.
pub const TEE: u64 = 77;
/// See the x86_64 table: the same call, its own number.
pub const RT_TGSIGQUEUEINFO: u64 = 240;
/// The legacy AIO family, asm-generic numbering.
pub const IO_SETUP: u64 = 0;
pub const IO_DESTROY: u64 = 1;
pub const IO_GETEVENTS: u64 = 4;
pub const IO_SUBMIT: u64 = 2;
pub const IO_CANCEL: u64 = 3;
pub const IO_PGETEVENTS: u64 = 292;
/// See the x86_64 table: the same call, its own number.
pub const VMSPLICE: u64 = 75; // 59 on x86_64
pub const EXIT: u64 = 93; // 60 on x86_64
pub const WAIT4: u64 = 260; // 61 on x86_64
pub const KILL: u64 = 129; // 62 on x86_64
pub const UNAME: u64 = 160; // 63 on x86_64
pub const FCNTL: u64 = 25; // 72 on x86_64
pub const SELECT: u64 = 64009; // no arm64 number; unreachable on aarch64
pub const GETITIMER: u64 = 102; // 36 on x86_64
pub const ALARM: u64 = 64010; // no arm64 number; unreachable on aarch64
pub const SETITIMER: u64 = 103; // 38 on x86_64
pub const FLOCK: u64 = 32; // 73 on x86_64
pub const TRUNCATE: u64 = 45; // 76 on x86_64
pub const FTRUNCATE: u64 = 46; // 77 on x86_64
pub const GETCWD: u64 = 17; // 79 on x86_64
pub const CHDIR: u64 = 49; // 80 on x86_64
pub const FCHDIR: u64 = 50; // 81 on x86_64
pub const RENAME: u64 = 64011; // no arm64 number; unreachable on aarch64
pub const MKDIR: u64 = 64012; // no arm64 number; unreachable on aarch64
pub const RMDIR: u64 = 64013; // no arm64 number; unreachable on aarch64
pub const UNLINK: u64 = 64014; // no arm64 number; unreachable on aarch64
pub const RENAMEAT: u64 = 38; // 264 on x86_64
pub const MKDIRAT: u64 = 34; // 258 on x86_64
pub const UNLINKAT: u64 = 35; // 263 on x86_64
pub const READLINKAT: u64 = 78; // 267 on x86_64
pub const READLINK: u64 = 64015; // no arm64 number; unreachable on aarch64
pub const SYMLINK: u64 = 64016; // no arm64 number; unreachable on aarch64
pub const SYMLINKAT: u64 = 36; // 266 on x86_64
pub const GETTIMEOFDAY: u64 = 169; // 96 on x86_64
pub const SET_ROBUST_LIST: u64 = 99; // 273 on x86_64
pub const GETUID: u64 = 174; // 102 on x86_64
pub const GETGID: u64 = 176; // 104 on x86_64
pub const SETUID: u64 = 146; // 105 on x86_64
pub const SETGID: u64 = 144; // 106 on x86_64
pub const GETEUID: u64 = 175; // 107 on x86_64
pub const GETEGID: u64 = 177; // 108 on x86_64
pub const GETPPID: u64 = 173; // 110 on x86_64
pub const SETPGID: u64 = 154; // 109 on x86_64
pub const GETPGRP: u64 = 64017; // no arm64 number; unreachable on aarch64
pub const SETSID: u64 = 157; // 112 on x86_64
pub const GETPGID: u64 = 155; // 121 on x86_64
pub const GETSID: u64 = 156; // 124 on x86_64
pub const SETGROUPS: u64 = 159; // 116 on x86_64
pub const GETGROUPS: u64 = 158; // 115 on x86_64
pub const GETDENTS64: u64 = 61; // 217 on x86_64
pub const SENDFILE: u64 = 71; // 40 on x86_64
pub const UMASK: u64 = 166; // 95 on x86_64
pub const RT_SIGTIMEDWAIT: u64 = 137; // 128 on x86_64
pub const REBOOT: u64 = 142; // 169 on x86_64
pub const SETHOSTNAME: u64 = 161; // 170 on x86_64
pub const SYNC: u64 = 81; // 162 on x86_64
pub const SOCKET: u64 = 198; // 41 on x86_64
pub const CONNECT: u64 = 203; // 42 on x86_64
pub const ACCEPT: u64 = 202; // 43 on x86_64
pub const SENDTO: u64 = 206; // 44 on x86_64
pub const RECVFROM: u64 = 207; // 45 on x86_64
pub const SENDMSG: u64 = 211; // 46 on x86_64
pub const RECVMSG: u64 = 212; // 47 on x86_64
pub const SHUTDOWN: u64 = 210; // 48 on x86_64
pub const BIND: u64 = 200; // 49 on x86_64
pub const LISTEN: u64 = 201; // 50 on x86_64
pub const GETSOCKNAME: u64 = 204; // 51 on x86_64
pub const GETPEERNAME: u64 = 205; // 52 on x86_64
pub const SOCKETPAIR: u64 = 199; // 53 on x86_64
pub const SETSOCKOPT: u64 = 208; // 54 on x86_64
pub const GETSOCKOPT: u64 = 209; // 55 on x86_64
pub const GETTID: u64 = 178; // 186 on x86_64
pub const TKILL: u64 = 130; // 200 on x86_64
pub const FUTEX: u64 = 98; // 202 on x86_64
pub const SCHED_SETAFFINITY: u64 = 122; // 203 on x86_64
pub const SCHED_GETAFFINITY: u64 = 123; // 204 on x86_64
pub const SET_TID_ADDRESS: u64 = 96; // 218 on x86_64
pub const TIMER_CREATE: u64 = 107; // 222 on x86_64
pub const TIMER_SETTIME: u64 = 110; // 223 on x86_64
pub const TIMER_GETTIME: u64 = 108; // 224 on x86_64
pub const TIMER_GETOVERRUN: u64 = 109; // 225 on x86_64
pub const TIMER_DELETE: u64 = 111; // 226 on x86_64
pub const CLOCK_GETTIME: u64 = 113; // 228 on x86_64
pub const CLOCK_NANOSLEEP: u64 = 115; // 230 on x86_64
pub const EXIT_GROUP: u64 = 94; // 231 on x86_64
pub const OPENAT: u64 = 56; // 257 on x86_64
pub const NEWFSTATAT: u64 = 79; // 262 on x86_64
pub const FACCESSAT: u64 = 48; // 269 on x86_64
pub const DUP3: u64 = 24; // 292 on x86_64
pub const PIPE2: u64 = 59; // 293 on x86_64
pub const PRLIMIT64: u64 = 261; // 302 on x86_64
pub const RENAMEAT2: u64 = 276; // 316 on x86_64
pub const GETRANDOM: u64 = 278; // 318 on x86_64
pub const STATX: u64 = 291; // 332 on x86_64
pub const RSEQ: u64 = 293; // 334 on x86_64
pub const ARCH_PRCTL: u64 = 64018; // no arm64 number; unreachable on aarch64
pub const PRCTL: u64 = 167; // 157 on x86_64
pub const SIGALTSTACK: u64 = 132; // 131 on x86_64
pub const STATFS: u64 = 43; // 137 on x86_64
pub const FSTATFS: u64 = 44; // 138 on x86_64
pub const SYSINFO: u64 = 179; // 99 on x86_64
pub const UTIMENSAT: u64 = 88; // 280 on x86_64
pub const UTIMES: u64 = 64019; // no arm64 number; unreachable on aarch64
pub const MADVISE: u64 = 233; // 28 on x86_64
pub const PPOLL: u64 = 73; // 271 on x86_64
pub const SCHED_YIELD: u64 = 124; // 24 on x86_64
pub const CLEANUP_AFTER_KTHREAD: u64 = 999; // arch-neutral
pub const PREAD64: u64 = 67; // 17 on x86_64
pub const PWRITE64: u64 = 68; // 18 on x86_64
pub const PREADV: u64 = 69; // 295 on x86_64
pub const PWRITEV: u64 = 70; // 296 on x86_64
pub const FSYNC: u64 = 82; // 74 on x86_64
pub const FDATASYNC: u64 = 83; // 75 on x86_64
pub const CHMOD: u64 = 64020; // no arm64 number; unreachable on aarch64
pub const FCHMOD: u64 = 52; // 91 on x86_64
pub const CHOWN: u64 = 64021; // no arm64 number; unreachable on aarch64
pub const FCHOWN: u64 = 55; // 93 on x86_64
pub const FCHOWNAT: u64 = 54; // 260 on x86_64
pub const LCHOWN: u64 = 64022; // no arm64 number; unreachable on aarch64
pub const MKNOD: u64 = 64023; // no arm64 number; unreachable on aarch64
pub const MOUNT: u64 = 40; // 165 on x86_64
pub const UMOUNT2: u64 = 39; // 166 on x86_64
pub const PIVOT_ROOT: u64 = 41; // 155 on x86_64
pub const CHROOT: u64 = 51; // 161 on x86_64
pub const SETXATTR: u64 = 5; // 188 on x86_64
pub const LSETXATTR: u64 = 6; // 189 on x86_64
pub const FSETXATTR: u64 = 7; // 190 on x86_64
pub const GETXATTR: u64 = 8; // 191 on x86_64
pub const LGETXATTR: u64 = 9; // 192 on x86_64
pub const FGETXATTR: u64 = 10; // 193 on x86_64
pub const LISTXATTR: u64 = 11; // 194 on x86_64
pub const LLISTXATTR: u64 = 12; // 195 on x86_64
pub const FLISTXATTR: u64 = 13; // 196 on x86_64
pub const REMOVEXATTR: u64 = 14; // 197 on x86_64
pub const LREMOVEXATTR: u64 = 15; // 198 on x86_64
pub const FREMOVEXATTR: u64 = 16; // 199 on x86_64
pub const SIGNALFD: u64 = 64024; // no arm64 number; unreachable on aarch64
pub const SIGNALFD4: u64 = 74; // 289 on x86_64
// The name carries `eventfd2`'s number on both machines - x86_64's 290 is that
// spelling, not the legacy 284 - because the flags-taking form is the one every
// libc emits and the one `handle_eventfd` reads (`args[1]` is the flags). arm64
// has no legacy `eventfd` at all, so 19 is the whole family here.
pub const MEMFD_CREATE: u64 = 279; // 319 on x86_64
// The POSIX message-queue family. The asm-generic table gives it a block of its
// own, where x86_64's sits between `sched_getaffinity` and `io_setup`.
pub const MQ_OPEN: u64 = 180; // 240 on x86_64
pub const MQ_UNLINK: u64 = 181; // 241 on x86_64
pub const MQ_TIMEDSEND: u64 = 182; // 242 on x86_64
pub const MQ_TIMEDRECEIVE: u64 = 183; // 243 on x86_64
pub const MQ_NOTIFY: u64 = 184; // 244 on x86_64
pub const MQ_GETSETATTR: u64 = 185; // 245 on x86_64
pub const LINK: u64 = 64026; // no arm64 number; unreachable on aarch64
pub const LINKAT: u64 = 37; // 265 on x86_64
pub const TIME: u64 = 64027; // no arm64 number; unreachable on aarch64
pub const TIMES: u64 = 153; // 100 on x86_64
pub const PTRACE: u64 = 117; // 101 on x86_64
pub const PROCESS_VM_READV: u64 = 270; // 310 on x86_64
pub const PROCESS_VM_WRITEV: u64 = 271; // 311 on x86_64
pub const GETRUSAGE: u64 = 165; // 98 on x86_64
pub const CLOCK_GETRES: u64 = 114; // 229 on x86_64
pub const WAITID: u64 = 95; // 247 on x86_64
pub const GETRLIMIT: u64 = 163; // 97 on x86_64
pub const SETRLIMIT: u64 = 164; // 160 on x86_64
pub const PSELECT6: u64 = 72; // 270 on x86_64
pub const FADVISE64: u64 = 223; // 221 on x86_64
pub const GET_ROBUST_LIST: u64 = 100; // 274 on x86_64
pub const MEMBARRIER: u64 = 283; // 324 on x86_64
pub const EPOLL_CREATE: u64 = 64028; // no arm64 number; unreachable on aarch64
pub const EPOLL_CREATE1: u64 = 20; // 291 on x86_64
pub const EPOLL_CTL: u64 = 21; // 233 on x86_64
pub const EPOLL_WAIT: u64 = 64029; // no arm64 number; unreachable on aarch64
pub const EPOLL_PWAIT: u64 = 22; // 281 on x86_64
pub const EPOLL_PWAIT2: u64 = 441; // 441 on x86_64
pub const TIMERFD_CREATE: u64 = 85; // 283 on x86_64
pub const INOTIFY_ADD_WATCH: u64 = 27; // 254 on x86_64
pub const INOTIFY_RM_WATCH: u64 = 28; // 255 on x86_64
pub const TIMERFD_SETTIME: u64 = 86; // 286 on x86_64
pub const TIMERFD_GETTIME: u64 = 87; // 287 on x86_64
pub const FALLOCATE: u64 = 47; // 285 on x86_64
pub const COPY_FILE_RANGE: u64 = 285; // 326 on x86_64
pub const PREADV2: u64 = 286; // 327 on x86_64
pub const PWRITEV2: u64 = 287; // 328 on x86_64
pub const OPENAT2: u64 = 437; // 437 on x86_64
pub const FACCESSAT2: u64 = 439; // 439 on x86_64
pub const PROCESS_MADVISE: u64 = 440; // 440 on x86_64
pub const CREAT: u64 = 64030; // no arm64 number; unreachable on aarch64
pub const UTIME: u64 = 64031; // no arm64 number; unreachable on aarch64
pub const FCHMODAT: u64 = 53; // 268 on x86_64
pub const FCHMODAT2: u64 = 452; // 452 on x86_64
pub const MKNODAT: u64 = 33; // 259 on x86_64
pub const FUTIMESAT: u64 = 64032; // no arm64 number; unreachable on aarch64
pub const READAHEAD: u64 = 213; // 187 on x86_64
pub const SYNC_FILE_RANGE: u64 = 84; // 277 on x86_64 (asm-generic spells it 84,
                                    // where `sync_file_range2` is the same number
                                    // for machines with aligned 64-bit arguments)
pub const SPLICE: u64 = 76; // 275 on x86_64
pub const SYNCFS: u64 = 267; // 306 on x86_64
pub const SYSLOG: u64 = 116; // 103 on x86_64
pub const SETDOMAINNAME: u64 = 162; // 171 on x86_64
pub const SETREUID: u64 = 145; // 113 on x86_64
pub const SETREGID: u64 = 143; // 114 on x86_64
pub const SETRESUID: u64 = 147; // 117 on x86_64
pub const GETRESUID: u64 = 148; // 118 on x86_64
pub const SETRESGID: u64 = 149; // 119 on x86_64
pub const GETRESGID: u64 = 150; // 120 on x86_64
pub const SETFSUID: u64 = 151; // 122 on x86_64
pub const SETFSGID: u64 = 152; // 123 on x86_64
pub const CAPGET: u64 = 90; // 125 on x86_64
pub const CAPSET: u64 = 91; // 126 on x86_64
pub const RT_SIGPENDING: u64 = 136; // 127 on x86_64
pub const RT_SIGQUEUEINFO: u64 = 138; // 129 on x86_64
pub const PIDFD_SEND_SIGNAL: u64 = 424; // 424 on x86_64
pub const PIDFD_OPEN: u64 = 434; // 434 on x86_64
pub const CLONE3: u64 = 435; // 435 on x86_64
pub const PIDFD_GETFD: u64 = 438; // 438 on x86_64
pub const RT_SIGSUSPEND: u64 = 133; // 130 on x86_64
pub const PAUSE: u64 = 64033; // no arm64 number; unreachable on aarch64
/// The **legacy** `eventfd` and `inotify_init` are x86_64-only: the asm-generic
/// table never had them, so aarch64's table gives them numbers no caller can
/// pass. The dispatch arm exists (one name set), and this is how the two tables
/// stay one set without inventing an ABI aarch64 does not have.
pub const EVENTFD: u64 = 64034; // no arm64 number; unreachable on aarch64
pub const INOTIFY_INIT: u64 = 64035; // no arm64 number; unreachable on aarch64
/// The legacy `getdents` is x86_64-only: asm-generic has only `getdents64`.
pub const GETDENTS: u64 = 64036;
/// See the x86_64 table: the same call, its own number.
pub const KCMP: u64 = 272; // 312 on x86_64
/// See [`EVENTFD`]: the flag-taking forms both machines have.
pub const EVENTFD2: u64 = 19; // 290 on x86_64
pub const INOTIFY_INIT1: u64 = 26; // 294 on x86_64
pub const TGKILL: u64 = 131; // 234 on x86_64
pub const PERSONALITY: u64 = 92; // 135 on x86_64
pub const GETPRIORITY: u64 = 141; // 140 on x86_64
pub const SETPRIORITY: u64 = 140; // 141 on x86_64
pub const SCHED_SETPARAM: u64 = 118; // 142 on x86_64
pub const SCHED_GETPARAM: u64 = 121; // 143 on x86_64
pub const SCHED_SETSCHEDULER: u64 = 119; // 144 on x86_64
pub const SCHED_GETSCHEDULER: u64 = 120; // 145 on x86_64
pub const SCHED_GET_PRIORITY_MAX: u64 = 125; // 146 on x86_64
pub const SCHED_GET_PRIORITY_MIN: u64 = 126; // 147 on x86_64
pub const SCHED_RR_GET_INTERVAL: u64 = 127; // 148 on x86_64
pub const SCHED_SETATTR: u64 = 274; // 314 on x86_64
pub const SCHED_GETATTR: u64 = 275; // 315 on x86_64
pub const MSYNC: u64 = 227; // 26 on x86_64
pub const MINCORE: u64 = 232; // 27 on x86_64
pub const MLOCK: u64 = 228; // 149 on x86_64
pub const MUNLOCK: u64 = 229; // 150 on x86_64
pub const MLOCKALL: u64 = 230; // 151 on x86_64
pub const MUNLOCKALL: u64 = 231; // 152 on x86_64
pub const MLOCK2: u64 = 284; // 325 on x86_64
pub const VHANGUP: u64 = 58; // 153 on x86_64
pub const GETCPU: u64 = 168; // 309 on x86_64
pub const SETTIMEOFDAY: u64 = 170; // 164 on x86_64
pub const CLOCK_SETTIME: u64 = 112; // 227 on x86_64
pub const MSGGET: u64 = 186; // 68 on x86_64
pub const MSGCTL: u64 = 187; // 71 on x86_64
pub const MSGRCV: u64 = 188; // 70 on x86_64
pub const MSGSND: u64 = 189; // 69 on x86_64
pub const SEMGET: u64 = 190; // 64 on x86_64
pub const SEMCTL: u64 = 191; // 66 on x86_64
pub const SEMTIMEDOP: u64 = 192; // 220 on x86_64
pub const SEMOP: u64 = 193; // 65 on x86_64
pub const SHMGET: u64 = 194; // 29 on x86_64
pub const SHMCTL: u64 = 195; // 31 on x86_64
pub const SHMAT: u64 = 196; // 30 on x86_64
pub const SHMDT: u64 = 197; // 67 on x86_64
pub const UNSHARE: u64 = 97; // 272 on x86_64
pub const SETNS: u64 = 268; // 308 on x86_64
pub const SECCOMP: u64 = 277; // 317 on x86_64
pub const ACCEPT4: u64 = 242; // 288 on x86_64
pub const SENDMMSG: u64 = 269; // 307 on x86_64
pub const RECVMMSG: u64 = 243; // 299 on x86_64

// The futex operation words and flags - arch-neutral, identical on every Linux
// port, so they appear in both per-arch tables (exactly one of which a build
// compiles). They are `usize` because they are opcodes and flag bits, not
// syscall numbers.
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
/// `futex_waitv(2)` (449): the multi-word wait, on the same number as the
/// first machine because it landed after the two tables converged.
pub const FUTEX_WAITV: u64 = 449;
/// `futex_wake(2)` (454): the futex2 wake - one word, a bitset, a count.
pub const FUTEX2_WAKE: u64 = 454;
/// `futex_wait(2)` (455): the futex2 wait - one word, a value, a bitset.
pub const FUTEX2_WAIT: u64 = 455;
pub const FUTEX_REQUEUE: u64 = 456;
pub const FUTEX_CLOCK_REALTIME: usize = 256;

/// `add_key(2)`, `request_key(2)` and `keyctl(2)`, on the asm-generic
/// numbers this machine uses.
pub const ADD_KEY: u64 = 217;
pub const REQUEST_KEY: u64 = 218;
pub const KEYCTL: u64 = 219;

/// `fanotify_init(2)` and `fanotify_mark(2)`, on the asm-generic numbers this
/// machine uses.
pub const FANOTIFY_INIT: u64 = 262;
pub const FANOTIFY_MARK: u64 = 263;

/// The `io_uring` family: the same three numbers on both machines (asm-generic
/// and x86_64 agree for this family).
pub const IO_URING_SETUP: u64 = 425;
pub const IO_URING_ENTER: u64 = 426;
pub const IO_URING_REGISTER: u64 = 427;

/// `userfaultfd(2)`: asm-generic's number, which differs from x86_64's 323 -
/// measured off both machines' headers, not assumed from one.
pub const USERFAULTFD: u64 = 282;

/// `close_range(2)`: 436 on both machines - the call landed after the number
/// tables converged, so unlike `userfaultfd` there is no second number.
pub const CLOSE_RANGE: u64 = 436;

/// See `nr_x86_64.rs`: the handle pair, whose numbers differ from the first
/// machine's because the tables had not converged when the pair landed.
pub const NAME_TO_HANDLE_AT: u64 = 264;
pub const OPEN_BY_HANDLE_AT: u64 = 265;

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

// See `nr_x86_64.rs`: the mount introspection pair, same numbers on both
// machines.
pub const STATMOUNT: u64 = 457;
pub const LISTMOUNT: u64 = 458;
