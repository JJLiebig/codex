use anyhow::Context;
use anyhow::Result;
use anyhow::ensure;
use chrono::DateTime;
use chrono::Utc;
use codex_backend_client::Client as BackendClient;
use codex_backend_client::ConsumeRateLimitResetCreditCode;
use codex_backend_client::RateLimitResetCreditDetails;
use codex_backend_client::RateLimitResetCreditsDetails;
use codex_backend_client::RateLimitsWithResetCredits;
use codex_config::AutoRedeemResets;
use codex_config::ConfigLayerSource;
use codex_config::ConfigLayerStack;
use codex_login::AccountId;
use codex_login::AccountStore;
use codex_login::AuthCredentialsStoreMode;
use codex_login::CodexAuth;
use codex_login::ResetAttemptPhase;
use codex_login::ResetCompletion;
use codex_login::ResetMutationLease;
use codex_login::refresh_auth_from_storage;
use codex_login::token_data::TokenData;
use codex_model_provider::WeeklyWindowPingOutcome;
use codex_model_provider::ping_weekly_window;
use codex_protocol::protocol::RateLimitReachedType;
use codex_protocol::protocol::RateLimitSnapshot;
use codex_protocol::protocol::RateLimitWindow;
use sha2::Digest as _;
use sha2::Sha256;
use std::collections::HashMap;
use std::path::PathBuf;

use crate::account_usage;
use crate::app_event::AppEvent;
use crate::app_event_sender::AppEventSender;
use crate::codex_plus_plus::native_account_maintenance;
use crate::history_cell;
use crate::legacy_core::config::Config;

const MINUTES_PER_WEEK: i64 = 7 * 24 * 60;

pub(super) enum FreshRedemption {
    Allowed,
    RecoveryOnly,
}
impl FreshRedemption {
    fn allowed(&self) -> bool {
        matches!(self, Self::Allowed)
    }
}
struct ResetAccount<'a> {
    config: &'a Config,
    store: &'a AccountStore,
    id: &'a AccountId,
    home: PathBuf,
    client: BackendClient,
    workspace: Option<String>,
}
pub(crate) fn settings(config: &ConfigLayerStack) -> Option<AutoRedeemResets> {
    // The popup saves a complete trigger selection. A profile table replaces the
    // inherited selection so omitted triggers, including an empty off table, stay off.
    let value = config
        .layers_high_to_low()
        .filter(|layer| matches!(layer.name, ConfigLayerSource::User { .. }))
        .find_map(|layer| layer.config.get("auto_redeem_resets").cloned());
    user_settings(value)
}

