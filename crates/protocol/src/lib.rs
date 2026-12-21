//! The DocHound request protocol, shared by the shim and the daemon.
//!
//! Every message is UTF-8 JSON. On the wire (Native Messaging on stdin/stdout,
//! and the daemon's Unix socket) each message is preceded by its length as a
//! `u32` in native byte order; see [`framing`].
//!
//! A request is `{"id": <n>, "op": "<operation>", ...fields}` and its reply is
//! `{"id": <n>, "result": "<kind>", ...fields}`. A failure is a reply with
//! `"result": "error"`.

use serde::{Deserialize, Serialize};

pub mod framing;
pub mod paths;

/// The Thunderbird add-on ID. The shim refuses any other caller, and the
/// native host manifest lists only this ID in `allowed_extensions`.
pub const ADDON_ID: &str = "dochound@albal.github.io";

/// The native host name the add-on passes to `runtime.connectNative`.
pub const NATIVE_HOST_NAME: &str = "dochound";

/// Size of one raw chunk of Blob bytes sent by the add-on (before base64).
pub const CHUNK_SIZE: usize = 512 * 1024;

/// A request with its correlation id.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Envelope<T> {
    pub id: u64,
    #[serde(flatten)]
    pub body: T,
}

/// A request the daemon understands.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "op", rename_all = "snake_case")]
pub enum Request {
    CheckBlob(CheckBlob),
    RecordSighting(RecordSighting),
    UploadBlob(UploadBlob),
    RemoveLocation(RemoveLocation),
    TextSearch(TextSearch),
    VisualSearch(VisualSearch),
    ListSightings(ListSightings),
    /// Settings: replies with the current [`Settings`].
    GetSettings,
    /// Settings: changes the fields given and replies with the result.
    UpdateSettings(SettingsUpdate),
    /// Status: Job counts by state, whether the queue is paused, and the
    /// most recent failed Jobs with their errors.
    Status,
}

/// The daemon's settings, stored in the Index.
///
/// Later tickets add their own fields here (concurrency, size limit, file
/// types, Immich endpoint); give each a serde default so stored settings
/// from older versions still load.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct Settings {
    /// Tesseract language codes used for OCR, such as `eng` and `deu`.
    pub ocr_languages: Vec<String>,
    /// A PDF with fewer non-whitespace characters per page than this in its
    /// own text is OCR'd.
    pub text_density_threshold: u32,
    /// The longest one Job may run, OCR included, in seconds.
    pub job_timeout_secs: u64,
    /// PDFs with more pages than this are not OCR'd; their Job fails.
    pub ocr_page_cap: u32,
    /// How many Jobs run at once. ocrmypdf runs with `--jobs 1`, so this is
    /// what limits the CPU indexing takes.
    pub concurrency: u32,
    /// When true no new Job starts; Jobs already extracting finish.
    pub paused: bool,
    /// The local Immich machine-learning service used for Visual Search.
    pub immich: ImmichSettings,
}

impl Default for Settings {
    fn default() -> Self {
        Settings {
            ocr_languages: vec!["eng".into()],
            text_density_threshold: 50,
            job_timeout_secs: 600,
            ocr_page_cap: 200,
            concurrency: 2,
            paused: false,
            immich: ImmichSettings::default(),
        }
    }
}

/// Where Visual Search gets its embeddings: a local Immich ML service.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct ImmichSettings {
    /// Visual Search is off until the user switches it on.
    pub enabled: bool,
    /// Base URL of the Immich ML service. Only a loopback address is
    /// accepted: `http://127.0.0.1:3003`, `http://[::1]:3003` or
    /// `http://localhost:3003`.
    pub endpoint: String,
    /// The CLIP model Immich runs, such as `ViT-B-16-SigLIP2__webli`. Immich
    /// ML loads whichever model each request names, so use the one your
    /// Immich server is set to and it is already downloaded.
    pub model: String,
}

/// Immich's default for new installs; older installs keep `ViT-B-32__openai`.
pub const DEFAULT_IMMICH_MODEL: &str = "ViT-B-16-SigLIP2__webli";

/// Immich ML listens on port 3003 by default.
pub const DEFAULT_IMMICH_ENDPOINT: &str = "http://127.0.0.1:3003";

impl Default for ImmichSettings {
    fn default() -> Self {
        ImmichSettings {
            enabled: false,
            endpoint: DEFAULT_IMMICH_ENDPOINT.into(),
            model: DEFAULT_IMMICH_MODEL.into(),
        }
    }
}

