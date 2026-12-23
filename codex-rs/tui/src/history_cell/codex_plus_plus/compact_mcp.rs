use super::ActiveMcpCalls;
use super::HistoryCell;
use super::McpToolCallCell;
use codex_config::ToolActivityPresentation;

impl ActiveMcpCalls {
    pub(crate) fn with_presentation(presentation: ToolActivityPresentation) -> Self {
        Self(Default::default(), presentation)
    }

    pub(super) fn show_in_conversation(&self, call: &McpToolCallCell) -> bool {
        self.1 == ToolActivityPresentation::Full
            || call.success() == Some(false)
            || call.has_inline_artifact()
    }

    pub(crate) fn compact_status(
        &self,
        status: fn(&dyn HistoryCell) -> Option<String>,
    ) -> Option<String> {
        let calls = self.calls();
        // Keep out-of-order failures and artifacts visible while earlier calls finish.
        if calls.iter().any(|call| self.show_in_conversation(call)) {
            return None;
        }
        calls
            .iter()
            .find(|call| call.is_active())
            .and_then(|call| status(call))
    }
}
