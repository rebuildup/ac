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
        Ok(credentials.uid())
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

#[cfg(windows)]
#[allow(unsafe_code)]
// Win32 DWORD/u32 error codes and HRESULT bit patterns cross the FFI
// boundary as raw integers; the sign/cast lints cannot express that.
#[allow(clippy::cast_sign_loss, clippy::cast_possible_wrap)]
// Win32 named pipes / process tokens have no safe std equivalent; every
// call below goes through the `windows` crate bindings and the unsafe
// surface is confined to this module (ADR-0006 Phase 2).
mod windows {
    //! Windows named-pipe transport (ADR-0006 Phase 2).
    //!
    //! The endpoint path the daemon advertises (`<project>/.ac/ac.sock`)
    //! is a filesystem path on POSIX; on Windows it maps onto a pipe name
    //! derived from a hash of that path, so each project still gets a
    //! private endpoint (`\.\pipe\ac-<hash>`).
    //!
    //! Authentication mirrors the POSIX check: [`EndpointStream::peer_uid`]
    //! resolves the peer process (client PID for server-side streams,
    //! server PID for client-side streams) to its token's user SID and
    //! hashes it, so equality means "same user" on both platforms.
    //! `local_uid` computes the same value for the current process.
    //!
    //! Handles are opened with `FILE_FLAG_OVERLAPPED` because each
    //! connection is split across a reader and a writer thread;
    //! synchronous handles serialize (and can deadlock) concurrent
    //! same-handle I/O. Read timeouts are enforced by waiting on the
    //! operation's event and cancelling via `CancelIoEx` on expiry —
    //! the `SO_RCVTIMEO` equivalent. Write timeouts are accepted for
    //! API symmetry but not enforced — pipe writes complete unless the
    //! peer stops draining, in which case the connection is already
    //! wedged.

    use super::{EndpointListener, EndpointStream};
    use std::io::{self, Read, Write};
    use std::path::Path;
    use std::sync::Mutex;
    use std::time::{Duration, Instant};

    use sha2::Digest;
    use windows::Win32::Foundation::{
        CloseHandle, GENERIC_READ, GENERIC_WRITE, HANDLE, HLOCAL, INVALID_HANDLE_VALUE, LocalFree,
        WAIT_OBJECT_0, WAIT_TIMEOUT,
    };
    use windows::Win32::Security::Authorization::ConvertSidToStringSidW;
    use windows::Win32::Security::{GetTokenInformation, PSID, TOKEN_QUERY, TOKEN_USER, TokenUser};
    use windows::Win32::Storage::FileSystem::{
        CreateFileW, FILE_FLAG_OVERLAPPED, FILE_FLAGS_AND_ATTRIBUTES, FILE_SHARE_MODE,
        OPEN_EXISTING, PIPE_ACCESS_DUPLEX, ReadFile, WriteFile,
    };
    use windows::Win32::System::IO::{CancelIoEx, GetOverlappedResult, OVERLAPPED};
    use windows::Win32::System::Pipes::{
        ConnectNamedPipe, CreateNamedPipeW, GetNamedPipeClientProcessId,
        GetNamedPipeServerProcessId, NAMED_PIPE_MODE, NMPWAIT_USE_DEFAULT_WAIT, PIPE_READMODE_BYTE,
        PIPE_TYPE_BYTE, PIPE_UNLIMITED_INSTANCES, PIPE_WAIT, WaitNamedPipeW,
    };
    use windows::Win32::System::Threading::{
        CreateEventW, GetCurrentProcess, OpenProcess, OpenProcessToken,
        PROCESS_QUERY_LIMITED_INFORMATION, WaitForSingleObject,
    };
    use windows::core::{Error as WinError, PCWSTR, PWSTR};

    /// Bytes of pipe buffer requested at creation. Frames can exceed
    /// this; larger writes simply block until the peer drains.
    const PIPE_BUFFER_SIZE: u32 = 64 * 1024;

    /// `PIPE_REJECT_REMOTE_CLIENTS` is declared under `NAMED_PIPE_MODE`
    /// in the metadata but belongs to `dwOpenMode` at the API level.
    const REJECT_REMOTE: u32 = 0x8;

