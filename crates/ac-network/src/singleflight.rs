//! Request coalescing (single-flight): concurrent fetches of the same
//! cache key share one in-flight request (spike #9 §6「リクエスト集約」,
//! plan §13).
//!
//! [`SingleFlight::run`] dedups by key: the first caller executes `f`,
//! concurrent callers wait and receive a clone of the result. On
//! failure the entry is dropped and one waiter retries as the new
//! leader, so a transient error is retried rather than propagated to
//! every waiter.

use std::collections::HashMap;
use std::sync::{Arc, Condvar, Mutex, MutexGuard};

use crate::error::Error;

struct Flight<V> {
    state: Mutex<FlightState<V>>,
    done: Condvar,
}

enum FlightState<V> {
    Running,
    /// `Ok` shares the value; `Err(())` makes waiters retry as leader.
    Finished(Result<V, ()>),
}

/// Deduplicates concurrent computations by key.
pub struct SingleFlight<V> {
    flights: Mutex<HashMap<String, Arc<Flight<V>>>>,
}

impl<V> Default for SingleFlight<V> {
    fn default() -> Self {
        Self {
            flights: Mutex::new(HashMap::new()),
        }
    }
}

impl<V: Clone + Send> SingleFlight<V> {
    /// Runs `f` for `key`, coalescing with any in-flight call for the
    /// same key.
    ///
    /// # Errors
    ///
    /// Returns whatever `f` returns for the leader; waiters of a failed
    /// flight retry as leader and surface their own error.
    pub fn run(&self, key: &str, f: impl FnOnce() -> Result<V, Error>) -> Result<V, Error> {
        loop {
            let flight = {
                let mut flights = lock(&self.flights);
                if let Some(flight) = flights.get(key) {
                    flight.clone()
                } else {
                    let flight = Arc::new(Flight {
                        state: Mutex::new(FlightState::Running),
                        done: Condvar::new(),
                    });
                    flights.insert(key.to_owned(), flight.clone());
                    drop(flights);
                    let result = f();
                    let stored = result.as_ref().map(Clone::clone).map_err(|_| ());
                    finish(&flight, stored);
                    // Keep a successful clone for waiters, then drop
                    // the entry so later calls start fresh.
                    let mut flights = lock(&self.flights);
                    flights.remove(key);
                    return result;
                }
            };
            // Waiter of a failed flight loops to become the new leader.
            if let Ok(value) = wait_for_result(&flight) {
                return Ok(value);
            }
        }
    }
}

fn finish<V>(flight: &Flight<V>, result: Result<V, ()>) {
    let mut state = lock(&flight.state);
    *state = FlightState::Finished(result);
    flight.done.notify_all();
}

fn wait_for_result<V: Clone>(flight: &Flight<V>) -> Result<V, ()> {
    let mut state = lock(&flight.state);
    loop {
        match &*state {
            FlightState::Running => {
                state = flight
                    .done
                    .wait(state)
                    .unwrap_or_else(std::sync::PoisonError::into_inner);
            }
            FlightState::Finished(result) => return result.clone(),
        }
    }
}

fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::time::Duration;

    #[test]
    fn concurrent_calls_share_one_execution() {
        let flight = SingleFlight::default();
        let calls = Arc::new(AtomicUsize::new(0));
        let barrier = Arc::new(std::sync::Barrier::new(4));

        let results = std::thread::scope(|scope| {
            let handles: Vec<_> = (0..4)
                .map(|_| {
                    let flight = &flight;
                    let calls = calls.clone();
                    let barrier = barrier.clone();
                    scope.spawn(move || {
                        barrier.wait();
                        flight
                            .run("key", || {
                                calls.fetch_add(1, Ordering::SeqCst);
                                std::thread::sleep(Duration::from_millis(50));
                                Ok(7)
                            })
                            .expect("run")
                    })
                })
                .collect::<Vec<_>>();
            handles
                .into_iter()
                .map(|handle| handle.join().expect("join"))
                .collect::<Vec<_>>()
        });
        assert!(results.iter().all(|value| *value == 7));
        assert_eq!(calls.load(Ordering::SeqCst), 1);
    }

    #[test]
    fn failure_drops_flight_so_next_call_retries() {
        let flight = SingleFlight::<i32>::default();
        let attempts = Arc::new(AtomicUsize::new(0));
        let failed = flight.run("key", || {
            attempts.fetch_add(1, Ordering::SeqCst);
            Err(Error::Coalesced("first".to_owned()))
        });
        assert!(failed.is_err());
        let result = flight
            .run("key", || {
                attempts.fetch_add(1, Ordering::SeqCst);
                Ok(3)
            })
            .expect("run");
        assert_eq!(result, 3);
        assert_eq!(attempts.load(Ordering::SeqCst), 2);
    }

    #[test]
    fn distinct_keys_do_not_coalesce() {
        let flight = SingleFlight::default();
        let calls = Arc::new(AtomicUsize::new(0));
        let a = flight
            .run("a", || {
                calls.fetch_add(1, Ordering::SeqCst);
                Ok(1)
            })
            .expect("a");
        let b = flight
            .run("b", || {
                calls.fetch_add(1, Ordering::SeqCst);
                Ok(2)
            })
            .expect("b");
        assert_eq!((a, b), (1, 2));
        assert_eq!(calls.load(Ordering::SeqCst), 2);
    }
}