/// The Immich settings to change; fields left out keep their value.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct ImmichUpdate {
    pub enabled: Option<bool>,
    pub endpoint: Option<String>,
    pub model: Option<String>,
}

/// The settings to change; fields left out keep their value.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct SettingsUpdate {
    pub ocr_languages: Option<Vec<String>>,
    pub text_density_threshold: Option<u32>,
    pub job_timeout_secs: Option<u64>,
    pub ocr_page_cap: Option<u32>,
    pub concurrency: Option<u32>,
    pub paused: Option<bool>,
    pub immich: Option<ImmichUpdate>,
}

/// An Account as the add-on identifies it.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Account {
    /// Identity email address plus account type, e.g. `al@example.com/imap`.
    pub key: String,
    /// Thunderbird's `account.id` (e.g. `account3`). Differs between profiles,
    /// so it is only a hint for finding the account again.
    #[serde(default)]
    pub id_hint: Option<String>,
}

/// Check Blob: does the daemon already have this Blob's bytes? The add-on
/// asks before sending any bytes (ADR-0001) and uploads only when the reply
/// says `known: false`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct CheckBlob {
    /// SHA-256 of the Attachment bytes, lowercase hex.
    pub hash: String,
}

/// Record Sighting: one Attachment seen in one message of one Account.
/// A Sighting that already exists gains the Location.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct RecordSighting {
    pub account: Account,
    pub message_id: String,
    #[serde(default)]
    pub synthetic: bool,
    pub part_name: String,
    /// SHA-256 of the Attachment bytes, lowercase hex. `None` for a Skipped
    /// Sighting whose bytes were never hashed.
    #[serde(default)]
    pub hash: Option<String>,
    pub filename: String,
    #[serde(default)]
    pub subject: String,
    #[serde(default)]
    pub author: String,
    /// Message date in milliseconds since the Unix epoch.
    #[serde(default)]
    pub date: i64,
    /// Folder path of the Location.
    pub folder: String,
}

/// Remove Location: the message is no longer in this folder. Every Sighting
/// of the message (one per part) loses the Location, and a Sighting with no
/// Locations left is deleted. A Location nobody has is not an error.
///
/// The rest of the clean-up cascade (deleting a Blob with no Sightings left,
/// with its text) comes with ticket #9; until then such a Blob is simply
/// never a search result.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct RemoveLocation {
    pub account: Account,
    pub message_id: String,
    /// Folder path of the Location, as recorded by Record Sighting.
    pub folder: String,
}

/// Upload Blob as the daemon receives it: the shim has already written the
/// chunks to a staging file. The daemon checks the hash and queues a Job,
/// replying `queued`. The staging file is kept while the Job is queued or
/// extracting and deleted as soon as it ends, indexed or failed; bytes the
/// daemon does not need (the Blob is already queued, extracting or indexed)
/// are deleted at once.
///
/// This is also how a Job is retried or a Blob re-extracted (the spec's
/// "Retry Job / Re-extract Blob"): the daemon keeps no bytes after a Job, so
/// the add-on fetches the Attachment again through one of the Blob's
/// Sightings and uploads it. Uploading a failed Blob retries its Job;
/// uploading with `force_ocr` re-extracts a Blob in any state but
/// `extracting`, and replaces its text once the new Job succeeds.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct UploadBlob {
    pub hash: String,
    #[serde(default)]
    pub mime: String,
    /// File name (no directories) inside the staging directory.
    pub staging: String,
    /// Run the Job with forced OCR (`ocrmypdf --force-ocr`), ignoring any
    /// text the PDF has.
    #[serde(default)]
    pub force_ocr: bool,
}

/// One chunk of Upload Blob as the add-on sends it to the shim.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct UploadChunk {
    pub hash: String,
    #[serde(default)]
    pub mime: String,
    /// Byte offset of this chunk in the Blob.
    pub offset: u64,
    /// Base64 of the raw chunk bytes.
    pub data: String,
    /// True on the last chunk; the upload is then complete.
    pub done: bool,
    /// Passed on to [`UploadBlob::force_ocr`]; read from the last chunk.
    #[serde(default)]
    pub force_ocr: bool,
}

/// Text Search over extracted text and filenames.
///
/// `query` is FTS5 syntax: terms are ANDed, `AND`/`OR`/`NOT` (uppercase)
/// combine them and `"..."` is a phrase. A query that is not valid FTS5 is
/// searched as one phrase. Results come one per Blob, a page at a time.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct TextSearch {
    pub query: String,
    #[serde(default)]
    pub filters: SearchFilters,
    /// Where the page starts: 0, or the previous reply's `next_offset`.
    #[serde(default)]
    pub offset: u32,
    /// Most results in the page. The daemon may return fewer to keep the
    /// reply small, and says where to carry on in `next_offset`.
    #[serde(default = "default_limit")]
    pub limit: u32,
}

