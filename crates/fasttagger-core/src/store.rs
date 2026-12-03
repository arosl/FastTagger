//! Local state in SQLite (SPEC.md §8): settings, recent folders, and (from checkpoint 2 on)
//! staged operations, the transaction journal and the retained-original records.
//!
//! WAL with `synchronous=NORMAL`: safe against an application crash. After a power cut the last
//! acknowledged records may be gone; that is the accepted risk of SPEC.md §4.1, and it is why
//! recovery never trusts this database over what is on disk.
//!
//! One connection per process, owned by one thread; the photos that a write or a restore has in
//! flight take it in turn, one call at a time. Several FastTagger processes may share the file;
//! SQLite's own locking and the busy timeout serialise them.

use crate::model::{EditAction, Error, ErrorKind, FieldValue, FileIdentity, Result, VerifiedRevision, now_ms};
use crate::plan::Plan;
use rusqlite::{Connection, OptionalExtension, Transaction, TransactionBehavior, params};
use serde::{Deserialize, Serialize};
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::{Mutex, MutexGuard, PoisonError};
use std::time::Duration;

const DATABASE_FILE: &str = "fasttagger.sqlite3";
/// The folder of the writer locks, in the application data folder.
pub const LOCK_FOLDER: &str = "locks";
/// The schema this build reads and writes (`PRAGMA user_version`).
pub const SCHEMA_VERSION: i64 = MIGRATIONS.len() as i64;

const MIGRATIONS: &[&str] = &[
    SCHEMA_V1, SCHEMA_V2, SCHEMA_V3, SCHEMA_V4, SCHEMA_V5, SCHEMA_V6, SCHEMA_V7,
];

/// What a FastTagger did among the photos that no other record of the store shows: a photo put back
/// from a replace's copy, leftover working files removed. Only so that the store changes, and every
/// other FastTagger on it looks at its Recovery view again ([`Store::data_version`]).
const SCHEMA_V7: &str = "
CREATE TABLE disk_changes (
    kind  TEXT PRIMARY KEY,                -- put_back, clean_up
    count INTEGER NOT NULL CHECK (count > 0),
    at_ms INTEGER NOT NULL
) STRICT;
";

/// How often each photo was shown as a result of a search (FPT's `FPTVIEWS`, SPEC.md §3.2). It is
/// FastTagger's own count and is never written into a photo; a photo that has no row has none.
const SCHEMA_V6: &str = "
CREATE TABLE views (
    path  TEXT PRIMARY KEY,
    count INTEGER NOT NULL CHECK (count > 0)
) STRICT;
";

/// Who staged an operation (JSON, [`StagedBy`]). NULL for what was staged in the window, as everything
/// was before there was another way.
const SCHEMA_V5: &str = "
ALTER TABLE staged_ops ADD COLUMN staged_by TEXT;
";

/// The renames and moves of photos, recorded before the file is touched, so that what FastTagger keeps
/// of a photo follows it after an interruption too. The two indexes find what there is of one photo.
const SCHEMA_V4: &str = "
CREATE TABLE moves (
    id         TEXT PRIMARY KEY,
    state      TEXT NOT NULL,                               -- open, recorded, done, failed
    record     TEXT NOT NULL,                               -- JSON: the places, what the photo was
    created_ms INTEGER NOT NULL,
    updated_ms INTEGER NOT NULL
) STRICT;
CREATE INDEX moves_by_state ON moves (state);
CREATE INDEX backups_by_photo ON backups (original_path);
CREATE INDEX transactions_by_photo ON transactions (path);
";

/// The removal of retained originals on request (SPEC.md §8.8 "Cleanup is explicit"): when the
/// user asked for it. NULL while the original is retained. It is set before the file is removed.
const SCHEMA_V3: &str = "
ALTER TABLE backups ADD COLUMN removed_ms INTEGER;
";

/// Staged operations, the transaction journal and the retained originals (SPEC.md §8.4).
const SCHEMA_V2: &str = "
CREATE TABLE staged_ops (
    seq                 INTEGER PRIMARY KEY AUTOINCREMENT,  -- the order of staging
    id                  TEXT NOT NULL UNIQUE,               -- the operation ID
    action_id           TEXT NOT NULL,                      -- one user action (one Change or Ctrl-S)
    path                TEXT NOT NULL,
    field_id            TEXT NOT NULL,
    field_label         TEXT NOT NULL,
    field_fingerprint   TEXT NOT NULL,
    library_fingerprint TEXT,
    action              TEXT NOT NULL,                      -- JSON: the resolved intent
    before_value        TEXT NOT NULL,                      -- JSON: the field in the source file
    expected            TEXT NOT NULL,                      -- JSON: the field after this operation
    source              TEXT NOT NULL,                      -- JSON: the pinned source revision
    state               TEXT NOT NULL,                      -- staged, written, discarded
    transaction_id      TEXT,
    created_ms          INTEGER NOT NULL
) STRICT;
CREATE INDEX staged_ops_by_state ON staged_ops (state, path, seq);
CREATE TABLE batches (
    id          TEXT PRIMARY KEY,
    kind        TEXT NOT NULL,                              -- write, restore
    created_ms  INTEGER NOT NULL,
    finished_ms INTEGER,
    summary     TEXT                                        -- JSON
) STRICT;
CREATE TABLE transactions (
    id              TEXT PRIMARY KEY,
    batch_id        TEXT NOT NULL,
    kind            TEXT NOT NULL,                          -- write, restore
    path            TEXT NOT NULL,                          -- the destination
    state           TEXT NOT NULL,
    record          TEXT NOT NULL,                          -- JSON: paths, fingerprints, plan, evidence
    created_ms      INTEGER NOT NULL,
    updated_ms      INTEGER NOT NULL
) STRICT;
CREATE INDEX transactions_by_state ON transactions (state);
CREATE TABLE transaction_events (
    id             INTEGER PRIMARY KEY AUTOINCREMENT,
    transaction_id TEXT NOT NULL,
    at_ms          INTEGER NOT NULL,
    state          TEXT NOT NULL,
    detail         TEXT
) STRICT;
CREATE TABLE backups (
    id               TEXT PRIMARY KEY,
    transaction_id   TEXT NOT NULL,
    batch_id         TEXT NOT NULL,
    original_path    TEXT NOT NULL,
    backup_path      TEXT NOT NULL,
    sha256           TEXT NOT NULL,                         -- of the retained original
    size             INTEGER NOT NULL,
    committed_sha256 TEXT,                                  -- what the write left at the destination
    state            TEXT NOT NULL,                         -- reserved, retained, restored
    created_ms       INTEGER NOT NULL
) STRICT;
CREATE INDEX backups_by_batch ON backups (batch_id);
";

const SCHEMA_V1: &str = "
CREATE TABLE settings (
    key        TEXT PRIMARY KEY,
    value      TEXT NOT NULL,          -- JSON
    provenance TEXT NOT NULL,          -- 'default', 'user' or 'import:<report id>'
    updated_ms INTEGER NOT NULL
) STRICT;
CREATE TABLE recent_folders (
    path      TEXT PRIMARY KEY,
    opened_ms INTEGER NOT NULL
) STRICT;
";

/// The open store of one process.
pub struct Store {
    /// Taken for each call ([`Store::conn`]): the photos that a write or a restore has in flight
    /// share the connection of the engine that writes them.
    connection: Mutex<Connection>,
    path: PathBuf,
}

impl Store {
    /// Opens (and on first use creates) the store in `data_dir`. The directory is created for
    /// the current user only. An existing database with a newer schema is refused, never changed.
    /// A place where the store cannot be kept is refused, and nothing of it is left there.
    pub fn open(data_dir: &Path) -> Result<Store> {
        if let Some(why) = prepare(data_dir)? {
            return Err(Error::new(crate::model::ErrorKind::Store, why).at(data_dir));
        }
        let path = data_dir.join(DATABASE_FILE);
        let mut conn = Connection::open(&path).map_err(|e| Error::store("opening the store", &e).at(&path))?;
        conn.busy_timeout(Duration::from_secs(10))
            .map_err(|e| Error::store("configuring the store", &e))?;
        let mode: String = conn
            .pragma_update_and_check(None, "journal_mode", "WAL", |row| row.get(0))
            .map_err(|e| Error::store("switching the store to write-ahead logging", &e))?;
        if !mode.eq_ignore_ascii_case("wal") {
            return Err(Error::new(
                crate::model::ErrorKind::Store,
                format!("the store's location does not support write-ahead logging (journal mode {mode})"),
            )
            .at(&path));
        }
        conn.pragma_update(None, "synchronous", "NORMAL")
            .and_then(|()| conn.pragma_update(None, "foreign_keys", "ON"))
            .map_err(|e| Error::store("configuring the store", &e))?;

        let tx = conn
            .transaction_with_behavior(TransactionBehavior::Immediate)
            .map_err(|e| Error::store("starting the schema check", &e))?;
        let version: i64 = tx
            .pragma_query_value(None, "user_version", |row| row.get(0))
            .map_err(|e| Error::store("reading the schema version", &e))?;
        if !(0..=SCHEMA_VERSION).contains(&version) {
            return Err(Error::new(
                crate::model::ErrorKind::Store,
                format!(
                    "the store has schema version {version}; this build of FastTagger reads version {SCHEMA_VERSION}"
                ),
            )
            .at(&path));
        }
        // Each step takes the schema from one version to the next; a store is never skipped ahead.
        for (step, sql) in (1i64..).zip(MIGRATIONS) {
            if step > version {
                tx.execute_batch(sql)
                    .map_err(|e| Error::store("updating the schema", &e))?;
                tx.pragma_update(None, "user_version", step)
                    .map_err(|e| Error::store("recording the schema version", &e))?;
            }
        }
        tx.commit()
            .map_err(|e| Error::store("finishing the schema check", &e))?;
        Ok(Store {
            connection: Mutex::new(conn),
            path,
        })
    }

