use super::*;
use crate::context::codex_plus_plus::BackgroundCompletion;
use codex_protocol::openai_models::ModelInfo;

#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) enum TurnStop {
    SessionStart,
    Turn,
}

#[derive(Default)]
pub(crate) struct TurnRunState {
    pub(crate) mcp_startup_requirements: McpStartupRequirements,
    pub(super) usage_limit_account_attempts: HashSet<String>,
    pub(crate) completion_claim: Option<u64>,
    pub(super) client_session: Option<ModelClientSession>,
    pub(super) stop_hook_active: bool,
    pub(crate) stopped: Option<TurnStop>,
}

impl TurnRunState {
    pub(crate) fn from_prewarmed_client_session(
        client_session: Option<ModelClientSession>,
    ) -> Self {
        Self {
            client_session,
            ..Default::default()
        }
    }

    pub(super) fn stop(&mut self) {
        self.stopped = Some(TurnStop::Turn);
    }
}

pub(super) async fn track_initial_analytics(
    sess: &Arc<Session>,
    step_context: &Arc<StepContext>,
    input: &[TurnInput],
    is_continuation: bool,
) {
    if !is_continuation {
        track_turn_resolved_config_analytics(sess, step_context, input).await;
    }
}

pub(super) async fn pending_input(
    sess: &Arc<Session>,
    turn_context: &Arc<TurnContext>,
    is_continuation: bool,
) -> Vec<InputQueueEntry> {
    if !is_continuation {
        return Vec::new();
    }
    let Some(pending_turn_state) = sess
        .input_queue
        .turn_state_for_sub_id(&sess.active_turn, &turn_context.sub_id)
        .await
    else {
        return Vec::new();
    };
    sess.input_queue
        .pending_input_for_turn_state(pending_turn_state.as_ref())
        .await
}

pub(super) async fn record_cancelled_input(
    sess: &Arc<Session>,
    turn_context: &Arc<TurnContext>,
    input: &[TurnInput],
    continuation_input: &[InputQueueEntry],
    cancellation_token: &CancellationToken,
    completion_claim: &mut Option<u64>,
) {
    let (initial_input, pending_input) =
        if cancellation_token.is_cancelled() && !continuation_input.is_empty() {
            (None, continuation_input)
        } else {
            (Some(input), &[][..])
        };
    let _ = run_hooks_and_collect_inputs(
        sess,
        turn_context,
        &turn_context.capture_current_model_info(),
        initial_input,
        pending_input,
        Recording::Live(PersistContext::Standard),
        completion_claim,
    )
    .await;
}

pub(super) async fn initial_injections(
    sess: &Arc<Session>,
    step_context: &StepContext,
    user_input: &[UserInput],
    mentioned_plugins: &[crate::plugins::PluginCapabilitySummary],
    cancellation_token: &CancellationToken,
    is_continuation: bool,
) -> Option<(Vec<ResponseItem>, HashSet<String>)> {
    if is_continuation {
        return Some(Default::default());
    }
    build_injections(
        sess,
        step_context,
        user_input,
        mentioned_plugins,
        cancellation_token,
    )
    .await
}

pub(super) async fn continuation_injections(
    sess: &Arc<Session>,
    step_context: &StepContext,
    user_input: &[UserInput],
    mentioned_plugins: &[crate::plugins::PluginCapabilitySummary],
    cancellation_token: &CancellationToken,
) -> Option<(Vec<ResponseItem>, HashSet<String>)> {
    if user_input.is_empty() {
        return Some(Default::default());
    }
    build_injections(
        sess,
        step_context,
        user_input,
        mentioned_plugins,
        cancellation_token,
    )
    .await
}

