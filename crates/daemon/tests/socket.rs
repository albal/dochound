//! Seam 1 over the wire: the daemon's `0600` Unix socket.

use std::fs;
use std::os::unix::fs::PermissionsExt;
use std::os::unix::net::UnixStream;
use std::path::Path;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{mpsc, Arc};
use std::thread;
use std::time::Duration;

use dochound_daemon::extract::{ExtractError, ExtractOptions, Extraction, Extractor};
use dochound_daemon::server::Server;
use dochound_daemon::Daemon;
use dochound_protocol::framing::{read_message, write_json, write_message};
use dochound_protocol::paths::Paths;
use dochound_protocol::{
    Envelope, ErrorCode, JobState, Reply, Request, SettingsUpdate, TextSearch, UploadBlob,
};
use sha2::{Digest, Sha256};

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

/// An extractor whose Jobs last until `finish` is set.
struct Slow(Arc<AtomicBool>);

impl Extractor for Slow {
    fn extract(&self, _file: &Path, _mime: &str, _opts: &ExtractOptions) -> Result<Extraction, ExtractError> {
        while !self.0.load(Ordering::SeqCst) {
            thread::sleep(Duration::from_millis(5));
        }
        Ok(Extraction { text: "done".into(), method: "fake".into(), language: None })
    }
}

const GRACE: Duration = Duration::from_millis(200);

/// Starts a daemon that exits once idle; the receiver fires when it has.
fn start_exiting(finish: Arc<AtomicBool>) -> (tempfile::TempDir, Paths, Arc<Daemon>, mpsc::Receiver<()>) {
    let dir = tempfile::tempdir().unwrap();
    let paths = Paths::in_dir(dir.path().join("dh"));
    let daemon = Arc::new(Daemon::with_extractor(&paths, Box::new(Slow(finish))).unwrap());
    let server = Server::bind(&paths).unwrap();
    let (tx, rx) = mpsc::channel();
    let d = Arc::clone(&daemon);
    thread::spawn(move || {
        server.run_until_idle(d, GRACE).unwrap();
        tx.send(()).unwrap();
    });
    (dir, paths, daemon, rx)
}

fn queue_a_job(daemon: &Daemon, paths: &Paths) {
    fs::write(paths.staging_dir.join("upload-1"), b"bytes").unwrap();
    let reply = daemon.handle(Request::UploadBlob(UploadBlob {
        hash: hex::encode(Sha256::digest(b"bytes")),
        mime: String::new(),
        staging: "upload-1".into(),
        force_ocr: false,
        embed_only: false,
    }));
    assert_eq!(reply, Reply::BlobUploaded { job: JobState::Queued, error: None });
}

#[test]
fn the_daemon_exits_once_idle_with_no_client_and_removes_its_socket() {
    let (_dir, paths, _daemon, exited) = start_exiting(Arc::new(AtomicBool::new(true)));
    assert!(exited.recv_timeout(GRACE * 10).is_ok(), "an idle daemon with no client exits");
    assert!(!paths.socket.exists());
    assert!(Server::bind(&paths).is_ok(), "a new daemon can take over");
}

#[test]
fn the_daemon_stays_while_a_client_is_connected() {
    let (_dir, paths, _daemon, exited) = start_exiting(Arc::new(AtomicBool::new(true)));
    let stream = UnixStream::connect(&paths.socket).unwrap();
    assert!(exited.recv_timeout(GRACE * 4).is_err(), "a connected client keeps it running");
    drop(stream);
    assert!(exited.recv_timeout(GRACE * 10).is_ok());
}

#[test]
fn the_daemon_finishes_its_jobs_after_the_last_client_leaves_then_exits() {
    let finish = Arc::new(AtomicBool::new(false));
    let (_dir, paths, daemon, exited) = start_exiting(finish.clone());
    let stream = UnixStream::connect(&paths.socket).unwrap();
    queue_a_job(&daemon, &paths);
    drop(stream); // Thunderbird closes

    assert!(exited.recv_timeout(GRACE * 4).is_err(), "a Job is still extracting");
    finish.store(true, Ordering::SeqCst);
    assert!(exited.recv_timeout(GRACE * 10).is_ok());
    match daemon.handle(Request::Status) {
        Reply::Status { jobs, .. } => assert_eq!(jobs.indexed, 1),
        other => panic!("{other:?}"),
    }
}

#[test]
fn a_paused_queue_does_not_keep_the_daemon_running() {
    let (_dir, paths, daemon, exited) = start_exiting(Arc::new(AtomicBool::new(true)));
    let stream = UnixStream::connect(&paths.socket).unwrap();
    daemon.handle(Request::UpdateSettings(SettingsUpdate { paused: Some(true), ..Default::default() }));
    queue_a_job(&daemon, &paths);
    drop(stream);
    assert!(exited.recv_timeout(GRACE * 10).is_ok());
}
