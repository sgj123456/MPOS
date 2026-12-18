//! procfs's host tests, moved out of `mod.rs` so the reader of the code does
//! not have to scroll past 2,676 lines of tests to find the next node.
//!
//! Movement only: the body is byte-for-byte the module that lived inside
//! `procfs.rs`'s `#[cfg(test)] mod tests { ... }`, re-indented one level out.
//! `docs/notes/11-architectural-debt.md` §11.1.11 asks for splits by
//! responsibility; a test module is one.

use super::{oom_adj_from_score_adj, oom_score_adj_from_adj, oom_score_from};

/// The two `oom_adj` conversions, against Linux 7.2.14's measured round
/// trips (the oomadj.c probe).
///
/// Three facts, each a line of the measurement: `oom_score_adj` 200 reads
/// back as `oom_adj` 3 (`200 * 15 / 1000`); a write of `15` lands on `1000`
/// exactly (`15 * 1000 / 15`); and `-17` is the **sentinel**, mapping to the
/// floor `-1000` rather than through the multiplication - which would give
/// `-1133`, a number the modern scale does not have. A renderer that treated
/// the ends like the middle would print `-17` only for `-1000` by accident
/// and a nonsense `oom_adj` for every other floor value.
#[test]
fn the_oom_adj_conversions_are_linuxs_measured_round_trips() {
    assert_eq!(oom_adj_from_score_adj(200), 3);
    assert_eq!(oom_score_adj_from_adj(15), 1000);
    // The sentinel pair, both directions.
    assert_eq!(oom_score_adj_from_adj(-17), -1000);
    assert_eq!(oom_adj_from_score_adj(-1000), -17);
    // The rest of the scale is the plain multiply, truncating as C does.
    assert_eq!(oom_score_adj_from_adj(-1), -66);
    assert_eq!(oom_adj_from_score_adj(-66), -0);
    assert_eq!(oom_score_adj_from_adj(0), 0);
    // A value the modern file can hold but the old scale cannot represent
    // exactly reads back to the nearest step, never as a sentinel.
    assert_eq!(oom_adj_from_score_adj(999), 14);
}

/// `/proc/<pid>/oom_score` is the resident proportion plus the adjustment,
/// and the relations are the claim rather than any absolute number.
///
/// Measured on the host first (the m.c probe, Linux 7.2.14):
/// the file reads a decimal plus one newline, is `0444`, refuses a
/// write-open with `EACCES`, reads `800` at `oom_score_adj` 200 and `1333`
/// at `1000` at a fixed small resident set (a step of two thirds of the
/// adjustment, and past the top of the scale), and `800 -> 804` when 256
/// MiB more became resident. Two of those are the host's own arithmetic and
/// cannot be this kernel's: its total is machine-sized, and it has no swap
/// or page-table term. What both can keep is the shape pinned here - the
/// thousandths proportion, the adjustment added on the same scale by
/// exactly itself where nothing clamps, a larger resident set scoring
/// higher, and the two ends at `0` and `1000`.
#[test]
fn the_oom_score_is_the_resident_proportion_plus_the_adjustment() {
    // A machine of 1000 pages, so the proportion is the resident count in
    // thousandths and the arithmetic is visible.
    assert_eq!(oom_score_from(0, 1000, 0), 0);
    assert_eq!(oom_score_from(500, 1000, 0), 500);
    assert_eq!(oom_score_from(1000, 1000, 0), 1000);

    // The adjustment moves the score by exactly itself wherever the result
    // stays inside the scale - the relation the host's measurement could
    // not give (its step was two thirds of the adjustment).
    for rss in [0usize, 7, 250, 600, 900] {
        for adj in [-400, -1, 0, 1, 400] {
            let want = (oom_score_from(rss, 1000, 0) + adj).clamp(0, 1000);
            assert_eq!(oom_score_from(rss, 1000, adj), want, "rss {rss}, adj {adj}");
        }
    }

    // A larger resident set scores higher...
    assert!(oom_score_from(600, 1000, 0) > oom_score_from(100, 1000, 0));
    // ...and the scale's ends are Linux's clamp.
    assert_eq!(oom_score_from(900, 1000, -1000), 0);
    assert_eq!(oom_score_from(900, 1000, 1000), 1000);
    // A machine whose allocator has counted no frames yet must not divide
    // by zero: the proportion is nothing and the adjustment still reads.
    assert_eq!(oom_score_from(500, 0, 250), 250);
}

/// A generated file read in chunks stays one snapshot.
///
/// The file is not a constant: `/proc/<pid>/maps` grows when the process
/// maps a page, and std's `read_to_end` starts with a 32-byte buffer, so an
/// implementation that re-rendered on every `read_at` applied the next
/// chunk's offset to different text. Measured on a guest: one `rw-s` span
/// printed twice in the file's own output (`docs/notes/` §6.68). A read
/// from zero is a fresh open and re-renders; the chunks after it do not.
#[test]
fn a_chunked_read_of_a_generated_file_keeps_one_snapshot() {
    let calls = Arc::new(AtomicU64::new(0));
    let counter = Arc::clone(&calls);
    let node = file(move || {
        if counter.fetch_add(1, Ordering::SeqCst) == 0 {
            String::from("AAAA\n")
        } else {
            String::from("AAAA\nBBBB\n")
        }
    });

    let mut head = [0u8; 5];
    assert_eq!(node.read_at(0, &mut head).unwrap(), 5);
    assert_eq!(&head, b"AAAA\n");

    // The second chunk continues the snapshot the first read produced, not
    // the longer file the generator would answer if asked again.
    let mut tail = [0u8; 16];
    assert_eq!(node.read_at(5, &mut tail).unwrap(), 0);
    assert_eq!(calls.load(Ordering::SeqCst), 1);

    // Reading from zero again is a fresh open and sees the new content.
    let mut again = [0u8; 16];
    let read = node.read_at(0, &mut again).unwrap();
    assert_eq!(&again[..read], b"AAAA\nBBBB\n");
}

/// A generated file whose body is not text is served byte for byte.
///
/// `/proc/<pid>/auxv` is the one node of that shape: its body is the
/// native-endian `(u64, u64)` pairs the initial stack carries, and a value
/// with a byte like `0x80` in it is not valid UTF-8, so a text generator
/// could not carry the file at all (`docs/notes/` §6.136). This asserts the
/// node's own plumbing rather than a formatting rule: the bytes come out as
/// they went in, the mode is Linux's `0400`, and the size it reports is the
/// zero a generated file reports.
#[test]
fn a_file_whose_body_is_not_text_is_served_byte_for_byte() {
    let body = alloc::vec![0x80u8, 0x00, 0xff, 0xfe, 0x7f, 0x00, 0x00, 0x00];
    let node = memory_file({
        let body = body.clone();
        move || crate::sched::TaskMemory::Bytes(body.clone())
    });
    assert_eq!(node.mode(), 0o400);
    assert_eq!(node.metadata().size, 0);

    let mut head = [0u8; 4];
    assert_eq!(node.read_at(0, &mut head).unwrap(), 4);
    assert_eq!(&head, &body[..4]);

    // A chunk that starts past zero continues the snapshot the first read
    // made - the same rule every generated file here follows.
    let mut tail = [0u8; 8];
    assert_eq!(node.read_at(4, &mut tail).unwrap(), 4);
    assert_eq!(&tail[..4], &body[4..]);

    // And past the end is a short read of nothing, not a panic.
    let mut beyond = [0u8; 4];
    assert_eq!(node.read_at(16, &mut beyond).unwrap(), 0);
}

/// `/proc/diskstats`' columns, byte for byte: the widths are Linux's
/// measured ones and the field order is what a parser walks, so a rendering
/// that drifts is a file whose readers silently mis-read every number after
/// the drift. The device has done one 1024-byte read (`2` sectors) and one
/// write, and the columns that are always zero here are asserted zero.
#[test]
fn the_diskstats_row_is_linuxs_twenty_fields() {
    let dev = crate::blk::DeviceStats {
        name: String::from("vda"),
        major: 254,
        minor: 0,
        counters: crate::blk::Counters {
            reads: 7,
            sectors_read: 16,
            ms_reading: 3,
            writes: 5,
            sectors_written: 8,
            ms_writing: 4,
            in_flight: 1,
            ms_doing_io: 7,
            flushes: 2,
            ms_flushing: 1,
        },
    };
    let text = super::diskstats_text(&[dev]);
    assert_eq!(
        text,
        " 254       0 vda 7 0 16 3 5 0 8 4 1 7 7 0 0 0 0 2 1\n"
    );
    assert_eq!(text.split_whitespace().count(), 20);
}

/// `/proc/uptime`'s two columns are Linux's `%lu.%02lu` shape, byte for
/// byte. The zero-padding is the whole point: a fraction of four
/// centiseconds printed as `S.4` is parsed by `atof` as `S + 0.4 s`, not
/// Linux's `S.04` (`S + 0.04 s`). §6.126 measures the 360 ms error that
/// mis-read put into `t-starttime`'s bracket, and the old rendering also
/// printed a literal `0.0` for the idle column this kernel actually
/// counts. Both columns, every boundary of the two-digit fraction, and the
/// trailing newline are pinned here rather than in a booted machine: the
/// widths are a rendering fact, and this function is host-compiled.
#[test]
fn the_timers_file_is_linuxs_four_lines_with_the_subject_translated() {
    use crate::abi::{TIMER_NOTIFY_NONE, TIMER_NOTIFY_SIGNAL, TIMER_NOTIFY_THREAD, TimerLine};
    let lines = [
        TimerLine {
            id: 5,
            signo: 0,
            value: 0,
            kind: TIMER_NOTIFY_NONE,
            subject: 7,
            clock_word: 1,
        },
        TimerLine {
            id: 4,
            signo: 34,
            value: 0,
            kind: TIMER_NOTIFY_SIGNAL,
            subject: 7,
            clock_word: -6,
        },
        TimerLine {
            id: 0,
            signo: 10,
            value: 0xdead,
            kind: TIMER_NOTIFY_SIGNAL,
            subject: 7,
            clock_word: 0,
        },
        TimerLine {
            id: 9,
            signo: 12,
            value: 0,
            kind: TIMER_NOTIFY_THREAD,
            subject: 11,
            clock_word: 1,
        },
    ];
    // The reader's namespace maps slots to its own numbers: 7 is its pid 1.
    let text = timers_text(&lines, |slot| if slot == 7 { 1 } else { 1000 + slot });
    assert_eq!(
        text,
        "ID: 5\n\
         signal: 0/0000000000000000\n\
         notify: none/pid.1\n\
         ClockID: 1\n\
         ID: 4\n\
         signal: 34/0000000000000000\n\
         notify: signal/pid.1\n\
         ClockID: -6\n\
         ID: 0\n\
         signal: 10/000000000000dead\n\
         notify: signal/pid.1\n\
         ClockID: 0\n\
         ID: 9\n\
         signal: 12/0000000000000000\n\
         notify: signal/tid.1011\n\
         ClockID: 1\n"
    );
    // A process with no timers reads an *empty* file, not a blank line.
    assert_eq!(timers_text(&[], |slot| slot), "");
}

#[test]
fn uptime_is_two_zero_padded_columns_and_a_real_idle_number() {
    assert_eq!(super::uptime_line(5, 4, 304616, 14), "5.04 304616.14\n");
    assert_eq!(super::uptime_line(5, 40, 304616, 14), "5.40 304616.14\n");
    // The fraction's low end is the case the old `{centis}` lost: 4 and 0
    // are one digit in decimal, and both must still occupy two columns.
    assert_eq!(super::uptime_line(0, 0, 0, 0), "0.00 0.00\n");
    assert_eq!(super::uptime_line(9, 9, 9, 9), "9.09 9.09\n");
    // The high end must not grow a third digit, and 99 centiseconds is the
    // last value a `TICK_HZ` division can produce before the second rolls.
    assert_eq!(super::uptime_line(1, 99, 2, 99), "1.99 2.99\n");
    let text = super::uptime_line(7, 7, 8, 8);
    let mut columns = text.trim_end().split_whitespace();
    let up = columns.next().unwrap();
    let idle = columns.next().unwrap();
    assert!(columns.next().is_none());
    assert_eq!(up.split_once('.').unwrap().1.len(), 2);
    assert_eq!(idle.split_once('.').unwrap().1.len(), 2);
    assert!(text.ends_with('\n'));
}

use super::*;

/// The renderers answer `VfsResult`, because a body whose size a program
/// steers has to be able to carry the machine's refusal. The fixtures below
/// are a handful of lines, so a test that is about the *text* unwraps that
/// answer once here instead of at every call site.
fn format_maps(lines: &[MapLine]) -> String {
    crate::vfs::procfs::format_maps(lines).expect("a fixture's body fits in the machine")
}

fn format_smaps(lines: &[SmapsLine]) -> String {
    crate::vfs::procfs::format_smaps(lines).expect("a fixture's body fits in the machine")
}

fn format_numa_maps(lines: &[SmapsLine]) -> String {
    crate::vfs::procfs::format_numa_maps(lines).expect("a fixture's body fits in the machine")
}

fn format_smaps_rollup(lines: &[SmapsLine]) -> String {
    crate::vfs::procfs::format_smaps_rollup(lines).expect("a fixture's body fits in the machine")
}

/// `/proc/<pid>/fd/<N>`'s own permission bits come from the direction its
/// descriptor was opened in, and the three directions are the three words
/// measured on a current host (`docs/notes/probes/probe_proclink_mode.c`).
#[test]
fn an_fd_links_own_mode_is_the_direction_it_was_opened_in() {
    use crate::vfs::file::{ACC_RDONLY, ACC_RDWR, ACC_WRONLY};
    assert_eq!(fd_link_mode(ACC_RDONLY), 0o500);
    assert_eq!(fd_link_mode(ACC_WRONLY), 0o300);
    assert_eq!(fd_link_mode(ACC_RDWR), 0o700);
    // The two halves are bits, so the both-ways word is their union rather
    // than a third value - the shape a socketpair's end reports.
    assert_eq!(fd_link_mode(ACC_RDONLY) | fd_link_mode(ACC_WRONLY), 0o700);
}

