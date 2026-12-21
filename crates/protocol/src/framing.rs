//! Native Messaging framing: a `u32` length in native byte order, then that
//! many bytes of UTF-8 JSON. The daemon socket uses the same framing.

use std::io::{self, ErrorKind, Read, Write};

/// Largest message the host may send to the add-on. Thunderbird tears down
/// the whole port above 1 MiB, so stay well below.
pub const MAX_TO_ADDON: usize = 1024 * 1024 - 1;

/// Largest message accepted from either side. A 512 KiB chunk is about
/// 700 KB of base64, so 8 MiB leaves plenty of room.
pub const MAX_INCOMING: usize = 8 * 1024 * 1024;

/// Reads one message. Returns `Ok(None)` on a clean end of stream.
pub fn read_message(r: &mut impl Read) -> io::Result<Option<Vec<u8>>> {
    let mut len = [0u8; 4];
    match r.read_exact(&mut len) {
        Ok(()) => {}
        Err(e) if e.kind() == ErrorKind::UnexpectedEof => return Ok(None),
        Err(e) => return Err(e),
    }
    let len = u32::from_ne_bytes(len) as usize;
    if len > MAX_INCOMING {
        return Err(io::Error::new(
            ErrorKind::InvalidData,
            format!("message of {len} bytes is too large"),
        ));
    }
    let mut buf = vec![0u8; len];
    r.read_exact(&mut buf)?;
    Ok(Some(buf))
}

/// Writes one message and flushes.
pub fn write_message(w: &mut impl Write, body: &[u8]) -> io::Result<()> {
    let len = u32::try_from(body.len())
        .map_err(|_| io::Error::new(ErrorKind::InvalidInput, "message too large"))?;
    w.write_all(&len.to_ne_bytes())?;
    w.write_all(body)?;
    w.flush()
}

/// Serialises `value` as JSON and writes it as one message.
pub fn write_json(w: &mut impl Write, value: &impl serde::Serialize) -> io::Result<()> {
    let body = serde_json::to_vec(value).map_err(io::Error::other)?;
    write_message(w, &body)
}
