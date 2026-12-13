use std::sync::Arc;
use std::sync::atomic::AtomicBool;
use std::sync::atomic::AtomicUsize;
use std::sync::atomic::Ordering;

use codex_http_client::OutboundProxyPolicy;
use codex_model_provider_info::ModelProviderInfo;
use codex_model_provider_info::OPENAI_PROVIDER_ID;

use super::*;
use crate::codex_plus_plus::native_account_maintenance;
use pretty_assertions::assert_eq;

#[tokio::test]
async fn custom_conversation_provider_keeps_native_maintenance_eligible() {
    let home = tempfile::tempdir().unwrap();
    let mut config = crate::legacy_core::config::ConfigBuilder::default()
        .codex_home(home.path().into())
        .build()
        .await
        .unwrap();
    config.model_provider_id = "custom".to_string();
    config.model_provider =
        ModelProviderInfo::create_openai_provider(Some("http://localhost:1234/v1".to_string()));
    let account_home = home.path().join("accounts/acct_test");
    let request = native_account_maintenance::ping_request(&config, account_home.clone());
    assert_eq!(request.auth_config.codex_home, account_home);
    assert_eq!(request.model_provider_id, OPENAI_PROVIDER_ID);
    assert_eq!(preflight_native_account_maintenance(&config), Ok(()));

    config.respect_system_proxy = true;
    let routed = native_account_maintenance::ping_request(&config, home.path().into());
    assert_eq!(
        routed.http_client_factory.outbound_proxy_policy(),
        OutboundProxyPolicy::RespectSystemProxy
    );
    assert_eq!(
        preflight_native_account_maintenance(&config),
        Err(WeeklyWindowPingOutcome::UnsupportedRouting)
    );

    config.respect_system_proxy = false;
    config.chatgpt_base_url = "https://other.example/backend-api".to_string();
    assert_eq!(
        preflight_native_account_maintenance(&config),
        Err(WeeklyWindowPingOutcome::UnsupportedConfiguration)
    );
}

#[tokio::test(start_paused = true)]
async fn schedule_scans_on_time_and_observes_disable_until_dropped() {
    let scans = Arc::new(AtomicUsize::new(0));
    let task_scans = Arc::clone(&scans);
    let drained = Arc::new(AtomicBool::new(false));
    let task_drained = Arc::clone(&drained);
    let release = Arc::new(tokio::sync::Notify::new());
    let task_release = Arc::clone(&release);
    let (state, receiver) = watch::channel(SchedulerSettings {
        verification: ResetVerification::Verified,
        weekly: true,
        auto_redeem: None,
    });
    let scheduler = WeeklyWindowScheduler {
        state,
        statuses: Arc::new(Mutex::new(HashMap::new())),
        _task: tokio::spawn(run_schedule(
            move |settings, _control, _| {
                let scan = task_scans.fetch_add(1, Ordering::Relaxed);
                let release = Arc::clone(&task_release);
                let drained = Arc::clone(&task_drained);
                async move {
                    if scan == 2 {
                        release.notified().await;
                        drained.store(true, Ordering::Relaxed);
                    }
                    (settings, Some(SCAN_INTERVAL))
                }
            },
            receiver,
        )),
    };

    tokio::task::yield_now().await;
    assert_eq!(scans.load(Ordering::Relaxed), 1);
    tokio::time::advance(SCAN_INTERVAL).await;
    tokio::task::yield_now().await;
    assert_eq!(scans.load(Ordering::Relaxed), 2);

    let active_scan = scheduler.state.subscribe();
    scheduler.set_settings(
        /*weekly*/ false,
        /*auto_redeem*/ None,
        ResetVerification::Verified,
    );
    scheduler.set_settings(
        /*weekly*/ false,
        Some(AutoRedeemResets::default()),
        ResetVerification::Verified,
    );
    assert!(active_scan.has_changed().unwrap());
    tokio::task::yield_now().await;
    tokio::task::yield_now().await;
    assert_eq!(scans.load(Ordering::Relaxed), 3);

    drop(scheduler);
    release.notify_one();
    tokio::task::yield_now().await;
    assert!(drained.load(Ordering::Relaxed));
    tokio::time::advance(SCAN_INTERVAL).await;
    tokio::task::yield_now().await;
    assert_eq!(scans.load(Ordering::Relaxed), 3);
}

