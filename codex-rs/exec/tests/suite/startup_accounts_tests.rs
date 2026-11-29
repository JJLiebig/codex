use codex_login::AccountStore;
use codex_login::AuthCredentialsStoreMode;
use codex_login::AuthKeyringBackendKind;
use core_test_support::responses;
use core_test_support::test_codex_exec::test_codex_exec;
use pretty_assertions::assert_eq;
use serde_json::json;
use wiremock::Mock;
use wiremock::ResponseTemplate;
use wiremock::matchers::header;
use wiremock::matchers::method;
use wiremock::matchers::path;

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn exec_selects_usage_before_credits_and_keeps_root_auth() -> anyhow::Result<()> {
    let id_token = concat!(
        "eyJhbGciOiJub25lIiwidHlwIjoiSldUIn0.",
        "eyJodHRwczovL2FwaS5vcGVuYWkuY29tL2F1dGgiOnsiY2hhdGdwdF9wbGFuX3R5cGUiOiJlbnRlcnByaXNlIiwiY2hhdGdwdF9hY2NvdW50X2lkIjoid29ya3NwYWNlIn19.",
        "c2lnbmF0dXJl",
    );
    // With no usable included allowance, both the current and chosen accounts
    // have an exhausted weekly window. Only the chosen account has credits.
    for (included_used, selection_override, api_key, expected) in [
        (2, None, None, "included"),
        (100, None, None, "credits"),
        (
            2,
            Some("automatic_account_selection='disabled'"),
            None,
            "current",
        ),
        (2, None, Some("explicit-key"), "explicit-key"),
    ] {
        let test = test_codex_exec();
        let server = responses::start_sse_server().await;
        let store = AccountStore::new(test.home_path().to_path_buf());
        let root = test.home_path().join("auth.json");
        for (account, used, credits) in [
            ("credits", 100, true),
            ("included", included_used, false),
            ("current", 100, false),
        ] {
            std::fs::write(
                &root,
                serde_json::to_vec(&json!({
                    "auth_mode": "chatgpt",
                    "tokens": {"id_token": id_token, "access_token": account,
                               "refresh_token": "test-refresh", "account_id": account},
                    "last_refresh": "2099-01-01T00:00:00Z",
                }))?,
            )?;
            store.import_current(
                Some(account.to_string()),
                AuthCredentialsStoreMode::File,
                AuthKeyringBackendKind::default(),
            )?;
            let probe_count = usize::from(selection_override.is_none() && api_key.is_none());
            Mock::given(method("GET"))
                .and(path("/backend-api/wham/usage"))
                .and(header("authorization", format!("Bearer {account}")))
                .respond_with(ResponseTemplate::new(200).set_body_json(json!({
                    "plan_type": "enterprise",
                    "rate_limit": {
                        "allowed": used < 100,
                        "limit_reached": used >= 100,
                        "primary_window": {
                            "used_percent": used, "limit_window_seconds": 604_800,
                            "reset_after_seconds": 86_400, "reset_at": 4_102_444_800_i64,
                        }
                    },
                    "credits": {"has_credits": credits, "unlimited": false},
                })))
                .expect(probe_count)
                .mount(&server)
                .await;
        }
        Mock::given(method("GET"))
            .and(path("/backend-api/wham/config/bundle"))
            .respond_with(ResponseTemplate::new(200).set_body_json(json!({})))
            .mount(&server)
            .await;
        let root_auth = std::fs::read(&root)?;
        let response = responses::mount_sse_once(
            &server,
            responses::sse(vec![responses::ev_completed("response")]),
        )
        .await;
        let mut cmd = test.cmd_with_server(&server);
        cmd.env_remove("CODEX_ACCESS_TOKEN")
            .env_remove("CODEX_API_KEY");
        if let Some(api_key) = api_key {
            cmd.env("CODEX_API_KEY", api_key);
        }
        if let Some(selection_override) = selection_override {
            cmd.args(["-c", selection_override]);
        }
        // Continue from an isolated config, as the review launcher does.
        cmd.arg("--ignore-user-config")
            .args(["-c", "cli_auth_credentials_store='file'"])
            .arg("-c")
            .arg(format!("chatgpt_base_url='{}/backend-api'", server.uri()))
            .args(["--skip-git-repo-check", "--json", "hello"])
            .assert()
            .success();
        assert_eq!(
            response.single_request().header("authorization"),
            Some(format!("Bearer {expected}"))
        );
        assert_eq!(std::fs::read(&root)?, root_auth);
        if selection_override.is_none() && api_key.is_none() {
            let requests = server.received_requests().await.expect("request logging");
            let policy = requests
                .iter()
                .rfind(|request| request.url.path() == "/backend-api/wham/config/bundle")
                .expect("fetch selected workspace policy");
            let authorization = format!("Bearer {expected}");
            assert_eq!(
                policy
                    .headers
                    .get("authorization")
                    .and_then(|value| value.to_str().ok()),
                Some(authorization.as_str()),
            );
        }
        server.verify().await;
    }
    Ok(())
}
