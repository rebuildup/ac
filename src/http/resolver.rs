//! DNS resolution with a hard deadline and bounded helpers.
//!
//! `ureq`'s request timeout is an absolute deadline for socket
//! operations, but name resolution goes through `ToSocketAddrs`
//! (`getaddrinfo`), which blocks uninterruptibly — a stalled resolver
//! would hang a worker thread forever. Lookups therefore run on a
//! fixed pool of helper threads and are bounded by [`DNS_TIMEOUT`].
//!
//! The pool is the capacity contract: a lookup that outlives its
//! deadline keeps occupying its worker until `getaddrinfo` actually
//! returns, so repeated timeouts cannot accumulate unbounded threads.
//! When every worker is busy or the queue is full, callers fail fast
//! with a normal transport error instead of queueing forever, and
//! slots become reusable again once the OS resolver unblocks.

use std::io;
use std::net::{SocketAddr, ToSocketAddrs};
use std::sync::mpsc::{self, SyncSender, TrySendError};
use std::sync::{Arc, Mutex, OnceLock};
use std::thread;
use std::time::Duration;

use ureq::Resolver;

/// Hard cap for a single DNS lookup.
const DNS_TIMEOUT: Duration = Duration::from_secs(10);

/// Fixed number of DNS helper threads per process.
const WORKER_COUNT: usize = 4;

/// Lookups queued ahead of the workers; excess resolves fail fast.
const QUEUE_CAPACITY: usize = WORKER_COUNT * 4;

type Lookup = dyn Fn(&str) -> io::Result<Vec<SocketAddr>> + Send + Sync;

struct Job {
    netloc: String,
    reply: mpsc::Sender<io::Result<Vec<SocketAddr>>>,
}

/// Bounded pool of DNS worker threads sharing one job queue.
struct Pool {
    jobs: SyncSender<Job>,
    timeout: Duration,
}

impl Pool {
    fn spawn(lookup: Arc<Lookup>, timeout: Duration) -> io::Result<Self> {
        let (tx, rx) = mpsc::sync_channel::<Job>(QUEUE_CAPACITY);
        let rx = Arc::new(Mutex::new(rx));
        for index in 0..WORKER_COUNT {
            let rx = Arc::clone(&rx);
            let lookup = Arc::clone(&lookup);
            thread::Builder::new()
                .name(format!("atc-dns-{index}"))
                .spawn(move || {
                    loop {
                        let job = {
                            let Ok(guard) = rx.lock() else { break };
                            match guard.recv() {
                                Ok(job) => job,
                                Err(_) => break,
                            }
                        };
                        let _ = job.reply.send(lookup(&job.netloc));
                    }
                })
                .map_err(io::Error::other)?;
        }
        Ok(Self { jobs: tx, timeout })
    }

    fn resolve(&self, netloc: &str) -> io::Result<Vec<SocketAddr>> {
        let (reply, rx) = mpsc::channel();
        let job = Job {
            netloc: netloc.to_owned(),
            reply,
        };
        self.jobs.try_send(job).map_err(|err| match err {
            TrySendError::Full(_) => io::Error::new(
                io::ErrorKind::WouldBlock,
                format!("dns worker pool busy; lookup for {netloc} rejected"),
            ),
            TrySendError::Disconnected(_) => io::Error::other("dns worker pool unavailable"),
        })?;
        match rx.recv_timeout(self.timeout) {
            Ok(result) => result,
            Err(mpsc::RecvTimeoutError::Timeout) => Err(io::Error::new(
                io::ErrorKind::TimedOut,
                format!("dns lookup for {netloc} timed out"),
            )),
            Err(mpsc::RecvTimeoutError::Disconnected) => {
                Err(io::Error::other("dns lookup worker failed"))
            }
        }
    }
}

fn real_lookup(netloc: &str) -> io::Result<Vec<SocketAddr>> {
    netloc.to_socket_addrs().map(std::iter::Iterator::collect)
}

static POOL: OnceLock<io::Result<Pool>> = OnceLock::new();

/// Resolver that bounds `to_socket_addrs` with [`DNS_TIMEOUT`] on the
/// process-wide worker pool.
#[derive(Debug)]
pub(crate) struct TimeoutResolver;