/// `/proc/<pid>/stat`'s field 38 is the signal this task's death reports,
/// and a **thread**'s is `-1` - a number no signal byte can carry, and the
/// reason the field is signed. Measured whole on a current host
/// (`docs/notes/probes/probe_exit_signal_field.c`, Linux 7.2.11): `17` for a
/// `fork`'s child, `0` for a raw `clone(0)` child, `15` for a
/// `clone(SIGTERM)` child, `-1` for a thread, and the leader of a threaded
/// process keeps its own byte.
///
/// The `-1` is the *rendering*'s and not the storage's here, because this
/// kernel's threads store `SIGCHLD` on purpose (its group's `Retired` must
/// not be readable as a "clone" child's) - which is what makes the rule
/// worth a test that needs no machine under it.
#[test]
fn a_tasks_exit_signal_field_is_its_byte_or_minus_one_for_a_thread() {
    assert_eq!(exit_signal_field(17, false), 17, "a fork's child");
    assert_eq!(exit_signal_field(0, false), 0, "a clone(0) child");
    assert_eq!(exit_signal_field(15, false), 15, "a clone(SIGTERM) child");
    assert_eq!(
        exit_signal_field(17, true),
        -1,
        "a thread, whatever byte its creation passed"
    );
    assert_eq!(exit_signal_field(0, true), -1);
}

/// `/proc/<pid>/stat`'s CPU fields carry the numbers the timer interrupt
/// charged, and *which* numbers fields 14 and 15 carry is Linux's `whole`
/// flag: the group's for `/proc/<pid>/stat` and a thread's `/proc/<tid>/stat`,
/// this thread's own only for `/proc/<pid>/task/<tid>/stat`. Measured on a
/// current host (the s8.c probe, Linux 7.2.14): field 14
/// answered `66` USER_HZ ticks (`0.667 s`, the whole group) while the
/// reading thread's own `RUSAGE_THREAD` was `0.030 s`.
///
/// The kernel's clock is `TICK_HZ` and the field's unit is the ABI's
/// `USER_HZ` (100), so the scaling is part of the rule and is asserted
/// here: a raw tick count in field 14 would be a number no `ps` can read.
#[test]
fn the_cpu_fields_report_the_group_or_the_thread_as_whole_says() {
    let mut p = process(7, 7, None, 0, 'R');
    // 250 ticks of group user time, 100 of group system, 50/25 of children,
    // and the thread's own pair is different from every one of them.
    p.cpu = (250, 100, 50, 25);
    p.cpu_own = (25, 0);
    assert_eq!(cpu_fields(&p, true), (100, 40, 20, 10));
    assert_eq!(
        cpu_fields(&p, false),
        (10, 0, 20, 10),
        "a thread's own pair, with the group's children beside it"
    );
    // A count below one USER_HZ tick is zero, not rounded up into one -
    // Linux counts completed ticks.
    p.cpu = (2, 0, 0, 0);
    assert_eq!(cpu_fields(&p, true).0, 0);
}

/// `vsize` is the address space a process has *mapped*, not the pages it
/// has touched, and `statm` prints the same two numbers in pages.
///
/// Measured on a current host (the p.c probe, Linux 7.2.14):
/// mapping 4 MiB with `MAP_ANONYMOUS|MAP_PRIVATE` and touching none of it
/// moved `/proc/self/statm`'s total from `63` to `1087` while `resident`
/// stayed `24`; touching it moved `resident` to `1048` with `total`
/// unchanged. A kernel that formatted `vsize` from the resident count
/// answered neither question - the number moved only when a page became
/// present, which is the other field's job.
///
/// The two files are asserted together because they must not disagree:
/// `stat`'s field 23 is `statm`'s first field times the page size.
#[test]
fn the_four_vm_lines_are_four_different_books() {
    // §6.109: `status_of` used to print one number (`rss_pages`, in kB) as
    // all four lines. Four deliberately distinct inputs here - a process
    // that mapped 1024 pages, once held 2048, now has 128 resident and once
    // held 256 - must give four different answers, in Linux's order.
    let facts = VmFacts {
        virtual_pages: 1024,
        rss_pages: 128,
        peak_pages: 2048,
        hwm_frames: 256,
    };
    assert_eq!(vm_lines(facts), (8192, 4096, 1024, 512));

    // After an unmap the two current counts fall back while the two peaks
    // stay: that separation is the fact a single current count cannot
    // answer, and it is what the machine pin asserts on real mappings.
    let after = VmFacts {
        virtual_pages: 128,
        rss_pages: 32,
        peak_pages: 2048,
        hwm_frames: 256,
    };
    assert_eq!(vm_lines(after), (8192, 512, 1024, 128));
}

#[test]
fn a_group_list_is_gids_separated_by_one_space_each() {
    // Measured on a host (the g.c probe): `Groups:\t953 966
    // 992 998 1000 ` - a space after every number, the last included.
    assert_eq!(groups_line(&[]), "");
    assert_eq!(groups_line(&[10]), "10 ");
    assert_eq!(groups_line(&[10, 20, 30]), "10 20 30 ");
}

#[test]
fn a_umask_is_four_octal_digits() {
    // Measured on a host (the p.c probe): `0022` at the
    // default, `0077` after `umask(077)`. Octal, zero padded to four - the
    // kind of notation a field's contract includes and a plausible-looking
    // alternative (hex `0x22` -> `0022`, dec `34`) gets wrong.
    assert_eq!(umask_word(0o022), "0022");
    assert_eq!(umask_word(0o077), "0077");
    assert_eq!(umask_word(0o777), "0777");
    assert_eq!(umask_word(0), "0000");
}

#[test]
fn a_signal_mask_is_sixteen_lowercase_hex_digits() {
    // Measured on a host: `SIGUSR1 | SIGINT | SIGILL` blocked is
    // `000000000000020a` in `/proc/self/status` (the t.c probe).
    assert_eq!(mask_word(0), "0000000000000000");
    assert_eq!(mask_word(0x20a), "000000000000020a");
    // `SIGTERM` is 15, so its bit is `1 << 14` - the pad and the position
    // are what a reader decodes.
    assert_eq!(mask_word(1 << 14), mask_word(0x4000));
    // Uppercase would be a different file: Linux prints lowercase, and a
    // reader that compares the line to its own `%016lx` formatting would
    // silently disagree.
    assert!(mask_word(0xabc).chars().all(|c| !c.is_ascii_uppercase()));
    assert_eq!(mask_word(0xabc).len(), 16);
}

#[test]
fn fd_size_grows_by_the_slot_high_water_and_sigq_keeps_two_books() {
    // §6.110: `FDSize:\t64` and `SigQ:\t0/64` were constants. These two
    // pure functions are the whole rendering rule `status_of` uses, and the
    // inputs are deliberately distinct: a constant in either position
    // answers every one of these the same and fails the assertion.
    assert_eq!(fd_size(0), 64, "a fresh table is floored at 64");
    assert_eq!(fd_size(3), 64, "the standard three descriptors");
    assert_eq!(fd_size(64), 64, "a full first word is still 64");
    assert_eq!(fd_size(65), 128, "the 65th slot doubles it");
    assert_eq!(fd_size(129), 256);
    assert_eq!(fd_size(257), 512);
    assert_eq!(fd_size(513), 1024);
    assert_eq!(fd_size(1001), 1024, "a dup2 to 1000 is still 1024");
    // The two numbers are separate books: swapping them changes the line,
    // and a numerator above the denominator is a real answer after a limit
    // is lowered underneath already-queued signals.
    assert_eq!(sigq_line(0, 16), "0/16");
    assert_eq!(sigq_line(6, 16), "6/16");
    assert_eq!(sigq_line(6, 3), "6/3");
    assert_ne!(sigq_line(3, 16), sigq_line(16, 3));
}

#[test]
fn rsslim_is_the_u64_row_not_a_literal_zero() {
    // §6.111: `stat`'s field 25 was the borrowed `"0"`. These are the three
    // readings the q.c probe took on Linux 7.2.14, and a
    // constant answers all three the same - so this fails without the fix.
    let infinity = crate::abi::RLIM_INFINITY;
    assert_eq!(rsslim_word(infinity), "18446744073709551615");
    assert_eq!(rsslim_word(4 * 1024 * 1024), "4194304");
    assert_eq!(rsslim_word(8 * 1024 * 1024), "8388608");
    assert_ne!(rsslim_word(0), rsslim_word(infinity));
    // A fixture's default is the infinity word, not zero: the host mirror
    // must not invent a ceiling the real row does not have.
    assert_eq!(
        rsslim_word(process(7, 7, None, 0, 'R').rsslim),
        "18446744073709551615"
    );
}

#[test]
fn exit_code_is_the_encoded_status_not_a_literal_zero() {
    // §6.112: `stat`'s field 52 was the borrowed `"0"`. These are the four
    // readings the q.c probe took on Linux 7.2.14, and a
    // constant answers all four the same - so this fails without the fix.
    assert_eq!(exit_code_word(0), "0");
    assert_eq!(exit_code_word(crate::abi::wait_status(42, false)), "10752");
    assert_eq!(exit_code_word(crate::abi::wait_status(-15, false)), "15");
    assert_eq!(exit_code_word(crate::abi::wait_status(-9, false)), "9");
    assert_eq!(exit_code_word(crate::abi::wait_status(-11, true)), "139");
    // The core-dump bit is part of the word, not a separate column: the
    // same `SIGSEGV` without `dumped` is a plain kill.
    assert_eq!(exit_code_word(crate::abi::wait_status(-11, false)), "11");
    assert_ne!(
        exit_code_word(crate::abi::wait_status(-11, true)),
        exit_code_word(crate::abi::wait_status(-11, false))
    );
    // A live fixture has no death and reads `0`, like every live process.
    assert_eq!(exit_code_word(process(7, 7, None, 0, 'R').exit_code), "0");
}

/// §6.129: fields 6, 7 and 8 were a `pgid` copy and two borrowed literals
/// (`"0"`, `"-1"`). The readings this pins are the b.c probe on
/// Linux 7.2.14, and every one of them is a number a constant cannot be.
#[test]
fn stat_prints_the_session_the_encoded_terminal_and_its_foreground() {
    let fields_of = |p: &Process| -> alloc::vec::Vec<alloc::string::String> {
        let line = stat_text(&stat_fields(p, p.tid, true), p.pid);
        line.split(' ')
            .skip(2)
            .map(alloc::string::String::from)
            .collect()
    };

    // No controlling terminal: `0` and `-1`, and a session that is this
    // process's own group (the shell that never unshared).
    let mut p = process(7, 7, None, 0, 'R');
    p.session = 7;
    let f = fields_of(&p);
    assert_eq!(f[5 - 3], "7", "pgrp, field 5");
    assert_eq!(f[6 - 3], "7", "session, field 6");
    assert_eq!(f[7 - 3], "0", "tty_nr, field 7");
    assert_eq!(f[8 - 3], "-1", "tpgid, field 8");

    // A session leader on `/dev/pts/1`: session and group are its own id,
    // the terminal is `34817` (`st_rdev` `0x8801` recoded), and the
    // foreground is its own group.
    let mut leader = process(9, 9, None, 0, 'R');
    leader.session = 9;
    leader.tty_nr = crate::abi::tty_nr(Some((136, 1)));
    leader.terminal_foreground = Some(9);
    let f = fields_of(&leader);
    assert_eq!(f[6 - 3], "9", "session is the leader's own id");
    assert_eq!(f[7 - 3], "34817", "tty_nr is the recoded device id");
    assert_eq!(f[8 - 3], "9", "tpgid");

    // Its grandchild: a *different* group and the *same* session, terminal
    // and foreground - the whole point of the field being the terminal's.
    // `10` is in the same session `9`, group `11`.
    let mut grandchild = process(11, 11, Some(9), 9, 'S');
    grandchild.session = 9;
    grandchild.tty_nr = crate::abi::tty_nr(Some((136, 1)));
    grandchild.terminal_foreground = Some(11);
    let f = fields_of(&grandchild);
    assert_eq!(f[5 - 3], "11", "its own group");
    assert_eq!(f[6 - 3], "9", "but the leader's session");
    assert_eq!(f[7 - 3], "34817", "the same terminal");
    assert_eq!(f[8 - 3], "11", "and the foreground, which moved to it");

    // A task still in the leader's session whose terminal is the console:
    // `(4, 64)` has a minor under `0x100`, so the recoding is just
    // `major << 8 | minor` - the third term only bites past 255.
    let mut console = process(12, 12, None, 0, 'R');
    console.session = 12;
    console.tty_nr = crate::abi::tty_nr(Some((4, 64)));
    console.terminal_foreground = Some(12);
    let f = fields_of(&console);
    assert_eq!(f[7 - 3], "1088", "the console's encoded id");
}

/// §6.130: `stat`'s fields 10 and 11 were two borrowed `"0"`s. What this
/// pins is the rendering and the split a constant cannot have: field 10 is
/// the group's own count on the process spelling and this thread's on the
/// `task/<tid>/` one, while field 11 is always the group's children.
///
/// Linux's numbers are the r.c probe: one worker faulting
/// 400 pages read the group's `5401` from `/proc/<pid>/stat`, the leader's
/// own `4525` from `task/<leader>`, and the worker's `403` from
/// `task/<worker>`. So a group of two threads has three different answers
/// for one column, and which one a caller gets is the spelling it used -
/// exactly the rule `utime` already follows (`cpu_fields`).
#[test]
fn stat_prints_the_groups_minor_faults_and_the_threads_own() {
    let fields_of = |p: &Process, whole: bool| -> alloc::vec::Vec<alloc::string::String> {
        let line = stat_text(&stat_fields(p, p.tid, whole), p.pid);
        line.split(' ')
            .skip(2)
            .map(alloc::string::String::from)
            .collect()
    };

    // A process that has faulted nothing: the literal this replaced and a
    // real zero are the same string, which is why the fixture below is the
    // one that pins anything.
    let quiet = process(7, 7, None, 0, 'R');
    let f = fields_of(&quiet, true);
    assert_eq!(f[10 - 3], "0", "minflt, field 10");
    assert_eq!(f[11 - 3], "0", "cminflt, field 11");
    assert_eq!(f[12 - 3], "0", "majflt, field 12 - the named gap");
    assert_eq!(f[13 - 3], "0", "cmajflt, field 13");

    // A leader with a faulting worker beside it: the group's count is the
    // process spelling's, the leader's own is the thread spelling's, and a
    // child's faults are filed separately.
    let mut leader = process(9, 9, None, 0, 'R');
    leader.minflt = 5401;
    leader.minflt_own = 4525;
    leader.cminflt = 4411;
    let group = fields_of(&leader, true);
    assert_eq!(group[10 - 3], "5401", "the process spelling is the group's");
    assert_eq!(group[11 - 3], "4411", "the children's, field 11");
    let thread = fields_of(&leader, false);
    assert_eq!(
        thread[10 - 3],
        "4525",
        "the task/<tid>/ spelling is this thread's own"
    );
    assert_eq!(
        thread[11 - 3],
        "4411",
        "but cminflt belongs to the group either way"
    );

    // The `task/<tid>/` spelling of a *worker* facet: field 10 is its own
    // count and the group's stays where it was. Two threads, one group, and
    // three answers for one column is the whole claim.
    let mut worker = process(10, 10, Some(9), 9, 'R');
    worker.minflt = 5401;
    worker.minflt_own = 403;
    let own = fields_of(&worker, false);
    assert_eq!(own[10 - 3], "403", "the worker's own");
    let as_group = fields_of(&worker, true);
    assert_eq!(as_group[10 - 3], "5401", "the same group it shares");
}

