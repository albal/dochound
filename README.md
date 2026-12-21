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
| `packaging/linux/` | `.deb`/`.rpm` (nFPM), tarball, `dochound-setup`, the systemd user unit |
| `packaging/macos/` | The universal disk image (`.dmg`): its installer, uninstaller and the `dochound-host` PATH wrapper |
| `packaging/test/` | Tests for the packaging scripts, run by `npm test` |
| `scripts/` | Development helpers |

## Building and testing

You need Rust (1.89 or later), Node 22 or later, and the extraction tools the daemon runs: `pdftotext` and `pdfinfo` from poppler, `ocrmypdf`, `tesseract` and Ghostscript (`gs`). On Debian and Ubuntu: `apt install poppler-utils ocrmypdf tesseract-ocr ghostscript`, plus a `tesseract-ocr-<lang>` package for each extra OCR language. On macOS: `brew install poppler ocrmypdf tesseract ghostscript`. The daemon tests run the real tools on the samples in `testdata/`; `scripts/make-testdata.py` regenerates them.

```sh
cargo build --workspace
cargo clippy --workspace --all-targets
cargo test --workspace     # daemon protocol tests against a fresh temporary Index
npm test                   # add-on indexing core and the packaging scripts, with node:test
```

Run one Rust test file with `cargo test -p dochound-daemon --test protocol` (or `--test ocr`), or one JS file with `node --test addon/test/indexer.test.js`.

v1 targets Linux. The code also builds and its tests pass on macOS, for development.

## Release packages

Publishing a GitHub release runs `.github/workflows/release.yml`, which attaches to it a `.deb`, a `.rpm` and a tarball for amd64 and arm64 (`packaging/linux/build-packages.sh`) a universal macOS disk image (`packaging/macos/build-dmg.sh`), and the Thunderbird add-on as `dochound-<version>.xpi` (`packaging/addon/make-xpi.sh`), each with SHA-256 checksums. The release's tag must be the workspace version in `Cargo.toml`, with or without a leading `v`, and `addon/manifest.json` must have the same version. Pull requests that change the packaging build the same files without attaching them.

The macOS disk image is not signed or notarized, so its installer is opened with Control-click → **Open**; it installs to `~/.local/lib/dochound` and clears the quarantine flag on what it installs. Thunderbird started from the Dock gets a `PATH` without Homebrew, so the registered host is `dochound-host`, which adds `/opt/homebrew/bin`, `/usr/local/bin` and `/opt/local/bin` to the end of `PATH` before starting the shim. The `.xpi` is not signed, which Thunderbird does not require: install it with **Tools → Add-ons and Themes**, the gear menu, **Install Add-on From File**. The add-on cannot install the native host or the tools itself, since Thunderbird does not let add-ons run installers or write outside their profile. Instead, when Thunderbird finds no host registered as `dochound`, it badges `!` and its search tab lists the downloads from the release matching the add-on's version for that system (`addon/core/host-help.js`); a first install without the host opens that tab. The `.deb` also installs the add-on as `/usr/lib/thunderbird/extensions/dochound@albal.github.io.xpi`, which Debian's own Thunderbird package loads (it starts disabled until the user allows it); Mozilla's builds, including the Snap, the Flatpak and Ubuntu's Thunderbird, never load add-ons from there, so their users install the `.xpi`. There is no Windows build: the shim and daemon use Unix sockets and Unix process control (see PRD section 2, Phase 2).

## Trying it in Thunderbird (development)

