use std::num::NonZeroU64;

use codex_protocol::protocol::RateLimitWindow;
use pretty_assertions::assert_eq;
use wiremock::Mock;
use wiremock::MockServer;
use wiremock::ResponseTemplate;
use wiremock::matchers::body_partial_json;
use wiremock::matchers::method;
use wiremock::matchers::path;

use super::*;
use crate::history_cell::HistoryCell;

const NOW: i64 = 1_800_000_000;
const TEST_ID_TOKEN: &str = "eyJhbGciOiJub25lIiwidHlwIjoiSldUIn0.eyJlbWFpbCI6InVzZXJAZXhhbXBsZS5jb20iLCJlbWFpbF92ZXJpZmllZCI6dHJ1ZSwiaHR0cHM6Ly9hcGkub3BlbmFpLmNvbS9hdXRoIjp7ImNoYXRncHRfdXNlcl9pZCI6InVzZXItMTIzNDUiLCJ1c2VyX2lkIjoidXNlci0xMjM0NSIsImNoYXRncHRfcGxhbl90eXBlIjoicHJvIiwiY2hhdGdwdF9hY2NvdW50X2lkIjoiYWNjb3VudC0xMjMifX0.c2ln";

fn settings() -> AutoRedeemResets {
    AutoRedeemResets {
        before_expiry_minutes: NonZeroU64::new(60),
        weekly_exhausted_min_wait_hours: NonZeroU64::new(72),
    }
}

#[test]
fn project_config_cannot_enable_redemption() {
    let project = codex_config::ConfigLayerEntry::new(
        codex_config::ConfigLayerSource::Project {
            dot_codex_folder: std::env::current_dir().unwrap().try_into().unwrap(),
        },
        toml::from_str(
            "[auto_redeem_resets]\nbefore_expiry_minutes=1\nweekly_exhausted_min_wait_hours=1",
        )
        .unwrap(),
    );
    let stack =
        ConfigLayerStack::new(vec![project], Default::default(), Default::default()).unwrap();
    let credits = RateLimitResetCreditsDetails {
        available_count: 1,
        credits: vec![credit("reset", None)],
    };
    assert_eq!(
        select_credit(
            &credits,
            &usage(100.0, Some(NOW + 73 * 60 * 60), true),
            super::settings(&stack).unwrap(),
            NOW,
        ),
        None,
    );
}

fn credit(id: &str, expires_at: Option<i64>) -> RateLimitResetCreditDetails {
    RateLimitResetCreditDetails {
        id: id.to_string(),
        reset_type: "codex_rate_limits".to_string(),
        status: "available".to_string(),
        granted_at: "2026-01-01T00:00:00Z".to_string(),
        expires_at: expires_at
            .map(|value| DateTime::from_timestamp(value, 0).unwrap().to_rfc3339()),
        title: None,
        description: None,
    }
}

fn usage(used_percent: f64, resets_at: Option<i64>, reached: bool) -> RateLimitsWithResetCredits {
    RateLimitsWithResetCredits {
        rate_limits: vec![RateLimitSnapshot {
            limit_id: Some("codex".to_string()),
            limit_name: None,
            normal_model_slug: None,
            primary: Some(RateLimitWindow {
                used_percent: 100.0,
                window_minutes: Some(300),
                resets_at: Some(NOW + 300),
            }),
            secondary: Some(RateLimitWindow {
                used_percent,
                window_minutes: Some(MINUTES_PER_WEEK),
                resets_at,
            }),
            credits: None,
            individual_limit: None,
            spend_control_reached: None,
            plan_type: None,
            rate_limit_reached_type: reached.then_some(RateLimitReachedType::RateLimitReached),
        }],
        rate_limit_reset_credits: None,
        ordinary_usage_allowed: None,
        account_id: None,
        user_id: None,
        rate_limit_upsell: None,
    }
}

