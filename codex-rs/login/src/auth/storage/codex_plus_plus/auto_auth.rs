use super::super::AuthDotJson;
use super::super::AuthStorageBackend;
use super::super::AutoAuthStorage;
use super::super::storage_telemetry;
use codex_config::types::AuthCredentialsStoreMode;
use codex_otel::auth_storage::Operation;
use codex_otel::auth_storage::Store;
use tracing::warn;

impl AutoAuthStorage {
    pub(in crate::auth::storage) fn save_auto(&self, auth: &AuthDotJson) -> std::io::Result<()> {
        let mut telemetry = storage_telemetry::telemetry(
            AuthCredentialsStoreMode::Auto,
            self.keyring_backend_kind,
            Operation::Save,
        );
        if self.file_authority.is_active()? {
            let result = self.file_storage.save(auth);
            telemetry.record_save_attempt(Store::File, &result);
            return result;
        }
        let result = self.keyring_storage.save(auth);
        telemetry.record_save_attempt(
            storage_telemetry::keyring_store(self.keyring_backend_kind),
            &result,
        );
        match result {
            Ok(()) => Ok(()),
            Err(err) => {
                warn!("failed to save auth to keyring, falling back to file storage: {err}");
                telemetry.record_secure_error(&err);
                self.file_authority.activate()?;
                let result = self.file_storage.save(auth);
                telemetry.record_save_attempt(Store::File, &result);
                result
            }
        }
    }
}

#[cfg(test)]
#[path = "auto_auth_tests.rs"]
mod tests;
