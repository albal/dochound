# PRD: DocHound (In-Thunderbird Attachment OCR & Visual Indexer)

## 1. Overview & Goals

Build a **100% local, zero-cloud** Thunderbird add-on paired with a Rust background daemon that indexes Gmail/IMAP attachments **without exporting mailboxes**, runs OCR via `ocrmypdf`/Tesseract, stores searchable text in **SQLite FTS5**, optionally computes visual embeddings via the **Immich ML engine**, and surfaces both **indexing controls and search** directly inside Thunderbird.

### Non-Goals (v1)

* Bulk-exporting emails to `.mbox`, `.eml`, or external mail archives.
* Cloud OCR, external telemetry, or remote LLM APIs.
* Replacing Thunderbird's native header/body search (this complements it for attachment contents and image semantics).

---

## 2. Target Platforms & Phasing

* **Phase 1 (v1 — Linux first):** Ubuntu/Fedora/Debian-class desktops, XDG paths, systemd user service (optional), native `ocrmypdf` + `tesseract`.
* **Phase 2 (v1.x — macOS & Windows):** Abstracted paths, service managers (`launchd`, Windows Service / background worker), binary discovery, and process-lifecycle handling.

---

## 3. System Architecture

```text
+---------------------------------------------------------------+
| Thunderbird (MailExtension / Manifest V3)                     |
|  - Search Tab / Sidebar UI + Folder/Message Action Triggers   |
|  - messages.listAttachments() / getAttachmentFile()           |
|  - runtime.connectNative() (JSON + length-prefixed framing)   |
+-------------------------------+-------------------------------+
                                | stdio / lal IPC
                                v
+---------------------------------------------------------------+
| Native Messaging Shim (Rust)                                  |
|  - Validates extension ID, forwards to lal daemon sket    |
+-------------------------------+-------------------------------+
                                | Unix socket / Named Pipe / Loopback
                                v
+---------------------------------------------------------------+
| DocHound Daemon (Rust)                                    |
|  - Job Queue & SHA-256 Deduplication                          |
|  - Fast PDF text check -> ocrmypdf / tesseract pipeline       |
|  - SQLite + FTS5 (text, snippets, metadata, message pointers) |
|  - Optional Immich ML Client (http://127.0.0.1:3003/predict)   |
+---------------------------------------------------------------+

```

### Why this handover avoids exporting mail

Thunderbird's MailExtension `messages` API exposes `listAttachments()` and `getAttachmentFile()` (returning a `File` blob, including decrypted S/MIME/PGP parts at read time). The add-on streams/hands off only **candidate attachments + lightweight message coordinates** (account/folder ID, RFC `Message-ID` header where available, Thunderbird `messageId` as best-effort hint, subject, sender, date) to the Rust daemon over **Native Messaging**.

---

## 4. Functional Requirements

### 4.1 In-Thunderbird UX

* **Index Controls:**
* Trigger indexing on: selected message(s), selected folder (e.g., Gmail `All Mail` / labels), or new incoming mail (`messages.onNewMailReceived`, opt-in).
* Pause/resume, concurrency limit, max attachment size, MIME allowlist/denylist.
* Status badge/tab showing queued, OCR'ing, indexed, skipped, and error counts.


* **Search & Triage UI (inside a Thunderbird tab):**
* Full-text query box with FTS5 syntax (`AND`/`OR`/phrases) and filters: sender, date range, file type, account/folder.
* **Visual/Semantic Image Search (when Immich ML is enabled):** natural-language image queries (e.g., *"receipt on wooden table"*, *"parking sign"*) ranked by cosine similarity.
* Result cards showing filename, OCR snippet, confidence/OCR engine used, and **Open Message** action (resolves via `Message-ID`/folder/query and opens in Thunderbird).



### 4.2 Handover & Deduplication

