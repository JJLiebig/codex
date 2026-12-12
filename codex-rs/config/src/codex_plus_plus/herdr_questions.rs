use schemars::JsonSchema;
use serde::Deserialize;
use serde::Serialize;

/// Retention of unanswered async questions in native Herdr sessions.
#[derive(Debug, Copy, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(default)]
#[schemars(deny_unknown_fields)]
pub struct HerdrQuestions {
    /// Keep questions when receiving Herdr peer mail.
    pub keep_on_message: bool,
    /// Keep questions and drafts after normal turn completion.
    pub keep_on_turn_completion: bool,
}

impl Default for HerdrQuestions {
    fn default() -> Self {
        Self {
            keep_on_message: true,
            keep_on_turn_completion: true,
        }
    }
}