#[test]
fn strict_selection_is_deterministic_and_fails_closed() {
    let mut duplicate = credit("duplicate", Some(NOW + 60));
    duplicate.status = "available".to_string();
    let cases = [
        (
            "expiry ignores weekly ambiguity",
            vec![
                credit("later", Some(NOW + 120)),
                credit("earlier", Some(NOW + 60)),
            ],
            usage(50.0, None, false),
            Some("earlier"),
        ),
        (
            "far expiry is not eligible",
            vec![credit("far", Some(NOW + 3_601))],
            usage(50.0, Some(NOW + 400_000), false),
            None,
        ),
        (
            "weekly exhaustion selects a non-expiring credit",
            vec![credit("stable", None)],
            usage(100.0, Some(NOW + 73 * 60 * 60), true),
            Some("stable"),
        ),
        (
            "wrong exhaustion type fails closed",
            vec![credit("stable", None)],
            usage(100.0, Some(NOW + 73 * 60 * 60), false),
            None,
        ),
        (
            "duplicate exact ids are rejected",
            vec![duplicate.clone(), duplicate],
            usage(50.0, None, false),
            None,
        ),
        (
            "expired credits are rejected",
            vec![credit("expired", Some(NOW))],
            usage(100.0, Some(NOW + 73 * 60 * 60), true),
            None,
        ),
    ];
    for (name, credits, usage, expected) in cases {
        assert_eq!(
            select_credit(
                &RateLimitResetCreditsDetails {
                    available_count: credits.len() as i64,
                    credits,
                },
                &usage,
                settings(),
                NOW,
            )
            .as_deref(),
            expected,
            "{name}"
        );
    }
    assert!(!FreshRedemption::RecoveryOnly.allowed());
}

#[test]
fn redemption_triggers_can_be_enabled_independently() {
    let credits = RateLimitResetCreditsDetails {
        available_count: 1,
        credits: vec![credit("reset", Some(NOW + 60))],
    };
    let expiry_only = AutoRedeemResets {
        weekly_exhausted_min_wait_hours: None,
        ..settings()
    };
    let exhaustion_only = AutoRedeemResets {
        before_expiry_minutes: None,
        ..settings()
    };
    for (settings, used_percent, expected) in [
        (expiry_only, 50.0, Some("reset")),
        (exhaustion_only, 50.0, None),
        (exhaustion_only, 100.0, Some("reset")),
        (
            AutoRedeemResets {
                before_expiry_minutes: None,
                weekly_exhausted_min_wait_hours: None,
            },
            100.0,
            None,
        ),
    ] {
        assert_eq!(
            select_credit(
                &credits,
                &usage(
                    used_percent,
                    Some(NOW + 73 * 60 * 60),
                    /*reached*/ true
                ),
                settings,
                NOW
            )
            .as_deref(),
            expected
        );
    }
    let non_expiring = RateLimitResetCreditsDetails {
        available_count: 1,
        credits: vec![credit("reset", None)],
    };
    assert_eq!(
        select_credit(
            &non_expiring,
            &usage(
                /*used_percent*/ 100.0,
                Some(NOW + 73 * 60 * 60),
                /*reached*/ true
            ),
            expiry_only,
            NOW
        ),
        None
    );
}

#[test]
fn profile_match_requires_the_exact_workspace_identity() {
    let auth = CodexAuth::from_external_chatgpt_tokens(
        "e30.e30.c2ln",
        "workspace-a",
        /*chatgpt_plan_type*/ None,
    )
    .unwrap();
    let digest = Sha256::digest(b"account:workspace-a");
    let expected: AccountId = serde_json::from_str(&format!("\"acct_{digest:.16x}\"")).unwrap();
    let other: AccountId = serde_json::from_str("\"acct_other\"").unwrap();
    assert!(matches_profile(&expected, &auth));
    assert!(!matches_profile(&other, &auth));

    let mut tokens = auth.get_token_data().unwrap();
    tokens.account_id = None;
    tokens.id_token.chatgpt_account_id = None;
    tokens.id_token.chatgpt_user_id = Some("user-a".to_string());
    let digest = Sha256::digest(b"user:user-a");
    assert_eq!(profile_id(&tokens), Some(format!("acct_{digest:.16x}")));
}

