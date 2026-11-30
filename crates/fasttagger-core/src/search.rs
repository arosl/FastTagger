//! The search index and FPT's search (FPT's repositories and Search Metadata, SPEC.md §3.2, §15).
//!
//! - [`Index`]: a SQLite database of the fields of the photos of the chosen folders. It is made by
//!   reading the photos again whenever it is out of date, and it can be thrown away: nothing is
//!   kept in it that is not in the photos (SPEC.md §15, and §8.1: "The database is separate from any
//!   search index").
//! - [`Updater`]: the thread that brings the index up to date.
//! - [`Search`]: what is searched for, as rows of fields, in FPT's grammar.
//!
//! The index holds the value of each field as the Metadata panel shows it: that of its first tag.
//! Only the head of a photo is read, up to its first scan (of a PNG everything but the data of its
//! picture, of a HEIC its tables and its metadata); the whole file is never read for a search (SPEC.md §11.1).

use crate::commit::{WORK_FOLDER, read_head};
use crate::keywords::Library;
use crate::model::{Error, ErrorKind, FieldValue, Result};
use crate::plan::{self, FieldDefinition};
use crate::thumbs::{is_photo_name, lightweight_revision, natural_order};
use crate::{native, store};
use rusqlite::{Connection, OptionalExtension, TransactionBehavior, params};
use serde::{Deserialize, Serialize};
use std::cmp::Ordering;
use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering as Order};
use std::time::{Duration, Instant};

/// The index file, in the application data folder.
pub const INDEX_FILE: &str = "search.sqlite3";
/// The schema of the index. An index with another one is made anew.
const INDEX_SCHEMA: i64 = 1;
/// How many photos are read between two commits of an update. A cancel keeps what is committed.
const COMMIT_EVERY: usize = 200;

const SCHEMA: &str = "
CREATE TABLE photos (
    path     TEXT PRIMARY KEY,
    folder   TEXT NOT NULL,
    size     INTEGER NOT NULL,
    mtime_ns INTEGER NOT NULL,
    fields   TEXT,              -- JSON: one FieldValue per field; NULL when the photo could not be read
    problem  TEXT               -- why it could not be read
) STRICT;
CREATE INDEX photos_by_folder ON photos (folder);
CREATE TABLE meta (
    key   TEXT PRIMARY KEY,
    value TEXT NOT NULL
) STRICT;
";

/// A field of the index: where its value comes from. A change of the tags makes the index read
/// every photo again (FPT, search guide "Some Notes").
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
struct IndexedField {
    id: String,
    tags: Vec<String>,
}

impl IndexedField {
    fn of(fields: &[FieldDefinition]) -> Vec<IndexedField> {
        fields
            .iter()
            .map(|field| IndexedField {
                id: field.id.clone(),
                tags: field.tags.clone(),
            })
            .collect()
    }
}

/// What there is to say about the index.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize)]
pub struct IndexStatus {
    /// The photos in the index.
    pub photos: usize,
    /// The photos in the index that could not be read.
    pub unreadable: usize,
    /// When the last update ended, in milliseconds since the Unix epoch. `None` before the first.
    pub updated_ms: Option<i64>,
    /// The fields changed since the index was made: an update reads every photo again.
    pub out_of_date: bool,
}

/// Why one photo or one folder is not in the index as it should be.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Problem {
    pub path: String,
    pub reason: String,
}

/// What an update did.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize)]
pub struct UpdateReport {
    /// The photos in the index now.
    pub photos: usize,
    /// The photos that were new or changed and were read.
    pub read: usize,
    /// The photos that were in the index and are not in the folders any more.
    pub removed: usize,
    /// The photos that could not be read (the first of them).
    pub unreadable: Vec<Problem>,
    /// How many photos could not be read.
    pub unreadable_count: usize,
    /// Links, and files whose names are not Unicode: they are not photos of the index.
    pub skipped: usize,
    /// The folders that could not be listed. The photos that the index has in them stay in it.
    pub folders: Vec<Problem>,
    /// The user stopped the update: what was read is kept, and the next update goes on.
    pub cancelled: bool,
    pub elapsed_ms: u64,
}

/// Where a running update is.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize)]
pub struct UpdateProgress {
    /// The photos that were found so far.
    pub found: usize,
    /// The photos of them that were read.
    pub read: usize,
    /// The folder that is being read.
    pub folder: String,
}

/// What an update reports.
#[derive(Debug)]
pub enum UpdateEvent {
    Progress(UpdateProgress),
    Finished(Result<UpdateReport>),
}

/// How many problems a report lists.
const LISTED_PROBLEMS: usize = 100;

/// The search index of one data folder.
pub struct Index {
    conn: Connection,
}

impl Index {
    /// Opens the index in `data_dir`, and makes an empty one when there is none, when it has
    /// another schema or when the file is damaged (the index holds nothing that is not in the
    /// photos).
    pub fn open(data_dir: &Path) -> Result<Index> {
        if let Some(why) = store::prepare_with(data_dir, INDEX_FILE, store::unsuitable, store::protect)? {
            return Err(Error::new(ErrorKind::Store, why).at(data_dir));
        }
        let path = data_dir.join(INDEX_FILE);
        match Index::open_file(&path) {
            Ok(index) => Ok(index),
            Err(e) if is_damaged(&e) => {
                for suffix in ["", "-wal", "-shm"] {
                    let _ = std::fs::remove_file(data_dir.join(format!("{INDEX_FILE}{suffix}")));
                }
                // The folder and the file are closed to others as they were.
                if let Some(why) = store::prepare_with(data_dir, INDEX_FILE, store::unsuitable, store::protect)? {
                    return Err(Error::new(ErrorKind::Store, why).at(data_dir));
                }
                Index::open_file(&path).map_err(|e| Error::store("opening the search index", &e).at(&path))
            }
            Err(e) => Err(Error::store("opening the search index", &e).at(&path)),
        }
    }

    fn open_file(path: &Path) -> std::result::Result<Index, rusqlite::Error> {
        let mut conn = Connection::open(path)?;
        conn.busy_timeout(Duration::from_secs(10))?;
        conn.pragma_update_and_check(None, "journal_mode", "WAL", |row| row.get::<_, String>(0))?;
        conn.pragma_update(None, "synchronous", "NORMAL")?;
        let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
        let version: i64 = tx.pragma_query_value(None, "user_version", |row| row.get(0))?;
        if version != INDEX_SCHEMA {
            tx.execute_batch("DROP TABLE IF EXISTS photos; DROP TABLE IF EXISTS meta;")?;
            tx.execute_batch(SCHEMA)?;
            tx.pragma_update(None, "user_version", INDEX_SCHEMA)?;
        }
        tx.commit()?;
        Ok(Index { conn })
    }

    /// What the index holds now, for these fields.
    pub fn status(&self, fields: &[FieldDefinition]) -> Result<IndexStatus> {
        let failed = |e: rusqlite::Error| Error::store("reading the search index", &e);
        let (photos, unreadable): (i64, i64) = self
            .conn
            .query_row(
                "SELECT count(*), count(*) FILTER (WHERE fields IS NULL) FROM photos",
                [],
                |row| Ok((row.get(0)?, row.get(1)?)),
            )
            .map_err(failed)?;
        let updated_ms = match self.meta("updated_ms")? {
            Some(text) => text.parse().ok(),
            None => None,
        };
        Ok(IndexStatus {
            photos: usize::try_from(photos).unwrap_or(0),
            unreadable: usize::try_from(unreadable).unwrap_or(0),
            updated_ms,
            out_of_date: photos > 0 && self.indexed_fields()? != IndexedField::of(fields),
        })
    }

    fn meta(&self, key: &str) -> Result<Option<String>> {
        self.conn
            .query_row("SELECT value FROM meta WHERE key = ?1", params![key], |row| row.get(0))
            .optional()
            .map_err(|e| Error::store("reading the search index", &e))
    }

    /// What the index holds of a photo: the value of each field, in the order of the fields. `None`
    /// when the photo is not in the index, or could not be read.
    pub fn values(&self, photo: &str) -> Result<Option<Vec<FieldValue>>> {
        let failed = |e: rusqlite::Error| Error::store("reading the search index", &e);
        let row: Option<Option<String>> = self
            .conn
            .query_row("SELECT fields FROM photos WHERE path = ?1", params![photo], |row| {
                row.get(0)
            })
            .optional()
            .map_err(failed)?;
        match row.flatten() {
            Some(json) => serde_json::from_str(&json).map(Some).map_err(|e| {
                Error::new(
                    ErrorKind::Store,
                    format!("a photo of the search index is not readable: {e}"),
                )
            }),
            None => Ok(None),
        }
    }

    /// The fields that the rows hold the values of, in their order.
    fn indexed_fields(&self) -> Result<Vec<IndexedField>> {
        match self.meta("fields")? {
            Some(text) => serde_json::from_str(&text).map_err(|e| {
                Error::new(
                    ErrorKind::Store,
                    format!("the search index does not name its fields: {e}"),
                )
            }),
            None => Ok(Vec::new()),
        }
    }
}

fn is_damaged(error: &rusqlite::Error) -> bool {
    matches!(
        error.sqlite_error_code(),
        Some(rusqlite::ErrorCode::NotADatabase | rusqlite::ErrorCode::DatabaseCorrupt)
    )
}

// ---------------------------------------------------------------------------------------------
// Bringing the index up to date

/// What an update indexes.
#[derive(Debug, Clone)]
pub struct UpdateRequest {
    /// The folders whose photos, and those of all their subfolders, are in the index.
    pub folders: Vec<PathBuf>,
    pub fields: Vec<FieldDefinition>,
}

/// A photo of a folder that is being walked.
struct Found {
    path: PathBuf,
    key: String,
    folder: String,
    size: u64,
    mtime_ns: i64,
}

/// What a walk over the folders found besides the photos.
#[derive(Default)]
struct Walked {
    /// The folders that could not be listed.
    folders: Vec<Problem>,
    /// The photos whose names are not Unicode or that are links.
    not_indexed: usize,
}

