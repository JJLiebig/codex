//! Non-interactive startup account selection for Codex++.

use std::future::Future;
use std::io;

use codex_app_server_client::EmbeddedNetworkPolicy;
use codex_app_server_client::InProcessAppServerClient;
use codex_app_server_client::InProcessClientStartArgs;
use codex_cloud_config::cloud_config_bundle_loader_for_selected_account;
use codex_cloud_config::startup_accounts::StartupAccountMode;
use codex_cloud_config::startup_accounts::load_startup_accounts;
use codex_cloud_config::startup_accounts::recommended_automatic_index;
use codex_config::CloudConfigBundleLoader;
use codex_config::types::AutomaticAccountSelection;
use codex_core::config::Config;
use codex_login::AccountId;
use codex_login::is_workload_identity_selected;
use codex_login::read_codex_access_token_from_env;
use codex_login::read_codex_api_key_from_env;

pub(super) async fn prepare<Fut>(
    mut config: Config,
    bundle: CloudConfigBundleLoader,
    network_policy: &EmbeddedNetworkPolicy,
    rebuild_config: impl FnOnce(CloudConfigBundleLoader) -> Fut,
) -> io::Result<(Config, CloudConfigBundleLoader, Option<AccountId>)>
where
    Fut: Future<Output = io::Result<Config>>,
{
    network_policy.activate(&mut config);
    if !config.model_provider.requires_openai_auth
        || config.automatic_account_selection == AutomaticAccountSelection::Disabled
        || is_workload_identity_selected()
        || read_codex_api_key_from_env().is_some()
        || read_codex_access_token_from_env().is_some()
    {
        return Ok((config, bundle, None));
    }
    let accounts =
        match load_startup_accounts(&config.auth_config(), StartupAccountMode::Configured).await {
            Ok(accounts) => accounts,
            Err(err) => {
                tracing::warn!(%err, "failed to load startup accounts");
                return Ok((config, bundle, None));
            }
        };
    let Some(account) = recommended_automatic_index(&accounts)
        .map(|index| &accounts[index])
        .filter(|account| account.has_usable_capacity())
    else {
        return Ok((config, bundle, None));
    };
    let account_id = &account.candidate.id;
    let selected_bundle = match cloud_config_bundle_loader_for_selected_account(
        &config,
        Some(account_id),
        config.config_layer_stack.requirements_toml(),
    )
    .await
    {
        Ok(bundle) => bundle,
        Err(err) => {
            tracing::warn!(%err, "failed to activate the startup account");
            return Ok((config, bundle, None));
        }
    };
    let mut config = rebuild_config(selected_bundle.clone()).await?;
    network_policy.activate(&mut config);
    Ok((config, selected_bundle, Some(account_id.clone())))
}

pub(super) async fn start_client(
    args: InProcessClientStartArgs,
    initial_account_id: Option<AccountId>,
) -> io::Result<InProcessAppServerClient> {
    match initial_account_id {
        Some(account_id) => {
            InProcessAppServerClient::start_with_initial_account(args, account_id.to_string()).await
        }
        None => InProcessAppServerClient::start(args).await,
    }
}