    /// The connection, for one call of this store at a time. A thread that stopped with it in hand
    /// leaves it as SQLite left it: what a statement did not finish, SQLite did not commit.
    fn conn(&self) -> MutexGuard<'_, Connection> {
        self.connection.lock().unwrap_or_else(PoisonError::into_inner)
    }

    pub fn path(&self) -> &Path {
        &self.path
    }

    pub fn schema_version(&self) -> Result<i64> {
        self.conn()
            .pragma_query_value(None, "user_version", |row| row.get(0))
            .map_err(|e| Error::store("reading the schema version", &e))
    }

    pub fn journal_mode(&self) -> Result<String> {
        self.conn()
            .pragma_query_value(None, "journal_mode", |row| row.get(0))
            .map_err(|e| Error::store("reading the journal mode", &e))
    }

    /// A number that changes when another connection has changed the store (SQLite's
    /// `data_version`), and not by what this one does. Reading it costs next to nothing.
    pub fn data_version(&self) -> Result<i64> {
        self.conn()
            .pragma_query_value(None, "data_version", |row| row.get(0))
            .map_err(|e| Error::store("looking for changes of the store", &e))
    }

    /// Records that this FastTagger changed what is among the photos, or the search index, in a way
    /// that no record of the store shows (`put_back`, `clean_up`, `search_index`), so that every other
    /// connection's [`Store::data_version`] changes.
    pub fn note_disk_change(&self, kind: &str) -> Result<()> {
        self.conn()
            .execute(
                "INSERT INTO disk_changes (kind, count, at_ms) VALUES (?1, 1, ?2)
                 ON CONFLICT (kind) DO UPDATE SET count = count + 1, at_ms = excluded.at_ms",
                params![kind, now_ms()],
            )
            .map(|_| ())
            .map_err(|e| Error::store("recording a change among the photos", &e))
    }

    /// SQLite's own consistency check of the database file: `ok`, or the first problems found.
    pub fn quick_check(&self) -> Result<String> {
        self.conn()
            .pragma_query_value(None, "quick_check", |row| row.get(0))
            .map_err(|e| Error::store("checking the store", &e))
    }

    /// Stores one setting as JSON. `provenance` records where the value came from (SPEC.md §3.10).
    pub fn set_setting(&self, key: &str, value: &serde_json::Value, provenance: &str) -> Result<()> {
        self.conn()
            .execute(
                "INSERT INTO settings (key, value, provenance, updated_ms) VALUES (?1, ?2, ?3, ?4)
                 ON CONFLICT (key) DO UPDATE SET value = excluded.value, provenance = excluded.provenance,
                     updated_ms = excluded.updated_ms",
                params![key, value.to_string(), provenance, now_ms()],
            )
            .map(|_| ())
            .map_err(|e| Error::store("saving a setting", &e))
    }

    /// Saves several settings in one database transaction: all of them or none (SPEC.md §3.10
    /// "Applying is transactional").
    ///
    /// `expected` is what the caller read of some settings before it made these (`None`: it
    /// found none). When another connection changed any of them since, nothing is saved and the
    /// answer is [`ErrorKind::Conflict`]: the check and the write are one transaction, so no
    /// other process can save in between.
    pub fn set_settings(
        &self,
        expected: &[(&str, Option<serde_json::Value>)],
        settings: &[(&str, serde_json::Value)],
        provenance: &str,
    ) -> Result<()> {
        let failed = |e: rusqlite::Error| Error::store("saving the settings", &e);
        let conn = self.conn();
        let tx = Transaction::new_unchecked(&conn, TransactionBehavior::Immediate).map_err(failed)?;
        for (key, before) in expected {
            let stored = setting_in(&tx, key)?.map(|(value, _)| value);
            if stored != *before {
                return Err(Error::new(
                    ErrorKind::Conflict,
                    format!("another FastTagger changed the setting {key} after this one read it"),
                ));
            }
        }
        for (key, value) in settings {
            tx.execute(
                "INSERT INTO settings (key, value, provenance, updated_ms) VALUES (?1, ?2, ?3, ?4)
                 ON CONFLICT (key) DO UPDATE SET value = excluded.value, provenance = excluded.provenance,
                     updated_ms = excluded.updated_ms",
                params![key, value.to_string(), provenance, now_ms()],
            )
            .map_err(failed)?;
        }
        tx.commit().map_err(failed)
    }

    /// One setting and its provenance, or `None` when it was never set.
    pub fn setting(&self, key: &str) -> Result<Option<(serde_json::Value, String)>> {
        setting_in(&self.conn(), key)
    }

    /// Records that a folder was opened, or several at once, and keeps only the ten most recent
    /// choices. Several are one choice: their paths are kept as a JSON list, which no absolute path
    /// looks like.
    pub fn touch_recent_folders(&self, folders: &[PathBuf]) -> Result<()> {
        // A folder whose name is not Unicode can be browsed, but it is not remembered.
        let Some(paths) = folders.iter().map(|folder| folder.to_str()).collect::<Option<Vec<_>>>() else {
            return Ok(());
        };
        let text = match paths.as_slice() {
            [] => return Ok(()),
            [path] => (*path).to_string(),
            paths => serde_json::json!(paths).to_string(),
        };
        let conn = self.conn();
        conn.execute(
            // Later than every other, also within one millisecond or after the clock was set back.
            "INSERT INTO recent_folders (path, opened_ms)
                 VALUES (?1, MAX(?2, (SELECT COALESCE(MAX(opened_ms), 0) + 1 FROM recent_folders)))
                 ON CONFLICT (path) DO UPDATE SET opened_ms = excluded.opened_ms",
            params![text, now_ms()],
        )
        .and_then(|_| {
            conn.execute(
                "DELETE FROM recent_folders WHERE path NOT IN
                         (SELECT path FROM recent_folders ORDER BY opened_ms DESC, path LIMIT 10)",
                [],
            )
        })
        .map(|_| ())
        .map_err(|e| Error::store("remembering the folder", &e))
    }

    /// What was opened recently, the latest first: one folder each, or several that were opened
    /// together.
    pub fn recent_folders(&self) -> Result<Vec<Vec<PathBuf>>> {
        let conn = self.conn();
        let mut statement = conn
            .prepare("SELECT path FROM recent_folders ORDER BY opened_ms DESC, path")
            .map_err(|e| Error::store("reading the recent folders", &e))?;
        let rows = statement
            .query_map([], |row| row.get::<_, String>(0))
            .map_err(|e| Error::store("reading the recent folders", &e))?;
        let mut folders = Vec::new();
        for row in rows {
            let text = row.map_err(|e| Error::store("reading the recent folders", &e))?;
            folders.push(match serde_json::from_str::<Vec<PathBuf>>(&text) {
                Ok(several) => several,
                Err(_) => vec![PathBuf::from(text)],
            });
        }
        Ok(folders)
    }
}

/// Who staged an operation. It says which way the request came, and nothing else: what is staged is
/// checked, reviewed and written the same way, whoever staged it.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "by", content = "name", rename_all = "snake_case")]
pub enum StagedBy {
    /// A person, in the window.
    #[default]
    Window,
    /// The command line.
    CommandLine,
    /// An agent, with the name that it gives itself.
    Agent(String),
}

/// A staged operation as it is persisted (SPEC.md §5.6). Immutable: the store
/// never changes anything but its state.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct StagedOperation {
    /// Unique per user action and file; staging the same ID again changes nothing.
    pub id: String,
    /// The user action (one Change or Ctrl-S) this operation is part of.
    pub action_id: String,
    pub path: String,
    pub field_id: String,
    pub field_label: String,
    pub field_fingerprint: String,
    /// The version of the keyword library, when the value came from the chooser.
    pub library_fingerprint: Option<String>,
    /// The resolved intent.
    pub action: EditAction,
    /// The field's value in the source file.
    pub before: FieldValue,
    /// The field's value after this operation, as resolved when it was staged.
    pub expected: FieldValue,
    /// The source revision the operation is pinned to.
    pub source: VerifiedRevision,
    #[serde(default)]
    pub staged_by: StagedBy,
    pub created_ms: i64,
    /// The position in the order of staging; the store assigns it.
    #[serde(default)]
    pub seq: i64,
}

/// The state of a per-file transaction (SPEC.md §8.5). `STAGED` is the state of an
/// operation before any transaction exists.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "SCREAMING_SNAKE_CASE")]
pub enum TxState {
    Preparing,
    Prepared,
    PreparationFailed,
    Committing,
    Committed,
    Failed,
    Conflict,
    NeedsRecovery,
}

impl TxState {
    pub fn as_str(self) -> &'static str {
        match self {
            TxState::Preparing => "PREPARING",
            TxState::Prepared => "PREPARED",
            TxState::PreparationFailed => "PREPARATION_FAILED",
            TxState::Committing => "COMMITTING",
            TxState::Committed => "COMMITTED",
            TxState::Failed => "FAILED",
            TxState::Conflict => "CONFLICT",
            TxState::NeedsRecovery => "NEEDS_RECOVERY",
        }
    }

    /// A state in which the transaction may have been interrupted: recovery must look at it.
    pub fn is_open(self) -> bool {
        matches!(
            self,
            TxState::Preparing | TxState::Prepared | TxState::Committing | TxState::NeedsRecovery
        )
    }
}

