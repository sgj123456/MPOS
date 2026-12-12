//! The IF=0-stretch instrument: how long one Linux call keeps the machine deaf.
//!
//! This kernel runs every kernel-mode span with interrupts masked - the
//! mutual-exclusion model the whole concurrency story rests on - which means
//! the *duration of one syscall* is the duration of a stretch in which the
//! clock, every device line and every wake-up is latched at the interrupt
//! controller. A reader that wants to know what that costs has exactly one
//! question: **how long is the longest span, and how far out is the tail?**
//!
//! This module answers it. The syscall gates call [`note_syscall_enter`] on
//! the way in and [`note_syscall_exit`] on the way out (through the
//! `hal::kernel` bridge, the same door `charge_cpu` uses); the span between
//! the two `since_boot_nanos` readings is one sample. The record kept is
//! deliberately small and cheap enough for the gate itself to pay for: a
//! store-if-greater maximum (`note_blk_wait`'s shape), a count of spans over
//! the slow threshold, and a 64-bucket log-2 histogram - which is what makes
//! a real **p99** computable, not just a maximum. A maximum alone cannot tell
//! "one pathological fork" from "every call is slow"; a histogram can.
//!
//! What is *not* timed here is the interrupt handlers' own stretch: a handler
//! is architecturally bounded - it enters masked and returns before anything
//! else runs, so its stretch is its own body's length and it cannot compound.
//! The syscall span is the stretch that has no architectural bound, which is
//! why it is the one measured. The deferral decision this instrument serves -
//! when, if ever, the uniprocessor model should be traded for SMP - is
//! `docs/notes/` §17.
//!
//! All reads and writes are `Relaxed` atomics with no allocation: the hooks
//! sit in the gate itself, where a lock or a walk would be the very deadlock
//! the concurrency rules forbid. One sample may be missed if an exit arrives
//! with no live entry (a span cannot legally nest on a uniprocessor - the
//! gate never re-enters itself - so this would be a lost start, not a torn
//! pair), and a span is recorded only if its start was past the boot's first
//! instant; both are silent undercounts of the histogram, never wrong
//! numbers.

use core::sync::atomic::{AtomicU64, Ordering};

/// The clock the spans are measured against. The machine reads the free-running
/// counter the tick itself reads; the host tests have no `hal` (it is
/// machine-gated in `lib.rs`), and their clock's only obligation is a nonzero
/// monotone-enough reading - the arithmetic is what the tests pin, the gate
/// supplies the real clock.
#[cfg(target_os = "none")]
fn now_nanos() -> u64 {
    crate::hal::since_boot_nanos()
}

#[cfg(not(target_os = "none"))]
fn now_nanos() -> u64 {
    extern crate std;
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_nanos() as u64)
        .unwrap_or(1)
}

/// The syscall whose span is being measured. `0` is the idle sentinel - a
/// boot's first gate entry arrives long past the clock's first instant, so a
/// zero start cannot be a real reading.
static SYSCALL_START_NS: AtomicU64 = AtomicU64::new(0);
/// The longest span seen since boot.
static MAX_SYSCALL_NANOS: AtomicU64 = AtomicU64::new(0);
/// Spans recorded since boot.
static SAMPLES: AtomicU64 = AtomicU64::new(0);
/// Spans over [`SLOW_SYSCALL_NANOS`] since boot.
static SLOW_SYSCALLS: AtomicU64 = AtomicU64::new(0);
/// Spans per log-2 bucket: bucket `i` holds spans in `[2^i, 2^(i+1))` ns
/// (see [`bucket_of`]), so every `u64` span has exactly one bucket.
static HISTOGRAM: [AtomicU64; BUCKETS] = [const { AtomicU64::new(0) }; BUCKETS];

/// One span over this threshold is counted as slow. The tick is ~4 ms on this
/// machine, so a call that outlasts two ticks has outlasted the scheduler's
/// own rhythm twice over - that is the reading a deferral decision needs.
const SLOW_SYSCALL_NANOS: u64 = 10_000_000;
/// Log-2 buckets; 64 covers every `u64` span without a clamp at the top.
const BUCKETS: usize = 64;

/// The gate opened a span: stamp the clock. Called from the syscall gate
/// itself, so the same discipline as the tick's own charging applies - no
/// allocation, no lock, one store.
pub fn note_syscall_enter() {
    SYSCALL_START_NS.store(now_nanos(), Ordering::Relaxed);
}

