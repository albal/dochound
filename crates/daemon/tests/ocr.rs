//! Seam 1, OCR: scanned PDFs and images through the daemon's request
//! protocol, with the real `ocrmypdf`, `tesseract` and poppler tools.
//! Sample files come from `scripts/make-testdata.py`.

use std::fs;
use std::path::Path;
use std::time::{Duration, Instant};

use dochound_daemon::extract::Pipeline;
use dochound_daemon::Daemon;
use dochound_protocol::paths::Paths;
use dochound_protocol::{
    Account, CheckBlob, ErrorCode, JobState, RecordSighting, Reply, Request, SearchResult, Settings,
    SettingsUpdate, TextSearch, UploadBlob,
};
use sha2::{Digest, Sha256};

const SCANNED_PDF: &[u8] = include_bytes!("../../../testdata/scanned.pdf");
const SCREENSHOT_PNG: &[u8] = include_bytes!("../../../testdata/screenshot.png");
const SCREENSHOT_JPEG: &[u8] = include_bytes!("../../../testdata/screenshot.jpg");
const NATIVE_TEXT_PDF: &[u8] = include_bytes!("../../../testdata/native-text.pdf");
const BROKEN_PDF: &[u8] = include_bytes!("../../../testdata/broken.pdf");
const PASSWORD_PDF: &[u8] = include_bytes!("../../../testdata/password.pdf");
const OVERSIZED_SCAN: &[u8] = include_bytes!("../../../testdata/oversized-scan.pdf");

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

    /// A daemon that finds only the tools in `tools`, a directory.
    fn with_tools(tools: &Path) -> Self {
        let dir = tempfile::tempdir().unwrap();
        let paths = Paths::in_dir(dir.path().join("dochound"));
        let pipeline = Pipeline::with_path(tools.as_os_str());
        let daemon = Daemon::with_extractor(&paths, Box::new(pipeline)).unwrap();
        Harness { _dir: dir, paths, daemon, staged: 0 }
    }

    /// Records a Sighting for `bytes` and uploads them, as the add-on would,
    /// then waits for the Job and returns Check Blob's answer.
    fn index(&mut self, bytes: &[u8], filename: &str, mime: &str) -> Reply {
        let hash = sha256(bytes);
        self.daemon.handle(Request::RecordSighting(sighting(&hash, filename)));
        self.upload(bytes, mime, false)
    }

    /// Uploads `bytes`, waits for the Job and returns Check Blob's answer.
    fn upload(&mut self, bytes: &[u8], mime: &str, force_ocr: bool) -> Reply {
        self.staged += 1;
        let staging = format!("upload-{}", self.staged);
        fs::create_dir_all(&self.paths.staging_dir).unwrap();
        fs::write(self.paths.staging_dir.join(&staging), bytes).unwrap();
        let hash = sha256(bytes);
        let reply = self.daemon.handle(Request::UploadBlob(UploadBlob {
            hash: hash.clone(),
            mime: mime.into(),
            staging,
            force_ocr,
            embed_only: false,
        }));
        assert_eq!(reply, Reply::BlobUploaded { job: JobState::Queued, error: None });
        let deadline = Instant::now() + Duration::from_secs(120);
        loop {
            match self.daemon.handle(Request::CheckBlob(CheckBlob { hash: hash.clone() })) {
                Reply::BlobChecked { job: Some(JobState::Queued | JobState::Extracting), .. } => {}
                other => return other,
            }
            assert!(Instant::now() < deadline, "the Job did not finish");
            std::thread::sleep(Duration::from_millis(20));
        }
    }

    fn update(&self, update: SettingsUpdate) -> Reply {
        self.daemon.handle(Request::UpdateSettings(update))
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

fn sha256(bytes: &[u8]) -> String {
    hex::encode(Sha256::digest(bytes))
}

fn sighting(hash: &str, filename: &str) -> RecordSighting {
    RecordSighting {
        account: Account { key: "al@example.com/imap".into(), id_hint: None },
        message_id: format!("{filename}@example.com"),
        synthetic: false,
        part_name: "1.2".into(),
        hash: Some(hash.into()),
        skip_reason: None,
        filename: filename.into(),
        subject: "Scans".into(),
        author: "Al <al@example.com>".into(),
        date: 1_745_000_000_000,
        folder: "INBOX".into(),
    }
}

const INDEXED: Reply = Reply::BlobChecked { known: true, job: Some(JobState::Indexed), error: None };

#[test]
fn a_scanned_pdf_is_ocrd_and_its_text_is_found() {
    let mut h = Harness::new();
    assert_eq!(h.index(SCANNED_PDF, "invoice.pdf", "application/pdf"), INDEXED);

    let results = h.search("boiler");
    assert_eq!(results.len(), 1);
    assert_eq!(results[0].method.as_deref(), Some("ocrmypdf"));
}

#[test]
fn text_in_a_png_screenshot_is_found() {
    let mut h = Harness::new();
    assert_eq!(h.index(SCREENSHOT_PNG, "booking.png", "image/png"), INDEXED);

    let results = h.search("kingfisher");
    assert_eq!(results.len(), 1);
    assert_eq!(results[0].method.as_deref(), Some("tesseract"));
}

#[test]
fn text_in_a_jpeg_photo_is_found_whatever_mime_type_was_reported() {
    let mut h = Harness::new();
    assert_eq!(h.index(SCREENSHOT_JPEG, "IMG_2041.jpg", "application/octet-stream"), INDEXED);
    assert_eq!(h.search("booking confirmed").len(), 1);
}

#[test]
fn a_pdf_that_already_has_enough_text_is_not_ocrd() {
    let mut h = Harness::new();
    assert_eq!(h.index(NATIVE_TEXT_PDF, "pcn.pdf", "application/pdf"), INDEXED);
    assert_eq!(h.search("parking")[0].method.as_deref(), Some("pdftotext"));
}

fn failed(reply: Reply) -> String {
    match reply {
        Reply::BlobChecked { known: true, job: Some(JobState::Failed), error: Some(e) } => e,
        other => panic!("expected a failed Job, got {other:?}"),
    }
}

/// The newest failed Job's error and whether it failed permanently, and
/// how many Jobs failed and failed permanently, from Status.
fn last_failure(h: &Harness) -> (String, bool, u32, u32) {
    match h.daemon.handle(Request::Status) {
        Reply::Status { jobs, recent_errors, .. } => {
            let newest = &recent_errors[0];
            (newest.error.clone(), newest.permanent, jobs.failed, jobs.failed_permanently)
        }
        other => panic!("expected status, got {other:?}"),
    }
}

#[test]
fn a_broken_pdf_fails_its_job_permanently() {
    let mut h = Harness::new();
    let error = failed(h.index(BROKEN_PDF, "scan.pdf", "application/pdf"));
    assert!(error.contains("damaged or not a PDF"), "{error}");
    assert!(h.search("scan").is_empty(), "a failed Blob has no text to find");
    let (_, permanent, failed, failed_permanently) = last_failure(&h);
    assert!(permanent, "the same bytes will never open");
    assert_eq!((failed, failed_permanently), (1, 1));
}

#[test]
fn a_password_protected_pdf_fails_permanently_saying_so() {
    let mut h = Harness::new();
    assert_eq!(failed(h.index(PASSWORD_PDF, "statement.pdf", "application/pdf")), "the PDF is password-protected");
    assert!(last_failure(&h).1);
}

#[test]
fn an_image_that_cannot_be_decoded_fails_permanently() {
    let mut h = Harness::new();
    let truncated = &SCREENSHOT_JPEG[..SCREENSHOT_JPEG.len() / 3];
    let error = failed(h.index(truncated, "photo.jpg", "image/jpeg"));
    assert!(error.starts_with("tesseract failed") && error.contains("the image is damaged"), "{error}");
    assert!(last_failure(&h).1);
}

/// What a Java program that serialised a PDF's bytes as a `byte[]` sends:
/// 27 bytes of serialisation header before the PDF.
fn java_wrapped(pdf: &[u8]) -> Vec<u8> {
    let mut bytes = b"\xac\xed\x00\x05ur\x00\x02[B\xac\xf3\x17\xf8\x06\x08T\xe0\x02\x00\x00xp".to_vec();
    bytes.extend_from_slice(&(pdf.len() as u32).to_be_bytes());
    bytes.extend_from_slice(pdf);
    bytes
}

#[test]
fn a_pdf_whose_header_comes_after_some_junk_is_read() {
    let mut h = Harness::new();
    assert_eq!(h.index(&java_wrapped(NATIVE_TEXT_PDF), "Mandate.pdf", "application/pdf"), INDEXED);
    assert_eq!(h.search("parking")[0].method.as_deref(), Some("pdftotext"));

    assert_eq!(h.index(&java_wrapped(SCANNED_PDF), "scan.pdf", "application/pdf"), INDEXED);
    let results = h.search("boiler");
    assert_eq!(results.len(), 1);
    assert_eq!(results[0].method.as_deref(), Some("ocrmypdf"), "ocrmypdf reads the copy from the header on");
}

#[test]
fn a_pdf_header_further_in_than_1024_bytes_is_not_looked_for() {
    let mut h = Harness::new();
    let mut bytes = vec![b' '; 1024];
    bytes.extend_from_slice(NATIVE_TEXT_PDF);
    let error = failed(h.index(&bytes, "late.pdf", "application/pdf"));
    assert!(error.starts_with("not a PDF or image"), "{error}");
}

/// A directory of links to the real OCR tools, leaving out `missing`.
fn tools_without(missing: &str) -> tempfile::TempDir {
    let dir = tempfile::tempdir().unwrap();
    let path = std::env::var_os("PATH").unwrap();
    for tool in ["pdfinfo", "pdftotext", "ocrmypdf", "tesseract", "gs"] {
        if tool == missing {
            continue;
        }
        let real = std::env::split_paths(&path)
            .map(|d| d.join(tool))
            .find(|p| p.is_file())
            .unwrap_or_else(|| panic!("{tool} must be installed to run these tests"));
        std::os::unix::fs::symlink(real, dir.path().join(tool)).unwrap();
    }
    dir
}

#[test]
fn a_missing_ocr_tool_fails_the_job_with_an_error_naming_it() {
    for (tool, sample, mime) in [
        ("ocrmypdf", SCANNED_PDF, "application/pdf"),
        ("tesseract", SCANNED_PDF, "application/pdf"),
        ("gs", SCANNED_PDF, "application/pdf"),
        ("tesseract", SCREENSHOT_PNG, "image/png"),
    ] {
        let tools = tools_without(tool);
        let mut h = Harness::with_tools(tools.path());
        let error = failed(h.index(sample, "scan", mime));
        assert!(error.contains(&format!("{tool} is not installed")), "{tool}: {error}");
        assert!(!last_failure(&h).1, "{tool}: installing it fixes the Job, so it can be retried");
    }
}

#[test]
fn a_pdf_with_enough_text_needs_no_ocr_tools() {
    let tools = tools_without("ocrmypdf");
    let mut h = Harness::with_tools(tools.path());
    assert_eq!(h.index(NATIVE_TEXT_PDF, "pcn.pdf", "application/pdf"), INDEXED);
}

#[test]
fn settings_start_at_defaults_and_updates_last_across_restarts() {
    let h = Harness::new();
    let defaults = match h.daemon.handle(Request::GetSettings) {
        Reply::Settings(s) => *s,
        other => panic!("expected settings, got {other:?}"),
    };
    assert_eq!(defaults.ocr_languages, vec!["eng"]);

    let updated = h.update(SettingsUpdate {
        ocr_languages: Some(vec!["eng".into(), "deu".into()]),
        ocr_page_cap: Some(50),
        ..SettingsUpdate::default()
    });
    let expected = Settings {
        ocr_languages: vec!["eng".into(), "deu".into()],
        ocr_page_cap: 50,
        ..defaults
    };
    assert_eq!(updated, Reply::Settings(Box::new(expected.clone())));

    let restarted = Daemon::open(&h.paths).unwrap();
    assert_eq!(restarted.handle(Request::GetSettings), Reply::Settings(Box::new(expected)));
}

#[test]
fn invalid_settings_are_rejected() {
    let h = Harness::new();
    for update in [
        SettingsUpdate { ocr_languages: Some(vec![]), ..SettingsUpdate::default() },
        SettingsUpdate { ocr_languages: Some(vec!["eng+deu".into()]), ..SettingsUpdate::default() },
        SettingsUpdate { ocr_languages: Some(vec!["-l".into()]), ..SettingsUpdate::default() },
        SettingsUpdate { job_timeout_secs: Some(0), ..SettingsUpdate::default() },
        SettingsUpdate { ocr_page_cap: Some(0), ..SettingsUpdate::default() },
    ] {
        match h.update(update.clone()) {
            Reply::Error { code: ErrorCode::BadRequest, .. } => {}
            other => panic!("{update:?} should be rejected, got {other:?}"),
        }
    }
}

#[test]
fn ocr_uses_the_configured_languages() {
    let mut h = Harness::new();
    h.update(SettingsUpdate { ocr_languages: Some(vec!["eng".into()]), ..Default::default() });
    h.index(SCREENSHOT_PNG, "booking.png", "image/png");
    assert_eq!(h.search("kingfisher")[0].language.as_deref(), Some("eng"));

    // A language with no traineddata installed makes the OCR tools fail.
    h.update(SettingsUpdate { ocr_languages: Some(vec!["qqq".into()]), ..Default::default() });
    let error = failed(h.index(SCANNED_PDF, "invoice.pdf", "application/pdf"));
    assert!(error.contains("qqq"), "{error}");
    let error = failed(h.index(SCREENSHOT_JPEG, "photo.jpg", "image/jpeg"));
    assert!(error.contains("qqq"), "{error}");
}

#[test]
fn the_text_density_threshold_decides_whether_a_pdf_is_ocrd() {
    let mut h = Harness::new();
    h.update(SettingsUpdate { text_density_threshold: Some(10_000), ..Default::default() });
    assert_eq!(h.index(NATIVE_TEXT_PDF, "pcn.pdf", "application/pdf"), INDEXED);
    let results = h.search("parking");
    assert_eq!(results[0].method.as_deref(), Some("ocrmypdf"));
    assert_eq!(results[0].language.as_deref(), Some("eng"));
}

#[test]
fn a_scan_over_the_page_cap_fails_without_running_ocr() {
    let mut h = Harness::new();
    h.update(SettingsUpdate { ocr_page_cap: Some(10), ..Default::default() });
    let started = Instant::now();
    let error = failed(h.index(OVERSIZED_SCAN, "statement.pdf", "application/pdf"));
    assert!(error.contains("40 pages") && error.contains("page cap of 10"), "{error}");
    assert!(started.elapsed() < Duration::from_secs(5));
}

#[test]
fn a_scan_that_outlasts_the_job_timeout_is_stopped_and_other_work_continues() {
    let mut h = Harness::new();
    h.update(SettingsUpdate { job_timeout_secs: Some(2), ..Default::default() });
    let started = Instant::now();
    let error = failed(h.index(OVERSIZED_SCAN, "statement.pdf", "application/pdf"));
    assert!(error.contains("timed out after 2 s"), "{error}");
    assert!(started.elapsed() < Duration::from_secs(8), "took {:?}", started.elapsed());

    assert_eq!(h.index(SCREENSHOT_PNG, "booking.png", "image/png"), INDEXED);
    assert_eq!(h.search("kingfisher").len(), 1);
    let leftovers = fs::read_dir(&h.paths.staging_dir).unwrap().count();
    assert_eq!(leftovers, 0, "no staged or temporary files outlive a Job");
}

#[test]
fn re_extracting_a_pdf_with_forced_ocr_replaces_its_text_layer_with_ocr() {
    let mut h = Harness::new();
    assert_eq!(h.index(NATIVE_TEXT_PDF, "pcn.pdf", "application/pdf"), INDEXED);
    assert_eq!(h.search("parking")[0].method.as_deref(), Some("pdftotext"));

    assert_eq!(h.upload(NATIVE_TEXT_PDF, "application/pdf", true), INDEXED);
    let results = h.search("parking");
    assert_eq!(results.len(), 1, "the text is replaced, not added to");
    assert_eq!(results[0].method.as_deref(), Some("ocrmypdf"));
    assert_eq!(results[0].language.as_deref(), Some("eng"));
}
