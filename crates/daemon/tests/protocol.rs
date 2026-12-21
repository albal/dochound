//! Seam 1: the daemon's request protocol, against a fresh temporary Index.

use std::fs;

use dochound_daemon::Daemon;
use dochound_protocol::paths::Paths;
use dochound_protocol::{
    Account, ErrorCode, JobState, Reply, Request, RecordSighting, SearchResult, TextSearch,
    UploadBlob, MATCH_END, MATCH_START,
};
use sha2::{Digest, Sha256};

const NATIVE_TEXT_PDF: &[u8] = include_bytes!("../../../testdata/native-text.pdf");

struct Harness {
    _dir: tempfile::TempDir,
    paths: Paths,
    daemon: Daemon,
    staged: u32,
}

impl Harness {
    fn new() -> Self {
        let dir = tempfile::tempdir().unwrap();
        let paths = Paths::in_dir(dir.path().join("dochound"));
        let daemon = Daemon::open(&paths).unwrap();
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
        let staging = self.stage(bytes);
        let reply = self.upload_staged(&sha256(bytes), &staging);
        (reply, staging)
    }

    fn upload_staged(&self, hash: &str, staging: &str) -> Reply {
        self.daemon.handle(Request::UploadBlob(UploadBlob {
            hash: hash.to_string(),
            mime: "application/pdf".into(),
            staging: staging.to_string(),
        }))
    }

    fn search(&self, query: &str) -> Vec<SearchResult> {
        match self.daemon.handle(Request::TextSearch(TextSearch {
            query: query.into(),
            offset: 0,
            limit: 20,
        })) {
            Reply::SearchResults { results, .. } => results,
            other => panic!("expected search results, got {other:?}"),
        }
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
    assert_eq!(reply, Reply::BlobUploaded { job: JobState::Indexed, error: None });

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
    assert_eq!(reply, Reply::BlobUploaded { job: JobState::Indexed, error: None });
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
fn a_file_with_no_extractor_fails_its_job_with_an_error() {
    let mut h = Harness::new();
    let bytes = b"just some plain text, not a PDF";
    h.record(sighting(&sha256(bytes), "notes.txt"));
    match h.upload(bytes).0 {
        Reply::BlobUploaded { job: JobState::Failed, error: Some(e) } => {
            assert!(e.contains("no extractor"), "{e}")
        }
        other => panic!("expected a failed Job, got {other:?}"),
    }
}
