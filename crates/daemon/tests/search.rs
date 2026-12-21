//! Seam 1, Text Search: one result per Blob, filters, the other matching
//! Sightings, FTS5 query syntax and paging, through the request protocol.
//!
//! The extractor here takes a file's bytes as its text, so a test can make
//! as many Blobs with whatever words it needs.

use std::fs;
use std::path::Path;

use dochound_daemon::extract::{ExtractError, ExtractOptions, Extraction, Extractor};
use dochound_daemon::Daemon;
use dochound_protocol::paths::Paths;
use dochound_protocol::{
    Account, ErrorCode, ListSightings, RecordSighting, Reply, Request, SearchFilters, SearchResult,
    SightingSummary, TextSearch, UploadBlob, MATCH_END, MATCH_START,
};
use sha2::{Digest, Sha256};

const HOME: &str = "al@example.com/imap";
const WORK: &str = "al@work.example/pop3";
/// 2025-01-01T00:00:00Z in ms.
const JAN_2025: i64 = 1_735_689_600_000;
const DAY: i64 = 86_400_000;

struct PlainText;

impl Extractor for PlainText {
    fn extract(&self, file: &Path, _mime: &str, _options: &ExtractOptions) -> Result<Extraction, ExtractError> {
        let text = fs::read_to_string(file).map_err(|e| e.to_string())?;
        Ok(Extraction { text, method: "plain".into(), language: None })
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
        let daemon = Daemon::with_extractor(&paths, Box::new(PlainText)).unwrap();
        Harness { _dir: dir, paths, daemon, staged: 0 }
    }

    /// Uploads `text` as a Blob's bytes, waits for its Job and returns its hash.
    fn blob(&mut self, text: &str) -> String {
        self.staged += 1;
        let name = format!("upload-{}", self.staged);
        fs::create_dir_all(&self.paths.staging_dir).unwrap();
        fs::write(self.paths.staging_dir.join(&name), text).unwrap();
        let hash = hex::encode(Sha256::digest(text.as_bytes()));
        let reply = self.daemon.handle(Request::UploadBlob(UploadBlob {
            hash: hash.clone(),
            mime: "text/plain".into(),
            staging: name,
            force_ocr: false,
            embed_only: false,
        }));
        assert!(matches!(reply, Reply::BlobUploaded { .. }), "{reply:?}");
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(10);
        while !self.daemon.is_idle() {
            assert!(std::time::Instant::now() < deadline, "the Job did not finish");
            std::thread::sleep(std::time::Duration::from_millis(5));
        }
        hash
    }

    fn see(&self, s: RecordSighting) {
        let reply = self.daemon.handle(Request::RecordSighting(s));
        assert!(matches!(reply, Reply::SightingRecorded { .. }), "{reply:?}");
    }

    fn search_page(&self, query: &str, filters: SearchFilters, offset: u32, limit: u32) -> Reply {
        self.daemon.handle(Request::TextSearch(TextSearch {
            query: query.into(),
            filters,
            offset,
            limit,
        }))
    }

    fn search_with(&self, query: &str, filters: SearchFilters) -> Vec<SearchResult> {
        match self.search_page(query, filters, 0, 100) {
            Reply::SearchResults { results, has_more: false, .. } => results,
            other => panic!("expected one page of search results, got {other:?}"),
        }
    }

    fn search(&self, query: &str) -> Vec<SearchResult> {
        self.search_with(query, SearchFilters::default())
    }

    fn sightings(&self, hash: &str, filters: SearchFilters, offset: u32) -> Vec<SightingSummary> {
        match self.daemon.handle(Request::ListSightings(ListSightings {
            hash: hash.into(),
            filters,
            offset,
            limit: 100,
        })) {
            Reply::Sightings { sightings, has_more: false, .. } => sightings,
            other => panic!("expected sightings, got {other:?}"),
        }
    }
}

/// A Sighting in the home Account's INBOX on 1 January 2025.
fn sighting(hash: &str, message_id: &str) -> RecordSighting {
    RecordSighting {
        account: Account { key: HOME.into(), id_hint: Some("account1".into()) },
        message_id: message_id.into(),
        synthetic: false,
        part_name: "1.2".into(),
        hash: Some(hash.into()),
        skip_reason: None,
        filename: "statement.pdf".into(),
        subject: format!("Message {message_id}"),
        author: "Bank <statements@bank.example>".into(),
        date: JAN_2025,
        folder: "/INBOX".into(),
    }
}

fn message_ids(results: &[SearchResult]) -> Vec<&str> {
    results.iter().map(|r| r.sighting.message_id.as_str()).collect()
}

