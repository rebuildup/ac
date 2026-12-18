//! Daemon side of the IPC channel: accept loop, same-user
//! authentication, version-negotiating handshake, request dispatch, and
//! event subscription fan-out.
//!
//! The domain logic is plugged in through [`RequestHandler`]; session
//! and job wiring lands with #17/#20. This module owns only the
//! protocol machinery around it.

use std::io;
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::mpsc::{SyncSender, sync_channel};
use std::thread;
use std::time::Duration;

use serde_json::Value;

use crate::events::{EventHub, OUTBOUND_QUEUE_CAPACITY};
use crate::protocol::{self, ClientMessage, ErrorBody, ErrorKind, ServerMessage};
use crate::transport::{EndpointListener, EndpointStream};

/// Monotonic token identifying each accepted connection. Combined with
/// the client-chosen subscription id it namespaces [`EventHub`]
/// registrations so two clients cannot collide.
static NEXT_CONNECTION: AtomicU64 = AtomicU64::new(1);

/// Failure reported by a [`RequestHandler`]. Maps onto the wire error
/// taxonomy; handlers should use [`HandlerError::not_found`],
/// [`HandlerError::invalid_request`], or [`HandlerError::internal`].
#[derive(Clone, Debug)]
pub struct HandlerError {
    /// Error category sent to the client.
    pub kind: ErrorKind,
    /// Human-readable detail.
    pub message: String,
}

impl HandlerError {
    /// Builds a handler error with an explicit kind.
    #[must_use]
    pub fn new(kind: ErrorKind, message: impl Into<String>) -> Self {
        Self {
            kind,
            message: message.into(),
        }
    }

    /// Unknown method or subscription.
    #[must_use]
    pub fn not_found(what: &str) -> Self {
        Self::new(ErrorKind::NotFound, format!("unknown {what}"))
    }

    /// Malformed request parameters.
    #[must_use]
    pub fn invalid_request(message: impl Into<String>) -> Self {
        Self::new(ErrorKind::InvalidRequest, message)
    }

    /// Handler failure.
    #[must_use]
    pub fn internal(message: impl Into<String>) -> Self {
        Self::new(ErrorKind::Internal, message)
    }

    /// The method exists in the API surface but its backend has not
    /// landed yet.
    #[must_use]
    pub fn unimplemented(message: impl Into<String>) -> Self {
        Self::new(ErrorKind::Unimplemented, message)
    }
}

impl From<HandlerError> for ErrorBody {
    fn from(error: HandlerError) -> Self {
        Self::new(error.kind, error.message)
    }
}

/// Domain seam: dispatches one request to the management body.
///
/// Implementations must be cheap — the handler runs on the connection's
/// reader thread, so long-running work (compiles, submissions, job
/// supervision) belongs behind the job engine (#20), not inline here.
/// Closures of the form `Fn(&str, Value) -> Result<Value, HandlerError>`
/// implement this trait automatically.
pub trait RequestHandler: Send + Sync {
    /// Handles `method` with JSON `params`; returns the result payload
    /// or a typed [`HandlerError`].
    ///
    /// # Errors
    ///
    /// Returns [`HandlerError`] describing the failure; it is forwarded
    /// to the client as [`ServerMessage::Error`].
    fn handle(&self, method: &str, params: Value) -> Result<Value, HandlerError>;
}

impl<F> RequestHandler for F
where
    F: Fn(&str, Value) -> Result<Value, HandlerError> + Send + Sync,
{
    fn handle(&self, method: &str, params: Value) -> Result<Value, HandlerError> {
        self(method, params)
    }
}

/// Configuration shared by every connection of one [`serve`] loop.
#[derive(Clone)]
pub struct ServerOptions {
    /// Product version reported in the handshake (the `ac` binary
    /// version, not this crate's).
    pub server_version: String,
    /// Effective UID every peer must present. Same-user authentication:
    /// the kernel-reported peer UID must equal this value.
    pub expected_uid: u32,
    /// Request dispatcher.
    pub handler: Arc<dyn RequestHandler>,
    /// Event fan-out registry shared by all connections.
    pub events: EventHub,
    /// Deadline for the opening handshake on each connection.
    pub handshake_timeout: Duration,
    /// Per-write timeout; bounds how long a stalled peer can hold a
    /// connection (and its queue) open.
    pub write_timeout: Duration,
}

