use codex_history::CodexHarnessMetadata;
use codex_history::ResponseItemEnvelope;
use codex_protocol::codex_plus_plus::herdr_mail;
use codex_protocol::models::AgentMessageInputContent;
use codex_protocol::models::ContentItem;
use codex_protocol::models::ResponseItem;
use codex_user_input::ResolvedUserInput;
use codex_utils_string::approx_bytes_for_tokens;
use codex_utils_string::truncate_middle_with_marker;

use crate::compact_pending_input::MAX_RETAINED_AGENT_MESSAGE_TOKENS;

const TRUNCATED: &str = "…Herdr mail truncated…";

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

fn marked_deliveries<'a>(
    client_id: Option<&str>,
    text: &'a str,
) -> Option<Vec<herdr_mail::Delivery<'a>>> {
    let submission_id = client_id?.strip_prefix(herdr_mail::CLIENT_ID_PREFIX)?;
    uuid::Uuid::try_parse(submission_id).ok()?;
    herdr_mail::parse(text)
}

pub(crate) fn is_literal_peer_input(
    content: &[ResolvedUserInput],
    client_id: Option<&str>,
) -> bool {
    matches!(content, [ResolvedUserInput::Text { text, .. }]
        if marked_deliveries(client_id, text).is_some())
}

pub(crate) fn model_items(
    client_id: Option<&str>,
    item: ResponseItem,
    acceptance_order: Option<u64>,
) -> Vec<ResponseItemEnvelope> {
    let deliveries = legacy_text(&item).and_then(|text| marked_deliveries(client_id, text));
    let metadata = |is_mail, order| {
        Some(CodexHarnessMetadata {
            herdr_mail: Some(is_mail),
            user_input_order: order,
            ..Default::default()
        })
    };
    // The TUI attaches this private marker to the submission itself so a
    // steer can originate from a different client than the active turn.
    if let Some(deliveries) = deliveries {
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
                metadata: metadata(
                    /*is_mail*/ true,
                    if index == 0 { acceptance_order } else { None },
                ),
            })
            .map(bound_model_copy)
            .collect();
    }
    vec![ResponseItemEnvelope {
        item,
        metadata: metadata(/*is_mail*/ false, acceptance_order),
    }]
}

fn bound_model_copy(mut envelope: ResponseItemEnvelope) -> ResponseItemEnvelope {
    // Use the same byte-based token estimate as native pending agent mail.
    // Charge sender and recipient as well as the text, including reach and the marker.
    let budget = approx_bytes_for_tokens(MAX_RETAINED_AGENT_MESSAGE_TOKENS as usize);
    let (text, budget) = match &mut envelope.item {
        ResponseItem::AgentMessage {
            author,
            recipient,
            content,
            ..
        } => {
            let sender_budget = budget.saturating_sub(recipient.len() + TRUNCATED.len());
            if author.len() > sender_budget {
                *author = truncate_middle_with_marker(author, sender_budget, TRUNCATED);
            }
            let [AgentMessageInputContent::InputText { text }] = content.as_mut_slice() else {
                return envelope;
            };
            (text, budget.saturating_sub(author.len() + recipient.len()))
        }
        ResponseItem::Message { content, .. } => {
            let [ContentItem::InputText { text }] = content.as_mut_slice() else {
                return envelope;
            };
            if let Some(deliveries) = herdr_mail::parse(text)
                && deliveries.iter().any(|mail| mail.envelope.len() > budget)
            {
                *text = deliveries
                    .iter()
                    .map(|mail| truncate_middle_with_marker(mail.envelope, budget, TRUNCATED))
                    .collect::<Vec<_>>()
                    .join("\n");
                // A shortened old envelope may no longer parse on the next compaction.
                envelope.metadata.get_or_insert_default().herdr_mail = Some(true);
            }
            return envelope;
        }
        _ => return envelope,
    };
    if text.len() > budget {
        *text = truncate_middle_with_marker(text, budget, TRUNCATED);
    }
    envelope
}

pub(crate) fn is_mail(envelope: &ResponseItemEnvelope, legacy_enabled: bool) -> bool {
    if envelope.has_explicit_retention_pin() {
        return false;
    }
    if let Some(admitted_as_mail) = envelope
        .metadata
        .as_ref()
        .and_then(|metadata| metadata.herdr_mail)
    {
        return admitted_as_mail;
    }
    legacy_enabled
        && !envelope
            .metadata
            .as_ref()
            .is_some_and(|metadata| metadata.client_authored)
        && legacy_text(&envelope.item).is_some_and(|text| herdr_mail::parse(text).is_some())
}

/// Keep complete, unsampled deliveries even if the compactor trimmed its input
/// or consumed the ordinary quote budget. The caller holds the history lock.
pub(crate) fn restore_pending_mail(
    retained: &mut Vec<ResponseItemEnvelope>,
    history: &[ResponseItemEnvelope],
    legacy_enabled: bool,
) {
    let sampled_through = crate::context_manager::sampled_through(history);
    let retained_sequences: std::collections::BTreeSet<_> =
        retained.iter().filter_map(history_sequence).collect();
    let mut pending = history
        .iter()
        .filter(|item| {
            history_sequence(item).is_none_or(|sequence| {
                sequence > sampled_through && !retained_sequences.contains(&sequence)
            }) && is_mail(item, legacy_enabled)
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
        retained.extend(pending.cloned().map(bound_model_copy));
        return;
    };
    let first = first
        .into_iter()
        .chain(retained[checkpoint + 1..].iter().find_map(history_sequence))
        .min();
    let checkpoint = retained.remove(checkpoint);
    let mut merged = Vec::with_capacity(retained.len());
    for item in std::mem::take(retained) {
        while let Some(next) = pending.next_if(|next| {
            history_sequence(next) <= history_sequence(&item) && history_sequence(&item).is_some()
        }) {
            merged.push(bound_model_copy(next.clone()));
        }
        merged.push(item);
    }
    merged.extend(pending.cloned().map(bound_model_copy));
    *retained = crate::compact_pending_input::insert_summary(merged, checkpoint, first);
}

fn history_sequence(item: &ResponseItemEnvelope) -> Option<u64> {
    item.metadata.as_ref()?.history_sequence
}
