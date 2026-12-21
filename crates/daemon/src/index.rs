//! The Index: Blobs, Sightings, Locations and extracted text in SQLite + FTS5.

use std::path::Path;

use dochound_protocol::{
    Account, JobCounts, JobError, JobState, RecordSighting, SearchResult, SightingSummary,
    MATCH_END, MATCH_START,
};
use rusqlite::{params, Connection, OptionalExtension};

pub type Result<T> = rusqlite::Result<T>;

const SCHEMA_VERSION: i64 = 2;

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
    indexed_at INTEGER,
    staging    TEXT,                    -- staging file of a queued or extracting Job
    force_ocr  INTEGER NOT NULL DEFAULT 0,
    queued_at  INTEGER,
    failed_at  INTEGER
);
CREATE INDEX blobs_job_state ON blobs(job_state);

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

/// Version 1 ran Jobs inline, so it had no queue columns.
const MIGRATE_1_TO_2: &str = "
ALTER TABLE blobs ADD COLUMN staging TEXT;
ALTER TABLE blobs ADD COLUMN force_ocr INTEGER NOT NULL DEFAULT 0;
ALTER TABLE blobs ADD COLUMN queued_at INTEGER;
ALTER TABLE blobs ADD COLUMN failed_at INTEGER;
CREATE INDEX blobs_job_state ON blobs(job_state);
";

pub struct Index {
    conn: Connection,
}

/// A Job taken from the queue to run.
#[derive(Debug, Clone)]
pub struct QueuedJob {
    pub hash: String,
    pub mime: String,
    /// Staging file name, or `None` if the bytes never made it to disk.
    pub staging: Option<String>,
    pub force_ocr: bool,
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
        if version == 1 {
            conn.execute_batch(MIGRATE_1_TO_2)?;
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

    /// Queues a Job for the Blob, adding the Blob if it is new. A Blob that
    /// already exists (failed, or indexed and being re-extracted) keeps its
    /// text until the new Job ends.
    pub fn queue_job(
        &mut self,
        hash: &str,
        mime: &str,
        size: u64,
        staging: &str,
        force_ocr: bool,
        now_ms: i64,
    ) -> Result<()> {
        self.conn.execute(
            "INSERT INTO blobs (hash, mime, size, job_state, staging, force_ocr, queued_at)
             VALUES (?1, ?2, ?3, 'queued', ?4, ?5, ?6)
             ON CONFLICT (hash) DO UPDATE SET job_state = 'queued', error = NULL,
                 mime = excluded.mime, size = excluded.size, staging = excluded.staging,
                 force_ocr = excluded.force_ocr, queued_at = excluded.queued_at",
            params![hash, mime, size as i64, staging, force_ocr, now_ms],
        )?;
        Ok(())
    }

    /// Makes a queued Job run with forced OCR.
    pub fn force_queued_job(&mut self, hash: &str) -> Result<()> {
        self.conn.execute(
            "UPDATE blobs SET force_ocr = 1 WHERE hash = ?1 AND job_state = 'queued'",
            [hash],
        )?;
        Ok(())
    }

    /// Takes the oldest queued Job and marks it extracting.
    pub fn start_next_job(&mut self) -> Result<Option<QueuedJob>> {
        let tx = self.conn.transaction()?;
        let job = tx
            .query_row(
                "SELECT hash, coalesce(mime, ''), staging, force_ocr FROM blobs
                 WHERE job_state = 'queued' ORDER BY queued_at, id LIMIT 1",
                [],
                |r| {
                    Ok(QueuedJob {
                        hash: r.get(0)?,
                        mime: r.get(1)?,
                        staging: r.get(2)?,
                        force_ocr: r.get(3)?,
                    })
                },
            )
            .optional()?;
        if let Some(job) = &job {
            tx.execute("UPDATE blobs SET job_state = 'extracting' WHERE hash = ?1", [&job.hash])?;
        }
        tx.commit()?;
        Ok(job)
    }

    /// Puts Jobs left extracting by a daemon that stopped back in the queue.
    pub fn requeue_interrupted(&mut self) -> Result<()> {
        self.conn
            .execute("UPDATE blobs SET job_state = 'queued' WHERE job_state = 'extracting'", [])?;
        Ok(())
    }

    /// Whether any Job is queued.
    pub fn has_queued_jobs(&self) -> Result<bool> {
        self.conn
            .query_row("SELECT EXISTS (SELECT 1 FROM blobs WHERE job_state = 'queued')", [], |r| {
                r.get(0)
            })
    }

    pub fn job_counts(&self) -> Result<JobCounts> {
        let mut counts = JobCounts::default();
        let mut stmt = self.conn.prepare("SELECT job_state, count(*) FROM blobs GROUP BY job_state")?;
        let rows = stmt.query_map([], |r| Ok((r.get::<_, String>(0)?, r.get::<_, u32>(1)?)))?;
        for row in rows {
            let (state, n) = row?;
            match parse_state(&state) {
                JobState::Queued => counts.queued = n,
                JobState::Extracting => counts.extracting = n,
                JobState::Indexed => counts.indexed = n,
                JobState::Failed => counts.failed = n,
            }
        }
        Ok(counts)
    }

    /// The most recently failed Jobs, newest first, each with the newest
    /// Sighting that still has a Location.
    pub fn recent_errors(&self, limit: usize) -> Result<Vec<JobError>> {
        let mut stmt = self.conn.prepare(
            "SELECT hash, coalesce(error, ''), coalesce(failed_at, 0) FROM blobs
             WHERE job_state = 'failed' ORDER BY failed_at DESC, id DESC LIMIT ?1",
        )?;
        let failed: Vec<(String, String, i64)> = stmt
            .query_map([limit as i64], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)))?
            .collect::<Result<_>>()?;
        let mut errors = Vec::new();
        for (hash, error, failed_at) in failed {
            let newest = self.newest_sighting(&hash)?;
            let (filename, sighting) = match newest {
                Some((_, filename, sighting)) => (filename, Some(sighting)),
                None => (String::new(), None),
            };
            errors.push(JobError { hash, error, failed_at, filename, sighting });
        }
        Ok(errors)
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
                 indexed_at = ?4, staging = NULL, force_ocr = 0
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

