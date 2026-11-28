//! SQLite-backed [`SessionStore`] over the schema-v3 `sessions` table
//! (issue #23).
//!
//! The `sessions` row carries a queryable projection (kind, contest,
//! division, status, practice flag, workspace root) plus `detail`: a
//! versioned JSON payload of the full [`ContestSession`] aggregate —
//! the same `detail` precedent [`ac_services::jobs`] uses for
//! [`JobRecord`](ac_services::jobs::JobRecord). The aggregate is
//! authoritative; the scalar columns exist so other layers can filter
//! without parsing JSON. Rows written without `detail` belong to other
//! layers and are ignored on load.
//!
//! Multi-day `AHC` sessions survive daemon restarts because every
//! registry mutation flushes through [`SessionStore::upsert`] (UC-14,
//! AC-06).

use std::path::Path;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use ac_services::data::{Database, Error as DataError};
use rusqlite::params;
use serde::{Deserialize, Serialize};

use crate::rules::{Division, RulesAvailability};
use crate::session::{CompetitionKind, ContestSession, Participation, SessionId, SessionPhase};
use crate::store::{SessionStore, StoreError};

/// Version marker for the `detail` payload; bump when the aggregate
/// shape changes incompatibly.
const DETAIL_VERSION: u32 = 1;

#[derive(Serialize, Deserialize)]
struct SessionDetail {
    v: u32,
    session: ContestSession,
}

/// [`SessionStore`] implementation persisting to the `sessions` table.
///
/// Owns a [`Database`] handle opened on the same state database as the
/// other stores (WAL permits one connection per store). Construct with
/// [`SqliteSessionStore::open`] after [`Database::migrate`], or
/// [`SqliteSessionStore::new`] around an already-migrated handle.
pub struct SqliteSessionStore {
    db: Database,
}

impl SqliteSessionStore {
    /// Wraps an open, migrated [`Database`].
    #[must_use]
    pub fn new(db: Database) -> Self {
        Self { db }
    }

    /// Opens the database at `path` and applies migrations.
    ///
    /// # Errors
    ///
    /// Returns [`DataError`] when the file cannot be opened or migrated.
    pub fn open(path: &Path) -> Result<Self, DataError> {
        let mut db = Database::open(path)?;
        db.migrate()?;
        Ok(Self { db })
    }
}

impl SessionStore for SqliteSessionStore {
    fn load_all(&self) -> Result<Vec<ContestSession>, StoreError> {
        let mut stmt = self
            .db
            .conn()
            .prepare("SELECT detail FROM sessions WHERE detail IS NOT NULL ORDER BY created_at")
            .map_err(store_err)?;
        let rows = stmt
            .query_map([], |row| row.get::<_, String>(0))
            .map_err(store_err)?
            .collect::<Result<Vec<_>, _>>()
            .map_err(store_err)?;
        let mut sessions = Vec::with_capacity(rows.len());
        for row in rows {
            let detail: SessionDetail = serde_json::from_str(&row).map_err(StoreError::new)?;
            if detail.v != DETAIL_VERSION {
                return Err(StoreError::msg(format!(
                    "unsupported session detail version {}",
                    detail.v
                )));
            }
            sessions.push(detail.session);
        }
        Ok(sessions)
    }

    fn upsert(&self, session: &ContestSession) -> Result<(), StoreError> {
        let detail = SessionDetail {
            v: DETAIL_VERSION,
            session: session.clone(),
        };
        let payload = serde_json::to_string(&detail).map_err(StoreError::new)?;
        let now = now_unix_millis();
        let created = system_time_to_ms(session.created_at);
        let tx = self.db.immediate_transaction().map_err(store_err)?;
        tx.execute(
            "INSERT INTO sessions
             (id, kind, contest, division, status, practice, workspace_root,
              created_at, updated_at, detail)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10)
             ON CONFLICT(id) DO UPDATE SET
                 kind = excluded.kind,
                 contest = excluded.contest,
                 division = excluded.division,
                 status = excluded.status,
                 practice = excluded.practice,
                 workspace_root = excluded.workspace_root,
                 updated_at = excluded.updated_at,
                 detail = excluded.detail",
            params![
                session.id.as_str(),
                kind_name(session.kind),
                session.contest.as_ref().map(|c| c.slug.as_str()),
                division_name(session),
                phase_name(session.phase),
                i64::from(session.participation != Participation::Contest),
                session.workspace_root.to_string_lossy(),
                created,
                now,
                payload,
            ],
        )
        .map_err(store_err)?;
        tx.commit().map_err(store_err)
    }

    fn delete(&self, id: &SessionId) -> Result<(), StoreError> {
        let tx = self.db.immediate_transaction().map_err(store_err)?;
        tx.execute("DELETE FROM sessions WHERE id = ?1", [id.as_str()])
            .map_err(store_err)?;
        tx.commit().map_err(store_err)
    }
}

