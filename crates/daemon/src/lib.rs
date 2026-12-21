//! The DocHound daemon: owns the Index, the Job queue and the request protocol.
//!
//! [`Daemon::handle`] is the protocol seam: one [`Request`] in, one [`Reply`]
//! out. [`server`] puts it on a `0600` Unix socket.
//!
//! The Job queue lives in the Index: a Blob's `job_state` is its Job's
//! state, so queued Jobs survive a restart. Upload Blob queues a Job and
//! replies at once; a dispatcher starts queued Jobs, oldest first, on their
//! own threads, up to the `concurrency` setting and never while `paused`.

use std::fs::{self, File};
use std::io::{self, Read};
use std::os::unix::fs::DirBuilderExt;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, MutexGuard};
use std::thread;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use dochound_protocol::paths::Paths;
use dochound_protocol::{
    CheckBlob, EmbeddingsToRebuild, ErrorCode, JobState, ListSightings, MoveLocation, RebuildProgress,
    ReconcileFolder, ReconcileMessage, RecordSighting, RemoveLocation, Reply, Request, SearchFilters,
    Settings, SettingsUpdate, TextSearch, UploadBlob, VisualSearch, VisualState, VisualStatus, RECENT_ERRORS,
};
use sha2::{Digest, Sha256};

pub mod extract;
pub mod immich;
pub mod index;
pub mod server;
pub mod visual;

use extract::{ExtractOptions, Extraction, Extractor, Pipeline};
use index::{EmbedJob, Index, QueuedJob, Removed};
use visual::{Embedder, Health, NoEmbedder, Target};

/// A handle on the daemon. Cheap to share: worker threads hold the same state.
pub struct Daemon {
    inner: Arc<Inner>,
}

struct Inner {
    index: Mutex<Index>,
    settings: Mutex<Settings>,
    staging_dir: PathBuf,
    extractor: Box<dyn Extractor>,
    /// The Immich adapter, the only way to Immich.
    embedder: Box<dyn Embedder>,
    /// How many Jobs are running. Lock order: `running`, then `settings`,
    /// then `index`.
    running: Mutex<usize>,
    /// What the last call to Immich showed. Taken alone, never with another
    /// lock, and never held across a call to Immich.
    health: Mutex<Health>,
}

impl Daemon {
    /// Opens (or creates) the Index under `paths.data_dir`.
    pub fn open(paths: &Paths) -> io::Result<Self> {
        Self::with_parts(paths, Box::new(Pipeline::default()), Box::new(immich::ImmichMl::new()))
    }

    /// Opens the Index and starts any Jobs left queued, or interrupted, by
    /// an earlier daemon.
    pub fn with_extractor(paths: &Paths, extractor: Box<dyn Extractor>) -> io::Result<Self> {
        Self::with_parts(paths, extractor, Box::new(NoEmbedder))
    }

    /// Opens the Index with the given extractor and Immich adapter.
    pub fn with_parts(
        paths: &Paths,
        extractor: Box<dyn Extractor>,
        embedder: Box<dyn Embedder>,
    ) -> io::Result<Self> {
        create_private_dir(&paths.data_dir)?;
        create_private_dir(&paths.staging_dir)?;
        let mut index =
            Index::open(&paths.data_dir.join("index.sqlite3")).map_err(io::Error::other)?;
        let settings = match index.settings_json().map_err(io::Error::other)? {
            Some(json) => serde_json::from_str(&json).map_err(io::Error::other)?,
            None => Settings::default(),
        };
        index.requeue_interrupted().map_err(io::Error::other)?;
        let in_use = index.staging_in_use().map_err(io::Error::other)?;
        delete_leftover_staging(&paths.staging_dir, &in_use);
        let inner = Arc::new(Inner {
            index: Mutex::new(index),
            settings: Mutex::new(settings),
            staging_dir: paths.staging_dir.clone(),
            extractor,
            embedder,
            running: Mutex::new(0),
            health: Mutex::new(Health::default()),
        });
        inner.dispatch();
        Ok(Daemon { inner })
    }

