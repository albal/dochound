//! Seam 1, the Job queue: Job states, the worker pool, pause and resume,
//! Status, retries and forced re-extraction, through the request protocol.
//!
//! The extractor here is a fake whose Jobs wait at a gate the test opens, so
//! queue behaviour can be observed without timing guesses. It "extracts" a
//! file's own bytes as its text, prefixed with `forced` on a forced OCR run.
//! A file starting `fail` always fails; one starting `flaky` fails only the
//! first time; one starting `unocrable` fails only under forced OCR.

use std::fs;
use std::path::Path;
use std::sync::{Arc, Condvar, Mutex};
use std::time::{Duration, Instant};

use dochound_daemon::extract::{ExtractError, ExtractOptions, Extraction, Extractor};
use dochound_daemon::Daemon;
use dochound_protocol::paths::Paths;
use dochound_protocol::{
    Account, CheckBlob, ErrorCode, JobCounts, JobState, RecordSighting, Reply, Request,
    SearchResult, SettingsUpdate, TextSearch, UploadBlob,
};
use sha2::{Digest, Sha256};

/// Shared state of the gated extractor.
#[derive(Default)]
struct GateState {
    /// Jobs allowed to finish and not yet taken by one.
    permits: usize,
    /// When true, every Job finishes at once.
    open: bool,
    running: usize,
    max_running: usize,
    runs: usize,
    seen: std::collections::HashSet<String>,
}

#[derive(Default, Clone)]
struct Gate(Arc<(Mutex<GateState>, Condvar)>);

impl Gate {
    fn state(&self) -> std::sync::MutexGuard<'_, GateState> {
        self.0 .0.lock().unwrap()
    }

    /// Lets `n` more Jobs finish.
    fn release(&self, n: usize) {
        self.state().permits += n;
        self.0 .1.notify_all();
    }

    /// Lets every Job finish from now on.
    fn open(&self) {
        self.state().open = true;
        self.0 .1.notify_all();
    }

    fn max_running(&self) -> usize {
        self.state().max_running
    }

    fn runs(&self) -> usize {
        self.state().runs
    }
}

struct Gated(Gate);

impl Extractor for Gated {
    fn extract(&self, file: &Path, _mime: &str, opts: &ExtractOptions) -> Result<Extraction, ExtractError> {
        let text = fs::read_to_string(file).map_err(|e| e.to_string())?;
        let (lock, cvar) = &*self.0 .0;
        let mut s = lock.lock().unwrap();
        s.running += 1;
        s.runs += 1;
        s.max_running = s.max_running.max(s.running);
        while !s.open && s.permits == 0 {
            s = cvar.wait(s).unwrap();
        }
        if !s.open {
            s.permits -= 1;
        }
        s.running -= 1;
        let first_time = s.seen.insert(text.clone());
        drop(s);
        let fails = text.starts_with("fail")
            || (text.starts_with("flaky") && first_time)
            || (text.starts_with("unocrable") && opts.force_ocr);
        if fails {
            return Err(format!("could not read {text}").into());
        }
        let text = if opts.force_ocr { format!("forced {text}") } else { text };
        Ok(Extraction { text, method: "fake".into(), language: None })
    }
}

struct Harness {
    _dir: tempfile::TempDir,
    paths: Paths,
    daemon: Daemon,
    gate: Gate,
    staged: u32,
}

impl Harness {
    fn new() -> Self {
        let dir = tempfile::tempdir().unwrap();
        let paths = Paths::in_dir(dir.path().join("dochound"));
        let gate = Gate::default();
        let daemon = Daemon::with_extractor(&paths, Box::new(Gated(gate.clone()))).unwrap();
        Harness { _dir: dir, paths, daemon, gate, staged: 0 }
    }

    /// Stops this daemon and opens the same Index with a new one, as after a
    /// crash: Jobs still running in the old one never finish.
    fn restart(&mut self) {
        self.gate = Gate::default();
        let daemon = Daemon::with_extractor(&self.paths, Box::new(Gated(self.gate.clone()))).unwrap();
        self.daemon = daemon;
    }

    fn request(&self, request: Request) -> Reply {
        self.daemon.handle(request)
    }

