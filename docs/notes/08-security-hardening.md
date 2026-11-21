

### 8.0.11 A thread's stack book was its parent's (2026-11-21, item 331)

Found by reading `clone`'s thread path while chasing a 100%-reproducible
`disk$0` crash: `src/sched/runtime/child_exit.rs`'s `spawn_thread` recorded

    let stack_top = parent.stack_top;

for the child thread - the **parent's** stack top, which is the group's main
stack (`0x3f…`), while the thread's own stack is the `mmap`-backed range the
caller handed `clone` (`0x7e…`, measured: `pthread_attr_setstacksize(1 MiB)`
comes back as `1052448` bytes in the guest, the same shape Linux reports).

`resolve_stack_growth` reads `stack_top` **per task**, so every fault a worker
took on its own stack compared `0x7e…` against `0x3f…` and left through the
`addr >= stack_top` arm: a refusal decided on numbers that were never about the
faulting stack. Linux does not grow a thread's stack either, so the *answer*
(SIGSEGV) was already right; what was wrong was the reasoning, and any
diagnostic written against those fields - including the one this hunt added -
could only ever describe the wrong map.

**What this does and does not claim.** It is bookkeeping with no behaviour
change to pin: a fault below a thread's own stack is refused before and after,
which is Linux's answer for a fixed-size thread stack. The reading it fixes is
the next diagnosis' (a refused thread fault now prints its own `top`/`floor`
rather than the group's), and the crash itself remains unexplained in §8.0.9's
terms - the faulting `sp` sits in the group's main-stack region, which no thread
should be using.

**The line's subject was a slot, and a thread's stack is not growable.** Two
corrections to §8.0.11, both found from the user's own reproduction:

- The refusal line printed `tid`/`tgid` as **task-table slots**, so `tid == tgid`
  was always true and `leader=true` carried no information; it also printed the
  group's `comm`, because that is the only name this kernel keeps. The line now
  asks the calling task's **pid namespace** directly (under the borrow it is
  already inside - `pid_number_of` takes the table again and would trip §6.181)
  and labels the name `comm=` with the honest note that a worker answers its
  group's.
- Growing a **thread's** stack is not Linux's behaviour, and here it was worse
  than wrong: `stack_floor` is the *group's* book, so a grown worker stack moved
  the low-water mark that the main stack's own growth is judged against - the
  next ordinary main-stack push was refused because a thread's address had
  become the floor. It showed up as `t-futex-requeue` dying with `exit=139` in
  one lane and nothing else. A fault below a thread's stack is now refused with
  `why=thread-stack`, which is the thread's own `SIGSEGV` and leaves the group's
  floor alone.