    /// Marks the Job failed with its error. A failed Blob has no text, so a
    /// failed re-extraction drops the text an earlier Job stored.
    pub fn fail_job(&mut self, hash: &str, error: &str, now_ms: i64) -> Result<()> {
        let tx = self.conn.transaction()?;
        tx.execute(
            "UPDATE blobs SET job_state = 'failed', error = ?2, failed_at = ?3, staging = NULL,
                 force_ocr = 0, method = NULL, language = NULL, indexed_at = NULL
             WHERE hash = ?1",
            params![hash, error, now_ms],
        )?;
        tx.execute("DELETE FROM blob_text WHERE rowid = (SELECT id FROM blobs WHERE hash = ?1)", [hash])?;
        tx.commit()
    }

    /// Text Search: one result per Blob, best match first. Returns the page
    /// and whether more results follow.
    pub fn text_search(
        &self,
        query: &str,
        offset: u32,
        limit: u32,
    ) -> Result<(Vec<SearchResult>, bool)> {
        let hits = match self.matching_blobs(query, offset, limit + 1) {
            Ok(hits) => hits,
            // A query that isn't valid FTS5 syntax is searched as a phrase.
            Err(e) if e.to_string().contains("fts5") => {
                self.matching_blobs(&as_phrase(query), offset, limit + 1)?
            }
            Err(e) => return Err(e),
        };
        let has_more = hits.len() > limit as usize;
        let mut results = Vec::new();
        for hit in hits.into_iter().take(limit as usize) {
            if let Some(result) = self.result_for(hit)? {
                results.push(result);
            }
        }
        Ok((results, has_more))
    }