1. Register this checkout's shim as the `dochound` native host for your user:

   ```sh
   scripts/dev-register-host.sh               # builds, then writes the host manifest
   scripts/dev-register-host.sh --unregister  # removes it again
   ```

   The manifest goes to `~/.mozilla/native-messaging-hosts/dochound.json` on Linux and `~/Library/Application Support/Mozilla/NativeMessagingHosts/dochound.json` on macOS. It allows only the DocHound add-on ID. This works with a `.deb`, `.rpm` or tarball Thunderbird; Snap and Flatpak builds go through a desktop portal and are handled by packaging (#13).

2. In Thunderbird (128 or later), open **Tools → Developer Tools → Debug Add-ons**, choose **Load Temporary Add-on** and pick `addon/manifest.json`.

3. Select one or more messages with PDF or image (PNG, JPEG, WebP, TIFF) attachments, right-click and choose **Index with DocHound**, or right-click a folder (such as Gmail `[Gmail]/All Mail` or a label) and choose **Index folder**. Attachments the daemon already has are not sent again. While a folder is walked, the toolbar badge shows how much of it is done (such as `37%`), and its tooltip and the search tab show messages walked out of the folder's total, attachments found and sent, and how many runs wait behind it. Once a run ends they show how it ended, including the error if it stopped. A folder's messages without attachments send the daemon nothing, so the Job counts alone can sit still while a big folder is walked. Then click the DocHound toolbar button to open the search tab. **Open Message** on a result opens the email from whichever of its folders still holds it, finds it by a header search if it has moved, and forgets folders that no longer hold it.

4. To index mail as it arrives, open **What to skip** in the search tab and tick the Account under **Index new mail as it arrives for** (the daemon setting `accounts: {"<account key>": {"new_mail": true}}`). It is off for every Account until turned on. New mail of an opted-in Account goes through the same Check Blob and skip rules as **Index folder**. The add-on listens with `messages.onNewMailReceived` in its default mode, which covers the Inbox and the ordinary folders that filters file new mail into, but not Junk, Trash, Sent, Drafts or other special folders. A burst of new mail reads the settings from the daemon once, so each burst (not each message) contacts the daemon, even when no Account has opted in.

The shim starts `dochound-daemon` (from the same directory) when it isn't already running. The daemon keeps its Index in `$XDG_DATA_HOME/dochound` (default `~/.local/share/dochound`; on macOS `~/Library/Application Support/dochound` unless `XDG_DATA_HOME` is set) and logs to `daemon.log` there. Its socket is `$XDG_RUNTIME_DIR/dochound/daemon.sock`, or `daemon.sock` in the data directory when `XDG_RUNTIME_DIR` isn't set. Set `DOCHOUND_DAEMON` to start a different daemon binary.

## Extraction

A PDF whose own text has at least `text_density_threshold` non-whitespace characters per page (default 50) is read with `pdftotext`. Any other PDF is OCR'd with `ocrmypdf --skip-text` and the result read with `pdftotext`, so pages that already had text keep it. PNG, JPEG, WebP and TIFF images go through `tesseract` (WebP only if tesseract's Leptonica was built with libwebp; `tesseract --version` lists `libwebp`). Result cards show which method was used.

Every tool runs under `nice` (and `ionice -c 3` where it exists) in its own process group. A Job that runs past `job_timeout_secs` (default 600) has its process group killed and fails; a PDF with more than `ocr_page_cap` pages (default 200) fails without OCR. OCR uses `ocr_languages` (default `["eng"]`), which the search tab's **OCR languages** field shows and changes as a comma-separated list of tesseract codes. All four are daemon settings, read with `{"op": "get_settings"}` and changed with `{"op": "update_settings", ...}`, and stored in the Index. A missing tool fails the Job with an error naming it. The type comes from the bytes, not the name: a PDF's `%PDF-` header may come anywhere in its first 1024 bytes, as PDF readers allow, and the tools read a copy from the header on. A Job fails permanently, with no **Retry** in the search tab and without raising the badge's `!`, when no retry can help: the Attachment is empty or neither a PDF nor an image (whatever its name says), or is a password-protected or damaged PDF, or an image that can't be decoded. Status counts these as `failed_permanently`, part of `failed`.

## Jobs

Upload Blob checks the bytes against their hash, queues a Job and replies `queued`. A Job moves `queued → extracting → indexed | failed`. The queue is kept in the Index, so queued Jobs survive a restart, and Jobs a stopped daemon left extracting run again. Queued Jobs start oldest first, at most `concurrency` at once (default 2; ocrmypdf itself runs with `--jobs 1`), and none start while `paused` is true; both are daemon settings. A Job's staging file is deleted as soon as the Job ends, indexed or failed. So is the staging file of a refused upload, and the shim deletes a finished upload it cannot hand to the daemon. On startup the daemon deletes any Job work folders (`job-*`) and any staging file older than five minutes that no queued Job or embed-only work refers to.

`{"op": "status"}` returns the Job counts by state, whether the queue is paused, the Skipped Sighting counts by reason, and the most recently failed Jobs with their errors and the Sighting to fetch each one's bytes from. The toolbar badge shows how many Jobs are still to do (or `!` when some have failed), and the search tab shows the counts, pause and resume, the concurrency, and each failed Job with a **Retry** button. Each result card has **Re-extract with forced OCR**. Both fetch the Attachment again and upload it, with `force_ocr` for a re-extraction. Check Blob counts a failed Blob as known, so a Re-index or new mail never re-runs its Job: only **Retry** does, uploading without asking Check Blob. See `docs/adr/0002-retry-and-re-extract-by-re-sending-bytes.md`.