impl Index {
    /// Brings the index up to date with the folders of the request (FPT "Update Database"): photos
    /// that are new or changed are read, photos that are gone are removed, and the photos of
    /// folders that are not in the request are removed. Photos whose file is as it was are not
    /// read again. `cancel` is asked before each photo: what was read until then is kept, and the
    /// next update goes on from there. `progress` is called now and then.
    pub fn update(
        &mut self,
        request: &UpdateRequest,
        cancel: &AtomicBool,
        progress: &mut dyn FnMut(&UpdateProgress),
    ) -> Result<UpdateReport> {
        let started = Instant::now();
        let failed = |e: rusqlite::Error| Error::store("updating the search index", &e);
        let fields = IndexedField::of(&request.fields);
        if self.indexed_fields()? != fields {
            // The stored values are those of other fields: every photo is read again.
            let as_json = serde_json::to_string(&fields)
                .map_err(|e| Error::internal(format!("the fields cannot be written to the search index: {e}")))?;
            let tx = self
                .conn
                .transaction_with_behavior(TransactionBehavior::Immediate)
                .map_err(failed)?;
            tx.execute("DELETE FROM photos", []).map_err(failed)?;
            tx.execute(
                "INSERT INTO meta (key, value) VALUES ('fields', ?1)
                 ON CONFLICT (key) DO UPDATE SET value = excluded.value",
                params![as_json],
            )
            .map_err(failed)?;
            tx.commit().map_err(failed)?;
        }
        let mut known = self.known()?;
        let mut seen: HashSet<String> = HashSet::new();
        let mut walked = Walked::default();
        let mut report = UpdateReport::default();
        let mut progress_now = UpdateProgress::default();
        let mut last_progress = Instant::now();
        let mut pending: Vec<(Found, std::result::Result<Vec<FieldValue>, String>)> = Vec::new();
        let mut cancelled = false;
        'folders: for root in &request.folders {
            let mut stack = vec![root.clone()];
            while let Some(folder) = stack.pop() {
                if cancel.load(Order::SeqCst) {
                    cancelled = true;
                    break 'folders;
                }
                progress_now.folder = folder.to_string_lossy().into_owned();
                progress(&progress_now);
                let (photos, mut subfolders) = match list(&folder, &mut walked) {
                    Ok(found) => found,
                    Err(reason) => {
                        walked.folders.push(Problem {
                            path: folder.to_string_lossy().into_owned(),
                            reason,
                        });
                        continue;
                    }
                };
                // Deepest first on the stack, so the folders come in their order.
                subfolders.reverse();
                stack.extend(subfolders);
                for found in photos {
                    if cancel.load(Order::SeqCst) {
                        cancelled = true;
                        break 'folders;
                    }
                    progress_now.found += 1;
                    if !seen.insert(found.key.clone()) {
                        // A folder that lies in another one of the request is listed twice.
                        continue;
                    }
                    let same = known
                        .remove(&found.key)
                        .is_some_and(|known| known.matches(&found) && !known.unread);
                    if !same {
                        progress_now.read += 1;
                        let read = read_fields(&found, &request.fields);
                        pending.push((found, read));
                    }
                    if pending.len() >= COMMIT_EVERY {
                        report.read += pending.len();
                        self.store_photos(&mut pending, &mut report)?;
                    }
                    if last_progress.elapsed() >= Duration::from_millis(100) {
                        last_progress = Instant::now();
                        progress(&progress_now);
                    }
                }
            }
        }
        report.read += pending.len();
        self.store_photos(&mut pending, &mut report)?;
        progress(&progress_now);
        report.skipped = walked.not_indexed;
        report.folders = walked.folders;
        report.cancelled = cancelled;
        if !cancelled {
            report.removed = self.remove_gone(&known, &report.folders, &request.folders)?;
            let set = |key: &str, value: String| {
                self.conn
                    .execute(
                        "INSERT INTO meta (key, value) VALUES (?1, ?2)
                         ON CONFLICT (key) DO UPDATE SET value = excluded.value",
                        params![key, value],
                    )
                    .map_err(failed)
            };
            set("updated_ms", crate::model::now_ms().to_string())?;
        }
        report.photos = self.status(&request.fields)?.photos;
        report.elapsed_ms = u64::try_from(started.elapsed().as_millis()).unwrap_or(u64::MAX);
        Ok(report)
    }

    /// The photos of the index, by path: their revision.
    fn known(&self) -> Result<HashMap<String, Known>> {
        let failed = |e: rusqlite::Error| Error::store("reading the search index", &e);
        let mut statement = self
            .conn
            .prepare("SELECT path, size, mtime_ns, fields IS NULL FROM photos")
            .map_err(failed)?;
        let rows = statement
            .query_map([], |row| {
                Ok((
                    row.get::<_, String>(0)?,
                    Known {
                        size: row.get(1)?,
                        mtime_ns: row.get(2)?,
                        unread: row.get(3)?,
                    },
                ))
            })
            .map_err(failed)?;
        let mut known = HashMap::new();
        for row in rows {
            let (path, photo) = row.map_err(failed)?;
            known.insert(path, photo);
        }
        Ok(known)
    }

    /// Writes the photos that were read, in one transaction.
    fn store_photos(
        &mut self,
        photos: &mut Vec<(Found, std::result::Result<Vec<FieldValue>, String>)>,
        report: &mut UpdateReport,
    ) -> Result<()> {
        if photos.is_empty() {
            return Ok(());
        }
        let failed = |e: rusqlite::Error| Error::store("updating the search index", &e);
        let tx = self
            .conn
            .transaction_with_behavior(TransactionBehavior::Immediate)
            .map_err(failed)?;
        {
            let mut insert = tx
                .prepare(
                    "INSERT INTO photos (path, folder, size, mtime_ns, fields, problem) VALUES (?1, ?2, ?3, ?4, ?5, ?6)
                     ON CONFLICT (path) DO UPDATE SET folder = excluded.folder, size = excluded.size,
                         mtime_ns = excluded.mtime_ns, fields = excluded.fields, problem = excluded.problem",
                )
                .map_err(failed)?;
            for (found, read) in photos.drain(..) {
                let (fields, problem) = match read {
                    Ok(values) => {
                        let json = serde_json::to_string(&values).map_err(|e| {
                            Error::internal(format!("the fields of a photo cannot be written to the index: {e}"))
                        })?;
                        (Some(json), None)
                    }
                    Err(reason) => {
                        report.unreadable_count += 1;
                        if report.unreadable.len() < LISTED_PROBLEMS {
                            report.unreadable.push(Problem {
                                path: found.key.clone(),
                                reason: reason.clone(),
                            });
                        }
                        (None, Some(reason))
                    }
                };
                let size = i64::try_from(found.size).unwrap_or(i64::MAX);
                insert
                    .execute(params![found.key, found.folder, size, found.mtime_ns, fields, problem])
                    .map_err(failed)?;
            }
        }
        tx.commit().map_err(failed)
    }

    /// Removes the photos that were not found. `known` is what is left of the photos of the index:
    /// those that the walk did not come across. A photo in a folder that could not be listed stays,
    /// and a folder of the request that cannot be listed (a drive that is not connected) keeps all
    /// of its photos.
    fn remove_gone(
        &mut self,
        known: &HashMap<String, Known>,
        unlisted: &[Problem],
        requested: &[PathBuf],
    ) -> Result<usize> {
        let failed = |e: rusqlite::Error| Error::store("updating the search index", &e);
        let gone: Vec<&String> = known
            .keys()
            .filter(|path| {
                let path = Path::new(path.as_str());
                let still_wanted = requested.iter().any(|root| path.starts_with(root));
                let kept = unlisted
                    .iter()
                    .any(|problem| path.starts_with(Path::new(&problem.path)));
                !(still_wanted && kept)
            })
            .collect();
        let tx = self
            .conn
            .transaction_with_behavior(TransactionBehavior::Immediate)
            .map_err(failed)?;
        {
            let mut delete = tx.prepare("DELETE FROM photos WHERE path = ?1").map_err(failed)?;
            for path in &gone {
                delete.execute(params![path]).map_err(failed)?;
            }
        }
        tx.commit().map_err(failed)?;
        Ok(gone.len())
    }
}

/// The revision of a photo of the index.
struct Known {
    size: i64,
    mtime_ns: i64,
    /// The photo could not be read last time: it is read again.
    unread: bool,
}

impl Known {
    fn matches(&self, found: &Found) -> bool {
        i64::try_from(found.size) == Ok(self.size) && self.mtime_ns == found.mtime_ns
    }
}

/// The photos and the subfolders of one folder, both sorted. Links are never followed (SPEC.md §14.1),
/// and FastTagger's own folder next to photos is not indexed (SPEC.md §8.8).
///
/// What an entry is, is asked of the entry itself (`lstat` on Unix), never taken from the type that
/// the listing gives with its name: a Mac's SMB client gives a link that of a plain file.
fn list(folder: &Path, walked: &mut Walked) -> std::result::Result<(Vec<Found>, Vec<PathBuf>), String> {
    let reader = std::fs::read_dir(folder).map_err(|e| format!("the folder cannot be read: {e}"))?;
    let folder_key = folder.to_str().map(str::to_string);
    let mut photos = Vec::new();
    let mut subfolders = Vec::new();
    for entry in reader {
        let entry = entry.map_err(|e| format!("the folder cannot be read to its end: {e}"))?;
        let Ok(meta) = entry.metadata() else { continue };
        let name = entry.file_name();
        if meta.is_dir() {
            if name != WORK_FOLDER {
                subfolders.push(entry.path());
            }
            continue;
        }
        if !name.to_str().is_some_and(is_photo_name) {
            if name.to_str().is_none() && is_photo_name(&name.to_string_lossy()) {
                walked.not_indexed += 1;
            }
            continue;
        }
        if meta.is_symlink() || !meta.is_file() {
            // A link to a photo is listed in the browser and never written; a search has nothing
            // to do with it either.
            walked.not_indexed += usize::from(meta.is_symlink());
            continue;
        }
        let revision = lightweight_revision(&meta);
        let path = entry.path();
        if let (Some(key), Some(folder)) = (path.to_str().map(str::to_string), folder_key.clone()) {
            photos.push(Found {
                key,
                folder,
                size: revision.size,
                mtime_ns: revision.mtime_ns,
                path,
            });
        } else {
            walked.not_indexed += 1;
        }
    }
    photos.sort_by(|a, b| {
        let name = |found: &Found| found.path.file_name().map(|n| n.to_string_lossy().into_owned());
        natural_order(&name(a).unwrap_or_default(), &name(b).unwrap_or_default())
    });
    subfolders.sort_by(|a, b| natural_order(&a.to_string_lossy(), &b.to_string_lossy()));
    Ok((photos, subfolders))
}

