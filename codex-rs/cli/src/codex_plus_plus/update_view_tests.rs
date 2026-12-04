use super::Exit;
use super::UpdateView;
use super::render;
use pretty_assertions::assert_eq;
use std::time::Duration;
use std::time::Instant;

const LOG: &str = "/tmp/codex-update.log";

fn plain(lines: Vec<super::Line>) -> String {
    lines
        .iter()
        .map(|line| {
            render(line, /*color*/ false, usize::MAX)
                .trim_end()
                .to_string()
        })
        .collect::<Vec<_>>()
        .join("\n")
}

fn feed(view: &mut UpdateView, start: Instant, events: &[(u64, &str)]) {
    for (millis, line) in events {
        view.stdout_line(line, start + Duration::from_millis(*millis));
    }
}

fn downloading(start: Instant) -> UpdateView {
    let mut view = UpdateView::new(Some("0.173.0-fork.3".to_string()));
    feed(
        &mut view,
        start,
        &[
            (300, "@codex-update version 0.174.0-fork.1"),
            (400, "@codex-update download 181969095 npm.tgz"),
        ],
    );
    view
}

#[test]
fn download_progress_shows_bar_size_and_speed() {
    let start = Instant::now();
    let mut view = downloading(start);
    view.observe_download(/*bytes*/ 104_000_000);
    insta::assert_snapshot!(plain(view.live(start + Duration::from_millis(7_830), /*frame*/ 2)), @"
    Codex++  0.173.0-fork.3 → 0.174.0-fork.1

    ⠹ Downloading  ━━━━━━━━━━━─────────  104 / 182 MB · 14 MB/s
    ");
}

#[test]
fn successful_update_lists_each_step() {
    let start = Instant::now();
    let mut view = downloading(start);
    view.observe_download(/*bytes*/ 181_969_095);
    view.stdout_line("Writing web request", start);
    feed(
        &mut view,
        start,
        &[
            (9_400, "@codex-update verify"),
            (10_600, "@codex-update install"),
        ],
    );
    let lines = view.finish(
        Exit::Success,
        start + Duration::from_millis(12_900),
        Some(LOG),
    );
    insta::assert_snapshot!(plain(lines), @"
    Codex++  0.173.0-fork.3 → 0.174.0-fork.1

    ✓ Downloaded   182 MB                        9s
    ✓ Verified                                   1s
    ✓ Installed                                  2s

    Done. Restart Codex to use 0.174.0-fork.1.
    ");
}

#[test]
fn pending_windows_upgrade_asks_to_close_sessions() {
    let start = Instant::now();
    let mut view = downloading(start);
    view.observe_download(/*bytes*/ 181_969_095);
    feed(
        &mut view,
        start,
        &[
            (9_400, "@codex-update verify"),
            (10_600, "@codex-update install"),
        ],
    );
    let lines = view.finish(
        Exit::Pending,
        start + Duration::from_millis(12_900),
        Some(LOG),
    );
    insta::assert_snapshot!(plain(lines), @"
    Codex++  0.173.0-fork.3 → 0.174.0-fork.1

    ✓ Downloaded   182 MB                        9s
    ✓ Verified                                   1s
    ! Ready        close open Codex sessions first

    Then run codex to finish updating to 0.174.0-fork.1.
    ");
}

#[test]
fn failures_name_the_step_and_reason() {
    let start = Instant::now();
    let mut reported = downloading(start);
    reported.observe_download(/*bytes*/ 181_969_095);
    feed(
        &mut reported,
        start,
        &[
            (9_400, "@codex-update verify"),
            (9_500, "@codex-update error npm SHA-512 mismatch."),
        ],
    );
    let mut unix = UpdateView::new(Some("0.173.0-fork.3".to_string()));
    unix.stderr_line("curl: (6) Could not resolve host: registry.npmjs.org");
    unix.stderr_line("No usable published Codex++ package.");
    let mut activator = downloading(start);
    feed(
        &mut activator,
        start,
        &[
            (9_400, "@codex-update verify"),
            (10_600, "@codex-update install"),
        ],
    );
    activator.stderr_line("C:\\Temp\\install.ps1 : Installed Codex++ target is not reachable");
    activator.stderr_line("At line:1 char:1");
    activator.stderr_line("+ FullyQualifiedErrorId : install.ps1");
    let end = start + Duration::from_millis(12_900);
    let failed =
        |view: UpdateView| plain(view.finish(Exit::Failed("exit code: 1".into()), end, Some(LOG)));
    insta::assert_snapshot!(
        [failed(reported), failed(unix), failed(activator)].join("\n---\n"),
        @"
    Codex++  0.173.0-fork.3 → 0.174.0-fork.1

    ✓ Downloaded   182 MB                        9s
    ✗ Verify       npm SHA-512 mismatch.

    Nothing was changed. Log: /tmp/codex-update.log
    ---
    ✗ Check        No usable published Codex++ package.

    Nothing was changed. Log: /tmp/codex-update.log
    ---
    Codex++  0.173.0-fork.3 → 0.174.0-fork.1

    ✓ Downloaded                                 9s
    ✓ Verified                                   1s
    ✗ Install      Installed Codex++ target is not reachable

    Log: /tmp/codex-update.log
    "
    );
}

#[test]
fn matching_release_reports_up_to_date() {
    let mut view = UpdateView::new(Some("0.174.0-fork.1".to_string()));
    view.stdout_line("@codex-update current", Instant::now());
    assert_eq!(
        plain(view.finish(Exit::Success, Instant::now(), Some(LOG))),
        "Codex++ 0.174.0-fork.1 is up to date."
    );
}
