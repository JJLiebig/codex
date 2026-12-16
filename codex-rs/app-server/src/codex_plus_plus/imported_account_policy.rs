//! Load requirements for the serving imported account after an owner change.

use std::io;
use std::sync::Arc;
use std::sync::MutexGuard;
use std::sync::Weak;

use super::ConfigManager;
use super::EmaCancellationRoots;
use codex_app_server_protocol::ModelProviderError;
use codex_cloud_config::managed_config_bundle_loader;
use codex_config::CloudConfigBundleLoader;
use codex_core::config::Config;
use codex_http_client::NetworkPolicyDenied;
use codex_http_client::NetworkPolicyRevision;
use codex_login::AuthManager;
use codex_login::auth::ImportedAccountSessionProvider;

#[derive(Clone, Default)]
pub(super) struct InstalledCloudConfig {
    pub(super) loader: CloudConfigBundleLoader,
    pub(super) revision: Option<NetworkPolicyRevision>,
    pub(super) imported_account: bool,
}

pub(super) struct ImportedAccountPolicyOwner {
    auth_manager: Weak<AuthManager>,
    config: Arc<Config>,
    initial_revision: NetworkPolicyRevision,
}

impl ConfigManager {
    pub(crate) fn bind_imported_account_policy_owner(
        &self,
        auth_manager: &Arc<AuthManager>,
        config: &Arc<Config>,
    ) {
        self.imported_account_policy_owner
            .get_or_init(|| ImportedAccountPolicyOwner {
                auth_manager: Arc::downgrade(auth_manager),
                config: Arc::clone(config),
                initial_revision: self.network_policy.policy().revision(),
            });
    }

    pub(super) fn current_mcp_ema_roots(&self) -> MutexGuard<'_, EmaCancellationRoots> {
        let mut roots = self
            .mcp_ema_cancellation
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let revision = self.network_policy.policy().revision();
        if roots
            .owner_revision
            .replace(revision)
            .is_some_and(|previous| previous != revision)
        {
            roots.startup.cancel();
            roots.lifetime.cancel();
            *roots = EmaCancellationRoots {
                owner_revision: Some(revision),
                ..Default::default()
            };
        }
        roots
    }

    pub(super) async fn replace_managed_config_loader(
        &self,
        auth_manager: Arc<AuthManager>,
        config: &Config,
        revision: NetworkPolicyRevision,
        previous: Option<&codex_config::ConfigServerResolution>,
    ) -> io::Result<CloudConfigBundleLoader> {
        let imported_account = auth_manager.active_account_id().is_some();
        let loader = managed_config_bundle_loader(
            auth_manager,
            self.device_discovery_url(config),
            self.codex_home.clone(),
            config
                .http_client_factory()
                .with_network_policy(self.local_network_policy.policy()),
            config.config_layer_stack.requirements_toml(),
            previous,
        )
        .await;
        let mut current = self
            .cloud_config_bundle
            .write()
            .map_err(|_| io::Error::other("cloud config bundle loader lock poisoned"))?;
        if self.network_policy.policy().revision() != revision {
            return Err(io::Error::other(NetworkPolicyDenied::Revoked));
        }
        current.loader.retire_ema_policy();
        *current = InstalledCloudConfig {
            loader: loader.clone(),
            revision: Some(revision),
            imported_account,
        };
        Ok(loader)
    }

    pub(super) async fn cloud_config_loader_for_policy(
        &self,
        revision: NetworkPolicyRevision,
    ) -> io::Result<CloudConfigBundleLoader> {
        let current = self
            .cloud_config_bundle
            .read()
            .map_err(|_| io::Error::other("cloud config bundle loader lock poisoned"))?
            .clone();
        let Some(owner) = self.imported_account_policy_owner.get().filter(|_| {
            current.revision != Some(revision) && current.loader.config_server().is_none()
        }) else {
            return Ok(current.loader);
        };
        let auth_manager = owner
            .auth_manager
            .upgrade()
            .ok_or_else(|| io::Error::other(NetworkPolicyDenied::Revoked))?;
        if auth_manager.active_account_id().is_none() {
            return if current.imported_account {
                Err(io::Error::other(NetworkPolicyDenied::Revoked))
            } else {
                Ok(current.loader)
            };
        }

        self.replace_managed_config_loader(
            auth_manager,
            &owner.config,
            revision,
            /*previous*/ None,
        )
        .await
    }

    pub(crate) async fn ensure_imported_account_policy(
        &self,
        revision: NetworkPolicyRevision,
        session_provider: Option<ImportedAccountSessionProvider<'_>>,
    ) -> io::Result<()> {
        if self.network_policy.policy().revision() != revision {
            return Err(io::Error::other(NetworkPolicyDenied::Revoked));
        }
        let session_provider = session_provider.filter(|_| {
            self.imported_account_policy_owner
                .get()
                .is_some_and(|owner| owner.initial_revision != revision)
        });
        let ready = self
            .network_policy_snapshot
            .read()
            .map_err(|_| io::Error::other(NetworkPolicyDenied::Unavailable))?
            .as_ref()
            .is_some_and(|snapshot| snapshot.revision == revision);
        if ready && session_provider.is_none() {
            return Ok(());
        }
        let load = self
            .refresh_application_network_policy()
            .await
            .map_err(retry_policy_error)?;
        if load.snapshot.revision != revision {
            return Err(io::Error::other(NetworkPolicyDenied::Revoked));
        }
        if let Some(provider) = session_provider {
            let requirements = self
                .load_managed_requirements_for_policy(&load)
                .await
                .map_err(retry_policy_error)?;
            Self::check_retained_model_provider(provider, &requirements)
                .map_err(retry_policy_error)?;
        }
        Ok(())
    }
}

fn retry_policy_error(error: io::Error) -> io::Error {
    if error.get_ref().is_some_and(|source| {
        source.is::<NetworkPolicyDenied>() || source.is::<ModelProviderError>()
    }) {
        error
    } else {
        // Config parsing and cloud transport errors can contain sensitive data.
        io::Error::other(NetworkPolicyDenied::Unavailable)
    }
}
