//! Codex quota probing for imported ChatGPT accounts.

use anyhow::Context;
use anyhow::Result;
use anyhow::anyhow;
use codex_backend_client::Client as BackendClient;
use codex_backend_client::RateLimitsWithResetCredits;
use codex_backend_client::RequestError;
use codex_login::AccountId;
use codex_login::AccountStore;
use codex_login::AuthConfig;
use codex_login::AuthCredentialsStoreMode;
use codex_login::AuthDotJson;
use codex_login::CodexAuth;
use codex_login::refresh_auth_from_storage;
use codex_model_provider::ChatgptBaseUrl;
use codex_protocol::auth::RefreshTokenFailedError;
use codex_protocol::auth::RefreshTokenFailedReason;
use codex_protocol::protocol::RateLimitReachedType;
use codex_protocol::protocol::RateLimitSnapshot;
use std::collections::HashMap;
use std::path::PathBuf;
use std::time::Duration;
use tokio::task::JoinSet;

const FETCH_TIMEOUT: Duration = Duration::from_secs(5);
const MINUTES_PER_WEEK: i64 = 7 * 24 * 60;

#[path = "account_usage_cooldown.rs"]
mod cooldown;

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct AccountUsage {
    pub plan_type: Option<codex_protocol::account::PlanType>,
    pub available_resets: Option<i64>,
    pub credits_usable: bool,
    pub included_usage_denied: bool,
    pub primary_window_minutes: Option<i64>,
    pub five_hour_reset_at: Option<i64>,
    pub five_hour_remaining_percent: Option<u8>,
    pub five_hour_exhausted: bool,
    pub weekly_window_minutes: Option<i64>,
    pub weekly_reset_at: Option<i64>,
    pub weekly_unused: Option<bool>,
    pub weekly_remaining_percent: Option<u8>,
    pub weekly_exhausted: bool,
}

impl AccountUsage {
    fn exhausted_until(self) -> Option<i64> {
        [
            self.five_hour_reset_at.filter(|_| self.five_hour_exhausted),
            self.weekly_reset_at.filter(|_| self.weekly_exhausted),
        ]
        .into_iter()
        .flatten()
        .max()
    }
}

#[derive(Default)]
pub struct AccountUsageLoad {
    pub usage: HashMap<AccountId, AccountUsage>,
    pub login_required: HashMap<AccountId, AuthDotJson>,
}

struct AccountUsageFetchError {
    error: anyhow::Error,
    attempted_auth: Option<AuthDotJson>,
}

impl AccountUsageFetchError {
    fn new(error: impl Into<anyhow::Error>) -> Self {
        Self {
            error: error.into(),
            attempted_auth: None,
        }
    }
}

pub async fn load(
    auth_config: &AuthConfig,
    accounts: &[(AccountId, PathBuf)],
    store: &AccountStore,
) -> AccountUsageLoad {
    let loaded = probe(auth_config, accounts).await;
    for (account_id, usage) in &loaded.usage {
        if let Some(resets_at) = cooldown::reset_at(*usage)
            && let Err(err) = store.record_usage_limit_resets_at(account_id, resets_at)
        {
            tracing::warn!(%account_id, %err, "failed to persist imported account usage limit reset");
        }
    }
    loaded
}

pub(super) use cooldown::reset_at as cooldown_reset_at;

pub(super) async fn probe(
    auth_config: &AuthConfig,
    accounts: &[(AccountId, PathBuf)],
) -> AccountUsageLoad {
    let mut tasks = JoinSet::new();
    for (account_id, account_home) in accounts {
        let account_id = account_id.clone();
        let account_home = account_home.clone();
        let auth_config = auth_config.clone();
        tasks.spawn(async move {
            let result = tokio::time::timeout(FETCH_TIMEOUT, fetch(account_home, &auth_config))
                .await
                .map_err(|_| AccountUsageFetchError::new(anyhow!("rate-limit request timed out")))
                .and_then(std::convert::identity);
            (account_id, result)
        });
    }

    let mut loaded = AccountUsageLoad::default();
    while let Some(result) = tasks.join_next().await {
        match result {
            Ok((account_id, Ok(account_usage))) => {
                loaded.usage.insert(account_id, account_usage);
            }
            Ok((account_id, Err(err))) => {
                if login_required(&err.error)
                    && let Some(attempted_auth) = err.attempted_auth
                {
                    loaded
                        .login_required
                        .insert(account_id.clone(), attempted_auth);
                }
                tracing::warn!(%account_id, %err.error, "failed to load imported account usage");
            }
            Err(err) => tracing::warn!(%err, "imported account usage task failed"),
        }
    }
    loaded
}

/// Reads usage without writing account metadata. Credential refresh remains enabled.
pub async fn fetch_read_only(
    account_home: PathBuf,
    auth_config: &AuthConfig,
) -> Result<AccountUsage> {
    fetch(account_home, auth_config)
        .await
        .map_err(|err| err.error)
}

async fn fetch(
    account_home: PathBuf,
    auth_config: &AuthConfig,
) -> std::result::Result<AccountUsage, AccountUsageFetchError> {
    fetch_using(account_home, auth_config, |url, auth| {
        BackendClient::from_auth(
            url,
            auth,
            auth_config.auth_route_config.http_client_factory().clone(),
        )
    })
    .await
}

