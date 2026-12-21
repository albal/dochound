//! The Index: Blobs, Sightings, Locations and extracted text in SQLite + FTS5.

use std::path::Path;

use dochound_protocol::{
    Account, JobCounts, JobError, JobState, RebuildBlob, RecordSighting, SearchFilters, SearchResult,
    SightingSummary, SkipReason, SkippedCounts, SkippedSighting, VisualResult, MATCH_END, MATCH_START,
    MAX_REPLY_RESULTS_BYTES,
};
use rusqlite::types::Value;
use rusqlite::{params, params_from_iter, Connection, OptionalExtension};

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
    failed_at  INTEGER,
    failed_permanently INTEGER NOT NULL DEFAULT 0  -- the failed Job can never succeed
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
    skip_reason TEXT,                   -- encrypted | too_large | excluded_file_type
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

/// Reconcile folder sessions, for Message-IDs sent in batches. Temporary:
/// a session does not outlive the daemon.
const RECONCILE_SCHEMA: &str = "
CREATE TEMP TABLE IF NOT EXISTS reconcile_sessions (
    id          INTEGER PRIMARY KEY,
    account_key TEXT NOT NULL,
    folder      TEXT NOT NULL,
    started_at  INTEGER NOT NULL        -- ms since the Unix epoch
);
CREATE TEMP TABLE IF NOT EXISTS reconcile_seen (
    session    INTEGER NOT NULL,
    message_id TEXT NOT NULL,
    PRIMARY KEY (session, message_id)
) WITHOUT ROWID;
";

/// How long an unfinished Reconcile folder session is kept, in ms.
const RECONCILE_SESSION_MS: i64 = 60 * 60 * 1000;

/// Created on every open, so Indexes made before Visual Search gain it.
///
/// One row per image Blob the daemon has had the bytes of. `vector` is the
/// embedding `model` made, as little-endian f32s; it is NULL, with `error`
/// saying why, when none could be made. Rows whose model is not the
/// current one, or with no vector, are what a rebuild redoes (ADR-0003).
const EMBEDDINGS_SCHEMA: &str = "
CREATE TABLE IF NOT EXISTS image_embeddings (
    blob_id INTEGER PRIMARY KEY REFERENCES blobs(id) ON DELETE CASCADE,
    model   TEXT,
    dim     INTEGER,
    vector  BLOB,
    error   TEXT
);
CREATE INDEX IF NOT EXISTS image_embeddings_model ON image_embeddings(model);
";

/// Columns added to `image_embeddings` for rebuilding, each added to an
/// Index made before them.
const EMBEDDING_REBUILD_COLUMNS: [(&str, &str); 4] = [
    // A model Immich could not embed this image with although it was up:
    // the rebuild does not try it again with that model.
    ("failed_model", "TEXT"),
    // Embed-only work: 'queued' or 'running', NULL when there is none.
    ("embed_job", "TEXT"),
    // The staging file of queued or running embed-only work.
    ("embed_staging", "TEXT"),
    ("embed_queued_at", "INTEGER"),
];

/// SQL true for an `image_embeddings` row `e` that needs an embedding from
/// the model given as `?1`.
const NEEDS_EMBEDDING: &str =
    "(e.model IS NOT ?1 OR e.vector IS NULL) AND e.failed_model IS NOT ?1";

/// SQL true for a Blob `b` with a Sighting that has a Location: one the
/// add-on may be able to fetch again.
const HAS_LOCATED_SIGHTING: &str = "EXISTS (SELECT 1 FROM sightings s JOIN locations l ON l.sighting_id = s.id
    WHERE s.hash = b.hash)";

/// Adds `column` to `table` in an Index made before it existed.
fn add_column(conn: &Connection, table: &str, column: &str, kind: &str) -> Result<()> {
    let exists: bool = conn.query_row(
        "SELECT EXISTS (SELECT 1 FROM pragma_table_info(?1) WHERE name = ?2)",
        [table, column],
        |r| r.get(0),
    )?;
    if !exists {
        conn.execute_batch(&format!("ALTER TABLE {table} ADD COLUMN {column} {kind}"))?;
    }
    Ok(())
}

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

/// What a clean-up removed: Sightings left with no Location, and then
/// Blobs left with no Sighting, with their text.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Removed {
    pub locations: u32,
    pub sightings: u32,
    pub blobs: u32,
    /// Staging files of the queued Jobs and embed-only work dropped with
    /// their Blobs, for the daemon to delete.
    pub staging: Vec<String>,
}

/// The outcome of Reconcile folder.
#[derive(Debug, Clone)]
pub struct Reconciled {
    pub removed: Removed,
    /// No message was listed although the folder has Locations, so none
    /// were removed: an unsynced folder looks empty.
    pub listed_empty: bool,
    pub skipped: Vec<SkippedSighting>,
    pub has_more_skipped: bool,
}

