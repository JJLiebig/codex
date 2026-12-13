//! Confirm Unix job suspension before releasing the terminal.
use std::sync::Arc;
use std::sync::Mutex;
use std::sync::PoisonError;
use std::time::Instant;

use crossterm::event::Event;
use crossterm::event::KeyCode;
use crossterm::event::KeyEventKind;
use ratatui::text::Line;
use ratatui::widgets::Clear;
use ratatui::widgets::Widget;

use crate::bottom_pane::QUIT_SHORTCUT_TIMEOUT;
use crate::custom_terminal::Frame;
use crate::key_hint;
use crate::tui::FrameRequester;
use crate::tui::job_control::SUSPEND_KEY;

#[derive(Clone, Default)]
pub(in crate::tui) struct Confirmation(Arc<Mutex<Option<Instant>>>);

#[derive(Debug, PartialEq, Eq)]
pub(in crate::tui) enum Action {
    Forward,
    Ignore,
    Hint,
    Suspend,
}

impl Confirmation {
    pub(in crate::tui) fn observe(&self, event: &Event, now: Instant) -> Action {
        match event {
            Event::Key(key)
                if key_hint::normalize_key_parts(key.code, key.modifiers)
                    == SUSPEND_KEY.parts() =>
            {
                if key.kind != KeyEventKind::Press {
                    return Action::Ignore;
                }
                let mut deadline = self.0.lock().unwrap_or_else(PoisonError::into_inner);
                if deadline.take().is_some_and(|until| now < until) {
                    return Action::Suspend;
                }
                *deadline = Some(now + QUIT_SHORTCUT_TIMEOUT);
                return Action::Hint;
            }
            Event::Key(key)
                if key.kind == KeyEventKind::Release
                    || matches!(key.code, KeyCode::Modifier(_)) => {}
            Event::Key(_) | Event::Paste(_) | Event::FocusLost => {
                self.0.lock().unwrap_or_else(PoisonError::into_inner).take();
            }
            _ => {}
        }
        Action::Forward
    }

    pub(in crate::tui) fn paint(&self, frame: &mut Frame, requester: &FrameRequester) {
        let Some(until) = *self.0.lock().unwrap_or_else(PoisonError::into_inner) else {
            return;
        };
        let Some(remaining) = until.checked_duration_since(Instant::now()) else {
            return;
        };
        requester.schedule_frame_in(remaining);
        let Some(row) = frame.area().rows().next_back() else {
            return;
        };
        let mut hint = Line::from("Press ");
        hint.extend(key_hint::key_label_spans("Ctrl+Z"));
        hint.push_span(" again to suspend.");
        if frame
            .cursor_position
            .is_some_and(|cursor| row.contains(cursor))
        {
            frame.cursor_position = None;
        }
        Clear.render(row, frame.buffer);
        hint.render(row, frame.buffer);
    }
}

pub(in crate::tui) const NOTICE: &str = "\r\nCodex suspended. Run fg to resume.\r\n";

#[cfg(test)]
#[path = "suspend_tests.rs"]
mod tests;