fn user_settings(value: Option<toml::Value>) -> Option<AutoRedeemResets> {
    let settings = match value {
        Some(value) => value.try_into().ok()?,
        None => AutoRedeemResets::default(),
    };
    (settings.before_expiry_minutes.is_some() || settings.weekly_exhausted_min_wait_hours.is_some())
        .then_some(settings)
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(super) enum ResetVerification {
    #[default]
    Verified,
    Retained(Option<AutoRedeemResets>),
}

impl ResetVerification {
    // A failed save can remove permissions locally but must never grant them.
    // Apply the same restriction at both scan and spend, even on receipt replay.
    pub(super) fn read(self, config: &ConfigLayerStack) -> Result<Option<AutoRedeemResets>> {
        let current = read_settings(config)?;
        let Self::Retained(limit) = self else {
            return Ok(current);
        };
        let (Some(mut current), Some(limit)) = (current, limit) else {
            return Ok(None);
        };
        current.before_expiry_minutes = current
            .before_expiry_minutes
            .min(limit.before_expiry_minutes);
        current.weekly_exhausted_min_wait_hours = current
            .weekly_exhausted_min_wait_hours
            .zip(limit.weekly_exhausted_min_wait_hours)
            .map(|(a, b)| a.max(b));
        Ok((current.before_expiry_minutes.is_some()
            || current.weekly_exhausted_min_wait_hours.is_some())
        .then_some(current))
    }
}

fn read_settings(config: &ConfigLayerStack) -> Result<Option<AutoRedeemResets>> {
    let mut selection = None;
    for layer in config.layers_low_to_high() {
        let ConfigLayerSource::User { file, .. } = &layer.name else {
            continue;
        };
        let contents = match std::fs::read_to_string(file) {
            Ok(contents) => contents,
            Err(err) if err.kind() == std::io::ErrorKind::NotFound => continue,
            Err(err) => return Err(err).context("could not read automatic redemption settings"),
        };
        let value: toml::Value =
            toml::from_str(&contents).context("could not parse automatic redemption settings")?;
        if let Some(value) = value.get("auto_redeem_resets") {
            selection = Some(value.clone());
        }
    }
    Ok(user_settings(selection))
}

pub(super) async fn process_account(
    config: &Config,
    store: &AccountStore,
    account_id: &AccountId,
    settings: &mut Option<AutoRedeemResets>,
    fresh_redemption: &FreshRedemption,
    verification: ResetVerification,
) -> Result<()> {
    let Some(mut lease) = store.try_acquire_reset_mutation_lease(account_id)? else {
        return Ok(());
    };
    let state = lease.state()?;
    let phase = state.phase;
    if matches!(phase, Some(ResetAttemptPhase::ManualRedeeming { .. }))
        || (phase.is_none() && !fresh_redemption.allowed())
    {
        return Ok(());
    }
    let account = load_reset_account(config, store, account_id).await?;
    let mut usage = account.usage().await?;
    // A later ambiguous consume must not strand an earlier confirmed reset,
    // even if the pinned credit is no longer eligible for replay.
    if matches!(phase, Some(ResetAttemptPhase::Redeeming { .. }))
        && state
            .completion
            .as_ref()
            .is_some_and(|item| item.activation_pending)
    {
        account.recover_usage(&mut lease, &usage).await?;
    }
    let activating = phase == Some(ResetAttemptPhase::ActivatingWeekly);
    if activating && !fresh_redemption.allowed() {
        return account.recover_usage(&mut lease, &usage).await;
    }
    let mut exhaustion_allowed = phase.is_none();
    let mut credits = match account.client.list_rate_limit_reset_credits().await {
        Ok(credits) => credits,
        Err(err) => {
            if activating {
                account.recover_usage(&mut lease, &usage).await?;
            }
            return Err(err);
        }
    };
    if let Some(ResetAttemptPhase::Redeeming {
        credit_id: id,
        redeem_request_id: request_id,
    }) = phase
    {
        // Reconcile the exact pending request first. Only a definitive outcome
        // permits a distinct expiring credit to start its own request below.
        let mut pinned = credits.clone();
        pinned.credits.retain(|credit| credit.id == id);
        credits.credits.retain(|credit| credit.id != id);
        let now = Utc::now().timestamp();
        *settings = verification.read(&config.config_layer_stack)?;
        let Some(current) = *settings else {
            return Ok(());
        };
        // An ambiguous UUID can still spend an available credit. Terminal credits
        // keep their existing replay path so the receipt can be reconciled.
        let may_spend = pinned.credits.iter().any(|credit| {
            credit.status == "available"
                && credit
                    .expires_at
                    .as_deref()
                    .and_then(|expiry| DateTime::parse_from_rfc3339(expiry).ok())
                    .is_none_or(|expiry| expiry.timestamp() > now)
        });
        if may_spend && select_credit(&pinned, &usage, current, now).is_none() {
            return Ok(());
        }
        account
            .redeem(
                &mut lease,
                &id,
                &request_id,
                /*weekly_before*/ None,
                &mut usage,
            )
            .await?;
    }
    if fresh_redemption.allowed() {
        let completed = state.previous.iter().chain(state.completion.as_ref());
        credits.credits.retain(|credit| {
            let request = account_id.reset_request_id(&credit.id);
            !completed.clone().any(|receipt| receipt.id == request)
        });
        // Walk one listing, consuming each exact ID at most once. Exhaustion
        // justifies one request. Only expiry can justify another in this scan.
        while let Some(mut cached) = *settings {
            if !exhaustion_allowed {
                cached.weekly_exhausted_min_wait_hours = None;
            }
            if select_credit(&credits, &usage, cached, Utc::now().timestamp()).is_none() {
                break;
            }
            *settings = verification.read(&config.config_layer_stack)?;
            let Some(mut current) = *settings else { break };
            if !exhaustion_allowed {
                current.weekly_exhausted_min_wait_hours = None;
            }
            let Some(id) = select_credit(&credits, &usage, current, Utc::now().timestamp()) else {
                break;
            };
            current_account_home(store, account_id)?;
            let ResetAttemptPhase::Redeeming {
                credit_id,
                redeem_request_id,
            } = lease.load_or_begin(&id)?
            else {
                anyhow::bail!("fresh reset attempt unexpectedly entered weekly activation");
            };
            credits.credits.retain(|credit| credit.id != id);
            exhaustion_allowed = false;
            account
                .redeem(
                    &mut lease,
                    &credit_id,
                    &redeem_request_id,
                    weekly_remaining(&usage),
                    &mut usage,
                )
                .await?;
        }
    }
    // One activation suffices for the final unused window. Deferring the ping
    // keeps an unavailable model from delaying other expiring credits.
    if lease.state()?.phase == Some(ResetAttemptPhase::ActivatingWeekly) {
        account.recover_usage(&mut lease, &usage).await?;
    }
    Ok(())
}

pub(super) async fn activate_weekly(
    config: &Config,
    store: &AccountStore,
    account_id: &AccountId,
    _lease: &ResetMutationLease,
) -> WeeklyWindowPingOutcome {
    match load_reset_account(config, store, account_id).await {
        Ok(account) => account.activate_weekly().await,
        Err(err) if account_usage::login_required(&err) => WeeklyWindowPingOutcome::LoginRequired,
        Err(_) => WeeklyWindowPingOutcome::LocalSetup,
    }
}

async fn load_reset_account<'a>(
    config: &'a Config,
    store: &'a AccountStore,
    account_id: &'a AccountId,
) -> Result<ResetAccount<'a>> {
    let account_home = current_account_home(store, account_id)?;
    let auth_config = config.auth_config();
    ensure!(
        auth_config
            .is_login_method_allowed(codex_protocol::config_types::ForcedLoginMethod::Chatgpt),
        "managed authentication policy does not permit ChatGPT accounts"
    );
    let effective_chatgpt_workspaces = auth_config.effective_chatgpt_workspaces();
    let auth_route_config = config.auth_route_config();
    let auth = match refresh_auth_from_storage(
        &account_home,
        AuthCredentialsStoreMode::File,
        effective_chatgpt_workspaces.as_deref(),
        Some(&config.chatgpt_base_url),
        config.auth_keyring_backend_kind(),
        &auth_route_config,
    )
    .await
    {
        Ok(auth) => auth,
        Err(err) => {
            let attempted_auth = err.attempted_auth().cloned();
            let err = anyhow::Error::new(err);
            if account_usage::login_required(&err)
                && let Some(attempted_auth) = attempted_auth
                && let Err(mark_err) =
                    store.record_login_required_if_auth_matches(account_id, &attempted_auth)
            {
                tracing::warn!(%account_id, %mark_err, "failed to record login requirement");
            }
            return Err(err);
        }
    }
    .context("imported account is not authenticated")?;
    ensure!(
        matches_profile(account_id, &auth),
        "imported account identity no longer matches its profile"
    );
    Ok(ResetAccount {
        config,
        store,
        id: account_id,
        home: account_home,
        workspace: auth.get_account_id(),
        client: BackendClient::from_auth(
            &config.chatgpt_base_url,
            &auth,
            auth_route_config.http_client_factory().clone(),
        ),
    })
}
fn current_account_home(store: &AccountStore, account_id: &AccountId) -> Result<PathBuf> {
    store
        .enabled_file_accounts()?
        .into_iter()
        .find_map(|(id, home)| (id == *account_id).then_some(home))
        .context("imported account is no longer enabled, signed in, or available")
}
fn matches_profile(account_id: &AccountId, auth: &CodexAuth) -> bool {
    auth.is_chatgpt_auth()
        && auth.uses_codex_backend()
        && auth
            .get_token_data()
            .ok()
            .and_then(|tokens| profile_id(&tokens))
            .is_some_and(|id| account_id.as_str() == id)
}
fn profile_id(tokens: &TokenData) -> Option<String> {
    let (kind, value) = tokens
        .account_id
        .as_ref()
        .or(tokens.id_token.chatgpt_account_id.as_ref())
        .map(|value| ("account", value.clone()))
        .or_else(|| {
            tokens
                .id_token
                .chatgpt_user_id
                .as_ref()
                .map(|value| ("user", value.clone()))
        })
        .or_else(|| {
            tokens
                .id_token
                .email
                .as_ref()
                .map(|value| ("email", value.to_ascii_lowercase()))
        })?;
    let digest = Sha256::digest(format!("{kind}:{value}"));
    format!("acct_{digest:x}").get(..21).map(str::to_string)
}

