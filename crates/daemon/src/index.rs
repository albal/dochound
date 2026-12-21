//! The Index: Blobs, Sightings, Locations and extracted text in SQLite + FTS5.

use std::path::Path;

use dochound_protocol::{
    Account, JobState, RecordSighting, SearchFilters, SearchResult, SightingSummary, MATCH_END,
    MATCH_START, MAX_REPLY_RESULTS_BYTES,
};
use rusqlite::types::Value;
use rusqlite::{params, params_from_iter, Connection, OptionalExtension};

pub type Result<T> = rusqlite::Result<T>;

const SCHEMA_VERSION: i64 = 1;

const SCHEMA: &str = r#"
CREATE TABLE accounts (
    key     TEXT PRIMARY KEY,           -- identity email + '/' + account type
    id_hint TEXT                        -- Thunderbird account.id, a lookup hint only
);

CREATE TABLE blobs (
    id         INTEGER PRIMARY KEY,
    hash       TEXT NOT NULL UNIQUE,    -- SHA-256, lowercase hex
    mime       TEXT,
    size       INTEGER,
    page_count INTEGER,
    method     TEXT,                    -- extraction method
    language   TEXT,
    job_state  TEXT NOT NULL,           -- queued | extracting | indexed | failed
    error      TEXT,
    indexed_at INTEGER
);

-- rowid = blobs.id. Holds its own copy of the text so snippet() works.
CREATE VIRTUAL TABLE blob_text USING fts5(
    filenames, text,
    tokenize = 'porter unicode61 remove_diacritics 2'
);

CREATE TABLE sightings (
    id          INTEGER PRIMARY KEY,
    account_key TEXT NOT NULL REFERENCES accounts(key),
    message_id  TEXT NOT NULL,
    synthetic   INTEGER NOT NULL,
    part_name   TEXT NOT NULL,
    hash        TEXT,                   -- NULL for a Skipped Sighting never hashed
    filename    TEXT NOT NULL,
    subject     TEXT NOT NULL,
    author      TEXT NOT NULL,
    date        INTEGER NOT NULL,       -- ms since the Unix epoch
    skip_reason TEXT,
    UNIQUE (account_key, message_id, part_name)
);
CREATE INDEX sightings_hash ON sightings(hash);

CREATE TABLE locations (
    sighting_id INTEGER NOT NULL REFERENCES sightings(id) ON DELETE CASCADE,
    folder      TEXT NOT NULL,
    PRIMARY KEY (sighting_id, folder)
);
"#;

/// Created on every open, so Indexes made before settings existed gain it.
const SETTINGS_SCHEMA: &str = "
CREATE TABLE IF NOT EXISTS settings (
    key   TEXT PRIMARY KEY,
    value TEXT NOT NULL                 -- JSON of dochound_protocol::Settings
);
";

pub struct Index {
    conn: Connection,
}

/// A Blob row as the daemon needs it.
#[derive(Debug, Clone)]
pub struct BlobRecord {
    pub id: i64,
    pub job_state: JobState,
    pub error: Option<String>,
}

impl Index {
    pub fn open(path: &Path) -> Result<Self> {
        Self::init(Connection::open(path)?)
    }

    fn init(conn: Connection) -> Result<Self> {
        conn.pragma_update(None, "journal_mode", "WAL")?;
        conn.pragma_update(None, "foreign_keys", "ON")?;
        conn.pragma_update(None, "busy_timeout", 5000)?;
        let version: i64 = conn.pragma_query_value(None, "user_version", |r| r.get(0))?;
        if version == 0 {
            conn.execute_batch(SCHEMA)?;
            conn.pragma_update(None, "user_version", SCHEMA_VERSION)?;
        }
        conn.execute_batch(SETTINGS_SCHEMA)?;
        Ok(Index { conn })
    }

    /// The stored settings (JSON), if they were ever saved.
    pub fn settings_json(&self) -> Result<Option<String>> {
        self.conn
            .query_row("SELECT value FROM settings WHERE key = 'daemon'", [], |r| r.get(0))
            .optional()
    }

    pub fn save_settings_json(&mut self, json: &str) -> Result<()> {
        self.conn.execute(
            "INSERT INTO settings (key, value) VALUES ('daemon', ?1)
             ON CONFLICT (key) DO UPDATE SET value = excluded.value",
            [json],
        )?;
        Ok(())
    }

