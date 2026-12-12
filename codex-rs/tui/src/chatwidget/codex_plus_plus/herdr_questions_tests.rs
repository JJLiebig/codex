use super::*;
use crate::chatwidget::tests::assert_no_submit_op;
use crate::chatwidget::tests::handle_turn_completed;
use crate::chatwidget::tests::handle_turn_started;
use crate::chatwidget::tests::make_chatwidget_manual;
use crate::chatwidget::tests::next_submit_op;
use crate::chatwidget::tests::render_bottom_popup;
use crate::terminal_program_status::ProgramStatus;
use codex_protocol::items::AsyncUserInputQuestion;
use pretty_assertions::assert_eq;

const MAIL: &str = r#"<hc from="t2">Ready</hc>"#;

impl ChatWidget {
    pub(crate) fn enable_herdr_for_test(&mut self) {
        self.in_herdr = true;
    }

    pub(crate) fn ask_herdr_question_for_test(&mut self) {
        self.enable_herdr_for_test();
        self.add_async_questions(
            "first",
            &[AsyncUserInputQuestion {
                title: "Which way?".into(),
                options: None,
            }],
        );
    }
}

fn ask(chat: &mut ChatWidget) {
    chat.thread_id = Some(ThreadId::new());
    chat.show_welcome_banner = false;
    handle_turn_started(chat, "turn");
    chat.ask_herdr_question_for_test();
}

#[tokio::test]
async fn herdr_question_survives_completion_and_in_flight_peer_paste() {
    let (mut chat, _rx, mut ops) = make_chatwidget_manual(/*model_override*/ None).await;
    ask(&mut chat);
    assert_eq!(chat.desired_program_status(), ProgramStatus::Working);
    chat.handle_key_event(KeyEvent::new(KeyCode::Up, KeyModifiers::ALT));
    chat.handle_paste("left".into());
    handle_turn_completed(&mut chat, "turn", /*duration_ms*/ None);
    assert_eq!(
        chat.desired_program_status(),
        ProgramStatus::Blocked(ProgramStatusKind::Question)
    );
    chat.handle_paste(MAIL.into());
    chat.handle_key_event(KeyEvent::from(KeyCode::Char(',')));
    chat.handle_paste(" please".into());
    chat.handle_key_event(KeyEvent::from(KeyCode::Right));
    assert_no_submit_op(&mut ops);
    chat.handle_key_event(KeyEvent::from(KeyCode::Enter));
    let AppCommand::UserTurn {
        client_user_message_id,
        items,
        ..
    } = next_submit_op(&mut ops)
    else {
        panic!("expected peer mail")
    };
    assert!(herdr_mail::is_marked(&client_user_message_id));
    assert_eq!(
        items,
        vec![UserInput::Text {
            text: MAIL.into(),
            text_elements: vec![]
        }]
    );
    handle_turn_started(&mut chat, "mail");
    assert_eq!(chat.bottom_pane.composer_text(), "");
    chat.handle_key_event(KeyEvent::from(KeyCode::Enter));
    let AppCommand::UserTurn { items, .. } = next_submit_op(&mut ops) else {
        panic!("expected answer")
    };
    let [UserInput::Text { text, .. }] = items.as_slice() else {
        panic!("expected one text answer")
    };
    assert_eq!(
        crate::async_question_reply::display_text(text).as_deref(),
        Some("> Which way?\n\nleft, please")
    );
    assert_eq!(chat.bottom_pane.question_editor().unanswered_count(), 0);
}

