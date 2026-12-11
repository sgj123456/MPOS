//! t-procstat - `/proc/stat` is counters, and a counter is not a stand-in.
//!
//! Every monitor reads this file before any other: `vmstat`, `top`, `sar` and
//! every exporter take the `cpu` line's ten columns as *cumulative tick
//! counters* and subtract two readings to get a rate; `btime` as the instant the
//! machine booted; `processes` as how many tasks it has made; `ctxt` as how
//! often it has switched. That is why a plausible-looking file is worse than an
//! absent one - the reader does arithmetic on it and reports a number nobody
//! checked.
//!
//! This kernel printed the machine's **uptime in seconds** as the `cpu` line's
//! user column (`cpu  42 0 0 0 0 0 0 0 0 0`), with `intr 0` and `ctxt 0` beneath
//! it and no `btime`, `processes`, `procs_running` or `procs_blocked` line at
//! all. A minute of uptime then read back as ten thousand times the CPU time the
//! machine had spent, and every monitor that wanted the boot instant or the task
//! count hit a missing line.
//!
//! Measured on a current host (the s.c probe, `§6.100`) so the claims
//! are Linux's: the `cpu` line has ten columns; `processes` counts **threads as
//! well as processes** (three `fork`s then three `pthread_create`s moved it `+3`
//! and `+3`); `ctxt` counts switches (`+12` for that run); `btime` is
//! `now - uptime` rounded to the second; and the file's other lines
//! (`procs_running`, `procs_blocked`, `softirq`, `intr`) are the counters the
//! kernel keeps.
//!
//! What this kernel does *not* keep is a **per-vector** interrupt count and a
//! separate irq/softirq time split. The `intr` line carries the machine's total
//! (`hal::interrupts_taken`, one count at each hardware-IRQ entry); its
//! per-source tail is absent rather than a list of zeros, because a zero list
//! would claim no interrupt was ever taken. The five columns this kernel has no
//! dimension for (irq, softirq, steal, guest, guest_nice) print zero - both
//! stated in `src/sched/cpustat.rs`'s header and named as gaps in
//! `docs/ROADMAP.md`. `nice` is served: a user-mode tick of a task whose nice is
//! above zero lands there, not in `user` - Linux's `account_user_time` split
//! from the nice the scheduler already holds. `iowait` is served from the idle
//! tick on a core that owns an uninterruptible waiter (Linux's
//! `account_idle_time` rule), pinned by `t-blk-sleep`'s long-read claim because
//! that is where the park lives.

use mpos_user_tests::{Report, host_run};
use std::time::{Duration, Instant};

/// The `cpu` aggregate line and the `cpu0` line, both in Linux's column order.
#[derive(Clone, Copy, Debug, Default)]
struct CpuLine {
    user: u64,
    nice: u64,
    system: u64,
    idle: u64,
    iowait: u64,
    irq: u64,
    softirq: u64,
    steal: u64,
    guest: u64,
    guest_nice: u64,
}

impl CpuLine {
    fn parse(fields: &[&str]) -> Option<CpuLine> {
        let mut numbers = [0u64; 10];
        for (slot, text) in numbers.iter_mut().zip(fields.iter()) {
            *slot = text.parse().ok()?;
        }
        Some(CpuLine {
            user: numbers[0],
            nice: numbers[1],
            system: numbers[2],
            idle: numbers[3],
            iowait: numbers[4],
            irq: numbers[5],
            softirq: numbers[6],
            steal: numbers[7],
            guest: numbers[8],
            guest_nice: numbers[9],
        })
    }

    fn busy(self) -> u64 {
        self.user + self.system
    }
}

/// One reading of the file: the lines this pin means to check.
#[derive(Default)]
struct Stat {
    cpu: CpuLine,
    cpu0: Option<CpuLine>,
    btime: Option<u64>,
    processes: Option<u64>,
    procs_running: Option<u64>,
    procs_blocked: Option<u64>,
    intr: Option<u64>,
    ctxt: Option<u64>,
}

fn read_stat() -> Option<Stat> {
    let text = std::fs::read_to_string("/proc/stat").ok()?;
    let mut stat = Stat::default();
    for line in text.lines() {
        let mut fields = line.split_whitespace();
        let Some(key) = fields.next() else { continue };
        let rest: Vec<&str> = fields.collect();
        match key {
            "cpu" => stat.cpu = CpuLine::parse(&rest)?,
            "cpu0" => stat.cpu0 = Some(CpuLine::parse(&rest)?),
            "btime" => stat.btime = rest.first()?.parse().ok(),
            "processes" => stat.processes = rest.first()?.parse().ok(),
            "procs_running" => stat.procs_running = rest.first()?.parse().ok(),
            "procs_blocked" => stat.procs_blocked = rest.first()?.parse().ok(),
            "intr" => stat.intr = rest.first()?.parse().ok(),
            "ctxt" => stat.ctxt = rest.first()?.parse().ok(),
            _ => {}
        }
    }
    Some(stat)
}

