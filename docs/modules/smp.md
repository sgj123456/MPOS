# smp

**Home:** `src/smp.rs` (+ `src/smp_kunit.rs`, `arch/src/arch/<machine>/smp.rs`) · **Owns:** the
processor registry, the landing/job protocol between cores, and the measurements that say more than one
core is really running

## What it owns

The registry of processors the firmware described, the protocol by which the boot processor starts the
others, and the counters the boot uses to prove that a second core did something. It is the *bookkeeping
and the seam*; it is not the scheduler and it is not `percpu`.

| Half | Where | What it answers |
|---|---|---|
| the registry | `src/smp.rs` | which processor ids the firmware named, which are online, and the online set as a mask |
| the landing | `src/smp.rs` + `arch/src/arch/<machine>/smp.rs` | the address an application processor jumps to, and the job it runs when it gets there |
| the jobs | `src/smp.rs` | one-shot work posted to another core (`post_job`), and what that core reports back (`job_runs`) |
| the probes | `src/smp.rs` | the counters the boot's checks read: `dispatched` per core, `work_left`, `preempt_seen`, `tasks_ran`, `cores_still_running` |
| the machine's half | `arch/src/arch/<machine>/smp.rs` | `start_application_processors`, `wake_core` (IPI/SGI), `processor_id`, `core_index` |

The registry is filled from ACPI's MADT on x86_64 and the device tree's `cpu@` nodes on aarch64 —
`arch::processors(info)` is the machine's own answer, and `install` is the one place it is published.
`MAX_CPUS` is `8`; a machine naming more boots as if it had eight and says so.

`online_mask` is the one fact both the scheduler and `sched_getaffinity` read: bit *n* is CPU *n*, the
boot core is always named whatever else failed to start, and a core whose id is past the word's reach
cannot be named in one word (the shift is guarded rather than trusted). It lives in `sched::runtime`'s
`ONLINE_MASK` and `smp::install` publishes it there, so the scheduler can answer an affinity door
without depending on this module — the dependency direction is `smp → sched`, never the reverse.

### The wake, and why it is not free

A parked core is asleep in `idle`/`wfi` and is not looking at the ready queue. `wake_core` is a LAPIC
IPI on x86_64 and an SGI on aarch64; `wake_application_processors` is the batch form. Three traps, all
measured:

1. **A batch wakes every core once; it never sends one IPI per task.** A per-task `send_ipi` from inside
   a deal was measured to corrupt the boot's own interrupt frame (`timer frame rip changed … now 0x0`,
   then `iretq` with a garbage `cs`).
2. **The queue alone is not a door.** `hal::wake_core`'s own doc says so; `push_ready` and
   `Scheduler::wake` deliberately do not send an IPI, so a caller that makes a task runnable on a parked
   core must wake that core itself (`docs/ARCHITECTURE.md` §7 R2). There are exactly three such
   callers: `spawn_on_core`, `set_affinity`, `wake_confined_off`.
3. **An application processor has no periodic tick unless the boot asked for one** (`AP_TICK`, off by
   default), so "the next tick will pick it up" is not an answer on a parked AP.

## Key files

| File | What lives there |
|---|---|
| `src/smp.rs` | `MAX_CPUS`, the `SLOTS` registry, `register`/`index_of`/`mark_online`/`install`/`ids`/`online_mask`, the mask renderers (`cpu_mask_bits`/`cpu_mask_hex`/`cpu_list`/`possible_mask`), `ap_entry_address`, `post_job`/`job_runs`, `wake_all`, the probes, `spawn_kernel_work`, `allow_ap_timers`, `report` |
| `src/smp_kunit.rs` | the boot's own `smp.*` suite — the 14 cases listed under Pins |
| `arch/src/arch/x86_64/smp.rs` | the trampoline into long mode, `wake_core` via the LAPIC, `processor_id`/`core_index` |
| `arch/src/arch/aarch64/smp.rs` | the landing stage, `wake_core` via the GIC, `processor_id`/`core_index` |
| `src/percpu.rs` | the per-processor block a landed core attaches (its own page) |
| `src/board/steps.rs` | the boot's probes: `smp_scheduler_probe`, `smp_preempt_probe`, `smp_work_probe` |

## Contracts

- **Nothing here starts a processor.** The registry is bookkeeping; `arch::start_application_processors`
  is what jumps. A core that lands attaches its `percpu` block, marks itself online and runs the job it
  was given.
- **A job runs on the target core, with the caller still running on its own.** A job must touch only
  state the caller arranged for that core's use.
- **`install` runs once, from the boot, before any second core exists.** It registers the ids, publishes
  the online mask, and marks the boot processor online — falling back to the registry's first entry if
  the boot's own id is not among them.
