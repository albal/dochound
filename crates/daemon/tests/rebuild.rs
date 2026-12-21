//! Seam 1, rebuilding image embeddings after a model change: what needs
//! rebuilding, embed-only uploads, their priority, and rebuild progress in
//! Status, through the request protocol.
//!
//! The daemon keeps no image bytes (ADR-0002), so the add-on drives the
//! rebuild (ADR-0003): it lists the image Blobs that need an embedding from
//! the current model, fetches each through its Sighting and uploads it
//! `embed_only`. These tests play the add-on's part.
//!
//! Immich is a fake [`Embedder`] whose model name the test changes. An
//! "image" is PNG magic followed by a label; the fake embeds it as that
//! label's vector, reversed under any model but the default, so a test can
//! tell which model made an embedding. A label starting `bad` is an image
//! Immich cannot embed. Every extraction and every image embedding is
//! logged in order, so a test can see what ran and when.

use std::fs;
use std::path::Path;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use dochound_daemon::extract::{ExtractError, ExtractOptions, Extraction, Extractor};
use dochound_daemon::visual::{Embedder, Target};
use dochound_daemon::Daemon;
use dochound_protocol::paths::Paths;
use dochound_protocol::{
    Account, EmbeddingsToRebuild, ErrorCode, ImmichUpdate, JobCounts, RebuildProgress, RecordSighting,
    RemoveLocation, Reply, Request, SettingsUpdate, UploadBlob, VisualSearch, VisualStatus,
    DEFAULT_IMMICH_MODEL,
};
use sha2::{Digest, Sha256};

const PNG: &[u8] = b"\x89PNG\r\n\x1a\n";
const NEW_MODEL: &str = "ViT-B-32__openai";

fn vector_for(label: &str, model: &str) -> Vec<f32> {
    let mut v = match label {
        "cat" => vec![1.0, 0.0, 0.0],
        "kitten" => vec![0.9, 0.1, 0.0],
        "dog" => vec![0.0, 1.0, 0.0],
        _ => vec![0.3, 0.3, 0.3],
    };
    if model != DEFAULT_IMMICH_MODEL {
        v.reverse();
    }
    v
}

#[derive(Default)]
struct World {
    down: bool,
    /// What ran, in order: `extract <label>` and `embed <label> <model>`.
    log: Vec<String>,
}

#[derive(Default, Clone)]
struct Shared(Arc<Mutex<World>>);

impl Shared {
    fn set_down(&self, down: bool) {
        self.0.lock().unwrap().down = down;
    }

    fn log(&self) -> Vec<String> {
        self.0.lock().unwrap().log.clone()
    }

    fn logged(&self, prefix: &str) -> Vec<String> {
        self.log().into_iter().filter(|l| l.starts_with(prefix)).collect()
    }
}

fn label_of(bytes: &[u8]) -> String {
    String::from_utf8_lossy(bytes.strip_prefix(PNG).unwrap_or(bytes)).into_owned()
}

struct FakeImmich(Shared);

impl Embedder for FakeImmich {
    fn check(&self, _: &Target) -> Result<(), String> {
        if self.0 .0.lock().unwrap().down {
            Err("connection refused".into())
        } else {
            Ok(())
        }
    }

    fn embed_image(&self, target: &Target, image: &[u8]) -> Result<Vec<f32>, String> {
        self.check(target)?;
        let label = label_of(image);
        self.0 .0.lock().unwrap().log.push(format!("embed {label} {}", target.model));
        if label.starts_with("bad") {
            return Err("Immich could not decode the image".into());
        }
        Ok(vector_for(&label, &target.model))
    }

    fn embed_text(&self, target: &Target, text: &str) -> Result<Vec<f32>, String> {
        self.check(target)?;
        Ok(vector_for(text, &target.model))
    }
}

/// "Extracts" the label as text, logging that it ran.
struct LoggingExtractor(Shared);

impl Extractor for LoggingExtractor {
    fn extract(&self, file: &Path, _mime: &str, _opts: &ExtractOptions) -> Result<Extraction, ExtractError> {
        let text = label_of(&fs::read(file).map_err(|e| e.to_string())?);
        self.0 .0.lock().unwrap().log.push(format!("extract {text}"));
        Ok(Extraction { text, method: "fake".into(), language: None })
    }
}

