//! Seam 1: the daemon's request protocol, against a fresh temporary Index.

use std::fs;
use std::path::Path;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant};

use dochound_daemon::extract::{ExtractError, ExtractOptions, Extraction, Extractor, Pipeline};
use dochound_daemon::Daemon;
use dochound_protocol::paths::Paths;
use dochound_protocol::{
    Account, CheckBlob, ErrorCode, JobState, RecordSighting, RemoveLocation, Reply, Request, SearchResult,
    TextSearch, UploadBlob, MATCH_END, MATCH_START,
};
use sha2::{Digest, Sha256};

const NATIVE_TEXT_PDF: &[u8] = include_bytes!("../../../testdata/native-text.pdf");

const QUEUED: Reply = Reply::BlobUploaded { job: JobState::Queued, error: None };

struct Harness {
    _dir: tempfile::TempDir,
    paths: Paths,
    daemon: Daemon,
    staged: u32,
}

impl Harness {
    fn new() -> Self {
        Self::with_extractor(Box::new(Pipeline::default()))
    }

    /// A daemon whose extractor counts its runs, so a test can see how many
    /// times a Blob's text was extracted.
    fn counting() -> (Self, Arc<AtomicUsize>) {
        let runs = Arc::new(AtomicUsize::new(0));
        let h = Self::with_extractor(Box::new(Counting { runs: runs.clone(), inner: Pipeline::default() }));
        (h, runs)
    }

    fn with_extractor(extractor: Box<dyn Extractor>) -> Self {
        let dir = tempfile::tempdir().unwrap();
        let paths = Paths::in_dir(dir.path().join("dochound"));
        let daemon = Daemon::with_extractor(&paths, extractor).unwrap();
        Harness { _dir: dir, paths, daemon, staged: 0 }
    }

    /// Writes bytes into the staging directory as the shim would.
    fn stage(&mut self, bytes: &[u8]) -> String {
        self.staged += 1;
        let name = format!("upload-{}", self.staged);
        fs::create_dir_all(&self.paths.staging_dir).unwrap();
        fs::write(self.paths.staging_dir.join(&name), bytes).unwrap();
        name
    }

    fn record(&self, sighting: RecordSighting) -> Reply {
        self.daemon.handle(Request::RecordSighting(sighting))
    }

    fn upload(&mut self, bytes: &[u8]) -> (Reply, String) {
        self.upload_as(bytes, "application/pdf")
    }

    /// Uploads `bytes` as the add-on would for an Attachment of type `mime`.
    fn upload_as(&mut self, bytes: &[u8], mime: &str) -> (Reply, String) {
        let staging = self.stage(bytes);
        let reply = self.upload_staged_as(&sha256(bytes), &staging, mime);
        (reply, staging)
    }

    /// Uploads staged bytes and waits for the Job queue to settle.
    fn upload_staged(&self, hash: &str, staging: &str) -> Reply {
        self.upload_staged_as(hash, staging, "application/pdf")
    }

    fn upload_staged_as(&self, hash: &str, staging: &str, mime: &str) -> Reply {
        let reply = self.daemon.handle(Request::UploadBlob(UploadBlob {
            hash: hash.to_string(),
            mime: mime.into(),
            staging: staging.to_string(),
            force_ocr: false,
            embed_only: false,
        }));
        self.wait_for_jobs();
        reply
    }

    /// Waits until no Job is queued or extracting.
    fn wait_for_jobs(&self) {
        let deadline = Instant::now() + Duration::from_secs(30);
        loop {
            match self.daemon.handle(Request::Status) {
                Reply::Status { jobs, .. } if jobs.queued + jobs.extracting == 0 => return,
                Reply::Status { .. } => {}
                other => panic!("expected status, got {other:?}"),
            }
            assert!(Instant::now() < deadline, "Jobs did not finish");
            std::thread::sleep(Duration::from_millis(10));
        }
    }

    fn check(&self, hash: &str) -> Reply {
        self.daemon.handle(Request::CheckBlob(CheckBlob { hash: hash.to_string() }))
    }

