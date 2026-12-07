# Modules

One document per module, mirroring the source tree.

The docs above this directory answer different questions, and a module page
does not repeat them:

| Question | Where it is answered |
|---|---|
| What is this project, and how do I build it? | `README.md` |
| What is planned, and where does it stand? | `docs/ROADMAP.md` |
| *Why* is the code like this — the measurement, the lesson? | `docs/notes/` (via `docs/notes/index.md`) |
| What are the modules and what may call what? | `docs/ARCHITECTURE.md` §2/§3 |
| What does userspace see, and is it served? | `docs/uapi/` |
| **What does one module own, and how is it structured?** | the page in this directory |

## The pages

| Module | Home | Owns |
|---|---|---|
| [board](board.md) | `src/board/` | this machine's boot wiring, devices and milestone checks; the steps every port's `init` runs |
| [boot](boot.md) | `src/boot/` | the handoff record and the command line the loader leaves behind |
| [console](console.md) | `src/console.rs`, `src/logging.rs` | the kernel log ring, the wire(s) it reaches, and the move onto the framebuffer |
| [drivers](drivers.md) | `src/drivers/` | device discovery (PCI/MMIO), the virtio transports and their devices, and the `/dev` node set |
| [mm](mm.md) | `src/mm/` | physical frames, the slab heap, mapping plans, the ELF loader |
| [net](net.md) | `src/net/` | smoltcp over the device seam, the socket registry, AF_INET/AF_UNIX/AF_PACKET/netlink/vsock |
| [sched](sched.md) | `src/sched/` | tasks: policy, runtime, signals, futex, exit |
| [percpu](percpu.md) | `src/percpu.rs` | the block each processor owns, and how code on that processor finds it |
| [smp](smp.md) | `src/smp.rs`, `src/smp_kunit.rs`, `arch/src/arch/<machine>/smp.rs` | the processor registry, the landing/job protocol between cores, and the measurements that say more than one core is running |
| [sync](sync.md) | `src/sync/` | the locking doctrine: `critical_section` for one core's state, `CsMutex` for state two cores touch, never `spin::Mutex` |
| [syscall](syscall.md) | `src/syscall/` | the ABI gate: numbers, dispatch, argument validation, errno shapes |
| [vfs](vfs.md) | `src/vfs/` | inodes, mounts and path resolution; the filesystems and the pseudo-filesystems |
| [misc](misc.md) | `src/{rand,uevent,uaccess,kernel_services}.rs` | the kernel's odd corners: entropy, kobject events, user-memory access, the service table |
| [arch](arch.md) | `arch/` (crate `mpos-arch`) | the machine layer: `hal/`, the two ports, and the loader's `early/` half |
| [loader](loader.md) | `boot/` (crate `mpos-boot`) | the UEFI firmware phase that becomes the kernel |
| [leaf-crates](leaf-crates.md) | `crates/` | the downward-only host-testable leaves |
| [xtask](xtask.md) | `xtask/` | the build/run/test front-end |
| [user](user.md) | `user/` | the programs and the two test suites that run on the machine |
| [fuzz](fuzz.md) | `fuzz/` | the libFuzzer targets over the kernel's parsers |
