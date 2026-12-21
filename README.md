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

You need Rust (1.88 or later), Node 22 or later, and `pdftotext` from poppler (`poppler-utils` on Debian and Ubuntu, `brew install poppler` on macOS).

```sh
cargo build --workspace
cargo clippy --workspace --all-targets
cargo test --workspace     # daemon protocol tests against a fresh temporary Index
npm test                   # add-on indexing core, with node:test and fakes
```

Run one Rust test file with `cargo test -p dochound-daemon --test protocol`, or one JS file with `node --test addon/test/indexer.test.js`.

v1 targets Linux. The code also builds and its tests pass on macOS, for development.

## Trying it in Thunderbird (development)

1. Register this checkout's shim as the `dochound` native host for your user:

   ```sh
   scripts/dev-register-host.sh               # builds, then writes the host manifest
   scripts/dev-register-host.sh --unregister  # removes it again
   ```

   The manifest goes to `~/.mozilla/native-messaging-hosts/dochound.json` on Linux and `~/Library/Application Support/Mozilla/NativeMessagingHosts/dochound.json` on macOS. It allows only the DocHound add-on ID. This works with a `.deb`, `.rpm` or tarball Thunderbird; Snap and Flatpak builds go through a desktop portal and are handled by packaging (#13).

2. In Thunderbird (128 or later), open **Tools → Developer Tools → Debug Add-ons**, choose **Load Temporary Add-on** and pick `addon/manifest.json`.

3. Select one or more messages with PDF attachments, right-click and choose **Index with DocHound**, or right-click a folder (such as Gmail `[Gmail]/All Mail` or a label) and choose **Index folder**. Attachments the daemon already has are not sent again. Then click the DocHound toolbar button to open the search tab. **Open Message** on a result opens the email from whichever of its folders still holds it, finds it by a header search if it has moved, and forgets folders that no longer hold it.

The shim starts `dochound-daemon` (from the same directory) when it isn't already running. The daemon keeps its Index in `$XDG_DATA_HOME/dochound` (default `~/.local/share/dochound`; on macOS `~/Library/Application Support/dochound` unless `XDG_DATA_HOME` is set) and logs to `daemon.log` there. Its socket is `$XDG_RUNTIME_DIR/dochound/daemon.sock`, or `daemon.sock` in the data directory when `XDG_RUNTIME_DIR` isn't set. Set `DOCHOUND_DAEMON` to start a different daemon binary.