- **A `selftest` boot's probes are `spawn_permanent`.** A probe task nobody collects is a `drain` panic,
  so a diagnostic that must outlive its check is permanent by construction.
- **An application processor's tick is off unless the boot asks** (`allow_ap_timers`), because an AP's
  first tick has faulted at `#PF at 0x0` once in about fifteen four-core boots. Only the preemption probe
  wants a tick, and it turns it back off.
- **The mask renderers are Linux's spellings and one fact.** `cpu_mask_hex` is `%*pb` — `ceil(bits/4)`
  lowercase hex digits, zero-padded, where `bits` is the highest registered id plus one (not
  `MAX_CPUS`, which would spell a four-core machine two digits wide). `cpu_list` is `%*pbl` — ascending,
  runs folded to `first-last`, comma-separated, empty for the empty set. Measured on a 16-CPU host:
  `Cpus_allowed: ffff`, `Cpus_allowed_list: 0-15`, a one-CPU mask `0001`, CPUs 0 and 2 as `0005`/`0,2`.

## What userspace sees

Five doors describe the processor set, and they must all say the same thing — a reader sizes a thread
pool from whichever it happens to open.

| Door | Answers | From |
|---|---|---|
| `sched_getaffinity` / `nproc` | the task's mask, or the online mask for a task that never expressed one | `sched::affinity_of` |
| `/proc/stat`'s `cpuN` lines | one line per online core | walks `smp::ids` |
| `/sys/devices/system/cpu/{online,present,possible,offline}` | a CPU list, rendered **on each read** (`SysLiveFile`) | `cpu_list` over `online_mask`/`possible_mask` |
| `/proc/<pid>/status`'s `Cpus_allowed`/`_list` | the task's own mask, in both spellings | `sched::affinity_of` + the renderers |
| `/proc/cpuinfo` | one `processor:` block per online core | `smp::ids` |

All five were literals until this round — `Cpus_allowed: 1`, `online: 0`, a single `processor : 0`
block — while `sched_getaffinity` answered the real set, so `nproc` said 1 on a four-core guest. `t-cpu-view`
pins the agreement (and the movement: it narrows its own mask and `status` must follow), `t-cpuinfo` pins
the block count against the syscall's set, and `docs/modules/sched.md`'s placement section owns the one
door that is still a gap: a **user** task is only placed on a core the machine has restored an address
space on, so a wide mask is a promise the fault path cannot yet keep (`docs/notes/` §13.16).

## Pins

The boot's own suite, `src/smp_kunit.rs` — 14 cases. On a machine with one core the seven that need a
second core answer honestly by skipping, which is why the sweep pins the core count to `1` by default
(`MPOS_CPUS` overrides it): `every_started_core_ran_the_work_it_owned`,
`ordinary_work_reached_an_application_processor`, `a_core_preempted_a_spinning_task`,
`each_core_has_its_own_scheduler_slot`, `cores_have_their_own_tss`,
`reap_waits_for_the_switch_that_abandons_a_task`, `table_lock_holds_across_cores`,
`each_started_core_has_its_own_loop`, `a_scheduler_task_keeps_its_trampoline_clear`,
`a_task_queued_for_a_core_runs_quickly`, `a_task_queued_for_a_core_the_machine_lacks_runs`,
`a_mask_names_the_core_that_runs_the_work`, `every_core_the_boot_drove_is_still_running`,
`every_started_core_answered_the_wake_up`.

Plus nine host tests in `src/smp.rs`, which pin the registry's arithmetic and the renderers' spellings:
`the_boot_processor_is_online_and_the_rest_are_only_listed`,
`the_processor_that_is_running_is_the_one_marked_online`, `a_repeated_id_is_one_slot`,
`the_registry_is_finite_and_says_so`, `marking_online_twice_counts_once`,
`the_ids_come_out_in_registration_order`, `a_mask_is_spelled_in_the_machines_width`,
`a_mask_is_listed_as_ascending_ranges`, `the_mask_width_is_the_highest_id_the_firmware_listed`.

## Evidence and open work

The bring-up and its traps are `docs/notes/` §13.16 (`3 of 3 application processor(s) ran the kernel's
landing code`, the per-processor blocks, the exception storm) and §15.52 (the per-task IPI that broke the
boot's frame). The `#PF at 0x0` on an AP's first tick is `src/sched/runtime/load.rs`'s `AP_TICK`
comment. The tier-1 plan, the `home_core` stopgap it means to delete and the per-core run queue that
replaces it are `docs/ROADMAP.md`'s SMP entry; the model the whole area follows is
`docs/ARCHITECTURE.md` §7.