    /// Records a Sighting for `text` and uploads it, as the add-on would.
    fn index(&mut self, text: &str) -> Reply {
        self.request(Request::RecordSighting(sighting(text)));
        self.upload(text, false)
    }

    fn upload(&mut self, text: &str, force_ocr: bool) -> Reply {
        self.staged += 1;
        let staging = format!("upload-{}", self.staged);
        fs::create_dir_all(&self.paths.staging_dir).unwrap();
        fs::write(self.paths.staging_dir.join(&staging), text).unwrap();
        self.request(Request::UploadBlob(UploadBlob {
            hash: sha256(text),
            mime: "text/plain".into(),
            staging,
            force_ocr,
            embed_only: false,
        }))
    }

    fn check(&self, text: &str) -> Reply {
        self.request(Request::CheckBlob(CheckBlob { hash: sha256(text) }))
    }

    fn status(&self) -> (JobCounts, bool, Vec<dochound_protocol::JobError>) {
        match self.request(Request::Status) {
            Reply::Status { jobs, paused, recent_errors, .. } => (jobs, paused, recent_errors),
            other => panic!("expected status, got {other:?}"),
        }
    }

    fn jobs(&self) -> JobCounts {
        self.status().0
    }

    /// Waits until Status shows `want`, or fails after a few seconds.
    fn wait_for(&self, want: JobCounts) {
        let deadline = Instant::now() + Duration::from_secs(5);
        loop {
            let jobs = self.jobs();
            if jobs == want {
                return;
            }
            assert!(Instant::now() < deadline, "expected {want:?}, still {jobs:?}");
            std::thread::sleep(Duration::from_millis(10));
        }
    }

    fn update(&self, update: SettingsUpdate) -> Reply {
        self.request(Request::UpdateSettings(update))
    }

    fn search(&self, query: &str) -> Vec<SearchResult> {
        match self.request(Request::TextSearch(TextSearch { query: query.into(), filters: Default::default(), offset: 0, limit: 20 })) {
            Reply::SearchResults { results, .. } => results,
            other => panic!("expected search results, got {other:?}"),
        }
    }

    fn staging_files(&self) -> usize {
        fs::read_dir(&self.paths.staging_dir).map(|d| d.count()).unwrap_or(0)
    }
}

fn sha256(text: &str) -> String {
    hex::encode(Sha256::digest(text.as_bytes()))
}

fn sighting(text: &str) -> RecordSighting {
    RecordSighting {
        account: Account { key: "al@example.com/imap".into(), id_hint: Some("account1".into()) },
        message_id: format!("{}@example.com", &sha256(text)[..12]),
        synthetic: false,
        part_name: "1.2".into(),
        hash: Some(sha256(text)),
        skip_reason: None,
        filename: format!("{}.pdf", text.split_whitespace().next().unwrap_or("doc")),
        subject: "Scans".into(),
        author: "Al <al@example.com>".into(),
        date: 1_745_000_000_000,
        folder: "INBOX".into(),
    }
}

fn counts(queued: u32, extracting: u32, indexed: u32, failed: u32) -> JobCounts {
    JobCounts { queued, extracting, indexed, failed, failed_permanently: 0 }
}

const QUEUED: Reply = Reply::BlobUploaded { job: JobState::Queued, error: None };

#[test]
fn an_uploaded_blob_is_queued_then_extracted_then_indexed() {
    let mut h = Harness::new();
    h.update(SettingsUpdate { concurrency: Some(1), ..Default::default() });

    assert_eq!(h.index("invoice boiler"), QUEUED);
    assert_eq!(h.index("receipt kettle"), QUEUED);
    h.wait_for(counts(1, 1, 0, 0));

    h.gate.release(1);
    h.wait_for(counts(0, 1, 1, 0));
    h.gate.release(1);
    h.wait_for(counts(0, 0, 2, 0));

    assert_eq!(h.search("boiler").len(), 1);
    assert_eq!(h.search("kettle").len(), 1);
}

