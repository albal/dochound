//! Visual Search: the [`Embedder`] adapter trait that keeps every Immich
//! detail out of the daemon, loopback-only endpoints, and cosine similarity.
//!
//! The daemon talks to Immich only through [`Embedder`], and gives it only a
//! [`Target`] whose address [`parse_endpoint`] has checked is loopback.

use std::net::{IpAddr, Ipv4Addr, SocketAddr};
use std::time::{Duration, Instant};

/// Where to get embeddings and with which model.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Target {
    /// A loopback address: [`parse_endpoint`] accepts nothing else.
    pub addr: SocketAddr,
    /// The CLIP model to run; the service loads whichever model is named.
    pub model: String,
}

/// A service that turns images and text into embeddings in one space. The
/// daemon's only view of Immich. Errors are messages for the user.
pub trait Embedder: Send + Sync {
    /// Checks the service is up and replies as expected with this model.
    fn check(&self, target: &Target) -> Result<(), String>;
    /// The image embedding of an image file's bytes.
    fn embed_image(&self, target: &Target, image: &[u8]) -> Result<Vec<f32>, String>;
    /// The text embedding of a description.
    fn embed_text(&self, target: &Target, text: &str) -> Result<Vec<f32>, String>;
}

/// An [`Embedder`] for when Visual Search is not wired up: always fails.
pub struct NoEmbedder;

impl Embedder for NoEmbedder {
    fn check(&self, _: &Target) -> Result<(), String> {
        Err("Visual Search is not available in this build".into())
    }
    fn embed_image(&self, t: &Target, _: &[u8]) -> Result<Vec<f32>, String> {
        self.check(t).map(|_| Vec::new())
    }
    fn embed_text(&self, t: &Target, _: &str) -> Result<Vec<f32>, String> {
        self.check(t).map(|_| Vec::new())
    }
}

/// After Immich failed, how long Status trusts that before asking again.
pub const RECHECK_AFTER: Duration = Duration::from_secs(15);

/// Whether Immich answered the last call made to it.
#[derive(Debug, Default)]
pub struct Health {
    last: Option<(Target, Result<(), String>, Instant)>,
}

impl Health {
    pub fn record(&mut self, target: &Target, result: Result<(), String>) {
        self.last = Some((target.clone(), result, Instant::now()));
    }

    /// What the last call to `target` showed, unless it is not worth
    /// trusting: there was none, it went elsewhere, or it failed a while
    /// ago. A success is trusted until a call fails.
    pub fn known(&self, target: &Target) -> Option<Result<(), String>> {
        match &self.last {
            Some((t, result, at)) if t == target => {
                (result.is_ok() || at.elapsed() < RECHECK_AFTER).then(|| result.clone())
            }
            _ => None,
        }
    }
}

/// Parses an endpoint such as `http://127.0.0.1:3003`, accepting only
/// plain `http` to a loopback address: `127.0.0.0/8`, `[::1]` or
/// `localhost` (taken as `127.0.0.1`, never looked up). No user info, no
/// path but `/`. The port defaults to 80.
pub fn parse_endpoint(endpoint: &str) -> Result<SocketAddr, String> {
    let refuse = || {
        format!(
            "the Immich endpoint must be http:// to a loopback address, such as http://127.0.0.1:3003 (got {endpoint:?})"
        )
    };
    let rest = endpoint.strip_prefix("http://").ok_or_else(refuse)?;
    let authority = rest.strip_suffix('/').unwrap_or(rest);
    if authority.is_empty() || authority.contains(['/', '@', '?', '#']) {
        return Err(refuse());
    }
    let (host, port) = split_host_port(authority).ok_or_else(refuse)?;
    let ip = if host.eq_ignore_ascii_case("localhost") {
        IpAddr::V4(Ipv4Addr::LOCALHOST)
    } else {
        host.parse::<IpAddr>().map_err(|_| refuse())?
    };
    if !ip.is_loopback() {
        return Err(refuse());
    }
    Ok(SocketAddr::new(ip, port))
}

/// Splits `host:port`, `host`, `[v6]:port` or `[v6]`.
fn split_host_port(authority: &str) -> Option<(&str, u16)> {
    let (host, port) = if let Some(v6) = authority.strip_prefix('[') {
        let (host, after) = v6.split_once(']')?;
        match after {
            "" => (host, None),
            p => (host, Some(p.strip_prefix(':')?)),
        }
    } else {
        match authority.split_once(':') {
            Some((h, p)) => (h, Some(p)),
            None => (authority, None),
        }
    };
    let port = match port {
        None => 80,
        Some(p) if !p.is_empty() && p.bytes().all(|b| b.is_ascii_digit()) => p.parse().ok()?,
        Some(_) => return None,
    };
    Some((host, port))
}

/// A model name goes into a JSON request and is stored with embeddings, so
/// only plain names pass: `ViT-B-32__openai`, `nllb-clip-base-siglip__v1`.
pub fn check_model(model: &str) -> Result<(), String> {
    let plain = !model.is_empty()
        && model.len() <= 128
        && !model.starts_with('.')
        && model.bytes().all(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'-' | b'.'));
    if plain {
        Ok(())
    } else {
        Err(format!("the model must be a plain CLIP model name, such as ViT-B-32__openai (got {model:?})"))
    }
}

/// Cosine similarity of two embeddings, or `None` when they can't be
/// compared: different dimensions, or a zero vector. Neither needs to be
/// normalised first.
pub fn cosine(a: &[f32], b: &[f32]) -> Option<f32> {
    if a.len() != b.len() || a.is_empty() {
        return None;
    }
    let (mut dot, mut aa, mut bb) = (0f64, 0f64, 0f64);
    for (x, y) in a.iter().zip(b) {
        let (x, y) = (f64::from(*x), f64::from(*y));
        dot += x * y;
        aa += x * x;
        bb += y * y;
    }
    let norms = (aa * bb).sqrt();
    (norms > 0.0 && norms.is_finite()).then(|| (dot / norms) as f32)
}