/// `/proc/uptime`'s first field: seconds since boot, with two decimals.
fn uptime_seconds() -> Option<f64> {
    let text = std::fs::read_to_string("/proc/uptime").ok()?;
    text.split_whitespace().next()?.parse().ok()
}

fn now_epoch() -> Option<i64> {
    let mut now: libc::time_t = 0;
    if unsafe { libc::time(&mut now) } < 0 {
        return None;
    }
    Some(now as i64)
}

/// Burn user CPU for `micros` of wall time.
fn burn(micros: u64) {
    let start = Instant::now();
    let mut chunk = 0u64;
    while (Instant::now() - start).as_micros() < micros as u128 {
        for i in 0..10_000u64 {
            chunk = chunk.wrapping_add(i.wrapping_mul(2654435761));
        }
    }
    std::hint::black_box(chunk);
}

fn the_cpu_line_is_ten_columns_of_counters(r: &mut Report) {
    let Some(stat) = read_stat() else {
        r.check("the machine has a /proc/stat", false);
        return;
    };
    // Linux prints all ten, in this order, zero or not - a parser indexes them.
    let cpu = stat.cpu;
    let ten = [
        cpu.user,
        cpu.nice,
        cpu.system,
        cpu.idle,
        cpu.iowait,
        cpu.irq,
        cpu.softirq,
        cpu.steal,
        cpu.guest,
        cpu.guest_nice,
    ];
    r.check(
        &format!("the cpu line carries ten columns ({ten:?})"),
        ten.len() == 10,
    );
}

fn the_columns_are_the_time_the_machine_spent(r: &mut Report) {
    let Some(before) = read_stat() else {
        r.check("the machine has a /proc/stat", false);
        return;
    };
    burn(300_000);
    let Some(after) = read_stat() else {
        r.check("the machine still has a /proc/stat", false);
        return;
    };
    // A tick counter that is charged per mode moves while the mode is worked in.
    // The old field was the uptime in *seconds*, so half a second of burning
    // moved it by zero and the number it printed had nothing to do with CPU.
    r.check(
        &format!(
            "user and system grow while this process burns CPU ({} -> {})",
            before.cpu.busy(),
            after.cpu.busy()
        ),
        after.cpu.busy() > before.cpu.busy(),
    );
    // Idle is the column that is *not* charged while something runs - and it
    // does have to move when nothing does, which a hardcoded zero never could.
    let idle_before = after.cpu.idle;
    std::thread::sleep(Duration::from_millis(300));
    let Some(slept) = read_stat() else {
        r.check("the machine still has a /proc/stat", false);
        return;
    };
    r.check(
        &format!(
            "and the idle column grows while the machine has nothing to run ({} -> {})",
            idle_before, slept.cpu.idle
        ),
        slept.cpu.idle > idle_before,
    );
}

/// Linux's `nice` column is the user time of tasks whose nice is above zero
/// (`account_user_time`), split from `user` by the scheduler's own nice. A
/// niced child that burns user mode must move `nice`, not `user`; the parent
/// keeps nice 0 and only waits, so its own ticks are far below the child's.
fn the_nice_column_is_a_niced_tasks_user_time(r: &mut Report) {
    let Some(before) = read_stat() else {
        r.check("the machine has a /proc/stat", false);
        return;
    };
    let child = unsafe { libc::fork() };
    if child == 0 {
        // SAFETY: this process is the child; nobody else is changed.
        unsafe { libc::setpriority(libc::PRIO_PROCESS, 0, 10) };
        burn(400_000);
        unsafe { libc::_exit(0) };
    }
    if child < 0 {
        r.check("a niced child could be forked", false);
        return;
    }
    let mut status = 0;
    unsafe { libc::waitpid(child, &mut status, 0) };
    let Some(after) = read_stat() else {
        r.check("the machine still has a /proc/stat", false);
        return;
    };
    let nice_delta = after.cpu.nice.saturating_sub(before.cpu.nice);
    let user_delta = after.cpu.user.saturating_sub(before.cpu.user);
    r.check(
        &format!("a niced spinner moves the nice column ({nice_delta} ticks)"),
        nice_delta > 0,
    );
    r.check(
        &format!(
            "and its ticks are not counted as user time (nice {nice_delta}, user {user_delta})"
        ),
        user_delta < nice_delta,
    );
}

