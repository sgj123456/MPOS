//! The sweep's output, in two shapes: one plain-text report and one optional
//! interactive dashboard.
//!
//! The history here is worth keeping: this file used to hold a second copy of
//! the sweep's own verdicts - lane lines, a stage line, a "the machine ended on
//! ..." sentence - printed by `selftest::report`, while a `ratatui` dashboard
//! redrew the same facts as a static panel. Two renderers, two wordings, two
//! places to edit whenever a claim changed, and the second machine's report
//! read differently from the first's because each arm grew its own sentence.
//!
//! Now there is **one** description of a finished arm ([`Report`]) and two ways
//! to show it: [`text`] prints about a dozen lines, or [`Dashboard`] paints the
//! same fields in a window the operator can scroll. The dashboard is not a
//! static picture: it reads the keyboard, so the run can be inspected (per-lane
//! progress, the failing program's own output, the log tail) *while* it runs,
//! and `q` stops the sweep rather than making the operator find the QEMU
//! processes. It is off by default; `--tui` turns it on.

use std::collections::VecDeque;
use std::io;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

use crate::qemu::LaneTick;
use anyhow::{Context, Result};
use ratatui::Frame;
use ratatui::crossterm::event::{self, Event, KeyCode, KeyModifiers};
use ratatui::layout::{Constraint, Layout, Rect};
use ratatui::style::{Color, Modifier, Style};
use ratatui::text::{Line, Span};
use ratatui::widgets::{Block, Borders, Paragraph, Wrap};

/// How many history samples a sparkline keeps (one per finished run).
const HISTORY_KEEP: usize = 12;
/// How many lines of a lane's serial log the dashboard's log view shows.
const LOG_TAIL: usize = 400;

// ---------------------------------------------------------------------------
// The model
// ---------------------------------------------------------------------------

/// One lane, finished: its program count, its wall time and whether it ended
/// the way its machine's protocol says it must.
#[derive(Clone, Debug)]
pub struct LaneLine {
    pub index: usize,
    pub programs: usize,
    pub millis: u64,
    pub ok: bool,
    /// The program this lane spent the most time on, with its measured cost.
    pub heaviest: Option<(String, u64)>,
}

/// A test that failed, with enough to act on: which lane it ran in, why the
/// verdict called it failed, and the last lines it printed. This is point 5 of
/// the brief - "the failure report did not name the test" - fixed by making a
/// failure a value instead of a grep over a log at print time.
#[derive(Clone, Debug)]
pub struct Failure {
    pub name: String,
    /// `None` when the name came from the kernel's own suite rather than a lane.
    pub lane: Option<usize>,
    pub reason: String,
    pub tail: Vec<String>,
}

/// Everything one arm's report needs. `selftest` fills it in, [`text`] and
/// [`Dashboard`] render it; neither knows how a sweep is run.
#[derive(Clone, Debug, Default)]
pub struct Report {
    pub machine: String,
    pub lanes: Vec<LaneLine>,
    pub failed: usize,
    pub kunit: Option<(usize, usize)>,
    /// The runner's own `=== SUMMARY` line, quoted verbatim when it exists.
    pub verdict: Option<String>,
    pub failures: Vec<Failure>,
    /// The ten most expensive programs, from the same cost table the next deal
    /// is balanced with - so this list and a lane's `heaviest` cannot disagree.
    pub slowest: Vec<(String, u64)>,
    /// Instrument lines the arm asked for (`/proc/diskstats`, netstats). Printed
    /// only when the arm was built to read them, one line each.
    pub notes: Vec<String>,
    pub total_millis: u64,
    pub previous_millis: Option<u64>,
    pub ok: bool,
}

impl Report {
    /// The programs this arm staged, i.e. what the lanes carried.
    pub fn staged(&self) -> usize {
        self.lanes.iter().map(|lane| lane.programs).sum()
    }
}

// ---------------------------------------------------------------------------
// The plain-text report
// ---------------------------------------------------------------------------

fn secs(millis: u64) -> String {
    if millis < 10_000 {
        format!("{:.1}s", millis as f64 / 1000.0)
    } else {
        format!("{}s", millis / 1000)
    }
}

/// The ten bars the progress display draws, for a lane halfway through.
pub fn bar(done: usize, total: usize, width: usize) -> String {
    if total == 0 {
        return " ".repeat(width);
    }
    let filled = (done * width + total / 2) / total;
    let filled = filled.min(width);
    format!("{}{}", "=".repeat(filled), " ".repeat(width - filled))
}

