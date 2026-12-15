//! Startup account selection for Codex++.

use std::path::Path;

use codex_cloud_config::startup_accounts::StartupAccountMode;
use codex_cloud_config::startup_accounts::load_startup_accounts;
use codex_cloud_config::startup_accounts::recommended_automatic_index;
use codex_config::types::AutomaticAccountSelection;
use codex_login::AccountCandidate;
use codex_login::AccountId;
use codex_login::AccountStore;

use crate::AppServerTarget;
use crate::account_picker;
use crate::account_usage;
use crate::legacy_core::config::Config;
use crate::tui::Tui;

#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) enum StartupAccountSelection {
    Continue {
        selected_account_id: Option<AccountId>,
        reload_cloud_config: bool,
    },
    Exit,
}

/// Conservatively protect startup when an imported account could reach the picker.
pub(crate) fn may_run_startup_account_picker(codex_home: &Path) -> bool {
    AccountStore::new(codex_home.to_path_buf())
        .candidates()
        .map_or(true, |candidates| {
            candidates.iter().any(|candidate| candidate.enabled)
        })
}

// A shared daemon cannot take ownership of the login selected at launch.
pub(crate) fn requires_account_picker(
    mode: Option<&str>,
    saved: Option<AutomaticAccountSelection>,
) -> bool {
    mode.is_some() || saved == Some(AutomaticAccountSelection::Daybreak)
}

pub(crate) async fn run_startup_account_picker(
    tui: &mut Tui,
    config: &Config,
    app_server_target: &AppServerTarget,
    auto_mode: Option<&str>,
    overrides: &mut Vec<(String, codex_config::TomlValue)>,
) -> color_eyre::Result<StartupAccountSelection> {
    let auto_account = auto_mode.is_some();
    if !app_server_target.supports_startup_account_picker()
        || !config.model_provider.requires_openai_auth
    {
        return continue_without_account(auto_account);
    }
    let mode = if auto_account {
        StartupAccountMode::ExplicitAutomatic
    } else {
        StartupAccountMode::Configured
    };
    let mut accounts = load_startup_accounts(&config.auth_config(), mode).await?;
    let strict = auto_mode == Some("daybreak") || config.requires_daybreak_account();
    if accounts.is_empty() {
        if strict {
            return Err(config.no_daybreak_account().into());
        }
        return continue_without_account(auto_account);
    }
    let daybreak = config
        .account_daybreak(accounts.iter().map(|a| &a.candidate.id))
        .await;
    if strict {
        for account in &mut accounts {
            account.candidate.automation_enabled &= daybreak
                .get(&account.candidate.id)
                .is_some_and(|status| status.program().is_some());
        }
    }
    let automatic_default_idx = recommended_automatic_index(&accounts);
    let selected_id = if auto_account {
        let Some(default_idx) = automatic_default_idx else {
            if strict {
                return Err(config.no_daybreak_account().into());
            }
            return continue_without_account(auto_account);
        };
        accounts[default_idx].candidate.id.to_string()
    } else {
        let mut picker_candidates: Vec<_> = accounts
            .iter()
            .map(|account| {
                let mut row = account_picker_candidate(
                    &account.candidate,
                    account.usage.as_ref(),
                    account.in_use,
                    account.is_current,
                );
                row.daybreak = Some(
                    daybreak
                        .get(&account.candidate.id)
                        .copied()
                        .unwrap_or_default(),
                );
                row
            })
            .collect();
        let manual_default_idx = account_picker::recommended_candidate_index(&picker_candidates);
        let (default_idx, mode) = match (config.automatic_account_selection, automatic_default_idx)
        {
            (AutomaticAccountSelection::Daybreak, None) => (
                manual_default_idx,
                account_picker::StartupAccountPickerMode::NoDaybreakMatch,
            ),
            (
                AutomaticAccountSelection::Enabled | AutomaticAccountSelection::Daybreak,
                Some(default_idx),
            ) => (default_idx, account_picker::StartupAccountPickerMode::Timed),
            (AutomaticAccountSelection::Enabled, None)
            | (AutomaticAccountSelection::Disabled, _) => (
                manual_default_idx,
                account_picker::StartupAccountPickerMode::Manual,
            ),
        };
        picker_candidates[default_idx].is_default = true;
        let Some(selection) =
            account_picker::run_startup_account_picker(tui, picker_candidates, mode).await?
        else {
            return Ok(StartupAccountSelection::Exit);
        };
        match selection {
            account_picker::StartupAccountPickerSelection::Automatic(account_id)
            | account_picker::StartupAccountPickerSelection::User(account_id) => account_id,
        }
    };

    let selected_account_id = accounts
        .into_iter()
        .map(|account| account.candidate.id)
        .find(|id| id.as_str() == selected_id);
    if let Some(account_id) = selected_account_id.clone() {
        let status = daybreak.get(&account_id).copied().unwrap_or_default();
        let enabled = if strict {
            Some(status.program().is_some())
        } else {
            config.startup_daybreak(status)
        };
        if let Some(enabled) = enabled {
            overrides.push(("daybreak".into(), enabled.into()));
        }
        let store = AccountStore::new(config.codex_home.to_path_buf());
        let store_mode = config.cli_auth_credentials_store_mode;
        let keyring_backend_kind = config.auth_keyring_backend_kind();
        tokio::task::spawn_blocking(move || {
            store.apply_imported_account_to_root_auth(&account_id, store_mode, keyring_backend_kind)
        })
        .await??;
    }

    Ok(StartupAccountSelection::Continue {
        selected_account_id,
        reload_cloud_config: true,
    })
}