/// The journal record of one per-file transaction (SPEC.md §8.4). Every path that the
/// transaction may create is in the record before the file exists.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TransactionRecord {
    pub id: String,
    pub batch_id: String,
    /// `write` or `restore`.
    pub kind: String,
    /// The destination: the photo's path.
    pub path: String,
    pub state: TxState,
    /// The revision of the destination that the transaction replaces.
    pub source: VerifiedRevision,
    /// The transaction's own staging folder.
    pub staging_dir: String,
    pub prepared_path: Option<String>,
    pub prepared_sha256: Option<String>,
    /// For a write: the modification time that the prepared file has, the time of the write, in
    /// nanoseconds since 1970 as the file system stores it. `None` when the prepared file has the
    /// modification time of the file whose attributes it got, as for a restore.
    pub written_ns: Option<i64>,
    pub backup_id: Option<String>,
    pub backup_path: Option<String>,
    pub backup_sha256: Option<String>,
    /// The Windows replace-backup path, when one was reserved.
    pub api_backup_path: Option<String>,
    /// When the replace-backup was removed; it is recorded before the file goes.
    #[serde(default)]
    pub api_backup_removed_ms: Option<i64>,
    pub operation_ids: Vec<String>,
    pub backend: String,
    pub footprint_version: u32,
    /// For a write: the plan that was carried out.
    pub plan: Option<Plan>,
    /// For a restore: the retained original that is put back.
    pub restores_backup: Option<String>,
    /// The last thing that happened, for the Recovery view. Never a metadata value.
    pub detail: String,
    pub created_ms: i64,
}

/// A retained original (SPEC.md §8.8).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct BackupRecord {
    pub id: String,
    pub transaction_id: String,
    pub batch_id: String,
    pub original_path: String,
    pub backup_path: String,
    pub sha256: String,
    pub size: u64,
    /// What the write left at the destination; a restore requires it to be there still.
    pub committed_sha256: Option<String>,
    /// `reserved` (the copy may not exist yet), `retained`, `restored`.
    pub state: String,
    pub created_ms: i64,
    /// When the copy was given up: the user asked to remove it, the settings keep no copy after a
    /// write, or a later write of the same revision took the copy of this failed one over (it then
    /// has the record of that write). It is recorded before the file is removed or moved. Such an
    /// original is not offered for a restore any more, whether its file is gone yet or not.
    #[serde(default)]
    pub removed_ms: Option<i64>,
}

/// What became of a rename or move of a photo.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum MoveState {
    /// Recorded. The photo is in its old place or in its new one.
    Open,
    /// The photo is in its new place, and the records name that one. What FastTagger keeps in
    /// files next to the photo may still be in the old folder.
    Recorded,
    Done,
    /// The photo stayed in its old place, or is in neither.
    Failed,
}

impl MoveState {
    fn as_str(self) -> &'static str {
        match self {
            MoveState::Open => "open",
            MoveState::Recorded => "recorded",
            MoveState::Done => "done",
            MoveState::Failed => "failed",
        }
    }
}

/// The record of a rename or move of one photo (`files.rs`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct MoveRecord {
    pub id: String,
    pub from: String,
    pub to: String,
    /// Every spelling under which the records name the photo in its old place.
    pub spellings: Vec<String>,
    /// What the photo was before.
    pub identity: FileIdentity,
    /// Its content, where the move is a copy to another file system.
    pub sha256: Option<String>,
    pub state: MoveState,
    pub detail: String,
    pub created_ms: i64,
}

/// A user batch as it is recorded.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BatchRecord {
    /// `write` or `restore`.
    pub kind: String,
    pub created_ms: i64,
    /// The batch has run to its end (or to its Cancel): it makes no further transaction.
    pub finished: bool,
}

/// [`Store::setting`] through a connection that the caller holds already.
fn setting_in(conn: &Connection, key: &str) -> Result<Option<(serde_json::Value, String)>> {
    let row: Option<(String, String)> = conn
        .query_row(
            "SELECT value, provenance FROM settings WHERE key = ?1",
            params![key],
            |row| Ok((row.get(0)?, row.get(1)?)),
        )
        .optional()
        .map_err(|e| Error::store("reading a setting", &e))?;
    match row {
        None => Ok(None),
        Some((text, provenance)) => {
            let value = serde_json::from_str(&text).map_err(|e| {
                Error::new(
                    crate::model::ErrorKind::Store,
                    format!("the setting {key} is not valid JSON: {e}"),
                )
            })?;
            Ok(Some((value, provenance)))
        }
    }
}

fn to_json<T: Serialize>(value: &T) -> Result<String> {
    serde_json::to_string(value).map_err(|e| {
        Error::new(
            crate::model::ErrorKind::Internal,
            format!("a record could not be written as JSON: {e}"),
        )
    })
}

fn from_json<T: serde::de::DeserializeOwned>(text: &str, what: &str) -> Result<T> {
    serde_json::from_str(text).map_err(|e| {
        Error::new(
            crate::model::ErrorKind::Store,
            format!("the stored {what} cannot be read: {e}"),
        )
    })
}

impl Store {
    /// Persists staged operations in one database transaction: all of them or none. An ID that
    /// is already stored is left as it is (replaying an operation is idempotent). Returns how
    /// many were new. Only after this returns `Ok` may anything be shown as staged.
    pub fn stage(&self, operations: &[StagedOperation]) -> Result<usize> {
        self.stage_replacing(operations, &[])
    }

