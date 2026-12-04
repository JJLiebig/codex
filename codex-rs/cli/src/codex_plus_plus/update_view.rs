//! Step-by-step view of a managed Codex++ update.
//!
//! The embedded acquisition script reports progress as `@codex-update` lines on stdout:
//! `version <v>`, `download <bytes|-> <file>`, `verify`, `install`, `current` and
//! `error <message>`. Everything else the scripts print only goes to the update log.

use owo_colors::OwoColorize;
use std::time::Duration;
use std::time::Instant;

const EVENT_PREFIX: &str = "@codex-update ";
const SPINNER: [&str; 10] = ["⠋", "⠙", "⠹", "⠸", "⠼", "⠴", "⠦", "⠧", "⠇", "⠏"];
const BAR_WIDTH: u64 = 20;
const LABEL_WIDTH: usize = 12;
const DETAIL_WIDTH: usize = 26;
const REASON_WIDTH: usize = 48;

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum Tone {
    Plain,
    Dim,
    Bold,
    Green,
    Red,
    Yellow,
    Cyan,
}

pub(crate) type Line = Vec<(Tone, String)>;

/// How the acquisition script ended.
pub(crate) enum Exit {
    Success,
    /// Windows staged the release until running Codex sessions close.
    Pending,
    Failed(String),
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum Step {
    Download,
    Verify,
    Install,
}

impl Step {
    fn running(self) -> &'static str {
        match self {
            Self::Download => "Downloading",
            Self::Verify => "Verifying",
            Self::Install => "Installing",
        }
    }

    fn done(self) -> &'static str {
        match self {
            Self::Download => "Downloaded",
            Self::Verify => "Verified",
            Self::Install => "Installed",
        }
    }

    fn failed(self) -> &'static str {
        match self {
            Self::Download => "Download",
            Self::Verify => "Verify",
            Self::Install => "Install",
        }
    }
}

struct DoneStep {
    step: Step,
    elapsed: Duration,
    detail: String,
}

struct ActiveStep {
    step: Step,
    since: Instant,
    file: Option<String>,
    total: Option<u64>,
    bytes: u64,
}

impl ActiveStep {
    fn new(step: Step, since: Instant) -> Self {
        Self {
            step,
            since,
            file: None,
            total: None,
            bytes: 0,
        }
    }
}

pub(crate) struct UpdateView {
    current: Option<String>,
    target: Option<String>,
    done: Vec<DoneStep>,
    active: Option<ActiveStep>,
    up_to_date: bool,
    reported_error: Option<String>,
    stderr_error: Option<String>,
}

impl UpdateView {
    pub(crate) fn new(current: Option<String>) -> Self {
        Self {
            current,
            target: None,
            done: Vec::new(),
            active: None,
            up_to_date: false,
            reported_error: None,
            stderr_error: None,
        }
    }

    pub(crate) fn stdout_line(&mut self, line: &str, now: Instant) {
        let Some(event) = line.strip_prefix(EVENT_PREFIX) else {
            return;
        };
        let (name, rest) = event.split_once(' ').unwrap_or((event, ""));
        match name {
            "version" => self.target = Some(rest.to_string()),
            "download" => {
                // A fallback source starts a fresh attempt.
                let (total, file) = rest.split_once(' ').unwrap_or((rest, ""));
                self.done.clear();
                self.active = Some(ActiveStep {
                    file: (!file.is_empty()).then(|| file.to_string()),
                    total: total.parse().ok().filter(|total| *total > 0),
                    ..ActiveStep::new(Step::Download, now)
                });
            }
            "verify" => self.start(Step::Verify, now),
            "install" => self.start(Step::Install, now),
            "current" => self.up_to_date = true,
            "error" => self.reported_error = Some(rest.to_string()),
            _ => {}
        }
    }

    /// Remembers the latest readable error line for failures the script did not report.
    pub(crate) fn stderr_line(&mut self, line: &str) {
        let line = line.trim();
        let noise = ["+", "~", "At ", "#<", "<"];
        if line.is_empty() || noise.iter().any(|prefix| line.starts_with(prefix)) {
            return;
        }
        let message = line
            .split_once(".ps1 : ")
            .map_or(line, |(_, message)| message);
        self.stderr_error = Some(message.to_string());
    }

