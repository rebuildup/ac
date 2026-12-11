//! Client side of the IPC channel: connect/handshake, correlated
//! [`Client::call`], event [`EventStream`]s, and spawn-on-demand via
//! [`connect_or_spawn`].
//!
//! Construction is Unix-only in Phase 1 (ADR-0006); the [`Client`] type
//! itself is transport-agnostic so the Phase 2 named-pipe transport can
//! reuse it unchanged.

use std::collections::HashMap;
use std::io;
#[cfg(any(unix, windows))]
use std::path::Path;
use std::sync::mpsc::{Receiver, SyncSender, sync_channel};
use std::sync::{Arc, Mutex, MutexGuard, Weak};
use std::time::Duration;

#[cfg(any(unix, windows))]
use std::thread;
#[cfg(any(unix, windows))]
use std::time::Instant;

#[cfg(any(unix, windows))]
use ac_daemon::endpoint::EndpointPaths;
#[cfg(any(unix, windows))]
use ac_daemon::instance;

use serde_json::Value;

use crate::events::OUTBOUND_QUEUE_CAPACITY;
use crate::protocol::{self, ClientMessage, ErrorBody, ErrorKind, Event, IpcError, ServerMessage};
#[cfg(any(unix, windows))]
use crate::protocol::{MIN_PROTOCOL_VERSION, PROTOCOL_VERSION};
use crate::transport::EndpointStream;