The daemon carries on with its Jobs after Thunderbird closes, since the shim starts it in its own session. It exits once no Job is extracting or waiting to start (a paused queue counts as idle) and no client has been connected for 30 seconds. `dochound-daemon --no-idle-exit` keeps it running, for a systemd user service.

## Skipped Sightings

Some Attachments are deliberately not indexed. The add-on decides before reading any bytes, and records each one as a Skipped Sighting (a Record Sighting with `skip_reason` and no `hash`) so Status can count it; its bytes are never sent and no Job is created. The reasons, checked in this order:

- `encrypted`: the message is S/MIME or PGP/MIME encrypted and its Account has not opted in (`accounts: {"<account key>": {"encrypted_mail": true}}`). The add-on checks with `messages.getFull(id, {decrypt: false})` first, because listing or reading the Attachments of an encrypted message decrypts it. Such a message is never decrypted and becomes one Skipped Sighting for its encrypted MIME part, since even its Attachments' names are encrypted. Inline PGP is not recognised as encrypted.
- `excluded_file_type`: the type is not in `file_types_allowed` (empty, the default, allows every type DocHound can extract) or is in `file_types_denied`. Types are extensions; `jpg`/`jpeg` and `tif`/`tiff` are one type each. Types DocHound can't extract at all are not Sightings.
- `too_large`: bigger than `max_attachment_size` bytes (default 50 MiB).

All of these are daemon settings, changed in the search tab under **What to skip**. `{"op": "status"}` reports `skipped` counts by reason, separately from the Job counts, and the toolbar button's tooltip shows them. Indexing a message again under new settings records its Sightings afresh, so an Attachment can stop being skipped, or start. Raising the size limit or opting an Account in to encrypted mail therefore takes effect on the next **Index folder** of each folder.

## Clean-up and Re-index

The Index only holds mail that is still there. A Sighting with no Locations left is deleted, and a Blob with no Sightings left is deleted with its text and any image embedding; a queued Job of such a Blob is dropped with its staging file, and one already extracting finishes with its outcome discarded. The daemon operations:

- `remove_location {account, message_id, folder}`: the message left the folder. Replies `location_removed` with how many `locations`, `sightings` and `blobs` went.
- `move_location {account, message_id, folder, to_folder, to_account?}`: the message's Sightings swap one folder for another (and Account, if given). No duplicate Sighting, no bytes sent. Replies `location_moved {sightings}`.
- `reconcile_folder {account, folder, message_ids, more, session?}`: these are all the messages in the folder; the others lose it as a Location. A big folder's Message-IDs go in batches: each but the last has `more: true`, the first reply is `reconcile_continues {session}`, and later batches carry the session. The last reply is `folder_reconciled` with the counts removed and the folder's remaining Skipped Sightings (`skipped`, kept small, with `has_more_skipped`). A folder listed with no messages where the Index has Locations is left alone, and the reply says `listed_empty: true`: Thunderbird lists an IMAP folder it hasn't synced yet as empty.
- `reconcile_message {account, message_id, folder, part_names}`: after indexing a message, the parts it now has Sightings for; its Sightings for other parts lose the folder. This is how an encrypted message's Skipped Sighting for its encrypted part gives way to its decrypted Attachments once the Account opts in, and the other way round if it opts out.

The add-on deletes a message's Location on `messages.onDeleted` (a permanent delete) and moves it on `messages.onMoved`. Deleting to Trash arrives as a move, so a move into a folder whose `specialUse` includes `trash` removes the Location instead. **Index folder** is also the Re-index: it indexes every message again under the current settings, ending each with `reconcile_message`, then sends `reconcile_folder` with every Message-ID it saw, so messages deleted or moved while Thunderbird was closed disappear from search. A Re-index stopped by losing the native host does not reconcile.

## Visual Search