    fn search(&self, query: &str) -> Vec<SearchResult> {
        match self.daemon.handle(Request::TextSearch(TextSearch {
            query: query.into(),
            ..Default::default()
        })) {
            Reply::SearchResults { results, .. } => results,
            other => panic!("expected search results, got {other:?}"),
        }
    }
}

struct Counting {
    runs: Arc<AtomicUsize>,
    inner: Pipeline,
}

impl Extractor for Counting {
    fn extract(
        &self,
        file: &Path,
        mime: &str,
        opts: &ExtractOptions,
    ) -> Result<Extraction, ExtractError> {
        self.runs.fetch_add(1, Ordering::SeqCst);
        self.inner.extract(file, mime, opts)
    }
}

fn sha256(bytes: &[u8]) -> String {
    hex::encode(Sha256::digest(bytes))
}

fn sighting(hash: &str, filename: &str) -> RecordSighting {
    RecordSighting {
        account: Account {
            key: "al@example.com/imap".into(),
            id_hint: Some("account1".into()),
        },
        message_id: "parking-fine@council.example".into(),
        synthetic: false,
        part_name: "1.2".into(),
        hash: Some(hash.into()),
        skip_reason: None,
        filename: filename.into(),
        subject: "Your penalty charge notice".into(),
        author: "Council <noreply@council.example>".into(),
        date: 1_745_000_000_000,
        folder: "INBOX".into(),
    }
}

fn plain(snippet: &str) -> String {
    snippet.replace([MATCH_START, MATCH_END], "")
}

#[test]
fn uploaded_native_text_pdf_is_found_by_its_words() {
    let mut h = Harness::new();
    let hash = sha256(NATIVE_TEXT_PDF);

    assert_eq!(
        h.record(sighting(&hash, "pcn.pdf")),
        Reply::SightingRecorded { created: true }
    );
    let (reply, _) = h.upload(NATIVE_TEXT_PDF);
    assert_eq!(reply, QUEUED);

    let results = h.search("parking");
    assert_eq!(results.len(), 1);
    let r = &results[0];
    assert_eq!(r.hash, hash);
    assert_eq!(r.filename, "pcn.pdf");
    assert_eq!(r.method.as_deref(), Some("pdftotext"));
    assert!(
        r.snippet.contains(&format!("{MATCH_START}Parking{MATCH_END}")),
        "snippet should mark the match: {:?}",
        r.snippet
    );
    assert_eq!(r.sighting.message_id, "parking-fine@council.example");
    assert_eq!(r.sighting.account.key, "al@example.com/imap");
    assert_eq!(r.sighting.folders, vec!["INBOX".to_string()]);
    assert_eq!(r.other_sightings, 0);
}

#[test]
fn upload_whose_bytes_do_not_match_the_hash_is_rejected() {
    let mut h = Harness::new();
    let claimed = sha256(b"something else entirely");
    h.record(sighting(&claimed, "pcn.pdf"));

    let staging = h.stage(NATIVE_TEXT_PDF);
    match h.upload_staged(&claimed, &staging) {
        Reply::Error { code, .. } => assert_eq!(code, ErrorCode::HashMismatch),
        other => panic!("expected a hash mismatch, got {other:?}"),
    }
    assert!(h.search("parking").is_empty());
    assert!(!h.paths.staging_dir.join(&staging).exists(), "staging file must be deleted");
}

#[test]
fn an_upload_with_a_malformed_hash_is_refused_and_its_staging_file_deleted() {
    let mut h = Harness::new();
    let staging = h.stage(NATIVE_TEXT_PDF);
    match h.upload_staged("not-a-hash", &staging) {
        Reply::Error { code, .. } => assert_eq!(code, ErrorCode::BadRequest),
        other => panic!("expected bad request, got {other:?}"),
    }
    assert!(!h.paths.staging_dir.join(&staging).exists(), "staging file must be deleted");
}

