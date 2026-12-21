//! Seam 1, Visual Search: Immich settings, image embeddings made as image
//! Blobs are indexed, ranking by similarity, and running without Immich,
//! through the request protocol.
//!
//! Immich is a fake [`Embedder`]. An "image" here is PNG magic followed by
//! a label, such as `cat`; the fake embeds it as that label's vector in
//! [`vector_for`]. A description is embedded the same way, so the closest
//! image is the one whose label vector points the same way. The extractor
//! is a fake that "extracts" the label as text.

use std::fs;
use std::path::Path;
use std::sync::{Arc, Condvar, Mutex};
use std::time::{Duration, Instant};

use dochound_daemon::extract::{ExtractError, ExtractOptions, Extraction, Extractor};
use dochound_daemon::visual::{self, Embedder, Target};
use dochound_daemon::Daemon;
use dochound_protocol::paths::Paths;
use dochound_protocol::{
    Account, ErrorCode, ImmichSettings, ImmichUpdate, JobCounts, RecordSighting, Reply, Request,
    SearchFilters, SearchResult, Settings, SettingsUpdate, TextSearch, UploadBlob, VisualResult,
    VisualSearch, VisualState, VisualStatus, DEFAULT_IMMICH_MODEL,
};
use sha2::{Digest, Sha256};

const PNG: &[u8] = b"\x89PNG\r\n\x1a\n";

/// The fake's embedding for a label: a few words have their own direction,
/// anything else points at none of them.
fn vector_for(label: &str) -> Vec<f32> {
    match label {
        "cat" => vec![1.0, 0.0, 0.0],
        "kitten" => vec![0.9, 0.1, 0.0],
        "dog" => vec![0.0, 1.0, 0.0],
        "puppy" => vec![0.1, 0.9, 0.0],
        "receipt" => vec![0.0, 0.0, 2.0],
        _ => vec![0.3, 0.3, 0.3],
    }
}

#[derive(Default)]
struct FakeState {
    down: bool,
    /// While set, embedding an image waits for it to be cleared.
    hold: bool,
    /// Every call: (`image` or `text` or `check`, address, model).
    calls: Vec<(String, String, String)>,
}

#[derive(Default, Clone)]
struct FakeImmich(Arc<Mutex<FakeState>>, Arc<Condvar>);

impl FakeImmich {
    fn set_down(&self, down: bool) {
        self.0.lock().unwrap().down = down;
    }

    fn hold(&self, on: bool) {
        self.0.lock().unwrap().hold = on;
        self.1.notify_all();
    }

    fn calls(&self, kind: &str) -> Vec<(String, String)> {
        let s = self.0.lock().unwrap();
        s.calls.iter().filter(|c| c.0 == kind).map(|c| (c.1.clone(), c.2.clone())).collect()
    }

    fn record(&self, kind: &str, target: &Target) -> Result<(), String> {
        let mut s = self.0.lock().unwrap();
        s.calls.push((kind.into(), target.addr.to_string(), target.model.clone()));
        if s.down {
            Err("connection refused".into())
        } else {
            Ok(())
        }
    }
}

impl Embedder for FakeImmich {
    fn check(&self, target: &Target) -> Result<(), String> {
        self.record("check", target)
    }

    fn embed_image(&self, target: &Target, image: &[u8]) -> Result<Vec<f32>, String> {
        let mut s = self.0.lock().unwrap();
        while s.hold {
            s = self.1.wait(s).unwrap();
        }
        drop(s);
        self.record("image", target)?;
        let label = image.strip_prefix(PNG).ok_or("not a PNG")?;
        Ok(vector_for(std::str::from_utf8(label).unwrap()))
    }

    fn embed_text(&self, target: &Target, text: &str) -> Result<Vec<f32>, String> {
        self.record("text", target)?;
        // A different model sees the world differently.
        let mut v = vector_for(text);
        if target.model != DEFAULT_IMMICH_MODEL {
            v.reverse();
        }
        Ok(v)
    }
}

/// "Extracts" an image's label, or a text file's text, as its text.
struct LabelExtractor;

impl Extractor for LabelExtractor {
    fn extract(&self, file: &Path, _mime: &str, _opts: &ExtractOptions) -> Result<Extraction, ExtractError> {
        let bytes = fs::read(file).map_err(|e| e.to_string())?;
        let text = String::from_utf8_lossy(bytes.strip_prefix(PNG).unwrap_or(&bytes)).into_owned();
        if text.starts_with("fail") {
            return Err(format!("could not read {text}").into());
        }
        Ok(Extraction { text, method: "fake".into(), language: None })
    }
}

