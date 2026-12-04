use super::update_view::Exit;
use super::update_view::Line;
use super::update_view::UpdateView;
use super::update_view::render;
use codex_install_context::StandalonePlatform;
use crossterm::cursor::MoveToPreviousLine;
use crossterm::queue;
use crossterm::terminal::Clear;
use crossterm::terminal::ClearType;
use std::io::BufRead;
use std::io::IsTerminal;
use std::io::Write;
use std::process::Stdio;
use std::sync::mpsc;
use std::time::Duration;
use std::time::Instant;

const FRAME: Duration = Duration::from_millis(80);

enum Output {
    Stdout(Vec<u8>),
    Stderr(Vec<u8>),
}

/// Materialize the shipped downloader and activator so updates need no network bootstrap,
/// then show their progress as a step list while keeping their raw output in a log.
pub(crate) fn run(platform: StandalonePlatform) -> anyhow::Result<()> {
    let temporary = tempfile::tempdir()?;
    let (suffix, latest, installer) = match platform {
        StandalonePlatform::Unix => (
            "sh",
            include_str!("../../../../scripts/install/install-codex-plus-plus-latest.sh"),
            include_str!("../../../../scripts/install/install-codex-plus-plus.sh"),
        ),
        StandalonePlatform::Windows => (
            "ps1",
            include_str!("../../../../scripts/install/install-codex-plus-plus-latest.ps1"),
            include_str!("../../../../scripts/install/install-codex-plus-plus.ps1"),
        ),
    };
    let downloader = temporary.path().join(format!("latest.{suffix}"));
    let activator = temporary.path().join(format!("install.{suffix}"));
    let update_dir = temporary.path().join("update");
    std::fs::write(&downloader, latest)?;
    std::fs::write(&activator, installer)?;
    std::fs::create_dir(&update_dir)?;
    let shim = std::env::var_os("CODEX_PLUS_PLUS_SHIM_DIR")
        .ok_or_else(|| anyhow::anyhow!("Codex++ shim provenance is missing"))?;
    let mut command = match platform {
        StandalonePlatform::Unix => {
            let mut command = std::process::Command::new("sh");
            command.arg(&downloader).arg("--shim-dir").arg(shim);
            command
        }
        StandalonePlatform::Windows => {
            #[cfg(windows)]
            let executable = crate::resolve_windows_update_command_from_path(
                "powershell.exe",
                &std::env::var_os("PATH").unwrap_or_default(),
            )?;
            #[cfg(not(windows))]
            let executable = "powershell.exe";
            let mut command = std::process::Command::new(executable);
            command
                .args(["-NoProfile", "-ExecutionPolicy", "Bypass", "-File"])
                .arg(&downloader)
                .arg("-ShimDir")
                .arg(shim);
            command
        }
    };
    let current = codex_install_context::InstallContext::current()
        .package_manifest()
        .map(|manifest| manifest.version.to_string());
    if let Some(current) = &current {
        command.env("CODEX_PLUS_PLUS_CURRENT_VERSION", current);
    }
    // A per-run file avoids colliding with another user's log in a shared temp directory.
    let log = tempfile::Builder::new()
        .prefix("codex-update-")
        .suffix(".log")
        .tempfile()
        .ok()
        .and_then(|file| file.keep().ok());
    let mut child = command
        .env("CODEX_PLUS_PLUS_INSTALLER_PATH", activator)
        .env("CODEX_PLUS_PLUS_UPDATE_DIR", &update_dir)
        .current_dir(temporary.path())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()?;
    let (sender, receiver) = mpsc::channel();
    if let Some(stdout) = child.stdout.take() {
        forward(stdout, sender.clone(), Output::Stdout);
    }
    if let Some(stderr) = child.stderr.take() {
        forward(stderr, sender, Output::Stderr);
    }

    let (mut log_file, log_path) = log.unzip();
    let mut view = UpdateView::new(current);
    let mut screen = Screen::new();
    let started = Instant::now();
    loop {
        let output = receiver.recv_timeout(FRAME);
        // Sample before applying a step change so a finished download keeps its final size.
        if let Some(file) = view.download_file()
            && let Ok(metadata) = std::fs::metadata(update_dir.join("work").join(file))
        {
            view.observe_download(metadata.len());
        }
        let now = Instant::now();
        match output {
            Ok(output) => {
                let (Output::Stdout(raw) | Output::Stderr(raw)) = &output;
                // The log keeps the script's bytes as written, whatever their encoding.
                if let Some(log) = log_file.as_mut() {
                    let _ = log.write_all(raw);
                }
                let text = String::from_utf8_lossy(raw);
                let line = text.trim_end_matches(['\r', '\n']);
                match &output {
                    Output::Stdout(_) => view.stdout_line(line, now),
                    Output::Stderr(_) => view.stderr_line(line),
                }
            }
            Err(mpsc::RecvTimeoutError::Timeout) => {}
            Err(mpsc::RecvTimeoutError::Disconnected) => break,
        }
        let frame = (now - started).as_millis() / FRAME.as_millis();
        screen.draw(&view.live(now, frame as usize), now);
    }
    let status = child.wait()?;
    let exit = if status.success() {
        Exit::Success
    } else if matches!(platform, StandalonePlatform::Windows) && status.code() == Some(75) {
        Exit::Pending
    } else {
        Exit::Failed(status.to_string())
    };
    let failed = matches!(exit, Exit::Failed(_));
    let log_display = log_path.map(|path| path.display().to_string());
    screen.finish(
        &view.finish(exit, Instant::now(), log_display.as_deref()),
        failed,
    );
    drop(temporary);
    if failed {
        // The summary already explains the failure; avoid a second error report.
        std::process::exit(status.code().unwrap_or(1));
    }
    Ok(())
}

