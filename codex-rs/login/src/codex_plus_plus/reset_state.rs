use super::AccountId;
use super::AccountStore;
use super::replace_file;
use crate::CodexAuth;
use crate::account_lease::AccountLease;
use serde::Deserialize;
use serde::Serialize;
use sha2::Digest;
use sha2::Sha256;
use std::fs::File;
use std::io;
use std::io::Read;
use std::io::Write;
use std::path::Path;
use std::path::PathBuf;
use std::time::Duration;
use std::time::Instant;

const STATE_FILE: &str = "rate-limit-reset-state.json";
const LOCK_FILE: &str = "rate-limit-reset.lock";
const MAX_STATE_BYTES: u64 = 4 * 1024;
const RESET_LEASE_POLL_INTERVAL: Duration = Duration::from_millis(25);
const STATE_VERSION: u8 = 1;

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "snake_case", tag = "type")]
pub enum ResetAttemptPhase {
    Redeeming {
        credit_id: String,
        redeem_request_id: String,
    },
    ActivatingWeekly,
    ManualRedeeming {
        redeem_request_id: String,
        credit_id: Option<String>,
    },
}

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
pub struct ResetCompletion {
    pub id: String,
    pub completed_at: i64,
    #[serde(default)]
    pub manual: bool,
    #[serde(default)]
    pub activation_pending: bool,
    #[serde(default)]
    pub weekly_before: Option<u8>,
    #[serde(default)]
    pub weekly_after: Option<u8>,
}

#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub struct ResetState {
    pub phase: Option<ResetAttemptPhase>,
    pub completion: Option<ResetCompletion>,
    pub previous: Vec<ResetCompletion>,
}

pub struct ResetMutationLease {
    state_path: PathBuf,
    _lease: AccountLease,
}

#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct PersistedState {
    version: u8,
    phase: Option<ResetAttemptPhase>,
    completion: Option<ResetCompletion>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    previous: Vec<ResetCompletion>,
}

impl PersistedState {
    fn new() -> Self {
        Self {
            version: STATE_VERSION,
            phase: None,
            completion: None,
            previous: Vec::new(),
        }
    }
}

impl AccountStore {
    pub async fn acquire_reset_mutation_lease_for_auth(
        &self,
        auth: &CodexAuth,
        deadline: Instant,
    ) -> io::Result<Option<ResetMutationLease>> {
        let account_id = match auth {
            CodexAuth::Chatgpt(_) | CodexAuth::ChatgptAuthTokens(_) => {
                let tokens = auth.get_token_data()?;
                match super::account_id_for_token_data(&tokens) {
                    Ok(account_id) => account_id,
                    Err(err) if err.kind() == io::ErrorKind::InvalidInput => return Ok(None),
                    Err(err) => return Err(err),
                }
            }
            CodexAuth::AgentIdentity(auth) => super::account_id_for_workspace(auth.account_id()),
            CodexAuth::PersonalAccessToken(auth) => {
                super::account_id_for_workspace(auth.account_id())
            }
            CodexAuth::ApiKey(_)
            | CodexAuth::Headers(_)
            | CodexAuth::BedrockApiKey(_)
            | CodexAuth::BedrockAccessKeys(_) => {
                return Ok(None);
            }
        };
        loop {
            let store = self.clone();
            let account_id = account_id.clone();
            let lease = tokio::time::timeout_at(
                tokio::time::Instant::from_std(deadline),
                tokio::task::spawn_blocking(move || {
                    store.try_acquire_reset_mutation_lease(&account_id)
                }),
            )
            .await
            .map_err(|_| reset_lease_timeout())?
            .map_err(|err| {
                io::Error::other(format!("failed to join reset lease lookup: {err}"))
            })??;
            if let Some(lease) = lease {
                if Instant::now() < deadline {
                    return Ok(Some(lease));
                }
                drop(lease);
                return Err(reset_lease_timeout());
            }
            let now = Instant::now();
            if now >= deadline {
                return Err(reset_lease_timeout());
            }
            tokio::time::sleep((deadline - now).min(RESET_LEASE_POLL_INTERVAL)).await;
        }
    }