fn store_err(err: impl std::error::Error + Send + Sync + 'static) -> StoreError {
    StoreError::new(err)
}

fn kind_name(kind: CompetitionKind) -> &'static str {
    match kind {
        CompetitionKind::Algorithm => "algorithm",
        CompetitionKind::Heuristic => "heuristic",
    }
}

fn phase_name(phase: SessionPhase) -> &'static str {
    match phase {
        SessionPhase::Created => "created",
        SessionPhase::Registered => "registered",
        SessionPhase::Prepared => "prepared",
        SessionPhase::Active => "active",
        SessionPhase::Paused => "paused",
        SessionPhase::Finished => "finished",
        SessionPhase::Abandoned => "abandoned",
    }
}

fn division_name(session: &ContestSession) -> Option<&'static str> {
    match &session.rules {
        RulesAvailability::Available(rules) => rules.division.map(|division| match division {
            Division::WithAi => "with_ai",
            Division::HumanOnly => "human_only",
        }),
        RulesAvailability::Unknown(_) => None,
    }
}

fn now_unix_millis() -> i64 {
    i64::try_from(
        SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map_or(0, |elapsed| elapsed.as_millis()),
    )
    .unwrap_or(i64::MAX)
}

fn system_time_to_ms(time: SystemTime) -> i64 {
    i64::try_from(
        time.duration_since(UNIX_EPOCH)
            .unwrap_or(Duration::ZERO)
            .as_millis(),
    )
    .unwrap_or(i64::MAX)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::session::SessionTransition;
    use std::path::PathBuf;

    fn store() -> SqliteSessionStore {
        let mut db = Database::open_in_memory().expect("open db");
        db.migrate().expect("migrate");
        SqliteSessionStore::new(db)
    }

    fn sample(id: &str) -> ContestSession {
        ContestSession::new(
            SessionId::new(id),
            CompetitionKind::Algorithm,
            PathBuf::from("/ws/abc351"),
        )
        .with_contest("abc351")
        .with_participation(Participation::Contest)
    }

    #[test]
    fn roundtrips_full_aggregate() {
        let store = store();
        let mut session = sample("s-1");
        session
            .transition(SessionTransition::Prepare, SystemTime::now())
            .expect("prepare");
        store.upsert(&session).expect("upsert");

        let loaded = store.load_all().expect("load_all");
        assert_eq!(loaded.len(), 1);
        assert_eq!(loaded[0], session);
    }

    #[test]
    fn upsert_replaces_and_delete_removes() {
        let store = store();
        let mut session = sample("s-1");
        store.upsert(&session).expect("upsert");
        session
            .transition(SessionTransition::Register, SystemTime::now())
            .expect("register");
        store.upsert(&session).expect("upsert updated");

        let loaded = store.load_all().expect("load_all");
        assert_eq!(loaded.len(), 1);
        assert_eq!(loaded[0].phase, SessionPhase::Registered);

        store.delete(&session.id).expect("delete");
        assert_eq!(store.load_all().expect("load_all").len(), 0);
    }

    #[test]
    fn foreign_rows_without_detail_are_ignored() {
        let store = store();
        store.upsert(&sample("s-1")).expect("upsert");
        store
            .db
            .conn()
            .execute(
                "INSERT INTO sessions (id, kind, status, workspace_root, created_at, updated_at)
                 VALUES ('s-foreign', 'algorithm', 'active', '/x', 0, 0)",
                [],
            )
            .expect("insert foreign row");
        let loaded = store.load_all().expect("load_all");
        assert_eq!(loaded.len(), 1);
        assert_eq!(loaded[0].id.as_str(), "s-1");
    }

    #[test]
    fn projection_columns_reflect_aggregate() {
        let store = store();
        let mut session = sample("s-1");
        session
            .transition(SessionTransition::Register, SystemTime::now())
            .expect("register");
        store.upsert(&session).expect("upsert");
        let row = store
            .db
            .conn()
            .query_row(
                "SELECT kind, contest, division, status, practice, workspace_root, detail
                 FROM sessions WHERE id = 's-1'",
                [],
                |row| {
                    Ok((
                        row.get::<_, String>(0)?,
                        row.get::<_, Option<String>>(1)?,
                        row.get::<_, Option<String>>(2)?,
                        row.get::<_, String>(3)?,
                        row.get::<_, i64>(4)?,
                        row.get::<_, String>(5)?,
                        row.get::<_, Option<String>>(6)?,
                    ))
                },
            )
            .expect("row");
        assert_eq!(row.0, "algorithm");
        assert_eq!(row.1.as_deref(), Some("abc351"));
        assert_eq!(row.2, None);
        assert_eq!(row.3, "registered");
        assert_eq!(row.4, 0, "official contest participation is not practice");
        assert_eq!(row.5, "/ws/abc351");
        assert!(row.6.is_some());
    }
}