    /// Records a Sighting and its Location. Returns true if the Sighting is new.
    pub fn record_sighting(&mut self, s: &RecordSighting) -> Result<bool> {
        let tx = self.conn.transaction()?;
        tx.execute(
            "INSERT INTO accounts (key, id_hint) VALUES (?1, ?2)
             ON CONFLICT (key) DO UPDATE SET id_hint = coalesce(excluded.id_hint, id_hint)",
            params![s.account.key, s.account.id_hint],
        )?;
        let existing: Option<i64> = tx
            .query_row(
                "SELECT id FROM sightings
                 WHERE account_key = ?1 AND message_id = ?2 AND part_name = ?3",
                params![s.account.key, s.message_id, s.part_name],
                |r| r.get(0),
            )
            .optional()?;
        let sighting_id = match existing {
            Some(id) => {
                tx.execute(
                    "UPDATE sightings SET synthetic = ?2, hash = ?3, filename = ?4,
                         subject = ?5, author = ?6, date = ?7
                     WHERE id = ?1",
                    params![id, s.synthetic, s.hash, s.filename, s.subject, s.author, s.date],
                )?;
                id
            }
            None => {
                tx.execute(
                    "INSERT INTO sightings (account_key, message_id, synthetic, part_name,
                         hash, filename, subject, author, date)
                     VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9)",
                    params![
                        s.account.key,
                        s.message_id,
                        s.synthetic,
                        s.part_name,
                        s.hash,
                        s.filename,
                        s.subject,
                        s.author,
                        s.date
                    ],
                )?;
                tx.last_insert_rowid()
            }
        };
        tx.execute(
            "INSERT OR IGNORE INTO locations (sighting_id, folder) VALUES (?1, ?2)",
            params![sighting_id, s.folder],
        )?;
        if let Some(hash) = &s.hash {
            refresh_filenames(&tx, hash)?;
        }
        tx.commit()?;
        Ok(existing.is_none())
    }

    /// Removes a folder from every Sighting of one message and deletes the
    /// Sightings left with no Location. Returns how many Locations and
    /// Sightings went.
    pub fn remove_location(
        &mut self,
        account_key: &str,
        message_id: &str,
        folder: &str,
    ) -> Result<(u32, u32)> {
        let tx = self.conn.transaction()?;
        let locations = tx.execute(
            "DELETE FROM locations WHERE folder = ?3 AND sighting_id IN (
                 SELECT id FROM sightings WHERE account_key = ?1 AND message_id = ?2)",
            params![account_key, message_id, folder],
        )?;
        let hashes: Vec<String> = tx
            .prepare(
                "SELECT DISTINCT hash FROM sightings s
                 WHERE account_key = ?1 AND message_id = ?2 AND hash IS NOT NULL
                   AND NOT EXISTS (SELECT 1 FROM locations l WHERE l.sighting_id = s.id)",
            )?
            .query_map(params![account_key, message_id], |r| r.get(0))?
            .collect::<Result<_>>()?;
        let sightings = tx.execute(
            "DELETE FROM sightings
             WHERE account_key = ?1 AND message_id = ?2
               AND NOT EXISTS (SELECT 1 FROM locations l WHERE l.sighting_id = sightings.id)",
            params![account_key, message_id],
        )?;
        for hash in &hashes {
            refresh_filenames(&tx, hash)?;
        }
        tx.commit()?;
        Ok((locations as u32, sightings as u32))
    }

    pub fn blob(&self, hash: &str) -> Result<Option<BlobRecord>> {
        self.conn
            .query_row(
                "SELECT id, job_state, error FROM blobs WHERE hash = ?1",
                [hash],
                |r| {
                    Ok(BlobRecord {
                        id: r.get(0)?,
                        job_state: parse_state(&r.get::<_, String>(1)?),
                        error: r.get(2)?,
                    })
                },
            )
            .optional()
    }

    /// Adds a Blob whose Job is queued.
    pub fn insert_blob(&mut self, hash: &str, mime: &str, size: u64) -> Result<()> {
        self.conn.execute(
            "INSERT INTO blobs (hash, mime, size, job_state) VALUES (?1, ?2, ?3, 'queued')",
            params![hash, mime, size as i64],
        )?;
        Ok(())
    }

    pub fn set_job_state(&mut self, hash: &str, state: JobState) -> Result<()> {
        self.conn.execute(
            "UPDATE blobs SET job_state = ?2 WHERE hash = ?1",
            params![hash, state_name(state)],
        )?;
        Ok(())
    }

    /// Stores extracted text and marks the Job indexed.
    pub fn store_text(
        &mut self,
        hash: &str,
        method: &str,
        language: Option<&str>,
        text: &str,
        now_ms: i64,
    ) -> Result<()> {
        let tx = self.conn.transaction()?;
        tx.execute(
            "UPDATE blobs SET job_state = 'indexed', error = NULL, method = ?2, language = ?3,
                 indexed_at = ?4
             WHERE hash = ?1",
            params![hash, method, language, now_ms],
        )?;
        let id: i64 = tx.query_row("SELECT id FROM blobs WHERE hash = ?1", [hash], |r| r.get(0))?;
        tx.execute("DELETE FROM blob_text WHERE rowid = ?1", [id])?;
        tx.execute(
            "INSERT INTO blob_text (rowid, filenames, text) VALUES (?1, '', ?2)",
            params![id, text],
        )?;
        refresh_filenames(&tx, hash)?;
        tx.commit()
    }

    pub fn fail_job(&mut self, hash: &str, error: &str) -> Result<()> {
        self.conn.execute(
            "UPDATE blobs SET job_state = 'failed', error = ?2 WHERE hash = ?1",
            params![hash, error],
        )?;
        Ok(())
    }

    /// Text Search: one result per Blob whose Sightings pass the filters,
    /// best match first, starting at `offset`. Stops early rather than let
    /// the page's JSON grow past [`MAX_REPLY_RESULTS_BYTES`].
    pub fn text_search(
        &self,
        query: &str,
        filters: &SearchFilters,
        offset: u32,
        limit: u32,
    ) -> Result<Page<SearchResult>> {
        let hits = match self.matching_blobs(query, filters, offset, limit + 1) {
            Ok(hits) => hits,
            // A query that isn't valid FTS5 syntax is searched as a phrase.
            Err(e) if e.to_string().contains("fts5") => {
                self.matching_blobs(&as_phrase(query), filters, offset, limit + 1)?
            }
            Err(e) => return Err(e),
        };
        let more_rows = hits.len() > limit as usize;
        let mut page = PageBuilder::new(offset);
        for hit in hits.into_iter().take(limit as usize) {
            if page.full {
                break;
            }
            let result = self.result_for(hit, filters)?;
            page.push(result);
        }
        Ok(page.finish(more_rows))
    }

    /// The Sightings of one Blob that pass the filters, newest first.
    pub fn list_sightings(
        &self,
        hash: &str,
        filters: &SearchFilters,
        offset: u32,
        limit: u32,
    ) -> Result<Page<SightingSummary>> {
        let found = self.passing_sightings(hash, filters, limit + 1, offset)?;
        let more_rows = found.len() > limit as usize;
        let mut page = PageBuilder::new(offset);
        for (id, summary) in found.into_iter().take(limit as usize) {
            if page.full {
                break;
            }
            page.push(Some(self.with_folders(id, summary)?));
        }
        Ok(page.finish(more_rows))
    }

    fn matching_blobs(
        &self,
        query: &str,
        filters: &SearchFilters,
        offset: u32,
        limit: u32,
    ) -> Result<Vec<Hit>> {
        let (clause, mut args) = filter_sql(filters);
        let sql = format!(
            "SELECT b.hash, b.method, b.language, snippet(blob_text, -1, '{MATCH_START}', '{MATCH_END}', '…', 24)
             FROM blob_text JOIN blobs b ON b.id = blob_text.rowid
             WHERE blob_text MATCH ?
               AND EXISTS (SELECT 1 FROM sightings s WHERE s.hash = b.hash AND {clause})
             ORDER BY bm25(blob_text, 5.0, 1.0), b.id
             LIMIT ? OFFSET ?"
        );
        args.insert(0, Value::Text(query.to_string()));
        args.push(Value::Integer(limit.into()));
        args.push(Value::Integer(offset.into()));
        let mut stmt = self.conn.prepare(&sql)?;
        let rows = stmt.query_map(params_from_iter(args), |r| {
            Ok(Hit {
                hash: r.get(0)?,
                method: r.get(1)?,
                language: r.get(2)?,
                snippet: r.get(3)?,
            })
        })?;
        rows.collect()
    }

    /// Sightings of `hash` that pass the filters, newest first, with their ids.
    fn passing_sightings(
        &self,
        hash: &str,
        filters: &SearchFilters,
        limit: u32,
        offset: u32,
    ) -> Result<Vec<(i64, SightingSummary)>> {
        let (clause, mut args) = filter_sql(filters);
        let sql = format!(
            "SELECT s.id, s.account_key, a.id_hint, s.message_id, s.synthetic, s.filename,
                    s.subject, s.author, s.date
             FROM sightings s JOIN accounts a ON a.key = s.account_key
             WHERE s.hash = ? AND {clause}
             ORDER BY s.date DESC, s.id DESC
             LIMIT ? OFFSET ?"
        );
        args.insert(0, Value::Text(hash.to_string()));
        args.push(Value::Integer(limit.into()));
        args.push(Value::Integer(offset.into()));
        let mut stmt = self.conn.prepare(&sql)?;
        let rows = stmt.query_map(params_from_iter(args), |r| {
            Ok((
                r.get::<_, i64>(0)?,
                SightingSummary {
                    account: Account {
                        key: r.get(1)?,
                        id_hint: r.get(2)?,
                    },
                    message_id: r.get(3)?,
                    synthetic: r.get(4)?,
                    filename: shorten(r.get(5)?),
                    subject: shorten(r.get(6)?),
                    author: shorten(r.get(7)?),
                    date: r.get(8)?,
                    folders: Vec::new(),
                },
            ))
        })?;
        rows.collect()
    }

    fn with_folders(&self, sighting_id: i64, mut summary: SightingSummary) -> Result<SightingSummary> {
        let mut stmt = self
            .conn
            .prepare_cached("SELECT folder FROM locations WHERE sighting_id = ?1 ORDER BY folder")?;
        summary.folders = stmt
            .query_map([sighting_id], |r| r.get(0))?
            .collect::<Result<_>>()?;
        Ok(summary)
    }

    fn result_for(&self, hit: Hit, filters: &SearchFilters) -> Result<Option<SearchResult>> {
        let Some((id, newest)) = self.passing_sightings(&hit.hash, filters, 1, 0)?.pop() else {
            return Ok(None);
        };
        let sighting = self.with_folders(id, newest)?;
        let (clause, mut args) = filter_sql(filters);
        args.insert(0, Value::Text(hit.hash.clone()));
        let total: u32 = self.conn.query_row(
            &format!("SELECT count(*) FROM sightings s WHERE s.hash = ? AND {clause}"),
            params_from_iter(args),
            |r| r.get(0),
        )?;
        Ok(Some(SearchResult {
            hash: hit.hash,
            filename: sighting.filename.clone(),
            snippet: shorten_to(hit.snippet, MAX_SNIPPET_CHARS),
            method: hit.method,
            language: hit.language,
            sighting,
            other_sightings: total.saturating_sub(1),
        }))
    }
}