#[tokio::test]
async fn herdr_peer_mail_preserves_buffered_human_typing_and_delivery_order() {
    let (mut chat, _rx, mut ops) = make_chatwidget_manual(/*model_override*/ None).await;
    ask(&mut chat);
    chat.bottom_pane.set_disable_paste_burst(/*disabled*/ false);
    chat.handle_key_event(KeyEvent::from(KeyCode::Char('x')));
    assert!(chat.bottom_pane.composer_is_empty());
    let deliveries = [MAIL, "<hc>Second</hc>"];
    for text in deliveries {
        chat.handle_paste(text.into());
    }
    for expected in deliveries {
        chat.handle_key_event(KeyEvent::from(KeyCode::Enter));
        let AppCommand::UserTurn {
            client_user_message_id,
            items,
            ..
        } = next_submit_op(&mut ops)
        else {
            panic!("expected peer mail")
        };
        assert!(herdr_mail::is_marked(&client_user_message_id));
        assert_eq!(
            items,
            vec![UserInput::Text {
                text: expected.to_owned(),
                text_elements: vec![]
            }]
        );
    }
    chat.flush_pending_composer_input();
    assert_eq!(chat.bottom_pane.composer_text(), "x");
    assert_eq!(chat.bottom_pane.question_editor().unanswered_count(), 1);
}

#[tokio::test]
async fn herdr_mail_during_disconnect_recovers_for_review_without_submitting() {
    let (mut chat, mut rx, mut ops) = make_chatwidget_manual(/*model_override*/ None).await;
    ask(&mut chat);
    chat.pause_for_disconnect();
    chat.bottom_pane
        .set_composer_text("/quit".into(), Vec::new(), Vec::new());
    chat.handle_paste(MAIL.into());
    for key in [KeyCode::Null, KeyCode::Enter] {
        chat.handle_restricted_key(KeyEvent::from(key), RestrictedInputMode::Disconnected);
    }
    while let Ok(event) = rx.try_recv() {
        assert!(!matches!(event, AppEvent::Exit(_)));
    }
    assert_eq!(chat.bottom_pane.composer_text(), "/quit");
    assert!(chat.queued_user_message_texts().is_empty());
    assert_eq!(chat.bottom_pane.question_editor().unanswered_count(), 1);
    assert_no_submit_op(&mut ops);

    let input = chat.capture_reconnecting_input();
    let (mut resumed, _rx, mut resumed_ops) = make_chatwidget_manual(/*model_override*/ None).await;
    resumed.in_herdr = true;
    resumed.thread_id = chat.thread_id;
    resumed.restore_reconnected_input(input, &[]);
    assert_eq!(resumed.queued_user_message_texts(), [MAIL]);
    assert_eq!(
        resumed.input_queue.queued_user_messages[0].delivery,
        MessageDelivery::HeldHerdrMail
    );
    assert!(!resumed.maybe_send_next_queued_input());
    assert_eq!(resumed.bottom_pane.question_editor().unanswered_count(), 1);
    assert_no_submit_op(&mut resumed_ops);
}

#[tokio::test]
async fn herdr_input_drain_holds_mail_and_leaves_enter_for_the_user() {
    let (mut chat, _rx, _ops) = make_chatwidget_manual(/*model_override*/ None).await;
    ask(&mut chat);
    assert!(!chat.has_unsent_input());
    chat.handle_paste(MAIL.into());
    assert!(chat.has_unsent_input());
    chat.pause_for_disconnect();
    chat.hold_herdr_mail_before_input_drain();
    assert!(chat.has_unsent_input());
    chat.handle_paste("my draft".into());
    let input = chat.capture_reconnecting_input();
    let (mut resumed, _rx, mut ops) = make_chatwidget_manual(/*model_override*/ None).await;
    resumed.in_herdr = true;
    resumed.thread_id = chat.thread_id;
    resumed.restore_reconnected_input(input, &[]);
    assert_eq!(resumed.queued_user_message_texts(), [MAIL]);
    assert!(!resumed.maybe_send_next_queued_input());
    assert_no_submit_op(&mut ops);
    resumed.handle_key_event(KeyEvent::from(KeyCode::Enter));
    let AppCommand::UserTurn { items, .. } = next_submit_op(&mut ops) else {
        panic!("expected human draft")
    };
    assert_eq!(
        items,
        vec![UserInput::Text {
            text: "my draft".into(),
            text_elements: vec![]
        }]
    );
}

