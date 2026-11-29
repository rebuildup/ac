//! Credential storage for the `AtCoder` session cookie (ADR-0005
//! invariant 5, spike #7 §「資格情報ストレージ設計」).
//!
//! The password is never stored — only the `REVEL_SESSION` cookie value
//! (plus auxiliary cookies) serialized by [`crate::cookie::CookieJar`].
//! The production backend is the OS credential store via `keyring`
//! (service `ac`, account `atcoder`); tests use [`MemoryStore`]. Cookie
//! values must never appear in logs, errors, or the repository.

use std::marker::PhantomData;
use std::sync::mpsc;
use std::time::Duration;

/// Upper bound for a credential-store read (issue #106). On macOS a
/// keychain ACL prompt can park the securityd IPC call
/// (`SecKeychainFindGenericPassword` + decrypt) indefinitely; reads
/// surface the same error path as any other store failure once this
/// bound elapses.
pub const STORE_READ_TIMEOUT: Duration = Duration::from_secs(15);

/// Upper bound for a credential-store write (issue #106). Writes get a
/// longer bound than reads because a timed-out write may still complete
/// in the background — callers must treat the timeout as "unconfirmed",
/// never as success.
pub const STORE_WRITE_TIMEOUT: Duration = Duration::from_secs(45);

/// Pending requests queued behind an in-flight store operation. The
/// worker is single-threaded, so during a hung call (e.g. a keychain
/// authorization dialog) each queued request is bounded work waiting to
/// time out; the cap keeps that backlog small.
const STORE_QUEUE_CAPACITY: usize = 8;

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
///
/// Calls into this backend can block indefinitely (a macOS keychain
/// authorization prompt parks the securityd IPC); production code must
/// go through [`OsCredentialStore`], which wraps it in
/// [`BoundedCredentialStore`]. Using `KeyringStore` directly bypasses
/// that bound (issue #106).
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

/// One store operation handed to the [`BoundedCredentialStore`] worker.
enum StoreRequest {
    Load(mpsc::Sender<Result<Option<String>, String>>),
    Store {
        serialized: String,
        reply: mpsc::Sender<Result<(), String>>,
    },
    Clear(mpsc::Sender<Result<(), String>>),
}

/// [`CredentialStore`] wrapper that bounds every operation (issue
/// #106).
///
/// The inner store runs on a single dedicated worker thread; callers
/// submit a request and wait on the reply channel with
/// [`STORE_READ_TIMEOUT`] (load) or [`STORE_WRITE_TIMEOUT`]
/// (store/clear). When the OS backend blocks — the macOS keychain ACL
/// prompt parks `securityd` IPC indefinitely — the caller gets a
/// timeout error instead of hanging, so [`crate::session::Client`]
/// degrades to anonymous mode exactly as it does for store errors
/// (issue #97).
///
/// A timed-out call may still be parked inside the backend; the worker
/// stays busy until it returns, and later requests queue (bounded by
/// [`STORE_QUEUE_CAPACITY`]) or fail fast with a "busy" error. At most
/// one worker thread — and therefore one parked backend call — exists
/// per wrapper, so repeated timeouts cannot leak threads unboundedly.
/// A write that times out may still complete in the background; it is
/// reported as an error, never as success.
pub struct BoundedCredentialStore<S> {
    requests: Option<mpsc::SyncSender<StoreRequest>>,
    read_timeout: Duration,
    write_timeout: Duration,
    _inner: PhantomData<S>,
}

impl<S: CredentialStore + 'static> BoundedCredentialStore<S> {
    /// Wraps `inner` with the default read/write bounds.
    #[must_use]
    pub fn new(inner: S) -> Self {
        Self::with_timeouts(inner, STORE_READ_TIMEOUT, STORE_WRITE_TIMEOUT)
    }

    /// Wraps `inner` with explicit bounds; tests use short timeouts.
    #[must_use]
    pub fn with_timeouts(inner: S, read_timeout: Duration, write_timeout: Duration) -> Self {
        let (requests, queue) = mpsc::sync_channel(STORE_QUEUE_CAPACITY);
        let worker = std::thread::Builder::new()
            .name("ac-credential-store".to_owned())
            .spawn(move || {
                while let Ok(request) = queue.recv() {
                    match request {
                        StoreRequest::Load(reply) => {
                            let _ = reply.send(inner.load());
                        }
                        StoreRequest::Store { serialized, reply } => {
                            let _ = reply.send(inner.store(&serialized));
                        }
                        StoreRequest::Clear(reply) => {
                            let _ = reply.send(inner.clear());
                        }
                    }
                }
            });
        Self {
            requests: worker.ok().map(|_| requests),
            read_timeout,
            write_timeout,
            _inner: PhantomData,
        }
    }

    /// Queues `request` for the worker.
    fn submit(&self, request: StoreRequest) -> Result<(), String> {
        let requests = self
            .requests
            .as_ref()
            .ok_or_else(|| "credential store worker is unavailable".to_owned())?;
        requests.try_send(request).map_err(|err| match err {
            mpsc::TrySendError::Full(_) => {
                "credential store is busy: a previous operation has not completed \
                 (on macOS a keychain authorization dialog may be waiting)"
                    .to_owned()
            }
            mpsc::TrySendError::Disconnected(_) => {
                "credential store worker is unavailable".to_owned()
            }
        })
    }

    /// Waits for the worker's reply up to `timeout`.
    fn wait<T>(
        reply: &mpsc::Receiver<Result<T, String>>,
        timeout: Duration,
        op: &str,
    ) -> Result<T, String> {
        match reply.recv_timeout(timeout) {
            Ok(result) => result,
            Err(mpsc::RecvTimeoutError::Timeout) => Err(format!(
                "credential store {op} timed out after {}s; on macOS a keychain \
                 authorization dialog may be waiting for approval — approve it \
                 (choose \"Always Allow\" to avoid repeats) or re-import the \
                 credential with `ac auth import`",
                timeout.as_secs()
            )),
            Err(mpsc::RecvTimeoutError::Disconnected) => {
                Err("credential store worker is unavailable".to_owned())
            }
        }
    }
}