/// The gate closed the span: measure it and fold it into the record.
pub fn note_syscall_exit() {
    let start = SYSCALL_START_NS.load(Ordering::Relaxed);
    if start == 0 {
        return;
    }
    SYSCALL_START_NS.store(0, Ordering::Relaxed);
    let span = now_nanos().saturating_sub(start);
    note_span(span);
}

/// The last gate each processor **entered**, per core: `(task, nr, at)`.
///
/// The histogram above answers "how long one call keeps the machine deaf" and
/// only after the call returned - `note_syscall_exit` is what records a span,
/// so a gate that never returns leaves the instrument looking at a quiet
/// machine. That is the shape the second machine's four-core hang of
/// 2026-12-07 had: the lane stopped with `=== RUN` as its last line and
/// nothing else at all, and there was no reading of *what was running*.
///
/// So the entry side gets its own record, which is what a hang needs: the
/// task, the call number and when - written where the instrument already is,
/// before any lock the kernel might be holding could be needed to read it
/// (`AGENTS.md` §3: an instrument in the gate must not take a lock). One slot
/// per processor, `at == 0` meaning "this core has entered nothing".
static LAST_GATE: [AtomicU64; crate::percpu::MAX_CPUS] =
    [const { AtomicU64::new(0) }; crate::percpu::MAX_CPUS];

/// Record that `core` entered syscall `nr` on task `task`.
pub fn note_gate_entered(core: usize, task: u32, nr: u32) {
    let Some(cell) = LAST_GATE.get(core % crate::percpu::MAX_CPUS) else {
        return;
    };
    // One store publishes the whole reading: a task slot and a syscall number
    // are each 16 bits on this kernel's table, the clock fills the top 32 (it
    // wraps into the packed word after ~4 s, which is why the age a reader
    // computes is the *low* 32 bits against `now_nanos() as u32`). A reader on
    // another core must never see a new call beside an old clock, and a single
    // `u64` is the only shape that promises that.
    let at = now_nanos();
    let packed = (at << 32) | ((nr as u64) << 16) | (task as u64 & 0xffff);
    cell.store(packed, Ordering::Relaxed);
}

/// What `core` last entered: `(task, nr, at_nanos)`, `at == 0` for nothing.
///
/// The instant is the low 32 bits of the boot clock, so it is comparable with
/// another reading of the same width rather than with a raw `since_boot_nanos`.
pub fn last_gate(core: usize) -> (u32, u32, u64) {
    let Some(cell) = LAST_GATE.get(core) else {
        return (0, 0, 0);
    };
    let word = cell.load(Ordering::Relaxed);
    (
        (word & 0xffff) as u32,
        ((word >> 16) & 0xffff) as u32,
        word >> 32,
    )
}

/// How long ago `core` entered its last call, in milliseconds, or `None` when
/// it has entered none. Computed against the same 32-bit window the store
/// used, so it cannot report a negative age.
#[cfg(target_os = "none")]
pub fn gate_age_ms(core: usize) -> Option<u64> {
    let (_, _, at) = last_gate(core);
    if at == 0 {
        return None;
    }
    let now = now_nanos() as u32;
    Some(u64::from(now.wrapping_sub(at as u32)) / 1_000_000)
}

/// How long since **any** processor entered a syscall, in milliseconds.
///
/// The reading a stall needs: a machine whose gates keep being entered is
/// working on *something*, and a machine where this grows has either stopped
/// scheduling or stopped entirely. It walks the per-core words
/// [`note_gate_entered`] already keeps, so it costs a handful of loads and
/// takes no lock - the two properties an instrument asked for by a hung machine
/// cannot do without.
#[cfg(target_os = "none")]
pub fn quiet_ms() -> u64 {
    let mut quiet = u64::MAX;
    for core in 0..crate::percpu::MAX_CPUS {
        if let Some(age) = gate_age_ms(core) {
            quiet = quiet.min(age);
        }
    }
    quiet
}

