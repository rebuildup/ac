//! Credential storage for the `AtCoder` session cookie (ADR-0005
//! invariant 5, spike #7 §「資格情報ストレージ設計」).
//!
//! The password is never stored — only the `REVEL_SESSION` cookie value
//! (plus auxiliary cookies) serialized by [`crate::cookie::CookieJar`].
//! The production backend is the OS credential store via `keyring`
//! (service `ac`, account `atcoder`); tests use [`MemoryStore`]. Cookie
//! values must never appear in logs, errors, or the repository.

/// Backend that persists the serialized cookie jar.
pub trait CredentialStore: Send + Sync {
    /// Loads the serialized jar, or `None` when nothing is stored.
    ///
    /// # Errors
    ///
    /// Returns a description when the backend cannot be read.
    fn load(&self) -> Result<Option<String>, String>;

    /// Persists the serialized jar, replacing any previous value.
    ///
    /// # Errors
    ///
    /// Returns a description when the backend cannot be written.
    fn store(&self, serialized: &str) -> Result<(), String>;

    /// Removes the stored value, if any.
    ///
    /// # Errors
    ///
    /// Returns a description when the backend cannot be cleared.
    fn clear(&self) -> Result<(), String>;
}

/// OS credential store backend (`keyring` crate).
///
/// Service `ac`, account `atcoder`, per the issue #19 contract.
pub struct KeyringStore {
    entry: keyring::Entry,
}

impl KeyringStore {
    /// Opens the `ac` / `atcoder` credential entry.
    ///
    /// # Errors
    ///
    /// Returns a description when the entry cannot be constructed
    /// (unsupported platform or store unavailable).
    pub fn new() -> Result<Self, String> {
        Self::with_service_account("ac", "atcoder")
    }

    /// Opens an entry under an explicit service/account pair.
    ///
    /// # Errors
    ///
    /// Returns a description when the entry cannot be constructed.
    pub fn with_service_account(service: &str, account: &str) -> Result<Self, String> {
        keyring::Entry::new(service, account)
            .map(|entry| Self { entry })
            .map_err(|err| err.to_string())
    }
}

impl CredentialStore for KeyringStore {
    fn load(&self) -> Result<Option<String>, String> {
        match self.entry.get_password() {
            Ok(value) => Ok(Some(value)),
            Err(keyring::Error::NoEntry) => Ok(None),
            Err(err) => Err(err.to_string()),
        }
    }

    fn store(&self, serialized: &str) -> Result<(), String> {
        self.entry
            .set_password(serialized)
            .map_err(|err| err.to_string())
    }

    fn clear(&self) -> Result<(), String> {
        match self.entry.delete_credential() {
            Ok(()) | Err(keyring::Error::NoEntry) => Ok(()),
            Err(err) => Err(err.to_string()),
        }
    }
}

/// OS credential store that degrades instead of failing construction
/// (issue #97). When the platform backend cannot be opened, every
/// operation reports the recorded reason, so [`crate::session::Client`]
/// can fall back to anonymous operation: public fetches keep working
/// while `auth status`/`doctor` still surface the store failure.
pub enum OsCredentialStore {
    /// Live `keyring` backend.
    Keyring(KeyringStore),
    /// Backend unavailable; `reason` is returned by every operation.
    Unavailable(String),
}

impl OsCredentialStore {
    /// Opens the platform credential store (`ac` / `atcoder`),
    /// degrading to [`OsCredentialStore::Unavailable`] when no backend
    /// exists.
    #[must_use]
    pub fn new() -> Self {
        Self::with_service_account("ac", "atcoder")
    }

    /// Opens an entry under an explicit service/account pair.
    #[must_use]
    pub fn with_service_account(service: &str, account: &str) -> Self {
        match KeyringStore::with_service_account(service, account) {
            Ok(store) => Self::Keyring(store),
            Err(reason) => Self::Unavailable(reason),
        }
    }
}

impl Default for OsCredentialStore {
    fn default() -> Self {
        Self::new()
    }
}

impl CredentialStore for OsCredentialStore {
    fn load(&self) -> Result<Option<String>, String> {
        match self {
            Self::Keyring(store) => store.load(),
            Self::Unavailable(reason) => Err(reason.clone()),
        }
    }

    fn store(&self, serialized: &str) -> Result<(), String> {
        match self {
            Self::Keyring(store) => store.store(serialized),
            Self::Unavailable(reason) => Err(reason.clone()),
        }
    }

    fn clear(&self) -> Result<(), String> {
        match self {
            Self::Keyring(store) => store.clear(),
            Self::Unavailable(reason) => Err(reason.clone()),
        }
    }
}

/// In-memory store for tests and offline tooling.
#[derive(Debug, Default)]
pub struct MemoryStore {
    value: std::sync::Mutex<Option<String>>,
}

impl MemoryStore {
    /// Empty store.
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }
}

impl CredentialStore for MemoryStore {
    fn load(&self) -> Result<Option<String>, String> {
        Ok(self
            .value
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .clone())
    }

    fn store(&self, serialized: &str) -> Result<(), String> {
        *self
            .value
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner) = Some(serialized.to_owned());
        Ok(())
    }

    fn clear(&self) -> Result<(), String> {
        *self
            .value
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner) = None;
        Ok(())
    }
}