    /// The file being downloaded, relative to the script's work directory.
    pub(crate) fn download_file(&self) -> Option<&str> {
        self.active
            .as_ref()
            .filter(|active| active.step == Step::Download)
            .and_then(|active| active.file.as_deref())
    }

    pub(crate) fn observe_download(&mut self, bytes: u64) {
        if let Some(active) = self.active.as_mut()
            && active.step == Step::Download
        {
            active.bytes = bytes;
        }
    }

    pub(crate) fn live(&self, now: Instant, frame: usize) -> Vec<Line> {
        let spinner = (Tone::Cyan, SPINNER[frame % SPINNER.len()]);
        let mut lines = self.header();
        lines.extend(self.done.iter().map(done_row));
        lines.push(match &self.active {
            None => row(spinner, "Checking", Vec::new(), /*elapsed*/ None),
            Some(active) if active.step == Step::Download => row(
                spinner,
                active.step.running(),
                download_detail(active, now),
                /*elapsed*/ None,
            ),
            Some(active) => row(
                spinner,
                active.step.running(),
                Vec::new(),
                /*elapsed*/ None,
            ),
        });
        lines
    }

    pub(crate) fn finish(mut self, exit: Exit, now: Instant, log: Option<&str>) -> Vec<Line> {
        if matches!(exit, Exit::Success) && self.up_to_date {
            let version = self.current.or(self.target).unwrap_or_default();
            return vec![vec![
                (Tone::Plain, "Codex++ ".to_string()),
                (Tone::Bold, version),
                (Tone::Plain, " is up to date.".to_string()),
            ]];
        }
        let target = self
            .target
            .clone()
            .unwrap_or_else(|| "the new version".to_string());
        let mut lines = self.header();
        let footer = match exit {
            Exit::Success => {
                self.finish_active(now);
                lines.extend(self.done.iter().map(done_row));
                vec![
                    (Tone::Green, "Done.".to_string()),
                    (Tone::Plain, " Restart Codex to use ".to_string()),
                    (Tone::Bold, target),
                    (Tone::Plain, ".".to_string()),
                ]
            }
            Exit::Pending => {
                lines.extend(self.done.iter().map(done_row));
                let detail = vec![(Tone::Dim, "close open Codex sessions first".to_string())];
                lines.push(row(
                    (Tone::Yellow, "!"),
                    "Ready",
                    detail,
                    /*elapsed*/ None,
                ));
                vec![
                    (Tone::Plain, "Then run ".to_string()),
                    (Tone::Bold, "codex".to_string()),
                    (Tone::Plain, " to finish updating to ".to_string()),
                    (Tone::Bold, target),
                    (Tone::Plain, ".".to_string()),
                ]
            }
            Exit::Failed(status) => {
                lines.extend(self.done.iter().map(done_row));
                let step = self.active.as_ref().map(|active| active.step);
                let reason = self
                    .reported_error
                    .or(self.stderr_error)
                    .unwrap_or_else(|| format!("exited with {status}"));
                let detail = vec![(Tone::Plain, truncate(&reason, REASON_WIDTH))];
                let label = step.map_or("Check", Step::failed);
                lines.push(row((Tone::Red, "✗"), label, detail, /*elapsed*/ None));
                let unchanged = if step == Some(Step::Install) {
                    ""
                } else {
                    "Nothing was changed. "
                };
                let mut footer = vec![(Tone::Plain, unchanged.to_string())];
                if let Some(log) = log {
                    footer.push((Tone::Dim, format!("Log: {log}")));
                }
                footer
            }
        };
        lines.push(Vec::new());
        lines.push(footer);
        lines
    }

    fn start(&mut self, step: Step, now: Instant) {
        self.finish_active(now);
        self.active = Some(ActiveStep::new(step, now));
    }

    fn finish_active(&mut self, now: Instant) {
        let Some(active) = self.active.take() else {
            return;
        };
        let detail = if active.step == Step::Download && active.bytes > 0 {
            megabytes(active.bytes)
        } else {
            String::new()
        };
        self.done.push(DoneStep {
            step: active.step,
            elapsed: now.saturating_duration_since(active.since),
            detail,
        });
    }