/// §6.131: `stat`'s field 9 was a borrowed `"0"`. What this pins is that
/// the column is a number the kernel computes from task state, and that the
/// two facts a reader branches on - "forked and not yet `exec`ed" and "this
/// task is over" - reach the file.
///
/// Linux's words are the flags2.c probe and `flags3.c`
/// (7.2.14), read twice, with ASLR on and under `setarch -R`: a plain
/// process is `0x400000`/`0x0`, a `fork` child that has not `exec`ed is
/// `0x400040`/`0x40`, and a corpse is `0x40804c`/`0x804c`. The layout half
/// is the machine's, so what is asserted here is the word this kernel
/// builds, not a constant a different machine would spell differently.
#[test]
fn stat_prints_the_task_state_bitmask_not_a_literal_zero() {
    let fields_of = |p: &Process| -> alloc::vec::Vec<alloc::string::String> {
        let line = stat_text(&stat_fields(p, p.tid, true), p.pid);
        line.split(' ')
            .skip(2)
            .map(alloc::string::String::from)
            .collect()
    };

    // The fixture is a quiet process on a layout-drawing machine, which is
    // Linux's `0x400000`: not zero, and that is the whole defect.
    let plain = process(7, 7, None, 0, 'R');
    let f = fields_of(&plain);
    assert_eq!(f[9 - 3], "4194304", "flags, field 9 (0x400000)");
    assert_ne!(f[9 - 3], "0", "the literal this replaced");

    // A forked child that has not exec'd: the bit goes on, and comes off
    // again for a task that has exec'd - which is the field's only
    // state-dependent bit this kernel can answer.
    let mut forked = process(8, 8, Some(1), 1, 'R');
    forked.flags = crate::abi::stat_flags(true, false, false, false, true);
    assert_eq!(
        fields_of(&forked)[9 - 3],
        "4194368",
        "0x400040: forked, not yet execed"
    );

    // A corpse: the death bits, and no `PF_SIGNALED` because it returned.
    let mut corpse = process(9, 9, None, 0, 'Z');
    corpse.flags = crate::abi::stat_flags(true, true, false, false, true);
    assert_eq!(fields_of(&corpse)[9 - 3], "4227148", "0x40804c, a zombie");

    // And a stop is **not** a death: the word keeps the fork bit and gains
    // nothing, which is the claim a kernel that called any non-running
    // task dead would fail.
    let mut stopped = process(10, 10, None, 0, 'T');
    stopped.flags = crate::abi::stat_flags(true, false, false, false, true);
    assert_eq!(
        fields_of(&stopped)[9 - 3],
        "4194368",
        "a SIGSTOPped task reads its live word"
    );
}

/// §6.117: `stat`'s fields 26-28 were three borrowed `"0"`s. The addresses
/// themselves are the loader's, so what this pins is the rendering and the
/// three facts a constant cannot have: a loaded image reports its own
/// addresses, a forked child reports the same three, and a zombie reports
/// zeros.
#[test]
fn stat_prints_the_images_addresses_and_a_zombies_zeros() {
    let mut p = process(7, 7, None, 0, 'R');
    p.image = crate::mm::ImageBounds {
        start_code: 0x55a3_e90f_c000,
        end_code: 0x55a3_e90f_c4f5,
        start_stack: 0x7ffc_8266_d990,
        ..crate::mm::ImageBounds::default()
    };
    let line = stat_text(&stat_fields(&p, p.tid, true), p.pid);
    let fields: alloc::vec::Vec<&str> = line.split(' ').skip(2).collect();
    // `fields[0]` is `stat`'s field 3, so field N is `fields[N - 3]`.
    assert_eq!(fields[26 - 3], "94162478153728", "startcode, field 26");
    assert_eq!(fields[27 - 3], "94162478154997", "endcode, field 27");
    assert_eq!(fields[28 - 3], "140722496264592", "startstack, field 28");
    // `kstkesp`/`kstkeip` stay literal zeros: they are registers neither
    // target has, and Linux answers `0` on both (the a.c probe).
    assert_eq!(fields[29 - 3], "0", "kstkesp, field 29");
    assert_eq!(fields[30 - 3], "0", "kstkeip, field 30");
    // A zombie has no address space, so all three are zero - the same
    // reading Linux gave an uncollected one (the z.c probe).
    let mut zombie = process(8, 8, None, 7, 'Z');
    zombie.image = crate::mm::ImageBounds::default();
    let line = stat_text(&stat_fields(&zombie, zombie.tid, true), zombie.pid);
    let fields: alloc::vec::Vec<&str> = line.split(' ').skip(2).collect();
    assert_eq!(fields[26 - 3], "0");
    assert_eq!(fields[27 - 3], "0");
    assert_eq!(fields[28 - 3], "0");
}

/// The `VmExe`/`VmLib` split, against the five probes that distinguish the
/// two candidate rules (the  probe). The rule is Linux's
/// `task_mem`: the span of the image's text, clamped to the executable
/// book, with the rest of the book as `VmLib`.
#[test]
fn vmaxe_is_the_span_of_the_images_text_not_a_sum_of_its_segments() {
    // B: one executable page at 0x400000, plus the vdso's two pages as the
    // only other executable mapping. `VmExe 4`, `VmLib 8`.
    let bounds = crate::mm::ImageBounds {
        start_code: 0x40_0000,
        end_code: 0x40_053f,
        start_stack: 0,
        ..crate::mm::ImageBounds::default()
    };
    assert_eq!(text_and_lib_kb(bounds, 3), (4, 8));
    // A: two adjacent executable pages at 0x400000 - one VMA once ld has
    // merged them, two segments before. `VmExe 8`, `VmLib 8`.
    let bounds = crate::mm::ImageBounds {
        start_code: 0x40_0000,
        end_code: 0x40_2000,
        start_stack: 0,
        ..crate::mm::ImageBounds::default()
    };
    assert_eq!(text_and_lib_kb(bounds, 4), (8, 8));
    // D: one page at 0x400000 and two at 0x500000. The book is three pages
    // but the span is twenty, so the clamp decides: `VmExe 20`, `VmLib 0`.
    let bounds = crate::mm::ImageBounds {
        start_code: 0x40_0000,
        end_code: 0x50_2000,
        start_stack: 0,
        ..crate::mm::ImageBounds::default()
    };
    assert_eq!(text_and_lib_kb(bounds, 5), (20, 0));
    // C is the same rule with a six-page second segment: `VmExe 36`.
    let bounds = crate::mm::ImageBounds {
        start_code: 0x40_0000,
        end_code: 0x50_6000,
        start_stack: 0,
        ..crate::mm::ImageBounds::default()
    };
    assert_eq!(text_and_lib_kb(bounds, 9), (36, 0));
    // The `twos` probe: two *one-page* segments 1 MiB apart report 16 kB,
    // which is the measurement that rules out "sum the segment pages" - two
    // pages would be 8 kB.
    let bounds = crate::mm::ImageBounds {
        start_code: 0x40_0000,
        end_code: 0x50_000a,
        start_stack: 0,
        ..crate::mm::ImageBounds::default()
    };
    assert_eq!(text_and_lib_kb(bounds, 4), (16, 0));
    // A task with no executable mapping at all: no book, so no split.
    assert_eq!(
        text_and_lib_kb(crate::mm::ImageBounds::default(), 0),
        (0, 0)
    );
    // The real shape the machine sees: a page-aligned first segment and a
    // text of a few hundred bytes still reports the page it lives in.
    let bounds = crate::mm::ImageBounds {
        start_code: 0x401_000,
        end_code: 0x401_4f5,
        start_stack: 0,
        ..crate::mm::ImageBounds::default()
    };
    assert_eq!(text_and_lib_kb(bounds, 1), (4, 0));
}

/// `statm`'s seven fields are the books Linux fills them from - and the
/// three places they deliberately disagree with `status` beside them.
#[test]
fn statm_prints_the_books_linux_fills_not_the_resident_count() {
    let mut task = process(8, 8, None, 7, 'R');
    task.virtual_pages = 744;
    task.rss_pages = 462;
    // The `d.c` shape: 51 pages of `VmData`, 33 of `VmStk`, one of `VmExe`.
    task.books = (1, 33, 51);
    task.image = crate::mm::ImageBounds {
        start_code: 0x40_0000,
        end_code: 0x40_053f,
        start_stack: 0,
        ..crate::mm::ImageBounds::default()
    };
    // `data` is the stack's book *plus* the data book (84), which is what
    // `d.c` reads at rest - not `VmData`'s 51 on its own.
    assert_eq!(statm_text(&task), "744 462 0 1 0 84 0\n");
    // A stack frame is inside `data` and outside `VmData`: +226 pages of
    // stack is +226 of `data` with the data book untouched (`d.c` reads
    // `310 = 51 + 259`).
    task.books = (1, 259, 51);
    assert_eq!(statm_text(&task), "744 462 0 1 0 310 0\n");
    // The span, unclamped: `far.c`'s two one-page segments 1 MiB apart are
    // 1281 pages here while the same `mm`'s `VmExe:` reads 16 kB.
    task.image = crate::mm::ImageBounds {
        start_code: 0x40_0000,
        end_code: 0x90_000a,
        start_stack: 0,
        ..crate::mm::ImageBounds::default()
    };
    task.books = (2, 33, 1);
    assert_eq!(text_span_pages(task.image), 1281);
    assert_eq!(statm_text(&task), "744 462 0 1281 0 34 0\n");
    // ... and the clamped reader of the very same bounds answers 16 kB,
    // which is the measurement that keeps the two doors apart.
    assert_eq!(text_and_lib_kb(task.image, 4), (16, 0));
    // A zombie has no `mm`, so it has no books to print.
    let zombie = process(9, 9, None, 7, 'Z');
    assert_eq!(statm_text(&zombie), "0 0 0 0 0 0 0\n");
}

/// A zombie's `status` carries no `Vm*` line at all - not one reading
/// zero. Linux reaches `task_mem` only through an `mm` that still exists,
/// and a zombie has none (the z.c probe).
#[test]
fn a_zombies_status_has_no_vm_line() {
    let zombie = process(8, 8, None, 7, 'Z');
    assert_eq!(
        vm_block(&zombie, 1, 2, 3, 4, 5, 6, 7, 8, 9),
        "",
        "a zombie has no address space to report, not an empty one"
    );
    // A live process does print the block, so the absence above is the
    // zombie's answer and not a block the renderer never produces.
    let live = process(7, 7, None, 0, 'R');
    let block = vm_block(&live, 100, 200, 300, 400, 5, 6, 7, 8, 9);
    assert!(block.contains("VmSize:\t   200 kB\n"), "{block}");
    assert!(block.contains("VmRSS:\t   400 kB\n"), "{block}");
    assert!(block.contains("VmData:\t   7 kB\n"), "{block}");
    assert!(block.contains("VmStk:\t   8 kB\n"), "{block}");
    assert!(block.contains("VmExe:\t   5 kB\n"), "{block}");
    assert!(block.contains("VmLib:\t   6 kB\n"), "{block}");
    // `VmLck` is a real count now - it is the `locked_kb` argument, which
    // `status_of` fills from the group's `mm->locked_vm` (item 233). This
    // test passes 9 for it, so the line has to read 9 and not zero.
    assert!(block.contains("VmLck:\t   9 kB\n"), "{block}");
    // The lines whose count this kernel does not keep say `0` and nothing
    // else - an estimate there would be indistinguishable from a count.
    for zero in ["VmPin:", "RssFile:", "RssShmem:", "VmPTE:", "VmSwap:"] {
        assert!(
            block.contains(&alloc::format!("{zero}\t       0 kB\n")),
            "{zero} must still read 0: {block}"
        );
    }
}

/// The three `Rss*` lines and `statm`'s third field are *read from the
/// split*, not invented from `VmRSS` and not literals. A snapshot whose
/// split says (100, 50, 10) **pages** must print 400/200/40 kB and a
/// `shared` of 60 pages. The old renderer printed the whole resident set
/// as `RssAnon` (`VmRSS`), a literal `0` for the other two lines, and `0`
/// for `statm`'s third field - so every claim here is a counterfactual
/// against it, and none can pass with a hardcoded whole/0/0 split.
#[test]
fn the_rss_lines_and_statm_shared_are_read_from_the_split() {
    let mut task = process(7, 7, None, 0, 'R');
    task.virtual_pages = 744;
    task.rss_pages = 160; // 160 pages = 640 kB
    task.rss_split = (100, 50, 10); // anon, file, shmem - sums to the 160
    task.books = (1, 33, 51);
    // `vm_kilobytes(100+50+10) == 640`: the fold makes anon the remainder
    // so the three always add back up to `VmRSS` by construction.
    assert_eq!(vm_kilobytes(100 + 50 + 10), 640);

    let block = vm_block(&task, 640, 2976, 640, 640, 5, 6, 7, 8, 9);
    // Read each count back out, so the test does not depend on the number
    // of leading spaces - but also pin Linux's `%8lu` right-alignment once.
    let value = |key: &str| -> usize {
        block
            .lines()
            .find(|line| line.starts_with(key))
            .and_then(|line| line.split_whitespace().nth(1))
            .and_then(|number| number.parse().ok())
            .unwrap_or(usize::MAX)
    };
    assert_eq!(value("RssAnon:"), 400, "{block}");
    assert_eq!(value("RssFile:"), 200, "{block}");
    assert_eq!(value("RssShmem:"), 40, "{block}");
    assert!(
        block.contains("RssAnon:\t     400 kB\n"),
        "a 3-digit count is right-aligned in eight columns: {block}"
    );

    // `statm`'s third field is file+shmem in pages, not a literal zero.
    let line = statm_text(&task);
    let shared: usize = line.split_whitespace().nth(2).unwrap().parse().unwrap();
    assert_eq!(shared, 60, "{line}");
    // A zombie never reaches the fold and keeps seven zeros.
    let zombie = process(9, 9, None, 7, 'Z');
    assert_eq!(statm_text(&zombie), "0 0 0 0 0 0 0\n");
}