    /// The same, and in the same database transaction the staged operations `replaced` are
    /// discarded: an edit of a pending change is a new operation in the place of the old one.
    pub fn stage_replacing(&self, operations: &[StagedOperation], replaced: &[String]) -> Result<usize> {
        let failed = |e: rusqlite::Error| Error::store("recording the staged edits", &e);
        let conn = self.conn();
        let tx = conn.unchecked_transaction().map_err(failed)?;
        if !replaced.is_empty() {
            tx.execute(
                "UPDATE staged_ops SET state = 'discarded'
                 WHERE state = 'staged' AND id IN (SELECT value FROM json_each(?1))",
                params![to_json(&replaced)?],
            )
            .map_err(failed)?;
        }
        let mut new = 0;
        for op in operations {
            new += tx
                .execute(
                    "INSERT OR IGNORE INTO staged_ops (id, action_id, path, field_id, field_label, field_fingerprint,
                         library_fingerprint, action, before_value, expected, source, state, created_ms, staged_by)
                     VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, 'staged', ?12, ?13)",
                    params![
                        op.id,
                        op.action_id,
                        op.path,
                        op.field_id,
                        op.field_label,
                        op.field_fingerprint,
                        op.library_fingerprint,
                        to_json(&op.action)?,
                        to_json(&op.before)?,
                        to_json(&op.expected)?,
                        to_json(&op.source)?,
                        op.created_ms,
                        match &op.staged_by {
                            StagedBy::Window => None,
                            by => Some(to_json(by)?),
                        }
                    ],
                )
                .map_err(failed)?;
        }
        tx.commit().map_err(failed)?;
        Ok(new)
    }

    /// The operations that are staged and not yet written or discarded, in staging order.
    pub fn staged(&self) -> Result<Vec<StagedOperation>> {
        let failed = |e: rusqlite::Error| Error::store("reading the staged edits", &e);
        let conn = self.conn();
        let mut statement = conn
            .prepare(
                "SELECT id, action_id, path, field_id, field_label, field_fingerprint, library_fingerprint, action,
                        before_value, expected, source, created_ms, seq, staged_by
                 FROM staged_ops WHERE state = 'staged' ORDER BY seq",
            )
            .map_err(failed)?;
        let rows = statement
            .query_map([], |row| {
                Ok((
                    (
                        row.get(0)?,
                        row.get(1)?,
                        row.get(2)?,
                        row.get(3)?,
                        row.get(4)?,
                        row.get(5)?,
                        row.get(6)?,
                    ),
                    (
                        row.get::<_, String>(7)?,
                        row.get::<_, String>(8)?,
                        row.get::<_, String>(9)?,
                        row.get::<_, String>(10)?,
                    ),
                    (row.get(11)?, row.get(12)?, row.get::<_, Option<String>>(13)?),
                ))
            })
            .map_err(failed)?;
        let mut operations = Vec::new();
        for row in rows {
            let (
                (id, action_id, path, field_id, field_label, field_fingerprint, library_fingerprint),
                json,
                (created_ms, seq, staged_by),
            ) = row.map_err(failed)?;
            operations.push(StagedOperation {
                id,
                action_id,
                path,
                field_id,
                field_label,
                field_fingerprint,
                library_fingerprint,
                action: from_json(&json.0, "edit")?,
                before: from_json(&json.1, "edit")?,
                expected: from_json(&json.2, "edit")?,
                source: from_json(&json.3, "edit")?,
                staged_by: match staged_by {
                    None => StagedBy::Window,
                    Some(by) => from_json(&by, "edit")?,
                },
                created_ms,
                seq,
            });
        }
        Ok(operations)
    }

    /// Marks operations as `written` or `discarded`. Their rows stay: an operation is never
    /// changed or deleted.
    pub fn set_operation_state(&self, ids: &[String], state: &str, transaction_id: Option<&str>) -> Result<usize> {
        self.conn()
            .execute(
                "UPDATE staged_ops SET state = ?1, transaction_id = ?2
                 WHERE state = 'staged' AND id IN (SELECT value FROM json_each(?3))",
                params![state, transaction_id, to_json(&ids)?],
            )
            .map_err(|e| Error::store("updating the staged edits", &e))
    }

    /// Which of these operations are still staged. Another FastTagger on the same store may
    /// have written or discarded some of them since they were read.
    pub fn still_staged(&self, ids: &[String]) -> Result<Vec<String>> {
        let failed = |e: rusqlite::Error| Error::store("reading the staged edits", &e);
        let conn = self.conn();
        let mut statement = conn
            .prepare("SELECT id FROM staged_ops WHERE state = 'staged' AND id IN (SELECT value FROM json_each(?1))")
            .map_err(failed)?;
        let rows = statement
            .query_map(params![to_json(&ids)?], |row| row.get::<_, String>(0))
            .map_err(failed)?;
        rows.collect::<rusqlite::Result<Vec<String>>>().map_err(failed)
    }

    /// The number of staged operations that are not yet written or discarded.
    pub fn staged_count(&self) -> Result<usize> {
        self.conn()
            .query_row("SELECT COUNT(*) FROM staged_ops WHERE state = 'staged'", [], |row| {
                row.get::<_, i64>(0)
            })
            .map(|count| usize::try_from(count).unwrap_or(0))
            .map_err(|e| Error::store("counting the staged edits", &e))
    }

    /// The photos that have staged operations, each once, in staging order.
    pub fn staged_paths(&self) -> Result<Vec<String>> {
        let failed = |e: rusqlite::Error| Error::store("reading the staged edits", &e);
        let conn = self.conn();
        let mut statement = conn
            .prepare("SELECT path FROM staged_ops WHERE state = 'staged' GROUP BY path ORDER BY MIN(seq)")
            .map_err(failed)?;
        let rows = statement.query_map([], |row| row.get::<_, String>(0)).map_err(failed)?;
        rows.collect::<std::result::Result<Vec<_>, _>>().map_err(failed)
    }

    /// Starts a user batch (one Write, or one Restore) and returns its ID.
    pub fn begin_batch(&self, kind: &str) -> Result<String> {
        let id = crate::model::new_id()?;
        self.conn()
            .execute(
                "INSERT INTO batches (id, kind, created_ms) VALUES (?1, ?2, ?3)",
                params![id, kind, now_ms()],
            )
            .map_err(|e| Error::store("recording the batch", &e))?;
        Ok(id)
    }

    pub fn finish_batch(&self, id: &str, summary: &serde_json::Value) -> Result<()> {
        self.conn()
            .execute(
                "UPDATE batches SET finished_ms = ?2, summary = ?3 WHERE id = ?1",
                params![id, now_ms(), summary.to_string()],
            )
            .map(|_| ())
            .map_err(|e| Error::store("recording the batch result", &e))
    }

    /// The latest batch of a kind that is still in effect for at least one photo (its original
    /// was retained and not restored), for "Restore batch". The user may have had those originals
    /// removed: then this batch cannot be restored, and no older one takes its place.
    pub fn last_batch_with_backups(&self, kind: &str) -> Result<Option<String>> {
        self.conn()
            .query_row(
                "SELECT b.id FROM batches b WHERE b.kind = ?1
                   AND EXISTS (SELECT 1 FROM backups k WHERE k.batch_id = b.id AND k.state = 'retained')
                 ORDER BY b.created_ms DESC, b.rowid DESC LIMIT 1",
                params![kind],
                |row| row.get(0),
            )
            .optional()
            .map_err(|e| Error::store("reading the batches", &e))
    }

    /// Writes a transaction record and an event of its state, together. With `backup`, the
    /// retained-original record is written in the same database transaction; one that is recorded
    /// already becomes this transaction's (a write made anew retains its first copy again:
    /// `commit::retained_again`). With `written_operations`, those operations become `written` in it
    /// too.
    pub fn save_transaction(
        &self,
        record: &TransactionRecord,
        backup: Option<&BackupRecord>,
        written_operations: Option<&[String]>,
    ) -> Result<()> {
        let failed = |e: rusqlite::Error| Error::store("writing the journal", &e);
        let now = now_ms();
        let conn = self.conn();
        let tx = conn.unchecked_transaction().map_err(failed)?;
        tx.execute(
            "INSERT INTO transactions (id, batch_id, kind, path, state, record, created_ms, updated_ms)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8)
             ON CONFLICT (id) DO UPDATE SET state = excluded.state, record = excluded.record,
                 updated_ms = excluded.updated_ms",
            params![
                record.id,
                record.batch_id,
                record.kind,
                record.path,
                record.state.as_str(),
                to_json(record)?,
                record.created_ms,
                now
            ],
        )
        .map_err(failed)?;
        tx.execute(
            "INSERT INTO transaction_events (transaction_id, at_ms, state, detail) VALUES (?1, ?2, ?3, ?4)",
            params![record.id, now, record.state.as_str(), record.detail],
        )
        .map_err(failed)?;
        if let Some(backup) = backup {
            tx.execute(
                "INSERT INTO backups (id, transaction_id, batch_id, original_path, backup_path, sha256, size,
                     committed_sha256, state, created_ms)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10)
                 ON CONFLICT (id) DO UPDATE SET transaction_id = excluded.transaction_id,
                     committed_sha256 = excluded.committed_sha256, state = excluded.state",
                params![
                    backup.id,
                    backup.transaction_id,
                    backup.batch_id,
                    backup.original_path,
                    backup.backup_path,
                    backup.sha256,
                    i64::try_from(backup.size).unwrap_or(i64::MAX),
                    backup.committed_sha256,
                    backup.state,
                    backup.created_ms
                ],
            )
            .map_err(failed)?;
        }
        if let Some(ids) = written_operations {
            tx.execute(
                "UPDATE staged_ops SET state = 'written', transaction_id = ?1
                 WHERE state = 'staged' AND id IN (SELECT value FROM json_each(?2))",
                params![record.id, to_json(&ids)?],
            )
            .map_err(failed)?;
        }
        tx.commit().map_err(failed)
    }

    pub fn transaction(&self, id: &str) -> Result<Option<TransactionRecord>> {
        let text: Option<String> = self
            .conn()
            .query_row("SELECT record FROM transactions WHERE id = ?1", params![id], |row| {
                row.get(0)
            })
            .optional()
            .map_err(|e| Error::store("reading the journal", &e))?;
        text.map(|t| from_json(&t, "transaction")).transpose()
    }

    /// The replace-backup path that each of these transactions reserved, by transaction ID. One
    /// without a record, or without such a path, is left out.
    pub fn api_backups_of_ids(&self, ids: &[String]) -> Result<HashMap<String, String>> {
        let failed = |e: rusqlite::Error| Error::store("reading the journal", &e);
        let conn = self.conn();
        let mut statement = conn
            .prepare(
                "SELECT id, json_extract(record, '$.api_backup_path') FROM transactions
                 WHERE id IN (SELECT value FROM json_each(?1))",
            )
            .map_err(failed)?;
        let rows = statement
            .query_map(params![to_json(&ids)?], |row| {
                Ok((row.get::<_, String>(0)?, row.get::<_, Option<String>>(1)?))
            })
            .map_err(failed)?;
        let mut paths = HashMap::new();
        for row in rows {
            if let (id, Some(path)) = row.map_err(failed)? {
                paths.insert(id, path);
            }
        }
        Ok(paths)
    }

    /// The transactions that may have been interrupted, the oldest first.
    pub fn open_transactions(&self) -> Result<Vec<TransactionRecord>> {
        self.transactions_of(
            "SELECT record FROM transactions
             WHERE state IN ('PREPARING', 'PREPARED', 'COMMITTING', 'NEEDS_RECOVERY') ORDER BY created_ms, rowid",
        )
    }

    /// The transactions that wait for the user: `NEEDS_RECOVERY` and `CONFLICT`, the oldest
    /// first (SPEC.md §8.9 "show the Recovery view").
    pub fn transactions_for_review(&self) -> Result<Vec<TransactionRecord>> {
        self.transactions_of(
            "SELECT record FROM transactions WHERE state IN ('NEEDS_RECOVERY', 'CONFLICT')
             ORDER BY created_ms, rowid",
        )
    }

    /// The transactions that are open or wait for the user, the oldest first: what they refer to
    /// is evidence (SPEC.md §8.8: cleanup "can't remove evidence that an unresolved transaction
    /// needs").
    pub fn unsettled_transactions(&self) -> Result<Vec<TransactionRecord>> {
        self.transactions_of(
            "SELECT record FROM transactions
             WHERE state IN ('PREPARING', 'PREPARED', 'COMMITTING', 'NEEDS_RECOVERY', 'CONFLICT')
             ORDER BY created_ms, rowid",
        )
    }

    fn transactions_of(&self, sql: &'static str) -> Result<Vec<TransactionRecord>> {
        let failed = |e: rusqlite::Error| Error::store("reading the journal", &e);
        let conn = self.conn();
        let mut statement = conn.prepare(sql).map_err(failed)?;
        let rows = statement.query_map([], |row| row.get::<_, String>(0)).map_err(failed)?;
        let mut records = Vec::new();
        for row in rows {
            records.push(from_json(&row.map_err(failed)?, "transaction")?);
        }
        Ok(records)
    }

    /// Changes the state of a retained-original record (`retained`, `restored`, …).
    pub fn set_backup_state(&self, id: &str, state: &str) -> Result<()> {
        self.conn()
            .execute("UPDATE backups SET state = ?2 WHERE id = ?1", params![id, state])
            .map(|_| ())
            .map_err(|e| Error::store("updating a retained original", &e))
    }

    /// Records that a retained original is removed next, or moved to a later write's place
    /// (`Some`: when), or that this did not happen (`None`).
    ///
    /// The record of a removal is forced to the disk, and with it everything recorded before it
    /// (`synchronous=FULL` for this one commit: the log is written in order). Its file goes right
    /// after it, and a power cut must not then leave the records of before: a journal that a
    /// write's copy was for, or a record that offers the copy for a restore (SPEC.md §8.2).
    pub fn set_backup_removed(&self, id: &str, removed_ms: Option<i64>) -> Result<()> {
        let failed = |e: rusqlite::Error| Error::store("recording the removal of a retained original", &e);
        let conn = self.conn();
        let durable = removed_ms.is_some();
        if durable {
            conn.pragma_update(None, "synchronous", "FULL").map_err(failed)?;
        }
        let recorded = conn.execute(
            "UPDATE backups SET removed_ms = ?2 WHERE id = ?1",
            params![id, removed_ms],
        );
        if durable {
            conn.pragma_update(None, "synchronous", "NORMAL").map_err(failed)?;
        }
        recorded.map(|_| ()).map_err(failed)
    }

    /// The path of every retained copy that has a record.
    pub fn backup_paths(&self) -> Result<Vec<String>> {
        let failed = |e: rusqlite::Error| Error::store("reading the retained originals", &e);
        let conn = self.conn();
        let mut statement = conn.prepare("SELECT backup_path FROM backups").map_err(failed)?;
        let rows = statement.query_map([], |row| row.get::<_, String>(0)).map_err(failed)?;
        rows.collect::<std::result::Result<Vec<_>, _>>().map_err(failed)
    }

    /// What is retained by the records alone, in every folder: the photo, the batch and the size
    /// of each original that the user has not had removed.
    pub fn backup_sizes(&self) -> Result<Vec<(String, String, u64)>> {
        let failed = |e: rusqlite::Error| Error::store("reading the retained originals", &e);
        let conn = self.conn();
        let mut statement = conn
            .prepare("SELECT original_path, batch_id, size FROM backups WHERE removed_ms IS NULL")
            .map_err(failed)?;
        let rows = statement
            .query_map([], |row| {
                let size = u64::try_from(row.get::<_, i64>(2)?).unwrap_or(0);
                Ok((row.get(0)?, row.get(1)?, size))
            })
            .map_err(failed)?;
        rows.collect::<std::result::Result<Vec<_>, _>>().map_err(failed)
    }

    /// The states a transaction went through, in order, with what was noted at each.
    pub fn transaction_events(&self, id: &str) -> Result<Vec<(String, String)>> {
        let failed = |e: rusqlite::Error| Error::store("reading the journal", &e);
        let conn = self.conn();
        let mut statement = conn
            .prepare("SELECT state, COALESCE(detail, '') FROM transaction_events WHERE transaction_id = ?1 ORDER BY id")
            .map_err(failed)?;
        let rows = statement
            .query_map(params![id], |row| Ok((row.get(0)?, row.get(1)?)))
            .map_err(failed)?;
        rows.collect::<std::result::Result<Vec<_>, _>>().map_err(failed)
    }

    pub fn backup(&self, id: &str) -> Result<Option<BackupRecord>> {
        Ok(self.backups_where("id", id)?.into_iter().next())
    }

    /// The records of these retained originals, in the order they were made. An ID without a
    /// record is left out.
    pub fn backups_of_ids(&self, ids: &[String]) -> Result<Vec<BackupRecord>> {
        self.backups_where("ids", &to_json(&ids)?)
    }

    /// The retained originals of a batch, in the order they were made.
    pub fn backups_of_batch(&self, batch_id: &str) -> Result<Vec<BackupRecord>> {
        self.backups_where("batch_id", batch_id)
    }

    /// The retained original of the latest write of a photo that is still in effect (not
    /// restored), for "Restore last write". `None` when that original was removed (the user asked,
    /// or the settings kept no copy): an older one is not what the photo was before its latest write.
    pub fn last_write_backup(&self, path: &str) -> Result<Option<BackupRecord>> {
        Ok(self
            .latest_write_backup(path)?
            .filter(|backup| backup.removed_ms.is_none()))
    }

    /// The record of the copy that the latest write of a photo that is still in effect retained,
    /// also when the copy was removed since: when the settings keep no copy, or the user asked.
    pub fn latest_write_backup(&self, path: &str) -> Result<Option<BackupRecord>> {
        let id: Option<String> = self
            .conn()
            .query_row(
                "SELECT k.id FROM backups k JOIN batches b ON b.id = k.batch_id
                 WHERE k.original_path = ?1 AND k.state = 'retained' AND b.kind = 'write'
                 ORDER BY k.created_ms DESC, k.rowid DESC LIMIT 1",
                params![path],
                |row| row.get(0),
            )
            .optional()
            .map_err(|e| Error::store("reading the retained originals", &e))?;
        match id {
            Some(id) => self.backup(&id),
            None => Ok(None),
        }
    }

    /// A user batch, if it is known.
    pub fn batch(&self, batch_id: &str) -> Result<Option<BatchRecord>> {
        self.conn()
            .query_row(
                "SELECT kind, created_ms, finished_ms FROM batches WHERE id = ?1",
                params![batch_id],
                |row| {
                    Ok(BatchRecord {
                        kind: row.get(0)?,
                        created_ms: row.get(1)?,
                        finished: row.get::<_, Option<i64>>(2)?.is_some(),
                    })
                },
            )
            .optional()
            .map_err(|e| Error::store("reading the batches", &e))
    }

    /// Writes the record of a rename or move.
    pub fn save_move(&self, record: &MoveRecord) -> Result<()> {
        self.conn()
            .execute(
                "INSERT INTO moves (id, state, record, created_ms, updated_ms) VALUES (?1, ?2, ?3, ?4, ?5)
                 ON CONFLICT (id) DO UPDATE SET state = excluded.state, record = excluded.record,
                     updated_ms = excluded.updated_ms",
                params![
                    record.id,
                    record.state.as_str(),
                    to_json(record)?,
                    record.created_ms,
                    now_ms()
                ],
            )
            .map(|_| ())
            .map_err(|e| Error::store("recording the move of a photo", &e))
    }

    /// The renames and moves that are not at their end, the oldest first.
    pub fn open_moves(&self) -> Result<Vec<MoveRecord>> {
        let failed = |e: rusqlite::Error| Error::store("reading the moves of photos", &e);
        let conn = self.conn();
        let mut statement = conn
            .prepare("SELECT record FROM moves WHERE state IN ('open', 'recorded') ORDER BY created_ms, rowid")
            .map_err(failed)?;
        let rows = statement.query_map([], |row| row.get::<_, String>(0)).map_err(failed)?;
        let mut records = Vec::new();
        for row in rows {
            records.push(from_json(&row.map_err(failed)?, "move")?);
        }
        Ok(records)
    }

    /// Whether a rename or move that is not at its end is from or to this path.
    pub fn is_moving(&self, path: &str) -> Result<bool> {
        self.conn()
            .query_row(
                "SELECT EXISTS (SELECT 1 FROM moves WHERE state IN ('open', 'recorded')
                     AND ?1 IN (json_extract(record, '$.from'), json_extract(record, '$.to')))",
                params![path],
                |row| row.get(0),
            )
            .map_err(|e| Error::store("reading the moves of photos", &e))
    }

    /// The photo is in its new place: its staged operations, its retained originals and its
    /// transactions name that place from now on, and the move is `Recorded`, all or nothing. What
    /// the operations ask for stays as it was staged: where the photo is, is no part of it.
    pub fn photo_moved(&self, record: &mut MoveRecord) -> Result<()> {
        let failed = |e: rusqlite::Error| Error::store("recording the photo's new place", &e);
        let old = to_json(&record.spellings)?;
        let moved = MoveRecord {
            state: MoveState::Recorded,
            ..record.clone()
        };
        let conn = self.conn();
        let tx = conn.unchecked_transaction().map_err(failed)?;
        tx.execute(
            "UPDATE staged_ops SET path = ?1
             WHERE state = 'staged' AND path IN (SELECT value FROM json_each(?2))",
            params![moved.to, old],
        )
        .map_err(failed)?;
        tx.execute(
            "UPDATE backups SET original_path = ?1 WHERE original_path IN (SELECT value FROM json_each(?2))",
            params![moved.to, old],
        )
        .map_err(failed)?;
        tx.execute(
            "UPDATE transactions SET path = ?1, record = json_set(record, '$.path', ?1)
             WHERE path IN (SELECT value FROM json_each(?2))",
            params![moved.to, old],
        )
        .map_err(failed)?;
        // The views of the photo go with it; those of an earlier photo of that name are gone with it.
        tx.execute(
            "DELETE FROM views WHERE path = ?1 AND ?1 NOT IN (SELECT value FROM json_each(?2))",
            params![moved.to, old],
        )
        .map_err(failed)?;
        tx.execute(
            "INSERT INTO views (path, count)
                 SELECT ?1, total FROM
                     (SELECT sum(count) AS total FROM views WHERE path IN (SELECT value FROM json_each(?2)))
                 WHERE total IS NOT NULL
             ON CONFLICT (path) DO UPDATE SET count = excluded.count",
            params![moved.to, old],
        )
        .map_err(failed)?;
        tx.execute(
            "DELETE FROM views WHERE path IN (SELECT value FROM json_each(?2)) AND path <> ?1",
            params![moved.to, old],
        )
        .map_err(failed)?;
        tx.execute(
            "UPDATE moves SET state = ?2, record = ?3, updated_ms = ?4 WHERE id = ?1",
            params![moved.id, moved.state.as_str(), to_json(&moved)?, now_ms()],
        )
        .map_err(failed)?;
        tx.commit().map_err(failed)?;
        *record = moved;
        Ok(())
    }

    /// Counts one view of each of these photos (FPT's `FPTVIEWS`: shown as a result of a search), in one
    /// transaction. A photo that is named twice is counted twice.
    pub fn count_views(&self, paths: &[String]) -> Result<()> {
        let failed = |e: rusqlite::Error| Error::store("counting the views of the photos", &e);
        let conn = self.conn();
        let tx = conn.unchecked_transaction().map_err(failed)?;
        {
            let mut add = tx
                .prepare(
                    "INSERT INTO views (path, count) VALUES (?1, 1)
                     ON CONFLICT (path) DO UPDATE SET count = count + 1",
                )
                .map_err(failed)?;
            for path in paths {
                add.execute(params![path]).map_err(failed)?;
            }
        }
        tx.commit().map_err(failed)
    }

    /// How often each photo was viewed, by its path. A photo that is not there was never viewed.
    pub fn views(&self) -> Result<HashMap<String, u64>> {
        let failed = |e: rusqlite::Error| Error::store("reading the views of the photos", &e);
        let conn = self.conn();
        let mut statement = conn.prepare("SELECT path, count FROM views").map_err(failed)?;
        let rows = statement
            .query_map([], |row| Ok((row.get::<_, String>(0)?, row.get::<_, i64>(1)?)))
            .map_err(failed)?;
        let mut views = HashMap::new();
        for row in rows {
            let (path, count) = row.map_err(failed)?;
            views.insert(path, u64::try_from(count).unwrap_or(0));
        }
        Ok(views)
    }

    /// Sets the views of every photo back to zero (FPT's "FPTVIEWS=0"). How many photos had some.
    pub fn reset_views(&self) -> Result<usize> {
        self.conn()
            .execute("DELETE FROM views", [])
            .map_err(|e| Error::store("setting the view counts to zero", &e))
    }

    /// A retained original is at another place now.
    pub fn set_backup_path(&self, backup: &BackupRecord, path: &str) -> Result<()> {
        let failed = |e: rusqlite::Error| Error::store("recording the place of a retained original", &e);
        let conn = self.conn();
        let tx = conn.unchecked_transaction().map_err(failed)?;
        tx.execute(
            "UPDATE backups SET backup_path = ?2 WHERE id = ?1",
            params![backup.id, path],
        )
        .map_err(failed)?;
        tx.execute(
            "UPDATE transactions SET record = json_set(record, '$.backup_path', ?2)
             WHERE id = ?1 AND json_extract(record, '$.backup_path') = ?3",
            params![backup.transaction_id, path, backup.backup_path],
        )
        .map_err(failed)?;
        tx.commit().map_err(failed)
    }

    /// The photo that a Windows replace kept (of the transaction `id`, if that is recorded) is at
    /// another place now.
    pub fn set_api_backup_path(&self, id: &str, before: &str, path: &str) -> Result<()> {
        self.conn()
            .execute(
                "UPDATE transactions SET record = json_set(record, '$.api_backup_path', ?2)
                 WHERE id = ?1 AND json_extract(record, '$.api_backup_path') = ?3",
                params![id, path, before],
            )
            .map(|_| ())
            .map_err(|e| Error::store("recording the place of a replaced photo", &e))
    }

    /// The folders that the records name, as they are spelled there: of the photos that have staged
    /// operations, retained originals or transactions.
    pub fn recorded_folders(&self) -> Result<Vec<PathBuf>> {
        let failed = |e: rusqlite::Error| Error::store("reading the recorded folders", &e);
        let conn = self.conn();
        let mut statement = conn
            .prepare(
                "SELECT path FROM staged_ops WHERE state = 'staged' UNION SELECT original_path FROM backups
                 UNION SELECT path FROM transactions",
            )
            .map_err(failed)?;
        let rows = statement.query_map([], |row| row.get::<_, String>(0)).map_err(failed)?;
        let mut folders = std::collections::BTreeSet::new();
        for row in rows {
            if let Some(folder) = Path::new(&row.map_err(failed)?).parent() {
                folders.insert(folder.to_path_buf());
            }
        }
        Ok(folders.into_iter().collect())
    }

    /// How many staged operations there are of the photo with these spellings.
    pub fn staged_count_of(&self, spellings: &[String]) -> Result<usize> {
        self.conn()
            .query_row(
                "SELECT COUNT(*) FROM staged_ops
                 WHERE state = 'staged' AND path IN (SELECT value FROM json_each(?1))",
                params![to_json(&spellings)?],
                |row| row.get::<_, i64>(0),
            )
            .map(|count| usize::try_from(count).unwrap_or(0))
            .map_err(|e| Error::store("counting the staged edits", &e))
    }

    /// The retained originals of the photo with these spellings that the user has not had removed,
    /// in the order they were made.
    pub fn backups_of_photo(&self, spellings: &[String]) -> Result<Vec<BackupRecord>> {
        let mut found = self.backups_where("photos", &to_json(&spellings)?)?;
        found.retain(|backup| backup.removed_ms.is_none());
        Ok(found)
    }

    fn backups_where(&self, column: &str, value: &str) -> Result<Vec<BackupRecord>> {
        let failed = |e: rusqlite::Error| Error::store("reading the retained originals", &e);
        // Four fixed statements: no SQL text is ever built from a value.
        let sql = match column {
            "photos" => {
                "SELECT id, transaction_id, batch_id, original_path, backup_path, sha256, size, committed_sha256, state,
                        created_ms, removed_ms FROM backups WHERE original_path IN (SELECT value FROM json_each(?1))
                 ORDER BY created_ms, rowid"
            }
            "id" => {
                "SELECT id, transaction_id, batch_id, original_path, backup_path, sha256, size, committed_sha256, state,
                        created_ms, removed_ms FROM backups WHERE id = ?1 ORDER BY created_ms, rowid"
            }
            "ids" => {
                "SELECT id, transaction_id, batch_id, original_path, backup_path, sha256, size, committed_sha256, state,
                        created_ms, removed_ms FROM backups WHERE id IN (SELECT value FROM json_each(?1))
                 ORDER BY created_ms, rowid"
            }
            _ => {
                "SELECT id, transaction_id, batch_id, original_path, backup_path, sha256, size, committed_sha256, state,
                        created_ms, removed_ms FROM backups WHERE batch_id = ?1 ORDER BY created_ms, rowid"
            }
        };
        let conn = self.conn();
        let mut statement = conn.prepare(sql).map_err(failed)?;
        let rows = statement
            .query_map(params![value], |row| {
                Ok(BackupRecord {
                    id: row.get(0)?,
                    transaction_id: row.get(1)?,
                    batch_id: row.get(2)?,
                    original_path: row.get(3)?,
                    backup_path: row.get(4)?,
                    sha256: row.get(5)?,
                    size: u64::try_from(row.get::<_, i64>(6)?).unwrap_or(0),
                    committed_sha256: row.get(7)?,
                    state: row.get(8)?,
                    created_ms: row.get(9)?,
                    removed_ms: row.get(10)?,
                })
            })
            .map_err(failed)?;
        rows.collect::<std::result::Result<Vec<_>, _>>().map_err(failed)
    }
}

