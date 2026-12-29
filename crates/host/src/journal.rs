//! The journal: everything a session's clients have been or will be told,
//! numbered, in one SQLite file.
//!
//! A record is written here before any client gets it. The file also holds
//! what must survive a host restart to keep the protocol's promises: the
//! journal id, the first sequence number of each epoch, the acks of recent
//! command keys, and which dialogs are open.

use std::fs::{File, OpenOptions, TryLockError};
use std::path::{Path, PathBuf};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use pi_platform::files::Private;
use rusqlite::{Connection, OptionalExtension, params};
use serde_json::{Value, json};

#[derive(Debug, thiserror::Error)]
pub enum JournalError {
    #[error("another pi-host is already using {0}")]
    InUse(PathBuf),
    #[error("{0} was written by a newer version of pi-host")]
    TooNew(PathBuf),
    #[error("cannot open the journal {path}: {source}")]
    Io {
        path: PathBuf,
        source: std::io::Error,
    },
    #[error("the session cannot be saved: {0}")]
    Broken(String),
    #[error("Pi from an earlier run (process {0}) does not stop")]
    LeftoverPi(i32),
    #[error("there is no message of the user")]
    NoMessage,
    #[error("journal: {0}")]
    Sqlite(#[from] rusqlite::Error),
}

type Result<T> = std::result::Result<T, JournalError>;

const SCHEMA_VERSION: i64 = 2;

const SCHEMA: &str = "
CREATE TABLE meta (key TEXT PRIMARY KEY, value TEXT NOT NULL) WITHOUT ROWID;
CREATE TABLE epochs (epoch INTEGER PRIMARY KEY, first_seq INTEGER NOT NULL);
CREATE TABLE records (
    seq INTEGER PRIMARY KEY,
    line TEXT NOT NULL,
    -- 1 for a streaming delta, which goes once its turn has settled.
    delta INTEGER NOT NULL
);
CREATE INDEX record_deltas ON records (seq) WHERE delta = 1;
-- Settled turns whose deltas have not been deleted yet.
CREATE TABLE settled (from_seq INTEGER NOT NULL, to_seq INTEGER NOT NULL);
CREATE TABLE acks (
    client TEXT NOT NULL,
    key TEXT NOT NULL,
    line TEXT NOT NULL,
    at_ms INTEGER NOT NULL,
    PRIMARY KEY (client, key)
) WITHOUT ROWID;
CREATE TABLE open_dialogs (id TEXT PRIMARY KEY) WITHOUT ROWID;
";

const SCHEMA_2: &str = "
-- The newest answer to each question about Pi, such as which models it has.
CREATE TABLE answers (command TEXT PRIMARY KEY, seq INTEGER NOT NULL) WITHOUT ROWID;
-- Older ones that have not been deleted yet.
CREATE TABLE outdated (seq INTEGER PRIMARY KEY);
";

pub struct Journal {
    db: Connection,
    id: String,
    last_seq: u64,
    last_epoch: u64,
    /// Where the oldest settled turn that still has its deltas ends.
    oldest_settled: Option<u64>,
    /// The first outdated answer that has not been deleted.
    oldest_outdated: Option<u64>,
    /// Held for as long as the journal is open, so it has one writer. The
    /// last field, so that it is released last.
    _lock: Lock,
}

/// What was copied from another journal.
pub struct Copied {
    /// When Pi got the message that was the end of it.
    pub sent: Option<i64>,
    /// See [`crate::launch::pi_session_id`].
    pub pi_session: Option<String>,
}

struct Lock(File);

impl Drop for Lock {
    /// Closing the file is not enough: a process that another thread is just
    /// starting has a copy of it, which would hold the lock a little longer.
    fn drop(&mut self) {
        let _ = self.0.unlock();
    }
}

impl Journal {
    /// Opens the journal at `path`, creating it (readable only by this user)
    /// if there is none.
    pub fn open(path: &Path) -> Result<Self> {
        let io = |source| JournalError::Io {
            path: path.to_owned(),
            source,
        };
        let private = |p: &Path| {
            OpenOptions::new()
                .read(true)
                .write(true)
                .create(true)
                .truncate(false)
                .private()
                .open(p)
        };
        let mut lock_path = path.as_os_str().to_owned();
        lock_path.push(".lock");
        let lock = private(Path::new(&lock_path)).map_err(io)?;
        match lock.try_lock() {
            Ok(()) => {}
            Err(TryLockError::WouldBlock) => return Err(JournalError::InUse(path.to_owned())),
            Err(TryLockError::Error(e)) => return Err(io(e)),
        }
        let lock = Lock(lock);
        // SQLite gives its -wal and -shm files the mode of the main file.
        drop(private(path).map_err(io)?);

        let mut db = Connection::open(path)?;
        db.busy_timeout(Duration::from_secs(5))?;
        db.pragma_update(None, "journal_mode", "WAL")?;
        // A power cut may lose the last records, never corrupt the file or
        // lose an epoch that a client has heard of (see `append`). The next
        // epoch then replaces what was lost (see the protocol's resume
        // rules). A crash of this process loses nothing.
        db.pragma_update(None, "synchronous", "NORMAL")?;
        // On macOS, a plain fsync leaves data in the drive's cache.
        db.pragma_update(None, "fullfsync", true)?;
        db.pragma_update(None, "checkpoint_fullfsync", true)?;

        let version: i64 = db.query_row("PRAGMA user_version", [], |r| r.get(0))?;
        if version > SCHEMA_VERSION {
            return Err(JournalError::TooNew(path.to_owned()));
        }
        if version < SCHEMA_VERSION {
            let tx = db.transaction()?;
            if version == 0 {
                tx.execute_batch(SCHEMA)?;
                tx.execute(
                    "INSERT INTO meta VALUES ('journal_id', 'j-' || lower(hex(randomblob(16))))",
                    [],
                )?;
            }
            tx.execute_batch(SCHEMA_2)?;
            tx.pragma_update(None, "user_version", SCHEMA_VERSION)?;
            tx.commit()?;
        }
        let id = db.query_row("SELECT value FROM meta WHERE key = 'journal_id'", [], |r| {
            r.get(0)
        })?;
        let last_seq = db.query_row("SELECT coalesce(max(seq), 0) FROM records", [], |r| {
            r.get(0)
        })?;
        let last_epoch = db.query_row("SELECT coalesce(max(epoch), 0) FROM epochs", [], |r| {
            r.get(0)
        })?;
        let oldest_settled = db.query_row("SELECT min(to_seq) FROM settled", [], |r| r.get(0))?;
        let oldest_outdated = db.query_row("SELECT min(seq) FROM outdated", [], |r| r.get(0))?;
        Ok(Self {
            db,
            id,
            last_seq,
            last_epoch,
            oldest_settled,
            oldest_outdated,
            _lock: lock,
        })
    }