impl Default for TextSearch {
    fn default() -> Self {
        TextSearch {
            query: String::new(),
            filters: SearchFilters::default(),
            offset: 0,
            limit: default_limit(),
        }
    }
}

fn default_limit() -> u32 {
    20
}

/// Filters on Sightings. A Blob is a result only if at least one of its
/// Sightings passes every filter that is set. Unset filters pass everything.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct SearchFilters {
    /// Case-insensitive text the sender (`author`) must contain.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub sender: Option<String>,
    /// Earliest message date, inclusive, in ms since the Unix epoch.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub date_from: Option<i64>,
    /// Latest message date, exclusive, in ms since the Unix epoch.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub date_to: Option<i64>,
    /// Filename extensions without the dot, e.g. `["pdf"]` or
    /// `["png", "jpg", "jpeg"]`. Case-insensitive; empty means any type.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub file_types: Vec<String>,
    /// Account key, e.g. `al@example.com/imap`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub account: Option<String>,
    /// Folder path one of the Sighting's Locations must be, e.g. `/INBOX`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub folder: Option<String>,
}

/// Visual Search: image Blobs ranked by cosine similarity between their
/// image embedding and the text embedding of `description`, best first.
/// Only embeddings from the model in the settings count. It is a separate
/// mode from Text Search, with its own ranking: Blobs that are not images,
/// or have no embedding, are never results.
///
/// Fails with [`ErrorCode::VisualUnavailable`] when Visual Search is off or
/// Immich cannot be reached.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct VisualSearch {
    pub description: String,
    #[serde(default)]
    pub filters: SearchFilters,
    #[serde(default)]
    pub offset: u32,
    #[serde(default = "default_limit")]
    pub limit: u32,
}

impl Default for VisualSearch {
    fn default() -> Self {
        VisualSearch {
            description: String::new(),
            filters: SearchFilters::default(),
            offset: 0,
            limit: default_limit(),
        }
    }
}

/// List Sightings: the Sightings of one Blob that pass the filters, newest
/// first, a page at a time. The first is the one a search result shows, so
/// "also in N other messages" lists from `offset: 1`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ListSightings {
    pub hash: String,
    #[serde(default)]
    pub filters: SearchFilters,
    #[serde(default)]
    pub offset: u32,
    #[serde(default = "default_limit")]
    pub limit: u32,
}

/// A reply to a request.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "result", rename_all = "snake_case")]
pub enum Reply {
    /// The answer to Check Blob. `known` is true when the daemon has the
    /// Blob's bytes and its Job is queued, extracting or indexed, so the
    /// add-on need not send them. A Blob whose Job failed is not known: the
    /// add-on sends its bytes again, which retries the Job.
    BlobChecked {
        known: bool,
        /// The Blob's Job state, or `None` when the daemon has never had its bytes.
        job: Option<JobState>,
        /// The error of a failed Job.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        error: Option<String>,
    },
    SightingRecorded {
        /// False when the Sighting already existed (it may have gained a Location).
        created: bool,
    },
    /// Sent by the shim for every chunk but the last.
    ChunkStored,
    BlobUploaded {
        job: JobState,
        #[serde(default)]
        error: Option<String>,
    },
    LocationRemoved {
        /// How many Locations were removed (one per Sighting of the message).
        locations: u32,
        /// How many Sightings were deleted because no Locations were left.
        sightings: u32,
    },
    SearchResults {
        results: Vec<SearchResult>,
        has_more: bool,
        /// The `offset` of the next page, when `has_more`.
        #[serde(default)]
        next_offset: Option<u32>,
    },
    /// The answer to Visual Search.
    VisualResults {
        results: Vec<VisualResult>,
        has_more: bool,
        #[serde(default)]
        next_offset: Option<u32>,
    },
    /// The answer to List Sightings.
    Sightings {
        sightings: Vec<SightingSummary>,
        has_more: bool,
        #[serde(default)]
        next_offset: Option<u32>,
    },
    Settings(Settings),
    Status {
        jobs: JobCounts,
        /// The `paused` setting.
        paused: bool,
        /// The most recently failed Jobs, newest first (at most
        /// [`RECENT_ERRORS`]).
        recent_errors: Vec<JobError>,
        /// Whether Visual Search can be used, and how many images have an
        /// embedding from the current model.
        #[serde(default)]
        visual: VisualStatus,
    },
    Error {
        code: ErrorCode,
        message: String,
    },
}

