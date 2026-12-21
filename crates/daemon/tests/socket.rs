//! Seam 1 over the wire: the daemon's `0600` Unix socket.

use std::fs;
use std::os::unix::fs::PermissionsExt;
use std::os::unix::net::UnixStream;
use std::sync::Arc;
use std::thread;

use dochound_daemon::server::Server;
use dochound_daemon::Daemon;
use dochound_protocol::framing::{read_message, write_json, write_message};
use dochound_protocol::paths::Paths;
use dochound_protocol::{Envelope, ErrorCode, Reply, Request, TextSearch};

fn start() -> (tempfile::TempDir, Paths) {
    let dir = tempfile::tempdir().unwrap();
    let paths = Paths::in_dir(dir.path().join("dh"));
    let daemon = Arc::new(Daemon::open(&paths).unwrap());
    let server = Server::bind(&paths).unwrap();
    thread::spawn(move || server.run(daemon));
    (dir, paths)
}

fn reply(stream: &mut UnixStream) -> Envelope<Reply> {
    let body = read_message(stream).unwrap().expect("a reply");
    serde_json::from_slice(&body).unwrap()
}

#[test]
fn socket_is_private_to_the_user_and_answers_framed_requests() {
    let (_dir, paths) = start();
    let mode = fs::metadata(&paths.socket).unwrap().permissions().mode();
    assert_eq!(mode & 0o777, 0o600);

    let mut stream = UnixStream::connect(&paths.socket).unwrap();
    let request = Envelope {
        id: 42,
        body: Request::TextSearch(TextSearch { query: "anything".into(), limit: 10, ..Default::default() }),
    };
    write_json(&mut stream, &request).unwrap();
    assert_eq!(
        reply(&mut stream),
        Envelope { id: 42, body: Reply::SearchResults { results: vec![], has_more: false, next_offset: None } }
    );

    write_message(&mut stream, br#"{"id": 7, "op": "no_such_op"}"#).unwrap();
    let r = reply(&mut stream);
    assert_eq!(r.id, 7);
    assert!(matches!(r.body, Reply::Error { code: ErrorCode::BadRequest, .. }));
}

#[test]
fn a_second_daemon_cannot_take_over_the_socket() {
    let (_dir, paths) = start();
    assert!(Server::bind(&paths).is_err());
    assert!(UnixStream::connect(&paths.socket).is_ok());
}
