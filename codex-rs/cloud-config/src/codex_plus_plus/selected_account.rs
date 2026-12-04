//! Cloud configuration loading for an explicitly selected imported account.

use crate::bundle_loader::managed_config_bundle_loader;
use crate::bundle_loader::managed_config_bundle_loader_for_storage;
use codex_config::CloudConfigBundleLoader;
use codex_config::ConfigRequirementsToml;
use codex_login::AccountId;
use codex_login::AuthConfig;
use codex_login::AuthManager;
use std::sync::Arc;

/// Builds a cloud configuration loader using the explicitly selected imported account.
pub async fn cloud_config_bundle_loader_for_selected_account(
    config: AuthConfig,
    selected_account_id: Option<&AccountId>,
    requirements: &ConfigRequirementsToml,
    resolution: Option<&codex_config::ConfigServerResolution>,
) -> std::io::Result<CloudConfigBundleLoader> {
    let Some(selected_account_id) =
        selected_account_id.filter(|_| requirements.config_server.is_none())
    else {
        return managed_config_bundle_loader_for_storage(
            config,
            requirements,
            /*enable_codex_api_key_env*/ false,
            resolution,
        )
        .await;
    };
    let http_client_factory = config.auth_route_config.http_client_factory().clone();
    let chatgpt_base_url = config
        .chatgpt_base_url
        .clone()
        .unwrap_or_else(|| "https://chatgpt.com/backend-api/".to_string());
    let codex_home = config.codex_home.clone();
    let Some(auth_manager) =
        AuthManager::new_from_imported_account_file(config, selected_account_id).await?
    else {
        return Ok(CloudConfigBundleLoader::default());
    };
    Ok(managed_config_bundle_loader(
        Arc::new(auth_manager),
        chatgpt_base_url,
        codex_home,
        http_client_factory,
        requirements,
        resolution,
    )
    .await)
}