    pub fn handle(&self, request: Request) -> Reply {
        let inner = &self.inner;
        let result = match request {
            Request::CheckBlob(c) => inner.check_blob(&c),
            Request::RecordSighting(s) => inner.record_sighting(&s),
            Request::UploadBlob(u) => inner.upload_blob(&u),
            Request::RemoveLocation(r) => inner.remove_location(&r),
            Request::MoveLocation(m) => inner.move_location(&m),
            Request::ReconcileFolder(r) => inner.reconcile_folder(&r),
            Request::ReconcileMessage(r) => inner.reconcile_message(&r),
            Request::TextSearch(q) => inner.text_search(&q),
            Request::ListSightings(l) => inner.list_sightings(&l),
            Request::GetSettings => Ok(Reply::Settings(Box::new(inner.settings().clone()))),
            Request::UpdateSettings(u) => inner.update_settings(u),
            Request::Status => inner.status(),
            Request::VisualSearch(q) => inner.visual_search(&q),
            Request::EmbeddingsToRebuild(r) => inner.embeddings_to_rebuild(&r),
        };
        result.unwrap_or_else(|e| e)
    }

    /// True when no Job is extracting and none is waiting to start: the
    /// queue is empty, or paused. The daemon may then exit once no client
    /// is connected.
    pub fn is_idle(&self) -> bool {
        let running = self.inner.running();
        if *running > 0 {
            return false;
        }
        if self.inner.settings().paused {
            return true;
        }
        !self.inner.index().has_queued_jobs().unwrap_or(true)
    }
}

