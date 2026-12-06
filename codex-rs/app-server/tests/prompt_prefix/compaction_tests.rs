use anyhow::Result;
use app_test_support::MockResponsesConfig;
use app_test_support::TestAppServer;
use codex_app_server_protocol::ThreadCompactStartParams;
use codex_app_server_protocol::ThreadCompactStartResponse;
use codex_app_server_protocol::ThreadStartParams;
use codex_app_server_protocol::TurnCompletedNotification;
use codex_app_server_protocol::TurnStartParams;
use codex_app_server_protocol::TurnStatus;
use codex_app_server_protocol::UserInput;
use codex_features::Feature;
use core_test_support::responses;
use pretty_assertions::assert_eq;
use serde_json::Value;
use serde_json::json;
use std::time::Duration;
use tempfile::TempDir;
use tokio::time::timeout;

#[tokio::test]
async fn native_developer_instructions_keep_compaction_prefix() -> Result<()> {
    const GUIDANCE: &str = "Verify the outcome before reporting completion.";
    const USER_PROMPT: &str = "Check the outgoing inference prefix.";
    let server = responses::start_mock_server().await;
    let codex_home = TempDir::new()?;
    let catalog_path = codex_home.path().join("models.json");
    let catalog = codex_models_manager::bundled_models_response()?;
    std::fs::write(&catalog_path, serde_json::to_vec(&catalog)?)?;
    MockResponsesConfig::new(&server.uri())
        .with_model("gpt-6.2-sol")
        .with_root_config(&format!(
            "model_catalog_json = {}",
            serde_json::to_string(&catalog_path)?,
        ))
        .enable_feature(Feature::IncrementalTools)
        .with_provider_config("capabilities.remote_compaction = \"v2\"")
        .write(codex_home.path())?;
    let mut app = TestAppServer::builder()
        .with_codex_home(codex_home.path())
        .without_managed_config()
        .build_initialized()
        .await?;
    let thread = app
        .start_thread(ThreadStartParams {
            developer_instructions: Some(GUIDANCE.into()),
            ..Default::default()
        })
        .await?
        .thread;
    let mock = responses::mount_sse_sequence(
        &server,
        vec![
            responses::sse(vec![
                responses::ev_assistant_message("sample", "Done"),
                responses::ev_completed("sample"),
            ]),
            responses::sse(vec![
                json!({
                    "type": "response.output_item.done",
                    "item": {
                        "type": "compaction",
                        "encrypted_content": "NATIVE_GUIDANCE_CHECKPOINT",
                    }
                }),
                responses::ev_completed("compact"),
            ]),
            responses::sse(vec![
                responses::ev_assistant_message("followup", "Done"),
                responses::ev_completed("followup"),
            ]),
        ],
    )
    .await;
    let turn = |text: &str| TurnStartParams {
        thread_id: thread.id.clone(),
        input: vec![UserInput::Text {
            text: text.into(),
            text_elements: vec![],
        }],
        ..Default::default()
    };
    let completed = app
        .start_turn_and_wait_for_completion(turn(USER_PROMPT))
        .await?;
    assert_eq!(completed.turn.status, TurnStatus::Completed);

    app.clear_message_buffer();
    let id = app
        .send_thread_compact_start_request(ThreadCompactStartParams {
            thread_id: thread.id.clone(),
        })
        .await?;
    let _: ThreadCompactStartResponse =
        timeout(Duration::from_secs(/*secs*/ 30), app.read_response(id)).await??;
    let completed: TurnCompletedNotification = timeout(
        Duration::from_secs(/*secs*/ 30),
        app.read_notification("turn/completed"),
    )
    .await??;
    assert_eq!(completed.thread_id, thread.id);
    assert_eq!(completed.turn.status, TurnStatus::Completed);

    let completed = app
        .start_turn_and_wait_for_completion(turn("Continue after compaction."))
        .await?;
    assert_eq!(completed.turn.status, TurnStatus::Completed);

    let requests = mock.requests();
    let [sample, compact, followup] = requests.as_slice() else {
        panic!(
            "expected sampling, compaction and follow-up requests, got {}",
            requests.len()
        );
    };
    let sample_input = sample.input();
    let compact_input = compact.input();
    let followup_input = followup.input();
    let user_index = sample_input
        .iter()
        .position(|item| item["role"] == "user" && has_text(item, USER_PROMPT))
        .expect("sampled user message");
    assert!(
        sample_input
            .iter()
            .any(|item| item["type"] == "additional_tools")
    );
    assert!(
        compact_input
            .iter()
            .any(|item| item["type"] == "compaction_trigger")
    );
    assert_eq!(&compact_input[..=user_index], &sample_input[..=user_index]);
    let sampling_body = sample.body_json();
    let compact_body = compact.body_json();
    for key in ["tools", "parallel_tool_calls", "text"] {
        assert_eq!(
            compact_body[key], sampling_body[key],
            "prefix setting {key}"
        );
    }
    for input in [&sample_input, &compact_input, &followup_input] {
        assert_eq!(
            input
                .iter()
                .filter(|item| { item["role"] == "developer" && has_text(item, GUIDANCE) })
                .count(),
            1
        );
    }
    assert!(followup_input.iter().any(|item| {
        item["type"] == "compaction" && item["encrypted_content"] == "NATIVE_GUIDANCE_CHECKPOINT"
    }));
    Ok(())
}

fn has_text(item: &Value, expected: &str) -> bool {
    item["content"].as_array().is_some_and(|parts| {
        parts
            .iter()
            .any(|part| part["text"].as_str() == Some(expected))
    })
}