/// Fold one span into the record: the count, the maximum, the slow count and
/// the histogram all move together, so the four readings can never disagree
/// about which spans exist.
fn note_span(span: u64) {
    SAMPLES.fetch_add(1, Ordering::Relaxed);
    if span > MAX_SYSCALL_NANOS.load(Ordering::Relaxed) {
        MAX_SYSCALL_NANOS.store(span, Ordering::Relaxed);
    }
    if span > SLOW_SYSCALL_NANOS {
        SLOW_SYSCALLS.fetch_add(1, Ordering::Relaxed);
    }
    HISTOGRAM[bucket_of(span)].fetch_add(1, Ordering::Relaxed);
}

/// A span's log-2 bucket: bucket 0 holds a zero span (the clock's own
/// granularity can round a sub-microsecond call to nothing), bucket `i` for
/// `i >= 1` holds spans in `(2^(i-1), 2^i]`. The whole `u64` range fits in 64
/// buckets, so nothing is clamped.
fn bucket_of(span: u64) -> usize {
    if span == 0 {
        0
    } else {
        63 - span.leading_zeros() as usize
    }
}

/// The upper bound of bucket `i` as a span in ns - the number a percentile
/// answer reports when its bucket is `i`. `bucket_of` is a floor log-2, so
/// bucket `i` holds spans in `[2^i, 2^(i+1))` and its upper bound is
/// `2^(i+1) - 1`; bucket 0 additionally holds a zero span, covered by the
/// same bound of 1.
fn bucket_upper(i: usize) -> u64 {
    (1u64 << (i + 1)) - 1
}

/// One moment's reading of the whole record.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct Snapshot {
    /// Spans recorded since boot.
    pub samples: u64,
    /// Spans over [`SLOW_SYSCALL_NANOS`].
    pub slow: u64,
    /// The longest span since boot, in ns.
    pub max: u64,
}

/// The `p`-th percentile span as an upper bound, from the histogram - `p` in
/// `0..=100`, computed against the samples recorded so far. `None` only
/// before the first span, so a reader can tell "nothing measured yet" from
/// "measured and fast".
///
/// One-moment reads of several counters, like `cpustat::counters`, so a
/// printer takes the whole record from one instant rather than from loads
/// scattered across a moving target.
pub fn percentile(p: u64) -> Option<u64> {
    let samples = SAMPLES.load(Ordering::Relaxed);
    if samples == 0 {
        return None;
    }
    // The rank the answer must cover, rounded **up** - so p=100 asks for every
    // sample and p=99 of ten samples asks for ten, which lands the answer on
    // the tail bucket a percentile of a tiny population owes. `seen >= rank`
    // then finds the first bucket that covers the rank.
    let rank = (samples * p).div_ceil(100);
    let mut seen = 0u64;
    for (i, bucket) in HISTOGRAM.iter().enumerate() {
        seen += bucket.load(Ordering::Relaxed);
        if seen >= rank {
            return Some(bucket_upper(i));
        }
    }
    // Unreachable when `samples > 0` - the walk reaches the samples' own last
    // populated bucket first - but the compiler wants the arm.
    Some(bucket_upper(BUCKETS - 1))
}

/// Read every counter at once.
pub fn snapshot() -> Snapshot {
    Snapshot {
        samples: SAMPLES.load(Ordering::Relaxed),
        slow: SLOW_SYSCALLS.load(Ordering::Relaxed),
        max: MAX_SYSCALL_NANOS.load(Ordering::Relaxed),
    }
}

