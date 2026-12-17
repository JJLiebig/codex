//! Non-interactive startup account selection for Codex++.

use std::future::Future;
use std::io;

use crate::ManagedExecWorktree;
use codex_app_server_client::EmbeddedNetworkPolicy;
use codex_app_server_client::InProcessAppServerClient;
use codex_app_server_client::InProcessClientStartArgs;
use codex_cloud_config::cloud_config_bundle_loader_for_selected_account;
use codex_cloud_config::startup_accounts::StartupAccountMode;
use codex_cloud_config::startup_accounts::load_startup_accounts;
use codex_cloud_config::startup_accounts::recommended_automatic_index;
use codex_cloud_config::stop_cloud_config_refresh_before_account_picker;
use codex_config::CloudConfigBundleLoader;
use codex_config::LoaderOverrides;
use codex_config::types::AutomaticAccountSelection;
use codex_core::config::Config;
use codex_core::config::ConfigBuilder;
use codex_login::AccountId;
use codex_login::AccountStore;
use codex_login::is_workload_identity_selected;
use codex_login::read_codex_access_token_from_env;
use codex_login::read_codex_api_key_from_env;
use codex_model_provider::provider_uses_first_party_auth_path;

pub(super) async fn prepare<Fut>(
    mut config: Config,
    explicit: bool,
    strict: bool,
    bundle: CloudConfigBundleLoader,
    network_policy: &EmbeddedNetworkPolicy,
    rebuild_config: impl FnOnce(CloudConfigBundleLoader) -> Fut,
) -> io::Result<(Config, CloudConfigBundleLoader, Option<AccountId>)>
where
    Fut: Future<Output = io::Result<Config>>,
{
    network_policy.activate(&mut config);
    let required = explicit || strict;
    if explicit && config.automatic_account_selection == AutomaticAccountSelection::Disabled {
        config.automatic_account_selection = AutomaticAccountSelection::Enabled;
    }
    let no_candidate = || {
        if strict {
            config.no_daybreak_account()
        } else {
            io::Error::other("no eligible account is available for --auto-account")
        }
    };
    if !provider_uses_first_party_auth_path(&config.model_provider)
        || config.automatic_account_selection == AutomaticAccountSelection::Disabled
        || is_workload_identity_selected()
        || read_codex_api_key_from_env().is_some()
        || read_codex_access_token_from_env().is_some()
    {
        if explicit {
            return Err(no_candidate());
        }
        return Ok((config, bundle, None));
    }
    let mut accounts =
        match load_startup_accounts(&config.auth_config(), StartupAccountMode::Headless).await {
            Ok(accounts) => accounts,
            Err(err) if required => return Err(err),
            Err(err) => {
                tracing::warn!(%err, "failed to load startup accounts");
                return Ok((config, bundle, None));
            }
        };
    let enrollment = if strict {
        let daybreak = config
            .account_daybreak(accounts.iter().map(|a| &a.candidate.id))
            .await;
        accounts.retain(|account| {
            daybreak
                .get(&account.candidate.id)
                .is_some_and(|status| status.enrollment.available())
        });
        Some(daybreak)
    } else {
        None
    };
    if !accounts
        .iter()
        .any(|account| account.candidate.automation_enabled && account.has_usable_capacity())
    {
        if required {
            return Err(no_candidate());
        }
        return Ok((config, bundle, None));
    }
    // Keep the existing bootstrap handoff when quota selection has no candidate.
    // Once a usable candidate exists, discard this process's lease before ranking.
    let bundle = if bundle.config_server().is_none() {
        let snapshot = bundle.get_snapshot().await;
        drop(bundle);
        stop_cloud_config_refresh_before_account_picker().await;
        let store = AccountStore::new(config.codex_home.to_path_buf());
        for account in &mut accounts {
            account.in_use = store.account_in_use(&account.candidate.id).unwrap_or(false);
        }
        CloudConfigBundleLoader::from_snapshot(snapshot)
    } else {
        bundle
    };
    let Some(account) = recommended_automatic_index(&accounts)
        .map(|index| &accounts[index])
        .filter(|account| account.has_usable_capacity())
    else {
        if required {
            return Err(no_candidate());
        }
        return Ok((config, bundle, None));
    };
    let account_id = &account.candidate.id;
    let selected_bundle = match cloud_config_bundle_loader_for_selected_account(
        network_policy.bind_bootstrap_auth(codex_login::AuthConfig {
            chatgpt_base_url: codex_cloud_config::configured_discovery_url(
                &config.config_layer_stack,
            )
            .map(str::to_owned),
            ..config.auth_config()
        }),
        Some(account_id),
        config.config_layer_stack.requirements_toml(),
        bundle.config_server_resolution(),
    )
    .await
    {
        Ok(bundle) => bundle,
        Err(err) if required => return Err(io::Error::other(err)),
        Err(err) => {
            tracing::warn!(%err, "failed to activate the startup account");
            return Ok((config, bundle, None));
        }
    };
    let mut config = rebuild_config(selected_bundle.clone()).await?;
    network_policy.activate(&mut config);
    let daybreak = match enrollment {
        Some(statuses) => statuses,
        None => config.account_daybreak([account_id]).await,
    };
    if let Some(status) = daybreak.get(account_id)
        && let Some(enabled) = config.startup_daybreak(status.selected_model)
    {
        config.daybreak_enabled = enabled;
    }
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

pub(super) async fn check_worktree_source_policy(
    worktree: &ManagedExecWorktree,
    codex_home: &std::path::Path,
    cli_overrides: &[(String, codex_config::TomlValue)],
    loader_overrides: &LoaderOverrides,
    cloud_config_bundle: CloudConfigBundleLoader,
    strict_config: bool,
) -> anyhow::Result<()> {
    let source_config = ConfigBuilder::default()
        .codex_home(codex_home.to_path_buf())
        .cli_overrides(cli_overrides.to_vec())
        .loader_overrides(LoaderOverrides {
            ignore_project_config: true,
            ..loader_overrides.clone()
        })
        .fallback_cwd(Some(worktree.source_cwd.clone()))
        .strict_config(strict_config)
        .cloud_config_bundle(cloud_config_bundle)
        .build()
        .await?;
    if source_config.active_project.is_untrusted() {
        anyhow::bail!(
            "--worktree requires a source that is not explicitly untrusted; unused checkout at {} remains. Remove it manually with `git worktree remove` when safe",
            worktree.checkout.display()
        );
    }
    Ok(())
}