/// The value of each field in a photo, as the Metadata panel shows it. Why it cannot be read, as
/// an error: such a photo is in the index and no search finds it.
fn read_fields(found: &Found, fields: &[FieldDefinition]) -> std::result::Result<Vec<FieldValue>, String> {
    let start = read_start(&found.path).map_err(|e| format!("the photo cannot be read: {e}"))?;
    let snapshot = native::read(&start).map_err(|refusal| refusal.message)?;
    let profile = plan::reading_profile(&start, &snapshot);
    Ok(fields
        .iter()
        .map(|field| plan::read_field(field, &snapshot, &profile))
        .collect())
}

/// The start of a JPEG, up to its first scan (or all of it, when it has none); a PNG without the data of its
/// picture, because its texts and packets may be behind that; a HEIC with nothing but its tables and metadata.
fn read_start(path: &Path) -> std::io::Result<Vec<u8>> {
    let mut start = read_head(path)?;
    if let Some(scan) = native::header_end(&start) {
        // The scan header's marker is kept: the reader looks for it.
        start.truncate(scan + 2);
    }
    Ok(start)
}

// ---------------------------------------------------------------------------------------------
// What is searched for (FPT's search terms)

/// FPT's name of the path of a photo, as a row of a search.
pub const FILE_PATH: &str = "FPTFILEPATH";
/// FPT's name of the time that a photo was modified, in GMT, as `YYYY:MM:DD HH:MM:SS`.
pub const FILE_DATE: &str = "FPTMODIFYDATE";

/// How a term is joined to the terms before it. AND binds tighter than OR.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Join {
    #[default]
    And,
    Or,
}

/// One row of a search term: what a field shall hold, in FPT's grammar.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Entry {
    /// The ID of a field, [`FILE_PATH`] or [`FILE_DATE`].
    pub field: String,
    pub text: String,
}

/// A search term: every row must match.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct Term {
    #[serde(default)]
    pub join: Join,
    pub entries: Vec<Entry>,
}

/// What is searched for.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct Search {
    pub terms: Vec<Term>,
}

impl Search {
    /// A search without rows with text: it asks nothing.
    pub fn is_empty(&self) -> bool {
        self.terms
            .iter()
            .all(|term| term.entries.iter().all(|entry| entry.text.trim().is_empty()))
    }
}

// ---------------------------------------------------------------------------------------------
// The grammar of one row (FPT's search grammar, SPEC.md §3.2)

/// `>`, `>=`, `<`, `<=`, and `=` for a count.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Relation {
    Less,
    LessOrEqual,
    Equal,
    GreaterOrEqual,
    Greater,
}

impl Relation {
    fn holds(self, order: Ordering) -> bool {
        match self {
            Relation::Less => order == Ordering::Less,
            Relation::LessOrEqual => order != Ordering::Greater,
            Relation::Equal => order == Ordering::Equal,
            Relation::GreaterOrEqual => order != Ordering::Less,
            Relation::Greater => order == Ordering::Greater,
        }
    }
}