    fn matching_blobs(&self, query: &str, offset: u32, limit: u32) -> Result<Vec<Hit>> {
        let sql = format!(
            "SELECT b.hash, b.method, b.language, snippet(blob_text, -1, '{MATCH_START}', '{MATCH_END}', '…', 24)
             FROM blob_text JOIN blobs b ON b.id = blob_text.rowid
             WHERE blob_text MATCH ?1
               AND EXISTS (SELECT 1 FROM sightings s JOIN locations l ON l.sighting_id = s.id
                           WHERE s.hash = b.hash)
             ORDER BY bm25(blob_text, 5.0, 1.0), b.id
             LIMIT ?2 OFFSET ?3"
        );
        let mut stmt = self.conn.prepare(&sql)?;
        let rows = stmt.query_map(params![query, limit, offset], |r| {
            Ok(Hit {
                hash: r.get(0)?,
                method: r.get(1)?,
                language: r.get(2)?,
                snippet: r.get(3)?,
            })
        })?;
        rows.collect()
    }

    /// The newest Sighting of a Blob that still has a Location, with its id
    /// and filename.
    fn newest_sighting(&self, hash: &str) -> Result<Option<(i64, String, SightingSummary)>> {
        let newest = self
            .conn
            .query_row(
                "SELECT s.id, s.account_key, a.id_hint, s.message_id, s.synthetic, s.filename,
                        s.subject, s.author, s.date, s.part_name
                 FROM sightings s JOIN accounts a ON a.key = s.account_key
                 WHERE s.hash = ?1
                   AND EXISTS (SELECT 1 FROM locations l WHERE l.sighting_id = s.id)
                 ORDER BY s.date DESC, s.id DESC
                 LIMIT 1",
                [hash],
                |r| {
                    Ok((
                        r.get::<_, i64>(0)?,
                        r.get::<_, String>(5)?,
                        SightingSummary {
                            account: Account {
                                key: r.get(1)?,
                                id_hint: r.get(2)?,
                            },
                            message_id: r.get(3)?,
                            synthetic: r.get(4)?,
                            part_name: r.get(9)?,
                            subject: r.get(6)?,
                            author: r.get(7)?,
                            date: r.get(8)?,
                            folders: Vec::new(),
                        },
                    ))
                },
            )
            .optional()?;
        let Some((sighting_id, filename, mut sighting)) = newest else {
            return Ok(None);
        };
        let mut stmt = self
            .conn
            .prepare("SELECT folder FROM locations WHERE sighting_id = ?1 ORDER BY folder")?;
        sighting.folders = stmt
            .query_map([sighting_id], |r| r.get(0))?
            .collect::<Result<_>>()?;
        Ok(Some((sighting_id, filename, sighting)))
    }

    fn result_for(&self, hit: Hit) -> Result<Option<SearchResult>> {
        let Some((_, filename, sighting)) = self.newest_sighting(&hit.hash)? else {
            return Ok(None);
        };
        let total: u32 = self.conn.query_row(
            "SELECT count(*) FROM sightings s
             WHERE s.hash = ?1 AND EXISTS (SELECT 1 FROM locations l WHERE l.sighting_id = s.id)",
            [&hit.hash],
            |r| r.get(0),
        )?;
        Ok(Some(SearchResult {
            hash: hit.hash,
            filename,
            snippet: hit.snippet,
            method: hit.method,
            language: hit.language,
            sighting,
            other_sightings: total.saturating_sub(1),
        }))
    }
}

struct Hit {
    hash: String,
    method: Option<String>,
    language: Option<String>,
    snippet: String,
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

fn parse_state(s: &str) -> JobState {
    match s {
        "queued" => JobState::Queued,
        "extracting" => JobState::Extracting,
        "indexed" => JobState::Indexed,
        _ => JobState::Failed,
    }
}
