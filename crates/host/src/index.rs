//! The list of this device's sessions and folders, in one SQLite file. What a
//! session said is in its own journal.

use std::collections::HashSet;
use std::path::Path;
use std::sync::{Condvar, Mutex};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use pi_platform::files::make_private;
use pi_session_protocol::{Folder, ForkedFrom, Position, SessionInfo, Status, Workspace};
use rusqlite::{Connection, OptionalExtension, Row, params};
use serde_json::json;

/// Each brings the file from the version before to the next one.
const STEPS: [&str; 5] = [
    "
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
",
    "
ALTER TABLE sessions ADD COLUMN archived INTEGER NOT NULL DEFAULT 0;
-- Where a title can come from: the user, an extension, the first prompt.
ALTER TABLE sessions ADD COLUMN user_name TEXT;
ALTER TABLE sessions ADD COLUMN pi_name TEXT;
ALTER TABLE sessions ADD COLUMN first_prompt TEXT;
-- The name that Pi must still be told, and the last one it was told.
ALTER TABLE sessions ADD COLUMN untold_name TEXT;
ALTER TABLE sessions ADD COLUMN told_name TEXT;
ALTER TABLE folders RENAME TO old_folders;
CREATE TABLE folders (
    path TEXT PRIMARY KEY,
    -- The answer to the trust question; NULL if it was not asked.
    trusted INTEGER
) WITHOUT ROWID;
INSERT INTO folders SELECT path, trusted FROM old_folders;
DROP TABLE old_folders;
INSERT OR IGNORE INTO folders SELECT folder, NULL FROM sessions;
",
    "ALTER TABLE sessions ADD COLUMN provider TEXT;",
    "
-- What was checked out when the session started; NULL if that is not known.
ALTER TABLE sessions ADD COLUMN start_commit TEXT;
-- Whether there were changes then that were not committed; NULL if that is
-- not known.
ALTER TABLE sessions ADD COLUMN start_changes INTEGER;
",
    "
-- The session that this one is a fork of, and the last message it copied.
ALTER TABLE sessions ADD COLUMN forked_from TEXT;
ALTER TABLE sessions ADD COLUMN forked_epoch INTEGER;
ALTER TABLE sessions ADD COLUMN forked_seq INTEGER;
",
];

/// Titles are for a sidebar.
const TITLE_CHARS: usize = 80;

#[derive(Debug, thiserror::Error)]
pub enum IndexError {
    #[error("the session list was written by a newer version of pi-host")]
    TooNew,
    #[error("the session list could not be copied before its format changes: {0}")]
    Copy(std::io::Error),
    #[error("session list: {0}")]
    Sqlite(#[from] rusqlite::Error),
}

type Result<T> = std::result::Result<T, IndexError>;

pub struct Index {
    db: Mutex<Connection>,
    /// The sessions whose last turn failed. Not worth keeping for longer than
    /// the host runs.
    failed: Mutex<HashSet<String>>,
    /// Counts the changes that a sidebar must know of.
    changes: Mutex<u64>,
    changed: Condvar,
    had_no_titles: bool,
}

/// Copies the list as it was before this version changes its format. It has
/// what a session's own files do not say, such as its name. Only the last copy
/// is kept.
fn keep_copy(db: &Connection, path: &Path) -> Result<()> {
    let copy = path.with_extension("db.before-update");
    let new = path.with_extension("db.copying");
    // SQLite does not write over a file.
    if let Err(e) = std::fs::remove_file(&new)
        && e.kind() != std::io::ErrorKind::NotFound
    {
        return Err(IndexError::Copy(e));
    }
    db.execute("VACUUM INTO ?1", [new.to_string_lossy()])?;
    make_private(&new)
        .and_then(|()| std::fs::rename(&new, &copy))
        .map_err(IndexError::Copy)
}

impl Index {
    pub fn open(path: &Path) -> Result<Self> {
        let mut db = Connection::open(path)?;
        db.busy_timeout(Duration::from_secs(5))?;
        db.pragma_update(None, "journal_mode", "WAL")?;
        db.pragma_update(None, "synchronous", "NORMAL")?;
        let version: usize = db.query_row("PRAGMA user_version", [], |r| r.get(0))?;
        let Some(steps) = STEPS.get(version..) else {
            return Err(IndexError::TooNew);
        };
        if version > 0 && !steps.is_empty() {
            keep_copy(&db, path)?;
        }
        let tx = db.transaction()?;
        for step in steps {
            tx.execute_batch(step)?;
        }
        tx.pragma_update(None, "user_version", STEPS.len())?;
        tx.commit()?;
        Ok(Self {
            db: Mutex::new(db),
            failed: Mutex::default(),
            changes: Mutex::new(0),
            changed: Condvar::new(),
            had_no_titles: version == 1,
        })
    }

