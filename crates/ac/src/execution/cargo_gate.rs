//! Per-target-dir serialization for `cargo build` invocations (#529).
//!
//! Cargo serializes concurrent builds of one target directory on
//! `.cargo-lock`, so ac-submitted compiles queue invisibly behind each
//! other — and behind external holders such as rust-analyzer or a user
//! shell. This gate orders ac-owned builds by job-class rank *before*
//! cargo sees them: a waiter with a better (lower) rank than the
//! current holder preempts it — the holder notices through
//! [`GateGuard::preempted`] and is expected to cancel its own job —
//! while equal ranks stay FIFO. External lock holders are out of
//! scope; the compile wait loop reports those separately as
//! `waiting for cargo lock`.

use std::collections::{HashMap, VecDeque};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Condvar, Mutex};
use std::time::Duration;

/// Registry of per-target-dir build gates. One instance is shared by
/// the whole daemon so watcher auto-tests and manual requests contend
/// on the same ordering.
#[derive(Default)]
pub struct CargoGates {
    inner: Mutex<HashMap<PathBuf, Arc<Gate>>>,
}

/// Why [`CargoGates::acquire`] returned without the slot.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum GateError {
    /// The caller's abort predicate fired while queued (the owning run
    /// reached a terminal phase).
    Aborted,
}

impl std::fmt::Display for GateError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Aborted => f.write_str("build gate wait aborted"),
        }
    }
}

impl std::error::Error for GateError {}

struct Gate {
    state: Mutex<GateState>,
    cond: Condvar,
}

#[derive(Default)]
struct GateState {
    holder: Option<Holder>,
    waiters: VecDeque<Waiter>,
    next_seq: u64,
}

struct Holder {
    /// Job-class rank; lower preempts higher (#529).
    rank: u8,
    /// Set when a better-ranked waiter arrives; the holder's compile
    /// loop observes this and cancels its own job.
    preempted: Arc<AtomicBool>,
}

struct Waiter {
    seq: u64,
    rank: u8,
}

/// Held slot for one target dir. Dropping releases the slot and wakes
/// the best-ranked waiter.
pub struct GateGuard {
    gate: Arc<Gate>,
    /// Set when a better-ranked waiter preempted this holder.
    preempted: Arc<AtomicBool>,
}

impl GateGuard {
    /// Whether a higher-priority waiter asked this holder to yield.
    /// The holder should cancel its in-flight job and let the guard
    /// drop; the waiter is granted once the slot frees.
    #[must_use]
    pub fn preempted(&self) -> bool {
        self.preempted.load(Ordering::Relaxed)
    }
}

impl Drop for GateGuard {
    fn drop(&mut self) {
        if let Ok(mut state) = self.gate.state.lock() {
            state.holder = None;
        }
        self.gate.cond.notify_all();
    }
}