/// What one word of a row asks, as it is typed.
#[derive(Debug, Clone, PartialEq, Eq)]
enum Ask {
    /// The text is somewhere in the field's text.
    Part(String),
    /// `{…}`: a whole keyword of a list, or whole words of a text.
    Whole(String),
    /// `[name]` or `[name:sub]`: a keyword of the lists, and those below it.
    List(String),
    Compare(Relation, String),
    /// `count<=3`: the number of keywords (or, of a text, the number of its spaces).
    Count(Relation, usize),
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct Word {
    /// `+`: must match, `-`: must not. `None` for a word without a sign: any of them is enough.
    sign: Option<bool>,
    ask: Ask,
}

/// The words of one row. An error says what cannot be understood, for the row that it is in.
fn parse_entry(text: &str) -> std::result::Result<Vec<Word>, String> {
    let chars: Vec<char> = text.chars().collect();
    let mut words: Vec<Word> = Vec::new();
    let mut at = 0;
    let skip = |at: &mut usize| {
        while chars.get(*at).is_some_and(|c| c.is_whitespace()) {
            *at += 1;
        }
    };
    loop {
        skip(&mut at);
        let Some(&first) = chars.get(at) else { break };
        let sign = match first {
            '+' => Some(true),
            '-' => Some(false),
            _ => None,
        };
        if sign.is_some() {
            at += 1;
            skip(&mut at);
            if chars.get(at).is_none() {
                return Err(format!("There is nothing behind the {first}."));
            }
        }
        let ask = parse_ask(&chars, &mut at)?;
        words.push(Word { sign, ask });
    }
    let signed = words.iter().filter(|word| word.sign.is_some()).count();
    if signed > 0 && signed < words.len() {
        return Err(
            "Words with + or - and words without cannot stand in one row. Put a + in front of every word that a photo must hold, or in front of none."
                .to_string(),
        );
    }
    Ok(words)
}

/// The closed quotation or bracket that starts at `at`: its text, and where the next part starts.
fn closed(chars: &[char], at: usize, close: char, what: &str) -> std::result::Result<(String, usize), String> {
    let start = at + 1;
    match chars[start..].iter().position(|c| *c == close) {
        Some(length) => Ok((chars[start..start + length].iter().collect(), start + length + 1)),
        None => {
            let shown: String = chars[at..].iter().take(20).collect();
            Err(format!("The {what} that starts at {shown} is not closed."))
        }
    }
}

/// The characters of a word without white space.
fn bare(chars: &[char], at: &mut usize) -> String {
    let start = *at;
    while chars.get(*at).is_some_and(|c| !c.is_whitespace()) {
        *at += 1;
    }
    chars[start..*at].iter().collect()
}

fn parse_ask(chars: &[char], at: &mut usize) -> std::result::Result<Ask, String> {
    match chars[*at] {
        '"' => {
            let (text, next) = closed(chars, *at, '"', "quotation")?;
            *at = next;
            Ok(Ask::Part(text))
        }
        '{' => {
            let (text, next) = closed(chars, *at, '}', "brace")?;
            *at = next;
            if text.trim().is_empty() {
                return Err("There is nothing between the braces.".to_string());
            }
            Ok(Ask::Whole(text.trim().to_string()))
        }
        '[' => {
            let (text, next) = closed(chars, *at, ']', "bracket")?;
            *at = next;
            if text.trim().is_empty() {
                return Err("There is nothing between the brackets.".to_string());
            }
            Ok(Ask::List(text.trim().to_string()))
        }
        '<' | '>' => {
            let relation = relation_at(chars, at).unwrap_or(Relation::Less);
            while chars.get(*at).is_some_and(|c| c.is_whitespace()) {
                *at += 1;
            }
            let operand = match chars.get(*at) {
                None => return Err("There is nothing to compare with.".to_string()),
                Some('"') => {
                    let (text, next) = closed(chars, *at, '"', "quotation")?;
                    *at = next;
                    text
                }
                Some(_) => bare(chars, at),
            };
            Ok(Ask::Compare(relation, operand))
        }
        '=' => Err(
            "A row has no =. To find exactly a value, ask for +>=value +<=value, or for the whole word in braces."
                .to_string(),
        ),
        _ => {
            let start = *at;
            if let Some(count) = count_at(chars, at) {
                return Ok(count);
            }
            *at = start;
            let word = bare(chars, at);
            // A bracket that closes what was not opened: FPT says so too.
            if word.ends_with(']') || word.ends_with('}') {
                return Err(format!("{word} ends with a bracket that was not opened."));
            }
            Ok(Ask::Part(word))
        }
    }
}

/// The relation that starts at `at`.
fn relation_at(chars: &[char], at: &mut usize) -> Option<Relation> {
    let (first, equal) = (chars.get(*at)?, chars.get(*at + 1) == Some(&'='));
    let relation = match (first, equal) {
        ('<', true) => Relation::LessOrEqual,
        ('<', false) => Relation::Less,
        ('>', true) => Relation::GreaterOrEqual,
        ('>', false) => Relation::Greater,
        ('=', _) => Relation::Equal,
        _ => return None,
    };
    *at += 1 + usize::from(equal && *first != '=');
    Some(relation)
}

/// `count<=3`: a word that asks for the number of keywords. Not followed by a relation and a
/// whole number, it is a word like any other.
fn count_at(chars: &[char], at: &mut usize) -> Option<Ask> {
    let word = "count";
    let matches = chars[*at..]
        .iter()
        .zip(word.chars())
        .all(|(c, expected)| c.eq_ignore_ascii_case(&expected))
        && chars.len() >= *at + word.len();
    if !matches {
        return None;
    }
    let mut next = *at + word.len();
    let relation = relation_at(chars, &mut next)?;
    let digits: String = chars[next..].iter().take_while(|c| !c.is_whitespace()).collect();
    let number: usize = digits.parse().ok()?;
    *at = next + digits.chars().count();
    Some(Ask::Count(relation, number))
}

/// The text of a field's value as it is searched, with what a list holds: the text of the panel
/// (as in FPT: a list is `a; b;`, so a relation compares with all of it).
#[derive(Debug, Clone)]
struct Shown {
    text: String,
    items: Option<Vec<String>>,
}

/// What a photo holds for a row, or `None` when it cannot be told: the value is there and is not
/// read (SPEC.md §10.2, "Unknown is not missing"). Text that is compared without regard to case is
/// in lower case.
fn shown(value: &FieldValue, case: bool) -> Option<Shown> {
    let fold = |text: &str| if case { text.to_string() } else { text.to_lowercase() };
    match value {
        FieldValue::Missing => Some(Shown {
            text: String::new(),
            items: Some(Vec::new()),
        }),
        FieldValue::Text(text) => Some(Shown {
            text: fold(text),
            items: None,
        }),
        FieldValue::List(items) => Some(Shown {
            text: fold(&plan::display(value)),
            items: Some(items.iter().map(|item| fold(item)).collect()),
        }),
        FieldValue::Unsupported(_) => None,
    }
}

/// Whether `needle` is in `text` as whole words: at each of its ends, a word character meets what
/// is none (a letter, a digit and `_` are word characters, and the end of the text is none). So
/// FPT's `{…}` finds nothing that begins or ends with another character, as a
/// regular expression's `\b` does.
fn holds_whole(text: &str, needle: &str) -> bool {
    let word = |c: Option<char>| c.is_some_and(|c| c.is_alphanumeric() || c == '_');
    let (Some(first), Some(last)) = (needle.chars().next(), needle.chars().next_back()) else {
        return false;
    };
    let mut from = 0;
    while let Some(found) = text[from..].find(needle) {
        let start = from + found;
        let end = start + needle.len();
        let before = text[..start].chars().next_back();
        let after = text[end..].chars().next();
        if word(before) != word(Some(first)) && word(Some(last)) != word(after) {
            return true;
        }
        from = start + text[start..].chars().next().map_or(1, char::len_utf8);
    }
    false
}

/// A number, when the text is one: both sides of a relation must be, or they are compared as text.
fn number(text: &str) -> Option<f64> {
    let text = text.trim();
    let is_number = |c: char| c.is_ascii_digit() || matches!(c, '+' | '-' | '.' | 'e' | 'E');
    if text.is_empty() || !text.chars().all(is_number) {
        return None;
    }
    text.parse::<f64>().ok().filter(|value| value.is_finite())
}

/// The order of a field's text and the operand of a relation.
fn relation_order(text: &str, operand: &str) -> Ordering {
    match (number(text), number(operand)) {
        (Some(a), Some(b)) => a.partial_cmp(&b).unwrap_or(Ordering::Equal),
        _ => text.cmp(operand),
    }
}

/// A row that has been understood, with the keywords of its branches looked up.
#[derive(Debug, Clone)]
struct CompiledRow {
    /// The place of the row's field among the indexed fields, or which of the two others it is.
    field: RowField,
    case: bool,
    words: Vec<(Option<bool>, CompiledAsk)>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
enum RowField {
    Path,
    Date,
    Field(usize),
}

#[derive(Debug, Clone)]
enum CompiledAsk {
    Part(String),
    Whole(String),
    /// Keywords, in lower case: one of `any` must be in the field as whole words, and none of
    /// `none`. With a minus, `other` is asked for instead and `any` must not be there
    /// (`-[tree:sub]`, as FPT does); `None` is a branch without a part.
    Branch {
        any: Vec<String>,
        none: Vec<String>,
        other: Option<Vec<String>>,
    },
    Compare(Relation, String),
    Count(Relation, usize),
}

impl CompiledRow {
    /// Whether the photo matches the row. `None` when the value cannot be told.
    fn matches(&self, value: &FieldValue) -> Option<bool> {
        let shown = shown(value, self.case)?;
        // One of these keywords is in the field as whole words.
        let held = |keywords: &[String]| {
            let in_text = |text: &str| keywords.iter().any(|keyword| holds_whole(text, keyword));
            match &shown.items {
                Some(items) => items.iter().any(|item| in_text(item)),
                None => in_text(&shown.text),
            }
        };
        let holds = |ask: &CompiledAsk| match ask {
            // An empty phrase (`""`) finds nothing.
            CompiledAsk::Part(text) => !text.is_empty() && shown.text.contains(text.as_str()),
            CompiledAsk::Whole(text) => match &shown.items {
                Some(items) => items.iter().any(|item| item == text),
                None => holds_whole(&shown.text, text),
            },
            CompiledAsk::Branch { any, none, .. } => held(any) && !held(none),
            CompiledAsk::Compare(relation, operand) => relation.holds(relation_order(&shown.text, operand)),
            CompiledAsk::Count(relation, wanted) => {
                let count = match &shown.items {
                    Some(items) => items.len(),
                    None => shown.text.matches(' ').count(),
                };
                relation.holds(count.cmp(wanted))
            }
        };
        // `-[tree:sub]` is not the opposite of `[tree:sub]`.
        let forbidden = |ask: &CompiledAsk| match ask {
            CompiledAsk::Branch {
                any,
                other: Some(other),
                ..
            } => held(other) && !held(any),
            _ => !holds(ask),
        };
        let signed = self.words.iter().any(|(sign, _)| sign.is_some());
        Some(if signed {
            self.words.iter().all(|(sign, ask)| {
                if *sign == Some(false) {
                    forbidden(ask)
                } else {
                    holds(ask)
                }
            })
        } else {
            self.words.iter().any(|(_, ask)| holds(ask))
        })
    }
}

// ---------------------------------------------------------------------------------------------
// Searching

/// What a search found.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize)]
pub struct SearchResult {
    /// The photos, in the order of their folders and names.
    pub photos: Vec<String>,
    /// How many photos of the index were looked at.
    pub searched: usize,
    /// Photos that were left out because FastTagger cannot read a value that the search asks for.
    pub unknown: usize,
    /// The photos of the index that could not be read at all. No search finds them.
    pub unreadable: usize,
}

/// The times of the index as FPT's `FPTMODIFYDATE` shows them, in GMT.
pub fn date_text(mtime_ns: i64) -> String {
    let seconds = mtime_ns.div_euclid(1_000_000_000);
    let days = seconds.div_euclid(86_400);
    let in_day = seconds.rem_euclid(86_400);
    // The civil date of a day number (Howard Hinnant's algorithm).
    let z = days + 719_468;
    let era = z.div_euclid(146_097);
    let day_of_era = z.rem_euclid(146_097);
    let year_of_era = (day_of_era - day_of_era / 1460 + day_of_era / 36_524 - day_of_era / 146_096) / 365;
    let day_of_year = day_of_era - (365 * year_of_era + year_of_era / 4 - year_of_era / 100);
    let shifted = (5 * day_of_year + 2) / 153;
    let day = day_of_year - (153 * shifted + 2) / 5 + 1;
    let month = if shifted < 10 { shifted + 3 } else { shifted - 9 };
    let year = year_of_era + era * 400 + i64::from(month <= 2);
    format!(
        "{year:04}:{month:02}:{day:02} {:02}:{:02}:{:02}",
        in_day / 3600,
        in_day / 60 % 60,
        in_day % 60
    )
}

/// A search term as it is evaluated.
struct CompiledTerm {
    join: Join,
    rows: Vec<CompiledRow>,
}

impl CompiledTerm {
    /// Whether a photo matches the term: every row. Unknown when a row is and none says no.
    fn matches(&self, value: &mut dyn FnMut(&RowField) -> Option<FieldValue>) -> Option<bool> {
        let mut unknown = false;
        for row in &self.rows {
            let found = match value(&row.field) {
                Some(value) => row.matches(&value),
                None => None,
            };
            match found {
                Some(true) => {}
                Some(false) => return Some(false),
                None => unknown = true,
            }
        }
        (!unknown).then_some(true)
    }
}

/// What is unknown in a search, or true, or false. AND binds tighter than OR; the terms are
/// evaluated in their order.
fn join(terms: &[CompiledTerm], value: &mut dyn FnMut(&RowField) -> Option<FieldValue>) -> Option<bool> {
    let mut any_unknown = false;
    let mut at = 0;
    while at < terms.len() {
        // One product: this term and the ones after it that are joined with AND.
        let mut product = Some(true);
        loop {
            let one = terms[at].matches(value);
            product = match (product, one) {
                (Some(false), _) | (_, Some(false)) => Some(false),
                (Some(true), Some(true)) => Some(true),
                _ => None,
            };
            at += 1;
            if at >= terms.len() || terms[at].join == Join::Or {
                break;
            }
        }
        match product {
            Some(true) => return Some(true),
            Some(false) => {}
            None => any_unknown = true,
        }
    }
    (!any_unknown).then_some(false)
}

impl Index {
    /// Searches the index. `fields` are the fields in use; `lists` the keyword lists, for the
    /// branches in brackets, or why they cannot be read. What cannot be searched is an error that
    /// says why, for its row.
    pub fn search(
        &self,
        search: &Search,
        fields: &[FieldDefinition],
        lists: std::result::Result<&Library, &str>,
    ) -> Result<SearchResult> {
        let failed = |e: rusqlite::Error| Error::store("searching the index", &e);
        let indexed = self.indexed_fields()?;
        let terms = compile(search, fields, &indexed, lists)?;
        if terms.is_empty() {
            return Err(Error::invalid("There is nothing to search for."));
        }
        let unreadable: i64 = self
            .conn
            .query_row("SELECT count(*) FROM photos WHERE fields IS NULL", [], |row| row.get(0))
            .map_err(failed)?;
        let mut result = SearchResult {
            unreadable: usize::try_from(unreadable).unwrap_or(0),
            ..SearchResult::default()
        };
        let mut statement = self
            .conn
            .prepare("SELECT path, mtime_ns, fields FROM photos WHERE fields IS NOT NULL")
            .map_err(failed)?;
        let mut rows = statement.query([]).map_err(failed)?;
        while let Some(row) = rows.next().map_err(failed)? {
            let path: String = row.get(0).map_err(failed)?;
            let mtime_ns: i64 = row.get(1).map_err(failed)?;
            let json: String = row.get(2).map_err(failed)?;
            let values: Vec<FieldValue> = serde_json::from_str(&json).map_err(|e| {
                Error::new(
                    ErrorKind::Store,
                    format!("a photo of the search index is not readable: {e}"),
                )
            })?;
            let mut value = |field: &RowField| match field {
                RowField::Path => Some(FieldValue::Text(path.clone())),
                RowField::Date => Some(FieldValue::Text(date_text(mtime_ns))),
                RowField::Field(at) => values.get(*at).cloned(),
            };
            result.searched += 1;
            match join(&terms, &mut value) {
                Some(true) => result.photos.push(path),
                Some(false) => {}
                None => result.unknown += 1,
            }
        }
        result.photos.sort_by(|a, b| photo_order(a, b));
        Ok(result)
    }
}

/// The order of found photos: the folder, the folders in it, and the names in it, each in the
/// order of the grid; a folder comes before the folders in it.
fn photo_order(a: &str, b: &str) -> Ordering {
    let parts = |path: &str| -> (Vec<String>, String) {
        let path = Path::new(path);
        let folder: Vec<String> = path
            .parent()
            .map(|folder| {
                folder
                    .components()
                    .map(|part| part.as_os_str().to_string_lossy().into_owned())
                    .collect()
            })
            .unwrap_or_default();
        let name = path
            .file_name()
            .map(|name| name.to_string_lossy().into_owned())
            .unwrap_or_default();
        (folder, name)
    };
    let ((folder_a, name_a), (folder_b, name_b)) = (parts(a), parts(b));
    for (one, other) in folder_a.iter().zip(&folder_b) {
        let order = natural_order(one, other);
        if order != Ordering::Equal {
            return order;
        }
    }
    folder_a
        .len()
        .cmp(&folder_b.len())
        .then_with(|| natural_order(&name_a, &name_b))
}

/// The keywords of a branch of the lists, in lower case: those that `[name]` or `[name:sub]` finds
/// (as in FPT's search). Names are compared without regard to case, and a name may be there
/// several times.
///
/// - `[name]`: a photo that has the entry `name`, or anything below it, as whole words of a
///   keyword. Categories and synonyms are such names too.
/// - `[name:sub]`: a photo that has the entry `sub` (or anything below it) that is below `name`,
///   and has nothing else that is below `name`.
fn branch(lists: &Library, name: &str) -> std::result::Result<CompiledAsk, String> {
    let (tree, sub) = match name.split_once(':') {
        Some((tree, sub)) => (tree.trim(), Some(sub.trim())),
        None => (name, None),
    };
    if tree.is_empty() || sub.is_some_and(str::is_empty) {
        return Err(format!("[{name}] names no entry of the keyword lists."));
    }
    let same = |text: &str, wanted: &str| text.trim().to_lowercase() == wanted.to_lowercase();
    // The entries of this name: their own, or a synonym of one.
    let named = |wanted: &str| -> Vec<usize> {
        (0..lists.nodes.len())
            .filter(|node| {
                let entry = &lists.nodes[*node];
                same(&entry.text, wanted) || entry.synonyms.iter().any(|synonym| same(synonym, wanted))
            })
            .collect()
    };
    // Every entry below these, the entries themselves first.
    let below = |starts: &[usize]| -> Vec<usize> {
        let mut found = Vec::new();
        let mut stack: Vec<usize> = starts.to_vec();
        while let Some(node) = stack.pop() {
            found.push(node);
            stack.extend(lists.nodes[node].children.iter().copied());
        }
        found
    };
    // A category is searched for by its name like a keyword, and so is a synonym.
    let keywords = |nodes: &[usize]| -> Vec<String> {
        let mut keywords: Vec<String> = Vec::new();
        for node in nodes {
            let entry = &lists.nodes[*node];
            keywords.push(entry.text.trim().to_lowercase());
            keywords.extend(entry.synonyms.iter().map(|synonym| synonym.trim().to_lowercase()));
        }
        keywords.sort();
        keywords.dedup();
        keywords
    };
    let roots = named(tree);
    if roots.is_empty() {
        return match sub {
            // FPT finds such a word as it is, and says that a part of it cannot be.
            None => Ok(CompiledAsk::Branch {
                any: vec![tree.to_lowercase()],
                none: Vec::new(),
                other: None,
            }),
            Some(_) => Err(format!("There is no entry \"{tree}\" in the keyword lists.")),
        };
    }
    let all = below(&roots);
    let Some(sub) = sub else {
        return Ok(CompiledAsk::Branch {
            any: keywords(&all),
            none: Vec::new(),
            other: None,
        });
    };
    let inside: Vec<usize> = all
        .iter()
        .copied()
        .filter(|node| !roots.contains(node) && named(sub).contains(node))
        .collect();
    if inside.is_empty() && same(sub, tree) {
        return Err(format!(
            "There is no entry \"{sub}\" below \"{tree}\" in the keyword lists."
        ));
    }
    // Nothing below the tree has the name: then nothing is found, and a minus finds all of the tree.
    let wanted = below(&inside);
    let others: Vec<usize> = all
        .iter()
        .copied()
        .filter(|node| !roots.contains(node) && !wanted.contains(node))
        .collect();
    let mut tree_without: Vec<usize> = roots.clone();
    tree_without.extend(&others);
    Ok(CompiledAsk::Branch {
        any: keywords(&wanted),
        none: keywords(&others),
        // FPT asks for anything of the tree but the part, the tree's own entry included.
        other: Some(keywords(&tree_without)),
    })
}

/// The terms of a search as they are evaluated, or why one of its rows cannot be. `lists` are the
/// keyword lists, or why they cannot be used.
fn compile(
    search: &Search,
    fields: &[FieldDefinition],
    indexed: &[IndexedField],
    lists: std::result::Result<&Library, &str>,
) -> Result<Vec<CompiledTerm>> {
    let mut terms = Vec::new();
    for term in &search.terms {
        let mut rows = Vec::new();
        for entry in &term.entries {
            if entry.text.trim().is_empty() {
                continue;
            }
            let (field, label, case) = match entry.field.as_str() {
                FILE_PATH => (RowField::Path, "File path".to_string(), true),
                FILE_DATE => (RowField::Date, "File date".to_string(), false),
                id => {
                    let (place, label) = indexed_place(id, fields, indexed)?;
                    (RowField::Field(place), label, false)
                }
            };
            rows.push(compile_row(field, &label, case, &entry.text, lists)?);
        }
        if !rows.is_empty() {
            let join = if terms.is_empty() { Join::Or } else { term.join };
            terms.push(CompiledTerm { join, rows });
        }
    }
    Ok(terms)
}

/// Where the index holds the value of the field with this ID, and the field's label; or why it holds none.
fn indexed_place(id: &str, fields: &[FieldDefinition], indexed: &[IndexedField]) -> Result<(usize, String)> {
    let Some(definition) = fields.iter().find(|field| field.id == id) else {
        return Err(Error::invalid(
            "This search asks for a field that is not there any more.",
        ));
    };
    let wanted = IndexedField {
        id: definition.id.clone(),
        tags: definition.tags.clone(),
    };
    match indexed.iter().position(|field| *field == wanted) {
        Some(place) => Ok((place, definition.label.clone())),
        None => Err(Error::invalid(format!(
            "The field {} is not in the search index as it is now. Update the index.",
            definition.label
        ))),
    }
}

/// One row of a search, understood. `label` names it in an error.
fn compile_row(
    field: RowField,
    label: &str,
    case: bool,
    text: &str,
    lists: std::result::Result<&Library, &str>,
) -> Result<CompiledRow> {
    let problem = |message: String| Error::invalid(format!("{label}: {message}"));
    let parsed = parse_entry(text).map_err(problem)?;
    let mut words = Vec::new();
    for word in parsed {
        let fold = |text: &str| if case { text.to_string() } else { text.to_lowercase() };
        let ask = match word.ask {
            Ask::Part(text) => CompiledAsk::Part(fold(&text)),
            Ask::Whole(text) => CompiledAsk::Whole(fold(&text)),
            Ask::List(name) => {
                let lists = lists.map_err(|why| {
                    problem(format!(
                        "the keyword lists cannot be read ({why}), so [{name}] cannot be searched"
                    ))
                })?;
                branch(lists, &name).map_err(problem)?
            }
            Ask::Compare(relation, operand) => CompiledAsk::Compare(relation, fold(&operand)),
            Ask::Count(relation, number) => CompiledAsk::Count(relation, number),
        };
        words.push((word.sign, ask));
    }
    Ok(CompiledRow { field, case, words })
}

// ---------------------------------------------------------------------------------------------
// The Metadata Explorer, its CSV export and the view counts (FPT's, SPEC.md §3.2)

/// FPT's own field of the explorer: how often a photo was shown as a result of a search. The counts
/// are in FastTagger's store ([`store::Store::views`]), never in a photo.
pub const VIEWS: &str = "FPTVIEWS";

/// A value that photos of the index hold, and how many of them hold it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Counted {
    pub value: String,
    pub photos: usize,
}

/// What the explorer shows of a field.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize)]
pub struct Explored {
    /// The values with their photos, in the order of their text (of the view counts, of their number).
    pub values: Vec<Counted>,
    /// How many values there are before the filters.
    pub all: usize,
    /// The photos of the index that were looked at.
    pub searched: usize,
    /// Photos whose value of the field FastTagger cannot read: they are counted for no value.
    pub unknown: usize,
    /// The photos of the index that could not be read at all.
    pub unreadable: usize,
}

/// What a photo of the index holds, as the explorer counts it: each item of a list once, a text that
/// is not blank, or a view count. `None` when the value cannot be read.
fn explored_values(value: &FieldValue) -> Option<Vec<String>> {
    match value {
        FieldValue::Missing => Some(Vec::new()),
        FieldValue::Text(text) if text.trim().is_empty() => Some(Vec::new()),
        FieldValue::Text(text) => Some(vec![text.clone()]),
        FieldValue::List(items) => {
            let mut once: Vec<String> = Vec::with_capacity(items.len());
            for item in items {
                if !item.trim().is_empty() && !once.contains(item) {
                    once.push(item.clone());
                }
            }
            Some(once)
        }
        FieldValue::Unsupported(_) => None,
    }
}

/// The photos of the index that could be read: path, time and the values of the fields.
type Readable = (String, i64, Vec<FieldValue>);

impl Index {
    /// Every readable photo of the index, with its values, in no order; and how many could not be read.
    fn readable(&self) -> Result<(Vec<Readable>, usize)> {
        let failed = |e: rusqlite::Error| Error::store("reading the search index", &e);
        let mut statement = self
            .conn
            .prepare("SELECT path, mtime_ns, fields FROM photos")
            .map_err(failed)?;
        let mut rows = statement.query([]).map_err(failed)?;
        let (mut readable, mut unreadable) = (Vec::new(), 0);
        while let Some(row) = rows.next().map_err(failed)? {
            let Some(json) = row.get::<_, Option<String>>(2).map_err(failed)? else {
                unreadable += 1;
                continue;
            };
            let values: Vec<FieldValue> = serde_json::from_str(&json).map_err(|e| {
                Error::new(
                    ErrorKind::Store,
                    format!("a photo of the search index is not readable: {e}"),
                )
            })?;
            readable.push((row.get(0).map_err(failed)?, row.get(1).map_err(failed)?, values));
        }
        Ok((readable, unreadable))
    }

