use std::collections::HashMap;
use std::future::Future;
use std::sync::Arc;
use std::sync::Mutex;
use std::time::Duration;

use chrono::Utc;
use codex_config::AutoRedeemResets;
use codex_config::WeeklyUsageWindowAutoStart;
use codex_login::AccountId;
use codex_login::AccountStore;
use codex_login::WeeklyWindowAttemptDecision;
use codex_login::WeeklyWindowAttemptOutcome;
use codex_login::WeeklyWindowError;
use codex_login::WeeklyWindowRetryableError;
use codex_login::WeeklyWindowUsage;
use codex_model_provider::WeeklyWindowPingOutcome;
use codex_protocol::config_types::ForcedLoginMethod;
use tokio::sync::watch;
use tokio::task::JoinHandle;
use tokio::time::Instant;

use crate::account_usage;
use crate::app_event_sender::AppEventSender;
use crate::codex_plus_plus::auto_redeem_resets;
use crate::codex_plus_plus::auto_redeem_resets::ResetVerification;
use crate::codex_plus_plus::preflight_native_account_maintenance;
use crate::legacy_core::config::Config;

const SCAN_INTERVAL: Duration = Duration::from_secs(5 * 60);
const RESET_REDEMPTION_TIMEOUT: Duration = Duration::from_secs(/*secs*/ 90);
const MAX_STATUS_ACCOUNTS: usize = 64;

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
struct SchedulerSettings {
    verification: ResetVerification,
    weekly: bool,
    auto_redeem: Option<AutoRedeemResets>,
}