struct Harness {
    _dir: tempfile::TempDir,
    daemon: Daemon,
    paths: Paths,
    immich: FakeImmich,
    staged: u32,
}

impl Harness {
    /// A daemon with Visual Search switched off, as installed.
    fn new() -> Self {
        let dir = tempfile::tempdir().unwrap();
        let paths = Paths::in_dir(dir.path().join("dochound"));
        let immich = FakeImmich::default();
        let daemon =
            Daemon::with_parts(&paths, Box::new(LabelExtractor), Box::new(immich.clone())).unwrap();
        Harness { _dir: dir, daemon, paths, immich, staged: 0 }
    }

    /// A daemon with Visual Search switched on at the default endpoint.
    fn enabled() -> Self {
        let h = Harness::new();
        h.immich(ImmichUpdate { enabled: Some(true), ..Default::default() });
        h
    }

    fn request(&self, request: Request) -> Reply {
        self.daemon.handle(request)
    }

    fn immich(&self, update: ImmichUpdate) -> Reply {
        self.request(Request::UpdateSettings(SettingsUpdate { immich: Some(update), ..Default::default() }))
    }

    fn settings(&self) -> Settings {
        match self.request(Request::GetSettings) {
            Reply::Settings(s) => *s,
            other => panic!("expected settings, got {other:?}"),
        }
    }

    /// Indexes an image whose picture is `label`, in a message from `author`.
    fn index_image(&mut self, label: &str, author: &str) {
        let mut bytes = PNG.to_vec();
        bytes.extend_from_slice(label.as_bytes());
        self.index(&bytes, &format!("{label}.png"), author);
    }

    fn index_text(&mut self, text: &str) {
        self.index(text.as_bytes(), &format!("{text}.txt"), "Al <al@example.com>");
    }

    fn index(&mut self, bytes: &[u8], filename: &str, author: &str) {
        let hash = sha256(bytes);
        self.request(Request::RecordSighting(RecordSighting {
            account: Account { key: "al@example.com/imap".into(), id_hint: None },
            message_id: format!("{}@example.com", &hash[..12]),
            synthetic: false,
            part_name: "1.2".into(),
            hash: Some(hash.clone()),
            filename: filename.into(),
            subject: "Photos".into(),
            author: author.into(),
            date: 1_745_000_000_000,
            folder: "INBOX".into(),
            skip_reason: None,
        }));
        self.upload(bytes, false);
    }

    fn upload(&mut self, bytes: &[u8], force_ocr: bool) {
        self.staged += 1;
        let staging = format!("upload-{}", self.staged);
        fs::create_dir_all(&self.paths.staging_dir).unwrap();
        fs::write(self.paths.staging_dir.join(&staging), bytes).unwrap();
        let reply = self.request(Request::UploadBlob(UploadBlob {
            hash: sha256(bytes),
            mime: String::new(),
            staging,
            force_ocr,
            embed_only: false,
        }));
        assert!(matches!(reply, Reply::BlobUploaded { .. }), "upload failed: {reply:?}");
    }

    fn status(&self) -> (JobCounts, VisualStatus) {
        match self.request(Request::Status) {
            Reply::Status { jobs, visual, .. } => (jobs, *visual),
            other => panic!("expected status, got {other:?}"),
        }
    }

    fn visual(&self) -> VisualStatus {
        self.status().1
    }

    /// Waits until every Job has ended.
    fn settle(&self) {
        let deadline = Instant::now() + Duration::from_secs(5);
        loop {
            let jobs = self.status().0;
            if jobs.queued == 0 && jobs.extracting == 0 {
                return;
            }
            assert!(Instant::now() < deadline, "Jobs still running: {jobs:?}");
            std::thread::sleep(Duration::from_millis(10));
        }
    }

    fn visual_search_with(&self, description: &str, filters: SearchFilters) -> Reply {
        self.request(Request::VisualSearch(VisualSearch {
            description: description.into(),
            filters,
            ..Default::default()
        }))
    }

