use std::sync::Arc;
use std::sync::atomic::AtomicBool;
use std::sync::atomic::Ordering;

use codex_login::AccountStore;
use codex_login::AuthCredentialsStoreMode;
use codex_login::AuthKeyringBackendKind;
use codex_login::REFRESH_TOKEN_URL_OVERRIDE_ENV_VAR;
use core_test_support::responses;
use core_test_support::test_codex_exec::TestCodexExecBuilder;
use core_test_support::test_codex_exec::test_codex_exec;
use pretty_assertions::assert_eq;
use serde_json::json;
use wiremock::Mock;
use wiremock::MockServer;
use wiremock::Request;
use wiremock::ResponseTemplate;
use wiremock::matchers::header;
use wiremock::matchers::method;
use wiremock::matchers::path;

use super::worktree::git;

const USAGE: &str = "/backend-api/wham/usage";
const POLICY: &str = "/backend-api/wham/config/bundle";

async fn imported_accounts(
    included_used: Option<u32>,
    credits_available: bool,
) -> anyhow::Result<(TestCodexExecBuilder, MockServer, AccountStore)> {
    let id_token = concat!(
        "eyJhbGciOiJub25lIiwidHlwIjoiSldUIn0.",
        "eyJodHRwczovL2FwaS5vcGVuYWkuY29tL2F1dGgiOnsiY2hhdGdwdF9wbGFuX3R5cGUiOiJlbnRlcnByaXNlIiwiY2hhdGdwdF9hY2NvdW50X2lkIjoid29ya3NwYWNlIn19.",
        "c2lnbmF0dXJl",
    );
    let test = test_codex_exec();
    let server = responses::start_sse_server().await;
    let store = AccountStore::new(test.home_path().to_path_buf());
    for (account, used, credits) in [
        ("credits", Some(100), credits_available),
        ("included", included_used, false),
        ("current", Some(100), false),
    ] {
        std::fs::write(
            test.home_path().join("auth.json"),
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
        let mut usage = json!({
            "plan_type": "enterprise",
            "credits": {"has_credits": credits, "unlimited": false},
        });
        if let Some(used) = used {
            usage["rate_limit"] = json!({
                "allowed": used < 100,
                "limit_reached": used >= 100,
                "primary_window": {
                    "used_percent": used, "limit_window_seconds": 604_800,
                    "reset_after_seconds": 86_400, "reset_at": i32::MAX,
                }
            });
        }
        Mock::given(method("GET"))
            .and(path(USAGE))
            .and(header("authorization", format!("Bearer {account}")))
            .respond_with(ResponseTemplate::new(200).set_body_json(usage))
            .mount(&server)
            .await;
    }
    Mock::given(method("GET"))
        .and(path(POLICY))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({})))
        .mount(&server)
        .await;
    Ok((test, server, store))
}

async fn failover_accounts() -> anyhow::Result<(TestCodexExecBuilder, MockServer)> {
    let (test, server, store) = imported_accounts(Some(2), /*credits_available*/ true).await?;
    let current = store
        .list()?
        .into_iter()
        .find(|profile| profile.label == "current")
        .expect("root account");
    assert!(store.set_automation_enabled(&current.id, /*automation_enabled*/ false)?);
    Ok((test, server))
}

fn exec_command(test: &TestCodexExecBuilder, server: &MockServer) -> assert_cmd::Command {
    let mut cmd = test.cmd_with_server(server);
    cmd.env_remove("CODEX_ACCESS_TOKEN")
        .env_remove("CODEX_API_KEY")
        .args(["-c", "cli_auth_credentials_store='file'"])
        .arg("-c")
        .arg(format!("chatgpt_base_url='{}/backend-api'", server.uri()))
        .args(["--skip-git-repo-check", "--json"]);
    cmd
}

fn review_command(test: &TestCodexExecBuilder, server: &MockServer) -> assert_cmd::Command {
    let mut cmd = exec_command(test, server);
    cmd.arg("--ignore-user-config");
    cmd
}

fn completed_response() -> String {
    responses::sse(vec![responses::ev_completed("response")])
}