#[tokio::test]
async fn herdr_reconnect_between_paste_and_enter_preserves_a_quoted_answer() {
    let (mut chat, _rx, mut ops) = make_chatwidget_manual(/*model_override*/ None).await;
    ask(&mut chat);
    chat.handle_key_event(KeyEvent::new(KeyCode::Up, KeyModifiers::ALT));
    chat.handle_paste(format!("> {MAIL}"));
    chat.handle_paste(MAIL.into());
    chat.pause_for_disconnect();
    let input = chat.capture_reconnecting_input();
    assert_no_submit_op(&mut ops);

    let (mut resumed, _rx, mut ops) = make_chatwidget_manual(/*model_override*/ None).await;
    resumed.in_herdr = true;
    resumed.thread_id = chat.thread_id;
    resumed.restore_reconnected_input(input, &[]);
    assert_no_submit_op(&mut ops);
    resumed.handle_key_event(KeyEvent::from(KeyCode::Enter));
    let AppCommand::UserTurn {
        client_user_message_id,
        ..
    } = next_submit_op(&mut ops)
    else {
        panic!("expected peer mail")
    };
    assert!(herdr_mail::is_marked(&client_user_message_id));
    assert_eq!(resumed.bottom_pane.question_editor().unanswered_count(), 1);
    handle_turn_started(&mut resumed, "mail");
    resumed.handle_key_event(KeyEvent::from(KeyCode::Enter));
    let AppCommand::UserTurn { items, .. } = next_submit_op(&mut ops) else {
        panic!("expected answer")
    };
    let [UserInput::Text { text, .. }] = items.as_slice() else {
        panic!("expected one text answer")
    };
    assert_eq!(
        crate::async_question_reply::display_text(text),
        Some(format!("> Which way?\n\n> {MAIL}"))
    );
}

#[tokio::test]
async fn herdr_mail_cannot_accept_a_new_approval() {
    for answered in [true, false] {
        let (mut chat, mut rx, mut ops) = make_chatwidget_manual(/*model_override*/ None).await;
        ask(&mut chat);
        if answered {
            chat.handle_key_event(KeyEvent::new(KeyCode::Up, KeyModifiers::ALT));
            chat.handle_paste("left".into());
            chat.handle_key_event(KeyEvent::from(KeyCode::Enter));
            let _answer = next_submit_op(&mut ops);
            assert_eq!(chat.bottom_pane.question_editor().unanswered_count(), 0);
        }
        chat.handle_exec_approval_now(ExecApprovalRequestEvent {
            kind: Default::default(),
            call_id: "call".into(),
            approval_id: None,
            turn_id: "turn".into(),
            environment_id: None,
            command: vec!["echo".into(), "hello".into()],
            cwd: AbsolutePathBuf::current_dir().unwrap(),
            reason: None,
            network_approval_context: None,
            proposed_execpolicy_amendment: None,
            proposed_network_policy_amendments: None,
            additional_permissions: None,
            available_decisions: None,
        });
        let approval = ProgramStatus::Blocked(ProgramStatusKind::Permission);
        assert_eq!(chat.desired_program_status(), approval);
        assert!(chat.intercept_blocked_herdr_input(
            &TuiEvent::Paste(MAIL.into()),
            /*app_owns_input*/ false
        ));
        for key in [KeyCode::Right, KeyCode::Enter] {
            assert!(chat.intercept_blocked_herdr_input(
                &TuiEvent::Key(KeyEvent::from(key)),
                /*app_owns_input*/ false
            ));
        }
        assert_eq!(chat.desired_program_status(), approval);
        assert_eq!(chat.queued_user_message_texts(), [MAIL]);
        assert!(!chat.maybe_send_next_queued_input());
        assert_no_submit_op(&mut ops);
        while let Ok(event) = rx.try_recv() {
            assert!(!matches!(event, AppEvent::SubmitThreadOp { .. }));
        }
    }
}

