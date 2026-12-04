use super::ApprovalRequestReasons;
use super::GuardianApprovalRequest;
use super::GuardianReviewContext;
use super::GuardianReviewOptions;
use super::runtime::ReviewAction;
use super::runtime::ReviewRuntime;
use crate::session::session::Session;
use codex_analytics::GuardianApprovalRequestSource;
use codex_extension_api::SynchronousApprovalReviewer;
use codex_protocol::approvals::GuardianReviewReason;
use codex_protocol::protocol::ReviewDecision;
use futures::future::BoxFuture;
use std::sync::Arc;

pub(crate) fn review(
    session: Arc<Session>,
    context: GuardianReviewContext,
    review_id: String,
    request: GuardianApprovalRequest,
) -> BoxFuture<'static, ReviewDecision> {
    // A hook's explicit ask requires a fresh review even under full access.
    // Erase the reviewer future to keep recursive session/auth futures bounded.
    Box::pin(async move {
        let (_, history_reset) = session.history_reset().await;
        let cancellation = history_reset.child_token();
        let _cancel_on_drop = cancellation.clone().drop_guard();
        let request = Arc::new(ReviewAction::from(request));
        let turn = context.turn();
        let decision = codex_guardian_reviewer::ReviewRequest {
            sampling_model: &context.model_info.slug,
            turn_id: &turn.sub_id,
            host: ReviewRuntime {
                attached_reviewer: None,
                session: Arc::clone(&session),
                history_reset,
                context: context.clone(),
                request: request.clone(),
                reasons: ApprovalRequestReasons::default(),
                options: GuardianReviewOptions {
                    require_guardian: true,
                    plugin_attribution_override: None,
                    approval_request_source: GuardianApprovalRequestSource::MainTurn,
                    external_cancel: None,
                    require_synchronous_review: true,
                },
            },
            approval_id: &review_id,
            tool_call_id: request.tool_call_id.as_deref(),
            action: request.action.as_ref().ok(),
            thread_id: session.thread_id,
            thread_store: &session.services.thread_extension_data,
            turn_store: &turn.extension_data,
            category: request.category,
            approval_policy: context.approval_policy,
            approvals_reviewer: context.approvals_reviewer,
            require_guardian: true,
            require_synchronous_review: true,
            model_requires_review: false,
            serving_assessment: None,
            async_enabled: false,
            retried: false,
            escalated_exec: false,
            full_access: false,
            cancellation: cancellation.clone(),
            timeout: turn.config.guardian_review_timeout,
            host_deadline: session.host_guardian_context().map(|_| {
                codex_guardian_reviewer::ReviewDeadline::from_timeout(
                    turn.config.guardian_review_timeout,
                )
            }),
            model: turn.model_info(),
            telemetry: &session.services.session_telemetry,
            log_assessments: turn.config.otel.guardian_assessment_logging_enabled(),
            analytics: &session.services.analytics_events_client,
            metrics: Some(crate::session::extension_metrics::from_session_telemetry(
                turn.session_telemetry.clone(),
            )),
        }
        .review(
            GuardianReviewReason::FreshRequired,
            /*async_approval*/ None,
        )
        .await
        .unwrap_or_else(|| {
            ReviewDecision::denied("automatic approval review did not return a decision")
        });
        if cancellation.is_cancelled() {
            ReviewDecision::Abort
        } else {
            decision
        }
    })
}