#[tokio::test(start_paused = true)]
async fn reconciled_settings_survive_ticks_and_an_explicit_save_can_enable_again() {
    let observed = Arc::new(Mutex::new(Vec::new()));
    let task_observed = Arc::clone(&observed);
    let initial = SchedulerSettings {
        verification: ResetVerification::Verified,
        weekly: false,
        auto_redeem: Some(AutoRedeemResets::default()),
    };
    let (state, receiver) = watch::channel(initial);
    let scheduler = WeeklyWindowScheduler {
        state,
        statuses: Arc::new(Mutex::new(HashMap::new())),
        _task: tokio::spawn(run_schedule(
            move |settings, _, _| {
                task_observed.lock().unwrap().push(settings.auto_redeem);
                async { (SchedulerSettings::default(), Some(SCAN_INTERVAL)) }
            },
            receiver,
        )),
    };
    tokio::task::yield_now().await;
    tokio::time::advance(SCAN_INTERVAL).await;
    tokio::task::yield_now().await;
    scheduler.set_settings(
        /*weekly*/ false,
        initial.auto_redeem,
        ResetVerification::Verified,
    );
    tokio::task::yield_now().await;
    assert_eq!(
        *observed.lock().unwrap(),
        vec![initial.auto_redeem, None, initial.auto_redeem]
    );
}

#[test]
fn scheduler_automation_is_enabled_by_either_setting() {
    assert!(!SchedulerSettings::default().enabled());
    assert!(
        SchedulerSettings {
            verification: ResetVerification::Verified,
            weekly: true,
            auto_redeem: None,
        }
        .enabled()
    );
    assert!(
        SchedulerSettings {
            verification: ResetVerification::Verified,
            weekly: false,
            auto_redeem: Some(AutoRedeemResets::default()),
        }
        .enabled()
    );
}

#[test]
fn scheduler_status_is_bounded() {
    let mut statuses = HashMap::new();
    for index in 0..=MAX_STATUS_ACCOUNTS {
        record_status(
            &mut statuses,
            &serde_json::from_str(&format!("\"acct_{index}\"")).expect("account id"),
            WeeklyWindowStatus::Waiting(Some(100)),
        );
    }
    assert_eq!(statuses.len(), MAX_STATUS_ACCOUNTS);
}

#[test]
fn ping_outcomes_preserve_safe_failure_evidence() {
    use WeeklyWindowPingOutcome::*;
    use WeeklyWindowUsage::*;
    let assert_completed = |outcome, usage, refreshed_usage| {
        assert_eq!(
            attempt_outcome(outcome, usage),
            WeeklyWindowAttemptOutcome::Completed { refreshed_usage }
        )
    };
    let usage = |unused| Present {
        unused,
        resets_at: Some(42),
    };
    assert_completed(Completed, usage(true), usage(true));
    assert_completed(Completed, Missing, Missing);
    assert_eq!(
        attempt_outcome(Rejected { status: Some(422) }, Missing),
        WeeklyWindowAttemptOutcome::Retryable {
            error: WeeklyWindowRetryableError::Rejected { status: Some(422) }
        }
    );
    assert_eq!(
        attempt_outcome(Ambiguous { status: Some(503) }, Missing),
        WeeklyWindowAttemptOutcome::Ambiguous { status: Some(503) }
    );
    assert_eq!(
        attempt_outcome(UnsupportedRouting, Missing),
        WeeklyWindowAttemptOutcome::Unsupported {
            error: WeeklyWindowError::UnsupportedRouting
        }
    );
}