/// The application data folder of the current user (SPEC.md §8.3): local
/// application data, never a roaming profile.
///
/// - Windows: `%LOCALAPPDATA%\FastTagger`
/// - macOS: `~/Library/Application Support/FastTagger`
/// - elsewhere: `$XDG_DATA_HOME/fasttagger`, or `~/.local/share/fasttagger`
pub fn default_data_dir() -> Result<PathBuf> {
    let var = |name: &str| std::env::var_os(name).filter(|v| !v.is_empty()).map(PathBuf::from);
    let found = if cfg!(windows) {
        var("LOCALAPPDATA").map(|base| base.join("FastTagger"))
    } else if cfg!(target_os = "macos") {
        var("HOME").map(|home| home.join("Library").join("Application Support").join("FastTagger"))
    } else {
        var("XDG_DATA_HOME")
            .filter(|base| base.is_absolute())
            .or_else(|| var("HOME").map(|home| home.join(".local").join("share")))
            .map(|base| base.join("fasttagger"))
    };
    found.filter(|dir| dir.is_absolute()).ok_or_else(|| {
        Error::new(
            crate::model::ErrorKind::Store,
            "the user's application data folder could not be determined",
        )
    })
}

/// Why the store and the writer locks cannot be kept in `data_dir` (SPEC.md §8.3, §14.1); `None`
/// when they can, as far as the system says it without a file being made ([`prepare`] asks the
/// rest). Programs on other computers must not reach them: SQLite's write-ahead log and the locks
/// work on one computer only, and SQLite itself does not notice a share. And the file system must
/// have permissions. The folder, the lock folder and the database are each asked, because each may be a
/// link to, or a mount of, another place; for one that does not exist yet, the folder that it
/// would be made in is asked. Nothing is created.
pub fn unsuitable(data_dir: &Path) -> Result<Option<String>> {
    for place in [data_dir, &data_dir.join(LOCK_FOLDER), &data_dir.join(DATABASE_FILE)] {
        if let Some(why) = unsuitable_place(place)? {
            return Ok(Some(refusal(data_dir, &why)));
        }
    }
    Ok(None)
}