    /// The file was from before sessions had titles.
    pub fn had_no_titles(&self) -> bool {
        self.had_no_titles
    }

    /// Runs one statement. Returns whether it changed a row.
    fn execute(&self, sql: &str, params: impl rusqlite::Params) -> Result<bool> {
        let changed = self.db().prepare_cached(sql)?.execute(params)? > 0;
        if changed {
            self.touch();
        }
        Ok(changed)
    }

    /// Wakes everybody in `wait_for_change`.
    fn touch(&self) {
        *self.changes.lock().unwrap_or_else(|e| e.into_inner()) += 1;
        self.changed.notify_all();
    }

    /// Waits for a change after the `seen`th, at most this long. Returns the
    /// number of the latest change.
    pub fn wait_for_change(&self, seen: u64, time: Duration) -> u64 {
        let changes = self.changes.lock().unwrap_or_else(|e| e.into_inner());
        let (changes, _) = self
            .changed
            .wait_timeout_while(changes, time, |now| *now == seen)
            .unwrap_or_else(|e| e.into_inner());
        *changes
    }

    fn db(&self) -> std::sync::MutexGuard<'_, Connection> {
        self.db.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// The most recently changed first.
    pub fn sessions(&self) -> Result<Vec<SessionInfo>> {
        let db = self.db();
        let mut q = db.prepare_cached(&format!(
            "{SELECT} WHERE deleting = 0 ORDER BY updated_ms DESC, id"
        ))?;
        let rows = q.query_map([], info)?;
        let rows = rows.map(|row| row.map(|info| self.with_last_turn(info)));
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
            .optional()?
            .map(|info| self.with_last_turn(info)))
    }

    /// Adds a session, and its folder if it is not listed.
    pub fn add(&self, key: &str, folder: &str) -> Result<SessionInfo> {
        self.insert(key, folder, false)
    }

    /// Adds one that is not there for anybody before [`Self::set_fork`]. If
    /// that does not happen, it is one of the half deleted.
    pub fn add_fork(&self, key: &str, folder: &str) -> Result<String> {
        let made = self.insert(key, folder, true)?;
        Ok(made.id.to_string())
    }

    fn insert(&self, key: &str, folder: &str, hidden: bool) -> Result<SessionInfo> {
        let mut db = self.db();
        let tx = db.transaction()?;
        tx.execute(ADD_FOLDER, [folder])?;
        // It can still belong to one that is not completely gone.
        tx.execute(
            "UPDATE sessions SET key = 'gone ' || id WHERE key = ?1 AND deleting = 1",
            [key],
        )?;
        let id: String = tx.query_row(
            "INSERT INTO sessions
               (id, key, folder, created_ms, updated_ms, status, needs_input, deleting)
             VALUES (lower(hex(randomblob(8))), ?1, ?2, ?3, ?3, 'stopped', 0, ?4)
             RETURNING id",
            params![key, folder, next_ms(&tx)?, hidden],
            |r| r.get(0),
        )?;
        let made = tx.query_row(&format!("{SELECT} WHERE id = ?1"), [id], info)?;
        tx.commit()?;
        drop(db);
        self.touch();
        Ok(made)
    }