struct Harness {
    _dir: tempfile::TempDir,
    paths: Paths,
    daemon: Daemon,
    world: Shared,
    staged: u32,
}

impl Harness {
    /// A daemon with Visual Search switched on with the default model.
    fn new() -> Self {
        let dir = tempfile::tempdir().unwrap();
        let paths = Paths::in_dir(dir.path().join("dochound"));
        let world = Shared::default();
        let daemon = Self::open(&paths, &world);
        let h = Harness { _dir: dir, paths, daemon, world, staged: 0 };
        h.immich(ImmichUpdate { enabled: Some(true), ..Default::default() });
        h
    }

    fn open(paths: &Paths, world: &Shared) -> Daemon {
        Daemon::with_parts(paths, Box::new(LoggingExtractor(world.clone())), Box::new(FakeImmich(world.clone())))
            .unwrap()
    }

    /// Opens the same Index with a new daemon, as after a restart.
    fn restart(&mut self) {
        self.daemon = Self::open(&self.paths, &self.world);
    }

    fn request(&self, request: Request) -> Reply {
        self.daemon.handle(request)
    }

    fn immich(&self, update: ImmichUpdate) -> Reply {
        self.request(Request::UpdateSettings(SettingsUpdate { immich: Some(update), ..Default::default() }))
    }

    fn change_model(&self, model: &str) {
        self.immich(ImmichUpdate { model: Some(model.into()), ..Default::default() });
    }

    fn pause(&self, paused: bool) {
        self.request(Request::UpdateSettings(SettingsUpdate { paused: Some(paused), ..Default::default() }));
    }

    /// Indexes an image whose picture is `label`, as the add-on would.
    fn index_image(&mut self, label: &str) {
        let bytes = image(label);
        self.request(Request::RecordSighting(RecordSighting {
            account: Account { key: "al@example.com/imap".into(), id_hint: None },
            message_id: format!("{label}@example.com"),
            synthetic: false,
            part_name: "1.2".into(),
            hash: Some(sha256(&bytes)),
            filename: format!("{label}.png"),
            subject: "Photos".into(),
            author: "Al <al@example.com>".into(),
            date: 1_745_000_000_000,
            folder: "INBOX".into(),
            skip_reason: None,
        }));
        let reply = self.upload(&bytes, false);
        assert!(matches!(reply, Reply::BlobUploaded { .. }), "upload failed: {reply:?}");
    }

    fn upload(&mut self, bytes: &[u8], embed_only: bool) -> Reply {
        self.staged += 1;
        let staging = format!("upload-{}", self.staged);
        fs::create_dir_all(&self.paths.staging_dir).unwrap();
        fs::write(self.paths.staging_dir.join(&staging), bytes).unwrap();
        self.request(Request::UploadBlob(UploadBlob {
            hash: sha256(bytes),
            mime: "image/png".into(),
            staging,
            force_ocr: false,
            embed_only,
        }))
    }

    /// Uploads an image `embed_only`, as the rebuild does.
    fn embed(&mut self, label: &str) -> Reply {
        self.upload(&image(label), true)
    }

    /// One page of the image Blobs to rebuild: (filename, hash) each.
    fn to_rebuild_page(&self, after: Option<String>, limit: u32) -> (Vec<(String, String)>, Option<String>) {
        match self.request(Request::EmbeddingsToRebuild(EmbeddingsToRebuild { after, limit })) {
            Reply::EmbeddingsToRebuild { blobs, next_after } => {
                (blobs.into_iter().map(|b| (b.sighting.filename, b.hash)).collect(), next_after)
            }
            other => panic!("expected embeddings to rebuild, got {other:?}"),
        }
    }

    /// The filenames of every image Blob to rebuild, sorted.
    fn to_rebuild(&self) -> Vec<String> {
        let mut names: Vec<_> = self.to_rebuild_page(None, 100).0.into_iter().map(|(n, _)| n).collect();
        names.sort();
        names
    }