impl ServerOptions {
    /// Builds options for `expected_uid` with default hub, timeouts,
    /// and the given server version string.
    #[must_use]
    pub fn new(
        server_version: impl Into<String>,
        expected_uid: u32,
        handler: Arc<dyn RequestHandler>,
    ) -> Self {
        Self {
            server_version: server_version.into(),
            expected_uid,
            handler,
            events: EventHub::default(),
            handshake_timeout: Duration::from_secs(10),
            write_timeout: Duration::from_secs(30),
        }
    }

    /// Builds options for the current user on a POSIX platform.
    ///
    /// # Errors
    ///
    /// Returns the platform error when the local UID cannot be
    /// determined. Available on Unix (Phase 1) and Windows (Phase 2,
    /// ADR-0006); the value is a same-user identity on both.
    #[cfg(any(unix, windows))]
    pub fn for_current_user(handler: Arc<dyn RequestHandler>) -> io::Result<Self> {
        Ok(Self::new(
            env!("CARGO_PKG_VERSION"),
            crate::transport::local_uid()?,
            handler,
        ))
    }
}

/// Runs the accept loop, serving each connection on its own thread,
/// until the listener fails.
///
/// # Errors
///
/// Returns the underlying [`io::Error`] when `accept` fails for a
/// non-`Interrupted` reason. Per-connection failures are contained to
/// that connection and never stop the loop.
pub fn serve<L>(listener: &L, options: ServerOptions) -> io::Result<()>
where
    L: EndpointListener,
{
    let options = Arc::new(options);
    loop {
        match listener.accept() {
            Ok(stream) => {
                let options = Arc::clone(&options);
                thread::spawn(move || {
                    let _ = handle_connection(stream, options);
                });
            }
            Err(err) if err.kind() == io::ErrorKind::Interrupted => {}
            Err(err) => return Err(err),
        }
    }
}

fn handle_connection(
    mut stream: Box<dyn EndpointStream>,
    options: Arc<ServerOptions>,
) -> io::Result<()> {
    let connection = NEXT_CONNECTION.fetch_add(1, Ordering::Relaxed);

    // Same-user authentication before any protocol bytes: the
    // kernel-reported peer UID must be the daemon owner's. The 0700
    // endpoint directory is the outer perimeter; this is the
    // per-connection check (spike #10 §3).
    let peer_uid = stream.peer_uid()?;
    if peer_uid != options.expected_uid {
        let _ = write_error(
            &mut *stream,
            None,
            ErrorKind::Unauthenticated,
            "peer credentials do not match the daemon owner",
        );
        return Err(io::Error::new(
            io::ErrorKind::PermissionDenied,
            "unauthenticated peer",
        ));
    }

    perform_handshake(&mut *stream, &options)?;

    // Split the stream: one thread writes (responses + hub events),
    // this thread keeps reading requests.
    let (outbound_tx, outbound_rx) = sync_channel::<ServerMessage>(OUTBOUND_QUEUE_CAPACITY);
    let mut writer_stream = stream.try_clone_box()?;
    let write_timeout = options.write_timeout;
    thread::spawn(move || {
        let _ = writer_stream.set_write_timeout(Some(write_timeout));
        while let Ok(message) = outbound_rx.recv() {
            if protocol::write_message(&mut *writer_stream, &message).is_err() {
                break;
            }
        }
    });

    serve_requests(&mut *stream, connection, &options, &outbound_tx);

    // Teardown: drop every subscription this connection owned so the
    // hub releases its sender clones, then drop our own sender — the
    // writer thread sees the channel close and exits.
    options.events.remove_connection(connection);
    drop(outbound_tx);
    drop(options);
    Ok(())
}

