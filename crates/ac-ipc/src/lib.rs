//! Authenticated local IPC between `ac` clients and the on-demand daemon
//! (issue #16; ADR-0003 H-A).
//!
//! The crate is split into four layers:
//!
//! - [`protocol`]: versioned, length-prefixed JSON messages — the `Hello`
//!   handshake with version negotiation, correlated requests, typed
//!   errors, and the event envelope. Wire format is documented in
//!   `docs/ipc-protocol.md`.
//! - [`transport`]: the endpoint seam. Phase 1 (ADR-0006) implements Unix
//!   domain sockets on POSIX; Phase 2 adds Windows named pipes behind the
//!   same traits without touching the protocol layer.
//! - [`server`]: the daemon side — accept loop, same-user authentication,
//!   handshake, request dispatch through a [`server::RequestHandler`]
//!   seam, and event fan-out via [`events::EventHub`].
//! - [`client`]: the client side — connect/handshake, correlated `call`,
//!   event [`client::EventStream`]s, and `connect_or_spawn` which starts
//!   the daemon on demand using the `ac-daemon` endpoint and
//!   single-instance primitives.
//!
//! The transport is synchronous (threads per connection) for Phase 1;
//! the spike-10 prototype showed microsecond RTTs with this shape, and
//! the async runtime question is revisited with the job engine (#20).

pub mod client;
pub mod events;
pub mod protocol;
pub mod server;
pub mod transport;

#[cfg(unix)]
pub use client::connect_unix;
pub use client::{Client, ClientOptions, ConnectError, EventStream, SpawnPolicy};
#[cfg(any(unix, windows))]
pub use client::{connect, connect_or_spawn};
pub use events::EventHub;
pub use protocol::{ErrorKind, Event, IpcError, PROTOCOL_VERSION};
pub use server::{HandlerError, RequestHandler, ServerOptions, serve};