    /// The filenames Visual Search returns for `description`, best first.
    fn visual_search(&self, description: &str) -> Vec<String> {
        match self.visual_search_with(description, SearchFilters::default()) {
            Reply::VisualResults { results, .. } => names(&results),
            other => panic!("expected visual results, got {other:?}"),
        }
    }

    fn text_search(&self, query: &str) -> Vec<SearchResult> {
        match self.request(Request::TextSearch(TextSearch { query: query.into(), ..Default::default() })) {
            Reply::SearchResults { results, .. } => results,
            other => panic!("expected search results, got {other:?}"),
        }
    }
}

fn names(results: &[VisualResult]) -> Vec<String> {
    results.iter().map(|r| r.filename.clone()).collect()
}

fn sha256(bytes: &[u8]) -> String {
    hex::encode(Sha256::digest(bytes))
}

fn assert_error(reply: Reply, want: ErrorCode) {
    match reply {
        Reply::Error { code, .. } if code == want => {}
        other => panic!("expected {want:?}, got {other:?}"),
    }
}

#[test]
fn visual_search_starts_switched_off_with_immichs_default_endpoint_and_model() {
    let h = Harness::new();
    assert_eq!(
        h.settings().immich,
        ImmichSettings {
            enabled: false,
            endpoint: "http://127.0.0.1:3003".into(),
            model: "ViT-B-16-SigLIP2__webli".into(),
        }
    );
    assert_eq!(h.visual().state, VisualState::Disabled);
}

#[test]
fn the_immich_endpoint_and_model_can_be_changed() {
    let h = Harness::new();
    let reply = h.immich(ImmichUpdate {
        enabled: Some(true),
        endpoint: Some("http://[::1]:3100/".into()),
        model: Some("ViT-B-32__openai".into()),
    });
    assert!(matches!(reply, Reply::Settings(_)), "{reply:?}");
    let immich = h.settings().immich;
    assert!(immich.enabled);
    assert_eq!(immich.endpoint, "http://[::1]:3100/");
    assert_eq!(immich.model, "ViT-B-32__openai");

    for endpoint in ["http://localhost:3003", "http://127.0.0.2:3003", "http://127.0.0.1"] {
        let reply = h.immich(ImmichUpdate { endpoint: Some(endpoint.into()), ..Default::default() });
        assert!(matches!(reply, Reply::Settings(_)), "{endpoint} refused: {reply:?}");
    }
}

#[test]
fn an_immich_endpoint_on_the_network_is_accepted() {
    let h = Harness::new();
    for endpoint in [
        "http://192.168.1.10:3003",
        "http://immich.local:3003",
        "http://sindbad.lab.tsew.net:3003",
        "http://10.0.0.1",
        "http://[2001:db8::1]:3003",
    ] {
        let reply = h.immich(ImmichUpdate { endpoint: Some(endpoint.into()), ..Default::default() });
        assert!(matches!(reply, Reply::Settings(_)), "{endpoint} refused: {reply:?}");
        assert_eq!(h.settings().immich.endpoint, endpoint);
    }
}

#[test]
fn an_immich_endpoint_is_reduced_to_the_host_and_port_it_calls() {
    for (endpoint, addr) in [
        ("http://127.0.0.1:3003", "127.0.0.1:3003"),
        ("http://localhost:3003/", "127.0.0.1:3003"),
        ("http://[::1]:3100", "[::1]:3100"),
        ("http://Immich.LAN:3003", "immich.lan:3003"),
        ("http://192.168.1.10", "192.168.1.10:80"),
        ("http://[2001:DB8::1]:3003", "[2001:db8::1]:3003"),
    ] {
        assert_eq!(visual::parse_endpoint(endpoint).as_deref(), Ok(addr), "{endpoint}");
    }
}

#[test]
fn a_malformed_immich_endpoint_is_rejected() {
    let h = Harness::new();
    for endpoint in [
        "http://0.0.0.0:3003",
        "http://[::]:3003",
        "http://224.0.0.1:3003",
        "https://127.0.0.1:3003",
        "http://127.0.0.1@evil.example:3003",
        "http://127.0.0.1:3003/predict",
        "http://immich.lan:3003?x=1",
        "http://immich.lan:port",
        "http://[immich.lan]:3003",
        "http://[127.0.0.1]:3003",
        "http://-immich.lan:3003",
        "http://immich..lan:3003",
        "http://immich_lan:3003",
        "http://127.1:3003",
        "http://:3003",
        "127.0.0.1:3003",
        "",
    ] {
        let reply = h.immich(ImmichUpdate { endpoint: Some(endpoint.into()), ..Default::default() });
        assert_error(reply, ErrorCode::BadRequest);
    }
    assert_eq!(h.settings().immich.endpoint, "http://127.0.0.1:3003");
}