async fn fetch_using(
    account_home: PathBuf,
    auth_config: &AuthConfig,
    client: impl Fn(&str, &CodexAuth) -> BackendClient,
) -> std::result::Result<AccountUsage, AccountUsageFetchError> {
    if !auth_config
        .is_login_method_allowed(codex_protocol::config_types::ForcedLoginMethod::Chatgpt)
    {
        return Err(AccountUsageFetchError::new(std::io::Error::new(
            std::io::ErrorKind::PermissionDenied,
            "managed authentication policy does not permit ChatGPT accounts",
        )));
    }
    let effective_chatgpt_workspaces = auth_config.effective_chatgpt_workspaces();
    let auth_route_config = &auth_config.auth_route_config;
    let chatgpt_base_url = auth_config.chatgpt_base_url.as_deref();
    let endpoint = chatgpt_base_url
        .map(ChatgptBaseUrl::from)
        .unwrap_or_default();
    let request = |auth: &CodexAuth| fetch_usage(client(endpoint.resolve(auth), auth));
    let auth = CodexAuth::from_auth_storage(
        &account_home,
        AuthCredentialsStoreMode::File,
        effective_chatgpt_workspaces.as_deref(),
        chatgpt_base_url,
        auth_config.keyring_backend_kind,
        auth_route_config,
    )
    .await
    .map_err(AccountUsageFetchError::new)?
    .context("imported account is not authenticated")
    .map_err(AccountUsageFetchError::new)?;

    match request(&auth).await {
        Err(err) if is_unauthorized(&err) => {
            let auth = match refresh_auth_from_storage(
                &account_home,
                AuthCredentialsStoreMode::File,
                effective_chatgpt_workspaces.as_deref(),
                chatgpt_base_url,
                auth_config.keyring_backend_kind,
                auth_route_config,
            )
            .await
            {
                Ok(auth) => auth,
                Err(err) => {
                    let attempted_auth = err.attempted_auth().cloned();
                    return Err(AccountUsageFetchError {
                        error: err.into(),
                        attempted_auth,
                    });
                }
            }
            .context("imported account is not authenticated")
            .map_err(AccountUsageFetchError::new)?;
            request(&auth).await.map_err(AccountUsageFetchError::new)
        }
        result => result.map_err(AccountUsageFetchError::new),
    }
}

async fn fetch_usage(client: BackendClient) -> Result<AccountUsage> {
    let response = tokio::time::timeout(FETCH_TIMEOUT, client.get_rate_limits_with_reset_credits())
        .await
        .context("rate-limit request timed out")??;
    Ok(account_usage(&response))
}

pub fn is_unauthorized(err: &anyhow::Error) -> bool {
    err.chain().any(|source| {
        source
            .downcast_ref::<RequestError>()
            .is_some_and(RequestError::is_unauthorized)
    })
}

pub fn login_required(err: &anyhow::Error) -> bool {
    err.chain().any(|source| {
        source
            .downcast_ref::<RefreshTokenFailedError>()
            .is_some_and(|error| {
                matches!(
                    error.reason,
                    RefreshTokenFailedReason::Expired
                        | RefreshTokenFailedReason::Exhausted
                        | RefreshTokenFailedReason::Revoked
                )
            })
    })
}

fn account_usage(response: &RateLimitsWithResetCredits) -> AccountUsage {
    let codex_snapshot = response
        .rate_limits
        .iter()
        .find(|snapshot| snapshot.limit_id.as_deref() == Some("codex"));
    let mut usage = codex_snapshot
        .or_else(|| response.rate_limits.first())
        .map(account_usage_from_snapshot)
        .unwrap_or_default();
    usage.included_usage_denied = response.ordinary_usage_allowed == Some(false);
    usage.credits_usable = codex_snapshot.is_some_and(|snapshot| {
        snapshot
            .credits
            .as_ref()
            .is_some_and(|credits| credits.has_credits || credits.unlimited)
            && snapshot.spend_control_reached != Some(true)
            && !matches!(
                snapshot.rate_limit_reached_type,
                Some(
                    RateLimitReachedType::WorkspaceOwnerCreditsDepleted
                        | RateLimitReachedType::WorkspaceMemberCreditsDepleted
                        | RateLimitReachedType::WorkspaceOwnerUsageLimitReached
                        | RateLimitReachedType::WorkspaceMemberUsageLimitReached
                )
            )
    });
    usage.available_resets = response
        .rate_limit_reset_credits
        .as_ref()
        .map(|credits| credits.available_count);
    usage
}

fn account_usage_from_snapshot(snapshot: &RateLimitSnapshot) -> AccountUsage {
    let remaining_percent =
        |used_percent: f64| (100.0 - used_percent).clamp(0.0, 100.0).round() as u8;
    let primary = snapshot.primary.as_ref();
    let secondary = snapshot.secondary.as_ref();
    let primary_is_weekly = secondary.is_none()
        && primary
            .and_then(|window| window.window_minutes)
            .is_some_and(|minutes| {
                (MINUTES_PER_WEEK * 95 / 100..=MINUTES_PER_WEEK * 105 / 100).contains(&minutes)
            });
    let (five_hour, weekly) = if primary_is_weekly {
        (None, primary)
    } else {
        (primary, secondary)
    };
    AccountUsage {
        plan_type: snapshot.plan_type,
        available_resets: None,
        credits_usable: false,
        included_usage_denied: false,
        primary_window_minutes: five_hour.and_then(|window| window.window_minutes),
        five_hour_reset_at: five_hour.and_then(|window| window.resets_at),
        five_hour_remaining_percent: five_hour.map(|window| remaining_percent(window.used_percent)),
        five_hour_exhausted: five_hour.is_some_and(|window| window.used_percent >= 100.0),
        weekly_window_minutes: weekly.and_then(|window| window.window_minutes),
        weekly_reset_at: weekly.and_then(|window| window.resets_at),
        weekly_unused: weekly.map(|window| window.used_percent == 0.0),
        weekly_remaining_percent: weekly.map(|window| remaining_percent(window.used_percent)),
        weekly_exhausted: weekly.is_some_and(|window| window.used_percent >= 100.0),
    }
}

#[cfg(test)]
#[path = "account_usage_tests.rs"]
mod tests;