fn refusal(data_dir: &Path, why: &str) -> String {
    format!(
        "FastTagger cannot keep its own data in {}, so nothing can be staged or written: {why}",
        data_dir.display()
    )
}

/// Makes `data_dir` and an empty, protected database in it, unless they are there. Says why the
/// store cannot be kept there; then everything that was made here is removed again.
pub fn prepare(data_dir: &Path) -> Result<Option<String>> {
    prepare_with(data_dir, DATABASE_FILE, unsuitable, protect)
}

/// [`prepare`] for one of FastTagger's own files. `unsuitable` is asked before anything is made,
/// and `protect` (which is [`protect`]; a test says it itself) of the file, while it is empty or
/// as it was found: not every file system without permissions is known by its type.
pub(crate) fn prepare_with(
    data_dir: &Path,
    file: &str,
    unsuitable: impl Fn(&Path) -> Result<Option<String>>,
    protect: impl Fn(&Path) -> Result<Option<String>>,
) -> Result<Option<String>> {
    if let Some(why) = unsuitable(data_dir)? {
        return Ok(Some(why));
    }
    let missing: Vec<&Path> = data_dir
        .ancestors()
        .take_while(|dir| {
            !dir.as_os_str().is_empty()
                && std::fs::symlink_metadata(dir).is_err_and(|e| e.kind() == std::io::ErrorKind::NotFound)
        })
        .collect();
    let path = data_dir.join(file);
    let answer = (|| {
        create_private_dir(data_dir)?;
        // Again, now that the folder itself can be asked and not only the one it was made in.
        if let Some(why) = unsuitable(data_dir)? {
            return Ok(Some(why));
        }
        let mut options = std::fs::OpenOptions::new();
        options.write(true).create_new(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt;
            options.mode(0o600);
        }
        let made = match options.open(&path) {
            Ok(_) => true,
            Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => false,
            Err(e) => return Err(Error::io("making the store", &path, &e)),
        };
        let open_to_others = protect(&path);
        if made && !matches!(open_to_others, Ok(None)) {
            // Empty, and made by this call.
            let _ = std::fs::remove_file(&path);
        }
        Ok(open_to_others?.map(|why| refusal(data_dir, &why)))
    })();
    if !matches!(answer, Ok(None)) {
        for dir in missing {
            // Only an empty folder is removed.
            let _ = std::fs::remove_dir(dir);
        }
    }
    answer
}