#[test]
fn staging_file_is_deleted_after_the_job() {
    let mut h = Harness::new();
    h.record(sighting(&sha256(NATIVE_TEXT_PDF), "pcn.pdf"));
    let (_, staging) = h.upload(NATIVE_TEXT_PDF);
    assert!(!h.paths.staging_dir.join(&staging).exists());
}

#[test]
fn upload_cannot_name_a_file_outside_the_staging_directory() {
    let h = Harness::new();
    let outside = h.paths.data_dir.join("precious.txt");
    fs::write(&outside, b"keep me").unwrap();
    match h.upload_staged(&sha256(b"keep me"), "../precious.txt") {
        Reply::Error { code, .. } => assert_eq!(code, ErrorCode::BadRequest),
        other => panic!("expected bad request, got {other:?}"),
    }
    assert!(outside.exists());
}

#[test]
fn a_blob_is_found_by_its_filename() {
    let mut h = Harness::new();
    h.record(sighting(&sha256(NATIVE_TEXT_PDF), "westminster-penalty.pdf"));
    h.upload(NATIVE_TEXT_PDF);

    let results = h.search("westminster");
    assert_eq!(results.len(), 1);
    assert_eq!(results[0].filename, "westminster-penalty.pdf");
}

#[test]
fn search_finds_nothing_for_absent_words_and_tolerates_stray_syntax() {
    let mut h = Harness::new();
    h.record(sighting(&sha256(NATIVE_TEXT_PDF), "pcn.pdf"));
    h.upload(NATIVE_TEXT_PDF);

    assert!(h.search("mortgage").is_empty());
    let results = h.search("PCN 4711)");
    assert_eq!(results.len(), 1, "unbalanced syntax is searched as a phrase");
    assert!(plain(&results[0].snippet).contains("PCN 4711"));
}

#[test]
fn recording_an_existing_sighting_adds_its_location() {
    let mut h = Harness::new();
    let hash = sha256(NATIVE_TEXT_PDF);
    h.record(sighting(&hash, "pcn.pdf"));
    h.upload(NATIVE_TEXT_PDF);

    let again = RecordSighting { folder: "[Gmail]/All Mail".into(), ..sighting(&hash, "pcn.pdf") };
    assert_eq!(h.record(again), Reply::SightingRecorded { created: false });

    let results = h.search("parking");
    assert_eq!(results.len(), 1);
    assert_eq!(results[0].sighting.folders, vec!["INBOX", "[Gmail]/All Mail"]);
    assert_eq!(results[0].other_sightings, 0);
}

#[test]
fn a_blob_seen_in_several_messages_and_accounts_is_one_result_showing_the_newest() {
    let mut h = Harness::new();
    let hash = sha256(NATIVE_TEXT_PDF);
    h.record(sighting(&hash, "pcn.pdf"));
    h.upload(NATIVE_TEXT_PDF);
    h.record(RecordSighting {
        account: Account { key: "al@work.example/pop3".into(), id_hint: Some("account2".into()) },
        message_id: "fwd-pcn@work.example".into(),
        filename: "forwarded-pcn.pdf".into(),
        subject: "Fwd: Your penalty charge notice".into(),
        date: 1_746_000_000_000,
        ..sighting(&hash, "pcn.pdf")
    });

    let results = h.search("parking");
    assert_eq!(results.len(), 1);
    let r = &results[0];
    assert_eq!(r.other_sightings, 1);
    assert_eq!(r.sighting.message_id, "fwd-pcn@work.example");
    assert_eq!(r.sighting.account.key, "al@work.example/pop3");
    assert_eq!(r.sighting.account.id_hint.as_deref(), Some("account2"));
    assert_eq!(r.filename, "forwarded-pcn.pdf");
    assert_eq!(h.search("forwarded").len(), 1, "every Sighting's filename is searchable");
}