impl ResetAccount<'_> {
    async fn usage(&self) -> Result<RateLimitsWithResetCredits> {
        let mut usage = self.client.get_rate_limits_with_reset_credits().await?;
        if usage.account_id.is_some() && usage.account_id != self.workspace {
            usage.rate_limits.clear();
        }
        Ok(usage)
    }

    async fn redeem(
        &self,
        lease: &mut ResetMutationLease,
        credit_id: &str,
        request_id: &str,
        weekly_before: Option<u8>,
        usage: &mut RateLimitsWithResetCredits,
    ) -> Result<()> {
        let response = self
            .client
            .consume_rate_limit_reset_credit_by_id(request_id, credit_id)
            .await?;
        match response.code {
            ConsumeRateLimitResetCreditCode::Reset
            | ConsumeRateLimitResetCreditCode::AlreadyRedeemed => {
                ensure!(
                    lease.confirm_redeemed(
                        request_id,
                        Utc::now().timestamp_nanos_opt().unwrap_or(i64::MAX),
                        if response.code == ConsumeRateLimitResetCreditCode::Reset {
                            weekly_before
                        } else {
                            None
                        },
                    )?,
                    "reset attempt changed while its mutation lease was held"
                );
                // A failed observation does not make the confirmed spend ambiguous.
                let Ok(after) = self.usage().await else {
                    usage.rate_limits.clear();
                    return Ok(());
                };
                *usage = after;
                if let Some(remaining) = weekly_remaining(usage) {
                    lease.record_weekly_after(remaining)?;
                    if (1..100).contains(&remaining) {
                        self.recover_usage(lease, usage).await?;
                    }
                }
                Ok(())
            }
            ConsumeRateLimitResetCreditCode::NothingToReset
            | ConsumeRateLimitResetCreditCode::NoCredit => {
                ensure!(
                    lease.clear_redeeming(request_id)?,
                    "reset attempt changed while its mutation lease was held"
                );
                Ok(())
            }
        }
    }

    async fn recover_usage(
        &self,
        lease: &mut ResetMutationLease,
        usage: &RateLimitsWithResetCredits,
    ) -> Result<()> {
        match exact_weekly(usage).map(|(_, window)| window) {
            Some(window) if window.used_percent == 0.0 => {
                self.store
                    .record_usage_limit_resets_at(self.id, Utc::now().timestamp())?;
            }
            Some(window) if window.used_percent < 100.0 => {
                self.store
                    .record_usage_limit_resets_at(self.id, Utc::now().timestamp())?;
                lease.finish_weekly_activation()?;
                return Ok(());
            }
            Some(_) => return Ok(()),
            None => return Ok(()),
        }
        let outcome = self.activate_weekly().await;
        if outcome == WeeklyWindowPingOutcome::Completed {
            lease.finish_weekly_activation()?;
        }
        Ok(())
    }

    async fn activate_weekly(&self) -> WeeklyWindowPingOutcome {
        ping_weekly_window(native_account_maintenance::ping_request(
            self.config,
            self.home.clone(),
        ))
        .await
    }
}
fn select_credit(
    credits: &RateLimitResetCreditsDetails,
    usage: &RateLimitsWithResetCredits,
    settings: AutoRedeemResets,
    now: i64,
) -> Option<String> {
    let exhaustion_eligible = settings
        .weekly_exhausted_min_wait_hours
        .is_some_and(|hours| weekly_exhausted(usage, now, hours.get()));
    let expiry_limit = settings.before_expiry_minutes.map(|minutes| {
        now.saturating_add(
            i64::try_from(minutes.get())
                .unwrap_or(i64::MAX)
                .saturating_mul(60),
        )
    });
    credits
        .credits
        .iter()
        .filter_map(|credit| parsed_credit(credit, &credits.credits, now))
        .filter(|(_, expiry)| {
            exhaustion_eligible
                || expiry
                    .zip(expiry_limit)
                    .is_some_and(|(expiry, limit)| expiry <= limit)
        })
        .min_by_key(|(id, expiry)| (expiry.is_none(), expiry.unwrap_or(i64::MAX), id.to_string()))
        .map(|(id, _)| id.to_string())
}
fn parsed_credit<'a>(
    credit: &'a RateLimitResetCreditDetails,
    all: &[RateLimitResetCreditDetails],
    now: i64,
) -> Option<(&'a str, Option<i64>)> {
    if credit.id.is_empty()
        || credit.id.trim() != credit.id
        || credit.reset_type != "codex_rate_limits"
        || credit.status != "available"
        || all.iter().filter(|other| other.id == credit.id).count() != 1
    {
        return None;
    }
    let expiry = credit
        .expires_at
        .as_deref()
        .map(DateTime::parse_from_rfc3339)
        .transpose()
        .ok()?
        .map(|expiry| expiry.timestamp());
    expiry
        .is_none_or(|expiry| expiry > now)
        .then_some((credit.id.as_str(), expiry))
}
fn weekly_exhausted(usage: &RateLimitsWithResetCredits, now: i64, min_wait_hours: u64) -> bool {
    let Some((snapshot, window)) = exact_weekly(usage) else {
        return false;
    };
    snapshot.rate_limit_reached_type == Some(RateLimitReachedType::RateLimitReached)
        && window.used_percent >= 100.0
        && window.resets_at.is_some_and(|resets_at| {
            resets_at.saturating_sub(now)
                >= i64::try_from(min_wait_hours.saturating_mul(60 * 60)).unwrap_or(i64::MAX)
        })
}
fn exact_weekly(
    usage: &RateLimitsWithResetCredits,
) -> Option<(&RateLimitSnapshot, &RateLimitWindow)> {
    let mut matches = usage
        .rate_limits
        .iter()
        .filter(|snapshot| snapshot.limit_id.as_deref() == Some("codex"));
    let snapshot = matches.next()?;
    if matches.next().is_some() {
        return None;
    }
    let mut windows = [snapshot.primary.as_ref(), snapshot.secondary.as_ref()]
        .into_iter()
        .flatten()
        .filter(|window| window.window_minutes == Some(MINUTES_PER_WEEK));
    let window = windows.next()?;
    if windows.next().is_some() {
        return None;
    }
    (window.used_percent.is_finite() && window.used_percent >= 0.0).then_some((snapshot, window))
}
fn weekly_remaining(usage: &RateLimitsWithResetCredits) -> Option<u8> {
    let (_, window) = exact_weekly(usage)?;
    (window.used_percent <= 100.0).then(|| 100 - window.used_percent as u8)
}