impl<S: CredentialStore + 'static> CredentialStore for BoundedCredentialStore<S> {
    fn load(&self) -> Result<Option<String>, String> {
        let (reply, rx) = mpsc::channel();
        self.submit(StoreRequest::Load(reply))?;
        Self::wait(&rx, self.read_timeout, "read")
    }

    fn store(&self, serialized: &str) -> Result<(), String> {
        let (reply, rx) = mpsc::channel();
        self.submit(StoreRequest::Store {
            serialized: serialized.to_owned(),
            reply,
        })?;
        Self::wait(&rx, self.write_timeout, "write")
    }

    fn clear(&self) -> Result<(), String> {
        let (reply, rx) = mpsc::channel();
        self.submit(StoreRequest::Clear(reply))?;
        Self::wait(&rx, self.write_timeout, "clear")
    }
}

/// OS credential store that degrades instead of failing construction
/// (issue #97). When the platform backend cannot be opened, every
/// operation reports the recorded reason, so [`crate::session::Client`]
/// can fall back to anonymous operation: public fetches keep working
/// while `auth status`/`doctor` still surface the store failure.
///
/// The live backend is wrapped in [`BoundedCredentialStore`] so a
/// blocking OS call (issue #106) cannot hang any consumer.
pub enum OsCredentialStore {
    /// Live `keyring` backend behind the bounded worker.
    Keyring(BoundedCredentialStore<KeyringStore>),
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
            Ok(store) => Self::Keyring(BoundedCredentialStore::new(store)),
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

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Arc;
    use std::sync::atomic::{AtomicUsize, Ordering};

    /// Store whose operations sleep far longer than the test timeouts,
    /// simulating a keychain call parked on a user prompt (issue #106).
    struct SleepingStore {
        sleep: Duration,
        loads: AtomicUsize,
    }

    impl SleepingStore {
        fn new(sleep: Duration) -> Self {
            Self {
                sleep,
                loads: AtomicUsize::new(0),
            }
        }
    }

    impl CredentialStore for SleepingStore {
        fn load(&self) -> Result<Option<String>, String> {
            self.loads.fetch_add(1, Ordering::Relaxed);
            std::thread::sleep(self.sleep);
            Ok(None)
        }

        fn store(&self, _serialized: &str) -> Result<(), String> {
            std::thread::sleep(self.sleep);
            Ok(())
        }

        fn clear(&self) -> Result<(), String> {
            std::thread::sleep(self.sleep);
            Ok(())
        }
    }

    fn fast<S: CredentialStore + 'static>(inner: S) -> BoundedCredentialStore<S> {
        BoundedCredentialStore::with_timeouts(
            inner,
            Duration::from_millis(50),
            Duration::from_millis(80),
        )
    }

    #[test]
    fn bounded_store_passes_through_memory_backend() {
        let store = BoundedCredentialStore::new(MemoryStore::new());
        assert_eq!(store.load().expect("load"), None);
        store.store("jar").expect("store");
        assert_eq!(store.load().expect("load").as_deref(), Some("jar"));
        store.clear().expect("clear");
        assert_eq!(store.load().expect("load"), None);
    }

    #[test]
    fn load_times_out_instead_of_hanging() {
        let store = fast(SleepingStore::new(Duration::from_secs(30)));
        let started = std::time::Instant::now();
        let err = store.load().expect_err("load must time out");
        assert!(
            err.contains("timed out"),
            "timeout error should say so: {err}"
        );
        assert!(
            started.elapsed() < Duration::from_secs(5),
            "load returned after {:?}",
            started.elapsed()
        );
    }

    #[test]
    fn write_times_out_and_never_reports_success() {
        let store = fast(SleepingStore::new(Duration::from_secs(30)));
        let err = store.store("jar").expect_err("store must time out");
        assert!(err.contains("timed out"), "unexpected error: {err}");
        let err = store.clear().expect_err("clear must time out");
        assert!(err.contains("timed out"), "unexpected error: {err}");
    }

    #[test]
    fn queued_requests_fail_fast_while_worker_is_blocked() {
        // The worker is single-threaded: once the first load parks
        // inside the sleeping backend, the bounded queue fills and
        // further submissions report "busy" immediately rather than
        // queueing unboundedly.
        let store = Arc::new(fast(SleepingStore::new(Duration::from_secs(30))));
        let (done_tx, done_rx) = mpsc::channel();
        let worker_store = Arc::clone(&store);
        std::thread::spawn(move || {
            let _ = worker_store.load();
            let _ = done_tx.send(());
        });
        // Let the first load reach the worker.
        std::thread::sleep(Duration::from_millis(120));
        for _ in 0..STORE_QUEUE_CAPACITY + 2 {
            let _ = store.load();
        }
        let mut saw_busy = false;
        for _ in 0..STORE_QUEUE_CAPACITY + 2 {
            if let Err(err) = store.load() {
                if err.contains("busy") {
                    saw_busy = true;
                    break;
                }
            }
        }
        assert!(saw_busy, "expected a busy error once the queue filled");
        drop(done_rx);
    }
}
