//! The list of this device's sessions, and the folders the user has been
//! asked about, in one SQLite file. What a session said is in its own
//! journal.

use std::path::Path;
use std::sync::Mutex;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use pi_session_protocol::{SessionInfo, Status, Workspace};
use rusqlite::{Connection, OptionalExtension, Row, params};
use serde_json::json;

const SCHEMA_VERSION: i64 = 1;
const SCHEMA: &str = "
CREATE TABLE sessions (
    id TEXT PRIMARY KEY,
    -- The client's key for the request that made it.
    key TEXT NOT NULL UNIQUE,
    folder TEXT NOT NULL,
    created_ms INTEGER NOT NULL,
    updated_ms INTEGER NOT NULL,
    status TEXT NOT NULL,
    needs_input INTEGER NOT NULL,
    -- Set before its files go, so that a host that dies halfway finishes.
    deleting INTEGER NOT NULL
) WITHOUT ROWID;
CREATE TABLE folders (path TEXT PRIMARY KEY, trusted INTEGER NOT NULL) WITHOUT ROWID;
";

#[derive(Debug, thiserror::Error)]
pub enum IndexError {
    #[error("the session list was written by a newer version of pi-host")]
    TooNew,
    #[error("session list: {0}")]
    Sqlite(#[from] rusqlite::Error),
}

type Result<T> = std::result::Result<T, IndexError>;

pub struct Index(Mutex<Connection>);

impl Index {
    pub fn open(path: &Path) -> Result<Self> {
        let mut db = Connection::open(path)?;
        db.busy_timeout(Duration::from_secs(5))?;
        db.pragma_update(None, "journal_mode", "WAL")?;
        db.pragma_update(None, "synchronous", "NORMAL")?;
        let version: i64 = db.query_row("PRAGMA user_version", [], |r| r.get(0))?;
        if version > SCHEMA_VERSION {
            return Err(IndexError::TooNew);
        }
        if version == 0 {
            let tx = db.transaction()?;
            tx.execute_batch(SCHEMA)?;
            tx.pragma_update(None, "user_version", SCHEMA_VERSION)?;
            tx.commit()?;
        }
        Ok(Self(Mutex::new(db)))
    }

    fn db(&self) -> std::sync::MutexGuard<'_, Connection> {
        self.0.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// The most recently changed first.
    pub fn sessions(&self) -> Result<Vec<SessionInfo>> {
        let db = self.db();
        let mut q = db.prepare_cached(&format!(
            "{SELECT} WHERE deleting = 0 ORDER BY updated_ms DESC, id"
        ))?;
        let rows = q.query_map([], info)?;
        Ok(rows.collect::<rusqlite::Result<_>>()?)
    }

    pub fn session(&self, id: &str) -> Result<Option<SessionInfo>> {
        self.find("id = ?1", id)
    }

    /// The session that an earlier request with this key made.
    pub fn session_by_key(&self, key: &str) -> Result<Option<SessionInfo>> {
        self.find("key = ?1", key)
    }

    fn find(&self, which: &str, value: &str) -> Result<Option<SessionInfo>> {
        Ok(self
            .db()
            .query_row(
                &format!("{SELECT} WHERE deleting = 0 AND {which}"),
                [value],
                info,
            )
            .optional()?)
    }

    pub fn add(&self, key: &str, folder: &str) -> Result<SessionInfo> {
        let now = now_ms();
        Ok(self.db().query_row(
            "INSERT INTO sessions
             VALUES (lower(hex(randomblob(8))), ?1, ?2, ?3, ?3, 'stopped', 0, 0)
             RETURNING id, folder, created_ms, updated_ms, status, needs_input",
            params![key, folder, now],
            info,
        )?)
    }

    /// Saves a session's state. It counts as an update when Pi starts or
    /// ends work, or asks something; not when an idle Pi is stopped.
    pub fn set_state(&self, id: &str, status: Status, needs_input: bool) -> Result<()> {
        self.db()
            .prepare_cached(
                "UPDATE sessions SET
                   updated_ms = CASE
                     WHEN (status = 'working') != (?2 = 'working') OR needs_input != ?3
                     THEN max(updated_ms, ?4) ELSE updated_ms END,
                   status = ?2, needs_input = ?3
                 WHERE id = ?1",
            )?
            .execute(params![id, json!(status).as_str(), needs_input, now_ms()])?;
        Ok(())
    }