    /// Fills this new journal with what is in the one at `from`, up to the
    /// message of the user that starts at `before`, or with all of it. Its
    /// writer can go on meanwhile.
    ///
    /// Not copied: which commands had an answer, what Pi said about itself, and
    /// which Pi ran.
    pub fn copy_from(&mut self, from: &Path, before: Option<(u64, u64)>) -> Result<Copied> {
        self.db
            .execute("ATTACH ?1 AS source", [from.to_string_lossy()])?;
        let copied = self.copy_attached(before);
        self.db.execute("DETACH source", [])?;
        let copied = copied?;
        if self.last_seq > 0 {
            let epoch = self.last_epoch;
            // The message can have come while Pi was at work. That goes on
            // only in the other session.
            for record in [
                json!({"type": "queue_update", "steering": [], "followUp": []}),
                json!({"type": "agent_settled", "aborted": false}),
            ] {
                let seq = self.last_seq + 1;
                let line = json!({"epoch": epoch, "seq": seq, "record": record});
                self.append(epoch, &pi_session_protocol::encode(&line), Change::None)?;
            }
        }
        Ok(copied)
    }

    fn copy_attached(&mut self, before: Option<(u64, u64)>) -> Result<Copied> {
        let tx = self.db.transaction()?;
        let (sent, end) = match before {
            None => {
                let last = "SELECT coalesce(max(seq), 0) FROM source.records";
                (None, tx.query_row(last, [], |r| r.get(0))?)
            }
            Some((epoch, seq)) => {
                let sent: Option<Option<i64>> = tx
                    .query_row(
                        "SELECT line ->> '$.record.message.timestamp' FROM source.records
                         WHERE seq = ?1 AND line ->> '$.epoch' = ?2
                           AND line ->> '$.record.type' = 'message_start'
                           AND line ->> '$.record.message.role' = 'user'",
                        [seq, epoch],
                        |r| r.get(0),
                    )
                    .optional()?;
                let Some(sent) = sent else {
                    return Err(JournalError::NoMessage);
                };
                // If the run began with this message, it is not copied.
                let start: Option<u64> = tx.query_row(
                    "SELECT max(seq) FROM source.records
                     WHERE seq < ?1 AND line ->> '$.record.type' = 'agent_start'",
                    [seq],
                    |r| r.get(0),
                )?;
                let start = start.unwrap_or(seq);
                let said: bool = tx.query_row(
                    "SELECT EXISTS (SELECT 1 FROM source.records WHERE seq > ?1 AND seq < ?2
                       AND line ->> '$.record.type' IN ('message_start', 'agent_settled'))",
                    [start, seq],
                    |r| r.get(0),
                )?;
                let end = if said { seq } else { start } - 1;
                (sent, end)
            }
        };
        for copy in [
            "INSERT INTO epochs SELECT * FROM source.epochs WHERE first_seq <= ?1",
            "INSERT INTO records SELECT * FROM source.records WHERE seq <= ?1
               AND seq NOT IN (SELECT seq FROM source.answers
                 UNION ALL SELECT seq FROM source.outdated)",
            "INSERT INTO settled SELECT * FROM source.settled WHERE to_seq <= ?1",
        ] {
            tx.execute(copy, [end])?;
        }
        tx.execute_batch(
            "INSERT INTO open_dialogs
               SELECT line ->> '$.dialog.id' FROM records WHERE line ->> '$.dialog.id' NOT NULL
               EXCEPT SELECT line ->> '$.dialogClosed.id' FROM records;
             INSERT INTO meta SELECT * FROM source.meta
               WHERE key IN ('last_command', 'last_dialog');",
        )?;
        let pi_session = "SELECT value FROM source.meta WHERE key = 'pi_session'";
        let pi_session = tx.query_row(pi_session, [], |r| r.get(0)).optional()?;
        let number = |sql: &str| tx.query_row(sql, [], |r| r.get::<_, Option<u64>>(0));
        let last_seq = number("SELECT max(seq) FROM records")?;
        let last_epoch = number("SELECT max(epoch) FROM epochs")?;
        let oldest_settled = number("SELECT min(to_seq) FROM settled")?;
        tx.commit()?;
        self.last_seq = last_seq.unwrap_or(0);
        self.last_epoch = last_epoch.unwrap_or(0);
        self.oldest_settled = oldest_settled;
        Ok(Copied { sent, pi_session })
    }

