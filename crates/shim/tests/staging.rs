//! The shim's staging files: no plaintext copy of an Attachment is left
//! behind when the shim cannot hand a finished upload to the daemon.

use std::fs;
use std::io::Write;
use std::os::unix::net::UnixListener;
use std::process::{Command, Stdio};
use std::thread;

use dochound_protocol::framing::{read_message, write_json};
use dochound_protocol::{ErrorCode, Reply, ADDON_ID};

#[test]
fn a_finished_upload_the_daemon_cannot_take_is_deleted() {
    let tmp = tempfile::tempdir().unwrap();
    let data_home = tmp.path().join("data");
    let runtime = tmp.path().join("run");
    let socket_dir = runtime.join("dochound");
    fs::create_dir_all(&socket_dir).unwrap();

    // A daemon that hangs up on every connection without replying.
    let listener = UnixListener::bind(socket_dir.join("daemon.sock")).unwrap();
    thread::spawn(move || {
        for stream in listener.incoming() {
            drop(stream);
        }
    });

    let mut shim = Command::new(env!("CARGO_BIN_EXE_dochound-shim"))
        .args(["/usr/lib/mozilla/native-messaging-hosts/dochound.json", ADDON_ID])
        .env("HOME", tmp.path())
        .env("XDG_DATA_HOME", &data_home)
        .env("XDG_RUNTIME_DIR", &runtime)
        .env("DOCHOUND_DAEMON", "/nonexistent/dochound-daemon")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();

    // SHA-256 of "abc", in one chunk ("YWJj" is its base64).
    let chunk = serde_json::json!({
        "id": 7,
        "op": "upload_blob",
        "hash": "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad",
        "mime": "application/pdf",
        "offset": 0,
        "data": "YWJj",
        "done": true,
    });
    let mut stdin = shim.stdin.take().unwrap();
    write_json(&mut stdin, &chunk).unwrap();
    stdin.flush().unwrap();
    let mut stdout = shim.stdout.take().unwrap();
    let body = read_message(&mut stdout).unwrap().expect("a reply");

    let staging = data_home.join("dochound").join("staging");
    let left: Vec<_> = fs::read_dir(&staging).unwrap().map(|e| e.unwrap().file_name()).collect();
    assert!(left.is_empty(), "staging files left behind: {left:?}");
    drop(stdin);
    shim.wait().unwrap();

    let reply: serde_json::Value = serde_json::from_slice(&body).unwrap();
    let reply: Reply = serde_json::from_value(reply).unwrap();
    assert!(matches!(reply, Reply::Error { code: ErrorCode::Unavailable, .. }), "{reply:?}");
}