    /// Notes what the new session is a fork of. It is complete then, and is
    /// there for everybody.
    pub fn set_fork(&self, id: &str, from: &SessionInfo, at: &Position) -> Result<()> {
        let name = from.title.as_deref().unwrap_or("a session");
        self.execute(
            "UPDATE sessions SET forked_from = ?2, forked_epoch = ?3, forked_seq = ?4,
               provider = ?5, user_name = ?6, untold_name = ?6, deleting = 0
             WHERE id = ?1",
            params![
                id,
                from.id.as_str(),
                at.epoch,
                at.seq,
                from.provider,
                title(&format!("Fork of {name}"))
            ],
        )?;
        Ok(())
    }

    /// Notes how a session's last turn ended. Nobody is told before its status
    /// changes, which follows.
    pub fn turn_ended(&self, id: &str, failed: bool) {
        let mut all = self.failed.lock().unwrap_or_else(|e| e.into_inner());
        if failed {
            all.insert(id.to_owned());
        } else {
            all.remove(id);
        }
    }

    fn with_last_turn(&self, info: SessionInfo) -> SessionInfo {
        let failed = self.failed.lock().unwrap_or_else(|e| e.into_inner());
        SessionInfo {
            last_turn_failed: failed.contains(&*info.id),
            ..info
        }
    }

    /// Saves a session's state. It counts as an update when Pi starts or
    /// ends work, or asks something; not when an idle Pi is stopped.
    pub fn set_state(&self, id: &str, status: Status, needs_input: bool) -> Result<()> {
        let db = self.db();
        // Under one lock, so that no other session gets the same time.
        let now = next_ms(&db)?;
        let changed = db
            .prepare_cached(
                "UPDATE sessions SET
                   updated_ms = CASE
                     WHEN (status = 'working') != (?2 = 'working') OR needs_input != ?3
                     THEN max(updated_ms, ?4) ELSE updated_ms END,
                   status = ?2, needs_input = ?3
                 WHERE id = ?1 AND (status != ?2 OR needs_input != ?3)",
            )?
            .execute(params![id, json!(status).as_str(), needs_input, now])?;
        drop(db);
        if changed > 0 {
            self.touch();
        }
        Ok(())
    }

    /// Pi began to work on a prompt. The first one names the session.
    pub fn prompted(&self, id: &str, text: &str) -> Result<()> {
        if let Some(title) = title(text) {
            self.execute(
                "UPDATE sessions SET first_prompt = ?2 WHERE id = ?1 AND first_prompt IS NULL",
                params![id, title],
            )?;
        }
        Ok(())
    }

    /// The session has this name in Pi now. Unless it is the one that Pi was
    /// told, an extension chose it.
    pub fn named_in_pi(&self, id: &str, name: &str) -> Result<()> {
        self.execute(
            "UPDATE sessions SET pi_name = ?2, told_name = NULL
             WHERE id = ?1 AND told_name IS NOT ?3 AND pi_name IS NOT ?2",
            params![id, title(name), name],
        )?;
        Ok(())
    }

    /// The user names the session. Without a name, it goes back to the
    /// automatic title.
    pub fn rename(&self, id: &str, name: &str) -> Result<()> {
        self.execute(
            "UPDATE sessions SET user_name = ?2,
               -- Pi has no way to remove a name.
               untold_name = coalesce(?2, pi_name, first_prompt)
             WHERE id = ?1",
            params![id, title(name)],
        )?;
        Ok(())
    }

    pub fn set_provider(&self, id: &str, provider: &str) -> Result<()> {
        self.execute(
            "UPDATE sessions SET provider = ?2 WHERE id = ?1 AND provider IS NOT ?2",
            [id, provider],
        )?;
        Ok(())
    }

    /// Notes what was checked out in the folder when the session started, and
    /// whether there were changes that were not committed.
    pub fn set_start(&self, id: &str, commit: &str, had_changes: Option<bool>) -> Result<()> {
        self.db().execute(
            "UPDATE sessions SET start_commit = ?2, start_changes = ?3 WHERE id = ?1",
            params![id, commit, had_changes],
        )?;
        Ok(())
    }