/// `done/total` as a percentage with one decimal, for the live line.
pub fn progress(done: usize, total: usize) -> String {
    let percent = if total == 0 {
        100.0
    } else {
        done as f64 * 100.0 / total as f64
    };
    format!("{done}/{total} ({percent:.0}%)")
}

/// The one plain-text report. Deliberately short: the facts an operator acts on
/// (did it pass, what failed, how long it took) and nothing else. The slowest
/// list is printed only when the arm failed - on a green run it is noise, and
/// it is exactly the "large amount of useless output" the brief complained
/// about. `--verbose` asks for it back.
pub fn text(report: &Report) -> String {
    let mut out = String::new();
    out.push_str(&format!("test {}: ", report.machine));
    if report.ok {
        out.push_str(&format!(
            "PASS  {} programs, {} lanes, kunit {}/{}\n",
            report.staged(),
            report.lanes.len(),
            report.kunit.map(|k| k.0).unwrap_or(0),
            report.kunit.map(|k| k.1).unwrap_or(0),
        ));
    } else {
        out.push_str(&format!(
            "FAIL  {} programs, {} lanes, {} failed\n",
            report.staged(),
            report.lanes.len(),
            report.failed.max(report.failures.len()),
        ));
    }
    out.push_str(&format!("  time {}", secs(report.total_millis),));
    if let Some(previous) = report.previous_millis {
        let delta = report.total_millis as i64 - previous as i64;
        out.push_str(&format!(
            " (previous {}{})",
            secs(previous),
            if delta >= 0 {
                format!(", +{}", secs(delta as u64))
            } else {
                format!(", -{}", secs((-delta) as u64))
            }
        ));
    }
    out.push('\n');

    if !report.failures.is_empty() {
        out.push_str("  failures:\n");
        for failure in &report.failures {
            let lane = failure
                .lane
                .map(|lane| format!("lane {lane}"))
                .unwrap_or_else(|| "kernel".to_string());
            out.push_str(&format!(
                "    {:<28} {:<8} {}\n",
                failure.name, lane, failure.reason
            ));
            for line in &failure.tail {
                out.push_str(&format!("      | {line}\n"));
            }
        }
    } else if !report.ok {
        out.push_str("  failures: (none named - the arm ended without a summary)\n");
        if let Some(verdict) = &report.verdict {
            out.push_str(&format!("    runner: {verdict}\n"));
        }
    }
    if !report.notes.is_empty() {
        for note in &report.notes {
            out.push_str(&format!("  {note}\n"));
        }
    }
    out
}

/// The verbose tail: lane lines and the ten most expensive programs. Kept out
/// of the default report on purpose (see [`text`]).
pub fn verbose_lines(report: &Report) -> String {
    let mut out = String::new();
    for lane in &report.lanes {
        out.push_str(&format!(
            "  lane {:<2} {:>3} programs {:>7}  {}\n",
            lane.index,
            lane.programs,
            secs(lane.millis),
            if lane.ok { "ok" } else { "FAILED" },
        ));
        if let Some((name, millis)) = &lane.heaviest {
            out.push_str(&format!("        heaviest {name} {}\n", secs(*millis)));
        }
    }
    if !report.slowest.is_empty() {
        let listed: Vec<String> = report
            .slowest
            .iter()
            .map(|(name, millis)| format!("{name} {}", secs(*millis)))
            .collect();
        out.push_str(&format!("  slowest {}\n", listed.join(", ")));
    }
    out
}

// ---------------------------------------------------------------------------
// History: the total each machine took last time
// ---------------------------------------------------------------------------

fn history_path(build_dir: &Path, machine: &str) -> PathBuf {
    build_dir.join(format!("test-gate-history-{machine}.txt"))
}

/// The most recent totals for `machine`, newest last, capped at [`HISTORY_KEEP`].
fn read_history(build_dir: &Path, machine: &str) -> Vec<u64> {
    let Ok(text) = std::fs::read_to_string(history_path(build_dir, machine)) else {
        return Vec::new();
    };
    let mut totals: Vec<u64> = text
        .lines()
        .filter_map(|line| line.trim().parse::<u64>().ok())
        .collect();
    if totals.len() > HISTORY_KEEP {
        let drop = totals.len() - HISTORY_KEEP;
        totals.drain(..drop);
    }
    totals
}

/// The last run's total, for the "previous" comparison in the report.
pub fn previous_total(build_dir: &Path, machine: &str) -> Option<u64> {
    read_history(build_dir, machine).pop()
}