    /// The values of a field (its ID, or [`VIEWS`]) that the photos of the index hold, each with the
    /// number of photos that hold it (FPT's Metadata Explorer). An item of a list is a value of its
    /// own, a text is one whole, and upper and lower case are different values. `views` are the
    /// view counts by path.
    pub fn explore(&self, field: &str, fields: &[FieldDefinition], views: &HashMap<String, u64>) -> Result<Explored> {
        let place = match field {
            VIEWS => None,
            id => Some(indexed_place(id, fields, &self.indexed_fields()?)?.0),
        };
        let (readable, unreadable) = self.readable()?;
        let mut explored = Explored {
            searched: readable.len(),
            unreadable,
            ..Explored::default()
        };
        let mut counts: HashMap<String, usize> = HashMap::new();
        for (path, _, values) in &readable {
            let held = match place {
                None => Some(vec![views.get(path).copied().unwrap_or(0).to_string()]),
                Some(place) => values.get(place).and_then(explored_values),
            };
            match held {
                Some(held) => {
                    for value in held {
                        *counts.entry(value).or_default() += 1;
                    }
                }
                None => explored.unknown += 1,
            }
        }
        explored.values = counts
            .into_iter()
            .map(|(value, photos)| Counted { value, photos })
            .collect();
        explored.values.sort_by(|a, b| natural_order(&a.value, &b.value));
        explored.all = explored.values.len();
        Ok(explored)
    }