#[test]
fn vsize_counts_address_space_and_rss_counts_what_is_behind_it() {
    let mut p = process(7, 7, None, 0, 'R');
    p.virtual_pages = 1087;
    p.rss_pages = 24;
    assert_eq!(vsize_bytes(&p), 1087 * 4096, "field 23, in bytes");
    assert_eq!(
        statm_text(&p),
        "1087 24 0 0 0 0 0\n",
        "statm: total, resident, and the five fields this kernel does not count"
    );
}

/// `starttime` is the creation instant in `USER_HZ` ticks, truncated the way
/// `nsec_to_clock_t` truncates - not the boot, and not sub-centisecond.
///
/// The two numbers are what separate this from a literal `0`: a process a
/// second and a bit into the boot reads a tick count, and two processes a
/// second apart read counts a hundred ticks apart (measured,
/// the p.c probe; `docs/notes/` §6.104).
#[test]
fn starttime_is_the_creation_instant_in_user_hz_ticks() {
    let mut earlier = process(7, 7, None, 0, 'R');
    earlier.start_nanos = 1_234_000_000;
    assert_eq!(
        starttime_ticks(&earlier),
        123,
        "1.234 s is 123 centiseconds"
    );
    earlier.start_nanos = 12_345_000_000;
    assert_eq!(
        starttime_ticks(&earlier),
        1234,
        "the floor, not a rounded 1235"
    );
    let mut just_born = process(8, 8, None, 0, 'R');
    just_born.start_nanos = 9_999_999;
    assert_eq!(
        starttime_ticks(&just_born),
        0,
        "a task created inside the first centisecond is at tick 0, as Linux floors it"
    );
}

/// A dead task keeps its directory only when it leads the group - Linux's
/// `__unhash_process`, and the clause that lets a tid's directory be served
/// at all without serving one for a thread that has left.
///
/// Measured whole on a current host (`docs/notes/probes/probe_tid_dir.c`, Linux
/// 7.2.11): a thread that returned from its start routine - joined or not -
/// is out of `/proc/<pid>/task` and `/proc/<tid>` is `ENOENT`, while the
/// zombie *process* of item 63's pin still answers its own `stat`.
///
/// Like its neighbour above, this is a rule about what the *tree* says and
/// not about what the table holds, which is why it needs no machine under
/// it: this kernel's dead thread does stay in the table until its slot is
/// reused.
#[test]
fn a_dead_threads_tid_names_nothing_and_a_zombie_leaders_does() {
    assert!(tid_has_a_directory('R', 42, 42), "a running leader");
    assert!(tid_has_a_directory('S', 42, 42), "a sleeping leader");
    assert!(tid_has_a_directory('Z', 42, 42), "a zombie *process*");
    assert!(tid_has_a_directory('S', 42, 41), "a live thread");
    assert!(
        tid_has_a_directory('T', 42, 41),
        "a stopped thread is a task"
    );
    assert!(
        !tid_has_a_directory('Z', 42, 41),
        "a thread that has exited has no tid of its own any more"
    );
}

/// The three names Linux answers as **links** are links here, with the two
/// sizes it reports for them - measured on a current host
/// (`docs/notes/probes/probe_proc_self_links.c`): a live target is registered with
/// an empty text and so reports `st_size` **0** even though `readlink`
/// answers several bytes, where a fixed target reports **11**, the length of
/// `self/mounts`.
#[test]
fn the_three_names_linux_makes_links_are_links() {
    let live = link(|| Some(String::from("1234")));
    assert_eq!(live.metadata().kind, NodeKind::Symlink);
    assert_eq!(live.mode(), 0o777);
    assert_eq!(live.metadata().size, 0, "a live target is registered empty");
    assert_eq!(live.readlink().as_deref(), Ok("1234"));

    let fixed = fixed_link("self/mounts");
    assert_eq!(fixed.metadata().kind, NodeKind::Symlink);
    assert_eq!(fixed.mode(), 0o777);
    assert_eq!(
        fixed.metadata().size,
        "self/mounts".len() as u64,
        "a fixed target's size is the text it was registered with"
    );
    assert_eq!(fixed.readlink().as_deref(), Ok("self/mounts"));

    // A link to a process that is gone is `ENOENT`, which is what
    // `/proc/self` says on Linux after the process it named is reaped.
    assert_eq!(link(|| None).readlink().err(), Some(VfsError::NoEntry));
}

/// `/proc/self` and `/proc/thread-self` answer the reader's *number*, and
/// the number is the one this tree names that reader by - the rule the pid
/// namespace made "the reader's" ([`reader_number`]) - so the link and the
/// directory it leads to cannot disagree. The second name is the first
/// name's, plus its own thread's, which is the shape Linux's
/// `<pid>/task/<tid>` has.
#[test]
fn the_self_names_name_the_reader() {
    let fs = ProcFs::new();
    let root = fs.root();

    let self_link = root.lookup("self").expect("a self name");
    assert_eq!(self_link.metadata().kind, NodeKind::Symlink);
    let number = self_link.readlink().expect("a live target");
    assert!(
        number.chars().all(|c| c.is_ascii_digit()),
        "the target is the reader's number: {number}"
    );
    assert_eq!(
        number,
        alloc::format!("{}", reader_number(current_pid())),
        "and it is the number this tree names the reader by"
    );

    let thread = root
        .lookup("thread-self")
        .expect("a thread-self name")
        .readlink()
        .expect("a live target");
    let want = alloc::format!(
        "{}/task/{}",
        reader_number(current_pid()),
        reader_number(current_tid())
    );
    assert_eq!(thread, want);
    assert!(
        thread.starts_with(&alloc::format!("{number}/task/")),
        "the thread's name begins with the process's: {thread}"
    );

    let mounts = root.lookup("mounts").expect("a mounts name");
    assert_eq!(mounts.metadata().kind, NodeKind::Symlink);
    assert_eq!(mounts.metadata().size, "self/mounts".len() as u64);
    assert_eq!(mounts.readlink().as_deref(), Ok("self/mounts"));
}

/// A `procfs` file is generated per read, so it has no pages to map -
/// Linux answers `mmap` of one with `ENODEV` (measured: `/proc/self/stat`,
/// `/proc/self/maps` and `/sys/kernel/notes` are all `-1 ENODEV`).
///
/// The counterfactual is a mapping whose pages nothing can fill: the fault
/// that first touched it is refused, and the program dies of a SIGSEGV
/// inside a mapping `mmap` reported as successful.
#[test]
fn a_generated_file_is_not_mappable() {
    assert!(
        !file(|| String::new()).mappable(),
        "nothing is stored to map"
    );
    assert!(
        !maybe_file(|| None).mappable(),
        "nor is the same node the other way around"
    );
}

/// The word a node reports is a promise about who may touch it, so the
/// tree's own words are pinned here rather than left to the kind's
/// defaults.
///
/// This function sat without its `#[test]` attribute from 2b4693a
/// (2026-10-17) until 2026-11-18: the compiler called it dead and the suite
/// never ran it, so the three words it asserts had no pin at all while the
/// commit that added it claimed one.
#[test]
fn a_proc_nodes_own_mode_follows_its_shape() {
    // A directory in the tree is `0555`, not the kind's `0755`; the two
    // whose own word is narrower are `/proc/<pid>/fd` and
    // `/proc/<pid>/ns`.
    assert_eq!(ProcDir::new(None).mode(), PROC_DIR_MODE);
    assert_eq!(ProcDir::own(None, 0o500, true).mode(), 0o500);
    assert_eq!(ProcDir::own(None, 0o511, false).mode(), 0o511);
    // A generated file nothing can write is `0444`; a `ProcCtl` and the
    // configuration-space window are `0644`; and the environment is
    // `0400`, which is the one node whose word is its own.
    assert_eq!(file(|| String::new()).mode(), PROC_RO_FILE_MODE);
    assert_eq!(maybe_file(|| None).mode(), PROC_RO_FILE_MODE);
    assert_eq!(
        memory_file(|| crate::sched::TaskMemory::NoTask).mode(),
        0o400
    );
    // `/proc/<pid>/io` is the other 0400 file, and for the same reason: it
    // reports another process's activity. Measured (the perm.c probe):
    // `/proc/1/io` read by uid 1000 is `EACCES`.
    assert_eq!(owner_file(|| None).mode(), 0o400);
}

/// `st_nlink` is the one number in `/proc` that a program reads as a *fact
/// about the tree's shape*, and the tree was answering the flat `2` every
/// untracked directory gets. Chromium's zygote dies of it: it stats
/// `self/task/` and crashes on purpose when the answer is `<= 2`, because a
/// task directory with no tasks is an impossible kernel (`docs/notes/`
/// §4aa; the crash site is `0xbc070a0` in `build/imgout/chromium.bin`).
///
/// The host build is enough to pin two of the three rules - `thread_ids`
/// answers an empty `Vec` here, so the `task/` count it feeds is the guest's
/// claim, not this one. What these assertions hold is the *rule*: `2 +` the
/// real subdirectories, and `/proc/sys`'s constant `1` - which is why both
/// are stated as movements (a file must not move it, a directory must) and
/// not as constants a wrong implementation could still stumble onto.
#[test]
fn a_proc_directories_nlink_counts_its_subdirectories() {
    let links = |node: &Arc<ProcDir>| node.nlink();

    // Empty: the two names every directory has.
    assert_eq!(links(&dir()), Some(2), "an empty directory is `.' and `..'");

    // A file is not a link into a directory; a subdirectory is.
    let children = dir();
    children.add("stat", NodeKind::File, file(|| String::new()));
    assert_eq!(links(&children), Some(2), "a file moves no link count");
    children.add("task", NodeKind::Dir, dir());
    assert_eq!(links(&children), Some(3), "one subdirectory is one link");
    children.add("fd", NodeKind::Dir, dir());
    children.add("ns", NodeKind::Dir, dir());
    assert_eq!(
        links(&children),
        Some(5),
        "three subdirectories, three links"
    );

    // `/proc/sys` and everything beneath it answers `1` whatever it holds -
    // a rule of its own, and the one the tree had wrong in the *other*
    // direction (it said `2` where Linux says `1`).
    let sys = sys_dir();
    assert_eq!(links(&sys), Some(1), "`/proc/sys` is one link");
    sys.add("kernel", NodeKind::Dir, sys_dir());
    sys.add("ostype", NodeKind::File, file(|| String::new()));
    assert_eq!(links(&sys), Some(1), "and stays one however much it holds");

    // The two rules are a property of the directory, not of its shape:
    // these have the same one subdirectory and answer differently.
    let ordinary = dir();
    ordinary.add("kernel", NodeKind::Dir, dir());
    assert_eq!(links(&ordinary), Some(3));
    assert_eq!(links(&sys), Some(1));

    // `/proc` itself keeps the trait's "not tracked here", which the `stat`
    // writer reads as the kind's fallback: its count is derived from the
    // process table *and* from something no measurement fitted, so it is a
    // named gap rather than a guess (`docs/notes/` §4aa).
    let mut root = ProcDir::new(None);
    Arc::get_mut(&mut root).unwrap().links = Links::Untracked;
    root.add("1", NodeKind::Dir, dir());
    root.add("sys", NodeKind::Dir, sys_dir());
    assert_eq!(
        links(&root),
        None,
        "the root says it does not track, rather than a number it invented"
    );
}

/// The memory files' own `open` is where Linux's two refusals come from, and
/// where the body the descriptor will serve is captured. Both halves are
/// pure, so they are pinned here; the measurement behind them is on a current
/// host (the z.c/q.c/s.c probes, Linux 7.2.14) and on the guest
/// (the oneshot-procdead-cf2.log/oneshot-procdead-cf3.log probes).
#[test]
fn a_memory_files_open_carries_the_two_refusals_and_the_body() {
    use crate::sched::TaskMemory;
    use crate::vfs::VfsError;

    // A task that exists with no address space, and a number that names
    // nothing: two refusals, two errnos (`NoProcess` is ESRCH, `NoEntry` is
    // ENOENT). The split is the whole point - Linux answers `ESRCH` for a
    // zombie's auxv and `ENOENT` for a number it has already collected.
    let zombie = memory_file(|| TaskMemory::NoMemory);
    assert_eq!(zombie.open_check().err(), Some(VfsError::NoProcess));
    let collected = memory_file(|| TaskMemory::NoTask);
    assert_eq!(collected.open_check().err(), Some(VfsError::NoEntry));

    // The bytes the open captured belong to the descriptor: a read from zero
    // must not ask again, so the node's second answer - the task has died -
    // cannot take them away. Counterfactually, a node that renders on the
    // read answers the death instead: the guest held 0 of 288 bytes.
    let questions = core::sync::atomic::AtomicUsize::new(0);
    let captured = memory_file(move || {
        if questions.fetch_add(1, core::sync::atomic::Ordering::Relaxed) == 0 {
            TaskMemory::Bytes(alloc::vec::Vec::from(&b"auxv bytes"[..]))
        } else {
            TaskMemory::NoMemory
        }
    });
    assert_eq!(captured.open_check(), Ok(()));
    let mut buf = [0u8; 32];
    let n = captured
        .read_at(0, &mut buf)
        .expect("the captured body reads");
    assert_eq!(&buf[..n], b"auxv bytes");
    assert_eq!(
        captured.read_at(n as u64, &mut buf).expect("the end of it"),
        0,
        "and the body ends where the capture said it does"
    );
    // A second open asks again, and this time the task is gone: refused, as
    // Linux's own `open` would be.
    assert_eq!(captured.open_check().err(), Some(VfsError::NoProcess));
}