impl Inner {
    fn index(&self) -> MutexGuard<'_, Index> {
        self.index.lock().unwrap_or_else(|p| p.into_inner())
    }

    fn settings(&self) -> MutexGuard<'_, Settings> {
        self.settings.lock().unwrap_or_else(|p| p.into_inner())
    }

    fn running(&self) -> MutexGuard<'_, usize> {
        self.running.lock().unwrap_or_else(|p| p.into_inner())
    }

    fn health(&self) -> MutexGuard<'_, Health> {
        self.health.lock().unwrap_or_else(|p| p.into_inner())
    }

    /// Where Visual Search gets embeddings, or `None` when it is off.
    fn visual_target(&self) -> Option<Target> {
        let s = self.settings();
        if !s.immich.enabled {
            return None;
        }
        // The endpoint was checked when it was saved.
        let addr = visual::parse_endpoint(&s.immich.endpoint).ok()?;
        Some(Target { addr, model: s.immich.model.clone() })
    }

    /// Calls Immich and records whether it answered.
    fn call_immich<T>(&self, target: &Target, call: impl FnOnce(&dyn Embedder) -> Result<T, String>) -> Result<T, String> {
        let result = call(self.embedder.as_ref());
        self.health().record(target, result.as_ref().map(|_| ()).map_err(String::clone));
        result
    }

    /// Visual Search's state for Status, asking Immich if nothing recent
    /// says whether it is up.
    fn visual_status(&self) -> Result<VisualStatus, Reply> {
        let model = self.settings().immich.model.clone();
        let (embedded, images, left, queued) = {
            let index = self.index();
            let (embedded, images) = index.embedding_counts(&model).map_err(internal)?;
            let (left, queued) = index.rebuild_counts(&model).map_err(internal)?;
            (embedded, images, left, queued)
        };
        let enabled = self.settings().immich.enabled;
        let rebuild = (enabled && left > 0).then_some(RebuildProgress { done: embedded, total: images, queued });
        let (state, error) = match self.visual_target() {
            None => (VisualState::Disabled, None),
            Some(target) => {
                let known = self.health().known(&target);
                let health = match known {
                    Some(h) => h,
                    None => self.call_immich(&target, |e| e.check(&target)),
                };
                match health {
                    Ok(()) => (VisualState::Available, None),
                    Err(e) => (VisualState::Unavailable, Some(e)),
                }
            }
        };
        Ok(VisualStatus { state, model, error, embedded, images, rebuild })
    }

    fn embeddings_to_rebuild(&self, r: &EmbeddingsToRebuild) -> Result<Reply, Reply> {
        if let Some(after) = &r.after {
            check_hash_format(after)?;
        }
        let model = self.settings().immich.model.clone();
        let (blobs, next_after) = self
            .index()
            .embeddings_to_rebuild(&model, r.after.as_deref(), r.limit.clamp(1, MAX_PAGE))
            .map_err(internal)?;
        Ok(Reply::EmbeddingsToRebuild { blobs, next_after })
    }

    /// The embedding of an image Blob's staged bytes, made during its Job
    /// while the bytes are still on disk. `None` when the Blob is not an
    /// image. Failing never fails the Job.
    fn embed_staged(&self, hash: &str, file: &Path) -> Option<Embedding> {
        if !extract::is_image(file) {
            return None;
        }
        let Some(target) = self.visual_target() else {
            return Some(Embedding { model: None, vector: Err("Visual Search was off".into()), images_fault: false });
        };
        match self.index().has_embedding(hash, &target.model) {
            Ok(true) => return None,
            Ok(false) => {}
            Err(e) => eprintln!("dochound-daemon: cannot look up the embedding of {hash}: {e}"),
        }
        let (vector, images_fault) = match fs::metadata(file) {
            Ok(m) if m.len() > MAX_EMBED_BYTES => (Err("the image is too large to embed".to_string()), true),
            _ => match fs::read(file) {
                Err(e) => (Err(e.to_string()), false),
                Ok(bytes) => match self.call_immich(&target, |e| e.embed_image(&target, &bytes)) {
                    Ok(v) => (Ok(v), false),
                    // Immich being up says the image itself is the trouble.
                    Err(e) => (Err(e), self.call_immich(&target, |e| e.check(&target)).is_ok()),
                },
            },
        };
        Some(Embedding { model: Some(target.model), vector, images_fault })
    }

    /// Stores what [`Self::embed_staged`] made.
    fn store_embedding(&self, hash: &str, e: &Embedding) -> index::Result<()> {
        let mut index = self.index();
        index.store_embedding(hash, e.model.as_deref(), e.vector.as_deref().map_err(String::as_str))?;
        match (&e.model, e.images_fault) {
            (Some(model), true) => index.embedding_failed_for_model(hash, model),
            _ => Ok(()),
        }
    }

    fn visual_search(&self, q: &VisualSearch) -> Result<Reply, Reply> {
        check_filters(&q.filters)?;
        let description = q.description.trim();
        if description.is_empty() {
            return Err(bad_request("describe the image to find"));
        }
        let target = self
            .visual_target()
            .ok_or_else(|| Reply::error(ErrorCode::VisualUnavailable, "Visual Search is switched off"))?;
        let query = self
            .call_immich(&target, |e| e.embed_text(&target, description))
            .map_err(|e| Reply::error(ErrorCode::VisualUnavailable, format!("Immich: {e}")))?;
        let page = self
            .index()
            .visual_search(&query, &target.model, &q.filters, q.offset, q.limit.clamp(1, MAX_PAGE))
            .map_err(internal)?;
        Ok(Reply::VisualResults {
            results: page.items,
            has_more: page.next_offset.is_some(),
            next_offset: page.next_offset,
        })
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
        let blob = self.index().blob(&c.hash).map_err(internal)?;
        let job = blob.as_ref().map(|b| b.job_state);
        // A failed Blob is known too, so a Re-index doesn't re-run its Job:
        // only the explicit Retry uploads it again.
        let known = job.is_some();
        let error = blob.and_then(|b| b.error);
        Ok(Reply::BlobChecked { known, job, error })
    }

    fn status(&self) -> Result<Reply, Reply> {
        let visual = self.visual_status()?;
        let paused = self.settings().paused;
        let index = self.index();
        Ok(Reply::Status {
            jobs: index.job_counts().map_err(internal)?,
            paused,
            recent_errors: index.recent_errors(RECENT_ERRORS).map_err(internal)?,
            visual: Box::new(visual),
            skipped: index.skipped_counts().map_err(internal)?,
        })
    }

    fn update_settings(self: &Arc<Self>, u: SettingsUpdate) -> Result<Reply, Reply> {
        let next = {
            let mut settings = self.settings();
            let mut next = settings.clone();
            if let Some(languages) = u.ocr_languages {
                check_languages(&languages)?;
                next.ocr_languages = languages;
            }
            if let Some(threshold) = u.text_density_threshold {
                next.text_density_threshold = threshold;
            }
            if let Some(secs) = u.job_timeout_secs {
                if secs == 0 {
                    return Err(bad_request("job_timeout_secs must be at least 1"));
                }
                next.job_timeout_secs = secs;
            }
            if let Some(cap) = u.ocr_page_cap {
                if cap == 0 {
                    return Err(bad_request("ocr_page_cap must be at least 1"));
                }
                next.ocr_page_cap = cap;
            }
            if let Some(n) = u.concurrency {
                if !(1..=MAX_CONCURRENCY).contains(&n) {
                    return Err(bad_request(format!(
                        "concurrency must be from 1 to {MAX_CONCURRENCY}"
                    )));
                }
                next.concurrency = n;
            }
            if let Some(paused) = u.paused {
                next.paused = paused;
            }
            if let Some(immich) = u.immich {
                if let Some(endpoint) = immich.endpoint {
                    visual::parse_endpoint(&endpoint).map_err(bad_request)?;
                    next.immich.endpoint = endpoint;
                }
                if let Some(model) = immich.model {
                    visual::check_model(&model).map_err(bad_request)?;
                    next.immich.model = model;
                }
                if let Some(enabled) = immich.enabled {
                    next.immich.enabled = enabled;
                }
            }
            if let Some(size) = u.max_attachment_size {
                if size == 0 {
                    return Err(bad_request("max_attachment_size must be at least 1 byte"));
                }
                next.max_attachment_size = size;
            }
            if let Some(types) = u.file_types_allowed {
                next.file_types_allowed = file_types(types, "file_types_allowed")?;
            }
            if let Some(types) = u.file_types_denied {
                next.file_types_denied = file_types(types, "file_types_denied")?;
            }
            for (key, change) in u.accounts.unwrap_or_default() {
                if key.trim().is_empty() {
                    return Err(bad_request("an Account key in accounts is empty"));
                }
                let account = next.accounts.entry(key).or_default();
                if let Some(on) = change.encrypted_mail {
                    account.encrypted_mail = on;
                }
                if let Some(on) = change.new_mail {
                    account.new_mail = on;
                }
            }
            let json = serde_json::to_string(&next).map_err(internal)?;
            self.index().save_settings_json(&json).map_err(internal)?;
            *settings = next.clone();
            next
        };
        // Resuming, or more concurrency, may let queued Jobs start.
        self.dispatch();
        Ok(Reply::Settings(Box::new(next)))
    }

    /// How a Job should extract, from the current settings.
    fn extract_options(&self, force_ocr: bool) -> ExtractOptions {
        let s = self.settings();
        ExtractOptions {
            languages: s.ocr_languages.clone(),
            density_threshold: s.text_density_threshold,
            timeout: Duration::from_secs(s.job_timeout_secs),
            page_cap: s.ocr_page_cap,
            force_ocr,
        }
    }

    fn record_sighting(&self, s: &RecordSighting) -> Result<Reply, Reply> {
        if s.account.key.is_empty() || s.message_id.is_empty() || s.folder.is_empty() {
            return Err(bad_request("account key, message_id and folder are required"));
        }
        match (&s.hash, s.skip_reason) {
            (Some(hash), None) => check_hash_format(hash)?,
            (None, Some(_)) => {}
            (Some(_), Some(_)) => {
                return Err(bad_request("a Skipped Sighting has no hash: its bytes were never read"))
            }
            (None, None) => return Err(bad_request("a Sighting needs a hash or a skip_reason")),
        }
        let (created, removed) = self.index().record_sighting(s).map_err(internal)?;
        self.delete_staging(&removed);
        Ok(Reply::SightingRecorded { created })
    }

    fn remove_location(&self, r: &RemoveLocation) -> Result<Reply, Reply> {
        if r.account.key.is_empty() || r.message_id.is_empty() || r.folder.is_empty() {
            return Err(Reply::error(
                ErrorCode::BadRequest,
                "account key, message_id and folder are required",
            ));
        }
        let removed = self
            .index()
            .remove_location(&r.account.key, &r.message_id, &r.folder)
            .map_err(internal)?;
        Ok(self.removed(removed))
    }

    fn reconcile_message(&self, r: &ReconcileMessage) -> Result<Reply, Reply> {
        if r.account.key.is_empty() || r.message_id.is_empty() || r.folder.is_empty() {
            return Err(bad_request("account key, message_id and folder are required"));
        }
        let removed = self
            .index()
            .reconcile_message(&r.account.key, &r.message_id, &r.folder, &r.part_names)
            .map_err(internal)?;
        Ok(self.removed(removed))
    }

    fn move_location(&self, m: &MoveLocation) -> Result<Reply, Reply> {
        let to_key = m.to_account.as_ref().map_or(m.account.key.as_str(), |a| a.key.as_str());
        if m.account.key.is_empty() || to_key.is_empty() || m.message_id.is_empty() {
            return Err(bad_request("account keys and message_id are required"));
        }
        if m.folder.is_empty() || m.to_folder.is_empty() {
            return Err(bad_request("folder and to_folder are required"));
        }
        let (sightings, removed) = self
            .index()
            .move_location(&m.account.key, &m.message_id, &m.folder, &m.to_folder, m.to_account.as_ref())
            .map_err(internal)?;
        self.delete_staging(&removed);
        Ok(Reply::LocationMoved { sightings })
    }

    fn reconcile_folder(&self, r: &ReconcileFolder) -> Result<Reply, Reply> {
        if r.account.key.is_empty() || r.folder.is_empty() {
            return Err(bad_request("account key and folder are required"));
        }
        let mut index = self.index();
        let session = match r.session {
            Some(session) => session,
            None => index.begin_reconcile(&r.account.key, &r.folder, now_ms()).map_err(internal)?,
        };
        let known = index
            .add_to_reconcile(session, &r.account.key, &r.folder, &r.message_ids)
            .map_err(internal)?;
        if !known {
            return Err(bad_request(
                "no such Reconcile folder session for this Account and folder; start again",
            ));
        }
        if r.more {
            return Ok(Reply::ReconcileContinues { session });
        }
        let done = index.finish_reconcile(session, &r.account.key, &r.folder).map_err(internal)?;
        drop(index);
        self.delete_staging(&done.removed);
        Ok(Reply::FolderReconciled {
            locations: done.removed.locations,
            sightings: done.removed.sightings,
            blobs: done.removed.blobs,
            skipped: done.skipped,
            has_more_skipped: done.has_more_skipped,
            listed_empty: done.listed_empty,
        })
    }

    /// Deletes the staging files of the queued Jobs a clean-up dropped.
    fn delete_staging(&self, removed: &Removed) {
        for name in &removed.staging {
            drop(StagedFile::new(&self.staging_dir, name));
        }
    }

    /// The reply to a clean-up, after deleting the staging files of the
    /// queued Jobs it dropped.
    fn removed(&self, removed: Removed) -> Reply {
        self.delete_staging(&removed);
        Reply::LocationRemoved {
            locations: removed.locations,
            sightings: removed.sightings,
            blobs: removed.blobs,
        }
    }

    /// Checks the staged bytes against the hash and queues a Job, keeping
    /// the staging file for it. Bytes no Job needs, and those of a refused
    /// upload, are deleted at once.
    fn upload_blob(self: &Arc<Self>, u: &UploadBlob) -> Result<Reply, Reply> {
        let staged = StagedFile::new(&self.staging_dir, &u.staging)?;
        check_hash_format(&u.hash)?;
        let (actual, size) = sha256_file(&staged.0).map_err(|e| {
            Reply::error(ErrorCode::BadRequest, format!("cannot read staging file: {e}"))
        })?;
        if actual != u.hash {
            return Err(Reply::error(
                ErrorCode::HashMismatch,
                format!("expected {} but the bytes hash to {actual}", u.hash),
            ));
        }
        if u.embed_only {
            return self.queue_embed_job(&u.hash, staged);
        }

        {
            let mut index = self.index();
            let state = index.blob(&u.hash).map_err(internal)?.map(|b| b.job_state);
            match state {
                None | Some(JobState::Failed) => {}
                Some(JobState::Indexed) if u.force_ocr => {}
                Some(JobState::Queued) => {
                    if u.force_ocr {
                        index.force_queued_job(&u.hash).map_err(internal)?;
                    }
                    return Ok(queued());
                }
                Some(JobState::Extracting) if u.force_ocr => {
                    return Err(Reply::error(
                        ErrorCode::Busy,
                        "the Blob is being extracted; re-extract it once that Job has ended",
                    ));
                }
                Some(state) => return Ok(Reply::BlobUploaded { job: state, error: None }),
            }
            index
                .queue_job(&u.hash, &u.mime, size, &u.staging, u.force_ocr, now_ms())
                .map_err(internal)?;
        }
        staged.keep();
        self.dispatch();
        Ok(queued())
    }

    /// Queues embed-only work for an image Blob the Index has (ADR-0003),
    /// unless there is nothing for it to do.
    fn queue_embed_job(self: &Arc<Self>, hash: &str, staged: StagedFile) -> Result<Reply, Reply> {
        let Some(target) = self.visual_target() else {
            return Err(Reply::error(ErrorCode::VisualUnavailable, "Visual Search is switched off"));
        };
        {
            let mut index = self.index();
            let Some(blob) = index.blob(hash).map_err(internal)? else {
                return Err(bad_request("the daemon does not have this Blob; upload it without embed_only"));
            };
            if index.has_embed_job(hash).map_err(internal)? {
                return Ok(Reply::EmbeddingQueued { queued: true });
            }
            let own_job = matches!(blob.job_state, JobState::Queued | JobState::Extracting);
            if own_job
                || !extract::is_image(&staged.0)
                || index.has_embedding(hash, &target.model).map_err(internal)?
            {
                return Ok(Reply::EmbeddingQueued { queued: false });
            }
            index.queue_embed_job(hash, staged.name(), now_ms()).map_err(internal)?;
        }
        staged.keep();
        self.dispatch();
        Ok(Reply::EmbeddingQueued { queued: true })
    }

    /// Starts queued Jobs, oldest first, while the settings allow more.
    /// Embed-only work starts only when no ordinary Job is waiting.
    fn dispatch(self: &Arc<Self>) {
        let mut running = self.running();
        loop {
            let (paused, limit) = {
                let s = self.settings();
                (s.paused, s.concurrency as usize)
            };
            if paused || *running >= limit {
                return;
            }
            let next = {
                let mut index = self.index();
                match index.start_next_job() {
                    Ok(Some(job)) => Ok(Some(Work::Job(job))),
                    Ok(None) => index.start_next_embed_job().map(|j| j.map(Work::Embed)),
                    Err(e) => Err(e),
                }
            };
            let work = match next {
                Ok(Some(work)) => work,
                Ok(None) => return,
                Err(e) => {
                    eprintln!("dochound-daemon: cannot start a Job: {e}");
                    return;
                }
            };
            *running += 1;
            let inner = Arc::clone(self);
            match work {
                Work::Job(job) => thread::spawn(move || inner.run_job(job)),
                Work::Embed(job) => thread::spawn(move || inner.run_embed_job(job)),
            };
        }
    }

    /// Embeds one image Blob's staged bytes with the current model, and
    /// nothing else: no text extraction, no OCR. If the bytes are gone the
    /// Blob stays on the rebuild list.
    fn run_embed_job(self: Arc<Self>, job: EmbedJob) {
        let embedding = self
            .staged_file(job.staging.as_deref())
            .and_then(|staged| self.embed_staged(&job.hash, &staged.0));
        self.end_work(&job.hash, embedding, |index| index.finish_embed_job(&job.hash));
    }

    /// Runs one Job to its end, then starts the next. The text is stored,
    /// and searchable, as soon as it is extracted; an image is then
    /// embedded while its bytes are still staged. The Job ends, deleting its
    /// staging file and recording its outcome, once both are done.
    fn run_job(self: Arc<Self>, job: QueuedJob) {
        let (outcome, embedding) = match self.staged_file(job.staging.as_deref()) {
            Some(staged) => {
                let opts = self.extract_options(job.force_ocr);
                let outcome = self
                    .extractor
                    .extract(&staged.0, &job.mime, &opts)
                    .and_then(|extraction| self.store_text(&job.hash, &extraction));
                (outcome, self.embed_staged(&job.hash, &staged.0))
            }
            None => (Err("the Attachment's bytes were lost before its Job ran; retry it".to_string()), None),
        };
        self.end_work(&job.hash, embedding, |index| match &outcome {
            Ok(()) => index.mark_indexed(&job.hash, now_ms()),
            Err(error) => index.fail_job(&job.hash, error, now_ms()),
        });
    }

    /// A queued Job's staging file, if its bytes are still on disk.
    fn staged_file(&self, staging: Option<&str>) -> Option<StagedFile> {
        let staged = StagedFile::new(&self.staging_dir, staging?).ok()?;
        staged.0.exists().then_some(staged)
    }

    /// Stores a Job's extracted text, replacing any the Blob had.
    fn store_text(&self, hash: &str, extraction: &Extraction) -> Result<(), String> {
        self.index()
            .store_text(hash, &extraction.method, extraction.language.as_deref(), &extraction.text)
            .map_err(|e| format!("cannot store the extracted text: {e}"))
    }

    /// Ends a Job or embed-only work: stores the image's embedding, if one
    /// was made, then `finish`, then frees its slot and starts the next.
    fn end_work(
        self: &Arc<Self>,
        hash: &str,
        embedding: Option<Embedding>,
        finish: impl FnOnce(&mut Index) -> index::Result<()>,
    ) {
        let stored = match &embedding {
            Some(e) => self.store_embedding(hash, e),
            None => Ok(()),
        };
        let finished = finish(&mut self.index());
        if let Err(e) = stored.and(finished) {
            eprintln!("dochound-daemon: cannot record how the work on {hash} ended: {e}");
        }
        *self.running() -= 1;
        self.dispatch();
    }
}