fn forward(
    stream: impl std::io::Read + Send + 'static,
    sender: mpsc::Sender<Output>,
    wrap: fn(Vec<u8>) -> Output,
) {
    std::thread::spawn(move || {
        let mut reader = std::io::BufReader::new(stream);
        loop {
            let mut line = Vec::new();
            if !reader
                .read_until(b'\n', &mut line)
                .is_ok_and(|read| read > 0)
                || sender.send(wrap(line)).is_err()
            {
                break;
            }
        }
    });
}

/// Redraws the step list in place on a terminal, or prints only the summary otherwise.
/// Without a live terminal, a failure summary goes to stderr so it survives a redirected stdout.
struct Screen {
    live: bool,
    color: bool,
    width: usize,
    drawn: u16,
    last_draw: Option<Instant>,
}

impl Screen {
    fn new() -> Self {
        let live = std::io::stdout().is_terminal()
            && std::env::var("TERM").ok().as_deref() != Some("dumb");
        #[cfg(windows)]
        let ansi = live && crossterm::ansi_support::supports_ansi();
        #[cfg(not(windows))]
        let ansi = live;
        let color = ansi && supports_color::on(supports_color::Stream::Stdout).is_some();
        let width = crossterm::terminal::size().map_or(80, |(columns, _)| usize::from(columns));
        println!();
        Self {
            live,
            color,
            width: width.saturating_sub(1).max(20),
            drawn: 0,
            last_draw: None,
        }
    }

    fn draw(&mut self, lines: &[Line], now: Instant) {
        if !self.live || self.last_draw.is_some_and(|last| now - last < FRAME) {
            return;
        }
        self.last_draw = Some(now);
        self.paint(lines);
    }

    fn finish(&mut self, lines: &[Line], failed: bool) {
        if self.live {
            // Nothing redraws the summary, so let long lines such as the log path wrap.
            self.width = usize::MAX;
            self.paint(lines);
        } else {
            for line in lines {
                let line = render(line, /*color*/ false, usize::MAX);
                if failed {
                    eprintln!("{line}");
                } else {
                    println!("{line}");
                }
            }
        }
    }

    fn paint(&mut self, lines: &[Line]) {
        let mut out = std::io::stdout().lock();
        if self.drawn > 0 {
            let _ = queue!(out, MoveToPreviousLine(self.drawn));
        }
        let _ = queue!(out, Clear(ClearType::FromCursorDown));
        for line in lines {
            let _ = writeln!(out, "{}", render(line, self.color, self.width));
        }
        let _ = out.flush();
        self.drawn = u16::try_from(lines.len()).unwrap_or(u16::MAX);
    }
}