/// Why `place`, or the folder that it would be made in, is not of this computer alone or has no
/// permissions.
pub(crate) fn unsuitable_place(place: &Path) -> Result<Option<String>> {
    for existing in place.ancestors() {
        let existing = match existing.as_os_str().is_empty() {
            true => Path::new("."),
            false => existing,
        };
        match std::fs::symlink_metadata(existing) {
            Ok(_) => {}
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => continue,
            Err(e) => return Err(Error::io("examining the application data folder", existing, &e)),
        }
        // A link that leads nowhere is an error here: what it names could be made anywhere.
        let system = crate::fsops::filesystem(existing)?;
        return Ok(system.shared.or_else(|| {
            (!system.permissions).then(|| {
                format!(
                    "this folder cannot be protected from other users, because its file system ({}) has no permissions",
                    system.kind
                )
            })
        }));
    }
    Ok(None)
}

/// Creates `dir` (and its parents) so that only the current user can enter it (SPEC.md §14.1).
///
/// On Windows a new folder takes the access control list of the folder that it is made in. In
/// the application data folder that is the user's own list (the user's profile is open to the
/// user, the system and the administrators only). Next to photos it is the photos' list: who
/// may read the photos may read what FastTagger keeps of them, and each retained original is
/// then given the list of its photo (`fsops::copy_attributes`).
pub fn create_private_dir(dir: &Path) -> Result<()> {
    let mut builder = std::fs::DirBuilder::new();
    builder.recursive(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::DirBuilderExt;
        builder.mode(0o700);
    }
    builder
        .create(dir)
        .map_err(|e| Error::io("creating the application data folder", dir, &e))
}

/// Closes one of FastTagger's own files to other users. Why it is not closed, as the end of a
/// sentence: a file system without permissions refuses the request, or takes it and does not keep
/// it.
#[cfg(unix)]
pub(crate) fn protect(path: &Path) -> Result<Option<String>> {
    use std::os::unix::fs::PermissionsExt;
    if let Err(e) = std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o600)) {
        return Ok(Some(format!(
            "{} cannot be protected from other users ({e})",
            path.display()
        )));
    }
    let meta = std::fs::metadata(path).map_err(|e| Error::io("examining the store", path, &e))?;
    let open = meta.permissions().mode() & 0o077;
    Ok((open != 0).then(|| {
        format!(
            "{} cannot be protected from other users, because this file system did not keep the permissions it was given (others have {open:03o})",
            path.display()
        )
    }))
}

