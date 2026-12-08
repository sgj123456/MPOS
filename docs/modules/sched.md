# sched

**Home:** `src/sched/` · **Owns:** tasks — the task table and their stacks, which task runs next, blocking/sleep deadlines, per-process signal state, futexes, System V semaphores and their undo lists, System V message queues and the waits on them, and the exit-hook registry

## What it owns

`sched` owns the *task*: the thing the kernel multiplexes the machine's processors between. On one core that sentence is the whole story; with more than one it splits in two, and the split is the one `docs/ARCHITECTURE.md` §7 draws — …

## Key files

## Contracts

The *edges* (who may call `sched`, and which direction) are `docs/ARCHITECTURE.md` §2/§3 plus the measured-edge tables in §6 and §9; this page does not copy them. The invariants each entry point keeps are worth naming.

_Anchors:_
- `clone3`'s `CLONE_CLEAR_SIGHAND` asks for the `SIG_DFL` table instead (`docs/notes/` §2.7).

## What userspace sees

`sched` owns **no dispatch row** of its own in `docs/uapi/`. The surface it is the engine behind — `clone`, `fork`, `vfork`, `execve`, `exit`/`exit_group`, `wait4`/`waitid`, `kill`/`tgkill`/`sigqueue`, `rt_sigaction`, `rt_sigprocmask` …

### Placement: which processor may run a task

What this module owns here is one word and one predicate; the model, the stopgap and the rules are `docs/ARCHITECTURE.md` §7's, and the five user-visible doors are `docs/modules/smp.md`'s.

_Anchors:_
- (`docs/notes/` §13.16) — so `home_core` is a stopgap (§7 R4) and a per-core run queue replaces it.
- - **A wake does not cross a core boundary by itself** (§7 R2). `Scheduler::wake` and `push_ready`

## Pins

So `sched`'s runtime is pinned entirely by the std-side programs above, and its pure half entirely by the host tests. (The `no_std` suite that used to sit in `user/abitest` finished moving across and was deleted — `docs/notes/` §15.11's …

## Evidence and open work

The reasoning and the measurements live elsewhere and are not restated here. The task-switch/fork cost and the "woken task must be made runnable / idle halt belongs to the scheduler's loop" lesson: `docs/notes/` §10.2 and …

