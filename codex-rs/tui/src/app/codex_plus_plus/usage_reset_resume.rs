use super::App;
use super::AppServerSession;
use super::background_requests::fetch_account_rate_limits;
use crate::app_event::AppEvent;
use crate::app_event::RateLimitSource;
use codex_app_server_protocol::GetAccountRateLimitsParams;
use codex_login::AccountId;

impl App {
    pub(super) fn refresh_after_usage_reset(
        &self,
        app_server: &AppServerSession,
        account_id: AccountId,
        completed_at: i64,
    ) {
        let Some(thread_id) = self.chat_widget.thread_id() else {
            return;
        };
        let Some(turn_id) = self.chat_widget.usage_reset_turn(completed_at) else {
            return;
        };
        let account_thread = self
            .live_rate_limit_thread_id()
            .filter(|_| self.rate_limit_source() == Some(RateLimitSource::Account));
        let handle = app_server.request_handle();
        let tx = self.app_event_tx.clone();
        let hard_stop_generation = self.rate_limit_hard_stop_generation;
        tokio::spawn(async move {
            if let Ok(Ok(response)) = tokio::time::timeout(
                std::time::Duration::from_secs(/*secs*/ 15),
                fetch_account_rate_limits(
                    handle,
                    GetAccountRateLimitsParams {
                        thread_id: account_thread.map(|id| id.to_string()),
                        supports_luna_reserve: true,
                        exclude_reset_credit_details: false,
                    },
                    &RateLimitSource::Account,
                ),
            )
            .await
            {
                tx.send(AppEvent::UsageResetQuotaLoaded {
                    thread_id,
                    turn_id,
                    account_id,
                    completed_at,
                    hard_stop_generation,
                    response,
                });
            }
        });
    }
}