#[test]
fn the_concurrency_setting_limits_how_many_jobs_run_at_once() {
    let mut h = Harness::new();
    h.update(SettingsUpdate { concurrency: Some(3), ..Default::default() });
    for i in 0..7 {
        assert_eq!(h.index(&format!("doc {i}")), QUEUED);
    }
    h.wait_for(counts(4, 3, 0, 0));

    h.update(SettingsUpdate { concurrency: Some(1), ..Default::default() });
    h.gate.release(3);
    h.wait_for(counts(3, 1, 3, 0));

    h.update(SettingsUpdate { concurrency: Some(2), ..Default::default() });
    h.wait_for(counts(2, 2, 3, 0));
    h.gate.open();
    h.wait_for(counts(0, 0, 7, 0));
    assert_eq!(h.gate.max_running(), 3);
}

#[test]
fn concurrency_must_be_at_least_one() {
    let h = Harness::new();
    match h.update(SettingsUpdate { concurrency: Some(0), ..Default::default() }) {
        Reply::Error { code: ErrorCode::BadRequest, .. } => {}
        other => panic!("expected bad request, got {other:?}"),
    }
}

#[test]
fn pause_stops_new_jobs_from_starting_and_resume_continues_them() {
    let mut h = Harness::new();
    h.update(SettingsUpdate { concurrency: Some(1), ..Default::default() });
    h.index("doc one");
    h.wait_for(counts(0, 1, 0, 0));

    h.update(SettingsUpdate { paused: Some(true), ..Default::default() });
    assert!(h.status().1, "Status reports the queue as paused");
    h.index("doc two");
    h.index("doc three");
    h.gate.open();
    h.wait_for(counts(2, 0, 1, 0));
    std::thread::sleep(Duration::from_millis(50));
    assert_eq!(h.jobs(), counts(2, 0, 1, 0), "no Job starts while paused");

    h.update(SettingsUpdate { paused: Some(false), ..Default::default() });
    h.wait_for(counts(0, 0, 3, 0));
    assert!(!h.status().1);
}

#[test]
fn a_failed_job_shows_its_error_in_status_and_is_known_so_it_is_not_sent_again() {
    let mut h = Harness::new();
    h.gate.open();
    h.index("fail scan");
    h.wait_for(counts(0, 0, 0, 1));

    let (_, _, errors) = h.status();
    assert_eq!(errors.len(), 1);
    let e = &errors[0];
    assert_eq!(e.hash, sha256("fail scan"));
    assert_eq!(e.error, "could not read fail scan");
    assert_eq!(e.filename, "fail.pdf");
    let s = e.sighting.as_ref().expect("the Sighting to fetch the bytes from");
    assert_eq!(s.account.key, "al@example.com/imap");
    assert_eq!(s.account.id_hint.as_deref(), Some("account1"));
    assert_eq!(s.message_id, sighting("fail scan").message_id);
    assert_eq!(s.part_name, "1.2");
    assert_eq!(s.folders, vec!["INBOX"]);

    assert_eq!(
        h.check("fail scan"),
        Reply::BlobChecked {
            known: true,
            job: Some(JobState::Failed),
            error: Some("could not read fail scan".into())
        }
    );
}

#[test]
fn status_lists_the_newest_failures_first() {
    let mut h = Harness::new();
    h.update(SettingsUpdate { concurrency: Some(1), ..Default::default() });
    h.gate.open();
    for (i, name) in ["fail a", "fail b", "fail c"].into_iter().enumerate() {
        h.index(name);
        h.wait_for(counts(0, 0, 0, i as u32 + 1));
        std::thread::sleep(Duration::from_millis(5));
    }
    let errors: Vec<String> = h.status().2.into_iter().map(|e| e.error).collect();
    assert_eq!(errors, ["could not read fail c", "could not read fail b", "could not read fail a"]);
}

#[test]
fn uploading_a_failed_blob_again_retries_its_job() {
    let mut h = Harness::new();
    h.gate.open();
    h.index("flaky scan");
    h.wait_for(counts(0, 0, 0, 1));
    assert!(h.search("flaky").is_empty());

    assert_eq!(h.upload("flaky scan", false), QUEUED);
    h.wait_for(counts(0, 0, 1, 0));
    assert_eq!(h.gate.runs(), 2);
    assert!(h.status().2.is_empty(), "a retried Job that succeeds is no longer an error");
    assert_eq!(h.search("flaky").len(), 1);
}

