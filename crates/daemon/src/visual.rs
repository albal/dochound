//! Visual Search: the [`Embedder`] adapter trait that keeps every Immich
//! detail out of the daemon, loopback-only endpoints, and cosine similarity.
//!
//! The daemon talks to Immich only through [`Embedder`], and gives it only a
//! [`Target`] whose address [`parse_endpoint`] has checked is loopback.

use std::net::{IpAddr, Ipv4Addr, SocketAddr};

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
