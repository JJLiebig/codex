use super::*;
use crate::test_backend::VT100Backend;
use crossterm::event::KeyCode;
use crossterm::event::KeyEvent;
use crossterm::event::KeyModifiers;
use pretty_assertions::assert_eq;
use ratatui::Terminal;
use tokio_stream::wrappers::UnboundedReceiverStream;

fn candidates() -> Vec<AccountPickerCandidate> {
    vec![
        AccountPickerCandidate {
            id: "acct_a".to_string(),
            email: "first@example.com".to_string(),
            plan_type: Some(codex_protocol::account::PlanType::Plus),
            available_resets: Some(0),
            primary_window_label: "5h".to_string(),
            five_hour_reset: Some("Jul 10 17:00".to_string()),
            five_hour_usage_left_percent: Some(0),
            five_hour_exhausted: true,
            weekly_reset: Some("Jul 14".to_string()),
            weekly_usage_left_percent: Some(12),
            weekly_exhausted: false,
            blocked_until: None,
            blocked: false,
            in_use: true,
            is_current: true,
            is_default: false,
            daybreak: None,
        },
        AccountPickerCandidate {
            id: "acct_b".to_string(),
            email: "best@example.com".to_string(),
            plan_type: Some(codex_protocol::account::PlanType::Pro),
            available_resets: Some(2),
            primary_window_label: "5h".to_string(),
            five_hour_reset: Some("Jul 10 18:00".to_string()),
            five_hour_usage_left_percent: Some(72),
            five_hour_exhausted: false,
            weekly_reset: None,
            weekly_usage_left_percent: Some(84),
            weekly_exhausted: false,
            blocked_until: None,
            blocked: false,
            in_use: false,
            is_current: false,
            is_default: true,
            daybreak: None,
        },
        AccountPickerCandidate {
            id: "acct_c".to_string(),
            email: "unknown@example.com".to_string(),
            plan_type: None,
            available_resets: None,
            primary_window_label: "5h".to_string(),
            five_hour_reset: None,
            five_hour_usage_left_percent: None,
            five_hour_exhausted: false,
            weekly_reset: None,
            weekly_usage_left_percent: None,
            weekly_exhausted: false,
            blocked_until: None,
            blocked: false,
            in_use: false,
            is_current: false,
            is_default: false,
            daybreak: None,
        },
    ]
}

#[test]
fn account_picker_snapshot() {
    use codex_model_provider::DaybreakStatus;

    let mut rows = candidates();
    rows[0].daybreak = Some(DaybreakStatus::Blue);
    rows[1].daybreak = Some(DaybreakStatus::Red);
    rows[2].daybreak = Some(DaybreakStatus::Unknown);
    rows[2].plan_type = Some(codex_protocol::account::PlanType::Unknown);
    rows[1].available_resets = Some(12);
    rows[1].weekly_usage_left_percent = None;
    let mut weekly_only = rows[1].clone();
    weekly_only.daybreak = Some(DaybreakStatus::Unavailable);
    weekly_only.id = "acct_weekly".to_string();
    weekly_only.email = "weekly@example.com".to_string();
    weekly_only.plan_type = Some(codex_protocol::account::PlanType::ProLite);
    weekly_only.five_hour_reset = None;
    weekly_only.five_hour_usage_left_percent = None;
    weekly_only.weekly_reset = Some("Jul 15 12:00".to_string());
    weekly_only.weekly_usage_left_percent = Some(84);
    weekly_only.is_default = false;
    rows.push(weekly_only);
    let mut pro_max = rows[1].clone();
    pro_max.email = "max@example.com".to_string();
    pro_max.plan_type = Some(codex_protocol::account::PlanType::ProMax);
    pro_max.is_default = false;
    rows.push(pro_max);
    let view = new_view(
        &rows,
        /*selected_idx*/ 1,
        StartupAccountPickerMode::Timed,
        /*seconds_remaining*/ Some(15),
    );
    let mut terminal =
        Terminal::new(VT100Backend::new(/*width*/ 114, /*height*/ 10)).expect("terminal");
    terminal
        .draw(|frame| view.render(frame.area(), frame.buffer_mut()))
        .expect("render account picker");

    let usage = terminal
        .backend()
        .vt100()
        .screen()
        .cell(/*row*/ 3, /*col*/ 33)
        .expect("first usage description");
    assert_eq!(usage.contents(), "P");
    assert!(!usage.dim());
    insta::assert_snapshot!("account_picker_startup", terminal.backend());

    let view = new_view(
        &rows,
        /*selected_idx*/ 1,
        StartupAccountPickerMode::Manual,
        /*seconds_remaining*/ None,
    );
    terminal
        .draw(|frame| view.render(frame.area(), frame.buffer_mut()))
        .expect("render account picker after input");

    insta::assert_snapshot!("account_picker_manual", terminal.backend());

    let mut terminal =
        Terminal::new(VT100Backend::new(/*width*/ 80, /*height*/ 10)).expect("terminal");
    terminal
        .draw(|frame| view.render(frame.area(), frame.buffer_mut()))
        .expect("render narrow account picker");

    insta::assert_snapshot!("account_picker_narrow", terminal.backend());

    let view = new_view(
        &rows,
        /*selected_idx*/ 1,
        StartupAccountPickerMode::NoDaybreakMatch,
        /*seconds_remaining*/ None,
    );
    terminal
        .draw(|frame| view.render(frame.area(), frame.buffer_mut()))
        .expect("render account picker without Daybreak match");

    insta::assert_snapshot!("account_picker_no_daybreak_match", terminal.backend());
}