#[cfg(test)]
pub(crate) fn reset_for_test() {
    SYSCALL_START_NS.store(0, Ordering::Relaxed);
    MAX_SYSCALL_NANOS.store(0, Ordering::Relaxed);
    SAMPLES.store(0, Ordering::Relaxed);
    SLOW_SYSCALLS.store(0, Ordering::Relaxed);
    for bucket in HISTOGRAM.iter() {
        bucket.store(0, Ordering::Relaxed);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The bucket arithmetic the percentile depends on: powers of two land on
    /// their own bucket's upper bound, spans between powers land inside, and
    /// the whole `u64` range maps without a clamp.
    #[test]
    fn buckets_are_log2_and_cover_the_whole_range() {
        assert_eq!(bucket_of(0), 0);
        assert_eq!(bucket_of(1), 0);
        assert_eq!(bucket_of(2), 1);
        assert_eq!(bucket_of(1_000_000), 19); // 2^19 = 524288 < 1e6 <= 2^20
        assert_eq!(bucket_of(10_000_000), 23);
        assert_eq!(bucket_of(u64::MAX), 63);
        assert_eq!(bucket_upper(0), 1); // covers the zero span too
        assert_eq!(bucket_upper(19), (1 << 20) - 1); // holds 1e6
    }

    /// The maximum is a store-if-greater, the slow count only counts over the
    /// threshold, and the histogram's total is the samples - the three
    /// invariants the percentile and the heartbeat line read.
    #[test]
    fn spans_update_max_slow_and_histogram_together() {
        let _lock = crate::sched::test_lock::take();
        reset_for_test();
        note_span(2_000); // under the threshold
        note_span(20_000_000); // over it, and the new maximum
        note_span(5_000); // neither
        let got = snapshot();
        assert_eq!(got.samples, 3);
        assert_eq!(got.max, 20_000_000);
        assert_eq!(got.slow, 1);
        let total: u64 = HISTOGRAM.iter().map(|b| b.load(Ordering::Relaxed)).sum();
        assert_eq!(total, 3);
        // A smaller span does not lower the maximum - the reading is a
        // high-water mark, not a last value.
        note_span(100);
        assert_eq!(snapshot().max, 20_000_000);
    }

    /// The percentile answers the rank the name promises: with one tail span
    /// in ten, p99 must sit at the tail's bucket, p50 below it.
    #[test]
    fn percentile_reads_the_rank_off_the_histogram() {
        let _lock = crate::sched::test_lock::take();
        reset_for_test();
        for _ in 0..9 {
            note_span(1_000); // bucket 9 (2^9 = 512 < 1000 <= 2^10... 63-40 = bucket 10)
        }
        note_span(1_000_000); // bucket 19
        assert_eq!(snapshot().samples, 10);
        // p50: rank = ceil(10*50/100) = 5; cumulative reaches 5 at bucket 9
        // (which holds 1000), so the answer is bucket 9's upper bound.
        assert_eq!(percentile(50), Some(bucket_upper(9)));
        // p99: rank = ceil(9.9) = 10 - a percentile of a tiny population owes
        // the tail - so it answers bucket 19's bound.
        assert_eq!(percentile(99), Some(bucket_upper(19)));
        assert_eq!(percentile(100), Some(bucket_upper(19)));
        // Before any span the answer is None, which is how a reader tells
        // "nothing measured" from "measured and fast".
        reset_for_test();
        assert_eq!(percentile(50), None);
    }
}

/// Scheduler turns taken on any core, and the last one: the difference between
/// "the kernel is running" and "a program is making progress".
///
/// A turn happens whenever a core has nothing else to do, so a machine in a
/// livelock - a task that wakes another, which wakes it back - turns its
/// schedulers thousands of times a second while no program advances a line.
/// The syscall ledger cannot see this: nothing enters a gate. Measured
/// 2026-12-07 on the second machine's four-core lane: `t-exec-concurrent`
/// stopped after its first claim, the heartbeat kept printing `quiet for 0ms`
/// for ninety seconds, and the log never grew again.
static SCHED_TURNS: AtomicU64 = AtomicU64::new(0);
static LAST_TURN_NS: AtomicU64 = AtomicU64::new(0);

/// Note one scheduler turn on this core: called from the first line of the
/// scheduler's own `next_turn`, so every pass of a core's scheduler loop -
/// whether it picks a task or idles - is one turn. Until 2026-12-12 this
/// function had **no caller**, and the `0 scheduler turn(s)` a progress
/// heartbeat printed meant only that the counter was dead: the stall note it
/// was written for treated that zero as a reading, so a capture now
/// distinguishes a livelock (turns racing the tick) from a quiet machine (one
/// turn per wake) only because the caller below exists.
pub fn note_scheduler_turn() {
    SCHED_TURNS.fetch_add(1, Ordering::Relaxed);
    LAST_TURN_NS.store(now_nanos(), Ordering::Relaxed);
}

/// How many scheduler turns have been taken, and how long ago the last one was.
pub fn turn_record() -> (u64, u64) {
    let now = now_nanos();
    let last = LAST_TURN_NS.load(Ordering::Relaxed);
    (
        SCHED_TURNS.load(Ordering::Relaxed),
        if last == 0 {
            0
        } else {
            now.saturating_sub(last) / 1_000_000
        },
    )
}
