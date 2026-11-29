//! Keep the selected imported account aligned with embedded app-server policy.

use std::io;

use codex_app_server_protocol::ConfigWarningNotification;
use codex_login::AuthManager;

pub(super) async fn activate_initial_account(
    auth_manager: &AuthManager,
    selected_account_id: Option<&str>,
) -> Option<ConfigWarningNotification> {
    let selected_account_id = selected_account_id?;
    let activation_result = match auth_manager.account_candidates() {
        Ok(candidates) => match candidates
            .into_iter()
            .find(|candidate| candidate.id.as_str() == selected_account_id)
        {
            Some(candidate) => auth_manager.activate_imported_account(&candidate.id).await,
            None => Err(io::Error::new(
                io::ErrorKind::NotFound,
                format!("selected account {selected_account_id} is unavailable"),
            )),
        },
        Err(err) => Err(err),
    };
    let err = activation_result.err()?;
    tracing::warn!(account_id = %selected_account_id, error = %err, "failed to activate selected account");
    Some(ConfigWarningNotification {
        summary: "Selected account is unavailable; using automatic account selection.".to_string(),
        details: Some(err.to_string()),
        range: None,
        path: None,
    })
}