#[test]
fn a_job_that_fails_again_on_retry_is_still_one_failed_job() {
    let mut h = Harness::new();
    h.gate.open();
    h.index("fail always");
    h.wait_for(counts(0, 0, 0, 1));

    assert_eq!(h.upload("fail always", false), QUEUED);
    h.wait_for(counts(0, 0, 0, 1));
    assert_eq!(h.gate.runs(), 2);
    assert_eq!(h.status().2.len(), 1);
}

#[test]
fn queued_and_extracting_blobs_are_known_so_their_bytes_are_not_sent_twice() {
    let mut h = Harness::new();
    h.update(SettingsUpdate { concurrency: Some(1), ..Default::default() });
    h.index("doc one");
    h.index("doc two");
    h.wait_for(counts(1, 1, 0, 0));
    assert_eq!(h.check("doc one"), Reply::BlobChecked { known: true, job: Some(JobState::Extracting), error: None });
    assert_eq!(h.check("doc two"), Reply::BlobChecked { known: true, job: Some(JobState::Queued), error: None });

    assert_eq!(h.upload("doc two", false), QUEUED);
    assert_eq!(
        h.upload("doc one", false),
        Reply::BlobUploaded { job: JobState::Extracting, error: None }
    );
    h.gate.open();
    h.wait_for(counts(0, 0, 2, 0));
    assert_eq!(h.gate.runs(), 2);
}

#[test]
fn re_extracting_with_forced_ocr_replaces_the_blobs_text() {
    let mut h = Harness::new();
    h.gate.open();
    h.index("garbled layer");
    h.wait_for(counts(0, 0, 1, 0));
    assert_eq!(h.search("forced").len(), 0);

    assert_eq!(h.upload("garbled layer", true), QUEUED);
    h.wait_for(counts(0, 0, 1, 0));
    assert_eq!(h.gate.runs(), 2);

    let results = h.search("forced");
    assert_eq!(results.len(), 1, "the new text is found");
    assert_eq!(h.search("garbled").len(), 1, "one Blob, so still one result");
    assert_eq!(results[0].other_sightings, 0);
}

#[test]
fn old_text_stays_searchable_until_the_forced_job_has_run() {
    let mut h = Harness::new();
    h.gate.release(1);
    h.index("garbled layer");
    h.wait_for(counts(0, 0, 1, 0));

    h.upload("garbled layer", true);
    h.wait_for(counts(0, 1, 0, 0));
    assert_eq!(h.search("garbled").len(), 1);
    assert_eq!(
        h.check("garbled layer"),
        Reply::BlobChecked { known: true, job: Some(JobState::Extracting), error: None }
    );
    h.gate.release(1);
    h.wait_for(counts(0, 0, 1, 0));
    assert_eq!(h.search("forced").len(), 1);
}

#[test]
fn a_forced_re_extraction_that_fails_keeps_the_old_text_and_shows_the_error() {
    let mut h = Harness::new();
    h.gate.open();
    h.index("unocrable layer");
    h.wait_for(counts(0, 0, 1, 0));
    assert_eq!(h.search("unocrable").len(), 1);

    h.upload("unocrable layer", true);
    h.wait_for(counts(0, 0, 0, 1));
    let results = h.search("unocrable");
    assert_eq!(results.len(), 1, "the old text stays searchable");
    assert_eq!(results[0].method.as_deref(), Some("fake"));
    assert_eq!(h.status().2[0].error, "could not read unocrable layer");

    h.upload("unocrable layer", false);
    h.wait_for(counts(0, 0, 1, 0));
    assert_eq!(h.search("unocrable").len(), 1, "a plain retry indexes it again");
    assert!(h.status().2.is_empty());
}

#[test]
fn re_extracting_a_blob_that_is_extracting_is_refused_as_busy() {
    let mut h = Harness::new();
    h.index("doc one");
    h.wait_for(counts(0, 1, 0, 0));
    match h.upload("doc one", true) {
        Reply::Error { code: ErrorCode::Busy, .. } => {}
        other => panic!("expected busy, got {other:?}"),
    }
    h.gate.open();
    h.wait_for(counts(0, 0, 1, 0));
    assert_eq!(h.staging_files(), 0);
}

