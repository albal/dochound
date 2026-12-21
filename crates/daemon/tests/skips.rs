//! Seam 1, Skipped Sightings: Attachments the add-on deliberately did not
//! send (encrypted, too large, excluded file type), and the settings that
//! decide them, through the request protocol.

use std::fs;
use std::path::Path;
use std::time::{Duration, Instant};

use dochound_daemon::extract::{ExtractError, ExtractOptions, Extraction, Extractor};
use dochound_daemon::Daemon;
use dochound_protocol::paths::Paths;
use dochound_protocol::{
    Account, AccountSettings, AccountSettingsUpdate, CheckBlob, ErrorCode, JobCounts, JobState,
    ListSightings, RecordSighting, RemoveLocation, Reply, Request, SearchResult, Settings,
    SettingsUpdate, SkipReason, SkippedCounts, TextSearch, UploadBlob,
};
use sha2::{Digest, Sha256};

/// "Extracts" a file's own bytes as its text, at once.
struct Echo;

impl Extractor for Echo {
    fn extract(&self, file: &Path, _mime: &str, _opts: &ExtractOptions) -> Result<Extraction, ExtractError> {
        let text = fs::read_to_string(file).map_err(|e| e.to_string())?;
        Ok(Extraction { text, method: "fake".into(), language: None })
    }
}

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
        let daemon = Daemon::with_extractor(&paths, Box::new(Echo)).unwrap();
        Harness { _dir: dir, paths, daemon, staged: 0 }
    }

    fn restart(&mut self) {
        self.daemon = Daemon::with_extractor(&self.paths, Box::new(Echo)).unwrap();
    }

    fn request(&self, request: Request) -> Reply {
        self.daemon.handle(request)
    }

    fn record(&self, s: RecordSighting) -> Reply {
        self.request(Request::RecordSighting(s))
    }

    /// Records a Sighting for `text` and uploads it, then waits for its Job.
    fn index(&mut self, s: RecordSighting, text: &str) {
        assert!(matches!(self.record(s), Reply::SightingRecorded { .. }));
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
        }));
        let deadline = Instant::now() + Duration::from_secs(5);
        while self.jobs().queued + self.jobs().extracting > 0 {
            assert!(Instant::now() < deadline, "the Job did not finish");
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

    fn search(&self, query: &str) -> Vec<SearchResult> {
        match self.request(Request::TextSearch(TextSearch { query: query.into(), ..Default::default() })) {
            Reply::SearchResults { results, .. } => results,
            other => panic!("expected search results, got {other:?}"),
        }
    }

    fn settings(&self) -> Settings {
        match self.request(Request::GetSettings) {
            Reply::Settings(s) => *s,
            other => panic!("expected settings, got {other:?}"),
        }
    }

    fn update(&self, update: SettingsUpdate) -> Reply {
        self.request(Request::UpdateSettings(update))
    }
}

fn sha256(text: &str) -> String {
    hex::encode(Sha256::digest(text.as_bytes()))
}

const WORK: &str = "al@example.com/imap";

fn sighting(message_id: &str, filename: &str) -> RecordSighting {
    RecordSighting {
        account: Account { key: WORK.into(), id_hint: Some("account1".into()) },
        message_id: message_id.into(),
        synthetic: false,
        part_name: "1.2".into(),
        hash: None,
        skip_reason: None,
        filename: filename.into(),
        subject: "Scans".into(),
        author: "Al <al@example.com>".into(),
        date: 1_745_000_000_000,
        folder: "/INBOX".into(),
    }
}

fn skipped(message_id: &str, filename: &str, reason: SkipReason) -> RecordSighting {
    RecordSighting { skip_reason: Some(reason), ..sighting(message_id, filename) }
}

fn hashed(message_id: &str, filename: &str, text: &str) -> RecordSighting {
    RecordSighting { hash: Some(sha256(text)), ..sighting(message_id, filename) }
}

fn counts(encrypted: u32, too_large: u32, excluded_file_type: u32) -> SkippedCounts {
    SkippedCounts { encrypted, too_large, excluded_file_type }
}

#[test]
fn status_counts_skipped_sightings_by_reason() {
    let h = Harness::new();
    assert_eq!(h.skipped(), counts(0, 0, 0));

    h.record(skipped("a@x", "secret.p7m", SkipReason::Encrypted));
    h.record(skipped("b@x", "scan.pdf", SkipReason::TooLarge));
    h.record(skipped("c@x", "huge.tiff", SkipReason::TooLarge));
    h.record(skipped("d@x", "photo.png", SkipReason::ExcludedFileType));

    assert_eq!(h.skipped(), counts(1, 2, 1));
}

#[test]
fn a_skipped_sighting_creates_no_blob_and_no_job() {
    let h = Harness::new();

    let reply = h.record(skipped("a@x", "scan.pdf", SkipReason::TooLarge));

    assert_eq!(reply, Reply::SightingRecorded { created: true });
    assert_eq!(h.jobs(), JobCounts::default());
}