/// Embed-only work taken from the queue to run.
#[derive(Debug, Clone)]
pub struct EmbedJob {
    pub hash: String,
    pub staging: Option<String>,
}

/// A Blob row as the daemon needs it.
#[derive(Debug, Clone)]
pub struct BlobRow {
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
        conn.execute_batch(RECONCILE_SCHEMA)?;
        conn.execute_batch(EMBEDDINGS_SCHEMA)?;
        for (column, kind) in EMBEDDING_REBUILD_COLUMNS {
            add_column(&conn, "image_embeddings", column, kind)?;
        }
        // Jobs that failed before this column existed stay worth retrying.
        add_column(&conn, "blobs", "failed_permanently", "INTEGER NOT NULL DEFAULT 0")?;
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

    /// Records a Sighting and its Location. Returns true if the Sighting is
    /// new, and what was cleaned up: a Sighting that changed Blob, or became
    /// a Skipped Sighting, may leave its old Blob with no Sighting.
    pub fn record_sighting(&mut self, s: &RecordSighting) -> Result<(bool, Removed)> {
        let tx = self.conn.transaction()?;
        tx.execute(
            "INSERT INTO accounts (key, id_hint) VALUES (?1, ?2)
             ON CONFLICT (key) DO UPDATE SET id_hint = coalesce(excluded.id_hint, id_hint)",
            params![s.account.key, s.account.id_hint],
        )?;
        let existing: Option<(i64, Option<String>)> = tx
            .query_row(
                "SELECT id, hash FROM sightings
                 WHERE account_key = ?1 AND message_id = ?2 AND part_name = ?3",
                params![s.account.key, s.message_id, s.part_name],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )
            .optional()?;
        let skip_reason = s.skip_reason.map(to_sql_text);
        let mut removed = Removed::default();
        let sighting_id = match &existing {
            Some((id, old_hash)) => {
                tx.execute(
                    "UPDATE sightings SET synthetic = ?2, hash = ?3, filename = ?4,
                         subject = ?5, author = ?6, date = ?7, skip_reason = ?8
                     WHERE id = ?1",
                    params![id, s.synthetic, s.hash, s.filename, s.subject, s.author, s.date, skip_reason],
                )?;
                // A Sighting that changed Blob, or became a Skipped
                // Sighting, no longer lends its filename to the old Blob,
                // which may now have no Sighting at all.
                if let Some(old) = old_hash.as_ref().filter(|h| s.hash.as_ref() != Some(*h)) {
                    removed = delete_unsighted_blobs(&tx, std::slice::from_ref(old))?;
                }
                *id
            }
            None => {
                tx.execute(
                    "INSERT INTO sightings (account_key, message_id, synthetic, part_name,
                         hash, filename, subject, author, date, skip_reason)
                     VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10)",
                    params![
                        s.account.key,
                        s.message_id,
                        s.synthetic,
                        s.part_name,
                        s.hash,
                        s.filename,
                        s.subject,
                        s.author,
                        s.date,
                        skip_reason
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
        Ok((existing.is_none(), removed))
    }

    /// Removes a folder from every Sighting of one message, then cleans up
    /// (see [`Removed`]).
    pub fn remove_location(
        &mut self,
        account_key: &str,
        message_id: &str,
        folder: &str,
    ) -> Result<Removed> {
        let tx = self.conn.transaction()?;
        let locations = tx.execute(
            "DELETE FROM locations WHERE folder = ?3 AND sighting_id IN (
                 SELECT id FROM sightings WHERE account_key = ?1 AND message_id = ?2)",
            params![account_key, message_id, folder],
        )?;
        let mut removed = clean_up(&tx, account_key, Some(message_id))?;
        removed.locations = locations as u32;
        tx.commit()?;
        Ok(removed)
    }

    /// Removes `folder` from the Sightings of one message whose part is not
    /// in `part_names`, then cleans up.
    pub fn reconcile_message(
        &mut self,
        account_key: &str,
        message_id: &str,
        folder: &str,
        part_names: &[String],
    ) -> Result<Removed> {
        let tx = self.conn.transaction()?;
        let parts: Vec<(i64, String)> = tx
            .prepare(
                "SELECT s.id, s.part_name FROM sightings s JOIN locations l ON l.sighting_id = s.id
                 WHERE s.account_key = ?1 AND s.message_id = ?2 AND l.folder = ?3",
            )?
            .query_map(params![account_key, message_id, folder], |r| Ok((r.get(0)?, r.get(1)?)))?
            .collect::<Result<_>>()?;
        let mut locations = 0;
        for (id, _) in parts.iter().filter(|(_, p)| !part_names.contains(p)) {
            locations += tx.execute(
                "DELETE FROM locations WHERE sighting_id = ?1 AND folder = ?2",
                params![id, folder],
            )?;
        }
        let mut removed = clean_up(&tx, account_key, Some(message_id))?;
        removed.locations = locations as u32;
        tx.commit()?;
        Ok(removed)
    }

    /// Moves the Sightings of one message from `folder` to `to_folder` in
    /// `to_account` (the same Account if `None`). Returns how many moved.
    pub fn move_location(
        &mut self,
        account_key: &str,
        message_id: &str,
        folder: &str,
        to_folder: &str,
        to_account: Option<&Account>,
    ) -> Result<(u32, Removed)> {
        let tx = self.conn.transaction()?;
        let moving: Vec<(i64, String)> = tx
            .prepare(
                "SELECT s.id, s.part_name FROM sightings s JOIN locations l ON l.sighting_id = s.id
                 WHERE s.account_key = ?1 AND s.message_id = ?2 AND l.folder = ?3",
            )?
            .query_map(params![account_key, message_id, folder], |r| Ok((r.get(0)?, r.get(1)?)))?
            .collect::<Result<_>>()?;
        let target = to_account.filter(|a| a.key != account_key);
        if let Some(a) = target {
            tx.execute(
                "INSERT INTO accounts (key, id_hint) VALUES (?1, ?2)
                 ON CONFLICT (key) DO UPDATE SET id_hint = coalesce(excluded.id_hint, id_hint)",
                params![a.key, a.id_hint],
            )?;
        }
        for (id, part_name) in &moving {
            tx.execute("DELETE FROM locations WHERE sighting_id = ?1 AND folder = ?2", params![id, folder])?;
            let to_id = match target {
                None => *id,
                Some(a) => {
                    tx.execute(
                        "INSERT OR IGNORE INTO sightings (account_key, message_id, synthetic, part_name,
                             hash, filename, subject, author, date, skip_reason)
                         SELECT ?2, message_id, synthetic, part_name, hash, filename, subject,
                             author, date, skip_reason
                         FROM sightings WHERE id = ?1",
                        params![id, a.key],
                    )?;
                    tx.query_row(
                        "SELECT id FROM sightings WHERE account_key = ?1 AND message_id = ?2 AND part_name = ?3",
                        params![a.key, message_id, part_name],
                        |r| r.get(0),
                    )?
                }
            };
            tx.execute(
                "INSERT OR IGNORE INTO locations (sighting_id, folder) VALUES (?1, ?2)",
                params![to_id, to_folder],
            )?;
        }
        let removed = clean_up(&tx, account_key, Some(message_id))?;
        tx.commit()?;
        Ok((moving.len() as u32, removed))
    }

