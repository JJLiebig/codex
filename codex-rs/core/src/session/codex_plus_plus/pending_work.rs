//! Reserve mailbox and completion-triggered turns under the same admission lock.
use super::*;

/// Retains the admission token until task registration.
pub(crate) struct PendingWorkTurnReservation {
    pub(crate) turn_state: Arc<tokio::sync::Mutex<TurnState>>,
    pub(crate) previous_options: TurnStartOptions,
    pub(crate) admission: Option<Box<dyn Send>>,
    pub(crate) completion_claim: Option<u64>,
    pub(crate) completions: Vec<TurnInput>,
}

#[expect(
    clippy::await_holding_invalid_type,
    reason = "capture pending-work attribution atomically with its active reservation"
)]
pub(super) async fn reserve(session: &Session) -> Option<PendingWorkTurnReservation> {
    let mut active_turn = session.active_turn.lock().await;
    if active_turn.is_some() || session.turn_starts_closed() {
        return None;
    }
    let needs_new_turn = session.input_queue.has_trigger_turn_mailbox_items().await;
    let queued_mail = session.input_queue.has_pending_mailbox_items().await;
    let has_pending_mail = if queued_mail {
        true
    } else {
        let mut state = session.state.lock().await;
        // An intervening turn may already have sampled the durable injection.
        if state.pending_recorded_mail_sequence
            <= crate::context_manager::sampled_through(state.history.annotated_items())
        {
            state.pending_recorded_mail_sequence = 0;
        }
        state.pending_recorded_mail_sequence != 0
    };
    let mailbox_ready = has_pending_mail
        && (needs_new_turn
            || session.has_outstanding_durable_sleep()
            || session.should_wake_on_agent_messages().await);
    if let Err(error) = session.check_rollout_budget() {
        tracing::debug!(%error, "rollout budget stopped a pending-work wake");
        return None;
    }
    let claimed_completion = session
        .services
        .unified_exec_manager
        .completion_wake
        .claim_input(session.is_interrupted());
    if claimed_completion.is_none() && !mailbox_ready {
        return None;
    }
    // Explicit follow-ups, native child results, and process completions finish
    // already-admitted work. Ordinary mailbox wakes still respect drain.
    let admission = if claimed_completion.is_none()
        && !needs_new_turn
        && !session
            .input_queue
            .has_mailbox_items_matching(crate::PendingAgentMessage::is_terminal_result)
            .await
    {
        Some(session.services.extensions.admit_turn_start()?)
    } else {
        None
    };
    let (completion_claim, completions) = claimed_completion
        .map(|(claim, input)| (Some(claim), input))
        .unwrap_or_default();
    let previous_options = if needs_new_turn {
        Default::default()
    } else {
        session.agent_message_wake_options().await
    };
    let active_turn = active_turn.insert(ActiveTurn {
        from_recorded_mail: mailbox_ready && !queued_mail,
        ..Default::default()
    });
    Some(PendingWorkTurnReservation {
        turn_state: Arc::clone(&active_turn.turn_state),
        previous_options,
        admission,
        completion_claim,
        completions,
    })
}
