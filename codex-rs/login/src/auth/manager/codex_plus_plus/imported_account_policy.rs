//! Request-time access to the application policy owned by the app-server.

use std::io;
use std::path::Path;

use codex_http_client::NetworkPolicy;
use codex_http_client::NetworkPolicyDenied;
use codex_model_provider_info::ModelProviderInfo;

use super::super::AuthManager;
use super::super::WorkspaceRoutingSession;

/// The provider retained by a running session across an imported account switch.
pub struct ImportedAccountSessionProvider<'a> {
    pub id: &'a str,
    pub info: &'a ModelProviderInfo,
    pub cwd: &'a Path,
}

impl AuthManager {
    /// Waits for policy and binds the request to the account that obtained it.
    pub async fn prepare_imported_account_policy(
        &self,
        session: Option<&WorkspaceRoutingSession>,
        provider: &ModelProviderInfo,
    ) -> io::Result<Option<NetworkPolicy>> {
        let Some(resolver) = self.workspace_routing_resolver.get() else {
            return Ok(None);
        };
        if self.active_account_id().is_none() {
            return Ok(None);
        }
        let policy = self.application_network_policy();
        let revision = policy.revision();
        let bound = policy.clone().for_current_account();
        let resolver = resolver
            .upgrade()
            .ok_or_else(|| io::Error::other(NetworkPolicyDenied::Unavailable))?;
        let session_provider = session.map(|session| ImportedAccountSessionProvider {
            id: &session.model_provider_id,
            info: provider,
            cwd: &session.cwd,
        });
        resolver
            .refresh_imported_account_policy(revision, session_provider)
            .await?;
        if policy.revision() != revision {
            return Err(io::Error::other(NetworkPolicyDenied::Revoked));
        }
        Ok(Some(bound))
    }
}
