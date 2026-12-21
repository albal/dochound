//! Seam 1, OCR: scanned PDFs and images through the daemon's request
//! protocol, with the real `ocrmypdf`, `tesseract` and poppler tools.
//! Sample files come from `scripts/make-testdata.py`.

use std::fs;

use dochound_daemon::Daemon;
use dochound_protocol::paths::Paths;
use dochound_protocol::{
    Account, JobState, RecordSighting, Reply, Request, SearchResult, TextSearch, UploadBlob,
};
use sha2::{Digest, Sha256};

const SCANNED_PDF: &[u8] = include_bytes!("../../../testdata/scanned.pdf");
const SCREENSHOT_PNG: &[u8] = include_bytes!("../../../testdata/screenshot.png");
const SCREENSHOT_JPEG: &[u8] = include_bytes!("../../../testdata/screenshot.jpg");
const NATIVE_TEXT_PDF: &[u8] = include_bytes!("../../../testdata/native-text.pdf");
const BROKEN_PDF: &[u8] = include_bytes!("../../../testdata/broken.pdf");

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

    /// Records a Sighting for `bytes` and uploads them, as the add-on would.
    fn index(&mut self, bytes: &[u8], filename: &str, mime: &str) -> Reply {
        let hash = sha256(bytes);
        self.daemon.handle(Request::RecordSighting(sighting(&hash, filename)));
        self.staged += 1;
        let staging = format!("upload-{}", self.staged);
        fs::create_dir_all(&self.paths.staging_dir).unwrap();
        fs::write(self.paths.staging_dir.join(&staging), bytes).unwrap();
        self.daemon.handle(Request::UploadBlob(UploadBlob {
            hash,
            mime: mime.into(),
            staging,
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
        account: Account { key: "al@example.com/imap".into(), id_hint: None },
        message_id: format!("{filename}@example.com"),
        synthetic: false,
        part_name: "1.2".into(),
        hash: Some(hash.into()),
        filename: filename.into(),
        subject: "Scans".into(),
        author: "Al <al@example.com>".into(),
        date: 1_745_000_000_000,
        folder: "INBOX".into(),
    }
}

const INDEXED: Reply = Reply::BlobUploaded { job: JobState::Indexed, error: None };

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
        Reply::BlobUploaded { job: JobState::Failed, error: Some(e) } => e,
        other => panic!("expected a failed Job, got {other:?}"),
    }
}

#[test]
fn a_broken_pdf_fails_its_job_with_an_error() {
    let mut h = Harness::new();
    let error = failed(h.index(BROKEN_PDF, "scan.pdf", "application/pdf"));
    assert!(error.contains("damaged or not a PDF"), "{error}");
    assert!(h.search("scan").is_empty(), "a failed Blob has no text to find");
}