    fn status(&self) -> (JobCounts, VisualStatus) {
        match self.request(Request::Status) {
            Reply::Status { jobs, visual, .. } => (jobs, *visual),
            other => panic!("expected status, got {other:?}"),
        }
    }

    fn rebuild(&self) -> Option<RebuildProgress> {
        self.status().1.rebuild
    }

    /// Waits until no Job and no embed-only work is left to run.
    fn settle(&self) {
        let deadline = Instant::now() + Duration::from_secs(5);
        while !self.daemon.is_idle() {
            assert!(Instant::now() < deadline, "still busy: {:?}", self.status());
            std::thread::sleep(Duration::from_millis(5));
        }
    }

    fn visual_search(&self, description: &str) -> Vec<String> {
        match self.request(Request::VisualSearch(VisualSearch { description: description.into(), ..Default::default() })) {
            Reply::VisualResults { results, .. } => results.into_iter().map(|r| r.filename).collect(),
            other => panic!("expected visual results, got {other:?}"),
        }
    }

    fn staging_files(&self) -> usize {
        fs::read_dir(&self.paths.staging_dir).map(|d| d.count()).unwrap_or(0)
    }
}

fn image(label: &str) -> Vec<u8> {
    let mut bytes = PNG.to_vec();
    bytes.extend_from_slice(label.as_bytes());
    bytes
}

fn sha256(bytes: &[u8]) -> String {
    hex::encode(Sha256::digest(bytes))
}

fn progress(done: u32, total: u32) -> Option<RebuildProgress> {
    Some(RebuildProgress { done, total, queued: 0 })
}

#[test]
fn with_every_image_embedded_by_the_current_model_there_is_nothing_to_rebuild() {
    let mut h = Harness::new();
    h.index_image("cat");
    h.index_image("dog");
    h.settle();
    assert!(h.to_rebuild().is_empty());
    assert_eq!(h.rebuild(), None);
}

#[test]
fn a_model_change_lists_every_image_blob_to_rebuild_with_a_sighting_to_fetch_it_from() {
    let mut h = Harness::new();
    h.index_image("cat");
    h.index_image("dog");
    h.settle();

    h.change_model(NEW_MODEL);

    assert_eq!(h.to_rebuild(), ["cat.png", "dog.png"]);
    match h.request(Request::EmbeddingsToRebuild(EmbeddingsToRebuild { after: None, limit: 1 })) {
        Reply::EmbeddingsToRebuild { blobs, next_after } => {
            let s = &blobs[0].sighting;
            assert_eq!((s.account.key.as_str(), s.part_name.as_str()), ("al@example.com/imap", "1.2"));
            assert_eq!(s.folders, ["INBOX"]);
            assert_eq!(next_after.as_deref(), Some(blobs[0].hash.as_str()));
        }
        other => panic!("expected embeddings to rebuild, got {other:?}"),
    }
    assert_eq!(h.rebuild(), progress(0, 2));
}

#[test]
fn an_embed_only_upload_embeds_with_the_new_model_and_runs_no_extractor() {
    let mut h = Harness::new();
    h.index_image("cat");
    h.settle();
    h.change_model(NEW_MODEL);

    assert_eq!(h.embed("cat"), Reply::EmbeddingQueued { queued: true });
    h.settle();

    assert_eq!(h.world.logged("extract"), ["extract cat"], "only the first Job extracted text");
    assert_eq!(h.world.logged("embed"), [format!("embed cat {DEFAULT_IMMICH_MODEL}"), format!("embed cat {NEW_MODEL}")]);
    assert!(h.to_rebuild().is_empty());
    assert_eq!(h.rebuild(), None);
    let (jobs, visual) = h.status();
    assert_eq!((jobs.indexed, jobs.queued, jobs.extracting), (1, 0, 0), "embed-only work is not a Job");
    assert_eq!((visual.embedded, visual.images), (1, 1));
    assert_eq!(h.staging_files(), 0, "the image's bytes are deleted once embedded");
}