/// One page of a paged reply.
#[derive(Debug)]
pub struct Page<T> {
    pub items: Vec<T>,
    /// Where the next page starts, if there is one.
    pub next_offset: Option<u32>,
}

/// Collects a page, stopping once the items' JSON would pass
/// [`MAX_REPLY_RESULTS_BYTES`]. A page always takes at least one item so
/// paging makes progress; display text is shortened, so one item is small.
struct PageBuilder<T> {
    offset: u32,
    /// Rows used up, including any that produced no item.
    consumed: u32,
    bytes: usize,
    items: Vec<T>,
    /// The budget is spent: push nothing more.
    full: bool,
}

impl<T: serde::Serialize> PageBuilder<T> {
    fn new(offset: u32) -> Self {
        PageBuilder { offset, consumed: 0, bytes: 0, items: Vec::new(), full: false }
    }

    /// Adds an item; `None` (a row that has no item) still uses up its offset.
    fn push(&mut self, item: Option<T>) {
        if let Some(item) = item {
            let size = serde_json::to_vec(&item).map(|v| v.len()).unwrap_or(0);
            if !self.items.is_empty() && self.bytes + size > MAX_REPLY_RESULTS_BYTES {
                self.full = true;
                return;
            }
            self.bytes += size;
            self.items.push(item);
        }
        self.consumed += 1;
    }

