//! The DocHound daemon: owns the Index and answers the request protocol.
//!
//! [`Daemon::handle`] is the protocol seam: one [`Request`] in, one [`Reply`]
//! out. [`server`] puts it on a `0600` Unix socket.

use std::fs::{self, File};
use std::io::{self, Read};
use std::os::unix::fs::DirBuilderExt;
use std::path::{Path, PathBuf};
use std::sync::Mutex;
use std::time::{SystemTime, UNIX_EPOCH};

use dochound_protocol::paths::Paths;
use dochound_protocol::{
    CheckBlob, ErrorCode, JobState, ListSightings, RecordSighting, Reply, Request, SearchFilters,
    TextSearch, UploadBlob,
};
use sha2::{Digest, Sha256};

pub mod extract;
pub mod index;
pub mod server;

use extract::{Extractor, Pipeline};
use index::Index;

pub struct Daemon {
    index: Mutex<Index>,
    staging_dir: PathBuf,
    extractor: Box<dyn Extractor>,
}

impl Daemon {
    /// Opens (or creates) the Index under `paths.data_dir`.
    pub fn open(paths: &Paths) -> io::Result<Self> {
        Self::with_extractor(paths, Box::new(Pipeline::default()))
    }

    pub fn with_extractor(paths: &Paths, extractor: Box<dyn Extractor>) -> io::Result<Self> {
        create_private_dir(&paths.data_dir)?;
        create_private_dir(&paths.staging_dir)?;
        let index = Index::open(&paths.data_dir.join("index.sqlite3")).map_err(io::Error::other)?;
        Ok(Daemon {
            index: Mutex::new(index),
            staging_dir: paths.staging_dir.clone(),
            extractor,
        })
    }

    pub fn handle(&self, request: Request) -> Reply {
        let result = match request {
            Request::CheckBlob(c) => self.check_blob(&c),
            Request::RecordSighting(s) => self.record_sighting(&s),
            Request::UploadBlob(u) => self.upload_blob(&u),
            Request::TextSearch(q) => self.text_search(&q),
            Request::ListSightings(l) => self.list_sightings(&l),
        };
        result.unwrap_or_else(|e| e)
    }

    fn index(&self) -> std::sync::MutexGuard<'_, Index> {
        self.index.lock().unwrap_or_else(|p| p.into_inner())
    }

    fn text_search(&self, q: &TextSearch) -> Result<Reply, Reply> {
        check_filters(&q.filters)?;
        let page = self
            .index()
            .text_search(&q.query, &q.filters, q.offset, q.limit.clamp(1, MAX_PAGE))
            .map_err(internal)?;
        Ok(Reply::SearchResults {
            results: page.items,
            has_more: page.next_offset.is_some(),
            next_offset: page.next_offset,
        })
    }

    fn list_sightings(&self, l: &ListSightings) -> Result<Reply, Reply> {
        check_hash_format(&l.hash)?;
        check_filters(&l.filters)?;
        let page = self
            .index()
            .list_sightings(&l.hash, &l.filters, l.offset, l.limit.clamp(1, MAX_PAGE))
            .map_err(internal)?;
        Ok(Reply::Sightings {
            sightings: page.items,
            has_more: page.next_offset.is_some(),
            next_offset: page.next_offset,
        })
    }

    fn check_blob(&self, c: &CheckBlob) -> Result<Reply, Reply> {
        check_hash_format(&c.hash)?;
        let job = self.index().blob(&c.hash).map_err(internal)?.map(|b| b.job_state);
        let known = matches!(job, Some(state) if state != JobState::Failed);
        Ok(Reply::BlobChecked { known, job })
    }

    fn record_sighting(&self, s: &RecordSighting) -> Result<Reply, Reply> {
        if s.account.key.is_empty() || s.message_id.is_empty() || s.folder.is_empty() {
            return Err(Reply::error(
                ErrorCode::BadRequest,
                "account key, message_id and folder are required",
            ));
        }
        if let Some(hash) = &s.hash {
            check_hash_format(hash)?;
        }
        let created = self.index().record_sighting(s).map_err(internal)?;
        Ok(Reply::SightingRecorded { created })
    }

    /// Checks the staged bytes against the hash, then runs the Job.
    ///
    /// The Job runs inline for now; the Job queue and worker pool (ticket #5)
    /// will queue it here and reply `queued`.
    fn upload_blob(&self, u: &UploadBlob) -> Result<Reply, Reply> {
        check_hash_format(&u.hash)?;
        let staged = StagedFile::new(&self.staging_dir, &u.staging)?;
        let (actual, size) = sha256_file(&staged.0).map_err(|e| {
            Reply::error(ErrorCode::BadRequest, format!("cannot read staging file: {e}"))
        })?;
        if actual != u.hash {
            return Err(Reply::error(
                ErrorCode::HashMismatch,
                format!("expected {} but the bytes hash to {actual}", u.hash),
            ));
        }

        {
            let mut index = self.index();
            match index.blob(&u.hash).map_err(internal)? {
                Some(b) if b.job_state != JobState::Failed => {
                    return Ok(Reply::BlobUploaded { job: b.job_state, error: b.error });
                }
                Some(_) => {}
                None => index.insert_blob(&u.hash, &u.mime, size).map_err(internal)?,
            }
            index.set_job_state(&u.hash, JobState::Extracting).map_err(internal)?;
        }

        let outcome = self.extractor.extract(&staged.0, &u.mime);
        let mut index = self.index();
        match outcome {
            Ok(x) => {
                index
                    .store_text(&u.hash, &x.method, &x.text, now_ms())
                    .map_err(internal)?;
                Ok(Reply::BlobUploaded { job: JobState::Indexed, error: None })
            }
            Err(e) => {
                index.fail_job(&u.hash, &e).map_err(internal)?;
                Ok(Reply::BlobUploaded { job: JobState::Failed, error: Some(e) })
            }
        }
    }
}