    /// Starts a Reconcile folder session, forgetting sessions left
    /// unfinished for too long.
    pub fn begin_reconcile(&mut self, account_key: &str, folder: &str, now_ms: i64) -> Result<u64> {
        let tx = self.conn.transaction()?;
        tx.execute(
            "DELETE FROM reconcile_seen WHERE session IN (
                 SELECT id FROM reconcile_sessions WHERE started_at < ?1)",
            [now_ms - RECONCILE_SESSION_MS],
        )?;
        tx.execute("DELETE FROM reconcile_sessions WHERE started_at < ?1", [now_ms - RECONCILE_SESSION_MS])?;
        tx.execute(
            "INSERT INTO reconcile_sessions (account_key, folder, started_at) VALUES (?1, ?2, ?3)",
            params![account_key, folder, now_ms],
        )?;
        let id = tx.last_insert_rowid() as u64;
        tx.commit()?;
        Ok(id)
    }

    /// Adds Message-IDs to a session. False if there is no such session
    /// for this Account and folder.
    pub fn add_to_reconcile(
        &mut self,
        session: u64,
        account_key: &str,
        folder: &str,
        message_ids: &[String],
    ) -> Result<bool> {
        let tx = self.conn.transaction()?;
        let exists: bool = tx.query_row(
            "SELECT EXISTS (SELECT 1 FROM reconcile_sessions
                            WHERE id = ?1 AND account_key = ?2 AND folder = ?3)",
            params![session as i64, account_key, folder],
            |r| r.get(0),
        )?;
        if !exists {
            return Ok(false);
        }
        {
            let mut insert = tx.prepare(
                "INSERT OR IGNORE INTO reconcile_seen (session, message_id) VALUES (?1, ?2)",
            )?;
            for id in message_ids {
                insert.execute(params![session as i64, id])?;
            }
        }
        tx.commit()?;
        Ok(true)
    }

    /// Ends a session: removes the folder as a Location from every Sighting
    /// of the Account whose message the session did not list, cleans up,
    /// and lists the Skipped Sightings left in the folder. A session that
    /// listed no message removes nothing from a folder that has Locations:
    /// Thunderbird lists an IMAP folder it has not synced yet as empty.
    pub fn finish_reconcile(&mut self, session: u64, account_key: &str, folder: &str) -> Result<Reconciled> {
        let tx = self.conn.transaction()?;
        let listed_empty: bool = tx.query_row(
            "SELECT NOT EXISTS (SELECT 1 FROM reconcile_seen WHERE session = ?1)
                 AND EXISTS (SELECT 1 FROM locations l JOIN sightings s ON s.id = l.sighting_id
                             WHERE s.account_key = ?2 AND l.folder = ?3)",
            params![session as i64, account_key, folder],
            |r| r.get(0),
        )?;
        let mut removed = Removed::default();
        if !listed_empty {
            let locations = tx.execute(
                "DELETE FROM locations WHERE folder = ?3 AND sighting_id IN (
                     SELECT s.id FROM sightings s
                     WHERE s.account_key = ?2 AND s.message_id NOT IN (
                         SELECT message_id FROM reconcile_seen WHERE session = ?1))",
                params![session as i64, account_key, folder],
            )?;
            removed = clean_up(&tx, account_key, None)?;
            removed.locations = locations as u32;
        }
        tx.execute("DELETE FROM reconcile_seen WHERE session = ?1", [session as i64])?;
        tx.execute("DELETE FROM reconcile_sessions WHERE id = ?1", [session as i64])?;

        let mut page = PageBuilder::new(0);
        let mut more_rows = false;
        {
            let mut stmt = tx.prepare(
                "SELECT s.message_id, s.synthetic, s.part_name, s.filename, s.skip_reason
                 FROM sightings s JOIN locations l ON l.sighting_id = s.id
                 WHERE s.account_key = ?1 AND l.folder = ?2 AND s.skip_reason IS NOT NULL
                 ORDER BY s.message_id, s.part_name",
            )?;
            let mut rows = stmt.query(params![account_key, folder])?;
            while let Some(r) = rows.next()? {
                if page.full {
                    more_rows = true;
                    break;
                }
                page.push(Some(SkippedSighting {
                    message_id: r.get(0)?,
                    synthetic: r.get(1)?,
                    part_name: r.get(2)?,
                    filename: shorten(r.get(3)?),
                    skip_reason: from_sql_text(r, 4)?,
                }));
            }
        }
        let skipped = page.finish(more_rows);
        tx.commit()?;
        Ok(Reconciled {
            removed,
            listed_empty,
            has_more_skipped: skipped.next_offset.is_some(),
            skipped: skipped.items,
        })
    }

    pub fn blob(&self, hash: &str) -> Result<Option<BlobRow>> {
        self.conn
            .query_row(
                "SELECT id, job_state, error FROM blobs WHERE hash = ?1",
                [hash],
                |r| {
                    Ok(BlobRow {
                        id: r.get(0)?,
                        job_state: from_sql_text(r, 1)?,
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
        self.conn
            .execute("UPDATE image_embeddings SET embed_job = 'queued' WHERE embed_job = 'running'", [])?;
        Ok(())
    }

    /// The staging files that queued or running Jobs and embed-only work
    /// still need.
    pub fn staging_in_use(&self) -> Result<Vec<String>> {
        self.conn
            .prepare(
                "SELECT staging FROM blobs WHERE staging IS NOT NULL
                 UNION SELECT embed_staging FROM image_embeddings WHERE embed_staging IS NOT NULL",
            )?
            .query_map([], |r| r.get(0))?
            .collect()
    }

    /// Whether any Job, or any embed-only work, is queued.
    pub fn has_queued_jobs(&self) -> Result<bool> {
        self.conn.query_row(
            "SELECT EXISTS (SELECT 1 FROM blobs WHERE job_state = 'queued')
                 OR EXISTS (SELECT 1 FROM image_embeddings WHERE embed_job = 'queued')",
            [],
            |r| r.get(0),
        )
    }

    /// Whether embed-only work for the Blob is queued or running.
    pub fn has_embed_job(&self, hash: &str) -> Result<bool> {
        self.conn.query_row(
            "SELECT EXISTS (SELECT 1 FROM image_embeddings e JOIN blobs b ON b.id = e.blob_id
                 WHERE b.hash = ?1 AND e.embed_job IS NOT NULL)",
            [hash],
            |r| r.get(0),
        )
    }

    /// Queues embed-only work for a Blob the Index has, keeping its
    /// staging file for it.
    pub fn queue_embed_job(&mut self, hash: &str, staging: &str, now_ms: i64) -> Result<()> {
        self.conn.execute(
            "INSERT INTO image_embeddings (blob_id, embed_job, embed_staging, embed_queued_at)
             SELECT id, 'queued', ?2, ?3 FROM blobs WHERE hash = ?1
             ON CONFLICT (blob_id) DO UPDATE SET embed_job = 'queued',
                 embed_staging = excluded.embed_staging, embed_queued_at = excluded.embed_queued_at",
            params![hash, staging, now_ms],
        )?;
        Ok(())
    }

    /// Takes the oldest queued embed-only work and marks it running. Call
    /// it only when no ordinary Job is queued: those go first.
    pub fn start_next_embed_job(&mut self) -> Result<Option<EmbedJob>> {
        let tx = self.conn.transaction()?;
        let job = tx
            .query_row(
                "SELECT b.hash, e.embed_staging, e.blob_id FROM image_embeddings e JOIN blobs b ON b.id = e.blob_id
                 WHERE e.embed_job = 'queued' ORDER BY e.embed_queued_at, e.blob_id LIMIT 1",
                [],
                |r| Ok((EmbedJob { hash: r.get(0)?, staging: r.get(1)? }, r.get::<_, i64>(2)?)),
            )
            .optional()?;
        if let Some((_, id)) = &job {
            tx.execute("UPDATE image_embeddings SET embed_job = 'running' WHERE blob_id = ?1", [id])?;
        }
        tx.commit()?;
        Ok(job.map(|(j, _)| j))
    }

    /// Ends the Blob's embed-only work.
    pub fn finish_embed_job(&mut self, hash: &str) -> Result<()> {
        self.conn.execute(
            "UPDATE image_embeddings SET embed_job = NULL, embed_staging = NULL, embed_queued_at = NULL
             WHERE blob_id = (SELECT id FROM blobs WHERE hash = ?1)",
            [hash],
        )?;
        Ok(())
    }

    /// Records that Immich, though up, could not embed the image with
    /// `model`, so the rebuild doesn't ask for it again.
    pub fn embedding_failed_for_model(&mut self, hash: &str, model: &str) -> Result<()> {
        self.conn.execute(
            "UPDATE image_embeddings SET failed_model = ?2
             WHERE blob_id = (SELECT id FROM blobs WHERE hash = ?1)",
            params![hash, model],
        )?;
        Ok(())
    }

    /// Image Blobs that need an embedding from `model` and that the add-on
    /// can fetch, with hashes after `after`, in hash order (see
    /// [`dochound_protocol::EmbeddingsToRebuild`]). Returns the page and
    /// the `after` of the next one.
    pub fn embeddings_to_rebuild(
        &self,
        model: &str,
        after: Option<&str>,
        limit: u32,
    ) -> Result<(Vec<RebuildBlob>, Option<String>)> {
        let mut stmt = self.conn.prepare(&format!(
            "SELECT b.hash FROM image_embeddings e JOIN blobs b ON b.id = e.blob_id
             WHERE {NEEDS_EMBEDDING} AND e.embed_job IS NULL
               AND b.job_state NOT IN ('queued', 'extracting')
               AND {HAS_LOCATED_SIGHTING} AND b.hash > ?2
             ORDER BY b.hash LIMIT ?3"
        ))?;
        let hashes: Vec<String> = stmt
            .query_map(params![model, after.unwrap_or(""), i64::from(limit) + 1], |r| r.get(0))?
            .collect::<Result<_>>()?;
        let more = hashes.len() > limit as usize;
        let mut page = PageBuilder::new(0);
        let mut last = None;
        for hash in hashes.into_iter().take(limit as usize) {
            let Some((sighting, _)) = self.card_for(&hash, &SearchFilters::default())? else {
                continue;
            };
            page.push(Some(RebuildBlob { hash: hash.clone(), sighting }));
            if page.full {
                break;
            }
            last = Some(hash);
        }
        let more = more || page.full;
        let page = page.finish(false);
        Ok((page.items, last.filter(|_| more)))
    }

    /// How many image Blobs the add-on can fetch still need an embedding
    /// from `model` (counting those queued), and how many have embed-only
    /// work queued or running.
    pub fn rebuild_counts(&self, model: &str) -> Result<(u32, u32)> {
        self.conn.query_row(
            &format!(
                "SELECT coalesce(sum({NEEDS_EMBEDDING} AND (e.embed_job IS NOT NULL OR {HAS_LOCATED_SIGHTING})), 0),
                        coalesce(sum(e.embed_job IS NOT NULL), 0)
                 FROM image_embeddings e JOIN blobs b ON b.id = e.blob_id"
            ),
            [model],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )
    }

    pub fn job_counts(&self) -> Result<JobCounts> {
        let mut counts = JobCounts::default();
        let mut stmt = self.conn.prepare("SELECT job_state, count(*) FROM blobs GROUP BY job_state")?;
        let rows = stmt.query_map([], |r| Ok((from_sql_text(r, 0)?, r.get::<_, u32>(1)?)))?;
        for row in rows {
            let (state, n) = row?;
            match state {
                JobState::Queued => counts.queued = n,
                JobState::Extracting => counts.extracting = n,
                JobState::Indexed => counts.indexed = n,
                JobState::Failed => counts.failed = n,
            }
        }
        counts.failed_permanently = self.conn.query_row(
            "SELECT count(*) FROM blobs WHERE job_state = 'failed' AND failed_permanently",
            [],
            |r| r.get(0),
        )?;
        Ok(counts)
    }

    /// Skipped Sightings by reason.
    pub fn skipped_counts(&self) -> Result<SkippedCounts> {
        let mut counts = SkippedCounts::default();
        let mut stmt = self.conn.prepare(
            "SELECT skip_reason, count(*) FROM sightings
             WHERE skip_reason IS NOT NULL GROUP BY skip_reason",
        )?;
        let rows = stmt.query_map([], |r| Ok((from_sql_text(r, 0)?, r.get::<_, u32>(1)?)))?;
        for row in rows {
            let (reason, n) = row?;
            match reason {
                SkipReason::Encrypted => counts.encrypted = n,
                SkipReason::TooLarge => counts.too_large = n,
                SkipReason::ExcludedFileType => counts.excluded_file_type = n,
            }
        }
        Ok(counts)
    }

    /// The most recently failed Jobs, newest first, each with the newest
    /// Sighting that still has a Location.
    pub fn recent_errors(&self, limit: usize) -> Result<Vec<JobError>> {
        let mut stmt = self.conn.prepare(
            "SELECT hash, coalesce(error, ''), coalesce(failed_at, 0), failed_permanently FROM blobs
             WHERE job_state = 'failed' ORDER BY failed_at DESC, id DESC LIMIT ?1",
        )?;
        let failed: Vec<(String, String, i64, bool)> = stmt
            .query_map([limit as i64], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)))?
            .collect::<Result<_>>()?;
        let mut errors = Vec::new();
        for (hash, error, failed_at, permanent) in failed {
            let newest = self.passing_sightings(&hash, &SearchFilters::default(), 1, 0)?.pop();
            let sighting = match newest {
                Some((id, summary)) => Some(self.with_folders(id, summary)?),
                None => None,
            };
            let filename = sighting.as_ref().map(|s| s.filename.clone()).unwrap_or_default();
            errors.push(JobError { hash, error, failed_at, filename, sighting, permanent });
        }
        Ok(errors)
    }

    /// Stores a Job's extracted text, replacing any the Blob had. The Job
    /// stays extracting until [`Self::mark_indexed`].
    pub fn store_text(&mut self, hash: &str, method: &str, language: Option<&str>, text: &str) -> Result<()> {
        let tx = self.conn.transaction()?;
        tx.execute(
            "UPDATE blobs SET method = ?2, language = ?3 WHERE hash = ?1",
            params![hash, method, language],
        )?;
        let id: Option<i64> =
            tx.query_row("SELECT id FROM blobs WHERE hash = ?1", [hash], |r| r.get(0)).optional()?;
        // The Blob was cleaned up while its Job ran: the text has no home.
        let Some(id) = id else { return Ok(()) };
        tx.execute("DELETE FROM blob_text WHERE rowid = ?1", [id])?;
        tx.execute(
            "INSERT INTO blob_text (rowid, filenames, text) VALUES (?1, '', ?2)",
            params![id, text],
        )?;
        refresh_filenames(&tx, hash)?;
        tx.commit()
    }

    /// Ends a Job whose text is stored: marks it indexed.
    pub fn mark_indexed(&mut self, hash: &str, now_ms: i64) -> Result<()> {
        self.conn.execute(
            "UPDATE blobs SET job_state = 'indexed', error = NULL, indexed_at = ?2, staging = NULL,
                 force_ocr = 0
             WHERE hash = ?1",
            params![hash, now_ms],
        )?;
        Ok(())
    }

    /// Marks the Job failed with its error, `permanent` when no retry can
    /// fix it. A Blob that had text from an earlier Job keeps it, still
    /// searchable: text is replaced only once a new Job succeeds (ADR-0002).
    pub fn fail_job(&mut self, hash: &str, error: &str, permanent: bool, now_ms: i64) -> Result<()> {
        self.conn.execute(
            "UPDATE blobs SET job_state = 'failed', error = ?2, failed_at = ?3, staging = NULL,
                 force_ocr = 0, failed_permanently = ?4
             WHERE hash = ?1",
            params![hash, error, now_ms, permanent],
        )?;
        Ok(())
    }

    /// Records that the Blob is an image, with its embedding from `model`
    /// or, when there is none, why not. A failure keeps any embedding the
    /// Blob already has.
    pub fn store_embedding(
        &mut self,
        hash: &str,
        model: Option<&str>,
        embedding: std::result::Result<&[f32], &str>,
    ) -> Result<()> {
        let (dim, vector, error) = match embedding {
            Ok(v) => (Some(v.len() as i64), Some(encode_vector(v)), None),
            Err(e) => (None, None, Some(e)),
        };
        self.conn.execute(
            "INSERT INTO image_embeddings (blob_id, model, dim, vector, error)
             SELECT id, ?2, ?3, ?4, ?5 FROM blobs WHERE hash = ?1
             ON CONFLICT (blob_id) DO UPDATE SET model = excluded.model, dim = excluded.dim,
                 vector = excluded.vector, error = excluded.error, failed_model = NULL
             -- A failure never replaces an embedding the Blob already has.
             WHERE excluded.vector IS NOT NULL OR image_embeddings.vector IS NULL",
            params![hash, model, dim, vector, error],
        )?;
        Ok(())
    }

    /// Whether the Blob has an embedding from `model`.
    pub fn has_embedding(&self, hash: &str, model: &str) -> Result<bool> {
        self.conn.query_row(
            "SELECT EXISTS (SELECT 1 FROM image_embeddings e JOIN blobs b ON b.id = e.blob_id
                 WHERE b.hash = ?1 AND e.model = ?2 AND e.vector IS NOT NULL)",
            params![hash, model],
            |r| r.get(0),
        )
    }

    /// How many image Blobs have an embedding from `model`, and how many
    /// image Blobs there are.
    pub fn embedding_counts(&self, model: &str) -> Result<(u32, u32)> {
        self.conn.query_row(
            "SELECT coalesce(sum(model = ?1 AND vector IS NOT NULL), 0), count(*) FROM image_embeddings",
            [model],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )
    }

    /// Visual Search: image Blobs with an embedding from `model` and a
    /// Sighting passing the filters, most similar to `query` first.
    pub fn visual_search(
        &self,
        query: &[f32],
        model: &str,
        filters: &SearchFilters,
        offset: u32,
        limit: u32,
    ) -> Result<Page<VisualResult>> {
        let (clause, mut args) = filter_sql(filters);
        args.insert(0, Value::Text(model.to_string()));
        let sql = format!(
            "SELECT b.hash, e.vector FROM image_embeddings e JOIN blobs b ON b.id = e.blob_id
             WHERE e.model = ? AND e.vector IS NOT NULL
               AND EXISTS (SELECT 1 FROM sightings s WHERE s.hash = b.hash AND {clause})
             ORDER BY b.id"
        );
        let mut stmt = self.conn.prepare(&sql)?;
        let rows = stmt.query_map(params_from_iter(args), |r| {
            Ok((r.get::<_, String>(0)?, r.get::<_, Vec<u8>>(1)?))
        })?;
        let mut ranked = Vec::new();
        for row in rows {
            let (hash, vector) = row?;
            if let Some(score) = crate::visual::cosine(query, &decode_vector(&vector)) {
                ranked.push((score, hash));
            }
        }
        // Stable, so equal scores keep the Index's order.
        ranked.sort_by(|a, b| b.0.total_cmp(&a.0));
        let more_rows = ranked.len() > (offset + limit) as usize;
        let mut page = PageBuilder::new(offset);
        for (score, hash) in ranked.into_iter().skip(offset as usize).take(limit as usize) {
            if page.full {
                break;
            }
            let result = self.card_for(&hash, filters)?.map(|(sighting, other_sightings)| VisualResult {
                hash,
                filename: sighting.filename.clone(),
                score,
                sighting,
                other_sightings,
            });
            page.push(result);
        }
        Ok(page.finish(more_rows))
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
                    s.subject, s.author, s.date, s.part_name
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
                    part_name: r.get(9)?,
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

    /// What a result card shows of a Blob's Sightings: the newest passing
    /// the filters, and how many others pass. `None` if none pass.
    fn card_for(&self, hash: &str, filters: &SearchFilters) -> Result<Option<(SightingSummary, u32)>> {
        let Some((id, newest)) = self.passing_sightings(hash, filters, 1, 0)?.pop() else {
            return Ok(None);
        };
        let sighting = self.with_folders(id, newest)?;
        let (clause, mut args) = filter_sql(filters);
        args.insert(0, Value::Text(hash.to_string()));
        let total: u32 = self.conn.query_row(
            &format!("SELECT count(*) FROM sightings s WHERE s.hash = ? AND {clause}"),
            params_from_iter(args),
            |r| r.get(0),
        )?;
        Ok(Some((sighting, total.saturating_sub(1))))
    }

    fn result_for(&self, hit: Hit, filters: &SearchFilters) -> Result<Option<SearchResult>> {
        let Some((sighting, other_sightings)) = self.card_for(&hit.hash, filters)? else {
            return Ok(None);
        };
        Ok(Some(SearchResult {
            hash: hit.hash,
            filename: sighting.filename.clone(),
            snippet: shorten_to(hit.snippet, MAX_SNIPPET_CHARS),
            method: hit.method,
            language: hit.language,
            sighting,
            other_sightings,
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

/// Deletes the Sightings of one Account (of one message, if given) that have
/// no Location left, then the Blobs those Sightings leave with no Sighting.
fn clean_up(conn: &Connection, account_key: &str, message_id: Option<&str>) -> Result<Removed> {
    const ORPHANS: &str = "FROM sightings s
         WHERE s.account_key = ?1 AND (?2 IS NULL OR s.message_id = ?2)
           AND NOT EXISTS (SELECT 1 FROM locations l WHERE l.sighting_id = s.id)";
    let hashes: Vec<String> = conn
        .prepare(&format!("SELECT DISTINCT s.hash {ORPHANS} AND s.hash IS NOT NULL"))?
        .query_map(params![account_key, message_id], |r| r.get(0))?
        .collect::<Result<_>>()?;
    let sightings = conn.execute(
        &format!("DELETE FROM sightings WHERE id IN (SELECT s.id {ORPHANS})"),
        params![account_key, message_id],
    )?;
    let mut removed = delete_unsighted_blobs(conn, &hashes)?;
    removed.sightings = sightings as u32;
    Ok(removed)
}

/// Of these Blobs, deletes those with no Sighting left, with their text and
/// any image embedding.
/// The others keep only the filenames of the Sightings they still have.
fn delete_unsighted_blobs(conn: &Connection, hashes: &[String]) -> Result<Removed> {
    let mut removed = Removed::default();
    for hash in hashes {
        let sighted: bool =
            conn.query_row("SELECT EXISTS (SELECT 1 FROM sightings WHERE hash = ?1)", [hash], |r| r.get(0))?;
        if sighted {
            refresh_filenames(conn, hash)?;
            continue;
        }
        let blob: Option<(i64, String, Option<String>)> = conn
            .query_row("SELECT id, job_state, staging FROM blobs WHERE hash = ?1", [hash], |r| {
                Ok((r.get(0)?, r.get(1)?, r.get(2)?))
            })
            .optional()?;
        let Some((id, state, staging)) = blob else { continue };
        // Queued embed-only work goes too; running work owns its file.
        let embed_staging: Option<String> = conn
            .query_row(
                "SELECT embed_staging FROM image_embeddings WHERE blob_id = ?1 AND embed_job = 'queued'",
                [id],
                |r| r.get(0),
            )
            .optional()?
            .flatten();
        removed.staging.extend(embed_staging);
        conn.execute("DELETE FROM blob_text WHERE rowid = ?1", [id])?;
        conn.execute("DELETE FROM image_embeddings WHERE blob_id = ?1", [id])?;
        conn.execute("DELETE FROM blobs WHERE id = ?1", [id])?;
        removed.blobs += 1;
        // An extracting Job owns its staging file and deletes it when it ends.
        if state == "queued" {
            removed.staging.extend(staging);
        }
    }
    Ok(removed)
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

/// A protocol enum, such as a [`JobState`] or [`SkipReason`], as the Index
/// stores it: its name in the protocol, such as `too_large`.
fn to_sql_text<T: serde::Serialize>(value: T) -> String {
    match serde_json::to_value(value) {
        Ok(serde_json::Value::String(s)) => s,
        other => unreachable!("a protocol enum is stored by name, not {other:?}"),
    }
}

/// Reads a protocol enum stored by [`to_sql_text`]. A name this daemon does
/// not know is an error, never a guess.
fn from_sql_text<T: serde::de::DeserializeOwned>(row: &rusqlite::Row<'_>, column: usize) -> Result<T> {
    let text: String = row.get(column)?;
    serde_json::from_value(serde_json::Value::String(text)).map_err(|e| {
        rusqlite::Error::FromSqlConversionFailure(column, rusqlite::types::Type::Text, Box::new(e))
    })
}

fn encode_vector(v: &[f32]) -> Vec<u8> {
    v.iter().flat_map(|x| x.to_le_bytes()).collect()
}

fn decode_vector(bytes: &[u8]) -> Vec<f32> {
    bytes.as_chunks::<4>().0.iter().map(|c| f32::from_le_bytes(*c)).collect()
}