/// An image Blob's embedding, or why it has none.
struct Embedding {
    model: Option<String>,
    vector: Result<Vec<f32>, String>,
    /// The failure was the image's, not Immich's: Immich was up.
    images_fault: bool,
}

/// What the dispatcher starts.
enum Work {
    Job(QueuedJob),
    Embed(EmbedJob),
}

/// Larger images are not sent to Immich.
const MAX_EMBED_BYTES: u64 = 64 * 1024 * 1024;

/// The most Jobs that may run at once.
pub const MAX_CONCURRENCY: u32 = 16;

fn queued() -> Reply {
    Reply::BlobUploaded { job: JobState::Queued, error: None }
}

fn bad_request(message: impl Into<String>) -> Reply {
    Reply::error(ErrorCode::BadRequest, message)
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

    fn name(&self) -> &str {
        self.0.file_name().and_then(|n| n.to_str()).unwrap_or_default()
    }

    /// Keeps the file for a queued Job, which deletes it when it ends.
    fn keep(mut self) {
        self.0 = PathBuf::new();
    }
}

impl Drop for StagedFile {
    fn drop(&mut self) {
        if !self.0.as_os_str().is_empty() {
            let _ = fs::remove_file(&self.0);
        }
    }
}

/// A staging file nothing refers to is left over only once it is this old:
/// a younger one may be an upload the shim has just finished and not yet
/// handed to the daemon.
const LEFTOVER_STAGING_AGE: Duration = Duration::from_secs(5 * 60);

