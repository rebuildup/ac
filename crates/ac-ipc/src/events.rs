//! Server→client event fan-out.
//!
//! Each subscribed connection registers its outbound queue with the
//! [`EventHub`]; [`EventHub::publish`] wraps the payload in the fixed
//! [`Event`] envelope (per-subscription sequence number, topic,
//! timestamp) and delivers it. Producers (session/job state changes)
//! land with #17/#20 — this module only defines the delivery mechanism.
//!
//! Slow-consumer policy: every connection has a bounded outbound queue
//! shared by responses and events. [`EventHub::publish`] uses
//! `try_send`; a subscriber whose queue is full is dropped (its
//! subscription is removed) rather than allowed to stall the daemon.
//! Request responses still apply backpressure to that one connection.

use std::collections::HashMap;
use std::sync::mpsc::SyncSender;
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::{SystemTime, UNIX_EPOCH};

use serde_json::Value;

use crate::protocol::{Event, ServerMessage};

/// Capacity of a connection's outbound queue (responses + events).
pub const OUTBOUND_QUEUE_CAPACITY: usize = 256;

#[derive(Default)]
struct HubInner {
    /// `(connection token, client-chosen subscription id)` → subscriber.
    subscribers: HashMap<(u64, u64), Subscriber>,
}

struct Subscriber {
    sender: SyncSender<ServerMessage>,
    next_seq: u64,
    subscription: u64,
}

/// Cloneable registry of event subscribers, shared by all connections
/// of one daemon process.
#[derive(Clone, Default)]
pub struct EventHub {
    inner: Arc<Mutex<HubInner>>,
}

impl EventHub {
    /// Registers `sender` for events on subscription `id` within
    /// `connection`. Returns `false` when the pair is already
    /// registered; events may be published to the new subscriber before
    /// the caller's acknowledgement reaches the client.
    ///
    /// # Errors
    ///
    /// Never fails; poisoning is handled by recovering the guard.
    #[must_use]
    pub fn add(&self, connection: u64, id: u64, sender: SyncSender<ServerMessage>) -> bool {
        let mut inner = lock(&self.inner);
        if inner.subscribers.contains_key(&(connection, id)) {
            return false;
        }
        inner.subscribers.insert(
            (connection, id),
            Subscriber {
                sender,
                next_seq: 0,
                subscription: id,
            },
        );
        true
    }

    /// Removes one subscription. Unknown ids are ignored.
    pub fn remove(&self, connection: u64, id: u64) {
        lock(&self.inner).subscribers.remove(&(connection, id));
    }

    /// Removes every subscription owned by `connection`. Called on
    /// connection teardown so a dead client's queue cannot accumulate
    /// events.
    pub fn remove_connection(&self, connection: u64) {
        lock(&self.inner)
            .subscribers
            .retain(|(conn, _), _| *conn != connection);
    }

    /// Broadcasts `topic`/`payload` to every subscriber as an
    /// [`Event`] with a fresh per-subscription sequence number.
    /// Subscribers whose queue is full or closed are removed.
    pub fn publish(&self, topic: &str, payload: &Value) {
        let timestamp_ms = unix_time_ms();
        let mut inner = lock(&self.inner);
        let mut dead = Vec::new();
        for (&key, subscriber) in &mut inner.subscribers {
            let seq = subscriber.next_seq;
            subscriber.next_seq += 1;
            let message = ServerMessage::Event(Event {
                subscription: subscriber.subscription,
                seq,
                topic: topic.to_string(),
                payload: payload.clone(),
                timestamp_ms,
            });
            if subscriber.sender.try_send(message).is_err() {
                dead.push(key);
            }
        }
        for key in dead {
            inner.subscribers.remove(&key);
        }
    }

    /// Number of live subscriptions. Diagnostics and tests.
    #[must_use]
    pub fn subscriber_count(&self) -> usize {
        lock(&self.inner).subscribers.len()
    }
}

fn lock(inner: &Mutex<HubInner>) -> MutexGuard<'_, HubInner> {
    inner
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
}

fn unix_time_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |duration| {
            u64::try_from(duration.as_millis()).unwrap_or(u64::MAX)
        })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn publish_delivers_sequenced_events() {
        let hub = EventHub::default();
        let (tx, rx) = std::sync::mpsc::sync_channel(OUTBOUND_QUEUE_CAPACITY);
        assert!(hub.add(1, 10, tx));

        hub.publish("session.changed", &serde_json::json!({"n": 1}));
        hub.publish("session.changed", &serde_json::json!({"n": 2}));

        let first = rx.try_recv().expect("first event");
        let second = rx.try_recv().expect("second event");
        let ServerMessage::Event(first) = first else {
            panic!("expected event");
        };
        let ServerMessage::Event(second) = second else {
            panic!("expected event");
        };
        assert_eq!(first.subscription, 10);
        assert_eq!(first.seq, 0);
        assert_eq!(second.seq, 1);
        assert_eq!(first.topic, "session.changed");
        assert_eq!(first.payload["n"], 1);
        assert_eq!(hub.subscriber_count(), 1);
    }

    #[test]
    fn add_rejects_duplicate_subscription() {
        let hub = EventHub::default();
        let (tx, _rx) = std::sync::mpsc::sync_channel(OUTBOUND_QUEUE_CAPACITY);
        assert!(hub.add(1, 5, tx.clone()));
        assert!(!hub.add(1, 5, tx));
        // Same subscription id on another connection is independent.
        let (tx2, _rx2) = std::sync::mpsc::sync_channel(OUTBOUND_QUEUE_CAPACITY);
        assert!(hub.add(2, 5, tx2));
    }

    #[test]
    fn remove_connection_drops_all_its_subscriptions() {
        let hub = EventHub::default();
        for id in [1, 2] {
            let (tx, _rx) = std::sync::mpsc::sync_channel(OUTBOUND_QUEUE_CAPACITY);
            assert!(hub.add(7, id, tx));
        }
        let (tx, _rx) = std::sync::mpsc::sync_channel(OUTBOUND_QUEUE_CAPACITY);
        assert!(hub.add(8, 1, tx));

        hub.remove_connection(7);
        assert_eq!(hub.subscriber_count(), 1);
    }

    #[test]
    fn full_queue_drops_slow_subscriber() {
        let hub = EventHub::default();
        let (tx, _rx) = std::sync::mpsc::sync_channel(1);
        assert!(hub.add(1, 1, tx));
        hub.publish("t", &serde_json::json!(null)); // fills the queue
        hub.publish("t", &serde_json::json!(null)); // try_send fails → dropped
        assert_eq!(hub.subscriber_count(), 0);
    }
}