    pub fn id(&self) -> &str {
        &self.id
    }
    /// The sequence number of the latest record, 0 if there is none.
    pub fn last_seq(&self) -> u64 {
        self.last_seq
    }
    /// The epoch of the latest record, 0 if there is none.
    pub fn last_epoch(&self) -> u64 {
        self.last_epoch
    }

    /// Writes the record that follows `last_seq`. The first record of an
    /// epoch also writes where the epoch starts, in the same transaction, and
    /// is on disk when this returns: an epoch number that a client has heard
    /// of must never be given out again, also after a power cut.
    pub fn append(&mut self, epoch: u64, line: &str, change: Change) -> Result<()> {
        let seq = self.last_seq + 1;
        let new_epoch = epoch != self.last_epoch;
        if new_epoch {
            self.db.pragma_update(None, "synchronous", "FULL")?;
        }
        let tx = self.db.transaction()?;
        if new_epoch {
            tx.prepare_cached("INSERT INTO epochs VALUES (?1, ?2)")?
                .execute(params![epoch, seq])?;
        }
        tx.prepare_cached("INSERT INTO records VALUES (?1, ?2, ?3)")?
            .execute(params![seq, line, matches!(change, Change::Delta)])?;
        let mut settled = false;
        let mut outdated: Option<u64> = None;
        match change {
            Change::None | Change::Delta => {}
            Change::DialogOpened(id) => {
                tx.execute("INSERT INTO open_dialogs VALUES (?1)", [id])?;
            }
            Change::DialogClosed(id) => {
                tx.execute("DELETE FROM open_dialogs WHERE id = ?1", [id])?;
            }
            Change::TurnSettled { from } => {
                settled = true;
                tx.execute("INSERT INTO settled VALUES (?1, ?2)", params![from, seq])?;
            }
            Change::Answer(command) => {
                outdated = tx
                    .query_row(
                        "SELECT seq FROM answers WHERE command = ?1",
                        [command],
                        |r| r.get(0),
                    )
                    .optional()?;
                tx.execute(
                    "INSERT OR REPLACE INTO answers VALUES (?1, ?2)",
                    params![command, seq],
                )?;
                if let Some(old) = outdated {
                    tx.execute("INSERT INTO outdated VALUES (?1)", [old])?;
                }
            }
        }
        tx.commit()?;
        if new_epoch {
            self.db.pragma_update(None, "synchronous", "NORMAL")?;
        }
        self.last_seq = seq;
        self.last_epoch = epoch;
        if settled {
            self.oldest_settled.get_or_insert(seq);
        }
        if let Some(old) = outdated {
            let oldest = self.oldest_outdated.get_or_insert(old);
            *oldest = old.min(*oldest);
        }
        Ok(())
    }