/// Deletes what an earlier daemon or shim left in the staging directory:
/// every Job's work folder, since no Job is running yet, and staging files
/// no queued Job or embed-only work refers to.
fn delete_leftover_staging(staging_dir: &Path, in_use: &[String]) {
    let Ok(entries) = fs::read_dir(staging_dir) else { return };
    for entry in entries.flatten() {
        let path = entry.path();
        let name = entry.file_name();
        let name = name.to_string_lossy();
        let Ok(kind) = entry.file_type() else { continue };
        let deleted = if kind.is_dir() && name.starts_with(extract::WORK_DIR_PREFIX) {
            fs::remove_dir_all(&path)
        } else if kind.is_file() && !in_use.iter().any(|n| *n == name) && is_older_than(&path, LEFTOVER_STAGING_AGE) {
            fs::remove_file(&path)
        } else {
            continue;
        };
        if let Err(e) = deleted {
            eprintln!("dochound-daemon: cannot delete {}: {e}", path.display());
        }
    }
}

fn is_older_than(path: &Path, age: Duration) -> bool {
    fs::metadata(path)
        .and_then(|m| m.modified())
        .ok()
        .and_then(|t| t.elapsed().ok())
        .is_some_and(|elapsed| elapsed > age)
}

/// Most results or Sightings in one page, whatever the request asks for.
const MAX_PAGE: u32 = 100;