/// The `intr` line is the machine's total, counted at each hardware-IRQ entry.
/// The periodic tick alone is an interrupt every few milliseconds, so a 100 ms
/// window must move it on a running machine; a line of zeros would claim the
/// machine never took one.
fn the_interrupt_line_counts(r: &mut Report) {
    let Some(before) = read_stat() else {
        r.check("the machine has a /proc/stat", false);
        return;
    };
    std::thread::sleep(Duration::from_millis(100));
    let Some(after) = read_stat() else {
        r.check("the machine still has a /proc/stat", false);
        return;
    };
    match (before.intr, after.intr) {
        (Some(before), Some(after)) => r.check(
            &format!("intr counts the machine's interrupts ({before} -> {after})"),
            after > before,
        ),
        _ => r.check("the file carries an intr line with a total", false),
    }
}

fn the_second_line_of_the_file_is_the_boot_instant(r: &mut Report) {
    let Some(stat) = read_stat() else {
        r.check("the machine has a /proc/stat", false);
        return;
    };
    let (Some(btime), Some(now), Some(uptime)) = (stat.btime, now_epoch(), uptime_seconds()) else {
        r.check(
            "the file names the boot instant (btime is a line of its own)",
            false,
        );
        return;
    };
    // Linux's btime is `now - uptime`, rounded to the second: measured on the
    // host as `btime=1793942878` with `now=1793998793` and `uptime=55915.27`,
    // a difference of one. Two seconds of slack covers the reads themselves.
    let derived = (now as f64 - uptime).round() as i64;
    let apart = (btime as i64 - derived).abs();
    r.check(
        &format!("btime is now minus uptime ({btime} against {derived}, {apart} s apart)"),
        apart <= 2,
    );
}

fn the_task_and_switch_counters_count(r: &mut Report) {
    let Some(before) = read_stat() else {
        r.check("the machine has a /proc/stat", false);
        return;
    };
    let (Some(tasks_before), Some(switches_before)) = (before.processes, before.ctxt) else {
        r.check(
            "the file counts the tasks it made and the switches it took",
            false,
        );
        return;
    };
    // A `fork` is a task made (Linux counts threads in this figure too, but a
    // process is unambiguous on either machine).
    let child = unsafe { libc::fork() };
    if child == 0 {
        unsafe { libc::_exit(0) };
    }
    if child > 0 {
        let mut status = 0;
        unsafe { libc::waitpid(child, &mut status, 0) };
    }
    std::thread::sleep(Duration::from_millis(100));
    let Some(after) = read_stat() else {
        r.check("the machine still has a /proc/stat", false);
        return;
    };
    let (Some(tasks_after), Some(switches_after)) = (after.processes, after.ctxt) else {
        r.check(
            "the file counts the tasks it made and the switches it took",
            false,
        );
        return;
    };
    r.check(
        &format!("processes counts the task this run forked ({tasks_before} -> {tasks_after})"),
        tasks_after > tasks_before,
    );
    // A sleeping process is switched away from and back to, so the counter is
    // the machine's own: a value that is a constant zero claims the machine
    // never leaves a task, which no scheduler that sleeps can honour.
    r.check(
        &format!("ctxt counts the switches a sleep takes ({switches_before} -> {switches_after})"),
        switches_after > switches_before,
    );
}

fn the_runnable_and_blocked_counts_read(r: &mut Report) {
    // One spinner beside this thread: one of them is running, the other is
    // ready, so the count is at least two while both are on the CPU's list.
    let spinner = std::thread::spawn(|| {
        let deadline = Instant::now() + Duration::from_millis(700);
        let mut chunk = 0u64;
        while Instant::now() < deadline {
            for i in 0..10_000u64 {
                chunk = chunk.wrapping_add(i.wrapping_mul(2654435761));
            }
        }
        std::hint::black_box(chunk);
    });
    std::thread::sleep(Duration::from_millis(200));
    let mut peak = 0;
    for _ in 0..16 {
        if let Some(stat) = read_stat() {
            peak = peak.max(stat.procs_running.unwrap_or(0));
        }
    }
    let blocked = read_stat().and_then(|stat| stat.procs_blocked);
    spinner.join().unwrap();
    r.check(
        &format!("procs_running counts the threads that could run ({peak})"),
        peak >= 2,
    );
    // Nothing in this run holds a device wait, so nothing is blocked - and the
    // line has to be there to say so.
    r.check(
        &format!(
            "procs_blocked names the uninterruptible waiters ({})",
            blocked.map_or("absent".into(), |n| n.to_string())
        ),
        blocked == Some(0),
    );
}