    pub fn acquire_reset_mutation_lease(
        &self,
        account_id: &AccountId,
    ) -> io::Result<ResetMutationLease> {
        let account_home = self.account_home(account_id);
        let lease = AccountLease::acquire(&account_home.join(LOCK_FILE))?;
        Ok(ResetMutationLease {
            state_path: account_home.join(STATE_FILE),
            _lease: lease,
        })
    }

    pub fn try_acquire_reset_mutation_lease(
        &self,
        account_id: &AccountId,
    ) -> io::Result<Option<ResetMutationLease>> {
        self.try_acquire_reset_mutation_lease_for_home(&self.account_home(account_id))
    }

    pub(crate) fn try_acquire_reset_mutation_lease_for_home(
        &self,
        account_home: &Path,
    ) -> io::Result<Option<ResetMutationLease>> {
        AccountLease::try_acquire(&account_home.join(LOCK_FILE)).map(|lease| {
            lease.map(|_lease| ResetMutationLease {
                state_path: account_home.join(STATE_FILE),
                _lease,
            })
        })
    }
}

impl ResetMutationLease {
    pub fn state(&self) -> io::Result<ResetState> {
        read_state(&self.state_path).map(|state| ResetState {
            phase: state.phase,
            completion: state.completion,
            previous: state.previous,
        })
    }

    pub fn load_or_begin(&mut self, credit_id: &str) -> io::Result<ResetAttemptPhase> {
        if credit_id.is_empty() {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "reset credit id must not be empty",
            ));
        }
        let mut state = read_state(&self.state_path)?;
        // A confirmed spend may still need a weekly ping. Keep that obligation
        // on the receipt while another exact credit is in flight.
        if let Some(phase) = state.phase
            && phase != ResetAttemptPhase::ActivatingWeekly
        {
            return Ok(phase);
        }
        let phase = ResetAttemptPhase::Redeeming {
            credit_id: credit_id.to_string(),
            redeem_request_id: self.credit_key(credit_id)?,
        };
        state.phase = Some(phase.clone());
        write_state(&self.state_path, &state)?;
        Ok(phase)
    }

    fn credit_key(&self, credit_id: &str) -> io::Result<String> {
        // AccountStore::account_home names the directory by stable AccountId.
        let account_id = self
            .state_path
            .parent()
            .and_then(Path::file_name)
            .and_then(|name| name.to_str())
            .ok_or_else(|| invalid_state("missing reset account id"))?;
        Ok(reset_request_id(account_id, credit_id))
    }

    pub fn confirm_redeemed(
        &mut self,
        redeem_request_id: &str,
        completed_at: i64,
        weekly_before: Option<u8>,
    ) -> io::Result<bool> {
        let mut state = read_state(&self.state_path)?;
        let Some(ResetAttemptPhase::Redeeming {
            credit_id,
            redeem_request_id: current,
        }) = &state.phase
        else {
            return Ok(false);
        };
        if current != redeem_request_id {
            return Ok(false);
        }
        // Keep the original UUID through replay. Once confirmed, identify the
        // receipt by credit even if an older client chose a random request UUID.
        let id = self.credit_key(credit_id)?;
        state.phase = Some(ResetAttemptPhase::ActivatingWeekly);
        if let Some(previous) = state.completion.take()
            && !previous.manual
        {
            state.previous.push(previous);
        }
        state.completion = Some(ResetCompletion {
            id,
            completed_at,
            manual: false,
            activation_pending: true,
            weekly_before,
            weekly_after: None,
        });
        write_state(&self.state_path, &state)?;
        Ok(true)
    }

    pub fn record_weekly_after(&mut self, remaining: u8) -> io::Result<()> {
        let mut state = read_state(&self.state_path)?;
        if state.phase == Some(ResetAttemptPhase::ActivatingWeekly)
            && let Some(completion) = &mut state.completion
        {
            completion.weekly_after = Some(remaining);
            write_state(&self.state_path, &state)?;
        }
        Ok(())
    }

    pub fn clear_redeeming(&mut self, redeem_request_id: &str) -> io::Result<bool> {
        let mut state = read_state(&self.state_path)?;
        let matches = matches!(
            state.phase.as_ref(),
            Some(ResetAttemptPhase::Redeeming {
                redeem_request_id: current,
                ..
            }) if current == redeem_request_id
        );
        if !matches {
            return Ok(false);
        }
        state.phase = state
            .completion
            .as_ref()
            .filter(|receipt| receipt.activation_pending)
            .map(|_| ResetAttemptPhase::ActivatingWeekly);
        write_state(&self.state_path, &state)?;
        Ok(true)
    }

    pub fn finish_weekly_activation(&mut self) -> io::Result<bool> {
        let mut state = read_state(&self.state_path)?;
        let Some(completion) = state
            .completion
            .as_mut()
            .filter(|item| item.activation_pending)
        else {
            return Ok(false);
        };
        completion.activation_pending = false;
        if state.phase == Some(ResetAttemptPhase::ActivatingWeekly) {
            state.phase = None;
        }
        write_state(&self.state_path, &state)?;
        Ok(true)
    }
}