#[tokio::test]
async fn held_herdr_mail_keeps_the_plan_implementation_prompt_available() {
    let (mut chat, _rx, _ops) = make_chatwidget_manual(Some("gpt-5")).await;
    chat.enable_herdr_for_test();
    chat.set_feature_enabled(Feature::CollaborationModes, /*enabled*/ true);
    chat.set_collaboration_mask(
        collaboration_modes::mask_for_kind(chat.model_catalog.as_ref(), ModeKind::Plan).unwrap(),
    );
    chat.on_task_started();
    chat.on_plan_delta("- Step 1".into());
    chat.on_plan_item_completed("- Step 1".into());
    assert!(chat.intercept_blocked_herdr_input(
        &TuiEvent::Paste(MAIL.into()),
        /*app_owns_input*/ true
    ));
    assert!(chat.intercept_blocked_herdr_input(
        &TuiEvent::Key(KeyCode::Enter.into()),
        /*app_owns_input*/ true
    ));
    chat.on_task_complete(
        /*last_agent_message*/ None, /*completion*/ None, /*from_replay*/ false,
    );
    assert!(render_bottom_popup(&chat, /*width*/ 80).contains(PLAN_IMPLEMENTATION_TITLE));
    assert_eq!(chat.queued_user_message_texts(), [MAIL]);
}

#[tokio::test]
async fn held_herdr_mail_does_not_block_earlier_or_later_human_follow_ups() {
    let (mut chat, _rx, mut ops) = make_chatwidget_manual(/*model_override*/ None).await;
    chat.thread_id = Some(ThreadId::new());
    chat.enable_herdr_for_test();
    handle_turn_started(&mut chat, "turn");
    chat.queue_user_message(UserMessage::from("first"));
    assert!(chat.intercept_blocked_herdr_input(
        &TuiEvent::Paste(MAIL.into()),
        /*app_owns_input*/ true
    ));
    assert!(chat.intercept_blocked_herdr_input(
        &TuiEvent::Key(KeyEvent::from(KeyCode::Enter)),
        /*app_owns_input*/ true
    ));
    chat.queue_user_message(UserMessage::from("second"));
    for (turn, expected) in [("turn", "first"), ("first", "second")] {
        handle_turn_completed(&mut chat, turn, /*duration_ms*/ None);
        let AppCommand::UserTurn { items, .. } = next_submit_op(&mut ops) else {
            panic!("expected human follow-up")
        };
        assert_eq!(
            items,
            vec![UserInput::Text {
                text: expected.into(),
                text_elements: vec![]
            }]
        );
        handle_turn_started(&mut chat, expected);
    }
    handle_turn_completed(&mut chat, "second", /*duration_ms*/ None);
    assert_no_submit_op(&mut ops);
    assert_eq!(chat.pop_latest_queued_composer_state().unwrap().text, MAIL);
}

#[tokio::test]
async fn herdr_mail_waits_if_setup_locks_the_composer_during_delivery() {
    let (mut chat, _rx, mut ops) = make_chatwidget_manual(/*model_override*/ None).await;
    ask(&mut chat);
    chat.handle_paste(MAIL.into());
    chat.show_windows_sandbox_setup_status();
    chat.handle_key_event(KeyEvent::from(KeyCode::Enter));
    assert_eq!(chat.queued_user_message_texts(), [MAIL]);
    assert!(!chat.maybe_send_next_queued_input());
    assert_no_submit_op(&mut ops);
}