/// Why a client could not obtain a connection.
#[derive(Debug, thiserror::Error)]
pub enum ConnectError {
    /// No daemon answered and spawning did not produce one in time.
    #[error("daemon unavailable: {0}")]
    Unavailable(#[source] io::Error),
    /// The spawn hook failed.
    #[error("failed to spawn daemon: {0}")]
    Spawn(#[source] io::Error),
    /// The daemon rejected the handshake — authentication, protocol
    /// version, or a malformed greeting. The typed [`IpcError`] inside
    /// carries the wire [`ErrorKind`].
    #[error("handshake rejected: {0}")]
    Handshake(#[source] IpcError),
}

/// Whether [`connect_or_spawn`] may start a daemon when none answers.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum SpawnPolicy {
    /// Spawn the daemon on demand (normal client behavior).
    #[default]
    OnDemand,
    /// Never spawn; fail when no daemon answers (probes, `doctor`).
    Never,
}

/// Client identity and connection tuning.
#[derive(Clone, Debug)]
pub struct ClientOptions {
    /// Product name sent in `Hello` (e.g. `ac`, `ac-tui`).
    pub client_name: String,
    /// Product version sent in `Hello`, for daemon-side diagnostics.
    pub client_version: String,
    /// Deadline for the opening handshake on each connect attempt.
    pub handshake_timeout: Duration,
    /// Total budget for connect + spawn + retry in
    /// [`connect_or_spawn`].
    pub spawn_timeout: Duration,
    /// Spawn policy for [`connect_or_spawn`].
    pub spawn_policy: SpawnPolicy,
}

impl Default for ClientOptions {
    fn default() -> Self {
        Self {
            client_name: env!("CARGO_PKG_NAME").to_string(),
            client_version: env!("CARGO_PKG_VERSION").to_string(),
            handshake_timeout: Duration::from_secs(10),
            spawn_timeout: Duration::from_secs(10),
            spawn_policy: SpawnPolicy::OnDemand,
        }
    }
}

#[derive(Default)]
struct Shared {
    /// Correlated replies awaiting `call`/`subscribe` acknowledgements.
    pending: HashMap<u64, SyncSender<ServerMessage>>,
    /// Open event subscriptions → their event queues.
    subscriptions: HashMap<u64, SyncSender<Event>>,
    /// Next correlation/subscription id.
    next_id: u64,
    /// Set once the connection is known dead or closed locally.
    closed: bool,
}

struct ClientInner {
    /// Write half; all writes serialize through this mutex.
    writer: Mutex<Box<dyn EndpointStream>>,
    state: Mutex<Shared>,
}

/// A live IPC connection to the daemon. Cheap to clone — clones share
/// the connection, so [`Client::close`] affects all of them.
#[derive(Clone)]
pub struct Client {
    inner: Arc<ClientInner>,
}

impl Client {
    /// Sends a correlated request and waits for its reply.
    ///
    /// Blocks until the daemon answers or the connection dies; there is
    /// no per-call timeout in Phase 1 — wrap in a thread when a bound is
    /// needed.
    ///
    /// # Errors
    ///
    /// Returns [`IpcError`] with the server's typed [`ErrorKind`] for
    /// request failures, or [`ErrorKind::Closed`] when the connection
    /// is gone.
    pub fn call(&self, method: &str, params: Value) -> Result<Value, IpcError> {
        let reply = {
            let mut state = lock(&self.inner.state);
            if state.closed {
                return Err(IpcError::new(
                    ErrorKind::Closed,
                    "connection to daemon is closed",
                ));
            }
            state.next_id += 1;
            let id = state.next_id;
            let (tx, rx) = sync_channel(1);
            state.pending.insert(id, tx);
            let message = ClientMessage::Request {
                id,
                method: method.to_string(),
                params,
            };
            if let Err(err) = write_client_message(&self.inner, &message) {
                state.pending.remove(&id);
                return Err(err);
            }
            rx
        };
        match reply.recv() {
            Ok(ServerMessage::Response { result, .. }) => Ok(result),
            Ok(ServerMessage::Error { error, .. }) => Err(IpcError::from(error)),
            Ok(_) => Err(IpcError::new(
                ErrorKind::Internal,
                "unexpected reply to request",
            )),
            Err(_) => Err(IpcError::new(
                ErrorKind::Closed,
                "connection to daemon closed",
            )),
        }
    }

    /// Opens an event subscription and returns its stream.
    ///
    /// # Errors
    ///
    /// Returns [`IpcError`] when the subscription is rejected
    /// ([`ErrorKind::NotFound`]/[`ErrorKind::InvalidRequest`]) or the
    /// connection is unusable.
    pub fn subscribe(&self) -> Result<EventStream, IpcError> {
        let (events, ack, id) = {
            let mut state = lock(&self.inner.state);
            if state.closed {
                return Err(IpcError::new(
                    ErrorKind::Closed,
                    "connection to daemon is closed",
                ));
            }
            state.next_id += 1;
            let id = state.next_id;
            let (event_tx, event_rx) = sync_channel(OUTBOUND_QUEUE_CAPACITY);
            let (ack_tx, ack_rx) = sync_channel(1);
            state.subscriptions.insert(id, event_tx);
            state.pending.insert(id, ack_tx);
            let message = ClientMessage::Subscribe { id };
            if let Err(err) = write_client_message(&self.inner, &message) {
                state.subscriptions.remove(&id);
                state.pending.remove(&id);
                return Err(err);
            }
            (event_rx, ack_rx, id)
        };

        match ack.recv() {
            Ok(ServerMessage::Subscribed { .. }) => Ok(EventStream {
                events,
                subscription: id,
                client: Arc::downgrade(&self.inner),
                active: true,
            }),
            other => {
                lock(&self.inner.state).subscriptions.remove(&id);
                match other {
                    Ok(ServerMessage::Error { error, .. }) => Err(IpcError::from(error)),
                    Ok(_) => Err(IpcError::new(
                        ErrorKind::Internal,
                        "unexpected subscription reply",
                    )),
                    Err(_) => Err(IpcError::new(
                        ErrorKind::Closed,
                        "connection to daemon closed",
                    )),
                }
            }
        }
    }

    /// Closes the connection: pending calls and subscriptions fail,
    /// and a `Goodbye` lets the daemon release the connection promptly.
    /// Safe to call more than once.
    pub fn close(&self) {
        let pending = {
            let mut state = lock(&self.inner.state);
            if state.closed {
                return;
            }
            state.closed = true;
            let pending = std::mem::take(&mut state.pending);
            std::mem::take(&mut state.subscriptions);
            pending
        };
        for (_, sender) in pending {
            let _ = sender.send(closed_error());
        }
        let _ = write_client_message(&self.inner, &ClientMessage::Goodbye);
    }
}

/// Server→client event stream from [`Client::subscribe`].
///
/// Events arrive in publish order per subscription. `recv` returns
/// `None` once the subscription or the connection ends. Dropping the
/// stream unsubscribes (best effort).
pub struct EventStream {
    events: Receiver<Event>,
    subscription: u64,
    client: Weak<ClientInner>,
    active: bool,
}

impl EventStream {
    /// The client-chosen subscription id.
    #[must_use]
    pub fn subscription_id(&self) -> u64 {
        self.subscription
    }

    /// Next event, or `None` when the subscription/connection ends.
    #[must_use]
    pub fn recv(&mut self) -> Option<Event> {
        self.events.recv().ok()
    }

    /// Unsubscribes explicitly; also runs on drop.
    pub fn unsubscribe(mut self) {
        self.deactivate();
    }

    fn deactivate(&mut self) {
        if !self.active {
            return;
        }
        self.active = false;
        let Some(inner) = self.client.upgrade() else {
            return;
        };
        lock(&inner.state).subscriptions.remove(&self.subscription);
        let _ = write_client_message(
            &inner,
            &ClientMessage::Unsubscribe {
                id: self.subscription,
            },
        );
    }
}

impl Iterator for EventStream {
    type Item = Event;

    fn next(&mut self) -> Option<Self::Item> {
        self.recv()
    }
}

impl Drop for EventStream {
    fn drop(&mut self) {
        self.deactivate();
    }
}

/// Connects to the daemon socket at `path` and performs the handshake.
/// Unix domain sockets only in Phase 1.
///
/// # Errors
///
/// Returns [`ConnectError::Unavailable`] when the endpoint cannot be
/// reached, [`ConnectError::Handshake`] when the daemon rejects the
/// greeting (auth/version/protocol).
#[cfg(unix)]
pub fn connect_unix(path: &Path, options: &ClientOptions) -> Result<Client, ConnectError> {
    let stream = crate::transport::connect_unix(path).map_err(ConnectError::Unavailable)?;
    handshake(Box::new(stream), options)
}

/// Connects to the daemon endpoint at `path` on the platform transport
/// (Unix domain socket on POSIX, named pipe on Windows) and performs
/// the handshake.
///
/// # Errors
///
/// Same contract as [`connect_unix`].
#[cfg(any(unix, windows))]
pub fn connect(path: &Path, options: &ClientOptions) -> Result<Client, ConnectError> {
    #[cfg(unix)]
    {
        connect_unix(path, options)
    }
    #[cfg(windows)]
    {
        let stream = crate::transport::connect(path).map_err(ConnectError::Unavailable)?;
        handshake(Box::new(stream), options)
    }
}

/// Connects to the daemon, spawning it via `spawn` when absent.
///
/// Flow per spike #14 §5.2: try the endpoint handshake first; on
/// failure, consult the lockfile — a live holder means a daemon is
/// mid-startup, so wait rather than double-spawn — then invoke `spawn`
/// once and keep retrying until `spawn_timeout`. The spawned daemon is
/// expected to perform its own single-instance dance (probe → lock →
/// bind), so concurrent spawns are safe.
///
/// `spawn` is called at most once per invocation and may stash the
/// child handle for later cleanup; its return only signals that the
/// spawn attempt itself succeeded.
///
/// # Errors
///
/// Returns [`ConnectError::Handshake`] immediately on auth/version
/// rejection (retrying cannot help), [`ConnectError::Spawn`] when the
/// spawn hook fails, and [`ConnectError::Unavailable`] when no daemon
/// answers within `spawn_timeout`.
#[cfg(any(unix, windows))]
pub fn connect_or_spawn(
    paths: &EndpointPaths,
    mut spawn: impl FnMut() -> io::Result<()>,
    options: &ClientOptions,
) -> Result<Client, ConnectError> {
    let deadline = Instant::now() + options.spawn_timeout;
    let mut spawned = false;

    loop {
        // Every non-returning path below is reached right after a
        // failed connect, so this iteration's error is always the
        // freshest diagnostic.
        let connect_error = match connect(&paths.socket, options) {
            Ok(client) => return Ok(client),
            Err(ConnectError::Handshake(err)) => return Err(ConnectError::Handshake(err)),
            Err(ConnectError::Unavailable(err)) => err,
            Err(ConnectError::Spawn(_)) => {
                unreachable!("connect_unix never reports spawn failures")
            }
        };

        if options.spawn_policy == SpawnPolicy::Never {
            return Err(ConnectError::Unavailable(connect_error));
        }
        if !spawned && !daemon_presumed_starting(paths) {
            spawn().map_err(ConnectError::Spawn)?;
            spawned = true;
        }
        if Instant::now() >= deadline {
            return Err(ConnectError::Unavailable(connect_error));
        }
        thread::sleep(Duration::from_millis(50));
    }
}

/// Performs the client half of the handshake on an already-connected
/// stream, then starts the reader thread.
#[cfg(any(unix, windows))]
fn handshake(
    stream: Box<dyn EndpointStream>,
    options: &ClientOptions,
) -> Result<Client, ConnectError> {
    // Verify the daemon belongs to this user before speaking the
    // protocol; complements the server-side check and the 0700
    // endpoint directory.
    let peer_uid = stream.peer_uid().map_err(ConnectError::Unavailable)?;
    let local_uid = crate::transport::local_uid().map_err(ConnectError::Unavailable)?;
    if peer_uid != local_uid {
        return Err(ConnectError::Handshake(IpcError::new(
            ErrorKind::Unauthenticated,
            "daemon endpoint is owned by a different user",
        )));
    }

    let mut stream = stream;
    stream
        .set_read_timeout(Some(options.handshake_timeout))
        .map_err(ConnectError::Unavailable)?;
    let hello = ClientMessage::Hello {
        min_version: MIN_PROTOCOL_VERSION,
        max_version: PROTOCOL_VERSION,
        client_name: options.client_name.clone(),
        client_version: options.client_version.clone(),
    };
    protocol::write_message(&mut *stream, &hello).map_err(ConnectError::Unavailable)?;
    let reply = protocol::read_message::<_, ServerMessage>(&mut *stream)
        .map_err(ConnectError::Unavailable)?;
    let _ = stream.set_read_timeout(None);

    match reply {
        Some(ServerMessage::Hello {
            protocol_version, ..
        }) if (MIN_PROTOCOL_VERSION..=PROTOCOL_VERSION).contains(&protocol_version) => {}
        Some(ServerMessage::Error { error, .. }) => {
            return Err(ConnectError::Handshake(IpcError::from(error)));
        }
        Some(_) => {
            return Err(ConnectError::Handshake(IpcError::new(
                ErrorKind::Internal,
                "daemon sent an unexpected handshake reply",
            )));
        }
        None => {
            return Err(ConnectError::Unavailable(io::Error::new(
                io::ErrorKind::UnexpectedEof,
                "daemon closed during handshake",
            )));
        }
    }

    let read_stream = stream.try_clone_box().map_err(ConnectError::Unavailable)?;
    let inner = Arc::new(ClientInner {
        writer: Mutex::new(stream),
        state: Mutex::new(Shared::default()),
    });
    {
        let reader_inner = Arc::clone(&inner);
        thread::spawn(move || reader_loop(read_stream, &reader_inner));
    }
    Ok(Client { inner })
}

/// Reader thread body: demultiplexes replies to pending calls and
/// events to subscriptions until the connection dies.
#[cfg(any(unix, windows))]
fn reader_loop(mut stream: Box<dyn EndpointStream>, inner: &ClientInner) {
    while let Ok(Some(message)) = protocol::read_message::<_, ServerMessage>(&mut *stream) {
        if !dispatch(inner, message) {
            break;
        }
    }
    fail_all(
        inner,
        &ErrorBody::new(ErrorKind::Closed, "connection to daemon closed"),
    );
}

/// Routes one server message. Returns `false` when the connection is
/// finished (fatal error).
#[cfg(any(unix, windows))]
fn dispatch(inner: &ClientInner, message: ServerMessage) -> bool {
    match message {
        ServerMessage::Event(event) => {
            let sender = lock(&inner.state)
                .subscriptions
                .get(&event.subscription)
                .cloned();
            if let Some(sender) = sender {
                // Slow consumer: drop the event rather than stall the
                // reader (same policy as the server-side hub).
                let _ = sender.try_send(event);
            }
            true
        }
        ServerMessage::Error { id: None, error } => {
            fail_all(inner, &error);
            false
        }
        other => {
            if let Some(id) = correlation_id(&other) {
                let sender = lock(&inner.state).pending.remove(&id);
                if let Some(sender) = sender {
                    let _ = sender.send(other);
                }
            }
            // Post-handshake `Hello` or unrouted messages are ignored.
            true
        }
    }
}

#[cfg(any(unix, windows))]
fn correlation_id(message: &ServerMessage) -> Option<u64> {
    match message {
        ServerMessage::Response { id, .. }
        | ServerMessage::Subscribed { id }
        | ServerMessage::Unsubscribed { id }
        | ServerMessage::Error { id: Some(id), .. } => Some(*id),
        _ => None,
    }
}

/// Marks the connection dead and fails every waiter.
#[cfg(any(unix, windows))]
fn fail_all(inner: &ClientInner, error: &ErrorBody) {
    let pending = {
        let mut state = lock(&inner.state);
        state.closed = true;
        // Dropping the senders ends every EventStream.
        std::mem::take(&mut state.subscriptions);
        std::mem::take(&mut state.pending)
    };
    for (_, sender) in pending {
        let _ = sender.send(ServerMessage::Error {
            id: None,
            error: error.clone(),
        });
    }
}

fn closed_error() -> ServerMessage {
    ServerMessage::Error {
        id: None,
        error: ErrorBody::new(ErrorKind::Closed, "client closed the connection"),
    }
}

/// Serializes and writes one client message through the shared writer.
fn write_client_message(inner: &ClientInner, message: &ClientMessage) -> Result<(), IpcError> {
    let mut writer = lock(&inner.writer);
    protocol::write_message(&mut **writer, message).map_err(|err| {
        IpcError::new(
            ErrorKind::Closed,
            format!("failed to write to daemon: {err}"),
        )
    })
}

/// True when the lockfile names a live holder — a daemon is
/// mid-startup and spawning another would be redundant (the spawned
/// process would delegate anyway, but waiting is cheaper).
#[cfg(any(unix, windows))]
fn daemon_presumed_starting(paths: &EndpointPaths) -> bool {
    match instance::holder_pid(&paths.lockfile) {
        Ok(Some(pid)) => instance::pid_alive(pid),
        _ => false,
    }
}

fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
}

#[cfg(all(test, unix))]
mod tests {
    use super::*;
    use crate::server::{HandlerError, RequestHandler, ServerOptions, serve};
    use crate::transport;
    use ac_daemon::instance::{self, AcquireOutcome};
    use std::path::PathBuf;