/// A filename extension without the dot, such as `pdf`.
fn is_extension(t: &str) -> bool {
    !t.is_empty() && t.len() <= 16 && t.bytes().all(|b| b.is_ascii_alphanumeric())
}

/// A file type list from Settings, lowercased, without repeats.
fn file_types(types: Vec<String>, name: &str) -> Result<Vec<String>, Reply> {
    let mut out: Vec<String> = Vec::new();
    for t in types {
        let t = t.trim().to_ascii_lowercase();
        if !is_extension(&t) {
            return Err(bad_request(format!(
                "{name} must be filename extensions without the dot, e.g. \"pdf\""
            )));
        }
        if !out.contains(&t) {
            out.push(t);
        }
    }
    Ok(out)
}

fn check_filters(f: &SearchFilters) -> Result<(), Reply> {
    if f.file_types.iter().all(|t| is_extension(t)) {
        Ok(())
    } else {
        Err(Reply::error(
            ErrorCode::BadRequest,
            "file_types must be filename extensions without the dot, e.g. \"pdf\"",
        ))
    }
}

/// Language codes become tesseract arguments, so only plain names pass:
/// `eng`, `chi_sim`, `deu_latf`. They are joined with `+` for the tools.
fn check_languages(languages: &[String]) -> Result<(), Reply> {
    let plain = |l: &String| {
        !l.is_empty()
            && l.len() <= 32
            && l.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'_')
    };
    if languages.is_empty() || !languages.iter().all(plain) {
        return Err(Reply::error(
            ErrorCode::BadRequest,
            "ocr_languages must be one or more tesseract language codes, such as eng or chi_sim",
        ));
    }
    Ok(())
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
