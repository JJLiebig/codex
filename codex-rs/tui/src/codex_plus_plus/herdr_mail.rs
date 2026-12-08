use codex_app_server_protocol::UserInput;
use codex_protocol::codex_plus_plus::herdr_mail;

pub(crate) fn client_version() -> String {
    let version = crate::version::codex_cli_version();
    if herdr_mail::in_herdr() {
        format!("{version}{}", herdr_mail::CLIENT_VERSION_SUFFIX)
    } else {
        version.to_string()
    }
}

pub(crate) fn client_message_id(items: &[UserInput], plain_prompt: bool) -> String {
    let id = uuid::Uuid::new_v4();
    if plain_prompt
        && herdr_mail::in_herdr()
        && matches!(items, [UserInput::Text { text, text_elements }]
            if text_elements.is_empty() && herdr_mail::parse(text).is_some())
    {
        format!("{}{id}", herdr_mail::CLIENT_ID_PREFIX)
    } else {
        id.to_string()
    }
}

pub(crate) fn is_marked(client_id: &str) -> bool {
    client_id.starts_with(herdr_mail::CLIENT_ID_PREFIX)
}

pub(crate) fn separate_queued_submission(message: &crate::chatwidget::UserMessage) -> bool {
    herdr_mail::in_herdr()
        && message.text_elements.is_empty()
        && message.local_images.is_empty()
        && message.remote_image_urls.is_empty()
        && message.mention_bindings.is_empty()
        && herdr_mail::parse(&message.text).is_some()
}

pub(crate) fn display_text(text: &str, client_id: Option<&str>) -> Option<String> {
    if !client_id.is_some_and(is_marked) {
        return None;
    }
    let deliveries = herdr_mail::parse(text)?;
    Some(
        deliveries
            .into_iter()
            .map(|delivery| {
                let heading = match delivery.reach {
                    Some(reach) => format!("Herdr · {} · {reach}", delivery.sender),
                    None if delivery.sender == "Herdr" => "Herdr".to_owned(),
                    None => format!("Herdr · {}", delivery.sender),
                };
                format!("{heading}\n{}", delivery.body)
            })
            .collect::<Vec<_>>()
            .join("\n\n"),
    )
}
