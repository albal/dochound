//! Seam 1, clean-up: Remove Location and its cascade from Sighting to Blob,
//! moves, and Reconcile folder, through the request protocol.

use std::fs;
use std::path::Path;
use std::sync::{Arc, Condvar, Mutex};
use std::time::{Duration, Instant};

use dochound_daemon::extract::{ExtractError, ExtractOptions, Extraction, Extractor};
use dochound_daemon::Daemon;
use dochound_protocol::paths::Paths;
use dochound_protocol::{
    Account, CheckBlob, JobCounts, MoveLocation, ReconcileMessage, RecordSighting, RemoveLocation, Reply, Request,
    ReconcileFolder, SearchResult, SettingsUpdate, SkipReason, SkippedCounts, SkippedSighting,
    TextSearch, UploadBlob,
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
    fn extract(&self, file: &Path, _mime: &str, _opts: &ExtractOptions) -> Result<Extraction, ExtractError> {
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
            embed_only: false,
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

// Reconcile folder.

impl Harness {
    fn reconcile(&self, folder: &str, message_ids: &[&str]) -> Reply {
        self.request(Request::ReconcileFolder(ReconcileFolder {
            account: account(),
            folder: folder.into(),
            message_ids: message_ids.iter().map(|m| m.to_string()).collect(),
            more: false,
            session: None,
        }))
    }
}

fn reconciled(reply: Reply) -> (u32, u32, u32, Vec<SkippedSighting>) {
    match reply {
        Reply::FolderReconciled { locations, sightings, blobs, skipped, has_more_skipped, listed_empty } => {
            assert!(!has_more_skipped);
            assert!(!listed_empty);
            (locations, sightings, blobs, skipped)
        }
        other => panic!("expected folder_reconciled, got {other:?}"),
    }
}

#[test]
fn reconciling_a_folder_removes_the_messages_no_longer_in_it() {
    let mut h = Harness::new();
    h.index(hashed("kept@x", "kept.pdf", "kept invoice"), "kept invoice");
    h.index(hashed("gone@x", "gone.pdf", "gone invoice"), "gone invoice");

    let (locations, sightings, blobs, _) = reconciled(h.reconcile("/INBOX", &["kept@x", "new@x"]));

    assert_eq!((locations, sightings, blobs), (1, 1, 1));
    let results = h.search("invoice");
    assert_eq!(results.len(), 1);
    assert_eq!(results[0].sighting.message_id, "kept@x");
    assert_eq!(h.check("gone invoice"), UNKNOWN);
}

#[test]
fn reconciling_one_folder_leaves_other_folders_and_accounts_alone() {
    let mut h = Harness::new();
    // The same Gmail message under two labels, and the same bytes in another Account.
    h.index(hashed("pcn@x", "pcn.pdf", "penalty notice"), "penalty notice");
    h.record(RecordSighting { folder: "/Receipts".into(), ..hashed("pcn@x", "pcn.pdf", "penalty notice") });
    h.record(RecordSighting {
        account: Account { key: "me@home.example/pop3".into(), id_hint: None },
        ..hashed("pcn@x", "pcn.pdf", "penalty notice")
    });

    let (locations, sightings, blobs, _) = reconciled(h.reconcile("/INBOX", &["other@x"]));

    assert_eq!((locations, sightings, blobs), (1, 0, 0));
    match h.request(Request::ListSightings(dochound_protocol::ListSightings {
        hash: sha256("penalty notice"),
        filters: Default::default(),
        offset: 0,
        limit: 20,
    })) {
        Reply::Sightings { sightings, .. } => {
            let mut seen: Vec<(String, Vec<String>)> =
                sightings.into_iter().map(|s| (s.account.key, s.folders)).collect();
            seen.sort();
            assert_eq!(
                seen,
                vec![
                    (WORK.to_string(), vec!["/Receipts".to_string()]),
                    ("me@home.example/pop3".to_string(), vec!["/INBOX".to_string()]),
                ]
            );
        }
        other => panic!("expected sightings, got {other:?}"),
    }
}

#[test]
fn reconcile_lists_the_skipped_sightings_still_in_the_folder_for_checking_again() {
    let mut h = Harness::new();
    h.index(hashed("ok@x", "ok.pdf", "fine"), "fine");
    h.record(skipped("big@x", "1.2", SkipReason::TooLarge));
    h.record(RecordSighting { filename: "smime.p7m".into(), ..skipped("sealed@x", "1", SkipReason::Encrypted) });
    h.record(skipped("gone@x", "1.2", SkipReason::ExcludedFileType));
    h.record(RecordSighting { folder: "/Elsewhere".into(), ..skipped("other@x", "1.2", SkipReason::TooLarge) });

    let (_, sightings, _, skipped) = reconciled(h.reconcile("/INBOX", &["ok@x", "big@x", "sealed@x"]));

    assert_eq!(sightings, 1, "the Skipped Sighting of the gone message went");
    assert_eq!(
        skipped,
        vec![
            SkippedSighting {
                message_id: "big@x".into(),
                synthetic: false,
                part_name: "1.2".into(),
                filename: "scan.pdf".into(),
                skip_reason: SkipReason::TooLarge,
            },
            SkippedSighting {
                message_id: "sealed@x".into(),
                synthetic: false,
                part_name: "1".into(),
                filename: "smime.p7m".into(),
                skip_reason: SkipReason::Encrypted,
            },
        ]
    );
    assert_eq!(h.skipped(), SkippedCounts { encrypted: 1, too_large: 2, excluded_file_type: 0 });
}

#[test]
fn a_folder_listed_as_empty_is_not_reconciled_while_the_index_has_locations_in_it() {
    let mut h = Harness::new();
    h.index(hashed("a@x", "a.pdf", "invoice one"), "invoice one");
    h.record(skipped("big@x", "1.2", SkipReason::TooLarge));

    // An IMAP folder Thunderbird has not synced yet lists no messages.
    match h.reconcile("/INBOX", &[]) {
        Reply::FolderReconciled { locations, sightings, blobs, listed_empty, .. } => {
            assert!(listed_empty, "the reply says the folder was left alone");
            assert_eq!((locations, sightings, blobs), (0, 0, 0));
        }
        other => panic!("expected folder_reconciled, got {other:?}"),
    }
    assert_eq!(h.search("invoice").len(), 1);
    assert_eq!(h.skipped().too_large, 1);

    // A folder the Index has nothing in is reconciled as usual.
    let (locations, ..) = reconciled(h.reconcile("/Empty", &[]));
    assert_eq!(locations, 0);
}

#[test]
fn a_big_folder_can_be_reconciled_in_batches() {
    let mut h = Harness::new();
    for m in ["a@x", "b@x", "c@x"] {
        h.index(hashed(m, &format!("{m}.pdf"), &format!("invoice {m}")), &format!("invoice {m}"));
    }
    let batch = |ids: &[&str], more: bool, session: Option<u64>| {
        h.request(Request::ReconcileFolder(ReconcileFolder {
            account: account(),
            folder: "/INBOX".into(),
            message_ids: ids.iter().map(|m| m.to_string()).collect(),
            more,
            session,
        }))
    };

    let Reply::ReconcileContinues { session } = batch(&["a@x"], true, None) else { panic!("expected a session") };
    assert_eq!(h.search("invoice").len(), 3, "nothing is removed before the last batch");
    assert_eq!(batch(&["c@x"], true, Some(session)), Reply::ReconcileContinues { session });
    let (locations, ..) = reconciled(batch(&[], false, Some(session)));

    assert_eq!(locations, 1);
    let mut left: Vec<String> = h.search("invoice").into_iter().map(|r| r.sighting.message_id).collect();
    left.sort();
    assert_eq!(left, vec!["a@x", "c@x"]);
    assert!(
        matches!(batch(&[], false, Some(session)), Reply::Error { .. }),
        "a finished session cannot be used again"
    );
}

#[test]
fn a_batch_for_an_unknown_session_or_another_folder_is_refused_and_removes_nothing() {
    let mut h = Harness::new();
    h.index(hashed("a@x", "a.pdf", "invoice"), "invoice");
    let Reply::ReconcileContinues { session } = h.request(Request::ReconcileFolder(ReconcileFolder {
        account: account(),
        folder: "/Archive".into(),
        message_ids: vec![],
        more: true,
        session: None,
    })) else {
        panic!("expected a session")
    };

    for (folder, session) in [("/INBOX", session), ("/INBOX", 9999)] {
        let reply = h.request(Request::ReconcileFolder(ReconcileFolder {
            account: account(),
            folder: folder.into(),
            message_ids: vec![],
            more: false,
            session: Some(session),
        }));
        assert!(matches!(reply, Reply::Error { code: dochound_protocol::ErrorCode::BadRequest, .. }), "{reply:?}");
    }
    assert_eq!(h.search("invoice").len(), 1);
}

// Moves.

impl Harness {
    fn move_to(&self, message_id: &str, from: &str, to: &str, to_account: Option<Account>) -> Reply {
        self.request(Request::MoveLocation(MoveLocation {
            account: account(),
            message_id: message_id.into(),
            folder: from.into(),
            to_folder: to.into(),
            to_account,
        }))
    }

    fn sightings_of(&self, text: &str) -> Vec<(String, String, Vec<String>)> {
        match self.request(Request::ListSightings(dochound_protocol::ListSightings {
            hash: sha256(text),
            filters: Default::default(),
            offset: 0,
            limit: 20,
        })) {
            Reply::Sightings { sightings, .. } => {
                let mut all: Vec<_> =
                    sightings.into_iter().map(|s| (s.account.key, s.part_name, s.folders)).collect();
                all.sort();
                all
            }
            other => panic!("expected sightings, got {other:?}"),
        }
    }
}

#[test]
fn moving_a_message_moves_its_location_without_a_duplicate_sighting_or_new_job() {
    let mut h = Harness::new();
    h.index(hashed("pcn@x", "pcn.pdf", "penalty notice"), "penalty notice");
    h.record(RecordSighting { part_name: "1.3".into(), ..skipped("pcn@x", "1.3", SkipReason::TooLarge) });

    assert_eq!(h.move_to("pcn@x", "/INBOX", "/Archive/2025", None), Reply::LocationMoved { sightings: 2 });

    assert_eq!(h.sightings_of("penalty notice"), vec![(WORK.into(), "1.2".into(), vec!["/Archive/2025".into()])]);
    let results = h.search("penalty");
    assert_eq!(results.len(), 1);
    assert_eq!(results[0].other_sightings, 0);
    assert_eq!(h.jobs().indexed, 1);
    assert_eq!(h.skipped().too_large, 1, "the Skipped Sighting moved too and is counted once");
    let (_, _, _, skipped) = reconciled(h.reconcile("/Archive/2025", &["pcn@x"]));
    assert_eq!(skipped.len(), 1);
}

#[test]
fn moving_a_gmail_message_out_of_one_label_keeps_its_other_labels() {
    let mut h = Harness::new();
    h.index(hashed("pcn@x", "pcn.pdf", "penalty notice"), "penalty notice");
    h.record(RecordSighting { folder: "/[Gmail]/All Mail".into(), ..hashed("pcn@x", "pcn.pdf", "penalty notice") });

    h.move_to("pcn@x", "/INBOX", "/Receipts", None);

    assert_eq!(
        h.sightings_of("penalty notice"),
        vec![(WORK.into(), "1.2".into(), vec!["/Receipts".into(), "/[Gmail]/All Mail".into()])]
    );
}

#[test]
fn moving_a_message_to_another_account_moves_its_sightings_there() {
    let mut h = Harness::new();
    h.index(hashed("pcn@x", "pcn.pdf", "penalty notice"), "penalty notice");
    let home = Account { key: "me@home.example/pop3".into(), id_hint: Some("account2".into()) };

    assert_eq!(h.move_to("pcn@x", "/INBOX", "/Local", Some(home)), Reply::LocationMoved { sightings: 1 });

    assert_eq!(
        h.sightings_of("penalty notice"),
        vec![("me@home.example/pop3".into(), "1.2".into(), vec!["/Local".into()])]
    );
    assert_eq!(h.search("penalty")[0].sighting.subject, "Scans", "the Sighting keeps its details");
    assert_eq!(h.jobs().indexed, 1, "the Blob stayed");
}

#[test]
fn moving_a_message_that_was_never_indexed_does_nothing() {
    let h = Harness::new();

    assert_eq!(h.move_to("never@x", "/INBOX", "/Archive", None), Reply::LocationMoved { sightings: 0 });
    assert!(h.sightings_of("anything").is_empty());
}

// Reconcile message: the parts a message has now, after it is indexed again.

impl Harness {
    fn parts_now(&self, message_id: &str, folder: &str, part_names: &[&str]) -> Reply {
        self.request(Request::ReconcileMessage(ReconcileMessage {
            account: account(),
            message_id: message_id.into(),
            folder: folder.into(),
            part_names: part_names.iter().map(|p| p.to_string()).collect(),
        }))
    }
}

fn encrypted_placeholder(message_id: &str) -> RecordSighting {
    RecordSighting { filename: "smime.p7m".into(), ..skipped(message_id, "1", SkipReason::Encrypted) }
}

#[test]
fn after_an_opt_in_the_encrypted_placeholder_gives_way_to_the_decrypted_attachments() {
    let mut h = Harness::new();
    h.record(encrypted_placeholder("sealed@x"));

    // The Account opted in to encrypted mail and the message was indexed again.
    h.index(hashed("sealed@x", "contract.pdf", "signed contract"), "signed contract");
    assert_eq!(h.parts_now("sealed@x", "/INBOX", &["1.2"]), removed(1, 1, 0));

    assert_eq!(h.skipped(), SkippedCounts::default(), "the placeholder no longer counts as skipped");
    assert_eq!(h.search("contract").len(), 1);
}

#[test]
fn after_an_opt_out_the_decrypted_attachments_leave_the_index() {
    let mut h = Harness::new();
    h.index(hashed("sealed@x", "contract.pdf", "signed contract"), "signed contract");

    // The Account opted out again and the message was indexed again.
    h.record(encrypted_placeholder("sealed@x"));
    assert_eq!(h.parts_now("sealed@x", "/INBOX", &["1"]), removed(1, 1, 1));

    assert!(h.search("contract").is_empty());
    assert_eq!(h.check("signed contract"), UNKNOWN, "the decrypted text is gone");
    assert_eq!(h.skipped().encrypted, 1);
}

#[test]
fn reconciling_a_message_in_one_folder_leaves_its_other_labels_alone() {
    let h = Harness::new();
    h.record(encrypted_placeholder("sealed@x"));
    h.record(RecordSighting { folder: "/[Gmail]/All Mail".into(), ..encrypted_placeholder("sealed@x") });

    assert_eq!(h.parts_now("sealed@x", "/INBOX", &[]), removed(1, 0, 0));

    assert_eq!(h.skipped().encrypted, 1, "still under All Mail until that folder is indexed again");
}