/// Reads the mandatory `Hello`, negotiates the protocol version, and
/// writes the answer. Any failure closes the connection.
fn perform_handshake(
    stream: &mut (dyn EndpointStream + '_),
    options: &ServerOptions,
) -> io::Result<()> {
    stream.set_read_timeout(Some(options.handshake_timeout))?;
    let outcome = handshake_inner(stream, options);
    // Always clear the deadline; a timed-out handshake already failed.
    let _ = stream.set_read_timeout(None);
    outcome
}

fn handshake_inner(
    stream: &mut (dyn EndpointStream + '_),
    options: &ServerOptions,
) -> io::Result<()> {
    let hello = match protocol::read_message::<_, ClientMessage>(stream)? {
        Some(ClientMessage::Hello {
            min_version,
            max_version,
            ..
        }) => (min_version, max_version),
        Some(_) => {
            write_error(
                stream,
                None,
                ErrorKind::InvalidRequest,
                "first message must be hello",
            )?;
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                "first message was not hello",
            ));
        }
        None => {
            return Err(io::Error::new(
                io::ErrorKind::UnexpectedEof,
                "peer closed before hello",
            ));
        }
    };

    if let Some(version) = protocol::negotiate_version(
        hello.0,
        hello.1,
        protocol::MIN_PROTOCOL_VERSION,
        protocol::PROTOCOL_VERSION,
    ) {
        protocol::write_message(
            stream,
            &ServerMessage::Hello {
                protocol_version: version,
                server_version: options.server_version.clone(),
                server_pid: std::process::id(),
            },
        )
    } else {
        write_error(
            stream,
            None,
            ErrorKind::VersionMismatch,
            format!(
                "no common protocol version: client {}..={}, server {}..={}",
                hello.0,
                hello.1,
                protocol::MIN_PROTOCOL_VERSION,
                protocol::PROTOCOL_VERSION
            ),
        )?;
        Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "protocol version mismatch",
        ))
    }
}

