use codex_history::CodexHarnessMetadata;
use codex_history::ResponseItemEnvelope;
use codex_protocol::codex_plus_plus::herdr_mail;
use codex_protocol::models::AgentMessageInputContent;
use codex_protocol::models::ContentItem;
use codex_protocol::models::ResponseItem;
use codex_protocol::protocol::EventMsg;
use codex_protocol::protocol::ThreadHistoryMode;
use codex_protocol::protocol::WarningEvent;

use crate::session::turn_context::TurnContext;

pub(crate) fn enabled(client: Option<&str>, version: Option<&str>) -> bool {
    client == Some("codex-tui")
        && version.is_some_and(|version| version.ends_with(herdr_mail::CLIENT_VERSION_SUFFIX))
}

fn legacy_text(item: &ResponseItem) -> Option<&str> {
    match item {
        ResponseItem::Message { role, content, .. } if role == "user" => match content.as_slice() {
            [ContentItem::InputText { text }] => Some(text),
            _ => None,
        },
        _ => None,
    }
}

pub(crate) fn model_items(
    client_id: Option<&str>,
    item: ResponseItem,
    acceptance_order: Option<u64>,
) -> Vec<ResponseItemEnvelope> {
    let metadata = acceptance_order.map(|order| CodexHarnessMetadata {
        user_input_order: Some(order),
        ..Default::default()
    });
    // The TUI attaches this private marker to the submission itself so a
    // steer can originate from a different client than the active turn.
    if client_id
        .and_then(|id| id.strip_prefix(herdr_mail::CLIENT_ID_PREFIX))
        .is_some_and(|id| uuid::Uuid::try_parse(id).is_ok())
        && let Some(deliveries) = legacy_text(&item).and_then(herdr_mail::parse)
    {
        return deliveries
            .into_iter()
            .enumerate()
            .map(|(index, delivery)| ResponseItemEnvelope {
                item: ResponseItem::AgentMessage {
                    id: if index == 0 { item.id().cloned() } else { None },
                    author: delivery.sender.to_owned(),
                    recipient: herdr_mail::RECIPIENT.to_owned(),
                    content: vec![AgentMessageInputContent::InputText {
                        text: match delivery.reach {
                            Some(reach) => format!("{reach}\n{}", delivery.body),
                            None => delivery.body.to_owned(),
                        },
                    }],
                    internal_chat_message_metadata_passthrough: None,
                },
                metadata: Some(CodexHarnessMetadata {
                    herdr_mail: true,
                    user_input_order: if index == 0 { acceptance_order } else { None },
                    ..Default::default()
                }),
            })
            .collect();
    }
    vec![ResponseItemEnvelope { item, metadata }]
}

pub(crate) fn is_mail(envelope: &ResponseItemEnvelope, legacy_enabled: bool) -> bool {
    if envelope.has_explicit_retention_pin() {
        return false;
    }
    if envelope
        .metadata
        .as_ref()
        .is_some_and(|metadata| metadata.herdr_mail)
    {
        return true;
    }
    legacy_enabled
        && !envelope
            .metadata
            .as_ref()
            .is_some_and(|metadata| metadata.client_authored)
        && legacy_text(&envelope.item).is_some_and(|text| herdr_mail::parse(text).is_some())
}

fn pending_mail(
    history: &[ResponseItemEnvelope],
    legacy_enabled: bool,
) -> impl Fn(&ResponseItemEnvelope) -> bool + use<> {
    let sampled_through = crate::context_manager::sampled_through(history);
    move |item| {
        history_sequence(item).is_none_or(|sequence| sequence > sampled_through)
            && is_mail(item, legacy_enabled)
    }
}

/// Preserve pending mail and the final compaction prompt while retrying a rejected request.
pub(crate) fn local_retry_filter(
    history: &[ResponseItemEnvelope],
    legacy_enabled: bool,
) -> (bool, impl Fn(&ResponseItemEnvelope) -> bool + use<>) {
    let pending = pending_mail(history, legacy_enabled);
    let has_pending = history.iter().any(&pending);
    let prompt = history
        .last()
        .and_then(history_sequence)
        .filter(|_| has_pending);
    (has_pending, move |item| {
        prompt.is_none_or(|prompt| Some(prompt) != history_sequence(item)) && !pending(item)
    })
}

pub(crate) fn overflow_warning(turn: &TurnContext) -> EventMsg {
    let message = if turn.history_mode == ThreadHistoryMode::Paginated && !turn.config.ephemeral {
        "Herdr mail is still pending. Rewind before the delivery and shorten it, or switch to a model with a larger context window."
    } else {
        "Herdr mail is still pending. Switch to a model with a larger context window."
    };
    EventMsg::Warning(WarningEvent {
        message: message.into(),
    })
}

/// Keep complete, unsampled deliveries even if the compactor trimmed its input
/// or consumed the ordinary quote budget. The caller holds the history lock.
pub(crate) fn restore_pending_mail(
    retained: &mut Vec<ResponseItemEnvelope>,
    history: &[ResponseItemEnvelope],
    legacy_enabled: bool,
) {
    let pending = pending_mail(history, legacy_enabled);
    let retained_sequences: std::collections::BTreeSet<_> =
        retained.iter().filter_map(history_sequence).collect();
    let mut pending = history
        .iter()
        .filter(|item| {
            pending(item)
                && history_sequence(item).is_none_or(|seq| !retained_sequences.contains(&seq))
        })
        .peekable();
    let Some(first) = pending.peek() else {
        return;
    };
    let first = history_sequence(first);
    let checkpoint = retained.iter().rposition(|item| match &item.item {
        ResponseItem::Compaction { .. } | ResponseItem::ContextCompaction { .. } => true,
        ResponseItem::Message { role, content, .. } if role == "user" => {
            content.iter().any(|part| {
                matches!(part, ContentItem::InputText { text }
                if crate::compact::is_summary_message(text))
            })
        }
        _ => false,
    });
    let Some(checkpoint) = checkpoint else {
        // The token-budget window reset has no summary.
        retained.extend(pending.cloned());
        return;
    };
    let first = first
        .into_iter()
        .chain(retained.get(checkpoint + 1).and_then(history_sequence))
        .min();
    let checkpoint = retained.remove(checkpoint);
    let mut merged = Vec::with_capacity(retained.len());
    for item in std::mem::take(retained) {
        while let Some(next) = pending.next_if(|next| {
            history_sequence(next) <= history_sequence(&item) && history_sequence(&item).is_some()
        }) {
            merged.push(next.clone());
        }
        merged.push(item);
    }
    merged.extend(pending.cloned());
    *retained = crate::compact_pending_input::insert_summary(merged, checkpoint, first);
}

fn history_sequence(item: &ResponseItemEnvelope) -> Option<u64> {
    item.metadata.as_ref()?.history_sequence
}