#[tokio::test]
async fn staggered_terminals_share_reset_deadline_and_take_over_for_all_imports() {
    use base64::Engine as _;
    use base64::engine::general_purpose::URL_SAFE_NO_PAD;
    use codex_login::AuthCredentialsStoreMode;
    use serde_json::json;
    use wiremock::Mock;
    use wiremock::MockServer;
    use wiremock::ResponseTemplate;
    use wiremock::matchers::header;
    use wiremock::matchers::path;

    let home = tempfile::tempdir().unwrap();
    let mut config = crate::legacy_core::config::ConfigBuilder::default()
        .codex_home(home.path().into())
        .build()
        .await
        .unwrap();
    let server = MockServer::start().await;
    config.chatgpt_base_url = server.uri();
    let store = AccountStore::new(home.path().into());
    let mut other = None;
    for id in ["other", "active"] {
        let claims = json!({
            "email": format!("{id}@example.com"),
            "exp": Utc::now().timestamp() + 86400,
            "https://api.openai.com/auth": {"chatgpt_account_id": id, "chatgpt_plan_type": "pro"}
        });
        let payload = URL_SAFE_NO_PAD.encode(claims.to_string());
        let token = format!("e30.{payload}.test");
        let auth = json!({
            "tokens": {
                "id_token":token,"access_token":token,"refresh_token":id,"account_id":id,
                "oauth_provenance":{"issuer":server.uri(),"client_id":"test"}
            },
            "last_refresh": Utc::now(),
        });
        std::fs::write(home.path().join("auth.json"), auth.to_string()).unwrap();
        let profile = store
            .import_current(
                /*label*/ None,
                AuthCredentialsStoreMode::File,
                config.auth_keyring_backend_kind(),
            )
            .unwrap();
        assert!(
            store
                .set_automation_enabled(&profile.id, /*automation_enabled*/ false)
                .unwrap()
        );
        if id == "other" {
            other = Some(profile.id);
        }
        Mock::given(path("/oauth/token"))
            .and(wiremock::matchers::body_partial_json(
                json!({"refresh_token":id}),
            ))
            .respond_with(ResponseTemplate::new(200).set_body_json(json!({
                "id_token":token, "access_token":token, "refresh_token":id
            })))
            .expect(if id == "other" { 3 } else { 2 })
            .mount(&server)
            .await;
        let reads = AtomicUsize::new(0);
        Mock::given(path("/api/codex/rate-limit-reset-credits"))
            .and(header("chatgpt-account-id", id))
            .respond_with(move |_: &wiremock::Request| {
                let credits = if id == "other" && reads.fetch_add(1, Ordering::Relaxed) == 1 {
                    vec![json!({
                        "id":"new-credit", "reset_type":"codex_rate_limits", "status":"available",
                        "granted_at":"2026-01-01T00:00:00Z",
                        "expires_at": (Utc::now() + chrono::Duration::minutes(20)).to_rfc3339(),
                    })]
                } else {
                    Vec::new()
                };
                ResponseTemplate::new(200)
                    .set_body_json(json!({"available_count":credits.len(),"credits":credits}))
            })
            .expect(if id == "other" { 3 } else { 2 })
            .mount(&server)
            .await;
    }
    Mock::given(path("/api/codex/rate-limit-reset-credits/consume"))
        .and(header("chatgpt-account-id", "other"))
        .and(wiremock::matchers::body_partial_json(
            json!({"credit_id":"new-credit"}),
        ))
        .respond_with(
            ResponseTemplate::new(200).set_body_json(json!({"code":"reset","windows_reset":2})),
        )
        .expect(1)
        .mount(&server)
        .await;
    Mock::given(path("/api/codex/usage"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "plan_type":"pro",
            "rate_limit":{"allowed":true,"limit_reached":false,"primary_window":null,
            "secondary_window":{"used_percent":50,"limit_window_seconds":604800,
                "reset_after_seconds":3600,"reset_at":Utc::now().timestamp()+3600}}
        })))
        .expect(6)
        .mount(&server)
        .await;

    let settings = SchedulerSettings {
        verification: ResetVerification::Verified,
        weekly: false,
        auto_redeem: Some(AutoRedeemResets::default()),
    };
    let terminal = |now_ms, settings, preflight, config: Config| async move {
        let (_state, control) = watch::channel(settings);
        let (tx, _rx) = tokio::sync::mpsc::unbounded_channel();
        scan(
            ScanContext {
                config,
                now_ms,
                preflight,
                trigger: Trigger::Routine,
            },
            settings,
            control,
            Arc::default(),
            Arc::new(Mutex::new(auto_redeem_resets::CompletionNotices::new())),
            AppEventSender::new(tx),
        )
        .await
    };
    let failed = SchedulerSettings {
        verification: ResetVerification::Retained(None),
        auto_redeem: None,
        ..settings
    };
    assert_eq!(
        terminal(0, failed, Ok(()), config.clone()).await,
        (failed, Some(SCAN_INTERVAL))
    );
    let mut api_only = config.clone();
    api_only.forced_login_method = Some(ForcedLoginMethod::Api);
    assert_eq!(
        terminal(0, settings, Ok(()), api_only).await,
        (settings, Some(SCAN_INTERVAL))
    );
    let unsupported = Err(WeeklyWindowPingOutcome::UnsupportedRouting);
    assert_eq!(
        terminal(0, settings, unsupported, config.clone()).await,
        (settings, Some(SCAN_INTERVAL))
    );
    let supported = |now_ms| terminal(now_ms, settings, Ok(()), config.clone());
    assert_eq!(supported(0).await, (settings, Some(SCAN_INTERVAL)));
    assert_eq!(
        supported(120_000).await,
        (settings, Some(Duration::from_secs(180)))
    );
    assert_eq!(server.received_requests().await.unwrap().len(), 6);
    let file = home.path().join("config.toml");
    std::fs::write(&file, "[auto_redeem_resets]\n").unwrap();
    let (off, _) = supported(250_000).await;
    assert_eq!(off, SchedulerSettings::default());
    std::fs::write(&file, "[auto_redeem_resets]\nbefore_expiry_minutes=60\n").unwrap();
    assert_eq!(
        terminal(260_000, off, Ok(()), config.clone()).await,
        (settings, Some(Duration::from_secs(40)))
    );
    let owner = store.try_acquire_weekly_window_scan().unwrap().unwrap();
    assert_eq!(supported(300_000).await, (settings, None));
    drop(owner);
    let stale = SchedulerSettings {
        verification: ResetVerification::Verified,
        weekly: false,
        auto_redeem: Some(AutoRedeemResets {
            before_expiry_minutes: None,
            weekly_exhausted_min_wait_hours: std::num::NonZeroU64::new(72),
        }),
    };
    // Another owner finished a reset while this terminal waited. Its next
    // redemption replaces the receipt, so both notices must be delivered.
    let notices = Arc::new(Mutex::new(auto_redeem_resets::CompletionNotices::new()));
    let mut prior = store
        .acquire_reset_mutation_lease(other.as_ref().unwrap())
        .unwrap();
    let codex_login::ResetAttemptPhase::Redeeming {
        redeem_request_id, ..
    } = prior.load_or_begin("prior").unwrap()
    else {
        unreachable!()
    };
    prior
        .confirm_redeemed(
            &redeem_request_id,
            Utc::now().timestamp_nanos_opt().unwrap(),
            /*weekly_before*/ None,
        )
        .unwrap();
    prior.finish_weekly_activation().unwrap();
    drop(prior);
    let (_state, control) = watch::channel(stale);
    let (tx, mut events) = tokio::sync::mpsc::unbounded_channel();
    let takeover = scan(
        ScanContext {
            config: config.clone(),
            now_ms: 301_000,
            preflight: Ok(()),
            trigger: Trigger::Routine,
        },
        stale,
        control,
        Arc::default(),
        notices,
        AppEventSender::new(tx),
    )
    .await;
    assert_eq!(takeover, (settings, Some(SCAN_INTERVAL)));
    let notices = std::iter::from_fn(|| events.try_recv().ok())
        .filter(|event| matches!(event, crate::app_event::AppEvent::InsertHistoryCell(_)))
        .count();
    assert_eq!(notices, 2);
    let phase = store
        .acquire_reset_mutation_lease(&other.unwrap())
        .unwrap()
        .load_or_begin("pending")
        .unwrap();
    let codex_login::ResetAttemptPhase::Redeeming {
        redeem_request_id, ..
    } = phase
    else {
        panic!("expected pending redemption");
    };
    Mock::given(path("/api/codex/rate-limit-reset-credits/consume"))
        .and(wiremock::matchers::body_partial_json(json!({
            "credit_id":"pending","redeem_request_id": redeem_request_id
        })))
        .respond_with(
            ResponseTemplate::new(200).set_body_json(json!({"code":"no_credit","windows_reset":0})),
        )
        .expect(1)
        .mount(&server)
        .await;
    // A completed restricted pass covered only the active workspace.
    let mut restricted = config.clone();
    restricted.forced_chatgpt_workspace_id = Some(vec!["active".to_string()]);
    let mut schedule = Schedule::default();
    assert!(
        schedule
            .plan(
                settings,
                &ScanContext {
                    config: restricted,
                    now_ms: 601_000,
                    preflight: Ok(()),
                    trigger: Trigger::Routine
                }
            )
            .resets
    );
    schedule.save(&home.path().join("weekly-window-scan.json"));
    terminal(
        602_000,
        settings,
        Err(WeeklyWindowPingOutcome::UnsupportedRouting),
        config.clone(),
    )
    .await;
    server.verify().await;
}