    /// Up to `limit` records after `seq`, in order.
    pub fn read_after(&self, seq: u64, limit: usize) -> Result<Vec<(u64, String)>> {
        let mut q = self
            .db
            .prepare_cached("SELECT seq, line FROM records WHERE seq > ?1 ORDER BY seq LIMIT ?2")?;
        let rows = q.query_map(params![seq, limit as u64], |r| Ok((r.get(0)?, r.get(1)?)))?;
        Ok(rows.collect::<rusqlite::Result<_>>()?)
    }

    /// The user's first message in the conversation.
    pub fn first_prompt(&self) -> Result<Option<String>> {
        const SQL: &str = "SELECT line ->> '$.record.message.content' FROM records
            WHERE line ->> '$.record.type' = 'message_start'
              AND line ->> '$.record.message.role' = 'user'
            ORDER BY seq LIMIT 1";
        let content: Option<String> = self.db.query_row(SQL, [], |r| r.get(0)).optional()?;
        Ok(content.map(|content| {
            // Either a text, or a list of texts and pictures.
            let parts = serde_json::from_str::<Vec<Value>>(&content).unwrap_or_default();
            let text = parts.iter().find_map(|p| p["text"].as_str());
            text.map_or(content.clone(), str::to_owned)
        }))
    }

    pub fn has_epoch(&self, epoch: u64) -> Result<bool> {
        Ok(self
            .db
            .query_row("SELECT 1 FROM epochs WHERE epoch = ?1", [epoch], |_| Ok(()))
            .optional()?
            .is_some())
    }

    /// The first sequence number of the epoch after `epoch`.
    pub fn next_epoch_start(&self, epoch: u64) -> Result<Option<u64>> {
        Ok(self
            .db
            .query_row(
                "SELECT first_seq FROM epochs WHERE epoch > ?1 ORDER BY epoch LIMIT 1",
                [epoch],
                |r| r.get(0),
            )
            .optional()?)
    }

    /// Deletes what nobody needs: the deltas of settled turns and outdated
    /// answers. Only up to `seen`, the last record that every live client has.
    pub fn prune(&mut self, seen: u64) -> Result<()> {
        if self.oldest_outdated.is_some_and(|old| old <= seen) {
            let tx = self.db.transaction()?;
            tx.execute(
                "DELETE FROM records WHERE seq IN (SELECT seq FROM outdated WHERE seq <= ?1)",
                [seen],
            )?;
            tx.execute("DELETE FROM outdated WHERE seq <= ?1", [seen])?;
            let oldest = tx.query_row("SELECT min(seq) FROM outdated", [], |r| r.get(0))?;
            tx.commit()?;
            self.oldest_outdated = oldest;
        }

        if self.oldest_settled.is_none_or(|to| to > seen) {
            return Ok(());
        }
        let tx = self.db.transaction()?;
        let turns: Vec<(u64, u64)> = tx
            .prepare_cached("SELECT from_seq, to_seq FROM settled WHERE to_seq <= ?1")?
            .query_map([seen], |r| Ok((r.get(0)?, r.get(1)?)))?
            .collect::<rusqlite::Result<_>>()?;
        for (from, to) in turns {
            tx.execute(
                "DELETE FROM records WHERE delta = 1 AND seq BETWEEN ?1 AND ?2",
                params![from, to],
            )?;
        }
        tx.execute("DELETE FROM settled WHERE to_seq <= ?1", [seen])?;
        let oldest = tx.query_row("SELECT min(to_seq) FROM settled", [], |r| r.get(0))?;
        tx.commit()?;
        self.oldest_settled = oldest;
        Ok(())
    }

