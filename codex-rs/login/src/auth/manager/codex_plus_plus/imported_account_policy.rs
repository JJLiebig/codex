//! Request-time access to the application policy owned by the app-server.

use std::future::Future;
use std::pin::Pin;
use std::sync::Weak;

use codex_http_client::NetworkPolicy;
use codex_http_client::NetworkPolicyDenied;
use codex_http_client::NetworkPolicyRevision;

use super::super::AuthManager;

/// Makes the application policy available for the requested account generation.
pub trait ImportedAccountPolicyRefresher: Send + Sync {
    fn refresh(
        &self,
        revision: NetworkPolicyRevision,
    ) -> Pin<Box<dyn Future<Output = Result<(), NetworkPolicyDenied>> + Send + '_>>;
}

impl AuthManager {
    /// Registers the app-server policy owner without extending its lifetime.
    pub fn set_imported_account_policy_refresher(
        &self,
        refresher: Weak<dyn ImportedAccountPolicyRefresher>,
    ) {
        assert!(
            self.imported_account_policy_refresher
                .set(refresher)
                .is_ok()
        );
    }

    /// Waits for policy and binds the request to the account that obtained it.
    pub async fn prepare_imported_account_policy(
        &self,
    ) -> Result<Option<NetworkPolicy>, NetworkPolicyDenied> {
        let Some(refresher) = self.imported_account_policy_refresher.get() else {
            return Ok(None);
        };
        if self.active_account_id().is_none() {
            return Ok(None);
        }
        let policy = self.application_network_policy();
        let revision = policy.revision();
        let bound = policy.clone().for_current_account();
        let refresher = refresher
            .upgrade()
            .ok_or(NetworkPolicyDenied::Unavailable)?;
        refresher.refresh(revision).await?;
        if policy.revision() != revision {
            return Err(NetworkPolicyDenied::Revoked);
        }
        Ok(Some(bound))
    }
}
