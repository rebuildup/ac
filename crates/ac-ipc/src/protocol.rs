//! Wire protocol for the local IPC channel.
//!
//! Every message is a single frame: a 4-byte big-endian length prefix
//! followed by a JSON document. Clients must send [`ClientMessage::Hello`]
//! first; the daemon answers with [`ServerMessage::Hello`] carrying the
//! negotiated protocol version, or an [`ServerMessage::Error`] after
//! which it closes the connection. Requests are correlated by a
//! client-chosen `id`; the daemon replies with `Response` or `Error`.
//! Subscriptions (`Subscribe`/`Unsubscribe`) open server→client event
//! streams on the same connection.
//!
//! The canonical description lives in `docs/ipc-protocol.md`.

use std::fmt;
use std::io::{self, Read, Write};

use serde::{Deserialize, Serialize, de::DeserializeOwned};
use serde_json::Value;

/// Newest protocol version this build speaks. Wire-incompatible changes
/// bump this constant; compatible additions stay within the same version.
pub const PROTOCOL_VERSION: u32 = 1;

/// Oldest protocol version this build still accepts.
pub const MIN_PROTOCOL_VERSION: u32 = 1;

/// Largest accepted frame payload, in bytes. Guards against unbounded
/// allocation on malformed or hostile peers — same-UID peers are
/// trusted, but a bug must not become an out-of-memory condition.
pub const MAX_FRAME_SIZE: usize = 16 * 1024 * 1024;

/// Messages a client sends to the daemon.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum ClientMessage {
    /// Opening handshake. Must be the first frame on a connection.
    /// `min_version..=max_version` is the range of protocol versions the
    /// client speaks; the daemon picks the highest common version.
    Hello {
        /// Oldest protocol version the client accepts.
        min_version: u32,
        /// Newest protocol version the client accepts.
        max_version: u32,
        /// Client product name (e.g. `ac`, `ac-tui`).
        client_name: String,
        /// Client product version, for diagnostics only.
        client_version: String,
    },
    /// Correlated request. `id` is chosen by the client and echoed in
    /// the matching `Response`/`Error`.
    Request {
        /// Correlation id, unique per connection.
        id: u64,
        /// Method name (e.g. `session.list`). Strings keep the method
        /// space open for later issues without a protocol bump.
        method: String,
        /// Method parameters; `Value::Null` when absent.
        #[serde(default)]
        params: Value,
    },
    /// Opens an event subscription. `id` is chosen by the client, must
    /// be unique among the connection's active subscriptions, and is
    /// echoed in `Subscribed`, `Unsubscribed`, and every `Event` for
    /// this subscription.
    Subscribe {
        /// Subscription id, unique per connection.
        id: u64,
    },
    /// Closes a subscription opened with [`ClientMessage::Subscribe`].
    Unsubscribe {
        /// Subscription id to close.
        id: u64,
    },
    /// Polite close: the daemon drops the connection without replying.
    Goodbye,
}

/// Messages the daemon sends to a client.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum ServerMessage {
    /// Answer to a successful [`ClientMessage::Hello`].
    Hello {
        /// Negotiated protocol version — the highest version both sides
        /// speak.
        protocol_version: u32,
        /// Daemon product version, for diagnostics only.
        server_version: String,
        /// Daemon process id, for diagnostics only.
        server_pid: u32,
    },
    /// Successful correlated response to [`ClientMessage::Request`].
    Response {
        /// Echo of the request's correlation id.
        id: u64,
        /// Method-defined result payload.
        result: Value,
    },
    /// Failure reply. `id` correlates to the offending request or
    /// subscription; `id: null` marks a connection-level error (bad
    /// handshake, duplicate `Hello`, …) after which the daemon closes.
    Error {
        /// Correlation id, or `None` for connection-level errors.
        id: Option<u64>,
        /// Typed error description.
        error: ErrorBody,
    },
    /// Acknowledges [`ClientMessage::Subscribe`]. Events for this
    /// subscription may arrive immediately after, including before the
    /// client processes this acknowledgement.
    Subscribed {
        /// Echo of the subscription id.
        id: u64,
    },
    /// Acknowledges [`ClientMessage::Unsubscribe`].
    Unsubscribed {
        /// Echo of the subscription id.
        id: u64,
    },
    /// A state-change notification on an open subscription.
    Event(Event),
}