    /// The photos whose field (its ID, or [`VIEWS`]) holds one of these values exactly, as the explorer
    /// shows them: what its Search button finds.
    pub fn find_values(
        &self,
        field: &str,
        values: &[String],
        fields: &[FieldDefinition],
        views: &HashMap<String, u64>,
    ) -> Result<SearchResult> {
        let place = match field {
            VIEWS => None,
            id => Some(indexed_place(id, fields, &self.indexed_fields()?)?.0),
        };
        if values.is_empty() {
            return Err(Error::invalid("There is nothing to search for."));
        }
        let wanted: HashSet<&str> = values.iter().map(String::as_str).collect();
        let (readable, unreadable) = self.readable()?;
        let mut result = SearchResult {
            searched: readable.len(),
            unreadable,
            ..SearchResult::default()
        };
        for (path, _, held) in readable {
            let held = match place {
                None => Some(vec![views.get(&path).copied().unwrap_or(0).to_string()]),
                Some(place) => held.get(place).and_then(explored_values),
            };
            match held {
                Some(held) if held.iter().any(|value| wanted.contains(value.as_str())) => result.photos.push(path),
                Some(_) => {}
                None => result.unknown += 1,
            }
        }
        result.photos.sort_by(|a, b| photo_order(a, b));
        Ok(result)
    }

    /// Writes the whole index into `file` as text with tabs between the columns, in UTF-8 (FPT's "CSV"
    /// of the Metadata Explorer): a line of the column names, then one line for each photo, in the order
    /// of their paths. The file is written beside its place and then put there, so that a file that is
    /// there is either as it was or the whole export. A photo is never the file.
    pub fn export_csv(
        &self,
        file: &Path,
        fields: &[FieldDefinition],
        views: &HashMap<String, u64>,
    ) -> Result<CsvReport> {
        let named = file.file_name().and_then(|name| name.to_str());
        // Nor to the AppleDouble companion of a photo, which holds its extended attributes.
        if named.is_none_or(|name| is_photo_name(name) || name.starts_with("._")) || file.is_dir() {
            return Err(Error::invalid(
                "The export cannot be written to a photo or a folder. Choose a name such as export.csv.",
            )
            .at(file));
        }
        let failed = |e: rusqlite::Error| Error::store("reading the search index", &e);
        let indexed = self.indexed_fields()?;
        let mut statement = self
            .conn
            .prepare("SELECT path, mtime_ns, fields, problem FROM photos")
            .map_err(failed)?;
        let mut photos: Vec<(String, i64, Option<String>, Option<String>)> = statement
            .query_map([], |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?, row.get(3)?)))
            .map_err(failed)?
            .collect::<std::result::Result<_, _>>()
            .map_err(failed)?;
        if photos.is_empty() {
            return Err(Error::invalid(
                "The search index holds no photos. Update the index first.",
            ));
        }
        photos.sort_by(|a, b| photo_order(&a.0, &b.0));
        let mut lines = String::new();
        let mut header = vec!["File path".to_string(), "File date (GMT)".to_string()];
        header.extend(indexed.iter().map(|field| {
            let same = |definition: &&FieldDefinition| definition.id == field.id && definition.tags == field.tags;
            fields
                .iter()
                .find(same)
                .map_or_else(|| field.id.clone(), |definition| definition.label.clone())
        }));
        header.push("View count".to_string());
        header.push("Not read".to_string());
        csv_line(&mut lines, &header);
        let mut report = CsvReport::default();
        for (path, mtime_ns, json, problem) in photos {
            let mut cells = vec![path.clone(), date_text(mtime_ns)];
            match json {
                Some(json) => {
                    let values: Vec<FieldValue> = serde_json::from_str(&json).map_err(|e| {
                        Error::new(
                            ErrorKind::Store,
                            format!("a photo of the search index is not readable: {e}"),
                        )
                    })?;
                    cells.extend((0..indexed.len()).map(|at| values.get(at).map(plan::display).unwrap_or_default()));
                }
                None => {
                    report.unreadable += 1;
                    cells.extend(indexed.iter().map(|_| String::new()));
                }
            }
            cells.push(views.get(&path).copied().unwrap_or(0).to_string());
            cells.push(problem.unwrap_or_default());
            csv_line(&mut lines, &cells);
            report.photos += 1;
        }
        write_beside(file, lines.as_bytes())?;
        report.file = file.to_path_buf();
        Ok(report)
    }
}

/// What an export wrote.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize)]
pub struct CsvReport {
    pub file: PathBuf,
    /// The photos, one line each.
    pub photos: usize,
    /// Those of them that could not be read: their fields are empty, and "Not read" says why.
    pub unreadable: usize,
}

/// One line of the export: the cells with a tab between them. A cell that holds a tab, a line break or a
/// quotation mark is put in quotation marks, and a quotation mark in it is doubled (as RFC 4180 does
/// with its commas), so a spreadsheet reads it back as it was.
fn csv_line(out: &mut String, cells: &[String]) {
    for (at, cell) in cells.iter().enumerate() {
        if at > 0 {
            out.push('\t');
        }
        if cell.contains(['\t', '\r', '\n', '"']) {
            out.push('"');
            out.push_str(&cell.replace('"', "\"\""));
            out.push('"');
        } else {
            out.push_str(cell);
        }
    }
    out.push_str("\r\n");
}

/// Writes a new file beside `file`, makes it durable and puts it in the place of `file`. Nothing is
/// left beside it when that fails.
fn write_beside(file: &Path, bytes: &[u8]) -> Result<()> {
    use std::io::Write;
    let failed = |e: std::io::Error| Error::io("The export was not written", file, &e);
    let name = file
        .file_name()
        .map(|name| name.to_string_lossy().into_owned())
        .unwrap_or_default();
    let part = file.with_file_name(format!(".{name}.{}.fasttagger-part", std::process::id()));
    fn put(part: &Path, file: &Path, bytes: &[u8]) -> std::io::Result<()> {
        let mut out = std::fs::OpenOptions::new().write(true).create_new(true).open(part)?;
        out.write_all(bytes)?;
        out.sync_all()?;
        drop(out);
        std::fs::rename(part, file)
    }
    if let Err(e) = put(&part, file, bytes) {
        let _ = std::fs::remove_file(&part);
        return Err(failed(e));
    }
    Ok(())
}

/// The values that a filter of the explorer leaves (FPT: "The filter acts similar to text in a search
/// term"): those that match `text` as a row of a search matches a text, without regard to case. An
/// empty filter leaves all.
pub fn filter_values(
    values: Vec<Counted>,
    text: &str,
    lists: std::result::Result<&Library, &str>,
) -> Result<Vec<Counted>> {
    if text.trim().is_empty() {
        return Ok(values);
    }
    let row = compile_row(RowField::Path, "Filter", false, text, lists)?;
    Ok(values
        .into_iter()
        .filter(|counted| row.matches(&FieldValue::Text(counted.value.clone())) == Some(true))
        .collect())
}

// ---------------------------------------------------------------------------------------------
// FastPhotoTagger's search files (import source only, SPEC.md §1.6)

/// The largest search file that is read.
const LARGEST_SEARCH_FILE: u64 = 1024 * 1024;

