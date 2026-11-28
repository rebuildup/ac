//! Endpoint transport seam (ADR-0006).
//!
//! Phase 1 of the OS scope implements Unix domain sockets on POSIX.
//! Phase 2 adds Windows named pipes behind the same [`EndpointStream`]
//! and [`EndpointListener`] traits; the protocol and server layers never
//! see which transport carries the bytes.
//!
//! Authentication is kernel-assisted: [`EndpointStream::peer_uid`]
//! reports the peer's effective UID (`SO_PEERCRED` on Linux,
//! `LOCAL_PEERCRED` on macOS/BSD), which the server compares against the
//! daemon owner's UID. The 0700 endpoint directory from
//! `ac-daemon::endpoint` is the outer perimeter; this check is the
//! per-connection verification (spike #10 §3).

use std::io::{self, Read, Write};
use std::time::Duration;

/// A connected byte stream to a daemon endpoint.
///
/// Object-safe so both client and server can hold `Box<dyn
/// EndpointStream>`; Phase 2 transports implement the same surface.
pub trait EndpointStream: Read + Write + Send {
    /// Effective UID of the peer process.
    ///
    /// # Errors
    ///
    /// Returns the platform error when peer credentials cannot be read.
    fn peer_uid(&self) -> io::Result<u32>;

    /// Sets the read timeout (used for the handshake deadline).
    ///
    /// # Errors
    ///
    /// Propagates the platform error.
    fn set_read_timeout(&self, timeout: Option<Duration>) -> io::Result<()>;

    /// Sets the write timeout (bounds how long a stalled peer can hold
    /// a connection open).
    ///
    /// # Errors
    ///
    /// Propagates the platform error.
    fn set_write_timeout(&self, timeout: Option<Duration>) -> io::Result<()>;

    /// Duplicates the stream so the reader and writer halves can run on
    /// separate threads.
    ///
    /// # Errors
    ///
    /// Propagates the platform error.
    fn try_clone_box(&self) -> io::Result<Box<dyn EndpointStream>>;
}

/// A listening endpoint that accepts [`EndpointStream`]s.
pub trait EndpointListener {
    /// Blocks until a peer connects.
    ///
    /// # Errors
    ///
    /// Propagates the platform accept error.
    fn accept(&self) -> io::Result<Box<dyn EndpointStream>>;
}

#[cfg(unix)]
mod unix {
    use super::{EndpointListener, EndpointStream};
    use std::fs;
    use std::io::{self, Read, Write};
    use std::os::unix::fs::PermissionsExt;
    use std::os::unix::net::{UnixListener, UnixStream};
    use std::path::Path;
    use std::time::Duration;

    /// Connected Unix domain socket stream.
    pub struct UnixSocketStream(UnixStream);

    impl Read for UnixSocketStream {
        fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
            self.0.read(buf)
        }
    }

    impl Write for UnixSocketStream {
        fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
            self.0.write(buf)
        }

        fn flush(&mut self) -> io::Result<()> {
            self.0.flush()
        }
    }

    impl EndpointStream for UnixSocketStream {
        fn peer_uid(&self) -> io::Result<u32> {
            peer_uid(&self.0)
        }

        fn set_read_timeout(&self, timeout: Option<Duration>) -> io::Result<()> {
            self.0.set_read_timeout(timeout)
        }

        fn set_write_timeout(&self, timeout: Option<Duration>) -> io::Result<()> {
            self.0.set_write_timeout(timeout)
        }

        fn try_clone_box(&self) -> io::Result<Box<dyn EndpointStream>> {
            Ok(Box::new(Self(self.0.try_clone()?)))
        }
    }

    /// Listening Unix domain socket endpoint.
    pub struct UnixEndpointListener {
        inner: UnixListener,
    }

    impl EndpointListener for UnixEndpointListener {
        fn accept(&self) -> io::Result<Box<dyn EndpointStream>> {
            self.inner
                .accept()
                .map(|(stream, _)| Box::new(UnixSocketStream(stream)) as Box<dyn EndpointStream>)
        }
    }

    /// Connects to the daemon socket at `path`.
    ///
    /// # Errors
    ///
    /// Returns the underlying [`io::Error`] when the socket cannot be
    /// reached (`NotFound`, `ConnectionRefused`, …).
    pub fn connect(path: &Path) -> io::Result<UnixSocketStream> {
        UnixStream::connect(path).map(UnixSocketStream)
    }

    /// Binds a listening socket at `path` and marks the socket file
    /// owner-only (`0600`). The endpoint directory itself is already
    /// `0700` via `ac-daemon::endpoint::EndpointPaths::ensure_dir`.
    ///
    /// Fails with `AddrInUse` when the path already exists — callers
    /// probe the endpoint and remove stale sockets first (spike #14
    /// §5.2).
    ///
    /// # Errors
    ///
    /// Returns the underlying [`io::Error`] when binding or the
    /// permission fixup fails.
    pub fn bind(path: &Path) -> io::Result<UnixEndpointListener> {
        let listener = UnixListener::bind(path)?;
        fs::set_permissions(path, fs::Permissions::from_mode(0o600))?;
        Ok(UnixEndpointListener { inner: listener })
    }

    /// Effective UID of the current process.
    ///
    /// # Errors
    ///
    /// Never fails on supported platforms; kept fallible for symmetry
    /// with the Phase 2 credential lookup.
    pub fn local_uid() -> io::Result<u32> {
        Ok(nix::unistd::geteuid().as_raw())
    }

    #[cfg(any(target_os = "linux", target_os = "android"))]
    fn peer_uid(stream: &UnixStream) -> io::Result<u32> {
        use nix::sys::socket::{getsockopt, sockopt::PeerCredentials};
        let credentials = getsockopt(stream, PeerCredentials).map_err(errno_to_io)?;
        Ok(credentials.uid().as_raw())
    }

    #[cfg(target_vendor = "apple")]
    fn peer_uid(stream: &UnixStream) -> io::Result<u32> {
        use nix::sys::socket::{getsockopt, sockopt::LocalPeerCred};
        let credentials = getsockopt(stream, LocalPeerCred).map_err(errno_to_io)?;
        Ok(credentials.uid())
    }

    // Phase 1 targets are macOS and Linux (ADR-0006). Other unix targets
    // fail closed rather than silently skipping authentication; extend
    // this match when one of them becomes a release target.
    #[cfg(not(any(target_os = "linux", target_os = "android", target_vendor = "apple")))]
    fn peer_uid(_stream: &UnixStream) -> io::Result<u32> {
        Err(io::Error::new(
            io::ErrorKind::Unsupported,
            "peer credentials are not implemented on this platform",
        ))
    }

    #[cfg(any(target_os = "linux", target_os = "android", target_vendor = "apple"))]
    fn errno_to_io(errno: nix::errno::Errno) -> io::Error {
        io::Error::from_raw_os_error(errno as i32)
    }
}

#[cfg(unix)]
pub use unix::{
    UnixEndpointListener, UnixSocketStream, bind as bind_unix, connect as connect_unix, local_uid,
};
