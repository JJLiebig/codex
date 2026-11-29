//! Bind imported-account policy loads to the same serving owner as inference.

use std::future::Future;
use std::pin::Pin;
use std::sync::Arc;

use codex_http_client::NetworkPolicyDenied;
use codex_http_client::NetworkPolicyRevision;
use codex_login::auth::ImportedAccountPolicyRefresher;

use super::AccountRequestProcessor;

pub(super) fn register(processor: &Arc<AccountRequestProcessor>) {
    processor
        .config_manager
        .bind_imported_account_policy_owner(&processor.auth_manager, &processor.config);
    let refresher: Arc<dyn ImportedAccountPolicyRefresher> = processor.clone();
    processor
        .auth_manager
        .set_imported_account_policy_refresher(Arc::downgrade(&refresher));
}

impl ImportedAccountPolicyRefresher for AccountRequestProcessor {
    fn refresh(
        &self,
        revision: NetworkPolicyRevision,
    ) -> Pin<Box<dyn Future<Output = Result<(), NetworkPolicyDenied>> + Send + '_>> {
        Box::pin(self.config_manager.ensure_imported_account_policy(revision))
    }
}
