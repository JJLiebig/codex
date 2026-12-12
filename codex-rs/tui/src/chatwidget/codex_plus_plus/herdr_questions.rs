//! Keep peer deliveries independent of the human's async question editor.

use super::super::*;
use crate::bottom_pane::RestrictedInputMode;
use crate::codex_plus_plus::herdr_mail;
use crate::terminal_program_status::ProgramStatusKind;
use crate::tui::TuiEvent;
use codex_protocol::user_input::MAX_USER_INPUT_TEXT_CHARS;

#[cfg(test)]
#[path = "herdr_questions_tests.rs"]
mod tests;

impl InputQueueState {
    pub(in crate::chatwidget) fn next_automatic_follow_up(&self) -> Option<usize> {
        self.queued_user_messages
            .iter()
            .position(|row| row.delivery != MessageDelivery::HeldHerdrMail)
    }

    pub(in crate::chatwidget) fn has_automatic_follow_up(&self) -> bool {
        !self.rejected_steers_queue.is_empty() || self.next_automatic_follow_up().is_some()
    }
}

impl ChatWidget {
    pub(in crate::chatwidget) fn keep_questions_after_turn(&self) -> bool {
        self.in_herdr
            && self
                .config
                .codex_plus_plus_herdr_questions
                .keep_on_turn_completion
    }

    pub(in crate::chatwidget) fn keep_questions_for_mail(&self, herdr_delivery: bool) -> bool {
        herdr_delivery && self.config.codex_plus_plus_herdr_questions.keep_on_message
    }

    pub(in crate::chatwidget) fn keep_questions_for_queued_mail(
        &self,
        message: &UserMessage,
        source: UserMessageSource,
        history: &UserMessageHistoryRecord,
    ) -> bool {
        self.in_herdr
            && self.config.codex_plus_plus_herdr_questions.keep_on_message
            && matches!(
                source,
                UserMessageSource::Prompt | UserMessageSource::DirectEnter
            )
            && *history == UserMessageHistoryRecord::UserMessageText
            && herdr_mail::is_plain_delivery(message)
    }

    pub(in crate::chatwidget) fn question_aware_blocked_kind(&self) -> Option<ProgramStatusKind> {
        // Herdr withholds mail from blocked terminals. A retained question in the
        // footer must not indefinitely block delivery after the turn finishes.
        if self.in_herdr
            && (self.config.codex_plus_plus_herdr_questions.keep_on_message
                || (self.keep_questions_after_turn() && !self.is_user_turn_pending_or_running()))
            && self
                .bottom_pane
                .questions
                .as_ref()
                .is_some_and(|q| !q.expanded)
        {
            return self.bottom_pane.modal_blocked_kind();
        }
        self.bottom_pane.program_status_blocked_kind()
    }

    fn herdr_input_blocked(&self) -> bool {
        self.bottom_pane.has_active_view()
            || self.bottom_pane.modal_blocked_kind().is_some()
            || !self.bottom_pane.composer_input_enabled()
            || self.blocks_direct_input
            || self.is_read_only_view()
            || self.has_provider_error()
    }

    // A question can be answered while a delivery is in flight. Once a modal
    // owns input, pair the entire delivery regardless of the question state.
    pub(crate) fn intercept_blocked_herdr_input(
        &mut self,
        event: &TuiEvent,
        app_owns_input: bool,
    ) -> bool {
        if !self.in_herdr && self.pending_herdr_pastes.is_empty() {
            return false;
        }
        let blocked = app_owns_input || self.herdr_input_blocked();
        // A new input owner holds all in-flight deliveries in arrival order.
        // Leave their slots in place until the matching keys have arrived.
        if blocked && self.pending_herdr_pastes.iter().any(Option::is_some) {
            for text in self
                .pending_herdr_pastes
                .iter_mut()
                .filter_map(Option::take)
            {
                Self::hold_mail(&mut self.input_queue, text);
            }
            self.refresh_pending_input_preview();
        }
        match event {
            TuiEvent::Paste(text) if blocked && self.in_herdr => {
                let text = text.replace("\r\n", "\n").replace('\r', "\n");
                if codex_protocol::codex_plus_plus::herdr_mail::parse(&text).is_none() {
                    return false;
                }
                Self::hold_mail(&mut self.input_queue, text);
                self.refresh_pending_input_preview();
                self.pending_herdr_pastes.push_back(None);
                true
            }
            TuiEvent::Key(key) if matches!(self.pending_herdr_pastes.front(), Some(None)) => {
                self.handle_herdr_paste_key(*key, /*restriction*/ None)
            }
            _ => false,
        }
    }