#[test]
fn exact_weekly_accepts_an_unused_window_without_a_reset_time() {
    let usage = usage(0.0, None, false);
    assert_eq!(exact_weekly(&usage).unwrap().1.used_percent, 0.0);
}

#[test]
fn automatic_selection_flag_does_not_gate_reset_automation() {
    let home = tempfile::tempdir().unwrap();
    let id: AccountId = serde_json::from_str("\"acct_test\"").unwrap();
    let account_home = home.path().join("accounts").join(id.as_str());
    std::fs::create_dir_all(&account_home).unwrap();
    std::fs::write(account_home.join("auth.json"), "{}").unwrap();
    std::fs::write(
        home.path().join("accounts/index.json"),
        r#"{"accounts":[{"id":"acct_test","label":"test@example.com","enabled":true,"automation_enabled":false,"auth":{"scope":"file","path":"accounts/acct_test/auth.json"}}]}"#,
    )
    .unwrap();

    assert_eq!(
        current_account_home(&AccountStore::new(home.path().into()), &id).unwrap(),
        account_home
    );
}

async fn import_account(
    home: &std::path::Path,
    config: &mut Config,
    server: &MockServer,
    refreshes: u64,
) -> (AccountStore, AccountId) {
    config.chatgpt_base_url = server.uri();
    let auth = CodexAuth::from_external_chatgpt_tokens(
        TEST_ID_TOKEN,
        "account-123",
        /*chatgpt_plan_type*/ None,
    )
    .unwrap();
    let mut tokens = auth.get_token_data().unwrap();
    tokens.refresh_token = "test-refresh-token".to_string();
    tokens.oauth_provenance = Some(codex_login::token_data::AccountOAuthProvenance {
        issuer: server.uri(),
        client_id: "test-client".to_string(),
    });
    Mock::given(method("POST"))
        .and(path("/oauth/token"))
        .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
            "id_token": TEST_ID_TOKEN,
            "access_token": TEST_ID_TOKEN,
            "refresh_token": "refreshed-test-token",
        })))
        .expect(refreshes)
        .mount(server)
        .await;
    std::fs::write(
        home.join("auth.json"),
        serde_json::to_vec(&serde_json::json!({
            "tokens": tokens,
            "last_refresh": Utc::now(),
        }))
        .unwrap(),
    )
    .unwrap();
    let store = AccountStore::new(home.into());
    let profile = store
        .import_current(
            /*label*/ None,
            AuthCredentialsStoreMode::File,
            config.auth_keyring_backend_kind(),
        )
        .unwrap();
    (store, profile.id)
}