impl CargoGates {
    /// Blocks until `target_dir`'s build slot is granted to a waiter of
    /// `rank` (lower wins; ties are FIFO). `abort`, when given, is
    /// polled while queued and cancels the wait — used so superseded
    /// or cancelled runs do not occupy the queue.
    ///
    /// # Errors
    ///
    /// [`GateError::Aborted`] when `abort` returns true while waiting.
    pub fn acquire(
        &self,
        target_dir: &Path,
        rank: u8,
        abort: Option<&dyn Fn() -> bool>,
    ) -> Result<GateGuard, GateError> {
        let gate = {
            let mut inner = self
                .inner
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            inner
                .entry(target_dir.to_path_buf())
                .or_insert_with(|| {
                    Arc::new(Gate {
                        state: Mutex::new(GateState::default()),
                        cond: Condvar::new(),
                    })
                })
                .clone()
        };

        let mut state = gate
            .state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let seq = {
            let seq = state.next_seq;
            state.next_seq += 1;
            seq
        };
        state.waiters.push_back(Waiter { seq, rank });
        let preempted = Arc::new(AtomicBool::new(false));

        loop {
            if abort.is_some_and(|abort| abort()) {
                state.waiters.retain(|waiter| waiter.seq != seq);
                return Err(GateError::Aborted);
            }

            // Preempt a worse-ranked holder as soon as we queue: the
            // flag is idempotent and the holder cancels on its next
            // compile-loop poll.
            if let Some(holder) = &state.holder {
                if rank < holder.rank {
                    holder.preempted.store(true, Ordering::Relaxed);
                }
            }

            if state.holder.is_none() {
                // Grant the best-ranked waiter; ties break on seq (FIFO).
                let best = state
                    .waiters
                    .iter()
                    .enumerate()
                    .min_by_key(|(_, waiter)| (waiter.rank, waiter.seq))
                    .map(|(index, _)| index);
                if best.is_some_and(|index| state.waiters[index].seq == seq) {
                    state.waiters.remove(best.unwrap_or(0));
                    state.holder = Some(Holder {
                        rank,
                        preempted: Arc::clone(&preempted),
                    });
                    drop(state);
                    return Ok(GateGuard { gate, preempted });
                }
            }

            // Wait in slices so abort stays responsive; condvar wakes
            // early on release/notify.
            state = gate
                .cond
                .wait_timeout(state, Duration::from_millis(200))
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .0;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::mpsc;
    use std::time::Instant;

    const INTERACTIVE: u8 = 0;
    const NORMAL: u8 = 1;
    const BULK: u8 = 2;

    #[test]
    fn grants_in_fifo_order_within_rank() {
        let gates = CargoGates::default();
        let dir = Path::new("/tmp/gate-fifo");
        let first = gates.acquire(dir, NORMAL, None).expect("first");
        let (tx, rx) = mpsc::channel();
        let handle = std::thread::spawn({
            let tx = tx.clone();
            move || {
                let second = gates.acquire(dir, NORMAL, None).expect("second");
                tx.send(()).expect("send");
                drop(second);
            }
        });
        // Give the waiter time to enqueue, then release.
        std::thread::sleep(Duration::from_millis(50));
        drop(first);
        rx.recv_timeout(Duration::from_secs(2)).expect("granted");
        handle.join().expect("join");
    }

    #[test]
    fn better_rank_waiter_preempts_bulk_holder() {
        let gates = CargoGates::default();
        let dir = Path::new("/tmp/gate-preempt");
        let holder = gates.acquire(dir, BULK, None).expect("holder");
        assert!(!holder.preempted());

        let (tx, rx) = mpsc::channel();
        let handle = std::thread::spawn({
            let tx = tx.clone();
            move || {
                let guard = gates.acquire(dir, NORMAL, None).expect("waiter");
                tx.send(()).expect("send");
                drop(guard);
            }
        });

        // The waiter preempts the Bulk holder; once the holder drops,
        // the Normal waiter is granted.
        let deadline = Instant::now() + Duration::from_secs(2);
        while !holder.preempted() && Instant::now() < deadline {
            std::thread::sleep(Duration::from_millis(10));
        }
        assert!(holder.preempted(), "bulk holder was not preempted");
        drop(holder);
        rx.recv_timeout(Duration::from_secs(2)).expect("granted");
        handle.join().expect("join");
    }

    #[test]
    fn equal_rank_does_not_preempt() {
        let gates = CargoGates::default();
        let dir = Path::new("/tmp/gate-equal");
        let holder = gates.acquire(dir, NORMAL, None).expect("holder");
        let (tx, rx) = mpsc::channel();
        let handle = std::thread::spawn({
            let tx = tx.clone();
            move || {
                let _guard = gates.acquire(dir, NORMAL, None).expect("waiter");
                tx.send(()).expect("send");
            }
        });
        std::thread::sleep(Duration::from_millis(50));
        assert!(!holder.preempted(), "equal rank must not preempt");
        drop(holder);
        rx.recv_timeout(Duration::from_secs(2)).expect("granted");
        handle.join().expect("join");
    }

    #[test]
    fn abort_exits_the_queue() {
        let gates = CargoGates::default();
        let dir = Path::new("/tmp/gate-abort");
        let _holder = gates.acquire(dir, NORMAL, None).expect("holder");
        let fired = Arc::new(AtomicBool::new(false));
        let flag = Arc::clone(&fired);
        let handle = std::thread::spawn(move || {
            let abort = || flag.load(Ordering::Relaxed);
            gates.acquire(dir, INTERACTIVE, Some(&abort))
        });
        std::thread::sleep(Duration::from_millis(50));
        fired.store(true, Ordering::Relaxed);
        let result = handle.join().expect("join").err().expect("aborted");
        assert_eq!(result, GateError::Aborted);
    }
}
