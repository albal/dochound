//! The DocHound request protocol, shared by the shim and the daemon.
//!
//! Every message is UTF-8 JSON. On the wire (Native Messaging on stdin/stdout,
//! and the daemon's Unix socket) each message is preceded by its length as a
//! `u32` in native byte order; see [`framing`].
//!
//! A request is `{"id": <n>, "op": "<operation>", ...fields}` and its reply is
//! `{"id": <n>, "result": "<kind>", ...fields}`. A failure is a reply with
//! `"result": "error"`.

use std::collections::BTreeMap;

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
    MoveLocation(MoveLocation),
    ReconcileFolder(ReconcileFolder),
    ReconcileMessage(ReconcileMessage),
    TextSearch(TextSearch),
    VisualSearch(VisualSearch),
    ListSightings(ListSightings),
    EmbeddingsToRebuild(EmbeddingsToRebuild),
    /// Settings: replies with the current [`Settings`].
    GetSettings,
    /// Settings: changes the fields given and replies with the result.
    UpdateSettings(SettingsUpdate),
    /// Status: Job counts by state, whether the queue is paused, the most
    /// recent failed Jobs with their errors, and Skipped Sighting counts by
    /// reason.
    Status,
}

/// The daemon's settings, stored in the Index.
///
/// Later tickets add their own fields here (such as the Immich endpoint);
/// give each a serde default so stored settings from older versions still
/// load.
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
    /// Attachments larger than this many bytes are Skipped Sightings
    /// ([`SkipReason::TooLarge`]); the add-on never reads their bytes.
    pub max_attachment_size: u64,
    /// Filename extensions (lowercase, no dot) of the types to index. Empty
    /// means every type DocHound can extract; types it cannot extract are
    /// never indexed whatever this says.
    pub file_types_allowed: Vec<String>,
    /// Filename extensions never to index, even if allowed. An Attachment
    /// not allowed or denied is a Skipped Sighting
    /// ([`SkipReason::ExcludedFileType`]).
    pub file_types_denied: Vec<String>,
    /// Per-Account opt-ins, by Account key. An Account not listed has every
    /// opt-in off.
    pub accounts: BTreeMap<String, AccountSettings>,
}

/// One Account's opt-ins, all off by default.
///
/// Each opt-in has a serde default, so settings stored before it existed
/// still load.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct AccountSettings {
    /// Index Attachments of S/MIME and PGP encrypted messages. Off, they are
    /// Skipped Sightings ([`SkipReason::Encrypted`]) and never decrypted.
    pub encrypted_mail: bool,
    /// Index new mail as it arrives in this Account, through the same path
    /// (Check Blob and the skip rules) as indexing by hand.
    pub new_mail: bool,
}

/// The opt-ins of one Account to change; fields left out keep their value.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct AccountSettingsUpdate {
    pub encrypted_mail: Option<bool>,
    pub new_mail: Option<bool>,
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
            max_attachment_size: DEFAULT_MAX_ATTACHMENT_SIZE,
            file_types_allowed: Vec::new(),
            file_types_denied: Vec::new(),
            accounts: BTreeMap::new(),
        }
    }
}

/// Where Visual Search gets its embeddings: an Immich ML service, on this
/// machine or the network.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct ImmichSettings {
    /// Visual Search is off until the user switches it on.
    pub enabled: bool,
    /// Base URL of the Immich ML service: plain `http://` to a host name or
    /// IP address, on this machine or the network, such as
    /// `http://127.0.0.1:3003` or `http://immich.lan:3003`.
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
/// The default [`Settings::max_attachment_size`]: 50 MiB.
pub const DEFAULT_MAX_ATTACHMENT_SIZE: u64 = 50 * 1024 * 1024;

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
    pub max_attachment_size: Option<u64>,
    pub file_types_allowed: Option<Vec<String>>,
    pub file_types_denied: Option<Vec<String>>,
    /// Changes to the opt-ins of the Accounts named; Accounts left out keep
    /// theirs.
    pub accounts: Option<BTreeMap<String, AccountSettingsUpdate>>,
}