fn filenames(results: &[SearchResult]) -> Vec<&str> {
    let mut names: Vec<&str> = results.iter().map(|r| r.filename.as_str()).collect();
    names.sort();
    names
}

#[test]
fn a_pdf_carried_in_five_messages_is_one_result_showing_the_newest() {
    let mut h = Harness::new();
    let hash = h.blob("quarterly statement balance");
    for day in [3, 1, 5, 2, 4] {
        h.see(RecordSighting {
            date: JAN_2025 + day * DAY,
            ..sighting(&hash, &format!("day-{day}"))
        });
    }

    let results = h.search("statement");
    assert_eq!(results.len(), 1);
    assert_eq!(results[0].sighting.message_id, "day-5");
    assert_eq!(results[0].other_sightings, 4);
}

#[test]
fn the_others_list_every_other_matching_sighting_newest_first() {
    let mut h = Harness::new();
    let hash = h.blob("quarterly statement balance");
    for day in [3, 1, 5, 2, 4] {
        h.see(RecordSighting {
            date: JAN_2025 + day * DAY,
            ..sighting(&hash, &format!("day-{day}"))
        });
    }

    let others = h.sightings(&hash, SearchFilters::default(), 1);
    let ids: Vec<&str> = others.iter().map(|s| s.message_id.as_str()).collect();
    assert_eq!(ids, vec!["day-4", "day-3", "day-2", "day-1"]);
    assert_eq!(others[0].folders, vec!["/INBOX"]);
    assert_eq!(others[0].filename, "statement.pdf");
    assert_eq!(h.sightings(&hash, SearchFilters::default(), 0).len(), 5);
}

#[test]
fn the_sender_filter_matches_part_of_the_sender_ignoring_case() {
    let mut h = Harness::new();
    let hash = h.blob("quarterly statement balance");
    h.see(RecordSighting { date: JAN_2025 + 2 * DAY, ..sighting(&hash, "from-bank") });
    h.see(RecordSighting {
        author: "Partner <partner@home.example>".into(),
        date: JAN_2025 + 9 * DAY,
        ..sighting(&hash, "from-partner")
    });

    let filters = SearchFilters { sender: Some("STATEMENTS@bank".into()), ..Default::default() };
    let results = h.search_with("statement", filters.clone());
    assert_eq!(message_ids(&results), vec!["from-bank"], "the newest Sighting that passes");
    assert_eq!(results[0].other_sightings, 0, "only Sightings that pass are counted");
    assert_eq!(h.sightings(&hash, filters, 1), vec![]);

    let nobody = SearchFilters { sender: Some("nobody".into()), ..Default::default() };
    assert!(h.search_with("statement", nobody).is_empty());
}

#[test]
fn the_date_range_includes_its_start_and_excludes_its_end() {
    let mut h = Harness::new();
    let hash = h.blob("quarterly statement balance");
    for day in [0, 1, 2, 3] {
        h.see(RecordSighting {
            date: JAN_2025 + day * DAY,
            ..sighting(&hash, &format!("day-{day}"))
        });
    }

    let range = SearchFilters {
        date_from: Some(JAN_2025 + DAY),
        date_to: Some(JAN_2025 + 3 * DAY),
        ..Default::default()
    };
    let results = h.search_with("statement", range.clone());
    assert_eq!(message_ids(&results), vec!["day-2"]);
    assert_eq!(results[0].other_sightings, 1);
    let others: Vec<String> =
        h.sightings(&hash, range, 1).into_iter().map(|s| s.message_id).collect();
    assert_eq!(others, vec!["day-1"]);

    let after = SearchFilters { date_from: Some(JAN_2025 + 3 * DAY), ..Default::default() };
    assert_eq!(message_ids(&h.search_with("statement", after)), vec!["day-3"]);
    let before = SearchFilters { date_to: Some(JAN_2025), ..Default::default() };
    assert!(h.search_with("statement", before).is_empty());
}

#[test]
fn the_file_type_filter_matches_filename_extensions_ignoring_case() {
    let mut h = Harness::new();
    let pdf = h.blob("receipt for lunch");
    let png = h.blob("receipt photographed");
    let jpeg = h.blob("receipt on a table");
    h.see(RecordSighting { filename: "Lunch.PDF".into(), ..sighting(&pdf, "a") });
    h.see(RecordSighting { filename: "scan.png".into(), ..sighting(&png, "b") });
    h.see(RecordSighting { filename: "table.jpeg".into(), ..sighting(&jpeg, "c") });

    let pdfs = SearchFilters { file_types: vec!["pdf".into()], ..Default::default() };
    assert_eq!(filenames(&h.search_with("receipt", pdfs)), vec!["Lunch.PDF"]);

    let images = SearchFilters {
        file_types: vec!["png".into(), "JPG".into(), "jpeg".into()],
        ..Default::default()
    };
    assert_eq!(filenames(&h.search_with("receipt", images)), vec!["scan.png", "table.jpeg"]);
}