fn continue_without_account(auto_account: bool) -> color_eyre::Result<StartupAccountSelection> {
    if auto_account {
        color_eyre::eyre::bail!("no eligible account is available for --auto-account");
    }
    Ok(StartupAccountSelection::Continue {
        selected_account_id: None,
        reload_cloud_config: false,
    })
}

pub(super) fn account_picker_candidate(
    candidate: &AccountCandidate,
    usage: Option<&account_usage::AccountUsage>,
    in_use: bool,
    is_current: bool,
) -> account_picker::AccountPickerCandidate {
    account_picker::AccountPickerCandidate {
        id: candidate.id.to_string(),
        email: candidate.display_label.clone(),
        daybreak: None,
        plan_type: usage.and_then(|usage| usage.plan_type),
        available_resets: usage.and_then(|usage| usage.available_resets),
        primary_window_label: crate::chatwidget::limit_label_for_window(
            usage.and_then(|usage| usage.primary_window_minutes),
            /*is_secondary*/ false,
        ),
        five_hour_reset: usage
            .and_then(|usage| usage.five_hour_reset_at)
            .and_then(format_reset_timestamp),
        five_hour_usage_left_percent: usage.and_then(|usage| usage.five_hour_remaining_percent),
        five_hour_exhausted: usage.is_some_and(|usage| usage.five_hour_exhausted),
        weekly_reset: usage
            .and_then(|usage| usage.weekly_reset_at)
            .and_then(format_reset_timestamp),
        weekly_usage_left_percent: usage.and_then(|usage| usage.weekly_remaining_percent),
        weekly_exhausted: usage.is_some_and(|usage| usage.weekly_exhausted),
        blocked_until: (usage.is_none() && candidate.blocked)
            .then_some(candidate.usage_limit_resets_at)
            .flatten()
            .and_then(format_reset_timestamp),
        blocked: candidate.blocked,
        in_use,
        is_current,
        is_default: false,
    }
}

fn format_reset_timestamp(timestamp: i64) -> Option<String> {
    chrono::DateTime::<chrono::Utc>::from_timestamp(timestamp, /*nsecs*/ 0).map(|timestamp| {
        timestamp
            .with_timezone(&chrono::Local)
            .format("%b %d %H:%M")
            .to_string()
    })
}

#[cfg(test)]
#[path = "startup_accounts_tests.rs"]
mod tests;
