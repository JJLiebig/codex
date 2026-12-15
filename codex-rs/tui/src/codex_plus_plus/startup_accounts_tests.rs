use super::*;
use pretty_assertions::assert_eq;

fn account_candidate(id: &str, automation_enabled: bool) -> AccountCandidate {
    AccountCandidate {
        id: serde_json::from_value(id.into()).expect("account id"),
        display_label: format!("{id}@example.com"),
        priority: 0,
        enabled: true,
        automation_enabled,
        usage_limit_resets_at: None,
        blocked: false,
    }
}

#[test]
fn startup_picker_preflight_is_conservative_for_enabled_or_unreadable_accounts() {
    let codex_home = tempfile::tempdir().expect("create Codex home");
    let index_path = codex_home.path().join("accounts/index.json");

    assert!(!may_run_startup_account_picker(codex_home.path()));

    std::fs::create_dir_all(index_path.parent().expect("accounts directory"))
        .expect("create accounts directory");
    std::fs::write(&index_path, "not json").expect("write unreadable account index");
    assert!(may_run_startup_account_picker(codex_home.path()));

    std::fs::write(
        &index_path,
        r#"{"accounts":[{"id":"acct_enabled","label":"enabled@example.com","auth":{"scope":"file","path":"accounts/acct_enabled/auth.json"}}]}"#,
    )
    .expect("write enabled account index");
    assert!(may_run_startup_account_picker(codex_home.path()));

    std::fs::write(
        index_path,
        r#"{"accounts":[{"id":"acct_disabled","label":"disabled@example.com","enabled":false,"auth":{"scope":"file","path":"accounts/acct_disabled/auth.json"}}]}"#,
    )
    .expect("write disabled account index");
    assert!(!may_run_startup_account_picker(codex_home.path()));
}

#[test]
fn daybreak_launch_uses_the_picker_even_with_a_running_local_daemon() -> std::io::Result<()> {
    let socket = codex_utils_absolute_path::AbsolutePathBuf::relative_to_current_dir("codex.sock")?;
    for (mode, saved) in [
        (Some("daybreak"), AutomaticAccountSelection::Disabled),
        (None, AutomaticAccountSelection::Daybreak),
    ] {
        let target = crate::app_server_target_for_launch(
            /*cloud*/ false,
            None,
            Some(socket.clone()),
            !requires_account_picker(mode, Some(saved)),
            /*workload_identity_selected*/ false,
            None,
        )?;
        assert!(target.supports_startup_account_picker());
    }
    Ok(())
}

#[test]
fn auto_account_requires_an_eligible_account() {
    assert_eq!(
        continue_without_account(/*auto_account*/ true)
            .expect_err("auto account must fail")
            .to_string(),
        "no eligible account is available for --auto-account"
    );
}

#[test]
fn picker_shows_local_reset_times_and_available_credits() {
    use chrono::TimeZone;

    for (month, expected) in [(1, "Jan 15 00:30"), (7, "Jul 15 00:30")] {
        let timestamp = chrono::Local
            .with_ymd_and_hms(
                /*year*/ 2026, month, /*day*/ 15, /*hour*/ 0, /*min*/ 30,
                /*sec*/ 0,
            )
            .single()
            .unwrap()
            .timestamp();
        let usage = account_usage::AccountUsage {
            plan_type: Some(codex_protocol::account::PlanType::ProMax),
            available_resets: Some(2),
            five_hour_reset_at: Some(timestamp),
            weekly_reset_at: Some(timestamp),
            ..Default::default()
        };
        let candidate = account_picker_candidate(
            &account_candidate("acct_local", /*automation_enabled*/ true),
            Some(&usage),
            /*in_use*/ false,
            /*is_current*/ false,
        );
        assert_eq!(
            (
                candidate.five_hour_reset.as_deref(),
                candidate.weekly_reset.as_deref(),
                candidate.available_resets
            ),
            (Some(expected), Some(expected), Some(2)),
        );
        assert_eq!(
            candidate.plan_type,
            Some(codex_protocol::account::PlanType::ProMax)
        );
    }
}
