use std::collections::BTreeMap;
use std::collections::BTreeSet;

use codex_history::CodexHarnessMetadata;
use codex_history::ResponseItemEnvelope;
use codex_protocol::ResponseItemId;
use codex_protocol::codex_plus_plus::herdr_mail;
use codex_protocol::models::AgentMessageInputContent;
use codex_protocol::models::ContentItem;
use codex_protocol::models::ResponseItem;
use codex_user_input::ResolvedUserInput;
use codex_utils_string::approx_bytes_for_tokens;
use codex_utils_string::truncate_middle_with_marker;

use crate::compact_pending_input::MAX_RETAINED_AGENT_MESSAGE_TOKENS;

const TRUNCATED: &str = "…Herdr mail truncated…";
const MODEL_COPY_BUDGET: usize =
    approx_bytes_for_tokens(MAX_RETAINED_AGENT_MESSAGE_TOKENS as usize);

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
    let metadata = CodexHarnessMetadata {
        herdr_mail: Some(false),
        user_input_order: acceptance_order,
        ..Default::default()
    };
    // The TUI attaches this private marker to the submission itself so a
    // steer can originate from a different client than the active turn.
    if let Some(deliveries) = deliveries {
        return agent_model_items(deliveries, metadata, item.id().cloned());
    }
    vec![ResponseItemEnvelope {
        item,
        metadata: Some(metadata),
    }]
}

fn agent_model_items(
    deliveries: Vec<herdr_mail::Delivery<'_>>,
    mut first_metadata: CodexHarnessMetadata,
    mut first_id: Option<ResponseItemId>,
) -> Vec<ResponseItemEnvelope> {
    let mail_metadata = CodexHarnessMetadata {
        herdr_mail: Some(true),
        ..Default::default()
    };
    first_metadata.herdr_mail = Some(true);
    let metadata = std::iter::once(first_metadata).chain(std::iter::repeat(mail_metadata));
    // Use the same byte-based token estimate as native pending agent mail.
    // Charge sender and recipient as well as the text, including reach and the marker.
    let available = MODEL_COPY_BUDGET - herdr_mail::RECIPIENT.len();
    deliveries
        .into_iter()
        .zip(metadata)
        .map(|(delivery, metadata)| {
            let author = truncate_middle_with_marker(
                delivery.sender,
                available - TRUNCATED.len(),
                TRUNCATED,
            );
            let text = match delivery.reach {
                Some(reach) => format!("{reach}\n{}", delivery.body),
                None => delivery.body.to_owned(),
            };
            let text = truncate_middle_with_marker(&text, available - author.len(), TRUNCATED);
            ResponseItemEnvelope {
                item: ResponseItem::AgentMessage {
                    id: first_id.take(),
                    author,
                    recipient: herdr_mail::RECIPIENT.to_owned(),
                    content: vec![AgentMessageInputContent::InputText { text }],
                    internal_chat_message_metadata_passthrough: None,
                },
                metadata: Some(metadata),
            }
        })
        .collect()
}

fn restored_model_items(envelope: &ResponseItemEnvelope) -> Vec<ResponseItemEnvelope> {
    // The old transcript stays intact. A replacement checkpoint is the first
    // place an oversized legacy item may become separate native deliveries.
    if let Some(text) = legacy_text(&envelope.item)
        && text.len() > MODEL_COPY_BUDGET
        && let Some(deliveries) = herdr_mail::parse(text)
    {
        return agent_model_items(
            deliveries,
            envelope.metadata.clone().unwrap_or_default(),
            /*first_id*/ None,
        );
    }
    vec![envelope.clone()]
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
    let retained_sequences: BTreeSet<_> = retained.iter().filter_map(history_sequence).collect();
    let mut pending = history
        .iter()
        .enumerate()
        .filter(|(_, item)| {
            history_sequence(item).is_none_or(|sequence| {
                sequence > sampled_through && !retained_sequences.contains(&sequence)
            }) && is_mail(item, legacy_enabled)
        })
        .peekable();
    if pending.peek().is_none() {
        return;
    }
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
        retained.extend(pending.flat_map(|(_, item)| restored_model_items(item)));
        return;
    };
    // Sampling sequences identify source items. Their numeric order can differ
    // from history order when a checkpoint split a pending legacy batch.
    let source_positions: BTreeMap<_, _> = history
        .iter()
        .enumerate()
        .filter_map(|(position, item)| Some((history_sequence(item)?, position)))
        .collect();
    let mut summary = Some(retained.remove(checkpoint));
    let mut merged = Vec::with_capacity(retained.len());
    for (index, item) in std::mem::take(retained).into_iter().enumerate() {
        if index == checkpoint {
            merged.extend(summary.take());
        }
        let position = history_sequence(&item).and_then(|sequence| source_positions.get(&sequence));
        while let Some((_, next)) =
            pending.next_if(|(next, _)| position.is_some_and(|position| next < position))
        {
            merged.extend(summary.take());
            merged.extend(restored_model_items(next));
        }
        merged.push(item);
    }
    merged.extend(summary);
    merged.extend(pending.flat_map(|(_, item)| restored_model_items(item)));
    *retained = merged;
}

fn history_sequence(item: &ResponseItemEnvelope) -> Option<u64> {
    item.metadata.as_ref()?.history_sequence
}