#[test]
fn a_model_name_must_be_a_plain_name() {
    let h = Harness::new();
    for model in ["", "a model", "../x", "m\"odel"] {
        assert_error(h.immich(ImmichUpdate { model: Some(model.into()), ..Default::default() }), ErrorCode::BadRequest);
    }
}

#[test]
fn an_indexed_image_gets_an_embedding_from_the_configured_model() {
    let mut h = Harness::enabled();
    h.immich(ImmichUpdate {
        endpoint: Some("http://127.0.0.1:3100".into()),
        model: Some("ViT-B-32__openai".into()),
        ..Default::default()
    });
    h.index_image("cat", "Al <al@example.com>");
    h.index_text("invoice boiler");
    h.settle();

    assert_eq!(h.immich.calls("image"), vec![("127.0.0.1:3100".to_string(), "ViT-B-32__openai".to_string())]);
    let visual = h.visual();
    assert_eq!(visual.state, VisualState::Available);
    assert_eq!(visual.model, "ViT-B-32__openai");
    assert_eq!((visual.embedded, visual.images), (1, 1));
}

#[test]
fn an_images_text_is_searchable_before_immich_has_embedded_it() {
    let mut h = Harness::enabled();
    h.immich.hold(true);
    h.index_image("receipt", "Al <al@example.com>");

    let deadline = Instant::now() + Duration::from_secs(5);
    while h.text_search("receipt").is_empty() {
        assert!(Instant::now() < deadline, "the text was not stored while Immich was busy");
        std::thread::sleep(Duration::from_millis(10));
    }
    assert!(!h.daemon.is_idle(), "the Job is not over until the image is embedded");
    assert_eq!(fs::read_dir(&h.paths.staging_dir).unwrap().count(), 1, "the bytes are still there to embed");

    h.immich.hold(false);
    let deadline = Instant::now() + Duration::from_secs(5);
    while h.visual().embedded == 0 || !h.daemon.is_idle() {
        assert!(Instant::now() < deadline, "the image was not embedded");
        std::thread::sleep(Duration::from_millis(10));
    }
    assert_eq!(fs::read_dir(&h.paths.staging_dir).unwrap().count(), 0);
    assert_eq!(h.visual_search("receipt"), vec!["receipt.png"]);
}

#[test]
fn visual_search_ranks_image_blobs_by_similarity_to_the_description() {
    let mut h = Harness::enabled();
    for label in ["dog", "receipt", "kitten", "cat", "puppy"] {
        h.index_image(label, "Al <al@example.com>");
    }
    h.settle();

    assert_eq!(h.visual_search("cat"), ["cat.png", "kitten.png", "puppy.png", "dog.png", "receipt.png"]);
    assert_eq!(h.visual_search("puppy")[..2], ["puppy.png", "dog.png"]);
    // Scores are cosine similarities: the vector's length doesn't count.
    match h.visual_search_with("receipt", SearchFilters::default()) {
        Reply::VisualResults { results, has_more: false, .. } => {
            assert_eq!(results[0].filename, "receipt.png");
            assert!((results[0].score - 1.0).abs() < 1e-5, "{}", results[0].score);
            assert!(results[1].score.abs() < 1e-5);
        }
        other => panic!("expected visual results, got {other:?}"),
    }
    assert_eq!(h.immich.calls("text").len(), 3);
}

#[test]
fn visual_search_pages_its_ranking() {
    let mut h = Harness::enabled();
    for label in ["dog", "receipt", "kitten", "cat", "puppy"] {
        h.index_image(label, "Al <al@example.com>");
    }
    h.settle();
    let page = |offset| {
        match h.request(Request::VisualSearch(VisualSearch { description: "cat".into(), offset, limit: 2, ..Default::default() })) {
            Reply::VisualResults { results, has_more, next_offset } => (names(&results), has_more, next_offset),
            other => panic!("expected visual results, got {other:?}"),
        }
    };
    assert_eq!(page(0), (vec!["cat.png".into(), "kitten.png".into()], true, Some(2)));
    assert_eq!(page(2), (vec!["puppy.png".into(), "dog.png".into()], true, Some(4)));
    assert_eq!(page(4), (vec!["receipt.png".into()], false, None));
}