#[tokio::test]
async fn herdr_navigation_keeps_mail_with_its_conversation_and_keys_with_the_terminal() {
    let (mut chat, _rx, mut ops) = make_chatwidget_manual(/*model_override*/ None).await;
    ask(&mut chat);
    chat.handle_paste("my draft".into());
    chat.handle_paste(MAIL.into());
    let saved = chat.capture_thread_input_state();
    let (mut other, _rx, mut other_ops) = make_chatwidget_manual(/*model_override*/ None).await;
    other.inherit_herdr_submit_keys(&mut chat);
    assert!(!other.has_unsent_input());
    assert!(other.intercept_blocked_herdr_input(
        &TuiEvent::Key(KeyEvent::from(KeyCode::Enter)),
        /*app_owns_input*/ false
    ));
    assert_no_submit_op(&mut other_ops);
    chat.inherit_herdr_submit_keys(&mut other);
    assert_eq!(chat.queued_user_message_texts(), [MAIL]);
    chat.handle_key_event(KeyEvent::from(KeyCode::Enter));
    let AppCommand::UserTurn { items, .. } = next_submit_op(&mut ops) else {
        panic!("expected human draft")
    };
    assert_eq!(
        items,
        vec![UserInput::Text {
            text: "my draft".into(),
            text_elements: vec![]
        }]
    );
    other.restore_reconnected_input(saved, &[]);
    assert_eq!(other.queued_user_message_texts(), [MAIL]);
    assert!(!other.maybe_send_next_queued_input());
}

#[tokio::test]
async fn herdr_question_toggles_apply_independently_on_queue_and_delivery() {
    for keep_on_message in [false, true] {
        for keep_on_turn_completion in [false, true] {
            let (mut chat, _rx, mut ops) = make_chatwidget_manual(/*model_override*/ None).await;
            ask(&mut chat);
            chat.config.codex_plus_plus_herdr_questions = codex_config::HerdrQuestions {
                keep_on_message,
                keep_on_turn_completion,
            };
            chat.queue_user_message(UserMessage::from(MAIL.to_owned()));
            assert_eq!(
                chat.bottom_pane.question_editor().unanswered_count(),
                usize::from(keep_on_message)
            );
            assert_no_submit_op(&mut ops);
            handle_turn_completed(&mut chat, "turn", /*duration_ms*/ None);
            let AppCommand::UserTurn {
                client_user_message_id,
                ..
            } = next_submit_op(&mut ops)
            else {
                panic!("expected queued mail")
            };
            assert!(herdr_mail::is_marked(&client_user_message_id));
            assert_eq!(
                chat.bottom_pane.question_editor().unanswered_count(),
                usize::from(keep_on_message && keep_on_turn_completion)
            );
        }
    }
}

#[tokio::test]
async fn herdr_question_survives_direct_steer_only_with_peer_retention_enabled() {
    for keep in [false, true] {
        let (mut chat, _rx, mut ops) = make_chatwidget_manual(/*model_override*/ None).await;
        ask(&mut chat);
        chat.config.codex_plus_plus_herdr_questions.keep_on_message = keep;
        chat.handle_paste(MAIL.into());
        chat.handle_key_event(KeyEvent::from(KeyCode::Enter));
        let AppCommand::UserTurn {
            client_user_message_id,
            ..
        } = next_submit_op(&mut ops)
        else {
            panic!("expected peer steer")
        };
        assert!(herdr_mail::is_marked(&client_user_message_id));
        assert_eq!(
            chat.bottom_pane.question_editor().unanswered_count(),
            usize::from(keep)
        );
    }
}

#[tokio::test]
async fn herdr_completed_question_remains_answerable_until_a_human_follow_up() {
    let (mut chat, _rx, mut ops) = make_chatwidget_manual(/*model_override*/ None).await;
    ask(&mut chat);
    handle_turn_completed(&mut chat, "turn", /*duration_ms*/ None);
    assert_ne!(
        chat.desired_program_status(),
        ProgramStatus::Blocked(ProgramStatusKind::Question)
    );
    insta::assert_snapshot!(
        "herdr_question_after_completion",
        render_bottom_popup(&chat, /*width*/ 80)
            .lines()
            .take(2)
            .collect::<Vec<_>>()
            .join("\n")
    );
    chat.handle_paste(format!("Review this {MAIL}"));
    chat.handle_key_event(KeyEvent::from(KeyCode::Enter));
    let AppCommand::UserTurn {
        client_user_message_id,
        ..
    } = next_submit_op(&mut ops)
    else {
        panic!("expected follow-up")
    };
    assert!(!herdr_mail::is_marked(&client_user_message_id));
    assert_eq!(chat.bottom_pane.question_editor().unanswered_count(), 0);
}