    /// What was noted by the one above.
    pub fn start_of(&self, id: &str) -> Result<(Option<String>, Option<bool>)> {
        let start = "SELECT start_commit, start_changes FROM sessions WHERE id = ?1";
        let start = self
            .db()
            .query_row(start, [id], |r| Ok((r.get(0)?, r.get(1)?)));
        Ok(start.optional()?.unwrap_or_default())
    }

    /// The name that Pi must be told, once: the caller tells it.
    pub fn take_untold_name(&self, id: &str) -> Result<Option<String>> {
        let mut db = self.db();
        let tx = db.transaction()?;
        let name: Option<String> = tx
            .query_row(
                "SELECT untold_name FROM sessions WHERE id = ?1",
                [id],
                |r| r.get(0),
            )
            .optional()?
            .flatten();
        if name.is_some() {
            tx.execute(
                "UPDATE sessions SET told_name = untold_name, untold_name = NULL WHERE id = ?1",
                [id],
            )?;
        }
        tx.commit()?;
        Ok(name)
    }

    pub fn set_archived(&self, id: &str, archived: bool) -> Result<()> {
        let mut db = self.db();
        let tx = db.transaction()?;
        tx.execute(
            "UPDATE sessions SET archived = ?2 WHERE id = ?1",
            params![id, archived],
        )?;
        if !archived {
            tx.execute(
                "INSERT OR IGNORE INTO folders SELECT folder, NULL FROM sessions WHERE id = ?1",
                [id],
            )?;
        }
        tx.commit()?;
        drop(db);
        self.touch();
        Ok(())
    }

    /// The first step of deleting a session.
    pub fn start_deleting(&self, id: &str) -> Result<()> {
        self.execute("UPDATE sessions SET deleting = 1 WHERE id = ?1", [id])?;
        Ok(())
    }

    /// The last step, once the session's files are gone.
    pub fn remove(&self, id: &str) -> Result<()> {
        self.execute("DELETE FROM sessions WHERE id = ?1", [id])?;
        Ok(())
    }

    /// Sessions that a host started to delete and did not finish.
    pub fn half_deleted(&self) -> Result<Vec<String>> {
        let db = self.db();
        let mut q = db.prepare("SELECT id FROM sessions WHERE deleting = 1")?;
        let rows = q.query_map([], |r| r.get(0))?;
        Ok(rows.collect::<rusqlite::Result<_>>()?)
    }

    /// By path. Does not say which are missing.
    pub fn folders(&self) -> Result<Vec<Folder>> {
        let db = self.db();
        let mut q = db.prepare_cached("SELECT path, trusted FROM folders ORDER BY path")?;
        let rows = q.query_map([], folder)?;
        Ok(rows.collect::<rusqlite::Result<_>>()?)
    }

    pub fn folder(&self, path: &str) -> Result<Option<Folder>> {
        Ok(self
            .db()
            .query_row(
                "SELECT path, trusted FROM folders WHERE path = ?1",
                [path],
                folder,
            )
            .optional()?)
    }

    pub fn add_folder(&self, path: &str) -> Result<()> {
        self.execute(ADD_FOLDER, [path])?;
        Ok(())
    }

    /// Takes the folder off the list, forgets the user's answer about it,
    /// and archives its sessions. Returns those that were not archived.
    pub fn remove_folder(&self, path: &str) -> Result<Vec<String>> {
        let mut db = self.db();
        let tx = db.transaction()?;
        let archived = tx
            .prepare(
                "UPDATE sessions SET archived = 1 WHERE folder = ?1 AND archived = 0 RETURNING id",
            )?
            .query_map([path], |r| r.get(0))?
            .collect::<rusqlite::Result<_>>()?;
        tx.execute("DELETE FROM folders WHERE path = ?1", [path])?;
        tx.commit()?;
        drop(db);
        self.touch();
        Ok(archived)
    }

    /// The user's answer for this folder, if they gave one in the app.
    pub fn trust(&self, folder: &str) -> Result<Option<bool>> {
        Ok(self.folder(folder)?.and_then(|f| f.trust))
    }

    pub fn set_trust(&self, folder: &str, trusted: bool) -> Result<()> {
        self.execute(
            "INSERT OR REPLACE INTO folders VALUES (?1, ?2)",
            params![folder, trusted],
        )?;
        Ok(())
    }
}