impl AccountId {
    pub fn reset_request_id(&self, credit_id: &str) -> String {
        reset_request_id(self.as_str(), credit_id)
    }
}

fn reset_request_id(account_id: &str, credit_id: &str) -> String {
    const HEX: &[u8; 16] = b"0123456789abcdef";
    // UUIDv8. Keep this encoding stable across clients and upgrades.
    let mut bytes = Sha256::new()
        .chain_update(b"codex++/reset/v1\0")
        .chain_update(account_id)
        .chain_update(b"\0")
        .chain_update(credit_id)
        .finalize();
    bytes[6] = (bytes[6] & 0x0f) | 0x80;
    bytes[8] = (bytes[8] & 0x3f) | 0x80;
    let mut id = String::with_capacity(36);
    for (index, byte) in bytes.into_iter().take(16).enumerate() {
        if matches!(index, 4 | 6 | 8 | 10) {
            id.push('-');
        }
        id.push(char::from(HEX[usize::from(byte >> 4)]));
        id.push(char::from(HEX[usize::from(byte & 0x0f)]));
    }
    id
}

fn read_state(path: &Path) -> io::Result<PersistedState> {
    let file = match File::open(path) {
        Ok(file) => file,
        Err(err) if err.kind() == io::ErrorKind::NotFound => return Ok(PersistedState::new()),
        Err(err) => return Err(err),
    };
    let mut bytes = Vec::new();
    Read::take(file, MAX_STATE_BYTES + 1).read_to_end(&mut bytes)?;
    if bytes.len() as u64 > MAX_STATE_BYTES {
        return Err(invalid_state("rate limit reset state is too large"));
    }
    let mut state: PersistedState = serde_json::from_slice(&bytes)
        .map_err(|err| invalid_state(format!("invalid rate limit reset state: {err}")))?;
    if state.version != STATE_VERSION {
        let version = state.version;
        return Err(invalid_state(format!(
            "unsupported rate limit reset state version {version}"
        )));
    }
    // Older receipts tracked activation only in the phase.
    if state.phase == Some(ResetAttemptPhase::ActivatingWeekly)
        && let Some(receipt) = &mut state.completion
    {
        receipt.activation_pending = true;
    }
    Ok(state)
}

fn write_state(path: &Path, state: &PersistedState) -> io::Result<()> {
    // Evict only older notices. Never crowd out an active request or its receipt.
    let mut state = state.clone();
    let mut bytes = serde_json::to_vec(&state).map_err(io::Error::other)?;
    while bytes.len() as u64 > MAX_STATE_BYTES && !state.previous.is_empty() {
        state.previous.remove(0);
        bytes = serde_json::to_vec(&state).map_err(io::Error::other)?;
    }
    if bytes.len() as u64 > MAX_STATE_BYTES {
        return Err(io::Error::other("rate limit reset state is too large"));
    }
    let parent = path.parent().ok_or(io::ErrorKind::InvalidInput)?;
    std::fs::create_dir_all(parent)?;
    let temp_path = parent.join("rate-limit-reset-state.json.tmp");
    let mut file = File::create(&temp_path)?;
    file.write_all(&bytes)?;
    file.sync_all()?;
    replace_file(&temp_path, path)?;
    #[cfg(not(windows))]
    File::open(parent)?.sync_all()?;
    Ok(())
}

fn invalid_state(message: impl Into<String>) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, message.into())
}

fn reset_lease_timeout() -> io::Error {
    io::Error::new(
        io::ErrorKind::TimedOut,
        "rate limit reset lease acquisition timed out",
    )
}

#[cfg(test)]
#[path = "reset_state_tests.rs"]
mod tests;