/// A staging file, deleted when dropped so no plaintext copy outlives the Job.
struct StagedFile(PathBuf);

impl StagedFile {
    fn new(staging_dir: &Path, name: &str) -> Result<Self, Reply> {
        let plain = !name.is_empty()
            && name != "."
            && name != ".."
            && !name.contains('/')
            && !name.contains('\0');
        if !plain {
            return Err(Reply::error(
                ErrorCode::BadRequest,
                "staging must be a file name inside the staging directory",
            ));
        }
        Ok(StagedFile(staging_dir.join(name)))
    }
}

impl Drop for StagedFile {
    fn drop(&mut self) {
        let _ = fs::remove_file(&self.0);
    }
}

/// Most results or Sightings in one page, whatever the request asks for.
const MAX_PAGE: u32 = 100;

fn check_filters(f: &SearchFilters) -> Result<(), Reply> {
    let plain = |t: &String| !t.is_empty() && t.len() <= 16 && t.bytes().all(|b| b.is_ascii_alphanumeric());
    if f.file_types.iter().all(plain) {
        Ok(())
    } else {
        Err(Reply::error(
            ErrorCode::BadRequest,
            "file_types must be filename extensions without the dot, e.g. \"pdf\"",
        ))
    }
}

fn check_hash_format(hash: &str) -> Result<(), Reply> {
    if hash.len() == 64 && hash.bytes().all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f')) {
        Ok(())
    } else {
        Err(Reply::error(
            ErrorCode::BadRequest,
            "hash must be a lowercase hex SHA-256",
        ))
    }
}

fn sha256_file(path: &Path) -> io::Result<(String, u64)> {
    let mut file = File::open(path)?;
    let mut hasher = Sha256::new();
    let mut buf = vec![0u8; 64 * 1024];
    let mut size = 0u64;
    loop {
        let n = file.read(&mut buf)?;
        if n == 0 {
            break;
        }
        size += n as u64;
        hasher.update(&buf[..n]);
    }
    Ok((hex::encode(hasher.finalize()), size))
}

fn internal(e: impl std::fmt::Display) -> Reply {
    Reply::error(ErrorCode::Internal, e.to_string())
}

fn now_ms() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis() as i64)
        .unwrap_or(0)
}

/// Creates `dir` (and parents) with mode `0700`.
pub fn create_private_dir(dir: &Path) -> io::Result<()> {
    fs::DirBuilder::new().recursive(true).mode(0o700).create(dir)
}