#[tokio::test]
async fn live_settings_are_checked_once_before_spending_and_cached() {
    let fresh_cases = [
        (
            "disable exhaustion",
            "[auto_redeem_resets]\nbefore_expiry_minutes=60",
            false,
            true,
            0,
        ),
        ("disable both", "[auto_redeem_resets]", true, false, 0),
        (
            "increase exhaustion wait",
            "[auto_redeem_resets]\nweekly_exhausted_min_wait_hours=96",
            false,
            true,
            0,
        ),
        (
            "shorten expiry threshold",
            "[auto_redeem_resets]\nbefore_expiry_minutes=15",
            true,
            false,
            0,
        ),
        ("unreadable settings", "[invalid", true, false, 0),
        (
            "expiry remains eligible",
            "[auto_redeem_resets]\nbefore_expiry_minutes=60",
            true,
            false,
            1,
        ),
        (
            "explicit exhaustion remains eligible",
            "[auto_redeem_resets]\nweekly_exhausted_min_wait_hours=72",
            false,
            true,
            1,
        ),
    ];
    let replay_cases = [
        (
            "failed verification retained exhaustion only",
            "[auto_redeem_resets]\nbefore_expiry_minutes=60",
            Some(30),
            false,
            0,
            true,
            "available",
        ),
        (
            "pending exhaustion disabled",
            "[auto_redeem_resets]\nbefore_expiry_minutes=60",
            None,
            true,
            0,
            true,
            "available",
        ),
        (
            "pending both disabled",
            "[auto_redeem_resets]",
            Some(30),
            false,
            0,
            true,
            "available",
        ),
        (
            "pending credit still eligible",
            "[auto_redeem_resets]\nweekly_exhausted_min_wait_hours=72",
            None,
            true,
            1,
            true,
            "available",
        ),
        (
            "redeemed credit reconciles",
            "[auto_redeem_resets]\nbefore_expiry_minutes=60",
            None,
            false,
            1,
            true,
            "redeemed",
        ),
        (
            "missing credit clears receipt",
            "[auto_redeem_resets]\nbefore_expiry_minutes=60",
            None,
            false,
            1,
            true,
            "missing",
        ),
        (
            "expired credit clears receipt",
            "[auto_redeem_resets]\nbefore_expiry_minutes=60",
            Some(-30),
            false,
            1,
            true,
            "available",
        ),
    ];
    let cases = fresh_cases
        .into_iter()
        .map(|(name, latest, expiring, exhausted, consumes)| {
            (
                name,
                latest,
                expiring.then_some(30),
                exhausted,
                consumes,
                false,
                "available",
            )
        })
        .chain(replay_cases);
    for (name, latest, expiry_minutes, exhausted, consumes, pending, status) in cases {
        let home = tempfile::tempdir().unwrap();
        std::fs::write(
            home.path().join("config.toml"),
            "[auto_redeem_resets]\nbefore_expiry_minutes=60\nweekly_exhausted_min_wait_hours=72",
        )
        .unwrap();
        let config_path = home.path().join("work.config.toml");
        std::fs::write(
            &config_path,
            "[auto_redeem_resets]\nbefore_expiry_minutes=60\nweekly_exhausted_min_wait_hours=72",
        )
        .unwrap();
        let mut config = crate::legacy_core::config::ConfigBuilder::default()
            .codex_home(home.path().into())
            .loader_overrides(codex_config::LoaderOverrides {
                user_config_path: Some(config_path.clone().try_into().unwrap()),
                user_config_profile: Some("work".parse().unwrap()),
                ..codex_config::LoaderOverrides::without_managed_config_for_tests()
            })
            .build()
            .await
            .unwrap();
        let server = MockServer::start().await;
        let (store, id) = import_account(home.path(), &mut config, &server, /*refreshes*/ 1).await;
        let pending_state = if pending {
            let mut lease = store.acquire_reset_mutation_lease(&id).unwrap();
            lease.load_or_begin("credit-1").unwrap();
            lease.state().unwrap()
        } else {
            codex_login::ResetState::default()
        };
        let reset_at = Utc::now().timestamp() + 73 * 60 * 60;
        let used = if exhausted { 100 } else { 50 };
        Mock::given(method("GET")).and(path("/api/codex/usage"))
            .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
                "plan_type":"pro",
                "rate_limit_reached_type": exhausted.then(|| serde_json::json!({"type":"rate_limit_reached"})),
                "rate_limit": {"allowed":!exhausted,"limit_reached":exhausted,
                    "primary_window":null,
                    "secondary_window":{"used_percent":used,"limit_window_seconds":604800,"reset_after_seconds":262800,"reset_at":reset_at}}
            }))).mount(&server).await;
        let expires_at = expiry_minutes
            .map(|minutes| (Utc::now() + chrono::Duration::minutes(minutes)).to_rfc3339());
        let mut credits = if status == "missing" {
            Vec::new()
        } else {
            vec![serde_json::json!({
                "id":"credit-1", "reset_type":"codex_rate_limits", "status":status,
                "granted_at":"2026-01-01T00:00:00Z", "expires_at":expires_at,
            })]
        };
        if pending {
            credits.push(serde_json::json!({"id":"other-credit", "reset_type":"codex_rate_limits", "status":"available",
                "granted_at":"2026-01-01T00:00:00Z", "expires_at":(Utc::now() + chrono::Duration::minutes(10)).to_rfc3339()}));
        }
        let credits = serde_json::json!({"available_count":credits.len(), "credits":credits});
        // Change the shared file while another session is already preparing redemption.
        Mock::given(method("GET"))
            .and(path("/api/codex/rate-limit-reset-credits"))
            .respond_with(move |_: &wiremock::Request| {
                std::fs::write(&config_path, latest).unwrap();
                ResponseTemplate::new(200).set_body_json(&credits)
            })
            .expect(1)
            .mount(&server)
            .await;
        let mut consume = Mock::given(method("POST"))
            .and(path("/api/codex/rate-limit-reset-credits/consume"))
            .and(body_partial_json(
                serde_json::json!({"credit_id":"credit-1"}),
            ));
        if let Some(ResetAttemptPhase::Redeeming {
            redeem_request_id, ..
        }) = &pending_state.phase
        {
            consume = consume.and(body_partial_json(
                serde_json::json!({"redeem_request_id":redeem_request_id}),
            ));
        }
        let code = if status == "missing" || expiry_minutes.is_some_and(|minutes| minutes < 0) {
            "no_credit"
        } else if status == "redeemed" {
            "already_redeemed"
        } else {
            "reset"
        };
        consume
            .respond_with(
                ResponseTemplate::new(200)
                    .set_body_json(serde_json::json!({"code":code,"windows_reset":2})),
            )
            .expect(consumes)
            .mount(&server)
            .await;
        if code == "already_redeemed" || code == "no_credit" {
            Mock::given(path("/api/codex/rate-limit-reset-credits/consume"))
                .and(body_partial_json(serde_json::json!({
                    "credit_id": "other-credit", "redeem_request_id": id.reset_request_id("other-credit"),
                })))
                .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({"code":"no_credit"})))
                .expect(1)
                .mount(&server).await;
        }
        let mut cached = super::settings(&config.config_layer_stack);
        let verification = if name == "failed verification retained exhaustion only" {
            ResetVerification::Retained(Some(AutoRedeemResets {
                before_expiry_minutes: None,
                weekly_exhausted_min_wait_hours: NonZeroU64::new(72),
            }))
        } else {
            ResetVerification::Verified
        };
        let result = process_account(
            &config,
            &store,
            &id,
            &mut cached,
            &FreshRedemption::Allowed,
            verification,
        )
        .await;
        if name == "failed verification retained exhaustion only" {
            result.unwrap();
            assert_eq!(cached, None);
        } else if name == "unreadable settings" {
            assert!(result.is_err());
        } else {
            result.unwrap();
            assert_eq!(
                cached,
                read_settings(&config.config_layer_stack).unwrap(),
                "{name}"
            );
        }
        server.verify().await;
        let state = store
            .acquire_reset_mutation_lease(&id)
            .unwrap()
            .state()
            .unwrap();
        if consumes == 0 || code == "no_credit" {
            assert_eq!(
                state,
                if consumes == 0 {
                    pending_state
                } else {
                    codex_login::ResetState::default()
                },
                "{name}"
            );
        } else {
            let request = server
                .received_requests()
                .await
                .unwrap()
                .into_iter()
                .find(|request| request.url.path().ends_with("/consume"))
                .unwrap();
            let request: serde_json::Value = serde_json::from_slice(&request.body).unwrap();
            assert_eq!(
                state,
                codex_login::ResetState {
                    previous: Vec::new(),
                    phase: exhausted.then_some(ResetAttemptPhase::ActivatingWeekly),
                    completion: Some(codex_login::ResetCompletion {
                        id: request["redeem_request_id"].as_str().unwrap().to_string(),
                        completed_at: state.completion.as_ref().unwrap().completed_at,
                        manual: false,
                        activation_pending: exhausted,
                        weekly_before: (!pending).then_some(100 - used),
                        weekly_after: Some(100 - used),
                    }),
                },
                "{name}"
            );
        }
    }
}