#[test]
fn status_shows_rebuild_progress_until_every_image_is_rebuilt() {
    let mut h = Harness::new();
    for label in ["cat", "dog", "kitten"] {
        h.index_image(label);
    }
    h.settle();
    h.change_model(NEW_MODEL);
    assert_eq!(h.rebuild(), progress(0, 3));

    h.embed("dog");
    h.settle();
    assert_eq!(h.rebuild(), progress(1, 3));
    h.embed("cat");
    h.embed("kitten");
    h.settle();
    assert_eq!(h.rebuild(), None, "progress clears once the rebuild is done");
}

#[test]
fn status_counts_embed_only_uploads_still_waiting() {
    let mut h = Harness::new();
    h.index_image("cat");
    h.index_image("dog");
    h.settle();
    h.change_model(NEW_MODEL);
    h.pause(true);
    h.embed("cat");

    assert_eq!(h.rebuild(), Some(RebuildProgress { done: 0, total: 2, queued: 1 }));
    // Work already queued is not listed again.
    assert_eq!(h.to_rebuild(), ["dog.png"]);
    h.pause(false);
    h.settle();
    assert_eq!(h.rebuild(), progress(1, 2));
}

#[test]
fn during_a_rebuild_visual_search_ranks_only_embeddings_from_the_new_model() {
    let mut h = Harness::new();
    h.index_image("cat");
    h.index_image("kitten");
    h.index_image("dog");
    h.settle();
    assert_eq!(h.visual_search("cat")[0], "cat.png");
    h.change_model(NEW_MODEL);
    assert!(h.visual_search("cat").is_empty());

    h.embed("kitten");
    h.settle();
    assert_eq!(h.visual_search("cat"), ["kitten.png"]);
    h.embed("cat");
    h.embed("dog");
    h.settle();
    assert_eq!(h.visual_search("cat"), ["cat.png", "kitten.png", "dog.png"]);
}

#[test]
fn embed_only_work_waits_behind_every_ordinary_job() {
    let mut h = Harness::new();
    h.index_image("cat");
    h.settle();
    h.change_model(NEW_MODEL);
    h.request(Request::UpdateSettings(SettingsUpdate { concurrency: Some(1), paused: Some(true), ..Default::default() }));

    h.embed("cat");
    h.index_image("dog");
    h.index_image("kitten");
    h.pause(false);
    h.settle();

    let log = h.world.log();
    let after_first = &log[2..];
    assert_eq!(
        after_first,
        [
            "extract dog".to_string(),
            format!("embed dog {NEW_MODEL}"),
            "extract kitten".into(),
            format!("embed kitten {NEW_MODEL}"),
            format!("embed cat {NEW_MODEL}"),
        ],
        "the rebuild's upload, though first, ran last"
    );
}

#[test]
fn images_indexed_while_visual_search_was_off_are_filled_in_the_same_way() {
    let mut h = Harness::new();
    h.immich(ImmichUpdate { enabled: Some(false), ..Default::default() });
    h.index_image("cat");
    h.settle();
    assert_eq!(h.rebuild(), None, "nothing is rebuilt while Visual Search is off");

    h.immich(ImmichUpdate { enabled: Some(true), ..Default::default() });
    assert_eq!(h.to_rebuild(), ["cat.png"]);
    assert_eq!(h.rebuild(), progress(0, 1));
    h.embed("cat");
    h.settle();
    assert_eq!(h.rebuild(), None);
    assert_eq!(h.visual_search("cat"), ["cat.png"]);
}

#[test]
fn images_indexed_while_immich_was_down_are_listed_once_it_is_back() {
    let mut h = Harness::new();
    h.world.set_down(true);
    h.index_image("cat");
    h.settle();
    h.world.set_down(false);
    assert_eq!(h.to_rebuild(), ["cat.png"]);

    // A rebuild upload that meets Immich down leaves the image to do.
    h.world.set_down(true);
    h.embed("cat");
    h.settle();
    assert_eq!(h.to_rebuild(), ["cat.png"]);
    assert_eq!(h.rebuild(), progress(0, 1));
}

