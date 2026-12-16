//! Keep the selected imported account aligned with embedded app-server policy.

use std::future::Future;
use std::io;
use std::sync::Arc;

use crate::config_manager::ConfigManager;
use codex_app_server_protocol::ConfigWarningNotification;
use codex_core::config::Config;
use codex_login::AccountId;
use codex_login::AccountStore;
use codex_login::AuthConfig;
use codex_login::AuthManager;

pub(super) async fn load_startup_policy(
    config_manager: &ConfigManager,
    config: &Config,
    selected_account_id: Option<&str>,
    load_default_policy: impl Future<Output = io::Result<Config>>,
) -> io::Result<(Config, Option<AccountId>, Option<ConfigWarningNotification>)> {
    let (account, warning) = resolve_initial_account(config, selected_account_id);
    if warning.is_some() {
        config_manager.clear_chatgpt_config_loader();
    }
    let policy = if account.is_some() {
        // Keep the policy loader supplied by the caller, including requirements
        // that may rule out the selected account during activation.
        let policy = config_manager
            .load_latest_config(Some(config.cwd.to_path_buf()))
            .await?;
        config_manager
            .remember_device_discovery_url(&config.cwd)
            .await?;
        policy
    } else {
        load_default_policy.await?
    };
    Ok((policy, account, warning))
}

pub(super) async fn serving_auth_manager(
    policy_auth_manager: &Arc<AuthManager>,
    auth_config: AuthConfig,
    account: Option<&AccountId>,
    enable_codex_api_key_env: bool,
) -> io::Result<Arc<AuthManager>> {
    if let Some(account_id) = account {
        policy_auth_manager
            .activate_imported_account(account_id)
            .await?;
    } else if enable_codex_api_key_env {
        return AuthManager::shared_from_auth_config(
            auth_config,
            /*enable_codex_api_key_env*/ true,
        )
        .await
        .map_err(io::Error::other);
    }
    Ok(Arc::clone(policy_auth_manager))
}

fn resolve_initial_account(
    config: &Config,
    selected_account_id: Option<&str>,
) -> (Option<AccountId>, Option<ConfigWarningNotification>) {
    let Some(selected_account_id) = selected_account_id else {
        return (None, None);
    };
    let accounts = AccountStore::new(config.codex_home.to_path_buf());
    let candidate = accounts.list().and_then(|profiles| {
        profiles
            .into_iter()
            .find(|profile| profile.enabled && profile.id.as_str() == selected_account_id)
            .ok_or_else(|| {
                io::Error::new(io::ErrorKind::NotFound, "selected account is unavailable")
            })
    });
    let err = match candidate {
        Ok(profile) => return (Some(profile.id), None),
        Err(err) => err,
    };
    tracing::warn!(account_id = %selected_account_id, error = %err, "failed to activate selected account");
    (
        None,
        Some(ConfigWarningNotification {
            summary: "Selected account is unavailable; using automatic account selection."
                .to_string(),
            details: Some(err.to_string()),
            range: None,
            path: None,
        }),
    )
}