/// Reads and dispatches messages until the peer disconnects or a
/// write-side failure ends the connection.
fn serve_requests(
    stream: &mut (dyn EndpointStream + '_),
    connection: u64,
    options: &ServerOptions,
    outbound: &SyncSender<ServerMessage>,
) {
    // Clean EOF, truncated frame, bad JSON, or I/O failure all end
    // the connection the same way.
    while let Ok(Some(message)) = protocol::read_message::<_, ClientMessage>(stream) {
        if !dispatch(connection, options, outbound, message) {
            break;
        }
    }
}

/// Handles one post-handshake message. Returns `false` when the
/// connection should close.
fn dispatch(
    connection: u64,
    options: &ServerOptions,
    outbound: &SyncSender<ServerMessage>,
    message: ClientMessage,
) -> bool {
    match message {
        ClientMessage::Hello { .. } => {
            // A second hello is a protocol violation.
            send_error(outbound, None, ErrorKind::InvalidRequest, "duplicate hello")
        }
        ClientMessage::Goodbye => false,
        ClientMessage::Request { id, method, params } => {
            let reply = match options.handler.handle(&method, params) {
                Ok(result) => ServerMessage::Response { id, result },
                Err(error) => ServerMessage::Error {
                    id: Some(id),
                    error: ErrorBody::from(error),
                },
            };
            outbound.send(reply).is_ok()
        }
        ClientMessage::Subscribe { id } => {
            if options.events.add(connection, id, outbound.clone()) {
                outbound.send(ServerMessage::Subscribed { id }).is_ok()
            } else {
                send_error(
                    outbound,
                    Some(id),
                    ErrorKind::InvalidRequest,
                    "subscription id already active on this connection",
                )
            }
        }
        ClientMessage::Unsubscribe { id } => {
            options.events.remove(connection, id);
            outbound.send(ServerMessage::Unsubscribed { id }).is_ok()
        }
    }
}

fn send_error(
    outbound: &SyncSender<ServerMessage>,
    id: Option<u64>,
    kind: ErrorKind,
    message: impl Into<String>,
) -> bool {
    outbound
        .send(ServerMessage::Error {
            id,
            error: ErrorBody::new(kind, message),
        })
        .is_ok()
}

fn write_error(
    stream: &mut dyn EndpointStream,
    id: Option<u64>,
    kind: ErrorKind,
    message: impl Into<String>,
) -> io::Result<()> {
    protocol::write_message(
        stream,
        &ServerMessage::Error {
            id,
            error: ErrorBody::new(kind, message),
        },
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    #[cfg(unix)]
    use crate::client::{ClientOptions, ConnectError, connect_unix};
    #[cfg(unix)]
    use crate::transport;

    #[cfg(unix)]
    fn handler_ok() -> Arc<dyn RequestHandler> {
        Arc::new(|method: &str, _params: Value| match method {
            "ping" => Ok(serde_json::json!({"pong": true})),
            _ => Err(HandlerError::not_found(method)),
        })
    }

    /// Runs `serve` on a real socket in a tempdir. The returned
    /// [`tempfile::TempDir`] must be held for the socket to stay
    /// reachable; the accept thread dies with the test process.
    #[cfg(unix)]
    fn start_server(uid: u32) -> (tempfile::TempDir, std::path::PathBuf, EventHub) {
        let dir = tempfile::tempdir().expect("tempdir");
        let socket = dir.path().join("ac.sock");
        let listener = transport::bind_unix(&socket).expect("bind");
        let hub = EventHub::default();
        let mut options = ServerOptions::new("test-daemon", uid, handler_ok());
        options.events = hub.clone();
        thread::spawn(move || {
            let _ = serve(&listener, options);
        });
        (dir, socket, hub)
    }

    #[cfg(unix)]
    fn local_uid() -> u32 {
        transport::local_uid().expect("uid")
    }

    #[test]
    #[cfg(unix)]
    fn handshake_and_request_round_trip() {
        let (_dir, socket, _hub) = start_server(local_uid());
        let client = connect_unix(&socket, &ClientOptions::default()).expect("connect");
        let result = client.call("ping", Value::Null).expect("call");
        assert_eq!(result["pong"], true);
        client.close();
    }

    #[test]
    #[cfg(unix)]
    fn unknown_method_is_not_found() {
        let (_dir, socket, _hub) = start_server(local_uid());
        let client = connect_unix(&socket, &ClientOptions::default()).expect("connect");
        let err = client.call("nope", Value::Null).expect_err("must fail");
        assert_eq!(err.kind, ErrorKind::NotFound);
        client.close();
    }

    #[test]
    #[cfg(unix)]
    fn wrong_expected_uid_rejects_handshake() {
        let (_dir, socket, _hub) = start_server(local_uid().wrapping_add(1));
        let Err(err) = connect_unix(&socket, &ClientOptions::default()) else {
            panic!("must reject");
        };
        let ConnectError::Handshake(ipc_err) = err else {
            panic!("expected handshake error, got {err:?}");
        };
        assert_eq!(ipc_err.kind, ErrorKind::Unauthenticated);
    }

    #[test]
    #[cfg(unix)]
    fn version_out_of_range_is_rejected() {
        let (_dir, socket, _hub) = start_server(local_uid());
        let mut stream = transport::connect_unix(&socket).expect("connect");
        protocol::write_message(
            &mut stream,
            &ClientMessage::Hello {
                min_version: 99,
                max_version: 99,
                client_name: "test".to_string(),
                client_version: "0".to_string(),
            },
        )
        .expect("write hello");
        let reply = protocol::read_message::<_, ServerMessage>(&mut stream)
            .expect("read")
            .expect("message");
        let ServerMessage::Error { error, .. } = reply else {
            panic!("expected error, got {reply:?}");
        };
        assert_eq!(error.kind, ErrorKind::VersionMismatch);
    }

    #[test]
    #[cfg(unix)]
    fn event_stream_receives_published_events() {
        let (_dir, socket, hub) = start_server(local_uid());
        let client = connect_unix(&socket, &ClientOptions::default()).expect("connect");
        let mut events = client.subscribe().expect("subscribe");
        assert_eq!(hub.subscriber_count(), 1);

        hub.publish("session.changed", &serde_json::json!({"state": "active"}));
        let event = events.recv().expect("event");
        assert_eq!(event.topic, "session.changed");
        assert_eq!(event.seq, 0);
        assert_eq!(event.payload["state"], "active");
        client.close();
    }

    #[test]
    fn handler_error_maps_to_error_body() {
        let err = HandlerError::not_found("bogus");
        let body = ErrorBody::from(err);
        assert_eq!(body.kind, ErrorKind::NotFound);
    }
}