/// One server→client event.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Event {
    /// Subscription this event belongs to (the client-chosen id).
    pub subscription: u64,
    /// Per-subscription sequence number, starting at 0 and increasing
    /// by one per published event. Gaps mean the subscriber was dropped
    /// as a slow consumer and the subscription was closed.
    pub seq: u64,
    /// Event topic (e.g. `session.state_changed`). Producers land with
    /// #17/#20; the envelope is fixed now.
    pub topic: String,
    /// Topic-defined payload.
    pub payload: Value,
    /// Unix time in milliseconds when the daemon published the event.
    pub timestamp_ms: u64,
}

/// Typed error body carried by [`ServerMessage::Error`].
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ErrorBody {
    /// Error category; clients must branch on this, not the message.
    pub kind: ErrorKind,
    /// Human-readable detail.
    pub message: String,
}

impl ErrorBody {
    /// Builds an error body.
    #[must_use]
    pub fn new(kind: ErrorKind, message: impl Into<String>) -> Self {
        Self {
            kind,
            message: message.into(),
        }
    }
}

/// Error taxonomy for the IPC channel.
///
/// `Unauthenticated`, `VersionMismatch`, `NotFound`, `InvalidRequest`,
/// and `Internal` are produced by the daemon. `Unavailable` and `Closed`
/// are synthesized client-side for transport failures; they never appear
/// on the wire but share the type so callers handle one error surface.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ErrorKind {
    /// The peer's credentials are not the daemon owner's (same-UID
    /// check failed). The connection is closed.
    Unauthenticated,
    /// Client and daemon share no protocol version. The connection is
    /// closed; upgrade the older side.
    VersionMismatch,
    /// Unknown method or subscription id.
    NotFound,
    /// Malformed request: bad parameters, duplicate `Hello`, duplicate
    /// subscription id, …
    InvalidRequest,
    /// The request handler failed.
    Internal,
    /// The method is recognized as part of the API surface but its
    /// backend has not landed yet (skeleton commands).
    Unimplemented,
    /// The daemon endpoint could not be reached (client-side only).
    Unavailable,
    /// The connection dropped or was closed (client-side only).
    Closed,
}

impl fmt::Display for ErrorKind {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Self::Unauthenticated => "unauthenticated",
            Self::VersionMismatch => "version_mismatch",
            Self::NotFound => "not_found",
            Self::InvalidRequest => "invalid_request",
            Self::Internal => "internal",
            Self::Unimplemented => "unimplemented",
            Self::Unavailable => "unavailable",
            Self::Closed => "closed",
        })
    }
}

/// Typed protocol error shared by the wire format and the client API.
#[derive(Clone, Debug, PartialEq, Eq, thiserror::Error)]
#[error("{kind}: {message}")]
pub struct IpcError {
    /// Error category.
    pub kind: ErrorKind,
    /// Human-readable detail.
    pub message: String,
}

impl IpcError {
    /// Builds an IPC error.
    #[must_use]
    pub fn new(kind: ErrorKind, message: impl Into<String>) -> Self {
        Self {
            kind,
            message: message.into(),
        }
    }
}

impl From<ErrorBody> for IpcError {
    fn from(body: ErrorBody) -> Self {
        Self {
            kind: body.kind,
            message: body.message,
        }
    }
}

/// Picks the protocol version for a handshake: the highest version in
/// the overlap of the client's advertised range and the daemon's
/// supported range. Returns `None` on empty or inverted ranges.
#[must_use]
pub fn negotiate_version(
    client_min: u32,
    client_max: u32,
    server_min: u32,
    server_max: u32,
) -> Option<u32> {
    if client_min > client_max || server_min > server_max {
        return None;
    }
    let low = client_min.max(server_min);
    let high = client_max.min(server_max);
    (low <= high).then_some(high)
}

/// Serializes `message` as one length-prefixed frame and writes it.
///
/// # Errors
///
/// Returns an [`io::ErrorKind::InvalidData`] error when the message
/// cannot be serialized or exceeds [`MAX_FRAME_SIZE`], and propagates
/// write failures from `writer`.
pub fn write_message<W, T>(writer: &mut W, message: &T) -> io::Result<()>
where
    W: Write + ?Sized,
    T: Serialize + ?Sized,
{
    let body = serde_json::to_vec(message)
        .map_err(|err| io::Error::new(io::ErrorKind::InvalidData, err))?;
    if body.len() > MAX_FRAME_SIZE {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            format!(
                "frame of {} bytes exceeds the {MAX_FRAME_SIZE} byte limit",
                body.len()
            ),
        ));
    }
    let len = u32::try_from(body.len())
        .map_err(|_| io::Error::new(io::ErrorKind::InvalidData, "frame length overflow"))?;
    writer.write_all(&len.to_be_bytes())?;
    writer.write_all(&body)?;
    writer.flush()
}