#[test]
fn visual_search_applies_the_filters() {
    let mut h = Harness::enabled();
    h.index_image("cat", "Bea <bea@example.com>");
    h.index_image("kitten", "Al <al@example.com>");
    h.settle();
    let filters = SearchFilters { sender: Some("al@".into()), ..Default::default() };
    match h.visual_search_with("cat", filters) {
        Reply::VisualResults { results, .. } => {
            assert_eq!(names(&results), ["kitten.png"]);
            assert_eq!(results[0].sighting.author, "Al <al@example.com>");
            assert_eq!(results[0].other_sightings, 0);
        }
        other => panic!("expected visual results, got {other:?}"),
    }
}

#[test]
fn text_search_and_visual_search_are_separate_modes() {
    let mut h = Harness::enabled();
    h.index_image("cat", "Al <al@example.com>");
    h.index_text("cat food invoice");
    h.settle();

    // Only images are Visual Search results, ranked by picture alone.
    assert_eq!(h.visual_search("cat"), ["cat.png"]);
    assert_eq!(h.visual_search("receipt"), ["cat.png"]);
    // Text Search ranks by text and knows nothing of embeddings.
    let text: Vec<_> = h.text_search("cat").into_iter().map(|r| r.filename).collect();
    assert_eq!(text.len(), 2);
    assert!(h.text_search("kitten").is_empty());
}

#[test]
fn with_immich_down_indexing_and_text_search_carry_on_and_visual_search_is_unavailable() {
    let mut h = Harness::enabled();
    h.immich.set_down(true);
    h.index_image("cat", "Al <al@example.com>");
    h.index_text("invoice boiler");
    h.settle();

    let (jobs, visual) = h.status();
    assert_eq!((jobs.indexed, jobs.failed), (2, 0));
    assert_eq!(visual.state, VisualState::Unavailable);
    assert!(visual.error.unwrap().contains("connection refused"));
    assert_eq!((visual.embedded, visual.images), (0, 1));
    assert_eq!(h.text_search("cat").len(), 1);
    assert_eq!(h.text_search("boiler").len(), 1);
    assert_error(h.visual_search_with("cat", SearchFilters::default()), ErrorCode::VisualUnavailable);

    // Once Immich is back, Visual Search works for images indexed from then on.
    h.immich.set_down(false);
    h.index_image("dog", "Al <al@example.com>");
    h.settle();
    assert_eq!(h.visual_search("dog"), ["dog.png"]);
    assert_eq!(h.visual().state, VisualState::Available);
}

#[test]
fn status_asks_immich_whether_it_is_up_once_switched_on() {
    let h = Harness::new();
    h.immich.set_down(true);
    h.immich(ImmichUpdate { enabled: Some(true), ..Default::default() });
    assert_eq!(h.visual().state, VisualState::Unavailable);
    assert_eq!(h.immich.calls("check").len(), 1);
    // A failure is trusted for a while rather than asked again on every Status.
    assert_eq!(h.visual().state, VisualState::Unavailable);
    assert_eq!(h.immich.calls("check").len(), 1);

    // Changing the endpoint asks again.
    h.immich.set_down(false);
    h.immich(ImmichUpdate { endpoint: Some("http://127.0.0.1:3004".into()), ..Default::default() });
    assert_eq!(h.visual().state, VisualState::Available);
    assert_eq!(h.immich.calls("check").len(), 2);
}

#[test]
fn with_visual_search_off_immich_is_never_called() {
    let mut h = Harness::new();
    h.index_image("cat", "Al <al@example.com>");
    h.settle();

    assert_error(h.visual_search_with("cat", SearchFilters::default()), ErrorCode::VisualUnavailable);
    let visual = h.visual();
    assert_eq!(visual.state, VisualState::Disabled);
    assert_eq!((visual.embedded, visual.images), (0, 1));
    assert!(h.immich.0.lock().unwrap().calls.is_empty());
    assert_eq!(h.text_search("cat").len(), 1);
}

#[test]
fn a_failed_text_extraction_still_embeds_the_image() {
    let mut h = Harness::enabled();
    h.index_image("fail cat", "Al <al@example.com>");
    h.settle();
    assert_eq!(h.status().0.failed, 1);
    assert_eq!(h.visual().embedded, 1);
}