async fn build_injections(
    sess: &Arc<Session>,
    step_context: &StepContext,
    user_input: &[UserInput],
    mentioned_plugins: &[crate::plugins::PluginCapabilitySummary],
    cancellation_token: &CancellationToken,
) -> Option<(Vec<ResponseItem>, HashSet<String>)> {
    let extension_items =
        build_extension_turn_input_items(sess, step_context, user_input, cancellation_token)
            .await?;
    let (mut injection_items, explicitly_enabled_connectors) = build_skills_and_plugins(
        sess,
        step_context,
        user_input,
        mentioned_plugins,
        cancellation_token,
    )
    .await?;
    injection_items.extend(extension_items);
    Some((injection_items, explicitly_enabled_connectors))
}

pub(super) async fn record_initial_injections(
    sess: &Arc<Session>,
    turn_context: &Arc<TurnContext>,
    model_info: &ModelInfo,
    injection_items: &mut Vec<ResponseItem>,
    explicitly_enabled_connectors: &mut HashSet<String>,
    is_continuation: bool,
) {
    if is_continuation {
        return;
    }
    sess.merge_connector_selection(std::mem::take(explicitly_enabled_connectors))
        .await;
    sess.set_previous_turn_settings(Some(PreviousTurnSettings {
        model: model_info.slug.clone(),
        cyber_access_program: turn_context.cyber_access_program,
        comp_hash: model_info.comp_hash.clone(),
        realtime_active: Some(turn_context.realtime_active),
    }))
    .await;
    record_injections(sess, turn_context, model_info, injection_items).await;
}

pub(super) async fn record_pending_injections(
    sess: &Arc<Session>,
    turn_context: &Arc<TurnContext>,
    model_info: &ModelInfo,
    pending_input: &[InputQueueEntry],
    injection_items: &mut Vec<ResponseItem>,
    explicitly_enabled_connectors: &mut HashSet<String>,
) {
    if pending_input.is_empty() {
        return;
    }
    sess.merge_connector_selection(std::mem::take(explicitly_enabled_connectors))
        .await;
    record_injections(sess, turn_context, model_info, injection_items).await;
}

pub(in crate::session) async fn record_claimed_completion(
    sess: &Arc<Session>,
    turn_context: &Arc<TurnContext>,
    model_info: &ModelInfo,
    input: &TurnInput,
    completion_claim: &mut Option<u64>,
) -> bool {
    let (TurnInput::ResponseItem(envelope), Some(claim)) = (input, *completion_claim) else {
        return false;
    };
    if !is_background_completion(input) {
        return false;
    }
    completion_claim.take();
    let (items, image_preparations) = sess
        .prepare_conversation_items_for_history(turn_context, model_info, vec![envelope.clone()])
        .await;
    sess.record_prepared_conversation_items(
        turn_context,
        model_info,
        items,
        image_preparations,
        || {
            sess.services
                .unified_exec_manager
                .completion_wake
                .commit_claim(claim);
        },
    )
    .await;
    true
}

fn is_background_completion(input: &TurnInput) -> bool {
    let TurnInput::ResponseItem(envelope) = input else {
        return false;
    };
    let ResponseItem::Message { content, .. } = &envelope.item else {
        return false;
    };
    content.iter().any(|item| {
        matches!(item, ContentItem::InputText { text } if BackgroundCompletion::matches_text(text))
    })
}

pub(crate) async fn record_claimed_input(
    sess: &Arc<Session>,
    turn_context: &Arc<TurnContext>,
    input: &[InputQueueEntry],
    completion_claim: &mut Option<u64>,
) -> codex_protocol::error::Result<()> {
    run_hooks_and_collect_inputs(
        sess,
        turn_context,
        &turn_context.capture_current_model_info(),
        /*initial_input*/ None,
        input,
        Recording::Live(PersistContext::Standard),
        completion_claim,
    )
    .await?;
    Ok(())
}

async fn record_injections(
    sess: &Arc<Session>,
    turn_context: &Arc<TurnContext>,
    model_info: &ModelInfo,
    injection_items: &mut Vec<ResponseItem>,
) {
    for response_item in injection_items.drain(..) {
        sess.record_conversation_items(
            turn_context,
            model_info,
            std::slice::from_ref(&response_item),
        )
        .await;
    }
}