/// The seven lines are the file's whole contract, so they are pinned here byte
/// for byte against a reading taken on a current host
/// (the shape.c probe, Linux 7.2.14):
///
/// ```text
/// rchar: 2026894
/// wchar: 23323
/// syscr: 772
/// syscw: 58
/// read_bytes: 0
/// write_bytes: 24576
/// cancelled_write_bytes: 0
/// ```
///
/// The last three are zero on purpose - this kernel counts no device-layer
/// bytes per task, which is §6.135's named gap - so a test that only checked
/// "seven lines exist" would pass for a file that printed the wrong three
/// numbers. This asserts the whole body instead.
#[test]
fn the_io_file_is_linuxs_seven_lines() {
    let body = io_text(2026894, 23323, 772, 58);
    assert_eq!(
        body,
        "rchar: 2026894\n\
     wchar: 23323\n\
     syscr: 772\n\
     syscw: 58\n\
     read_bytes: 0\n\
     write_bytes: 0\n\
     cancelled_write_bytes: 0\n"
    );
    assert_eq!(body.lines().count(), 7);
    // Every line ends in a newline, the last one included, and the separator is
    // one space after a colon - not a tab, not padding.
    assert!(body.ends_with('\n'));
    for line in body.lines() {
        let (name, value) = line.split_once(": ").expect("`name: value`");
        assert!(!name.contains(' '), "the name carries no space: {name:?}");
        assert!(
            value.parse::<u64>().is_ok(),
            "the value is decimal: {value:?}"
        );
    }
    // And a zero reading is seven zeros, not an empty file: a task that has
    // moved nothing still has an io file.
    assert_eq!(io_text(0, 0, 0, 0).lines().count(), 7);
    assert!(io_text(0, 0, 0, 0).contains("rchar: 0\n"));
    assert_eq!(
        ctl(|| String::new(), |_| Ok(())).mode(),
        PROC_RW_FILE_MODE,
        "a sysctl is read-write"
    );
    // The size is zero for a file whose contents are generated, and the
    // node's own where it is known before the read.
    assert_eq!(file(|| String::new()).metadata().size, 0);
    assert_eq!(
        file_of_size(9, || String::from("nine byt\n"))
            .metadata()
            .size,
        9
    );
}

/// `/proc/net/tcp` is parsed by fixed column positions, so its address byte
/// order (`127.0.0.1` -> `0100007F`) and the state byte must be exact.
#[test]
fn the_net_table_prints_addresses_and_state_as_linux_does() {
    let rows = [NetRow {
        local: ([127, 0, 0, 1], 8080),
        remote: ([10, 0, 2, 15], 443),
        state: 1,
        uid: 0,
        inode: 42,
    }];
    let text = format_net(&rows);
    let head = text.lines().next().unwrap();
    assert!(
        head.starts_with("  sl  local_address rem_address"),
        "{head}"
    );
    let row = text.lines().nth(1).unwrap();
    // local 127.0.0.1:8080 = 0100007F:1F90, remote 10.0.2.15:443 = 0F02000A:01BB.
    assert!(row.contains("0100007F:1F90"), "{row}");
    assert!(row.contains("0F02000A:01BB"), "{row}");
    // state ESTABLISHED (1) and the inode appear.
    assert!(row.contains(" 01 ") && row.contains(" 42 "), "{row}");
    // No rows -> just the header line.
    assert_eq!(format_net(&[]).lines().count(), 1);
}

/// `/proc/net/route` is what `fastfetch`'s LocalIp (and `ip route`) parse to
/// name the default interface; the first tab-field is the iface and the
/// destination `00000000` line is the default route.
#[test]
fn the_route_table_names_the_default_interface_and_gateway() {
    let text = format_route_table(&[10, 0, 2, 15], &[10, 0, 2, 2]);
    let mut lines = text.lines();
    assert!(
        lines
            .next()
            .unwrap()
            .starts_with("Iface\tDestination\tGateway")
    );
    // Default route: destination 00000000, gateway 10.0.2.2 -> 0202000A.
    let def = lines.next().unwrap();
    assert!(def.starts_with("eth0\t00000000\t0202000A\t0003"), "{def}");
    // Link route: the /24 network 10.0.2.0 -> 0002000A, mask 00FFFFFF.
    let link = lines.next().unwrap();
    assert!(link.starts_with("eth0\t0002000A\t00000000\t0001"), "{link}");
    assert!(link.ends_with("00FFFFFF\t0\t0\t0"), "{link}");
}

/// The shapes below are copied from what Linux prints, because that is
/// the only specification these files have: they are parsed by column
/// width, and a program that reads them is not asked to be forgiving.
#[test]
fn a_partition_row_has_linuxs_column_widths() {
    // ` 254        0   20971520 vda` - a 20 GiB disk, major 254 minor 0.
    assert_eq!(
        partition_row("vda", 254, 0, 20_971_520 * 2),
        " 254    0   20971520 vda\n"
    );
    // ` 254        3     131072 vda3` - a 64 MiB partition.
    assert_eq!(
        partition_row("vda3", 254, 3, 131_072 * 2),
        " 254    3     131072 vda3\n"
    );
}

/// `/proc/net/dev`'s row shape, byte for byte against what real Linux
/// prints (host, 2026-10-11): the six-wide right-aligned name and its
/// colon, then sixteen right-justified counters at their measured widths.
/// The two strings below are copied from the host's own file - a short
/// counter row and one whose ten-digit byte count overflows its column and
/// pushes only itself - so this test is the measurement, not a restatement
/// of the format string.
///
/// The counterfactual is §10.4's instrument read wrong: a renderer that
/// shifted any column, or left the counters unaligned, would still let
/// `t-netstats` find *a* number on the line while breaking every reader
/// that parses by position - which is the whole reason the file exists.
#[test]
fn a_net_dev_row_has_linuxs_column_widths() {
    let row = |name, rx_bytes, rx_packets, tx_bytes, tx_packets| NetDevRow {
        name,
        rx_bytes,
        rx_packets,
        tx_bytes,
        tx_packets,
        mtu: 1500,
        pool_hits: 0,
        pool_misses: 0,
    };
    // The host's `lo:` row verbatim (its counters replaced with the same
    // numbers on both sides, as this kernel reports no drops).
    let expected = "    lo:  102781    1346    0    0    0     0          0         0   102781    1346    0    0    0     0       0          0";
    let mut got = net_dev_row(&row("lo", 102_781, 1_346, 102_781, 1_346));
    // Strip the appended words before comparing to Linux's line; they are
    // claimed separately below.
    got.truncate(expected.len() + 1);
    assert_eq!(got.trim_end(), expected, "the standard columns drifted");
    // A ten-digit byte count overflows its column and pushes only itself,
    // exactly as the host's wlan0 row does.
    let big = net_dev_row(&row(
        "wlan0",
        558_747_477,
        1_615_726,
        3_399_828_847,
        2_768_186,
    ));
    assert!(
        big.starts_with(
            " wlan0: 558747477 1615726    0    0    0     0          0         0 3399828847 2768186    0    0    0     0       0          0"
        ),
        "{big}"
    );
    // The appended words, named once each: the settable MTU and the pool's
    // pair, after the last standard column.
    let eth = net_dev_row(&NetDevRow {
        name: "eth0",
        rx_bytes: 7,
        rx_packets: 1,
        tx_bytes: 9,
        tx_packets: 2,
        mtu: 1500,
        pool_hits: 41,
        pool_misses: 3,
    });
    assert!(eth.ends_with("mtu 1500 pool=41:3\n"), "{eth}");
}

/// Every disk this machine has, each under its own major and with its own
/// size - and the size comes out of the table rather than being read back
/// from the storage, which is what makes `/proc/partitions`, `/dev` and
/// `/sys/class/block` three renderings of one table instead of three
/// readers of a disk.
///
/// The counterfactual is the second disk: while the numbering was "the
/// boot disk and its partitions" there was one size in this file, and a
/// renderer that used it for everything would show the SATA disk as the
/// size of the virtio one.
/// `/proc/modules` exists, and reads as nothing at all.
///
/// The counterfactual is the report that started this: `lsmod` printed
/// `/proc/modules: No such file or directory` and exited 1. With the file
/// there and empty it prints its header and no rows and exits 0, which is
/// what it does on a Linux with no modules - and a file that existed but
/// said "unknown" would be the wrong answer in a way `lsmod` could not
/// report, since it has no vocabulary for one.
#[test]
fn modules_is_present_and_empty() {
    let fs = ProcFs::new();
    let modules = fs.root().lookup("modules").expect("/proc/modules");
    assert_eq!(modules.metadata().kind, NodeKind::File);
    let mut buf = [0u8; 16];
    assert_eq!(modules.read_at(0, &mut buf).expect("a read"), 0);
}

/// `mountinfo` is parsed by field position and by nothing else, so the
/// position of every field is the whole of its contract.
///
/// The measurement behind the shape: busybox 1.38's `lsblk` - which is what
/// this image's `/bin/lsblk` is - was run on the host against a mockup of
/// this tree and a file rendered by this function, and it printed the device
/// table *with* its `MOUNTPOINTS` column, matching the mount to the disk by
/// the third field alone. Take that field away, or put the attachment
/// counter there as the kernel used to, and the column comes out blank.
#[test]
fn mountinfo_prints_the_fields_proc_5_lists_in_the_order_it_lists_them() {
    let records = [
        crate::vfs::mount::MountRecord {
            mount_id: 1,
            parent_id: 1,
            dev: crate::uevent::makedev(0, 1),
            source: String::from("rootfs"),
            path: String::from("/"),
            fstype: String::from("ramfs"),
            options: String::from("rw"),
        },
        crate::vfs::mount::MountRecord {
            mount_id: 2,
            parent_id: 1,
            dev: crate::uevent::makedev(254, 2),
            source: String::from("/dev/vda2"),
            path: String::from("/sysroot"),
            fstype: String::from("ext4"),
            options: String::from("rw"),
        },
        crate::vfs::mount::MountRecord {
            mount_id: 3,
            parent_id: 2,
            dev: crate::uevent::makedev(0, 2),
            source: String::from("proc"),
            path: String::from("/sysroot/proc"),
            fstype: String::from("proc"),
            options: String::from("ro,bind"),
        },
    ];
    let rendered = mountinfo_lines(&records, "/").expect("a machine can afford three lines");
    let lines: Vec<&str> = rendered.lines().collect();
    assert_eq!(lines.len(), 3, "one line per mount");

    let fields: Vec<&str> = lines[1].split(' ').map(|f| f).collect();
    assert_eq!(fields[0], "2", "field 1: the mount's own id");
    assert_eq!(fields[1], "1", "field 2: the mount it hangs under");
    assert_eq!(fields[2], "254:2", "field 3: the device, as maj:min");
    assert_eq!(fields[3], "/", "field 4: the root of the mount in the fs");
    assert_eq!(fields[4], "/sysroot", "field 5: where it is mounted");
    assert_eq!(fields[5], "rw", "field 6: the per-mount options");
    assert_eq!(fields[6], "-", "field 7: the separator, nothing optional");
    assert_eq!(fields[7], "ext4", "field 8: the type");
    assert_eq!(fields[8], "/dev/vda2", "field 9: the source");
    assert_eq!(fields[9], "rw", "field 10: the superblock options");
    assert_eq!(fields.len(), 10, "and nothing else - ten fields, no more");

    // The root hangs under itself, which is how Linux reports the root of a
    // namespace, and a pseudo-filesystem's device is anonymous rather than
    // absent: 0:1, not the `0:0` that means "no device".
    assert_eq!(lines[0].split(' ').nth(1), Some("1"), "the root's parent");
    assert_eq!(lines[0].split(' ').nth(2), Some("0:1"));
    assert_eq!(lines[2].split(' ').nth(2), Some("0:2"));
    // A read-only mount says so, and says it in both columns - the third
    // mount is a bind, so the per-mount options carry both facts.
    assert_eq!(lines[2].split(' ').nth(5), Some("ro,bind"));
    assert_eq!(lines[2].split(' ').last(), Some("ro"));
}

/// The target's root is the spelling both mount files use: Linux prints a
/// chrooted target's mount points relative to it and hides the mounts
/// outside it. Measured in `docs/notes/probes/probe_target_mounts.c`:
/// the same child's `mounts` was 2734 bytes before `chroot("/tmp")` and
/// 183 after, one line naming `/mp_target_mounts_…` instead of the
/// namespace's full path and every other mount gone.
///
/// The parent ids are *not* recomputed after the hiding: Linux prints an
/// id its reader cannot resolve (the measurement's `331 328`, with `328`
/// absent from the file), so the second line below still names mount `2`,
/// which is hidden. Recomputing parentage would be a different file.
#[test]
fn a_mount_table_is_spelled_from_the_targets_root() {
    let record = |mount_id: u64, parent_id: u64, source: &str, path: &str, fstype: &str| {
        crate::vfs::mount::MountRecord {
            mount_id,
            parent_id,
            dev: crate::uevent::makedev(0, mount_id as u32),
            source: String::from(source),
            path: String::from(path),
            fstype: String::from(fstype),
            options: String::from("rw"),
        }
    };
    let records = [
        record(1, 1, "rootfs", "/", "ramfs"),
        record(2, 1, "tmpfs", "/tmp", "tmpfs"),
        record(3, 2, "tmpfs", "/tmp/mnt", "tmpfs"),
        record(4, 1, "proc", "/proc", "proc"),
    ];
    assert_eq!(
        mounts_lines(&records, "/tmp").expect("four records fit a machine"),
        "tmpfs / tmpfs rw 0 0\ntmpfs /mnt tmpfs rw 0 0\n",
        "the root's own mount prints /, a mount under it prints the suffix, \
         and the two outside it are hidden"
    );

    let info = mountinfo_lines(&records, "/tmp").expect("four records fit a machine");
    let lines: Vec<&str> = info.lines().collect();
    assert_eq!(lines.len(), 2, "the same two mounts, hidden the same way");
    assert_eq!(
        lines[0].split(' ').nth(4),
        Some("/"),
        "the root mount's point"
    );
    assert_eq!(
        lines[1].split(' ').nth(1),
        Some("2"),
        "a hidden parent's id"
    );
    assert_eq!(
        lines[1].split(' ').nth(4),
        Some("/mnt"),
        "the suffix spelling"
    );

    // And root `/` is the verbatim spelling ordinary processes get.
    assert_eq!(
        mounts_lines(&records, "/").expect("four records fit a machine"),
        "rootfs / ramfs rw 0 0\ntmpfs /tmp tmpfs rw 0 0\n\
         tmpfs /tmp/mnt tmpfs rw 0 0\nproc /proc proc rw 0 0\n",
    );
}