/// Reads a search that FastPhotoTagger saved ("Save to a Search File", v4.1 and later), as it is
/// used here. The second value names the rows of the file that are not searched, because this
/// installation has no field for them. The file is only read.
pub fn read_fpt_search(file: &Path, fields: &[FieldDefinition]) -> Result<(Search, Vec<String>)> {
    let failed = |e: std::io::Error| Error::io("The search file cannot be read", file, &e);
    let found = std::fs::metadata(file).map_err(failed)?;
    if !found.is_file() || found.len() > LARGEST_SEARCH_FILE {
        return Err(Error::invalid("This is not a search file of a usable size").at(file));
    }
    let text = std::fs::read_to_string(file)
        .map_err(|e| Error::new(ErrorKind::InvalidInput, format!("This search file is not text: {e}")).at(file))?;
    parse_fpt_search(&text, fields).map_err(|why| Error::invalid(why).at(file))
}

/// The same for the text of a file.
fn parse_fpt_search(text: &str, fields: &[FieldDefinition]) -> std::result::Result<(Search, Vec<String>), String> {
    let options = roxmltree::ParsingOptions {
        allow_dtd: false,
        ..roxmltree::ParsingOptions::default()
    };
    let document = roxmltree::Document::parse_with_options(text, options)
        .map_err(|e| format!("This search file is not well formed: {e}"))?;
    let root = document.root_element();
    if root.tag_name().name() != "FastPhotoTaggerSearchAndroid" {
        return Err("This is not a search file of FastPhotoTagger 4.1 or later.".to_string());
    }
    let mut terms: Vec<(i64, i64, Term)> = Vec::new();
    let mut unknown: Vec<String> = Vec::new();
    for element in root.children().filter(|child| child.has_tag_name("SearchTerm")) {
        let text_of = |name: &str| {
            element
                .children()
                .find(|child| child.has_tag_name(name))
                .and_then(|child| child.text())
                .unwrap_or("")
                .trim()
                .to_string()
        };
        let number = |name: &str| text_of(name).parse::<i64>().unwrap_or(0);
        let link = text_of("link");
        let mut term = Term {
            join: if link.eq_ignore_ascii_case("OR") {
                Join::Or
            } else {
                Join::And
            },
            entries: Vec::new(),
        };
        // The rows are pairs of a field and a value, one after the other.
        let mut field: Option<String> = None;
        for child in element.children().filter(|child| child.is_element()) {
            match child.tag_name().name() {
                "field" => field = child.text().map(|text| text.trim().to_string()),
                "value" => {
                    let Some(name) = field.take() else { continue };
                    let value = child.text().unwrap_or("").to_string();
                    match field_for(&name, fields) {
                        Some(field) => term.entries.push(Entry { field, text: value }),
                        None if value.trim().is_empty() => {}
                        None => unknown.push(name),
                    }
                }
                _ => {}
            }
        }
        terms.push((number("row"), number("col"), term));
    }
    terms.sort_by_key(|(row, col, _)| (*row, *col));
    let search = Search {
        terms: terms.into_iter().map(|(_, _, term)| term).collect(),
    };
    Ok((search, unknown))
}

/// The field of FastTagger that FPT's name of a search row is about: FPT names the tag in capital
/// letters (`XMP-DC:SUBJECT`), or one of its own two.
fn field_for(name: &str, fields: &[FieldDefinition]) -> Option<String> {
    match name {
        FILE_PATH | FILE_DATE => return Some(name.to_string()),
        _ => {}
    }
    // A family in front of the group (`XMP:XMP-dc:Title`) says the same tag.
    let canonical = |tag: &str| -> String {
        let parts: Vec<&str> = tag.trim().split(':').map(str::trim).collect();
        match parts.as_slice() {
            [_, group, name] => format!("{group}:{name}").to_lowercase(),
            _ => parts.join(":").to_lowercase(),
        }
    };
    let wanted = canonical(name);
    let same = |tag: &str| canonical(tag) == wanted;
    // The tag that the field shows first, then any of its tags.
    let of_first = fields
        .iter()
        .find(|field| field.tags.first().is_some_and(|tag| same(tag)));
    let of_any = fields.iter().find(|field| field.tags.iter().any(|tag| same(tag)));
    // `MWG:Keywords` is the keywords of the photo, whether FPT searched them in XMP or in IPTC.
    let of_keywords = || {
        matches!(wanted.as_str(), "xmp-dc:subject" | "iptc:keywords")
            .then(|| {
                fields.iter().find(|field| {
                    field
                        .tags
                        .first()
                        .is_some_and(|tag| plan::resolve(tag) == plan::Target::MwgKeywords)
                })
            })
            .flatten()
    };
    of_first.or(of_any).or_else(of_keywords).map(|field| field.id.clone())
}

// ---------------------------------------------------------------------------------------------
// The thread of the updates

/// Brings the index of a data folder up to date on a thread of its own. One update runs at a
/// time. Dropping it stops the update after the photo in hand, and waits for it.
pub struct Updater {
    cancel: Arc<AtomicBool>,
    thread: Option<std::thread::JoinHandle<()>>,
}

impl Updater {
    /// Starts an update, which stops after the photo in hand when `cancel` is set. `deliver` is
    /// called on the thread for every event; the last one is [`UpdateEvent::Finished`].
    pub fn start(
        data_dir: PathBuf,
        request: UpdateRequest,
        cancel: Arc<AtomicBool>,
        deliver: impl Fn(UpdateEvent) + Send + 'static,
    ) -> Result<Updater> {
        let stop = cancel.clone();
        let thread = std::thread::Builder::new()
            .name("ft-index".to_string())
            .spawn(move || {
                let result = Index::open(&data_dir).and_then(|mut index| {
                    let mut notify = |at: &UpdateProgress| deliver(UpdateEvent::Progress(at.clone()));
                    index.update(&request, &stop, &mut notify)
                });
                deliver(UpdateEvent::Finished(result));
            })
            .map_err(|e| Error::internal(format!("could not start the indexing thread: {e}")))?;
        Ok(Updater {
            cancel,
            thread: Some(thread),
        })
    }

    /// Whether the thread of the update is still at work.
    pub fn is_running(&self) -> bool {
        self.thread.as_ref().is_some_and(|thread| !thread.is_finished())
    }
}