* Compute **SHA-256** of attachment bytes before OCR.
* Key records by `(account_uuid, sha256)` (plus an `attachments_seen` link table to `message_ref`s) so forwarded/duplicate PDFs are OCR'd once.
* Keep temporary extracted files in a short-lived staging dir and delete immediately after processing (or store searchable OCR'd sidecar PDFs only if user opts in).

### 4.3 Text Extraction & OCR Pipeline

1. **Native PDF check:** Extract embedded text first; skip OCR if text density exceeds threshold (configurable).
2. **Scanned PDFs:** Run `ocrmypdf --skip-text` (or `--force-ocr` on user retry) with language packs configured in daemon settings.
3. **Images (`png`, `jpg`, `webp`, `tiff`):** Run `tesseract` for text; optionally enqueue to the Immich ML engine.
4. **Office/other formats (v1.x):** Optional text extraction (`pdftotext`, archive listing) without blocking core OCR.

### 4.4 Optional Immich ML Engine Integration

* **Deployment model:** User runs an `immich-machine-learning` container/service, on the same machine (`127.0.0.1`) or another machine on their own network (no public exposure; see ADR-0004).
* **Capability:** Request image/CLIP-style embeddings for image attachments (and text embeddings for semantic queries).
* **Resilience:** Treat Immich ML as **optional & degraded-graceful**—if unreachable or version-mismatched, OCR + SQLite FTS5 still work normally. Store `model_name` alongside vectors so model upgrades trigger clean re-embedding rather than silent bad matches.

---

## 5. Data Model (SQLite + FTS5)

* `blobs`: `sha256` (PK), `mime_type`, `byte_size`, `ocr_status`, `ocr_engine`, `language`, `page_count`, `indexed_at`, `error_msg`.
* `blob_text_fts` (FTS5 virtual table): `sha256` (UNINDEXED), `filename`, `ocr_text` (porter/unicode61 tokenizer).
* `message_links`: `id`, `account_key`, `folder_path`, `rfc_message_id`, `subject`, `sender`, `msg_date`, `part_name`, `sha256` (FK).
* `image_embeddings` (optional table/extension): `sha256` (PK), `model_name`, `dims`, `embedding_f32` (BLOB; compute cosine similarity in Rust for v1, or use `sqlite-vec` if scaling past ~50k images).

---

## 6. Cross-Platform Requirements

| Concern | Linux (v1) | macOS (v1.x) | Windows (v1.x) |
| --- | --- | --- | --- |
| **Native host manifest** | `~/.mozilla/native-messaging-hosts/` | `~/Library/Mozilla/NativeMessagingHosts/` | Registry `HKCU\Software\Mozilla\NativeMessagingHosts\...` |
| **Data & DB dir** | `$XDG_DATA_HOME/dochound` | `~/Library/Application Support/dochound` | `%LOCALAPPDATA%\dochound` |
| **IPC** | Unix domain socket (`0600`) | Unix domain socket (`0600`) | Named pipe / loopback + auth token |
| **Binaries** | System `ocrmypdf`, `tesseract`, `gs` | Homebrew/bundled paths | Bundled/winget paths + Job Object breakaway |

---

## 7. Security, Privacy & Operational Guardrails

* **Strict `allowed_extensions`:** Native host manifest only accepts the exact add-on ID.
* **Localhost-only bindings:** Daemon IPC binds to loopback only; no LAN/WAN listeners. The optional Immich ML endpoint may be another machine on the user's network, over plain HTTP (ADR-0004).
* **ATN & manifest hygiene:** Request only needed permissions (`messagesRead`, `nativeMessaging`) and follow vendoring/review rules if distributing on ATN.
* **Large-file transfer:** Native Messaging JSON payloads have strict size limits—for large attachments, write to a `0600` temp file in the staging dir and pass the path/handle to the daemon, or chunk over the local socket.
* **Message ID volatility:** Thunderbird's numeric `messageId` is not permanent across restarts/moves; always persist `rfc_message_id` + folder/header metadata for reliable jump-to-message.

---

## 8. Milestones & Key Risks

1. **M1 — Vertical Slice (Linux):** MailExtension handover + Rust daemon + SQLite FTS5 + `ocrmypdf` on one folder; basic search tab.
2. **M2 — Scale & UX:** SHA-256 dedup, worker pool, cancellation, snippet highlighting, reliable jump-to-message.
3. **M3 — Immich ML Toggle:** Local container connector, model-versioned embeddings, hybrid/visual search tab.
4. **M4 — Packaging:** Installer scripts (`.deb`/`.rpm`/Tarball), macOS/Windows path & IPC parity.

**Top Risks:**

* *Immich ML API drift:* Internal ML endpoints aren't frozen public contracts—isolate behind a small adapter trait.
* *CPU/RAM spikes on scanned PDFs:* Enforce per-job timeouts, page caps, and low-priority scheduling (`nice`/ionice on Linux).

Would you like to draft the **Native Messaging JSON protocol & Rust crate layout** next, or scope the **Thunderbird search-tab UI and `Message-ID` lookup fallback**?
