//! Conditional root handoff under the upstream credential commit lock.
use super::*;

pub(in crate::auth::storage) fn save_file_if_unchanged(
    home: &Path,
    expected: &AuthDotJson,
    auth: &AuthDotJson,
    guard: &AuthRefreshGuard,
) -> std::io::Result<()> {
    let storage = create_auth_storage(
        home.to_path_buf(),
        AuthCredentialsStoreMode::File,
        AuthKeyringBackendKind::default(),
    );
    let _commit = storage.lock()?;
    if storage.load_with_guard(guard)?.as_ref() != Some(expected) {
        return Err(std::io::Error::new(
            std::io::ErrorKind::WouldBlock,
            "Account credentials changed before root handoff.",
        ));
    }
    storage.compare_and_save_locked(expected, auth)
}

impl CommittedStorage {
    pub(super) fn auto_read_guard(&self) -> std::io::Result<Option<AuthRefreshGuard>> {
        (self.mode == AuthCredentialsStoreMode::Auto)
            .then(|| AuthRefreshGuard::acquire(&self.home))
            .transpose()
    }

    pub(in crate::auth) fn load_with_guard(
        &self,
        guard: &AuthRefreshGuard,
    ) -> std::io::Result<Option<AuthDotJson>> {
        guard.ensure_matches(&self.home)?;
        self.inner.load_active(self.saved_accounts_enabled())
    }

    // Import and selection update the active credential, even when the CLI
    // has no feature assignment. Keep any other saved login in its own store.
    pub(in crate::auth) fn save_with_guard(
        &self,
        auth: &AuthDotJson,
        guard: &AuthRefreshGuard,
    ) -> std::io::Result<()> {
        guard.ensure_matches(&self.home)?;
        let _commit = self.lock()?;
        if auth.resolved_mode() == AuthMode::Chatgpt
            && self.mode != AuthCredentialsStoreMode::Ephemeral
            && let Some(mut document) = self.inner.load_document()?
            && !document.other_sessions.is_empty()
        {
            if document.active.id().is_some()
                && document.active.id() == saved_sessions::credential_id(auth)
            {
                document.active.auth = auth.clone();
            } else {
                document.install(auth.clone())?;
            }
            return self.inner.save_linked(&document);
        }
        self.inner.save(auth)
    }

    pub(in crate::auth) fn save_preserving_file(&self, auth: &AuthDotJson) -> std::io::Result<()> {
        let _commit = self.lock()?;
        self.inner.save_preserving_file(auth)
    }

    pub(in crate::auth) fn delete_with_guard(
        &self,
        guard: &AuthRefreshGuard,
    ) -> std::io::Result<bool> {
        self.delete_for_logout_with_guard(guard, /*grants*/ None)
    }

    pub(in crate::auth) fn delete_for_logout_with_guard(
        &self,
        guard: &AuthRefreshGuard,
        grants: Option<&mut Vec<AuthDotJson>>,
    ) -> std::io::Result<bool> {
        guard.ensure_matches(&self.home)?;
        let _commit = self.lock()?;
        self.inner.delete_for_logout(grants)
    }
}