#[test]
fn a_skipped_sighting_seen_in_a_second_folder_is_counted_once() {
    let h = Harness::new();
    h.record(skipped("a@x", "scan.pdf", SkipReason::TooLarge));

    let again = h.record(RecordSighting { folder: "/[Gmail]/All Mail".into(), ..skipped("a@x", "scan.pdf", SkipReason::TooLarge) });

    assert_eq!(again, Reply::SightingRecorded { created: false });
    assert_eq!(h.skipped(), counts(0, 1, 0));
}

#[test]
fn a_skipped_sighting_is_never_a_search_result_even_by_filename() {
    let mut h = Harness::new();
    h.index(hashed("a@x", "invoice.pdf", "invoice for parking"), "invoice for parking");
    h.record(skipped("b@x", "secret-invoice.pdf", SkipReason::Encrypted));

    assert!(h.search("secret").is_empty());
    let results = h.search("invoice");
    assert_eq!(results.len(), 1);
    assert_eq!(results[0].other_sightings, 0, "the Skipped Sighting is not another Sighting of the Blob");
}

#[test]
fn a_skipped_sighting_with_a_hash_is_refused() {
    let h = Harness::new();

    let reply = h.record(RecordSighting { hash: Some(sha256("x")), ..skipped("a@x", "a.pdf", SkipReason::TooLarge) });

    assert!(matches!(reply, Reply::Error { code: ErrorCode::BadRequest, .. }), "{reply:?}");
    assert_eq!(h.skipped(), counts(0, 0, 0));
}

#[test]
fn a_sighting_with_neither_a_hash_nor_a_skip_reason_is_refused() {
    let h = Harness::new();

    let reply = h.record(sighting("a@x", "a.pdf"));

    assert!(matches!(reply, Reply::Error { code: ErrorCode::BadRequest, .. }), "{reply:?}");
}

#[test]
fn a_skipped_sighting_indexed_later_stops_being_skipped() {
    let mut h = Harness::new();
    h.record(skipped("a@x", "pcn.pdf", SkipReason::Encrypted));

    // The Account opted in to encrypted mail and the message was re-indexed.
    h.index(hashed("a@x", "pcn.pdf", "penalty charge notice"), "penalty charge notice");

    assert_eq!(h.skipped(), counts(0, 0, 0));
    assert_eq!(h.search("penalty").len(), 1);
}

#[test]
fn a_sighting_skipped_on_re_index_leaves_search() {
    let mut h = Harness::new();
    h.index(hashed("a@x", "scan.pdf", "big scan"), "big scan");

    // The size limit was lowered and the message re-indexed.
    h.record(skipped("a@x", "scan.pdf", SkipReason::TooLarge));

    assert_eq!(h.skipped(), counts(0, 1, 0));
    assert!(h.search("scan").is_empty());
    match h.request(Request::ListSightings(ListSightings { hash: sha256("big scan"), filters: Default::default(), offset: 0, limit: 20 })) {
        Reply::Sightings { sightings, .. } => assert!(sightings.is_empty()),
        other => panic!("expected sightings, got {other:?}"),
    }
}

#[test]
fn removing_the_last_location_of_a_skipped_sighting_removes_it_from_the_counts() {
    let h = Harness::new();
    h.record(skipped("a@x", "scan.pdf", SkipReason::TooLarge));

    let reply = h.request(Request::RemoveLocation(RemoveLocation {
        account: Account { key: WORK.into(), id_hint: None },
        message_id: "a@x".into(),
        folder: "/INBOX".into(),
    }));

    assert_eq!(reply, Reply::LocationRemoved { locations: 1, sightings: 1, blobs: 0 });
    assert_eq!(h.skipped(), counts(0, 0, 0));
}

#[test]
fn skipped_sightings_do_not_appear_in_recent_errors() {
    let mut h = Harness::new();
    h.record(skipped("a@x", "scan.pdf", SkipReason::TooLarge));
    h.index(hashed("b@x", "ok.pdf", "fine"), "fine");

    match h.request(Request::Status) {
        Reply::Status { recent_errors, jobs, .. } => {
            assert!(recent_errors.is_empty());
            assert_eq!(jobs.indexed, 1);
        }
        other => panic!("expected status, got {other:?}"),
    }
    assert_eq!(
        h.request(Request::CheckBlob(CheckBlob { hash: sha256("fine") })),
        Reply::BlobChecked { known: true, job: Some(JobState::Indexed), error: None }
    );
}

// Settings.

#[test]
fn skip_settings_have_defaults() {
    let h = Harness::new();

    let s = h.settings();

    assert_eq!(s.max_attachment_size, 50 * 1024 * 1024);
    assert!(s.file_types_allowed.is_empty(), "empty means every type DocHound can extract");
    assert!(s.file_types_denied.is_empty());
    assert!(s.accounts.is_empty(), "no Account is opted in to encrypted mail");
}