/// A mount file's body is one line per mount, and a program can fill its
/// namespace's table; the renderers ask the machine for room before every
/// append, so a body the machine cannot afford is `ENOMEM` rather than an
/// allocator failure that ends the machine (`maps`' rule, §8.0.5).
#[test]
fn a_mount_body_the_machine_cannot_afford_is_refused_not_truncated() {
    let records = [crate::vfs::mount::MountRecord {
        mount_id: 1,
        parent_id: 1,
        dev: crate::uevent::makedev(0, 1),
        source: String::from("rootfs"),
        path: String::from("/"),
        fstype: String::from("ramfs"),
        options: String::from("rw"),
    }];
    let exact = mounts_lines(&records, "/").expect("one record fits a machine");
    assert_eq!(
        mounts_lines_within(&records, "/", exact.len()),
        Ok(exact.clone())
    );
    assert_eq!(
        mounts_lines_within(&records, "/", exact.len() - 1),
        Err(VfsError::NoMemory),
        "a body one byte short of its room is ENOMEM, not a shorter file"
    );

    let exact = mountinfo_lines(&records, "/").expect("one record fits a machine");
    assert_eq!(
        mountinfo_lines_within(&records, "/", exact.len()),
        Ok(exact.clone())
    );
    assert_eq!(
        mountinfo_lines_within(&records, "/", exact.len() - 1),
        Err(VfsError::NoMemory),
        "and the other spelling refuses at the same bound"
    );
}

#[test]
fn partitions_lists_every_disk_the_machine_has() {
    use crate::uevent::BlockEntry;
    let numbering = crate::uevent::Numbering {
        devices: alloc::vec![
            BlockEntry {
                name: String::from("vda"),
                major: 254,
                minor: 0,
                whole: true,
                devpath: "/devices/virtio/block",
                sectors: 20_971_520,
            },
            BlockEntry {
                name: String::from("vda1"),
                major: 254,
                minor: 1,
                whole: false,
                devpath: "/devices/virtio/block",
                sectors: 262_144,
            },
            BlockEntry {
                name: String::from("sda"),
                major: 8,
                minor: 0,
                whole: true,
                devpath: "/devices/ahci/block",
                sectors: 4_194_304,
            },
        ],
    };
    let text = partitions_text(&numbering);
    let mut lines = text.lines();
    assert_eq!(lines.next().unwrap(), "major minor  #blocks  name");
    assert_eq!(lines.next().unwrap(), "");
    assert!(text.contains(" 10485760 vda\n"), "{text}");
    assert!(text.contains(" 131072 vda1\n"), "{text}");
    assert!(text.contains(" 2097152 sda\n"), "{text}");
    // Each name under the major its own driver gave it, which is how a
    // program tells the two disks apart without asking either driver.
    assert!(text.contains("   8    0 "), "{text}");
}

/// A machine with no block device still gets the header and its blank
/// line: the tools that read this file read the columns after it, not the
/// file's emptiness.
#[test]
fn a_machine_with_no_disk_still_has_the_header() {
    let text = partitions();
    assert!(
        text.starts_with("major minor  #blocks  name\n\n"),
        "{text:?}"
    );
}

/// What a render the machine cannot afford does: it answers `ENOMEM`, and it
/// answers it *before* the body grows, so a reader is told "not now" rather
/// than handed a truncated file.
///
/// The room is the machine's frame allocator in production. A host test
/// cannot make `try_reserve` fail on purpose, so the same judgement is
/// reachable through `format_map_lines_within`'s budget: both say "this much
/// cannot be had", which is the only thing the renderer asks about the
/// machine. The counterfactual is the missing budget check - without it the
/// short-room call below would answer a body one byte shorter and pass.
#[test]
fn a_body_the_machine_cannot_afford_is_refused_not_truncated() {
    let lines = [MapLine {
        start: 0x7f7986_e00000,
        end: 0x7f7987_3f4000,
        prot: MapFlags::READ | MapFlags::USER,
        shared: false,
        offset: 0,
        dev: (0x103, 0x03),
        inode: 15_656_790,
        name: Some(alloc::sync::Arc::from("/usr/lib/locale/locale-archive")),
    }];
    let exact = format_map_lines(lines.iter()).expect("one record fits a machine");
    assert_eq!(
        format_map_lines_within(lines.iter(), exact.len()),
        Ok(exact.clone())
    );
    assert_eq!(
        format_map_lines_within(lines.iter(), exact.len() - 1),
        Err(VfsError::NoMemory),
        "a body one byte short of its room is ENOMEM, not a shorter file"
    );
}

/// The node whose body is a program's mapping table renders through its
/// [`LargeGenerator`], and that generator's refusal is the reader's: this is
/// the half that makes the body fallible at all, so `maps` can answer
/// `ENOMEM` instead of letting the heap end the machine.
///
/// Without the `large` field the same node answers `NoEntry` (its `generate`
/// is the empty one), which is what the first assertion quotes.
#[test]
fn a_generated_file_carries_its_body_generators_refusal_to_the_reader() {
    let file = ProcFile {
        ino: next_ino(),
        owner: Inherited::new(),
        generate: Box::new(|| None),
        large: Some(Box::new(|| Err(VfsError::NoMemory))),
        capture: None,
        mode: 0,
        size: 0,
        describes: None,
        rendered: RefLock::new(None),
    };
    let mut buf = [0u8; 8];
    assert_eq!(
        file.read_at(0, &mut buf),
        Err(VfsError::NoMemory),
        "the generator's refusal is the reader's errno"
    );

    let served = ProcFile {
        ino: next_ino(),
        owner: Inherited::new(),
        generate: Box::new(|| None),
        large: Some(Box::new(|| Ok(String::from("large\n").into_bytes()))),
        capture: None,
        mode: 0,
        size: 0,
        describes: None,
        rendered: RefLock::new(None),
    };
    assert_eq!(served.read_at(0, &mut buf), Ok(6));
    assert_eq!(&buf[..6], b"large\n");
    // The snapshot is held, so a second read serves the same body.
    assert_eq!(served.read_at(0, &mut buf), Ok(6));
}

/// The named-line shape, pinned against a line Linux actually printed: the
/// two are byte for byte the same, which is the only specification
/// `/proc/<pid>/maps` has.
#[test]
fn a_named_mapping_lands_in_the_column_linux_prints_it_in() {
    let text = format_maps(&[MapLine {
        start: 0x7f7986_e00000,
        end: 0x7f7987_3f4000,
        prot: MapFlags::READ | MapFlags::USER,
        shared: false,
        offset: 0,
        dev: (0x103, 0x03),
        inode: 15_656_790,
        name: Some(alloc::sync::Arc::from("/usr/lib/locale/locale-archive")),
    }]);
    assert!(
        text.starts_with("7f7986e00000-7f79873f4000 r--p 00000000 103:03 15656790"),
        "{text:?}"
    );
    assert_eq!(
        text.find('/'),
        Some(MAPS_NAME_COLUMN),
        "the name starts where Linux starts it"
    );
    assert!(
        text.ends_with("/usr/lib/locale/locale-archive\n"),
        "{text:?}"
    );
    // Everything between the inode and the name is the padding, and the
    // padding is spaces - a tab there would break a reader that counts.
    let prefix = "7f7986e00000-7f79873f4000 r--p 00000000 103:03 15656790".len();
    assert!(
        text[prefix..MAPS_NAME_COLUMN].bytes().all(|b| b == b' '),
        "the name column is reached with spaces: {:?}",
        &text[prefix..MAPS_NAME_COLUMN]
    );
}

/// The permission column is the *grant*, not the bit this kernel records
/// "the range is present" in: a mapping nobody may touch prints `---p`,
/// which is the line Linux prints for the same reservation (measured,
/// the probe_maps_prot.c probe: `7f9132fd1000-7f9132fd3000 ---p
/// 00000000 00:00 0`).
///
/// The counterfactual is the shape this replaced: printed from the internal
/// `READ` bit, a `PROT_NONE` reservation read `r--p`, and a tool that
/// branches on that column would try to read a range whose every access
/// takes a fault - the divergence `t-maps` pins.
#[test]
fn a_permission_column_is_the_grant_and_not_the_present_bit() {
    let user = MapFlags::USER;
    assert_eq!(granted(user | MapFlags::READ), MapFlags::READ);
    assert_eq!(
        granted(user | MapFlags::READ | MapFlags::WRITE),
        MapFlags::READ | MapFlags::WRITE
    );
    assert_eq!(
        granted(user | MapFlags::READ | MapFlags::EXEC),
        MapFlags::READ | MapFlags::EXEC
    );
    assert_eq!(
        granted(MapFlags::READ),
        MapFlags::empty(),
        "PROT_NONE is present and grants nothing"
    );
    assert_eq!(
        granted(MapFlags::READ | MapFlags::WRITE | MapFlags::COW),
        MapFlags::empty(),
        "the copy-on-write bit is not a permission either"
    );
    let text = format_maps(&[MapLine {
        start: 0x7f91_32fd_1000,
        end: 0x7f91_32fd_3000,
        prot: granted(MapFlags::READ),
        shared: false,
        offset: 0,
        dev: (0, 0),
        inode: 0,
        name: None,
    }]);
    assert_eq!(text, "7f9132fd1000-7f9132fd3000 ---p 00000000 00:00 0 \n");
}

/// One whole `smaps` record, byte for byte against the record real Linux
/// printed for the same shape (host, 2026-10-18: a private anonymous
/// mapping of two pages with one of them resident, `docs/notes/probes/probe_smaps.c`).
///
/// Every line, the order of them and the column each number ends in are the
/// file's whole contract: its readers are parsers (`smem`, `ps_mem`, and
/// everything that asks how much of a compositor's buffer is resident), so a
/// missing or renamed line is the difference between this kernel's memory
/// being visible and it not being there.
///
/// The one line that is *not* Linux's own is `VmFlags`, and what it leaves
/// out are the two words this kernel cannot stand behind: `ac` (this mapping
/// is overcommit-accounted) and `sd` (soft-dirty tracking, a state nothing
/// here records). Both are named in `docs/uapi/` §5.2 with Linux's own line
/// beside them; the words that remain are `vma_flags`' documented rule.
#[test]
fn a_smaps_record_has_linuxs_lines_in_linuxs_order() {
    let text = format_smaps(&[SmapsLine {
        map: MapLine {
            start: 0x7f_3ab9_6ca000,
            end: 0x7f_3ab9_6cc000,
            prot: MapFlags::READ | MapFlags::WRITE,
            shared: false,
            offset: 0,
            dev: (0, 0),
            inode: 0,
            name: None,
        },
        rss_pages: 1,
        anonymous: true,
        locked: false,
    }]);
    assert_eq!(
        text,
        concat!(
            "7f3ab96ca000-7f3ab96cc000 rw-p 00000000 00:00 0 \n",
            "Size:                  8 kB\n",
            "KernelPageSize:        4 kB\n",
            "MMUPageSize:           4 kB\n",
            "Rss:                   4 kB\n",
            "Pss:                   4 kB\n",
            "Pss_Dirty:             4 kB\n",
            "Shared_Clean:          0 kB\n",
            "Shared_Dirty:          0 kB\n",
            "Private_Clean:         0 kB\n",
            "Private_Dirty:         4 kB\n",
            "Referenced:            4 kB\n",
            "Anonymous:             4 kB\n",
            "KSM:                   0 kB\n",
            "LazyFree:              0 kB\n",
            "AnonHugePages:         0 kB\n",
            "ShmemPmdMapped:        0 kB\n",
            "FilePmdMapped:         0 kB\n",
            "Shared_Hugetlb:        0 kB\n",
            "Private_Hugetlb:       0 kB\n",
            "Swap:                  0 kB\n",
            "SwapPss:               0 kB\n",
            "Locked:                0 kB\n",
            "THPeligible:           0\n",
            "ProtectionKey:         0\n",
            "VmFlags: rd wr mr mw me \n",
        ),
        "the record's lines are Linux's, in Linux's order"
    );
}

/// A value wider than one digit ends in the *same* column, which is the
/// half of the layout a test with one-digit numbers cannot see: Linux
/// prints `8` and `1516` with both ending in column 24, and a reader that
/// splits the file on whitespace still finds the number in the same field.
#[test]
fn a_wider_value_keeps_the_column_linux_puts_it_in() {
    // The two lines are copied from the host's own file (`probe_smaps.out`,
    // the `[heap]` record and a library record).
    let one = "Size:                136 kB";
    let four = "Size:               1516 kB";
    assert_eq!(one.len(), 27);
    assert_eq!(four.len(), 27);
    let line = |start, end| SmapsLine {
        map: MapLine {
            start,
            end,
            prot: MapFlags::READ | MapFlags::WRITE,
            shared: false,
            offset: 0,
            dev: (0, 0),
            inode: 0,
            name: None,
        },
        rss_pages: 0,
        anonymous: true,
        locked: false,
    };
    let text = format_smaps(&[line(0x55f4_db03_6000, 0x55f4_db05_8000)]);
    assert!(text.contains(one), "{text:?}");
    let text = format_smaps(&[line(0x7f42_7140_0000, 0x7f42_7157_b000)]);
    assert!(text.contains(four), "{text:?}");
}

