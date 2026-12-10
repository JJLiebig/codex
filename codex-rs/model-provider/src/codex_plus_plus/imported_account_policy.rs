//! Restore an imported account's policy before preparing its transport and routing.

use crate::ModelProvider;
use crate::WorkspaceRoutingContext;
use crate::provider_uses_first_party_auth_path;
use codex_http_client::HttpClientFactory;
use codex_http_client::NetworkPolicyDenied;
use codex_login::auth::ImportedAccountSessionProvider;
use codex_protocol::error::CodexErr;
use codex_protocol::error::Result;

pub(crate) async fn prepare(
    provider: &dyn ModelProvider,
    routing: Option<&WorkspaceRoutingContext>,
    factory: HttpClientFactory,
) -> Result<HttpClientFactory> {
    if provider_uses_first_party_auth_path(provider.info())
        && let Some(manager) = provider.auth_manager()
        && let Some(account_policy) = manager
            .prepare_imported_account_policy(routing.and_then(|context| {
                context
                    .session
                    .as_deref()
                    .map(|session| ImportedAccountSessionProvider {
                        id: &session.model_provider_id,
                        info: provider.info(),
                        cwd: &session.cwd,
                        chatgpt_base_url: &context.chatgpt_base_url,
                    })
            }))
            .await
            .map_err(|error| CodexErr::Fatal(error.to_string()))?
    {
        let policy = factory
            .network_policy()
            .clone()
            .with_account_binding(&account_policy)
            .ok_or_else(|| CodexErr::Fatal(NetworkPolicyDenied::Revoked.to_string()))?;
        return Ok(factory.with_network_policy(policy));
    }
    Ok(factory)
}