#[test]
fn default_candidate_prefers_backend_marked_default() {
    assert_eq!(
        default_candidate(&candidates()).map(|candidate| candidate.id.as_str()),
        Some("acct_b")
    );
}

#[test]
fn recommendation_avoids_accounts_used_by_other_sessions() {
    assert_eq!(recommended_candidate_index(&candidates()), 1);
}

#[test]
fn recommendation_avoids_exhausted_five_hour_window() {
    let mut candidates = candidates();
    candidates[0].in_use = false;
    candidates[0].is_current = false;
    candidates[1].in_use = true;
    candidates[2].five_hour_usage_left_percent = Some(0);
    candidates[2].five_hour_exhausted = true;

    assert_eq!(recommended_candidate_index(&candidates), 1);
}

#[test]
fn recommendation_does_not_treat_rounded_zero_as_exhausted() {
    let mut candidates = candidates();
    candidates[0].five_hour_exhausted = false;
    candidates[0].in_use = false;
    candidates[0].is_current = false;
    candidates[1].in_use = true;
    candidates[2].five_hour_exhausted = true;

    assert_eq!(recommended_candidate_index(&candidates), 0);
}

#[test]
fn enter_selects_highlighted_candidate() {
    let rows = candidates();
    let mut view = new_view(
        &rows,
        /*selected_idx*/ 1,
        StartupAccountPickerMode::Timed,
        /*seconds_remaining*/ Some(15),
    );

    view.handle_key_event(KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE));

    assert!(view.is_complete());
    assert_eq!(view.take_last_selected_index(), Some(1));
}

#[tokio::test(flavor = "current_thread", start_paused = true)]
async fn input_cancels_auto_selection() -> Result<()> {
    let (event_tx, event_rx) = mpsc::unbounded_channel();
    let mut tui = crate::tui::test_support::make_test_tui()?;
    let picker = run_startup_account_picker_with_events(
        &mut tui,
        candidates(),
        StartupAccountPickerMode::Timed,
        UnboundedReceiverStream::new(event_rx),
    );
    tokio::pin!(picker);

    event_tx.send(TuiEvent::Key(KeyEvent::new(
        KeyCode::Down,
        KeyModifiers::NONE,
    )))?;
    tokio::select! {
        biased;
        result = &mut picker => panic!("picker completed after input: {result:?}"),
        _ = tokio::task::yield_now() => {}
    }

    tokio::time::advance(STARTUP_AUTO_PICK_AFTER + Duration::from_secs(1)).await;
    tokio::select! {
        biased;
        result = &mut picker => panic!("picker auto-selected after input: {result:?}"),
        _ = tokio::task::yield_now() => {}
    }

    event_tx.send(TuiEvent::Key(KeyEvent::new(
        KeyCode::Enter,
        KeyModifiers::NONE,
    )))?;
    assert_eq!(
        picker.await?,
        Some(StartupAccountPickerSelection::User("acct_c".to_string()))
    );
    Ok(())
}
#[tokio::test(flavor = "current_thread", start_paused = true)]
async fn manual_modes_wait_for_selection() {
    for mode in [
        StartupAccountPickerMode::Manual,
        StartupAccountPickerMode::NoDaybreakMatch,
    ] {
        let (_event_tx, event_rx) = mpsc::unbounded_channel();
        let mut tui = crate::tui::test_support::make_test_tui().expect("test TUI");
        let picker = run_startup_account_picker_with_events(
            &mut tui,
            vec![candidates()[0].clone()],
            mode,
            UnboundedReceiverStream::new(event_rx),
        );
        tokio::pin!(picker);
        tokio::time::advance(STARTUP_AUTO_PICK_AFTER + Duration::from_secs(1)).await;
        let result = tokio::time::timeout(Duration::ZERO, &mut picker).await;
        assert!(result.is_err(), "{mode:?} picker completed without input");
    }
}