#[test]
fn a_sighting_recorded_after_its_upload_is_searchable() {
    let mut h = Harness::new();
    let hash = sha256(NATIVE_TEXT_PDF);
    let (reply, _) = h.upload(NATIVE_TEXT_PDF);
    assert_eq!(reply, QUEUED);
    assert!(h.search("parking").is_empty(), "a Blob with no Sighting is not a result");

    h.record(sighting(&hash, "council-letter.pdf"));
    assert_eq!(h.search("parking").len(), 1);
    assert_eq!(h.search("council").len(), 1, "the filename is searchable too");
}

#[test]
fn uploading_a_known_blob_again_is_harmless() {
    let mut h = Harness::new();
    h.record(sighting(&sha256(NATIVE_TEXT_PDF), "pcn.pdf"));
    h.upload(NATIVE_TEXT_PDF);
    let (reply, staging) = h.upload(NATIVE_TEXT_PDF);
    assert_eq!(reply, Reply::BlobUploaded { job: JobState::Indexed, error: None });
    assert!(!h.paths.staging_dir.join(staging).exists());
    assert_eq!(h.search("parking").len(), 1);
}

#[test]
fn a_file_that_is_not_a_pdf_or_image_fails_its_job_permanently() {
    let mut h = Harness::new();
    let bytes = b"MZ\x90\x00 a program renamed to scaler5.jpg";
    h.record(sighting(&sha256(bytes), "scaler5.jpg"));
    assert_eq!(h.upload_as(bytes, "image/jpeg").0, QUEUED);
    assert_eq!(
        h.check(&sha256(bytes)),
        Reply::BlobChecked {
            known: true,
            job: Some(JobState::Failed),
            error: Some("not a PDF or image: its bytes are neither, whatever its name or type (image/jpeg) says".into())
        }
    );
    match h.daemon.handle(Request::Status) {
        Reply::Status { jobs, recent_errors, .. } => {
            assert_eq!((jobs.failed, jobs.failed_permanently), (1, 1));
            assert!(recent_errors[0].permanent);
        }
        other => panic!("expected status, got {other:?}"),
    }
}

#[test]
fn an_empty_attachment_fails_its_job_permanently() {
    let mut h = Harness::new();
    h.record(sighting(&sha256(b""), "Image_kvotx0qpkkm.png"));
    h.upload_as(b"", "image/png");
    match h.check(&sha256(b"")) {
        Reply::BlobChecked { job: Some(JobState::Failed), error: Some(e), .. } => {
            assert_eq!(e, "the attachment is empty")
        }
        other => panic!("expected a failed Job, got {other:?}"),
    }
}

#[test]
fn check_blob_says_a_blob_is_unknown_until_its_bytes_are_uploaded() {
    let mut h = Harness::new();
    let hash = sha256(NATIVE_TEXT_PDF);
    assert_eq!(h.check(&hash), Reply::BlobChecked { known: false, job: None, error: None });

    h.record(sighting(&hash, "pcn.pdf"));
    assert_eq!(
        h.check(&hash),
        Reply::BlobChecked { known: false, job: None, error: None },
        "a Sighting alone does not make the Blob known"
    );

    h.upload(NATIVE_TEXT_PDF);
    assert_eq!(h.check(&hash), Reply::BlobChecked { known: true, job: Some(JobState::Indexed), error: None });
}

#[test]
fn a_blob_whose_job_failed_is_known_so_a_re_index_does_not_send_it_again() {
    let mut h = Harness::new();
    let bytes = b"just some plain text, not a PDF";
    h.upload(bytes);
    assert_eq!(
        h.check(&sha256(bytes)),
        Reply::BlobChecked {
            known: true,
            job: Some(JobState::Failed),
            error: Some("not a PDF or image: its bytes are neither, whatever its name or type (application/pdf) says".into())
        }
    );
}