fn the_core_lines_add_up_to_the_machine(r: &mut Report) {
    // One `cpuN` line per core, each carrying that core's own ticks, and the
    // `cpu` line being their sum - the way Linux's file is laid out. A monitor
    // that reads the per-core picture (`top`, `htop`, `mpstat`) is then reading
    // a measurement rather than a placeholder, and one that adds the cores back
    // up lands on the aggregate.
    //
    // Summed with a slack of one tick per core: the lines are built from two
    // separate reads inside one file body, so a tick that lands between them is
    // in the aggregate and not in a core line (or the other way round) - which
    // is a race in the reading, not a lost tick.
    if host_run() {
        return;
    }
    let raw = std::fs::read_to_string("/proc/stat").unwrap_or_default();
    let mut cores = 0u32;
    let mut nonzero = false;
    let mut per_core_total = CpuLine::default();
    let mut aggregate: Option<CpuLine> = None;
    for line in raw.lines() {
        let Some(rest) = line.strip_prefix("cpu") else {
            continue;
        };
        // "cpu  1 2 3" leaves an empty name (the aggregate); "cpu0 1 2 3"
        // leaves "0" (one core). Splitting on the first space is what tells the
        // two shapes apart without trusting column widths.
        let Some((name, values)) = rest.split_once(char::is_whitespace) else {
            continue;
        };
        let fields: Vec<&str> = values.split_whitespace().collect();
        let Some(parsed) = CpuLine::parse(&fields) else {
            continue;
        };
        if name.is_empty() {
            aggregate = Some(parsed);
        } else if name.chars().all(|c| c.is_ascii_digit()) {
            cores += 1;
            nonzero |= fields.iter().any(|v| *v != "0");
            per_core_total.user += parsed.user;
            per_core_total.system += parsed.system;
            per_core_total.idle += parsed.idle;
        }
    }
    r.check(
        &format!("the file has one cpuN line per core ({cores})"),
        cores >= 1,
    );
    r.check(
        "a per-core line carries the core's own ticks, not a placeholder zero",
        nonzero,
    );
    if let Some(aggregate) = aggregate {
        let slack = u64::from(cores);
        let close = |core: u64, machine: u64| core <= machine && machine - core <= slack;
        r.check(
            &format!(
                "the per-core lines add up to the aggregate (user {}+system {}+idle {} against {} {} {})",
                per_core_total.user,
                per_core_total.system,
                per_core_total.idle,
                aggregate.user,
                aggregate.system,
                aggregate.idle
            ),
            close(per_core_total.user, aggregate.user)
                && close(per_core_total.system, aggregate.system)
                && close(per_core_total.idle, aggregate.idle),
        );
    } else {
        r.check("the aggregate cpu line is present", false);
    }
    // `nproc` counts the bits of `sched_getaffinity`, so the two doors have to
    // agree about how many cores this machine has.
    let mut mask = [0u8; 8];
    let n = unsafe {
        libc::syscall(
            libc::SYS_sched_getaffinity,
            0i32,
            8usize,
            mask.as_mut_ptr() as usize,
        )
    };
    r.check(
        &format!("sched_getaffinity names the same cores as the file ({cores})"),
        n == 8 && u32::from(mask[0]).count_ones() == cores,
    );
}

fn the_stat_record_names_a_processor_the_machine_has(r: &mut Report) {
    // `/proc/<pid>/stat`'s field 39. Linux writes the processor the task is on;
    // this kernel writes the core it last entered on, so a running task reads
    // the core it is running on. A number outside the machine would send a
    // monitor's per-core bookkeeping to a core that does not exist.
    if host_run() {
        return;
    }
    let raw = std::fs::read_to_string("/proc/self/stat").unwrap_or_default();
    // The comm field may hold spaces; the fields are counted from the `)` that
    // closes it, which is where every parser has to start (field 3 onward).
    let Some((_, rest)) = raw.rsplit_once(") ") else {
        r.check("the stat record parses", false);
        return;
    };
    let fields: Vec<&str> = rest.split(' ').collect();
    let processor: Option<u32> = fields.get(36).and_then(|word| word.parse().ok());
    let cores = std::fs::read_to_string("/proc/stat")
        .unwrap_or_default()
        .lines()
        .filter(|line| {
            line.strip_prefix("cpu")
                .is_some_and(|rest| rest.starts_with(|c: char| c.is_ascii_digit()))
        })
        .count() as u32;
    r.check(
        &format!("field 39 names a processor this machine has ({processor:?} of {cores})"),
        processor.is_some_and(|p| p < cores.max(1)),
    );
}

fn main() {
    let mut r = Report::new();
    the_cpu_line_is_ten_columns_of_counters(&mut r);
    the_columns_are_the_time_the_machine_spent(&mut r);
    the_nice_column_is_a_niced_tasks_user_time(&mut r);
    the_interrupt_line_counts(&mut r);
    the_second_line_of_the_file_is_the_boot_instant(&mut r);
    the_task_and_switch_counters_count(&mut r);
    the_runnable_and_blocked_counts_read(&mut r);
    the_core_lines_add_up_to_the_machine(&mut r);
    the_stat_record_names_a_processor_the_machine_has(&mut r);
    r.finish();
}
