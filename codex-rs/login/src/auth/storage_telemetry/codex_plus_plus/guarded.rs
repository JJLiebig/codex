use super::*;
#[cfg(test)]
use crate::account_lease::AuthRefreshGuard;

impl ObservedStorage {
    pub(super) fn save_preserving_fallback(&self, auth: &AuthDotJson) -> std::io::Result<()> {
        let mut telemetry = telemetry(self.mode, self.kind, Operation::Save);
        let result = self.inner.save_preserving_file(auth);
        telemetry.record_save_attempt(self.store(), &result);
        if self.mode == AuthCredentialsStoreMode::Keyring
            && let Err(error) = &result
        {
            telemetry.record_secure_error(error);
        }
        result
    }
}

#[cfg(test)]
#[path = "guarded_tests.rs"]
mod tests;