#[test]
fn the_file_type_filter_rejects_anything_but_a_plain_extension() {
    let h = Harness::new();
    for bad in ["", ".pdf", "p%f", "pdf'"] {
        let filters = SearchFilters { file_types: vec![bad.into()], ..Default::default() };
        match h.search_page("receipt", filters, 0, 10) {
            Reply::Error { code, .. } => assert_eq!(code, ErrorCode::BadRequest, "{bad:?}"),
            other => panic!("expected bad request for {bad:?}, got {other:?}"),
        }
    }
}

#[test]
fn the_account_filter_keeps_only_that_accounts_sightings() {
    let mut h = Harness::new();
    let shared = h.blob("contract signed copy");
    let home_only = h.blob("contract draft");
    h.see(RecordSighting { date: JAN_2025 + DAY, ..sighting(&shared, "home-msg") });
    h.see(RecordSighting {
        account: Account { key: WORK.into(), id_hint: Some("account2".into()) },
        date: JAN_2025,
        ..sighting(&shared, "work-msg")
    });
    h.see(sighting(&home_only, "home-draft"));

    let work = SearchFilters { account: Some(WORK.into()), ..Default::default() };
    let results = h.search_with("contract", work);
    assert_eq!(message_ids(&results), vec!["work-msg"]);
    assert_eq!(results[0].sighting.account.key, WORK);
    assert_eq!(results[0].other_sightings, 0);

    let home = SearchFilters { account: Some(HOME.into()), ..Default::default() };
    let results = h.search_with("contract", home);
    let mut ids = message_ids(&results);
    ids.sort();
    assert_eq!(ids, vec!["home-draft", "home-msg"]);
}

#[test]
fn the_folder_filter_keeps_sightings_with_a_location_in_that_folder() {
    let mut h = Harness::new();
    let hash = h.blob("invoice number 42");
    h.see(RecordSighting { date: JAN_2025 + DAY, ..sighting(&hash, "newer") });
    h.see(sighting(&hash, "labelled"));
    h.see(RecordSighting { folder: "/Receipts".into(), ..sighting(&hash, "labelled") });

    let receipts = SearchFilters { folder: Some("/Receipts".into()), ..Default::default() };
    let results = h.search_with("invoice", receipts);
    assert_eq!(message_ids(&results), vec!["labelled"]);
    assert_eq!(results[0].other_sightings, 0);
    assert_eq!(
        results[0].sighting.folders,
        vec!["/INBOX", "/Receipts"],
        "the card still lists all the Sighting's Locations"
    );

    let other = SearchFilters { folder: Some("/Archive".into()), ..Default::default() };
    assert!(h.search_with("invoice", other).is_empty());
}

#[test]
fn filters_combine() {
    let mut h = Harness::new();
    let hash = h.blob("invoice number 42");
    h.see(RecordSighting { filename: "inv.pdf".into(), ..sighting(&hash, "a") });
    h.see(RecordSighting {
        filename: "inv.png".into(),
        date: JAN_2025 + DAY,
        ..sighting(&hash, "b")
    });

    let both = SearchFilters {
        file_types: vec!["pdf".into()],
        date_from: Some(JAN_2025 + DAY),
        ..Default::default()
    };
    assert!(h.search_with("invoice", both).is_empty(), "no one Sighting passes both");
}

fn three_blobs(h: &mut Harness) {
    for (text, id) in [
        ("parking fine issued in london", "fine"),
        ("parking permit renewal", "permit"),
        ("speeding fine notice", "speeding"),
    ] {
        let hash = h.blob(text);
        h.see(RecordSighting { filename: format!("{id}.pdf"), ..sighting(&hash, id) });
    }
}

#[test]
fn terms_are_anded_and_or_widens() {
    let mut h = Harness::new();
    three_blobs(&mut h);

    assert_eq!(filenames(&h.search("parking fine")), vec!["fine.pdf"]);
    assert_eq!(filenames(&h.search("parking AND fine")), vec!["fine.pdf"]);
    assert_eq!(
        filenames(&h.search("permit OR speeding")),
        vec!["permit.pdf", "speeding.pdf"]
    );
    assert_eq!(filenames(&h.search("fine NOT parking")), vec!["speeding.pdf"]);
}

