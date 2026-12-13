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
                    (settings, SCAN_INTERVAL)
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
    scheduler.set_settings(/*weekly*/ false, /*auto_redeem*/ None);
    scheduler.set_settings(/*weekly*/ false, Some(AutoRedeemResets::default()));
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
                async { (SchedulerSettings::default(), SCAN_INTERVAL) }
            },
            receiver,
        )),
    };
    tokio::task::yield_now().await;
    tokio::time::advance(SCAN_INTERVAL).await;
    tokio::task::yield_now().await;
    scheduler.set_settings(/*weekly*/ false, initial.auto_redeem);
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
            weekly: true,
            auto_redeem: None,
        }
        .enabled()
    );
    assert!(
        SchedulerSettings {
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
    for id in ["other", "active"] {
        let claims = json!({
            "email": format!("{id}@example.com"),
            "exp": Utc::now().timestamp() + 86400,
            "https://api.openai.com/auth": {"chatgpt_account_id": id, "chatgpt_plan_type": "pro"}
        });
        let payload = URL_SAFE_NO_PAD.encode(claims.to_string());
        let token = format!("e30.{payload}.test");
        let auth = json!({
            "tokens": {"id_token":token,"access_token":token,"refresh_token":"test","account_id":id},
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
        Mock::given(path("/api/codex/rate-limit-reset-credits"))
            .and(header("chatgpt-account-id", id))
            .respond_with(
                ResponseTemplate::new(200).set_body_json(json!({"available_count":0,"credits":[]})),
            )
            .expect(2)
            .mount(&server)
            .await;
    }
    Mock::given(path("/api/codex/usage"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "plan_type":"pro",
            "rate_limit":{"allowed":true,"limit_reached":false,"primary_window":null,"secondary_window":null}
        })))
        .expect(4)
        .mount(&server).await;

    let settings = SchedulerSettings {
        weekly: false,
        auto_redeem: Some(AutoRedeemResets::default()),
    };
    let terminal = |now_ms, settings, preflight| {
        let config = config.clone();
        async move {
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
        }
    };
    let unsupported = Err(WeeklyWindowPingOutcome::UnsupportedRouting);
    assert_eq!(
        terminal(0, settings, unsupported).await,
        (settings, SCAN_INTERVAL)
    );
    let supported = |now_ms| terminal(now_ms, settings, Ok(()));
    assert_eq!(supported(0).await, (settings, SCAN_INTERVAL));
    assert_eq!(
        supported(120_000).await,
        (settings, Duration::from_secs(180))
    );
    assert_eq!(server.received_requests().await.unwrap().len(), 4);
    let owner = store.try_acquire_weekly_window_scan().unwrap().unwrap();
    assert!(supported(300_000).await.1 < SCAN_INTERVAL);
    drop(owner);
    assert_eq!(supported(301_000).await, (settings, SCAN_INTERVAL));
    server.verify().await;
}