/// On Windows the file takes the access control list of its folder (`create_private_dir`), and
/// whether the volume has such lists was asked before (`unsuitable_place`).
#[cfg(not(unix))]
pub(crate) fn protect(_path: &Path) -> Result<Option<String>> {
    Ok(None)
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn a_new_store_uses_wal_and_survives_reopening() {
        let dir = tempfile::tempdir().unwrap();
        let data = dir.path().join("nested").join("data");
        {
            let store = Store::open(&data).unwrap();
            assert_eq!(store.journal_mode().unwrap(), "wal");
            assert_eq!(store.schema_version().unwrap(), SCHEMA_VERSION);
            assert_eq!(store.quick_check().unwrap(), "ok");
            store.set_setting("ui.theme", &json!("dark"), "user").unwrap();
            store.set_setting("ui.theme", &json!("light"), "user").unwrap();
        }
        let store = Store::open(&data).unwrap();
        assert_eq!(
            store.setting("ui.theme").unwrap(),
            Some((json!("light"), "user".to_string()))
        );
        assert_eq!(store.setting("missing").unwrap(), None);
    }

    #[cfg(unix)]
    #[test]
    fn the_store_is_private_to_the_user() {
        use std::os::unix::fs::PermissionsExt;
        let dir = tempfile::tempdir().unwrap();
        let data = dir.path().join("data");
        let store = Store::open(&data).unwrap();
        assert_eq!(std::fs::metadata(&data).unwrap().permissions().mode() & 0o777, 0o700);
        assert_eq!(
            std::fs::metadata(store.path()).unwrap().permissions().mode() & 0o777,
            0o600
        );
    }

    #[test]
    fn a_store_from_a_newer_build_is_refused_unchanged() {
        let dir = tempfile::tempdir().unwrap();
        {
            let store = Store::open(dir.path()).unwrap();
            store.conn().pragma_update(None, "user_version", 99).unwrap();
        }
        let e = Store::open(dir.path()).err().unwrap();
        assert_eq!(e.kind, crate::model::ErrorKind::Store);
        let conn = Connection::open(dir.path().join(DATABASE_FILE)).unwrap();
        let version: i64 = conn.pragma_query_value(None, "user_version", |r| r.get(0)).unwrap();
        assert_eq!(version, 99);
    }

    /// A store of the schema before retained originals could be removed is taken to the present
    /// one with every record as it was: nothing counts as removed.
    #[test]
    fn a_store_from_before_the_removal_of_originals_keeps_its_records() {
        let dir = tempfile::tempdir().unwrap();
        {
            let conn = Connection::open(dir.path().join(DATABASE_FILE)).unwrap();
            conn.execute_batch(SCHEMA_V1).unwrap();
            conn.execute_batch(SCHEMA_V2).unwrap();
            conn.pragma_update(None, "user_version", 2).unwrap();
            conn.execute_batch(
                "INSERT INTO batches (id, kind, created_ms, finished_ms) VALUES ('batch', 'write', 7, 8);
                 INSERT INTO backups VALUES
                     ('one', 'tx', 'batch', '/photos/a.jpg', '/photos/.fasttagger/originals/batch/one.jpg',
                      'hash', 5, 'committed', 'retained', 9);",
            )
            .unwrap();
        }
        let store = Store::open(dir.path()).unwrap();
        assert_eq!(store.schema_version().unwrap(), SCHEMA_VERSION);
        let kept = store.backup("one").unwrap().unwrap();
        assert_eq!((kept.size, kept.state.as_str(), kept.removed_ms), (5, "retained", None));
        assert_eq!(store.last_write_backup("/photos/a.jpg").unwrap(), Some(kept));
        assert_eq!(
            store.batch("batch").unwrap(),
            Some(BatchRecord {
                kind: "write".to_string(),
                created_ms: 7,
                finished: true
            })
        );
        assert_eq!(store.batch("another").unwrap(), None);

        // Asked to be removed: it is not offered any more, and it does not count as retained.
        assert_eq!(store.backup_sizes().unwrap().len(), 1);
        store.set_backup_removed("one", Some(11)).unwrap();
        assert_eq!(store.last_write_backup("/photos/a.jpg").unwrap(), None);
        assert!(store.backup_sizes().unwrap().is_empty());
        assert_eq!(store.backups_of_ids(&["one".into(), "two".into()]).unwrap().len(), 1);
        // The record of the removal alone was forced to the disk: the store works as before (1 is
        // NORMAL).
        let synchronous: i64 = store
            .conn()
            .pragma_query_value(None, "synchronous", |row| row.get(0))
            .unwrap();
        assert_eq!(synchronous, 1);
        store.set_backup_removed("one", None).unwrap();
        assert!(store.last_write_backup("/photos/a.jpg").unwrap().is_some());
    }

    #[test]
    fn only_the_ten_latest_folders_are_remembered() {
        let dir = tempfile::tempdir().unwrap();
        let store = Store::open(dir.path()).unwrap();
        let one = |name: &str| vec![Path::new("/photos").join(name)];
        for i in 0..12 {
            store.touch_recent_folders(&one(&format!("{i:02}"))).unwrap();
        }
        store.touch_recent_folders(&one("05")).unwrap();
        let folders = store.recent_folders().unwrap();
        assert_eq!(folders.len(), 10);
        assert_eq!(folders[0], one("05"));
        assert_eq!(folders[1], one("11"));
        assert!(!folders.contains(&one("00")));
        // Several that were opened together are one choice, whatever their names.
        let several = vec![PathBuf::from("/photos/a, \"b\""), PathBuf::from("/photos/[c]")];
        store.touch_recent_folders(&several).unwrap();
        store.touch_recent_folders(&one("[c]")).unwrap();
        store.touch_recent_folders(&[]).unwrap();
        let folders = store.recent_folders().unwrap();
        assert_eq!(folders[..3], [one("[c]"), several, one("05")]);
        assert_eq!(folders.len(), 10);
    }

    #[test]
    fn two_connections_share_one_store() {
        let dir = tempfile::tempdir().unwrap();
        let a = Store::open(dir.path()).unwrap();
        let b = Store::open(dir.path()).unwrap();
        let (own, other) = (a.data_version().unwrap(), b.data_version().unwrap());
        a.set_setting("k", &json!(1), "user").unwrap();
        assert_eq!(b.setting("k").unwrap().map(|(v, _)| v), Some(json!(1)));
        // The one that did not make the change is told that there is one; a connection's own
        // changes say nothing, and reading changes nothing.
        assert_eq!(a.data_version().unwrap(), own);
        let seen = b.data_version().unwrap();
        assert_ne!(seen, other);
        assert_eq!(b.data_version().unwrap(), seen);
        // A change among the photos that no other record shows is told too, each time.
        for _ in 0..2 {
            let seen = b.data_version().unwrap();
            a.note_disk_change("put_back").unwrap();
            assert_ne!(b.data_version().unwrap(), seen);
        }
    }

    fn operation(id: &str) -> StagedOperation {
        StagedOperation {
            id: id.to_string(),
            action_id: "one action".to_string(),
            path: "/photos/a.jpg".to_string(),
            field_id: "keywords".to_string(),
            field_label: "Keywords".to_string(),
            field_fingerprint: "f".to_string(),
            library_fingerprint: None,
            action: EditAction::Append(vec!["new".to_string()]),
            before: FieldValue::Missing,
            expected: FieldValue::List(vec!["new".to_string()]),
            source: VerifiedRevision {
                identity: crate::model::FileIdentity {
                    volume: 1,
                    file: 2,
                    links: 1,
                    size: 3,
                    mtime_ns: 4,
                    mode: 0o644,
                    regular: true,
                },
                sha256: "0".repeat(64),
            },
            staged_by: StagedBy::Window,
            created_ms: 5,
            seq: 0,
        }
    }

    /// A store from before the view counts has none, and counts from then on (FPT's view counts,
    /// SPEC.md §3.2).
    #[test]
    fn views_are_counted_kept_and_set_back_to_zero() {
        let dir = tempfile::tempdir().unwrap();
        {
            let conn = Connection::open(dir.path().join(DATABASE_FILE)).unwrap();
            for schema in &MIGRATIONS[..5] {
                conn.execute_batch(schema).unwrap();
            }
            conn.pragma_update(None, "user_version", 5).unwrap();
            conn.execute_batch("INSERT INTO recent_folders VALUES ('/photos', 7);")
                .unwrap();
        }
        let store = Store::open(dir.path()).unwrap();
        assert_eq!(store.schema_version().unwrap(), SCHEMA_VERSION);
        assert_eq!(store.recent_folders().unwrap(), [[PathBuf::from("/photos")]]);
        assert!(store.views().unwrap().is_empty());
        let (a, b) = ("/photos/a.jpg".to_string(), "/photos/b.jpg".to_string());
        store.count_views(&[a.clone(), b.clone()]).unwrap();
        store.count_views(std::slice::from_ref(&a)).unwrap();
        drop(store);
        // Another FastTagger, or the next start, has the same counts.
        let store = Store::open(dir.path()).unwrap();
        let views = store.views().unwrap();
        assert_eq!((views[&a], views[&b], views.len()), (2, 1, 2));
        assert_eq!(store.reset_views().unwrap(), 2);
        assert!(store.views().unwrap().is_empty());
        assert_eq!(store.reset_views().unwrap(), 0);
    }

    /// What was staged before the store kept who did it was staged in the window.
    #[test]
    fn who_staged_an_operation_is_kept_and_older_ones_are_of_the_window() {
        let dir = tempfile::tempdir().unwrap();
        {
            let conn = Connection::open(dir.path().join(DATABASE_FILE)).unwrap();
            for schema in &MIGRATIONS[..4] {
                conn.execute_batch(schema).unwrap();
            }
            conn.pragma_update(None, "user_version", 4).unwrap();
            let old = operation("old");
            conn.execute(
                "INSERT INTO staged_ops (id, action_id, path, field_id, field_label, field_fingerprint, action,
                     before_value, expected, source, state, created_ms)
                 VALUES ('old', 'a', '/photos/a.jpg', 'keywords', 'Keywords', 'f', ?1, ?2, ?3, ?4, 'staged', 5)",
                params![
                    to_json(&old.action).unwrap(),
                    to_json(&old.before).unwrap(),
                    to_json(&old.expected).unwrap(),
                    to_json(&old.source).unwrap()
                ],
            )
            .unwrap();
        }
        let store = Store::open(dir.path()).unwrap();
        let ways = [
            StagedBy::Window,
            StagedBy::CommandLine,
            StagedBy::Agent("claude-code".to_string()),
        ];
        let new = ways.iter().enumerate().map(|(place, by)| StagedOperation {
            staged_by: by.clone(),
            ..operation(&place.to_string())
        });
        store.stage(&new.collect::<Vec<_>>()).unwrap();
        let staged = store.staged().unwrap();
        let by: Vec<&StagedBy> = staged.iter().map(|op| &op.staged_by).collect();
        assert_eq!(by, [&StagedBy::Window, &ways[0], &ways[1], &ways[2]]);
        // A caller reads it as a code, and a name that may be anything.
        assert_eq!(json!(by[0]), json!({"by": "window"}));
        assert_eq!(json!(by[3]), json!({"by": "agent", "name": "claude-code"}));
    }

    /// SPEC.md §14.1: a stand-in for a file system that takes the request for permissions and does
    /// not keep it.
    #[test]
    fn a_place_that_does_not_keep_permissions_is_refused_and_nothing_is_left_there() {
        let dir = tempfile::tempdir().unwrap();
        let data = dir.path().join("new").join("data");
        let silent = |data: &Path| {
            prepare_with(data, DATABASE_FILE, unsuitable, |path| {
                assert_eq!(std::fs::metadata(path).unwrap().len(), 0, "nothing is written before");
                Ok(Some("not kept".to_string()))
            })
        };
        for _ in 0..2 {
            let why = silent(&data).unwrap().expect("a refusal");
            assert!(why.contains("nothing can be staged or written: not kept"), "{why}");
            assert!(why.contains(&data.display().to_string()), "{why}");
            assert!(!dir.path().join("new").exists(), "nothing is left");
        }
        // A folder, and a file, that were there stay.
        create_private_dir(&data).unwrap();
        assert!(silent(&data).unwrap().is_some());
        assert_eq!(std::fs::read_dir(&data).unwrap().count(), 0);
        std::fs::write(data.join(DATABASE_FILE), b"").unwrap();
        assert!(silent(&data).unwrap().is_some());
        assert!(data.join(DATABASE_FILE).exists());
        let failed = prepare_with(&dir.path().join("other"), DATABASE_FILE, unsuitable, |_| {
            Err(Error::internal("it cannot be asked"))
        });
        assert!(failed.is_err() && !dir.path().join("other").exists());

        assert_eq!(prepare(&data).unwrap(), None);
        assert!(Store::open(&data).is_ok());
    }

    #[cfg(unix)]
    #[test]
    fn a_file_is_closed_to_others_or_the_reason_is_given() {
        use std::os::unix::fs::PermissionsExt;
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("file");
        std::fs::write(&file, b"").unwrap();
        std::fs::set_permissions(&file, std::fs::Permissions::from_mode(0o666)).unwrap();
        assert_eq!(protect(&file).unwrap(), None);
        assert_eq!(std::fs::metadata(&file).unwrap().permissions().mode() & 0o777, 0o600);
        // A place that refuses the request.
        #[cfg(target_os = "linux")]
        {
            let why = protect(Path::new("/proc/version")).unwrap().expect("a reason");
            assert!(why.contains("cannot be protected"), "{why}");
        }
    }

    /// SPEC.md §8.3 "Journal location". `/proc` is a place that Linux does not vouch for.
    #[cfg(target_os = "linux")]
    #[test]
    fn a_store_is_refused_where_the_system_does_not_rule_out_other_computers() {
        let refused = |data: &Path| {
            let e = Store::open(data).err().expect("the store is refused");
            assert_eq!(e.kind, crate::model::ErrorKind::Store, "{}", e.message);
            assert!(e.message.contains("does not say"), "{}", e.message);
            assert!(e.message.contains(&data.display().to_string()), "{}", e.message);
        };
        refused(Path::new("/proc"));
        refused(Path::new("/proc/no such folder/data"));

        // The data folder may be anywhere: what is in it, or what leads to it, decides too.
        // These folders can be written, so a missing check would leave a database.
        let dir = tempfile::tempdir().unwrap();
        let link = |to: &Path, at: &Path| std::os::unix::fs::symlink(to, at);
        link(Path::new("/proc"), &dir.path().join("linked")).unwrap();
        refused(&dir.path().join("linked"));
        refused(&dir.path().join("linked").join("data"));

        let locks = dir.path().join("a");
        create_private_dir(&locks).unwrap();
        link(Path::new("/proc"), &locks.join(LOCK_FOLDER)).unwrap();
        refused(&locks);
        assert_eq!(std::fs::read_dir(&locks).unwrap().count(), 1, "no database was made");

        let database = dir.path().join("b");
        create_private_dir(&database).unwrap();
        link(Path::new("/proc/version"), &database.join(DATABASE_FILE)).unwrap();
        refused(&database);

        // A link that leads nowhere yet: the database would be made at its other end.
        let nowhere = dir.path().join("c");
        create_private_dir(&nowhere).unwrap();
        let target = dir.path().join("target");
        link(&target, &nowhere.join(DATABASE_FILE)).unwrap();
        assert!(Store::open(&nowhere).is_err());
        assert!(!target.exists());
    }

    /// SPEC.md §3.7: "A failed staging write is never acknowledged: the edit stays in the editor,
    /// visibly unsaved, and can be tried again." Here the store cannot be written because another
    /// connection holds it.
    #[test]
    fn a_staging_that_cannot_be_persisted_is_an_error_stores_nothing_and_can_be_tried_again() {
        let dir = tempfile::tempdir().unwrap();
        let holder = Store::open(dir.path()).unwrap();
        let store = Store::open(dir.path()).unwrap();
        // This test does not wait the ten seconds that the application waits for the store.
        store.conn().busy_timeout(Duration::from_millis(50)).unwrap();
        let operations = [operation("first"), operation("second")];

        holder.conn().execute_batch("BEGIN IMMEDIATE").unwrap();
        let failed = store.stage(&operations).unwrap_err();
        assert_eq!(failed.kind, crate::model::ErrorKind::Store);
        assert!(
            failed.message.contains("recording the staged edits"),
            "{}",
            failed.message
        );
        // Nothing of the action is there: not for this connection, and not for the other one
        // once it is done.
        assert_eq!(store.staged_count().unwrap(), 0);
        holder.conn().execute_batch("COMMIT").unwrap();
        assert!(holder.staged().unwrap().is_empty());

        // The same request again, once the store can be written: all of it is persisted.
        assert_eq!(store.stage(&operations).unwrap(), 2);
        let staged = holder.staged().unwrap();
        let ids: Vec<&str> = staged.iter().map(|op| op.id.as_str()).collect();
        assert_eq!(ids, ["first", "second"]);
        assert_eq!(staged[0].expected, operations[0].expected);
    }
}
