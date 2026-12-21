//! Seam 1, clean-up: Remove Location and its cascade from Sighting to Blob,
//! moves, and Reconcile folder, through the request protocol.

use std::fs;
use std::path::Path;
use std::sync::{Arc, Condvar, Mutex};
use std::time::{Duration, Instant};

use dochound_daemon::extract::{ExtractOptions, Extraction, Extractor};
use dochound_daemon::Daemon;
use dochound_protocol::paths::Paths;
use dochound_protocol::{
    Account, CheckBlob, JobCounts, JobState, RecordSighting, RemoveLocation, Reply, Request,
    SearchResult, SettingsUpdate, SkipReason, SkippedCounts, TextSearch, UploadBlob,
};
use sha2::{Digest, Sha256};

/// "Extracts" a file's own bytes as its text. While `hold` is set, Jobs wait
/// for it to be released, so a test can act while a Job is extracting.
#[derive(Clone, Default)]
struct Echo {
    hold: Arc<(Mutex<bool>, Condvar)>,
}

impl Echo {
    fn hold(&self, on: bool) {
        *self.hold.0.lock().unwrap() = on;
        self.hold.1.notify_all();
    }
}

impl Extractor for Echo {
    fn extract(&self, file: &Path, _mime: &str, _opts: &ExtractOptions) -> Result<Extraction, String> {
        let text = fs::read_to_string(file).map_err(|e| e.to_string())?;
        let (held, wake) = &*self.hold;
        let mut held = held.lock().unwrap();
        while *held {
            held = wake.wait(held).unwrap();
        }
        Ok(Extraction { text, method: "fake".into(), language: None })
    }
}

struct Harness {
    _dir: tempfile::TempDir,
    paths: Paths,
    daemon: Daemon,
    echo: Echo,
    staged: u32,
}

impl Harness {
    fn new() -> Self {
        let dir = tempfile::tempdir().unwrap();
        let paths = Paths::in_dir(dir.path().join("dochound"));
        let echo = Echo::default();
        let daemon = Daemon::with_extractor(&paths, Box::new(echo.clone())).unwrap();
        Harness { _dir: dir, paths, daemon, echo, staged: 0 }
    }

    fn request(&self, request: Request) -> Reply {
        self.daemon.handle(request)
    }

    fn record(&self, s: RecordSighting) -> Reply {
        self.request(Request::RecordSighting(s))
    }

    /// Uploads `text` as a Blob's bytes, without waiting for its Job.
    fn upload(&mut self, text: &str) -> Reply {
        self.staged += 1;
        let staging = format!("upload-{}", self.staged);
        fs::create_dir_all(&self.paths.staging_dir).unwrap();
        fs::write(self.paths.staging_dir.join(&staging), text).unwrap();
        self.request(Request::UploadBlob(UploadBlob {
            hash: sha256(text),
            mime: "application/pdf".into(),
            staging,
            force_ocr: false,
        }))
    }

    /// Records a Sighting of `text` and uploads it, then waits for its Job.
    fn index(&mut self, s: RecordSighting, text: &str) {
        assert!(matches!(self.record(s), Reply::SightingRecorded { .. }));
        self.upload(text);
        self.wait_for_jobs();
    }

    fn wait_for_jobs(&self) {
        let deadline = Instant::now() + Duration::from_secs(5);
        while self.jobs().queued + self.jobs().extracting > 0 {
            assert!(Instant::now() < deadline, "the Jobs did not finish");
            std::thread::sleep(Duration::from_millis(5));
        }
    }

    fn status(&self) -> (JobCounts, SkippedCounts) {
        match self.request(Request::Status) {
            Reply::Status { jobs, skipped, .. } => (jobs, skipped),
            other => panic!("expected status, got {other:?}"),
        }
    }

    fn jobs(&self) -> JobCounts {
        self.status().0
    }

    fn skipped(&self) -> SkippedCounts {
        self.status().1
    }

    fn check(&self, text: &str) -> Reply {
        self.request(Request::CheckBlob(CheckBlob { hash: sha256(text) }))
    }

    fn search(&self, query: &str) -> Vec<SearchResult> {
        match self.request(Request::TextSearch(TextSearch { query: query.into(), ..Default::default() })) {
            Reply::SearchResults { results, .. } => results,
            other => panic!("expected search results, got {other:?}"),
        }
    }

    fn remove(&self, message_id: &str, folder: &str) -> Reply {
        self.request(Request::RemoveLocation(RemoveLocation {
            account: account(),
            message_id: message_id.into(),
            folder: folder.into(),
        }))
    }

    fn staging_files(&self) -> usize {
        fs::read_dir(&self.paths.staging_dir).map(|d| d.count()).unwrap_or(0)
    }
}

fn sha256(text: &str) -> String {
    hex::encode(Sha256::digest(text.as_bytes()))
}

const WORK: &str = "al@example.com/imap";

fn account() -> Account {
    Account { key: WORK.into(), id_hint: Some("account1".into()) }
}

/// A Sighting of `text` as part 1.2 of `message_id` in `/INBOX`.
fn hashed(message_id: &str, filename: &str, text: &str) -> RecordSighting {
    RecordSighting {
        account: account(),
        message_id: message_id.into(),
        synthetic: false,
        part_name: "1.2".into(),
        hash: Some(sha256(text)),
        skip_reason: None,
        filename: filename.into(),
        subject: "Scans".into(),
        author: "Al <al@example.com>".into(),
        date: 1_745_000_000_000,
        folder: "/INBOX".into(),
    }
}

