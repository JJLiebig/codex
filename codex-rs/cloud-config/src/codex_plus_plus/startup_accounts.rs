//! Prepare and rank the imported ChatGPT accounts available at startup.

use std::cmp::Reverse;
use std::collections::HashSet;
use std::io;

use codex_config::types::AuthCredentialsStoreMode;
use codex_config::types::AutomaticAccountSelection;
use codex_login::AccountCandidate;
use codex_login::AccountStore;
use codex_login::AuthConfig;
use codex_login::AuthDotJson;
use codex_login::CodexAuth;
use codex_login::load_auth_dot_json;
use codex_protocol::auth::AuthMode;
use codex_protocol::config_types::ForcedLoginMethod;

use super::account_usage;
use super::account_usage::AccountUsage;
use super::stop_cloud_config_refresh_before_account_picker;

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum StartupAccountMode {
    Configured,
    ExplicitAutomatic,
    Headless,
}

pub struct StartupAccount {
    pub candidate: AccountCandidate,
    pub usage: Option<AccountUsage>,
    pub in_use: bool,
    pub is_current: bool,
}

#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
enum UsagePriority {
    Exhausted,
    Credits,
    Included,
}

impl StartupAccount {
    fn usage_priority(&self) -> Option<UsagePriority> {
        let usage = self.usage?;
        let has_window =
            usage.five_hour_remaining_percent.is_some() || usage.weekly_remaining_percent.is_some();
        if has_window
            && !self.candidate.blocked
            && !usage.five_hour_exhausted
            && !usage.weekly_exhausted
            && !usage.included_usage_denied
        {
            Some(UsagePriority::Included)
        } else if usage.credits_usable {
            Some(UsagePriority::Credits)
        } else {
            has_window.then_some(UsagePriority::Exhausted)
        }
    }

    pub fn has_usable_capacity(&self) -> bool {
        matches!(
            self.usage_priority(),
            Some(UsagePriority::Included | UsagePriority::Credits)
        )
    }
}

/// Loads usage and reconciles cooldowns for ranking. Interactive startup also
/// persists usage and sign-in metadata.
pub async fn load_startup_accounts(
    config: &AuthConfig,
    mode: StartupAccountMode,
) -> io::Result<Vec<StartupAccount>> {
    if !config.is_login_method_allowed(ForcedLoginMethod::Chatgpt) {
        return Ok(Vec::new());
    }
    let root_auth = match load_auth_dot_json(
        &config.codex_home,
        config.auth_credentials_store_mode,
        config.keyring_backend_kind,
    ) {
        Ok(auth) => auth,
        Err(err) => {
            tracing::warn!(%err, "Skipping startup account selection because root auth could not be read");
            return Ok(Vec::new());
        }
    };
    let automatic = mode == StartupAccountMode::ExplicitAutomatic
        || config.automatic_account_selection != AutomaticAccountSelection::Disabled;
    if let Some(auth) = &root_auth
        && !root_auth_allows_selection(auth, automatic)
    {
        return Ok(Vec::new());
    }
    let root_auth_is_marker = root_auth
        .and_then(|auth| auth.tokens)
        .is_some_and(|tokens| tokens.refresh_token.is_empty());
    let store = AccountStore::new(config.codex_home.clone());
    let current_account_id = store
        .current_root_account_id(
            config.auth_credentials_store_mode,
            config.keyring_backend_kind,
        )
        .ok()
        .flatten();
    let keep_current_login_required = !automatic && root_auth_is_marker;
    let mut selectable_accounts = store.enabled_file_accounts()?;
    if keep_current_login_required
        && let Some(current_account_id) = current_account_id.as_ref()
        && let Some(current_account) = store
            .list()?
            .into_iter()
            .find(|account| account.login_required && &account.id == current_account_id)
    {
        let auth_path = config.codex_home.join(current_account.auth.path);
        if let Some(account_home) = auth_path.parent().filter(|_| auth_path.is_file()) {
            selectable_accounts.push((current_account.id, account_home.to_path_buf()));
        }
    }
    if mode == StartupAccountMode::Headless && !selectable_accounts.is_empty() {
        let automated_ids: HashSet<_> = store
            .list()?
            .into_iter()
            .filter(|account| account.automation_enabled)
            .map(|account| account.id)
            .collect();
        selectable_accounts.retain(|(account_id, _)| automated_ids.contains(account_id));
    }
    if let Some(workspaces) = config.effective_chatgpt_workspaces() {
        let mut allowed = Vec::with_capacity(selectable_accounts.len());
        for (account_id, account_home) in selectable_accounts {
            let auth = CodexAuth::from_auth_storage(
                &account_home,
                AuthCredentialsStoreMode::File,
                Some(&workspaces),
                config.chatgpt_base_url.as_deref(),
                config.keyring_backend_kind,
                &config.auth_route_config,
            )
            .await
            .ok()
            .flatten();
            if auth.as_ref().is_some_and(CodexAuth::is_chatgpt_auth) {
                allowed.push((account_id, account_home));
            }
        }
        selectable_accounts = allowed;
    }
    if selectable_accounts.is_empty() {
        return Ok(Vec::new());
    }

    let (usage, login_required) = if mode == StartupAccountMode::Headless {
        let loaded = account_usage::probe(config, &selectable_accounts).await;
        (loaded.usage, HashSet::new())
    } else {
        let account_usage::AccountUsageLoad {
            usage,
            login_required,
        } = account_usage::load(config, &selectable_accounts, &store).await;
        let update_store = store.clone();
        let login_required = tokio::task::spawn_blocking(move || {
            let mut recorded = HashSet::new();
            for (account_id, attempted_auth) in login_required {
                if update_store
                    .record_login_required_if_auth_matches(&account_id, &attempted_auth)?
                {
                    recorded.insert(account_id);
                }
            }
            Ok::<_, io::Error>(recorded)
        })
        .await??;
        (usage, login_required)
    };
    let selectable_ids: HashSet<_> = selectable_accounts.into_iter().map(|(id, _)| id).collect();
    let mut candidates: Vec<_> = store
        .candidates()?
        .into_iter()
        .filter(|candidate| {
            candidate.enabled
                && selectable_ids.contains(&candidate.id)
                && (!login_required.contains(&candidate.id)
                    || (keep_current_login_required
                        && current_account_id.as_ref() == Some(&candidate.id)))
        })
        .collect();
    sort_candidates_alphabetically(&mut candidates);
    if mode != StartupAccountMode::Headless && !candidates.is_empty() {
        stop_cloud_config_refresh_before_account_picker().await;
    }
    Ok(candidates
        .into_iter()
        .map(|mut candidate| {
            let usage = usage.get(&candidate.id).copied();
            if mode == StartupAccountMode::Headless
                && let Some(resets_at) = usage.and_then(account_usage::cooldown_reset_at)
            {
                candidate.blocked = resets_at > chrono::Utc::now().timestamp();
                candidate.usage_limit_resets_at = Some(resets_at);
            }
            StartupAccount {
                usage,
                in_use: store.account_in_use(&candidate.id).unwrap_or(false),
                is_current: current_account_id.as_ref() == Some(&candidate.id),
                candidate,
            }
        })
        .collect())
}