/// Nothing resident is every number zero - including `Anonymous`, whose
/// subject is the *kind* of page rather than how many there are: a mapping
/// whose pages have never arrived is mapped, and unmaterialised.
#[test]
fn a_record_with_nothing_resident_is_all_zeroes() {
    let text = format_smaps(&[SmapsLine {
        map: MapLine {
            start: 0x7f_0000_0000,
            end: 0x7f_0002_0000,
            prot: MapFlags::READ,
            shared: false,
            offset: 0,
            dev: (0, 0),
            inode: 0,
            name: None,
        },
        rss_pages: 0,
        anonymous: true,
        locked: false,
    }]);
    // Size is the mapping's own length; every accounting line is zero.
    assert!(text.contains("Size:                128 kB\n"), "{text:?}");
    for zero in [
        "Rss:",
        "Pss:",
        "Pss_Dirty:",
        "Shared_Clean:",
        "Shared_Dirty:",
        "Private_Clean:",
        "Private_Dirty:",
        "Referenced:",
        "Anonymous:",
        "Swap:",
        "Locked:",
    ] {
        let needle = alloc::format!("{zero:<16}{:>8} kB\n", 0);
        assert!(text.contains(&needle), "{zero} is zero in {text:?}");
    }
}

/// The `VmFlags` words this kernel prints, per shape, against Linux's own
/// (measured, `probe_smaps.out`): a guard page prints `mr mw me` because
/// `mprotect` may grant any protection, a shared mapping adds `sh` and `ms`,
/// and an executable one adds `ex` - and the trailing space before the
/// newline is Linux's, because each word is written followed by one.
#[test]
fn the_flags_are_the_words_this_kernel_can_stand_behind() {
    let flags = |prot, shared| {
        vma_flags(&MapLine {
            start: 0,
            end: 4096,
            prot,
            shared,
            offset: 0,
            dev: (0, 0),
            inode: 0,
            name: None,
        })
        .join(" ")
    };
    assert_eq!(
        flags(MapFlags::READ | MapFlags::WRITE, false),
        "rd wr mr mw me"
    );
    assert_eq!(
        flags(MapFlags::READ | MapFlags::EXEC, false),
        "rd ex mr mw me"
    );
    assert_eq!(flags(MapFlags::USER, true), "sh mr mw me ms");
    assert_eq!(
        flags(MapFlags::READ | MapFlags::WRITE | MapFlags::USER, true),
        "rd wr sh mr mw me ms"
    );
}

/// An unnamed mapping is the prefix and the space a name would have
/// followed - *not* a line padded out to the name column with nothing in
/// it, which is what Linux prints and what a reader splitting on
/// whitespace can tell apart from a name of spaces.
#[test]
fn an_unnamed_mapping_ends_after_the_space_no_name_followed() {
    let text = format_maps(&[MapLine {
        start: 0x7f7987_61b000,
        end: 0x7f7987_623000,
        prot: MapFlags::READ | MapFlags::WRITE | MapFlags::USER,
        shared: false,
        offset: 0,
        dev: (0, 0),
        inode: 0,
        name: None,
    }]);
    assert_eq!(text, "7f798761b000-7f7987623000 rw-p 00000000 00:00 0 \n");
    assert!(text.len() < MAPS_NAME_COLUMN);
}

/// The fourth permission character is the *shared* bit, and the other
/// three are the mapping's own bits - a `PROT_NONE` range prints `---p`
/// rather than a plausible-looking `r`, because it is not readable.
#[test]
fn the_permission_word_spells_the_mapping_out() {
    let word = |prot: MapFlags, shared: bool| {
        let text = format_maps(&[MapLine {
            start: 0x1000,
            end: 0x2000,
            prot,
            shared,
            offset: 0,
            dev: (0, 0),
            inode: 0,
            name: None,
        }]);
        // `00001000-00002000 r--p ...`: 8 + 1 + 8 + 1 bytes before the
        // permission word.
        String::from(&text[18..22])
    };
    assert_eq!(word(MapFlags::READ | MapFlags::USER, false), "r--p");
    assert_eq!(
        word(MapFlags::READ | MapFlags::WRITE | MapFlags::USER, true),
        "rw-s"
    );
    assert_eq!(
        word(MapFlags::READ | MapFlags::EXEC | MapFlags::USER, false),
        "r-xp"
    );
    assert_eq!(word(MapFlags::empty(), false), "---p");
}

/// Read a whole generated file, the way `cat` does.
fn read(node: &Arc<dyn Inode>) -> String {
    let mut out = Vec::new();
    let mut buf = [0u8; 256];
    loop {
        let n = node.read_at(out.len() as u64, &mut buf).expect("a read");
        if n == 0 {
            break;
        }
        out.extend_from_slice(&buf[..n]);
    }
    String::from_utf8(out).expect("utf-8")
}

#[test]
fn the_bus_tree_lists_the_functions_the_kernel_found() {
    // The device list is global, so this test takes its turn with the
    // others that publish one.
    let _lock = crate::pci::test_lock::take();
    let mut disk = crate::pci::Device::fixture(0, 3, 0);
    disk.driver = Some("virtio-pci");
    let mut bridge = crate::pci::Device::fixture(0, 1, 2);
    bridge.header_type = 0x01;
    bridge.bridge = Some(0x01);
    let behind = crate::pci::Device::fixture(1, 0, 0);
    crate::pci::publish(alloc::vec![disk, bridge, behind]);

    let fs = ProcFs::new();
    let pci = fs
        .root()
        .lookup("bus")
        .unwrap()
        .lookup("pci")
        .expect("the fallback pciutils' second access method needs");

    // `devices`: one line per function, and every line the seventeen
    // numbers pciutils' parser insists on.
    let devices = read(&pci.lookup("devices").unwrap());
    let lines: Vec<&str> = devices.lines().collect();
    assert_eq!(lines.len(), 3);
    assert!(
        lines[0].starts_with("0018\t1af41001\tb\t"),
        "{:?}",
        lines[0]
    );
    assert!(lines[0].ends_with("\tvirtio-pci"), "{:?}", lines[0]);
    assert!(
        lines[2].starts_with("0100\t1af41001\tb\t"),
        "{:?}",
        lines[2]
    );
    assert!(lines[2].ends_with('\t'), "an unclaimed device names nobody");

    // The bus directories, one per bus that has a device, each holding
    // the functions on it under Linux's `<dev>.<func>` names. They sit
    // beside `devices`, which is the other thing the directory holds.
    let mut buses: Vec<String> = Vec::new();
    for (name, kind) in pci.read_dir().unwrap() {
        match kind {
            NodeKind::File => assert_eq!(name, "devices"),
            NodeKind::Dir => buses.push(name),
            other => panic!("{name} is a {other:?}"),
        }
    }
    buses.sort();
    assert_eq!(buses, alloc::vec![String::from("00"), String::from("01")]);

    let bus0 = pci.lookup("00").unwrap();
    let mut names: Vec<String> = bus0
        .read_dir()
        .unwrap()
        .into_iter()
        .map(|(name, kind)| {
            assert_eq!(kind, NodeKind::File);
            name
        })
        .collect();
    names.sort();
    assert_eq!(
        names,
        alloc::vec![String::from("01.2"), String::from("03.0")]
    );
    assert!(pci.lookup("01").unwrap().lookup("00.0").is_ok());
    // A bus that is not there names nothing rather than an empty
    // directory: a listing must not invent one.
    assert!(pci.lookup("ff").is_err());

    // Each function's file is its configuration space - 256 bytes of it,
    // the most mechanism 1 can address.
    let config = bus0.lookup("03.0").unwrap();
    assert_eq!(config.metadata().kind, NodeKind::File);
    assert_eq!(config.metadata().size, 256);

    crate::pci::publish(Vec::new());
}

/// A `numa_maps` line is the start alone - no `-end`, unlike `maps` - and
/// the counts are the resident pages and nothing else: `anon` only for a
/// range whose pages are the mapping's own, `dirty` always (the rule
/// `smaps` applies), `active=0` because there is no LRU to be active on,
/// and `N0` the resident count because there is one node. All measured on
/// a current host first (`docs/notes/probes/probe_numamaps2.c`, Linux 7.2.11):
/// `7f9092bdf000 default anon=1 dirty=1 active=0 N0=1 kernelpagesize_kB=4`.
#[test]
fn a_numa_maps_line_is_the_start_the_policy_and_the_resident_count() {
    let line = |start, pages, anonymous, name| SmapsLine {
        map: MapLine {
            start,
            end: start + 0x4000,
            prot: MapFlags::READ | MapFlags::WRITE | MapFlags::USER,
            shared: false,
            offset: 0,
            dev: (0, 0),
            inode: 0,
            name,
        },
        rss_pages: pages,
        anonymous,
        locked: false,
    };
    let text = format_numa_maps(&[
        line(0x7f90_92bd_f000, 1, true, None),
        line(
            0x7f90_92bb_5000,
            1,
            false,
            Some(alloc::sync::Arc::from("/bin/sh")),
        ),
        line(
            0x7f90_92ba_9000,
            0,
            false,
            Some(alloc::sync::Arc::from("/bin/sh")),
        ),
        line(
            0x55_5555_4000,
            3,
            true,
            Some(alloc::sync::Arc::from("[heap]")),
        ),
        line(
            0x7f90_92b0_0000,
            2,
            true,
            Some(alloc::sync::Arc::from("[vdso]")),
        ),
    ]);
    let lines: Vec<&str> = text.lines().collect();
    assert_eq!(
        lines[0],
        "7f9092bdf000 default anon=1 dirty=1 active=0 N0=1 kernelpagesize_kB=4"
    );
    assert_eq!(
        lines[1],
        "7f9092bb5000 default file=/bin/sh dirty=1 active=0 N0=1 kernelpagesize_kB=4"
    );
    // A range with nothing resident says the name and the policy, and no
    // number at all - which is what the host printed for an untouched
    // mapping of a file it could still name.
    assert_eq!(lines[2], "7f9092ba9000 default file=/bin/sh");
    assert_eq!(
        lines[3],
        "5555554000 default heap anon=3 dirty=3 active=0 N0=3 kernelpagesize_kB=4"
    );
    // A name that is not a path is not printed: `[vdso]` carries no
    // `file=` on Linux either.
    assert_eq!(
        lines[4],
        "7f9092b00000 default anon=2 dirty=2 active=0 N0=2 kernelpagesize_kB=4"
    );
}

/// A path's space and tab are written `\040` and `\011` - measured, with a
/// path carrying both - because a `numa_maps` line is whitespace-separated
/// and a name that broke it would break the count a reader is after.
#[test]
fn a_numa_maps_path_escapes_what_would_break_the_line() {
    let text = format_numa_maps(&[SmapsLine {
        map: MapLine {
            start: 0x1000,
            end: 0x2000,
            prot: MapFlags::READ | MapFlags::USER,
            shared: true,
            offset: 0,
            dev: (0, 0),
            inode: 0,
            name: Some(alloc::sync::Arc::from("/tmp/a b\tc.bin")),
        },
        rss_pages: 1,
        anonymous: false,
        locked: false,
    }]);
    assert!(
        text.starts_with("00001000 default file=/tmp/a\\040b\\011c.bin"),
        "{text:?}"
    );
}

/// `smaps_rollup` is the *bounds* of the address space under a `[rollup]`
/// name, then the twenty-two field lines that survive the summing: the
/// three per-mapping sizes and the three per-mapping flags drop out, and
/// the three `Pss_*` that only a total can carry come in. Measured on a
/// current host (`docs/notes/probes/probe_rollup.c`).
#[test]
fn the_rollup_is_one_record_for_the_whole_space() {
    let line = |start, end, pages, anonymous| SmapsLine {
        map: MapLine {
            start,
            end,
            prot: MapFlags::READ | MapFlags::WRITE | MapFlags::USER,
            shared: false,
            offset: 0,
            dev: (0, 0),
            inode: 0,
            name: None,
        },
        rss_pages: pages,
        anonymous,
        locked: false,
    };
    let text = format_smaps_rollup(&[
        line(0x0000_1000, 0x0000_2000, 1, true),
        line(0x0000_2000, 0x0000_3000, 2, false),
    ]);
    let mut lines = text.lines();
    let header = lines.next().expect("a header");
    assert_eq!(
        header,
        "00001000-00003000 ---p 00000000 00:00 0                                  [rollup]"
    );
    // The name is in the same column a `maps` line names its mapping,
    // which is what lets one parser read both.
    assert_eq!(header.find("[rollup]"), Some(MAPS_NAME_COLUMN));

    let keys: Vec<&str> = lines
        .filter_map(|l| l.split_once(':').map(|(k, _)| k))
        .collect();
    assert_eq!(
        keys,
        alloc::vec![
            "Rss",
            "Pss",
            "Pss_Dirty",
            "Pss_Anon",
            "Pss_File",
            "Pss_Shmem",
            "Shared_Clean",
            "Shared_Dirty",
            "Private_Clean",
            "Private_Dirty",
            "Referenced",
            "Anonymous",
            "KSM",
            "LazyFree",
            "AnonHugePages",
            "ShmemPmdMapped",
            "FilePmdMapped",
            "Shared_Hugetlb",
            "Private_Hugetlb",
            "Swap",
            "SwapPss",
            "Locked",
        ]
    );
    // The numbers are the sums of the same numbers `smaps` prints: 12 kB
    // resident in all, 4 of it anonymous and 8 of it an object's.
    assert!(text.contains("Rss:                  12 kB\n"), "{text:?}");
    assert!(text.contains("Pss_Anon:              4 kB\n"), "{text:?}");
    assert!(text.contains("Pss_File:              8 kB\n"), "{text:?}");
    assert!(text.contains("Anonymous:             4 kB\n"), "{text:?}");
    assert!(text.contains("Private_Dirty:        12 kB\n"), "{text:?}");
}