fn skipped(message_id: &str, part_name: &str, reason: SkipReason) -> RecordSighting {
    RecordSighting {
        part_name: part_name.into(),
        hash: None,
        skip_reason: Some(reason),
        ..hashed(message_id, "scan.pdf", "")
    }
}

const UNKNOWN: Reply = Reply::BlobChecked { known: false, job: None, error: None };

fn removed(locations: u32, sightings: u32, blobs: u32) -> Reply {
    Reply::LocationRemoved { locations, sightings, blobs }
}

// Remove Location and the cascade.

#[test]
fn removing_the_last_location_of_a_blobs_last_sighting_deletes_the_blob_and_its_text() {
    let mut h = Harness::new();
    h.index(hashed("pcn@council", "pcn.pdf", "penalty charge notice"), "penalty charge notice");

    assert_eq!(h.remove("pcn@council", "/INBOX"), removed(1, 1, 1));

    assert!(h.search("penalty").is_empty());
    assert!(h.search("pcn").is_empty(), "the filename is gone too");
    assert_eq!(h.check("penalty charge notice"), UNKNOWN, "the add-on would send the bytes again");
    assert_eq!(h.jobs(), JobCounts::default());
}

#[test]
fn a_blob_still_sighted_in_another_message_stays_and_loses_only_that_filename() {
    let mut h = Harness::new();
    h.index(hashed("pcn@council", "pcn.pdf", "penalty charge notice"), "penalty charge notice");
    h.record(hashed("fwd@home", "forwarded.pdf", "penalty charge notice"));

    assert_eq!(h.remove("pcn@council", "/INBOX"), removed(1, 1, 0));

    let results = h.search("penalty");
    assert_eq!(results.len(), 1);
    assert_eq!(results[0].sighting.message_id, "fwd@home");
    assert!(h.search("pcn").is_empty(), "the removed Sighting's filename no longer finds the Blob");
    assert_eq!(h.search("forwarded").len(), 1);
}

#[test]
fn a_queued_blob_left_with_no_sightings_is_dropped_with_its_staging_file() {
    let mut h = Harness::new();
    h.request(Request::UpdateSettings(SettingsUpdate { paused: Some(true), ..Default::default() }));
    h.record(hashed("pcn@council", "pcn.pdf", "penalty charge notice"));
    h.upload("penalty charge notice");
    assert_eq!(h.staging_files(), 1);

    assert_eq!(h.remove("pcn@council", "/INBOX"), removed(1, 1, 1));

    assert_eq!(h.staging_files(), 0, "no plaintext copy is left behind");
    assert_eq!(h.jobs(), JobCounts::default());
    h.request(Request::UpdateSettings(SettingsUpdate { paused: Some(false), ..Default::default() }));
    h.wait_for_jobs();
    assert_eq!(h.jobs(), JobCounts::default(), "the dropped Job never runs");
}

#[test]
fn a_blob_deleted_while_extracting_finishes_harmlessly_and_is_not_searchable() {
    let mut h = Harness::new();
    h.echo.hold(true);
    h.record(hashed("pcn@council", "pcn.pdf", "penalty charge notice"));
    h.upload("penalty charge notice");
    let deadline = Instant::now() + Duration::from_secs(5);
    while h.jobs().extracting == 0 {
        assert!(Instant::now() < deadline, "the Job did not start");
        std::thread::sleep(Duration::from_millis(5));
    }

    assert_eq!(h.remove("pcn@council", "/INBOX"), removed(1, 1, 1));
    h.echo.hold(false);
    let deadline = Instant::now() + Duration::from_secs(5);
    while !h.daemon.is_idle() {
        assert!(Instant::now() < deadline, "the Job did not finish");
        std::thread::sleep(Duration::from_millis(5));
    }

    assert_eq!(h.jobs(), JobCounts::default());
    assert!(h.search("penalty").is_empty());
    assert_eq!(h.staging_files(), 0);
    assert_eq!(h.check("penalty charge notice"), UNKNOWN);
}

#[test]
fn a_sighting_that_becomes_skipped_on_re_index_takes_its_unsighted_blob_with_it() {
    let mut h = Harness::new();
    h.index(hashed("scan@x", "scan.pdf", "big scan"), "big scan");

    // The size limit was lowered and the message indexed again.
    h.record(skipped("scan@x", "1.2", SkipReason::TooLarge));

    assert_eq!(h.check("big scan"), UNKNOWN);
    assert_eq!(h.jobs(), JobCounts::default());
    assert_eq!(h.skipped(), SkippedCounts { too_large: 1, ..Default::default() });
}

#[test]
fn a_sighting_whose_bytes_changed_takes_its_old_unsighted_blob_with_it() {
    let mut h = Harness::new();
    h.index(hashed("scan@x", "scan.pdf", "first version"), "first version");

    h.index(hashed("scan@x", "scan.pdf", "second version"), "second version");

    assert_eq!(h.check("first version"), UNKNOWN);
    assert!(h.search("first").is_empty());
    assert_eq!(h.search("second").len(), 1);
    assert_eq!(h.jobs().indexed, 1);
}
