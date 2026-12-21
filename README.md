# DocHound

DocHound makes the text inside email attachments searchable from inside Thunderbird, entirely on your own machine. It is a Thunderbird add-on paired with a local Rust daemon. See `GLOSSARY.md` for the vocabulary and `docs/adr/` for design decisions.

## Layout

| Path | What it holds |
|---|---|
| `crates/protocol` | Request and reply types, Native Messaging framing, per-user paths, the add-on ID |
| `crates/daemon` | `dochound-daemon`: the Index (SQLite + FTS5), the extraction pipeline and the socket server |
| `crates/shim` | `dochound-shim`: the native messaging host; checks the caller, starts the daemon, stages uploads |
| `addon/` | The Thunderbird add-on (Manifest V3); `addon/core/` is the indexing core, plain ES modules |
| `testdata/` | Sample attachments used by the daemon tests |
| `scripts/` | Development helpers |

## Building and testing

You need Rust (1.88 or later), Node 22 or later, and the extraction tools the daemon runs: `pdftotext` and `pdfinfo` from poppler, `ocrmypdf`, `tesseract` and Ghostscript (`gs`). On Debian and Ubuntu: `apt install poppler-utils ocrmypdf tesseract-ocr ghostscript`, plus a `tesseract-ocr-<lang>` package for each extra OCR language. On macOS: `brew install poppler ocrmypdf tesseract ghostscript`. The daemon tests run the real tools on the samples in `testdata/`; `scripts/make-testdata.py` regenerates them.

```sh
cargo build --workspace
cargo clippy --workspace --all-targets
cargo test --workspace     # daemon protocol tests against a fresh temporary Index
npm test                   # add-on indexing core, with node:test and fakes
```

Run one Rust test file with `cargo test -p dochound-daemon --test protocol` (or `--test ocr`), or one JS file with `node --test addon/test/indexer.test.js`.

v1 targets Linux. The code also builds and its tests pass on macOS, for development.

## Trying it in Thunderbird (development)

1. Register this checkout's shim as the `dochound` native host for your user:

   ```sh
   scripts/dev-register-host.sh               # builds, then writes the host manifest
   scripts/dev-register-host.sh --unregister  # removes it again
   ```

   The manifest goes to `~/.mozilla/native-messaging-hosts/dochound.json` on Linux and `~/Library/Application Support/Mozilla/NativeMessagingHosts/dochound.json` on macOS. It allows only the DocHound add-on ID. This works with a `.deb`, `.rpm` or tarball Thunderbird; Snap and Flatpak builds go through a desktop portal and are handled by packaging (#13).

2. In Thunderbird (128 or later), open **Tools → Developer Tools → Debug Add-ons**, choose **Load Temporary Add-on** and pick `addon/manifest.json`.

3. Select one or more messages with PDF or image (PNG, JPEG, WebP, TIFF) attachments, right-click and choose **Index with DocHound**, or right-click a folder (such as Gmail `[Gmail]/All Mail` or a label) and choose **Index folder**. Attachments the daemon already has are not sent again. Then click the DocHound toolbar button to open the search tab.

The shim starts `dochound-daemon` (from the same directory) when it isn't already running. The daemon keeps its Index in `$XDG_DATA_HOME/dochound` (default `~/.local/share/dochound`; on macOS `~/Library/Application Support/dochound` unless `XDG_DATA_HOME` is set) and logs to `daemon.log` there. Its socket is `$XDG_RUNTIME_DIR/dochound/daemon.sock`, or `daemon.sock` in the data directory when `XDG_RUNTIME_DIR` isn't set. Set `DOCHOUND_DAEMON` to start a different daemon binary.

## Extraction

A PDF whose own text has at least `text_density_threshold` non-whitespace characters per page (default 50) is read with `pdftotext`. Any other PDF is OCR'd with `ocrmypdf --skip-text` and the result read with `pdftotext`, so pages that already had text keep it. PNG, JPEG, WebP and TIFF images go through `tesseract` (WebP only if tesseract's Leptonica was built with libwebp; `tesseract --version` lists `libwebp`). Result cards show which method was used.

Every tool runs under `nice` (and `ionice -c 3` where it exists) in its own process group. A Job that runs past `job_timeout_secs` (default 600) has its process group killed and fails; a PDF with more than `ocr_page_cap` pages (default 200) fails without OCR. OCR uses `ocr_languages` (default `["eng"]`). All four are daemon settings, read with `{"op": "get_settings"}` and changed with `{"op": "update_settings", ...}`, and stored in the Index. A missing tool fails the Job with an error naming it.

## Jobs

Upload Blob checks the bytes against their hash, queues a Job and replies `queued`. A Job moves `queued → extracting → indexed | failed`. The queue is kept in the Index, so queued Jobs survive a restart, and Jobs a stopped daemon left extracting run again. Queued Jobs start oldest first, at most `concurrency` at once (default 2; ocrmypdf itself runs with `--jobs 1`), and none start while `paused` is true; both are daemon settings. A Job's staging file is deleted as soon as the Job ends, indexed or failed.

`{"op": "status"}` returns the Job counts by state, whether the queue is paused, and the most recently failed Jobs with their errors and the Sighting to fetch each one's bytes from. The toolbar badge shows how many Jobs are still to do (or `!` when some have failed), and the search tab shows the counts, pause and resume, the concurrency, and each failed Job with a **Retry** button. Each result card has **Re-extract with forced OCR**. Both fetch the Attachment again and upload it, with `force_ocr` for a re-extraction; see `docs/adr/0002-retry-and-re-extract-by-re-sending-bytes.md`.

The daemon carries on with its Jobs after Thunderbird closes, since the shim starts it in its own session. It exits once no Job is extracting or waiting to start (a paused queue counts as idle) and no client has been connected for 30 seconds. `dochound-daemon --no-idle-exit` keeps it running, for a systemd user service.