/// Why a Sighting's bytes were deliberately not sent for extraction.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SkipReason {
    /// From an S/MIME or PGP encrypted message, in an Account not opted in.
    Encrypted,
    /// Larger than [`Settings::max_attachment_size`].
    TooLarge,
    /// A file type not allowed, or denied, by the settings.
    ExcludedFileType,
}

/// Skipped Sightings by reason, as Status reports them.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct SkippedCounts {
    pub encrypted: u32,
    pub too_large: u32,
    pub excluded_file_type: u32,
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
/// A Sighting that already exists gains the Location, and takes the hash or
/// skip reason given: recording a Skipped Sighting again with a hash (after
/// an opt-in, say) makes it an ordinary Sighting, and the other way round.
///
/// Exactly one of `hash` and `skip_reason` is given: a Skipped Sighting has
/// no hash, because its bytes were never read.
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
    /// Set for a Skipped Sighting: why its bytes were not sent.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub skip_reason: Option<SkipReason>,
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
/// of the message (one per part) loses the Location. A Location nobody has
/// is not an error.
///
/// Clean-up cascades: a Sighting with no Locations left is deleted, and a
/// Blob with no Sightings left is deleted with its text. A queued Job of
/// such a Blob is dropped with its staging file; one already extracting
/// finishes, and its outcome is discarded.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct RemoveLocation {
    pub account: Account,
    pub message_id: String,
    /// Folder path of the Location, as recorded by Record Sighting.
    pub folder: String,
}

/// Move Location: the message was moved from one folder to another, maybe
/// in another Account. Every Sighting of the message with the Location
/// `folder` has it replaced by `to_folder`, so a move never creates a
/// duplicate Sighting and needs no bytes. Moved to another Account, the
/// Sightings move there, keeping their details. A message that has no
/// Sighting in `folder` is left alone: it was never indexed there.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct MoveLocation {
    pub account: Account,
    pub message_id: String,
    /// Folder path the message left.
    pub folder: String,
    /// Folder path the message is now in.
    pub to_folder: String,
    /// The Account the message moved to, if not `account`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub to_account: Option<Account>,
}

/// Reconcile folder: these are all the messages now in one folder of one
/// Account. Every Sighting of the Account whose message is not in the list
/// loses the folder as a Location, and clean-up cascades as for
/// [`RemoveLocation`]. The reply lists the Skipped Sightings still in the
/// folder.
///
/// A list with no messages at all, for a folder where the Index has
/// Locations, removes nothing and the reply says `listed_empty`:
/// Thunderbird lists an IMAP folder it has not synced yet as empty.
///
/// A big folder's Message-IDs can be sent in batches, to keep each request
/// small: every batch but the last has `more: true`, and the reply to the
/// first is [`Reply::ReconcileContinues`] with a `session` that the later
/// batches carry. Nothing is removed until the last batch. A session not
/// finished within an hour is forgotten.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ReconcileFolder {
    pub account: Account,
    /// Folder path, as recorded by Record Sighting.
    pub folder: String,
    /// Message-IDs (real or synthetic) of messages in the folder.
    #[serde(default)]
    pub message_ids: Vec<String>,
    /// More batches of Message-IDs follow.
    #[serde(default)]
    pub more: bool,
    /// The session of a reconcile sent in batches, from the reply to its
    /// first batch.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub session: Option<u64>,
}

/// Reconcile message: after indexing a message in a folder, these are all
/// the parts it has Sightings for now. Every other Sighting of the message
/// loses the folder as a Location, and clean-up cascades as for
/// [`RemoveLocation`]; the reply is [`Reply::LocationRemoved`].
///
/// This is how a message that changed shape on a Re-index sheds its old
/// Sightings: after an opt-in to encrypted mail, the Skipped Sighting for
/// the encrypted part gives way to the decrypted Attachments, and after an
/// opt-out the decrypted Attachments give way to it.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ReconcileMessage {
    pub account: Account,
    pub message_id: String,
    /// Folder path the message was indexed in.
    pub folder: String,
    /// Part names of every Attachment the message now has a Sighting for,
    /// skipped or not. Empty when it has none.
    #[serde(default)]
    pub part_names: Vec<String>,
}

