//! Load requirements for the serving imported account after an owner change.

use std::io;
use std::sync::Arc;
use std::sync::Weak;

use super::ConfigManager;
use codex_cloud_config::managed_config_bundle_loader;
use codex_config::CloudConfigBundleLoader;
use codex_core::config::Config;
use codex_http_client::NetworkPolicyDenied;
use codex_http_client::NetworkPolicyRevision;
use codex_login::AuthManager;

#[derive(Clone, Default)]
pub(super) struct InstalledCloudConfig {
    pub(super) loader: CloudConfigBundleLoader,
    pub(super) revision: Option<NetworkPolicyRevision>,
    pub(super) imported_account: bool,
}

pub(super) struct ImportedAccountPolicyOwner {
    auth_manager: Weak<AuthManager>,
    config: Arc<Config>,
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
            });
    }

    pub(super) async fn replace_managed_config_loader(
        &self,
        auth_manager: Arc<AuthManager>,
        config: &Config,
        revision: NetworkPolicyRevision,
    ) -> io::Result<CloudConfigBundleLoader> {
        let imported_account = auth_manager.active_account_id().is_some();
        let loader = managed_config_bundle_loader(
            auth_manager,
            config.chatgpt_base_url.clone(),
            self.codex_home.clone(),
            config
                .http_client_factory()
                .with_network_policy(self.local_network_policy.policy()),
            config.config_layer_stack.requirements_toml(),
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
        drop(current);
        self.revoke_mcp_ema();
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

        self.replace_managed_config_loader(auth_manager, &owner.config, revision)
            .await
    }

    pub(crate) async fn ensure_imported_account_policy(
        &self,
        revision: NetworkPolicyRevision,
    ) -> Result<(), NetworkPolicyDenied> {
        if self.network_policy.policy().revision() != revision {
            return Err(NetworkPolicyDenied::Revoked);
        }
        let ready = self
            .network_policy_snapshot
            .read()
            .map_err(|_| NetworkPolicyDenied::Unavailable)?
            .as_ref()
            .is_some_and(|snapshot| snapshot.revision == revision);
        if ready {
            return Ok(());
        }
        let load = self
            .refresh_application_network_policy()
            .await
            .map_err(|error| {
                error
                    .get_ref()
                    .and_then(|source| source.downcast_ref())
                    .copied()
                    .unwrap_or(NetworkPolicyDenied::Unavailable)
            })?;
        if load.snapshot.revision != revision {
            return Err(NetworkPolicyDenied::Revoked);
        }
        Ok(())
    }
}