#[test]
fn bytes_that_do_not_match_their_hash_leave_the_blob_unknown() {
    let mut h = Harness::new();
    let claimed = sha256(b"something else entirely");
    let staging = h.stage(NATIVE_TEXT_PDF);
    h.upload_staged(&claimed, &staging);
    assert_eq!(h.check(&claimed), Reply::BlobChecked { known: false, job: None, error: None });
    assert_eq!(
        h.check(&sha256(NATIVE_TEXT_PDF)),
        Reply::BlobChecked { known: false, job: None, error: None },
        "the daemon's own hash of the bytes must not be recorded either"
    );
}

#[test]
fn check_blob_rejects_a_malformed_hash() {
    let h = Harness::new();
    for bad in ["", "ABC", &"A".repeat(64), &"g".repeat(64)] {
        match h.check(bad) {
            Reply::Error { code, .. } => assert_eq!(code, ErrorCode::BadRequest, "{bad:?}"),
            other => panic!("expected bad request for {bad:?}, got {other:?}"),
        }
    }
}

/// What the add-on does for one Attachment: Check Blob, record the Sighting,
/// and upload the bytes only if the Blob is unknown. Returns whether it uploaded.
fn index_attachment(h: &mut Harness, bytes: &[u8], s: RecordSighting) -> bool {
    let known = match h.check(&sha256(bytes)) {
        Reply::BlobChecked { known, .. } => known,
        other => panic!("expected blob_checked, got {other:?}"),
    };
    assert!(matches!(h.record(s), Reply::SightingRecorded { .. }));
    if !known {
        h.upload(bytes);
    }
    !known
}

#[test]
fn a_pdf_forwarded_in_several_messages_is_extracted_once_and_has_several_sightings() {
    let (mut h, runs) = Harness::counting();
    let hash = sha256(NATIVE_TEXT_PDF);
    let uploads: Vec<bool> = ["original@council.example", "fwd-1@home.example", "fwd-2@home.example"]
        .into_iter()
        .map(|id| {
            let s = RecordSighting { message_id: id.into(), ..sighting(&hash, "pcn.pdf") };
            index_attachment(&mut h, NATIVE_TEXT_PDF, s)
        })
        .collect();

    assert_eq!(uploads, vec![true, false, false], "only the first message sends bytes");
    assert_eq!(runs.load(Ordering::SeqCst), 1);
    let results = h.search("parking");
    assert_eq!(results.len(), 1);
    assert_eq!(results[0].other_sightings, 2);
}

#[test]
fn identical_bytes_in_two_accounts_are_one_blob_extracted_once() {
    let (mut h, runs) = Harness::counting();
    let hash = sha256(NATIVE_TEXT_PDF);
    let home = sighting(&hash, "pcn.pdf");
    let work = RecordSighting {
        account: Account { key: "al@work.example/imap".into(), id_hint: Some("account2".into()) },
        ..sighting(&hash, "pcn.pdf")
    };

    assert!(index_attachment(&mut h, NATIVE_TEXT_PDF, home));
    assert!(!index_attachment(&mut h, NATIVE_TEXT_PDF, work), "the second Account sends no bytes");

    assert_eq!(runs.load(Ordering::SeqCst), 1);
    let results = h.search("parking");
    assert_eq!(results.len(), 1, "one Blob, so one result");
    assert_eq!(
        results[0].other_sightings, 1,
        "the same Message-ID and part in another Account is a separate Sighting"
    );
}

#[test]
fn uploading_the_same_bytes_twice_extracts_them_once() {
    let (mut h, runs) = Harness::counting();
    h.record(sighting(&sha256(NATIVE_TEXT_PDF), "pcn.pdf"));
    h.upload(NATIVE_TEXT_PDF);
    h.upload(NATIVE_TEXT_PDF);
    assert_eq!(runs.load(Ordering::SeqCst), 1);
}