#[test]
fn weekly_only_accounts_fit_at_88_columns() {
    use codex_model_provider::DaybreakStatus;
    let mut rows = candidates();
    for row in &mut rows {
        row.five_hour_usage_left_percent = None;
        row.five_hour_reset = None;
        row.weekly_usage_left_percent = Some(100);
        row.weekly_reset = Some("Dec 26 23:01".to_owned());
        row.daybreak = Some(DaybreakStatus::Blue);
        row.plan_type = Some(codex_protocol::account::PlanType::ProMax);
    }
    rows[0].email = "account-number-1@sub.example.com".to_owned();
    rows[2].email = "account-number-2@sub.example.com".to_owned();
    rows[2].daybreak = Some(DaybreakStatus::Unavailable);
    let view = new_view(
        &rows,
        /*selected_idx*/ 1,
        StartupAccountPickerMode::Timed,
        /*seconds_remaining*/ Some(15),
    );
    let mut terminal =
        Terminal::new(VT100Backend::new(/*width*/ 88, /*height*/ 8)).expect("terminal");
    terminal
        .draw(|frame| view.render(frame.area(), frame.buffer_mut()))
        .expect("render weekly accounts");
    insta::assert_snapshot!("account_picker_weekly", terminal.backend());
}

#[test]
fn mixed_windows_and_offscreen_status() {
    let mut rows = candidates();
    rows[0].email = "日本@example.com".to_owned();
    rows[1].primary_window_label = "daily".to_owned();
    rows.extend(candidates());
    rows[4].is_default = false;
    let last = rows.last_mut().expect("last row");
    last.blocked_until = Some("Jul 14 08:00".to_owned());
    last.in_use = true;
    last.email = "longest-account@example.com".to_owned();
    let mut view = new_view(
        &rows,
        /*selected_idx*/ 1,
        StartupAccountPickerMode::Manual,
        /*seconds_remaining*/ None,
    );
    let mut terminal =
        Terminal::new(VT100Backend::new(/*width*/ 138, /*height*/ 7)).expect("terminal");
    terminal
        .draw(|frame| view.render(frame.area(), frame.buffer_mut()))
        .expect("render mixed windows");
    insta::assert_snapshot!("account_picker_above", terminal.backend());
    view.handle_key_event(KeyEvent::new(KeyCode::End, KeyModifiers::NONE));
    terminal
        .draw(|frame| view.render(frame.area(), frame.buffer_mut()))
        .expect("render unavailable account");
    insta::assert_snapshot!("account_picker_below", terminal.backend());
}

#[test]
fn narrow_accounts_with_similar_domains_remain_distinct() {
    let mut rows = candidates();
    rows[0].email = "alexander.smith@company-a.example.com".to_owned();
    rows[2].email = "alexander.smith@company-b.example.com".to_owned();
    for row in &mut rows {
        row.daybreak = Some(codex_model_provider::DaybreakStatus::Blue);
    }
    let view = new_view(
        &rows,
        /*selected_idx*/ 1,
        StartupAccountPickerMode::Manual,
        /*seconds_remaining*/ None,
    );
    let mut terminal =
        Terminal::new(VT100Backend::new(/*width*/ 80, /*height*/ 7)).expect("terminal");
    terminal
        .draw(|frame| view.render(frame.area(), frame.buffer_mut()))
        .expect("render similar domains");
    insta::assert_snapshot!("account_picker_domains", terminal.backend());

    let mut terminal =
        Terminal::new(VT100Backend::new(/*width*/ 48, /*height*/ 7)).expect("terminal");
    terminal
        .draw(|frame| view.render(frame.area(), frame.buffer_mut()))
        .expect("render similar domains beside usage and status");
    insta::assert_snapshot!("account_picker_domains_compact", terminal.backend());
}