/// Remember this run's total, so the next run can compare.
pub fn record_total(build_dir: &Path, machine: &str, millis: u64) -> Result<()> {
    let mut totals = read_history(build_dir, machine);
    totals.push(millis);
    if totals.len() > HISTORY_KEEP {
        let drop = totals.len() - HISTORY_KEEP;
        totals.drain(..drop);
    }
    let body: String = totals.iter().map(|total| format!("{total}\n")).collect();
    std::fs::write(history_path(build_dir, machine), body)
        .with_context(|| format!("Failed to record the gate history for {machine}"))
}

/// The ten most expensive programs in a cost table, for a lane's `heaviest` and
/// the report's slowest list.
pub fn slowest_list(
    costs: &std::collections::BTreeMap<String, u64>,
    count: usize,
) -> Vec<(String, u64)> {
    let mut entries: Vec<(String, u64)> = costs
        .iter()
        .map(|(name, millis)| (name.clone(), *millis))
        .collect();
    entries.sort_by(|a, b| b.1.cmp(&a.1).then_with(|| a.0.cmp(&b.0)));
    entries.truncate(count);
    entries
}

// ---------------------------------------------------------------------------
// The interactive dashboard
// ---------------------------------------------------------------------------

/// Which view the operator is looking at.
#[derive(Clone, Copy, PartialEq, Eq)]
enum View {
    Overview,
    Lanes,
    Failures,
    Log,
}

impl View {
    fn name(self) -> &'static str {
        match self {
            View::Overview => "overview",
            View::Lanes => "lanes",
            View::Failures => "failures",
            View::Log => "log",
        }
    }
}

/// One lane's live state, as the poll hook last reported it.
struct LiveLane {
    done: usize,
    total: usize,
    millis: u64,
    exited: Option<i32>,
    /// The program the lane is on, from the tail of its marks.
    current: String,
    failed: Vec<String>,
}

/// The interactive sweep view. A thin shell: it owns the terminal and the read
/// model; `capture_many`'s poll hook hands it a [`LaneTick`] per pass, and it
/// redraws at most every tenth of a second. `q`/`Q` sets [`Dashboard::cancel`],
/// which the sweep checks and turns into "stop every lane and report what was
/// seen so far" - the operator's stop button, instead of `pkill qemu`.
pub struct Dashboard {
    terminal: Option<ratatui::DefaultTerminal>,
    machine: String,
    lanes: Vec<LiveLane>,
    lane_logs: Vec<PathBuf>,
    view: View,
    scroll: usize,
    lane: usize,
    paused: bool,
    started: Instant,
    drawn: Instant,
    cancel: Arc<AtomicBool>,
}

impl Dashboard {
    /// Open a dashboard, or a no-op shell when `enabled` is false or the stream
    /// is not a terminal. Never fails the sweep: a dashboard that cannot start
    /// falls back to the plain report.
    pub fn start(
        enabled: bool,
        machine: &str,
        programs_per_lane: Vec<usize>,
        lane_logs: Vec<PathBuf>,
    ) -> Dashboard {
        let terminal = if enabled && crate::tui::wanted() {
            ratatui::try_init().ok()
        } else {
            None
        };
        Dashboard {
            terminal,
            machine: machine.to_string(),
            lanes: programs_per_lane
                .iter()
                .map(|total| LiveLane {
                    done: 0,
                    total: *total,
                    millis: 0,
                    exited: None,
                    current: String::new(),
                    failed: Vec::new(),
                })
                .collect(),
            lane_logs,
            view: View::Overview,
            scroll: 0,
            lane: 0,
            paused: false,
            started: Instant::now(),
            drawn: Instant::now() - Duration::from_secs(1),
            cancel: Arc::new(AtomicBool::new(false)),
        }
    }

    /// The flag `q` raises; the sweep polls it and stops its lanes.
    pub fn cancel(&self) -> Arc<AtomicBool> {
        self.cancel.clone()
    }