#[test]
fn the_same_message_in_inbox_all_mail_and_a_label_is_one_sighting_with_three_locations() {
    let mut h = Harness::new();
    let hash = sha256(NATIVE_TEXT_PDF);
    let folders = ["INBOX", "[Gmail]/All Mail", "Receipts/Council"];
    let created: Vec<Reply> = folders
        .iter()
        .map(|f| h.record(RecordSighting { folder: (*f).into(), ..sighting(&hash, "pcn.pdf") }))
        .collect();
    h.upload(NATIVE_TEXT_PDF);

    assert_eq!(
        created,
        vec![
            Reply::SightingRecorded { created: true },
            Reply::SightingRecorded { created: false },
            Reply::SightingRecorded { created: false },
        ]
    );
    let results = h.search("parking");
    assert_eq!(results.len(), 1);
    assert_eq!(results[0].other_sightings, 0);
    assert_eq!(results[0].sighting.folders, vec!["INBOX", "Receipts/Council", "[Gmail]/All Mail"]);
}

#[test]
fn re_indexing_a_folder_sends_no_bytes_and_adds_no_sightings() {
    let (mut h, runs) = Harness::counting();
    let hash = sha256(NATIVE_TEXT_PDF);
    let messages = ["a@example.com", "b@example.com"];
    for pass in 0..2 {
        for id in messages {
            let s = RecordSighting { message_id: id.into(), ..sighting(&hash, "pcn.pdf") };
            let uploaded = index_attachment(&mut h, NATIVE_TEXT_PDF, s);
            assert_eq!(uploaded, pass == 0 && id == messages[0], "pass {pass}, {id}");
        }
    }
    assert_eq!(runs.load(Ordering::SeqCst), 1);
    let results = h.search("parking");
    assert_eq!(results[0].other_sightings, 1);
    assert_eq!(results[0].sighting.folders, vec!["INBOX"]);
}

// Synthetic Message-IDs and Remove Location (Open Message, ticket #8).

fn remove_location(h: &Harness, message_id: &str, folder: &str) -> Reply {
    h.daemon.handle(Request::RemoveLocation(RemoveLocation {
        account: Account { key: "al@example.com/imap".into(), id_hint: None },
        message_id: message_id.into(),
        folder: folder.into(),
    }))
}

#[test]
fn a_synthetic_message_id_is_marked_synthetic_in_search_results() {
    let mut h = Harness::new();
    let hash = sha256(NATIVE_TEXT_PDF);
    h.record(RecordSighting {
        message_id: "synthetic:0123abcd".into(),
        synthetic: true,
        ..sighting(&hash, "pcn.pdf")
    });
    h.upload(NATIVE_TEXT_PDF);

    let results = h.search("parking");
    assert_eq!(results[0].sighting.message_id, "synthetic:0123abcd");
    assert!(results[0].sighting.synthetic);
}

#[test]
fn removing_one_location_of_a_gmail_message_keeps_its_other_labels() {
    let mut h = Harness::new();
    let hash = sha256(NATIVE_TEXT_PDF);
    for folder in ["INBOX", "[Gmail]/All Mail", "Receipts"] {
        h.record(RecordSighting { folder: folder.into(), ..sighting(&hash, "pcn.pdf") });
    }
    h.upload(NATIVE_TEXT_PDF);

    assert_eq!(
        remove_location(&h, "parking-fine@council.example", "INBOX"),
        Reply::LocationRemoved { locations: 1, sightings: 0, blobs: 0 }
    );

    let results = h.search("parking");
    assert_eq!(results.len(), 1);
    assert_eq!(results[0].sighting.folders, vec!["Receipts", "[Gmail]/All Mail"]);
}

#[test]
fn removing_the_last_location_removes_the_sighting_from_search() {
    let mut h = Harness::new();
    let hash = sha256(NATIVE_TEXT_PDF);
    h.record(sighting(&hash, "pcn.pdf"));
    h.record(RecordSighting { part_name: "1.3".into(), ..sighting(&hash, "copy.pdf") });
    h.record(RecordSighting { message_id: "fwd@home.example".into(), ..sighting(&hash, "pcn.pdf") });
    h.upload(NATIVE_TEXT_PDF);

    assert_eq!(
        remove_location(&h, "parking-fine@council.example", "INBOX"),
        Reply::LocationRemoved { locations: 2, sightings: 2, blobs: 0 },
        "every part of the message loses the Location"
    );

    let results = h.search("parking");
    assert_eq!(results.len(), 1);
    assert_eq!(results[0].sighting.message_id, "fwd@home.example");
    assert_eq!(results[0].other_sightings, 0);

    remove_location(&h, "fwd@home.example", "INBOX");
    assert!(h.search("parking").is_empty(), "a Blob with no Sightings left is not a result");
}

