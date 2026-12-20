//! DNS resolution with a hard deadline.
//!
//! `ureq`'s request timeout is an absolute deadline for socket
//! operations, but name resolution goes through `ToSocketAddrs`
//! (`getaddrinfo`), which blocks uninterruptibly — a stalled resolver
//! would hang a worker thread forever. Lookups therefore run on a
//! helper thread and are bounded by [`DNS_TIMEOUT`].

use std::io;
use std::net::{SocketAddr, ToSocketAddrs};
use std::sync::mpsc;
use std::thread;
use std::time::Duration;

use ureq::Resolver;

/// Hard cap for a single DNS lookup.
const DNS_TIMEOUT: Duration = Duration::from_secs(10);

/// Resolver that bounds `to_socket_addrs` with [`DNS_TIMEOUT`].
#[derive(Debug)]
pub(super) struct TimeoutResolver;

impl Resolver for TimeoutResolver {
    fn resolve(&self, netloc: &str) -> io::Result<Vec<SocketAddr>> {
        let lookup = netloc.to_owned();
        let (tx, rx) = mpsc::channel();
        thread::Builder::new()
            .name("ac-dns".to_owned())
            .spawn(move || {
                let _ = tx.send(
                    lookup
                        .to_socket_addrs()
                        .map(std::iter::Iterator::collect::<Vec<SocketAddr>>),
                );
            })
            .map_err(io::Error::other)?;
        match rx.recv_timeout(DNS_TIMEOUT) {
            Ok(result) => result,
            Err(mpsc::RecvTimeoutError::Timeout) => Err(io::Error::new(
                io::ErrorKind::TimedOut,
                format!("dns lookup for {netloc} timed out"),
            )),
            Err(mpsc::RecvTimeoutError::Disconnected) => {
                Err(io::Error::other("dns lookup thread failed"))
            }
        }
    }
}