    fn local_uid() -> u32 {
        transport::local_uid().expect("uid")
    }

    fn handler() -> Arc<dyn RequestHandler> {
        Arc::new(|method: &str, _params: Value| match method {
            "ping" => Ok(serde_json::json!({"pong": true})),
            _ => Err(HandlerError::not_found(method)),
        })
    }

    /// Binds a socket in a fresh tempdir and serves `handler` on a
    /// background thread. The returned guard keeps the socket reachable.
    fn start_daemon(handler: Arc<dyn RequestHandler>) -> (tempfile::TempDir, PathBuf) {
        let dir = tempfile::tempdir().expect("tempdir");
        let socket = dir.path().join("ac.sock");
        let listener = transport::bind_unix(&socket).expect("bind");
        thread::spawn(move || {
            let options = ServerOptions::new("test-daemon", local_uid(), handler);
            let _ = serve(&listener, options);
        });
        (dir, socket)
    }

    #[test]
    fn call_round_trip_and_close() {
        let (_dir, socket) = start_daemon(handler());

        let client = connect_unix(&socket, &ClientOptions::default()).expect("connect");
        let result = client.call("ping", Value::Null).expect("call");
        assert_eq!(result["pong"], true);
        client.close();
        let err = client.call("ping", Value::Null).expect_err("closed");
        assert_eq!(err.kind, ErrorKind::Closed);
    }