    /// Dialogs that were announced and never closed, oldest first.
    pub fn open_dialogs(&self) -> Result<Vec<String>> {
        let mut q = self.db.prepare(
            // Ids are d-N: order them by N.
            "SELECT id FROM open_dialogs ORDER BY CAST(substr(id, 3) AS INTEGER)",
        )?;
        let rows = q.query_map([], |r| r.get(0))?;
        Ok(rows.collect::<rusqlite::Result<_>>()?)
    }

    /// The ack already given to this client's key within `ttl`.
    pub fn ack(&self, client: &str, key: &str, ttl: Duration) -> Result<Option<String>> {
        Ok(self
            .db
            .prepare_cached("SELECT line FROM acks WHERE client = ?1 AND key = ?2 AND at_ms > ?3")?
            .query_row(
                params![client, key, now_ms() - ttl.as_millis() as i64],
                |r| r.get(0),
            )
            .optional()?)
    }

    /// Remembers an ack, and forgets those older than `ttl`.
    pub fn save_ack(&mut self, client: &str, key: &str, line: &str, ttl: Duration) -> Result<()> {
        let now = now_ms();
        let tx = self.db.transaction()?;
        tx.prepare_cached("DELETE FROM acks WHERE at_ms <= ?1")?
            .execute([now - ttl.as_millis() as i64])?;
        tx.prepare_cached("INSERT OR REPLACE INTO acks VALUES (?1, ?2, ?3, ?4)")?
            .execute(params![client, key, line, now])?;
        tx.commit()?;
        Ok(())
    }

    pub fn forget_ack(&mut self, client: &str, key: &str) -> Result<()> {
        self.db.execute(
            "DELETE FROM acks WHERE client = ?1 AND key = ?2",
            params![client, key],
        )?;
        Ok(())
    }

    pub fn meta(&self, key: &str) -> Result<Option<String>> {
        Ok(self
            .db
            .query_row("SELECT value FROM meta WHERE key = ?1", [key], |r| r.get(0))
            .optional()?)
    }

    pub fn set_meta(&mut self, key: &str, value: &str) -> Result<()> {
        self.db
            .prepare_cached("INSERT OR REPLACE INTO meta VALUES (?1, ?2)")?
            .execute(params![key, value])?;
        Ok(())
    }

    /// Adds one to a stored counter and returns it, starting at 1.
    pub fn next_number(&mut self, counter: &str) -> Result<u64> {
        let n = self
            .meta(counter)?
            .and_then(|v| v.parse::<u64>().ok())
            .unwrap_or(0)
            + 1;
        self.set_meta(counter, &n.to_string())?;
        Ok(n)
    }
}