#[test]
fn a_sighting_whose_last_location_was_removed_can_be_recorded_again() {
    let mut h = Harness::new();
    let hash = sha256(NATIVE_TEXT_PDF);
    h.record(sighting(&hash, "pcn.pdf"));
    h.upload(NATIVE_TEXT_PDF);
    remove_location(&h, "parking-fine@council.example", "INBOX");

    assert_eq!(h.record(sighting(&hash, "pcn.pdf")), Reply::SightingRecorded { created: true });
    assert!(
        matches!(h.check(&hash), Reply::BlobChecked { known: false, .. }),
        "the Blob went with its last Sighting, so the add-on sends the bytes again"
    );
    h.upload(NATIVE_TEXT_PDF);
    assert_eq!(h.search("parking").len(), 1);
}

#[test]
fn removing_a_location_nobody_has_is_harmless() {
    let mut h = Harness::new();
    let hash = sha256(NATIVE_TEXT_PDF);
    h.record(sighting(&hash, "pcn.pdf"));
    h.upload(NATIVE_TEXT_PDF);

    assert_eq!(
        remove_location(&h, "parking-fine@council.example", "Trash"),
        Reply::LocationRemoved { locations: 0, sightings: 0, blobs: 0 }
    );
    assert_eq!(
        remove_location(&h, "nobody@example.com", "INBOX"),
        Reply::LocationRemoved { locations: 0, sightings: 0, blobs: 0 }
    );
    assert_eq!(h.search("parking").len(), 1);
}

#[test]
fn remove_location_only_touches_the_named_account() {
    let mut h = Harness::new();
    let hash = sha256(NATIVE_TEXT_PDF);
    h.record(sighting(&hash, "pcn.pdf"));
    h.record(RecordSighting {
        account: Account { key: "al@work.example/imap".into(), id_hint: None },
        ..sighting(&hash, "pcn.pdf")
    });
    h.upload(NATIVE_TEXT_PDF);

    remove_location(&h, "parking-fine@council.example", "INBOX");

    let results = h.search("parking");
    assert_eq!(results.len(), 1);
    assert_eq!(results[0].sighting.account.key, "al@work.example/imap");
}

#[test]
fn a_job_state_or_skip_reason_the_daemon_does_not_know_is_an_error_not_a_guess() {
    let mut h = Harness::new();
    let hash = sha256(NATIVE_TEXT_PDF);
    h.record(sighting(&hash, "pcn.pdf"));
    h.upload(NATIVE_TEXT_PDF);
    h.record(RecordSighting {
        part_name: "1.3".into(),
        hash: None,
        skip_reason: Some(dochound_protocol::SkipReason::TooLarge),
        ..sighting(&hash, "huge.pdf")
    });
    // As an Index written by a newer daemon, or damaged, might hold.
    let db = rusqlite::Connection::open(h.paths.data_dir.join("index.sqlite3")).unwrap();
    db.execute("UPDATE blobs SET job_state = 'archived'", []).unwrap();

    for reply in [h.check(&hash), h.daemon.handle(Request::Status)] {
        assert!(matches!(reply, Reply::Error { code: ErrorCode::Internal, .. }), "{reply:?}");
    }

    db.execute("UPDATE blobs SET job_state = 'indexed'", []).unwrap();
    db.execute("UPDATE sightings SET skip_reason = 'too_old' WHERE skip_reason IS NOT NULL", []).unwrap();
    let reply = h.daemon.handle(Request::Status);
    assert!(matches!(reply, Reply::Error { code: ErrorCode::Internal, .. }), "{reply:?}");
}
