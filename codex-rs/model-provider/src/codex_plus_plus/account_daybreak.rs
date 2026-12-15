//! Discover Daybreak for the selected model without changing the active account.

use std::collections::HashMap;
use std::collections::HashSet;
use std::sync::Arc;
use std::time::Duration;

use codex_login::AccountId;
use codex_login::AccountStore;
use codex_login::AuthConfig;
use codex_login::AuthManager;
use codex_login::CodexAuth;
use codex_model_provider_info::ModelProviderInfo;
use codex_models_manager::ModelOrigin;
use codex_models_manager::manager::RefreshStrategy;
use codex_protocol::turn_input::CyberAccessProgram;
use tokio::task::JoinSet;

use crate::create_model_provider;
use crate::provider_uses_first_party_auth_path;

#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub enum DaybreakStatus {
    Blue,
    Red,
    Unavailable,
    #[default]
    Unknown,
}

impl DaybreakStatus {
    pub fn program(self) -> Option<CyberAccessProgram> {
        match self {
            Self::Blue => Some(CyberAccessProgram::DaybreakBlue),
            Self::Red => Some(CyberAccessProgram::DaybreakRed),
            Self::Unavailable | Self::Unknown => None,
        }
    }
}

/// Query only the requested imported logins. A missing result means unknown.
/// Bound the whole parallel lookup so an offline account cannot hold up the picker.
pub async fn accounts_daybreak<'a>(
    config: &AuthConfig,
    account_ids: impl IntoIterator<Item = &'a AccountId>,
    provider: &ModelProviderInfo,
    model: Option<&str>,
) -> HashMap<AccountId, DaybreakStatus> {
    let mut statuses = HashMap::new();
    if !provider_uses_first_party_auth_path(provider) || provider.gateway_oauth.is_some() {
        return statuses;
    }
    // An inference endpoint override is not permission to send every imported login there.
    let endpoint = provider
        .model_catalog_url
        .as_deref()
        .map(String::as_str)
        .or(provider.base_url.as_deref());
    if let Some(url) = endpoint
        && !codex_http_client::is_openai_api_url(url)
        && Some(url) != config.chatgpt_base_url.as_deref()
    {
        return statuses;
    }
    let requested: HashSet<_> = account_ids.into_iter().collect();
    let store = AccountStore::new(config.codex_home.clone());
    let Ok(accounts) = store.enabled_file_accounts() else {
        return statuses;
    };
    let mut probes = JoinSet::new();
    for (id, home) in accounts {
        if !requested.contains(&id) {
            continue;
        }
        let config = AuthConfig {
            codex_home: home,
            ..config.clone()
        };
        let provider = provider.clone();
        let model = model.map(str::to_owned);
        probes.spawn(async move {
            let status = discover(config, provider, model).await.unwrap_or_default();
            (id, status)
        });
    }
    let _ = tokio::time::timeout(Duration::from_secs(2), async {
        while let Some(result) = probes.join_next().await {
            if let Ok((id, status)) = result {
                statuses.insert(id, status);
            }
        }
    })
    .await;
    statuses
}

async fn discover(
    config: AuthConfig,
    provider: ModelProviderInfo,
    model: Option<String>,
) -> Option<DaybreakStatus> {
    let home = config.codex_home.clone();
    let auth = AuthManager::new_from_file_auth(config).await.ok()??;
    if !matches!(auth.auth_cached(), Some(CodexAuth::Chatgpt(_))) {
        return None;
    }
    let http = auth.http_client_factory();
    // The ordinary model cache validates identity, route, version and freshness.
    // Keep its file in the imported account home, separate from the active login.
    let models = create_model_provider(provider, Some(Arc::new(auth)))
        .models_manager(home, /*config_model_catalog*/ None);
    let catalog = models
        .model_catalog_with_origins(RefreshStrategy::OnlineIfUncached, http.clone())
        .await;
    let selected = models
        .get_default_model(
            &model,
            /*allow_provider_model_fallback*/ false,
            RefreshStrategy::InMemory,
            http,
        )
        .await;
    let programs = catalog
        .iter()
        .find(|entry| entry.origin == ModelOrigin::Provider && entry.slug == selected)?
        .available_access_programs
        .as_ref()?;
    match programs.daybreak() {
        Some(CyberAccessProgram::DaybreakBlue) => Some(DaybreakStatus::Blue),
        Some(CyberAccessProgram::DaybreakRed) => Some(DaybreakStatus::Red),
        _ if programs.standard().is_some() => Some(DaybreakStatus::Unavailable),
        _ => None,
    }
}

#[cfg(test)]
#[path = "account_daybreak_tests.rs"]
mod tests;