#[test]
fn an_image_immich_cannot_embed_is_not_asked_for_again_with_that_model() {
    let mut h = Harness::new();
    h.index_image("bad photo");
    h.index_image("cat");
    h.settle();
    assert_eq!(h.to_rebuild(), Vec::<String>::new());
    assert_eq!(h.rebuild(), None, "nothing more can be done for it");

    // A new model may manage it.
    h.change_model(NEW_MODEL);
    assert_eq!(h.to_rebuild(), ["bad photo.png", "cat.png"]);
    h.embed("bad photo");
    h.embed("cat");
    h.settle();
    assert!(h.to_rebuild().is_empty());
    assert_eq!(h.rebuild(), None, "the rebuild is done though one image has no embedding");
    assert_eq!(h.status().1.embedded, 1);
}

#[test]
fn an_image_whose_sightings_have_no_location_left_is_cleaned_up_so_is_not_listed() {
    let mut h = Harness::new();
    h.index_image("cat");
    h.index_image("dog");
    h.settle();
    h.request(Request::RemoveLocation(RemoveLocation {
        account: Account { key: "al@example.com/imap".into(), id_hint: None },
        message_id: "dog@example.com".into(),
        folder: "INBOX".into(),
    }));
    h.change_model(NEW_MODEL);
    assert_eq!(h.to_rebuild(), ["cat.png"]);
    assert_eq!(h.rebuild(), progress(0, 1), "the dog went with its last Sighting");
    h.embed("cat");
    h.settle();
    assert_eq!(h.rebuild(), None);
}

#[test]
fn the_list_pages_by_hash_so_blobs_embedded_meanwhile_do_not_shift_it() {
    let mut h = Harness::new();
    let labels = ["a", "b", "c", "d", "e"];
    for label in labels {
        h.index_image(label);
    }
    h.settle();
    h.change_model(NEW_MODEL);

    let mut seen = Vec::new();
    let mut after = None;
    loop {
        let (page, next) = h.to_rebuild_page(after, 2);
        assert!(page.len() <= 2);
        for (name, _) in &page {
            h.embed(name.trim_end_matches(".png"));
            seen.push(name.clone());
        }
        h.settle();
        match next {
            Some(n) => after = Some(n),
            None => break,
        }
    }
    seen.sort();
    assert_eq!(seen, ["a.png", "b.png", "c.png", "d.png", "e.png"]);
    assert_eq!(h.rebuild(), None);
}

#[test]
fn an_image_with_its_own_job_queued_is_left_to_that_job() {
    let mut h = Harness::new();
    h.index_image("cat");
    h.settle();
    h.change_model(NEW_MODEL);
    h.pause(true);
    // Re-extracting queues the image's own Job, which embeds it too.
    let reply = h.upload(&image("cat"), false);
    assert!(matches!(reply, Reply::BlobUploaded { .. }));
    let forced = h.request(Request::UploadBlob(UploadBlob {
        hash: sha256(&image("cat")),
        mime: "image/png".into(),
        staging: {
            fs::write(h.paths.staging_dir.join("forced"), image("cat")).unwrap();
            "forced".into()
        },
        force_ocr: true,
        embed_only: false,
    }));
    assert!(matches!(forced, Reply::BlobUploaded { .. }), "{forced:?}");
    assert!(h.to_rebuild().is_empty());
    assert_eq!(h.embed("cat"), Reply::EmbeddingQueued { queued: false });
    h.pause(false);
    h.settle();
    assert_eq!(h.world.logged("embed").last().unwrap(), &format!("embed cat {NEW_MODEL}"));
    assert_eq!(h.rebuild(), None);
}

#[test]
fn an_embed_only_upload_with_nothing_to_do_keeps_no_bytes() {
    let mut h = Harness::new();
    h.index_image("cat");
    h.settle();

    assert_eq!(h.embed("cat"), Reply::EmbeddingQueued { queued: false }, "already embedded");
    // Not an image.
    let text = b"plain text".to_vec();
    h.request(Request::RecordSighting(RecordSighting {
        account: Account { key: "al@example.com/imap".into(), id_hint: None },
        message_id: "t@example.com".into(),
        synthetic: false,
        part_name: "1.2".into(),
        hash: Some(sha256(&text)),
        filename: "t.txt".into(),
        subject: String::new(),
        author: String::new(),
        date: 0,
        folder: "INBOX".into(),
        skip_reason: None,
    }));
    h.upload(&text, false);
    h.settle();
    assert_eq!(h.upload(&text, true), Reply::EmbeddingQueued { queued: false });
    h.settle();
    assert_eq!(h.staging_files(), 0);
    assert_eq!(h.world.logged("embed").len(), 1);
}