#[test]
fn a_queued_blob_re_extracted_runs_once_with_forced_ocr() {
    let mut h = Harness::new();
    h.update(SettingsUpdate { paused: Some(true), ..Default::default() });
    h.index("doc one");
    assert_eq!(h.upload("doc one", true), QUEUED);
    h.gate.open();
    h.update(SettingsUpdate { paused: Some(false), ..Default::default() });
    h.wait_for(counts(0, 0, 1, 0));
    assert_eq!(h.gate.runs(), 1);
    assert_eq!(h.search("forced").len(), 1);
}

#[test]
fn staging_files_are_kept_while_queued_and_deleted_when_each_job_ends() {
    let mut h = Harness::new();
    h.update(SettingsUpdate { paused: Some(true), ..Default::default() });
    h.index("doc one");
    h.index("fail two");
    h.index("doc one"); // bytes already queued: not kept
    assert_eq!(h.staging_files(), 2);

    h.gate.open();
    h.update(SettingsUpdate { paused: Some(false), ..Default::default() });
    h.wait_for(counts(0, 0, 1, 1));
    assert_eq!(h.staging_files(), 0, "no bytes are kept after a Job, indexed or failed");
}

#[test]
fn queued_jobs_survive_a_restart() {
    let mut h = Harness::new();
    h.update(SettingsUpdate { paused: Some(true), ..Default::default() });
    h.index("doc one");
    h.index("doc two");

    h.restart();
    assert_eq!(h.jobs(), counts(2, 0, 0, 0));
    h.gate.open();
    h.update(SettingsUpdate { paused: Some(false), ..Default::default() });
    h.wait_for(counts(0, 0, 2, 0));
    assert_eq!(h.search("doc").len(), 2);
    assert_eq!(h.staging_files(), 0);
}

#[test]
fn a_restart_deletes_staging_files_and_work_folders_nothing_refers_to() {
    let mut h = Harness::new();
    h.update(SettingsUpdate { paused: Some(true), ..Default::default() });
    h.index("doc one");
    let dir = h.paths.staging_dir.clone();
    // Left by a daemon or shim that stopped part way.
    let hour_ago = std::time::SystemTime::now() - Duration::from_secs(3600);
    let orphan = dir.join("upload-999-1");
    fs::write(&orphan, "plaintext").unwrap();
    fs::File::options().write(true).open(&orphan).unwrap().set_modified(hour_ago).unwrap();
    fs::create_dir(dir.join("job-x1y2z3")).unwrap();
    fs::write(dir.join("job-x1y2z3").join("page-1.png"), "plaintext").unwrap();
    // A shim may have just finished this one and not yet handed it over.
    fs::write(dir.join("upload-1000-1"), "just written").unwrap();

    h.restart();

    let mut left: Vec<String> =
        fs::read_dir(&dir).unwrap().map(|e| e.unwrap().file_name().into_string().unwrap()).collect();
    left.sort();
    assert_eq!(left, ["upload-1", "upload-1000-1"], "the queued Job's bytes and the fresh upload stay");
    h.gate.open();
    h.update(SettingsUpdate { paused: Some(false), ..Default::default() });
    h.wait_for(counts(0, 0, 1, 0));
    assert_eq!(h.search("doc").len(), 1);
}

#[test]
fn a_job_interrupted_by_a_restart_runs_again() {
    let mut h = Harness::new();
    h.index("doc one");
    h.wait_for(counts(0, 1, 0, 0));

    h.restart();
    h.gate.open();
    h.wait_for(counts(0, 0, 1, 0));
    assert_eq!(h.search("doc").len(), 1);
}

#[test]
fn a_queued_job_whose_bytes_are_gone_fails_and_asks_for_a_retry() {
    let mut h = Harness::new();
    h.update(SettingsUpdate { paused: Some(true), ..Default::default() });
    h.index("doc one");
    for f in fs::read_dir(&h.paths.staging_dir).unwrap() {
        fs::remove_file(f.unwrap().path()).unwrap();
    }
    h.update(SettingsUpdate { paused: Some(false), ..Default::default() });
    h.wait_for(counts(0, 0, 0, 1));
    assert!(h.status().2[0].error.contains("retry"), "{:?}", h.status().2);
    assert_eq!(h.gate.runs(), 0);
}