/// The first line that says something, shortened.
fn title(text: &str) -> Option<String> {
    let line = text.lines().map(str::trim).find(|l| !l.is_empty())?;
    let mut chars = line.chars();
    let mut title: String = chars.by_ref().take(TITLE_CHARS).collect();
    if chars.next().is_some() {
        title.pop();
        title.truncate(title.trim_end().len());
        title.push('…');
    }
    Some(title)
}

const ADD_FOLDER: &str = "INSERT OR IGNORE INTO folders VALUES (?1, NULL)";

fn folder(r: &Row) -> rusqlite::Result<Folder> {
    Ok(Folder {
        path: r.get::<_, String>(0)?.try_into().map_err(|e| bad(0, e))?,
        missing: false,
        trust: r.get(1)?,
    })
}

fn bad(column: usize, e: impl std::error::Error + Send + Sync + 'static) -> rusqlite::Error {
    rusqlite::Error::FromSqlConversionFailure(column, rusqlite::types::Type::Text, Box::new(e))
}

const SELECT: &str = "SELECT id, folder, created_ms, updated_ms, status, needs_input, archived,
    coalesce(user_name, pi_name, first_prompt), provider,
    forked_from, forked_epoch, forked_seq FROM sessions";

fn info(r: &Row) -> rusqlite::Result<SessionInfo> {
    Ok(SessionInfo {
        id: r.get::<_, String>(0)?.try_into().map_err(|e| bad(0, e))?,
        workspace: Workspace {
            folder: r.get::<_, String>(1)?.try_into().map_err(|e| bad(1, e))?,
        },
        created_at: r.get(2)?,
        updated_at: r.get(3)?,
        status: serde_json::from_value(json!(r.get::<_, String>(4)?)).map_err(|e| bad(4, e))?,
        needs_input: r.get(5)?,
        archived: r.get(6)?,
        title: r.get(7)?,
        provider: r.get(8)?,
        forked_from: match r.get(9)? {
            Some(session) => Some(ForkedFrom {
                session,
                at: Position {
                    epoch: r.get(10)?,
                    seq: r.get(11)?,
                },
            }),
            None => None,
        },
        last_turn_failed: false,
    })
}