    /// Maps the advertised endpoint path onto a unique pipe name.
    /// FNV-1a over the path bytes — stable across processes and users,
    /// and unique per project `.ac` directory.
    fn pipe_name_for(path: &Path) -> String {
        let mut hash: u64 = 0xcbf2_9ce4_8422_2325;
        for byte in path.as_os_str().as_encoded_bytes() {
            hash ^= u64::from(*byte);
            hash = hash.wrapping_mul(0x0000_0100_0000_01b3);
        }
        format!("\\\\.\\pipe\\ac-{hash:016x}")
    }

    fn wide(text: &str) -> Vec<u16> {
        text.encode_utf16().chain(std::iter::once(0)).collect()
    }

    /// Win32 error code carried by a `windows::core::Error`
    /// (`HRESULT_FROM_WIN32`); `None` for non-Win32 facilities.
    fn win32_code(err: &WinError) -> Option<u32> {
        let hr = err.code().0 as u32;
        ((hr >> 16) == 0x8007).then_some(hr & 0xFFFF)
    }

    const ERROR_PIPE_BUSY: u32 = 231;
    const ERROR_IO_PENDING: u32 = 997;
    const ERROR_FILE_NOT_FOUND: u32 = 2;
    const ERROR_PIPE_CONNECTED: u32 = 535;
    const ERROR_NO_DATA: u32 = 232;
    const ERROR_BROKEN_PIPE: u32 = 109;
    const ERROR_PIPE_NOT_CONNECTED: u32 = 233;

    /// `u32` identity of a user SID, matching `local_uid` on both sides.
    fn uid_for_sid(sid: PSID) -> io::Result<u32> {
        let mut string = PWSTR::null();
        unsafe {
            ConvertSidToStringSidW(sid, std::ptr::from_mut(&mut string))
                .map_err(|err| io::Error::other(err.to_string()))?;
        }
        let text = unsafe { string.to_string() }
            .map_err(|err| io::Error::other(format!("SID is not valid UTF-16: {err}")))?;
        unsafe {
            LocalFree(Some(HLOCAL(string.0.cast())));
        }
        let digest = sha2::Sha256::digest(text.as_bytes());
        Ok(u32::from_le_bytes([
            digest[0], digest[1], digest[2], digest[3],
        ]))
    }

    /// Effective user identity of the token owned by `process`.
    fn uid_for_process(process: HANDLE) -> io::Result<u32> {
        let mut token = HANDLE::default();
        unsafe {
            OpenProcessToken(process, TOKEN_QUERY, std::ptr::from_mut(&mut token))
                .map_err(|err| io::Error::other(err.to_string()))?;
        }
        let result = (|| {
            let mut needed = 0u32;
            // Fails with ERROR_INSUFFICIENT_BUFFER by design; the
            // required size lands in `needed`.
            let _ = unsafe {
                GetTokenInformation(token, TokenUser, None, 0, std::ptr::from_mut(&mut needed))
            };
            if needed == 0 {
                return Err(io::Error::other("GetTokenInformation reported no size"));
            }
            // TOKEN_USER holds pointers, so the buffer must be
            // pointer-aligned; u64 units satisfy that on all targets.
            let mut buffer = vec![0u64; needed.div_ceil(8) as usize];
            unsafe {
                GetTokenInformation(
                    token,
                    TokenUser,
                    Some(buffer.as_mut_ptr().cast()),
                    needed,
                    std::ptr::from_mut(&mut needed),
                )
                .map_err(|err| io::Error::other(err.to_string()))?;
            }
            // SAFETY: `buffer` holds a TOKEN_USER written by
            // GetTokenInformation; SID_AND_ATTRIBUTES.Sid points into
            // the same allocation and outlives this read.
            let user = unsafe { &*(buffer.as_ptr().cast::<TOKEN_USER>()) };
            uid_for_sid(PSID(user.User.Sid.0))
        })();
        unsafe {
            let _ = CloseHandle(token);
        }
        result
    }