#[test]
fn an_embed_only_upload_is_refused_for_an_unknown_blob_or_with_visual_search_off() {
    let mut h = Harness::new();
    match h.embed("never indexed") {
        Reply::Error { code: ErrorCode::BadRequest, .. } => {}
        other => panic!("expected bad_request, got {other:?}"),
    }
    h.index_image("cat");
    h.settle();
    h.immich(ImmichUpdate { enabled: Some(false), ..Default::default() });
    match h.embed("cat") {
        Reply::Error { code: ErrorCode::VisualUnavailable, .. } => {}
        other => panic!("expected visual_unavailable, got {other:?}"),
    }
    assert_eq!(h.staging_files(), 0);
}

#[test]
fn queued_embed_only_work_survives_a_restart() {
    let mut h = Harness::new();
    h.index_image("cat");
    h.settle();
    h.change_model(NEW_MODEL);
    h.pause(true);
    h.embed("cat");
    h.restart();
    assert_eq!(h.rebuild().map(|r| r.queued), Some(1));
    h.pause(false);
    h.settle();
    assert_eq!(h.rebuild(), None);
    assert_eq!(h.visual_search("cat"), ["cat.png"]);
}

#[test]
fn the_add_ons_json_for_the_rebuild_is_understood() {
    let mut h = Harness::new();
    h.index_image("cat");
    h.settle();
    h.change_model(NEW_MODEL);

    let list: Request = serde_json::from_str(r#"{"op":"embeddings_to_rebuild","after":null,"limit":5}"#).unwrap();
    let reply = serde_json::to_value(h.request(list)).unwrap();
    assert_eq!(reply["result"], "embeddings_to_rebuild");
    assert_eq!(reply["blobs"][0]["sighting"]["filename"], "cat.png");
    assert_eq!(reply["next_after"], serde_json::Value::Null);

    let status = serde_json::to_value(h.request(Request::Status)).unwrap();
    assert_eq!(status["visual"]["rebuild"], serde_json::json!({"done": 0, "total": 1, "queued": 0}));

    let bytes = image("cat");
    fs::write(h.paths.staging_dir.join("x"), &bytes).unwrap();
    let upload: Request = serde_json::from_value(serde_json::json!({
        "op": "upload_blob", "hash": sha256(&bytes), "mime": "image/png", "staging": "x", "embed_only": true,
    }))
    .unwrap();
    assert_eq!(serde_json::to_value(h.request(upload)).unwrap(), serde_json::json!({"result": "embedding_queued", "queued": true}));
    h.settle();
    let status = serde_json::to_value(h.request(Request::Status)).unwrap();
    assert!(status["visual"].get("rebuild").is_none(), "{status}");
}

#[test]
fn an_image_left_with_no_sightings_drops_its_queued_embed_only_work_and_staging_file() {
    let mut h = Harness::new();
    h.index_image("cat");
    h.index_image("dog");
    h.settle();
    h.change_model(NEW_MODEL);
    h.pause(true);
    h.embed("dog");
    assert_eq!(h.staging_files(), 1);

    let reply = h.request(Request::RemoveLocation(RemoveLocation {
        account: Account { key: "al@example.com/imap".into(), id_hint: None },
        message_id: "dog@example.com".into(),
        folder: "INBOX".into(),
    }));

    assert_eq!(reply, Reply::LocationRemoved { locations: 1, sightings: 1, blobs: 1 });
    assert_eq!(h.staging_files(), 0, "no plaintext copy is left behind");
    assert_eq!(h.rebuild(), Some(RebuildProgress { done: 0, total: 1, queued: 0 }));
    h.pause(false);
    h.settle();
    assert_eq!(h.to_rebuild(), ["cat.png"]);
}