/// A Skipped Sighting as Reconcile folder lists it, so the add-on can
/// check it again against the current settings.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct SkippedSighting {
    pub message_id: String,
    pub synthetic: bool,
    pub part_name: String,
    pub filename: String,
    pub skip_reason: SkipReason,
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
    /// Only make the image's embedding from the current model: no text
    /// extraction and no OCR. This is how the add-on rebuilds embeddings
    /// (ADR-0003). The daemon must already have the Blob. It queues the
    /// work behind every ordinary Job and replies [`Reply::EmbeddingQueued`].
    #[serde(default)]
    pub embed_only: bool,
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
    /// Passed on to [`UploadBlob::embed_only`]; read from the last chunk.
    #[serde(default)]
    pub embed_only: bool,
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

/// Embeddings to Rebuild: the image Blobs that need an embedding from the
/// current model, each with a Sighting to fetch it again from, a page at a
/// time in hash order (ADR-0003). A Blob is listed when its embedding is
/// from another model or missing (as for images indexed while Visual
/// Search was off, or Immich was down), unless Immich already failed to
/// embed it with the current model, work for it is already queued, or none
/// of its Sightings has a Location left.
///
/// Blobs drop out of the list as they are embedded, so the add-on pages
/// with `after` (the previous reply's `next_after`) rather than an offset.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct EmbeddingsToRebuild {
    /// List Blobs whose hash sorts after this one; `None` from the start.
    #[serde(default)]
    pub after: Option<String>,
    #[serde(default = "default_limit")]
    pub limit: u32,
}

/// An image Blob to embed again, and where to fetch its bytes.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct RebuildBlob {
    pub hash: String,
    /// The newest Sighting of the Blob that still has a Location.
    pub sighting: SightingSummary,
}