/// The time for a session that changes now. Later than that of one that changed
/// in the same millisecond, since the list is in this order.
fn next_ms(db: &Connection) -> rusqlite::Result<u64> {
    let now = now_ms();
    // Only those: a time from when the clock was wrong stays out of it.
    let last = "SELECT max(updated_ms) FROM sessions WHERE updated_ms BETWEEN ?1 AND ?1 + 1000";
    let last: Option<u64> = db.query_row(last, [now], |r| r.get(0))?;
    Ok(last.map_or(now, |last| last + 1))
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
    fn who_names_a_session() {
        let i = Index::open(Path::new(":memory:")).unwrap();
        let id = i.add("k", "/a").unwrap().id.to_string();
        let title = || i.session(&id).unwrap().unwrap().title;
        assert_eq!(title(), None);
        i.prompted(&id, "\n  Fix the bug  \nin add.js").unwrap();
        i.prompted(&id, "Something else").unwrap();
        assert_eq!(title().as_deref(), Some("Fix the bug"));
        i.named_in_pi(&id, "bugfix").unwrap();
        assert_eq!(title().as_deref(), Some("bugfix"));

        i.rename(&id, "My bug").unwrap();
        assert_eq!(title().as_deref(), Some("My bug"));
        assert_eq!(i.take_untold_name(&id).unwrap().as_deref(), Some("My bug"));
        assert_eq!(i.take_untold_name(&id).unwrap(), None, "told once");
        // Pi repeats what it was told. That is not an extension's choice.
        i.named_in_pi(&id, "My bug").unwrap();
        i.rename(&id, " ").unwrap();
        assert_eq!(title().as_deref(), Some("bugfix"));
        assert_eq!(i.take_untold_name(&id).unwrap().as_deref(), Some("bugfix"));
        // An extension's name waits behind the user's.
        i.rename(&id, "Mine").unwrap();
        i.named_in_pi(&id, "theirs").unwrap();
        assert_eq!(title().as_deref(), Some("Mine"));

        let long = "ä".repeat(TITLE_CHARS + 1);
        i.rename(&id, &long).unwrap();
        assert_eq!(title().unwrap().chars().count(), TITLE_CHARS);
    }

    #[test]
    fn folders_come_and_go_with_their_sessions() {
        let i = Index::open(Path::new(":memory:")).unwrap();
        let a = i.add("k-a", "/a").unwrap().id;
        let b = i.add("k-b", "/b").unwrap().id;
        i.set_trust("/a", true).unwrap();
        let paths = || -> Vec<String> {
            let all = i.folders().unwrap();
            all.iter().map(|f| f.path.to_string()).collect()
        };
        assert_eq!(paths(), ["/a", "/b"]);
        let seen = i.wait_for_change(0, Duration::ZERO);
        assert_eq!(i.remove_folder("/a").unwrap(), [a.to_string()]);
        assert!(i.wait_for_change(seen, Duration::ZERO) > seen);
        assert_eq!(paths(), ["/b"]);
        let archived = |id: &str| i.session(id).unwrap().unwrap().archived;
        assert!(archived(&a) && !archived(&b));
        i.set_archived(&a, false).unwrap();
        assert_eq!(paths(), ["/a", "/b"]);
        assert!(!archived(&a));
        assert_eq!(i.trust("/a").unwrap(), None, "the answer is forgotten");
    }

    #[test]
    fn a_list_of_the_first_version_is_kept() {
        let dir = std::env::temp_dir().join(format!("pi-index-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let file = dir.join("host.db");
        let _ = std::fs::remove_file(&file);
        let db = Connection::open(&file).unwrap();
        db.execute_batch(STEPS[0]).unwrap();
        db.execute_batch(
            "INSERT INTO sessions VALUES ('s1', 'k1', '/a', 5, 6, 'idle', 0, 0);
             INSERT INTO sessions VALUES ('s2', 'k2', '/b', 5, 7, 'idle', 0, 0);
             INSERT INTO folders VALUES ('/a', 0);
             PRAGMA user_version = 1;",
        )
        .unwrap();
        drop(db);
        let i = Index::open(&file).unwrap();
        let ids: Vec<_> = i
            .sessions()
            .unwrap()
            .iter()
            .map(|s| s.id.to_string())
            .collect();
        assert_eq!(ids, ["s2", "s1"]);
        assert_eq!(i.trust("/a").unwrap(), Some(false));
        assert_eq!(i.trust("/b").unwrap(), None);
        assert_eq!(i.folders().unwrap().len(), 2);
        drop(i);
        // The list as it was, which the next start leaves alone.
        Index::open(&file).unwrap();
        let copy = dir.join("host.db.before-update");
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let mode = copy.metadata().unwrap().permissions().mode();
            assert_eq!(mode & 0o777, 0o600);
        }
        let copy = Connection::open(copy).unwrap();
        let about = "SELECT count(*), (SELECT user_version FROM pragma_user_version) FROM sessions";
        let about = copy.query_row(about, [], |r| Ok((r.get(0)?, r.get(1)?)));
        assert_eq!(about.unwrap(), (2, 1));
        drop(copy);
        std::fs::remove_dir_all(dir).unwrap();
    }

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

    #[test]
    fn the_last_one_changed_is_first_also_within_a_millisecond() {
        let i = Index::open(Path::new(":memory:")).unwrap();
        let add = |n| i.add(&format!("k-{n}"), "/a").unwrap().id.to_string();
        let mut made: Vec<String> = (0..200).map(add).collect();
        made.reverse();
        let all = i.sessions().unwrap();
        assert!(all.iter().map(|s| s.id.to_string()).eq(made.clone()));
        for id in &made {
            i.set_state(id, Status::Working, false).unwrap();
        }
        made.reverse();
        let all = i.sessions().unwrap();
        assert!(all.iter().map(|s| s.id.to_string()).eq(made));
    }
}
