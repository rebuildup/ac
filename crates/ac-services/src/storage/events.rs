//! Persistent event log and its in-memory notify seam (C-11).
//!
//! Events are appended to the `events` table inside the same write
//! transaction discipline as every other mutation, so `seq` ordering is
//! the commit order. Subscribers receive committed events through an
//! in-memory channel — the seam issue #16 binds to the IPC event stream.
//! `subscribe` replays nothing; clients that need history use
//! [`EventLog::after`] (subscribe-after-seq pattern: query `after(last_seq)`
//! then subscribe for live events).

use std::sync::Mutex;
use std::sync::mpsc::{self, Receiver, Sender};

use rusqlite::{Row, Transaction};
use serde::{Deserialize, Serialize};

use crate::data::{Database, Error, now_unix_millis};

/// One committed event-log entry.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Event {
    /// Monotonic sequence number assigned at commit; gaps are possible
    /// after [`EventLog::prune_before`].
    pub seq: i64,
    /// Event kind (e.g. `session.created`, `job.finished`). The vocabulary
    /// is owned by the emitting layer, not this module.
    pub kind: String,
    /// Structured payload as JSON.
    pub payload: serde_json::Value,
    /// Commit time, milliseconds since the Unix epoch.
    pub created_at: i64,
}

/// Fan-out of committed events to in-memory subscribers.
///
/// Lives outside SQLite so subscribers can attach without holding a
/// database connection. Publish happens after commit, so subscribers only
/// ever see durable events.
///
/// The bus is cheaply cloneable: clones share the same subscriber set.
/// The daemon hands one bus to every [`crate::store::Store`] opened on
/// the project database (main connection plus the secondary connections
/// workers open per task), so an event appended through *any* of them is
/// observed by the same live subscribers — this is what lets the IPC
/// event bridge see events written off the request thread (#504).
#[derive(Debug, Default, Clone)]
pub struct EventBus {
    senders: std::sync::Arc<Mutex<Vec<Sender<Event>>>>,
}

impl EventBus {
    /// Registers a subscriber and returns its receiver.
    ///
    /// The channel is unbounded: publishing never blocks the writer, and a
    /// slow subscriber buffers in memory. Disconnected subscribers are
    /// dropped lazily on the next publish.
    #[must_use]
    pub fn subscribe(&self) -> Receiver<Event> {
        let (tx, rx) = mpsc::channel();
        self.senders
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .push(tx);
        rx
    }

    fn publish(&self, event: &Event) {
        let mut senders = self
            .senders
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        senders.retain(|tx| tx.send(event.clone()).is_ok());
    }
}

/// Typed access to the event log for one [`Database`].
pub struct EventLog<'a> {
    db: &'a Database,
    bus: &'a EventBus,
}

impl<'a> EventLog<'a> {
    pub(crate) fn new(db: &'a Database, bus: &'a EventBus) -> Self {
        Self { db, bus }
    }

    /// Appends an event in its own write transaction and notifies
    /// subscribers after commit.
    ///
    /// # Errors
    ///
    /// Returns [`Error::Sqlite`] when the transaction or insert fails.
    pub fn append(
        &self,
        kind: impl Into<String>,
        payload: serde_json::Value,
    ) -> Result<Event, Error> {
        let tx = self.db.immediate_transaction()?;
        let event = append_in_tx(&tx, kind, payload)?;
        tx.commit()?;
        self.bus.publish(&event);
        Ok(event)
    }

    /// Returns committed events with `seq > after_seq`, oldest first,
    /// capped at `limit` entries. Pass `after_seq = 0` (or
    /// [`EventLog::latest_seq`] at subscribe time) to resume.
    ///
    /// # Errors
    ///
    /// Returns [`Error::Sqlite`] when the query fails.
    pub fn after(&self, after_seq: i64, limit: usize) -> Result<Vec<Event>, Error> {
        let limit = i64::try_from(limit).unwrap_or(i64::MAX);
        let mut stmt = self.db.conn().prepare(
            "SELECT seq, type, payload, created_at FROM events
             WHERE seq > ?1 ORDER BY seq LIMIT ?2",
        )?;
        let rows = stmt
            .query_map(rusqlite::params![after_seq, limit], row_to_event)?
            .collect::<Result<Vec<_>, _>>()?;
        Ok(rows)
    }

    /// Returns the highest committed `seq`, or `0` when the log is empty.
    ///
    /// # Errors
    ///
    /// Returns [`Error::Sqlite`] when the query fails.
    pub fn latest_seq(&self) -> Result<i64, Error> {
        self.db
            .conn()
            .query_row("SELECT COALESCE(MAX(seq), 0) FROM events", [], |row| {
                row.get(0)
            })
            .map_err(Error::from)
    }

    /// Deletes events with `seq < before_seq` and returns the number
    /// removed. This is the retention hook (issue #18 scope: 保存期限の
    /// 枠組み); callers decide the cutoff, e.g. from `meta` settings.
    ///
    /// # Errors
    ///
    /// Returns [`Error::Sqlite`] when the delete fails.
    pub fn prune_before(&self, before_seq: i64) -> Result<usize, Error> {
        let tx = self.db.immediate_transaction()?;
        let removed = tx.execute("DELETE FROM events WHERE seq < ?1", [before_seq])?;
        tx.commit()?;
        Ok(removed)
    }

    /// Subscribes to live events after the current commit point. Combine
    /// with [`EventLog::after`] for the subscribe-after-seq pattern.
    #[must_use]
    pub fn subscribe(&self) -> Receiver<Event> {
        self.bus.subscribe()
    }
}

/// Appends an event row inside an existing write transaction without
/// notifying subscribers. Used when the event must commit atomically with
/// the state change it describes; the caller publishes via the bus after
/// commit. Returns the assigned event for later notification.
///
/// # Errors
///
/// Returns [`Error::Sqlite`] when the insert fails.
pub(crate) fn append_in_tx(
    tx: &Transaction<'_>,
    kind: impl Into<String>,
    payload: serde_json::Value,
) -> Result<Event, Error> {
    let kind = kind.into();
    let payload_text = serde_json::to_string(&payload)
        .map_err(|err| Error::Sqlite(rusqlite::Error::ToSqlConversionFailure(Box::new(err))))?;
    let created_at = now_unix_millis();
    tx.execute(
        "INSERT INTO events (type, payload, created_at) VALUES (?1, ?2, ?3)",
        rusqlite::params![kind, payload_text, created_at],
    )?;
    Ok(Event {
        seq: tx.last_insert_rowid(),
        kind,
        payload,
        created_at,
    })
}

fn row_to_event(row: &Row<'_>) -> rusqlite::Result<Event> {
    let payload_text: String = row.get(2)?;
    let payload: serde_json::Value =
        serde_json::from_str(&payload_text).unwrap_or(serde_json::Value::Null);
    Ok(Event {
        seq: row.get(0)?,
        kind: row.get(1)?,
        payload,
        created_at: row.get(3)?,
    })
}