#[test]
fn a_quoted_phrase_matches_only_those_words_in_order() {
    let mut h = Harness::new();
    three_blobs(&mut h);

    assert_eq!(filenames(&h.search("\"fine issued\"")), vec!["fine.pdf"]);
    assert!(h.search("\"issued fine\"").is_empty());
}

#[test]
fn snippets_mark_every_matched_term() {
    let mut h = Harness::new();
    three_blobs(&mut h);

    let results = h.search("parking AND london");
    assert_eq!(results.len(), 1);
    let snippet = &results[0].snippet;
    for word in ["parking", "london"] {
        assert!(
            snippet.contains(&format!("{MATCH_START}{word}{MATCH_END}")),
            "{word} should be marked in {snippet:?}"
        );
    }
}

/// Pages through a query and returns every result plus each reply's size.
fn all_pages(h: &Harness, query: &str, limit: u32) -> (Vec<SearchResult>, Vec<usize>) {
    let mut offset = 0;
    let mut all = Vec::new();
    let mut sizes = Vec::new();
    loop {
        let reply = h.search_page(query, SearchFilters::default(), offset, limit);
        sizes.push(serde_json::to_vec(&reply).unwrap().len());
        match reply {
            Reply::SearchResults { results, has_more, next_offset } => {
                all.extend(results);
                if !has_more {
                    assert_eq!(next_offset, None);
                    return (all, sizes);
                }
                offset = next_offset.expect("has_more comes with next_offset");
            }
            other => panic!("expected search results, got {other:?}"),
        }
    }
}

#[test]
fn results_come_a_page_at_a_time_without_gaps_or_repeats() {
    let mut h = Harness::new();
    for n in 0..25 {
        let hash = h.blob(&format!("ledger page {n}"));
        let s = RecordSighting { filename: format!("ledger-{n:02}.pdf"), ..sighting(&hash, "m") };
        h.see(RecordSighting { message_id: format!("m{n}"), ..s });
    }

    match h.search_page("ledger", SearchFilters::default(), 0, 10) {
        Reply::SearchResults { results, has_more, next_offset } => {
            assert_eq!(results.len(), 10);
            assert!(has_more);
            assert_eq!(next_offset, Some(10));
        }
        other => panic!("expected search results, got {other:?}"),
    }

    let (all, sizes) = all_pages(&h, "ledger", 10);
    assert_eq!(sizes.len(), 3);
    let mut names: Vec<String> = all.into_iter().map(|r| r.filename).collect();
    names.sort();
    names.dedup();
    assert_eq!(names.len(), 25);
}

#[test]
fn no_reply_comes_near_one_megabyte_however_big_the_results() {
    let mut h = Harness::new();
    let long = "x".repeat(200_000);
    for n in 0..30 {
        let hash = h.blob(&format!("bulky {n} {long}"));
        let mut s = RecordSighting {
            filename: format!("{n:02}-{long}.pdf"),
            subject: long.clone(),
            author: long.clone(),
            ..sighting(&hash, &format!("m{n}"))
        };
        for f in 0..20 {
            s.folder = format!("/Folder {f} {}", "y".repeat(5_000));
            h.see(s.clone());
        }
    }

    let (all, sizes) = all_pages(&h, "bulky", 100);
    assert_eq!(all.len(), 30, "every result still arrives, over more pages");
    for size in sizes {
        assert!(size < 512 * 1024, "a reply of {size} bytes is too close to 1 MiB");
    }
}

#[test]
fn the_others_list_is_paged_and_kept_small_too() {
    let mut h = Harness::new();
    let hash = h.blob("newsletter attachment");
    let long = "z".repeat(100_000);
    for n in 0..40 {
        h.see(RecordSighting {
            subject: long.clone(),
            date: JAN_2025 + n * DAY,
            ..sighting(&hash, &format!("m{n:02}"))
        });
    }

    let mut offset = 1;
    let mut seen = Vec::new();
    loop {
        let reply = h.daemon.handle(Request::ListSightings(ListSightings {
            hash: hash.clone(),
            filters: SearchFilters::default(),
            offset,
            limit: 100,
        }));
        assert!(serde_json::to_vec(&reply).unwrap().len() < 512 * 1024);
        match reply {
            Reply::Sightings { sightings, has_more, next_offset } => {
                seen.extend(sightings.into_iter().map(|s| s.message_id));
                if !has_more {
                    break;
                }
                offset = next_offset.unwrap();
            }
            other => panic!("expected sightings, got {other:?}"),
        }
    }
    let expected: Vec<String> = (0..39).rev().map(|n| format!("m{n:02}")).collect();
    assert_eq!(seen, expected);
}
