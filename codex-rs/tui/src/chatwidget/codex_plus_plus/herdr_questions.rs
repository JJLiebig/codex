//! Keep peer deliveries independent of the human's async question editor.

use super::super::*;
use crate::bottom_pane::RestrictedInputMode;
use crate::codex_plus_plus::herdr_mail;
use crate::terminal_program_status::ProgramStatusKind;
use codex_protocol::user_input::MAX_USER_INPUT_TEXT_CHARS;

#[cfg(test)]
#[path = "herdr_questions_tests.rs"]
mod tests;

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

    // A delivery can already be in flight when the user expands a question.
    // Terminal pastes have no origin metadata. As in the main composer, a
    // standalone envelope is mail. A quoted or mixed paste stays literal.
    pub(in crate::chatwidget) fn protect_question_draft_from_mail(&self, text: &str) -> bool {
        self.in_herdr
            && !self.bottom_pane.has_active_view()
            && !self.blocks_direct_input
            && self
                .bottom_pane
                .questions
                .as_ref()
                .is_some_and(|q| q.unanswered_count() > 0)
            && codex_protocol::codex_plus_plus::herdr_mail::parse(text).is_some()
    }

    // If reconnect drops the trailing keys, the next Enter belongs to the user.
    pub(crate) fn hold_herdr_mail_before_input_drain(&mut self) {
        self.offline_herdr_pastes
            .extend(self.pending_herdr_pastes.drain(..));
    }

    // Otherwise an unfinished paste travels with the editor across a reconnect.
    pub(in crate::chatwidget) fn recover_offline_herdr_pastes(&self, queue: &mut InputQueueState) {
        for text in &self.offline_herdr_pastes {
            queue.recovered_queue = true;
            queue
                .queued_user_messages
                .push_back(UserMessage::from(text.clone()).into());
            queue
                .queued_user_message_history_records
                .push_back(UserMessageHistoryRecord::UserMessageText);
        }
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