pub(super) struct CompletionNotices {
    started_at: i64,
    seen: HashMap<AccountId, String>,
}
impl CompletionNotices {
    pub(super) fn new() -> Self {
        Self {
            started_at: Utc::now().timestamp_nanos_opt().unwrap_or(i64::MAX),
            seen: HashMap::new(),
        }
    }
    // Each already-open same-home process reports a completion once.
    pub(super) fn poll(&mut self, store: &AccountStore, tx: &AppEventSender) {
        let Ok(profiles) = store.list() else {
            return;
        };
        for profile in profiles {
            let Some(state) = store
                .try_acquire_reset_mutation_lease(&profile.id)
                .ok()
                .flatten()
                .and_then(|lease| lease.state().ok())
            else {
                continue;
            };
            let Some(completion) = state.completion else {
                continue;
            };
            if completion.manual {
                continue;
            }
            // Reconcile readiness on existing scheduler scans, even after a notice was shown.
            // Redemption can succeed while quota recovery is still pending.
            let mut receipts = state.previous;
            receipts.push(completion);
            if let Some(ready) = receipts
                .iter()
                .rev()
                .find(|item| !item.activation_pending && !item.manual)
                && ready.completed_at >= self.started_at
            {
                tx.send(AppEvent::UsageResetCompleted {
                    account_id: profile.id.clone(),
                    completed_at: ready.completed_at,
                });
            }
            let start = self
                .seen
                .get(&profile.id)
                .and_then(|id| receipts.iter().rposition(|item| &item.id == id))
                .map_or(0, |index| index + 1);
            for receipt in &receipts[start..] {
                if receipt.completed_at >= self.started_at && !receipt.manual {
                    tx.send(AppEvent::InsertHistoryCell(Box::new(notice_cell(
                        &profile.label,
                        receipt,
                    ))));
                    self.seen.insert(profile.id.clone(), receipt.id.clone());
                }
            }
        }
    }
}

fn notice_cell(label: &str, receipt: &ResetCompletion) -> impl history_cell::HistoryCell + use<> {
    let at = DateTime::from_timestamp_nanos(receipt.completed_at);
    let time = at.format("%Y-%m-%d %H:%M:%S UTC");
    let allowance = match (receipt.weekly_before, receipt.weekly_after) {
        (Some(before), Some(after)) => format!("{before}% → {after}% remaining"),
        (None, Some(after)) => format!("{after}% remaining after (before unavailable)"),
        (Some(before), None) => format!("{before}% remaining before (after unavailable)"),
        (None, None) => "remaining unavailable".to_string(),
    };
    history_cell::new_info_event(
        format!("Codex++ auto usage reset confirmed for {label} ({time}) · weekly {allowance}"),
        /*hint*/ None,
    )
}

#[cfg(test)]
#[path = "auto_redeem_resets_tests.rs"]
mod tests;