pub fn sort_candidates_alphabetically(candidates: &mut [AccountCandidate]) {
    candidates.sort_by(|a, b| {
        a.display_label
            .to_lowercase()
            .cmp(&b.display_label.to_lowercase())
            .then_with(|| a.id.as_str().cmp(b.id.as_str()))
    });
}

pub fn recommended_automatic_index(accounts: &[StartupAccount]) -> Option<usize> {
    accounts
        .iter()
        .enumerate()
        .filter(|(_, account)| account.candidate.automation_enabled)
        .filter_map(|(index, account)| {
            let priority = account.usage_priority()?;
            let usage = account.usage?;
            let remaining = [
                usage.five_hour_remaining_percent,
                usage.weekly_remaining_percent,
            ]
            .into_iter()
            .flatten()
            .min();
            Some((
                priority,
                !account.in_use,
                remaining.is_some(),
                !account.is_current,
                remaining.unwrap_or_default(),
                Reverse(index),
            ))
        })
        .max()
        .map(|(_, _, _, _, _, Reverse(index))| index)
}

fn root_auth_allows_selection(auth: &AuthDotJson, automatic: bool) -> bool {
    match auth.auth_mode {
        Some(AuthMode::Chatgpt | AuthMode::ChatgptAuthTokens) => {
            automatic
                || auth
                    .tokens
                    .as_ref()
                    .is_some_and(|tokens| tokens.refresh_token.is_empty())
        }
        Some(
            AuthMode::ApiKey
            | AuthMode::Headers
            | AuthMode::AgentIdentity
            | AuthMode::PersonalAccessToken
            | AuthMode::BedrockApiKey
            | AuthMode::BedrockAccessKeys,
        ) => false,
        None => {
            auth.openai_api_key.is_none()
                && auth.personal_access_token.is_none()
                && auth.bedrock_api_key.is_none()
                && auth.bedrock_access_keys.is_none()
                && auth.agent_identity.is_none()
                && (automatic
                    || auth
                        .tokens
                        .as_ref()
                        .is_none_or(|tokens| tokens.refresh_token.is_empty()))
        }
    }
}

#[cfg(test)]
#[path = "startup_accounts_tests.rs"]
mod tests;