fn request_accounts(requests: &[Request]) -> Vec<(&str, Option<&str>)> {
    requests
        .iter()
        .map(|request| {
            (
                request.url.path(),
                request
                    .headers
                    .get("authorization")
                    .and_then(|value| value.to_str().ok()),
            )
        })
        .collect()
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn explicit_auto_account_requires_a_usable_pick_even_with_automation_off()
-> anyhow::Result<()> {
    let (test, server, store) = imported_accounts(Some(2), /*credits_available*/ false).await?;
    std::fs::write(
        test.home_path().join("config.toml"),
        "automatic_account_selection = 'disabled'",
    )?;
    let response = responses::mount_sse_once(&server, completed_response()).await;
    exec_command(&test, &server)
        .args(["--auto-account", "hello"])
        .assert()
        .success();
    assert_eq!(
        response.single_request().header("authorization"),
        Some("Bearer included".into())
    );
    let included = store
        .list()?
        .into_iter()
        .find(|profile| profile.label == "included")
        .unwrap();
    store.set_automation_enabled(&included.id, /*automation_enabled*/ false)?;
    exec_command(&test, &server)
        .args(["--auto-account", "hello"])
        .assert()
        .failure()
        .stderr(predicates::str::contains("no eligible account"));
    Ok(())
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn daybreak_startup_ranks_enrolled_accounts_and_respects_model_support() -> anyhow::Result<()>
{
    let (test, server, store) = imported_accounts(Some(2), /*credits_available*/ true).await?;
    let workspaces = ["workspace", "included", "credits", "current"].map(|id| {
        json!({
            "id": id, "workspace_backend_origin": "https://chatgpt.com",
            "account_routing_override": "NO_CONSTRAINT"
        })
    });
    Mock::given(method("GET"))
        .and(path("/backend-api/wham/accounts/check"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({"accounts": workspaces})))
        .mount(&server)
        .await;
    for account in ["included", "credits"] {
        let model = |slug: &str, supported: bool| {
            let programs = if supported {
                vec!["standard", "daybreak_blue"]
            } else {
                vec!["standard"]
            };
            json!({
                "slug": slug, "display_name": slug, "base_instructions": "Test", "supported_reasoning_levels": [],
                "shell_type": "disabled", "visibility": "list", "supported_in_api": true,
                "priority": 0, "support_verbosity": false, "experimental_supported_tools": [],
                "truncation_policy": {"mode": "tokens", "limit": 10000},
                "available_access_programs": {
                    "cyber": programs,
                    "daybreak_availability": if supported { "available" } else { "unavailable_for_model" }
                }
            })
        };
        Mock::given(method("GET"))
            .and(path("/backend-api/models"))
            .and(header("authorization", format!("Bearer {account}")))
            .respond_with(ResponseTemplate::new(200).set_body_json(json!({"models": [
                model("limited", false), model("compatible", account == "included")
            ]})))
            .with_priority(1)
            .mount(&server)
            .await;
    }
    let command = || {
        let mut cmd = exec_command(&test, &server);
        cmd.arg("-c")
            .arg(format!("openai_base_url='{}/backend-api'", server.uri()))
            .args(["-c", "features.cli_daybreak=true"]);
        cmd
    };
    for (args, saved, expected) in [
        (vec!["--auto-account=daybreak"], "disabled", "standard"),
        (vec![], "daybreak", "standard"),
        (
            vec!["-m", "compatible", "-c", "daybreak=false"],
            "daybreak",
            "standard",
        ),
        (
            vec!["-m", "compatible", "--cyber-access-program", "standard"],
            "daybreak",
            "standard",
        ),
        (vec!["-m", "compatible"], "enabled", "daybreak_blue"),
        // The resumed thread uses its saved model and preference, even with a standard-only default.
        (vec!["resume", "--last"], "daybreak", "daybreak_blue"),
    ] {
        std::fs::write(
            test.home_path().join("config.toml"),
            format!("automatic_account_selection = '{saved}'\nmodel = 'limited'"),
        )?;
        let response = responses::mount_sse_once(&server, completed_response()).await;
        command().args(args).arg("hello").assert().success();
        let request = response.single_request();
        assert_eq!(
            request.header("authorization"),
            Some("Bearer included".to_string())
        );
        assert_eq!(
            request.body_json()["access_programs"],
            json!({"cyber": expected})
        );
    }
    // Only the standard-only account still has usable capacity and automation enabled.
    let enrolled = store
        .list()?
        .into_iter()
        .find(|profile| profile.label == "included")
        .unwrap();
    store.set_automation_enabled(&enrolled.id, /*automation_enabled*/ false)?;
    command()
        .arg("hello")
        .assert()
        .failure()
        .stderr(predicates::str::contains(
            "No eligible Daybreak-enrolled account",
        ));
    assert_eq!(
        server
            .received_requests()
            .await
            .unwrap()
            .iter()
            .filter(|r| r.method.as_str() == "POST" && r.url.path().ends_with("/responses"))
            .count(),
        6
    );
    Ok(())
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn exec_uses_included_quota_then_credits_with_the_selected_policy() -> anyhow::Result<()> {
    for (included_used, expected) in [(2, "included"), (100, "credits")] {
        let (test, server, store) =
            imported_accounts(Some(included_used), /*credits_available*/ true).await?;
        let selected = store
            .list()?
            .into_iter()
            .find(|profile| profile.label == expected)
            .expect("selected profile");
        let root = test.home_path().join("auth.json");
        let root_auth = std::fs::read(&root)?;
        let saw_lease = Arc::new(AtomicBool::new(false));
        let saw_lease_at_inference = Arc::clone(&saw_lease);
        let response = responses::mount_sse_once_match(
            &server,
            move |_: &Request| {
                saw_lease_at_inference.store(
                    store.account_in_use(&selected.id).unwrap_or(false),
                    Ordering::Relaxed,
                );
                true
            },
            completed_response(),
        )
        .await;
        review_command(&test, &server)
            .arg("hello")
            .assert()
            .success();
        let authorization = format!("Bearer {expected}");
        assert_eq!(
            response.single_request().header("authorization"),
            Some(authorization.clone())
        );
        assert!(saw_lease.load(Ordering::Relaxed));
        assert_eq!(std::fs::read(&root)?, root_auth);
        let requests = server.received_requests().await.expect("request logging");
        let policy = requests
            .iter()
            .rfind(|request| request.url.path() == POLICY)
            .expect("fetch selected workspace policy");
        assert_eq!(
            policy
                .headers
                .get("authorization")
                .and_then(|value| value.to_str().ok()),
            Some(authorization.as_str()),
            "{:?}",
            request_accounts(&requests),
        );
    }
    Ok(())
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn exec_retries_with_the_replacement_accounts_policy() -> anyhow::Result<()> {
    let usage_error = json!({"type": "usage_limit_reached", "resets_at": 4_102_444_800_i64});
    let answer = "The replacement completed the turn.";
    for mut rejections in [
        vec![ResponseTemplate::new(429).set_body_json(json!({"error": usage_error}))],
        vec![responses::sse_response(responses::sse(vec![json!({
            "type": "response.failed",
            "response": {"id": "rejected", "error": usage_error},
        })]))],
        vec![ResponseTemplate::new(401), ResponseTemplate::new(401)],
    ] {
        let (test, server) = failover_accounts().await?;
        let rejected_requests = rejections.len();
        Mock::given(method("POST"))
            .and(path("/oauth/token"))
            .respond_with(ResponseTemplate::new(401).set_body_json(json!({
                "error": {"code": "invalid_refresh_token"},
            })))
            .mount(&server)
            .await;
        rejections.push(responses::sse_response(responses::sse(vec![
            responses::ev_assistant_message("answer", answer),
            responses::ev_completed("retried"),
        ])));
        let responses_mock = responses::mount_response_sequence(&server, rejections).await;
        let output = review_command(&test, &server)
            .env(
                REFRESH_TOKEN_URL_OVERRIDE_ENV_VAR,
                format!("{}/oauth/token", server.uri()),
            )
            .arg("hello")
            .output()?;
        assert!(output.status.success(), "{output:?}");
        let answers = String::from_utf8(output.stdout)?
            .lines()
            .map(serde_json::from_str::<serde_json::Value>)
            .collect::<Result<Vec<_>, _>>()?
            .into_iter()
            .filter_map(|event| {
                (event["type"] == "item.completed" && event["item"]["type"] == "agent_message")
                    .then(|| event["item"]["text"].clone())
            })
            .collect::<Vec<_>>();
        assert_eq!(answers, vec![json!(answer)]);

        let requests = responses_mock.requests();
        let mut expected_auth = vec![Some("Bearer included".to_string()); rejected_requests];
        expected_auth.push(Some("Bearer credits".to_string()));
        assert_eq!(
            requests
                .iter()
                .map(|request| request.header("authorization"))
                .collect::<Vec<_>>(),
            expected_auth,
        );
        let requests = server.received_requests().await.expect("request logging");
        let accounts = request_accounts(&requests);
        let initial_inference = accounts
            .iter()
            .position(|(path, _)| path.ends_with("/responses"))
            .expect("initial request");
        let retry = accounts
            .iter()
            .position(|(path, auth)| {
                path.ends_with("/responses") && *auth == Some("Bearer credits")
            })
            .expect("retry with the replacement account");
        assert!(
            accounts[initial_inference..retry].contains(&(POLICY, Some("Bearer credits"))),
            "{accounts:?}"
        );
    }
    Ok(())
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn exec_blocks_failover_if_the_replacement_accounts_policy_denies_or_fails()
-> anyhow::Result<()> {
    for (policy, error) in [
        (
            "[application.network]\nenabled = true",
            "destination denied by application network policy",
        ),
        (
            "[application.network",
            "application network policy is unavailable",
        ),
        ("model_provider = 'ollama'", "your organization requires"),
        (
            "[model_providers.openai]\nmodel_catalog_url = 'https://chatgpt.com/backend-api/codex/other-models'",
            "model provider settings no longer match",
        ),
    ] {
        let (test, server) = failover_accounts().await?;
        Mock::given(method("GET"))
            .and(path(POLICY))
            .and(header("authorization", "Bearer credits"))
            .respond_with(ResponseTemplate::new(200).set_body_json(json!({
                "requirements_toml": {"enterprise_managed": [{
                    "id": "workspace-network", "name": "Workspace network", "contents": policy,
                }]}
            })))
            .with_priority(1)
            .mount(&server)
            .await;
        responses::mount_response_once(
            &server,
            ResponseTemplate::new(429).set_body_json(json!({
                "error": {"type": "usage_limit_reached", "resets_at": 4_102_444_800_i64},
            })),
        )
        .await;

        let output = review_command(&test, &server).arg("hello").output()?;
        assert!(!output.status.success(), "{output:?}");
        assert!(
            String::from_utf8_lossy(&output.stdout).contains(error),
            "policy fixture {policy:?} expected {error:?}: {output:?}"
        );
        let requests = server.received_requests().await.expect("request logging");
        assert_eq!(
            requests
                .iter()
                .filter(|request| request.method.as_str() == "POST"
                    && request.url.path().ends_with("/responses"))
                .count(),
            1
        );
        assert!(request_accounts(&requests).contains(&(POLICY, Some("Bearer credits"))));
    }
    Ok(())
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn exec_enforces_selected_workspace_network_policy() -> anyhow::Result<()> {
    let (test, server, _store) = imported_accounts(Some(2), /*credits_available*/ true).await?;
    Mock::given(method("GET"))
        .and(path(POLICY))
        .and(header("authorization", "Bearer included"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "requirements_toml": {"enterprise_managed": [{
                "id": "workspace-network", "name": "Workspace network",
                "contents": "[application.network]\nenabled = true",
            }]}
        })))
        .with_priority(1)
        .mount(&server)
        .await;
    let response = responses::mount_sse_once(&server, completed_response()).await;
    let output = review_command(&test, &server).arg("hello").output()?;
    assert!(
        !output.status.success(),
        "{:?}\n{}",
        request_accounts(&server.received_requests().await.expect("request logging")),
        String::from_utf8_lossy(&output.stderr),
    );
    assert!(response.requests().is_empty());
    let requests = server.received_requests().await.expect("request logging");
    assert!(request_accounts(&requests).contains(&(POLICY, Some("Bearer included"))));
    Ok(())
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn exec_worktree_rechecks_source_policy_for_the_selected_account() -> anyhow::Result<()> {
    let (test, server, _store) = imported_accounts(Some(2), /*credits_available*/ true).await?;
    let source = test.cwd_path().canonicalize()?;
    git(&source, &["init", "--quiet"])?;
    git(
        &source,
        &[
            "commit",
            "--quiet",
            "--no-gpg-sign",
            "--allow-empty",
            "-m",
            "initial",
        ],
    )?;
    let trust_key = codex_config::loader::project_trust_key(&source);
    Mock::given(method("GET"))
        .and(path(POLICY))
        .and(header("authorization", "Bearer included"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "config_toml": {"enterprise_managed": [{
                "id": "source-trust", "name": "Source trust",
                "contents": format!("[projects.{}]\ntrust_level='untrusted'", serde_json::to_string(&trust_key)?),
            }]}
        })))
        .with_priority(1)
        .mount(&server)
        .await;
    let response = responses::mount_sse_once(&server, completed_response()).await;
    exec_command(&test, &server)
        .args(["--worktree", "-c", "features.worktrees=true", "hello"])
        .assert()
        .failure()
        .stderr(predicates::str::contains(
            "explicitly untrusted; unused checkout",
        ));
    assert!(response.requests().is_empty());
    Ok(())
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn exec_preserves_fallback_account_metadata_when_usage_is_unusable() -> anyhow::Result<()> {
    let (test, server, store) = imported_accounts(
        /*included_used*/ None, /*credits_available*/ false,
    )
    .await?;
    let profiles = store.list()?;
    let response = responses::mount_sse_once(&server, completed_response()).await;
    review_command(&test, &server)
        .arg("hello")
        .assert()
        .success();
    assert_eq!(response.requests().len(), 1);
    assert_eq!(store.list()?, profiles);
    let requests = server.received_requests().await.expect("request logging");
    let accounts = request_accounts(&requests);
    assert_eq!(
        accounts.iter().rfind(|(path, _)| *path == POLICY),
        Some(&(POLICY, Some("Bearer current"))),
        "{accounts:?}",
    );
    Ok(())
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn exec_skips_usage_for_an_account_excluded_from_automation() -> anyhow::Result<()> {
    let (test, server, store) = imported_accounts(Some(2), /*credits_available*/ true).await?;
    let opted_out = store
        .list()?
        .into_iter()
        .find(|profile| profile.label == "included")
        .expect("included quota profile");
    assert!(store.set_automation_enabled(&opted_out.id, /*automation_enabled*/ false)?);

    let response = responses::mount_sse_once(&server, completed_response()).await;
    review_command(&test, &server)
        .arg("hello")
        .assert()
        .success();

    let requests = server.received_requests().await.expect("request logging");
    assert!(!request_accounts(&requests).contains(&(USAGE, Some("Bearer included"))));
    assert_eq!(
        response.single_request().header("authorization"),
        Some("Bearer credits".to_string())
    );
    Ok(())
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn exec_skips_imported_quota_for_opt_out_and_explicit_credentials() -> anyhow::Result<()> {
    for expected in ["current", "env-key", "provider-bearer"] {
        let (test, server, _store) = imported_accounts(Some(2), /*credits_available*/ true).await?;
        let response = responses::mount_sse_once(&server, completed_response()).await;
        let mut cmd = exec_command(&test, &server);
        match expected {
            "current" => {
                std::fs::write(
                    test.home_path().join("config.toml"),
                    "automatic_account_selection = 'disabled'",
                )?;
            }
            "env-key" => {
                std::fs::write(
                    test.home_path().join("config.toml"),
                    "automatic_account_selection = 'daybreak'",
                )?;
                cmd.env("CODEX_API_KEY", expected);
            }
            _ => {
                cmd.args(["-c", "model_provider='custom'"])
                    .args(["-c", "model_providers.custom.name='Custom'"])
                    .args(["-c", "model_providers.custom.wire_api='responses'"])
                    .args(["-c", "model_providers.custom.requires_openai_auth=true"])
                    .args([
                        "-c",
                        "model_providers.custom.experimental_bearer_token='provider-bearer'",
                    ])
                    .arg("-c")
                    .arg(format!(
                        "model_providers.custom.base_url='{}/v1'",
                        server.uri()
                    ));
            }
        }
        cmd.arg("hello").assert().success();
        assert_eq!(
            response.single_request().header("authorization"),
            Some(format!("Bearer {expected}"))
        );
        let requests = server.received_requests().await.expect("request logging");
        assert!(requests.iter().all(|request| request.url.path() != USAGE));
    }
    Ok(())
}
