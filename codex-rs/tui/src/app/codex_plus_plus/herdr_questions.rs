use super::App;
use super::TuiEvent;
use super::sidebar::PaneFocus;

impl App {
    pub(super) fn intercept_blocked_herdr_input(&mut self, event: &TuiEvent) -> bool {
        if !matches!(event, TuiEvent::Key(_) | TuiEvent::Paste(_)) {
            return false;
        }
        let app_owns_input = self.overlay_owns_input()
            || self.sidebar().is_some_and(|pane| pane.close.is_some())
            || self.panel_focus() == Some(PaneFocus::Sidebar)
            || self.backtrack.primed
            || self.agents_overview_has_focus();
        self.chat_widget
            .intercept_blocked_herdr_input(event, app_owns_input)
    }
}
