//! Checks saved-directory fallback and the user-facing retained-checkout notice.
use super::*;
use clap::Parser;
use pretty_assertions::assert_eq;
use wiremock::Mock;
use wiremock::ResponseTemplate;
use wiremock::matchers::header;
use wiremock::matchers::method;
use wiremock::matchers::path;

#[test]
fn recovery_message_names_checkout_and_safe_manual_action() {
    let recovery = StartupRecovery {
        root: PathBuf::from("checkout with spaces"),
        // This test inspects rendering without printing or changing terminal state on drop.
        finished: AtomicBool::new(true),
    };
    insta::assert_snapshot!(recovery.message(), @r#"
    Startup did not finish binding a thread to this worktree: "checkout with spaces"
    The checkout was kept. Inspect it and confirm no session is using it.
    To remove it, run `git worktree remove <checkout-path>` from the source repository,
    replacing <checkout-path> with the path above. Do not use --force.
    "#);
}

#[tokio::test]
async fn explicit_remote_worktree_rejection_is_snapshotted() -> anyhow::Result<()> {
    let cli = Cli::parse_from(["codex", "--worktree"]);
    let endpoint = RemoteAppServerEndpoint::UnixSocket {
        socket_path: AbsolutePathBuf::relative_to_current_dir("remote.sock")?,
    };
    let error = crate::startup_orchestration::run_main_inner(
        cli,
        Arg0DispatchPaths::default(),
        LoaderOverrides::default(),
        Some(endpoint),
        std::future::ready(Ok(crate::motion::MotionMode::Animated)),
    )
    .await
    .expect_err("managed worktrees require a local session");
    insta::assert_snapshot!(error.to_string(), @"`--worktree` is only supported for local sessions");
    Ok(())
}

#[tokio::test]
async fn latest_directory_uses_turn_context_and_preserves_fallback() -> anyhow::Result<()> {
    let dir = tempfile::tempdir()?;
    let fallback = dir.path().join("old");
    let latest = dir.path().join("latest");
    let path = dir.path().join("rollout.jsonl");
    let turn = serde_json::json!({
        "timestamp": "2026-09-04T00:00:00Z", "type": "turn_context", "payload": {
            "cwd": latest, "approval_policy": "never", "sandbox_policy": {"type":"read-only"},
            "model": "test-model", "summary": "auto"
        }
    });
    std::fs::write(&path, format!("{turn}\n"))?;
    assert_eq!(
        latest_thread_cwd(Some(path.clone()), fallback.clone()).await,
        latest
    );
    std::fs::write(&path, "")?;
    assert_eq!(
        latest_thread_cwd(Some(path), fallback.clone()).await,
        fallback
    );
    assert_eq!(
        latest_thread_cwd(/*path*/ None, fallback.clone()).await,
        fallback
    );
    Ok(())
}

#[tokio::test]
async fn refreshed_picker_account_bundle_rechecks_source_during_config_reload() -> anyhow::Result<()>
{
    let dir = tempfile::tempdir()?;
    let source = dir.path().join("source");
    let nested = source.join(".codex");
    let destination = dir.path().join("checkout");
    for path in [&nested, &destination] {
        std::fs::create_dir_all(path)?;
    }
    #[cfg(unix)]
    let source_cwd = {
        let alias = dir.path().join("alias");
        std::os::unix::fs::symlink(&nested, &alias)?;
        alias
    };
    #[cfg(not(unix))]
    let source_cwd = nested.clone();
    std::fs::create_dir(source.join(".git"))?;
    std::fs::write(source.join(".git/HEAD"), "ref: refs/heads/main\n")?;
    let mut loader_overrides = LoaderOverrides::without_managed_config_for_tests();
    loader_overrides.ignore_user_config = true;
    let manager = codex_worktree::WorktreeManager::new(codex_worktree::WorktreeSettings::for_cli(
        dir.path(),
        /*desktop*/ None,
    )?);
    let checkout = codex_worktree::ManagedWorktree {
        root: destination.clone(),
        cwd: destination.clone(),
        source_root: dunce::canonicalize(&source)?,
        source_cwd: dunce::canonicalize(&nested)?,
        head_sha: String::new(),
        branch: None,
    };
    let recovery = Arc::new(StartupRecovery {
        root: destination.clone(),
        finished: AtomicBool::new(true),
    });
    let worktree = ManagedTuiWorktree {
        manager,
        checkout,
        source_cwd: AbsolutePathBuf::from_absolute_path(&source_cwd)?,
        recovery,
    };
    let overrides = ConfigOverrides {
        cwd: Some(destination),
        ..Default::default()
    };
    crate::load_config_with_worktree_source_policy(
        Vec::new(),
        overrides.clone(),
        loader_overrides.clone(),
        CloudConfigBundleLoader::default(),
        /*strict_config*/ false,
        /*fallback_cwd*/ None,
        Some(&worktree),
    )
    .await?;
    worktree
        .check_source_policy(
            &[("default_permissions".into(), "server-only".into())],
            &AbsolutePathBuf::from_absolute_path(dir.path())?,
            &loader_overrides,
            &CloudConfigBundleLoader::default(),
            /*strict_config*/ false,
        )
        .await?;
    for denied in [&source_cwd, &worktree.checkout.source_root] {
        let refreshed =
            codex_config::test_support::CloudConfigBundleFixture::loader_with_enterprise_config(
                format!(
                    "[projects.{}]\ntrust_level = \"untrusted\"\n",
                    serde_json::to_string(denied)?
                ),
            );
        let err = crate::load_config_with_worktree_source_policy(
            Vec::new(),
            overrides.clone(),
            loader_overrides.clone(),
            refreshed,
            /*strict_config*/ false,
            /*fallback_cwd*/ None,
            Some(&worktree),
        )
        .await
        .expect_err("refreshed source distrust must reject");
        assert!(err.to_string().contains("explicitly untrusted source"));
    }
    let server = core_test_support::responses::start_mock_server().await;
    let store = codex_login::AccountStore::new(dir.path().to_path_buf());
    let import = |label: &str| -> anyhow::Result<codex_login::AccountProfile> {
        let id_token = concat!(
            "eyJhbGciOiJub25lIiwidHlwIjoiSldUIn0.",
            "eyJodHRwczovL2FwaS5vcGVuYWkuY29tL2F1dGgiOnsiY2hhdGdwdF9wbGFuX3R5cGUiOiJlbnRlcnByaXNlIiwiY2hhdGdwdF9hY2NvdW50X2lkIjoid29ya3NwYWNlIn19.",
            "c2lnbmF0dXJl",
        );
        std::fs::write(
            dir.path().join("auth.json"),
            serde_json::to_vec(&serde_json::json!({
                "auth_mode": "chatgpt",
                "tokens": {"id_token": id_token, "access_token": label,
                           "refresh_token": "synthetic", "account_id": label},
                "last_refresh": "2099-01-01T00:00:00Z",
            }))?,
        )?;
        Ok(store.import_current(
            Some(label.to_string()),
            codex_login::AuthCredentialsStoreMode::File,
            codex_login::AuthKeyringBackendKind::default(),
        )?)
    };
    let picked = import("picked")?;
    import("root")?;
    Mock::given(method("GET"))
        .and(path("/backend-api/wham/config/bundle"))
        .and(header("authorization", "Bearer picked"))
        .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
            "config_toml": {"enterprise_managed": [{
                "id": "source-policy", "name": "Source policy",
                "contents": format!(
                    "[projects.{}]\ntrust_level = \"untrusted\"\n",
                    serde_json::to_string(&codex_config::loader::project_trust_key(&nested))?
                ),
            }]},
        })))
        .mount(&server)
        .await;
    let codex_home = AbsolutePathBuf::from_absolute_path(dir.path())?;
    let cli_overrides = vec![
        ("cli_auth_credentials_store".to_string(), "file".into()),
        (
            "chatgpt_base_url".to_string(),
            format!("{}/backend-api", server.uri()).into(),
        ),
    ];
    let bootstrap = load_config_toml_with_layer_stack(
        &codex_home,
        /*cwd*/ None,
        cli_overrides,
        codex_config::ConfigLoadOptions {
            loader_overrides: loader_overrides.clone(),
            strict_config: false,
            cloud_config_bundle: CloudConfigBundleLoader::default(),
        },
    )
    .await?;
    let policy = codex_app_server_client::EmbeddedNetworkPolicy::load(&loader_overrides).await;
    let refreshed = cloud_config_bundle_for_app_server_target(
        &AppServerTarget::Embedded,
        &bootstrap,
        &codex_home,
        &policy,
        /*resolution*/ None,
        Some(&picked.id),
    )
    .await?;
    let err = crate::load_config_with_worktree_source_policy(
        Vec::new(),
        overrides,
        loader_overrides,
        refreshed,
        /*strict_config*/ false,
        /*fallback_cwd*/ None,
        Some(&worktree),
    )
    .await
    .expect_err("refreshed source distrust must reject");
    assert!(err.to_string().contains("explicitly untrusted source"));
    Ok(())
}