/// A reply to a request.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "result", rename_all = "snake_case")]
pub enum Reply {
    /// The answer to Check Blob. `known` is true when the daemon has had
    /// the Blob's bytes, whatever its Job's state, so the add-on need not
    /// send them. A Blob whose Job failed is known too, so a Re-index or new
    /// mail doesn't re-run it; only the explicit Retry uploads it again,
    /// without asking Check Blob first.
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
        /// How many Blobs were deleted, with their text, because no
        /// Sightings were left.
        #[serde(default)]
        blobs: u32,
    },
    LocationMoved {
        /// How many Sightings moved (one per part of the message).
        sightings: u32,
    },
    /// The reply to a batch of Reconcile folder with `more: true`.
    ReconcileContinues {
        session: u64,
    },
    /// The reply to the last batch of Reconcile folder.
    FolderReconciled {
        /// How many Locations were removed (the folder, from each Sighting
        /// of a message not in it).
        locations: u32,
        sightings: u32,
        blobs: u32,
        /// The Skipped Sightings that have the folder as a Location, by
        /// Message-ID and part name. Kept small: see `has_more_skipped`.
        skipped: Vec<SkippedSighting>,
        /// The folder has more Skipped Sightings than fit in the reply.
        #[serde(default)]
        has_more_skipped: bool,
        /// The folder was listed with no messages although the Index has
        /// Locations in it, as an IMAP folder Thunderbird has not synced yet
        /// is, so nothing was removed.
        #[serde(default)]
        listed_empty: bool,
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
    /// The answer to Embeddings to Rebuild.
    EmbeddingsToRebuild {
        blobs: Vec<RebuildBlob>,
        /// The `after` of the next page; `None` on the last page.
        #[serde(default)]
        next_after: Option<String>,
    },
    /// The answer to an `embed_only` Upload Blob. `queued` is false when
    /// there was nothing to do: the Blob is not an image, already has an
    /// embedding from the current model, or its own Job will make one.
    EmbeddingQueued { queued: bool },
    // Boxed: Settings is much bigger than the other replies.
    Settings(Box<Settings>),
    Status {
        jobs: JobCounts,
        /// The `paused` setting.
        paused: bool,
        /// The most recently failed Jobs, newest first (at most
        /// [`RECENT_ERRORS`]).
        recent_errors: Vec<JobError>,
        /// Whether Visual Search can be used, how many images have an
        /// embedding from the current model, and any rebuild's progress.
        /// Boxed: it is much bigger than the other replies.
        #[serde(default)]
        visual: Box<VisualStatus>,
        /// Skipped Sightings by reason, separate from the Job counts:
        /// skipping is never a Job state.
        #[serde(default)]
        skipped: SkippedCounts,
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
    /// Set while Visual Search is switched on and some image Blobs still
    /// need an embedding from `model` (after a model change, say); shown as
    /// "rebuilding N/M". `None` when there is nothing left to rebuild.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub rebuild: Option<RebuildProgress>,
}

/// The progress of rebuilding image embeddings for the current model.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct RebuildProgress {
    /// N: image Blobs with an embedding from the current model.
    pub done: u32,
    /// M: every image Blob.
    pub total: u32,
    /// Embed-only uploads waiting or running. The add-on waits for these to
    /// finish before sending more, so few image bytes are staged at once.
    pub queued: u32,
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
    /// How many of the `failed` Jobs can never succeed: the Attachment is
    /// not a PDF or image, is empty, or is a password-protected or damaged
    /// PDF or image. Retrying them is pointless.
    #[serde(default)]
    pub failed_permanently: u32,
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
    /// No retry can fix this failure: the same bytes will always fail.
    #[serde(default)]
    pub permanent: bool,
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
    fn settings_stored_before_skips_existed_load_with_defaults() {
        let old = r#"{"ocr_languages":["deu"],"concurrency":4,"paused":true}"#;
        let s: super::Settings = serde_json::from_str(old).unwrap();
        assert_eq!(s.ocr_languages, vec!["deu"]);
        assert_eq!(s.max_attachment_size, super::DEFAULT_MAX_ATTACHMENT_SIZE);
        assert!(s.file_types_allowed.is_empty() && s.file_types_denied.is_empty());
        assert!(s.accounts.is_empty());
    }

    #[test]
    fn a_status_reply_without_skip_counts_reads_as_none_skipped() {
        let json = r#"{"result":"status","jobs":{"queued":0,"extracting":0,"indexed":1,"failed":0},"paused":false,"recent_errors":[]}"#;
        match serde_json::from_str::<super::Reply>(json).unwrap() {
            super::Reply::Status { skipped, .. } => assert_eq!(skipped, super::SkippedCounts::default()),
            other => panic!("{other:?}"),
        }
    }

    #[test]
    fn clean_up_requests_parse_as_the_addon_sends_them() {
        use super::{Envelope, Request};
        let parse = |json: &str| serde_json::from_str::<Envelope<Request>>(json).unwrap().body;
        let account = r#""account":{"key":"al@example.com/imap","id_hint":"account1"}"#;

        match parse(&format!(r#"{{"id":1,"op":"reconcile_folder",{account},"folder":"/INBOX","message_ids":["a@x"],"more":false}}"#)) {
            Request::ReconcileFolder(r) => assert_eq!((r.message_ids, r.more, r.session), (vec!["a@x".to_string()], false, None)),
            other => panic!("{other:?}"),
        }
        match parse(&format!(r#"{{"id":2,"op":"reconcile_message",{account},"message_id":"a@x","folder":"/INBOX","part_names":["1.2"]}}"#)) {
            Request::ReconcileMessage(r) => assert_eq!(r.part_names, vec!["1.2"]),
            other => panic!("{other:?}"),
        }
        match parse(&format!(r#"{{"id":3,"op":"move_location",{account},"message_id":"a@x","folder":"/INBOX","to_folder":"/Archive"}}"#)) {
            Request::MoveLocation(m) => assert_eq!((m.to_folder.as_str(), m.to_account), ("/Archive", None)),
            other => panic!("{other:?}"),
        }
    }

    #[test]
    fn addon_manifest_uses_the_same_addon_id() {
        let manifest = include_str!("../../../addon/manifest.json");
        assert!(manifest.contains(&format!("\"id\": \"{}\"", super::ADDON_ID)));
    }
}
