//! Resolve the startup preference against each imported account's model catalog.

use std::collections::HashMap;

use crate::config::Config;
use codex_config::types::AutomaticAccountSelection;
use codex_features::Feature;
use codex_login::AccountId;
use codex_model_provider::DaybreakStatus;
use codex_model_provider_info::OPENAI_PROVIDER_ID;

impl Config {
    pub fn requires_daybreak_account(&self) -> bool {
        self.automatic_account_selection == AutomaticAccountSelection::Daybreak
    }

    pub fn no_daybreak_account(&self) -> std::io::Error {
        let model = self.model.as_deref().unwrap_or("the default model");
        std::io::Error::other(format!(
            "No eligible Daybreak account is available for {model}. Choose another model or account."
        ))
    }

    /// Only the launch selection changes. Never persist a discovered preference.
    pub fn startup_daybreak(&self, status: DaybreakStatus) -> Option<bool> {
        if !self.requires_daybreak_account()
            && self.config_layer_stack.layers_high_to_low().any(|layer| {
                matches!(layer.name, codex_config::ConfigLayerSource::SessionFlags)
                    && layer.config.get("daybreak").is_some()
            })
        {
            return None;
        }
        match status {
            DaybreakStatus::Blue | DaybreakStatus::Red => Some(true),
            DaybreakStatus::Unavailable => Some(false),
            DaybreakStatus::Unknown => None,
        }
    }

    pub async fn account_daybreak<'a>(
        &self,
        ids: impl IntoIterator<Item = &'a AccountId>,
    ) -> HashMap<AccountId, DaybreakStatus> {
        if self.model_catalog.is_some()
            || self.model_provider_id != OPENAI_PROVIDER_ID
            || !self.features.enabled(Feature::CliDaybreak)
            || !self
                .model_provider
                .supports_cyber_access_programs(&self.model_provider_id)
        {
            return HashMap::new();
        }
        codex_model_provider::accounts_daybreak(
            &self.auth_config(),
            ids,
            &self.model_provider,
            self.model.as_deref(),
        )
        .await
    }
}