impl Reply {
    pub fn error(code: ErrorCode, message: impl Into<String>) -> Self {
        Reply::Error {
            code,
            message: message.into(),
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ErrorCode {
    BadRequest,
    HashMismatch,
    Internal,
    Unavailable,
    /// The Blob's Job is extracting; try again once it has finished.
    Busy,
    /// Visual Search is off, or Immich cannot be reached or doesn't reply
    /// as expected. Text Search is unaffected.
    VisualUnavailable,
}

/// Visual Search as Status reports it.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct VisualStatus {
    pub state: VisualState,
    /// The model in the settings: the one Visual Search uses.
    #[serde(default)]
    pub model: String,
    /// Why Visual Search is unavailable.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
    /// Image Blobs with an embedding from `model`.
    #[serde(default)]
    pub embedded: u32,
    /// Every image Blob the daemon has had the bytes of.
    #[serde(default)]
    pub images: u32,
    // Ticket #12 adds the progress of a rebuild after a model change here.
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum VisualState {
    /// Switched off in the settings.
    #[default]
    Disabled,
    Available,
    /// Switched on, but Immich can't be reached or doesn't reply as expected.
    Unavailable,
}

/// How many failed Jobs Status lists.
pub const RECENT_ERRORS: usize = 20;

/// Job counts by state, one Job per Blob.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct JobCounts {
    pub queued: u32,
    pub extracting: u32,
    pub indexed: u32,
    pub failed: u32,
}

/// A failed Job as Status reports it.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct JobError {
    pub hash: String,
    pub error: String,
    /// When the Job failed, in milliseconds since the Unix epoch.
    pub failed_at: i64,
    /// The filename of the newest Sighting, or empty if the Blob has none.
    pub filename: String,
    /// The newest Sighting that still has a Location: where the add-on can
    /// fetch the Attachment again to retry the Job. `None` if there is none.
    pub sighting: Option<SightingSummary>,
}

/// The state of a Blob's Job.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum JobState {
    Queued,
    Extracting,
    Indexed,
    Failed,
}

/// One Text Search result: one per Blob.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct SearchResult {
    pub hash: String,
    pub filename: String,
    /// Extracted text around the match. Matches are wrapped in
    /// [`MATCH_START`] and [`MATCH_END`] so the page can escape the text
    /// before turning them into markup.
    pub snippet: String,
    /// How the text was extracted: `pdftotext`, `ocrmypdf` or `tesseract`.
    pub method: Option<String>,
    /// OCR languages used, such as `eng+deu`; `None` when no OCR ran.
    #[serde(default)]
    pub language: Option<String>,
    /// The newest Sighting of the Blob that passes the filters.
    pub sighting: SightingSummary,
    /// How many other Sightings of the Blob pass the filters.
    pub other_sightings: u32,
}

/// One Visual Search result: one per image Blob.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct VisualResult {
    pub hash: String,
    pub filename: String,
    /// Cosine similarity of the image to the description, from -1 to 1.
    /// Only the order means much: CLIP models score good matches low.
    pub score: f32,
    /// The newest Sighting of the Blob that passes the filters.
    pub sighting: SightingSummary,
    /// How many other Sightings of the Blob pass the filters.
    pub other_sightings: u32,
}

/// The most bytes of JSON results the daemon puts in one reply. Native
/// Messaging closes the connection on a host-to-add-on message over 1 MiB,
/// so pages stay far below that.
pub const MAX_REPLY_RESULTS_BYTES: usize = 256 * 1024;

pub const MATCH_START: char = '\u{2}';
pub const MATCH_END: char = '\u{3}';

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct SightingSummary {
    pub account: Account,
    pub message_id: String,
    /// True when `message_id` is a Synthetic Message-ID: Open Message must
    /// then find the message by a header search.
    pub synthetic: bool,
    /// The Attachment's MIME part name, such as `1.2`: with the Account and
    /// Message-ID, it is how the add-on fetches the bytes again.
    #[serde(default)]
    pub part_name: String,
    /// The Attachment's filename in this message.
    #[serde(default)]
    pub filename: String,
    pub subject: String,
    pub author: String,
    pub date: i64,
    pub folders: Vec<String>,
}

#[cfg(test)]
mod tests {
    #[test]
    fn addon_manifest_uses_the_same_addon_id() {
        let manifest = include_str!("../../../addon/manifest.json");
        assert!(manifest.contains(&format!("\"id\": \"{}\"", super::ADDON_ID)));
    }
}