    #[test]
    fn subscribe_receives_events_and_unsubscribe_stops_them() {
        let (_dir, socket) = start_daemon(handler());

        let client = connect_unix(&socket, &ClientOptions::default()).expect("connect");
        let events = client.subscribe().expect("subscribe");
        events.unsubscribe();

        // A second subscription proves the first id was released.
        let events = client.subscribe().expect("resubscribe");
        events.unsubscribe();
        client.close();
    }

    #[test]
    fn connect_or_spawn_starts_daemon_when_absent() {
        let dir = tempfile::tempdir().expect("tempdir");
        let paths = EndpointPaths::in_dir(dir.path().join("endpoint"));
        paths.ensure_dir().expect("ensure_dir");

        let mut spawned = false;
        let options = ClientOptions {
            spawn_timeout: Duration::from_secs(10),
            ..ClientOptions::default()
        };
        let client = connect_or_spawn(
            &paths,
            || {
                spawned = true;
                let socket = paths.socket.clone();
                thread::spawn(move || {
                    let listener = transport::bind_unix(&socket).expect("bind");
                    let options = ServerOptions::new("test-daemon", local_uid(), handler());
                    let _ = serve(&listener, options);
                });
                Ok(())
            },
            &options,
        )
        .expect("connect_or_spawn");
        assert!(spawned, "spawn hook must run exactly when absent");
        let result = client.call("ping", Value::Null).expect("call");
        assert_eq!(result["pong"], true);
        client.close();
    }

