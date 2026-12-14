# UAPI §1

Part of the split `docs/uapi/` inventory — index and reading rules in [index.md](index.md);
section numbers are unchanged from the original `UAPI.md`.

## 1. The syscall table

`src/syscall/linux/nr.rs` selects the machine's table — `nr_x86_64.rs` names **316** x86_64
syscall numbers (three of them x86_64-only), `nr_aarch64.rs` the same **316** names under aarch64's numbers (the two tables
are one name set; only the words differ). The dispatch in `src/syscall/linux/mod.rs` has an
explicit arm for **every one** of them - 316 arms, no orphans, measured 2026-11-16 - plus a
`_ => ENOSYS` catch-all for numbers neither table names, deliberately
crowded and honest (`AGENTS.md` §3.2): a libc probes optional calls by number and reads `ENOSYS`
as "not available here".

### 1.0 Every served call, one row each

The full inventory of the dispatch.
**Owner** is the handler module inside `src/syscall/linux/` (`fs` = `fs/file.rs` + `fs/ioctl.rs`,
`net` = the socket family forwarded to `src/net`, `kernel` = a direct answer in the dispatch);
**Nr x86** / **Nr arm** are the two machines' numbers from the `nr_*` tables. Behaviour claims
live where measured: `docs/notes/` (§1–§12) for the per-family record, §1.1 for refusals, §1.2
for sub-gaps, and [this library's other files](index.md) for errnos, flags and layouts (§2/§3/§4).
A call absent from those is served as its phase section records.

| Syscall | Nr x86 | Owner | Nr arm |
|---|---|---|---|
| `read` | 0 | fs | 63 |
| `write` | 1 | fs | 64 |
| `open` | 2 | fs | 64000 |
| `close` | 3 | fs | 57 |
| `close_range` | 436 | fs | 436 |
| `stat` | 4 | fs | 64001 |
| `fstat` | 5 | fs | 80 |
| `lstat` | 6 | fs | 64002 |
| `poll` | 7 | fs | 64003 |
| `lseek` | 8 | fs | 62 |
| `mmap` | 9 | proc | 222 |
| `mprotect` | 10 | proc | 226 |
| `munmap` | 11 | proc | 215 |
| `brk` | 12 | proc | 214 |
| `rt_sigaction` | 13 | proc | 134 |
| `rt_sigprocmask` | 14 | proc | 135 |
| `rt_sigreturn` | 15 | proc | 139 |
| `ioctl` | 16 | fs | 29 |
| `pread64` | 17 | fs | 67 |
| `pwrite64` | 18 | fs | 68 |
| `readv` | 19 | fs | 65 |
| `writev` | 20 | fs | 66 |
| `access` | 21 | fs | 64004 |
| `pipe` | 22 | fs | 64005 |
| `select` | 23 | fs | 64009 |
| `sched_yield` | 24 | proc | 124 |
| `mremap` | 25 | proc | 216 |
| `msync` | 26 | posix | 227 |
| `mincore` | 27 | posix | 232 |
| `madvise` | 28 | proc | 233 |
| `shmget` | 29 | ipc | 194 |
| `shmat` | 30 | ipc | 196 |
| `shmctl` | 31 | ipc | 195 |
| `dup` | 32 | fs | 23 |
| `dup2` | 33 | fs | 64006 |
| `pause` | 34 | posix | 64033 |
| `nanosleep` | 35 | proc | 101 |
| `mq_open` | 240 | ipc | 6.12 |
| `mq_unlink` | 241 | ipc | 6.12 |
| `mq_timedsend` | 242 | ipc | 6.12 |
| `mq_timedreceive` | 243 | ipc | 6.12 |
| `mq_notify` | 244 | ipc | 6.12 |
| `mq_getsetattr` | 245 | ipc | 6.12 |
| `getitimer` | 36 | proc | 102 |
| `alarm` | 37 | proc | 64010 |
| `setitimer` | 38 | proc | 103 |
| `getpid` | 39 | proc | 172 |
| `sendfile` | 40 | proc | 71 |
| `socket` | 41 | net | 198 |
| `connect` | 42 | net | 203 |
| `accept` | 43 | net | 202 |
| `sendto` | 44 | net | 206 |
| `recvfrom` | 45 | net | 207 |
| `sendmsg` | 46 | net | 211 |
| `recvmsg` | 47 | net | 212 |
| `shutdown` | 48 | net | 210 |
| `bind` | 49 | net | 200 |
| `listen` | 50 | net | 201 |
| `getsockname` | 51 | net | 204 |
| `getpeername` | 52 | net | 205 |
| `socketpair` | 53 | net | 199 |
| `setsockopt` | 54 | net | 208 |
| `getsockopt` | 55 | net | 209 |
| `clone` | 56 | proc | 220 |
| `fork` | 57 | proc | 64007 |
| `vfork` | 58 | proc | 64008 |
| `execve` | 59 | proc | 221 |
| `execveat` | 322 | proc | 281 |
| `exit` | 60 | proc | 93 |
| `wait4` | 61 | proc | 260 |
| `kill` | 62 | proc | 129 |
| `uname` | 63 | proc | 160 |
| `semget` | 64 | ipc | 190 |
| `semop` | 65 | ipc | 193 |
| `semctl` | 66 | ipc | 191 |
| `shmdt` | 67 | ipc | 197 |
| `msgget` | 68 | ipc | 186 |
| `msgsnd` | 69 | ipc | 189 |
| `msgrcv` | 70 | ipc | 188 |
| `msgctl` | 71 | ipc | 187 |
| `fcntl` | 72 | fs | 25 |
| `flock` | 73 | fs | 32 |
| `fsync` | 74 | fs | 82 |
| `fdatasync` | 75 | fs | 83 |
| `truncate` | 76 | fs | 45 |
| `ftruncate` | 77 | fs | 46 |
| `getcwd` | 79 | fs | 17 |
| `chdir` | 80 | fs | 49 |
| `fchdir` | 81 | fs | 50 |
| `rename` | 82 | fs | 64011 |
| `mkdir` | 83 | fs | 64012 |
| `rmdir` | 84 | fs | 64013 |
| `creat` | 85 | fs | 64030 |
| `link` | 86 | fs | 64026 |
| `unlink` | 87 | fs | 64014 |
| `symlink` | 88 | fs | 64016 |
| `readlink` | 89 | fs | 64015 |
| `chmod` | 90 | fs | 64020 |
| `fchmod` | 91 | fs | 52 |
| `chown` | 92 | fs | 64021 |
| `fchown` | 93 | fs | 55 |
| `lchown` | 94 | fs | 64022 |
| `umask` | 95 | abi | 166 |
| `gettimeofday` | 96 | proc | 169 |
| `getrlimit` | 97 | abi | 163 |
| `getrusage` | 98 | proc | 165 |
| `sysinfo` | 99 | proc | 179 |
| `times` | 100 | proc | 153 |
| `ptrace` | 101 | proc | 117 |
| `getuid` | 102 | posix | 174 |
| `syslog` | 103 | fs | 116 |
| `getgid` | 104 | posix | 176 |
| `setuid` | 105 | posix | 146 |
| `setgid` | 106 | posix | 144 |
| `geteuid` | 107 | posix | 175 |
| `getegid` | 108 | posix | 177 |
| `setpgid` | 109 | proc | 154 |
| `getppid` | 110 | proc | 173 |
| `getpgrp` | 111 | proc | 64017 |
| `setsid` | 112 | proc | 157 |
| `setreuid` | 113 | posix | 145 |
| `setregid` | 114 | posix | 143 |
| `getgroups` | 115 | posix | 158 |
| `setgroups` | 116 | posix | 159 |
| `setresuid` | 117 | posix | 147 |
| `getresuid` | 118 | posix | 148 |
| `setresgid` | 119 | posix | 149 |
| `getresgid` | 120 | posix | 150 |
| `getpgid` | 121 | proc | 155 |
| `setfsuid` | 122 | posix | 151 |
| `setfsgid` | 123 | posix | 152 |
| `getsid` | 124 | proc | 156 |
| `capget` | 125 | posix | 90 |
| `capset` | 126 | posix | 91 |
| `rt_sigpending` | 127 | posix | 136 |
| `rt_sigtimedwait` | 128 | proc | 137 |
| `rt_sigqueueinfo` | 129 | posix | 138 |
| `rt_tgsigqueueinfo` | 297 | posix | 240 |
| `rt_sigsuspend` | 130 | posix | 133 |
| `sigaltstack` | 131 | proc | 132 |
| `utime` | 132 | fs | 64031 |
| `mknod` | 133 | fs | 64023 |
| `personality` | 135 | posix | 92 |
| `statfs` | 137 | fs | 43 |
| `fstatfs` | 138 | fs | 44 |
| `getpriority` | 140 | posix | 141 |
| `ioprio_get` | 252 | posix | 31 |
| `ioprio_set` | 251 | posix | 30 |
| `setpriority` | 141 | posix | 140 |
| `sched_setparam` | 142 | posix | 118 |
| `sched_getparam` | 143 | posix | 121 |
| `sched_setscheduler` | 144 | posix | 119 |
| `sched_getscheduler` | 145 | posix | 120 |
| `sched_get_priority_max` | 146 | posix | 125 |
| `sched_get_priority_min` | 147 | posix | 126 |
| `sched_rr_get_interval` | 148 | posix | 127 |
| `mlock` | 149 | posix | 228 |
| `munlock` | 150 | posix | 229 |
| `mlockall` | 151 | posix | 230 |
| `munlockall` | 152 | posix | 231 |
| `vhangup` | 153 | posix | 58 |
| `pivot_root` | 155 | fs | 41 |
| `prctl` | 157 | abi | 167 |
| `arch_prctl` | 158 | proc | 64018 |
| `setrlimit` | 160 | abi | 164 |
| `chroot` | 161 | fs | 51 |
| `sync` | 162 | kernel | 81 | (`SYNC` answers 0 directly — every write already reached its storage (ramfs/ext2 write through))
| `settimeofday` | 164 | posix | 170 |
| `mount` | 165 | fs | 40 |
| `umount2` | 166 | fs | 39 |
| `reboot` | 169 | proc | 142 |
| `sethostname` | 170 | proc | 161 |
| `setdomainname` | 171 | posix | 162 |
| `gettid` | 186 | proc | 178 |
| `readahead` | 187 | fs | 213 |
| `setxattr` | 188 | fs | 5 |
| `lsetxattr` | 189 | fs | 6 |
| `fsetxattr` | 190 | fs | 7 |
| `getxattr` | 191 | fs | 8 |
| `lgetxattr` | 192 | fs | 9 |
| `fgetxattr` | 193 | fs | 10 |
| `listxattr` | 194 | fs | 11 |
| `llistxattr` | 195 | fs | 12 |
| `flistxattr` | 196 | fs | 13 |
| `removexattr` | 197 | fs | 14 |
| `lremovexattr` | 198 | fs | 15 |
| `fremovexattr` | 199 | fs | 16 |
| `tkill` | 200 | proc | 130 |
| `time` | 201 | proc | 64027 |
| `futex` | 202 | proc | 98 |
> Ops served: `WAIT`(0), `WAKE`(1), `REQUEUE`(3), `CMP_REQUEUE`(4), `LOCK_PI`(6),
> `UNLOCK_PI`(7), `TRYLOCK_PI`(8); `WAKE_OP`(5), `WAIT_REQUEUE_PI`(13), `CMP_REQUEUE_PI`(12)
> and `WAKE_BITSET`/`WAIT_BITSET` answer `ENOSYS`. The private spelling never resolves the
> destination word, so a NULL `uaddr2` on `REQUEUE` is served (`docs/notes/` §6.205).
| `sched_setaffinity` | 203 | abi | 122 |
| `sched_getaffinity` | 204 | abi | 123 |
| `epoll_create` | 213 | fs | 64028 | (legacy door; aarch64 has no number for it (`nr_aarch64.rs`))
| `getdents64` | 217 | fs | 61 |
| `getdents` (legacy) | 78 | fs | — (x86_64 only) |
| `set_tid_address` | 218 | proc | 96 |
| `semtimedop` | 220 | ipc | 192 |
| `fadvise64` | 221 | fs | 223 |
| `timer_create` | 222 | proc | 107 |
| `timer_settime` | 223 | proc | 110 |
| `timer_gettime` | 224 | proc | 108 |
| `timer_getoverrun` | 225 | proc | 109 |
| `timer_delete` | 226 | proc | 111 |
| `clock_settime` | 227 | posix | 112 |
| `clock_gettime` | 228 | proc | 113 |
| `clock_getres` | 229 | proc | 114 |
| `clock_nanosleep` | 230 | proc | 115 |
| `exit_group` | 231 | proc | 94 |
| `epoll_wait` | 232 | fs | 64029 |
| `epoll_ctl` | 233 | fs | 21 |
| `tgkill` | 234 | posix | 131 |
| `utimes` | 235 | fs | 64019 |
| `waitid` | 247 | proc | 95 |
| `add_key` | 248 | keys | 217 |
| `request_key` | 249 | keys | 218 |
| `keyctl` | 250 | keys | 219 |
| `inotify_add_watch` | 254 | fs | 27 |
| `inotify_rm_watch` | 255 | fs | 28 |
| `openat` | 257 | fs | 56 |
| `mkdirat` | 258 | fs | 34 |
| `mknodat` | 259 | fs | 33 |
| `fchownat` | 260 | fs | 54 |
| `futimesat` | 261 | fs | 64032 |
| `newfstatat` | 262 | fs | 79 |
| `unlinkat` | 263 | fs | 35 |
| `renameat` | 264 | fs | 38 |
| `linkat` | 265 | fs | 37 |
| `symlinkat` | 266 | fs | 36 |
| `readlinkat` | 267 | fs | 78 |
| `fchmodat` | 268 | fs | 53 |
| `faccessat` | 269 | fs | 48 |
| `pselect6` | 270 | fs | 72 |
| `ppoll` | 271 | fs | 73 |
| `unshare` | 272 | posix | 97 |
| `set_robust_list` | 273 | abi | 99 |
| `get_robust_list` | 274 | abi | 100 |
| `splice` | 275 | fs | 76 |
| `tee` | 276 | fs | 77 |
| `vmsplice` | 278 | fs | 75 |
| `utimensat` | 280 | fs | 88 |
| `epoll_pwait` | 281 | fs | 22 |
| `signalfd` | 282 | fs | 64024 |
| `timerfd_create` | 283 | fs | 85 |
| `fallocate` | 285 | fs | 47 |
| `timerfd_settime` | 286 | fs | 86 |
| `timerfd_gettime` | 287 | fs | 87 |
| `accept4` | 288 | net | 242 |
| `signalfd4` | 289 | fs | 74 |
| `eventfd2` | 290 | fs | 19 |
| `eventfd` (legacy) | 284 | fs | — (x86_64 only) |
| `epoll_create1` | 291 | fs | 20 |
| `dup3` | 292 | fs | 24 |
| `pipe2` | 293 | fs | 59 |
| `inotify_init1` | 294 | fs | 26 |
| `inotify_init` (legacy) | 253 | fs | — (x86_64 only) |
| `preadv` | 295 | fs | 69 |
| `pwritev` | 296 | fs | 70 |
| `recvmmsg` | 299 | net | 243 |
| `prlimit64` | 302 | abi | 261 |
| `kcmp` | 312 | proc | 272 |
| `name_to_handle_at` | 303 | fs | 254 |
| `open_by_handle_at` | 304 | fs | 254 |
| `syncfs` | 306 | fs | 267 |
| `sendmmsg` | 307 | net | 269 |
| `setns` | 308 | posix | 268 |
| `getcpu` | 309 | posix | 168 |
| `process_vm_readv` | 310 | proc | 270 |
| `process_vm_writev` | 311 | proc | 271 |
| `sched_setattr` | 314 | posix | 274 |
| `sched_getattr` | 315 | posix | 275 |
| `renameat2` | 316 | fs | 276 |
| `seccomp` | 317 | posix | 277 |
| `getrandom` | 318 | abi | 278 |
| `memfd_create` | 319 | fs | 279 |
| `membarrier` | 324 | abi | 283 |
| `mlock2` | 325 | posix | 284 |
| `copy_file_range` | 326 | fs | 285 |
| `preadv2` | 327 | fs | 286 |
| `pwritev2` | 328 | fs | 287 |
| `statx` | 332 | fs | 291 |
| `rseq` | 334 | sched | 293 |
| `pidfd_send_signal` | 424 | proc | 424 |
| `pidfd_open` | 434 | proc | 434 |
| `clone3` | 435 | proc | 435 |
| `openat2` | 437 | fs | 437 |
| `pidfd_getfd` | 438 | proc | 438 |
| `faccessat2` | 439 | fs | 439 |
| `process_madvise` | 440 | proc | 440 |
| `epoll_pwait2` | 441 | fs | 441 |
| `futex_waitv` | 449 | proc | 449 |
> This list carried `futex_wake`/`futex_wait` rows at **454/455** and then again, correctly, as
> `futex2_wake`/`futex2_wait` at the same two numbers - one pair named from the *operation*
> constants rather than from the syscalls. `FUTEX_WAIT`/`FUTEX_WAKE` are opcodes of the one
> `futex(2)` call (declared `usize` in `nr_x86_64.rs` for that reason), not numbers; 454/455 are
> `futex_wake`/`futex_wait` in Linux's own `syscall_64.tbl`, which is where the right names come
> from. The wrong pair is gone as of 2026-11-12 - found by running the mechanical completeness
> check below rather than by reading, which is what that check is for.
| `futex_requeue` | 456 | proc | 456 |
| `open_tree` | 428 | mount | 428 |
| `move_mount` | 429 | mount | 429 |
| `mount_setattr` | 442 | mount | 442 |
| `statmount` | 457 | mount | 457 |
| `listmount` | 458 | mount | 458 |
| `mseal` | 462 | proc | 462 |
| `fanotify_init` | 300 | fs | 262 |
| `fanotify_mark` | 301 | fs | 263 |
| `fchmodat2` | 452 | fs | 452 |
| `userfaultfd` | 323 | userfaultfd | 282 |
| `io_uring_setup` | 425 | io_uring | 425 |
| `io_setup` | 206 | fs | 0 |
| `io_destroy` | 207 | fs | 1 |
| `io_submit` | 209 | fs | 2 |
| `io_getevents` | 208 | fs | 4 |
| `io_pgetevents` | 333 | fs | 292 |
| `io_uring_enter` | 426 | " | " |
| `io_uring_register` | 427 | " | " |
| `sync_file_range` | 277 | fs | 84 |
| `futex2_wake` | 454 | proc | 454 |
| `futex2_wait` | 455 | proc | 455 |
| `fsopen` | 430 | fs | 430 |
| `fsconfig` | 431 | fs | 431 |
| `fsmount` | 432 | fs | 432 |
| `cleanup_after_kthread` | 999 | kernel | 999 | (the kernel's own kthread-cleanup hook, named by number so the ABI stays Linux-shaped; there is no Linux syscall at 999 on either machine's table)

### 1.1 Deliberately `ENOSYS` — refused, pinned

`user/tests/src/bin/misc/t-enosys.rs` walks these and asserts `ENOSYS`, plus a console
note printed once per number (`note_enosys`):

None of these three is refused any more: `fsopen`, `fsconfig` and `fsmount` are **served**
(§1.0 carries their rows), so what follows is one genuine refusal and the three served calls
recorded here for their history.

| Syscall | Number | Why refused | Prerequisite to serve |
|---|---|---|---|
| `fspick` | 433 | **`ENOSYS`**: what it picks a mount for is reconfiguration, and no filesystem here can be reconfigured | the gap named; needs per-filesystem reconfigure support first |
| `pkey_alloc`/`pkey_free`/`pkey_mprotect` | 330/331/329 | **`ENOSYS`**: Linux runs these only when built with `CONFIG_X86_INTEL_MEMORY_PROTECTION_KEYS` ([pkeys(7)](https://www.man7.org/linux/man-pages/man7/pkeys.7.html): "available only if the kernel was configured and built with" it), and this kernel has no PKU: `CR4.PKE` is never set, no PTE carries a protection-key field and there is no per-task `PKRU`. Measured on Linux 7.3.4 first (`pkey.c/pkey2.c/pkey3.c/pkey4.c/pkey5.c`): 15 keys on that machine numbered from 1, `ENOSPC` at the sixteenth, `pkey_free` of an unallocated key is `EINVAL`, `PKEY_DISABLE_ACCESS`/`_WRITE` are 1/2 and combining them is served, `pkey_mprotect(key=-1)` is `mprotect`'s own path, a bad key is `EINVAL`, and — the measurement that decides this row — **the protection is real**: memory mapped under a `PKEY_DISABLE_ACCESS` key faults a touching child with `SIGSEGV` on that host | which flags this machine has, then `CR4.PKE`, a per-task `PKRU` saved and restored with the context, and a protection-key field in the page tables — and any subset of that is a promise the key will not keep. Serving the calls while keys enforce nothing is the failure `AGENTS.md` §3.2 names: a caller that tagged its enclave and got a 0 would trust a boundary that is not there |
| `cachestat` | 451 | **`ENOSYS`**: it reports what the **page cache** holds for a byte range — resident, **dirty**, **under writeback**, **evicted** and **recently evicted** pages ([cachestat(2)](https://www.man7.org/linux/man-pages/man2/cachestat.2.html)) — and this kernel has no page cache. It has a set-associative **block** cache (`src/vfs/ext4/cache.rs`, keyed on `block % CACHE_SETS`, write-through), so it could answer *resident* by mapping an offset to a physical block and asking `Cache::ready`; but `nr_dirty`/`nr_writeback`/`nr_evicted`/`nr_recently_evicted` would be permanent zeros, and the eviction pair is **relative to the previous call on the same fd** (measured, `cs3.c`: two calls both `0`, a second fd also `0`), so the fields are a per-descriptor delta this kernel has no record of. Measured on Linux 7.3.4 (`cs.c/cs2.c/cs3.c`): a file whose 16 pages are resident reads `nr_cache=16` and `0` for the rest, an untouched file reads all zeros, `off`/`len` need not be page-aligned, `NULL` range or stat is `EFAULT`, a bad descriptor `EBADF`, and **`flags` must be 0** — every nonzero word, including the documented `CACHE_STAT_F_ALL`, is `EINVAL` | an eviction and writeback accounting layer: a residency answer per page, a dirty-page count, a writeback-in-flight count, and a per-descriptor record of what was evicted since that descriptor last asked. Answering the four counters `0` forever is not neutral — a memory-pressure daemon reads "nothing is dirty, nothing was evicted" and draws the opposite conclusion from the truth, which is the failure `AGENTS.md` §3.2 names |
 secret memory: the pages must be absent from the kernel's own direct map, and this kernel keeps one identity map it does not walk per page; measured on Linux 7.2.11 first — `0600` file, no `FD_CLOEXEC`, size fixed once, `MAP_SHARED` only, `PROT_EXEC` `EACCES`, `pread` `ESPIPE`, inherited by a child (item 131, §8.4) | a per-page direct-map carve-out (remove + restore around a page-table walk), plus `SECRETMEM` accounting in `/proc/meminfo`, the fixed-once size / shared-only / no-exec / no-coredump rules, and `t-secretmem` as the pin |

> **Every family that was on this table has since moved out of it** — what
> remains is `memfd_secret` (447), the `pkey_*` trio (329–331, whose protection is a
> hardware fact this kernel does not have), `fspick` (433) and the four
> mount-context numbers (430–433), each with its prerequisite written beside it. `keyctl` (250): the
> kernel keyring is
> served (`add_key` 248, `request_key` 249, `keyctl` 250 on x86_64; 217/218/219 on
> aarch64), pinned by `t-keyctl`, written up as item 113 with the measured shape in
> `docs/notes/06-process-management.md` §6.30. `fanotify_init` (300)/`fanotify_mark`
> (301): the notification class is served (262/263 on aarch64), pinned by `t-fanotify`,
> written up as item 114 and `docs/notes/03-filesystem.md` §3.9. The three `io_uring`
> numbers (425/426/427) moved out the same way: the ring is served for its measured
> synchronous subset, pinned by `t-io-uring`, written up as item 115 and
> `docs/notes/06-process-management.md` §6.32. `userfaultfd` (323/282) moved out
> the same way: the fault-to-a-message shape is served for its measured subset
> (`UFFDIO_API`/`REGISTER` in `MODE_MISSING`/`COPY`/`ZEROPAGE`/`WAKE`/
> `UNREGISTER` and one record per `read`), pinned by `t-userfaultfd`, written up
> as item 116 and `docs/notes/06-process-management.md` §6.33. `rseq` (334/293)
> moved out the same way: the legacy 32-byte registration is served (ids,
> register/unregister/re-register with the measured errors, fork inheritance,
> thread/exec clearing) and the clock does not preempt a task inside an armed
> critical section, pinned by `t-rseq`, written up as item 120 and
> `docs/notes/06-process-management.md` §6.35. What stays refused in the
> `fanotify` family now is only the shapes it does not serve (the content classes
> and the mount/filesystem scopes), each by name; `memfd_secret` (447) is the one
> number left whose honest answer is `ENOSYS`, pinned by `t-enosys`.

### 1.2 Served with a named sub-gap

Not refusals, not wrong answers: the call is real and one documented corner of Linux's contract
is not. Each is tracked in its phase section; the list is here so it is countable.

| Syscall | Sub-gap | Where |
|---|---|---|
| `rt_sigqueueinfo` / `sigqueue` | real-time signals `32..=64` are fully queued (stage C: every copy delivered FIFO with its own `si_value`), and the queue's bound is Linux's: the quantity is the **target user's** queued total and the limit is the target's `RLIMIT_SIGPENDING`, `sigqueue` answering `EAGAIN` at it where `kill`/`tgkill` drop the copy and answer 0. The storage is the per-task ring, so the resource's *default* is the ring's size rather than Linux's `max_threads / 2`, and raising the limit past the ring buys no room — the one bounded corner, named | `docs/notes/` §2.3 |
| `socket` | **every raw door asks `CAP_NET_RAW` first** (landed 2026-10-12; the door itself is served as before). Measured on the host with `docs/notes/probes/probe_rawip.c`, a caller that dropped to an unprivileged id: `SOCK_RAW` with ICMP, with TCP and with a protocol number nothing has are all `EPERM`, and `AF_PACKET` is `EPERM` for both its types — so the capability is asked **before** the protocol is judged, and a caller cannot read the ordering off one refusal. **Whose namespace it is asked *of* was corrected on 2026-10-18** (`docs/uapi/` §5.1 item 43): Linux asks `ns_capable(sock_net(sk)->user_ns, CAP_NET_RAW)` — the **network namespace's** owner — of `AF_PACKET` and of `AF_INET`'s `SOCK_RAW` alike, where this kernel asked the caller's own effective set; a caller inside a bare user namespace, holding the whole set *in it*, was served both where Linux refuses both, and is served both here only once it has a network namespace of its own (`docs/notes/probes/probe_ns_owner.c` for one door, `docs/notes/probes/probe_rawip_ns.c` for the other, Linux 7.2.9). A root caller is privileged over the machine's own network namespace, so no guest answer moved | `t-caps` (both machines) · `t-ns-net`'s raw-door section (both machines) |
| `mknod` / `mknodat` | **a device node asks `CAP_MKNOD`** (landed 2026-10-17), in Linux's place in the order — after the type, the name, the name's existence (`EEXIST`) and the directory's writability (`EACCES`) — so exactly `S_IFCHR`/`S_IFBLK` ask and only they are refused: `S_IFREG`/`S_IFIFO`/`S_IFSOCK` nodes are served to a caller holding nothing, and so is the character node whose `dev` is `0` (the whiteout overlayfs spells that way, and the exception is the character type's alone). The corner: Linux's `capable(CAP_MKNOD)` is the **initial** user namespace, and this kernel asked the caller's own — so a caller that had entered a user namespace was served here where Linux refuses. **Closed 2026-10-17** (`docs/uapi/` §5.1 item 38): `Credentials::capable` is the initial-namespace question now, and `mknod` is one of the four gates that ask it (`fileattr_set`'s immutable bit, `reboot` and `syslog` are the others), with the three shapes the model still cannot express named in §5.2 (`crates/cred`, §6.3, measured in `probe_mknod_userns.sh` and `docs/notes/probes/probe_capable_scope.sh`) | `t-mknod`'s capability section (both machines), `docs/uapi/` §5.2 |

| `uname` | **private protocol on an armed boot only.** A kernel launched with `mpos.diskstat` on its command line — which nothing but `cargo xtask test` ever writes, and only when the sweep stages `t-diskbench` — answers `release` with `0x6d706f7300000001` (`abi::DISKSTAT_OSRELEASE_MAGIC`) and `version` with live per-disk counters as `#1 <name>:<reads>:<writes>,…`. An ordinary boot answers Linux's shape. The word is disclosed here because it is ABI-visible: no real kernel's osrelease is a number, so no caller can collide with it, and there is no other door for these counts (`/proc/partitions` is column-parsed by tools; this kernel has no sysfs attribute store). Pinned by `t-diskbench`'s cold/warm device-read claims (§10.5) | `docs/notes/` §10.5 |
| `mmap` | `MAP_HUGETLB` is `ENOMEM` (an honest refusal); `MAP_HUGETLB` backing is the missing half | §3 below |
| `madvise` | `MADV_FREE` and a shared mapping's cross-process drop are deliberate no-ops | `docs/notes/` §5.2 |
| `process_madvise` | served on a measured contract, with the pidfd family's four-advice boundary: the answer is the **byte count**, the refusal order is flags → `vlen` → the whole iovec array → the pidfd → the task → second authority → the vocabulary (each with Linux's errno, `probe4.c`–`probe8.c`), and only `MADV_WILLNEED`/`COLD`/`PAGEOUT`/`COLLAPSE` cross a process boundary — everything else, `MADV_DONTNEED` included, is `EINVAL` **before** `CAP_SYS_NICE` is asked. Three corners are named, not promised: another process's mapping is answered from the argument shape alone (no cross-address-space range query, so a cross-range hole is invisible), `MADV_COLLAPSE` across a process is `EOPNOTSUPP` (there is no huge-page pool to collapse into), and the call inherits `madvise`'s two divergences (`100`/`101` answer `EINVAL` where Linux asks `EPERM`; a plain `madvise` over an unmapped range answers `0` here where Linux answers `ENOMEM`) | `docs/notes/` §6.28 |
| `posix_fadvise` | recognised advices are accepted as the no-ops they are (this kernel prefetches nothing) | `docs/notes/` §12.1 |
| `vhangup` | with a controlling terminal it answers `EOPNOTSUPP`: the tty re-init + `EIO` hang-up is not implemented | `docs/notes/` §12.2 B4 |
| `getpriority` / `setpriority` / `sched_setattr` | the `nice` round-trips truthfully but carries no scheduling-weight effect | `docs/notes/` §12.2 B5/B5b |
| `setxattr` family | **`user.*` is served on the memory filesystems** (`ramfs`/`tmpfs`): the store, both probes, `ERANGE`, `ENODATA`, `EEXIST`/the replacement rules (both flags bits together follow the attribute's existence rather than `EINVAL`), the 64 KiB value cap (`E2BIG`), the 255-byte name, the NUL-terminated list encoding, the per-kind rules (files, directories and unix sockets keep attributes; a FIFO, a device node and a symlink refuse a set with `EPERM`), the `l`/`f` forms, and the empty value; `system.*` and unknown namespaces answer `EOPNOTSUPP`, and so do `security.*`/`trusted.*` (named divergence: no LSM, no per-caller visibility); `user.*` is **served on `ext4`** too now (item 374): the inode's extra area, or - when the set no longer fits it - a block of its own named by `i_file_acl`, with the block's `metadata_csum` checksum and per-entry hashes; an attribute set too large for one block is `ENOSPC` - and that is Linux's own answer, measured: `h_blocks > 1` is not a valid format (libext2fs answers `EXT2_ET_EA_NO_SPACE`, `e2fsck` rejects `h_blocks = 2`; item 377, §3.52e) - and a 128-byte inode keeps every attribute in that block; on a volume that advertises `ea_inode` a value no block holds lives in a hidden inode of its own (mode 0600, `EA_INODE|EXTENTS`, the value's CRC in its atime, shared with another attribute when a value hashes equal and still compares equal - the mount keeps Linux's bounded in-memory index for that (item 400, §3.75) - and its data sectors charged to the parent - item 375, §3.52c; an attribute's storage is given back when its inode is deleted, and a block or hidden inode named by several inodes (`h_refcount`/the EA count) is released by that count - item 376, §3.52d); on ext4 a `set` also names a commit point - the new storage is written back and the device flushed before the record naming it, and the record before the old storage is released (five device writes for a block-backed set, eight when a hidden inode is made, where the deferred write-back previously issued none), so a crash at any write leaves the old value or the new one and never a record naming storage that did not land (item 379, §3.54); a batch larger than the log's free range is committed as several transactions, each checkpointed before the next opens, and only an uncovered tail is written direct, so a crash between them leaves the chunks that were checkpointed (item 388, §3.63). A filesystem with no store (`procfs`, `devfs`) keeps `EOPNOTSUPP` for a sound request — measured on Linux first, three further divergences named in §3.15 | `docs/notes/` §3.15 |
| `ptrace` | `PTRACE_PEEKTEXT`/`PEEKDATA`/`PEEKUSER` follow the **raw syscall** shape: the word is written through the `data` pointer and the call returns `0` (the libc wrappers turn that into the word the man page describes); `PTRACE_POKE*` keep their value in `data`; `PTRACE_GET_SYSCALL_INFO` reports the size the stop *has* - 24 at `NONE` (through `arch`), 80 at `ENTRY` (through `args`), 33 at `EXIT` (through `is_error`) - and truncates a shorter buffer rather than refusing it, so a tracer's startup probe compares against the size `strace` expects. `PTRACE_EVENT_SECCOMP` stop delivered for a `SECCOMP_RET_TRACE` call when the tracer set `PTRACE_O_TRACESECCOMP` (event 7, data half in `GETEVENTMSG`); a `PTRACE_SETREGS` at that stop *or* at an ordinary `PTRACE_SYSCALL` entry stop rewrites the number and arguments the call runs with, the `-1` sentinel included — it *cancels* the call (`-ENOSYS`, no side effect) rather than replacing it, and a filter judges the number the tracer wrote rather than the one the program asked for; a write at the *exit* stop is a no-op (`getpid` → `getppid`, the cancel, and the exit no-op all measured on Linux first); `PTRACE_SINGLESTEP` runs **one instruction** and stops again (`RFLAGS.TF` on x86_64, `SPSR_EL1.SS` on aarch64, through `hal::STEP_BIT`): the `#DB` it raises is the tracer's stop, signed `SIGTRAP`, and every non-step resume clears the bit; `PTRACE_SETSIGINFO` validates then `EOPNOTSUPP` (no siginfo carried through a stop); `PTRACE_SEIZE`/`PTRACE_INTERRUPT` are served — `SEIZE` writes the link without stopping the tracee and takes the `PTRACE_O_*` word in its `data` (an unknown bit is `EIO`, measured; `SETOPTIONS` answers `EINVAL` there), `INTERRUPT` asks a running seized tracee to stop at its next syscall boundary and reports `SIGTRAP` carrying `PTRACE_EVENT_STOP` (`status >> 8 == 0x8005`), `INTERRUPT` on a merely `ATTACH`ed tracee is `EIO` and on an untraced one `ESRCH`, and a child auto-attached from a seized parent is born in the same event-stop shape; `PTRACE_LISTEN` is served for a tracee in a **group stop of a seized tracee** and the two refusals are distinct: `ESRCH` for one that is running, `EIO` for one merely `ATTACH`ed, while a `SEIZE`+`INTERRUPT` stop is served like a group stop; a stop signal arriving while listening is held (`waitpid(WNOHANG)` stays 0) and `SIGCONT` ends it with an event stop (`status >> 8 == 0x8005`) while the tracee stays stopped, and a seized tracee's group stop reports `0x8013` where an `ATTACH`ed one reports `0x13`; a **fault** stops for its tracer on both machines (the signal-delivery-stop Linux gives a crash handler, `fault_stop`), with the register file live at that stop — a `PTRACE_CONT` naming the fault's signal releases it to the **program's own handler**, which runs at the faulting instruction on that one resume, and a resume with signal 0 drops it and leaves the tracee alive; the `siginfo_t` the handler then reads is the fault's own `si_code`/`si_addr`, not an `SI_USER` record naming the tracer. Three stop shapes a tracer's state machine depends on, measured on Linux first and pinned by `t-ptrace-exec` (§6.121): an **exec event** answers `PTRACE_GETEVENTMSG` with the **former tid** and `PTRACE_GET_SYSCALL_INFO` with **NONE** (not the in-flight entry); an **exit stop exists only paired with its entry stop** (a call entered while the tracee was not armed produces no lone exit), with the legacy (no-`TRACEEXEC`) plain `SIGTRAP` delivered **after** that exit stop as Linux orders it; and `PTRACE_INTERRUPT` on an **already-stopped** tracee reports `PTRACE_EVENT_STOP` at once rather than at a boundary it has not reached | `docs/notes/` §8.2, §6.121, `07-chromium-analysis.md` §4, §4v, §4z, §12.1 A7; `t-ptrace-exec` |
| `unshare` / `setns` | **MNT served at step 1** — `unshare(CLONE_NEWNS)` copies the caller's mount table (`t-ns-mnt`: child mounts invisible to parent, parent's later mounts invisible to child, umount peels only the copy, and `/proc/mounts` + `/proc/self/mountinfo` render *the caller's* table rather than the machine's); UTS served; privilege is asked **before** the kind (Linux's order), so a caller without `CAP_SYS_ADMIN` hears `EPERM` for *any* namespace word and only a capable one learns that CGROUP is `EOPNOTSUPP` (USER, served since 2026-10-16, is the one namespace bit the capability gate does not cover); `clone(CLONE_NEWNS|CLONE_NEWUTS)` copies that kind into the new child (`t-clone`, `t-ns-mnt`), as does `clone` for every other served kind (PID, NET and USER below), while cgroup is refused whole and IPC is served through **all three doors** - `clone(CLONE_NEWIPC)` starts the child in a namespace of its own and leaves the creator's alone, measured, and pinned in `t-ns-ipc` (`t-clone` pins the one kind left refused); **`CLONE_NEWPID` is served by all three calls** (`t-ns-pid`), and it is the one kind whose subject is a *number*: `unshare(CLONE_NEWPID)`/`setns(fd, CLONE_NEWPID)` renumber the caller's **children** and not the caller (its `getpid` is unchanged, and `/proc/<its number>` still names it), the first child is pid 1 to itself with `getppid` 0 (its parent stayed outside), and that child is still visible to the parent under the number the parent's own namespace gives it - a task is a member of every namespace from the root down to its own. The other half is what keeps renumbering from being a footgun: **every pid a caller writes and every pid it is handed back is read in the caller's namespace**, so `kill`/`tgkill`/`rt_sigqueueinfo`/`wait4`/`waitid`/`setpgid`/`getpgid`/`getsid`/`setsid`/`ptrace`/`process_vm_readv`/`writev`/the priority, affinity and robust-list pairs/`capget`/`capset`/`timer_create`'s `SIGEV_THREAD_ID`/`TIOCSPGRP`/`TIOCGPGRP`/`F_GETLK`'s `l_pid` all translate, and a number that names nothing there is `ESRCH` (or `ECHILD` for `wait`) rather than whichever task wears that slot - the difference between a correct program in a namespace and a program that signals the machine's init. The **answers** translate too, which was item 107's finding (§6.27): `fork`/`vfork`/`clone`/`clone3`'s return value, `wait4`'s return value and `waitid`'s `si_pid` are the child's number in the **caller's** namespace (`t-pid-numbers`, `t-fork-answer` - the fresh-namespace loop whose numbers cross the live slots), while `CLONE_PARENT_SETTID` stores that same number in the parent's word and `CLONE_CHILD_SETTID` stores the child's number in its **own** namespace - deliberately not the same number for a `CLONE_NEWPID` child. **The task a namespace is spoken for by has rules of its own** (`t-ns-pid` holds all of them), and so does the pid namespace's **own creation rule**: its caller's namespace must be the one its children would go to, so a process makes one only **once** - a second `unshare(CLONE_NEWPID)` and a `clone(CLONE_NEWPID)` after one are `EINVAL`, and a *sealed* namespace (its init has exited) answers `ENOMEM` to any task creation, a thread's included (all measured): its own members cannot end it - a sibling's `kill(1, SIGKILL)`, `SIGTERM`, `SIGSEGV` and `SIGBUS` all answer **0** and leave it alive, because the check is on delivery and not on permission - while a signal it has installed a **handler** for is delivered like any other, and a SIGKILL from an **ancestor** namespace lands where a member's could not; and its death takes the namespace with it, SIGKILLing every task it speaks for, nested namespaces included (measured, and `t-ns-pid` holds a nested one: the task two levels down dies too, which is what a membership test reading only "the namespace this task is in" fails). A kernel raise *instead of* an event is a sender like any other here (an `alarm` an init armed itself is discarded), while a **synchronous fault** ends it - the arch's fault handler does that itself when the disposition is default. `/proc` follows the reader: a `/proc/<n>` directory exists for the numbers *the reader's* namespace gives, `stat`/`status` print those same numbers (`Pid:`/`Tgid:`/`PPid:`), while the `NS*` fields carry the **chain** the task is known by - `NStgid`/`NSpid`/`NSpgid`/`NSsid` list it outermost first, so a task one namespace in reads `NSpid:\t4231\t1`, a task two namespaces in reads three - its own namespace's `1` last, the same line from either side (`t-ns-pid`) - and a machine's task reads one number, the same line for every reader (`t-ns-pid`, measured) and `/proc/<pid>/ns/pid` names the namespace the task **is in** while a `setns` against it moves the one its children go to (Linux's `pidns_get`/`pidns_install` asymmetry). **`CLONE_NEWNET` is the fourth kind**: `clone(CLONE_NEWNET)` gives the child a stack of its own - `lo` alone, up and carrying `127.0.0.1/8`, and a port space the machine's cannot see. `t-ns-net` holds the pair: the child binds a listener on its own loopback and connects to it, while the very port it holds is free in the parent's namespace and a connect to it there is refused; `ip link set eth0 up` inside answers `ENODEV` (a namespace has no wire, and this kernel has nowhere to move one), `ip link set eth0 netns N` **moves it**: the device leaves with its name, MTU, MAC and ifindex and arrives **down and unconfigured**, because an address belongs to the namespace rather than to the device - measured on Linux first, and `t-ns-net` walks the whole round trip and the return trip (it is the machine's only NIC, so the pin restores it before it asserts anything), and an `RTM_NEWADDR` naming `lo` answers `EOPNOTSUPP` - which is *why* the namespace's loopback is born addressed rather than born empty as Linux's is. **`unshare(CLONE_NEWNET)` and `setns(fd, CLONE_NEWNET)` are served** - both move the *caller*, Linux's rule for this kind and the opposite of PID's - and **a socket remembers the stack it was made in** (`net`'s handle map), so the consequences are Linux's: a socket bound before the move still answers its own port after it, a child cloned with the flag keeps its inherited descriptors working against their own stacks, and a descriptor handed over by `SCM_RIGHTS` arrives intact across a namespace boundary and answers the *sender's* address (`t-ns-net` holds all three). What is left of this kind is outside the socket table: a vsock stack stays machine-wide - which is Linux's own shape rather than a gap (its port table is machine-global too: the same port is `EADDRINUSE` in a second namespace, while a fresh one binds), so what is named there is a transport question this host cannot ask. `AF_UNIX` is the family the measurement moved the other way: its **abstract** names belong to the namespace of the socket that holds them (one namespace's name is `ECONNREFUSED` in another, the same name binds again there, and it is the *socket's* namespace rather than the calling task's), while a **path** name is not namespaced at all and crosses both ways (`t-ns-net` holds all five claims; `docs/notes/` §6.3). **`CLONE_NEWTIME` is the fifth kind, and its subject is a *clock***: `unshare(CLONE_NEWTIME)` and `setns(fd, CLONE_NEWTIME)` both replace the caller's `time_ns_for_children` and **never move the caller** - its own `/proc/self/ns/time` is unchanged and its own readings never move - so what is armed is the namespace its *children* are made in. The offsets are written through `/proc/<pid>/timens_offsets` (the *children's* slot's file, mode `0644 root:root`, two lines `monotonic <sec> <nsec>` / `boottime <sec> <nsec>` in either order, a partial write leaving the other clock alone, and `EINVAL` for an unknown clock name, a field outside `0..1e9` or an empty write), and they **freeze** the instant anything enters the namespace - `EACCES` from the first task onwards, which is why a caller's order is unshare, write, fork. What the offsets move is the four uptime readings - `MONOTONIC`, `MONOTONIC_RAW` and `MONOTONIC_COARSE` through the monotonic offset, `BOOTTIME` through its own - and **nothing else**: `REALTIME`, `TAI` and the two cputime clocks are untouched, because a certificate's validity must not shift because a namespace wanted an earlier uptime. `clone(CLONE_NEWTIME)` is not a door on any kernel: the bit is `0x80`, entirely inside the low byte `clone(2)` reads as the exit signal, so the number a caller can actually pass (`0x91`) is refused `EINVAL` as a *signal* and not as a namespace (`t-ns-time` holds all of this in 46 claims, and a machine that has never unshared reads two zero lines and refuses the write). A *thread* cannot be given a namespace of its own here, and the word says so instead of dropping the flag: `CLONE_THREAD|CLONE_NEWPID` is `EINVAL` (`clone(2)`'s own ERRORS list calls that pair invalid - "CLONE_NEWPID and one (or both) of CLONE_THREAD or CLONE_PARENT"), and `CLONE_THREAD` with a namespace this kernel *can* give a process (`CLONE_NEWNS`/`CLONE_NEWUTS`) is `EOPNOTSUPP` - Linux serves that pair, `sched::spawn_thread` cannot (a thread copies its process's namespaces by reference), and until this rule the flag was accepted and silently ignored (`t-clone` holds both). Named gaps: nested namespaces are pinned two levels deep for the *numbers* now (`t-ns-pid`, 2026-10-15); **`setns(fd, nstype)` joins by descriptor** — a mount or UTS namespace from `/proc/<pid>/ns/<kind>` is joined **by reference** (mounts made afterwards are seen by every member of that namespace, and the caller's root moves to the namespace's root; Linux's `mntns_install`), `nstype` must be 0 or exactly the descriptor's kind (a sibling's bit, two bits and a non-namespace word are all `EINVAL`, measured), a descriptor that is not a namespace is `EINVAL` and a number that names nothing is `EBADF`, and `CAP_SYS_ADMIN` is asked **after** those (the same order a host answers in); `/proc/<pid>/ns` lists **all ten names** now - `cgroup` landed last (2026-10-25) with the tree it views (`src/vfs/cgroupfs.rs`), the eighth and final kind of `namespaces(7)`; the six thread-group flags are Linux's too — `CLONE_FS` and `CLONE_FILES` **split** the caller's own slot (a copy of the filesystem context and of the descriptor table, so a thread that unshared stops sharing its `chdir` and its `close` with its process, where without the unshare both reach it), `CLONE_SYSVSEM` **splits** the caller's undo list, carrying the records it already had (measured: a process that records a `SEM_UNDO` adjustment, unshares and exits still has it applied - `docs/notes/` §6.14), and `CLONE_VM`/`CLONE_SIGHAND`/`CLONE_THREAD` are `EINVAL` **once a sibling exists** where all six are `0` for a single-threaded caller (measured, one child per flag, `t-unshare-fs`). **The user namespace's translation reaches `stat` as well as the `getuid` family** (2026-10-16): `stat`/`fstat`/`fstatat`/`statx` report `st_uid`/`st_gid` as the stored owner mapped through the **reader's** namespace, so a file created before an `unshare(CLONE_NEWUSER)` reads the stored id under the machine map and the inside id under the new one, and `statx` agrees with `stat` (`t-ns-user`). **Entering a user namespace is itself the grant** (2026-10-16): `unshare(CLONE_NEWUSER)` and `setns(fd, CLONE_NEWUSER)` hand the maker the full effective, permitted and **bounding** sets with nothing inheritable - measured across all four doors on Linux, so a caller that clears its capabilities first reads them back the instant it is in a namespace it made, and a `unshare(CLONE_NEWNS)` that needs `CAP_SYS_ADMIN` then succeeds (`t-ns-user`); and `clone(CLONE_NEWUSER)` makes a child born already inside a namespace of its own (the overflow id until its map is written, the full set at birth), a word carrying `CLONE_NEWUSER` lifting the capability gate for the other kinds beside it (`t-ns-user`, §6.3); and a socket's `ucred.pid` is rendered through the **reader's pid namespace** (`pid_vnr`'s rule: a peer inside reads its number there, one in an ancestor reads `0`, `t-ns-pid`); and the **netlink/uevent family's own `ucred`** is Linux's too (2026-10-16): its `uid`/`gid` render through the reading task's user namespace - the kernel's own synthetic zero record included, so a listener that recognises kernel origin by `uid 0` is in the machine namespace - while its `pid` is the *sender's* number in the sender's own pid namespace, resolved once at send, which is also the port id a zero-`nl_pid` bind prefers (`t-uevent`, §6.3). **`CLONE_NEWIPC` is the seventh kind, and its subject is the four tables `ipcs` lists** (2026-10-23; `t-ns-ipc`, 28 claims run against a real kernel first, `docs/notes/` §6.16): `unshare(CLONE_NEWIPC)` and `setns(fd, CLONE_NEWIPC)` both move the **caller**, and all four families move together - the POSIX message queues and SysV's segments, semaphore sets and message queues. An id from the namespace left behind answers `EINVAL` (not `ENOENT`, `EIDRM` or a stale object), a **key** resolves only inside its own namespace (the same key makes a new object there), and the number an object is known by **restarts at 0** in a fresh namespace - so one number can name two objects, which is why the pin compares live objects and their contents rather than numbers. `/proc/sysvipc/*` is the **reader's** view (a queue of the namespace left behind has no row inside), a `fork` stays where its parent is, and `setns` back makes the first namespace's objects live again and the second's stop resolving; `/proc/<pid>/ns/ipc` reads `ipc:[<number>]` and is joinable like every other kind's. **`CLONE_NEWCGROUP` is the eighth and last kind** (2026-10-25; `t-ns-cgroup`): the one namespace whose state is the *view-root* a task's group path renders from plus the number it was minted - it has no kernel tables behind it, but it is an object like every other kind's. `unshare(CLONE_NEWCGROUP)` and `setns(fd, CLONE_NEWCGROUP)` both move the caller's view-root to the group the caller (or the descriptor's maker) is in, so `/proc/<pid>/cgroup` - served on both per-task directories now - renders `0::/` where it rendered `0::/grp`, a `fork` inherits the view, and the identity (`/proc/<pid>/ns/cgroup`, `cgroup:[<number>]`) moves with it and is the namespace's own - a second `unshare(CLONE_NEWCGROUP)` from the same group is a second namespace, as on Linux (measured: two unshares from one group read two `ns_common.inum`s and a fork reads the second, `docs/notes/probes/probe_cgroup_ns_identity.c`); the tree the writes reach is still the machine's one hierarchy, so a group made inside the namespace is a real group outside it. The named divergence: the **mount** still shows the machine's whole hierarchy inside the namespace, where Linux re-roots the mount to the view's subtree (`docs/uapi/` §3's cgroupfs row). The tree itself - the nine files, the membership moves, the removal rules - is the `cgroup2` mount type's (`t-cgroupfs`) | `docs/notes/` §6.3, §6.6 |
| `pivot_root` | `chroot(2)` is now per-process — the task carries its own root and the path walk jails to it (`t-chroot`); `pivot_root(2)` and `MS_MOVE` still act on the single global mount table, which *is* Linux's answer with one mount namespace, and only become per-process with `unshare(CLONE_NEWNS)` | `docs/notes/` §6.3 |
| `process_vm_readv` / `writev` | served for the address transfer, and now gated by `ptrace_may_access` — a caller must share a uid with the target (or hold `CAP_SYS_PTRACE`) and the target must be dumpable. Linux's group-id comparison and its LSM hook are not modelled | [05-work-list.md §5.1 item 4](05-work-list.md) |
| `/proc/<pid>/maps` | served; a file-backed image's line and a private file mapping's line name the file and the byte offset (item 177 makes that mapping a faulting one, and the offset column is the **byte** offset — `00001000` for 4096, as Linux prints it — not `vm_pgoff`); the permission column is the **grant** (`PROT_NONE` is `---p`, where the VMA's own `READ` bit means "present"); `smaps` is served too (each record's header *is* this line; `Pss`/`Pss_Dirty`/`Private_Dirty` are `Rss` and `Shared_*` zero, since no mapcount, dirty bit or page cache exists here); `numa_maps` **is** written (one line per mapping in `maps` order: the start, the `default` policy, and this kernel's own fields `anon=`, `dirty=`, `active=`, `N0=`, `kernelpagesize_kB=` — `mapped=`/`mapmax=` are the named absences, §15.81, `t-numamaps`); `smaps_rollup` is, and pinned (`t-smaps-rollup`) | `docs/notes/` §7.4, §R.6; 05-work-list.md §5.1 item 54 |

---