/// Reads one length-prefixed frame and deserializes it.
///
/// Returns `Ok(None)` only when the peer closed the stream cleanly
/// before any frame byte arrived. A truncated header or body, an
/// oversized length prefix, and malformed JSON are all errors.
///
/// # Errors
///
/// Returns [`io::ErrorKind::UnexpectedEof`] for truncated frames,
/// [`io::ErrorKind::InvalidData`] for oversized or malformed frames,
/// and propagates read failures from `reader`.
pub fn read_message<R, T>(reader: &mut R) -> io::Result<Option<T>>
where
    R: Read + ?Sized,
    T: DeserializeOwned,
{
    let mut header = [0_u8; 4];
    let mut filled = 0;
    while filled < header.len() {
        match reader.read(&mut header[filled..]) {
            Ok(0) => {
                return if filled == 0 {
                    Ok(None)
                } else {
                    Err(io::Error::new(
                        io::ErrorKind::UnexpectedEof,
                        "truncated frame header",
                    ))
                };
            }
            Ok(n) => filled += n,
            Err(err) if err.kind() == io::ErrorKind::Interrupted => {}
            Err(err) => return Err(err),
        }
    }

    let len = u32::from_be_bytes(header) as usize;
    if len > MAX_FRAME_SIZE {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            format!("frame length {len} exceeds the {MAX_FRAME_SIZE} byte limit"),
        ));
    }

    let mut body = vec![0_u8; len];
    reader.read_exact(&mut body)?;
    serde_json::from_slice(&body)
        .map(Some)
        .map_err(|err| io::Error::new(io::ErrorKind::InvalidData, err))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn negotiate_picks_highest_common_version() {
        assert_eq!(negotiate_version(1, 1, 1, 1), Some(1));
        assert_eq!(negotiate_version(1, 3, 2, 4), Some(3));
        assert_eq!(negotiate_version(1, 2, 3, 4), None);
        assert_eq!(negotiate_version(3, 4, 1, 2), None);
        assert_eq!(negotiate_version(2, 1, 1, 4), None);
    }

    #[test]
    fn frame_round_trip() {
        let message = ClientMessage::Request {
            id: 7,
            method: "session.list".to_string(),
            params: serde_json::json!({"active": true}),
        };
        let mut buf = Vec::new();
        write_message(&mut buf, &message).expect("write");
        let decoded: ClientMessage = read_message(&mut buf.as_slice())
            .expect("read")
            .expect("frame");
        assert_eq!(decoded, message);
    }

    #[test]
    fn read_returns_none_on_clean_eof() {
        let mut empty: &[u8] = &[];
        let decoded: Option<ClientMessage> = read_message(&mut empty).expect("read");
        assert_eq!(decoded, None);
    }

    #[test]
    fn read_rejects_truncated_header() {
        let mut partial: &[u8] = &[0, 0];
        let err = read_message::<_, ClientMessage>(&mut partial).expect_err("must fail");
        assert_eq!(err.kind(), io::ErrorKind::UnexpectedEof);
    }

    #[test]
    fn read_rejects_truncated_body() {
        let mut buf = Vec::new();
        write_message(&mut buf, &ClientMessage::Goodbye).expect("write");
        buf.truncate(buf.len() - 1);
        let err = read_message::<_, ClientMessage>(&mut buf.as_slice()).expect_err("must fail");
        assert_eq!(err.kind(), io::ErrorKind::UnexpectedEof);
    }

    #[test]
    fn read_rejects_oversized_length() {
        let mut raw = Vec::new();
        raw.extend_from_slice(&(u32::MAX).to_be_bytes());
        let err = read_message::<_, ClientMessage>(&mut raw.as_slice()).expect_err("must fail");
        assert_eq!(err.kind(), io::ErrorKind::InvalidData);
    }

    #[test]
    fn read_rejects_malformed_json() {
        let mut raw = Vec::new();
        raw.extend_from_slice(&5_u32.to_be_bytes());
        raw.extend_from_slice(b"nope{");
        let err = read_message::<_, ClientMessage>(&mut raw.as_slice()).expect_err("must fail");
        assert_eq!(err.kind(), io::ErrorKind::InvalidData);
    }

    #[test]
    fn error_kind_serializes_snake_case() {
        let body = ErrorBody::new(ErrorKind::VersionMismatch, "no common version");
        let json = serde_json::to_value(&body).expect("serialize");
        assert_eq!(json["kind"], "version_mismatch");
    }
}