    /// Shared pipe state. `try_clone_box` hands the reader and writer
    /// threads clones of the same handle; the `HANDLE` is closed when
    /// the last clone drops. (`HANDLE` is not `Send`, so it is stored
    /// as `usize` and converted back at each call site.)
    struct PipeInner {
        handle: usize,
        server_side: bool,
        read_timeout: Mutex<Option<Duration>>,
        write_timeout: Mutex<Option<Duration>>,
    }

    impl PipeInner {
        fn win32_handle(&self) -> HANDLE {
            HANDLE(self.handle as *mut core::ffi::c_void)
        }
    }

    impl Drop for PipeInner {
        fn drop(&mut self) {
            unsafe {
                let _ = CloseHandle(self.win32_handle());
            }
        }
    }

    /// Connected named-pipe stream. `server_side` selects which
    /// `GetNamedPipe*ProcessId` call [`EndpointStream::peer_uid`] uses.
    pub struct WindowsPipeStream {
        inner: std::sync::Arc<PipeInner>,
    }

    impl WindowsPipeStream {
        fn new(handle: HANDLE, server_side: bool) -> io::Result<Self> {
            if handle.is_invalid() {
                return Err(io::Error::last_os_error());
            }
            Ok(Self {
                inner: std::sync::Arc::new(PipeInner {
                    handle: handle.0 as usize,
                    server_side,
                    read_timeout: Mutex::new(None),
                    write_timeout: Mutex::new(None),
                }),
            })
        }

        fn peer_pid(&self) -> io::Result<u32> {
            let mut pid = 0u32;
            let result = unsafe {
                if self.inner.server_side {
                    GetNamedPipeClientProcessId(
                        self.inner.win32_handle(),
                        std::ptr::from_mut(&mut pid),
                    )
                } else {
                    GetNamedPipeServerProcessId(
                        self.inner.win32_handle(),
                        std::ptr::from_mut(&mut pid),
                    )
                }
            };
            result.map_err(|err| io::Error::other(err.to_string()))?;
            Ok(pid)
        }
    }

    /// Runs `op` as an overlapped operation on `handle`, waiting up to
    /// `timeout` (`None` = forever). Pipe handles are opened with
    /// `FILE_FLAG_OVERLAPPED` because the daemon splits each
    /// connection across a reader and a writer thread; synchronous
    /// handles serialize (and can deadlock) concurrent same-handle
    /// I/O. Returns the transferred byte count.
    fn overlapped_io(
        handle: HANDLE,
        timeout: Option<Duration>,
        op: impl FnOnce(*mut OVERLAPPED) -> windows::core::Result<()>,
    ) -> io::Result<u32> {
        // SAFETY: unnamed manual-reset=false event owned by this call.
        let event = unsafe { CreateEventW(None, false, false, PCWSTR::null()) }
            .map_err(|err| io::Error::other(err.to_string()))?;
        let mut overlapped = OVERLAPPED {
            hEvent: event,
            ..Default::default()
        };

        let result = match op(std::ptr::from_mut(&mut overlapped)) {
            Ok(()) => overlapped_result(handle, &overlapped),
            Err(err) if win32_code(&err) == Some(ERROR_IO_PENDING) => {
                let ms = timeout.map_or(u32::MAX, |d| {
                    u32::try_from(d.as_millis()).unwrap_or(u32::MAX)
                });
                match unsafe { WaitForSingleObject(event, ms) } {
                    WAIT_OBJECT_0 => overlapped_result(handle, &overlapped),
                    WAIT_TIMEOUT => {
                        // SAFETY: `overlapped` is the pending op's struct.
                        unsafe {
                            let _ = CancelIoEx(handle, Some(std::ptr::from_ref(&overlapped)));
                        }
                        Err(io::Error::new(
                            io::ErrorKind::TimedOut,
                            "timed out waiting for pipe I/O",
                        ))
                    }
                    other => Err(io::Error::other(format!(
                        "WaitForSingleObject failed: {other:?}"
                    ))),
                }
            }
            Err(err) => Err(winto_io(&err)),
        };
        unsafe {
            let _ = CloseHandle(event);
        }
        result
    }