    /// The first step of deleting a session.
    pub fn start_deleting(&self, id: &str) -> Result<()> {
        self.db()
            .execute("UPDATE sessions SET deleting = 1 WHERE id = ?1", [id])?;
        Ok(())
    }

    /// The last step, once the session's files are gone.
    pub fn remove(&self, id: &str) -> Result<()> {
        self.db()
            .execute("DELETE FROM sessions WHERE id = ?1", [id])?;
        Ok(())
    }

    /// Sessions that a host started to delete and did not finish.
    pub fn half_deleted(&self) -> Result<Vec<String>> {
        let db = self.db();
        let mut q = db.prepare("SELECT id FROM sessions WHERE deleting = 1")?;
        let rows = q.query_map([], |r| r.get(0))?;
        Ok(rows.collect::<rusqlite::Result<_>>()?)
    }

    /// The user's answer for this folder, if they gave one in the app.
    pub fn trust(&self, folder: &str) -> Result<Option<bool>> {
        Ok(self
            .db()
            .query_row(
                "SELECT trusted FROM folders WHERE path = ?1",
                [folder],
                |r| r.get(0),
            )
            .optional()?)
    }

    pub fn set_trust(&self, folder: &str, trusted: bool) -> Result<()> {
        self.db().execute(
            "INSERT OR REPLACE INTO folders VALUES (?1, ?2)",
            params![folder, trusted],
        )?;
        Ok(())
    }
}

const SELECT: &str = "SELECT id, folder, created_ms, updated_ms, status, needs_input FROM sessions";

fn info(r: &Row) -> rusqlite::Result<SessionInfo> {
    let bad = |i: usize| {
        move |e: Box<dyn std::error::Error + Send + Sync>| {
            rusqlite::Error::FromSqlConversionFailure(i, rusqlite::types::Type::Text, e)
        }
    };
    Ok(SessionInfo {
        id: r
            .get::<_, String>(0)?
            .try_into()
            .map_err(|e| bad(0)(Box::new(e)))?,
        workspace: Workspace {
            folder: r
                .get::<_, String>(1)?
                .try_into()
                .map_err(|e| bad(1)(Box::new(e)))?,
        },
        created_at: r.get(2)?,
        updated_at: r.get(3)?,
        status: serde_json::from_value(json!(r.get::<_, String>(4)?))
            .map_err(|e| bad(4)(Box::new(e)))?,
        needs_input: r.get(5)?,
    })
}

fn now_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| d.as_millis() as u64)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_session_moves_up_only_when_something_happened() {
        let i = Index::open(Path::new(":memory:")).unwrap();
        let a = i.add("k-a", "/a").unwrap().id;
        let b = i.add("k-b", "/b").unwrap().id;
        // As if both were made an hour ago, b last.
        let age = |id: &str, ms: u64| {
            i.db()
                .execute(
                    "UPDATE sessions SET updated_ms = ?2 WHERE id = ?1",
                    params![id, now_ms() - ms],
                )
                .unwrap()
        };
        age(&a, 3_600_000);
        age(&b, 3_500_000);
        let order = || -> Vec<String> {
            let all = i.sessions().unwrap();
            all.iter().map(|s| s.id.to_string()).collect()
        };
        for quiet in [Status::Starting, Status::Idle, Status::Stopped] {
            i.set_state(&a, quiet, false).unwrap();
            assert_eq!(order(), [b.to_string(), a.to_string()], "{quiet:?}");
        }
        i.set_state(&a, Status::Working, false).unwrap();
        assert_eq!(order(), [a.to_string(), b.to_string()]);
        age(&a, 3_600_000);
        i.set_state(&a, Status::Working, true).unwrap();
        assert_eq!(order(), [a.to_string(), b.to_string()]);
        let now = i.session(&a).unwrap().unwrap();
        assert!(now.needs_input && now.status == Status::Working);
    }
}