#[test]
fn completion_notice_snapshot() {
    let text = [
        (Some(1), Some(99)),
        (None, Some(80)),
        (Some(45), None),
        (None, None),
    ]
    .into_iter()
    .map(|(weekly_before, weekly_after)| {
        notice_cell(
            "Primary",
            &ResetCompletion {
                id: "test".into(),
                manual: false,
                activation_pending: false,
                completed_at: NOW * 1_000_000_000,
                weekly_before,
                weekly_after,
            },
        )
        .display_lines(80)
        .into_iter()
        .flat_map(|line| line.spans)
        .map(|span| span.content.into_owned())
        .collect::<String>()
    })
    .collect::<Vec<_>>()
    .join("\n");
    insta::with_settings!({ snapshot_path => "snapshots" }, {
        insta::assert_snapshot!("auto_redeem_completion_notice", text);
    });
}

#[test]
fn completion_notice_precedes_ready_signals_until_recovery_finishes() {
    let home = tempfile::tempdir().unwrap();
    let store = AccountStore::new(home.path().into());
    let id: AccountId = serde_json::from_str("\"acct_test\"").unwrap();
    std::fs::create_dir_all(home.path().join("accounts")).unwrap();
    std::fs::write(home.path().join("accounts/index.json"),
        r#"{"accounts":[{"id":"acct_test","label":"Primary","auth":{"scope":"file","path":"accounts/acct_test/auth.json"}}]}"#).unwrap();
    let mut notices = CompletionNotices::new();
    let mut lease = store.acquire_reset_mutation_lease(&id).unwrap();
    let ResetAttemptPhase::Redeeming {
        redeem_request_id, ..
    } = lease.load_or_begin("credit").unwrap()
    else {
        unreachable!()
    };
    lease
        .confirm_redeemed(
            &redeem_request_id,
            Utc::now().timestamp_nanos_opt().unwrap(),
            /*weekly_before*/ None,
        )
        .unwrap();
    drop(lease);
    let (tx, mut events) = tokio::sync::mpsc::unbounded_channel();
    let tx = AppEventSender::new(tx);
    notices.poll(&store, &tx);
    assert!(matches!(
        events.try_recv(),
        Ok(AppEvent::InsertHistoryCell(_))
    ));
    assert!(events.try_recv().is_err());
    store
        .acquire_reset_mutation_lease(&id)
        .unwrap()
        .finish_weekly_activation()
        .unwrap();
    // A subsequent request timed out after dispatch, before the next poll.
    store
        .acquire_reset_mutation_lease(&id)
        .unwrap()
        .load_or_begin("pending")
        .unwrap();
    for _ in 0..2 {
        notices.poll(&store, &tx);
        assert!(
            matches!(events.try_recv(), Ok(AppEvent::UsageResetCompleted { account_id, .. }) if account_id == id)
        );
        assert!(
            events.try_recv().is_err(),
            "redemption notice must remain deduplicated"
        );
    }
}

#[tokio::test]
async fn independent_homes_redeem_each_expiry_once_and_notify_both_terminals() {
    use serde_json::json;
    use std::sync::atomic::AtomicUsize;
    use std::sync::atomic::Ordering;

    let mut batches = Vec::new();
    let legacy_id = "78662595-8ace-4290-80f2-beb58abf0a37";
    for (code, legacy) in [
        ("reset", false),
        ("already_redeemed", false),
        ("reset", true),
    ] {
        let scans = if legacy { 2 } else { 1 };
        let home = tempfile::tempdir().unwrap();
        let mut config = crate::legacy_core::config::ConfigBuilder::default()
            .codex_home(home.path().into())
            .loader_overrides(codex_config::LoaderOverrides::without_managed_config_for_tests())
            .build()
            .await
            .unwrap();
        let server = MockServer::start().await;
        let (store, id) = import_account(home.path(), &mut config, &server, scans).await;
        if legacy {
            let file = current_account_home(&store, &id)
                .unwrap()
                .join("rate-limit-reset-state.json");
            let state = json!({"version":1, "completion":null,
                "phase":{"type":"redeeming","credit_id":"first","redeem_request_id":legacy_id}
            });
            std::fs::write(file, state.to_string()).unwrap();
        }
        let now = Utc::now();
        let credit = |id: &str, minutes| {
            json!({
                "id":id,"reset_type":"codex_rate_limits","status":"available",
                "granted_at":"2026-01-01T00:00:00Z",
                "expires_at":(now + chrono::Duration::minutes(minutes)).to_rfc3339()
            })
        };
        let mut credits = vec![
            credit("b", 20),
            credit("far", 90),
            credit("a", 20),
            credit("first", 10),
        ];
        if code == "already_redeemed" {
            credits.reverse();
        }
        Mock::given(path("/api/codex/rate-limit-reset-credits"))
            .respond_with(
                ResponseTemplate::new(200)
                    .set_body_json(json!({"available_count":4,"credits":credits})),
            )
            .expect(scans)
            .mount(&server)
            .await;
        let read = AtomicUsize::new(0);
        Mock::given(path("/api/codex/usage"))
            .respond_with(move |_: &wiremock::Request| {
                let index = read.fetch_add(1, Ordering::Relaxed);
                let replay = code == "already_redeemed";
                let used = if replay { 0 } else { [4, 3, 2, 1, 1][index] };
                let weekly = (!replay || index != 2).then(|| {
                    json!({"used_percent":used,
                    "limit_window_seconds":604800, "reset_after_seconds":3600,
                    "reset_at":now.timestamp()+3600})
                });
                ResponseTemplate::new(200).set_body_json(json!({
                    "plan_type":"pro",
                    "account_id": if replay && index == 3 { "other" } else { "account-123" },
                    "rate_limit":{"allowed":true,"limit_reached":false,"primary_window":null,
                        "secondary_window":weekly}
                }))
            })
            .expect(3 + scans)
            .mount(&server)
            .await;
        Mock::given(path("/api/codex/rate-limit-reset-credits/consume"))
            .respond_with(
                ResponseTemplate::new(200).set_body_json(json!({"code":code,"windows_reset":2})),
            )
            .expect(3)
            .mount(&server)
            .await;
        let mut terminals = [CompletionNotices::new(), CompletionNotices::new()];
        let mut cached = Some(settings());
        for _ in 0..scans {
            process_account(
                &config,
                &store,
                &id,
                &mut cached,
                &FreshRedemption::Allowed,
                ResetVerification::Verified,
            )
            .await
            .unwrap();
        }
        server.verify().await;
        let requests: Vec<serde_json::Value> = server
            .received_requests()
            .await
            .unwrap()
            .iter()
            .filter(|request| request.url.path().ends_with("/consume"))
            .map(|request| serde_json::from_slice(&request.body).unwrap())
            .collect();
        assert_eq!(
            requests
                .iter()
                .map(|r| r["credit_id"].as_str().unwrap())
                .collect::<Vec<_>>(),
            ["first", "a", "b"]
        );
        if legacy {
            assert_eq!(requests[0]["redeem_request_id"], legacy_id);
        } else {
            batches.push(requests);
        }
        let state = store
            .acquire_reset_mutation_lease(&id)
            .unwrap()
            .state()
            .unwrap();
        let readings = state
            .previous
            .iter()
            .chain(&state.completion)
            .map(|receipt| (receipt.weekly_before, receipt.weekly_after))
            .collect::<Vec<_>>();
        if code == "reset" {
            let mut expected = [96, 97, 98].map(|before| (Some(before), Some(before + 1)));
            if legacy {
                expected[0].0 = None;
            }
            assert_eq!(readings, expected);
            assert_eq!(state.phase, None);
        } else {
            assert_eq!(readings, [(None, Some(100)), (None, None), (None, None)]);
            assert_eq!(state.phase, Some(ResetAttemptPhase::ActivatingWeekly));
        }
        for terminal in &mut terminals {
            let (tx, mut events) = tokio::sync::mpsc::unbounded_channel();
            let tx = AppEventSender::new(tx);
            terminal.poll(&store, &tx);
            terminal.poll(&store, &tx);
            let notices = std::iter::from_fn(|| events.try_recv().ok())
                .filter(|event| matches!(event, AppEvent::InsertHistoryCell(_)))
                .count();
            assert_eq!(notices, 3);
        }
    }
    assert_eq!(batches[0], batches[1]);
}

#[tokio::test]
async fn recovery_finishes_while_next_ambiguous_credit_stays_pinned() {
    use serde_json::json;
    use std::sync::atomic::AtomicUsize;
    use std::sync::atomic::Ordering;

    let home = tempfile::tempdir().unwrap();
    let file = home.path().join("config.toml");
    std::fs::write(&file, "[auto_redeem_resets]\nbefore_expiry_minutes=60").unwrap();
    let mut config = crate::legacy_core::config::ConfigBuilder::default()
        .codex_home(home.path().into())
        .loader_overrides(codex_config::LoaderOverrides::without_managed_config_for_tests())
        .build()
        .await
        .unwrap();
    let server = MockServer::start().await;
    let (store, id) = import_account(home.path(), &mut config, &server, /*refreshes*/ 2).await;
    let mut notices = CompletionNotices::new();
    let now = Utc::now();
    let credits = ["a", "b"].map(|id| {
        json!({
            "id":id,"reset_type":"codex_rate_limits","status":"available",
            "granted_at":"2026-01-01T00:00:00Z",
            "expires_at":(now + chrono::Duration::minutes(10)).to_rfc3339()
        })
    });
    Mock::given(path("/api/codex/rate-limit-reset-credits"))
        .respond_with(
            ResponseTemplate::new(200)
                .set_body_json(json!({"available_count":2,"credits":credits})),
        )
        .expect(2)
        .mount(&server)
        .await;
    let read = AtomicUsize::new(0);
    Mock::given(path("/api/codex/usage"))
        .respond_with(move |_: &wiremock::Request| {
            let used = [3, 0, 1][read.fetch_add(1, Ordering::Relaxed)];
            ResponseTemplate::new(200).set_body_json(json!({
                "plan_type":"pro","rate_limit":{"allowed":true,"limit_reached":false,"primary_window":null,
                "secondary_window":{"used_percent":used,"limit_window_seconds":604800,
                    "reset_after_seconds":3600,"reset_at":now.timestamp()+3600}}
            }))
        }).expect(3).mount(&server).await;
    for (credit, response) in [
        (
            "a",
            ResponseTemplate::new(200).set_body_json(json!({"code":"reset","windows_reset":2})),
        ),
        ("b", ResponseTemplate::new(503)),
    ] {
        Mock::given(path("/api/codex/rate-limit-reset-credits/consume"))
            .and(body_partial_json(
                json!({"credit_id":credit,"redeem_request_id":id.reset_request_id(credit)}),
            ))
            .respond_with(response)
            .expect(1)
            .mount(&server)
            .await;
    }
    let mut cached = Some(settings());
    assert!(
        process_account(
            &config,
            &store,
            &id,
            &mut cached,
            &FreshRedemption::Allowed,
            ResetVerification::Verified
        )
        .await
        .is_err()
    );
    std::fs::write(
        file,
        "[auto_redeem_resets]\nweekly_exhausted_min_wait_hours=72",
    )
    .unwrap();
    process_account(
        &config,
        &store,
        &id,
        &mut cached,
        &FreshRedemption::Allowed,
        ResetVerification::Verified,
    )
    .await
    .unwrap();
    server.verify().await;
    let state = store
        .acquire_reset_mutation_lease(&id)
        .unwrap()
        .state()
        .unwrap();
    assert_eq!(
        state.phase,
        Some(ResetAttemptPhase::Redeeming {
            credit_id: "b".into(),
            redeem_request_id: id.reset_request_id("b"),
        })
    );
    let (tx, mut events) = tokio::sync::mpsc::unbounded_channel();
    notices.poll(&store, &AppEventSender::new(tx));
    assert!(
        matches!(events.try_recv(), Ok(AppEvent::UsageResetCompleted {account_id, ..}) if account_id == id)
    );
}