    // Terminal pastes have no origin metadata. As in the main composer, a
    // standalone envelope is mail. A quoted or mixed paste stays literal.
    pub(in crate::chatwidget) fn stage_herdr_paste(&mut self, text: &str) -> bool {
        if !self.in_herdr
            || !self
                .bottom_pane
                .questions
                .as_ref()
                .is_some_and(|q| q.unanswered_count() > 0)
            || codex_protocol::codex_plus_plus::herdr_mail::parse(text).is_none()
        {
            return false;
        }
        self.pending_herdr_pastes.push_back(Some(text.to_owned()));
        true
    }

    fn hold_mail(queue: &mut InputQueueState, text: String) {
        queue.queued_user_messages.push_back(QueuedUserMessage {
            delivery: MessageDelivery::HeldHerdrMail,
            ..QueuedUserMessage::from(UserMessage::from(text))
        });
        queue
            .queued_user_message_history_records
            .push_back(UserMessageHistoryRecord::UserMessageText);
    }

    pub(in crate::chatwidget) fn unsent_herdr_mail(&self) -> impl Iterator<Item = &String> {
        self.offline_herdr_pastes
            .iter()
            .chain(self.pending_herdr_pastes.iter().flatten())
    }

    // A draft snapshot can be reopened in a different terminal context.
    pub(in crate::chatwidget) fn recover_herdr_pastes(&self, queue: &mut InputQueueState) {
        for text in self.unsent_herdr_mail() {
            Self::hold_mail(queue, text.clone());
        }
    }

    // Only a same-target reconnect keeps the original terminal input stream.
    pub(crate) fn capture_reconnecting_input(&mut self) -> Option<ThreadInputState> {
        let pending = std::mem::take(&mut self.pending_herdr_pastes);
        let mut input = self.capture_thread_input_state()?;
        input.pending_herdr_pastes = pending;
        Some(input)
    }

    pub(crate) fn hold_herdr_mail_before_input_drain(&mut self) {
        self.offline_herdr_pastes
            .extend(self.pending_herdr_pastes.drain(..).flatten());
    }

    // Mail stays with the departing conversation. Its trailing keys still
    // belong to the terminal, even when the new conversation has a modal.
    pub(crate) fn inherit_herdr_submit_keys(&mut self, previous: &mut Self) {
        if previous.pending_herdr_pastes.is_empty() {
            return;
        }
        for paste in previous.pending_herdr_pastes.drain(..) {
            if let Some(text) = paste {
                Self::hold_mail(&mut previous.input_queue, text);
            }
            self.pending_herdr_pastes.push_back(None);
        }
        previous.refresh_pending_input_preview();
    }

    pub(in crate::chatwidget) fn handle_herdr_paste_key(
        &mut self,
        key: KeyEvent,
        restriction: Option<RestrictedInputMode>,
    ) -> bool {
        if self.pending_herdr_pastes.is_empty() || key.kind != KeyEventKind::Press {
            return false;
        }
        // Windows Herdr can send Right before Enter to end a paste burst.
        if key_hint::plain(KeyCode::Right).is_press(key) {
            return true;
        }
        // Intervening human edits still belong to the focused composer.
        if !key_hint::plain(KeyCode::Enter).is_press(key)
            && !key_hint::plain(KeyCode::Tab).is_press(key)
        {
            return false;
        }
        let Some(text) = self.pending_herdr_pastes.pop_front() else {
            return false;
        };
        let Some(text) = text else {
            return true;
        };
        // This path bypasses the composer's normal length check.
        let actual_chars = text.chars().count();
        if actual_chars > MAX_USER_INPUT_TEXT_CHARS {
            self.add_error_message(format!(
                "Message exceeds the maximum length of {MAX_USER_INPUT_TEXT_CHARS} characters ({actual_chars} provided)."
            ));
            return true;
        }
        if restriction.is_some() {
            self.offline_herdr_pastes.push(text);
            return true;
        }
        if self.herdr_input_blocked() {
            Self::hold_mail(&mut self.input_queue, text);
            self.refresh_pending_input_preview();
            return true;
        }
        let message = UserMessage::from(text);
        if key.code == KeyCode::Tab
            || !self.can_submit_prompt_now()
            || self.only_user_shell_commands_running()
        {
            self.queue_user_message(message);
        } else {
            self.submit_prompt(message, UserMessageSource::DirectEnter);
        }
        true
    }
}