#[tokio::test(start_paused = true)]
async fn explicit_save_survives_a_busy_lease() {
    let (state, control) = watch::channel(SchedulerSettings::default());
    let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel();
    tokio::spawn(run_schedule(
        move |settings, _, trigger| {
            tx.send(trigger).unwrap();
            async move {
                (
                    settings,
                    settings.auto_redeem.is_none().then_some(SCAN_INTERVAL),
                )
            }
        },
        control,
    ));
    assert_eq!(rx.recv().await, Some(Trigger::Routine));
    state.send_replace(SchedulerSettings {
        verification: ResetVerification::Verified,
        weekly: false,
        auto_redeem: Some(AutoRedeemResets::default()),
    });
    assert_eq!(rx.recv().await, Some(Trigger::SettingsChanged));
    assert_eq!(rx.recv().await, Some(Trigger::SettingsChanged));
}

#[tokio::test]
async fn weekly_follower_imports_status_and_distinct_policies_share_a_deadline() {
    let home = tempfile::tempdir().unwrap();
    std::fs::write(home.path().join("config.toml"), "[auto_redeem_resets]\n").unwrap();
    let config = crate::legacy_core::config::ConfigBuilder::default()
        .codex_home(home.path().into())
        .build()
        .await
        .unwrap();
    let id = serde_json::from_str("\"acct_example\"").unwrap();
    let statuses = HashMap::from([(id, WeeklyWindowStatus::Waiting(Some(80)))]);
    let mut schedule = Schedule {
        weekly: Some(0),
        statuses: vec![(None, statuses.clone())],
        ..Schedule::default()
    };
    schedule.save(&home.path().join("weekly-window-scan.json"));
    let settings = SchedulerSettings {
        verification: ResetVerification::Verified,
        weekly: true,
        auto_redeem: None,
    };
    let (_state, control) = watch::channel(settings);
    let (tx, mut events) = tokio::sync::mpsc::unbounded_channel();
    let sink = Arc::default();
    let context = |now_ms| ScanContext {
        config: config.clone(),
        now_ms,
        preflight: Ok(()),
        trigger: Trigger::Routine,
    };
    let notices = Arc::new(Mutex::new(auto_redeem_resets::CompletionNotices::new()));
    let store = AccountStore::new(home.path().into());
    std::fs::create_dir_all(home.path().join("accounts")).unwrap();
    std::fs::write(home.path().join("accounts/index.json"),
        r#"{"accounts":[{"id":"acct_example","label":"Primary","auth":{"scope":"file","path":"accounts/acct_example/auth.json"}}]}"#).unwrap();
    let mut lease = store
        .acquire_reset_mutation_lease(statuses.keys().next().unwrap())
        .unwrap();
    let codex_login::ResetAttemptPhase::Redeeming {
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
    lease.finish_weekly_activation().unwrap();
    drop(lease);
    let follower = |now_ms| {
        scan(
            context(now_ms),
            settings,
            control.clone(),
            Arc::clone(&sink),
            Arc::clone(&notices),
            AppEventSender::new(tx.clone()),
        )
    };
    let owner = store.try_acquire_weekly_window_scan().unwrap().unwrap();
    tokio::time::pause();
    for now_ms in [0, 1000] {
        assert_eq!(follower(now_ms).await, (settings, None));
        assert!(events.try_recv().is_err());
        tokio::time::advance(Duration::from_secs(1)).await;
    }
    drop(owner);
    assert_eq!(
        follower(2000).await,
        (settings, Some(Duration::from_secs(298)))
    );
    assert!(matches!(
        events.try_recv(),
        Ok(crate::app_event::AppEvent::UsageResetCompleted { .. })
    ));
    assert!(matches!(
        events.try_recv(),
        Ok(crate::app_event::AppEvent::InsertHistoryCell(_))
    ));
    assert!(events.try_recv().is_err());
    assert_eq!(*sink.lock().unwrap(), statuses);
    let base = SchedulerSettings {
        verification: ResetVerification::Verified,
        weekly: true,
        auto_redeem: Some(AutoRedeemResets::default()),
    };
    let profile = SchedulerSettings {
        verification: ResetVerification::Verified,
        weekly: true,
        auto_redeem: Some(AutoRedeemResets {
            before_expiry_minutes: None,
            weekly_exhausted_min_wait_hours: std::num::NonZeroU64::new(72),
        }),
    };
    let plan = schedule.plan(base, &context(0));
    assert!(plan.resets && !plan.weekly);
    let plan = schedule.plan(profile, &context(120_000));
    assert!(plan.resets);
    assert_eq!(plan.next, Duration::from_secs(180));
    let mut restricted = context(121_000);
    restricted.config.forced_chatgpt_workspace_id = Some(vec!["work".to_string()]);
    let plan = schedule.plan(base, &restricted);
    assert!(plan.resets && plan.weekly);
    schedule.statuses.push((plan.workspaces, HashMap::new()));
    assert!(!schedule.plan(base, &restricted).weekly);
    assert!(!schedule.plan(base, &context(121_000)).weekly);
    for selection in [base, profile] {
        assert!(!schedule.plan(selection, &context(121_000)).resets);
    }
}