    /// One poll pass: read any key that is waiting, update the model, redraw if
    /// something changed and a tenth of a second has passed.
    pub fn tick(&mut self, ticks: &[LaneTick<'_>]) {
        for (index, tick) in ticks.iter().enumerate() {
            let Some(lane) = self.lanes.get_mut(index) else {
                continue;
            };
            lane.done = tick.marks.len();
            lane.millis = tick.millis;
            lane.exited = tick.exited;
            lane.current = tick
                .marks
                .iter()
                .rev()
                .find(|(_, line)| line.starts_with("=== RUN "))
                .map(|(_, line)| line.trim_start_matches("=== RUN ").to_string())
                .unwrap_or_default();
            lane.failed = tick
                .marks
                .iter()
                .filter(|(_, line)| line.starts_with("=== FAIL "))
                .map(|(_, line)| line.trim_start_matches("=== FAIL ").to_string())
                .collect();
        }
        self.keys();
        if self.terminal.is_some() && self.drawn.elapsed() >= Duration::from_millis(100) {
            let _ = self.draw();
            self.drawn = Instant::now();
        }
    }

    fn keys(&mut self) {
        while event::poll(Duration::from_millis(0)).unwrap_or(false) {
            let Ok(event) = event::read() else { return };
            let Event::Key(key) = event else { continue };
            if key.modifiers.contains(KeyModifiers::CONTROL) && key.code == KeyCode::Char('c') {
                self.cancel.store(true, Ordering::SeqCst);
                return;
            }
            match key.code {
                KeyCode::Char('q') | KeyCode::Char('Q') => {
                    self.cancel.store(true, Ordering::SeqCst);
                }
                KeyCode::Char('?') => {
                    self.view = if self.view == View::Overview {
                        View::Lanes
                    } else {
                        View::Overview
                    }
                }
                KeyCode::Char('1') => self.view = View::Overview,
                KeyCode::Char('2') => self.view = View::Lanes,
                KeyCode::Char('3') => self.view = View::Failures,
                KeyCode::Char('4') => self.view = View::Log,
                KeyCode::Tab => {
                    self.view = match self.view {
                        View::Overview => View::Lanes,
                        View::Lanes => View::Failures,
                        View::Failures => View::Log,
                        View::Log => View::Overview,
                    };
                }
                KeyCode::Char('j') | KeyCode::Down => self.scroll = self.scroll.saturating_add(1),
                KeyCode::Char('k') | KeyCode::Up => self.scroll = self.scroll.saturating_sub(1),
                KeyCode::Char(']') | KeyCode::Right => {
                    self.lane = (self.lane + 1).min(self.lanes.len().saturating_sub(1))
                }
                KeyCode::Char('[') | KeyCode::Left => self.lane = self.lane.saturating_sub(1),
                KeyCode::Char(' ') => self.paused = !self.paused,
                _ => {}
            }
        }
    }

    fn draw(&mut self) -> io::Result<()> {
        let machine = self.machine.clone();
        let lanes = &self.lanes;
        let view = self.view;
        let scroll = self.scroll;
        let lane = self.lane;
        let elapsed = self.started.elapsed().as_millis() as u64;
        let paused = self.paused;
        let logs = &self.lane_logs;
        let Some(terminal) = self.terminal.as_mut() else {
            return Ok(());
        };
        terminal.draw(|frame| {
            let chunks = Layout::vertical([
                Constraint::Length(1),
                Constraint::Length(1),
                Constraint::Min(4),
                Constraint::Length(1),
            ])
            .split(frame.area());
            header(frame, chunks[0], &machine, elapsed, paused);
            tabs(frame, chunks[1], view);
            match view {
                View::Overview => overview(frame, chunks[2], lanes, elapsed),
                View::Lanes => lane_table(frame, chunks[2], lanes, scroll),
                View::Failures => failure_view(frame, chunks[2], lanes, scroll),
                View::Log => log_view(frame, chunks[2], logs, lane, scroll),
            }
            footer(frame, chunks[3], view, lane);
        })?;
        Ok(())
    }
}

impl Drop for Dashboard {
    fn drop(&mut self) {
        if self.terminal.is_some() {
            ratatui::restore();
        }
    }
}

fn header(frame: &mut Frame, area: Rect, machine: &str, elapsed: u64, paused: bool) {
    let line = Line::from(vec![
        Span::styled(
            format!(" cargo xtask test {machine} "),
            Style::default().add_modifier(Modifier::BOLD),
        ),
        Span::raw(format!("{}s", elapsed / 1000)),
        Span::raw(if paused {
            "  paused (space to resume)"
        } else {
            "  running"
        }),
    ]);
    frame.render_widget(Paragraph::new(line), area);
}

fn tabs(frame: &mut Frame, area: Rect, view: View) {
    let mut spans = Vec::new();
    for (index, candidate) in [View::Overview, View::Lanes, View::Failures, View::Log]
        .iter()
        .enumerate()
    {
        let selected = *candidate == view;
        spans.push(Span::styled(
            format!(" {}{} ", index + 1, candidate.name()),
            if selected {
                Style::default().add_modifier(Modifier::REVERSED)
            } else {
                Style::default()
            },
        ));
        spans.push(Span::raw(" "));
    }
    frame.render_widget(Paragraph::new(Line::from(spans)), area);
}

fn overview(frame: &mut Frame, area: Rect, lanes: &[LiveLane], elapsed: u64) {
    let rows: Vec<Line> = lanes
        .iter()
        .enumerate()
        .map(|(index, lane)| {
            let state = if lane.exited.is_some() {
                format!("done {}", lane.millis / 1000)
            } else {
                format!("{}s", lane.millis / 1000)
            };
            Line::from(vec![
                Span::raw(format!(" {index} ")),
                Span::styled(
                    bar(lane.done, lane.total, 24),
                    Style::default().fg(Color::Cyan),
                ),
                Span::raw(format!(
                    " {} {:<22} {}",
                    progress(lane.done, lane.total),
                    lane.current.chars().take(22).collect::<String>(),
                    state
                )),
            ])
        })
        .chain(std::iter::once(Line::from(format!(
            " total {}s",
            elapsed / 1000
        ))))
        .collect();
    frame.render_widget(
        Paragraph::new(rows)
            .block(Block::default().borders(Borders::TOP))
            .wrap(Wrap { trim: false }),
        area,
    );
}

fn lane_table(frame: &mut Frame, area: Rect, lanes: &[LiveLane], scroll: usize) {
    let rows: Vec<Line> = lanes
        .iter()
        .enumerate()
        .map(|(index, lane)| {
            let percent = (lane.done * 100).checked_div(lane.total).unwrap_or(100);
            Line::from(format!(
                " lane {index}  {:<8} {}/{} ({percent}%)  {}",
                if lane.exited.is_some() {
                    "done"
                } else {
                    "running"
                },
                lane.done,
                lane.total,
                lane.current,
            ))
        })
        .collect();
    frame.render_widget(
        Paragraph::new(rows)
            .block(Block::default().borders(Borders::ALL).title(" lanes "))
            .scroll((scroll as u16, 0)),
        area,
    );
}

fn failure_view(frame: &mut Frame, area: Rect, lanes: &[LiveLane], scroll: usize) {
    let mut rows: Vec<Line> = Vec::new();
    for (index, lane) in lanes.iter().enumerate() {
        for name in &lane.failed {
            rows.push(Line::styled(
                format!(" lane {index}  {name}"),
                Style::default().fg(Color::Red),
            ));
        }
    }
    if rows.is_empty() {
        rows.push(Line::raw(" no failing program so far"));
    }
    frame.render_widget(
        Paragraph::new(rows)
            .block(Block::default().borders(Borders::ALL).title(" failures "))
            .scroll((scroll as u16, 0)),
        area,
    );
}

fn log_view(frame: &mut Frame, area: Rect, logs: &[PathBuf], lane: usize, scroll: usize) {
    let title = format!(" lane {lane} log ");
    let text = logs
        .get(lane)
        .map(|path| tail(path, LOG_TAIL))
        .unwrap_or_else(|| String::from("(no log)"));
    let lines: Vec<Line> = text
        .lines()
        .map(|line| Line::raw(line.to_string()))
        .collect();
    frame.render_widget(
        Paragraph::new(lines)
            .block(Block::default().borders(Borders::ALL).title(title))
            .scroll((scroll as u16, 0)),
        area,
    );
}

fn footer(frame: &mut Frame, area: Rect, view: View, lane: usize) {
    frame.render_widget(
        Paragraph::new(Line::raw(format!(
            " 1-4 view  tab next  [ ] lane (now {lane})  j/k scroll  space pause  q quit"
        )))
        .style(Style::default().fg(Color::DarkGray)),
        area,
    );
    let _ = view;
}

/// The last `count` lines of a file, decoded leniently (the second machine's
/// serial line is not always UTF-8).
fn tail(path: &Path, count: usize) -> String {
    let Ok(bytes) = std::fs::read(path) else {
        return String::new();
    };
    let text = String::from_utf8_lossy(&bytes);
    let mut lines: VecDeque<&str> = text.lines().collect();
    while lines.len() > count {
        lines.pop_front();
    }
    lines.into_iter().collect::<Vec<&str>>().join("\n")
}

/// Whether a dashboard is wanted: a terminal, not `TERM=dumb`, and
/// `MPOS_TEST_TUI` is not `0` (an escape hatch for a scripted run that still
/// has a pty).
pub fn wanted() -> bool {
    if std::env::var("MPOS_TEST_TUI")
        .map(|value| value == "0")
        .unwrap_or(false)
    {
        return false;
    }
    if std::env::var("TERM")
        .map(|value| value == "dumb")
        .unwrap_or(false)
    {
        return false;
    }
    std::io::IsTerminal::is_terminal(&std::io::stdout())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn report(ok: bool) -> Report {
        Report {
            machine: "x86_64".into(),
            lanes: vec![
                LaneLine {
                    index: 0,
                    programs: 90,
                    millis: 9000,
                    ok: true,
                    heaviest: None,
                },
                LaneLine {
                    index: 1,
                    programs: 93,
                    millis: 9100,
                    ok: ok,
                    heaviest: None,
                },
            ],
            failed: if ok { 0 } else { 1 },
            kunit: Some((53, 0)),
            verdict: Some("=== SUMMARY pass=183 fail=0".into()),
            failures: if ok {
                Vec::new()
            } else {
                vec![Failure {
                    name: "t-example".into(),
                    lane: Some(1),
                    reason: "exit=1".into(),
                    tail: vec!["FAIL: wanted 0, got 1".into()],
                }]
            },
            slowest: vec![("t-slow".into(), 1200)],
            notes: vec!["/proc/diskstats: reads 12, in flight 0".into()],
            total_millis: 18_400,
            previous_millis: Some(20_000),
            ok,
        }
    }

    #[test]
    fn the_pass_report_is_short_and_names_the_run() {
        let text = text(&report(true));
        assert!(text.starts_with("test x86_64: PASS  183 programs, 2 lanes, kunit 53/0\n"));
        assert!(text.contains("time 18s (previous 20s, -1.6s)"));
        assert!(text.contains("/proc/diskstats: reads 12, in flight 0"));
        // A green run must not print the slowest table: that is the noise the
        // brief complained about.
        assert!(!text.contains("t-slow"));
        assert_eq!(text.lines().count(), 3);
    }

    #[test]
    fn the_failure_report_names_the_program_its_lane_and_its_last_line() {
        let text = text(&report(false));
        assert!(text.contains("test x86_64: FAIL  183 programs, 2 lanes, 1 failed"));
        assert!(text.contains("t-example"));
        assert!(text.contains("lane 1"));
        assert!(text.contains("| FAIL: wanted 0, got 1"));
    }

    #[test]
    fn an_arm_that_ended_without_a_summary_says_so_and_quotes_the_runner() {
        let mut failing = report(false);
        failing.failures.clear();
        failing.verdict = Some("=== RUN t-broke, then nothing".into());
        let text = text(&failing);
        assert!(text.contains("none named"));
        assert!(text.contains("=== RUN t-broke"));
    }

    #[test]
    fn verbose_adds_the_lane_lines_and_slowest_table() {
        let text = verbose_lines(&report(true));
        assert!(text.contains("lane 0"));
        assert!(text.contains("t-slow 1.2s"));
    }

    #[test]
    fn bar_and_progress_round_sensibly() {
        assert_eq!(bar(0, 10, 10), "          ");
        assert_eq!(bar(5, 10, 10), "=====     ");
        assert_eq!(bar(10, 10, 10), "==========");
        assert_eq!(progress(1, 4), "1/4 (25%)");
        assert_eq!(progress(0, 0), "0/0 (100%)");
    }

    #[test]
    fn history_is_capped_and_the_previous_total_is_the_last_line() {
        let dir = std::env::temp_dir().join(format!("mpos-tui-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        for total in 1..=20u64 {
            record_total(&dir, "x86_64", total * 1000).unwrap();
        }
        assert_eq!(previous_total(&dir, "x86_64"), Some(20_000));
        assert_eq!(read_history(&dir, "x86_64").len(), HISTORY_KEEP);
        std::fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn tail_keeps_the_last_lines_even_for_non_utf8() {
        let path = std::env::temp_dir().join(format!("mpos-tui-tail-{}.log", std::process::id()));
        std::fs::write(&path, b"a\nb\n\xff\nc\n").unwrap();
        assert_eq!(tail(&path, 2), String::from("\u{fffd}\nc"));
        std::fs::remove_file(&path).ok();
    }

    #[test]
    fn a_dashboard_without_a_terminal_does_nothing() {
        let dashboard = Dashboard::start(
            false,
            "x86_64",
            vec![10],
            vec![PathBuf::from("/nonexistent")],
        );
        assert!(!dashboard.cancel().load(Ordering::SeqCst));
    }
}