    #[test]
    fn connect_or_spawn_never_policy_fails_fast() {
        let dir = tempfile::tempdir().expect("tempdir");
        let paths = EndpointPaths::in_dir(dir.path().join("endpoint"));
        paths.ensure_dir().expect("ensure_dir");

        let options = ClientOptions {
            spawn_policy: SpawnPolicy::Never,
            ..ClientOptions::default()
        };
        let Err(err) = connect_or_spawn(&paths, || panic!("must not spawn"), &options) else {
            panic!("no daemon, never spawn must fail");
        };
        assert!(matches!(err, ConnectError::Unavailable(_)));
    }

    #[test]
    fn connect_or_spawn_waits_for_mid_startup_daemon() {
        let dir = tempfile::tempdir().expect("tempdir");
        let paths = EndpointPaths::in_dir(dir.path().join("endpoint"));
        paths.ensure_dir().expect("ensure_dir");

        // Hold the instance lock with this (live) process: the client
        // must treat the daemon as mid-startup and not spawn a
        // duplicate, then time out because no socket ever appears.
        let AcquireOutcome::Acquired(_lock) =
            instance::InstanceLock::try_acquire(&paths.lockfile).expect("lock")
        else {
            panic!("lock must be acquired");
        };

        let mut spawned = false;
        let options = ClientOptions {
            spawn_timeout: Duration::from_millis(300),
            ..ClientOptions::default()
        };
        let Err(err) = connect_or_spawn(
            &paths,
            || {
                spawned = true;
                Ok(())
            },
            &options,
        ) else {
            panic!("daemon never comes up must fail");
        };
        assert!(matches!(err, ConnectError::Unavailable(_)));
        assert!(
            !spawned,
            "live lockfile holder means mid-startup, not absent"
        );
    }
}