#[test]
fn size_limit_and_file_type_lists_can_be_changed_and_survive_a_restart() {
    let mut h = Harness::new();

    h.update(SettingsUpdate {
        max_attachment_size: Some(1_000_000),
        file_types_allowed: Some(vec!["pdf".into(), "PNG".into()]),
        file_types_denied: Some(vec!["tiff".into()]),
        ..Default::default()
    });
    h.restart();

    let s = h.settings();
    assert_eq!(s.max_attachment_size, 1_000_000);
    assert_eq!(s.file_types_allowed, vec!["pdf", "png"], "extensions are stored lowercase");
    assert_eq!(s.file_types_denied, vec!["tiff"]);
}

#[test]
fn file_types_must_be_plain_extensions() {
    let h = Harness::new();
    for bad in [".pdf", "*.png", "", "a/b"] {
        let reply = h.update(SettingsUpdate { file_types_denied: Some(vec![bad.into()]), ..Default::default() });
        assert!(matches!(reply, Reply::Error { code: ErrorCode::BadRequest, .. }), "{bad:?}: {reply:?}");
    }
    assert!(h.settings().file_types_denied.is_empty());
}

#[test]
fn the_size_limit_must_be_at_least_one_byte() {
    let h = Harness::new();
    let reply = h.update(SettingsUpdate { max_attachment_size: Some(0), ..Default::default() });
    assert!(matches!(reply, Reply::Error { code: ErrorCode::BadRequest, .. }), "{reply:?}");
}

#[test]
fn an_account_opts_in_to_encrypted_mail_by_its_key_and_others_are_untouched() {
    let mut h = Harness::new();
    let opt = |key: &str, on: bool| SettingsUpdate {
        accounts: Some([(key.to_string(), AccountSettingsUpdate { encrypted_mail: Some(on), ..Default::default() })].into()),
        ..Default::default()
    };

    h.update(opt(WORK, true));
    h.update(opt("me@home.example/pop3", true));
    h.update(opt("me@home.example/pop3", false));
    h.restart();

    let accounts = h.settings().accounts;
    assert_eq!(accounts.get(WORK), Some(&AccountSettings { encrypted_mail: true, new_mail: false }));
    assert!(!accounts.get("me@home.example/pop3").is_some_and(|a| a.encrypted_mail));
}

#[test]
fn an_update_that_leaves_out_accounts_keeps_their_opt_ins() {
    let h = Harness::new();
    h.update(SettingsUpdate {
        accounts: Some([(WORK.to_string(), AccountSettingsUpdate { encrypted_mail: Some(true), ..Default::default() })].into()),
        ..Default::default()
    });

    h.update(SettingsUpdate { concurrency: Some(3), ..Default::default() });

    assert!(h.settings().accounts[WORK].encrypted_mail);
}

#[test]
fn an_empty_account_key_is_refused() {
    let h = Harness::new();
    let reply = h.update(SettingsUpdate {
        accounts: Some([(String::new(), AccountSettingsUpdate { encrypted_mail: Some(true), ..Default::default() })].into()),
        ..Default::default()
    });
    assert!(matches!(reply, Reply::Error { code: ErrorCode::BadRequest, .. }), "{reply:?}");
}

#[test]
fn indexing_new_mail_is_off_for_every_account_until_it_opts_in() {
    let mut h = Harness::new();
    // An Account with another opt-in on still has new mail off.
    h.update(SettingsUpdate {
        accounts: Some([(WORK.to_string(), AccountSettingsUpdate { encrypted_mail: Some(true), ..Default::default() })].into()),
        ..Default::default()
    });
    assert!(!h.settings().accounts[WORK].new_mail);

    h.update(SettingsUpdate {
        accounts: Some([(WORK.to_string(), AccountSettingsUpdate { new_mail: Some(true), ..Default::default() })].into()),
        ..Default::default()
    });
    h.restart();

    let accounts = h.settings().accounts;
    // The new mail opt-in is merged in, and the encrypted mail one kept.
    assert_eq!(accounts.get(WORK), Some(&AccountSettings { encrypted_mail: true, new_mail: true }));
    assert!(!accounts.get("me@home.example/pop3").is_some_and(|a| a.new_mail));
}

#[test]
fn an_account_opts_out_of_new_mail_without_losing_its_other_opt_ins() {
    let h = Harness::new();
    let opt = |change: AccountSettingsUpdate| SettingsUpdate {
        accounts: Some([(WORK.to_string(), change)].into()),
        ..Default::default()
    };
    h.update(opt(AccountSettingsUpdate { encrypted_mail: Some(true), new_mail: Some(true) }));

    h.update(opt(AccountSettingsUpdate { new_mail: Some(false), ..Default::default() }));

    assert_eq!(h.settings().accounts[WORK], AccountSettings { encrypted_mail: true, new_mail: false });
}

#[test]
fn settings_stored_before_the_new_mail_opt_in_existed_still_load() {
    let settings: Settings =
        serde_json::from_str(r#"{"accounts": {"al@example.com/imap": {"encrypted_mail": true}}}"#).unwrap();
    assert_eq!(settings.accounts[WORK], AccountSettings { encrypted_mail: true, new_mail: false });
}
