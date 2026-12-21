//! The real Immich adapter, [`ImmichMl`], against a fake Immich ML service
//! on 127.0.0.1 that replays recorded replies and captures each request.
//!
//! The fixtures in `testdata/immich/` follow Immich v4.0.0
//! (https://github.com/immich-app/immich/tree/v4.0.0/machine-learning):
//!
//! - `immich_ml/main.py`: `GET /ping` replies `pong` as text/plain;
//!   `POST /predict` takes multipart form data with an `entries` JSON field
//!   and either an `image` file or a `text` field, and replies with a JSON
//!   object keyed by task (`clip`), plus `imageHeight`/`imageWidth` for an
//!   image. A bad `entries` is a 422 `{"detail": "Invalid request format."}`;
//!   a model that cannot load is a 500 `{"detail": "Failed to load model ..."}`.
//! - `immich_ml/pipeline.py` and `schemas.py`: the `entries` shape,
//!   `{"clip": {"visual" | "textual": {"modelName": ...}}}`.
//! - `immich_ml/models/transforms.py` (`serialize_np_array`): the embedding
//!   comes back as a JSON *string* holding the float array.
//!
//! `predict-array.json` is a reply in a shape DocHound doesn't expect (a
//! bare array), standing in for an Immich release that changed the format.

use std::io::{BufRead, BufReader, Read, Write};
use std::net::{SocketAddr, TcpListener};
use std::path::PathBuf;
use std::thread::{self, JoinHandle};

use dochound_daemon::immich::ImmichMl;
use dochound_daemon::visual::{Embedder, Target};

const MODEL: &str = "ViT-B-32__openai";

/// One request as the fake service saw it.
#[derive(Debug)]
struct Seen {
    method: String,
    path: String,
    content_type: String,
    body: Vec<u8>,
}

impl Seen {
    /// The multipart form fields: (name, filename, value).
    fn fields(&self) -> Vec<(String, Option<String>, Vec<u8>)> {
        let boundary = self
            .content_type
            .strip_prefix("multipart/form-data; boundary=")
            .unwrap_or_else(|| panic!("not multipart: {}", self.content_type));
        let delimiter = format!("--{boundary}");
        let body = &self.body;
        let mut parts = split(body, delimiter.as_bytes());
        assert!(parts.remove(0).is_empty(), "the body starts with the boundary");
        let last = parts.pop().unwrap();
        assert_eq!(last, b"--\r\n", "the body ends with the closing boundary");
        parts
            .into_iter()
            .map(|part| {
                let part = part.strip_prefix(b"\r\n").unwrap().strip_suffix(b"\r\n").unwrap();
                let end = find(part, b"\r\n\r\n").unwrap();
                let headers = String::from_utf8(part[..end].to_vec()).unwrap();
                let value = part[end + 4..].to_vec();
                let disposition = headers.lines().find(|l| l.starts_with("Content-Disposition")).unwrap();
                let attr = |key: &str| {
                    disposition
                        .split("; ")
                        .find_map(|a| a.strip_prefix(&format!("{key}=\"")))
                        .map(|v| v.trim_end_matches('"').to_string())
                };
                (attr("name").unwrap(), attr("filename"), value)
            })
            .collect()
    }

    fn field(&self, name: &str) -> (Option<String>, Vec<u8>) {
        let (_, filename, value) = self.fields().into_iter().find(|f| f.0 == name).unwrap();
        (filename, value)
    }

    fn entries(&self) -> serde_json::Value {
        serde_json::from_slice(&self.field("entries").1).unwrap()
    }
}

fn find(hay: &[u8], needle: &[u8]) -> Option<usize> {
    hay.windows(needle.len()).position(|w| w == needle)
}

fn split<'a>(mut hay: &'a [u8], delimiter: &[u8]) -> Vec<&'a [u8]> {
    let mut out = Vec::new();
    while let Some(i) = find(hay, delimiter) {
        out.push(&hay[..i]);
        hay = &hay[i + delimiter.len()..];
    }
    out.push(hay);
    out
}

fn fixture(name: &str) -> Vec<u8> {
    let path = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../testdata/immich").join(name);
    std::fs::read(&path).unwrap_or_else(|e| panic!("{}: {e}", path.display()))
}