    /// `more_rows` says whether rows exist past the ones offered to `push`.
    fn finish(self, more_rows: bool) -> Page<T> {
        let more = self.full || more_rows;
        Page {
            items: self.items,
            next_offset: more.then_some(self.offset + self.consumed),
        }
    }
}

struct Hit {
    hash: String,
    method: Option<String>,
    language: Option<String>,
    snippet: String,
}

/// Longest filename, subject or sender in a reply, in characters.
const MAX_TEXT_CHARS: usize = 300;
/// Longest snippet in a reply, in characters.
const MAX_SNIPPET_CHARS: usize = 1000;

fn shorten(s: String) -> String {
    shorten_to(s, MAX_TEXT_CHARS)
}

/// Cuts `s` to `max` characters, ending in `…` if cut, never inside a match
/// marker pair (an unclosed marker is closed).
fn shorten_to(s: String, max: usize) -> String {
    if s.chars().count() <= max {
        return s;
    }
    let mut out: String = s.chars().take(max - 1).collect();
    if out.matches(MATCH_START).count() > out.matches(MATCH_END).count() {
        out.push(MATCH_END);
    }
    out.push('…');
    out
}

/// SQL over a Sighting `s` that is true when it passes the filters and has
/// a Location, with its positional arguments.
fn filter_sql(f: &SearchFilters) -> (String, Vec<Value>) {
    let mut clause = String::from("EXISTS (SELECT 1 FROM locations l WHERE l.sighting_id = s.id");
    let mut args = Vec::new();
    if let Some(folder) = &f.folder {
        clause.push_str(" AND l.folder = ?");
        args.push(Value::Text(folder.clone()));
    }
    clause.push(')');
    if let Some(sender) = f.sender.as_deref().filter(|s| !s.is_empty()) {
        clause.push_str(" AND instr(lower(s.author), lower(?)) > 0");
        args.push(Value::Text(sender.to_string()));
    }
    if let Some(from) = f.date_from {
        clause.push_str(" AND s.date >= ?");
        args.push(Value::Integer(from));
    }
    if let Some(to) = f.date_to {
        clause.push_str(" AND s.date < ?");
        args.push(Value::Integer(to));
    }
    if let Some(account) = &f.account {
        clause.push_str(" AND s.account_key = ?");
        args.push(Value::Text(account.clone()));
    }
    if !f.file_types.is_empty() {
        // Extensions are checked to be plain alphanumerics, so LIKE needs no escaping.
        let alternatives = vec!["lower(s.filename) LIKE ('%.' || ?)"; f.file_types.len()];
        clause.push_str(&format!(" AND ({})", alternatives.join(" OR ")));
        args.extend(f.file_types.iter().map(|t| Value::Text(t.to_ascii_lowercase())));
    }
    (clause, args)
}

/// Keeps the Blob's searchable filenames in step with its Sightings.
fn refresh_filenames(conn: &Connection, hash: &str) -> Result<()> {
    conn.execute(
        "UPDATE blob_text SET filenames = (
             SELECT coalesce(group_concat(filename, ' '), '')
             FROM (SELECT DISTINCT filename FROM sightings WHERE hash = ?1))
         WHERE rowid = (SELECT id FROM blobs WHERE hash = ?1)",
        [hash],
    )?;
    Ok(())
}

fn as_phrase(query: &str) -> String {
    format!("\"{}\"", query.replace('"', "\"\""))
}

fn state_name(state: JobState) -> &'static str {
    match state {
        JobState::Queued => "queued",
        JobState::Extracting => "extracting",
        JobState::Indexed => "indexed",
        JobState::Failed => "failed",
    }
}

fn parse_state(s: &str) -> JobState {
    match s {
        "queued" => JobState::Queued,
        "extracting" => JobState::Extracting,
        "indexed" => JobState::Indexed,
        _ => JobState::Failed,
    }
}