    fn header(&self) -> Vec<Line> {
        let Some(target) = &self.target else {
            return Vec::new();
        };
        let mut header = vec![
            (Tone::Bold, "Codex++".to_string()),
            (Tone::Plain, "  ".to_string()),
        ];
        if let Some(current) = &self.current
            && current != target
        {
            header.push((Tone::Dim, format!("{current} → ")));
        }
        header.push((Tone::Plain, target.clone()));
        vec![header, Vec::new()]
    }
}

/// Renders a line, cut to `width` characters.
pub(crate) fn render(line: &Line, color: bool, width: usize) -> String {
    let mut out = String::new();
    let mut remaining = width;
    for (tone, text) in line {
        let text: String = text.chars().take(remaining).collect();
        remaining -= text.chars().count();
        if !color {
            out.push_str(&text);
            continue;
        }
        let styled = match tone {
            Tone::Plain => text,
            Tone::Dim => text.dimmed().to_string(),
            Tone::Bold => text.bold().to_string(),
            Tone::Green => text.green().to_string(),
            Tone::Red => text.red().to_string(),
            Tone::Yellow => text.yellow().to_string(),
            Tone::Cyan => text.cyan().to_string(),
        };
        out.push_str(&styled);
    }
    out
}

fn row(icon: (Tone, &str), label: &str, detail: Line, elapsed: Option<Duration>) -> Line {
    let (tone, icon) = icon;
    let mut line = vec![
        (tone, icon.to_string()),
        (Tone::Plain, format!(" {label:<LABEL_WIDTH$} ")),
    ];
    let detail_width: usize = detail.iter().map(|(_, text)| text.chars().count()).sum();
    line.extend(detail);
    if let Some(elapsed) = elapsed {
        let padding = DETAIL_WIDTH.saturating_sub(detail_width);
        line.push((Tone::Plain, " ".repeat(padding)));
        line.push((Tone::Dim, format!("{:>6}", duration(elapsed))));
    }
    line
}

fn done_row(done: &DoneStep) -> Line {
    let detail = vec![(Tone::Dim, done.detail.clone())];
    row(
        (Tone::Green, "✓"),
        done.step.done(),
        detail,
        Some(done.elapsed),
    )
}

fn download_detail(active: &ActiveStep, now: Instant) -> Line {
    if active.bytes == 0 {
        return Vec::new();
    }
    let elapsed = now.saturating_duration_since(active.since).as_secs_f64();
    let speed = if elapsed >= 0.5 {
        format!(" · {}/s", megabytes((active.bytes as f64 / elapsed) as u64))
    } else {
        String::new()
    };
    let Some(total) = active.total else {
        return vec![(Tone::Plain, megabytes(active.bytes)), (Tone::Dim, speed)];
    };
    let filled = (active.bytes.min(total) * BAR_WIDTH / total) as usize;
    let empty = BAR_WIDTH as usize - filled;
    vec![
        (Tone::Cyan, "━".repeat(filled)),
        (Tone::Dim, "─".repeat(empty)),
        (
            Tone::Plain,
            format!("  {} / {}", megabyte_number(active.bytes), megabytes(total)),
        ),
        (Tone::Dim, speed),
    ]
}

fn megabyte_number(bytes: u64) -> String {
    let megabytes = bytes as f64 / 1_000_000.0;
    if megabytes < 10.0 {
        format!("{megabytes:.1}")
    } else {
        format!("{megabytes:.0}")
    }
}

fn megabytes(bytes: u64) -> String {
    format!("{} MB", megabyte_number(bytes))
}

fn duration(elapsed: Duration) -> String {
    let seconds = elapsed.as_secs();
    if seconds == 0 {
        format!("{}ms", elapsed.as_millis())
    } else if seconds < 60 {
        format!("{seconds}s")
    } else {
        format!("{}m {}s", seconds / 60, seconds % 60)
    }
}

fn truncate(text: &str, width: usize) -> String {
    if text.chars().count() <= width {
        return text.to_string();
    }
    let mut cut: String = text.chars().take(width - 1).collect();
    cut.push('…');
    cut
}

#[cfg(test)]
#[path = "update_view_tests.rs"]
mod tests;