    /// Collects the byte count of a completed overlapped operation.
    fn overlapped_result(handle: HANDLE, overlapped: &OVERLAPPED) -> io::Result<u32> {
        let mut transferred = 0u32;
        // SAFETY: `overlapped` describes a finished op on `handle`.
        unsafe {
            GetOverlappedResult(
                handle,
                overlapped,
                std::ptr::from_mut(&mut transferred),
                false,
            )
        }
        .map(|()| transferred)
        .map_err(|err| winto_io(&err))
    }

    /// Maps a Win32 error onto `io::Error`, preserving the raw code so
    /// callers can still match `ERROR_BROKEN_PIPE` & friends.
    fn winto_io(err: &WinError) -> io::Error {
        match win32_code(err) {
            Some(code) => io::Error::from_raw_os_error(code as i32),
            None => io::Error::other(err.to_string()),
        }
    }

    impl Read for WindowsPipeStream {
        fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
            if buf.is_empty() {
                return Ok(0);
            }
            let timeout = *self
                .inner
                .read_timeout
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            let handle = self.inner.win32_handle();
            // SAFETY: `buf` outlives the call; the overlapped op is
            // waited to completion (or cancelled) inside `overlapped_io`.
            overlapped_io(handle, timeout, |overlapped| unsafe {
                ReadFile(handle, Some(buf), None, Some(overlapped))
            })
            .or_else(|err| match err.raw_os_error() {
                // Broken pipe / disconnected peer read as EOF.
                Some(code)
                    if code == ERROR_BROKEN_PIPE as i32
                        || code == ERROR_PIPE_NOT_CONNECTED as i32 =>
                {
                    Ok(0)
                }
                _ => Err(err),
            })
            .map(|n| n as usize)
        }
    }

    impl Write for WindowsPipeStream {
        fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
            if buf.is_empty() {
                return Ok(0);
            }
            let handle = self.inner.win32_handle();
            // SAFETY: `buf` outlives the call; writes have no deadline
            // knob (see module docs) so they wait indefinitely.
            overlapped_io(handle, None, |overlapped| unsafe {
                WriteFile(handle, Some(buf), None, Some(overlapped))
            })
            .map(|n| n as usize)
        }

        fn flush(&mut self) -> io::Result<()> {
            Ok(())
        }
    }

    impl EndpointStream for WindowsPipeStream {
        fn peer_uid(&self) -> io::Result<u32> {
            let pid = self.peer_pid()?;
            let process = unsafe {
                OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, false, pid)
                    .map_err(|err| io::Error::other(err.to_string()))?
            };
            let result = uid_for_process(process);
            unsafe {
                let _ = CloseHandle(process);
            }
            result
        }

        fn set_read_timeout(&self, timeout: Option<Duration>) -> io::Result<()> {
            *self
                .inner
                .read_timeout
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner) = timeout;
            Ok(())
        }

        fn set_write_timeout(&self, timeout: Option<Duration>) -> io::Result<()> {
            // Stored for symmetry; synchronous pipe writes have no
            // deadline knob, so the value is currently unused (see
            // module docs).
            *self
                .inner
                .write_timeout
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner) = timeout;
            Ok(())
        }

        fn try_clone_box(&self) -> io::Result<Box<dyn EndpointStream>> {
            Ok(Box::new(Self {
                inner: std::sync::Arc::clone(&self.inner),
            }))
        }
    }

    /// Listening named-pipe endpoint. Each [`EndpointListener::accept`]
    /// creates a fresh pipe instance, so callers never see instance
    /// management.
    pub struct WindowsPipeListener {
        name: String,
    }

    impl EndpointListener for WindowsPipeListener {
        fn accept(&self) -> io::Result<Box<dyn EndpointStream>> {
            let name = wide(&self.name);
            loop {
                // SAFETY: `name` is NUL-terminated and outlives the call;
                // a failure yields INVALID_HANDLE_VALUE, checked below.
                // `FILE_FLAG_OVERLAPPED` pairs with the overlapped
                // ConnectNamedPipe below and the overlapped stream I/O.
                let handle = unsafe {
                    CreateNamedPipeW(
                        PCWSTR(name.as_ptr()),
                        FILE_FLAGS_AND_ATTRIBUTES(PIPE_ACCESS_DUPLEX.0 | FILE_FLAG_OVERLAPPED.0),
                        PIPE_TYPE_BYTE
                            | PIPE_READMODE_BYTE
                            | PIPE_WAIT
                            | NAMED_PIPE_MODE(REJECT_REMOTE),
                        PIPE_UNLIMITED_INSTANCES,
                        PIPE_BUFFER_SIZE,
                        PIPE_BUFFER_SIZE,
                        NMPWAIT_USE_DEFAULT_WAIT,
                        None,
                    )
                };
                if handle == INVALID_HANDLE_VALUE || handle.is_invalid() {
                    return Err(io::Error::last_os_error());
                }
                match connect_instance(handle) {
                    InstanceConnect::Connected => {
                        return WindowsPipeStream::new(handle, true)
                            .map(|stream| Box::new(stream) as Box<dyn EndpointStream>);
                    }
                    // Client raced in before ConnectNamedPipe, or
                    // connected then vanished; recreate and serve the
                    // next instance. Not daemon-fatal.
                    InstanceConnect::Retry => unsafe {
                        let _ = CloseHandle(handle);
                    },
                    InstanceConnect::Failed(err) => {
                        unsafe {
                            let _ = CloseHandle(handle);
                        }
                        return Err(err);
                    }
                }
            }
        }
    }

    enum InstanceConnect {
        Connected,
        Retry,
        Failed(io::Error),
    }

    /// Waits for a client on a freshly created pipe instance. The pipe
    /// handle is overlapped, so `ConnectNamedPipe` normally reports
    /// `ERROR_IO_PENDING` and completion is collected via the event.
    fn connect_instance(handle: HANDLE) -> InstanceConnect {
        // SAFETY: unnamed auto-reset event owned by this call.
        let event = match unsafe { CreateEventW(None, false, false, PCWSTR::null()) } {
            Ok(event) => event,
            Err(err) => return InstanceConnect::Failed(io::Error::other(err.to_string())),
        };
        let mut overlapped = OVERLAPPED {
            hEvent: event,
            ..Default::default()
        };

        let outcome =
            match unsafe { ConnectNamedPipe(handle, Some(std::ptr::from_mut(&mut overlapped))) } {
                Ok(()) => InstanceConnect::Connected,
                Err(err) if win32_code(&err) == Some(ERROR_IO_PENDING) => {
                    match unsafe { WaitForSingleObject(event, u32::MAX) } {
                        WAIT_OBJECT_0 => match overlapped_result(handle, &overlapped) {
                            Ok(_) => InstanceConnect::Connected,
                            Err(err) => classify_connect_error(&err),
                        },
                        other => InstanceConnect::Failed(io::Error::other(format!(
                            "WaitForSingleObject on pipe connect failed: {other:?}"
                        ))),
                    }
                }
                Err(err) => classify_connect_error_io(&err),
            };
        unsafe {
            let _ = CloseHandle(event);
        }
        outcome
    }

    /// Maps a `ConnectNamedPipe` Win32 failure onto retry vs fatal.
    fn classify_connect_error_io(err: &WinError) -> InstanceConnect {
        classify_connect_error(&winto_io(err))
    }

    /// Maps a connect failure onto retry vs fatal.
    fn classify_connect_error(err: &io::Error) -> InstanceConnect {
        match err.raw_os_error() {
            // A client raced in before ConnectNamedPipe: it is
            // waiting on the instance we just close, so recreate and
            // serve it next.
            Some(code) if code == ERROR_PIPE_CONNECTED as i32 => InstanceConnect::Retry,
            // Client connected then vanished before the handshake;
            // not daemon-fatal.
            Some(code) if code == ERROR_NO_DATA as i32 || code == ERROR_BROKEN_PIPE as i32 => {
                InstanceConnect::Retry
            }
            _ => InstanceConnect::Failed(io::Error::other(err.to_string())),
        }
    }

    /// Connects to the daemon pipe derived from `path`.
    ///
    /// Retries briefly on `ERROR_PIPE_BUSY`/`ERROR_FILE_NOT_FOUND`
    /// because the listener creates a fresh instance per `accept`;
    /// callers running `connect_or_spawn` retry on their own budget.
    ///
    /// # Errors
    ///
    /// Returns the underlying [`io::Error`] when the pipe cannot be
    /// opened.
    pub fn connect(path: &Path) -> io::Result<WindowsPipeStream> {
        let name = wide(&pipe_name_for(path));
        let deadline = Instant::now() + Duration::from_secs(5);
        loop {
            // SAFETY: `name` is NUL-terminated; GENERIC_READ|WRITE on a
            // byte pipe with overlapped I/O (concurrent reader/writer
            // threads share the handle).
            let result = unsafe {
                CreateFileW(
                    PCWSTR(name.as_ptr()),
                    GENERIC_READ.0 | GENERIC_WRITE.0,
                    FILE_SHARE_MODE(0),
                    None,
                    OPEN_EXISTING,
                    FILE_FLAGS_AND_ATTRIBUTES(FILE_FLAG_OVERLAPPED.0),
                    None,
                )
            };
            match result {
                Ok(handle) => return WindowsPipeStream::new(handle, false),
                Err(err) => {
                    match win32_code(&err) {
                        Some(ERROR_PIPE_BUSY) => {
                            let _ = unsafe { WaitNamedPipeW(PCWSTR(name.as_ptr()), 2_000) };
                        }
                        Some(ERROR_FILE_NOT_FOUND) if Instant::now() < deadline => {}
                        _ => return Err(io::Error::other(err.to_string())),
                    }
                    std::thread::sleep(Duration::from_millis(20));
                }
            }
        }
    }

    /// Binds a listening pipe derived from `path`. The pipe name is
    /// per-project; `accept` materializes one instance at a time.
    ///
    /// # Errors
    ///
    /// Returns the underlying [`io::Error`] when the first instance
    /// cannot be created.
    pub fn bind(path: &Path) -> io::Result<WindowsPipeListener> {
        // Validate the name is usable by creating and closing the
        // first instance eagerly; `accept` recreates instances per
        // connection.
        let name = pipe_name_for(path);
        let wide_name = wide(&name);
        let handle = unsafe {
            CreateNamedPipeW(
                PCWSTR(wide_name.as_ptr()),
                FILE_FLAGS_AND_ATTRIBUTES(
                    PIPE_ACCESS_DUPLEX.0
                        | FILE_FLAG_OVERLAPPED.0
                        | windows::Win32::Storage::FileSystem::FILE_FLAG_FIRST_PIPE_INSTANCE.0,
                ),
                PIPE_TYPE_BYTE | PIPE_READMODE_BYTE | PIPE_WAIT | NAMED_PIPE_MODE(REJECT_REMOTE),
                1,
                PIPE_BUFFER_SIZE,
                PIPE_BUFFER_SIZE,
                NMPWAIT_USE_DEFAULT_WAIT,
                None,
            )
        };
        if handle == INVALID_HANDLE_VALUE || handle.is_invalid() {
            return Err(io::Error::last_os_error());
        }
        unsafe {
            let _ = CloseHandle(handle);
        }
        Ok(WindowsPipeListener { name })
    }

    /// Effective user identity of the current process, matching the
    /// peer-side computation in [`EndpointStream::peer_uid`].
    ///
    /// # Errors
    ///
    /// Returns the platform error when the process token cannot be
    /// opened or read.
    pub fn local_uid() -> io::Result<u32> {
        // GetCurrentProcess returns a pseudo-handle that must not be
        // closed; uid_for_process only reads its token.
        let process = unsafe { GetCurrentProcess() };
        uid_for_process(process)
    }
}

#[cfg(windows)]
pub use windows::{WindowsPipeListener, WindowsPipeStream, bind, connect, local_uid};
