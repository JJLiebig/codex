//! Keep the selected imported account aligned with embedded app-server policy.

use std::io;

use codex_app_server_protocol::ConfigWarningNotification;
use codex_core::config::Config;
use codex_login::AccountId;
use codex_login::AccountStore;

pub(super) fn resolve_initial_account(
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