With a local [Immich](https://immich.app) machine-learning service, the search tab's **Visual** mode finds images by describing them. It is off by default. Switch it on under **Immich settings** in the search tab, or with `{"op": "update_settings", "immich": {"enabled": true, "endpoint": "http://127.0.0.1:3003", "model": "ViT-B-16-SigLIP2__webli"}}`. The endpoint is `http://` to a host name or IP address: the Immich ML service may run on this machine or on another one on your network, such as `http://immich.lan:3003`. Requests use plain HTTP with no proxy and no redirects, so over the network the image Attachments and your descriptions cross it unencrypted; keep the service on a network you trust (see `docs/adr/0004-immich-ml-over-the-network.md`). Immich ML loads whichever CLIP model a request names, so set `model` to the one your Immich server uses (new installs use `ViT-B-16-SigLIP2__webli`, and older ones `ViT-B-32__openai`) and it is already downloaded.

While an image Blob's Job runs, the daemon sends its bytes to Immich and stores the image embedding with the model name. `{"op": "visual_search", "description": "receipt on wooden table"}` embeds the description and ranks image Blobs by cosine similarity, using only embeddings from the current model. It takes the same filters and paging as Text Search. Status's `visual` says whether Visual Search is `disabled`, `available` or `unavailable` (with the error), and how many images have an embedding. If Immich is down, or replies in a format DocHound doesn't know, Visual Search fails with `visual_unavailable`, and indexing and Text Search carry on. Immich is reached only through the `Embedder` trait in `crates/daemon/src/visual.rs`; the HTTP adapter is `crates/daemon/src/immich.rs`.

Changing `model` (say, after upgrading Immich) starts a rebuild of every image embedding. The daemon keeps no image bytes, so the add-on drives it: `{"op": "embeddings_to_rebuild", "after": null, "limit": 3}` lists the image Blobs with no embedding from the current model, each with a Sighting, and the add-on fetches each Attachment again and uploads it with `embed_only`. An embed-only upload runs no text extraction or OCR and waits behind every ordinary Job. The add-on sends a few at a time while Thunderbird is open and Visual Search is available, stops when Immich goes down or the queue is paused and tries again later, and carries on after a restart. Until the rebuild is done, Visual Search ranks only the images embedded with the current model, and Status's `visual.rebuild` gives the progress (`done` of `total`, shown as "rebuilding N/M"); it is left out once nothing is left. The same fills in images indexed while Visual Search was off or Immich was down. An image Immich can't embed while it is up isn't asked for again with that model. See `docs/adr/0003-embedding-rebuild-driven-by-the-addon.md`.

## Installing on Linux

`packaging/linux/build-packages.sh` builds a `.deb`, an `.rpm` and `dochound-<version>-linux-<arch>.tar.gz` in `dist/`. It needs Linux and [nFPM](https://nfpm.goreleaser.com/install/).

- **`.deb` / `.rpm`** install `dochound-shim` and `dochound-daemon` in `/usr/lib/dochound`, `dochound-setup` in `/usr/bin`, the host manifest in `/usr/lib/mozilla/native-messaging-hosts` (the `.rpm` also in `/usr/lib64/mozilla/...`, where Fedora's Thunderbird looks), and the systemd user unit `dochound.service`. Removing the package removes all of these and leaves the Index alone.
- **Tarball**: `./install.sh` installs into `~/.local/lib/dochound` for the current user and registers the host in `~/.mozilla/native-messaging-hosts` and `~/.config/mozilla/native-messaging-hosts`. `~/.local/lib/dochound/uninstall.sh` removes it again and leaves the Index alone.

How each Thunderbird reaches the host:

| Thunderbird | How | What the user does |
|---|---|---|
| `.deb`, `.rpm`, tarball | Reads the manifest itself | Nothing |
| Snap (Ubuntu's default) | The WebExtensions desktop portal reads the same manifest and starts the host outside the sandbox. The Snap turns this on by default; Ubuntu's `xdg-desktop-portal` provides it. | Allow DocHound when Thunderbird asks, once |
| Flatpak (`org.mozilla.thunderbird`) | The same portal, but Thunderbird must be told to use it (`widget.use-xdg-desktop-portal.native-messaging`) | `dochound-setup flatpak-enable` once (the tarball installer does it) |
| Flatpak without the portal (Debian, for example) | `xdg-native-messaging-proxy`, which needs the Flatpak allowed to talk to it | Install the proxy, then `dochound-setup flatpak-enable --proxy` |

`dochound-setup detect` lists the Thunderbirds it finds and whether each is ready. The portal and the proxy start the shim with their own environment, so set `XDG_DATA_HOME` (if you set it at all) in `~/.config/environment.d/`, not only in a shell profile.

The systemd user service is optional: `systemctl --user enable --now dochound.service` keeps the daemon running, and the shim connects to it instead of starting its own. It is worth turning on with Snap or Flatpak Thunderbird, where a daemon started by the shim belongs to the portal's service.