impl SchedulerSettings {
    fn enabled(self) -> bool {
        self.weekly || self.auto_redeem.is_some()
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub(crate) enum WeeklyWindowStatus {
    Waiting(Option<u8>),
    Started(Option<u8>),
    Retrying(Option<u8>),
    SignInRequired,
    Failed,
}

pub(crate) struct WeeklyWindowScheduler {
    state: watch::Sender<SchedulerSettings>,
    statuses: Arc<Mutex<HashMap<AccountId, WeeklyWindowStatus>>>,
    _task: JoinHandle<()>,
}

impl WeeklyWindowScheduler {
    pub(crate) fn spawn(config: Config, app_event_tx: AppEventSender) -> Self {
        let initial = SchedulerSettings {
            verification: ResetVerification::Verified,
            weekly: config.weekly_usage_window_auto_start == WeeklyUsageWindowAutoStart::Enabled,
            auto_redeem: auto_redeem_resets::settings(&config.config_layer_stack),
        };
        let (state, receiver) = watch::channel(initial);
        let statuses = Arc::new(Mutex::new(HashMap::new()));
        let task_statuses = Arc::clone(&statuses);
        let notices = Arc::new(Mutex::new(auto_redeem_resets::CompletionNotices::new()));
        let task = tokio::spawn(run_schedule(
            move |settings, scan_control, trigger| {
                scan(
                    ScanContext {
                        config: config.clone(),
                        preflight: preflight_native_account_maintenance(&config),
                        now_ms: Utc::now().timestamp_millis(),
                        trigger,
                    },
                    settings,
                    scan_control,
                    Arc::clone(&task_statuses),
                    Arc::clone(&notices),
                    app_event_tx.clone(),
                )
            },
            receiver,
        ));
        Self {
            state,
            statuses,
            _task: task,
        }
    }

    pub(super) fn set_settings(
        &self,
        weekly: bool,
        auto_redeem: Option<AutoRedeemResets>,
        verification: ResetVerification,
    ) {
        if !weekly {
            self.statuses
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .clear();
        }
        let next = SchedulerSettings {
            verification,
            weekly,
            auto_redeem,
        };
        // An explicit save also replaces settings reconciled by a previous scan.
        self.state.send_replace(next);
    }

    pub(crate) fn statuses(&self) -> HashMap<AccountId, WeeklyWindowStatus> {
        self.statuses
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .clone()
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Trigger {
    Routine,
    SettingsChanged,
}

async fn run_schedule<F, Fut>(mut scan: F, mut control: watch::Receiver<SchedulerSettings>)
where
    F: FnMut(SchedulerSettings, watch::Receiver<SchedulerSettings>, Trigger) -> Fut,
    Fut: Future<Output = (SchedulerSettings, Option<Duration>)>,
{
    let mut next = Instant::now();
    let mut trigger = Trigger::Routine;
    let mut settings = *control.borrow_and_update();
    loop {
        tokio::select! {
            _ = tokio::time::sleep_until(next) => {},
            changed = control.changed() => {
                if changed.is_err() {
                    return;
                }
                settings = *control.borrow_and_update();
                if !settings.enabled() {
                    continue;
                }
                trigger = Trigger::SettingsChanged;
            }
        };
        let start = Instant::now();
        let (updated, delay) = scan(settings, control.clone(), trigger).await;
        settings = updated;
        if let Some(delay) = delay {
            trigger = Trigger::Routine;
            next = start + delay;
        } else {
            // The lease was busy. Preserve an explicit save across retries.
            next = start + Duration::from_secs(/*secs*/ 1);
        }
    }
}

struct ScanContext {
    config: Config,
    preflight: Result<(), WeeklyWindowPingOutcome>,
    now_ms: i64,
    trigger: Trigger,
}

type Workspaces = Option<Vec<String>>;
type Statuses = HashMap<AccountId, WeeklyWindowStatus>;

// The scan lease protects both the schedule and the work. Only completed passes
// advance their own start time, so a dropped scanner leaves the work due.
#[derive(Default, serde::Deserialize, serde::Serialize)]
struct Schedule {
    weekly: Option<i64>,
    statuses: Vec<(Workspaces, Statuses)>,
    resets: Option<i64>,
    policies: Vec<(AutoRedeemResets, Workspaces)>,
    recovery: Vec<(AutoRedeemResets, Workspaces)>,
}

struct ScanPlan {
    weekly: bool,
    workspaces: Workspaces,
    resets: bool,
    next: Duration,
}

impl Schedule {
    fn plan(&mut self, settings: SchedulerSettings, context: &ScanContext) -> ScanPlan {
        let delay = |last: Option<i64>| {
            if context.trigger == Trigger::SettingsChanged {
                return Duration::ZERO;
            }
            let Some(start) = last.filter(|start| *start <= context.now_ms) else {
                return Duration::ZERO;
            };
            SCAN_INTERVAL.saturating_sub(Duration::from_millis(context.now_ms.abs_diff(start)))
        };
        let mut workspaces = context.config.auth_config().effective_chatgpt_workspaces();
        if let Some(ids) = &mut workspaces {
            ids.sort_unstable();
            ids.dedup();
        }
        let mut next = SCAN_INTERVAL;
        let mut weekly = false;
        if settings.weekly {
            let remaining = delay(self.weekly);
            if remaining.is_zero() {
                self.statuses.clear();
                self.weekly = Some(context.now_ms);
            } else {
                next = remaining;
            }
            weekly = !self.statuses.iter().any(|(ids, _)| ids == &workspaces);
        }
        let Some(policy) = settings.auto_redeem else {
            return ScanPlan {
                weekly,
                workspaces,
                resets: false,
                next,
            };
        };
        let remaining = delay(self.resets);
        if remaining.is_zero() {
            self.policies.clear();
            self.recovery.clear();
            self.resets = Some(context.now_ms);
        } else {
            next = next.min(remaining);
        }
        // A profile can replace the base trigger table. Cover each distinct
        // selection within one window. Fresh scans also handle pending requests.
        let policy = (policy, workspaces.clone());
        let recovery_due = !self.recovery.contains(&policy);
        if recovery_due {
            self.recovery.push(policy.clone());
        }
        let resets = if context.preflight.is_err() {
            recovery_due
        } else if self.policies.contains(&policy) {
            false
        } else {
            self.policies.push(policy);
            true
        };
        ScanPlan {
            weekly,
            workspaces,
            resets,
            next,
        }
    }

    fn save(&self, path: &std::path::Path) {
        if let Err(err) = std::fs::write(
            path,
            serde_json::to_vec(self).expect("account scan schedule"),
        ) {
            tracing::warn!(%err, "could not save account scan schedule");
        }
    }
}

async fn scan(
    context: ScanContext,
    mut settings: SchedulerSettings,
    mut control: watch::Receiver<SchedulerSettings>,
    status_sink: Arc<Mutex<HashMap<AccountId, WeeklyWindowStatus>>>,
    notices: Arc<Mutex<auto_redeem_resets::CompletionNotices>>,
    app_event_tx: AppEventSender,
) -> (SchedulerSettings, Option<Duration>) {
    let config = &context.config;
    let store = AccountStore::new(config.codex_home.to_path_buf());
    if !config
        .auth_config()
        .is_login_method_allowed(ForcedLoginMethod::Chatgpt)
    {
        poll_notices(&notices, &store, &app_event_tx);
        return (settings, Some(SCAN_INTERVAL));
    }
    let mut fresh_redemption = auto_redeem_resets::FreshRedemption::Allowed;
    if let Err(outcome) = &context.preflight {
        tracing::warn!(?outcome, "weekly-window scheduler unsupported");
        settings.weekly = false;
        fresh_redemption = auto_redeem_resets::FreshRedemption::RecoveryOnly;
    }
    // Other terminals write the same user layers but cannot wake this watch.
    // Recheck even a cached opt-out, without sending backend requests while off.
    let read_settings = || {
        settings
            .verification
            .read(&config.config_layer_stack)
            .unwrap_or_else(|err| {
                tracing::warn!(%err, "could not read reset settings");
                None
            })
    };
    if !settings.enabled() && read_settings().is_none() {
        poll_notices(&notices, &store, &app_event_tx);
        return (settings, Some(SCAN_INTERVAL));
    }
    // A busy lease retries every second. Only normal polls may request quota refreshes.
    let _scan_lease = match store.try_acquire_weekly_window_scan() {
        Ok(Some(lease)) => lease,
        Ok(None) => return (settings, None),
        Err(err) => {
            poll_notices(&notices, &store, &app_event_tx);
            tracing::warn!(%err, "weekly-window scheduler could not acquire scan lease");
            return (settings, Some(SCAN_INTERVAL));
        }
    };
    let path = config.codex_home.join("weekly-window-scan.json");
    let mut schedule: Schedule = std::fs::read(&path)
        .ok()
        .and_then(|bytes| serde_json::from_slice(&bytes).ok())
        .unwrap_or_default();
    settings.auto_redeem = read_settings();
    let plan = schedule.plan(settings, &context);
    if settings.weekly
        && !control.has_changed().unwrap_or(true)
        && let Some((_, statuses)) = schedule
            .statuses
            .iter()
            .find(|(ids, _)| ids == &plan.workspaces)
    {
        *status_sink
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner) = statuses.clone();
    }
    if !plan.weekly && !plan.resets {
        poll_notices(&notices, &store, &app_event_tx);
        return (settings, Some(plan.next));
    }
    let accounts = match store.enabled_file_accounts() {
        Ok(accounts) => accounts,
        Err(err) => {
            poll_notices(&notices, &store, &app_event_tx);
            tracing::warn!(%err, "weekly-window scheduler could not read imported accounts");
            return (settings, Some(SCAN_INTERVAL));
        }
    };
    if control.has_changed().unwrap_or(true) {
        return (settings, Some(SCAN_INTERVAL));
    }
    if plan.resets {
        for (account_id, _) in &accounts {
            if control.has_changed().unwrap_or(true) {
                return (settings, Some(SCAN_INTERVAL));
            }
            if settings.auto_redeem.is_none() {
                break;
            }
            match tokio::select! {
                result = tokio::time::timeout(
                    RESET_REDEMPTION_TIMEOUT,
                    auto_redeem_resets::process_account(
                        config,
                        &store,
                        account_id,
                        &mut settings.auto_redeem,
                        &fresh_redemption,
                        settings.verification,
                    ),
                ) => result,
                // Explicit opt-out pauses persisted recovery; re-enabling resumes replay.
                _ = control.changed() => return (settings, Some(SCAN_INTERVAL)),
            } {
                Ok(Ok(())) => {}
                Ok(Err(err)) => {
                    tracing::warn!(%account_id, %err, "automatic usage-reset redemption failed");
                }
                Err(_) => {
                    tracing::warn!(%account_id, "automatic usage-reset redemption timed out");
                }
            }
        }
    }
    if !plan.weekly {
        schedule.save(&path);
        poll_notices(&notices, &store, &app_event_tx);
        return (settings, Some(plan.next));
    }
    let loaded = account_usage::load(&config.auth_config(), &accounts, &store).await;
    let mut statuses = HashMap::new();
    for (account_id, attempted_auth) in &loaded.login_required {
        record_status(
            &mut statuses,
            account_id,
            WeeklyWindowStatus::SignInRequired,
        );
        if let Err(err) = store.record_login_required_if_auth_matches(account_id, attempted_auth) {
            tracing::warn!(%account_id, %err, "weekly-window scheduler could not record login failure");
        }
    }

    for (account_id, account_home) in accounts {
        if control.has_changed().unwrap_or(true) {
            return (settings, Some(SCAN_INTERVAL));
        }
        if loaded.login_required.contains_key(&account_id) {
            continue;
        }
        let account_usage = loaded.usage.get(&account_id);
        let remaining = account_usage.and_then(|usage| usage.weekly_remaining_percent);
        let usage = weekly_usage(account_usage);
        let attempt = match store.begin_weekly_window_attempt(
            &account_id,
            usage,
            Utc::now().timestamp(),
        ) {
            Ok(WeeklyWindowAttemptDecision::Ready(attempt)) => attempt,
            Ok(WeeklyWindowAttemptDecision::NotDue | WeeklyWindowAttemptDecision::Locked) => {
                record_status(
                    &mut statuses,
                    &account_id,
                    if account_usage.is_some() {
                        WeeklyWindowStatus::Waiting(remaining)
                    } else {
                        WeeklyWindowStatus::Failed
                    },
                );
                continue;
            }
            Ok(WeeklyWindowAttemptDecision::StateUnavailable) => {
                record_status(&mut statuses, &account_id, WeeklyWindowStatus::Failed);
                continue;
            }
            Err(err) => {
                tracing::warn!(%account_id, %err, "weekly-window scheduler could not begin attempt");
                record_status(&mut statuses, &account_id, WeeklyWindowStatus::Failed);
                continue;
            }
        };
        let reset_lease = match store.try_acquire_reset_mutation_lease(&account_id) {
            Ok(lease) => lease,
            Err(err) => {
                tracing::warn!(%account_id, %err, "weekly-window scheduler could not acquire reset authority");
                None
            }
        };
        let Some(reset_lease) = reset_lease else {
            if let Err(err) = attempt.finish(
                WeeklyWindowAttemptOutcome::Retryable {
                    error: WeeklyWindowRetryableError::Transient,
                },
                Utc::now().timestamp(),
            ) {
                tracing::warn!(%account_id, %err, "weekly-window scheduler could not defer activation");
            }
            record_status(
                &mut statuses,
                &account_id,
                WeeklyWindowStatus::Retrying(remaining),
            );
            continue;
        };
        let outcome =
            auto_redeem_resets::activate_weekly(config, &store, &account_id, &reset_lease).await;
        let (refreshed_usage, refreshed_remaining) =
            if outcome == WeeklyWindowPingOutcome::Completed {
                let refreshed = account_usage::load(
                    &config.auth_config(),
                    &[(account_id.clone(), account_home)],
                    &store,
                )
                .await;
                let refreshed_account_usage = refreshed.usage.get(&account_id);
                (
                    weekly_usage(refreshed_account_usage),
                    refreshed_account_usage.and_then(|usage| usage.weekly_remaining_percent),
                )
            } else {
                (WeeklyWindowUsage::Missing, remaining)
            };
        let status = match outcome {
            WeeklyWindowPingOutcome::Completed => WeeklyWindowStatus::Started(refreshed_remaining),
            WeeklyWindowPingOutcome::LoginRequired
            | WeeklyWindowPingOutcome::AuthenticationRecovery => WeeklyWindowStatus::SignInRequired,
            WeeklyWindowPingOutcome::LocalSetup
            | WeeklyWindowPingOutcome::Rejected { .. }
            | WeeklyWindowPingOutcome::Ambiguous { .. } => WeeklyWindowStatus::Retrying(remaining),
            WeeklyWindowPingOutcome::UnsupportedConfiguration
            | WeeklyWindowPingOutcome::UnsupportedRouting => WeeklyWindowStatus::Failed,
        };
        if let Err(err) = attempt.finish(
            attempt_outcome(outcome, refreshed_usage),
            Utc::now().timestamp(),
        ) {
            tracing::warn!(%account_id, %err, "weekly-window scheduler could not finish attempt");
            record_status(&mut statuses, &account_id, WeeklyWindowStatus::Failed);
        } else {
            record_status(&mut statuses, &account_id, status);
        }
    }
    if !control.has_changed().unwrap_or(true) {
        schedule.statuses.push((plan.workspaces, statuses.clone()));
        schedule.save(&path);
        *status_sink
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner) = statuses;
    }
    poll_notices(&notices, &store, &app_event_tx);
    (settings, Some(plan.next))
}

fn poll_notices(
    notices: &Mutex<auto_redeem_resets::CompletionNotices>,
    store: &AccountStore,
    app_event_tx: &AppEventSender,
) {
    notices
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .poll(store, app_event_tx);
}

fn record_status(
    statuses: &mut HashMap<AccountId, WeeklyWindowStatus>,
    account_id: &AccountId,
    status: WeeklyWindowStatus,
) {
    if statuses.len() < MAX_STATUS_ACCOUNTS || statuses.contains_key(account_id) {
        statuses.insert(account_id.clone(), status);
    }
}

fn weekly_usage(usage: Option<&account_usage::AccountUsage>) -> WeeklyWindowUsage {
    let Some(usage) = usage else {
        return WeeklyWindowUsage::Missing;
    };
    match usage.weekly_unused {
        Some(unused) => WeeklyWindowUsage::Present {
            unused,
            resets_at: usage.weekly_reset_at,
        },
        None => WeeklyWindowUsage::Missing,
    }
}

fn attempt_outcome(
    outcome: WeeklyWindowPingOutcome,
    refreshed_usage: WeeklyWindowUsage,
) -> WeeklyWindowAttemptOutcome {
    match outcome {
        WeeklyWindowPingOutcome::Completed => {
            WeeklyWindowAttemptOutcome::Completed { refreshed_usage }
        }
        WeeklyWindowPingOutcome::LocalSetup => WeeklyWindowAttemptOutcome::Retryable {
            error: WeeklyWindowRetryableError::LocalSetup,
        },
        WeeklyWindowPingOutcome::Rejected { status } => WeeklyWindowAttemptOutcome::Retryable {
            error: WeeklyWindowRetryableError::Rejected { status },
        },
        WeeklyWindowPingOutcome::LoginRequired => WeeklyWindowAttemptOutcome::Retryable {
            error: WeeklyWindowRetryableError::LoginRequired,
        },
        WeeklyWindowPingOutcome::AuthenticationRecovery => WeeklyWindowAttemptOutcome::Retryable {
            error: WeeklyWindowRetryableError::AuthenticationRecovery,
        },
        WeeklyWindowPingOutcome::Ambiguous { status } => {
            WeeklyWindowAttemptOutcome::Ambiguous { status }
        }
        WeeklyWindowPingOutcome::UnsupportedConfiguration => {
            WeeklyWindowAttemptOutcome::Unsupported {
                error: WeeklyWindowError::UnsupportedConfiguration,
            }
        }
        WeeklyWindowPingOutcome::UnsupportedRouting => WeeklyWindowAttemptOutcome::Unsupported {
            error: WeeklyWindowError::UnsupportedRouting,
        },
    }
}

#[cfg(test)]
#[path = "weekly_window_scheduler_tests.rs"]
mod tests;