/// What a record changes besides being one more line.
pub enum Change<'a> {
    None,
    /// A streaming delta, deleted once its turn has settled.
    Delta,
    DialogOpened(&'a str),
    DialogClosed(&'a str),
    /// The turn that started at `from` ends with this record.
    TurnSettled {
        from: u64,
    },
    /// Pi's answer to this command, which only asks. It replaces the last.
    Answer(&'a str),
}

fn now_ms() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| d.as_millis() as i64)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn scratch(name: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("pi-host-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    fn seqs(j: &Journal) -> Vec<u64> {
        j.read_after(0, 100)
            .unwrap()
            .into_iter()
            .map(|(s, _)| s)
            .collect()
    }

    #[test]
    fn everything_survives_a_reopen() {
        let dir = scratch("reopen");
        let path = dir.join("journal.db");
        let mut j = Journal::open(&path).unwrap();
        let id = j.id().to_owned();
        assert_eq!((j.last_epoch(), j.last_seq()), (0, 0));
        j.append(1, "a", Change::None).unwrap();
        j.append(1, "b", Change::DialogOpened("d-10")).unwrap();
        j.append(1, "b", Change::DialogOpened("d-9")).unwrap();
        j.append(2, "c", Change::None).unwrap();
        j.save_ack("mac", "k", "ack", Duration::from_secs(600))
            .unwrap();
        assert_eq!(j.next_number("n").unwrap(), 1);
        assert!(matches!(Journal::open(&path), Err(JournalError::InUse(_))));
        // What a process has that is being started right now.
        let _copy = j._lock.0.try_clone().unwrap();
        drop(j);

        let mut j = Journal::open(&path).unwrap();
        assert_eq!(j.id(), id);
        assert_eq!((j.last_epoch(), j.last_seq()), (2, 4));
        assert_eq!(j.next_epoch_start(1).unwrap(), Some(4));
        assert_eq!(j.next_epoch_start(2).unwrap(), None);
        assert!(j.has_epoch(1).unwrap() && !j.has_epoch(3).unwrap());
        assert_eq!(j.open_dialogs().unwrap(), ["d-9", "d-10"]);
        let ttl = Duration::from_secs(600);
        assert_eq!(j.ack("mac", "k", ttl).unwrap().as_deref(), Some("ack"));
        assert_eq!(j.ack("other", "k", ttl).unwrap(), None);
        assert_eq!(j.ack("mac", "k", Duration::ZERO).unwrap(), None, "expired");
        assert_eq!(j.next_number("n").unwrap(), 2);
        #[cfg(unix)]
        for f in std::fs::read_dir(&dir).unwrap().flatten() {
            use std::os::unix::fs::PermissionsExt;
            let mode = f.metadata().unwrap().permissions().mode() & 0o777;
            assert_eq!(mode, 0o600, "{:?}", f.path());
        }
        drop(j);
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn only_settled_turns_lose_their_deltas_and_nothing_is_renumbered() {
        let dir = scratch("prune");
        let mut j = Journal::open(&dir.join("journal.db")).unwrap();
        // Records 1-2: a turn that Pi crashed in. Its deltas are all that is
        // left of the reply, so they stay.
        j.append(1, "start", Change::None).unwrap();
        j.append(1, "delta", Change::Delta).unwrap();
        j.append(2, "start", Change::None).unwrap();
        j.append(2, "delta", Change::Delta).unwrap();
        j.append(2, "end", Change::None).unwrap();
        j.append(2, "settled", Change::TurnSettled { from: 3 })
            .unwrap();
        j.prune(5).unwrap();
        assert_eq!(seqs(&j), [1, 2, 3, 4, 5, 6], "a client is still reading");
        j.prune(6).unwrap();
        assert_eq!(seqs(&j), [1, 2, 3, 5, 6]);
        j.append(2, "next", Change::None).unwrap();
        assert_eq!(j.last_seq(), 7);
        drop(j);
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn only_the_newest_answer_stays() {
        let dir = scratch("answers");
        let path = dir.join("journal.db");
        let mut j = Journal::open(&path).unwrap();
        for command in ["models", "state", "models", "models"] {
            j.append(1, "answer", Change::Answer(command)).unwrap();
        }
        j.append(1, "next", Change::None).unwrap();
        j.prune(2).unwrap();
        assert_eq!(seqs(&j), [2, 3, 4, 5], "a client has not read 3 yet");
        drop(j);
        let mut j = Journal::open(&path).unwrap();
        j.prune(5).unwrap();
        assert_eq!(seqs(&j), [2, 4, 5]);
        drop(j);
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn a_file_of_version_1_goes_on() {
        let dir = scratch("version-1");
        let path = dir.join("journal.db");
        let db = Connection::open(&path).unwrap();
        db.execute_batch(SCHEMA).unwrap();
        db.execute_batch(
            "INSERT INTO meta VALUES ('journal_id', 'j-old');
             INSERT INTO epochs VALUES (1, 1);
             INSERT INTO records VALUES (1, 'a', 0);",
        )
        .unwrap();
        db.pragma_update(None, "user_version", 1).unwrap();
        drop(db);
        let mut j = Journal::open(&path).unwrap();
        assert_eq!((j.id(), j.last_seq()), ("j-old", 1));
        j.append(1, "b", Change::Answer("models")).unwrap();
        j.append(1, "c", Change::Answer("models")).unwrap();
        j.prune(3).unwrap();
        assert_eq!(seqs(&j), [1, 3]);
        drop(j);
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn a_newer_file_is_refused() {
        let dir = scratch("newer");
        let path = dir.join("journal.db");
        drop(Journal::open(&path).unwrap());
        Connection::open(&path)
            .unwrap()
            .pragma_update(None, "user_version", SCHEMA_VERSION + 1)
            .unwrap();
        assert!(matches!(Journal::open(&path), Err(JournalError::TooNew(_))));
        std::fs::remove_dir_all(dir).unwrap();
    }
}