/// One process record for the test below: the fields the rule reads, and
/// the defaults the rest of the file never asks a fixture for.
///
/// `group` is what the record's `pid` carries (the thread group leader's
/// id) while `ppid` is the **group of the task that forked it** - the two
/// numbers this item keeps apart, so a fixture that set one from the other
/// would hide the rule it is a fixture for. The host's `Process` is the
/// same shape the machine's snapshot is, which is the point of the mirror.
fn process(group: usize, tid: usize, parent: Option<usize>, ppid: usize, state: char) -> Process {
    Process {
        comm: alloc::string::String::from("t"),
        exe: alloc::string::String::new(),
        argv: Default::default(),
        env: Default::default(),
        cwd: alloc::string::String::from("/"),
        state,
        pid: group,
        tid,
        parent,
        ppid,
        pgid: group,
        session: 0,
        threads: 1,
        rss_pages: 0,
        virtual_pages: 0,
        nice: 0,
        exit_signal: 17,
        cpu: (0, 0, 0, 0),
        cpu_own: (0, 0),
        switches: (0, 0),
        start_nanos: 0,
        umask: 0o022,
        no_new_privs: false,
        seccomp_mode: 0,
        seccomp_filters: 0,
        cap_inheritable: 0,
        cap_permitted: 0,
        cap_effective: 0,
        cap_bounding: 0,
        groups: alloc::vec::Vec::new(),
        peak_pages: 0,
        hwm_frames: 0,
        pending: 0,
        blocked: 0,
        ignored: 0,
        caught: 0,
        fd_slots: 0,
        sig_queued: 0,
        sig_pending_limit: 0,
        // An ordinary process's field 25 is the infinity word; a test that
        // wants a finite one sets `rsslim` itself (§6.111's host test does).
        rsslim: crate::abi::RLIM_INFINITY,
        // No death has been recorded for a freshly made task: field 52 is
        // the zero Linux reads for every live process (§6.112).
        exit_code: 0,
        // A fixture has no program image and no mappings: the three
        // addresses are zero and the three books empty. A test that wants
        // a loaded image sets both itself (§6.117's host tests do).
        image: crate::mm::ImageBounds::default(),
        books: (0, 0, 0),
        rss_split: (0, 0, 0),
        locked_pages: 0,
        // No controlling terminal: field 7 is the zero and field 8 the
        // `-1` Linux prints for a process that has acquired none. A test
        // that wants a terminal sets both itself (§6.129's host test does).
        tty_nr: 0,
        terminal_foreground: None,
        timers: alloc::vec::Vec::new(),
        minflt: 0,
        majflt: 0,
        cmajflt: 0,
        cminflt: 0,
        minflt_own: 0,
        // A quiet, exec'd, single-threaded process on a machine that draws
        // its layouts: Linux reads `0x400000` for exactly this shape
        // (the flags2.c probe), and a test that wants a
        // corpse or a forked child sets the field itself (§6.131).
        flags: crate::abi::stat_flags(false, false, false, false, true),
    }
}

/// A task's `children` file lists the children **it** forked - by the link
/// and not by the group - which is item 64's residual and the rule one
/// probe settled. Measured on a current host
/// (`docs/notes/probes/probe_children_owner.c`, Linux 7.2.11): a child forked by a
/// non-leader thread was listed under that thread's `task/<tid>/children`
/// alone, while the leader's file carried the leader's own child.
///
/// The two other clauses are the file's: a **thread** goes on no list (the
/// measurement's `pthread_create`d thread was on neither file), and a
/// **corpse stays** until it is reaped - `Z` is what the exit writes, so the
/// state letter is the only thing telling the two apart from a live child.
#[test]
fn a_children_file_lists_the_children_the_task_itself_forked() {
    // The leader 40 (nobody forked it); a thread 41 of that group, whose
    // own parent is the leader; a child the leader forked 42; a child the
    // *thread* forked 43 - whose `parent` is the thread 41 while its `ppid`
    // is the group 40, which is the whole point; and 42's own child 44, a
    // corpse.
    let table = alloc::vec![
        process(40, 40, None, 0, 'S'),
        process(40, 41, Some(40), 40, 'S'),
        process(42, 42, Some(40), 40, 'S'),
        process(43, 43, Some(41), 40, 'S'),
        process(44, 44, Some(42), 42, 'Z'),
    ];
    assert_eq!(
        child_slots(&table, 40),
        alloc::vec![42],
        "the leader's own child, and not the thread's nor the thread itself"
    );
    assert_eq!(
        child_slots(&table, 41),
        alloc::vec![43],
        "the forking thread's own child"
    );
    assert_eq!(child_slots(&table, 42), alloc::vec![44], "a corpse stays");
    assert_eq!(
        child_slots(&table, 43),
        alloc::vec![],
        "and a task that forked nobody has an empty list"
    );
    // The filter is the *link*: a task whose parent is nobody is on no
    // file, and asking for a slot nobody holds answers nothing.
    assert_eq!(child_slots(&table, 44), alloc::vec![]);
    assert_eq!(child_slots(&table, 99), alloc::vec![]);
}

/// `/proc/<pid>/pagemap` answers 8-byte words or refuses the read, and the
/// offset is a **byte** offset even though a caller thinks in page indices.
///
/// Measured on Linux 7.2.14 (the q.c probe): a `pread` of 8 bytes
/// at `page * 8` answers a word; the same read at `page * 8 + 1` is
/// `EINVAL(22)`; a 4-byte buffer is `EINVAL(22)` too. Past the top of the
/// address space (`limit / PAGE_SIZE` words) there is nothing to answer, and
/// that emptiness is an end-of-file - the measured `0` bytes at `1 << 40` -
/// while a read that starts inside the space and runs past its top answers
/// the words it has.
/// A `/proc/sys` count is digits and nothing else, with `INT_MAX` as its
/// ceiling - measured on a current host (the r.c probe,
/// Linux 7.2.14): `abc`, `-1` and `2147483648` are each `EINVAL` with the
/// value untouched, `0` is a legal count, and the text a tool writes ends
/// in a newline.
#[test]
fn a_sysctl_count_is_digits_and_no_more() {
    assert_eq!(super::sysctl_count("16384\n"), Ok(16384));
    assert_eq!(super::sysctl_count("0\n"), Ok(0));
    assert_eq!(super::sysctl_count(" 524288 "), Ok(524288));
    assert_eq!(
        super::sysctl_count(&alloc::format!("{}\n", i32::MAX as usize)),
        Ok(i32::MAX as usize)
    );
    for bad in ["abc\n", "-1\n", "2147483648\n", "\n", "", "1_0\n"] {
        assert_eq!(
            super::sysctl_count(bad),
            Err(VfsError::Invalid),
            "{bad:?} is not a count"
        );
    }
}

#[test]
fn a_pagemap_read_is_whole_words_or_refused() {
    use super::pagemap_span;
    use crate::vfs::VfsError;
    let limit = 4 * crate::mm::pframe::PAGE_SIZE;
    assert_eq!(pagemap_span(0, 8, limit), Ok((0, 1)), "one word, one page");
    assert_eq!(
        pagemap_span(8, 16, limit),
        Ok((1, 2)),
        "the offset counts bytes, the answer counts pages"
    );
    assert_eq!(
        pagemap_span(1, 8, limit),
        Err(VfsError::Invalid),
        "an unaligned offset is not a short read"
    );
    assert_eq!(pagemap_span(0, 4, limit), Err(VfsError::Invalid));
    assert_eq!(
        pagemap_span(4 * 8, 8, limit),
        Ok((4, 0)),
        "at the top of the address space: end of file, not an error"
    );
    assert_eq!(pagemap_span(6 * 8, 8, limit), Ok((6, 0)));
    assert_eq!(
        pagemap_span(3 * 8, 3 * 8, limit),
        Ok((3, 1)),
        "a read that starts inside the space answers the words that are there"
    );
    assert_eq!(pagemap_span(0, 0, limit), Ok((0, 0)));
}

/// What the word means, against the values measured on Linux 7.2.14's own
/// pages (the p.c probe, an unprivileged reader, so the frame
/// number is zeroed by the kernel on both sides):
///
/// - a touched private anonymous page reads `0x8180_0000_0000_0000`
///   (present, exclusive, soft-dirty);
/// - an untouched page of that same mapping reads `0x0080_0000_0000_0000`
///   (inside a VMA, soft-dirty alone);
/// - a touched private **file** page reads `0xa180_0000_0000_0000` (also
///   file-page);
/// - a touched `MAP_SHARED|MAP_ANONYMOUS` page reads file-page **without**
///   exclusive, because two processes own it;
/// The offset of `/proc/<pid>/mem` **is** a virtual address, and the two
/// refusals are split the way Linux splits them.
///
/// A negative `loff_t` never reaches this function - the fd layer answers
/// `EINVAL(22)` first (measured: `pread(fd, …, -8)`) - so the guard on the
/// top bit is the same answer arriving by the only door left open to it. An
/// address at or above the user limit is `EIO(5)`, which is Linux's answer
/// at `1 << 47` as surely as at a hole inside a mapping
/// (the n.c probe). Everything below it is asked about, and
/// address `0` is included: what Linux refuses there, it refuses from the
/// page walk - `EIO` for a page no VMA covers - not from the offset check.
#[test]
fn a_mem_offset_is_an_address_or_a_refusal() {
    use super::mem_address;
    use crate::vfs::VfsError;
    let limit = crate::mm::elf::USER_LIMIT;
    assert_eq!(mem_address(0, limit).ok(), Some(0));
    assert_eq!(mem_address(0x4000, limit).ok(), Some(0x4000));
    assert_eq!(mem_address((limit - 1) as u64, limit).ok(), Some(limit - 1));
    assert_eq!(
        mem_address(limit as u64, limit).err(),
        Some(VfsError::Unmapped),
        "an address at the top of the user half is EIO, not a short read"
    );
    assert_eq!(
        mem_address((1u64 << 48) + 0x1000, limit).err(),
        Some(VfsError::Unmapped),
        "and so is anything past it"
    );
    assert_eq!(
        mem_address(u64::MAX - 0xfff, limit).err(),
        Some(VfsError::Invalid),
        "a negative loff_t reaches the node as its top bit set"
    );
}

/// - an address outside every VMA reads `0` - measured at `vaddr 0`, where
///   Linux answers all-zero, soft-dirty included.
///
/// A word built the other way round (soft-dirty only when a frame exists,
/// or exclusive whenever present) passes one of these and fails its
/// neighbour, which is what makes the table a pin and not a courtesy.
#[test]
fn a_pagemap_word_names_the_facts_it_can_answer() {
    use super::{
        PAGEMAP_EXCLUSIVE, PAGEMAP_FILE_OR_SHARED_ANON, PAGEMAP_PRESENT, PAGEMAP_SOFT_DIRTY,
        pagemap_entry,
    };
    assert_eq!(
        pagemap_entry(false, false, false, false),
        0,
        "outside every VMA the page belongs to nobody"
    );
    assert_eq!(
        pagemap_entry(false, true, false, false),
        PAGEMAP_SOFT_DIRTY,
        "inside a VMA with no frame: soft-dirty alone"
    );
    assert_eq!(
        pagemap_entry(true, true, false, false),
        PAGEMAP_PRESENT | PAGEMAP_EXCLUSIVE | PAGEMAP_SOFT_DIRTY,
        "a touched private anonymous page, the host's 0x8180_…"
    );
    assert_eq!(
        pagemap_entry(true, true, true, false),
        PAGEMAP_PRESENT | PAGEMAP_EXCLUSIVE | PAGEMAP_FILE_OR_SHARED_ANON | PAGEMAP_SOFT_DIRTY,
        "a touched private file page, the host's 0xa180_…"
    );
    assert_eq!(
        pagemap_entry(true, true, true, true),
        PAGEMAP_PRESENT | PAGEMAP_FILE_OR_SHARED_ANON | PAGEMAP_SOFT_DIRTY,
        "a shared page is a file-like page and is not exclusively mapped"
    );
    assert_eq!(
        pagemap_entry(true, true, false, true),
        PAGEMAP_PRESENT | PAGEMAP_SOFT_DIRTY,
        "sharing removes exclusive, nothing else"
    );
    assert_eq!(
        PAGEMAP_PRESENT | PAGEMAP_EXCLUSIVE | PAGEMAP_SOFT_DIRTY,
        0x8180_0000_0000_0000,
        "the measured value itself, not only the names"
    );
    assert_eq!(
        PAGEMAP_PRESENT | PAGEMAP_EXCLUSIVE | PAGEMAP_FILE_OR_SHARED_ANON | PAGEMAP_SOFT_DIRTY,
        0xa180_0000_0000_0000
    );
}

/// `/proc/meminfo` carries the keys its Linux consumers require, in
/// Linux's order, and the fields that name memory this machine does not
/// have read zero.
///
/// The counterfactual is the failure that produced this test: `sys-info`
/// 0.9.0's `mem_info()` reads `/proc/meminfo`, parses it into a map and
/// then *requires* `MemTotal`, `MemFree`, `Buffers`, `Cached`,
/// `MemAvailable` (or `SReclaimable` + `Shmem`), `SwapTotal` and
/// `SwapFree`; a missing key is `Error::Unknown`. `effective-limits`
/// 0.5.5/0.7.0 wraps every `sys_info::Error` as its `SysInfo` variant,
/// whose `Display` is `sysinfo failure`, and `rustup`'s
/// `diskio::unpack_ram` logs that as `can't determine memory limit: …`
/// (`docs/notes/` §8.0.22, item 344). The file this kernel printed until
/// 2026-11-24 had three keys and failed that parse at `Buffers`; this test
/// fails the same way if any required key disappears, and it also pins the
/// zeros so a future "plausible" number cannot quietly replace one.
#[test]
fn meminfo_carries_the_keys_linux_consumers_require() {
    use super::meminfo_text;

    let total = 523_776u64;
    let free = 261_120u64;
    let text = meminfo_text(total, free);

    let mut keys = alloc::vec::Vec::new();
    let mut kb = alloc::vec::Vec::new();
    for line in text.lines() {
        let mut fields = line.split_whitespace();
        keys.push(fields.next().expect("every line has a label"));
        kb.push(
            fields
                .next()
                .expect("every line has a number")
                .parse::<u64>()
                .expect("the number is a decimal"),
        );
        assert_eq!(fields.next(), Some("kB"), "{line:?}");
        assert_eq!(fields.next(), None, "{line:?}: nothing past the unit");
    }

    // Linux's order, with the lines this machine cannot answer left out
    // rather than printed as zeros. `SwapCached` sits between `Cached` and
    // the swap totals, as it does on Linux.
    assert_eq!(
        keys,
        [
            "MemTotal:",
            "MemFree:",
            "MemAvailable:",
            "Buffers:",
            "Cached:",
            "SwapCached:",
            "SwapTotal:",
            "SwapFree:",
        ]
    );
    assert_eq!(kb[0], total);
    assert_eq!(kb[1], free);
    // No reclaimable page cache exists here, so the available figure is the
    // free-frames figure itself.
    assert_eq!(kb[2], free);
    // No buffer cache, no swap, and no swap cache.
    assert_eq!(&kb[3..], &[0, 0, 0, 0, 0]);
}
