//! Visual Search: the [`Embedder`] adapter trait that keeps every Immich
//! detail out of the daemon, endpoint checking, and cosine similarity.
//!
//! The daemon talks to Immich only through [`Embedder`], and gives it only a
//! [`Target`] whose address [`parse_endpoint`] has checked. The service may
//! be on this machine or another one on the network (ADR-0004).

use std::net::{IpAddr, Ipv4Addr};
use std::time::{Duration, Instant};

/// Where to get embeddings and with which model.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Target {
    /// `host:port` as it goes in a URL, such as `127.0.0.1:3003`,
    /// `[::1]:3003` or `immich.lan:3003`: what [`parse_endpoint`] returns.
    pub addr: String,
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

/// Parses an endpoint such as `http://127.0.0.1:3003` or
/// `http://immich.lan:3003` into the `host:port` of a [`Target`]. Only plain
/// `http` to a host name or an IP address is accepted: no user info, no path
/// but `/`, and no unspecified (`0.0.0.0`, `[::]`) or multicast address.
/// `localhost` is taken as `127.0.0.1`, never looked up; other names are
/// looked up when Immich is called. Host names are lower-cased and the port
/// defaults to 80.
pub fn parse_endpoint(endpoint: &str) -> Result<String, String> {
    let refuse = || {
        format!(
            "the Immich endpoint must be http:// to a host name or IP address, such as http://127.0.0.1:3003 or http://immich.lan:3003 (got {endpoint:?})"
        )
    };
    let rest = endpoint.strip_prefix("http://").ok_or_else(refuse)?;
    let authority = rest.strip_suffix('/').unwrap_or(rest);
    if authority.is_empty() || authority.contains(['/', '@', '?', '#']) {
        return Err(refuse());
    }
    let (host, port) = split_host_port(authority).ok_or_else(refuse)?;
    let host = if authority.starts_with('[') {
        // Only an IPv6 address goes in brackets.
        let ip: IpAddr = host.parse().map_err(|_| refuse())?;
        if !ip.is_ipv6() {
            return Err(refuse());
        }
        ip
    } else if host.eq_ignore_ascii_case("localhost") {
        IpAddr::V4(Ipv4Addr::LOCALHOST)
    } else if let Ok(ip) = host.parse::<IpAddr>() {
        ip
    } else if is_host_name(host) {
        return Ok(format!("{}:{port}", host.to_ascii_lowercase()));
    } else {
        return Err(refuse());
    };
    if host.is_unspecified() || host.is_multicast() {
        return Err(refuse());
    }
    Ok(match host {
        IpAddr::V4(ip) => format!("{ip}:{port}"),
        IpAddr::V6(ip) => format!("[{ip}]:{port}"),
    })
}

/// A DNS name: dot-separated labels of letters, digits and inner hyphens,
/// at most 63 bytes each and 253 in all. A name that is all digits and dots
/// is not one, since a resolver may read it as an IPv4 address.
fn is_host_name(host: &str) -> bool {
    let label_ok = |l: &str| {
        (1..=63).contains(&l.len())
            && !l.starts_with('-')
            && !l.ends_with('-')
            && l.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-')
    };
    host.len() <= 253
        && host.split('.').all(label_ok)
        && !host.bytes().all(|b| b.is_ascii_digit() || b == b'.')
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