#[test]
fn visual_search_uses_only_embeddings_from_the_current_model() {
    let mut h = Harness::enabled();
    h.index_image("cat", "Al <al@example.com>");
    h.settle();
    h.immich(ImmichUpdate { model: Some("ViT-B-32__openai".into()), ..Default::default() });
    // Until they are rebuilt (see tests/rebuild.rs), the old model's embeddings don't count.
    assert!(h.visual_search("cat").is_empty());
    let visual = h.visual();
    assert_eq!((visual.model.as_str(), visual.embedded, visual.images), ("ViT-B-32__openai", 0, 1));
    assert_eq!(h.immich.calls("text").last().unwrap().1, "ViT-B-32__openai");
}

#[test]
fn re_extracting_an_image_keeps_its_embedding_without_asking_immich_again() {
    let mut h = Harness::enabled();
    let mut bytes = PNG.to_vec();
    bytes.extend_from_slice(b"cat");
    h.index(&bytes, "cat.png", "Al <al@example.com>");
    h.settle();
    h.upload(&bytes, true);
    h.settle();
    assert_eq!(h.immich.calls("image").len(), 1);
    assert_eq!(h.visual_search("cat"), ["cat.png"]);
}

#[test]
fn an_empty_description_is_a_bad_request() {
    let h = Harness::enabled();
    assert_error(h.visual_search_with("  ", SearchFilters::default()), ErrorCode::BadRequest);
}

#[test]
fn the_add_ons_json_for_visual_search_and_immich_settings_is_understood() {
    let mut h = Harness::new();
    let update: Request = serde_json::from_str(
        r#"{"op":"update_settings","immich":{"enabled":true,"endpoint":"http://127.0.0.1:3003","model":"ViT-B-16-SigLIP2__webli"}}"#,
    )
    .unwrap();
    h.request(update);
    h.index_image("cat", "Al <al@example.com>");
    h.settle();

    let search: Request = serde_json::from_str(r#"{"op":"visual_search","description":"cat","filters":{},"offset":0,"limit":20}"#).unwrap();
    let reply = serde_json::to_value(h.request(search)).unwrap();
    assert_eq!(reply["result"], "visual_results");
    assert_eq!(reply["results"][0]["filename"], "cat.png");
    assert_eq!(reply["results"][0]["score"], 1.0);

    let status = serde_json::to_value(h.request(Request::Status)).unwrap();
    assert_eq!(status["visual"]["state"], "available");

    let off = serde_json::to_value(Harness::new().visual_search_with("cat", SearchFilters::default())).unwrap();
    assert_eq!((off["result"].as_str(), off["code"].as_str()), (Some("error"), Some("visual_unavailable")));
}

#[test]
fn re_extracting_with_visual_search_off_or_immich_down_keeps_the_embedding() {
    let mut h = Harness::enabled();
    let mut bytes = PNG.to_vec();
    bytes.extend_from_slice(b"cat");
    h.index(&bytes, "cat.png", "Al <al@example.com>");
    h.settle();

    h.immich(ImmichUpdate { enabled: Some(false), ..Default::default() });
    h.upload(&bytes, true);
    h.settle();
    h.immich(ImmichUpdate { enabled: Some(true), ..Default::default() });
    assert_eq!(h.visual().embedded, 1);
    assert_eq!(h.visual_search("cat"), ["cat.png"]);
}

#[test]
fn an_image_blob_left_with_no_sightings_loses_its_embedding_too() {
    let mut h = Harness::enabled();
    h.index_image("cat", "Al <al@example.com>");
    h.index_image("dog", "Al <al@example.com>");
    h.settle();
    let mut cat = PNG.to_vec();
    cat.extend_from_slice(b"cat");

    let reply = h.request(Request::RemoveLocation(dochound_protocol::RemoveLocation {
        account: Account { key: "al@example.com/imap".into(), id_hint: None },
        message_id: format!("{}@example.com", &sha256(&cat)[..12]),
        folder: "INBOX".into(),
    }));

    assert_eq!(reply, Reply::LocationRemoved { locations: 1, sightings: 1, blobs: 1 });
    assert_eq!(h.visual_search("cat"), vec!["dog.png"]);
    let visual = h.visual();
    assert_eq!((visual.embedded, visual.images), (1, 1));
}
