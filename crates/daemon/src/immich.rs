//! [`ImmichMl`]: the [`Embedder`] for a local Immich machine-learning
//! service. Every Immich-specific detail lives here, since its API is
//! internal and changes between releases.
//!
//! The wire format follows Immich v4.0.0 (`machine-learning/immich_ml/`
//! `main.py`, `pipeline.py` and `models/transforms.py`): `POST /predict`
//! with multipart form fields `entries` (JSON naming the task and model)
//! and `image` or `text`; the reply holds the embedding as a JSON string
//! under `clip`. `GET /ping` replies `pong`. The service never says which
//! model it runs: each request names one.
//!
//! Requests go only to the [`Target`]'s address, which the daemon has
//! checked, with no proxy and no redirects. It may be another machine on the
//! network: plain HTTP, so images and descriptions cross the network
//! unencrypted (ADR-0004).

use std::time::Duration;

use serde_json::{json, Value};
use ureq::Agent;

use crate::visual::{Embedder, Target};

/// The Immich ML adapter over HTTP.
pub struct ImmichMl {
    /// For `/ping`: answers at once if Immich is up.
    quick: Agent,
    /// For the check's `/predict`: Status waits on it, so it is short. A
    /// model still loading fails the check; the next one passes.
    probe: Agent,
    /// For `/predict`: the first call for a model may download and load it.
    slow: Agent,
}

/// How long a `/ping` may take.
const PING_TIMEOUT: Duration = Duration::from_secs(3);
/// How long the check's embedding may take.
const PROBE_TIMEOUT: Duration = Duration::from_secs(10);
/// How long one embedding may take, a model download included.
const PREDICT_TIMEOUT: Duration = Duration::from_secs(120);
/// Biggest reply read: a few thousand floats as text.
const MAX_REPLY_BYTES: u64 = 1024 * 1024;

impl Default for ImmichMl {
    fn default() -> Self {
        Self::new()
    }
}

impl ImmichMl {
    pub fn new() -> Self {
        ImmichMl { quick: agent(PING_TIMEOUT), probe: agent(PROBE_TIMEOUT), slow: agent(PREDICT_TIMEOUT) }
    }

    fn predict(&self, agent: &Agent, target: &Target, task: &str, input: Part<'_>) -> Result<Vec<f32>, String> {
        let entries = json!({ "clip": { task: { "modelName": target.model } } }).to_string();
        let parts = [Part::Text("entries", entries.as_bytes()), input];
        let (content_type, body) = multipart(&parts);
        let reply = agent
            .post(url(&target.addr, "/predict"))
            .header("Content-Type", content_type)
            .send(&body[..]);
        let (status, text) = read(reply)?;
        if status != 200 {
            return Err(http_error(status, &text));
        }
        parse_embedding(&text)
    }
}

impl Embedder for ImmichMl {
    fn check(&self, target: &Target) -> Result<(), String> {
        let (status, text) = read(self.quick.get(url(&target.addr, "/ping")).call())?;
        if status != 200 || text.trim() != "pong" {
            return Err(format!(
                "the service at {} is not Immich ML: /ping did not answer pong",
                target.addr
            ));
        }
        // Proves the model loads and the reply is in a format we read.
        self.predict(&self.probe, target, "textual", Part::Text("text", b"a photo")).map(|_| ())
    }

    fn embed_image(&self, target: &Target, image: &[u8]) -> Result<Vec<f32>, String> {
        self.predict(&self.slow, target, "visual", Part::File("image", image))
    }

    fn embed_text(&self, target: &Target, text: &str) -> Result<Vec<f32>, String> {
        self.predict(&self.slow, target, "textual", Part::Text("text", text.as_bytes()))
    }
}

fn agent(timeout: Duration) -> Agent {
    Agent::config_builder()
        .proxy(None)
        .max_redirects(0)
        .http_status_as_error(false)
        .timeout_connect(Some(Duration::from_secs(2)))
        .timeout_global(Some(timeout))
        .build()
        .into()
}

fn url(addr: &str, path: &str) -> String {
    format!("http://{addr}{path}")
}

/// The status and body of a reply, or why there is none.
fn read(reply: Result<ureq::http::Response<ureq::Body>, ureq::Error>) -> Result<(u16, String), String> {
    let mut reply = reply.map_err(|e| format!("cannot reach Immich ML: {e}"))?;
    let status = reply.status().as_u16();
    let text = reply
        .body_mut()
        .with_config()
        .limit(MAX_REPLY_BYTES)
        .read_to_string()
        .map_err(|e| format!("cannot read Immich ML's reply: {e}"))?;
    Ok((status, text))
}

/// Immich's error, from FastAPI's `{"detail": ...}`.
fn http_error(status: u16, body: &str) -> String {
    let detail = serde_json::from_str::<Value>(body)
        .ok()
        .and_then(|v| v.get("detail").and_then(Value::as_str).map(str::to_owned))
        .unwrap_or_else(|| body.chars().take(200).collect());
    let hint = if status == 422 || status == 404 {
        " (this Immich version may not be one DocHound supports)"
    } else {
        ""
    };
    format!("Immich ML answered {status}: {detail}{hint}")
}

/// Reads `{"clip": "[0.1, ...]"}`: the embedding is a JSON array encoded
/// as a string.
fn parse_embedding(body: &str) -> Result<Vec<f32>, String> {
    let unexpected = || "Immich ML replied in a format DocHound doesn't know; check the Immich version is supported".to_string();
    let reply: Value = serde_json::from_str(body).map_err(|_| unexpected())?;
    let encoded = reply.get("clip").and_then(Value::as_str).ok_or_else(unexpected)?;
    let vector: Vec<f32> = serde_json::from_str(encoded).map_err(|_| unexpected())?;
    if vector.is_empty() || !vector.iter().all(|x| x.is_finite()) {
        return Err(unexpected());
    }
    Ok(vector)
}

/// One multipart form field.
enum Part<'a> {
    Text(&'static str, &'a [u8]),
    File(&'static str, &'a [u8]),
}

/// A `multipart/form-data` body and its Content-Type. The boundary is
/// chosen so it appears in no part.
fn multipart(parts: &[Part<'_>]) -> (String, Vec<u8>) {
    let values = || parts.iter().map(|p| match p {
        Part::Text(_, v) | Part::File(_, v) => *v,
    });
    let mut n = 0u32;
    let boundary = loop {
        let candidate = format!("dochound-{n:08x}-boundary");
        if !values().any(|v| v.windows(candidate.len()).any(|w| w == candidate.as_bytes())) {
            break candidate;
        }
        n += 1;
    };
    let mut body = Vec::new();
    for part in parts {
        body.extend_from_slice(format!("--{boundary}\r\n").as_bytes());
        let value = match part {
            Part::Text(name, value) => {
                body.extend_from_slice(format!("Content-Disposition: form-data; name=\"{name}\"\r\n\r\n").as_bytes());
                value
            }
            Part::File(name, value) => {
                body.extend_from_slice(
                    format!(
                        "Content-Disposition: form-data; name=\"{name}\"; filename=\"{name}\"\r\n\
                         Content-Type: application/octet-stream\r\n\r\n"
                    )
                    .as_bytes(),
                );
                value
            }
        };
        body.extend_from_slice(value);
        body.extend_from_slice(b"\r\n");
    }
    body.extend_from_slice(format!("--{boundary}--\r\n").as_bytes());
    (format!("multipart/form-data; boundary={boundary}"), body)
}