/// A fake Immich ML that answers each request in turn with
/// `(status, content type, body)`, then stops.
fn serve(replies: Vec<(u16, &'static str, Vec<u8>)>) -> (SocketAddr, JoinHandle<Vec<Seen>>) {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let addr = listener.local_addr().unwrap();
    let handle = thread::spawn(move || {
        let mut seen = Vec::new();
        for (status, content_type, body) in replies {
            let (stream, _) = listener.accept().unwrap();
            let mut reader = BufReader::new(stream);
            let mut line = String::new();
            reader.read_line(&mut line).unwrap();
            let mut parts = line.split_whitespace();
            let method = parts.next().unwrap().to_string();
            let path = parts.next().unwrap().to_string();
            let (mut length, mut request_type) = (0usize, String::new());
            loop {
                let mut header = String::new();
                reader.read_line(&mut header).unwrap();
                let header = header.trim_end();
                if header.is_empty() {
                    break;
                }
                let (name, value) = header.split_once(": ").unwrap();
                match name.to_ascii_lowercase().as_str() {
                    "content-length" => length = value.parse().unwrap(),
                    "content-type" => request_type = value.to_string(),
                    "transfer-encoding" => panic!("expected a Content-Length body"),
                    _ => {}
                }
            }
            let mut request_body = vec![0; length];
            reader.read_exact(&mut request_body).unwrap();
            seen.push(Seen { method, path, content_type: request_type, body: request_body });
            let mut stream = reader.into_inner();
            write!(
                stream,
                "HTTP/1.1 {status} X\r\ncontent-type: {content_type}\r\ncontent-length: {}\r\nconnection: close\r\n\r\n",
                body.len()
            )
            .unwrap();
            stream.write_all(&body).unwrap();
        }
        seen
    });
    (addr, handle)
}

fn target(addr: SocketAddr) -> Target {
    Target { addr: addr.to_string(), model: MODEL.into() }
}

const JSON: &str = "application/json";

#[test]
fn an_image_is_posted_to_predict_with_the_model_and_its_embedding_parsed() {
    let (addr, server) = serve(vec![(200, JSON, fixture("predict-image.json"))]);
    let png = b"\x89PNG\r\n\x1a\n\0--not a boundary\r\n".to_vec();

    let embedding = ImmichMl::new().embed_image(&target(addr), &png).unwrap();

    assert_eq!(embedding, [0.25, 0.5, -0.125, 1.0]);
    let seen = server.join().unwrap();
    assert_eq!((seen[0].method.as_str(), seen[0].path.as_str()), ("POST", "/predict"));
    assert_eq!(seen[0].entries(), serde_json::json!({"clip": {"visual": {"modelName": MODEL}}}));
    let (filename, bytes) = seen[0].field("image");
    assert!(filename.is_some(), "the image is sent as a file");
    assert_eq!(bytes, png);
    assert_eq!(seen[0].fields().len(), 2);
}

#[test]
fn a_description_is_posted_as_text_with_the_model() {
    let (addr, server) = serve(vec![(200, JSON, fixture("predict-text.json"))]);

    let embedding = ImmichMl::new().embed_text(&target(addr), "receipt on wooden table").unwrap();

    assert_eq!(embedding, [0.0123, -0.0456, 0.0789, -0.5]);
    let seen = server.join().unwrap();
    assert_eq!(seen[0].path, "/predict");
    assert_eq!(seen[0].entries(), serde_json::json!({"clip": {"textual": {"modelName": MODEL}}}));
    assert_eq!(seen[0].field("text"), (None, b"receipt on wooden table".to_vec()));
}

#[test]
fn check_pings_then_embeds_a_word_to_confirm_the_model_and_format() {
    let (addr, server) = serve(vec![(200, "text/plain", fixture("ping.txt")), (200, JSON, fixture("predict-text.json"))]);

    ImmichMl::new().check(&target(addr)).unwrap();

    let seen = server.join().unwrap();
    assert_eq!((seen[0].method.as_str(), seen[0].path.as_str()), ("GET", "/ping"));
    assert_eq!(seen[1].path, "/predict");
}

#[test]
fn a_reply_in_a_format_from_another_immich_version_is_an_error() {
    let (addr, server) = serve(vec![(200, JSON, fixture("predict-array.json"))]);
    let error = ImmichMl::new().embed_text(&target(addr), "cat").unwrap_err();
    assert!(error.contains("version"), "{error}");
    server.join().unwrap();
}

#[test]
fn immichs_own_error_is_passed_on() {
    let (addr, server) = serve(vec![(500, JSON, fixture("predict-500.json")), (422, JSON, fixture("predict-422.json"))]);
    let immich = ImmichMl::new();
    let error = immich.embed_text(&target(addr), "cat").unwrap_err();
    assert!(error.contains("Failed to load model 'ViT-X__nope'"), "{error}");
    let error = immich.embed_text(&target(addr), "cat").unwrap_err();
    assert!(error.contains("Invalid request format") && error.contains("version"), "{error}");
    server.join().unwrap();
}

#[test]
fn a_service_that_is_not_immich_fails_the_check() {
    let (addr, server) = serve(vec![(200, "text/html", b"<html>hello</html>".to_vec())]);
    let error = ImmichMl::new().check(&target(addr)).unwrap_err();
    assert!(error.contains("not Immich ML"), "{error}");
    server.join().unwrap();
}

#[test]
fn nothing_listening_is_an_error_not_a_hang() {
    let addr = TcpListener::bind("127.0.0.1:0").unwrap().local_addr().unwrap();
    let error = ImmichMl::new().check(&target(addr)).unwrap_err();
    assert!(error.contains("cannot reach Immich"), "{error}");
}