impl Drop for Updater {
    fn drop(&mut self) {
        self.cancel.store(true, Order::SeqCst);
        if let Some(thread) = self.thread.take() {
            let _ = thread.join();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::keywords;

    /// Whether an entry of this text matches a field's value, in the lists `lists`.
    fn matches(text: &str, value: &FieldValue, lists: Option<&Library>) -> std::result::Result<Option<bool>, String> {
        let words = parse_entry(text)?;
        let mut compiled = Vec::new();
        for word in words {
            let ask = match word.ask {
                Ask::Part(text) => CompiledAsk::Part(text.to_lowercase()),
                Ask::Whole(text) => CompiledAsk::Whole(text.to_lowercase()),
                Ask::List(name) => branch(lists.expect("lists"), &name)?,
                Ask::Compare(relation, operand) => CompiledAsk::Compare(relation, operand.to_lowercase()),
                Ask::Count(relation, number) => CompiledAsk::Count(relation, number),
            };
            compiled.push((word.sign, ask));
        }
        let row = CompiledRow {
            field: RowField::Field(0),
            case: false,
            words: compiled,
        };
        Ok(row.matches(value))
    }

    fn list(items: &[&str]) -> FieldValue {
        FieldValue::List(items.iter().map(|item| item.to_string()).collect())
    }

    fn text(text: &str) -> FieldValue {
        FieldValue::Text(text.to_string())
    }

    fn finds(search: &str, value: &FieldValue) -> bool {
        matches(search, value, None).unwrap() == Some(true)
    }

    /// FastPhotoTagger's own examples (search guide, "Here are more examples").
    #[test]
    fn the_examples_of_the_guide_find_what_they_say() {
        let dog = list(&["dog"]);
        let dogs = list(&["DOGS"]);
        let hotdog = list(&["hotdog"]);
        let dogfood = list(&["dog food"]);
        let store = list(&["dog foodstore"]);
        let dogcat = list(&["dog", "cat"]);
        assert!(finds("dog", &dog) && finds("dog", &dogs) && finds("dog", &hotdog));
        assert!(finds("dog cat", &list(&["doge"])) && finds("dog cat", &list(&["cats"])));
        assert!(finds("\"dog food\"", &store) && !finds("\"dog food\"", &list(&["dog", "food"])));
        assert!(finds("{dog food}", &dogfood) && !finds("{dog food}", &store));
        assert!(finds("+dog +cat", &dogcat) && !finds("+dog +cat", &dog));
        assert!(finds("+dog -cat", &dog) && !finds("+dog -cat", &dogcat));
        assert!(finds("-cat", &dog) && !finds("-cat", &dogcat) && finds("-cat", &FieldValue::Missing));
        assert!(finds(">cat", &dog) && !finds(">cat", &list(&["bobcat"])));
        assert!(finds("+>=cat +<=mouse", &dog) && !finds("+>=cat +<=mouse", &list(&["zebra"])));
        // "Find all blank values" and "find all non-blank values".
        assert!(finds("<\" \"", &FieldValue::Missing) && !finds("<\" \"", &dog));
        assert!(finds(">=\" \"", &dog) && !finds(">=\" \"", &FieldValue::Missing));
    }

    /// FPT 4.3 was asked (the recorded search runs). Each of these is a result of it.
    #[test]
    fn the_rules_that_the_guide_does_not_say_are_those_that_fpt_was_seen_to_follow() {
        // Words without a sign are joined with OR, words with one with AND; both in one row is an
        // error.
        assert!(matches("+dog cat", &list(&["dog"]), None).is_err());
        assert!(matches("dog -cat", &list(&["dog"]), None).is_err());
        // A sign may stand apart from its word, but not alone.
        assert!(finds("+ dog", &list(&["dog"])) && finds("- cat", &list(&["dog"])));
        for lonely in ["+", "-", "+ ", "dog +"] {
            assert!(matches(lonely, &list(&["dog"]), None).is_err(), "{lonely}");
        }
        // Nothing but the sign and what stands behind it: a second sign is part of the word.
        assert!(!finds("+-dog", &list(&["dog"])) && finds("+-dog", &list(&["-dog"])));
        // A relation looks at the whole list as it is shown: `cat;` is after `cat`.
        assert!(!finds("<=cat", &list(&["cat"])) && finds(">=cat", &list(&["cat"])));
        assert!(!finds("+>=cat +<=mouse", &list(&["mouse"])) && finds("+>=cat +<=mouse", &list(&["cat", "zebra"])));
        // Comparing text is not comparing numbers, unless both are numbers.
        assert!(finds(">9", &text("10")) && !finds(">9", &text("10 cats")));
        assert!(!finds("<=100", &text("1e3")) && finds(">99", &text("1e3")));
        assert!(finds(">=7", &text("07")) && finds("<7", &text("-5")) && finds("<7", &text("40x")));
        // "=" is no relation of FPT's search, and `<>` is `<` of `>`.
        assert!(matches("=cat", &list(&["cat"]), None).is_err());
        assert!(finds("<>cat", &FieldValue::Missing) && !finds("<>cat", &list(&["cat"])));
        // What is not closed, or empty, is an error.
        for open in ["\"dog", "{dog", "{}", "[dog", "[]", "\"dog\" \"cat"] {
            assert!(
                matches(open, &list(&["dog"]), Some(&Library::build(&[]))).is_err(),
                "{open}"
            );
        }
        // `"` inside a word is a letter like any other, and so are brackets that are not a pair.
        assert!(!finds("dog\"food", &list(&["dog food"])));
        assert!(finds("a]b", &list(&["a]b"])) && finds("a}b", &list(&["a}b"])) && !finds("a[b", &list(&["ab"])));
        for wrong in ["]", "}", "x[animal]", "animal]", "a}"] {
            assert!(matches(wrong, &list(&["x"]), None).is_err(), "{wrong}");
        }
        // White space in a phrase counts; a `"`, `[` or `{` inside is nothing special.
        assert!(!finds("\"dog  food\"", &list(&["dog food"])));
        // A number of blanks is no word.
        assert!(finds("cat's", &list(&["cat's eye"])) && finds("{x-ray}", &list(&["x-ray"])));
    }

    #[test]
    fn whole_words_are_items_of_a_list_and_whole_words_of_a_text() {
        // FPT: the whole keyword in a list. In a text, words between other characters than letters,
        // digits and `_`.
        assert!(finds("{dog}", &list(&["dog", "cat"])) && !finds("{dog}", &list(&["hot dog"])));
        assert!(!finds("{dog food}", &list(&["dog foodstore"])) && !finds("{dog food}", &list(&["hot dog food"])));
        assert!(finds("{dog}", &text("The dog ate the cat")) && finds("{dog}", &text("(dog)")));
        assert!(!finds("{dog}", &text("dog_food")) && !finds("{dog}", &text("hotdog")));
        assert!(finds("{dog food}", &text("say \"dog food\" loud")) && !finds("{dog food}", &text("dog  food")));
        assert!(finds("{éclair}", &text("un éclair")) && finds("{ÉCLAIR}", &text("un éclair")));
    }

    fn lists() -> Library {
        let text =
            "animal\n dog\n  puppy\n cat\n [group]\n  mouse\nfruit\n apple\n orange\n  {naranja}\nnature\n geyser\n";
        Library::build(&[keywords::parse("lists.txt", text.as_bytes())])
    }

    #[test]
    fn a_branch_finds_the_keywords_of_the_branch_as_whole_words() {
        let lists = lists();
        let in_lists = |search: &str, value: &FieldValue| matches(search, value, Some(&lists)).unwrap() == Some(true);
        for keyword in [
            "dog",
            "DOG",
            "dog food",
            "puppy",
            "cat",
            "cat's eye",
            "mouse",
            "animal",
            "group",
        ] {
            assert!(in_lists("[animal]", &list(&[keyword])), "{keyword}");
        }
        for keyword in ["hotdog", "bobcat", "dogs", "orange juice"] {
            assert!(!in_lists("[animal]", &list(&[keyword])), "{keyword}");
        }
        // The text is compared without regard to case, whole words only: "orange juice" has the word.
        assert!(in_lists("[fruit]", &list(&["orange juice"])) && !in_lists("[fruit]", &list(&["pineapple"])));
        assert!(in_lists("[naranja]", &list(&["orange"])) && in_lists("[orange]", &list(&["naranja"])));
        assert!(in_lists("+[animal] -[nature]", &list(&["dog"])) && !in_lists("-[animal]", &list(&["dog"])));
        assert!(in_lists("[animal]", &text("a dog is here")) && !in_lists("[animal]", &text("a hotdog")));
        // `[tree:sub]`: the branch, and nothing else of the tree. The tree's own entry may be there.
        assert!(in_lists("[animal:dog]", &list(&["dog"])) && in_lists("[animal:dog]", &list(&["animal", "dog"])));
        assert!(in_lists("[animal:dog]", &list(&["puppy"])) && in_lists("[animal:dog]", &list(&["dog", "fruit"])));
        assert!(!in_lists("[animal:dog]", &list(&["dog", "cat"])) && !in_lists("[animal:dog]", &list(&["animal"])));
        assert!(
            !in_lists("[animal:puppy]", &list(&["dog", "puppy"]))
                && in_lists("[animal:puppy]", &list(&["animal", "puppy"]))
        );
        assert!(in_lists("[animal:group]", &list(&["mouse"])) && in_lists("[animal:mouse]", &list(&["mouse"])));
        // What names nothing in the lists says so.
        for nothing in ["[unknown:dog]", "[animal:animal]", "[:dog]", "[animal:]"] {
            assert!(matches(nothing, &list(&["dog"]), Some(&lists)).is_err(), "{nothing}");
        }
        // A name that is in no list is a whole word, and a part that is in no branch finds nothing.
        assert!(in_lists("[unknown]", &list(&["unknown"])) && !in_lists("[unknown]", &list(&["unknowns"])));
        assert!(!in_lists("[animal:unknown]", &list(&["dog", "animal"])));
    }

    #[test]
    fn counts_relations_and_terms() {
        let three = list(&["a", "b", "c"]);
        assert!(finds("count=3", &three) && finds("count<=3", &three) && !finds("count<3", &three));
        assert!(finds("count>=1 count<1", &three) && finds("COUNT>2", &three));
        assert!(finds("count=0", &FieldValue::Missing) && finds("count=1", &text("two words")));
        // What is no count is a word.
        assert!(finds("count>=x", &list(&["count>=x"])));
        // The text of a word that only looks like it.
        assert!(finds("countess", &list(&["countess"])));
    }

    #[test]
    fn unknown_is_not_missing() {
        let unsupported = FieldValue::Unsupported("binary data".to_string());
        let lists = lists();
        for search in ["x", "-x", "{x}", "count=0", "<\" \""] {
            assert_eq!(matches(search, &unsupported, Some(&lists)).unwrap(), None, "{search}");
        }
    }

    #[test]
    fn dates_are_shown_as_fpt_shows_them() {
        assert_eq!(date_text(1_342_997_121_000_000_000), "2012:07:22 22:45:21");
        assert_eq!(date_text(0), "1970:01:01 00:00:00");
        assert_eq!(date_text(-1), "1969:12:31 23:59:59");
        assert_eq!(date_text(951_782_400_000_000_000), "2000:02:29 00:00:00");
    }

    #[test]
    fn photos_are_in_the_order_of_their_folders_and_names() {
        let mut photos = vec![
            "/b/IMG_10.jpg".to_string(),
            "/b/IMG_2.jpg".to_string(),
            "/a/sub/x.jpg".to_string(),
            "/a/z.jpg".to_string(),
            "/a/b.jpg".to_string(),
        ];
        photos.sort_by(|a, b| photo_order(a, b));
        assert_eq!(
            photos,
            ["/a/b.jpg", "/a/z.jpg", "/a/sub/x.jpg", "/b/IMG_2.jpg", "/b/IMG_10.jpg"]
        );
    }

    #[test]
    fn a_search_file_of_fpt_is_read_with_its_terms_in_their_places() {
        let fields = plan::default_fields();
        let file = "<?xml version=\"1.0\" encoding=\"UTF-8\" standalone=\"no\"?>
<FastPhotoTaggerSearchAndroid>
  <SearchTerm><row>1</row><col>0</col><link>OR</link><field>XMP-DC:TITLE</field><value>Zulu</value></SearchTerm>
  <SearchTerm><row>0</row><col>1</col><link>AND</link><field>XMP-DC:SUBJECT</field><value>cherry &amp; \"pie\"</value></SearchTerm>
  <SearchTerm><row>0</row><col>0</col><link/><field>MWG:KEYWORDS</field><value>elephant</value><field>FPTFILEPATH</field><value>/photos</value><field>UNKNOWN:TAG</field><value>x</value></SearchTerm>
</FastPhotoTaggerSearchAndroid>
";
        // The default fields read the keywords of MWG:Keywords, whose name FPT writes in capitals.
        let (search, unknown) = parse_fpt_search(file, &fields).unwrap();
        assert_eq!(unknown, ["UNKNOWN:TAG"]);
        assert_eq!(search.terms.len(), 3);
        assert_eq!(search.terms[0].entries[0].field, "keywords");
        assert_eq!(search.terms[0].entries[1].field, FILE_PATH);
        assert_eq!(search.terms[1].join, Join::And);
        // FPT searched the keywords in XMP; the field of keywords here is `MWG:Keywords`.
        assert_eq!(search.terms[1].entries[0].field, "keywords");
        assert_eq!(search.terms[1].entries[0].text, "cherry & \"pie\"");
        assert_eq!(search.terms[2].join, Join::Or);
        assert_eq!(search.terms[2].entries[0].field, "title");
        for bad in [
            "",
            "<x/>",
            "<FastPhotoTaggerSearchAndroid>",
            "<!DOCTYPE a []><FastPhotoTaggerSearchAndroid/>",
        ] {
            assert!(parse_fpt_search(bad, &fields).is_err(), "{bad}");
        }
    }
}
