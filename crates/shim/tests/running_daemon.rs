//! The shim as Thunderbird runs it, against a daemon that is already running
//! (as it is under the optional systemd user service).

use std::fs;
use std::io::Write;
use std::os::unix::fs::PermissionsExt;
use std::path::Path;
use std::process::{Command, Stdio};
use std::sync::Arc;
use std::thread;

use dochound_daemon::server::Server;
use dochound_daemon::Daemon;
use dochound_protocol::framing::{read_message, write_json};
use dochound_protocol::paths::Paths;
use dochound_protocol::{ADDON_ID, Envelope, Reply, Request, TextSearch};

/// A stand-in daemon binary that only records that it was started.
fn fake_daemon(dir: &Path, marker: &Path) -> std::path::PathBuf {
    let exe = dir.join("fake-daemon");
    fs::write(&exe, format!("#!/bin/sh\ntouch '{}'\n", marker.display())).unwrap();
    fs::set_permissions(&exe, fs::Permissions::from_mode(0o755)).unwrap();
    exe
}

#[test]
fn shim_relays_to_a_running_daemon_without_starting_another() {
    let tmp = tempfile::tempdir().unwrap();
    let data_home = tmp.path().join("data");
    let runtime = tmp.path().join("run");
    fs::create_dir_all(&runtime).unwrap();

    // The daemon the user's systemd service would have started.
    let mut paths = Paths::in_dir(data_home.join("dochound"));
    paths.socket = runtime.join("dochound").join("daemon.sock");
    let server = Server::bind(&paths).unwrap();
    let daemon = Arc::new(Daemon::open(&paths).unwrap());
    thread::spawn(move || server.run(daemon));

    let marker = tmp.path().join("second-daemon-started");
    let mut shim = Command::new(env!("CARGO_BIN_EXE_dochound-shim"))
        .args(["/usr/lib/mozilla/native-messaging-hosts/dochound.json", ADDON_ID])
        .env("HOME", tmp.path())
        .env("XDG_DATA_HOME", &data_home)
        .env("XDG_RUNTIME_DIR", &runtime)
        .env("DOCHOUND_DAEMON", fake_daemon(tmp.path(), &marker))
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();

    let request = Envelope {
        id: 5,
        body: Request::TextSearch(TextSearch { query: "invoice".into(), limit: 10, ..Default::default() }),
    };
    let mut stdin = shim.stdin.take().unwrap();
    write_json(&mut stdin, &request).unwrap();
    stdin.flush().unwrap();
    drop(stdin); // Thunderbird disconnects; the shim exits.

    let output = shim.wait_with_output().unwrap();
    assert!(output.status.success(), "shim failed: {}", String::from_utf8_lossy(&output.stderr));
    let body = read_message(&mut output.stdout.as_slice()).unwrap().expect("a reply");
    let reply: Envelope<Reply> = serde_json::from_slice(&body).unwrap();
    assert_eq!(reply.id, 5);
    assert!(matches!(reply.body, Reply::SearchResults { .. }), "unexpected reply {reply:?}");
    assert!(!marker.exists(), "the shim started a second daemon");
}