impl Resolver for TimeoutResolver {
    fn resolve(&self, netloc: &str) -> io::Result<Vec<SocketAddr>> {
        let pool = POOL.get_or_init(|| {
            let lookup: Arc<Lookup> = Arc::new(real_lookup);
            Pool::spawn(lookup, DNS_TIMEOUT)
        });
        match pool {
            Ok(pool) => pool.resolve(netloc),
            Err(_) => Err(io::Error::other("dns worker pool failed to start")),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicUsize, Ordering};

    const FAST: Duration = Duration::from_millis(150);

    /// Gate that parks lookups until `open` is set.
    struct Gate {
        open: Mutex<bool>,
        cv: std::sync::Condvar,
    }

    impl Gate {
        fn new() -> Self {
            Self {
                open: Mutex::new(false),
                cv: std::sync::Condvar::new(),
            }
        }

        fn release(&self) {
            *self.open.lock().unwrap() = true;
            self.cv.notify_all();
        }
    }

    /// Lookup that parks every caller on `gate` after recording
    /// that a worker entered it.
    fn gated_lookup(entered: Arc<AtomicUsize>, gate: Arc<Gate>) -> Arc<Lookup> {
        Arc::new(move |_netloc: &str| {
            entered.fetch_add(1, Ordering::SeqCst);
            let mut open = gate.open.lock().unwrap();
            while !*open {
                open = gate.cv.wait(open).unwrap();
            }
            Ok(vec!["127.0.0.1:80".parse().unwrap()])
        })
    }

    fn spawn_pool(lookup: Arc<Lookup>) -> Pool {
        Pool::spawn(lookup, FAST).unwrap()
    }

    #[test]
    fn resolve_returns_lookup_result() {
        let pool = spawn_pool(Arc::new(|_netloc| {
            Ok(vec!["127.0.0.1:443".parse().unwrap()])
        }));
        let addrs = pool.resolve("example.com:443").unwrap();
        assert_eq!(addrs, vec!["127.0.0.1:443".parse().unwrap()]);
    }

    #[test]
    fn stalled_lookups_do_not_accumulate_workers() {
        let entered = Arc::new(AtomicUsize::new(0));
        let gate = Arc::new(Gate::new());
        let pool = spawn_pool(gated_lookup(entered.clone(), gate.clone()));

        thread::scope(|scope| {
            for _ in 0..WORKER_COUNT {
                scope.spawn(|| pool.resolve("stuck.example:443"));
            }
            // Wait until every worker is inside the gated lookup.
            while entered.load(Ordering::SeqCst) < WORKER_COUNT {
                thread::sleep(Duration::from_millis(5));
            }
            // All workers busy: this resolve is queued but must hit the
            // caller-side deadline without spawning more helpers.
            let err = pool.resolve("queued.example:443").unwrap_err();
            assert_eq!(err.kind(), io::ErrorKind::TimedOut);
            // Open the gate; workers become reusable.
            gate.release();
        });
        assert!(pool.resolve("recovered.example:443").is_ok());
    }

    #[test]
    fn saturated_pool_rejects_fast() {
        let entered = Arc::new(AtomicUsize::new(0));
        // Never released: workers stay inside the lookup for the rest
        // of the test process.
        let gate = Arc::new(Gate::new());
        let pool = spawn_pool(gated_lookup(entered.clone(), gate));

        thread::scope(|scope| {
            for _ in 0..WORKER_COUNT {
                scope.spawn(|| pool.resolve("fill.example:443"));
            }
            while entered.load(Ordering::SeqCst) < WORKER_COUNT {
                thread::sleep(Duration::from_millis(5));
            }
            // Fill the queue deterministically through the same channel
            // the workers drain; replies go to dropped receivers.
            for _ in 0..QUEUE_CAPACITY {
                let (reply, _rx) = mpsc::channel();
                pool.jobs
                    .try_send(Job {
                        netloc: "queued.example:443".to_owned(),
                        reply,
                    })
                    .unwrap();
            }
            // Workers busy + queue full: the next resolve fails fast.
            let err = pool.resolve("overflow.example:443").unwrap_err();
            assert_eq!(err.kind(), io::ErrorKind::WouldBlock);
        });
    }

    #[test]
    fn lookup_error_propagates() {
        let pool = spawn_pool(Arc::new(|_netloc| {
            Err(io::Error::new(io::ErrorKind::NotFound, "nx"))
        }));
        let err = pool.resolve("missing.example:443").unwrap_err();
        assert_eq!(err.kind(), io::ErrorKind::NotFound);
    }
}
